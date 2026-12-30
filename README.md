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
| **Tier 3** | Opt-in calibrated binary (`noul`) decision models (`--semantic` or `[settings.semantic]`, `lint-rubric`) with split `inference_sha256` caching, hard `--max-cost` caps, non-subscription guardrails, and 5 context modes | Cached `$0` on replay; local loopback or OpenRouter | Opt-in |

The default Cargo features are `cli` and `semantic`. Each enables `native`, which provides filesystem and Git support. For a native CLI without HTTP or TLS dependencies, run `cargo build --release --no-default-features --features cli`. It still validates semantic config and shows semantic rules as `not_executed` in `check --explain --format json`. Tier 3 flags and commands exit `3` in this build, and so does a check whose config [enables semantic rules](#semantic-rules-in-the-config), unless you pass `--no-semantic`.

## Install

The Linux `x86_64` release is one static binary that needs no particular distribution or glibc version. These commands need `v0.2.0` or later:

```sh
base=https://github.com/dylanfetch/doclint/releases/latest/download
curl -fsSL --fail-early -O "$base/doclint-x86_64-unknown-linux-musl.tar.gz" -O "$base/SHA256SUMS" &&
  sha256sum --check SHA256SUMS &&
  mkdir -p ~/.local/bin &&
  tar -xzf doclint-x86_64-unknown-linux-musl.tar.gz -C ~/.local/bin doclint
```

To pin a version, as CI should, use `releases/download/<tag>` instead of `releases/latest/download`. Before upgrading, read the [changelog](CHANGELOG.md): it lists new config keys, changed behavior, and config you can simplify. On other platforms, or for unreleased changes, build from source with `cargo install --locked --git https://github.com/dylanfetch/doclint.git`, adding `--tag <tag>` to pin.

## Checking a draft in memory

Use `doclint` with `default-features = false` for the portable Rust library. Pass the **entire current tree** on each call. Omission deletes a file. Editing only the destination heading here reports `LNK002` in the unchanged source.

```rust
use doclint::{MemoryCheckOptions, MemorySnapshot, check_memory};

let mut tree = MemorySnapshot::default();
tree.documents.insert("index.md".into(), "[Guide](guide.md#setup)".into());
tree.documents.insert("guide.md".into(), "# Install".into());
let report = check_memory(tree, &MemoryCheckOptions::default())?;
assert_eq!(report.findings()[0].code(), "LNK002");
```

- Supply UTF-8 text for lint targets and required extras such as glossaries and Markdown fragment targets. Use `assets` for existence-only paths. All paths must normalize to distinct files below the root. Direct links can reach ignored files.
- Set `config_toml` explicitly or leave it empty for defaults.
- The check runs Tiers 1 and 2 without disk, Git, writes or network access. There is no diff evidence, and `respect_gitignore` has no effect. A tree in which `settings.include` selects no document is an error. Mount targets must be `.` or repository-relative directories. Absolute or escaping targets fail even if unused.

### Standalone WebAssembly

Install the target with `rustup target add wasm32-unknown-unknown` and build the companion alone with `cargo build --locked -p doclint-wasm --release --target wasm32-unknown-unknown`. Copy the resulting module from the target's release directory beside the Worker. It has zero imports and needs no WASI or JavaScript bindings.

The UTF-8 request requires `documents`. The other fields below show their defaults. Unknown fields and duplicate document keys are errors.

```json
{"documents":{"index.md":"[Guide](guide.md#setup)","guide.md":"# Install"},"assets":[],"config_toml":""}
```

A [Worker static import](https://developers.cloudflare.com/workers/runtime-apis/webassembly/) supplies the compiled module. This example creates one instance per request, so a trap discards its state.

```js
import mod from "./doclint.wasm"

export default {
  async fetch(request) {
    const w = new WebAssembly.Instance(mod, {}).exports
    const input = new Uint8Array(await request.arrayBuffer())
    const n = input.length
    if (!n || n > 0x7fffffff) return new Response("Invalid size", {status: 400})
    const p = w.alloc(n) >>> 0
    if (!p) throw new Error("Allocation failed")
    let q = 0, m = 0
    try {
      new Uint8Array(w.memory.buffer, p, n).set(input)
      const pair = BigInt.asUintN(64, w.check_json(p, n))
      q = Number(pair & 0xffffffffn)
      m = Number(pair >> 32n)
      if (!q || !m) throw new Error("Invalid buffer or allocation failure")
      const output = new Uint8Array(w.memory.buffer, q, m).slice()
      return new Response(output, {headers: {"content-type": "application/json"}})
    } finally {
      if (q) w.dealloc(q, m)
      w.dealloc(p, n)
    }
  }
}
```

The result is the full check report even for warnings or failures. Errors have the shape `{"error":{"kind":"input","message":"..."}}` with kind `input`, `check` or `render`. Limit request sizes to the host's memory and CPU budget. See the [buffer ownership contract](docs/architecture.md#snapshot-and-webassembly-boundaries).

## Commands

| Command | What it does |
| --- | --- |
| `doclint schema [section \| --all] [--format json]` | Describes `doclint.toml`: an overview, one section's keys with an example, or every section that way with `--all`; `--format json` prints JSON Schema |
| `doclint rules [--config PATH] [--format json]` | Lists built-in and custom rules with their effective state (`on`, `conditional`, `off`) and a one-line summary under `./doclint.toml` |
| `doclint init [--path PATH]` | Writes a starter `doclint.toml`; never overwrites an existing file |
| `doclint check [ROOT] [flags]` | Lints the Markdown documents below `ROOT` (default `.`) with the built-in rules and the custom rules of `<ROOT>/doclint.toml` |
| `doclint lint-rubric [ROOT] --rule ID (--pass PATH --fail PATH \| --cases PATH) [flags]` | Calibrates one `[[rules.semantic]]` rule: checks that its criteria decide labeled documents or cases as labeled |
| `doclint models [--config PATH] [--format json]` | Lists the pay-as-you-go decision models Tier 3 can use, with context length and prices |
| `doclint --version` | Prints the package version, followed by the short commit when the binary was built from a Git checkout of this repository, such as `doclint 0.2.0 (9c6d5d1e)` |
| `doclint auth <login\|status\|logout>` | Authenticates with OpenRouter via OAuth PKCE, shows credential source, or removes stored credentials |

**Config file:** `check` and `lint-rubric` read `<ROOT>/doclint.toml`; `rules` and `models` read `./doclint.toml`. Without that file, a command uses zero-config defaults. `--config PATH` on any of the four reads another file instead and moves nothing else: globs, `--file`, and the Tier 3 cache still belong to `ROOT`. A relative `PATH` starts at the working directory, and a named file that is missing or invalid is an error.

**Failures and pipes:** a command that could not run, such as one with an invalid config, an unreadable file, or a bad flag, exits `3` and reports the reason on stderr. Under `--format json`, stdout then holds one object with the same message, `{"error": "..."}`, unless stdout itself cannot be written. When the reader of stdout closes early, as in `doclint check . --format json | head -n 1`, the command ends quietly with the exit status it computed.

## `doclint check`

`check` runs the built-in rules (`STR001`–`STR005`, `LNK001`–`LNK006`, `FMT001`–`FMT005`, `KND001`–`KND002`, `FRZ001`, `EXC001`) and the custom `[[rules.pattern]]`, `[[rules.vocabulary]]`, `[[rules.path_refs]]`, `[[rules.registry]]`, `[[rules.generated]]`, and `[[rules.facts]]` rules of `doclint.toml`, which check `live` documents and report under their own `id`; `doclint rules` shows which are on and `doclint schema rules.<family>` describes each family. `[[rules.semantic]]` rules run only with `--semantic` or when the config enables them; see [Tier 3 semantic checks](#tier-3-semantic-checks).

| Flag | Effect |
| --- | --- |
| `--config PATH` | Read this config instead of `<ROOT>/doclint.toml` |
| `--format text\|json` | Report syntax. Every finding carries code, severity, file, position, message, remedy, and identity; whole-document findings have no line or column. A finding about [new text](#checks-for-new-text) also carries `matched` when there is text to show, and a [semantic](#tier-3-semantic-checks) one `score`, and for a `linked_pair` rule the [`sections`](#sections-of-a-linked-pair) that disagree |
| `--summary` | Leave out the findings; print the counts, the verdict, and the report of the semantic run, if any |
| `--deny-warnings` | Exit `1` instead of `2` when warnings are the only findings |
| `--file PATH` (repeatable) | Lint only these files, relative to `ROOT` |
| `--diff-base REV` | Lint only files changed since the merge base with `REV`, report changed `frozen` documents (`FRZ001`), and run a `[[rules.registry]]` rule on an unchanged index when a file or directory that index must list changed. In a run with semantic rules, `linked_pair` and `claim_citation` rules also [judge unchanged files that link to a changed one](#tier-3-semantic-checks). `[[rules.pattern]]` rules with `only_new_text` run only with this flag |
| `--list-files` | Print the files that would be linted, without parsing them; an unchanged file that `--diff-base` adds for a single rule is shown by `--explain` instead |
| `--explain` | Show the selected files per kind and what every rule runs on; add `--list-files` to expand the counts into paths |
| `--unused-config` | List the config entries that have no effect, instead of findings; see [Unused config](#unused-config) |
| `--semantic` | Also run the `[[rules.semantic]]` rules with a decision model. With `--explain` it only describes what they would run on |
| `--no-semantic` | Do not run them, even when the config [enables them](#semantic-rules-in-the-config). Nothing is sent |
| `--model ID` | Decision model, as listed by `doclint models`; overrides every `model` of the config |
| `--max-cost USD` | Hard spending cap of the run; overrides `max_cost` of the config (default `0`) |
| `--endpoint ORIGIN` | Loopback decision server to use instead of OpenRouter, such as `http://127.0.0.1:8080` |

**In CI**, name the config: `doclint check . --config doclint.toml --deny-warnings`. A missing or misnamed config is then an error, where a bare `doclint check .` would fall back to zero-config defaults and could pass without your rules.

**Nothing to lint:** a check without `--file` or `--diff-base` that selects no file is a command failure, so a typo in `settings.include` cannot pass. The error says so if Git's ignore rules are what left nothing. The verdict and the JSON report count the linted files, the same ones `--list-files` prints: `verdict: pass (17 files, 0 errors, 0 warnings)` and `"files": 17`.

**Skipped semantic rules:** when semantic rules are off, the verdict ends with, for example, `2 semantic rules skipped` (`"skipped_semantic_rules": 2` in JSON, also under `--summary`) when `--semantic` alone would have run two `[[rules.semantic]]` rules on a checked document. A `diff` rule counts only with `--diff-base`, and a rule about links or pairs counts even if none turns up. The count never changes the verdict or the exit code, needs no key or request, and is absent at zero. `--explain` names the rules.

**Exempted paths:** the verdict includes, for example, `3 paths exempted` (`"exempted_paths": 3` in JSON, also under `--summary`) when `ignore_paths` alone kept three references from being reported by a `[[rules.path_refs]]` rule. A path that exists as it is spelled, or that Git ignores, is not counted, and neither is one that could not be looked up. The count never changes the verdict or the exit code, and is absent at zero.

**Exit codes:** `0` no findings, `1` errors (or warnings under `--deny-warnings`), `2` warnings only, `3` the command could not run, `75` a run with semantic rules that could not finish. The report is printed on stdout even when the lint fails or stops.

**Old findings:** when old documents have findings you will not fix now, choose how much to leave out:

- **Old folders everywhere:** `extend_ignore = ["archive/**"]` in `[settings]`. Direct links to those files still work. A narrower `include` also stops linting them, but a `[[rules.registry]]` index must still list the ones its source glob matches.
- **Old folders for one kind or custom rule:** `exclude` on that `[[kinds]]` or `[[rules.*]]` table. On a `[[rules.registry]]` table it names sources that no index has to link.
- **Unchanged files:** `--diff-base REV` lints the files that changed. A changed file also reports its old problems, and so does an unchanged registry index when a file it must list changed. When semantic rules run, an unchanged file that links to a changed one can report too.
- **One line:** an [inline exception](#inline-exceptions).

### Unused config

`doclint check --unused-config` lists the config entries that have no effect on the tree, such as a rule whose `files` has a typo. It reports no findings, and an ordinary check never mentions these entries. It reads the documents only when `ignore_rules` is set or an active `[[rules.path_refs]]` rule sets `ignore_paths`, and it never sends a semantic request. It exits `0` when there are none and `2` otherwise, so it can be its own CI step.

It reports:

- a glob in the `files` of a kind or custom rule that matches no linted document
- a kind or custom rule that no document is left for, because of `exclude`, an earlier kind, or a scope that is not `live`, and a `[[rules.registry]]` rule without an index to check
- an `extend_ignore` glob that hides nothing, or a file glob such as `data/*.csv` that hides only files no rule would read; a `dir/**` glob that hides any file counts as used, because it also keeps the check out of that directory
- a `prefix_roots` entry whose directory does not exist
- an `ignore_paths` glob that matches no reference its rule would check
- an `ignore_rules` entry, in `[settings]` or on a kind, whose rules would report nothing

To judge `ignore_rules`, `doclint` checks the documents without the entries. Inline exceptions apply. The rules can depend on each other, so remove the reported `ignore_rules` entries together. Then run `--unused-config` again, because a rule that is on again can make another entry needed.

An `ignore_paths` glob is needed as long as a document the rule checks has a reference it matches, even if the path exists or another glob matches it too. A matching file that no document names does not count.

An entry can be there on purpose, for example in a config that several repositories share, so read the remedy before you remove one. A rule that `select` or `ignore_rules` turns off is not reported.

An entry that cannot be judged is listed as not checked, and does not change the exit code. That happens to an `extend_ignore` or `prefix_roots` entry when a directory is unreadable, to an `ignore_paths` glob when a document or the first directory of a matching path cannot be read, and to an `ignore_rules` entry when the check without it fails, or when it turns off `FRZ001`, a `[[rules.semantic]]` rule, or a pattern rule with `only_new_text` that is otherwise on for a kind of document the entry covers. The `files` of a semantic rule are not considered there, because a wrong answer could lead to paid requests.

With `--format json` the output is `{"targets": 17, "unused": [...]}`. Every entry has `key`, `reason`, and `remedy`, and where they apply `name` (the kind or rule ID) and `value` (the glob, prefix, or rule selector). `unchecked` is a list of the same shape for the entries that could not be judged, and is absent when there are none.

The flag judges the whole tree, so it cannot be combined with `--file`, `--diff-base`, or any flag that shapes a report or a semantic run.

### Inline exceptions

An HTML comment excuses one rule on the next line, for the one place where the rule is wrong. It stands alone on the line above or ends that line, so it never splits a list item or a table:

```markdown
<!-- doclint-disable-next-line LNK001 -- published by the release job -->
See the [changelog](CHANGELOG.md).

- `cache clean` removes all entries. <!-- doclint-disable-next-line terms -- names the OS lock file -->
  The directory and its lock file remain.
```

- **One rule ID and a reason** are required. Stack several comments to excuse several rules; blank lines between a comment and its line are skipped. In a table, write the comment inside the last cell of the row above, before the closing `|`.
- **Counted, never silent:** the report counts the hidden findings, as in `verdict: pass (17 files, 0 errors, 0 warnings, 2 excused)` and `"excused": 2` in JSON, also under `--summary`. The count is absent when nothing was hidden.
- **`EXC001` warns** about an exception that is malformed or excuses nothing. It cannot be excused itself.
- **Not document content:** no rule reads a valid exception, so its reason may contain any text and `STR003` does not report it. The one exception is a `[[rules.semantic]]` rule with `mode = "diff"`, which sends the Git hunks as they are.
- **IDs stay last:** a heading's `{#id}` and a block's `^id` count only at the end of their line, for renderers too. Put the comment on its own line there.
- **Limits:** findings without a line and findings in frontmatter cannot be excused, nor can `[[rules.semantic]]` rules, pattern rules with `only_new_text`, or the first body row of a table. Use `exclude` or `ignore_rules` there.

### Custom rule text

Every `[[rules.*]]` table takes three optional texts. `description` is the rule's one-line summary in `doclint rules` and `--explain` and never appears in a finding. `message` and `remedy` replace the text of every finding of the rule with a fixed string, so leave them out to keep the per-finding wording, which names the offending path, text, or check. Pattern rules with `only_new_text` and semantic `diff` rules still quote the new text after a `message`. Without a `description`, the summary is the `message`, or else generated from the rule's keys.

```toml
[[rules.registry]]
id = "adr-index"
description = "Every ADR is listed in the ADR index"
index = "docs/adr/README.md"
source_glob = "docs/adr/*.md"
exclude = ["docs/adr/0000-template.md"]
# A finding still reads: `docs/adr/0007.md` matches `docs/adr/*.md` but this index does not link to it
```

**What the rule families check** beyond their one-line summaries; `doclint schema <section>` has every key.

- **Registry scope:** a `[[rules.registry]]` rule checks each of its indexes once per run. Under `--diff-base` it also checks an index that did not change when a file that index must list was added, edited, deleted, or renamed, so a pull request that adds a document without listing it fails. The index then receives that rule's findings and no others, and `--file` still bounds where findings land: a changed document alone cannot report on an index outside the scope. `exclude` lists files the index need not link, always relative to `ROOT`.
- **Many registry indexes:** `index_glob` instead of `index` checks every matching index with one rule, and `source_glob` is then relative to the directory of each index. `*.md` means the pages beside it, and `{*.md,*/index.md}` adds the indexes one level down. The run fails when `index_glob` matches no file, or when the source glob matches nothing for any index. A directory without an index is no section, so deleting an index drops its section; only a parent index that links it reports that.
- **Registry directories:** `source_dir_glob = "packages/*"` instead of `source_glob` requires a link to each matching directory that holds a file which is not ignored. A link to the directory lists it, and so does one to a file directly inside it that `settings.link_index_files` names. Under `--diff-base` an index is also checked when such a directory was added or removed, or when all its files changed, but not for an edit beside unchanged files.

```toml
# One rule for every section index, and one for an index that lists directories.
[[rules.registry]]
id = "section-index"
index_glob = "docs/**/index.md"
source_glob = "{*.md,*/index.md}"

[[rules.registry]]
id = "package-index"
index = "packages/README.md"
source_dir_glob = "packages/*"
```

- **Missing-file remedies:** `LNK001`, `LNK004`, and `[[rules.path_refs]]` share one candidate pool to name where a missing target may have moved: files of the same name first (ranked by shared trailing directories), then similar stems whose file extension matches the target (or extensionless and `.md` files for extensionless Markdown links and wikilinks). For ordinary links, `LNK001` also considers the configured source extensions and phrases possible moves as suggestions. A file below `.git` or `node_modules` at any depth is never suggested, and a path reference also leaves out files Git ignores.
- **Paths written from another directory:** when the leading directories of a missing `[[rules.path_refs]]` path exist in exactly one other place, the path exists there, and nothing of that name lies beside a document, the remedy also gives the entry that resolves it, such as `"clean-v3" = "datasets/run/clean-v3"` for a path that starts with `clean-v3`. Add it to `prefix_roots` and those references stay checked, unlike with `ignore_paths`. A mapped directory that Git ignores can be missing in a fresh worktree or in CI, where its references are then findings.
- **Paths in commands:** in a code block that `fenced_flags` selects, `--config=<path>` is checked as the path alone, and so is a file argument such as `@<path>` or `--data=@<path>`. Without `./` after the `@`, that needs a file extension and an existing first directory, so `@scope/name` is not a finding, but neither is a missing `@bin/tool`. A package with a dot, as in `npm install @org/socket.io`, is read as a path only when a directory named `org` exists. If a directory name itself starts with `@`, map it to itself in `prefix_roots`.
- **Paths in inline commands:** `inline_commands = true` also checks the words of a code span such as `` `python <script> --config=<path>` ``. Commands in prose often run elsewhere, so only a file with an extension counts, and only when its first directory exists or it uses a `prefix_roots` shorthand. Directories are skipped, and so are paths that climb out with `..`, but one that climbs out of a `prefix_roots` directory is still a finding.
  - **Package READMEs:** set `doc_relative = true` as well, or a file beside the document is reported when its first directory also exists at the lint root.
  - **Quotes:** a word that itself holds a quote is skipped, but a path between other quoted words is checked.
  - **Output files:** a new file that a command would write into an existing directory is reported, unless Git ignores it. Exempt it with `ignore_paths`.
- **Directory references:** with `check_dirs = true`, a backticked path with a trailing `/`, a leading `./`, or a `prefix_roots` shorthand is always checked. Any other path without a file extension is checked only when its first directory exists, so `N/A`, `origin/main`, `text/html`, and `@org/pkg` are not findings.
- **Other names spelled like paths:** a suffix without a letter is no file extension, so a versioned ID such as `org/model-1.2` is treated like `origin/main`. A leading `./` or a `prefix_roots` shorthand still makes it a file. `ignore_paths = ["artifacts/**", "tools/list"]` exempts references by their written text, such as names in a remote bucket. Prefer it to turning `check_dirs` off. The verdict [counts the findings it hides](#doclint-check), so a glob that matches too much shows.
- **Line numbers and anchors:** `src/main.rs:12`, `src/main.rs:12-20`, `src/main.rs:12:5`, and `docs/architecture.md#module-map` are checked as the file alone, and a finding and `ignore_paths` name the path without the suffix. This needs a file name with an extension, so `org/image:12` is no reference, and neither is an issue number such as `org/project.js#123`.
- **Paths beside a document:** `doc_relative = true` also accepts a path that exists relative to its document's directory, for package READMEs that name their own files. A path that exists in neither place is still a finding.
- **Link labels:** a backticked link label that names its own link's target is not reported a second time when `LNK001` already reports it.
- **Frontmatter dates and severity:** `filename_date_matches = "date"` requires the `YYYY-MM-DD` prefix of the file name to equal that field, as `dir_date_matches` does for the parent directory; the two are separate findings. `severity = "warning"` on `[kinds.frontmatter.fields.<name>]` applies to every `FMT002`, `FMT004`, and `FMT005` date finding about that field, so a schema can be adopted one field at a time.
- **Link allowlists:** `allow_links_to = ["notes/**"]` in `[[rules.facts]]` reports every link to another file outside the globs. It requires no link, and ignores external URLs and broken links.
- **Patterns in frontmatter:** `[[rules.pattern]]` searches the body only. `include_frontmatter = true` also searches the raw YAML between the `---` lines, including keys and comments, on its own: `^` matches at the start of each part, and no match spans both.
- **Vocabulary:** an avoided spelling is not flagged inside a URL, with or without a scheme (`example.com/org/repo`), nor as one hyphen-joined part of an identifier (`tool-5-upgrade`). A spelling with a hyphen of its own, such as `e-mail`, is matched whole.

**Minimum version:** `[settings] min_version = "0.3.1"` names the oldest `doclint` a config works with. An older one stops with `this config needs doclint 0.3.1 or later` instead of an error about a key it does not know. The value is a full release number. Releases that predate `min_version` report the key itself as unknown.

**Heading anchors** follow `[settings] slugger` (`"gfm"` or `"toc"`). A trailing attribute list such as `{#intro}`, `{: #intro .chapter }` or `{.chapter title="Part one"}` is removed from visible text. Bare braces such as `{box}` stay visible. An explicit ID replaces the automatic anchor and consumes no suffix in either mode. HTML elements can also declare an `id`, and `<a>` can declare a `name`.

`duplicate_heading_slugs` defaults to `"suffix"`. The headings `History {#early}`, `History`, `History` publish `early`, `history`, `history-1`. Choose `"error"` for sites that publish `history` twice. Then `STR001` reports the collision and `LNK002` rejects `#history-1` unless the page actually declares it.

**Markdown extensions** are opt-in by path. Enable either or both on files that use these conventions.

```toml
[settings]
include = ["**/*.md", "**/*.mdx"]
duplicate_heading_slugs = "error"
admonition_tab_files = ["docs/**/*.md"]
jsx_component_files = ["**/*.mdx"]
```

- `admonition_tab_files` parses four-space Markdown bodies under `!!! note`, `??? note`, `???+ note` and quoted tabs such as `=== "Example"`.
- `jsx_component_files` parses Markdown between balanced, standalone component tags such as `<Aside>` and `</Aside>`. Wrapper properties publish no HTML IDs. Shared child indentation is removed for parsing, and deeper indentation can still form code blocks.
- Both glob lists default to `[]` and leave file selection unchanged. Links to `.mdx` fragments are checked even outside `include`. Add `**/*.mdx` to `include` to lint those files directly.

**Links, schemes, and default ignores** are also configured in `[settings]`. Run `doclint schema settings` for all keys.

```toml
[settings]
# Link to built pages before the site is published.
link_fallback_extensions = [".md", ".mdx"]
link_index_files = ["index.md", "README.md"]
link_extension_aliases = { ".html" = [".md", ".mdx"] }
generated_targets = ["docs/reference/*.md"]
# Accept app links beside the default http, https, mailto, tel, and ftp.
extend_external_schemes = ["app", "ui"]
# Not mounted on this machine: skipped instead of reported.
ignore_unmounted_file_urls = ["file://wsl.localhost/Other", "file://offline"]

# `file:` URLs below a key are checked against the directory it maps to.
[settings.file_url_roots]
"/Z:/docs" = "docs"
"file://wsl.localhost/Distro/home/me/vault" = "."
"file://wsl$/Distro/home/me/vault" = "."
```

- **Published links** use exact paths by default. With the settings above, `/about` and `/about.html` can resolve to `about.md`, and `/guide/` can resolve to the directory’s `index.md`. Existing files always win. Directories (including `/` under `root_link_base`) try only index filenames and remain valid without one. A trailing slash never selects a sibling file. Fallbacks try indexed files in order, match case exactly and apply once. Images, wikilinks and `file:` URLs keep their usual resolution.
- **Generated targets** are lint-root-relative globs for build outputs. If a link, image or in-repo `file:` URL still has no target, only its original normalized path can match. Absent matches skip the missing-file error and provide no anchors or graph edges. Registry entries still need an existing file. Present files get normal checks. Git-ignored misses still produce `LNK001` with a hint to verify the build output.
- **Schemes:** `external_schemes` replaces the default list and `extend_external_schemes` adds to it. An undeclared `scheme://` URL or one preceded by stray delimiters produces `LNK001` with the URL as written.
- **Links that start with `/` or `//`:** a `/path` link resolves from the lint root or `root_link_base`, and a `//host` link counts as external. The opt-in rule `LNK005` reports the first kind, and `LNK006` the second, which is either a URL without a scheme or a network share. Paths that name a drive or start with a backslash (`C:\dir`, `/C:/dir`, `\dir`, `\\host\share`) are neither: `LNK003` reports them, and it is on by default. `select` is an exact set, so turn them on with `ALL` and list the opt-in rules you do not want:

  ```toml
  [settings]
  select = ["ALL"]
  ignore_rules = ["STR003", "STR004"]

  # The site resolves `/path` links, so they are fine here.
  [[kinds]]
  name = "site"
  files = ["docs/**/*.md"]
  ignore_rules = ["LNK005"]
  ```

- **Default ignores:** `node_modules` at any depth, and at the lint root `.git`, `.doclint`, `target`, `.venv`, `.venv-ci`, `dist`, `build`, `__pycache__`, and Obsidian's `.obsidian` and `.trash`, are neither linted nor offered as wikilink targets. `ignore` replaces the list and `extend_ignore` adds to it. Inside a Git repository, paths matched by `.gitignore`, `.git/info/exclude`, and global Git excludes are left out as well, whatever `ignore` says; `respect_gitignore = false` keeps them. The patterns decide, so a file added with `git add -f` is left out too, and personal excludes can make two machines check different files. A directory that a pattern names is still checked when you pass it as `ROOT`. Hidden dotfiles and `.ignore` files stay unaffected, and existing relative link targets on disk still resolve.
- **`file:` URLs:** a link below a `file_url_roots` prefix is always checked (`LNK001`, `LNK002`); one below an `ignore_unmounted_file_urls` prefix is skipped; any other is `LNK003`. Where `LNK003` is on, the verdict counts the skipped links (`84 links skipped`, `"skipped_links": 84` in JSON). A prefix is an absolute path (`/home/me/vault`, `C:/vault`) or a `file:` URL that may name a host, and `file://host` alone exempts a whole host. Hosts and drive letters match in any case, the rest of the path exactly.
- **Rejected at config load:** a prefix that is relative, root-only, or holds `.`/`..`, a `?query`, a `#fragment`, a port, or user info, and one that starts with two separators (`//host/share`, `\\host\share`): write `file://host/share` for another host, or one leading `/` for a local directory.

### Checks for new text

`only_new_text = true` on a `[[rules.pattern]]` table reports only sentences added since `--diff-base`, such as the ones a branch adds. The rule can then look for words that are common in the older text. The finding quotes the sentence, also after a `message` of your own, and shows the first text in it that matched as `matched`, which is left out when that is only whitespace or a line break, the `>` of a quoted next line included. A sentence over 200 characters is quoted around the match.

- **New** means that no linted document changed since the diff base had the sentence before, deleted and renamed documents included. Editing, rewrapping, or moving the text around a sentence does not report it. Rewording it does.
- **Without `--diff-base`** the rule does not run. The [in-memory check](#checking-a-draft-in-memory) has no diff, so it never runs there.
- **To accept a finding,** merge it: the next diff base has the sentence. An inline exception would be left over after that, so `EXC001` reports one for such a rule.

The recipes below warn about text that coding agents often add without being asked: standing rules made from a one-off instruction, credits such as `(operator, 2026-05-01)` that make a rule look approved, and notes that something was removed. All of these are sometimes right, so the recipes only warn. A check with warnings exits with `2`, so a CI step that only informs accepts that code: `doclint check --diff-base origin/main || [ $? -eq 2 ]`. Errors still fail it. The wording of `remedy` matters: agents that were asked "does the user want this?" always answered yes.

```toml
[[rules.pattern]]
id = "new-standing-rule"
files = ["**/{AGENTS,CLAUDE,GEMINI}.md"]
pattern = '''(?im)\b(?:must|never|always|do not|don't|cannot|only)\b|^[ \t]*[-*][ \t]+(?:\*\*)?no\b'''
only_new_text = true
severity = "warning"
message = "this change adds a standing rule that every later agent will follow"
remedy = "Keep the line only if the user's message says to add a rule or names this file. \"Don't do X\" is an instruction for this task, not a request for a rule, even when the user has said it before. Otherwise delete the line and offer it in your reply, in one sentence."

[[rules.pattern]]
id = "signed-rule"
pattern = '''(?i)\([^()\n]*\b(?:owner|operator|user|maintainer)\b[^()\n]*\b\d{4}-\d{2}-\d{2}\b[^()\n]*\)'''
only_new_text = true
severity = "warning"
message = "this change credits a person and a date, which makes the text look approved"
remedy = "Delete the credit; Git records who changed the text and when. Keep it only if the user's message asks for it."

[[rules.pattern]]
id = "removal-note"
exclude = [
  "**/*{CHANGELOG,HISTORY,RELEASE,UPGRAD,MIGRAT}*",
  "**/*{changelog,history,release,upgrad,migrat}*",
  "**/{changelogs,releases,migrations}/**",
]
pattern = '''(?imx)
  \b(?:was|were|has\ been|have\ been)\s+(?:\w+ly\s+)?(?:removed|retired|deleted|dropped|reverted|discontinued)\b
| \b(?:is|are)\s+(?:now\s+)?(?:retired|discontinued)\b
| \((?:removed|retired|deleted|dropped|reverted|discontinued)(?:\)|\s+(?:in|on|by|since|(?:\d{1,2}\s+)?(?:20\d\d|jan(?:uary)?|feb(?:ruary)?|mar(?:ch)?|apr(?:il)?|may|june?|july?|aug(?:ust)?|sept?(?:ember)?|oct(?:ober)?|nov(?:ember)?|dec(?:ember)?))\b)
| ^[^.\n]{0,60}\bremoved\.?[ \t]*\|?$
| \bno\ longer\s+(?:used|supported|needed|available|read|runs?)\b
| \b(?:it|they|we|this|that|which|there)\s+used\ to\b
| ^[^\w\n]*(?:previously|formerly)\b
| ~~\w'''
only_new_text = true
severity = "warning"
message = "this change says that something is gone"
remedy = "Delete the sentence, so the page describes only what exists now; Git keeps the history. Keep it only if the user's message asks for a note about the removal, or the page is a changelog or upgrade notes."
```

The `new-standing-rule` recipe leaves out `SKILL.md`, because skills that document a command use words such as "cannot" and "only" for how it works. Add `"**/SKILL.md"` to its `files` if your skills mostly tell agents how to behave.

The removal patterns also match ordinary sentences, such as "the lock was removed by the job". On public repositories, about half of the hits were real notes, and in some repositories almost none, so expect to dismiss some. Leave out documents that describe the past, such as decision records, with `exclude`.

Some additions have no telling word: "Commit related changes together." is a new rule, and "There is no rival city." may be a removal note. A [semantic](#tier-3-semantic-checks) `diff` rule can judge those. It needs [semantic rules turned on](#semantic-rules-in-the-config), a model, and a budget, and its finding quotes the first lines the change adds.

```toml
[[rules.semantic]]
id = "adds-standing-rule"
files = ["**/{AGENTS,CLAUDE,GEMINI,SKILL}.md"]
mode = "diff"
severity = "warning"

[rules.semantic.criteria]
true = "The added lines give people or agents a standing instruction they must follow from now on, or make an existing one stricter: a new must, never, always, only, or do-not."
false = "The added lines state facts about how the software behaves, or they remove, move, or relax instructions. No new obligation or prohibition for people or agents appears."

[[rules.semantic]]
id = "adds-removal-note"
exclude = ["**/*{CHANGELOG,changelog,release,upgrad,migrat}*"]
mode = "diff"
severity = "warning"

[rules.semantic.criteria]
true = "The added lines tell the reader about something this project removed, reverted, or decided against: that it is gone, retired, no longer done, or must not come back. A reader who never saw the old version gains nothing from them."
false = "The added lines describe how things work now. They may describe a program that deletes or removes things, list a removal in a changelog, or warn users about something deprecated that still works. Lines that only disappear are also fine."
```

## Tier 3 semantic checks

`doclint check --semantic --model ID` also evaluates every `[[rules.semantic]]` rule; the config can [supply the model and turn them on](#semantic-rules-in-the-config). Each rule asks a decision model one yes/no question, given by its contrastive `criteria = { true = "...", false = "..." }`, about one input at a time. A score of at least `0.5` is the defect and becomes a finding under the rule's `id` and `severity`, in the same report as every other finding. The finding shows its `score`: one near `0.5` is a close call, but a score is not the probability that the finding is right. While semantic rules are off, nothing is sent and no key is read.

| Mode | One request holds | Finding |
| --- | --- | --- |
| `doc` | The whole document, frontmatter included | On the document |
| `diff` | One changed hunk since `--diff-base` (committed, staged, unstaged, or untracked); skipped without `--diff-base` | On the document, quoting the first added lines, identified by the hunk's content |
| `linked_pair` | The document and one document it links to, once per linked document, narrowed by `targets` | At the first link, identified by the linked path, naming the [sections](#sections-of-a-linked-pair) of both documents |
| `shared_entity_pair` | Two matched documents whose `entity_field` holds the same scalar of the same YAML type | On the first of the two that is being linted, identified by the other path |
| `claim_citation` | One paragraph or list item and one document it links to, narrowed by `targets` | At the paragraph or list item, identified by a digest of its text and the cited path |

- **Changed files only:** under `--diff-base`, `linked_pair` and `claim_citation` judge a link when the document it is in or the document it leads to changed. An unchanged document is judged only for its links to changed ones, by these rules and no others. The finding lands in it as in a full check, so `--file` must include it. An edit to a page that many documents link to can therefore send many requests, still under the same `--max-cost`. `--explain` counts the unchanged documents that may hold such a link, without reading them.
- **Data sent:** the state of a request is JSON holding the mode, root-relative paths, and the text above, beside the rule's two criteria and a fixed instruction. Ignored files, non-document assets, and documents not reached as a matched link or shared-entity peer are never sent to a decision model (for `shared_entity_pair`, eligible candidate documents are read locally to discover matching `entity_field` values, and deterministic link checks may still read ignored fragment targets). Remote requests always carry `provider.data_collection = "deny"`.
- **Links out of the tree:** a document that is really a file outside `ROOT`, through a symbolic link, is never sent: `check` exits `3` before the first request and names it. Leave it out with `extend_ignore`. A `.doclint` directory or cache file that is a symbolic link stops the run the same way.
- **Endpoint:** OpenRouter by default, which uses `OPENROUTER_API_KEY` or credentials stored by `doclint auth login`. `--endpoint` accepts a loopback origin only (`127.0.0.1`, `localhost`, `[::1]`), which gets no key and must serve both the catalog (`GET /api/v1/models`) and the decisions (`POST /api/v1/decisions`).
- **Budget:** before a request is sent, its worst case at catalog prices is reserved against `--max-cost`: the model's whole context length as input and again as output, plus the request fee. A request that does not fit is not sent. The default cap of `0` therefore fits only cache replays and models without any charge; a per-token model without a stated context length cannot be used. Nothing is estimated from text length. After the answer, the greater of its catalog cost and the cost the provider reported is charged and the rest of the reservation is released.
- **Cache replay:** a decision already in `.doclint/cache/decisions.jsonl` is replayed without a key, a catalog read, a reservation, or a request, so a repeated run costs nothing. `.doclint/**` is ignored by default; add `.doclint/` to `.gitignore` in repositories that use Tier 3.
- **Incomplete runs:** a run that cannot finish (budget exhausted, missing key or price, unusable cache, failed request) stops at the first such item, prints what it finished, and exits `75`; `--deny-warnings` does not turn it into another exit code. The report's `semantic` lines (a `semantic` object in JSON) state the reason, whether a sent request may have been billed, the redacted failing rule/file/item and remaining item count (`semantic stopped:` in text; `failed_item` and `remaining_items` in JSON), and the cost evidence: requests answered and replayed, catalog cost, reported cost, and any amount still reserved.

### Sections of a linked pair

When a `linked_pair` rule finds a defect, `check` looks for the two sections it is about and adds them to the finding:

```text
error[pairs] guides/g.md:3:5: semantic rule `pairs` judged this document and the linked `specs/api.md` defective: ...
  score: 0.91
  sections: guides/g.md:40-58 "Timeouts" and specs/api.md:12-30 "Limits" (score 0.88)
  remedy: ...
```

- **Search:** each document is cut at its headings into at most 12 parts; short neighbors are joined, and `(+2 more)` counts the further headings of a joined part. The model first judges each part of the document against the whole linked one, then the best of them against each part of the linked one, with the criteria of the rule.
- **Score:** the `score` in the `sections` line is about these two parts alone. Below `0.5`, the line says `below 0.5 on their own`: the finding may be a false alarm, or the conflict is spread over several sections.
- **JSON:** `sections` holds `source` and `linked`, each with `file`, `line`, `end_line`, and `headings`, and the `score`. It is absent when neither document can be divided.
- **Cost:** a defective pair takes up to 24 more requests, under the same `--max-cost`. They are sent only after every item of the run is decided and are cached like any other. A pair whose decision is already cached can still need them once.
- **Stopped search:** if the budget runs out or a request fails, the findings, the verdict, and the exit code stay the same. The findings still to be searched have no sections, and a `semantic sections: missing for ...` line (`unlocated` in the `semantic` object) gives their number and the reason. A later run continues where the search stopped.

`lint-rubric` compares scores only and never looks for sections.

### Semantic rules in the config

`[settings.semantic]` keeps the model beside the criteria that were calibrated on it:

```toml
[settings.semantic]
enabled = true
model = "google/gemini-decision-2"
max_cost = "0.50"
```

- **`enabled = true`** makes a plain `doclint check` run the semantic rules. It needs `max_cost` and a model for every semantic rule. Without it, the other two keys only stand in for the flags of a run with `--semantic`.
- **`model`** is for every rule without a `model` of its own in `[[rules.semantic]]`. `--model` overrides both.
- **`max_cost`** is the cap of one run in USD, whatever models it uses, as a string because the amount is exact. `--max-cost` overrides it.
- The endpoint and the credentials have no key, so a config cannot redirect requests.

**Before you check a repository you do not know:** if its config has `enabled = true`, a plain `doclint check` sends its documents to OpenRouter with your key or login, and can spend up to `max_cost` each time. `--no-semantic` prevents that. Without a key or login nothing is sent, and the run exits `75`.

### Semantic rules in CI

Keep the ordinary check as a step of its own. It is free, needs no key, and fails on its own findings before anything is sent. `--no-semantic` keeps it that way if the config sets `enabled = true`:

```sh
doclint check . --config doclint.toml --deny-warnings --no-semantic
```

Then run the semantic rules in a second step, with the key in `OPENROUTER_API_KEY`, and `model` and `max_cost` in `[settings.semantic]`:

```sh
status=0
doclint check . --config doclint.toml --deny-warnings --diff-base origin/main \
  --semantic || status=$?
if [ "$status" -eq 75 ]; then
  echo "Semantic check incomplete: not a pass, and not a finding. See the reason above." >&2
fi
exit "$status"
```

- **Exit `75`** gets its own message and still fails the step. Every other status passes through, so findings and command failures stay as they are. The findings made before the run stopped are in the output, so read them before you decide to go on without the rest.
- **Warnings that only inform:** `--deny-warnings` makes a semantic warning fail the step. For rules you are still calibrating, leave that flag out of this step and put `[ "$status" -ne 2 ] || status=0` before the `exit` line. Errors and `75` still fail it, and the first step still denies the warnings of rules that run without `--diff-base`. Warnings of rules that need that flag, such as patterns with `only_new_text`, then pass as well.
- **`model`** names one model, so scores stay comparable between runs. Calibrate again before you change it.
- **`max_cost`** must cover the worst case of at least one request, which `doclint models` lets you work out from the context length and prices. See **Budget** above.
- **`--diff-base`** is the branch the change merges into. It limits the run to what the change touches, and `diff` rules need it. Fetch enough history for the merge base: a shallow clone may not have it.
- **Cache:** a fresh checkout has no `.doclint/cache/`, so every run pays again unless CI keeps that directory between runs.

### `doclint lint-rubric`

`lint-rubric` runs one semantic rule on documents or [cases](#case-files) you labeled, with the same inputs, criteria, and `0.5` boundary as `check --semantic`, to show whether the criteria separate them.

- `--pass PATH` (repeatable) labels a document every input of which must be judged clean; `--fail PATH` (repeatable) labels one with at least one input judged defective. At least one of each is required, and labels are never sent.
- `--cases PATH` reads labeled texts from a [case file](#case-files) instead, for a `diff` or `linked_pair` rule. It cannot be combined with `--pass`, `--fail`, or `--diff-base`.
- `--repeat N` (2 or more) judges every input `N` times to show [how far its score varies](#repeated-runs).
- `--config`, `--model`, `--max-cost`, and `--endpoint` work as for `check`, and so do `model` and `max_cost` of the config. With `--pass` and `--fail`, `--diff-base REV` is required for a `diff` rule and rejected for any other mode. Both text and `--format json` output report each case's completed `noul` decision scores (`max_score`, `min_score`, and per-item `scores` in JSON; omitted when no items finished), alongside the `semantic` object.
- Every case is validated before anything is sent: a document must be a lint target the rule applies to, be given once, and yield at least one input. One error names every case that cannot be used.
- **Exit codes:** `0` every label was observed, `1` any mismatch (whatever the rule's severity), `3` the command could not run, `75` the run could not finish; unfinished cases are reported as such, never as passes.

#### Case files

A case file holds the texts themselves, so you can keep examples of a defect that is no longer in your documents, and judge a `diff` rule without a commit for every example. It has cases for one rule but does not name it, so you can run the same cases against a second wording of the rule:

```sh
doclint lint-rubric --rule removal-note --cases removal-note.toml
```

```toml
[[cases]]
name = "names a retired command"
expect = "fail"
path = "docs/cli.md"
old = '''
Run `tool sync` to update.
'''
new = '''
Run `tool sync` to update. `tool pull` is gone.
'''
```

A case of a `linked_pair` rule has two documents instead of `path`, `old`, and `new`:

```toml
[[cases]]
name = "timeouts differ"
expect = "fail"

[cases.source]
path = "guide.md"
text = '''See the [spec](spec.md). Requests time out after 30 s.'''

[cases.linked]
path = "spec.md"
text = '''Requests time out after 60 s.'''
```

- **Every key is required.** An empty `old` is a new file, and an empty `new` a deleted one. `name` is unique and on one line, and stands in the report where a document has its path. A relative `--cases` path starts at the working directory.
- **Paths are only text for the model.** They must be valid paths relative to `ROOT`, but they need not exist, nothing is read from them, and the rule's `files`, `exclude`, and `targets` do not apply. Names and labels are never sent.
- **The model sees what `check` sends**, with the two exceptions below. Git makes the hunks of a `diff` case, as for a committed change, so one case can give several inputs. Valid inline exceptions of a `linked_pair` case are blanked. In a repository, Git attributes for a file name or an extension apply, such as `*.md diff=markdown`, but not patterns that name a directory or a `.gitattributes` file in a directory below the root. Such attributes can change what `check` sends or suppress it, as `*.md -diff` in the `.gitattributes` of a docs directory does, while the case is judged without them.
- **A deletion is only a test input.** `check` never sends the hunk of a deleted document, because it judges the documents that exist.
- **Nothing to judge** is an error: a `diff` case whose texts Git finds equal, or a `linked_pair` case with a blank text.

#### Repeated runs

A cached decision replays the same score, so running again shows nothing about variation. `--repeat N` judges every input `N` times and neither reads nor writes the cache. Every request is paid for, all under one `--max-cost`. The inputs are judged round by round, so a run that reaches the cap has a score for as many cases as possible.

```text
MISMATCH    borderline note: expected pass, observed mixed (1 of 3 decision(s) defective; max score 0.52, min 0.27, spread 0.25)
```

- **`mixed`** means that one round found the defect and another did not. It matches neither label. `pass` and `fail` need all rounds to agree.
- **`spread`** is the largest difference between the scores of one input. Different inputs of a case are never compared.
- **JSON** has `repeat` in the report and `spread` in each case. `items` counts the inputs of one round, `defects` counts decisions over all rounds, and `scores` lists round after round: input `i` of round `r` is at `r * items + i`, both counted from 0.

### Calibrating a rule

Calibrate a rule with the model it will use before it can block a change. Until its scores are clear, give it `severity = "warning"` and [let warnings pass](#semantic-rules-in-ci) in the semantic step.

- **Representative documents:** use real pages of the kind the rule will read, several for `--pass` and several for `--fail`. A page written to be obviously wrong shows little.
- **Kept examples:** for a `diff` or `linked_pair` rule, put each false alarm and each miss into a [case file](#case-files) and run it again after every change to the criteria.
- **One defect per rule:** a rule that asks about two defects cannot say which one it found, and its criteria are harder to separate. Write two rules.
- **Look-alikes that should pass:** add `--pass` documents that resemble the defect, such as a page that explains how to delete a file for a rule against removal notes. They show whether the criteria find the defect or only its vocabulary.
- **Distance from `0.5`:** a label that matches at `0.52` may not match next time. Look at `max_score`: it should be far below `0.5` for every `--pass` document and far above it for every `--fail` document, where one defective input is enough. A low `min_score` on a `--fail` document only means that at least one other input was judged clean; `scores` in the JSON output lists them all. When a score is close, sharpen the criteria instead of relabeling the document.
- **Repeated runs:** a cached decision replays the same score, so running again shows nothing about variation. A fresh run can score the same input differently. [`--repeat`](#repeated-runs) shows by how much.

**`claim_citation` or `linked_pair`:** both send the linked document whole. `claim_citation` sends one paragraph or list item of the citing document, so its finding points at the claim itself. The model does not see the heading, the sentences around it, or the frontmatter, and can misjudge a claim that needs them. `linked_pair` sends the citing document whole. Its finding stands at the first link to the other document and names the [sections](#sections-of-a-linked-pair) that disagree, which takes more requests and can miss a conflict spread over several sections. Use `claim_citation` when each claim makes sense alone.

## `doclint models`

`models` prints one row per decision model, sorted by ID. It validates `./doclint.toml`, or the `--config PATH` file, before any request, reads no documents, and writes nothing.

- **Source:** one public `GET https://openrouter.ai/api/v1/models?output_modalities=decisions`, sent without an API key. Only models that answer on `/api/v1/decisions` are listed, and subscription or agent-only model IDs are left out.
- **Units:** `prompt` and `completion` are exact decimal USD per token and `request` is USD per request; `--format json` prints them as the strings `prompt_usd_per_token`, `completion_usd_per_token`, and `request_usd`. A context length the catalog does not state is `unknown` (`null` in JSON). A model whose prices cannot bound the cost of a request is listed as `pricing=unavailable` with the reason.
- **Local catalogs:** `DOCLINT_MODELS_ORIGIN=http://127.0.0.1:8080` reads the catalog from a loopback server instead (`127.0.0.1`, `localhost`, or `[::1]` only) and bypasses any configured proxy.

**Tier 3 privacy and billing guardrails**, enforced by the decision client behind semantic checks and `lint-rubric`:

- Remote endpoints must be HTTPS and every remote request sends `provider.data_collection = "deny"`; plain HTTP is accepted for loopback servers only.
- OpenRouter credentials (`OPENROUTER_API_KEY` or stored `auth.json`) are sent only with inference requests to `https://openrouter.ai`: never to the catalog, a loopback server, or any other origin.
- Redirects are refused and an inference request is sent once, never retried; a failure after it was sent is reported as possibly billed.
- Answers are replayed from `.doclint/cache/decisions.jsonl`, which stores only a SHA-256 digest and the score of each inference, never document text or prompts.

## `doclint auth`

Authenticate once with OpenRouter via browser OAuth PKCE instead of exporting `OPENROUTER_API_KEY` in every project:

- `doclint auth login [--no-browser]` — starts an ephemeral loopback callback (`http://127.0.0.1:<port>/callback`), prints the OpenRouter OAuth PKCE (`S256`) authorization URL, opens a browser best-effort unless `--no-browser` is passed (useful for WSL or environments without a default browser), exchanges the code via `POST https://openrouter.ai/api/v1/auth/keys`, and writes credentials atomically to `$XDG_CONFIG_HOME/doclint/auth.json` (fallback `~/.config/doclint/auth.json`; `%APPDATA%\doclint\auth.json` on Windows) with `0600` file permissions (`0700` directory) on Unix. The loopback callback requires your browser to reach `127.0.0.1:<port>` on the CLI host (over SSH, forward the printed callback port, or set `OPENROUTER_API_KEY` directly on headless hosts without forwarding).
- `doclint auth status [--format text|json]` — reports whether OpenRouter authentication is configured, the active credential source (`env_var`, `stored_file`, or `none`), and the stored file's state without ever printing the key.
- `doclint auth logout` — removes the stored credentials file idempotently and notes if `OPENROUTER_API_KEY` is still set in the environment.

**Credential precedence:** (1) `OPENROUTER_API_KEY` environment variable (highest precedence, for CI and headless overrides), (2) stored `auth.json`, (3) unauthenticated. A non-empty invalid `OPENROUTER_API_KEY` or a corrupt/unreadable `auth.json` fails closed on OpenRouter preflight rather than falling back silently.

**Security:** `code`, `code_verifier`, and API keys are never printed, logged, or embedded in errors or `Debug` output. Stored credentials live only in the user's config directory — never inside a repository or `.doclint/`. `doclint auth` never reads `doclint.toml`.

## Status

All three tiers are implemented and released for Linux `x86_64`. Archives for other platforms are tracked in #10 and package registries in #35. See [docs/architecture.md](docs/architecture.md) for the data model, rule contracts, and distribution design, and [AGENTS.md](AGENTS.md) for contributor and agent workflow rules.
