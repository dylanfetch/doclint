//! Bounded search for the two sections a defective `linked_pair` item is about.
//!
//! It runs in [`check`](super::check) once every item is decided, through the same
//! [`Session`], so it can never take budget from an item. Each document is cut at its
//! headings into at most [`MAX_PARTS`] parts; the parts of the source are judged against the
//! whole linked document, then the best of them against the parts of the linked one. That
//! is at most twice [`MAX_PARTS`] requests per item.

use std::collections::BTreeMap;
use std::ops::Range;

use serde::Serialize;

use super::context::{Context, Document, Item};
use super::{DecisionRequest, Score, Session, Stop};
use crate::diagnostic::{RepoPath, Section, Sections, Unlocated};
use crate::workspace::LoadedDoc;

/// Most parts a document is cut into.
const MAX_PARTS: usize = 12;

/// Fixed instructions of a section request; part of its replay key.
const INSTRUCTIONS: &str = "The state is a JSON object. The Markdown document in `source` links \
    to the document in `linked`. Each `content` may be only an excerpt of its document, and \
    what an excerpt leaves out is no defect. Judge the two texts against the criteria.";

/// Request state: a pair of documents, each whole or one of its parts. The mode tag keeps it
/// apart from the state of a whole pair.
#[derive(Serialize)]
#[serde(tag = "mode", rename = "linked_sections")]
struct State<'a> {
    source: Document<'a>,
    linked: Document<'a>,
}

/// What a search found before it finished or stopped.
#[derive(Debug, Default)]
pub(super) struct Located {
    /// Sections by the index of their item.
    pub sections: BTreeMap<usize, Sections>,
    /// Why some defective items have none, when the search stopped.
    pub unlocated: Option<Unlocated>,
}

/// Finds the sections of every defective pair in `items`, whose `scores` are all decided.
///
/// The first request that cannot finish ends the search: nothing more is sent, and its item
/// and every later one that would have been searched are counted as unlocated.
pub(super) fn locate<'a>(
    session: &mut Session<'_>,
    context: &'a Context<'_>,
    items: &[Item<'a>],
    scores: &[Score],
) -> Located {
    let mut sections = BTreeMap::new();
    let (mut stopped, mut missing) = (None, 0);
    for (index, (item, score)) in items.iter().zip(scores).enumerate() {
        let Some(pair) = context.linked_docs(item).filter(|_| score.is_defect()) else {
            continue;
        };
        let [source, linked] = pair.map(|(path, doc)| Side::new(path, doc));
        if source.parts.is_empty() && linked.parts.is_empty() {
            continue;
        }
        if stopped.is_none() {
            match search(session, item, &source, &linked) {
                Ok(found) => {
                    sections.extend(found.map(|found| (index, found)));
                    continue;
                }
                Err(stop) => stopped = Some(stop),
            }
        }
        missing += 1;
    }
    Located {
        sections,
        unlocated: stopped.map(|stop| Unlocated {
            findings: missing,
            reason: stop.reason,
            detail: stop.detail,
            billing_uncertain: stop.billing_uncertain,
        }),
    }
}

/// Narrows the source, then the linked document; `None` when neither can be divided.
fn search(
    session: &mut Session<'_>,
    item: &Item<'_>,
    source: &Side<'_>,
    linked: &Side<'_>,
) -> Result<Option<Sections>, Stop> {
    let mut judge = |from: &Part<'_>, to: &Part<'_>| {
        let state = State {
            source: source.excerpt(from),
            linked: linked.excerpt(to),
        };
        let state = serde_json::to_string(&state).map_err(|_| Stop::unencodable())?;
        let criteria = &item.rule.criteria;
        let endpoint = session.endpoint();
        let request = DecisionRequest::new(endpoint, item.model, INSTRUCTIONS, criteria, &state);
        let decided = session.decide(&request)?;
        match decided.unrecorded {
            None => Ok(decided.score),
            Some(error) => Err(Stop::precondition(format!(
                "{error}; the section score was discarded, and nothing more was sent because \
                 it could not be replayed"
            ))),
        }
    };
    let (mut from, mut to, mut top) = (&source.whole, &linked.whole, None);
    if let Some((part, score)) = best(&source.parts, |part| judge(part, &linked.whole))? {
        (from, top) = (part, Some(score));
    }
    if let Some((part, score)) = best(&linked.parts, |part| judge(from, part))? {
        (to, top) = (part, Some(score));
    }
    Ok(top.map(|score| Sections {
        source: source.section(from),
        linked: linked.section(to),
        score,
    }))
}

