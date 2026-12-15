//! Prepare one Markdown view of the body. Probes only classify candidate
//! delimiters. The final parser still owns every fact and reference definition.

use std::borrow::Cow;
use std::ops::Range;

use pulldown_cmark::{Event, Options, Parser, Tag};

use super::{MarkdownOptions, anchors};

pub(super) struct Input<'a> {
    pub text: Cow<'a, str>,
    shifts: Vec<Shift>,
}

/// From this parser offset on, resume copying at `source`. Synthetic bytes
/// immediately before it map to that same boundary.
struct Shift {
    parser: usize,
    source: usize,
}

impl<'a> Input<'a> {
    pub fn new(body: &'a str, policy: MarkdownOptions, options: Options) -> Self {
        let original = Self {
            text: Cow::Borrowed(body),
            shifts: Vec::new(),
        };
        if !(policy.jsx_components && body.contains("</")
            || policy.admonition_tabs
                && ["!!!", "???", "==="]
                    .iter()
                    .any(|marker| body.contains(marker)))
        {
            return original;
        }
        let mut lines: Vec<_> = body
            .split_inclusive('\n')
            .map(|raw| Line::new(raw, policy))
            .collect();
        if !lines
            .iter()
            .any(|line| matches!(line.marker, Marker::Admonition | Marker::Open(_)))
        {
            return original;
        }
        expose(&mut lines, options);
        let mut view = Self {
            text: Cow::Owned(String::with_capacity(body.len())),
            shifts: Vec::new(),
        };
        let mut source = 0;
        let mut depth = 0;
        for line in lines {
            let text = view.text.to_mut();
            if depth > line.depth {
                // Stop lazy paragraph continuation at a dedent, retaining outer quotes.
                for _ in 0..line.depth {
                    text.push_str("  > ");
                }
                text.push('\n');
                view.shifts.push(Shift {
                    parser: text.len(),
                    source,
                });
            }
            let before = text.len();
            depth = line.depth;
            for _ in 0..depth {
                text.push_str("  > ");
            }
            let removed = line.raw.len() - line.rest.len();
            let prefix = text.len() - before;
            if prefix != removed {
                view.shifts.push(Shift {
                    parser: text.len(),
                    source: source + removed,
                });
            }
            if line.mask {
                let tag = line.rest.trim_end_matches(['\r', '\n']);
                text.extend(std::iter::repeat_n(' ', tag.len()));
                text.push_str(&line.rest[tag.len()..]);
            } else {
                text.push_str(line.rest);
            }
            source += line.raw.len();
        }
        view
    }

    /// At a deletion boundary an event ending here stops before the removed
    /// spaces, while one starting here points at the first surviving byte.
    fn offset(&self, position: usize, is_end: bool) -> usize {
        let index = self.shifts.partition_point(|shift| {
            shift.parser < position || (!is_end && shift.parser == position)
        });
        let offset = self.shifts[..index]
            .last()
            .map_or(position, |shift| shift.source + (position - shift.parser));
        // Inserted separators and empty-line prefixes consume no source bytes.
        self.shifts
            .get(index)
            .map_or(offset, |next| offset.min(next.source))
    }

    pub fn document_range(&self, range: Range<usize>, start: usize) -> Range<usize> {
        let from = self.offset(range.start, false);
        let to = self.offset(range.end, !range.is_empty());
        start + from..start + to
    }
}

