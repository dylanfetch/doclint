//! `[[rules.path_refs]]`: words of a command line, and remedies that name a
//! `prefix_roots` entry.

use super::{NONE, lint, memory_report, try_count, try_lint};
use crate::testutil::TempTree;

/// `line:column path` of every finding, for a tree with one document `docs/a.md`.
fn missing(tree: &TempTree, config: &str) -> Vec<String> {
    let findings = lint(tree, config).into_iter();
    let shown = findings.map(|line| {
        let rest = line.strip_prefix("paths docs/a.md:").expect("path finding");
        let (at, rest) = rest.split_once(" path_ref:").expect("path_ref identity");
        format!("{at} {}", rest.split(" => ").next().unwrap_or(rest))
    });
    shown.collect()
}

#[test]
fn command_words_are_checked_as_the_path_they_carry() {
    let tree = TempTree::new("rules-path-refs-commands");
    for file in [
        "configs/a.yaml",
        "scripts/real.sh",
        "bin/tool",
        "packages/app/main.rs",
        "scope/a.md",
    ] {
        tree.write(file, "");
    }
    tree.write(
        "docs/a.md",
        "Inline `--config=configs/no.yaml` is no path.\n\n\
         ```bash\n\
         run --config configs/no.yaml --config=configs/b.yaml --config=configs/a.yaml\n\
         run @scripts/real.sh --data=@scripts/real.sh:3 @app/main.rs @./bin/tool\n\
         run @scripts/gone.sh --data=@scripts/gone.json @app/gone.rs @./gone.json\n\
         add @scope/name @scope/name/sub @scope/name@1.2.3 @org/socket.io\n\
         run @scripts/bin/tool @./bin/gone --out=bin/gone @/tmp/body.json\n\
         ```\n",
    );
    let config = |keys: &str| {
        format!(
            "[[rules.path_refs]]\nid = 'paths'\nfenced_flags = ['bash']\n{keys}\n\
             [rules.path_refs.prefix_roots]\n'@app' = 'packages/app'\n"
        )
    };
    let files = [
        "4:14 configs/no.yaml",
        "4:39 configs/b.yaml",
        "6:6 scripts/gone.sh",
        "6:30 scripts/gone.json",
        "6:48 @app/gone.rs",
        "6:62 ./gone.json",
    ];
    assert_eq!(missing(&tree, &config("")), files);
    // An existing `scope/` makes no reference of the packages in that scope.
    let dirs = ["8:24 ./bin/gone", "8:41 bin/gone"];
    assert_eq!(
        missing(&tree, &config("check_dirs = true")),
        [&files[..], &dirs].concat()
    );
    // `ignore_paths` sees the path alone.
    let ignored = config("ignore_paths = ['scripts/gone.*', 'configs/b.yaml']");
    assert_eq!(missing(&tree, &ignored), [files[0], files[4], files[5]]);
    // A mapped directory that is missing hides nothing below an existing `scripts/`.
    let generated = config("") + "'scripts/gen' = 'generated/run'\n";
    tree.write("docs/a.md", "```bash\nrun @scripts/gen/x.json\n```\n");
    assert_eq!(missing(&tree, &generated), ["2:6 scripts/gen/x.json"]);
    // Nor does it below a `scripts/` that exists only beside the document.
    std::fs::remove_dir_all(tree.path().join("scripts")).expect("remove directory");
    tree.write("docs/scripts/real.sh", "");
    let beside = generated.replace("id = 'paths'", "id = 'paths'\ndoc_relative = true");
    assert_eq!(missing(&tree, &beside), ["2:6 scripts/gen/x.json"]);
    // A mapping for `org` makes no path of a package in that scope.
    tree.write("docs/a.md", "```bash\nadd @org/socket.io\n```\n");
    let mapped = config("") + "'org' = 'packages/app'\n";
    assert_eq!(missing(&tree, &mapped), NONE);
}

/// A `path_refs` rule that reads inline commands, then `keys`, with the shorthand `@app`.
fn inline(keys: &str) -> String {
    format!(
        "[[rules.path_refs]]\nid = 'paths'\ncheck_dirs = true\ninline_commands = true\n{keys}\n\
         [rules.path_refs.prefix_roots]\n'@app' = 'packages/app'\n"
    )
}

