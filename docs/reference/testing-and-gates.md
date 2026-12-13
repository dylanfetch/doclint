# Testing and Local Quality Gates

Single source of rules for local checks, pass stamps, `pre-push` enforcement, and test hygiene in `dylanfetch/doclint`.

## Single Local Quality Gate (`python3 scripts/check.py`)

Run `python3 scripts/check.py` before pushing or starting review.

- **Fail-fast order & offline Cargo enforcement:** Runs fast decisive checks first — secret hygiene, then (in `full` mode) `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` (enforcing `[lints]` from `Cargo.toml` and `clippy.toml`), `cargo test`, and `eval harness tests` (`python3 -m unittest discover -s scripts/eval -p 'test_*.py'`), and finally, in both modes, `doclint (dogfood)`: `cargo run --quiet -- check .` lints this repository's own docs under the root `doclint.toml` and must report zero errors and zero warnings — stopping on the first failure (pass `--all` to run every step). Cargo steps run with `CARGO_NET_OFFLINE=true` unconditionally; provision dependencies beforehand with `cargo fetch --locked` when adding crates.
- **Reader-based diff scoping:** Docs-only diffs (`AGENTS.md`, `LICENSE`, `docs/**`) run fast `docs-only` mode; any Rust, script, config, `README.md`, packaging, workflow, or test change — or any failed/unavailable Git diff or merge-base lookup — fails closed to `full` mode. Pass `--full` to force all suites regardless of diff.
- **Committed or fully staged tree required for stamp:** When `python3 scripts/check.py` passes with no unstaged tracked changes (`git diff --quiet`) and no untracked non-ignored files, it writes a pass stamp to `<git-dir>/doclint-check-stamp.json` keyed to `(git write-tree, merge-base, mode)`.

## `pre-push` Hook & WIP Checkpoint Override

`scripts/hooks/pre-push` (installed per-worktree via `bash scripts/install-hooks.sh`) enforces the local gate on every push:

1. Verifies that the pushed commit tree matches a valid pass stamp from `python3 scripts/check.py` with sufficient mode (`full` whenever non-doc files changed or Git diff/merge-base lookup fails), and refuses unstamped or under-covered pushes with the exact remedy command.
2. **WIP checkpoint override (feature branches only):** Before a long operation, handoff, or expected usage limit, push an unvalidated checkpoint to a **non-`main`** branch by setting `CHECKPOINT_REASON="<what is incomplete>"`. Never allowed on `main`.

## Out-of-Gate Checks

- **Live Tier 3 decision-model API tests:** Never call paid remote decision-model APIs during default `cargo test` or `python3 scripts/check.py`. Keep unit/integration tests 100% offline (mock/local HTTP server or fixture parsing). When changing remote HTTP/parsing code, run a tiny manual smoke test with `--max-cost 0.01` and report exact spend and model in the PR body.

## Test Hygiene & Seeded-Failure Discipline

- **Seeded-failure proof:** Every built-in rule and every customizable primitive (`kinds`, `pattern`, `vocabulary`, `path_refs`, `registry`, `generated`, `facts`, `file_url_roots`, `semantic` guards) must have both a positive seeded-defect test proving it fires with the expected code/remedy and a negative clean-doc test proving zero false positives (code blocks, inline code, link URLs, template headings).
- **Test once at the right layer:** Keep unit-level edge cases in unit tests and end-to-end CLI/exit-code contracts in concise integration tests; avoid duplicating the same matrix at both layers or appending kitchen-sink `roundN_regressions_*` functions.
- **Keep fixtures 100% generic:** Never commit private data, real client names, personal vault notes, or credentials into `tests/` or example fixtures.
- **Tag defect fixes with `Found-by:`:** End every correctness or crash fix commit with a `Found-by: <review|unit-test|integration-test|ci|operator>` trailer in the final trailer block, and preserve it on squash merges.
