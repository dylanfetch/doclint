//! Seeded-failure and clean-document tests for every built-in rule and custom rule family.
//!
//! Each test lints a throwaway tree through the same pipeline as `doclint check` and
//! compares every finding as one line: `CODE location identity => remedy`.

mod exceptions;
mod new_text;
mod path_refs;

use crate::config::{CompiledPolicy, CustomRule, Severity};
use crate::diagnostic::RepoPath;
use crate::testutil::TempTree;
use crate::workspace::{
    LinkOutcome, LoadedDocs, PathIndex, RepoTarget, Selection, SelectionRequest, WorkspaceError,
};
use crate::{CheckError, CheckReport, MemoryCheckOptions, MemorySnapshot, check_memory};

mod registry_scopes;

fn try_lint(
    tree: &TempTree,
    config: &str,
    diff_base: Option<&str>,
) -> Result<Vec<String>, CheckError> {
    try_count(tree, config, diff_base).map(|(findings, _)| findings)
}

/// The findings, and how many references only `ignore_paths` kept from being reported.
fn try_count(
    tree: &TempTree,
    config: &str,
    diff_base: Option<&str>,
) -> Result<(Vec<String>, usize), CheckError> {
    let policy = CompiledPolicy::compile(config, tree.path()).expect("valid config");
    let request = SelectionRequest {
        files: &[],
        diff_base,
    };
    let selection = Selection::select(tree.path(), &policy, request)?;
    let collected = crate::native::collect_findings(
        tree.path(),
        &policy,
        selection,
        #[cfg(feature = "semantic")]
        None,
    )?;
    let line = |finding: &crate::diagnostic::Finding| {
        // A built-in reports its registry severity; a custom rule the severity its header
        // declares, which is `error` unless a test says otherwise.
        let expected = match finding.code.as_builtin() {
            Some(rule) => rule.spec().default_severity,
            None => custom_severity(&policy, finding.code.as_str()),
        };
        assert_eq!(finding.severity, expected, "{}", finding.code);
        assert!(!finding.message.is_empty() && !finding.message.contains('\n'));
        let (code, location, identity) =
            (&finding.code, finding.location_display(), &finding.identity);
        format!("{code} {location} {identity} => {}", finding.remedy)
    };
    let findings = collected.findings.iter().map(line).collect();
    Ok((findings, collected.exempted_paths))
}

fn custom_severity(policy: &CompiledPolicy, id: &str) -> Severity {
    let mut headers = policy.custom_rules.iter().map(CustomRule::header);
    let header = headers.find(|header| header.id.as_str() == id);
    header.expect("finding of a configured rule").severity
}

fn lint(tree: &TempTree, config: &str) -> Vec<String> {
    try_lint(tree, config, None).expect("lint")
}

/// Report of an in-memory check of `documents`.
fn memory_report(documents: &[(&str, &str)], config: &str) -> CheckReport {
    let documents = documents.iter();
    let tree = MemorySnapshot {
        documents: documents
            .map(|&(path, text)| (path.to_owned(), text.to_owned()))
            .collect(),
        assets: Vec::new(),
    };
    let options = MemoryCheckOptions {
        config_toml: config.to_owned(),
    };
    check_memory(tree, &options).expect("check")
}

const NONE: [&str; 0] = [];

#[test]
fn structure_rules_flag_ids_ghosts_html_h1s_and_unclosed_fences() {
    let reserved = "[settings]\nreserved_heading_ids = ['search']\n";
    let all = format!("{reserved}select = ['ALL']\n");
    let tree = TempTree::new("rules-structure");
    tree.write(
        "seeded.md",
        "# Top {#dup}\n\n## Again {#dup}\n\n## Search\n\n###\n\n<details>\n\nx\n\n</details>\n\n~~~sh\nnever closed\n```\n",
    );
    assert_eq!(
        lint(&tree, &all),
        [
            "STR004 seeded.md:1:1 heading:Top => demote it to `## Top`",
            "STR001 seeded.md:3:1 heading:dup => give this heading an ID other than `dup`",
            "STR001 seeded.md:5:1 heading:search => rename the heading, or give it another ID such as `{#search-section}`",
            "STR002 seeded.md:7:1 heading:### => add the heading text, or delete the empty heading line",
            "STR003 seeded.md:9:1 match:<details> => write it as Markdown, or remove the HTML",
            "STR003 seeded.md:13:1 match:</details> => write it as Markdown, or remove the HTML",
            "STR005 seeded.md:15:1 doc => add a closing ~~~ line where the code ends",
        ]
    );
    // `STR003` and `STR004` are opt-in: without `select` they stay silent.
    let default: Vec<String> = lint(&tree, reserved);
    let codes: Vec<&str> = default.iter().map(|line| &line[..6]).collect();
    assert_eq!(codes, ["STR001", "STR001", "STR002", "STR005"]);

    // Custom/generated heading-ID collisions are caught in both orders.
    tree.write(
        "seeded.md",
        "## Intro\n\n## Other {#intro}\n\n## Custom {#alpha}\n\n## Alpha\n",
    );
    assert_eq!(
        lint(&tree, reserved),
        [
            "STR001 seeded.md:3:1 heading:intro => give this heading an ID other than `intro`",
            "STR001 seeded.md:7:1 heading:alpha => rename this heading or change `{#alpha}` on line 5 so their IDs differ",
        ]
    );

    // A container-ended fence (e.g., inside a blockquote) stops with its container and is
    // not an EOF STR005 defect; a later fence that reaches EOF still triggers STR005.
    tree.write("seeded.md", "> ```\n> quoted\n\n## After\n\n[ok](#after)\n");
    assert_eq!(lint(&tree, reserved), NONE);
    tree.write(
        "seeded.md",
        "> ```\n> quoted\n\n## After\n\n```\n## Swallowed\n",
    );
    assert_eq!(
        lint(&tree, reserved),
        ["STR005 seeded.md:6:1 doc => add a closing ``` line where the code ends"]
    );

    // Headings, IDs, and HTML inside code are text; repeated titles get distinct slugs,
    // explicit self-matching IDs do not collide, and template braces are no ID marker.
    tree.write(
        "seeded.md",
        "## Top {#one}\n\n## Again {#two}\n\n## Self {#self}\n\n## Search results\n\n## Top\n\n## {{title}} {like this}\n\nInline `<br>` and `{#one}`.\n\n```html\n# Search {#one}\n<div>\n```\n",
    );
    assert_eq!(lint(&tree, &all), NONE);
}

/// Tree whose `docs/` are lint targets and whose `ref/` documents are context only.
fn link_tree(name: &str) -> TempTree {
    let tree = TempTree::new(name);
    tree.write(
        "ref/guide.md",
        "# Guide\n\n## Install\n\n### Linux\n\n## Usage: Advanced\n\n<a id=\"legacy\"></a>\n\nText ^para-1\n",
    );
    tree.write("ref/spec notes.md", "plain text\n");
    tree.write("ref/broken.md", "## Before\n\n```\n## After\n");
    tree.write("ref/quoted.md", "> ```\n> quoted\n\n## After\n");
    tree.write("img/logo.png", [0x89, b'P', b'N', b'G']);
    tree
}

const DOCS_ONLY: &str = "[settings]\ninclude = ['docs/**']\n";

