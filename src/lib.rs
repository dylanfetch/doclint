//! `doclint` — fast, agent-first Markdown linter and typechecker for code repositories and Obsidian vaults.

use std::error::Error;
use std::fmt::{self, Write as _};
#[cfg(feature = "semantic")]
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde::Serialize;

use baseline::{Baseline, BaselineError};
use config::{CompiledPolicy, ConfigError, CustomRule, DocScope, RuleInfo};
use config::{SemanticMode, SemanticRule};
use diagnostic::{CheckReport, Finding, RepoPath};
#[cfg(feature = "semantic")]
use diagnostic::{RubricReport, SemanticReport};
use rules::{BuiltinRule, RuleId};
#[cfg(feature = "semantic")]
use semantic::{
    ClientError, DecisionClient, Endpoint, EndpointError, RubricError, SemanticSetup, SetupError,
    context::Context, rubric,
};
use workspace::{DiffScope, LoadedDocs, PathIndex, Selection, SelectionRequest, WorkspaceError};

pub mod baseline;
pub mod config;
pub mod diagnostic;
pub mod git;
pub mod init;
mod link_url;
pub mod markdown;
pub mod rules;
pub mod schema;
#[cfg(feature = "semantic")]
pub mod semantic;
#[cfg(test)]
mod testutil;
pub mod workspace;

#[cfg(feature = "semantic")]
pub use semantic::{
    AuthError, AuthLoginOptions, AuthSource, AuthStatus, AuthStatusOptions, StoredFileStatus,
};

/// Package version from `Cargo.toml`, as the HTTP user agent sends it.
///
/// `doclint --version` prints the build version instead: this version, followed by the
/// short commit when the binary was built from a Git checkout of this package.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

fn single_line(text: &str) -> String {
    text.replace('\r', "\\r")
        .replace('\n', "\\n")
        .replace('\t', "\\t")
}

/// Renders `doclint rules` as one aligned text row per built-in and custom rule.
pub fn rules_text(policy: &CompiledPolicy) -> String {
    let rows: Vec<_> = policy
        .rule_summaries()
        .into_iter()
        .map(|row| (single_line(&row.state.to_string()), row))
        .collect();
    let id_width = rows.iter().map(|(_, row)| row.id.as_str().len()).max();
    let state_width = rows.iter().map(|(state, _)| state.len()).max();
    let (id_width, state_width) = (id_width.unwrap_or(0), state_width.unwrap_or(0));

    let mut out = String::new();
    for (state, row) in &rows {
        // Writing to a `String` cannot fail.
        let _ = writeln!(
            out,
            "{:<id_width$}  {}  {:<7}  {state:<state_width$}  {}",
            row.id.as_str(),
            row.tier,
            row.severity.as_str(),
            single_line(&row.summary),
        );
    }
    out
}

/// Renders `doclint rules --format json` as a pretty-printed array of rule rows.
pub fn rules_json(policy: &CompiledPolicy) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(&policy.rule_summaries())
}

/// Output syntax of `doclint check`, `doclint lint-rubric`, and `doclint models`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    /// Human- and agent-readable text.
    Text,
    /// Pretty-printed JSON.
    Json,
}

/// What `doclint check --baseline` / `--write-baseline` asked for.
///
/// The paths are used as given, relative to the working directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaselineAction {
    /// Neither flag: read the `[settings] baseline` of the config when it names one, and
    /// otherwise report every finding.
    None,
    /// Hide the findings the baseline at this path accepts, whatever the config names.
    Read(PathBuf),
    /// Record every finding as the baseline at this path instead of reporting them; a
    /// configured baseline is not read.
    Write(PathBuf),
}

/// What one `doclint check` run produces; flag combinations that make no sense together
/// cannot be expressed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckMode {
    /// `--list-files`: print the lint targets without parsing anything.
    ListFiles,
    /// `--explain`: describe the selection, kinds, and rules; `list_files` expands every
    /// count into its paths.
    Explain {
        /// Whether `--list-files` was also given.
        list_files: bool,
    },
    /// Lint the targets.
    Lint {
        /// `--summary`: report counts and verdict without individual findings.
        summary: bool,
        /// `--deny-warnings`: a warnings-only run exits `1` instead of `2`.
        deny_warnings: bool,
        /// Baseline to read or write.
        baseline: BaselineAction,
    },
}

