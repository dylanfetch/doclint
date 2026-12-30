//! `doclint` — fast, agent-first Markdown linter and typechecker for code repositories and Obsidian vaults.
//!
//! Use the crate root. Internal implementation modules are private.
//! ```compile_fail
//! use doclint::config::CompiledPolicy;
//! ```
//! ```compile_fail
//! use doclint::rules::BUILTIN_RULES;
//! ```

use std::error::Error;
use std::fmt;

use baseline::{Baseline, BaselineError};
use config::{CompiledPolicy, ConfigError};
use diagnostic::HiddenCounts;
#[cfg(feature = "semantic")]
use diagnostic::SemanticReport;
#[cfg(feature = "semantic")]
use semantic::{RubricError, SetupError};
use workspace::{BaseTexts, LoadedDocs, PathIndex, Selection, WorkspaceError};

pub(crate) mod baseline;
pub(crate) mod config;
pub(crate) mod diagnostic;
#[cfg(feature = "native")]
pub(crate) mod git;
#[cfg(feature = "native")]
pub(crate) mod init;
mod link_url;
pub(crate) mod markdown;
mod memory;
pub(crate) mod rules;
pub(crate) mod schema;
#[cfg(feature = "semantic")]
pub(crate) mod semantic;
#[cfg(test)]
#[cfg(feature = "native")]
mod testutil;
pub(crate) mod workspace;

#[cfg(feature = "native")]
mod native;
#[cfg(all(feature = "native", not(feature = "semantic")))]
mod unavailable;
#[cfg(feature = "native")]
mod unused_config;

#[cfg(feature = "native")]
pub use config::CONFIG_FILE_NAME;
pub use config::Severity;
pub use diagnostic::{CheckReport, Finding, Position, Verdict};
#[cfg(feature = "native")]
pub use init::{InitError, write_starter as init};
pub use memory::{MemoryCheckOptions, MemorySnapshot, check_memory};
#[cfg(feature = "semantic")]
pub use native::{
    AuthError, MODELS_ORIGIN_ENV, ModelsError, ModelsOptions, RubricOptions, run_auth_login,
    run_auth_logout, run_auth_status, run_models, run_rubric,
};
#[cfg(feature = "native")]
pub use native::{
    BaselineAction, CheckMode, CheckOptions, CheckOutput, RulesError, Tier3Flags, rules_json,
    rules_text, run,
};
pub use schema::{SchemaView, UnknownSection};
#[cfg(feature = "semantic")]
pub use semantic::{AuthLoginOptions, AuthStatusOptions};

/// Render one view of the configuration schema.
pub fn schema(view: SchemaView<'_>, format: OutputFormat) -> Result<String, UnknownSection> {
    match format {
        OutputFormat::Text => schema::render_text(view),
        OutputFormat::Json => schema::render_json(view),
    }
}

/// Package version from `Cargo.toml`, as the HTTP user agent sends it.
///
/// `doclint --version` prints the build version instead: this version, followed by the
/// short commit when the binary was built from a Git checkout of this package.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Output syntax of `doclint check`, `doclint lint-rubric`, and `doclint models`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    /// Human- and agent-readable text.
    Text,
    /// Pretty-printed JSON.
    Json,
}

struct Collected {
    /// How many documents were linted.
    files: usize,
    findings: Vec<Finding>,
    /// How many more findings inline exceptions hid.
    excused: usize,
    /// How many links `settings.ignore_unmounted_file_urls` kept from `LNK003`.
    skipped_links: usize,
    /// How many semantic rules only the missing `--semantic` kept from running.
    skipped_semantic_rules: usize,
    #[cfg(feature = "semantic")]
    semantic: Option<SemanticReport>,
}

impl Collected {
    fn sorted(mut self) -> Self {
        Finding::sort(&mut self.findings);
        self
    }

    /// Applies the `accepted` baseline and builds the report.
    ///
    /// `whole_tree` is the policy of a run that checked every selected document. A run
    /// limited to some of them passes `None` and counts no stale baseline entry.
    fn into_report(
        self,
        accepted: Option<Baseline>,
        whole_tree: Option<&CompiledPolicy>,
    ) -> CheckReport {
        let (remaining, baselined, stale) = match accepted {
            Some(accepted) => {
                let applied = accepted.suppress(self.findings, |rule| {
                    whole_tree.is_some_and(|policy| policy.whole_tree_settles(rule))
                });
                (applied.remaining, Some(applied.hidden), applied.stale)
            }
            None => (self.findings, None, 0),
        };
        CheckReport::build(
            self.files,
            remaining,
            #[cfg(feature = "semantic")]
            self.semantic,
            HiddenCounts {
                excused: self.excused,
                baselined,
                stale,
                skipped_links: self.skipped_links,
                skipped_semantic_rules: self.skipped_semantic_rules,
            },
        )
    }
}

