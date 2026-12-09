//! The `--since` condition: which rows of a sampler with a `limit.since` are recent enough.

use crate::db::dialect::{Dialect, identifier};
use crate::since::{Since, Unit};

/// Returns the condition `since` puts on `columns`, or nothing when it keeps every row. Rows match
/// when any of the columns falls on or after midnight of the cutoff day.
#[must_use]
pub fn since_condition(dialect: Dialect, since: Since, columns: &[String]) -> Option<String> {
    let Since::Back { amount, unit } = since else {
        return None;
    };
    if !since.narrows(columns) {
        return None;
    }
    let cutoff = dialect.cutoff(amount, interval_unit(unit));
    let mut checks: Vec<String> = columns
        .iter()
        .map(|column| format!("{} >= {cutoff}", identifier(dialect, column)))
        .collect();
    if checks.len() == 1 {
        return checks.pop();
    }
    Some(format!("({})", checks.join(" OR ")))
}

/// Returns the interval unit keyword, which MySQL and Postgres share.
#[must_use]
fn interval_unit(unit: Unit) -> &'static str {
    match unit {
        Unit::Day => "DAY",
        Unit::Week => "WEEK",
        Unit::Month => "MONTH",
        Unit::Year => "YEAR",
    }
}
