//! Native commands, including selection, inspection and optional Tier 3 execution.

use std::error::Error;
use std::fmt::{self, Write as _};
#[cfg(feature = "semantic")]
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde::Serialize;

#[cfg(feature = "semantic")]
use crate::config::ConfigError;
use crate::config::{CompiledPolicy, CustomRule, DocScope, RuleInfo};
use crate::config::{SemanticMode, SemanticRule};
use crate::diagnostic::RepoPath;
#[cfg(feature = "semantic")]
use crate::diagnostic::RubricReport;
use crate::git::GitContext;
use crate::rules::{BuiltinRule, RuleId};
#[cfg(feature = "semantic")]
use crate::semantic::{
    self, AuthLoginOptions, AuthStatusOptions, ClientError, DecisionClient, Endpoint,
    EndpointError, ExecutionFlags, ModelId, Rounds, RubricError, SemanticSetup, cases, confine,
    context::{ActiveRule, Context, Item},
    rubric::{self, CaseError, Group},
};
use crate::unused_config::UnusedConfig;
#[cfg(feature = "semantic")]
use crate::workspace::LoadedDocs;
use crate::workspace::{
    BaseTexts, DiffScope, PathIndex, Selection, SelectionRequest, WorkspaceError,
};
use crate::{CheckError, CheckFailure, Collected, OutputFormat, deterministic};

/// Keeps `text` on one output line.
pub(crate) fn single_line(text: &str) -> String {
    text.replace('\r', "\\r")
        .replace('\n', "\\n")
        .replace('\t', "\\t")
}

/// Renders `doclint rules` as one aligned text row per built-in and custom rule.
fn render_rules(policy: &CompiledPolicy) -> String {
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

/// Failure loading or rendering the rule list.
#[derive(Debug)]
pub struct RulesError(Box<dyn Error + Send + Sync>);

impl fmt::Display for RulesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl Error for RulesError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&*self.0)
    }
}

fn rules_policy(root: &Path, config: Option<&Path>) -> Result<CompiledPolicy, RulesError> {
    CompiledPolicy::load(root, config).map_err(|err| RulesError(Box::new(err)))
}

/// Load the policy and list its rules as aligned text.
pub fn rules_text(root: &Path, config: Option<&Path>) -> Result<String, RulesError> {
    Ok(render_rules(&rules_policy(root, config)?))
}

/// Load the policy and list its rules as a JSON array.
pub fn rules_json(root: &Path, config: Option<&Path>) -> Result<String, RulesError> {
    serde_json::to_string_pretty(&rules_policy(root, config)?.rule_summaries())
        .map_err(|err| RulesError(Box::new(err)))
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
    /// `--unused-config`: list the config entries that have no effect on the whole tree,
    /// so it accepts neither [`CheckOptions::files`] nor [`CheckOptions::diff_base`].
    /// Documents are read only to judge `ignore_rules` and `ignore_paths`, and no finding is
    /// reported.
    UnusedConfig,
    /// Lint the targets.
    Lint {
        /// `--summary`: report counts and verdict without individual findings.
        summary: bool,
        /// `--deny-warnings`: a warnings-only run exits `1` instead of `2`.
        deny_warnings: bool,
    },
}

/// Raw Tier 3 flags of `doclint check`.
///
/// [`run`] parses the values before any I/O. Whether they fit together depends on the
/// config, so that is checked once it is loaded, before anything is selected. The values stay unparsed strings up to that point so that a rejected `--endpoint`,
/// which may embed credentials, is never echoed by an argument parser.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Tier3Flags {
    /// `--semantic` (`true`) or `--no-semantic` (`false`): whether the `[[rules.semantic]]`
    /// rules run; without either, `settings.semantic.enabled` decides.
    pub semantic: Option<bool>,
    /// `--model`: decision model ID; overrides the models of the config.
    pub model: Option<String>,
    /// `--max-cost`: hard spending cap in USD; overrides the one of the config.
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
    /// The labeled cases.
    pub cases: RubricCases,
    /// `--repeat`: decide every input this many times, at least 2, without the cache.
    pub repeat: Option<u32>,
    /// `--model`: decision model ID; overrides the models of the config.
    pub model: Option<String>,
    /// `--max-cost`: hard spending cap in USD; overrides the one of the config.
    pub max_cost: Option<String>,
    /// `--endpoint`: loopback decision server used instead of OpenRouter.
    pub endpoint: Option<String>,
    /// Output syntax.
    pub format: OutputFormat,
}