/// A snapshot, native check or rubric run could not produce a report.
#[derive(Debug)]
pub struct CheckError(CheckFailure);

#[derive(Debug)]
enum CheckFailure {
    /// The flags contradict each other.
    #[cfg(feature = "native")]
    Usage(String),
    /// A `--model`, `--endpoint`, or `--max-cost` value is invalid.
    #[cfg(feature = "semantic")]
    Setup(SetupError),
    /// The rule or the labeled cases of `lint-rubric` cannot be calibrated.
    #[cfg(feature = "semantic")]
    Rubric(RubricError),
    /// `doclint.toml` is unreadable or invalid.
    Config(ConfigError),
    /// Selecting, reading, or resolving the workspace failed.
    Workspace(WorkspaceError),
    /// The baseline could not be read, validated, or written.
    Baseline(BaselineError),
    /// The output could not be rendered as JSON.
    #[cfg(feature = "native")]
    Json(serde_json::Error),
}

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            #[cfg(feature = "native")]
            CheckFailure::Usage(message) => f.write_str(message),
            #[cfg(feature = "semantic")]
            CheckFailure::Setup(source) => source.fmt(f),
            #[cfg(feature = "semantic")]
            CheckFailure::Rubric(source) => source.fmt(f),
            CheckFailure::Config(source) => source.fmt(f),
            CheckFailure::Workspace(source) => source.fmt(f),
            CheckFailure::Baseline(source) => source.fmt(f),
            #[cfg(feature = "native")]
            CheckFailure::Json(source) => write!(f, "cannot render JSON output: {source}"),
        }
    }
}

impl Error for CheckError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match &self.0 {
            #[cfg(feature = "native")]
            CheckFailure::Usage(_) => None,
            #[cfg(feature = "semantic")]
            CheckFailure::Setup(source) => Some(source),
            #[cfg(feature = "semantic")]
            CheckFailure::Rubric(source) => Some(source),
            CheckFailure::Config(source) => Some(source),
            CheckFailure::Workspace(source) => Some(source),
            CheckFailure::Baseline(source) => Some(source),
            #[cfg(feature = "native")]
            CheckFailure::Json(source) => Some(source),
        }
    }
}

#[cfg(feature = "semantic")]
impl From<SetupError> for CheckError {
    fn from(source: SetupError) -> Self {
        Self(CheckFailure::Setup(source))
    }
}

#[cfg(feature = "semantic")]
impl From<RubricError> for CheckError {
    fn from(source: RubricError) -> Self {
        Self(CheckFailure::Rubric(source))
    }
}

impl From<ConfigError> for CheckError {
    fn from(source: ConfigError) -> Self {
        Self(CheckFailure::Config(source))
    }
}

impl From<WorkspaceError> for CheckError {
    fn from(source: WorkspaceError) -> Self {
        Self(CheckFailure::Workspace(source))
    }
}

impl From<BaselineError> for CheckError {
    fn from(source: BaselineError) -> Self {
        Self(CheckFailure::Baseline(source))
    }
}

#[cfg(feature = "native")]
impl From<serde_json::Error> for CheckError {
    fn from(source: serde_json::Error) -> Self {
        Self(CheckFailure::Json(source))
    }
}

/// What the deterministic checks of one run produced.
struct Deterministic {
    /// The loaded documents, which the semantic rules read next.
    #[cfg(feature = "semantic")]
    docs: LoadedDocs,
    /// Findings left after inline exceptions.
    findings: Vec<Finding>,
    /// How many more findings inline exceptions hid.
    excused: usize,
    /// How many links `settings.ignore_unmounted_file_urls` kept from `LNK003`.
    skipped_links: usize,
}

/// Load all required text and finish deterministic checks before any semantic request.
/// Rules limited to new text run only with the earlier texts in `base`.
fn deterministic(
    policy: &CompiledPolicy,
    selection: &Selection,
    index: &PathIndex,
    base: Option<&BaseTexts>,
) -> Result<Deterministic, CheckError> {
    let mut docs = LoadedDocs::load(selection, index, policy)?;
    let extras = docs.check_extras(&selection.registries, index, policy);
    docs.load_extras(extras, index, policy)?;
    let (mut findings, skipped_links) = rules::check_builtins(policy, selection, index, &docs)?;
    findings.extend(rules::custom::check(policy, selection, index, &docs, base)?);
    let excused = rules::exceptions::apply(policy, &docs, &mut findings);

    Ok(Deterministic {
        #[cfg(feature = "semantic")]
        docs,
        findings,
        excused,
        skipped_links,
    })
}
