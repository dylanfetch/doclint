//! `doclint check --unused-config`: config entries that have no effect on the whole tree.
//!
//! An inspection of the selection: no document is parsed. A glob counts as used whenever
//! that leaves a doubt, since removing a working entry costs more than keeping a dead one.

use std::fmt::{self, Write as _};
use std::path::Path;

use serde::{Serialize, Serializer};

use crate::CheckError;
use crate::config::{CompiledPolicy, CustomRule, FactCheck, RegistrySource, SemanticMode};
use crate::diagnostic::{RepoPath, Verdict};
use crate::native::single_line;
use crate::workspace::{PathIndex, PathKind, Selection, directories_of, files_below, is_document};

const EXTEND_IGNORE: &str = "settings.extend_ignore";

/// Why an entry has no effect.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Reason {
    /// A `files` glob matches no document.
    MatchesNoDocument,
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
    /// A `prefix_roots` entry expands to something that is no directory.
    NoDirectory(RepoPath),
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MatchesNoDocument => "matches no linted document",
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
            Self::ClassifiesNoDocument => {
                "move the kind above the earlier one, correct `exclude`, or remove the kind"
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
                "remove the glob, but keep it if a wikilink or a link without a file extension \
                 would then resolve to one of these files, or if it keeps the check out of a \
                 very large directory"
            }
            Self::NoDirectory(_) => "correct the directory, or remove the entry",
        }
    }
}

/// One entry without effect.
#[derive(Debug, Serialize)]
struct Unused {
    /// Dotted config key, such as `rules.pattern.files`; the table for a whole entry.
    key: String,
    /// Kind name or rule ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    /// The glob or prefix; `None` when the whole kind or rule has no effect.
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<String>,
    reason: Reason,
    remedy: &'static str,
}

impl Unused {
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

/// Setting this run could not judge.
#[derive(Debug, Serialize)]
struct Unchecked {
    key: &'static str,
    reason: String,
    remedy: &'static str,
}

/// What `--unused-config` prints.
#[derive(Debug, Serialize)]
pub(crate) struct UnusedConfig {
    /// How many documents a check would lint.
    targets: usize,
    /// In config order: settings, kinds, then rules.
    unused: Vec<Unused>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unchecked: Option<Unchecked>,
}

impl UnusedConfig {
    /// Judges `policy` by `selection`, which must cover the whole tree below `root`.
    pub(crate) fn find(
        root: &Path,
        policy: &CompiledPolicy,
        mut selection: Selection,
    ) -> Result<Self, CheckError> {
        let index = PathIndex::new(
            root,
            std::mem::take(&mut selection.inventory),
            std::mem::take(&mut selection.unresolved),
        );
        let tree = Tree {
            root,
            policy,
            selection: &selection,
            index: &index,
        };
        let mut unused = Vec::new();
        let unchecked = tree.ignores(&mut unused)?;
        tree.kinds(&mut unused);
        tree.rules(&mut unused)?;
        Ok(Self {
            targets: selection.targets.len(),
            unused,
            unchecked,
        })
    }

    /// Unused entries are warnings; a setting left unchecked is none.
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
        for entry in &self.unused {
            out.push_str(&entry.key);
            if let Some(name) = &entry.name {
                let _ = write!(out, " ({})", single_line(name));
            }
            out.push(':');
            if let Some(value) = &entry.value {
                let _ = write!(out, " `{}`:", single_line(value));
            }
            let reason = single_line(&entry.reason.to_string());
            let _ = writeln!(out, " {reason}\n  remedy: {}", entry.remedy);
        }
        if let Some(Unchecked {
            key,
            reason,
            remedy,
        }) = &self.unchecked
        {
            let reason = single_line(reason);
            let _ = writeln!(out, "{key}: not checked: {reason}\n  remedy: {remedy}");
        }
        let (count, files) = (self.unused.len(), self.targets);
        let entries = if count == 1 { "entry" } else { "entries" };
        let noun = if files == 1 { "file" } else { "files" };
        let _ = writeln!(out, "unused config: {count} {entries} ({files} {noun})");
        out
    }
}

/// The policy beside the tree it is judged by.
struct Tree<'a> {
    root: &'a Path,
    policy: &'a CompiledPolicy,
    /// Its inventory has moved into `index`.
    selection: &'a Selection,
    index: &'a PathIndex,
}

