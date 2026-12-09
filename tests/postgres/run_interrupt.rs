//! A second Ctrl+C during a run on Postgres, from the scenarios in
//! `tests/scenarios/run_interrupt.rs`.

use anyhow::Result;

use super::scenarios::run_interrupt;
use super::support::Postgres;

#[tokio::test(flavor = "multi_thread")]
async fn a_second_ctrl_c_exits_with_130_once_every_row_is_read() -> Result<()> {
    run_interrupt::a_second_ctrl_c_exits_with_130_once_every_row_is_read::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_ctrl_c_exits_with_130_while_the_source_is_read() -> Result<()> {
    run_interrupt::a_second_ctrl_c_exits_with_130_while_the_source_is_read::<Postgres>().await
}
