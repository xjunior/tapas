//! `tapas init` on Postgres, from the scenarios in `tests/scenarios/init.rs`.

use anyhow::Result;

use super::scenarios::init;
use super::support::Postgres;

#[tokio::test]
async fn drafts_a_config_that_passes_strict_validation_and_runs() -> Result<()> {
    init::drafts_a_config_that_passes_strict_validation_and_runs::<Postgres>().await
}

#[tokio::test]
async fn refuses_a_source_with_no_tables() -> Result<()> {
    init::refuses_a_source_with_no_tables::<Postgres>().await
}
