//! `plan --source` forecasts the sample's size from the source's statistics.

use std::process::Command;
use std::{env, fs, process};

use anyhow::Result;
use mysql_async::prelude::Queryable;
use tapas::{Config, Plan};

use super::support::{connect, recreate, url};

const SCHEMA: &str = "
CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(40));
CREATE TABLE events (id BIGINT PRIMARY KEY, user_id BIGINT NOT NULL, created_at DATETIME NOT NULL);
";

// The optimizer can't tell how many events are recent without an index, so it guesses a share.
const SEED: &str = "
INSERT INTO users VALUES (1, 'ana'), (2, 'bo');
INSERT INTO events
  SELECT a.i + b.i * 10 + c.i * 100 + d.i * 1000, 1, NOW()
  FROM (SELECT 0 i UNION SELECT 1 UNION SELECT 2 UNION SELECT 3 UNION SELECT 4 UNION SELECT 5
        UNION SELECT 6 UNION SELECT 7 UNION SELECT 8 UNION SELECT 9) a,
       (SELECT 0 i UNION SELECT 1 UNION SELECT 2 UNION SELECT 3 UNION SELECT 4 UNION SELECT 5
        UNION SELECT 6 UNION SELECT 7 UNION SELECT 8 UNION SELECT 9) b,
       (SELECT 0 i UNION SELECT 1 UNION SELECT 2 UNION SELECT 3 UNION SELECT 4 UNION SELECT 5
        UNION SELECT 6 UNION SELECT 7 UNION SELECT 8 UNION SELECT 9) c,
       (SELECT 0 i UNION SELECT 1 UNION SELECT 2 UNION SELECT 3 UNION SELECT 4 UNION SELECT 5
        UNION SELECT 6 UNION SELECT 7 UNION SELECT 8 UNION SELECT 9) d;
ANALYZE TABLE users, events;
";

const HEADER: &str = "forecast: rows each table adds to the sample, largest first (estimates \
                      from the source's statistics, not counts)";

async fn seeded(base: &str, name: &str) -> Result<(mysql_async::Conn, String)> {
    let database = format!("tapas_{name}");
    let mut connection = connect(base).await?;
    recreate(&mut connection, &database).await?;
    connection
        .query_drop(format!("USE {database}; {SCHEMA} {SEED}"))
        .await?;
    Ok((connection, format!("{base}/{database}")))
}

#[tokio::test]
async fn the_forecast_lists_tables_largest_first_and_totals_them() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let (mut connection, source) = seeded(&base, "forecast").await?;
    let config: Config = "
samplers:
  - table: users
    limit: all
  - table: events
    limit: 100
"
    .parse()?;
    let plan = Plan::try_new(config, None)?;

    let report = tapas::forecast(&plan, &source, 2).await?;

    assert_eq!(
        report,
        format!(
            "{HEADER}\n  ~100 rows  events  config sampler #2 (events)\n  ~2 rows  users  config \
             sampler #1 (users)\nforecast: total ~102 rows\n"
        )
    );
    connection
        .query_drop("DROP DATABASE tapas_forecast")
        .await?;
    connection.disconnect().await?;
    Ok(())
}

#[tokio::test]
async fn a_since_limit_gets_the_optimizers_estimate_not_the_whole_table() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let (mut connection, source) = seeded(&base, "forecast_since").await?;
    let config: Config = "
samplers:
  - table: events
    limit: { since: created_at }
"
    .parse()?;
    let plan = Plan::try_new(config, Some("1 week".parse().map_err(anyhow::Error::msg)?))?;

    let report = tapas::forecast(&plan, &source, 1).await?;

    let line = report.lines().nth(1).expect("the table is listed");
    let rows = line
        .strip_prefix("  ~")
        .and_then(|rest| rest.strip_suffix(" rows  events  config sampler #1 (events)"))
        .unwrap_or_else(|| panic!("an estimate, not an upper bound: {report}"));
    let rows: u64 = rows.parse()?;
    assert!(0 < rows && rows < 10_000, "{report}");
    connection
        .query_drop("DROP DATABASE tapas_forecast_since")
        .await?;
    connection.disconnect().await?;
    Ok(())
}

#[tokio::test]
async fn a_table_the_source_has_no_statistics_for_is_unknown_and_left_out_of_the_total()
-> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let (mut connection, source) = seeded(&base, "forecast_unknown").await?;
    let plan = Plan::try_new(
        "samplers:\n  - table: ghost\n    limit: all\n".parse()?,
        None,
    )?;

    let report = tapas::forecast(&plan, &source, 1).await?;

    assert!(
        report.contains("  unknown  ghost  config sampler #1 (ghost)  (no statistics yet)\n"),
        "{report}"
    );
    assert!(
        report.ends_with("forecast: total ~0 rows, leaving out 1 table with no statistics yet\n"),
        "{report}"
    );
    connection
        .query_drop("DROP DATABASE tapas_forecast_unknown")
        .await?;
    connection.disconnect().await?;
    Ok(())
}

#[tokio::test]
async fn plan_with_a_source_prints_the_forecast_after_the_plan_and_without_one_prints_none()
-> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let (mut connection, source) = seeded(&base, "forecast_cli").await?;
    let path = env::temp_dir().join(format!("tapas-forecast-{}.yml", process::id()));
    fs::write(&path, "samplers:\n  - table: events\n    limit: 100\n")?;
    let binary =
        env::var("CARGO_BIN_EXE_tapas").unwrap_or_else(|_| env!("CARGO_BIN_EXE_tapas").to_string());
    let run = |args: &[&str]| {
        let output = Command::new(&binary)
            .arg("plan")
            .arg(&path)
            .args(args)
            .env_remove("TAPAS_SOURCE_URL")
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
    connection
        .query_drop("DROP DATABASE tapas_forecast_cli")
        .await?;
    connection.disconnect().await?;
    Ok(())
}
