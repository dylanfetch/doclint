//! Changed-path evidence for `--diff-base`.

use std::collections::{BTreeMap, BTreeSet};

use super::{GitContext, GitError, malformed, nul_records, parse_paths, run};
use crate::diagnostic::RepoPath;

/// Mode Git records for a submodule, which is one entry at its directory.
const SUBMODULE: &str = "160000";
/// Start of the modes Git records for a regular file.
const REGULAR_FILE: &str = "100";

/// What differs from a diff base.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangedPaths {
    /// Every changed path, sorted.
    pub paths: Vec<RepoPath>,
    /// The paths among them where a submodule was added or removed, sorted. One that
    /// only moved to another commit is not listed.
    pub submodules: Vec<RepoPath>,
    /// Object ID of the content each changed path had at the merge base. A path that was
    /// no regular file there has none.
    pub base_blobs: BTreeMap<RepoPath, String>,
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
        let options = [
            "diff",
            "--relative",
            "--raw",
            "--no-abbrev",
            "--no-renames",
            "-z",
        ];
        let range = self.range_since(base)?;
        let (mut changed, mut submodules) = (BTreeSet::new(), BTreeSet::new());
        let mut base_blobs = BTreeMap::new();
        self.each_comparison(&range, &options, &[], |_, args, stdout| {
            // Each change is `:<old mode> <new mode> <old id> <new id> <status>`, then a path.
            let mut records = nul_records(stdout);
            while let Some(change) = records.next() {
                let fields = std::str::from_utf8(change).ok().and_then(|change| {
                    let mut fields = change.strip_prefix(':')?.split(' ');
                    Some((fields.next()?, fields.next()?, fields.next()?))
                });
                let (Some((old, new, old_id)), Some(path)) = (fields, records.next()) else {
                    return Err(malformed(args, "a changed path has no mode or no name"));
                };
                let paths = parse_paths(args, path)?;
                if (old == SUBMODULE) != (new == SUBMODULE) {
                    submodules.extend(paths.iter().cloned());
                }
                for path in paths {
                    // Without an earlier record nothing before this comparison changed the
                    // path, so its older side is what the merge base has.
                    if old.starts_with(REGULAR_FILE) && !changed.contains(&path) {
                        base_blobs.insert(path.clone(), old_id.to_owned());
                    }
                    changed.insert(path);
                }
            }
            Ok(())
        })?;
        changed.extend(self.untracked()?);
        Ok(ChangedPaths {
            paths: changed.into_iter().collect(),
            submodules: submodules.into_iter().collect(),
            base_blobs,
        })
    }

    /// Text of the blobs `ids`, in order; invalid UTF-8 is replaced.
    pub fn read_blobs<'a>(
        &self,
        ids: impl IntoIterator<Item = &'a str>,
    ) -> Result<Vec<String>, GitError> {
        let mut requested = String::new();
        for id in ids {
            requested.push_str(id);
            requested.push('\n');
        }
        if requested.is_empty() {
            return Ok(Vec::new());
        }
        let args = ["cat-file", "--batch"];
        let stdout = run(&self.root, &args, Some(requested.as_bytes()), &[0])?;
        let mut rest = stdout.as_slice();
        requested
            .lines()
            .map(|id| {
                let (text, after) =
                    blob(rest, id).ok_or_else(|| malformed(&args, &format!("no blob `{id}`")))?;
                rest = after;
                Ok(String::from_utf8_lossy(text).into_owned())
            })
            .collect()
    }
}

/// Content of the blob `id`, which `batch` starts with as `<id> blob <size>`, a line
/// break, the content, and a line break, and what follows it.
fn blob<'a>(batch: &'a [u8], id: &str) -> Option<(&'a [u8], &'a [u8])> {
    let line_end = batch.iter().position(|&byte| byte == b'\n')?;
    let header = std::str::from_utf8(batch.get(..line_end)?).ok()?;
    let size = header.strip_prefix(id)?.strip_prefix(" blob ")?;
    let (text, after) = batch
        .get(line_end + 1..)?
        .split_at_checked(size.parse().ok()?)?;
    Some((text, after.strip_prefix(b"\n")?))
}
