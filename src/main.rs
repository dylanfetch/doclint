use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use doclint::CONFIG_FILE_NAME;
#[cfg(not(feature = "semantic"))]
mod unavailable;
#[cfg(feature = "semantic")]
use doclint::{AuthLoginOptions, AuthStatusOptions, ModelsOptions, RubricCases, RubricOptions};
use doclint::{CheckMode, CheckOptions, OutputFormat, SchemaView, Tier3Flags, init, schema};

/// Fast, agent-first Markdown linter and typechecker.
#[derive(Debug, Parser)]
#[command(
    name = "doclint",
    version = env!("DOCLINT_BUILD_VERSION"),
    arg_required_else_help = true
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Describe `doclint.toml`: an overview, one section, or every section with `--all`.
    Schema {
        /// Section to describe, such as `settings` or `rules.pattern`.
        section: Option<String>,
        /// Print every section with its keys and example.
        #[arg(long, conflicts_with = "section")]
        all: bool,
        /// Output format; `json` prints JSON Schema.
        #[arg(long, value_enum, default_value_t = Format::Text)]
        format: Format,
    },
    /// List built-in and custom rules with their effective state under the config.
    Rules {
        #[command(flatten)]
        config: ConfigArgs,
        /// Output format.
        #[arg(long, value_enum, default_value_t = Format::Text)]
        format: Format,
    },
    /// Write a starter `doclint.toml`; never overwrites an existing file.
    Init {
        /// Where to create the config.
        #[arg(long, value_name = "PATH", default_value = CONFIG_FILE_NAME)]
        path: PathBuf,
    },
    /// Lint the Markdown documents below ROOT with the active built-in and custom rules.
    Check(Box<CheckArgs>),
    #[cfg(feature = "semantic")]
    /// Calibrate one semantic rule: check that its criteria decide labeled cases as labeled.
    LintRubric(Box<RubricArgs>),
    #[cfg(feature = "semantic")]
    /// List the pay-as-you-go decision models of the catalog with context length and prices.
    Models {
        #[command(flatten)]
        config: ConfigArgs,
        /// Output format.
        #[arg(long, value_enum, default_value_t = Format::Text)]
        format: Format,
    },
    #[cfg(feature = "semantic")]
    /// Authenticate with OpenRouter for Tier 3 semantic checks.
    Auth {
        #[command(subcommand)]
        action: AuthCommand,
    },
    #[cfg(not(feature = "semantic"))]
    #[command(hide = true, disable_help_flag = true, disable_help_subcommand = true)]
    LintRubric(UnavailableArgs),
    #[cfg(not(feature = "semantic"))]
    #[command(hide = true, disable_help_flag = true, disable_help_subcommand = true)]
    Models(UnavailableArgs),
    #[cfg(not(feature = "semantic"))]
    #[command(hide = true, disable_help_flag = true, disable_help_subcommand = true)]
    Auth(UnavailableArgs),
}

// Discard the whole invocation without interpreting or printing any values.
#[cfg(not(feature = "semantic"))]
#[derive(Debug, clap::Args)]
struct UnavailableArgs {
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, hide = true)]
    _args: Vec<OsString>,
}

#[cfg(feature = "semantic")]
#[derive(Debug, Subcommand)]
enum AuthCommand {
    /// Authenticate with OpenRouter via browser OAuth PKCE and store the API key locally.
    Login {
        /// Print the authorization URL without attempting to open a browser.
        #[arg(long)]
        no_browser: bool,
    },
    /// Show whether OpenRouter authentication is configured and which source is active.
    Status {
        /// Output format.
        #[arg(long, value_enum, default_value_t = Format::Text)]
        format: Format,
    },
    /// Remove locally stored OpenRouter credentials.
    Logout,
}

/// `--config`, shared by every command that reads `doclint.toml`.
#[derive(Debug, clap::Args)]
struct ConfigArgs {
    /// Config file to read instead of `<ROOT>/doclint.toml` (ROOT is `.` for a command
    /// without a ROOT argument); a relative PATH starts at the working directory.
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
}

