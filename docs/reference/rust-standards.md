# Rust Coding Standards

Concise Rust standards for `dylanfetch/doclint`, grounded in the **Microsoft Pragmatic Rust Guidelines** and **Official Rust API Guidelines** and backed mechanically by `[lints]` in `Cargo.toml` and `clippy.toml`.

## 1. Model Data Cleanly First ("Parse, Don't Validate")

- **Compile once at the boundary:** `CompiledPolicy::compile` validates and compiles globs, regexes, selectors, and settings sets once. Rules and checkers take compiled values, never raw deserialized `Config`.
- **Make illegal states unrepresentable:** Use enums (`Verdict`, `SemanticOutcome`, `RuleSummary`, `Position`, `LinkOutcome`, `FrontmatterState`) instead of parallel booleans + `Option<String>` prefixes.
- **Single source of truth for vocabularies:** Define config enum spellings once so serde, `Display`, and `doclint schema` stay in sync by construction.
- **Domain newtypes over bare primitives:** Use small newtypes (`RepoPath`, `RuleId`, `Position`) at module boundaries instead of passing raw `String`s or `(usize, usize)` pairs everywhere.

## 2. Module, Function & Ownership Discipline

- **Focused modules and functions:** Split distinct concerns into small files (`src/rules/custom/<primitive>.rs`, `src/markdown/<concern>.rs`) and focused helper functions — never build 500+ line mega-functions or 2,000-line catch-all files.
- **One owner per concern:** Never duplicate link parsing, path normalization, `--file` selection, selector matching, or finding sorting across modules.
- **Idiomatic borrowing:** Accept `&str`, `&[T]`, and `&Path` in function parameters instead of `&String`, `&Vec<T>`, or unnecessary owned clones. Keep `pub` visibility as narrow as needed.

## 3. Safety, Errors & Lints (Mechanically Enforced)

Enforced by `Cargo.toml` `[lints]` + `clippy.toml` on every `python3 scripts/check.py` run:
- `unsafe_code = "forbid"` — pure safe Rust throughout.
- `clippy::pedantic` enabled (`-D warnings`), with only genuinely noisy doc/naming pedantic lints allowed.
- No `.unwrap()`, `panic!`, `todo!`, `unimplemented!`, or `dbg!` in production code (`src/` outside `#[cfg(test)]`); propagate errors via `Result` or handle `Option` explicitly.
- No `println!` / `eprintln!` in library code (`src/lib.rs` and submodules); only `src/main.rs` writes to stdout/stderr.
- No bare `#[allow(...)]` — use `#[expect(..., reason = "...")]` only when unavoidable, and never to silence `too_many_arguments` (introduce a struct instead).

## 4. Test Discipline

- **Test each invariant once at the lowest layer that proves it:** Pure parsing, slugging, path math, git helpers, baseline encoding, and HTTP/budget accounting belong in focused unit tests. End-to-end rule behavior, CLI flags, exit codes, and JSON output belong in concise integration tests.
- **No kitchen-sink regression dumps:** Add regression cases to the cohesive test for that rule or module — never append 300-line `roundN_regressions_*` functions or re-test the same unit matrix a second time through the CLI.