/// Raw Tier 3 flags of `doclint check`, validated by [`run`] before any I/O.
///
/// The values stay unparsed strings up to that point so that a rejected `--endpoint`,
/// which may embed credentials, is never echoed by an argument parser.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Tier3Flags {
    /// `--semantic`: opt into the `[[rules.semantic]]` rules.
    pub semantic: bool,
    /// `--model`: decision model ID; required to execute.
    pub model: Option<String>,
    /// `--max-cost`: hard spending cap in USD; zero when absent.
    pub max_cost: Option<String>,
    /// `--endpoint`: loopback decision server used instead of OpenRouter.
    pub endpoint: Option<String>,
}

/// Typed arguments of `doclint check`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckOptions {
    /// Lint root.
    pub root: PathBuf,
    /// `--config`: config file read instead of `<root>/doclint.toml`.
    pub config: Option<PathBuf>,
    /// Repeatable `--file` values, relative to the lint root.
    pub files: Vec<String>,
    /// `--diff-base` revision.
    pub diff_base: Option<String>,
    /// Output syntax.
    pub format: OutputFormat,
    /// What to produce.
    pub mode: CheckMode,
    /// Tier 3 opt-in and execution flags.
    pub tier3: Tier3Flags,
}

#[cfg(feature = "semantic")]
/// Typed arguments of `doclint lint-rubric`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RubricOptions {
    /// Lint root.
    pub root: PathBuf,
    /// `--config`: config file read instead of `<root>/doclint.toml`.
    pub config: Option<PathBuf>,
    /// `--rule`: ID of the semantic rule to calibrate.
    pub rule: String,
    /// Repeatable `--pass` cases: documents the rule must judge clean.
    pub pass: Vec<String>,
    /// Repeatable `--fail` cases: documents the rule must judge defective.
    pub fail: Vec<String>,
    /// `--model`: decision model ID.
    pub model: String,
    /// `--max-cost`: hard spending cap in USD; zero when absent.
    pub max_cost: Option<String>,
    /// `--endpoint`: loopback decision server used instead of OpenRouter.
    pub endpoint: Option<String>,
    /// `--diff-base` revision; required for, and only accepted by, a `diff` rule.
    pub diff_base: Option<String>,
    /// Output syntax.
    pub format: OutputFormat,
}

/// Standard output and exit status of a finished `doclint check` or `lint-rubric` run.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckOutput {
    /// Text for standard output; a report is returned even when the run fails or stops.
    pub stdout: String,
    /// Process exit status: `0` pass, `1` errors or mismatches, `2` warnings only, `75`
    /// incomplete Tier 3 run.
    pub exit: ExitCode,
}

/// Failure that stops `doclint check` or `doclint lint-rubric` before it has a result
/// to report.
#[derive(Debug)]
pub enum CheckError {
    /// The flags contradict each other.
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
    Json(serde_json::Error),
}

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(message) => f.write_str(message),
            #[cfg(feature = "semantic")]
            Self::Setup(source) => source.fmt(f),
            #[cfg(feature = "semantic")]
            Self::Rubric(source) => source.fmt(f),
            Self::Config(source) => source.fmt(f),
            Self::Workspace(source) => source.fmt(f),
            Self::Baseline(source) => source.fmt(f),
            Self::Json(source) => write!(f, "cannot render JSON output: {source}"),
        }
    }
}

impl Error for CheckError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Usage(_) => None,
            #[cfg(feature = "semantic")]
            Self::Setup(source) => Some(source),
            #[cfg(feature = "semantic")]
            Self::Rubric(source) => Some(source),
            Self::Config(source) => Some(source),
            Self::Workspace(source) => Some(source),
            Self::Baseline(source) => Some(source),
            Self::Json(source) => Some(source),
        }
    }
}

#[cfg(feature = "semantic")]
impl From<SetupError> for CheckError {
    fn from(source: SetupError) -> Self {
        Self::Setup(source)
    }
}

#[cfg(feature = "semantic")]
impl From<RubricError> for CheckError {
    fn from(source: RubricError) -> Self {
        Self::Rubric(source)
    }
}

impl From<ConfigError> for CheckError {
    fn from(source: ConfigError) -> Self {
        Self::Config(source)
    }
}

impl From<WorkspaceError> for CheckError {
    fn from(source: WorkspaceError) -> Self {
        Self::Workspace(source)
    }
}

