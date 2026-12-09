//! Runs a whole extraction: connects to the source, extracts, and writes the output.

use std::collections::BTreeMap;
use std::fmt::{self, Display, Formatter};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};

use super::prepared::Prepared;
use crate::db::endpoint::{dialect_of, same_database};
use crate::db::{Dialect, Side, Source};
use crate::extract::{self, Options};
use crate::interrupt::{CtrlC, Interrupted};
use crate::output::tables::make_ready;
use crate::output::{Create, Outcome, Output, OutputStopped, Sink, Transaction};
use crate::plan::Plan;
use crate::progress::activity::Phase;
use crate::progress::board::Board;
use crate::report::{self, Kept, Note, TwoFailures};
use crate::sanitize::{Sanitizer, Seed};
use crate::tui::Tui;

/// Checks what a run is asked to do before it reads a row or opens its output: the plan's
/// `since`, the URLs, and what `options` need. Returns the source's dialect.
///
/// It guards the target, which is why [`run`] and its siblings check, and not only the command
/// line: whatever calls them can't write into the source, into a database of another kind, or
/// with fakes a re-run would change.
fn check(plan: &Plan, source_url: &str, output: &Output, options: &Options) -> Result<Dialect> {
    plan.check_since()?;
    let dialect = dialect_of(source_url, "source")?;
    if let Output::Database(target_url) = output {
        let target = dialect_of(target_url, "target")?;
        if target != dialect {
            bail!(
                "the source is {dialect} and the target is {target}; tapas only writes into a \
                 target of the same kind"
            );
        }
        if same_database(source_url, target_url) {
            bail!("the target is the source database; tapas won't write into what it reads");
        }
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
    Ok(dialect)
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
        None,
        Screen::Off,
    )
    .await
}

/// Like [`run`], and shows a live display of the progress, which takes over the terminal until
/// the user closes it once the run succeeds. The caller makes sure stdout is a terminal.
///
/// # Panics
///
/// Like [`run`].
pub async fn run_with_tui(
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
        None,
        Screen::Tui,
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
        board,
        Screen::Off,
    )
    .await
}

/// Whether a run shows a live display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Screen {
    Off,
    Tui,
}