#[cfg(feature = "semantic")]
/// Where the labeled cases of `doclint lint-rubric` come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RubricCases {
    /// Documents of the lint root.
    Documents {
        /// Repeatable `--pass` cases: documents the rule must judge clean.
        pass: Vec<String>,
        /// Repeatable `--fail` cases: documents the rule must judge defective.
        fail: Vec<String>,
        /// `--diff-base` revision; required for, and only accepted by, a `diff` rule.
        diff_base: Option<String>,
    },
    /// `--cases`: TOML file with labeled texts for a `diff` or `linked_pair` rule; a
    /// relative path starts at the working directory.
    File(PathBuf),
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

/// Whether a check of this config runs the semantic rules: the flag, then
/// `settings.semantic.enabled`. The run, the count of skipped rules, and `--explain` all
/// follow this answer; `--list-files` and `--unused-config` never run a rule.
fn semantic_requested(flags: &Tier3Flags, policy: &CompiledPolicy) -> bool {
    flags.semantic.unwrap_or(policy.semantic.enabled)
}

/// What a Tier 3 run needs beside its documents, settled before anything is selected.
#[cfg(feature = "semantic")]
#[derive(Debug)]
struct Tier3Plan<'a> {
    setup: SemanticSetup,
    rules: Vec<ActiveRule<'a>>,
}

/// Decides what the Tier 3 flags mean for this check, without any I/O.
///
/// `Some` is a run of the semantic rules. Inspection sends and costs nothing, so it accepts
/// `--semantic` only to describe a run (with `--explain`) and never an execution flag; a
/// lint accepts one only when the semantic rules run.
#[cfg(feature = "semantic")]
fn tier3_plan<'a>(
    options: &CheckOptions,
    execution: &'a ExecutionFlags,
    policy: &'a CompiledPolicy,
) -> Result<Option<Tier3Plan<'a>>, CheckError> {
    let flags = &options.tier3;
    let given = [
        ("--model", &flags.model),
        ("--max-cost", &flags.max_cost),
        ("--endpoint", &flags.endpoint),
    ];
    let execution_flag = given
        .iter()
        .find_map(|(flag, value)| value.as_ref().and(Some(*flag)));
    let asked = flags.semantic == Some(true);
    let usage = |message: String| Err(CheckError(CheckFailure::Usage(message)));
    match (&options.mode, execution_flag) {
        (CheckMode::UnusedConfig, flag) if asked || flag.is_some() => usage(format!(
            "`{}` cannot be combined with `--unused-config`: it judges the semantic rules \
             by the documents they would run on, and sends nothing",
            flag.unwrap_or("--semantic")
        )),
        (CheckMode::ListFiles | CheckMode::Explain { .. }, Some(flag)) => usage(format!(
            "`{flag}` cannot be combined with `--list-files` or `--explain`: inspection \
             sends nothing and costs nothing"
        )),
        (CheckMode::ListFiles, None) if asked => usage(
            "`--semantic` cannot be combined with `--list-files` alone; add `--explain` to \
             see what the semantic rules would run on"
                .to_owned(),
        ),
        (CheckMode::Lint { .. }, flag) => match (semantic_requested(flags, policy), flag) {
            (true, _) => {
                let has_diff = options.diff_base.is_some();
                Ok(Some(Tier3Plan {
                    setup: execution.setup(&policy.semantic),
                    rules: active_rules(policy, execution, has_diff)?,
                }))
            }
            (false, Some(flag)) => usage(format!(
                "`{flag}` needs `--semantic`: without it, or `enabled = true` in \
                 `[settings.semantic]`, a check stays offline"
            )),
            (false, None) => Ok(None),
        },
        _ => Ok(None),
    }
}

/// Semantic rules this run evaluates, each with its model. A `diff` rule that a run without
/// `--diff-base` leaves out needs none.
#[cfg(feature = "semantic")]
pub(crate) fn active_rules<'a>(
    policy: &'a CompiledPolicy,
    execution: &'a ExecutionFlags,
    has_diff_base: bool,
) -> Result<Vec<ActiveRule<'a>>, CheckError> {
    let mut rules = Vec::new();
    for custom in &policy.custom_rules {
        let CustomRule::Semantic(rule) = custom else {
            continue;
        };
        if semantic_execution(rule, true, has_diff_base) == Execution::Runs {
            let model = require_model("--semantic", policy, execution, rule)?;
            rules.extend(ActiveRule::new(custom, model));
        }
    }
    Ok(rules)
}

