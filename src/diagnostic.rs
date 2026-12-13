//! Core diagnostic, path, verdict, semantic-outcome, and rule-summary domain types.

use std::cmp::Ordering;
use std::error::Error;
use std::ffi::OsStr;
use std::fmt::{self, Write as _};
use std::num::NonZeroUsize;
use std::path::Path;
use std::process::ExitCode;
use std::str::FromStr;

use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use crate::config::{SemanticMode, Severity};
use crate::rules::{BuiltinRule, CustomRuleId, RuleId};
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
    /// Parses and normalizes a raw repository-relative path string.
    pub fn parse(raw: &str) -> Result<Self, RepoPathError> {
        normalize_segments(&[], raw).map(Self)
    }

    /// Parses and normalizes a repository-relative [`Path`].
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

    /// Parent directory inside the repository, or `None` for top-level entries.
    pub fn parent(&self) -> Option<Self> {
        self.0.rsplit_once('/').map(|(dir, _)| Self(dir.to_owned()))
    }

    /// Resolves a relative link or path against this file's parent directory.
    pub fn resolve_relative(&self, relative: &str) -> Result<Self, RepoPathError> {
        let parent_segments: Vec<&str> = match self.0.rsplit_once('/') {
            Some((dir, _)) => dir.split('/').collect(),
            None => Vec::new(),
        };
        normalize_segments(&parent_segments, relative).map(Self)
    }

    /// Resolves a relative path treating `self` as a repository directory.
    pub fn join(&self, relative: &str) -> Result<Self, RepoPathError> {
        let base_segments: Vec<&str> = self.0.split('/').collect();
        normalize_segments(&base_segments, relative).map(Self)
    }
}

fn normalize_segments(base: &[&str], raw: &str) -> Result<String, RepoPathError> {
    if raw.contains('\0') {
        return Err(RepoPathError::NullByte);
    }

    // Convert backslashes before component inspection so Windows-style traversals
    // (`..\secret`, `\etc\passwd`, `C:\foo`) are caught identically on every OS.
    let unified = raw.replace('\\', "/");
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

impl FromStr for RepoPath {
    type Err = RepoPathError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::parse(raw)
    }
}

impl TryFrom<&str> for RepoPath {
    type Error = RepoPathError;

    fn try_from(raw: &str) -> Result<Self, Self::Error> {
        Self::parse(raw)
    }
}

impl TryFrom<String> for RepoPath {
    type Error = RepoPathError;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        Self::parse(&raw)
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

impl<'de> Deserialize<'de> for RepoPath {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(de::Error::custom)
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
    pub const fn at(line: NonZeroUsize, col: NonZeroUsize) -> Self {
        Self::At { line, col }
    }

    /// Attempts to construct a 1-based position, returning `None` if `line` or `col` is `0`.
    pub const fn try_at(line: usize, col: usize) -> Option<Self> {
        match (NonZeroUsize::new(line), NonZeroUsize::new(col)) {
            (Some(line), Some(col)) => Some(Self::At { line, col }),
            _ => None,
        }
    }

    /// Constructs a 1-based position from 0-based line and column indices.
    pub const fn from_zero_based(line_idx: usize, col_idx: usize) -> Self {
        Self::At {
            line: NonZeroUsize::MIN.saturating_add(line_idx),
            col: NonZeroUsize::MIN.saturating_add(col_idx),
        }
    }

    /// Returns `true` when this position is document-scoped.
    pub const fn is_document(self) -> bool {
        matches!(self, Self::Document)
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

impl<'de> Deserialize<'de> for Position {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct PositionVisitor;

        impl<'de> de::Visitor<'de> for PositionVisitor {
            type Value = Position;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(
                    "an empty object or an object with positive 1-based `line` and `col`",
                )
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: de::MapAccess<'de>,
            {
                let mut line: Option<NonZeroUsize> = None;
                let mut col: Option<NonZeroUsize> = None;

                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "line" => {
                            if line.is_some() {
                                return Err(de::Error::duplicate_field("line"));
                            }
                            line = Some(map.next_value()?);
                        }
                        "col" => {
                            if col.is_some() {
                                return Err(de::Error::duplicate_field("col"));
                            }
                            col = Some(map.next_value()?);
                        }
                        unknown => {
                            return Err(de::Error::unknown_field(unknown, &["line", "col"]));
                        }
                    }
                }

                match (line, col) {
                    (None, None) => Ok(Position::Document),
                    (Some(line), Some(col)) => Ok(Position::At { line, col }),
                    (Some(_), None) => Err(de::Error::missing_field("col")),
                    (None, Some(_)) => Err(de::Error::missing_field("line")),
                }
            }
        }

        deserializer.deserialize_map(PositionVisitor)
    }
}

/// Error returned when decoding a canonical [`FindingIdentity`] string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityParseError {
    /// Identity prefix tag was not recognized.
    UnknownTag(String),
    /// Variant received the wrong number of colon-delimited fields.
    WrongArity,
    /// A component contained an unescaped reserved delimiter (`:`, `|`, `\r`, `\n`, `\0`).
    UnescapedDelimiter,
    /// A percent-escape sequence was truncated, non-canonical, or outside the emitted set.
    InvalidEscape,
    /// Semantic identity carried an unrecognized [`SemanticMode`] spelling.
    UnknownSemanticMode(String),
}

