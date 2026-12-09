//! The cap on the rows a run writes, across all tables.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::Result;

/// Counts the rows written across all tables against `Options::max_rows`. An atomic, so the
/// per-batch check takes no lock.
#[derive(Debug, Default)]
pub(super) struct RowCap {
    max: Option<u64>,
    written: AtomicU64,
}

impl RowCap {
    pub(super) fn new(max: Option<u64>) -> Self {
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

    /// Counts `rows` more written rows. Once the total is over the cap, fails naming the table
    /// with the most rows among the counts `tables` returns, which it asks for only then, so
    /// locking every table costs nothing on the way there.
    pub(super) fn count<'name>(
        &self,
        rows: u64,
        tables: impl FnOnce() -> BTreeMap<&'name str, u64>,
    ) -> Result<()> {
        let Err(written) = self.add(rows) else {
            return Ok(());
        };
        let max = self.max.expect("only a run with a cap goes over it");
        Err(too_many_rows(written, max, tables().into_iter()))
    }
}

/// A run that wrote more rows than `--max-rows` allows. Not a failed query, so `run_query` doesn't
/// say it was running one.
#[derive(Debug)]
pub(super) struct RowCapExceeded {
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

#[cfg(test)]
mod tests {
    use super::*;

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
