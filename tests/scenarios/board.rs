//! A progress board follows a real run: every sampler ends done, and its counters match the rows
//! that landed in the target. The activity follows the queries and the writer.

use std::fmt::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{env, fs, process};

use anyhow::Result;
use tapas::output::Transaction;
use tapas::progress::activity::{Commits, Phase, QueryState, Snapshot};
use tapas::progress::board::{Board, SamplerProgress, State, Summary};
use tapas::{Config, Options, Output, Plan, SamplerId};

use super::Database;
use super::wait_for::wait_for;

const SCHEMA: &str = "
CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(100), manager_id BIGINT);
CREATE TABLE orders (id BIGINT PRIMARY KEY, user_id BIGINT NOT NULL);
";

// User 4 reports to 3, 3 to 2, and 2 to 1. The orders are of users 3 and 4.
const SEED: &str = "
INSERT INTO users VALUES (1, 'ana', NULL), (2, 'bo', 1), (3, 'cy', 2), (4, 'di', 3);
INSERT INTO orders VALUES (10, 4), (20, 4), (30, 3), (31, 3);
";

const SAMPLERS: &str = "
samplers:
  - table: orders
    limit: all
    deps:
      user_id: users.id
  - table: users
    deps:
      manager_id: users.id
";

pub async fn the_board_counts_every_sampler_and_the_rows_it_wrote<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    D::create(&base, "tapas_progress_source", SCHEMA)
        .await?
        .execute(SEED)
        .await?;
    D::create(&base, "tapas_progress_target", SCHEMA).await?;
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

    D::drop_database(&base, "tapas_progress_source").await?;
    D::drop_database(&base, "tapas_progress_target").await
}

pub async fn a_cycle_reports_its_rounds_and_ends_done<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    // Employee 1 has no manager, and every other one reports to half its id.
    let schema = "CREATE TABLE employees (id BIGINT PRIMARY KEY, manager_id BIGINT NULL);";
    let mut seed = String::from("INSERT INTO employees VALUES (1, NULL)");
    for id in 2..=50 {
        write!(seed, ", ({id}, {})", id / 2)?;
    }
    D::create(&base, "tapas_progress_cycle_source", schema)
        .await?
        .execute(&seed)
        .await?;
    D::create(&base, "tapas_progress_cycle_target", schema).await?;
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

    D::drop_database(&base, "tapas_progress_cycle_source").await?;
    D::drop_database(&base, "tapas_progress_cycle_target").await
}

pub async fn the_activity_shows_a_query_while_the_source_holds_it_and_none_once_the_run_is_over<
    D: Database,
>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    D::create(
        &base,
        "tapas_activity_source",
        "CREATE TABLE users (id BIGINT PRIMARY KEY); INSERT INTO users VALUES (1);",
    )
    .await?;
    // The row still comes back, after the source held the query for 2 seconds.
    let samplers = format!(
        "samplers:\n  - table: users\n    limit: all\n    where: {}\n",
        D::sleep(2.0)
    );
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
    D::drop_database(&base, "tapas_activity_source").await
}

/// Runs `SAMPLERS` over `SEED` into `output`, and returns what the activity ended with next to the
/// board's counters.
async fn activity_of_a_run<D: Database>(
    base: &str,
    name: &str,
    output: &Output,
    transaction: Transaction,
) -> Result<(Snapshot, Vec<SamplerProgress>)> {
    let source = format!("tapas_activity_{name}_source");
    D::create(base, &source, SCHEMA)
        .await?
        .execute(SEED)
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
    D::drop_database(base, &source).await?;
    Ok((board.activity().snapshot(Instant::now()), board.snapshot()))
}

/// A database called `tapas_activity_{name}_target` that has `SCHEMA`.
async fn empty_target<D: Database>(base: &str, name: &str) -> Result<Output> {
    let target = format!("tapas_activity_{name}_target");
    D::create(base, &target, SCHEMA).await?;
    Ok(Output::Database(format!("{base}/{target}")))
}

