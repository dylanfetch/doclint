//! Single `pulldown-cmark` offset walk over the document body.
//!
//! The walk only routes events: heading text, anchors, fence closure, and claim
//! units are each decided by their owning module.

use std::ops::Range;

use pulldown_cmark::{CodeBlockKind as FenceKind, Event, HeadingLevel, LinkType};
use pulldown_cmark::{Options, Parser, Tag, TagEnd};

use super::MarkdownOptions;
use super::anchors::{self, Anchor, AnchorKind};
use super::blocks::Input;
#[cfg(any(feature = "semantic", test))]
use super::claims::{ClaimTracker, ClaimUnit};
use super::code::{self, CodeBlock, CodeBlockKind};
use super::line_index::{LineIndex, SourceSpan, trim_range_end};
use super::slug::Slugger;
use super::{Heading, Link, LinkKind, LinkSyntax};

/// Body facts produced by the event walk.
#[derive(Debug, Default)]
pub(super) struct BodyParts {
    pub headings: Vec<Heading>,
    pub anchors: Vec<Anchor>,
    pub raw_html: Vec<SourceSpan>,
    pub tables: Vec<Range<usize>>,
    pub block_edges: Vec<usize>,
    pub links: Vec<Link>,
    pub link_destinations: Vec<Range<usize>>,
    pub code_blocks: Vec<CodeBlock>,
    pub inline_code: Vec<SourceSpan>,
    #[cfg(any(feature = "semantic", test))]
    pub claim_units: Vec<ClaimUnit>,
}

/// Walks `source[body]` and collects its [`BodyParts`] in document coordinates.
pub(super) fn walk(
    source: &str,
    index: &LineIndex,
    body: Range<usize>,
    policy: MarkdownOptions,
) -> BodyParts {
    let mut walk = Walk {
        source,
        index,
        slugger: Slugger::with_policy(policy.dialect, policy.duplicates),
        html: anchors::HtmlAnchors::default(),
        heading: None,
        code: None,
        image_depth: 0,
        open_links: Vec::new(),
        #[cfg(any(feature = "semantic", test))]
        claims: ClaimTracker::default(),
        parts: BodyParts::default(),
    };
    let text = source.get(body.clone()).unwrap_or_default();
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS;
    let input = Input::new(text, policy, options);
    let mut events = Parser::new_ext(&input.text, options).into_offset_iter();
    // The one place body-relative parser offsets become document offsets.
    let in_document = |range| input.document_range(range, body.start);
    for (event, range) in events.by_ref() {
        walk.event(event, in_document(range));
    }
    for (_, definition) in events.reference_definitions().iter() {
        walk.definition_destination(in_document(definition.span.clone()));
    }
    walk.parts.block_edges.sort_unstable();
    walk.parts.block_edges.dedup();
    walk.parts
        .link_destinations
        .sort_by_key(|range| range.start);
    #[cfg(any(feature = "semantic", test))]
    {
        walk.parts.claim_units = walk.claims.finish(source, index);
    }
    walk.parts
}

/// Heading whose inline content is still being collected.
struct OpenHeading {
    level: u8,
    text: String,
    /// Document range of the trailing run of plain text events, if the heading
    /// currently ends in plain text.
    literal: Option<Range<usize>>,
    has_image: bool,
}

/// Code block whose content events are still arriving.
struct OpenCode {
    /// Info string for fenced blocks; `None` for indented blocks.
    info: Option<String>,
    /// Document offset where the last content event ended.
    content_end: Option<usize>,
}

struct Walk<'a> {
    source: &'a str,
    index: &'a LineIndex,
    slugger: Slugger,
    html: anchors::HtmlAnchors,
    heading: Option<OpenHeading>,
    code: Option<OpenCode>,
    image_depth: usize,
    /// One entry per open link or image. For an inline one, the offset where the link
    /// text read so far ends, which is where its `](destination)` tail can begin.
    open_links: Vec<Option<usize>>,
    #[cfg(any(feature = "semantic", test))]
    claims: ClaimTracker,
    parts: BodyParts,
}

