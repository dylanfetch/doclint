//! Stage 2: path lookups and wikilink resolution over the non-ignored inventory.

use std::collections::BTreeSet;
#[cfg(feature = "native")]
use std::fs;
#[cfg(feature = "native")]
use std::path::{Path, PathBuf};

use super::WorkspaceError;
use super::inventory::{Inventory, Listing};
use crate::diagnostic::{RepoPath, RepoPathError};
#[cfg(feature = "native")]
use crate::git::is_absent;

use crate::memory::MemoryFiles;

/// What a repository path names in the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathKind {
    /// A file, or a symbolic link to one.
    File,
    /// A directory, or a symbolic link to one.
    Directory,
    /// Nothing.
    Missing,
}

/// Result of resolving a wikilink target against the vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WikiMatch {
    /// Matching files, best first; never empty and free of duplicates.
    Candidates(Vec<RepoPath>),
    /// No file matches; holds the normalized target path when it parsed as one.
    Unresolved(Option<RepoPath>),
    /// The target climbs above the lint root.
    EscapesRoot,
}

#[derive(Debug, Clone)]
enum Source {
    Memory(MemoryFiles),
    #[cfg(feature = "native")]
    Disk(PathBuf),
}

/// Path lookups over every non-ignored file below the lint root.
#[derive(Debug, Clone)]
pub struct PathIndex {
    source: Source,
    inventory: Inventory,
}

impl PathIndex {
    /// Indexes `inventory`, the non-ignored files below `root`.
    #[cfg(feature = "native")]
    pub fn new(root: &Path, inventory: Inventory) -> Self {
        Self {
            source: Source::Disk(root.to_path_buf()),
            inventory,
        }
    }

    pub(crate) const fn memory(files: MemoryFiles, inventory: Inventory) -> Self {
        Self {
            source: Source::Memory(files),
            inventory,
        }
    }

    /// Only disk-backed runs may gather Git evidence.
    #[cfg(feature = "native")]
    pub(crate) fn disk_root(&self) -> Option<&Path> {
        match &self.source {
            Source::Memory(_) => None,
            Source::Disk(root) => Some(root),
        }
    }

    /// Map in input order, so parallel disk runs and sequential snapshots agree on errors.
    pub(crate) fn map_ordered<T: Sync, U: Send>(
        &self,
        items: &[T],
        f: impl Fn(&T) -> U + Sync + Send,
    ) -> Vec<U> {
        match &self.source {
            Source::Memory(_) => items.iter().map(f).collect(),
            #[cfg(feature = "native")]
            Source::Disk(_) => {
                use rayon::prelude::*;
                items.par_iter().map(f).collect()
            }
        }
    }

    pub(super) fn read_text(&self, path: &RepoPath) -> Result<String, WorkspaceError> {
        match &self.source {
            Source::Memory(files) => files.text(path).map(str::to_owned),
            #[cfg(feature = "native")]
            Source::Disk(root) => {
                let path = root.join(path.as_path());
                fs::read_to_string(&path).map_err(|source| WorkspaceError::Io { path, source })
            }
        }
    }

    /// Every indexed file, for suggestions and globs that may reach the whole tree. Walks
    /// it first when the run has not yet; see [`Inventory::full`].
    pub fn full(&self) -> Result<&Listing, WorkspaceError> {
        self.inventory.full()
    }

    /// `true` for an indexed file.
    #[cfg(feature = "semantic")]
    pub(crate) fn contains(&self, path: &RepoPath) -> Result<bool, WorkspaceError> {
        self.inventory.contains(path)
    }

    /// Indexed files `wanted` accepts, sorted. An unresolved link it accepts is examined
    /// again, and the lookup fails when that is still impossible.
    pub(crate) fn files_matching(
        &self,
        wanted: impl Fn(&RepoPath) -> bool,
    ) -> Result<Vec<&RepoPath>, WorkspaceError> {
        let mut matching = Vec::new();
        let files = self.full()?.files_and_unresolved();
        for path in files.filter(|path| wanted(path)) {
            if self.is_indexed_file(path)? {
                matching.push(path);
            }
        }
        Ok(matching)
    }

