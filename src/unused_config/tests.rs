use super::*;
use crate::testutil::TempTree;
use crate::workspace::SelectionRequest;

fn tree(name: &str, files: &[&str]) -> TempTree {
    let tree = TempTree::new(name);
    for file in files {
        tree.write(file, "");
    }
    tree
}

fn find(tree: &TempTree, config: &str) -> UnusedConfig {
    let policy = CompiledPolicy::compile(config, tree.path()).expect("compile");
    let selection = Selection::select(tree.path(), &policy, SelectionRequest::default());
    UnusedConfig::find(tree.path(), &policy, selection.expect("select")).expect("find")
}

/// Reported entries as `key name value` without the absent parts, each with its reason.
fn unused(tree: &TempTree, config: &str) -> Vec<(String, Reason)> {
    let found = find(tree, config);
    assert!(found.unchecked.is_empty(), "{:?}", found.unchecked);
    let entries = found.unused.into_iter();
    entries
        .map(|entry| {
            let parts = [Some(entry.key), entry.name, entry.value];
            let parts: Vec<String> = parts.into_iter().flatten().collect();
            (parts.join(" "), entry.reason)
        })
        .collect()
}

fn one(entry: &str, reason: Reason) -> Vec<(String, Reason)> {
    vec![(entry.to_owned(), reason)]
}

const PATTERN: &str = "[[rules.pattern]]\nid = 'p'\npattern = 'x'\n";
const ARCHIVE: &str = "[[kinds]]\nname = 'old'\nfiles = ['old/**']\nscope = 'archive'\n";

#[test]
fn each_files_glob_and_each_kind_is_judged_alone() {
    let tree = tree("unused-kinds", &["docs/a.md", "docs/b.md", "src/a.rs"]);
    let kind = |name: &str, keys: &str| format!("[[kinds]]\nname = '{name}'\n{keys}\n");

    let docs = kind("docs", "files = ['docs/*.md']");
    assert_eq!(unused(&tree, &docs), []);
    // A file outside `include` is no document.
    assert_eq!(
        unused(&tree, &kind("docs", "files = ['docs/*.md', 'src/*.rs']")),
        one("kinds.files docs src/*.rs", Reason::MatchesNoDocument)
    );
    let excluded = kind("docs", "files = ['docs/*.md']\nexclude = ['docs/**']");
    let shadowed = docs + &kind("late", "files = ['docs/a.md']");
    for (config, entry) in [(excluded, "kinds docs"), (shadowed, "kinds late")] {
        assert_eq!(
            unused(&tree, &config),
            one(entry, Reason::ClassifiesNoDocument)
        );
    }
}

#[test]
fn a_rule_that_runs_nowhere_is_unused_unless_it_is_off_on_purpose() {
    let tree = tree("unused-rules", &["docs/a.md", "old/a.md"]);
    let old = format!("{ARCHIVE}{PATTERN}files = ['old/*.md']\n");
    assert_eq!(
        unused(&tree, &old),
        one("rules.pattern p", Reason::RunsOnNoDocument)
    );
    assert_eq!(
        unused(&tree, &format!("{PATTERN}exclude = ['**']\n")),
        one("rules.pattern p", Reason::RunsOnNoDocument)
    );
    assert_eq!(unused(&tree, &format!("{ARCHIVE}{PATTERN}")), []);

    // Neither the rule nor its globs are reported when rule selection turns it off.
    let typo = format!("{PATTERN}files = ['doc/*.md']\n");
    assert_eq!(
        unused(&tree, &typo),
        one(
            "rules.pattern.files p doc/*.md",
            Reason::ListMatchesNoDocument
        )
    );
    let off = |settings: &str| unused(&tree, &format!("[settings]\n{settings}\n\n{typo}"));
    assert_eq!(off("select = ['LNK']"), []);
    assert_eq!(
        off("ignore_rules = ['p']"),
        one("settings.ignore_rules p", Reason::HidesNoFinding)
    );
}

