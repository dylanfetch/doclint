//! Stage 1: which files exist, which are lint targets, and what changed.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::Path;

use ignore::WalkBuilder;

use super::WorkspaceError;
use crate::config::{CompiledPolicy, CustomRule, DocScope, Settings};
use crate::diagnostic::RepoPath;
use crate::git::{GitContext, is_absent};
use crate::rules::CustomRuleId;

/// Command-line scoping of a run.
#[derive(Debug, Clone, Copy, Default)]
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
    /// Every path changed since the diff base, sorted; empty when nothing changed.
    Changed(Vec<RepoPath>),
}

/// Outcome of the repository walk and of `--file` / `--diff-base` scoping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// Every file below the lint root that `settings.ignore` does not exclude, including
    /// assets outside `settings.include`. This is what links may point at.
    pub inventory: BTreeSet<RepoPath>,
    /// Files to lint, sorted: included, inside the `--file` scope, and changed when a
    /// diff base was given.
    pub targets: Vec<RepoPath>,
    /// Change evidence the targets were narrowed with.
    pub diff: DiffScope,
    /// Changed paths of `frozen` scope inside the `--file` scope, sorted. Deleted and
    /// renamed-away paths stay listed, and whether `FRZ001` is enabled plays no part.
    pub frozen_changed: Vec<RepoPath>,
    /// `[[rules.registry]]` rules this run evaluates, each once on its index.
    ///
    /// The rule must apply to its index, and the index must be an indexed, included file
    /// inside the `--file` scope. Without a diff base that makes the index a target.
    /// Under one, the rule also runs when the index did not change but a path the index
    /// must list did: added, edited, deleted, or renamed, and whether or not it is a
    /// document. The index then receives the findings of this rule and of no other.
    pub registries: BTreeSet<CustomRuleId>,
}

impl Selection {
    /// Walks `root` and applies `request`, asking Git for changed paths when a diff base is set.
    pub fn select(
        root: &Path,
        policy: &CompiledPolicy,
        request: SelectionRequest<'_>,
    ) -> Result<Self, WorkspaceError> {
        let diff = match request.diff_base {
            None => DiffScope::NotRequested,
            Some(base) => DiffScope::Changed(GitContext::require(root)?.changed_files_since(base)?),
        };
        Self::with_diff(root, policy, request.files, diff)
    }

    /// Walks `root` and scopes it by `files` and already gathered change evidence.
    ///
    /// Ignore handling follows `[settings]` (`ignore`/`extend_ignore`), plus Git ignore
    /// rules (`.gitignore`, `.git/info/exclude`, and global Git excludes) when
    /// `settings.respect_gitignore` is `true` inside a Git repository. Hidden dotfiles,
    /// `.ignore` files, and symbolic links to directories are never skipped/followed on
    /// their own.
    pub fn with_diff(
        root: &Path,
        policy: &CompiledPolicy,
        files: &[String],
        diff: DiffScope,
    ) -> Result<Self, WorkspaceError> {
        let settings = &policy.settings;
        let inventory = walk(root, settings)?;
        let changed: Option<BTreeSet<&RepoPath>> = match &diff {
            DiffScope::NotRequested => None,
            DiffScope::Changed(paths) => Some(paths.iter().collect()),
        };
        let gitignored = match &changed {
            Some(paths) if settings.respect_gitignore => gitignored_changed(root, settings, paths)?,
            _ => BTreeSet::new(),
        };
        let files = explicit_files(root, files, changed.as_ref())?;
        let in_scope = |path: &RepoPath| {
            settings.is_included(path) && files.as_ref().is_none_or(|files| files.contains(path))
        };

        let targets = inventory
            .iter()
            .filter(|path| in_scope(path))
            .filter(|path| {
                changed
                    .as_ref()
                    .is_none_or(|changed| changed.contains(path))
            })
            .cloned()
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
        let registries = policy
            .custom_rules
            .iter()
            .filter_map(|custom| {
                let CustomRule::Registry(rule) = custom else {
                    return None;
                };
                let index = &rule.index;
                let eligible = inventory.contains(index)
                    && in_scope(index)
                    && policy.for_doc(index).custom_applies(custom);
                // Evidence is any changed path the settings and optional Git ignores do not
                // exclude: `include` and whether the path still exists play no part.
                let evidence = |path: &RepoPath| {
                    path == index
                        || (!settings.ignore_set.is_match(path)
                            && !gitignored.contains(path)
                            && rule.is_source(path))
                };
                let triggered = changed
                    .as_ref()
                    .is_none_or(|changed| changed.iter().any(|path| evidence(path)));
                (eligible && triggered).then(|| rule.header.id.clone())
            })
            .collect();
        Ok(Self {
            inventory,
            targets,
            diff,
            frozen_changed,
            registries,
        })
    }
}

