//! A `value` rule on a `BIT` column on MySQL, from the scenarios in
//! `tests/scenarios/sanitize_bit_values.rs`.

use anyhow::Result;

use super::scenarios::sanitize_bit_values;
use super::support::MySql;

#[tokio::test(flavor = "multi_thread")]
async fn a_run_to_a_file_stores_the_value_of_a_bit_column() -> Result<()> {
    sanitize_bit_values::a_run_to_a_file_stores_the_value_of_a_bit_column::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_into_a_target_stores_the_value_of_a_bit_column() -> Result<()> {
    sanitize_bit_values::a_run_into_a_target_stores_the_value_of_a_bit_column::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn sanitize_in_place_stores_the_value_of_a_bit_column() -> Result<()> {
    sanitize_bit_values::sanitize_in_place_stores_the_value_of_a_bit_column::<MySql>().await
}
