//! Replaces values as a row is written. Runs once per sanitized value.

use std::io::Write;
use std::mem;

use anyhow::{Result, anyhow};
use xxhash_rust::xxh3;

use super::Sanitizer;
use super::fake::Fake;
use super::rules::{Action, Piece};
use crate::db::Dialect;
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
struct PlacedColumn<'a> {
    position: usize,
    kind: Kind,
    action: PlacedAction<'a>,
    max_chars: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
enum PlacedAction<'a> {
    Literal(&'a [u8]),
    Fake { fake: Fake, seed: u64 },
    Template(Vec<PlacedPiece<'a>>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum PlacedPiece<'a> {
    Literal(&'a [u8]),
    Column(usize),
}

/// Buffers `Placed::apply` reuses from one value to the next.
#[derive(Debug, Clone, Default)]
pub struct Scratch {
    raw: Vec<u8>,
    text: String,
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
            if !is_blank(&value) {
                write_replacement(self.dialect, column, &mut value, row, scratch);
            }
            row[column.position] = value;
        }
    }
}

/// Returns whether a literal is NULL or empty.
#[must_use]
fn is_blank(literal: &[u8]) -> bool {
    literal == sql::NULL || literal == b"''" || literal == b"X''"
}

/// Replaces `value`, the literal of `column` in `row`, with its sanitized literal.
fn write_replacement(
    dialect: Dialect,
    column: &PlacedColumn<'_>,
    value: &mut Vec<u8>,
    row: &[Vec<u8>],
    scratch: &mut Scratch,
) {
    match &column.action {
        PlacedAction::Literal(literal) => {
            value.clear();
            value.extend_from_slice(literal);
        }
        PlacedAction::Fake { fake, seed } => {
            scratch.raw.clear();
            sql::push_raw(&mut scratch.raw, dialect, column.kind, value);
            // MySQL's usual collations ignore case, so `Ana@x.com` and `ana@x.com` are the same
            // value to it, and get the same fake. Postgres values are treated alike, so a value's
            // fake doesn't depend on which database it came from.
            scratch.raw.make_ascii_lowercase();
            scratch.text.clear();
            fake.write(
                xxh3::xxh3_128_with_seed(&scratch.raw, *seed),
                &mut scratch.text,
            );
            if let Some(max) = column.max_chars {
                // Fakes are ASCII, so this cuts between characters.
                scratch.text.truncate(max);
            }
            value.clear();
            sql::push_literal(value, dialect, Kind::Text, scratch.text.as_bytes());
        }
        PlacedAction::Template(pieces) => {
            value.clear();
            if column.max_chars.is_some() {
                value.extend_from_slice(b"LEFT(");
            }
            let (open, separator, close) = dialect.concat();
            value.extend_from_slice(open);
            for (index, piece) in pieces.iter().enumerate() {
                if index > 0 {
                    value.extend_from_slice(separator);
                }
                match piece {
                    PlacedPiece::Literal(literal) => value.extend_from_slice(literal),
                    PlacedPiece::Column(position) => value.extend_from_slice(&row[*position]),
                }
            }
            value.extend_from_slice(close);
            if let Some(max) = column.max_chars {
                // Writing to a `Vec` can't fail.
                let _ = write!(value, ", {max})");
            }
        }
    }
}
