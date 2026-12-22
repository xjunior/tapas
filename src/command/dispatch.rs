//! Runs the subcommand the command line names, and prints what it says.

use std::fmt::Display;
use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;
use std::time::Instant;

use anyhow::{Context, Result};

use super::init::init_config;
use super::plan::{self, plan_command};
use super::prepared::load_plan;
use super::run::run_command;
use super::sanitize::sanitize_command;
use super::validate::validate_command;
use crate::cli::{
    Command, DebugLevel, InitArgs, PlanArgs, RunArgs, SanitizeArgs, ValidateArgs, check_explain,
    check_terminal,
};
use crate::db::Side;
use crate::interrupt::Interrupted;
use crate::report::{self, Values};
use crate::sanitize::in_place::Mode;
use crate::{Options, Output};

/// Runs `command`, which the process started at `started`, and prints what it says, or the error
/// it stopped with. Returns the process's exit code.
pub async fn dispatch(command: Command, started: Instant) -> ExitCode {
    let values = values_shown(&command);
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
            eprintln!("{}", report::render(&error, values));
            exit_code(&error)
        }
    }
}

/// The exit code of a command that failed with `error`: 130 for Ctrl+C, as a shell gives a
/// process the signal stopped, 3 when the source failed, 4 when the target did, and 1 for
/// anything else. clap exits with 2 for a usage error before a command runs.
fn exit_code(error: &anyhow::Error) -> ExitCode {
    if report::has::<Interrupted>(error) {
        return ExitCode::from(130);
    }
    match report::side(error) {
        Some(Side::Source) => ExitCode::from(3),
        Some(Side::Target) => ExitCode::from(4),
        None => ExitCode::FAILURE,
    }
}

/// Whether `command`'s errors show the values the databases quote: only with `--debug`, which
/// `init` doesn't take.
fn values_shown(command: &Command) -> Values {
    let debug = match command {
        Command::Run(RunArgs { shared, .. })
        | Command::Plan(PlanArgs { shared, .. })
        | Command::Validate(ValidateArgs { shared, .. }) => shared.debug.is_some(),
        Command::Sanitize(args) => args.debug,
        Command::Init(_) => false,
    };
    if debug { Values::Shown } else { Values::Hidden }
}

/// Prints the starter config `tapas init` drafts, or says where it went and what to do with it.
async fn init(args: InitArgs) -> Result<()> {
    let drafted = init_config(&args.source, args.output.as_deref(), args.force).await?;
    match &args.output {
        Some(path) => eprintln!(
            "wrote {} ({} tables). Review it, then check it with:\n  tapas validate {} \
             --strict --source URL",
            path.display(),
            drafted.tables,
            path.display()
        ),
        None => print_stdout(&drafted.config)?,
    }
    Ok(())
}

/// Prints the plan and the forecast.
async fn plan(args: PlanArgs) -> Result<()> {
    // Before anything is read or connected to, so a refused plan costs nothing.
    check_explain(args.explain, args.shared.source.as_deref())?;
    plan::check(args.explain, args.shared.source.as_deref())?;
    let shared = &args.shared;
    let prepared = load_plan(
        &shared.configs,
        shared.since,
        shared.disable_foreign_keys,
        shared.source.as_deref(),
        args.pool.connections,
    )
    .await?;
    let planned = plan_command(
        prepared,
        shared.source.as_deref(),
        args.explain,
        args.pool.connections,
    )
    .await;
    match planned {
        Ok(planned) => {
            print_stdout(&planned)?;
            print_warnings(&planned.warnings);
            Ok(())
        }
        Err(unfinished) => {
            // What stopped the plan matters more than a failure to print what it said before.
            let _ = print_stdout(&unfinished.said);
            Err(unfinished.error)
        }
    }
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
    let validated = validate_command(prepared, shared.source.as_deref()).await?;
    print_warnings(&validated.warnings);
    if args.strict {
        validated.check_strict()?;
    }
    print_stdout(&format_args!("{validated}\n"))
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
    let create = args.create();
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
        create,
        truncate: args.truncate,
        ..Options::default()
    };
    let ran = run_command(
        prepared,
        &source,
        args.pool.connections,
        &output,
        options,
        args.tui,
        started,
    )
    .await?;
    eprintln!("{ran}");
    Ok(())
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
        args.transaction,
        args.slice_rows.max(1),
    )
    .await?;
    if let Some(script) = &sanitized.script {
        print_stdout(script)?;
    }
    print_warnings(&sanitized.warnings);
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

/// Writes `text` to stdout. A reader that closed it early, as `tapas plan | head -1` does, has
/// all it wanted, so a broken pipe counts as done.
fn print_stdout(text: &dyn Display) -> Result<()> {
    let mut stdout = io::stdout().lock();
    let written = write!(stdout, "{text}").and_then(|()| stdout.flush());
    match written {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        written => written.context("writing to stdout"),
    }
}

/// Prints each of `warnings` to stderr.
fn print_warnings(warnings: &[String]) {
    for warning in warnings {
        eprintln!("warning: {warning}");
    }
}
