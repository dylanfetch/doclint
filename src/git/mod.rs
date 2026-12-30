//! Git adapter: work-tree discovery, batched ignore queries, change sets, and diff hunks.
//!
//! Every query about tracked paths runs `git` in the lint root with root-relative, NUL-delimited paths, so a
//! lint root nested inside a work tree needs no prefix arithmetic here. A query either
//! returns what Git reported or a [`GitError`]; a failed query never reads as "nothing
//! changed" or "nothing ignored". The queries are separate observations of a live work
//! tree, not one atomic snapshot.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;

use crate::diagnostic::RepoPath;

mod changes;
#[cfg(any(feature = "semantic", test))]
mod diff;

/// Which two states a hunk compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Comparison {
    /// Merge base of the diff base and `HEAD`, against `HEAD`.
    Committed,
    /// `HEAD` against the index.
    Staged,
    /// The index against the work tree.
    Unstaged,
    /// A file Git does not track, shown as added in full.
    #[cfg(any(feature = "semantic", test))]
    Untracked,
}

#[cfg(test)]
mod tests;

pub use changes::ChangedPaths;
#[cfg(feature = "semantic")]
pub use diff::Hunk;
#[cfg(feature = "semantic")]
pub(crate) use diff::{TextPair, text_hunks};

/// Failure of a Git query.
#[derive(Debug)]
pub enum GitError {
    /// `git` could not be started.
    Unavailable {
        /// Spawn failure.
        source: io::Error,
    },
    /// A Git query was requested for a directory outside any work tree.
    NotARepository {
        /// Lint root the query was requested for.
        root: PathBuf,
    },
    /// The diff base does not name a commit.
    InvalidBase {
        /// Base as requested.
        base: String,
    },
    /// Git exited with a status the query does not accept.
    Failed {
        /// Arguments Git was run with.
        command: String,
        /// Exit code, or `None` when a signal ended the process.
        status: Option<i32>,
        /// Git's diagnostic output.
        stderr: String,
    },
    /// Talking to the Git process, or reading a file on its behalf, failed.
    Io {
        /// What was being read or written.
        context: String,
        /// Underlying failure.
        source: io::Error,
    },
    /// Git succeeded but its output did not have the expected shape.
    Malformed {
        /// Arguments Git was run with.
        command: String,
        /// What was unexpected.
        detail: String,
    },
}

impl fmt::Display for GitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable { source } => write!(f, "cannot run `git`: {source}"),
            Self::NotARepository { root } => {
                write!(f, "`{}` is not inside a Git work tree", root.display())
            }
            Self::InvalidBase { base } => write!(f, "`{base}` does not name a commit"),
            Self::Failed {
                command,
                status,
                stderr,
            } => {
                let status = status.map_or_else(|| "a signal".to_owned(), |code| code.to_string());
                write!(f, "`git {command}` failed with {status}: {stderr}")
            }
            Self::Io { context, source } => write!(f, "{context}: {source}"),
            Self::Malformed { command, detail } => {
                write!(f, "unexpected `git {command}` output: {detail}")
            }
        }
    }
}

impl Error for GitError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Unavailable { source } | Self::Io { source, .. } => Some(source),
            Self::NotARepository { .. }
            | Self::InvalidBase { .. }
            | Self::Failed { .. }
            | Self::Malformed { .. } => None,
        }
    }
}

/// How Git's ignore rules classify one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IgnoreStatus {
    /// An ignore rule matches the path.
    Ignored,
    /// No ignore rule matches the path.
    NotIgnored,
    /// A parent directory is a symbolic link, so the work tree's rules do not reach the path.
    BeyondSymlink,
    /// A parent directory is a submodule, whose own repository decides.
    InSubmodule,
}

/// One entry queried against `git check-ignore`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct IgnoreQuery {
    /// Normalized path relative to the lint root.
    pub path: RepoPath,
    /// When `true`, query with a trailing `/` so directory-only rules (e.g., `build/`)
    /// match missing directories without inventing a synthetic child path.
    pub as_dir: bool,
}

