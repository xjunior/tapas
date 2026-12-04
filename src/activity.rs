//! What a run is doing right now: its phase, the queries in flight, and how full the writer's queue
//! is, for a display to read.
//!
//! The progress board says how far each sampler got. This says what each query is up to, which is
//! what you need when one of them seems stuck. A query registers once when it starts and once when
//! it ends, and adds its rows once per batch, never per row.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How many of the slowest finished queries are kept.
const SLOWEST: usize = 5;

/// What the run as a whole is doing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Phase {
    /// Connecting and reading what the run needs before it asks for any rows.
    #[default]
    Starting,
    /// Reading the primary keys that tell duplicate rows apart.
    ReadingKeys,
    /// Running the samplers' queries.
    Extracting,
    /// Every query is done. The writer finishes its queue, and a target commits.
    Finishing,
}

impl Phase {
    fn from_u8(value: u8) -> Self {
        match value {
            0 => Self::Starting,
            1 => Self::ReadingKeys,
            2 => Self::Extracting,
            _ => Self::Finishing,
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Self::Starting => 0,
            Self::ReadingKeys => 1,
            Self::Extracting => 2,
            Self::Finishing => 3,
        }
    }
}

/// Where a query is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryState {
    /// Waiting for one of the source's connections.
    Queued,
    /// Sent to the source. It is either still working on it or sending rows back, and the rows
    /// that arrived say which.
    Running,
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
    /// How long the statement it runs now has run, or nothing while it waits for the next one.
    pub busy_for: Option<Duration>,
}

/// A query that has not finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InFlight {
    /// The index into `Plan::samplers` of the sampler it belongs to.
    pub sampler: usize,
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
    pub sampler: usize,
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
    pub writer: Writer,
    /// The queries that haven't finished, oldest first.
    pub in_flight: Vec<InFlight>,
    /// How many queries finished so far.
    pub finished: u64,
    /// The slowest finished queries, slowest first.
    pub slowest: Vec<Finished>,
}

#[derive(Debug)]
struct Flight {
    sampler: usize,
    chunk: usize,
    of: usize,
    started: Instant,
    connected: AtomicBool,
    rows: AtomicU64,
}

/// The run's activity. Written by extraction tasks, read by the display.
#[derive(Debug, Default)]
pub struct Activity {
    phase: AtomicU8,
    waiting: AtomicUsize,
    capacity: AtomicUsize,
    written: AtomicU64,
    /// When the writer's current statement started, or nothing while it waits.
    busy_since: Mutex<Option<Instant>>,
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
    /// Records what the run as a whole is doing.
    pub fn set_phase(&self, phase: Phase) {
        self.phase.store(phase.to_u8(), Ordering::Relaxed);
    }

    /// Records how many statements wait for the writer, out of the `capacity` its queue holds.
    pub fn set_writer_queue(&self, waiting: usize, capacity: usize) {
        self.waiting.store(waiting, Ordering::Relaxed);
        self.capacity.store(capacity, Ordering::Relaxed);
    }

    /// Notes that query `chunk` of the `of` that sampler `sampler` runs started, and is waiting
    /// for a connection.
    pub fn begin_query(&self, sampler: usize, chunk: usize, of: usize) -> QueryTicket<'_> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let flight = Arc::new(Flight {
            sampler,
            chunk,
            of,
            started: Instant::now(),
            connected: AtomicBool::new(false),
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

    /// Notes that the writer started running a statement.
    pub fn writer_began(&self) {
        *self
            .busy_since
            .lock()
            .expect("no task panics while it holds the writer's clock") = Some(Instant::now());
    }