/// Flags that only shape a lint report, so they contradict the flags of [`InspectArgs`].
const REPORT_FLAGS: [&str; 2] = ["summary", "deny_warnings"];

#[derive(Debug, clap::Args)]
struct CheckArgs {
    /// Lint root holding the documents and `doclint.toml`.
    #[arg(default_value = ".")]
    root: PathBuf,
    #[command(flatten)]
    config: ConfigArgs,
    /// Output format.
    #[arg(long, value_enum, default_value_t = Format::Text)]
    format: Format,
    /// Lint only files changed since the merge base with this revision. A registry rule
    /// also checks an unchanged index when a file or directory it must list changed, and a
    /// `linked_pair` or `claim_citation` rule an unchanged file that links to a changed one.
    #[arg(long, value_name = "REV")]
    diff_base: Option<String>,
    /// Lint only this file, relative to ROOT; repeatable.
    #[arg(long = "file", value_name = "PATH")]
    files: Vec<String>,
    #[command(flatten)]
    report: ReportArgs,
    #[command(flatten)]
    inspect: InspectArgs,
    /// Also run the `[[rules.semantic]]` rules with a decision model.
    #[arg(long, hide = !cfg!(feature = "semantic"))]
    semantic: bool,
    /// Do not run the `[[rules.semantic]]` rules, even when the config enables them.
    #[arg(long, conflicts_with_all = ["semantic", "model", "max_cost", "endpoint"])]
    no_semantic: bool,
    #[command(flatten)]
    execution: ExecutionArgs,
}

/// Flags that let a Tier 3 run send requests and spend money.
///
/// They stay raw strings: the library validates them, so a rejected value, which for an
/// endpoint may embed credentials, is never echoed by the argument parser.
#[derive(Debug, clap::Args)]
struct ExecutionArgs {
    /// Decision model ID, as listed by `doclint models`; overrides the config.
    #[arg(long, value_name = "ID", hide = !cfg!(feature = "semantic"))]
    model: Option<String>,
    /// Hard spending cap of this run in USD; overrides the config [default: 0, which only
    /// free models and cache replays fit].
    #[arg(long, value_name = "USD", hide = !cfg!(feature = "semantic"))]
    max_cost: Option<String>,
    /// Loopback decision server to use instead of OpenRouter, such as `http://127.0.0.1:8080`.
    #[arg(long, value_name = "ORIGIN", hide = !cfg!(feature = "semantic"))]
    endpoint: Option<String>,
}

/// Long help of `lint-rubric --cases`: the one place besides the README that shows the format.
#[cfg(feature = "semantic")]
const CASES_HELP: &str = r#"TOML file with labeled cases for a `diff` or `linked_pair` rule, instead of documents; a relative PATH starts at the working directory.

Every key is required. A case of a `diff` rule:

  [[cases]]
  name = "names a retired command"   # unique, on one line
  expect = "fail"                    # or "pass"
  path = "docs/cli.md"               # shown to the model, never read
  old = '''
  Run `tool sync` to update.
  '''
  new = '''
  Run `tool sync` to update. `tool pull` is gone.
  '''

An empty `old` is a new file, an empty `new` a deleted one. A case of a `linked_pair` rule has two documents instead of `path`, `old`, and `new`:

  [[cases]]
  name = "timeouts differ"
  expect = "fail"
  source = { path = "guide.md", text = "See the [spec](spec.md). Time out after 30 s." }
  linked = { path = "spec.md", text = "Requests time out after 60 s." }"#;