#[test]
fn a_registry_rule_is_judged_by_its_indexes() {
    let tree = tree("unused-registry", &["docs/index.md", "old/index.md"]);
    let rule = |index: &str| {
        format!("[[rules.registry]]\nid = 'r'\n{index}\nsource_glob = 'docs/*.md'\n\n{ARCHIVE}")
    };
    assert_eq!(unused(&tree, &rule("index = 'docs/index.md'")), []);
    assert_eq!(unused(&tree, &rule("index_glob = 'docs/index.md'")), []);
    for index in [
        "index = 'docs/absent.md'",
        "index = 'old/index.md'",
        "index_glob = 'pkg/*/index.md'",
    ] {
        assert_eq!(
            unused(&tree, &rule(index)),
            one("rules.registry r", Reason::HasNoIndex),
            "{index}"
        );
    }
    // The kind of the only index turns the rule off, although other kinds leave it on.
    let guide = "[[kinds]]\nname = 'guide'\nfiles = ['docs/**']\nignore_rules = ['r']\n";
    let off = rule("index = 'docs/index.md'") + guide;
    assert_eq!(
        unused(&tree, &off),
        one("kinds.ignore_rules guide r", Reason::HidesNoFinding)
    );
}

#[test]
fn an_extend_ignore_glob_that_decides_whether_registry_globs_match_is_used() {
    // The indexes lie outside `include`, so none is selected. The run still fails when
    // `index_glob` or the source glob matches nothing, and `exclude` plays no part.
    let files = [
        "docs/a.md",
        "pkg/one/README.md",
        "pkg/one/src/a.rs",
        "pkg/x.txt",
    ];
    let tree = tree("unused-registry-globs", &files);
    let config = |glob: &str, source: &str| {
        format!(
            "[settings]\ninclude = ['docs/**']\nextend_ignore = ['{glob}']\n\n\
             [[rules.registry]]\nid = 'r'\nindex_glob = 'pkg/*/README.md'\n{source}\n"
        )
    };
    let ignores = |config: &str| {
        let entries = find(&tree, config).unused.into_iter();
        entries.filter(|entry| entry.key == EXTEND_IGNORE).count()
    };
    for source in [
        "source_glob = 'src/*.rs'",
        "source_dir_glob = 'src'",
        "source_glob = 'src/*.rs'\nexclude = ['pkg/one/src/**']",
    ] {
        for glob in ["pkg/one/src/*.rs", "pkg/one/README.md", "pkg/one/**/*"] {
            assert_eq!(ignores(&config(glob, source)), 0, "{glob} {source}");
        }
        assert_eq!(ignores(&config("pkg/x.txt", source)), 1, "{source}");
        let off = config("pkg/one/**/*", source).replace("\n\n", "\nignore_rules = ['r']\n\n");
        assert_eq!(ignores(&off), 1, "{source}");
    }
}

const PAIRS: &str = "[[rules.semantic]]\nid = 's'\nmode = 'shared_entity_pair'\n\
    entity_field = 'topic'\ncriteria = { true = 'Bad.', false = 'Good.' }\n";

#[test]
fn an_entity_rule_and_the_kinds_also_judge_documents_outside_include() {
    let tree = tree("unused-entities", &["docs/a.md", "wiki/a.md", "old/a.md"]);
    let include = "[settings]\ninclude = ['docs/**']\n\n";
    let pairs = format!("{include}{PAIRS}files = ['docs/*.md', 'wiki/*.md']\n");
    assert_eq!(unused(&tree, &pairs), []);
    // The kind keeps `old/a.md` from being paired, and thus from being sent.
    let archived = format!("{include}{ARCHIVE}{PAIRS}");
    assert_eq!(unused(&tree, &archived), []);
    let without_pairs = format!("{include}{ARCHIVE}");
    assert_eq!(
        unused(&tree, &without_pairs),
        one("kinds.files old old/**", Reason::ListMatchesNoDocument)
    );
    // No linted document starts a pair, so the rule never sends anything.
    let idle = format!("{include}{PAIRS}files = ['wiki/*.md']\n");
    assert_eq!(
        unused(&tree, &idle),
        one("rules.semantic s", Reason::RunsOnNoDocument)
    );
}

