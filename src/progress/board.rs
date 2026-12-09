//! Counts how far each sampler got, for a display to read while the extraction runs.
//!
//! Everything here comes from what tapas already knows: how many queries a sampler runs, and how
//! many rows they return. Nothing asks the source for more.

use std::mem;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::activity::Activity;
use crate::plan::SamplerId;

/// Where a sampler is in its run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Waiting for the tables it depends on.
    Waiting,
    Running,
    Done,
}

impl State {
    fn from_u8(value: u8) -> Self {
        match value {
            0 => Self::Waiting,
            1 => Self::Running,
            _ => Self::Done,
        }
    }
}

/// One sampler's counters. Written by extraction tasks, read by the display.
#[derive(Debug, Default)]
struct Counters {
    state: AtomicU8,
    queries: AtomicU64,
    queries_done: AtomicU64,
    /// The most rows the sampler's `limit` lets it take, or 0 for no limit.
    row_cap: AtomicU64,
    round: AtomicU32,
    returned: AtomicU64,
    written: AtomicU64,
}

/// The progress of every sampler of a plan, by index into `Plan::samplers`.
///
/// Updates are relaxed atomic adds, so they take no lock and never wait on whoever reads them.
#[derive(Debug)]
pub struct Board {
    samplers: Vec<Counters>,
    capture: AtomicBool,
    log: Mutex<Vec<String>>,
    activity: Arc<Activity>,
}

impl Board {
    /// Starts with `samplers` samplers, all waiting.
    #[must_use]
    pub fn new_with_samplers(samplers: usize) -> Self {
        Self {
            samplers: (0..samplers).map(|_| Counters::default()).collect(),
            capture: AtomicBool::new(false),
            log: Mutex::default(),
            activity: Arc::new(Activity::new_with_samplers(samplers)),
        }
    }

    /// Returns what the run is doing right now, apart from how far each sampler got. The writer
    /// holds its own handle, so it can report from its own thread.
    #[must_use]
    pub fn activity(&self) -> &Arc<Activity> {
        &self.activity
    }

    /// Keeps the run's log lines here, for [`Board::take_log`], instead of printing them. A
    /// display that owns the terminal needs that, since printed lines would tear it.
    pub fn capture_log(&self) {
        self.capture.store(true, Ordering::Relaxed);
    }

    /// Returns whether log lines are kept here.
    #[must_use]
    pub fn captures_log(&self) -> bool {
        self.capture.load(Ordering::Relaxed)
    }

    /// Keeps a log line. Only a few come per sampler, so the lock is held for a moment.
    pub fn log(&self, line: String) {
        self.log
            .lock()
            .expect("no task panics while it holds the log")
            .push(line);
    }

    /// Returns the log lines kept so far, oldest first, and forgets them.
    #[must_use]
    pub fn take_log(&self) -> Vec<String> {
        mem::take(
            &mut *self
                .log
                .lock()
                .expect("no task panics while it holds the log"),
        )
    }

    /// Marks sampler `index` as running its `queries` queries, taking at most `row_cap` rows.
    pub fn start(&self, index: SamplerId, queries: usize, row_cap: Option<u64>) {
        let counters = &self.samplers[index.index()];
        counters.queries.store(queries as u64, Ordering::Relaxed);
        counters
            .row_cap
            .store(row_cap.unwrap_or(0), Ordering::Relaxed);
        counters.queries_done.store(0, Ordering::Relaxed);
        counters.state.store(1, Ordering::Relaxed);
    }

