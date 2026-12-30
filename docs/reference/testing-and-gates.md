# Testing and Local Quality Gates

Single source of rules for local checks, pass stamps, `pre-push` enforcement, and test hygiene in `dylanfetch/doclint`.

## Single Local Quality Gate (`python3 scripts/check.py`)

Run `python3 scripts/check.py` before pushing or starting review.

Both modes start with secret hygiene and finish with dogfood checks in two stages:

1. **Offline deterministic dogfood** (`cargo run --quiet -- check --config doclint.toml --deny-warnings --no-semantic .`, `--unused-config`, and `--no-semantic --diff-base <merge-base>` when a merge base exists), which must report zero errors, zero warnings, and zero unused config entries.
2. **Tier 3 semantic dogfood** (`cargo run --quiet -- check --config doclint.toml --deny-warnings --diff-base <merge-base> .`, using `[settings.semantic]` from `doclint.toml` and `.doclint/cache/`), plus a whole-tree semantic run when `doclint.toml` changed, `--full` is passed, or no merge base exists. On diffs with no doc changes, the diff check completes at `$0` with zero requests and no credentials required. Any prior offline failure skips Tier 3 with zero requests, even under `--all`.

The gate stops on the first failure unless given `--all`. Pass `--no-semantic` for offline checks only, `--semantic-only` for the Tier 3 steps alone, or `--diff-base <rev>` to override the diff base; none of those flags writes a push pass stamp. Cargo runs with `CARGO_NET_OFFLINE=true`; provision new dependencies first with `cargo fetch --locked`.

Full mode runs these steps between hygiene and dogfood.

1. Run `cargo fmt --all --check`.
2. Run `cargo clippy --all-targets -- -D warnings` and `cargo test` separately for each build. Start with `-p doclint --no-default-features`, then add each of `--features native`, `--features cli` and `--features semantic` individually. Check `-p doclint-wasm` on the host, then `-p doclint` with defaults so the full binary is available for evaluation.
3. Run `python3 -m unittest discover -s scripts/eval -p 'test_*.py'`.

- **Reader-based diff scoping:** Docs-only diffs (`AGENTS.md`, `LICENSE`, `docs/**`) run fast `docs-only` mode; any Rust, script, config, `README.md`, packaging, workflow, or test change — or any failed/unavailable Git diff or merge-base lookup — fails closed to `full` mode. Pass `--full` to force all suites and a whole-tree semantic check regardless of diff.
- **Committed or fully staged tree required for stamp:** When a full `python3 scripts/check.py` run (without `--no-semantic`, `--semantic-only`, or `--diff-base`) passes with a resolved merge base, no unstaged tracked changes (`git diff --quiet`), and no untracked non-ignored files, it writes a pass stamp to `<git-dir>/doclint-check-stamp.json` keyed to `(git write-tree, merge-base, mode)`.

## GitHub Workflows

- **`.github/workflows/ci.yml`** checks out full history (`fetch-depth: 0`), runs `python3 scripts/check.py --full --no-semantic`, and runs `python3 scripts/check.py --semantic-only` (or `--full --semantic-only` on `push`) with `.doclint/cache` cached whenever `OPENROUTER_API_KEY` is configured as a repository secret (emitting a notice when unset, such as on fork PRs). On `push`, both steps pass `--diff-base` using the validated event `before` SHA so diff-only rules inspect the pushed commit rather than comparing `HEAD` to `origin/main`. Its `wasm` job runs `python3 scripts/check-wasm.py`.
- **`.github/workflows/release.yml`** builds the release archive and runs it in older and newer Linux containers. A pull request that changes packaging stops there. A `v*` tag also publishes the GitHub Release, after confirming that the tag matches the version in `Cargo.toml` and is on `main`. The release notes are that version's section of [CHANGELOG.md](../../CHANGELOG.md) above GitHub's generated list, so the build fails without one, and on a tag also while its heading says `(unreleased)`: put the release date there first.
- **Version after a release:** the first PR that changes what users see raises the version in both `Cargo.toml` files and `Cargo.lock` and opens its changelog section, so builds of `main` never pass for the released version.
- Both pin one Rust toolchain in `RUSTUP_TOOLCHAIN`; raise the two together.

## `pre-push` Hook & WIP Checkpoint Override

`scripts/hooks/pre-push` (installed per-worktree via `bash scripts/install-hooks.sh`) enforces the local gate on every push:

