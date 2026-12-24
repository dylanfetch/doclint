//! Inline exceptions and `EXC001`.

use super::{NONE, TempTree, try_lint};
use crate::{CheckReport, MemoryCheckOptions, MemorySnapshot, check_memory};

const VOCAB: &str = "[[rules.vocabulary]]\nid = 'terms'\n\
                     terms = [{ prefer = 'lockfile', avoid = ['lock file'] }]\n";

fn report(documents: &[(&str, &str)], config: &str) -> CheckReport {
    let documents = documents.iter();
    let tree = MemorySnapshot {
        documents: documents
            .map(|&(path, text)| (path.to_owned(), text.to_owned()))
            .collect(),
        assets: Vec::new(),
    };
    let options = MemoryCheckOptions {
        config_toml: config.to_owned(),
        baseline: None,
    };
    check_memory(tree, &options).expect("check")
}

/// Findings of `a.md` alone as `CODE location`, and the excused count.
fn check(source: &str, config: &str) -> (Vec<String>, usize) {
    let report = report(&[("a.md", source)], config);
    let line = |finding: &crate::Finding| {
        let at = finding.location_display();
        let at = at.strip_prefix("a.md").unwrap_or(&at);
        format!("{} {}", finding.code(), at.trim_start_matches(':'))
    };
    (
        report.findings().iter().map(line).collect(),
        report.excused(),
    )
}

fn clean(excused: usize) -> (Vec<String>, usize) {
    (Vec::new(), excused)
}

/// A valid exception for `rule`.
fn except(rule: &str) -> String {
    format!("<!-- doclint-disable-next-line {rule} -- has a reason -->")
}

#[test]
fn exceptions_excuse_the_next_line_with_content() {
    let (terms, link) = (except("terms"), except("LNK001"));
    for source in [
        // Alone on the line above, with and without a blank line, and with CRLF.
        format!("{terms}\nA lock file.\n"),
        format!("Text.\n\n{terms}\n\nA lock file.\n"),
        format!("Text.\r\n\r\n{terms}\r\n\r\nA lock file.\r\n"),
        // At the end of the line above: a wrapped list item, a quote, a table row.
        format!("- One. {terms}\n  A lock file.\n"),
        format!("> One. {terms}\n> A lock file.\n"),
        format!("> {terms}\n>\n> A lock file.\n"),
        format!("| a | b |\n| - | - |\n| 1 | 2 {terms} |\n| 1 | lock file |\n"),
        format!("| a | b |\n| - | - |\n| 1 | 2 {terms}\n| 1 | lock file |\n"),
        format!("  - One.\n\n    {terms}\n    A lock file.\n"),
    ] {
        assert_eq!(check(&source, VOCAB), clean(1), "{source}");
    }
    // Several rules on one line, stacked in either placement.
    for source in [
        format!("{terms}\n{link}\nA lock file [x](gone.md).\n"),
        format!("One. {terms}\n\n{link}\n\nA lock file [x](gone.md).\n"),
    ] {
        assert_eq!(check(&source, VOCAB), clean(2), "{source}");
    }
}

#[test]
fn exceptions_hide_one_rule_on_one_line_only() {
    let source = format!(
        "{}\nA lock file, a lock file, [x](gone.md).\nA lock file.\n",
        except("terms")
    );
    let left = vec!["LNK001 2:27".to_owned(), "terms 3:3".to_owned()];
    assert_eq!(check(&source, VOCAB), (left, 2));
}