#[test]
fn an_extend_ignore_glob_is_used_when_a_check_would_read_what_it_hides() {
    let tree = TempTree::repo("unused-ignores");
    for file in [
        "docs/index.md",
        "docs/draft.md",
        "wiki/a.md",
        "src/gen/a.rs",
        "target/a.md",
        "out/a.md",
    ] {
        tree.write(file, "");
    }
    tree.write(".gitignore", "/out/\n");
    let config = |glob: &str, rest: &str| {
        format!(
            "[settings]\ninclude = ['docs/**']\nrespect_gitignore = true\n\
             extend_ignore = ['{glob}']\n\n{rest}"
        )
    };
    let entry = |glob: &str| format!("settings.extend_ignore {glob}");

    assert_eq!(unused(&tree, &config("docs/draft.md", "")), []);
    // A default, Git, and a glob that names a directory only.
    for glob in ["target/**", "out/**", "src"] {
        assert_eq!(
            unused(&tree, &config(glob, "")),
            one(&entry(glob), Reason::HidesNothing)
        );
    }

    // Any file is enough for a glob that keeps the walk out of its directory.
    assert_eq!(unused(&tree, &config("src/gen/**", "")), []);

    let registry =
        |source: &str| format!("[[rules.registry]]\nid = 'r'\nindex = 'docs/index.md'\n{source}\n");
    let generated = "[[rules.generated]]\nid = 'g'\nfiles = ['docs/index.md']\n\
         start_marker = 'a'\nend_marker = 'b'\nsource_glob = 'src/**/*.rs'\n";
    let inbound = "[[rules.facts]]\nid = 'f'\nrequire_inbound_from = ['wiki/*.md']\n";
    let linked = "[[rules.semantic]]\nid = 's'\nmode = 'linked_pair'\n\
         criteria = { true = 'Bad.', false = 'Good.' }\n";
    let alone = linked.replace("linked_pair", "doc");
    let files = registry("source_glob = 'src/**/*.rs'");
    let dirs = registry("source_dir_glob = 'src/*'");
    let excluded = registry("source_glob = 'src/**/*.rs'\nexclude = ['src/gen/**']");
    let off = files.clone() + "\n[[kinds]]\nname = 'k'\nfiles = ['docs/**']\nignore_rules = ['r']";
    for (glob, rest, used) in [
        ("src/gen/*.rs", "", false),
        ("src/gen/*.rs", files.as_str(), true),
        ("src/gen/*.rs", &dirs, true),
        ("src/gen/*.rs", &excluded, false),
        ("src/gen/*.rs", &off, false),
        ("src/gen/*.rs", generated, true),
        ("src/gen/*.rs", inbound, false),
        ("src/gen/*.rs", linked, false),
        ("wiki/*.md", "", false),
        ("wiki/*.md", inbound, true),
        ("wiki/*.md", linked, true),
        ("wiki/*.md", PAIRS, true),
        ("wiki/*.md", &alone, false),
    ] {
        let expected = if used {
            Vec::new()
        } else {
            one(&entry(glob), Reason::HidesUnreadFiles)
        };
        let mut found = unused(&tree, &config(glob, rest));
        found.retain(|(entry, _)| entry.starts_with(EXTEND_IGNORE));
        assert_eq!(found, expected, "{glob} {rest}");
    }

    // A link may resolve to a file by an alias, an extension, or an index name.
    for (setting, used) in [
        ("link_extension_aliases = { '.html' = ['.md'] }", true),
        ("link_fallback_extensions = ['.md']", true),
        ("link_index_files = ['a.md']", true),
        ("link_index_files = ['index.md']", false),
        ("link_fallback_extensions = ['.mdx']", false),
    ] {
        let linked = config("wiki/*.md", "").trim_end().to_owned() + "\n" + setting;
        assert_eq!(unused(&tree, &linked).is_empty(), used, "{setting}");
    }

    // Overlapping globs both count, and one idle glob shows beside a working one.
    let both = config("docs/draft.md', 'docs/d*.md', 'doc/**", "");
    assert_eq!(
        unused(&tree, &both),
        one(&entry("doc/**"), Reason::HidesNothing)
    );
}

