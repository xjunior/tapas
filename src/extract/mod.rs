//! Runs a plan's samplers against the source and streams their rows out as INSERT statements.

mod batch;
mod cap;
mod memory;
mod query;
mod schedule;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use self::cap::RowCap;
use self::memory::KeyMemory;
use self::schedule::{Job, Started, send_checkpoint, start_ready};
use crate::db::source::Source;
use crate::lock::lock;
use crate::output::{Conflict, Create, Message, Transaction};
use crate::plan::Plan;
use crate::progress::activity::Phase;
use crate::progress::board::Board;
use crate::progress::heartbeat::{self, Heartbeat, Progress};
use crate::sanitize::{Sanitizer, Seed};

// The tests below reach these through `use super::*` until they move next to their code.
#[cfg(test)]
use self::batch::{Batcher, remember, row_hash};
#[cfg(test)]
use self::cap::too_many_rows;
#[cfg(test)]
use self::memory::{KeySet, Requested};
#[cfg(test)]
use self::query::{Timing, WriterWait, query_line};
#[cfg(test)]
use crate::config::Columns;
#[cfg(test)]
use crate::plan::SamplerId;
#[cfg(test)]
use crate::sql::Kind;
// The tests below still build it by its old name, before the keys are read.
#[cfg(test)]
struct Shared;

#[cfg(test)]
impl Shared {
    #[expect(
        clippy::new_ret_no_self,
        reason = "a bridge until the tests build an Extraction"
    )]
    fn new(
        plan: Plan,
        source: Source,
        options: Options,
        sanitizer: Sanitizer,
        output: mpsc::Sender<Message>,
        board: Option<Arc<Board>>,
    ) -> Extraction {
        Extraction::new(
            plan,
            source,
            options,
            sanitizer,
            output,
            board,
            HashMap::new(),
        )
    }
}

/// How a run goes: how it splits its queries and statements, where fake values start from, and
/// what a target database does with the statements.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    /// Each `IN (...)` list holds at most this many values. It must be at least 1.
    pub chunk_size: usize,
    /// Each INSERT statement holds at most this many rows.
    pub batch_rows: usize,
    /// Where fake values start from. Without one, each run picks its own.
    pub sanitize_seed: Option<Seed>,
    /// Errors show the values they're about, such as every row of a statement the target
    /// refused. Off by default, so errors that end up in logs hold no data.
    pub debug: bool,
    /// Logs every query as it finishes, with its rows and time.
    pub log_queries: bool,
    /// The run fails once it has written more rows than this, across all tables. Without one,
    /// there is no cap.
    pub max_rows: Option<u64>,
    /// What an INSERT does with a row the table already has, in a target database or in a SQL
    /// file that is loaded later. `Fail` writes plain INSERTs.
    pub on_conflict: Conflict,
    /// When a target database commits.
    pub transaction: Transaction,
    /// Whether the output gets its tables created, or replaced, before the rows.
    pub create: Create,
    /// Empties each table of the output before the rows. Tables just created are empty
    /// already.
    pub truncate: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            chunk_size: 5_000,
            batch_rows: 500,
            sanitize_seed: None,
            debug: false,
            log_queries: false,
            max_rows: None,
            on_conflict: Conflict::Skip,
            transaction: Transaction::Table,
            create: Create::Never,
            truncate: false,
        }
    }
}

/// A run's state, built once the primary keys are read. Shared through an `Arc`, because every
/// sampler and query runs in its own spawned task, which can't borrow from `extract`.
struct Extraction {
    plan: Plan,
    source: Source,
    options: Options,
    sanitizer: Sanitizer,
    /// The primary key columns of each table that drops duplicate rows, or of every table when
    /// an INSERT updates the rows it clashes with.
    primary_keys: HashMap<String, Vec<String>>,
    /// What the run remembers between queries.
    memory: KeyMemory,
    /// Where statements go, and the cap on the rows they hold.
    outbox: Outbox,
    /// Where to count each sampler's progress, when something shows it.
    board: Option<Arc<Board>>,
    started: Instant,
    progress: Arc<Progress>,
}

