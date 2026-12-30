//! `[[rules.pattern]]`: regex bans and requirements over the document body and,
//! on request, its frontmatter, plus the searchable-text model shared with the vocabulary
//! rule.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::ops::Range;

use regex::{Match, Regex};

use super::sentences::{self, KnownSentences};
use super::{Report, excerpt, finding, finding_with_detail};
use crate::config::{PatternExpectation, PatternRule, PatternScope};
use crate::diagnostic::{Evidence, Finding, FindingIdentity, Position};
use crate::markdown::SpanProvenance;
use crate::rules::DocContext;
use crate::workspace::LoadedDoc;

/// Longest quote of a new sentence, in characters.
const MAX_QUOTED: usize = 200;

/// Text a rule does not search.
#[derive(Debug, Clone, Copy)]
pub(super) struct Skip {
    /// Fenced and indented code blocks.
    pub code_blocks: bool,
    /// Inline code spans.
    pub inline_code: bool,
    /// Which addresses are skipped. Link text stays searchable either way.
    pub urls: UrlSkip,
}

/// How much address-like text a rule leaves unsearched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UrlSkip {
    /// Nothing: addresses are searched like any other text.
    None,
    /// Link destinations, wikilink targets, and bare `scheme://` URLs.
    Urls,
    /// Everything [`UrlSkip::Urls`] skips, plus references written without a scheme,
    /// such as `example.com/org/repo`.
    UrlsAndDomainPaths,
}

/// How a block of a [`Part`] is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Syntax {
    Markdown,
    Table,
    /// Code or YAML, where no character is a Markdown marker, except the `>` that each
    /// further line of a code block in this many quotes starts with.
    Literal {
        quotes: usize,
    },
}

/// The body or the frontmatter of one document without its valid inline exceptions, so that
/// adding one never changes what a regex matches on its line.
pub(super) struct Part<'a> {
    doc: &'a LoadedDoc,
    /// Bytes of the part as written in the document.
    range: Range<usize>,
    text: Cow<'a, str>,
    /// What was taken out, relative to the written part: each exception with the spaces
    /// before it, in order.
    gaps: Vec<Range<usize>>,
}

impl<'a> Part<'a> {
    /// The Markdown body.
    pub(super) fn body(doc: &'a LoadedDoc) -> Self {
        Self::new(doc, doc.parsed.body.clone())
    }

    /// The YAML text between the `---` lines, if the document has a closed block.
    pub(super) fn frontmatter(doc: &'a LoadedDoc) -> Option<Self> {
        Some(Self::new(doc, doc.parsed.frontmatter.yaml()?))
    }

    fn new(doc: &'a LoadedDoc, range: Range<usize>) -> Self {
        let start = range.start;
        let written = doc.source.get(range.clone()).unwrap_or_default();
        let gaps: Vec<Range<usize>> = doc
            .blanked()
            .filter(|bytes| range.contains(&bytes.start))
            .map(|bytes| {
                let before = written.get(..bytes.start - start).unwrap_or_default();
                before.trim_end_matches([' ', '\t']).len()..bytes.end - start
            })
            .collect();
        let mut text = Cow::Borrowed(written);
        for gap in gaps.iter().rev() {
            text.to_mut().replace_range(gap.clone(), "");
        }
        Self {
            doc,
            range,
            text,
            gaps,
        }
    }

    /// The text of the part, without its valid inline exceptions.
    pub(super) fn text(&self) -> &str {
        &self.text
    }

    /// Offsets in the text where a block starts or ends, unsorted. Every line of a code
    /// block and of the frontmatter counts as a block of its own.
    pub(super) fn block_edges(&self) -> Vec<usize> {
        let parsed = &self.doc.parsed;
        let in_part = |at: &usize| (self.range.start..=self.range.end).contains(at);
        let line_ends = |range: Range<usize>| {
            let lines = self.doc.source.get(range.clone()).unwrap_or_default();
            let ends = lines.match_indices('\n');
            ends.map(move |(at, _)| range.start + at + 1)
        };
        let mut edges: Vec<usize> = if self.range.start < parsed.body.start {
            line_ends(self.range.clone()).collect()
        } else {
            let code = parsed.code_blocks.iter();
            let code = code.flat_map(|block| line_ends(block.span.bytes.clone()));
            parsed.block_edges.iter().copied().chain(code).collect()
        };
        edges.retain(in_part);
        let edges = edges.into_iter();
        edges
            .map(|edge| self.offset(edge - self.range.start))
            .collect()
    }

