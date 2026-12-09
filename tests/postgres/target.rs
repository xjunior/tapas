//! Writes a sample straight into a Postgres target.

use std::process::{Command, Stdio};
use std::time::Duration;
use std::{env, fs, process};

use anyhow::{Context, Result};
use tapas::{Config, Options, Output, Plan, Since};

use super::scenarios::tapas_command;
use super::support::{
    SAMPLERS, assert_references_hold, connect, count, create_databases, drop_databases, scalar,
    url, wait_for,
};

#[tokio::test(flavor = "multi_thread")]
async fn writes_straight_into_a_postgres_target() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let databases = ["tapas_pg_target_source", "tapas_pg_target_target"];
    let admin = create_databases(&base, databases).await?;
    let source_url = format!("{base}/{}", databases[0]);
    let config: Config = format!(
        "{SAMPLERS}
sanitize:
  tables:
    users:
      displayName: {{ template: \"user_{{id}}\" }}
      token: null
"
    )
    .parse()?;
    let plan = Plan::try_new(config, Some(Since::Ever))?;

    let error = tapas::command::run(
        plan.clone(),
        &source_url,
        2,
        &Output::Database(source_url.clone()),
        Options::default(),
    )
    .await
    .expect_err("tapas refuses to write into its source");
    assert!(error.to_string().contains("source"), "{error}");

    let rows_written = tapas::command::run(
        plan,
        &source_url,
        2,
        &Output::Database(format!("{base}/{}", databases[1])),
        Options::default(),
    )
    .await?;
    assert_eq!(rows_written["users"], 30);
    assert_eq!(rows_written["orders"], 90, "--since ever keeps every order");

    let target = connect(&format!("{base}/{}", databases[1])).await?;
    for (table, expected) in [("countries", "5"), ("users", "30"), ("orders", "90")] {
        let found = scalar(&target, &format!("SELECT count(*) FROM {table}")).await?;
        assert_eq!(found, expected, "{table}");
    }
    assert_references_hold(&target).await?;
    let unsanitized = scalar(
        &target,
        r#"SELECT count(*) FROM users WHERE "displayName" <> 'user_' || id OR token IS NOT NULL"#,
    )
    .await?;
    assert_eq!(unsanitized, "0", "every user's name and token is replaced");
    let new_user = scalar(
        &target,
        "INSERT INTO users (admin) VALUES (false) RETURNING id",
    )
    .await?;
    assert_eq!(
        new_user, "301",
        "the target's sequences moved past the copied ids"
    );

    drop(target);
    drop_databases(&admin, databases).await?;
    Ok(())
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
    let message = tapas::report::render(&error);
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
async fn says_why_the_target_refused_a_statement() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let databases = ["tapas_pg_refused_source", "tapas_pg_refused_target"];
    let admin = create_databases(&base, databases).await?;
    // As after a migration the target hasn't run. One row per statement makes extraction still
    // be sending when the target refuses the first one.
    connect(&format!("{base}/{}", databases[1]))
        .await?
        .batch_execute("ALTER TABLE orders DROP COLUMN total")
        .await?;
    let config: Config = "samplers:\n  - table: orders\n    limit: all\n".parse()?;
    let plan = Plan::try_new(config, None)?;
    let source_url = format!("{base}/{}", databases[0]);
    let target = Output::Database(format!("{base}/{}", databases[1]));
    let options = Options {
        batch_rows: 1,
        ..Options::default()
    };

    let error = tapas::command::run(plan.clone(), &source_url, 2, &target, options)
        .await
        .expect_err("the target has no total column");
    let message = format!("{error:#}");
    assert!(
        message.contains(r#"INSERT INTO "orders" ("id", "user_id", "total", "placed_at")"#),
        "names the statement: {message}"
    );
    assert!(
        message.contains(r#"column "total" of relation "orders" does not exist"#),
        "gives the target's reason: {message}"
    );
    assert!(
        message.contains("VALUES …") && !message.contains("VALUES\n('"),
        "keeps the values out without debug: {message}"
    );

    let debug = Options {
        debug: true,
        ..options
    };
    let error = tapas::command::run(plan, &source_url, 2, &target, debug)
        .await
        .expect_err("the target has no total column");
    let message = format!("{error:#}");
    assert!(
        message.contains("OVERRIDING SYSTEM VALUE VALUES\n('"),
        "shows the refused statement's values with debug: {message}"
    );

    drop_databases(&admin, databases).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn debug_shows_the_row_the_target_refused() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let databases = ["tapas_pg_row_source", "tapas_pg_row_target"];
    let admin = create_databases(&base, databases).await?;
    // Orders total 9.5, 19 or 28.5, and the target only takes the first two.
    connect(&format!("{base}/{}", databases[1]))
        .await?
        .batch_execute("ALTER TABLE orders ADD CONSTRAINT small CHECK (total < 28)")
        .await?;
    let config: Config = "samplers:\n  - table: orders\n    limit: all\n".parse()?;

    let error = tapas::command::run(
        Plan::try_new(config, None)?,
        &format!("{base}/{}", databases[0]),
        2,
        &Output::Database(format!("{base}/{}", databases[1])),
        Options {
            debug: true,
            ..Options::default()
        },
    )
    .await
    .expect_err("the target refuses totals of 28 and over");
    let message = format!("{error:#}");
    assert!(
        message.contains("OVERRIDING SYSTEM VALUE VALUES\n('") && message.contains("'28.5'"),
        "shows the refused row: {message}"
    );
    assert!(
        !message.contains("),\n("),
        "leaves out the rows the target took: {message}"
    );
    assert!(
        message.contains(r#"violates check constraint "small""#),
        "gives the target's reason: {message}"
    );

    drop_databases(&admin, databases).await?;
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_rolls_back_the_target_and_closes_its_connection() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let databases = ["tapas_pg_interrupt_source", "tapas_pg_interrupt_target"];
    let admin = create_databases(&base, databases).await?;

    // Another session holds an uncommitted country 3, so tapas's INSERT waits for it.
    let blocker = connect(&format!("{base}/{}", databases[1])).await?;
    blocker
        .batch_execute("BEGIN; INSERT INTO countries VALUES (3, 'XX')")
        .await?;

    let config = env::temp_dir().join(format!("tapas-pg-interrupt-{}.yml", process::id()));
    fs::write(&config, "samplers:\n  - table: countries\n    limit: all\n")?;
    let tapas = tapas_command()
        .arg(&config)
        .args(["--source", &format!("{base}/{}", databases[0])])
        .args(["--target", &format!("{base}/{}", databases[1])])
        .stderr(Stdio::piped())
        .spawn()?;

    // Only this test's target: another test's lock wait would send the signal too early.
    let waiting = format!(
        "SELECT COUNT(*) FROM pg_stat_activity WHERE datname = '{}' AND wait_event_type = 'Lock'",
        databases[1]
    );
    wait_for(&admin, &waiting, |waiting| waiting > 0).await?;
    let signalled = Command::new("kill")
        .args(["-INT", &tapas.id().to_string()])
        .status()?;
    assert!(signalled.success(), "kill sends the signal");
    // Let tapas see the signal, then free the statement it is stuck on.
    tokio::time::sleep(Duration::from_millis(300)).await;
    blocker.batch_execute("ROLLBACK").await?;
    drop(blocker);

    let output = tokio::task::spawn_blocking(move || tapas.wait_with_output()).await??;
    fs::remove_file(&config)?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "tapas exits with an error instead of dying to the signal: {stderr}"
    );
    assert!(
        stderr.contains(
            "Error: interrupted by Ctrl+C; the target rolled back everything: no table had \
             committed before the run stopped"
        ),
        "says why it stopped and what was kept: {stderr}"
    );

    let target = connect(&format!("{base}/{}", databases[1])).await?;
    assert_eq!(
        scalar(&target, "SELECT count(*) FROM countries").await?,
        "0"
    );
    drop(target);
    wait_for(
        &admin,
        &format!(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = '{}'",
            databases[1]
        ),
        |open| open == 0,
    )
    .await
    .context("tapas left its connection to the target open")?;

    drop_databases(&admin, databases).await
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
    let message = tapas::report::render(&error);
    assert!(
        message.contains("FATAL: terminating connection due to idle-in-transaction timeout"),
        "gives the server's reason, not just that the connection closed: {message}"
    );
    assert!(
        message.contains(
            "\nhint: tapas keeps a transaction open on the target while it waits for the other \
             side, and its idle_in_transaction_session_timeout ended it. Raise it for tapas's \
             user, for example ALTER ROLE <user> SET idle_in_transaction_session_timeout = 0"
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

    let waiting = format!(
        "SELECT COUNT(*) FROM pg_stat_activity WHERE datname = '{}' AND wait_event_type = 'Lock'",
        databases[1]
    );
    wait_for(&admin, &waiting, |waiting| waiting > 0).await?;
    tokio::time::sleep(Duration::from_secs(11)).await;
    blocker.batch_execute("ROLLBACK").await?;

    let finished = tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .context("tapas hung")??;
    let message = tapas::report::render(&finished.expect_err("the source cancels the query"));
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

    drop(blocker);
    drop_databases(&admin, databases).await?;
    Ok(())
}

/// Once the run fails, the writer runs nothing it still has queued: not the rows, and not the
/// commit of a table that finished before the failure but waited behind a slow statement.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_commits_nothing_it_still_had_queued() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let databases = ["tapas_pg_stop_source", "tapas_pg_stop_target"];
    let admin = create_databases(&base, databases).await?;
    let tables = "CREATE TABLE early (id bigint PRIMARY KEY);
                  CREATE TABLE queued (id bigint PRIMARY KEY, early_id bigint);
                  CREATE TABLE sleeper (id bigint PRIMARY KEY);";
    for database in databases {
        connect(&format!("{base}/{database}"))
            .await?
            .batch_execute(tables)
            .await?;
    }
    connect(&format!("{base}/{}", databases[0]))
        .await?
        .batch_execute(
            "INSERT INTO early VALUES (1), (2), (3);
             INSERT INTO queued VALUES (1, 1), (2, 1), (3, 2), (4, 3), (5, 3);
             INSERT INTO sleeper VALUES (1);",
        )
        .await?;
    // Another session holds an uncommitted queued 1, so the writer waits on it once early has
    // committed, while the rest of queued and its commit wait in the queue behind it.
    let blocker = connect(&format!("{base}/{}", databases[1])).await?;
    blocker
        .batch_execute("BEGIN; INSERT INTO queued VALUES (1, 0)")
        .await?;

    // sleeper's query sits in the source until it is terminated: the failure.
    let config: Config = "samplers:
  - table: early
    limit: all
  - table: queued
    of:
      early_id: early.id
  - table: sleeper
    where: (SELECT 1 FROM pg_sleep(60)) = 1
    limit: all
"
    .parse()?;
    let plan = Plan::try_new(config, None)?;
    let source = format!("{base}/{}", databases[0]);
    let target = Output::Database(format!("{base}/{}", databases[1]));
    let options = Options {
        batch_rows: 1,
        ..Options::default()
    };
    let run =
        tokio::spawn(async move { tapas::command::run(plan, &source, 3, &target, options).await });

    let waiting = format!(
        "SELECT COUNT(*) FROM pg_stat_activity WHERE datname = '{}' AND wait_event_type = 'Lock'",
        databases[1]
    );
    wait_for(&admin, &waiting, |waiting| waiting > 0).await?;
    // Let queued finish reading, so its commit is queued too.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let terminated = scalar(
        &admin,
        &format!(
            "SELECT COUNT(pg_terminate_backend(pid)) FROM pg_stat_activity \
             WHERE datname = '{}' AND query LIKE '%pg_sleep(60)%' AND pid <> pg_backend_pid()",
            databases[0]
        ),
    )
    .await?;
    assert_eq!(terminated, "1", "sleeper's query runs");
    // Let tapas see the failure, then free the statement the writer is stuck on.
    tokio::time::sleep(Duration::from_secs(2)).await;
    blocker.batch_execute("ROLLBACK").await?;

    let finished = tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .context("tapas hung after the source failed")??;
    let message = tapas::report::render(&finished.expect_err("the source failed"));
    assert!(
        message.starts_with("Error: lost the connection to the source (postgres://")
            && message.contains(") while reading sleeper\n"),
        "the source's failure, not the output's: {message}"
    );
    let written = connect(&format!("{base}/{}", databases[1])).await?;
    assert_eq!(
        count(&written, "early").await?,
        "3",
        "early committed before the failure, so it stays"
    );
    assert_eq!(
        count(&written, "queued").await?,
        "0",
        "queued's commit waited in the queue when the run failed, so it never ran"
    );

    drop((blocker, written));
    drop_databases(&admin, databases).await?;
    Ok(())
}
