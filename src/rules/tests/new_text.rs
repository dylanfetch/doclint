//! `[[rules.pattern]]` with `only_new_text`, and the README recipes that use it.

use super::{memory_report, try_lint};
use crate::config::CompiledPolicy;
use crate::diagnostic::Finding;
use crate::testutil::TempTree;
use crate::workspace::{Selection, SelectionRequest};

const RULE: &str = "[[rules.pattern]]\nid = 'strict'\npattern = '(?i)\\b(must|never)\\b'\n\
                    only_new_text = true\n";

/// Tree whose `base` tag holds `documents`.
fn repo(name: &str, documents: &[(&str, &str)]) -> TempTree {
    let tree = TempTree::repo(name);
    for (path, text) in documents {
        tree.write(path, text);
    }
    tree.commit_all("base");
    tree.git(&["tag", "base"]);
    tree
}

/// Location and identity of every finding since `base`.
fn found(tree: &TempTree, config: &str) -> Vec<String> {
    let lines = try_lint(tree, config, Some("base")).expect("lint");
    let place = |line: String| line.split(" => ").next().unwrap_or_default().to_owned();
    lines.into_iter().map(place).collect()
}

/// Every finding since `base`.
fn findings(tree: &TempTree, config: &str) -> Vec<Finding> {
    let policy = CompiledPolicy::compile(config, tree.path()).expect("valid config");
    let request = SelectionRequest {
        files: &[],
        diff_base: Some("base"),
    };
    let selection = Selection::select(tree.path(), &policy, request).expect("selection");
    let collected = crate::native::collect_findings(
        tree.path(),
        &policy,
        selection,
        #[cfg(feature = "semantic")]
        None,
    )
    .expect("lint");
    collected.findings
}

/// Every message since `base`.
fn messages(tree: &TempTree, config: &str) -> Vec<String> {
    let found = findings(tree, config).into_iter();
    found.map(|finding| finding.message).collect()
}

#[test]
fn only_sentences_added_since_the_diff_base_are_reported() {
    let old = "# Guide\n\nYou must test. Old text here. You must never\npush alone.\n\n\
               - Never skip.\n- Second.\n";
    let tree = repo("new-text", &[("a.md", old), ("same.md", "Never.\n")]);

    // An edit in the same paragraph, a rewrap, a bullet turned into a numbered item in
    // quotes, and new text without a match.
    tree.write(
        "a.md",
        "# Guide\n\nYou must test. New text here. You must\nnever push alone.\n\n\
         > 1. Never skip.\n> 2. Third.\n",
    );
    assert_eq!(found(&tree, RULE), [""; 0]);

    // Two matches in one new sentence are one finding, at the first match.
    tree.write(
        "a.md",
        "# Guide\n\nYou must test. It must\nnever fail. Old text here.\n\n- Never skip!\n",
    );
    let expected = [
        "strict a.md:3:19 match:It must never fail.",
        "strict a.md:6:3 match:Never skip!",
    ];
    assert_eq!(found(&tree, RULE), expected);
    // Staged and committed text counts the same.
    tree.git(&["add", "."]);
    assert_eq!(found(&tree, RULE), expected);
    tree.commit_all("change");
    assert_eq!(found(&tree, RULE), expected);
    // Without a diff base the rule does not run.
    assert_eq!(try_lint(&tree, RULE, None).expect("lint"), [""; 0]);
    let in_memory = memory_report(&[("a.md", "Never.\n")], RULE);
    assert_eq!(in_memory.findings(), []);
}

#[test]
fn moved_text_is_known_and_text_from_an_unlinted_file_is_new() {
    let tree = repo(
        "new-text-moved",
        &[
            ("a.md", "You must test.\n"),
            ("gone.md", "Never skip.\n"),
            ("private/b.md", "You must hide.\n"),
            ("notes.txt", "You must note.\n"),
        ],
    );
    tree.git(&["rm", "--quiet", "gone.md", "private/b.md", "notes.txt"]);
    tree.write(
        "new.md",
        "Never skip. You must hide. You must note. You must add.\n",
    );
    let config = format!("[settings]\nextend_ignore = ['private/**']\n\n{RULE}");
    assert_eq!(
        found(&tree, &config),
        [
            "strict new.md:1:17 match:You must hide.",
            "strict new.md:1:32 match:You must note.",
            "strict new.md:1:47 match:You must add.",
        ]
    );
}

#[test]
fn skipped_text_and_frontmatter_follow_the_keys_of_the_rule() {
    let tree = repo("new-text-skips", &[("a.md", "Text.\n")]);
    tree.write(
        "a.md",
        "---\nnote: old\nrule: You must ask.\n---\nText. `must`\n\n```sh\nmust run\n```\n\n\
         [x](https://example.com/never/must)\n",
    );
    assert_eq!(found(&tree, RULE), [""; 0]);
    let all = "include_frontmatter = true\nexclude_code_blocks = false\n";
    assert_eq!(
        found(&tree, &format!("{RULE}{all}")),
        [
            "strict a.md:3:11 match:rule%3A You must ask.",
            "strict a.md:8:1 match:must run",
        ]
    );
}

