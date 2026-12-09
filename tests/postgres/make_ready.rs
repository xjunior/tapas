//! `--truncate`, `--create` and `--force-create` make a Postgres target's tables ready before the
//! rows go in.

use std::{env, fs, process};

use anyhow::{Context, Result};
use tapas::output::{Conflict, Create, Transaction};
use tapas::{Config, Options, Output, Plan};

use super::support::{connect, rows, scalar, url};

const SCHEMA: &str = "
CREATE TABLE users (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  name varchar(100) NOT NULL DEFAULT 'nobody'
);
CREATE TABLE orders (
  id serial PRIMARY KEY,
  user_id bigint NOT NULL REFERENCES users (id),
  total numeric(10, 2)
);
";

const SEED: &str = "
INSERT INTO users (id, name) OVERRIDING SYSTEM VALUE VALUES (1, 'ana'), (2, 'bo');
INSERT INTO orders (id, user_id, total) VALUES (10, 1, 5.5), (20, 2, 6.5);
";

const SAMPLERS: &str = "
samplers:
  - table: users
    limit: all
  - table: orders
    of:
      user_id: users.id
";

/// Creates the source, with `SCHEMA` and `SEED`, and the target, with `target_schema`. Returns an
/// admin client and a client of the target.
async fn databases(
    base: &str,
    names: [&str; 2],
    target_schema: &str,
) -> Result<(tokio_postgres::Client, tokio_postgres::Client)> {
    let admin = connect(&format!("{base}/postgres")).await?;
    for name in names {
        admin
            .batch_execute(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
            .await?;
        admin
            .batch_execute(&format!("CREATE DATABASE {name}"))
            .await?;
    }
    connect(&format!("{base}/{}", names[0]))
        .await?
        .batch_execute(&format!("{SCHEMA} {SEED}"))
        .await?;
    let target = connect(&format!("{base}/{}", names[1])).await?;
    target.batch_execute(target_schema).await?;
    Ok((admin, target))
}

async fn run(base: &str, names: [&str; 2], options: Options) -> Result<()> {
    let config: Config = SAMPLERS.parse()?;
    tapas::command::run(
        Plan::try_new(config, None)?,
        &format!("{base}/{}", names[0]),
        2,
        &Output::Database(format!("{base}/{}", names[1])),
        options,
    )
    .await?;
    Ok(())
}

async fn count(target: &tokio_postgres::Client, table: &str) -> Result<String> {
    scalar(target, &format!("SELECT count(*) FROM {table}")).await
}

async fn finish(admin: tokio_postgres::Client, names: [&str; 2]) -> Result<()> {
    for name in names {
        admin
            .batch_execute(&format!("DROP DATABASE {name} WITH (FORCE)"))
            .await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn truncate_empties_the_tables_first_even_with_foreign_keys() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let names = ["tapas_pg_prep_trunc_source", "tapas_pg_prep_trunc_target"];
    let (admin, target) = databases(&base, names, SCHEMA).await?;
    target
        .batch_execute(
            "INSERT INTO users (id, name) OVERRIDING SYSTEM VALUE VALUES (1, 'stale'), (99, 'old');
             INSERT INTO orders (id, user_id) VALUES (98, 99);",
        )
        .await?;

    let options = Options {
        truncate: true,
        ..Options::default()
    };
    run(&base, names, options).await?;

    assert_eq!(count(&target, "users").await?, "2", "no user 99");
    assert_eq!(count(&target, "orders").await?, "2", "no order 98");
    assert_eq!(
        scalar(&target, "SELECT name FROM users WHERE id = 1").await?,
        "ana"
    );
    finish(admin, names).await
}

#[tokio::test(flavor = "multi_thread")]
async fn create_builds_the_missing_tables_with_identities_and_a_key() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let names = ["tapas_pg_prep_create_source", "tapas_pg_prep_create_target"];
    let (admin, target) = databases(&base, names, "").await?;

    let options = Options {
        create: Create::Missing,
        ..Options::default()
    };
    run(&base, names, options).await?;
    // A second run finds the tables and carries on.
    run(&base, names, options).await?;

    assert_eq!(count(&target, "users").await?, "2");
    assert_eq!(count(&target, "orders").await?, "2");
    let columns = rows(
        &target,
        "SELECT column_name, data_type, is_nullable, is_identity FROM information_schema.columns \
         WHERE table_name = 'users' ORDER BY ordinal_position",
    )
    .await?;
    let shown: Vec<Vec<&str>> = columns
        .iter()
        .map(|row| {
            row.iter()
                .map(|value| value.as_deref().unwrap_or(""))
                .collect()
        })
        .collect();
    assert_eq!(
        shown,
        [
            vec!["id", "bigint", "NO", "YES"],
            vec!["name", "character varying", "NO", "NO"]
        ]
    );
    let key = scalar(
        &target,
        "SELECT count(*) FROM pg_constraint WHERE conrelid = 'orders'::regclass AND contype = 'p'",
    )
    .await?;
    assert_eq!(key, "1", "orders has its primary key");
    // The sequences moved past the copied rows, so the database can number a new one itself.
    target
        .batch_execute("INSERT INTO orders (user_id, total) VALUES (1, 1)")
        .await?;
    assert_eq!(count(&target, "orders").await?, "3");
    finish(admin, names).await
}

#[tokio::test(flavor = "multi_thread")]
async fn force_create_replaces_the_tables_and_leaves_the_others_alone() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let names = ["tapas_pg_prep_force_source", "tapas_pg_prep_force_target"];
    let (admin, target) = databases(
        &base,
        names,
        "CREATE TABLE users (id bigint PRIMARY KEY, nickname text);
         INSERT INTO users VALUES (99, 'old');
         CREATE TABLE orders (id serial PRIMARY KEY, user_id bigint NOT NULL REFERENCES users (id));
         CREATE TABLE unrelated (id int);
         INSERT INTO unrelated VALUES (1);",
    )
    .await?;

    let options = Options {
        create: Create::Replace,
        ..Options::default()
    };
    run(&base, names, options).await?;

    let columns = scalar(
        &target,
        "SELECT string_agg(column_name, ',' ORDER BY ordinal_position) \
         FROM information_schema.columns WHERE table_name = 'users'",
    )
    .await?;
    assert_eq!(columns, "id,name", "users has the source's shape");
    assert_eq!(count(&target, "users").await?, "2", "the stale row is gone");
    assert_eq!(count(&target, "orders").await?, "2");
    assert_eq!(count(&target, "unrelated").await?, "1", "not in the plan");
    finish(admin, names).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_in_one_transaction_puts_the_old_tables_back() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let names = ["tapas_pg_prep_undo_source", "tapas_pg_prep_undo_target"];
    let (admin, target) = databases(&base, names, SCHEMA).await?;
    target
        .batch_execute("INSERT INTO users (name) VALUES ('keep me')")
        .await?;

    // Postgres runs DDL in the transaction, so the failed run undoes the drop too.
    let options = Options {
        create: Create::Replace,
        transaction: Transaction::Run,
        max_rows: Some(3),
        ..Options::default()
    };
    run(&base, names, options)
        .await
        .expect_err("the cap stops the run");

    assert_eq!(scalar(&target, "SELECT name FROM users").await?, "keep me");
    finish(admin, names).await
}

