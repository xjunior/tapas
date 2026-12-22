//! The database a sample is read from.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::config::{ColumnRef, Columns};
use crate::db::Dialect;
use crate::db::dialect::identity_query;
use crate::db::endpoint::dialect_of;
use crate::db::identity::Identity;
use crate::db::{Endpoint, Side};
use crate::db::{mysql, postgres};
use crate::report::{At, AtExt, Catalog, ParsingUrl, Purpose, Step};
use crate::schema::{Column, ForeignKey, Schema, SchemaRow, TableDefinition, Trigger};
use crate::sql::{self, Kind};

/// Takes the rows of one query, as SQL literals, in the order the source sends them.
pub trait RowSink {
    /// Adds a row, with one literal per column.
    fn push(&mut self, row: Vec<Vec<u8>>) -> impl Future<Output = Result<()>> + Send;
}

/// What running a query on the source gave.
#[derive(Debug)]
pub struct Queried<S> {
    /// The sink, or nothing if the query returned no result set.
    pub sink: Option<S>,
    /// How long the query waited for one of the source's connections.
    pub waited: Duration,
}

/// The source database, with at most a set number of connections open at once. Clones share
/// the connections.
#[derive(Clone)]
pub struct Source {
    pools: Pools,
    side: Side,
    endpoint: Endpoint,
}

/// The connections of a `Source`, by the kind of server.
#[derive(Clone)]
enum Pools {
    MySql(mysql::Pool),
    Postgres(postgres::Pool),
}

impl Source {
    /// Prepares connections to `side`'s database at `url`, at most `connections` at once, each
    /// only allowed to read, and takes the dialect from the URL. Nothing connects until the first
    /// query.
    ///
    /// # Errors
    ///
    /// Fails when the URL starts with neither `mysql://` nor `postgres://`, or doesn't parse. The
    /// error names `side`, which is the target when `tapas sanitize` reads the database it
    /// sanitizes.
    pub fn open(side: Side, url: &str, connections: usize) -> Result<Self> {
        let dialect = dialect_of(url, side)?;
        let pools = Self::pools(dialect, url, connections).context(ParsingUrl(side))?;
        let endpoint = Endpoint::parse(url).context(ParsingUrl(side))?;
        Ok(Self {
            pools,
            side,
            endpoint,
        })
    }

    fn pools(dialect: Dialect, url: &str, connections: usize) -> Result<Pools> {
        Ok(match dialect {
            Dialect::MySql => Pools::MySql(mysql::connect::read_only_pool(url, connections)?),
            Dialect::Postgres => {
                Pools::Postgres(postgres::connect::read_only_pool(url, connections)?)
            }
        })
    }

    /// Runs `query` on the source, which reads rows of `table`, and feeds its rows to a sink.
    /// `connected` runs once the query has one of the source's connections, which it may wait
    /// for. `start` makes the sink from the result's column names and the kinds of their values,
    /// once the source has sent them. Returns the sink, or nothing if the query returned no result
    /// set.
    pub async fn query<S: RowSink>(
        &self,
        table: &str,
        query: &[u8],
        connected: impl FnOnce(),
        start: impl FnOnce(&[String], &[Kind]) -> Result<S>,
    ) -> Result<Queried<S>> {
        match &self.pools {
            Pools::MySql(pool) => {
                mysql::rows::mysql_rows(self, pool, table, query, connected, start).await
            }
            Pools::Postgres(pool) => {
                postgres::rows::postgres_rows(self, pool, table, query, connected, start).await
            }
        }
    }

    /// Says where a failure of `step` happened: on this database.
    pub(super) fn at(&self, step: Step) -> At {
        At {
            side: self.side,
            endpoint: self.endpoint.clone(),
            step,
        }
    }

    /// Says where a failure to connect to read `catalog` happened.
    pub(super) fn connecting_for(&self, catalog: Catalog) -> At {
        self.at(Step::Connecting(Purpose::Catalog(catalog)))
    }

    /// Says the database has no table `table`.
    pub(super) fn missing(&self, table: &str) -> String {
        format!("{} ({}) has no table {table}", self.side, self.endpoint)
    }

    /// Returns which side of the run the database is on.
    #[must_use]
    pub fn side(&self) -> Side {
        self.side
    }

    /// Returns where the database is.
    #[must_use]
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Returns the SQL the source speaks.
    #[must_use]
    pub fn dialect(&self) -> Dialect {
        match &self.pools {
            Pools::MySql(_) => Dialect::MySql,
            Pools::Postgres(_) => Dialect::Postgres,
        }
    }

    /// Asks the source how it would run `query`, which it only plans and never runs, and returns
    /// the most rows the optimizer expects to read in a whole-table scan, or nothing when the
    /// plan has none. The number is an estimate. Only MySQL is supported.
    pub async fn explain(&self, query: &[u8]) -> Result<Option<u64>> {
        let Pools::MySql(pool) = &self.pools else {
            bail!("explaining queries works with a MySQL source only, not Postgres");
        };
        mysql::catalog::explain(self, pool, query).await
    }