impl fmt::Display for IdentityParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownTag(tag) => write!(f, "unknown finding identity tag `{tag}`"),
            Self::WrongArity => f.write_str("unexpected number of fields in finding identity"),
            Self::UnescapedDelimiter => {
                f.write_str("unescaped delimiter character in finding identity")
            }
            Self::InvalidEscape => {
                f.write_str("invalid or non-canonical percent-escape in finding identity")
            }
            Self::UnknownSemanticMode(mode) => {
                write!(f, "unknown semantic mode `{mode}` in finding identity")
            }
        }
    }
}

impl Error for IdentityParseError {}

/// Typed baseline item identity for a [`Finding`].
///
/// Encodes into a collision-free canonical string (`<tag>:<encoded-fields>`)
/// that never embeds raw `:`, `|`, `\r`, `\n`, or `\0` inside field values.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FindingIdentity {
    /// Whole-document finding with no narrower item key (e.g. `FMT001`, `STR005`, `FRZ001`).
    Document,
    /// Link or wikilink destination (`LNK001`–`LNK004`).
    LinkTarget(String),
    /// Heading slug, custom ID, or text (`STR001`, `STR002`, `STR004`, `KND001`).
    Heading(String),
    /// Frontmatter field key (`FMT002`–`FMT005`).
    FrontmatterField(String),
    /// Frontmatter date field compared with the date a file name starts with (`FMT005`).
    ///
    /// Kept apart from [`FindingIdentity::FrontmatterField`], which the directory date
    /// check uses, so a baseline that accepts one never hides the other.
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
    SemanticItem {
        /// Semantic context assembly mode.
        mode: SemanticMode,
        /// Deterministic subject key within the mode (e.g. peer path or claim digest).
        subject: String,
    },
}

impl FindingIdentity {
    /// Returns the collision-free canonical string representation used in JSON and baselines.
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
            Self::SemanticItem { mode, subject } => {
                format!("semantic:{}:{}", mode.as_str(), encode_component(subject))
            }
        }
    }

    /// Parses a canonical identity string produced by [`FindingIdentity::canonical`].
    pub fn parse_canonical(raw: &str) -> Result<Self, IdentityParseError> {
        let mut parts = raw.split(':');
        let tag = parts.next().unwrap_or("");
        let rest: Vec<&str> = parts.collect();

        match (tag, rest.as_slice()) {
            ("doc", []) => Ok(Self::Document),
            ("link", [target]) => Ok(Self::LinkTarget(decode_component(target)?)),
            ("heading", [heading]) => Ok(Self::Heading(decode_component(heading)?)),
            ("frontmatter", [field]) => Ok(Self::FrontmatterField(decode_component(field)?)),
            ("filename_date", [field]) => Ok(Self::FilenameDate(decode_component(field)?)),
            ("match", [text]) => Ok(Self::TextMatch(decode_component(text)?)),
            ("path_ref", [path]) => Ok(Self::PathRef(decode_component(path)?)),
            ("registry", [entry]) => Ok(Self::RegistryEntry(decode_component(entry)?)),
            ("generated", [marker]) => Ok(Self::GeneratedBlock {
                marker: decode_component(marker)?,
                item: None,
            }),
            ("generated", [marker, item]) => Ok(Self::GeneratedBlock {
                marker: decode_component(marker)?,
                item: Some(decode_component(item)?),
            }),
            ("fact", [relation, target]) => Ok(Self::FactEdge {
                relation: decode_component(relation)?,
                target: decode_component(target)?,
            }),
            ("semantic", [mode_str, subject]) => {
                let mode = SemanticMode::parse_str(mode_str).ok_or_else(|| {
                    IdentityParseError::UnknownSemanticMode((*mode_str).to_owned())
                })?;
                Ok(Self::SemanticItem {
                    mode,
                    subject: decode_component(subject)?,
                })
            }
            (
                "doc" | "link" | "heading" | "frontmatter" | "filename_date" | "match" | "path_ref"
                | "registry" | "generated" | "fact" | "semantic",
                _,
            ) => Err(IdentityParseError::WrongArity),
            (unknown, _) => Err(IdentityParseError::UnknownTag(unknown.to_owned())),
        }
    }
}

/// Percent-escapes the delimiters of baseline records and identities (`%`, `:`, `|`,
/// CR, LF, NUL) so an encoded component never contains one of them raw.
pub(crate) fn encode_component(raw: &str) -> String {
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

/// Inverse of [`encode_component`]; accepts only the exact spelling it emits.
pub(crate) fn decode_component(encoded: &str) -> Result<String, IdentityParseError> {
    let mut out = String::with_capacity(encoded.len());
    let mut rest = encoded;

    while let Some(ch) = rest.chars().next() {
        match ch {
            ':' | '|' | '\r' | '\n' | '\0' => {
                return Err(IdentityParseError::UnescapedDelimiter);
            }
            '%' => {
                let Some((seq, tail)) = rest.split_at_checked(3) else {
                    return Err(IdentityParseError::InvalidEscape);
                };
                let decoded = match seq {
                    "%25" => '%',
                    "%3A" => ':',
                    "%7C" => '|',
                    "%0D" => '\r',
                    "%0A" => '\n',
                    "%00" => '\0',
                    _ => return Err(IdentityParseError::InvalidEscape),
                };
                out.push(decoded);
                rest = tail;
            }
            other => {
                out.push(other);
                rest = &rest[other.len_utf8()..];
            }
        }
    }

    Ok(out)
}

impl fmt::Display for FindingIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical())
    }
}

