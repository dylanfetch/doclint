//! Built-in rule registry and strongly typed rule identifiers.

use std::cmp::Ordering;
use std::error::Error;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use crate::config::{DocScope, Severity};

/// Reserved selector keyword handled by `doclint.toml` policy selectors.
pub const RESERVED_ALL_SELECTOR: &str = "ALL";

/// Execution tier for a lint rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleTier {
    /// Single-document deterministic AST, structure, frontmatter, pattern, and vocabulary checks.
    Tier1,
    /// Whole-corpus link/anchor/wikilink graph, paths, registries, facts, and frozen scope checks.
    Tier2,
    /// Opt-in calibrated binary decision-model semantic checks.
    Tier3,
}

impl RuleTier {
    /// Canonical lowercase wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tier1 => "tier1",
            Self::Tier2 => "tier2",
            Self::Tier3 => "tier3",
        }
    }

    /// Numeric tier (`1`, `2`, or `3`).
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Tier1 => 1,
            Self::Tier2 => 2,
            Self::Tier3 => 3,
        }
    }
}

impl fmt::Display for RuleTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Exhaustive enumeration of all built-in `doclint` rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BuiltinRule {
    /// Duplicate custom heading ID or reserved layout ID collision.
    Str001,
    /// Empty ghost heading with no visible title text.
    Str002,
    /// Raw HTML in Markdown body (opt-in).
    Str003,
    /// Level-1 heading in document body (opt-in).
    Str004,
    /// Unclosed fenced code block reaching end of file.
    Str005,
    /// Broken relative link or mapped `file://` link target.
    Lnk001,
    /// Broken `#anchor` heading or HTML anchor target.
    Lnk002,
    /// Disallowed absolute local filesystem link.
    Lnk003,
    /// Broken Obsidian `[[wikilink]]`, `![[embed]]`, `#heading`, or `#^block-id`.
    Lnk004,
    /// Missing required frontmatter block or invalid YAML frontmatter.
    Fmt001,
    /// Missing required frontmatter field or schema violation (type/enum/pattern/csv/conditional).
    Fmt002,
    /// Unknown frontmatter key when `allow_unknown = false`.
    Fmt003,
    /// Deprecated or alias frontmatter key used.
    Fmt004,
    /// Directory date prefix (`dir_date_matches`) or `filename_pattern` mismatch.
    Fmt005,
    /// Missing required heading declared on a document kind.
    Knd001,
    /// Missing required phrase declared on a document kind.
    Knd002,
    /// Modified, deleted, or renamed document in a frozen scope under `--diff-base`.
    Frz001,
}

/// Static specification owned by [`BUILTIN_RULES`] for one built-in rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinRuleSpec {
    /// Typed built-in rule variant.
    pub rule: BuiltinRule,
    /// Canonical rule code (e.g. `LNK001`).
    pub code: &'static str,
    /// Engine tier where this rule executes.
    pub tier: RuleTier,
    /// Document scope required for this rule to apply.
    pub required_scope: DocScope,
    /// Whether this rule is active when global `select` is unset.
    pub default_enabled: bool,
    /// Default diagnostic severity emitted by checkers.
    pub default_severity: Severity,
    /// Concise one-line rule summary for `doclint rules` and `--explain`.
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
}

