//! Markdown and YAML 1.2 frontmatter parser.
//!
//! [`ParsedDoc::parse_with`] turns one document into typed, positioned facts in a
//! single pass: frontmatter, headings, anchors, links, wikilinks, code ranges,
//! raw HTML, and claim units. It is collect-all — broken frontmatter never stops
//! the body from being parsed — and purely syntactic: link decoding, resolution
//! against the repository, and rule evaluation belong to later layers.
//!
//! Every byte range is half-open and relative to the original document, with
//! lines and columns resolved through the document's single [`LineIndex`].

mod anchors;
mod blocks;
#[cfg(any(feature = "semantic", test))]
mod claims;
mod code;
mod frontmatter;
mod line_index;
mod slug;
mod walk;
mod wikilinks;

#[cfg(test)]
mod tests;

use std::ops::Range;

pub use anchors::{Anchor, AnchorKind};
#[cfg(any(feature = "semantic", test))]
pub use claims::ClaimUnit;
pub use code::{CodeBlock, CodeBlockKind};
pub use frontmatter::{
    FrontmatterEntry, FrontmatterState, FrontmatterValue, SpanProvenance, is_calendar_date,
};
pub use line_index::{LineIndex, SourceSpan};

pub use wikilinks::{BlockId, Wikilink, WikilinkFragment};

use crate::config::{DuplicateHeadingSlugs, SluggerDialect};

/// Parser policy for one document, including lazily loaded link targets.
#[derive(Clone, Copy, Default)]
pub(crate) struct MarkdownOptions {
    pub dialect: SluggerDialect,
    pub duplicates: DuplicateHeadingSlugs,
    pub admonition_tabs: bool,
    pub jsx_components: bool,
}

/// ATX (`# Title`) or setext heading in the document body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heading {
    /// Heading level, `1` through `6`.
    pub level: u8,
    /// Visible text: inline markup, image alt text, and any `{#id}` marker removed.
    pub text: String,
    /// Automatic slug, absent for an explicit ID or text with nothing to slug.
    pub slug: Option<String>,
    /// Explicit `{#id}` written at the end of the heading.
    pub custom_id: Option<String>,
    /// `true` when the heading renders no text and no image (`STR002`).
    pub is_ghost: bool,
    /// Source extent of the whole heading.
    pub span: SourceSpan,
}

impl Heading {
    /// The only fragment published by this heading, if any.
    pub(crate) fn anchor(&self) -> Option<(&str, AnchorKind)> {
        if let Some(id) = &self.custom_id {
            return Some((id, AnchorKind::CustomId));
        }
        self.slug
            .as_deref()
            .map(|slug| (slug, AnchorKind::HeadingSlug))
    }
}

/// Whether a [`Link`] points at a resource or embeds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkKind {
    /// `[text](destination)` and other link syntaxes.
    Link,
    /// `![alt](destination)`.
    Image,
}

/// Source syntax of a [`Link`], which decides how its destination is interpreted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkSyntax {
    /// Inline or reference-style link or image.
    Standard,
    /// `<https://example.com>` URI autolink.
    Autolink,
    /// `<user@example.com>` email autolink; the destination has no `mailto:` scheme.
    Email,
}

/// Markdown link or image with its destination as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// Destination after Markdown backslash/entity unescaping, not percent-decoded.
    /// Reference-style links carry the destination of their definition.
    pub destination: String,
    /// Link or image.
    pub kind: LinkKind,
    /// Syntax family.
    pub syntax: LinkSyntax,
    /// Source extent of the link at its use site.
    pub span: SourceSpan,
}

