//! The progress board and the activity on Postgres, from the scenarios in `tests/scenarios/board.rs`.

use anyhow::Result;

use super::scenarios::board;
use super::support::Postgres;

#[tokio::test(flavor = "multi_thread")]
async fn the_board_counts_every_sampler_and_the_rows_it_wrote() -> Result<()> {
    board::the_board_counts_every_sampler_and_the_rows_it_wrote::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cycle_reports_its_rounds_and_ends_done() -> Result<()> {
    board::a_cycle_reports_its_rounds_and_ends_done::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_activity_shows_a_query_while_the_source_holds_it_and_none_once_the_run_is_over()
-> Result<()> {
    board::the_activity_shows_a_query_while_the_source_holds_it_and_none_once_the_run_is_over::<
        Postgres,
    >()
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_activity_counts_the_rows_the_writer_ran_and_says_when_a_target_commits() -> Result<()>
{
    board::the_activity_counts_the_rows_the_writer_ran_and_says_when_a_target_commits::<Postgres>()
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_heartbeat_names_the_writer_until_the_output_finishes() -> Result<()> {
    board::the_heartbeat_names_the_writer_until_the_output_finishes::<Postgres>().await
}
