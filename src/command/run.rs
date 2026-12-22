//! Runs a whole extraction: connects to the source, extracts, and writes the output.

use std::collections::BTreeMap;
use std::fmt::{self, Display, Formatter};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

use super::prepared::Prepared;
use super::secrets;
use crate::db::endpoint::dialect_of;
use crate::db::identity::refuse_same_url;
use crate::db::{Dialect, Side, Source};
use crate::extract::{self, Options};
use crate::interrupt::{self, CtrlC, Interrupt, Interrupted, StoppedWaiting};
use crate::output::tables::make_ready;
use crate::output::{
    Create, Opened, Outcome, Output, OutputStopped, Sink, Transaction, WriterReport,
};
use crate::plan::Plan;
use crate::progress::activity::Phase;
use crate::progress::board::Board;
use crate::progress::heartbeat::Progress as Counters;
use crate::progress::run_report::RunReport;
use crate::report::{self, Kept, Note, Step, TwoFailures};
use crate::sanitize::{Keys, Missing, Sanitizer, Seed};
use crate::tui::Tui;

/// Checks what a run is asked to do before it reads a row or opens its output: the plan's
/// `since`, the URLs, what `options` need, and the keys of the encryptions its rules use, read
/// from the environment. Returns the source's dialect and those keys.
///
/// It guards the target, which is why [`run`] and its siblings check, and not only the command
/// line: whatever calls them can't write into the source, into a database of another kind, or
/// with fakes a re-run would change. A target that is the source under another name passes here:
/// only the servers can tell, so the output asks them as it opens, before it writes.
fn check<'plan>(
    plan: &'plan Plan,
    source_url: &str,
    output: &Output,
    options: &Options,
) -> Result<(Dialect, Keys<'plan>)> {
    plan.check_since()?;
    let dialect = dialect_of(source_url, Side::Source)?;
    if let Output::Database(target_url) = output {
        let target = dialect_of(target_url, Side::Target)?;
        if target != dialect {
            bail!(
                "the source is {dialect} and the target is {target}; tapas only writes into a \
                 target of the same kind"
            );
        }
        refuse_same_url(source_url, target_url)?;
        if options.transaction == Transaction::Table
            && options.sanitize_seed.is_none()
            && plan.sanitize.uses_fakes()
        {
            bail!(
                "--transaction table, the default, needs --sanitize-seed: the sanitize rules have \
                 `fake` values, and a re-run with another seed would fake the same person \
                 differently. Pass --sanitize-seed, or --transaction run to commit once"
            );
        }
    }
    let keys = Keys::try_new(
        &plan.sanitize,
        &secrets::read(&plan.sanitize, Missing::Refuse),
    )?;
    Ok((dialect, keys))
}

/// Extracts the sample `plan` describes from `source_url` into `output`, a SQL file or a target
/// database. Returns the number of rows written per table.
///
/// Ctrl+C stops the run with an error. A target database rolls back and closes its connection
/// first, once the statement it runs ends. A second Ctrl+C stops waiting for that.
///
/// # Panics
///
/// Panics if `options.chunk_size` is 0, or if a task that writes the output panics.
pub async fn run(
    plan: Plan,
    source_url: &str,
    connections: usize,
    output: &Output,
    options: Options,
) -> Result<BTreeMap<String, u64>> {
    run_on(
        plan,
        source_url,
        None,
        connections,
        output,
        options,
        Progress::Quiet,
    )
    .await
}

/// Like [`run`], and updates `board` as the samplers run, when there is one. It needs a [`Board`]
/// with one slot per sampler of `plan`.
///
/// # Panics
///
/// Like [`run`], and if `board` has fewer slots than `plan` has samplers.
pub async fn run_with_board(
    plan: Plan,
    source_url: &str,
    connections: usize,
    output: &Output,
    options: Options,
    board: Option<Arc<Board>>,
) -> Result<BTreeMap<String, u64>> {
    run_on(
        plan,
        source_url,
        None,
        connections,
        output,
        options,
        board.map_or(Progress::Quiet, Progress::Board),
    )
    .await
}

