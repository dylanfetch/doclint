//! Core diagnostic, path, verdict, semantic-outcome, and rule-summary domain types.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::error::Error;
use std::ffi::OsStr;
use std::fmt::{self, Write as _};
#[cfg(feature = "semantic")]
use std::num::NonZeroU32;
use std::num::NonZeroUsize;
use std::path::Path;
#[cfg(feature = "native")]
use std::process::ExitCode;

#[cfg(feature = "semantic")]
use serde::Deserialize;
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};

#[cfg(any(feature = "semantic", test))]
use crate::config::SemanticMode;
use crate::config::Severity;
#[cfg(any(feature = "semantic", test))]
use crate::rules::CustomRuleId;
use crate::rules::custom::excerpt;
use crate::rules::{BuiltinRule, RuleId};
#[cfg(feature = "semantic")]
use crate::semantic::{Accounting, Score};

/// Validation failure when normalizing a [`RepoPath`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoPathError {
    /// Path was empty or normalized to the repository root (`.`).
    Empty,
    /// Path contained an embedded NUL byte.
    NullByte,
    /// Path was absolute (leading `/`, `\`, UNC prefix, or Windows drive prefix).
    Absolute(String),
    /// Path attempted to traverse above the repository root via `..`.
    EscapesRoot(String),
    /// Filesystem `Path` was not valid UTF-8.
    InvalidUtf8,
}

impl fmt::Display for RepoPathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("repository path must not be empty or root-only"),
            Self::NullByte => f.write_str("repository path must not contain NUL bytes"),
            Self::Absolute(raw) => {
                write!(f, "repository path `{raw}` must be relative, not absolute")
            }
            Self::EscapesRoot(raw) => {
                write!(f, "repository path `{raw}` escapes the repository root")
            }
            Self::InvalidUtf8 => f.write_str("repository path is not valid UTF-8"),
        }
    }
}

impl Error for RepoPathError {}

/// Normalized, forward-slash, repository-relative path newtype.
///
/// Guarantees:
/// - Always uses `/` separators (`\` is converted before segment inspection).
/// - Non-empty, with no leading/trailing `/`, no empty segments, no `.` or `..` segments.
/// - Never absolute (POSIX `/`, Windows `\`/UNC, or drive prefix `C:...`), never escapes root.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RepoPath(String);

impl RepoPath {
    /// Returns `true` when `raw` is already a normalized [`RepoPath`] string.
    pub(crate) fn is_normalized(raw: &str) -> bool {
        if raw.is_empty()
            || raw.starts_with('/')
            || raw.ends_with('/')
            || raw.contains(['\0', '\\'])
            || has_windows_drive_prefix(raw)
        {
            return false;
        }
        raw.split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
    }

    /// Parses and normalizes a raw repository-relative path string.
    pub fn parse(raw: &str) -> Result<Self, RepoPathError> {
        if Self::is_normalized(raw) {
            return Ok(Self(raw.to_owned()));
        }
        normalize_segments(&[], raw).map(Self)
    }

    /// Parses and normalizes a repository-relative [`Path`].
    #[cfg(any(feature = "native", test))]
    pub fn from_path(path: &Path) -> Result<Self, RepoPathError> {
        let raw = path.to_str().ok_or(RepoPathError::InvalidUtf8)?;
        Self::parse(raw)
    }

    /// Borrowed normalized forward-slash path string.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Borrowed path view.
    pub fn as_path(&self) -> &Path {
        Path::new(&self.0)
    }

    /// Final path segment (always present because `RepoPath` is non-empty).
    pub fn file_name(&self) -> &str {
        self.0.rsplit('/').next().unwrap_or(self.0.as_str())
    }

    /// File stem of the final segment (e.g. `"guide"` for `"docs/guide.md"`).
    pub fn file_stem(&self) -> Option<&str> {
        Path::new(self.file_name())
            .file_stem()
            .and_then(OsStr::to_str)
    }

    /// File extension without leading dot (e.g. `"md"` for `"docs/guide.md"`).
    pub fn extension(&self) -> Option<&str> {
        Path::new(self.file_name())
            .extension()
            .and_then(OsStr::to_str)
    }

    /// Parent directory inside the repository as a borrowed slice, or `None` at the root.
    pub fn parent_str(&self) -> Option<&str> {
        self.0.rsplit_once('/').map(|(dir, _)| dir)
    }

    /// Parent directory inside the repository, or `None` for top-level entries.
    pub fn parent(&self) -> Option<Self> {
        self.parent_str().map(|dir| Self(dir.to_owned()))
    }

    /// Resolves a relative link or path against this file's parent directory.
    pub fn resolve_relative(&self, relative: &str) -> Result<Self, RepoPathError> {
        let parent_segments: Vec<&str> = match self.0.rsplit_once('/') {
            Some((dir, _)) => dir.split('/').collect(),
            None => Vec::new(),
        };
        normalize_segments(&parent_segments, relative).map(Self)
    }

    /// Relative path that leads from the directory of `document` to `self`: what
    /// [`RepoPath::resolve_relative`] of `document` resolves back to `self`.
    pub(crate) fn path_from(&self, document: &Self) -> String {
        let dirs: Vec<&str> = document
            .parent_str()
            .into_iter()
            .flat_map(|dir| dir.split('/'))
            .collect();
        let target: Vec<&str> = self.0.split('/').collect();
        let shared = dirs.iter().zip(&target).take_while(|(a, b)| a == b);
        // The last segment of `self` is never a shared directory.
        let shared = shared.count().min(target.len().saturating_sub(1));
        let ups = std::iter::repeat_n("..", dirs.len() - shared);
        let parts: Vec<&str> = ups.chain(target.iter().skip(shared).copied()).collect();
        parts.join("/")
    }

    /// Resolves a relative path treating `self` as a repository directory.
    pub fn join(&self, relative: &str) -> Result<Self, RepoPathError> {
        let base_segments: Vec<&str> = self.0.split('/').collect();
        normalize_segments(&base_segments, relative).map(Self)
    }
}

/// Splits a leaf into its stem and dotted alphanumeric suffix. Dotfiles without
/// another dot and names like "v1.2 notes" have no such suffix.
pub(crate) fn split_name(name: &str) -> (&str, Option<&str>) {
    if let Some((stem, ext)) = name.rsplit_once('.')
        && !stem.is_empty()
        && !ext.is_empty()
        && ext.chars().all(char::is_alphanumeric)
    {
        (stem, Some(&name[stem.len()..]))
    } else {
        (name, None)
    }
}

fn normalize_segments(base: &[&str], raw: &str) -> Result<String, RepoPathError> {
    if raw.contains('\0') {
        return Err(RepoPathError::NullByte);
    }

    // Convert backslashes before component inspection so Windows-style traversals
    // (`..\secret`, `\etc\passwd`, `C:\foo`) are caught identically on every OS.
    let unified: Cow<'_, str> = if raw.contains('\\') {
        Cow::Owned(raw.replace('\\', "/"))
    } else {
        Cow::Borrowed(raw)
    };
    if unified.starts_with('/') || has_windows_drive_prefix(&unified) {
        return Err(RepoPathError::Absolute(raw.to_owned()));
    }

    let mut segments: Vec<&str> = base.to_vec();
    for segment in unified.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if segments.pop().is_none() {
                    return Err(RepoPathError::EscapesRoot(raw.to_owned()));
                }
            }
            normal => segments.push(normal),
        }
    }

    let Some(&first) = segments.first() else {
        return Err(RepoPathError::Empty);
    };
    if has_windows_drive_prefix(first) {
        return Err(RepoPathError::Absolute(raw.to_owned()));
    }
    Ok(segments.join("/"))
}

fn has_windows_drive_prefix(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

impl AsRef<str> for RepoPath {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<Path> for RepoPath {
    fn as_ref(&self) -> &Path {
        self.as_path()
    }
}

impl fmt::Display for RepoPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for RepoPath {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

/// Source location for a diagnostic.
///
/// `Document` sorts before `At { line, col }`, omits `:line:col` in text output,
/// and omits `line`/`col` keys in JSON serialization. Coordinates are 1-based
/// (`NonZeroUsize`), making zero coordinates unrepresentable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Position {
    /// Whole-document diagnostic without a narrower line/column span.
    Document,
    /// 1-based line and column coordinate inside a document.
    At {
        /// 1-based line number.
        line: NonZeroUsize,
        /// 1-based column number.
        col: NonZeroUsize,
    },
}

impl Position {
    /// Constructs a 1-based line/column position.
    pub(crate) const fn at(line: NonZeroUsize, col: NonZeroUsize) -> Self {
        Self::At { line, col }
    }
}

impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Document => Ok(()),
            Self::At { line, col } => write!(f, "{line}:{col}"),
        }
    }
}

