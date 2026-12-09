//! A writer that falls behind must not stop waiting tables from starting, and every checkpoint
//! still reaches it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use mysql_async::prelude::Queryable;
use tapas::db::{Side, Source};
use tapas::extract::{self, Options};
use tapas::output::Message;
use tapas::progress::activity::{QueryState, Snapshot};
use tapas::progress::board::{Board, State};
use tapas::sanitize::Sanitizer;
use tapas::{Config, Plan, SamplerId};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::support::{connect, url};

const SCHEMA: &str = "
CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(100));
CREATE TABLE orders (id BIGINT PRIMARY KEY, user_id BIGINT NOT NULL);
";

const SEED: &str = "
INSERT INTO users VALUES (1, 'ana'), (2, 'bo'), (3, 'cy');
INSERT INTO orders VALUES (10, 1), (20, 2), (30, 3);
";

const SAMPLERS: &str = "
samplers:
  - table: users
    limit: all
  - table: orders
    limit: all
    of:
      user_id: users.id
";

/// A run of `SAMPLERS` whose writer's queue holds one message.
struct Run {
    board: Arc<Board>,
    writer: mpsc::Receiver<Message>,
    extraction: JoinHandle<Result<std::collections::BTreeMap<String, u64>>>,
}

/// Starts `SAMPLERS` against a seeded database called `tapas_scheduler_{name}`. Nothing reads
/// the writer's queue until the test does.
async fn start(base: &str, name: &str) -> Result<Run> {
    let database = format!("tapas_scheduler_{name}");
    let mut connection = connect(base).await?;
    connection
        .query_drop(format!(
            "DROP DATABASE IF EXISTS {database}; CREATE DATABASE {database}; USE {database}; \
             {SCHEMA} {SEED}"
        ))
        .await?;
    let plan = Plan::try_new(SAMPLERS.parse::<Config>()?, None)?;
    let source = Source::open(Side::Source, &format!("{base}/{database}"), 2)?;
    let board = Arc::new(Board::new_with_samplers(plan.samplers.len()));
    board.capture_log();
    let (sender, writer) = mpsc::channel::<Message>(1);
    let extraction = tokio::spawn(extract::extract(
        plan,
        source,
        Options::default(),
        Sanitizer::default(),
        sender,
        Some(Arc::clone(&board)),
    ));
    Ok(Run {
        board,
        writer,
        extraction,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_writer_queue_does_not_keep_a_waiting_table_from_starting() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    // Users' one statement fills the queue, so its checkpoint can't go.
    let run = start(&base, "stall").await?;

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut states = run.board.snapshot();
    while states[1].state == State::Waiting && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
        states = run.board.snapshot();
    }
    run.extraction.abort();

    assert_eq!(
        states[0].state,
        State::Done,
        "users is done, so orders can start: {states:?}"
    );
    assert_ne!(
        states[1].state,
        State::Waiting,
        "orders waits for users only, so a writer that is behind must not hold it back: {states:?}"
    );
    connect(&base)
        .await?
        .query_drop("DROP DATABASE tapas_scheduler_stall")
        .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_checkpoint_that_waited_for_the_writer_still_arrives_after_its_statements() -> Result<()>
{
    let Some(base) = url() else {
        return Ok(());
    };
    let mut run = start(&base, "arrive").await?;

    // Let the writer fall behind first, then read until the run ends.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut messages = Vec::new();
    while let Some(message) = run.writer.recv().await {
        messages.push(message);
    }
    let rows = run.extraction.await??;

    assert_eq!((rows["users"], rows["orders"]), (3, 3));
    let kinds: Vec<&str> = messages
        .iter()
        .map(|message| match message {
            Message::Statement(statement) if statement.sql.starts_with(b"INSERT") => "statement",
            Message::Statement(_) => "other statement",
            Message::Checkpoint(_) => "checkpoint",
        })
        .collect();
    assert_eq!(
        kinds.iter().filter(|&&kind| kind == "checkpoint").count(),
        2,
        "one checkpoint per table, none lost to the wait: {kinds:?}"
    );
    assert_eq!(
        kinds.last(),
        Some(&"checkpoint"),
        "the last table's checkpoint comes after its statements: {kinds:?}"
    );
    assert_eq!(kinds.first(), Some(&"statement"), "{kinds:?}");
    connect(&base)
        .await?
        .query_drop("DROP DATABASE tapas_scheduler_arrive")
        .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_query_and_a_commit_that_wait_for_the_writer_say_so_until_it_catches_up() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    // Users' statement fills the queue. Its commit then waits for room, and so does the
    // statement of orders, which starts anyway.
    let mut run = start(&base, "waits").await?;

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut seen = run.board.activity().snapshot(Instant::now());
    let blocked = |seen: &Snapshot| {
        seen.in_flight
            .iter()
            .any(|query| query.sampler == SamplerId::new(1) && query.state == QueryState::Blocked)
    };
    while !(blocked(&seen) && seen.writer.commits_waiting == 1) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
        seen = run.board.activity().snapshot(Instant::now());
    }
    assert!(blocked(&seen), "orders waits for the writer: {seen:?}");
    assert_eq!(
        seen.writer.commits_waiting, 1,
        "users' commit waits: {seen:?}"
    );
    assert_eq!(
        (seen.writer.waiting, seen.writer.capacity),
        (1, 1),
        "the queue says it is full even though no writer reports it: {seen:?}"
    );

    while run.writer.recv().await.is_some() {}
    run.extraction.await??;
    let done = run.board.activity().snapshot(Instant::now());
    assert!(done.in_flight.is_empty(), "{done:?}");
    assert_eq!(done.writer.commits_waiting, 0, "{done:?}");
    connect(&base)
        .await?
        .query_drop("DROP DATABASE tapas_scheduler_waits")
        .await?;
    Ok(())
}
