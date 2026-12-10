//! What a run is doing right now: its phase, the queries in flight, and what the writer does, for
//! a display to read.
//!
//! The progress board says how far each sampler got. This says what each query is up to, which is
//! what you need when one of them seems stuck, and what the writer is up to: its queue, the
//! statement it runs, the rows it ran for each sampler and its commits. A query registers once when
//! it starts and once when it ends, and adds its rows once per batch, never per row. The writer
//! reports once per statement.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::plan::SamplerId;

const PHASE_BITS: u32 = 8;
const STEP_BITS: u32 = 28;
/// The most steps a phase counts, far above the tables of any plan.
const MOST_STEPS: usize = (1 << STEP_BITS) - 1;

/// How many of the slowest finished queries are kept.
const SLOWEST: usize = 5;

/// What the run as a whole is doing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Phase {
    /// Connecting and reading what the run needs before it asks for any rows.
    #[default]
    Starting,
    /// Reading each table's definition from the source, for the tables the run creates.
    ReadingDefinitions,
    /// A target creates, replaces or empties its tables.
    PreparingTables,
    /// Reading the primary keys that tell duplicate rows apart.
    ReadingKeys,
    /// Running the samplers' queries.
    Extracting,
    /// Every query is done. The writer finishes its queue, and a target commits.
    Finishing,
    /// The run worked: the output has every row, and a target committed.
    Finished,
}

impl Phase {
    fn from_u8(value: u8) -> Self {
        match value {
            0 => Self::Starting,
            1 => Self::ReadingDefinitions,
            2 => Self::PreparingTables,
            3 => Self::ReadingKeys,
            4 => Self::Extracting,
            5 => Self::Finishing,
            _ => Self::Finished,
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Self::Starting => 0,
            Self::ReadingDefinitions => 1,
            Self::PreparingTables => 2,
            Self::ReadingKeys => 3,
            Self::Extracting => 4,
            Self::Finishing => 5,
            Self::Finished => 6,
        }
    }
}

/// How far a phase that counts its steps got: the definitions read, or the statements a target
/// ran on its tables.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Steps {
    pub done: usize,
    pub of: usize,
}

/// Where a query is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryState {
    /// Waiting for one of the source's connections.
    Queued,
    /// Sent to the source. It is either still working on it or sending rows back, and the rows
    /// that arrived say which.
    Running,
    /// Holds a batch of rows that waits for room in the writer's full queue, so the source's
    /// rows stop until the writer catches up.
    Blocked,
}

/// When a target commits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Commits {
    /// Never: the output is a SQL file.
    #[default]
    Never,
    /// Once, when the whole run worked.
    AtTheEnd,
    /// As each table finishes, and together for the tables of a dependency cycle.
    PerTable,
}

/// What the writer is doing when it isn't waiting for the next message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Work {
    /// Running an INSERT with rows of this sampler.
    Statement { sampler: SamplerId },
    /// Making the target's tables ready: creating, replacing or emptying them.
    Prepare,
    /// Committing.
    Commit,
}

/// What the writer is busy with, and for how long.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Busy {
    pub work: Work,
    /// How long it has done that work.
    pub running_for: Duration,
}

/// The last commit that finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastCommit {
    /// How long ago it ended.
    pub ended_ago: Duration,
    /// How long it took.
    pub took: Duration,
}

/// What the writer, which runs the statements against the output, is doing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Writer {
    /// Statements waiting for it.
    pub waiting: usize,
    /// The most statements its queue holds. A full queue slows the queries down.
    pub capacity: usize,
    /// Statements it has finished.
    pub written: u64,
    /// What it runs now, or nothing while it waits for the next message.
    pub busy: Option<Busy>,
    /// When it commits.
    pub commits: Commits,
    /// The last commit that finished, or nothing before the first.
    pub last_commit: Option<LastCommit>,
    /// Commits that wait for room in the full queue, because their tables finished while it was
    /// full. A target commits them once the writer reaches them.
    pub commits_waiting: usize,
}

/// A query that has not finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InFlight {
    /// The sampler it belongs to.
    pub sampler: SamplerId,
    /// Which of the sampler's queries it is, counted from 0.
    pub chunk: usize,
    /// How many queries the sampler runs.
    pub of: usize,
    pub state: QueryState,
    /// How long ago it started, including the time it waited for a connection.
    pub age: Duration,
    /// Rows received so far, in whole batches.
    pub rows: u64,
}

