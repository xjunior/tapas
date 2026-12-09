//! Re-runs onto a Postgres target that already has some of the sample, from the scenarios in
//! `tests/scenarios/rerun.rs`.

use anyhow::Result;

use super::scenarios::rerun;
use super::support::Postgres;

/// MySQL's `a_rerun_onto_the_same_target_adds_nothing`.
#[tokio::test(flavor = "multi_thread")]
async fn a_rerun_onto_the_same_target_adds_nothing_and_a_table_without_a_key_repeats() -> Result<()>
{
    rerun::a_rerun_onto_the_same_target_adds_nothing::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn skip_keeps_the_targets_row_and_update_overwrites_it() -> Result<()> {
    rerun::skip_keeps_the_targets_row_and_update_overwrites_it::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conflict_does_not_hide_other_errors() -> Result<()> {
    rerun::a_conflict_does_not_hide_other_errors::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn debug_runs_a_refused_statement_row_by_row_with_its_conflict_clause() -> Result<()> {
    rerun::debug_runs_a_refused_statement_row_by_row_with_its_conflict_clause::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_keeps_the_tables_it_finished_and_a_rerun_completes_the_sample() -> Result<()>
{
    rerun::a_failed_run_keeps_the_tables_it_finished_and_a_rerun_completes_the_sample::<Postgres>()
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cycle_commits_all_its_tables_at_once() -> Result<()> {
    rerun::a_cycle_commits_all_its_tables_at_once::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_keeps_its_finished_tables_without_being_told_to() -> Result<()> {
    rerun::a_failed_run_keeps_its_finished_tables_without_being_told_to::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sql_file_with_skip_or_update_loads_onto_rows_that_exist() -> Result<()> {
    rerun::a_sql_file_with_skip_or_update_loads_onto_rows_that_exist::<Postgres>().await
}
