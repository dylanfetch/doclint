//! External consumers use only the crate root, including in portable builds.

use doclint::{
    CheckReport, Finding, MemoryCheckOptions, MemorySnapshot, OutputFormat, Position, SchemaView,
    Severity, Verdict, check_memory, schema,
};

fn snapshot(documents: &[(&str, &str)], assets: &[&str]) -> MemorySnapshot {
    MemorySnapshot {
        documents: documents
            .iter()
            .map(|&(path, text)| (path.to_owned(), text.to_owned()))
            .collect(),
        assets: assets.iter().map(|&path| path.to_owned()).collect(),
    }
}

fn options(config: &str) -> MemoryCheckOptions {
    MemoryCheckOptions {
        config_toml: config.to_owned(),
        baseline: None,
    }
}

fn codes(report: &CheckReport) -> Vec<&str> {
    report.findings().iter().map(Finding::code).collect()
}

#[test]
fn unchanged_source_tracks_heading_edits_deletion_and_restoration() {
    let mut tree = snapshot(
        &[
            ("index.md", "[Guide](guide.md#setup)"),
            ("guide.md", "# Setup"),
        ],
        &[],
    );
    let run = |tree: &MemorySnapshot| {
        check_memory(tree.clone(), &MemoryCheckOptions::default()).expect("check")
    };
    assert_eq!(run(&tree).verdict(), Verdict::Pass);
    tree.documents.insert("guide.md".into(), "# Install".into());
    let broken = run(&tree);
    assert_eq!(
        (broken.errors(), broken.warnings(), broken.baselined()),
        (1, 0, None)
    );
    assert_eq!(broken.verdict(), Verdict::Fail);
    let finding = &broken.findings()[0];
    assert_eq!((finding.code(), finding.file()), ("LNK002", "index.md"));
    assert_eq!(finding.severity(), Severity::Error);
    assert!(matches!(finding.position(), Position::At { .. }));
    assert_eq!(finding.identity(), "link:guide.md#setup");
    assert!(finding.message().contains("setup"));
    assert!(finding.remedy().contains("install"));
    assert!(broken.to_text(false).contains("LNK002"));
    tree.documents.remove("guide.md");
    assert_eq!(codes(&run(&tree)), ["LNK001"]);
    tree.documents.insert("./guide.md".into(), "# Setup".into());
    assert_eq!(run(&tree).verdict(), Verdict::Pass);
}

#[test]
fn direct_links_see_ignored_files_and_directories_but_discovery_does_not() {
    let config = r#"[settings]
include = ["index.md"]
ignore = ["hidden/**"]
link_fallback_extensions = [".md"]
[[rules.path_refs]]
id = "paths"
check_dirs = true
"#;
    let tree = snapshot(
        &[
            (
                "index.md",
                "![picture](img/icon.png) [dir](img/) [file](hidden/page.md#ok) [lazy](guide.mdx#wrong)\n\n[missing](old/page.md) [fallback](hidden/page) [[page]]\n\n`img/` `img/icon.png/` `old/page.md`",
            ),
            ("hidden/page.md", "# Ok\n[ignored](x)"),
            ("guide.mdx", "# Setup"),
        ],
        &["img/icon.png"],
    );
    let report = check_memory(tree, &options(config)).expect("check");
    let mut found = codes(&report);
    found.sort_unstable();
    assert_eq!(
        found,
        ["LNK001", "LNK001", "LNK002", "LNK004", "paths", "paths"]
    );
    assert!(
        report
            .findings()
            .iter()
            .all(|f| f.file() == "index.md" && !f.remedy().contains("hidden/page.md"))
    );
}

#[test]
fn nested_dependency_directories_are_ignored_by_default_but_stay_link_targets() {
    let dependency = "packages/a/node_modules/p/README.md";
    let index = format!("# Index\n\n[dependency]({dependency}#p)\n");
    let tree = snapshot(
        &[
            ("index.md", &index),
            (dependency, "# P\n\n[broken](gone.md)\n"),
        ],
        &[],
    );
    let report = check_memory(tree, &options("")).expect("check");
    assert_eq!(codes(&report), [""; 0]);
}

