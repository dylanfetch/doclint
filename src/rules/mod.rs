//! Built-in rule registry, strongly typed rule identifiers, and the built-in and custom
//! checkers.

use std::borrow::Borrow;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::hash::{Hash, Hasher};

use serde::{Serialize, Serializer};

use crate::config::{
    CompiledPolicy, DocPolicy, DocScope, FrontmatterSchema, Kind, Settings, Severity,
};
use crate::diagnostic::{Finding, FindingBuilder, RepoPath};
use crate::workspace::{LoadedDoc, LoadedDocs, PathIndex, Selection, WorkspaceError};

pub(crate) mod custom;
pub(crate) mod exceptions;
mod frontmatter;
mod links;
mod structure;

#[cfg(test)]
#[cfg(feature = "native")]
mod tests;

/// Reserved selector keyword handled by `doclint.toml` policy selectors.
pub const RESERVED_ALL_SELECTOR: &str = "ALL";

/// Execution tier for a lint rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg(any(feature = "native", test))]
pub enum RuleTier {
    /// Single-document deterministic AST, structure, frontmatter, pattern, and vocabulary checks.
    Tier1,
    /// Whole-corpus link/anchor/wikilink graph, paths, registries, facts, and frozen scope checks.
    Tier2,
    /// Opt-in calibrated binary decision-model semantic checks.
    Tier3,
}

#[cfg(any(feature = "native", test))]
impl RuleTier {
    /// Canonical lowercase wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tier1 => "tier1",
            Self::Tier2 => "tier2",
            Self::Tier3 => "tier3",
        }
    }
}

#[cfg(any(feature = "native", test))]
impl fmt::Display for RuleTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Kind-level configuration a built-in rule requires before it can produce a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindRequirement {
    /// Applies to every document of the rule's required scope, classified or not.
    None,
    /// Requires a kind whose `[kinds.frontmatter]` declares conditionals or constrained
    /// fields (`FMT002`).
    FrontmatterConstraints,
    /// Requires a kind whose `[kinds.frontmatter]` sets `allow_unknown = false` (`FMT003`).
    ClosedFrontmatter,
    /// Requires a kind whose `[kinds.frontmatter]` declares aliases or deprecated fields
    /// (`FMT004`).
    RenamedFrontmatterKeys,
    /// Requires a kind whose `[kinds.frontmatter]` configures filename or date checks
    /// (`FMT005`).
    FilenameOrDateChecks,
    /// Requires a kind that declares `required_headings` (`KND001`).
    RequiredHeadings,
    /// Requires a kind that declares `required_phrases` (`KND002`).
    RequiredPhrases,
}

impl KindRequirement {
    /// Returns `true` when documents of `kind` (`None` for unclassified) satisfy this
    /// requirement.
    pub fn satisfied_by(self, kind: Option<&Kind>) -> bool {
        match self {
            Self::None => true,
            Self::FrontmatterConstraints => kind
                .and_then(|kind| kind.frontmatter.as_ref())
                .is_some_and(FrontmatterSchema::has_field_constraints),
            Self::ClosedFrontmatter => kind
                .and_then(|kind| kind.frontmatter.as_ref())
                .is_some_and(|schema| !schema.allow_unknown),
            Self::RenamedFrontmatterKeys => kind
                .and_then(|kind| kind.frontmatter.as_ref())
                .is_some_and(FrontmatterSchema::has_renamed_keys),
            Self::FilenameOrDateChecks => kind
                .and_then(|kind| kind.frontmatter.as_ref())
                .is_some_and(FrontmatterSchema::has_naming_checks),
            Self::RequiredHeadings => kind.is_some_and(|kind| !kind.required_headings.is_empty()),
            Self::RequiredPhrases => kind.is_some_and(|kind| !kind.required_phrases.is_empty()),
        }
    }

    /// Explanation for `doclint rules` and `--explain` when no active kind satisfies this
    /// requirement; `None` when the rule requires no kind configuration.
    #[cfg(any(feature = "native", test))]
    pub fn off_reason(self, only_non_live: bool) -> Option<String> {
        let kind = if only_non_live { "live kind" } else { "kind" };
        let clause = match self {
            Self::None => return None,
            Self::FrontmatterConstraints => "declares frontmatter field constraints",
            Self::ClosedFrontmatter => "sets `allow_unknown = false`",
            Self::RenamedFrontmatterKeys => "declares aliases or deprecated fields",
            Self::FilenameOrDateChecks => "configures filename or date checks",
            Self::RequiredHeadings => "declares `required_headings`",
            Self::RequiredPhrases => "declares `required_phrases`",
        };
        Some(format!("no {kind} {clause}"))
    }
}

