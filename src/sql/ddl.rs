//! The statements that make a target's tables ready for a sample: drop, create and truncate.

use crate::db::dialect::{Dialect, identifier};

/// Returns the statement that drops `tables` if they exist. One statement drops them all, so
/// tables that reference each other go together.
#[must_use]
pub fn drop_tables(dialect: Dialect, tables: &[&str]) -> String {
    format!("DROP TABLE IF EXISTS {}", identifiers(dialect, tables))
}

/// Returns the statements that empty `tables`. MySQL truncates one table per statement. Postgres
/// refuses to truncate a table another one references unless both go in the same statement, so
/// it gets one.
#[must_use]
pub fn truncate_tables(dialect: Dialect, tables: &[&str]) -> Vec<String> {
    if tables.is_empty() {
        return Vec::new();
    }
    if dialect.truncates_together() {
        return vec![format!("TRUNCATE TABLE {}", identifiers(dialect, tables))];
    }
    tables
        .iter()
        .map(|table| format!("TRUNCATE TABLE {}", identifier(dialect, table)))
        .collect()
}

pub(crate) fn identifiers(dialect: Dialect, names: &[&str]) -> String {
    let quoted: Vec<String> = names.iter().map(|name| identifier(dialect, name)).collect();
    quoted.join(", ")
}
