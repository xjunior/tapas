//! Runs tapas against a real Postgres server. Set TAPAS_TEST_POSTGRES_URL to a URL whose user can
//! create databases (no database in the path), e.g. postgres://postgres:tapas@127.0.0.1:5499
//! Without it the tests skip themselves, unless CI is set, where a missing URL is a failure.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;
use std::{env, fs, process};

use anyhow::{Context, Result, bail};
use tapas::db::{Side, Source};
use tapas::output::{Conflict, Transaction};
use tapas::{Config, Options, Output, Plan, Since};
use tokio_postgres::{Client, NoTls, SimpleQueryMessage};

mod board;
mod forecast;
mod init;
mod lint;
mod make_ready;
mod sanitize_command;
mod sanitize_fakes;

const SCHEMA: &str = r#"
CREATE TYPE mood AS ENUM ('happy', 'sad');
CREATE TABLE countries (id integer PRIMARY KEY, code char(2) NOT NULL);
CREATE TABLE users (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  country_id integer REFERENCES countries (id),
  manager_id bigint REFERENCES users (id),
  "displayName" varchar(60),
  admin boolean NOT NULL,
  token bytea,
  settings jsonb,
  tags text[],
  balance numeric(10, 2),
  ratio double precision,
  mood mood,
  external_id uuid,
  created_at timestamptz
);
CREATE TABLE orders (
  id serial PRIMARY KEY,
  user_id bigint NOT NULL REFERENCES users (id),
  total numeric,
  placed_at timestamp NOT NULL
);
"#;

// Users above 100 report to the user 100 below them. Orders are placed `user_id % 30` days ago.
const SEED: &str = r#"
INSERT INTO countries SELECT i, 'C' || i FROM generate_series(1, 5) i;
INSERT INTO users (id, country_id, manager_id, "displayName", admin, token, settings, tags,
                   balance, ratio, mood, external_id, created_at)
  OVERRIDING SYSTEM VALUE
  SELECT i, NULLIF(i % 6, 0), CASE WHEN i > 100 THEN i - 100 END,
         E'it''s \\ user ' || i || E'\n\t''', i % 50 = 0, decode(md5(i::text), 'hex'),
         jsonb_build_object('i', i, 'q', 'a"b'), ARRAY['x', 'y z', NULL, E'q\'"'],
         i * 1.25, CASE i % 3 WHEN 0 THEN 'NaN'::float8 WHEN 1 THEN 1.0 / 3 ELSE -1e300 END,
         CASE WHEN i % 2 = 0 THEN 'happy'::mood ELSE 'sad'::mood END, md5(i::text)::uuid,
         timestamptz '2024-01-01 00:00:00.123456+00' + i * interval '1 minute'
  FROM generate_series(1, 300) i;
INSERT INTO orders (user_id, total, placed_at)
  SELECT u, k * 9.5, now() - (u % 30) * interval '1 day'
  FROM generate_series(1, 300) u, generate_series(1, 3) k;
"#;

// Users 291-300 bring their managers 191-200, who bring 91-100.
const SAMPLERS: &str = r#"
samplers:
  - table: countries
    limit: all

  - table: users
    limit: all
    where: id > 290
    deps:
      manager_id: users.id

  - table: orders
    limit: { since: placed_at }
    of:
      user_id: users.id
"#;

const URL: &str = "TAPAS_TEST_POSTGRES_URL";

/// The URL of the test server, or nothing when the tests should skip. A missing URL fails under
/// CI, where skipping would hide a broken setup.
fn url() -> Option<String> {
    let url = env::var(URL).ok();
    if url.is_none() {
        assert!(env::var_os("CI").is_none(), "{URL} must be set in CI");
        eprintln!("{URL} not set, skipping");
    }
    url
}

