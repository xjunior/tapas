//! Makes a target database's tables ready for the sample: creates, replaces or empties them.

use anyhow::{Result, anyhow};
use tokio::sync::mpsc;

use crate::output::{Checkpoint, Create, Message, Statement};
use crate::source::Source;
use crate::sql::{self, Dialect};

/// Where the statements that make the tables ready go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    /// A live target database, which runs them and then commits.
    Database,
    /// A SQL file, which gets them as text between its header and the first INSERT.
    File,
}

/// The line that opens the statements in a SQL file, since loading the file runs them.
const FILE_NOTE: &str =
    "-- tapas: these statements drop, create or empty tables when this file is loaded.\n";

/// Returns the statements that make `tables` ready, in the order to run them. `definitions` holds
/// each table's `CREATE TABLE`, in the order of `tables`, and is only read when `create` asks for
/// tables to be made.
#[must_use]
pub fn statements(
    dialect: Dialect,
    tables: &[&str],
    create: Create,
    truncate: bool,
    definitions: &[String],
) -> Vec<String> {
    let mut statements = ready(dialect, tables, create, truncate, definitions);
    // MySQL commits as it runs any of these, which ends the transaction the run's rows belong in.
    if dialect == Dialect::MySql && !statements.is_empty() {
        statements.push("START TRANSACTION".to_string());
    }
    statements
}

/// Returns the statements of [`statements`] as the text of a SQL file: each ends in `;`, and a
/// note says that loading the file runs them. A file has no transaction to restart. Empty when
/// there is nothing to do.
#[must_use]
pub fn file_statements(
    dialect: Dialect,
    tables: &[&str],
    create: Create,
    truncate: bool,
    definitions: &[String],
) -> Vec<u8> {
    let statements = ready(dialect, tables, create, truncate, definitions);
    if statements.is_empty() {
        return Vec::new();
    }
    let mut text = String::from(FILE_NOTE);
    for statement in &statements {
        text.push_str(statement);
        text.push_str(";\n");
    }
    text.push('\n');
    text.into_bytes()
}

fn ready(
    dialect: Dialect,
    tables: &[&str],
    create: Create,
    truncate: bool,
    definitions: &[String],
) -> Vec<String> {
    let mut statements = Vec::new();
    match create {
        Create::Never => {}
        Create::Missing => statements.extend(definitions.iter().map(|d| sql::create_if_missing(d))),
        Create::Replace => {
            statements.push(sql::drop_tables(dialect, tables));
            statements.extend(definitions.iter().cloned());
        }
    }
    // A table made just now is empty.
    if truncate && create != Create::Replace {
        statements.extend(sql::truncate_tables(dialect, tables));
    }
    statements
}

