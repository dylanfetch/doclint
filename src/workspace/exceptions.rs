//! Inline exceptions: `<!-- doclint-disable-next-line RULE -- reason -->` comments.
//!
//! [`extract`] runs once per document, right after the parse. A valid exception is no
//! document content, so it is taken out of what rules read: its bytes become spaces in
//! the source, and the parse forgets the comment. The document is not parsed again,
//! because renderers see the comment and its effect on the block structure around it.

use std::fmt;
use std::num::NonZeroUsize;
use std::ops::Range;

use crate::config::{CompiledPolicy, CustomRule};
use crate::diagnostic::{Finding, Position};
use crate::markdown::ParsedDoc;
use crate::rules::{BuiltinRule, RuleId};

/// Start of every comment this module owns; nothing else may use it.
const PREFIX: &str = "doclint-disable";
/// The one supported directive.
const DIRECTIVE: &str = "doclint-disable-next-line";
const OPEN: &str = "<!--";
const CLOSE: &str = "-->";

/// One comment that starts with `doclint-disable`.
#[derive(Debug, Clone, PartialEq)]
pub struct InlineException {
    /// The comment as written.
    pub text: String,
    /// Start of the comment.
    pub position: Position,
    /// What it excuses, or why it excuses nothing.
    pub excuse: Result<Excuse, Defect>,
    /// Bytes of the comment in the document.
    bytes: Range<usize>,
}

/// One rule excused on one line.
#[derive(Debug, Clone, PartialEq)]
pub struct Excuse {
    /// The excused rule: known, deterministic, not limited to new text, and not `EXC001`.
    pub rule: RuleId,
    /// The next line with content, or `None` when the document ends first.
    pub line: Option<NonZeroUsize>,
}

/// Why a `doclint-disable` comment is no valid exception.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Defect {
    /// Another word than [`DIRECTIVE`].
    UnknownDirective(String),
    /// No rule ID follows the directive.
    MissingRule,
    /// No ` -- ` and reason follow the rule ID.
    MissingReason,
    /// No built-in or configured rule has this ID.
    UnknownRule(String),
    /// A `[[rules.semantic]]` rule, which an ordinary check does not run.
    SemanticRule(String),
    /// A pattern rule with `only_new_text`, which stops reporting a text once it is merged.
    NewTextRule(String),
    /// `EXC001` itself.
    OwnRule,
    /// The comment does not end on the line it starts on.
    SeveralLines,
    /// No `-->` closes the comment.
    Unclosed,
    /// Text follows the comment on its line.
    TrailingText,
    /// The comment follows the last cell of a table row, where renderers drop it.
    AfterTableRow,
    /// The comment is one part of a larger HTML block.
    InsideHtml,
}

impl fmt::Display for Defect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownDirective(word) => {
                write!(f, "`{word}` is unknown; only `{DIRECTIVE}` exists")
            }
            Self::MissingRule => f.write_str("it names no rule ID"),
            Self::MissingReason => f.write_str("` -- ` and a reason must follow its one rule ID"),
            Self::UnknownRule(id) => write!(f, "no rule has the ID `{id}`"),
            Self::SemanticRule(id) => {
                write!(
                    f,
                    "`{id}` is a semantic rule, which no comment can excuse; change the text or the rule"
                )
            }
            Self::NewTextRule(id) => {
                write!(
                    f,
                    "`{id}` checks only new text, so the comment would be left over after the \
                     merge"
                )
            }
            Self::OwnRule => write!(f, "`{}` cannot be excused", BuiltinRule::Exc001),
            Self::SeveralLines => f.write_str("the comment must end on the line it starts on"),
            Self::Unclosed => {
                f.write_str("no `-->` closes the comment, so it hides the text after it")
            }
            Self::AfterTableRow => {
                f.write_str("it follows its table row; write it inside the last cell")
            }
            Self::TrailingText => f.write_str("text follows the comment on its line"),
            Self::InsideHtml => f.write_str("the comment is inside a larger HTML block"),
        }
    }
}