/// Model that judges the items of `rule`, or a usage error that names `needed_by`.
#[cfg(feature = "semantic")]
fn require_model<'a>(
    needed_by: &str,
    policy: &'a CompiledPolicy,
    execution: &'a ExecutionFlags,
    rule: &'a SemanticRule,
) -> Result<&'a ModelId, CheckError> {
    let model = execution.model_for(rule, &policy.semantic);
    model.ok_or_else(|| {
        CheckError(CheckFailure::Usage(format!(
            "`{needed_by}` needs `--model ID`, or a `model` in `[settings.semantic]` or in the \
             rule `{}`; `doclint models` lists the decision models",
            rule.header.id
        )))
    })
}

/// Rejects the flags that only a build with Tier 3 has; no value is echoed.
#[cfg(not(feature = "semantic"))]
fn reject_tier3_flags(flags: &Tier3Flags) -> Result<(), CheckError> {
    let asked = flags.semantic == Some(true);
    if asked || flags.model.is_some() || flags.max_cost.is_some() || flags.endpoint.is_some() {
        return Err(CheckError(CheckFailure::Usage(
            crate::unavailable::SEMANTIC_UNAVAILABLE.to_owned(),
        )));
    }
    Ok(())
}

/// Refuses a lint whose config asks for semantic rules that this build cannot run.
#[cfg(not(feature = "semantic"))]
fn refuse_enabled_semantic(
    options: &CheckOptions,
    policy: &CompiledPolicy,
) -> Result<(), CheckError> {
    let lints = matches!(options.mode, CheckMode::Lint { .. });
    if lints && semantic_requested(&options.tier3, policy) {
        return Err(CheckError(CheckFailure::Usage(format!(
            "the config sets `enabled = true` in `[settings.semantic]`. {} Or pass \
             `--no-semantic` to check without the semantic rules.",
            crate::unavailable::SEMANTIC_UNAVAILABLE
        ))));
    }
    Ok(())
}

/// Rejects a scope for a mode that judges the whole tree.
fn require_whole_tree(options: &CheckOptions) -> Result<(), CheckError> {
    if options.mode != CheckMode::UnusedConfig {
        return Ok(());
    }
    let flag = if !options.files.is_empty() {
        "--file"
    } else if options.diff_base.is_some() {
        "--diff-base"
    } else {
        return Ok(());
    };
    Err(CheckError(CheckFailure::Usage(format!(
        "`{flag}` cannot be combined with `--unused-config`: an entry is unused only when \
         it has no effect on the whole tree"
    ))))
}

/// Rejects a file given as `ROOT`, naming the flags of the command that take one.
fn require_directory(root: &Path, flags: &str) -> Result<(), CheckError> {
    if root.is_file() {
        return Err(CheckError(CheckFailure::Usage(format!(
            "ROOT `{}` is a file; pass the directory to lint as ROOT and the file with \
             {flags}, relative to it",
            root.display()
        ))));
    }
    Ok(())
}