/// Where a run's statements go, and the cap on the rows they hold.
struct Outbox {
    /// The writer's queue.
    queue: mpsc::Sender<Message>,
    cap: RowCap,
}

impl Extraction {
    /// Tells the activity, when there is one, how full the writer's queue is. The writer reports
    /// it as it takes a statement, which a long statement leaves stale, so a query that adds one
    /// does too.
    fn report_queue(&self) {
        if let Some(board) = &self.board {
            let queue = &self.outbox.queue;
            let capacity = queue.max_capacity();
            board
                .activity()
                .set_writer_queue(capacity - queue.capacity(), capacity);
        }
    }

    /// Reads the primary keys the run needs, then starts it with no rows written. Its clock
    /// starts before the keys are read.
    async fn start(
        plan: Plan,
        source: Source,
        options: Options,
        sanitizer: Sanitizer,
        output: mpsc::Sender<Message>,
        board: Option<Arc<Board>>,
    ) -> Result<Self> {
        let started = Instant::now();
        if let Some(board) = &board {
            board.activity().set_phase(Phase::ReadingKeys);
        }
        let primary_keys = primary_keys(&plan, &source, options.on_conflict).await?;
        if let Some(board) = &board {
            board.activity().set_phase(Phase::Extracting);
        }
        Ok(Self {
            started,
            ..Self::new(
                plan,
                source,
                options,
                sanitizer,
                output,
                board,
                primary_keys,
            )
        })
    }

    /// Starts a run with no rows written, which reads `primary_keys`.
    fn new(
        plan: Plan,
        source: Source,
        options: Options,
        sanitizer: Sanitizer,
        output: mpsc::Sender<Message>,
        board: Option<Arc<Board>>,
        primary_keys: HashMap<String, Vec<String>>,
    ) -> Self {
        Self {
            memory: KeyMemory::new(&plan),
            outbox: Outbox {
                queue: output,
                cap: RowCap::new(options.max_rows),
            },
            plan,
            source,
            options,
            sanitizer,
            primary_keys,
            board,
            started: Instant::now(),
            progress: Arc::new(Progress::default()),
        }
    }
}

/// Extracts every sampler's rows, sending INSERT statements to `output` with the values
/// `sanitizer` covers replaced. Returns the number of rows written per table.
///
/// # Panics
///
/// Panics if `options.chunk_size` is 0.
pub async fn extract(
    plan: Plan,
    source: Source,
    options: Options,
    sanitizer: Sanitizer,
    output: mpsc::Sender<Message>,
    board: Option<Arc<Board>>,
) -> Result<BTreeMap<String, u64>> {
    let context = Extraction::start(plan, source, options, sanitizer, output, board).await?;
    let context = Arc::new(context);
    let started = context.started;
    let progress = Arc::clone(&context.progress);
    let heartbeat_board = context.board.clone();
    // Dropped when the extraction ends, however it ends.
    let _heartbeat = Heartbeat::start(progress, heartbeat::INTERVAL, move |message| {
        log_at(started, heartbeat_board.as_deref(), &message);
    });

    let mut samplers_left: HashMap<&str, usize> = context
        .plan
        .tables
        .iter()
        .map(|(name, table)| (name.as_str(), table.samplers.len()))
        .collect();
    // A table nothing extracts from has no rows to wait for, so its children can start at once.
    let mut done: HashSet<&str> = context
        .plan
        .tables
        .iter()
        .filter(|(_, table)| table.samplers.is_empty() && table.cycle.is_none())
        .map(|(name, _)| name.as_str())
        .collect();
    let mut started = Started {
        samplers: vec![false; context.plan.samplers.len()],
        cycles: vec![false; context.plan.cycles.len()],
    };
    let mut running = JoinSet::new();

    start_ready(&context, &done, &mut started, &mut running);

    while let Some(finished) = running.join_next().await {
        let finished_tables: Vec<&str> = match finished.context("extraction task panicked")?? {
            Job::Sampler(index) => {
                let table = context.plan.sampler(index).table.as_str();
                let left = samplers_left
                    .get_mut(table)
                    .expect("every sampler's table has a count of samplers left");
                *left -= 1;
                if *left > 0 {
                    continue;
                }
                vec![table]
            }
            Job::Cycle(cycle) => context
                .plan
                .cycle(cycle)
                .iter()
                .map(String::as_str)
                .collect(),
            Job::Checkpoint => continue,
        };
        for &table in &finished_tables {
            let rows = lock(&context.memory.tables[table]).rows;
            log(&context, &format!("{table}: done, {rows} rows"));
            done.insert(table);
        }
        // One per finished sampler or cycle, so the tables of a cycle commit together.
        let finished = finished_tables.iter().map(ToString::to_string).collect();
        send_checkpoint(&context, &mut running, finished)?;
        start_ready(&context, &done, &mut started, &mut running);
    }

    let mut rows = BTreeMap::new();
    for (name, state) in &context.memory.tables {
        rows.insert(name.clone(), lock(state).rows);
    }
    Ok(rows)
}

