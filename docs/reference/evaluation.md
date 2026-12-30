# Evaluation Harness

Repeatable, zero-dependency CLI in `scripts/eval/doclint_eval.py` for evaluating `doclint` across real repositories, vaults, model families, and binary revisions.

## Isolation Rules

- Run blind agent evaluations in a directory **outside** the `doclint` repository (default `/tmp/doclint-evals/<name>-<timestamp>`) so parent directories never leak `doclint`'s own `AGENTS.md` or `doclint.toml`.
- Invoke the per-model trace launcher (`<run-dir>/bin/doclint-<model>`) rather than bare `doclint` so every CLI call is logged without altering stdout, stderr, or exit codes.
- A checkout's config cannot start Tier 3: every check the harness runs, and every agent `check` without a Tier 3 flag of its own, gets `--no-semantic` when the binary has that flag. The trace keeps the arguments as the agent wrote them.

## Commands

### 1. Prepare Isolated Checkouts & Trace Shims

Clones a pinned Git commit or copies a local repository/vault (skipping build directories such as `target`, `node_modules`, and `.venv`), creates a clean baseline commit per checkout, and generates trace shims and ready-to-use blind briefs:

```bash
python3 scripts/eval/doclint_eval.py prepare \
  --source https://github.com/org/repo.git \
  --rev <commit-sha> \
  --name repo-label \
  --models opus,fable,astra,glm-flash,deepseek,grok \
  --doclint-bin /path/to/doclint
```

`prepare` writes `<run-dir>/manifest.json`, per-model repos under `<run-dir>/repos/<model>`, executable wrappers under `<run-dir>/bin/doclint-<model>`, and briefs under `<run-dir>/briefs/<model>.md`.

### 2. Audit Completed Model Checkouts

Grades every model checkout against `manifest.json` on final `check --format json` verdict, dynamic built-in rule integrity (global and per-kind disables), live-target count (failing on zero live docs), diff traps against `base_rev` (including staged, committed, and untracked changes), multiset regression mutation recall, and CLI trace telemetry:

```bash
python3 scripts/eval/doclint_eval.py audit \
  --run-dir /tmp/doclint-evals/<run-id> \
  --forbid-diff 'regex-of-known-remedy-trap' \
  --out /tmp/doclint-evals/<run-id>/audit.json
```

Pass `--mutations mutations.json` to supply custom defect (`"expect_fail": true`) and decoy (`"expect_fail": false`) cases instead of the default live-doc mutations (broken relative link, broken `#anchor`, unclosed code fence).

### 3. Compare Before/After Snapshots

Diffs two `audit.json` snapshots (e.g., `v0.1.0` vs a candidate branch on the same pinned repo) while preserving `n/a` for absent fields such as `excused`:

```bash
python3 scripts/eval/doclint_eval.py compare before-audit.json after-audit.json
```

### 4. Zero-LLM Ecosystem Sweep

Diffs two `doclint` binaries across local repository checkouts by multiset `(code, file, identity)` findings and wall-clock latency, reporting command/config failures explicitly as `error`:

```bash
python3 scripts/eval/doclint_eval.py sweep \
  --bin-a /path/to/doclint-main \
  --bin-b /path/to/doclint-pr \
  --repo /path/to/repo1 --repo /path/to/repo2 \
  --out sweep.json
```

## Testing

Offline tests live in `scripts/eval/test_eval.py` and run automatically as part of `python3 scripts/check.py --full`:

```bash
python3 -m unittest discover -s scripts/eval -p 'test_*.py' -v
```
