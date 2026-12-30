//! Stage 3: parsed documents with their resolved links.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use super::WorkspaceError;
use super::exceptions::{self, InlineException};
use super::index::{PathIndex, is_markdown};
use super::inventory::Listing;
#[cfg(feature = "semantic")]
use super::links::LinkOrigin;
use super::links::{LinkOccurrence, LinkOutcome, resolve_links};
use super::selection::Selection;
#[cfg(feature = "semantic")]
use crate::config::SemanticContext;
use crate::config::{
    CompiledPolicy, CustomRule, FactCheck, GlobList, RegistryIndex, Settings, VocabularySource,
};
use crate::diagnostic::{Position, RepoPath};
#[cfg(feature = "semantic")]
use crate::markdown::ClaimUnit;
use crate::markdown::{MarkdownOptions, ParsedDoc};
use crate::rules::{BuiltinRule, CustomRuleId};

/// One document from the source, parsed once, with its links resolved once.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedDoc {
    /// File contents, with every valid inline exception replaced by spaces.
    pub source: String,
    /// Parse of the file, without its valid inline exceptions.
    pub parsed: ParsedDoc,
    /// Every link of the document, in source order.
    pub links: Vec<LinkOccurrence>,
    /// Every inline exception, valid or malformed, in source order.
    pub exceptions: Vec<InlineException>,
}

impl LoadedDoc {
    /// Parses `source` as the document at `path`, without resolving its links.
    pub(crate) fn unlinked(path: &RepoPath, mut source: String, policy: &CompiledPolicy) -> Self {
        let settings = &policy.settings;
        let mut parsed = ParsedDoc::parse_with(
            &source,
            MarkdownOptions {
                dialect: settings.slugger,
                duplicates: settings.duplicate_heading_slugs,
                admonition_tabs: settings.admonition_tab_files.is_match(path),
                jsx_components: settings.jsx_component_files.is_match(path),
            },
        );
        let exceptions = exceptions::extract(&mut source, &mut parsed, policy);
        Self {
            source,
            parsed,
            links: Vec::new(),
            exceptions,
        }
    }

    /// `true` when an inline exception hides a finding of `rule` at `position`.
    pub fn excuses(&self, rule: &str, position: Position) -> bool {
        exceptions::excused(&self.exceptions, rule, position)
    }

    /// Bytes of the valid inline exceptions, now spaces in `source`, in source order.
    pub fn blanked(&self) -> impl Iterator<Item = &Range<usize>> {
        exceptions::valid_bytes(&self.exceptions)
    }
}

/// Text the changed documents had at the merge base of `--diff-base`.
pub(crate) type BaseTexts = BTreeMap<RepoPath, String>;

/// Parsed lint targets plus the extra documents a command loaded on demand.
#[derive(Debug, Clone)]
pub struct LoadedDocs {
    docs: BTreeMap<RepoPath, LoadedDoc>,
    targets: BTreeSet<RepoPath>,
}

impl LoadedDocs {
    /// Reads, parses, and resolves every target of `selection` in path order.
    pub fn load(
        selection: &Selection,
        index: &PathIndex,
        policy: &CompiledPolicy,
    ) -> Result<Self, WorkspaceError> {
        let targets: BTreeSet<RepoPath> = selection.targets.iter().cloned().collect();
        let pending: Vec<&RepoPath> = targets.iter().collect();
        let loaded: Vec<Result<LoadedDoc, WorkspaceError>> =
            index.map_ordered(&pending, |path| load_doc(path, index, policy));
        let loaded: Vec<LoadedDoc> = loaded.into_iter().collect::<Result<_, _>>()?;
        let docs = targets.iter().cloned().zip(loaded).collect();
        Ok(Self { docs, targets })
    }

    /// Loads `paths` that are not loaded yet; they never become lint targets.
    ///
    /// Requested paths are deduplicated before anything is read, and the links of an
    /// extra document are resolved but not followed. Any read failure is an error — the
    /// first in path order — so a configured index or glossary that is missing fails the
    /// run instead of silently checking nothing.
    pub fn load_extras(
        &mut self,
        paths: impl IntoIterator<Item = RepoPath>,
        index: &PathIndex,
        policy: &CompiledPolicy,
    ) -> Result<(), WorkspaceError> {
        let pending: BTreeSet<RepoPath> = paths.into_iter().collect();
        let pending: Vec<RepoPath> = pending
            .into_iter()
            .filter(|path| !self.docs.contains_key(path))
            .collect();
        let loaded: Vec<Result<LoadedDoc, WorkspaceError>> =
            index.map_ordered(&pending, |path| load_doc(path, index, policy));
        let loaded: Vec<LoadedDoc> = loaded.into_iter().collect::<Result<_, _>>()?;
        self.docs.extend(pending.into_iter().zip(loaded));
        Ok(())
    }

