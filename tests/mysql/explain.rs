//! `plan --explain` asks the database how it would run each query that needs no values.

use anyhow::Result;
use mysql_async::prelude::Queryable;
use tapas::db::{Side, Source};
use tapas::{Config, Plan};

use super::support::{connect, recreate, url};

const SCHEMA: &str = "
CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(40));
CREATE TABLE events (id BIGINT PRIMARY KEY, user_id BIGINT NOT NULL, created_at DATETIME NOT NULL);
";

// Enough events that the optimizer's estimate is clearly more than a handful.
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

async fn seeded(base: &str, name: &str) -> Result<(mysql_async::Conn, String)> {
    let database = format!("tapas_{name}");
    let mut connection = connect(base).await?;
    recreate(&mut connection, &database).await?;
    connection
        .query_drop(format!("USE {database}; {SCHEMA} {SEED}"))
        .await?;
    Ok((connection, format!("{base}/{database}")))
}

/// Explains `plan`'s queries on the source at `url`, opened for this alone.
async fn explain(plan: &Plan, url: &str, connections: usize) -> Result<String> {
    let source = Source::open(Side::Source, url, connections)?;
    let explained = tapas::command::explain(plan, &source, connections).await;
    source.disconnect().await;
    explained
}

#[tokio::test]
async fn a_query_without_an_index_is_flagged_with_the_optimizers_estimate() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let (mut connection, source) = seeded(&base, "explain").await?;
    let config: Config = "
samplers:
  - table: events
    where: created_at >= '2000-01-01'
    limit: all
  - table: users
    order_by: id DESC
    limit: 1
  - table: events
    name: recent
    limit: all
    where: id < 5
  - table: users
    of:
      id: recent.user_id
"
    .parse()?;
    let plan = Plan::try_new(config, None)?;

    let report = explain(&plan, &source, 4).await?;

    let mut lines = report.lines();
    assert_eq!(
        lines.next(),
        Some(
            "explain: whole-table scans: 1 of 3 queries, largest first (the optimizer's row estimates)"
        ),
        "{report}"
    );
    let scan = lines.next().expect("the scan is listed");
    assert!(
        scan.starts_with("  ~") && scan.ends_with(" rows  config sampler #1 (events)"),
        "{report}"
    );
    assert_eq!(
        lines.next(),
        Some("    SELECT * FROM `events` WHERE (created_at >= '2000-01-01')"),
        "{report}"
    );
    assert_eq!(
        lines.next(),
        Some("explain: 1 query needs values from a parent, so it wasn't explained"),
        "{report}"
    );
    assert_eq!(lines.next(), None, "{report}");

    connection.query_drop("DROP DATABASE tapas_explain").await?;
    connection.disconnect().await?;
    Ok(())
}

#[tokio::test]
async fn explain_reads_no_rows_and_changes_nothing() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let (mut connection, source) = seeded(&base, "explain_reads").await?;
    let plan = Plan::try_new(
        "samplers:\n  - table: events\n    limit: all\n".parse()?,
        None,
    )?;

    explain(&plan, &source, 1).await?;

    let rows: Option<u64> = connection
        .query_first("SELECT COUNT(*) FROM events")
        .await?;
    assert_eq!(rows, Some(10_000));
    connection
        .query_drop("DROP DATABASE tapas_explain_reads")
        .await?;
    connection.disconnect().await?;
    Ok(())
}

#[tokio::test]
async fn a_query_the_database_refuses_names_its_sampler() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let (mut connection, source) = seeded(&base, "explain_bad").await?;
    let plan = Plan::try_new(
        "samplers:\n  - table: no_such_table\n    limit: all\n".parse()?,
        None,
    )?;

    let error = explain(&plan, &source, 1)
        .await
        .expect_err("the table doesn't exist");

    let shown = format!("{error:#}");
    assert!(
        shown.contains("explaining config sampler #1 (no_such_table)"),
        "{shown}"
    );
    connection
        .query_drop("DROP DATABASE tapas_explain_bad")
        .await?;
    connection.disconnect().await?;
    Ok(())
}
