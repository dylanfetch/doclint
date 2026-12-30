//! Keeps a Tier 3 run inside the lint root.
//!
//! `settings.semantic.enabled` lets a checkout start a run that nobody asked for on the
//! command line. Git can store a symbolic link, so without these checks a checkout could
//! send a file from elsewhere on the machine, or have the cache write to one.

use std::collections::BTreeSet;
use std::error::Error;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::cache::CACHE_FILE;
use super::context::Item;
use crate::diagnostic::RepoPath;

/// Why a Tier 3 run refuses to start in this lint root.
#[derive(Debug)]
pub enum ConfineError {
    /// A document the run would send is a file outside the lint root.
    Document(RepoPath),
    /// The real path of a document or of the lint root could not be determined.
    Unresolved {
        /// Path that was examined.
        path: PathBuf,
        /// Underlying failure.
        source: io::Error,
    },
    /// The cache file or a directory that holds it is a symbolic link.
    Cache(PathBuf),
}

impl fmt::Display for ConfineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Document(path) => write!(
                f,
                "nothing was sent: `{path}` leads to a file outside the lint root, which a \
                 semantic rule must not send; leave it out with `extend_ignore` in `[settings]`"
            ),
            Self::Unresolved { path, source } => write!(
                f,
                "nothing was sent: cannot tell whether `{}` is inside the lint root: {source}",
                path.display()
            ),
            Self::Cache(path) => write!(
                f,
                "nothing was sent: `{}` is a symbolic link, and the decision cache must not \
                 be written through one; remove the link",
                path.display()
            ),
        }
    }
}

impl Error for ConfineError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Unresolved { source, .. } => Some(source),
            Self::Document(_) | Self::Cache(_) => None,
        }
    }
}

/// Fails when a document `items` would send is really a file outside `root`.
pub(crate) fn require_documents_inside(
    root: &Path,
    items: &[Item<'_>],
) -> Result<(), ConfineError> {
    let real = |path: PathBuf| {
        fs::canonicalize(&path).map_err(|source| ConfineError::Unresolved { path, source })
    };
    let documents: BTreeSet<&RepoPath> = items.iter().flat_map(|item| item.input.paths()).collect();
    if documents.is_empty() {
        return Ok(());
    }
    let real_root = real(root.to_path_buf())?;
    for path in documents {
        if !real(root.join(path.as_path()))?.starts_with(&real_root) {
            return Err(ConfineError::Document(path.clone()));
        }
    }
    Ok(())
}

/// Fails when the decision cache below `root`, or a directory that holds it, is a symbolic
/// link. A part that is missing or cannot be examined is left to the cache itself.
pub(crate) fn require_own_cache(root: &Path) -> Result<(), ConfineError> {
    let mut path = root.to_path_buf();
    for part in Path::new(CACHE_FILE) {
        path.push(part);
        if path.is_symlink() {
            return Err(ConfineError::Cache(path));
        }
    }
    Ok(())
}
