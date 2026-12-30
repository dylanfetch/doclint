//! Git adapter tests against throwaway repositories.

use std::env;
use std::process::Command;
use std::sync::mpsc;
use std::time::Duration;

use super::diff::{Hunk, LineRange, PrivateDir, TextPair, text_hunks};
use super::*;
use crate::testutil::TempTree;

fn path(raw: &str) -> RepoPath {
    RepoPath::parse(raw).expect("valid repo path")
}

fn paths(raw: &[&str]) -> Vec<RepoPath> {
    raw.iter().map(|raw| path(raw)).collect()
}

fn queries(raw: &[&str]) -> Vec<IgnoreQuery> {
    paths(raw).into_iter().map(IgnoreQuery::path).collect()
}

fn context(tree: &TempTree) -> GitContext {
    GitContext::require(tree.path()).expect("work tree")
}

fn names(paths: &[RepoPath]) -> Vec<&str> {
    paths.iter().map(RepoPath::as_str).collect()
}

/// Paths of `statuses` that have `wanted`.
fn with_status(statuses: &BTreeMap<IgnoreQuery, IgnoreStatus>, wanted: IgnoreStatus) -> Vec<&str> {
    let matching = statuses.iter().filter(|(_, status)| **status == wanted);
    matching.map(|(query, _)| query.path.as_str()).collect()
}

#[test]
fn discover_separates_repository_non_repository_and_failure() {
    let plain = TempTree::new("git-plain");
    assert_eq!(GitContext::discover(plain.path()).expect("answered"), None);
    let err = GitContext::require(plain.path()).expect_err("diff outside Git");
    assert!(matches!(&err, GitError::NotARepository { root } if root == plain.path()));
    assert!(err.to_string().contains("not inside a Git work tree"));

    let repo = TempTree::repo("git-discover");
    repo.write("docs/guide.md", "# Guide\n");
    assert_eq!(context(&repo).root(), repo.path());
    let nested = GitContext::require(&repo.path().join("docs")).expect("nested root");
    assert_eq!(nested.root(), repo.path().join("docs"));

    // A broken repository is not a confirmed non-repository.
    plain.write(".git", "not a gitfile\n");
    let broken = GitContext::discover(plain.path()).expect_err("broken repository");
    assert!(
        matches!(
            broken,
            GitError::Failed {
                status: Some(128),
                ..
            }
        ),
        "{broken}"
    );
    let missing = GitContext::discover(&plain.path().join("absent")).expect_err("missing root");
    assert!(matches!(missing, GitError::Io { .. }), "{missing}");

    // A bare repository has no work tree and is rejected rather than accepted.
    let bare = TempTree::new("git-bare");
    bare.git(&["init", "--quiet", "--bare"]);
    let bare_err = GitContext::discover(bare.path()).expect_err("bare repository");
    assert!(
        matches!(&bare_err, GitError::NotARepository { root } if root == bare.path()),
        "{bare_err}"
    );
}

#[test]
fn check_ignore_handles_batches_larger_than_the_pipe_buffers() {
    let inherited = env::var_os("GIT_LITERAL_PATHSPECS").is_some();
    let repo = TempTree::repo("git-big-batch");
    repo.write(".gitignore", "*.gen\n");
    // About 250 KiB each way, several times a 64 KiB pipe buffer.
    let batch: Vec<RepoPath> = (0..5000)
        .map(|n| path(&format!("generated/output/directory/{n:040}.gen")))
        .collect();

    let git = context(&repo);
    let (done, result) = mpsc::channel();
    let query: Vec<_> = batch.iter().cloned().map(IgnoreQuery::path).collect();
    thread::spawn(move || done.send(git.check_ignore_queries(&query)));
    let statuses = result
        .recv_timeout(Duration::from_secs(60))
        .expect("check-ignore must not deadlock")
        .expect("batch succeeds");
    assert_eq!(statuses.len(), batch.len());
    assert!(
        statuses
            .values()
            .all(|status| *status == IgnoreStatus::Ignored)
    );

    // Literal pathspecs make `git check-ignore` exit 128, so the variable is not inherited.
    if !inherited {
        let rerun = Command::new(env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "git::tests::check_ignore_handles_batches_larger_than_the_pipe_buffers",
            ])
            .env("GIT_LITERAL_PATHSPECS", "1")
            .output()
            .expect("re-run test");
        let report = String::from_utf8_lossy(&rerun.stdout);
        assert!(
            rerun.status.success() && report.contains("1 passed"),
            "{report}"
        );
    }
}

