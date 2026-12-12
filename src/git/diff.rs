//! Unified diff hunks for Tier 3 `diff` mode.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use super::{GitContext, GitError, malformed};
use crate::diagnostic::RepoPath;

/// Longest pathspec list, in bytes, passed to one `git diff` call.
const PATHSPEC_BUDGET: usize = 16 * 1024;

/// Which two states a hunk compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Comparison {
    /// Merge base of the diff base and `HEAD`, against `HEAD`.
    Committed,
    /// `HEAD` against the index.
    Staged,
    /// The index against the work tree.
    Unstaged,
    /// A file Git does not track, shown as added in full.
    Untracked,
}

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
        let options = [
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
        let mut pending: Vec<&str> = Vec::new();
        let mut pending_bytes = 0;
        let mut paths = wanted.iter().map(|path| path.as_str()).peekable();
        while let Some(path) = paths.next() {
            pending_bytes += path.len() + 1;
            pending.push(path);
            if pending_bytes < PATHSPEC_BUDGET && paths.peek().is_some() {
                continue;
            }
            self.each_comparison(&range, &options, &pending, |comparison, args, stdout| {
                parse_patch(&String::from_utf8_lossy(stdout), comparison, &mut hunks)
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

/// Splits `git diff` output into per-file hunks, appending them to `out`.
///
/// Hunk body lines start with a space, `+`, `-`, or `\`, so a line starting with
/// `diff --git ` or `@@ ` always opens a new file or hunk.
pub(super) fn parse_patch(
    patch: &str,
    comparison: Comparison,
    out: &mut BTreeMap<RepoPath, Vec<Hunk>>,
) -> Result<(), String> {
    let mut file: Option<RepoPath> = None;
    let mut open: Option<OpenHunk> = None;
    let mut close = |file: &Option<RepoPath>, open: Option<OpenHunk>| match (file, open) {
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
            let named = header_path(header)
                .ok_or_else(|| format!("cannot read the path of header `{text}`"))?;
            file = Some(RepoPath::parse(&named).map_err(|err| err.to_string())?);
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