/// A query that finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Finished {
    pub sampler: SamplerId,
    pub chunk: usize,
    pub of: usize,
    /// From start to finish, including the wait for a connection.
    pub took: Duration,
    pub rows: u64,
}

/// What [`Activity`] held at one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub phase: Phase,
    /// How far the phase got, when it counts its steps.
    pub steps: Steps,
    pub writer: Writer,
    /// The rows the writer has run, by index into `Plan::samplers`. Empty when the activity
    /// doesn't know its samplers.
    pub landed: Vec<u64>,
    /// The queries that haven't finished, oldest first.
    pub in_flight: Vec<InFlight>,
    /// How many queries finished so far.
    pub finished: u64,
    /// The slowest finished queries, slowest first.
    pub slowest: Vec<Finished>,
}

#[derive(Debug)]
struct Flight {
    sampler: SamplerId,
    chunk: usize,
    of: usize,
    started: Instant,
    connected: AtomicBool,
    /// Whether it waits for room in the writer's queue.
    blocked: AtomicBool,
    rows: AtomicU64,
}

/// The run's activity. Written by extraction tasks, read by the display.
#[derive(Debug, Default)]
pub struct Activity {
    /// The phase and how far it got, in one word so a display never reads one phase's words
    /// with another's count: the phase in the low [`PHASE_BITS`], then `done` and `of` in
    /// [`STEP_BITS`] each.
    phase: AtomicU64,
    waiting: AtomicUsize,
    capacity: AtomicUsize,
    written: AtomicU64,
    /// What the writer is doing and since when, or nothing while it waits.
    busy: Mutex<Option<(Instant, Work)>>,
    commits: AtomicU8,
    /// When the last commit ended, and how long it took.
    last_commit: Mutex<Option<(Instant, Duration)>>,
    /// Commits that wait for room in the writer's queue.
    commits_waiting: AtomicUsize,
    /// Rows the writer has run, by sampler.
    landed: Vec<AtomicU64>,
    next_id: AtomicU64,
    flights: Mutex<HashMap<u64, Arc<Flight>>>,
    finished: AtomicU64,
    slowest: Mutex<Vec<Finished>>,
}

/// A query that counts as in flight until this is dropped.
#[derive(Debug)]
#[must_use = "the query counts as in flight until the ticket is dropped"]
pub struct QueryTicket<'activity> {
    activity: &'activity Activity,
    id: u64,
    flight: Arc<Flight>,
}

impl Activity {
    /// Starts with no queries, counting the rows the writer runs for each of `samplers`.
    #[must_use]
    pub fn new_with_samplers(samplers: usize) -> Self {
        Self {
            landed: (0..samplers).map(|_| AtomicU64::new(0)).collect(),
            ..Self::default()
        }
    }

    /// Records what the run as a whole is doing, in a phase that counts no steps.
    pub fn set_phase(&self, phase: Phase) {
        self.set_steps(phase, 0, 0);
    }

    /// Records that the run is in `phase`, and got `done` of its `of` steps done.
    pub fn set_steps(&self, phase: Phase, done: usize, of: usize) {
        let done = done.min(MOST_STEPS) as u64;
        let of = of.min(MOST_STEPS) as u64;
        let word = of << (PHASE_BITS + STEP_BITS) | done << PHASE_BITS | u64::from(phase.to_u8());
        self.phase.store(word, Ordering::Relaxed);
    }

    /// Records how many statements wait for the writer, out of the `capacity` its queue holds. The
    /// writer says so as it takes a statement, and a query as it adds one.
    pub fn set_writer_queue(&self, waiting: usize, capacity: usize) {
        self.waiting.store(waiting, Ordering::Relaxed);
        self.capacity.store(capacity, Ordering::Relaxed);
    }