    /// Offsets in the text where a heading starts.
    pub(super) fn heading_starts(&self) -> BTreeSet<usize> {
        let headings = self.doc.parsed.headings.iter();
        let starts = headings.filter_map(|heading| {
            let written = heading.span.bytes.start.checked_sub(self.range.start)?;
            Some(self.offset(written))
        });
        // The frontmatter has none, and headings are positioned in the body after it.
        starts.filter(|&start| start < self.text.len()).collect()
    }

    /// How the text at `offset` is written: as Markdown or literally.
    pub(super) fn syntax(&self, offset: usize) -> Syntax {
        let parsed = &self.doc.parsed;
        if self.range.start < parsed.body.start {
            return Syntax::Literal { quotes: 0 };
        }
        let at = self.range.start + self.written(offset);
        let mut code = parsed.code_blocks.iter().map(|block| &block.span.bytes);
        if let Some(code) = code.find(|code| code.contains(&at)) {
            let before = self.doc.source.get(..code.start).unwrap_or_default();
            let line = before.rsplit('\n').next().unwrap_or_default();
            return Syntax::Literal {
                quotes: line.matches('>').count(),
            };
        }
        if parsed.tables.iter().any(|table| table.contains(&at)) {
            Syntax::Table
        } else {
            Syntax::Markdown
        }
    }

    /// Offset in `text` of byte `written` of the written part.
    fn offset(&self, written: usize) -> usize {
        let before = self.gaps.iter().take_while(|gap| gap.start < written);
        written
            - before
                .map(|gap| gap.end.min(written) - gap.start)
                .sum::<usize>()
    }

    /// Offset in the written part of byte `offset` of `text`.
    fn written(&self, offset: usize) -> usize {
        let gaps = self.gaps.iter();
        gaps.fold(offset, |at, gap| {
            at + if gap.start <= at { gap.len() } else { 0 }
        })
    }

    /// Where something was first taken out from inside `range` of `text`.
    fn gap_in(&self, range: &Range<usize>) -> Option<usize> {
        let mut gaps = self.gaps.iter().map(|gap| self.offset(gap.start));
        gaps.find(|&at| range.start < at && at < range.end)
    }
}

/// One part of a document together with the ranges a text rule skips.
///
/// The regex always runs over the whole part, so a skipped span never invents a line
/// start, a line end, or a word boundary next to it.
pub(super) struct SearchText<'a> {
    part: Part<'a>,
    /// Skipped byte ranges of the text of `part`: sorted, merged, and non-empty.
    skipped: Vec<Range<usize>>,
}

impl<'a> SearchText<'a> {
    pub(super) fn new(part: Part<'a>, skip: Skip) -> Self {
        let doc = part.doc;
        let parsed = &doc.parsed;
        let start = part.range.start;
        let written = doc.source.get(part.range.clone()).unwrap_or_default();
        let mut ranges: Vec<Range<usize>> = Vec::new();
        if skip.code_blocks {
            ranges.extend(
                parsed
                    .code_blocks
                    .iter()
                    .map(|code| code.span.bytes.clone()),
            );
        }
        if skip.inline_code {
            ranges.extend(parsed.inline_code.iter().map(|code| code.bytes.clone()));
        }
        if skip.urls != UrlSkip::None {
            ranges.extend(parsed.link_destinations.iter().cloned());
            let in_frontmatter = parsed.frontmatter.wikilinks().iter();
            let in_frontmatter = in_frontmatter
                .filter(|found| found.provenance == SpanProvenance::Exact)
                .map(|found| &found.link);
            let wikilinks = parsed.wikilinks.iter().chain(in_frontmatter);
            let targets = wikilinks.filter_map(|link| {
                let written = link.span.slice(&doc.source);
                let open = written.find("[[")? + 2;
                let close = written.find('|').or_else(|| written.rfind("]]"))?;
                Some(link.span.bytes.start + open..link.span.bytes.start + close)
            });
            ranges.extend(targets);
            let urls = bare_urls(written).map(|url| start + url.start..start + url.end);
            if start < parsed.body.start {
                ranges.extend(urls.filter_map(|url| parsed.frontmatter.within_scalar(url)));
            } else {
                ranges.extend(urls);
            }
        }
        if skip.urls == UrlSkip::UrlsAndDomainPaths {
            let paths = domain_paths(written);
            ranges.extend(paths.map(|path| start + path.start..start + path.end));
        }
        // The parser reports the code and links of the whole document.
        ranges.retain(|range| part.range.contains(&range.start));

        ranges.sort_by_key(|range| range.start);
        let mut skipped: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
        for range in ranges {
            let offset = |at: usize| part.offset(at.saturating_sub(start));
            let range = offset(range.start)..offset(range.end);
            match skipped.last_mut() {
                Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
                _ if range.is_empty() => {}
                _ => skipped.push(range),
            }
        }
        Self { part, skipped }
    }