#[cfg(unix)]
#[test]
fn an_unreadable_directory_leaves_only_what_depends_on_it_unchecked() {
    use std::fs::{Permissions, read_dir, set_permissions};
    use std::os::unix::fs::PermissionsExt;

    let tree = tree("unused-locked", &["docs/a.md", "locked/a.md"]);
    let locked = tree.path().join("locked");
    set_permissions(&locked, Permissions::from_mode(0o000)).expect("lock directory");
    // Root can read any directory, which leaves nothing to observe.
    let observable = read_dir(&locked).is_err();
    let prefixes = "[[rules.path_refs]]\nid = 'refs'\n\
         prefix_roots = { 'in/' = 'locked/pkg', 'no/' = 'gone' }\n";
    let ignore = "[settings]\nextend_ignore = ['locked/**', 'nothing/**']\n\n";
    let clean = observable.then(|| find(&tree, ignore));
    let typo = observable.then(|| {
        find(
            &tree,
            &format!("{ignore}{PATTERN}files = ['docs/*.md', 'doc/*']\n"),
        )
    });
    let judged = observable.then(|| find(&tree, &format!("{ignore}{prefixes}")));
    set_permissions(&locked, Permissions::from_mode(0o755)).expect("unlock directory");
    let (Some(clean), Some(typo), Some(judged)) = (clean, typo, judged) else {
        return;
    };
    let values = |entries: &[Entry]| -> Vec<Option<String>> {
        entries.iter().map(|entry| entry.value.clone()).collect()
    };
    assert_eq!(values(&judged.unchecked), [None, Some("in/".to_owned())]);
    assert_eq!(values(&judged.unused), [Some("no/".to_owned())]);

    assert_eq!(clean.verdict(), Verdict::Pass);
    let text = clean.to_text();
    assert!(
        text.starts_with("settings.extend_ignore: not checked: cannot walk the lint root: "),
        "{text}"
    );
    assert!(
        text.ends_with("\nunused config: 0 entries (1 file)\n"),
        "{text}"
    );
    let json = serde_json::to_value(&typo).expect("JSON");
    assert_eq!(json["unchecked"][0]["key"], EXTEND_IGNORE);
    assert_eq!(json["unused"].as_array().map(Vec::len), Some(1));
    assert_eq!(json["unused"][0]["value"], "doc/*");
    assert_eq!(typo.verdict(), Verdict::Warn);
}

#[test]
fn a_prefix_root_must_be_a_directory() {
    let tree = tree("unused-prefixes", &["apps/web/a.md", "vendor/lib/a.txt"]);
    let config = "[settings]\nextend_ignore = ['apps/web/a.md']\ninclude = ['**/*.txt', '**/*.md']\n\n\
         [[rules.path_refs]]\nid = 'refs'\n\
         prefix_roots = { 'web/' = 'apps/web', 'lib/' = 'vendor/lib', 'api/' = 'apps/api', 'f/' = 'vendor/lib/a.txt' }\n";
    let root = |raw: &str| Reason::NoDirectory(RepoPath::parse(raw).expect("valid repo path"));
    let entry = |prefix: &str| format!("rules.path_refs.prefix_roots refs {prefix}");
    // An ignored directory still exists for a path reference.
    assert_eq!(
        unused(&tree, config),
        [
            (entry("api/"), root("apps/api")),
            (entry("f/"), root("vendor/lib/a.txt")),
        ]
    );
}

/// A `path_refs` rule with these `ignore_paths`, then `keys`.
fn exempting(globs: &str, keys: &str) -> String {
    format!(
        "[[rules.path_refs]]\nid = 'refs'\ncheck_dirs = true\nignore_paths = [{globs}]\n{keys}\n"
    )
}

/// The `ignore_paths` globs of `config` that are reported as unused.
fn idle_globs(tree: &TempTree, config: &str) -> Vec<String> {
    let entries = unused(tree, config).into_iter();
    let globs = entries.map(|(entry, reason)| {
        assert_eq!(reason, Reason::ExemptsNoReference, "{entry}");
        let glob = entry.strip_prefix("rules.path_refs.ignore_paths refs ");
        glob.expect("an `ignore_paths` entry").to_owned()
    });
    globs.collect()
}

