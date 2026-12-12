//! Seeded-failure and clean-document tests for every built-in rule.
//!
//! Each test lints a throwaway tree through the same pipeline as `doclint check` and
//! compares every finding as one line: `CODE location identity => remedy`.

use crate::config::CompiledPolicy;
use crate::testutil::TempTree;
use crate::workspace::{Selection, SelectionRequest, WorkspaceError};

fn try_lint(
    tree: &TempTree,
    config: &str,
    diff_base: Option<&str>,
) -> Result<Vec<String>, WorkspaceError> {
    let policy = CompiledPolicy::compile(config, tree.path()).expect("valid config");
    let request = SelectionRequest {
        files: &[],
        diff_base,
    };
    let selection = Selection::select(tree.path(), &policy, request)?;
    let findings = crate::collect_findings(tree.path(), &policy, &selection)?;
    let line = |finding: &crate::diagnostic::Finding| {
        let rule = finding.code.as_builtin().expect("built-in rule");
        assert_eq!(finding.severity, rule.default_severity(), "{rule}");
        assert!(!finding.message.is_empty() && !finding.message.contains('\n'));
        let (location, identity) = (finding.location_display(), &finding.identity);
        format!("{rule} {location} {identity} => {}", finding.remedy)
    };
    Ok(findings.iter().map(line).collect())
}

fn lint(tree: &TempTree, config: &str) -> Vec<String> {
    try_lint(tree, config, None).expect("lint")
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
         [nul](bad%00.md)\n",
    );
    assert_eq!(
        lint(&tree, DOCS_ONLY),
        [
            "LNK001 docs/a.md:1:1 link:../ref/gudie.md => did you mean `ref/guide.md`?",
            "LNK001 docs/a.md:2:1 link:logo.png => `logo.png` exists at `img/logo.png`; update the link to point there",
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
        ]
    );

    // Resolved targets, directories, assets with fragments, external URLs, and code.
    tree.write(
        "docs/a.md",
        "## Here\n\n[self](#here) [doc](../ref/guide.md#install) [html](../ref/guide.md#legacy)\n\
         [dir](../ref/) [root](/ref/guide.md) ![asset](../img/logo.png#frag)\n\
         [web](https://example.com/zzz.md#x) <mailto:a@example.com> `[code](zzz.md)`\n\n\
         ```\n[fenced](zzz.md#nope)\n```\n",
    );
    assert_eq!(lint(&tree, DOCS_ONLY), NONE);
}

#[test]
fn file_urls_are_checked_below_mounts_and_rejected_elsewhere() {
    let tree = link_tree("rules-file-urls");
    let external = TempTree::new("rules-file-urls-external");
    external.write("present.txt", "x");
    let mounted = format!(
        "{DOCS_ONLY}[settings.file_url_roots]\n'/repo' = '.'\n'/ext' = '{}'\n",
        external.path().display()
    );
    tree.write(
        "docs/a.md",
        "[gone](file:///repo/ref/nope.md)\n\
         [space](<file:///repo/ref/spec notes.md>)\n\
         [anchor](file:///repo/ref/guide.md#nope)\n\
         [absent](file:///ext/absent.txt)\n\
         [unmounted](<file:///other/my file.md>)\n\
         [remote](file://server/share/a.md)\n",
    );
    let lnk003 = "use a relative link, or map the directory in `settings.file_url_roots` and link with a `file:` URL below it";
    assert_eq!(
        lint(&tree, &mounted),
        [
            "LNK001 docs/a.md:1:1 link:file%3A///repo/ref/nope.md => fix the link path, or create `ref/nope.md`".to_owned(),
            "LNK001 docs/a.md:2:1 link:file%3A///repo/ref/spec notes.md => encode each space as `%20`: `file:///repo/ref/spec%20notes.md`".to_owned(),
            "LNK002 docs/a.md:3:1 link:file%3A///repo/ref/guide.md#nope => use one of the 5 anchor(s) `ref/guide.md` declares, such as `#guide`, `#install`, `#linux`".to_owned(),
            "LNK001 docs/a.md:4:1 link:file%3A///ext/absent.txt => fix the URL path, or the `/ext` mount in `settings.file_url_roots`".to_owned(),
            // No mount covers it, so its literal space earns no contradictory `%20` remedy.
            format!("LNK003 docs/a.md:5:1 link:file%3A///other/my file.md => {lnk003}"),
            format!("LNK003 docs/a.md:6:1 link:file%3A//server/share/a.md => {lnk003}"),
        ]
    );

    // A target that can be neither found nor ruled out fails the run, but only while
    // `LNK001` is active: a disabled rule never touches the disk outside the lint root.
    let unreadable = format!("[x](file:///ext/{}/a.txt)\n", "n".repeat(300));
    tree.write("docs/a.md", unreadable);
    if cfg!(unix) {
        let err = try_lint(&tree, &mounted, None).expect_err("name too long");
        assert!(matches!(err, WorkspaceError::Io { .. }), "{err}");
    }
    let disabled = mounted.replacen("include", "ignore_rules = ['LNK001']\ninclude", 1);
    assert_eq!(lint(&tree, &disabled), NONE);

    tree.write(
        "docs/a.md",
        "<file:///repo/ref/guide.md#install> [enc](file:///repo/ref/spec%20notes.md)\n\
         [ext](file:///ext/present.txt#frag) [local](file://localhost/repo/img/logo.png)\n",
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