impl From<BaselineError> for CheckError {
    fn from(source: BaselineError) -> Self {
        Self::Baseline(source)
    }
}

impl From<serde_json::Error> for CheckError {
    fn from(source: serde_json::Error) -> Self {
        Self::Json(source)
    }
}

#[cfg(feature = "semantic")]
/// Decides what the Tier 3 flags mean for `mode`, without any I/O.
///
/// `Some` is a validated execution: a lint with `--semantic`. Inspection sends and costs
/// nothing, so it accepts `--semantic` only to describe a run (with `--explain`) and
/// never an execution flag; an ordinary lint accepts none of them.
fn tier3_setup(mode: &CheckMode, flags: &Tier3Flags) -> Result<Option<SemanticSetup>, CheckError> {
    let given = [
        ("--model", &flags.model),
        ("--max-cost", &flags.max_cost),
        ("--endpoint", &flags.endpoint),
    ];
    let execution_flag = given
        .iter()
        .find_map(|(flag, value)| value.as_ref().and(Some(*flag)));
    let usage = |message: String| Err(CheckError::Usage(message));
    match (mode, flags.semantic, execution_flag) {
        (CheckMode::ListFiles | CheckMode::Explain { .. }, _, Some(flag)) => usage(format!(
            "`{flag}` cannot be combined with `--list-files` or `--explain`: inspection \
             sends nothing and costs nothing"
        )),
        (CheckMode::ListFiles, true, None) => usage(
            "`--semantic` cannot be combined with `--list-files` alone; add `--explain` to \
             see what the semantic rules would run on"
                .to_owned(),
        ),
        (CheckMode::Lint { .. }, false, Some(flag)) => usage(format!(
            "`{flag}` needs `--semantic`: an ordinary check stays offline"
        )),
        (CheckMode::Lint { .. }, true, _) => {
            let Some(model) = &flags.model else {
                return usage(
                    "`--semantic` needs `--model ID`; `doclint models` lists the decision models"
                        .to_owned(),
                );
            };
            let (max_cost, endpoint) = (flags.max_cost.as_deref(), flags.endpoint.as_deref());
            Ok(Some(SemanticSetup::from_flags(model, max_cost, endpoint)?))
        }
        _ => Ok(None),
    }
}

/// Fixed usage error shared by unavailable commands and check flags.
#[cfg(not(feature = "semantic"))]
pub const SEMANTIC_UNAVAILABLE: &str =
    "Tier 3 is unavailable in this build. Rebuild doclint with `--features semantic`.";

#[cfg(not(feature = "semantic"))]
fn tier3_setup(flags: &Tier3Flags) -> Result<(), CheckError> {
    if flags != &Tier3Flags::default() {
        return Err(CheckError::Usage(SEMANTIC_UNAVAILABLE.to_owned()));
    }
    Ok(())
}

/// The baseline a run reads or writes once the policy is known.
///
/// A flag wins with its path as given; without one, a lint reads the `[settings] baseline`
/// of the config below `root`. Inspection never touches a baseline.
fn effective_baseline(mode: &CheckMode, policy: &CompiledPolicy, root: &Path) -> BaselineAction {
    match mode {
        CheckMode::ListFiles | CheckMode::Explain { .. } => BaselineAction::None,
        CheckMode::Lint { baseline, .. } => match (baseline, &policy.settings.baseline) {
            (BaselineAction::None, Some(path)) => BaselineAction::Read(root.join(path.as_path())),
            (action, _) => action.clone(),
        },
    }
}

