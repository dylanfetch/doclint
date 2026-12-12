# Architecture & v0.1 Design

`doclint` (https://doclint.dev, MIT) is a single-binary, agent-first Rust linter and typechecker for Markdown code repositories and Obsidian knowledge vaults. It is designed to be **fast** (millisecond deterministic checks), **simple**, and **effortlessly customizable by AI agents** through a clean, self-describing `doclint.toml`.

## Design Principles

1. **100% generic OSS core:** Zero repo-specific or vault-specific logic in Rust code. Universal Markdown/link/frontmatter/structure checks are built-in; domain conventions are declared in `doclint.toml` via small composable primitives.
2. **Model data accurately first:** Every rule, config policy, workspace index, link occurrence, semantic outcome, and diagnostic is modeled as a typed value so the logic acting on it stays flat, simple, and free of stringly-typed glue.
3. **Compiler-grade feedback for agents:** Every diagnostic carries `(code, severity, file, position, message, remedy, identity)` with exact 1-line fixes and candidate suggestions. Collect-all in one pass (broken frontmatter never suppresses body checks).
4. **Self-describing & introspectable:** Agents configure `doclint` from `doclint schema [section]` (human/agent-readable keys with a concise TOML example per section + `--format json` JSON Schema), `doclint rules`, `doclint init`, and `--explain` / `--list-files`.
5. **Content rules, never line-count caps:** Enforce structural, semantic, and scoping invariants (`live` / `archive` / `frozen`), never arbitrary line-count ceilings.
6. **Zero-ceremony adoption on legacy repos:** Zero-config defaults work out of the box; `--diff-base <merge-base>` and item-identity baselines (`code|file|identity`, never line numbers) let existing repos enforce zero new regressions immediately.

## Three-Tier Engine

| Tier | Role | Latency / Cost | Default |
| --- | --- | --- | --- |
| **Tier 1** | Single-doc AST, per-field frontmatter schemas, structure, patterns & vocabulary | `< 15 ms`, `$0`, offline | On |
| **Tier 2** | Whole-corpus link/anchor/wikilink graph, mapped `file://` roots, repo paths, registries, generated blocks, typed facts, frozen scopes | `< 100 ms`, `$0`, offline | On |
| **Tier 3** | Calibrated binary (`noul`) decision-model semantic checks (`--semantic` / `lint-rubric`) | `~400 ms` remote or `~8 ms` local GPU, cached `$0` on replay | Opt-in |

## Core Data Model

Keep dependencies lean (`pulldown-cmark`, `ignore`, `rayon`, `regex`, `globset`, `serde`, `serde_json`, `toml`, `saphyr`, `sha2`, `strsim`, `clap`, `ureq` with rustls, `unicode-normalization`, `html-escape` — no `tokio`, no OpenSSL) so incremental `cargo check` stays fast and release binaries stay small and standalone.

### 1. Single-Source Enum Vocabularies
- Exhaustive, zero-dependency declarations for `SluggerDialect` (`gfm`, `toc`), `DocScope` (`live`, `archive`, `frozen`), `Severity` (`error`, `warning`), `SemanticMode` (`doc`, `diff`, `linked_pair`, `shared_entity_pair`, `claim_citation`), and `FrontmatterType` (`string`, `int`, `float`, `number`, `bool`, `list`, `map`, `date`).
- Serde spellings, display strings, `doclint schema` text, and JSON Schema all derive from the same variant table.

### 2. Typed `CompiledPolicy` (`doclint.toml`)
- `CompiledPolicy::compile` is the **sole** config validation path (used by all commands, including `doclint models`). The strict serde input types are private to `src/config/`, so rules and checkers never read raw deserialized config or compile regexes/globsets at run time. Only a missing default `doclint.toml` yields zero-config defaults; an unreadable, malformed, or contradictory config is an error.
- **`doclint schema` is the key-level contract:** every accepted table and key is declared once in `src/schema.rs`, and a test compares each section with the keys the parser accepts and compiles every example.
- **`[settings]` compiled once:** Safe default ignores (`.git/**`, `node_modules/**`, `target/**`, `.venv/**`, `.venv-ci/**`, `dist/**`, `build/**`, `__pycache__/**`), `extend_ignore` (appends) vs explicit `ignore` (overrides), `ignore_set`, `dir_prune_set`, `include_set`, `slugger`, `external_schemes`, `reserved_heading_ids`, normalized `root_link_base`, and `file_url_roots` (normalized URL path prefix → lint root, in-repo directory, or external directory, resolved lexically with filesystem checks deferred). `dir_prune_set` only covers ignore globs that name an entire subtree (`dir/**`).
- **Compile-time selector resolution:** `select` and `ignore_rules` (global and per-kind) share one resolver supporting `"ALL"`, exact rule IDs, and prefixes matching at least one built-in or configured custom rule. Empty or zero-match selectors fail at config load. Global `select` distinguishes unset (`None`, default-enabled rules) from explicit `Some(RuleSet)`. Precedence: `ignore_rules` (global or kind) always wins, a kind's `select` replaces the global `select`, and custom rules are on unless deselected. No redundant link-toggle booleans (`allow_wikilinks` / `disallow_absolute_links` are not included — use `ignore_rules`).
- **Document kinds (`[[kinds]]`):** Unique `name` + `files` globs → `scope` (`live` | `archive` | `frozen`), `required_headings`, `required_phrases`, per-kind `select`/`ignore_rules`, and per-field frontmatter schema. The first kind whose `files` match classifies a document; unmatched documents are `live`:
  - `[kinds.frontmatter]` owns schema-level `required_block`, `allow_unknown` (default `true`; set `false` for closed-world `FMT003` unknown-key warnings), `conditionals`, `dir_date_matches`, and compiled `filename_pattern`.
  - `[kinds.frontmatter.fields.<name>]` holds every per-field constraint in one place (`required`, `type: FrontmatterType`, `enum`, `aliases`, `csv`, compiled `pattern`, `deprecated`). Deprecated fields are excluded from typo suggestions; contradictory specs (`deprecated` + `required`, `csv` + non-string `type`, an alias colliding with a field or another alias) fail at compile time. `pattern` and `filename_pattern` match the whole value (`\A(?:…)\z`).
- **Typed custom rules (`[[rules.*]]`):** Each rule family compiles into one struct owning its header (unique `id`, `severity`, optional `message`/`remedy`), `files`/`exclude` document matcher, and precompiled regexes/globs (no parallel arrays, no `rule_idx`).
  - `[[rules.pattern]]`: AST-aware regex ban or requirement over the original body bytes; granular `exclude_code_blocks` (default `true`), `exclude_inline_code` (default `true`), `exclude_urls` (default `true`; link destinations, wikilink targets, and bare URLs — link text stays searchable). A match belongs to the text it starts in, so skipped spans never invent line or word boundaries.
  - `[[rules.vocabulary]]`: Inline `{ prefer, avoid }` entries (compiled once) or lazy `from_markdown` glossary (`**Term**: ... _Avoid_: ...`, compiled once per run and only when the rule applies to a target; a malformed or avoid-less glossary fails the run), rule-local `skip`, preferred-phrase guarding, plus `exclude_code_blocks` (default `true`) and `exclude_inline_code` (default `true`). URLs are always skipped.
  - `[[rules.path_refs]]`: Inline backticked repo paths, optional `prefix_roots` monorepo shorthand table (longest matching prefix wins at a path boundary, root-escape rejected), `check_dirs`, `fenced_flags`, placeholder filtering, and single-pass batched `git check-ignore --stdin -z` across all documents and rules: only Git-ignored paths are exempt, and outside a work tree every path is checked.
  - `[[rules.registry]]`: Bidirectional parity between a filesystem glob and links (or stems via `match_by_stem`) in a Markdown index doc: every source file needs a resolved body link, and every body file link must lead to an existing file. Findings are reported only when the index is a lint target.
  - `[[rules.generated]]`: Marker-bounded generated section presence (whole marker lines outside code), non-emptiness, and percent-decoded `source_glob` completeness over the links stored inside the section.
  - `[[rules.facts]]`: Compiles into a non-empty list of typed checks (`ForeignKey`, `RequireLinks`, `ForbidTargetFrontmatter { fields, replacement_field }`, `ForbidLinksTo`, `RequireInboundFrom`, `DateOrder`, `DateWithinLinked`), one per declared check key, each declaring whether it needs outbound links, target frontmatter, or inbound linkers; the loader reads only the linked or linking documents an active check needs, and a document's links to itself never count. Setting `target_replacement_field` without `forbid_target_frontmatter` or declaring zero checks fails at compile time.
  - `[[rules.semantic]]`: Compiles into a mode-tagged enum owning only the globs that mode uses; misplaced mode globs fail at compile time.

### 3. Rule Registry as Values (`BuiltinRule` / `RuleId`)
- `BUILTIN_RULES` owns each built-in rule's `BuiltinRule` ID, tier, required `DocScope` (`Live`, or `Frozen` for `FRZ001`), default enablement, default severity, summary, and applicability predicate. Checkers take severity from the registry.
- One shared per-path applicability query replaces repeated `scope == Live && enabled && matches` checks.
- One 3-state summary enum (`On`, `Conditional { detail }`, `Off { reason }`) is shared by `doclint rules` and `--explain` so an active rule can never carry a `disabled_reason`.
- `--explain` includes a `kinds:` scope breakdown (matched counts per kind + unclassified) and keeps per-rule text compact by default, expanding full per-rule file lists only with `--explain --list-files`.

### 4. Staged Workspace Loader & Parse-Once Link Graph
- **Staged loader** shared by `check` and `lint-rubric`: `Selection` (targets, changed files, frozen changed paths, single-owner `--file` scoping) → `PathIndex` (normalized `RepoPath` keys, file set, stem/name maps, disk/directory existence checks, wikilink resolution) → `LoadedDocs` (parallel target parse + command-specific lazy extra-doc parse). `--list-files` without `--explain` stops before parsing.
- **Markdown & Frontmatter parser (`src/markdown/`):** `pulldown-cmark` AST with UTF-8 `LineIndex`, collect-all YAML 1.2 frontmatter (`saphyr`, each top-level entry storing `(value, line)`), `gfm` and `toc` heading sluggers, HTML `<a id|name>` anchors, Obsidian `[[wikilinks]]`/`![[embeds]]`/`^block-ids`, `STR005` unclosed fenced code tracking, `claim_units`, and byte spans on parsed links/wikilinks.
- **Parse-once, resolve-once link occurrences (`LinkOccurrence`):** Link destinations are split/decoded once and resolved once per parsed document against `(&PathIndex, &CompiledPolicy)` into typed occurrences carrying origin (`BodyLink`, `BodyWikilink`, `FrontmatterWikilink`), position + byte span, link kind (`Link`, `Image`, `Wikilink`, `Embed`), and typed outcome (ordered wikilink candidates, unresolved wikilink target, missing repo target with decoded path, escapes root, mapped or unmounted `file:` URL with orthogonal unencoded-space check and deferred external mount `stat` in `LNK001`). Autolink `<file:///...>` is classified before skipping autolinks. All link rules, preloaders, registry, generated blocks (filtered by byte span without reparsing), facts, and semantic context builders read stored occurrences.

### 5. Built-In Rules, Typed Outcomes & Diagnostics
- **Links (`LNK*`):** `LNK001` broken relative/mapped-file link (moved-file or fuzzy remedy), `LNK002` broken `#anchor` (always reports nearest candidates or anchor count/sample + unclosed-fence hint), `LNK003` disallowed absolute local link, `LNK004` broken Obsidian `[[wikilink]]`/`![[embed]]`/`#heading`/`#^block-id`.
- **Structure (`STR*`):** `STR001` duplicate custom heading ID or reserved layout ID collision, `STR002` empty ghost heading, `STR003` raw HTML (opt-in), `STR004` body H1 (opt-in), `STR005` unclosed fenced code block at EOF (default on).
- **Frontmatter & Kinds (`FMT*`, `KND*`, `FRZ*`):** `FMT001`–`FMT005`, `KND001`–`KND002`, `FRZ001`.
- **Custom rules (`src/rules/custom/`):** `check` runs the six deterministic families on `live` lint targets after the built-ins and merges their findings into the same sorted report and baseline flow. Each finding carries the rule's own `id` and `severity`, and its `message`/`remedy` overrides replace the family's default wording independently. `[[rules.semantic]]` stays Tier 3 and is not executed by `check`.
- **Typed `Finding`, `Position`, & `FindingIdentity`:** Named/builder construction (no positional string soup); `Position::Document` omits `:line:col` in text and omits `line`/`col` in JSON; `FindingIdentity` enum encodes unambiguously at the baseline boundary with one deterministic ordering shared by reports and occurrence-counted baselines.
- **Typed `Verdict` & `SemanticOutcome`:** `Verdict` (`Pass`, `Warn`, `Fail`, `Incomplete`) drives text, JSON, and exit codes (`0` pass, `1` error or warning under `--deny-warnings`, `2` warn, `75` incomplete Tier 3). `SemanticOutcome` (`Complete` vs `Incomplete { reason, detail, billing_uncertain }`) shared by `CheckReport` and `RubricReport`.

### 6. Tier 3 — Calibrated Decision-Model Engine (`--semantic`, `lint-rubric`, `models`)

**Shipped: the decision boundary (`src/semantic/`) and `doclint models`.** Nothing in it assembles context, interprets a score, or enforces a budget.
- **`ModelId`:** the non-subscription guard is its only constructor, so catalog rows, lookups, and inference share one case-normalized blocklist of subscription or agent-only provider namespaces and whole-token markers.
- **`Endpoint`:** a bare `scheme://host[:port]` origin classified as `OpenRouter` (exactly `https://openrouter.ai` on port 443), `Remote` (any other HTTPS origin), or `Loopback` (`127.0.0.1`, `localhost`, `[::1]`; the only hosts allowed plain HTTP). The class decides everything origin-scoped: only `OpenRouter` inference receives the `OPENROUTER_API_KEY` bearer, every non-loopback request sends `provider.data_collection = "deny"`, and loopback requests bypass proxies.
- **`DecisionRequest` → `InferenceKey`:** one binary `noul` question (`questions.defect`) with contrastive `criteria = { true = "...", false = "..." }` about one assembled state. `inference_sha256` hashes a versioned, length-prefixed serialization of the endpoint origin, model, question, instructions, both criteria, state, and privacy policy; rule identity, severity, thresholds, budgets, prices, and credentials are not inputs.
- **`DecisionClient`:** `catalog` is a public, credential-free `GET /api/v1/models?output_modalities=decisions`; `decide` is exactly one `POST /api/alpha/decisions`. Each request uses a fresh `ureq` agent with a time budget, a response size cap, `max_redirects(0)`, no connection reuse, and no retries, and accepts only a `2xx` response holding a `noul` score in `[0, 1]` with whole token counts. `ClientError { stage, failure }` is fixed vocabulary plus a status code (never a URL, header, body, state, credential, or transport message) and maps to `SemanticOutcome::Incomplete`: local rejections are `precondition_failed`, and any failure after an inference `POST` was dispatched is `billing_uncertain`.
- **`Catalog`:** keeps entries that produce `decisions` on the decisions route and pass the model guard. Prices are exact `Picodollars` (`1e-12` USD); a model is `ModelPricing::Quotable(Rates)` or `Unavailable { reason }`, so one unquotable entry never hides the rest, and `quote` returns a checked upper bound from token bounds or a typed `QuoteError`.
- **`DecisionCache` and `resolve`:** `.doclint/cache/decisions.jsonl` holds one `{v, inference_sha256, noul}` record per line. A missing file is empty, an invalid complete record is an error rather than a miss, and an unterminated final fragment is ignored on read and truncated under an exclusive file lock before the next append. `resolve` replays a hit without any request, never records a failure, and reports a failed cache write beside the decision instead of resending.

**Not wired yet: execution.** `check --semantic` and `lint-rubric` will assemble the five deterministic context modes (`doc`, `diff`, `linked_pair`, `shared_entity_pair`, and paragraph/bullet-level `claim_citation`), prove token bounds, reserve the catalog quote against a hard `--max-cost` cap before each dispatch, interpret scores into findings, and exit `75` fail-closed when a run is incomplete.

## Module Map

Keep modules focused by domain (avoid multi-thousand-line catch-alls):
- `src/config/` — private strict TOML input (`raw.rs`), single-source enums (`enums.rs`), shared glob/regex matchers (`matchers.rs`), `settings.rs`, `kinds.rs`, selector resolution (`selector.rs`), custom rule families (`custom.rs`, `facts.rs`, `semantic.rs`), and `CompiledPolicy` with the per-document query and rule summaries (`policy.rs`).
- `src/schema.rs` — single-source `doclint schema` text & JSON Schema output.
- `src/init.rs` — `doclint init` starter config, created exclusively.
- `src/markdown/` — `LineIndex`, YAML frontmatter extraction, AST/link/wikilink/fence/claim-unit parser, sluggers.
- `src/workspace/` — `Selection` (`selection.rs`), `PathIndex` (`index.rs`), `LoadedDocs` staged loader (`docs.rs`), and `LinkOccurrence` resolution (`links.rs`), all keyed by `RepoPath`.
- `src/git/` — `GitContext` discovery and batched `git check-ignore` (`mod.rs`), `changed_files_since` (`changes.rs`), unified diff hunks (`diff.rs`).
- `src/diagnostic.rs` & `src/baseline.rs` — `RepoPath`, `Finding`, `Position`, `FindingIdentity`, `Verdict`, `SemanticOutcome`, `RuleSummary`, `CheckReport`, occurrence-counted baselines.
- `src/rules/` — `BuiltinRule`/`RuleId` registry (`mod.rs`), `structure.rs`, `links.rs`, `frontmatter.rs`, and `custom/{mod,pattern,vocabulary,path_refs,registry,generated,facts}.rs`.
- `src/semantic/` — model guard, endpoints, prepared requests, and cache-then-dispatch `resolve` (`mod.rs`), wire client (`client.rs`), priced model catalog (`catalog.rs`), JSONL replay cache (`cache.rs`).
- `src/lib.rs` & `src/main.rs` — library entrypoints (`run`, `run_models`) and thin CLI layer.

## Distribution & Packaging Goal

Single-command, pin-able distribution across ecosystems:
- Prebuilt standalone release archives on GitHub Releases + `cargo-binstall` metadata:
  - **Linux (`x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`):** static musl ELF binaries.
  - **macOS (`aarch64-apple-darwin`):** standalone arm64 Mach-O linked only against Apple system libraries.
  - **Windows (`x86_64-pc-windows-msvc`):** standalone PE binary with static CRT (`+crt-static`).
- Published packages for **crates.io**, **PyPI** (PEP 427 binary wheels / `uvx doclint`), and **npm** (platform `optionalDependencies` wrapper / `npx doclint`).

## Explicit Non-Goals

- Not a static site generator or HTML renderer.
- Not a Markdown whitespace formatter (leave formatting to `oxfmt`/`prettier`).
- Not a line-count cap enforcer.
- Not a holistic LLM prose grader or code-AST linter.