impl InlineException {
    /// `true` when this exception hides `finding`, a finding of the same document.
    pub fn covers(&self, finding: &Finding) -> bool {
        self.excuses(finding.code.as_str(), finding.position)
    }

    fn excuses(&self, rule: &str, position: Position) -> bool {
        let Position::At { line, .. } = position else {
            return false;
        };
        let excuse = self.excuse.as_ref().ok();
        excuse.is_some_and(|excuse| excuse.rule.as_str() == rule && excuse.line == Some(line))
    }
}

/// `true` when one of `exceptions` hides a finding of `rule` at `position`.
pub(super) fn excused(exceptions: &[InlineException], rule: &str, position: Position) -> bool {
    let mut all = exceptions.iter();
    all.any(|exception| exception.excuses(rule, position))
}

/// Bytes of the valid exceptions, in order.
pub(super) fn valid_bytes(exceptions: &[InlineException]) -> impl Iterator<Item = &Range<usize>> {
    let valid = exceptions.iter().filter(|found| found.excuse.is_ok());
    valid.map(|found| &found.bytes)
}

/// `true` when `inner` starts inside `outer`.
fn starts_in(inner: &Range<usize>, outer: &Range<usize>) -> bool {
    outer.contains(&inner.start)
}

/// Finds the exceptions of a parsed document and blanks the valid ones in `source` and
/// `parsed`. Malformed ones stay ordinary comments.
pub(super) fn extract(
    source: &mut String,
    parsed: &mut ParsedDoc,
    policy: &CompiledPolicy,
) -> Vec<InlineException> {
    if !source.contains(PREFIX) {
        return Vec::new();
    }
    let mut found = Vec::new();
    for span in &parsed.raw_html {
        for comment in comments(span.slice(source)) {
            let alone = span.slice(source)[..comment.start].trim().is_empty();
            let bytes = span.bytes.start + comment.start..span.bytes.start + comment.end;
            let text = &source[bytes.clone()];
            if !content(text).starts_with(PREFIX) {
                continue;
            }
            let in_table = parsed.tables.iter().any(|table| starts_in(&bytes, table));
            let place = Place {
                alone,
                in_table,
                after: &source[bytes.end..],
            };
            found.push(InlineException {
                text: text.to_owned(),
                position: parsed.line_index.position(source, bytes.start),
                excuse: parse(text, &place, policy).map(|rule| Excuse { rule, line: None }),
                bytes,
            });
        }
    }
    found.extend(after_table_rows(source, parsed));
    found.sort_by_key(|exception| exception.bytes.start);
    let valid = |found: &&mut InlineException| found.excuse.is_ok();
    for exception in found.iter_mut().filter(valid) {
        let blank = " ".repeat(exception.bytes.len());
        source.replace_range(exception.bytes.clone(), &blank);
    }
    parsed.forget_html(|html| {
        valid_bytes(&found).any(|bytes| bytes.start < html.end && html.start < bytes.end)
    });
    // Once every exception is blank, stacked ones are skipped like empty lines.
    for exception in &mut found {
        if let Ok(excuse) = &mut exception.excuse {
            let start = next_content(source, exception.bytes.end);
            excuse.line = start.map(|start| parsed.line_index.line(start));
        }
    }
    found
}

/// Exceptions in cells beyond the header's last column, which the parser drops: without
/// this they would do nothing and go unreported.
fn after_table_rows(source: &str, parsed: &ParsedDoc) -> Vec<InlineException> {
    // Directly after a `|` it is a comment, not escaped or quoted text of a cell.
    let is_dropped = |bytes: &Range<usize>| {
        let before = source.get(..bytes.start).unwrap_or_default();
        let mut read = parsed.raw_html.iter();
        before.trim_end_matches([' ', '\t']).ends_with('|')
            && !read.any(|span| starts_in(bytes, &span.bytes))
    };
    let tables = parsed.tables.iter();
    tables
        .flat_map(|table| {
            let text = source.get(table.clone()).unwrap_or_default();
            comments(text).map(|found| table.start + found.start..table.start + found.end)
        })
        .filter(|bytes| content(&source[bytes.clone()]).starts_with(PREFIX) && is_dropped(bytes))
        .map(|bytes| InlineException {
            text: source[bytes.clone()].to_owned(),
            position: parsed.line_index.position(source, bytes.start),
            excuse: Err(Defect::AfterTableRow),
            bytes,
        })
        .collect()
}