#[test]
fn check_ignore_classifies_from_a_nested_root_and_reports_no_matches() {
    let repo = TempTree::repo("git-ignore-nested");
    repo.write(".gitignore", "*.gen.md\n/docs/private/\n");
    repo.write("docs/drafts/.gitignore", "wip-*\n");
    repo.write("docs/private/note.md", "");
    let git = GitContext::require(&repo.path().join("docs")).expect("nested root");

    let query = queries(&[
        "guide.md",
        "api.gen.md",
        "private/note.md",
        "drafts/wip-plan.md",
        "drafts/plan.md",
        ":(top)magic.gen.md",
        "glob*[x].md",
        "api.gen.md",
    ]);
    let statuses = git.check_ignore_queries(&query).expect("classified");
    assert_eq!(statuses.len(), 7, "duplicates are sent once");
    assert_eq!(
        with_status(&statuses, IgnoreStatus::Ignored),
        [
            ":(top)magic.gen.md",
            "api.gen.md",
            "drafts/wip-plan.md",
            "private/note.md"
        ]
    );
    assert_eq!(
        with_status(&statuses, IgnoreStatus::NotIgnored),
        ["drafts/plan.md", "glob*[x].md", "guide.md"]
    );

    // Exit status 1 ("nothing ignored") is an answer, and an empty batch runs nothing.
    let clean = git
        .check_ignore_queries(&queries(&["guide.md", "drafts/plan.md"]))
        .expect("no matches");
    assert!(
        clean
            .values()
            .all(|status| *status == IgnoreStatus::NotIgnored)
    );
    assert!(
        git.check_ignore_queries(&[])
            .expect("empty batch")
            .is_empty()
    );
}