impl Serialize for Position {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Document => serializer.serialize_map(Some(0))?.end(),
            Self::At { line, col } => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("line", line)?;
                map.serialize_entry("col", col)?;
                map.end()
            }
        }
    }
}

/// What a [`Finding`] is about inside its file, for reports, their order, and comparing runs.
///
/// Encodes into a collision-free canonical string (`<tag>:<encoded-fields>`)
/// that never embeds raw `:`, `|`, `\r`, `\n`, or `\0` inside field values.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FindingIdentity {
    /// Whole-document finding with no narrower item key (e.g. `FMT001`, `STR005`, `FRZ001`).
    Document,
    /// Link or wikilink destination (`LNK001`–`LNK006`).
    LinkTarget(String),
    /// Heading slug, custom ID, or text (`STR001`, `STR002`, `STR004`, `KND001`).
    Heading(String),
    /// Frontmatter field key (`FMT002`–`FMT005`).
    FrontmatterField(String),
    /// Frontmatter date field compared with the date a file name starts with (`FMT005`).
    ///
    /// Kept apart from [`FindingIdentity::FrontmatterField`], which the directory date
    /// check uses, so the two findings about one field stay distinct.
    FilenameDate(String),
    /// Matched text for pattern, vocabulary, phrase, or raw-HTML rules.
    TextMatch(String),
    /// Inline backticked repository path reference (`path_refs`).
    PathRef(String),
    /// Registry entry path or stem (`registry`).
    RegistryEntry(String),
    /// Generated marker block, with optional missing source item (`generated`).
    GeneratedBlock {
        /// Marker identifier bounding the generated block.
        marker: String,
        /// Optional missing source item inside the generated block.
        item: Option<String>,
    },
    /// Typed cross-document fact edge (`facts`).
    FactEdge {
        /// Fact check relation name.
        relation: String,
        /// Target document or field value participating in the edge.
        target: String,
    },
    /// Tier 3 semantic check item (`semantic`).
    #[cfg(any(feature = "semantic", test))]
    SemanticItem {
        /// Semantic context assembly mode.
        mode: SemanticMode,
        /// Deterministic subject key within the mode (e.g. peer path or claim digest).
        subject: String,
    },
}

impl FindingIdentity {
    /// Returns the collision-free canonical string representation used in JSON.
    pub fn canonical(&self) -> String {
        match self {
            Self::Document => "doc".to_owned(),
            Self::LinkTarget(target) => format!("link:{}", encode_component(target)),
            Self::Heading(heading) => format!("heading:{}", encode_component(heading)),
            Self::FrontmatterField(field) => format!("frontmatter:{}", encode_component(field)),
            Self::FilenameDate(field) => format!("filename_date:{}", encode_component(field)),
            Self::TextMatch(text) => format!("match:{}", encode_component(text)),
            Self::PathRef(path) => format!("path_ref:{}", encode_component(path)),
            Self::RegistryEntry(entry) => format!("registry:{}", encode_component(entry)),
            Self::GeneratedBlock { marker, item: None } => {
                format!("generated:{}", encode_component(marker))
            }
            Self::GeneratedBlock {
                marker,
                item: Some(item),
            } => format!(
                "generated:{}:{}",
                encode_component(marker),
                encode_component(item)
            ),
            Self::FactEdge { relation, target } => format!(
                "fact:{}:{}",
                encode_component(relation),
                encode_component(target)
            ),
            #[cfg(any(feature = "semantic", test))]
            Self::SemanticItem { mode, subject } => {
                format!("semantic:{}:{}", mode.as_str(), encode_component(subject))
            }
        }
    }
}

/// Percent-escapes the reserved characters of identities (`%`, `:`, `|`, CR, LF, NUL)
/// so an encoded component never contains one of them raw.
fn encode_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '%' => out.push_str("%25"),
            ':' => out.push_str("%3A"),
            '|' => out.push_str("%7C"),
            '\r' => out.push_str("%0D"),
            '\n' => out.push_str("%0A"),
            '\0' => out.push_str("%00"),
            other => out.push(other),
        }
    }
    out
}

impl fmt::Display for FindingIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical())
    }
}

impl Serialize for FindingIdentity {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.canonical())
    }
}

/// What made a rule report a finding, shown beside its message whatever the message says.
///
/// No part of the [`FindingIdentity`], so it never decides whether two runs report the same item.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Evidence {
    /// Text of the reported sentence that a pattern matched, on one line.
    Matched(String),
    /// Decision score of a semantic finding.
    #[cfg(feature = "semantic")]
    Score(Score),
}

impl fmt::Display for Evidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Matched(text) => write!(f, "matched: {}", excerpt(text)),
            #[cfg(feature = "semantic")]
            Self::Score(score) => write!(f, "score: {score}"),
        }
    }
}

/// Part of a document that a semantic finding points at.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[cfg(feature = "semantic")]
pub(crate) struct Section {
    /// Document the part belongs to.
    pub file: RepoPath,
    /// First line with content.
    pub line: NonZeroUsize,
    /// Last line with content.
    pub end_line: NonZeroUsize,
    /// Every heading the part was cut at; empty for text before the first one.
    pub headings: Vec<String>,
}

/// `file:line-end_line`, or `file:line` for one line, then the first heading and how many more there are.
#[cfg(feature = "semantic")]
impl fmt::Display for Section {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.file, self.line)?;
        if self.end_line != self.line {
            write!(f, "-{}", self.end_line)?;
        }
        if let Some((first, more)) = self.headings.split_first() {
            write!(f, " \"{}\"", excerpt(first))?;
            if !more.is_empty() {
                write!(f, " (+{} more)", more.len())?;
            }
        }
        Ok(())
    }
}

/// The two parts of a defective `linked_pair` that best show the defect.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[cfg(feature = "semantic")]
pub(crate) struct Sections {
    /// Part of the document the finding is in.
    pub source: Section,
    /// Part of the document it links to.
    pub linked: Section,
    /// Score of exactly these two parts, which can be below `0.5`.
    pub score: Score,
}

#[cfg(feature = "semantic")]
impl fmt::Display for Sections {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            source,
            linked,
            score,
        } = self;
        let weak = if score.is_defect() {
            ""
        } else {
            ", below 0.5 on their own"
        };
        write!(f, "sections: {source} and {linked} (score {score}{weak})")
    }
}

/// Compiler-grade lint diagnostic emitted by built-in, custom, or Tier 3 rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// Rule identifier (`Builtin` or validated `Custom`).
    pub(crate) code: RuleId,
    /// Diagnostic severity (`error` or `warning`).
    pub(crate) severity: Severity,
    /// Normalized repository-relative path of the offending file.
    pub(crate) file: RepoPath,
    /// Source location (`Document` omits `line`/`col` in JSON and `:line:col` in text).
    #[serde(flatten)]
    pub(crate) position: Position,
    /// Concise problem statement.
    pub(crate) message: String,
    /// Concrete one-line fix or candidate suggestion.
    pub(crate) remedy: String,
    /// Stable item identity (never derived from line numbers).
    pub(crate) identity: FindingIdentity,
    /// The matched text or the decision score, as its own JSON field when there is one.
    #[serde(flatten)]
    pub(crate) evidence: Option<Evidence>,
    /// Where in the two documents of a semantic pair the defect is, when it was looked for.
    #[cfg(feature = "semantic")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) sections: Option<Box<Sections>>,
}

impl Finding {
    /// Rule code, including configured custom IDs.
    pub fn code(&self) -> &str {
        self.code.as_str()
    }
    /// Normalized repository-relative file name.
    pub fn file(&self) -> &str {
        self.file.as_str()
    }
    /// Location within the document.
    pub const fn position(&self) -> Position {
        self.position
    }
    /// Effective severity.
    pub const fn severity(&self) -> Severity {
        self.severity
    }
    /// Description of the problem.
    pub fn message(&self) -> &str {
        &self.message
    }
    /// Suggested repair.
    pub fn remedy(&self) -> &str {
        &self.remedy
    }
    /// Canonical item identity, which stays the same when text moves to another line.
    pub fn identity(&self) -> String {
        self.identity.canonical()
    }
    /// Text that matched in the reported sentence, for a pattern rule with `only_new_text`.
    /// `None` when only whitespace or a line break matched, with the quote marker after it.
    pub fn matched(&self) -> Option<&str> {
        match &self.evidence {
            Some(Evidence::Matched(text)) => Some(text),
            _ => None,
        }
    }
    /// Decision score of a semantic finding, from `0.5` to `1`.
    pub fn score(&self) -> Option<f64> {
        #[cfg(feature = "semantic")]
        if let Some(Evidence::Score(score)) = &self.evidence {
            return Some(score.get());
        }
        None
    }

    /// Starts a typed builder for a built-in rule, taking its code and default
    /// severity directly from [`crate::rules::BUILTIN_RULES`].
    pub(crate) fn for_builtin(
        rule: BuiltinRule,
        file: RepoPath,
    ) -> FindingBuilder<Missing, Missing> {
        let spec = rule.spec();
        Self::builder(RuleId::Builtin(rule), spec.default_severity, file)
    }

