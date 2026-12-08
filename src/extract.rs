//! Runs a plan's samplers against the source and streams their rows out as INSERT statements.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::mem;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use hashbrown::{HashTable, hash_table};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;
use tokio::task::JoinSet;
use xxhash_rust::xxh3;

use crate::activity::{Phase, QueryTicket};
use crate::board::Board;
use crate::config::{Columns, Sampler};
use crate::heartbeat::{self, Heartbeat, Progress};
use crate::output::{Checkpoint, Conflict, Create, Message, Statement, Transaction};
use crate::plan::Plan;
use crate::report::{self, Note};
use crate::sanitize::{Placed, Sanitizer, Scratch, Seed};
use crate::source::{Queried, RowSink, Source};
use crate::sql::{self, Allowed, Dep, Kind, OnConflict};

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

/// The distinct values of one kept column, in the order they were found, so a cycle can ask for
/// just the values found since its last round.
///
/// There can be tens of millions of values, so they share one buffer instead of owning an
/// allocation each: a value costs its bytes, the offset of its end and one slot of the index.
#[derive(Debug, Clone, Default)]
struct KeySet {
    /// Every value, one after another, in the order found.
    bytes: Vec<u8>,
    /// Where each value ends in `bytes`.
    ends: Vec<usize>,
    /// The position in `ends` of each value, found by the value's hash.
    index: HashTable<usize>,
}

impl KeySet {
    /// Remembers `value` unless it is already there. Returns whether it was new.
    fn insert(&mut self, value: &[u8]) -> bool {
        let Self { bytes, ends, index } = self;
        let entry = index.entry(
            xxh3::xxh3_64(value),
            |&found| nth(bytes, ends, found) == value,
            |&found| xxh3::xxh3_64(nth(bytes, ends, found)),
        );
        let hash_table::Entry::Vacant(slot) = entry else {
            return false;
        };
        bytes.extend_from_slice(value);
        ends.push(bytes.len());
        slot.insert(ends.len() - 1);
        true
    }

    /// Returns how many distinct values were found so far.
    #[must_use]
    fn found(&self) -> usize {
        self.ends.len()
    }

    /// Returns the values found after the first `from`, in the order they were found.
    #[must_use]
    fn values_from(&self, from: usize) -> Vec<Vec<u8>> {
        let mut values = Vec::with_capacity(self.ends.len() - from);
        for position in from..self.ends.len() {
            values.push(nth(&self.bytes, &self.ends, position).to_vec());
        }
        values
    }
}

/// Returns value number `position` of a key set's `bytes`, which end at `ends`.
fn nth<'bytes>(bytes: &'bytes [u8], ends: &[usize], position: usize) -> &'bytes [u8] {
    let start = if position == 0 { 0 } else { ends[position - 1] };
    &bytes[start..ends[position]]
}

#[derive(Debug, Clone, Default)]
struct TableState {
    /// Literals of the values extracted so far, per kept column.
    keys: BTreeMap<Columns, KeySet>,
    /// Hashes of rows written so far, for tables with more than one sampler.
    seen: HashSet<u128>,
    rows: u64,
}

impl TableState {
    /// Starts with no rows, keeping the values of `columns`.
    #[must_use]
    fn new_with_keys(columns: &BTreeSet<Columns>) -> Self {
        let keys: BTreeMap<Columns, KeySet> = columns
            .iter()
            .map(|column| (column.clone(), KeySet::default()))
            .collect();
        Self {
            keys,
            ..Self::default()
        }
    }
}

/// The values each query already asked a table for, per column, so no later query asks again.
/// It holds one entry per distinct value asked, which is at most the values children keep.
#[derive(Debug, Default)]
struct Requested {
    asked: BTreeMap<(String, Columns), KeySet>,
}

impl Requested {
    /// Returns the `values` no earlier call asked `table` for in `columns`, once each, and
    /// remembers them as asked.
    #[must_use]
    fn unasked(
        &mut self,
        table: &str,
        columns: &Columns,
        mut values: Vec<Vec<u8>>,
    ) -> Vec<Vec<u8>> {
        let asked = self
            .asked
            .entry((table.to_string(), columns.clone()))
            .or_default();
        values.retain(|value| asked.insert(value));
        values
    }
}

/// Counts the rows written across all tables against `Options::max_rows`. An atomic, so the
/// per-batch check takes no lock.
#[derive(Debug, Default)]
struct RowCap {
    max: Option<u64>,
    written: AtomicU64,
}

impl RowCap {
    fn new(max: Option<u64>) -> Self {
        Self {
            max,
            written: AtomicU64::new(0),
        }
    }