#[test]
fn exceptions_are_no_document_content() {
    // Nothing written in a reason is a finding, of an opt-in rule either.
    let config = format!(
        "[settings]\nselect = ['ALL']\n{VOCAB}\n[[rules.pattern]]\nid = 'spaces'\n\
         pattern = '(?m)[ \\t]+$'\n\n[[rules.pattern]]\nid = 'comment'\npattern = '<!--.*'\n"
    );
    let reason = "<!-- doclint-disable-next-line LNK001 -- lock file, [[nowhere]] -->";
    let source = format!("Text. {reason}\n[x](gone.md)\n");
    assert_eq!(check(&source, &config), clean(1));
    // Any other comment still is, and so is trailing space the author wrote.
    let source = "Text. <!-- note -->\nMore. \n";
    let left = ["STR003 1:7", "comment 1:7", "spaces 2:6"].map(str::to_owned);
    assert_eq!(check(source, &config), (left.to_vec(), 0));

    // A regex that matches nothing at all still ends the search.
    let config = "[[rules.pattern]]\nid = 'empty'\npattern = 'q*'\n";
    assert_eq!(check(&format!("{reason}\n[x](gone.md)\n"), config).1, 1);

    // A reason satisfies no requirement.
    let config = "[[kinds]]\nname = 'k'\nfiles = ['a.md']\nrequired_phrases = ['Approved']\n\n\
                  [[rules.pattern]]\nid = 'owner'\npattern = 'Owner:'\nrequire = true\n";
    let source = "<!-- doclint-disable-next-line LNK001 -- Approved Owner: me -->\n[x](gone.md)\n";
    let left = ["KND002 ", "owner "].map(str::to_owned);
    assert_eq!(check(source, config), (left.to_vec(), 1));

    // Nor does a wikilink in one list a registry file.
    let config = "[[rules.registry]]\nid = 'index'\nindex = 'a.md'\nsource_glob = 'docs/*.md'\n";
    let source = "<!-- doclint-disable-next-line LNK001 -- see [[b]] -->\n[x](gone.md)\n";
    let report = report(&[("a.md", source), ("docs/b.md", "B.\n")], config);
    let messages = report.findings().iter().map(crate::Finding::message);
    assert_eq!(
        messages.collect::<Vec<_>>(),
        [
            "`docs/b.md` matches `docs/*.md` but this index does not link to it",
            "index entry `gone.md` leads to no existing file",
        ]
    );
}

#[test]
fn an_exception_in_the_body_leaves_frontmatter_matches_alone() {
    let config =
        "[[rules.pattern]]\nid = 'old'\npattern = '\\bold\\b'\ninclude_frontmatter = true\n";
    let source = format!(
        "---\ntitle: x\nstate: an old one\n---\nText. {}\nAn old flag.\nMore old text.\n",
        except("old")
    );
    let left = ["old 3:11", "old 7:6"].map(str::to_owned);
    assert_eq!(check(&source, config), (left.to_vec(), 1));
}

#[test]
fn an_exception_at_the_end_of_a_line_leaves_pattern_matches_there_alone() {
    let link = except("LNK001");
    let forbid = "[[rules.pattern]]\nid = 'old'\npattern = '(?m)^.*deprecated.*$'\n";
    let baselined = |source: &str, baseline: Option<&str>| {
        let tree = MemorySnapshot {
            documents: [("a.md".to_owned(), source.to_owned())].into(),
            assets: Vec::new(),
        };
        let options = MemoryCheckOptions {
            config_toml: forbid.to_owned(),
            baseline: baseline.map(str::to_owned),
        };
        check_memory(tree, &options).expect("check")
    };
    // The match, and so its baseline record, is the same with and without the exception.
    let source = format!("Über. {link}\n[x](gone.md)\nA deprecated flag. {link}\n[x](gone.md)\n");
    let report = baselined(&source, None);
    let found: Vec<_> = report
        .findings()
        .iter()
        .map(crate::Finding::message)
        .collect();
    assert_eq!(
        found,
        ["`A deprecated flag.` matches the forbidden pattern `(?m)^.*deprecated.*$`"]
    );
    assert_eq!(report.findings()[0].location_display(), "a.md:3:1");
    let record = "old|a.md|match:A deprecated flag.\n";
    let report = baselined(&source, Some(record));
    assert!(report.findings().is_empty(), "{:?}", report.findings());

    // An anchored requirement is neither met nor missed because of one.
    let require = |pattern: &str| {
        format!("[[rules.pattern]]\nid = 'line'\npattern = '{pattern}'\nrequire = true\n")
    };
    let source = |line: &str| format!("{line} {link}\n[x](gone.md)\n");
    let approved = require("(?m)^Status: Approved$");
    assert_eq!(check(&source("Status: Approved"), &approved), clean(1));
    let owner = require("(?m)^Owner: .+$");
    let missing = (vec!["line ".to_owned()], 1);
    assert_eq!(check(&source("Owner:"), &owner), missing);

    // Blank lines around one are not adjacent, and real ones on either side still count.
    let blanks = "[[rules.pattern]]\nid = 'blanks'\npattern = '\\n{3,}'\n";
    for (source, found) in [
        (format!("Text.\n\n{link}\n\n[x](gone.md)\n"), &[][..]),
        (format!("Text. {link}\n\n\n[x](gone.md)\n"), &["blanks 1:"]),
        (
            format!("Text.\n\n{link}\n\n\n[x](gone.md)\n"),
            &["blanks 3:"],
        ),
        (
            format!("Text.\n\n\n{link}\n\n[x](gone.md)\n"),
            &["blanks 1:"],
        ),
        (
            format!("Text.\n\n\n{link}\n\n\n[x](gone.md)\n"),
            &["blanks 1:", "blanks 4:"],
        ),
    ] {
        let (left, excused) = check(&source, blanks);
        let same = left
            .iter()
            .zip(found)
            .all(|(left, start)| left.starts_with(start));
        assert!(same && left.len() == found.len(), "{source}: {left:?}");
        assert_eq!(excused, 1, "{source}");
    }
}