/// Static specification owned by [`BUILTIN_RULES`] for one built-in rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinRuleSpec {
    /// Typed built-in rule variant.
    pub rule: BuiltinRule,
    /// Canonical rule code (e.g. `LNK001`).
    pub code: &'static str,
    /// Engine tier where this rule executes.
    #[cfg(any(feature = "native", test))]
    pub tier: RuleTier,
    /// Document scope required for this rule to apply.
    pub required_scope: DocScope,
    /// Kind-level configuration required before this rule can produce a finding.
    pub kind_requirement: KindRequirement,
    /// Whether this rule is active when global `select` is unset.
    pub default_enabled: bool,
    /// Default diagnostic severity emitted by checkers.
    pub default_severity: Severity,
    /// Concise one-line rule summary for `doclint rules` and `--explain`.
    #[cfg(any(feature = "native", test))]
    pub summary: &'static str,
}

impl BuiltinRuleSpec {
    /// Returns `true` when this rule applies to documents in `scope`.
    pub const fn applies_to_scope(&self, scope: DocScope) -> bool {
        matches!(
            (self.required_scope, scope),
            (DocScope::Live, DocScope::Live)
                | (DocScope::Archive, DocScope::Archive)
                | (DocScope::Frozen, DocScope::Frozen)
        )
    }

    /// Returns `true` when documents of `kind` (`None` for unclassified) satisfy this
    /// rule's kind-configuration requirement.
    pub fn applies_to_kind(&self, kind: Option<&Kind>) -> bool {
        self.kind_requirement.satisfied_by(kind)
    }

    /// Explanation when no active kind satisfies this rule's kind-configuration
    /// requirement; `None` when the rule requires no kind configuration.
    #[cfg(any(feature = "native", test))]
    pub fn unconfigured_reason(&self, only_non_live: bool) -> Option<String> {
        self.kind_requirement.off_reason(only_non_live)
    }
}

macro_rules! define_builtin_rules {
    (
        $(
            $(#[$meta:meta])*
            $variant:ident => {
                code: $code:literal,
                tier: $tier:expr,
                scope: $scope:expr,
                kind_requirement: $kind_requirement:expr,
                default_enabled: $enabled:literal,
                severity: $severity:expr,
                summary: $summary:literal,
            }
        ),+ $(,)?
    ) => {
        /// Exhaustive enumeration of all built-in `doclint` rules.
        ///
        /// Generated together with [`BUILTIN_RULES`] and
        /// [`BuiltinRule::spec`] from a single declaration so variants and registry
        /// metadata cannot drift.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum BuiltinRule {
            $(
                $(#[$meta])*
                $variant,
            )+
        }

        /// Single-source metadata registry for all built-in `doclint` rules.
        pub const BUILTIN_RULES: &[BuiltinRuleSpec] = &[
            $(
                BuiltinRuleSpec {
                    rule: BuiltinRule::$variant,
                    code: $code,
                    #[cfg(any(feature = "native", test))]
                    tier: $tier,
                    required_scope: $scope,
                    kind_requirement: $kind_requirement,
                    default_enabled: $enabled,
                    default_severity: $severity,
                    #[cfg(any(feature = "native", test))]
                    summary: $summary,
                },
            )+
        ];

        impl BuiltinRule {
            /// All built-in rules in canonical registry order.
            #[cfg(test)]
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            /// Returns the static metadata specification for this built-in rule.
            pub const fn spec(self) -> &'static BuiltinRuleSpec {
                &BUILTIN_RULES[self as usize]
            }
        }
    };
}

