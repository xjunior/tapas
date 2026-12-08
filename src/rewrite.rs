//! Sanitizes a database in place: works out the `UPDATE`s its rules ask for, then runs them or
//! writes them as a SQL script.

use crate::sql::{self, Dialect, KeyRange};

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
