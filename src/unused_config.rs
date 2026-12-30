//! `doclint check --unused-config`: config entries that have no effect on the whole tree.
//!
//! Globs, kinds, and rules are judged by the selection alone, and one counts as used
//! whenever that leaves a doubt, since removing a working entry costs more than keeping a
//! dead one. Only two keys need the documents. For `ignore_rules`, the deterministic checks
//! run without the entries, to see whether the rules they turn off find anything. For
//! `ignore_paths`, the references of the documents are gathered as the rule does. No
//! semantic rule ever runs.

use std::cell::LazyCell;
use std::collections::BTreeSet;
use std::fmt::{self, Write as _};
use std::path::Path;

use serde::{Serialize, Serializer};

use crate::config::{
    CompiledPolicy, CustomRule, DocMatcher, FactCheck, GlobList, PathRefsRule, PlacedIgnore,
    RegistryIndex, RegistryRule, RegistrySource, SemanticMode, prunable_dir,
};
use crate::deterministic;
use crate::diagnostic::{Finding, RepoPath, Verdict};
use crate::native::single_line;
use crate::rules::RuleId;
use crate::rules::custom::path_refs::{IdleExemptions, idle_exemptions};
use crate::workspace::{
    Listing, LoadedDocs, PathIndex, PathKind, Selection, SelectionRequest, WorkspaceError,
    directories_of, files_without_extend_ignore, is_document,
};

const EXTEND_IGNORE: &str = "settings.extend_ignore";

/// Why an entry has no effect, or could not be judged.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Reason {
    /// A `files` glob matches no document, but another one of its list does.
    MatchesNoDocument,
    /// A `files` glob matches no document, and neither does any other of its list.
    ListMatchesNoDocument,
    /// Every document of a kind is excluded or claimed by an earlier kind.
    ClassifiesNoDocument,
    /// A rule applies to no document although its globs match some.
    RunsOnNoDocument,
    /// No index is selected for a registry rule.
    HasNoIndex,
    /// An `extend_ignore` glob hides no file at all.
    HidesNothing,
    /// An `extend_ignore` glob hides only files a check would leave alone.
    HidesUnreadFiles,
    /// The rules of an `ignore_rules` entry find nothing.
    HidesNoFinding,
    /// An `ignore_paths` glob matches no reference its rule would check.
    ExemptsNoReference,
    /// A `prefix_roots` entry expands to something that is no directory.
    NoDirectory(RepoPath),
    /// Not judged: the walk without `extend_ignore` failed with this message.
    HiddenFilesUnknown(String),
    /// Not judged: looking up the directory of a `prefix_roots` entry failed with this
    /// message.
    DirectoryUnknown(String),
    /// Not judged: an `ignore_rules` entry keeps off this rule, whose findings a
    /// deterministic check of the whole tree does not show.
    RuleNotEvaluated(RuleId),
    /// Not judged: the check without the `ignore_rules` entry failed with this message.
    CheckFailed(String),
    /// Not judged: gathering the references an `ignore_paths` glob may match failed with
    /// this message.
    ReferencesUnknown(String),
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MatchesNoDocument | Self::ListMatchesNoDocument => "matches no linted document",
            Self::ClassifiesNoDocument => {
                "classifies no document: `exclude` or an earlier kind takes every one it matches"
            }
            Self::RunsOnNoDocument => {
                "runs on no linted document once `exclude` and the kind of each document apply"
            }
            Self::HasNoIndex => {
                "has no index to check: an index must be a linted `live` document of a kind \
                 that runs the rule"
            }
            Self::HidesNothing => "matches no file that is not ignored already",
            Self::HidesUnreadFiles => "hides only files that no rule reads",
            Self::NoDirectory(root) => return write!(f, "`{root}` is not a directory"),
            Self::ExemptsNoReference => {
                "matches no reference that the rule would check in its documents"
            }
            Self::HidesNoFinding => "the rules it turns off would report nothing",
            Self::RuleNotEvaluated(rule) => {
                return write!(
                    f,
                    "it turns off `{rule}`, which runs only with `--diff-base` or in a Tier 3 run"
                );
            }
            Self::CheckFailed(error) => {
                return write!(f, "the check without it failed: {error}");
            }
            Self::HiddenFilesUnknown(error)
            | Self::DirectoryUnknown(error)
            | Self::ReferencesUnknown(error) => error,
        })
    }
}

