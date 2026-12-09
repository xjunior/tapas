//! Replaces values as a row is written. Runs once per sanitized value.

use std::mem;

use anyhow::{Result, anyhow};
use xxhash_rust::xxh3;

use super::Sanitizer;
use super::fake::Fake;
use super::rules::{Action, Piece};
use crate::db::Dialect;
use crate::schema::TypeFamily;
use crate::sql::{self, Kind};

impl Sanitizer {
    /// Finds `table`'s sanitized columns among a query's column `names`, whose values are
    /// written as `kinds`.
    pub fn place(&self, table: &str, names: &[String], kinds: &[Kind]) -> Result<Placed<'_>> {
        let position = |column: &str| {
            names
                .iter()
                .position(|name| name.eq_ignore_ascii_case(column))
                .ok_or_else(|| {
                    anyhow!("{table} has no column {column} any more, which a sanitize rule needs")
                })
        };
        let empty_binary = self.dialect.empty_binary();
        let mut columns = Vec::new();
        for sanitized in self.tables.get(table).map_or(&[][..], Vec::as_slice) {
            let at = position(&sanitized.column)?;
            let action = match &sanitized.action {
                Action::Literal(literal) => PlacedAction::Literal(literal),
                Action::Fake(fake) => PlacedAction::Fake {
                    fake: *fake,
                    // Mixing in the fake's name, not the column's, keeps a value's fake the same
                    // in every column that uses that fake.
                    seed: self.seed.0 ^ xxh3::xxh3_64(fake.as_str().as_bytes()),
                },
                Action::Template(pieces) => {
                    let mut placed = Vec::with_capacity(pieces.len());
                    for piece in pieces {
                        placed.push(match piece {
                            Piece::Literal(literal) => PlacedPiece::Literal(literal),
                            Piece::Column(column) => PlacedPiece::Column(position(column)?),
                        });
                    }
                    PlacedAction::Template(placed)
                }
            };
            columns.push(PlacedColumn {
                position: at,
                kind: kinds[at],
                // Bytes that a database writes as text read like any text, so the column's type
                // says which they are.
                empty_binary: (kinds[at] == Kind::Binary || sanitized.family == TypeFamily::Binary)
                    .then_some(empty_binary),
                action,
                max_chars: sanitized.max_chars,
            });
        }
        Ok(Placed {
            dialect: self.dialect,
            columns,
        })
    }
}

/// A table's sanitized columns, found among one query's columns.
#[derive(Debug, Clone, PartialEq)]
pub struct Placed<'a> {
    dialect: Dialect,
    columns: Vec<PlacedColumn<'a>>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PlacedColumn<'a> {
    position: usize,
    /// The dialect's binary literal of no bytes, where the column holds bytes or its values are
    /// written as binary literals. Looked up once per query, so no value pays for it.
    empty_binary: Option<&'static [u8]>,
    pub(crate) kind: Kind,
    pub(crate) action: PlacedAction<'a>,
    pub(crate) max_chars: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PlacedAction<'a> {
    Literal(&'a [u8]),
    Fake { fake: Fake, seed: u64 },
    Template(Vec<PlacedPiece<'a>>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum PlacedPiece<'a> {
    Literal(&'a [u8]),
    Column(usize),
}

/// Buffers `Placed::apply` reuses from one value to the next.
#[derive(Debug, Clone, Default)]
pub struct Scratch {
    pub(crate) raw: Vec<u8>,
    pub(crate) text: String,
}

impl Placed<'_> {
    /// Returns whether no column of the query is sanitized.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.columns.is_empty()
    }

    /// Replaces the sanitized values of `row`, a row of literals, in place. NULL and empty
    /// values stay as they are.
    pub fn apply(&self, row: &mut [Vec<u8>], scratch: &mut Scratch) {
        for column in &self.columns {
            // Taken out, so a template can read the row's other values while this one is built.
            let mut value = mem::take(&mut row[column.position]);
            if !is_blank(&value, column.empty_binary) {
                sql::write_replacement(self.dialect, column, &mut value, row, scratch);
            }
            row[column.position] = value;
        }
    }
}

/// Returns whether a literal is NULL or empty: a text of no characters, or `empty_binary`, the
/// binary literal of no bytes of a column that has one.
#[must_use]
fn is_blank(literal: &[u8], empty_binary: Option<&[u8]>) -> bool {
    literal == sql::NULL || literal == b"''" || empty_binary == Some(literal)
}