/// What a run shows of its progress.
enum Progress {
    /// Nothing.
    Quiet,
    /// The caller's board, which the run updates.
    Board(Arc<Board>),
    /// The live progress screen, on a board of its own.
    Screen,
}

impl Progress {
    /// Returns the board a run updates: none when it's quiet, and for the screen a new one with
    /// a slot for each of `samplers` samplers.
    fn board(&self, samplers: usize) -> Option<Arc<Board>> {
        match self {
            Progress::Quiet => None,
            Progress::Board(board) => Some(Arc::clone(board)),
            Progress::Screen => Some(Arc::new(Board::new_with_samplers(samplers))),
        }
    }
}

/// Runs like [`run`], on `opened` when the command already opened the source at `source_url`,
/// and otherwise on a new source with at most `connections` connections.
async fn run_on(
    plan: Plan,
    source_url: &str,
    opened: Option<Source>,
    connections: usize,
    output: &Output,
    options: Options,
    progress: Progress,
) -> Result<BTreeMap<String, u64>> {
    let (source, dialect, keys) =
        start_source(&plan, source_url, opened, connections, output, &options).await?;
    // Checked before the output opens, so a bad rule leaves nothing behind.
    let sanitizer = match sanitizer(&plan, &source, options.sanitize_seed, &keys).await {
        Ok(sanitizer) => sanitizer,
        Err(error) => {
            source.disconnect().await;
            return Err(error);
        }
    };
    let ctrl_c = CtrlC::listen();
    let mut interrupt = ctrl_c.interrupt();
    let board = progress.board(plan.samplers.len());
    // Started before the output opens, so nothing else prints while it owns the terminal.
    let display = match start_screen(&plan, &progress, board.as_ref(), dialect, output, &ctrl_c) {
        Ok(display) => display,
        Err(error) => {
            source.disconnect().await;
            return Err(error);
        }
    };
    let tables: Vec<&str> = plan.tables.keys().map(String::as_str).collect();
    // The heartbeat's counters, which the writer and the extraction both report to.
    let counters = Arc::new(Counters::default());
    let opening = open_sink(
        &plan,
        &source,
        &tables,
        output,
        &options,
        &ctrl_c,
        WriterReport::new(
            Arc::clone(&counters),
            board.as_ref().map(|board| Arc::clone(board.activity())),
        ),
    );
    // A target that hangs while connecting mustn't hold Ctrl+C for the whole connect timeout.
    let opened = tokio::select! {
        opened = opening => opened,
        () = interrupt.first() => Err(Interrupted::default().into()),
    };
    let Opened {
        sink,
        sender,
        unasked,
    } = match opened {
        Ok(opened) => opened,
        Err(error) => {
            source.disconnect().await;
            close_display(display, board.as_deref(), false).await;
            return Err(error);
        }
    };
    // A writer that fails closes its queue. Watching for that stops the run at once, even while
    // every query is still busy on the source and has nothing to send yet.
    let watch = sender.clone();
    // Its clock starts before the tables are made ready, which can take minutes.
    let report = RunReport::new_with_progress(board.clone(), counters);
    if let Some(unasked) = unasked {
        report.log(&unasked.to_string());
    }
    // Before the first row, so every table is ready for it.
    let ready = tokio::select! {
        ready = make_ready(
            &source, &tables, options.create, options.truncate, output, &sender, &report,
        ) => ready,
        () = interrupt.first() => Err(Interrupted::default().into()),
        () = watch.closed() => Err(OutputStopped.into()),
    };
    // Runs until the output finishes, so a writer still draining its queue or committing after
    // the extraction ended shows in the log.
    let heartbeat = report.heartbeat(options.heartbeat);
    let mut creates_triggers = false;
    let extracted = match ready {
        Ok(after_rows) => {
            creates_triggers = !after_rows.is_empty();
            let extracting = async {
                let rows = extract::extract_reporting(
                    plan,
                    source.clone(),
                    options,
                    sanitizer,
                    sender,
                    report.clone(),
                )
                .await?;
                // Only now, so no trigger fires on a row of the sample.
                after_rows.send(&watch, &report).await?;
                Ok(rows)
            };
            tokio::select! {
                extracted = extracting => extracted,
                () = interrupt.first() => Err(Interrupted::default().into()),
                () = watch.closed() => Err(OutputStopped.into()),
            }
        }
        Err(error) => {
            drop(sender);
            Err(error)
        }
    };
    // `finish` waits for every sender to drop.
    drop(watch);
    if let Some(board) = &board {
        board.activity().set_phase(Phase::Finishing);
    }
    let (written, committed) = finish_output(sink, extracted.is_ok(), &mut interrupt).await;
    drop(heartbeat);
    // A failed run stays `Finishing`: its screen closes at once, and it didn't finish.
    if let Some(board) = &board
        && extracted.is_ok()
        && written.is_ok()
    {
        board.activity().set_phase(Phase::Finished);
    }
    close_source(source, extracted.is_ok()).await;
    close_display(
        display,
        board.as_deref(),
        extracted.is_ok() && written.is_ok(),
    )
    .await;
    // The dispatch prints the error after `close_display` gave the terminal back.
    combine(written, extracted).map_err(|error| {
        // The tables were ready before the first row, so what failed on them since is a trigger.
        let on_triggers =
            creates_triggers && report::happened_at(&error, |step| matches!(step, Step::Preparing));
        let failed = Failed {
            committed,
            on_triggers,
        };
        with_what_was_kept(error, failed, output, dialect, &options)
    })
}