    /// Directories `wanted` accepts that hold an indexed file at any depth, sorted. They
    /// are derived from the indexed files, so an empty, ignored, or symlinked directory is
    /// none. A directory that may hold nothing but unresolved links has them examined
    /// again, and the lookup fails when that is still impossible.
    pub(crate) fn directories_matching(
        &self,
        wanted: impl Fn(&RepoPath) -> bool,
    ) -> Result<BTreeSet<RepoPath>, WorkspaceError> {
        let listing = self.full()?;
        let known = listing.directories().iter();
        let mut dirs: BTreeSet<RepoPath> = known.filter(|dir| wanted(dir)).cloned().collect();
        for link in &listing.unresolved {
            let mut uncertain = directories_of([link]);
            uncertain.retain(|dir| !dirs.contains(dir) && wanted(dir));
            if !uncertain.is_empty() && self.is_indexed_file(link)? {
                dirs.append(&mut uncertain);
            }
        }
        Ok(dirs)
    }

    /// See [`Inventory::walked_everything`].
    #[cfg(all(test, feature = "native"))]
    pub(super) fn walked_everything(&self) -> bool {
        self.inventory.walked_everything()
    }

    /// `true` for a link whose target the walk could not examine.
    pub(super) fn is_unresolved(&self, path: &RepoPath) -> Result<bool, WorkspaceError> {
        self.inventory.is_unresolved(path)
    }

    /// `true` for an indexed file. Only an unresolved link is looked up on disk, and one
    /// that still cannot be examined is an error.
    fn is_indexed_file(&self, path: &RepoPath) -> Result<bool, WorkspaceError> {
        Ok(self.inventory.contains(path)?
            || (self.is_unresolved(path)? && self.kind(path)? == PathKind::File))
    }

    /// First indexed spelling in declaration order. Speculative alternatives never
    /// probe the filesystem, even for ignored paths. The one exception is an unresolved
    /// link that comes before every indexed spelling: whether it wins must be known.
    /// A spelling in a directory the first walk left out has the whole tree walked.
    pub(super) fn first_indexed(
        &self,
        candidates: impl Iterator<Item = Result<RepoPath, RepoPathError>>,
    ) -> Result<Option<RepoPath>, WorkspaceError> {
        for path in candidates.flatten() {
            if self.is_indexed_file(&path)? {
                return Ok(Some(path));
            }
        }
        Ok(None)
    }