#[test]
fn markers_comments_and_placeholders_can_match() {
    let tree = repo("new-text-markers", &[("a.md", "- old\n")]);
    tree.write(
        "a.md",
        "---\n# private\n---\n- old\n\n* [ ] later\n\n* [ ] never\n\n```py\n...\n# code\n```\n",
    );
    let config = "[[rules.pattern]]\nid = 'p'\nonly_new_text = true\ninclude_frontmatter = true\n\
                  exclude_code_blocks = false\npattern = '(?m)^#|^\\.\\.\\.$|^[-*]( \\[ \\])?'\n";
    assert_eq!(
        found(&tree, config),
        [
            "p a.md:2:1 match:# private",
            "p a.md:6:1 match:later",
            "p a.md:8:1 match:never",
            "p a.md:11:1 match:...",
            "p a.md:12:1 match:# code",
        ]
    );
}

#[test]
fn a_finding_quotes_the_sentence_after_either_message() {
    let tree = repo("new-text-quote", &[("a.md", "Text.\n")]);
    tree.write(
        "a.md",
        format!("Never\nskip.\n\nNever {}.\n", "x".repeat(300)),
    );
    let long = format!("Never {}…", "x".repeat(194));
    assert_eq!(
        messages(&tree, RULE),
        [
            "new text matches the forbidden pattern `(?i)\\b(must|never)\\b`: \"Never skip.\""
                .to_owned(),
            format!("new text matches the forbidden pattern `(?i)\\b(must|never)\\b`: \"{long}\""),
        ]
    );
    assert_eq!(
        messages(&tree, &format!("{RULE}message = 'A new rule.'\n")),
        [
            "A new rule: \"Never skip.\"".to_owned(),
            format!("A new rule: \"{long}\"")
        ]
    );
}

/// `matched` of a finding, and the quote in its message.
type Shown<'a> = (Option<&'a str>, &'a str);