#[cfg(feature = "semantic")]
#[derive(Debug, clap::Args)]
struct RubricArgs {
    /// Lint root holding the documents and `doclint.toml`.
    #[arg(default_value = ".")]
    root: PathBuf,
    #[command(flatten)]
    config: ConfigArgs,
    /// ID of the `[[rules.semantic]]` rule to calibrate.
    #[arg(long, value_name = "ID")]
    rule: String,
    /// Document the rule must judge free of the defect, relative to ROOT; repeatable.
    #[arg(long = "pass", value_name = "PATH", required_unless_present = "cases")]
    pass: Vec<String>,
    /// Document the rule must judge defective, relative to ROOT; repeatable.
    #[arg(long = "fail", value_name = "PATH", required_unless_present = "cases")]
    fail: Vec<String>,
    /// Changed hunks since the merge base with this revision; for a `diff` rule only.
    #[arg(long, value_name = "REV")]
    diff_base: Option<String>,
    /// TOML file with labeled cases for a `diff` or `linked_pair` rule, instead of documents;
    /// a relative PATH starts at the working directory.
    #[arg(
        long,
        value_name = "PATH",
        long_help = CASES_HELP,
        conflicts_with_all = ["pass", "fail", "diff_base"]
    )]
    cases: Option<PathBuf>,
    /// Judge every input N times (2 or more) without the decision cache, to show how far its
    /// score varies; every request is paid for.
    #[arg(long, value_name = "N")]
    repeat: Option<u32>,
    /// Output format.
    #[arg(long, value_enum, default_value_t = Format::Text)]
    format: Format,
    #[command(flatten)]
    execution: ExecutionArgs,
}

/// Flags of a lint report.
#[derive(Debug, clap::Args)]
struct ReportArgs {
    /// Leave out the findings; report the counts, the verdict, and any semantic run.
    #[arg(long)]
    summary: bool,
    /// Exit 1 instead of 2 when warnings are the only findings.
    #[arg(long)]
    deny_warnings: bool,
}

/// Flags that describe a run instead of linting.
#[derive(Debug, clap::Args)]
struct InspectArgs {
    /// Print the files that would be linted, without parsing them. An unchanged file that
    /// `--diff-base` adds for a single rule is not one of them; `--explain` shows it.
    #[arg(long, conflicts_with_all = REPORT_FLAGS)]
    list_files: bool,
    /// Describe the selected files, their kinds, and what every rule runs on.
    #[arg(long, conflicts_with_all = REPORT_FLAGS)]
    explain: bool,
    /// List the config entries that have no effect on this tree instead of its findings;
    /// exits 2 when there are any.
    #[arg(
        long,
        conflicts_with_all = REPORT_FLAGS,
        conflicts_with_all = ["list_files", "explain"]
    )]
    unused_config: bool,
}

