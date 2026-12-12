//! Single-source configuration enum vocabularies.
//!
//! Each enum declares its variants, wire spellings, and human/agent descriptions
//! in one table so serde, `Display`, `FromStr`, `doclint schema`, and JSON Schema
//! stay synchronized by construction.

use std::error::Error;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use serde_json::{Value as JsonValue, json};

/// Single-source metadata for one configuration enum variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnumVariant<T: Copy + 'static> {
    /// Typed Rust enum value.
    pub value: T,
    /// Canonical wire spelling used in `doclint.toml`, JSON, and `doclint schema`.
    pub name: &'static str,
    /// Concise description rendered by `doclint schema`.
    pub description: &'static str,
}

/// Error returned when parsing an unrecognized configuration enum spelling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseEnumError {
    /// Rust/schema name of the target vocabulary.
    pub enum_name: &'static str,
    /// Unrecognized input value.
    pub input: String,
    /// Valid canonical spellings for the target vocabulary.
    pub expected: &'static [&'static str],
}

impl fmt::Display for ParseEnumError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid {} `{}`; expected one of: {}",
            self.enum_name,
            self.input,
            self.expected.join(", ")
        )
    }
}

impl Error for ParseEnumError {}

macro_rules! define_vocab_enum {
    (
        $(#[$enum_meta:meta])*
        pub enum $name:ident {
            $(
                $(#[$var_meta:meta])*
                $variant:ident => ($wire:literal, $desc:literal)
            ),+ $(,)?
        }
    ) => {
        $(#[$enum_meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum $name {
            $(
                $(#[$var_meta])*
                $variant,
            )+
        }

        impl $name {
            /// Exhaustive single-source variant metadata table for schema generation.
            pub const VARIANTS: &'static [EnumVariant<Self>] = &[
                $(
                    EnumVariant {
                        value: Self::$variant,
                        name: $wire,
                        description: $desc,
                    },
                )+
            ];

            /// Canonical wire spellings in declaration order.
            pub const NAMES: &'static [&'static str] = &[$($wire),+];

            /// Canonical wire spelling for this variant.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $wire,)+
                }
            }

            /// Human- and agent-readable description for this variant.
            pub const fn description(self) -> &'static str {
                match self {
                    $(Self::$variant => $desc,)+
                }
            }

            /// Parses a canonical wire spelling into a typed variant.
            pub fn parse_str(raw: &str) -> Option<Self> {
                match raw {
                    $($wire => Some(Self::$variant),)+
                    _ => None,
                }
            }

            /// JSON Schema fragment derived directly from [`Self::NAMES`].
            pub fn json_schema() -> JsonValue {
                json!({
                    "type": "string",
                    "enum": Self::NAMES,
                })
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $name {
            type Err = ParseEnumError;

            fn from_str(raw: &str) -> Result<Self, Self::Err> {
                Self::parse_str(raw).ok_or_else(|| ParseEnumError {
                    enum_name: stringify!($name),
                    input: raw.to_owned(),
                    expected: Self::NAMES,
                })
            }
        }

        impl Serialize for $name {
            fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
            where
                S: Serializer,
            {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                struct VocabVisitor;

                impl de::Visitor<'_> for VocabVisitor {
                    type Value = $name;

                    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                        write!(
                            formatter,
                            "one of: {}",
                            $name::NAMES.join(", ")
                        )
                    }

                    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
                    where
                        E: de::Error,
                    {
                        $name::parse_str(value)
                            .ok_or_else(|| de::Error::unknown_variant(value, $name::NAMES))
                    }
                }

                deserializer.deserialize_str(VocabVisitor)
            }
        }
    };
}

define_vocab_enum! {
    /// Heading anchor slugging algorithm.
    #[derive(Default)]
    pub enum SluggerDialect {
        /// GitHub Flavored Markdown heading slugger.
        #[default]
        Gfm => ("gfm", "GitHub Flavored Markdown heading slugger"),
        /// Table-of-contents style heading slugger.
        Toc => ("toc", "Table-of-contents compatible heading slugger"),
    }
}

define_vocab_enum! {
    /// Lifecycle scope assigned to a document kind.
    #[derive(Default)]
    pub enum DocScope {
        /// Active documentation checked by live rules.
        #[default]
        Live => ("live", "Active documentation subject to standard lint rules"),
        /// Historical documentation excluded from live rules.
        Archive => ("archive", "Archived documentation skipped by live rules"),
        /// Immutable documentation flagged by `FRZ001` if modified under `--diff-base`.
        Frozen => ("frozen", "Immutable documentation protected against edits under --diff-base"),
    }
}

define_vocab_enum! {
    /// Diagnostic severity emitted by a rule.
    pub enum Severity {
        /// Hard failure that causes a non-zero exit code (`1`).
        Error => ("error", "Hard diagnostic failure (exit code 1)"),
        /// Advisory warning (exit code `2`, or `1` under `--deny-warnings`).
        Warning => ("warning", "Advisory diagnostic warning (exit code 2, or 1 with --deny-warnings)"),
    }
}

