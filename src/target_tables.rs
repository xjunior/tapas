//! Makes a target database's tables ready for the sample: creates, replaces or empties them.

use anyhow::{Result, anyhow};
use tokio::sync::mpsc;

use crate::output::{Create, Message};
use crate::source::Source;
use crate::sql::{self, Dialect};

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
    // MySQL commits as it runs any of these, which ends the transaction the run's rows belong in.
    if dialect == Dialect::MySql && !statements.is_empty() {
        statements.push("START TRANSACTION".to_string());
    }
    statements
}

/// Sends the target the statements that make `tables` ready, and then a checkpoint, so a target
/// that commits per table keeps them. Reads each table's definition from `source` when `create`
/// asks for tables to be made. Sends nothing when there is nothing to do.
pub async fn prepare(
    source: &Source,
    tables: &[&str],
    create: Create,
    truncate: bool,
    sender: &mpsc::Sender<Message>,
) -> Result<()> {
    let definitions = match create {
        Create::Never => Vec::new(),
        Create::Missing | Create::Replace => source.definitions(tables).await?,
    };
    let statements = statements(source.dialect(), tables, create, truncate, &definitions);
    if statements.is_empty() {
        return Ok(());
    }
    for statement in statements {
        sender
            .send(Message::Statement(statement.into_bytes()))
            .await
            .map_err(|_| anyhow!("the target stopped before its tables were ready"))?;
    }
    sender
        .send(Message::Checkpoint)
        .await
        .map_err(|_| anyhow!("the target stopped before its tables were ready"))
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
