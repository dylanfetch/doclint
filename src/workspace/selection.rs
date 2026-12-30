//! Stage 1: which files exist, which are lint targets, and what changed.

use std::cell::LazyCell;
use std::collections::{BTreeMap, BTreeSet};
#[cfg(feature = "native")]
use std::fs;
#[cfg(feature = "native")]
use std::io;
#[cfg(feature = "native")]
use std::path::{Path, PathBuf};
#[cfg(feature = "native")]
use std::sync::Arc;
#[cfg(all(test, feature = "native"))]
use std::sync::atomic::AtomicUsize;
#[cfg(feature = "native")]
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(feature = "native")]
use ignore::WalkBuilder;

use super::WorkspaceError;
#[cfg(feature = "native")]
use super::docs::is_document;
use super::index::directories_of;
use super::inventory::{Inventory, Listing};
use crate::config::{CompiledPolicy, CustomRule, DocScope, RegistrySource, Settings};
use crate::diagnostic::RepoPath;
#[cfg(feature = "native")]
use crate::git::{ChangedPaths, GitContext, is_absent};
use crate::rules::CustomRuleId;

/// Command-line scoping of a run.
#[derive(Debug, Clone, Copy, Default)]
#[cfg(feature = "native")]
pub struct SelectionRequest<'a> {
    /// Repeatable `--file` values, relative to the lint root. Empty means no `--file` scope.
    pub files: &'a [String],
    /// `--diff-base` revision; `None` lints regardless of change state.
    pub diff_base: Option<&'a str>,
}

/// Change evidence of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffScope {
    /// No `--diff-base` was given, so change state does not narrow the targets.
    NotRequested,
    /// What changed since the diff base; empty when nothing did.
    #[cfg(feature = "native")]
    Changed(ChangedPaths),
}

impl DiffScope {
    fn paths(&self) -> Option<&[RepoPath]> {
        match self {
            Self::NotRequested => None,
            #[cfg(feature = "native")]
            Self::Changed(changed) => Some(&changed.paths),
        }
    }

    /// Object IDs of what the changed paths held at the merge base.
    #[cfg(feature = "native")]
    pub(crate) const fn base_blobs(&self) -> Option<&BTreeMap<RepoPath, String>> {
        match self {
            Self::NotRequested => None,
            Self::Changed(changed) => Some(&changed.base_blobs),
        }
    }

    /// Changed paths where a submodule was added or removed.
    fn submodules(&self) -> &[RepoPath] {
        match self {
            Self::NotRequested => &[],
            #[cfg(feature = "native")]
            Self::Changed(changed) => &changed.submodules,
        }
    }
}

/// Outcome of the repository walk and of `--file` / `--diff-base` scoping.
#[derive(Debug, Clone)]
pub struct Selection {
    /// Every file below the lint root that `settings.ignore` does not exclude, including
    /// assets outside `settings.include`. This is what links may point at.
    ///
    /// Symbolic links whose target could not be examined are kept apart in it as
    /// unresolved. Such a link fails the run only where something depends on it.
    pub inventory: Inventory,
    /// Files to lint, sorted: included, inside the `--file` scope, and changed when a
    /// diff base was given. An unresolved link counts as a file, so loading it fails.
    pub targets: Vec<RepoPath>,
    /// Change evidence the targets were narrowed with.
    #[cfg_attr(
        not(feature = "native"),
        expect(dead_code, reason = "Only runs on disk have change evidence to report")
    )]
    pub diff: DiffScope,
    /// Changed paths of `frozen` scope inside the `--file` scope, sorted. Deleted and
    /// renamed-away paths stay listed, and whether `FRZ001` is enabled plays no part.
    pub frozen_changed: Vec<RepoPath>,
    /// Changed paths a check without `--file` would lint, sorted, deleted and renamed-away
    /// ones included: the documents whose earlier text `only_new_text` rules compare with.
    #[cfg_attr(
        not(feature = "native"),
        expect(dead_code, reason = "Only runs on disk have change evidence to report")
    )]
    pub changed_documents: Vec<RepoPath>,
    /// Indexes each `[[rules.registry]]` rule is evaluated on, once each and in path
    /// order. A rule without a selected index is absent.
    ///
    /// The rule must apply to the index, and the index must be an included file of
    /// `inventory`, or an unresolved link, inside the `--file` scope. Without a diff
    /// base that makes the index a target. Under one, an index that did not change is
    /// also selected when a path it must list did: added, edited, deleted, or renamed,
    /// and whether or not it is a document. A directory it must list counts as changed
    /// when a path below it changed and no unchanged indexed file is left there, or when
    /// it is, or may be inside, a submodule that was added or removed. Such an index receives the findings of these rules and of no other.
    pub registries: BTreeMap<CustomRuleId, Vec<RepoPath>>,
    /// Unchanged documents each `linked_pair` or `claim_citation` rule also judges under a
    /// diff base, in path order, because one of their links may lead to a changed document.
    ///
    /// They are the files the rule applies to that only their change state keeps from being
    /// targets. A rule is absent unless a changed document exists that it may follow a link
    /// to. No document is read here, so whether one really links there is not known yet.
    #[cfg(feature = "native")]
    pub linking: BTreeMap<CustomRuleId, Vec<RepoPath>>,
    /// Rules that `linking` would name if a further changed document exists that Git could
    /// not see, because they apply to an unchanged document.
    #[cfg(feature = "native")]
    #[cfg_attr(
        not(feature = "semantic"),
        expect(dead_code, reason = "Only a Tier 3 run follows these links")
    )]
    pub may_link: BTreeSet<CustomRuleId>,
}

