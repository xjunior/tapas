//! A line on stderr every minute saying what still runs, so a long query or cycle doesn't leave
//! the log silent.

use std::fmt::Write;
use std::mem;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time;

use crate::duration;
use crate::lock::lock;

/// How often the heartbeat speaks.
pub const INTERVAL: Duration = Duration::from_secs(60);

/// The most samplers and cycles a heartbeat names; the rest are counted.
const MOST_NAMED: usize = 5;

/// What runs right now. Updated once per sampler, cycle, query, batch and statement, never per
/// row.
#[derive(Debug)]
pub struct Progress {
    units: Mutex<Vec<Unit>>,
    queries: AtomicUsize,
    rows: AtomicU64,
    /// What the writer does, in one word so each statement costs it one store: 0 when idle,
    /// otherwise the task in the low [`TASK_BITS`], the queue in the next [`QUEUE_BITS`], and in
    /// the rest the millisecond after `started` that the task began.
    writer: AtomicU64,
    /// The statements the writer finished.
    statements: AtomicU64,
    /// Told once a target ran the statements that make its tables ready.
    prepared: Notify,
    /// What the target warned of as it ran them.
    warnings: Mutex<Vec<String>>,
    started: Instant,
}

impl Default for Progress {
    fn default() -> Self {
        Self {
            units: Mutex::default(),
            queries: AtomicUsize::new(0),
            rows: AtomicU64::new(0),
            writer: AtomicU64::new(0),
            statements: AtomicU64::new(0),
            prepared: Notify::new(),
            warnings: Mutex::default(),
            started: Instant::now(),
        }
    }
}

const TASK_BITS: u32 = 2;
const QUEUE_BITS: u32 = 16;
const WRITING: u64 = 1;
const COMMITTING: u64 = 2;

/// What the writer does at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Writer {
    /// Waiting for something to do.
    Idle,
    /// Running one statement, for `running` so far, with `queued` more waiting behind it.
    Writing { running: Duration, queued: usize },
    /// Committing, for `running` so far, with `queued` statements waiting behind it.
    Committing { running: Duration, queued: usize },
}

#[derive(Debug)]
struct Unit {
    id: u64,
    label: String,
    since: Instant,
}

/// A sampler or cycle that runs until this is dropped.
#[derive(Debug)]
pub struct UnitGuard<'progress> {
    progress: &'progress Progress,
    id: u64,
}

/// A query that runs until this is dropped.
#[derive(Debug)]
pub struct QueryGuard<'progress> {
    progress: &'progress Progress,
}

/// What `Progress` held at one moment.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    /// The samplers and cycles in flight, longest running first, with how long each has run.
    pub units: Vec<(String, Duration)>,
    pub queries: usize,
    pub writer: Writer,
    pub rows: u64,
}