/// Runs `doclint check`.
///
/// The policy is loaded once, before anything is selected, parsed, or sent.
/// `--file`, include/ignore, and `--diff-base` scoping all belong to
/// `Selection::select`. The Git comparisons and the file reads are separate
/// observations of a live work tree, not one snapshot.
///
/// A lint that finds defects is still `Ok`: the report and the verdict's exit status
/// are the result, and so is a Tier 3 run that stopped incomplete. `Err` means the run
/// could not start or finish, or that neither `--file` nor `--diff-base` was given and no
/// document was selected.
pub fn run(options: &CheckOptions) -> Result<CheckOutput, CheckError> {
    let root = options.root.as_path();
    #[cfg(feature = "semantic")]
    let execution = {
        let flags = &options.tier3;
        let (max_cost, endpoint) = (flags.max_cost.as_deref(), flags.endpoint.as_deref());
        ExecutionFlags::parse(flags.model.as_deref(), max_cost, endpoint)?
    };
    #[cfg(not(feature = "semantic"))]
    reject_tier3_flags(&options.tier3)?;
    require_whole_tree(options)?;
    require_directory(root, "`--file PATH`")?;
    let policy = CompiledPolicy::load(root, options.config.as_deref())?;
    #[cfg(feature = "semantic")]
    let plan = tier3_plan(options, &execution, &policy)?;
    #[cfg(not(feature = "semantic"))]
    refuse_enabled_semantic(options, &policy)?;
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
        CheckMode::ListFiles => return Ok(success(list_files(&selection.targets, json)?)),
        CheckMode::Explain { list_files } => {
            let gate = SemanticGate::of(&options.tier3, &policy);
            let explanation = Explanation::new(&policy, &selection, *list_files, gate);
            return Ok(success(if json {
                to_json(&explanation)?
            } else {
                explanation.to_text()
            }));
        }
        CheckMode::UnusedConfig => {
            selection.require_targets_on_disk(root, &policy)?;
            let unused = UnusedConfig::find(root, &policy, selection);
            return Ok(CheckOutput {
                stdout: if json {
                    to_json(&unused)?
                } else {
                    unused.to_text()
                },
                exit: unused.verdict().to_exit_code(false),
            });
        }
        CheckMode::Lint {
            summary,
            deny_warnings,
        } => (*summary, *deny_warnings),
    };

    // A scoped run may have nothing to do; a run of the whole tree never should.
    let whole_tree = options.files.is_empty() && diff_base.is_none();
    if whole_tree {
        selection.require_targets_on_disk(root, &policy)?;
    }

    // OpenRouter credentials are read only by a Tier 3 run targeting OpenRouter.
    #[cfg(feature = "semantic")]
    let tier3 = plan.map(|plan| Tier3 {
        client: DecisionClient::for_endpoint(&plan.setup.endpoint),
        setup: plan.setup,
        rules: plan.rules,
        diff_base,
    });
    let runs_semantic = semantic_requested(&options.tier3, &policy);
    let skipped_semantic_rules = skipped_semantic_rules(&policy, &selection, runs_semantic);
    let collected = Collected {
        skipped_semantic_rules,
        ..collect_findings(
            root,
            &policy,
            selection,
            #[cfg(feature = "semantic")]
            tier3.as_ref(),
        )?
    };

    let report = collected.into_report();
    Ok(CheckOutput {
        stdout: if json {
            report.to_json(summary)? + "\n"
        } else {
            report.to_text(summary)
        },
        exit: report.verdict().to_exit_code(deny_warnings),
    })
}

/// `--list-files`: one target per line, or a JSON array.
fn list_files(targets: &[RepoPath], json: bool) -> Result<String, serde_json::Error> {
    if json {
        return to_json(&targets);
    }
    let lines = targets.iter();
    Ok(lines.fold(String::new(), |out, path| out + path.as_str() + "\n"))
}

#[cfg(feature = "semantic")]
/// Runs `doclint lint-rubric`: decides the items of one semantic rule for labeled cases
/// and reports whether each label was observed.
///
/// The rule, every case, and the flags are validated before the cache is opened or
/// anything is sent. Only the named rule runs; no other rule is evaluated and no finding
/// is reported. A calibration that finishes is `Ok` whether or not the labels match.
pub fn run_rubric(options: &RubricOptions) -> Result<CheckOutput, CheckError> {
    let root = options.root.as_path();
    let (max_cost, endpoint) = (options.max_cost.as_deref(), options.endpoint.as_deref());
    let execution = ExecutionFlags::parse(options.model.as_deref(), max_cost, endpoint)?;
    let rounds = rubric::rounds(options.repeat)?;
    require_directory(root, "`--pass PATH` or `--fail PATH`")?;
    let policy = CompiledPolicy::load(root, options.config.as_deref())?;
    let (custom, rule) = rubric::find_rule(&policy, &options.rule)?;
    let calibration = Calibration {
        root,
        policy: &policy,
        custom,
        rule,
        model: require_model("lint-rubric", &policy, &execution, rule)?,
        setup: execution.setup(&policy.semantic),
        rounds,
        format: options.format,
    };
    match &options.cases {
        RubricCases::Documents {
            pass,
            fail,
            diff_base,
        } => calibration.documents(rubric::labels(pass, fail)?, diff_base.as_deref()),
        RubricCases::File(path) => calibration.file(path),
    }
}

/// One `lint-rubric` run after its flags, config, and rule were accepted.
#[cfg(feature = "semantic")]
struct Calibration<'a> {
    root: &'a Path,
    policy: &'a CompiledPolicy,
    custom: &'a CustomRule,
    /// The semantic rule inside `custom`.
    rule: &'a SemanticRule,
    model: &'a ModelId,
    setup: SemanticSetup,
    rounds: Rounds,
    format: OutputFormat,
}