/// Runs `doclint check`.
///
/// The policy is loaded once, and the input baseline (`--baseline`, or else the config's
/// `[settings] baseline`) is validated before anything is selected, parsed, or sent.
/// `--file`, include/ignore, and `--diff-base` scoping all belong to
/// [`Selection::select`]. The Git comparisons and the file reads are separate
/// observations of a live work tree, not one snapshot.
///
/// A lint that finds defects is still `Ok`: the report and the verdict's exit status
/// are the result, and so is a Tier 3 run that stopped incomplete. `Err` means the run
/// could not start or finish.
pub fn run(options: &CheckOptions) -> Result<CheckOutput, CheckError> {
    let root = options.root.as_path();
    #[cfg(feature = "semantic")]
    let setup = tier3_setup(&options.mode, &options.tier3)?;
    #[cfg(not(feature = "semantic"))]
    tier3_setup(&options.tier3)?;
    let policy = CompiledPolicy::load(root, options.config.as_deref())?;
    let baseline = effective_baseline(&options.mode, &policy, root);
    let accepted = match &baseline {
        BaselineAction::Read(path) => Some(Baseline::read(path)?),
        BaselineAction::None | BaselineAction::Write(_) => None,
    };
    let diff_base = options.diff_base.as_deref();
    let request = SelectionRequest {
        files: &options.files,
        diff_base,
    };
    let selection = Selection::select(root, &policy, request)?;
    let json = options.format == OutputFormat::Json;
    let success = |stdout| CheckOutput {
        stdout,
        exit: ExitCode::SUCCESS,
    };

    let (summary, deny_warnings) = match &options.mode {
        CheckMode::ListFiles => {
            return Ok(success(if json {
                to_json(&selection.targets)?
            } else {
                selection
                    .targets
                    .iter()
                    .fold(String::new(), |out, path| out + path.as_str() + "\n")
            }));
        }
        CheckMode::Explain { list_files } => {
            let semantic = options.tier3.semantic;
            let explanation = Explanation::new(&policy, &selection, *list_files, semantic);
            return Ok(success(if json {
                to_json(&explanation)?
            } else {
                explanation.to_text()
            }));
        }
        CheckMode::Lint {
            summary,
            deny_warnings,
            ..
        } => (*summary, *deny_warnings),
    };

    // OpenRouter credentials are read only by a Tier 3 run targeting OpenRouter.
    #[cfg(feature = "semantic")]
    let tier3 = setup.as_ref().map(|setup| Tier3 {
        setup,
        client: DecisionClient::for_endpoint(&setup.endpoint),
        diff_base,
    });
    let collected = collect_findings(
        root,
        &policy,
        selection,
        #[cfg(feature = "semantic")]
        tier3.as_ref(),
    )?;

    // An incomplete run never becomes a baseline: it reports what it has and exits 75.
    #[cfg(feature = "semantic")]
    let complete = collected
        .semantic
        .as_ref()
        .is_none_or(|run| run.outcome.is_complete());
    #[cfg(not(feature = "semantic"))]
    let complete = true;
    if let (BaselineAction::Write(path), true) = (&baseline, complete) {
        return Ok(success(collected.write_baseline(path, json)?));
    }
    let report = collected.into_report(accepted);
    Ok(CheckOutput {
        stdout: if json {
            report.to_json(summary)? + "\n"
        } else {
            report.to_text(summary)
        },
        exit: report.verdict().to_exit_code(deny_warnings),
    })
}

struct Collected {
    findings: Vec<Finding>,
    #[cfg(feature = "semantic")]
    semantic: Option<SemanticReport>,
}

impl Collected {
    fn write_baseline(&self, path: &Path, json: bool) -> Result<String, CheckError> {
        Baseline::write(path, &self.findings)?;
        let (path, count) = (path.display().to_string(), self.findings.len());
        if json {
            return Ok(to_json(&BaselineWritten {
                baseline: &path,
                findings: count,
                #[cfg(feature = "semantic")]
                semantic: self.semantic.as_ref(),
            })?);
        }
        let written = format!("Wrote baseline `{path}` accepting {count} finding(s).\n");
        #[cfg(feature = "semantic")]
        let written = written
            + &self
                .semantic
                .as_ref()
                .map_or_else(String::new, SemanticReport::to_text);
        Ok(written)
    }

    fn into_report(self, accepted: Option<Baseline>) -> CheckReport {
        let (remaining, baselined) = match accepted {
            Some(accepted) => {
                let (remaining, hidden) = accepted.suppress_counted(self.findings);
                (remaining, Some(hidden))
            }
            None => (self.findings, None),
        };
        CheckReport::build(
            remaining,
            #[cfg(feature = "semantic")]
            self.semantic,
            baselined,
        )
    }
}

/// JSON printed after `--write-baseline`; `semantic` is present for a Tier 3 run.
#[derive(Serialize)]
struct BaselineWritten<'a> {
    baseline: &'a str,
    findings: usize,
    #[cfg(feature = "semantic")]
    #[serde(skip_serializing_if = "Option::is_none")]
    semantic: Option<&'a SemanticReport>,
}

