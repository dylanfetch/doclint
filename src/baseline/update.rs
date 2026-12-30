//! Merging the findings of a run into the text of an existing baseline.
//!
//! Every kept line stays byte for byte where it is, so the comments keep covering the
//! records they were written for. A comment is one or more `#` lines; it covers the
//! records below it, up to the next comment or blank line.

use std::collections::BTreeMap;

use super::{Key, Line, key, parse_line, render_record};
use crate::diagnostic::Finding;
use crate::rules::RuleId;

/// Which part of a baseline a run may change.
pub struct Scope<'a> {
    /// Whether new findings of this rule are recorded.
    pub accepts: &'a dyn Fn(&RuleId) -> bool,
    /// Whether the run found everything this rule could report, so that a record it does
    /// not match is out of date and removed.
    pub settles: &'a dyn Fn(&RuleId) -> bool,
}

/// An updated baseline and what the update did.
#[derive(Debug, PartialEq, Eq)]
pub struct Update {
    /// The whole new text.
    pub text: String,
    /// Findings of the run that the new text accepts, by rule.
    pub accepted: BTreeMap<RuleId, usize>,
    /// Findings of the run that the new text does not accept.
    pub not_accepted: usize,
    /// Records added.
    pub added: usize,
    /// Records removed.
    pub removed: usize,
    /// Records the new text holds.
    pub entries: usize,
}

/// Updates the baseline `text` with the `findings` of a run.
///
/// A record that matches a finding stays, each repetition for one occurrence. A record
/// that matches nothing is removed only when `scope` settles its rule, and a comment only
/// with the last record it covers. New records follow at the end in the order of
/// `findings`, after a blank line where a comment would otherwise cover them.
///
/// Fails with the 1-based record and defect of the first bad line.
pub fn update(
    text: &str,
    findings: &[Finding],
    scope: &Scope<'_>,
) -> Result<Update, (usize, String)> {
    let mut unmatched: BTreeMap<Key, usize> = BTreeMap::new();
    for finding in findings {
        *unmatched.entry(key(finding)).or_default() += 1;
    }
    let mut accepted: BTreeMap<RuleId, usize> = BTreeMap::new();
    let (mut kept, mut removed) = (0, 0);
    let mut layout = Layout::default();
    // `lines` strips the line breaks that `split_inclusive` keeps; both split alike.
    let lines = text.lines().zip(text.split_inclusive('\n'));
    for (index, (line, raw)) in lines.enumerate() {
        match parse_line(line).map_err(|detail| (index + 1, detail))? {
            Line::Blank => layout.blank(raw),
            Line::Comment => layout.comment(raw),
            Line::Record(key) => {
                let matched = take_one(&mut unmatched, &key);
                let keep = matched || !(scope.settles)(&key.0);
                layout.record(raw, keep);
                *(if keep { &mut kept } else { &mut removed }) += 1;
                if matched {
                    *accepted.entry(key.0).or_default() += 1;
                }
            }
        }
    }

    let mut new = Vec::new();
    let mut not_accepted = 0;
    for finding in findings {
        if !take_one(&mut unmatched, &key(finding)) {
            continue;
        }
        if (scope.accepts)(&finding.code) {
            *accepted.entry(finding.code.clone()).or_default() += 1;
            new.push(render_record(finding));
        } else {
            not_accepted += 1;
        }
    }
    let line_break = match text.split_inclusive('\n').next() {
        Some(first) if first.ends_with("\r\n") => "\r\n",
        _ => "\n",
    };
    Ok(Update {
        text: layout.finish(&new, line_break),
        accepted,
        not_accepted,
        added: new.len(),
        removed,
        entries: kept + new.len(),
    })
}

/// Uses up one occurrence of `key`, if one is left.
fn take_one(left: &mut BTreeMap<Key, usize>, key: &Key) -> bool {
    match left.get_mut(key) {
        Some(count) if *count > 0 => {
            *count -= 1;
            true
        }
        _ => false,
    }
}

/// The kept lines so far, with the comment whose fate the next lines decide.
#[derive(Default)]
struct Layout<'t> {
    out: String,
    /// Lines of the last comment, not yet written.
    comment: Vec<&'t str>,
    /// Whether a record covered by `comment` was removed.
    lost_record: bool,
    /// Whether a comment that was written covers a line added now.
    covering: bool,
}

impl<'t> Layout<'t> {
    /// Ends the block of the last comment: it goes with its records when all of them went.
    fn close(&mut self) {
        if !self.lost_record {
            self.write_comment();
        }
        self.comment.clear();
        self.lost_record = false;
    }

    fn write_comment(&mut self) {
        for line in self.comment.drain(..) {
            self.out.push_str(line);
            self.covering = true;
        }
    }

    fn blank(&mut self, raw: &str) {
        self.close();
        self.out.push_str(raw);
        self.covering = false;
    }

    fn comment(&mut self, raw: &'t str) {
        // A comment line after a removed record starts another comment.
        if self.lost_record {
            self.close();
        }
        self.comment.push(raw);
    }