#[test]
fn an_ignore_paths_glob_is_needed_while_the_rule_would_check_a_reference_it_matches() {
    let tree = TempTree::new("unused-exemptions");
    tree.write("src/lib.rs", "");
    tree.write("src/unnamed.rs", "");
    tree.write(
        "docs/a.md",
        "`src/lib.rs`, `gen/x.rs:12`, `./out/run.json`, `../up/x.md`, `src/sub`, `tools/list`,\n\
         `@app/x.rs`, [`docs/no.md`](no.md).\n\n\
         <!-- doclint-disable-next-line refs -- known -->\n`excused/x.rs`\n\n\
         ```text paths\nflagged/x.rs\n```\n\n```text\nplain/x.rs\n```\n",
    );
    tree.write("old/a.md", "`archived/x.rs`\n");
    tree.write("skip/a.md", "`skipped/x.rs`\n");
    let keys = "exclude = ['skip/**']\nfenced_flags = ['paths']\nprefix_roots = { '@app' = 'src' }";
    for (glob, needed) in [
        // Whether the path exists plays no part, and neither does an inline exception.
        ("src/lib.rs", true),
        ("gen/*.rs", true),
        ("out/**", true),
        ("./out/**", true),
        ("../up/**", true),
        ("src/sub", true),
        ("@app/**", true),
        ("excused/**", true),
        ("flagged/**", true),
        // Named by no document, or matched only as something else than it is written.
        ("never/matches/**", false),
        ("src/unnamed.rs", false),
        ("src/x.rs", false),
        ("gen/x.rs:12", false),
        // Text the rule does not take for a reference: no first directory, a label that
        // `LNK001` settles, a plain fence.
        ("tools/list", false),
        ("docs/no.md", false),
        ("plain/**", false),
        // Documents the rule does not run on.
        ("archived/**", false),
        ("skipped/**", false),
    ] {
        let config = exempting(&format!("'{glob}'"), keys) + ARCHIVE;
        assert_eq!(idle_globs(&tree, &config).is_empty(), needed, "{glob}");
    }

    // Overlapping globs both count, and a stale one shows beside them.
    let several = exempting("'gen/**', 'stale/**', 'gen/x.rs'", keys);
    assert_eq!(idle_globs(&tree, &several), ["stale/**"]);

    // A rule that is off or runs on no document is reported without its globs, if at all.
    let off = format!(
        "[settings]\nselect = ['LNK']\n\n{}",
        exempting("'stale/**'", "")
    );
    assert_eq!(unused(&tree, &off), []);
    let idle = exempting("'stale/**'", "files = ['old/**']") + ARCHIVE;
    assert_eq!(
        unused(&tree, &idle),
        one("rules.path_refs refs", Reason::RunsOnNoDocument)
    );
}

#[test]
fn ignore_paths_globs_are_judged_by_the_path_of_a_command_argument() {
    let tree = TempTree::new("unused-exemptions-commands");
    tree.write("scripts/real.sh", "");
    let command = "run @scripts/gone.sh @org/socket.io --out=gen/x.json";
    let fence = format!("```sh\n{command}\n```\n");
    let inline = format!("`{command}`\n");
    // An inline command also needs the first directory of a plain path.
    tree.write("gen/a.json", "");
    for (glob, needed) in [
        ("scripts/**", true),
        ("gen/**", true),
        // The text before the path is no part of it.
        ("@scripts/**", false),
        ("--out=gen/**", false),
        // `org/` is no directory, so the word is a package and needs no exemption.
        ("org/**", false),
        ("@org/**", false),
    ] {
        for (text, key) in [
            (&fence, "fenced_flags = ['sh']"),
            (&inline, "inline_commands = true"),
        ] {
            tree.write("a.md", text);
            let config = exempting(&format!("'{glob}'"), key);
            assert_eq!(
                idle_globs(&tree, &config).is_empty(),
                needed,
                "{glob} {key}"
            );
        }
    }
}

