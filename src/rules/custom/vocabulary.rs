//! `[[rules.vocabulary]]`: avoided spellings, from inline terms or a Markdown glossary.

use std::io;
use std::ops::Range;

use super::pattern::{SearchText, Skip, UrlSkip};
use super::{Report, finding, prose_lines};
use crate::CheckError;
use crate::config::{ConfigError, VocabEntry, VocabSet, VocabularyRule, VocabularySource};
use crate::diagnostic::{Finding, FindingIdentity, RepoPath};
use crate::rules::DocContext;
use crate::workspace::{LoadedDocs, WorkspaceError};

/// Reports every avoided spelling of `entries` in the searched body.
///
/// Four things are never findings: a term listed in the rule's `skip`, text inside an
/// exact preferred spelling (which covers both a case-only match of the preferred term
/// and a preferred phrase that contains an avoided word), a spelling inside a longer
/// avoided spelling of another entry, and a spelling that is one component of a
/// hyphen-joined identifier such as `tool-5-upgrade`. URLs are never searched, with or
/// without a scheme.
pub(super) fn check(
    ctx: &DocContext<'_>,
    rule: &VocabularyRule,
    vocab: &VocabSet,
    findings: &mut Vec<Finding>,
) {
    // A glossary is where the avoided spellings are written down.
    if matches!(&rule.source, VocabularySource::Glossary(glossary) if glossary == ctx.path) {
        return;
    }
    let body = ctx
        .doc
        .source
        .get(ctx.doc.parsed.body.clone())
        .unwrap_or_default();
    let skipped = |term: &str| !rule.skip.is_empty() && rule.skip.contains(&term.to_lowercase());
    let matched_indices = if let Some(prefilter) = vocab.prefilter() {
        let matches = prefilter.matches(body);
        if !matches.matched_any() {
            return;
        }
        let active: Vec<usize> = matches
            .into_iter()
            .filter(|&idx| !skipped(&vocab.entries[idx].prefer))
            .collect();
        if active.is_empty() {
            return;
        }
        Some(active)
    } else {
        None
    };

    let skip = Skip {
        code_blocks: rule.exclude_code_blocks,
        inline_code: rule.exclude_inline_code,
        urls: UrlSkip::UrlsAndDomainPaths,
    };
    let text = SearchText::new(ctx.doc, skip);
    let body = text.body();
    let mut hits: Vec<(Range<usize>, &VocabEntry)> = Vec::new();
    if let Some(indices) = matched_indices {
        for idx in indices {
            let entry = &vocab.entries[idx];
            let enforced = text
                .matches(&entry.matcher)
                .filter(|found| !skipped(found.as_str()) && !is_slug_part(body, &found.range()));
            hits.extend(enforced.map(|found| (found.range(), entry)));
        }
    } else {
        for entry in vocab.entries.iter().filter(|entry| !skipped(&entry.prefer)) {
            let enforced = text
                .matches(&entry.matcher)
                .filter(|found| !skipped(found.as_str()) && !is_slug_part(body, &found.range()));
            hits.extend(enforced.map(|found| (found.range(), entry)));
        }
    }
    if hits.is_empty() {
        return;
    }

    let preferred: Vec<Range<usize>> = vocab
        .entries
        .iter()
        .flat_map(|entry| body.match_indices(entry.prefer.as_str()))
        .map(|(start, spelling)| start..start + spelling.len())
        .collect();
    let within = |inner: &Range<usize>, outer: &Range<usize>| {
        outer.start <= inner.start && inner.end <= outer.end
    };
    for (range, entry) in &hits {
        let in_longer = |(other, _): &(Range<usize>, &VocabEntry)| {
            other.len() > range.len() && within(range, other)
        };
        if preferred.iter().any(|spelling| within(range, spelling)) || hits.iter().any(in_longer) {
            continue;
        }
        let written = body.get(range.clone()).unwrap_or_default();
        let prefer = &entry.prefer;
        let report = Report {
            position: text.position(range.start),
            identity: FindingIdentity::TextMatch(written.to_owned()),
            message: format!("`{written}` is an avoided spelling of `{prefer}`"),
            remedy: format!("write `{prefer}`"),
        };
        findings.push(finding(&rule.header, ctx.path, report));
    }
}

/// `true` when the text at `range` is joined by an ASCII hyphen, on either side, to
/// another letter, digit, or underscore: one component of an identifier such as
/// `tool-5-upgrade`, not a term of its own. A configured spelling that contains the
/// hyphen (`e-mail`) is matched whole, so its inner hyphen joins nothing.
fn is_slug_part(body: &str, range: &Range<usize>) -> bool {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut before = body.get(..range.start).unwrap_or_default().chars().rev();
    let mut after = body.get(range.end..).unwrap_or_default().chars();
    let joined = |next: &mut dyn Iterator<Item = char>| {
        next.next() == Some('-') && next.next().is_some_and(is_word)
    };
    joined(&mut before) || joined(&mut after)
}

/// Compiles the entries of the loaded glossary at `path`.
///
/// An entry is a `**Term**:` line, optionally a list item, followed on that line or a
/// later one by `_Avoid_:` (or `*Avoid*:`) and comma-separated spellings up to the end of
/// the line. Terms without avoided spellings are definitions only. A glossary that
/// declares no avoided spelling at all, or a malformed one, is an error: the rule
/// would otherwise silently check nothing.
pub(super) fn glossary_entries(path: &RepoPath, docs: &LoadedDocs) -> Result<VocabSet, CheckError> {
    let Some(doc) = docs.get(path) else {
        return Err(CheckError::Workspace(WorkspaceError::Io {
            path: path.as_path().to_path_buf(),
            source: io::Error::new(io::ErrorKind::NotFound, "the glossary was not loaded"),
        }));
    };
    let mut entries = Vec::new();
    let mut term: Option<&str> = None;
    for (range, line) in prose_lines(doc) {
        let line = line.trim();
        let rest = match term_line(line) {
            Some((name, rest)) => {
                term = Some(name);
                rest
            }
            None => line,
        };
        let avoided = rest
            .split_once("_Avoid_:")
            .or_else(|| rest.split_once("*Avoid*:"));
        let (Some(prefer), Some((_, avoided))) = (term, avoided) else {
            continue;
        };
        let avoid: Vec<String> = avoided
            .split(',')
            .map(|term| term.trim().to_owned())
            .collect();
        let line_number = doc.parsed.line_index.line(range.start);
        let context = format!("glossary `{path}` line {line_number} (`{prefer}`)");
        entries.push(VocabEntry::compile(prefer, &avoid, &context)?);
    }
    if entries.is_empty() {
        return Err(CheckError::Config(ConfigError::invalid(
            format!("glossary `{path}`"),
            "found no `**Term**: ... _Avoid_: spelling, ...` entry; add one, or remove the rule that reads this glossary",
        )));
    }
    Ok(VocabSet::new(entries))
}

/// Splits a `**Term**: rest` line, with or without a list marker, into the term and the
/// text after its colon.
fn term_line(line: &str) -> Option<(&str, &str)> {
    let markers = ["- ", "* ", "+ "];
    let item = markers.iter().find_map(|marker| line.strip_prefix(marker));
    let (name, rest) = item
        .unwrap_or(line)
        .trim_start()
        .strip_prefix("**")?
        .split_once("**")?;
    let rest = rest.trim_start().strip_prefix(':')?;
    let name = name.trim();
    (!name.is_empty()).then_some((name, rest))
}
