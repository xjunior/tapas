//! The flags of `tapas run` on MySQL, from the scenarios in `tests/scenarios/run_flags.rs`.

use anyhow::Result;

use super::scenarios::run_flags;
use super::support::MySql;

#[tokio::test(flavor = "multi_thread")]
async fn batch_rows_sets_the_rows_of_each_insert() -> Result<()> {
    run_flags::batch_rows_sets_the_rows_of_each_insert::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn chunk_size_sets_the_values_of_each_query() -> Result<()> {
    run_flags::chunk_size_sets_the_values_of_each_query::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn connections_sets_the_most_sessions_open_on_the_source() -> Result<()> {
    run_flags::connections_sets_the_most_sessions_open_on_the_source::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_same_sanitize_seed_makes_the_same_fakes_and_another_does_not() -> Result<()> {
    run_flags::the_same_sanitize_seed_makes_the_same_fakes_and_another_does_not::<MySql>().await
}