    /// Counts `rows` more written rows. Fails with the total so far once it is over the cap.
    fn add(&self, rows: u64) -> Result<(), u64> {
        let total = self.written.fetch_add(rows, Ordering::Relaxed) + rows;
        match self.max {
            Some(max) if total > max => Err(total),
            Some(_) | None => Ok(()),
        }
    }
}

/// A run that wrote more rows than `--max-rows` allows. Not a failed query, so `run_query` doesn't
/// say it was running one.
#[derive(Debug)]
struct RowCapExceeded {
    written: u64,
    max: u64,
    name: String,
    rows: u64,
}

impl fmt::Display for RowCapExceeded {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "stopped after writing {} rows, over --max-rows {}; {} has the most rows ({})",
            self.written, self.max, self.name, self.rows
        )
    }
}

impl std::error::Error for RowCapExceeded {}

/// The error for a run that wrote `written` rows, over the cap `max`. It names the table with
/// the most rows among `tables`, taking the first by name on a tie.
fn too_many_rows<'name>(
    written: u64,
    max: u64,
    tables: impl Iterator<Item = (&'name str, u64)>,
) -> anyhow::Error {
    let mut most: Option<(&str, u64)> = None;
    for (name, rows) in tables {
        match most {
            Some((first, count)) if count > rows || (count == rows && first < name) => {}
            Some(_) | None => most = Some((name, rows)),
        }
    }
    let (name, rows) = most.expect("a plan has at least one table when rows were written");
    anyhow::Error::new(RowCapExceeded {
        written,
        max,
        name: name.to_string(),
        rows,
    })
}

fn lock(state: &Mutex<TableState>) -> MutexGuard<'_, TableState> {
    state
        .lock()
        .expect("no task panics while it holds a table's state")
}

// Shared through an `Arc` because every sampler and query runs in its own spawned task, which
// can't borrow from `extract`.
struct Shared {
    plan: Plan,
    source: Source,
    options: Options,
    output: mpsc::Sender<Message>,
    sanitizer: Sanitizer,
    tables: HashMap<String, Mutex<TableState>>,
    /// Keys of named samplers' own rows; only `keys` is used.
    named: HashMap<String, Mutex<TableState>>,
    requested: Mutex<Requested>,
    /// The primary key columns of each table that drops duplicate rows.
    primary_keys: HashMap<String, Vec<String>>,
    row_cap: RowCap,
    /// Where to count each sampler's progress, when something shows it.
    board: Option<Arc<Board>>,
    started: Instant,
    progress: Arc<Progress>,
}

impl Shared {
    /// Tells the activity, when there is one, how full the writer's queue is. The writer reports
    /// it as it takes a statement, which a long statement leaves stale, so a query that adds one
    /// does too.
    fn report_queue(&self) {
        if let Some(board) = &self.board {
            let capacity = self.output.max_capacity();
            board
                .activity()
                .set_writer_queue(capacity - self.output.capacity(), capacity);
        }
    }

    /// Starts a run with no rows written.
    fn new(
        plan: Plan,
        source: Source,
        options: Options,
        sanitizer: Sanitizer,
        output: mpsc::Sender<Message>,
        board: Option<Arc<Board>>,
    ) -> Self {
        let tables = plan
            .tables
            .iter()
            .map(|(name, table)| {
                let state = TableState::new_with_keys(&table.keep);
                (name.clone(), Mutex::new(state))
            })
            .collect();
        let named = plan
            .named_keep
            .iter()
            .map(|(name, columns)| {
                let state = TableState::new_with_keys(columns);
                (name.clone(), Mutex::new(state))
            })
            .collect();
        Self {
            plan,
            named,
            requested: Mutex::default(),
            primary_keys: HashMap::new(),
            source,
            options,
            output,
            sanitizer,
            tables,
            row_cap: RowCap::new(options.max_rows),
            started: Instant::now(),
            progress: Arc::new(Progress::default()),
            board,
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
    let mut context = Shared::new(plan, source, options, sanitizer, output, board);
    if let Some(board) = &context.board {
        board.activity().set_phase(Phase::ReadingKeys);
    }
    context.primary_keys =
        primary_keys(&context.plan, &context.source, context.options.on_conflict).await?;
    if let Some(board) = &context.board {
        board.activity().set_phase(Phase::Extracting);
    }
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
            Unit::Sampler(index) => {
                let table = context.plan.samplers[index].table.as_str();
                let left = samplers_left
                    .get_mut(table)
                    .expect("every sampler's table has a count of samplers left");
                *left -= 1;
                if *left > 0 {
                    continue;
                }
                vec![table]
            }
            Unit::Cycle(cycle) => context.plan.cycles[cycle]
                .iter()
                .map(String::as_str)
                .collect(),
            Unit::Checkpoint => continue,
        };
        for &table in &finished_tables {
            let rows = lock(&context.tables[table]).rows;
            log(&context, &format!("{table}: done, {rows} rows"));
            done.insert(table);
        }
        // One per finished sampler or cycle, so the tables of a cycle commit together.
        let finished = finished_tables.iter().map(ToString::to_string).collect();
        send_checkpoint(&context, &mut running, finished)?;
        start_ready(&context, &done, &mut started, &mut running);
    }

