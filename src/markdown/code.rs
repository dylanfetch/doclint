//! Code-block model and fenced-block closure detection (`STR005`).

use super::line_index::SourceSpan;

/// Syntax used to write a [`CodeBlock`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeBlockKind {
    /// Backtick or tilde fenced block.
    Fenced {
        /// Info string after the opening fence (language and flags), possibly empty.
        info: String,
        /// `false` when no closing fence was written, so the block was ended
        /// only by the end of the document or of its container.
        closed: bool,
    },
    /// Four-space indented block.
    Indented,
}

/// One fenced or indented code block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeBlock {
    /// Block syntax and, for fences, the info string and closure state.
    pub kind: CodeBlockKind,
    /// Source extent, including fence lines.
    pub span: SourceSpan,
}

impl CodeBlock {
    /// `true` for a fenced block that has no closing fence.
    pub const fn is_unclosed_fence(&self) -> bool {
        matches!(self.kind, CodeBlockKind::Fenced { closed: false, .. })
    }
}

/// Decides whether a fenced block was explicitly closed.
///
/// The Markdown parser ends a fenced block identically for a closing fence, the
/// end of the document, or the end of a container, so closure has to be read from
/// the source: `block` is the block's text starting at its opening fence, and
/// `content_end` is the offset within `block` where its last content line ends
/// (`None` when the block has no content). Whatever follows the content can only
/// be a closing fence, which must repeat the opening fence character at least as
/// many times.
pub(super) fn fence_is_closed(block: &str, content_end: Option<usize>) -> bool {
    let opening = block.trim_start_matches(' ');
    let Some(fence_char) = opening.chars().next().filter(|ch| matches!(ch, '`' | '~')) else {
        return false;
    };
    let opening_len = fence_run(opening, fence_char);
    let after_content = content_end.or_else(|| block.find('\n').map(|idx| idx + 1));
    after_content
        .and_then(|start| block.get(start..))
        .is_some_and(|tail| {
            tail.match_indices(fence_char)
                .any(|(idx, _)| fence_run(&tail[idx..], fence_char) >= opening_len)
        })
}

fn fence_run(text: &str, fence_char: char) -> usize {
    text.chars().take_while(|&ch| ch == fence_char).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_fence_after_content_closes_the_block() {
        assert!(fence_is_closed("```rust\nfn a() {}\n```", Some(18)));
        assert!(fence_is_closed("~~~\nx\n~~~~~", Some(6)));
        assert!(fence_is_closed("```\n```", None), "empty closed block");
        assert!(fence_is_closed("```\r\ncr\r\n```", Some(9)));
        assert!(
            fence_is_closed("```\n> quoted\n> ```", Some(13)),
            "container prefix"
        );
    }

    #[test]
    fn blocks_ended_by_eof_or_container_are_unclosed() {
        assert!(!fence_is_closed("```\ncode\n", Some(9)));
        assert!(!fence_is_closed("```", None), "opening fence at EOF");
        assert!(!fence_is_closed("```\n", None));
        assert!(!fence_is_closed("~~~\ncode\n\n\n", Some(11)));
        // A shorter fence is content of the longer one, and can never close it.
        assert!(!fence_is_closed("````\na ``` b\n```\n", Some(13)));
        assert!(!fence_is_closed("````\ncode\n```", Some(10)));
        assert!(!fence_is_closed("```\ncode\n~~~", Some(9)));
        assert!(!fence_is_closed("not a fence", None));
    }
}