#[test]
fn exceptions_keep_the_block_structure_renderers_see() {
    // The comment ends the list, so the indented line after it is code. Reading the
    // comment as a blank line would turn the code into a paragraph of the item.
    let source = format!("- One.\n{}\n    lock file\n", except("terms"));
    assert_eq!(check(&source, VOCAB), (vec!["EXC001 2:1".to_owned()], 0));
}

#[test]
fn an_excused_registry_entry_does_not_hide_its_repeats() {
    let config = "[settings]\nignore_rules = ['LNK001']\n\n\
                  [[rules.registry]]\nid = 'index'\nindex = 'a.md'\nsource_glob = 'docs/*.md'\n";
    let source = format!(
        "{}\n- [x](gone.md)\n- [x](gone.md)\n- [x](gone.md)\n",
        except("index")
    );
    assert_eq!(check(&source, config), (vec!["index 3:3".to_owned()], 1));
}

#[test]
fn exc001_reports_unused_and_malformed_exceptions() {
    let config = format!(
        "{VOCAB}\n[[rules.semantic]]\nid = 'tone'\nmode = 'doc'\n\
         criteria = {{ true = 'Rude.', false = 'Polite.' }}\n"
    );
    let form = "write `<!-- doclint-disable-next-line RULE-ID -- reason -->` as the last thing \
                on the line above the finding, or delete it";
    let unused = "delete it, or move it to the line above the finding";
    let terms = except("terms");
    for (source, message, remedy) in [
        (
            format!("{terms}\nFine.\nA lockfile.\n"),
            "exception for `terms` excuses nothing on line 2",
            unused,
        ),
        // A known rule that is off for the document.
        (
            format!("{}\n<b>x</b>\n", except("STR003")),
            "exception for `STR003` excuses nothing on line 2",
            unused,
        ),
        (
            format!("Fine.\n\n{terms}\n"),
            "exception for `terms` excuses nothing: no text follows it",
            unused,
        ),
        (
            "<!-- doclint-disable-line terms -- why -->\nFine.\n".to_owned(),
            "malformed exception: `doclint-disable-line` is unknown; only `doclint-disable-next-line` exists",
            form,
        ),
        (
            "<!-- doclint-disable-next-line -- why -->\nFine.\n".to_owned(),
            "malformed exception: it names no rule ID",
            form,
        ),
        (
            "<!-- doclint-disable-next-line terms -->\nFine.\n".to_owned(),
            "malformed exception: ` -- ` and a reason must follow its one rule ID",
            form,
        ),
        (
            "<!-- doclint-disable-next-line terms -- -->\nFine.\n".to_owned(),
            "malformed exception: ` -- ` and a reason must follow its one rule ID",
            form,
        ),
        (
            "<!-- doclint-disable-next-line terms LNK001 -- why -->\nFine.\n".to_owned(),
            "malformed exception: ` -- ` and a reason must follow its one rule ID",
            form,
        ),
        (
            except("term") + "\nFine.\n",
            "malformed exception: no rule has the ID `term`",
            form,
        ),
        (
            except("tone") + "\nFine.\n",
            "malformed exception: `tone` is a semantic rule, which only a baseline can accept",
            form,
        ),
        (
            except("EXC001") + "\nFine.\n",
            "malformed exception: `EXC001` cannot be excused",
            form,
        ),
    ] {
        let report = report(&[("a.md", &source)], &config);
        let found: Vec<_> = report
            .findings()
            .iter()
            .map(|finding| (finding.code(), finding.message(), finding.remedy()))
            .collect();
        assert_eq!(found, [("EXC001", message, remedy)], "{source}");
        assert_eq!(report.excused(), 0, "{source}");
    }
}