    /// Starts a typed builder for any rule identifier and severity.
    pub(crate) fn builder(
        code: impl Into<RuleId>,
        severity: Severity,
        file: RepoPath,
    ) -> FindingBuilder<Missing, Missing> {
        FindingBuilder {
            code: code.into(),
            severity,
            file,
            position: Position::Document,
            identity: FindingIdentity::Document,
            evidence: None,
            message: Missing,
            remedy: Missing,
        }
    }

    /// Sorts findings in the single deterministic order of a report.
    pub(crate) fn sort(findings: &mut [Self]) {
        findings.sort();
    }

    /// Formats `file` or `file:line:col`, omitting `:line:col` for [`Position::Document`].
    pub(crate) fn location_display(&self) -> String {
        format_location(&self.file, self.position)
    }

    /// Formats this finding for human- and agent-readable text reports.
    pub(crate) fn format_text(&self) -> String {
        let evidence = self.evidence.as_ref();
        let evidence = evidence.map_or_else(String::new, |shown| format!("\n  {shown}"));
        #[cfg(feature = "semantic")]
        let evidence = match &self.sections {
            Some(sections) => format!("{evidence}\n  {sections}"),
            None => evidence,
        };
        format!(
            "{}[{}] {}: {}{evidence}\n  remedy: {}",
            self.severity,
            self.code,
            self.location_display(),
            self.message,
            self.remedy
        )
    }
}

impl PartialOrd for Finding {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Finding {
    fn cmp(&self, other: &Self) -> Ordering {
        let order = self
            .file
            .cmp(&other.file)
            .then_with(|| self.position.cmp(&other.position))
            .then_with(|| self.code.cmp(&other.code))
            .then_with(|| self.identity.cmp(&other.identity))
            .then_with(|| self.severity.cmp(&other.severity))
            .then_with(|| self.message.cmp(&other.message))
            .then_with(|| self.remedy.cmp(&other.remedy))
            .then_with(|| self.evidence.cmp(&other.evidence));
        #[cfg(feature = "semantic")]
        let order = order.then_with(|| self.sections.cmp(&other.sections));
        order
    }
}

/// Typestate marker indicating a required builder field has not been supplied yet.
#[derive(Debug, Clone, Copy)]
pub struct Missing;

/// Typestate marker holding a supplied required builder string.
#[derive(Debug, Clone)]
pub struct Present(String);

/// Compile-time checked builder for [`Finding`], preventing positional string errors.
#[derive(Debug, Clone)]
pub struct FindingBuilder<M = Missing, R = Missing> {
    code: RuleId,
    severity: Severity,
    file: RepoPath,
    position: Position,
    identity: FindingIdentity,
    evidence: Option<Evidence>,
    message: M,
    remedy: R,
}

impl<M, R> FindingBuilder<M, R> {
    /// Overrides the diagnostic severity.
    #[must_use]
    pub fn severity(mut self, severity: Severity) -> Self {
        self.severity = severity;
        self
    }

    /// Sets the diagnostic [`Position`].
    #[must_use]
    pub fn position(mut self, position: Position) -> Self {
        self.position = position;
        self
    }

    /// Sets the stable [`FindingIdentity`].
    #[must_use]
    pub fn identity(mut self, identity: FindingIdentity) -> Self {
        self.identity = identity;
        self
    }

    /// Sets the [`Evidence`] shown beside the message.
    #[must_use]
    pub(crate) fn evidence(mut self, evidence: Option<Evidence>) -> Self {
        self.evidence = evidence;
        self
    }

    /// Sets the required diagnostic message.
    #[must_use]
    pub fn message(self, message: impl Into<String>) -> FindingBuilder<Present, R> {
        FindingBuilder {
            code: self.code,
            severity: self.severity,
            file: self.file,
            position: self.position,
            identity: self.identity,
            evidence: self.evidence,
            message: Present(message.into()),
            remedy: self.remedy,
        }
    }

    /// Sets the required one-line fix/remedy guidance.
    #[must_use]
    pub fn remedy(self, remedy: impl Into<String>) -> FindingBuilder<M, Present> {
        FindingBuilder {
            code: self.code,
            severity: self.severity,
            file: self.file,
            position: self.position,
            identity: self.identity,
            evidence: self.evidence,
            message: self.message,
            remedy: Present(remedy.into()),
        }
    }
}

impl FindingBuilder<Present, Present> {
    /// Finalizes the [`Finding`] once both `message` and `remedy` are supplied.
    #[must_use]
    pub fn build(self) -> Finding {
        Finding {
            code: self.code,
            severity: self.severity,
            file: self.file,
            position: self.position,
            message: self.message.0,
            remedy: self.remedy.0,
            identity: self.identity,
            evidence: self.evidence,
            #[cfg(feature = "semantic")]
            sections: None,
        }
    }
}

/// Formats `file` or `file:line:col`, omitting `:line:col` for [`Position::Document`].
fn format_location(file: &RepoPath, position: Position) -> String {
    match position {
        Position::Document => file.as_str().to_owned(),
        Position::At { line, col } => format!("{file}:{line}:{col}"),
    }
}

/// Typed cause of an incomplete Tier 3 semantic execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg(feature = "semantic")]
pub enum IncompleteReason {
    /// Remaining `--max-cost` budget was insufficient before dispatching a request.
    BudgetExhausted,
    /// Network or transport error during or after dispatching a request.
    TransportError,
    /// Upstream HTTP error or malformed response payload.
    UpstreamError,
    /// Configuration, credential, or catalog precondition prevented dispatch.
    PreconditionFailed,
}

#[cfg(feature = "semantic")]
impl IncompleteReason {
    /// Canonical lowercase wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BudgetExhausted => "budget_exhausted",
            Self::TransportError => "transport_error",
            Self::UpstreamError => "upstream_error",
            Self::PreconditionFailed => "precondition_failed",
        }
    }
}

#[cfg(feature = "semantic")]
impl fmt::Display for IncompleteReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Redacted failure-site context identifying the semantic item where execution stopped.
///
/// Carries only rule ID, normalized repository path, source position, context mode, and
/// deterministic item subject — never document text, prompts, headers, response bodies,
/// or credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg(feature = "semantic")]
pub struct SemanticFailureSite {
    /// Semantic rule ID being evaluated when execution stopped.
    pub rule: CustomRuleId,
    /// Normalized repository-relative path of the document where the item lands.
    pub file: RepoPath,
    /// Source location inside `file` (`Document` omits `line`/`col` in JSON and text).
    #[serde(flatten)]
    pub position: Position,
    /// Context assembly mode of the rule.
    pub mode: SemanticMode,
    /// Deterministic, content-redacted item subject (`"document"`, peer path, or digest).
    pub subject: String,
}

#[cfg(feature = "semantic")]
impl SemanticFailureSite {
    /// Formats `file` or `file:line:col`, omitting `:line:col` for [`Position::Document`].
    pub fn location_display(&self) -> String {
        format_location(&self.file, self.position)
    }
}

/// Completion outcome for Tier 3 semantic checks shared by `CheckReport` and `RubricReport`.
///
/// Explicitly models non-atomic remote uncertainty (`billing_uncertain`) instead of
/// overloading booleans or zeroed costs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
#[cfg(feature = "semantic")]
pub enum SemanticOutcome {
    /// All scheduled semantic checks finished deterministically.
    Complete,
    /// Semantic execution stopped before completing every item (fail-closed exit `75`).
    Incomplete {
        /// Typed category explaining why execution stopped.
        reason: IncompleteReason,
        /// Redacted human-readable diagnostic detail.
        detail: String,
        /// `true` when a paid remote request may have been accepted despite no usable response.
        billing_uncertain: bool,
        /// Redacted rule/document/item location where execution stopped, when tied to an item.
        #[serde(skip_serializing_if = "Option::is_none")]
        failed_item: Option<SemanticFailureSite>,
        /// Number of scheduled items that remained unfinished when execution stopped.
        #[serde(skip_serializing_if = "Option::is_none")]
        remaining_items: Option<usize>,
    },
}

#[cfg(all(feature = "semantic", test))]
impl SemanticOutcome {
    /// Returns `true` when all semantic checks completed.
    pub const fn is_complete(&self) -> bool {
        matches!(self, Self::Complete)
    }
}

/// Exit code emitted when Tier 3 semantic execution finishes incomplete (BSD `EX_TEMPFAIL`).
pub const EXIT_CODE_INCOMPLETE: u8 = 75;

/// High-level run verdict driving text reports, JSON output, and process exit codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Zero errors and zero warnings, and any requested semantic checks completed.
    Pass,
    /// Zero errors, one or more warnings, and any requested semantic checks completed.
    Warn,
    /// One or more errors, and any requested semantic checks completed.
    Fail,
    /// Requested Tier 3 semantic execution did not complete (fail-closed).
    Incomplete,
}

