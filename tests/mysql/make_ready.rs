//! `--truncate`, `--create` and `--force-create` on MySQL, from the scenarios in
//! `tests/scenarios/make_ready.rs`.

use anyhow::Result;

use super::scenarios::make_ready;
use super::support::MySql;

#[tokio::test(flavor = "multi_thread")]
async fn truncate_empties_the_tables_first_even_with_foreign_keys() -> Result<()> {
    make_ready::truncate_empties_the_tables_first_even_with_foreign_keys::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn without_truncate_the_targets_rows_stay() -> Result<()> {
    make_ready::without_truncate_the_targets_rows_stay::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn create_makes_the_missing_tables_and_keeps_the_existing_ones() -> Result<()> {
    make_ready::create_makes_the_missing_tables_and_keeps_the_existing_ones::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn force_create_replaces_the_tables_and_leaves_the_others_alone() -> Result<()> {
    make_ready::force_create_replaces_the_tables_and_leaves_the_others_alone::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn create_and_truncate_together_make_what_is_missing_and_empty_the_rest() -> Result<()> {
    make_ready::create_and_truncate_together_make_what_is_missing_and_empty_the_rest::<MySql>()
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_in_one_transaction_leaves_the_new_tables_empty() -> Result<()> {
    make_ready::a_failed_run_in_one_transaction_leaves_the_new_tables_empty::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_with_truncate_loads_into_empty_tables_and_into_ones_with_stale_rows() -> Result<()>
{
    make_ready::a_file_with_truncate_loads_into_empty_tables_and_into_ones_with_stale_rows::<MySql>(
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_with_create_makes_the_missing_tables_and_keeps_the_existing_ones() -> Result<()> {
    make_ready::a_file_with_create_makes_the_missing_tables_and_keeps_the_existing_ones::<MySql>()
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_with_force_create_replaces_the_tables_and_leaves_the_others_alone() -> Result<()> {
    make_ready::a_file_with_force_create_replaces_the_tables_and_leaves_the_others_alone::<MySql>()
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_says_what_it_does_to_the_tables_before_the_first_row() -> Result<()> {
    make_ready::a_run_says_what_it_does_to_the_tables_before_the_first_row::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_waits_for_the_target_to_prepare_its_tables_before_it_extracts() -> Result<()> {
    make_ready::a_run_waits_for_the_target_to_prepare_its_tables_before_it_extracts::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn reading_the_definitions_says_how_many_were_read() -> Result<()> {
    make_ready::reading_the_definitions_says_how_many_were_read::<MySql>().await
}
