//! `--truncate`, `--create` and `--force-create` make the target's tables ready before the rows
//! go in.

use std::collections::BTreeMap;

use anyhow::Result;
use mysql_async::Conn;
use mysql_async::prelude::Queryable;
use tapas::output::{Create, Transaction};
use tapas::{Config, Options, Output, Plan};

use super::support::{connect, recreate, scalar, url};

const SCHEMA: &str = r#"
CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(100) NOT NULL);
CREATE TABLE orders (
  id BIGINT PRIMARY KEY,
  user_id BIGINT NOT NULL,
  total INT NOT NULL DEFAULT 0,
  CONSTRAINT orders_user_fk FOREIGN KEY (user_id) REFERENCES users (id)
);
"#;

const SEED: &str = r#"
INSERT INTO users VALUES (1, 'ana'), (2, 'bo');
INSERT INTO orders VALUES (10, 1, 5), (20, 2, 6);
"#;

const SAMPLERS: &str = r#"
samplers:
  - table: users
    limit: all
  - table: orders
    of:
      user_id: users.id
"#;

/// A source with `SCHEMA` and `SEED`, and a target with `target_schema`, called
/// `tapas_{name}_source` and `_target`.
async fn databases(base: &str, name: &str, target_schema: &str) -> Result<Conn> {
    let mut connection = connect(base).await?;
    for side in ["source", "target"] {
        recreate(&mut connection, &format!("tapas_{name}_{side}")).await?;
    }
    connection
        .query_drop(format!("USE tapas_{name}_source; {SCHEMA} {SEED}"))
        .await?;
    connection
        .query_drop(format!("USE tapas_{name}_target; {target_schema}"))
        .await?;
    Ok(connection)
}

async fn run(base: &str, name: &str, options: Options) -> Result<BTreeMap<String, u64>> {
    let config: Config = SAMPLERS.parse()?;
    tapas::run(
        Plan::try_new(config, None)?,
        &format!("{base}/tapas_{name}_source"),
        2,
        &Output::Database(format!("{base}/tapas_{name}_target")),
        options,
    )
    .await
}

async fn count(connection: &mut Conn, name: &str, table: &str) -> Result<u64> {
    scalar(
        connection,
        &format!("SELECT COUNT(*) FROM tapas_{name}_target.{table}"),
    )
    .await
}

async fn finish(mut connection: Conn, name: &str) -> Result<()> {
    connection
        .query_drop(format!(
            "DROP DATABASE tapas_{name}_source; DROP DATABASE tapas_{name}_target"
        ))
        .await?;
    connection.disconnect().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn truncate_empties_the_tables_first_even_with_foreign_keys() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let name = "prep_truncate";
    let mut connection = databases(&base, name, SCHEMA).await?;
    connection
        .query_drop(format!(
            "USE tapas_{name}_target; \
             INSERT INTO users VALUES (1, 'stale'), (99, 'old'); INSERT INTO orders VALUES (98, 99, 1)"
        ))
        .await?;

    let options = Options {
        truncate: true,
        ..Options::default()
    };
    run(&base, name, options).await?;

    assert_eq!(
        count(&mut connection, name, "users").await?,
        2,
        "no user 99"
    );
    assert_eq!(
        count(&mut connection, name, "orders").await?,
        2,
        "no order 98"
    );
    let user: Option<String> = connection
        .query_first(format!(
            "SELECT name FROM tapas_{name}_target.users WHERE id = 1"
        ))
        .await?;
    assert_eq!(
        user.as_deref(),
        Some("ana"),
        "the sampled row replaced the stale one"
    );
    finish(connection, name).await
}

#[tokio::test(flavor = "multi_thread")]
async fn without_truncate_the_targets_rows_stay() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let name = "prep_no_truncate";
    let mut connection = databases(&base, name, SCHEMA).await?;
    connection
        .query_drop(format!(
            "INSERT INTO tapas_{name}_target.users VALUES (99, 'old')"
        ))
        .await?;

    run(&base, name, Options::default()).await?;

    assert_eq!(count(&mut connection, name, "users").await?, 3);
    finish(connection, name).await
}