impl Verdict {
    /// Canonical lowercase wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Warn => "warn",
            Self::Fail => "fail",
            Self::Incomplete => "incomplete",
        }
    }

    /// Computes a [`Verdict`] from diagnostic counts and an optional Tier 3 outcome.
    ///
    /// Passing `None` for `semantic` represents a deterministic-only run where Tier 3 was
    /// not requested. Any `Some(SemanticOutcome::Incomplete { .. })` takes fail-closed
    /// precedence and yields [`Verdict::Incomplete`].
    pub(crate) const fn from_counts(
        errors: usize,
        warnings: usize,
        #[cfg(feature = "semantic")] semantic: Option<&SemanticOutcome>,
    ) -> Self {
        #[cfg(feature = "semantic")]
        if let Some(SemanticOutcome::Incomplete { .. }) = semantic {
            return Self::Incomplete;
        }
        if errors > 0 {
            Self::Fail
        } else if warnings > 0 {
            Self::Warn
        } else {
            Self::Pass
        }
    }

    /// Maps this verdict to its numeric CLI exit status (`0`, `1`, `2`, or `75`).
    pub const fn exit_code(self, deny_warnings: bool) -> u8 {
        match self {
            Self::Pass => 0,
            Self::Warn => {
                if deny_warnings {
                    1
                } else {
                    2
                }
            }
            Self::Fail => 1,
            Self::Incomplete => EXIT_CODE_INCOMPLETE,
        }
    }

    /// Maps this verdict to a [`std::process::ExitCode`].
    #[cfg(feature = "native")]
    pub fn to_exit_code(self, deny_warnings: bool) -> ExitCode {
        ExitCode::from(self.exit_code(deny_warnings))
    }
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(feature = "semantic")]
/// Why some defective pairs of a completed run are reported without their sections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Unlocated {
    /// How many findings lack them.
    pub findings: usize,
    /// Typed category of what ended the search.
    pub reason: IncompleteReason,
    /// Redacted human-readable detail.
    pub detail: String,
    /// `true` when a request of the search may have been billed without a usable response.
    pub billing_uncertain: bool,
}

#[cfg(feature = "semantic")]
/// Tier 3 part of a report: whether the semantic run completed, and its cost evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SemanticReport {
    /// Completion state; an incomplete run makes the whole report incomplete.
    #[serde(flatten)]
    pub outcome: SemanticOutcome,
    /// Findings whose sections a completed run could not look for; never changes the verdict.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unlocated: Option<Unlocated>,
    /// What the run spent, reserved, and replayed.
    pub cost: Accounting,
}

#[cfg(feature = "semantic")]
impl SemanticReport {
    /// Completion state with safe detail, optional failure-site line, findings without
    /// sections, and cost evidence.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let billing = |uncertain: bool| if uncertain { ", billing uncertain" } else { "" };
        match &self.outcome {
            SemanticOutcome::Complete => out.push_str("semantic: complete\n"),
            SemanticOutcome::Incomplete {
                reason,
                detail,
                billing_uncertain,
                failed_item,
                remaining_items,
            } => {
                let billing = billing(*billing_uncertain);
                // Writing to a `String` cannot fail.
                let _ = writeln!(out, "semantic: incomplete ({reason}{billing}): {detail}");
                if let Some(stopped) = format_semantic_stop(failed_item.as_ref(), *remaining_items)
                {
                    let _ = writeln!(out, "semantic stopped: {stopped}");
                }
            }
        }
        if let Some(unlocated) = &self.unlocated {
            let _ = writeln!(
                out,
                "semantic sections: missing for {} finding(s) ({}{}): {}",
                unlocated.findings,
                unlocated.reason,
                billing(unlocated.billing_uncertain),
                unlocated.detail
            );
        }
        let _ = writeln!(out, "semantic cost: {}", self.cost);
        out
    }
}

#[cfg(feature = "semantic")]
/// Formats the redacted failure-site and remaining-item summary for an incomplete run.
fn format_semantic_stop(
    failed_item: Option<&SemanticFailureSite>,
    remaining_items: Option<usize>,
) -> Option<String> {
    match (failed_item, remaining_items) {
        (None, None) => None,
        (None, Some(remaining)) => Some(format!("{remaining} item(s) remaining")),
        (Some(site), remaining) => {
            let mut line = format!("rule `{}` on {}", site.rule, site.location_display());
            let mut details = Vec::new();
            if site.mode != SemanticMode::Doc || site.subject != "document" {
                details.push(format!("{} `{}`", site.mode, site.subject));
            }
            if let Some(remaining) = remaining {
                details.push(format!("{remaining} item(s) remaining"));
            }
            if !details.is_empty() {
                let _ = write!(line, " ({})", details.join("; "));
            }
            Some(line)
        }
    }
}

/// Result of one `doclint check` run.
///
/// The counts and the verdict are derived from the findings and the Tier 3 outcome at
/// construction, so a report can never disagree with what it lists. Findings an inline
/// exception hid, links a setting skipped, and paths `ignore_paths` exempts are only
/// counted: they are not listed and never change the verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckReport {
    files: usize,
    findings: Vec<Finding>,
    errors: usize,
    warnings: usize,
    hidden: HiddenCounts,
    #[cfg(feature = "semantic")]
    semantic: Option<SemanticReport>,
    verdict: Verdict,
}

/// What a run left out of its findings, in the order the report shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HiddenCounts {
    /// Findings hidden by inline exceptions.
    pub excused: usize,
    /// Links `settings.ignore_unmounted_file_urls` kept from `LNK003`.
    pub skipped_links: usize,
    /// Path references that only `ignore_paths` kept from being reported.
    pub exempted_paths: usize,
    /// Semantic rules that would have run on some document if Tier 3 were on.
    pub skipped_semantic_rules: usize,
}

/// JSON shape of a [`CheckReport`]; `--summary` leaves `findings` out, `excused` is
/// present only when an inline exception hid something, `skipped_links` only when a link was skipped,
/// `exempted_paths` only when `ignore_paths` hid a finding, `skipped_semantic_rules` only when a
/// rule was skipped, and `semantic` only when Tier 3 was requested.
#[derive(Serialize)]
struct CheckReportWire<'a> {
    verdict: Verdict,
    files: usize,
    errors: usize,
    warnings: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    excused: Option<NonZeroUsize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    skipped_links: Option<NonZeroUsize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exempted_paths: Option<NonZeroUsize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    skipped_semantic_rules: Option<NonZeroUsize>,
    #[cfg(feature = "semantic")]
    #[serde(skip_serializing_if = "Option::is_none")]
    semantic: Option<&'a SemanticReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    findings: Option<&'a [Finding]>,
}

impl CheckReport {
    /// Number of linted documents, the same ones `--list-files` prints.
    pub const fn files(&self) -> usize {
        self.files
    }
    /// Number of reported errors.
    pub const fn errors(&self) -> usize {
        self.errors
    }
    /// Number of reported warnings.
    pub const fn warnings(&self) -> usize {
        self.warnings
    }
    /// Findings hidden by inline exceptions.
    pub const fn excused(&self) -> usize {
        self.hidden.excused
    }
    /// Links that `settings.ignore_unmounted_file_urls` kept from an `LNK003` finding.
    pub const fn skipped_links(&self) -> usize {
        self.hidden.skipped_links
    }
    /// Path references that a `[[rules.path_refs]]` rule would have reported without its
    /// `ignore_paths`.
    pub const fn exempted_paths(&self) -> usize {
        self.hidden.exempted_paths
    }
    /// Semantic rules that apply to a checked document and that a run with Tier 3 on would
    /// have run. Zero in such a run and in a snapshot check.
    pub const fn skipped_semantic_rules(&self) -> usize {
        self.hidden.skipped_semantic_rules
    }
    /// Unsuppressed findings in report order.
    pub fn findings(&self) -> &[Finding] {
        &self.findings
    }

    /// Builds the report on `files` documents for the `findings` left to report beside
    /// the counts of what was `hidden`.
    pub(crate) fn build(
        files: usize,
        findings: Vec<Finding>,
        #[cfg(feature = "semantic")] semantic: Option<SemanticReport>,
        hidden: HiddenCounts,
    ) -> Self {
        let errors = findings
            .iter()
            .filter(|finding| finding.severity == Severity::Error)
            .count();
        let warnings = findings.len() - errors;
        #[cfg(feature = "semantic")]
        let outcome = semantic.as_ref().map(|semantic| &semantic.outcome);

        Self {
            verdict: Verdict::from_counts(
                errors,
                warnings,
                #[cfg(feature = "semantic")]
                outcome,
            ),
            files,
            findings,
            errors,
            warnings,
            hidden,
            #[cfg(feature = "semantic")]
            semantic,
        }
    }