    /// Loaded document at `path`, target or extra.
    pub fn get(&self, path: &RepoPath) -> Option<&LoadedDoc> {
        self.docs.get(path)
    }

    /// `true` when `path` is a lint target whose findings are reported.
    #[cfg(any(feature = "semantic", all(test, feature = "native")))]
    pub fn is_target(&self, path: &RepoPath) -> bool {
        self.targets.contains(path)
    }

    /// Lint targets in path order.
    pub fn targets(&self) -> impl Iterator<Item = (&RepoPath, &LoadedDoc)> {
        self.docs
            .iter()
            .filter(|(path, _)| self.targets.contains(path))
    }

    /// Every loaded document in path order, targets and extras alike.
    pub fn iter(&self) -> impl Iterator<Item = (&RepoPath, &LoadedDoc)> {
        self.docs.iter()
    }

    /// Documents not loaded yet that the built-in rules read: for `LNK002` and
    /// `LNK004`, the documents that links carrying a fragment lead to.
    pub fn builtin_extras(&self, policy: &CompiledPolicy) -> BTreeSet<RepoPath> {
        let mut extras = BTreeSet::new();
        for (path, doc) in self.targets() {
            let doc_policy = policy.for_doc(path);
            let anchors = doc_policy.builtin_applies(BuiltinRule::Lnk002);
            let wiki_anchors = doc_policy.builtin_applies(BuiltinRule::Lnk004);
            extras.extend(linked_documents_matching(
                doc,
                |path| is_fragment_target(policy, path),
                |outcome| {
                    let is_wiki = matches!(outcome, LinkOutcome::Wiki { .. });
                    outcome.has_fragment() && if is_wiki { wiki_anchors } else { anchors }
                },
            ));
        }
        extras.retain(|path| !self.docs.contains_key(path));
        extras
    }

    /// Documents not loaded yet that the Tier 1 and Tier 2 rules of `check` read.
    ///
    /// - Built-in rules: see [`LoadedDocs::builtin_extras`].
    /// - Registry rules: the indexes `Selection::registries`, passed as `registries`,
    ///   selects, so the rule can run on one that did not change itself. A literal `index`
    ///   is read even when it is not selected, so a missing one fails the load, unless it
    ///   is an unresolved link.
    /// - Vocabulary rules with a glossary: the glossary.
    /// - Facts rules, per check: every linked document for `forbid_target_frontmatter`,
    ///   the linked documents matching its `targets` for `date_within_linked`, and the
    ///   indexed documents matching its sources for `require_inbound_from`. The other
    ///   checks read stored links and the target's own frontmatter only.
    pub fn check_extras(
        &self,
        registries: &BTreeMap<CustomRuleId, Vec<RepoPath>>,
        index: &PathIndex,
        policy: &CompiledPolicy,
    ) -> Result<BTreeSet<RepoPath>, WorkspaceError> {
        let mut extras = self.builtin_extras(policy);
        for rule in &policy.custom_rules {
            let CustomRule::Registry(registry) = rule else {
                continue;
            };
            extras.extend(
                registries
                    .get(&registry.header.id)
                    .into_iter()
                    .flatten()
                    .cloned(),
            );
            if let RegistryIndex::One(path) = &registry.index
                && policy.for_doc(path).custom_applies(rule)
                && (index.kind(path).is_ok() || !index.is_unresolved(path)?)
            {
                extras.insert(path.clone());
            }
        }
        let mut active_rules = vec![false; policy.custom_rules.len()];
        for (path, doc) in self.targets() {
            let doc_policy = policy.for_doc(path);
            for (idx, rule) in policy.custom_rules.iter().enumerate() {
                if !doc_policy.custom_applies(rule) {
                    continue;
                }
                active_rules[idx] = true;
                if let CustomRule::Facts(facts) = rule {
                    for check in &facts.checks {
                        extras.extend(per_target_fact_extras(check, doc, policy));
                    }
                }
            }
        }
        for (rule, active) in policy.custom_rules.iter().zip(active_rules) {
            if !active {
                continue;
            }
            match rule {
                CustomRule::Vocabulary(vocabulary) => {
                    if let VocabularySource::Glossary(glossary) = &vocabulary.source {
                        extras.insert(glossary.clone());
                    }
                }
                CustomRule::Facts(facts) => {
                    for check in &facts.checks {
                        if let FactCheck::RequireInboundFrom { sources } = check {
                            let files = index.full()?;
                            extras.extend(matching_documents(files, policy, sources, &self.docs));
                        }
                    }
                }
                _ => {}
            }
        }
        extras.retain(|path| !self.docs.contains_key(path));
        Ok(extras)
    }

