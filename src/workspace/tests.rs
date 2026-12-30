//! Staged loader tests over throwaway trees.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use super::index::WikiMatch;
use super::*;
use crate::config::CompiledPolicy;
#[cfg(feature = "semantic")]
use crate::config::CustomRule;
use crate::git::ChangedPaths;
use crate::git::GitError;
use crate::markdown::{FrontmatterState, SpanProvenance, WikilinkFragment};
use crate::testutil::TempTree;

fn path(raw: &str) -> RepoPath {
    RepoPath::parse(raw).expect("valid repo path")
}

fn names<'a>(paths: impl IntoIterator<Item = &'a RepoPath>) -> Vec<&'a str> {
    paths.into_iter().map(RepoPath::as_str).collect()
}

/// Every file of the tree, assets included.
fn files(inventory: &Inventory) -> &BTreeSet<RepoPath> {
    &inventory.full().expect("readable tree").files
}

fn policy(tree: &TempTree, config: &str) -> CompiledPolicy {
    CompiledPolicy::compile(config, tree.path()).expect("valid config")
}

fn select(tree: &TempTree, config: &str, files: &[&str]) -> Result<Selection, WorkspaceError> {
    let files: Vec<String> = files.iter().map(|&file| file.to_owned()).collect();
    let request = SelectionRequest {
        files: &files,
        diff_base: None,
    };
    Selection::select(tree.path(), &policy(tree, config), request)
}

fn changed_scope(changed: &[&str]) -> DiffScope {
    DiffScope::Changed(ChangedPaths {
        paths: changed.iter().map(|raw| path(raw)).collect(),
        ..ChangedPaths::default()
    })
}

/// Runs all three stages and returns the loaded documents.
fn load(tree: &TempTree, config: &str) -> (PathIndex, CompiledPolicy, LoadedDocs) {
    let policy = policy(tree, config);
    let selection = select(tree, config, &[]).expect("selection");
    let index = PathIndex::new(tree.path(), selection.inventory.clone());
    let docs = LoadedDocs::load(&selection, &index, &policy).expect("load");
    (index, policy, docs)
}

/// `(raw destination, outcome)` of every link in the document at `source`.
/// One line per link of the document at `source`: `raw => outcome`.
fn outcomes(tree: &TempTree, config: &str, source: &str) -> Vec<String> {
    let (_, _, docs) = load(tree, config);
    let doc = docs.get(&path(source)).expect("loaded document");
    let links = doc.links.iter();
    links
        .map(|link| format!("{} => {}", link.raw, show(&link.outcome)))
        .collect()
}

fn show_target(target: &RepoTarget) -> String {
    match target {
        RepoTarget::Root => "root".to_owned(),
        RepoTarget::File(path) => format!("file {path}"),
        RepoTarget::Directory(path) => format!("dir {path}"),
        RepoTarget::Generated(path) => format!("generated {path}"),
        RepoTarget::Missing(path) => format!("missing {path}"),
    }
}

/// Compact rendering of an outcome, so expectations read as one line per link.
fn show(outcome: &LinkOutcome) -> String {
    let anchor = |fragment: &Option<String>| {
        let fragment = fragment.as_ref();
        fragment.map_or_else(String::new, |fragment| format!(" #{fragment}"))
    };
    let wiki_fragment = |fragment: &Option<WikilinkFragment>| match fragment {
        Some(WikilinkFragment::Heading(heading)) => format!(" #{heading}"),
        Some(WikilinkFragment::Block(block)) => format!(" ^{block}"),
        None => String::new(),
    };
    match outcome {
        LinkOutcome::Repo {
            target, fragment, ..
        } => show_target(target) + &anchor(fragment),
        LinkOutcome::Wiki {
            candidates,
            fragment,
        } => format!(
            "wiki {}{}",
            names(candidates).join(" | "),
            wiki_fragment(fragment)
        ),
        LinkOutcome::WikiUnresolved { fragment, .. } => {
            format!("unresolved{}", wiki_fragment(fragment))
        }
        LinkOutcome::EscapesRoot { decoded } => format!("escapes {decoded}"),
        LinkOutcome::AbsoluteLocal { decoded } => format!("absolute {decoded}"),
        LinkOutcome::MalformedUrl => "malformed URL".to_owned(),
        LinkOutcome::Invalid(invalid) => format!("invalid {invalid:?}"),
        LinkOutcome::External { scheme } => format!("external {scheme}"),
        LinkOutcome::SchemeRelative => "scheme-relative".to_owned(),
        LinkOutcome::UnknownScheme { scheme } => format!("unknown scheme {scheme}"),
        LinkOutcome::FileUrl { url, fragment } => {
            let location = match &url.location {
                FileLocation::Repo { mount, target } => {
                    format!("{mount} -> {}", show_target(target))
                }
                FileLocation::External { mount, path } => {
                    format!("{mount} -> outside {}", path.display())
                }
                FileLocation::Unmounted => "unmounted".to_owned(),
                FileLocation::RemoteHost(host) => format!("host {host}"),
                FileLocation::Ignored { prefix } => format!("ignored by {prefix}"),
            };
            let space = if url.literal_space {
                " (literal space)"
            } else {
                ""
            };
            format!("url {}{space}: {location}{}", url.path, anchor(fragment))
        }
    }
}

