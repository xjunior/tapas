//! What errors say about the source's queries, with and without `debug`, and when the source
//! goes away or refuses the password.

use std::time::Duration;
use std::{env, process};

use anyhow::{Context, Result};
use tapas::report::{Values, render};
use tapas::{Config, Options, Output, Plan};

use super::{Database, wait_for};

const SCHEMA: &str = "
CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(100));
CREATE TABLE phones (id BIGINT PRIMARY KEY, user_id BIGINT NOT NULL);
INSERT INTO users VALUES (1, 'ana'), (2, 'bo'), (3, 'cy');
INSERT INTO phones VALUES (10, 1), (20, 2), (30, 3);
";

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

pub async fn shows_the_values_of_a_failed_query_only_with_debug<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "tapas_errors_values";
    D::create(&base, name, SCHEMA).await?;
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
    let q = D::QUOTE;

    let message = error_of(&base, name, samplers, false).await?;
    assert!(
        message.contains(&format!(
            "running SELECT * FROM {q}phones{q} WHERE (nope = 1) AND {q}user_id{q} IN (<users.id>)"
        )),
        "outlines the query as `tapas plan` does: {message}"
    );
    assert!(
        message.contains(&D::unknown_column("nope")),
        "gives the source's reason: {message}"
    );

    let message = error_of(&base, name, samplers, true).await?;
    let (one, two) = (D::literal(1), D::literal(2));
    assert!(
        message.contains(&format!(
            "running SELECT * FROM {q}phones{q} WHERE (nope = 1) AND {q}user_id{q} IN ({one}, {two})"
        )),
        "shows the query's values with debug: {message}"
    );

    D::drop_database(&base, name).await
}

pub async fn names_the_query_that_failed_partway_through<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "tapas_errors_stream";
    D::create(&base, name, SCHEMA).await?;
    // MySQL sends the columns before it evaluates any row, so the second row fails mid-stream.
    let samplers = "
samplers:
  - table: users
    limit: all
    where: EXP(CASE WHEN id = 2 THEN 1000 ELSE 0 END) > 0
";

    let message = error_of(&base, name, samplers, false).await?;
    let q = D::QUOTE;
    assert!(
        message.contains(&format!(
            "running SELECT * FROM {q}users{q} WHERE (EXP(CASE WHEN id = 2 THEN 1000 ELSE 0 END) \
             > 0)"
        )),
        "names the query: {message}"
    );
    assert!(
        message.contains("out of range"),
        "gives the source's reason: {message}"
    );

    D::drop_database(&base, name).await
}

pub async fn names_the_source_and_table_when_the_source_drops_the_connection<D: Database>()
-> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "tapas_errors_source_lost";
    // Wide rows, sent slowly, so the query still runs when its session ends.
    let mut connection = D::create(
        &base,
        name,
        &format!(
            "CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(255));
             INSERT INTO users SELECT i, REPEAT('a', 200) FROM {};",
            D::series(3000)
        ),
    )
    .await?;
    let config: Config = format!(
        "samplers:\n  - table: users\n    limit: all\n    where: {}\n",
        D::sleep(0.02)
    )
    .parse()?;
    let plan = Plan::try_new(config, None)?;
    let source = format!("{base}/{name}");
    let output = Output::File(env::temp_dir().join(format!("tapas-{name}-{}.sql", process::id())));
    let run = tokio::spawn(async move {
        tapas::command::run(plan, &source, 1, &output, Options::default()).await
    });

    wait_for(
        &mut connection,
        &D::sessions(name, Some("SELECT%")),
        |open| open > 0,
    )
    .await?;
    connection.end_sessions(name, None).await?;

    let finished = tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .context("tapas hung after the source closed its connection")??;
    let message = render(&finished.expect_err("the source went away"), Values::Hidden);
    let (credentials, server) = base
        .rsplit_once('@')
        .expect("the URL has a user and a host");
    assert!(
        message.starts_with(&format!(
            "Error: lost the connection to the source ({}://{server}/{name}) while reading users\n",
            D::SCHEME
        )),
        "{message}"
    );
    assert!(
        !message.contains(&format!("{credentials}@")),
        "no user or password: {message}"
    );

    drop(connection);
    D::drop_database(&base, name).await
}

pub async fn a_wrong_password_is_hinted_and_never_shown<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let (credentials, server) = base
        .rsplit_once('@')
        .context("the URL names a user and password")?;
    let (_, user_and_password) = credentials
        .split_once("://")
        .context("the URL has a scheme")?;
    let (user, _) = user_and_password
        .split_once(':')
        .context("the URL has a password")?;
    let (scheme, database) = (D::SCHEME, D::ADMIN_DATABASE);
    let source = format!("{scheme}://{user}:s3ntinel@{server}/{database}");
    let error = tapas::command::init_config(&source, None, false)
        .await
        .expect_err("the password is wrong");
    let message = render(&error, Values::Hidden);
    assert!(
        message.starts_with(&format!(
            "Error: connecting to the source ({scheme}://{server}/{database}) to read its tables\n"
        )),
        "{message}"
    );
    assert!(message.contains(D::WRONG_PASSWORD), "{message}");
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