#[cfg(unix)]
#[test]
fn check_ignore_keeps_symlink_and_submodule_paths_out_of_the_batch() {
    use std::os::unix::fs::PermissionsExt;

    let repo = TempTree::repo("git-ignore-boundaries");
    repo.write(".gitignore", "*.log\n");
    repo.write("real/note.md", "");
    std::os::unix::fs::symlink("real", repo.path().join("link")).expect("symlink");
    let head = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("160000,{head},vendor/module"),
    ]);

    let query = queries(&[
        "link/note.md",
        "link/deep/trace.log",
        "vendor/module/trace.log",
        "vendor/module",
        "link",
        "real/trace.log",
        "real/note.md",
    ]);
    let statuses = context(&repo)
        .check_ignore_queries(&query)
        .expect("boundaries do not abort");
    assert_eq!(
        with_status(&statuses, IgnoreStatus::BeyondSymlink),
        ["link/deep/trace.log", "link/note.md"]
    );
    assert_eq!(
        with_status(&statuses, IgnoreStatus::InSubmodule),
        ["vendor/module/trace.log"]
    );
    assert_eq!(
        with_status(&statuses, IgnoreStatus::Ignored),
        ["real/trace.log"]
    );
    assert_eq!(
        with_status(&statuses, IgnoreStatus::NotIgnored),
        ["link", "real/note.md", "vendor/module"]
    );

    // Trailing-slash directory queries classify a symlink itself as `BeyondSymlink`
    // (avoiding Git's fatal error on `./link/`), while matching directory-only rules
    // without inventing a child path that could hit `_*`.
    repo.write(".gitignore", "*.log\nbuild/\n_*\n");
    let dir_queries = [
        IgnoreQuery::dir(path("link")),
        IgnoreQuery::dir(path("build")),
        IgnoreQuery::path(path("build")),
        IgnoreQuery::dir(path("docs/missing")),
    ];
    let dir_statuses = context(&repo)
        .check_ignore_queries(&dir_queries)
        .expect("directory queries");
    assert_eq!(
        dir_statuses[&IgnoreQuery::dir(path("link"))],
        IgnoreStatus::BeyondSymlink
    );
    assert_eq!(
        dir_statuses[&IgnoreQuery::dir(path("build"))],
        IgnoreStatus::Ignored
    );
    assert_eq!(
        dir_statuses[&IgnoreQuery::path(path("build"))],
        IgnoreStatus::NotIgnored
    );
    assert_eq!(
        dir_statuses[&IgnoreQuery::dir(path("docs/missing"))],
        IgnoreStatus::NotIgnored
    );

    // Inspecting ancestors from the root outward classifies `alias/deep/note.md` as
    // `BeyondSymlink` without traversing into an unreadable target directory, while a
    // direct unreadable directory still surfaces `GitError::Io(PermissionDenied)`.
    repo.write("locked/deep/note.md", "");
    std::os::unix::fs::symlink("locked", repo.path().join("alias")).expect("locked symlink");
    let locked = repo.path().join("locked");
    let set_mode = |mode| fs::set_permissions(&locked, fs::Permissions::from_mode(mode));
    set_mode(0o000).expect("lock directory");
    let via_symlink =
        context(&repo).check_ignore_queries(&queries(&["alias/deep/note.md", "real/note.md"]));
    let direct_unreadable = fs::symlink_metadata(locked.join("deep")).is_err();
    let direct = if direct_unreadable {
        Some(
            context(&repo).check_ignore_queries(&queries(&["locked/deep/note.md", "real/note.md"])),
        )
    } else {
        None
    };
    set_mode(0o755).expect("unlock directory");

    let via_symlink = via_symlink.expect("symlink ancestor short-circuits unreadable target");
    assert_eq!(
        with_status(&via_symlink, IgnoreStatus::BeyondSymlink),
        ["alias/deep/note.md"]
    );
    assert_eq!(
        with_status(&via_symlink, IgnoreStatus::NotIgnored),
        ["real/note.md"]
    );
    if let Some(direct) = direct {
        let err = direct.expect_err("unreadable non-symlink ancestor fails closed");
        assert!(
            matches!(&err, GitError::Io { source, .. } if source.kind() == io::ErrorKind::PermissionDenied),
            "{err}"
        );
    }
}

#[test]
fn fatal_git_errors_propagate_with_their_diagnostics() {
    let repo = TempTree::repo("git-fatal");
    repo.write("note.md", "");
    let git = context(&repo);

    // Git exits before reading stdin: its diagnostic wins over the broken pipe.
    let input = vec![b'x'; 1 << 20];
    let args = ["check-ignore", "--stdin", "-z", "--no-such-option"];
    match run(repo.path(), &args, Some(&input), &[0, 1]) {
        Err(GitError::Failed {
            status,
            stderr,
            command,
        }) => {
            assert_eq!(status, Some(129));
            assert!(stderr.contains("no-such-option"), "{stderr}");
            assert_eq!(command, args.join(" "));
        }
        other => panic!("expected a Git failure, got {other:?}"),
    }

    repo.write(".git/index", "corrupt");
    let err = git
        .check_ignore_queries(&queries(&["note.md"]))
        .expect_err("corrupt index");
    assert!(
        matches!(
            &err,
            GitError::Failed {
                status: Some(128),
                ..
            }
        ),
        "{err}"
    );
    assert!(err.to_string().contains("index"), "{err}");
    assert!(git.changed_files_since("HEAD").is_err());
    assert!(git.diff_hunks("HEAD", &paths(&["note.md"])).is_err());
}