impl Progress {
    /// Notes that `label` (a sampler's origin or a cycle) started running.
    #[must_use]
    pub fn start_unit(&self, label: String) -> UnitGuard<'_> {
        let mut units = self.units.lock().expect("nothing panics holding the units");
        let id = units.last().map_or(0, |unit| unit.id + 1);
        units.push(Unit {
            id,
            label,
            since: Instant::now(),
        });
        UnitGuard { progress: self, id }
    }

    /// Notes that a query started running.
    #[must_use]
    pub fn start_query(&self) -> QueryGuard<'_> {
        self.queries.fetch_add(1, Ordering::Relaxed);
        QueryGuard { progress: self }
    }

    /// Adds `rows` to the count of rows written.
    pub fn add_rows(&self, rows: u64) {
        self.rows.fetch_add(rows, Ordering::Relaxed);
    }

    /// Notes that the writer started a statement, with `queued` more waiting behind it.
    pub fn writer_writes(&self, queued: usize) {
        self.writer_began(WRITING, queued);
    }

    /// Notes that the writer started a commit, with `queued` statements waiting behind it.
    pub fn writer_commits(&self, queued: usize) {
        self.writer_began(COMMITTING, queued);
    }

    /// Notes that the writer finished what it was doing.
    pub fn writer_idle(&self) {
        self.writer.store(0, Ordering::Relaxed);
    }

    /// Notes that the writer finished a statement.
    pub fn statement_written(&self) {
        self.statements.fetch_add(1, Ordering::Relaxed);
    }

    /// Returns how many statements the writer finished.
    #[must_use]
    pub fn statements(&self) -> u64 {
        self.statements.load(Ordering::Relaxed)
    }

    /// Notes that a target ran the statements that make its tables ready, and what it warned of
    /// as it did.
    pub fn tables_prepared(&self, warnings: Vec<String>) {
        *lock(&self.warnings) = warnings;
        self.prepared.notify_one();
    }

    /// Waits until a target ran the statements that make its tables ready, and returns what it
    /// warned of as it did. It returns at once when that already happened.
    pub async fn prepared(&self) -> Vec<String> {
        self.prepared.notified().await;
        mem::take(&mut lock(&self.warnings))
    }

    fn writer_began(&self, task: u64, queued: usize) {
        let began = self.started.elapsed().as_millis() as u64;
        // The queue holds a few hundred statements, far below what its bits can count.
        let queued = queued.min((1 << QUEUE_BITS) - 1) as u64;
        let word = began << (TASK_BITS + QUEUE_BITS) | queued << TASK_BITS | task;
        self.writer.store(word, Ordering::Relaxed);
    }

    /// Returns what the writer does at `now`.
    fn writer(&self, now: Instant) -> Writer {
        let word = self.writer.load(Ordering::Relaxed);
        let queued = (word >> TASK_BITS & ((1 << QUEUE_BITS) - 1)) as usize;
        let began = self.started + Duration::from_millis(word >> (TASK_BITS + QUEUE_BITS));
        let running = now.saturating_duration_since(began);
        match word & ((1 << TASK_BITS) - 1) {
            WRITING => Writer::Writing { running, queued },
            COMMITTING => Writer::Committing { running, queued },
            _ => Writer::Idle,
        }
    }

    /// Returns what runs at `now`.
    #[must_use]
    pub fn snapshot(&self, now: Instant) -> Snapshot {
        let units = self.units.lock().expect("nothing panics holding the units");
        let units = units
            .iter()
            .map(|unit| {
                (
                    unit.label.clone(),
                    now.saturating_duration_since(unit.since),
                )
            })
            .collect();
        Snapshot {
            units,
            queries: self.queries.load(Ordering::Relaxed),
            writer: self.writer(now),
            rows: self.rows.load(Ordering::Relaxed),
        }
    }
}

impl Drop for UnitGuard<'_> {
    fn drop(&mut self) {
        let mut units = self
            .progress
            .units
            .lock()
            .expect("nothing panics holding the units");
        units.retain(|unit| unit.id != self.id);
    }
}