#[cfg(feature = "semantic")]
impl Calibration<'_> {
    /// Judges labeled documents of the lint root.
    fn documents(
        &self,
        mut cases: rubric::Cases,
        diff_base: Option<&str>,
    ) -> Result<CheckOutput, CheckError> {
        let (root, policy) = (self.root, self.policy);
        rubric::check_diff_base(self.rule, diff_base)?;
        let mut problems = rubric::Problems::new();
        let unusable = |problems: rubric::Problems| {
            CheckError::from(RubricError::unusable(
                None,
                problems.into_values().collect(),
            ))
        };

        let mut selection = loop {
            let files: Vec<String> = cases.keys().map(ToString::to_string).collect();
            let request = SelectionRequest {
                files: &files,
                diff_base,
            };
            match Selection::select(root, policy, request) {
                // `Selection` stops at the first missing file, so the others are selected
                // again without it.
                Err(WorkspaceError::MissingFile { path }) if cases.remove(&path).is_some() => {
                    problems.insert(path.clone(), CaseError::NotATarget(path));
                    // An empty list of files would select the whole tree.
                    if cases.is_empty() {
                        return Err(unusable(problems));
                    }
                }
                selection => break selection?,
            }
        };
        rubric::check_targets(policy, &selection, self.custom, &mut cases, &mut problems);
        if cases.is_empty() {
            return Err(unusable(problems));
        }
        let index = PathIndex::new(
            root,
            std::mem::take(&mut selection.inventory),
            std::mem::take(&mut selection.unresolved),
        );
        let mut docs = LoadedDocs::load(&selection, &index, policy)?;
        let rules = ActiveRule::new(self.custom, self.model)
            .into_iter()
            .collect();
        let context = Context::load(
            root, policy, &selection, &index, &mut docs, rules, diff_base,
        )?;
        let items = context.items();
        let groups = rubric::groups(self.rule, &cases, &items, &mut problems);
        if !problems.is_empty() {
            return Err(unusable(problems));
        }
        self.finish(&items, &groups)
    }

    /// Judges the cases of the case file at `path`.
    fn file(&self, path: &Path) -> Result<CheckOutput, CheckError> {
        let mode = self.rule.context.mode();
        cases::check_mode(mode)?;
        let labeled = cases::load(path, mode)?;
        let assembled =
            cases::assemble(self.root, self.policy, &labeled).map_err(WorkspaceError::from)?;
        cases::check_inputs(path, &labeled, &assembled)?;
        let (items, groups) = cases::items(self.rule, self.model, &labeled, &assembled);
        self.finish(&items, &groups)
    }

    /// Decides `items` and reports what they say about `groups`.
    fn finish(&self, items: &[Item<'_>], groups: &[Group]) -> Result<CheckOutput, CheckError> {
        confine::require_own_cache(self.root)?;
        let client = DecisionClient::for_endpoint(&self.setup.endpoint);
        let run = semantic::execute(self.root, &self.setup, &client, items, self.rounds);
        let compared = rubric::compare(groups, items.len(), self.rounds, &run.scores);
        let id = RuleId::Custom(self.rule.header.id.clone());
        let repeat = match self.rounds {
            Rounds::Once => None,
            Rounds::Repeated(times) => Some(times),
        };
        let report = RubricReport::new(id, repeat, compared, run.report);
        Ok(CheckOutput {
            stdout: match self.format {
                OutputFormat::Json => report.to_json()? + "\n",
                OutputFormat::Text => report.to_text(),
            },
            exit: report.verdict().to_exit_code(false),
        })
    }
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
pub struct ModelsError(ModelsFailure);

#[cfg(feature = "semantic")]
#[derive(Debug)]
enum ModelsFailure {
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
        match &self.0 {
            ModelsFailure::Config(source) => source.fmt(f),
            ModelsFailure::Origin(source) => write!(f, "invalid `{MODELS_ORIGIN_ENV}`: {source}"),
            ModelsFailure::Catalog(source) => source.fmt(f),
            ModelsFailure::Json(source) => write!(f, "cannot render JSON output: {source}"),
        }
    }
}

#[cfg(feature = "semantic")]
impl Error for ModelsError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match &self.0 {
            ModelsFailure::Config(source) => Some(source),
            ModelsFailure::Origin(source) => Some(source),
            ModelsFailure::Catalog(source) => Some(source),
            ModelsFailure::Json(source) => Some(source),
        }
    }
}

