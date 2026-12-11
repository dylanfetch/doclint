#![expect(
    clippy::print_stdout,
    reason = "CLI entrypoint writes user-facing output"
)]

use std::process::ExitCode;

fn main() -> ExitCode {
    println!("doclint {}", doclint::VERSION);
    ExitCode::SUCCESS
}