define_builtin_rules! {
    /// Duplicate heading ID or reserved layout ID collision.
    Str001 => {
        code: "STR001",
        tier: RuleTier::Tier1,
        scope: DocScope::Live,
        kind_requirement: KindRequirement::None,
        default_enabled: true,
        severity: Severity::Error,
        summary: "Duplicate heading ID or reserved layout ID collision",
    },
    /// Empty ghost heading with no visible title text.
    Str002 => {
        code: "STR002",
        tier: RuleTier::Tier1,
        scope: DocScope::Live,
        kind_requirement: KindRequirement::None,
        default_enabled: true,
        severity: Severity::Warning,
        summary: "Empty ghost heading with no visible text",
    },
    /// Raw HTML in Markdown body (opt-in).
    Str003 => {
        code: "STR003",
        tier: RuleTier::Tier1,
        scope: DocScope::Live,
        kind_requirement: KindRequirement::None,
        default_enabled: false,
        severity: Severity::Warning,
        summary: "Raw HTML in Markdown body",
    },
    /// Level-1 heading in document body (opt-in).
    Str004 => {
        code: "STR004",
        tier: RuleTier::Tier1,
        scope: DocScope::Live,
        kind_requirement: KindRequirement::None,
        default_enabled: false,
        severity: Severity::Warning,
        summary: "Level-1 heading inside document body",
    },
    /// Unclosed fenced code block reaching end of file.
    Str005 => {
        code: "STR005",
        tier: RuleTier::Tier1,
        scope: DocScope::Live,
        kind_requirement: KindRequirement::None,
        default_enabled: true,
        severity: Severity::Error,
        summary: "Unclosed fenced code block reaching end of file",
    },
    /// Missing link target, malformed URL, or URL of an undeclared scheme.
    Lnk001 => {
        code: "LNK001",
        tier: RuleTier::Tier2,
        scope: DocScope::Live,
        kind_requirement: KindRequirement::None,
        default_enabled: true,
        severity: Severity::Error,
        summary: "Missing link or mapped file:// target after fallbacks and generated_targets, malformed URL, or scheme:// link outside settings.external_schemes",
    },
    /// Broken `#anchor` heading or HTML anchor target.
    Lnk002 => {
        code: "LNK002",
        tier: RuleTier::Tier2,
        scope: DocScope::Live,
        kind_requirement: KindRequirement::None,
        default_enabled: true,
        severity: Severity::Error,
        summary: "Broken #anchor fragment target",
    },
    /// Disallowed absolute local filesystem link, or `file://` link that is neither
    /// mapped nor exempt.
    Lnk003 => {
        code: "LNK003",
        tier: RuleTier::Tier2,
        scope: DocScope::Live,
        kind_requirement: KindRequirement::None,
        default_enabled: true,
        severity: Severity::Error,
        summary: "Absolute local path (C:\\dir, \\dir, or \\\\host\\share), or file:// link below no settings.file_url_roots mount and no settings.ignore_unmounted_file_urls prefix; /path is LNK005 and //host is LNK006",
    },
    /// Broken Obsidian `[[wikilink]]`, `![[embed]]`, `#heading`, or `#^block-id`.
    Lnk004 => {
        code: "LNK004",
        tier: RuleTier::Tier2,
        scope: DocScope::Live,
        kind_requirement: KindRequirement::None,
        default_enabled: true,
        severity: Severity::Error,
        summary: "Broken Obsidian wikilink, embed, heading, or block-id reference",
    },
    /// Root-relative link or image (opt-in).
    Lnk005 => {
        code: "LNK005",
        tier: RuleTier::Tier2,
        scope: DocScope::Live,
        kind_requirement: KindRequirement::None,
        default_enabled: false,
        severity: Severity::Error,
        summary: "Root-relative link or image (/path) instead of one relative to the document",
    },
    /// Link or image that starts with `//` (opt-in).
    Lnk006 => {
        code: "LNK006",
        tier: RuleTier::Tier2,
        scope: DocScope::Live,
        kind_requirement: KindRequirement::None,
        default_enabled: false,
        severity: Severity::Error,
        summary: "Link or image that starts with //: a URL without a scheme, or a network share",
    },
    /// Missing required frontmatter block or invalid YAML frontmatter.
    Fmt001 => {
        code: "FMT001",
        tier: RuleTier::Tier1,
        scope: DocScope::Live,
        kind_requirement: KindRequirement::None,
        default_enabled: true,
        severity: Severity::Error,
        summary: "Missing required frontmatter block or invalid YAML frontmatter",
    },
    /// Missing required frontmatter field or schema violation (type/enum/pattern/csv/conditional).
    Fmt002 => {
        code: "FMT002",
        tier: RuleTier::Tier1,
        scope: DocScope::Live,
        kind_requirement: KindRequirement::FrontmatterConstraints,
        default_enabled: true,
        severity: Severity::Error,
        summary: "Missing required frontmatter field or schema validation mismatch; a field's own severity applies when set",
    },
    /// Unknown frontmatter key when `allow_unknown = false`.
    Fmt003 => {
        code: "FMT003",
        tier: RuleTier::Tier1,
        scope: DocScope::Live,
        kind_requirement: KindRequirement::ClosedFrontmatter,
        default_enabled: true,
        severity: Severity::Warning,
        summary: "Unknown frontmatter key under closed-world allow_unknown = false",
    },
    /// Deprecated or alias frontmatter key used.
    Fmt004 => {
        code: "FMT004",
        tier: RuleTier::Tier1,
        scope: DocScope::Live,
        kind_requirement: KindRequirement::RenamedFrontmatterKeys,
        default_enabled: true,
        severity: Severity::Warning,
        summary: "Deprecated or alias frontmatter field name used; a field's own severity applies when set",
    },
    /// Directory date prefix (`dir_date_matches`), file name date prefix
    /// (`filename_date_matches`), or `filename_pattern` mismatch.
    Fmt005 => {
        code: "FMT005",
        tier: RuleTier::Tier1,
        scope: DocScope::Live,
        kind_requirement: KindRequirement::FilenameOrDateChecks,
        default_enabled: true,
        severity: Severity::Error,
        summary: "Directory or file name date prefix mismatch, or filename pattern mismatch; a date field's own severity applies when set",
    },
    /// Missing required heading declared on a document kind.
    Knd001 => {
        code: "KND001",
        tier: RuleTier::Tier1,
        scope: DocScope::Live,
        kind_requirement: KindRequirement::RequiredHeadings,
        default_enabled: true,
        severity: Severity::Error,
        summary: "Missing required heading declared on document kind",
    },
    /// Missing required phrase declared on a document kind.
    Knd002 => {
        code: "KND002",
        tier: RuleTier::Tier1,
        scope: DocScope::Live,
        kind_requirement: KindRequirement::RequiredPhrases,
        default_enabled: true,
        severity: Severity::Error,
        summary: "Missing required phrase declared on document kind",
    },
    /// Modified, deleted, or renamed document in a frozen scope under `--diff-base`.
    Frz001 => {
        code: "FRZ001",
        tier: RuleTier::Tier2,
        scope: DocScope::Frozen,
        kind_requirement: KindRequirement::None,
        default_enabled: true,
        severity: Severity::Error,
        summary: "Modified, deleted, or renamed document inside a frozen scope",
    },
    /// Inline exception that is malformed or excuses nothing.
    Exc001 => {
        code: "EXC001",
        tier: RuleTier::Tier1,
        scope: DocScope::Live,
        kind_requirement: KindRequirement::None,
        default_enabled: true,
        severity: Severity::Warning,
        summary: "Malformed or unused inline exception; the form is <!-- doclint-disable-next-line RULE-ID -- reason -->",
    },
}

