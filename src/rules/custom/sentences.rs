//! The sentences of a searched text, compared one by one to tell new text from old.
//!
//! A sentence never crosses a block edge of the parsed document, nor a line break in a
//! code block or the frontmatter.

use std::collections::BTreeSet;
use std::ops::Range;

use super::pattern::Part;
use crate::workspace::LoadedDoc;

/// Sentences the changed documents held before the change, as [`normalized`] text.
pub(super) type KnownSentences = BTreeSet<String>;

/// One sentence of a part.
pub(super) struct Sentence {
    /// Bytes in the text of the part, without list markers and surrounding whitespace.
    pub range: Range<usize>,
    /// The sentence on one line, without quote markers: equal for a rewrapped sentence.
    pub normalized: String,
}

/// Adds every sentence of `doc`, frontmatter included, to `known`.
pub(super) fn collect(doc: &LoadedDoc, known: &mut KnownSentences) {
    for part in Part::frontmatter(doc).into_iter().chain([Part::body(doc)]) {
        known.extend(of(&part).into_iter().map(|sentence| sentence.normalized));
    }
}

/// Sentences of `part` that hold a letter or digit, in text order.
pub(super) fn of(part: &Part<'_>) -> Vec<Sentence> {
    let text = part.text();
    let mut cuts = part.block_edges();
    cuts.extend([0, text.len()]);
    cuts.sort_unstable();
    cuts.dedup();

    let mut found = Vec::new();
    for block in cuts.windows(2) {
        let &[start, end] = block else { continue };
        let block = text.get(start..end).unwrap_or_default();
        let mut from = start + markers_len(block);
        while let Some(rest) = text.get(from..end).filter(|rest| !rest.is_empty()) {
            let len = sentence_len(rest);
            let sentence = &rest[..len];
            let normalized = normalized(sentence);
            if normalized.contains(char::is_alphanumeric) {
                let start = from + (len - sentence.trim_start().len());
                let range = start..start + sentence.trim().len();
                found.push(Sentence { range, normalized });
            }
            from += len;
        }
    }
    found
}

/// Bytes of the list, task, heading, and quote markers that `block` starts with.
fn markers_len(block: &str) -> usize {
    let mut rest = block.trim_start();
    while let Some(after) = without_marker(rest) {
        rest = after.trim_start();
    }
    block.len() - rest.len()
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
            (
                "> quoted\n> text. And\n> more\n",
                &["quoted text.", "And more"],
            ),
            (
                "| a | b. C |\n| - | - |\n| d | `e` |\n",
                &["a", "b.", "C", "d", "`e`"],
            ),
            ("```sh\nrun a\nrun b\n```\n", &["```sh", "run a", "run b"]),
            ("第一。第二！\n", &["第一。", "第二！"]),
            ("a\n\n---\n\n* * *\n", &["a"]),
        ] {
            assert_eq!(sentences(source), expected, "{source}");
        }
    }

    #[test]
    fn frontmatter_lines_end_a_sentence_and_ranges_point_at_the_text() {
        let doc = doc("---\na: x\nb: y. Z\n---\n-  Never *push*.\n");
        let front = Part::frontmatter(&doc).expect("frontmatter");
        let lines: Vec<String> = of(&front).into_iter().map(|line| line.normalized).collect();
        assert_eq!(lines, ["a: x", "b: y.", "Z"]);

        let body = Part::body(&doc);
        let found = of(&body);
        assert_eq!(&body.text()[found[0].range.clone()], "Never *push*.");
    }
}