#[cfg(feature = "semantic")]
/// Runs `doclint lint-rubric`: decides the items of one semantic rule for labeled
/// documents and reports whether each label was observed.
///
/// The rule, every case, and the flags are validated before the cache is opened or
/// anything is sent. Only the named rule runs; no other rule is evaluated and no finding
/// is reported. A calibration that finishes is `Ok` whether or not the labels match.
pub fn run_rubric(options: &RubricOptions) -> Result<CheckOutput, CheckError> {
    let root = options.root.as_path();
    let (max_cost, endpoint) = (options.max_cost.as_deref(), options.endpoint.as_deref());
    let setup = SemanticSetup::from_flags(&options.model, max_cost, endpoint)?;
    let policy = CompiledPolicy::load(root, options.config.as_deref())?;
    let (custom, rule) = rubric::find_rule(&policy, &options.rule)?;
    let cases = rubric::labels(&options.pass, &options.fail)?;
    let diff_base = options.diff_base.as_deref();
    rubric::check_diff_base(rule, diff_base)?;

    let files: Vec<String> = cases.keys().map(ToString::to_string).collect();
    let request = SelectionRequest {
        files: &files,
        diff_base,
    };
    let mut selection = match Selection::select(root, &policy, request) {
        // `Selection` owns file scoping; only its `--file` wording is replaced here.
        Err(WorkspaceError::MissingFile { path }) => {
            return Err(RubricError::NotATarget(path).into());
        }
        selection => selection?,
    };
    rubric::check_targets(&policy, &selection, custom, &cases)?;
    let index = PathIndex::new(root, std::mem::take(&mut selection.inventory));
    let mut docs = LoadedDocs::load(&selection, &index, &policy)?;
    let rules = [custom];
    let context = Context::load(root, &policy, &index, &mut docs, &rules, diff_base)?;
    let items = context.items();
    rubric::check_items(rule, &cases, &items)?;

    let client = DecisionClient::for_endpoint(&setup.endpoint);
    let run = semantic::execute(root, &setup, &client, &items);
    let compared = rubric::compare(&cases, &items, &run.scores);
    let id = RuleId::Custom(rule.header.id.clone());
    let report = RubricReport::new(id, compared, run.report);
    Ok(CheckOutput {
        stdout: match options.format {
            OutputFormat::Json => report.to_json()? + "\n",
            OutputFormat::Text => report.to_text(),
        },
        exit: report.verdict().to_exit_code(false),
    })
}

fn to_json(value: &impl Serialize) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(value).map(|json| json + "\n")
}

#[cfg(feature = "semantic")]
/// Environment variable that points `doclint models` at a loopback catalog server.
pub const MODELS_ORIGIN_ENV: &str = "DOCLINT_MODELS_ORIGIN";

#[cfg(feature = "semantic")]
/// Typed arguments of `doclint models`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelsOptions {
    /// Directory holding `doclint.toml`.
    pub root: PathBuf,
    /// `--config`: config file read instead of `<root>/doclint.toml`.
    pub config: Option<PathBuf>,
    /// Output syntax.
    pub format: OutputFormat,
    /// Value of [`MODELS_ORIGIN_ENV`]; `None` reads the OpenRouter catalog.
    pub origin: Option<String>,
}

#[cfg(feature = "semantic")]
/// Failure that stops `doclint models` before it has a catalog to print.
#[derive(Debug)]
pub enum ModelsError {
    /// `doclint.toml` is unreadable or invalid.
    Config(ConfigError),
    /// [`MODELS_ORIGIN_ENV`] is not a loopback origin.
    Origin(EndpointError),
    /// The catalog could not be read.
    Catalog(ClientError),
    /// The output could not be rendered as JSON.
    Json(serde_json::Error),
}

#[cfg(feature = "semantic")]
impl fmt::Display for ModelsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(source) => source.fmt(f),
            Self::Origin(source) => write!(f, "invalid `{MODELS_ORIGIN_ENV}`: {source}"),
            Self::Catalog(source) => source.fmt(f),
            Self::Json(source) => write!(f, "cannot render JSON output: {source}"),
        }
    }
}

#[cfg(feature = "semantic")]
impl Error for ModelsError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Config(source) => Some(source),
            Self::Origin(source) => Some(source),
            Self::Catalog(source) => Some(source),
            Self::Json(source) => Some(source),
        }
    }
}

