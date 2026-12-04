//! What `tapas plan --explain` prints about the queries a database says scan a whole table.

use std::cmp::Reverse;

/// A query the database says reads a whole table.
#[derive(Debug, Clone, PartialEq)]
pub struct Scan {
    /// The sampler that sends the query.
    pub origin: String,
    /// The most rows the optimizer expects to read.
    pub rows: u64,
    /// The query as a run sends it.
    pub sql: String,
}

/// Returns what `plan --explain` prints: which of the `explained` queries scan a whole table, largest
/// estimate first, and how many `skipped` queries it couldn't explain because they need values
/// from a parent. Scans with the same estimate keep their order.
#[must_use]
pub fn report(explained: usize, mut scans: Vec<Scan>, skipped: usize) -> String {
    scans.sort_by_key(|scan| Reverse(scan.rows));
    let found = if scans.is_empty() {
        "none of".to_string()
    } else {
        format!("{} of", scans.len())
    };
    let ordering = if scans.is_empty() {
        ""
    } else {
        ", largest first (the optimizer's row estimates)"
    };
    let mut out = format!(
        "explain: whole-table scans: {found} {}{ordering}\n",
        queries(explained)
    );
    for scan in &scans {
        out.push_str(&format!(
            "  ~{} rows  {}\n    {}\n",
            scan.rows, scan.origin, scan.sql
        ));
    }
    match skipped {
        0 => {}
        1 => out.push_str("explain: 1 query needs values from a parent, so it wasn't explained\n"),
        count => out.push_str(&format!(
            "explain: {count} queries need values from a parent, so they weren't explained\n"
        )),
    }
    out
}

/// Returns `count` with the right form of "query".
#[must_use]
fn queries(count: usize) -> String {
    match count {
        1 => "1 query".to_string(),
        count => format!("{count} queries"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(origin: &str, rows: u64) -> Scan {
        Scan {
            origin: origin.to_string(),
            rows,
            sql: format!("SELECT * FROM `{origin}`"),
        }
    }

    #[test]
    fn the_report_lists_whole_table_scans_largest_first() {
        let report = report(
            5,
            vec![
                scan("small", 10),
                scan("huge", 29_000_000),
                scan("middle", 5_000),
            ],
            0,
        );

        assert_eq!(
            report,
            "explain: whole-table scans: 3 of 5 queries, largest first (the optimizer's row \
             estimates)\n  ~29000000 rows  huge\n    SELECT * FROM `huge`\n  ~5000 rows  middle\n    \
             SELECT * FROM `middle`\n  ~10 rows  small\n    SELECT * FROM `small`\n"
        );
    }

    #[test]
    fn equal_estimates_keep_the_plans_order() {
        let report = report(2, vec![scan("first", 7), scan("second", 7)], 0);

        let first = report.find("first").expect("first is listed");
        let second = report.find("second").expect("second is listed");
        assert!(first < second, "{report}");
    }

    #[test]
    fn the_report_says_so_when_no_query_scans_a_whole_table() {
        assert_eq!(
            report(3, Vec::new(), 0),
            "explain: whole-table scans: none of 3 queries\n"
        );
    }

    #[test]
    fn the_report_counts_the_queries_that_wait_for_values() {
        assert_eq!(
            report(1, Vec::new(), 4),
            "explain: whole-table scans: none of 1 query\n\
             explain: 4 queries need values from a parent, so they weren't explained\n"
        );
        assert_eq!(
            report(0, Vec::new(), 1),
            "explain: whole-table scans: none of 0 queries\n\
             explain: 1 query needs values from a parent, so it wasn't explained\n"
        );
    }

    #[test]
    fn a_single_scan_reads_in_the_singular() {
        let report = report(1, vec![scan("users", 3)], 0);

        assert!(
            report.starts_with("explain: whole-table scans: 1 of 1 query, "),
            "{report}"
        );
    }
}