/// Checks the run, then takes the source the command `opened`, or opens the one at `source_url`
/// with at most `connections` connections. A refused run closes the source it was given. Returns
/// the source, its dialect and the keys of the plan's encryptions.
async fn start_source<'plan>(
    plan: &'plan Plan,
    source_url: &str,
    opened: Option<Source>,
    connections: usize,
    output: &Output,
    options: &Options,
) -> Result<(Source, Dialect, Keys<'plan>)> {
    let (dialect, keys) = match check(plan, source_url, output, options) {
        Ok(checked) => checked,
        Err(error) => {
            if let Some(source) = opened {
                source.disconnect().await;
            }
            return Err(error);
        }
    };
    let source = match opened {
        Some(source) => source,
        None => Source::open(Side::Source, source_url, connections)?,
    };
    Ok((source, dialect, keys))
}

/// Starts the live progress screen on `board` when `progress` asks for it, titled with where the
/// sample goes. The screen keeps the log lines until it closes, and Ctrl+C presses reach it
/// through `ctrl_c`.
fn start_screen(
    plan: &Plan,
    progress: &Progress,
    board: Option<&Arc<Board>>,
    dialect: Dialect,
    output: &Output,
    ctrl_c: &CtrlC,
) -> Result<Option<Tui>> {
    let Some(board) = board else {
        return Ok(None);
    };
    match progress {
        Progress::Screen => {
            board.capture_log();
            let title = format!("{dialect} → {output}");
            Tui::try_start(plan, Arc::clone(board), title, ctrl_c.presses()).map(Some)
        }
        Progress::Quiet | Progress::Board(_) => Ok(None),
    }
}

/// Opens `output` for the plan's `tables`, which `source` reads, with its writer telling `report`
/// what it does.
async fn open_sink(
    plan: &Plan,
    source: &Source,
    tables: &[&str],
    output: &Output,
    options: &Options,
    ctrl_c: &CtrlC,
    report: WriterReport,
) -> Result<Opened> {
    let sampler_tables: Vec<&str> = plan
        .samplers
        .iter()
        .map(|sampler| sampler.table.as_str())
        .collect();
    Sink::open(
        output,
        source,
        tables,
        &sampler_tables,
        options.debug,
        options.transaction,
        ctrl_c.interrupt(),
        report,
    )
    .await
}