    /// What `path` names, consulting the source for anything outside the indexed files.
    ///
    /// Ignored files and directories therefore still exist as link targets. Only a path
    /// that is truly absent is [`PathKind::Missing`]; an unreadable one is an error.
    #[cfg_attr(
        not(feature = "native"),
        expect(
            clippy::unnecessary_wraps,
            reason = "Disk metadata failures propagate through this shared lookup"
        )
    )]
    pub fn kind(&self, path: &RepoPath) -> Result<PathKind, WorkspaceError> {
        if self.inventory.near().files.contains(path) {
            return Ok(PathKind::File);
        }
        match &self.source {
            Source::Memory(files) => Ok(files.kind(path)),
            #[cfg(feature = "native")]
            Source::Disk(root) => {
                let on_disk = root.join(path.as_path());
                match fs::metadata(&on_disk) {
                    Ok(metadata) if metadata.is_dir() => Ok(PathKind::Directory),
                    Ok(_) => Ok(PathKind::File),
                    Err(err) if is_absent(&err) => Ok(PathKind::Missing),
                    // A directory may list a file and still not let it be examined.
                    Err(_) if self.inventory.contains(path)? => Ok(PathKind::File),
                    Err(source) => Err(WorkspaceError::Io {
                        path: on_disk,
                        source,
                    }),
                }
            }
        }
    }

    /// Resolves the file part of a wikilink written in `source`.
    ///
    /// A target is tried as written and with `.md` appended:
    /// 1. `./` and `../` targets resolve against the directory of `source` only.
    /// 2. A path from the lint root wins outright; a leading `/` allows nothing else.
    /// 3. Otherwise every file whose path ends with the target matches, so a bare name
    ///    finds a note in any directory. Nearer files (fewer directory steps from
    ///    `source`) come first, then path order.
    ///
    /// A target that climbs above the lint root never falls back to its file name.
    ///
    /// Fails when the best match is an unresolved link. Behind a better match such a link
    /// is left out.
    pub fn resolve_wikilink(
        &self,
        source: &RepoPath,
        target: &str,
    ) -> Result<WikiMatch, WorkspaceError> {
        let unified = target.replace('\\', "/");
        let (resolved, exact_only) = if unified.starts_with("./") || unified.starts_with("../") {
            (source.resolve_relative(&unified), true)
        } else {
            let from_root = unified.trim_start_matches('/');
            (RepoPath::parse(from_root), from_root.len() != unified.len())
        };
        let named = match resolved {
            Ok(named) => named,
            Err(RepoPathError::EscapesRoot(_)) => return Ok(WikiMatch::EscapesRoot),
            Err(_) => return Ok(WikiMatch::Unresolved(None)),
        };
        let with_extension = RepoPath::parse(&format!("{named}.md"));
        let spellings: Vec<RepoPath> = [Ok(named), with_extension].into_iter().flatten().collect();

        let mut candidates = Vec::new();
        for spelling in &spellings {
            if self.inventory.contains(spelling)? || self.is_unresolved(spelling)? {
                candidates.push(spelling.clone());
            }
        }
        if let Some(leaf) = spellings
            .first()
            .map(RepoPath::file_name)
            .filter(|_| !exact_only)
        {
            let ends_with = |path: &RepoPath, spelling: &RepoPath| {
                let dirs = path.as_str().strip_suffix(spelling.as_str());
                dirs.is_some_and(|dirs| dirs.ends_with('/'))
            };
            let mut suffixed: Vec<&RepoPath> = self
                .full()?
                .named_or_markdown_stem(leaf)
                .filter(|path| spellings.iter().any(|spelling| ends_with(path, spelling)))
                .collect();
            suffixed.sort_by_key(|&path| (distance(source, path), path));
            suffixed.dedup();
            candidates.extend(suffixed.into_iter().cloned());
        }
        let mut files = Vec::with_capacity(candidates.len());
        for path in candidates {
            let is_file = if files.is_empty() {
                self.is_indexed_file(&path)?
            } else {
                self.inventory.contains(&path)?
            };
            if is_file {
                files.push(path);
            }
        }
        Ok(if files.is_empty() {
            WikiMatch::Unresolved(spellings.into_iter().next())
        } else {
            WikiMatch::Candidates(files)
        })
    }
}

/// Every directory below the lint root that holds one of `files` at any depth.
pub(crate) fn directories_of<'a>(
    files: impl IntoIterator<Item = &'a RepoPath>,
) -> BTreeSet<RepoPath> {
    let mut dirs = BTreeSet::new();
    for file in files {
        for dir in std::iter::successors(file.parent(), RepoPath::parent) {
            if !dirs.insert(dir) {
                break;
            }
        }
    }
    dirs
}

/// `true` for a `.md` file, the only kind an extensionless wikilink can name.
pub(super) fn is_markdown(path: &RepoPath) -> bool {
    path.extension() == Some("md")
}

/// Directory steps between the directories of two files: up from `from`, then down to `to`.
fn distance(from: &RepoPath, to: &RepoPath) -> usize {
    let mut from_dirs = from.parent_str().into_iter().flat_map(|dir| dir.split('/'));
    let mut to_dirs = to.parent_str().into_iter().flat_map(|dir| dir.split('/'));
    loop {
        match (from_dirs.next(), to_dirs.next()) {
            (Some(a), Some(b)) if a == b => {}
            (Some(_), Some(_)) => return 2 + from_dirs.count() + to_dirs.count(),
            (Some(_), None) => return 1 + from_dirs.count(),
            (None, Some(_)) => return 1 + to_dirs.count(),
            (None, None) => return 0,
        }
    }
}

#[cfg(test)]
mod distance_tests {
    use super::*;

    #[test]
    fn directory_distance_counts_steps_across_shared_prefix() {
        let p = |raw: &str| RepoPath::parse(raw).expect("valid repo path");
        assert_eq!(distance(&p("a.md"), &p("b.md")), 0);
        assert_eq!(distance(&p("docs/a.md"), &p("docs/b.md")), 0);
        assert_eq!(distance(&p("docs/a.md"), &p("docs/sub/b.md")), 1);
        assert_eq!(distance(&p("docs/a/x.md"), &p("docs/b/c/y.md")), 3);
        assert_eq!(distance(&p("a/b/c.md"), &p("top.md")), 2);
        assert_eq!(distance(&p("top.md"), &p("a/b/c.md")), 2);
    }
}