/// Reads the primary keys of the tables that need them: the ones that drop duplicate rows, which
/// tell rows apart by their key, and, when `on_conflict` is `Update`, every table, since a write
/// that overwrites rows needs to know which row a new one clashes with. Reads nothing otherwise.
async fn primary_keys(
    plan: &Plan,
    source: &Source,
    on_conflict: Conflict,
) -> Result<HashMap<String, Vec<String>>> {
    let updates = on_conflict == Conflict::Update;
    if !updates && !plan.tables.values().any(|table| table.dedupe) {
        return Ok(HashMap::new());
    }
    let mut keys = source.primary_keys().await?;
    Ok(plan
        .tables
        .iter()
        .filter(|(_, table)| updates || table.dedupe)
        .filter_map(|(name, _)| keys.remove(name).map(|key| (name.clone(), key)))
        .collect())
}

/// Prints a line of the run's log, or keeps it on the progress board when a display owns the
/// terminal.
fn log(context: &Extraction, message: &str) {
    log_at(context.started, context.board.as_deref(), message);
}

/// Prints `message` with the time since `started`, or keeps it on `board` when a display owns the
/// terminal.
fn log_at(started: Instant, board: Option<&Board>, message: &str) {
    let line = format!("[{:>7.2}s] {message}", started.elapsed().as_secs_f64());
    match board {
        Some(board) if board.captures_log() => board.log(line),
        Some(_) | None => eprintln!("{line}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Side;

    #[test]
    fn log_lines_stay_on_a_board_that_captures_them_instead_of_tearing_the_screen() {
        let board = Board::new_with_samplers(0);
        board.capture_log();

        // The heartbeat logs through the same function as the extraction.
        log_at(Instant::now(), Some(&board), "still running: orders");

        let kept = board.take_log();
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert!(kept[0].ends_with("] still running: orders"), "{kept:?}");
    }

    #[test]
    fn a_query_line_shows_its_sampler_rows_time_and_sql() {
        let timing = Timing {
            total: 1.5,
            waited: 0.25,
        };
        let line = query_line(
            "a/tapas.yml sampler #3 (users)",
            2,
            4,
            timing,
            120,
            b"SELECT 1",
        );
        assert_eq!(
            line,
            "query 3/4 of a/tapas.yml sampler #3 (users): 120 rows in 1.25s, after waiting 0.25s \
for a connection: SELECT 1"
        );
    }

    #[test]
    fn requested_values_are_not_asked_for_again() {
        let mut requested = Requested::default();
        let id = Columns::from("id");
        assert_eq!(
            requested.unasked("owners", &id, row(&[b"1", b"2", b"1"])),
            row(&[b"1", b"2"]),
            "a repeated value is asked once"
        );
        assert_eq!(
            requested.unasked("owners", &id, row(&[b"2", b"3"])),
            row(&[b"3"]),
            "only what no earlier query asked"
        );
        assert_eq!(
            requested.unasked("cars", &id, row(&[b"2"])),
            row(&[b"2"]),
            "another table is asked on its own"
        );
        assert_eq!(
            requested.unasked("owners", &Columns::from("owner_id"), row(&[b"2"])),
            row(&[b"2"]),
            "another column is asked on its own"
        );
    }

    fn row(values: &[&[u8]]) -> Vec<Vec<u8>> {
        values.iter().map(|value| value.to_vec()).collect()
    }

    #[test]
    fn remembers_a_composite_key_as_one_tuple() {
        let row = row(&[b"7", b"1", b"NULL", b"'a'"]);
        let mut tuple = Vec::new();

        let mut keys = KeySet::default();
        remember(&mut keys, &row, &[1, 0], &mut tuple);
        remember(&mut keys, &row, &[0, 3], &mut tuple);
        assert_eq!(
            keys.values_from(0),
            [b"(1, 7)".to_vec(), b"(7, 'a')".to_vec()],
            "each key is its columns' literals in order"
        );

        let mut keys = KeySet::default();
        remember(&mut keys, &row, &[0, 2], &mut tuple);
        assert_eq!(keys.found(), 0, "a key with a NULL part points at nothing");

        remember(&mut keys, &row, &[1], &mut tuple);
        assert_eq!(
            keys.values_from(0),
            [b"1".to_vec()],
            "one column is remembered as it is"
        );
        remember(&mut keys, &row, &[2], &mut tuple);
        assert_eq!(keys.found(), 1, "a NULL is not remembered");
    }

    #[test]
    fn key_sets_keep_each_value_once_in_the_order_found() {
        let mut keys = KeySet::default();
        for value in [b"3", b"1", b"3", b"2", b"1"] {
            keys.insert(value);
        }
        assert_eq!(keys.found(), 3);
        assert_eq!(keys.values_from(0), row(&[b"3", b"1", b"2"]));
        assert_eq!(keys.values_from(1), row(&[b"1", b"2"]));
        assert_eq!(keys.values_from(3), row(&[]));
    }

    #[test]
    fn key_sets_survive_growth_and_keep_values_that_share_bytes_apart() {
        let mut keys = KeySet::default();
        keys.insert(b"");
        keys.insert(b"1");
        keys.insert(b"12");
        keys.insert(b"1");
        let distinct = 10_000;
        for number in 0..distinct {
            keys.insert(number.to_string().as_bytes());
            keys.insert(number.to_string().as_bytes());
        }

        // "", "1" and "12" are among the numbers, except the empty value.
        assert_eq!(keys.found(), distinct + 1);
        let found = keys.values_from(0);
        assert_eq!(found[..3], row(&[b"", b"1", b"12"]), "the order found");
        assert_eq!(found[3], b"0", "later values follow in order");
        assert_eq!(found.last(), Some(&b"9999".to_vec()));
    }

    #[test]
    fn requested_values_keep_their_order_and_leave_the_input_values_alone() {
        let mut requested = Requested::default();
        let id = Columns::from("id");
        let first = row(&[b"b", b"a", b"b"]);
        assert_eq!(requested.unasked("t", &id, first), row(&[b"b", b"a"]));
        assert_eq!(
            requested.unasked("t", &id, row(&[b"c", b"a", b"d"])),
            row(&[b"c", b"d"])
        );
    }

    #[test]
    fn row_hashes_match_for_equal_rows() {
        assert_eq!(
            row_hash(&row(&[b"1", b"'a'"])),
            row_hash(&row(&[b"1", b"'a'"]))
        );
    }

    #[test]
    fn row_hashes_tell_where_each_value_ends() {
        assert_ne!(
            row_hash(&row(&[b"ab", b"c"])),
            row_hash(&row(&[b"a", b"bc"])),
            "moving a byte between columns makes another row"
        );
        assert_ne!(row_hash(&row(&[b"a", b""])), row_hash(&row(&[b"a"])));
    }

    const TWO_SAMPLERS: &str = "samplers:\n  - table: users\n    limit: 10\n  \
        - table: users\n    where: id > 0\n    limit: all\n";

    /// The statements that a run of `TWO_SAMPLERS` wrote when each sampler read id 1 and
    /// `second_status` came back changed, as a live table's row does between two queries.
    async fn inserts_of_a_row_that_changed(
        primary_key: Option<&[&str]>,
        second_status: &[u8],
    ) -> Result<String> {
        let plan = Plan::try_new(TWO_SAMPLERS.parse()?, None)?;
        let source = Source::open(Side::Source, "mysql://root@127.0.0.1:1/shop", 1)?;
        let (output, mut written) = mpsc::channel(8);
        let mut context = Shared::new(
            plan,
            source,
            Options {
                on_conflict: Conflict::Fail,
                ..Options::default()
            },
            Sanitizer::default(),
            output,
            None,
        );
        if let Some(columns) = primary_key {
            let columns = columns.iter().map(|column| column.to_string()).collect();
            context.primary_keys.insert("users".to_string(), columns);
        }
        let names = vec!["id".to_string(), "status".to_string()];
        let kinds = [Kind::Number, Kind::Text];
        for (sampler, status) in [(0, &b"'idle'"[..]), (1, second_status)] {
            let wait = WriterWait::default();
            let mut batcher = Batcher::try_new(
                &context,
                SamplerId::new(sampler),
                &names,
                &kinds,
                None,
                &wait,
            )?;
            batcher.push_row(row(&[b"1", status])).await?;
            batcher.finish().await?;
        }
        drop(context);
        let mut statements = String::new();
        while let Some(message) = written.recv().await {
            if let Message::Statement(statement) = message {
                statements.push_str(&String::from_utf8(statement.sql)?);
            }
        }
        Ok(statements)
    }

    #[tokio::test]
    async fn a_row_that_changed_between_two_queries_is_written_once_by_its_primary_key()
    -> Result<()> {
        let statements = inserts_of_a_row_that_changed(Some(&["id"]), b"'on_call'").await?;

        assert_eq!(statements.matches("(1, ").count(), 1, "{statements}");
        assert!(
            statements.contains("'idle'"),
            "the first read stays: {statements}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn without_a_primary_key_a_changed_row_still_counts_as_another_row() -> Result<()> {
        let statements = inserts_of_a_row_that_changed(None, b"'on_call'").await?;

        assert_eq!(statements.matches("(1, ").count(), 2, "{statements}");
        Ok(())
    }

    #[tokio::test]
    async fn an_unchanged_row_is_written_once_with_or_without_a_primary_key() -> Result<()> {
        for primary_key in [Some(&["id"][..]), None] {
            let statements = inserts_of_a_row_that_changed(primary_key, b"'idle'").await?;

            assert_eq!(statements.matches("(1, ").count(), 1, "{statements}");
        }
        Ok(())
    }

    #[test]
    fn the_cap_trips_once_the_total_is_over_it() {
        let cap = RowCap::new(Some(10));
        assert_eq!(cap.add(6), Ok(()));
        assert_eq!(cap.add(4), Ok(()), "exactly the cap is allowed");
        assert_eq!(cap.add(1), Err(11), "reports the total written");
        assert_eq!(cap.add(2), Err(13), "keeps counting");
    }

    #[test]
    fn without_a_cap_nothing_trips() {
        let cap = RowCap::new(None);
        assert_eq!(cap.add(u64::from(u32::MAX)), Ok(()));
    }

    #[test]
    fn the_error_names_the_table_with_the_most_rows() {
        let tables = [
            ("orders", 900),
            ("phones", 100),
            ("users", 900),
            ("zips", 3),
        ];
        let error = too_many_rows(1_003, 1_000, tables.into_iter());
        assert_eq!(
            error.to_string(),
            "stopped after writing 1003 rows, over --max-rows 1000; \
             orders has the most rows (900)"
        );
    }
}
