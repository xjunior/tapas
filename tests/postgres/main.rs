//! Runs tapas against a real Postgres server. Set TAPAS_TEST_POSTGRES_URL to a URL whose user can
//! create databases (no database in the path), e.g. postgres://postgres:tapas@127.0.0.1:5499
//! Without it the tests skip themselves, unless CI is set, where a missing URL is a failure.

use std::{env, fs, process};

use anyhow::Result;
use tapas::db::{Side, Source};
use tapas::{Config, Options, Output, Plan};

use support::{connect, drop_databases, rows, scalar, url};

mod board;
mod connections;
mod end_to_end;
mod errors;
mod forecast;
mod init;
mod lint;
mod make_ready;
mod rerun;
mod run_flags;
#[cfg(unix)]
mod run_interrupt;
mod sanitize_bit_refusals;
mod sanitize_bit_values;
mod sanitize_bits;
mod sanitize_blanks;
mod sanitize_command;
mod sanitize_encrypted;
mod sanitize_fakes;
#[cfg(unix)]
mod sanitize_interrupt;
mod sanitize_references;
#[path = "../scenarios/mod.rs"]
mod scenarios;
mod support;
mod target;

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
