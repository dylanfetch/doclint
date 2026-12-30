//! `doclint.toml` configuration: strict raw input, compiled policy, and policy vocabularies.
//!
//! [`CompiledPolicy::compile`] is the only path from TOML text to usable policy. The raw
//! serde input types stay private to this module, so rules and commands can only consume
//! validated settings, kinds, custom rules, and precompiled matchers.

use std::error::Error;
use std::fmt;
#[cfg(feature = "native")]
use std::io;
#[cfg(feature = "native")]
use std::path::PathBuf;

mod custom;
mod enums;
mod facts;
mod kinds;
mod matchers;
mod policy;
mod raw;
mod selector;
mod semantic;
mod settings;
mod version;

pub use custom::{
    CustomRule, GeneratedRule, PathRefsRule, PatternExpectation, PatternRule, PatternScope,
    RegistryIndex, RegistryRule, RegistrySource, RuleHeader, VocabEntry, VocabSet, VocabularyRule,
    VocabularySource,
};
pub use enums::{
    DocScope, DuplicateHeadingSlugs, EnumVariant, FrontmatterType, SemanticMode, Severity,
    SluggerDialect,
};
pub use facts::{FactCheck, FactsRule};
pub use kinds::{FieldSpec, FrontmatterSchema, Kind};
#[cfg(feature = "native")]
pub use matchers::DocMatcher;
pub use matchers::GlobList;
#[cfg(feature = "native")]
pub use policy::{CONFIG_FILE_NAME, PlacedIgnore, RuleInfo};
pub use policy::{CompiledPolicy, DocPolicy};
#[cfg(feature = "native")]
pub use semantic::SemanticRule;
#[cfg(feature = "semantic")]
pub use semantic::{Criteria, SemanticContext, SemanticSettings};
#[cfg(feature = "native")]
pub(crate) use settings::prunable_dir;
pub use settings::{
    DEFAULT_EXTERNAL_SCHEMES, DEFAULT_IGNORE, DEFAULT_INCLUDE, FileUrlMount, LinkFallbacks,
    MountTarget, Settings, UNSUGGESTED_DIRS,
};
pub use version::Version;

/// Failure to read, parse, or compile a `doclint.toml`.
#[derive(Debug)]
pub enum ConfigError {
    /// The config file exists but could not be read, or an explicit path is missing.
    #[cfg(feature = "native")]
    Read {
        /// Path that was read.
        path: PathBuf,
        /// Underlying I/O failure.
        source: io::Error,
    },
    /// The text is not valid TOML or uses an unknown key, wrong type, or unknown enum value.
    Parse {
        /// Parser message including line and column.
        message: String,
    },
    /// `settings.min_version` names a later release than this one.
    TooNew {
        /// Oldest release the config works with.
        needed: Version,
    },
    /// The TOML is well-formed but declares an invalid or contradictory policy.
    Invalid {
        /// Dotted location of the offending value (for example `kinds[0].frontmatter`).
        context: String,
        /// What is wrong and how to fix it.
        message: String,
    },
}

impl ConfigError {
    pub(crate) fn invalid(context: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Invalid {
            context: context.into(),
            message: message.into(),
        }
    }

    pub(crate) fn external_mount_unavailable(prefix: &str) -> Self {
        Self::invalid(
            format!("settings.file_url_roots.\"{prefix}\""),
            "external mount targets are unavailable in memory",
        )
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            #[cfg(feature = "native")]
            Self::Read { path, source } => {
                write!(f, "cannot read config `{}`: {source}", path.display())
            }
            Self::Parse { message } => write!(f, "invalid config: {}", message.trim_end()),
            Self::TooNew { needed } => write!(
                f,
                "this config needs doclint {needed} or later; this is {}; upgrade doclint",
                crate::VERSION
            ),
            Self::Invalid { context, message } => {
                write!(f, "invalid config at {context}: {message}")
            }
        }
    }
}

impl Error for ConfigError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            #[cfg(feature = "native")]
            Self::Read { source, .. } => Some(source),
            Self::Parse { .. } | Self::TooNew { .. } | Self::Invalid { .. } => None,
        }
    }
}

/// Compiles `source` against the lint root `.` for unit tests across the config modules.
#[cfg(test)]
pub(crate) fn compile_for_test(source: &str) -> Result<CompiledPolicy, ConfigError> {
    CompiledPolicy::compile(source, std::path::Path::new("."))
}

/// Returns the rendered compile error for `source`, panicking when it compiles.
#[cfg(test)]
pub(crate) fn compile_error(source: &str) -> String {
    compile_for_test(source)
        .expect_err("config must be rejected")
        .to_string()
}

/// Lists the keys the private raw table for `section` accepts, for schema sync tests.
#[cfg(test)]
pub(crate) fn accepted_keys(section: &str) -> Vec<String> {
    raw::accepted_keys(section)
}