/// Sends the output the statements that make `tables` ready. A database also gets a checkpoint,
/// so a target that commits per table keeps them. Reads each table's definition from `source`
/// when `create` asks for tables to be made. Sends nothing when there is nothing to do.
pub async fn prepare(
    source: &Source,
    tables: &[&str],
    create: Create,
    truncate: bool,
    destination: Destination,
    sender: &mpsc::Sender<Message>,
) -> Result<()> {
    let definitions = match create {
        Create::Never => Vec::new(),
        Create::Missing | Create::Replace => source.definitions(tables).await?,
    };
    let stopped = || anyhow!("the output stopped before its tables were ready");
    match destination {
        Destination::File => {
            let text = file_statements(source.dialect(), tables, create, truncate, &definitions);
            if text.is_empty() {
                return Ok(());
            }
            sender
                .send(Message::Statement(Statement::without_rows(text)))
                .await
                .map_err(|_| stopped())
        }
        Destination::Database => {
            let statements = statements(source.dialect(), tables, create, truncate, &definitions);
            if statements.is_empty() {
                return Ok(());
            }
            for statement in statements {
                sender
                    .send(Message::Statement(Statement::without_rows(
                        statement.into_bytes(),
                    )))
                    .await
                    .map_err(|_| stopped())?;
            }
            sender
                .send(Message::Checkpoint(Checkpoint::Prepared))
                .await
                .map_err(|_| stopped())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFINITIONS: [&str; 2] = [
        "CREATE TABLE `users` (id int)",
        "CREATE TABLE `orders` (id int)",
    ];

    fn definitions() -> Vec<String> {
        DEFINITIONS.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn does_nothing_by_default() {
        assert!(
            statements(
                Dialect::MySql,
                &["users", "orders"],
                Create::Never,
                false,
                &[]
            )
            .is_empty()
        );
    }

    #[test]
    fn truncates_every_table_and_goes_back_to_a_transaction_on_mysql() {
        assert_eq!(
            statements(
                Dialect::MySql,
                &["users", "orders"],
                Create::Never,
                true,
                &[]
            ),
            [
                "TRUNCATE TABLE `users`",
                "TRUNCATE TABLE `orders`",
                "START TRANSACTION"
            ]
        );
    }

    #[test]
    fn postgres_truncates_in_one_statement_and_needs_no_new_transaction() {
        assert_eq!(
            statements(
                Dialect::Postgres,
                &["users", "orders"],
                Create::Never,
                true,
                &[]
            ),
            [r#"TRUNCATE TABLE "users", "orders""#]
        );
    }

    #[test]
    fn a_file_gets_every_statement_ended_and_no_new_transaction() {
        let script = file_statements(
            Dialect::MySql,
            &["users", "orders"],
            Create::Replace,
            false,
            &definitions(),
        );
        assert_eq!(
            String::from_utf8(script).expect("the statements are UTF-8"),
            format!(
                "{FILE_NOTE}\
                 DROP TABLE IF EXISTS `users`, `orders`;\n\
                 CREATE TABLE `users` (id int);\n\
                 CREATE TABLE `orders` (id int);\n\n"
            )
        );
    }

    #[test]
    fn a_file_truncates_each_table_on_mysql_and_all_in_one_on_postgres() {
        let mysql = file_statements(Dialect::MySql, &["users"], Create::Never, true, &[]);
        assert_eq!(
            String::from_utf8(mysql).expect("the statements are UTF-8"),
            format!("{FILE_NOTE}TRUNCATE TABLE `users`;\n\n")
        );
        let postgres = file_statements(
            Dialect::Postgres,
            &["users", "orders"],
            Create::Never,
            true,
            &[],
        );
        assert_eq!(
            String::from_utf8(postgres).expect("the statements are UTF-8"),
            format!("{FILE_NOTE}TRUNCATE TABLE \"users\", \"orders\";\n\n")
        );
    }

    #[test]
    fn a_file_with_nothing_to_prepare_gets_nothing() {
        assert!(file_statements(Dialect::MySql, &["users"], Create::Never, false, &[]).is_empty());
    }

    #[test]
    fn creates_only_the_missing_tables() {
        assert_eq!(
            statements(
                Dialect::MySql,
                &["users", "orders"],
                Create::Missing,
                false,
                &definitions()
            ),
            [
                "CREATE TABLE IF NOT EXISTS `users` (id int)",
                "CREATE TABLE IF NOT EXISTS `orders` (id int)",
                "START TRANSACTION"
            ]
        );
    }

    #[test]
    fn creates_the_missing_tables_and_then_empties_all_of_them() {
        assert_eq!(
            statements(
                Dialect::Postgres,
                &["users", "orders"],
                Create::Missing,
                true,
                &definitions()
            ),
            [
                "CREATE TABLE IF NOT EXISTS `users` (id int)",
                "CREATE TABLE IF NOT EXISTS `orders` (id int)",
                r#"TRUNCATE TABLE "users", "orders""#
            ]
        );
    }

    #[test]
    fn replaces_every_table_and_does_not_truncate_what_it_just_made() {
        assert_eq!(
            statements(
                Dialect::Postgres,
                &["users", "orders"],
                Create::Replace,
                true,
                &definitions()
            ),
            [
                r#"DROP TABLE IF EXISTS "users", "orders""#,
                "CREATE TABLE `users` (id int)",
                "CREATE TABLE `orders` (id int)"
            ]
        );
    }
}