/// What a run gathers before any rule plays a part.
#[cfg(feature = "native")]
struct Gathered {
    inventory: Inventory,
    /// `None` without `--file`.
    files: Option<BTreeSet<RepoPath>>,
    diff: DiffScope,
    /// Changed paths Git ignores.
    gitignored: BTreeSet<RepoPath>,
}

impl Selection {
    /// Fails unless `root` is an existing directory. Selecting checks this itself; a run
    /// that selects nothing must call it before it sends or writes anything.
    #[cfg(feature = "native")]
    pub(crate) fn require_root(root: &Path) -> Result<(), WorkspaceError> {
        let is_dir = fs::metadata(root).and_then(|metadata| {
            let found = metadata.is_dir().then_some(());
            found.ok_or_else(|| io::ErrorKind::NotADirectory.into())
        });
        is_dir.map_err(|source| WorkspaceError::Root {
            root: root.to_path_buf(),
            source,
        })
    }

    /// Walks `root` and applies `request`, asking Git for changed paths when a diff base is set.
    #[cfg(feature = "native")]
    pub fn select(
        root: &Path,
        policy: &CompiledPolicy,
        request: SelectionRequest<'_>,
    ) -> Result<Self, WorkspaceError> {
        Self::with_diff(root, policy, request.files, diff_scope(root, request)?)
    }

    /// The [`Selection::targets`] alone, which no rule decides, so the whole tree is never
    /// needed for them.
    #[cfg(feature = "native")]
    pub fn list_targets(
        root: &Path,
        policy: &CompiledPolicy,
        request: SelectionRequest<'_>,
    ) -> Result<Vec<RepoPath>, WorkspaceError> {
        let diff = diff_scope(root, request)?;
        let gathered = Gathered::new(root, &policy.settings, request.files, diff)?;
        let changed = gathered.diff.paths().map(|paths| paths.iter().collect());
        let files = gathered.files.as_ref();
        Ok(targets(
            &policy.settings,
            &gathered.inventory,
            files,
            changed.as_ref(),
        ))
    }

    /// Walks `root` and scopes it by `files` and already gathered change evidence.
    ///
    /// Ignore handling follows `[settings]` (`ignore`/`extend_ignore`), plus Git ignore
    /// rules (`.gitignore`, `.git/info/exclude`, and global Git excludes) inside a Git
    /// repository unless `settings.respect_gitignore` is `false`. Hidden dotfiles,
    /// `.ignore` files, and symbolic links to directories are never skipped/followed on
    /// their own.
    #[cfg(feature = "native")]
    pub fn with_diff(
        root: &Path,
        policy: &CompiledPolicy,
        files: &[String],
        diff: DiffScope,
    ) -> Result<Self, WorkspaceError> {
        let gathered = Gathered::new(root, &policy.settings, files, diff)?;
        let (files, gitignored) = (gathered.files.as_ref(), &gathered.gitignored);
        Self::from_inventory(policy, gathered.inventory, files, gathered.diff, gitignored)
    }