    let mut rows = BTreeMap::new();
    for (name, state) in &context.tables {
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

/// Sends a checkpoint for the `finished` tables to the writer. When its queue is full, a task in
/// `running` waits for room in its place, so a slow writer doesn't stop waiting tables from
/// starting. The task keeps the checkpoint's turn in the queue, and `extract` waits for it before
/// it returns.
fn send_checkpoint(
    context: &Shared,
    running: &mut JoinSet<Result<Unit>>,
    finished: Vec<String>,
) -> Result<()> {
    match context
        .output
        .try_send(Message::Checkpoint(Checkpoint::Tables(finished)))
    {
        Ok(()) => {
            context.report_queue();
            Ok(())
        }
        Err(TrySendError::Full(checkpoint)) => {
            let output = context.output.clone();
            let activity = context
                .board
                .as_ref()
                .map(|board| Arc::clone(board.activity()));
            if let Some(activity) = &activity {
                activity.commit_waiting();
            }
            running.spawn(async move {
                let sent = output.send(checkpoint).await;
                if let Some(activity) = &activity {
                    activity.commit_queued();
                }
                sent.map_err(|_| output_stopped())?;
                Ok(Unit::Checkpoint)
            });
            Ok(())
        }
        Err(TrySendError::Closed(_)) => Err(output_stopped()),
    }
}

fn output_stopped() -> anyhow::Error {
    anyhow!("the output stopped taking statements")
}

/// What a finished task did: extracted one sampler or a whole cycle of tables, or sent a
/// checkpoint that had to wait for room in the writer's queue.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Unit {
    /// The sampler at this index of `Plan::samplers`.
    Sampler(usize),
    /// The cycle at this index of `Plan::cycles`.
    Cycle(usize),
    /// A checkpoint that waited for the writer.
    Checkpoint,
}

/// Which samplers and cycles have a task, by index into `Plan::samplers` and `Plan::cycles`.
#[derive(Debug, Clone)]
struct Started {
    samplers: Vec<bool>,
    cycles: Vec<bool>,
}

fn start_ready(
    context: &Arc<Shared>,
    done: &HashSet<&str>,
    started: &mut Started,
    running: &mut JoinSet<Result<Unit>>,
) {
    let plan = &context.plan;

    for (index, sampler) in plan.samplers.iter().enumerate() {
        if started.samplers[index]
            || !sampler.takes_rows()
            || plan.tables[&sampler.table].cycle.is_some()
            || !sampler
                .of
                .values()
                .all(|parent| done.contains(plan.parent_table(parent)))
        {
            continue;
        }
        started.samplers[index] = true;
        let context = Arc::clone(context);
        running.spawn(async move {
            let deps = current_deps(&context, index, None);
            run_sampler(&context, index, deps)
                .await
                .with_context(|| context.plan.samplers[index].origin.clone())?;
            Ok(Unit::Sampler(index))
        });
    }

    for (cycle, members) in plan.cycles.iter().enumerate() {
        let ready = members.iter().all(|table| {
            plan.tables[table]
                .parents
                .iter()
                .all(|parent| members.contains(parent) || done.contains(parent.as_str()))
        });
        if started.cycles[cycle] || !ready {
            continue;
        }
        started.cycles[cycle] = true;
        let context = Arc::clone(context);
        running.spawn(async move {
            let _running = context
                .progress
                .start_unit(format!("cycle {}", context.plan.cycles[cycle].join(", ")));
            run_cycle(&context, cycle)
                .await
                .with_context(|| format!("cycle {}", context.plan.cycles[cycle].join(", ")))?;
            Ok(Unit::Cycle(cycle))
        });
    }
}

/// Extracts a group of tables that depend on each other. Samplers with no dep inside the cycle
/// run once; the rest run in rounds, each round using only the values found since the last one,
/// until a round writes no new rows.
async fn run_cycle(context: &Arc<Shared>, cycle: usize) -> Result<()> {
    let plan = &context.plan;
    let members = &plan.cycles[cycle];
    let samplers: Vec<usize> = members
        .iter()
        .flat_map(|table| plan.tables[table].samplers.iter().copied())
        .collect();
    let (looping, seeds): (Vec<usize>, Vec<usize>) =
        samplers.into_iter().partition(|&index| plan.loops(index));

    let mut running = JoinSet::new();
    for index in seeds {
        let context = Arc::clone(context);
        running.spawn(async move {
            let deps = current_deps(&context, index, None);
            run_sampler(&context, index, deps)
                .await
                .with_context(|| context.plan.samplers[index].origin.clone())
        });
    }
    while let Some(finished) = running.join_next().await {
        finished.context("sampler task panicked")??;
    }

    // Per looping sampler: how many values of its cycle dep it has already used.
    let mut cursors: HashMap<usize, usize> = HashMap::new();
    let mut round: u32 = 0;
    loop {
        round += 1;
        let before = cycle_rows(context, members);
        if let Some(board) = &context.board {
            for &index in &looping {
                board.round(index, round);
            }
        }

        let mut running = JoinSet::new();
        for &index in &looping {
            let deps = current_deps(context, index, Some(&mut cursors));
            let context = Arc::clone(context);
            running.spawn(async move {
                run_sampler(&context, index, deps)
                    .await
                    .with_context(|| context.plan.samplers[index].origin.clone())
            });
        }
        while let Some(finished) = running.join_next().await {
            finished.context("sampler task panicked")??;
        }

        let added = cycle_rows(context, members) - before;
        log(
            context,
            &format!(
                "cycle {}: round {round} added {added} rows",
                members.join(", ")
            ),
        );
        if added == 0 {
            if let Some(board) = &context.board {
                for table in members {
                    for &index in &plan.tables[table].samplers {
                        board.finish(index);
                    }
                }
            }
            return Ok(());
        }
    }
}

#[must_use]
fn cycle_rows(context: &Shared, members: &[String]) -> u64 {
    members
        .iter()
        .map(|table| lock(&context.tables[table]).rows)
        .sum()
}

/// Returns the values each dep of sampler `index` allows right now. With `cursors`, a sampler
/// with a single dep inside its cycle only gets the values found since its previous round; one
/// with several gets them all, since a new row can come from any combination.
#[must_use]
fn current_deps(
    context: &Shared,
    index: usize,
    cursors: Option<&mut HashMap<usize, usize>>,
) -> Vec<Dep> {
    let plan = &context.plan;
    let sampler = &plan.samplers[index];
    let cycle_deps = plan.cycle_deps(index);
    let mut cursors = cursors;

    sampler
        .of
        .iter()
        .map(|(columns, parent)| {
            let columns = columns.clone();
            if plan.allows_any(index, parent) {
                return Dep {
                    columns,
                    allowed: Allowed::AnyValue,
                };
            }
            let state = match context.named.get(&parent.table) {
                Some(named) => lock(named),
                None => lock(&context.tables[&parent.table]),
            };
            let keys = &state.keys[&parent.columns];
            let from = match cursors.as_deref_mut() {
                Some(cursors) if cycle_deps == [&columns] => {
                    let cursor = cursors.entry(index).or_insert(0);
                    mem::replace(cursor, keys.found())
                }
                _ => 0,
            };
            Dep {
                columns,
                allowed: Allowed::Values(keys.values_from(from)),
            }
        })
        .collect()
}

/// Drops from `deps` the values an earlier query already asked the sampler's table for. That
/// holds only for a sampler that is nothing but `SELECT ... WHERE column IN (values)`: with a
/// `where`, `limit` or name, an earlier query that asked the same value may have returned
/// other rows, or none the sampler would have kept.
fn skip_requested(context: &Shared, sampler: &Sampler, deps: &mut [Dep]) {
    let plain = sampler.of.len() == 1
        && sampler.filter.is_none()
        && sampler.order_by.is_none()
        && sampler.limit.is_none()
        && sampler.name.is_none();
    if !plain {
        return;
    }
    if let [
        Dep {
            columns,
            allowed: Allowed::Values(values),
        },
    ] = deps
    {
        let asked = mem::take(values);
        let mut requested = context
            .requested
            .lock()
            .expect("no task panics while it holds the requests");
        *values = requested.unasked(&sampler.table, columns, asked);
    }
}

/// Runs sampler `index` with the values its deps allow, and counts it as done unless it is in a
/// cycle, which runs it again each round and says when it is done.
async fn run_sampler(context: &Arc<Shared>, index: usize, deps: Vec<Dep>) -> Result<()> {
    run_queries(context, index, deps).await?;
    if let Some(board) = &context.board {
        let table = &context.plan.samplers[index].table;
        if context.plan.tables[table].cycle.is_none() {
            board.finish(index);
        }
    }
    Ok(())
}

async fn run_queries(context: &Arc<Shared>, index: usize, mut deps: Vec<Dep>) -> Result<()> {
    let sampler = &context.plan.samplers[index];
    skip_requested(context, sampler, &mut deps);
    let dialect = context.source.dialect();
    let time_filter = context.plan.time_filter(index, dialect);
    let queries = sql::sampler_queries(
        dialect,
        sampler,
        time_filter.as_deref(),
        &deps,
        context.options.chunk_size,
    );
    // The queries hold the values now. Keeping this copy through the run would hold them twice.
    drop(deps);
    if let Some(board) = &context.board {
        board.start(index, queries.len(), sampler.row_cap());
    }
    if queries.is_empty() {
        return Ok(());
    }
    let total = queries.len();
    let _running = context.progress.start_unit(sampler.origin.clone());
    log(
        context,
        &format!("{}: running {total} queries", sampler.origin),
    );

    if let Some(limit) = sampler.row_cap() {
        // Chunks run one after another so the limit holds across all of them.
        let mut remaining = limit;
        for (chunk, query) in queries.into_iter().enumerate() {
            if remaining == 0 {
                break;
            }
            remaining -= run_query(
                context,
                index,
                Chunk {
                    number: chunk,
                    of: total,
                },
                query,
                Some(remaining),
            )
            .await?
            .min(remaining);
        }
    } else {
        let mut running = JoinSet::new();
        for (chunk, query) in queries.into_iter().enumerate() {
            let context = Arc::clone(context);
            let chunk = Chunk {
                number: chunk,
                of: total,
            };
            running.spawn(async move { run_query(&context, index, chunk, query, None).await });
        }
        while let Some(finished) = running.join_next().await {
            finished.context("query task panicked")??;
        }
    }
    Ok(())
}

/// Runs one SELECT of sampler `index`, up to `limit` rows, streaming its rows out as INSERTs.
/// Returns the number of rows it returned.
async fn run_query(
    context: &Shared,
    index: usize,
    chunk: Chunk,
    mut query: Vec<u8>,
    limit: Option<u64>,
) -> Result<u64> {
    push_limit(&mut query, limit);
    let started = Instant::now();
    let _running = context.progress.start_query();
    let ticket = context
        .board
        .as_ref()
        .map(|board| board.activity().begin_query(index, chunk.number, chunk.of));
    let table = context.plan.samplers[index].table.as_str();
    let writer_wait = WriterWait::default();
    let batcher = context
        .source
        .query(
            table,
            &query,
            || {
                if let Some(ticket) = &ticket {
                    ticket.connected();
                }
            },
            |names, kinds| {
                Batcher::try_new(context, index, names, kinds, ticket.as_ref(), &writer_wait)
            },
        )
        .await;
    let mut waited = Duration::ZERO;
    let ran = match batcher {
        Ok(Queried {
            sink: Some(batcher),
            waited: held,
        }) => {
            waited = held;
            batcher.finish().await
        }
        Ok(Queried {
            sink: None,
            waited: held,
        }) => {
            waited = held;
            Ok(0)
        }
        Err(error) => Err(error),
    };
    if let (Some(board), Ok(_)) = (&context.board, &ran) {
        board.query_done(index);
    }
    if context.options.log_queries
        && let Ok(rows) = &ran
    {
        let origin = &context.plan.samplers[index].origin;
        let timing = Timing {
            total: started.elapsed().as_secs_f64(),
            waited: waited.as_secs_f64(),
        };
        log(
            context,
            &query_line(origin, chunk.number, chunk.of, timing, *rows, &query),
        );
    }
    ran.map_err(|error| {
        if error.is::<RowCapExceeded>() {
            return error;
        }
        let error = error.context(format!(
            "running {}",
            shown_query(context, index, &query, limit)
        ));
        match writer_wait.longest() {
            Some(waited) => report::note(error, Note::Waited(waited)),
            None => error,
        }
    })
}

/// The longest a query waited for the writer to take one of its statements, which explains a
/// source that dropped a query it couldn't send. Atomic, since its batcher holds it across
/// `.await`s; it is touched once per batch that has to wait, never per row.
#[derive(Debug, Default)]
struct WriterWait {
    /// In milliseconds; 0 until a send waits.
    longest: AtomicU64,
}

impl WriterWait {
    /// Notes that a send waited `waited`.
    fn record(&self, waited: Duration) {
        let millis = u64::try_from(waited.as_millis()).unwrap_or(u64::MAX).max(1);
        self.longest.fetch_max(millis, Ordering::Relaxed);
    }

