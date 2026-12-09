//! Runs a plan's samplers against the source and streams their rows out as INSERT statements.

mod batch;
mod cap;
mod memory;
mod query;
mod schedule;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::mpsc;

use self::cap::RowCap;
use self::memory::KeyMemory;
use self::schedule::{Job, Started, Tasks, send_checkpoint, start_ready};
use crate::db::source::Source;
use crate::output::{Conflict, Create, Message, Transaction};
use crate::plan::Plan;
use crate::progress::activity::Phase;
use crate::progress::board::Board;
use crate::progress::heartbeat;
use crate::progress::run_report::RunReport;
use crate::sanitize::{Sanitizer, Seed};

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
    /// How often the log's heartbeat says what still runs. A minute by default.
    pub heartbeat: Duration,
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
            heartbeat: heartbeat::INTERVAL,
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
    /// What the run tells the board, the activity, the heartbeat and the log.
    report: RunReport,
}

/// Where a run's statements go, and the cap on the rows they hold.
struct Outbox {
    /// The writer's queue.
    queue: mpsc::Sender<Message>,
    cap: RowCap,
}

impl Extraction {
    /// Reads the primary keys the run needs, then starts it with no rows written. Its clock
    /// starts before the keys are read.
    async fn start(
        plan: Plan,
        source: Source,
        options: Options,
        sanitizer: Sanitizer,
        output: mpsc::Sender<Message>,
        report: RunReport,
    ) -> Result<Self> {
        report.phase(Phase::ReadingKeys);
        let primary_keys = primary_keys(&plan, &source, options.on_conflict).await?;
        report.phase(Phase::Extracting);
        Ok(Self::new(
            plan,
            source,
            options,
            sanitizer,
            output,
            report,
            primary_keys,
        ))
    }

    /// Starts a run with no rows written, which reads `primary_keys` and tells `report` how it
    /// goes.
    fn new(
        plan: Plan,
        source: Source,
        options: Options,
        sanitizer: Sanitizer,
        output: mpsc::Sender<Message>,
        report: RunReport,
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
            report,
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
    let report = RunReport::new(board);
    // Dropped when the extraction ends, however it ends.
    let _heartbeat = report.heartbeat(options.heartbeat);
    extract_reporting(plan, source, options, sanitizer, output, report).await
}

/// Like [`extract`], and tells `report` how it goes. It starts no heartbeat: the caller runs it
/// for as long as it wants the log to hear what still runs.
pub(crate) async fn extract_reporting(
    plan: Plan,
    source: Source,
    options: Options,
    sanitizer: Sanitizer,
    output: mpsc::Sender<Message>,
    report: RunReport,
) -> Result<BTreeMap<String, u64>> {
    let context = Extraction::start(plan, source, options, sanitizer, output, report).await?;
    let context = Arc::new(context);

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
    let mut running = Tasks::default();

    start_ready(&context, &done, &mut started, &mut running);

    while let Some(job) = running.join_next(&context.plan).await? {
        let finished_tables: Vec<&str> = match job {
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
            let rows = context.memory.rows(table);
            context.report.log(&format!("{table}: done, {rows} rows"));
            done.insert(table);
        }
        // One per finished sampler or cycle, so the tables of a cycle commit together.
        let finished = finished_tables.iter().map(ToString::to_string).collect();
        send_checkpoint(&context, &mut running, finished)?;
        start_ready(&context, &done, &mut started, &mut running);
    }

    let rows = context.memory.rows_by_table();
    Ok(rows
        .into_iter()
        .map(|(name, rows)| (name.to_string(), rows))
        .collect())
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
