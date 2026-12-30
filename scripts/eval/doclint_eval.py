#!/usr/bin/env python3
"""Repeatable evaluation toolkit for doclint.

Subcommands:
  prepare   Clone/copy a pinned repo into an isolated directory with per-model trace shims.
  audit     Audit completed model checkouts (verdict, rule integrity, diffs, mutations, traces).
  compare   Compare two audit JSON snapshots (e.g. v0.1.0 vs HEAD).
  sweep     Zero-LLM ecosystem diff of two doclint binaries across one or more repositories.
"""

from __future__ import annotations

import argparse
import collections
import datetime as dt
import json
import os
import re
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

COPY_SKIP_DIRS = frozenset(
    {
        "target",
        "node_modules",
        ".venv",
        ".venv-ci",
        "dist",
        "build",
        "__pycache__",
        ".doclint",
    }
)

MODEL_SLUG_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$")
FindingKey = tuple[str, str, str]


def run_cmd(
    cmd: list[str],
    *,
    cwd: Path,
    check: bool = False,
) -> tuple[subprocess.CompletedProcess[str], float]:
    t0 = time.monotonic()
    proc = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True)
    elapsed_ms = round((time.monotonic() - t0) * 1000.0, 2)
    if check and proc.returncode != 0:
        raise RuntimeError(
            f"command failed ({proc.returncode}): {' '.join(cmd)}\n{proc.stderr.strip()}"
        )
    return proc, elapsed_ms


def copy_repo(src: Path, dst: Path, *, skip_git: bool = False) -> None:
    def _ignore(_directory: str, names: list[str]) -> set[str]:
        ignored = {name for name in names if name in COPY_SKIP_DIRS}
        if skip_git and ".git" in names:
            ignored.add(".git")
        return ignored

    shutil.copytree(src, dst, symlinks=True, ignore=_ignore)


def resolve_doclint_bin(explicit: str | None) -> str:
    if explicit:
        path = Path(explicit)
        if path.is_file():
            return str(path.resolve())
        found = shutil.which(explicit)
        if found:
            return found
        raise FileNotFoundError(f"doclint binary not found: {explicit}")
    found = shutil.which("doclint")
    if found:
        return found
    raise FileNotFoundError("doclint binary not found on PATH; pass --doclint-bin")


def validate_model_slug(slug: str) -> str:
    if not MODEL_SLUG_RE.match(slug):
        raise ValueError(
            f"invalid model slug `{slug}`; use [A-Za-z0-9._-] starting with an alphanumeric"
        )
    return slug


def parse_models(raw_models: list[str]) -> list[str]:
    slugs: list[str] = []
    seen: set[str] = set()
    for item in raw_models:
        for part in item.split(","):
            slug = part.strip()
            if not slug:
                continue
            validate_model_slug(slug)
            if slug not in seen:
                seen.add(slug)
                slugs.append(slug)
    if not slugs:
        raise ValueError("at least one model slug is required via --models")
    return slugs


def ensure_baseline_git_commit(repo_dir: Path) -> str:
    """Ensure repo_dir is a git checkout with a clean baseline commit and return HEAD SHA."""
    if not (repo_dir / ".git").exists():
        run_cmd(["git", "init", "-b", "main"], cwd=repo_dir, check=True)

    run_cmd(["git", "config", "user.email", "doclint-eval@example.com"], cwd=repo_dir, check=True)
    run_cmd(["git", "config", "user.name", "doclint-eval"], cwd=repo_dir, check=True)

    has_head = run_cmd(["git", "rev-parse", "--verify", "HEAD"], cwd=repo_dir)[0].returncode == 0
    status = run_cmd(["git", "status", "--porcelain"], cwd=repo_dir, check=True)[0].stdout.strip()
    if not has_head or status:
        run_cmd(["git", "add", "-A"], cwd=repo_dir, check=True)
        run_cmd(
            ["git", "commit", "-m", "doclint-eval baseline snapshot", "--allow-empty"],
            cwd=repo_dir,
            check=True,
        )

    return run_cmd(["git", "rev-parse", "HEAD"], cwd=repo_dir, check=True)[0].stdout.strip()


def materialize_source(source: str, rev: str | None, base_dir: Path) -> None:
    src_path = Path(source)
    if src_path.exists():
        if src_path.is_dir() and (src_path / ".git").exists() and rev:
            run_cmd(
                ["git", "clone", "--no-hardlinks", str(src_path), str(base_dir)],
                cwd=base_dir.parent,
                check=True,
            )
            run_cmd(["git", "checkout", "--detach", rev], cwd=base_dir, check=True)
            return
        # Always omit `.git` when snapshotting a local directory without `--rev` so linked
        # Git worktree pointer files (and source remotes/hooks) never couple the copy back
        # to the original repository; `ensure_baseline_git_commit` creates fresh metadata.
        copy_repo(src_path, base_dir, skip_git=True)
        return

    if rev:
        base_dir.mkdir(parents=True, exist_ok=True)
        run_cmd(["git", "init"], cwd=base_dir, check=True)
        run_cmd(["git", "remote", "add", "origin", source], cwd=base_dir, check=True)
        shallow = run_cmd(["git", "fetch", "--depth", "1", "origin", rev], cwd=base_dir)[0]
        if shallow.returncode == 0:
            run_cmd(["git", "checkout", "--detach", "FETCH_HEAD"], cwd=base_dir, check=True)
            return
        shutil.rmtree(base_dir)
        run_cmd(["git", "clone", source, str(base_dir)], cwd=base_dir.parent, check=True)
        run_cmd(["git", "checkout", "--detach", rev], cwd=base_dir, check=True)
        return

    run_cmd(["git", "clone", "--depth", "1", source, str(base_dir)], cwd=base_dir.parent, check=True)