#[test]
fn published_links_check_anchors_only_after_finding_a_source() {
    let tree = TempTree::new("published-anchors");
    tree.write("about.md", "## Career\n");
    tree.write("guide/index.md", "## Start\n");
    tree.write("changelog/0.4.0.md", "## Release\n");
    tree.write("archive/v1.2.md", "## Notes\n");
    tree.write(
        "index.md",
        "\
[clean](/about#career)
[html](/about.html#career)
[source](/about.md#career)
[missing](/about.md#missing)
",
    );
    let exact = "[settings]\nroot_link_base = '.'\nslugger = 'toc'\ninclude = ['index.md']\n";
    let base = lint(&tree, exact);
    assert_eq!(base.len(), 3);
    assert!(base[0].starts_with("LNK001 index.md:1:1 link:/about#career "));
    assert!(base[1].starts_with("LNK001 index.md:2:1 link:/about.html#career "));
    assert!(base[2].starts_with("LNK002 index.md:4:1 link:/about.md#missing "));
    let config = format!(
        "{exact}link_fallback_extensions = ['.md', '.mdx']\n\
        link_extension_aliases = {{ '.html' = ['.md', '.mdx'] }}\nlink_index_files = ['index.md']"
    );
    assert_eq!(lint(&tree, &config), base[2..]);
    tree.write(
        "index.md",
        "\
[clean](/about#caree)
[html](/about.html?ref=1#caree)
[index](/guide/#star)
[ok](/guide#start)
[ver ok](/changelog/0.4.0#release)
[ver bad frag](/changelog/0.4.0#releas)
[ver moved](/rel/v1.2)
[ver typo](/changelog/0.4.1)
[typo](/aboout.html)
[clean typo](/topics)
[code miss](/topic.rs)
![image](/about.html)
",
    );
    tree.write("about.rs", "");
    tree.write("topic.mdx", "");
    tree.write("topics.toml", "");
    assert_eq!(
        lint(&tree, &config),
        [
            "LNK002 index.md:1:1 link:/about#caree => did you mean `#career`?",
            "LNK002 index.md:2:1 link:/about.html?ref=1#caree => did you mean `#career`?",
            "LNK002 index.md:3:1 link:/guide/#star => did you mean `#start`?",
            "LNK002 index.md:6:1 link:/changelog/0.4.0#releas => did you mean `#release`?",
            "LNK001 index.md:7:1 link:/rel/v1.2 => did you mean `archive/v1.2.md`?",
            "LNK001 index.md:8:1 link:/changelog/0.4.1 => did you mean `changelog/0.4.0.md`?",
            "LNK001 index.md:9:1 link:/aboout.html => did you mean `about.md`?",
            "LNK001 index.md:10:1 link:/topics => did you mean `topic.mdx`?",
            "LNK001 index.md:11:1 link:/topic.rs => fix the link path, or create `topic.rs`",
            "LNK001 index.md:12:1 link:/about.html => fix the link path, or create `about.html`",
        ]
    );
}

#[test]
fn generated_outputs_only_exempt_absent_targets() {
    let tree = TempTree::new("generated-targets");
    let config = "[settings]\nextend_ignore = ['out/**']\ngenerated_targets = ['out/*.md', 'out/*.png']\nfile_url_roots = { '/repo' = '.' }";
    tree.write(
        "a.md",
        "\
[page](out/page.md#start)
[missing](out/page.md#star)
[mount](file:///repo/out/page.md#star)
![image](out/image.png)
[undeclared](manual.txt)
",
    );
    let undeclared = "LNK001 a.md:5:1 link:manual.txt => fix the link path, or create `manual.txt`";
    assert_eq!(lint(&tree, config), [undeclared]);
    tree.write("out/page.md", "## Start\n");
    tree.write("out/image.png", [0xff]);
    assert_eq!(
        lint(&tree, config),
        [
            "LNK002 a.md:2:1 link:out/page.md#star => did you mean `#start`?",
            "LNK002 a.md:3:1 link:file%3A///repo/out/page.md#star => did you mean `#start`?",
            undeclared,
        ]
    );
}

#[test]
fn git_ignore_is_an_optional_link_hint_and_a_path_reference_exemption() {
    let tree = TempTree::repo("link-hints");
    tree.write(".gitignore", "docs/api/\noutput/\n");
    tree.write("elsewhere/page.md", "");
    tree.write(
        "docs/a.md",
        "\
[dir](api/?v=1)
[file](api)
[missing](../output/page.md)
[again](/output/page.md)
![image](../output/image.png)
[mount](file:///repo/docs/api%2F)
`output/page.md` `docs/error.txt`
",
    );
    let config = |respect| {
        format!(
            "[settings]\nrespect_gitignore = {respect}\nfile_url_roots = {{ '/repo' = '.' }}\n{PATH_REFS}"
        )
    };
    let results = lint(&tree, &config(false));
    assert_eq!(results, lint(&tree, &config(true)));
    assert_eq!(results.len(), 7, "{results:?}");
    for i in [0, 2, 3, 4, 5] {
        assert!(results[i].contains("Git ignores this path. It may be generated at build time."));
        assert!(results[i].contains("settings.generated_targets"));
        assert!(!results[i].contains("elsewhere"));
    }
    assert!(!results[1].contains("Git ignores"));
    assert!(results[6].contains("path_ref:docs/error.txt"));
}

#[test]
fn missing_links_survive_non_repo_and_failed_git_discovery() {
    let tree = TempTree::new("link-no-git");
    tree.write(".gitignore", "out/\n");
    tree.write("docs/a.md", "[gone](/out/page.md)\n`out/page.md`\n");
    tree.write("other/page.md", "");
    let expected = ["LNK001 docs/a.md:1:1 link:/out/page.md => did you mean `other/page.md`?"];
    assert_eq!(lint(&tree, ""), expected);
    tree.write(".git", "gitdir: ./no-such-git-dir\n");
    assert_eq!(lint(&tree, ""), expected);
    assert!(matches!(
        try_lint(&tree, PATH_REFS, None),
        Err(CheckError(crate::CheckFailure::Workspace(
            WorkspaceError::Git(_)
        )))
    ));
}

#[test]
fn link_rules_flag_missing_targets_broken_anchors_and_absolute_paths() {
    let tree = link_tree("rules-links");
    tree.write(
        "docs/a.md",
        "[typo](../ref/gudie.md)\n\
         ![moved](logo.png)\n\
         [none](zzz.md)\n\
         [self](#nope)\n\
         [near](../ref/guide.md#instal)\n\
         [far](../ref/guide.md#zzz)\n\
         [fenced](../ref/broken.md#after)\n\
         [quoted](../ref/quoted.md#missing)\n\
         [empty](<../ref/spec notes.md#x>)\n\
         [abs](C:\\notes\\a.md)\n\
         [up](../../outside.md)\n\
         [nul](bad%00.md)\n\
         [app](App://Open/Guide.md?tab=1#Top)\n\
         ![ui](ui://panel/logo.png)\n",
    );
    let seeded = lint(&tree, DOCS_ONLY);
    assert_eq!(
        seeded,
        [
            "LNK001 docs/a.md:1:1 link:../ref/gudie.md => did you mean `ref/guide.md`?",
            "LNK001 docs/a.md:2:1 link:logo.png => did you mean `img/logo.png`?",
            "LNK001 docs/a.md:3:1 link:zzz.md => fix the link path, or create `docs/zzz.md`",
            "LNK002 docs/a.md:4:1 link:#nope => this document declares no anchors; link to the file itself, or add the anchor",
            "LNK002 docs/a.md:5:1 link:../ref/guide.md#instal => did you mean `#install`?",
            "LNK002 docs/a.md:6:1 link:../ref/guide.md#zzz => use one of the 5 anchor(s) `ref/guide.md` declares, such as `#guide`, `#install`, `#linux`",
            "LNK002 docs/a.md:7:1 link:../ref/broken.md#after => use one of the 1 anchor(s) `ref/broken.md` declares, such as `#before` (the code fence opened on line 3 of `ref/broken.md` is never closed and hides everything after it)",
            "LNK002 docs/a.md:8:1 link:../ref/quoted.md#missing => use one of the 1 anchor(s) `ref/quoted.md` declares, such as `#after`",
            "LNK002 docs/a.md:9:1 link:../ref/spec notes.md#x => `ref/spec notes.md` declares no anchors; link to the file itself, or add the anchor",
            "LNK003 docs/a.md:10:1 link:C%3A\\notes\\a.md => use a relative link, or map the directory in `settings.file_url_roots` and link with a `file:` URL below it",
            "LNK001 docs/a.md:11:1 link:../../outside.md => link to a file inside the lint root",
            "LNK001 docs/a.md:12:1 link:bad%2500.md => fix or remove the percent-escapes",
            // The identity and the remedy keep the URL and its scheme as written: no
            // collapsed `App:/Open` path and no file-name guess.
            "LNK001 docs/a.md:13:1 link:App%3A//Open/Guide.md?tab=1#Top => correct the scheme, or add `app` to `settings.extend_external_schemes`",
            "LNK001 docs/a.md:14:1 link:ui%3A//panel/logo.png => correct the scheme, or add `ui` to `settings.extend_external_schemes`",
        ]
    );
    // Declaring the schemes clears exactly those two findings.
    let declared = format!("{DOCS_ONLY}extend_external_schemes = ['app', 'ui']\n");
    assert_eq!(lint(&tree, &declared), seeded[..12]);

    // Resolved targets, directories, assets with fragments, external URLs, and code.
    tree.write(
        "docs/a.md",
        "## Here\n\n[self](#here) [doc](../ref/guide.md#install) [html](../ref/guide.md#legacy)\n\
         [dir](../ref/) [root](/ref/guide.md) ![asset](../img/logo.png#frag)\n\
         [web](https://example.com/zzz.md#x) <mailto:a@example.com> `[code](zzz.md)`\n\
         <app://autolink> `[code](app://zzz)`\n\n\
         ```\n[fenced](zzz.md#nope) [fenced](app://zzz)\n```\n",
    );
    assert_eq!(lint(&tree, DOCS_ONLY), NONE);
}

#[test]
fn opt_in_link_rules_flag_root_relative_and_scheme_relative_links() {
    let tree = link_tree("rules-link-spelling");
    tree.write("a.md", "[root](/)\n");
    let seeded = "[file](/ref/guide.md#install)\n\
         ![image](/img/logo.png)\n\
         [dir](/ref/)\n\
         [root](/)\n\
         [gone](/etc/passwd)\n\
         [web](//example.com/foo)\n\
         [share](//server/share/file.md)\n\
         ![image](//example.com/a.png)\n\
         [reference][x]\n\n\
         [x]: //host/y\n";
    tree.write("docs/sub/a.md", seeded);
    let config =
        |rest: &str| format!("[settings]\ninclude = ['a.md', 'docs/**', 'site/docs/**']\n{rest}");
    let relative = "use the path relative to this document:";
    let scheme = "write `https://...` for a website, or a `file://host/share` URL below a `settings.file_url_roots` prefix for a network share";
    let gone =
        "LNK001 docs/sub/a.md:5:1 link:/etc/passwd => fix the link path, or create `etc/passwd`";
    let on = config("select = ['LNK']\n");
    assert_eq!(
        lint(&tree, &on),
        [
            format!("LNK005 a.md:1:1 link:/ => {relative} `./`"),
            format!(
                "LNK005 docs/sub/a.md:1:1 link:/ref/guide.md#install => {relative} `../../ref/guide.md#install`"
            ),
            format!(
                "LNK005 docs/sub/a.md:2:1 link:/img/logo.png => {relative} `../../img/logo.png`"
            ),
            format!("LNK005 docs/sub/a.md:3:1 link:/ref/ => {relative} `../../ref/`"),
            format!("LNK005 docs/sub/a.md:4:1 link:/ => {relative} `../../`"),
            // The missing target and the spelling are separate problems.
            gone.to_owned(),
            "LNK005 docs/sub/a.md:5:1 link:/etc/passwd => use a path relative to this document"
                .to_owned(),
            format!("LNK006 docs/sub/a.md:6:1 link://example.com/foo => {scheme}"),
            format!("LNK006 docs/sub/a.md:7:1 link://server/share/file.md => {scheme}"),
            format!("LNK006 docs/sub/a.md:8:1 link://example.com/a.png => {scheme}"),
            format!("LNK006 docs/sub/a.md:9:1 link://host/y => {scheme}"),
        ]
    );
    // Without `select` only the missing target is reported.
    assert_eq!(lint(&tree, &config("")), [gone]);

    // A kind whose site resolves `/path` can leave `LNK005` off; other documents keep it.
    let kind = "[[kinds]]\nname = 'site'\nfiles = ['docs/**']\nignore_rules = ['LNK005']\n";
    let findings = lint(&tree, &format!("{on}{kind}"));
    let codes: Vec<&str> = findings.iter().map(|line| &line[..6]).collect();
    assert_eq!(
        codes,
        ["LNK005", "LNK001", "LNK006", "LNK006", "LNK006", "LNK006"]
    );
    assert!(findings[0].starts_with("LNK005 a.md"));

    // The remedy starts from the resolved target, which is below `root_link_base`.
    tree.write("a.md", "");
    tree.write("docs/sub/a.md", "");
    tree.write("site/top.md", "");
    tree.write("site/docs/a.md", "[top](/top.md) [base](/)\n");
    assert_eq!(
        lint(
            &tree,
            &config("select = ['LNK']\nroot_link_base = 'site'\n")
        ),
        [
            format!("LNK005 site/docs/a.md:1:1 link:/top.md => {relative} `../top.md`"),
            format!("LNK005 site/docs/a.md:1:16 link:/ => {relative} `../../site/`"),
        ]
    );

    tree.write("site/docs/a.md", "");
    tree.write(
        "docs/sub/a.md",
        "## Here\n\n[self](#here) [doc](../../ref/guide.md) ![image](../../img/logo.png)\n\
         [web](https://example.com//x) [mail](mailto:a@example.com) [file](file:///repo/ref/guide.md)\n\
         `[code](/ref/guide.md)` `[code](//example.com)`\n\n\
         ```\n[fenced](/ref/guide.md) [fenced](//example.com)\n```\n",
    );
    let mounted = format!("{on}[settings.file_url_roots]\n'/repo' = '.'\n");
    assert_eq!(lint(&tree, &mounted), NONE);
}

/// Target and fragment of every repository link in the document at `source`.
fn repo_links(tree: &TempTree, config: &str, source: &str) -> Vec<(RepoTarget, Option<String>)> {
    let policy = CompiledPolicy::compile(config, tree.path()).expect("valid config");
    let request = SelectionRequest {
        files: &[],
        diff_base: None,
    };
    let selection = Selection::select(tree.path(), &policy, request).expect("selection");
    let index = PathIndex::new(
        tree.path(),
        selection.inventory.clone(),
        selection.unresolved.clone(),
    );
    let docs = LoadedDocs::load(&selection, &index, &policy).expect("load");
    let source = RepoPath::parse(source).expect("valid repo path");
    let links = &docs.get(&source).expect("loaded document").links;
    let place = |outcome: &LinkOutcome| match outcome {
        LinkOutcome::Repo {
            target, fragment, ..
        } => (target.clone(), fragment.clone()),
        other => panic!("not a repository link: {other:?}"),
    };
    links.iter().map(|link| place(&link.outcome)).collect()
}

#[test]
fn root_relative_remedies_resolve_to_the_same_target_and_anchor() {
    let tree = TempTree::new("rules-link-remedy");
    for file in [
        "docs/Guide#FAQ.md",
        "docs/a b (1).md",
        "docs/100%25 `x`|[y].md",
        "docs/what?&copy;.md",
        "docs/mailto:x.md",
        "docs/C:/x.md",
        "docs/café.md",
        "docs/gen.md",
    ] {
        tree.write(file, "## Set up {#setup}\n\n## Paren {#p(1)}\n");
    }
    let config = "[settings]\nselect = ['LNK']\ninclude = ['docs/index.md']\n\
                  link_fallback_extensions = ['.md']\ngenerated_targets = ['docs/gen']\n";
    let seeded = [
        ("/docs/Guide%23FAQ.md#setup", "Guide%23FAQ.md#setup"),
        (
            "</docs/a b (1).md?v=1 2#p(1)>",
            "a%20b%20%281%29.md?v=1%202#p%281%29",
        ),
        (
            "</docs/100%2525 `x`|[y].md#set%75p>",
            "100%2525%20%60x%60%7C%5By%5D.md#set%75p",
        ),
        ("/docs/what%3F%26copy;.md", "what%3F%26copy;.md"),
        ("/docs/mailto:x.md", "./mailto:x.md"),
        ("/docs/C:/x.md", "./C:/x.md"),
        ("/docs/café.md#setup", "café.md#setup"),
        // Without the slash this would fall back to `gen.md`.
        ("/docs/gen/", "gen/"),
        ("/docs/?q#x", "../docs/?q#x"),
        ("/#x", "../#x"),
    ];
    let links = |destinations: &mut dyn Iterator<Item = &str>| -> String {
        let lines: Vec<String> = destinations.map(|to| format!("[x]({to})")).collect();
        lines.join("\n")
    };
    tree.write(
        "docs/index.md",
        links(&mut seeded.iter().map(|(written, _)| *written)),
    );
    let findings = lint(&tree, config);
    let suggested: Vec<&str> = findings
        .iter()
        .map(|line| line.rsplit('`').nth(1).expect("a suggested destination"))
        .collect();
    assert_eq!(suggested, seeded.map(|(_, expected)| expected));

    let original = repo_links(&tree, config, "docs/index.md");
    tree.write("docs/index.md", links(&mut suggested.iter().copied()));
    assert_eq!(repo_links(&tree, config, "docs/index.md"), original);
    assert_eq!(lint(&tree, config), NONE);
}

#[test]
fn file_urls_are_checked_below_mounts_and_rejected_elsewhere() {
    let tree = link_tree("rules-file-urls");
    let external = TempTree::new("rules-file-urls-external");
    external.write("present.txt", "x");
    let mounted = format!(
        "{DOCS_ONLY}ignore_unmounted_file_urls = ['file://wsl.localhost', '/elsewhere']\n\
         [settings.file_url_roots]\n'/repo' = '.'\n'/ext' = '{}'\n\
         'file://wsl.localhost/Distro/repo' = '.'\n",
        external.path().display()
    );
    tree.write(
        "docs/a.md",
        "[gone](file:///repo/ref/nope.md)\n\
         [space](<file:///repo/ref/spec notes.md>)\n\
         [anchor](file:///repo/ref/guide.md#nope)\n\
         [absent](file:///ext/absent.txt)\n\
         [unmounted](<file:///other/my file.md>)\n\
         [remote](file://server/share/a.md)\n\
         [host-gone](file://wsl.localhost/Distro/repo/ref/nope.md)\n\
         [host-space](<file://WSL.localhost/Distro/repo/ref/spec notes.md>)\n\
         [host-anchor](file://wsl.localhost/Distro/repo/ref/guide.md#nope)\n\
         [lookalike](file://wsl.localhost.example/Distro/repo/ref/guide.md)\n\
         [bare-host](file://server)\n\
         [skipped-host](<file://wsl.localhost/Other/my notes.md#nope>)\n\
         [skipped-path](file:///elsewhere/absent.md)\n",
    );
    let lnk003 = |address: &str| {
        format!(
            "map a directory prefix of `{address}` in `settings.file_url_roots` so the link is checked, or list a prefix that is not mounted on this machine in `settings.ignore_unmounted_file_urls` so it is skipped"
        )
    };
    assert_eq!(
        lint(&tree, &mounted),
        [
            "LNK001 docs/a.md:1:1 link:file%3A///repo/ref/nope.md => fix the link path, or create `ref/nope.md`".to_owned(),
            "LNK001 docs/a.md:2:1 link:file%3A///repo/ref/spec notes.md => encode each space as `%20`: `file:///repo/ref/spec%20notes.md`".to_owned(),
            "LNK002 docs/a.md:3:1 link:file%3A///repo/ref/guide.md#nope => use one of the 5 anchor(s) `ref/guide.md` declares, such as `#guide`, `#install`, `#linux`".to_owned(),
            "LNK001 docs/a.md:4:1 link:file%3A///ext/absent.txt => fix the URL path, or the `/ext` mount in `settings.file_url_roots`".to_owned(),
            // No mount covers it, so its literal space earns no contradictory `%20` remedy.
            format!("LNK003 docs/a.md:5:1 link:file%3A///other/my file.md => {}", lnk003("/other/my file.md")),
            format!("LNK003 docs/a.md:6:1 link:file%3A//server/share/a.md => {}", lnk003("file://server/share/a.md")),
            // A host mount is checked like a local one, and the exemption that covers the
            // rest of its host hides none of its broken links.
            "LNK001 docs/a.md:7:1 link:file%3A//wsl.localhost/Distro/repo/ref/nope.md => fix the link path, or create `ref/nope.md`".to_owned(),
            "LNK001 docs/a.md:8:1 link:file%3A//WSL.localhost/Distro/repo/ref/spec notes.md => encode each space as `%20`: `file://WSL.localhost/Distro/repo/ref/spec%20notes.md`".to_owned(),
            "LNK002 docs/a.md:9:1 link:file%3A//wsl.localhost/Distro/repo/ref/guide.md#nope => use one of the 5 anchor(s) `ref/guide.md` declares, such as `#guide`, `#install`, `#linux`".to_owned(),
            format!(
                "LNK003 docs/a.md:10:1 link:file%3A//wsl.localhost.example/Distro/repo/ref/guide.md => {}",
                lnk003("file://wsl.localhost.example/Distro/repo/ref/guide.md")
            ),
            format!("LNK003 docs/a.md:11:1 link:file%3A//server => {}", lnk003("file://server")),
            // Lines 12 and 13 are exempt: no finding for the space, the anchor, or the file.
        ]
    );
    // Without the exemptions the same two links are `LNK003`; `LNK003` off silences both.
    let unexempt = mounted.replacen("ignore_unmounted_file_urls", "reserved_heading_ids", 1);
    let reported = lint(&tree, &unexempt);
    assert_eq!(
        reported[11..],
        [
            format!(
                "LNK003 docs/a.md:12:1 link:file%3A//wsl.localhost/Other/my notes.md#nope => {}",
                lnk003("file://wsl.localhost/Other/my notes.md")
            ),
            format!(
                "LNK003 docs/a.md:13:1 link:file%3A///elsewhere/absent.md => {}",
                lnk003("/elsewhere/absent.md")
            ),
        ]
    );

    // A target that can be neither found nor ruled out fails the run, but only while
    // `LNK001` is active: a disabled rule never touches the disk outside the lint root.
    let unreadable = format!("[x](file:///ext/{}/a.txt)\n", "n".repeat(300));
    tree.write("docs/a.md", unreadable);
    if cfg!(unix) {
        let err = try_lint(&tree, &mounted, None).expect_err("name too long");
        let io = matches!(
            err,
            CheckError(crate::CheckFailure::Workspace(WorkspaceError::Io { .. }))
        );
        assert!(io, "{err}");
    }
    let disabled = mounted.replacen("include", "ignore_rules = ['LNK001']\ninclude", 1);
    assert_eq!(lint(&tree, &disabled), NONE);

    tree.write(
        "docs/a.md",
        "<file:///repo/ref/guide.md#install> [enc](file:///repo/ref/spec%20notes.md)\n\
         [ext](file:///ext/present.txt#frag) [local](file://localhost/repo/img/logo.png)\n\
         [host](file://wsl.localhost/Distro/repo/ref/guide.md#install) [off](file://wsl.localhost/Other/a.md)\n",
    );
    assert_eq!(lint(&tree, &mounted), NONE);
}

#[test]
fn wikilink_rule_flags_unresolved_targets_headings_and_block_ids() {
    let tree = link_tree("rules-wikilinks");
    tree.write(
        "docs/a.md",
        "---\nup: \"[[Nowhere]]\"\n---\n\
         [[Gide]]\n\
         ![[missing.png]]\n\
         [[guide#Instal]]\n\
         [[guide#Linux#Install]]\n\
         [[guide#^para-2]]\n\
         [[broken#After]]\n\
         [[spec notes#Any]]\n\
         [[../../outside]]\n\
         [[bad%00name]]\n",
    );
    assert_eq!(
        lint(&tree, DOCS_ONLY),
        [
            "LNK004 docs/a.md:2:6 link:Nowhere => fix the target name, or create the note",
            "LNK004 docs/a.md:4:1 link:Gide => did you mean `ref/guide.md`?",
            "LNK004 docs/a.md:5:1 link:missing.png => fix the target name, or create the note",
            "LNK004 docs/a.md:6:1 link:guide#Instal => did you mean `#Install`?",
            "LNK004 docs/a.md:7:1 link:guide#Linux#Install => did you mean `#Install`?",
            "LNK004 docs/a.md:8:1 link:guide#^para-2 => did you mean `#^para-1`?",
            "LNK004 docs/a.md:9:1 link:broken#After => use one of the 1 heading(s) `ref/broken.md` declares, such as `#Before` (the code fence opened on line 3 of `ref/broken.md` is never closed and hides everything after it)",
            "LNK004 docs/a.md:10:1 link:spec notes#Any => `ref/spec notes.md` declares no headings; link to the file itself, or add the heading",
            "LNK004 docs/a.md:11:1 link:../../outside => link to a file inside the lint root",
            "LNK004 docs/a.md:12:1 link:bad%2500name => fix or remove the percent-escapes",
        ]
    );

    // Headings match the way Obsidian compares them, nested paths follow ancestors, and
    // embeds of assets, aliases, and wikilinks in code are left alone.
    tree.write(
        "docs/a.md",
        "---\nup: \"[[guide#Install]]\"\n---\n## Local\n\n\
         [[guide]] [[guide#install|alias]] [[guide#Install#Linux]] [[guide#Guide#Linux]]\n\
         [[guide#usage advanced]] [[guide#^PARA-1]] [[#local]] ![[logo.png#frag]] `[[Nope#x]]`\n",
    );
    assert_eq!(lint(&tree, DOCS_ONLY), NONE);
}

const SCHEMA: &str = "
[[kinds]]
name = 'adr'
files = ['adr/**']
[kinds.frontmatter]
required_block = true
conditionals = [{ field = 'status', equals = ['superseded'], require = ['superseded_by', 'approver'] }]
[kinds.frontmatter.fields.status]
required = true
enum = ['draft', 'accepted', 'superseded']
aliases = ['state']
[kinds.frontmatter.fields.reviewer]
aliases = ['approver']
[kinds.frontmatter.fields.date]
type = 'date'
[kinds.frontmatter.fields.tags]
type = 'list'
enum = ['infra', 'api']
pattern = '[a-z]+'
[kinds.frontmatter.fields.owners]
csv = true
pattern = '@[a-z]+'
[kinds.frontmatter.fields.legacy]
deprecated = true

[[kinds]]
name = 'closed'
files = ['closed/**']
[kinds.frontmatter]
allow_unknown = false
[kinds.frontmatter.fields.title]
[kinds.frontmatter.fields.legacy]
deprecated = true
";

#[test]
fn frontmatter_rules_flag_blocks_fields_unknown_and_renamed_keys() {
    let tree = TempTree::new("rules-frontmatter");
    tree.write("adr/absent.md", "No block.\n");
    // Invalid YAML is one finding, and the body is still checked.
    tree.write(
        "adr/invalid.md",
        "---\nstatus: [unclosed\n---\n[gone](gone.md)\n",
    );
    tree.write("adr/empty.md", "---\nstatus:\nowners: [a]\ndate: 7\n---\n");
    tree.write(
        "adr/fields.md",
        "---\nstate: superseded\nsuperseded_by:\ndate: 2024-02-30\ntags: [infra, Web, [x]]\n\
         owners: \"@ann, , bob\"\nlegacy: old\nstatus: acepted\n---\n",
    );
    tree.write("closed/keys.md", "---\ntitle: x\ntitel: y\nlegcy: z\n---\n");
    // A plain document needs no block, but YAML that does not parse is always a defect.
    tree.write("plain.md", "---\n- not a mapping\n---\n");
    assert_eq!(
        lint(&tree, SCHEMA),
        [
            "FMT001 adr/absent.md doc => start the file with a `---` block that sets `status`",
            "FMT002 adr/absent.md frontmatter:status => set `status: <draft | accepted | superseded>`",
            "FMT002 adr/empty.md:2:1 frontmatter:status => set `status: <draft | accepted | superseded>`",
            "FMT002 adr/empty.md:3:1 frontmatter:owners => set `owners` to one string such as `a, b`",
            "FMT002 adr/empty.md:4:1 frontmatter:date => set `date: <YYYY-MM-DD>`",
            "FMT002 adr/fields.md:2:1 frontmatter:reviewer => set `reviewer: <value>`",
            "FMT004 adr/fields.md:2:1 frontmatter:state => rename `state` to `status`",
            "FMT002 adr/fields.md:3:1 frontmatter:superseded_by => set `superseded_by: <value>`",
            "FMT002 adr/fields.md:4:1 frontmatter:date => set `date: <YYYY-MM-DD>`",
            // `[x]` is no scalar; `Web` fails both the pattern and the enum.
            "FMT002 adr/fields.md:5:1 frontmatter:tags => make every item of `tags` <infra | api>",
            "FMT002 adr/fields.md:5:1 frontmatter:tags => change the value to match `[a-z]+`",
            "FMT002 adr/fields.md:5:1 frontmatter:tags => use one of `infra`, `api`",
            "FMT002 adr/fields.md:6:1 frontmatter:owners => remove the stray comma, or fill in the item",
            "FMT002 adr/fields.md:6:1 frontmatter:owners => change the value to match `@[a-z]+`",
            "FMT004 adr/fields.md:7:1 frontmatter:legacy => remove `legacy`",
            "FMT002 adr/fields.md:8:1 frontmatter:status => did you mean `accepted`? allowed: `draft`, `accepted`, `superseded`",
            "FMT001 adr/invalid.md:3:1 doc => make the block one YAML mapping of `key: value` lines closed by `---`",
            "LNK001 adr/invalid.md:4:1 link:gone.md => fix the link path, or create `adr/gone.md`",
            "FMT003 closed/keys.md:3:1 frontmatter:titel => rename it to `title`, or remove it",
            // A deprecated field is never suggested as the spelling to use.
            "FMT003 closed/keys.md:4:1 frontmatter:legcy => remove it, or declare it under `[kinds.frontmatter.fields.legcy]`",
            "FMT001 plain.md:2:1 doc => make the block one YAML mapping of `key: value` lines closed by `---`",
        ]
    );

    for stale in [
        "adr/absent.md",
        "adr/invalid.md",
        "adr/empty.md",
        "closed/keys.md",
        "plain.md",
    ] {
        std::fs::remove_file(tree.path().join(stale)).expect("remove seeded file");
    }
    tree.write(
        "adr/fields.md",
        "---\nstatus: superseded\nsuperseded_by: adr-2\nreviewer: ann\ndate: 2024-02-29\n\
         tags: [infra, api]\nowners: \"@ann, @bob\"\nundeclared: fine\ntitle:\n---\nBody.\n",
    );
    tree.write("closed/keys.md", "---\ntitle: x\n---\n");
    tree.write("plain.md", "No frontmatter needed.\n");
    assert_eq!(lint(&tree, SCHEMA), NONE);
}

#[test]
fn naming_rule_compares_file_names_and_directory_dates() {
    let config = "
[[kinds]]
name = 'log'
files = ['log/**']
[kinds.frontmatter]
filename_pattern = '[a-z-]+\\.md'
dir_date_matches = 'date'
[kinds.frontmatter.fields.date]
aliases = ['when']
";
    let tree = TempTree::new("rules-naming");
    tree.write(
        "log/2024-03-01-launch/Bad_Name.md",
        "---\nwhen: 2024-03-02\n---\n",
    );
    tree.write("log/undated/notes.md", "---\ndate: 2024-03-01\n---\n");
    // Ten bytes into this directory name is the middle of `é`.
    tree.write("log/2024-03-0é/notes.md", "---\ndate: 2024-03-01\n---\n");
    tree.write("log/2024-02-30-x/notes.md", "---\ndate: [2024]\n---\n");
    assert_eq!(
        lint(&tree, config),
        [
            "FMT005 log/2024-02-30-x/notes.md:2:1 frontmatter:date => move the file into a directory named after its `date` date, such as `YYYY-MM-DD-topic`",
            "FMT005 log/2024-03-01-launch/Bad_Name.md doc => rename the file to match `[a-z-]+\\.md`",
            "FMT004 log/2024-03-01-launch/Bad_Name.md:2:1 frontmatter:when => rename `when` to `date`",
            "FMT005 log/2024-03-01-launch/Bad_Name.md:2:1 frontmatter:date => set `when: 2024-03-01`",
            "FMT005 log/2024-03-0é/notes.md:2:1 frontmatter:date => move the file into a directory named after its `date` date, such as `2024-03-01-topic`",
            "FMT005 log/undated/notes.md:2:1 frontmatter:date => move the file into a directory named after its `date` date, such as `2024-03-01-topic`",
        ]
    );

    let clean = TempTree::new("rules-naming-clean");
    clean.write(
        "log/2024-03-01-launch/notes.md",
        "---\ndate: 2024-03-01\n---\n",
    );
    // A document without the date has nothing to compare.
    clean.write("log/undated/no-date.md", "Body.\n");
    clean.write("elsewhere/Any_Name.md", "---\ndate: 1999-01-01\n---\n");
    assert_eq!(lint(&clean, config), NONE);
}

#[test]
fn naming_rule_compares_file_name_dates_independently_of_directory_dates() {
    let config = |extra: &str| {
        format!(
            "[[kinds]]\nname = 'log'\nfiles = ['log/**']\n[kinds.frontmatter]\n\
             filename_date_matches = 'date'\n{extra}\n\
             [kinds.frontmatter.fields.date]\naliases = ['when']\n"
        )
    };
    let tree = TempTree::new("rules-filename-dates");
    for (file, date) in [
        ("log/2024-03-01-launch.md", "when: 2024-03-02"),
        ("log/2024-03-05-list.md", "date: [2024]"),
        ("log/notes.md", "date: 2024-03-01"),
        ("log/2024-02-30-x.md", "date: 2024-03-01"),
        // Ten bytes into this name is the middle of `é`.
        ("log/2024-03-0é.md", "date: 2024-03-01"),
        ("log/draft.md", "date: soon"),
    ] {
        tree.write(file, format!("---\n{date}\n---\n"));
    }
    let finding =
        |file: &str, remedy: &str| format!("FMT005 log/{file}:2:1 filename_date:date => {remedy}");
    let rename = |file: &str, renamed: &str| {
        let remedy = format!("rename the file to start with its `date` date, such as `{renamed}`");
        finding(file, &remedy)
    };
    // A date that differs is fixed in the field; a name without a real date is renamed,
    // replacing a prefix that only looks like one.
    assert_eq!(
        lint(&tree, &config("")),
        [
            rename("2024-02-30-x.md", "2024-03-01-x.md"),
            "FMT004 log/2024-03-01-launch.md:2:1 frontmatter:when => rename `when` to `date`"
                .to_owned(),
            finding("2024-03-01-launch.md", "set `when: 2024-03-01`"),
            finding("2024-03-05-list.md", "set `date: 2024-03-05`"),
            rename("2024-03-0é.md", "2024-03-01-2024-03-0é.md"),
            rename("draft.md", "YYYY-MM-DD-draft.md"),
            rename("notes.md", "2024-03-01-notes.md"),
        ]
    );

    // Both checks read the same field and report apart: here the directory agrees with
    // the field in one document and the file name in the other.
    let both = TempTree::new("rules-both-dates");
    both.write(
        "log/2024-03-01-launch/2024-03-02-notes.md",
        "---\ndate: 2024-03-01\n---\n",
    );
    both.write(
        "log/2024-03-01-launch/2024-03-03-recap.md",
        "---\ndate: 2024-03-03\n---\n",
    );
    both.write(
        "log/2024-03-01-launch/2024-03-04-plan.md",
        "---\ndate: 2024-03-09\n---\n",
    );
    assert_eq!(
        lint(&both, &config("dir_date_matches = 'date'")),
        [
            "FMT005 log/2024-03-01-launch/2024-03-02-notes.md:2:1 filename_date:date => set `date: 2024-03-02`",
            "FMT005 log/2024-03-01-launch/2024-03-03-recap.md:2:1 frontmatter:date => set `date: 2024-03-01`",
            "FMT005 log/2024-03-01-launch/2024-03-04-plan.md:2:1 frontmatter:date => set `date: 2024-03-01`",
            "FMT005 log/2024-03-01-launch/2024-03-04-plan.md:2:1 filename_date:date => set `date: 2024-03-04`",
        ]
    );

    let clean = TempTree::new("rules-filename-dates-clean");
    clean.write("log/2024-03-01-launch.md", "---\ndate: 2024-03-01\n---\n");
    // A document without the date, or with a bare `date:`, has nothing to compare.
    clean.write("log/no-date.md", "Body.\n");
    clean.write("log/unset.md", "---\ndate:\n---\n");
    clean.write("elsewhere/any.md", "---\ndate: 1999-01-01\n---\n");
    assert_eq!(lint(&clean, &config("")), NONE);
}

#[test]
fn kind_rules_require_headings_and_phrases_in_live_kinds_only() {
    let kind = |name: &str, extra: &str| {
        format!(
            "[[kinds]]\nname = '{name}'\nfiles = ['{name}/**']\nrequired_headings = ['Rollback']\n\
             required_phrases = ['Owner:']\n{extra}\n"
        )
    };
    let config = kind("runbooks", "")
        + &kind("quiet", "ignore_rules = ['KND', 'LNK001']")
        + &kind("old", "scope = 'archive'");
    let tree = TempTree::new("rules-kinds");
    // A heading inside code is not a heading, and broken YAML hides neither rule.
    tree.write(
        "runbooks/deploy.md",
        "---\nbroken: [\n---\n## Rollbacks\n\n```\n## Rollback\n```\n",
    );
    tree.write("runbooks/good.md", "## **Rollback**\n\nOwner: ann\n");
    // Kind-level `ignore_rules` and the `archive` scope switch the live rules off.
    tree.write("quiet/notes.md", "[gone](gone.md)\n");
    tree.write("old/notes.md", "[gone](gone.md)\n\n```\nunclosed\n");
    assert_eq!(
        lint(&tree, &config),
        [
            "KND001 runbooks/deploy.md heading:Rollback => rename the `Rollbacks` heading to `Rollback`, or add a `## Rollback` section",
            "KND002 runbooks/deploy.md match:Owner%3A => add `Owner:` to the document body",
            "FMT001 runbooks/deploy.md:3:1 doc => make the block one YAML mapping of `key: value` lines closed by `---`",
        ]
    );

    tree.write("runbooks/deploy.md", "Rollback\n--------\n\nOwner: ann\n");
    assert_eq!(lint(&tree, &config), NONE);
}

#[test]
fn frozen_rule_reports_every_changed_frozen_path_under_a_diff_base() {
    let config = "[[kinds]]\nname = 'legal'\nfiles = ['legal/**']\nscope = 'frozen'\n";
    let tree = TempTree::repo("rules-frozen");
    for name in ["edit", "delete", "rename", "keep"] {
        tree.write(&format!("legal/{name}.md"), format!("{name} terms\n"));
    }
    tree.write("live.md", "Live.\n");
    tree.commit_all("baseline");
    assert_eq!(try_lint(&tree, config, Some("HEAD")).expect("lint"), NONE);

    // Frozen documents are exempt from the live rules, so only the change is reported.
    tree.write("legal/edit.md", "[gone](gone.md)\n");
    tree.write("legal/new.md", "new terms\n");
    tree.write("live.md", "[gone](gone.md)\n");
    tree.git(&["rm", "--quiet", "legal/delete.md"]);
    tree.git(&["mv", "legal/rename.md", "legal/renamed.md"]);
    let remedy = "restore it to its state at the diff base, and put new content in a live document";
    let frozen = ["delete", "edit", "new", "rename", "renamed"]
        .map(|name| format!("FRZ001 legal/{name}.md doc => {remedy}"));
    let live = "LNK001 live.md:1:1 link:gone.md => fix the link path, or create `gone.md`";
    let mut expected = frozen.to_vec();
    expected.push(live.to_owned());
    assert_eq!(
        try_lint(&tree, config, Some("HEAD")).expect("lint"),
        expected
    );

    // Without change evidence nothing is frozen-checked, and the rule can be ignored.
    assert_eq!(lint(&tree, config), [live]);
    let ignored = format!("[settings]\nignore_rules = ['FRZ001']\n{config}");
    assert_eq!(
        try_lint(&tree, &ignored, Some("HEAD")).expect("lint"),
        [live]
    );
}

/// Keeps the built-in link rules out of a custom rule's expected findings.
const NO_LINK_RULES: &str = "[settings]\nignore_rules = ['LNK']\n";

#[test]
fn pattern_rules_ban_and_require_text_outside_skipped_spans() {
    let config = |toggles: &str| {
        format!(
            "{NO_LINK_RULES}\n[[rules.pattern]]\nid = 'no-todo'\npattern = '\\bTODO\\b'\n{toggles}\n\
             [[rules.pattern]]\nid = 'owner'\npattern = '(?m)^Owner: \\S+'\nrequire = true\n"
        )
    };
    let tree = TempTree::new("rules-pattern");
    tree.write(
        "seeded.md",
        "---\ntitle: TODO\n---\n\
         Ünï TODO prose\n\
         `TODO` inline, then TODO after\n\
         [TODO label](TODO.md) ![TODO alt](img/TODO.png)\n\
         <https://example.com/TODO> and https://example.com/TODO.\n\
         [ref TODO][r] [[TODO note|TODO alias]]\n\n\
         \x20   TODO indented\n\n\
         ```\nTODO fenced\nOwner: fenced\n```\n\n\
         [r]: TODO.md\n\n\
         `x`Owner: inline\n",
    );
    let found = |toggles: &str| lint(&tree, &config(toggles));
    let todo = |location: &str| {
        format!("no-todo seeded.md:{location} match:TODO => remove or rewrite `TODO`")
    };
    // Frontmatter is not body text. Link text, image alt text, and wikilink aliases are
    // searched; code, destinations, and URLs are not. The required line start is neither
    // the start of a fenced line nor the text after a skipped code span.
    let owner =
        "owner seeded.md match:(?m)^Owner%3A \\S+ => add text that matches `(?m)^Owner: \\S+`";
    let prose = ["4:5", "5:21", "6:2", "6:25", "8:6", "8:27"].map(todo);
    let expect = |extra: &[&str]| {
        let mut lines: Vec<String> = prose
            .iter()
            .cloned()
            .chain(extra.iter().map(|at| todo(at)))
            .collect();
        lines.sort_by_key(|line| {
            let at = line
                .split([':', ' '])
                .filter_map(|part| part.parse::<usize>().ok());
            at.take(2).collect::<Vec<usize>>()
        });
        lines.insert(0, owner.to_owned());
        lines
    };
    assert_eq!(found(""), expect(&[]));
    // Each exclusion is switched off on its own.
    assert_eq!(
        found("exclude_code_blocks = false"),
        expect(&["10:5", "13:1"])
    );
    assert_eq!(found("exclude_inline_code = false"), expect(&["5:2"]));
    assert_eq!(
        found("exclude_urls = false"),
        expect(&["6:14", "6:39", "7:22", "7:52", "8:17", "17:6"])
    );

    tree.write(
        "seeded.md",
        "Owner: ann\n\n`TODO` [docs](https://example.com/TODO) [[TODO]]\n\n```\nTODO\n```\n",
    );
    assert_eq!(found(""), NONE);

    // Matches that start in prose but overlap excluded code or link destinations cannot
    // trigger a ban or satisfy a requirement, while a real prose match still counts.
    let line_config = format!(
        "{NO_LINK_RULES}\n[[rules.pattern]]\nid = 'ban-line'\npattern = '(?m)^.*TODO.*$'\n\
         [[rules.pattern]]\nid = 'req-line'\npattern = '(?m)^.*NEED.*$'\nrequire = true\n"
    );
    tree.write(
        "seeded.md",
        "Example: `TODO` and [link](docs/TODO.md)\nAlso: `NEED` and [link](docs/NEED.md)\n",
    );
    assert_eq!(
        lint(&tree, &line_config),
        ["req-line seeded.md match:(?m)^.*NEED.*$ => add text that matches `(?m)^.*NEED.*$`"]
    );
    tree.write(
        "seeded.md",
        "Example: `TODO` and [link](docs/TODO.md)\nReal TODO line\nReal NEED line\n",
    );
    assert_eq!(
        lint(&tree, &line_config),
        ["ban-line seeded.md:2:1 match:Real TODO line => remove or rewrite `Real TODO line`"]
    );
}

#[test]
fn pattern_rules_search_the_frontmatter_on_request() {
    let tree = TempTree::new("rules-pattern-frontmatter");
    let found = |source: &str, pattern: &str, keys: &str| {
        tree.write("a.md", source);
        let config = format!(
            "[settings]\nignore_rules = ['LNK', 'FMT']\n[[rules.pattern]]\nid = 'p'\n\
             pattern = '{pattern}'\nremedy = '-'\n{keys}\n"
        );
        let place = |line: String| {
            let place = line.strip_prefix("p a.md").unwrap_or(&line);
            let place = place.split(" match:").next().unwrap_or_default();
            place.trim_start_matches(':').to_owned()
        };
        let lines = lint(&tree, &config).into_iter();
        lines.map(place).collect::<Vec<String>>()
    };
    let on = "include_frontmatter = true";

    // Values, keys, comments, and text that looks like code are searched. Nothing is
    // without the key.
    let yaml = "---\ntitle: Ünï TODO\nTODO: 1 # TODO\ntext: |\n    `TODO`\n---\nA TODO.\n";
    assert_eq!(found(yaml, "TODO", ""), ["7:3"]);
    let all = ["2:12", "3:1", "3:11", "5:6", "7:3"];
    assert_eq!(found(yaml, "TODO", on), all);
    // Neither YAML that does not parse, a byte-order mark, nor CRLF changes that.
    let broken = yaml.replace("text: |", "text: [");
    let marked = format!("\u{feff}{yaml}");
    for source in [&broken, &marked, &yaml.replace('\n', "\r\n")] {
        assert_eq!(found(source, "TODO", on), all, "{source}");
        assert_eq!(found(source, "TODO", ""), ["7:3"], "{source}");
    }
    // Without a closed block there is only the body, searched once.
    assert_eq!(found("---\ntitle: TODO\n", "TODO", on), ["2:8"]);
    assert_eq!(found("A TODO.\n", "TODO", on), ["1:3"]);
    assert_eq!(found("---\n---\nA TODO.\n", "TODO", on), ["3:3"]);

    // Each part has its own start and end, and the `---` lines belong to neither.
    let plain = "---\ntitle: x\n---\nBody.\n";
    for start in ["\\A.", "^."] {
        assert_eq!(found(plain, start, on), ["2:1", "4:1"]);
    }
    assert_eq!(found(plain, "(?m)^.", on), ["2:1", "4:1"]);
    assert_eq!(found(plain, "(?s)x.*Body", on), NONE);
    assert_eq!(found(plain, "---", on), NONE);

    // A requirement is met in either part, and reported once when it is met in neither.
    let require = format!("{on}\nrequire = true");
    assert_eq!(found(plain, "title", &require), NONE);
    assert_eq!(found(plain, "title", "require = true"), [""]);
    assert_eq!(found(plain, "Body", &require), NONE);
    assert_eq!(found(plain, "absent", &require), [""]);

    // Bare URLs and wikilink targets are skipped, but not the text around them.
    let links = "---\nurl: https://example.com/TODO # TODO\nup: '[[TODO|a TODO]]'\n---\n\
                 [TODO](TODO.md)\n";
    assert_eq!(found(links, "TODO", on), ["2:33", "3:15", "5:2"]);
    assert_eq!(
        found(links, "TODO", &format!("{on}\nexclude_urls = false")),
        ["2:26", "2:33", "3:8", "3:15", "5:2", "5:8"]
    );
    // A URL ends with its value: a comma separates two values only in an unquoted list or
    // mapping. Only the last TODO of each line is outside a URL.
    for value in [
        "[https://x.io/TODO,TODO]",
        "['https://x.io/?q=TODO,TODO','TODO']",
        "{a: https://x.io/TODO,b: TODO}",
        "\"Ünï https://x.io/?q=TODO,TODO TODO\"",
        "https://x.io/?q=TODO,TODO TODO",
        "|\n  https://x.io/?q=TODO,TODO TODO",
        "x # https://x.io/?q=TODO,TODO TODO",
    ] {
        let yaml = format!("k: {value}");
        let last = yaml.lines().last().expect("line");
        let before = &last[..last.rfind("TODO").expect("value")];
        let at = format!(
            "{}:{}",
            1 + yaml.lines().count(),
            1 + before.chars().count()
        );
        let source = format!("---\n{yaml}\n---\n");
        assert_eq!(found(&source, "TODO", on), [at], "{value}");
    }
    // Where values end is unknown in YAML that does not parse, so nothing is skipped.
    let broken = "---\nk: [https://x.io/TODO,TODO\n---\n";
    assert_eq!(found(broken, "TODO", on), ["2:18", "2:23"]);
    let url = "---\nurl: https://example.com/TODO\n---\n";
    assert_eq!(found(url, "TODO", &require), [""]);
}

const VOCABULARY_TERMS: &str = "\
terms = [
  { prefer = 'GitHub', avoid = ['Github', 'git hub'] },
  { prefer = 'command line interface', avoid = ['command line', 'CLI tool'] },
  { prefer = 'email', avoid = ['e-mail'] },
  { prefer = 'message', avoid = ['mail'] },
  { prefer = 'single sign-on', avoid = ['SSO'] },
  { prefer = 'Kubernetes', avoid = ['k8s', 'kube'] },
]
";

#[test]
fn vocabulary_rules_flag_avoided_spellings_but_not_preferred_text() {
    let config = |toggles: &str| {
        format!(
            "{NO_LINK_RULES}\n[[rules.vocabulary]]\nid = 'terms'\n\
             skip = ['Single Sign-On', 'K8S']\n{toggles}\n{VOCABULARY_TERMS}"
        )
    };
    let tree = TempTree::new("rules-vocabulary");
    tree.write(
        "seeded.md",
        "Push to github, Github, or git hub; GitHub is fine.\n\
         Use the command line or a CLI tool; the command line interface is preferred.\n\
         Send an e-mail, not mail.\n\
         SSO and k8s are skipped, kube is not.\n\
         `github` and https://github.com/x and [github docs](https://example.com/github)\n\n\
         ```\ngithub\n```\n",
    );
    let hit = |at: &str, written: &str, prefer: &str| {
        format!("terms seeded.md:{at} match:{written} => write `{prefer}`")
    };
    // A case-only miss is a finding and the exact preferred spelling is not; the longest
    // avoided spelling wins inside one entry (`git hub`) and across entries (`e-mail`
    // over `mail`); `skip` drops a whole entry by its preferred term or one spelling.
    let prose = [
        hit("1:9", "github", "GitHub"),
        hit("1:17", "Github", "GitHub"),
        hit("1:28", "git hub", "GitHub"),
        hit("2:9", "command line", "command line interface"),
        hit("2:27", "CLI tool", "command line interface"),
        hit("3:9", "e-mail", "email"),
        hit("3:21", "mail", "message"),
        hit("4:26", "kube", "Kubernetes"),
    ];
    let label = hit("5:40", "github", "GitHub");
    let found = |toggles: &str| lint(&tree, &config(toggles));
    let expect = |code: &[String]| [&prose[..], code, std::slice::from_ref(&label)].concat();
    assert_eq!(found(""), expect(&[]));
    // URLs are always skipped; the two kinds of code are switched on independently.
    let inline = expect(&[hit("5:2", "github", "GitHub")]);
    assert_eq!(found("exclude_inline_code = false"), inline);
    let mut fenced = expect(&[]);
    fenced.push(hit("8:1", "github", "GitHub"));
    assert_eq!(found("exclude_code_blocks = false"), fenced);

    tree.write(
        "seeded.md",
        "GitHub, the command line interface, email, and Kubernetes.\n\n`git hub` <https://github.com>\n",
    );
    assert_eq!(found(""), NONE);
}

#[test]
fn vocabulary_rules_skip_schemeless_addresses_and_parts_of_hyphenated_slugs() {
    let config = format!(
        "{NO_LINK_RULES}\n[[rules.vocabulary]]\nid = 'terms'\nfiles = ['seeded.md']\n\
         terms = [\n  {{ prefer = 'repository', avoid = ['repo'] }},\n  \
         {{ prefer = 'email', avoid = ['e-mail'] }},\n  {{ prefer = 'utility', avoid = ['tool'] }},\n]\n\n\
         [[rules.vocabulary]]\nid = 'glossary'\nfrom_markdown = 'glossary.md'\nfiles = ['listed.md']\n\n\
         [[rules.pattern]]\nid = 'no-repo'\npattern = '\\brepo\\b'\nfiles = ['pattern.md']\n"
    );
    let tree = TempTree::new("rules-vocabulary-addresses");
    tree.write("glossary.md", "**repository**: A store. _Avoid_: repo\n");
    // An address without a scheme is skipped up to the end of its path, which a table
    // cell and a wikilink alias end. A version or an abbreviation is no host. A term
    // that is one hyphen-joined part of a slug is not a term of its own, while a
    // configured spelling with a hyphen of its own is matched whole.
    tree.write(
        "seeded.md",
        "See example.com/org/repo and github.com/org/repo-tools.\n\
         | example.com/a/repo|repo |\n\
         [[example.com/a/repo|repo]] and [repo](https://example.com/x)\n\
         In v1.2/repo and e.g./repo the term stands.\n\
         Slugs: tool-5-upgrade, my-repo, repo-sync, and repo_tool-x.\n\
         Positives: repo, (repo). \"tool\"; an e-mail and a tool - really.\n",
    );
    tree.write("listed.md", "example.com/org/repo, my-repo, and a repo.\n");
    // A pattern rule keeps its own notion of a URL: only `scheme://` is skipped.
    tree.write(
        "pattern.md",
        "See example.com/org/repo and https://example.com/repo.\n",
    );
    let hit = |at: &str, written: &str, prefer: &str| {
        format!("terms seeded.md:{at} match:{written} => write `{prefer}`")
    };
    assert_eq!(
        lint(&tree, &config),
        [
            "glossary listed.md:1:38 match:repo => write `repository`".to_owned(),
            "no-repo pattern.md:1:21 match:repo => remove or rewrite `repo`".to_owned(),
            hit("2:22", "repo", "repository"),
            hit("3:22", "repo", "repository"),
            hit("3:34", "repo", "repository"),
            hit("4:9", "repo", "repository"),
            hit("4:23", "repo", "repository"),
            hit("6:12", "repo", "repository"),
            hit("6:19", "repo", "repository"),
            hit("6:27", "tool", "utility"),
            hit("6:37", "e-mail", "email"),
            hit("6:50", "tool", "utility"),
        ]
    );

    tree.write(
        "seeded.md",
        "See example.com/org/repo, tool-5-upgrade, and the repository utility.\n",
    );
    tree.write("listed.md", "example.com/org/repo and my-repo.\n");
    tree.write("pattern.md", "See https://example.com/repo.\n");
    assert_eq!(lint(&tree, &config), NONE);
}

#[test]
fn vocabulary_glossaries_are_read_lazily_and_validated() {
    let config = "[[rules.vocabulary]]\nid = 'glossary'\nfrom_markdown = 'glossary.md'\nfiles = ['docs/**', 'glossary.md']\n";
    let tree = TempTree::new("rules-glossary");
    // The glossary is where the avoided spellings are written, so it is not checked.
    tree.write(
        "glossary.md",
        "# Glossary\n\n**GitHub**:\nThe forge we use.\n_Avoid_: Github, git hub\n\n\
         - **Kubernetes**: Orchestrator. *Avoid*: k8s\n\n\
         **Plain**: A definition without avoided spellings.\n\n\
         ```\n**Fenced**: an example. _Avoid_: forge\n```\n",
    );
    tree.write("notes.md", "Outside `files`: github and k8s.\n");
    assert_eq!(lint(&tree, config), NONE);

    tree.write("docs/a.md", "The forge is on github, deployed to k8s.\n");
    assert_eq!(
        lint(&tree, config),
        [
            "glossary docs/a.md:1:17 match:github => write `GitHub`",
            "glossary docs/a.md:1:37 match:k8s => write `Kubernetes`",
        ]
    );
    tree.write("docs/a.md", "GitHub and Kubernetes.\n");
    assert_eq!(lint(&tree, config), NONE);

    // An entry that cannot be compiled, and a glossary that declares nothing to avoid,
    // fail the run instead of checking nothing.
    let invalid = |glossary: &str| {
        tree.write("glossary.md", glossary);
        let err = try_lint(&tree, config, None).expect_err("invalid glossary");
        assert!(
            matches!(err, CheckError(crate::CheckFailure::Config(_))),
            "{err}"
        );
        err.to_string()
    };
    let empty_list = invalid("**GitHub**: The forge.\n\n_Avoid_:\n");
    assert!(
        empty_list.contains("glossary `glossary.md` line 3 (`GitHub`).avoid: must not be empty"),
        "{empty_list}"
    );
    assert!(invalid("**GitHub**: _Avoid_: GitHub\n").contains("both preferred and avoided"));
    let no_entries = invalid("**GitHub**: The forge.\n");
    assert!(
        no_entries.contains("glossary `glossary.md`: found no"),
        "{no_entries}"
    );

    // A missing glossary only matters to a rule that applies to some target.
    std::fs::remove_file(tree.path().join("glossary.md")).expect("remove glossary");
    let err = try_lint(&tree, config, None).expect_err("missing glossary");
    assert!(
        matches!(
            err,
            CheckError(crate::CheckFailure::Workspace(WorkspaceError::Io { .. }))
        ),
        "{err}"
    );
    std::fs::remove_file(tree.path().join("docs/a.md")).expect("remove target");
    assert_eq!(lint(&tree, config), NONE);
}

/// Leaves what Git ignores in the inventory, for tests of rules that ask Git themselves.
const KEEP_GITIGNORED: &str = "[settings]\nrespect_gitignore = false\n";

const PATH_REFS: &str = "\
[[rules.path_refs]]
id = 'paths'
files = ['docs/**']
check_dirs = true
fenced_flags = ['paths']
[rules.path_refs.prefix_roots]
'@app' = 'packages/app/src'
";

/// Tree with one document full of path references; `build/`, `*.log`, and `_*` are in `.gitignore`.
fn path_refs_tree(tree: TempTree) -> TempTree {
    tree.write(".gitignore", "build/\n*.log\n_*\n");
    tree.write("src/lib.rs", "");
    tree.write("packages/app/src/main.rs", "");
    tree.write(
        "docs/guide.md",
        "See `src/lib.rs`, `src/libs.rs`, and `src/libs.rs` again.\n\
         Ignored `build/out.bin`, `build/`, and `debug/app.log`; dirs `src/` `srcs/` `docs/missing/` `src/lib.rs/`.\n\
         Shorthand `@app/main.rs` `@app/gone.rs` `@app/../x.rs` `@app`.\n\
         Not paths: `cargo test`, `docs/<name>.md`, `src/**/*.rs`, `https://example.com/a.md`.\n\n\
         ```paths\nsrc/lib.rs src/fenced-gone.rs\n```\n\n\
         ```sh\ncat src/unflagged-gone.rs\n```\n",
    );
    tree
}

#[test]
fn path_ref_rules_flag_missing_paths_unless_git_ignores_them() {
    let tree = path_refs_tree(TempTree::repo("rules-path-refs"));
    let missing = |at: &str, written: &str, remedy: &str| {
        format!("paths docs/guide.md:{at} path_ref:{written} => {remedy}")
    };
    // Each site of a repeated reference is reported; the escape needs no disk query.
    // `build/` matches `.gitignore` `build/`, whereas `docs/missing/` is not exempted by `_*`.
    let expected = [
        missing("1:19", "src/libs.rs", "did you mean `src/lib.rs`?"),
        missing("1:38", "src/libs.rs", "did you mean `src/lib.rs`?"),
        missing(
            "2:69",
            "srcs/",
            "fix the path, or create the directory `srcs`",
        ),
        missing(
            "2:77",
            "docs/missing/",
            "fix the path, or create the directory `docs/missing`",
        ),
        missing(
            "2:93",
            "src/lib.rs/",
            "drop the trailing `/`, or name the directory",
        ),
        missing(
            "3:26",
            "@app/gone.rs",
            "fix the reference path, or create `packages/app/src/gone.rs`",
        ),
        missing(
            "3:41",
            "@app/../x.rs",
            "write a path that stays inside `packages/app/src`",
        ),
        missing(
            "7:12",
            "src/fenced-gone.rs",
            "fix the reference path, or create `src/fenced-gone.rs`",
        ),
    ];
    assert_eq!(lint(&tree, PATH_REFS), expected);

    // Outside a Git work tree nothing is ignored, so the ignored paths are missing too.
    let plain = path_refs_tree(TempTree::new("rules-path-refs-plain"));
    let mut unignored = expected.to_vec();
    let create = |path: &str| format!("fix the reference path, or create `{path}`");
    unignored.insert(2, missing("2:9", "build/out.bin", &create("build/out.bin")));
    unignored.insert(
        3,
        missing(
            "2:26",
            "build/",
            "fix the path, or create the directory `build`",
        ),
    );
    unignored.insert(
        4,
        missing("2:40", "debug/app.log", &create("debug/app.log")),
    );
    assert_eq!(lint(&plain, PATH_REFS), unignored);

    // A work tree Git cannot read leaves "ignored or missing?" unanswered: the run fails
    // when a reference is missing, while clean runs with only existing paths never invoke Git.
    plain.write(".git", "gitdir: ./no-such-git-dir\n");
    let err = try_lint(&plain, PATH_REFS, None).expect_err("unreadable repository");
    assert!(
        matches!(
            err,
            CheckError(crate::CheckFailure::Workspace(WorkspaceError::Git(_)))
        ),
        "{err}"
    );
    plain.write(
        "docs/guide.md",
        "Existing `src/lib.rs` and `./src/` need no Git check.\n",
    );
    assert_eq!(lint(&plain, PATH_REFS), NONE);
    plain.write("docs/guide.md", "No references, only `cargo test`.\n");
    assert_eq!(lint(&plain, PATH_REFS), NONE);

    tree.write(
        "docs/guide.md",
        "`src/lib.rs` `./src/` `@app` `@app/main.rs` `build/` `notes.log`\n\n```paths\nsrc/lib.rs\n```\n",
    );
    assert_eq!(lint(&tree, PATH_REFS), NONE);
}

/// Tree where every missing reference has somewhere it could have moved to: `generated/`
/// is in `.gitignore`, `vendor/` is ignored by the settings, and one `node_modules`
/// directory sits below a package.
fn moved_files_tree(tree: TempTree) -> TempTree {
    tree.write(".gitignore", "generated/\n");
    for file in [
        "a/tsconfig.json",
        "b/tsconfig.json",
        "c/tsconfig.json",
        "packages/x/control/tsconfig.json",
        "packages/x/node_modules/dep/control/tsconfig.json",
        "generated/control/tsconfig.json",
        "vendor/control/tsconfig.json",
        "src/app.rs",
        "src/sub/x.rs",
        "generated/apq.rs",
        "generated/only.txt",
    ] {
        tree.write(file, "");
    }
    tree.write(
        "docs/guide.md",
        "Moved `control/tsconfig.json`, typo `src/ap.rs`, gone `docs/only.txt`.\n\
         Dirs `src/sub`, `src/missing`, `@app/widgets`.\n\
         Noise `N/A` `origin/main` `org/repo` `text/html` `@org/pkg`.\n\
         [moved](control/tsconfig.json)\n",
    );
    tree
}

#[test]
fn missing_path_remedies_rank_by_shared_path_and_skip_ignored_candidates() {
    // The setting is off, so the inventory holds the ignored copies the remedies must skip.
    let config = format!(
        "[settings]\nrespect_gitignore = false\nextend_ignore = ['vendor/**']\n\n{PATH_REFS}"
    );
    let moved = |places: &str, reference: &str| {
        format!("`tsconfig.json` exists at {places}; update the {reference} to point there")
    };
    let create = |path: &str| format!("fix the reference path, or create `{path}`");
    let expect = |tsconfig: &str, typo: &str, only: &str| {
        let finding = |at: &str, written: &str, remedy: &str| {
            format!("paths docs/guide.md:{at} path_ref:{written} => {remedy}")
        };
        // Only path references ask Git about the candidate copies.
        let link = "did you mean `generated/control/tsconfig.json`, `packages/x/control/tsconfig.json`, `a/tsconfig.json`?";
        [
            finding("1:7", "control/tsconfig.json", tsconfig),
            finding("1:37", "src/ap.rs", typo),
            finding("1:55", "docs/only.txt", only),
            finding("2:17", "src/missing", &create("src/missing")),
            finding("2:32", "@app/widgets", &create("packages/app/src/widgets")),
            format!("LNK001 docs/guide.md:4:1 link:control/tsconfig.json => {link}"),
        ]
    };

    // The copy that shares `control/` comes first although three paths sort before it,
    // and equally close copies keep path order. A Git-ignored file is never suggested:
    // the next name match, the next similar name, or the plain fix takes its place. A
    // bare `a/b` is checked only below an existing directory, so `src/missing` is a
    // finding while `N/A` and `origin/main` are not.
    let tree = moved_files_tree(TempTree::repo("rules-path-remedies"));
    assert_eq!(
        lint(&tree, &config),
        expect(
            &moved(
                "`packages/x/control/tsconfig.json`, `a/tsconfig.json`, `b/tsconfig.json`",
                "reference"
            ),
            "did you mean `src/app.rs`?",
            &create("docs/only.txt"),
        )
    );

    // Outside a Git work tree nothing is Git-ignored, so those candidates stand.
    let plain = moved_files_tree(TempTree::new("rules-path-remedies-plain"));
    assert_eq!(
        lint(&plain, &config),
        expect(
            &moved(
                "`generated/control/tsconfig.json`, `packages/x/control/tsconfig.json`, `a/tsconfig.json`",
                "reference"
            ),
            "did you mean `generated/apq.rs`, `src/app.rs`?",
            "`only.txt` exists at `generated/only.txt`; update the reference to point there",
        )
    );

    tree.write(
        "docs/guide.md",
        "`packages/x/control/tsconfig.json` `src/app.rs` `src/sub` `./src/sub/` `generated/gone` `N/A`\n\
         [moved](../packages/x/control/tsconfig.json)\n",
    );
    assert_eq!(lint(&tree, &config), NONE);
}

#[test]
fn path_refs_with_a_line_number_or_an_anchor_are_checked_as_the_file() {
    let tree = TempTree::new("rules-path-refs-locations");
    tree.write("src/app.rs", "");
    tree.write("docs/b.md", "# B\n");
    tree.write(
        "docs/a.md",
        "Fine `src/app.rs:12`, `@s/app.rs:1-9`, `docs/b.md#nowhere`, `gen/x.rs:3`.\n\
         Gone `src/apq.rs:12`, `@s/gone.rs:3:4`, `docs/gone.md#top`, `@s/../x.rs:1`.\n\
         Labels [`docs/b.md:1`](b.md) [`docs/no.md#x`](no.md#x).\n",
    );
    let config = "[[rules.path_refs]]\nid = 'paths'\nignore_paths = ['gen/*.rs']\n\
                  [rules.path_refs.prefix_roots]\n'@s' = 'src'\n";
    // The identity holds no line number, so it survives an edit of the suffix.
    assert_eq!(
        lint(&tree, config),
        [
            "paths docs/a.md:2:6 path_ref:src/apq.rs => did you mean `src/app.rs`?",
            "paths docs/a.md:2:23 path_ref:@s/gone.rs => fix the reference path, or create `src/gone.rs`",
            "paths docs/a.md:2:41 path_ref:docs/gone.md => fix the reference path, or create `docs/gone.md`",
            "paths docs/a.md:2:61 path_ref:@s/../x.rs => write a path that stays inside `src`",
            "LNK001 docs/a.md:3:30 link:no.md#x => fix the link path, or create `docs/no.md`",
        ]
    );
}

#[test]
fn doc_relative_path_refs_also_accept_paths_beside_the_document() {
    let tree = TempTree::repo("rules-path-refs-beside");
    // Only the package's own `out/` is ignored, not the one the path names from the root.
    tree.write(".gitignore", "/pkg/out/\n");
    for file in [
        "src/root.rs",
        "pkg/src/app.py",
        "pkg/api/v1/a.md",
        "shared/x.md",
    ] {
        tree.write(file, "");
    }
    tree.write(
        "pkg/README.md",
        "Beside: `src/app.py`, `./src/app.py`, `src/`, `../shared/x.md`, `../`, `api/v1`; from the root: `src/root.rs`.\n\
         Ignored only here: `out/run.json`.\n\
         Wrong: `src/gone.py`, `src/app.py/`, `../shared/gone.md`, `../../x.md`, `@s/app.py`, `api/v2`.\n",
    );
    let config = |key: &str| {
        format!(
            "[[rules.path_refs]]\nid = 'paths'\ncheck_dirs = true\n{key}\n\
             [rules.path_refs.prefix_roots]\n'@s' = 'src'\n"
        )
    };
    let found = |key: &str| -> Vec<String> {
        let findings = lint(&tree, &config(key));
        let written = findings.iter().map(|line| {
            let (_, rest) = line.split_once("path_ref:").expect("path_ref finding");
            rest.split(" => ").next().unwrap_or(rest).to_owned()
        });
        written.collect()
    };
    let wrong = [
        "src/gone.py",
        "src/app.py/",
        "../shared/gone.md",
        "../../x.md",
        "@s/app.py",
    ];
    // `api/` exists only beside the document, which is enough to make `api/v2` a path.
    assert_eq!(
        found("doc_relative = true"),
        [&wrong[..], &["api/v2"]].concat()
    );
    let mismatch = lint(&tree, &config("doc_relative = true")).swap_remove(1);
    assert!(
        mismatch.ends_with("drop the trailing `/`, or name the directory"),
        "{mismatch}"
    );
    // Off by default: each of them is looked up from the lint root alone.
    let by_default = [
        &[
            "src/app.py",
            "./src/app.py",
            "../shared/x.md",
            "../",
            "out/run.json",
        ][..],
        &wrong,
    ]
    .concat();
    assert_eq!(found(""), by_default);
}

#[cfg(unix)]
#[test]
fn an_unreadable_place_matters_only_when_the_other_does_not_settle_a_path_ref() {
    let tree = TempTree::repo("rules-path-refs-unreadable");
    tree.write(".gitignore", "/pkg/scripts\n");
    tree.write("scripts/preflight", "");
    // A link to itself cannot be resolved, like one into a mount this user cannot read.
    std::fs::create_dir(tree.path().join("pkg")).expect("create directory");
    std::os::unix::fs::symlink("scripts", tree.path().join("pkg/scripts")).expect("symlink");
    let config = "[settings]\nrespect_gitignore = true\n\
                  [[rules.path_refs]]\nid = 'paths'\ncheck_dirs = true\ndoc_relative = true\n";
    tree.write("pkg/README.md", "Run `scripts/preflight`.\n");
    assert_eq!(lint(&tree, config), NONE);

    std::fs::remove_dir_all(tree.path().join("scripts")).expect("remove directory");
    assert!(try_lint(&tree, config, None).is_err());
}

#[test]
fn a_link_label_naming_its_own_missing_target_is_left_to_the_link_rule() {
    let tree = TempTree::new("rules-path-refs-labels");
    tree.write("src/lib.rs", "");
    tree.write("docs/real.md", "");
    tree.write(
        "docs/a.md",
        "[`src/gone.rs`](../src/gone.rs) [the `docs/gone.md` file](gone.md)\n\
         [`sub/gone.md`](sub/gone.md) [`../docs/real.md`](real.md)\n\
         [`src/other.rs`](../src/gone.rs) [`src/lib.rs/`](../src/lib.rs)\n\
         [`@s/x.md`](@s/x.md) [`src/gone.rs`](file:///repo/src/gone.rs)\n",
    );
    // The label is a shorthand for the missing `src/x.md`, not for the linked file.
    tree.write("docs/@s/x.md", "");
    let mount = "file_url_roots = { '/repo' = '.' }";
    let config = "[[rules.path_refs]]\nid = 'paths'\ncheck_dirs = true\n\
                  [rules.path_refs.prefix_roots]\n'@s' = 'src'\n";
    let found = |config: &str| -> Vec<String> {
        let findings = lint(&tree, config).into_iter();
        let found = findings.map(|line| line.split(" => ").next().unwrap_or_default().to_owned());
        found.collect()
    };
    // A label that names something else, or a file as a directory, is still checked.
    assert_eq!(
        found(&format!("[settings]\n{mount}\n{config}")),
        [
            "LNK001 docs/a.md:1:1 link:../src/gone.rs",
            "LNK001 docs/a.md:1:33 link:gone.md",
            "LNK001 docs/a.md:2:1 link:sub/gone.md",
            "LNK001 docs/a.md:3:1 link:../src/gone.rs",
            "paths docs/a.md:3:2 path_ref:src/other.rs",
            "paths docs/a.md:3:35 path_ref:src/lib.rs/",
            "paths docs/a.md:4:2 path_ref:@s/x.md",
            "LNK001 docs/a.md:4:22 link:file%3A///repo/src/gone.rs",
        ]
    );
    // With `LNK001` off nothing else would report the missing targets.
    let alone = format!("[settings]\n{mount}\nignore_rules = ['LNK001']\n{config}");
    assert_eq!(
        found(&alone),
        [
            "paths docs/a.md:1:2 path_ref:src/gone.rs",
            "paths docs/a.md:1:38 path_ref:docs/gone.md",
            "paths docs/a.md:2:2 path_ref:sub/gone.md",
            "paths docs/a.md:3:2 path_ref:src/other.rs",
            "paths docs/a.md:3:35 path_ref:src/lib.rs/",
            "paths docs/a.md:4:2 path_ref:@s/x.md",
            "paths docs/a.md:4:23 path_ref:src/gone.rs",
        ]
    );
}

#[test]
fn path_refs_overflow_batches_handle_many_ignored_candidates_and_mixed_spellings() {
    let tree = TempTree::repo("rules-path-refs-overflow");
    // Ignore 18 same-name copies (`ignored_same_*`), 18 similar-stem copies (`ignored_sim_*`),
    // and `sub/foo.d/` as a directory only (not as a file).
    tree.write(
        ".gitignore",
        "ignored_same_*/\nignored_sim_*/\nsub/foo.d/\n",
    );
    for i in 0..18 {
        // > INITIAL_CANDIDATE_BATCH ignored same-name copies of `alpha.rs`, plus 18 ignored
        // similar-stem copies of `mod_999.rs`.
        tree.write(&format!("ignored_same_{i:02}/alpha.rs"), "");
        tree.write(&format!("ignored_sim_{i:02}/mod_99{}.rs", i % 9), "");
    }
    // Non-ignored fallback candidates beyond the initial batch cap.
    tree.write("live/alphb.rs", "");
    tree.write("live/mod_990.rs", "");
    tree.write("live/foo.d", "");
    tree.write(
        "docs/guide.md",
        "All same-name ignored: `src/alpha.rs`.\n\
         Many similar ignored: `src/mod_999.rs`.\n\
         Dir-ignored only: `sub/foo.d/` and `sub/foo.d`.\n",
    );

    assert_eq!(
        lint(&tree, &format!("{KEEP_GITIGNORED}{PATH_REFS}")),
        [
            "paths docs/guide.md:1:24 path_ref:src/alpha.rs => did you mean `live/alphb.rs`?",
            "paths docs/guide.md:2:23 path_ref:src/mod_999.rs => did you mean `live/mod_990.rs`?",
            "paths docs/guide.md:3:36 path_ref:sub/foo.d => `foo.d` exists at `live/foo.d`; update the reference to point there",
        ]
    );
}

#[test]
fn path_refs_shared_ignore_batches_preserve_ranked_candidate_order() {
    let tree = TempTree::repo("rules-path-refs-shared-ranking");
    tree.write(".gitignore", "aa*/\n");
    for i in 0..16 {
        tree.write(&format!("aa{i:02}/a/widget.rs"), "");
        tree.write(&format!("aa{i:02}/a/item_a.rs"), "");
    }
    for dir in ["bb/a", "cc/a", "dd/a", "zz0/b", "zz1/b", "zz2/b"] {
        tree.write(&format!("{dir}/widget.rs"), "");
        tree.write(&format!("{dir}/item_a.rs"), "");
    }
    tree.write(
        "docs/guide.md",
        "Same-name: `missing/a/widget.rs` and `missing/b/widget.rs`.\n\
         Similar-stem: `missing/a/ITEM_A.rs` and `missing/b/ITEM_A.rs`.\n",
    );

    assert_eq!(
        lint(&tree, &format!("{KEEP_GITIGNORED}{PATH_REFS}")),
        [
            "paths docs/guide.md:1:12 path_ref:missing/a/widget.rs => \
             `widget.rs` exists at `bb/a/widget.rs`, `cc/a/widget.rs`, `dd/a/widget.rs`; \
             update the reference to point there",
            "paths docs/guide.md:1:38 path_ref:missing/b/widget.rs => \
             `widget.rs` exists at `zz0/b/widget.rs`, `zz1/b/widget.rs`, `zz2/b/widget.rs`; \
             update the reference to point there",
            "paths docs/guide.md:2:15 path_ref:missing/a/ITEM_A.rs => \
             did you mean `bb/a/item_a.rs`, `cc/a/item_a.rs`, `dd/a/item_a.rs`?",
            "paths docs/guide.md:2:41 path_ref:missing/b/ITEM_A.rs => \
             did you mean `zz0/b/item_a.rs`, `zz1/b/item_a.rs`, `zz2/b/item_a.rs`?",
        ]
    );
}

#[test]
fn missing_remedies_filter_cross_extension_and_wrong_type_fuzzy_matches() {
    let config = format!("{DOCS_ONLY}\n{PATH_REFS}");
    let tree = TempTree::new("rules-remedy-extensions");
    for file in [
        "src/diagnostic.rs",
        "src/workspace/index.rs",
        "docs/dist.md",
        "docs/index.md",
        "site/landing.HTML",
        "scripts/Makefile",
        "a/ref/guide.md",
        "b/ref/guide.md",
        "c/ref/guide.md",
        "ref/guide.md",
    ] {
        tree.write(file, "");
    }
    tree.write(
        "docs/a.md",
        "Refs `./dist` `about/index.html` `about/landng.html` `docs/Makefile` `./Makefil`.\n\
         [dist](../dist)\n\
         [diag](../dgnstic)\n\
         [page](../about/index.html)\n\
         [exact](../ref/guide)\n\
         [typo](../ref/gudie)\n\
         ![img](../ref/guide)\n",
    );
    let path_ref = |at: &str, written: &str, remedy: &str| {
        format!("paths docs/a.md:{at} path_ref:{written} => {remedy}")
    };
    assert_eq!(
        lint(&tree, &config),
        [
            // Extensionless `./dist` and `about/index.html` never suggest `.rs` or `.md` files.
            path_ref("1:6", "./dist", "fix the reference path, or create `dist`"),
            path_ref(
                "1:15",
                "about/index.html",
                "fix the reference path, or create `about/index.html`",
            ),
            // Same-extension typos (case-insensitive) and extensionless moves/typos stay intact.
            path_ref("1:34", "about/landng.html", "did you mean `site/landing.HTML`?"),
            path_ref(
                "1:54",
                "docs/Makefile",
                "`Makefile` exists at `scripts/Makefile`; update the reference to point there",
            ),
            path_ref("1:70", "./Makefil", "did you mean `scripts/Makefile`?"),
            // Extensionless Markdown link matches `.md` (never `.rs`); exact parent outranks deeper suffixes.
            "LNK001 docs/a.md:2:1 link:../dist => did you mean `docs/dist.md`?".to_owned(),
            "LNK001 docs/a.md:3:1 link:../dgnstic => fix the link path, or create `dgnstic`".to_owned(),
            "LNK001 docs/a.md:4:1 link:../about/index.html => fix the link path, or create `about/index.html`".to_owned(),
            "LNK001 docs/a.md:5:1 link:../ref/guide => did you mean `ref/guide.md`, `a/ref/guide.md`, `b/ref/guide.md`?".to_owned(),
            "LNK001 docs/a.md:6:1 link:../ref/gudie => did you mean `a/ref/guide.md`, `b/ref/guide.md`, `c/ref/guide.md`?".to_owned(),
            // Image links do not default to `.md`.
            "LNK001 docs/a.md:7:1 link:../ref/guide => fix the link path, or create `ref/guide`".to_owned(),
        ]
    );

    tree.write(
        "docs/a.md",
        "Refs `site/landing.HTML` `scripts/Makefile`.\n[guide](../ref/guide.md)\n",
    );
    assert_eq!(lint(&tree, &config), NONE);
}

#[test]
fn wikilink_remedies_share_moved_candidates_extension_filter_and_dir_exclusions() {
    // Explicit `ignore = []` indexes `.git/` and `node_modules/` so this proves `LNK004`
    // filters suggestions through `PathIndex::remedy_files`, not `index.files()`.
    let config = "[settings]\nignore = []\ninclude = ['docs/**']\n";
    let tree = TempTree::new("rules-wikilink-remedy-filter");
    for file in [
        "node_modules/pkg/secret.md",
        ".git/internal.md",
        "docs/missing.md",
        "src/diagnostic.rs",
        "ref/guide.md",
        "ref/spec notes.md",
        "notes/v1.2 notes.md",
        "img/logo.png",
    ] {
        tree.write(file, "");
    }
    tree.write(
        "docs/a.md",
        "[[secrt]]\n\
         [[internl]]\n\
         ![[missing.png]]\n\
         [[dist]]\n\
         ![[lgo.png]]\n\
         [[old/guide.md]]\n\
         ![[old/logo.png]]\n\
         [[v1.2 note]]\n\
         [[spec%20note]]\n",
    );
    assert_eq!(
        lint(&tree, config),
        [
            "LNK004 docs/a.md:1:1 link:secrt => fix the target name, or create the note",
            "LNK004 docs/a.md:2:1 link:internl => fix the target name, or create the note",
            "LNK004 docs/a.md:3:1 link:missing.png => fix the target name, or create the note",
            "LNK004 docs/a.md:4:1 link:dist => fix the target name, or create the note",
            "LNK004 docs/a.md:5:1 link:lgo.png => did you mean `img/logo.png`?",
            "LNK004 docs/a.md:6:1 link:old/guide.md => `guide.md` exists at `ref/guide.md`; update the wikilink to point there",
            "LNK004 docs/a.md:7:1 link:old/logo.png => `logo.png` exists at `img/logo.png`; update the embed to point there",
            "LNK004 docs/a.md:8:1 link:v1.2 note => did you mean `notes/v1.2 notes.md`?",
            "LNK004 docs/a.md:9:1 link:spec%2520note => did you mean `ref/spec notes.md`?",
        ]
    );

    tree.write(
        "docs/a.md",
        "[[guide]] ![[logo.png]] [[v1.2 notes]] [[spec notes]]\n",
    );
    assert_eq!(lint(&tree, config), NONE);
}

#[test]
fn source_coverage_uses_real_fallbacks_and_rejects_virtual_registry_entries() {
    let tree = TempTree::new("published-coverage");
    let config = r#"[settings]
include = ["index.md"]
link_extension_aliases = { ".html" = [".md"] }
generated_targets = ["virtual/*.md"]
file_url_roots = { "/repo" = "." }
[[rules.registry]]
id = "index"
index = "index.md"
source_glob = "pages/*.md"
match_by_stem = true
[[rules.generated]]
id = "toc"
files = ["index.md"]
start_marker = "<!-- start -->"
end_marker = "<!-- end -->"
source_glob = "pages/*.md"
[[rules.facts]]
id = "facts"
require_links_to = ["pages/*.md"]
forbid_links_to = ["virtual/**"]
"#;
    tree.write("pages/topic.md", "");
    let write = |body| {
        tree.write(
            "index.md",
            format!("<!-- start -->\n{body}\n<!-- end -->\n"),
        );
    };
    write("[topic](pages/topic.html)");
    assert_eq!(lint(&tree, config), NONE);
    write(
        "[virtual](virtual/topic.md)\n[mount](file:///repo/virtual/topic.md)\n[bad](<]https://example.org>)",
    );
    let findings = lint(&tree, config);
    let matching = |text: &str| findings.iter().filter(|line| line.contains(text)).count();
    assert_eq!(findings.len(), 7, "{findings:#?}");
    assert_eq!(matching("point the entry at an existing file"), 3);
    assert_eq!(matching("add a link to `pages/topic.md`"), 2);
    assert_eq!(matching("require_links_to:pages/*.md"), 1);
    assert_eq!(matching("remove stray delimiters around the URL"), 1);
}

#[test]
fn skipped_file_urls_are_counted_only_where_lnk003_would_report_them() {
    let config = "[settings]\ninclude = ['docs/**']\n\
                  ignore_unmounted_file_urls = ['file://offline']\n\
                  [settings.file_url_roots]\n'/repo' = '.'\n\
                  [[kinds]]\nname = 'quiet'\nfiles = ['docs/quiet.md']\nignore_rules = ['LNK003']\n\
                  [[kinds]]\nname = 'old'\nfiles = ['docs/old.md']\nscope = 'archive'\n";
    let skipped = "[x](file://offline/x.md)\n";
    let live = "[one](file://offline/a.md) [again](file://offline/a.md)\n\n\
                [mounted](file:///repo/ref/extra.md#top) [reported](file://server/a.md)\n";
    let documents = [
        ("docs/live.md", live),
        ("docs/quiet.md", skipped),
        ("docs/old.md", skipped),
        // Loaded for its anchors, but not a lint target.
        ("ref/extra.md", "# Top\n\n[x](file://offline/x.md)\n"),
    ];
    let count = |config: &str| {
        let report = memory_report(&documents, config);
        let codes = report
            .findings()
            .iter()
            .map(|found| found.code().to_owned());
        (codes.collect::<Vec<_>>(), report.skipped_links())
    };
    assert_eq!(count(config), (vec!["LNK003".to_owned()], 2));
    // The other links are skipped too once their documents run `LNK003`.
    let everywhere = config
        .replace("ignore_rules = ['LNK003']\n", "")
        .replace("scope = 'archive'\n", "");
    assert_eq!(count(&everywhere), (vec!["LNK003".to_owned()], 4));
    let off = config.replacen("[settings]\n", "[settings]\nignore_rules = ['LNK003']\n", 1);
    assert_eq!(count(&off), (Vec::new(), 0));
}

#[test]
fn registry_rules_compare_index_links_with_source_files() {
    let config = |extra: &str| {
        format!(
            "{NO_LINK_RULES}ignore_unmounted_file_urls = ['file://offline']\n\
             [[rules.registry]]\nid = 'adr-index'\nindex = 'adr/README.md'\n\
             source_glob = 'adr/0*.md'\n{extra}"
        )
    };
    let tree = TempTree::new("rules-registry");
    for file in [
        "adr/0001-first.md",
        "adr/0002-second.md",
        "adr/0003-third.md",
        "guides/0003-third.md",
        "other/notes.md",
    ] {
        tree.write(file, "");
    }
    // `0001` is listed twice, `0009` is gone (twice), a valid link leaves the glob, `0003`
    // is listed by a file of the same stem elsewhere, and the `0002` entry is stale. A URL
    // of an undeclared scheme lists nothing either, while an exempt `file:` URL is no
    // entry at all.
    tree.write(
        "adr/README.md",
        "# ADRs\n\n\
         - [First](0001-first.md) and again [First](0001-first.md#top)\n\
         - [Gone](0009-gone.md) and [Gone again](0009-gone.md)\n\
         - [Notes](../other/notes.md) [web](https://example.com) [self](#adrs)\n\
         - [Third elsewhere](../guides/0003-third.md)\n\
         - [Old second](../old/0002-second.md)\n\
         - [App second](app://adr/0002-second.md) [Offline](file://offline/adr/0002-second.md)\n",
    );
    let stale = "point the entry at an existing file, or remove it";
    let gone = format!("adr-index adr/README.md:4:3 registry:0009-gone.md => {stale}");
    let old = format!("adr-index adr/README.md:7:3 registry:../old/0002-second.md => {stale}");
    let app = format!("adr-index adr/README.md:8:3 registry:app%3A//adr/0002-second.md => {stale}");
    let unlisted = |key: &str, link: &str| {
        format!(
            "adr-index adr/README.md registry:{key} => add a link to `{link}`, or remove the file"
        )
    };
    assert_eq!(
        lint(&tree, &config("")),
        [
            unlisted("adr/0002-second.md", "0002-second.md"),
            unlisted("adr/0003-third.md", "0003-third.md"),
            gone.clone(),
            old.clone(),
            app.clone(),
        ]
    );
    // By stem, a file elsewhere lists `0003`, but the missing `0002` link lists nothing.
    assert_eq!(
        lint(&tree, &config("match_by_stem = true")),
        [unlisted("0002-second", "0002-second.md"), gone, old, app]
    );

    tree.write(
        "adr/README.md",
        "[First](0001-first.md) [[0002-second]] ![Third](<0003-third.md>) [Notes](../other/notes.md)\n",
    );
    assert_eq!(lint(&tree, &config("")), NONE);
    assert_eq!(lint(&tree, &config("match_by_stem = true")), NONE);
}

#[test]
fn registry_exclusions_lift_the_duty_to_list_but_not_broken_entries() {
    let config = "[settings]\nignore_rules = ['LNK']\n\n\
                  [[rules.registry]]\nid = 'adr-index'\nindex = 'adr/README.md'\n\
                  source_glob = 'adr/*.md'\nexclude = ['adr/0000-*.md', 'adr/drafts/**']\n";
    let tree = TempTree::new("rules-registry-exclude");
    for file in [
        "adr/0000-template.md",
        "adr/0001-first.md",
        "adr/0002-second.md",
    ] {
        tree.write(file, "");
    }
    // The template is not owed a link, yet an entry for a missing excluded file is as
    // broken as any other.
    tree.write(
        "adr/README.md",
        "[First](0001-first.md) [Old template](0000-old.md)\n",
    );
    assert_eq!(
        lint(&tree, config),
        [
            "adr-index adr/README.md registry:adr/0002-second.md => add a link to `0002-second.md`, or remove the file",
            "adr-index adr/README.md:1:24 registry:0000-old.md => point the entry at an existing file, or remove it",
        ]
    );
    // Listing an excluded file anyway is allowed.
    tree.write(
        "adr/README.md",
        "[First](0001-first.md) [Second](0002-second.md) [Template](0000-template.md)\n",
    );
    assert_eq!(lint(&tree, config), NONE);
}

#[test]
fn registry_rules_check_an_unchanged_index_when_a_source_changed() {
    let config = "[[rules.registry]]\nid = 'adr-index'\nindex = 'adr/README.md'\n\
                  source_glob = 'adr/0*.md'\nexclude = ['adr/0000-template.md']\n\n\
                  [[rules.registry]]\nid = 'diagrams'\nindex = 'adr/README.md'\n\
                  source_glob = 'adr/img/*.svg'\n";
    let diff = |tree: &TempTree| try_lint(tree, config, Some("HEAD")).expect("lint");
    let unlisted = |rule: &str, source: &str, link: &str| {
        format!(
            "{rule} adr/README.md registry:{source} => add a link to `{link}`, or remove the file"
        )
    };
    let stale = |rule: &str, at: &str, entry: &str| {
        format!(
            "{rule} adr/README.md:{at} registry:{entry} => point the entry at an existing file, or remove it"
        )
    };
    let tree = TempTree::repo("rules-registry-diff");
    // The index carries a broken link that is no entry of the changed kind: as long as
    // the index is not a lint target, only a selected registry rule may report on it.
    tree.write("adr/README.md", "[First](0001-first.md) [gone](gone.md)\n");
    tree.write("adr/0001-first.md", "Fine.\n");
    tree.write("adr/0000-template.md", "Fine.\n");
    tree.write("notes.md", "Fine.\n");
    tree.commit_all("base");
    assert_eq!(diff(&tree), NONE);

    // An excluded source and an unrelated document select no rule.
    tree.write("adr/0000-template.md", "Edited.\n");
    tree.write("notes.md", "Edited.\n");
    assert_eq!(diff(&tree), NONE);

    // A new document that the unchanged index does not list: the rule checks the whole
    // index once, and no other rule reports on it.
    tree.write("adr/0002-second.md", "Fine.\n");
    let adr_gone = stale("adr-index", "1:24", "gone.md");
    assert_eq!(
        diff(&tree),
        [
            unlisted("adr-index", "adr/0002-second.md", "0002-second.md"),
            adr_gone.clone(),
        ]
    );

    // A source that is no document selects its own rule; rules sharing an index stay
    // independent, so each reports the broken entry under its own ID.
    tree.write("adr/img/flow.svg", "<svg/>");
    assert_eq!(
        diff(&tree),
        [
            unlisted("adr-index", "adr/0002-second.md", "0002-second.md"),
            unlisted("diagrams", "adr/img/flow.svg", "img/flow.svg"),
            adr_gone,
            stale("diagrams", "1:24", "gone.md"),
        ]
    );

    // Both sides changed: the index is now a target, so the link rule sees it as well,
    // and each registry rule still runs exactly once.
    tree.write(
        "adr/README.md",
        "[First](0001-first.md) [Second](0002-second.md) ![Flow](img/flow.svg) [gone](gone.md)\n",
    );
    assert_eq!(
        diff(&tree),
        [
            "LNK001 adr/README.md:1:71 link:gone.md => fix the link path, or create `adr/gone.md`"
                .to_owned(),
            stale("adr-index", "1:71", "gone.md"),
            stale("diagrams", "1:71", "gone.md"),
        ]
    );
    tree.write(
        "adr/README.md",
        "[First](0001-first.md) [Second](0002-second.md) ![Flow](img/flow.svg)\n",
    );
    assert_eq!(diff(&tree), NONE);

    // Deleting a listed document leaves a stale entry in the again unchanged index.
    tree.commit_all("listed");
    tree.git(&["rm", "--quiet", "adr/0001-first.md"]);
    assert_eq!(diff(&tree), [stale("adr-index", "1:1", "0001-first.md")]);
}

#[test]
fn generated_rules_require_a_complete_section_between_marker_lines() {
    let config = "[[rules.generated]]\nid = 'toc'\nfiles = ['*.md']\nstart_marker = '<!-- toc:start -->'\n\
                  end_marker = '<!-- toc:end -->'\nsource_glob = 'docs/*.md'\n";
    let tree = TempTree::new("rules-generated");
    tree.write("docs/a.md", "");
    tree.write("docs/b c.md", "");
    let (start, end) = ("<!-- toc:start -->", "<!-- toc:end -->");
    // A fenced example of the markers is not a section.
    tree.write(
        "absent.md",
        format!("Example:\n\n```md\n{start}\n- [a](docs/a.md)\n{end}\n```\n"),
    );
    tree.write(
        "reversed.md",
        format!("{end}\n\n{start}\n- [a](docs/a.md)\n"),
    );
    tree.write(
        "unclosed.md",
        format!("Intro.\n\n{start}\n- [a](docs/a.md)\n"),
    );
    tree.write("empty.md", format!("{start}\n\n  \n{end}\n"));
    // `b c.md` is linked, but only outside the section.
    tree.write(
        "outside.md",
        format!("[a](docs/a.md) [b](docs/b%20c.md)\n\n  {start}\n- [a](docs/a.md)\n{end}\n"),
    );
    let finding = |location: &str, item: &str, remedy: &str| {
        format!("toc {location} generated:<!-- toc%3Astart -->{item} => {remedy}")
    };
    assert_eq!(
        lint(&tree, config),
        [
            finding(
                "absent.md",
                "",
                "add a `<!-- toc:start -->` line and a `<!-- toc:end -->` line, and generate the section between them",
            ),
            finding("empty.md:1:1", "", "regenerate the section"),
            finding(
                "outside.md:3:1",
                ":docs/b c.md",
                "regenerate the section, or add a link to `docs/b c.md` inside it",
            ),
            finding(
                "reversed.md:3:1",
                "",
                "put the `<!-- toc:end -->` line after the `<!-- toc:start -->` line",
            ),
            finding(
                "unclosed.md:3:1",
                "",
                "add a `<!-- toc:end -->` line where the generated section ends",
            ),
        ]
    );

    for seeded in [
        "absent.md",
        "reversed.md",
        "unclosed.md",
        "empty.md",
        "outside.md",
    ] {
        std::fs::remove_file(tree.path().join(seeded)).expect("remove seeded file");
    }
    // Links are taken from the stored occurrences by byte span: multi-byte text before the
    // section, a percent-encoded destination, and a reference definition after it.
    tree.write(
        "README.md",
        format!("Ünï ✓ intro\n\n{start}\n- [a][a-ref]\n- [b](docs/b%20c.md)\n{end}\n\n[a-ref]: docs/a.md\n"),
    );
    assert_eq!(lint(&tree, config), NONE);
}

#[test]
fn facts_allowlists_report_every_link_to_a_file_outside_the_allowed_targets() {
    let config = "[settings]\ninclude = ['hubs/**']\nignore_rules = ['LNK']\n\n\
                  [[rules.facts]]\nid = 'hub'\nallow_links_to = ['notes/*.md', 'img/*.png']\n";
    let tree = TempTree::new("rules-facts-allow");
    for file in [
        "notes/a.md",
        "archive/old.md",
        "img/logo.png",
        "img/raw.svg",
    ] {
        tree.write(file, "");
    }
    // A frontmatter wikilink, a repeated link, and an image all count; a link to this
    // document, a broken link, and an external URL lead to no other file.
    tree.write(
        "hubs/bad.md",
        "---\nrelated: \"[[old]]\"\n---\n## Top\n\n\
         [a](../notes/a.md) [old](../archive/old.md) [old again](../archive/old.md#x)\n\
         ![logo](../img/logo.png) ![raw](../img/raw.svg)\n\
         [self](#top) [[#Top]] [me](bad.md) [gone](../notes/gone.md) [web](https://example.com/archive/old.md)\n",
    );
    let outside = |at: &str, target: &str| {
        format!(
            "hub hubs/bad.md:{at} fact:allow_links_to:{target} => remove the link, or link to a file matching `notes/*.md`, `img/*.png`"
        )
    };
    assert_eq!(
        lint(&tree, config),
        [
            outside("2:11", "archive/old.md"),
            outside("6:20", "archive/old.md"),
            outside("6:45", "archive/old.md"),
            outside("7:26", "img/raw.svg"),
        ]
    );

    // An allowlist demands no link, so a document without any is clean.
    tree.write(
        "hubs/bad.md",
        "---\nrelated: \"[[a]]\"\n---\n[a](../notes/a.md) ![logo](../img/logo.png)\n",
    );
    tree.write("hubs/empty.md", "No links.\n");
    assert_eq!(lint(&tree, config), NONE);
}

/// Only `notes/` is linted, so every other document is context loaded on demand.
const FACTS: &str = "\
[settings]
include = ['notes/**']
ignore_rules = ['LNK']

[[rules.facts]]
id = 'notes'
foreign_key = { field = 'project', targets = ['projects/*.md', 'notes/selfish.md'] }
require_links_to = ['decisions/**', 'notes/selfish.md']
forbid_target_frontmatter = { status = ['superseded', 'retired'] }
target_replacement_field = 'superseded_by'
forbid_links_to = ['archive/**', 'notes/selfish.md']
require_inbound_from = ['hubs/*.md', 'notes/selfish.md']
date_order = ['created', 'reviewed', 'updated']
date_within_linked = { field = 'date', targets = ['sprints/*.md'], start = 'starts', end = 'ends' }
";

#[test]
fn facts_rules_check_links_frontmatter_and_dates_across_documents() {
    let tree = TempTree::new("rules-facts");
    for (file, frontmatter) in [
        ("projects/apollo.md", ""),
        ("people/ada.md", ""),
        ("archive/a.md", ""),
        ("decisions/d1.md", "status: accepted\n"),
        (
            "decisions/old.md",
            "status: superseded\nsuperseded_by: \"[[d1]]\"\n",
        ),
        ("decisions/tagged.md", "status: [draft, retired]\n"),
        ("sprints/s1.md", "starts: 2024-03-01\nends: 2024-03-10\n"),
        ("sprints/s2.md", "starts: 2024-03-10\nends: 2024-03-20\n"),
        ("sprints/open.md", "starts: 2024-01-01\nends: soon\n"),
    ] {
        tree.write(file, format!("---\n{frontmatter}---\n"));
    }
    tree.write("hubs/index.md", "[good](../notes/good.md) [self](#top)\n");
    tree.write(
        "notes/bad.md",
        "---\n\
         project: [\"[[ada]]\", \"[[Nope]]\", \"[[#Local]]\", \"[[apollo]]\"]\n\
         related: \"[[Nowhere]]\"\n\
         created: 2024-03-05\n\
         reviewed: 2024-03-01\n\
         updated: 2024-03-03\n\
         date: 2024-03-15\n\
         ---\n\
         ## Local\n\n\
         [self](#local) [[#Local]] [archived](../archive/a.md)\n\
         [old](../decisions/old.md) [tagged](../decisions/tagged.md) [old again](../decisions/old.md)\n\
         [s1](../sprints/s1.md) [s2](../sprints/s2.md) [open](../sprints/open.md)\n",
    );
    // Broken YAML hides the frontmatter checks only: the link checks still run. Its link
    // to `bad.md` comes from the wrong place to satisfy `require_inbound_from`.
    tree.write(
        "notes/lonely.md",
        "---\nbroken: [\n---\n[jump](#x) [again]() [bad](bad.md)\n",
    );
    // Every glob of the link checks matches this document, but it only links to itself.
    tree.write(
        "notes/selfish.md",
        "---\nproject: \"[[selfish]]\"\n---\n## Top\n\n[jump](#top) [[#Top]] [me](selfish.md)\n",
    );
    // Dates equal to a range end are inside it, and equal dates are in order.
    tree.write(
        "notes/good.md",
        "---\nproject: \"[[apollo]]\"\ncreated: 2024-03-01\nreviewed: 2024-03-01\n\
         updated: 2024-03-02\ndate: 2024-03-10\nstatus: superseded\n---\n## Top\n\n\
         [top](#top) [d1](../decisions/d1.md) [s1](../sprints/s1.md) [s2](../sprints/s2.md)\n\
         [open](../sprints/open.md)\n",
    );
    let project =
        "set `project` to a `[[link]]` to a document matching `projects/*.md`, `notes/selfish.md`";
    let fact = |location: &str, edge: &str, remedy: &str| {
        format!("notes notes/{location} fact:{edge} => {remedy}")
    };
    let old = "link to `[[d1]]` instead, which `superseded_by` of `decisions/old.md` names as its replacement";
    let inbound = |note: &str| {
        let remedy = format!(
            "link to `notes/{note}` from a document matching `hubs/*.md`, `notes/selfish.md`"
        );
        fact(
            note,
            "require_inbound_from:hubs/*.md, notes/selfish.md",
            &remedy,
        )
    };
    let outbound = |note: &str| {
        fact(
            note,
            "require_links_to:decisions/**, notes/selfish.md",
            "add a link to a document matching `decisions/**`, `notes/selfish.md`",
        )
    };
    assert_eq!(
        lint(&tree, FACTS),
        [
            inbound("bad.md"),
            fact("bad.md:2:12", "foreign_key.project:ada", project),
            fact("bad.md:2:23", "foreign_key.project:Nope", project),
            fact("bad.md:2:35", "foreign_key.project:#Local", project),
            fact(
                "bad.md:5:1",
                "date_order:created,reviewed",
                "set `reviewed` to 2024-03-05 or later, or correct `created`",
            ),
            fact(
                "bad.md:7:1",
                "date_within_linked.date:sprints/s1.md",
                "set `date` to a date within 2024-03-01..2024-03-10, or link a document whose range contains it",
            ),
            fact(
                "bad.md:11:27",
                "forbid_links_to:archive/a.md",
                "remove the link, or link to a document outside `archive/**`, `notes/selfish.md`",
            ),
            fact("bad.md:12:1", "forbid_target_frontmatter.status:decisions/old.md", old),
            fact(
                "bad.md:12:28",
                "forbid_target_frontmatter.status:decisions/tagged.md",
                "link to a document whose `status` is not `retired`, or remove the link",
            ),
            fact("bad.md:12:61", "forbid_target_frontmatter.status:decisions/old.md", old),
            inbound("lonely.md"),
            outbound("lonely.md"),
            "FMT001 notes/lonely.md:3:1 doc => make the block one YAML mapping of `key: value` lines closed by `---`".to_owned(),
            inbound("selfish.md"),
            outbound("selfish.md"),
            fact("selfish.md:2:11", "foreign_key.project:selfish", project),
        ]
    );

    // `good.md` is clean although its own `status` is forbidden: it only jumps to itself.
    for seeded in ["notes/bad.md", "notes/lonely.md", "notes/selfish.md"] {
        std::fs::remove_file(tree.path().join(seeded)).expect("remove seeded file");
    }
    assert_eq!(lint(&tree, FACTS), NONE);
}

#[test]
fn duplicate_policy_controls_publication_independently_of_str001() {
    let tree = TempTree::new("published-headings");
    let source = "## History {#early}\n## History\n## History\n## History\n[ok](#early) [repeat](#history-1)\n";
    tree.write("a.md", source);
    assert_eq!(lint(&tree, ""), NONE);
    let config = "[settings]\nduplicate_heading_slugs = 'error'\n";
    let missing = "LNK002 a.md:5:14 link:#history-1 => did you mean `#history`?";
    assert_eq!(
        lint(&tree, config),
        [
            "STR001 a.md:3:1 heading:history => rename this heading or give it an explicit ID other than `history`",
            "STR001 a.md:4:1 heading:history => rename this heading or give it an explicit ID other than `history`",
            missing,
        ]
    );
    let links = format!("{config}ignore_rules = ['STR001']");
    assert_eq!(lint(&tree, &links), [missing]);
    tree.write("a.md", format!("{source}\n## New {{#history-1}}\n"));
    assert_eq!(lint(&tree, &links), NONE);

    tree.write("a.md", "## History\n## History {:#early}\n## History {: #history }\n\n<span id='history'></span>\n");
    for mode in ["suffix", "error"] {
        let config = format!(
            "[settings]\nduplicate_heading_slugs = '{mode}'\nreserved_heading_ids = ['early']"
        );
        assert_eq!(
            lint(&tree, &config),
            [
                "STR001 a.md:2:1 heading:early => rename the heading, or give it another ID such as `{#early-section}`",
                "STR001 a.md:3:1 heading:history => give this heading an ID other than `history`",
            ]
        );
    }
}

#[test]
fn fragments_use_only_published_ids_but_kinds_and_wikilinks_use_visible_text() {
    let tree = TempTree::new("fragment-metadata");
    tree.write("a.md", "## Intro {: #start .chapter }\n[ok](#start) [[#Intro]]\n[missing](#intro)\n[guide](guide.html#keyring-provider) [span](guide.mdx#legacy)\n[typo](guide.mdx#keyring-provide)\n[repeat](guide.mdx#history-1)\n");
    tree.write("guide.mdx", "<Callout>\n    ## Keyring provider {: #keyring-provider }\n    ## History\n    ## History\n    <span id='legacy'></span>\n</Callout>\n");
    let config = r#"[settings]
duplicate_heading_slugs = "error"
jsx_component_files = ["**/*.mdx"]
link_extension_aliases = { ".html" = [".mdx"] }
[[kinds]]
name = "chapter"
files = ["a.md"]
required_headings = ["Intro"]
"#;
    assert_eq!(
        lint(&tree, config),
        [
            "LNK002 a.md:3:1 link:#intro => use one of the 1 anchor(s) this document declares, such as `#start`",
            "LNK002 a.md:5:1 link:guide.mdx#keyring-provide => did you mean `#keyring-provider`?",
            "LNK002 a.md:6:1 link:guide.mdx#history-1 => did you mean `#history`?",
        ]
    );
}

#[test]
fn markdown_children_are_independent_opt_ins_and_report_each_use_once() {
    let tree = TempTree::new("container-links");
    let admonitions = "admonition_tab_files = ['a.md']\n";
    let jsx = "jsx_component_files = ['a.md']\n";
    let config = |keys: &str| format!("[settings]\n{keys}select = ['LNK001', 'LNK002']\n");
    for opener in [
        "!!! note",
        "??? tip",
        "???+ info \"Title\"",
        "=== 'Tab'",
        "=== \"Tab\"",
    ] {
        tree.write("a.md", format!("{opener}\n\n    [broken](missing)\n    ![image](absent.png)\n    [fragment](#gone)\n"));
        assert_eq!(lint(&tree, &config(jsx)), NONE);
        let found = lint(&tree, &config(admonitions));
        assert_eq!(found.len(), 3, "{opener}");
        assert!(found[0].starts_with("LNK001 a.md:3:5 link:missing "));
        assert!(found[1].starts_with("LNK001 a.md:4:5 link:absent.png "));
        assert!(found[2].starts_with("LNK002 a.md:5:5 link:#gone "));
    }
    for tag in [
        "Aside", "Callout", "Details", "Dialog", "Section", "Table", "Link", "FAQ",
    ] {
        tree.write("a.md", format!("<{tag} id='prop'>\n    [broken](missing)\n    ![image](absent.png)\n</{tag}>\n[after](#prop)\n"));
        assert_eq!(lint(&tree, &config(admonitions)), NONE);
        let found = lint(&tree, &config(jsx));
        assert_eq!(found.len(), 3, "{tag}");
        assert!(found[0].starts_with("LNK001 a.md:2:5 link:missing "));
        assert!(found[1].starts_with("LNK001 a.md:3:5 link:absent.png "));
        assert!(found[2].starts_with("LNK002 a.md:5:1 link:#prop "));
    }
    tree.write("a.md", "<Tabs>\n  <TabItem>\n    !!! note\n        [broken](missing)\n\n    <DIV id='ok'>\n    [opaque](ignored)\n    </DIV>\n  </TabItem>\n</Tabs>\n[fragment](#ok)\n");
    let found = lint(
        &tree,
        &format!("[settings]\n{admonitions}{jsx}select = ['LNK', 'STR003']"),
    );
    assert_eq!(found.len(), 2);
    assert!(found[0].starts_with("LNK001 a.md:4:9 link:missing "));
    assert!(found[1].starts_with("STR003 a.md:6:5 match:<DIV id='ok'> "));
}

#[test]
fn admonition_fences_only_hint_and_report_when_they_reach_eof() {
    let tree = TempTree::new("container-fences");
    let config = "[settings]\nadmonition_tab_files = ['a.md']";
    let start = "[link](#hidden)\n\n!!! note\n\n    ~~~md\n\n    ## Hidden\n    [code](missing)\n";
    for tail in ["    ~~~\n", "## Outside\n"] {
        tree.write("a.md", format!("{start}{tail}"));
        let found = lint(&tree, config);
        assert_eq!(found.len(), 1);
        assert!(found[0].starts_with("LNK002 a.md:1:1 link:#hidden "));
        assert!(!found[0].contains("never closed"));
    }
    tree.write("a.md", start);
    let found = lint(&tree, config);
    assert_eq!(found.len(), 2);
    assert!(found[0].contains("code fence opened on line 5 of this document is never closed"));
    assert_eq!(
        found[1],
        "STR005 a.md:5:5 doc => add a closing ~~~ line where the code ends"
    );
}

#[test]
fn container_text_rules_use_original_prose_labels_and_exclusions() {
    let tree = TempTree::new("container-text");
    tree.write("a.md", "!!! note\n\n    TODO [TODO](TODO) `TODO`\n\n    <Aside>\n        TODO\n\n            TODO\n\n        ~~~\n        TODO\n        ~~~\n    </Aside>\n");
    let hits = |overrides: &str, urls: &str| {
        let config = format!(
            "{NO_LINK_RULES}admonition_tab_files = ['a.md']\njsx_component_files = ['a.md']\n\
            [[rules.pattern]]\nid = 'ban'\npattern = 'TODO'\n{overrides}\n{urls}\n\
            [[rules.vocabulary]]\nid = 'terms'\nterms = [{{ prefer = 'done', avoid = ['TODO'] }}]\n{overrides}"
        );
        lint(&tree, &config)
            .into_iter()
            .map(|line| line.split(" match:").next().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let prose = [
        "ban a.md:3:5",
        "terms a.md:3:5",
        "ban a.md:3:11",
        "terms a.md:3:11",
        "ban a.md:6:9",
        "terms a.md:6:9",
    ];
    assert_eq!(hits("", ""), prose);
    assert_eq!(
        hits(
            "exclude_code_blocks = false\nexclude_inline_code = false",
            "exclude_urls = false"
        ),
        [
            prose[0],
            prose[1],
            prose[2],
            prose[3],
            "ban a.md:3:17",
            "ban a.md:3:24",
            "terms a.md:3:24",
            prose[4],
            prose[5],
            "ban a.md:8:13",
            "terms a.md:8:13",
            "ban a.md:11:9",
            "terms a.md:11:9",
        ]
    );
}

/// Tree with a link to itself at `at`, which cannot be examined even by root, like one
/// into a mount this user cannot read.
#[cfg(unix)]
fn tree_with_unresolved(name: &str, at: &str) -> TempTree {
    let tree = TempTree::new(name);
    tree.write(at, "");
    let link = tree.path().join(at);
    std::fs::remove_file(&link).expect("make room for the link");
    std::os::unix::fs::symlink(link.file_name().expect("name"), &link).expect("symlink");
    tree
}

#[cfg(unix)]
#[test]
fn an_unresolved_link_nothing_depends_on_does_not_stop_a_lint() {
    let tree = tree_with_unresolved("rules-unresolved-unrelated", "data/loop.txt");
    tree.write("near/note.md", "");
    // A nearer readable note wins over the link, which is not even offered as a remedy.
    tree.write("near/a.md", "[[note]] [b](b.md)\n");
    tree.write("near/b.md", "[gone](loop.txt)\n");
    let far = tree.path().join("far.d");
    std::fs::create_dir(&far).expect("create directory");
    std::os::unix::fs::symlink("note.md", far.join("note.md")).expect("symlink");
    let config = "[settings]\ninclude = ['near/**']\n\
                  [[rules.registry]]\nid = 'index'\nindex = 'near/a.md'\nsource_glob = 'near/*.md'\n";
    let found = lint(&tree, config);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].starts_with("LNK001 near/b.md:1:1 link:loop.txt"),
        "{found:?}"
    );
    assert!(!found[0].contains("data/loop.txt"), "{found:?}");
}

#[cfg(unix)]
#[test]
fn an_unresolved_link_fails_whatever_depends_on_it() {
    let scoped = "[settings]\ninclude = ['a.md']\n";
    let fallbacks = "link_index_files = ['index.md', 'README.md']\n\
                     link_fallback_extensions = ['.md']\n";
    let registry = "[[rules.registry]]\nid = 'r'\nindex = 'a.md'\nsource_glob = 'ref/*.md'\n";
    let generated = "[[rules.generated]]\nid = 'g'\nfiles = ['a.md']\nstart_marker = '<!-- s -->'\n\
                     end_marker = '<!-- e -->'\nsource_glob = 'ref/*.md'\n";
    let path_refs = "[[rules.path_refs]]\nid = 'p'\n";
    let inbound = "[[rules.facts]]\nid = 'f'\nfiles = ['a.md']\nrequire_inbound_from = ['ref/*']\n";
    let cases = [
        ("target", "ref/x.md", "", "Text.\n"),
        ("link", "ref/x.md", scoped, "[x](ref/x.md)\n"),
        ("wikilink path", "ref/x.md", scoped, "[[ref/x]]\n"),
        ("wikilink name", "ref/x.md", scoped, "[[x]]\n"),
        ("path_refs", "ref/x.md", path_refs, "See `ref/x.md`.\n"),
        ("extension fallback", "ref/x.md", fallbacks, "[x](ref/x)\n"),
        // `ref/README.md` is readable, but `ref/index.md` is preferred.
        ("index fallback", "ref/index.md", fallbacks, "[x](ref/)\n"),
        ("registry", "ref/x.md", registry, "Text.\n"),
        ("registry index", "a.md", registry, ""),
        (
            "generated",
            "ref/x.md",
            generated,
            "<!-- s -->\ntext\n<!-- e -->\n",
        ),
        ("inbound", "ref/x.md", inbound, "Text.\n"),
    ];
    for (name, at, rest, text) in cases {
        // Only the document under test is a lint target, except where the link itself is.
        let config = match name {
            "target" | "link" | "wikilink path" | "wikilink name" => rest.to_owned(),
            _ => format!("{scoped}{rest}"),
        };
        let tree = tree_with_unresolved("rules-unresolved", at);
        tree.write("ref/README.md", "");
        if at != "a.md" {
            tree.write("a.md", text);
        }
        let err = try_lint(&tree, &config, None).expect_err(name).to_string();
        assert!(
            err.contains("cannot read") && err.contains(at),
            "{name}: {err}"
        );
    }
}
