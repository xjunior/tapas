//! The `--validate` lint: what it reads from the source, and the warnings it gives.

use anyhow::Result;
use mysql_async::prelude::Queryable;
use tapas::source::Source;
use tapas::sql::Dialect;

use super::support::{connect, recreate, url};

const SCHEMA: &str = "
CREATE TABLE users (id BIGINT PRIMARY KEY, email VARCHAR(80), name VARCHAR(40));
CREATE TABLE events (id BIGINT PRIMARY KEY, user_id BIGINT NOT NULL);
CREATE VIEW user_emails AS SELECT id, email FROM users;
INSERT INTO users VALUES (1, 'a@example.com', 'ana'), (2, 'b@example.com', 'bo');
INSERT INTO events VALUES (1, 1), (2, 1), (3, 2);
ANALYZE TABLE users, events;
";

/// Splits `base`, a URL with a user, into the scheme and host part around the credentials.
fn as_user(base: &str, user: &str, database: &str) -> String {
    let (_, host) = base.split_once('@').expect("the test URL has a user");
    format!("mysql://{user}:pw@{host}/{database}")
}

#[tokio::test]
async fn reads_tables_columns_and_estimates_from_the_catalogs_alone() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let database = "tapas_lint_schema";
    let mut admin = connect(&base).await?;
    recreate(&mut admin, database).await?;
    admin
        .query_drop(format!("USE {database}; {SCHEMA}"))
        .await?;
    // A user that can see the tables but never read a row: any query of rows would fail.
    admin
        .query_drop(
            "DROP USER IF EXISTS 'tapas_lint'@'%'; CREATE USER 'tapas_lint'@'%' IDENTIFIED BY 'pw'",
        )
        .await?;
    admin
        .query_drop(format!("GRANT INSERT ON {database}.* TO 'tapas_lint'@'%'"))
        .await?;

    let source = Source::try_new(Dialect::MySql, &as_user(&base, "tapas_lint", database), 1)?;
    let schema = source.schema().await;
    let rows_denied = {
        let mut reader = connect(&as_user(&base, "tapas_lint", database)).await?;
        reader
            .query_drop("SELECT id FROM users")
            .await
            .expect_err("the user has no SELECT, so a lint that read rows would fail")
            .to_string()
    };
    source.disconnect().await;
    admin.query_drop("DROP USER 'tapas_lint'@'%'").await?;
    admin
        .query_drop(format!("DROP DATABASE {database}"))
        .await?;
    let schema = schema?;

    assert!(
        rows_denied.contains("SELECT command denied"),
        "{rows_denied}"
    );
    let names: Vec<&str> = schema.tables.keys().map(String::as_str).collect();
    assert_eq!(names, ["events", "users"], "a view isn't a table");
    assert_eq!(schema.tables["users"].columns, ["id", "email", "name"]);
    assert_eq!(schema.tables["events"].estimated_rows, Some(3));
    Ok(())
}
