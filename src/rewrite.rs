//! Sanitizes a database in place: works out the `UPDATE`s its rules ask for, then runs them or
//! writes them as a SQL script.

use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::db::Session;
use crate::report::Step;
use crate::schema::{Column, TypeFamily};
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

impl Session {
    /// Runs the statements of `tables` in one transaction, which a failure rolls back.
    pub async fn transaction(&mut self, dialect: Dialect, tables: &[&TableWork]) -> Result<()> {
        self.execute(sql::begin(dialect), Step::StartingTransaction)
            .await?;
        for work in tables {
            let count = work.statements.len();
            for (index, statement) in work.statements.iter().enumerate() {
                let Err(error) = self.run(statement).await else {
                    continue;
                };
                // A dropped connection rolls back too; this just doesn't wait for it.
                self.run(sql::ROLLBACK).await.ok();
                let error = error.context(format!(
                    "running statement {} of {count}: {}",
                    index + 1,
                    shown(statement)
                ));
                return Err(self
                    .at(Step::Sanitizing {
                        table: work.table.clone(),
                    })
                    .wrap(error));
            }
        }
        let tables = tables.iter().map(|work| work.table.clone()).collect();
        self.execute(sql::COMMIT, Step::Committing { tables }).await
    }
}

/// A sanitize statement as an error shows it: an `UPDATE` without its assignments, which hold
/// the rules' expressions, but with the `WHERE` that says which slice it was on.
fn shown(statement: &str) -> String {
    let Some((head, rest)) = statement.split_once(" SET ") else {
        return statement.to_string();
    };
    match rest.rfind(" WHERE ") {
        Some(start) => format!("{head} SET …{}", &rest[start..]),
        None => format!("{head} SET …"),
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
            .pair(
                &query,
                Step::Slicing {
                    table: table.to_string(),
                },
            )
            .await?;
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
pub fn slicing_key<'key>(primary_key: &'key [String], columns: &[Column]) -> Option<&'key str> {
    let [key] = primary_key else {
        return None;
    };
    let column = columns.iter().find(|column| &column.name == key)?;
    (column.family == TypeFamily::WholeNumber).then_some(key.as_str())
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

/// Groups the tables of `work` by the transaction they run in: one for each table when
/// `commit_each_table`, else one for all.
#[must_use]
pub fn groups(work: &[TableWork], commit_each_table: bool) -> Vec<Vec<&TableWork>> {
    if commit_each_table {
        work.iter().map(|table| vec![table]).collect()
    } else {
        vec![work.iter().collect()]
    }
}

/// Groups the statements of `work` by the transaction they run in, as [`groups`] does.
#[must_use]
pub fn transactions(work: &[TableWork], commit_each_table: bool) -> Vec<Vec<&str>> {
    groups(work, commit_each_table)
        .into_iter()
        .map(|group| {
            group
                .into_iter()
                .flat_map(|table| table.statements.iter().map(String::as_str))
                .collect()
        })
        .collect()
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
        text.push_str(&format!("{};\n", sql::COMMIT));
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

    fn column(dialect: Dialect, name: &str, data_type: &str) -> Column {
        Column::new(dialect, name.to_string(), data_type, None)
    }

    #[test]
    fn a_failed_statement_shows_its_slice_but_not_the_rules_expressions() {
        let range = KeyRange {
            key: "id",
            after: Some(100),
            through: Some(200),
        };
        let sets = [("email", "CONCAT('person', `id`, '@x.com')")];
        assert_eq!(
            shown(&sql::update(Dialect::MySql, "users", &sets, Some(range))),
            "UPDATE `users` SET … WHERE `id` > 100 AND `id` <= 200"
        );
        assert_eq!(
            shown(&sql::update(Dialect::Postgres, "users", &sets, None)),
            "UPDATE \"users\" SET …"
        );
        let note = sql::note_done(Dialect::MySql, "users");
        assert_eq!(shown(&note), note, "it holds nothing to hide");
    }

    #[test]
    fn slices_only_by_a_single_whole_number_key() {
        let id = vec!["id".to_string()];
        let typed = |dialect, data_type: &str| {
            [
                column(dialect, "id", data_type),
                column(dialect, "name", "text"),
            ]
        };
        let columns = |data_type: &str| typed(Dialect::MySql, data_type);
        let whole = [
            (Dialect::MySql, "int"),
            (Dialect::MySql, "bigint"),
            (Dialect::MySql, "smallint"),
            (Dialect::MySql, "tinyint"),
            (Dialect::MySql, "mediumint"),
            (Dialect::Postgres, "integer"),
        ];
        for (dialect, data_type) in whole {
            assert_eq!(
                slicing_key(&id, &typed(dialect, data_type)),
                Some("id"),
                "{data_type}"
            );
        }
        let other = [
            (Dialect::MySql, "varchar"),
            (Dialect::Postgres, "uuid"),
            (Dialect::MySql, "decimal"),
            (Dialect::Postgres, "numeric"),
            (Dialect::MySql, "double"),
            (Dialect::MySql, "date"),
        ];
        for (dialect, data_type) in other {
            assert_eq!(
                slicing_key(&id, &typed(dialect, data_type)),
                None,
                "{data_type}"
            );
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
