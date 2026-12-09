//! `plan --source` forecasts the sample's size from a Postgres source's statistics.

use anyhow::Result;
use tapas::db::{Side, Source};
use tapas::{Config, Plan};

use super::support::{connect, url};

const SCHEMA: &str = "
CREATE TABLE users (id bigint PRIMARY KEY);
CREATE TABLE events (id bigint PRIMARY KEY, user_id bigint NOT NULL, created_at timestamp NOT NULL);
CREATE TABLE fresh (id bigint);
INSERT INTO users SELECT generate_series(1, 20);
INSERT INTO events SELECT i, 1 + i % 20, now() FROM generate_series(1, 10000) i;
ANALYZE users, events;
";

async fn seeded(base: &str, database: &str) -> Result<String> {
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
    Ok(format!("{base}/{database}"))
}

async fn drop_database(base: &str, database: &str) -> Result<()> {
    connect(&format!("{base}/postgres"))
        .await?
        .batch_execute(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .await?;
    Ok(())
}

/// Forecasts `plan` from the source at `url` as `tapas plan --source` does: it opens the source
/// once and reads its schema once.
async fn forecast(plan: &Plan, url: &str, connections: usize) -> Result<String> {
    let source = Source::open(Side::Source, url, connections)?;
    let forecast = match source.schema().await {
        Ok(schema) => tapas::command::forecast(plan, &source, &schema, connections).await,
        Err(error) => Err(error),
    };
    source.disconnect().await;
    forecast
}

#[tokio::test]
async fn the_forecast_follows_limits_of_and_deps_and_leaves_out_tables_without_statistics()
-> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let source = seeded(&base, "tapas_forecast_pg").await?;
    let config: Config = "
samplers:
  - table: users
    name: some_users
    limit: 5
  - table: events
    of:
      user_id: some_users.id
  - table: fresh
    limit: all
"
    .parse()?;
    let plan = Plan::try_new(config, None)?;

    let report = forecast(&plan, &source, 2).await?;
    drop_database(&base, "tapas_forecast_pg").await?;

    // 5 of 20 users, and 500 events per user on average.
    assert_eq!(
        report,
        "forecast: rows each table adds to the sample, largest first (estimates from the \
         source's statistics, not counts)\n\
         \x20 ~2500 rows  events  config sampler #2 (events)\n\
         \x20 ~5 rows  users  config sampler #1 (users)\n\
         \x20 unknown  fresh  config sampler #3 (fresh)  (no statistics yet)\n\
         forecast: total ~2505 rows, leaving out 1 table with no statistics yet\n"
    );
    Ok(())
}

#[tokio::test]
async fn a_since_limit_is_an_upper_bound_since_postgres_gives_no_estimate_for_it() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let source = seeded(&base, "tapas_forecast_pg_since").await?;
    let config: Config =
        "samplers:\n  - table: events\n    limit: { since: created_at }\n".parse()?;
    let plan = Plan::try_new(config, Some("1 week".parse().map_err(anyhow::Error::msg)?))?;

    let report = forecast(&plan, &source, 1).await?;
    drop_database(&base, "tapas_forecast_pg_since").await?;

    assert_eq!(
        report,
        "forecast: rows each table adds to the sample, largest first (estimates from the \
         source's statistics, not counts)\n\
         \x20 <=10000 rows  events  config sampler #1 (events)  (upper bound)\n\
         forecast: total <=10000 rows (an upper bound)\n"
    );
    Ok(())
}