#[cfg(feature = "semantic")]
/// Runs `doclint models`: lists the pay-as-you-go decision models of the catalog.
///
/// The config is validated before any network access. The one request is a public
/// `GET` without credentials; no document is read and no cache is created.
pub fn run_models(options: &ModelsOptions) -> Result<String, ModelsError> {
    CompiledPolicy::load(&options.root, options.config.as_deref()).map_err(ModelsError::Config)?;
    let endpoint = match &options.origin {
        Some(origin) => Endpoint::parse_loopback(origin).map_err(ModelsError::Origin)?,
        None => Endpoint::openrouter(),
    };
    let catalog = DecisionClient::catalog(&endpoint).map_err(ModelsError::Catalog)?;
    match options.format {
        OutputFormat::Text => Ok(catalog.to_text()),
        OutputFormat::Json => catalog.to_json().map_err(ModelsError::Json),
    }
}

#[cfg(feature = "semantic")]
/// Runs `doclint auth login`: authenticates with OpenRouter via browser OAuth PKCE and
/// stores the resulting API key in the user's config directory.
///
/// The authorization URL and progress messages are written and flushed to `output` before
/// waiting on the loopback callback.
pub fn run_auth_login(
    options: AuthLoginOptions,
    output: &mut impl io::Write,
) -> Result<(), AuthError> {
    semantic::auth::login(options, output)
}

#[cfg(feature = "semantic")]
/// Runs `doclint auth status`: reports OpenRouter authentication state and credential
/// source without ever exposing the API key.
pub fn run_auth_status(options: AuthStatusOptions) -> Result<String, AuthError> {
    let status = semantic::auth::status()?;
    match options.format {
        OutputFormat::Text => Ok(status.to_text()),
        OutputFormat::Json => status.to_json().map_err(AuthError::Json),
    }
}

#[cfg(feature = "semantic")]
/// Runs `doclint auth logout`: removes locally stored OpenRouter credentials idempotently.
pub fn run_auth_logout() -> Result<String, AuthError> {
    semantic::auth::logout()
}

#[cfg(feature = "semantic")]
/// What a lint needs to evaluate the semantic rules as well.
struct Tier3<'a> {
    setup: &'a SemanticSetup,
    client: DecisionClient,
    diff_base: Option<&'a str>,
}

/// Indexes, parses, and checks the targets of `selection` with every built-in and
/// deterministic custom rule and, when `tier3` is given, with the semantic rules this
/// run executes. Returns the findings in report order beside the Tier 3 report.
///
/// One index and one parse of the targets serve both. Only the documents a rule reads
/// are loaded beside the targets, and only the targets receive findings, except that a
/// registry rule `selection` selected reports on its index either way. The semantic
/// rules run last, so nothing is sent when a deterministic rule cannot be evaluated; a
/// run that stops incomplete keeps the findings of the items it finished.
fn collect_findings(
    root: &Path,
    policy: &CompiledPolicy,
    mut selection: Selection,
    #[cfg(feature = "semantic")] tier3: Option<&Tier3<'_>>,
) -> Result<Collected, CheckError> {
    let index = PathIndex::new(root, std::mem::take(&mut selection.inventory));
    let mut docs = LoadedDocs::load(&selection, &index, policy)?;
    let extras = docs.check_extras(&index, policy);
    docs.load_extras(extras, &index, policy)?;
    let mut findings = rules::check_builtins(policy, &selection, &index, &docs)?;
    findings.extend(rules::custom::check(policy, &selection, &index, &docs)?);

    #[cfg(feature = "semantic")]
    let semantic = match tier3 {
        Some(tier3) => {
            let has_diff = tier3.diff_base.is_some();
            let active = |rule: &&CustomRule| {
                matches!(rule, CustomRule::Semantic(rule)
                    if semantic_execution(rule, true, has_diff) == Execution::Runs)
            };
            let rules: Vec<&CustomRule> = policy.custom_rules.iter().filter(active).collect();
            let context = Context::load(root, policy, &index, &mut docs, &rules, tier3.diff_base)?;
            let items = context.items();
            let run = semantic::execute(root, tier3.setup, &tier3.client, &items);
            let defective = items
                .iter()
                .zip(&run.scores)
                .filter(|(_, score)| score.is_defect());
            findings.extend(defective.map(|(item, _)| item.finding()));
            Some(run.report)
        }
        None => None,
    };
    Finding::sort(&mut findings);
    Ok(Collected {
        findings,
        #[cfg(feature = "semantic")]
        semantic,
    })
}