impl BuiltinRule {
    /// Canonical rule code string (e.g. `"LNK001"`).
    pub const fn code(self) -> &'static str {
        self.spec().code
    }

    /// Resolves a canonical built-in code string (case-sensitive).
    pub fn from_code(code: &str) -> Option<Self> {
        BUILTIN_RULES
            .iter()
            .find(|spec| spec.code == code)
            .map(|spec| spec.rule)
    }
}

impl fmt::Display for BuiltinRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl Serialize for BuiltinRule {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.code())
    }
}

/// Validation failure when parsing a [`CustomRuleId`] or [`RuleId`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleIdError {
    /// Rule identifier was empty.
    Empty,
    /// Custom rule identifier attempted to reuse the reserved `"ALL"` selector.
    ReservedSelector,
    /// Custom rule identifier collided with a built-in rule code.
    ConflictsWithBuiltin(String),
    /// Identifier contained disallowed characters or invalid leading character.
    InvalidFormat(String),
}

impl fmt::Display for RuleIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("rule ID must not be empty"),
            Self::ReservedSelector => write!(
                f,
                "rule ID `{RESERVED_ALL_SELECTOR}` is reserved for the global rule selector"
            ),
            Self::ConflictsWithBuiltin(code) => {
                write!(f, "custom rule ID `{code}` conflicts with a built-in rule")
            }
            Self::InvalidFormat(raw) => write!(
                f,
                "invalid rule ID `{raw}`; must start with an ASCII alphanumeric and contain only `[A-Za-z0-9._-]`"
            ),
        }
    }
}