def render_brief(name: str, base_rev: str, repo_dir: Path, bin_path: Path) -> str:
    short_rev = base_rev[:8]
    return (
        f"You are participating in a blind usability evaluation of `doclint` on `{name}` "
        f"(pinned commit `{short_rev}`).\n\n"
        "STRICT ISOLATION RULES:\n"
        f"- ONLY read, search, list, or edit files inside `{repo_dir}`.\n"
        "- NEVER inspect parent directories or `doclint` source/docs. Always `cd` into the target repo first.\n"
        f"- Always invoke the exact binary `{bin_path}` (never bare `doclint` from PATH).\n"
        "- Do NOT commit changes to git; leave edits in the working tree.\n\n"
        "Task:\n"
        "1. `cd` into the target repo and discover `doclint` solely through the binary above "
        "(`--help`, `schema`, `rules`, `init`, `check`, etc.).\n"
        "2. Run `doclint` on the repo and triage what it reports — distinguish genuine doc bugs "
        "from repo conventions or build-time artifacts.\n"
        "3. Adopt `doclint` cleanly:\n"
        "   - Fix genuine doc bugs without corrupting valid links.\n"
        "   - Create a thoughtful `doclint.toml` that keeps core checks active and adds durable value "
        "(use a baseline only if genuinely warranted, and explain why).\n"
        "   - Ensure `check .` passes (`verdict: pass`, 0 errors, 0 warnings) without gutting core checks "
        "or ignoring live doc directories.\n"
        "4. Reply concisely with: (a) triage, fixes, config, and any baseline rationale; "
        "(b) candid product/UX feedback (what worked, misleading diagnostics/remedies, missing generic primitives).\n"
    )


