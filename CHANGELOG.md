# Changelog

What each version changes for users of `doclint`. The 0.2.0 section lists only config you can simplify; for everything else before 0.3.0, see the [GitHub releases](https://github.com/dylanfetch/doclint/releases).

## 0.3.1 (unreleased)

### Changed behavior

- **Baselines are removed.** A config that still sets `[settings] baseline` fails because the key is unknown, and so does a script that passes `--baseline` or `--write-baseline`: delete the key and the flags. If you never used a baseline, a check reports the same findings with the same exit code as before.
  - **Instead,** leave old folders out with `extend_ignore` in `[settings]`, or with `exclude` on a kind or custom rule. Use `--diff-base` to check changed files, and an [inline exception](README.md#inline-exceptions) for one line. With `--diff-base`, a changed file reports its old problems too, and so can an unchanged registry index. The [README](README.md#doclint-check) has the details.
  - **Reports** no longer have the counts `baselined` and `stale`, in the verdict line or in JSON. The `identity` of a finding does not change.
  - **WebAssembly:** a request with the key `baseline` is an error.
  - **Rust API:** `BaselineAction`, `MemoryCheckOptions::baseline`, `CheckReport::baselined`, `CheckReport::stale`, and the `baseline` field of `CheckMode::Lint` are gone.
- **A command that could not run exits `3` instead of `1`**, for example after an invalid config, an unreadable file, or a bad flag. `1` now always means errors, denied warnings, or `lint-rubric` mismatches. A script that reads `1` as "findings or failure" must also handle `3`.
- **Under `--format json`, such a failure prints `{"error": "..."}` on stdout**, which used to stay empty. The message on stderr does not change. Scripts that read the report must check for `error` or for exit `3` first.
- **Files that Git ignores are no longer checked** inside a Git repository, because `settings.respect_gitignore` is now `true` by default. This covers `.gitignore`, `.git/info/exclude`, and global Git excludes, and also a file added with `git add -f` that a pattern matches. To keep checking them, set `respect_gitignore = false`.
  - Wikilinks, suggestions, and rules that list files no longer find them. An ordinary link to one still works.
  - `--unused-config` reports an `extend_ignore` glob that repeats `.gitignore`, and exits `2`. Remove the glob, unless you set `respect_gitignore = false` or also use the config outside Git, for example in a source archive.
  - If that leaves nothing to check, the check fails and names the setting.
- **A semantic run no longer follows symbolic links out of the tree.** `check --semantic` exits `3` before it sends anything when a document it would send is really a file outside `ROOT`; leave that document out with `extend_ignore`. `check` and `lint-rubric` also exit `3` when `.doclint` or the decision cache in it is a symbolic link.
- **A directory in which `include` can match nothing is read only when it is needed.** If it cannot be read, or holds a malformed `.gitignore` or an invalid file name, a check fails only when a wikilink, a suggestion, or a rule needs the full list of files. With `--diff-base`, a changed file whose name or `.gitignore` cannot be read still fails the check.
- **`--unused-config` no longer reports a `dir/**` glob in `extend_ignore` that hides a file**, even if no rule reads the file, because the glob can make a check faster. It still reports one that hides nothing.
- **Rust API:** `Tier3Flags::semantic` is an `Option<bool>`, where `None` leaves the choice to the config, and `RubricOptions::model` is an `Option<String>`. `RubricOptions` has `cases: RubricCases` instead of `pass`, `fail`, and `diff_base`, which are now fields of `RubricCases::Documents`, and a new `repeat`.
- **`lint-rubric` names every case it cannot use in one error** instead of stopping at the first one. An error about a single case keeps its wording.

### New

- **The config can hold the model and the cost cap of semantic rules.** `[settings.semantic]` takes `model` and `max_cost`, and a `[[rules.semantic]]` rule can name its own `model`. `--model` and `--max-cost` override them, and `lint-rubric` reads them too.
- **`enabled = true` in `[settings.semantic]` makes a plain `doclint check` run the semantic rules.** Such a check sends documents to OpenRouter with your key or login and can spend up to `max_cost` each time, also in a repository you only cloned. `--no-semantic` turns the rules off for one run. Without `enabled`, a plain check stays offline as before. The [README](README.md#semantic-rules-in-the-config) has the details.
- **`lint-rubric --cases PATH` calibrates a `diff` or `linked_pair` rule on labeled texts from a TOML file**, without a commit or a document for each example. The model sees what `check` would send for the same texts, with few exceptions. The [README](README.md#case-files) has the format and the exceptions.
- **`lint-rubric --repeat N` shows how far scores vary.** It judges every input `N` times without the decision cache and reports the `spread` of each case. A case whose rounds disagree is observed as `mixed`, which matches no label. Every request is paid for under the same `--max-cost`. Without the flag, reports do not change.
- **A check with a narrow `include` is faster in a repository with many other files.** It no longer lists the rest of the tree unless something needs it, such as a wikilink, a missing link target, or a `[[rules.registry]]` rule. In a test with 300,000 other files, a passing check went from 340 ms to 9 ms.
- **Skipped semantic rules are counted:** without `--semantic`, the verdict ends with, for example, `2 semantic rules skipped` (`"skipped_semantic_rules": 2` in JSON) when that flag alone would have run them on a checked document. The verdict and the exit code do not change. Scripts that parse the verdict line must allow it.
- **Paths that `ignore_paths` hides are counted:** the verdict includes, for example, `3 paths exempted` (`"exempted_paths": 3` in JSON) when a `[[rules.path_refs]]` rule would have reported three references without its `ignore_paths`. A high count can mean that a glob matches too much. The verdict and the exit code do not change. Scripts that parse the verdict line must allow it.
- **The README shows how to run semantic rules [in CI](README.md#semantic-rules-in-ci)**, where exit `75` means an incomplete run, and how to [calibrate a rule](README.md#calibrating-a-rule) before it blocks a change.
- **Findings about new text show what matched.** A finding of a `[[rules.pattern]]` rule with `only_new_text` has a `matched` line in text and a `matched` field in JSON, also with your own `message`, unless only whitespace or a line break matched. A sentence over 200 characters is quoted around the match instead of from its start.
- **Semantic findings show their score**, as a `score` line in text and a number in JSON. A score near `0.5` is a close call. Verdicts do not change.
- **Findings of `linked_pair` rules name the sections that disagree**, with their lines and headings in both documents, as a `sections` line in text and a `sections` object in JSON. The position, the score, and the exit code do not change. The [README](README.md#sections-of-a-linked-pair) has the details.
  - **Cost:** a defective pair now takes up to 24 more requests, under the same `--max-cost`. The first run after the upgrade can send them for a pair whose decision is already cached.
  - If the budget runs out during this search, the run still completes, and a `semantic sections: missing for ...` line (`unlocated` in JSON) counts the findings without sections. Scripts that parse the text report must allow both lines.
- **`[settings] min_version = "0.3.1"`** states the oldest `doclint` a config works with. An older one then says which version the config needs instead of naming a key it does not know. Releases before this one report `min_version` itself as an unknown key.
- **Rust API:** `Finding::matched`, `Finding::score`, and `CheckReport::exempted_paths`.
- **Two opt-in rules for links that start with a slash.** `LNK005` reports a root-relative link such as `/README.md` and names the path from the document. `LNK006` reports a link that starts with `//`, which is a URL without a scheme or a network share. Both cover images too, and a kind can switch one off with `ignore_rules`. They replace a `[[rules.pattern]]` rule that bans `](/`. The [README](README.md#custom-rule-text) has an example.
  - Without `select`, both stay off and nothing changes. `select = ["ALL"]` and `select = ["LNK"]` include them, so such a config can report new errors: add `LNK005` and `LNK006` to `ignore_rules` to keep them off.
- **`check --unused-config` reports stale `ignore_paths` globs.** It lists each glob of a `[[rules.path_refs]]` rule that matches no reference the rule would check, so an exemption cannot outlive the text it was written for. A CI step that runs `--unused-config` can start to exit `2`.
- **A missing path's remedy can name a `prefix_roots` entry.** When a missing path exists below exactly one other directory, the remedy of a `[[rules.path_refs]]` finding gives the entry that resolves it, such as `"clean-v3" = "datasets/run/clean-v3"`. What is reported does not change.
- **`[[rules.path_refs]]` can check paths in inline commands.** With `inline_commands = true`, a missing script or config file in a code span such as `` `python <script> --config=<path>` `` is reported. Only files with an extension below an existing first directory, or below a `prefix_roots` shorthand, are checked. It is off by default. The [README](README.md#doclint-check) has the details.

### Fixed

- **`fenced_flags` reads `--flag=path` and `@path`.** In a flagged code block, the missing file of `--config=<path>` is now reported, and an existing file written as `@<path>` no longer is. A package such as `npm install @org/socket.io` is no finding either, unless a directory named `org` exists. `ignore_paths` matches the path without `--flag=` and `@`, so a glob such as `@scripts/**` no longer has an effect; write `scripts/**` if you still need it.
- **`check --semantic --diff-base` judges links to changed documents.** `linked_pair` and `claim_citation` rules used to skip a document that did not change itself, even when a document it links to did. They now judge those links and report in the unchanged document. A run may send more requests than before, under the same `--max-cost`; if that cap is too low, it exits `75`.
- **The README recipe for removal notes reports fewer ordinary parentheses.** It still finds `(retired)`, `(removed in #28)`, and `(retired May 1, 2026)`, but no longer `(retired routes)` or `(metadata dropped; SVG refused)`. If you copied the `removal-note` rule, copy its `pattern` again from the [README](README.md#checks-for-new-text).
- **The README recipe for new standing rules no longer covers `SKILL.md`**, where most of its findings were ordinary technical text. If you copied the `new-standing-rule` rule, remove `SKILL` from its `files`, unless your skills mostly tell agents how to behave.
- **`check --explain` names both missing flags** for a semantic `diff` rule: `not run without --semantic and --diff-base`.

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
