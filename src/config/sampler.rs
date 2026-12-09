//! One entry of `samplers`, and what the config alone says about it.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use serde::Deserialize;

use super::columns::{ColumnRef, Columns};
use super::limit::{Limit, Rows};

/// One entry of `samplers`: which rows of a table to extract.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sampler {
    /// The table the rows come from.
    pub table: String,
    /// Lets other samplers depend on just this sampler's rows: `deps: { id: <name>.column }`.
    pub name: Option<String>,
    /// A SQL condition the rows must meet, from the `where` key.
    #[serde(rename = "where")]
    pub filter: Option<String>,
    /// The SQL ordering applied before `limit`.
    pub order_by: Option<String>,
    /// How far the sampler reaches. Without one it takes no rows of its own, unless `of`
    /// narrows it to the rows that belong to its parents.
    pub limit: Option<Limit>,
    /// `my_column: parent.column`: only rows that belong to the parent's extracted rows. A list
    /// of such maps gives one reference over several columns for each item.
    #[serde(default, deserialize_with = "super::file::references")]
    pub of: BTreeMap<Columns, ColumnRef>,
    /// `my_column: parent.column`: the parent rows this table's rows point at get extracted too.
    /// Applies to every row of the table, whichever sampler brought it in. A list of such maps
    /// gives one reference over several columns for each item.
    #[serde(default, deserialize_with = "super::file::references")]
    pub deps: BTreeMap<Columns, ColumnRef>,
    /// The most rows in one INSERT for this table. Applies to every row of the table, whichever
    /// sampler brought it in, and replaces `--batch-rows` for it.
    pub batch_rows: Option<usize>,
    /// Where the sampler was defined, for messages: `users.yml sampler #2 (users)`.
    #[serde(skip)]
    pub origin: String,
}

impl Sampler {
    /// Returns whether the config asks the sampler to take rows: it has a `limit` other than
    /// `empty`, or an `of` that picks the rows belonging to its parents. One that doesn't only
    /// declares `deps`. [`Plan::takes_rows`] also says whether the plan runs it.
    ///
    /// [`Plan::takes_rows`]: crate::plan::Plan::takes_rows
    #[must_use]
    pub fn takes_rows(&self) -> bool {
        let limited = self
            .limit
            .as_ref()
            .is_some_and(|limit| limit.rows != Rows::Empty);
        limited || !self.of.is_empty()
    }

    /// Returns whether the sampler has `limit: all` and no `where` or `of`. `--since` can still
    /// narrow one with a `since`; the plan decides whether it keeps every row.
    #[must_use]
    pub fn is_unfiltered(&self) -> bool {
        self.filter.is_none()
            && self.of.is_empty()
            && self
                .limit
                .as_ref()
                .is_some_and(|limit| limit.rows == Rows::All)
    }

    /// Returns the most rows the sampler takes, if it has a cap.
    #[must_use]
    pub fn row_cap(&self) -> Option<u64> {
        match self.limit.as_ref()?.rows {
            Rows::All => None,
            Rows::Empty => Some(0),
            Rows::Count(count) => Some(count),
        }
    }

    /// Returns the columns `--since` filters on, or none when the sampler has no time window.
    #[must_use]
    pub fn since_columns(&self) -> &[String] {
        self.limit.as_ref().map_or(&[], |limit| &limit.since)
    }

    /// Fails when `batch_rows` is 0, since an INSERT needs at least one row.
    pub(super) fn check_batch_rows(&self) -> Result<()> {
        if self.batch_rows == Some(0) {
            bail!("{}: `batch_rows` must be at least 1", self.origin);
        }
        Ok(())
    }

    /// Fails when the sampler can't take a row and has nothing to say about its `deps` either.
    pub(super) fn check_reach(&self) -> Result<()> {
        if self
            .limit
            .as_ref()
            .is_some_and(|limit| limit.rows == Rows::Empty)
        {
            if self.filter.is_some() || self.order_by.is_some() {
                bail!(
                    "{}: `limit: empty` takes no rows, so `where` and `order_by` have nothing to \
                     apply to",
                    self.origin
                );
            }
            if !self.of.is_empty() {
                bail!(
                    "{}: `limit: empty` takes no rows, so it can't have `of`",
                    self.origin
                );
            }
            return Ok(());
        }
        if self.takes_rows() {
            return Ok(());
        }
        if self.filter.is_some() || self.order_by.is_some() {
            bail!(
                "{}: `where` and `order_by` need a `limit` to apply to; write `limit: all` to take \
                 every row that matches",
                self.origin
            );
        }
        if self.deps.is_empty() {
            bail!(
                "{}: takes no rows and declares no deps; write `limit: all` to copy the whole table",
                self.origin
            );
        }
        Ok(())
    }
}
