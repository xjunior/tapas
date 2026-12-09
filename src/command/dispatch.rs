//! Runs the subcommand the command line names, and prints what it says.

use std::io::{self, IsTerminal};
use std::process::ExitCode;
use std::time::Instant;

use anyhow::Result;

use super::{
    init_config, load_plan, plan_command, run_command, sanitize_command, validate_command,
};
use crate::cli::{
    Command, DebugLevel, InitArgs, PlanArgs, RunArgs, SanitizeArgs, ValidateArgs, check_explain,
    check_terminal,
};
use crate::output::{Create, Transaction};
use crate::report;
use crate::rewrite::Mode;
use crate::{Options, Output};

/// Runs `command`, which the process started at `started`, and prints what it says, or the error
/// it stopped with. Returns the process's exit code.
pub async fn dispatch(command: Command, started: Instant) -> ExitCode {
    let done = match command {
        Command::Run(args) => run(args, started).await,
        Command::Plan(args) => plan(args).await,
        Command::Validate(args) => validate(args).await,
        Command::Sanitize(args) => sanitize(args, started).await,
        Command::Init(args) => init(args).await,
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // A run has given the terminal back by now, so this is the last thing it prints.
            eprintln!("{}", report::render(&error));
            ExitCode::FAILURE
        }
    }
}

/// Writes the starter config `tapas init` drafts, and says what to do with it.
async fn init(args: InitArgs) -> Result<()> {
    let tables = init_config(&args.source, args.output.as_deref(), args.force).await?;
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
    let prepared = load_plan(
        &shared.configs,
        shared.since,
        shared.disable_foreign_keys,
        shared.source.as_deref(),
        args.pool.connections,
    )
    .await?;
    plan_command(
        prepared,
        shared.source.as_deref(),
        args.explain,
        args.pool.connections,
    )
    .await
}

/// Checks the configs, and the source's schema when there is a source.
async fn validate(args: ValidateArgs) -> Result<()> {
    let shared = &args.shared;
    let prepared = load_plan(
        &shared.configs,
        shared.since,
        shared.disable_foreign_keys,
        shared.source.as_deref(),
        1,
    )
    .await?;
    validate_command(prepared, shared.source.as_deref(), args.strict).await
}

/// Extracts the sample.
async fn run(args: RunArgs, started: Instant) -> Result<()> {
    // Before anything is read or connected to, so a refused run costs nothing.
    check_terminal(args.tui, io::stdout().is_terminal())?;
    let shared = &args.shared;
    let prepared = load_plan(
        &shared.configs,
        shared.since,
        shared.disable_foreign_keys,
        shared.source.as_deref(),
        args.pool.connections,
    )
    .await?;

    let conflict = args.conflict();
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
        on_conflict: conflict,
        transaction: args.transaction,
        create: match (args.force_create, args.create) {
            (true, _) => Create::Replace,
            (false, true) => Create::Missing,
            (false, false) => Create::Never,
        },
        truncate: args.truncate,
    };
    run_command(
        prepared,
        &source,
        args.pool.connections,
        &output,
        options,
        args.tui,
        started,
    )
    .await
}

/// Sanitizes the database in place, or prints or writes the SQL that does.
async fn sanitize(args: SanitizeArgs, started: Instant) -> Result<()> {
    let mode = match (args.output, args.yes) {
        (Some(path), _) => Mode::File(path),
        (None, true) => {
            let Some(secret) = args.secret else {
                unreachable!("clap requires --secret with --yes");
            };
            Mode::Apply { secret }
        }
        (None, false) => Mode::DryRun,
    };
    let sanitized = sanitize_command(
        &args.configs,
        &args.target,
        &mode,
        args.transaction == Transaction::Table,
        args.slice_rows.max(1),
    )
    .await?;
    for table in &sanitized.already_done {
        eprintln!("skipped {table}: a past run already sanitized it");
    }
    let verb = match mode {
        Mode::Apply { .. } => "sanitized",
        Mode::DryRun | Mode::File(_) => "wrote the SQL for",
    };
    eprintln!(
        "{verb} {} tables in {:.2}s",
        sanitized.tables.len(),
        started.elapsed().as_secs_f64()
    );
    Ok(())
}