    /// Returns the longest a send waited, if one did.
    fn longest(&self) -> Option<Duration> {
        match self.longest.load(Ordering::Relaxed) {
            0 => None,
            millis => Some(Duration::from_millis(millis)),
        }
    }
}

/// Which of a sampler's queries one is.
#[derive(Debug, Clone, Copy)]
struct Chunk {
    /// Counted from 0.
    number: usize,
    of: usize,
}

/// How long a query took, in seconds.
#[derive(Debug, Clone, Copy)]
struct Timing {
    /// From asking for a connection to the last row.
    total: f64,
    /// Of `total`, waiting for one of the source's connections.
    waited: f64,
}

/// The log line for a finished query: which one it is, how many rows it returned, how long it
/// took once it had a connection, how long it waited for one, and the SQL as sent.
fn query_line(
    origin: &str,
    chunk: usize,
    of: usize,
    timing: Timing,
    rows: u64,
    query: &[u8],
) -> String {
    format!(
        "query {}/{of} of {origin}: {rows} rows in {:.2}s, after waiting {:.2}s for a connection: {}",
        chunk + 1,
        timing.total - timing.waited,
        timing.waited,
        String::from_utf8_lossy(query)
    )
}

/// A query of sampler `index` as its errors show it: in full with `debug`, or else as its
/// outline, which writes each list of values as the column they come from.
fn shown_query(context: &Shared, index: usize, query: &[u8], limit: Option<u64>) -> String {
    if context.options.debug {
        return String::from_utf8_lossy(query).into_owned();
    }
    let mut outline = context.plan.query_outline(index, context.source.dialect());
    push_limit(&mut outline, limit);
    String::from_utf8_lossy(&outline).into_owned()
}

fn push_limit(query: &mut Vec<u8>, limit: Option<u64>) {
    if let Some(limit) = limit {
        query.extend_from_slice(format!(" LIMIT {limit}").as_bytes());
    }
}

/// Gathers one query's rows, as literals, into batches, and writes each batch out once it's full.
struct Batcher<'query> {
    context: &'query Shared,
    index: usize,
    table: &'query str,
    names: Vec<String>,
    keep: Keep<'query>,
    sanitize: Placed<'query>,
    batch: Vec<Vec<Vec<u8>>>,
    /// The most rows in a batch: the table's own `batch_rows`, or else `--batch-rows`.
    batch_rows: usize,
    returned: u64,
    /// Where to count the rows the query has received, when something shows them.
    ticket: Option<&'query QueryTicket<'query>>,
    /// Where to note how long a send waited for the writer.
    writer_wait: &'query WriterWait,
}

