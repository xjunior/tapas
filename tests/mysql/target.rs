//! Writes a sample straight into a target database.

use std::process::{Command, Stdio};
use std::time::Duration;
use std::{env, fs, process};

use anyhow::{Context, Result, bail};
use mysql_async::Conn;
use mysql_async::prelude::Queryable;
use tapas::report::render;
use tapas::{Config, Options, Output, Plan};

use super::scenarios::tapas_command;
use super::support::{connect, recreate, scalar, url};

const SCHEMA: &str = r#"
CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(100));
CREATE TABLE orders (
  id BIGINT PRIMARY KEY,
  user_id BIGINT NOT NULL,
  FOREIGN KEY (user_id) REFERENCES users (id)
);
"#;

const SEED: &str = r#"
INSERT INTO users VALUES (1, 'ana'), (2, 'bo'), (3, 'cy');
INSERT INTO orders VALUES (10, 1), (20, 2), (30, 3), (31, 3);
"#;

// Orders come first and bring their users, so the target sees orders before users.
const SAMPLERS: &str = r#"
samplers:
  - table: orders
    limit: all
    where: user_id >= 2
    deps:
      user_id: users.id
"#;

#[tokio::test(flavor = "multi_thread")]
async fn writes_straight_into_a_target_database() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };

    let mut connection = connect(&base).await?;
    for database in ["tapas_target_source", "tapas_target_target"] {
        connection.query_drop(format!(
            "DROP DATABASE IF EXISTS {database}; CREATE DATABASE {database}; USE {database}; {SCHEMA}"
        ))
        .await?;
    }
    connection
        .query_drop(format!("USE tapas_target_source; {SEED}"))
        .await?;

    let config: Config = SAMPLERS.parse()?;
    let plan = Plan::try_new(config, None)?;
    let source = format!("{base}/tapas_target_source");

    // Writing into the source is refused.
    let error = tapas::command::run(
        plan.clone(),
        &source,
        2,
        &Output::Database(source.clone()),
        Options::default(),
    )
    .await
    .expect_err("tapas refuses to write into its source");
    assert!(error.to_string().contains("source"), "{error}");

    let rows = tapas::command::run(
        plan,
        &source,
        2,
        &Output::Database(format!("{base}/tapas_target_target")),
        Options::default(),
    )
    .await?;
    assert_eq!(rows["orders"], 3);
    assert_eq!(rows["users"], 2);

    for (table, expected) in [("orders", 3), ("users", 2)] {
        let found = scalar(
            &mut connection,
            &format!("SELECT COUNT(*) FROM tapas_target_target.{table}"),
        )
        .await?;
        assert_eq!(found, expected, "{table}");
    }

    connection
        .query_drop("DROP DATABASE tapas_target_source; DROP DATABASE tapas_target_target")
        .await?;
    connection.disconnect().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_explicit_output_writes_the_file_whatever_target_the_environment_holds() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let database = "tapas_env_target_source";
    let mut connection = connect(&base).await?;
    recreate(&mut connection, database).await?;
    connection
        .query_drop(format!("USE {database}; {SCHEMA} {SEED}"))
        .await?;
    let config = env::temp_dir().join(format!("tapas-env-target-{}.yml", process::id()));
    let sample = env::temp_dir().join(format!("tapas-env-target-{}.sql", process::id()));
    fs::write(&config, SAMPLERS)?;

    let output = tapas_command()
        .arg(&config)
        .args(["--source", &format!("{base}/{database}")])
        .arg("-o")
        .arg(&sample)
        .env("TAPAS_TARGET_URL", format!("{base}/{database}"))
        .output()?;
    fs::remove_file(&config)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let sql = fs::read_to_string(&sample)?;
    fs::remove_file(&sample)?;
    assert!(sql.contains("INSERT INTO `orders`"), "{sql}");
    assert!(
        !sql.contains("ON DUPLICATE KEY"),
        "a file gets plain INSERTs, as if no target were set: {sql}"
    );

    connection
        .query_drop(format!("DROP DATABASE {database}"))
        .await?;
    connection.disconnect().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn says_why_the_target_refused_a_statement() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };

    // The target's users table lacks a column the source has, as after a migration the target
    // hasn't run. More statements than the output's channel holds make extraction still be
    // sending when the target refuses the first one.
    let mut connection = connect(&base).await?;
    connection
        .query_drop(
            "DROP DATABASE IF EXISTS tapas_refused_source; CREATE DATABASE tapas_refused_source;
             DROP DATABASE IF EXISTS tapas_refused_target; CREATE DATABASE tapas_refused_target;
             CREATE TABLE tapas_refused_source.users (id BIGINT PRIMARY KEY, name VARCHAR(100));
             CREATE TABLE tapas_refused_target.users (id BIGINT PRIMARY KEY);
             SET SESSION cte_max_recursion_depth = 1000;
             INSERT INTO tapas_refused_source.users
               WITH RECURSIVE n (id) AS (SELECT 1 UNION ALL SELECT id + 1 FROM n WHERE id < 1000)
               SELECT id, 'ana' FROM n;",
        )
        .await?;

    let config: Config = "samplers:\n  - table: users\n    limit: all\n".parse()?;
    let plan = Plan::try_new(config, None)?;
    let source_url = format!("{base}/tapas_refused_source");
    let target = Output::Database(format!("{base}/tapas_refused_target"));
    let options = Options {
        batch_rows: 1,
        ..Options::default()
    };

    let error = tapas::command::run(plan.clone(), &source_url, 2, &target, options)
        .await
        .expect_err("the target has no name column");
    let message = format!("{error:#}");
    assert!(
        message.contains("INSERT INTO `users` (`id`, `name`) VALUES"),
        "names the statement: {message}"
    );
    assert!(
        message.contains("Unknown column 'name'"),
        "gives the target's reason: {message}"
    );
    assert!(
        !message.contains("'ana'"),
        "keeps the values out without debug: {message}"
    );

    let debug = Options {
        debug: true,
        ..options
    };
    let error = tapas::command::run(plan, &source_url, 2, &target, debug)
        .await
        .expect_err("the target has no name column");
    let message = format!("{error:#}");
    assert!(
        message.contains(", 'ana')\nON DUPLICATE KEY UPDATE `id` = `id`;"),
        "shows the refused statement's values with debug: {message}"
    );

    connection
        .query_drop("DROP DATABASE tapas_refused_source; DROP DATABASE tapas_refused_target")
        .await?;
    connection.disconnect().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn debug_shows_the_row_the_target_refused() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };

    // One name is too long for the target, and all four rows go in one statement.
    let mut connection = connect(&base).await?;
    connection
        .query_drop(
            "DROP DATABASE IF EXISTS tapas_row_source; CREATE DATABASE tapas_row_source;
             DROP DATABASE IF EXISTS tapas_row_target; CREATE DATABASE tapas_row_target;
             CREATE TABLE tapas_row_source.users (id BIGINT PRIMARY KEY, name VARCHAR(100));
             CREATE TABLE tapas_row_target.users (id BIGINT PRIMARY KEY, name VARCHAR(5));
             INSERT INTO tapas_row_source.users
               VALUES (1, 'ana'), (2, 'bo'), (3, 'Maximiliana'), (4, 'di');",
        )
        .await?;

    let config: Config = "samplers:\n  - table: users\n    limit: all\n".parse()?;
    let error = tapas::command::run(
        Plan::try_new(config, None)?,
        &format!("{base}/tapas_row_source"),
        2,
        &Output::Database(format!("{base}/tapas_row_target")),
        Options {
            debug: true,
            ..Options::default()
        },
    )
    .await
    .expect_err("the target's names are too short");
    let message = format!("{error:#}");
    assert!(
        message.contains(
            "running INSERT INTO `users` (`id`, `name`) VALUES\n(3, 'Maximiliana')\n\
             ON DUPLICATE KEY UPDATE `id` = `id`;"
        ),
        "shows the refused row: {message}"
    );
    assert!(
        !message.contains("'ana'"),
        "leaves out the rows the target took: {message}"
    );
    assert!(
        message.contains("Data too long for column 'name'"),
        "gives the target's reason: {message}"
    );

    connection
        .query_drop("DROP DATABASE tapas_row_source; DROP DATABASE tapas_row_target")
        .await?;
    connection.disconnect().await?;
    Ok(())
}

