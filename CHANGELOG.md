# Changelog

What each version changes for users of `doclint`. The 0.2.0 section lists only config you can simplify; for everything else before 0.3.0, see the [GitHub releases](https://github.com/dylanfetch/doclint/releases).

## 0.3.1 (unreleased)

### Changed behavior

- **`doclint check --write-baseline` updates an existing file instead of replacing it.** It keeps comments, the order of the lines, and every line that the run could not check, such as those of other files under `--file`. A malformed file is now an error; to start over, delete the file first. The [README](README.md#doclint-check) describes what is removed.
- **`--write-baseline` prints a summary:** the accepted findings by rule, and how many entries were added, removed, and are in the file. The first line did not change. JSON has the new keys `rules`, `added`, `removed`, and `entries`.
- **Rust API:** `BaselineAction::Write` has the named fields `path` and `rules`.

### New

- **Comments in a baseline:** lines that start with `#` and blank lines are allowed. `doclint` 0.3.0 and older reject a file that has them.
- **`--baseline-rule`** limits `--write-baseline` to the rules you name, such as `--baseline-rule LNK001`.
- **`doclint init --stdout`** prints the starter config instead of creating a file. The Rust API has it as `STARTER_CONFIG`.

### Fixed

- **`check --semantic --diff-base` judges links to changed documents.** `linked_pair` and `claim_citation` rules used to skip a document that did not change itself, even when a document it links to did. They now judge those links and report in the unchanged document. A run may send more requests than before, under the same `--max-cost`; if that cap is too low, it exits `75`.
- **The README recipe for removal notes reports fewer ordinary parentheses.** It still finds `(retired)`, `(removed in #28)`, and `(retired May 1, 2026)`, but no longer `(retired routes)` or `(metadata dropped; SVG refused)`. If you copied the `removal-note` rule, copy its `pattern` again from the [README](README.md#checks-for-new-text).

## 0.3.0 (2026-12-29)

A config that works on 0.2.0 stays valid. Three changes can turn a passing check into a failing one: a check that selects no files, paths written with a line number or an anchor, and wikilinks to files in a nested `node_modules`.

### Changed behavior

- **A check that selects no files fails.** A typo in `settings.include` used to pass without checking anything. Runs with `--file` or `--diff-base` may still select nothing.
- **`[[rules.path_refs]]` checks paths with a line number or an anchor**, such as `src/main.rs:12`, `src/main.rs:12-20`, and `docs/architecture.md#module-map`. Only the file is checked, not the line or the anchor. To accept a finding, add the path without its suffix to `ignore_paths`.
- **`[[rules.path_refs]]` reports fewer false positives.** A versioned ID such as `org/model-1.2` is no longer read as a file, and a link label that names its own missing target is reported once, by `LNK001`.
- **The verdict starts with the number of files**, as in `verdict: pass (17 files, 0 errors, 0 warnings)`, and JSON reports have `"files": 17`. Update scripts that parse the verdict line.
- **`node_modules` is ignored by default at any depth**, not only at the lint root. Direct links to files there still work, but wikilinks no longer find them. The other default ignores still cover the lint root only.
- **An unreadable symbolic link** fails a run only when a checked file, link, or rule depends on it.
- **Rust API:** `schema` takes a `SchemaView`, and `check_memory`, like the WebAssembly module, returns an error for a tree without a file to lint. `CheckMode` has the new variant `UnusedConfig`.

### New

- **Inline exceptions:** `<!-- doclint-disable-next-line RULE-ID -- reason -->` excuses one rule on the next line. The verdict counts them, and the new warning `EXC001` reports one that is malformed or excuses nothing.
- **`[[rules.path_refs]]`:** `ignore_paths` exempts names that only look like paths, and `doc_relative` also accepts paths beside the document.
- **`[[rules.pattern]]`:** `include_frontmatter = true` also searches the YAML frontmatter, including its keys and comments.
- **Checks for new text:** `only_new_text = true` on `[[rules.pattern]]` reports only sentences added since `--diff-base` and quotes them. The [README](README.md#checks-for-new-text) has recipes that warn about standing rules, credits, and removal notes that a change adds.
- **Semantic `diff` findings quote the added text**, also after a `message` of your own.
- **`[[rules.registry]]`:** `index_glob` checks every matching index with one rule, and `source_dir_glob` lists directories instead of files.
- **`[[kinds]]`:** `exclude` leaves files out of a kind.
- **Skipped links are counted:** the verdict ends with, for example, `84 links skipped` (`"skipped_links": 84` in JSON) when `settings.ignore_unmounted_file_urls` kept links from `LNK003`. Scripts that parse the verdict line must allow it.
- **Stale baseline entries are counted:** the verdict shows, for example, `12 baselined, 3 stale` (`"stale": 3` in JSON) when a check of the whole tree finds baseline lines that hide nothing. The [README](README.md#doclint-check) says how to remove them. Scripts that parse the verdict line must allow it.
- **`doclint check --unused-config`** lists config that has no effect: `files` globs that match nothing, kinds and rules that no document is left for, unneeded `extend_ignore` globs, `prefix_roots` directories that do not exist, and `ignore_rules` entries whose rules would report nothing. It exits `2` when it finds any. An ordinary check does not change. See the [README](README.md#unused-config).
- **`doclint schema --all`** prints every config section with its example in one call.

### Config you can simplify

- **`check_dirs = false`** that is there only because of remote names or API methods: turn it on and list those names in `ignore_paths`.
- **One `[[rules.registry]]` table per section index:** use a single rule with `index_glob`. The rule ID changes, so write the baseline again.
- **One `[[rules.path_refs]]` table per package** for paths relative to that package: use `doc_relative = true`.
- **A `[[kinds]]` table that only keeps files out of a later kind:** use `exclude` on that kind.
- **A whole file exempted for one legitimate use:** use an inline exception.

## 0.2.0 (2026-12-22)

### Config you can simplify

- **An `LNK003` ignore that exists because of `file://host/...` links:** remove it and map the host's directory in `settings.file_url_roots`, as in `"file://host/share" = "."`. Links below that prefix are then checked instead of skipped, so broken ones are reported.
- **`.obsidian/**` and `.trash/**` in `extend_ignore`:** remove them; both are ignored by default. Keep them if you set `ignore`, which replaces the defaults.
