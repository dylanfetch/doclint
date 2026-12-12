//! Paragraph and list-item claim units for the Tier 3 `claim_citation` mode.

use std::ops::Range;

use super::line_index::{LineIndex, SourceSpan, trim_range_end};

/// Block construct a [`ClaimUnit`] was cut from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClaimUnitKind {
    /// Paragraph outside any list item.
    Paragraph,
    /// One list item, tight or loose, without its nested lists.
    ListItem,
}

/// One paragraph or bullet whose text is judged as a single claim.
///
/// Every piece of body prose belongs to at most one unit: a loose item's
/// paragraphs are part of the item unit, and nested items form their own units
/// instead of being repeated inside their parent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimUnit {
    /// Source construct.
    pub kind: ClaimUnitKind,
    /// Source extent with start and end lines; list items include their marker.
    pub span: SourceSpan,
}

/// List item currently open in the event walk.
#[derive(Debug)]
struct OpenItem {
    start: usize,
    /// Start of the first nested list, where the item's own text ends.
    own_end: Option<usize>,
    has_prose: bool,
}

/// Collects claim units from block start/end events in document order.
#[derive(Debug, Default)]
pub(super) struct ClaimTracker {
    open_items: Vec<OpenItem>,
    units: Vec<(ClaimUnitKind, Range<usize>)>,
}

impl ClaimTracker {
    /// Records a paragraph unless an enclosing list item already covers it.
    pub fn paragraph(&mut self, range: Range<usize>) {
        let covered_by_item = self
            .open_items
            .last()
            .is_some_and(|item| item.own_end.is_none());
        if !covered_by_item {
            self.units.push((ClaimUnitKind::Paragraph, range));
        }
    }

    /// Opens a list; the innermost open item's own text ends where it starts.
    pub fn start_list(&mut self, start: usize) {
        if let Some(item) = self.open_items.last_mut() {
            item.own_end.get_or_insert(start);
        }
    }

    /// Opens a list item starting at its marker.
    pub fn start_item(&mut self, start: usize) {
        self.open_items.push(OpenItem {
            start,
            own_end: None,
            has_prose: false,
        });
    }

    /// Tight items may contain text without a paragraph start event.
    pub fn text(&mut self, text: &str) {
        if let Some(item) = self.open_items.last_mut()
            && item.own_end.is_none()
            && text.contains(char::is_alphanumeric)
        {
            item.has_prose = true;
        }
    }

    /// Closes the innermost item, emitting its own text as one unit.
    pub fn end_item(&mut self, end: usize) {
        if let Some(item) = self.open_items.pop().filter(|item| item.has_prose) {
            let range = item.start..item.own_end.unwrap_or(end);
            self.units.push((ClaimUnitKind::ListItem, range));
        }
    }

    /// Resolves collected ranges into document-ordered units, dropping ones without prose.
    pub fn finish(mut self, source: &str, index: &LineIndex) -> Vec<ClaimUnit> {
        self.units.sort_by_key(|(_, range)| range.start);
        self.units
            .into_iter()
            .map(|(kind, range)| (kind, trim_range_end(source, range)))
            .filter(|(kind, range)| {
                *kind == ClaimUnitKind::ListItem
                    || source
                        .get(range.clone())
                        .is_some_and(|text| text.contains(char::is_alphanumeric))
            })
            .map(|(kind, range)| ClaimUnit {
                kind,
                span: index.span(source, range),
            })
            .collect()
    }
}
