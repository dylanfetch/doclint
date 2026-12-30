//! Unified diff hunks for Tier 3 `diff` mode.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::fs;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Write as _};
use std::path::{Component, Path, PathBuf};

use super::{Comparison, GitContext, GitError, collect, failed, malformed};
use crate::diagnostic::RepoPath;

/// Longest pathspec list, in bytes, passed to one `git diff` call.
const PATHSPEC_BUDGET: usize = 16 * 1024;

/// `git diff` with the options that fix the shape of every hunk, whatever the user
/// configured.
const HUNK_DIFF: [&str; 13] = [
    "-c",
    "core.quotePath=false",
    "--literal-pathspecs",
    "diff",
    "--relative",
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--no-renames",
    "--src-prefix=a/",
    "--dst-prefix=b/",
    "--unified=3",
    "--inter-hunk-context=0",
];

#[cfg(feature = "semantic")]
impl Comparison {
    /// Lowercase name of the comparison.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Committed => "committed",
            Self::Staged => "staged",
            Self::Unstaged => "unstaged",
            Self::Untracked => "untracked",
        }
    }
}

/// Line extent of one side of a hunk, as written in its `@@` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineRange {
    /// 1-based first line; `0` when `count` is `0` and the side is empty.
    pub start: usize,
    /// Number of lines the hunk covers on this side.
    pub count: usize,
}

/// One unified diff hunk of one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    /// States the hunk compares.
    pub comparison: Comparison,
    /// Extent in the older state.
    pub old: LineRange,
    /// Extent in the newer state.
    pub new: LineRange,
    /// Hunk text from its `@@` header through its last line; invalid UTF-8 is replaced.
    pub patch: String,
}

impl GitContext {
    /// Textual hunks of `paths` between the merge base of `base` and the work tree.
    ///
    /// Each path maps to its hunks in comparison order, three context lines each. A
    /// requested path with no entry has no textual change: it is unchanged, binary, or
    /// changed only in mode. Failed extraction is an error, never an empty map. User
    /// diff configuration (prefixes, colors, external drivers, text conversion, rename
    /// detection, path quoting) does not alter the output.
    pub fn diff_hunks(
        &self,
        base: &str,
        paths: &[RepoPath],
    ) -> Result<BTreeMap<RepoPath, Vec<Hunk>>, GitError> {
        let range = self.range_since(base)?;
        let wanted: BTreeSet<&RepoPath> = paths.iter().collect();
        let mut hunks = BTreeMap::new();
        let mut pending: Vec<&str> = Vec::new();
        let mut pending_bytes = 0;
        let mut paths = wanted.iter().map(|path| path.as_str()).peekable();
        while let Some(path) = paths.next() {
            pending_bytes += path.len() + 1;
            pending.push(path);
            if pending_bytes < PATHSPEC_BUDGET && paths.peek().is_some() {
                continue;
            }
            self.each_comparison(&range, &HUNK_DIFF, &pending, |comparison, args, stdout| {
                let patch = String::from_utf8_lossy(stdout);
                parse_patch(&patch, comparison, changed_file, &mut hunks)
                    .map_err(|detail| malformed(args, &detail))
            })?;
            pending.clear();
            pending_bytes = 0;
        }

        for path in self.untracked()? {
            if !wanted.contains(&path) {
                continue;
            }
            let on_disk = self.root().join(path.as_path());
            let bytes = fs::read(&on_disk).map_err(|source| GitError::Io {
                context: format!("cannot read untracked `{}`", on_disk.display()),
                source,
            })?;
            if let Some(hunk) = String::from_utf8(bytes).ok().and_then(|text| added(&text)) {
                hunks.entry(path).or_insert_with(Vec::new).push(hunk);
            }
        }
        Ok(hunks)
    }
}

/// Two versions of a text that is in no repository, and the file name they would have.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TextPair<'a> {
    /// Name without directories; it decides which Git attributes apply.
    pub name: &'a str,
    /// Text before the change; empty for a new file.
    pub old: &'a str,
    /// Text after the change; empty for a deleted file.
    pub new: &'a str,
}

