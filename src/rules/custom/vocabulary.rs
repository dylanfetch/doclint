//! `[[rules.vocabulary]]`: avoided spellings, from inline terms or a Markdown glossary.

use std::io;
use std::ops::Range;

use super::pattern::{SearchText, Skip};
use super::{Report, finding, prose_lines};
use crate::CheckError;
use crate::config::{ConfigError, VocabEntry, VocabularyRule, VocabularySource};
use crate::diagnostic::{Finding, FindingIdentity, RepoPath};
use crate::rules::DocContext;
use crate::workspace::{LoadedDocs, WorkspaceError};

/// Reports every avoided spelling of `entries` in the searched body.
///
/// Three things are never findings: a term listed in the rule's `skip`, text inside an
/// exact preferred spelling (which covers both a case-only match of the preferred term
/// and a preferred phrase that contains an avoided word), and a spelling inside a longer
/// avoided spelling of another entry.
pub(super) fn check(
    ctx: &DocContext<'_>,
    rule: &VocabularyRule,
    entries: &[VocabEntry],
    findings: &mut Vec<Finding>,
) {
    // A glossary is where the avoided spellings are written down.
    if matches!(&rule.source, VocabularySource::Glossary(glossary) if glossary == ctx.path) {
        return;
    }
    let skip = Skip {
        code_blocks: rule.exclude_code_blocks,
        inline_code: rule.exclude_inline_code,
        urls: true,
    };
    let text = SearchText::new(ctx.doc, skip);
    let skipped = |term: &str| rule.skip.contains(&term.to_lowercase());
    let mut hits: Vec<(Range<usize>, &VocabEntry)> = Vec::new();
    for entry in entries.iter().filter(|entry| !skipped(&entry.prefer)) {
        let matches = text.matches(&entry.matcher);
        let enforced = matches.filter(|found| !skipped(found.as_str()));
        hits.extend(enforced.map(|found| (found.range(), entry)));
    }
    if hits.is_empty() {
        return;
    }

    let body = text.body();
    let preferred: Vec<Range<usize>> = entries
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

/// Compiles the entries of the loaded glossary at `path`.
///
/// An entry is a `**Term**:` line, optionally a list item, followed on that line or a
/// later one by `_Avoid_:` (or `*Avoid*:`) and comma-separated spellings up to the end of
/// the line. Terms without avoided spellings are definitions only. A glossary that
/// declares no avoided spelling at all, or a malformed one, is an error: the rule
/// would otherwise silently check nothing.
pub(super) fn glossary_entries(
    path: &RepoPath,
    docs: &LoadedDocs,
) -> Result<Vec<VocabEntry>, CheckError> {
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
    Ok(entries)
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