/// Polls `query` until it returns a number that `done` accepts, and returns it. Fails after ten
/// seconds.
async fn wait_for(connection: &mut Conn, query: &str, done: impl Fn(u64) -> bool) -> Result<u64> {
    for _ in 0..200 {
        let value = scalar(connection, query).await?;
        if done(value) {
            return Ok(value);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    bail!("`{query}` never gave the number the test waits for")
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_rolls_back_the_target_and_closes_its_connection() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };

    let mut connection = connect(&base).await?;
    for database in ["tapas_interrupt_source", "tapas_interrupt_target"] {
        recreate(&mut connection, database).await?;
        connection
            .query_drop(format!(
                "CREATE TABLE {database}.users (id BIGINT PRIMARY KEY, name VARCHAR(100))"
            ))
            .await?;
    }
    connection
        .query_drop("INSERT INTO tapas_interrupt_source.users VALUES (1, 'ana'), (2, 'bo')")
        .await?;

    // Another session holds an uncommitted user 2, so tapas's INSERT waits for it.
    let mut blocker = connect(&base).await?;
    blocker
        .query_drop(
            "START TRANSACTION; INSERT INTO tapas_interrupt_target.users VALUES (2, 'held')",
        )
        .await?;

    let config = env::temp_dir().join(format!("tapas-interrupt-{}.yml", process::id()));
    fs::write(&config, "samplers:\n  - table: users\n    limit: all\n")?;
    let tapas = tapas_command()
        .arg(&config)
        .args(["--source", &format!("{base}/tapas_interrupt_source")])
        .args(["--target", &format!("{base}/tapas_interrupt_target")])
        .stderr(Stdio::piped())
        .spawn()?;

    // Only this test's target: another test's lock wait would send the signal too early.
    wait_for(
        &mut connection,
        "SELECT COUNT(*) FROM performance_schema.data_lock_waits w \
         JOIN performance_schema.data_locks l ON l.ENGINE_LOCK_ID = w.REQUESTING_ENGINE_LOCK_ID \
         WHERE l.OBJECT_SCHEMA = 'tapas_interrupt_target'",
        |waiting| waiting > 0,
    )
    .await?;
    let signalled = Command::new("kill")
        .args(["-INT", &tapas.id().to_string()])
        .status()?;
    assert!(signalled.success(), "kill sends the signal");
    // Let tapas see the signal, then free the statement it is stuck on.
    tokio::time::sleep(Duration::from_millis(300)).await;
    blocker.query_drop("ROLLBACK").await?;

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
    assert!(
        !stderr.contains("writing to the target"),
        "Ctrl+C isn't a write that failed: {stderr}"
    );

    assert_eq!(
        scalar(
            &mut connection,
            "SELECT COUNT(*) FROM tapas_interrupt_target.users"
        )
        .await?,
        0,
        "nothing was kept"
    );
    wait_for(
        &mut connection,
        "SELECT COUNT(*) FROM information_schema.processlist WHERE db = 'tapas_interrupt_target'",
        |open| open == 0,
    )
    .await
    .context("tapas left its connection to the target open")?;

    blocker.disconnect().await?;
    connection
        .query_drop("DROP DATABASE tapas_interrupt_source; DROP DATABASE tapas_interrupt_target")
        .await?;
    connection.disconnect().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn fails_at_once_when_the_target_drops_the_connection_mid_run() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };

    // The source answers slowly, one row at a time, so its query still has about a minute of
    // rows to send when the target's connection goes away. The rows are wide, so the server's
    // network buffer fills, and rows keep coming, every second or two.
    let mut connection = connect(&base).await?;
    for database in ["tapas_dropped_source", "tapas_dropped_target"] {
        recreate(&mut connection, database).await?;
        connection
            .query_drop(format!(
                "CREATE TABLE {database}.users (id BIGINT PRIMARY KEY, name VARCHAR(255))"
            ))
            .await?;
    }
    connection
        .query_drop(
            "SET SESSION cte_max_recursion_depth = 3000;
             INSERT INTO tapas_dropped_source.users
               WITH RECURSIVE n (id) AS (SELECT 1 UNION ALL SELECT id + 1 FROM n WHERE id < 3000)
               SELECT id, REPEAT('a', 200) FROM n;",
        )
        .await?;

    let config: Config =
        "samplers:\n  - table: users\n    limit: all\n    where: SLEEP(0.02) = 0\n".parse()?;
    let plan = Plan::try_new(config, None)?;
    let source_url = format!("{base}/tapas_dropped_source");
    let target = Output::Database(format!("{base}/tapas_dropped_target"));
    let options = Options {
        batch_rows: 10,
        ..Options::default()
    };
    let run =
        tokio::spawn(
            async move { tapas::command::run(plan, &source_url, 2, &target, options).await },
        );

    // Once the target has a session and some statements to run, close it from the server's side.
    let processes = "SELECT COUNT(*) FROM information_schema.processlist \
                     WHERE db = 'tapas_dropped_target'";
    wait_for(&mut connection, processes, |open| open > 0).await?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let ids: Vec<u64> = connection
        .query("SELECT id FROM information_schema.processlist WHERE db = 'tapas_dropped_target'")
        .await?;
    for id in ids {
        connection.query_drop(format!("KILL {id}")).await?;
    }

    let finished = tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .context("tapas hung after the target closed its connection")??;
    let message = render(&finished.expect_err("the target went away"));
    assert!(
        message.starts_with(&format!(
            "Error: lost the connection to the target (mysql://{}/tapas_dropped_target) while \
             writing users\n",
            base.rsplit('@').next().expect("the URL has a host")
        )),
        "says the target's connection closed: {message}"
    );
    assert!(!message.contains(&base), "no user or password: {message}");
    assert!(
        message.ends_with(
            "\n\nhint: the target server, or something between, closed the connection: a KILL, a \
             restart or a network drop. Check the target's error log\n\
             hint: the target rolled back everything: no table had committed before the run \
             stopped"
        ),
        "says what to check and what was kept: {message}"
    );

    // The source still sends the rest of the cut-off query, which would hold up the DROP.
    let ids: Vec<u64> = connection
        .query("SELECT id FROM information_schema.processlist WHERE db = 'tapas_dropped_source'")
        .await?;
    for id in ids {
        connection.query_drop(format!("KILL {id}")).await?;
    }
    connection
        .query_drop("DROP DATABASE tapas_dropped_source; DROP DATABASE tapas_dropped_target")
        .await?;
    connection.disconnect().await?;
    Ok(())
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
        let message = render(&error);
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
    let mut connection = connect(&base).await?;
    for database in [source, target] {
        recreate(&mut connection, database).await?;
        connection
            .query_drop(format!(
                "CREATE TABLE {database}.users (id BIGINT PRIMARY KEY, name TEXT)"
            ))
            .await?;
    }
    // 40 MB of rows: far more than the writer's queue and the sockets' buffers hold, so the
    // source is still sending when its session is killed.
    connection
        .query_drop(format!(
            "SET SESSION cte_max_recursion_depth = 40000;
             INSERT INTO {source}.users
               WITH RECURSIVE n (id) AS (SELECT 1 UNION ALL SELECT id + 1 FROM n WHERE id < 40000)
               SELECT id, REPEAT('a', 1000) FROM n;"
        ))
        .await?;

    // Another session holds an uncommitted user 1, so the writer's first INSERT waits for it,
    // its queue fills, and the query waits for room.
    let mut blocker = connect(&base).await?;
    blocker
        .query_drop(format!(
            "START TRANSACTION; INSERT INTO {target}.users VALUES (1, 'held')"
        ))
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

    let waits = format!(
        "SELECT COUNT(*) FROM performance_schema.data_lock_waits w \
         JOIN performance_schema.data_locks l \
           ON l.ENGINE_LOCK_ID = w.REQUESTING_ENGINE_LOCK_ID \
         WHERE l.OBJECT_SCHEMA = '{target}'"
    );
    wait_for(&mut connection, &waits, |waiting| waiting > 0).await?;
    tokio::time::sleep(Duration::from_secs(11)).await;
    let ids: Vec<u64> = connection
        .query(format!(
            "SELECT id FROM information_schema.processlist WHERE db = '{source}'"
        ))
        .await?;
    for id in ids {
        connection.query_drop(format!("KILL {id}")).await?;
    }
    blocker.query_drop("ROLLBACK").await?;

    let finished = tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .context("tapas hung after the source closed its connection")??;
    let message = render(&finished.expect_err("the source went away"));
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

    blocker.disconnect().await?;
    connection
        .query_drop(format!("DROP DATABASE {source}; DROP DATABASE {target}"))
        .await?;
    connection.disconnect().await?;
    Ok(())
}