#[test]
fn ignore_paths_globs_are_unchecked_when_a_document_cannot_be_read() {
    let tree = TempTree::new("unused-exemptions-unread");
    tree.write("a.md", "`gen/x.rs`\n");
    tree.write("b.md", b"\xff");
    let found = find(&tree, &exempting("'gen/**', 'stale/**'", ""));
    assert_eq!(found.verdict(), Verdict::Pass);
    assert!(found.unused.is_empty(), "{:?}", found.unused);
    let globs = found.unchecked.iter().map(|entry| {
        assert_eq!(entry.key, "rules.path_refs.ignore_paths");
        let reason = entry.reason.to_string();
        assert!(reason.contains("b.md"), "{reason}");
        entry.value.as_deref()
    });
    assert_eq!(
        globs.collect::<Vec<_>>(),
        [Some("gen/**"), Some("stale/**")]
    );
}

/// `loop` links to itself, so looking up a directory of that name fails.
#[cfg(unix)]
#[test]
fn a_failed_first_directory_lookup_leaves_only_the_globs_that_need_it_unchecked() {
    let tree = TempTree::new("unused-exemptions-lookup");
    tree.write("a.md", "`loop/list` `loop/x.rs`\n");
    std::os::unix::fs::symlink("loop", tree.path().join("loop")).expect("create link");
    let found = find(&tree, &exempting("'loop/list', 'loop/*', 'stale/**'", ""));
    let values = |entries: &[Entry]| -> Vec<Option<String>> {
        entries.iter().map(|entry| entry.value.clone()).collect()
    };
    assert_eq!(values(&found.unchecked), [Some("loop/list".to_owned())]);
    assert_eq!(values(&found.unused), [Some("stale/**".to_owned())]);
}

/// `ignore_rules` entries reported as unused and as unchecked, as `selector` or
/// `kind selector`.
///
/// Also checks the promise behind the first list: with all of them removed from the
/// config, a check finds nothing of the rules they name.
fn ignored(tree: &TempTree, config: &str) -> (Vec<String>, Vec<String>) {
    let found = find(tree, config);
    let of = |entries: Vec<Entry>| -> Vec<(Option<String>, String)> {
        let entries = entries.into_iter();
        let entries = entries.filter(|entry| entry.key.ends_with(".ignore_rules"));
        entries
            .map(|entry| (entry.name, entry.value.expect("a selector")))
            .collect()
    };
    let (unused, unchecked) = (of(found.unused), of(found.unchecked));

    // Every case has its list on one line, after the name of the kind.
    let mut name = None;
    let lines = config.lines().map(|line| {
        if let Some(value) = line.strip_prefix("name = ") {
            name = Some(value.trim_matches('\'').to_owned());
        }
        let Some((key, selectors)) = line.split_once("ignore_rules = [") else {
            return format!("{line}\n");
        };
        let selectors = selectors.trim_end_matches(']').split(", ");
        let kept = selectors.filter(|selector| {
            let selector = selector.trim_matches('\'');
            let mut unused = unused.iter();
            !unused.any(|(kind, value)| *kind == name && value == selector)
        });
        let kept: Vec<_> = kept.collect();
        format!("{key}ignore_rules = [{}]\n", kept.join(", "))
    });
    let without: String = lines.collect();
    let without = CompiledPolicy::compile(&without, tree.path()).expect("compile");
    let policy = CompiledPolicy::compile(config, tree.path()).expect("compile");
    if !unused.is_empty() {
        for finding in findings(tree.path(), &without).expect("check") {
            let kind = without.for_doc(&finding.file).kind();
            let kind = kind.map(|kind| kind.name.as_str());
            let hidden = policy.ignore_entries().find(|ignored| {
                let mut unused = unused.iter();
                unused.any(|(name, value)| {
                    name.as_deref() == ignored.kind && *value == ignored.entry.selector
                }) && (ignored.kind.is_none() || ignored.kind == kind)
                    && ignored.entry.rules.contains(finding.code())
            });
            assert!(hidden.is_none(), "{config}\n{hidden:?} hides {finding:?}");
        }
    }

    let render = |entries: Vec<(Option<String>, String)>| {
        let entries = entries.into_iter();
        let parts = entries.map(|(kind, value)| [kind, Some(value)]);
        parts
            .map(|parts| parts.into_iter().flatten().collect::<Vec<_>>().join(" "))
            .collect()
    };
    (render(unused), render(unchecked))
}