/// Everything the parser extracts from one Markdown document.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedDoc {
    /// Line index over the whole source, for positioning further byte offsets.
    pub line_index: LineIndex,
    /// Frontmatter outcome, including its entries and wikilinks when parsed.
    pub frontmatter: FrontmatterState,
    /// Byte range of the Markdown body, after any frontmatter block.
    pub body: Range<usize>,
    /// Body headings in document order.
    pub headings: Vec<Heading>,
    /// Every fragment target the body declares, in document order.
    pub anchors: Vec<Anchor>,
    /// Raw HTML: one span per HTML block and per inline tag or comment.
    pub raw_html: Vec<SourceSpan>,
    /// Extent of every table, in document order.
    pub tables: Vec<Range<usize>>,
    /// Where a block starts or ends, sorted: paragraphs, headings, quotes, lists and their
    /// items, table cells, code, raw HTML, footnotes, and thematic breaks.
    pub block_edges: Vec<usize>,
    /// Markdown links and images.
    pub links: Vec<Link>,
    /// Where link destinations are written, sorted: inline link and image destinations,
    /// autolink contents, and reference definition destinations. Link text is not part
    /// of these ranges.
    pub link_destinations: Vec<Range<usize>>,
    /// Body wikilinks and embeds outside code.
    pub wikilinks: Vec<Wikilink>,
    /// Trailing `^block-id` definitions outside code.
    pub block_ids: Vec<BlockId>,
    /// Fenced and indented code blocks.
    pub code_blocks: Vec<CodeBlock>,
    /// Inline code spans, including their backticks.
    pub inline_code: Vec<SourceSpan>,
    /// Paragraph and list-item claim units.
    #[cfg(any(feature = "semantic", test))]
    pub claim_units: Vec<ClaimUnit>,
}

impl ParsedDoc {
    pub(crate) fn parse_with(source: &str, options: MarkdownOptions) -> Self {
        let line_index = LineIndex::new(source);
        let frontmatter = frontmatter::parse(source, &line_index);
        let body_start = frontmatter
            .body_start_offset()
            .max(frontmatter::bom_len(source));
        let body = body_start..source.len();
        let parts = walk::walk(source, &line_index, body.clone(), options);

        let mut code_ranges: Vec<Range<usize>> = parts
            .code_blocks
            .iter()
            .map(|block| block.span.bytes.clone())
            .chain(parts.inline_code.iter().map(|span| span.bytes.clone()))
            .collect();
        code_ranges.sort_by_key(|range| range.start);

        Self {
            wikilinks: wikilinks::scan_body(source, &line_index, body.clone(), &code_ranges),
            block_ids: wikilinks::scan_block_ids(source, &line_index, body.clone(), &code_ranges),
            line_index,
            frontmatter,
            body,
            headings: parts.headings,
            anchors: parts.anchors,
            raw_html: parts.raw_html,
            tables: parts.tables,
            block_edges: parts.block_edges,
            links: parts.links,
            link_destinations: parts.link_destinations,
            code_blocks: parts.code_blocks,
            inline_code: parts.inline_code,
            #[cfg(any(feature = "semantic", test))]
            claim_units: parts.claim_units,
        }
    }

    /// Drops the raw HTML `is_gone` accepts, and the wikilinks written inside it: the only
    /// facts the parser takes from the text of a comment.
    pub(crate) fn forget_html(&mut self, is_gone: impl Fn(&Range<usize>) -> bool) {
        self.raw_html.retain(|span| !is_gone(&span.bytes));
        self.wikilinks.retain(|link| !is_gone(&link.span.bytes));
    }

    /// Level-1 headings in the body (`STR004`).
    pub fn body_h1s(&self) -> impl Iterator<Item = &Heading> {
        self.headings.iter().filter(|heading| heading.level == 1)
    }

    /// First fenced code block that has no closing fence and reaches EOF (`STR005`).
    ///
    /// Container-ended unclosed fences (such as an unclosed fence inside a blockquote
    /// or list item followed by normal Markdown) stop with their container instead of
    /// swallowing the rest of the document, so only a fence with whitespace-only
    /// trailing text in `source` is returned.
    pub fn unclosed_fence_at_eof(&self, source: &str) -> Option<&CodeBlock> {
        self.code_blocks.iter().find(|block| {
            block.is_unclosed_fence()
                && source
                    .get(block.span.bytes.end..)
                    .is_some_and(|tail| tail.trim().is_empty())
        })
    }
}