#[test]
fn validates_the_entire_tree_before_filtering() {
    use std::error::Error;

    for path in [
        "", ".", "/a", "C:\\a", "../x", "a\0b", "a/", "a\\", "a/.", "a/b/..",
    ] {
        let err = check_memory(snapshot(&[], &[path]), &options("")).expect_err(path);
        let msg = err.to_string();
        assert!(msg.contains("invalid snapshot"), "{path}: {msg}");
        assert!(msg.contains(path), "{path}: {msg}");
    }
    for path in ["/a", "C:\\a", "../x", "a\0b"] {
        let err = check_memory(snapshot(&[], &[path]), &options("")).expect_err(path);
        assert!(
            err.source().and_then(Error::source).is_some(),
            "{path} should retain RepoPathError source"
        );
    }
    for tree in [
        snapshot(&[("build/a", ""), ("build/./a", "")], &[]),
        snapshot(&[], &["b", "a/../b"]),
        snapshot(&[("a/b", "")], &["a\\b"]),
        snapshot(&[("a/b/c", "")], &["a"]),
        snapshot(&[("build/a", "")], &["build/a/b"]),
    ] {
        let error = check_memory(tree, &options("")).expect_err("tree conflict");
        assert!(error.to_string().contains("invalid snapshot"));
    }
    for config in [
        "[oops",
        "[[rules.semantic]]\nid='s'\nmode='linked_pair'\ntargets=['[']\ncriteria={true='x',false='y'}",
    ] {
        assert!(check_memory(MemorySnapshot::default(), &options(config)).is_err());
    }
}

#[test]
fn a_config_for_a_newer_release_is_an_error() {
    let config = options("[settings]\nmin_version = '999.0.0'\nnew_key = 1");
    let err = check_memory(snapshot(&[("a.md", "# A")], &[]), &config).expect_err("too new");
    let msg = err.to_string();
    assert!(
        msg.contains("this config needs doclint 999.0.0 or later"),
        "{msg}"
    );
}

#[test]
fn schema_is_available_without_native_features() {
    assert!(
        schema(SchemaView::Section("settings"), OutputFormat::Text)
            .expect("schema")
            .contains("baseline")
    );
    assert!(
        schema(SchemaView::Overview, OutputFormat::Json)
            .expect("schema")
            .contains("properties")
    );
    assert!(schema(SchemaView::Section("missing"), OutputFormat::Text).is_err());
}

#[test]
fn file_urls_stay_inside_the_snapshot() {
    for target in ["/data", "C:/data", "../data", "a/../../data"] {
        let config = format!("[settings.file_url_roots]\n'/unused' = '{target}'");
        let err =
            check_memory(MemorySnapshot::default(), &options(&config)).expect_err("external mount");
        assert!(err.to_string().contains("settings.file_url_roots"));
    }
    let config = r"[settings]
ignore_unmounted_file_urls = ['file://skip']
[settings.file_url_roots]
'/repo' = '.'
'/repo/sub' = 'docs'
'file://nas/share' = 'docs'
'C:/work' = '.'
";
    let tree = snapshot(
        &[
            (
                "index.md",
                "[local](file:///repo/sub/b.md#yes) [remote](file://nas/share/b.md#no) [drive](file:///C:/work/index.md) [ignored](file://skip/nothing) [absent](file:///repo/missing)",
            ),
            ("docs/b.md", "# Yes"),
        ],
        &[],
    );
    let report = check_memory(tree, &options(config)).expect("mounts");
    assert_eq!(codes(&report), ["LNK002", "LNK001"]);
    assert_eq!(report.skipped_links(), 1);
}

#[test]
fn a_tree_without_lint_targets_is_an_error() {
    let tree = snapshot(&[("a.md", "# A"), ("b.md", "# B")], &["c.md.png"]);
    let report = check_memory(tree.clone(), &options("")).expect("check");
    assert_eq!((report.files(), report.verdict()), (2, Verdict::Pass));
    for (include, expected) in [
        ("['dcs/*.md']", "matches `settings.include` (`dcs/*.md`)"),
        ("[]", "`settings.include` lists no glob"),
    ] {
        let config = options(&format!("[settings]\ninclude = {include}"));
        let err = check_memory(tree.clone(), &config).expect_err("nothing to lint");
        assert!(err.to_string().contains(expected), "{err}");
    }
}

#[test]
fn inline_exceptions_are_applied_and_counted() {
    let excuse = "<!-- doclint-disable-next-line LNK001 -- built later -->\n[a](gone.md)\n";
    let report = check_memory(snapshot(&[("a.md", excuse)], &[]), &options("")).expect("check");
    assert_eq!((report.excused(), report.verdict()), (1, Verdict::Pass));
}

#[test]
fn explicit_baseline_wins_and_suppresses_only_accepted_occurrences() {
    let mut opts = options("[settings]\nbaseline='build/accepted'");
    let mut tree = snapshot(&[("a.md", "[one](gone.md) [two](gone.md)")], &[]);
    assert!(check_memory(tree.clone(), &opts).is_err());
    opts.baseline = Some(String::new());
    let empty = check_memory(tree.clone(), &opts).expect("explicit empty");
    assert_eq!((empty.baselined(), empty.errors()), (Some(0), 2));
    opts.baseline = None;
    tree.documents.insert(
        "build/accepted".into(),
        "tone|a.md|semantic:doc:document\nLNK001|a.md|link:gone.md\n".into(),
    );
    let report = check_memory(tree.clone(), &opts).expect("mixed baseline");
    // No rule `tone` is configured, so its entry is stale.
    assert_eq!(
        (report.baselined(), report.stale(), report.errors()),
        (Some(1), 1, 1)
    );
    opts.baseline = Some("LNK001|a.md|link:gone.md\ninvalid".into());
    tree.assets.push("b.md".into());
    let err = check_memory(tree, &opts)
        .expect_err("baseline first")
        .to_string();
    assert!(err.contains("record 2"), "{err}");
    assert!(!err.contains("--write-baseline"), "{err}");
}

