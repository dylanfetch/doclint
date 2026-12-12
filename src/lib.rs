//! `doclint` — fast, agent-first Markdown linter and typechecker for code repositories and Obsidian vaults.

use std::error::Error;
use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde::Serialize;

use baseline::{Baseline, BaselineError};
use config::{CompiledPolicy, ConfigError, CustomRule, DocScope, RuleInfo};
use diagnostic::{CheckReport, Finding, RepoPath};
use rules::{BuiltinRule, RuleId};
use semantic::{ClientError, DecisionClient, Endpoint, EndpointError};
use workspace::{DiffScope, LoadedDocs, PathIndex, Selection, SelectionRequest, WorkspaceError};

pub mod baseline;
pub mod config;
pub mod diagnostic;
pub mod git;
pub mod init;
pub mod markdown;
pub mod rules;
pub mod schema;
pub mod semantic;
#[cfg(test)]
mod testutil;
pub mod workspace;

/// Crate version reported by the CLI.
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

/// Output syntax of `doclint check` and `doclint models`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    /// Human- and agent-readable text.
    Text,
    /// Pretty-printed JSON.
    Json,
}

/// What `doclint check --baseline` / `--write-baseline` asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaselineAction {
    /// Report every finding.
    None,
    /// Hide the findings the baseline at this path accepts.
    Read(PathBuf),
    /// Record every finding as the baseline at this path instead of reporting them.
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

/// Typed arguments of `doclint check`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckOptions {
    /// Lint root.
    pub root: PathBuf,
    /// Repeatable `--file` values, relative to the lint root.
    pub files: Vec<String>,
    /// `--diff-base` revision.
    pub diff_base: Option<String>,
    /// Output syntax.
    pub format: OutputFormat,
    /// What to produce.
    pub mode: CheckMode,
}

/// Standard output and exit status of a finished `doclint check` run.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckOutput {
    /// Text for standard output; a lint report is returned even when the lint fails.
    pub stdout: String,
    /// Process exit status: `0` pass, `1` errors, `2` warnings only.
    pub exit: ExitCode,
}

/// Failure that stops `doclint check` before it has a result to report.
#[derive(Debug)]
pub enum CheckError {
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
            Self::Config(source) => Some(source),
            Self::Workspace(source) => Some(source),
            Self::Baseline(source) => Some(source),
            Self::Json(source) => Some(source),
        }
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

/// Runs `doclint check`.
///
/// The policy is loaded once and an input baseline is validated before anything is
/// selected or parsed. `--file`, include/ignore, and `--diff-base` scoping all belong to
/// [`Selection::select`]. The Git comparisons and the file reads are separate
/// observations of a live work tree, not one snapshot.
///
/// A lint that finds defects is still `Ok`: the report and the verdict's exit status
/// are the result. `Err` means the run could not finish.
pub fn run(options: &CheckOptions) -> Result<CheckOutput, CheckError> {
    let root = options.root.as_path();
    let policy = CompiledPolicy::load(root, None)?;
    let accepted = match &options.mode {
        CheckMode::Lint {
            baseline: BaselineAction::Read(path),
            ..
        } => Some(Baseline::read(path)?),
        _ => None,
    };
    let request = SelectionRequest {
        files: &options.files,
        diff_base: options.diff_base.as_deref(),
    };
    let selection = Selection::select(root, &policy, request)?;
    let json = options.format == OutputFormat::Json;
    let success = |stdout| CheckOutput {
        stdout,
        exit: ExitCode::SUCCESS,
    };

    let (summary, deny_warnings, baseline) = match &options.mode {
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
            let explanation = Explanation::new(&policy, &selection, *list_files);
            return Ok(success(if json {
                to_json(&explanation)?
            } else {
                explanation.to_text()
            }));
        }
        CheckMode::Lint {
            summary,
            deny_warnings,
            baseline,
        } => (*summary, *deny_warnings, baseline),
    };

    let findings = collect_findings(root, &policy, &selection)?;
    if let BaselineAction::Write(path) = baseline {
        Baseline::write(path, &findings)?;
        let (path, count) = (path.display().to_string(), findings.len());
        return Ok(success(if json {
            to_json(&serde_json::json!({ "baseline": path, "findings": count }))?
        } else {
            format!("Wrote baseline `{path}` accepting {count} finding(s).\n")
        }));
    }
    let remaining = match accepted {
        Some(accepted) => accepted.suppress(findings),
        None => findings,
    };
    let report = CheckReport::new(remaining);
    Ok(CheckOutput {
        stdout: if json {
            report.to_json(summary)? + "\n"
        } else {
            report.to_text(summary)
        },
        exit: report.verdict().to_exit_code(deny_warnings),
    })
}

