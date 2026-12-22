//! Decides what each sanitized column's values become, and rewrites rows' values to match.
//!
//! Rules are checked against the source's columns once, before anything is extracted, so a typo
//! or a rule that would break a reference stops the run before it writes a row.

mod encrypt;
pub mod fake;
pub mod in_place;
mod rules;
mod sanitizer;
mod seed;
#[cfg(test)]
mod tests;
mod values;

pub use self::encrypt::{Keys, Missing, Secrets};
pub(crate) use self::rules::{Action, Piece, Sanitized};
pub use self::rules::{ReferenceEnd, followed_by, followed_columns};
pub use self::sanitizer::{Assignment, Sanitizer};
pub use self::seed::Seed;
pub use self::values::{Placed, Scratch};
pub(crate) use self::values::{PlacedAction, PlacedColumn, PlacedPiece};
