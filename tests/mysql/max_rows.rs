//! The `max_rows` cap stops a run that writes too much, and leaves nothing that looks like a
//! good sample.

use std::path::Path;
use std::{env, fs, process};

use anyhow::Result;
use mysql_async::prelude::Queryable;
use tapas::output::Transaction;
use tapas::{Config, Options, Output, Plan};

use super::support::{connect, scalar, url};

const SCHEMA: &str = "
CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(100));
CREATE TABLE orders (id BIGINT PRIMARY KEY, user_id BIGINT NOT NULL);
";

// Seven rows in all: four orders, which come first, and the three users they point at.
const SEED: &str = "
INSERT INTO users VALUES (1, 'ana'), (2, 'bo'), (3, 'cy');
INSERT INTO orders VALUES (10, 1), (20, 2), (30, 3), (31, 3);
";

const SAMPLERS: &str = "
samplers:
  - table: orders
    limit: all
    deps:
      user_id: users.id
";

/// Creates the source and target databases called `tapas_{name}_source` and `_target`, with the
/// source seeded.
async fn databases(base: &str, name: &str) -> Result<mysql_async::Conn> {
    let mut connection = connect(base).await?;
    for (database, seed) in [("source", SEED), ("target", "")] {
        connection
            .query_drop(format!(
                "DROP DATABASE IF EXISTS tapas_{name}_{database}; \
                 CREATE DATABASE tapas_{name}_{database}; USE tapas_{name}_{database}; \
                 {SCHEMA} {seed}"
            ))
            .await?;
    }
    Ok(connection)
}

fn options(max_rows: Option<u64>) -> Options {
    Options {
        max_rows,
        ..Options::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stops_a_file_run_over_the_cap_and_keeps_no_file() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let name = "max_rows_file";
    let mut connection = databases(&base, name).await?;
    let source = format!("{base}/tapas_{name}_source");
    let file = env::temp_dir().join(format!("tapas-{name}-{}.sql", process::id()));
    let partial = format!("{}.partial", file.display());
    let plan = Plan::try_new(SAMPLERS.parse::<Config>()?, None)?;

    let error = tapas::command::run(
        plan.clone(),
        &source,
        2,
        &Output::File(file.clone()),
        options(Some(5)),
    )
    .await
    .expect_err("seven rows are over a cap of five");
    assert_eq!(
        format!("{error:#}"),
        "pulled in by orders.user_id: stopped after writing 7 rows, over --max-rows 5; \
         orders has the most rows (4)"
    );
    assert!(!file.exists(), "a failed run leaves no sample");
    assert!(!Path::new(&partial).exists(), "and no partial file");

    let rows = tapas::command::run(
        plan,
        &source,
        2,
        &Output::File(file.clone()),
        options(Some(7)),
    )
    .await?;
    assert_eq!(rows.values().sum::<u64>(), 7, "exactly the cap is allowed");
    fs::remove_file(&file)?;

    connection
        .query_drop(format!(
            "DROP DATABASE tapas_{name}_source; DROP DATABASE tapas_{name}_target"
        ))
        .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn rolls_back_a_one_transaction_target_run_over_the_cap() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let name = "max_rows_target";
    let mut connection = databases(&base, name).await?;
    let plan = Plan::try_new(SAMPLERS.parse::<Config>()?, None)?;

    let error = tapas::command::run(
        plan,
        &format!("{base}/tapas_{name}_source"),
        2,
        &Output::Database(format!("{base}/tapas_{name}_target")),
        Options {
            transaction: Transaction::Run,
            ..options(Some(5))
        },
    )
    .await
    .expect_err("seven rows are over a cap of five");
    assert!(
        format!("{error:#}").contains("over --max-rows 5"),
        "{error:#}"
    );
    for table in ["orders", "users"] {
        let found = scalar(
            &mut connection,
            &format!("SELECT COUNT(*) FROM tapas_{name}_target.{table}"),
        )
        .await?;
        assert_eq!(found, 0, "{table} is rolled back");
    }

    connection
        .query_drop(format!(
            "DROP DATABASE tapas_{name}_source; DROP DATABASE tapas_{name}_target"
        ))
        .await?;
    Ok(())
}