pub async fn the_activity_counts_the_rows_the_writer_ran_and_says_when_a_target_commits<
    D: Database,
>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    for (name, transaction, commits) in [
        ("table", Transaction::Table, Commits::PerTable),
        ("run", Transaction::Run, Commits::AtTheEnd),
    ] {
        let target = empty_target::<D>(&base, name).await?;
        let (seen, progress) = activity_of_a_run::<D>(&base, name, &target, transaction).await?;

        // In plan order: the 4 orders, none for the sampler of users, which only declares deps,
        // the 2 users the orders name, and the 2 managers the cycle brings.
        assert_eq!(
            seen.landed,
            [4, 0, 2, 2],
            "{name}: the rows the writer ran for each sampler: {seen:?}"
        );
        let queued: Vec<u64> = progress.iter().map(|sampler| sampler.written).collect();
        assert_eq!(
            seen.landed, queued,
            "{name}: every row the extraction handed over landed: {seen:?}"
        );
        assert_eq!(seen.writer.commits, commits, "{name}: {seen:?}");
        let last = seen
            .writer
            .last_commit
            .unwrap_or_else(|| panic!("{name}: the target committed: {seen:?}"));
        assert!(last.took < Duration::from_secs(30), "{name}: {last:?}");
        assert_eq!(
            seen.writer.busy, None,
            "{name}: the writer ends idle: {seen:?}"
        );
    }

    let sample = env::temp_dir().join(format!("tapas-activity-landed-{}.sql", process::id()));
    let (seen, progress) = activity_of_a_run::<D>(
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
    for name in ["table", "run"] {
        D::drop_database(&base, &format!("tapas_activity_{name}_target")).await?;
    }
    Ok(())
}

pub async fn the_heartbeat_names_the_writer_until_the_output_finishes<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let (source, target) = ("tapas_heartbeat_source", "tapas_heartbeat_target");
    D::create(
        &base,
        source,
        "CREATE TABLE users (id BIGINT PRIMARY KEY); INSERT INTO users VALUES (1);",
    )
    .await?;
    // Another session holds an uncommitted user 1, so the writer's INSERT waits for it after the
    // extraction has handed over its only statement and ended.
    let mut blocker =
        D::create(&base, target, "CREATE TABLE users (id BIGINT PRIMARY KEY);").await?;
    blocker
        .execute("BEGIN; INSERT INTO users VALUES (1)")
        .await?;
    let mut watcher = D::connect(&base).await?;

    let plan = Plan::try_new(
        "samplers:\n  - table: users\n    limit: all\n".parse()?,
        None,
    )?;
    let board = Arc::new(Board::new_with_samplers(plan.samplers.len()));
    board.capture_log();
    let options = Options {
        transaction: Transaction::Run,
        heartbeat: Duration::from_millis(100),
        ..Options::default()
    };
    let source_url = format!("{base}/{source}");
    let output = Output::Database(format!("{base}/{target}"));
    let run = tapas::command::run_with_board(
        plan,
        &source_url,
        1,
        &output,
        options,
        Some(Arc::clone(&board)),
    );
    let release = async {
        wait_for(&mut watcher, &D::lock_waits(target), |waiting| waiting > 0).await?;
        // Several heartbeats long.
        tokio::time::sleep(Duration::from_millis(600)).await;
        blocker.execute("ROLLBACK").await
    };
    let (run, released) = tokio::join!(run, release);
    released?;
    run?;

    let log = board.take_log();
    assert!(
        log.iter()
            .any(|line| line
                .contains("] still running: 0 queries in flight; writer: one statement for")),
        "the heartbeat goes on while only the writer works: {log:#?}"
    );

    drop((blocker, watcher));
    D::drop_database(&base, source).await?;
    D::drop_database(&base, target).await
}
