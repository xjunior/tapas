//! Runs a whole extraction: connects to the source, extracts, and writes the output.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};
use flate2::Compression;
use flate2::write::GzEncoder;
use futures_util::{StreamExt, TryStreamExt, stream};

use crate::activity::Phase;
use crate::board::Board;
use crate::config::Config;
use crate::endpoint::{Endpoint, Side};
use crate::explain::{Scan, report};
use crate::extract::{self, Options};
use crate::init;
use crate::interrupt::{CtrlC, Interrupted};
use crate::lint::schema_warnings;
use crate::output::{Create, Outcome, Output, OutputStopped, Sink, Transaction};
use crate::plan::{ForeignKey, Plan};
use crate::report::{self, Kept, NoTables, Note, SanitizeProgress, Step, TwoFailures};
use crate::rewrite::{Mode, Session, groups, script, slice_ends, slicing_key, table_work};
use crate::sanitize::{Sanitizer, Seed, followed_columns};
use crate::since::Since;
use crate::source::Source;
use crate::sql::{self, Dialect};
use crate::target_tables::{self, Destination};
use crate::tui::Tui;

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
        connections,
        output,
        options,
        None,
        Screen::Off,
    )
    .await
}

/// Asks the source how it would run each query of `plan` that needs no values from a parent, and
/// returns a report of the ones that scan a whole table, largest estimate first. It plans the
/// queries and never runs them, so it reads no rows. Explains up to `connections` queries at once.
///
/// # Panics
///
/// Never.
pub async fn explain(plan: &Plan, source_url: &str, connections: usize) -> Result<String> {
    let dialect = dialect_of(source_url, "source")?;
    let explainable = plan.explain_queries(dialect);
    let source = Source::try_new(dialect, source_url, connections)?;
    let explained: Result<Vec<Option<u64>>> = stream::iter(&explainable.queries)
        .map(|query| async {
            source
                .explain(&query.sql)
                .await
                .with_context(|| format!("explaining {}", query.origin))
        })
        .buffered(connections.max(1))
        .try_collect()
        .await;
    source.disconnect().await;

    let mut scans = Vec::new();
    for (query, rows) in explainable.queries.iter().zip(explained?) {
        if let Some(rows) = rows {
            scans.push(Scan {
                origin: query.origin.clone(),
                rows,
                sql: String::from_utf8_lossy(&query.sql).into_owned(),
            });
        }
    }
    Ok(report(
        explainable.queries.len(),
        scans,
        explainable.needing_values,
    ))
}

/// Estimates how many rows each table adds to the sample `plan` describes, from the source's
/// catalog statistics and, for a `since` limit on MySQL, the optimizer's estimate. Reads no rows.
/// Returns what `tapas plan --source` prints. Explains up to `connections` queries at once.
pub async fn forecast(plan: &Plan, source_url: &str, connections: usize) -> Result<String> {
    let dialect = dialect_of(source_url, "source")?;
    let source = Source::try_new(dialect, source_url, connections)?;
    let schema = source.schema().await;
    let optimizer = match (&schema, dialect) {
        (Ok(_), Dialect::MySql) => since_estimates(plan, &source, connections).await,
        // Postgres has nothing to say about a `since` query, so its forecast is an upper bound.
        (Ok(_), Dialect::Postgres) | (Err(_), _) => Ok(BTreeMap::new()),
    };
    source.disconnect().await;
    let estimated = crate::forecast::estimate(plan, &schema?, &optimizer?);
    Ok(crate::forecast::report(&estimated))
}

