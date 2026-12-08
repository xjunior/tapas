//! The database a sample is read from.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio_postgres::SimpleQueryMessage;

use crate::config::{ColumnRef, Columns};
use crate::db::{Endpoint, Side};
use crate::db::{mysql, postgres};
use crate::report::{At, AtExt, Catalog, ParsingUrl, Purpose, Step};
use crate::schema::{ColumnInfo, ForeignKey, Schema, SchemaRow, SourceColumn};
use crate::sql::{self, Dialect, Kind};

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
    MySql(mysql_async::Pool),
    Postgres(postgres::Pool),
}

impl Source {
    /// Prepares connections to the `dialect` database at `url`, at most `connections` at once,
    /// each only allowed to read. Nothing connects until the first query.
    pub fn try_new(dialect: Dialect, url: &str, connections: usize) -> Result<Self> {
        Self::try_new_with_side(Side::Source, dialect, url, connections)
    }

    /// Like [`Source::try_new`], for a database on `side` of the run: `tapas sanitize` reads its
    /// target's catalogs through a `Source`.
    pub fn try_new_with_side(
        side: Side,
        dialect: Dialect,
        url: &str,
        connections: usize,
    ) -> Result<Self> {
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
    pub async fn columns(&self, tables: &[&str]) -> Result<BTreeMap<String, Vec<ColumnInfo>>> {
        use mysql_async::prelude::Queryable;

        let query = sql::columns_query(self.dialect(), tables);
        let mut columns: BTreeMap<String, Vec<ColumnInfo>> = BTreeMap::new();
        let mut add = |table: String, name: String, data_type: &str, max_chars: Option<u64>| {
            columns
                .entry(table)
                .or_default()
                .push(ColumnInfo::new(name, data_type, max_chars));
        };
        match &self.pools {
            Pools::MySql(pool) => {
                let mut connection = pool
                    .get_conn()
                    .await
                    .at(|| self.connecting_for(Catalog::Columns))?;
                let rows: Vec<(String, String, String, Option<u64>)> = connection
                    .query(query.as_slice())
                    .await
                    .at(|| self.at(Step::Catalog(Catalog::Columns)))?;
                for (table, name, data_type, max_chars) in rows {
                    add(table, name, &data_type, max_chars);
                }
            }
            Pools::Postgres(pool) => {
                let query = str::from_utf8(&query).context("table names are UTF-8")?;
                let messages = pool
                    .get()
                    .await
                    .at(|| self.connecting_for(Catalog::Columns))?
                    .simple_query(query)
                    .await
                    .at(|| self.at(Step::Catalog(Catalog::Columns)))?;
                for message in messages {
                    // Every value comes as text.
                    let SimpleQueryMessage::Row(row) = message else {
                        continue;
                    };
                    let text = |index: usize| row.get(index).unwrap_or_default().to_string();
                    let max_chars: Option<u64> = row
                        .get(3)
                        .map(str::parse)
                        .transpose()
                        .context("reading a column's length")?;
                    add(text(0), text(1), row.get(2).unwrap_or_default(), max_chars);
                }
            }
        }
        Ok(columns)
    }

    /// Returns the base tables of the current database with their columns, types, primary keys,
    /// foreign keys and the row counts the source estimates, from its catalogs alone: no table is
    /// read.
    pub async fn schema(&self) -> Result<Schema> {
        use mysql_async::prelude::Queryable;

        let query = sql::schema_query(self.dialect());
        let rows: Vec<SchemaQueryRow> = match &self.pools {
            Pools::MySql(pool) => pool
                .get_conn()
                .await
                .at(|| self.connecting_for(Catalog::Tables))?
                .query(query)
                .await
                .at(|| self.at(Step::Catalog(Catalog::Tables)))?,
            Pools::Postgres(pool) => {
                let messages = pool
                    .get()
                    .await
                    .at(|| self.connecting_for(Catalog::Tables))?
                    .simple_query(query)
                    .await
                    .at(|| self.at(Step::Catalog(Catalog::Tables)))?;
                let mut rows = Vec::new();
                for message in messages {
                    // Every value comes as text.
                    let SimpleQueryMessage::Row(row) = message else {
                        continue;
                    };
                    let text = |index: usize| row.get(index).unwrap_or_default().to_string();
                    // Negative: Postgres has no statistics for the table yet.
                    let estimate: Option<i64> = row
                        .get(3)
                        .map(str::parse)
                        .transpose()
                        .context("reading a table's estimated rows")?;
                    let estimate = estimate.and_then(|rows| u64::try_from(rows).ok());
                    rows.push((
                        text(0),
                        row.get(1).map(str::to_string),
                        row.get(2).map(str::to_string),
                        estimate,
                    ));
                }
                rows
            }
        };
        let rows = rows
            .into_iter()
            .map(|(table, name, data_type, estimated_rows)| SchemaRow {
                table,
                column: name.map(|name| SourceColumn {
                    name,
                    data_type: data_type.unwrap_or_default().to_lowercase(),
                }),
                estimated_rows,
            })
            .collect();
        Ok(Schema::from_rows(rows)
            .with_keys(self.primary_keys().await?, self.foreign_keys().await?))
    }

    /// Returns the foreign keys between tables of the current database, which a sample follows
    /// like `deps`. A key over several columns is one entry.
    pub async fn foreign_keys(&self) -> Result<Vec<ForeignKey>> {
        use mysql_async::prelude::Queryable;

        let query = sql::foreign_keys_query(self.dialect());
        let rows: Vec<(String, String, String, String, String)> = match &self.pools {
            Pools::MySql(pool) => pool
                .get_conn()
                .await
                .at(|| self.connecting_for(Catalog::ForeignKeys))?
                .query(query)
                .await
                .at(|| self.at(Step::Catalog(Catalog::ForeignKeys)))?,
            Pools::Postgres(pool) => {
                let messages = pool
                    .get()
                    .await
                    .at(|| self.connecting_for(Catalog::ForeignKeys))?
                    .simple_query(query)
                    .await
                    .at(|| self.at(Step::Catalog(Catalog::ForeignKeys)))?;
                let mut rows = Vec::new();
                for message in messages {
                    // Every value comes as text.
                    let SimpleQueryMessage::Row(row) = message else {
                        continue;
                    };
                    let text = |index: usize| row.get(index).unwrap_or_default().to_string();
                    rows.push((text(0), text(1), text(2), text(3), text(4)));
                }
                rows
            }
        };
        Ok(group_foreign_keys(rows))
    }

    /// Returns the primary key columns of every table in the current database, in key order.
    /// A table without a primary key has no entry.
    pub async fn primary_keys(&self) -> Result<BTreeMap<String, Vec<String>>> {
        use mysql_async::prelude::Queryable;

        let query = sql::primary_keys_query(self.dialect());
        let rows: Vec<(String, String)> = match &self.pools {
            Pools::MySql(pool) => pool
                .get_conn()
                .await
                .at(|| self.connecting_for(Catalog::PrimaryKeys))?
                .query(query)
                .await
                .at(|| self.at(Step::Catalog(Catalog::PrimaryKeys)))?,
            Pools::Postgres(pool) => {
                let messages = pool
                    .get()
                    .await
                    .at(|| self.connecting_for(Catalog::PrimaryKeys))?
                    .simple_query(query)
                    .await
                    .at(|| self.at(Step::Catalog(Catalog::PrimaryKeys)))?;
                let mut rows = Vec::new();
                for message in messages {
                    // Every value comes as text.
                    let SimpleQueryMessage::Row(row) = message else {
                        continue;
                    };
                    let text = |index: usize| row.get(index).unwrap_or_default().to_string();
                    rows.push((text(0), text(1)));
                }
                rows
            }
        };
        Ok(group_primary_keys(rows))
    }

    /// Returns the `CREATE TABLE` statement of each of `tables`, in the same order, as the source
    /// has it. MySQL says so itself; for Postgres it is built from the catalogs and holds the
    /// columns, their types, defaults and NOT NULL, and the primary key: no other index or
    /// constraint.
    pub async fn definitions(&self, tables: &[&str]) -> Result<Vec<String>> {
        match &self.pools {
            Pools::MySql(pool) => mysql::catalog::definitions(self, pool, tables).await,
            Pools::Postgres(pool) => postgres::catalog::definitions(self, pool, tables).await,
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

/// A row of the schema query: table, column, type, and the table's estimated rows.
type SchemaQueryRow = (String, Option<String>, Option<String>, Option<u64>);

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
