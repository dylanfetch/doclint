//! `[[rules.pattern]]`: regex bans and requirements over the document body, plus the
//! searchable-text model shared with the vocabulary rule.

use std::ops::Range;

use regex::{Match, Regex};

use super::{Report, excerpt, finding};
use crate::config::{PatternExpectation, PatternRule};
use crate::diagnostic::{Finding, FindingIdentity, Position};
use crate::rules::DocContext;
use crate::workspace::LoadedDoc;

/// Parts of a document body a text rule does not search.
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

/// The body of one document together with the ranges a text rule skips.
///
/// The regex always runs over the original body, so a skipped span never invents a
/// line start, a line end, or a word boundary next to it.
pub(super) struct SearchText<'a> {
    doc: &'a LoadedDoc,
    body: &'a str,
    /// Skipped byte ranges relative to `body`: sorted, merged, and non-empty.
    skipped: Vec<Range<usize>>,
}

impl<'a> SearchText<'a> {
    pub(super) fn new(doc: &'a LoadedDoc, skip: Skip) -> Self {
        let parsed = &doc.parsed;
        let body_start = parsed.body.start;
        let body = doc.source.get(parsed.body.clone()).unwrap_or_default();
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
            let targets = parsed.wikilinks.iter().filter_map(|link| {
                let written = link.span.slice(&doc.source);
                let open = written.find("[[")? + 2;
                let close = written.find('|').or_else(|| written.rfind("]]"))?;
                Some(link.span.bytes.start + open..link.span.bytes.start + close)
            });
            ranges.extend(targets);
            ranges.extend(bare_urls(body).map(|url| body_start + url.start..body_start + url.end));
        }
        if skip.urls == UrlSkip::UrlsAndDomainPaths {
            let paths = domain_paths(body);
            ranges.extend(paths.map(|path| body_start + path.start..body_start + path.end));
        }

        ranges.sort_by_key(|range| range.start);
        let mut skipped: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
        for range in ranges {
            let range =
                range.start.saturating_sub(body_start)..range.end.saturating_sub(body_start);
            match skipped.last_mut() {
                Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
                _ if range.is_empty() => {}
                _ => skipped.push(range),
            }
        }
        Self { doc, body, skipped }
    }

    /// The searched body.
    pub(super) const fn body(&self) -> &'a str {
        self.body
    }

    /// Matches of `regex` that do not overlap any skipped range, in body order.
    ///
    /// A match that starts inside or crosses into a skipped range is dropped and the
    /// search resumes where that range ends, so excluded code or URLs cannot trigger a
    /// ban or satisfy a requirement. So is a match of only the spaces that replace an inline
    /// exception.
    pub(super) fn matches<'s>(&'s self, regex: &'s Regex) -> impl Iterator<Item = Match<'a>> + 's {
        let mut at = 0;
        std::iter::from_fn(move || {
            while at <= self.body.len() {
                let found = regex.find_at(self.body, at)?;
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
                let rest = self.body.get(found.end()..).unwrap_or_default();
                let step = rest.chars().next().map_or(1, char::len_utf8);
                at = found.end() + if found.is_empty() { step } else { 0 };
                // The spaces that replace an exception are not written in the document.
                let body_start = self.doc.parsed.body.start;
                let bytes = body_start + found.start()..body_start + found.end();
                if found.as_str().trim().is_empty() && self.doc.overlaps_exception(&bytes) {
                    continue;
                }
                return Some(found);
            }
            None
        })
    }

    /// Diagnostic position of byte `offset` of the body.
    pub(super) fn position(&self, offset: usize) -> Position {
        let parsed = &self.doc.parsed;
        parsed
            .line_index
            .position(&self.doc.source, parsed.body.start + offset)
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
/// matches nowhere in the searched body.
pub(super) fn check(ctx: &DocContext<'_>, rule: &PatternRule, findings: &mut Vec<Finding>) {
    let body = ctx
        .doc
        .source
        .get(ctx.doc.parsed.body.clone())
        .unwrap_or_default();
    let pattern = rule.regex.as_str();
    let missing_required = || {
        finding(
            &rule.header,
            ctx.path,
            Report {
                position: Position::Document,
                identity: FindingIdentity::TextMatch(pattern.to_owned()),
                message: format!(
                    "nothing in the document matches the required pattern `{pattern}`"
                ),
                remedy: format!("add text that matches `{pattern}`"),
            },
        )
    };
    if !rule.regex.is_match(body) {
        if rule.expectation == PatternExpectation::Require {
            findings.push(missing_required());
        }
        return;
    }

    let skip = Skip {
        code_blocks: rule.exclude_code_blocks,
        inline_code: rule.exclude_inline_code,
        urls: if rule.exclude_urls {
            UrlSkip::Urls
        } else {
            UrlSkip::None
        },
    };
    let text = SearchText::new(ctx.doc, skip);
    let mut matches = text.matches(&rule.regex);
    match rule.expectation {
        // An empty match names no text to remove.
        PatternExpectation::Forbid => {
            for found in matches.filter(|found| !found.is_empty()) {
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
        PatternExpectation::Require => {
            if matches.next().is_none() {
                findings.push(missing_required());
            }
        }
    }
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
