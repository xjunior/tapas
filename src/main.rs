//! The `tapas` command line: parses the arguments and hands them to the subcommand.

use std::io::{self, IsTerminal};
use std::time::Instant;

use anyhow::Result;
use tapas::{Options, Output};

use crate::cli::{
    Cli, Command, DebugLevel, InitArgs, PlanArgs, RunArgs, ValidateArgs, check_explain,
    check_terminal,
};

mod cli;
mod legacy;

/// Writes the starter config `tapas init` drafts, and says what to do with it.
async fn init(args: InitArgs) -> Result<()> {
    let tables = tapas::init_config(&args.source, args.output.as_deref(), args.force).await?;
    if let Some(path) = &args.output {
        eprintln!(
            "wrote {} ({tables} tables). Review it, then check it with:\n  tapas validate {} \
             --strict --source URL",
            path.display(),
            path.display()
        );
    }
    Ok(())
}

/// Prints the plan and the forecast.
async fn plan(args: PlanArgs) -> Result<()> {
    // Before anything is read or connected to, so a refused plan costs nothing.
    check_explain(args.explain, args.shared.source.as_deref())?;
    let shared = &args.shared;
    let prepared = tapas::prepare(
        &shared.configs,
        shared.since,
        shared.disable_foreign_keys,
        shared.source.as_deref(),
    )
    .await?;
    tapas::plan_command(
        &prepared,
        shared.source.as_deref(),
        args.explain,
        args.pool.connections,
    )
    .await
}

/// Checks the configs, and the source's schema when there is a source.
async fn validate(args: ValidateArgs) -> Result<()> {
    let shared = &args.shared;
    let prepared = tapas::prepare(
        &shared.configs,
        shared.since,
        shared.disable_foreign_keys,
        shared.source.as_deref(),
    )
    .await?;
    tapas::validate_command(&prepared, shared.source.as_deref(), args.strict).await
}

/// Extracts the sample.
async fn run(args: RunArgs, started: Instant) -> Result<()> {
    // Before anything is read or connected to, so a refused run costs nothing.
    check_terminal(args.tui, io::stdout().is_terminal())?;
    let shared = &args.shared;
    let prepared = tapas::prepare(
        &shared.configs,
        shared.since,
        shared.disable_foreign_keys,
        shared.source.as_deref(),
    )
    .await?;

    let Some(source) = args.shared.source else {
        unreachable!("clap requires --source for a run");
    };
    let output = match (args.output, args.target) {
        (Some(path), _) => Output::File(path),
        (None, Some(url)) => Output::Database(url),
        (None, None) => unreachable!("clap requires --output or --target for a run"),
    };
    let options = Options {
        chunk_size: args.chunk_size.max(1),
        batch_rows: args.batch_rows.max(1),
        sanitize_seed: args.sanitize_seed,
        debug: args.shared.debug.is_some(),
        log_queries: args.shared.debug == Some(DebugLevel::Full),
        max_rows: args.max_rows,
        on_conflict: args.on_conflict,
        transaction: args.transaction,
    };
    tapas::run_command(
        prepared.plan,
        &source,
        args.pool.connections,
        &output,
        options,
        args.tui,
        started,
    )
    .await
}

#[tokio::main]
async fn main() -> Result<()> {
    let started = Instant::now();
    let command = match Cli::from_args().command {
        Command::Run(run) => {
            let redirected = legacy::redirect(run)?;
            if let Some(warning) = redirected.warning {
                eprintln!("{warning}");
            }
            redirected.command
        }
        other => other,
    };
    match command {
        Command::Run(args) => run(args, started).await,
        Command::Plan(args) => plan(args).await,
        Command::Validate(args) => validate(args).await,
        Command::Init(args) => init(args).await,
    }
}
