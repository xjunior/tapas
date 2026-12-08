//! The statements that make a target's tables ready for a sample: drop, create and truncate.

use super::dialect::{Dialect, identifier};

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
    match dialect {
        Dialect::MySql => tables
            .iter()
            .map(|table| format!("TRUNCATE TABLE {}", identifier(dialect, table)))
            .collect(),
        Dialect::Postgres => vec![format!("TRUNCATE TABLE {}", identifiers(dialect, tables))],
    }
}

/// Returns a `CREATE TABLE` statement that does nothing when the table exists.
#[must_use]
pub fn create_if_missing(definition: &str) -> String {
    match definition.strip_prefix(CREATE_TABLE) {
        Some(rest) => format!("{CREATE_TABLE}IF NOT EXISTS {rest}"),
        None => definition.to_string(),
    }
}

const CREATE_TABLE: &str = "CREATE TABLE ";

pub(crate) fn identifiers(dialect: Dialect, names: &[&str]) -> String {
    let quoted: Vec<String> = names.iter().map(|name| identifier(dialect, name)).collect();
    quoted.join(", ")
}