#[cfg(feature = "semantic")]
/// Runs `doclint models`: lists the pay-as-you-go decision models of the catalog.
///
/// The config is validated before any network access. The one request is a public
/// `GET` without credentials; no document is read and no cache is created.
pub fn run_models(options: &ModelsOptions) -> Result<String, ModelsError> {
    CompiledPolicy::load(&options.root, options.config.as_deref())
        .map_err(|err| ModelsError(ModelsFailure::Config(err)))?;
    let endpoint = match &options.origin {
        Some(origin) => Endpoint::parse_loopback(origin)
            .map_err(|err| ModelsError(ModelsFailure::Origin(err)))?,
        None => Endpoint::openrouter(),
    };
    let catalog = DecisionClient::catalog(&endpoint)
        .map_err(|err| ModelsError(ModelsFailure::Catalog(err)))?;
    match options.format {
        OutputFormat::Text => Ok(catalog.to_text()),
        OutputFormat::Json => catalog
            .to_json()
            .map_err(|err| ModelsError(ModelsFailure::Json(err))),
    }
}

#[cfg(feature = "semantic")]
/// Redacted failure from an authentication command.
#[derive(Debug)]
pub struct AuthError(semantic::AuthError);

#[cfg(feature = "semantic")]
impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[cfg(feature = "semantic")]
impl Error for AuthError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.0.source()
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
    semantic::auth::login(options, output).map_err(AuthError)
}

#[cfg(feature = "semantic")]
/// Runs `doclint auth status`: reports OpenRouter authentication state and credential
/// source without ever exposing the API key.
pub fn run_auth_status(options: AuthStatusOptions) -> Result<String, AuthError> {
    let status = semantic::auth::status().map_err(AuthError)?;
    match options.format {
        OutputFormat::Text => Ok(status.to_text()),
        OutputFormat::Json => status
            .to_json()
            .map_err(|err| AuthError(semantic::AuthError::Json(err))),
    }
}

#[cfg(feature = "semantic")]
/// Runs `doclint auth logout`: removes locally stored OpenRouter credentials idempotently.
pub fn run_auth_logout() -> Result<String, AuthError> {
    semantic::auth::logout().map_err(AuthError)
}

#[cfg(feature = "semantic")]
/// What a lint needs to evaluate the semantic rules as well.
pub(crate) struct Tier3<'a> {
    pub(crate) setup: SemanticSetup,
    /// The semantic rules this run evaluates.
    pub(crate) rules: Vec<ActiveRule<'a>>,
    pub(crate) client: DecisionClient,
    pub(crate) diff_base: Option<&'a str>,
}

/// Indexes, parses, and checks the targets of `selection` with every built-in and
/// deterministic custom rule and, when `tier3` is given, with the semantic rules this
/// run executes. Returns the findings in report order beside the Tier 3 report.
///
/// One index and one parse of the targets serve both. Only the documents a rule reads are
/// loaded beside the targets, and only the targets receive findings, except that a registry
/// rule reports on every index `selection` selected for it either way, and a link-following
/// semantic rule on the unchanged documents it added. The semantic rules run last, so nothing
/// is sent when a deterministic rule cannot be evaluated or a document to send lies outside
/// the lint root; a run that stops incomplete keeps
/// the findings of the items it finished.
pub(crate) fn collect_findings(
    root: &Path,
    policy: &CompiledPolicy,
    mut selection: Selection,
    #[cfg(feature = "semantic")] tier3: Option<&Tier3<'_>>,
) -> Result<Collected, CheckError> {
    let index = PathIndex::new(
        root,
        std::mem::take(&mut selection.inventory),
        std::mem::take(&mut selection.unresolved),
    );
    let base = base_texts(root, policy, &selection)?;
    let checked = deterministic(policy, &selection, &index, base.as_ref())?;
    #[cfg(feature = "semantic")]
    let (mut docs, mut findings) = (checked.docs, checked.findings);
    #[cfg(not(feature = "semantic"))]
    let findings = checked.findings;

    #[cfg(feature = "semantic")]
    let semantic = match tier3 {
        Some(tier3) => {
            let context = Context::load(
                root,
                policy,
                &selection,
                &index,
                &mut docs,
                tier3.rules.clone(),
                tier3.diff_base,
            )?;
            let items = context.items();
            confine::require_documents_inside(root, &items)?;
            confine::require_own_cache(root)?;
            let run = semantic::execute(root, &tier3.setup, &tier3.client, &items, Rounds::Once);
            let defective = items
                .iter()
                .zip(&run.scores)
                .filter(|(_, score)| score.is_defect());
            findings.extend(defective.map(|(item, &score)| item.finding(score)));
            Some(run.report)
        }
        None => None,
    };

    Ok(Collected {
        files: selection.targets.len(),
        findings,
        excused: checked.excused,
        skipped_links: checked.skipped_links,
        exempted_paths: checked.exempted_paths,
        // Only `run` knows whether the caller opted in.
        skipped_semantic_rules: 0,
        #[cfg(feature = "semantic")]
        semantic,
    }
    .sorted())
}