/// Once the run fails, the writer runs nothing it still has queued: not the rows, and not the
/// commit of a table that finished before the failure but waited behind a slow statement.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_commits_nothing_it_still_had_queued() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let (source, target) = ("tapas_stop_source", "tapas_stop_target");
    let mut connection = connect(&base).await?;
    for database in [source, target] {
        recreate(&mut connection, database).await?;
        connection
            .query_drop(format!(
                "CREATE TABLE {database}.early (id BIGINT PRIMARY KEY);
                 CREATE TABLE {database}.queued (id BIGINT PRIMARY KEY, early_id BIGINT);
                 CREATE TABLE {database}.sleeper (id BIGINT PRIMARY KEY);"
            ))
            .await?;
    }
    connection
        .query_drop(format!(
            "INSERT INTO {source}.early VALUES (1), (2), (3);
             INSERT INTO {source}.queued VALUES (1, 1), (2, 1), (3, 2), (4, 3), (5, 3);
             INSERT INTO {source}.sleeper VALUES (1);"
        ))
        .await?;

    // Another session holds an uncommitted queued 1, so the writer waits on it once early has
    // committed, while the rest of queued and its commit wait in the queue behind it.
    let mut blocker = connect(&base).await?;
    blocker
        .query_drop(format!(
            "START TRANSACTION; INSERT INTO {target}.queued VALUES (1, 0)"
        ))
        .await?;

    // sleeper's query sits in the source until it is killed: the failure.
    let config: Config = "samplers:
  - table: early
    limit: all
  - table: queued
    of:
      early_id: early.id
  - table: sleeper
    where: SLEEP(60) = 0
    limit: all