    /// Asks the source how many rows it expects `query` to return, which it only plans and never
    /// runs: the optimizer's rows to read, cut to the share it expects to pass the filter. Only
    /// MySQL is supported. The number is an estimate, and nothing when the plan has no table.
    pub async fn estimated_rows(&self, query: &[u8]) -> Result<Option<u64>> {
        let Pools::MySql(pool) = &self.pools else {
            bail!("estimating a query's rows works with a MySQL source only, not Postgres");
        };
        mysql::catalog::estimated_rows(self, pool, query).await
    }

    /// Returns the columns of `tables` in the current database, per table, in their order.
    pub async fn columns(&self, tables: &[&str]) -> Result<BTreeMap<String, Vec<Column>>> {
        let query = sql::columns_query(self.dialect(), tables);
        let query = str::from_utf8(&query).context("table names are UTF-8")?;
        let rows = self.text_rows(query, Catalog::Columns).await?;
        let mut columns: BTreeMap<String, Vec<Column>> = BTreeMap::new();
        for row in &rows {
            let max_chars: Option<u64> = value(row, 3)
                .map(str::parse)
                .transpose()
                .context("reading a column's length")?;
            columns.entry(text(row, 0)).or_default().push(Column::new(
                self.dialect(),
                text(row, 1),
                value(row, 2).unwrap_or_default(),
                max_chars,
            ));
        }
        Ok(columns)
    }

    /// Returns the base tables of the current database with their columns, types, primary keys,
    /// foreign keys and the row counts the source estimates, from its catalogs alone: no table is
    /// read.
    pub async fn schema(&self) -> Result<Schema> {
        let tables = self.tables().await?;
        Ok(tables.with_keys(self.primary_keys().await?, self.foreign_keys().await?))
    }

    /// Like [`Source::schema`], with the `foreign_keys` the caller already read in place of reading
    /// them again.
    pub async fn schema_with_foreign_keys(&self, foreign_keys: Vec<ForeignKey>) -> Result<Schema> {
        let tables = self.tables().await?;
        Ok(tables.with_keys(self.primary_keys().await?, foreign_keys))
    }

    /// Returns the base tables of the current database with their columns and estimated rows,
    /// and no keys.
    async fn tables(&self) -> Result<Schema> {
        let query = sql::schema_query(self.dialect());
        let mut rows = Vec::new();
        for row in &self.text_rows(query, Catalog::Tables).await? {
            // Negative: the database has no statistics for the table yet.
            let estimate: Option<i64> = value(row, 3)
                .map(str::parse)
                .transpose()
                .context("reading a table's estimated rows")?;
            rows.push(SchemaRow {
                table: text(row, 0),
                column: value(row, 1).map(|name| {
                    let data_type = value(row, 2).unwrap_or_default();
                    Column::new(self.dialect(), name.to_string(), data_type, None)
                }),
                estimated_rows: estimate.and_then(|rows| u64::try_from(rows).ok()),
            });
        }
        Ok(Schema::from_rows(rows))
    }

    /// Returns the foreign keys between tables of the current database, which a sample follows
    /// like `deps`. A key over several columns is one entry.
    pub async fn foreign_keys(&self) -> Result<Vec<ForeignKey>> {
        let query = sql::foreign_keys_query(self.dialect());
        let rows = self.text_rows(query, Catalog::ForeignKeys).await?;
        let rows = rows
            .iter()
            .map(|row| {
                let text = |index| text(row, index);
                (text(0), text(1), text(2), text(3), text(4))
            })
            .collect();
        Ok(group_foreign_keys(rows))
    }

    /// Returns the triggers of `tables` to create once their rows are in, in that order. A
    /// MySQL trigger fires on every row that goes in, so it can't come with its table. A
    /// Postgres trigger can't fire while a sample loads, so it comes in the table's definition,
    /// and there is none here.
    pub async fn triggers(&self, tables: &[&str]) -> Result<Vec<Trigger>> {
        match &self.pools {
            Pools::MySql(pool) => mysql::catalog::triggers(self, pool, tables).await,
            Pools::Postgres(_) => Ok(Vec::new()),
        }
    }

    /// Returns the primary key columns of every table in the current database, in key order.
    /// A table without a primary key has no entry.
    pub async fn primary_keys(&self) -> Result<BTreeMap<String, Vec<String>>> {
        let query = sql::primary_keys_query(self.dialect());
        let rows = self.text_rows(query, Catalog::PrimaryKeys).await?;
        let rows = rows
            .iter()
            .map(|row| (text(row, 0), text(row, 1)))
            .collect();
        Ok(group_primary_keys(rows))
    }

    /// Asks the server which database the source's connections reach.
    /// Nothing when it can't say.
    pub(super) async fn identity(&self) -> Result<Option<Identity>> {
        let query = identity_query(self.dialect());
        Identity::from_answer(self.text_rows(query, Catalog::Identity).await)
    }