impl Serialize for Reason {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl Reason {
    const fn remedy(&self) -> &'static str {
        match self {
            Self::MatchesNoDocument | Self::HidesNothing => {
                "correct the glob, or remove it; `dir/**` covers a directory, `dir` does not"
            }
            // An empty `files` is an error, and a rule without the key checks every document.
            Self::ListMatchesNoDocument => {
                "correct the list, or remove the whole kind or rule; a rule without `files` \
                 runs on every document, and removing a kind turns off every rule that only \
                 its `select` enables"
            }
            Self::ClassifiesNoDocument => {
                "move the kind above the earlier one, correct `exclude`, or remove the kind, \
                 which turns off every rule that only its `select` enables"
            }
            Self::RunsOnNoDocument => {
                "see the kinds in `doclint check --explain --list-files`, then correct the rule \
                 or the kinds, or remove the rule"
            }
            Self::HasNoIndex => {
                "correct the index, `settings.include`, or the kind of the index, or remove \
                 the rule"
            }
            Self::HidesUnreadFiles => {
                "remove the glob, but keep it if a wikilink would then resolve to one of these \
                 files, or if findings should not suggest them"
            }
            Self::ExemptsNoReference => {
                "correct the glob, or remove it; it must match the path as the document writes \
                 it, without a leading `./`, a line number, or an `#anchor`; if you also remove \
                 an `ignore_rules` entry, do that first and run `--unused-config` again"
            }
            Self::NoDirectory(_) => "correct the directory, or remove the entry",
            Self::HiddenFilesUnknown(_) => {
                "keep a glob that is there because a check cannot read what it ignores; to \
                 judge the others, run where everything can be read"
            }
            Self::DirectoryUnknown(_) => {
                "keep the entry, or run where its directory can be read to judge it"
            }
            // Entries can depend on each other, so only removing all of them is judged.
            Self::HidesNoFinding => {
                "remove it together with every other `ignore_rules` entry listed as unused, \
                 so that the rules check new text, or keep it if they are off on purpose"
            }
            Self::RuleNotEvaluated(_) => {
                "keep the entry; to judge the other rules of a prefix or `ALL`, list their IDs \
                 instead"
            }
            Self::CheckFailed(_) => {
                "keep the entry if a rule it turns off causes the error; otherwise correct the \
                 error to judge the entry"
            }
            Self::ReferencesUnknown(_) => "keep the entry, or correct the error to judge it",
        }
    }
}

/// One entry without effect, or one that could not be judged.
#[derive(Debug, Serialize)]
struct Entry {
    /// Dotted config key, such as `rules.pattern.files`; the table for a whole entry.
    key: String,
    /// Kind name or rule ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    /// The glob, prefix, or rule selector; `None` for a whole kind, rule, or setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<String>,
    reason: Reason,
    remedy: &'static str,
}

impl Entry {
    fn new(key: impl Into<String>, name: Option<&str>, value: Option<&str>, why: Reason) -> Self {
        Self {
            key: key.into(),
            name: name.map(str::to_owned),
            value: value.map(str::to_owned),
            remedy: why.remedy(),
            reason: why,
        }
    }
}

/// What `--unused-config` prints.
#[derive(Debug, Serialize)]
pub(crate) struct UnusedConfig {
    /// How many documents a check would lint.
    targets: usize,
    /// In config order: settings, kinds, then rules.
    unused: Vec<Entry>,
    /// Entries that could not be judged, in the same order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    unchecked: Vec<Entry>,
}

