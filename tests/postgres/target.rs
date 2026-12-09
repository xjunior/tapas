//! Writes a sample straight into a Postgres target. The scenarios both databases share are in
//! `tests/scenarios/target.rs`.

use std::time::Duration;

use anyhow::{Context, Result};
use tapas::{Config, Options, Output, Plan, Since};

use super::scenarios::{Database, target, wait_for};
use super::support::{Postgres, SAMPLERS, connect, create_databases, drop_databases, url};

/// MySQL's `writes_straight_into_a_target_database`.
#[tokio::test(flavor = "multi_thread")]
async fn writes_straight_into_a_postgres_target() -> Result<()> {
    target::writes_straight_into_a_target_database::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_to_write_into_the_source_however_its_url_is_spelled() -> Result<()> {
    target::refuses_to_write_into_the_source_however_its_url_is_spelled::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_source_that_wont_say_what_it_is_is_told_from_the_target_by_its_url() -> Result<()> {
    target::a_source_that_wont_say_what_it_is_is_told_from_the_target_by_its_url::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_explicit_output_writes_the_file_whatever_target_the_environment_holds() -> Result<()> {
    target::an_explicit_output_writes_the_file_whatever_target_the_environment_holds::<Postgres>()
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn says_why_the_target_refused_a_statement() -> Result<()> {
    target::says_why_the_target_refused_a_statement::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn debug_shows_the_row_the_target_refused() -> Result<()> {
    target::debug_shows_the_row_the_target_refused::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_duplicate_key_shows_its_value_only_with_debug() -> Result<()> {
    target::a_duplicate_key_shows_its_value_only_with_debug::<Postgres>().await
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_rolls_back_the_target_and_closes_its_connection() -> Result<()> {
    target::ctrl_c_rolls_back_the_target_and_closes_its_connection::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn fails_at_once_when_the_target_drops_the_connection_mid_run() -> Result<()> {
    target::fails_at_once_when_the_target_drops_the_connection_mid_run::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_commits_nothing_it_still_had_queued() -> Result<()> {
    target::a_failed_run_commits_nothing_it_still_had_queued::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn says_what_a_target_user_needs_to_skip_foreign_key_checks() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let databases = ["tapas_pg_role_source", "tapas_pg_role_target"];
    let admin = create_databases(&base, databases).await?;
    admin
        .batch_execute(
            "DROP ROLE IF EXISTS tapas_writer; \
             CREATE ROLE tapas_writer LOGIN PASSWORD 'writer'",
        )
        .await?;
    connect(&format!("{base}/{}", databases[1]))
        .await?
        .batch_execute(
            "GRANT ALL ON ALL TABLES IN SCHEMA public TO tapas_writer; \
             GRANT ALL ON ALL SEQUENCES IN SCHEMA public TO tapas_writer",
        )
        .await?;
    let (_, server) = base
        .rsplit_once('@')
        .context("the URL names a user, who can create databases")?;
    let target = Output::Database(format!(
        "postgres://tapas_writer:writer@{server}/{}",
        databases[1]
    ));
    let source_url = format!("{base}/{}", databases[0]);
    let plan = Plan::try_new(SAMPLERS.parse()?, Some(Since::Ever))?;

    let error = tapas::command::run(plan.clone(), &source_url, 2, &target, Options::default())
        .await
        .expect_err("an ordinary user can't skip foreign key checks");
    let message = tapas::report::render(&error, tapas::report::Values::Hidden);
    assert!(
        message.starts_with(&format!(
            "Error: setting up the target (postgres://{server}/{})\n",
            databases[1]
        )),
        "{message}"
    );
    assert!(
        message.ends_with(
            "\nhint: skipping the target's foreign key checks takes a superuser, or on Postgres 15 \
             and later, GRANT SET ON PARAMETER session_replication_role TO the user"
        ),
        "{message}"
    );

    admin
        .batch_execute("GRANT SET ON PARAMETER session_replication_role TO tapas_writer")
        .await?;
    let rows_written =
        tapas::command::run(plan, &source_url, 2, &target, Options::default()).await?;
    assert_eq!(rows_written["users"], 30, "the grant is enough");

    drop_databases(&admin, databases).await?;
    admin
        .batch_execute(
            "REVOKE SET ON PARAMETER session_replication_role FROM tapas_writer; \
             DROP ROLE tapas_writer",
        )
        .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn says_why_the_target_ended_an_idle_transaction() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let databases = ["tapas_pg_idle_source", "tapas_pg_idle_target"];
    let admin = create_databases(&base, databases).await?;

    // The target waits in its transaction longer than its idle timeout for the slow source.
    let config: Config =
        "samplers:\n  - table: users\n    limit: all\n    where: id <= 2 AND pg_sleep(1) IS NOT NULL\n"
            .parse()?;
    let target = Output::Database(format!(
        "{base}/{}?options=-c%20idle_in_transaction_session_timeout%3D500",
        databases[1]
    ));
    let error = tapas::command::run(
        Plan::try_new(config, None)?,
        &format!("{base}/{}", databases[0]),
        1,
        &target,
        Options::default(),
    )
    .await
    .expect_err("the target ends the idle transaction");
    let message = tapas::report::render(&error, tapas::report::Values::Hidden);
    assert!(
        message.contains("FATAL: terminating connection due to idle-in-transaction timeout"),
        "gives the server's reason, not just that the connection closed: {message}"
    );
    assert!(
        message.contains(
            "\nhint: tapas keeps a transaction open on the target while it waits for the other \
             side, and the idle_in_transaction_session_timeout the target URL sets ended it. \
             Raise it there, or leave it out and tapas turns it off"
        ),
        "{message}"
    );
    assert!(
        message.contains(&format!(
            "the target (postgres://{}/{})",
            base.rsplit('@').next().expect("the URL has a host"),
            databases[1]
        )),
        "{message}"
    );

    drop_databases(&admin, databases).await?;
    Ok(())
}

/// Takes about 15 seconds: the source's query has to wait more than ten seconds for the target,
/// past its statement_timeout, before the hint blames the target.
#[tokio::test(flavor = "multi_thread")]
async fn a_source_statement_timeout_after_waiting_for_the_target_blames_the_target() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let databases = ["tapas_pg_stall_source", "tapas_pg_stall_target"];
    let admin = create_databases(&base, databases).await?;
    for database in databases {
        connect(&format!("{base}/{database}"))
            .await?
            .batch_execute("CREATE TABLE wide (id bigint PRIMARY KEY, body text)")
            .await?;
    }
    // 40 MB of rows: far more than the writer's queue and the sockets' buffers hold, so the
    // source is still sending when its statement_timeout passes.
    connect(&format!("{base}/{}", databases[0]))
        .await?
        .batch_execute(
            "INSERT INTO wide SELECT i, repeat('a', 1000) FROM generate_series(1, 40000) i",
        )
        .await?;
    // Another session holds an uncommitted row 1, so the writer's first INSERT waits for it.
    let blocker = connect(&format!("{base}/{}", databases[1])).await?;
    blocker
        .batch_execute("BEGIN; INSERT INTO wide VALUES (1, 'held')")
        .await?;

    let config: Config = "samplers:\n  - table: wide\n    limit: all\n".parse()?;
    let plan = Plan::try_new(config, None)?;
    let source = format!(
        "{base}/{}?options=-c%20statement_timeout%3D2000",
        databases[0]
    );
    let target = Output::Database(format!("{base}/{}", databases[1]));
    let options = Options {
        batch_rows: 1,
        ..Options::default()
    };
    let run =
        tokio::spawn(async move { tapas::command::run(plan, &source, 1, &target, options).await });

    let mut server = Postgres::connect(&format!("{base}/postgres")).await?;
    wait_for(
        &mut server,
        &Postgres::lock_waits(databases[1]),
        |waiting| waiting > 0,
    )
    .await?;
    tokio::time::sleep(Duration::from_secs(11)).await;
    blocker.batch_execute("ROLLBACK").await?;

    let finished = tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .context("tapas hung")??;
    let message = tapas::report::render(
        &finished.expect_err("the source cancels the query"),
        tapas::report::Values::Hidden,
    );
    assert!(
        message.contains("canceling statement due to statement timeout"),
        "{message}"
    );
    assert!(
        message.contains(
            "\nhint: the source cancelled the query after its statement_timeout, and it had \
             waited 1"
        ),
        "blames the wait for the target: {message}"
    );

    drop((blocker, server));
    drop_databases(&admin, databases).await?;
    Ok(())
}