impl FromStr for FindingIdentity {
    type Err = IdentityParseError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::parse_canonical(raw)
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

impl<'de> Deserialize<'de> for FindingIdentity {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse_canonical(&raw).map_err(de::Error::custom)
    }
}

/// Compiler-grade lint diagnostic emitted by built-in, custom, or Tier 3 rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    /// Rule identifier (`Builtin` or validated `Custom`).
    pub code: RuleId,
    /// Diagnostic severity (`error` or `warning`).
    pub severity: Severity,
    /// Normalized repository-relative path of the offending file.
    pub file: RepoPath,
    /// Source location (`Document` omits `line`/`col` in JSON and `:line:col` in text).
    #[serde(flatten)]
    pub position: Position,
    /// Concise problem statement.
    pub message: String,
    /// Concrete one-line fix or candidate suggestion.
    pub remedy: String,
    /// Stable baseline item identity (never derived from line numbers).
    pub identity: FindingIdentity,
}

impl Finding {
    /// Starts a typed builder for a built-in rule, taking its code and default
    /// severity directly from [`crate::rules::BUILTIN_RULES`].
    pub fn for_builtin(rule: BuiltinRule, file: RepoPath) -> FindingBuilder<Missing, Missing> {
        let spec = rule.spec();
        Self::builder(RuleId::Builtin(rule), spec.default_severity, file)
    }

    /// Starts a typed builder for any rule identifier and severity.
    pub fn builder(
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
            message: Missing,
            remedy: Missing,
        }
    }

    /// Sorts findings in the single deterministic order shared by reports and baselines.
    pub fn sort(findings: &mut [Self]) {
        findings.sort();
    }

    /// Formats `file` or `file:line:col`, omitting `:line:col` for [`Position::Document`].
    pub fn location_display(&self) -> String {
        format_location(&self.file, self.position)
    }

    /// Formats this finding for human- and agent-readable text reports.
    pub fn format_text(&self) -> String {
        format!(
            "{}[{}] {}: {}\n  remedy: {}",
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
        self.file
            .cmp(&other.file)
            .then_with(|| self.position.cmp(&other.position))
            .then_with(|| self.code.cmp(&other.code))
            .then_with(|| self.identity.cmp(&other.identity))
            .then_with(|| self.severity.cmp(&other.severity))
            .then_with(|| self.message.cmp(&other.message))
            .then_with(|| self.remedy.cmp(&other.remedy))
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

    /// Sets a 1-based line and column [`Position::At`].
    #[must_use]
    pub fn at(self, line: NonZeroUsize, col: NonZeroUsize) -> Self {
        self.position(Position::At { line, col })
    }

    /// Sets the stable [`FindingIdentity`].
    #[must_use]
    pub fn identity(mut self, identity: FindingIdentity) -> Self {
        self.identity = identity;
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failed_item: Option<SemanticFailureSite>,
        /// Number of scheduled items that remained unfinished when execution stopped.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remaining_items: Option<usize>,
    },
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
enum SemanticOutcomeWire {
    Complete {},
    Incomplete {
        reason: IncompleteReason,
        detail: String,
        billing_uncertain: bool,
        #[serde(default)]
        failed_item: Option<SemanticFailureSite>,
        #[serde(default)]
        remaining_items: Option<usize>,
    },
}

impl<'de> Deserialize<'de> for SemanticOutcome {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match SemanticOutcomeWire::deserialize(deserializer)? {
            SemanticOutcomeWire::Complete {} => Ok(Self::Complete),
            SemanticOutcomeWire::Incomplete {
                reason,
                detail,
                billing_uncertain,
                failed_item,
                remaining_items,
            } => Ok(Self::Incomplete {
                reason,
                detail,
                billing_uncertain,
                failed_item,
                remaining_items,
            }),
        }
    }
}

impl SemanticOutcome {
    /// Returns `true` when all semantic checks completed.
    pub const fn is_complete(&self) -> bool {
        matches!(self, Self::Complete)
    }

    /// Returns `true` when semantic checks stopped incomplete.
    pub const fn is_incomplete(&self) -> bool {
        matches!(self, Self::Incomplete { .. })
    }

    /// Returns `true` when external billing state is uncertain.
    pub const fn billing_uncertain(&self) -> bool {
        matches!(
            self,
            Self::Incomplete {
                billing_uncertain: true,
                ..
            }
        )
    }
}

/// Exit code emitted when Tier 3 semantic execution finishes incomplete (BSD `EX_TEMPFAIL`).
pub const EXIT_CODE_INCOMPLETE: u8 = 75;

/// High-level run verdict driving text reports, JSON output, and process exit codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
    pub const fn from_counts(
        errors: usize,
        warnings: usize,
        semantic: Option<&SemanticOutcome>,
    ) -> Self {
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

    /// Computes a [`Verdict`] directly from emitted findings and an optional Tier 3 outcome.
    pub fn from_findings(findings: &[Finding], semantic: Option<&SemanticOutcome>) -> Self {
        let mut errors = 0usize;
        let mut warnings = 0usize;
        for finding in findings {
            match finding.severity {
                Severity::Error => errors += 1,
                Severity::Warning => warnings += 1,
            }
        }
        Self::from_counts(errors, warnings, semantic)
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
    pub fn to_exit_code(self, deny_warnings: bool) -> ExitCode {
        ExitCode::from(self.exit_code(deny_warnings))
    }
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Tier 3 part of a report: whether the semantic run completed, and its cost evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SemanticReport {
    /// Completion state; an incomplete run makes the whole report incomplete.
    #[serde(flatten)]
    pub outcome: SemanticOutcome,
    /// What the run spent, reserved, and replayed.
    pub cost: Accounting,
}

impl SemanticReport {
    /// Completion state with safe detail, optional failure-site line, and cost evidence.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        match &self.outcome {
            SemanticOutcome::Complete => out.push_str("semantic: complete\n"),
            SemanticOutcome::Incomplete {
                reason,
                detail,
                billing_uncertain,
                failed_item,
                remaining_items,
            } => {
                let billing = if *billing_uncertain {
                    ", billing uncertain"
                } else {
                    ""
                };
                // Writing to a `String` cannot fail.
                let _ = writeln!(out, "semantic: incomplete ({reason}{billing}): {detail}");
                if let Some(stopped) = format_semantic_stop(failed_item.as_ref(), *remaining_items)
                {
                    let _ = writeln!(out, "semantic stopped: {stopped}");
                }
            }
        }
        let _ = writeln!(out, "semantic cost: {}", self.cost);
        out
    }
}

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
/// construction, so a report can never disagree with what it lists. Findings a baseline
/// hid are only counted: they are not listed and never change the verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckReport {
    findings: Vec<Finding>,
    errors: usize,
    warnings: usize,
    baselined: Option<usize>,
    semantic: Option<SemanticReport>,
    verdict: Verdict,
}