impl Error for RuleIdError {}

/// Validated identifier for a user-defined custom rule declared in `doclint.toml`.
///
/// Guaranteed non-empty, ASCII `[A-Za-z0-9][A-Za-z0-9._-]*`, distinct from the
/// reserved `"ALL"` selector, and disjoint from all [`BuiltinRule`] codes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CustomRuleId(String);

impl CustomRuleId {
    /// Validates and constructs a [`CustomRuleId`].
    pub fn parse(raw: &str) -> Result<Self, RuleIdError> {
        if raw.is_empty() {
            return Err(RuleIdError::Empty);
        }
        if raw == RESERVED_ALL_SELECTOR {
            return Err(RuleIdError::ReservedSelector);
        }
        if BuiltinRule::from_code(raw).is_some() {
            return Err(RuleIdError::ConflictsWithBuiltin(raw.to_owned()));
        }
        let mut bytes = raw.bytes();
        let Some(first) = bytes.next() else {
            return Err(RuleIdError::Empty);
        };
        if !first.is_ascii_alphanumeric() {
            return Err(RuleIdError::InvalidFormat(raw.to_owned()));
        }
        if !bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')) {
            return Err(RuleIdError::InvalidFormat(raw.to_owned()));
        }
        Ok(Self(raw.to_owned()))
    }

    /// Borrowed identifier string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for CustomRuleId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for CustomRuleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for CustomRuleId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

/// Typed identifier for either a built-in rule or a validated custom rule.
#[derive(Debug, Clone)]
pub enum RuleId {
    /// Built-in rule from [`BUILTIN_RULES`].
    Builtin(BuiltinRule),
    /// Validated custom rule declared in `doclint.toml`.
    Custom(CustomRuleId),
}

impl RuleId {
    /// Borrowed canonical rule code string.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Builtin(rule) => rule.code(),
            Self::Custom(id) => id.as_str(),
        }
    }

    /// Returns `Some(BuiltinRule)` if this identifier names a built-in rule.
    #[cfg(any(feature = "native", test))]
    pub const fn as_builtin(&self) -> Option<BuiltinRule> {
        match self {
            Self::Builtin(rule) => Some(*rule),
            Self::Custom(_) => None,
        }
    }
}

impl From<BuiltinRule> for RuleId {
    fn from(rule: BuiltinRule) -> Self {
        Self::Builtin(rule)
    }
}

impl From<CustomRuleId> for RuleId {
    fn from(id: CustomRuleId) -> Self {
        Self::Custom(id)
    }
}

impl AsRef<str> for RuleId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

/// Borrows the rule code so ID sets can be queried by `&str`; consistent with the
/// code-based `Eq`, `Ord`, and `Hash` implementations below.
impl Borrow<str> for RuleId {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for RuleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl PartialEq for RuleId {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for RuleId {}

impl PartialOrd for RuleId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RuleId {
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl Hash for RuleId {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl Serialize for RuleId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

/// What the built-in and custom checkers read about one lint target.
#[derive(Debug, Clone, Copy)]
struct DocContext<'a> {
    /// Path of the document being checked.
    path: &'a RepoPath,
    /// The parsed document with its resolved links.
    doc: &'a LoadedDoc,
    /// Kind, scope, and rule applicability of the document.
    policy: DocPolicy<'a>,
    /// Compiled `[settings]`.
    settings: &'a Settings,
    /// Every loaded document, for reading what links lead to.
    docs: &'a LoadedDocs,
    /// Path lookups over the non-ignored inventory.
    index: &'a PathIndex,
}

impl<'a> DocContext<'a> {
    /// Context of the lint target `doc` at `path`.
    fn new(
        policy: &'a CompiledPolicy,
        index: &'a PathIndex,
        docs: &'a LoadedDocs,
        (path, doc): (&'a RepoPath, &'a LoadedDoc),
    ) -> Self {
        Self {
            path,
            doc,
            policy: policy.for_doc(path),
            settings: &policy.settings,
            docs,
            index,
        }
    }

