//! Custom rule engine: runs the deterministic `[[rules.*]]` families of `doclint check`.
//!
//! [`check`] prepares what active rules share across documents (compiled glossaries and
//! the inbound-link map), runs every applicable document rule on every lint target in
//! parallel, settles the batched path references, and runs each registry rule once on
//! every selected index. A finding lands on a lint target, or on a selected index of a
//! registry rule. `[[rules.semantic]]` rules are skipped: Tier 3 evaluates them in
//! `crate::semantic`.

use std::collections::BTreeMap;

use std::ops::Range;

use super::{DocContext, RuleId};
use crate::CheckError;
use crate::config::{
    CompiledPolicy, CustomRule, RuleHeader, VocabSet, VocabularyRule, VocabularySource,
};
use crate::diagnostic::{Evidence, Finding, FindingIdentity, Position, RepoPath};
use crate::workspace::{BaseTexts, LoadedDoc, LoadedDocs, PathIndex, Selection, WorkspaceError};
use sentences::KnownSentences;

mod facts;
mod generated;
pub(crate) mod path_refs;
mod pattern;
mod registry;
mod sentences;
mod vocabulary;

/// Findings of one document, and its path references, which are settled in one batch.
type DocResult<'a> = (Vec<Finding>, path_refs::Gathered<'a>);

/// Runs every applicable custom rule over the loaded targets, and every registry rule
/// on each loaded index `selection` selected for it. Returns the findings unsorted, and
/// how many more a `path_refs` rule would report without its `ignore_paths`.
///
/// A registry rule is no document rule: the selection decides where it runs, so an
/// index is checked once even when it is no lint target. An index that is no target
/// receives the findings of the registry rules it is selected for and of nothing else.
///
/// Pattern rules limited to new text compare with `base` and report nothing without it.
///
/// Fails when a glossary an active rule reads is invalid, when a registry glob matches
/// nothing (see [`registry::require_matches`]), when Git or the disk cannot say whether
/// a referenced path or a source exists, or when a selected index was not loaded.
pub(crate) fn check(
    policy: &CompiledPolicy,
    selection: &Selection,
    index: &PathIndex,
    docs: &LoadedDocs,
    base: Option<&BaseTexts>,
) -> Result<(Vec<Finding>, usize), CheckError> {
    if policy.custom_rules.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let targets: Vec<(&RepoPath, &LoadedDoc)> = docs.targets().collect();
    let mut shared = Shared::prepare(policy, docs, &targets)?;
    shared.known = base.map(|base| known_sentences(policy, index, base));
    let per_doc: Vec<Result<DocResult<'_>, WorkspaceError>> =
        index.map_ordered(&targets, |&target| {
            let ctx = DocContext::new(policy, index, docs, target);
            let (mut findings, mut gathered) = (Vec::new(), path_refs::Gathered::default());
            let rules = policy.custom_rules.iter();
            for rule in rules.filter(|rule| ctx.policy.custom_applies(rule)) {
                match rule {
                    CustomRule::Pattern(rule) => {
                        pattern::check(&ctx, rule, shared.known.as_ref(), &mut findings);
                    }
                    CustomRule::Vocabulary(rule) => {
                        if let Some(vocab) = shared.vocab(rule) {
                            vocabulary::check(&ctx, rule, vocab, &mut findings);
                        }
                    }
                    CustomRule::PathRefs(rule) => {
                        path_refs::collect(&ctx, rule, &mut gathered, &mut findings);
                    }
                    CustomRule::Generated(rule) => generated::check(&ctx, rule, &mut findings)?,
                    CustomRule::Facts(rule) => {
                        facts::check(&ctx, rule, &shared.inbound, &mut findings);
                    }
                    CustomRule::Registry(_) | CustomRule::Semantic(_) => {}
                }
            }
            Ok((findings, gathered))
        });

    let (mut findings, mut gathered) = (Vec::new(), path_refs::Gathered::default());
    for checked in per_doc {
        let (doc_findings, doc_gathered) = checked?;
        findings.extend(doc_findings);
        gathered.append(doc_gathered);
    }
    let exempted_paths = path_refs::settle(policy, index, &gathered, &mut findings)?;

    for custom in &policy.custom_rules {
        let CustomRule::Registry(rule) = custom else {
            continue;
        };
        if policy.custom_can_run(custom) {
            registry::require_matches(rule, index)?;
        }
        let selected = selection.registries.get(&rule.header.id);
        for path in selected.into_iter().flatten() {
            let Some(doc) = docs.get(path) else {
                return Err(WorkspaceError::MissingText(path.clone()).into());
            };
            let ctx = DocContext::new(policy, index, docs, (path, doc));
            registry::check(&ctx, rule, &mut findings)?;
        }
    }
    Ok((findings, exempted_paths))
}

