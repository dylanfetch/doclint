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
    UnusedConfig::find(tree.path(), &policy, selection.expect("select"))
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
    for settings in ["ignore_rules = ['p']", "select = ['LNK']"] {
        let off = format!("[settings]\n{settings}\n\n{typo}");
        assert_eq!(unused(&tree, &off), [], "{settings}");
    }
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
    assert_eq!(unused(&tree, &off), []);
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
        let entries = unused(&tree, config).into_iter();
        let ignores = entries.filter(|(entry, _)| entry.starts_with(EXTEND_IGNORE));
        ignores.count()
    };
    for source in [
        "source_glob = 'src/*.rs'",
        "source_dir_glob = 'src'",
        "source_glob = 'src/*.rs'\nexclude = ['pkg/one/src/**']",
    ] {
        for glob in ["pkg/one/src/**", "pkg/one/README.md", "pkg/one/**"] {
            assert_eq!(ignores(&config(glob, source)), 0, "{glob} {source}");
        }
        assert_eq!(ignores(&config("pkg/x.txt", source)), 1, "{source}");
        let off = config("pkg/one/**", source).replace("\n\n", "\nignore_rules = ['r']\n\n");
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
        ("src/gen/**", "", false),
        ("src/gen/**", files.as_str(), true),
        ("src/gen/**", &dirs, true),
        ("src/gen/**", &excluded, false),
        ("src/gen/**", &off, false),
        ("src/gen/**", generated, true),
        ("src/gen/**", inbound, false),
        ("src/gen/**", linked, false),
        ("wiki/**", "", false),
        ("wiki/**", inbound, true),
        ("wiki/**", linked, true),
        ("wiki/**", PAIRS, true),
        ("wiki/**", &alone, false),
    ] {
        let expected = if used {
            Vec::new()
        } else {
            one(&entry(glob), Reason::HidesUnreadFiles)
        };
        assert_eq!(
            unused(&tree, &config(glob, rest)),
            expected,
            "{glob} {rest}"
        );
    }

    // A link may resolve to a file by an alias, an extension, or an index name.
    for (setting, used) in [
        ("link_extension_aliases = { '.html' = ['.md'] }", true),
        ("link_fallback_extensions = ['.md']", true),
        ("link_index_files = ['a.md']", true),
        ("link_index_files = ['index.md']", false),
        ("link_fallback_extensions = ['.mdx']", false),
    ] {
        let linked = config("wiki/**", "").trim_end().to_owned() + "\n" + setting;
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