    /// The searched text.
    pub(super) fn text(&self) -> &str {
        &self.part.text
    }

    /// Matches of `regex` that do not overlap any skipped range, in text order.
    ///
    /// A match that starts inside or crosses into a skipped range is dropped and the
    /// search resumes where that range ends, so excluded code or URLs cannot trigger a
    /// ban or satisfy a requirement. Whitespace on both sides of an inline exception is not
    /// adjacent in the document, so each side is matched on its own.
    pub(super) fn matches<'s>(&'s self, regex: &'s Regex) -> impl Iterator<Item = Match<'s>> + 's {
        let text = self.text();
        let mut at = 0;
        std::iter::from_fn(move || {
            while at <= text.len() {
                let found = regex.find_at(text, at)?;
                let next = self
                    .skipped
                    .partition_point(|range| range.end <= found.start());
                if let Some(range) = self.skipped.get(next).filter(|range| {
                    if found.is_empty() {
                        range.start <= found.start()
                    } else {
                        range.start < found.end()
                    }
                }) {
                    at = range.end;
                    continue;
                }
                // An empty match must still advance, by one whole character.
                let rest = text.get(found.end()..).unwrap_or_default();
                let step = rest.chars().next().map_or(1, char::len_utf8);
                at = found.end() + if found.is_empty() { step } else { 0 };
                if found.as_str().trim().is_empty()
                    && let Some(gap) = self.part.gap_in(&found.range())
                {
                    let before = regex.find_at(text.get(..gap)?, found.start());
                    let before = before.filter(|before| !before.is_empty());
                    at = before.map_or(gap, |before| before.end());
                    if before.is_none() {
                        continue;
                    }
                    return before;
                }
                return Some(found);
            }
            None
        })
    }

    /// Diagnostic position of byte `offset` of the searched text.
    pub(super) fn position(&self, offset: usize) -> Position {
        let doc = self.part.doc;
        let written = self.part.range.start + self.part.written(offset);
        doc.parsed.line_index.position(&doc.source, written)
    }
}

/// Byte ranges of the bare URLs (`scheme://…`) in `text`, without trailing punctuation.
fn bare_urls(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    text.match_indices("://").filter_map(move |(colon, _)| {
        let before = text.get(..colon)?;
        let is_scheme_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-');
        let scheme = before.trim_end_matches(is_scheme_char);
        // A scheme starts with a letter.
        let scheme = before
            .get(scheme.len()..)?
            .trim_start_matches(|c: char| !c.is_ascii_alphabetic());
        if scheme.is_empty() {
            return None;
        }
        let rest = text.get(colon..)?;
        let url = address(rest, |_| false);
        Some(colon - scheme.len()..colon + url.len())
    })
}