/// What active rules share across documents, prepared once per run.
struct Shared<'a> {
    /// Compiled vocabulary sets of every glossary an active vocabulary rule reads.
    glossaries: BTreeMap<&'a RepoPath, VocabSet>,
    /// Loaded documents that link to each document; empty unless an active facts rule
    /// checks inbound links.
    inbound: facts::Inbound<'a>,
    /// Sentences from before the change, when a rule limited to new text runs.
    known: Option<KnownSentences>,
}

/// Every sentence of the documents in `base`.
fn known_sentences(policy: &CompiledPolicy, index: &PathIndex, base: &BaseTexts) -> KnownSentences {
    let texts: Vec<(&RepoPath, &String)> = base.iter().collect();
    let per_doc = index.map_ordered(&texts, |&(path, text)| {
        let mut known = KnownSentences::new();
        sentences::collect(&LoadedDoc::unlinked(path, text.clone(), policy), &mut known);
        known
    });
    per_doc.into_iter().flatten().collect()
}

impl<'a> Shared<'a> {
    /// Compiles each glossary once and builds the inbound map, both only when a rule
    /// that applies to some target reads them.
    fn prepare(
        policy: &'a CompiledPolicy,
        docs: &'a LoadedDocs,
        targets: &[(&'a RepoPath, &'a LoadedDoc)],
    ) -> Result<Self, CheckError> {
        let mut glossaries = BTreeMap::new();
        let mut needs_inbound = false;
        for &(path, _) in targets {
            let doc_policy = policy.for_doc(path);
            let rules = policy.custom_rules.iter();
            for rule in rules.filter(|rule| doc_policy.custom_applies(rule)) {
                match rule {
                    CustomRule::Vocabulary(VocabularyRule {
                        source: VocabularySource::Glossary(glossary),
                        ..
                    }) if !glossaries.contains_key(glossary) => {
                        glossaries.insert(glossary, vocabulary::glossary_entries(glossary, docs)?);
                    }
                    CustomRule::Facts(facts) => needs_inbound |= facts.needs_inbound_links(),
                    _ => {}
                }
            }
        }
        let inbound = if needs_inbound {
            facts::inbound(&policy.settings, docs)
        } else {
            BTreeMap::new()
        };
        Ok(Self {
            glossaries,
            inbound,
            known: None,
        })
    }

    /// Terms `rule` enforces: its inline terms, or the compiled glossary set.
    fn vocab<'s>(&'s self, rule: &'s VocabularyRule) -> Option<&'s VocabSet> {
        match &rule.source {
            VocabularySource::Inline(vocab) => Some(vocab),
            VocabularySource::Glossary(glossary) => self.glossaries.get(glossary),
        }
    }
}

/// What a rule family reports about one defect, in its own default wording.
pub(crate) struct Report {
    pub(crate) position: Position,
    pub(crate) identity: FindingIdentity,
    pub(crate) message: String,
    pub(crate) remedy: String,
}

/// Builds a finding of the custom rule `header` in `file`.
///
/// The rule's ID and severity come from the header, whose `message` and `remedy` each
/// replace the family's wording when set.
pub(crate) fn finding(header: &RuleHeader, file: &RepoPath, report: Report) -> Finding {
    finding_with_detail(header, file, report, "", None)
}

