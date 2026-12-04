//! The `validate` lint: what it reads from the source, and the warnings it gives.

use std::path::PathBuf;
use std::process::{Command, Output};
use std::{env, fs, process};

use anyhow::Result;
use mysql_async::prelude::Queryable;
use tapas::source::Source;
use tapas::sql::Dialect;

use super::support::{connect, recreate, url};

const SCHEMA: &str = "
CREATE TABLE users (id BIGINT PRIMARY KEY, email VARCHAR(80), name VARCHAR(40));
CREATE TABLE events (
  id BIGINT PRIMARY KEY, user_id BIGINT NOT NULL,
  CONSTRAINT events_user_fk FOREIGN KEY (user_id) REFERENCES users (id)
);
CREATE VIEW user_emails AS SELECT id, email FROM users;
INSERT INTO users VALUES (1, 'a@example.com', 'ana'), (2, 'b@example.com', 'bo');
INSERT INTO events VALUES (1, 1), (2, 1), (3, 2);
ANALYZE TABLE users, events;
";

/// Splits `base`, a URL with a user, into the scheme and host part around the credentials.
fn as_user(base: &str, user: &str, database: &str) -> String {
    let (_, host) = base.split_once('@').expect("the test URL has a user");
    format!("mysql://{user}:pw@{host}/{database}")
}

#[tokio::test]
async fn reads_tables_columns_and_estimates_from_the_catalogs_alone() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let database = "tapas_lint_schema";
    let mut admin = connect(&base).await?;
    recreate(&mut admin, database).await?;
    admin
        .query_drop(format!("USE {database}; {SCHEMA}"))
        .await?;
    // A user that can see the tables but never read a row: any query of rows would fail.
    admin
        .query_drop(
            "DROP USER IF EXISTS 'tapas_lint'@'%'; CREATE USER 'tapas_lint'@'%' IDENTIFIED BY 'pw'",
        )
        .await?;
    admin
        .query_drop(format!("GRANT INSERT ON {database}.* TO 'tapas_lint'@'%'"))
        .await?;

    let source = Source::try_new(Dialect::MySql, &as_user(&base, "tapas_lint", database), 1)?;
    let schema = source.schema().await;
    let rows_denied = {
        let mut reader = connect(&as_user(&base, "tapas_lint", database)).await?;
        reader
            .query_drop("SELECT id FROM users")
            .await
            .expect_err("the user has no SELECT, so a lint that read rows would fail")
            .to_string()
    };
    source.disconnect().await;
    admin.query_drop("DROP USER 'tapas_lint'@'%'").await?;
    admin
        .query_drop(format!("DROP DATABASE {database}"))
        .await?;
    let schema = schema?;

    assert!(
        rows_denied.contains("SELECT command denied"),
        "{rows_denied}"
    );
    let names: Vec<&str> = schema.tables.keys().map(String::as_str).collect();
    assert_eq!(names, ["events", "users"], "a view isn't a table");
    let users = &schema.tables["users"];
    let columns: Vec<(&str, &str)> = users
        .columns
        .iter()
        .map(|column| (column.name.as_str(), column.data_type.as_str()))
        .collect();
    assert_eq!(
        columns,
        [("id", "bigint"), ("email", "varchar"), ("name", "varchar")]
    );
    assert_eq!(users.primary_key, ["id"]);
    assert!(schema.tables["events"].primary_key == ["id"]);
    let keys: Vec<String> = schema
        .foreign_keys
        .iter()
        .map(|key| {
            format!(
                "{} {}.{} -> {}",
                key.name, key.table, key.columns, key.parent
            )
        })
        .collect();
    assert_eq!(keys, ["events_user_fk events.user_id -> users.id"]);
    assert_eq!(schema.tables["events"].estimated_rows, Some(3));
    Ok(())
}

const E2E_SCHEMA: &str = "
CREATE TABLE users (id INT PRIMARY KEY, email VARCHAR(80), name VARCHAR(40));
CREATE TABLE orders (
  id INT PRIMARY KEY, user_id INT NOT NULL,
  CONSTRAINT orders_user_fk FOREIGN KEY (user_id) REFERENCES users (id)
);
CREATE TABLE events (id INT PRIMARY KEY);
CREATE TABLE audit_log (id INT PRIMARY KEY, note VARCHAR(40));
INSERT INTO users VALUES (1, 'a@example.com', 'ana');
INSERT INTO orders VALUES (1, 1);
SET SESSION cte_max_recursion_depth = 2000000;
INSERT INTO events
  WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1500000)
  SELECT i FROM n;
ANALYZE TABLE users, orders, events, audit_log;
";

const CONFIG: &str = "
samplers:
  - table: orders
    limit: all
    deps:
      user_id: users.id
  - table: events
    limit: all
