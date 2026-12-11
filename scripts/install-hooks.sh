#!/usr/bin/env bash
set -euo pipefail

ROOT="$(git rev-parse --show-toplevel)"
chmod +x "$ROOT/scripts/check.py" "$ROOT/scripts/hooks/pre-push" "$ROOT/scripts/install-hooks.sh"
git -C "$ROOT" config extensions.worktreeConfig true
git -C "$ROOT" config --worktree core.hooksPath scripts/hooks
echo "Installed per-worktree pre-push hook at scripts/hooks"