/// Samples the source into a SQL file, and returns what the file holds.
async fn file(base: &str, names: [&str; 2], options: Options) -> Result<String> {
    let config: Config = SAMPLERS.parse()?;
    let output = env::temp_dir().join(format!("tapas-{}-{}.sql", names[0], process::id()));
    tapas::command::run(
        Plan::try_new(config, None)?,
        &format!("{base}/{}", names[0]),
        2,
        &Output::File(output.clone()),
        // Plain INSERTs, as `tapas run` writes a file without --on-conflict.
        Options {
            on_conflict: Conflict::Fail,
            ..options
        },
    )
    .await?;
    let sql = fs::read_to_string(&output)?;
    fs::remove_file(&output)?;
    Ok(sql)
}

async fn load(target: &tokio_postgres::Client, sql: &str) -> Result<()> {
    target
        .batch_execute(sql)
        .await
        .context("loading the SQL file")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_with_truncate_loads_into_empty_tables_and_into_ones_with_stale_rows() -> Result<()>
{
    let Some(base) = url() else {
        return Ok(());
    };
    let names = ["tapas_pg_pfile_trunc_source", "tapas_pg_pfile_trunc_target"];
    let (admin, target) = databases(&base, names, SCHEMA).await?;
    let options = Options {
        truncate: true,
        ..Options::default()
    };
    let sql = file(&base, names, options).await?;
    assert!(
        sql.contains(r#"TRUNCATE TABLE "orders", "users";"#),
        "{sql}"
    );

    load(&target, &sql).await?;
    assert_eq!(count(&target, "users").await?, "2");
    assert_eq!(count(&target, "orders").await?, "2");

    // Stale rows, among them one that clashes with the sample.
    target
        .batch_execute(
            "INSERT INTO users (id, name) OVERRIDING SYSTEM VALUE VALUES (99, 'old');
             INSERT INTO orders (id, user_id) VALUES (98, 99);",
        )
        .await?;
    load(&target, &sql).await?;
    assert_eq!(count(&target, "users").await?, "2", "no user 99");
    assert_eq!(count(&target, "orders").await?, "2", "no order 98");
    finish(admin, names).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_with_create_makes_the_missing_tables_and_keeps_the_existing_ones() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let names = [
        "tapas_pg_pfile_create_source",
        "tapas_pg_pfile_create_target",
    ];
    let options = Options {
        create: Create::Missing,
        ..Options::default()
    };

    // An empty database: both tables are made, with their identities and keys.
    let (admin, target) = databases(&base, names, "").await?;
    let sql = file(&base, names, options).await?;
    assert!(
        sql.contains("CREATE TABLE IF NOT EXISTS \"users\""),
        "{sql}"
    );
    load(&target, &sql).await?;
    assert_eq!(count(&target, "users").await?, "2");
    assert_eq!(count(&target, "orders").await?, "2");
    target
        .batch_execute("INSERT INTO orders (user_id, total) VALUES (1, 1)")
        .await
        .context("the sequence moved past the copied rows")?;

    // A database with users and a row the sample lacks, and no orders: users keeps its row.
    let (_, target) = databases(
        &base,
        names,
        "CREATE TABLE users (id bigint PRIMARY KEY, name varchar(100) NOT NULL);
         INSERT INTO users VALUES (99, 'old');",
    )
    .await?;
    load(&target, &sql).await?;
    assert_eq!(count(&target, "users").await?, "3");
    assert_eq!(count(&target, "orders").await?, "2");

    // Without --truncate the file ends in plain INSERTs, so rows the target holds clash.
    let error = load(&target, &sql)
        .await
        .expect_err("the rows are loaded twice");
    assert!(
        format!("{error:#}").contains("duplicate key"),
        "unexpected error: {error:#}"
    );
    finish(admin, names).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_with_force_create_replaces_the_tables_and_leaves_the_others_alone() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let names = ["tapas_pg_pfile_force_source", "tapas_pg_pfile_force_target"];
    let options = Options {
        create: Create::Replace,
        ..Options::default()
    };

    // An empty database: nothing to drop, both tables are made.
    let (admin, target) = databases(&base, names, "").await?;
    let sql = file(&base, names, options).await?;
    assert!(
        sql.contains(r#"DROP TABLE IF EXISTS "orders", "users";"#),
        "{sql}"
    );
    load(&target, &sql).await?;
    assert_eq!(count(&target, "users").await?, "2");

    // A users table of another shape with stale rows, and a table the plan lacks.
    let (_, target) = databases(
        &base,
        names,
        "CREATE TABLE users (id bigint PRIMARY KEY, nickname text);
         INSERT INTO users VALUES (1, 'clash'), (99, 'old');
         CREATE TABLE orders (id serial PRIMARY KEY, user_id bigint NOT NULL REFERENCES users (id));
         CREATE TABLE unrelated (id int);
         INSERT INTO unrelated VALUES (1);",
    )
    .await?;
    load(&target, &sql).await?;
    let columns = scalar(
        &target,
        "SELECT string_agg(column_name, ',' ORDER BY ordinal_position) \
         FROM information_schema.columns WHERE table_name = 'users'",
    )
    .await?;
    assert_eq!(columns, "id,name", "users has the source's shape");
    assert_eq!(count(&target, "users").await?, "2");
    assert_eq!(count(&target, "orders").await?, "2");
    assert_eq!(count(&target, "unrelated").await?, "1");
    finish(admin, names).await
}