/// Hunks between the two texts of each pair, in the order of `pairs`, as
/// [`GitContext::diff_hunks`] would cut them for a committed change.
///
/// One `git diff --no-index` compares all pairs, so it works outside a repository, and
/// inside the one that holds `root` the attributes for a file name or an extension apply, but
/// none tied to a directory, which can change or suppress the hunks of a real file. The
/// texts are written to a private temporary directory only, which is gone on return. A
/// pair without a textual change has no hunk; a failed comparison is an error.
pub(crate) fn text_hunks(root: &Path, pairs: &[TextPair<'_>]) -> Result<Vec<Vec<Hunk>>, GitError> {
    if pairs.is_empty() {
        return Ok(Vec::new());
    }
    let dir = PrivateDir::create().map_err(|source| GitError::Io {
        context: "cannot create a temporary directory".to_owned(),
        source,
    })?;
    for (number, pair) in pairs.iter().enumerate() {
        for (side, text) in [("a", pair.old), ("b", pair.new)] {
            let parent = dir.0.join(side).join(number.to_string());
            let written = fs::create_dir_all(&parent)
                .and_then(|()| staged_file(&parent, pair.name))
                .and_then(|mut file| file.write_all(text.as_bytes()));
            written.map_err(|source| GitError::Io {
                context: format!("cannot write `{}` to `{}`", pair.name, parent.display()),
                source,
            })?;
        }
    }

    let sides = [dir.0.join("a"), dir.0.join("b")];
    let [Some(old), Some(new)] = [sides[0].to_str(), sides[1].to_str()] else {
        return Err(GitError::Io {
            context: format!("cannot pass `{}` to Git", dir.0.display()),
            source: io::Error::new(io::ErrorKind::InvalidInput, "the path is not UTF-8"),
        });
    };
    let args = [&HUNK_DIFF[..], &["--no-index", "--", old, new]].concat();
    // Below the top directory, Git 2.51.1 and later finds no attributes for `--no-index`.
    let top = GitContext::discover(root)?
        .map(|git| git.top())
        .transpose()?;
    let (output, _) = collect(top.as_deref().unwrap_or(root), &args, None)?;
    match output.status.code() {
        // Git also exits 1 when it cannot read a file, and then prints no change.
        Some(1) if output.stdout.is_empty() => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = format!("a difference without a change {stderr}");
            return Err(malformed(&args, detail.trim_end()));
        }
        Some(0 | 1) => {}
        _ => return Err(failed(&args, &output)),
    }
    // The file name holds no `/`, quoted or not, so its directory is the number of the pair.
    let pair_of = |header: &str| {
        let number = header.rsplit('/').nth(1).and_then(|dir| dir.parse().ok());
        number
            .filter(|&number: &usize| number < pairs.len())
            .ok_or_else(|| unreadable(header))
    };
    let mut hunks = BTreeMap::new();
    let patch = String::from_utf8_lossy(&output.stdout);
    parse_patch(&patch, Comparison::Committed, pair_of, &mut hunks)
        .map_err(|detail| malformed(&args, &detail))?;
    let numbers = 0..pairs.len();
    Ok(numbers
        .map(|number| hunks.remove(&number).unwrap_or_default())
        .collect())
}

/// Creates the file `name` in `parent`. A name that is more than a file name on this host,
/// such as `C:a.md` on Windows, would leave `parent` and is refused.
fn staged_file(parent: &Path, name: &str) -> io::Result<fs::File> {
    let mut parts = Path::new(name).components();
    match (parts.next(), parts.next()) {
        (Some(Component::Normal(part)), None) if part == name => {
            fs::File::create_new(parent.join(name))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "it is not a plain file name on this system",
        )),
    }
}

/// New directory below the system's temporary one that only this user can read; removed
/// with everything in it when dropped.
#[derive(Debug)]
pub(super) struct PrivateDir(pub(super) PathBuf);

