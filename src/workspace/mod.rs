//! Staged workspace loader shared by `check` and `lint-rubric`.
//!
//! 1. [`Selection`] walks the lint root once and decides which files are lint targets,
//!    which changed under `--diff-base`, and which changed paths are frozen. Nothing is
//!    parsed, so `--list-files` can stop here.
//! 2. [`PathIndex`] answers path questions over every non-ignored file: existence,
//!    file-or-directory, and Obsidian wikilink resolution.
//! 3. [`LoadedDocs`] parses the targets in parallel, resolves each document's links once
//!    into [`LinkOccurrence`]s, and loads the extra documents a command asks for.
//!
//! Every stage fails closed: an unreadable directory, file, or Git query is a
//! [`WorkspaceError`], never a smaller result.

use std::error::Error;
use std::fmt;
use std::io;
use std::path::PathBuf;

use crate::diagnostic::{RepoPath, RepoPathError};
use crate::git::GitError;

mod docs;
mod index;
mod links;
mod selection;

#[cfg(test)]
mod tests;

pub use docs::{LoadedDoc, LoadedDocs};
#[cfg(feature = "semantic")]
pub(crate) use docs::{entity_members, semantic_peers};
pub(crate) use docs::{is_document, links_elsewhere};
pub use index::{PathIndex, PathKind, WikiMatch};
pub use links::{
    FileLocation, FileUrl, InvalidTarget, LinkOccurrence, LinkOrigin, LinkOutcome, OccurrenceKind,
    RepoTarget, resolve_links,
};
pub use selection::{DiffScope, Selection, SelectionRequest};

/// Failure to select, index, or load the workspace.
#[derive(Debug)]
pub enum WorkspaceError {
    /// The lint root is not a readable directory.
    Root {
        /// Lint root as given.
        root: PathBuf,
        /// Why it cannot be walked.
        source: io::Error,
    },
    /// The directory walk hit an unreadable entry.
    Walk(ignore::Error),
    /// A file below the lint root has a name no repository path can express.
    UnsupportedPath {
        /// File as found on disk.
        path: PathBuf,
        /// Why the name is rejected.
        source: RepoPathError,
    },
    /// A `--file` value is not a path inside the lint root.
    InvalidFile {
        /// Value as given.
        input: String,
        /// Why it is rejected.
        source: RepoPathError,
    },
    /// A `--file` value names no file on disk and no path changed since the diff base.
    MissingFile {
        /// Normalized value.
        path: RepoPath,
    },
    /// Reading a file or its metadata failed.
    Io {
        /// File or directory that was read.
        path: PathBuf,
        /// Underlying failure.
        source: io::Error,
    },
    /// A Git query failed.
    Git(GitError),
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Root { root, source } => {
                write!(f, "cannot lint `{}`: {source}", root.display())
            }
            Self::Walk(source) => write!(f, "cannot walk the lint root: {source}"),
            Self::UnsupportedPath { path, source } => {
                write!(f, "unsupported file name `{}`: {source}", path.display())
            }
            Self::InvalidFile { input, source } => write!(f, "invalid `--file {input}`: {source}"),
            Self::MissingFile { path } => write!(f, "`--file {path}` does not name a file"),
            Self::Io { path, source } => write!(f, "cannot read `{}`: {source}", path.display()),
            Self::Git(source) => source.fmt(f),
        }
    }
}

impl Error for WorkspaceError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Root { source, .. } | Self::Io { source, .. } => Some(source),
            Self::Walk(source) => Some(source),
            Self::UnsupportedPath { source, .. } | Self::InvalidFile { source, .. } => Some(source),
            Self::Git(source) => source.source(),
            Self::MissingFile { .. } => None,
        }
    }
}

impl From<GitError> for WorkspaceError {
    fn from(source: GitError) -> Self {
        Self::Git(source)
    }
}