const CUSTOM: &str = r#"[settings]
include = ["index.md"]
[[rules.registry]]
id = "inventory"
index = "index.md"
source_glob = "img/*.png"
[[rules.vocabulary]]
id = "terms"
from_markdown = "terms.md"
[[rules.facts]]
id = "references"
forbid_target_frontmatter = { status = ["retired"] }
require_inbound_from = ["hubs/*.md"]
[[rules.pattern]]
id = "word"
pattern = "outdated"
[[rules.generated]]
id = "toc"
files = ["index.md"]
start_marker = "<!-- start -->"
end_marker = "<!-- end -->"
"#;

fn custom_tree() -> MemorySnapshot {
    snapshot(
        &[
            ("index.md", "outdated [old](page.md)"),
            ("page.md", "---\nstatus: retired\n---\n"),
            ("hubs/one.md", "[index](../index.md)"),
            ("terms.md", "**Current**: correct. _Avoid_: outdated"),
        ],
        &["img/b.png", "img/a.png"],
    )
}

#[test]
fn assets_cover_registry_sources_and_required_extras_must_have_text() {
    let mut tree = custom_tree();
    let check = |tree| check_memory(tree, &options(CUSTOM)).expect("rules");
    let report = check(tree.clone());
    let mut found = codes(&report);
    found.sort_unstable();
    assert_eq!(
        found,
        [
            "inventory",
            "inventory",
            "references",
            "terms",
            "toc",
            "word"
        ]
    );
    tree.assets.reverse();
    assert_eq!(
        check(tree.clone()).to_json(false).expect("reordered"),
        report.to_json(false).expect("report")
    );
    tree.documents.remove("hubs/one.md");
    assert_eq!(
        codes(&check(tree))
            .iter()
            .filter(|&&c| c == "references")
            .count(),
        2
    );

    for path in ["index.md", "terms.md", "page.md", "hubs/one.md"] {
        let mut tree = custom_tree();
        tree.documents.remove(path);
        tree.assets.push(path.into());
        let err = check_memory(tree, &options(CUSTOM)).expect_err("required text");
        assert!(err.to_string().contains(path), "{err}");
    }
    let err = check_memory(
        snapshot(&[("a.md", "[b](b.mdx#x)")], &["b.mdx"]),
        &options(""),
    )
    .expect_err("lazy target");
    assert!(err.to_string().contains("b.mdx"));
}

#[test]
fn registry_loading_and_emission_have_different_scopes() {
    let opts = options(
        "[settings]\ninclude=['guide.md']\n[[rules.registry]]\nid='list'\nindex='index.md'\nsource_glob='img/*'",
    );
    let mut tree = snapshot(&[("guide.md", "# Guide")], &["img/logo.png"]);
    let err = check_memory(tree.clone(), &opts).expect_err("required index");
    assert!(err.to_string().contains("index.md"));
    tree.documents.insert("index.md".into(), String::new());
    let report = check_memory(tree, &opts).expect("index outside include");
    assert_eq!(report.verdict(), Verdict::Pass);
}

