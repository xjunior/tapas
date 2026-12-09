//! A sample of the seeded database, written to a SQL file and loaded into Postgres.

use std::{env, fs, process};

use anyhow::{Context, Result};
use tapas::{Config, Options, Output, Plan, Since};

use super::support::{
    SAMPLERS, assert_copied, assert_references_hold, connect, create_databases, drop_databases,
    scalar, url,
};

#[tokio::test(flavor = "multi_thread")]
async fn extracts_a_sample_into_a_sql_file_that_loads_into_postgres() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let databases = ["tapas_pg_file_source", "tapas_pg_file_target"];
    let admin = create_databases(&base, databases).await?;

    let output = env::temp_dir().join(format!("tapas-pg-test-{}.sql", process::id()));
    let config: Config = SAMPLERS.parse()?;
    let since: Since = "2 weeks".parse().map_err(anyhow::Error::msg)?;
    let rows_written = tapas::command::run(
        Plan::try_new(config, Some(since))?,
        &format!("{base}/{}", databases[0]),
        4,
        &Output::File(output.clone()),
        // Small chunks and batches so chunking and batching are exercised.
        Options {
            chunk_size: 7,
            batch_rows: 13,
            ..Options::default()
        },
    )
    .await?;
    assert_eq!(rows_written["countries"], 5);
    assert_eq!(
        rows_written["users"], 30,
        "10 users and two levels of managers"
    );
    // Users 91-100, 191-194 and 300 placed their orders 14 days ago or less.
    assert_eq!(rows_written["orders"], 45);

    let sample = fs::read_to_string(&output)?;
    fs::remove_file(&output)?;
    let source = connect(&format!("{base}/{}", databases[0])).await?;
    let target = connect(&format!("{base}/{}", databases[1])).await?;
    target
        .batch_execute(&sample)
        .await
        .context("loading the SQL file")?;

    for table in ["countries", "users", "orders"] {
        assert_copied(&source, &target, table).await?;
    }
    assert_references_hold(&target).await?;

    // The sequences moved past the copied ids, so new rows don't clash with them.
    let new_user = scalar(
        &target,
        "INSERT INTO users (admin) VALUES (false) RETURNING id",
    )
    .await?;
    assert_eq!(new_user, "301");
    let highest_order = scalar(&target, "SELECT max(id) FROM orders").await?;
    let new_order = scalar(
        &target,
        "INSERT INTO orders (user_id, placed_at) VALUES (300, now()) RETURNING id",
    )
    .await?;
    assert!(
        new_order.parse::<u64>()? > highest_order.parse::<u64>()?,
        "order {new_order} comes after {highest_order}"
    );

    drop_databases(&admin, databases).await?;
    Ok(())
}