/// Single-source metadata registry for all built-in `doclint` rules.
pub const BUILTIN_RULES: &[BuiltinRuleSpec] = &[
    BuiltinRuleSpec {
        rule: BuiltinRule::Str001,
        code: "STR001",
        tier: RuleTier::Tier1,
        required_scope: DocScope::Live,
        default_enabled: true,
        default_severity: Severity::Error,
        summary: "Duplicate custom heading ID or reserved layout ID collision",
    },
    BuiltinRuleSpec {
        rule: BuiltinRule::Str002,
        code: "STR002",
        tier: RuleTier::Tier1,
        required_scope: DocScope::Live,
        default_enabled: true,
        default_severity: Severity::Warning,
        summary: "Empty ghost heading with no visible text",
    },
    BuiltinRuleSpec {
        rule: BuiltinRule::Str003,
        code: "STR003",
        tier: RuleTier::Tier1,
        required_scope: DocScope::Live,
        default_enabled: false,
        default_severity: Severity::Warning,
        summary: "Raw HTML in Markdown body",
    },
    BuiltinRuleSpec {
        rule: BuiltinRule::Str004,
        code: "STR004",
        tier: RuleTier::Tier1,
        required_scope: DocScope::Live,
        default_enabled: false,
        default_severity: Severity::Warning,
        summary: "Level-1 heading inside document body",
    },
    BuiltinRuleSpec {
        rule: BuiltinRule::Str005,
        code: "STR005",
        tier: RuleTier::Tier1,
        required_scope: DocScope::Live,
        default_enabled: true,
        default_severity: Severity::Error,
        summary: "Unclosed fenced code block reaching end of file",
    },
    BuiltinRuleSpec {
        rule: BuiltinRule::Lnk001,
        code: "LNK001",
        tier: RuleTier::Tier2,
        required_scope: DocScope::Live,
        default_enabled: true,
        default_severity: Severity::Error,
        summary: "Broken relative link or mapped file:// link target",
    },
    BuiltinRuleSpec {
        rule: BuiltinRule::Lnk002,
        code: "LNK002",
        tier: RuleTier::Tier2,
        required_scope: DocScope::Live,
        default_enabled: true,
        default_severity: Severity::Error,
        summary: "Broken #anchor fragment target",
    },
    BuiltinRuleSpec {
        rule: BuiltinRule::Lnk003,
        code: "LNK003",
        tier: RuleTier::Tier2,
        required_scope: DocScope::Live,
        default_enabled: true,
        default_severity: Severity::Error,
        summary: "Disallowed absolute local link",
    },
    BuiltinRuleSpec {
        rule: BuiltinRule::Lnk004,
        code: "LNK004",
        tier: RuleTier::Tier2,
        required_scope: DocScope::Live,
        default_enabled: true,
        default_severity: Severity::Error,
        summary: "Broken Obsidian wikilink, embed, heading, or block-id reference",
    },
    BuiltinRuleSpec {
        rule: BuiltinRule::Fmt001,
        code: "FMT001",
        tier: RuleTier::Tier1,
        required_scope: DocScope::Live,
        default_enabled: true,
        default_severity: Severity::Error,
        summary: "Missing required frontmatter block or invalid YAML frontmatter",
    },
    BuiltinRuleSpec {
        rule: BuiltinRule::Fmt002,
        code: "FMT002",
        tier: RuleTier::Tier1,
        required_scope: DocScope::Live,
        default_enabled: true,
        default_severity: Severity::Error,
        summary: "Missing required frontmatter field or schema validation mismatch",
    },
    BuiltinRuleSpec {
        rule: BuiltinRule::Fmt003,
        code: "FMT003",
        tier: RuleTier::Tier1,
        required_scope: DocScope::Live,
        default_enabled: true,
        default_severity: Severity::Warning,
        summary: "Unknown frontmatter key under closed-world allow_unknown = false",
    },
    BuiltinRuleSpec {
        rule: BuiltinRule::Fmt004,
        code: "FMT004",
        tier: RuleTier::Tier1,
        required_scope: DocScope::Live,
        default_enabled: true,
        default_severity: Severity::Warning,
        summary: "Deprecated or alias frontmatter field name used",
    },
    BuiltinRuleSpec {
        rule: BuiltinRule::Fmt005,
        code: "FMT005",
        tier: RuleTier::Tier1,
        required_scope: DocScope::Live,
        default_enabled: true,
        default_severity: Severity::Error,
        summary: "Directory date prefix or filename pattern mismatch",
    },
    BuiltinRuleSpec {
        rule: BuiltinRule::Knd001,
        code: "KND001",
        tier: RuleTier::Tier1,
        required_scope: DocScope::Live,
        default_enabled: true,
        default_severity: Severity::Error,
        summary: "Missing required heading declared on document kind",
    },
    BuiltinRuleSpec {
        rule: BuiltinRule::Knd002,
        code: "KND002",
        tier: RuleTier::Tier1,
        required_scope: DocScope::Live,
        default_enabled: true,
        default_severity: Severity::Error,
        summary: "Missing required phrase declared on document kind",
    },
    BuiltinRuleSpec {
        rule: BuiltinRule::Frz001,
        code: "FRZ001",
        tier: RuleTier::Tier2,
        required_scope: DocScope::Frozen,
        default_enabled: true,
        default_severity: Severity::Error,
        summary: "Modified, deleted, or renamed document inside a frozen scope",
    },
];

