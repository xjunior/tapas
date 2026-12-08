//! Sanitizes a database in place: works out the `UPDATE`s its rules ask for, then runs them or
//! writes them as a SQL script.

use std::path::PathBuf;

use anyhow::{Context, Result};
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Opts};
use tokio_postgres::SimpleQueryMessage;

use crate::endpoint::Side;
use crate::postgres::{self, Connected};
use crate::report::ParsingUrl;
use crate::schema::SourceColumn;
use crate::sql::{self, Dialect, KeyRange};

/// What a sanitize does with the statements it works out.
#[derive(Debug, Clone, PartialEq)]
pub enum Mode {
    /// Runs them on the database, with this secret for fakes.
    Apply {
        /// The secret every fake starts from.
        secret: String,
    },
    /// Prints them to stdout and changes nothing.
    DryRun,
    /// Writes them to a SQL script, gzipped when the path ends in `.gz`.
    File(PathBuf),
}

/// One connection to the database being sanitized.
pub enum Session {
    /// A MySQL server.
    MySql(Conn),
    /// A Postgres server.
    Postgres(Connected),
}

impl Session {
    /// Connects to the `dialect` database at `url`.
    pub async fn connect(dialect: Dialect, url: &str) -> Result<Self> {
        match dialect {
            Dialect::MySql => {
                let options = Opts::from_url(url).context(ParsingUrl(Side::Target))?;
                let mut connection = Conn::new(options)
                    .await
                    .context("connecting to the database")?;
                connection
                    .query_drop("SET NAMES utf8mb4")
                    .await
                    .context("setting up the connection")?;
                Ok(Self::MySql(connection))
            }
            Dialect::Postgres => {
                let config = postgres::config(url).context(ParsingUrl(Side::Target))?;
                let client = postgres::connect(&config)
                    .await
                    .context("connecting to the database")?;
                Ok(Self::Postgres(client))
            }
        }
    }

    /// Runs `statement`.
    pub async fn execute(&mut self, statement: &str) -> Result<()> {
        match self {
            Self::MySql(connection) => connection.query_drop(statement).await?,
            Self::Postgres(client) => {
                if let Err(error) = client.batch_execute(statement).await {
                    return Err(client.why_closed(error).await.into());
                }
            }
        }
        Ok(())
    }

    /// Returns the first column of every row `query` returns, leaving out NULLs.
    pub async fn column_of(&mut self, query: &str) -> Result<Vec<String>> {
        match self {
            Self::MySql(connection) => Ok(connection.query(query).await?),
            Self::Postgres(client) => {
                let mut values = Vec::new();
                for message in client.simple_query(query).await? {
                    if let SimpleQueryMessage::Row(row) = message
                        && let Some(value) = row.get(0)
                    {
                        values.push(value.to_string());
                    }
                }
                Ok(values)
            }
        }
    }

    /// Returns the two columns of the first row `query` returns, as text.
    pub async fn pair(&mut self, query: &str) -> Result<Option<(Option<String>, Option<String>)>> {
        match self {
            Self::MySql(connection) => Ok(connection.query_first(query).await?),
            Self::Postgres(client) => {
                for message in client.simple_query(query).await? {
                    if let SimpleQueryMessage::Row(row) = message {
                        let text = |index: usize| row.get(index).map(str::to_string);
                        return Ok(Some((text(0), text(1))));
                    }
                }
                Ok(None)
            }
        }
    }

    /// Runs `statements` in one transaction, which a failure rolls back.
    pub async fn transaction(&mut self, dialect: Dialect, statements: &[&str]) -> Result<()> {
        self.execute(sql::begin(dialect)).await?;
        for statement in statements {
            if let Err(error) = self.execute(statement).await {
                // A dropped connection rolls back too; this just doesn't wait for it.
                self.execute("ROLLBACK").await.ok();
                return Err(error);
            }
        }
        self.execute("COMMIT").await
    }
}

