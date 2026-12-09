//! Writes a sample straight into a MySQL target. The scenarios both databases share are in
//! `tests/scenarios/target.rs`.

use std::time::Duration;

use anyhow::{Context, Result};
use mysql_async::prelude::Queryable;
use tapas::report::{Values, render};
use tapas::{Config, Options, Output, Plan};

use super::scenarios::{Database, target, wait_for};
use super::support::{MySql, connect, recreate, url};

#[tokio::test(flavor = "multi_thread")]
async fn writes_straight_into_a_target_database() -> Result<()> {
    target::writes_straight_into_a_target_database::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_to_write_into_the_source_however_its_url_is_spelled() -> Result<()> {
    target::refuses_to_write_into_the_source_however_its_url_is_spelled::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_source_that_wont_say_what_it_is_is_told_from_the_target_by_its_url() -> Result<()> {
    target::a_source_that_wont_say_what_it_is_is_told_from_the_target_by_its_url::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_explicit_output_writes_the_file_whatever_target_the_environment_holds() -> Result<()> {
    target::an_explicit_output_writes_the_file_whatever_target_the_environment_holds::<MySql>()
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn says_why_the_target_refused_a_statement() -> Result<()> {
    target::says_why_the_target_refused_a_statement::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn debug_shows_the_row_the_target_refused() -> Result<()> {
    target::debug_shows_the_row_the_target_refused::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_duplicate_key_shows_its_value_only_with_debug() -> Result<()> {
    target::a_duplicate_key_shows_its_value_only_with_debug::<MySql>().await
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_rolls_back_the_target_and_closes_its_connection() -> Result<()> {
    target::ctrl_c_rolls_back_the_target_and_closes_its_connection::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn fails_at_once_when_the_target_drops_the_connection_mid_run() -> Result<()> {
    target::fails_at_once_when_the_target_drops_the_connection_mid_run::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_commits_nothing_it_still_had_queued() -> Result<()> {
    target::a_failed_run_commits_nothing_it_still_had_queued::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_insert_over_max_allowed_packet_says_to_send_fewer_rows() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let mut connection = connect(&base).await?;
    for database in ["tapas_packet_source", "tapas_packet_target"] {
        recreate(&mut connection, database).await?;
        connection
            .query_drop(format!(
                "CREATE TABLE {database}.users (id BIGINT PRIMARY KEY, name VARCHAR(255))"
            ))
            .await?;
    }
    connection
        .query_drop(
            "INSERT INTO tapas_packet_source.users VALUES (1, REPEAT('a', 255)), \
             (2, REPEAT('b', 255)), (3, REPEAT('c', 255)), (4, REPEAT('d', 255)), \
             (5, REPEAT('e', 255))",
        )
        .await?;
    // The client refuses a packet over its limit, which the URL sets as low as it goes. With
    // --debug, the rows aren't run again on the connection the refusal closed.
    for debug in [false, true] {
        let config: Config = "samplers:\n  - table: users\n    limit: all\n".parse()?;
        let target = Output::Database(format!(
            "{base}/tapas_packet_target?max_allowed_packet=1024"
        ));
        let error = tapas::command::run(
            Plan::try_new(config, None)?,
            &format!("{base}/tapas_packet_source"),
            1,
            &target,
            Options {
                debug,
                ..Options::default()
            },
        )
        .await
        .expect_err("five wide rows don't fit in 1024 bytes");
        let message = render(&error, Values::Hidden);
        let server = base.rsplit('@').next().expect("the URL has a host");
        assert!(
            message.starts_with(&format!(
                "Error: writing users to the target (mysql://{server}/tapas_packet_target)\n"
            )),
            "debug {debug}: {message}"
        );
        assert_eq!(
            message
                .matches("Packet is larger than max_allowed_packet")
                .count(),
            1,
            "debug {debug}: {message}"
        );
        assert!(
            !message.contains("Connection to the server is closed"),
            "debug {debug}: {message}"
        );
        assert!(
            message.contains(
                "\nhint: put fewer rows in each INSERT: `batch_rows: 50` for that table, or \
                 --batch-rows, or raise max_allowed_packet on the target"
            ),
            "debug {debug}: {message}"
        );
    }

    connection
        .query_drop("DROP DATABASE tapas_packet_source; DROP DATABASE tapas_packet_target")
        .await?;
    connection.disconnect().await?;
    Ok(())
}

/// Takes about 15 seconds: the source's query has to wait more than ten seconds for the target
/// before its connection is killed, which is when the hint blames the target.
#[tokio::test(flavor = "multi_thread")]
async fn a_source_lost_while_it_waited_for_the_target_blames_the_target() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let (source, target) = ("tapas_stall_source", "tapas_stall_target");
    let users = "CREATE TABLE users (id BIGINT PRIMARY KEY, name TEXT);";
    // 40 MB of rows: far more than the writer's queue and the sockets' buffers hold, so the
    // source is still sending when its session is killed.
    let mut connection = MySql::create(
        &base,
        source,
        &format!(
            "{users} INSERT INTO users SELECT i, REPEAT('a', 1000) FROM {};",
            MySql::series(40000)
        ),
    )
    .await?;
    MySql::create(&base, target, users).await?;

    // Another session holds an uncommitted user 1, so the writer's first INSERT waits for it,
    // its queue fills, and the query waits for room.
    let mut blocker = MySql::connect(&format!("{base}/{target}")).await?;
    blocker
        .execute("START TRANSACTION; INSERT INTO users VALUES (1, 'held')")
        .await?;

    let config: Config = "samplers:\n  - table: users\n    limit: all\n".parse()?;
    let plan = Plan::try_new(config, None)?;
    let source_url = format!("{base}/{source}");
    let output = Output::Database(format!("{base}/{target}"));
    let options = Options {
        batch_rows: 1,
        ..Options::default()
    };
    let run =
        tokio::spawn(
            async move { tapas::command::run(plan, &source_url, 1, &output, options).await },
        );

    wait_for(&mut connection, &MySql::lock_waits(target), |waiting| {
        waiting > 0
    })
    .await?;
    tokio::time::sleep(Duration::from_secs(11)).await;
    connection.end_sessions(source, None).await?;
    blocker.execute("ROLLBACK").await?;

    let finished = tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .context("tapas hung after the source closed its connection")??;
    let message = render(&finished.expect_err("the source went away"), Values::Hidden);
    let server = base.rsplit('@').next().expect("the URL has a host");
    assert!(
        message.starts_with(&format!(
            "Error: lost the connection to the source (mysql://{server}/{source}) while reading \
             users\n"
        )),
        "{message}"
    );
    assert!(
        message.contains("\nhint: before this, the query waited 1")
            && message.contains("s at once for the target to take its rows."),
        "blames the wait for the target: {message}"
    );

    drop((blocker, connection));
    MySql::drop_database(&base, source).await?;
    MySql::drop_database(&base, target).await
}
