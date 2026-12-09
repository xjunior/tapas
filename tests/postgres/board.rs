//! The activity follows a run into a Postgres target: the writer reports the rows it ran for each
//! sampler and when it commits.

use std::sync::Arc;
use std::time::Instant;

use anyhow::Result;
use tapas::output::Transaction;
use tapas::progress::activity::Commits;
use tapas::progress::board::Board;
use tapas::{Config, Options, Output, Plan};

use super::RERUN_SAMPLERS;
use super::support::{create_databases, drop_databases, url};

#[tokio::test(flavor = "multi_thread")]
async fn the_activity_counts_the_rows_the_writer_ran_and_says_when_a_target_commits() -> Result<()>
{
    let Some(base) = url() else {
        return Ok(());
    };
    for (name, transaction, commits) in [
        ("table", Transaction::Table, Commits::PerTable),
        ("run", Transaction::Run, Commits::AtTheEnd),
    ] {
        let source = format!("tapas_pg_activity_{name}_source");
        let target = format!("tapas_pg_activity_{name}_target");
        let databases = [source.as_str(), target.as_str()];
        let admin = create_databases(&base, databases).await?;

        let plan = Plan::try_new(RERUN_SAMPLERS.parse::<Config>()?, None)?;
        let board = Arc::new(Board::new_with_samplers(plan.samplers.len()));
        let options = Options {
            transaction,
            ..Options::default()
        };
        tapas::command::run_with_board(
            plan,
            &format!("{base}/{source}"),
            2,
            &Output::Database(format!("{base}/{target}")),
            options,
            Some(Arc::clone(&board)),
        )
        .await?;

        let seen = board.activity().snapshot(Instant::now());
        // In plan order: the countries, the 10 users asked for, their 90 orders, and the 20
        // managers the cycle brings.
        assert_eq!(
            seen.landed,
            [5, 10, 90, 20],
            "{name}: the rows the writer ran for each table: {seen:?}"
        );
        let handed_over: Vec<u64> = board
            .snapshot()
            .iter()
            .map(|sampler| sampler.written)
            .collect();
        assert_eq!(
            seen.landed, handed_over,
            "{name}: every row the extraction handed over landed: {seen:?}"
        );
        assert_eq!(seen.writer.commits, commits, "{name}: {seen:?}");
        assert!(
            seen.writer.last_commit.is_some(),
            "{name}: the target committed: {seen:?}"
        );
        assert_eq!(
            seen.writer.busy, None,
            "{name}: the writer ends idle: {seen:?}"
        );

        drop_databases(&admin, databases).await?;
    }
    Ok(())
}
