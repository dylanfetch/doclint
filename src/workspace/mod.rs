//! Staged workspace loader shared by `check`, `check_memory` and `lint-rubric`.
//!
//! 1. [`Selection`] selects lint targets from the non-ignored [`Inventory`] and records
//!    changed and frozen paths under `--diff-base`. Nothing is
//!    parsed, so `--list-files` can stop here. Directories in which `settings.include` can
//!    match nothing are walked later, and only when something needs every file.
//! 2. [`PathIndex`] answers path questions over every non-ignored file: existence,
//!    file-or-directory, and Obsidian wikilink resolution.
//! 3. [`LoadedDocs`] loads targets in path order, resolves each document's links once
//!    into [`LinkOccurrence`]s, and loads the extra documents a command asks for.
//!
//! Every stage fails closed: an unreadable directory, file, or Git query is a
//! [`WorkspaceError`], never a smaller result. A symbolic link whose target cannot be
//! examined is kept apart as unresolved, and is that error for whatever depends on it.

use std::error::Error;
use std::fmt;
#[cfg(feature = "native")]
use std::io;
#[cfg(feature = "native")]
use std::path::PathBuf;
#[cfg(feature = "native")]
use std::sync::Arc;

#[cfg(not(feature = "native"))]
use crate::config::ConfigError;
use crate::diagnostic::{RepoPath, RepoPathError};
#[cfg(feature = "native")]
use crate::git::GitError;

mod docs;
mod exceptions;
mod index;
mod inventory;
mod links;
mod selection;

#[cfg(test)]
#[cfg(feature = "native")]
mod tests;

pub(crate) use docs::{BaseTexts, is_document, links_elsewhere};
pub use docs::{LoadedDoc, LoadedDocs};
#[cfg(feature = "semantic")]
pub(crate) use docs::{entity_members, semantic_peers};
pub use exceptions::InlineException;
pub(crate) use index::directories_of;
pub use index::{PathIndex, PathKind};
pub(crate) use inventory::{Inventory, Listing};
pub use links::{
    FileLocation, FileUrl, InvalidTarget, LinkBase, LinkOccurrence, LinkOrigin, LinkOutcome,
    OccurrenceKind, RepoTarget,
};
#[cfg(feature = "native")]
pub use selection::SelectionRequest;
#[cfg(feature = "native")]
pub(crate) use selection::files_without_extend_ignore;
pub use selection::{DiffScope, Selection};