/// Asks the MySQL `source` how many rows each `since` query of `plan` that needs no values from
/// a parent would return, by the sampler's origin. A query it has no estimate for is left out.
async fn since_estimates(
    plan: &Plan,
    source: &Source,
    connections: usize,
) -> Result<BTreeMap<String, u64>> {
    let windowed = |origin: &str| {
        plan.samplers.iter().any(|sampler| {
            sampler.origin == origin
                && plan
                    .since
                    .is_some_and(|since| since.narrows(sampler.since_columns()))
        })
    };
    let queries = plan.explain_queries(Dialect::MySql).queries;
    let estimates: Vec<(String, Option<u64>)> = stream::iter(queries.iter())
        .filter(|query| std::future::ready(windowed(&query.origin)))
        .map(|query| async {
            let rows = source
                .estimated_rows(&query.sql)
                .await
                .with_context(|| format!("estimating {}", query.origin))?;
            Ok::<_, anyhow::Error>((query.origin.clone(), rows))
        })
        .buffered(connections.max(1))
        .try_collect()
        .await?;
    Ok(estimates
        .into_iter()
        .filter_map(|(origin, rows)| Some((origin, rows?)))
        .collect())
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

async fn run_on(
    plan: Plan,
    source_url: &str,
    connections: usize,
    output: &Output,
    options: Options,
    board: Option<Arc<Board>>,
    screen: Screen,
) -> Result<BTreeMap<String, u64>> {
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

    let source = Source::try_new(dialect, source_url, connections)?;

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
    let destination = match output {
        Output::File(_) => Destination::File,
        Output::Database(_) => Destination::Database,
    };
    // A writer that fails closes its queue. Watching for that stops the run at once, even while
    // every query is still busy on the source and has nothing to send yet.
    let watch = sender.clone();
    // Before the first row, so every table is ready for it.
    let prepared = tokio::select! {
        prepared = target_tables::prepare(
            &source, &tables, options.create, options.truncate, destination, &sender,
        ) => prepared,
        () = interrupt.first() => Err(Interrupted.into()),
        () = watch.closed() => Err(OutputStopped.into()),
    };
    let extracted = match prepared {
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
    match (output, options.transaction, dialect) {
        (Output::File(path), _, _) => Kept::File(path.display().to_string()),
        (Output::Database(_), Transaction::Table, _) => Kept::Committed(committed),
        // MySQL commits a DROP, CREATE or TRUNCATE at once, whatever the transaction.
        (Output::Database(_), Transaction::Run, Dialect::MySql) if made_tables => {
            Kept::PreparedTables
        }
        (Output::Database(_), Transaction::Run, Dialect::MySql | Dialect::Postgres) => {
            Kept::Nothing
        }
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

/// Returns the foreign keys between tables of the database at `source_url`, which
/// [`Plan::try_new_with_foreign_keys`] turns into references.
pub async fn foreign_keys(source_url: &str) -> Result<Vec<ForeignKey>> {
    let dialect = dialect_of(source_url, "source")?;
    let source = Source::try_new(dialect, source_url, 1)?;
    let keys = source.foreign_keys().await;
    source.disconnect().await;
    keys
}

/// Reads the tables of the database at `source_url` from its catalogs, never a row, and returns
/// the warnings [`schema_warnings`] finds for `plan`. `foreign_keys` are the ones the plan was made
/// with: none when it doesn't follow them.
pub async fn lint_source(
    plan: &Plan,
    source_url: &str,
    foreign_keys: &[ForeignKey],
) -> Result<Vec<String>> {
    let dialect = dialect_of(source_url, "source")?;
    let source = Source::try_new(dialect, source_url, 1)?;
    let schema = source.schema().await;
    source.disconnect().await;
    Ok(schema_warnings(plan, &schema?, foreign_keys))
}

/// Reads the tables of the database at `source_url` from its catalogs, never a row, drafts a
/// config for them with [`init::draft`], and writes it to `output`, or to stdout without one.
/// Returns how many tables the draft covers.
///
/// # Errors
///
/// Fails before it connects when `output` exists and `overwrite` is false, and fails when the
/// source has no tables or the file can't be written.
pub async fn init_config(
    source_url: &str,
    output: Option<&Path>,
    overwrite: bool,
) -> Result<usize> {
    if let Some(path) = output
        && !overwrite
        && path
            .try_exists()
            .with_context(|| format!("looking for {}", path.display()))?
    {
        bail!(
            "{} already exists; pass --force to overwrite it",
            path.display()
        );
    }
    let dialect = dialect_of(source_url, "source")?;
    let source = Source::try_new(dialect, source_url, 1)?;
    let endpoint = source.endpoint().clone();
    let schema = source.schema().await;
    source.disconnect().await;
    let schema = schema?;
    if schema.tables.is_empty() {
        return Err(NoTables {
            side: Side::Source,
            endpoint,
            task: "sample",
        }
        .into());
    }
    let text = init::draft(&schema, dialect)?;
    match output {
        Some(path) => {
            let mut options = OpenOptions::new();
            options.write(true);
            if overwrite {
                options.create(true).truncate(true);
            } else {
                // Not `create`: a file that appeared since the check above is not overwritten.
                options.create_new(true);
            }
            options
                .open(path)
                .and_then(|mut file| file.write_all(text.as_bytes()))
                .with_context(|| format!("writing {}", path.display()))?;
        }
        None => io::stdout()
            .write_all(text.as_bytes())
            .context("writing the config")?,
    }
    Ok(schema.tables.len())
}

/// What every subcommand but `init` starts from: the plan, and the foreign keys it was made with.
#[derive(Debug)]
pub struct Prepared {
    /// The plan the configs and the source's foreign keys make.
    pub plan: Plan,
    /// The source's foreign keys, empty when the plan doesn't follow them or can't read them.
    pub foreign_keys: Vec<ForeignKey>,
    /// Whether the plan follows foreign keys but there was no source to read them from.
    pub foreign_keys_unread: bool,
}

/// Reads the configs, and the foreign keys of `source` unless they are turned off, and plans.
///
/// # Errors
///
/// Fails when a config is invalid, the source's foreign keys can't be read, or the plan has an
/// error.
pub async fn prepare(
    configs: &[String],
    since: Option<Since>,
    disable_foreign_keys: bool,
    source: Option<&str>,
) -> Result<Prepared> {
    let config = Config::load(configs)?;
    let mut foreign_keys = Vec::new();
    let mut foreign_keys_unread = false;
    if follows_foreign_keys(disable_foreign_keys, config.foreign_keys) {
        match source {
            Some(source) => foreign_keys = self::foreign_keys(source).await?,
            // Only `plan` and `validate` run without a source.
            None => foreign_keys_unread = true,
        }
    }
    let plan = Plan::try_new_with_foreign_keys(config, since, &foreign_keys)?;
    Ok(Prepared {
        plan,
        foreign_keys,
        foreign_keys_unread,
    })
}

/// Returns whether to follow the source's foreign keys: always, unless the command line or the
/// config turns it off.
#[must_use]
fn follows_foreign_keys(disabled: bool, config: Option<bool>) -> bool {
    !disabled && config.unwrap_or(true)
}

/// Prints each of `tips` to stderr as a warning.
fn print_warnings(tips: &[String]) {
    for tip in tips {
        eprintln!("warning: {tip}");
    }
}

/// Returns the error that `strict` raises for `warnings` warnings, or `None` when there are none.
#[must_use]
fn strict_error(warnings: usize) -> Option<String> {
    match warnings {
        0 => None,
        1 => Some("--strict: 1 warning found".to_string()),
        count => Some(format!("--strict: {count} warnings found")),
    }
}

/// Prints the plan's warnings, and the source's schema warnings when there is a `source`, to
/// stderr, then a summary to stdout. With `strict`, any warning is an error.
///
/// # Errors
///
/// Fails when the schema can't be read, or on a warning with `strict`.
pub async fn validate_command(
    prepared: &Prepared,
    source: Option<&str>,
    strict: bool,
) -> Result<()> {
    let plan = &prepared.plan;
    let mut tips = plan.warnings();
    if let Some(source) = source {
        tips.extend(lint_source(plan, source, &prepared.foreign_keys).await?);
    }
    print_warnings(&tips);
    if strict && let Some(error) = strict_error(tips.len()) {
        bail!(error);
    }
    println!(
        "valid: {} tables, {} samplers",
        plan.tables.len(),
        plan.samplers.len()
    );
    Ok(())
}

/// Prints the plan, written for the dialect of `source`, or MySQL without one. With a source it
/// also prints the forecast, with `explain_queries` the ones that scan a whole table, and the schema
/// warnings to stderr.
///
/// # Errors
///
/// Fails when the source's URL has no known scheme or the source can't be asked.
///
/// # Panics
///
/// Panics if `explain_queries` is set without a `source`.
pub async fn plan_command(
    prepared: &Prepared,
    source: Option<&str>,
    explain_queries: bool,
    connections: usize,
) -> Result<()> {
    let plan = &prepared.plan;
    let dialect = match source {
        Some(url) => {
            Dialect::from_url(url).context("--source must start with mysql:// or postgres://")?
        }
        None => Dialect::MySql,
    };
    if prepared.foreign_keys_unread {
        println!("foreign keys: not read, since --source wasn't given");
    }
    print!("{}", plan.describe(dialect));
    if explain_queries {
        let source = source.expect("--explain needs --source");
        println!();
        print!("{}", explain(plan, source, connections).await?);
    }
    if let Some(source) = source {
        println!();
        print!("{}", forecast(plan, source, connections).await?);
        print_warnings(&lint_source(plan, source, &prepared.foreign_keys).await?);
    }
    Ok(())
}

/// Extracts the sample into `output`, with the progress screen when `tui` is set, then prints how
/// many rows each table got and how long the whole command took since `started`.
///
/// # Errors
///
/// Fails when the run does.
pub async fn run_command(
    plan: Plan,
    source: &str,
    connections: usize,
    output: &Output,
    options: Options,
    tui: bool,
    started: Instant,
) -> Result<()> {
    let rows = if tui {
        run_with_tui(plan, source, connections, output, options).await?
    } else {
        run(plan, source, connections, output, options).await?
    };

    let total: u64 = rows.values().sum();
    eprintln!();
    for (table, count) in &rows {
        eprintln!("{count:>12}  {table}");
    }
    eprintln!(
        "{total:>12}  rows in {:.2}s -> {output}",
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

/// What `sanitize_command` did.
#[derive(Debug, Clone, PartialEq)]
pub struct Sanitized {
    /// The tables it sanitized, or wrote the statements for.
    pub tables: Vec<String>,
    /// The tables a past run already sanitized, which this one left alone.
    pub already_done: Vec<String>,
}

/// Sanitizes the database at `target` with the rules of `configs`: every table they cover, whole,
/// with no sampling. `mode` says whether to run the `UPDATE`s, print them, or write them to a
/// script. With `commit_each_table` each table commits as it finishes, and a re-run skips the
/// tables already done; otherwise nothing commits until every table worked. Cuts a table with a
/// whole-number primary key into slices of `slice_rows` rows.
///
/// # Errors
///
/// Fails when a config is invalid, the rules don't fit the database's columns, a statement fails,
/// or the file can't be written.
pub async fn sanitize_command(
    configs: &[String],
    target: &str,
    mode: &Mode,
    commit_each_table: bool,
    slice_rows: u64,
) -> Result<Sanitized> {
    let config = Config::load_rules(configs)?;
    let dialect = dialect_of(target, "--target")?;
    // Read like a source, but it is the target: its errors say so.
    let source = Source::try_new_with_side(Side::Target, dialect, target, 1)?;
    let endpoint = source.endpoint().clone();
    let schema = source.schema().await?;
    let names: Vec<&str> = schema
        .tables
        .keys()
        .map(String::as_str)
        .filter(|name| *name != sql::DONE_TABLE)
        .collect();
    if names.is_empty() {
        source.disconnect().await;
        return Err(NoTables {
            side: Side::Target,
            endpoint,
            task: "sanitize",
        }
        .into());
    }
    let columns = source.columns(&names).await?;
    source.disconnect().await;

    // A typo in a table's name would leave its columns unsanitized, so it stops the run.
    for (table, rules) in &config.sanitize.tables {
        if let Some(rule) = rules.first()
            && !columns.contains_key(table)
        {
            bail!(
                "{}: sanitize.tables.{table}: the target ({endpoint}) has no table {table}",
                rule.file
            );
        }
    }
    let followed = followed_columns(&config.samplers, &schema.foreign_keys);
    let sanitizer = Sanitizer::try_new_for(
        &config.sanitize,
        names.iter().copied(),
        |table| {
            followed
                .get(table)
                .map(|columns| columns.iter().map(String::as_str).collect())
                .unwrap_or_default()
        },
        &columns,
        dialect,
        Seed::random(),
    )?;

    let mut session = Session::connect(dialect, target).await?;
    let mut done = BTreeSet::new();
    if matches!(mode, Mode::Apply { .. }) {
        session
            .execute(&sql::create_done_table(dialect), Step::CreatingDoneTable)
            .await?;
        let found = session
            .column_of(&sql::done_tables_query(dialect), Step::ReadingDone)
            .await?;
        done.extend(found);
    }
    let mut work = Vec::new();
    let mut already_done = Vec::new();
    for table in sanitizer.tables() {
        if done.contains(table) {
            already_done.push(table.to_string());
            continue;
        }
        let assignments = sanitizer.assignments(table);
        let sets: Vec<(&str, &str)> = assignments
            .iter()
            .map(|assignment| (assignment.column.as_str(), assignment.expression.as_str()))
            .collect();
        let source_table = &schema.tables[table];
        let key = slicing_key(&source_table.primary_key, &source_table.columns);
        let ends = match key {
            Some(key) => slice_ends(&mut session, dialect, table, key, slice_rows).await?,
            None => Vec::new(),
        };
        work.push(table_work(dialect, table, &sets, key, &ends));
    }

    match mode {
        Mode::Apply { secret } => {
            // The step, not the statement, names what failed: the statement holds the secret.
            session
                .execute(&sql::set_secret(dialect, secret), Step::SettingSecret)
                .await?;
            let mut committed = Vec::new();
            for group in groups(&work, commit_each_table) {
                if let Err(error) = session.transaction(dialect, &group).await {
                    let progress = SanitizeProgress {
                        committed,
                        each_table: commit_each_table,
                    };
                    return Err(report::note(error, Note::Sanitize(progress)));
                }
                committed.extend(group.iter().map(|table| table.table.clone()));
            }
        }
        Mode::DryRun => print!("{}", script(dialect, &work, commit_each_table)),
        Mode::File(path) => write_script(path, &script(dialect, &work, commit_each_table))?,
    }
    Ok(Sanitized {
        tables: work.into_iter().map(|table| table.table).collect(),
        already_done,
    })
}

/// Writes `text` to `path`, gzipped when it ends in `.gz`.
fn write_script(path: &Path, text: &str) -> Result<()> {
    let file = File::create(path).with_context(|| format!("creating {}", path.display()))?;
    let written = if path.extension().is_some_and(|extension| extension == "gz") {
        let mut encoder = GzEncoder::new(file, Compression::default());
        encoder
            .write_all(text.as_bytes())
            .and_then(|()| encoder.finish().map(drop))
    } else {
        let mut file = file;
        file.write_all(text.as_bytes())
    };
    written.with_context(|| format!("writing {}", path.display()))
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

/// Returns the dialect of the database at `url`, the `what` URL, or says which schemes work.
fn dialect_of(url: &str, what: &str) -> Result<Dialect> {
    match Dialect::from_url(url) {
        Some(dialect) => Ok(dialect),
        None => bail!("the {what} URL must start with mysql:// or postgres://"),
    }
}

/// Returns whether two URLs point at the same database on the same server.
#[must_use]
fn same_database(first: &str, second: &str) -> bool {
    match (Endpoint::parse(first), Endpoint::parse(second)) {
        (Some(first), Some(second)) => first.is_same_database(&second),
        (None, _) | (_, None) => false,
    }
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
    fn the_command_line_and_the_config_can_each_turn_foreign_keys_off() {
        assert!(follows_foreign_keys(false, None), "on by default");
        assert!(follows_foreign_keys(false, Some(true)));
        assert!(
            !follows_foreign_keys(false, Some(false)),
            "the config turns it off"
        );
        assert!(
            !follows_foreign_keys(true, None),
            "the command line turns it off"
        );
        assert!(
            !follows_foreign_keys(true, Some(true)),
            "the command line wins over the config"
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
    fn strict_counts_the_warnings() {
        assert_eq!(strict_error(0), None);
        assert_eq!(
            strict_error(1).as_deref(),
            Some("--strict: 1 warning found")
        );
        assert_eq!(
            strict_error(3).as_deref(),
            Some("--strict: 3 warnings found")
        );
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
