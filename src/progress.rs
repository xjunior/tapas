//! Counts how far each sampler got, for a display to read while the extraction runs.
//!
//! Everything here comes from what tapas already knows: how many queries a sampler runs, and how
//! many rows they return. Nothing asks the source for more.

use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};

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
}

impl Board {
    /// Starts with `samplers` samplers, all waiting.
    #[must_use]
    pub fn new_with_samplers(samplers: usize) -> Self {
        Self {
            samplers: (0..samplers).map(|_| Counters::default()).collect(),
        }
    }

    /// Marks sampler `index` as running its `queries` queries.
    pub fn start(&self, index: usize, queries: usize) {
        let counters = &self.samplers[index];
        counters.queries.store(queries as u64, Ordering::Relaxed);
        counters.queries_done.store(0, Ordering::Relaxed);
        counters.state.store(1, Ordering::Relaxed);
    }

    /// Counts one finished query of sampler `index`, which returned `rows` rows.
    pub fn query_done(&self, index: usize, rows: u64) {
        let counters = &self.samplers[index];
        counters.queries_done.fetch_add(1, Ordering::Relaxed);
        counters.returned.fetch_add(rows, Ordering::Relaxed);
    }

    /// Counts `rows` rows of sampler `index` that were written.
    pub fn wrote(&self, index: usize, rows: u64) {
        self.samplers[index]
            .written
            .fetch_add(rows, Ordering::Relaxed);
    }

    /// Records that sampler `index` is on round `round` of its cycle.
    pub fn round(&self, index: usize, round: u32) {
        self.samplers[index].round.store(round, Ordering::Relaxed);
    }

    /// Marks sampler `index` as done.
    pub fn finish(&self, index: usize) {
        self.samplers[index].state.store(2, Ordering::Relaxed);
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
    /// The round of its cycle, or 0 when it isn't in one.
    pub round: u32,
    /// Rows its queries returned.
    pub returned: u64,
    /// Rows it wrote, after dropping duplicates.
    pub written: u64,
}

impl SamplerProgress {
    /// Returns how far along it is, from 0.0 to 1.0: nothing while it waits, the share of its
    /// queries that finished while it runs, and everything once it's done.
    #[must_use]
    pub fn fraction(&self) -> f64 {
        match self.state {
            State::Waiting => 0.0,
            State::Running if self.queries == 0 => 0.0,
            State::Running => (self.queries_done as f64 / self.queries as f64).min(1.0),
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
    pub fn of(snapshot: &[SamplerProgress], indices: &[usize]) -> Self {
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
            let sampler = &snapshot[index];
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
            round: 0,
            returned: 0,
            written: 0,
        }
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

        let table = Summary::of(&snapshot, &[0, 1]);
        assert_eq!(table.fraction, Some(0.625), "(1.0 + 0.25) / 2");
        assert_eq!((table.samplers, table.done, table.running), (2, 1, 1));
        assert_eq!((table.returned, table.written), (15, 13));

        let total = Summary::of(&snapshot, &[0, 1, 2]);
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
    fn the_board_follows_a_sampler_from_start_to_finish() {
        let board = Board::new_with_samplers(2);
        assert_eq!(board.snapshot()[0].state, State::Waiting);

        board.start(0, 3);
        board.query_done(0, 100);
        board.wrote(0, 90);
        board.round(0, 2);
        let seen = board.snapshot();
        assert_eq!(
            seen[0],
            SamplerProgress {
                state: State::Running,
                queries: 3,
                queries_done: 1,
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

        board.finish(0);
        assert_eq!(board.snapshot()[0].state, State::Done);
    }
}
