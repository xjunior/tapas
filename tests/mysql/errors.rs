//! What errors say about the source's queries, with and without `debug`.

use std::time::Duration;
use std::{env, process};

use anyhow::{Context, Result};
use mysql_async::Conn;
use mysql_async::prelude::Queryable;
use tapas::report::render;
use tapas::{Config, Options, Output, Plan};

use super::support::{connect, recreate, scalar, url};

/// Polls `query` until it returns a number that `done` accepts. Fails after ten seconds.
async fn wait_for(connection: &mut Conn, query: &str, done: impl Fn(u64) -> bool) -> Result<()> {
    for _ in 0..200 {
        if done(scalar(connection, query).await?) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    anyhow::bail!("`{query}` never gave the number the test waits for")
}

const SCHEMA: &str = "
CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(100));
CREATE TABLE phones (id BIGINT PRIMARY KEY, user_id BIGINT NOT NULL);
INSERT INTO users VALUES (1, 'ana'), (2, 'bo'), (3, 'cy');
INSERT INTO phones VALUES (10, 1), (20, 2), (30, 3);
";

/// Creates the database `name` with `SCHEMA`.
async fn create_database(base: &str, name: &str) -> Result<Conn> {
    let mut connection = connect(base).await?;
    connection
        .query_drop(format!(
            "DROP DATABASE IF EXISTS {name}; CREATE DATABASE {name}; USE {name}; {SCHEMA}"
        ))
        .await?;
    Ok(connection)
}

/// Runs `samplers` against the database `name`, and returns the error they fail with, as users
/// see it.
async fn error_of(base: &str, name: &str, samplers: &str, debug: bool) -> Result<String> {
    let config: Config = samplers.parse()?;
    let output = env::temp_dir().join(format!("tapas-{name}-{}.sql", process::id()));
    let error = tapas::command::run(
        Plan::try_new(config, None)?,
        &format!("{base}/{name}"),
        2,
        &Output::File(output),
        Options {
            debug,
            ..Options::default()
        },
    )
    .await
    .expect_err("the samplers fail");
    Ok(format!("{error:#}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn shows_the_values_of_a_failed_query_only_with_debug() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let name = "tapas_errors_values";
    let mut connection = create_database(&base, name).await?;
    let samplers = "
samplers:
  - table: users
    limit: all
    where: id < 3
  - table: phones
    where: nope = 1
    of:
      user_id: users.id
";

    let message = error_of(&base, name, samplers, false).await?;
    assert!(
        message.contains(
            "running SELECT * FROM `phones` WHERE (nope = 1) AND `user_id` IN (<users.id>)"
        ),
        "outlines the query as `tapas plan` does: {message}"
    );
    assert!(
        message.contains("Unknown column 'nope'"),
        "gives the source's reason: {message}"
    );

    let message = error_of(&base, name, samplers, true).await?;
    assert!(
        message.contains("running SELECT * FROM `phones` WHERE (nope = 1) AND `user_id` IN (1, 2)"),
        "shows the query's values with debug: {message}"
    );

    connection
        .query_drop(format!("DROP DATABASE {name}"))
        .await?;
    connection.disconnect().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn names_the_query_that_failed_partway_through() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let name = "tapas_errors_stream";
    let mut connection = create_database(&base, name).await?;
    // MySQL sends the columns before it evaluates any row, so the second row fails mid-stream.
    let samplers = "
samplers:
  - table: users
    limit: all
    where: EXP(IF(id = 2, 1000, 0)) > 0
";

    let message = error_of(&base, name, samplers, false).await?;
    assert!(
        message.contains("running SELECT * FROM `users` WHERE (EXP(IF(id = 2, 1000, 0)) > 0)"),
        "names the query: {message}"
    );
    assert!(
        message.contains("out of range"),
        "gives the source's reason: {message}"
    );

    connection
        .query_drop(format!("DROP DATABASE {name}"))
        .await?;
    connection.disconnect().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn names_the_source_and_table_when_the_source_drops_the_connection() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let name = "tapas_errors_source_lost";
    let mut connection = connect(&base).await?;
    recreate(&mut connection, name).await?;
    // Wide rows, sent slowly, so the query still runs when its session is killed.
    connection
        .query_drop(format!(
            "CREATE TABLE {name}.users (id BIGINT PRIMARY KEY, name VARCHAR(255));
             SET SESSION cte_max_recursion_depth = 3000;
             INSERT INTO {name}.users
               WITH RECURSIVE n (id) AS (SELECT 1 UNION ALL SELECT id + 1 FROM n WHERE id < 3000)
               SELECT id, REPEAT('a', 200) FROM n;"
        ))
        .await?;
    let config: Config =
        "samplers:\n  - table: users\n    limit: all\n    where: SLEEP(0.02) = 0\n".parse()?;
    let plan = Plan::try_new(config, None)?;
    let source = format!("{base}/{name}");
    let output = Output::File(env::temp_dir().join(format!("tapas-{name}-{}.sql", process::id())));
    let run = tokio::spawn(async move {
        tapas::command::run(plan, &source, 1, &output, Options::default()).await
    });

    let processes = format!(
        "SELECT COUNT(*) FROM information_schema.processlist WHERE db = '{name}' \
         AND info LIKE 'SELECT%'"
    );
    wait_for(&mut connection, &processes, |open| open > 0).await?;
    let ids: Vec<u64> = connection
        .query(format!(
            "SELECT id FROM information_schema.processlist WHERE db = '{name}'"
        ))
        .await?;
    for id in ids {
        connection.query_drop(format!("KILL {id}")).await?;
    }

    let finished = tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .context("tapas hung after the source closed its connection")??;
    let message = render(&finished.expect_err("the source went away"));
    assert!(
        message.starts_with(&format!(
            "Error: lost the connection to the source (mysql://{}/{name}) while reading users\n",
            base.rsplit('@').next().expect("the URL has a host")
        )),
        "{message}"
    );
    assert!(
        !message.contains("root:tapas@"),
        "no user or password: {message}"
    );

    connection
        .query_drop(format!("DROP DATABASE {name}"))
        .await?;
    connection.disconnect().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_password_is_hinted_and_never_shown() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let (_, server) = base
        .rsplit_once('@')
        .context("the URL names a user and password")?;
    let source = format!("mysql://root:s3ntinel@{server}/mysql");
    let error = tapas::command::init_config(&source, None, false)
        .await
        .expect_err("the password is wrong");
    let message = render(&error);
    assert!(
        message.starts_with(&format!(
            "Error: connecting to the source (mysql://{server}/mysql) to read its tables\n"
        )),
        "{message}"
    );
    assert!(message.contains("ERROR 1045 (28000)"), "{message}");
    assert!(
        message.ends_with(
            "\n\nhint: check the user and password in --source (or TAPAS_SOURCE_URL); \
             percent-encode special characters in the password (@ as %40, / as %2F, # as %23)"
        ),
        "{message}"
    );
    assert!(!message.contains("s3ntinel"), "{message}");
    Ok(())
}