/// The part with the highest score, the first on a tie; `None` without parts.
fn best<'p, 'a>(
    parts: &'p [Part<'a>],
    mut judge: impl FnMut(&'p Part<'a>) -> Result<Score, Stop>,
) -> Result<Option<(&'p Part<'a>, Score)>, Stop> {
    let mut top: Option<(&Part<'_>, Score)> = None;
    for part in parts {
        let score = judge(part)?;
        if top.is_none_or(|(_, highest)| score > highest) {
            top = Some((part, score));
        }
    }
    Ok(top)
}

/// Contiguous stretch of a document with the text of the headings it was cut at.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Part<'a> {
    bytes: Range<usize>,
    headings: Vec<&'a str>,
}

impl Part<'_> {
    /// Appends the part that starts where this one ends.
    fn join(&mut self, next: Self) {
        self.bytes.end = next.bytes.end;
        self.headings.extend(next.headings);
    }
}

/// One document of a pair.
struct Side<'a> {
    path: &'a RepoPath,
    doc: &'a LoadedDoc,
    whole: Part<'a>,
    /// Two to [`MAX_PARTS`] parts, or none when the document cannot be divided.
    parts: Vec<Part<'a>>,
}

impl<'a> Side<'a> {
    fn new(path: &'a RepoPath, doc: &'a LoadedDoc) -> Self {
        let mut parts = cut(doc);
        let headings = parts.iter().flat_map(|part| part.headings.iter().copied());
        let whole = Part {
            bytes: 0..doc.source.len(),
            headings: headings.collect(),
        };
        if parts.len() < 2 {
            parts.clear();
        }
        Self {
            path,
            doc,
            whole,
            parts,
        }
    }