/// How one run treats a rule, as opposed to how the config enables it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Execution {
    /// The rule is evaluated on the counted files.
    Runs,
    /// `FRZ001` and semantic `diff` rules have no change evidence to judge without
    /// `--diff-base`.
    NeedsDiffBase,
    /// A `[[rules.semantic]]` rule is matched against files but not evaluated without
    /// `--semantic`.
    NotExecuted,
}

/// How a run treats the semantic `rule`: the one invocation gate that `--explain`
/// describes and `check --semantic` executes.
fn semantic_execution(rule: &SemanticRule, opted_in: bool, has_diff_base: bool) -> Execution {
    if !opted_in {
        Execution::NotExecuted
    } else if rule.context.mode() == SemanticMode::Diff && !has_diff_base {
        Execution::NeedsDiffBase
    } else {
        Execution::Runs
    }
}

/// One `kinds:` row of `--explain`.
#[derive(Debug, Serialize)]
struct KindRow<'a> {
    /// Declared kind name; `None` for documents no kind matches.
    kind: Option<&'a str>,
    scope: DocScope,
    files: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    paths: Option<Vec<&'a RepoPath>>,
}

/// One `rules:` row of `--explain`: the configured state plus what this run does.
#[derive(Debug, Serialize)]
struct RuleRow<'a> {
    #[serde(flatten)]
    info: RuleInfo,
    execution: Execution,
    /// Selected files the rule applies to, which are the files it runs on; for `FRZ001`,
    /// changed frozen paths; for a registry rule, its index when this run evaluates it.
    files: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    paths: Option<Vec<&'a RepoPath>>,
}

/// `--explain`: which files a run selects, how kinds classify them, and what every rule
/// does with them.
#[derive(Debug, Serialize)]
struct Explanation<'a> {
    targets: usize,
    /// Paths changed since `--diff-base`; `None` when no diff base was given.
    changed: Option<usize>,
    kinds: Vec<KindRow<'a>>,
    rules: Vec<RuleRow<'a>>,
}

impl<'a> Explanation<'a> {
    /// `semantic` is whether `--semantic` was given; the files counted for a semantic
    /// rule are the eligible source documents, not the requests a run would send.
    fn new(
        policy: &'a CompiledPolicy,
        selection: &'a Selection,
        list_files: bool,
        semantic: bool,
    ) -> Self {
        let targets = &selection.targets;
        // A count, and the counted paths themselves under `--list-files`.
        let counted = |paths: Vec<&'a RepoPath>| (paths.len(), list_files.then_some(paths));
        let matching = |applies: &dyn Fn(&RepoPath) -> bool, paths: &'a [RepoPath]| {
            counted(paths.iter().filter(|path| applies(path)).collect())
        };

        let declared = policy.kinds.iter().map(|kind| (Some(kind), kind.scope));
        let kinds = declared
            .chain([(None, DocScope::Live)])
            .map(|(kind, scope)| {
                let name = kind.map(|kind| kind.name.as_str());
                let of_kind = |path: &RepoPath| {
                    policy.for_doc(path).kind().map(|kind| kind.name.as_str()) == name
                };
                let (files, paths) = matching(&of_kind, targets);
                KindRow {
                    kind: name,
                    scope,
                    files,
                    paths,
                }
            });

        let has_diff = selection.diff != DiffScope::NotRequested;
        let rules = policy.rule_summaries().into_iter().map(|info| {
            let frozen = info.id == RuleId::Builtin(BuiltinRule::Frz001);
            let mut custom_rules = policy.custom_rules.iter();
            let custom = custom_rules.find(|rule| rule.header().id.as_str() == info.id.as_str());
            let applies = |path: &RepoPath| {
                let doc = policy.for_doc(path);
                match (info.id.as_builtin(), custom) {
                    (Some(rule), _) => doc.builtin_applies(rule),
                    (None, Some(rule)) => doc.custom_applies(rule),
                    (None, None) => false,
                }
            };
            // `FRZ001` judges changed frozen paths, deleted ones included, not targets.
            let subjects = if frozen {
                &selection.frozen_changed
            } else {
                targets
            };
            // A registry rule runs once on its index when the selection selected it,
            // which under `--diff-base` does not need the index to be a target.
            let (files, paths) = match custom {
                Some(CustomRule::Registry(rule)) => {
                    let selected = selection.registries.contains(&rule.header.id);
                    counted(selected.then_some(&rule.index).into_iter().collect())
                }
                _ => matching(&applies, subjects),
            };
            let execution = match (custom, frozen && !has_diff) {
                (Some(CustomRule::Semantic(rule)), _) => {
                    semantic_execution(rule, semantic, has_diff)
                }
                (None, true) => Execution::NeedsDiffBase,
                _ => Execution::Runs,
            };
            RuleRow {
                info,
                execution,
                files,
                paths,
            }
        });