impl UnusedConfig {
    /// Judges `policy` by `selection`, which must cover the whole tree below `root`.
    /// Fails when that tree cannot be listed.
    pub(crate) fn find(
        root: &Path,
        policy: &CompiledPolicy,
        mut selection: Selection,
    ) -> Result<Self, WorkspaceError> {
        let index = PathIndex::new(root, std::mem::take(&mut selection.inventory));
        let tree = Tree {
            root,
            policy,
            selection: &selection,
            index: &index,
            files: index.full()?,
        };
        let mut found = Self {
            targets: selection.targets.len(),
            unused: Vec::new(),
            unchecked: Vec::new(),
        };
        tree.ignores(&mut found);
        let kinds = tree.kinds();
        let mut ignored = IgnoredRules::judge(root, policy, |kind| {
            // Without documents, the entries of a kind go with the kind.
            let mut kinds = kinds.iter();
            !kinds.any(|(name, _, idle)| *idle && Some(*name) == kind)
        });
        ignored.report(None, &mut found);
        for (name, entries, _) in kinds {
            found.unused.extend(entries);
            ignored.report(Some(name), &mut found);
        }
        tree.rules(&mut found);
        Ok(found)
    }

    /// Unused entries are warnings; an entry left unchecked is none.
    pub(crate) const fn verdict(&self) -> Verdict {
        if self.unused.is_empty() {
            Verdict::Pass
        } else {
            Verdict::Warn
        }
    }

    pub(crate) fn to_text(&self) -> String {
        let mut out = String::new();
        // Writing to a `String` cannot fail.
        let unused = self.unused.iter().map(|entry| (entry, ""));
        let unchecked = self.unchecked.iter().map(|entry| (entry, "not checked: "));
        for (entry, prefix) in unused.chain(unchecked) {
            out.push_str(&entry.key);
            if let Some(name) = &entry.name {
                let _ = write!(out, " ({})", single_line(name));
            }
            out.push(':');
            if let Some(value) = &entry.value {
                let _ = write!(out, " `{}`:", single_line(value));
            }
            let reason = single_line(&entry.reason.to_string());
            let _ = writeln!(out, " {prefix}{reason}\n  remedy: {}", entry.remedy);
        }
        let (count, files) = (self.unused.len(), self.targets);
        let entries = if count == 1 { "entry" } else { "entries" };
        let noun = if files == 1 { "file" } else { "files" };
        let _ = writeln!(out, "unused config: {count} {entries} ({files} {noun})");
        out
    }
}

/// The `ignore_rules` entries that hide nothing, and those that could not be judged.
struct IgnoredRules<'a> {
    unneeded: Vec<PlacedIgnore<'a>>,
    unchecked: Vec<(PlacedIgnore<'a>, Reason)>,
}

impl<'a> IgnoredRules<'a> {
    /// Judges the entries of `[settings]` and of the kinds that `is_judged` accepts.
    ///
    /// Leaving out all of `unneeded` at once adds no finding of a rule they name. What a
    /// rule reports can depend on which others are on, so that holds only because the last
    /// check ran without exactly these entries: whenever one turns out to stay in the
    /// config, the rest are checked again beside it.
    fn judge(
        root: &Path,
        policy: &'a CompiledPolicy,
        is_judged: impl Fn(Option<&str>) -> bool,
    ) -> Self {
        let entries = policy.ignore_entries();
        let mut left: Vec<_> = entries.filter(|entry| is_judged(entry.kind)).collect();
        let mut unchecked = Vec::new();
        while !left.is_empty() {
            let count = left.len();
            let trial = policy.without_ignores(&left);
            let findings = match findings(root, &trial) {
                Ok(findings) => findings,
                Err(error) => {
                    let why = Reason::CheckFailed(error);
                    unchecked.extend(left.drain(..).map(|entry| (entry, why.clone())));
                    break;
                }
            };
            left.retain(|ignored| {
                !findings.iter().any(|finding| {
                    let kind = trial.for_doc(&finding.file).kind();
                    let covers = ignored.kind.is_none()
                        || ignored.kind == kind.map(|kind| kind.name.as_str());
                    covers && ignored.entry.rules.contains(finding.code())
                })
            });
            if left.len() < count {
                continue;
            }
            left.retain(|ignored| {
                let rule = trial.unsettled_rule_of(ignored);
                unchecked
                    .extend(rule.map(|rule| (*ignored, Reason::RuleNotEvaluated(rule.clone()))));
                rule.is_none()
            });
            if left.len() == count {
                break;
            }
        }
        Self {
            unneeded: left,
            unchecked,
        }
    }

