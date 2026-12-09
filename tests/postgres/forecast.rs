//! `plan --source` on Postgres. The scenarios both databases share are in
//! `tests/scenarios/forecast.rs`.

use anyhow::Result;
use tapas::{Config, Plan};

use super::scenarios::Database;
use super::scenarios::forecast;
use super::scenarios::forecast::{HEADER, seeded};
use super::support::Postgres;

#[tokio::test]
async fn the_forecast_lists_tables_largest_first_and_totals_them() -> Result<()> {
    forecast::the_forecast_lists_tables_largest_first_and_totals_them::<Postgres>().await
}

#[tokio::test]
async fn a_table_the_source_has_no_statistics_for_is_unknown_and_left_out_of_the_total()
-> Result<()> {
    forecast::a_table_the_source_has_no_statistics_for_is_unknown_and_left_out_of_the_total::<
        Postgres,
    >()
    .await
}

#[tokio::test]
async fn plan_with_a_source_prints_the_forecast_after_the_plan_and_without_one_prints_none()
-> Result<()> {
    forecast::plan_with_a_source_prints_the_forecast_after_the_plan_and_without_one_prints_none::<
        Postgres,
    >()
    .await
}

#[tokio::test]
async fn a_since_limit_is_an_upper_bound_since_postgres_gives_no_estimate_for_it() -> Result<()> {
    let Some(base) = Postgres::url() else {
        return Ok(());
    };
    let source = seeded::<Postgres>(&base, "tapas_forecast_pg_since").await?;
    let config: Config =
        "samplers:\n  - table: events\n    limit: { since: created_at }\n".parse()?;
    let plan = Plan::try_new(config, Some("1 week".parse().map_err(anyhow::Error::msg)?))?;

    let report = forecast::forecast(&plan, &source, 1).await?;
    Postgres::drop_database(&base, "tapas_forecast_pg_since").await?;

    assert_eq!(
        report,
        format!(
            "{HEADER}\n\
             \x20 <=10000 rows  events  config sampler #1 (events)  (upper bound)\n\
             forecast: total <=10000 rows (an upper bound)\n"
        )
    );
    Ok(())
}

// MySQL estimates the events from a sample of pages, not exactly, and reads a table it never
// analyzed as empty, not as unknown.
#[tokio::test]
async fn the_forecast_follows_limits_of_and_deps_and_leaves_out_tables_without_statistics()
-> Result<()> {
    let Some(base) = Postgres::url() else {
        return Ok(());
    };
    let source = seeded::<Postgres>(&base, "tapas_forecast_of").await?;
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

    let report = forecast::forecast(&plan, &source, 2).await?;
    Postgres::drop_database(&base, "tapas_forecast_of").await?;

    // 5 of 20 users, and 500 events per user on average.
    assert_eq!(
        report,
        format!(
            "{HEADER}\n\
             \x20 ~2500 rows  events  config sampler #2 (events)\n\
             \x20 ~5 rows  users  config sampler #1 (users)\n\
             \x20 unknown  fresh  config sampler #3 (fresh)  (no statistics yet)\n\
             forecast: total ~2505 rows, leaving out 1 table with no statistics yet\n"
        )
    );
    Ok(())
}
