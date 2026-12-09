//! Decides what each sanitized column's values become, and rewrites rows' values to match.
//!
//! Rules are checked against the source's columns once, before anything is extracted, so a typo
//! or a rule that would break a reference stops the run before it writes a row.

pub mod fake;
pub mod in_place;
mod rules;
mod seed;
#[cfg(test)]
mod tests;
mod values;

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};

use self::rules::resolve;
use crate::config::{Rule, Sanitize};
use crate::db::Dialect;
use crate::plan::Plan;
use crate::schema::Column;
use crate::sql;

pub(crate) use self::rules::{Action, Piece, Sanitized};
pub use self::rules::{ReferenceEnd, followed_by, followed_columns};
pub use self::seed::Seed;
pub use self::values::{Placed, Scratch};
pub(crate) use self::values::{PlacedAction, PlacedColumn, PlacedPiece};

/// A column an in-place sanitize rewrites, and the SQL expression that makes its new value.
#[derive(Debug, Clone, PartialEq)]
pub struct Assignment {
    /// The column's name.
    pub column: String,
    /// The new value, which can read the row's current values.
    pub expression: String,
}

/// Every table's sanitized columns, and the seed fakes start from.
#[derive(Debug, Clone, PartialEq)]
pub struct Sanitizer {
    seed: Seed,
    dialect: Dialect,
    tables: BTreeMap<String, Vec<Sanitized>>,
}

impl Default for Sanitizer {
    /// Sanitizes nothing.
    fn default() -> Self {
        Self {
            seed: Seed(0),
            dialect: Dialect::default(),
            tables: BTreeMap::new(),
        }
    }
}

impl Sanitizer {
    /// Works out what the plan's rules do to each of its tables, given the source's `columns`
    /// per table and the `dialect` it speaks. Fails on a rule that names a column the table lacks, would break a reference,
    /// or writes something the column can't hold.
    pub fn try_new(
        plan: &Plan,
        columns: &BTreeMap<String, Vec<Column>>,
        dialect: Dialect,
        seed: Seed,
    ) -> Result<Self> {
        let tables = plan.tables.keys().map(String::as_str);
        Self::try_new_for(
            &plan.sanitize,
            tables,
            |table| plan.references(table),
            columns,
            dialect,
            seed,
        )
    }

    /// Like [`Sanitizer::try_new`], for any `tables`, with `references` saying which columns of
    /// a table a reference follows.
    pub fn try_new_for<'tables, 'refs>(
        rules: &Sanitize,
        tables: impl IntoIterator<Item = &'tables str>,
        references: impl Fn(&str) -> BTreeSet<&'refs str>,
        columns: &BTreeMap<String, Vec<Column>>,
        dialect: Dialect,
        seed: Seed,
    ) -> Result<Self> {
        let mut sanitized_tables = BTreeMap::new();
        for table in tables {
            let own: &[Rule] = rules.tables.get(table).map_or(&[], Vec::as_slice);
            if own.is_empty() && rules.columns.is_empty() {
                continue;
            }
            let Some(table_columns) = columns.get(table) else {
                if let Some(rule) = own.first() {
                    bail!(
                        "{}: sanitize.tables.{table}: the source has no table {table}",
                        rule.file
                    );
                }
                continue;
            };
            let sanitized = resolve(
                dialect,
                table,
                own,
                &rules.columns,
                &references(table),
                table_columns,
            )?;
            if !sanitized.is_empty() {
                sanitized_tables.insert(table.to_string(), sanitized);
            }
        }
        Ok(Self {
            seed,
            dialect,
            tables: sanitized_tables,
        })
    }

    /// Returns the tables that have a sanitized column, in name order.
    pub fn tables(&self) -> impl Iterator<Item = &str> {
        self.tables.keys().map(String::as_str)
    }

    /// Returns what each sanitized column of `table` becomes, as SQL expressions over the row's
    /// current values, for an `UPDATE` that sanitizes in place. NULL and empty values stay as
    /// they are.
    #[must_use]
    pub fn assignments(&self, table: &str) -> Vec<Assignment> {
        let sanitized = self.tables.get(table).map_or(&[][..], Vec::as_slice);
        sanitized
            .iter()
            .map(|column| Assignment {
                column: column.column.clone(),
                expression: sql::assignment(self.dialect, column),
            })
            .collect()
    }
}
