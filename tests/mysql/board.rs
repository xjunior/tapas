//! A progress board follows a real run: every sampler ends done, and its counters match the rows
//! that landed in the target.

use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{env, fs, process};

use anyhow::Result;
use mysql_async::prelude::Queryable;
use tapas::output::Transaction;
use tapas::progress::activity::{Commits, Phase, QueryState, Snapshot};
use tapas::progress::board::{Board, SamplerProgress, State, Summary};
use tapas::{Config, Options, Output, Plan, SamplerId};

use super::support::{connect, url};

const SCHEMA: &str = "
CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(100));
CREATE TABLE orders (id BIGINT PRIMARY KEY, user_id BIGINT NOT NULL);
";

const SEED: &str = "
INSERT INTO users VALUES (1, 'ana'), (2, 'bo'), (3, 'cy');
INSERT INTO orders VALUES (10, 1), (20, 2), (30, 3), (31, 3);
";

const SAMPLERS: &str = "
samplers:
  - table: orders
    limit: all
    deps:
      user_id: users.id
";

#[tokio::test(flavor = "multi_thread")]
async fn the_board_counts_every_sampler_and_the_rows_it_wrote() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let mut connection = connect(&base).await?;
    for (database, seed) in [("source", SEED), ("target", "")] {
        connection
            .query_drop(format!(
                "DROP DATABASE IF EXISTS tapas_progress_{database}; \
                 CREATE DATABASE tapas_progress_{database}; USE tapas_progress_{database}; \
                 {SCHEMA} {seed}"
            ))
            .await?;
    }
    let plan = Plan::try_new(SAMPLERS.parse::<Config>()?, None)?;
    let board = Arc::new(Board::new_with_samplers(plan.samplers.len()));
    board.capture_log();

    let rows = tapas::command::run_with_board(
        plan.clone(),
        &format!("{base}/tapas_progress_source"),
        2,
        &Output::Database(format!("{base}/tapas_progress_target")),
        Options::default(),
        Some(Arc::clone(&board)),
    )
    .await?;

    let snapshot = board.snapshot();
    // Samplers that only declare deps take no rows, so no table lists them.
    let extracting: Vec<SamplerId> = plan
        .tables
        .values()
        .flat_map(|table| table.samplers.iter().copied())
        .collect();
    let total = Summary::of(&snapshot, &extracting);
    assert_eq!(
        total.fraction,
        Some(1.0),
        "every sampler ends done: {snapshot:?}"
    );
    assert!(
        extracting
            .iter()
            .all(|&index| snapshot[index.index()].state == State::Done),
        "every sampler ends done: {snapshot:?}"
    );
    assert_eq!(
        total.written,
        rows.values().sum::<u64>(),
        "the board counts the rows the run reports"
    );
    assert!(
        total.returned >= total.written,
        "queries return at least what is written"
    );
    for (table, plan_table) in &plan.tables {
        let table_total = Summary::of(&snapshot, &plan_table.samplers);
        if !plan_table.samplers.is_empty() {
            assert_eq!(
                table_total.written, rows[table],
                "{table}'s samplers wrote its rows"
            );
        }
    }

    let log = board.take_log();
    assert!(
        log.iter()
            .any(|line| line.ends_with("orders: done, 4 rows")),
        "the run's log lines land on the board, not on the terminal: {log:?}"
    );

    connection
        .query_drop("DROP DATABASE tapas_progress_source; DROP DATABASE tapas_progress_target")
        .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cycle_reports_its_rounds_and_ends_done() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let mut connection = connect(&base).await?;
    connection
        .query_drop(
            "DROP DATABASE IF EXISTS tapas_progress_cycle_source; \
             DROP DATABASE IF EXISTS tapas_progress_cycle_target; \
             CREATE DATABASE tapas_progress_cycle_source; \
             CREATE DATABASE tapas_progress_cycle_target; \
             USE tapas_progress_cycle_source; \
             CREATE TABLE employees (id BIGINT PRIMARY KEY, manager_id BIGINT NULL); \
             INSERT INTO employees \
               WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 50) \
               SELECT i, IF(i = 1, NULL, i DIV 2) FROM n; \
             USE tapas_progress_cycle_target; \
             CREATE TABLE employees (id BIGINT PRIMARY KEY, manager_id BIGINT NULL);",
        )
        .await?;
    let samplers = "