    /// Verdict of the run.
    pub const fn verdict(&self) -> Verdict {
        self.verdict
    }

    /// Renders every finding, the Tier 3 lines of a semantic run, and the verdict line;
    /// `summary` leaves the findings out. Findings hidden by inline exceptions are
    /// counted when there are any, and so are skipped links, exempted paths, and
    /// skipped semantic rules, as in `verdict: pass (17 files, 0 errors, 0 warnings,
    /// 2 excused, 84 links skipped, 3 paths exempted, 2 semantic rules skipped)`.
    pub fn to_text(&self, summary: bool) -> String {
        let mut out = String::new();
        if !summary {
            for finding in &self.findings {
                out.push_str(&finding.format_text());
                out.push_str("\n\n");
            }
        }
        #[cfg(feature = "semantic")]
        if let Some(semantic) = &self.semantic {
            out.push_str(&semantic.to_text());
        }
        let plural = |count: usize| if count == 1 { "" } else { "s" };
        let excused = NonZeroUsize::new(self.hidden.excused)
            .map_or_else(String::new, |hidden| format!(", {hidden} excused"));
        let skipped = NonZeroUsize::new(self.hidden.skipped_links)
            .map_or_else(String::new, |links| {
                format!(", {links} link{} skipped", plural(links.get()))
            });
        let exempted = NonZeroUsize::new(self.hidden.exempted_paths)
            .map_or_else(String::new, |paths| {
                format!(", {paths} path{} exempted", plural(paths.get()))
            });
        let unexecuted = NonZeroUsize::new(self.hidden.skipped_semantic_rules)
            .map_or_else(String::new, |rules| {
                format!(", {rules} semantic rule{} skipped", plural(rules.get()))
            });
        // Writing to a `String` cannot fail.
        let _ = writeln!(
            out,
            "verdict: {} ({} file{}, {} error{}, {} warning{}{excused}{skipped}{exempted}{unexecuted})",
            self.verdict,
            self.files,
            plural(self.files),
            self.errors,
            plural(self.errors),
            self.warnings,
            plural(self.warnings),
        );
        out
    }

    /// Renders the report as pretty-printed JSON; `summary` omits the `findings` array.
    pub fn to_json(&self, summary: bool) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(&CheckReportWire {
            verdict: self.verdict,
            files: self.files,
            errors: self.errors,
            warnings: self.warnings,
            excused: NonZeroUsize::new(self.hidden.excused),
            skipped_links: NonZeroUsize::new(self.hidden.skipped_links),
            exempted_paths: NonZeroUsize::new(self.hidden.exempted_paths),
            skipped_semantic_rules: NonZeroUsize::new(self.hidden.skipped_semantic_rules),
            #[cfg(feature = "semantic")]
            semantic: self.semantic.as_ref(),
            findings: (!summary).then_some(self.findings.as_slice()),
        })
    }
}

#[cfg(feature = "semantic")]
/// Label of a `lint-rubric` case: what the rule should decide about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RubricLabel {
    /// Free of the defect: every item must be judged clean.
    Pass,
    /// Has the defect: at least one item must be judged defective.
    Fail,
}

#[cfg(feature = "semantic")]
impl RubricLabel {
    /// Canonical lowercase wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
        }
    }
}

#[cfg(feature = "semantic")]
/// What a `lint-rubric` run decided about a case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RubricObserved {
    /// Every item of the case was judged clean.
    Pass,
    /// At least one item was judged defective.
    Fail,
    /// One round of a repeated run judged the case clean and another judged it defective.
    /// No label matches this.
    Mixed,
    /// The run stopped before the case was settled; this is not a pass.
    Unfinished,
}

#[cfg(feature = "semantic")]
impl RubricObserved {
    /// Canonical lowercase wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Mixed => "mixed",
            Self::Unfinished => "unfinished",
        }
    }
}

#[cfg(feature = "semantic")]
/// What a `lint-rubric` case is called in its report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RubricSubject {
    /// A labeled document.
    Path(RepoPath),
    /// A case of a case file, by its unique name.
    Name(String),
}

#[cfg(feature = "semantic")]
impl fmt::Display for RubricSubject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Path(path) => path.fmt(f),
            Self::Name(name) => f.write_str(name),
        }
    }
}

#[cfg(feature = "semantic")]
/// One labeled case of a `lint-rubric` run.
#[derive(Debug, Clone, PartialEq)]
pub struct RubricCase {
    /// The labeled document, or the name of the case.
    pub subject: RubricSubject,
    /// Its label.
    pub expected: RubricLabel,
    /// What the rule decided.
    pub observed: RubricObserved,
    /// Items the rule assembles from the case, each decided once per round.
    pub items: usize,
    /// Finished decisions that found the defect, over all rounds.
    pub defects: usize,
    /// Validated `noul` scores of the finished decisions about this case, in dispatch order:
    /// the one of item `i` in round `r` is at `r * items + i`.
    pub scores: Vec<Score>,
    /// Largest difference between two scores of the same item; `None` until an item has two.
    pub spread: Option<f64>,
}

#[cfg(feature = "semantic")]
impl RubricCase {
    /// Highest `noul` score among finished items for this case, or `None` when none finished.
    pub fn max_score(&self) -> Option<Score> {
        self.scores.iter().copied().max()
    }

    /// Lowest `noul` score among finished items for this case, or `None` when none finished.
    pub fn min_score(&self) -> Option<Score> {
        self.scores.iter().copied().min()
    }

    /// `Some(true)` for a match, `Some(false)` for a mismatch, `None` while unfinished.
    const fn matched(&self) -> Option<bool> {
        match (self.expected, self.observed) {
            (_, RubricObserved::Unfinished) => None,
            (RubricLabel::Pass, RubricObserved::Pass)
            | (RubricLabel::Fail, RubricObserved::Fail) => Some(true),
            _ => Some(false),
        }
    }
}

#[cfg(feature = "semantic")]
#[derive(Serialize)]
struct RubricCaseWire<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<&'a RepoPath>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
    expected: RubricLabel,
    observed: RubricObserved,
    items: usize,
    defects: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_score: Option<Score>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_score: Option<Score>,
    #[serde(skip_serializing_if = "<[Score]>::is_empty")]
    scores: &'a [Score],
    #[serde(skip_serializing_if = "Option::is_none")]
    spread: Option<f64>,
}

#[cfg(feature = "semantic")]
impl Serialize for RubricCase {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let (path, name) = match &self.subject {
            RubricSubject::Path(path) => (Some(path), None),
            RubricSubject::Name(name) => (None, Some(name.as_str())),
        };
        RubricCaseWire {
            path,
            name,
            expected: self.expected,
            observed: self.observed,
            items: self.items,
            defects: self.defects,
            max_score: self.max_score(),
            min_score: self.min_score(),
            scores: &self.scores,
            spread: self.spread,
        }
        .serialize(serializer)
    }
}

#[cfg(feature = "semantic")]
/// Result of one `doclint lint-rubric` run: expected against observed, case by case.
///
/// A mismatch fails the calibration whatever the rule's severity, and an incomplete
/// Tier 3 outcome makes the verdict incomplete whatever matched.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RubricReport {
    verdict: Verdict,
    rule: RuleId,
    /// How often every item was decided, for a run that repeats them.
    #[serde(skip_serializing_if = "Option::is_none")]
    repeat: Option<NonZeroU32>,
    matched: usize,
    mismatched: usize,
    unfinished: usize,
    cases: Vec<RubricCase>,
    semantic: SemanticReport,
}

#[cfg(feature = "semantic")]
impl RubricReport {
    /// Builds the report of `rule` for `cases`, reported in the order given; `repeat` is the
    /// number of rounds of a run that repeats its items.
    pub fn new(
        rule: RuleId,
        repeat: Option<NonZeroU32>,
        cases: Vec<RubricCase>,
        semantic: SemanticReport,
    ) -> Self {
        let count = |wanted| cases.iter().filter(|case| case.matched() == wanted).count();
        let (matched, mismatched, unfinished) =
            (count(Some(true)), count(Some(false)), count(None));
        Self {
            verdict: Verdict::from_counts(mismatched, 0, Some(&semantic.outcome)),
            rule,
            repeat,
            matched,
            mismatched,
            unfinished,
            cases,
            semantic,
        }
    }

    /// Verdict of the calibration: `pass`, `fail` on any mismatch, or `incomplete`.
    pub const fn verdict(&self) -> Verdict {
        self.verdict
    }