/// Ends the output: keeps what it wrote when the extraction `succeeded`, and discards it
/// otherwise. Returns how writing ended and the tables a target committed. A second Ctrl+C on
/// `interrupt` stops waiting for a target to find out: writing then ends with that Ctrl+C's
/// error, and no tables. A file never waits, so nothing stops it.
async fn finish_output(
    sink: Sink,
    succeeded: bool,
    interrupt: &mut Interrupt,
) -> (Result<()>, Option<Vec<String>>) {
    let outcome = if succeeded {
        Outcome::Keep
    } else {
        Outcome::Discard
    };
    tokio::select! {
        // An output that can end now does, even if Ctrl+C was already pressed twice: a file
        // ends without waiting, and giving up on it would leave its `.partial` behind.
        biased;
        finished = sink.finish(outcome) => (finished.written, Some(finished.committed)),
        () = interrupt.second() => (Err(interrupt::stopped_waiting(None)), None),
    }
}

/// Closes the source once a run that `succeeded` is done with it, and lets a failed run's go.
async fn close_source(source: Source, succeeded: bool) {
    if succeeded {
        source.disconnect().await;
    } else {
        // Queries the failure cut off still hold their connections, and closing those politely
        // means reading the rest of their results, which can take longer than the whole run did.
        // Dropping the source lets them finish in the background, and the error shows at once.
        drop(source);
    }
}

/// How far a failed run's output got.
struct Failed {
    /// The tables a target that commits per table committed; nothing when the run gave up
    /// waiting for its output to say.
    committed: Option<Vec<String>>,
    /// Whether it failed creating the triggers, once every row was in.
    on_triggers: bool,
}

/// Adds to the `error` a run failed with what its output kept, once the output said which tables
/// it `committed`. Ctrl+C gets an error of its own that says it.
fn with_what_was_kept(
    error: anyhow::Error,
    failed: Failed,
    output: &Output,
    dialect: Dialect,
    options: &Options,
) -> anyhow::Error {
    let Some(committed) = failed.committed else {
        return error;
    };
    let kept = kept(output, dialect, options, committed, failed.on_triggers);
    match (error.downcast_ref::<Interrupted>(), output) {
        (Some(_), Output::File(_) | Output::Database(_)) => Interrupted { kept: Some(kept) }.into(),
        (None, Output::Database(_)) => report::note(error, Note::Kept(kept)),
        (None, Output::File(_)) => error,
    }
}

/// The outcome of a run whose output ended with `written` and whose extraction ended with
/// `extracted`. Of two failures, the one that stopped the run leads.
fn combine<T>(written: Result<()>, extracted: Result<T>) -> Result<T> {
    let Err(written) = written else {
        return extracted;
    };
    let extracted = match extracted {
        Ok(_) => return Err(written),
        Err(extracted) => extracted,
    };
    // A writer that fails stops taking statements, which stops the extraction too.
    if report::has::<OutputStopped>(&extracted) || report::has::<Interrupted>(&extracted) {
        return Err(written);
    }
    // Ctrl+C while the writer rolled back doesn't hide why the run failed. A second one, which
    // gave up on the rollback, still shows: the target hasn't rolled back yet.
    let gave_up = written.downcast_ref::<StoppedWaiting>().is_some();
    if report::has::<Interrupted>(&written) && !gave_up {
        return Err(extracted);
    }
    // The extraction failed on its own, before the writer did: a dead writer stops it at once.
    Err(TwoFailures::new(extracted, written).into())
}

/// What a run that failed kept of what it wrote to `output`, given the tables a target that
/// commits per table had `committed`, and whether it failed `on_triggers`, once every row was in.
#[must_use]
fn kept(
    output: &Output,
    dialect: Dialect,
    options: &Options,
    committed: Vec<String>,
    on_triggers: bool,
) -> Kept {
    let made_tables = options.create != Create::Never || options.truncate;
    match (output, options.transaction) {
        (Output::File(path), _) => Kept::File(path.display().to_string()),
        (Output::Database(_), Transaction::Table) => Kept::Committed(committed),
        // A database that commits a CREATE TABLE at once does the same for a trigger, and the
        // rows that wait in the transaction go with it.
        (Output::Database(_), Transaction::Run) if on_triggers && dialect.ddl_commits() => {
            Kept::RowsWithoutTriggers
        }
        // A database that commits a DROP, CREATE or TRUNCATE at once keeps them, whatever the
        // transaction.
        (Output::Database(_), Transaction::Run) if made_tables && dialect.ddl_commits() => {
            Kept::PreparedTables
        }
        (Output::Database(_), Transaction::Run) => Kept::Nothing,
    }
}

