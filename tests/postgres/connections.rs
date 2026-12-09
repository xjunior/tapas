//! How tapas connects to Postgres, from the scenarios in `tests/scenarios/connections.rs`.

use anyhow::Result;

use super::scenarios::connections;
use super::support::Postgres;

#[tokio::test(start_paused = true)]
async fn gives_up_connecting_to_a_server_that_never_answers() -> Result<()> {
    connections::gives_up_connecting_to_a_server_that_never_answers::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_run_gets_the_session_timeouts_it_needs() -> Result<()> {
    connections::a_long_run_gets_the_session_timeouts_it_needs::<Postgres>().await
}
