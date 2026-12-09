//! The INSERTs that write a sample.

use crate::db::dialect::{self, Dialect};

/// What an INSERT does with a row whose key the table already holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnConflict<'key> {
    /// Nothing: the statement fails, as a plain INSERT does.
    Fail,
    /// Keeps the row the table has, and ignores the new one. Other errors still fail.
    Skip,
    /// Overwrites the table's row with the new one. `key` holds the columns of the table's
    /// primary key, which Postgres needs to tell which row a new one clashes with; it is empty
    /// when the table has none, and MySQL ignores it.
    Update { key: &'key [String] },
}

/// Builds one multi-row INSERT.
#[must_use]
pub fn insert(
    dialect: Dialect,
    table: &str,
    columns: &[String],
    rows: &[Vec<Vec<u8>>],
    on_conflict: OnConflict<'_>,
) -> Vec<u8> {
    // Sized up front: a batch's statement is large, and growing it would copy it several times.
    let header_bytes: usize =
        table.len() + columns.iter().map(|name| name.len() + 4).sum::<usize>();
    let row_bytes: usize = rows
        .iter()
        .map(|row| row.iter().map(|literal| literal.len() + 2).sum::<usize>() + 4)
        .sum();
    let conflict_bytes: usize = match on_conflict {
        OnConflict::Fail => 0,
        OnConflict::Skip | OnConflict::Update { .. } => {
            64 + columns
                .iter()
                .map(|name| name.len() * 2 + 24)
                .sum::<usize>()
        }
    };
    let mut out = Vec::with_capacity(header_bytes + row_bytes + conflict_bytes + 56);
    out.extend_from_slice(b"INSERT INTO ");
    dialect::push_identifier(&mut out, dialect, table);
    out.extend_from_slice(b" (");
    for (index, name) in columns.iter().enumerate() {
        if index > 0 {
            out.extend_from_slice(b", ");
        }
        dialect::push_identifier(&mut out, dialect, name);
    }
    out.extend_from_slice(dialect::values_clause(dialect));
    for (index, row) in rows.iter().enumerate() {
        out.extend_from_slice(if index == 0 { b"(" } else { b",\n(" });
        out.extend_from_slice(&row.join(&b", "[..]));
        out.push(b')');
    }
    dialect::push_on_conflict(&mut out, dialect, on_conflict, columns);
    out.extend_from_slice(b";\n");
    out
}