#[test]
fn inline_commands_are_checked_word_by_word_for_missing_files() {
    let tree = TempTree::new("rules-path-refs-inline-commands");
    for file in [
        "configs/a.yaml",
        "tools/run.py",
        "packages/app/main.rs",
        "org/a.md",
    ] {
        tree.write(file, "");
    }
    let defects = "Run `python tools/gone.py --config configs/a.yaml`, `run --config=configs/no.yaml`,\n\
         `--config=configs/b.yaml`, `run @app/gone.rs:3`, or ``  é ./tools/gone.sh ``.\n\
         A span may wrap: `python tools/run.py\n  tools/late.py`.\n\
         `echo \"see tools/quoted.py here\"`\n";
    let expected = [
        "1:13 tools/gone.py",
        "1:67 configs/no.yaml",
        "2:11 configs/b.yaml",
        "2:33 @app/gone.rs",
        "2:59 ./tools/gone.sh",
        "4:3 tools/late.py",
        "5:12 tools/quoted.py",
    ];
    tree.write("docs/a.md", defects);
    assert_eq!(missing(&tree, &inline("")), expected);
    let off = inline("").replace("inline_commands = true\n", "");
    assert_eq!(missing(&tree, &off), NONE);

    tree.write(
        "docs/a.md",
        "`python tools/run.py:3 --config=configs/a.yaml @app/main.rs @tools/run.py`\n\n\
         `run \"tools/gone.py\" 'tools/gone.py' --config=\"configs/no.yaml\"`\n\n\
         `echo \"see tools/gone.py#usage\" \"or tools/gone.py:12\"`\n\n\
         `cd ../other/x.py ./../x.py tools/../../x.py`\n\n\
         `ls tools/gone/ tools/gone ./gone @app/gone/ @app/gone`\n\n\
         `cp out/x.json ./out/x.json ./run.sh run.sh`\n\n\
         `~/Library/Application Support/tools/run.toml`\n\n\
         `KEY=configs/no.yaml run -f=configs/no.yaml`\n\n\
         `npm install @scope/name @scope/socket.io @scope/name@1.2.3`\n",
    );
    assert_eq!(missing(&tree, &inline("")), NONE);

    // Only a path that no shorthand maps may climb out unreported.
    tree.write("docs/a.md", "`python @app/../x.py ../x.py`\n");
    assert_eq!(missing(&tree, &inline("")), ["1:9 @app/../x.py"]);

    // A shorthand for `scope` makes no path of a package in that scope.
    tree.write("docs/a.md", "`npm install @scope/socket.io`\n");
    let scoped = inline("") + "'scope' = 'packages/app'\n";
    assert_eq!(missing(&tree, &scoped), NONE);
}

#[test]
fn inline_commands_leave_references_that_are_a_whole_span_alone() {
    let tree = TempTree::new("rules-path-refs-inline-whole");
    tree.write("src/lib.rs", "");
    tree.write(
        "docs/a.md",
        "`src/lib.rs` `src/gone.rs:12` `src/gone` `src/gone/` `./gone/x.rs` `gone/x.rs` `N/A`\n\
         `../../up.md` `@app/gone.rs` `@app/gone` `@src/gone.rs` [`docs/no.md`](no.md)\n",
    );
    let on = inline("");
    let off = on.replace("inline_commands = true\n", "");
    let findings = lint(&tree, &off);
    assert!(findings.len() > 8, "{findings:?}");
    assert_eq!(lint(&tree, &on), findings);
}

#[test]
fn an_inline_command_may_name_a_file_beside_its_document_under_doc_relative() {
    let tree = TempTree::new("rules-path-refs-inline-beside");
    tree.write("tools/run.py", "");
    tree.write("docs/tools/beside.py", "");
    tree.write("docs/own/x.py", "");
    tree.write(
        "docs/a.md",
        "`python tools/beside.py` `python ./own/x.py` `python own/gone.py`\n",
    );
    // From the lint root alone, `own/` is no directory.
    assert_eq!(missing(&tree, &inline("")), ["1:9 tools/beside.py"]);
    let relative = inline("doc_relative = true");
    assert_eq!(missing(&tree, &relative), ["1:54 own/gone.py"]);
}

const MAPPED: &str = "[[rules.path_refs]]\nid = 'paths'\ncheck_dirs = true\n";