/// Returns where each slice of `table` ends but the last, going by `key` in slices of
/// `slice_rows` rows. A table that fits in one slice has none.
pub async fn slice_ends(
    session: &mut Session,
    dialect: Dialect,
    table: &str,
    key: &str,
    slice_rows: u64,
) -> Result<Vec<i128>> {
    let mut ends = Vec::new();
    let mut after = None;
    loop {
        let query = sql::slice_end_query(dialect, table, key, after, slice_rows);
        let found = session
            .pair(&query)
            .await
            .with_context(|| format!("cutting {table} into slices"))?;
        let Some((Some(end), Some(count))) = found else {
            return Ok(ends);
        };
        let count: u64 = count.parse().context("counting a slice's rows")?;
        if count < slice_rows {
            // The last slice: the open-ended one after the final end covers it.
            return Ok(ends);
        }
        let end: i128 = end
            .parse()
            .with_context(|| format!("{table}.{key} holds {end}, which isn't a whole number"))?;
        ends.push(end);
        after = Some(end);
    }
}

/// Returns the key to slice a table by: its primary key, when that is one column holding whole
/// numbers, which a range can cut. Any other key, or none, leaves the table in one piece.
#[must_use]
pub fn slicing_key<'key>(
    primary_key: &'key [String],
    columns: &[SourceColumn],
) -> Option<&'key str> {
    let [key] = primary_key else {
        return None;
    };
    let column = columns.iter().find(|column| &column.name == key)?;
    let whole = matches!(
        column.data_type.as_str(),
        "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint"
    );
    whole.then_some(key.as_str())
}

/// The statements that sanitize one table.
#[derive(Debug, Clone, PartialEq)]
pub struct TableWork {
    /// The table's name.
    pub table: String,
    /// First the one that notes the table as done, which fails when it already is, then one
    /// `UPDATE` per slice of the table.
    pub statements: Vec<String>,
}

/// Returns the statements that sanitize `table`, which sets each of `sets` (a column and its new
/// value). With a numeric `key` the table is cut where `ends` say, a key every slice ends at, so
/// each `UPDATE` touches a bounded number of rows through the key's index. Without one the
/// whole table goes in one `UPDATE`.
#[must_use]
pub fn table_work(
    dialect: Dialect,
    table: &str,
    sets: &[(&str, &str)],
    key: Option<&str>,
    ends: &[i128],
) -> TableWork {
    let mut statements = vec![sql::note_done(dialect, table)];
    match key {
        Some(key) if !ends.is_empty() => {
            let mut after = None;
            for &end in ends {
                let range = KeyRange {
                    key,
                    after,
                    through: Some(end),
                };
                statements.push(sql::update(dialect, table, sets, Some(range)));
                after = Some(end);
            }
            let rest = KeyRange {
                key,
                after,
                through: None,
            };
            statements.push(sql::update(dialect, table, sets, Some(rest)));
        }
        Some(_) | None => statements.push(sql::update(dialect, table, sets, None)),
    }
    TableWork {
        table: table.to_string(),
        statements,
    }
}

/// Groups the statements of `work` by the transaction they run in: one for each table when
/// `commit_each_table`, else one for all.
#[must_use]
pub fn transactions(work: &[TableWork], commit_each_table: bool) -> Vec<Vec<&str>> {
    if commit_each_table {
        work.iter()
            .map(|table| table.statements.iter().map(String::as_str).collect())
            .collect()
    } else {
        let all = work
            .iter()
            .flat_map(|table| table.statements.iter().map(String::as_str))
            .collect();
        vec![all]
    }
}

