//! The `--validate` lint on Postgres: what it reads from the source.

use anyhow::Result;
use tapas::source::Source;
use tapas::sql::Dialect;

use super::{connect, url};

const SCHEMA: &str = "
CREATE TABLE users (id bigint PRIMARY KEY, email text, \"displayName\" text);
CREATE TABLE events (id bigint PRIMARY KEY, user_id bigint NOT NULL);
CREATE TABLE fresh (id bigint);
CREATE TABLE logs (logged_on date NOT NULL, line text) PARTITION BY RANGE (logged_on);
CREATE TABLE logs_2024 PARTITION OF logs FOR VALUES FROM ('2024-01-01') TO ('2025-01-01');
CREATE VIEW user_emails AS SELECT id, email FROM users;
ALTER TABLE users DROP COLUMN \"displayName\";
INSERT INTO users VALUES (1, 'a@example.com'), (2, 'b@example.com');
INSERT INTO events VALUES (1, 1), (2, 1), (3, 2);
ANALYZE users, events;
";

#[tokio::test]
async fn reads_tables_columns_and_estimates_from_the_catalogs_alone() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let database = "tapas_lint_schema";
    let admin = connect(&format!("{base}/postgres")).await?;
    admin
        .batch_execute(&format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)"))
        .await?;
    admin
        .batch_execute(&format!("CREATE DATABASE {database}"))
        .await?;
    connect(&format!("{base}/{database}"))
        .await?
        .batch_execute(SCHEMA)
        .await?;
    // A role that can see the tables but never read a row: any query of rows would fail.
    admin
        .batch_execute("DROP ROLE IF EXISTS tapas_lint; CREATE ROLE tapas_lint LOGIN PASSWORD 'pw'")
        .await?;
    let (_, host) = base.split_once('@').expect("the test URL has a user");
    let as_role = format!("postgres://tapas_lint:pw@{host}/{database}");

    let source = Source::try_new(Dialect::Postgres, &as_role, 1)?;
    let schema = source.schema().await;
    let rows_denied = connect(&as_role)
        .await?
        .simple_query("SELECT id FROM users")
        .await
        .expect_err("the role has no SELECT, so a lint that read rows would fail");
    // Its `Display` is only "db error"; the reason is in its `Debug`.
    let rows_denied = format!("{rows_denied:?}");
    source.disconnect().await;
    // One statement per call: Postgres won't drop a database inside the implicit transaction of
    // several.
    admin
        .batch_execute(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .await?;
    admin.batch_execute("DROP ROLE tapas_lint").await?;
    let schema = schema?;

    assert!(rows_denied.contains("permission denied"), "{rows_denied}");
    let names: Vec<&str> = schema.tables.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        ["events", "fresh", "logs", "users"],
        "no view, and no partition"
    );
    assert_eq!(
        schema.tables["users"].columns,
        ["id", "email"],
        "a dropped column is gone"
    );
    assert_eq!(schema.tables["events"].estimated_rows, Some(3));
    assert_eq!(
        schema.tables["fresh"].estimated_rows, None,
        "never analyzed"
    );
    assert_eq!(
        schema.tables["logs"].estimated_rows, None,
        "a partitioned table has none"
    );
    Ok(())
}
