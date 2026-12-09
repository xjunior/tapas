//! `tapas sanitize` on Postgres, from the scenarios in `tests/scenarios/sanitize_command.rs`.

use anyhow::Result;

use super::scenarios::sanitize_command;
use super::support::Postgres;

#[tokio::test(flavor = "multi_thread")]
async fn sanitizes_in_place_and_keeps_joins_working() -> Result<()> {
    sanitize_command::sanitizes_in_place_and_keeps_joins_working::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_same_secret_makes_the_same_fakes_and_another_does_not() -> Result<()> {
    sanitize_command::the_same_secret_makes_the_same_fakes_and_another_does_not::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_ending_in_gz_in_any_case_is_gzipped_and_leaves_no_partial_file() -> Result<()> {
    sanitize_command::a_script_ending_in_gz_in_any_case_is_gzipped_and_leaves_no_partial_file::<
        Postgres,
    >()
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_makes_what_running_it_in_place_makes() -> Result<()> {
    sanitize_command::a_script_makes_what_running_it_in_place_makes::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_run_leaves_a_sanitized_database_alone() -> Result<()> {
    sanitize_command::a_second_run_leaves_a_sanitized_database_alone::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_a_column_that_a_foreign_key_follows() -> Result<()> {
    sanitize_command::refuses_a_column_that_a_foreign_key_follows::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn one_transaction_leaves_the_database_as_it_was_when_a_table_fails() -> Result<()> {
    sanitize_command::one_transaction_leaves_the_database_as_it_was_when_a_table_fails::<Postgres>()
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_duplicate_key_shows_its_value_only_with_debug() -> Result<()> {
    sanitize_command::a_duplicate_key_shows_its_value_only_with_debug::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_table_by_table_run_keeps_the_tables_it_finished() -> Result<()> {
    sanitize_command::a_table_by_table_run_keeps_the_tables_it_finished::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_a_rule_for_a_table_the_database_lacks() -> Result<()> {
    sanitize_command::refuses_a_rule_for_a_table_the_database_lacks::<Postgres>().await
}

/// The scenario MySQL calls `an_empty_database_has_nothing_to_sanitize`, under the name this test
/// had before the two were shared.
#[tokio::test(flavor = "multi_thread")]
async fn an_empty_schema_has_nothing_to_sanitize_and_says_which_schema_tapas_reads() -> Result<()> {
    sanitize_command::an_empty_database_has_nothing_to_sanitize::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dry_run_prints_the_sql_and_changes_nothing() -> Result<()> {
    sanitize_command::a_dry_run_prints_the_sql_and_changes_nothing::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn slice_rows_sets_the_rows_of_each_update() -> Result<()> {
    sanitize_command::slice_rows_sets_the_rows_of_each_update::<Postgres>().await
}
