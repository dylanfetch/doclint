//! `[[rules.registry]]` with `index_glob` and `source_dir_glob`.

use super::{NONE, lint, try_lint};
use crate::testutil::TempTree;

const SECTIONS: &str = "[settings]\nignore_rules = ['LNK']\n\n\
                        [[rules.registry]]\nid = 'sections'\nindex_glob = '**/index.md'\n\
                        source_glob = '{*.md,*/index.md}'\nexclude = ['docs/a/draft.md']\n";
const PACKAGES: &str = "[settings]\nignore_rules = ['LNK']\nextend_ignore = ['pkg/cache/**']\n\n\
                        [[rules.registry]]\nid = 'packages'\nindex = 'pkg/README.md'\n\
                        source_dir_glob = 'pkg/*/'\nexclude = ['pkg/old/']\n";

fn write_all(tree: &TempTree, files: &[(&str, &str)]) {
    for (file, text) in files {
        tree.write(file, text);
    }
}

fn unlisted(rule: &str, index: &str, source: &str, link: &str, noun: &str) -> String {
    format!("{rule} {index} registry:{source} => add a link to `{link}`, or remove the {noun}")
}

fn failure(tree: &TempTree, config: &str) -> String {
    try_lint(tree, config, None)
        .expect_err("the run must fail")
        .to_string()
}

#[test]
fn each_index_owes_links_to_the_sources_of_its_own_directory() {
    let tree = TempTree::new("registry-sections");
    write_all(
        &tree,
        &[
            // The root index has a section of its own: `top.md` and no index one level down.
            ("index.md", "[top](top.md)\n"),
            ("top.md", ""),
            ("docs/a/index.md", "[one](one.md) [deep](deep/index.md)\n"),
            ("docs/a/one.md", ""),
            ("docs/a/draft.md", ""),
            ("docs/a/deep/index.md", "[two](two.md)\n"),
            ("docs/a/deep/two.md", ""),
            // One section without sources is fine.
            ("docs/b/index.md", "Nothing yet.\n"),
        ],
    );
    assert_eq!(lint(&tree, SECTIONS), NONE);

    // A new page is owed by its own index only, and a nested index by the one above it.
    // A broken entry is reported where it is written, also in a section without sources.
    tree.write("docs/a/deep/three.md", "");
    tree.write("docs/a/new/index.md", "");
    tree.write("docs/b/index.md", "[gone](gone.md)\n");
    let sections = |index, source, link| unlisted("sections", index, source, link, "file");
    assert_eq!(
        lint(&tree, SECTIONS),
        [
            sections(
                "docs/a/deep/index.md",
                "docs/a/deep/three.md",
                "three.md"
            ),
            sections("docs/a/index.md", "docs/a/new/index.md", "new/index.md"),
            "sections docs/b/index.md:1:1 registry:gone.md => point the entry at an existing file, or remove it"
                .to_owned(),
        ]
    );
}

