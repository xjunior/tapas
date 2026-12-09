//! The `validate` lint on Postgres. The scenarios both databases share are in
//! `tests/scenarios/lint.rs`.

use anyhow::Result;
use tapas::db::{Side, Source};

use super::scenarios::{Database, lint};
use super::support::Postgres;

#[tokio::test]
async fn reads_tables_columns_and_estimates_from_the_catalogs_alone() -> Result<()> {
    lint::reads_tables_columns_and_estimates_from_the_catalogs_alone::<Postgres>().await
}

#[tokio::test]
async fn validate_with_a_source_warns_about_gaps_found_in_its_schema() -> Result<()> {
    lint::validate_with_a_source_warns_about_gaps_found_in_its_schema::<Postgres>().await
}

/// What only Postgres has: partitions, dropped columns its catalogs still list, and tables with no
/// estimate until they are analyzed.
#[tokio::test]
async fn leaves_out_partitions_and_dropped_columns_and_has_no_estimate_before_analyze() -> Result<()>
{
    let Some(base) = Postgres::url() else {
        return Ok(());
    };
    let database = "tapas_lint_pg_catalog";
    Postgres::create(
        &base,
        database,
        "
CREATE TABLE users (id bigint PRIMARY KEY, email text, \"displayName\" text);
CREATE TABLE fresh (id bigint);
CREATE TABLE logs (logged_on date NOT NULL, line text) PARTITION BY RANGE (logged_on);
CREATE TABLE logs_2024 PARTITION OF logs FOR VALUES FROM ('2024-01-01') TO ('2025-01-01');
ALTER TABLE users DROP COLUMN \"displayName\";
INSERT INTO users VALUES (1, 'a@example.com'), (2, 'b@example.com');
ANALYZE users;
",
    )
    .await?;
    let reader =
        Postgres::create_user_who_cannot_read(&base, database, "tapas_lint_catalog").await?;

    let source = Source::open(Side::Source, &reader, 1)?;
    let schema = source.schema().await;
    source.disconnect().await;
    Postgres::drop_database(&base, database).await?;
    Postgres::drop_user(&base, "tapas_lint_catalog").await?;
    let schema = schema?;

    let names: Vec<&str> = schema.tables.keys().map(String::as_str).collect();
    assert_eq!(names, ["fresh", "logs", "users"], "no partition");
    let columns: Vec<(&str, &str)> = schema.tables["users"]
        .columns
        .iter()
        .map(|column| (column.name.as_str(), column.data_type.as_str()))
        .collect();
    assert_eq!(
        columns,
        [("id", "bigint"), ("email", "text")],
        "a dropped column is gone"
    );
    assert!(schema.tables["logs"].primary_key.is_empty());
    assert_eq!(
        schema.tables["fresh"].estimated_rows, None,
        "never analyzed"
    );
    assert_eq!(
        schema.tables["logs"].estimated_rows, None,
        "a partitioned table has none"
    );
    Ok(())
}
