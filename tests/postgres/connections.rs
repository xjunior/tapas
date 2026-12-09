//! How tapas connects to Postgres, from the scenarios in `tests/scenarios/connections.rs`.

use anyhow::Result;

use super::scenarios::connections;
use super::support::Postgres;

#[tokio::test(start_paused = true)]
async fn gives_up_connecting_to_a_server_that_never_answers() -> Result<()> {
    connections::gives_up_connecting_to_a_server_that_never_answers::<Postgres>().await
}