    /// Counts one finished query of sampler `index`.
    pub fn query_done(&self, index: SamplerId) {
        self.samplers[index.index()]
            .queries_done
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Counts a batch of sampler `index`: the rows its queries `returned`, and how many of them
    /// were `written`, once the rows the table already had are dropped.
    pub fn wrote(&self, index: SamplerId, returned: u64, written: u64) {
        let counters = &self.samplers[index.index()];
        counters.returned.fetch_add(returned, Ordering::Relaxed);
        counters.written.fetch_add(written, Ordering::Relaxed);
    }

    /// Records that sampler `index` is on round `round` of its cycle.
    pub fn round(&self, index: SamplerId, round: u32) {
        self.samplers[index.index()]
            .round
            .store(round, Ordering::Relaxed);
    }

    /// Marks sampler `index` as done.
    pub fn finish(&self, index: SamplerId) {
        self.samplers[index.index()]
            .state
            .store(2, Ordering::Relaxed);
    }

    /// Returns every sampler's progress right now.
    #[must_use]
    pub fn snapshot(&self) -> Vec<SamplerProgress> {
        self.samplers
            .iter()
            .map(|counters| SamplerProgress {
                state: State::from_u8(counters.state.load(Ordering::Relaxed)),
                queries: counters.queries.load(Ordering::Relaxed),
                queries_done: counters.queries_done.load(Ordering::Relaxed),
                row_cap: match counters.row_cap.load(Ordering::Relaxed) {
                    0 => None,
                    cap => Some(cap),
                },
                round: counters.round.load(Ordering::Relaxed),
                returned: counters.returned.load(Ordering::Relaxed),
                written: counters.written.load(Ordering::Relaxed),
            })
            .collect()
    }
}

/// A sampler's progress at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SamplerProgress {
    pub state: State,
    /// How many queries it runs. 0 until it starts.
    pub queries: u64,
    pub queries_done: u64,
    /// The most rows its `limit` lets it take. Without one, how many it will return is unknown.
    pub row_cap: Option<u64>,
    /// The round of its cycle, or 0 when it isn't in one.
    pub round: u32,
    /// Rows its queries returned.
    pub returned: u64,
    /// Rows it wrote, after dropping duplicates.
    pub written: u64,
}

impl SamplerProgress {
    /// Returns how far along it is, from 0.0 to 1.0: nothing while it waits, the share of its
    /// queries that finished while it runs (or of the rows its `limit` allows, if that's more),
    /// and everything once it's done.
    #[must_use]
    pub fn fraction(&self) -> f64 {
        match self.state {
            State::Waiting => 0.0,
            State::Running => {
                let by_queries = if self.queries == 0 {
                    0.0
                } else {
                    self.queries_done as f64 / self.queries as f64
                };
                // A `limit` says how many rows to expect, so rows show progress inside one long
                // query. Without one the total is unknown, and nothing is guessed.
                let by_rows = match self.row_cap {
                    Some(cap) if cap > 0 => self.returned as f64 / cap as f64,
                    Some(_) | None => 0.0,
                };
                by_queries.max(by_rows).min(1.0)
            }
            State::Done => 1.0,
        }
    }
}

/// The progress of a group of samplers: one table's, or all of them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Summary {
    /// The mean of its samplers' fractions, or `None` when it has no sampler.
    pub fraction: Option<f64>,
    pub samplers: usize,
    pub done: usize,
    pub running: usize,
    pub returned: u64,
    pub written: u64,
}