/// Normalizes and deduplicates `--file` values; `None` when no value was given.
///
/// Each value must name a file on disk. A missing file is accepted only when it changed
/// since the diff base, which is how a deleted document is named.
fn explicit_files(
    root: &Path,
    inputs: &[String],
    changed: Option<&BTreeSet<&RepoPath>>,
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
        if !is_file && !changed.is_some_and(|changed| changed.contains(&path)) {
            return Err(WorkspaceError::MissingFile { path });
        }
        files.insert(path);
    }
    Ok(Some(files))
}

/// Shared `WalkBuilder` configuration for traversal and incremental Git-ignore checks.
///
/// Hidden files (such as `.github/`) and non-Git `.ignore` files stay unfiltered. When
/// `settings.respect_gitignore` is enabled inside a Git repository, `.gitignore`,
/// `.git/info/exclude` (including linked worktrees), and global Git excludes apply.
fn walk_builder(root: &Path, settings: &Settings) -> WalkBuilder {
    let mut builder = WalkBuilder::new(root);
    builder.standard_filters(false).follow_links(false);
    if settings.respect_gitignore {
        builder
            .current_dir(root)
            .parents(true)
            .git_ignore(true)
            .git_global(true)
            .git_exclude(true)
            .require_git(true);
    }
    builder
}

/// Subset of `changed` paths excluded by Git ignore rules, short-circuiting paths already
/// excluded by `settings.ignore_set` so pruned directories are never inspected.
fn gitignored_changed<'a>(
    root: &Path,
    settings: &Settings,
    changed: &BTreeSet<&'a RepoPath>,
) -> Result<BTreeSet<&'a RepoPath>, WorkspaceError> {
    let mut ignored = BTreeSet::new();
    let Some(mut matcher) = walk_builder(root, settings)
        .build_matchers()
        .into_iter()
        .next()
    else {
        return Ok(ignored);
    };
    for &path in changed {
        if settings.ignore_set.is_match(path) {
            continue;
        }
        let (verdict, err) = matcher.matched_with_errors(path.as_path(), false);
        if let Some(err) = err {
            return Err(WorkspaceError::Walk(err));
        }
        if verdict.is_ignore() {
            ignored.insert(path);
        }
    }
    Ok(ignored)
}

/// Lists every file below `root` that `settings.ignore` (and optional Git ignores) do not exclude.
fn walk(root: &Path, settings: &Settings) -> Result<BTreeSet<RepoPath>, WorkspaceError> {
    let root_error = |source| WorkspaceError::Root {
        root: root.to_path_buf(),
        source,
    };
    if !fs::metadata(root).map_err(root_error)?.is_dir() {
        return Err(root_error(io::ErrorKind::NotADirectory.into()));
    }

    let prune = settings.dir_prune_set.clone();
    let base = root.to_path_buf();
    let mut builder = walk_builder(root, settings);
    builder.filter_entry(move |entry| {
        // A name that is no repository path is kept, so the loop below reports it.
        let relative = entry.path().strip_prefix(&base).unwrap_or(entry.path());
        let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
        !(is_dir && RepoPath::from_path(relative).is_ok_and(|dir| prune.is_match(&dir)))
    });
    let walker = builder.build();

    let mut inventory = BTreeSet::new();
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
        let relative = entry.path().strip_prefix(root).unwrap_or(entry.path());
        let path =
            RepoPath::from_path(relative).map_err(|source| WorkspaceError::UnsupportedPath {
                path: entry.path().to_path_buf(),
                source,
            })?;
        if settings.ignore_set.is_match(&path) {
            continue;
        }
        // A symbolic link counts when it leads to a file; a dangling one names nothing.
        let is_file = file_type.is_file()
            || match fs::metadata(entry.path()) {
                Ok(metadata) => metadata.is_file(),
                Err(err) if is_absent(&err) => false,
                Err(source) => {
                    return Err(WorkspaceError::Io {
                        path: entry.path().to_path_buf(),
                        source,
                    });
                }
            };
        if is_file {
            inventory.insert(path);
        }
    }
    Ok(inventory)
}