impl IgnoreQuery {
    pub(crate) const fn path(path: RepoPath) -> Self {
        Self {
            path,
            as_dir: false,
        }
    }

    pub(crate) const fn dir(path: RepoPath) -> Self {
        Self { path, as_dir: true }
    }
}

/// Git work tree containing the lint root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitContext {
    root: PathBuf,
}

impl GitContext {
    /// Looks for the work tree containing `root`.
    ///
    /// `Ok(None)` means Git confirmed that `root` is outside any repository. Every other
    /// failure — `git` missing, an unreadable or corrupt repository, a bare repository —
    /// is an error, because it leaves the question unanswered.
    pub fn discover(root: &Path) -> Result<Option<Self>, GitError> {
        let args = ["rev-parse", "--is-inside-work-tree"];
        let (output, _) = collect(root, &args, None)?;
        if output.status.success() {
            let stdout = String::from_utf8(output.stdout)
                .map_err(|_| malformed(&args, "the work-tree flag is not UTF-8"))?;
            return match stdout.trim_end_matches(['\r', '\n']) {
                "true" => Ok(Some(Self {
                    root: root.to_path_buf(),
                })),
                "false" => Err(GitError::NotARepository {
                    root: root.to_path_buf(),
                }),
                other => Err(malformed(
                    &args,
                    &format!("unexpected `--is-inside-work-tree` value `{other}`"),
                )),
            };
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        // A broken `.git` pointer reports `not a git repository: <path>` and stays an error.
        if stderr.contains("not a git repository (or any") {
            return Ok(None);
        }
        Err(failed(&args, &output))
    }

    /// Like [`GitContext::discover`], for a query that cannot be answered without a repository.
    pub fn require(root: &Path) -> Result<Self, GitError> {
        Self::discover(root)?.ok_or_else(|| GitError::NotARepository {
            root: root.to_path_buf(),
        })
    }

    /// Top directory of the work tree.
    #[cfg(any(feature = "semantic", test))]
    fn top(&self) -> Result<PathBuf, GitError> {
        let args = ["rev-parse", "--show-cdup"];
        let stdout = run(&self.root, &args, None, &[0])?;
        let up = String::from_utf8(stdout).map_err(|_| malformed(&args, "it is not UTF-8"))?;
        Ok(self.root.join(up.trim_end_matches(['\r', '\n'])))
    }

    /// Lint root every query runs in.
    #[cfg(any(feature = "semantic", test))]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Starts a reusable batched `git check-ignore` classifier for this work tree.
    pub(crate) fn ignore_checker(&self) -> IgnoreChecker<'_> {
        IgnoreChecker {
            git: self,
            gitlinks: None,
            symlinks: BTreeMap::new(),
            statuses: BTreeMap::new(),
        }
    }

    /// Classifies `queries` (plain paths and/or trailing-slash directory spellings) in one
    /// `git check-ignore --stdin -z` call.
    pub(crate) fn check_ignore_queries(
        &self,
        queries: &[IgnoreQuery],
    ) -> Result<BTreeMap<IgnoreQuery, IgnoreStatus>, GitError> {
        let mut checker = self.ignore_checker();
        checker.classify(queries)?;
        Ok(checker.statuses)
    }

    /// Submodule directories recorded in the index, below the lint root.
    fn gitlinks(&self) -> Result<BTreeSet<RepoPath>, GitError> {
        let args = ["ls-files", "--stage", "-z"];
        let stdout = run(&self.root, &args, None, &[0])?;
        let mut gitlinks = BTreeSet::new();
        // Each record is `<mode> <object> <stage>\t<path>`.
        for record in nul_records(&stdout) {
            if !record.starts_with(b"160000 ") {
                continue;
            }
            let path = record
                .iter()
                .position(|&byte| byte == b'\t')
                .and_then(|tab| std::str::from_utf8(&record[tab + 1..]).ok())
                .and_then(|path| RepoPath::parse(path).ok())
                .ok_or_else(|| malformed(&args, "a submodule entry has no usable path"))?;
            gitlinks.insert(path);
        }
        Ok(gitlinks)
    }

