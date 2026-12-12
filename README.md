# doclint

Fast, agent-first Markdown linter and typechecker for code repositories and Obsidian vaults.

- **Homepage:** https://doclint.dev
- **License:** [MIT](LICENSE)
- **Language:** Rust (single native binary with no runtime dependencies; Git-aware checks such as `--diff-base` call the `git` executable)

## Three-Tier Engine

| Tier | Checks | Latency / Cost | Default |
| --- | --- | --- | --- |
| **Tier 1** | Single-doc AST, unclosed fences, heading IDs, per-field YAML frontmatter schemas, `[[kinds]]`, regex patterns, controlled vocabulary | Milliseconds, `$0`, offline | On |
| **Tier 2** | Whole-corpus relative links, `#heading`/`#anchor` candidates, Obsidian `[[wikilinks]]`/`![[embeds]]`/`#^block-ids`, mapped `file://` roots, backticked repo paths, registries, generated blocks, typed cross-doc facts, frozen scopes | Milliseconds, `$0`, offline | On |
| **Tier 3** | Opt-in calibrated binary (`noul`) decision models (`--semantic`, `lint-rubric`) with split `inference_sha256` caching, hard `--max-cost` caps, non-subscription guardrails, and 5 context modes | Cached `$0` on replay; local loopback or OpenRouter | Opt-in |

## Commands

| Command | What it does |
| --- | --- |
| `doclint schema [section] [--format json]` | Describes `doclint.toml`: all sections, or one section's keys with an example; `--format json` prints JSON Schema |
| `doclint rules [--config PATH] [--format json]` | Lists built-in and custom rules with their effective state (`on`, `conditional`, `off`) under `./doclint.toml` |
| `doclint init [--path PATH]` | Writes a starter `doclint.toml`; never overwrites an existing file |
| `doclint check [ROOT] [flags]` | Lints the Markdown documents below `ROOT` (default `.`) with the built-in rules and the custom rules of `doclint.toml` |

Without a `doclint.toml`, every command uses zero-config defaults. Command failures exit `1`.

## `doclint check`

`check` runs the built-in rules (`STR001`–`STR005`, `LNK001`–`LNK004`, `FMT001`–`FMT005`, `KND001`–`KND002`, `FRZ001`) and the custom `[[rules.pattern]]`, `[[rules.vocabulary]]`, `[[rules.path_refs]]`, `[[rules.registry]]`, `[[rules.generated]]`, and `[[rules.facts]]` rules of `doclint.toml`, which check `live` documents and report under their own `id`; `doclint rules` shows which are on and `doclint schema rules.<family>` describes each family. `[[rules.semantic]]` rules are listed and matched to files but not executed yet.

| Flag | Effect |
| --- | --- |
| `--format text\|json` | Report syntax. Every finding carries code, severity, file, position, message, remedy, and identity; whole-document findings have no line or column |
| `--summary` | Print only the counts and the verdict |
| `--deny-warnings` | Exit `1` instead of `2` when warnings are the only findings |
| `--file PATH` (repeatable) | Lint only these files, relative to `ROOT` |
| `--diff-base REV` | Lint only files changed since the merge base with `REV`, and report changed `frozen` documents (`FRZ001`) |
| `--write-baseline PATH` | Record every current finding in `PATH` and exit `0` |
| `--baseline PATH` | Hide the findings recorded in `PATH`; only new findings are reported and counted |
| `--list-files` | Print the files that would be linted, without parsing them |
| `--explain` | Show the selected files per kind and what every rule runs on; add `--list-files` to expand the counts into paths |

**Exit codes:** `0` no findings, `1` errors (or warnings under `--deny-warnings`) and command failures, `2` warnings only. The report is printed on stdout even when the lint fails.

**Baselines** hold one `code|file|identity` line per accepted finding and never a line number, so moving text does not invalidate them. A line hides one occurrence: a second identical finding in the same file is reported. A malformed baseline is rejected before any document is read.

## Status

`v0.1` is currently being built from the ground up — see [docs/architecture.md](docs/architecture.md) for the data model, rule contracts, and distribution design, and [AGENTS.md](AGENTS.md) for contributor and agent workflow rules.