/// Earlier texts of the changed documents, or `None` when no target has a rule limited to
/// new text or there is no diff base.
fn base_texts(
    root: &Path,
    policy: &CompiledPolicy,
    selection: &Selection,
) -> Result<Option<BaseTexts>, WorkspaceError> {
    let rules = policy.custom_rules.iter();
    let mut rules = rules.filter(|rule| rule.checks_only_new_text());
    let is_needed = rules.any(|rule| !selection.documents_of(policy, rule).is_empty());
    let Some(blobs) = selection.diff.base_blobs().filter(|_| is_needed) else {
        return Ok(None);
    };
    let changed = selection.changed_documents.iter();
    let (paths, ids): (Vec<_>, Vec<_>) = changed
        .filter_map(|path| Some((path.clone(), blobs.get(path)?.as_str())))
        .unzip();
    let texts = GitContext::require(root)?.read_blobs(ids)?;
    Ok(Some(paths.into_iter().zip(texts).collect()))
}

/// How one run treats a rule, as opposed to how the config enables it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Execution {
    /// The rule is evaluated on the counted files.
    Runs,
    /// `FRZ001`, semantic `diff` rules, and pattern rules limited to new text have no
    /// change evidence to judge without `--diff-base`.
    NeedsDiffBase,
    /// A `[[rules.semantic]]` rule is matched against files but not evaluated while Tier 3
    /// is off.
    NotExecuted,
    /// A semantic `diff` rule in a run with neither Tier 3 nor `--diff-base`. JSON
    /// names only the first gate.
    #[serde(rename = "not_executed")]
    NotExecutedNorDiffBase,
}

/// How a run treats the semantic `rule`: the one invocation gate that `--explain`
/// describes and a Tier 3 run executes. `opted_in` is [`semantic_requested`].
fn semantic_execution(rule: &SemanticRule, opted_in: bool, has_diff_base: bool) -> Execution {
    let lacks_diff_base = rule.context.mode() == SemanticMode::Diff && !has_diff_base;
    match (opted_in, lacks_diff_base) {
        (true, false) => Execution::Runs,
        (true, true) => Execution::NeedsDiffBase,
        (false, false) => Execution::NotExecuted,
        (false, true) => Execution::NotExecutedNorDiffBase,
    }
}

/// How many semantic rules a run left out only because Tier 3 was off, although they apply
/// to at least one selected document; none when it was on.
///
/// Counts rules, not requests, from the selection alone: a pair rule may still find no pair.
fn skipped_semantic_rules(policy: &CompiledPolicy, selection: &Selection, opted_in: bool) -> usize {
    if opted_in {
        return 0;
    }
    let has_diff = selection.diff != DiffScope::NotRequested;
    let is_skipped = |rule: &&CustomRule| {
        matches!(rule, CustomRule::Semantic(semantic)
            if semantic_execution(semantic, true, has_diff) == Execution::Runs)
            && !selection.documents_of(policy, rule).is_empty()
    };
    policy.custom_rules.iter().filter(is_skipped).count()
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
    /// changed frozen paths; for a registry rule, the indexes this run evaluates it on;
    /// for a semantic rule that follows links, also the unchanged documents it reads.
    files: usize,
    /// Whether the rule has `ignore_paths`, whose effect only a check can count.
    #[serde(skip)]
    exempts_paths: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    paths: Option<Vec<&'a RepoPath>>,
}

/// Whether a run evaluates the semantic rules, as `--explain` words it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SemanticGate {
    On,
    /// Neither a flag nor the config turns them on.
    NotRequested,
    /// `--no-semantic` turns them off.
    TurnedOff,
    /// The config turns them on, but this build has no Tier 3.
    #[cfg(not(feature = "semantic"))]
    Unavailable,
}

