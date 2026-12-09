//! Runs one query and streams its rows into a batcher.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;

use super::Extraction;
use super::batch::Batcher;
use super::cap::RowCapExceeded;
use crate::db::source::Queried;
use crate::plan::SamplerId;
use crate::report::{self, Note};
use crate::sql;

/// Runs one SELECT of sampler `index`, up to `limit` rows, streaming its rows out as INSERTs.
/// Returns the number of rows it returned.
pub(super) async fn run_query(
    context: &Extraction,
    index: SamplerId,
    chunk: Chunk,
    mut query: Vec<u8>,
    limit: Option<u64>,
) -> Result<u64> {
    sql::push_limit(&mut query, limit);
    let started = Instant::now();
    let report = context.report.query_started(index, chunk.number, chunk.of);
    let table = context.plan.sampler(index).table.as_str();
    let writer_wait = WriterWait::default();
    let batcher = context
        .source
        .query(
            table,
            &query,
            || report.connected(),
            |names, kinds| Batcher::try_new(context, index, names, kinds, &report, &writer_wait),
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
    if ran.is_ok() {
        context.report.query_done(index);
    }
    if context.options.log_queries
        && let Ok(rows) = &ran
    {
        let origin = &context.plan.sampler(index).origin;
        let timing = Timing {
            total: started.elapsed().as_secs_f64(),
            waited: waited.as_secs_f64(),
        };
        context.report.log(&query_line(
            origin,
            chunk.number,
            chunk.of,
            timing,
            *rows,
            &query,
        ));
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
pub(super) struct WriterWait {
    /// In milliseconds; 0 until a send waits.
    longest: AtomicU64,
}

impl WriterWait {
    /// Notes that a send waited `waited`.
    pub(super) fn record(&self, waited: Duration) {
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
pub(super) struct Chunk {
    /// Counted from 0.
    pub(super) number: usize,
    pub(super) of: usize,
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
fn shown_query(context: &Extraction, index: SamplerId, query: &[u8], limit: Option<u64>) -> String {
    if context.options.debug {
        return String::from_utf8_lossy(query).into_owned();
    }
    let mut outline = context.plan.query_outline(index, context.source.dialect());
    sql::push_limit(&mut outline, limit);
    String::from_utf8_lossy(&outline).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