/// Writes `work` as a SQL script. The secret isn't in it: the script says where to set it.
#[must_use]
pub fn script(dialect: Dialect, work: &[TableWork], commit_each_table: bool) -> String {
    let mut text = String::from(
        "-- Sanitizes the database in place. Put your secret below before you run it: the same\n\
         -- secret makes the same fakes, in every table and every run.\n\
         -- Run it once. A second run is refused, because the tables are noted as done.\n",
    );
    let begin = sql::begin(dialect);
    text.push_str(&format!("{};\n", sql::set_secret(dialect, "<your secret>")));
    text.push_str(&format!("{};\n", sql::create_done_table(dialect)));
    for group in transactions(work, commit_each_table) {
        text.push_str(&format!("{begin};\n"));
        for statement in group {
            text.push_str(&format!("{statement};\n"));
        }
        text.push_str("COMMIT;\n");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    const SETS: [(&str, &str); 1] = [("email", "'a'")];

    fn work(table: &str) -> TableWork {
        TableWork {
            table: table.to_string(),
            statements: vec![format!("note {table}"), format!("update {table}")],
        }
    }

    fn column(name: &str, data_type: &str) -> SourceColumn {
        SourceColumn {
            name: name.to_string(),
            data_type: data_type.to_string(),
        }
    }

    #[test]
    fn slices_only_by_a_single_whole_number_key() {
        let id = vec!["id".to_string()];
        let columns = |data_type: &str| [column("id", data_type), column("name", "varchar")];
        for data_type in [
            "int",
            "bigint",
            "smallint",
            "tinyint",
            "mediumint",
            "integer",
        ] {
            assert_eq!(
                slicing_key(&id, &columns(data_type)),
                Some("id"),
                "{data_type}"
            );
        }
        for data_type in ["varchar", "uuid", "decimal", "numeric", "double", "date"] {
            assert_eq!(slicing_key(&id, &columns(data_type)), None, "{data_type}");
        }
        let pair = vec!["id".to_string(), "name".to_string()];
        assert_eq!(slicing_key(&pair, &columns("bigint")), None, "composite");
        assert_eq!(slicing_key(&[], &columns("bigint")), None, "no key");
        let missing = vec!["gone".to_string()];
        assert_eq!(
            slicing_key(&missing, &columns("bigint")),
            None,
            "no such column"
        );
    }

    #[test]
    fn notes_the_table_then_updates_it_whole_without_a_key() {
        let found = table_work(Dialect::MySql, "users", &SETS, None, &[]);
        assert_eq!(found.table, "users");
        assert_eq!(
            found.statements,
            [
                sql::note_done(Dialect::MySql, "users"),
                "UPDATE `users` SET `email` = 'a'".to_string()
            ]
        );
    }

    #[test]
    fn a_table_with_no_slice_end_is_updated_whole_even_with_a_key() {
        let found = table_work(Dialect::MySql, "users", &SETS, Some("id"), &[]);
        assert_eq!(found.statements[1], "UPDATE `users` SET `email` = 'a'");
        assert_eq!(found.statements.len(), 2);
    }

    #[test]
    fn cuts_a_keyed_table_into_slices_that_leave_no_gap_at_either_end() {
        let found = table_work(Dialect::MySql, "users", &SETS, Some("id"), &[100, 200]);
        assert_eq!(
            &found.statements[1..],
            [
                "UPDATE `users` SET `email` = 'a' WHERE `id` <= 100",
                "UPDATE `users` SET `email` = 'a' WHERE `id` > 100 AND `id` <= 200",
                "UPDATE `users` SET `email` = 'a' WHERE `id` > 200",
            ]
        );
    }

    #[test]
    fn one_transaction_for_the_run_or_one_for_each_table() {
        let all = [work("a"), work("b")];
        assert_eq!(
            transactions(&all, false),
            [["note a", "update a", "note b", "update b"]]
        );
        assert_eq!(
            transactions(&all, true),
            [["note a", "update a"], ["note b", "update b"]]
        );
    }

    #[test]
    fn writes_a_script_that_asks_for_the_secret_and_never_holds_it() {
        let all = [work("a"), work("b")];
        let text = script(Dialect::MySql, &all, true);
        assert!(
            text.starts_with("-- Sanitizes the database in place."),
            "{text}"
        );
        assert!(
            text.contains("SET @tapas_secret = '<your secret>';"),
            "{text}"
        );
        assert!(
            text.contains("CREATE TABLE IF NOT EXISTS `_tapas_sanitized`"),
            "{text}"
        );
        assert_eq!(text.matches("START TRANSACTION;\n").count(), 2, "{text}");
        assert_eq!(text.matches("COMMIT;\n").count(), 2, "{text}");
        assert!(text.contains("note a;\nupdate a;\n"), "{text}");

        let postgres = script(Dialect::Postgres, &all, false);
        assert!(
            postgres.contains("SELECT set_config('tapas.secret', '<your secret>', false);"),
            "{postgres}"
        );
        assert_eq!(postgres.matches("BEGIN;\n").count(), 1, "{postgres}");
    }
}