/// The built `tapas` binary, with none of the URLs, secret or seed it reads from the environment,
/// so a developer's shell can't change what a test sees. A test that needs one sets it.
///
/// nextest sets `CARGO_BIN_EXE_tapas` at run time, remapped to where an unpacked archive put the
/// binary; `env!` is fixed at build time and points at the machine that built the archive.
fn tapas_command() -> Command {
    let binary = match env::var_os("CARGO_BIN_EXE_tapas") {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(env!("CARGO_BIN_EXE_tapas")),
    };
    let mut command = Command::new(binary);
    for name in [
        "TAPAS_SOURCE_URL",
        "TAPAS_TARGET_URL",
        "TAPAS_SANITIZE_SECRET",
        "TAPAS_SANITIZE_SEED",
    ] {
        command.env_remove(name);
    }
    command
}

async fn connect(url: &str) -> Result<Client> {
    let (client, connection) = tokio_postgres::connect(url, NoTls)
        .await
        .with_context(|| format!("connecting to {url}"))?;
    tokio::spawn(connection);
    Ok(client)
}

/// Returns the rows `query` returns, as text.
async fn rows(client: &Client, query: &str) -> Result<Vec<Vec<Option<String>>>> {
    let mut rows = Vec::new();
    for message in client.simple_query(query).await? {
        if let SimpleQueryMessage::Row(row) = message {
            let values: Vec<Option<String>> = (0..row.len())
                .map(|index| row.get(index).map(String::from))
                .collect();
            rows.push(values);
        }
    }
    Ok(rows)
}

async fn scalar(client: &Client, query: &str) -> Result<String> {
    rows(client, query)
        .await?
        .first()
        .and_then(|row| row.first().cloned().flatten())
        .with_context(|| format!("`{query}` returned no value"))
}

/// Drops and creates `databases`, each with the schema, and seeds the first one.
async fn create_databases(base: &str, databases: [&str; 2]) -> Result<Client> {
    let admin = connect(&format!("{base}/postgres")).await?;
    for database in databases {
        // One statement per call: Postgres won't drop or create a database inside the implicit
        // transaction of several.
        admin
            .batch_execute(&format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)"))
            .await?;
        admin
            .batch_execute(&format!("CREATE DATABASE {database}"))
            .await?;
        let client = connect(&format!("{base}/{database}")).await?;
        client.batch_execute(SCHEMA).await?;
        if database == databases[0] {
            client.batch_execute(SEED).await?;
        }
    }
    Ok(admin)
}

async fn drop_databases(admin: &Client, databases: [&str; 2]) -> Result<()> {
    for database in databases {
        admin
            .batch_execute(&format!("DROP DATABASE {database} WITH (FORCE)"))
            .await?;
    }
    Ok(())
}

/// Checks that every row of `table` in `target` is the row with the same id in `source`, every
/// value the same.
async fn assert_copied(source: &Client, target: &Client, table: &str) -> Result<()> {
    let query = format!("SELECT id::text, t::text FROM {table} t");
    let originals: BTreeMap<Option<String>, Option<String>> = rows(source, &query)
        .await?
        .into_iter()
        .map(|row| (row[0].clone(), row[1].clone()))
        .collect();
    for row in rows(target, &query).await? {
        assert_eq!(
            Some(&row[1]),
            originals.get(&row[0]),
            "{table} row {:?} changed on the way",
            row[0]
        );
    }
    Ok(())
}