impl CheckArgs {
    fn into_options(self) -> CheckOptions {
        let (report, inspect) = (self.report, self.inspect);
        let mode = if inspect.unused_config {
            CheckMode::UnusedConfig
        } else if inspect.explain {
            CheckMode::Explain {
                list_files: inspect.list_files,
            }
        } else if inspect.list_files {
            CheckMode::ListFiles
        } else {
            CheckMode::Lint {
                summary: report.summary,
                deny_warnings: report.deny_warnings,
            }
        };
        CheckOptions {
            root: self.root,
            config: self.config.config,
            files: self.files,
            diff_base: self.diff_base,
            format: self.format.into(),
            mode,
            tier3: Tier3Flags {
                semantic: match (self.semantic, self.no_semantic) {
                    (true, _) => Some(true),
                    (_, true) => Some(false),
                    _ => None,
                },
                model: self.execution.model,
                max_cost: self.execution.max_cost,
                endpoint: self.execution.endpoint,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Format {
    Text,
    Json,
}

impl From<Format> for OutputFormat {
    fn from(format: Format) -> Self {
        match format {
            Format::Text => Self::Text,
            Format::Json => Self::Json,
        }
    }
}

/// Keep unavailable subcommand arguments opaque even when they look like invalid options
/// or `doclint help <unavailable>`.
#[cfg(not(feature = "semantic"))]
fn reduced_args() -> Vec<OsString> {
    let mut args: Vec<_> = std::env::args_os().collect();
    match (
        args.get(1).and_then(|arg| arg.to_str()),
        args.get(2).and_then(|arg| arg.to_str()),
    ) {
        // Clap decodes long option names before considering a trailing positional.
        (Some("lint-rubric" | "models" | "auth"), _) => args.insert(2, "--".into()),
        (Some("help"), Some("lint-rubric" | "models" | "auth")) => {
            args.remove(1);
            args.insert(2, "--".into());
        }
        _ => {}
    }
    args
}

/// Exit status of a command that could not run, which no verdict uses.
const EXIT_FAILED: u8 = 3;

/// Why a command ended without its result.
enum Failure {
    /// The argument parser rejected the invocation.
    Usage(clap::Error),
    /// The command could not run.
    Command(String),
    /// Standard output did not accept the command's output.
    Output(io::Error),
}

fn main() -> ExitCode {
    let json = json_requested(std::env::args_os());
    #[cfg(feature = "semantic")]
    let parsed = Cli::try_parse();
    #[cfg(not(feature = "semantic"))]
    let parsed = Cli::try_parse_from(reduced_args());
    let cli = match parsed {
        Ok(cli) => cli,
        Err(err) if err.use_stderr() => return fail(Failure::Usage(err), json),
        // `--help` and `--version`.
        Err(shown) => {
            return match ignore_closed_pipe(shown.print()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => fail(Failure::Output(err), json),
            };
        }
    };
    match run(cli.command) {
        Ok((output, exit)) => match write_output(&mut io::stdout().lock(), &output) {
            Ok(()) => exit,
            Err(err) => fail(Failure::Output(err), json),
        },
        Err(message) => fail(Failure::Command(message), json),
    }
}

/// Whether the raw arguments ask for JSON, which must be known even when they do not parse:
/// the last `--format` before a `--` decides.
fn json_requested(args: impl Iterator<Item = OsString>) -> bool {
    let args: Vec<_> = args.take_while(|arg| arg != "--").collect();
    let last = args.iter().enumerate().rev().find_map(|(at, arg)| {
        let arg = arg.to_str()?;
        if arg == "--format" {
            Some(args.get(at + 1).is_some_and(|value| value == "json"))
        } else {
            arg.strip_prefix("--format=").map(|value| value == "json")
        }
    });
    last.unwrap_or(false)
}

/// Reports a failure on standard error and, under `--format json`, as one object on
/// standard output, and returns [`EXIT_FAILED`].
fn fail(failure: Failure, json: bool) -> ExitCode {
    // Nothing is left to report to when standard error itself is closed.
    let report = |message: &str| {
        let _ = writeln!(io::stderr().lock(), "doclint: error: {message}");
    };
    let message = match failure {
        Failure::Usage(err) => {
            let _ = err.print();
            Some(err.render().to_string())
        }
        Failure::Command(message) => {
            report(&message);
            Some(message)
        }
        // Standard output is what failed, so it gets no JSON.
        Failure::Output(err) => {
            report(&format!("cannot write the output: {err}"));
            None
        }
    };
    if let Some(message) = message.filter(|_| json) {
        let object = serde_json::json!({ "error": message });
        // Standard error and the exit status still tell when this cannot be written.
        let _ = write_output(&mut io::stdout().lock(), &format!("{object}\n"));
    }
    ExitCode::from(EXIT_FAILED)
}

/// Writes and flushes a finished command's output.
///
/// A reader that closed the pipe early, as in `doclint check | head -n 1`, has what it
/// asked for: the run keeps the exit status it computed. Any other failure is an error.
fn write_output(out: &mut impl Write, output: &str) -> io::Result<()> {
    ignore_closed_pipe(out.write_all(output.as_bytes()).and_then(|()| out.flush()))
}

fn ignore_closed_pipe(written: io::Result<()>) -> io::Result<()> {
    match written {
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

/// Runs `command`, returning its standard output and exit status; only `check` and
/// `lint-rubric` ever succeed with a status other than 0.
fn run(command: Command) -> Result<(String, ExitCode), String> {
    let output = match command {
        Command::Check(args) => {
            let output = doclint::run(&args.into_options()).map_err(|err| err.to_string())?;
            return Ok((output.stdout, output.exit));
        }
        #[cfg(feature = "semantic")]
        Command::LintRubric(args) => {
            let cases = match args.cases {
                Some(path) => RubricCases::File(path),
                None => RubricCases::Documents {
                    pass: args.pass,
                    fail: args.fail,
                    diff_base: args.diff_base,
                },
            };
            let options = RubricOptions {
                root: args.root,
                config: args.config.config,
                rule: args.rule,
                cases,
                repeat: args.repeat,
                model: args.execution.model,
                max_cost: args.execution.max_cost,
                endpoint: args.execution.endpoint,
                format: args.format.into(),
            };
            let output = doclint::run_rubric(&options).map_err(|err| err.to_string())?;
            return Ok((output.stdout, output.exit));
        }
        #[cfg(feature = "semantic")]
        Command::Models { config, format } => {
            let origin = match std::env::var(doclint::MODELS_ORIGIN_ENV) {
                Ok(origin) => Some(origin),
                Err(std::env::VarError::NotPresent) => None,
                Err(std::env::VarError::NotUnicode(_)) => {
                    let name = doclint::MODELS_ORIGIN_ENV;
                    return Err(format!("invalid `{name}`: the value is not UTF-8"));
                }
            };
            let options = ModelsOptions {
                root: PathBuf::from("."),
                config: config.config,
                format: format.into(),
                origin,
            };
            doclint::run_models(&options).map_err(|err| err.to_string())
        }
        #[cfg(feature = "semantic")]
        Command::Auth { action } => match action {
            AuthCommand::Login { no_browser } => {
                let options = AuthLoginOptions { no_browser };
                let mut stdout = io::stdout();
                doclint::run_auth_login(options, &mut stdout).map_err(|err| err.to_string())?;
                return Ok((String::new(), ExitCode::SUCCESS));
            }
            AuthCommand::Status { format } => {
                let options = AuthStatusOptions {
                    format: format.into(),
                };
                doclint::run_auth_status(options).map_err(|err| err.to_string())
            }
            AuthCommand::Logout => doclint::run_auth_logout().map_err(|err| err.to_string()),
        },
        #[cfg(not(feature = "semantic"))]
        Command::LintRubric(_) | Command::Models(_) | Command::Auth(_) => {
            Err(unavailable::SEMANTIC_UNAVAILABLE.to_owned())
        }
        Command::Schema {
            section,
            all,
            format,
        } => {
            let view = match section.as_deref() {
                Some(name) => SchemaView::Section(name),
                None if all => SchemaView::All,
                None => SchemaView::Overview,
            };
            schema(view, format.into()).map_err(|err| err.to_string())
        }
        Command::Rules { config, format } => {
            let root = Path::new(".");
            let config = config.config.as_deref();
            match format {
                Format::Text => doclint::rules_text(root, config),
                Format::Json => doclint::rules_json(root, config).map(|json| json + "\n"),
            }
            .map_err(|err| err.to_string())
        }
        Command::Init { path } => {
            init(&path).map_err(|err| err.to_string())?;
            Ok(format!(
                "Created {}. Run `doclint schema` to see every section.\n",
                path.display()
            ))
        }
    };
    output.map(|output| (output, ExitCode::SUCCESS))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writer whose every write fails with one error kind.
    struct Failing(io::ErrorKind);

    impl Write for Failing {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(self.0.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn only_a_closed_pipe_is_not_an_output_failure() {
        let mut written = Vec::new();
        write_output(&mut written, "report\n").expect("write to a buffer");
        assert_eq!(written, b"report\n");

        let mut closed = Failing(io::ErrorKind::BrokenPipe);
        assert!(write_output(&mut closed, "report\n").is_ok());
        // Nothing was written, so nothing can fail.
        assert!(write_output(&mut Failing(io::ErrorKind::StorageFull), "").is_ok());

        let mut full = Failing(io::ErrorKind::StorageFull);
        let err = write_output(&mut full, "report\n").expect_err("a full disk is an error");
        assert_eq!(err.kind(), io::ErrorKind::StorageFull);
    }
}