    /// Documents not loaded yet that the Tier 3 context builders read for `rules`: the
    /// active semantic rules of `check`, or the one rule `lint-rubric` calibrates.
    ///
    /// `linked_pair` and `claim_citation` rules read the peers [`semantic_peers`] names, for
    /// which the documents of `Selection::linking` must be loaded already, and a
    /// `shared_entity_pair` rule that applies to some target reads every document
    /// [`entity_members`] names. `doc` and `diff` rules read nothing else.
    #[cfg(feature = "semantic")]
    pub fn rubric_extras(
        &self,
        selection: &Selection,
        index: &PathIndex,
        policy: &CompiledPolicy,
        rules: &[&CustomRule],
    ) -> Result<BTreeSet<RepoPath>, WorkspaceError> {
        let mut extras = BTreeSet::new();
        for &rule in rules {
            let CustomRule::Semantic(semantic) = rule else {
                continue;
            };
            let sources = selection.documents_of(policy, rule);
            for &path in &sources {
                let Some(doc) = self.docs.get(path) else {
                    continue;
                };
                let peers = semantic_peers(selection, index, policy, path, doc, &semantic.context)?;
                extras.extend(peers.into_iter().map(|peer| peer.peer.clone()));
            }
            if !sources.is_empty()
                && matches!(semantic.context, SemanticContext::SharedEntityPair { .. })
            {
                extras.extend(entity_members(index.full()?, policy, rule).cloned());
            }
        }
        extras.retain(|path| !self.docs.contains_key(path));
        Ok(extras)
    }
}

/// Links of the document at `path` that lead to another existing file.
pub(crate) fn links_elsewhere<'a>(
    path: &'a RepoPath,
    doc: &'a LoadedDoc,
) -> impl Iterator<Item = (&'a LinkOccurrence, &'a RepoPath)> {
    let links = doc.links.iter();
    links.filter_map(move |link| {
        let target = link.outcome.target_file()?;
        (target != path).then_some((link, target))
    })
}

/// One document a link-following semantic rule pairs with the document that links to it.
#[derive(Debug, Clone, Copy)]
#[cfg(feature = "semantic")]
pub(crate) struct SemanticPeer<'a> {
    /// First link to the peer: in the document for `linked_pair`, in `unit` for
    /// `claim_citation`.
    pub link: &'a LinkOccurrence,
    /// The linked document.
    pub peer: &'a RepoPath,
    /// Paragraph or list item that cites the peer; `None` for `linked_pair`.
    pub unit: Option<&'a ClaimUnit>,
}

/// Peers a `linked_pair` or `claim_citation` `context` pairs with `doc`, the document at
/// `path`, in source order; empty for every other mode.
///
/// This is the one eligibility gate of the extras loader and the context builders, so a
/// document is opened exactly when it is sent. A peer is another indexed document (never an
/// ignored file, an asset, or the document itself) that matches the rule's `targets`, and one
/// that changed when `doc` did not ([`Selection::judges_link`]). `linked_pair` keeps one peer
/// per document. `claim_citation` keeps one per claim unit, and only for a body link written
/// entirely inside that unit.
#[cfg(feature = "semantic")]
pub(crate) fn semantic_peers<'a>(
    selection: &Selection,
    index: &PathIndex,
    policy: &CompiledPolicy,
    path: &'a RepoPath,
    doc: &'a LoadedDoc,
    context: &SemanticContext,
) -> Result<Vec<SemanticPeer<'a>>, WorkspaceError> {
    let cited = matches!(context, SemanticContext::ClaimCitation { .. });
    let units = &doc.parsed.claim_units;
    let mut seen = BTreeSet::new();
    let mut peers = Vec::new();
    for (link, peer) in links_elsewhere(path, doc) {
        let wanted = context.follows_links_to(peer) && selection.judges_link(path, peer);
        if !wanted || !is_document(&policy.settings, peer) {
            continue;
        }
        let unit = if cited {
            let body = matches!(link.origin, LinkOrigin::BodyLink | LinkOrigin::BodyWikilink);
            let holds = |unit: &ClaimUnit| {
                let (inside, bytes) = (&unit.span.bytes, link.bytes());
                inside.start <= bytes.start && bytes.end <= inside.end
            };
            let Some(unit) = units.iter().position(holds).filter(|_| body) else {
                continue;
            };
            Some(unit)
        } else {
            None
        };
        if !seen.contains(&(unit, peer)) && index.contains(peer)? {
            seen.insert((unit, peer));
            peers.push(SemanticPeer {
                link,
                peer,
                unit: unit.and_then(|unit| units.get(unit)),
            });
        }
    }
    Ok(peers)
}