    /// One line per case, the Tier 3 lines, and the verdict line.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let rounds = self.repeat.map_or(1, NonZeroU32::get);
        let rounds = usize::try_from(rounds).unwrap_or(usize::MAX);
        let unit = self.repeat.map_or("item(s)", |_| "decision(s)");
        for case in &self.cases {
            let decisions = case.items.saturating_mul(rounds);
            let status = match case.matched() {
                Some(true) => "match",
                Some(false) => "MISMATCH",
                None => "unfinished",
            };
            let scores = format_rubric_scores(case, decisions);
            // Writing to a `String` cannot fail.
            let _ = writeln!(
                out,
                "{status:<10}  {}: expected {}, observed {} ({} of {decisions} {unit} defective{scores})",
                case.subject,
                case.expected.as_str(),
                case.observed.as_str(),
                case.defects,
            );
        }
        out.push_str(&self.semantic.to_text());
        let _ = writeln!(
            out,
            "verdict: {} (rule `{}`: {} matched, {} mismatched, {} unfinished)",
            self.verdict, self.rule, self.matched, self.mismatched, self.unfinished,
        );
        out
    }

    /// Renders the report as pretty-printed JSON.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

#[cfg(feature = "semantic")]
/// Formats score telemetry for the line of a [`RubricCase`] with `decisions` scheduled
/// decisions, returning empty when none finished.
fn format_rubric_scores(case: &RubricCase, decisions: usize) -> String {
    let (Some(min), Some(max)) = (case.min_score(), case.max_score()) else {
        return String::new();
    };
    let scored = case.scores.len();
    let partial = if scored < decisions {
        format!("{scored} of {decisions} scored, ")
    } else {
        String::new()
    };
    if scored == 1 {
        format!("; {partial}score {max}")
    } else {
        let spread = case.spread;
        let spread = spread.map_or_else(String::new, |spread| format!(", spread {spread}"));
        format!("; {partial}max score {max}, min {min}{spread}")
    }
}

/// Effective activation state of a rule shared by `doclint rules` and `--explain`.
///
/// Active states (`On` and `Conditional`) cannot carry a disabled reason by construction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[cfg(any(feature = "native", test))]
pub enum RuleSummary {
    /// Rule is unconditionally active.
    On,
    /// Rule is active conditionally (for example on specific kinds or CLI modes).
    Conditional {
        /// Short description of the activation condition.
        detail: String,
    },
    /// Rule is inactive for the recorded reason.
    Off {
        /// Reason the rule is disabled.
        reason: String,
    },
}