    /// Runs `query`, which reads `catalog`, on one of the database's connections, and returns its
    /// rows with every value as text.
    pub(super) async fn text_rows(
        &self,
        query: &str,
        catalog: Catalog,
    ) -> Result<Vec<Vec<Option<String>>>> {
        let reading = || self.at(Step::Catalog(catalog));
        match &self.pools {
            Pools::MySql(pool) => {
                let mut connection = pool.get().await.at(|| self.connecting_for(catalog))?;
                mysql::session::text_rows(&mut connection, query)
                    .await
                    .at(reading)
            }
            Pools::Postgres(pool) => {
                let connection = pool.get().await.at(|| self.connecting_for(catalog))?;
                postgres::session::text_rows(&connection, query)
                    .await
                    .at(reading)
            }
        }
    }

    /// Returns the definition of each of `tables`, in the same order, as the source has it.
    /// MySQL says its `CREATE TABLE` itself, with every index, key and constraint. For Postgres it
    /// is built from the catalogs, with the statements that add the indexes, constraints,
    /// foreign keys and triggers.
    ///
    /// `read` hears how many tables were read so far, and all of them at the end, so a source
    /// with many tables can show how far it got. MySQL answers a table at a time. Postgres
    /// answers them all at once, so it says so once.
    pub async fn definitions(
        &self,
        tables: &[&str],
        mut read: impl FnMut(usize),
    ) -> Result<Vec<TableDefinition>> {
        match &self.pools {
            Pools::MySql(pool) => mysql::catalog::definitions(self, pool, tables, read).await,
            Pools::Postgres(_) => {
                let definitions = postgres::catalog::definitions(self, tables).await?;
                read(definitions.len());
                Ok(definitions)
            }
        }
    }

    /// Closes every connection.
    pub async fn disconnect(self) {
        match self.pools {
            Pools::MySql(pool) => {
                pool.disconnect().await.ok();
            }
            Pools::Postgres(pool) => pool.close(),
        }
    }
}

/// The value of a catalog `row` at `index`, unless it's NULL.
fn value(row: &[Option<String>], index: usize) -> Option<&str> {
    row.get(index).and_then(Option::as_deref)
}

/// The value of a catalog `row` at `index`, or an empty string for NULL.
fn text(row: &[Option<String>], index: usize) -> String {
    value(row, index).unwrap_or_default().to_string()
}

/// Joins the rows of a primary keys query, one per column of a key, into one entry per table.
/// Rows of one table come together and in the key's order.
#[must_use]
fn group_primary_keys(rows: Vec<(String, String)>) -> BTreeMap<String, Vec<String>> {
    let mut keys: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (table, column) in rows {
        keys.entry(table).or_default().push(column);
    }
    keys
}

/// Joins the rows of a foreign keys query, one per column of a key, into one entry per key. Rows
/// of one key come together and in the key's order.
#[must_use]
fn group_foreign_keys(rows: Vec<(String, String, String, String, String)>) -> Vec<ForeignKey> {
    let mut keys: Vec<(ForeignKey, Vec<String>, Vec<String>)> = Vec::new();
    for (name, table, column, parent, parent_column) in rows {
        match keys.last_mut() {
            Some((key, columns, parent_columns)) if key.name == name && key.table == table => {
                columns.push(column);
                parent_columns.push(parent_column);
            }
            _ => keys.push((
                ForeignKey {
                    name,
                    table,
                    columns: Columns::from(column.as_str()),
                    parent: ColumnRef {
                        table: parent,
                        columns: Columns::from(parent_column.as_str()),
                    },
                },
                vec![column],
                vec![parent_column],
            )),
        }
    }
    keys.into_iter()
        .map(|(mut key, columns, parent_columns)| {
            key.columns = Columns::new(columns);
            key.parent.columns = Columns::new(parent_columns);
            key
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(
        name: &str,
        table: &str,
        column: &str,
        parent: &str,
        to: &str,
    ) -> (String, String, String, String, String) {
        let text = |value: &str| value.to_string();
        (
            text(name),
            text(table),
            text(column),
            text(parent),
            text(to),
        )
    }

    #[test]
    fn joins_the_columns_of_a_key() {
        let keys = group_foreign_keys(vec![
            row(
                "memberships_user_fk",
                "memberships",
                "tenant_id",
                "users",
                "tenant_id",
            ),
            row(
                "memberships_user_fk",
                "memberships",
                "user_id",
                "users",
                "id",
            ),
            row("orders_user_fk", "orders", "user_id", "users", "id"),
        ]);
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].name, "memberships_user_fk");
        assert_eq!(keys[0].columns.to_string(), "(tenant_id, user_id)");
        assert_eq!(keys[0].parent.to_string(), "users.(tenant_id, id)");
        assert_eq!(keys[1].columns.to_string(), "user_id");
        assert_eq!(keys[1].parent.to_string(), "users.id");
    }

    #[test]
    fn joins_the_columns_of_a_primary_key_in_order() {
        let keys = group_primary_keys(vec![
            ("memberships".to_string(), "tenant_id".to_string()),
            ("memberships".to_string(), "user_id".to_string()),
            ("users".to_string(), "id".to_string()),
        ]);
        assert_eq!(keys.len(), 2);
        assert_eq!(keys["memberships"], ["tenant_id", "user_id"]);
        assert_eq!(keys["users"], ["id"]);
    }
}
