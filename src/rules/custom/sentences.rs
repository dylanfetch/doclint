//! The sentences of a searched text, compared one by one to tell new text from old.
//!
//! A sentence never crosses a block edge of the parsed document, nor a line break in a
//! code block or the frontmatter.

use std::collections::BTreeSet;
use std::ops::Range;

use super::pattern::{Part, Syntax};
use crate::workspace::LoadedDoc;

/// Sentences the changed documents held before the change, as [`normalized`] text.
pub(super) type KnownSentences = BTreeSet<String>;

/// One sentence of a part.
pub(super) struct Sentence {
    /// Bytes in the text of the part, block markers before the sentence included.
    pub range: Range<usize>,
    /// Offset in the text of the part where the sentence goes on after its block markers.
    text_start: usize,
    /// The sentence on one line, without block markers: equal for a rewrapped sentence.
    pub normalized: String,
}

impl Sentence {
    /// What the bytes `found` of the part's `text` touch of this sentence: that text on one
    /// line, and the bytes of `normalized` it covers.
    pub(super) fn touched(&self, text: &str, found: &Range<usize>) -> (String, Range<usize>) {
        // From its text on, a sentence also has the whitespace and quote marker of a line
        // break before it, which `normalized` drops.
        let first = self.range.start.min(self.text_start);
        let (start, end) = (found.start.max(first), found.end.min(self.range.end));
        let touched = normalized(text.get(start..end).unwrap_or_default());

        // Text up to an offset normalizes to the start of the sentence, except for the space
        // that a line break or a run of whitespace became, and for what closes a heading.
        let len_until = |at: usize| {
            let before = text.get(self.text_start..at).unwrap_or_default();
            normalized(before).len().min(self.normalized.len())
        };
        let (from, to) = (len_until(start), len_until(end));
        let rest = self.normalized.get(from..).unwrap_or_default();
        let from = from + usize::from(rest.starts_with(' '));
        (touched, from..to.max(from))
    }
}

/// Adds every sentence of `doc`, frontmatter included, to `known`.
pub(super) fn collect(doc: &LoadedDoc, known: &mut KnownSentences) {
    for part in Part::frontmatter(doc).into_iter().chain([Part::body(doc)]) {
        known.extend(of(&part).into_iter().map(|sentence| sentence.normalized));
    }
}

/// Sentences of `part` in text order: everything but whitespace, block markers without
/// text, and the lines of a table.
pub(super) fn of(part: &Part<'_>) -> Vec<Sentence> {
    let text = part.text();
    let mut cuts = part.block_edges();
    cuts.extend([0, text.len()]);
    cuts.sort_unstable();
    cuts.dedup();
    let headings = part.heading_starts();

    let mut found: Vec<Sentence> = Vec::new();
    // Start of markers that a block edge separates from their text, as in a loose list.
    let mut markers = None;
    for block in cuts.windows(2) {
        let &[start, end] = block else { continue };
        let block = text.get(start..end).unwrap_or_default();
        let syntax = part.syntax(start);
        let skipped = match syntax {
            Syntax::Literal { quotes } if text[..start].ends_with('\n') => {
                quotes_len(block, quotes)
            }
            Syntax::Literal { .. } => 0,
            Syntax::Markdown | Syntax::Table => markers_len(block),
        };
        let mut range_start = start + (block.len() - block.trim_start().len());
        let mut from = start + skipped;
        let is_heading = headings.contains(&start);
        if from == end {
            // An empty item or heading has no text on the line of its marker.
            if block.contains('\n') || is_heading {
                markers = None;
            } else if range_start < end {
                markers.get_or_insert(range_start);
            }
            continue;
        }
        let text_len = if is_heading {
            heading_text_len(block)
        } else {
            block.len()
        };
        let (first, text_end) = (found.len(), start + text_len);
        while let Some(rest) = text
            .get(from..text_end)
            .filter(|rest| !rest.trim().is_empty())
        {
            let len = sentence_len(rest);
            let normalized = normalized(&rest[..len]);
            if syntax != Syntax::Table || !is_table_line(&normalized) {
                let range =
                    markers.take().unwrap_or(range_start)..from + rest[..len].trim_end().len();
                found.push(Sentence {
                    range,
                    text_start: from,
                    normalized,
                });
            }
            from += len;
            let after = text.get(from..text_end).unwrap_or_default();
            range_start = from + (after.len() - after.trim_start().len());
        }
        // What closes a heading belongs to its last sentence.
        if let Some(last) = found[first..].last_mut() {
            last.range.end = last.range.end.max(start + block.trim_end().len());
        }
    }
    found
}

