#!/usr/bin/env python3
"""Single fail-fast local quality gate for doclint.

Usage:
  python3 scripts/check.py           # fail-fast, reader-based fast path for docs-only diffs
  python3 scripts/check.py --all     # run all steps even after a failure
  python3 scripts/check.py --full    # run all suites regardless of diff
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

ARGS = set(sys.argv[1:])
RUN_ALL = "--all" in ARGS or "--no-fail-fast" in ARGS
FORCE_FULL = "--full" in ARGS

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


def git(args: list[str], *, cwd: Path, allow_failure: bool = False) -> subprocess.CompletedProcess[str]:
    res = subprocess.run(["git", *args], cwd=cwd, text=True, capture_output=True)
    if res.returncode != 0 and not allow_failure:
        raise RuntimeError(f"git {' '.join(args)} failed: {res.stderr.strip()}")
    return res


def run_cmd(cmd: list[str], *, cwd: Path) -> tuple[bool, str]:
    env = os.environ.copy()
    cargo_bin = str(Path.home() / ".cargo" / "bin")
    if cargo_bin not in env.get("PATH", ""):
        env["PATH"] = f"{cargo_bin}:{env.get('PATH', '')}"
    # Enforce offline Cargo execution unconditionally during the local quality gate;
    # provision dependencies explicitly with `cargo fetch --locked` beforehand.
    env["CARGO_NET_OFFLINE"] = "true"
    res = subprocess.run(cmd, cwd=cwd, env=env, text=True, capture_output=True)
    out = (res.stdout + "\n" + res.stderr).strip()
    return res.returncode == 0, out


def check_hygiene(root: Path) -> tuple[bool, str]:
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
        return False, "\n".join(errors)
    return True, f"scanned {len(all_files)} repository file(s)"


def check_dogfood_docs(root: Path) -> tuple[bool, str]:
    if not (root / "doclint.toml").is_file():
        return True, "doclint.toml not configured yet (bootstrap stage)"
    cmd = ["cargo", "run", "--quiet", "--", "check", "."]
    return run_cmd(cmd, cwd=root)


def resolve_merge_base(root: Path) -> str:
    for ref in ("origin/main", "main"):
        res = git(["merge-base", "HEAD", ref], cwd=root, allow_failure=True)
        if res.returncode == 0 and res.stdout.strip():
            return res.stdout.strip()
    head = git(["rev-parse", "HEAD"], cwd=root, allow_failure=True)
    return head.stdout.strip() if head.returncode == 0 else "EMPTY"


def is_doc_only_path(path: str) -> bool:
    # `README.md` is validated directly by contract tests once CLI exists, so edits select `full`.
    return path in ("AGENTS.md", "LICENSE") or path.startswith("docs/")


def classify_mode(root: Path, merge_base: str) -> str:
    if FORCE_FULL:
        return "full"
    changed: set[str] = set()
    if merge_base != "EMPTY":
        res = git(["diff", "--name-only", f"{merge_base}...HEAD"], cwd=root, allow_failure=True)
        changed.update(p for p in res.stdout.splitlines() if p)
    for args in (["diff", "--name-only"], ["diff", "--cached", "--name-only"], ["ls-files", "--others", "--exclude-standard"]):
        res = git(args, cwd=root, allow_failure=True)
        changed.update(p for p in res.stdout.splitlines() if p)
    if not changed:
        return "full"
    return "docs-only" if all(is_doc_only_path(p) for p in changed) else "full"


def main() -> int:
    root = Path(git(["rev-parse", "--show-toplevel"], cwd=Path.cwd()).stdout.strip())
    git_dir_raw = git(["rev-parse", "--git-dir"], cwd=root).stdout.strip()
    git_dir = Path(git_dir_raw) if Path(git_dir_raw).is_absolute() else (root / git_dir_raw).resolve()

    merge_base = resolve_merge_base(root)
    mode = classify_mode(root, merge_base)
    has_cargo = (root / "Cargo.toml").is_file()

    print(f"doclint check: mode={mode} merge_base={merge_base[:12]}")

    steps: list[tuple[str, object]] = [
        ("hygiene", lambda: check_hygiene(root)),
    ]
    if mode == "full" and has_cargo:
        steps.extend([
            ("cargo fmt --check", lambda: run_cmd(["cargo", "fmt", "--check"], cwd=root)),
            ("cargo clippy", lambda: run_cmd(["cargo", "clippy", "--all-targets", "--", "-D", "warnings"], cwd=root)),
            ("cargo test", lambda: run_cmd(["cargo", "test"], cwd=root)),
        ])
    if has_cargo:
        steps.append(("doclint (dogfood)", lambda: check_dogfood_docs(root)))

    failed = False
    for name, fn in steps:
        t0 = time.monotonic()
        ok, detail = fn()
        ms = int((time.monotonic() - t0) * 1000)
        status = "PASS" if ok else "FAIL"
        summary = detail.splitlines()[-1] if ok and detail else ""
        print(f"  [{status}] {name} ({ms} ms)" + (f" — {summary}" if summary else ""))
        if not ok:
            failed = True
            if detail:
                print(detail)
            if not RUN_ALL:
                return 1

    if failed:
        return 1

    # Stamp only when working tree is clean of unstaged/untracked changes
    unstaged = git(["diff", "--quiet"], cwd=root, allow_failure=True).returncode != 0
    untracked = bool(git(["ls-files", "--others", "--exclude-standard"], cwd=root).stdout.strip())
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