#[test]
fn an_index_glob_rule_that_matches_nothing_fails_unless_it_is_off() {
    let tree = TempTree::new("registry-zero");
    write_all(&tree, &[("docs/a/index.md", ""), ("docs/a/one.md", "")]);
    let rule = |index: &str, source: &str| {
        format!("[[rules.registry]]\nid = 'r'\nindex_glob = '{index}'\n{source}\n")
    };
    let no_index = rule("guides/**/index.md", "source_glob = '*.md'");
    let err = failure(&tree, &no_index);
    assert!(
        err.contains("(`r`).index_glob") && err.contains("`guides/**/index.md`"),
        "{err}"
    );
    // The likeliest mistake: a source glob written from the lint root.
    let from_root = rule("docs/**/index.md", "source_glob = 'docs/**/*.md'");
    let err = failure(&tree, &from_root);
    assert!(
        err.contains("(`r`).source_glob") && err.contains("`docs/a/docs/**/*.md`"),
        "{err}"
    );
    let no_dir = rule("docs/**/index.md", "source_dir_glob = '*'");
    let err = failure(&tree, &no_dir);
    assert!(err.contains("(`r`).source_dir_glob: no directory"), "{err}");

    // The index itself and an excluded source count as matches.
    let excluded = rule(
        "docs/**/index.md",
        "source_glob = 'one.md'\nexclude = ['docs/a/one.md']",
    );
    assert_eq!(lint(&tree, &excluded), NONE);
    assert_eq!(
        lint(&tree, &rule("docs/**/index.md", "source_glob = 'index.md'")),
        NONE
    );

    // A rule that is off everywhere judges nothing; off for one kind is not enough.
    for config in [&no_index, &from_root] {
        let off = format!("[settings]\nignore_rules = ['r']\n{config}");
        assert_eq!(lint(&tree, &off), NONE);
        let kind = "[[kinds]]\nname = 'docs'\nfiles = ['docs/**']\nignore_rules = ['r']\n";
        failure(&tree, &format!("{kind}{config}"));
    }
}

#[test]
fn directory_rules_compare_index_links_with_source_directories() {
    let tree = TempTree::new("registry-dirs");
    write_all(
        &tree,
        &[
            ("pkg/README.md", "[a](./a) [b](b/) [c](c/README.md)\n"),
            ("pkg/notes.md", ""),
            ("pkg/a/src/lib.rs", ""),
            ("pkg/b/README.md", ""),
            ("pkg/c/README.md", ""),
            ("pkg/old/x.md", ""),
            ("pkg/cache/x.md", ""),
        ],
    );
    std::fs::create_dir(tree.path().join("pkg/empty")).expect("create directory");
    let packages = |name: &str| {
        let source = format!("pkg/{name}");
        unlisted("packages", "pkg/README.md", &source, name, "directory")
    };
    // A file is no directory, and neither the empty, the ignored, nor the excluded
    // directory is owed. A file inside a directory lists it only as an index file.
    assert_eq!(lint(&tree, PACKAGES), [packages("c")]);
    let index_files = PACKAGES.replace(
        "extend_ignore",
        "link_index_files = ['README.md']\nextend_ignore",
    );
    assert_eq!(lint(&tree, &index_files), NONE);

    tree.write(
        "pkg/README.md",
        "[a](a/src/lib.rs) [b](b) [c](c) [gone](gone/)\n",
    );
    let gone = "packages pkg/README.md:1:33 registry:gone/ => point the entry at an existing directory, or remove it";
    for config in [PACKAGES, &index_files] {
        assert_eq!(lint(&tree, config), [packages("a"), gone.to_owned()]);
    }

    // The directories that hold the index are not owed, and `**/` still matches files.
    let above = "[settings]\nignore_rules = ['LNK']\n[[rules.registry]]\nid = 'r'\nindex = 'pkg/a/src/index.md'\nsource_dir_glob = '**'\n\
                 exclude = ['pkg/{b,c,old,cache}']\n";
    tree.write("pkg/a/src/index.md", "");
    assert_eq!(lint(&tree, above), NONE);
    let files = "[settings]\nignore_rules = ['LNK']\n[[rules.registry]]\nid = 'r'\nindex = 'pkg/c/README.md'\nsource_glob = '**/'\n\
                 exclude = ['pkg/{a,b,old,cache}/**', 'pkg/README.md']\n";
    assert_eq!(
        lint(&tree, files),
        [unlisted(
            "r",
            "pkg/c/README.md",
            "pkg/notes.md",
            "../notes.md",
            "file"
        )]
    );
}