/// Indexed documents `rule` applies to: the candidates a `shared_entity_pair` rule
/// pairs, unresolved links included. Ignored files are not indexed, so they are never
/// paired.
#[cfg(feature = "semantic")]
pub(crate) fn entity_members<'a>(
    listing: &'a Listing,
    policy: &'a CompiledPolicy,
    rule: &'a CustomRule,
) -> impl Iterator<Item = &'a RepoPath> + 'a {
    let files = listing.files_and_unresolved();
    files.filter(move |path| {
        is_document(&policy.settings, path) && policy.for_doc(path).custom_applies(rule)
    })
}

/// `true` for a file that can be parsed as a document: Markdown by name, or matched by
/// `settings.include`. Images, PDFs, and other assets are never loaded as documents.
pub(crate) fn is_document(settings: &Settings, path: &RepoPath) -> bool {
    is_markdown(path) || settings.include_set.is_match(path)
}

/// `true` for a file that can be loaded lazily to validate `#fragment` targets: any
/// document plus `.mdx` files even when outside `settings.include`.
fn is_fragment_target(policy: &CompiledPolicy, path: &RepoPath) -> bool {
    is_document(&policy.settings, path) || path.extension() == Some("mdx")
}

/// Per-target documents one fact check of a rule applying to `doc` reads beyond `doc` itself.
fn per_target_fact_extras<'a>(
    check: &'a FactCheck,
    doc: &'a LoadedDoc,
    policy: &'a CompiledPolicy,
) -> Box<dyn Iterator<Item = RepoPath> + 'a> {
    match check {
        FactCheck::ForbidTargetFrontmatter { .. } => {
            Box::new(linked_documents(doc, policy, |_| true))
        }
        FactCheck::DateWithinLinked { targets, .. } => {
            let linked = linked_documents(doc, policy, |_| true);
            Box::new(linked.filter(|path| targets.is_match(path)))
        }
        FactCheck::ForeignKey { .. }
        | FactCheck::RequireLinks { .. }
        | FactCheck::ForbidLinksTo { .. }
        | FactCheck::AllowLinksTo { .. }
        | FactCheck::RequireInboundFrom { .. }
        | FactCheck::DateOrder { .. } => Box::new(std::iter::empty()),
    }
}

/// Existing documents that the links of `doc` accepted by `wanted` lead to.
fn linked_documents<'a>(
    doc: &'a LoadedDoc,
    policy: &'a CompiledPolicy,
    wanted: impl Fn(&LinkOutcome) -> bool + 'a,
) -> impl Iterator<Item = RepoPath> + 'a {
    linked_documents_matching(doc, |path| is_document(&policy.settings, path), wanted)
}

/// Existing targets matching `accept_path` that the links of `doc` accepted by `wanted` lead to.
fn linked_documents_matching<'a>(
    doc: &'a LoadedDoc,
    accept_path: impl Fn(&RepoPath) -> bool + 'a,
    wanted: impl Fn(&LinkOutcome) -> bool + 'a,
) -> impl Iterator<Item = RepoPath> + 'a {
    doc.links
        .iter()
        .filter(move |link| wanted(&link.outcome))
        .filter_map(|link| link.outcome.target_file())
        .filter(move |path| accept_path(path))
        .cloned()
}

/// Unloaded indexed documents and unresolved links matching `globs`.
fn matching_documents<'a>(
    listing: &'a Listing,
    policy: &'a CompiledPolicy,
    globs: &'a GlobList,
    loaded: &'a BTreeMap<RepoPath, LoadedDoc>,
) -> impl Iterator<Item = RepoPath> + 'a {
    let files = listing.files_and_unresolved();
    files
        .filter(move |path| {
            !loaded.contains_key(*path)
                && globs.is_match(path)
                && is_document(&policy.settings, path)
        })
        .cloned()
}

/// Reads and parses one document and resolves its links.
fn load_doc(
    path: &RepoPath,
    index: &PathIndex,
    policy: &CompiledPolicy,
) -> Result<LoadedDoc, WorkspaceError> {
    let mut doc = LoadedDoc::unlinked(path, index.read_text(path)?, policy);
    doc.links = resolve_links(path, &doc.parsed, index, policy)?;
    Ok(doc)
}