    /// Moves the entries of `kind`, or of `[settings]`, to `found`.
    fn report(&mut self, kind: Option<&str>, found: &mut UnusedConfig) {
        let key = if kind.is_some() {
            "kinds.ignore_rules"
        } else {
            "settings.ignore_rules"
        };
        let entry = |ignored: PlacedIgnore<'_>, why| {
            Entry::new(key, kind, Some(&ignored.entry.selector), why)
        };
        let unneeded = self.unneeded.extract_if(.., |ignored| ignored.kind == kind);
        let unneeded = unneeded.map(|ignored| entry(ignored, Reason::HidesNoFinding));
        found.unused.extend(unneeded);
        let unchecked = self
            .unchecked
            .extract_if(.., |(ignored, _)| ignored.kind == kind);
        let unchecked = unchecked.map(|(ignored, why)| entry(ignored, why));
        found.unchecked.extend(unchecked);
    }
}

/// Findings of a deterministic check of the whole tree below `root`, or why it failed.
/// Inline exceptions apply.
fn findings(root: &Path, policy: &CompiledPolicy) -> Result<Vec<Finding>, String> {
    // Selected again because the indexes of a registry rule depend on which rules are on.
    let mut selection = Selection::select(root, policy, SelectionRequest::default())
        .map_err(|err| err.to_string())?;
    let index = PathIndex::new(root, std::mem::take(&mut selection.inventory));
    let checked = deterministic(policy, &selection, &index, None).map_err(|err| err.to_string())?;
    Ok(checked.findings)
}

/// What a rule looks up among the files that are not ignored.
enum Reader<'a> {
    /// Sources of these indexes of a registry rule, and the indexes themselves.
    Index(&'a RegistryRule, Vec<&'a RepoPath>),
    /// Files of a `generated` source glob.
    Files(&'a GlobList),
    /// Documents that `require_inbound_from` checks among these read links from.
    Inbound(&'a [FactCheck]),
    /// Any document.
    Documents,
}

/// The policy beside the tree it is judged by.
struct Tree<'a> {
    root: &'a Path,
    policy: &'a CompiledPolicy,
    /// Its inventory has moved into `index`.
    selection: &'a Selection,
    index: &'a PathIndex,
    /// Every file of `index`.
    files: &'a Listing,
}