    /// Shared selection after gathering all source-specific evidence.
    ///
    /// Fails when a rule needs the whole tree to select its documents and it cannot be
    /// listed.
    pub(crate) fn from_inventory(
        policy: &CompiledPolicy,
        inventory: Inventory,
        files: Option<&BTreeSet<RepoPath>>,
        diff: DiffScope,
        gitignored: &BTreeSet<RepoPath>,
    ) -> Result<Self, WorkspaceError> {
        let settings = &policy.settings;
        let changed = diff
            .paths()
            .map(|paths| paths.iter().collect::<BTreeSet<_>>());
        let in_scope = |path: &RepoPath| {
            settings.is_included(path) && files.is_none_or(|files| files.contains(path))
        };

        let targets = targets(settings, &inventory, files, changed.as_ref());
        let changed_documents = changed
            .iter()
            .flatten()
            .filter(|path| settings.is_included(path) && !gitignored.contains(**path))
            .map(|&path| path.clone())
            .collect();
        // Not intersected with the inventory, so deleted frozen files stay reportable.
        let frozen_changed = changed
            .iter()
            .flatten()
            .filter(|path| {
                in_scope(path)
                    && !gitignored.contains(*path)
                    && policy.for_doc(path).scope() == DocScope::Frozen
            })
            .map(|&path| path.clone())
            .collect();
        let candidates = Candidates {
            inventory: &inventory,
            changed: changed.as_ref(),
            submodules: diff.submodules(),
            gitignored,
        };
        let registries = candidates.registries(policy, in_scope)?;
        #[cfg(feature = "native")]
        let (linking, may_link) = candidates.linking(policy, in_scope);
        Ok(Self {
            inventory,
            targets,
            diff,
            frozen_changed,
            changed_documents,
            registries,
            #[cfg(feature = "native")]
            linking,
            #[cfg(feature = "native")]
            may_link,
        })
    }

    /// Selected files custom `rule` runs on, in path order: the targets it applies to and
    /// the documents [`Selection::linking`] adds, or the indexes selected for a registry
    /// rule, which under a diff base need not be targets.
    #[cfg(feature = "native")]
    pub(crate) fn documents_of<'a>(
        &'a self,
        policy: &CompiledPolicy,
        rule: &CustomRule,
    ) -> Vec<&'a RepoPath> {
        if let CustomRule::Registry(rule) = rule {
            let selected = self.registries.get(&rule.header.id);
            return selected.into_iter().flatten().collect();
        }
        let targets = self.targets.iter();
        let mut documents: Vec<&RepoPath> = targets
            .filter(|path| policy.for_doc(path).custom_applies(rule))
            .collect();
        if let Some(linking) = self.linking.get(&rule.header().id) {
            documents.extend(linking);
            documents.sort_unstable();
        }
        documents
    }

    /// `true` when a rule that follows links judges a link from `source` to `peer`: every
    /// link of a target, and of an unchanged document only one to a changed path.
    #[cfg(feature = "semantic")]
    pub(crate) fn judges_link(&self, source: &RepoPath, peer: &RepoPath) -> bool {
        let changed = |paths: &[RepoPath]| paths.binary_search(peer).is_ok();
        self.targets.binary_search(source).is_ok() || self.diff.paths().is_some_and(changed)
    }

    /// Fails when no document was selected.
    ///
    /// For a run nothing narrowed, where a mistyped `settings.include` would otherwise
    /// pass without checking anything.
    pub(crate) fn require_targets(&self, policy: &CompiledPolicy) -> Result<(), WorkspaceError> {
        if self.targets.is_empty() {
            return Err(WorkspaceError::NoTargets {
                include: policy.settings.include_set.patterns().to_vec(),
            });
        }
        Ok(())
    }

    /// [`Selection::require_targets`] for a selection walked from `root`: the error says so
    /// when Git's ignore rules are what left no document.
    #[cfg(feature = "native")]
    pub(crate) fn require_targets_on_disk(
        &self,
        root: &Path,
        policy: &CompiledPolicy,
    ) -> Result<(), WorkspaceError> {
        self.require_targets(policy).map_err(|err| match err {
            WorkspaceError::NoTargets { include }
                if git_ignores_targets(root, &policy.settings) =>
            {
                WorkspaceError::GitIgnoresTargets { include }
            }
            other => other,
        })
    }
}

