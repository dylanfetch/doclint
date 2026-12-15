#[cfg(not(feature = "semantic"))]
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use doclint::config::{CONFIG_FILE_NAME, CompiledPolicy};
#[cfg(feature = "semantic")]
use doclint::{AuthLoginOptions, AuthStatusOptions, ModelsOptions, RubricOptions};
use doclint::{BaselineAction, CheckMode, CheckOptions, OutputFormat, Tier3Flags, init, schema};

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
    /// Describe `doclint.toml`: every section, or one section's keys with an example.
    Schema {
        /// Section to describe, such as `settings` or `rules.pattern`.
        section: Option<String>,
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
    Check(CheckArgs),
    #[cfg(feature = "semantic")]
    /// Calibrate one semantic rule: check that its criteria decide labeled documents as labeled.
    LintRubric(RubricArgs),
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

/// Flags that only shape a lint report, so they contradict `--list-files` and `--explain`.
const REPORT_FLAGS: [&str; 4] = ["summary", "deny_warnings", "baseline", "write_baseline"];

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
    /// also checks its unchanged index when a file that index must list changed.
    #[arg(long, value_name = "REV")]
    diff_base: Option<String>,
    /// Lint only this file, relative to ROOT; repeatable.
    #[arg(long = "file", value_name = "PATH")]
    files: Vec<String>,
    #[command(flatten)]
    report: ReportArgs,
    #[command(flatten)]
    inspect: InspectArgs,
    /// Also run the `[[rules.semantic]]` rules with a decision model; needs `--model`.
    #[arg(long, hide = !cfg!(feature = "semantic"))]
    semantic: bool,
    #[cfg(feature = "semantic")]
    #[command(flatten)]
    execution: ExecutionArgs,
}

#[cfg(feature = "semantic")]
/// Flags that let a Tier 3 run send requests and spend money.
///
/// They stay raw strings: the library validates them, so a rejected value, which for an
/// endpoint may embed credentials, is never echoed by the argument parser.
#[derive(Debug, clap::Args)]
struct ExecutionArgs {
    /// Decision model ID, as listed by `doclint models`.
    #[arg(long, value_name = "ID")]
    model: Option<String>,
    /// Hard spending cap of this run in USD [default: 0, which only free models and
    /// cache replays fit].
    #[arg(long, value_name = "USD")]
    max_cost: Option<String>,
    /// Loopback decision server to use instead of OpenRouter, such as `http://127.0.0.1:8080`.
    #[arg(long, value_name = "ORIGIN")]
    endpoint: Option<String>,
}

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
    #[arg(long = "pass", value_name = "PATH", required = true)]
    pass: Vec<String>,
    /// Document the rule must judge defective, relative to ROOT; repeatable.
    #[arg(long = "fail", value_name = "PATH", required = true)]
    fail: Vec<String>,
    /// Changed hunks since the merge base with this revision; for a `diff` rule only.
    #[arg(long, value_name = "REV")]
    diff_base: Option<String>,
    /// Output format.
    #[arg(long, value_enum, default_value_t = Format::Text)]
    format: Format,
    #[command(flatten)]
    execution: ExecutionArgs,
}

/// Flags of a lint report.
#[derive(Debug, clap::Args)]
struct ReportArgs {
    /// Report only the counts and the verdict.
    #[arg(long)]
    summary: bool,
    /// Exit 1 instead of 2 when warnings are the only findings.
    #[arg(long)]
    deny_warnings: bool,
    /// Hide the findings this baseline file accepts, instead of the `[settings] baseline`.
    #[arg(long, value_name = "PATH", conflicts_with = "write_baseline")]
    baseline: Option<PathBuf>,
    /// Record every current finding in this baseline file and exit 0.
    #[arg(long, value_name = "PATH")]
    write_baseline: Option<PathBuf>,
}

/// Flags that describe a run instead of linting.
#[derive(Debug, clap::Args)]
struct InspectArgs {
    /// Print the files that would be linted, without parsing them. An index that only a
    /// registry rule checks is not one of them; `--explain` shows it.
    #[arg(long, conflicts_with_all = REPORT_FLAGS)]
    list_files: bool,
    /// Describe the selected files, their kinds, and what every rule runs on.
    #[arg(long, conflicts_with_all = REPORT_FLAGS)]
    explain: bool,
}