impl<'query> Batcher<'query> {
    /// Starts on the rows of a query of sampler `index`, whose columns are `names`, with values
    /// written as `kinds`. Counts the rows it receives on `ticket`, when there is one, and notes
    /// on `writer_wait` how long a send waits for the writer. Fails if the query lacks a column
    /// that other samplers or a sanitize rule need.
    fn try_new(
        context: &'query Shared,
        index: usize,
        names: &[String],
        kinds: &[Kind],
        ticket: Option<&'query QueryTicket<'query>>,
        writer_wait: &'query WriterWait,
    ) -> Result<Self> {
        let sampler = &context.plan.samplers[index];
        let table = sampler.table.as_str();
        let mut named = None;
        if let Some(name) = &sampler.name
            && let Some(columns) = context.plan.named_keep.get(name)
        {
            named = Some(NamedKeep {
                name,
                columns: kept_columns(columns, names, table)?,
            });
        }
        let keep = Keep {
            table: kept_columns(&context.plan.tables[table].keep, names, table)?,
            named,
            identity: identity_positions(context.primary_keys.get(table), names),
        };
        let sanitize = context.sanitizer.place(table, names, kinds)?;
        let batch_rows = context.plan.tables[table]
            .batch_rows
            .unwrap_or(context.options.batch_rows);
        Ok(Self {
            context,
            index,
            table,
            names: names.to_vec(),
            keep,
            sanitize,
            batch: Vec::with_capacity(batch_rows),
            batch_rows,
            returned: 0,
            ticket,
            writer_wait,
        })
    }