#[cfg(feature = "native")]
impl Gathered {
    fn new(
        root: &Path,
        settings: &Settings,
        files: &[String],
        diff: DiffScope,
    ) -> Result<Self, WorkspaceError> {
        let walk_roots = WalkRoots::resolve(root, settings)?;
        let inventory = Inventory::walk(&walk_roots, settings)?;
        let gitignored = match diff.paths() {
            Some(paths) if walk_roots.git_root.is_some() => {
                gitignored_changed(&walk_roots, settings, paths)?
            }
            _ => BTreeSet::new(),
        };
        let files = explicit_files(root, files, diff.paths())?;
        Ok(Self {
            inventory,
            files,
            diff,
            gitignored,
        })
    }
}

/// Asks Git for the changed paths when `request` has a diff base.
#[cfg(feature = "native")]
fn diff_scope(root: &Path, request: SelectionRequest<'_>) -> Result<DiffScope, WorkspaceError> {
    Ok(match request.diff_base {
        None => DiffScope::NotRequested,
        Some(base) => DiffScope::Changed(GitContext::require(root)?.changed_files_since(base)?),
    })
}

/// See [`Selection::targets`].
fn targets(
    settings: &Settings,
    inventory: &Inventory,
    files: Option<&BTreeSet<RepoPath>>,
    changed: Option<&BTreeSet<&RepoPath>>,
) -> Vec<RepoPath> {
    let listed = inventory.near().files_and_unresolved();
    listed
        .filter(|path| settings.is_included(path))
        .filter(|path| files.is_none_or(|files| files.contains(path)))
        .filter(|path| changed.is_none_or(|changed| changed.contains(path)))
        .cloned()
        .collect()
}

/// Whether a walk without Git's ignore rules finds a document, for a walk with them that
/// found none. `false` when Git's rules played no part or the second walk fails.
#[cfg(feature = "native")]
fn git_ignores_targets(root: &Path, settings: &Settings) -> bool {
    let Ok(mut roots) = WalkRoots::resolve(root, settings) else {
        return false;
    };
    if roots.git_root.take().is_none() {
        return false;
    }
    walk(&roots, settings, Reach::Include).is_ok_and(|(listing, _)| {
        let mut files = listing.files_and_unresolved();
        files.any(|path| settings.is_included(path))
    })
}

/// Gathered paths that registry indexes and linking documents are selected from.
struct Candidates<'a> {
    inventory: &'a Inventory,
    /// `None` without a diff base.
    changed: Option<&'a BTreeSet<&'a RepoPath>>,
    submodules: &'a [RepoPath],
    gitignored: &'a BTreeSet<RepoPath>,
}