    /// Notes that query `chunk` of the `of` that sampler `sampler` runs started, and is waiting
    /// for a connection.
    pub fn begin_query(&self, sampler: SamplerId, chunk: usize, of: usize) -> QueryTicket<'_> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let flight = Arc::new(Flight {
            sampler,
            chunk,
            of,
            started: Instant::now(),
            connected: AtomicBool::new(false),
            blocked: AtomicBool::new(false),
            rows: AtomicU64::new(0),
        });
        self.flights
            .lock()
            .expect("no task panics while it holds the flights")
            .insert(id, Arc::clone(&flight));
        QueryTicket {
            activity: self,
            id,
            flight,
        }
    }

    /// Records when the writer commits.
    pub fn set_commits(&self, commits: Commits) {
        self.commits.store(
            match commits {
                Commits::Never => 0,
                Commits::AtTheEnd => 1,
                Commits::PerTable => 2,
            },
            Ordering::Relaxed,
        );
    }

    /// Notes that the writer started running a statement with rows of sampler `sampler`, or one
    /// that makes the tables ready when there is no sampler.
    pub fn writer_began(&self, sampler: Option<SamplerId>) {
        self.work_began(match sampler {
            Some(sampler) => Work::Statement { sampler },
            None => Work::Prepare,
        });
    }

    /// Notes that the writer finished the statement it was running, which held `rows` rows of
    /// sampler `sampler`, or of none.
    pub fn writer_ended(&self, sampler: Option<SamplerId>, rows: usize) {
        *self.lock_busy() = None;
        self.written.fetch_add(1, Ordering::Relaxed);
        let landed = sampler.and_then(|sampler| self.landed.get(sampler.index()));
        if let Some(landed) = landed {
            landed.fetch_add(rows as u64, Ordering::Relaxed);
        }
    }

    /// Notes that a commit has to wait for room in the writer's queue.
    pub fn commit_waiting(&self) {
        self.commits_waiting.fetch_add(1, Ordering::Relaxed);
    }

    /// Notes that a commit that waited got its place in the writer's queue.
    pub fn commit_queued(&self) {
        self.commits_waiting.fetch_sub(1, Ordering::Relaxed);
    }

    /// Notes that the writer started a commit.
    pub fn commit_began(&self) {
        self.work_began(Work::Commit);
    }

    /// Notes that the writer finished its commit, and remembers how long it took.
    pub fn commit_ended(&self) {
        let ended = Instant::now();
        let began = self.lock_busy().take();
        if let Some((since, _)) = began {
            *self
                .last_commit
                .lock()
                .expect("no task panics while it holds the last commit") =
                Some((ended, ended.saturating_duration_since(since)));
        }
    }

    fn work_began(&self, work: Work) {
        *self.lock_busy() = Some((Instant::now(), work));
    }

    fn lock_busy(&self) -> MutexGuard<'_, Option<(Instant, Work)>> {
        self.busy
            .lock()
            .expect("no task panics while it holds the writer's clock")
    }

    /// Counts `flight` as finished after `took`, and keeps it if it is among the slowest.
    fn finished_after(&self, flight: &Flight, took: Duration) {
        self.finished.fetch_add(1, Ordering::Relaxed);
        let done = Finished {
            sampler: flight.sampler,
            chunk: flight.chunk,
            of: flight.of,
            took,
            rows: flight.rows.load(Ordering::Relaxed),
        };
        let mut slowest = self
            .slowest
            .lock()
            .expect("no task panics while it holds the slowest queries");
        // After any query that took as long, so equals stay in the order they finished.
        let position = slowest
            .iter()
            .position(|kept| kept.took < took)
            .unwrap_or(slowest.len());
        if position < SLOWEST {
            slowest.insert(position, done);
            slowest.truncate(SLOWEST);
        }
    }

    /// Returns what the run is doing at `now`.
    #[must_use]
    pub fn snapshot(&self, now: Instant) -> Snapshot {
        // Only the handles are copied under the lock, so starting and ending queries wait for a
        // moment at most.
        let mut flights: Vec<(u64, Arc<Flight>)> = self
            .flights
            .lock()
            .expect("no task panics while it holds the flights")
            .iter()
            .map(|(id, flight)| (*id, Arc::clone(flight)))
            .collect();
        // The id breaks ties between queries that started at the same instant.
        flights.sort_by_key(|(id, flight)| (flight.started, *id));
        let in_flight = flights
            .iter()
            .map(|(_, flight)| InFlight {
                sampler: flight.sampler,
                chunk: flight.chunk,
                of: flight.of,
                state: if flight.blocked.load(Ordering::Relaxed) {
                    QueryState::Blocked
                } else if flight.connected.load(Ordering::Relaxed) {
                    QueryState::Running
                } else {
                    QueryState::Queued
                },
                age: now.saturating_duration_since(flight.started),
                rows: flight.rows.load(Ordering::Relaxed),
            })
            .collect();
        let phase = self.phase.load(Ordering::Relaxed);
        Snapshot {
            phase: Phase::from_u8((phase & ((1 << PHASE_BITS) - 1)) as u8),
            steps: Steps {
                done: (phase >> PHASE_BITS) as usize & MOST_STEPS,
                of: (phase >> (PHASE_BITS + STEP_BITS)) as usize & MOST_STEPS,
            },
            writer: Writer {
                waiting: self.waiting.load(Ordering::Relaxed),
                capacity: self.capacity.load(Ordering::Relaxed),
                written: self.written.load(Ordering::Relaxed),
                busy: self.lock_busy().map(|(since, work)| Busy {
                    work,
                    running_for: now.saturating_duration_since(since),
                }),
                commits: match self.commits.load(Ordering::Relaxed) {
                    0 => Commits::Never,
                    1 => Commits::AtTheEnd,
                    _ => Commits::PerTable,
                },
                last_commit: self
                    .last_commit
                    .lock()
                    .expect("no task panics while it holds the last commit")
                    .map(|(ended, took)| LastCommit {
                        ended_ago: now.saturating_duration_since(ended),
                        took,
                    }),
                commits_waiting: self.commits_waiting.load(Ordering::Relaxed),
            },
            landed: self
                .landed
                .iter()
                .map(|rows| rows.load(Ordering::Relaxed))
                .collect(),
            in_flight,
            finished: self.finished.load(Ordering::Relaxed),
            slowest: self
                .slowest
                .lock()
                .expect("no task panics while it holds the slowest queries")
                .clone(),
        }
    }
}