#[test]
fn many_index_rules_report_per_index_and_fail_when_a_glob_matches_nothing() {
    let rules = "[settings]\nignore_rules = ['LNK']\n\
                 [[rules.registry]]\nid = 'sections'\nindex_glob = 'docs/**/index.md'\nsource_glob = '*.md'\n\
                 [[rules.registry]]\nid = 'packages'\nindex = 'pkg/README.md'\nsource_dir_glob = 'pkg/*'\n";
    let tree = snapshot(
        &[
            ("docs/a/index.md", "[gone](gone.md)"),
            ("docs/b/index.md", "[gone](gone.md)"),
            ("docs/b/page.md", ""),
            ("pkg/README.md", "[a](a)"),
        ],
        &["pkg/a/x.rs", "pkg/b/src/x.rs"],
    );
    let mut opts = options(rules);
    let report = check_memory(tree.clone(), &opts).expect("check");
    let records: Vec<String> = report
        .findings()
        .iter()
        .map(|finding| {
            format!(
                "{}|{}|{}",
                finding.code(),
                finding.file(),
                finding.identity()
            )
        })
        .collect();
    // The same entry on two indexes is two records.
    assert_eq!(
        records,
        [
            "sections|docs/a/index.md|registry:gone.md",
            "sections|docs/b/index.md|registry:docs/b/page.md",
            "sections|docs/b/index.md|registry:gone.md",
            "packages|pkg/README.md|registry:pkg/b",
        ]
    );
    let messages: Vec<&str> = report.findings().iter().map(Finding::message).collect();
    assert_eq!(
        messages[1],
        "`docs/b/page.md` matches `docs/b/*.md` but this index does not link to it"
    );
    opts.baseline = Some(records[1..].join("\n") + "\n");
    let report = check_memory(tree.clone(), &opts).expect("baseline");
    assert_eq!(report.findings()[0].file(), "docs/a/index.md");
    assert_eq!((report.errors(), report.baselined()), (1, Some(3)));

    for (from, to, key) in [
        ("docs/**/index.md", "guides/**/index.md", "index_glob"),
        ("'*.md'", "'docs/**/*.md'", "source_glob"),
    ] {
        let err = check_memory(tree.clone(), &options(&rules.replace(from, to)))
            .expect_err("nothing matches");
        assert!(
            err.to_string().contains(&format!("(`sections`).{key}")),
            "{err}"
        );
    }
}

#[cfg(feature = "native")]
#[test]
fn native_non_git_and_memory_reports_are_identical() {
    use doclint::{BaselineAction, CheckMode, CheckOptions, Tier3Flags, run};
    use std::fs;
    let root = std::env::temp_dir().join(format!("doclint-parity-{}", std::process::id()));
    fs::create_dir(&root).expect("new tree");
    let tree = custom_tree();
    let config = format!(
        "{CUSTOM}[[rules.registry]]\nid = 'dirs'\nindex = 'terms.md'\nsource_dir_glob = '*'\n\
         [[rules.registry]]\nid = 'hubs'\nindex_glob = 'h*/*.md'\nsource_glob = '*.md'\n"
    );
    fs::write(root.join(doclint::CONFIG_FILE_NAME), &config).expect("config");
    for (path, bytes) in tree
        .documents
        .iter()
        .map(|(p, t)| (p, t.as_bytes()))
        .chain(tree.assets.iter().map(|p| (p, &[0xff][..])))
    {
        let path = root.join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("directory");
        fs::write(path, bytes).expect("fixture");
    }
    let native = run(&CheckOptions {
        root: root.clone(),
        config: None,
        files: vec![],
        diff_base: None,
        format: OutputFormat::Json,
        mode: CheckMode::Lint {
            summary: false,
            deny_warnings: false,
            baseline: BaselineAction::None,
        },
        tier3: Tier3Flags::default(),
    })
    .expect("disk");
    let memory = check_memory(tree, &options(&config)).expect("memory");
    assert_eq!(native.stdout, memory.to_json(false).expect("JSON") + "\n");
    assert!(
        doclint::rules_text(&root, None)
            .expect("text")
            .contains("inventory")
    );
    assert!(
        doclint::rules_json(&root, None)
            .expect("json")
            .contains("inventory")
    );
    fs::remove_dir_all(root).expect("clean up");
}

#[cfg(all(unix, feature = "native"))]
#[test]
fn memory_never_reads_the_working_directory_or_asks_git() {
    use std::{env, fs, os::unix::fs::PermissionsExt, path::Path, process::Command};
    if env::var_os("DOCLINT_SNAPSHOT_CHILD").is_some() {
        let opts = options("[settings]\nrespect_gitignore=true\n[[rules.path_refs]]\nid='paths'");
        let tree = snapshot(&[("index.md", "[a](old/a.rs) `old/a.rs`")], &["new/a.rs"]);
        let report = check_memory(tree, &opts).expect("no Git or disk");
        assert_eq!(codes(&report), ["LNK001", "paths"]);
        assert!(
            report
                .findings()
                .iter()
                .all(|f| f.remedy().contains("new/a.rs"))
        );
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("snapshot-isolation");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("old")).expect("directory");
    fs::write(dir.join("old/a.rs"), "").expect("disk decoy");
    fs::write(dir.join("doclint.toml"), "[invalid").expect("config decoy");
    fs::write(dir.join("git"), "#!/bin/sh\n: >git-called\nexit 1\n").expect("Git shim");
    fs::set_permissions(dir.join("git"), fs::Permissions::from_mode(0o755)).expect("executable");
    let result = Command::new(env::current_exe().expect("test binary"))
        .args([
            "--exact",
            "memory_never_reads_the_working_directory_or_asks_git",
        ])
        .current_dir(&dir)
        .env("PATH", &dir)
        .env("DOCLINT_SNAPSHOT_CHILD", "1")
        .output()
        .expect("child");
    assert!(!dir.join("git-called").exists());
    assert!(
        result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
        "{result:?}"
    );
}