    /// `true` when `rule` runs on this document: the single applicability gate of
    /// every built-in checker.
    fn applies(&self, rule: BuiltinRule) -> bool {
        self.policy.builtin_applies(rule)
    }

    /// Starts a finding of `rule` in this document with the registry severity.
    fn finding(&self, rule: BuiltinRule) -> FindingBuilder {
        Finding::for_builtin(rule, self.path.clone())
    }
}

/// Runs every applicable built-in rule over the loaded targets and the frozen change
/// evidence of `selection`, returning the findings unsorted beside how many links
/// `settings.ignore_unmounted_file_urls` kept from `LNK003`.
///
/// Broken frontmatter never suppresses body checks: every checker runs on every target.
/// The only failure is a mapped external `file:` target whose existence cannot be
/// determined; the first one in path order is returned.
pub fn check_builtins(
    policy: &CompiledPolicy,
    selection: &Selection,
    index: &PathIndex,
    docs: &LoadedDocs,
) -> Result<(Vec<Finding>, usize), WorkspaceError> {
    let targets: Vec<_> = docs
        .targets()
        .map(|target| DocContext::new(policy, index, docs, target))
        .collect();
    let evidence = links::IgnoreEvidence::gather(index, &targets);
    let per_doc: Vec<Result<_, WorkspaceError>> = index.map_ordered(&targets, |ctx| {
        let mut findings = Vec::new();
        structure::check(ctx, &mut findings);
        frontmatter::check(ctx, &mut findings);
        let skipped_links = links::check(ctx, &evidence, &mut findings)?;
        Ok((findings, skipped_links))
    });
    let mut findings = frontmatter::frozen_changes(policy, &selection.frozen_changed);
    let mut skipped_links = 0;
    for checked in per_doc {
        let (doc_findings, doc_skipped) = checked?;
        findings.extend(doc_findings);
        skipped_links += doc_skipped;
    }
    Ok((findings, skipped_links))
}

/// Most candidates one remedy lists.
pub(super) const MAX_SUGGESTIONS: usize = 3;

/// Jaro–Winkler similarity below which a candidate is not worth suggesting.
const MIN_SIMILARITY: f64 = 0.8;

/// Every one of `candidates` whose text is close to `wanted`, closest first. Case is
/// ignored and ties keep candidate order, so sorted input ranks stably.
fn similar<'a, T>(wanted: &str, candidates: impl IntoIterator<Item = (&'a str, T)>) -> Vec<T> {
    let wanted = wanted.to_lowercase();
    let mut cache: HashMap<&'a str, f64> = HashMap::new();
    let mut scratch = String::new();
    let mut scored: Vec<(f64, T)> = candidates
        .into_iter()
        .filter_map(|(text, item)| {
            let score = *cache.entry(text).or_insert_with(|| {
                if text.is_ascii() {
                    scratch.clear();
                    scratch.push_str(text);
                    scratch.make_ascii_lowercase();
                    strsim::jaro_winkler(&wanted, &scratch)
                } else {
                    strsim::jaro_winkler(&wanted, &text.to_lowercase())
                }
            });
            (score >= MIN_SIMILARITY).then_some((score, item))
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored.into_iter().map(|(_, item)| item).collect()
}

/// The first [`MAX_SUGGESTIONS`] of [`similar`]: what one remedy lists.
fn nearest<'a, T>(wanted: &str, candidates: impl IntoIterator<Item = (&'a str, T)>) -> Vec<T> {
    let mut close = similar(wanted, candidates);
    close.truncate(MAX_SUGGESTIONS);
    close
}

/// Formats items as a comma-separated list of inline code spans.
pub(crate) fn code_list<S: AsRef<str>>(items: impl IntoIterator<Item = S>) -> String {
    let quoted: Vec<String> = items
        .into_iter()
        .map(|item| format!("`{}`", item.as_ref()))
        .collect();
    quoted.join(", ")
}

#[cfg(test)]
mod registry_tests {
    use std::collections::HashSet;

    use super::*;