        Self {
            targets: targets.len(),
            changed: match &selection.diff {
                DiffScope::NotRequested => None,
                DiffScope::Changed(paths) => Some(paths.len()),
            },
            kinds: kinds.collect(),
            rules: rules.collect(),
        }
    }

    fn to_text(&self) -> String {
        let mut out = format!("targets: {} file(s)\n", self.targets);
        // Writing to a `String` cannot fail.
        let _ = match self.changed {
            Some(changed) => writeln!(out, "diff base: {changed} changed path(s)"),
            None => writeln!(
                out,
                "diff base: none (change state does not narrow the targets)"
            ),
        };
        let listed = |out: &mut String, paths: Option<&Vec<&RepoPath>>| {
            for path in paths.into_iter().flatten() {
                let _ = writeln!(out, "      {path}");
            }
        };

        out.push_str("\nkinds:\n");
        let name = |row: &KindRow<'_>| row.kind.unwrap_or("(unclassified)").to_owned();
        let width = self.kinds.iter().map(|row| name(row).len()).max();
        let width = width.unwrap_or(0);
        for row in &self.kinds {
            let (name, scope) = (name(row), row.scope.as_str());
            let _ = writeln!(out, "  {name:<width$}  {scope:<7}  {} file(s)", row.files);
            listed(&mut out, row.paths.as_ref());
        }

        out.push_str("\nrules:\n");
        let states: Vec<String> = self
            .rules
            .iter()
            .map(|row| single_line(&row.info.state.to_string()))
            .collect();
        let id_width = self
            .rules
            .iter()
            .map(|row| row.info.id.as_str().len())
            .max();
        let state_width = states.iter().map(String::len).max();
        let (id_width, state_width) = (id_width.unwrap_or(0), state_width.unwrap_or(0));
        for (row, state) in self.rules.iter().zip(&states) {
            let frozen = row.info.id == RuleId::Builtin(BuiltinRule::Frz001);
            let subject = if frozen {
                "changed frozen path(s)"
            } else {
                "file(s)"
            };
            let execution = match (row.execution, frozen) {
                (Execution::Runs, _) => format!("runs on {} {subject}", row.files),
                (Execution::NeedsDiffBase, true) => "not run without --diff-base".to_owned(),
                (Execution::NeedsDiffBase, false) => format!(
                    "matches {} {subject}; not run without --diff-base",
                    row.files
                ),
                (Execution::NotExecuted, _) => {
                    format!(
                        "matches {} {subject}; not run without --semantic",
                        row.files
                    )
                }
            };
            let id = row.info.id.as_str();
            let _ = writeln!(out, "  {id:<id_width$}  {state:<state_width$}  {execution}");
            listed(&mut out, row.paths.as_ref());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_non_empty() {
        assert_ne!(VERSION, "");
    }

    #[test]
    fn rules_text_aligns_one_row_per_rule() {
        let policy = config::compile_for_test(
            "[[rules.pattern]]\nid = 'no-todo-markers'\npattern = \"TODO\\nitem\"",
        )
        .expect("compile");
        let text = rules_text(&policy);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), rules::BUILTIN_RULES.len() + 1);
        // Columns are padded to the widest ID and state
        // (`off (no kind declares frontmatter field constraints)`).
        let row = |id: &str, severity: &str, state: &str, summary: &str| {
            format!("{id:<15}  tier1  {severity:<7}  {state:<52}  {summary}")
        };
        assert_eq!(
            lines[0],
            row(
                "STR001",
                "error",
                "on",
                "Duplicate heading ID or reserved layout ID collision"
            )
        );
        assert_eq!(
            lines[2],
            row(
                "STR003",
                "warning",
                "off (opt-in; add it to select)",
                "Raw HTML in Markdown body"
            )
        );
        assert_eq!(
            lines[lines.len() - 1],
            row(
                "no-todo-markers",
                "error",
                "on",
                "Forbidden pattern `TODO\\nitem`"
            )
        );
    }
}
