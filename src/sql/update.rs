//! Builds the statements that sanitize a database in place: the `UPDATE`s, the probes that cut a
//! table into key ranges, and the table that remembers which tables are done.

use super::Kind;
use super::dialect::{Dialect, identifier, literal};

/// The table where a run notes each table it sanitized, so sanitizing twice is refused instead of
/// hashing hashes.
pub const DONE_TABLE: &str = "_tapas_sanitized";

/// A slice of a table by its numeric key: rows after `after`, up to and including `through`.
/// A bound that's missing is open, so the first and last slice cover rows added since the bounds
/// were read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyRange<'key> {
    /// The key column.
    pub key: &'key str,
    /// Rows with a greater key.
    pub after: Option<i128>,
    /// Rows with a key no greater than this.
    pub through: Option<i128>,
}

/// Returns the `UPDATE` that sets each of `sets`, a column and the expression that makes its new
/// value, in the rows of `range`, or in the whole table without one.
#[must_use]
pub fn update(
    dialect: Dialect,
    table: &str,
    sets: &[(&str, &str)],
    range: Option<KeyRange<'_>>,
) -> String {
    let table = identifier(dialect, table);
    let assignments: Vec<String> = sets
        .iter()
        .map(|(column, expression)| format!("{} = {expression}", identifier(dialect, column)))
        .collect();
    let mut sql = format!("UPDATE {table} SET {}", assignments.join(", "));
    if let Some(range) = range {
        let key = identifier(dialect, range.key);
        match (range.after, range.through) {
            (None, None) => {}
            (None, Some(through)) => sql.push_str(&format!(" WHERE {key} <= {through}")),
            (Some(after), Some(through)) => {
                sql.push_str(&format!(" WHERE {key} > {after} AND {key} <= {through}"));
            }
            (Some(after), None) => sql.push_str(&format!(" WHERE {key} > {after}")),
        }
    }
    sql
}

/// Returns the query that finds where the next slice of `size` rows of `table` ends: the greatest
/// of the next `size` keys after `after`, and how many keys it found. The greatest is NULL when no
/// row is left.
#[must_use]
pub fn slice_end_query(
    dialect: Dialect,
    table: &str,
    key: &str,
    after: Option<i128>,
    size: u64,
) -> String {
    let (table, key) = (identifier(dialect, table), identifier(dialect, key));
    let slice = identifier(dialect, "slice");
    let after = after.map_or(String::new(), |after| format!(" WHERE {key} > {after}"));
    format!(
        "SELECT MAX({key}), COUNT(*) FROM (SELECT {key} FROM {table}{after} ORDER BY {key} LIMIT {size}) AS {slice}"
    )
}

/// Returns the statement that creates [`DONE_TABLE`] unless it exists.
#[must_use]
pub fn create_done_table(dialect: Dialect) -> String {
    let table = identifier(dialect, DONE_TABLE);
    let column = identifier(dialect, "table_name");
    let kind = match dialect {
        Dialect::MySql => "VARCHAR(255) NOT NULL PRIMARY KEY",
        Dialect::Postgres => "text PRIMARY KEY",
    };
    format!("CREATE TABLE IF NOT EXISTS {table} ({column} {kind})")
}

/// Returns the query that lists the tables [`DONE_TABLE`] holds.
#[must_use]
pub fn done_tables_query(dialect: Dialect) -> String {
    format!(
        "SELECT {} FROM {}",
        identifier(dialect, "table_name"),
        identifier(dialect, DONE_TABLE)
    )
}

/// Returns the statement that notes `table` as done. It fails when the table is already there.
#[must_use]
pub fn note_done(dialect: Dialect, table: &str) -> String {
    format!(
        "INSERT INTO {} ({}) VALUES ({})",
        identifier(dialect, DONE_TABLE),
        identifier(dialect, "table_name"),
        text(dialect, table)
    )
}

/// Returns `value` as a quoted string.
fn text(dialect: Dialect, value: &str) -> String {
    let quoted = literal(dialect, Kind::Text, Some(value.as_bytes()));
    String::from_utf8(quoted).expect("quoting a str keeps it UTF-8")
}

