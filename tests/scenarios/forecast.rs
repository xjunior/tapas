//! `plan --source` forecasts the sample's size from the source's statistics.

use std::{env, fs, process};

use anyhow::Result;
use tapas::db::{Side, Source};
use tapas::{Config, Plan};

use super::{Database, tapas_command};

pub const HEADER: &str = "forecast: rows each table adds to the sample, largest first (estimates \
                          from the source's statistics, not counts)";

/// Creates the database `name` with 20 users, 10,000 events of them, and a table `fresh` that was
/// never analyzed, and returns its URL.
pub async fn seeded<D: Database>(base: &str, name: &str) -> Result<String> {
    let schema = format!(
        "
CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(40));
CREATE TABLE events (id BIGINT PRIMARY KEY, user_id BIGINT NOT NULL, created_at {} NOT NULL);
CREATE TABLE fresh (id BIGINT);
",
        D::DATETIME
    );
    // The optimizer can't tell how many events are recent without an index.
    let seed = format!(
        "
INSERT INTO users SELECT i, CONCAT('user', i) FROM {};
INSERT INTO events SELECT i, 1 + i % 20, NOW() FROM {};
{} users, events;
",
        D::series(20),
        D::series(10_000),
        D::ANALYZE
    );
    D::create(base, name, &schema).await?.execute(&seed).await?;
    Ok(format!("{base}/{name}"))
}

/// Forecasts `plan` from the source at `url` as `tapas plan --source` does: it opens the source
/// once and reads its schema once.
pub async fn forecast(plan: &Plan, url: &str, connections: usize) -> Result<String> {
    let source = Source::open(Side::Source, url, connections)?;
    let forecast = match source.schema().await {
        Ok(schema) => tapas::command::forecast(plan, &source, &schema, connections).await,
        Err(error) => Err(error),
    };
    source.disconnect().await;
    forecast
}

pub async fn the_forecast_lists_tables_largest_first_and_totals_them<D: Database>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let source = seeded::<D>(&base, "tapas_forecast").await?;
    let config: Config = "
samplers:
  - table: users
    limit: all
  - table: events
    limit: 100
"
    .parse()?;
    let plan = Plan::try_new(config, None)?;

    let report = forecast(&plan, &source, 2).await?;

    assert_eq!(
        report,
        format!(
            "{HEADER}\n  ~100 rows  events  config sampler #2 (events)\n  ~20 rows  users  config \
             sampler #1 (users)\nforecast: total ~120 rows\n"
        )
    );
    D::drop_database(&base, "tapas_forecast").await
}

pub async fn a_table_the_source_has_no_statistics_for_is_unknown_and_left_out_of_the_total<
    D: Database,
>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let source = seeded::<D>(&base, "tapas_forecast_unknown").await?;
    let plan = Plan::try_new(
        "samplers:\n  - table: ghost\n    limit: all\n".parse()?,
        None,
    )?;

    let report = forecast(&plan, &source, 1).await?;

    assert!(
        report.contains("  unknown  ghost  config sampler #1 (ghost)  (no statistics yet)\n"),
        "{report}"
    );
    assert!(
        report.ends_with("forecast: total ~0 rows, leaving out 1 table with no statistics yet\n"),
        "{report}"
    );
    D::drop_database(&base, "tapas_forecast_unknown").await
}

pub async fn plan_with_a_source_prints_the_forecast_after_the_plan_and_without_one_prints_none<
    D: Database,
>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let source = seeded::<D>(&base, "tapas_forecast_cli").await?;
    let path = env::temp_dir().join(format!("tapas-forecast-{}.yml", process::id()));
    fs::write(&path, "samplers:\n  - table: events\n    limit: 100\n")?;
    let run = |args: &[&str]| {
        let output = tapas_command()
            .arg("plan")
            .arg(&path)
            .args(args)
            .output()
            .expect("the tapas binary runs");
        assert!(output.status.success(), "{output:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    };

    let with_source = run(&["--source", &source]);
    let without = run(&[]);
    fs::remove_file(&path)?;

    let plan_at = with_source
        .find("events")
        .expect("the plan names the table");
    let forecast_at = with_source.find(HEADER).expect("the forecast is printed");
    assert!(plan_at < forecast_at, "{with_source}");
    assert!(with_source.contains("  ~100 rows  events"), "{with_source}");
    assert!(!without.contains("forecast:"), "{without}");
    D::drop_database(&base, "tapas_forecast_cli").await
}