/// The address `rest` starts with: everything up to whitespace, a character that cannot
/// be written in a bare address, or one that `also_ends` it, without trailing
/// punctuation.
fn address(rest: &str, also_ends: impl Fn(char) -> bool) -> &str {
    let ends = |c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`') || also_ends(c);
    let address = rest.find(ends).map_or(rest, |end| &rest[..end]);
    address.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '}', '\'', '*', '_'])
}

/// Byte ranges of the references in `text` that are written without a scheme, such as
/// `example.com/org/repo`: a host name, a `/`, and a path, without trailing punctuation.
///
/// The host is two or more dot-separated labels of ASCII letters, digits, and inner
/// hyphens, the last of which is at least two letters. `v1.2/term` and `e.g./term`
/// therefore stay searchable, and so does a name that is itself a path segment
/// (`docs/guide.md/x`). A path ends where a bare URL does, and also at `|` and `]`, so
/// the next table cell and a wikilink alias are not swallowed.
fn domain_paths(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let is_host_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-');
    let mut searched = 0;
    std::iter::from_fn(move || {
        while let Some(found) = text.get(searched..)?.find('/') {
            let slash = searched + found;
            searched = slash + 1;
            let before = text.get(..slash)?;
            let host_start = before.trim_end_matches(is_host_char).len();
            if before.get(..host_start)?.ends_with('/') {
                continue;
            }
            let host = before.get(host_start..)?.trim_start_matches(['.', '-']);
            let path = address(text.get(slash + 1..)?, |c| matches!(c, '|' | ']'));
            if is_host_name(host) && !path.is_empty() {
                searched = slash + 1 + path.len();
                return Some(slash - host.len()..searched);
            }
        }
        None
    })
}

/// `true` for a DNS-style host name whose last label is alphabetic, like a top-level
/// domain: `example.com` and `docs.example.co`, but not `v1.2`, `e.g.`, or `localhost`.
fn is_host_name(host: &str) -> bool {
    let is_label = |label: &str| {
        let hyphenated = label.starts_with('-') || label.ends_with('-');
        !label.is_empty() && !hyphenated
    };
    let Some((_, top_level)) = host.rsplit_once('.') else {
        return false;
    };
    let alphabetic = top_level.len() >= 2 && top_level.bytes().all(|b| b.is_ascii_alphabetic());
    alphabetic && host.split('.').all(is_label)
}

/// Reports every match of a banned pattern, or one finding for a required pattern that
/// matches nowhere in the searched text.
///
/// A rule that checks only new text compares with the sentences `known` from before the
/// change, and reports nothing without them.
pub(super) fn check(
    ctx: &DocContext<'_>,
    rule: &PatternRule,
    known: Option<&KnownSentences>,
    findings: &mut Vec<Finding>,
) {
    let pattern = rule.regex.as_str();
    let skip = Skip {
        code_blocks: rule.exclude_code_blocks,
        inline_code: rule.exclude_inline_code,
        urls: if rule.exclude_urls {
            UrlSkip::Urls
        } else {
            UrlSkip::None
        },
    };
    let frontmatter = match rule.scope {
        PatternScope::Body => None,
        PatternScope::FrontmatterAndBody => Part::frontmatter(ctx.doc),
    };
    for part in frontmatter.into_iter().chain([Part::body(ctx.doc)]) {
        if !rule.regex.is_match(&part.text) {
            continue;
        }
        let text = SearchText::new(part, skip);
        let matches = || text.matches(&rule.regex);
        match rule.expectation {
            // An empty match names no text to remove.
            PatternExpectation::Forbid => {
                for found in matches().filter(|found| !found.is_empty()) {
                    let shown = excerpt(found.as_str());
                    let report = Report {
                        position: text.position(found.start()),
                        identity: FindingIdentity::TextMatch(found.as_str().to_owned()),
                        message: format!("`{shown}` matches the forbidden pattern `{pattern}`"),
                        remedy: format!("remove or rewrite `{shown}`"),
                    };
                    findings.push(finding(&rule.header, ctx.path, report));
                }
            }
            PatternExpectation::ForbidInNewText => {
                if let Some(known) = known {
                    new_sentences(ctx, rule, &text, known, findings);
                }
            }
            PatternExpectation::Require => {
                if matches().next().is_some() {
                    return;
                }
            }
        }
    }
    if rule.expectation == PatternExpectation::Require {
        let report = Report {
            position: Position::Document,
            identity: FindingIdentity::TextMatch(pattern.to_owned()),
            message: format!("nothing in the document matches the required pattern `{pattern}`"),
            remedy: format!("add text that matches `{pattern}`"),
        };
        findings.push(finding(&rule.header, ctx.path, report));
    }
}

/// Reports every sentence of `text` that a match touches and that is not `known`, once
/// each, where the match first touches it.
fn new_sentences(
    ctx: &DocContext<'_>,
    rule: &PatternRule,
    text: &SearchText<'_>,
    known: &KnownSentences,
    findings: &mut Vec<Finding>,
) {
    let sentences = sentences::of(&text.part);
    // Matches come in text order, so a sentence before `next` is settled.
    let mut next = 0;
    for found in text.matches(&rule.regex).filter(|found| !found.is_empty()) {
        next += sentences[next..].partition_point(|sentence| sentence.range.end <= found.start());
        while let Some(sentence) = sentences.get(next) {
            if found.end() <= sentence.range.start {
                break;
            }
            next += 1;
            if known.contains(&sentence.normalized) {
                continue;
            }
            let report = Report {
                position: text.position(found.start().max(sentence.range.start)),
                identity: FindingIdentity::TextMatch(sentence.normalized.clone()),
                message: format!("new text matches the forbidden pattern `{}`", rule.regex),
                remedy: "remove or rewrite the quoted sentence".to_owned(),
            };
            let (matched, at) = sentence.touched(text.text(), &found.range());
            let detail = format!(": \"{}\"", quote_around(&sentence.normalized, &at));
            // A match on whitespace or a line break alone has nothing to show.
            let evidence = (!matched.is_empty()).then_some(Evidence::Matched(matched));
            let header = &rule.header;
            findings.push(finding_with_detail(
                header, ctx.path, report, &detail, evidence,
            ));
        }
    }
}

/// At most [`MAX_QUOTED`] characters of `sentence` with the bytes `found` in the middle, or
/// from the start of `found` when that is longer. `…` marks each side that was cut.
fn quote_around(sentence: &str, found: &Range<usize>) -> String {
    let chars = |range: Range<usize>| sentence.get(range).unwrap_or_default().chars().count();
    let total = chars(0..sentence.len());
    if total <= MAX_QUOTED {
        return sentence.to_owned();
    }
    let around = MAX_QUOTED.saturating_sub(chars(found.clone()));
    let start = chars(0..found.start).saturating_sub(around / 2);
    let start = start.min(total - MAX_QUOTED);
    let quoted: String = sentence.chars().skip(start).take(MAX_QUOTED).collect();
    let before = if start > 0 { "…" } else { "" };
    let after = if start + MAX_QUOTED < total {
        "…"
    } else {
        ""
    };
    format!("{before}{quoted}{after}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_urls_start_at_their_scheme_and_drop_trailing_punctuation() {
        let text = "See https://example.com/a_(b). Or (git+ssh://host/x), 1.http://y and ://z.\n";
        let urls: Vec<&str> = bare_urls(text).map(|range| &text[range]).collect();
        assert_eq!(
            urls,
            ["https://example.com/a_(b", "git+ssh://host/x", "http://y"]
        );
    }

    #[test]
    fn domain_paths_need_a_host_with_a_top_level_domain_and_a_path() {
        let found = |text: &'static str| -> Vec<&'static str> {
            domain_paths(text).map(|range| &text[range]).collect()
        };
        assert_eq!(
            found("See example.com/org/repo, (docs.my-site.io/a_b). Or .example.org/x!\n"),
            [
                "example.com/org/repo",
                "docs.my-site.io/a_b",
                "example.org/x"
            ]
        );
        // A table cell and a wikilink alias end the path; what follows stays searchable.
        assert_eq!(
            found("|example.com/a/b|term| [[example.com/c/d|term]] [example.com/e] term\n"),
            ["example.com/a/b", "example.com/c/d", "example.com/e"]
        );
        // No host: a version, an abbreviation, a one-letter or numeric last label, a
        // single label, a hyphen at a label edge, a path segment, and a missing path.
        for text in [
            "v1.2/term",
            "e.g./term",
            "i.e/term",
            "10.0.0.1/term",
            "localhost/term",
            "bad-.com/term",
            "a..com/term",
            "docs/guide.md/term",
            "example.com/ term",
            "example.com/.",
            "and/or",
        ] {
            assert_eq!(found(text), [""; 0], "`{text}`");
        }
        // A URL with a scheme is a bare URL, not a second span from its host on.
        assert_eq!(found("https://example.com/a/b"), [""; 0]);
    }
}