/// Failure to select, index, or load the workspace.
#[derive(Debug)]
pub enum WorkspaceError {
    /// A snapshot key is not a valid repository path.
    SnapshotPath {
        /// Path as given in the snapshot.
        input: String,
        /// Why the path is rejected.
        source: RepoPathError,
    },
    /// A snapshot key spells a directory or relative marker instead of a file.
    SnapshotNotAFile {
        /// Path as given in the snapshot.
        input: String,
    },
    /// Two snapshot entries normalize to the same file path.
    DuplicateFile(RepoPath),
    /// One snapshot path is both a file and a parent directory of another file.
    FileAndDirectory(RepoPath),
    /// A config value cannot be evaluated without the `native` feature.
    #[cfg(not(feature = "native"))]
    Config(ConfigError),
    /// A selected document or required extra has no text.
    MissingText(RepoPath),
    /// A check of the whole tree selected no document, so it would pass unchecked.
    NoTargets {
        /// The `settings.include` globs.
        include: Vec<String>,
    },
    /// A check of the whole tree selected no document, but would without Git's ignore rules.
    #[cfg(feature = "native")]
    GitIgnoresTargets {
        /// The `settings.include` globs.
        include: Vec<String>,
    },
    /// The lint root is not a readable directory.
    #[cfg(feature = "native")]
    Root {
        /// Lint root as given.
        root: PathBuf,
        /// Why it cannot be walked.
        source: io::Error,
    },
    /// The directory walk hit an unreadable entry.
    #[cfg(feature = "native")]
    Walk(ignore::Error),
    /// A file below the lint root has a name no repository path can express.
    #[cfg(feature = "native")]
    UnsupportedPath {
        /// File as found on disk.
        path: PathBuf,
        /// Why the name is rejected.
        source: RepoPathError,
    },
    /// A `--file` value is not a path inside the lint root.
    #[cfg(feature = "native")]
    InvalidFile {
        /// Value as given.
        input: String,
        /// Why it is rejected.
        source: RepoPathError,
    },
    /// A `--file` value names no file on disk and no path changed since the diff base.
    #[cfg(feature = "native")]
    MissingFile {
        /// Normalized value.
        path: RepoPath,
    },
    /// Reading a file or its metadata failed.
    #[cfg(feature = "native")]
    Io {
        /// File or directory that was read.
        path: PathBuf,
        /// Underlying failure.
        source: io::Error,
    },
    /// A Git query failed.
    #[cfg(feature = "native")]
    Git(GitError),
    /// Listing the whole tree failed. Everything that needs the list gets this one error.
    #[cfg(feature = "native")]
    Deferred(Arc<WorkspaceError>),
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SnapshotPath { input, source } => {
                write!(f, "invalid snapshot path `{input}`: {source}")
            }
            Self::SnapshotNotAFile { input } => {
                write!(f, "invalid snapshot: expected a file path, got `{input}`")
            }
            Self::DuplicateFile(path) => write!(f, "invalid snapshot: duplicate file `{path}`"),
            Self::FileAndDirectory(path) => {
                write!(
                    f,
                    "invalid snapshot: `{path}` is both a file and a directory"
                )
            }
            #[cfg(not(feature = "native"))]
            Self::Config(source) => source.fmt(f),
            Self::MissingText(path) => write!(f, "missing required text for `{path}`"),
            Self::NoTargets { include } if include.is_empty() => {
                write!(
                    f,
                    "nothing to lint: `settings.include` lists no glob; add one, such as `**/*.md`"
                )
            }
            Self::NoTargets { include } => write!(
                f,
                "nothing to lint: no file that is not ignored matches `settings.include` (`{}`); correct \
                 the globs, or see whether `settings.ignore`, `settings.extend_ignore`, or \
                 `settings.respect_gitignore` leaves the files out",
                include.join("`, `")
            ),
            #[cfg(feature = "native")]
            Self::GitIgnoresTargets { include } => write!(
                f,
                "nothing to lint: Git ignores every file that `[settings]` would otherwise select \
                 (`include`: `{}`); set `respect_gitignore = false` under `[settings]` to lint them",
                include.join("`, `")
            ),
            #[cfg(feature = "native")]
            Self::Root { root, source } => {
                write!(f, "cannot lint `{}`: {source}", root.display())
            }
            #[cfg(feature = "native")]
            Self::Walk(source) => write!(f, "cannot walk the lint root: {source}"),
            #[cfg(feature = "native")]
            Self::UnsupportedPath { path, source } => {
                write!(f, "unsupported file name `{}`: {source}", path.display())
            }
            #[cfg(feature = "native")]
            Self::InvalidFile { input, source } => write!(f, "invalid `--file {input}`: {source}"),
            #[cfg(feature = "native")]
            Self::MissingFile { path } => write!(f, "`--file {path}` does not name a file"),
            #[cfg(feature = "native")]
            Self::Io { path, source } => write!(f, "cannot read `{}`: {source}", path.display()),
            #[cfg(feature = "native")]
            Self::Git(source) => source.fmt(f),
            #[cfg(feature = "native")]
            Self::Deferred(source) => source.fmt(f),
        }
    }
}

impl Error for WorkspaceError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            #[cfg(feature = "native")]
            Self::Root { source, .. } | Self::Io { source, .. } => Some(source),
            #[cfg(feature = "native")]
            Self::Walk(source) => Some(source),
            #[cfg(feature = "native")]
            Self::UnsupportedPath { source, .. } | Self::InvalidFile { source, .. } => Some(source),
            #[cfg(feature = "native")]
            Self::Git(source) => source.source(),
            #[cfg(feature = "native")]
            Self::Deferred(source) => source.source(),
            #[cfg(feature = "native")]
            Self::MissingFile { .. } | Self::GitIgnoresTargets { .. } => None,
            Self::SnapshotPath { source, .. } => Some(source),
            #[cfg(not(feature = "native"))]
            Self::Config(source) => Some(source),
            Self::SnapshotNotAFile { .. }
            | Self::DuplicateFile(_)
            | Self::FileAndDirectory(_)
            | Self::MissingText(_)
            | Self::NoTargets { .. } => None,
        }
    }
}

#[cfg(feature = "native")]
impl From<GitError> for WorkspaceError {
    fn from(source: GitError) -> Self {
        Self::Git(source)
    }
}
