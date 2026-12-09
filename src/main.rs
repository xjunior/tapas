//! The `tapas` command line: parses the arguments and hands them to the subcommand.

use std::process::ExitCode;
use std::time::Instant;

use tapas::cli::Cli;

#[tokio::main]
async fn main() -> ExitCode {
    let started = Instant::now();
    tapas::command::dispatch(Cli::from_args().command, started).await
}