/// Byte ranges of the comments in `html`; an unclosed one reaches its end.
fn comments(html: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut at = 0;
    std::iter::from_fn(move || {
        let start = at + html.get(at..)?.find(OPEN)?;
        let inner = start + OPEN.len();
        let close = html.get(inner..)?.find(CLOSE);
        at = close.map_or(html.len(), |close| inner + close + CLOSE.len());
        Some(start..at)
    })
}

/// Text between the delimiters of `comment`, trimmed.
fn content(comment: &str) -> &str {
    let inner = comment.strip_prefix(OPEN).unwrap_or(comment);
    inner.strip_suffix(CLOSE).unwrap_or(inner).trim()
}

/// Where a comment is written.
struct Place<'a> {
    /// `false` when other HTML comes before the comment in its raw HTML span.
    alone: bool,
    /// Whether the comment is in a table.
    in_table: bool,
    /// The document after the comment.
    after: &'a str,
}

/// The rule a `comment` excuses.
fn parse(comment: &str, place: &Place<'_>, policy: &CompiledPolicy) -> Result<RuleId, Defect> {
    if !comment.ends_with(CLOSE) {
        return Err(Defect::Unclosed);
    }
    if comment.contains(['\n', '\r']) {
        return Err(Defect::SeveralLines);
    }
    if !place.alone {
        return Err(Defect::InsideHtml);
    }
    // The `|` that closes a table row belongs to the table, not to the text.
    let tail = place.after.split(['\n', '\r']).next().unwrap_or_default();
    let tail = tail.trim();
    if !(tail.is_empty() || place.in_table && tail == "|") {
        return Err(Defect::TrailingText);
    }
    let (directive, rest) = word(content(comment));
    if directive != DIRECTIVE {
        return Err(Defect::UnknownDirective(directive.to_owned()));
    }
    let (id, rest) = word(rest);
    if matches!(id, "" | "--") {
        return Err(Defect::MissingRule);
    }
    let (separator, reason) = word(rest);
    if separator != "--" || reason.is_empty() {
        return Err(Defect::MissingReason);
    }
    match BuiltinRule::from_code(id) {
        Some(BuiltinRule::Exc001) => return Err(Defect::OwnRule),
        Some(rule) => return Ok(rule.into()),
        None => {}
    }
    let mut rules = policy.custom_rules.iter();
    match rules.find(|rule| rule.header().id.as_str() == id) {
        Some(CustomRule::Semantic(_)) => Err(Defect::SemanticRule(id.to_owned())),
        Some(rule) if rule.checks_only_new_text() => Err(Defect::NewTextRule(id.to_owned())),
        Some(rule) => Ok(rule.header().id.clone().into()),
        None => Err(Defect::UnknownRule(id.to_owned())),
    }
}

/// First whitespace-delimited word of `text` and the trimmed rest.
fn word(text: &str) -> (&str, &str) {
    let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    (word, rest.trim_start())
}

/// Offset of the first content on the lines after the one holding byte `from`. Lines of
/// only whitespace and blockquote markers have none.
fn next_content(source: &str, from: usize) -> Option<usize> {
    let rest = source.get(from..)?;
    let line_end = rest.find(['\n', '\r'])?;
    let content = rest[line_end..].find(|c: char| !c.is_whitespace() && c != '>')?;
    Some(from + line_end + content)
}