impl Candidates<'_> {
    /// See [`Selection::registries`].
    fn registries(
        &self,
        policy: &CompiledPolicy,
        in_scope: impl Fn(&RepoPath) -> bool,
    ) -> Result<BTreeMap<CustomRuleId, Vec<RepoPath>>, WorkspaceError> {
        // Evidence is any changed path the settings and optional Git ignores do not
        // exclude: `include` and whether the path still exists play no part.
        let evidence: Option<Vec<&RepoPath>> = self.changed.map(|changed| {
            let ignored =
                |path| policy.settings.ignore_set.is_match(path) || self.gitignored.contains(path);
            changed
                .iter()
                .copied()
                .filter(|path| !ignored(path))
                .collect()
        });
        // Only a rule that lists directories pays for walking the inventory.
        let submodules = || {
            let kept = |path: &&RepoPath| evidence.iter().flatten().any(|found| found == path);
            self.submodules.iter().filter(kept)
        };

        let mut registries = BTreeMap::new();
        for custom in &policy.custom_rules {
            let CustomRule::Registry(rule) = custom else {
                continue;
            };
            // An index is an included file, so the first walk found them all.
            let near = self.inventory.near();
            let mut indexes: Vec<RepoPath> = near
                .files_and_unresolved()
                .filter(|path| rule.is_index(path) && in_scope(path))
                .filter(|path| policy.for_doc(path).custom_applies(custom))
                .cloned()
                .collect();
            let is_settled =
                |index: &RepoPath| self.changed.is_none_or(|changed| changed.contains(index));
            // Git leaves out untracked files in a directory it cannot open, so only the full
            // list shows that the changed paths may be incomplete.
            let listing = if indexes.iter().all(is_settled) {
                near
            } else {
                self.inventory.full()?
            };
            let touched = LazyCell::new(|| {
                let paths = evidence.as_ref();
                paths.map(|paths| self.touched_dirs(paths, listing))
            });
            let triggered = |index: &RepoPath| {
                if is_settled(index) {
                    return true;
                }
                match rule.source {
                    RegistrySource::File { .. } => {
                        let mut paths = evidence.iter().flatten();
                        paths.any(|path| rule.is_source(index, path))
                    }
                    RegistrySource::Directory => {
                        let mut dirs = touched.iter().flatten();
                        dirs.any(|dir| rule.is_source(index, dir))
                            || submodules().any(|dir| {
                                rule.is_source(index, dir) || rule.may_match_below(index, dir)
                            })
                    }
                }
            };
            indexes.retain(triggered);
            if !indexes.is_empty() {
                registries.insert(rule.header.id.clone(), indexes);
            }
        }
        Ok(registries)
    }

    /// See [`Selection::linking`] and [`Selection::may_link`]. Inspections read these too,
    /// so nothing here walks the tree.
    #[cfg(feature = "native")]
    fn linking(
        &self,
        policy: &CompiledPolicy,
        in_scope: impl Fn(&RepoPath) -> bool,
    ) -> (
        BTreeMap<CustomRuleId, Vec<RepoPath>>,
        BTreeSet<CustomRuleId>,
    ) {
        let (mut linking, mut may_link) = (BTreeMap::new(), BTreeSet::new());
        let Some(changed) = self.changed else {
            return (linking, may_link);
        };
        for custom in &policy.custom_rules {
            let CustomRule::Semantic(rule) = custom else {
                continue;
            };
            if !rule.context.follows_links() {
                continue;
            }
            let sources: Vec<RepoPath> = self
                .inventory
                .near()
                .files_and_unresolved()
                .filter(|path| in_scope(path) && !changed.contains(path))
                .filter(|path| policy.for_doc(path).custom_applies(custom))
                .cloned()
                .collect();
            if sources.is_empty() {
                continue;
            }
            may_link.insert(rule.header.id.clone());
            let may_be_linked = |path: &&RepoPath| {
                is_document(&policy.settings, path)
                    && rule.context.follows_links_to(path)
                    && !self.gitignored.contains(*path)
                    && self.inventory.holds_changed(path)
            };
            if changed.iter().any(may_be_linked) {
                linking.insert(rule.header.id.clone(), sources);
            }
        }
        (linking, may_link)
    }

    /// Directories with a path of `evidence` below them and no unchanged indexed file:
    /// all that were added or removed, and those whose every file changed. Git names an
    /// added or removed submodule by its directory alone, so those are judged apart.
    fn touched_dirs(&self, evidence: &[&RepoPath], listing: &Listing) -> BTreeSet<RepoPath> {
        let mut touched = directories_of(evidence.iter().copied());
        if !touched.is_empty() {
            let changed = |file: &RepoPath| self.changed.is_some_and(|set| set.contains(file));
            let settled = directories_of(listing.files.iter().filter(|file| !changed(file)));
            touched.retain(|dir| !settled.contains(dir));
        }
        touched
    }
}

/// Normalizes and deduplicates `--file` values; `None` when no value was given.
///
/// Each value must name a file on disk. A missing file is accepted only when it changed
/// since the diff base, which is how a deleted document is named.
#[cfg(feature = "native")]
fn explicit_files(
    root: &Path,
    inputs: &[String],
    changed: Option<&[RepoPath]>,
) -> Result<Option<BTreeSet<RepoPath>>, WorkspaceError> {
    if inputs.is_empty() {
        return Ok(None);
    }
    let mut files = BTreeSet::new();
    for input in inputs {
        let path = RepoPath::parse(input).map_err(|source| WorkspaceError::InvalidFile {
            input: input.clone(),
            source,
        })?;
        if files.contains(&path) {
            continue;
        }
        let on_disk = root.join(path.as_path());
        let is_file = match fs::metadata(&on_disk) {
            Ok(metadata) => metadata.is_file(),
            Err(err) if is_absent(&err) => false,
            Err(source) => {
                return Err(WorkspaceError::Io {
                    path: on_disk,
                    source,
                });
            }
        };
        if !is_file && changed.is_none_or(|changed| changed.binary_search(&path).is_err()) {
            return Err(WorkspaceError::MissingFile { path });
        }
        files.insert(path);
    }
    Ok(Some(files))
}