impl<'a> Tree<'a> {
    /// Every document a `shared_entity_pair` rule may read, linted or not.
    fn indexed_documents(&self) -> Vec<&'a RepoPath> {
        let files = self.index.files_and_unresolved();
        files
            .filter(|path| is_document(&self.policy.settings, path))
            .collect()
    }

    /// Reports `extend_ignore` globs that hide nothing a check would use.
    ///
    /// Hidden files are in no inventory, so the tree is walked again without these globs.
    /// That walk may enter a directory that is ignored because it cannot be read, which
    /// leaves the globs unjudged.
    fn ignores(&self, unused: &mut Vec<Unused>) -> Result<Option<Unchecked>, CheckError> {
        let globs = &self.policy.settings.extend_ignore;
        if globs.is_empty() {
            return Ok(None);
        }
        let hidden = match files_below(self.root, &self.policy.settings.without_extend_ignore()?) {
            Ok(files) => files,
            Err(err) => {
                return Ok(Some(Unchecked {
                    key: EXTEND_IGNORE,
                    reason: err.to_string(),
                    remedy: "keep a glob that is there because a check cannot read what it \
                             ignores; to judge the others, run where everything can be read",
                }));
            }
        };
        let hidden: Vec<&RepoPath> = hidden.iter().filter(|path| globs.is_match(path)).collect();
        let idle = globs.unmatched(hidden.iter().copied());
        let readers = self.readers();
        let read = hidden.into_iter().filter(|file| self.reads(&readers, file));
        for glob in globs.unmatched(read) {
            let why = if idle.contains(&glob) {
                Reason::HidesNothing
            } else {
                Reason::HidesUnreadFiles
            };
            unused.push(Unused::new(EXTEND_IGNORE, None, Some(glob), why));
        }
        Ok(None)
    }

    /// Rules that may read files outside `include`. A semantic rule counts even when it
    /// runs on nothing: calling a glob unused could expose a file to a paid request.
    fn readers(&self) -> Vec<&'a CustomRule> {
        let rules = self.policy.custom_rules.iter();
        rules
            .filter(|rule| match rule {
                CustomRule::Registry(_) | CustomRule::Generated(_) | CustomRule::Facts(_) => {
                    !self.selection.documents_of(self.policy, rule).is_empty()
                }
                CustomRule::Semantic(_) => true,
                CustomRule::Pattern(_) | CustomRule::Vocabulary(_) | CustomRule::PathRefs(_) => {
                    false
                }
            })
            .collect()
    }

    /// Whether a check would use `file` if it were not ignored: as a lint target, or as
    /// something one of `readers` looks up among the files that are not ignored.
    fn reads(&self, readers: &[&CustomRule], file: &RepoPath) -> bool {
        let settings = &self.policy.settings;
        settings.include_set.is_match(file)
            || readers.iter().any(|rule| match rule {
                CustomRule::Registry(rule) => {
                    let indexes = self.selection.registries.get(&rule.header.id);
                    let mut indexes = indexes.into_iter().flatten();
                    match rule.source {
                        RegistrySource::File { .. } => {
                            indexes.any(|index| rule.is_source(index, file))
                        }
                        RegistrySource::Directory => {
                            let dirs = directories_of([file]);
                            indexes.any(|index| dirs.iter().any(|dir| rule.is_source(index, dir)))
                        }
                    }
                }
                CustomRule::Generated(rule) => {
                    let sources = rule.sources.as_ref();
                    sources.is_some_and(|sources| sources.is_match(file))
                }
                CustomRule::Facts(rule) => rule.checks.iter().any(|check| {
                    matches!(check, FactCheck::RequireInboundFrom { sources }
                        if sources.is_match(file) && is_document(settings, file))
                }),
                CustomRule::Semantic(rule) => {
                    let pairs =
                        !matches!(rule.context.mode(), SemanticMode::Doc | SemanticMode::Diff);
                    pairs && is_document(settings, file)
                }
                CustomRule::Pattern(_) | CustomRule::Vocabulary(_) | CustomRule::PathRefs(_) => {
                    false
                }
            })
    }

    fn kinds(&self, unused: &mut Vec<Unused>) {
        // The kind of a document outside `include` still decides whether a
        // `shared_entity_pair` rule reads it.
        let documents = if self.policy.custom_rules.iter().any(pairs_entities) {
            self.indexed_documents()
        } else {
            self.selection.targets.iter().collect()
        };
        for kind in &self.policy.kinds {
            let name = Some(kind.name.as_str());
            let globs = kind.docs.unmatched_files(documents.iter().copied());
            let mut classified = self
                .policy
                .documents_of_kind(Some(kind), documents.iter().copied());
            if globs.is_empty() && classified.next().is_none() {
                let why = Reason::ClassifiesNoDocument;
                unused.push(Unused::new("kinds", name, None, why));
            }
            report_globs("kinds", name, &globs, unused);
        }
    }

    /// Reports what is unused in each custom rule, except one that rule selection turns
    /// off: that is off on purpose.
    fn rules(&self, unused: &mut Vec<Unused>) -> Result<(), CheckError> {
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
            let runs = !self.selection.documents_of(self.policy, rule).is_empty();
            if globs.is_empty() && !runs {
                let why = match rule {
                    CustomRule::Registry(_) => Reason::HasNoIndex,
                    _ => Reason::RunsOnNoDocument,
                };
                unused.push(Unused::new(table.as_str(), name, None, why));
            }
            report_globs(&table, name, &globs, unused);

            let CustomRule::PathRefs(rule) = rule else {
                continue;
            };
            for entry in &rule.prefix_roots {
                if self.index.kind(&entry.root)? != PathKind::Directory {
                    let key = format!("{table}.prefix_roots");
                    let why = Reason::NoDirectory(entry.root.clone());
                    unused.push(Unused::new(key, name, Some(&entry.prefix), why));
                }
            }
        }
        Ok(())
    }
}

/// `true` for a semantic rule that also reads documents outside `include`.
fn pairs_entities(rule: &CustomRule) -> bool {
    matches!(rule, CustomRule::Semantic(rule)
        if rule.context.mode() == SemanticMode::SharedEntityPair)
}

fn report_globs(table: &str, name: Option<&str>, globs: &[&str], unused: &mut Vec<Unused>) {
    unused.extend(globs.iter().map(|glob| {
        let key = format!("{table}.files");
        Unused::new(key, name, Some(glob), Reason::MatchesNoDocument)
    }));
}

#[cfg(test)]
mod tests;