impl BuiltinRule {
    /// All built-in rules in canonical registry order.
    pub const ALL: &'static [Self] = &[
        Self::Str001,
        Self::Str002,
        Self::Str003,
        Self::Str004,
        Self::Str005,
        Self::Lnk001,
        Self::Lnk002,
        Self::Lnk003,
        Self::Lnk004,
        Self::Fmt001,
        Self::Fmt002,
        Self::Fmt003,
        Self::Fmt004,
        Self::Fmt005,
        Self::Knd001,
        Self::Knd002,
        Self::Frz001,
    ];

    /// Returns the static metadata specification for this built-in rule.
    pub const fn spec(self) -> &'static BuiltinRuleSpec {
        match self {
            Self::Str001 => &BUILTIN_RULES[0],
            Self::Str002 => &BUILTIN_RULES[1],
            Self::Str003 => &BUILTIN_RULES[2],
            Self::Str004 => &BUILTIN_RULES[3],
            Self::Str005 => &BUILTIN_RULES[4],
            Self::Lnk001 => &BUILTIN_RULES[5],
            Self::Lnk002 => &BUILTIN_RULES[6],
            Self::Lnk003 => &BUILTIN_RULES[7],
            Self::Lnk004 => &BUILTIN_RULES[8],
            Self::Fmt001 => &BUILTIN_RULES[9],
            Self::Fmt002 => &BUILTIN_RULES[10],
            Self::Fmt003 => &BUILTIN_RULES[11],
            Self::Fmt004 => &BUILTIN_RULES[12],
            Self::Fmt005 => &BUILTIN_RULES[13],
            Self::Knd001 => &BUILTIN_RULES[14],
            Self::Knd002 => &BUILTIN_RULES[15],
            Self::Frz001 => &BUILTIN_RULES[16],
        }
    }

    /// Canonical rule code string (e.g. `"LNK001"`).
    pub const fn code(self) -> &'static str {
        self.spec().code
    }

    /// Execution tier of this rule.
    pub const fn tier(self) -> RuleTier {
        self.spec().tier
    }

    /// Document scope required for this rule.
    pub const fn required_scope(self) -> DocScope {
        self.spec().required_scope
    }

    /// Whether this rule is enabled by default.
    pub const fn default_enabled(self) -> bool {
        self.spec().default_enabled
    }

    /// Default diagnostic severity from [`BUILTIN_RULES`].
    pub const fn default_severity(self) -> Severity {
        self.spec().default_severity
    }

    /// Concise rule summary from [`BUILTIN_RULES`].
    pub const fn summary(self) -> &'static str {
        self.spec().summary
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

impl<'de> Deserialize<'de> for BuiltinRule {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::from_code(&raw)
            .ok_or_else(|| de::Error::custom(format!("unknown built-in rule `{raw}`")))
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

impl FromStr for CustomRuleId {
    type Err = RuleIdError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::parse(raw)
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

impl<'de> Deserialize<'de> for CustomRuleId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(de::Error::custom)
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
    /// Parses a rule code, canonicalizing built-in codes into [`RuleId::Builtin`]
    /// and validating custom identifiers via [`CustomRuleId::parse`].
    pub fn parse(raw: &str) -> Result<Self, RuleIdError> {
        if let Some(builtin) = BuiltinRule::from_code(raw) {
            return Ok(Self::Builtin(builtin));
        }
        CustomRuleId::parse(raw).map(Self::Custom)
    }