"
    .parse()?;
    let plan = Plan::try_new(config, None)?;
    let source_url = format!("{base}/{source}");
    let output = Output::Database(format!("{base}/{target}"));
    let options = Options {
        batch_rows: 1,
        ..Options::default()
    };
    let run =
        tokio::spawn(
            async move { tapas::command::run(plan, &source_url, 3, &output, options).await },
        );

    let waits = format!(
        "SELECT COUNT(*) FROM performance_schema.data_lock_waits w \
         JOIN performance_schema.data_locks l \
           ON l.ENGINE_LOCK_ID = w.REQUESTING_ENGINE_LOCK_ID \
         WHERE l.OBJECT_SCHEMA = '{target}'"
    );
    wait_for(&mut connection, &waits, |waiting| waiting > 0).await?;
    // Let queued finish reading, so its commit is queued too.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let sleepers: Vec<u64> = connection
        .query(format!(
            "SELECT id FROM information_schema.processlist \
             WHERE db = '{source}' AND info LIKE '%SLEEP(60)%'"
        ))
        .await?;
    assert_eq!(sleepers.len(), 1, "sleeper's query runs");
    connection
        .query_drop(format!("KILL {}", sleepers[0]))
        .await?;
    // Let tapas see the failure, then free the statement the writer is stuck on.
    tokio::time::sleep(Duration::from_secs(2)).await;
    blocker.query_drop("ROLLBACK").await?;

    let finished = tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .context("tapas hung after the source failed")??;
    let message = render(&finished.expect_err("the source failed"));
    let server = base.rsplit('@').next().expect("the URL has a host");
    assert!(
        message.starts_with(&format!(
            "Error: lost the connection to the source (mysql://{server}/{source}) while reading \
             sleeper\n"
        )),
        "the source's failure, not the output's: {message}"
    );
    let count = |table: &str| format!("SELECT COUNT(*) FROM {target}.{table}");
    assert_eq!(
        scalar(&mut connection, &count("early")).await?,
        3,
        "early committed before the failure, so it stays"
    );
    assert_eq!(
        scalar(&mut connection, &count("queued")).await?,
        0,
        "queued's commit waited in the queue when the run failed, so it never ran"
    );

    blocker.disconnect().await?;
    connection
        .query_drop(format!("DROP DATABASE {source}; DROP DATABASE {target}"))
        .await?;
    connection.disconnect().await?;
    Ok(())
}