/// Gives the terminal back, if a display took it, and prints the log lines kept while it had
/// it. Only then does anything else print. A board the caller keeps the log of is left alone.
///
/// A display of a run that `completed` stays up until the user closes it; one of a failed run
/// closes at once, so the error isn't hidden behind it.
async fn close_display(display: Option<Tui>, board: Option<&Board>, completed: bool) {
    let Some(display) = display else {
        return;
    };
    if completed {
        // The screen waits on the keyboard, which must not hold up an async worker.
        let _ = tokio::task::spawn_blocking(move || display.hold()).await;
    } else {
        display.stop();
    }
    if let Some(board) = board {
        for line in board.take_log() {
            eprintln!("{line}");
        }
    }
}

/// What a finished run says: how many rows each table got, and how long the whole command took.
#[derive(Debug, Clone, PartialEq)]
pub struct Ran {
    /// The rows written, by table.
    pub rows: BTreeMap<String, u64>,
    /// How long the command took, from its start to the run's end.
    pub elapsed: Duration,
    /// Where the rows went, as the summary names it.
    pub output: String,
}

impl Display for Ran {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let total: u64 = self.rows.values().sum();
        writeln!(f)?;
        for (table, count) in &self.rows {
            writeln!(f, "{count:>12}  {table}")?;
        }
        write!(
            f,
            "{total:>12}  rows in {:.2}s -> {}",
            self.elapsed.as_secs_f64(),
            self.output
        )
    }
}

/// Extracts the sample into `output`, with the progress screen when `tui` is set. Returns how
/// many rows each table got, and how long the whole command took since `started`.
///
/// # Errors
///
/// Fails when the run does.
pub async fn run_command(
    mut prepared: Prepared,
    source: &str,
    connections: usize,
    output: &Output,
    options: Options,
    tui: bool,
    started: Instant,
) -> Result<Ran> {
    let opened = prepared.take_source();
    let progress = if tui {
        Progress::Screen
    } else {
        Progress::Quiet
    };
    let rows = run_on(
        prepared.plan,
        source,
        opened,
        connections,
        output,
        options,
        progress,
    )
    .await?;
    Ok(Ran {
        rows,
        elapsed: started.elapsed(),
        output: output.to_string(),
    })
}