#[test]
fn a_moved_page_or_directory_checks_every_index_that_owes_it() {
    let config = format!(
        "{SECTIONS}\n{}",
        PACKAGES.split_once("\n\n").expect("rules").1
    );
    let diff = |tree: &TempTree| try_lint(tree, &config, Some("HEAD")).expect("lint");
    let tree = TempTree::repo("registry-scopes-diff");
    write_all(
        &tree,
        &[
            ("docs/a/index.md", "[one](one.md)\n"),
            ("docs/a/one.md", "Page one.\n"),
            ("docs/b/index.md", "[two](two.md)\n"),
            ("docs/b/two.md", "Page two.\n"),
            // An unrelated section is broken all along and stays out of every diff.
            ("docs/c/index.md", "[gone](gone.md)\n"),
            ("pkg/README.md", "[x](x)\n"),
            ("pkg/x/a.rs", "a\n"),
            ("pkg/x/b.rs", "b\n"),
        ],
    );
    tree.commit_all("base");
    assert_eq!(diff(&tree), NONE);
    tree.git(&["mv", "docs/a/one.md", "docs/b/one.md"]);
    tree.git(&["mv", "pkg/x", "pkg/y"]);
    assert_eq!(
        diff(&tree),
        [
            "sections docs/a/index.md:1:1 registry:one.md => point the entry at an existing file, or remove it"
                .to_owned(),
            unlisted("sections", "docs/b/index.md", "docs/b/one.md", "one.md", "file"),
            unlisted("packages", "pkg/README.md", "pkg/y", "y", "directory"),
            "packages pkg/README.md:1:1 registry:x => point the entry at an existing directory, or remove it"
                .to_owned(),
        ]
    );
}

#[cfg(unix)]
#[test]
fn an_added_or_removed_submodule_checks_the_index_that_owes_it() {
    let tree = TempTree::repo("registry-submodules");
    write_all(
        &tree,
        &[
            ("pkg/README.md", "[a](a) [sub](sub)\n"),
            ("pkg/a/lib.rs", ""),
            ("pkg/sub/lib.rs", ""),
            ("notes.md", ""),
        ],
    );
    // Git records a submodule as one entry at its directory, never the files below it.
    let head = tree.git(&["rev-parse", "HEAD"]);
    let link = |dir: &str| format!("160000,{head},{dir}");
    tree.git(&["update-index", "--add", "--cacheinfo", &link("pkg/sub")]);
    tree.git(&["add", "pkg/README.md", "pkg/a", "notes.md"]);
    tree.git(&["commit", "--quiet", "-m", "base"]);
    let changed = |tree: &TempTree| try_lint(tree, PACKAGES, Some("HEAD")).expect("lint");
    let full = |tree: &TempTree| lint(tree, PACKAGES);
    assert_eq!(full(&tree), NONE);

    tree.write("pkg/new/lib.rs", "");
    tree.git(&["update-index", "--add", "--cacheinfo", &link("pkg/new")]);
    let added = [unlisted(
        "packages",
        "pkg/README.md",
        "pkg/new",
        "new",
        "directory",
    )];
    assert_eq!(full(&tree), added);
    assert_eq!(changed(&tree), added);

    // One that only moves to another commit is no evidence.
    tree.git(&["commit", "--quiet", "-m", "add"]);
    let next = tree.git(&["rev-parse", "HEAD"]);
    let moved = format!("160000,{next},pkg/new");
    tree.git(&["update-index", "--cacheinfo", &moved]);
    assert_eq!(changed(&tree), NONE);

    std::fs::remove_dir_all(tree.path().join("pkg/new")).expect("remove directory");
    tree.git(&["update-index", "--force-remove", "pkg/new"]);
    std::fs::remove_dir_all(tree.path().join("pkg/sub")).expect("remove directory");
    tree.git(&["update-index", "--force-remove", "pkg/sub"]);
    let removed = full(&tree);
    assert_eq!(removed.len(), 1, "{removed:?}");
    assert_eq!(changed(&tree), removed);
}