/// Repository with one change of every kind after the `base` tag.
fn changed_repo(name: &str) -> TempTree {
    let repo = TempTree::repo(name);
    repo.write(".gitignore", "*.log\n");
    for file in [
        "kept",
        "committed",
        "staged",
        "unstaged",
        "reverted",
        "deleted",
        "old-name",
    ] {
        repo.write(
            &format!("docs/{file}.md"),
            format!("# {file}\n\noriginal body of {file}\n"),
        );
    }
    repo.write("legal/terms.md", "# Terms\n");
    repo.write("outside.md", "# Outside\n");
    repo.commit_all("base");
    repo.git(&["tag", "base"]);

    repo.write("docs/committed.md", "# committed\n\nchanged\n");
    repo.write("outside.md", "# Outside\n\nchanged\n");
    repo.commit_all("change");
    repo.write("docs/staged.md", "# staged\n\nchanged\n");
    repo.write("docs/reverted.md", "# reverted\n\nchanged\n");
    repo.git(&["add", "docs/staged.md", "docs/reverted.md"]);
    // `MM`: staged edit, then the original content restored on disk.
    repo.write(
        "docs/reverted.md",
        "# reverted\n\noriginal body of reverted\n",
    );
    repo.write("docs/unstaged.md", "# unstaged\n\nchanged\n");
    repo.git(&["rm", "--quiet", "docs/deleted.md", "legal/terms.md"]);
    repo.git(&["mv", "docs/old-name.md", "docs/new-name.md"]);
    repo.write("docs/untracked.md", "# untracked\n");
    repo.write("docs/trace.log", "ignored\n");
    repo
}

#[test]
fn changed_files_union_all_four_sources_with_deletions_and_renames() {
    let repo = changed_repo("git-changed");
    let git = context(&repo);
    assert_eq!(
        repo.git(&["status", "--short", "docs/reverted.md"]),
        "MM docs/reverted.md"
    );
    let changed = git.changed_files_since("base").expect("changed").paths;
    assert_eq!(
        names(&changed),
        [
            "docs/committed.md",
            "docs/deleted.md",
            "docs/new-name.md",
            "docs/old-name.md",
            "docs/reverted.md",
            "docs/staged.md",
            "docs/unstaged.md",
            "docs/untracked.md",
            "legal/terms.md",
            "outside.md",
        ]
    );

    // A nested lint root sees its own subtree, relative to itself.
    let nested = GitContext::require(&repo.path().join("docs")).expect("nested root");
    let below_docs: Vec<_> = names(&changed)
        .into_iter()
        .filter_map(|name| name.strip_prefix("docs/"))
        .collect();
    assert_eq!(
        names(&nested.changed_files_since("base").expect("changed").paths),
        below_docs
    );

    // A successful empty diff is distinct from a failed one.
    let clean = TempTree::repo("git-unchanged");
    assert_eq!(
        context(&clean)
            .changed_files_since("HEAD")
            .expect("empty diff")
            .paths,
        []
    );
}

#[test]
fn base_blobs_hold_what_each_changed_file_was_at_the_merge_base() {
    let repo = changed_repo("git-base-blobs");
    // Committed first and edited again: only the oldest text counts.
    repo.write("docs/committed.md", "# committed\n\nchanged twice\n");
    // From a nested root, whose paths Git reports relative to it.
    let git = GitContext::require(&repo.path().join("docs")).expect("nested root");
    let blobs = git.changed_files_since("base").expect("changed").base_blobs;
    let texts = git.read_blobs(blobs.values().map(String::as_str));
    let found: Vec<(&str, String)> = blobs
        .keys()
        .map(RepoPath::as_str)
        .zip(texts.expect("blobs"))
        .collect();
    let original = |name| {
        let text = format!("# {name}\n\noriginal body of {name}\n");
        (name, text)
    };
    let expected = [
        "committed",
        "deleted",
        "old-name",
        "reverted",
        "staged",
        "unstaged",
    ];
    let expected: Vec<(String, String)> = expected
        .map(original)
        .map(|(name, text)| (format!("{name}.md"), text))
        .to_vec();
    let found: Vec<(String, String)> = found
        .into_iter()
        .map(|(name, text)| (name.to_owned(), text))
        .collect();
    assert_eq!(found, expected);

    #[cfg(unix)]
    {
        let repo = TempTree::repo("git-base-blobs-link");
        std::os::unix::fs::symlink("a.md", repo.path().join("link.md")).expect("link");
        repo.commit_all("base");
        fs::remove_file(repo.path().join("link.md")).expect("remove link");
        repo.write("link.md", "text\n");
        let changed = context(&repo).changed_files_since("HEAD").expect("changed");
        assert_eq!(names(&changed.paths), ["link.md"]);
        assert_eq!(changed.base_blobs, BTreeMap::new());
    }

    let absent = "0".repeat(40);
    assert_eq!(git.read_blobs([]).expect("no blobs"), [""; 0]);
    let error = git.read_blobs([absent.as_str()]).expect_err("absent blob");
    assert!(error.to_string().contains(&format!("no blob `{absent}`")));
}