    /// Adds a row of literals, and writes the batch out once it's full.
    async fn push_row(&mut self, row: Vec<Vec<u8>>) -> Result<()> {
        self.batch.push(row);
        self.returned += 1;
        if self.batch.len() >= self.batch_rows {
            let full = mem::replace(&mut self.batch, Vec::with_capacity(self.batch_rows));
            self.write(full).await?;
        }
        Ok(())
    }

    /// Writes out the last batch. Returns the number of rows the query returned.
    async fn finish(mut self) -> Result<u64> {
        let last = mem::take(&mut self.batch);
        self.write(last).await?;
        Ok(self.returned)
    }

    async fn write(&self, batch: Vec<Vec<Vec<u8>>>) -> Result<()> {
        // Once per batch, never per row.
        if let Some(ticket) = self.ticket {
            ticket.add_rows(batch.len() as u64);
        }
        let statement = build_statement(
            self.context,
            self.index,
            self.table,
            &self.names,
            &self.keep,
            &self.sanitize,
            batch,
        )?;
        match statement {
            Some(statement) => self.queue(statement).await,
            None => Ok(()),
        }
    }

    /// Hands `statement` to the writer. When its queue is full, the query waits for room, and
    /// says so while it does.
    async fn queue(&self, statement: Statement) -> Result<()> {
        let context = self.context;
        let message = match context.output.try_send(Message::Statement(statement)) {
            Ok(()) => {
                context.report_queue();
                return Ok(());
            }
            Err(TrySendError::Full(message)) => message,
            Err(TrySendError::Closed(_)) => return Err(output_stopped()),
        };
        if let Some(ticket) = self.ticket {
            ticket.waits_for_writer(true);
        }
        context.report_queue();
        let blocked = Instant::now();
        let sent = context.output.send(message).await;
        self.writer_wait.record(blocked.elapsed());
        if let Some(ticket) = self.ticket {
            ticket.waits_for_writer(false);
        }
        sent.map_err(|_| output_stopped())?;
        context.report_queue();
        Ok(())
    }
}