#[tokio::test(flavor = "multi_thread")]
async fn create_makes_the_missing_tables_and_keeps_the_existing_ones() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let name = "prep_create";
    // The target has users, with a row the sample doesn't hold, but no orders.
    let mut connection = databases(
        &base,
        name,
        "CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(100) NOT NULL);",
    )
    .await?;
    connection
        .query_drop(format!(
            "INSERT INTO tapas_{name}_target.users VALUES (99, 'old')"
        ))
        .await?;

    let options = Options {
        create: Create::Missing,
        ..Options::default()
    };
    run(&base, name, options).await?;
    // A second run finds both tables and carries on.
    run(&base, name, options).await?;

    assert_eq!(
        count(&mut connection, name, "users").await?,
        3,
        "users kept its row"
    );
    assert_eq!(count(&mut connection, name, "orders").await?, 2);
    let keys: Vec<String> = connection
        .query(format!(
            "SELECT CONSTRAINT_NAME FROM information_schema.TABLE_CONSTRAINTS \
             WHERE TABLE_SCHEMA = 'tapas_{name}_target' AND TABLE_NAME = 'orders' \
             AND CONSTRAINT_TYPE = 'FOREIGN KEY'"
        ))
        .await?;
    assert_eq!(
        keys,
        ["orders_user_fk"],
        "the table came with its foreign key"
    );
    finish(connection, name).await
}

#[tokio::test(flavor = "multi_thread")]
async fn force_create_replaces_the_tables_and_leaves_the_others_alone() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let name = "prep_force";
    // The target's users has another shape and a stale row, and there is a table the plan lacks.
    let mut connection = databases(
        &base,
        name,
        "CREATE TABLE users (id BIGINT PRIMARY KEY, nickname TEXT);
         INSERT INTO users VALUES (99, 'old');
         CREATE TABLE unrelated (id INT);
         INSERT INTO unrelated VALUES (1);",
    )
    .await?;

    let options = Options {
        create: Create::Replace,
        ..Options::default()
    };
    run(&base, name, options).await?;

    let columns: Vec<String> = connection
        .query(format!(
            "SELECT COLUMN_NAME FROM information_schema.COLUMNS \
             WHERE TABLE_SCHEMA = 'tapas_{name}_target' AND TABLE_NAME = 'users' \
             ORDER BY ORDINAL_POSITION"
        ))
        .await?;
    assert_eq!(columns, ["id", "name"], "users has the source's shape");
    assert_eq!(
        count(&mut connection, name, "users").await?,
        2,
        "the stale row is gone"
    );
    assert_eq!(count(&mut connection, name, "orders").await?, 2);
    assert_eq!(
        count(&mut connection, name, "unrelated").await?,
        1,
        "not in the plan"
    );
    finish(connection, name).await
}

#[tokio::test(flavor = "multi_thread")]
async fn create_and_truncate_together_make_what_is_missing_and_empty_the_rest() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let name = "prep_both";
    let mut connection = databases(
        &base,
        name,
        "CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(100) NOT NULL);
         INSERT INTO users VALUES (99, 'old');",
    )
    .await?;

    let options = Options {
        create: Create::Missing,
        truncate: true,
        ..Options::default()
    };
    run(&base, name, options).await?;

    assert_eq!(count(&mut connection, name, "users").await?, 2);
    assert_eq!(count(&mut connection, name, "orders").await?, 2);
    finish(connection, name).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_in_one_transaction_leaves_the_new_tables_empty() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let name = "prep_rollback";
    let mut connection = databases(&base, name, "").await?;

    // MySQL commits a CREATE TABLE as it runs, so the tables stay. The rows the run wrote after
    // them must still roll back with the run.
    let options = Options {
        create: Create::Missing,
        transaction: Transaction::Run,
        max_rows: Some(3),
        ..Options::default()
    };
    let error = run(&base, name, options)
        .await
        .expect_err("the cap stops the run");
    assert!(
        format!("{error:#}").contains("--max-rows"),
        "unexpected error: {error:#}"
    );

    assert_eq!(count(&mut connection, name, "users").await?, 0);
    assert_eq!(count(&mut connection, name, "orders").await?, 0);
    finish(connection, name).await
}