samplers:
  - table: employees
    limit: all
    where: id = 40
    deps:
      manager_id: employees.id
";
    let plan = Plan::try_new(samplers.parse::<Config>()?, None)?;
    let board = Arc::new(Board::new_with_samplers(plan.samplers.len()));

    let rows = tapas::command::run_with_board(
        plan.clone(),
        &format!("{base}/tapas_progress_cycle_source"),
        2,
        &Output::Database(format!("{base}/tapas_progress_cycle_target")),
        Options::default(),
        Some(Arc::clone(&board)),
    )
    .await?;

    assert_eq!(rows["employees"], 6, "40, then each manager up to 1");
    let snapshot = board.snapshot();
    let sampler = &plan.tables["employees"].samplers;
    for &index in sampler {
        assert_eq!(
            snapshot[index.index()].state,
            State::Done,
            "the cycle ends its samplers: {snapshot:?}"
        );
    }
    let rounds = sampler
        .iter()
        .map(|&index| snapshot[index.index()].round)
        .max();
    assert!(
        rounds >= Some(2),
        "a chain of managers takes several rounds: {snapshot:?}"
    );

    connection
        .query_drop(
            "DROP DATABASE tapas_progress_cycle_source; DROP DATABASE tapas_progress_cycle_target",
        )
        .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_activity_shows_a_query_while_the_source_holds_it_and_none_once_the_run_is_over()
-> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let mut connection = connect(&base).await?;
    connection
        .query_drop(
            "DROP DATABASE IF EXISTS tapas_activity_source; \
             CREATE DATABASE tapas_activity_source; USE tapas_activity_source; \
             CREATE TABLE users (id BIGINT PRIMARY KEY); INSERT INTO users VALUES (1);",
        )
        .await?;
    // SLEEP returns 0, so the row still comes back, after the source held the query for 2 seconds.
    let samplers = "samplers:\n  - table: users\n    limit: all\n    where: SLEEP(2) = 0\n";
    let plan = Plan::try_new(samplers.parse::<Config>()?, None)?;
    let board = Arc::new(Board::new_with_samplers(plan.samplers.len()));
    let sample = env::temp_dir().join(format!("tapas-activity-{}.sql", process::id()));
    let source = format!("{base}/tapas_activity_source");

    let output = Output::File(sample.clone());
    let run = tapas::command::run_with_board(
        plan,
        &source,
        2,
        &output,
        Options::default(),
        Some(Arc::clone(&board)),
    );
    let watch = async {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let seen = board.activity().snapshot(Instant::now());
            if let Some(query) = seen
                .in_flight
                .iter()
                .find(|query| query.state == QueryState::Running)
            {
                return Some((seen.phase, *query));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        None
    };
    let (run, seen) = tokio::join!(run, watch);
    run?;

    let (phase, query) = seen.expect("the query shows as running while the source holds it");
    assert_eq!(phase, Phase::Extracting);
    assert_eq!(
        (query.sampler, query.chunk, query.of),
        (SamplerId::new(0), 0, 1)
    );
    assert_eq!(query.rows, 0, "the source hasn't sent a row yet");

    let done = board.activity().snapshot(Instant::now());
    assert!(
        done.in_flight.is_empty(),
        "nothing is in flight once the run is over: {done:?}"
    );
    assert_eq!(done.finished, 1);
    assert_eq!(done.phase, Phase::Finishing, "the run ends finishing");
    assert_eq!(done.slowest.len(), 1, "{done:?}");
    assert!(
        done.slowest[0].took >= Duration::from_secs(2),
        "it took as long as the source held it: {done:?}"
    );
    assert_eq!(done.slowest[0].rows, 1);
    assert!(
        done.writer.written >= 1,
        "the writer counts the statements it ran: {done:?}"
    );

    fs::remove_file(&sample)?;
    connection
        .query_drop("DROP DATABASE tapas_activity_source")
        .await?;
    Ok(())
}

