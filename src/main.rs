#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "CLI entrypoint writes user-facing output"
)]

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use doclint::config::{CONFIG_FILE_NAME, CompiledPolicy};
use doclint::{init, schema};

/// Fast, agent-first Markdown linter and typechecker.
#[derive(Debug, Parser)]
#[command(name = "doclint", version, arg_required_else_help = true)]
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
        /// Config file to read instead of `./doclint.toml`.
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Format {
    Text,
    Json,
}

fn main() -> ExitCode {
    // Exit code 2 is reserved for "warnings only" verdicts, so usage errors exit 1.
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            let _ = err.print();
            return ExitCode::from(u8::from(err.use_stderr()));
        }
    };
    match run(cli.command) {
        Ok(output) => {
            print!("{output}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("doclint: error: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<String, String> {
    match command {
        Command::Schema { section, format } => match format {
            Format::Text => schema::render_text(section.as_deref()),
            Format::Json => schema::render_json(section.as_deref()),
        }
        .map_err(|err| err.to_string()),
        Command::Rules { config, format } => {
            let policy = CompiledPolicy::load(Path::new("."), config.as_deref())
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
    }
}