#[test]
fn a_changed_submodule_checks_indexes_that_may_owe_directories_inside_it() {
    let rule = |glob: &str| {
        format!(
            "[settings]\nignore_rules = ['LNK']\n\n[[rules.registry]]\nid = 'modules'\n\
             index = 'README.md'\nsource_dir_glob = '{glob}'\n"
        )
    };
    let tree = TempTree::repo("registry-inside-submodules");
    tree.write("README.md", "[gone](gone)\n");
    tree.write("pkg/kept.txt", "");
    tree.git(&["add", "README.md", "pkg/kept.txt"]);
    tree.git(&["commit", "--quiet", "-m", "base"]);
    let head = tree.git(&["rev-parse", "HEAD"]);
    let link = format!("160000,{head},pkg/vendor");
    tree.git(&["update-index", "--add", "--cacheinfo", &link]);

    // Its files are unknown to Git here, as they are for every removed submodule.
    let runs = |glob: &str| {
        let found = try_lint(&tree, &rule(glob), Some("HEAD")).expect("lint");
        !found.is_empty()
    };
    for glob in [
        "pkg/*",
        "pkg/*/modules/*",
        "pkg/vendor/a/b",
        "**/modules",
        "{pkg,lib}/*/x",
    ] {
        assert!(runs(glob), "{glob}");
    }
    for glob in ["*", "lib/*/modules/*", "pkg/other/*"] {
        assert!(!runs(glob), "{glob}");
    }
}

#[test]
fn an_unresolved_link_fails_only_the_sections_that_depend_on_it() {
    let link = |tree: &TempTree, at: &str| {
        let link = tree.path().join(at);
        std::fs::create_dir_all(link.parent().expect("parent")).expect("create directory");
        std::os::unix::fs::symlink(link.file_name().expect("name"), &link).expect("symlink");
    };
    let unreadable = |tree: &TempTree, config: &str, at: &str| {
        let err = failure(tree, config);
        assert!(err.contains("cannot read") && err.contains(at), "{err}");
    };
    let config = "[settings]\ninclude = ['docs/**/*.md']\n\
                  [[rules.registry]]\nid = 's'\nindex_glob = 'docs/**/index.md'\nsource_glob = '*.txt'\n";
    let diff = |tree: &TempTree| try_lint(tree, config, Some("HEAD"));
    let base = || {
        let tree = TempTree::repo("registry-unresolved-section");
        write_all(
            &tree,
            &[("docs/a/index.md", "[x](x.txt)\n"), ("docs/a/x.txt", "")],
        );
        tree
    };

    // A source link is no lint target: only the rule asks what it is.
    let tree = base();
    link(&tree, "docs/a/loop.txt");
    unreadable(&tree, config, "docs/a/loop.txt");

    // An index link is read once a changed source selects it, and by no other section.
    let tree = base();
    link(&tree, "docs/b/index.md");
    tree.commit_all("base");
    assert_eq!(diff(&tree).expect("nothing changed"), NONE);
    tree.write("docs/a/new.txt", "");
    assert_eq!(
        diff(&tree).expect("another section"),
        [unlisted(
            "s",
            "docs/a/index.md",
            "docs/a/new.txt",
            "new.txt",
            "file"
        )]
    );
    tree.write("docs/b/new.txt", "");
    let err = diff(&tree).expect_err("selected index").to_string();
    assert!(
        err.contains("cannot read") && err.contains("docs/b/index.md"),
        "{err}"
    );

    // A directory known to hold a file needs no answer about the link beside it.
    let tree = TempTree::new("registry-unresolved-dir");
    write_all(&tree, &[("pkg/README.md", "[a](a)\n"), ("pkg/a/x.rs", "")]);
    link(&tree, "pkg/a/loop.txt");
    let config = PACKAGES.replace("[settings]", "[settings]\ninclude = ['pkg/README.md']");
    assert_eq!(lint(&tree, &config), NONE);
    link(&tree, "pkg/b/loop.txt");
    unreadable(&tree, &config, "pkg/b/loop.txt");
}
