//! Ctrl+C during `tapas sanitize` on Postgres, from the scenarios in
//! `tests/scenarios/sanitize_interrupt.rs`.

use anyhow::Result;

use super::scenarios::sanitize_interrupt;
use super::support::Postgres;

#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_rolls_back_a_sanitize_that_commits_once() -> Result<()> {
    sanitize_interrupt::ctrl_c_rolls_back_a_sanitize_that_commits_once::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_keeps_the_tables_a_sanitize_committed() -> Result<()> {
    sanitize_interrupt::ctrl_c_keeps_the_tables_a_sanitize_committed::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_ctrl_c_stops_waiting_for_the_statement() -> Result<()> {
    sanitize_interrupt::a_second_ctrl_c_stops_waiting_for_the_statement::<Postgres>().await
}