impl Drop for QueryGuard<'_> {
    fn drop(&mut self) {
        self.progress.queries.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Returns the heartbeat line for `snapshot`, or `None` when nothing runs.
#[must_use]
pub fn describe(snapshot: &Snapshot) -> Option<String> {
    if snapshot.units.is_empty() && snapshot.queries == 0 && snapshot.writer == Writer::Idle {
        return None;
    }
    let mut line = String::from("still running: ");
    for (index, (label, running)) in snapshot.units.iter().take(MOST_NAMED).enumerate() {
        if index > 0 {
            line.push_str(", ");
        }
        let _ = write!(line, "{label} for {}", duration::format(*running));
    }
    let unnamed = snapshot.units.len().saturating_sub(MOST_NAMED);
    if unnamed > 0 {
        let _ = write!(line, ", and {unnamed} more");
    }
    if !snapshot.units.is_empty() {
        line.push_str("; ");
    }
    let plural = if snapshot.queries == 1 {
        "query"
    } else {
        "queries"
    };
    let _ = write!(line, "{} {plural} in flight", snapshot.queries);
    match snapshot.writer {
        Writer::Idle => {}
        Writer::Writing { running, queued } => {
            let running = duration::format(running);
            let _ = write!(
                line,
                "; writer: one statement for {running}, {queued} queued"
            );
        }
        Writer::Committing { running, queued } => {
            let running = duration::format(running);
            let _ = write!(line, "; writer: committing for {running}, {queued} queued");
        }
    }
    let _ = write!(line, "; {} rows written", snapshot.rows);
    Some(line)
}

/// The heartbeat task. It stops when this is dropped.
#[derive(Debug)]
pub struct Heartbeat {
    task: JoinHandle<()>,
}

impl Heartbeat {
    /// Calls `emit` with the heartbeat line every `period` while something runs.
    #[must_use]
    pub fn start(
        progress: Arc<Progress>,
        period: Duration,
        mut emit: impl FnMut(String) + Send + 'static,
    ) -> Self {
        let task = tokio::spawn(async move {
            let mut ticks = time::interval_at(time::Instant::now() + period, period);
            loop {
                ticks.tick().await;
                if let Some(line) = describe(&progress.snapshot(Instant::now())) {
                    emit(line);
                }
            }
        });
        Self { task }
    }
}

impl Drop for Heartbeat {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    fn snapshot(units: &[(&str, u64)], queries: usize, rows: u64) -> Snapshot {
        Snapshot {
            units: units
                .iter()
                .map(|(label, seconds)| (label.to_string(), secs(*seconds)))
                .collect(),
            queries,
            writer: Writer::Idle,
            rows,
        }
    }

    fn with_writer(writer: Writer) -> Snapshot {
        Snapshot {
            writer,
            ..snapshot(&[("a", 61)], 2, 10)
        }
    }

    #[test]
    fn says_what_the_writer_does() {
        let writing = describe(&with_writer(Writer::Writing {
            running: secs(12),
            queued: 200,
        }));
        assert_eq!(
            writing.as_deref(),
            Some(
                "still running: a for 1m01s; 2 queries in flight; \
                 writer: one statement for 12s, 200 queued; 10 rows written"
            )
        );
        let committing = describe(&with_writer(Writer::Committing {
            running: secs(75),
            queued: 0,
        }));
        assert_eq!(
            committing.as_deref(),
            Some(
                "still running: a for 1m01s; 2 queries in flight; \
                 writer: committing for 1m15s, 0 queued; 10 rows written"
            )
        );
    }

    #[test]
    fn says_nothing_of_an_idle_writer() {
        let line = describe(&with_writer(Writer::Idle)).expect("a sampler runs");
        assert!(!line.contains("writer"), "{line}");
    }

    #[test]
    fn speaks_while_only_the_writer_works() {
        let snapshot = Snapshot {
            writer: Writer::Writing {
                running: secs(5),
                queued: 3,
            },
            ..snapshot(&[], 0, 7)
        };
        assert_eq!(
            describe(&snapshot).as_deref(),
            Some(
                "still running: 0 queries in flight; writer: one statement for 5s, 3 queued; \
                 7 rows written"
            ),
            "a slow target mustn't look idle once the queries are done"
        );
    }

    #[test]
    fn tracks_what_the_writer_does() {
        let progress = Progress::default();
        assert_eq!(progress.snapshot(Instant::now()).writer, Writer::Idle);

        progress.writer_writes(3);
        let Writer::Writing { running, queued } =
            progress.snapshot(Instant::now() + secs(12)).writer
        else {
            panic!("the writer runs a statement");
        };
        assert!(running >= secs(12), "{running:?}");
        assert_eq!(queued, 3);

        progress.writer_commits(256);
        let Writer::Committing { queued, .. } = progress.snapshot(Instant::now()).writer else {
            panic!("the writer commits");
        };
        assert_eq!(queued, 256);

        progress.writer_idle();
        assert_eq!(progress.snapshot(Instant::now()).writer, Writer::Idle);
    }

    #[test]
    fn says_nothing_when_nothing_runs() {
        assert_eq!(describe(&snapshot(&[], 0, 1_234)), None);
    }

    #[test]
    fn names_what_runs_and_for_how_long() {
        let line = describe(&snapshot(
            &[
                ("apps/shop/tapas.yml sampler #3 (orders)", 3_725),
                ("cycle orders, users", 307),
                ("apps/shop/tapas.yml sampler #1 (users)", 45),
            ],
            3,
            1_234_567,
        ));
        assert_eq!(
            line.as_deref(),
            Some(
                "still running: apps/shop/tapas.yml sampler #3 (orders) for 1h02m, \
                 cycle orders, users for 5m07s, apps/shop/tapas.yml sampler #1 (users) for 45s; \
                 3 queries in flight; 1234567 rows written"
            )
        );
    }

    #[test]
    fn counts_one_query_in_the_singular() {
        let line = describe(&snapshot(&[("a", 61)], 1, 0)).expect("a sampler runs");
        assert_eq!(
            line,
            "still running: a for 1m01s; 1 query in flight; 0 rows written"
        );
    }

    #[test]
    fn names_only_the_longest_running() {
        let units: Vec<(String, u64)> = (1..=7).map(|n| (format!("s{n}"), 100 - n)).collect();
        let units: Vec<(&str, u64)> = units.iter().map(|(l, s)| (l.as_str(), *s)).collect();
        let line = describe(&snapshot(&units, 7, 5)).expect("samplers run");
        assert!(line.contains("s5 for 1m35s, and 2 more;"), "{line}");
        assert!(!line.contains("s6"), "{line}");
    }

    #[test]
    fn tracks_what_is_in_flight() {
        let progress = Progress::default();
        let first = progress.start_unit("first".to_string());
        let second = progress.start_unit("second".to_string());
        let query = progress.start_query();
        progress.add_rows(10);
        progress.add_rows(5);

        let labels = |progress: &Progress| -> Vec<String> {
            progress
                .snapshot(Instant::now())
                .units
                .into_iter()
                .map(|(label, _)| label)
                .collect()
        };
        assert_eq!(labels(&progress), ["first", "second"]);
        let now = progress.snapshot(Instant::now());
        assert_eq!((now.queries, now.rows), (1, 15));

        drop(first);
        assert_eq!(labels(&progress), ["second"], "a finished unit drops out");
        let third = progress.start_unit("third".to_string());
        drop(second);
        assert_eq!(
            labels(&progress),
            ["third"],
            "ids stay apart after one ends"
        );
        drop(query);
        assert_eq!(progress.snapshot(Instant::now()).queries, 0);
        drop(third);
        assert!(progress.snapshot(Instant::now()).units.is_empty());
    }

    #[test]
    fn measures_how_long_a_unit_has_run() {
        let progress = Progress::default();
        let _unit = progress.start_unit("a".to_string());
        let later = Instant::now() + secs(90);
        assert!(progress.snapshot(later).units[0].1 >= secs(90));
    }

    #[tokio::test(start_paused = true)]
    async fn speaks_every_period_while_something_runs_and_stops_when_dropped() {
        let progress = Arc::new(Progress::default());
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&lines);
        let heartbeat = Heartbeat::start(Arc::clone(&progress), secs(60), move |line| {
            sink.lock().expect("test sink").push(line);
        });

        time::sleep(secs(61)).await;
        assert!(
            lines.lock().unwrap().is_empty(),
            "silent while nothing runs"
        );

        let unit = progress.start_unit("a".to_string());
        time::sleep(secs(60)).await;
        assert_eq!(lines.lock().unwrap().len(), 1);
        time::sleep(secs(60)).await;
        assert_eq!(lines.lock().unwrap().len(), 2);

        drop(unit);
        drop(heartbeat);
        time::sleep(secs(300)).await;
        assert_eq!(lines.lock().unwrap().len(), 2, "silent once dropped");
    }
}
