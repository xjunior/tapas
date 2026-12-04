//! The `validate` lint on Postgres: what it reads from the source.

use std::path::PathBuf;
use std::process::{Command, Output};
use std::{env, fs, process};

use anyhow::Result;
use tapas::source::Source;
use tapas::sql::Dialect;

use super::{connect, url};

const SCHEMA: &str = "
CREATE TABLE users (id bigint PRIMARY KEY, email text, \"displayName\" text);
CREATE TABLE events (
  id bigint PRIMARY KEY,
  user_id bigint NOT NULL,
  CONSTRAINT events_user_fk FOREIGN KEY (user_id) REFERENCES users (id)
);
CREATE TABLE fresh (id bigint);
CREATE TABLE logs (logged_on date NOT NULL, line text) PARTITION BY RANGE (logged_on);
CREATE TABLE logs_2024 PARTITION OF logs FOR VALUES FROM ('2024-01-01') TO ('2025-01-01');
CREATE VIEW user_emails AS SELECT id, email FROM users;
ALTER TABLE users DROP COLUMN \"displayName\";
INSERT INTO users VALUES (1, 'a@example.com'), (2, 'b@example.com');
INSERT INTO events VALUES (1, 1), (2, 1), (3, 2);
ANALYZE users, events;
";

#[tokio::test]
async fn reads_tables_columns_and_estimates_from_the_catalogs_alone() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let database = "tapas_lint_schema";
    let admin = connect(&format!("{base}/postgres")).await?;
    admin
        .batch_execute(&format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)"))
        .await?;
    admin
        .batch_execute(&format!("CREATE DATABASE {database}"))
        .await?;
    connect(&format!("{base}/{database}"))
        .await?
        .batch_execute(SCHEMA)
        .await?;
    // A role that can see the tables but never read a row: any query of rows would fail.
    admin
        .batch_execute("DROP ROLE IF EXISTS tapas_lint; CREATE ROLE tapas_lint LOGIN PASSWORD 'pw'")
        .await?;
    let (_, host) = base.split_once('@').expect("the test URL has a user");
    let as_role = format!("postgres://tapas_lint:pw@{host}/{database}");

    let source = Source::try_new(Dialect::Postgres, &as_role, 1)?;
    let schema = source.schema().await;
    let rows_denied = connect(&as_role)
        .await?
        .simple_query("SELECT id FROM users")
        .await
        .expect_err("the role has no SELECT, so a lint that read rows would fail");
    // Its `Display` is only "db error"; the reason is in its `Debug`.
    let rows_denied = format!("{rows_denied:?}");
    source.disconnect().await;
    // One statement per call: Postgres won't drop a database inside the implicit transaction of
    // several.
    admin
        .batch_execute(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .await?;
    admin.batch_execute("DROP ROLE tapas_lint").await?;
    let schema = schema?;

    assert!(rows_denied.contains("permission denied"), "{rows_denied}");
    let names: Vec<&str> = schema.tables.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        ["events", "fresh", "logs", "users"],
        "no view, and no partition"
    );
    let users = &schema.tables["users"];
    let columns: Vec<(&str, &str)> = users
        .columns
        .iter()
        .map(|column| (column.name.as_str(), column.data_type.as_str()))
        .collect();
    assert_eq!(
        columns,
        [("id", "bigint"), ("email", "text")],
        "a dropped column is gone"
    );
    assert_eq!(users.primary_key, ["id"]);
    assert!(schema.tables["logs"].primary_key.is_empty());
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
    assert_eq!(
        schema.tables["fresh"].estimated_rows, None,
        "never analyzed"
    );
    assert_eq!(
        schema.tables["logs"].estimated_rows, None,
        "a partitioned table has none"
    );
    Ok(())
}

const E2E_SCHEMA: &str = "
CREATE TABLE users (id integer PRIMARY KEY, email text, name text);
CREATE TABLE orders (
  id integer PRIMARY KEY, user_id integer NOT NULL,
  CONSTRAINT orders_user_fk FOREIGN KEY (user_id) REFERENCES users (id)
);
CREATE TABLE events (id integer PRIMARY KEY);
CREATE TABLE audit_log (id integer PRIMARY KEY, note text);
INSERT INTO users VALUES (1, 'a@example.com', 'ana');
INSERT INTO orders VALUES (1, 1);
INSERT INTO events SELECT generate_series(1, 1500000);
ANALYZE;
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
    env::temp_dir().join(format!("tapas-lint-pg-{}.yml", process::id()))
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
    let admin = connect(&format!("{base}/postgres")).await?;
    admin
        .batch_execute(&format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)"))
        .await?;
    admin
        .batch_execute(&format!("CREATE DATABASE {database}"))
        .await?;
    connect(&format!("{base}/{database}"))
        .await?
        .batch_execute(E2E_SCHEMA)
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

    // Without foreign keys, the `deps` is the only thing that says it.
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
        .batch_execute(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .await?;
    Ok(())
}
