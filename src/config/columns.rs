//! The two sides of a reference: a child's columns, and the parent's columns they point at.

use std::fmt::{self, Display, Formatter};
use std::slice;

/// The columns on one side of a reference: one, or several for a composite key. The columns on
/// the two sides pair up by position.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Columns(Vec<String>);

impl Columns {
    /// Wraps `columns`, which must not be empty.
    ///
    /// # Panics
    ///
    /// Panics if `columns` is empty.
    #[must_use]
    pub fn new(columns: Vec<String>) -> Self {
        assert!(
            !columns.is_empty(),
            "a reference follows at least one column"
        );
        Self(columns)
    }

    /// Returns the column names, in order.
    #[must_use]
    pub fn as_slice(&self) -> &[String] {
        &self.0
    }

    /// Iterates over the column names, in order.
    pub fn iter(&self) -> slice::Iter<'_, String> {
        self.0.iter()
    }
}

impl From<&str> for Columns {
    fn from(column: &str) -> Self {
        Self(vec![column.to_string()])
    }
}

impl Display for Columns {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self.0.as_slice() {
            [column] => f.write_str(column),
            columns => write!(f, "({})", columns.join(", ")),
        }
    }
}

/// A parent's columns, and the table or named sampler whose extracted rows they read.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnRef {
    /// The parent table, or the name of a sampler of it.
    pub table: String,
    /// The parent's columns.
    pub columns: Columns,
}

impl Display for ColumnRef {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.table, self.columns)
    }
}