/// JSON shape of a [`CheckReport`]; `--summary` leaves `findings` out, `baselined` is
/// present only when a baseline was read, and `semantic` only when Tier 3 was requested.
#[derive(Serialize)]
struct CheckReportWire<'a> {
    verdict: Verdict,
    errors: usize,
    warnings: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    baselined: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    semantic: Option<&'a SemanticReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    findings: Option<&'a [Finding]>,
}

impl CheckReport {
    /// Builds the report of a deterministic run for `findings`, reported in the order given.
    pub fn new(findings: Vec<Finding>) -> Self {
        Self::build(findings, None, None)
    }

    /// Builds the report of a run that requested Tier 3. An incomplete `semantic`
    /// outcome makes the verdict incomplete whatever was found.
    pub fn with_semantic(findings: Vec<Finding>, semantic: SemanticReport) -> Self {
        Self::build(findings, Some(semantic), None)
    }

    /// Builds the report for the `findings` left to report. `baselined` is how many more
    /// a baseline hid, or `None` when the run read no baseline.
    pub(crate) fn build(
        findings: Vec<Finding>,
        semantic: Option<SemanticReport>,
        baselined: Option<usize>,
    ) -> Self {
        let errors = findings
            .iter()
            .filter(|finding| finding.severity == Severity::Error)
            .count();
        let warnings = findings.len() - errors;
        let outcome = semantic.as_ref().map(|semantic| &semantic.outcome);
        Self {
            verdict: Verdict::from_counts(errors, warnings, outcome),
            findings,
            errors,
            warnings,
            baselined,
            semantic,
        }
    }

    /// Reported findings.
    pub fn findings(&self) -> &[Finding] {
        &self.findings
    }

    /// Number of error findings.
    pub const fn errors(&self) -> usize {
        self.errors
    }

    /// Number of warning findings.
    pub const fn warnings(&self) -> usize {
        self.warnings
    }

    /// Number of findings a baseline hid; `None` when the run read no baseline.
    pub const fn baselined(&self) -> Option<usize> {
        self.baselined
    }

    /// Tier 3 outcome and cost; `None` when Tier 3 was not requested.
    pub const fn semantic(&self) -> Option<&SemanticReport> {
        self.semantic.as_ref()
    }

    /// Verdict of the run.
    pub const fn verdict(&self) -> Verdict {
        self.verdict
    }

    /// Renders every finding, the Tier 3 lines of a semantic run, and the verdict line;
    /// `summary` leaves the findings out. A run that read a baseline also counts the
    /// findings it hid, as in `verdict: pass (0 errors, 0 warnings, 12 baselined)`.
    pub fn to_text(&self, summary: bool) -> String {
        let mut out = String::new();
        if !summary {
            for finding in &self.findings {
                out.push_str(&finding.format_text());
                out.push_str("\n\n");
            }
        }
        if let Some(semantic) = &self.semantic {
            out.push_str(&semantic.to_text());
        }
        let plural = |count: usize| if count == 1 { "" } else { "s" };
        let baselined = self
            .baselined
            .map_or_else(String::new, |hidden| format!(", {hidden} baselined"));
        // Writing to a `String` cannot fail.
        let _ = writeln!(
            out,
            "verdict: {} ({} error{}, {} warning{}{baselined})",
            self.verdict,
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
            errors: self.errors,
            warnings: self.warnings,
            baselined: self.baselined,
            semantic: self.semantic.as_ref(),
            findings: (!summary).then_some(self.findings.as_slice()),
        })
    }
}