impl Summary {
    /// Sums up the samplers at `indices` of `snapshot`.
    #[must_use]
    pub fn of(snapshot: &[SamplerProgress], indices: &[SamplerId]) -> Self {
        let mut summary = Self {
            fraction: None,
            samplers: indices.len(),
            done: 0,
            running: 0,
            returned: 0,
            written: 0,
        };
        let mut sum = 0.0;
        for &index in indices {
            let sampler = &snapshot[index.index()];
            sum += sampler.fraction();
            summary.returned += sampler.returned;
            summary.written += sampler.written;
            match sampler.state {
                State::Done => summary.done += 1,
                State::Running => summary.running += 1,
                State::Waiting => {}
            }
        }
        if !indices.is_empty() {
            summary.fraction = Some(sum / indices.len() as f64);
        }
        summary
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress(state: State, queries: u64, queries_done: u64) -> SamplerProgress {
        SamplerProgress {
            state,
            queries,
            queries_done,
            row_cap: None,
            round: 0,
            returned: 0,
            written: 0,
        }
    }

    #[test]
    fn a_running_sampler_with_a_row_cap_is_as_far_as_its_rows_if_that_is_more() {
        let mut capped = progress(State::Running, 10, 0);
        capped.row_cap = Some(100);
        capped.returned = 50;
        assert_eq!(
            capped.fraction(),
            0.5,
            "half the rows it may take, in one long query"
        );

        capped.queries_done = 6;
        capped.returned = 10;
        assert_eq!(capped.fraction(), 0.6, "whichever shows more progress");

        capped.returned = 400;
        assert_eq!(capped.fraction(), 1.0, "rows past the cap never pass 100%");

        capped.row_cap = Some(0);
        capped.queries_done = 5;
        assert_eq!(capped.fraction(), 0.5, "a cap of nothing says nothing");
    }

    #[test]
    fn a_waiting_sampler_has_made_no_progress() {
        assert_eq!(progress(State::Waiting, 0, 0).fraction(), 0.0);
    }

    #[test]
    fn a_running_sampler_is_as_far_as_its_finished_queries() {
        assert_eq!(progress(State::Running, 4, 1).fraction(), 0.25);
        assert_eq!(
            progress(State::Running, 0, 0).fraction(),
            0.0,
            "no queries counted yet is no progress, not a division by zero"
        );
        assert_eq!(
            progress(State::Running, 2, 5).fraction(),
            1.0,
            "more finished queries than expected never passes 100%"
        );
    }

    #[test]
    fn a_done_sampler_is_complete_even_if_it_stopped_early() {
        // A sampler with a `limit` stops once it has its rows, before its last query.
        assert_eq!(progress(State::Done, 11, 3).fraction(), 1.0);
        assert_eq!(
            progress(State::Done, 0, 0).fraction(),
            1.0,
            "it had nothing to ask"
        );
    }

    #[test]
    fn a_summary_averages_its_samplers_and_adds_their_rows() {
        let mut first = progress(State::Done, 1, 1);
        first.returned = 10;
        first.written = 8;
        let mut second = progress(State::Running, 4, 1);
        second.returned = 5;
        second.written = 5;
        let third = progress(State::Waiting, 0, 0);
        let snapshot = [first, second, third];

        let table = Summary::of(&snapshot, &[SamplerId::new(0), SamplerId::new(1)]);
        assert_eq!(table.fraction, Some(0.625), "(1.0 + 0.25) / 2");
        assert_eq!((table.samplers, table.done, table.running), (2, 1, 1));
        assert_eq!((table.returned, table.written), (15, 13));

        let total = Summary::of(
            &snapshot,
            &[SamplerId::new(0), SamplerId::new(1), SamplerId::new(2)],
        );
        assert_eq!(total.fraction, Some((1.0 + 0.25 + 0.0) / 3.0));
    }

    #[test]
    fn a_summary_of_no_samplers_has_no_fraction() {
        let summary = Summary::of(&[], &[]);
        assert_eq!(
            summary.fraction, None,
            "such a table has nothing to extract"
        );
        assert_eq!(summary.samplers, 0);
    }

    #[test]
    fn captured_log_lines_come_back_once_and_in_order() {
        let board = Board::new_with_samplers(0);
        assert!(!board.captures_log(), "lines are printed unless asked for");
        board.capture_log();
        assert!(board.captures_log());

        board.log("first".to_string());
        board.log("second".to_string());
        assert_eq!(board.take_log(), ["first", "second"]);
        assert!(board.take_log().is_empty(), "taking them forgets them");
    }

    #[test]
    fn the_board_follows_a_sampler_from_start_to_finish() {
        let board = Board::new_with_samplers(2);
        assert_eq!(board.snapshot()[0].state, State::Waiting);

        board.start(SamplerId::new(0), 3, Some(500));
        board.query_done(SamplerId::new(0));
        board.wrote(SamplerId::new(0), 100, 90);
        board.round(SamplerId::new(0), 2);
        let seen = board.snapshot();
        assert_eq!(
            seen[0],
            SamplerProgress {
                state: State::Running,
                queries: 3,
                queries_done: 1,
                row_cap: Some(500),
                round: 2,
                returned: 100,
                written: 90,
            }
        );
        assert_eq!(
            seen[1].state,
            State::Waiting,
            "other samplers are untouched"
        );

        board.finish(SamplerId::new(0));
        assert_eq!(board.snapshot()[0].state, State::Done);
    }
}
