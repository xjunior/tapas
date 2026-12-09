//! What errors say when the source ends its connection.

use std::time::Duration;
use std::{env, process};

use anyhow::{Context, Result};
use tapas::{Config, Options, Output, Plan};

use super::support::{create_databases, drop_databases, url, wait_for};

#[tokio::test(flavor = "multi_thread")]
async fn names_the_source_and_table_when_the_source_ends_the_connection() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let databases = ["tapas_pg_source_lost", "tapas_pg_source_lost_unused"];
    let admin = create_databases(&base, databases).await?;

    // Each row takes a while, so the query still runs when its backend is terminated.
    let config: Config =
        "samplers:\n  - table: users\n    limit: all\n    where: pg_sleep(0.05) IS NOT NULL\n"
            .parse()?;
    let plan = Plan::try_new(config, None)?;
    let source = format!("{base}/{}", databases[0]);
    let output =
        Output::File(env::temp_dir().join(format!("tapas-pg-source-lost-{}.sql", process::id())));
    let run = tokio::spawn(async move {
        tapas::command::run(plan, &source, 1, &output, Options::default()).await
    });

    let running = format!(
        "SELECT COUNT(*) FROM pg_stat_activity WHERE datname = '{}' AND query LIKE 'SELECT%' \
         AND pid <> pg_backend_pid()",
        databases[0]
    );
    wait_for(&admin, &running, |active| active > 0).await?;
    admin
        .batch_execute(&format!(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{}' \
             AND pid <> pg_backend_pid()",
            databases[0]
        ))
        .await?;

    let finished = tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .context("tapas hung after the source ended its connection")??;
    let message = tapas::report::render(&finished.expect_err("the source went away"));
    assert!(
        message.starts_with(&format!(
            "Error: lost the connection to the source (postgres://{}/{}) while reading users\n",
            base.rsplit('@').next().expect("the URL has a host"),
            databases[0]
        )),
        "{message}"
    );
    assert!(
        !message.contains("postgres:tapas@"),
        "no user or password: {message}"
    );

    drop_databases(&admin, databases).await?;
    Ok(())
}