impl SemanticGate {
    fn of(flags: &Tier3Flags, policy: &CompiledPolicy) -> Self {
        match (semantic_requested(flags, policy), flags.semantic) {
            #[cfg(feature = "semantic")]
            (true, _) => Self::On,
            #[cfg(not(feature = "semantic"))]
            (true, _) => Self::Unavailable,
            (false, Some(_)) => Self::TurnedOff,
            (false, None) => Self::NotRequested,
        }
    }

    /// Why a semantic rule did not run, for a row whose execution says so.
    const fn reason(self) -> &'static str {
        match self {
            Self::On | Self::NotRequested => "without --semantic",
            Self::TurnedOff => "with --no-semantic",
            #[cfg(not(feature = "semantic"))]
            Self::Unavailable => "by a build without Tier 3",
        }
    }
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
    #[serde(skip)]
    semantic: SemanticGate,
}

impl<'a> Explanation<'a> {
    /// The files counted for a semantic rule are the eligible source documents, not the requests a run would send.
    fn new(
        policy: &'a CompiledPolicy,
        selection: &'a Selection,
        list_files: bool,
        semantic: SemanticGate,
    ) -> Self {
        let targets = &selection.targets;
        // A count, and the counted paths themselves under `--list-files`.
        let counted = |paths: Vec<&'a RepoPath>| (paths.len(), list_files.then_some(paths));

        let declared = policy.kinds.iter().map(|kind| (Some(kind), kind.scope));
        let kinds = declared
            .chain([(None, DocScope::Live)])
            .map(|(kind, scope)| {
                let name = kind.map(|kind| kind.name.as_str());
                let (files, paths) = counted(policy.documents_of_kind(kind, targets).collect());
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
            // `FRZ001` judges changed frozen paths, deleted ones included, not targets.
            let subjects = if frozen {
                &selection.frozen_changed
            } else {
                targets
            };
            let (files, paths) = counted(match (info.id.as_builtin(), custom) {
                (Some(rule), _) => {
                    let applies = |path: &&RepoPath| policy.for_doc(path).builtin_applies(rule);
                    subjects.iter().filter(applies).collect()
                }
                (None, Some(rule)) => selection.documents_of(policy, rule),
                (None, None) => Vec::new(),
            });
            let execution = match custom {
                Some(CustomRule::Semantic(rule)) => {
                    semantic_execution(rule, semantic == SemanticGate::On, has_diff)
                }
                _ if has_diff => Execution::Runs,
                Some(rule) if rule.checks_only_new_text() => Execution::NeedsDiffBase,
                None if frozen => Execution::NeedsDiffBase,
                _ => Execution::Runs,
            };
            RuleRow {
                info,
                execution,
                files,
                exempts_paths: matches!(custom, Some(CustomRule::PathRefs(rule))
                    if !rule.ignore_paths.patterns().is_empty()),
                paths,
            }
        });

        Self {
            targets: targets.len(),
            changed: match &selection.diff {
                DiffScope::NotRequested => None,
                DiffScope::Changed(changed) => Some(changed.paths.len()),
            },
            kinds: kinds.collect(),
            rules: rules.collect(),
            semantic,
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
                    let reason = self.semantic.reason();
                    format!("matches {} {subject}; not run {reason}", row.files)
                }
                (Execution::NotExecutedNorDiffBase, _) => {
                    let reason = match self.semantic {
                        SemanticGate::NotRequested => "without --semantic and --diff-base",
                        other => other.reason(),
                    };
                    format!("matches {} {subject}; not run {reason}", row.files)
                }
            };
            let id = row.info.id.as_str();
            let hint = if row.exempts_paths {
                "; a check counts what `ignore_paths` hides"
            } else {
                ""
            };
            let _ = writeln!(
                out,
                "  {id:<id_width$}  {state:<state_width$}  {execution}{hint}"
            );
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
        assert_ne!(crate::VERSION, "");
    }

    #[test]
    fn rules_text_aligns_one_row_per_rule() {
        let policy = crate::config::compile_for_test(
            "[[rules.pattern]]\nid = 'no-todo-markers'\npattern = \"TODO\\nitem\"",
        )
        .expect("compile");
        let text = render_rules(&policy);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), crate::rules::BUILTIN_RULES.len() + 1);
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