#[cfg(any(feature = "native", test))]
impl fmt::Display for RuleSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::On => f.write_str("on"),
            Self::Conditional { detail } => write!(f, "conditional ({detail})"),
            Self::Off { reason } => write!(f, "off ({reason})"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn path_from_climbs_to_the_shared_directory_and_resolves_back() {
        let path = |raw: &str| RepoPath::parse(raw).expect("valid repo path");
        for (document, target, expected) in [
            ("AGENTS.md", "docs/a.md", "docs/a.md"),
            ("docs/index.md", "docs/a.md", "a.md"),
            ("docs/adr/README.md", "docs/guide/a.md", "../guide/a.md"),
            ("a/b/c.md", "top.md", "../../top.md"),
            // A directory named like the target file is not shared with it.
            ("docs/a/index.md", "docs/a", "../a"),
        ] {
            let (document, target) = (path(document), path(target));
            let relative = target.path_from(&document);
            assert_eq!(relative, expected, "{document}");
            assert_eq!(document.resolve_relative(&relative), Ok(target));
        }
    }

    #[test]
    fn repo_path_normalizes_valid_inputs_and_resolves_relatives() {
        assert_eq!(
            RepoPath::parse("docs/guide.md").expect("valid").as_str(),
            "docs/guide.md"
        );
        assert!(RepoPath::is_normalized("docs/guide.md"));
        assert!(RepoPath::is_normalized("a/C:/b"));
        for unnormalized in [
            "", ".", "..", "/a", "a/", "a//b", "a/./b", "a/../b", r"a\b", "C:/a", "a\0b",
        ] {
            assert!(
                !RepoPath::is_normalized(unnormalized),
                "expected !is_normalized for `{unnormalized}`"
            );
        }
        assert_eq!(
            RepoPath::parse("./docs//sub/guide.md/")
                .expect("normalizes dot and duplicate slashes")
                .as_str(),
            "docs/sub/guide.md"
        );
        assert_eq!(
            RepoPath::parse(r"docs\sub\guide.md")
                .expect("converts backslashes")
                .as_str(),
            "docs/sub/guide.md"
        );
        assert_eq!(
            RepoPath::parse("docs/sub/../guide.md")
                .expect("collapses in-bounds parent segment")
                .as_str(),
            "docs/guide.md"
        );
        assert_eq!(
            RepoPath::parse(r"docs\sub\..\guide.md")
                .expect("collapses backslash parent segment")
                .as_str(),
            "docs/guide.md"
        );

        let nested = RepoPath::parse("docs/sub/page.md").expect("nested");
        assert_eq!(nested.file_name(), "page.md");
        assert_eq!(nested.file_stem(), Some("page"));
        assert_eq!(nested.extension(), Some("md"));
        assert_eq!(nested.parent().expect("parent").as_str(), "docs/sub");
        assert_eq!(
            nested
                .resolve_relative("../index.md")
                .expect("parent link")
                .as_str(),
            "docs/index.md"
        );
        assert_eq!(
            nested
                .resolve_relative("../../README.md")
                .expect("root link")
                .as_str(),
            "README.md"
        );
        assert_eq!(
            nested.resolve_relative("../../../outside.md"),
            Err(RepoPathError::EscapesRoot("../../../outside.md".to_owned()))
        );

        let top = RepoPath::parse("README.md").expect("top");
        assert_eq!(top.parent(), None);
        assert_eq!(
            top.resolve_relative("docs/a.md").expect("child").as_str(),
            "docs/a.md"
        );
        assert_eq!(
            top.resolve_relative("../outside.md"),
            Err(RepoPathError::EscapesRoot("../outside.md".to_owned()))
        );

        let dir = RepoPath::parse("docs").expect("dir");
        assert_eq!(
            dir.join("ref/spec.md").expect("join").as_str(),
            "docs/ref/spec.md"
        );
        assert_eq!(
            RepoPath::from_path(Path::new(r"docs\ref\spec.md"))
                .expect("from_path")
                .as_str(),
            "docs/ref/spec.md"
        );

        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let invalid = Path::new(OsStr::from_bytes(b"docs/\xff.md"));
            assert_eq!(
                RepoPath::from_path(invalid),
                Err(RepoPathError::InvalidUtf8)
            );
        }
    }

    #[test]
    fn repo_path_rejects_absolute_traversal_empty_and_nul() {
        for empty in ["", ".", "./", "docs/.."] {
            assert_eq!(
                RepoPath::parse(empty),
                Err(RepoPathError::Empty),
                "expected Empty for `{empty}`"
            );
        }

        assert_eq!(
            RepoPath::parse("docs/a\0b.md"),
            Err(RepoPathError::NullByte)
        );

        for abs in [
            "/etc/passwd",
            r"\etc\passwd",
            r"\\server\share\doc.md",
            r"C:\Users\doc.md",
            "C:/Users/doc.md",
            "c:relative.md",
            "./C:/docs/page.md",
            r".\C:\docs\page.md",
            "a/../C:/docs/page.md",
            "a/../c:relative.md",
        ] {
            assert_eq!(
                RepoPath::parse(abs),
                Err(RepoPathError::Absolute(abs.to_owned())),
                "expected Absolute for `{abs}`"
            );
        }

        let readme = RepoPath::parse("README.md").expect("readme");
        let nested_file = RepoPath::parse("docs/a.md").expect("nested");
        let docs_dir = RepoPath::parse("docs").expect("docs");
        assert_eq!(
            readme.resolve_relative("./C:/docs/page.md"),
            Err(RepoPathError::Absolute("./C:/docs/page.md".to_owned()))
        );
        assert_eq!(
            nested_file.resolve_relative("../C:/docs/page.md"),
            Err(RepoPathError::Absolute("../C:/docs/page.md".to_owned()))
        );
        assert_eq!(
            docs_dir.join("../C:/docs/page.md"),
            Err(RepoPathError::Absolute("../C:/docs/page.md".to_owned()))
        );
        assert_eq!(
            docs_dir.join("C:/docs/page.md"),
            Err(RepoPathError::Absolute("C:/docs/page.md".to_owned()))
        );

        for escape in [
            "..",
            "../secret.md",
            r"..\secret.md",
            "docs/../../secret.md",
            r"docs\..\..\secret.md",
        ] {
            assert_eq!(
                RepoPath::parse(escape),
                Err(RepoPathError::EscapesRoot(escape.to_owned())),
                "expected EscapesRoot for `{escape}`"
            );
        }
    }

    fn pos(line: usize, col: usize) -> Position {
        Position::at(
            NonZeroUsize::new(line).expect("1-based line"),
            NonZeroUsize::new(col).expect("1-based col"),
        )
    }

    #[test]
    fn position_document_omits_location_in_text_and_json() {
        let doc_json = serde_json::to_value(Position::Document).expect("serialize doc pos");
        assert_eq!(doc_json, serde_json::json!({}));
        assert_eq!(Position::Document.to_string(), "");

        let at = pos(12, 5);
        let at_json = serde_json::to_value(at).expect("serialize at pos");
        assert_eq!(at_json, serde_json::json!({ "line": 12, "col": 5 }));
        assert_eq!(at.to_string(), "12:5");

        let file = RepoPath::parse("docs/guide.md").expect("path");
        let doc_finding = Finding::for_builtin(BuiltinRule::Fmt001, file.clone())
            .message("missing frontmatter")
            .remedy("add YAML frontmatter block")
            .build();
        let doc_finding_json = serde_json::to_value(&doc_finding).expect("finding json");
        let obj = doc_finding_json.as_object().expect("json object");
        assert!(!obj.contains_key("line"));
        assert!(!obj.contains_key("col"));
        assert_eq!(doc_finding.location_display(), "docs/guide.md");
        assert!(
            doc_finding
                .format_text()
                .starts_with("error[FMT001] docs/guide.md: ")
        );

        let at_finding = Finding::for_builtin(BuiltinRule::Lnk001, file)
            .position(pos(4, 9))
            .identity(FindingIdentity::LinkTarget("../missing.md".to_owned()))
            .message("broken link")
            .remedy("update target")
            .build();
        let at_finding_json = serde_json::to_value(&at_finding).expect("at finding json");
        assert_eq!(at_finding_json["line"], 4);
        assert_eq!(at_finding_json["col"], 9);
        assert_eq!(at_finding.location_display(), "docs/guide.md:4:9");
        assert!(
            at_finding
                .format_text()
                .starts_with("error[LNK001] docs/guide.md:4:9: ")
        );

        // Custom rule builder with severity override.
        let custom_id = CustomRuleId::parse("no-todo")
            .map(RuleId::Custom)
            .expect("custom rule id");
        let custom_finding = Finding::builder(
            custom_id,
            Severity::Error,
            RepoPath::parse("a.md").expect("a"),
        )
        .severity(Severity::Warning)
        .identity(FindingIdentity::TextMatch("TODO".to_owned()))
        .message("found TODO")
        .remedy("track in GitHub issue")
        .build();
        assert_eq!(custom_finding.severity, Severity::Warning);
        assert_eq!(custom_finding.code.as_str(), "no-todo");
    }

    #[test]
    fn finding_identity_canonical_encoding_is_collision_free() {
        let samples = vec![
            FindingIdentity::Document,
            FindingIdentity::LinkTarget("docs/a.md".to_owned()),
            FindingIdentity::LinkTarget("link:docs/a.md".to_owned()),
            FindingIdentity::LinkTarget("a|b:c%3A%25\n\r\0".to_owned()),
            FindingIdentity::Heading("docs/a.md".to_owned()),
            FindingIdentity::FrontmatterField("docs/a.md".to_owned()),
            FindingIdentity::FilenameDate("docs/a.md".to_owned()),
            FindingIdentity::FilenameDate("date:published".to_owned()),
            FindingIdentity::TextMatch("docs/a.md".to_owned()),
            FindingIdentity::PathRef("docs/a.md".to_owned()),
            FindingIdentity::RegistryEntry("docs/a.md".to_owned()),
            FindingIdentity::GeneratedBlock {
                marker: "index".to_owned(),
                item: None,
            },
            FindingIdentity::GeneratedBlock {
                marker: "index".to_owned(),
                item: Some(String::new()),
            },
            FindingIdentity::GeneratedBlock {
                marker: "index:item".to_owned(),
                item: None,
            },
            FindingIdentity::GeneratedBlock {
                marker: "index".to_owned(),
                item: Some("item".to_owned()),
            },
            FindingIdentity::FactEdge {
                relation: "a:b".to_owned(),
                target: "c".to_owned(),
            },
            FindingIdentity::FactEdge {
                relation: "a".to_owned(),
                target: "b:c".to_owned(),
            },
            FindingIdentity::FactEdge {
                relation: "a%3Ab".to_owned(),
                target: "c".to_owned(),
            },
            FindingIdentity::SemanticItem {
                mode: SemanticMode::ClaimCitation,
                subject: "claim|1:2%25".to_owned(),
            },
            FindingIdentity::SemanticItem {
                mode: SemanticMode::LinkedPair,
                subject: "claim|1:2%25".to_owned(),
            },
        ];

        // Reports of different releases are compared by this exact spelling.
        assert_eq!(samples[3].canonical(), "link:a%7Cb%3Ac%253A%2525%0A%0D%00");
        let mut canonical_set = HashSet::new();
        for identity in &samples {
            let encoded = identity.canonical();
            assert!(
                canonical_set.insert(encoded.clone()),
                "collision on `{encoded}` for {identity:?}"
            );
            assert!(!encoded.contains('|'), "raw pipe in `{encoded}`");
            assert!(!encoded.contains('\n'), "raw newline in `{encoded}`");
            assert!(!encoded.contains('\r'), "raw CR in `{encoded}`");
            assert!(!encoded.contains('\0'), "raw NUL in `{encoded}`");

            assert_eq!(
                serde_json::to_value(identity).expect("serialize identity"),
                serde_json::Value::String(encoded)
            );
        }
    }

    #[test]
    fn finding_sorting_is_deterministic() {
        let a = RepoPath::parse("a.md").expect("a");
        let b = RepoPath::parse("b.md").expect("b");

        let f1 = Finding::for_builtin(BuiltinRule::Fmt001, a.clone())
            .message("m")
            .remedy("r")
            .build();
        let f2 = Finding::for_builtin(BuiltinRule::Lnk001, a.clone())
            .position(pos(2, 1))
            .identity(FindingIdentity::LinkTarget("x.md".to_owned()))
            .message("m")
            .remedy("r")
            .build();
        let f3 = Finding::for_builtin(BuiltinRule::Lnk002, a)
            .position(pos(2, 1))
            .identity(FindingIdentity::LinkTarget("x.md#h".to_owned()))
            .message("m")
            .remedy("r")
            .build();
        let f4 = Finding::for_builtin(BuiltinRule::Str001, b)
            .position(pos(1, 1))
            .identity(FindingIdentity::Heading("dup".to_owned()))
            .message("m")
            .remedy("r")
            .build();

        let expected = vec![f1.clone(), f2.clone(), f3.clone(), f4.clone()];
        let mut shuffled = vec![f4, f3, f1, f2];
        Finding::sort(&mut shuffled);
        assert_eq!(shuffled, expected);
    }

    #[test]
    fn hidden_counts_follow_the_warnings_in_text_and_json() {
        let report = |excused, skipped_links, exempted_paths, skipped_semantic_rules| {
            CheckReport::build(
                17,
                Vec::new(),
                #[cfg(feature = "semantic")]
                None,
                HiddenCounts {
                    excused,
                    skipped_links,
                    exempted_paths,
                    skipped_semantic_rules,
                },
            )
        };
        for (report, text, json) in [
            (report(0, 0, 0, 0), "", ""),
            (
                report(0, 1, 0, 0),
                ", 1 link skipped",
                ",\n  \"skipped_links\": 1",
            ),
            (
                report(0, 0, 1, 0),
                ", 1 path exempted",
                ",\n  \"exempted_paths\": 1",
            ),
            (
                report(0, 0, 0, 1),
                ", 1 semantic rule skipped",
                ",\n  \"skipped_semantic_rules\": 1",
            ),
            (
                report(2, 84, 3, 2),
                ", 2 excused, 84 links skipped, 3 paths exempted, 2 semantic rules skipped",
                ",\n  \"excused\": 2,\n  \"skipped_links\": 84,\n  \"exempted_paths\": 3,\n  \"skipped_semantic_rules\": 2",
            ),
        ] {
            for (summary, findings) in [(true, ""), (false, ",\n  \"findings\": []")] {
                assert_eq!(
                    report.to_text(summary),
                    format!("verdict: pass (17 files, 0 errors, 0 warnings{text})\n")
                );
                assert_eq!(
                    report.to_json(summary).expect("JSON"),
                    format!(
                        "{{\n  \"verdict\": \"pass\",\n  \"files\": 17,\n  \"errors\": 0,\n  \"warnings\": 0{json}{findings}\n}}"
                    )
                );
            }
        }
    }

    #[test]
    fn verdict_exit_codes() {
        assert_eq!(Verdict::Pass.exit_code(false), 0);
        assert_eq!(Verdict::Pass.exit_code(true), 0);
        assert_eq!(Verdict::Warn.exit_code(false), 2);
        assert_eq!(Verdict::Warn.exit_code(true), 1);
        assert_eq!(Verdict::Fail.exit_code(false), 1);
        assert_eq!(Verdict::Fail.exit_code(true), 1);
        assert_eq!(Verdict::Incomplete.exit_code(false), 75);
        assert_eq!(Verdict::Incomplete.exit_code(true), 75);
        #[cfg(feature = "native")]
        assert_eq!(Verdict::Pass.to_exit_code(false), ExitCode::SUCCESS);
        #[cfg(feature = "native")]
        assert_eq!(Verdict::Incomplete.to_exit_code(false), ExitCode::from(75));
    }

    #[cfg(feature = "semantic")]
    #[test]
    fn semantic_outcome_precedence() {
        let complete = SemanticOutcome::Complete;
        assert!(complete.is_complete());

        let incomplete = SemanticOutcome::Incomplete {
            reason: IncompleteReason::TransportError,
            detail: "connection reset after POST".to_owned(),
            billing_uncertain: true,
            failed_item: None,
            remaining_items: None,
        };
        assert!(!incomplete.is_complete());

        // SemanticOutcome::Incomplete fails closed even when deterministic errors exist.
        assert_eq!(Verdict::from_counts(0, 0, None), Verdict::Pass);
        assert_eq!(Verdict::from_counts(0, 1, None), Verdict::Warn);
        assert_eq!(Verdict::from_counts(1, 0, None), Verdict::Fail);
        assert_eq!(Verdict::from_counts(0, 0, Some(&complete)), Verdict::Pass);
        assert_eq!(
            Verdict::from_counts(0, 0, Some(&incomplete)),
            Verdict::Incomplete
        );
        assert_eq!(
            Verdict::from_counts(2, 3, Some(&incomplete)),
            Verdict::Incomplete
        );

        let inc_json = serde_json::to_value(&incomplete).expect("serialize semantic outcome");
        assert_eq!(
            inc_json,
            serde_json::json!({
                "status": "incomplete",
                "reason": "transport_error",
                "detail": "connection reset after POST",
                "billing_uncertain": true
            })
        );
        let comp_json = serde_json::to_value(&complete).expect("serialize complete");
        assert_eq!(comp_json, serde_json::json!({ "status": "complete" }));
    }

    #[cfg(feature = "semantic")]
    #[test]
    fn semantic_failure_site_serializes_and_formats() {
        let site = SemanticFailureSite {
            rule: CustomRuleId::parse("prose-clarity").expect("custom rule"),
            file: RepoPath::parse("docs/guide.md").expect("path"),
            position: Position::Document,
            mode: SemanticMode::Doc,
            subject: "document".to_owned(),
        };
        let with_site = SemanticOutcome::Incomplete {
            reason: IncompleteReason::UpstreamError,
            detail: "decision request failed after dispatch".to_owned(),
            billing_uncertain: true,
            failed_item: Some(site.clone()),
            remaining_items: Some(3),
        };
        let with_site_json = serde_json::to_value(&with_site).expect("serialize with site");
        assert_eq!(
            with_site_json,
            serde_json::json!({
                "status": "incomplete",
                "reason": "upstream_error",
                "detail": "decision request failed after dispatch",
                "billing_uncertain": true,
                "failed_item": {
                    "rule": "prose-clarity",
                    "file": "docs/guide.md",
                    "mode": "doc",
                    "subject": "document"
                },
                "remaining_items": 3
            })
        );

        let positioned_site = SemanticFailureSite {
            rule: CustomRuleId::parse("spec-drift").expect("custom rule"),
            file: RepoPath::parse("guides/g.md").expect("path"),
            position: pos(3, 5),
            mode: SemanticMode::LinkedPair,
            subject: "specs/api.md".to_owned(),
        };
        let positioned_json = serde_json::to_value(&positioned_site).expect("serialize site");
        assert_eq!(
            positioned_json,
            serde_json::json!({
                "rule": "spec-drift",
                "file": "guides/g.md",
                "line": 3,
                "col": 5,
                "mode": "linked_pair",
                "subject": "specs/api.md"
            })
        );
        assert_eq!(
            format_semantic_stop(Some(&site), Some(3)).as_deref(),
            Some("rule `prose-clarity` on docs/guide.md (3 item(s) remaining)")
        );
        assert_eq!(
            format_semantic_stop(Some(&positioned_site), Some(2)).as_deref(),
            Some(
                "rule `spec-drift` on guides/g.md:3:5 (linked_pair `specs/api.md`; 2 item(s) remaining)"
            )
        );
        assert_eq!(
            format_semantic_stop(Some(&positioned_site), None).as_deref(),
            Some("rule `spec-drift` on guides/g.md:3:5 (linked_pair `specs/api.md`)")
        );
        assert_eq!(
            format_semantic_stop(None, Some(4)).as_deref(),
            Some("4 item(s) remaining")
        );
        assert_eq!(format_semantic_stop(None, None), None);
    }

    #[cfg(feature = "semantic")]
    #[test]
    fn rubric_case_serializes_and_formats_scores_cleanly() {
        let score = |value| Score::new(value).expect("score");
        let path = |raw| RubricSubject::Path(RepoPath::parse(raw).expect("path"));

        let single = RubricCase {
            subject: path("a.md"),
            expected: RubricLabel::Fail,
            observed: RubricObserved::Fail,
            items: 1,
            defects: 1,
            scores: vec![score(0.997)],
            spread: None,
        };
        assert_eq!(
            serde_json::to_value(&single).expect("single json"),
            serde_json::json!({
                "path": "a.md",
                "expected": "fail",
                "observed": "fail",
                "items": 1,
                "defects": 1,
                "max_score": 0.997,
                "min_score": 0.997,
                "scores": [0.997]
            })
        );
        assert_eq!(format_rubric_scores(&single, single.items), "; score 0.997");

        let multi = RubricCase {
            subject: path("b.md"),
            expected: RubricLabel::Pass,
            observed: RubricObserved::Pass,
            items: 2,
            defects: 0,
            scores: vec![score(0.001), score(0.4999)],
            spread: None,
        };
        assert_eq!(
            serde_json::to_value(&multi).expect("multi json"),
            serde_json::json!({
                "path": "b.md",
                "expected": "pass",
                "observed": "pass",
                "items": 2,
                "defects": 0,
                "max_score": 0.4999,
                "min_score": 0.001,
                "scores": [0.001, 0.4999]
            })
        );
        assert_eq!(
            format_rubric_scores(&multi, multi.items),
            "; max score 0.4999, min 0.001"
        );

        let partial_one = RubricCase {
            subject: path("c.md"),
            expected: RubricLabel::Fail,
            observed: RubricObserved::Unfinished,
            items: 2,
            defects: 0,
            scores: vec![score(0.1)],
            spread: None,
        };
        assert_eq!(
            format_rubric_scores(&partial_one, partial_one.items),
            "; 1 of 2 scored, score 0.1"
        );

        let partial_many = RubricCase {
            subject: path("d.md"),
            expected: RubricLabel::Pass,
            observed: RubricObserved::Unfinished,
            items: 3,
            defects: 0,
            scores: vec![score(0.4), score(0.1)],
            spread: None,
        };
        assert_eq!(
            format_rubric_scores(&partial_many, partial_many.items),
            "; 2 of 3 scored, max score 0.4, min 0.1"
        );

        let empty = RubricCase {
            subject: path("e.md"),
            expected: RubricLabel::Fail,
            observed: RubricObserved::Unfinished,
            items: 1,
            defects: 0,
            scores: Vec::new(),
            spread: None,
        };
        let empty_json = serde_json::to_value(&empty).expect("empty json");
        assert_eq!(
            empty_json,
            serde_json::json!({
                "path": "e.md",
                "expected": "fail",
                "observed": "unfinished",
                "items": 1,
                "defects": 0
            })
        );
        assert_eq!(format_rubric_scores(&empty, empty.items), "");
    }

    #[test]
    fn rule_summary_prevents_disabled_reason_on_active_rules() {
        let on = RuleSummary::On;
        assert_eq!(on.to_string(), "on");
        let on_json = serde_json::to_value(&on).expect("on json");
        assert_eq!(on_json, serde_json::json!({ "state": "on" }));
        assert!(on_json.get("reason").is_none());

        let cond = RuleSummary::Conditional {
            detail: "matches kind `adr`".to_owned(),
        };
        assert_eq!(cond.to_string(), "conditional (matches kind `adr`)");
        let cond_json = serde_json::to_value(&cond).expect("cond json");
        assert_eq!(
            cond_json,
            serde_json::json!({ "state": "conditional", "detail": "matches kind `adr`" })
        );
        assert!(cond_json.get("reason").is_none());

        let off = RuleSummary::Off {
            reason: "disabled by default".to_owned(),
        };
        assert_eq!(off.to_string(), "off (disabled by default)");
        let off_json = serde_json::to_value(&off).expect("off json");
        assert_eq!(
            off_json,
            serde_json::json!({ "state": "off", "reason": "disabled by default" })
        );
    }
}