impl QueryTicket<'_> {
    /// Notes that the query got a connection and went to the source.
    pub fn connected(&self) {
        self.flight.connected.store(true, Ordering::Relaxed);
    }

    /// Notes that the query waits for room in the writer's queue, or that it stopped waiting.
    pub fn waits_for_writer(&self, waits: bool) {
        self.flight.blocked.store(waits, Ordering::Relaxed);
    }

    /// Adds `rows` to those the query received.
    pub fn add_rows(&self, rows: u64) {
        self.flight.rows.fetch_add(rows, Ordering::Relaxed);
    }
}

impl Drop for QueryTicket<'_> {
    fn drop(&mut self) {
        self.activity
            .flights
            .lock()
            .expect("no task panics while it holds the flights")
            .remove(&self.id);
        self.activity
            .finished_after(&self.flight, self.flight.started.elapsed());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flight_of(activity: &Activity) -> InFlight {
        let seen = activity.snapshot(Instant::now());
        assert_eq!(seen.in_flight.len(), 1, "{seen:?}");
        seen.in_flight[0]
    }

    #[test]
    fn a_query_is_queued_until_it_gets_a_connection() {
        let activity = Activity::default();
        let ticket = activity.begin_query(SamplerId::new(3), 1, 4);

        let queued = flight_of(&activity);
        assert_eq!(
            (queued.sampler, queued.chunk, queued.of),
            (SamplerId::new(3), 1, 4)
        );
        assert_eq!(queued.state, QueryState::Queued);
        assert_eq!(queued.rows, 0);

        ticket.connected();
        assert_eq!(flight_of(&activity).state, QueryState::Running);
    }

    #[test]
    fn a_query_that_waits_for_the_writer_says_so_until_the_queue_has_room() {
        let activity = Activity::default();
        let ticket = activity.begin_query(SamplerId::new(0), 0, 1);
        ticket.connected();

        ticket.waits_for_writer(true);
        assert_eq!(flight_of(&activity).state, QueryState::Blocked);

        ticket.waits_for_writer(false);
        assert_eq!(flight_of(&activity).state, QueryState::Running);
    }

    #[test]
    fn commits_that_wait_for_room_in_the_queue_are_counted_until_they_get_it() {
        let activity = Activity::default();
        assert_eq!(activity.snapshot(Instant::now()).writer.commits_waiting, 0);

        activity.commit_waiting();
        activity.commit_waiting();
        assert_eq!(activity.snapshot(Instant::now()).writer.commits_waiting, 2);

        activity.commit_queued();
        assert_eq!(activity.snapshot(Instant::now()).writer.commits_waiting, 1);
    }

    #[test]
    fn a_query_adds_up_the_rows_it_receives() {
        let activity = Activity::default();
        let ticket = activity.begin_query(SamplerId::new(0), 0, 1);
        ticket.connected();

        ticket.add_rows(500);
        ticket.add_rows(250);

        assert_eq!(flight_of(&activity).rows, 750);
    }

    #[test]
    fn a_dropped_ticket_leaves_the_flight_and_is_counted_as_finished() {
        let activity = Activity::default();
        let ticket = activity.begin_query(SamplerId::new(0), 0, 1);
        ticket.add_rows(10);
        drop(ticket);

        let seen = activity.snapshot(Instant::now());
        assert!(seen.in_flight.is_empty(), "{seen:?}");
        assert_eq!(seen.finished, 1);
        assert_eq!(seen.slowest.len(), 1, "{seen:?}");
        assert_eq!(seen.slowest[0].rows, 10, "it remembers the rows it got");
    }

    #[test]
    fn queries_come_oldest_first_with_how_long_they_have_run() {
        let activity = Activity::default();
        let _first = activity.begin_query(SamplerId::new(1), 0, 1);
        let _second = activity.begin_query(SamplerId::new(2), 0, 1);

        let later = Instant::now() + Duration::from_secs(90);
        let seen = activity.snapshot(later);

        let samplers: Vec<SamplerId> = seen.in_flight.iter().map(|query| query.sampler).collect();
        assert_eq!(
            samplers,
            [SamplerId::new(1), SamplerId::new(2)],
            "the one that started first leads"
        );
        assert!(seen.in_flight[0].age >= Duration::from_secs(90), "{seen:?}");
    }

    #[test]
    fn it_keeps_only_the_slowest_finished_queries_slowest_first() {
        let activity = Activity::default();
        for (sampler, seconds) in [(0, 4), (1, 9), (2, 1), (3, 7), (4, 3), (5, 8), (6, 2)] {
            activity.finished_after(
                &Flight {
                    sampler: SamplerId::new(sampler),
                    chunk: 0,
                    of: 1,
                    started: Instant::now(),
                    connected: AtomicBool::new(true),
                    blocked: AtomicBool::new(false),
                    rows: AtomicU64::new(0),
                },
                Duration::from_secs(seconds),
            );
        }

        let seen = activity.snapshot(Instant::now());
        let kept: Vec<(usize, u64)> = seen
            .slowest
            .iter()
            .map(|query| (query.sampler.index(), query.took.as_secs()))
            .collect();
        assert_eq!(kept, [(1, 9), (5, 8), (3, 7), (0, 4), (4, 3)]);
        assert_eq!(seen.finished, 7, "all of them count, not only the kept");
    }

    #[test]
    fn it_reports_the_phase_and_the_writer_queue() {
        let activity = Activity::default();
        assert_eq!(activity.snapshot(Instant::now()).phase, Phase::Starting);

        activity.set_phase(Phase::Extracting);
        activity.set_writer_queue(200, 256);

        let seen = activity.snapshot(Instant::now());
        assert_eq!(seen.phase, Phase::Extracting);
        assert_eq!(
            seen.writer,
            Writer {
                waiting: 200,
                capacity: 256,
                ..Writer::default()
            }
        );
    }

    #[test]
    fn the_writer_is_busy_only_while_it_runs_a_statement() {
        let activity = Activity::default();
        let idle = activity.snapshot(Instant::now()).writer;
        assert_eq!((idle.written, idle.busy), (0, None));

        activity.writer_began(Some(SamplerId::new(0)));
        let later = Instant::now() + Duration::from_secs(40);
        let busy = activity.snapshot(later).writer;
        assert!(
            busy.busy
                .is_some_and(|busy| busy.running_for >= Duration::from_secs(40)),
            "it says how long the statement has run: {busy:?}"
        );
        assert_eq!(busy.written, 0, "a statement counts once it ends");

        activity.writer_ended(Some(SamplerId::new(0)), 1);
        let done = activity.snapshot(later).writer;
        assert_eq!((done.written, done.busy), (1, None));
    }

    #[test]
    fn the_writer_says_which_sampler_s_statement_it_runs() {
        let activity = Activity::new_with_samplers(4);

        activity.writer_began(Some(SamplerId::new(3)));

        let busy = activity.snapshot(Instant::now()).writer.busy;
        assert_eq!(
            busy.map(|busy| busy.work),
            Some(Work::Statement {
                sampler: SamplerId::new(3)
            })
        );
    }

    #[test]
    fn a_statement_with_no_sampler_makes_the_tables_ready_and_holds_no_rows() {
        let activity = Activity::new_with_samplers(2);

        activity.writer_began(None);
        let busy = activity.snapshot(Instant::now()).writer.busy;
        assert_eq!(busy.map(|busy| busy.work), Some(Work::Prepare));

        activity.writer_ended(None, 0);
        let seen = activity.snapshot(Instant::now());
        assert_eq!(seen.writer.busy, None);
        assert_eq!(seen.writer.written, 1, "it counts as a statement");
        assert_eq!(seen.landed, [0, 0], "no sampler's rows landed: {seen:?}");
    }

    #[test]
    fn each_statement_adds_its_rows_to_its_sampler_once_it_ran() {
        let activity = Activity::new_with_samplers(2);

        activity.writer_began(Some(SamplerId::new(1)));
        assert_eq!(activity.snapshot(Instant::now()).landed, [0, 0]);
        activity.writer_ended(Some(SamplerId::new(1)), 500);
        activity.writer_began(Some(SamplerId::new(1)));
        activity.writer_ended(Some(SamplerId::new(1)), 250);
        activity.writer_began(Some(SamplerId::new(0)));
        activity.writer_ended(Some(SamplerId::new(0)), 7);

        assert_eq!(activity.snapshot(Instant::now()).landed, [7, 750]);
    }

    #[test]
    fn rows_of_a_sampler_the_activity_doesnt_know_are_not_counted() {
        let activity = Activity::default();

        activity.writer_began(Some(SamplerId::new(5)));
        activity.writer_ended(Some(SamplerId::new(5)), 100);

        let seen = activity.snapshot(Instant::now());
        assert_eq!(seen.writer.written, 1, "the statement still counts");
        assert!(seen.landed.is_empty(), "{seen:?}");
    }

    #[test]
    fn a_commit_is_work_that_is_not_a_statement_and_leaves_its_time_behind() {
        let activity = Activity::default();
        assert_eq!(activity.snapshot(Instant::now()).writer.last_commit, None);

        activity.commit_began();
        let later = Instant::now() + Duration::from_secs(30);
        let busy = activity.snapshot(later).writer.busy;
        assert_eq!(busy.map(|busy| busy.work), Some(Work::Commit));

        activity.commit_ended();
        let later = Instant::now() + Duration::from_secs(30);
        let writer = activity.snapshot(later).writer;
        assert_eq!(writer.busy, None);
        assert_eq!(writer.written, 0, "a commit is no statement");
        let last = writer.last_commit.expect("it remembers the commit");
        assert!(
            last.took < Duration::from_secs(5),
            "it took no time in this test: {last:?}"
        );
        assert!(
            last.ended_ago >= Duration::from_secs(30),
            "it says how long ago the commit ended: {last:?}"
        );
    }

    #[test]
    fn the_writer_says_when_it_commits() {
        let activity = Activity::default();
        assert_eq!(
            activity.snapshot(Instant::now()).writer.commits,
            Commits::Never,
            "a file has nothing to commit"
        );

        for commits in [Commits::AtTheEnd, Commits::PerTable] {
            activity.set_commits(commits);
            assert_eq!(activity.snapshot(Instant::now()).writer.commits, commits);
        }
    }

    #[test]
    fn it_reports_how_far_a_phase_got() {
        let activity = Activity::default();
        assert_eq!(activity.snapshot(Instant::now()).steps, Steps::default());

        activity.set_steps(Phase::PreparingTables, 645, 1743);

        let seen = activity.snapshot(Instant::now());
        assert_eq!(seen.phase, Phase::PreparingTables);
        assert_eq!(
            seen.steps,
            Steps {
                done: 645,
                of: 1743
            }
        );

        activity.set_phase(Phase::ReadingKeys);

        let seen = activity.snapshot(Instant::now());
        assert_eq!(seen.phase, Phase::ReadingKeys);
        assert_eq!(
            seen.steps,
            Steps::default(),
            "the next phase starts its own count"
        );
    }

    #[test]
    fn every_phase_survives_the_trip_through_its_atomic() {
        for phase in [
            Phase::Starting,
            Phase::ReadingDefinitions,
            Phase::PreparingTables,
            Phase::ReadingKeys,
            Phase::Extracting,
            Phase::Finishing,
            Phase::Finished,
        ] {
            assert_eq!(Phase::from_u8(phase.to_u8()), phase);
        }
    }
}
