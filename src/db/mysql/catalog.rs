//! What only MySQL answers about a query or a table: how it would run a query, and each
//! table's own `CREATE TABLE`.

use anyhow::{Context, Result};
use mysql_async::Row;
use mysql_async::prelude::Queryable;

use crate::db::Dialect;
use crate::db::source::Source;
use crate::report::{AtExt, Catalog, Purpose, Step};
use crate::schema::TableDefinition;
use crate::sql;

/// Asks the source how it would run `query`, which it only plans and never runs, and returns
/// the most rows the optimizer expects to read in a whole-table scan, or nothing when the
/// plan has none. The number is an estimate.
pub(crate) async fn explain(
    source: &Source,
    pool: &super::Pool,
    query: &[u8],
) -> Result<Option<u64>> {
    let mut explained = b"EXPLAIN ".to_vec();
    explained.extend_from_slice(query);
    let plan: Vec<Row> = pool
        .get()
        .await
        .at(|| source.at(Step::Connecting(Purpose::Explaining)))?
        .query(explained)
        .await
        .at(|| source.at(Step::Explaining))?;
    let mut largest: Option<u64> = None;
    for row in plan {
        let access: Option<String> = row.get_opt("type").and_then(Result::ok).flatten();
        if access.as_deref() != Some("ALL") {
            continue;
        }
        let rows: Option<u64> = row.get_opt("rows").and_then(Result::ok).flatten();
        largest = largest.max(Some(rows.unwrap_or(0)));
    }
    Ok(largest)
}

/// Asks the source how many rows it expects `query` to return, which it only plans and never
/// runs: the optimizer's rows to read, cut to the share it expects to pass the filter. The
/// number is an estimate, and nothing when the plan has no table.
pub(crate) async fn estimated_rows(
    source: &Source,
    pool: &super::Pool,
    query: &[u8],
) -> Result<Option<u64>> {
    let mut explained = b"EXPLAIN ".to_vec();
    explained.extend_from_slice(query);
    let plan: Vec<Row> = pool
        .get()
        .await
        .at(|| source.at(Step::Connecting(Purpose::Explaining)))?
        .query(explained)
        .await
        .at(|| source.at(Step::Explaining))?;
    let Some(row) = plan.first() else {
        return Ok(None);
    };
    let rows: Option<u64> = row.get_opt("rows").and_then(Result::ok).flatten();
    let filtered: Option<f64> = row.get_opt("filtered").and_then(Result::ok).flatten();
    // Rounded up, so a query that matches something never reads as none.
    let share = filtered.unwrap_or(100.0).clamp(0.0, 100.0) / 100.0;
    Ok(rows.map(|rows| (rows as f64 * share).ceil() as u64))
}

/// Returns the definition of each of `tables`, in the same order: its `CREATE TABLE`, as MySQL
/// has it.
/// Tells `read` how many it has after each one.
pub(crate) async fn definitions(
    source: &Source,
    pool: &super::Pool,
    tables: &[&str],
    mut read: impl FnMut(usize),
) -> Result<Vec<TableDefinition>> {
    let mut connection = pool
        .get()
        .await
        .at(|| source.connecting_for(Catalog::Definitions))?;
    let mut definitions = Vec::with_capacity(tables.len());
    for table in tables {
        let query = format!(
            "SHOW CREATE TABLE {}",
            sql::identifier(Dialect::MySql, table)
        );
        let row: Option<(String, String)> = connection
            .query_first(query)
            .await
            .at(|| source.at(Step::Catalog(Catalog::Definitions)))?;
        let (_, create) = row.with_context(|| source.missing(table))?;
        definitions.push(TableDefinition {
            table: (*table).to_string(),
            create,
            // MySQL's own statement holds every index, constraint and foreign key.
            additions: Vec::new(),
            triggers: Vec::new(),
            foreign_keys: Vec::new(),
        });
        read(definitions.len());
    }
    Ok(definitions)
}
