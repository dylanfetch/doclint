//! Changed-path evidence for `--diff-base`.

use std::collections::BTreeSet;

use super::{GitContext, GitError, malformed, nul_records, parse_paths};
use crate::diagnostic::RepoPath;

/// Mode Git records for a submodule, which is one entry at its directory.
const SUBMODULE: &str = "160000";

/// What differs from a diff base.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangedPaths {
    /// Every changed path, sorted.
    pub paths: Vec<RepoPath>,
    /// The paths among them where a submodule was added or removed, sorted. One that
    /// only moved to another commit is not listed.
    pub submodules: Vec<RepoPath>,
}

impl GitContext {
    /// Every path that differs between the merge base of `base` and the work tree.
    ///
    /// Unions four observations, each root-relative and NUL-delimited: committed
    /// (`base...HEAD`), staged (index against `HEAD`), unstaged (work tree against the
    /// index), and untracked non-ignored files. Renames are reported as a deletion plus an
    /// addition, so both endpoints and plain deletions are listed. A file staged with an
    /// edit and then restored on disk stays listed, because the index still differs.
    ///
    /// The result is sorted and free of duplicates. A bad `base`, a missing merge base, or
    /// any Git failure is an error, never an empty set.
    pub fn changed_files_since(&self, base: &str) -> Result<ChangedPaths, GitError> {
        let options = ["diff", "--relative", "--raw", "--no-renames", "-z"];
        let range = self.range_since(base)?;
        let (mut changed, mut submodules) = (BTreeSet::new(), BTreeSet::new());
        self.each_comparison(&range, &options, &[], |_, args, stdout| {
            // Each change is `:<old mode> <new mode> <old id> <new id> <status>`, then a path.
            let mut records = nul_records(stdout);
            while let Some(change) = records.next() {
                let modes = std::str::from_utf8(change).ok().and_then(|change| {
                    let mut fields = change.strip_prefix(':')?.split(' ');
                    Some((fields.next()?, fields.next()?))
                });
                let (Some((old, new)), Some(path)) = (modes, records.next()) else {
                    return Err(malformed(args, "a changed path has no mode or no name"));
                };
                let paths = parse_paths(args, path)?;
                if (old == SUBMODULE) != (new == SUBMODULE) {
                    submodules.extend(paths.iter().cloned());
                }
                changed.extend(paths);
            }
            Ok(())
        })?;
        changed.extend(self.untracked()?);
        Ok(ChangedPaths {
            paths: changed.into_iter().collect(),
            submodules: submodules.into_iter().collect(),
        })
    }
}