/// Returns the statement that starts a transaction.
#[must_use]
pub fn begin(dialect: Dialect) -> &'static str {
    match dialect {
        Dialect::MySql => "START TRANSACTION",
        Dialect::Postgres => "BEGIN",
    }
}

/// Returns the statement that gives the session the `secret` fakes start from.
#[must_use]
pub fn set_secret(dialect: Dialect, secret: &str) -> String {
    let secret = text(dialect, secret);
    match dialect {
        Dialect::MySql => format!("SET @tapas_secret = {secret}"),
        Dialect::Postgres => format!("SELECT set_config('tapas.secret', {secret}, false)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SETS: [(&str, &str); 2] = [("email", "'a'"), ("ssn", "NULL")];

    #[test]
    fn updates_a_whole_table() {
        assert_eq!(
            update(Dialect::MySql, "users", &SETS, None),
            "UPDATE `users` SET `email` = 'a', `ssn` = NULL"
        );
        assert_eq!(
            update(Dialect::Postgres, "users", &SETS, None),
            "UPDATE \"users\" SET \"email\" = 'a', \"ssn\" = NULL"
        );
    }

    #[test]
    fn updates_the_rows_between_two_keys() {
        let range = |after, through| KeyRange {
            key: "id",
            after,
            through,
        };
        let sql = |range| update(Dialect::MySql, "users", &SETS[..1], Some(range));
        assert_eq!(
            sql(range(None, Some(100))),
            "UPDATE `users` SET `email` = 'a' WHERE `id` <= 100"
        );
        assert_eq!(
            sql(range(Some(100), Some(200))),
            "UPDATE `users` SET `email` = 'a' WHERE `id` > 100 AND `id` <= 200"
        );
        assert_eq!(
            sql(range(Some(200), None)),
            "UPDATE `users` SET `email` = 'a' WHERE `id` > 200"
        );
        assert_eq!(sql(range(None, None)), "UPDATE `users` SET `email` = 'a'");
    }

    #[test]
    fn finds_where_the_next_slice_ends_without_an_offset() {
        assert_eq!(
            slice_end_query(Dialect::MySql, "users", "id", None, 5000),
            "SELECT MAX(`id`), COUNT(*) FROM (SELECT `id` FROM `users` ORDER BY `id` LIMIT 5000) AS `slice`"
        );
        assert_eq!(
            slice_end_query(Dialect::Postgres, "users", "id", Some(-7), 5000),
            "SELECT MAX(\"id\"), COUNT(*) FROM (SELECT \"id\" FROM \"users\" WHERE \"id\" > -7 ORDER BY \"id\" \
             LIMIT 5000) AS \"slice\""
        );
    }

    #[test]
    fn remembers_the_tables_it_finished() {
        assert_eq!(
            create_done_table(Dialect::MySql),
            "CREATE TABLE IF NOT EXISTS `_tapas_sanitized` (`table_name` VARCHAR(255) NOT NULL PRIMARY KEY)"
        );
        assert_eq!(
            create_done_table(Dialect::Postgres),
            "CREATE TABLE IF NOT EXISTS \"_tapas_sanitized\" (\"table_name\" text PRIMARY KEY)"
        );
        assert_eq!(
            done_tables_query(Dialect::MySql),
            "SELECT `table_name` FROM `_tapas_sanitized`"
        );
        assert_eq!(
            note_done(Dialect::MySql, "it's"),
            "INSERT INTO `_tapas_sanitized` (`table_name`) VALUES ('it\\'s')"
        );
        assert_eq!(
            note_done(Dialect::Postgres, "it's"),
            "INSERT INTO \"_tapas_sanitized\" (\"table_name\") VALUES ('it''s')"
        );
    }

    #[test]
    fn starts_transactions_and_sets_the_secret() {
        assert_eq!(begin(Dialect::MySql), "START TRANSACTION");
        assert_eq!(begin(Dialect::Postgres), "BEGIN");
        assert_eq!(
            set_secret(Dialect::MySql, "p'w"),
            "SET @tapas_secret = 'p\\'w'"
        );
        assert_eq!(
            set_secret(Dialect::Postgres, "p'w"),
            "SELECT set_config('tapas.secret', 'p''w', false)"
        );
    }
}