#[test]
fn diff_base_is_validated_before_it_reaches_git() {
    let repo = changed_repo("git-base");
    let git = context(&repo);
    for base in ["--output=injected.txt", "-h", "", "no-such-ref", "base\0x"] {
        let err = git.changed_files_since(base).expect_err("invalid base");
        assert!(
            matches!(&err, GitError::InvalidBase { base: named } if named == base),
            "{err}"
        );
        // An empty path list does not skip validation.
        assert!(matches!(
            git.diff_hunks(base, &[]),
            Err(GitError::InvalidBase { .. })
        ));
    }
    assert!(!repo.path().join("injected.txt").exists());
    // A tree is a valid object but not a commit.
    assert!(git.changed_files_since("base^{tree}").is_err());
}

#[test]
fn diff_hunks_report_exact_ranges_despite_hostile_config() {
    let repo = TempTree::repo("git-hunks");
    let lines = |changed: &[usize]| -> String {
        (1..=30)
            .map(|n| {
                if changed.contains(&n) {
                    format!("line {n} edited\n")
                } else {
                    format!("line {n}\n")
                }
            })
            .collect()
    };
    repo.write("docs/naïve guide.md", lines(&[]));
    repo.write("docs/\"quoted\".md", "old\n");
    repo.write("docs/image.png", [0_u8, 159, 146, 150]);
    repo.commit_all("base");
    repo.git(&["tag", "base"]);
    for (key, value) in [
        ("diff.noprefix", "true"),
        ("diff.mnemonicPrefix", "true"),
        ("diff.external", "false"),
        ("diff.renames", "copies"),
        ("diff.context", "0"),
        ("diff.interHunkContext", "30"),
        ("color.ui", "always"),
        ("core.quotePath", "true"),
    ] {
        repo.git(&["config", key, value]);
    }

    repo.write("docs/naïve guide.md", lines(&[2, 25]));
    repo.write("docs/\"quoted\".md", "new\n");
    repo.write("docs/image.png", [0_u8, 1, 2, 3]);
    repo.commit_all("committed edits");
    repo.write("docs/naïve guide.md", lines(&[2, 15, 25]));
    repo.git(&["add", "--all"]);
    repo.write("docs/naïve guide.md", lines(&[2, 15, 25, 30]));
    repo.write("docs/fresh.md", "one\ntwo");
    repo.write("docs/blob.bin", [0_u8, 255]);

    let wanted = paths(&[
        "docs/naïve guide.md",
        "docs/\"quoted\".md",
        "docs/image.png",
        "docs/fresh.md",
        "docs/blob.bin",
        "docs/unchanged.md",
    ]);
    let hunks = context(&repo).diff_hunks("base", &wanted).expect("hunks");
    let range = |start, count| LineRange { start, count };
    let extents: Vec<_> = hunks[&path("docs/naïve guide.md")]
        .iter()
        .map(|hunk| (hunk.comparison, hunk.old, hunk.new))
        .collect();
    assert_eq!(
        extents,
        [
            (Comparison::Committed, range(1, 5), range(1, 5)),
            (Comparison::Committed, range(22, 7), range(22, 7)),
            (Comparison::Staged, range(12, 7), range(12, 7)),
            (Comparison::Unstaged, range(27, 4), range(27, 4)),
        ]
    );
    let first = &hunks[&path("docs/naïve guide.md")][0];
    assert_eq!(
        first.patch,
        "@@ -1,5 +1,5 @@\n line 1\n-line 2\n+line 2 edited\n line 3\n line 4\n line 5\n"
    );
    assert_eq!(
        hunks[&path("docs/\"quoted\".md")][0].patch,
        "@@ -1 +1 @@\n-old\n+new\n"
    );

    // Untracked text is one addition; binary and unchanged files have no textual hunks.
    let fresh = &hunks[&path("docs/fresh.md")];
    assert_eq!(fresh.len(), 1);
    assert_eq!(
        (fresh[0].comparison, fresh[0].old, fresh[0].new),
        (Comparison::Untracked, range(0, 0), range(1, 2))
    );
    assert_eq!(
        fresh[0].patch,
        "@@ -0,0 +1,2 @@\n+one\n+two\n\\ No newline at end of file\n"
    );
    assert_eq!(hunks.len(), 3, "{:?}", hunks.keys());

    // Only requested paths are extracted, relative to a nested lint root too.
    let nested = GitContext::require(&repo.path().join("docs")).expect("nested root");
    let below = nested
        .diff_hunks("base", &paths(&["naïve guide.md", "fresh.md"]))
        .expect("hunks");
    assert_eq!((below[&path("naïve guide.md")].len(), below.len()), (4, 2));
    let only = context(&repo)
        .diff_hunks("base", &paths(&["docs/fresh.md"]))
        .expect("hunks");
    assert_eq!(
        only.keys().map(RepoPath::as_str).collect::<Vec<_>>(),
        ["docs/fresh.md"]
    );
}