/// The `prefix_roots` entry in the remedy for `written`, the only reference of
/// `docs/a.md`.
fn suggested(tree: &TempTree, written: &str, config: &str) -> Option<String> {
    tree.write("docs/a.md", format!("See `{written}`.\n"));
    let findings = lint(tree, config);
    let [finding] = findings.as_slice() else {
        panic!("one finding for `{written}`: {findings:?}");
    };
    assert!(
        finding.contains(&format!(" path_ref:{written} => ")),
        "{finding}"
    );
    let (_, entry) = finding.split_once("map it in `prefix_roots`: `")?;
    Some(entry.trim_end_matches('`').to_owned())
}

#[test]
fn a_missing_path_below_one_other_directory_names_the_entry_that_resolves_it() {
    let tree = TempTree::repo("rules-path-refs-mapping");
    // The data itself is not indexed; the directory is known by a file that is.
    tree.write(".gitignore", "/datasets/**/*.h5\n");
    for file in [
        "datasets/run/clean-v3/README.md",
        "datasets/run/clean-v3/train.h5",
        "datasets/run/clean-v3/raw/a.csv",
        "one/twice/x.csv",
        "two/twice/x.csv",
        "web/node_modules/dep/x.csv",
        "src/lib.rs",
        "legacy/src/old/x.rs",
        "legacy/empty/x.csv",
    ] {
        tree.write(file, "");
    }
    std::fs::create_dir(tree.path().join("empty")).expect("create empty directory");
    // `node_modules` is indexed here, and still never suggested.
    let config = format!("[settings]\nrespect_gitignore = true\nignore = ['.git/**']\n\n{MAPPED}");
    let clean = r#""clean-v3" = "datasets/run/clean-v3""#;
    for (written, entry) in [
        ("clean-v3/raw/a.csv", Some(clean)),
        ("clean-v3/train.h5", Some(clean)),
        ("clean-v3/raw/", Some(clean)),
        (
            "./clean-v3/raw/a.csv",
            Some(r#""./clean-v3" = "datasets/run/clean-v3""#),
        ),
        ("run/clean-v3/raw/a.csv", Some(r#""run" = "datasets/run""#)),
        // `src/` exists at the lint root, so only what is missing below it is mapped.
        ("src/old/x.rs", Some(r#""src/old" = "legacy/src/old""#)),
        // An empty directory exists there too, though the index does not hold it.
        ("empty/x.csv", None),
        ("twice/x.csv", None),
        ("dep/x.csv", None),
        // The directory is there, but not the file, or not as what the text spells.
        ("clean-v3/gone.csv", None),
        ("clean-v3/raw/a.csv/", None),
        // No plain prefix to map.
        ("clean-v3/../clean-v3/raw/a.csv", None),
        ("../clean-v3/raw/a.csv", None),
    ] {
        assert_eq!(
            suggested(&tree, written, &config).as_deref(),
            entry,
            "`{written}`"
        );
        // Pasted into the config, the entry resolves the reference.
        if let Some(entry) = entry {
            let mapped = format!("{config}[rules.path_refs.prefix_roots]\n{entry}\n");
            assert_eq!(lint(&tree, &mapped), NONE, "`{written}`");
        }
    }

    // A shorthand that leads nowhere is not mapped again, and a remedy of the rule wins.
    let shorthand = format!("{config}[rules.path_refs.prefix_roots]\n'clean-v3' = 'src'\n");
    assert_eq!(suggested(&tree, "clean-v3/raw/a.csv", &shorthand), None);
    let own = format!("{config}remedy = 'Ask the data team.'\n");
    assert_eq!(suggested(&tree, "clean-v3/raw/a.csv", &own), None);
}

#[test]
fn the_entry_joins_the_remedy_without_replacing_it() {
    let tree = TempTree::repo("rules-path-refs-mapping-remedy");
    tree.write(".gitignore", "/data/**/*.h5\n");
    tree.write("data/clean/train.h5", "");
    tree.write("data/clean/index.csv", "");
    tree.write("docs/a.md", "`clean/train.h5` `clean/index.csv`\n");
    assert_eq!(
        lint(&tree, MAPPED),
        [
            "paths docs/a.md:1:1 path_ref:clean/train.h5 => fix the reference path, or create \
             `clean/train.h5`, or map it in `prefix_roots`: `\"clean\" = \"data/clean\"`",
            "paths docs/a.md:1:18 path_ref:clean/index.csv => `index.csv` exists at \
             `data/clean/index.csv`; update the reference to point there, or map it in \
             `prefix_roots`: `\"clean\" = \"data/clean\"`",
        ]
    );
    // After a question the entry starts a sentence of its own.
    tree.write("other/trainz.h5", "");
    let findings = lint(&tree, MAPPED);
    assert!(
        findings[0].ends_with(
            "did you mean `other/trainz.h5`? Or map it in `prefix_roots`: `\"clean\" = \"data/clean\"`"
        ),
        "{findings:?}"
    );
}

/// A path that resolves beside another document must still do so with the entry added.
#[test]
fn a_prefix_that_names_something_beside_a_document_is_not_suggested() {
    let tree = TempTree::repo("rules-path-refs-mapping-beside");
    tree.write(".gitignore", "/two/src/\n");
    tree.write("one/src/old/x.rs", "");
    // Not indexed, but the label and the `doc_relative` reference find it on disk.
    tree.write("two/src/app.rs", "");
    tree.write("two/README.md", "[`src/app.rs`](src/app.rs)\n");
    let config = format!("[settings]\nrespect_gitignore = true\n\n{MAPPED}");
    for config in [config.clone(), format!("{config}doc_relative = true\n")] {
        assert_eq!(suggested(&tree, "src/old/x.rs", &config), None);
        // Nothing beside a document is called `old`.
        assert_eq!(
            suggested(&tree, "old/x.rs", &config).as_deref(),
            Some(r#""old" = "one/src/old""#)
        );
    }
    // The directory the entry names may lie beside a document itself.
    tree.write("one/README.md", "# One\n");
    std::fs::remove_dir_all(tree.path().join("two")).expect("remove directory");
    assert_eq!(
        suggested(&tree, "src/old/x.rs", &config).as_deref(),
        Some(r#""src" = "one/src""#)
    );
}

#[cfg(unix)]
#[test]
fn the_entry_is_valid_toml_for_a_directory_with_quotes() {
    let tree = TempTree::new("rules-path-refs-mapping-quotes");
    tree.write("run \"v3\"/data/x.csv", "");
    let entry = suggested(&tree, "data/x.csv", MAPPED).expect("an entry");
    let mapped = format!("{MAPPED}[rules.path_refs.prefix_roots]\n{entry}\n");
    assert_eq!(lint(&tree, &mapped), NONE, "{entry}");
}

#[test]
fn a_snapshot_names_the_entry_too() {
    let config = "[[rules.path_refs]]\nid = 'paths'\n";
    let report = memory_report(
        &[("a.md", "`guide/x.md`\n"), ("docs/guide/x.md", "# X\n")],
        config,
    );
    let remedies: Vec<&str> = report
        .findings()
        .iter()
        .map(crate::diagnostic::Finding::remedy)
        .collect();
    assert_eq!(remedies.len(), 1, "{remedies:?}");
    assert!(
        remedies[0].ends_with("`\"guide\" = \"docs/guide\"`"),
        "{remedies:?}"
    );
}

/// The findings, and how many references only `ignore_paths` kept from being reported.
fn counted(tree: &TempTree, config: &str) -> (Vec<String>, usize) {
    try_count(tree, config, None).expect("check")
}

/// A `path_refs` rule that exempts `glob`, then `keys`.
fn exempting(glob: &str, keys: &str) -> String {
    format!(
        "[[rules.path_refs]]\nid = 'paths'\ncheck_dirs = true\nignore_paths = ['{glob}']\n{keys}\n"
    )
}

#[test]
fn exempted_references_are_counted_when_the_rule_would_report_them() {
    let tree = TempTree::repo("rules-path-refs-exempted");
    tree.write(".gitignore", "/scripts/out/\n/scripts/cache\n");
    for file in ["scripts/real.sh", "scripts/cache", "docs/scripts/beside.sh"] {
        tree.write(file, "");
    }
    let all = exempting(
        "**",
        "fenced_flags = ['bash']\ninline_commands = true\ndoc_relative = true",
    );
    for (text, expected) in [
        ("`scripts/gone0.sh`", 1),
        ("`scripts/gone.sh:12` and `scripts/gone.sh`", 2),
        // A file spelled as a directory, from the root and beside the document.
        ("`scripts/real.sh/`", 1),
        ("`scripts/beside.sh/`", 1),
        ("`../../out/x.sh`", 1),
        (
            "```bash\nrun scripts/a.sh --in=scripts/b.sh @scripts/c.sh\n```",
            3,
        ),
        // What the rule would not report either.
        ("`scripts/real.sh` `scripts/` `scripts/beside.sh`", 0),
        ("`scripts/out/x.sh` `scripts/cache/`", 0),
        // Words of an inline command count like those of a fence.
        ("`run scripts/a.sh --in=scripts/b.sh scripts/real.sh`", 2),
        ("`run out/a.sh scripts/gone/ ../x.sh`", 0),
        ("`origin/main`", 0),
        ("[`scripts/gone.sh`](../scripts/gone.sh)", 0),
    ] {
        tree.write("docs/a.md", format!("{text}\n"));
        let (findings, exempted) = counted(&tree, &all);
        assert_eq!(exempted, expected, "{text}");
        // The same rule without the exemption reports exactly these.
        let bare = all.replace("ignore_paths = ['**']\n", "");
        let reported = lint(&tree, &bare).len() - findings.len();
        assert_eq!(reported, expected, "{text}");
    }

    tree.write("docs/a.md", "`scripts/gone.sh` `docs/gone.md`\n");
    let one = exempting("scripts/**", "");
    let (findings, exempted) = counted(&tree, &one);
    assert_eq!((findings.len(), exempted), (1, 1), "{findings:?}");
    // Each rule that would report the reference counts it.
    let two = format!("{one}{}", one.replace("'paths'", "'more'"));
    assert_eq!(counted(&tree, &two).1, 2);
}

#[test]
fn an_exempted_reference_under_an_inline_exception_is_not_counted() {
    let tree = TempTree::new("rules-path-refs-exempted-excused");
    let config = exempting("**", "");
    for written in ["scripts/gone.sh", "../out/x.sh"] {
        let write = |rule: &str| {
            tree.write("scripts/real.sh", "");
            let comment = format!("<!-- doclint-disable-next-line {rule} -- moved -->");
            tree.write("a.md", format!("{comment}\n`{written}`\n"));
        };
        write("paths");
        let (findings, exempted) = counted(&tree, &config);
        assert_eq!(exempted, 0, "`{written}`");
        // The exemption already hides the finding, so the exception stays unused.
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert!(findings[0].starts_with("EXC001 a.md:1:1 "), "{findings:?}");
        // An exception for another rule covers nothing here.
        write("LNK001");
        assert_eq!(counted(&tree, &config).1, 1, "`{written}`");
    }
}

#[test]
fn a_failed_git_query_leaves_only_the_lookups_uncounted() {
    // Git finds no repository behind the pointer.
    let lost = TempTree::new("rules-path-refs-exempted-lost-git");
    lost.write(".git", "gitdir: nowhere\n");
    // Git finds the repository, and then cannot classify any path.
    let corrupt = TempTree::repo("rules-path-refs-exempted-corrupt-index");
    corrupt.write(".git/index", "corrupt");
    let settings = "[settings]\nrespect_gitignore = false\n";
    let config = format!("{settings}{}", exempting("**", ""));
    for tree in [lost, corrupt] {
        tree.write("scripts/real.sh", "");
        tree.write("a.md", "`scripts/gone.sh` `../out/x.sh`\n");
        assert_eq!(counted(&tree, &config), (Vec::new(), 1));
        // The same failure still stops a run for a reference that is not exempt.
        let bare = config.replace("ignore_paths = ['**']\n", "");
        assert!(try_lint(&tree, &bare, None).is_err());
    }
}

#[cfg(unix)]
#[test]
fn an_exempted_path_that_cannot_be_read_is_not_counted() {
    let tree = TempTree::repo("rules-path-refs-exempted-unreadable");
    // A symbolic link to itself cannot be followed, whoever runs the test.
    std::os::unix::fs::symlink("loop", tree.path().join("loop")).expect("symlink");
    tree.write("scripts/real.sh", "");
    tree.write("a.md", "`loop/x.sh` `loop/x` `scripts/gone.sh`\n");
    let config = exempting("**", "");
    assert_eq!(counted(&tree, &config), (Vec::new(), 1));
    let bare = config.replace("ignore_paths = ['**']\n", "");
    assert!(try_lint(&tree, &bare, None).is_err());
}