    fn text(&self, part: &Part<'_>) -> &'a str {
        self.doc.source.get(part.bytes.clone()).unwrap_or_default()
    }

    fn excerpt(&self, part: &Part<'_>) -> Document<'a> {
        Document::new(self.path, self.text(part))
    }

    /// Where `part` is, from its first through its last line with content.
    fn section(&self, part: &Part<'_>) -> Section {
        let text = self.text(part);
        let start = part.bytes.start + (text.len() - text.trim_start().len());
        let content = start..start + text.trim().len();
        let span = self.doc.parsed.line_index.span(&self.doc.source, content);
        Section {
            file: self.path.clone(),
            line: span.line,
            end_line: span.end_line,
            headings: part.headings.iter().map(|&text| text.to_owned()).collect(),
        }
    }
}

/// Cuts `doc` at each heading with text that starts a line, into at most [`MAX_PARTS`] parts
/// that cover it in order.
///
/// What comes before the first heading is a part of its own. A part without text below its
/// heading joins the next one, or the one before when it is the last. While there are too
/// many parts, the two neighbors with the smallest combined size are joined.
fn cut(doc: &LoadedDoc) -> Vec<Part<'_>> {
    let (source, parsed) = (doc.source.as_str(), &doc.parsed);
    let is_blank = |bytes: Range<usize>| {
        let text = source.get(bytes).unwrap_or_default();
        // A byte order mark is no text.
        text.trim_start_matches('\u{feff}').trim().is_empty()
    };
    let mut parts: Vec<Part<'_>> = Vec::new();
    let mut open = Part {
        bytes: 0..0,
        headings: Vec::new(),
    };
    let mut text_start = 0;
    for heading in &parsed.headings {
        let bytes = &heading.span.bytes;
        // Behind a byte order mark, the first line starts in column 2.
        let starts_line = heading.span.col.get() == 1 || bytes.start == parsed.body.start;
        if heading.text.is_empty() || !starts_line {
            continue;
        }
        if !is_blank(text_start..bytes.start) {
            open.bytes.end = bytes.start;
            let next = Part {
                bytes: bytes.start..bytes.start,
                headings: Vec::new(),
            };
            parts.push(std::mem::replace(&mut open, next));
        }
        open.headings.push(&heading.text);
        text_start = bytes.end;
    }
    open.bytes.end = source.len();
    match parts.last_mut() {
        Some(last) if is_blank(text_start..source.len()) => last.join(open),
        _ => parts.push(open),
    }

    while parts.len() > MAX_PARTS {
        let sizes = parts.windows(2).map(|pair| match pair {
            [left, right] => right.bytes.end - left.bytes.start,
            _ => usize::MAX,
        });
        // `min_by_key` keeps the first of equal pairs.
        let Some((left, _)) = sizes.enumerate().min_by_key(|(_, size)| *size) else {
            break;
        };
        let right = parts.remove(left + 1);
        if let Some(left) = parts.get_mut(left) {
            left.join(right);
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    /// Text and headings of each part, after proving that the parts cover the source.
    fn parts(source: &str) -> Vec<(String, Vec<String>)> {
        let policy = crate::config::compile_for_test("").expect("config");
        let path = RepoPath::parse("d.md").expect("path");
        let doc = LoadedDoc::unlinked(&path, source.to_owned(), &policy);
        let parts = cut(&doc);
        assert!((1..=MAX_PARTS).contains(&parts.len()));
        let shown = parts.iter().map(|part| {
            let headings = part.headings.iter().map(|&text| text.to_owned());
            (source[part.bytes.clone()].to_owned(), headings.collect())
        });
        let shown: Vec<(String, Vec<String>)> = shown.collect();
        let joined: String = shown.iter().map(|(text, _)| text.as_str()).collect();
        assert_eq!(joined, source);
        shown
    }

    fn assert_parts(source: &str, expected: &[(&str, &[&str])]) {
        let expected = expected.iter().map(|(text, headings)| {
            let headings = headings.iter().map(|&text| text.to_owned());
            ((*text).to_owned(), headings.collect::<Vec<_>>())
        });
        assert_eq!(parts(source), expected.collect::<Vec<_>>(), "{source:?}");
    }

    #[test]
    fn a_document_is_cut_at_each_heading_that_starts_a_line() {
        assert_parts(
            "---\na: 1\n---\n# A\n\nOne.\n\nB\n---\nTwo.\n### C ###\nThree.",
            &[
                ("---\na: 1\n---\n", &[]),
                ("# A\n\nOne.\n\n", &["A"]),
                ("B\n---\nTwo.\n", &["B"]),
                ("### C ###\nThree.", &["C"]),
            ],
        );
        assert_parts(
            "Intro.\r\n\r\n# A\r\nOne.\r\n# B\r\nTwo.\r\n",
            &[
                ("Intro.\r\n\r\n", &[]),
                ("# A\r\nOne.\r\n", &["A"]),
                ("# B\r\nTwo.\r\n", &["B"]),
            ],
        );
        // Neither code, a quote, a list, nor an empty heading starts a part.
        let single = "# A\n\n```sh\n# code\n```\n\n    # indented\n\n> # Quoted\n\n\
                      - # Listed\n  text\n\n#\n\nEnd.\n";
        assert_parts(single, &[(single, &["A"])]);
        for plain in ["", "\n", "No heading.\n"] {
            assert_parts(plain, &[(plain, &[])]);
        }
    }

    #[test]
    fn a_heading_without_text_below_it_is_no_part_of_its_own() {
        assert_parts(
            "\n# Title\n\n## A\nOne.\n## B\n### C\nTwo.\n## End\n",
            &[
                ("\n# Title\n\n## A\nOne.\n", &["Title", "A"]),
                ("## B\n### C\nTwo.\n## End\n", &["B", "C", "End"]),
            ],
        );
        assert_parts("# A\n## B\n", &[("# A\n## B\n", &["A", "B"])]);
        let marked = "\u{feff}# A\nOne.\n# B\nTwo.\n";
        assert_parts(
            marked,
            &[("\u{feff}# A\nOne.\n", &["A"]), ("# B\nTwo.\n", &["B"])],
        );
    }

    #[test]
    fn the_smallest_neighbors_join_until_twelve_parts_are_left() {
        let numbered = |count: usize| {
            (10..10 + count).fold(String::new(), |mut text, number| {
                let _ = write!(text, "# H{number}\nx\n");
                text
            })
        };
        assert_eq!(parts(&numbered(12)).len(), 12);
        let sizes = |source: &str| -> Vec<usize> {
            let parts = parts(source);
            parts.iter().map(|(_, headings)| headings.len()).collect()
        };
        // Equal sizes: the first pair joins, and then the next pair of single parts.
        assert_eq!(sizes(&numbered(14)), [2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]);
        let forty = sizes(&numbered(40));
        assert_eq!((forty.len(), forty.iter().sum::<usize>()), (12, 40));
        // A long part is left alone.
        let long = format!("# Long\n{}\n{}", "x".repeat(500), numbered(12));
        assert_eq!(sizes(&long), [1, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]);
    }
}
