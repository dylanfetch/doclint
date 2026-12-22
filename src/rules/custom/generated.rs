//! `[[rules.generated]]`: a marker-bounded generated section is present, non-empty, and
//! links every source file.

use std::collections::BTreeSet;
use std::ops::Range;

use super::{Report, finding, prose_lines, relative_link, source_files};
use crate::config::GeneratedRule;
use crate::diagnostic::{Finding, FindingIdentity, Position, RepoPath};
use crate::rules::DocContext;
use crate::workspace::{LoadedDoc, WorkspaceError};

/// Where the generated section of a document is, or why it has none.
enum Section {
    /// No start marker line.
    Absent,
    /// A start marker line at this offset with no end marker line after it; `reversed`
    /// when an end marker line comes before it instead.
    Unclosed { marker: usize, reversed: bool },
    /// Start marker line at `marker`, with the section text in `inner`.
    Found { marker: usize, inner: Range<usize> },
}

/// Finds the first start marker line and the first end marker line after it. A marker
/// is a whole line outside code blocks, so a fenced example of the markers is no section.
fn locate(doc: &LoadedDoc, rule: &GeneratedRule) -> Section {
    let (start_marker, end_marker) = (rule.start_marker.trim(), rule.end_marker.trim());
    let mut opened: Option<Range<usize>> = None;
    let mut reversed = false;
    for (line, text) in prose_lines(doc) {
        let text = text.trim();
        match &opened {
            None if text == start_marker => opened = Some(line),
            None if text == end_marker => reversed = true,
            Some(start) if text == end_marker => {
                return Section::Found {
                    marker: start.start,
                    inner: start.end..line.start,
                };
            }
            _ => {}
        }
    }
    opened.map_or(Section::Absent, |start| Section::Unclosed {
        marker: start.start,
        reversed,
    })
}

/// Reports a missing, unclosed, or empty generated section, or else every `source_glob`
/// file the section does not link.
///
/// A link belongs to the section when its whole stored byte span lies between the
/// markers, so the document is not parsed again and a reference definition may sit
/// anywhere.
///
/// Fails when a link `source_glob` matches cannot be examined.
pub(super) fn check(
    ctx: &DocContext<'_>,
    rule: &GeneratedRule,
    findings: &mut Vec<Finding>,
) -> Result<(), WorkspaceError> {
    let (doc, start, end) = (ctx.doc, rule.start_marker.trim(), rule.end_marker.trim());
    let at = |offset: usize| doc.parsed.line_index.position(&doc.source, offset);
    let mut report =
        |position: Position, item: Option<&RepoPath>, message: String, remedy: String| {
            let identity = FindingIdentity::GeneratedBlock {
                marker: start.to_owned(),
                item: item.map(|item| item.as_str().to_owned()),
            };
            let report = Report {
                position,
                identity,
                message,
                remedy,
            };
            findings.push(finding(&rule.header, ctx.path, report));
        };

    let (marker, inner) = match locate(doc, rule) {
        Section::Found { marker, inner } => (marker, inner),
        Section::Absent => {
            let message = format!("generated section is missing: no `{start}` line");
            let remedy = format!(
                "add a `{start}` line and a `{end}` line, and generate the section between them"
            );
            report(Position::Document, None, message, remedy);
            return Ok(());
        }
        Section::Unclosed {
            marker,
            reversed: true,
        } => {
            let message =
                format!("generated section is never closed: `{end}` comes before `{start}`");
            let remedy = format!("put the `{end}` line after the `{start}` line");
            report(at(marker), None, message, remedy);
            return Ok(());
        }
        Section::Unclosed { marker, .. } => {
            let message =
                format!("generated section is never closed: no `{end}` line follows `{start}`");
            let remedy = format!("add a `{end}` line where the generated section ends");
            report(at(marker), None, message, remedy);
            return Ok(());
        }
    };
    let text = doc.source.get(inner.clone()).unwrap_or_default();
    if text.trim().is_empty() {
        let message = format!("generated section between `{start}` and `{end}` is empty");
        let remedy = "regenerate the section".to_owned();
        report(at(marker), None, message, remedy);
        return Ok(());
    }
    let Some(sources) = &rule.sources else {
        return Ok(());
    };
    let inside = ctx.doc.links.iter().filter(|link| {
        let bytes = link.bytes();
        inner.start <= bytes.start && bytes.end <= inner.end
    });
    let linked: BTreeSet<&RepoPath> = inside
        .filter_map(|link| link.outcome.target_file())
        .collect();
    for source in source_files(ctx.index, |file| sources.is_match(file), ctx.path)? {
        if !linked.contains(source) {
            let message = format!("generated section does not link `{source}`");
            let link = relative_link(ctx.path, source);
            let remedy = format!("regenerate the section, or add a link to `{link}` inside it");
            report(at(marker), Some(source), message, remedy);
        }
    }
    Ok(())
}