struct Line<'a> {
    raw: &'a str,
    rest: &'a str,
    marker: Marker<'a>,
    depth: usize,
    mask: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Marker<'a> {
    None,
    Admonition,
    Open(&'a str),
    Close(&'a str),
}

impl<'a> Line<'a> {
    fn new(raw: &'a str, policy: MarkdownOptions) -> Self {
        let trimmed = raw.trim();
        let marker = if policy.admonition_tabs && admonition(trimmed) {
            Marker::Admonition
        } else if policy.jsx_components {
            component(trimmed).unwrap_or(Marker::None)
        } else {
            Marker::None
        };
        Self {
            raw,
            rest: raw,
            marker,
            depth: 0,
            mask: false,
        }
    }

    fn indent(&self) -> usize {
        self.rest.len() - self.rest.trim_start_matches(' ').len()
    }

    fn blank(&self) -> bool {
        self.rest.trim().is_empty()
    }
}

fn admonition(line: &str) -> bool {
    let Some((prefix, tail)) = line.split_once([' ', '\t']) else {
        return false;
    };
    let tail = tail.trim_start();
    if prefix == "===" {
        return matches!(tail.chars().next(), Some(quote @ ('\'' | '"'))
            if tail.len() > 2 && tail[1..].find(quote) == Some(tail.len() - 2));
    }
    matches!(prefix, "!!!" | "???" | "???+")
        && tail.split_whitespace().next().is_some_and(|kind| {
            kind.starts_with(|ch: char| ch.is_ascii_alphabetic())
                && kind
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
        })
}

fn component(line: &str) -> Option<Marker<'_>> {
    let after = line.strip_prefix('<')?;
    let (name, closing) = if let Some(close) = after.strip_prefix('/') {
        (close.strip_suffix('>')?.trim_end(), true)
    } else {
        let tag = anchors::opening_tag(after)?;
        if tag.len != after.len() || line.ends_with("/>") {
            return None;
        }
        (tag.name, false)
    };
    if !name.starts_with(|ch: char| ch.is_ascii_uppercase())
        || !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
        || native_html(name)
    {
        return None;
    }
    Some(if closing {
        Marker::Close(name)
    } else {
        Marker::Open(name)
    })
}

/// Preserve uppercase HTML spellings while allowing `PascalCase` components
/// such as `Aside`, `Details`, and `Table`.
fn native_html(name: &str) -> bool {
    const ELEMENTS: &str = "A ABBR ADDRESS AREA ARTICLE ASIDE AUDIO B BASE BDI BDO BLOCKQUOTE BODY BR BUTTON \
        CANVAS CAPTION CITE CODE COL COLGROUP DATA DATALIST DD DEL DETAILS DFN DIALOG DIV DL DT EM EMBED \
        FIELDSET FIGCAPTION FIGURE FOOTER FORM H1 H2 H3 H4 H5 H6 HEAD HEADER HGROUP HR HTML I IFRAME IMG \
        INPUT INS KBD LABEL LEGEND LI LINK MAIN MAP MARK MATH MENU META METER NAV NOSCRIPT OBJECT OL OPTGROUP \
        OPTION OUTPUT P PICTURE PRE PROGRESS Q RP RT RUBY S SAMP SCRIPT SEARCH SECTION SELECT SLOT SMALL \
        SOURCE SPAN STRONG STYLE SUB SUMMARY SUP SVG TABLE TBODY TD TEMPLATE TEXTAREA TFOOT TH THEAD TIME \
        TITLE TR TRACK U UL VAR VIDEO WBR";
    !name.bytes().any(|byte| byte.is_ascii_lowercase())
        && ELEMENTS
            .split_ascii_whitespace()
            .any(|element| element == name)
}