#[test]
fn text_hunks_equal_the_hunks_of_the_same_commits() {
    let section = |edited: &str| {
        let filler = "text\n".repeat(12);
        format!("# One\n{filler}{edited}\n{filler}## Two\n{filler}{edited}\n{filler}")
    };
    let changes = [
        ("docs/README.md", section("old"), section("new")),
        ("docs/new.md", String::new(), "one\ntwo".to_owned()),
        ("docs/gone.md", "one\n".to_owned(), String::new()),
        ("docs/no newline.md", "a\nb".to_owned(), "a\nb\n".to_owned()),
        ("docs/\"naïve\".md", "a\n".to_owned(), "b\n".to_owned()),
        ("docs/same.md", "a\n".to_owned(), "a\n".to_owned()),
        ("docs/data.bin", "a\0".to_owned(), "b\0".to_owned()),
    ];
    let mut headers = BTreeSet::new();
    for attributes in ["", "*.md diff=markdown\n", "README.md diff=markdown\n"] {
        let repo = TempTree::repo("git-text-hunks");
        repo.write(".gitattributes", attributes);
        for (path, old, _) in &changes {
            repo.write(path, old);
        }
        repo.commit_all("base");
        repo.git(&["tag", "base"]);
        for (path, _, new) in &changes {
            repo.write(path, new);
        }
        repo.commit_all("change");
        repo.git(&["config", "diff.noprefix", "true"]);
        repo.git(&["config", "diff.context", "0"]);
        repo.git(&["config", "color.ui", "always"]);

        let files = changes.each_ref().map(|(path, ..)| self::path(path));
        let mut committed = context(&repo).diff_hunks("base", &files).expect("hunks");
        let expected: Vec<Vec<Hunk>> = files
            .iter()
            .map(|path| committed.remove(path).unwrap_or_default())
            .collect();
        let pairs = changes.each_ref().map(|(path, old, new)| TextPair {
            name: path.rsplit('/').next().expect("file name"),
            old,
            new,
        });
        // A lint root below the top of the repository finds the same attributes.
        for root in [repo.path().to_path_buf(), repo.path().join("docs")] {
            assert_eq!(text_hunks(&root, &pairs).expect("hunks"), expected);
        }
        let counts: Vec<usize> = expected.iter().map(Vec::len).collect();
        assert_eq!(counts, [2, 1, 1, 1, 1, 0, 0]);
        headers.extend(expected[0][1].patch.lines().next().map(str::to_owned));
    }
    // The attribute decides the text after `@@`, so the comparison above covers it.
    assert_eq!(headers.len(), 2, "{headers:?}");
}