impl<'a> Tree<'a> {
    /// Every document a `shared_entity_pair` rule may read, linted or not.
    fn indexed_documents(&self) -> Vec<&'a RepoPath> {
        let files = self.files.files_and_unresolved();
        files
            .filter(|path| is_document(&self.policy.settings, path))
            .collect()
    }

    /// Reports `extend_ignore` globs that hide nothing a check would use. A `dir/**` glob
    /// that hides any file is used, since it keeps every walk out of the directory.
    ///
    /// Hidden files are in no inventory, so the tree is walked again without these globs.
    /// That walk may enter a directory that is ignored because it cannot be read, which
    /// leaves the globs unjudged.
    fn ignores(&self, found: &mut UnusedConfig) {
        let settings = &self.policy.settings;
        let (globs, own) = (&settings.ignore_set, settings.own_ignores);
        if globs.patterns().len() == own {
            return;
        }
        let files = match files_without_extend_ignore(self.root, settings) {
            Ok(files) => files,
            Err(err) => {
                let why = Reason::HiddenFilesUnknown(err.to_string());
                let entry = Entry::new(EXTEND_IGNORE, None, None, why);
                found.unchecked.push(entry);
                return;
            }
        };
        let hidden: Vec<&RepoPath> = files.iter().filter(|path| globs.is_match(path)).collect();
        let idle = globs.unmatched_from(own, hidden.iter().copied());
        let readers = self.readers(&files);
        let read = hidden.into_iter().filter(|file| self.reads(&readers, file));
        for glob in globs.unmatched_from(own, read) {
            let why = if idle.contains(&glob) {
                Reason::HidesNothing
            } else if prunable_dir(glob).is_some() {
                continue;
            } else {
                Reason::HidesUnreadFiles
            };
            let entry = Entry::new(EXTEND_IGNORE, None, Some(glob), why);
            found.unused.push(entry);
        }
    }

    /// Rules that may read files outside `include`, by `files`: every file that is not
    /// ignored without `extend_ignore`.
    fn readers<'f>(&self, files: &'f BTreeSet<RepoPath>) -> Vec<Reader<'f>>
    where
        'a: 'f,
    {
        let runs = |rule| !self.selection.documents_of(self.policy, rule).is_empty();
        let reader = |custom: &'a CustomRule| match custom {
            CustomRule::Registry(rule) => match &rule.index {
                RegistryIndex::One(_) => {
                    let selected = self.selection.documents_of(self.policy, custom);
                    (!selected.is_empty()).then_some(Reader::Index(rule, selected))
                }
                // The run fails when a glob of the rule matches nothing, which is judged
                // by every index, selected or not.
                RegistryIndex::Each(_) => self.policy.custom_can_run(custom).then(|| {
                    let indexes = files.iter().filter(|path| rule.is_index(path));
                    Reader::Index(rule, indexes.collect())
                }),
            },
            CustomRule::Generated(rule) if runs(custom) => rule.sources.as_ref().map(Reader::Files),
            CustomRule::Facts(rule) if runs(custom) => Some(Reader::Inbound(&rule.checks)),
            // Counts even when it runs on nothing: calling a glob unused could expose a
            // file to a paid request.
            CustomRule::Semantic(rule) => {
                let alone = matches!(rule.context.mode(), SemanticMode::Doc | SemanticMode::Diff);
                (!alone).then_some(Reader::Documents)
            }
            _ => None,
        };
        self.policy.custom_rules.iter().filter_map(reader).collect()
    }

    /// Whether a check might use `file` if it were not ignored: as a lint target, as the
    /// source of a published link, or as something one of `readers` looks up.
    ///
    /// The other lookups among files that are not ignored are wikilinks and the moves a
    /// finding suggests. They depend on the text of the documents, so the remedy of
    /// [`Reason::HidesUnreadFiles`] names them instead.
    fn reads(&self, readers: &[Reader<'_>], file: &RepoPath) -> bool {
        let settings = &self.policy.settings;
        settings.include_set.is_match(file)
            || settings.link_fallbacks.may_resolve_to(file.file_name())
            || readers.iter().any(|reader| match reader {
                Reader::Index(rule, indexes) => {
                    let every = matches!(rule.index, RegistryIndex::Each(_));
                    let owed = |path: &RepoPath| {
                        indexes.iter().any(|index| {
                            // The glob check of the run ignores `exclude`.
                            rule.is_source(index, path)
                                || (every && rule.matches_source(index, path))
                        })
                    };
                    rule.is_index(file)
                        || match rule.source {
                            RegistrySource::File { .. } => owed(file),
                            RegistrySource::Directory => directories_of([file]).iter().any(owed),
                        }
                }
                Reader::Files(sources) => sources.is_match(file),
                Reader::Inbound(checks) => checks.iter().any(|check| {
                    matches!(check, FactCheck::RequireInboundFrom { sources }
                        if sources.is_match(file) && is_document(settings, file))
                }),
                Reader::Documents => is_document(settings, file),
            })
    }

    /// Each kind with its unused entries, and whether they say that it has no document.
    fn kinds(&self) -> Vec<(&'a str, Vec<Entry>, bool)> {
        // The kind of a document outside `include` still decides whether a
        // `shared_entity_pair` rule reads it.
        let documents = if self.policy.custom_rules.iter().any(pairs_entities) {
            self.indexed_documents()
        } else {
            self.selection.targets.iter().collect()
        };
        let judged = self.policy.kinds.iter().map(|kind| {
            let mut unused = Vec::new();
            let name = Some(kind.name.as_str());
            let globs = kind.docs.unmatched_files(documents.iter().copied());
            let mut classified = self
                .policy
                .documents_of_kind(Some(kind), documents.iter().copied());
            if globs.is_empty() && classified.next().is_none() {
                let why = Reason::ClassifiesNoDocument;
                unused.push(Entry::new("kinds", name, None, why));
            }
            report_globs("kinds", name, &kind.docs, &globs, &mut unused);
            let idle = unused.iter().any(|entry| {
                matches!(
                    entry.reason,
                    Reason::ClassifiesNoDocument | Reason::ListMatchesNoDocument
                )
            });
            (kind.name.as_str(), unused, idle)
        });
        judged.collect()
    }

    /// Reports what is unused in each custom rule, except one that rule selection turns
    /// off: that is off on purpose.
    fn rules(&self, found: &mut UnusedConfig) {
        let docs = LazyCell::new(|| {
            LoadedDocs::load(self.selection, self.index, self.policy).map_err(|err| err.to_string())
        });
        let rules = self.policy.custom_rules.iter();
        for rule in rules.filter(|rule| !self.policy.custom_is_deselected(rule)) {
            let table = format!("rules.{}", rule.family());
            let name = Some(rule.header().id.as_str());
            let globs = rule.docs().map_or_else(Vec::new, |docs| {
                if pairs_entities(rule) {
                    docs.unmatched_files(self.indexed_documents())
                } else {
                    docs.unmatched_files(&self.selection.targets)
                }
            });
            let documents = self.selection.documents_of(self.policy, rule);
            let runs = !documents.is_empty();
            if globs.is_empty() && !runs {
                let why = match rule {
                    CustomRule::Registry(_) => Reason::HasNoIndex,
                    _ => Reason::RunsOnNoDocument,
                };
                found
                    .unused
                    .push(Entry::new(table.as_str(), name, None, why));
            }
            if let Some(docs) = rule.docs() {
                report_globs(&table, name, docs, &globs, &mut found.unused);
            }

            let CustomRule::PathRefs(rule) = rule else {
                continue;
            };
            for entry in &rule.prefix_roots {
                let (entries, why) = match self.index.kind(&entry.root) {
                    Ok(PathKind::Directory) => continue,
                    Ok(PathKind::File | PathKind::Missing) => {
                        (&mut found.unused, Reason::NoDirectory(entry.root.clone()))
                    }
                    Err(err) => (
                        &mut found.unchecked,
                        Reason::DirectoryUnknown(err.to_string()),
                    ),
                };
                let key = format!("{table}.prefix_roots");
                entries.push(Entry::new(key, name, Some(&entry.prefix), why));
            }
            // Without documents, the globs go with the rule.
            if runs && !rule.ignore_paths.patterns().is_empty() {
                let idle = docs.as_ref().map_err(Clone::clone).and_then(|docs| {
                    idle_exemptions(self.policy, self.index, docs, rule, &documents)
                        .map_err(|err| err.to_string())
                });
                report_exemptions(rule, idle, found);
            }
        }
    }
}