/// Asserts what [`ignored`] returns for each `(config, unused, unchecked)`.
fn assert_ignored(tree: &TempTree, cases: &[(&str, &[&str], &[&str])]) {
    for (config, unused, unchecked) in cases {
        let expected = (
            unused.iter().map(ToString::to_string).collect(),
            unchecked.iter().map(ToString::to_string).collect(),
        );
        assert_eq!(ignored(tree, config), expected, "{config}");
    }
}

const TONE: &str = "[[rules.semantic]]\nid = 'LNKtone'\nmode = 'doc'\n\
    criteria = { true = 'Bad.', false = 'Good.' }\n";

#[test]
fn an_ignored_rule_is_needed_only_while_it_would_find_something() {
    let tree = TempTree::new("unused-ignored-rules");
    tree.write("a.md", "[gone](gone.md)\n");
    assert_ignored(
        &tree,
        &[
            ("settings.ignore_rules = ['LNK001']", &[], &[]),
            (
                "settings.ignore_rules = ['LNK003', 'LNK001', 'STR']",
                &["LNK003", "STR"],
                &[],
            ),
            ("settings.ignore_rules = ['LNK']", &[], &[]),
            ("settings.ignore_rules = ['ALL']", &[], &[]),
            // Off anyway: opt-in, or missing from `select`.
            ("settings.ignore_rules = ['STR003']", &["STR003"], &[]),
            (
                "settings.select = ['STR']\nsettings.ignore_rules = ['LNK001']",
                &["LNK001"],
                &[],
            ),
            // Each of two entries for one finding would look unneeded by itself.
            ("settings.ignore_rules = ['LNK001', 'LNK']", &[], &[]),
        ],
    );
}

#[test]
fn an_ignored_rule_of_a_kind_is_judged_by_the_documents_of_that_kind() {
    let tree = TempTree::new("unused-ignored-kinds");
    tree.write("a/x.md", "[gone](gone.md)\n");
    tree.write("b/x.md", "Text.\n");
    let kind = |name: &str, files: &str| {
        format!("[[kinds]]\nname = '{name}'\nfiles = ['{files}']\nignore_rules = ['LNK001']\n")
    };
    let both = kind("a", "a/*") + &kind("b", "b/*");
    let everywhere = format!("settings.ignore_rules = ['LNK001']\n{both}");
    // The kind itself is reported, so its entry is not.
    let (typo, late) = (kind("c", "c/*"), kind("a", "a/*") + &kind("late", "a/*"));
    assert_ignored(
        &tree,
        &[
            (&both, &["b LNK001"], &[]),
            (&everywhere, &["b LNK001"], &[]),
            (&typo, &[], &[]),
            (&late, &[], &[]),
        ],
    );
    assert_eq!(
        unused(&tree, &typo),
        one("kinds.files c c/*", Reason::ListMatchesNoDocument)
    );

    // Settings, then each kind with everything about it.
    let globs = kind("b", "b/*', 'typo/*") + &kind("d", "d/*");
    let ordered = format!("settings.ignore_rules = ['STR']\n{globs}");
    let entries = unused(&tree, &ordered).into_iter();
    assert_eq!(
        entries.map(|(entry, _)| entry).collect::<Vec<_>>(),
        [
            "settings.ignore_rules STR",
            "kinds.files b typo/*",
            "kinds.ignore_rules b LNK001",
            "kinds.files d d/*",
        ]
    );
}