#[test]
fn text_hunks_need_no_repository_but_a_working_git() {
    let pair = |old, new| TextPair {
        name: "a.md",
        old,
        new,
    };
    let plain = TempTree::new("git-text-plain");
    let hunks = text_hunks(plain.path(), &[pair("a\n", "b\n"), pair("a\n", "a\n")]);
    let hunks = hunks.expect("hunks outside a repository");
    assert_eq!(hunks[0][0].patch, "@@ -1 +1 @@\n-a\n+b\n");
    assert_eq!(hunks[0][0].comparison, Comparison::Committed);
    assert_eq!(hunks[1], []);
    assert_eq!(text_hunks(plain.path(), &[]).expect("nothing"), [[]; 0]);

    // On Windows, `C:a.md` is refused the same way.
    for name in ["../a.md", "/a.md", "b/a.md", "a.md/", "..", ""] {
        let outside = TextPair {
            name,
            ..pair("a\n", "b\n")
        };
        let err = text_hunks(plain.path(), &[outside]).expect_err("not a file name");
        assert!(err.to_string().contains("not a plain file name"), "{err}");
    }
    #[cfg(windows)]
    {
        let drive = TextPair {
            name: "C:a.md",
            ..pair("a\n", "b\n")
        };
        assert!(text_hunks(plain.path(), &[drive]).is_err());
    }

    let broken = TempTree::repo("git-text-broken");
    broken.write(".git/config", "[broken\n");
    let err = text_hunks(broken.path(), &[pair("a\n", "b\n")]).expect_err("broken config");
    assert!(matches!(err, GitError::Failed { .. }), "{err}");
}

#[test]
fn a_private_directory_is_new_unreadable_to_others_and_removed_when_dropped() {
    let (dir, other) = (PrivateDir::create(), PrivateDir::create());
    let (dir, other) = (dir.expect("directory"), other.expect("directory"));
    assert_ne!(dir.0, other.0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&dir.0).expect("metadata").permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
    fs::create_dir(dir.0.join("a")).expect("subdirectory");
    fs::write(dir.0.join("a/file"), "text").expect("file");
    let path = dir.0.clone();
    drop(dir);
    assert!(!path.exists() && other.0.exists());
}

#[test]
fn malformed_patches_are_rejected() {
    let parse = |patch: &str| {
        let mut out = BTreeMap::new();
        diff::parse_patch(patch, Comparison::Committed, diff::changed_file, &mut out).map(|()| out)
    };
    let header = "diff --git a/a b.md b/a b.md\n--- a/a b.md\n+++ b/a b.md\n";
    let parsed = parse(&format!("{header}@@ -1,2 +1 @@ heading\n-x\n\n")).expect("blank context");
    assert_eq!(parsed[&path("a b.md")].len(), 1);

    for (patch, needle) in [
        (
            format!("{header}@@ -1,3 +1,3 @@\n x\n"),
            "shorter than its header",
        ),
        (
            format!("{header}@@ -1,x +1 @@\n"),
            "cannot read hunk header",
        ),
        (
            "@@ -1 +1 @@\n-a\n+b\n".to_owned(),
            "precedes the first file header",
        ),
        (
            "diff --git a/x.md b/y.md\n".to_owned(),
            "cannot read the path",
        ),
        (
            "diff --git \"a/x.md b/x.md\n".to_owned(),
            "cannot read the path",
        ),
        ("diff --cc x.md\n".to_owned(), "unmerged path"),
    ] {
        let err = parse(&patch).expect_err("malformed patch");
        assert!(err.contains(needle), "`{patch}` → {err}");
    }
}
