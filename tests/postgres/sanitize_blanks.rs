//! The gaps sanitizing keeps on Postgres, from the scenarios in
//! `tests/scenarios/sanitize_blanks.rs`.

use anyhow::Result;

use super::scenarios::sanitize_blanks;
use super::support::Postgres;

#[tokio::test(flavor = "multi_thread")]
async fn a_run_to_a_file_keeps_null_and_empty_values() -> Result<()> {
    sanitize_blanks::a_run_to_a_file_keeps_null_and_empty_values::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_into_a_target_keeps_null_and_empty_values() -> Result<()> {
    sanitize_blanks::a_run_into_a_target_keeps_null_and_empty_values::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn sanitize_in_place_keeps_null_and_empty_values() -> Result<()> {
    sanitize_blanks::sanitize_in_place_keeps_null_and_empty_values::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_to_a_file_keeps_empty_values_under_a_null_rule() -> Result<()> {
    sanitize_blanks::a_run_to_a_file_keeps_empty_values_under_a_null_rule::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_into_a_target_keeps_empty_values_under_a_null_rule() -> Result<()> {
    sanitize_blanks::a_run_into_a_target_keeps_empty_values_under_a_null_rule::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn sanitize_in_place_keeps_empty_values_under_a_null_rule() -> Result<()> {
    sanitize_blanks::sanitize_in_place_keeps_empty_values_under_a_null_rule::<Postgres>().await
}
