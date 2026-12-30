#!/usr/bin/env python3
"""Single fail-fast local quality gate for doclint.

Usage:
  python3 scripts/check.py                       # fail-fast, reader-based fast path for docs-only diffs
  python3 scripts/check.py --all                 # run all offline steps even after a failure (skips semantic on failure)
  python3 scripts/check.py --full                # run all suites and full-tree semantic checks regardless of diff
  python3 scripts/check.py --no-semantic         # offline checks only (does not write a push pass stamp)
  python3 scripts/check.py --semantic-only       # Tier 3 semantic dogfood steps only (does not write a pass stamp)
  python3 scripts/check.py --diff-base <rev>     # override diff base target (does not write a push pass stamp)
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import time
from collections.abc import Callable, Iterable
from dataclasses import dataclass
from pathlib import Path
from typing import Literal

StepStatus = Literal["PASS", "FAIL"]

KNOWN_BOOL_FLAGS = frozenset({"--all", "--no-fail-fast", "--full", "--no-semantic", "--semantic-only"})

FORBIDDEN_FILENAMES = (
    re.compile(r"^\.env($|\.)", re.I),
    re.compile(r"^\.(builds|zone)-token$"),
)

# Constructed dynamically so this script never matches itself.
FORBIDDEN_CONTENT = (
    ("OpenRouter API key", re.compile("sk-or-" + r"v1-[A-Za-z0-9_-]{16,}")),
    ("GitHub OAuth token", re.compile("gh" + r"[op]_[A-Za-z0-9]{20,}")),
    ("Stripe secret key", re.compile("sk_" + r"(?:live|test)_[A-Za-z0-9]{16,}")),
)


@dataclass(frozen=True)
class GateFlags:
    run_all: bool
    force_full: bool
    no_semantic: bool
    semantic_only: bool
    diff_base: str | None


def parse_flags(argv: list[str]) -> GateFlags:
    bool_args: set[str] = set()
    unknown: list[str] = []
    diff_base: str | None = None
    i = 0
    while i < len(argv):
        arg = argv[i]
        if arg in KNOWN_BOOL_FLAGS:
            bool_args.add(arg)
        elif arg == "--diff-base":
            if diff_base is not None:
                raise ValueError("--diff-base may only be specified once")
            if i + 1 >= len(argv) or not argv[i + 1].strip():
                raise ValueError("--diff-base requires a non-empty revision")
            diff_base = argv[i + 1].strip()
            i += 1
        elif arg.startswith("--diff-base="):
            if diff_base is not None:
                raise ValueError("--diff-base may only be specified once")
            value = arg.split("=", 1)[1].strip()
            if not value:
                raise ValueError("--diff-base requires a non-empty revision")
            diff_base = value
        else:
            unknown.append(arg)
        i += 1
    if unknown:
        raise ValueError(f"unknown flag(s): {', '.join(sorted(set(unknown)))}")
    no_semantic = "--no-semantic" in bool_args
    semantic_only = "--semantic-only" in bool_args
    if no_semantic and semantic_only:
        raise ValueError("--no-semantic and --semantic-only cannot be combined")
    return GateFlags(
        run_all="--all" in bool_args or "--no-fail-fast" in bool_args,
        force_full="--full" in bool_args,
        no_semantic=no_semantic,
        semantic_only=semantic_only,
        diff_base=diff_base,
    )


def git(args: list[str], *, cwd: Path, allow_failure: bool = False) -> subprocess.CompletedProcess[str]:
    res = subprocess.run(["git", *args], cwd=cwd, text=True, capture_output=True)
    if res.returncode != 0 and not allow_failure:
        raise RuntimeError(f"git {' '.join(args)} failed: {res.stderr.strip()}")
    return res


def run_subprocess(cmd: list[str], *, cwd: Path) -> tuple[int, str]:
    env = os.environ.copy()
    cargo_bin = str(Path.home() / ".cargo" / "bin")
    if cargo_bin not in env.get("PATH", ""):
        env["PATH"] = f"{cargo_bin}:{env.get('PATH', '')}"
    # Enforce offline Cargo execution unconditionally during the local quality gate;
    # provision dependencies explicitly with `cargo fetch --locked` beforehand.
    env["CARGO_NET_OFFLINE"] = "true"
    res = subprocess.run(cmd, cwd=cwd, env=env, text=True, capture_output=True)
    out = (res.stdout + "\n" + res.stderr).strip()
    return res.returncode, out


def run_cmd(cmd: list[str], *, cwd: Path) -> tuple[StepStatus, str]:
    rc, out = run_subprocess(cmd, cwd=cwd)
    return ("PASS" if rc == 0 else "FAIL"), out


def check_hygiene(root: Path) -> tuple[StepStatus, str]:
    tracked = [p for p in git(["ls-files"], cwd=root).stdout.splitlines() if p]
    untracked = [
        p
        for p in git(["ls-files", "--others", "--exclude-standard"], cwd=root).stdout.splitlines()
        if p
    ]
    all_files = sorted(set(tracked + untracked))
    errors: list[str] = []
    for rel in all_files:
        name = Path(rel).name
        if name != ".env.example" and any(p.match(name) for p in FORBIDDEN_FILENAMES):
            errors.append(f"{rel}: forbidden secret filename")
            continue
        full = root / rel
        if not full.is_file():
            continue
        raw = full.read_bytes()
        if b"\x00" in raw:
            continue
        text = raw.decode("utf-8", errors="ignore")
        for label, pat in FORBIDDEN_CONTENT:
            if pat.search(text):
                errors.append(f"{rel}: matches forbidden secret pattern ({label})")
    if errors:
        return "FAIL", "\n".join(errors)
    return "PASS", f"scanned {len(all_files)} repository file(s)"


def check_dogfood_docs(root: Path, extra_args: list[str]) -> tuple[StepStatus, str]:
    if not (root / "doclint.toml").is_file():
        return "FAIL", "missing required root doclint.toml for dogfood check"
    cmd = ["cargo", "run", "--quiet", "--", "check", "--config", "doclint.toml", "--deny-warnings", *extra_args, "."]
    return run_cmd(cmd, cwd=root)


def check_dogfood_unused_config(root: Path) -> tuple[StepStatus, str]:
    if not (root / "doclint.toml").is_file():
        return "FAIL", "missing required root doclint.toml for dogfood check"
    cmd = ["cargo", "run", "--quiet", "--", "check", "--config", "doclint.toml", "--unused-config", "."]
    return run_cmd(cmd, cwd=root)


def check_dogfood_semantic(root: Path, *, diff_base: str | None) -> tuple[StepStatus, str]:
    if not (root / "doclint.toml").is_file():
        return "FAIL", "missing required root doclint.toml for dogfood check"
    cmd = ["cargo", "run", "--quiet", "--", "check", "--config", "doclint.toml", "--deny-warnings"]
    if diff_base is not None:
        cmd.extend(["--diff-base", diff_base])
    cmd.append(".")
    rc, out = run_subprocess(cmd, cwd=root)
    if rc == 0:
        return "PASS", out
    if rc == 75:
        notice = "Semantic check incomplete (exit 75): not a pass and not a finding. See the reason above."
        out = f"{out}\n{notice}" if out else notice
    return "FAIL", out


def resolve_merge_base(root: Path, rev: str = "HEAD", *, target: str | None = None) -> str | None:
    if target is not None:
        base_target = target
    else:
        base_ref = os.environ.get("GITHUB_BASE_REF", "").strip()
        base_target = f"origin/{base_ref}" if base_ref else "origin/main"
    res = git(["merge-base", rev, base_target], cwd=root, allow_failure=True)
    if res.returncode == 0 and res.stdout.strip():
        return res.stdout.strip()
    return None


def collect_changed_paths(root: Path, merge_base: str | None) -> set[str] | None:
    if merge_base is None:
        return None
    changed: set[str] = set()
    queries = (
        ["diff", "--name-only", f"{merge_base}...HEAD"],
        ["diff", "--name-only"],
        ["diff", "--cached", "--name-only"],
        ["ls-files", "--others", "--exclude-standard"],
    )
    for args in queries:
        res = git(args, cwd=root, allow_failure=True)
        if res.returncode != 0:
            return None
        changed.update(p for p in res.stdout.splitlines() if p)
    return changed


def is_doc_only_path(path: str) -> bool:
    # `README.md` edits select `full` mode.
    return path in ("AGENTS.md", "LICENSE") or path.startswith("docs/")


def required_mode_for_paths(paths: Iterable[str]) -> str:
    items = [p for p in paths if p]
    if not items:
        return "full"
    return "docs-only" if all(is_doc_only_path(p) for p in items) else "full"


def required_mode_for_commit(root: Path, rev: str) -> str:
    merge_base = resolve_merge_base(root, rev)
    if merge_base is None:
        return "full"
    res = git(["diff", "--name-only", f"{merge_base}...{rev}"], cwd=root, allow_failure=True)
    if res.returncode != 0:
        return "full"
    return required_mode_for_paths(res.stdout.splitlines())


def classify_mode(changed: set[str] | None, *, force_full: bool) -> str:
    if force_full or changed is None:
        return "full"
    return required_mode_for_paths(changed)


def run_steps(
    steps: list[tuple[str, Callable[[], tuple[StepStatus, str]]]],
    *,
    run_all: bool,
) -> bool:
    failed = False
    for name, fn in steps:
        t0 = time.monotonic()
        status, detail = fn()
        ms = int((time.monotonic() - t0) * 1000)
        summary = detail.splitlines()[-1] if status != "FAIL" and detail else ""
        print(f"  [{status}] {name} ({ms} ms)" + (f" — {summary}" if summary else ""))
        if status == "FAIL":
            failed = True
            if detail:
                print(detail)
            if not run_all:
                return True
    return failed


def main() -> int:
    try:
        flags = parse_flags(sys.argv[1:])
    except ValueError as exc:
        print(f"check.py: {exc}", file=sys.stderr)
        return 2

    root = Path(git(["rev-parse", "--show-toplevel"], cwd=Path.cwd()).stdout.strip())
    git_dir_raw = git(["rev-parse", "--git-dir"], cwd=root).stdout.strip()
    git_dir = Path(git_dir_raw) if Path(git_dir_raw).is_absolute() else (root / git_dir_raw).resolve()

    merge_base = resolve_merge_base(root, target=flags.diff_base)
    if flags.diff_base is not None and merge_base is None:
        print(f"check.py: could not resolve merge base for --diff-base '{flags.diff_base}'", file=sys.stderr)
        return 2
    changed = collect_changed_paths(root, merge_base)
    mode = classify_mode(changed, force_full=flags.force_full)
    merge_base_label = merge_base[:12] if merge_base else "UNKNOWN"
    has_cargo = (root / "Cargo.toml").is_file()

    scope_label = (
        "semantic-only"
        if flags.semantic_only
        else ("offline" if flags.no_semantic else "default")
    )
    print(f"doclint check: mode={mode} semantic={scope_label} merge_base={merge_base_label}")

    offline_steps: list[tuple[str, Callable[[], tuple[StepStatus, str]]]] = []
    if not flags.semantic_only:
        offline_steps.append(("hygiene", lambda: check_hygiene(root)))
        if mode == "full" and has_cargo:
            def cargo_step(*args: str) -> None:
                cmd = ["cargo", *args]
                offline_steps.append((" ".join(cmd), lambda: run_cmd(cmd, cwd=root)))

            cargo_step("fmt", "--all", "--check")
            portable = ("-p", "doclint", "--no-default-features")
            # Keep these invocations separate so workspace features cannot unify. The
            # eval harness needs the default, full-featured binary built last.
            for flags_set in (
                portable,
                (*portable, "--features", "native"),
                (*portable, "--features", "cli"),
                (*portable, "--features", "semantic"),
                ("-p", "doclint-wasm"),
                ("-p", "doclint"),
            ):
                cargo_step("clippy", *flags_set, "--all-targets", "--", "-D", "warnings")
                cargo_step("test", *flags_set)
        if mode == "full" and (root / "scripts" / "eval").is_dir():
            offline_steps.append(
                (
                    "eval harness tests",
                    lambda: run_cmd(
                        [sys.executable, "-m", "unittest", "discover", "-s", "scripts/eval", "-p", "test_*.py"],
                        cwd=root,
                    ),
                )
            )
        if has_cargo:
            offline_steps.append(("doclint (dogfood)", lambda: check_dogfood_docs(root, ["--no-semantic"])))
            offline_steps.append(("doclint (unused-config)", lambda: check_dogfood_unused_config(root)))
            if merge_base is not None:
                offline_steps.append(
                    (
                        "doclint (diff, offline)",
                        lambda: check_dogfood_docs(root, ["--no-semantic", "--diff-base", merge_base]),
                    )
                )

    semantic_steps: list[tuple[str, Callable[[], tuple[StepStatus, str]]]] = []
    if not flags.no_semantic and has_cargo:
        if merge_base is not None:
            semantic_steps.append(
                ("doclint (semantic, diff)", lambda: check_dogfood_semantic(root, diff_base=merge_base))
            )
        if merge_base is None or changed is None or "doclint.toml" in changed or flags.force_full:
            semantic_steps.append(
                ("doclint (semantic, full)", lambda: check_dogfood_semantic(root, diff_base=None))
            )

    if run_steps(offline_steps, run_all=flags.run_all):
        if semantic_steps:
            print("  [SKIP] Tier 3 semantic dogfood skipped after offline failure (0 requests sent)")
        return 1

    if run_steps(semantic_steps, run_all=flags.run_all):
        return 1

    if flags.no_semantic or flags.semantic_only or flags.diff_base is not None:
        print("Notice: partial or custom-base gate run; pass stamp not written.")
        return 0

    if merge_base is None:
        print(
            "Warning: could not resolve merge base against origin/main (diff-only checks were skipped); "
            "pass stamp not written. Run 'git fetch origin refs/heads/main:refs/remotes/origin/main' "
            "(add '--unshallow' in a shallow clone) and re-run 'python3 scripts/check.py'."
        )
        return 0

    # Stamp only when working tree is clean of unstaged/untracked changes
    unstaged = git(["diff", "--quiet"], cwd=root, allow_failure=True).returncode != 0
    untracked_res = git(["ls-files", "--others", "--exclude-standard"], cwd=root, allow_failure=True)
    untracked = untracked_res.returncode != 0 or bool(untracked_res.stdout.strip())
    if unstaged or untracked:
        print("Warning: working tree has unstaged or untracked files; pass stamp not written.")
        return 0

    tree = git(["write-tree"], cwd=root).stdout.strip()
    stamp_path = git_dir / "doclint-check-stamp.json"
    stamp_path.write_text(
        json.dumps({"tree": tree, "merge_base": merge_base, "mode": mode}, indent=2) + "\n",
        encoding="utf-8",
    )
    print(f"Pass stamp written for tree {tree[:12]} ({mode}).")
    return 0


if __name__ == "__main__":
    sys.exit(main())