/// `true` for the delimiters of a table, which the parser leaves between its cells.
fn is_table_line(text: &str) -> bool {
    text.contains('|')
        && text
            .chars()
            .all(|c| matches!(c, '|' | '-' | ':' | ' ' | '>'))
}

/// Bytes of the heading `block` before its underline or its closing `#` marks.
fn heading_text_len(block: &str) -> usize {
    let block = block.trim_end();
    if let Some((text, last)) = block.rsplit_once('\n') {
        let underline = last.trim_start_matches([' ', '\t', '>']);
        let is_underline = ['=', '-']
            .iter()
            .any(|&mark| underline.chars().all(|c| c == mark));
        return if is_underline {
            text.len()
        } else {
            block.len()
        };
    }
    let text = block.trim_end_matches('#');
    if text.ends_with([' ', '\t']) {
        text.len()
    } else {
        block.len()
    }
}

/// Bytes of the list, task, heading, and quote markers that `block` starts with.
fn markers_len(block: &str) -> usize {
    let mut rest = block.trim_start();
    while let Some(after) = without_marker(rest) {
        rest = after.trim_start();
    }
    block.len() - rest.len()
}

/// Bytes of up to `quotes` quote markers that the code line `line` starts with.
fn quotes_len(line: &str, quotes: usize) -> usize {
    let mut rest = line;
    for _ in 0..quotes {
        let Some(after) = rest.trim_start().strip_prefix('>') else {
            break;
        };
        rest = after;
    }
    line.len() - rest.len()
}

/// `text` after the one block marker it starts with.
fn without_marker(text: &str) -> Option<&str> {
    if let Some(after) = text.strip_prefix('>') {
        return Some(after);
    }
    let unnumbered = text.trim_start_matches(|c: char| c.is_ascii_digit());
    let after = if unnumbered.len() < text.len() {
        unnumbered.strip_prefix(['.', ')'])
    } else if text.starts_with('#') {
        Some(text.trim_start_matches('#'))
    } else {
        ["-", "*", "+", "[ ]", "[x]", "[X]"]
            .iter()
            .find_map(|marker| text.strip_prefix(marker))
    };
    after.filter(|after| after.is_empty() || after.starts_with(char::is_whitespace))
}

/// Bytes of the first sentence of `text`, the punctuation that ends it included.
///
/// A sentence ends at `.`, `!`, or `?`, with any closing quotes, brackets, and emphasis,
/// before whitespace, unless the text goes on in lowercase, as after `e.g.`. The full-width
/// forms need no whitespace.
fn sentence_len(text: &str) -> usize {
    let is_end = |c: char| matches!(c, '.' | '!' | '?' | '。' | '！' | '？');
    let is_closing = |c: char| "\"')]}*_`~”’»」』）".contains(c);
    let mut at = 0;
    while let Some(found) = text[at..].find(is_end) {
        let rest = text[at + found..].trim_start_matches(is_end);
        let ended = &text[..text.len() - rest.len()];
        let rest = rest.trim_start_matches(is_closing);
        at = text.len() - rest.len();
        if ended.ends_with(['。', '！', '？']) {
            return at;
        }
        let next = rest.trim_start_matches(|c: char| !c.is_alphanumeric());
        if rest.starts_with(char::is_whitespace) && !next.starts_with(char::is_lowercase) {
            return at;
        }
    }
    text.len()
}