fn to_json(value: &impl Serialize) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(value).map(|json| json + "\n")
}

/// Environment variable that points `doclint models` at a loopback catalog server.
pub const MODELS_ORIGIN_ENV: &str = "DOCLINT_MODELS_ORIGIN";

/// Typed arguments of `doclint models`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelsOptions {
    /// Directory holding `doclint.toml`.
    pub root: PathBuf,
    /// Output syntax.
    pub format: OutputFormat,
    /// Value of [`MODELS_ORIGIN_ENV`]; `None` reads the OpenRouter catalog.
    pub origin: Option<String>,
}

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

/// Runs `doclint models`: lists the pay-as-you-go decision models of the catalog.
///
/// The config is validated before any network access. The one request is a public
/// `GET` without credentials; no document is read and no cache is created.
pub fn run_models(options: &ModelsOptions) -> Result<String, ModelsError> {
    CompiledPolicy::load(&options.root, None).map_err(ModelsError::Config)?;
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

/// Indexes, parses, and checks the targets of `selection` with every built-in and
/// deterministic custom rule, returning the findings in report order.
///
/// Only the documents those rules read are loaded beside the targets, and only the
/// targets receive findings.
fn collect_findings(
    root: &Path,
    policy: &CompiledPolicy,
    selection: &Selection,
) -> Result<Vec<Finding>, CheckError> {
    let index = PathIndex::new(root, selection.inventory.clone());
    let mut docs = LoadedDocs::load(selection, &index, policy)?;
    let extras = docs.check_extras(&index, policy);
    docs.load_extras(extras, &index, policy)?;
    let mut findings = rules::check_builtins(policy, selection, &index, &docs)?;
    findings.extend(rules::custom::check(policy, &index, &docs)?);
    Finding::sort(&mut findings);
    Ok(findings)
}

/// How one run treats a rule, as opposed to how the config enables it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Execution {
    /// The rule is evaluated on the counted files.
    Runs,
    /// `FRZ001` has no change evidence to judge without `--diff-base`.
    NeedsDiffBase,
    /// `[[rules.semantic]]` rules are matched against files but not evaluated by `check` yet.
    NotExecuted,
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
    /// changed frozen paths.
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
    fn new(policy: &'a CompiledPolicy, selection: &'a Selection, list_files: bool) -> Self {
        let targets = &selection.targets;
        // A count, and the counted paths themselves under `--list-files`.
        let matching = |applies: &dyn Fn(&RepoPath) -> bool, paths: &'a [RepoPath]| {
            let paths: Vec<&RepoPath> = paths.iter().filter(|path| applies(path)).collect();
            (paths.len(), list_files.then_some(paths))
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
            let (files, paths) = matching(&applies, subjects);
            let execution = match (custom, frozen && !has_diff) {
                (Some(CustomRule::Semantic(_)), _) => Execution::NotExecuted,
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
            let execution = match row.execution {
                Execution::Runs => format!("runs on {} {subject}", row.files),
                Execution::NeedsDiffBase => "not run without --diff-base".to_owned(),
                Execution::NotExecuted => {
                    format!(
                        "matches {} {subject}; semantic rules are not executed yet",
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
        // Columns are padded to the widest ID and state (`off (no kind has scope `frozen`)`).
        let row = |id: &str, severity: &str, state: &str, summary: &str| {
            format!("{id:<15}  tier1  {severity:<7}  {state:<32}  {summary}")
        };
        assert_eq!(
            lines[0],
            row(
                "STR001",
                "error",
                "on",
                "Duplicate custom heading ID or reserved layout ID collision"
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