/// Label of a `lint-rubric` case: what the rule should decide about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RubricLabel {
    /// Free of the defect: every item must be judged clean.
    Pass,
    /// Has the defect: at least one item must be judged defective.
    Fail,
}

impl RubricLabel {
    /// Canonical lowercase wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
        }
    }
}

/// What a `lint-rubric` run decided about a case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RubricObserved {
    /// Every item of the case was judged clean.
    Pass,
    /// At least one item was judged defective.
    Fail,
    /// The run stopped before the case was settled; this is not a pass.
    Unfinished,
}

impl RubricObserved {
    /// Canonical lowercase wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Unfinished => "unfinished",
        }
    }
}

/// One labeled case of a `lint-rubric` run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RubricCase {
    /// The labeled document.
    pub path: RepoPath,
    /// Its label.
    pub expected: RubricLabel,
    /// What the rule decided.
    pub observed: RubricObserved,
    /// Items the rule assembles from the case.
    pub items: usize,
    /// Finished items judged defective.
    pub defects: usize,
    /// Validated `noul` scores of the finished items belonging to this case, in item order.
    pub scores: Vec<Score>,
}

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

#[derive(Serialize)]
struct RubricCaseWire<'a> {
    path: &'a RepoPath,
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
}

impl Serialize for RubricCase {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        RubricCaseWire {
            path: &self.path,
            expected: self.expected,
            observed: self.observed,
            items: self.items,
            defects: self.defects,
            max_score: self.max_score(),
            min_score: self.min_score(),
            scores: &self.scores,
        }
        .serialize(serializer)
    }
}

/// Result of one `doclint lint-rubric` run: expected against observed, case by case.
///
/// A mismatch fails the calibration whatever the rule's severity, and an incomplete
/// Tier 3 outcome makes the verdict incomplete whatever matched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RubricReport {
    verdict: Verdict,
    rule: RuleId,
    matched: usize,
    mismatched: usize,
    unfinished: usize,
    cases: Vec<RubricCase>,
    semantic: SemanticReport,
}

