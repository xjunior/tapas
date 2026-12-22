//! The `Sanitizer`: what a config's rules do to each table's columns.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, anyhow, bail};

use super::encrypt::{Keyed, Secrets};
use super::rules::{Encrypting, Resolving, Sanitized, resolve};
use super::seed::Seed;
use crate::config::{Replacement, Rule, Sanitize};
use crate::db::Dialect;
use crate::plan::Plan;
use crate::schema::Column;
use crate::sql;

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
    pub(super) seed: Seed,
    pub(super) dialect: Dialect,
    pub(super) tables: BTreeMap<String, Vec<Sanitized>>,
    /// The variables an encryption needs that aren't set, where a placeholder stands for the
    /// encrypted value.
    pub(super) unset: Vec<String>,
}

impl Default for Sanitizer {
    /// Sanitizes nothing.
    fn default() -> Self {
        Self {
            seed: Seed(0),
            dialect: Dialect::default(),
            tables: BTreeMap::new(),
            unset: Vec::new(),
        }
    }
}

impl Sanitizer {
    /// Works out what the plan's rules do to each of its tables, given the source's `columns`
    /// per table and the `dialect` it speaks. Fails on a rule that names a column the table
    /// lacks, would break a reference, or writes something the column can't hold, and on an
    /// encryption whose key `secrets` lacks or holds at the wrong length.
    pub fn try_new(
        plan: &Plan,
        columns: &BTreeMap<String, Vec<Column>>,
        dialect: Dialect,
        seed: Seed,
        secrets: &Secrets,
    ) -> Result<Self> {
        let tables = plan.tables.keys().map(String::as_str);
        Self::try_new_for(
            &plan.sanitize,
            tables,
            |table| plan.references(table),
            columns,
            dialect,
            seed,
            secrets,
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
        secrets: &Secrets,
    ) -> Result<Self> {
        let keyed = keyed(rules, secrets)?;
        let encrypting = Encrypting {
            sanitize: rules,
            keyed: &keyed,
            seed,
        };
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
            let resolving = Resolving {
                dialect,
                table,
                own,
                global: &rules.columns,
                references: &references(table),
                columns: table_columns,
            };
            let sanitized = resolve(resolving, &encrypting)?;
            if !sanitized.is_empty() {
                sanitized_tables.insert(table.to_string(), sanitized);
            }
        }
        let unset = keyed
            .values()
            .filter_map(Keyed::unset)
            .map(str::to_string)
            .collect();
        Ok(Self {
            seed,
            dialect,
            tables: sanitized_tables,
            unset,
        })
    }

    /// Returns the variables an encryption needs that aren't set. A placeholder that names
    /// the variable stands for each value they would encrypt, so the SQL can't run as written.
    #[must_use]
    pub fn unset_variables(&self) -> &[String] {
        &self.unset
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

/// Works out the key of each encryption that a rule of `rules` uses, by name: once each, since
/// deriving one can take thousands of digests.
fn keyed<'a>(rules: &'a Sanitize, secrets: &Secrets) -> Result<BTreeMap<&'a str, Keyed<'a>>> {
    let mut keyed = BTreeMap::new();
    let all = rules.columns.iter().chain(rules.tables.values().flatten());
    for rule in all {
        let Replacement::Encrypted(encrypted) = &rule.replacement else {
            continue;
        };
        // A rule whose encryption can't be told is refused where the rule is resolved.
        let Ok((name, encryption)) = rules.encryption_for(encrypted) else {
            continue;
        };
        if keyed.contains_key(name) {
            continue;
        }
        let found = Keyed::try_new(name, encryption, secrets)
            .map_err(|error| anyhow!("{} sanitize.encryption.{name}: {error}", encryption.file))?;
        keyed.insert(name, found);
    }
    Ok(keyed)
}