impl Walk<'_> {
    fn event(&mut self, event: Event<'_>, range: Range<usize>) {
        self.collect_heading_text(&event, &range);
        // Every event inside a link, a nested image included, is part of its text.
        let closes_link = matches!(event, Event::End(TagEnd::Link | TagEnd::Image));
        if let (false, Some(Some(text_end))) = (closes_link, self.open_links.last_mut()) {
            *text_end = (*text_end).max(range.end);
        }
        if is_block(&event) {
            self.parts.block_edges.extend([range.start, range.end]);
        }
        match event {
            Event::Start(tag) => self.start(tag, range),
            Event::End(tag) => self.end(tag, range),
            #[cfg(any(feature = "semantic", test))]
            Event::Text(text)
                if self.code.is_none() && self.heading.is_none() && self.image_depth == 0 =>
            {
                self.claims.text(&text);
            }
            Event::Text(_) => {
                if let Some(code) = &mut self.code {
                    code.content_end = Some(range.end);
                }
            }
            Event::Code(_) => self.parts.inline_code.push(self.span(range)),
            Event::InlineHtml(_) => self.raw_html(range, false),
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag<'_>, range: Range<usize>) {
        match tag {
            Tag::Heading { level, .. } => {
                self.heading = Some(OpenHeading {
                    level: level_number(level),
                    text: String::new(),
                    literal: None,
                    has_image: false,
                });
            }
            #[cfg(any(feature = "semantic", test))]
            Tag::Paragraph => self.claims.start_paragraph(range),
            #[cfg(any(feature = "semantic", test))]
            Tag::List(_) => self.claims.start_list(range.start),
            #[cfg(any(feature = "semantic", test))]
            Tag::Item => self.claims.start_item(range.start),
            Tag::CodeBlock(kind) => {
                self.code = Some(OpenCode {
                    info: match kind {
                        FenceKind::Fenced(info) => Some(info.into_string()),
                        FenceKind::Indented => None,
                    },
                    content_end: None,
                });
            }
            Tag::HtmlBlock => self.raw_html(range, true),
            Tag::Table(_) => self.parts.tables.push(range),
            Tag::Link {
                link_type,
                dest_url,
                ..
            } => self.link(LinkKind::Link, link_type, &dest_url, range),
            Tag::Image {
                link_type,
                dest_url,
                ..
            } => {
                self.image_depth += 1;
                self.link(LinkKind::Image, link_type, &dest_url, range);
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd, range: Range<usize>) {
        match tag {
            TagEnd::Heading(_) => {
                self.html.reset();
                self.finish_heading(range);
            }
            TagEnd::Paragraph => {
                self.html.reset();
                #[cfg(any(feature = "semantic", test))]
                self.claims.end_paragraph();
            }
            #[cfg(any(feature = "semantic", test))]
            TagEnd::Item => self.claims.end_item(range.end),
            TagEnd::CodeBlock => self.finish_code_block(range),
            TagEnd::Link => self.inline_destination(&range),
            TagEnd::Image => {
                self.image_depth = self.image_depth.saturating_sub(1);
                self.inline_destination(&range);
            }
            _ => {}
        }
    }

    /// Appends an inline event's visible text to the open heading, if any.
    ///
    /// Image alt text is not visible text. Any event other than plain text ends
    /// the current literal run, which is what a `{#id}` marker must sit in.
    fn collect_heading_text(&mut self, event: &Event<'_>, range: &Range<usize>) {
        if self.image_depth > 0 {
            return;
        }
        let Some(heading) = &mut self.heading else {
            return;
        };
        match event {
            Event::Text(text) => {
                heading.text.push_str(text);
                let run_start = heading
                    .literal
                    .as_ref()
                    .map_or(range.start, |run| run.start);
                heading.literal = Some(run_start..range.end);
                return;
            }
            Event::End(TagEnd::Heading(_)) => return,
            Event::Code(text) | Event::InlineMath(text) | Event::DisplayMath(text) => {
                heading.text.push_str(text);
            }
            Event::SoftBreak | Event::HardBreak => heading.text.push(' '),
            Event::Start(Tag::Image { .. }) => heading.has_image = true,
            _ => {}
        }
        heading.literal = None;
    }

    fn finish_heading(&mut self, range: Range<usize>) {
        let Some(open) = self.heading.take() else {
            return;
        };
        let literal_source = open
            .literal
            .and_then(|run| {
                // An escaped leading punctuation event starts after its backslash.
                let prefix = self.source.get(..run.start)?;
                let start = prefix.trim_end_matches('\\').len();
                self.source.get(start..run.end)
            })
            .unwrap_or_default();
        let (text, custom_id) = anchors::split_custom_id(&open.text, literal_source);
        let is_ghost = anchors::is_ghost_heading(text, open.has_image);
        let slug = (custom_id.is_none() && !is_ghost)
            .then(|| self.slugger.slug(text))
            .filter(|slug| !slug.is_empty());
        let span = self.span(trim_range_end(self.source, range));
        let heading = Heading {
            level: open.level,
            text: text.to_owned(),
            slug,
            custom_id: custom_id.map(str::to_owned),
            is_ghost,
            span,
        };
        if let Some((id, kind)) = heading.anchor() {
            self.parts.anchors.push(Anchor {
                id: id.to_owned(),
                kind,
                span: heading.span.clone(),
            });
        }
        self.parts.headings.push(heading);
    }

    fn finish_code_block(&mut self, range: Range<usize>) {
        let Some(open) = self.code.take() else {
            return;
        };
        let kind = match open.info {
            Some(info) => CodeBlockKind::Fenced {
                info,
                closed: code::fence_is_closed(
                    self.source.get(range.clone()).unwrap_or_default(),
                    open.content_end.map(|end| end.saturating_sub(range.start)),
                ),
            },
            None => CodeBlockKind::Indented,
        };
        let span = self.span(trim_range_end(self.source, range));
        self.parts.code_blocks.push(CodeBlock { kind, span });
    }

    /// Records a raw HTML block or inline tag and the anchors it declares.
    fn raw_html(&mut self, range: Range<usize>, is_block: bool) {
        if is_block {
            self.html.reset();
        }
        let html = self.source.get(range.clone()).unwrap_or_default();
        for anchor in self.html.scan(html) {
            let tag = range.start + anchor.tag.start..range.start + anchor.tag.end;
            self.parts.anchors.push(Anchor {
                id: anchor.id,
                kind: AnchorKind::Html,
                span: self.span(tag),
            });
        }
        if is_block {
            self.html.reset();
        }
        let span = self.span(trim_range_end(self.source, range));
        self.parts.raw_html.push(span);
    }

    fn link(
        &mut self,
        kind: LinkKind,
        link_type: LinkType,
        destination: &str,
        range: Range<usize>,
    ) {
        let syntax = match link_type {
            LinkType::Autolink => LinkSyntax::Autolink,
            LinkType::Email => LinkSyntax::Email,
            LinkType::Inline
            | LinkType::Reference
            | LinkType::ReferenceUnknown
            | LinkType::Collapsed
            | LinkType::CollapsedUnknown
            | LinkType::Shortcut
            | LinkType::ShortcutUnknown
            | LinkType::WikiLink { .. } => LinkSyntax::Standard,
        };
        // The parser's range for a collapsed reference stops before its `[]`.
        let is_collapsed = matches!(link_type, LinkType::Collapsed | LinkType::CollapsedUnknown);
        let has_suffix = self
            .source
            .get(range.end..)
            .is_some_and(|rest| rest.starts_with("[]"));
        let end = range.end + if is_collapsed && has_suffix { 2 } else { 0 };
        self.open_links.push(match link_type {
            LinkType::Inline => Some(range.start + if kind == LinkKind::Image { 2 } else { 1 }),
            _ => None,
        });
        if syntax != LinkSyntax::Standard && range.len() > 2 {
            // An autolink is its destination between `<` and `>`.
            let inner = range.start + 1..range.end - 1;
            self.parts.link_destinations.push(inner);
        }
        self.parts.links.push(Link {
            destination: destination.to_owned(),
            kind,
            syntax,
            span: self.span(range.start..end),
        });
    }

    /// Records where the destination of the inline link or image ending at `range.end`
    /// is written: after the `](` that follows its text.
    fn inline_destination(&mut self, range: &Range<usize>) {
        let Some(Some(text_end)) = self.open_links.pop() else {
            return;
        };
        let tail = self.source.get(text_end..range.end).unwrap_or_default();
        let written = tail
            .find("](")
            .and_then(|close| destination_at(tail, close + 2));
        if let Some(written) = written {
            let destination = text_end + written.start..text_end + written.end;
            self.parts.link_destinations.push(destination);
        }
    }

    /// Records where the destination of the reference definition at `span`
    /// (`[label]: destination "title"`) is written.
    fn definition_destination(&mut self, span: Range<usize>) {
        let definition = self.source.get(span.clone()).unwrap_or_default();
        let written = definition
            .find("]:")
            .and_then(|close| destination_at(definition, close + 2));
        if let Some(written) = written {
            let destination = span.start + written.start..span.start + written.end;
            self.parts.link_destinations.push(destination);
        }
    }

    fn span(&self, range: Range<usize>) -> SourceSpan {
        self.index.span(self.source, range)
    }
}

/// Byte range within `text` of the link destination written at or after `from`:
/// `<angle bracketed>` without its brackets, or a bare run that ends at whitespace or at
/// the `)` closing the link. `None` when no destination is written there.
fn destination_at(text: &str, from: usize) -> Option<Range<usize>> {
    let rest = text.get(from..)?;
    let start = from + (rest.len() - rest.trim_start().len());
    let rest = text.get(start..)?;
    if let Some(angled) = rest.strip_prefix('<') {
        let len = angled.find(['>', '\n'])?;
        return angled[len..]
            .starts_with('>')
            .then(|| start + 1..start + 1 + len);
    }
    let (mut depth, mut escaped) = (0_usize, false);
    let end = rest.char_indices().find_map(|(idx, ch)| {
        let ends = match ch {
            _ if escaped => false,
            ')' if depth == 0 => true,
            other => other.is_whitespace(),
        };
        match ch {
            '(' if !escaped => depth += 1,
            ')' if !escaped => depth = depth.saturating_sub(1),
            _ => {}
        }
        escaped = ch == '\\' && !escaped;
        ends.then_some(idx)
    });
    let len = end.unwrap_or(rest.len());
    (len > 0).then(|| start..start + len)
}

/// `true` for an event whose range is a whole block.
const fn is_block(event: &Event<'_>) -> bool {
    match event {
        Event::Rule => true,
        Event::Start(tag) => !matches!(
            tag,
            Tag::Emphasis
                | Tag::Strong
                | Tag::Strikethrough
                | Tag::Superscript
                | Tag::Subscript
                | Tag::Link { .. }
                | Tag::Image { .. }
        ),
        _ => false,
    }
}

const fn level_number(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}