/// Every file below `root`, and every link whose target cannot be examined, that is not
/// ignored once `settings.extend_ignore` is left out.
#[cfg(feature = "native")]
pub(crate) fn files_without_extend_ignore(
    root: &Path,
    settings: &Settings,
) -> Result<BTreeSet<RepoPath>, WorkspaceError> {
    let roots = WalkRoots::resolve(root, settings)?;
    let (mut listing, _) = walk(&roots, settings, Reach::WithoutExtend)?;
    listing.files.append(&mut listing.unresolved);
    Ok(listing.files)
}

/// Resolved traversal root and optional enclosing Git worktree root.
///
/// When `settings.respect_gitignore` is enabled inside a Git repository, both paths come
/// from one canonicalization of the lint root so `git_root` is always an exact prefix of
/// `walk_root`. Global Git excludes anchor to `git_root`, while traversal and returned
/// [`RepoPath`]s stay relative to the lint root. Outside any Git repository (or when
/// `respect_gitignore` is `false`), Git-ignore loading is disabled completely.
#[derive(Debug, Clone)]
#[cfg(feature = "native")]
pub(super) struct WalkRoots {
    pub(super) walk_root: PathBuf,
    git_root: Option<PathBuf>,
    /// How often [`walk`] listed the whole tree from these roots or a clone of them.
    #[cfg(test)]
    pub(super) full_walks: Arc<AtomicUsize>,
}

#[cfg(feature = "native")]
impl WalkRoots {
    fn resolve(root: &Path, settings: &Settings) -> Result<Self, WorkspaceError> {
        let root_error = |source| WorkspaceError::Root {
            root: root.to_path_buf(),
            source,
        };
        Selection::require_root(root)?;
        if !settings.respect_gitignore {
            return Ok(Self {
                walk_root: root.to_path_buf(),
                git_root: None,
                #[cfg(test)]
                full_walks: Arc::default(),
            });
        }
        let canonical = fs::canonicalize(root).map_err(root_error)?;
        Ok(match enclosing_git_root(&canonical)? {
            Some(git_root) => Self {
                walk_root: canonical,
                git_root: Some(git_root),
                #[cfg(test)]
                full_walks: Arc::default(),
            },
            None => Self {
                walk_root: root.to_path_buf(),
                git_root: None,
                #[cfg(test)]
                full_walks: Arc::default(),
            },
        })
    }

    /// Shared `WalkBuilder` configuration for traversal and incremental Git-ignore checks.
    ///
    /// Hidden files (such as `.github/`) and non-Git `.ignore` files stay unfiltered.
    fn builder(&self) -> WalkBuilder {
        let mut builder = WalkBuilder::new(&self.walk_root);
        builder.standard_filters(false).follow_links(false);
        if let Some(git_root) = &self.git_root {
            builder
                .current_dir(git_root)
                .parents(true)
                .git_ignore(true)
                .git_global(true)
                .git_exclude(true)
                .require_git(true);
        }
        builder
    }
}

/// Nearest ancestor of canonical `dir` holding a `.git` directory or file.
#[cfg(feature = "native")]
fn enclosing_git_root(dir: &Path) -> Result<Option<PathBuf>, WorkspaceError> {
    for ancestor in dir.ancestors() {
        let dot_git = ancestor.join(".git");
        match fs::symlink_metadata(&dot_git) {
            Ok(_) => return Ok(Some(ancestor.to_path_buf())),
            Err(err) if is_absent(&err) => {}
            Err(source) => {
                return Err(WorkspaceError::Io {
                    path: dot_git,
                    source,
                });
            }
        }
    }
    Ok(None)
}