/// Checks that no row of the sample points at a row the sample lacks.
async fn assert_references_hold(target: &Client) -> Result<()> {
    for (child, column, parent) in [
        ("users", "country_id", "countries"),
        ("users", "manager_id", "users"),
        ("orders", "user_id", "users"),
    ] {
        let dangling = scalar(
            target,
            &format!(
                "SELECT count(*) FROM {child} c WHERE {column} IS NOT NULL \
                 AND NOT EXISTS (SELECT 1 FROM {parent} p WHERE p.id = c.{column})"
            ),
        )
        .await?;
        assert_eq!(dangling, "0", "{child}.{column} points at missing {parent}");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn extracts_a_sample_into_a_sql_file_that_loads_into_postgres() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let databases = ["tapas_pg_file_source", "tapas_pg_file_target"];
    let admin = create_databases(&base, databases).await?;

    let output = env::temp_dir().join(format!("tapas-pg-test-{}.sql", process::id()));
    let config: Config = SAMPLERS.parse()?;
    let since: Since = "2 weeks".parse().map_err(anyhow::Error::msg)?;
    let rows_written = tapas::command::run(
        Plan::try_new(config, Some(since))?,
        &format!("{base}/{}", databases[0]),
        4,
        &Output::File(output.clone()),
        // Small chunks and batches so chunking and batching are exercised.
        Options {
            chunk_size: 7,
            batch_rows: 13,
            ..Options::default()
        },
    )
    .await?;
    assert_eq!(rows_written["countries"], 5);
    assert_eq!(
        rows_written["users"], 30,
        "10 users and two levels of managers"
    );
    // Users 91-100, 191-194 and 300 placed their orders 14 days ago or less.
    assert_eq!(rows_written["orders"], 45);

    let sample = fs::read_to_string(&output)?;
    fs::remove_file(&output)?;
    let source = connect(&format!("{base}/{}", databases[0])).await?;
    let target = connect(&format!("{base}/{}", databases[1])).await?;
    target
        .batch_execute(&sample)
        .await
        .context("loading the SQL file")?;

    for table in ["countries", "users", "orders"] {
        assert_copied(&source, &target, table).await?;
    }
    assert_references_hold(&target).await?;

    // The sequences moved past the copied ids, so new rows don't clash with them.
    let new_user = scalar(
        &target,
        "INSERT INTO users (admin) VALUES (false) RETURNING id",
    )
    .await?;
    assert_eq!(new_user, "301");
    let highest_order = scalar(&target, "SELECT max(id) FROM orders").await?;
    let new_order = scalar(
        &target,
        "INSERT INTO orders (user_id, placed_at) VALUES (300, now()) RETURNING id",
    )
    .await?;
    assert!(
        new_order.parse::<u64>()? > highest_order.parse::<u64>()?,
        "order {new_order} comes after {highest_order}"
    );

    drop_databases(&admin, databases).await?;
    Ok(())
}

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

#[tokio::test(flavor = "multi_thread")]
async fn follows_references_over_several_columns() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    // Every tenant has users 1 and 2, so a user's id alone doesn't say which user it is.
    const COMPOSITE_SCHEMA: &str = r#"
CREATE TABLE users (tenant_id integer NOT NULL, id integer NOT NULL, PRIMARY KEY (tenant_id, id));
CREATE TABLE memberships (id integer PRIMARY KEY, tenant_id integer NOT NULL, user_id integer);
"#;
    const COMPOSITE_SEED: &str = r#"
INSERT INTO users VALUES (1, 1), (1, 2), (2, 1), (2, 2);
INSERT INTO memberships VALUES (1, 1, 2), (2, 2, 1), (3, 1, NULL);
"#;
    let databases = ["tapas_pg_composite_source", "tapas_pg_composite_target"];
    let admin = connect(&format!("{base}/postgres")).await?;
    for database in databases {
        admin
            .batch_execute(&format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)"))
            .await?;
        admin
            .batch_execute(&format!("CREATE DATABASE {database}"))
            .await?;
        let client = connect(&format!("{base}/{database}")).await?;
        client.batch_execute(COMPOSITE_SCHEMA).await?;
        if database == databases[0] {
            client.batch_execute(COMPOSITE_SEED).await?;
        }
    }

    let config: Config = r#"
samplers:
  - table: memberships
    where: id <= 3
    limit: all
    deps:
      - { tenant_id: users.tenant_id, user_id: users.id }
"#
    .parse()?;
    let output = env::temp_dir().join(format!("tapas-pg-composite-{}.sql", process::id()));
    tapas::command::run(
        Plan::try_new(config, None)?,
        &format!("{base}/{}", databases[0]),
        4,
        &Output::File(output.clone()),
        Options {
            chunk_size: 1,
            ..Options::default()
        },
    )
    .await?;
    let sample = fs::read_to_string(&output)?;
    fs::remove_file(&output)?;
    let target = connect(&format!("{base}/{}", databases[1])).await?;
    target.batch_execute(&sample).await?;

    let users = rows(&target, "SELECT tenant_id, id FROM users ORDER BY 1, 2").await?;
    let users: Vec<(&str, &str)> = users
        .iter()
        .map(|row| {
            (
                row[0].as_deref().unwrap_or_default(),
                row[1].as_deref().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(
        users,
        [("1", "2"), ("2", "1")],
        "only the users the memberships point at"
    );
    assert_eq!(
        scalar(&target, "SELECT count(*) FROM memberships").await?,
        "3"
    );

    drop_databases(&admin, databases).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn follows_foreign_keys_in_postgres() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    // Every tenant has users 1 and 2, and a manager is a user of the same tenant.
    const KEYS_SCHEMA: &str = r#"
CREATE TABLE territories (id integer PRIMARY KEY);
CREATE TABLE users (
  tenant_id integer NOT NULL, id integer NOT NULL, territory_id integer, manager_id integer,
  PRIMARY KEY (tenant_id, id),
  CONSTRAINT users_territory_fk FOREIGN KEY (territory_id) REFERENCES territories (id),
  CONSTRAINT users_manager_fk FOREIGN KEY (tenant_id, manager_id) REFERENCES users (tenant_id, id)
);
CREATE TABLE orders (
  id integer PRIMARY KEY, tenant_id integer NOT NULL, user_id integer NOT NULL,
  CONSTRAINT orders_user_fk FOREIGN KEY (tenant_id, user_id) REFERENCES users (tenant_id, id)
);
"#;
    const KEYS_SEED: &str = r#"
INSERT INTO territories VALUES (1), (2), (3);
INSERT INTO users VALUES (1, 1, 1, NULL), (1, 2, 2, 1), (1, 3, NULL, 2), (2, 1, 1, NULL), (2, 2, 3, 1);
INSERT INTO orders VALUES (1, 1, 3), (2, 2, 1), (3, 2, 2);
"#;
    let databases = ["tapas_pg_keys_source", "tapas_pg_keys_target"];
    let admin = connect(&format!("{base}/postgres")).await?;
    for database in databases {
        admin
            .batch_execute(&format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)"))
            .await?;
        admin
            .batch_execute(&format!("CREATE DATABASE {database}"))
            .await?;
        let client = connect(&format!("{base}/{database}")).await?;
        client.batch_execute(KEYS_SCHEMA).await?;
        if database == databases[0] {
            client.batch_execute(KEYS_SEED).await?;
        }
    }
    let source_url = format!("{base}/{}", databases[0]);

    let source = Source::open(Side::Source, &source_url, 1)?;
    let keys = source.foreign_keys().await?;
    source.disconnect().await;
    let described: Vec<String> = keys
        .iter()
        .map(|key| {
            format!(
                "{}: {}.{} -> {}",
                key.name, key.table, key.columns, key.parent
            )
        })
        .collect();
    assert_eq!(
        described,
        [
            "orders_user_fk: orders.(tenant_id, user_id) -> users.(tenant_id, id)",
            "users_manager_fk: users.(tenant_id, manager_id) -> users.(tenant_id, id)",
            "users_territory_fk: users.territory_id -> territories.id",
        ]
    );

    let config: Config =
        "samplers:\n  - table: orders\n    where: id <= 2\n    limit: all\n".parse()?;
    let output = env::temp_dir().join(format!("tapas-pg-keys-{}.sql", process::id()));
    tapas::command::run(
        Plan::try_new_with_foreign_keys(config, None, &keys)?,
        &source_url,
        4,
        &Output::File(output.clone()),
        Options {
            chunk_size: 1,
            ..Options::default()
        },
    )
    .await?;
    let sample = fs::read_to_string(&output)?;
    fs::remove_file(&output)?;
    let target = connect(&format!("{base}/{}", databases[1])).await?;
    target.batch_execute(&sample).await?;

    assert_eq!(
        scalar(
            &target,
            "SELECT string_agg(tenant_id || '.' || id, ' ' ORDER BY tenant_id, id) FROM users"
        )
        .await?,
        "1.1 1.2 1.3 2.1",
        "the orders' users and their managers, but not tenant 2's user 2"
    );
    assert_eq!(
        scalar(
            &target,
            "SELECT string_agg(id::text, ' ' ORDER BY id) FROM territories"
        )
        .await?,
        "1 2"
    );

    drop_databases(&admin, databases).await?;
    Ok(())
}

/// Polls `query` until it returns a number that `done` accepts. Fails after ten seconds.
async fn wait_for(client: &Client, query: &str, done: impl Fn(u64) -> bool) -> Result<()> {
    for _ in 0..200 {
        if done(scalar(client, query).await?.parse()?) {
            return Ok(());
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

// Users 291-300, their managers 191-200 and theirs 91-100, the countries, and every order of them.
const RERUN_SAMPLERS: &str = r#"
samplers:
  - table: countries
    limit: all
  - table: users
    limit: all
    where: id > 290
    deps:
      manager_id: users.id
  - table: orders
    of:
      user_id: users.id
"#;

/// Samples `samplers` of the first database into the second.
async fn rerun(
    base: &str,
    databases: [&str; 2],
    samplers: &str,
    options: Options,
) -> Result<BTreeMap<String, u64>> {
    let config: Config = samplers.parse()?;
    tapas::command::run(
        Plan::try_new(config, None)?,
        &format!("{base}/{}", databases[0]),
        2,
        &Output::Database(format!("{base}/{}", databases[1])),
        options,
    )
    .await
}

/// The number of rows of `table`.
async fn count(client: &Client, table: &str) -> Result<String> {
    scalar(client, &format!("SELECT count(*) FROM {table}")).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rerun_onto_the_same_target_adds_nothing_and_a_table_without_a_key_repeats() -> Result<()>
{
    let Some(base) = url() else {
        return Ok(());
    };
    let databases = ["tapas_pg_rerun_source", "tapas_pg_rerun_target"];
    let admin = create_databases(&base, databases).await?;
    let (source, target) = (
        connect(&format!("{base}/{}", databases[0])).await?,
        connect(&format!("{base}/{}", databases[1])).await?,
    );
    for client in [&source, &target] {
        client
            .batch_execute("CREATE TABLE audits (note text)")
            .await?;
    }
    source
        .batch_execute("INSERT INTO audits VALUES ('a'), ('b')")
        .await?;
    let samplers = format!("{RERUN_SAMPLERS}  - table: audits\n    limit: all\n");

    for (on_conflict, transaction) in [
        (Conflict::Skip, Transaction::Run),
        (Conflict::Update, Transaction::Run),
        (Conflict::Skip, Transaction::Table),
        (Conflict::Update, Transaction::Table),
    ] {
        let options = Options {
            on_conflict,
            transaction,
            ..Options::default()
        };
        rerun(&base, databases, &samplers, options).await?;
    }
    for (table, expected) in [("countries", "5"), ("users", "30"), ("orders", "90")] {
        assert_eq!(
            count(&target, table).await?,
            expected,
            "{table} after four runs onto the same target"
        );
    }
    assert_eq!(
        count(&target, "audits").await?,
        "8",
        "a table with no primary key can't clash, so each of the four runs adds its two rows"
    );
    assert_copied(&source, &target, "users").await?;
    assert_references_hold(&target).await?;

    drop_databases(&admin, databases).await
}

#[tokio::test(flavor = "multi_thread")]
async fn skip_keeps_the_targets_row_and_update_overwrites_it() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let databases = ["tapas_pg_conflict_source", "tapas_pg_conflict_target"];
    let admin = create_databases(&base, databases).await?;
    let target = connect(&format!("{base}/{}", databases[1])).await?;
    let name_of_user_300 = r#"SELECT "displayName" FROM users WHERE id = 300"#;

    rerun(&base, databases, RERUN_SAMPLERS, Options::default()).await?;
    let original = scalar(&target, name_of_user_300).await?;
    target
        .batch_execute(r#"UPDATE users SET "displayName" = 'changed' WHERE id = 300"#)
        .await?;

    rerun(&base, databases, RERUN_SAMPLERS, Options::default()).await?;
    assert_eq!(
        scalar(&target, name_of_user_300).await?,
        "changed",
        "skip keeps the target's row"
    );

    let update = Options {
        on_conflict: Conflict::Update,
        ..Options::default()
    };
    rerun(&base, databases, RERUN_SAMPLERS, update).await?;
    assert_eq!(
        scalar(&target, name_of_user_300).await?,
        original,
        "update restores the sample's row"
    );
    assert_eq!(count(&target, "users").await?, "30");

    // A conflict doesn't hide another error: this row breaks a constraint of its own.
    target
        .batch_execute("ALTER TABLE orders ADD CONSTRAINT small CHECK (total < 20) NOT VALID")
        .await?;
    let error = rerun(&base, databases, RERUN_SAMPLERS, Options::default())
        .await
        .expect_err("orders totalling 28.5 break the check");
    assert!(format!("{error:#}").contains("small"), "{error:#}");

    drop_databases(&admin, databases).await
}

#[tokio::test(flavor = "multi_thread")]
async fn debug_runs_a_refused_statement_row_by_row_with_its_conflict_clause() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let databases = ["tapas_pg_rerun_debug_source", "tapas_pg_rerun_debug_target"];
    let admin = create_databases(&base, databases).await?;
    connect(&format!("{base}/{}", databases[1]))
        .await?
        .batch_execute("ALTER TABLE orders ADD CONSTRAINT small CHECK (total < 28)")
        .await?;

    for (on_conflict, clause) in [
        (Conflict::Skip, "\nON CONFLICT DO NOTHING;"),
        (
            Conflict::Update,
            "\nON CONFLICT (\"id\") DO UPDATE SET \"user_id\" = EXCLUDED.\"user_id\", \
             \"total\" = EXCLUDED.\"total\", \"placed_at\" = EXCLUDED.\"placed_at\";",
        ),
    ] {
        let options = Options {
            debug: true,
            on_conflict,
            ..Options::default()
        };
        let samplers = "samplers:\n  - table: orders\n    limit: all\n";
        let error = rerun(&base, databases, samplers, options)
            .await
            .expect_err("the target refuses totals of 28 and over");
        let message = format!("{error:#}");
        assert!(
            message.contains("'28.5'") && message.contains(clause),
            "{on_conflict:?} shows the refused row with its clause: {message}"
        );
        assert!(
            !message.contains("),\n("),
            "{on_conflict:?} leaves out the other rows: {message}"
        );
    }

    drop_databases(&admin, databases).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_keeps_the_tables_it_finished_and_a_rerun_completes_the_sample() -> Result<()>
{
    let Some(base) = url() else {
        return Ok(());
    };
    let databases = ["tapas_pg_tables_source", "tapas_pg_tables_target"];
    let admin = create_databases(&base, databases).await?;
    let target = connect(&format!("{base}/{}", databases[1])).await?;
    // Users follow their managers, so they are a cycle of one table. The target refuses the
    // managers found in the last round, 91-100, after the rounds before them were sent.
    target
        .batch_execute("ALTER TABLE users ADD CONSTRAINT no_top CHECK (id NOT BETWEEN 91 AND 100)")
        .await?;

    let run = Options {
        transaction: Transaction::Run,
        ..Options::default()
    };
    rerun(&base, databases, RERUN_SAMPLERS, run)
        .await
        .expect_err("the target refuses users 91-100");
    for table in ["countries", "users", "orders"] {
        assert_eq!(
            count(&target, table).await?,
            "0",
            "{table} after a failed run"
        );
    }

    let per_table = Options {
        transaction: Transaction::Table,
        ..Options::default()
    };
    rerun(&base, databases, RERUN_SAMPLERS, per_table)
        .await
        .expect_err("the target refuses users 91-100");
    assert_eq!(
        count(&target, "countries").await?,
        "5",
        "countries finished before the failure"
    );
    for table in ["users", "orders"] {
        assert_eq!(
            count(&target, table).await?,
            "0",
            "{table} didn't finish, and the users' cycle commits as a whole"
        );
    }

    target
        .batch_execute("ALTER TABLE users DROP CONSTRAINT no_top")
        .await?;
    rerun(&base, databases, RERUN_SAMPLERS, per_table).await?;
    for (table, expected) in [("countries", "5"), ("users", "30"), ("orders", "90")] {
        assert_eq!(
            count(&target, table).await?,
            expected,
            "{table} after the rerun"
        );
    }

    // The failed run in `Transaction::Table` mode skipped the sequences' footer, which the rerun
    // ran at its end.
    let next: i64 = scalar(&target, "SELECT nextval('orders_id_seq')")
        .await?
        .parse()?;
    assert!(
        next > 900,
        "orders' sequence moved past the copied rows: {next}"
    );

    drop_databases(&admin, databases).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sql_file_with_skip_or_update_loads_onto_rows_that_exist() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let databases = ["tapas_pg_file_rerun_source", "tapas_pg_file_rerun_target"];
    let admin = create_databases(&base, databases).await?;
    let target = connect(&format!("{base}/{}", databases[1])).await?;
    let file = |on_conflict: Conflict| {
        let base = base.clone();
        async move {
            let path = env::temp_dir().join(format!("tapas-pg-rerun-{}.sql", process::id()));
            let config: Config = RERUN_SAMPLERS.parse()?;
            tapas::command::run(
                Plan::try_new(config, None)?,
                &format!("{base}/{}", databases[0]),
                2,
                &Output::File(path.clone()),
                Options {
                    on_conflict,
                    ..Options::default()
                },
            )
            .await?;
            let sql = fs::read_to_string(&path)?;
            fs::remove_file(&path)?;
            anyhow::Ok(sql)
        }
    };
    let code_of_country_1 = "SELECT code FROM countries WHERE id = 1";

    // Plain INSERTs, as before: a second load clashes on the first row.
    let plain = file(Conflict::Fail).await?;
    assert!(!plain.contains("ON CONFLICT"), "{plain}");
    target.batch_execute(&plain).await?;
    let error = target
        .batch_execute(&plain)
        .await
        .expect_err("the rows are there already");
    assert!(format!("{error:?}").contains("duplicate key"), "{error:?}");

    target
        .batch_execute("UPDATE countries SET code = 'XX' WHERE id = 1")
        .await?;
    let skip = file(Conflict::Skip).await?;
    assert!(skip.contains("ON CONFLICT DO NOTHING"), "{skip}");
    target.batch_execute(&skip).await?;
    assert_eq!(
        scalar(&target, code_of_country_1).await?,
        "XX",
        "skip keeps the target's row"
    );

    let update = file(Conflict::Update).await?;
    target.batch_execute(&update).await?;
    assert_eq!(
        scalar(&target, code_of_country_1).await?,
        "C1",
        "update overwrites it"
    );
    assert_eq!(count(&target, "countries").await?, "5");

    drop_databases(&admin, databases).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn names_the_source_and_table_when_the_source_ends_the_connection() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let databases = ["tapas_pg_source_lost", "tapas_pg_source_lost_unused"];
    let admin = create_databases(&base, databases).await?;

    // Each row takes a while, so the query still runs when its backend is terminated.
    let config: Config =
        "samplers:\n  - table: users\n    limit: all\n    where: pg_sleep(0.05) IS NOT NULL\n"
            .parse()?;
    let plan = Plan::try_new(config, None)?;
    let source = format!("{base}/{}", databases[0]);
    let output =
        Output::File(env::temp_dir().join(format!("tapas-pg-source-lost-{}.sql", process::id())));
    let run = tokio::spawn(async move {
        tapas::command::run(plan, &source, 1, &output, Options::default()).await
    });

    let running = format!(
        "SELECT COUNT(*) FROM pg_stat_activity WHERE datname = '{}' AND query LIKE 'SELECT%' \
         AND pid <> pg_backend_pid()",
        databases[0]
    );
    wait_for(&admin, &running, |active| active > 0).await?;
    admin
        .batch_execute(&format!(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{}' \
             AND pid <> pg_backend_pid()",
            databases[0]
        ))
        .await?;

    let finished = tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .context("tapas hung after the source ended its connection")??;
    let message = tapas::report::render(&finished.expect_err("the source went away"));
    assert!(
        message.starts_with(&format!(
            "Error: lost the connection to the source (postgres://{}/{}) while reading users\n",
            base.rsplit('@').next().expect("the URL has a host"),
            databases[0]
        )),
        "{message}"
    );
    assert!(
        !message.contains("postgres:tapas@"),
        "no user or password: {message}"
    );

    drop_databases(&admin, databases).await?;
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
