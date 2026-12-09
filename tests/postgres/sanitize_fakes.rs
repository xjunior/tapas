//! The SQL expressions that make fakes in place on Postgres, from the scenarios in
//! `tests/scenarios/sanitize_fakes.rs`.

use anyhow::Result;

use super::scenarios::sanitize_fakes;
use super::support::Postgres;

#[tokio::test]
async fn every_fake_is_the_same_for_the_same_value_in_any_case() -> Result<()> {
    sanitize_fakes::every_fake_is_the_same_for_the_same_value_in_any_case::<Postgres>().await
}

#[tokio::test]
async fn fakes_depend_on_the_secret_and_the_value() -> Result<()> {
    sanitize_fakes::fakes_depend_on_the_secret_and_the_value::<Postgres>().await
}

#[tokio::test]
async fn fakes_have_the_shape_the_docs_promise() -> Result<()> {
    sanitize_fakes::fakes_have_the_shape_the_docs_promise::<Postgres>().await
}
