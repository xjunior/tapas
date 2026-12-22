//! Encrypted columns on Postgres, from the scenarios in `tests/scenarios/sanitize_encrypted.rs`.

use anyhow::Result;

use super::scenarios::sanitize_encrypted;
use super::support::Postgres;

#[tokio::test(flavor = "multi_thread")]
async fn a_run_writes_values_the_keys_decrypt() -> Result<()> {
    sanitize_encrypted::a_run_writes_values_the_keys_decrypt::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn sanitize_in_place_writes_values_the_keys_decrypt() -> Result<()> {
    sanitize_encrypted::sanitize_in_place_writes_values_the_keys_decrypt::<Postgres>().await
}