impl PrivateDir {
    /// Creates the directory exclusively, so an existing one is never used.
    pub(super) fn create() -> io::Result<Self> {
        const ATTEMPTS: u32 = 16;
        // Git runs in another directory, so a relative `TMPDIR` must not reach it.
        let parent = std::path::absolute(std::env::temp_dir())?;
        #[cfg_attr(not(unix), expect(unused_mut, reason = "only Unix sets a mode"))]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        let mut taken = io::Error::from(io::ErrorKind::AlreadyExists);
        for attempt in 0..ATTEMPTS {
            let unique = RandomState::new().hash_one((std::process::id(), attempt));
            let path = parent.join(format!("doclint-cases-{unique:016x}"));
            match builder.create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => taken = err,
                Err(err) => return Err(err),
            }
        }
        Err(taken)
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        // Nothing is left to report to, and the directory stays unreadable to others.
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Whole-file addition hunk for untracked `text`; `None` for empty or binary content.
fn added(text: &str) -> Option<Hunk> {
    if text.is_empty() || text.contains('\0') {
        return None;
    }
    let count = text.split_inclusive('\n').count();
    let mut patch = format!("@@ -0,0 +1,{count} @@\n");
    for line in text.split_inclusive('\n') {
        patch.push('+');
        patch.push_str(line);
    }
    if !text.ends_with('\n') {
        patch.push_str("\n\\ No newline at end of file\n");
    }
    Some(Hunk {
        comparison: Comparison::Untracked,
        old: LineRange { start: 0, count: 0 },
        new: LineRange { start: 1, count },
        patch,
    })
}

/// Hunk being read, with the body lines its header still promises.
struct OpenHunk {
    hunk: Hunk,
    old_left: usize,
    new_left: usize,
}

/// Splits `git diff` output into the hunks of each file, appending them to `out` under
/// the key that `file_of` reads from what follows `diff --git `.
///
/// Hunk body lines start with a space, `+`, `-`, or `\`, so a line starting with
/// `diff --git ` or `@@ ` always opens a new file or hunk.
pub(super) fn parse_patch<K: Ord + Clone + Display>(
    patch: &str,
    comparison: Comparison,
    file_of: impl Fn(&str) -> Result<K, String>,
    out: &mut BTreeMap<K, Vec<Hunk>>,
) -> Result<(), String> {
    let mut file: Option<K> = None;
    let mut open: Option<OpenHunk> = None;
    let mut close = |file: &Option<K>, open: Option<OpenHunk>| match (file, open) {
        (Some(file), Some(open)) if open.old_left == 0 && open.new_left == 0 => {
            out.entry(file.clone()).or_default().push(open.hunk);
            Ok(())
        }
        (Some(file), Some(_)) => Err(format!("a hunk of `{file}` is shorter than its header")),
        (None, Some(_)) => Err("a hunk precedes the first file header".to_owned()),
        (_, None) => Ok(()),
    };

    for line in patch.split_inclusive('\n') {
        let text = line.trim_end_matches(['\r', '\n']);
        if let Some(header) = text.strip_prefix("diff --git ") {
            close(&file, open.take())?;
            file = Some(file_of(header)?);
        } else if text.starts_with("diff --cc ") || text.starts_with("diff --combined ") {
            return Err(format!(
                "`{text}` is an unmerged path; resolve the merge before diffing"
            ));
        } else if text.starts_with("@@ ") {
            close(&file, open.take())?;
            let (old, new) =
                hunk_ranges(text).ok_or_else(|| format!("cannot read hunk header `{text}`"))?;
            open = Some(OpenHunk {
                old_left: old.count,
                new_left: new.count,
                hunk: Hunk {
                    comparison,
                    old,
                    new,
                    patch: line.to_owned(),
                },
            });
        } else if let Some(open) = &mut open {
            // `diff.suppressBlankEmpty` writes an empty context line with no leading space.
            let (old, new) = match line.as_bytes().first() {
                Some(b'+') => (0, 1),
                Some(b'-') => (1, 0),
                Some(b'\\') => (0, 0),
                _ => (1, 1),
            };
            open.old_left = open.old_left.saturating_sub(old);
            open.new_left = open.new_left.saturating_sub(new);
            open.hunk.patch.push_str(line);
        }
    }
    close(&file, open.take())
}

/// Root-relative file a header of [`GitContext::diff_hunks`] names.
pub(super) fn changed_file(header: &str) -> Result<RepoPath, String> {
    let named = header_path(header).ok_or_else(|| unreadable(header))?;
    RepoPath::parse(&named).map_err(|err| err.to_string())
}

fn unreadable(header: &str) -> String {
    format!("cannot read the path of header `diff --git {header}`")
}

/// Path named by a `diff --git a/<path> b/<path>` header.
///
/// With rename detection off both sides name the same path, which makes the split
/// unambiguous even when the path contains spaces.
fn header_path(header: &str) -> Option<String> {
    if header.starts_with('"') {
        let (old, rest) = unquote(header)?;
        let (new, rest) = unquote(rest.strip_prefix(' ')?)?;
        let path = old.strip_prefix("a/")?;
        return (rest.is_empty() && new.strip_prefix("b/")? == path).then(|| path.to_owned());
    }
    let sides = header.strip_prefix("a/")?;
    let len = sides.len().checked_sub(" b/".len())? / 2;
    let (path, new) = (sides.get(..len)?, sides.get(len..)?);
    (new.strip_prefix(" b/")? == path).then(|| path.to_owned())
}

/// Decodes one leading C-quoted string, returning it with the text after its closing quote.
fn unquote(quoted: &str) -> Option<(String, &str)> {
    let body = quoted.strip_prefix('"')?;
    let mut bytes = Vec::new();
    let mut chars = body.char_indices();
    while let Some((idx, c)) = chars.next() {
        match c {
            '"' => return Some((String::from_utf8(bytes).ok()?, &body[idx + 1..])),
            '\\' => match chars.next()?.1 {
                'a' => bytes.push(0x07),
                'b' => bytes.push(0x08),
                'f' => bytes.push(0x0c),
                'n' => bytes.push(b'\n'),
                'r' => bytes.push(b'\r'),
                't' => bytes.push(b'\t'),
                'v' => bytes.push(0x0b),
                first @ '0'..='3' => {
                    let digits = [first, chars.next()?.1, chars.next()?.1];
                    let value = digits
                        .iter()
                        .try_fold(0_u32, |acc, digit| Some(acc * 8 + digit.to_digit(8)?))?;
                    bytes.push(u8::try_from(value).ok()?);
                }
                literal @ ('"' | '\\') => bytes.push(u8::try_from(literal).ok()?),
                _ => return None,
            },
            other => bytes.extend_from_slice(other.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    None
}

/// Old and new extents of an `@@ -l,c +l,c @@` header; an omitted count is `1`.
fn hunk_ranges(header: &str) -> Option<(LineRange, LineRange)> {
    let (old, rest) = header.strip_prefix("@@ -")?.split_once(" +")?;
    let (new, _) = rest.split_once(" @@")?;
    let range = |text: &str| {
        let (start, count) = match text.split_once(',') {
            Some((start, count)) => (start.parse().ok()?, count.parse().ok()?),
            None => (text.parse().ok()?, 1),
        };
        Some(LineRange { start, count })
    };
    Some((range(old)?, range(new)?))
}