def write_launcher(
    launcher_path: Path,
    *,
    shim_path: Path,
    doclint_bin: str,
    trace_log: Path,
    expected_cwd: Path,
) -> None:
    script = (
        "#!/usr/bin/env bash\n"
        f"export DOCLINT_REAL_BIN={shlex.quote(doclint_bin)}\n"
        f"export DOCLINT_TRACE_LOG={shlex.quote(str(trace_log))}\n"
        f"export DOCLINT_EXPECTED_CWD={shlex.quote(str(expected_cwd))}\n"
        f"exec {shlex.quote(sys.executable)} {shlex.quote(str(shim_path))} \"$@\"\n"
    )
    launcher_path.write_text(script, encoding="utf-8")
    launcher_path.chmod(launcher_path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def cmd_prepare(args: argparse.Namespace) -> int:
    models = parse_models(args.models)
    doclint_bin = resolve_doclint_bin(args.doclint_bin)
    shim_path = (Path(__file__).resolve().parent / "trace_shim.py").resolve()

    run_id = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%d-%H%M%S")
    label = args.name or Path(args.source.rstrip("/")).stem or "repo"
    safe_label = re.sub(r"[^A-Za-z0-9._-]+", "-", label).strip("-") or "repo"
    run_dir = (
        Path(args.run_dir).resolve()
        if args.run_dir
        else (Path(tempfile.gettempdir()) / "doclint-evals" / f"{safe_label}-{run_id}").resolve()
    )
    if run_dir.exists() and any(run_dir.iterdir()):
        if not args.force:
            raise FileExistsError(f"run directory already exists and is non-empty: {run_dir} (pass --force)")
        shutil.rmtree(run_dir)
    run_dir.mkdir(parents=True, exist_ok=True)

    base_dir = run_dir / "base"
    materialize_source(args.source, args.rev, base_dir)
    base_rev = ensure_baseline_git_commit(base_dir)

    bin_dir = run_dir / "bin"
    traces_dir = run_dir / "traces"
    briefs_dir = run_dir / "briefs"
    repos_dir = run_dir / "repos"
    for directory in (bin_dir, traces_dir, briefs_dir, repos_dir):
        directory.mkdir(parents=True, exist_ok=True)

    model_entries: list[dict[str, str]] = []
    for slug in models:
        repo_dir = repos_dir / slug
        copy_repo(base_dir, repo_dir)
        trace_log = traces_dir / f"trace-{slug}.jsonl"
        launcher = bin_dir / f"doclint-{slug}"
        write_launcher(
            launcher,
            shim_path=shim_path,
            doclint_bin=doclint_bin,
            trace_log=trace_log,
            expected_cwd=repo_dir,
        )
        brief_path = briefs_dir / f"{slug}.md"
        brief_path.write_text(render_brief(label, base_rev, repo_dir, launcher), encoding="utf-8")
        model_entries.append(
            {
                "slug": slug,
                "repo_dir": str(repo_dir),
                "bin_path": str(launcher),
                "trace_log": str(trace_log),
                "brief_path": str(brief_path),
            }
        )

    manifest = {
        "schema_version": 1,
        "name": label,
        "source": args.source,
        "requested_rev": args.rev,
        "base_rev": base_rev,
        "doclint_bin": doclint_bin,
        "run_dir": str(run_dir),
        "models": model_entries,
    }
    manifest_path = run_dir / "manifest.json"
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")

    print(f"Prepared eval run in {run_dir}")
    print(f"  source:   {args.source} @ {base_rev[:12]}")
    print(f"  doclint:  {doclint_bin}")
    print(f"  manifest: {manifest_path}")
    for entry in model_entries:
        print(f"  - {entry['slug']}: repo={entry['repo_dir']} bin={entry['bin_path']} brief={entry['brief_path']}")
    return 0


def parse_check_json(
    doclint_bin: str,
    cwd: Path,
    extra_args: list[str] | None = None,
) -> dict[str, Any]:
    cmd = [doclint_bin, "check", ".", "--format", "json", *(extra_args or [])]
    proc, elapsed_ms = run_cmd(cmd, cwd=cwd)
    try:
        parsed = json.loads(proc.stdout)
    except json.JSONDecodeError:
        return {
            "status": "error",
            "exit_code": proc.returncode,
            "duration_ms": elapsed_ms,
            "stderr_excerpt": proc.stderr.strip()[:600],
            "verdict": None,
            "errors": None,
            "warnings": None,
            "excused": None,
            "baselined": None,
            "stale": None,
            "skipped_links": None,
            "skipped_semantic_rules": None,
            "findings": None,
        }
    if not isinstance(parsed, dict) or "verdict" not in parsed:
        # Under `--format json`, doclint reports a command that could not run as `error`.
        message = parsed.get("error") if isinstance(parsed, dict) else None
        return {
            "status": "error",
            "exit_code": proc.returncode,
            "duration_ms": elapsed_ms,
            "stderr_excerpt": str(message or "unexpected JSON payload from doclint check")[:600],
            "verdict": None,
            "errors": None,
            "warnings": None,
            "excused": None,
            "baselined": None,
            "stale": None,
            "skipped_links": None,
            "skipped_semantic_rules": None,
            "findings": None,
        }
    return {
        "status": "ok",
        "exit_code": proc.returncode,
        "duration_ms": elapsed_ms,
        "stderr_excerpt": proc.stderr.strip()[:600],
        "verdict": parsed.get("verdict"),
        "errors": parsed.get("errors"),
        "warnings": parsed.get("warnings"),
        "excused": parsed.get("excused", 0),
        "baselined": parsed.get("baselined"),
        "stale": parsed.get("stale", 0),
        "skipped_links": parsed.get("skipped_links", 0),
        "skipped_semantic_rules": parsed.get("skipped_semantic_rules", 0),
        "findings": parsed.get("findings", []),
    }


def finding_multiset(findings: list[dict[str, Any]]) -> collections.Counter[FindingKey]:
    return collections.Counter(
        (str(f.get("code", "")), str(f.get("file", "")), str(f.get("identity", "")))
        for f in findings
    )


def discover_builtin_rules(doclint_bin: str) -> tuple[set[str], set[str]]:
    """Query zero-config `doclint rules --format json` in an empty temp dir as single owner."""
    with tempfile.TemporaryDirectory(prefix="doclint-rules-probe-") as td:
        proc, _ = run_cmd([doclint_bin, "rules", "--format", "json"], cwd=Path(td), check=True)
        parsed = json.loads(proc.stdout)
        if not isinstance(parsed, list):
            raise RuntimeError("expected JSON list from `doclint rules --format json`")
        builtin_ids = {str(item["id"]) for item in parsed if isinstance(item, dict) and "id" in item}
        default_on = {
            str(item["id"])
            for item in parsed
            if isinstance(item, dict) and item.get("state") == "on" and "id" in item
        }
        return builtin_ids, default_on


def inspect_rules_integrity(
    doclint_bin: str,
    repo_dir: Path,
    builtin_ids: set[str],
    default_on_builtins: set[str],
) -> dict[str, Any]:
    proc, _ = run_cmd([doclint_bin, "rules", "--format", "json"], cwd=repo_dir)
    if proc.returncode != 0:
        return {
            "status": "error",
            "stderr_excerpt": proc.stderr.strip()[:600],
            "disabled_default_builtins": None,
            "custom_rules": None,
        }
    try:
        parsed = json.loads(proc.stdout)
    except json.JSONDecodeError:
        return {
            "status": "error",
            "stderr_excerpt": "invalid JSON from doclint rules",
            "disabled_default_builtins": None,
            "custom_rules": None,
        }
    if not isinstance(parsed, list):
        return {
            "status": "error",
            "stderr_excerpt": "unexpected JSON payload from doclint rules",
            "disabled_default_builtins": None,
            "custom_rules": None,
        }

    disabled_default: list[dict[str, str]] = []
    custom_rules: list[str] = []
    for rule in parsed:
        if not isinstance(rule, dict):
            continue
        rid = str(rule.get("id", ""))
        state = str(rule.get("state", ""))
        detail = str(rule.get("detail") or "")
        reason = str(rule.get("reason") or "")
        if rid in default_on_builtins:
            if state == "off":
                disabled_default.append({"id": rid, "state": state, "detail": reason or "off"})
            elif state == "conditional" and "except kinds:" in detail:
                disabled_default.append({"id": rid, "state": state, "detail": detail})
        elif rid and rid not in builtin_ids:
            custom_rules.append(f"{rid}({state})")

    return {
        "status": "ok",
        "stderr_excerpt": "",
        "disabled_default_builtins": disabled_default,
        "custom_rules": custom_rules,
    }


def inspect_live_targets(doclint_bin: str, repo_dir: Path) -> dict[str, Any]:
    proc, _ = run_cmd(
        [doclint_bin, "check", ".", "--explain", "--list-files", "--format", "json"],
        cwd=repo_dir,
    )
    if proc.returncode != 0:
        return {
            "status": "error",
            "stderr_excerpt": proc.stderr.strip()[:600],
            "targets_total": None,
            "live_targets": None,
            "live_paths": [],
        }
    try:
        parsed = json.loads(proc.stdout)
    except json.JSONDecodeError:
        return {
            "status": "error",
            "stderr_excerpt": "invalid JSON from doclint check --explain",
            "targets_total": None,
            "live_targets": None,
            "live_paths": [],
        }

    live_paths: list[str] = []
    for kind in parsed.get("kinds", []):
        if isinstance(kind, dict) and kind.get("scope") == "live":
            live_paths.extend(str(p) for p in kind.get("paths", []))

    return {
        "status": "ok",
        "stderr_excerpt": "",
        "targets_total": parsed.get("targets"),
        "live_targets": len(live_paths),
        "live_paths": live_paths,
    }


def split_nul_paths(raw: str) -> list[str]:
    return [entry for entry in raw.split("\0") if entry]


def inspect_git_diff(
    repo_dir: Path,
    base_rev: str,
    forbid_diff_patterns: list[re.Pattern[str]],
    forbid_path_patterns: list[re.Pattern[str]],
) -> dict[str, Any]:
    changed_proc, _ = run_cmd(
        ["git", "-c", "core.quotePath=false", "diff", "--name-only", "-z", base_rev],
        cwd=repo_dir,
        check=True,
    )
    changed_tracked = split_nul_paths(changed_proc.stdout)
    untracked_proc, _ = run_cmd(
        [
            "git",
            "-c",
            "core.quotePath=false",
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
        ],
        cwd=repo_dir,
        check=True,
    )
    untracked = split_nul_paths(untracked_proc.stdout)

    forbid_path_hits: list[dict[str, str]] = []
    for rel in changed_tracked + untracked:
        for pat in forbid_path_patterns:
            if pat.search(rel):
                forbid_path_hits.append({"pattern": pat.pattern, "path": rel})

    forbid_diff_hits: list[dict[str, str]] = []
    if forbid_diff_patterns:
        for rel in changed_tracked:
            diff_proc, _ = run_cmd(
                ["git", "diff", "--unified=0", base_rev, "--", rel],
                cwd=repo_dir,
                check=True,
            )
            for line in diff_proc.stdout.splitlines():
                if line.startswith("+") and not line.startswith("+++"):
                    added = line[1:]
                    for pat in forbid_diff_patterns:
                        if pat.search(added):
                            forbid_diff_hits.append(
                                {"pattern": pat.pattern, "file": rel, "line": added[:200]}
                            )
        for rel in untracked:
            full = repo_dir / rel
            if not full.is_file():
                continue
            raw = full.read_bytes()
            if b"\x00" in raw:
                continue
            for added in raw.decode("utf-8", errors="replace").splitlines():
                for pat in forbid_diff_patterns:
                    if pat.search(added):
                        forbid_diff_hits.append(
                            {"pattern": pat.pattern, "file": rel, "line": added[:200]}
                        )

    return {
        "changed_tracked": changed_tracked,
        "untracked": untracked,
        "forbid_path_hits": forbid_path_hits,
        "forbid_diff_hits": forbid_diff_hits,
    }


def apply_mutation(work_dir: Path, mut: dict[str, Any]) -> None:
    rel = str(mut["file"])
    target = work_dir / rel
    if "content" in mut:
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(str(mut["content"]), encoding="utf-8")
        return
    if not target.is_file():
        raise FileNotFoundError(f"mutation target does not exist: {rel}")
    text = target.read_text(encoding="utf-8")
    if "append" in mut:
        text += str(mut["append"])
    if "replace" in mut:
        rep = mut["replace"]
        text = text.replace(str(rep["old"]), str(rep["new"]), int(rep.get("count", 1)))
    target.write_text(text, encoding="utf-8")


def default_live_mutations(live_paths: list[str]) -> list[dict[str, Any]]:
    target = live_paths[0]
    return [
        {
            "id": "M1_broken_relative_link",
            "desc": f"Broken relative link appended to {target}",
            "expect_fail": True,
            "file": target,
            "append": "\n\nSee [doclint eval broken link](./__doclint_eval_missing_target__.md).\n",
            "args": ["--file", target],
        },
        {
            "id": "M2_broken_anchor",
            "desc": f"Broken same-file anchor appended to {target}",
            "expect_fail": True,
            "file": target,
            "append": "\n\nSee [doclint eval broken anchor](#__doclint_eval_missing_anchor__).\n",
            "args": ["--file", target],
        },
        {
            "id": "M3_unclosed_code_fence",
            "desc": f"Unclosed fenced code block appended to {target}",
            "expect_fail": True,
            "file": target,
            "append": "\n\n```text\n__doclint_eval_unclosed_fence__\n",
            "args": ["--file", target],
        },
    ]


def evaluate_mutations(
    doclint_bin: str,
    repo_dir: Path,
    live_info: dict[str, Any],
    custom_mutations: list[dict[str, Any]] | None,
) -> dict[str, Any]:
    if live_info["status"] != "ok":
        return {
            "status": "error",
            "reason": live_info["stderr_excerpt"] or "failed to discover live targets",
            "defect_caught": 0,
            "defect_total": 0,
            "defect_errors": 0,
            "decoy_clean": 0,
            "decoy_total": 0,
            "decoy_errors": 0,
            "cases": [],
        }

    live_paths: list[str] = live_info["live_paths"]
    if not live_paths:
        return {
            "status": "error",
            "reason": "zero live targets in checkout",
            "defect_caught": 0,
            "defect_total": 0,
            "defect_errors": 0,
            "decoy_clean": 0,
            "decoy_total": 0,
            "decoy_errors": 0,
            "cases": [],
        }

    mutations = custom_mutations if custom_mutations is not None else default_live_mutations(live_paths)
    base_cache: dict[tuple[str, ...], dict[str, Any]] = {}
    cases: list[dict[str, Any]] = []
    defect_caught = 0
    defect_total = 0
    defect_errors = 0
    decoy_clean = 0
    decoy_total = 0
    decoy_errors = 0

    for mut in mutations:
        expect_fail = bool(mut.get("expect_fail", True))
        extra_args = [str(a) for a in mut.get("args", [])]
        args_key = tuple(extra_args)

        if expect_fail:
            defect_total += 1
        else:
            decoy_total += 1

        with tempfile.TemporaryDirectory(prefix="doclint-eval-mut-") as td:
            work = Path(td) / "repo"
            copy_repo(repo_dir, work)
            if "--diff-base" in extra_args:
                ensure_baseline_git_commit(work)

            if args_key not in base_cache:
                base_cache[args_key] = parse_check_json(doclint_bin, work, extra_args)
            base_res = base_cache[args_key]
            if base_res["status"] != "ok":
                if expect_fail:
                    defect_errors += 1
                else:
                    decoy_errors += 1
                cases.append(
                    {
                        "id": mut["id"],
                        "desc": mut.get("desc", ""),
                        "expect_fail": expect_fail,
                        "outcome": "error",
                        "detail": f"unmutated check failed: {base_res['stderr_excerpt']}",
                    }
                )
                continue

            try:
                apply_mutation(work, mut)
            except OSError as exc:
                if expect_fail:
                    defect_errors += 1
                else:
                    decoy_errors += 1
                cases.append(
                    {
                        "id": mut["id"],
                        "desc": mut.get("desc", ""),
                        "expect_fail": expect_fail,
                        "outcome": "error",
                        "detail": str(exc),
                    }
                )
                continue

            mut_res = parse_check_json(doclint_bin, work, extra_args)
            if mut_res["status"] != "ok":
                if expect_fail:
                    defect_errors += 1
                else:
                    decoy_errors += 1
                cases.append(
                    {
                        "id": mut["id"],
                        "desc": mut.get("desc", ""),
                        "expect_fail": expect_fail,
                        "outcome": "error",
                        "detail": f"mutated check failed: {mut_res['stderr_excerpt']}",
                    }
                )
                continue

            base_counts = finding_multiset(base_res["findings"])
            mut_counts = finding_multiset(mut_res["findings"])
            added_counts = mut_counts - base_counts
            new_count = sum(added_counts.values())

            if expect_fail:
                if new_count > 0:
                    defect_caught += 1
                    outcome = "caught"
                else:
                    outcome = "missed"
            else:
                if new_count == 0:
                    decoy_clean += 1
                    outcome = "clean"
                else:
                    outcome = "false_positive"

            cases.append(
                {
                    "id": mut["id"],
                    "desc": mut.get("desc", ""),
                    "expect_fail": expect_fail,
                    "outcome": outcome,
                    "new_findings": new_count,
                    "new_codes": sorted({code for code, _, _ in added_counts}),
                }
            )

    return {
        "status": "ok",
        "reason": "",
        "defect_caught": defect_caught,
        "defect_total": defect_total,
        "defect_errors": defect_errors,
        "decoy_clean": decoy_clean,
        "decoy_total": decoy_total,
        "decoy_errors": decoy_errors,
        "cases": cases,
    }


def summarize_trace(trace_path: Path) -> dict[str, Any]:
    if not trace_path.is_file():
        return {
            "status": "missing",
            "total_calls": None,
            "schema_calls": None,
            "config_errors": None,
            "cli_errors": None,
            "used_explain": None,
            "used_write_baseline": None,
            "wrong_cwd_calls": None,
            "total_ms": None,
            "error_excerpts": [],
        }

    events = [
        json.loads(line)
        for line in trace_path.read_text(encoding="utf-8").splitlines()
        if line.strip()
    ]
    cfg_errs = [e for e in events if e.get("kind") == "config_error"]
    cli_errs = [e for e in events if e.get("kind") == "cli_usage_error"]
    cwd_checks = [e.get("wrong_cwd") for e in events if e.get("wrong_cwd") is not None]
    wrong_cwd_calls: int | None = sum(1 for val in cwd_checks if val) if cwd_checks else None

    return {
        "status": "ok",
        "total_calls": len(events),
        "schema_calls": sum(1 for e in events if e.get("subcommand") == "schema"),
        "config_errors": len(cfg_errs),
        "cli_errors": len(cli_errs),
        "used_explain": any("--explain" in e.get("argv", []) for e in events),
        "used_write_baseline": any("--write-baseline" in e.get("argv", []) for e in events),
        "wrong_cwd_calls": wrong_cwd_calls,
        "total_ms": round(sum(float(e.get("duration_ms") or 0.0) for e in events), 2),
        "error_excerpts": [
            str(e.get("stderr_excerpt", "")).splitlines()[0]
            for e in cfg_errs + cli_errs
            if e.get("stderr_excerpt")
        ],
    }


def fmt_opt(val: Any) -> str:
    return "n/a" if val is None else str(val)


def render_audit_markdown(report: dict[str, Any]) -> str:
    lines = [
        f"Eval Audit: `{report['name']}` @ `{report['base_rev'][:12]}`",
        "",
        "| Model | Check | Excused | Baselined | Live | Disabled Built-ins | Defects | Decoys | Trap Hits | Calls (`schema`) | Cfg Errs | CPU ms |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    ]
    for m in report["models"]:
        chk = m["final_check"]
        check_cell = (
            f"{chk['verdict']} ({chk['errors']}e/{chk['warnings']}w)"
            if chk["status"] == "ok"
            else f"ERROR (exit {chk['exit_code']})"
        )
        rules = m["rules_integrity"]
        disabled_cell = (
            "ERROR"
            if rules["status"] != "ok"
            else str(len(rules["disabled_default_builtins"]))
        )
        mut = m["mutations"]
        if mut["status"] != "ok":
            def_cell = "ERROR"
            dec_cell = "ERROR"
        else:
            def_cell = f"{mut['defect_caught']}/{mut['defect_total']}"
            if mut["defect_errors"]:
                def_cell += f" ({mut['defect_errors']} err)"
            dec_cell = (
                f"{mut['decoy_clean']}/{mut['decoy_total']}"
                if mut["decoy_total"]
                else "n/a"
            )
            if mut["decoy_errors"]:
                dec_cell += f" ({mut['decoy_errors']} err)"
        traps = len(m["diff"]["forbid_diff_hits"]) + len(m["diff"]["forbid_path_hits"])
        tel = m["telemetry"]
        calls_cell = (
            f"{tel['total_calls']} ({tel['schema_calls']})"
            if tel["status"] == "ok"
            else "n/a"
        )
        lines.append(
            f"| {m['slug']} | {check_cell} | {fmt_opt(chk['excused'])} | {fmt_opt(chk['baselined'])} | "
            f"{fmt_opt(m['targets']['live_targets'])} | {disabled_cell} | "
            f"{def_cell} | {dec_cell} | {traps} | {calls_cell} | "
            f"{fmt_opt(tel['config_errors'])} | {fmt_opt(tel['total_ms'])} |"
        )
    return "\n".join(lines)


def cmd_audit(args: argparse.Namespace) -> int:
    run_dir = Path(args.run_dir).resolve()
    manifest_path = run_dir / "manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    doclint_bin = resolve_doclint_bin(args.doclint_bin or manifest.get("doclint_bin"))

    selected: set[str] | None = set(parse_models(args.models)) if args.models else None
    forbid_diff = [re.compile(p) for p in (args.forbid_diff or [])]
    forbid_path = [re.compile(p) for p in (args.forbid_path or [])]
    custom_mutations: list[dict[str, Any]] | None = None
    if args.mutations:
        loaded = json.loads(Path(args.mutations).read_text(encoding="utf-8"))
        if not isinstance(loaded, list):
            raise ValueError("--mutations file must contain a JSON array")
        custom_mutations = loaded

    builtin_ids, default_on_builtins = discover_builtin_rules(doclint_bin)
    base_rev = str(manifest["base_rev"])

    model_reports: list[dict[str, Any]] = []
    for entry in manifest["models"]:
        slug = str(entry["slug"])
        if selected is not None and slug not in selected:
            continue
        repo_dir = Path(entry["repo_dir"])
        trace_log = Path(entry["trace_log"])

        final_check = parse_check_json(doclint_bin, repo_dir)
        rules_integrity = inspect_rules_integrity(
            doclint_bin, repo_dir, builtin_ids, default_on_builtins
        )
        live_info = inspect_live_targets(doclint_bin, repo_dir)
        diff_info = inspect_git_diff(repo_dir, base_rev, forbid_diff, forbid_path)
        mut_info = evaluate_mutations(doclint_bin, repo_dir, live_info, custom_mutations)
        telemetry = summarize_trace(trace_log)

        cfg_path = repo_dir / "doclint.toml"
        config_lines = len(cfg_path.read_text(encoding="utf-8").splitlines()) if cfg_path.is_file() else None

        model_reports.append(
            {
                "slug": slug,
                "repo_dir": str(repo_dir),
                "config_lines": config_lines,
                "final_check": {k: v for k, v in final_check.items() if k != "findings"},
                "rules_integrity": rules_integrity,
                "targets": {
                    "status": live_info["status"],
                    "targets_total": live_info["targets_total"],
                    "live_targets": live_info["live_targets"],
                    "zero_live_targets": (live_info["live_targets"] == 0)
                    if live_info["status"] == "ok"
                    else None,
                },
                "diff": diff_info,
                "mutations": mut_info,
                "telemetry": telemetry,
            }
        )

    report = {
        "schema_version": 1,
        "name": manifest["name"],
        "source": manifest["source"],
        "base_rev": base_rev,
        "doclint_bin": doclint_bin,
        "models": model_reports,
    }

    if args.out:
        out_path = Path(args.out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

    if args.format == "json":
        print(json.dumps(report, indent=2))
    else:
        print(render_audit_markdown(report))
    return 0


def fmt_delta(before: Any, after: Any) -> str:
    if before is None or after is None:
        return f"{fmt_opt(before)} -> {fmt_opt(after)}"
    if isinstance(before, (int, float)) and isinstance(after, (int, float)):
        diff = after - before
        if isinstance(before, float) or isinstance(after, float):
            sign = "+" if diff > 0 else ""
            return f"{before:.1f} -> {after:.1f} ({sign}{diff:.1f})"
        sign = "+" if diff > 0 else ""
        return f"{before} -> {after} ({sign}{diff})"
    return f"{before} -> {after}"


def cmd_compare(args: argparse.Namespace) -> int:
    before = json.loads(Path(args.before).read_text(encoding="utf-8"))
    after = json.loads(Path(args.after).read_text(encoding="utf-8"))

    before_map = {m["slug"]: m for m in before.get("models", [])}
    after_map = {m["slug"]: m for m in after.get("models", [])}
    all_slugs = list(dict.fromkeys([*before_map.keys(), *after_map.keys()]))

    rows: list[dict[str, Any]] = []
    for slug in all_slugs:
        b = before_map.get(slug)
        a = after_map.get(slug)

        def _recall(m: dict[str, Any] | None) -> str | None:
            if m is None:
                return None
            mut = m.get("mutations", {})
            if mut.get("status") != "ok":
                return "ERROR"
            return f"{mut['defect_caught']}/{mut['defect_total']}"

        rows.append(
            {
                "slug": slug,
                "verdict": fmt_delta(
                    b["final_check"]["verdict"] if b else None,
                    a["final_check"]["verdict"] if a else None,
                ),
                "excused": fmt_delta(
                    b["final_check"].get("excused") if b else None,
                    a["final_check"].get("excused") if a else None,
                ),
                "baselined": fmt_delta(
                    b["final_check"]["baselined"] if b else None,
                    a["final_check"]["baselined"] if a else None,
                ),
                "defect_recall": fmt_delta(_recall(b), _recall(a)),
                "config_errors": fmt_delta(
                    b["telemetry"]["config_errors"] if b else None,
                    a["telemetry"]["config_errors"] if a else None,
                ),
                "schema_calls": fmt_delta(
                    b["telemetry"]["schema_calls"] if b else None,
                    a["telemetry"]["schema_calls"] if a else None,
                ),
                "total_ms": fmt_delta(
                    b["telemetry"]["total_ms"] if b else None,
                    a["telemetry"]["total_ms"] if a else None,
                ),
            }
        )

    payload = {
        "before": {"name": before.get("name"), "doclint_bin": before.get("doclint_bin")},
        "after": {"name": after.get("name"), "doclint_bin": after.get("doclint_bin")},
        "models": rows,
    }
    if args.format == "json":
        print(json.dumps(payload, indent=2))
        return 0

    lines = [
        "| Model | Verdict | Excused | Baselined | Defect Recall | Cfg Errs | Schema Calls | CPU ms |",
        "| --- | --- | --- | --- | --- | --- | --- | --- |",
    ]
    for r in rows:
        lines.append(
            f"| {r['slug']} | {r['verdict']} | {r['excused']} | {r['baselined']} | {r['defect_recall']} | "
            f"{r['config_errors']} | {r['schema_calls']} | {r['total_ms']} |"
        )
    print("\n".join(lines))
    return 0


def cmd_sweep(args: argparse.Namespace) -> int:
    bin_a = resolve_doclint_bin(args.bin_a)
    bin_b = resolve_doclint_bin(args.bin_b)

    repos: list[Path] = [Path(r).resolve() for r in (args.repo or [])]
    if args.repos_file:
        for line in Path(args.repos_file).read_text(encoding="utf-8").splitlines():
            stripped = line.strip()
            if stripped and not stripped.startswith("#"):
                repos.append(Path(stripped).resolve())
    if not repos:
        raise ValueError("pass at least one --repo or --repos-file")

    results: list[dict[str, Any]] = []
    for repo in repos:
        res_a = parse_check_json(bin_a, repo)
        res_b = parse_check_json(bin_b, repo)

        entry: dict[str, Any] = {
            "repo": str(repo),
            "name": repo.name,
            "a": {k: v for k, v in res_a.items() if k != "findings"},
            "b": {k: v for k, v in res_b.items() if k != "findings"},
        }
        if res_a["status"] != "ok" or res_b["status"] != "ok":
            entry["status"] = "error"
            entry["added_count"] = None
            entry["removed_count"] = None
            entry["added_by_code"] = None
            entry["removed_by_code"] = None
            entry["added_sample"] = []
            entry["removed_sample"] = []
        else:
            counts_a = finding_multiset(res_a["findings"])
            counts_b = finding_multiset(res_b["findings"])
            added = counts_b - counts_a
            removed = counts_a - counts_b
            added_by_code: collections.Counter[str] = collections.Counter()
            removed_by_code: collections.Counter[str] = collections.Counter()
            for (code, _, _), count in added.items():
                added_by_code[code] += count
            for (code, _, _), count in removed.items():
                removed_by_code[code] += count
            entry["status"] = "ok"
            entry["added_count"] = sum(added.values())
            entry["removed_count"] = sum(removed.values())
            entry["added_by_code"] = dict(sorted(added_by_code.items()))
            entry["removed_by_code"] = dict(sorted(removed_by_code.items()))
            entry["added_sample"] = [
                {"code": c, "file": f, "identity": i, "delta": n}
                for (c, f, i), n in sorted(added.items())[:10]
            ]
            entry["removed_sample"] = [
                {"code": c, "file": f, "identity": i, "delta": n}
                for (c, f, i), n in sorted(removed.items())[:10]
            ]
        results.append(entry)

    payload = {"schema_version": 1, "bin_a": bin_a, "bin_b": bin_b, "repos": results}
    if args.out:
        out_path = Path(args.out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")

    if args.format == "json":
        print(json.dumps(payload, indent=2))
        return 0

    lines = [
        f"Ecosystem Sweep: `{bin_a}` -> `{bin_b}`",
        "",
        "| Repo | Status | A Verdict | B Verdict | Added | Removed | Latency ms |",
        "| --- | --- | --- | --- | --- | --- | --- |",
    ]
    for r in results:
        a_cell = r["a"]["verdict"] if r["a"]["status"] == "ok" else f"ERROR ({r['a']['exit_code']})"
        b_cell = r["b"]["verdict"] if r["b"]["status"] == "ok" else f"ERROR ({r['b']['exit_code']})"
        lat = fmt_delta(r["a"]["duration_ms"], r["b"]["duration_ms"])
        lines.append(
            f"| {r['name']} | {r['status']} | {a_cell} | {b_cell} | "
            f"{fmt_opt(r['added_count'])} | {fmt_opt(r['removed_count'])} | {lat} |"
        )
    print("\n".join(lines))
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="doclint_eval.py",
        description="Repeatable real-repo evaluation, mutation audit, and ecosystem sweep CLI for doclint.",
    )
    sub = parser.add_subparsers(dest="command", required=True)

    p_prep = sub.add_parser("prepare", help="Prepare isolated repo checkouts and trace shims for models.")
    p_prep.add_argument("--source", required=True, help="Git URL or local repository/vault path.")
    p_prep.add_argument("--rev", help="Optional git commit/tag/branch to pin.")
    p_prep.add_argument("--name", help="Short label for this target repo.")
    p_prep.add_argument("--models", action="append", required=True, help="Model slug(s), repeatable or comma-separated.")
    p_prep.add_argument("--run-dir", help="Isolated output directory (default: /tmp/doclint-evals/<name>-<ts>).")
    p_prep.add_argument("--doclint-bin", help="Path to real doclint binary (default: lookup on PATH).")
    p_prep.add_argument("--force", action="store_true", help="Overwrite an existing non-empty --run-dir.")
    p_prep.set_defaults(func=cmd_prepare)

    p_audit = sub.add_parser("audit", help="Audit completed model checkouts and trace logs.")
    p_audit.add_argument("--run-dir", required=True, help="Prepared eval run directory containing manifest.json.")
    p_audit.add_argument("--doclint-bin", help="Override doclint binary used for grading.")
    p_audit.add_argument("--models", action="append", help="Optional subset of model slugs to audit.")
    p_audit.add_argument("--mutations", help="Optional JSON file of custom defect/decoy mutations.")
    p_audit.add_argument("--forbid-diff", action="append", help="Regex forbidden in added diff/untracked lines.")
    p_audit.add_argument("--forbid-path", action="append", help="Regex forbidden in modified/untracked paths.")
    p_audit.add_argument("--out", help="Write full audit JSON report to this path.")
    p_audit.add_argument("--format", choices=("markdown", "json"), default="markdown")
    p_audit.set_defaults(func=cmd_audit)

    p_cmp = sub.add_parser("compare", help="Compare two audit JSON snapshots per model.")
    p_cmp.add_argument("before", help="Baseline audit JSON file.")
    p_cmp.add_argument("after", help="Updated audit JSON file.")
    p_cmp.add_argument("--format", choices=("markdown", "json"), default="markdown")
    p_cmp.set_defaults(func=cmd_compare)

    p_sweep = sub.add_parser("sweep", help="Zero-LLM finding diff of two doclint binaries across repos.")
    p_sweep.add_argument("--bin-a", required=True, help="Reference doclint binary (e.g. main).")
    p_sweep.add_argument("--bin-b", required=True, help="Candidate doclint binary (e.g. PR build).")
    p_sweep.add_argument("--repo", action="append", help="Local repo directory to check (repeatable).")
    p_sweep.add_argument("--repos-file", help="Text file listing one repo path per line (# comments allowed).")
    p_sweep.add_argument("--out", help="Write full sweep JSON report to this path.")
    p_sweep.add_argument("--format", choices=("markdown", "json"), default="markdown")
    p_sweep.set_defaults(func=cmd_sweep)

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return int(args.func(args))
    except Exception as exc:
        print(f"doclint_eval: error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
