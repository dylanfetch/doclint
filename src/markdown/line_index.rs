//! Byte-offset → 1-based `(line, column)` lookup over the original document source.
//!
//! One [`LineIndex`] is built per document from the *whole* source (frontmatter
//! included), so every span the parser reports shares the same coordinate space.

use std::num::NonZeroUsize;
use std::ops::Range;

use crate::diagnostic::Position;

/// Line-start table for one document.
///
/// Lines end at `\n`, `\r\n`, or a lone `\r` (matching `CommonMark` and YAML), so a
/// CRLF pair counts as a single line break. Columns count Unicode scalar values,
/// not bytes, and both lines and columns are 1-based.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineIndex {
    /// Byte offset at which each line starts; always begins with `0`.
    line_starts: Vec<usize>,
}

impl LineIndex {
    /// Builds the line-start table for `source`.
    pub fn new(source: &str) -> Self {
        let bytes = source.as_bytes();
        let mut line_starts = Vec::with_capacity(bytes.len() / 40 + 1);
        line_starts.push(0);
        for (idx, &byte) in bytes.iter().enumerate() {
            let is_break = match byte {
                b'\n' => true,
                b'\r' => bytes.get(idx + 1) != Some(&b'\n'),
                _ => false,
            };
            if is_break {
                line_starts.push(idx + 1);
            }
        }
        Self { line_starts }
    }

    /// 1-based line containing byte `offset`; offsets past the end map to the last line.
    pub fn line(&self, offset: usize) -> NonZeroUsize {
        let line = self.line_starts.partition_point(|&start| start <= offset);
        NonZeroUsize::new(line).unwrap_or(NonZeroUsize::MIN)
    }

    /// 1-based `(line, column)` of byte `offset` in `source`.
    ///
    /// `source` must be the text this index was built from. The column counts the
    /// scalar values that start before `offset` on its line, so an offset inside a
    /// multi-byte character resolves to the column after that character.
    pub fn line_col(&self, source: &str, offset: usize) -> (NonZeroUsize, NonZeroUsize) {
        let line = self.line(offset);
        let line_start = self
            .line_starts
            .get(line.get() - 1)
            .copied()
            .unwrap_or_default();
        let preceding = source.get(line_start..).map_or(0, |rest| {
            let end = offset.saturating_sub(line_start).min(rest.len());
            rest.as_bytes()[..end]
                .iter()
                .filter(|&&byte| (byte & 0b1100_0000) != 0b1000_0000)
                .count()
        });
        (line, NonZeroUsize::MIN.saturating_add(preceding))
    }

    /// Diagnostic [`Position`] of byte `offset` in `source`.
    pub fn position(&self, source: &str, offset: usize) -> Position {
        let (line, col) = self.line_col(source, offset);
        Position::at(line, col)
    }

    /// Resolves a half-open byte range into a [`SourceSpan`] with its line extent.
    pub fn span(&self, source: &str, bytes: Range<usize>) -> SourceSpan {
        let (line, col) = self.line_col(source, bytes.start);
        let last_byte = bytes.end.saturating_sub(1).max(bytes.start);
        SourceSpan {
            end_line: self.line(last_byte),
            bytes,
            line,
            col,
        }
    }
}

/// Half-open UTF-8 byte range in the original document plus its resolved line extent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceSpan {
    /// Half-open byte range relative to the start of the original document.
    pub bytes: Range<usize>,
    /// 1-based line of the first byte.
    pub line: NonZeroUsize,
    /// 1-based scalar-value column of the first byte.
    pub col: NonZeroUsize,
    /// 1-based line of the last byte (equal to `line` for single-line spans).
    pub end_line: NonZeroUsize,
}

impl SourceSpan {
    /// Diagnostic [`Position`] of the span start.
    pub const fn position(&self) -> Position {
        Position::at(self.line, self.col)
    }

    /// Text covered by this span in `source`, or `""` if the range does not fit `source`.
    pub fn slice<'a>(&self, source: &'a str) -> &'a str {
        source.get(self.bytes.clone()).unwrap_or_default()
    }
}

/// Shrinks `range` so it no longer ends in whitespace or line breaks.
pub(super) fn trim_range_end(source: &str, range: Range<usize>) -> Range<usize> {
    let trimmed = source
        .get(range.clone())
        .map_or(0, |text| text.trim_end().len());
    range.start..range.start + trimmed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line_col(source: &str, offset: usize) -> (usize, usize) {
        let (line, col) = LineIndex::new(source).line_col(source, offset);
        (line.get(), col.get())
    }

    #[test]
    fn lf_offsets_map_to_one_based_lines_and_columns() {
        let source = "ab\ncd\n";
        assert_eq!(line_col(source, 0), (1, 1));
        assert_eq!(line_col(source, 1), (1, 2));
        assert_eq!(line_col(source, 2), (1, 3), "the newline belongs to line 1");
        assert_eq!(line_col(source, 3), (2, 1));
        assert_eq!(line_col(source, 6), (3, 1), "EOF after a trailing newline");
        assert_eq!(line_col(source, 99), (3, 1), "past-the-end clamps");
    }

    #[test]
    fn crlf_counts_as_one_break_and_lone_cr_as_its_own() {
        let crlf = "ab\r\ncd\r\nef";
        assert_eq!(line_col(crlf, 4), (2, 1));
        assert_eq!(line_col(crlf, 8), (3, 1));
        assert_eq!(line_col(crlf, 9), (3, 2));

        let lone_cr = "ab\rcd";
        assert_eq!(line_col(lone_cr, 3), (2, 1));
    }

    #[test]
    fn columns_count_scalar_values_not_bytes() {
        let source = "é😀x\nyz";
        assert_eq!(line_col(source, 0), (1, 1));
        assert_eq!(line_col(source, 2), (1, 2), "after 2-byte é");
        assert_eq!(line_col(source, 6), (1, 3), "after 4-byte emoji");
        assert_eq!(line_col(source, 4), (1, 3), "mid-character rounds up");
        assert_eq!(line_col(source, 8), (2, 1));
    }

    #[test]
    fn spans_report_start_position_and_last_line() {
        let source = "one\ntwo\nthree\n";
        let index = LineIndex::new(source);

        let multi = index.span(source, 4..13);
        assert_eq!(multi.slice(source), "two\nthree");
        assert_eq!(multi.position(), index.position(source, 4));
        assert_eq!((multi.line.get(), multi.end_line.get()), (2, 3));

        let through_newline = index.span(source, 0..4);
        assert_eq!(through_newline.end_line.get(), 1, "end is exclusive");

        let empty = index.span(source, 4..4);
        assert_eq!((empty.line.get(), empty.end_line.get()), (2, 2));
        assert_eq!(index.span(source, 0..99).slice(source), "");
    }

    #[test]
    fn trim_range_end_drops_trailing_line_breaks_only() {
        let source = "  text \r\n\nnext";
        assert_eq!(trim_range_end(source, 0..10), 0..6);
        assert_eq!(trim_range_end(source, 10..14), 10..14);
    }
}