/// Runs like [`run`], on `opened` when the command already opened the source at `source_url`,
/// and otherwise on a new source with at most `connections` connections.
#[expect(
    clippy::too_many_arguments,
    reason = "split into steps in a later commit"
)]
async fn run_on(
    plan: Plan,
    source_url: &str,
    opened: Option<Source>,
    connections: usize,
    output: &Output,
    options: Options,
    board: Option<Arc<Board>>,
    screen: Screen,
) -> Result<BTreeMap<String, u64>> {
    let dialect = match check(&plan, source_url, output, &options) {
        Ok(dialect) => dialect,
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

    // Checked before the output opens, so a bad rule leaves nothing behind.
    let sanitizer = match sanitizer(&plan, &source, options.sanitize_seed).await {
        Ok(sanitizer) => sanitizer,
        Err(error) => {
            source.disconnect().await;
            return Err(error);
        }
    };
    let tables: Vec<&str> = plan.tables.keys().map(String::as_str).collect();
    let sampler_tables: Vec<&str> = plan
        .samplers
        .iter()
        .map(|sampler| sampler.table.as_str())
        .collect();
    let ctrl_c = CtrlC::listen();
    let mut interrupt = ctrl_c.interrupt();
    let board = match (board, screen) {
        (Some(board), Screen::Off | Screen::Tui) => Some(board),
        (None, Screen::Tui) => Some(Arc::new(Board::new_with_samplers(plan.samplers.len()))),
        (None, Screen::Off) => None,
    };
    // Started before the output opens, so nothing else prints while it owns the terminal.
    let display = match &board {
        Some(board) if screen == Screen::Tui => {
            board.capture_log();
            let title = format!("{dialect} → {output}");
            match Tui::try_start(&plan, Arc::clone(board), title, ctrl_c.presses()) {
                Ok(display) => Some(display),
                Err(error) => {
                    source.disconnect().await;
                    return Err(error);
                }
            }
        }
        Some(_) | None => None,
    };
    let activity = board.as_ref().map(|board| Arc::clone(board.activity()));
    let (sink, sender) = match Sink::open(
        output,
        dialect,
        &tables,
        &sampler_tables,
        options.debug,
        options.transaction,
        ctrl_c.interrupt(),
        activity,
    )
    .await
    {
        Ok(opened) => opened,
        Err(error) => {
            close_display(display, board.as_deref(), false).await;
            return Err(error);
        }
    };
    // A writer that fails closes its queue. Watching for that stops the run at once, even while
    // every query is still busy on the source and has nothing to send yet.
    let watch = sender.clone();
    // Before the first row, so every table is ready for it.
    let ready = tokio::select! {
        ready = make_ready(
            &source, &tables, options.create, options.truncate, output, &sender,
        ) => ready,
        () = interrupt.first() => Err(Interrupted.into()),
        () = watch.closed() => Err(OutputStopped.into()),
    };
    let extracted = match ready {
        Ok(()) => tokio::select! {
            extracted = extract::extract(plan, source.clone(), options, sanitizer, sender, board.clone()) => extracted,
            () = interrupt.first() => Err(Interrupted.into()),
            () = watch.closed() => Err(OutputStopped.into()),
        },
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
    let outcome = if extracted.is_ok() {
        Outcome::Keep
    } else {
        Outcome::Discard
    };
    // What a target committed per table, unless a second Ctrl+C stopped waiting to find out.
    let (written, committed) = tokio::select! {
        finished = sink.finish(outcome) => (finished.written, Some(finished.committed)),
        () = interrupt.second() => {
            let error = anyhow!(
                "interrupted again, so the target rolls back once it notices the closed connection"
            );
            (Err(error), None)
        }
    };
    if extracted.is_ok() {
        source.disconnect().await;
    } else {
        // Queries the failure cut off still hold their connections, and closing those politely
        // means reading the rest of their results, which can take longer than the whole run did.
        // Dropping the source lets them finish in the background, and the error shows at once.
        drop(source);
    }
    close_display(
        display,
        board.as_deref(),
        extracted.is_ok() && written.is_ok(),
    )
    .await;

    let finished = combine(written, extracted);
    // `main` prints the error after `close_display` gave the terminal back.
    finished.map_err(|error| {
        let Some(committed) = committed else {
            return error;
        };
        let kept = kept(output, dialect, &options, committed);
        match (error.downcast_ref::<Interrupted>(), output) {
            (Some(Interrupted), Output::File(_) | Output::Database(_)) => {
                anyhow!("interrupted by Ctrl+C; {kept}")
            }
            (None, Output::Database(_)) => report::note(error, Note::Kept(kept)),
            (None, Output::File(_)) => error,
        }
    })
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
    if report::has::<Interrupted>(&written) {
        return Err(extracted);
    }
    // The extraction failed on its own, before the writer did: a dead writer stops it at once.
    Err(TwoFailures::new(extracted, written).into())
}

/// What a run that failed kept of what it wrote to `output`, given the tables a target that
/// commits per table had `committed`.
#[must_use]
fn kept(output: &Output, dialect: Dialect, options: &Options, committed: Vec<String>) -> Kept {
    let made_tables = options.create != Create::Never || options.truncate;
    match (output, options.transaction) {
        (Output::File(path), _) => Kept::File(path.display().to_string()),
        (Output::Database(_), Transaction::Table) => Kept::Committed(committed),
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
    let screen = if tui { Screen::Tui } else { Screen::Off };
    let rows = run_on(
        prepared.plan,
        source,
        opened,
        connections,
        output,
        options,
        None,
        screen,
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
async fn sanitizer(plan: &Plan, source: &Source, seed: Option<Seed>) -> Result<Sanitizer> {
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
    )
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::output::Transaction;
    use crate::report::render;

    fn written(result: Result<()>) -> String {
        match combine(result, Ok(7)) {
            Ok(rows) => format!("ok {rows}"),
            Err(error) => render(&error),
        }
    }

    fn both(written: anyhow::Error, extracted: anyhow::Error) -> String {
        render(&combine::<()>(Err(written), Err(extracted)).expect_err("both failed"))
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
                &combine(Ok(()), Err::<(), _>(anyhow!("the source said no"))).expect_err("failed")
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
            both(anyhow!("the target said no"), Interrupted.into()),
            "Error: the target said no",
            "the writer failed while it rolled back after Ctrl+C"
        );
        assert_eq!(
            both(Interrupted.into(), anyhow!("the source said no")),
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
                kept(output, dialect, &options, committed)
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
    fn same_database_compares_host_port_and_database() {
        assert!(
            same_database(
                "mysql://reader@db:3306/shop",
                "mysql://root:secret@db:3306/shop"
            ),
            "users and passwords don't make it another database"
        );
        assert!(
            !same_database("mysql://db:3306/shop", "mysql://db:3306/shop_dev"),
            "another database on the same server is fine"
        );
        assert!(
            !same_database("mysql://db:3306/shop", "mysql://db:3307/shop"),
            "the same name on another port is another server"
        );
        assert!(
            !same_database("not a url", "not a url"),
            "URLs that don't parse fail later, with their own error"
        );
    }

    #[test]
    fn same_database_compares_postgres_urls_too() {
        assert!(
            same_database(
                "postgres://reader@db/shop",
                "postgresql://root:secret@db:5432/shop"
            ),
            "5432 is Postgres's default port, and both schemes mean Postgres"
        );
        assert!(
            same_database("postgres://shop@db", "postgres://db/shop"),
            "without a database in the URL, Postgres uses the user's name"
        );
        assert!(!same_database(
            "postgres://db/shop",
            "postgres://db/shop_dev"
        ));
        assert!(
            !same_database("postgres://db:3306/shop", "mysql://db:3306/shop"),
            "a MySQL database and a Postgres one are never the same"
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
            let shown = render(&error);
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
        let shown = render(&error);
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
