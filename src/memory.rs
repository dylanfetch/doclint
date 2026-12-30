//! Complete snapshots. Exact lookups see all files, discovery sees only the filtered inventory.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::config::{CompiledPolicy, ConfigError, MountTarget, Settings};
use crate::diagnostic::RepoPath;
use crate::workspace::{
    DiffScope, Inventory, Listing, PathIndex, PathKind, Selection, WorkspaceError,
};
use crate::{CheckError, CheckReport, Collected, deterministic};

/// Entire current tree. Omit a previously present file to delete it.
#[derive(Debug, Default, Clone)]
pub struct MemorySnapshot {
    /// Repository-relative paths and UTF-8 contents, including required extras.
    pub documents: BTreeMap<String, String>,
    /// Paths available for existence checks only. Selected or required text must be in documents.
    pub assets: Vec<String>,
}

/// Inputs to a deterministic, read-only snapshot check.
#[derive(Debug, Default, Clone)]
pub struct MemoryCheckOptions {
    /// Configuration text. Empty uses defaults. No config file is discovered.
    pub config_toml: String,
}

/// Check one complete snapshot without disk, Git, or Tier 3 access.
///
/// All paths must normalize to distinct files within the tree. External mount targets
/// are rejected even when unused. A tree in which `settings.include` selects no document
/// is an error. Findings, including failures, are successful reports.
pub fn check_memory(
    snapshot: MemorySnapshot,
    options: &MemoryCheckOptions,
) -> Result<CheckReport, CheckError> {
    let policy = CompiledPolicy::compile(&options.config_toml, Path::new("."))?;
    for mount in &policy.settings.file_url_roots {
        if matches!(mount.target, MountTarget::External(_)) {
            return Err(ConfigError::external_mount_unavailable(&mount.prefix).into());
        }
    }
    let files = MemoryFiles::new(snapshot)?;
    let mut selection = Selection::from_inventory(
        &policy,
        Inventory::complete(files.listing(&policy.settings)),
        None,
        DiffScope::NotRequested,
        &BTreeSet::new(),
    )?;
    selection.require_targets(&policy)?;
    let index = PathIndex::memory(files, std::mem::take(&mut selection.inventory));
    let checked = deterministic(&policy, &selection, &index, None)?;
    Ok(Collected {
        files: selection.targets.len(),
        findings: checked.findings,
        excused: checked.excused,
        skipped_links: checked.skipped_links,
        exempted_paths: checked.exempted_paths,
        // A snapshot check has no Tier 3 to opt into.
        skipped_semantic_rules: 0,
        #[cfg(feature = "semantic")]
        semantic: None,
    }
    .sorted()
    .into_report())
}

#[derive(Debug, Clone)]
pub(crate) struct MemoryFiles {
    documents: BTreeMap<RepoPath, String>,
    assets: BTreeSet<RepoPath>,
    directories: BTreeSet<RepoPath>,
}

fn file_path(raw: &str) -> Result<RepoPath, WorkspaceError> {
    if matches!(raw.rsplit(['/', '\\']).next(), Some("" | "." | "..")) {
        return Err(WorkspaceError::SnapshotNotAFile {
            input: raw.to_owned(),
        });
    }
    RepoPath::parse(raw).map_err(|source| WorkspaceError::SnapshotPath {
        input: raw.to_owned(),
        source,
    })
}

impl MemoryFiles {
    fn new(snapshot: MemorySnapshot) -> Result<Self, WorkspaceError> {
        let mut documents = BTreeMap::new();
        let mut assets = BTreeSet::new();
        for (raw, text) in snapshot.documents {
            let path = file_path(&raw)?;
            if documents.insert(path.clone(), text).is_some() {
                return Err(WorkspaceError::DuplicateFile(path));
            }
        }
        for raw in snapshot.assets {
            let path = file_path(&raw)?;
            if documents.contains_key(&path) || !assets.insert(path.clone()) {
                return Err(WorkspaceError::DuplicateFile(path));
            }
        }
        let mut directories = BTreeSet::new();
        for file in documents.keys().chain(&assets) {
            for dir in std::iter::successors(file.parent(), RepoPath::parent) {
                if documents.contains_key(&dir) || assets.contains(&dir) {
                    return Err(WorkspaceError::FileAndDirectory(dir));
                }
                if !directories.insert(dir) {
                    break;
                }
            }
        }
        Ok(Self {
            documents,
            assets,
            directories,
        })
    }

    fn listing(&self, settings: &Settings) -> Listing {
        let files = self
            .documents
            .keys()
            .chain(&self.assets)
            .filter(|path| {
                !settings.ignore_set.is_match(path)
                    && !std::iter::successors(path.parent(), RepoPath::parent)
                        .any(|dir| settings.dir_prune_set.is_match(&dir))
            })
            .cloned()
            .collect();
        Listing::new(files, BTreeSet::new())
    }

    pub(crate) fn kind(&self, path: &RepoPath) -> PathKind {
        if self.documents.contains_key(path) || self.assets.contains(path) {
            PathKind::File
        } else if self.directories.contains(path) {
            PathKind::Directory
        } else {
            PathKind::Missing
        }
    }

    pub(crate) fn text(&self, path: &RepoPath) -> Result<&str, WorkspaceError> {
        self.documents
            .get(path)
            .map(String::as_str)
            .ok_or_else(|| WorkspaceError::MissingText(path.clone()))
    }
}