/// Expose outer containers first. A new probe in each child context keeps
/// relative indentation, fences, comments and ordinary HTML authoritative.
fn expose(lines: &mut [Line<'_>], options: Options) {
    let mut pending = Vec::new();
    pending.push(0..lines.len());
    while let Some(scope) = pending.pop() {
        let base = scope.start;
        let lines = &mut lines[scope];
        if !lines
            .iter()
            .any(|line| matches!(line.marker, Marker::Admonition | Marker::Open(_)))
        {
            continue;
        }
        let protected = protected_lines(lines, 0, options);
        let mut i = 0;
        while i < lines.len() {
            let line = &lines[i];
            if protected[i] || line.indent() >= 4 {
                i += 1;
                continue;
            }
            match line.marker {
                Marker::Admonition => {
                    let indent = line.indent() + 4;
                    let children = &lines[i + 1..];
                    let count = children
                        .iter()
                        .take_while(|child| child.blank() || child.indent() >= indent)
                        .count();
                    let Some(last) = children[..count].iter().rposition(|child| !child.blank())
                    else {
                        i += 1;
                        continue;
                    };
                    let end = i + 2 + last;
                    for child in &mut lines[i + 1..end] {
                        child.rest = &child.rest[child.indent().min(4)..];
                        child.depth += 1;
                    }
                    pending.push(base + i + 1..base + end);
                    i = end;
                }
                Marker::Open(name) => {
                    let Some((length, indent)) =
                        component_body(&lines[i..], &protected[i..], name, options)
                    else {
                        i += 1;
                        continue;
                    };
                    let end = i + length;
                    lines[i].mask = true;
                    lines[end].mask = true;
                    for child in &mut lines[i + 1..end] {
                        if !child.blank() {
                            child.rest = &child.rest[indent..];
                        }
                    }
                    pending.push(base + i + 1..base + end);
                    i = end + 1;
                }
                Marker::None | Marker::Close(_) => i += 1,
            }
        }
    }
}

/// Try matching ends in order. A candidate inside child code or a comment
/// cannot close a wrapper. Only commit edits after the names balance.
fn component_body(
    lines: &[Line<'_>],
    protected: &[bool],
    name: &str,
    options: Options,
) -> Option<(usize, usize)> {
    let base = lines[0].indent();
    let mut shared = usize::MAX;
    for (end, line) in lines.iter().enumerate().skip(1) {
        if line.marker == Marker::Close(name) {
            if shared == usize::MAX || shared <= base {
                // No indentation to remove. The current scope already has the
                // right code and HTML boundaries, even for nested namesakes.
                return balanced_end(&lines[1..], &protected[1..], name).map(|end| (end, 0));
            }
            let indent = shared - base;
            let children = &lines[1..=end];
            let hidden = protected_lines(children, indent, options);
            if balanced_end(children, &hidden, name) == Some(end) {
                return Some((end, indent));
            }
        }
        if !line.blank() {
            shared = shared.min(line.indent());
        }
    }
    None
}

/// Number of child lines through the matching close, if the names balance.
fn balanced_end(children: &[Line<'_>], protected: &[bool], name: &str) -> Option<usize> {
    let mut stack = vec![name];
    for (i, (child, &hidden)) in children.iter().zip(protected).enumerate() {
        if hidden {
            continue;
        }
        match child.marker {
            Marker::Open(inner) => stack.push(inner),
            Marker::Close(inner) => {
                if stack.pop() != Some(inner) {
                    return None;
                }
                if stack.is_empty() {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// A standalone component would otherwise start a `CommonMark` HTML block
/// extending arbitrarily far beyond its closing tag. Use neutral block markers
/// for these probes, preserving indentation and all code/comment delimiters.
fn protected_lines(lines: &[Line<'_>], dedent: usize, options: Options) -> Vec<bool> {
    let mut probe = String::new();
    let mut markers = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let indent = line.indent().saturating_sub(dedent);
        if line.marker != Marker::None {
            markers.push((probe.len() + indent, i));
        }
        if matches!(line.marker, Marker::Open(_) | Marker::Close(_)) {
            probe.extend(std::iter::repeat_n(' ', indent));
            // A closing line also ends a preceding ordinary HTML block, just
            // as the masked wrapper will in the final view. Keep an indented
            // marker visible to the parser so it can still be classified as code.
            if indent >= 4 || matches!(line.marker, Marker::Open(_)) {
                probe.push('#');
            }
            probe.push('\n');
        } else {
            probe.push_str(&line.rest[dedent.min(line.indent())..]);
        }
    }
    let mut protected = vec![false; lines.len()];
    for (event, span) in Parser::new_ext(&probe, options).into_offset_iter() {
        if !matches!(
            event,
            Event::Start(Tag::CodeBlock(_) | Tag::HtmlBlock)
                | Event::Code(_)
                | Event::InlineHtml(_)
        ) {
            continue;
        }
        let first = markers.partition_point(|&(offset, _)| offset < span.start);
        for &(offset, index) in &markers[first..] {
            if offset >= span.end {
                break;
            }
            protected[index] = true;
        }
    }
    protected
}