impl RubricReport {
    /// Builds the report of `rule` for `cases`, reported in the order given.
    pub fn new(rule: RuleId, cases: Vec<RubricCase>, semantic: SemanticReport) -> Self {
        let count = |wanted| cases.iter().filter(|case| case.matched() == wanted).count();
        let (matched, mismatched, unfinished) =
            (count(Some(true)), count(Some(false)), count(None));
        Self {
            verdict: Verdict::from_counts(mismatched, 0, Some(&semantic.outcome)),
            rule,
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
        for case in &self.cases {
            let status = match case.matched() {
                Some(true) => "match",
                Some(false) => "MISMATCH",
                None => "unfinished",
            };
            let scores = format_rubric_scores(case);
            // Writing to a `String` cannot fail.
            let _ = writeln!(
                out,
                "{status:<10}  {}: expected {}, observed {} ({} of {} item(s) defective{scores})",
                case.path,
                case.expected.as_str(),
                case.observed.as_str(),
                case.defects,
                case.items,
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

/// Formats score telemetry for a [`RubricCase`] line, returning empty when no items finished.
fn format_rubric_scores(case: &RubricCase) -> String {
    let (Some(min), Some(max)) = (case.min_score(), case.max_score()) else {
        return String::new();
    };
    let scored = case.scores.len();
    let partial = if scored < case.items {
        format!("{scored} of {} scored, ", case.items)
    } else {
        String::new()
    };
    if scored == 1 {
        format!("; {partial}score {max}")
    } else {
        format!("; {partial}max score {max}, min {min}")
    }
}

/// Effective activation state of a rule shared by `doclint rules` and `--explain`.
///
/// Active states (`On` and `Conditional`) cannot carry a disabled reason by construction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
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

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum RuleSummaryWire {
    On {},
    Conditional { detail: String },
    Off { reason: String },
}

impl<'de> Deserialize<'de> for RuleSummary {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match RuleSummaryWire::deserialize(deserializer)? {
            RuleSummaryWire::On {} => Ok(Self::On),
            RuleSummaryWire::Conditional { detail } => Ok(Self::Conditional { detail }),
            RuleSummaryWire::Off { reason } => Ok(Self::Off { reason }),
        }
    }
}

impl RuleSummary {
    /// Returns `true` when the rule is active (`On` or `Conditional`).
    pub const fn is_active(&self) -> bool {
        matches!(self, Self::On | Self::Conditional { .. })
    }
}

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
    fn repo_path_normalizes_valid_inputs_and_resolves_relatives() {
        assert_eq!(
            RepoPath::parse("docs/guide.md").expect("valid").as_str(),
            "docs/guide.md"
        );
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

        // Deserialization enforces the same validation boundary.
        let deserialized: RepoPath =
            serde_json::from_str(r#""docs\\guide.md""#).expect("valid serde path");
        assert_eq!(deserialized.as_str(), "docs/guide.md");
        assert!(serde_json::from_str::<RepoPath>(r#""..\\secret.md""#).is_err());
        assert!(serde_json::from_str::<RepoPath>(r#""/abs/path.md""#).is_err());
    }

    #[test]
    fn position_document_omits_location_in_text_and_json() {
        let doc_json = serde_json::to_value(Position::Document).expect("serialize doc pos");
        assert_eq!(doc_json, serde_json::json!({}));
        assert_eq!(
            serde_json::from_value::<Position>(doc_json).expect("deserialize doc pos"),
            Position::Document
        );
        assert_eq!(Position::Document.to_string(), "");
        assert!(Position::Document.is_document());

        let at = Position::try_at(12, 5).expect("1-based position");
        let at_json = serde_json::to_value(at).expect("serialize at pos");
        assert_eq!(at_json, serde_json::json!({ "line": 12, "col": 5 }));
        assert_eq!(
            serde_json::from_value::<Position>(at_json).expect("deserialize at pos"),
            at
        );
        assert_eq!(at.to_string(), "12:5");
        assert!(!at.is_document());
        assert_eq!(
            Position::from_zero_based(0, 0),
            Position::at(NonZeroUsize::MIN, NonZeroUsize::MIN)
        );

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
        let roundtrip: Finding =
            serde_json::from_value(doc_finding_json).expect("finding roundtrip");
        assert_eq!(roundtrip, doc_finding);

        let at_finding = Finding::for_builtin(BuiltinRule::Lnk001, file)
            .at(
                NonZeroUsize::new(4).expect("non-zero"),
                NonZeroUsize::new(9).expect("non-zero"),
            )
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
        let at_roundtrip: Finding =
            serde_json::from_value(at_finding_json).expect("at finding roundtrip");
        assert_eq!(at_roundtrip, at_finding);

        // Custom rule builder with severity override.
        let custom_id = RuleId::parse("no-todo").expect("custom rule id");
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
    fn position_rejects_zero_partial_and_unknown_coordinates() {
        assert_eq!(Position::try_at(0, 1), None);
        assert_eq!(Position::try_at(1, 0), None);
        assert_eq!(Position::try_at(0, 0), None);

        for bad_pos in [
            r#"{"line": 0, "col": 1}"#,
            r#"{"line": 1, "col": 0}"#,
            r#"{"line": 0, "col": 0}"#,
            r#"{"line": 1}"#,
            r#"{"col": 1}"#,
            r#"{"lines": 1, "col": 1}"#,
        ] {
            assert!(
                serde_json::from_str::<Position>(bad_pos).is_err(),
                "expected error for `{bad_pos}`"
            );
        }

        // Partial or zero flattened location in Finding JSON fails closed.
        for bad_finding in [
            serde_json::json!({
                "code": "LNK001",
                "severity": "error",
                "file": "docs/guide.md",
                "line": 4,
                "message": "broken link",
                "remedy": "update target",
                "identity": "doc"
            }),
            serde_json::json!({
                "code": "LNK001",
                "severity": "error",
                "file": "docs/guide.md",
                "line": 0,
                "col": 1,
                "message": "broken link",
                "remedy": "update target",
                "identity": "doc"
            }),
            serde_json::json!({
                "code": "LNK001",
                "severity": "error",
                "file": "docs/guide.md",
                "line": 1,
                "col": 0,
                "message": "broken link",
                "remedy": "update target",
                "identity": "doc"
            }),
        ] {
            assert!(serde_json::from_value::<Finding>(bad_finding).is_err());
        }
    }

    #[test]
    fn finding_identity_canonical_encoding_is_collision_free_and_roundtrips() {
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

            let decoded = FindingIdentity::parse_canonical(&encoded).expect("decode canonical");
            assert_eq!(&decoded, identity);

            let json = serde_json::to_string(identity).expect("serialize identity");
            let from_json: FindingIdentity =
                serde_json::from_str(&json).expect("deserialize identity");
            assert_eq!(&from_json, identity);
        }
    }

    #[test]
    fn finding_identity_rejects_malformed_canonical_strings() {
        assert_eq!(
            FindingIdentity::parse_canonical("doc:"),
            Err(IdentityParseError::WrongArity)
        );
        assert_eq!(
            FindingIdentity::parse_canonical("link:a:b"),
            Err(IdentityParseError::WrongArity)
        );
        assert_eq!(
            FindingIdentity::parse_canonical("fact:only_one"),
            Err(IdentityParseError::WrongArity)
        );
        assert_eq!(
            FindingIdentity::parse_canonical("filename_date:a:b"),
            Err(IdentityParseError::WrongArity)
        );
        assert_eq!(
            FindingIdentity::parse_canonical("generated:a:b:c"),
            Err(IdentityParseError::WrongArity)
        );
        assert_eq!(
            FindingIdentity::parse_canonical("unknown:x"),
            Err(IdentityParseError::UnknownTag("unknown".to_owned()))
        );
        assert_eq!(
            FindingIdentity::parse_canonical("link:bad|pipe"),
            Err(IdentityParseError::UnescapedDelimiter)
        );
        assert_eq!(
            FindingIdentity::parse_canonical("link:bad%2"),
            Err(IdentityParseError::InvalidEscape)
        );
        assert_eq!(
            FindingIdentity::parse_canonical("link:bad%ZZ"),
            Err(IdentityParseError::InvalidEscape)
        );
        assert_eq!(
            FindingIdentity::parse_canonical("link:notes%20draft.md"),
            Err(IdentityParseError::InvalidEscape)
        );
        assert_eq!(
            FindingIdentity::parse_canonical("link:a%3ab"),
            Err(IdentityParseError::InvalidEscape)
        );
        assert_eq!(
            FindingIdentity::parse_canonical("link:%FF"),
            Err(IdentityParseError::InvalidEscape)
        );
        assert_eq!(
            FindingIdentity::parse_canonical("link:%é"),
            Err(IdentityParseError::InvalidEscape)
        );
        assert_eq!(
            FindingIdentity::parse_canonical("semantic:bogus:subj"),
            Err(IdentityParseError::UnknownSemanticMode("bogus".to_owned()))
        );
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
            .position(Position::try_at(2, 1).expect("pos"))
            .identity(FindingIdentity::LinkTarget("x.md".to_owned()))
            .message("m")
            .remedy("r")
            .build();
        let f3 = Finding::for_builtin(BuiltinRule::Lnk002, a)
            .position(Position::try_at(2, 1).expect("pos"))
            .identity(FindingIdentity::LinkTarget("x.md#h".to_owned()))
            .message("m")
            .remedy("r")
            .build();
        let f4 = Finding::for_builtin(BuiltinRule::Str001, b)
            .position(Position::try_at(1, 1).expect("pos"))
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
    fn verdict_exit_codes_and_semantic_outcome_precedence() {
        assert_eq!(Verdict::Pass.exit_code(false), 0);
        assert_eq!(Verdict::Pass.exit_code(true), 0);
        assert_eq!(Verdict::Warn.exit_code(false), 2);
        assert_eq!(Verdict::Warn.exit_code(true), 1);
        assert_eq!(Verdict::Fail.exit_code(false), 1);
        assert_eq!(Verdict::Fail.exit_code(true), 1);
        assert_eq!(Verdict::Incomplete.exit_code(false), 75);
        assert_eq!(Verdict::Incomplete.exit_code(true), 75);
        assert_eq!(Verdict::Pass.to_exit_code(false), ExitCode::SUCCESS);
        assert_eq!(Verdict::Incomplete.to_exit_code(false), ExitCode::from(75));

        let complete = SemanticOutcome::Complete;
        assert!(complete.is_complete());
        assert!(!complete.is_incomplete());
        assert!(!complete.billing_uncertain());

        let incomplete = SemanticOutcome::Incomplete {
            reason: IncompleteReason::TransportError,
            detail: "connection reset after POST".to_owned(),
            billing_uncertain: true,
            failed_item: None,
            remaining_items: None,
        };
        assert!(!incomplete.is_complete());
        assert!(incomplete.is_incomplete());
        assert!(incomplete.billing_uncertain());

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
        assert_eq!(
            serde_json::from_value::<SemanticOutcome>(comp_json).expect("roundtrip complete"),
            complete
        );

        let inc_roundtrip: SemanticOutcome =
            serde_json::from_value(inc_json).expect("deserialize semantic outcome");
        assert_eq!(inc_roundtrip, incomplete);

        // Contradictory wire payloads fail closed instead of decoding as `Complete`.
        for bad_outcome in [
            serde_json::json!({
                "status": "complete",
                "reason": "transport_error",
                "detail": "connection reset",
                "billing_uncertain": true
            }),
            serde_json::json!({
                "status": "complete",
                "billing_uncertain": true
            }),
            serde_json::json!({
                "status": "complete",
                "reason": null
            }),
            serde_json::json!({
                "status": "incomplete",
                "reason": "transport_error",
                "detail": "x",
                "billing_uncertain": true,
                "unexpected": 1
            }),
        ] {
            assert!(serde_json::from_value::<SemanticOutcome>(bad_outcome).is_err());
        }

        let file = RepoPath::parse("docs/a.md").expect("file");
        let warn_finding = Finding::for_builtin(BuiltinRule::Fmt003, file.clone())
            .message("unknown key")
            .remedy("remove key")
            .build();
        let err_finding = Finding::for_builtin(BuiltinRule::Lnk001, file)
            .message("broken link")
            .remedy("fix link")
            .build();
        assert_eq!(Verdict::from_findings(&[], None), Verdict::Pass);
        assert_eq!(
            Verdict::from_findings(std::slice::from_ref(&warn_finding), None),
            Verdict::Warn
        );
        assert_eq!(
            Verdict::from_findings(&[warn_finding, err_finding], None),
            Verdict::Fail
        );
    }

    #[test]
    fn semantic_failure_site_roundtrips_formats_and_fails_closed() {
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
        assert_eq!(
            serde_json::from_value::<SemanticOutcome>(with_site_json).expect("roundtrip with site"),
            with_site
        );

        let positioned_site = SemanticFailureSite {
            rule: CustomRuleId::parse("spec-drift").expect("custom rule"),
            file: RepoPath::parse("guides/g.md").expect("path"),
            position: Position::try_at(3, 5).expect("pos"),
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
            serde_json::from_value::<SemanticFailureSite>(positioned_json).expect("roundtrip site"),
            positioned_site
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

    #[test]
    fn semantic_failure_site_rejects_contradictory_wire_payloads() {
        for bad_outcome in [
            serde_json::json!({
                "status": "complete",
                "remaining_items": 1
            }),
            serde_json::json!({
                "status": "complete",
                "failed_item": {
                    "rule": "tone",
                    "file": "docs/a.md",
                    "mode": "doc",
                    "subject": "document"
                }
            }),
            serde_json::json!({
                "status": "incomplete",
                "reason": "upstream_error",
                "detail": "x",
                "billing_uncertain": true,
                "failed_item": {
                    "rule": "LNK001",
                    "file": "docs/a.md",
                    "mode": "doc",
                    "subject": "document"
                }
            }),
            serde_json::json!({
                "status": "incomplete",
                "reason": "upstream_error",
                "detail": "x",
                "billing_uncertain": true,
                "failed_item": {
                    "rule": "tone",
                    "file": "docs/a.md",
                    "line": 1,
                    "mode": "doc",
                    "subject": "document"
                }
            }),
            serde_json::json!({
                "status": "incomplete",
                "reason": "upstream_error",
                "detail": "x",
                "billing_uncertain": true,
                "failed_item": {
                    "rule": "tone",
                    "file": "docs/a.md",
                    "mode": "doc",
                    "subject": "document",
                    "extra": true
                }
            }),
        ] {
            assert!(
                serde_json::from_value::<SemanticOutcome>(bad_outcome.clone()).is_err(),
                "expected rejection for {bad_outcome}"
            );
        }
    }

    #[test]
    fn rubric_case_serializes_and_formats_scores_cleanly() {
        let score = |value| Score::new(value).expect("score");
        let path = |raw| RepoPath::parse(raw).expect("path");

        let single = RubricCase {
            path: path("a.md"),
            expected: RubricLabel::Fail,
            observed: RubricObserved::Fail,
            items: 1,
            defects: 1,
            scores: vec![score(0.997)],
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
        assert_eq!(format_rubric_scores(&single), "; score 0.997");

        let multi = RubricCase {
            path: path("b.md"),
            expected: RubricLabel::Pass,
            observed: RubricObserved::Pass,
            items: 2,
            defects: 0,
            scores: vec![score(0.001), score(0.4999)],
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
            format_rubric_scores(&multi),
            "; max score 0.4999, min 0.001"
        );

        let partial_one = RubricCase {
            path: path("c.md"),
            expected: RubricLabel::Fail,
            observed: RubricObserved::Unfinished,
            items: 2,
            defects: 0,
            scores: vec![score(0.1)],
        };
        assert_eq!(
            format_rubric_scores(&partial_one),
            "; 1 of 2 scored, score 0.1"
        );

        let partial_many = RubricCase {
            path: path("d.md"),
            expected: RubricLabel::Pass,
            observed: RubricObserved::Unfinished,
            items: 3,
            defects: 0,
            scores: vec![score(0.4), score(0.1)],
        };
        assert_eq!(
            format_rubric_scores(&partial_many),
            "; 2 of 3 scored, max score 0.4, min 0.1"
        );

        let empty = RubricCase {
            path: path("e.md"),
            expected: RubricLabel::Fail,
            observed: RubricObserved::Unfinished,
            items: 1,
            defects: 0,
            scores: Vec::new(),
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
        assert_eq!(format_rubric_scores(&empty), "");
    }

    #[test]
    fn rule_summary_prevents_disabled_reason_on_active_rules() {
        let on = RuleSummary::On;
        assert!(on.is_active());
        assert_eq!(on.to_string(), "on");
        let on_json = serde_json::to_value(&on).expect("on json");
        assert_eq!(on_json, serde_json::json!({ "state": "on" }));
        assert!(on_json.get("reason").is_none());
        assert_eq!(
            serde_json::from_value::<RuleSummary>(on_json).expect("roundtrip on"),
            on
        );

        let cond = RuleSummary::Conditional {
            detail: "matches kind `adr`".to_owned(),
        };
        assert!(cond.is_active());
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
        assert!(!off.is_active());
        assert_eq!(off.to_string(), "off (disabled by default)");
        let off_json = serde_json::to_value(&off).expect("off json");
        assert_eq!(
            off_json,
            serde_json::json!({ "state": "off", "reason": "disabled by default" })
        );
        assert_eq!(
            serde_json::from_value::<RuleSummary>(off_json).expect("roundtrip"),
            off
        );

        // Contradictory wire payloads cannot attach a disabled reason to active states.
        assert!(
            serde_json::from_value::<RuleSummary>(serde_json::json!({
                "state": "on",
                "reason": "disabled by default"
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<RuleSummary>(serde_json::json!({
                "state": "conditional",
                "detail": "adr",
                "reason": "disabled"
            }))
            .is_err()
        );
    }
}