/// Subset of `changed` paths excluded by Git ignore rules, short-circuiting paths already
/// excluded by `settings.ignore_set` so pruned directories are never inspected.
#[cfg(feature = "native")]
fn gitignored_changed(
    roots: &WalkRoots,
    settings: &Settings,
    changed: &[RepoPath],
) -> Result<BTreeSet<RepoPath>, WorkspaceError> {
    let mut ignored = BTreeSet::new();
    let Some(mut matcher) = roots.builder().build_matchers().into_iter().next() else {
        return Ok(ignored);
    };
    for path in changed {
        if settings.ignore_set.is_match(path) {
            continue;
        }
        let (verdict, err) = matcher.matched_with_errors(path.as_path(), false);
        if let Some(err) = err {
            return Err(WorkspaceError::Walk(err));
        }
        if verdict.is_ignore() {
            ignored.insert(path.clone());
        }
    }
    Ok(ignored)
}

/// Which directories a walk enters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(feature = "native")]
pub(super) enum Reach {
    /// Those that are not ignored and in which `settings.include` can match something.
    Include,
    /// All that are not ignored.
    All,
    /// All that are not ignored once `settings.extend_ignore` is left out.
    WithoutExtend,
}

/// Lists every file below `roots.walk_root` that `settings.ignore` (and optional Git
/// ignores) do not exclude, beside the symbolic links whose target cannot be examined, in
/// every directory `reach` enters. Also returns `true` when [`Reach::Include`] kept the
/// walk out of a directory.
#[cfg(feature = "native")]
pub(super) fn walk(
    roots: &WalkRoots,
    settings: &Settings,
    reach: Reach,
) -> Result<(Listing, bool), WorkspaceError> {
    #[cfg(test)]
    if reach == Reach::All {
        roots.full_walks.fetch_add(1, Ordering::Relaxed);
    }
    let (globs, prunes) = match reach {
        Reach::Include | Reach::All => (None, None),
        Reach::WithoutExtend => (Some(settings.own_ignores), Some(settings.own_prunes)),
    };
    let prune = settings.dir_prune_set.clone();
    let include = (reach == Reach::Include).then(|| settings.include_set.clone());
    let skipped = Arc::new(AtomicBool::new(false));
    let skips = Arc::clone(&skipped);
    let base = roots.walk_root.clone();
    let mut builder = roots.builder();
    builder.filter_entry(move |entry| {
        if !entry.file_type().is_some_and(|kind| kind.is_dir()) {
            return true;
        }
        // A name that is no repository path is kept, so the loop below reports it.
        let relative = entry.path().strip_prefix(&base).unwrap_or(entry.path());
        let Some(raw) = relative.to_str() else {
            return true;
        };
        let enters = |dir: &str| {
            if prune.is_match_among(dir, prunes) {
                return false;
            }
            let reaches = include
                .as_ref()
                .is_none_or(|include| include.may_match_below(dir));
            if !reaches {
                skips.store(true, Ordering::Relaxed);
            }
            reaches
        };
        if RepoPath::is_normalized(raw) {
            enters(raw)
        } else {
            RepoPath::parse(raw).map_or(true, |dir| enters(dir.as_str()))
        }
    });
    let walker = builder.build();

    let mut inventory = BTreeSet::new();
    let mut unresolved = BTreeSet::new();
    for entry in walker {
        let entry = entry.map_err(WorkspaceError::Walk)?;
        if let Some(err) = entry.error() {
            return Err(WorkspaceError::Walk(ignore::Error::Io(io::Error::other(
                err.to_string(),
            ))));
        }
        let Some(file_type) = entry.file_type().filter(|kind| !kind.is_dir()) else {
            continue;
        };
        let relative = entry
            .path()
            .strip_prefix(&roots.walk_root)
            .unwrap_or(entry.path());
        let path =
            RepoPath::from_path(relative).map_err(|source| WorkspaceError::UnsupportedPath {
                path: entry.path().to_path_buf(),
                source,
            })?;
        if settings.ignore_set.is_match_among(path.as_str(), globs) {
            continue;
        }
        // A symbolic link counts when it leads to a file; a dangling one names nothing.
        let is_file = file_type.is_file()
            || match fs::metadata(entry.path()) {
                Ok(metadata) => metadata.is_file(),
                Err(err) if is_absent(&err) => false,
                Err(_) => {
                    unresolved.insert(path);
                    continue;
                }
            };
        if is_file {
            inventory.insert(path);
        }
    }
    let listing = Listing::new(inventory, unresolved);
    Ok((listing, skipped.load(Ordering::Relaxed)))
}