/// `sentence` on one line, without the quote marker of each further line.
fn normalized(sentence: &str) -> String {
    let lines = sentence.lines().enumerate().map(|(number, line)| {
        if number == 0 {
            line
        } else {
            line.trim_start_matches(|c: char| c == '>' || c.is_whitespace())
        }
    });
    let words: Vec<&str> = lines.flat_map(str::split_whitespace).collect();
    words.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::compile_for_test;
    use crate::diagnostic::RepoPath;

    fn doc(source: &str) -> LoadedDoc {
        let policy = compile_for_test("").expect("empty config");
        let path = RepoPath::parse("a.md").expect("path");
        LoadedDoc::unlinked(&path, source.to_owned(), &policy)
    }

    fn sentences(source: &str) -> Vec<String> {
        let mut known = KnownSentences::new();
        collect(&doc(source), &mut known);
        let doc = doc(source);
        let found = of(&Part::body(&doc)).into_iter();
        found
            .inspect(|sentence| assert!(known.contains(&sentence.normalized)))
            .map(|sentence| sentence.normalized)
            .collect()
    }

    #[test]
    fn blocks_and_punctuation_end_a_sentence() {
        for (source, expected) in [
            ("One. Two! Three?\n", &["One.", "Two!", "Three?"][..]),
            (
                "**Never push.** Ask (first.) Then go.\n",
                &["**Never push.**", "Ask (first.)", "Then go."],
            ),
            (
                "Use a tool, e.g. this one, in v1.2 and up...\n",
                &["Use a tool, e.g. this one, in v1.2 and up..."],
            ),
            (
                "# Title\nText\n\nMore\ntext\n",
                &["Title", "Text", "More text"],
            ),
            (
                "- one\n- two\n  - three\n\n1. four\n2. [ ] five. Six\n",
                &["one", "two", "three", "four", "five.", "Six"],
            ),
            ("1. loose\n\n2. item\n", &["loose", "item"]),
            // The same heading in every syntax, and a `#` that belongs to the text.
            (
                "## Go on ##\n\nGo on\n---\n\n> Go\n> on\n> ===\n\n# In C#\n",
                &["Go on", "Go on", "Go on", "In C#"],
            ),
            (
                "> quoted\n> text. And\n> more\n",
                &["quoted text.", "And more"],
            ),
            (
                "| a | b. C |\n| - | - |\n| d | `e` |\n",
                &["a", "b.", "C", "d", "`e`"],
            ),
            (
                "```sh\nrun a\nrun b\n```\n",
                &["```sh", "run a", "run b", "```"],
            ),
            // Code in a quote is the same code, and keeps a `>` of its own.
            (
                "> ```sh\n> run\n>\n> > out\n> ```\n",
                &["```sh", "run", "> out", "```"],
            ),
            // Outside a table, its delimiters are text.
            ("|---|\n", &["|---|"]),
            ("第一。第二！\n", &["第一。", "第二！"]),
            ("a\n\n---\n\n...\n", &["a", "---", "..."]),
        ] {
            assert_eq!(sentences(source), expected, "{source}");
        }
    }

    #[test]
    fn frontmatter_lines_end_a_sentence_and_ranges_point_at_the_text() {
        let doc = doc(
            "---\na: x\nb: y. Z\n# c\n---\n-  Never *push*. Go.\n\n1. loose\n\n2. item\n\n-\n\nText\n",
        );
        let front = Part::frontmatter(&doc).expect("frontmatter");
        let lines: Vec<String> = of(&front).into_iter().map(|line| line.normalized).collect();
        assert_eq!(lines, ["a: x", "b: y.", "Z", "# c"]);

        let body = Part::body(&doc);
        let found = of(&body);
        let found: Vec<&str> = found.into_iter().map(|it| &body.text()[it.range]).collect();
        // Markers belong to the first sentence, so a match on them alone counts.
        assert_eq!(
            found,
            ["-  Never *push*.", "Go.", "1. loose", "2. item", "Text"]
        );
    }
}