#[test]
fn exc001_reports_exceptions_written_in_the_wrong_place() {
    let terms = except("terms");
    for (source, message) in [
        (
            "<!-- doclint-disable-next-line\nterms -- why -->\nFine.\n".to_owned(),
            "malformed exception: the comment must end on the line it starts on",
        ),
        (
            "<!-- doclint-disable-next-line terms -- why\nFine.\n".to_owned(),
            "malformed exception: no `-->` closes the comment, so it hides the text after it",
        ),
        // A lone `|` closes a table row only inside a table, and only before the comment
        // is that row's last cell.
        (
            format!("Fine. {terms} |\nFine.\n"),
            "malformed exception: text follows the comment on its line",
        ),
        (
            format!("| a |\n| - |\n| `{terms}` | {terms}\n| b |\n"),
            "malformed exception: it follows its table row; write it inside the last cell",
        ),
        (
            format!("{terms} Fine.\n"),
            "malformed exception: text follows the comment on its line",
        ),
        (
            format!("<div>\n{terms}\n</div>\n"),
            "malformed exception: the comment is inside a larger HTML block",
        ),
    ] {
        let report = report(&[("a.md", &source)], VOCAB);
        let found = report.findings().iter();
        let found: Vec<_> = found.map(|found| (found.code(), found.message())).collect();
        assert_eq!(found, [("EXC001", message)], "{source}");
        assert_eq!(report.excused(), 0, "{source}");
    }
}

#[test]
fn comments_that_are_no_valid_exception_change_nothing_else() {
    let terms = except("terms");
    // A malformed exception hides nothing and stays raw HTML.
    let source = "<!-- doclint-disable-next-line terms -->\nA lock file.\n";
    let select = format!("[settings]\nselect = ['ALL']\n{VOCAB}");
    let left = ["EXC001 1:1", "STR003 1:1", "terms 2:3"].map(str::to_owned);
    assert_eq!(check(source, &select), (left.to_vec(), 0));

    // Exceptions written as code or frontmatter are inert, and other `doclint-` markers
    // are not reserved.
    let source = format!(
        "---\nnote: \"{terms}\"\n---\n\nWrite `{terms}`:\n\n```md\n{terms}\n```\n\n<!-- doclint-toc:start -->\n"
    );
    assert_eq!(check(&source, VOCAB), clean(0));
    let source =
        format!("| a |\n| - |\n| \\{terms} |\n| [x](#y '{terms}') |\n\n<a id=\"y\"></a>\n");
    assert_eq!(check(&source, VOCAB), clean(0));
}

#[test]
fn an_index_that_is_no_target_gets_its_exceptions_but_no_exc001() {
    let config =
        "[[rules.registry]]\nid = 'index'\nindex = 'README.md'\nsource_glob = 'adr/*.md'\n";
    let tree = TempTree::repo("rules-exceptions-index");
    let (used, unused) = (except("index"), except("LNK002"));
    tree.write(
        "README.md",
        format!("[A](adr/a.md) {used}\n[x](gone.md)\n\n{unused}\nFine.\n"),
    );
    tree.write("adr/a.md", "Fine.\n");
    tree.commit_all("base");
    tree.write("adr/a.md", "Edited.\n");
    assert_eq!(try_lint(&tree, config, Some("HEAD")).expect("lint"), NONE);
    let full = try_lint(&tree, config, None).expect("lint");
    let codes: Vec<&str> = full.iter().map(|line| &line[..6]).collect();
    assert_eq!(codes, ["LNK001", "EXC001"]);
}
