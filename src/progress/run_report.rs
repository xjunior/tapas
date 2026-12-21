//! What an extraction tells whoever is watching: the board, the activity, the heartbeat and the
//! log, through one value.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use super::activity::{Phase, QueryTicket};
use super::board::Board;
use super::heartbeat::{Heartbeat, Progress, QueryGuard, UnitGuard};
use crate::plan::SamplerId;

/// What an extraction tells whoever is watching. The heartbeat's counters always exist; the
/// board, with the activity, only with `--tui`, so each method that reaches it costs one branch
/// without one, once per query, batch or statement and never per row.
#[derive(Debug, Clone)]
pub(crate) struct RunReport {
    board: Option<Arc<Board>>,
    progress: Arc<Progress>,
    started: Instant,
}

impl RunReport {
    /// Starts reporting to `board`, when there is one, with the run's clock starting now.
    #[must_use]
    pub(crate) fn new(board: Option<Arc<Board>>) -> Self {
        Self::new_with_progress(board, Arc::default())
    }

    /// Like [`RunReport::new`], with the heartbeat's counters in `progress`, which the writer
    /// also reports to.
    #[must_use]
    pub(crate) fn new_with_progress(board: Option<Arc<Board>>, progress: Arc<Progress>) -> Self {
        Self {
            board,
            progress,
            started: Instant::now(),
        }
    }

    /// Starts the heartbeat, which logs what still runs every `period` until it is dropped.
    #[must_use]
    pub(crate) fn heartbeat(&self, period: Duration) -> Heartbeat {
        let report = self.clone();
        Heartbeat::start(Arc::clone(&self.progress), period, move |line| {
            report.log(&line);
        })
    }

    /// Says what the run as a whole is doing.
    pub(crate) fn phase(&self, phase: Phase) {
        if let Some(board) = &self.board {
            board.activity().set_phase(phase);
        }
    }

    /// Says the run is in `phase`, and got `done` of its `of` steps done.
    pub(crate) fn steps(&self, phase: Phase, done: usize, of: usize) {
        if let Some(board) = &self.board {
            board.activity().set_steps(phase, done, of);
        }
    }

    /// Returns how many statements the writer finished.
    pub(crate) fn statements_written(&self) -> u64 {
        self.progress.statements()
    }

    /// Waits until a target ran the statements that make its tables ready, and returns what it
    /// warned of as it did.
    pub(crate) async fn tables_prepared(&self) -> Vec<String> {
        self.progress.prepared().await
    }

    /// Says how full the writer's `queue` is. The writer reports it as it takes a statement,
    /// which a long statement leaves stale, so a query that adds one does too.
    pub(crate) fn writer_queue<T>(&self, queue: &mpsc::Sender<T>) {
        if let Some(board) = &self.board {
            let capacity = queue.max_capacity();
            board
                .activity()
                .set_writer_queue(capacity - queue.capacity(), capacity);
        }
    }

    /// Says a commit has to wait for room in the writer's queue.
    pub(crate) fn commit_waiting(&self) {
        if let Some(board) = &self.board {
            board.activity().commit_waiting();
        }
    }

    /// Says a commit that waited got its place in the writer's queue.
    pub(crate) fn commit_queued(&self) {
        if let Some(board) = &self.board {
            board.activity().commit_queued();
        }
    }

    /// Says `label`, a sampler's origin or a cycle, runs until the guard is dropped.
    #[must_use]
    pub(crate) fn unit_started(&self, label: String) -> UnitGuard<'_> {
        self.progress.start_unit(label)
    }

    /// Says `sampler` runs its `queries` queries, taking at most `row_cap` rows.
    pub(crate) fn sampler_started(&self, sampler: SamplerId, queries: usize, row_cap: Option<u64>) {
        if let Some(board) = &self.board {
            board.start(sampler, queries, row_cap);
        }
    }

    /// Says each of `samplers` is on round `round` of its cycle.
    pub(crate) fn round(&self, samplers: &[SamplerId], round: u32) {
        if let Some(board) = &self.board {
            for &sampler in samplers {
                board.round(sampler, round);
            }
        }
    }

    /// Says `sampler` is done.
    pub(crate) fn sampler_finished(&self, sampler: SamplerId) {
        if let Some(board) = &self.board {
            board.finish(sampler);
        }
    }

    /// Says query `chunk` of the `of` that `sampler` runs started, and is waiting for a
    /// connection. It counts as running until the report is dropped.
    #[must_use]
    pub(crate) fn query_started(
        &self,
        sampler: SamplerId,
        chunk: usize,
        of: usize,
    ) -> QueryReport<'_> {
        let running = self.progress.start_query();
        let ticket = self
            .board
            .as_ref()
            .map(|board| board.activity().begin_query(sampler, chunk, of));
        QueryReport {
            ticket,
            _running: running,
        }
    }

    /// Says a query of `sampler` finished.
    pub(crate) fn query_done(&self, sampler: SamplerId) {
        if let Some(board) = &self.board {
            board.query_done(sampler);
        }
    }

    /// Says a batch of `sampler` held the rows its query `returned`, and `written` of them were
    /// new to the table.
    pub(crate) fn wrote(&self, sampler: SamplerId, returned: u64, written: u64) {
        self.progress.add_rows(written);
        if let Some(board) = &self.board {
            board.wrote(sampler, returned, written);
        }
    }

    /// Prints a line of the run's log, or keeps it on the board when a display owns the terminal.
    pub(crate) fn log(&self, message: &str) {
        let line = format!("[{:>7.2}s] {message}", self.started.elapsed().as_secs_f64());
        match &self.board {
            Some(board) if board.captures_log() => board.log(line),
            Some(_) | None => eprintln!("{line}"),
        }
    }
}

/// What a query tells whoever is watching while it runs. It counts as running, for the heartbeat
/// and the activity, until it is dropped.
#[derive(Debug)]
pub(crate) struct QueryReport<'run> {
    /// The activity's entry for the query, when there is a board.
    ticket: Option<QueryTicket<'run>>,
    // Declared after the ticket, so the activity hears that the query finished first, as before.
    _running: QueryGuard<'run>,
}

impl QueryReport<'_> {
    /// Says the query got a connection and went to the source.
    pub(crate) fn connected(&self) {
        if let Some(ticket) = &self.ticket {
            ticket.connected();
        }
    }

    /// Says the query waits for room in the writer's queue, or that it stopped waiting.
    pub(crate) fn waits_for_writer(&self, waits: bool) {
        if let Some(ticket) = &self.ticket {
            ticket.waits_for_writer(waits);
        }
    }

    /// Adds `rows` to those the query received. Once per batch, never per row.
    pub(crate) fn add_rows(&self, rows: u64) {
        if let Some(ticket) = &self.ticket {
            ticket.add_rows(rows);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_lines_stay_on_a_board_that_captures_them_instead_of_tearing_the_screen() {
        let board = Arc::new(Board::new_with_samplers(0));
        board.capture_log();
        let report = RunReport::new(Some(Arc::clone(&board)));

        // The heartbeat logs through a clone of the extraction's report.
        report.clone().log("still running: orders");

        let kept = board.take_log();
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert!(kept[0].ends_with("] still running: orders"), "{kept:?}");
    }
}
