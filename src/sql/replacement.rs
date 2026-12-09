//! Writes the literal a sanitized value becomes, as a row is written. Runs once per sanitized
//! value.

use std::io::Write;

use xxhash_rust::xxh3;

use crate::db::Dialect;
use crate::sanitize::{PlacedAction, PlacedColumn, PlacedPiece, Scratch};
use crate::sql::{self, Kind};

/// Replaces `value`, the literal of `column` in `row`, with its sanitized literal.
pub(crate) fn write_replacement(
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