#[test]
fn a_finding_shows_the_match_and_quotes_the_sentence_around_it() {
    let tree = repo("new-text-matched", &[("a.md", "Keep old.\n")]);
    let words = "word ".repeat(52);
    let long = format!("{}was removed.", &words[words.len() - 188..]);
    let accents = |count| "é".repeat(count);
    let run = "N".repeat(200);
    // Pattern, new text, and the match and quote of each finding.
    let cases: [(&str, String, &[Shown<'_>]); 8] = [
        (
            "was removed",
            format!("{words}was removed."),
            &[(Some("was removed"), &format!("…{long}"))],
        ),
        (
            "must|never",
            "It must never fail.".to_owned(),
            &[(Some("must"), "It must never fail.")],
        ),
        // Each sentence shows its own part of the match, and a known one is not shown.
        (
            r"end\. Second",
            "First end. Second start.".to_owned(),
            &[
                (Some("end."), "First end."),
                (Some("Second"), "Second start."),
            ],
        ),
        (
            r"old\.[\s>]*Never",
            "> Keep old.\n> Never skip.".to_owned(),
            &[(Some("Never"), "Never skip.")],
        ),
        (
            r"must[\s>]*never",
            "> You must\n> never skip.".to_owned(),
            &[(Some("must never"), "You must never skip.")],
        ),
        (
            "Never",
            format!("{} Never {}", accents(150), accents(150)),
            &[(
                Some("Never"),
                &format!("…{} Never {}…", accents(96), accents(97)),
            )],
        ),
        // A marker is no part of the quoted sentence, and whitespace is nothing to show.
        (
            r"(?m)^\* \[ \]|  ",
            "* [ ] later\n\nTwo  spaces".to_owned(),
            &[(Some("* [ ]"), "later"), (None, "Two spaces")],
        ),
        (
            r"\s+N+",
            format!("{}\n{run} tail", accents(50)),
            &[(Some(&run), &format!("…{run}…"))],
        ),
    ];
    for (pattern, text, expected) in cases {
        tree.write("a.md", format!("{text}\n"));
        let rule =
            format!("[[rules.pattern]]\nid = 'p'\npattern = '{pattern}'\nonly_new_text = true\n");
        for (config, message) in [
            (
                rule.clone(),
                format!("new text matches the forbidden pattern `{pattern}`"),
            ),
            (format!("{rule}message = 'Mine.'\n"), "Mine".to_owned()),
        ] {
            let found = findings(&tree, &config);
            let shown = found
                .iter()
                .map(|it| (it.matched(), it.message().to_owned()));
            let expected = expected
                .iter()
                .map(|(matched, quote)| (*matched, format!("{message}: \"{quote}\"")));
            assert_eq!(
                shown.collect::<Vec<_>>(),
                expected.collect::<Vec<_>>(),
                "{pattern}"
            );
        }
    }
    // Text output shortens a long match, which `matched` holds whole.
    let text = findings(
        &tree,
        "[[rules.pattern]]\nid = 'p'\npattern = 'N+'\nonly_new_text = true\n",
    )
    .first()
    .map(Finding::format_text);
    let line = format!("\n  matched: {}…\n  remedy: ", &run[..60]);
    assert!(text.is_some_and(|text| text.contains(&line)));
}

#[test]
fn an_inline_exception_for_new_text_is_refused() {
    let comment = "<!-- doclint-disable-next-line strict -- why -->\n";
    let report = memory_report(&[("a.md", &format!("{comment}Never.\n"))], RULE);
    let messages: Vec<&str> = report.findings().iter().map(Finding::message).collect();
    assert_eq!(
        messages,
        [
            "malformed exception: `strict` checks only new text, so the comment would be left \
             over after the merge"
        ]
    );
}

/// TOML blocks of the README section on new text: the pattern recipes, then the semantic
/// ones.
fn recipes() -> Vec<&'static str> {
    let readme = include_str!("../../../README.md");
    let section = readme.split("### Checks for new text\n").nth(1);
    let section = section.and_then(|rest| rest.split("\n## ").next());
    let blocks = section.expect("section").split("```toml\n").skip(1);
    blocks
        .filter_map(|block| block.split("```").next())
        .collect()
}

#[test]
fn the_readme_recipes_flag_seeded_text_and_pass_ordinary_text() {
    let recipes = recipes();
    let tree = repo(
        "new-text-recipes",
        &[
            ("AGENTS.md", "# Guide\n\n- Never push to main.\n"),
            ("docs/status.md", "# Status\n\nThe old tool was removed.\n"),
            ("CHANGELOG.md", "# Changes\n"),
            ("skills/sample/SKILL.md", "# Sample\n"),
        ],
    );
    tree.write(
        "AGENTS.md",
        "# Guide\n\n- Never push to main.\n- **Never** back up the database locally. \
         (operator, 2026-05-01)\n- No local dumps.\n- Backups run in the cloud (see `never`).\n",
    );
    tree.write(
        "docs/status.md",
        "# Status\n\nThe old tool was removed. Local backups were removed. Exports used to \
         run nightly, and it used to fail.\n\n- ~~Nightly export~~\n- Local dumps removed\n\
         - The nightly job (retired in May)\n\nThe command removes old files. This key is used \
         to sign. There are no limits.\n",
    );
    tree.write(
        "CHANGELOG.md",
        "# Changes\n\n- Local backups were removed.\n",
    );
    tree.write(
        "skills/sample/SKILL.md",
        "# Sample\n\n`--n-samples` cannot be combined with `--sample-manifest`. Use it for \
         threshold-only edits.\n",
    );
    let found = found(&tree, recipes[0]);
    assert_eq!(
        found,
        [
            "new-standing-rule AGENTS.md:4:5 match:**Never** back up the database locally. \
             (operator, 2026-05-01)",
            "signed-rule AGENTS.md:4:43 match:**Never** back up the database locally. \
             (operator, 2026-05-01)",
            "new-standing-rule AGENTS.md:5:1 match:No local dumps.",
            "removal-note docs/status.md:3:41 match:Local backups were removed.",
            "removal-note docs/status.md:3:88 match:Exports used to run nightly, and it used to \
             fail.",
            "removal-note docs/status.md:5:3 match:~~Nightly export~~",
            "removal-note docs/status.md:6:1 match:Local dumps removed",
            "removal-note docs/status.md:7:19 match:The nightly job (retired in May)",
        ]
    );
    CompiledPolicy::compile(recipes[1], tree.path()).expect("semantic recipes");
}

#[test]
fn the_removal_recipe_reads_a_parenthesis_only_when_it_is_about_the_removal() {
    let notes = [
        "Export (retired)",
        "Export (retired in May)",
        "Export (removed in #28)",
        "Export (removed in [#28](a.md))",
        "Export (retired February 19, 2026)",
        "Export (retired Feb. 19, 2026)",
        "Export (retired 19 February 2026)",
        "Export (removed 2026-02-19)",
    ];
    let ordinary = [
        "Redirects (retired routes)",
        "Checks (removed-page rule)",
        "Uploads (dropped/pasted files)",
        "Inputs (pages, redirect sources, retired routes)",
        "Logo (metadata dropped; SVG refused)",
        "Checks (links, anchors, and retired-term guards)",
        "Field (deletedAt must be on or after 2026-01-01)",
        "Checks (removed-page rule for the 2026 export)",
        "File (dropped packets 2026-06-01.csv)",
        "Code (removed decorators)",
    ];
    let tree = repo("new-text-removals", &[("a.md", "# Status\n")]);
    let items: Vec<String> = notes
        .iter()
        .chain(&ordinary)
        .map(|item| format!("- {item}\n"))
        .collect();
    tree.write("a.md", format!("# Status\n\n{}", items.concat()));
    let expected: Vec<String> = notes
        .iter()
        .zip(3..)
        .map(|(note, line)| {
            let column = note.find('(').expect("parenthesis") + 3;
            // A sentence ends after `Feb.`, and the note is still one finding.
            let abbreviated = note.find("Feb.").map(|at| &note[..at + 4]);
            let quoted = abbreviated.unwrap_or(note);
            format!("removal-note a.md:{line}:{column} match:{quoted}")
        })
        .collect();
    assert_eq!(found(&tree, recipes()[0]), expected);
}