define_vocab_enum! {
    /// Context assembly mode for Tier 3 calibrated decision-model rules.
    pub enum SemanticMode {
        /// Evaluates a single document in isolation.
        Doc => ("doc", "Evaluate a single matched document"),
        /// Evaluates unified diff hunks against `--diff-base`.
        Diff => ("diff", "Evaluate changed diff hunks against --diff-base"),
        /// Evaluates pairs connected by a Markdown link or wikilink.
        LinkedPair => ("linked_pair", "Evaluate pairs of documents connected by a link or wikilink"),
        /// Evaluates document pairs sharing a declared entity key.
        SharedEntityPair => ("shared_entity_pair", "Evaluate document pairs sharing a frontmatter or entity key"),
        /// Evaluates paragraph or list-item claims alongside cited target documents.
        ClaimCitation => ("claim_citation", "Evaluate paragraph or bullet claims against their cited targets"),
    }
}

define_vocab_enum! {
    /// Expected YAML 1.2 value type for a frontmatter field schema.
    pub enum FrontmatterType {
        /// UTF-8 string scalar.
        String => ("string", "YAML string scalar"),
        /// Signed integer scalar.
        Int => ("int", "YAML integer scalar"),
        /// Floating-point scalar.
        Float => ("float", "YAML floating-point scalar"),
        /// Integer or floating-point numeric scalar.
        Number => ("number", "YAML integer or floating-point scalar"),
        /// Boolean scalar (`true` or `false`).
        Bool => ("bool", "YAML boolean scalar"),
        /// YAML sequence.
        List => ("list", "YAML sequence/list"),
        /// YAML mapping/object.
        Map => ("map", "YAML mapping/object"),
        /// Calendar-real ISO-8601 date (`YYYY-MM-DD`).
        Date => ("date", "Calendar-real ISO-8601 date (YYYY-MM-DD)"),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::fmt::{Debug, Display};
    use std::str::FromStr;

    use serde::Serialize;
    use serde::de::DeserializeOwned;

    use super::*;

    fn assert_vocab_contract<T>(
        variants: &[EnumVariant<T>],
        names: &[&str],
        schema: &JsonValue,
        expected_names: &[&str],
    ) where
        T: Copy
            + Eq
            + Debug
            + Display
            + FromStr<Err = ParseEnumError>
            + Serialize
            + DeserializeOwned,
    {
        assert_eq!(names, expected_names);
        assert_eq!(variants.len(), names.len());
        assert_eq!(
            schema,
            &json!({
                "type": "string",
                "enum": expected_names,
            })
        );

        let mut seen = HashSet::new();
        for (spec, &name) in variants.iter().zip(names.iter()) {
            assert_eq!(spec.name, name);
            assert!(
                seen.insert(spec.name),
                "duplicate variant name {}",
                spec.name
            );
            assert_ne!(spec.description.trim(), "");
            assert_eq!(spec.value.to_string(), spec.name);

            let parsed = spec.name.parse::<T>().expect("canonical name must parse");
            assert_eq!(parsed, spec.value);

            let json = serde_json::to_string(&spec.value).expect("serialize");
            assert_eq!(json, format!("\"{}\"", spec.name));

            let roundtrip: T = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(roundtrip, spec.value);
        }

        let err = "unknown_spelling"
            .parse::<T>()
            .expect_err("must reject unknown");
        assert_eq!(err.input, "unknown_spelling");
        assert_eq!(err.expected, names);
        let msg = err.to_string();
        assert!(msg.contains("unknown_spelling"));
        for &name in names {
            assert!(msg.contains(name), "error `{msg}` missing `{name}`");
        }

        let serde_err = serde_json::from_str::<T>("\"unknown_spelling\"")
            .expect_err("serde must reject unknown");
        let serde_msg = serde_err.to_string();
        for &name in names {
            assert!(
                serde_msg.contains(name),
                "serde error `{serde_msg}` missing `{name}`"
            );
        }
    }

    #[test]
    fn slugger_dialect_contract() {
        assert_vocab_contract(
            SluggerDialect::VARIANTS,
            SluggerDialect::NAMES,
            &SluggerDialect::json_schema(),
            &["gfm", "toc"],
        );
        assert_eq!(SluggerDialect::default(), SluggerDialect::Gfm);
        assert_eq!(SluggerDialect::Gfm.as_str(), "gfm");
        assert_eq!(
            SluggerDialect::Toc.description(),
            SluggerDialect::VARIANTS[1].description
        );
    }

    #[test]
    fn doc_scope_contract() {
        assert_vocab_contract(
            DocScope::VARIANTS,
            DocScope::NAMES,
            &DocScope::json_schema(),
            &["live", "archive", "frozen"],
        );
        assert_eq!(DocScope::default(), DocScope::Live);
    }

    #[test]
    fn severity_contract() {
        assert_vocab_contract(
            Severity::VARIANTS,
            Severity::NAMES,
            &Severity::json_schema(),
            &["error", "warning"],
        );
        assert!(Severity::Error < Severity::Warning);
    }

    #[test]
    fn semantic_mode_contract() {
        assert_vocab_contract(
            SemanticMode::VARIANTS,
            SemanticMode::NAMES,
            &SemanticMode::json_schema(),
            &[
                "doc",
                "diff",
                "linked_pair",
                "shared_entity_pair",
                "claim_citation",
            ],
        );
    }

    #[test]
    fn frontmatter_type_contract() {
        assert_vocab_contract(
            FrontmatterType::VARIANTS,
            FrontmatterType::NAMES,
            &FrontmatterType::json_schema(),
            &[
                "string", "int", "float", "number", "bool", "list", "map", "date",
            ],
        );
    }
}