    /// `true` when a parent directory of `path` (or `path` itself when `include_self` is
    /// `true`, as for trailing-slash directory queries) is a symbolic link on disk.
    ///
    /// Ancestors are inspected from the lint root outward so a symlink is recognized
    /// before descending through it into a target directory that may be unreadable.
    fn is_beyond_symlink(
        &self,
        path: &RepoPath,
        include_self: bool,
        cache: &mut BTreeMap<RepoPath, bool>,
    ) -> Result<bool, GitError> {
        let mut dirs: Vec<RepoPath> = ancestors(path).collect();
        dirs.reverse();
        if include_self {
            dirs.push(path.clone());
        }
        for dir in dirs {
            let is_symlink = if let Some(&known) = cache.get(&dir) {
                known
            } else {
                let on_disk = self.root.join(dir.as_path());
                let found = match fs::symlink_metadata(&on_disk) {
                    Ok(metadata) => metadata.file_type().is_symlink(),
                    Err(err) if is_absent(&err) => false,
                    Err(source) => {
                        return Err(GitError::Io {
                            context: format!("cannot inspect `{}`", on_disk.display()),
                            source,
                        });
                    }
                };
                cache.insert(dir, found);
                found
            };
            if is_symlink {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Resolves `base` to a commit ID, so later commands never see caller-controlled text.
    fn resolve_commit(&self, base: &str) -> Result<String, GitError> {
        let invalid = || GitError::InvalidBase {
            base: base.to_owned(),
        };
        // A leading `-` would be parsed as an option, and a NUL cannot be passed at all.
        if base.is_empty() || base.starts_with('-') || base.contains('\0') {
            return Err(invalid());
        }
        let spec = format!("{base}^{{commit}}");
        let args = ["rev-parse", "--verify", "--quiet", spec.as_str()];
        let (output, _) = collect(&self.root, &args, None)?;
        match output.status.code() {
            Some(0) => {
                let id = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                let is_object_id = id.len() >= 40 && id.bytes().all(|b| b.is_ascii_hexdigit());
                if is_object_id {
                    Ok(id)
                } else {
                    Err(malformed(&args, &format!("`{id}` is not a commit ID")))
                }
            }
            Some(1) => Err(invalid()),
            _ => Err(failed(&args, &output)),
        }
    }

    /// `<merge base>...HEAD` range for a validated `base`.
    fn range_since(&self, base: &str) -> Result<String, GitError> {
        Ok(format!("{}...HEAD", self.resolve_commit(base)?))
    }

    /// Runs the three tracked-file comparisons of `range` and the work tree.
    ///
    /// `leading` holds global Git options and the `diff` options, `pathspecs` an optional
    /// literal path filter. `visit` receives each comparison with its raw output.
    fn each_comparison(
        &self,
        range: &str,
        leading: &[&str],
        pathspecs: &[&str],
        mut visit: impl FnMut(Comparison, &[&str], &[u8]) -> Result<(), GitError>,
    ) -> Result<(), GitError> {
        let comparisons: [(Comparison, &[&str]); 3] = [
            (Comparison::Committed, &[range]),
            (Comparison::Staged, &["--cached"]),
            (Comparison::Unstaged, &[]),
        ];
        for (comparison, revisions) in comparisons {
            let mut args = [leading, revisions].concat();
            if !pathspecs.is_empty() {
                args.push("--");
                args.extend_from_slice(pathspecs);
            }
            let stdout = run(&self.root, &args, None, &[0])?;
            visit(comparison, &args, &stdout)?;
        }
        Ok(())
    }

    /// Untracked, non-ignored files below the lint root.
    fn untracked(&self) -> Result<Vec<RepoPath>, GitError> {
        let args = ["ls-files", "--others", "--exclude-standard", "-z"];
        let stdout = run(&self.root, &args, None, &[0])?;
        parse_paths(&args, &stdout)
    }
}

/// Reusable batched `git check-ignore` classifier for one [`GitContext`].
///
/// Fetches the index's submodule (`gitlink`) list lazily on the first non-empty batch
/// and reuses symlink-ancestor checks across follow-up batches.
pub(crate) struct IgnoreChecker<'a> {
    git: &'a GitContext,
    gitlinks: Option<BTreeSet<RepoPath>>,
    symlinks: BTreeMap<RepoPath, bool>,
    statuses: BTreeMap<IgnoreQuery, IgnoreStatus>,
}

impl IgnoreChecker<'_> {
    /// Classifies any queries in `queries` that have not been classified yet in at most
    /// one `git check-ignore --stdin -z` call.
    pub(crate) fn classify(&mut self, queries: &[IgnoreQuery]) -> Result<(), GitError> {
        let mut batch = Vec::new();
        let mut sent = BTreeSet::new();
        for query in queries {
            if self.statuses.contains_key(query) {
                continue;
            }
            let gitlinks = match &self.gitlinks {
                Some(gitlinks) => gitlinks,
                None => self.gitlinks.insert(self.git.gitlinks()?),
            };
            let status = if ancestors(&query.path).any(|dir| gitlinks.contains(&dir)) {
                IgnoreStatus::InSubmodule
            } else if self
                .git
                .is_beyond_symlink(&query.path, query.as_dir, &mut self.symlinks)?
            {
                IgnoreStatus::BeyondSymlink
            } else {
                // `./` keeps a leading `:` from being read as pathspec magic.
                batch.extend_from_slice(b"./");
                batch.extend_from_slice(query.path.as_str().as_bytes());
                if query.as_dir {
                    batch.push(b'/');
                }
                batch.push(0);
                sent.insert(query.clone());
                IgnoreStatus::NotIgnored
            };
            self.statuses.insert(query.clone(), status);
        }
        if batch.is_empty() {
            return Ok(());
        }

        // Exit 1 means "nothing ignored". `--literal-pathspecs` is unsupported here.
        let args = ["check-ignore", "--stdin", "-z"];
        let stdout = run(&self.git.root, &args, Some(&batch), &[0, 1])?;
        for record in nul_records(&stdout) {
            let status = std::str::from_utf8(record)
                .ok()
                .and_then(|echoed| echoed.strip_prefix("./"))
                .and_then(|echoed| {
                    let (trimmed, as_dir) = match echoed.strip_suffix('/') {
                        Some(path) => (path, true),
                        None => (echoed, false),
                    };
                    Some(IgnoreQuery {
                        path: RepoPath::parse(trimmed).ok()?,
                        as_dir,
                    })
                })
                .filter(|query| sent.contains(query))
                .and_then(|query| self.statuses.get_mut(&query))
                .ok_or_else(|| {
                    let echoed = String::from_utf8_lossy(record);
                    malformed(&args, &format!("`{echoed}` was not in the batch"))
                })?;
            *status = IgnoreStatus::Ignored;
        }
        Ok(())
    }

    /// Classified status of `query`, or `None` if it has not been queried yet.
    pub(crate) fn status(&self, query: &IgnoreQuery) -> Option<IgnoreStatus> {
        self.statuses.get(query).copied()
    }

    /// `true` when `(path, as_dir)` was classified as [`IgnoreStatus::Ignored`].
    pub(crate) fn is_ignored(&self, path: &RepoPath, as_dir: bool) -> bool {
        self.status(&IgnoreQuery {
            path: path.clone(),
            as_dir,
        }) == Some(IgnoreStatus::Ignored)
    }
}

/// Parent directories of `path`, nearest first.
fn ancestors(path: &RepoPath) -> impl Iterator<Item = RepoPath> {
    std::iter::successors(path.parent(), RepoPath::parent)
}

/// `true` for the two errors that mean a path does not exist.
pub(crate) fn is_absent(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// Non-empty NUL-terminated records of `-z` output.
fn nul_records(stdout: &[u8]) -> impl Iterator<Item = &[u8]> {
    stdout
        .split(|&byte| byte == 0)
        .filter(|record| !record.is_empty())
}

/// Parses `-z` path output into normalized root-relative paths.
fn parse_paths(args: &[&str], stdout: &[u8]) -> Result<Vec<RepoPath>, GitError> {
    nul_records(stdout)
        .map(|record| {
            let raw = String::from_utf8_lossy(record);
            std::str::from_utf8(record)
                .map_err(|_| malformed(args, &format!("path `{raw}` is not UTF-8")))
                .and_then(|path| {
                    RepoPath::parse(path).map_err(|err| malformed(args, &err.to_string()))
                })
        })
        .collect()
}

fn malformed(args: &[&str], detail: &str) -> GitError {
    GitError::Malformed {
        command: args.join(" "),
        detail: detail.to_owned(),
    }
}

fn failed(args: &[&str], output: &Output) -> GitError {
    GitError::Failed {
        command: args.join(" "),
        status: output.status.code(),
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    }
}

/// Runs `git` in `cwd` and returns its stdout when the exit code is one of `accepted`.
///
/// The exit status is judged before the stdin write result: when Git dies early, its own
/// diagnostic explains the broken pipe and is the error worth reporting.
fn run(
    cwd: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    accepted: &[i32],
) -> Result<Vec<u8>, GitError> {
    let (output, written) = collect(cwd, args, input)?;
    if !output
        .status
        .code()
        .is_some_and(|code| accepted.contains(&code))
    {
        return Err(failed(args, &output));
    }
    written.map_err(|source| GitError::Io {
        context: format!("cannot write to `git {}`", args.join(" ")),
        source,
    })?;
    Ok(output.stdout)
}

/// Runs `git` to completion, returning its output and the result of feeding `input`.
///
/// Stdin is fed and closed on its own thread while stdout and stderr are drained, so a
/// batch larger than the pipe buffers cannot deadlock.
fn collect(
    cwd: &Path,
    args: &[&str],
    input: Option<&[u8]>,
) -> Result<(Output, io::Result<()>), GitError> {
    let mut command = Command::new("git");
    command
        .args(args)
        .current_dir(cwd)
        // Untranslated diagnostics, and no inherited pathspec mode: `check-ignore`
        // rejects literal pathspecs and `--literal-pathspecs` is passed where it is wanted.
        .env("LC_ALL", "C")
        .env_remove("GIT_LITERAL_PATHSPECS")
        .env_remove("GIT_GLOB_PATHSPECS")
        .env_remove("GIT_NOGLOB_PATHSPECS")
        .env_remove("GIT_ICASE_PATHSPECS")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|source| {
        if cwd.is_dir() {
            GitError::Unavailable { source }
        } else {
            GitError::Io {
                context: format!("cannot run `git` in `{}`", cwd.display()),
                source,
            }
        }
    })?;

    let stdin = child.stdin.take();
    let (written, output) = thread::scope(|scope| {
        let writer = scope.spawn(move || match (stdin, input) {
            // Dropping the pipe at the end of this arm closes Git's stdin.
            (Some(mut pipe), Some(bytes)) => pipe.write_all(bytes),
            _ => Ok(()),
        });
        let output = child.wait_with_output();
        let written = writer
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("stdin writer thread panicked")));
        (written, output)
    });
    let output = output.map_err(|source| GitError::Io {
        context: format!("cannot read `git {}` output", args.join(" ")),
        source,
    })?;
    Ok((output, written))
}