";

const EMAIL: &str = "warning: users.email looks like an email address, but no sanitize rule \
                     covers it; add a rule, or `keep` to leave it as it is";
const UNREACHED: &str = "warning: audit_log: no sampler reaches this table, so the sample has \
                         none of its rows; add one, or write `limit: empty` to leave it out";

/// Where the config of a run is written, which its warnings name.
fn config_path() -> PathBuf {
    env::temp_dir().join(format!("tapas-lint-{}.yml", process::id()))
}

fn repeated() -> String {
    format!(
        "warning: {} sampler #1 (orders): deps orders.user_id -> users.id repeats foreign key \
         orders_user_fk, which tapas follows already",
        config_path().display()
    )
}

fn large_copy() -> String {
    format!(
        "{} sampler #2 (events): `limit: all` copies every row of events",
        config_path().display()
    )
}

/// Runs the tapas binary on `config`, with no source URL but the ones in `args`, which start with
/// the subcommand.
fn tapas(config: &str, args: &[&str]) -> Result<Output> {
    let path = config_path();
    fs::write(&path, config)?;
    // nextest sets the variable to wherever it unpacked the binary.
    let binary =
        env::var("CARGO_BIN_EXE_tapas").unwrap_or_else(|_| env!("CARGO_BIN_EXE_tapas").to_string());
    let output = Command::new(binary)
        .arg(args[0])
        .arg(&path)
        .args(&args[1..])
        .env_remove("TAPAS_SOURCE_URL")
        .output();
    fs::remove_file(&path)?;
    Ok(output?)
}

fn warnings(output: &Output) -> Vec<String> {
    let stderr = String::from_utf8_lossy(&output.stderr);
    stderr
        .lines()
        .filter(|line| line.starts_with("warning: "))
        .map(str::to_string)
        .collect()
}

#[tokio::test]
async fn validate_with_a_source_warns_about_gaps_found_in_its_schema() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let database = "tapas_lint_e2e";
    let mut admin = connect(&base).await?;
    recreate(&mut admin, database).await?;
    admin
        .query_drop(format!("USE {database}; {E2E_SCHEMA}"))
        .await?;
    let source = format!("{base}/{database}");

    let output = tapas(CONFIG, &["validate", "--source", &source])?;
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let tips = warnings(&output);
    assert!(output.status.success(), "warnings don't fail it: {stderr}");
    assert!(String::from_utf8_lossy(&output.stdout).starts_with("valid: "));
    assert_eq!(tips.len(), 4, "{stderr}");
    assert_eq!(&tips[..3], [EMAIL, UNREACHED, repeated().as_str()]);
    assert!(tips[3].contains(&large_copy()), "{}", tips[3]);

    let strict = tapas(CONFIG, &["validate", "--strict", "--source", &source])?;
    assert!(!strict.status.success(), "--strict fails on them");
    assert!(String::from_utf8_lossy(&strict.stderr).contains("Error: --strict: 4 warnings found"));

    // `plan` runs the same lint, and still prints the plan.
    let plan = tapas(CONFIG, &["plan", "--source", &source])?;
    assert!(plan.status.success());
    assert_eq!(warnings(&plan), tips);
    assert!(String::from_utf8_lossy(&plan.stdout).contains("orders"));

    // Without `--source`, it connects to nothing and finds nothing in a schema.
    let offline = tapas(CONFIG, &["validate"])?;
    assert!(offline.status.success());
    assert!(warnings(&offline).is_empty());

    // Without foreign keys, the `deps` is the only thing that says it, and `users` isn't reached
    // except through it.
    let unfollowed = tapas(
        CONFIG,
        &["validate", "--disable-foreign-keys", "--source", &source],
    )?;
    assert!(warnings(&unfollowed).iter().all(|tip| *tip != repeated()));

    // `limit: empty` leaves the table out on purpose, and the warning goes.
    let left_out = format!("{CONFIG}  - table: audit_log\n    limit: empty\n");
    let output = tapas(&left_out, &["validate", "--strict", "--source", &source])?;
    assert_eq!(
        warnings(&output).len(),
        3,
        "only the unreached table's warning goes"
    );
    assert!(!warnings(&output).iter().any(|tip| tip == UNREACHED));

    // A rule that covers the column, and a `keep` that says it's fine, both quiet it.
    for rule in ["email: { fake: email }", "email: keep"] {
        let config = format!("{CONFIG}sanitize:\n  tables:\n    users:\n      {rule}\n");
        let covered = tapas(&config, &["validate", "--source", &source])?;
        assert!(warnings(&covered).iter().all(|tip| tip != EMAIL), "{rule}");
    }

    admin
        .query_drop(format!("DROP DATABASE {database}"))
        .await?;
    Ok(())
}
