//! The `validate` lint on MySQL, from the scenarios in `tests/scenarios/lint.rs`.

use anyhow::Result;

use super::scenarios::lint;
use super::support::MySql;

#[tokio::test]
async fn reads_tables_columns_and_estimates_from_the_catalogs_alone() -> Result<()> {
    lint::reads_tables_columns_and_estimates_from_the_catalogs_alone::<MySql>().await
}

#[tokio::test]
async fn validate_with_a_source_warns_about_gaps_found_in_its_schema() -> Result<()> {
    lint::validate_with_a_source_warns_about_gaps_found_in_its_schema::<MySql>().await
}