impl CheckArgs {
    fn into_options(self) -> CheckOptions {
        let (report, inspect) = (self.report, self.inspect);
        let mode = if inspect.explain {
            CheckMode::Explain {
                list_files: inspect.list_files,
            }
        } else if inspect.list_files {
            CheckMode::ListFiles
        } else {
            CheckMode::Lint {
                summary: report.summary,
                deny_warnings: report.deny_warnings,
                baseline: match (report.baseline, report.write_baseline) {
                    (Some(path), _) => BaselineAction::Read(path),
                    (None, Some(path)) => BaselineAction::Write(path),
                    (None, None) => BaselineAction::None,
                },
            }
        };
        CheckOptions {
            root: self.root,
            config: self.config.config,
            files: self.files,
            diff_base: self.diff_base,
            format: self.format.into(),
            mode,
            #[cfg(feature = "semantic")]
            tier3: Tier3Flags {
                semantic: self.semantic,
                model: self.execution.model,
                max_cost: self.execution.max_cost,
                endpoint: self.execution.endpoint,
            },
            #[cfg(not(feature = "semantic"))]
            tier3: Tier3Flags {
                semantic: self.semantic,
                ..Tier3Flags::default()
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

/// Keep unavailable arguments opaque even when they look like invalid options.
#[cfg(not(feature = "semantic"))]
fn reduced_args() -> Vec<OsString> {
    let mut args: Vec<_> = std::env::args_os().collect();
    match args.get(1).and_then(|arg| arg.to_str()) {
        // Clap decodes long option names before considering a trailing positional.
        Some("lint-rubric" | "models" | "auth") => args.insert(2, "--".into()),
        Some("check") => {
            // Only presence matters to tier3_setup. Never pass rejected values to
            // clap, and leave positional paths after the option terminator alone.
            let mut options = args.iter().skip(2).take_while(|arg| *arg != "--");
            if options.any(|arg| {
                let name = arg.as_encoded_bytes().split(|&byte| byte == b'=').next();
                matches!(
                    name,
                    Some(b"--semantic" | b"--model" | b"--max-cost" | b"--endpoint")
                )
            }) {
                args.truncate(2);
                args.push("--semantic".into());
            }
        }
        _ => {}
    }
    args
}

fn main() -> ExitCode {
    #[cfg(feature = "semantic")]
    let parsed = Cli::try_parse();
    #[cfg(not(feature = "semantic"))]
    let parsed = Cli::try_parse_from(reduced_args());
    // Exit code 2 is reserved for "warnings only" verdicts, so usage errors exit 1.
    let cli = match parsed {
        Ok(cli) => cli,
        Err(err) => {
            let _ = err.print();
            return ExitCode::from(u8::from(err.use_stderr()));
        }
    };
    match run(cli.command) {
        Ok((output, exit)) => match write_output(&mut io::stdout().lock(), &output) {
            Ok(()) => exit,
            Err(err) => fail(&format!("cannot write the output: {err}")),
        },
        Err(message) => fail(&message),
    }
}

/// Reports a command failure on standard error and returns exit status 1.
fn fail(message: &str) -> ExitCode {
    // Nothing is left to report to when standard error itself is closed.
    let _ = writeln!(io::stderr().lock(), "doclint: error: {message}");
    ExitCode::FAILURE
}

/// Writes and flushes a finished command's output.
///
/// A reader that closed the pipe early, as in `doclint check | head -n 1`, has what it
/// asked for: the run keeps the exit status it computed. Any other failure is an error.
fn write_output(out: &mut impl Write, output: &str) -> io::Result<()> {
    match out.write_all(output.as_bytes()).and_then(|()| out.flush()) {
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
            let Some(model) = args.execution.model else {
                return Err(
                    "`lint-rubric` needs `--model ID`; `doclint models` lists the \
                            decision models"
                        .to_owned(),
                );
            };
            let options = RubricOptions {
                root: args.root,
                config: args.config.config,
                rule: args.rule,
                pass: args.pass,
                fail: args.fail,
                model,
                max_cost: args.execution.max_cost,
                endpoint: args.execution.endpoint,
                diff_base: args.diff_base,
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
            Err(doclint::SEMANTIC_UNAVAILABLE.to_owned())
        }
        Command::Schema { section, format } => match format {
            Format::Text => schema::render_text(section.as_deref()),
            Format::Json => schema::render_json(section.as_deref()),
        }
        .map_err(|err| err.to_string()),
        Command::Rules { config, format } => {
            let policy = CompiledPolicy::load(Path::new("."), config.config.as_deref())
                .map_err(|err| err.to_string())?;
            match format {
                Format::Text => Ok(doclint::rules_text(&policy)),
                Format::Json => doclint::rules_json(&policy)
                    .map(|json| json + "\n")
                    .map_err(|err| err.to_string()),
            }
        }
        Command::Init { path } => {
            init::write_starter(&path).map_err(|err| err.to_string())?;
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
