//! `plan --source` on MySQL. The scenarios both databases share are in
//! `tests/scenarios/forecast.rs`.

use anyhow::Result;
use tapas::{Config, Plan};

use super::scenarios::forecast;
use super::scenarios::{Database, forecast::seeded};
use super::support::MySql;

#[tokio::test]
async fn the_forecast_lists_tables_largest_first_and_totals_them() -> Result<()> {
    forecast::the_forecast_lists_tables_largest_first_and_totals_them::<MySql>().await
}

#[tokio::test]
async fn a_table_the_source_has_no_statistics_for_is_unknown_and_left_out_of_the_total()
-> Result<()> {
    forecast::a_table_the_source_has_no_statistics_for_is_unknown_and_left_out_of_the_total::<MySql>().await
}

#[tokio::test]
async fn plan_with_a_source_prints_the_forecast_after_the_plan_and_without_one_prints_none()
-> Result<()> {
    forecast::plan_with_a_source_prints_the_forecast_after_the_plan_and_without_one_prints_none::<
        MySql,
    >()
    .await
}

#[tokio::test]
async fn a_since_limit_gets_the_optimizers_estimate_not_the_whole_table() -> Result<()> {
    let Some(base) = MySql::url() else {
        return Ok(());
    };
    let source = seeded::<MySql>(&base, "tapas_forecast_since").await?;
    let config: Config = "
samplers:
  - table: events
    limit: { since: created_at }
"
    .parse()?;
    let plan = Plan::try_new(config, Some("1 week".parse().map_err(anyhow::Error::msg)?))?;

    let report = forecast::forecast(&plan, &source, 1).await?;

    let line = report.lines().nth(1).expect("the table is listed");
    let rows = line
        .strip_prefix("  ~")
        .and_then(|rest| rest.strip_suffix(" rows  events  config sampler #1 (events)"))
        .unwrap_or_else(|| panic!("an estimate, not an upper bound: {report}"));
    let rows: u64 = rows.parse()?;
    assert!(0 < rows && rows < 10_000, "{report}");
    MySql::drop_database(&base, "tapas_forecast_since").await
}