impl RowSink for Batcher<'_> {
    async fn push(&mut self, row: Vec<Vec<u8>>) -> Result<()> {
        self.push_row(row).await
    }
}

/// The columns of a reference whose values are remembered.
#[derive(Debug, Clone, PartialEq)]
struct KeptColumn<'plan> {
    columns: &'plan Columns,
    /// Where each of the columns sits in the query's rows.
    positions: Vec<usize>,
}

/// The columns of a query's rows to remember for the sampler's own name.
#[derive(Debug, Clone, PartialEq)]
struct NamedKeep<'plan> {
    name: &'plan str,
    columns: Vec<KeptColumn<'plan>>,
}

/// Which columns of a query's rows to remember: for the table, and for the sampler's own name.
/// Also which tell the table's rows apart.
#[derive(Debug, Clone, PartialEq)]
struct Keep<'plan> {
    table: Vec<KeptColumn<'plan>>,
    named: Option<NamedKeep<'plan>>,
    /// Where the table's primary key columns sit in the query's rows, which tell its rows apart.
    /// Empty when the table has no known key, and whole rows tell them apart.
    identity: Vec<usize>,
}

/// Finds where each of `columns` sits among a query's column `names`. Fails if `table` lacks one.
fn kept_columns<'plan>(
    kept_columns: &'plan BTreeSet<Columns>,
    names: &[String],
    table: &str,
) -> Result<Vec<KeptColumn<'plan>>> {
    let mut kept = Vec::with_capacity(kept_columns.len());
    for columns in kept_columns {
        let mut positions = Vec::with_capacity(columns.as_slice().len());
        for name in columns.iter() {
            let position = names
                .iter()
                .position(|found| found == name)
                .ok_or_else(|| {
                    anyhow!("{table} has no column {name}, which another sampler depends on")
                })?;
            positions.push(position);
        }
        kept.push(KeptColumn { columns, positions });
    }
    Ok(kept)
}

/// Finds where the columns of a table's primary key `key` sit among a query's column `names`.
/// Returns none when the table has no known key or the query lacks one of its columns, so whole
/// rows tell its rows apart.
#[must_use]
fn identity_positions(key: Option<&Vec<String>>, names: &[String]) -> Vec<usize> {
    let Some(key) = key else {
        return Vec::new();
    };
    let positions: Option<Vec<usize>> = key
        .iter()
        .map(|column| names.iter().position(|name| name == column))
        .collect();
    positions.unwrap_or_default()
}

