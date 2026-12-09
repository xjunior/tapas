//! What errors say about the source's queries on MySQL, from the scenarios in
//! `tests/scenarios/errors.rs`.

use anyhow::Result;

use super::scenarios::errors;
use super::support::MySql;

#[tokio::test(flavor = "multi_thread")]
async fn shows_the_values_of_a_failed_query_only_with_debug() -> Result<()> {
    errors::shows_the_values_of_a_failed_query_only_with_debug::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn names_the_query_that_failed_partway_through() -> Result<()> {
    errors::names_the_query_that_failed_partway_through::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn names_the_source_and_table_when_the_source_drops_the_connection() -> Result<()> {
    errors::names_the_source_and_table_when_the_source_drops_the_connection::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_password_is_hinted_and_never_shown() -> Result<()> {
    errors::a_wrong_password_is_hinted_and_never_shown::<MySql>().await
}