    const EXPECTED_BUILTIN_RULES: &[(
        BuiltinRule,
        &str,
        RuleTier,
        DocScope,
        KindRequirement,
        bool,
        Severity,
    )] = &[
        (
            BuiltinRule::Str001,
            "STR001",
            RuleTier::Tier1,
            DocScope::Live,
            KindRequirement::None,
            true,
            Severity::Error,
        ),
        (
            BuiltinRule::Str002,
            "STR002",
            RuleTier::Tier1,
            DocScope::Live,
            KindRequirement::None,
            true,
            Severity::Warning,
        ),
        (
            BuiltinRule::Str003,
            "STR003",
            RuleTier::Tier1,
            DocScope::Live,
            KindRequirement::None,
            false,
            Severity::Warning,
        ),
        (
            BuiltinRule::Str004,
            "STR004",
            RuleTier::Tier1,
            DocScope::Live,
            KindRequirement::None,
            false,
            Severity::Warning,
        ),
        (
            BuiltinRule::Str005,
            "STR005",
            RuleTier::Tier1,
            DocScope::Live,
            KindRequirement::None,
            true,
            Severity::Error,
        ),
        (
            BuiltinRule::Lnk001,
            "LNK001",
            RuleTier::Tier2,
            DocScope::Live,
            KindRequirement::None,
            true,
            Severity::Error,
        ),
        (
            BuiltinRule::Lnk002,
            "LNK002",
            RuleTier::Tier2,
            DocScope::Live,
            KindRequirement::None,
            true,
            Severity::Error,
        ),
        (
            BuiltinRule::Lnk003,
            "LNK003",
            RuleTier::Tier2,
            DocScope::Live,
            KindRequirement::None,
            true,
            Severity::Error,
        ),
        (
            BuiltinRule::Lnk004,
            "LNK004",
            RuleTier::Tier2,
            DocScope::Live,
            KindRequirement::None,
            true,
            Severity::Error,
        ),
        (
            BuiltinRule::Lnk005,
            "LNK005",
            RuleTier::Tier2,
            DocScope::Live,
            KindRequirement::None,
            false,
            Severity::Error,
        ),
        (
            BuiltinRule::Lnk006,
            "LNK006",
            RuleTier::Tier2,
            DocScope::Live,
            KindRequirement::None,
            false,
            Severity::Error,
        ),
        (
            BuiltinRule::Fmt001,
            "FMT001",
            RuleTier::Tier1,
            DocScope::Live,
            KindRequirement::None,
            true,
            Severity::Error,
        ),
        (
            BuiltinRule::Fmt002,
            "FMT002",
            RuleTier::Tier1,
            DocScope::Live,
            KindRequirement::FrontmatterConstraints,
            true,
            Severity::Error,
        ),
        (
            BuiltinRule::Fmt003,
            "FMT003",
            RuleTier::Tier1,
            DocScope::Live,
            KindRequirement::ClosedFrontmatter,
            true,
            Severity::Warning,
        ),
        (
            BuiltinRule::Fmt004,
            "FMT004",
            RuleTier::Tier1,
            DocScope::Live,
            KindRequirement::RenamedFrontmatterKeys,
            true,
            Severity::Warning,
        ),
        (
            BuiltinRule::Fmt005,
            "FMT005",
            RuleTier::Tier1,
            DocScope::Live,
            KindRequirement::FilenameOrDateChecks,
            true,
            Severity::Error,
        ),
        (
            BuiltinRule::Knd001,
            "KND001",
            RuleTier::Tier1,
            DocScope::Live,
            KindRequirement::RequiredHeadings,
            true,
            Severity::Error,
        ),
        (
            BuiltinRule::Knd002,
            "KND002",
            RuleTier::Tier1,
            DocScope::Live,
            KindRequirement::RequiredPhrases,
            true,
            Severity::Error,
        ),
        (
            BuiltinRule::Frz001,
            "FRZ001",
            RuleTier::Tier2,
            DocScope::Frozen,
            KindRequirement::None,
            true,
            Severity::Error,
        ),
        (
            BuiltinRule::Exc001,
            "EXC001",
            RuleTier::Tier1,
            DocScope::Live,
            KindRequirement::None,
            true,
            Severity::Warning,
        ),
    ];