/// Turns the `batch` of sampler `index`'s rows into one INSERT. Drops the rows the table already
/// has, remembers the values the table's children need, and replaces the sanitized values. Returns
/// nothing when no row is left.
fn build_statement(
    context: &Shared,
    index: usize,
    table: &str,
    names: &[String],
    keep: &Keep<'_>,
    sanitize: &Placed<'_>,
    batch: Vec<Vec<Vec<u8>>>,
) -> Result<Option<Statement>> {
    // Reused for every composite key of the batch.
    let mut tuple: Vec<u8> = Vec::new();

    // A named sampler's keys come from every row it returned, even rows another sampler of the
    // table already wrote.
    if let Some(named) = &keep.named {
        let mut state = lock(&context.named[named.name]);
        for row in &batch {
            for column in &named.columns {
                let keys = state
                    .keys
                    .get_mut(column.columns)
                    .expect("a named sampler's state has a key set per kept column");
                remember(keys, row, &column.positions, &mut tuple);
            }
        }
    }

    let returned = batch.len() as u64;
    let mut rows = {
        let dedupe = context.plan.tables[table].dedupe;
        let mut state = lock(&context.tables[table]);
        let mut rows = Vec::with_capacity(batch.len());
        for row in batch {
            if dedupe && !state.seen.insert(identity_hash(&row, &keep.identity)) {
                continue;
            }
            for column in &keep.table {
                let keys = state
                    .keys
                    .get_mut(column.columns)
                    .expect("a table's state has a key set per kept column");
                remember(keys, &row, &column.positions, &mut tuple);
            }
            rows.push(row);
        }
        state.rows += rows.len() as u64;
        context.progress.add_rows(rows.len() as u64);
        rows
    };
    if let Some(board) = &context.board {
        board.wrote(index, returned, rows.len() as u64);
    }
    if let Err(written) = context.row_cap.add(rows.len() as u64) {
        let max = context
            .options
            .max_rows
            .expect("only a run with a cap goes over it");
        // Only on the way out, so locking each table here costs nothing on the hot path.
        let counts: BTreeMap<&str, u64> = context
            .tables
            .iter()
            .map(|(name, state)| (name.as_str(), lock(state).rows))
            .collect();
        return Err(too_many_rows(written, max, counts.into_iter()));
    }

    // After dedupe and keys, which need the original values, and only for rows that are written.
    if !sanitize.is_empty() {
        let mut scratch = Scratch::default();
        for row in &mut rows {
            sanitize.apply(row, &mut scratch);
        }
    }

    if rows.is_empty() {
        return Ok(None);
    }
    let on_conflict = match context.options.on_conflict {
        Conflict::Fail => OnConflict::Fail,
        Conflict::Skip => OnConflict::Skip,
        Conflict::Update => OnConflict::Update {
            key: context.primary_keys.get(table).map_or(&[], Vec::as_slice),
        },
    };
    let sql = sql::insert(context.source.dialect(), table, names, &rows, on_conflict);
    Ok(Some(Statement {
        sql,
        sampler: Some(index),
        rows: rows.len(),
    }))
}

/// Remembers the value `row` holds in a kept column in `keys`: its literal, or for a composite
/// reference the literals of its columns as a tuple, such as `(1, 2)`, which `IN` takes as it is.
/// A NULL in any of the columns points at nothing, so nothing is remembered. `tuple` is scratch
/// space, reused from row to row.
fn remember(keys: &mut KeySet, row: &[Vec<u8>], positions: &[usize], tuple: &mut Vec<u8>) {
    if let [position] = positions {
        if row[*position] != sql::NULL {
            keys.insert(&row[*position]);
        }
        return;
    }
    tuple.clear();
    tuple.push(b'(');
    for (index, &position) in positions.iter().enumerate() {
        if row[position] == sql::NULL {
            return;
        }
        if index > 0 {
            tuple.extend_from_slice(b", ");
        }
        tuple.extend_from_slice(&row[position]);
    }
    tuple.push(b')');
    keys.insert(tuple);
}

/// Hashes the values that tell a row apart: the ones at `identity`, or every value when it is
/// empty.
#[must_use]
fn identity_hash(row: &[Vec<u8>], identity: &[usize]) -> u128 {
    if identity.is_empty() {
        row_hash(row)
    } else {
        hash_literals(identity.iter().map(|&position| &row[position]))
    }
}

#[must_use]
fn row_hash(row: &[Vec<u8>]) -> u128 {
    hash_literals(row.iter())
}

#[must_use]
fn hash_literals<'row>(literals: impl Iterator<Item = &'row Vec<u8>>) -> u128 {
    // Each value's length goes first, so moving a byte between columns changes the hash.
    let mut hasher = xxh3::Xxh3::new();
    for literal in literals {
        hasher.update(&(literal.len() as u64).to_le_bytes());
        hasher.update(literal);
    }
    hasher.digest128()
}

/// Prints a line of the run's log, or keeps it on the progress board when a display owns the
/// terminal.
fn log(context: &Shared, message: &str) {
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
    use crate::sql::Dialect;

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
        let source = Source::try_new(Dialect::MySql, "mysql://root@127.0.0.1:1/shop", 1)?;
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
            let mut batcher = Batcher::try_new(&context, sampler, &names, &kinds, None, &wait)?;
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