#[test]
fn ignored_rules_that_depend_on_each_other_are_judged_together() {
    let missing = TempTree::new("unused-ignored-refs");
    missing.write("a.md", "[`docs/gone.md`](docs/gone.md)\n");
    let refs = "[[rules.path_refs]]\nid = 'refs'\n";
    // `refs` leaves the missing link to `LNK001`, but only while that rule is on.
    let both = format!("settings.ignore_rules = ['LNK001', 'refs']\n{refs}");
    assert_ignored(&missing, &[(&both, &[], &[])]);

    let excused = TempTree::new("unused-ignored-exceptions");
    let exception = |rule: &str, link: &str| {
        format!("<!-- doclint-disable-next-line {rule} -- known -->\n[x]({link})\n")
    };
    excused.write("a.md", exception("LNK003", "file:///srv/x.md"));
    assert_ignored(
        &excused,
        &[
            ("settings.ignore_rules = ['LNK003']", &["LNK003"], &[]),
            // The exception is unused while `LNK003` is off.
            ("settings.ignore_rules = ['EXC001']", &["EXC001"], &[]),
            (
                "settings.ignore_rules = ['EXC001', 'LNK003']",
                &["EXC001", "LNK003"],
                &[],
            ),
        ],
    );

    // `LNK` stays because of the semantic rule, so `EXC001` is judged with it in place.
    let linked = TempTree::new("unused-ignored-unchecked");
    linked.write("a.md", exception("LNK001", "gone.md"));
    let tone = format!("settings.ignore_rules = ['EXC001', 'LNK']\n{TONE}");
    assert_ignored(&linked, &[(&tone, &[], &["LNK"])]);
}

#[test]
fn an_ignored_registry_rule_is_judged_by_its_indexes() {
    let tree = tree("unused-ignored-registry", &["docs/index.md", "docs/a.md"]);
    let rule = |index: &str| {
        format!(
            "settings.ignore_rules = ['STR', 'r']\n[[rules.registry]]\nid = 'r'\n\
             {index}\nsource_glob = '*.md'\n"
        )
    };
    let (matches, nothing) = (
        rule("index_glob = 'docs/index.md'"),
        rule("index_glob = 'pkg/*/index.md'"),
    );
    assert_ignored(
        &tree,
        &[(&matches, &["STR"], &[]), (&nothing, &[], &["STR", "r"])],
    );
    let failed = find(&tree, &nothing).unchecked;
    let reason = failed[0].reason.to_string();
    assert!(
        reason.starts_with("the check without it failed: ") && reason.contains("pkg/*/index.md"),
        "{reason}"
    );
}

#[test]
fn an_ignored_rule_that_a_plain_check_does_not_run_is_unchecked() {
    let tree = tree("unused-ignored-tiers", &["docs/a.md", "legal/a.md"]);
    let frozen = "[[kinds]]\nname = 'legal'\nfiles = ['legal/**']\nscope = 'frozen'\n";
    let frz = "settings.ignore_rules = ['FRZ001']\n";
    let docs = "[[kinds]]\nname = 'docs'\nfiles = ['docs/**']\nignore_rules = ['FRZ001']\n";
    let tone = "settings.ignore_rules = ['LNKtone', 'STR']\n";
    let new_text = "settings.ignore_rules = ['strict']\n\n[[rules.pattern]]\nid = 'strict'\n\
                    pattern = 'x'\nonly_new_text = true\n";
    assert_ignored(
        &tree,
        &[
            (frz, &["FRZ001"], &[]),
            (&format!("{frz}{frozen}"), &[], &["FRZ001"]),
            // The rule runs for frozen documents only, which this kind has none of.
            (&format!("{frozen}{docs}"), &["docs FRZ001"], &[]),
            (&format!("{tone}{TONE}"), &["STR"], &["LNKtone"]),
            (new_text, &[], &["strict"]),
            (
                &format!("settings.select = ['STR']\n{tone}{TONE}"),
                &["LNKtone", "STR"],
                &[],
            ),
        ],
    );
    let found = find(&tree, &format!("{frz}{frozen}"));
    assert_eq!(found.verdict(), Verdict::Pass);
    assert!(matches!(&found.unchecked[0].reason,
        Reason::RuleNotEvaluated(rule) if rule.as_str() == "FRZ001"));
}