/// Like [`finding`], with `detail` after the message, a configured `message` included,
/// and with `evidence` in a field of its own.
///
/// `detail` starts with the punctuation that joins it, so a full stop or colon that ends
/// the message is dropped.
pub(crate) fn finding_with_detail(
    header: &RuleHeader,
    file: &RepoPath,
    report: Report,
    detail: &str,
    evidence: Option<Evidence>,
) -> Finding {
    let mut message = header.message.clone().unwrap_or(report.message);
    if !detail.is_empty() {
        message.truncate(message.trim_end_matches(['.', ':', ' ']).len());
        message.push_str(detail);
    }
    Finding::builder(
        RuleId::Custom(header.id.clone()),
        header.severity,
        file.clone(),
    )
    .position(report.position)
    .identity(report.identity)
    .evidence(evidence)
    .message(message)
    .remedy(header.remedy.clone().unwrap_or(report.remedy))
    .build()
}

/// Indexed files `is_source` accepts other than `doc` itself, in path order: what a
/// registry index or a generated section in `doc` must link. Fails when a link
/// `is_source` accepts cannot be examined.
fn source_files<'a>(
    index: &'a PathIndex,
    is_source: impl Fn(&RepoPath) -> bool,
    doc: &RepoPath,
) -> Result<Vec<&'a RepoPath>, WorkspaceError> {
    index.files_matching(|file| file != doc && is_source(file))
}

/// Relative link from the directory of `from` to the file or directory `to`.
fn relative_link(from: &RepoPath, to: &RepoPath) -> String {
    let dirs: Vec<&str> = from
        .parent_str()
        .into_iter()
        .flat_map(|dir| dir.split('/'))
        .collect();
    let target: Vec<&str> = to.as_str().split('/').collect();
    let shared = dirs.iter().zip(&target).take_while(|(a, b)| a == b);
    // The last segment of `to` is never a shared directory.
    let shared = shared.count().min(target.len().saturating_sub(1));
    let ups = std::iter::repeat_n("..", dirs.len() - shared);
    let parts: Vec<&str> = ups.chain(target.iter().skip(shared).copied()).collect();
    parts.join("/")
}

/// Body lines of `doc` outside code blocks, each with its byte range in the document
/// (line break included).
fn prose_lines(doc: &LoadedDoc) -> impl Iterator<Item = (Range<usize>, &str)> {
    let parsed = &doc.parsed;
    let body = doc.source.get(parsed.body.clone()).unwrap_or_default();
    let mut start = parsed.body.start;
    body.split_inclusive('\n').filter_map(move |line| {
        let range = start..start + line.len();
        start = range.end;
        let blocks = parsed.code_blocks.iter().map(|block| &block.span.bytes);
        let mut in_code = blocks.filter(|code| code.start < range.end && range.start < code.end);
        in_code.next().is_none().then_some((range, line))
    })
}

/// First line of `text`, shortened to fit a one-line message.
pub(crate) fn excerpt(text: &str) -> String {
    shortened(text, 60)
}

/// First line of `text`, cut after `max` characters.
pub(crate) fn shortened(text: &str, max: usize) -> String {
    let line = text.lines().next().unwrap_or_default();
    let mut shown: String = line.chars().take(max).collect();
    if shown.len() < text.len() {
        shown.push('…');
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_links_climb_to_the_shared_directory() {
        let path = |raw: &str| RepoPath::parse(raw).expect("valid repo path");
        for (from, to, expected) in [
            ("AGENTS.md", "docs/a.md", "docs/a.md"),
            ("docs/index.md", "docs/a.md", "a.md"),
            ("docs/adr/README.md", "docs/guide/a.md", "../guide/a.md"),
            ("a/b/c.md", "top.md", "../../top.md"),
            // A directory named like the target file is not shared with it.
            ("docs/a/index.md", "docs/a", "../a"),
        ] {
            assert_eq!(relative_link(&path(from), &path(to)), expected, "{from}");
        }
    }

    #[test]
    fn excerpts_stay_on_one_short_line() {
        assert_eq!(excerpt("TODO"), "TODO");
        assert_eq!(excerpt("first\nsecond"), "first…");
        assert_eq!(excerpt(&"é".repeat(80)), format!("{}…", "é".repeat(60)));
    }
}