    /// Borrowed canonical rule code string.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Builtin(rule) => rule.code(),
            Self::Custom(id) => id.as_str(),
        }
    }

    /// Returns `Some(BuiltinRule)` if this identifier names a built-in rule.
    pub const fn as_builtin(&self) -> Option<BuiltinRule> {
        match self {
            Self::Builtin(rule) => Some(*rule),
            Self::Custom(_) => None,
        }
    }

    /// Returns `true` if this identifier names a built-in rule.
    pub const fn is_builtin(&self) -> bool {
        matches!(self, Self::Builtin(_))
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

impl fmt::Display for RuleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RuleId {
    type Err = RuleIdError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::parse(raw)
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

impl<'de> Deserialize<'de> for RuleId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn builtin_rules_table_is_exhaustive_and_unique() {
        assert_eq!(BUILTIN_RULES.len(), BuiltinRule::ALL.len());
        assert_eq!(BUILTIN_RULES.len(), 17);

        let mut seen_rules = HashSet::new();
        let mut seen_codes = HashSet::new();

        for (&variant, spec) in BuiltinRule::ALL.iter().zip(BUILTIN_RULES.iter()) {
            assert_eq!(variant, spec.rule);
            assert_eq!(variant.spec(), spec);
            assert!(seen_rules.insert(spec.rule));
            assert!(seen_codes.insert(spec.code));
            assert_eq!(BuiltinRule::from_code(spec.code), Some(spec.rule));
            assert_eq!(spec.code.len(), 6);
            assert!(spec.code[..3].bytes().all(|b| b.is_ascii_uppercase()));
            assert!(spec.code[3..].bytes().all(|b| b.is_ascii_digit()));
            assert_ne!(spec.summary.trim(), "");

            let json = serde_json::to_string(&variant).expect("serialize builtin");
            assert_eq!(json, format!("\"{}\"", spec.code));
            let decoded: BuiltinRule = serde_json::from_str(&json).expect("deserialize builtin");
            assert_eq!(decoded, variant);
        }
    }

    #[test]
    fn builtin_rule_defaults_and_scopes_match_architecture() {
        // Opt-in structure rules
        assert!(!BuiltinRule::Str003.default_enabled());
        assert!(!BuiltinRule::Str004.default_enabled());
        // Default-on unclosed fence rule
        assert!(BuiltinRule::Str005.default_enabled());
        assert_eq!(BuiltinRule::Str005.default_severity(), Severity::Error);
        // Closed-world unknown frontmatter key is warning
        assert_eq!(BuiltinRule::Fmt003.default_severity(), Severity::Warning);
        // FRZ001 requires Frozen scope; all other built-ins require Live scope
        for spec in BUILTIN_RULES {
            if spec.rule == BuiltinRule::Frz001 {
                assert_eq!(spec.required_scope, DocScope::Frozen);
                assert!(spec.applies_to_scope(DocScope::Frozen));
                assert!(!spec.applies_to_scope(DocScope::Live));
                assert!(!spec.applies_to_scope(DocScope::Archive));
                assert_eq!(spec.tier, RuleTier::Tier2);
            } else {
                assert_eq!(spec.required_scope, DocScope::Live);
                assert!(spec.applies_to_scope(DocScope::Live));
                assert!(!spec.applies_to_scope(DocScope::Frozen));
                assert!(!spec.applies_to_scope(DocScope::Archive));
            }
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
            let json = serde_json::to_string(&parsed).expect("serialize custom ID");
            let roundtrip: CustomRuleId = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(roundtrip, parsed);
        }
    }

    #[test]
    fn rule_id_parse_and_serde_canonicalize_and_validate() {
        let builtin = RuleId::parse("LNK001").expect("parse builtin");
        assert_eq!(builtin, RuleId::Builtin(BuiltinRule::Lnk001));
        assert!(builtin.is_builtin());
        assert_eq!(builtin.as_builtin(), Some(BuiltinRule::Lnk001));
        assert_eq!(serde_json::to_string(&builtin).expect("json"), "\"LNK001\"");
        assert_eq!(
            serde_json::from_str::<RuleId>("\"LNK001\"").expect("roundtrip"),
            builtin
        );

        let custom = RuleId::parse("custom.rule-1").expect("parse custom");
        assert!(!custom.is_builtin());
        assert_eq!(custom.as_builtin(), None);
        assert_eq!(custom.as_str(), "custom.rule-1");
        assert_eq!(
            serde_json::from_str::<RuleId>("\"custom.rule-1\"").expect("roundtrip"),
            custom
        );

        // Reserved selector and delimiter-bearing IDs are rejected identically across parse & serde.
        assert_eq!(RuleId::parse("ALL"), Err(RuleIdError::ReservedSelector));
        assert!(serde_json::from_str::<RuleId>("\"ALL\"").is_err());
        assert!(serde_json::from_str::<RuleId>("\"bad|id\"").is_err());
        assert!(serde_json::from_str::<RuleId>("\"\"").is_err());
    }

    #[test]
    fn rule_tier_representations() {
        assert_eq!(RuleTier::Tier1.as_u8(), 1);
        assert_eq!(RuleTier::Tier2.as_u8(), 2);
        assert_eq!(RuleTier::Tier3.as_u8(), 3);
        assert_eq!(RuleTier::Tier1.to_string(), "tier1");
        assert_eq!(
            serde_json::to_string(&RuleTier::Tier2).expect("serialize"),
            "\"tier2\""
        );
        assert_eq!(
            serde_json::from_str::<RuleTier>("\"tier3\"").expect("deserialize"),
            RuleTier::Tier3
        );
    }
}