1. Verifies that the pushed commit resolves a merge base against `origin/main` and matches a valid pass stamp from `python3 scripts/check.py` (tree, resolved merge base, and sufficient mode: `full` whenever non-doc files changed or Git diff lookup fails), refusing unstamped, unresolved-base, stale-base, or under-covered pushes with the exact remedy command.
2. **WIP checkpoint override (feature branches only):** Before a long operation, handoff, or expected usage limit, push an unvalidated checkpoint to a **non-`main`** branch by setting `CHECKPOINT_REASON="<what is incomplete>"`. Never allowed on `main`.

## Out-of-Gate Checks

Never call paid remote decision-model APIs or live network endpoints during `cargo test` or `scripts/eval`; keep unit, integration, and eval tests 100% offline (mock/local HTTP server or fixture parsing). For checks beyond the local gate, split them strictly by who can run them:

### Portable build and runtime (mandatory before handback when affected)

Whenever a PR changes `Cargo.toml`, `Cargo.lock`, `build.rs`, `src/**`, `crates/**`, or `scripts/check-wasm.py`, run `python3 scripts/check-wasm.py` on the final gated head before handback (and re-run if later fixes or `origin/main` merges touch those paths). Provision `rustup target add wasm32-unknown-unknown` and `cargo fetch --locked` first; the script runs offline to check the core, inspect both WASM normal and build dependency trees and the CLI-only tree, lint the adapter, and build its release module. This stays separate from the host gate.

When `crates/doclint-wasm/**`, `src/memory.rs`, or the standalone WASM contract changes, also run runtime verification on the built module: assert that `WebAssembly.Module.imports(mod)` is empty and instantiate with `{}`. Exercise the [Worker example](../../README.md#standalone-webassembly) in Node and, when available, local `workerd`. Expect `LNK002` on the unchanged index, then a pass after restoring the linked heading. Record the runtime results and module byte size.

### Agent-Runnable Live Checks (mandatory before handback when affected)

When a PR changes live OpenRouter HTTP, catalog/pricing parsing, or auth-exchange code (`src/semantic/client.rs`, `src/semantic/catalog.rs`, `src/semantic/auth.rs`), run these on the final gated head (after Round 2) before handing back:

1. **Live catalog check:** Run `cargo run --quiet -- models` (public, `$0`, no API key required) when catalog fetching, parsing, or model filtering changed.
2. **Live decision smoke check (when credentials are configured):** When changing remote inference/parsing code and `OPENROUTER_API_KEY` or stored `auth.json` is configured, run a minimal `--semantic` or `lint-rubric` smoke test capped at `--max-cost 0.01` and report exact model and spend in the PR body.

Fix anything broken, re-run `python3 scripts/check.py`, and re-verify before handback. Re-run if later fixes or `origin/main` merges change the affected code. Never classify a check you can run from the CLI as owner-only.

### Owner-Only Checks

Checks that genuinely require the owner's browser, credentials, or external accounts:

- **Interactive OpenRouter OAuth PKCE (`doclint auth login`):** Real browser redirect to OpenRouter's OAuth consent screen and callback exchange against the owner's OpenRouter account.
- **Paid OpenRouter inference smoke checks when unauthenticated:** Live `--semantic` or `lint-rubric` checks with `--max-cost 0.01` when `doclint auth status` reports no configured credentials in the agent environment.
- **External release/registry publishing:** Pushing a `v*` tag, which publishes a GitHub Release, or publishing to crates.io, PyPI, or npm. An agent may push the tag once the owner has authorized that release.

State plainly in the PR body what ran (at what head, plus exact model and spend for live inference) and what remains owner-only; never report an unrun check as passed. Whenever owner-only checks remain at handback, give the owner **short, concrete manual test steps**.

## Test Hygiene & Seeded-Failure Discipline

- **Seeded-failure proof (gate, linter, diagnostic & hook checks only):** Whenever adding, moving, or narrowing a quality-gate check (`scripts/check.py`), `doclint.toml` rule, lint/diagnostic, Git hook (`scripts/hooks/pre-push`), or a `doclint` built-in/custom linter rule (`kinds`, `pattern`, `vocabulary`, `path_refs`, `registry`, `generated`, `facts`, `file_url_roots`, `semantic` guards), prove it fires on a seeded defect (and for linter rules, stays clean on valid docs: code blocks, inline code, link URLs, template headings). Do **not** run manual code-mutation rituals on routine product unit tests.
- **Test once at the right layer:** Keep unit-level edge cases in unit tests and end-to-end CLI/exit-code contracts in concise integration tests; avoid duplicating the same matrix at both layers or appending kitchen-sink `roundN_regressions_*` functions.
- **Keep fixtures 100% generic:** Never commit private data, real client names, personal vault notes, or credentials into `tests/` or example fixtures.