/// Runs `SAMPLERS` over `SEED` into `output`, and returns what the activity ended with next to the
/// board's counters.
async fn activity_of_a_run(
    base: &str,
    name: &str,
    output: &Output,
    transaction: Transaction,
) -> Result<(Snapshot, Vec<SamplerProgress>)> {
    let source = format!("tapas_activity_{name}_source");
    let mut connection = connect(base).await?;
    connection
        .query_drop(format!(
            "DROP DATABASE IF EXISTS {source}; CREATE DATABASE {source}; USE {source}; \
             {SCHEMA} {SEED}"
        ))
        .await?;
    let plan = Plan::try_new(SAMPLERS.parse::<Config>()?, None)?;
    let board = Arc::new(Board::new_with_samplers(plan.samplers.len()));
    let options = Options {
        transaction,
        ..Options::default()
    };
    tapas::command::run_with_board(
        plan,
        &format!("{base}/{source}"),
        2,
        output,
        options,
        Some(Arc::clone(&board)),
    )
    .await?;
    connection
        .query_drop(format!("DROP DATABASE {source}"))
        .await?;
    Ok((board.activity().snapshot(Instant::now()), board.snapshot()))
}

/// A database called `tapas_activity_{name}_target` that has `SCHEMA`.
async fn empty_target(base: &str, name: &str) -> Result<Output> {
    let target = format!("tapas_activity_{name}_target");
    connect(base)
        .await?
        .query_drop(format!(
            "DROP DATABASE IF EXISTS {target}; CREATE DATABASE {target}; USE {target}; {SCHEMA}"
        ))
        .await?;
    Ok(Output::Database(format!("{base}/{target}")))
}

#[tokio::test(flavor = "multi_thread")]
async fn the_activity_counts_the_rows_the_writer_ran_and_says_when_a_target_commits() -> Result<()>
{
    let Some(base) = url() else {
        return Ok(());
    };
    let per_table = empty_target(&base, "table").await?;
    let (seen, progress) =
        activity_of_a_run(&base, "table", &per_table, Transaction::Table).await?;

    let queued: Vec<u64> = progress.iter().map(|sampler| sampler.written).collect();
    assert_eq!(
        seen.landed, queued,
        "every row the extraction handed over landed: {seen:?}"
    );
    assert_eq!(seen.writer.commits, Commits::PerTable);
    let last = seen.writer.last_commit.expect("a table committed");
    assert!(last.took < Duration::from_secs(30), "{last:?}");
    assert_eq!(seen.writer.busy, None, "the writer ends idle: {seen:?}");

    let at_the_end = empty_target(&base, "run").await?;
    let (seen, _) = activity_of_a_run(&base, "run", &at_the_end, Transaction::Run).await?;
    assert_eq!(seen.writer.commits, Commits::AtTheEnd);
    assert!(
        seen.writer.last_commit.is_some(),
        "it committed once: {seen:?}"
    );

    let sample = env::temp_dir().join(format!("tapas-activity-landed-{}.sql", process::id()));
    let (seen, progress) = activity_of_a_run(
        &base,
        "file",
        &Output::File(sample.clone()),
        Transaction::Table,
    )
    .await?;
    assert_eq!(seen.writer.commits, Commits::Never, "a file has no commit");
    assert_eq!(seen.writer.last_commit, None);
    assert_eq!(
        seen.landed.iter().sum::<u64>(),
        progress.iter().map(|sampler| sampler.written).sum::<u64>(),
        "the file writer counts rows too: {seen:?}"
    );

    fs::remove_file(&sample)?;
    let mut connection = connect(&base).await?;
    for database in ["table_target", "run_target"] {
        connection
            .query_drop(format!("DROP DATABASE tapas_activity_{database}"))
            .await?;
    }
    Ok(())
}