#[test]
fn published_links_use_exact_paths_then_ordered_indexed_sources() {
    let tree = TempTree::new("ws-published");
    for file in [
        "home.md",
        "site/home.md",
        "site/index.md",
        "site/topic.md",
        "site/topic.mdx",
        "site/final",
        "site/final.md",
        "site/final.html",
        "site/section/index.md",
        "site/section.md",
        "site/other/keep.txt",
        "site/other.md",
        "site/v1.2 notes.md",
        "site/v1.2.md",
        "site/changelog/0.4.0.md",
        "site/about..md",
        "site/.html.md",
        "site/private.md",
        "site/only.md",
    ] {
        tree.write(file, "");
    }
    let config = r#"[settings]
root_link_base = "site"
extend_ignore = ["site/private.md", "site/final.html"]
link_fallback_extensions = [".mdx", ".md"]
link_index_files = ["home.md", "index.md"]
link_extension_aliases = { ".html" = [".md", ".mdx"], ".web" = [".html"] }
generated_targets = ["site/final.html", "site/topic", "site/missing.md", "site/ghost.png"]
file_url_roots = { "/repo" = "." }
"#;
    tree.write(
        "read.md",
        "\
[base](/) [absolute](/topic?next=/about#%41) [alias](site/topic.html) [case](/topic.HTML)
[exact](/final) [ignored](/final.html) [exact ignored](/private.md) [hidden](/private)
[dir](/section) [slash](/section/) [no index](/other/) [no slash](/other)
[missing dir](/only/) [encoded](/only%2F?x) [escape](/%2E%2E/only) [double](/%256Fnly)
[space](/v1.2%20notes) [ver](/v1.2#v) [rel](/changelog/0.4.0) [dot](/about.) [dotfile](/.html) [chain](/only.web)
![image](/only) ![dir](/section/) ![alias](/topic.html) [mount](file:///repo/site/only)
[typo](/missing) [declared](/x/../missing.md#absent) ![img](/ghost.png)
[mounted](file:///repo/site/missing.md) [same](#here) [[only.html]] ![[only.html]]
",
    );
    assert_eq!(
        outcomes(&tree, config, "read.md"),
        [
            "/ => file site/home.md",
            "/topic?next=/about#%41 => file site/topic.mdx #A",
            "site/topic.html => file site/topic.md",
            "/topic.HTML => missing site/topic.HTML",
            "/final => file site/final",
            "/final.html => file site/final.html",
            "/private.md => file site/private.md",
            "/private => missing site/private",
            "/section => file site/section/index.md",
            "/section/ => file site/section/index.md",
            "/other/ => dir site/other",
            "/other => dir site/other",
            "/only/ => missing site/only",
            "/only%2F?x => missing site/only",
            "/%2E%2E/only => escapes /../only",
            "/%256Fnly => missing site/%6Fnly",
            "/v1.2%20notes => file site/v1.2 notes.md",
            "/v1.2#v => file site/v1.2.md #v",
            "/changelog/0.4.0 => file site/changelog/0.4.0.md",
            "/about. => file site/about..md",
            "/.html => file site/.html.md",
            "/only.web => missing site/only.web",
            "/only => missing site/only",
            "/section/ => dir site/section",
            "/topic.html => missing site/topic.html",
            "file:///repo/site/only => url /repo/site/only: /repo -> missing site/only",
            "/missing => missing site/missing",
            "/x/../missing.md#absent => generated site/missing.md #absent",
            "/ghost.png => generated site/ghost.png",
            "file:///repo/site/missing.md => url /repo/site/missing.md: /repo -> generated site/missing.md",
            "#here => file read.md #here",
            "only.html => unresolved",
            "only.html => unresolved",
        ]
    );
    tree.write("read.md", "[root](/#top)");
    assert_eq!(outcomes(&tree, "", "read.md"), ["/#top => root #top"]);
    assert_eq!(
        outcomes(&tree, "[settings]\nlink_index_files=['home.md']", "read.md"),
        ["/#top => file home.md #top"]
    );
}

#[test]
fn stray_delimiters_are_only_detected_immediately_before_a_leading_url() {
    let tree = TempTree::new("ws-delimiters");
    tree.write("a.md", "\
[x](<(https://example.org)>) [y](<]https://example.org/a>) [web](https://example.org)
[path](<dir/(https://example.org)>) [query](a.md?q=]https://example.org) [frag](#]https://example.org)
[relative](//example.org/path) [local]((notes).md)
");
    assert_eq!(
        outcomes(&tree, "", "a.md"),
        [
            "(https://example.org) => malformed URL",
            "]https://example.org/a => malformed URL",
            "https://example.org => external https",
            "dir/(https://example.org) => missing dir/(https:/example.org)",
            "a.md?q=]https://example.org => file a.md",
            "#]https://example.org => file a.md #]https://example.org",
            "//example.org/path => scheme-relative",
            "(notes).md => missing (notes).md",
        ]
    );
}

#[test]
fn selection_follows_settings_and_gitignore() {
    let tree = TempTree::repo("ws-walk");
    tree.write(".gitignore", "target/\n*.secret.md\n");
    for file in [
        "README.md",
        "docs/guide.md",
        "docs/plan.secret.md",
        "docs/scratch.tmp.md",
        ".hidden/note.md",
        "assets/logo.png",
        "drafts/idea.md",
        ".doclint/notes.md",
        "target/fixture.md",
        "node_modules/pkg/README.md",
        "target",
    ] {
        if file != "target" {
            tree.write(file, "");
        }
    }

    // Defaults prune `target/`, `node_modules/` and what Git ignores; dotfiles stay.
    let default = select(&tree, "", &[]).expect("default selection");
    assert_eq!(
        names(&default.targets),
        [
            ".hidden/note.md",
            "README.md",
            "docs/guide.md",
            "docs/scratch.tmp.md",
            "drafts/idea.md",
        ]
    );
    // Assets outside `include` are indexed but never linted.
    assert!(files(&default.inventory).contains(&path("assets/logo.png")));
    assert!(files(&default.inventory).contains(&path(".gitignore")));
    assert!(
        !files(&default.inventory)
            .iter()
            .any(|file| file.as_str().starts_with("target/")
                || file.as_str().starts_with(".doclint/"))
    );
    assert_eq!(default.diff, DiffScope::NotRequested);
    assert_eq!(default.frozen_changed, []);

    // An explicit empty `ignore` clears the built-in globs, but not Git's rules.
    let unignored = select(&tree, "[settings]\nignore = []", &[]).expect("no own ignores");
    assert!(unignored.targets.contains(&path(".doclint/notes.md")));
    assert!(!unignored.targets.contains(&path("target/fixture.md")));
    let config = "[settings]\nignore = []\nrespect_gitignore = false";
    let everything = select(&tree, config, &[]).expect("no ignores");
    for kept in [
        ".doclint/notes.md",
        "target/fixture.md",
        "node_modules/pkg/README.md",
        "docs/plan.secret.md",
    ] {
        assert!(everything.targets.contains(&path(kept)), "{kept}");
    }
    assert!(files(&everything.inventory).contains(&path(".git/HEAD")));

    let extended = "[settings]\nextend_ignore = ['drafts/**', 'docs/*.tmp.md']";
    let narrowed = select(&tree, extended, &[]).expect("extended ignores");
    assert_eq!(
        names(&narrowed.targets),
        [".hidden/note.md", "README.md", "docs/guide.md"]
    );
    assert!(!files(&narrowed.inventory).contains(&path("drafts/idea.md")));
}

#[cfg(unix)]
#[test]
fn walk_errors_propagate_unless_the_directory_is_pruned() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let tree = TempTree::new("ws-walk-errors");
    tree.write("docs/guide.md", "");
    tree.write("locked/secret.md", "");
    symlink("guide.md", tree.path().join("docs/alias.md")).expect("file symlink");
    symlink("absent.md", tree.path().join("docs/dangling.md")).expect("dangling symlink");
    symlink("../docs", tree.path().join("docs/loop")).expect("directory symlink");
    // Ignored by default at any depth, so it may be unreadable under both configs below.
    tree.write("a/node_modules/pkg/README.md", "");
    let locked = ["locked", "a/node_modules"].map(|dir| tree.path().join(dir));
    let set_mode = |mode| {
        locked
            .iter()
            .try_for_each(|dir| fs::set_permissions(dir, fs::Permissions::from_mode(mode)))
    };
    set_mode(0o000).expect("lock directory");

    // Root can read any directory, which leaves nothing to observe.
    if fs::read_dir(&locked[0]).is_err() {
        let err = select(&tree, "", &[]).expect_err("unreadable directory");
        assert!(matches!(err, WorkspaceError::Walk(_)), "{err}");
        assert!(err.to_string().contains("locked"), "{err}");
    }
    // A pruned directory is never opened. Links to files count; other links do not.
    let pruned = select(&tree, "[settings]\nextend_ignore = ['locked/**']", &[]);
    set_mode(0o755).expect("unlock directory");
    assert_eq!(
        names(&pruned.expect("pruned").targets),
        ["docs/alias.md", "docs/guide.md"]
    );

    let missing = Selection::select(
        &tree.path().join("absent"),
        &policy(&tree, ""),
        SelectionRequest::default(),
    );
    assert!(matches!(missing, Err(WorkspaceError::Root { .. })));
    let not_a_dir = Selection::select(
        &tree.path().join("docs/guide.md"),
        &policy(&tree, ""),
        SelectionRequest::default(),
    );
    assert!(matches!(not_a_dir, Err(WorkspaceError::Root { .. })));
}

#[test]
fn file_scope_is_normalized_once_and_rejects_missing_paths() {
    let tree = TempTree::new("ws-files");
    for file in [
        "docs/a.md",
        "docs/b.md",
        "assets/logo.png",
        "node_modules/pkg/README.md",
    ] {
        tree.write(file, "");
    }

    let repeated = select(
        &tree,
        "",
        &["./docs/a.md", "docs//a.md", "docs/sub/../a.md"],
    );
    assert_eq!(names(&repeated.expect("repeated").targets), ["docs/a.md"]);
    // Existing files that are ignored or not included name no target, without error.
    let unlinted = select(
        &tree,
        "",
        &["assets/logo.png", "node_modules/pkg/README.md"],
    );
    assert_eq!(unlinted.expect("unlinted").targets, []);

    let missing = select(&tree, "", &["docs/a.md", "docs/gone.md"]).expect_err("missing file");
    assert!(
        matches!(&missing, WorkspaceError::MissingFile { path } if path.as_str() == "docs/gone.md"),
        "{missing}"
    );
    assert!(matches!(
        select(&tree, "", &["docs"]),
        Err(WorkspaceError::MissingFile { .. })
    ));
    for escaping in ["../outside.md", "/etc/passwd", ""] {
        let err = select(&tree, "", &[escaping]).expect_err("outside the lint root");
        assert!(
            matches!(&err, WorkspaceError::InvalidFile { input, .. } if input == escaping),
            "{err}"
        );
    }
}

const FROZEN_KINDS: &str = "\
[settings]
ignore_rules = ['FRZ001']
extend_ignore = ['legal/drafts/**']

[[kinds]]
name = 'legal'
files = ['legal/**']
scope = 'frozen'
";

#[test]
fn diff_scope_intersects_targets_and_keeps_frozen_deletions() {
    let tree = TempTree::repo("ws-diff");
    for file in [
        "docs/a.md",
        "docs/b.md",
        "legal/terms.md",
        "legal/old.md",
        "legal/kept.md",
    ] {
        tree.write(file, "original\n");
    }
    tree.write("legal/drafts/wip.md", "original\n");
    tree.commit_all("base");
    tree.write("docs/a.md", "changed\n");
    tree.write("legal/drafts/wip.md", "changed\n");
    tree.write("legal/notes.txt", "new\n");
    tree.git(&["rm", "--quiet", "legal/terms.md"]);
    tree.git(&["mv", "legal/old.md", "legal/new.md"]);

    let policy = policy(&tree, FROZEN_KINDS);
    let diff = |files: &[&str]| {
        let files: Vec<String> = files.iter().map(|&file| file.to_owned()).collect();
        let request = SelectionRequest {
            files: &files,
            diff_base: Some("HEAD"),
        };
        Selection::select(tree.path(), &policy, request)
    };

    // Frozen paths ignore rule enablement, and include deletions and both rename ends,
    // but not ignored or non-included paths.
    let all = diff(&[]).expect("diff selection");
    assert_eq!(names(&all.targets), ["docs/a.md", "legal/new.md"]);
    assert_eq!(
        names(&all.frozen_changed),
        ["legal/new.md", "legal/old.md", "legal/terms.md"]
    );
    let DiffScope::Changed(changed) = &all.diff else {
        panic!("diff was requested");
    };
    assert!(changed.paths.contains(&path("legal/notes.txt")));
    assert_eq!(
        names(files(&all.inventory)),
        [
            "docs/a.md",
            "docs/b.md",
            "legal/kept.md",
            "legal/new.md",
            "legal/notes.txt"
        ]
    );

    // `--file` narrows both lists; a deleted file is nameable only because it changed.
    let scoped = diff(&["legal/terms.md", "docs/b.md", "docs/a.md"]).expect("scoped diff");
    assert_eq!(names(&scoped.targets), ["docs/a.md"]);
    assert_eq!(names(&scoped.frozen_changed), ["legal/terms.md"]);
    assert!(matches!(
        diff(&["legal/absent.md"]),
        Err(WorkspaceError::MissingFile { .. })
    ));
    let request = SelectionRequest {
        files: &["legal/terms.md".to_owned()],
        diff_base: None,
    };
    let undiffed = Selection::select(tree.path(), &policy, request);
    assert!(matches!(undiffed, Err(WorkspaceError::MissingFile { .. })));

    // An empty diff selects nothing; no diff request selects everything.
    let unchanged = DiffScope::Changed(ChangedPaths::default());
    let empty = Selection::with_diff(tree.path(), &policy, &[], unchanged).expect("empty diff");
    assert_eq!((empty.targets.len(), empty.frozen_changed.len()), (0, 0));
    let full = Selection::with_diff(tree.path(), &policy, &[], DiffScope::NotRequested);
    assert_eq!(full.expect("no diff").targets.len(), 4);

    let bad_base = SelectionRequest {
        files: &[],
        diff_base: Some("no-such-ref"),
    };
    let err = Selection::select(tree.path(), &policy, bad_base).expect_err("bad base");
    assert!(
        matches!(err, WorkspaceError::Git(GitError::InvalidBase { .. })),
        "{err}"
    );
    let plain = TempTree::new("ws-diff-plain");
    let request = SelectionRequest {
        files: &[],
        diff_base: Some("HEAD"),
    };
    let err = Selection::select(plain.path(), &policy, request).expect_err("diff outside Git");
    assert!(
        matches!(err, WorkspaceError::Git(GitError::NotARepository { .. })),
        "{err}"
    );
}

const REGISTRIES: &str = "\
[settings]
extend_ignore = ['adr/drafts/**']

[[kinds]]
name = 'old'
files = ['old/**']
scope = 'archive'

[[rules.registry]]
id = 'adrs'
index = 'adr/README.md'
source_glob = 'adr/**'
exclude = ['adr/template.md']

[[rules.registry]]
id = 'assets'
index = 'adr/README.md'
source_glob = 'assets/*.png'

[[rules.registry]]
id = 'archived'
index = 'old/README.md'
source_glob = 'old/*.md'

[[rules.registry]]
id = 'unindexed'
index = 'adr/drafts/README.md'
source_glob = 'notes/*.md'
";

#[test]
fn registry_rules_are_selected_by_their_index_or_by_a_changed_source() {
    let tree = TempTree::new("ws-registries");
    for file in [
        "adr/README.md",
        "adr/0001.md",
        "adr/template.md",
        "adr/drafts/README.md",
        "assets/a.png",
        "old/README.md",
        "old/x.md",
        "notes/n.md",
    ] {
        tree.write(file, "");
    }
    let selected = |config: &str, files: &[&str], changed: Option<&[&str]>| {
        let files: Vec<String> = files.iter().map(|&file| file.to_owned()).collect();
        let diff = changed.map_or(DiffScope::NotRequested, changed_scope);
        let selection = Selection::with_diff(tree.path(), &policy(&tree, config), &files, diff)
            .expect("selection");
        let registries = selection.registries.keys().map(ToString::to_string);
        (registries.collect::<Vec<String>>(), selection.targets)
    };
    let both = ["adrs", "assets"];
    let none = [""; 0];

    // Without a diff base a rule runs exactly when its index is a target. An archived
    // index and an index the settings ignore never run their rules.
    assert_eq!(selected(REGISTRIES, &[], None).0, both);
    assert_eq!(selected(REGISTRIES, &["adr/0001.md"], None).0, none);

    // Under a diff base a changed source selects the rule of an unchanged index: an
    // added or edited file, a deleted one, and one that is no document. Excluded
    // sources, files the settings ignore, and unrelated files select nothing.
    for (changed, expected) in [
        (&[][..], &none[..]),
        (&["notes/n.md", "old/x.md", "old/README.md"], &none),
        (&["adr/template.md", "adr/drafts/wip.md"], &none),
        (&["adr/0001.md"], &both[..1]),
        (&["adr/deleted.md"], &both[..1]),
        (&["assets/new.png"], &both[1..]),
        (&["assets/new.png", "adr/0002.md"], &both),
        (&["adr/README.md"], &both),
    ] {
        let (registries, _) = selected(REGISTRIES, &[], Some(changed));
        assert_eq!(registries, expected, "{changed:?}");
    }

    // The index is evaluated without becoming a lint target.
    let (registries, targets) = selected(REGISTRIES, &[], Some(&["assets/new.png"]));
    assert_eq!((registries.len(), targets.len()), (1, 0));

    // `--file` bounds where findings land: a changed source cannot reach an index
    // outside the scope, while a scoped index still sees a change outside it.
    let changed = Some(&["adr/0001.md"][..]);
    let (registries, targets) = selected(REGISTRIES, &["adr/0001.md"], changed);
    assert_eq!((registries, names(&targets)), (vec![], vec!["adr/0001.md"]));
    let (registries, targets) = selected(REGISTRIES, &["adr/README.md"], changed);
    assert_eq!((registries, targets.len()), (vec!["adrs".to_owned()], 0));

    // A deselected rule stays off whatever changed.
    let off = REGISTRIES.replace("extend_ignore", "ignore_rules = ['adrs']\nextend_ignore");
    assert_eq!(selected(&off, &[], changed).0, none);
    assert_eq!(selected(&off, &[], None).0, both[1..]);
}

#[test]
fn listing_never_reads_documents_but_loading_fails_closed() {
    let tree = TempTree::new("ws-bytes");
    tree.write("docs/a.md", "# Fine\n");
    tree.write("docs/b.md", [0xff, 0xfe, b'\n']);
    tree.write("docs/c.md", [0xc3, 0x28]);

    let policy = policy(&tree, "");
    let selection = select(&tree, "", &[]).expect("list-only path");
    assert_eq!(
        names(&selection.targets),
        ["docs/a.md", "docs/b.md", "docs/c.md"]
    );

    let index = PathIndex::new(tree.path(), selection.inventory.clone());
    let err = LoadedDocs::load(&selection, &index, &policy).expect_err("undecodable target");
    // The first failure in path order is reported, whichever thread hit one first.
    assert!(
        matches!(&err, WorkspaceError::Io { path, .. } if path.ends_with("docs/b.md")),
        "{err}"
    );
    let clean = select(&tree, "", &["docs/a.md"]).expect("clean scope");
    let docs = LoadedDocs::load(&clean, &index, &policy).expect("clean load");
    assert_eq!(names(docs.targets().map(|(path, _)| path)), ["docs/a.md"]);
}

#[test]
fn path_index_reports_disk_state_beyond_the_inventory() {
    let tree = TempTree::new("ws-kinds");
    tree.write("docs/guide.md", "");
    tree.write("node_modules/pkg/README.md", "");
    tree.write("packages/a/node_modules/pkg/README.md", "");
    let selection = select(&tree, "", &[]).expect("selection");
    let index = PathIndex::new(tree.path(), selection.inventory);
    assert_eq!(
        names(&index.full().expect("readable tree").files),
        ["docs/guide.md"]
    );

    for (raw, kind) in [
        ("docs/guide.md", PathKind::File),
        ("node_modules/pkg/README.md", PathKind::File),
        ("packages/a/node_modules/pkg/README.md", PathKind::File),
        ("docs", PathKind::Directory),
        ("node_modules/pkg", PathKind::Directory),
        ("docs/absent.md", PathKind::Missing),
        ("docs/guide.md/below-a-file", PathKind::Missing),
    ] {
        assert_eq!(index.kind(&path(raw)).expect("lookup"), kind, "{raw}");
    }
    // Only true absence is `Missing`; a name the filesystem rejects is an error.
    let too_long = path(&"x".repeat(5000));
    assert!(matches!(
        index.kind(&too_long),
        Err(WorkspaceError::Io { .. })
    ));
}

#[test]
fn remedy_files_leave_out_git_and_dependency_directories_at_any_depth() {
    // An explicit `ignore` can put these directories back into the inventory.
    let inventory = [
        ".git/config.json",
        "config.json",
        "docs/node_modules",
        "node_modules/pkg/config.json",
        "packages/x/config.json",
        "packages/x/node_modules/dep/config.json",
        "packages/x/sub/.git/config.json",
    ];
    let listing = Listing::new(
        inventory.iter().map(|raw| path(raw)).collect(),
        BTreeSet::new(),
    );
    assert_eq!(
        names(listing.remedy_files()),
        ["config.json", "docs/node_modules", "packages/x/config.json"]
    );
    assert_eq!(
        names(listing.remedy_files_named("config.json")),
        ["config.json", "packages/x/config.json"]
    );
    // A file that merely has such a name is an ordinary file.
    assert_eq!(
        names(listing.remedy_files_named("node_modules")),
        ["docs/node_modules"]
    );
    assert_eq!(names(listing.remedy_files_named("absent.json")), [""; 0]);
    // The view narrows suggestions only: every file is still indexed.
    assert_eq!(names(&listing.files), inventory);
}

#[test]
fn wikilinks_resolve_deterministically_to_markdown_first() {
    let tree = TempTree::new("ws-wiki-index");
    for file in [
        "notes/guide.md",
        "notes/index.md",
        "archive/2024/guide.md",
        "archive/guide.md",
        "assets/guide.png",
        "assets/arch.png",
        "src/guide.rs",
        "LICENSE",
        "v1.2 notes.md",
    ] {
        tree.write(file, "");
    }
    let selection = select(&tree, "", &[]).expect("selection");
    let index = PathIndex::new(tree.path(), selection.inventory);
    let resolve = |source: &str, target: &str| match index
        .resolve_wikilink(&path(source), target)
        .expect("readable tree")
    {
        WikiMatch::Candidates(candidates) => candidates
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" "),
        WikiMatch::Unresolved(Some(target)) => format!("unresolved:{target}"),
        WikiMatch::Unresolved(None) => "unresolved".to_owned(),
        WikiMatch::EscapesRoot => "escapes".to_owned(),
    };

    // Duplicate stems: nearest first, then path order; assets and code never compete.
    let all = "notes/guide.md archive/guide.md archive/2024/guide.md";
    assert_eq!(resolve("notes/index.md", "guide"), all);
    assert_eq!(
        resolve("archive/2024/x.md", "guide"),
        "archive/2024/guide.md archive/guide.md notes/guide.md"
    );
    assert_eq!(
        resolve("top.md", "guide"),
        "archive/guide.md notes/guide.md archive/2024/guide.md"
    );
    // A path from the lint root outranks nearer suffix matches.
    assert_eq!(
        resolve("archive/2024/x.md", "notes/guide"),
        "notes/guide.md"
    );
    assert_eq!(
        resolve("notes/index.md", "2024/guide"),
        "archive/2024/guide.md"
    );
    assert_eq!(
        resolve("notes/index.md", "archive/guide"),
        "archive/guide.md"
    );
    assert_eq!(resolve("notes/index.md", "/guide"), "unresolved:guide");
    assert_eq!(
        resolve("notes/index.md", "/archive/guide.md"),
        "archive/guide.md"
    );

    // Explicit extensions, extensionless files, and dotted stems.
    assert_eq!(resolve("notes/index.md", "guide.png"), "assets/guide.png");
    assert_eq!(resolve("notes/index.md", "arch.png"), "assets/arch.png");
    assert_eq!(resolve("notes/index.md", "guide.rs"), "src/guide.rs");
    assert_eq!(resolve("notes/index.md", "guide.md"), all);
    assert_eq!(resolve("notes/index.md", "LICENSE"), "LICENSE");
    assert_eq!(resolve("notes/index.md", "v1.2 notes"), "v1.2 notes.md");
    assert_eq!(resolve("notes/index.md", "arch"), "unresolved:arch");

    // Relative targets stay relative, and climbing out never falls back to a file name.
    assert_eq!(resolve("notes/index.md", "./guide"), "notes/guide.md");
    assert_eq!(
        resolve("notes/index.md", "../archive/guide"),
        "archive/guide.md"
    );
    assert_eq!(
        resolve("archive/2024/x.md", "./index"),
        "unresolved:archive/2024/index"
    );
    assert_eq!(resolve("notes/index.md", "../../guide"), "escapes");
    assert_eq!(resolve("notes/index.md", "x/../../../guide"), "escapes");
    assert_eq!(resolve("notes/index.md", r"C:\vault\guide"), "unresolved");
}

const LINK_SOURCE: &str = "\
# Top

[rel](other.md) and again [rel](other.md)
[up](../README.md#install)
[self](#top) [empty]()
[root](/README.md) [dir](sub/) [lint-root](..)
[missing](nope.md?v=1#x)
![img](../assets/logo.png)
[space](a%20b.md) [double](file%2520name.md) [frag](other.md#caf%C3%A9)
[sep](..%2F..%2Foutside.md) [nul](bad%00.md) [bytes](bad%FF.md)
[win](C:\\notes\\a.md) [unc](\\\\server\\share\\a.md)
[ext](https://example.com/a.md#x) <https://example.com> <user@example.com>
[custom](obsidian://open?vault=x) [proto](//cdn.example.com/x.js)
`[code](in-code.md)`

```
[fenced](in-fence.md)
```
";

fn link_tree(name: &str) -> TempTree {
    let tree = TempTree::new(name);
    tree.write("docs/guide.md", LINK_SOURCE);
    for file in [
        "README.md",
        "docs/other.md",
        "docs/a b.md",
        "docs/file%20name.md",
        "docs/sub/deep.md",
        "assets/logo.png",
        "site/page.md",
    ] {
        tree.write(file, "");
    }
    tree
}

#[test]
fn standard_links_resolve_once_into_typed_outcomes() {
    let tree = link_tree("ws-links");
    assert_eq!(
        outcomes(&tree, "", "docs/guide.md"),
        [
            "other.md => file docs/other.md",
            "other.md => file docs/other.md",
            "../README.md#install => file README.md #install",
            "#top => file docs/guide.md #top",
            " => file docs/guide.md",
            "/README.md => file README.md",
            "sub/ => dir docs/sub",
            ".. => root",
            "nope.md?v=1#x => missing docs/nope.md #x",
            "../assets/logo.png => file assets/logo.png",
            "a%20b.md => file docs/a b.md",
            // Decoded once: `%2520` is a literal `%20` in the file name.
            "file%2520name.md => file docs/file%20name.md",
            "other.md#caf%C3%A9 => file docs/other.md #café",
            // Encoded separators cannot smuggle a climb past the root check.
            "..%2F..%2Foutside.md => escapes ../../outside.md",
            "bad%00.md => invalid NullByte",
            "bad%FF.md => invalid InvalidUtf8",
            r"C:\notes\a.md => absolute C:\notes\a.md",
            r"\server\share\a.md => absolute \server\share\a.md",
            "https://example.com/a.md#x => external https",
            "https://example.com => external https",
            "user@example.com => external mailto",
            // A URL of an undeclared scheme is never read as the path `docs/obsidian:/open`.
            "obsidian://open?vault=x => unknown scheme obsidian",
            "//cdn.example.com/x.js => scheme-relative",
        ]
    );

    let (_, _, docs) = load(&tree, "");
    let links = &docs.get(&path("docs/guide.md")).expect("guide").links;
    let located = |link: &LinkOccurrence| {
        let span = &link.span;
        format!("{}:{} {}", span.line, span.col, span.slice(LINK_SOURCE))
    };
    assert_eq!(located(&links[0]), "3:1 [rel](other.md)");
    assert_eq!(located(&links[1]), "3:27 [rel](other.md)");
    assert_eq!(located(&links[9]), "8:1 ![img](../assets/logo.png)");
    assert_eq!(links[9].position(), links[9].span.position());
    assert_eq!(links[9].bytes(), &links[9].span.bytes);
    let kinds: BTreeSet<_> = links
        .iter()
        .map(|link| format!("{:?}", link.kind))
        .collect();
    assert_eq!(kinds.len(), 2);
    assert_eq!(links[9].kind, OccurrenceKind::Image);
    assert!(links.iter().all(|link| link.origin == LinkOrigin::BodyLink));

    assert_eq!(links[2].outcome.target_file(), Some(&path("README.md")));
    assert!(links[2].outcome.has_fragment() && !links[0].outcome.has_fragment());
    assert_eq!(links[6].outcome.target_file(), None);
}

#[test]
fn a_leading_slash_is_classified_after_decoding_and_two_before() {
    let tree = link_tree("ws-link-base");
    tree.write(
        "docs/guide.md",
        "[a](/README.md) [b](%2FREADME.md) [c](/) [d](/nope.md) [e](//host/x) ![f](///x.png)\n\
         [g](../README.md) [h](#top) [i](/C:/x.md) [j](</\\server/x>) [k](/../x.md)\n",
    );
    let (_, _, docs) = load(&tree, "");
    let links = &docs.get(&path("docs/guide.md")).expect("guide").links;
    let shown: Vec<String> = links
        .iter()
        .map(|link| match &link.outcome {
            LinkOutcome::Repo { base, .. } => format!("{base:?} {}", show(&link.outcome)),
            other => show(other),
        })
        .collect();
    assert_eq!(
        shown,
        [
            "Root file README.md",
            "Root file README.md",
            "Root root",
            "Root missing nope.md",
            "scheme-relative",
            "scheme-relative",
            "Document file README.md",
            "Document file docs/guide.md #top",
            "absolute /C:/x.md",
            r"absolute /\server/x",
            "escapes /../x.md",
        ]
    );
}

#[test]
fn root_link_base_and_external_schemes_are_honored() {
    let tree = link_tree("ws-link-settings");
    tree.write(
        "docs/guide.md",
        "[a](/page.md#intro) [b](/) [c](/../README.md) [d](/missing.md)\n\
         [e](OBSIDIAN://open) [f](mailto:team@example.com) [g](/%2E%2E/README.md)\n\
         [h](https://example.com/a.md?b#c) ![i](App://Panel/Logo.png) <app://autolink>\n",
    );
    let config = "[settings]\nroot_link_base = 'site'\nexternal_schemes = ['obsidian']";
    assert_eq!(
        outcomes(&tree, config, "docs/guide.md"),
        [
            "/page.md#intro => file site/page.md #intro",
            "/ => dir site",
            // Climbing out of the base is an escape even though the lint root has the file.
            "/../README.md => escapes /../README.md",
            "/missing.md => missing site/missing.md",
            "OBSIDIAN://open => external obsidian",
            // An opaque `scheme:value` outside the list stays a relative path.
            "mailto:team@example.com => missing docs/mailto:team@example.com",
            "/%2E%2E/README.md => escapes /../README.md",
            // Replacing the list drops the defaults, and an image is held to it too.
            "https://example.com/a.md?b#c => unknown scheme https",
            "App://Panel/Logo.png => unknown scheme app",
            "app://autolink => external app",
        ]
    );

    // Extending keeps the defaults and adds to them.
    let extended = "[settings]\nextend_external_schemes = ['app', 'obsidian']";
    let actual = outcomes(&tree, extended, "docs/guide.md");
    assert_eq!(
        actual[4..],
        [
            "OBSIDIAN://open => external obsidian",
            "mailto:team@example.com => external mailto",
            "/%2E%2E/README.md => escapes /../README.md",
            "https://example.com/a.md?b#c => external https",
            "App://Panel/Logo.png => external app",
            "app://autolink => external app",
        ]
    );
}

#[test]
fn obsidian_folders_are_ignored_by_default_for_targets_inventory_and_wikilinks() {
    let tree = TempTree::new("ws-obsidian");
    tree.write(
        "notes/index.md",
        "[[plan]] [[old]] [[workspace]] ![[pasted.png]] [direct](../.trash/old.md)\n",
    );
    for file in [
        "notes/plan.md",
        ".trash/plan.md",
        ".trash/old.md",
        ".trash/pasted.png",
        ".obsidian/workspace.md",
        ".obsidian/plugins/sync/data.json",
        ".github/notes.md",
    ] {
        tree.write(file, "");
    }
    let hidden = |selection: &Selection| {
        let inventory = files(&selection.inventory).iter().map(RepoPath::as_str);
        inventory
            .filter(|file| file.starts_with(".trash/") || file.starts_with(".obsidian/"))
            .count()
    };

    // Deleted notes and plugin data are neither linted nor wikilink candidates, so a live
    // note is the only match for its name. Other dot directories are untouched.
    let default = select(&tree, "", &[]).expect("default selection");
    assert_eq!(
        names(&default.targets),
        [".github/notes.md", "notes/index.md", "notes/plan.md"]
    );
    assert_eq!(hidden(&default), 0);
    assert_eq!(
        outcomes(&tree, "", "notes/index.md"),
        [
            "plan => wiki notes/plan.md",
            "old => unresolved",
            "workspace => unresolved",
            "pasted.png => unresolved",
            // A direct Markdown link still finds the file on disk.
            "../.trash/old.md => file .trash/old.md",
        ]
    );

    // `extend_ignore` adds to the defaults instead of replacing them.
    let extended = "[settings]\nextend_ignore = ['notes/plan.md']";
    let narrowed = select(&tree, extended, &[]).expect("extended ignores");
    assert_eq!(
        names(&narrowed.targets),
        [".github/notes.md", "notes/index.md"]
    );
    assert_eq!(hidden(&narrowed), 0);
    assert_eq!(
        outcomes(&tree, extended, "notes/index.md")[0],
        "plan => unresolved"
    );

    // An explicit `ignore` replaces the defaults and brings both folders back.
    let everything = "[settings]\nignore = []";
    let all = select(&tree, everything, &[]).expect("no ignores");
    for kept in [".trash/plan.md", ".trash/old.md", ".obsidian/workspace.md"] {
        assert!(all.targets.contains(&path(kept)), "{kept}");
    }
    assert_eq!(hidden(&all), 5);
    assert_eq!(
        outcomes(&tree, everything, "notes/index.md")[..4],
        [
            "plan => wiki notes/plan.md | .trash/plan.md",
            "old => wiki .trash/old.md",
            "workspace => wiki .obsidian/workspace.md",
            "pasted.png => wiki .trash/pasted.png",
        ]
    );
}

const MOUNTS: &str = "\
[settings.file_url_roots]
'/mnt/vault' = '.'
'/mnt/vault/notes' = 'docs'
'/docs' = 'docs/sub'
'/srv/shared' = '/srv/data'
";

#[test]
fn file_urls_resolve_through_mounts_at_path_boundaries() {
    let tree = link_tree("ws-file-urls");
    tree.write(
        "README.md",
        "<file:///mnt/vault/README.md>\n\
         [a](FILE://localhost/mnt/vault/notes/other.md#top)\n\
         [b](file:/mnt/vault/notes) [c](file:///mnt/vault) [d](file:///mnt/vault/notes/gone.md)\n\
         [e](file:///docs2/deep.md) [f](file:///docs/deep.md)\n\
         [g](file://fileserver/mnt/vault/README.md)\n\
         [h](<file:///mnt/vault/notes/a b.md>) [i](file:///mnt/vault/notes/a%20b.md)\n\
         [j](file:///srv/shared/team/plan.md) [k](file:///srv/shared)\n\
         [l](file:///mnt/vault/notes/../../etc/passwd)\n\
         [m](file:///mnt/vault/notes/%2E%2E/%2E%2E/README.md)\n\
         [n](file:///mnt/vault/bad%00.md) [o](file://C:/mnt/x.md)\n",
    );
    let actual = outcomes(&tree, MOUNTS, "README.md");
    let shown: Vec<_> = actual
        .iter()
        .filter_map(|line| line.split_once(" => "))
        .map(|(_, outcome)| outcome)
        .collect();
    assert_eq!(
        shown,
        [
            // The autolink is classified, not skipped.
            "url /mnt/vault/README.md: /mnt/vault -> file README.md",
            // Scheme and host are case-insensitive, and the longest mount wins.
            "url /mnt/vault/notes/other.md: /mnt/vault/notes -> file docs/other.md #top",
            "url /mnt/vault/notes: /mnt/vault/notes -> dir docs",
            "url /mnt/vault: /mnt/vault -> root",
            "url /mnt/vault/notes/gone.md: /mnt/vault/notes -> missing docs/gone.md",
            // `/docs` does not cover `/docs2`.
            "url /docs2/deep.md: unmounted",
            "url /docs/deep.md: /docs -> file docs/sub/deep.md",
            "url /mnt/vault/README.md: host fileserver",
            // The spelling flag is independent of whether the target resolves.
            "url /mnt/vault/notes/a b.md (literal space): /mnt/vault/notes -> file docs/a b.md",
            "url /mnt/vault/notes/a b.md: /mnt/vault/notes -> file docs/a b.md",
            // Whether an external target exists is not probed here.
            "url /srv/shared/team/plan.md: /srv/shared -> outside /srv/data/team/plan.md",
            "url /srv/shared: /srv/shared -> outside /srv/data",
            // Plain and encoded `..` are resolved before mounts are matched.
            "url /mnt/etc/passwd: unmounted",
            "url /mnt/README.md: unmounted",
            "invalid NullByte",
            "url /C:/mnt/x.md: unmounted",
        ]
    );
}

const HOST_MOUNTS: &str = "\
[settings]
ignore_unmounted_file_urls = ['file://wsl.localhost', 'file://offline/share', '/mnt/elsewhere']

[settings.file_url_roots]
'file://wsl.localhost/Ubuntu/home/me' = '.'
'file://wsl.localhost/Ubuntu/home/me/notes' = 'docs'
'file://wsl$/Ubuntu/home/me' = '.'
'/Z:/vault' = 'docs'
'file://nas/team' = '/srv/team/'
";

#[test]
fn host_and_drive_file_urls_are_mapped_first_and_exempt_only_when_unmounted() {
    let tree = link_tree("ws-file-url-hosts");
    tree.write(
        "README.md",
        "<file://wsl.localhost/Ubuntu/home/me/README.md>\n\
         [a](file://WSL.LOCALHOST/Ubuntu/home/me/notes/other.md#top)\n\
         [b](file://wsl$/Ubuntu/home/me/docs/a%20b.md) [c](file://wsl.localhost/Ubuntu/home/me)\n\
         [d](file://wsl.localhost/Ubuntu/home/me/gone.md)\n\
         [e](<file://wsl.localhost/Other/home/my notes.md#x>)\n\
         [f](file://wsl.localhost/Ubuntu/home/me/notes/../../../Other/x.md)\n\
         [g](file://wsl$/Ubuntu/home/me2/x.md) [h](file://wsl$/Ubuntu/home/me/%2E%2E/x.md)\n\
         [i](file://wsl.localhost.example/Ubuntu/home/me/README.md)\n\
         [j](file:///Ubuntu/home/me/README.md) [k](file:///wsl$/Ubuntu/home/me/README.md)\n\
         [l](file:///z:/vault/other.md) [m](file://Z:/vault/sub/deep.md)\n\
         [n](file:///Z:/Vault/other.md) [o](file://server/Z:/vault/other.md)\n\
         [p](file://offline/share/x.md) [q](file://offline/share2/x.md) [r](file://OFFLINE)\n\
         [s](file:///mnt/elsewhere/x.md) [t](file:///mnt/elsewhere2/x.md)\n\
         [u](file://nas/team/plans/q3.md) [v](file://nas/team) [w](file://nas/team/C:/x.md)\n\
         [x](file://wsl.localhost/Other/bad%00.md)\n",
    );
    let (_, _, docs) = load(&tree, HOST_MOUNTS);
    let links = &docs.get(&path("README.md")).expect("readme").links;
    let shown: Vec<_> = links.iter().map(|link| show(&link.outcome)).collect();
    let me = "file://wsl.localhost/Ubuntu/home/me";
    assert_eq!(
        shown,
        [
            // Both WSL spellings map; the host matches in any case and the longest mount wins.
            format!("url /Ubuntu/home/me/README.md: {me} -> file README.md"),
            format!("url /Ubuntu/home/me/notes/other.md: {me}/notes -> file docs/other.md #top"),
            "url /Ubuntu/home/me/docs/a b.md: file://wsl$/Ubuntu/home/me -> file docs/a b.md"
                .to_owned(),
            format!("url /Ubuntu/home/me: {me} -> root"),
            // The exempt host never hides a broken link below its mount.
            format!("url /Ubuntu/home/me/gone.md: {me} -> missing gone.md"),
            // Off the mount, the rest of the exempt host is skipped as written.
            "url /Other/home/my notes.md (literal space): ignored by file://wsl.localhost #x"
                .to_owned(),
            // `..` is resolved before any prefix is matched.
            "url /Ubuntu/Other/x.md: ignored by file://wsl.localhost".to_owned(),
            // A sibling of a mount on a host that is not exempt stays unmounted.
            "url /Ubuntu/home/me2/x.md: host wsl$".to_owned(),
            "url /Ubuntu/home/x.md: host wsl$".to_owned(),
            // A lookalike host is another host.
            "url /Ubuntu/home/me/README.md: host wsl.localhost.example".to_owned(),
            // A local path never stands in for a host, however it is spelled.
            "url /Ubuntu/home/me/README.md: unmounted".to_owned(),
            "url /wsl$/Ubuntu/home/me/README.md: unmounted".to_owned(),
            // A drive letter matches in either case, in the path or the host position.
            "url /Z:/vault/other.md: /Z:/vault -> file docs/other.md".to_owned(),
            "url /Z:/vault/sub/deep.md: /Z:/vault -> file docs/sub/deep.md".to_owned(),
            // The rest of the path is case-sensitive, and a drive on a host is that host's.
            "url /Z:/Vault/other.md: unmounted".to_owned(),
            "url /Z:/vault/other.md: host server".to_owned(),
            // Exemptions match at the same `/` boundaries as mounts.
            "url /share/x.md: ignored by file://offline/share".to_owned(),
            "url /share2/x.md: host offline".to_owned(),
            "url /: host offline".to_owned(),
            "url /mnt/elsewhere/x.md: ignored by /mnt/elsewhere".to_owned(),
            "url /mnt/elsewhere2/x.md: unmounted".to_owned(),
            // A host maps outside the lint root as text below the target directory.
            "url /team/plans/q3.md: file://nas/team -> outside /srv/team/plans/q3.md".to_owned(),
            "url /team: file://nas/team -> outside /srv/team/".to_owned(),
            "url /team/C:/x.md: file://nas/team -> outside /srv/team/C:/x.md".to_owned(),
            // An undecodable URL is invalid even on an exempt host.
            "invalid NullByte".to_owned(),
        ]
    );
    // An exempt URL names no file: it adds no target, extra document, or fragment check.
    let ignored = &links[5].outcome;
    assert_eq!(ignored.target_file(), None);
    assert_eq!(links[0].outcome.target_file(), Some(&path("README.md")));
}

#[test]
fn wikilinks_embeds_and_frontmatter_links_share_one_occurrence_list() {
    let tree = TempTree::new("ws-wikilinks");
    let source = "---\nrelated: \"[[guide]]\"\nup: \"[[missing note|Alias]]\"\nencoded: \"[[My%20Note#A%20%26%20B]]\"\nraw_entity: \"[[My Note#A &amp; B]]\"\n---\n\
                  [[guide|The Guide]] ![[arch.png]] [[guide#Setup]] [[#Local]] [[guide#^blk]]\n\
                  [[A &amp; B]] [[My%20Note]] [[file%2520name]] [[My Note#A%20%26%20B]] [[My Note#A &amp; B]]\n\
                  `[[in code]]` [[../../escape]] [[..%2F..%2Fescape]] [[bad%00]] [md](guide.md)\n";
    tree.write("notes/index.md", source);
    for file in [
        "notes/guide.md",
        "archive/guide.md",
        "assets/arch.png",
        "notes/A & B.md",
        "notes/My Note.md",
        "notes/file%20name.md",
    ] {
        tree.write(file, "");
    }

    let (_, _, docs) = load(&tree, "");
    let doc = docs.get(&path("notes/index.md")).expect("index");
    let seen: Vec<_> = doc
        .links
        .iter()
        .map(|link| {
            format!(
                "{}: {:?} {}",
                link.span.line,
                link.kind,
                show(&link.outcome)
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            "2: Wikilink wiki notes/guide.md | archive/guide.md",
            "3: Wikilink unresolved",
            "4: Wikilink wiki notes/My Note.md #A & B",
            "5: Wikilink wiki notes/My Note.md #A &amp; B",
            "7: Wikilink wiki notes/guide.md | archive/guide.md",
            "7: Embed wiki assets/arch.png",
            "7: Wikilink wiki notes/guide.md | archive/guide.md #Setup",
            "7: Wikilink wiki notes/index.md #Local",
            "7: Wikilink wiki notes/guide.md | archive/guide.md ^blk",
            "8: Wikilink wiki notes/A & B.md",
            "8: Wikilink wiki notes/My Note.md",
            "8: Wikilink wiki notes/file%20name.md",
            "8: Wikilink wiki notes/My Note.md #A & B",
            "8: Wikilink wiki notes/My Note.md #A & B",
            "9: Wikilink escapes ../../escape",
            "9: Wikilink escapes ../../escape",
            "9: Wikilink invalid NullByte",
            "9: Link file notes/guide.md",
        ]
    );

    let frontmatter = |key: &str| LinkOrigin::FrontmatterWikilink {
        key: key.to_owned(),
        provenance: SpanProvenance::Exact,
    };
    assert_eq!(doc.links[0].origin, frontmatter("related"));
    assert_eq!(doc.links[1].origin, frontmatter("up"));
    assert_eq!(doc.links[2].origin, frontmatter("encoded"));
    assert_eq!(doc.links[2].raw, "My%20Note");
    assert_eq!(doc.links[4].origin, LinkOrigin::BodyWikilink);
    assert_eq!(doc.links[10].raw, "My%20Note");
    assert_eq!(doc.links[17].origin, LinkOrigin::BodyLink);
    assert_eq!(doc.links[0].span.slice(source), "[[guide]]");
    assert_eq!(doc.links[1].raw, "missing note");
    assert_eq!(doc.links[5].span.slice(source), "![[arch.png]]");
    assert_eq!(
        doc.links[6].outcome.target_file(),
        Some(&path("notes/guide.md"))
    );
    assert!(doc.links[7].outcome.has_fragment() && !doc.links[1].outcome.has_fragment());

    // Broken frontmatter loses its own links only; the body still resolves.
    tree.write(
        "notes/index.md",
        "---\nrelated: [unclosed\n---\n[md](guide.md) [[guide]]\n",
    );
    assert_eq!(
        outcomes(&tree, "", "notes/index.md"),
        [
            "guide.md => file notes/guide.md",
            "guide => wiki notes/guide.md | archive/guide.md",
        ]
    );
    let (_, _, docs) = load(&tree, "");
    let doc = docs.get(&path("notes/index.md")).expect("index");
    assert!(matches!(
        doc.parsed.frontmatter,
        FrontmatterState::Invalid { .. }
    ));
}

#[test]
fn registry_rules_select_only_the_indexes_a_change_concerns() {
    let config = "\
[settings]
extend_ignore = ['docs/a/wip/**']

[[kinds]]
name = 'old'
files = ['docs/old/**']
scope = 'archive'

[[rules.registry]]
id = 'sections'
index_glob = 'docs/**/index.md'
source_glob = '{*.md,*/index.md}'
exclude = ['docs/a/draft.md']

[[rules.registry]]
id = 'packages'
index_glob = '**/PACKAGES.md'
source_dir_glob = '*'
";
    let tree = TempTree::new("ws-registry-indexes");
    for file in [
        "docs/a/index.md",
        "docs/a/one.md",
        "docs/a/deep/index.md",
        "docs/b/index.md",
        "docs/old/index.md",
        "pkg/PACKAGES.md",
        "pkg/many/a.rs",
        "pkg/many/b.rs",
        "pkg/single/src/a.rs",
        "pkg/new/a.rs",
        "pkg/new/b.rs",
    ] {
        tree.write(file, "");
    }
    let selected = |files: &[&str], changed: Option<&[&str]>| {
        let files: Vec<String> = files.iter().map(|&file| file.to_owned()).collect();
        let diff = changed.map_or(DiffScope::NotRequested, changed_scope);
        let selection = Selection::with_diff(tree.path(), &policy(&tree, config), &files, diff)
            .expect("selection");
        let indexes = selection.registries.values().flatten();
        indexes.map(ToString::to_string).collect::<Vec<String>>()
    };
    let packages = "pkg/PACKAGES.md";
    let sections = ["docs/a/deep/index.md", "docs/a/index.md", "docs/b/index.md"];
    assert_eq!(
        selected(&[], None),
        [&[packages][..], &sections].concat(),
        "an archived index is never selected"
    );
    assert_eq!(selected(&["docs/a/index.md"], None), ["docs/a/index.md"]);

    for (changed, expected) in [
        (&["docs/a/one.md"][..], &["docs/a/index.md"][..]),
        // Moved between sections.
        (&["docs/a/gone.md", "docs/b/gone.md"], &sections[1..]),
        // A nested index is also a source of the index above it, a nested page is not.
        (&["docs/a/deep/index.md"], &sections[..2]),
        (&["docs/a/deep/page.md"], &sections[..1]),
        (&["docs/a/draft.md", "docs/a/wip/x.md", "docs/top.md"], &[]),
        // An edit beside unchanged files is no evidence, an edit to the only file is.
        (&["pkg/many/a.rs", "pkg/file.rs"], &[]),
        (&["pkg/single/src/a.rs"], &[packages]),
        // Every file added, removed, or renamed away.
        (&["pkg/new/a.rs", "pkg/new/b.rs"], &[packages]),
        (&["pkg/gone/src/a.rs"], &[packages]),
        // Files left the directory, but it is still there.
        (&["pkg/many/gone.rs"], &[]),
        (&["pkg/PACKAGES.md"], &[packages]),
    ] {
        assert_eq!(selected(&[], Some(changed)), expected, "{changed:?}");
    }
    let moved = Some(&["docs/a/gone.md", "docs/b/gone.md"][..]);
    assert_eq!(selected(&["docs/b/index.md"], moved), ["docs/b/index.md"]);
}

const EXTRAS_CONFIG: &str = "\
[settings]
extend_ignore = ['vendor/**']
link_fallback_extensions = ['.md']
link_extension_aliases = { '.html' = ['.md'] }
generated_targets = ['specs/gone.md', 'vendor/lib.md']

[[kinds]]
name = 'loose'
files = ['loose/**']
ignore_rules = ['LNK002', 'LNK004']

[[rules.registry]]
id = 'adr-index'
index = 'adr/README.md'
source_glob = 'adr/0*.md'

[[rules.vocabulary]]
id = 'terms'
from_markdown = 'glossary.md'
files = ['docs/**']

[[rules.facts]]
id = 'owners'
files = ['teams/**']
forbid_target_frontmatter = { status = ['retired'] }
require_inbound_from = ['hubs/**']

[[rules.semantic]]
id = 'pair'
mode = 'linked_pair'
files = ['docs/**']
targets = ['specs/**']
criteria = { true = 'The pair disagrees.', false = 'The pair agrees.' }

[[rules.semantic]]
id = 'entity'
mode = 'shared_entity_pair'
files = ['teams/**']
entity_field = 'team'
criteria = { true = 'The pair disagrees.', false = 'The pair agrees.' }

[[rules.semantic]]
id = 'cited'
mode = 'claim_citation'
files = ['docs/**']
criteria = { true = 'The claim is unsupported.', false = 'The claim is supported.' }
";

fn extras_tree(name: &str) -> TempTree {
    let tree = TempTree::new(name);
    tree.write(
        "docs/guide.md",
        "[a](../specs/api.html#auth) [again](../specs/api#auth) [[spec notes#Scope]]\n\
         [plain](../specs/plain) [img](../assets/chart.png#frag) [dir](../specs/#frag)\n\
         [ignored](../vendor/lib.md#frag) [gone](../specs/gone.md#frag) [self](#here)\n\n\
         # Heading [uncited](../people/ada.md)\n",
    );
    tree.write("loose/notes.md", "[a](../specs/loose-only.md#frag)\n");
    tree.write(
        "teams/core.md",
        "[owner](../people/ada.md) [pdf](../assets/roster.pdf)\n",
    );
    for file in [
        "specs/api.md",
        "specs/spec notes.md",
        "specs/plain.md",
        "specs/loose-only.md",
        "assets/chart.png",
        "assets/roster.pdf",
        "vendor/lib.md",
        "people/ada.md",
        "teams/web.md",
        "hubs/all.md",
        "hubs/logo.png",
        "adr/README.md",
        "adr/0001-first.md",
        "glossary.md",
    ] {
        tree.write(file, "");
    }
    tree
}

#[test]
fn extras_are_requested_lazily_deduplicated_and_kept_out_of_targets() {
    let tree = extras_tree("ws-extras");
    let policy = policy(&tree, EXTRAS_CONFIG);
    let files = ["docs/guide.md", "loose/notes.md", "teams/core.md"].map(str::to_owned);
    let request = SelectionRequest {
        files: &files,
        diff_base: None,
    };
    let selection = Selection::select(tree.path(), &policy, request).expect("selection");
    let index = PathIndex::new(tree.path(), selection.inventory.clone());
    let mut docs = LoadedDocs::load(&selection, &index, &policy).expect("load");
    assert_eq!(docs.iter().count(), 3);

    // Fragment targets that are documents, configured paths, and fact neighbors: never
    // assets, directories, missing files, fragment-less links, or rule-disabled kinds.
    let check = docs
        .check_extras(&selection.registries, &index, &policy)
        .expect("extras");
    assert_eq!(
        names(&check),
        [
            "adr/README.md",
            "glossary.md",
            "hubs/all.md",
            "people/ada.md",
            "specs/api.md",
            "specs/spec notes.md",
            "vendor/lib.md",
        ]
    );
    #[cfg(feature = "semantic")]
    let requested = {
        // Tier 3 reads exactly the peers its context builders send, per requested rule: the
        // `targets` of a pair rule, every document an entity rule matches, and for a claim
        // rule the documents cited inside a paragraph or list item. An ignored file and a
        // document linked from a heading only are never opened.
        let rule = |id: &str| {
            let mut rules = policy.custom_rules.iter();
            rules
                .find(|rule| rule.header().id.as_str() == id)
                .expect("rule")
        };
        let specs = ["specs/api.md", "specs/plain.md", "specs/spec notes.md"];
        let extras_of = |rules: &[&CustomRule]| {
            docs.rubric_extras(&selection, &index, &policy, rules)
                .expect("extras")
        };
        assert_eq!(names(&extras_of(&[rule("pair")])), specs);
        assert_eq!(names(&extras_of(&[rule("cited")])), specs);
        assert_eq!(names(&extras_of(&[rule("entity")])), ["teams/web.md"]);
        assert_eq!(names(&extras_of(&[rule("owners"), rule("terms")])), [""; 0]);
        let semantic: Vec<&CustomRule> = policy.custom_rules.iter().collect();
        let rubric = extras_of(&semantic);
        assert_eq!(
            names(&rubric),
            [
                "specs/api.md",
                "specs/plain.md",
                "specs/spec notes.md",
                "teams/web.md"
            ]
        );

        let requested: BTreeSet<RepoPath> = check.union(&rubric).cloned().collect();
        assert_eq!(requested.len(), 9);
        requested
    };
    #[cfg(not(feature = "semantic"))]
    let requested = check;
    let expected = 3 + requested.len();
    docs.load_extras(requested.clone(), &index, &policy)
        .expect("extras");
    let before = docs.clone();
    docs.load_extras(requested, &index, &policy)
        .expect("cached extras");
    assert_eq!(docs.iter().count(), before.iter().count());
    assert_eq!(docs.iter().count(), expected);
    assert_eq!(
        names(docs.targets().map(|(path, _)| path)),
        ["docs/guide.md", "loose/notes.md", "teams/core.md"]
    );
    assert!(docs.is_target(&path("teams/core.md")) && !docs.is_target(&path("specs/api.md")));
    // An ignored file is loadable as a link target, and extras are not followed further.
    assert!(docs.get(&path("vendor/lib.md")).is_some());
    assert!(docs.get(&path("specs/loose-only.md")).is_none());

    // A configured document that is missing fails the load instead of being skipped.
    fs::remove_file(tree.path().join("glossary.md")).expect("remove glossary");
    let mut fresh = LoadedDocs::load(&selection, &index, &policy).expect("load");
    let extras = fresh
        .check_extras(&selection.registries, &index, &policy)
        .expect("extras");
    let err = fresh
        .load_extras(extras, &index, &policy)
        .expect_err("missing glossary");
    assert!(
        matches!(&err, WorkspaceError::Io { path, .. } if path.ends_with("glossary.md")),
        "{err}"
    );
}

#[test]
fn fact_extras_follow_each_check_instead_of_every_link() {
    let tree = TempTree::new("ws-fact-extras");
    tree.write(
        "notes/a.md",
        "[self](#top) [s1](../sprints/s1.md) [doc](../other/doc.md) [blob](../other/blob.md)\n\
         [again](../sprints/s1.md) [logo](../hubs/logo.png)\n",
    );
    for file in [
        "sprints/s1.md",
        "sprints/s2.md",
        "other/doc.md",
        "hubs/h.md",
        "hubs/logo.png",
    ] {
        tree.write(file, "");
    }
    tree.write("other/blob.md", [0xff, 0xfe]);
    let loaded = |checks: &str| {
        let config = format!(
            "[settings]\ninclude = ['notes/**']\n\n[[rules.facts]]\nid = 'facts'\n{checks}"
        );
        let (index, policy, mut docs) = load(&tree, &config);
        let extras = docs
            .check_extras(&BTreeMap::new(), &index, &policy)
            .expect("extras");
        let requested: Vec<String> = extras.iter().map(ToString::to_string).collect();
        (requested, docs.load_extras(extras, &index, &policy))
    };

    // Checks over stored links or the document's own frontmatter read no other document.
    let own = "foreign_key = { field = 'owner', targets = ['other/**'] }\nrequire_links_to = ['other/**']\n\
               forbid_links_to = ['other/**']\nallow_links_to = ['sprints/**']\n\
               date_order = ['created', 'updated']\n";
    assert_eq!(loaded(own).0, [""; 0]);
    // A date range comes from the linked documents its `targets` match, so the unreadable
    // `other/blob.md` is never opened; inbound links from the indexed sources.
    let within = "date_within_linked = { field = 'date', targets = ['sprints/*.md'], start = 'starts', end = 'ends' }\n";
    let (requested, result) = loaded(within);
    assert_eq!(requested, ["sprints/s1.md"]);
    result.expect("only the matching target is read");
    assert_eq!(
        loaded("require_inbound_from = ['hubs/**']\n").0,
        ["hubs/h.md"]
    );
    // Target frontmatter is read from every linked document, so here the load fails closed.
    let (requested, result) = loaded("forbid_target_frontmatter = { status = ['retired'] }\n");
    assert_eq!(
        requested,
        ["other/blob.md", "other/doc.md", "sprints/s1.md"]
    );
    let err = result.expect_err("unreadable linked document");
    assert!(
        matches!(&err, WorkspaceError::Io { path, .. } if path.ends_with("blob.md")),
        "{err}"
    );
}

#[test]
fn respect_gitignore_filters_git_ignores_info_exclude_and_composes_with_settings() {
    let repo = TempTree::repo("ws-gitignore");
    repo.write(".gitignore", "docs/gen/*\n!docs/gen/keep.md\n");
    repo.write("docs/sub/.gitignore", "nested-skip.md\n");
    repo.write(".git/info/exclude", "/personal-notes/\n");
    repo.write(".ignore", "ignored-by-dotignore.md\n");
    for file in [
        ".github/README.md",
        "docs/guide.md",
        "docs/gen/skipped.md",
        "docs/gen/keep.md",
        "docs/sub/nested-skip.md",
        "personal-notes/note.md",
        "ignored-by-dotignore.md",
        "vendor/lib.md",
    ] {
        repo.write(file, "# Doc\n");
    }

    // Patterns decide, not the index, so a file Git tracks all the same is left out too.
    repo.git(&["add", "--force", "docs/gen/skipped.md"]);

    // `false` plays by neither `.gitignore` nor `.git/info/exclude`.
    let config = "[settings]\nrespect_gitignore = false";
    let unfiltered = select(&repo, config, &[]).expect("unfiltered selection");
    for kept in [
        "docs/gen/skipped.md",
        "docs/sub/nested-skip.md",
        "personal-notes/note.md",
    ] {
        assert!(unfiltered.targets.contains(&path(kept)), "{kept}");
    }

    // The default applies root/nested `.gitignore` (with negations) and `.git/info/exclude`,
    // preserves hidden dotfiles and `.ignore`-listed files, and composes with `extend_ignore`.
    let default = select(&repo, "", &[]).expect("default selection");
    assert_eq!(
        names(&default.targets),
        [
            ".github/README.md",
            "docs/gen/keep.md",
            "docs/guide.md",
            "ignored-by-dotignore.md",
            "vendor/lib.md",
        ]
    );
    let composed = select(
        &repo,
        "[settings]\nextend_ignore = ['vendor/**', 'docs/gen/keep.md']",
        &[],
    )
    .expect("composed");
    assert_eq!(
        names(&composed.targets),
        [
            ".github/README.md",
            "docs/guide.md",
            "ignored-by-dotignore.md",
        ]
    );

    // Linting a subdirectory respects parent `.gitignore` rules up to the Git root.
    let sub_root = repo.path().join("docs");
    let sub_policy = CompiledPolicy::compile("", &sub_root).expect("sub policy");
    let sub = Selection::select(&sub_root, &sub_policy, SelectionRequest::default())
        .expect("sub selection");
    assert_eq!(names(&sub.targets), ["gen/keep.md", "guide.md"]);

    // An ignored directory named as the lint root was asked for, so it is linted.
    let named = repo.path().join("personal-notes");
    let named_policy = CompiledPolicy::compile("", &named).expect("named policy");
    let named = Selection::select(&named, &named_policy, SelectionRequest::default())
        .expect("named selection");
    assert_eq!(names(&named.targets), ["note.md"]);

    // Outside a Git repository, `respect_gitignore` is a no-op: stray `.gitignore` files
    // are not loaded, even if they contain malformed patterns.
    let plain = TempTree::new("ws-gitignore-non-git");
    plain.write(".gitignore", "skipped.md\nbad[z-a]\n");
    plain.write("skipped.md", "# Doc\n");
    plain.write("kept.md", "# Doc\n");
    let non_git = select(&plain, "", &[]).expect("non-git");
    assert_eq!(names(&non_git.targets), ["kept.md", "skipped.md"]);
}

#[test]
fn respect_gitignore_handles_linked_worktrees_links_diff_and_invalid_rules() {
    let repo = TempTree::repo("ws-gitignore-worktree");
    repo.write(".gitignore", "generated/\nadr/ignored/\nlegal/ignored/\n");
    repo.write(".git/info/exclude", "/personal-notes/\n");
    repo.write(
        "docs/guide.md",
        "[gen](../generated/report.md) [[report]]\n",
    );
    repo.write("adr/README.md", "# ADRs\n");
    repo.commit_all("base");
    repo.write("generated/report.md", "# Generated\n");
    repo.write("personal-notes/note.md", "# Personal\n");

    // Relative links to existing gitignored files still resolve; wikilinks do not match them.
    let cfg = "";
    assert_eq!(
        outcomes(&repo, cfg, "docs/guide.md"),
        [
            "../generated/report.md => file generated/report.md",
            "report => unresolved",
        ]
    );

    // Linked worktrees inherit `.git/info/exclude` via the common Git directory.
    let wt_holder = TempTree::new("ws-gitignore-wt-holder");
    let wt_dir = wt_holder.path().join("linked");
    let wt_arg = wt_dir.to_str().expect("utf-8 worktree path");
    repo.git(&["worktree", "add", "--detach", wt_arg]);
    fs::create_dir_all(wt_dir.join("personal-notes")).expect("mkdir");
    fs::write(wt_dir.join("personal-notes/note.md"), "# Personal\n").expect("write");
    let wt_policy = CompiledPolicy::compile(cfg, &wt_dir).expect("wt policy");
    let wt_sel =
        Selection::select(&wt_dir, &wt_policy, SelectionRequest::default()).expect("wt selection");
    assert_eq!(names(&wt_sel.targets), ["adr/README.md", "docs/guide.md"]);

    // `--diff-base` filters gitignored deleted/changed frozen paths and registry sources,
    // while short-circuiting `settings.ignore`-pruned dirs (even with a broken `.gitignore`).
    repo.write("pruned/.gitignore", "bad[z-a]\n");
    let diff_cfg = "\
[settings]
extend_ignore = ['pruned/**']
[[kinds]]
name = 'legal'
files = ['legal/**']
scope = 'frozen'
[[rules.registry]]
id = 'adrs'
index = 'adr/README.md'
source_glob = 'adr/**'
";
    let changed = changed_scope(&[
        "legal/ignored/old.md",
        "adr/ignored/wip.md",
        "pruned/bad.md",
    ]);
    let sel = Selection::with_diff(repo.path(), &policy(&repo, diff_cfg), &[], changed)
        .expect("diff selection");
    assert_eq!(sel.frozen_changed, []);
    assert!(sel.registries.is_empty());

    // A malformed root `.gitignore` fails closed via `DirEntry::error()`.
    let bad = TempTree::repo("ws-gitignore-bad");
    bad.write(".gitignore", "bad[z-a]\n");
    bad.write("README.md", "# Hi\n");
    let err = select(&bad, cfg, &[]).expect_err("malformed gitignore");
    assert!(matches!(err, WorkspaceError::Walk(_)), "{err}");
}

#[test]
fn lazy_mdx_targets_use_their_own_parser_policy_without_expanding_selection() {
    let tree = TempTree::new("mdx-policy");
    tree.write(
        "index.md",
        "---\ndate: 2020-01-01\n---\n[direct](guide.mdx#intro) [published](guide.html#intro) [plain](other.mdx) [[guide]]\n",
    );
    tree.write(
        "guide.mdx",
        "---\nstatus: deprecated\nstart: 2025-01-01\nend: 2025-12-31\n---\n<Aside>\n    ## Introduction {: #intro }\n    [back](index.md)\n</Aside>\n",
    );
    tree.write("other.mdx", "---\nstatus: deprecated\n---\n## Ignored\n");
    let config = "\
[settings]
jsx_component_files = ['**/*.mdx']
link_extension_aliases = { '.html' = ['.mdx'] }

[[rules.facts]]
id = 'mdx-facts'
forbid_target_frontmatter = { status = ['deprecated'] }
require_inbound_from = ['**/*.mdx']
date_within_linked = { field = 'date', targets = ['**/*.mdx'], start = 'start', end = 'end' }

[[rules.semantic]]
id = 'pair-drift'
mode = 'linked_pair'
[rules.semantic.criteria]
true = 'Contradicts.'
false = 'Consistent.'
";
    let (index, policy, mut docs) = load(&tree, config);
    assert_eq!(names(docs.targets().map(|(path, _)| path)), ["index.md"]);
    let extra = docs.builtin_extras(&policy);
    assert_eq!(names(&extra), ["guide.mdx"]);
    // Outside `settings.include`, `.mdx` files are loaded only for `#fragment` checks,
    // never for fact checks (frontmatter, date range, or inbound links) or Tier 3 peers.
    assert_eq!(
        names(
            &docs
                .check_extras(&BTreeMap::new(), &index, &policy)
                .expect("extras")
        ),
        ["guide.mdx"]
    );
    let selection =
        Selection::select(tree.path(), &policy, SelectionRequest::default()).expect("selection");
    #[cfg(feature = "semantic")]
    {
        let semantic_rules: Vec<_> = policy.custom_rules.iter().collect();
        assert!(
            docs.rubric_extras(&selection, &index, &policy, &semantic_rules)
                .expect("extras")
                .is_empty()
        );
    }
    docs.load_extras(extra, &index, &policy)
        .expect("load targets");
    let (custom_findings, exempted_paths) =
        crate::rules::custom::check(&policy, &selection, &index, &docs, None)
            .expect("custom rules");
    assert_eq!(exempted_paths, 0);
    // Only `require_inbound_from` fires because `guide.mdx` (outside `include`) does not
    // count as an inbound linker, and neither `forbid_target_frontmatter` nor
    // `date_within_linked` inspects `guide.mdx`'s frontmatter.
    assert_eq!(custom_findings.len(), 1, "{custom_findings:?}");
    assert_eq!(
        custom_findings[0].identity,
        crate::diagnostic::FindingIdentity::FactEdge {
            relation: "require_inbound_from".to_owned(),
            target: "**/*.mdx".to_owned(),
        }
    );
    let target = docs.get(&path("guide.mdx")).expect("MDX target");
    assert_eq!(target.parsed.anchors[0].id, "intro");
    assert!(!docs.is_target(&path("guide.mdx")));
    let source = docs.get(&path("index.md")).expect("source");
    assert!(matches!(
        source.links[3].outcome,
        LinkOutcome::WikiUnresolved { .. }
    ));
}

#[cfg(all(unix, feature = "semantic"))]
#[test]
fn an_unresolved_link_is_a_shared_entity_member_that_fails_to_load() {
    let tree = extras_tree("ws-extras-unresolved");
    std::os::unix::fs::symlink("loop.md", tree.path().join("teams/loop.md")).expect("symlink");
    let policy = policy(&tree, EXTRAS_CONFIG);
    let selection = select(&tree, EXTRAS_CONFIG, &["teams/core.md"]).expect("selection");
    assert_eq!(
        names(&selection.inventory.near().unresolved),
        ["teams/loop.md"]
    );
    let index = PathIndex::new(tree.path(), selection.inventory.clone());
    let mut docs = LoadedDocs::load(&selection, &index, &policy).expect("load");
    let rules: Vec<&CustomRule> = policy.custom_rules.iter().collect();
    let extras = docs
        .rubric_extras(&selection, &index, &policy, &rules)
        .expect("extras");
    assert!(extras.contains(&path("teams/loop.md")), "{extras:?}");
    let err = docs
        .load_extras(extras, &index, &policy)
        .expect_err("unreadable member");
    assert!(err.to_string().contains("teams/loop.md"), "{err}");
}

/// Checks `tree` with every deterministic rule: how many findings there are, and whether
/// how often the whole tree was walked for them.
fn check_reach(tree: &TempTree, config: &str) -> Result<(usize, usize), crate::CheckError> {
    let policy = policy(tree, config);
    let selection = select(tree, config, &[])?;
    let index = PathIndex::new(tree.path(), selection.inventory.clone());
    let checked = crate::deterministic(&policy, &selection, &index, None)?;
    Ok((checked.findings.len(), index.full_walks()))
}

#[cfg(unix)]
#[test]
fn only_what_needs_every_file_walks_directories_outside_include() {
    use std::os::unix::fs::PermissionsExt;

    let narrow = "[settings]\ninclude = ['docs/**']\n";
    let indexes = format!("{narrow}link_index_files = ['index.md']\n");
    let off = format!("{narrow}ignore_rules = ['LNK']\n");
    let refs = format!("{narrow}\n[[rules.path_refs]]\nid = 'refs'\ncheck_dirs = true\n");
    let commands = format!("{refs}inline_commands = true\n");
    let root_links = format!("{narrow}select = ['LNK005', 'LNK006']\n");
    let own_remedy = format!("{refs}remedy = 'Ask the owner.'\n");
    let elsewhere = format!(
        "{narrow}\n[[rules.registry]]\nid = 'r'\nindex = 'pkg/index.md'\nsource_glob = 'src/*.rs'\n"
    );
    let excused = "<!-- doclint-disable-next-line LNK001 -- Planned. -->\n[gone](gone.md)";
    let registry = format!(
        "{narrow}\n[[rules.registry]]\nid = 'r'\nindex = 'docs/a.md'\nsource_glob = 'src/*.rs'\n"
    );
    let generated = format!(
        "{narrow}\n[[rules.generated]]\nid = 'g'\nfiles = ['docs/a.md']\n\
         start_marker = 'START'\nend_marker = 'END'\nsource_glob = 'src/*.rs'\n"
    );
    let inbound = format!(
        "{narrow}\n[[rules.facts]]\nid = 'f'\nfiles = ['docs/b.md']\nrequire_inbound_from = ['docs/a.md']\n"
    );
    for (config, text, findings, walks) in [
        (
            narrow,
            "[b](b.md) [code](../src/a.rs) [dir](../src)",
            0,
            false,
        ),
        (narrow, "[[./b]] [[../docs/b]] [[/docs/b]]", 0, false),
        (narrow, "[[/src/a.rs]]", 0, true),
        (narrow, "[[b]]", 0, true),
        (narrow, "[[gone]]", 1, true),
        (narrow, "[gone](gone.md)", 1, true),
        (&off, "[gone](gone.md) [[./gone]]", 0, false),
        (&indexes, "[docs](../docs/)", 0, false),
        (&indexes, "[pkg](../pkg/)", 0, true),
        // An index file that does not exist needs no list, nor does a fixed remedy.
        (&indexes, "[src](../src/)", 0, false),
        (narrow, "[[/]]", 1, false),
        (narrow, excused, 0, false),
        (&refs, "`./missing/`", 1, false),
        (&refs, "`docs/missing/`", 1, false),
        (&refs, "`src/missing/`", 1, false),
        (&refs, "`missing/src/`", 1, true),
        (&own_remedy, "`src/gone.rs`", 1, false),
        // Neither the remedy for `/path` nor a word that names no path needs the list.
        (
            &root_links,
            "[a](/src/a.rs) [b](/src/) [c](/gone.md) [d](//host/x)",
            4,
            false,
        ),
        (
            &commands,
            "`run src/a.rs --in=src/a.rs gone/x.rs`",
            0,
            false,
        ),
        (&commands, "`run src/gone.rs`", 1, true),
        (&elsewhere, "Text.", 0, false),
        (&refs, "`src/a.rs`", 0, false),
        (&refs, "`src/gone.rs`", 1, true),
        (&registry, "[code](../src/a.rs)", 0, true),
        (&generated, "START\n\n[code](../src/a.rs)\n\nEND", 0, true),
        (&inbound, "[b](b.md)", 0, true),
    ] {
        let tree = TempTree::new("ws-reach");
        tree.write("docs/a.md", format!("{text}\n"));
        tree.write("docs/b.md", "");
        tree.write("src/a.rs", "");
        tree.write("pkg/index.md", "");
        tree.write("locked/x.txt", "");
        let found = check_reach(&tree, config).expect("readable tree");
        assert_eq!(found, (findings, usize::from(walks)), "{config}{text}");

        let locked = tree.path().join("locked");
        let set_mode = |mode| fs::set_permissions(&locked, fs::Permissions::from_mode(mode));
        set_mode(0o000).expect("lock directory");
        // Root can read any directory, which leaves nothing to observe.
        let observable = fs::read_dir(&locked).is_err();
        let checked = check_reach(&tree, config).map_err(|err| err.to_string());
        set_mode(0o755).expect("unlock directory");
        if !observable {
            continue;
        }
        if walks {
            let err = checked.expect_err("unreadable directory");
            assert!(err.starts_with("cannot walk the lint root: "), "{err}");
            assert!(err.contains("locked"), "{err}");
        } else {
            assert_eq!(checked, Ok((findings, 0)), "{config}{text}");
        }
    }
}

#[test]
fn include_finds_documents_behind_a_class_that_can_hold_a_slash() {
    let tree = TempTree::new("ws-include-class");
    tree.write("docs/reference/a.md", "");
    tree.write("data/x.md", "");
    let config = "[settings]\ninclude = ['[!/]ocs/reference/*.md']";
    let selection = select(&tree, config, &[]).expect("selection");
    assert_eq!(names(&selection.targets), ["docs/reference/a.md"]);
}

#[test]
fn documents_checked_in_parallel_share_one_walk_of_the_whole_tree() {
    let tree = TempTree::new("ws-parallel-walk");
    tree.write("notes/page.md", "");
    for number in 0..100 {
        tree.write(
            &format!("docs/{number}.md"),
            "[[page]] [moved](page.md) [[gone]]\n",
        );
    }
    let config = "[settings]\ninclude = ['docs/**']\n";
    let found = check_reach(&tree, config).expect("readable tree");
    assert_eq!(found, (200, 1));
}

#[test]
fn a_changed_link_target_outside_include_is_judged_by_itself() {
    let tree = TempTree::repo("ws-linking-evidence");
    tree.write(".gitignore", "/old/\n");
    for file in ["docs/a.md", "archive/x.md", "old/x.md", "dist/x.md"] {
        tree.write(file, "");
    }
    let config = |settings: &str| {
        format!(
            "[settings]\ninclude = ['docs/**']\n{settings}\n[[rules.semantic]]\nid = 'pair'\n\
             mode = 'linked_pair'\ncriteria = {{ true = 'Bad.', false = 'Good.' }}\n"
        )
    };
    let linking = |settings: &str, changed: &[&str]| {
        let policy = policy(&tree, &config(settings));
        let selection = Selection::with_diff(tree.path(), &policy, &[], changed_scope(changed))
            .expect("select");
        assert_eq!(selection.inventory.full_walks(), 0);
        !selection.linking.is_empty()
    };
    assert!(linking("", &["archive/x.md"]));
    // Deleted, ignored by Git, and ignored by default.
    for gone in ["archive/gone.md", "old/x.md", "dist/x.md"] {
        assert!(!linking("", &[gone]), "{gone}");
    }
    // No unchanged document, and a rule that is off.
    assert!(!linking("", &["archive/x.md", "docs/a.md"]));
    assert!(!linking("ignore_rules = ['pair']", &["archive/x.md"]));
}