    fn record(&mut self, raw: &str, keep: bool) {
        if keep {
            self.write_comment();
            self.lost_record = false;
            self.out.push_str(raw);
        } else if !self.comment.is_empty() {
            self.lost_record = true;
        }
    }

    fn finish(mut self, new: &[String], line_break: &str) -> String {
        self.close();
        if new.is_empty() {
            return self.out;
        }
        if !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push_str(line_break);
        }
        if self.covering {
            self.out.push_str(line_break);
        }
        for record in new {
            self.out.push_str(record);
            self.out.push_str(line_break);
        }
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::baseline::tests::{finding, link};

    /// Applies one finding of `a.md` per target, for a run that settles every rule but
    /// `kept` and accepts every rule.
    fn apply(text: &str, targets: &[&str]) -> Update {
        let targets = targets.iter().zip(1..);
        let findings: Vec<_> = targets
            .map(|(target, line)| finding("a.md", line, link(target)))
            .collect();
        let scope = Scope {
            accepts: &|_| true,
            settles: &|rule| rule.as_str() != "kept",
        };
        update(text, &findings, &scope).expect("valid baseline")
    }

    /// `text` with every `<name>` line replaced by the record of link `name`.
    fn records(text: &str) -> String {
        text.replace('<', "LNK001|a.md|link:").replace('>', "")
    }

    #[test]
    fn comments_stay_until_their_last_record_goes() {
        for (case, before, targets, after) in [
            ("new file", "", &["x", "y"][..], "<x>\n<y>\n"),
            ("nothing left", "<x>\n", &[], ""),
            ("matched in place", "<y>\n<x>\n", &["x", "y"], "<y>\n<x>\n"),
            ("one of two repetitions", "<x>\n<x>\n", &["x"], "<x>\n"),
            ("only a header", "# head\n", &["x"], "# head\n\n<x>\n"),
            ("header survives", "# head\n\n<x>\n", &[], "# head\n\n"),
            ("blank reused", "# head\n\n", &["x"], "# head\n\n<x>\n"),
            ("comment of one", "<x>\n# y\n<y>\n", &["x"], "<x>\n"),
            (
                "comment of several",
                "# both\n# lines\n<x>\n<y>\n",
                &["y"],
                "# both\n# lines\n<y>\n",
            ),
            ("last one gone", "# both\n<x>\n<y>\n", &[], ""),
            (
                "next comment is its own",
                "# x\n<x>\n# y\n# more\n<y>\n",
                &["y"],
                "# y\n# more\n<y>\n",
            ),
            ("trailing comment", "<x>\n# end", &[], "# end"),
            (
                "neither comment covers a new line",
                "# x\n<x>\n# y\n<y>\n",
                &["x", "z"],
                "# x\n<x>\n\n<z>\n",
            ),
            (
                "blank ends a comment",
                "# x\n<x>\n\n<y>\n",
                &["y", "x", "z"],
                "# x\n<x>\n\n<y>\n<z>\n",
            ),
            ("no final break", "<x>", &["x", "y"], "<x>\n<y>\n"),
            ("unchanged without one", "# x\n<x>", &["x"], "# x\n<x>"),
            (
                "CRLF",
                "# x\r\n<x>\r\n<y>\r\n",
                &["x", "z"],
                "# x\r\n<x>\r\n\r\n<z>\r\n",
            ),
            (
                "records the run does not settle",
                "# why\nkept|a.md|doc\n<x>\n",
                &[],
                "# why\nkept|a.md|doc\n",
            ),
        ] {
            let updated = apply(&records(before), targets);
            assert_eq!(updated.text, records(after), "{case}");
            let again = apply(&updated.text, targets);
            assert_eq!(again.text, updated.text, "{case}: writing twice");
            assert_eq!((again.added, again.removed), (0, 0), "{case}");
        }
    }

    #[test]
    fn counts_cover_the_findings_and_the_records() {
        let findings = [
            finding("a.md", 1, link("x")),
            finding("a.md", 2, link("x")),
            finding("b.md", 1, link("y")),
        ];
        let text = "LNK001|a.md|link:x\nLNK001|a.md|link:old\nkept|a.md|doc\n";
        let run = |accepts: bool, settles: bool| {
            let scope = Scope {
                accepts: &|_| accepts,
                settles: &|rule| settles && rule.as_str() != "kept",
            };
            let done = update(text, &findings, &scope).expect("valid baseline");
            let accepted: Vec<_> = done.accepted.into_values().collect();
            let changed = (done.added, done.removed, done.entries);
            (accepted, done.not_accepted, changed)
        };
        assert_eq!(run(true, true), (vec![3], 0, (2, 1, 4)));
        assert_eq!(run(true, false), (vec![3], 0, (2, 0, 5)));
        // A finding the file already accepts stays accepted without the rule.
        assert_eq!(run(false, false), (vec![1], 2, (0, 0, 3)));

        let scope = Scope {
            accepts: &|_| true,
            settles: &|_| true,
        };
        let err = update("# fine\n\nLNK001|a.md\n", &findings, &scope);
        assert_eq!(err.expect_err("malformed").0, 3);
    }
}