    #[test]
    fn builtin_rules_table_is_exhaustive_unique_and_matches_contract() {
        assert_eq!(BUILTIN_RULES.len(), BuiltinRule::ALL.len());
        assert_eq!(BUILTIN_RULES.len(), EXPECTED_BUILTIN_RULES.len());

        let mut seen_rules = HashSet::new();
        let mut seen_codes = HashSet::new();

        for (
            (&variant, spec),
            &(exp_rule, exp_code, exp_tier, exp_scope, exp_req, exp_enabled, exp_sev),
        ) in BuiltinRule::ALL
            .iter()
            .zip(BUILTIN_RULES.iter())
            .zip(EXPECTED_BUILTIN_RULES.iter())
        {
            assert_eq!(variant, exp_rule);
            assert_eq!(spec.rule, exp_rule);
            assert_eq!(variant.spec(), spec);
            assert_eq!(spec.code, exp_code);
            assert_eq!(spec.tier, exp_tier);
            assert_eq!(spec.required_scope, exp_scope);
            assert_eq!(spec.kind_requirement, exp_req);
            assert_eq!(spec.default_enabled, exp_enabled);
            assert_eq!(spec.default_severity, exp_sev);
            assert!(seen_rules.insert(spec.rule));
            assert!(seen_codes.insert(spec.code));
            assert_eq!(BuiltinRule::from_code(exp_code), Some(exp_rule));
            assert_ne!(spec.summary.trim(), "");

            assert!(spec.applies_to_scope(exp_scope));
            for other_scope in [DocScope::Live, DocScope::Archive, DocScope::Frozen] {
                assert_eq!(spec.applies_to_scope(other_scope), other_scope == exp_scope);
            }

            let json = serde_json::to_string(&variant).expect("serialize builtin");
            assert_eq!(json, format!("\"{exp_code}\""));
        }
    }

    #[test]
    fn custom_rule_id_rejects_reserved_builtins_and_invalid_chars() {
        assert_eq!(CustomRuleId::parse(""), Err(RuleIdError::Empty));
        assert_eq!(
            CustomRuleId::parse("ALL"),
            Err(RuleIdError::ReservedSelector)
        );
        assert_eq!(
            CustomRuleId::parse("STR001"),
            Err(RuleIdError::ConflictsWithBuiltin("STR001".to_owned()))
        );
        assert_eq!(
            CustomRuleId::parse("FRZ001"),
            Err(RuleIdError::ConflictsWithBuiltin("FRZ001".to_owned()))
        );

        for invalid in [
            "-leading-dash",
            ".leading-dot",
            "_leading_underscore",
            "has space",
            "pipe|delim",
            "colon:delim",
            "line\nbreak",
            "slash/id",
        ] {
            assert_eq!(
                CustomRuleId::parse(invalid),
                Err(RuleIdError::InvalidFormat(invalid.to_owned())),
                "expected invalid format for `{invalid}`"
            );
        }

        for valid in ["no-todo", "PAT001", "team.adr_links", "all", "ALL-links"] {
            let parsed = CustomRuleId::parse(valid).expect("valid custom rule ID");
            assert_eq!(parsed.as_str(), valid);
            assert_eq!(
                serde_json::to_string(&parsed).expect("serialize custom ID"),
                format!("\"{valid}\"")
            );
        }
    }

    #[test]
    fn rule_id_serializes_as_its_code() {
        let builtin = RuleId::Builtin(BuiltinRule::Lnk001);
        assert_eq!(builtin.as_builtin(), Some(BuiltinRule::Lnk001));
        assert_eq!(serde_json::to_string(&builtin).expect("json"), "\"LNK001\"");

        let custom = CustomRuleId::parse("custom.rule-1").map(RuleId::Custom);
        let custom = custom.expect("parse custom");
        assert_eq!(custom.as_builtin(), None);
        assert_eq!(custom.as_str(), "custom.rule-1");
        assert_eq!(
            serde_json::to_string(&custom).expect("json"),
            "\"custom.rule-1\""
        );
    }

    #[test]
    fn rule_tier_representations() {
        assert_eq!(RuleTier::Tier1.to_string(), "tier1");
        assert_eq!(
            serde_json::to_string(&RuleTier::Tier2).expect("serialize"),
            "\"tier2\""
        );
    }
}