    /// Notes that the writer finished the statement it was running.
    pub fn writer_ended(&self) {
        *self
            .busy_since
            .lock()
            .expect("no task panics while it holds the writer's clock") = None;
        self.written.fetch_add(1, Ordering::Relaxed);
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
                state: if flight.connected.load(Ordering::Relaxed) {
                    QueryState::Running
                } else {
                    QueryState::Queued
                },
                age: now.saturating_duration_since(flight.started),
                rows: flight.rows.load(Ordering::Relaxed),
            })
            .collect();
        Snapshot {
            phase: Phase::from_u8(self.phase.load(Ordering::Relaxed)),
            writer: Writer {
                waiting: self.waiting.load(Ordering::Relaxed),
                capacity: self.capacity.load(Ordering::Relaxed),
                written: self.written.load(Ordering::Relaxed),
                busy_for: self
                    .busy_since
                    .lock()
                    .expect("no task panics while it holds the writer's clock")
                    .map(|since| now.saturating_duration_since(since)),
            },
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
        let ticket = activity.begin_query(3, 1, 4);

        let queued = flight_of(&activity);
        assert_eq!((queued.sampler, queued.chunk, queued.of), (3, 1, 4));
        assert_eq!(queued.state, QueryState::Queued);
        assert_eq!(queued.rows, 0);

        ticket.connected();
        assert_eq!(flight_of(&activity).state, QueryState::Running);
    }

    #[test]
    fn a_query_adds_up_the_rows_it_receives() {
        let activity = Activity::default();
        let ticket = activity.begin_query(0, 0, 1);
        ticket.connected();

        ticket.add_rows(500);
        ticket.add_rows(250);

        assert_eq!(flight_of(&activity).rows, 750);
    }

    #[test]
    fn a_dropped_ticket_leaves_the_flight_and_is_counted_as_finished() {
        let activity = Activity::default();
        let ticket = activity.begin_query(0, 0, 1);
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
        let _first = activity.begin_query(1, 0, 1);
        let _second = activity.begin_query(2, 0, 1);

        let later = Instant::now() + Duration::from_secs(90);
        let seen = activity.snapshot(later);

        let samplers: Vec<usize> = seen.in_flight.iter().map(|query| query.sampler).collect();
        assert_eq!(samplers, [1, 2], "the one that started first leads");
        assert!(seen.in_flight[0].age >= Duration::from_secs(90), "{seen:?}");
    }

    #[test]
    fn it_keeps_only_the_slowest_finished_queries_slowest_first() {
        let activity = Activity::default();
        for (sampler, seconds) in [(0, 4), (1, 9), (2, 1), (3, 7), (4, 3), (5, 8), (6, 2)] {
            activity.finished_after(
                &Flight {
                    sampler,
                    chunk: 0,
                    of: 1,
                    started: Instant::now(),
                    connected: AtomicBool::new(true),
                    rows: AtomicU64::new(0),
                },
                Duration::from_secs(seconds),
            );
        }

        let seen = activity.snapshot(Instant::now());
        let kept: Vec<(usize, u64)> = seen
            .slowest
            .iter()
            .map(|query| (query.sampler, query.took.as_secs()))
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
                written: 0,
                busy_for: None
            }
        );
    }

    #[test]
    fn the_writer_is_busy_only_while_it_runs_a_statement() {
        let activity = Activity::default();
        let idle = activity.snapshot(Instant::now()).writer;
        assert_eq!((idle.written, idle.busy_for), (0, None));

        activity.writer_began();
        let later = Instant::now() + Duration::from_secs(40);
        let busy = activity.snapshot(later).writer;
        assert!(
            busy.busy_for >= Some(Duration::from_secs(40)),
            "it says how long the statement has run: {busy:?}"
        );
        assert_eq!(busy.written, 0, "a statement counts once it ends");

        activity.writer_ended();
        let done = activity.snapshot(later).writer;
        assert_eq!((done.written, done.busy_for), (1, None));
    }

    #[test]
    fn every_phase_survives_the_trip_through_its_atomic() {
        for phase in [
            Phase::Starting,
            Phase::ReadingKeys,
            Phase::Extracting,
            Phase::Finishing,
        ] {
            assert_eq!(Phase::from_u8(phase.to_u8()), phase);
        }
    }
}