/// Works out what the plan's sanitize rules do to each table, from the source's columns. Reads
/// them in one query, and only when there are rules.
async fn sanitizer(
    plan: &Plan,
    source: &Source,
    seed: Option<Seed>,
    keys: &Keys<'_>,
) -> Result<Sanitizer> {
    if plan.sanitize.is_empty() {
        return Ok(Sanitizer::default());
    }
    let tables: Vec<&str> = if plan.sanitize.columns.is_empty() {
        plan.sanitize.tables.keys().map(String::as_str).collect()
    } else {
        plan.tables.keys().map(String::as_str).collect()
    };
    let columns = source.columns(&tables).await?;
    Sanitizer::try_new(
        plan,
        &columns,
        source.dialect(),
        seed.unwrap_or_else(Seed::random),
        keys,
    )
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::{env, process};

    use anyhow::anyhow;

    use super::*;
    use crate::output::{SqlFile, Transaction};
    use crate::report::{Values, render};

    fn written(result: Result<()>) -> String {
        match combine(result, Ok(7)) {
            Ok(rows) => format!("ok {rows}"),
            Err(error) => render(&error, Values::Hidden),
        }
    }

    fn both(written: anyhow::Error, extracted: anyhow::Error) -> String {
        render(
            &combine::<()>(Err(written), Err(extracted)).expect_err("both failed"),
            Values::Hidden,
        )
    }

    #[test]
    fn a_run_fails_with_whichever_side_stopped_it() {
        assert_eq!(written(Ok(())), "ok 7");
        assert_eq!(
            written(Err(anyhow!("the target said no"))),
            "Error: the target said no"
        );
        assert_eq!(
            render(
                &combine(Ok(()), Err::<(), _>(anyhow!("the source said no"))).expect_err("failed"),
                Values::Hidden
            ),
            "Error: the source said no"
        );
        let stopped = anyhow::Error::new(OutputStopped).context("tapas.yml sampler #2 (orders)");
        assert_eq!(
            both(anyhow!("the target said no"), stopped),
            "Error: the target said no",
            "a writer that stopped says why itself"
        );
        assert_eq!(
            both(anyhow!("the target said no"), Interrupted::default().into()),
            "Error: the target said no",
            "the writer failed while it rolled back after Ctrl+C"
        );
        assert_eq!(
            both(Interrupted::default().into(), anyhow!("the source said no")),
            "Error: the source said no",
            "Ctrl+C while the writer rolled back doesn't hide why"
        );
        assert_eq!(
            both(anyhow!("the target said no"), anyhow!("the source said no")),
            "Error: the source said no\n\nalso: the target said no",
            "the source failed first: otherwise its extraction would have stopped with the output"
        );
    }

    #[test]
    fn a_second_ctrl_c_says_it_stopped_waiting_and_is_still_ctrl_c() {
        let said = "Error: interrupted again, so the target rolls back once it notices the closed \
                    connection\n\nCaused by:\n    interrupted";
        let reading: anyhow::Error = Interrupted::default().into();
        for extracted in [Ok(()), Err(reading)] {
            let error = combine(Err(interrupt::stopped_waiting(None)), extracted)
                .expect_err("the run gave up on its target");
            assert_eq!(render(&error, Values::Hidden), said);
            assert!(
                report::has::<Interrupted>(&error),
                "dispatch exits with 130 for an error that holds `Interrupted`: {error:?}"
            );
        }

        let failed = combine::<()>(
            Err(interrupt::stopped_waiting(None)),
            Err(anyhow!("the source said no")),
        )
        .expect_err("both failed");
        assert_eq!(
            render(&failed, Values::Hidden),
            "Error: the source said no\n\nalso: interrupted again, so the target rolls back once \
             it notices the closed connection: interrupted",
            "the run failed first, and the target hasn't rolled back yet"
        );
        assert!(
            !report::has::<Interrupted>(&failed),
            "a run that failed before Ctrl+C exits with its failure's status"
        );
    }

    #[tokio::test]
    async fn a_second_ctrl_c_never_abandons_a_file() {
        let path = env::temp_dir().join(format!("tapas-twice-{}.sql", process::id()));
        let partial = PathBuf::from(format!("{}.partial", path.display()));
        let ctrl_c = CtrlC::listen();
        let mut interrupt = ctrl_c.interrupt();
        ctrl_c.presses().press();
        ctrl_c.presses().press();
        // Often enough that a `select!` which picked either branch would give up at least once.
        for _ in 0..64 {
            let report = WriterReport::new(Arc::new(Counters::default()), None);
            let (file, sender) = SqlFile::create(&path, Dialect::MySql, &["users"], report)
                .expect("the file is created");
            drop(sender);

            let (written, committed) =
                finish_output(Sink::File(file), /* succeeded */ false, &mut interrupt).await;
            assert!(
                written.is_ok() && committed.is_some(),
                "a file has no rollback to wait for, so a second Ctrl+C has nothing to stop: \
                 {written:?}"
            );
            assert!(!partial.exists(), "the file that wasn't kept is removed");
        }
    }

    #[test]
    fn ctrl_c_says_what_the_output_kept() {
        let said = |output: &Output, dialect, transaction, create, truncate| {
            let options = Options {
                transaction,
                create,
                truncate,
                ..Options::default()
            };
            let committed = vec!["users".to_string()];
            format!(
                "interrupted by Ctrl+C; {}",
                kept(
                    output, dialect, &options, committed, /* on_triggers */ false
                )
            )
        };
        let file = Output::File(PathBuf::from("sample.sql"));
        let target = Output::Database("mysql://db/copy".to_string());
        assert_eq!(
            said(
                &file,
                Dialect::MySql,
                Transaction::Run,
                Create::Never,
                false
            ),
            "interrupted by Ctrl+C; sample.sql wasn't written"
        );
        assert_eq!(
            said(
                &target,
                Dialect::MySql,
                Transaction::Table,
                Create::Missing,
                false
            ),
            "interrupted by Ctrl+C; the target kept users, committed before the run stopped, and \
             rolled back the rest"
        );
        assert_eq!(
            said(
                &target,
                Dialect::Postgres,
                Transaction::Run,
                Create::Replace,
                true
            ),
            "interrupted by Ctrl+C; the target rolled back the whole run",
            "Postgres rolls back DDL too"
        );
        assert_eq!(
            said(
                &target,
                Dialect::MySql,
                Transaction::Run,
                Create::Never,
                false
            ),
            "interrupted by Ctrl+C; the target rolled back the whole run"
        );
        for (create, truncate) in [(Create::Missing, false), (Create::Never, true)] {
            assert_eq!(
                said(&target, Dialect::MySql, Transaction::Run, create, truncate),
                "interrupted by Ctrl+C; the target rolled back the rows, but a table that \
                 --create, --force-create or --truncate had already changed stays changed, since \
                 MySQL commits those at once"
            );
        }
    }

    #[test]
    fn a_refused_trigger_says_the_rows_stay_where_creating_one_commits_them() {
        let said = |dialect, transaction| {
            let options = Options {
                transaction,
                create: Create::Replace,
                ..Options::default()
            };
            let target = Output::Database("mysql://db/copy".to_string());
            let committed = vec!["users".to_string()];
            kept(
                &target, dialect, &options, committed, /* on_triggers */ true,
            )
            .to_string()
        };
        assert_eq!(
            said(Dialect::MySql, Transaction::Run),
            "the target kept every row, and the triggers created before this one: creating a \
             trigger commits the rows"
        );
        assert_eq!(
            said(Dialect::MySql, Transaction::Table),
            "the target kept users, committed before the run stopped, and rolled back the rest",
            "every table had committed before the first trigger"
        );
        assert_eq!(
            said(Dialect::Postgres, Transaction::Run),
            "the target rolled back the whole run",
            "Postgres rolls back DDL too"
        );
    }

    #[tokio::test]
    async fn refuses_urls_it_cannot_read_or_write() -> anyhow::Result<()> {
        let plan = Plan::try_new(
            "samplers:\n  - table: users\n    limit: all\n".parse()?,
            None,
        )?;
        let refusal = |source: &'static str, output: Output| {
            let plan = plan.clone();
            async move {
                let error = run(plan, source, 1, &output, Options::default())
                    .await
                    .expect_err("tapas refuses before it connects");
                error.to_string()
            }
        };
        let file = || Output::File(PathBuf::from("never-written.sql"));
        let database = |url: &str| Output::Database(url.to_string());

        assert_eq!(
            refusal("sqlite://shop.db", file()).await,
            "the source URL must start with mysql:// or postgres://"
        );
        assert_eq!(
            refusal("mysql://db/shop", database("sqlite://shop.db")).await,
            "the target URL must start with mysql:// or postgres://"
        );
        assert_eq!(
            refusal("mysql://db/shop", database("postgres://db/shop")).await,
            "the source is MySQL and the target is Postgres; tapas only writes into a target \
             of the same kind"
        );
        assert_eq!(
            refusal("postgres://db/shop", database("mysql://db/shop")).await,
            "the source is Postgres and the target is MySQL; tapas only writes into a target \
             of the same kind"
        );
        assert!(
            !Path::new("never-written.sql.partial").exists(),
            "nothing is written"
        );
        Ok(())
    }

    #[tokio::test]
    async fn refuses_the_source_as_its_target_before_it_connects() -> anyhow::Result<()> {
        let plan = Plan::try_new(
            "samplers:\n  - table: users\n    limit: all\n".parse()?,
            None,
        )?;
        // No server has these names: reaching for one would be another error.
        for (source, target) in [
            ("mysql://db.invalid/shop", "mysql://DB.invalid./shop"),
            ("postgres://db.invalid/shop", "postgres://DB.invalid./shop"),
            (
                "postgres://a.invalid,b.invalid/shop",
                "postgres://b.invalid,a.invalid/shop",
            ),
        ] {
            let output = Output::Database(target.to_string());
            let error = run(plan.clone(), source, 1, &output, Options::default())
                .await
                .expect_err("the target is the source");
            assert_eq!(
                error.to_string(),
                "the target is the source database; tapas won't write into what it reads",
                "{source} into {target}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn table_transactions_refuse_fakes_without_a_seed() -> anyhow::Result<()> {
        let plan = |sanitize: &str| -> anyhow::Result<Plan> {
            let config = format!("samplers:\n  - table: users\n    limit: all\n{sanitize}");
            Plan::try_new(config.parse()?, None)
        };
        let fakes = "sanitize:\n  columns:\n    email: { fake: email }\n";
        let others = "sanitize:\n  columns:\n    a: keep\n    b: null\n    c: { value: x }\n";
        let run = |plan: Plan, seed: Option<Seed>| async move {
            let options = Options {
                transaction: Transaction::Table,
                sanitize_seed: seed,
                ..Options::default()
            };
            // Nothing listens on the source: reaching it would be another error.
            run(
                plan,
                "mysql://127.0.0.1:1/shop",
                1,
                &Output::Database("mysql://127.0.0.1:1/copy".to_string()),
                options,
            )
            .await
        };

        let error = run(plan(fakes)?, None)
            .await
            .expect_err("fakes without a seed differ from run to run");
        assert_eq!(
            error.to_string(),
            "--transaction table, the default, needs --sanitize-seed: the sanitize rules have \
             `fake` values, and a re-run with another seed would fake the same person \
             differently. Pass --sanitize-seed, or --transaction run to commit once"
        );

        // With a seed, or with rules that don't use one, the run goes on to connect.
        // Sanitize rules read the source's columns first; without any, the target opens first.
        let seed: Seed = "pepper".parse().map_err(anyhow::Error::msg)?;
        for (why, plan, seed, reached) in [
            (
                "a seed",
                plan(fakes)?,
                Some(seed),
                "connecting to the source (mysql://127.0.0.1:1/shop)",
            ),
            (
                "no fakes",
                plan(others)?,
                None,
                "connecting to the source (mysql://127.0.0.1:1/shop)",
            ),
            (
                "no rules",
                plan("")?,
                None,
                "connecting to the target (mysql://127.0.0.1:1/copy) to write the sample",
            ),
        ] {
            let error = run(plan, seed).await.expect_err("nothing listens");
            let shown = render(&error, Values::Hidden);
            assert!(!shown.contains("--sanitize-seed"), "{why}: {shown}");
            assert!(
                shown.starts_with(&format!("Error: {reached}")),
                "{why}: {shown}"
            );
        }
        Ok(())
    }
    #[tokio::test]
    async fn a_sql_file_needs_no_seed_for_its_fakes() -> anyhow::Result<()> {
        let config = "samplers:\n  - table: users\n    limit: all\nsanitize:\n  columns:\n    email: { fake: email }\n";
        let options = Options {
            transaction: Transaction::Table,
            sanitize_seed: None,
            ..Options::default()
        };
        // Nothing listens on the source: reaching it would be another error.
        let error = run(
            Plan::try_new(config.parse()?, None)?,
            "mysql://127.0.0.1:1/shop",
            1,
            &Output::File(std::env::temp_dir().join("tapas-no-seed-needed.sql")),
            options,
        )
        .await
        .expect_err("nothing listens");
        let shown = render(&error, Values::Hidden);
        assert!(
            !shown.contains("--sanitize-seed"),
            "a file has no re-run, so no seed is needed: {shown}"
        );
        assert!(
            shown.starts_with("Error: connecting to the source (mysql://127.0.0.1:1/shop)"),
            "{shown}"
        );
        Ok(())
    }
}