/// `true` for a semantic rule that also reads documents outside `include`.
fn pairs_entities(rule: &CustomRule) -> bool {
    matches!(rule, CustomRule::Semantic(rule)
        if rule.context.mode() == SemanticMode::SharedEntityPair)
}

/// Reports the `ignore_paths` globs of `rule` that are `idle`, or all of them as unchecked
/// when that is not known.
fn report_exemptions(
    rule: &PathRefsRule,
    idle: Result<IdleExemptions<'_>, String>,
    found: &mut UnusedConfig,
) {
    let idle = idle.unwrap_or_else(|error| {
        let globs = rule.ignore_paths.patterns().iter();
        IdleExemptions {
            unused: Vec::new(),
            unknown: globs.map(|glob| (glob.as_str(), error.clone())).collect(),
        }
    });
    let entry = |glob: &str, why| {
        let (key, name) = ("rules.path_refs.ignore_paths", rule.header.id.as_str());
        Entry::new(key, Some(name), Some(glob), why)
    };
    let unused = idle.unused.into_iter();
    found
        .unused
        .extend(unused.map(|glob| entry(glob, Reason::ExemptsNoReference)));
    let unknown = idle.unknown.into_iter();
    found
        .unchecked
        .extend(unknown.map(|(glob, error)| entry(glob, Reason::ReferencesUnknown(error))));
}

/// Reports `globs`, the ones of `docs` that match no document.
fn report_globs(
    table: &str,
    name: Option<&str>,
    docs: &DocMatcher,
    globs: &[&str],
    unused: &mut Vec<Entry>,
) {
    let why = if globs.len() == docs.files().len() {
        Reason::ListMatchesNoDocument
    } else {
        Reason::MatchesNoDocument
    };
    let key = format!("{table}.files");
    let entries = globs.iter();
    unused.extend(entries.map(|glob| Entry::new(key.as_str(), name, Some(glob), why.clone())));
}

#[cfg(test)]
mod tests;
