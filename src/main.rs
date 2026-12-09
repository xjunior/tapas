//! The `tapas` command line: parses the arguments and hands them to the subcommand.

use std::process::ExitCode;
use std::time::Instant;

use mimalloc::MiMalloc;
use tapas::cli::Cli;

// musl's malloc, which the static Linux releases would otherwise use, takes one lock for every
// allocation, and spent over 90% of the CPU time on the benchmark.
#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

#[tokio::main]
async fn main() -> ExitCode {
    let started = Instant::now();
    tapas::command::dispatch(Cli::from_args().command, started).await
}
