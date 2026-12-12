//! Changed-path evidence for `--diff-base`.

use std::collections::BTreeSet;

use super::{GitContext, GitError, parse_paths};
use crate::diagnostic::RepoPath;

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
    pub fn changed_files_since(&self, base: &str) -> Result<Vec<RepoPath>, GitError> {
        let options = ["diff", "--relative", "--name-only", "--no-renames", "-z"];
        let range = self.range_since(base)?;
        let mut changed = BTreeSet::new();
        self.each_comparison(&range, &options, &[], |_, args, stdout| {
            changed.extend(parse_paths(args, stdout)?);
            Ok(())
        })?;
        changed.extend(self.untracked()?);
        Ok(changed.into_iter().collect())
    }
}
