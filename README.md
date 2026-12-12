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

Without a `doclint.toml`, every command uses zero-config defaults. Command failures exit `1`.

## Status

`v0.1` is currently being built from the ground up — see [docs/architecture.md](docs/architecture.md) for the data model, rule contracts, and distribution design, and [AGENTS.md](AGENTS.md) for contributor and agent workflow rules.
