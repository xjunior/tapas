//! The `validate` lint: what it reads from the source, and the warnings it gives.

use std::path::PathBuf;
use std::process::Output;
use std::{env, fs, process};

use anyhow::Result;
use tapas::db::{Side, Source};

use super::{Database, tapas_command};

pub async fn reads_tables_columns_and_estimates_from_the_catalogs_alone<D: Database>() -> Result<()>
{
    let Some(base) = D::url() else { return Ok(()) };
    let database = "tapas_lint_schema";
    let schema = "
CREATE TABLE users (id BIGINT PRIMARY KEY, email VARCHAR(80), name VARCHAR(40));
CREATE TABLE events (
  id BIGINT PRIMARY KEY, user_id BIGINT NOT NULL,
  CONSTRAINT events_user_fk FOREIGN KEY (user_id) REFERENCES users (id)
);
CREATE VIEW user_emails AS SELECT id, email FROM users;
INSERT INTO users VALUES (1, 'a@example.com', 'ana'), (2, 'b@example.com', 'bo');
INSERT INTO events VALUES (1, 1), (2, 1), (3, 2);
";
    D::create(&base, database, schema)
        .await?
        .execute(&format!("{} users, events", D::ANALYZE))
        .await?;
    // A user that can see the tables but never read a row: any query of rows would fail.
    let reader = D::create_user_who_cannot_read(&base, database, "tapas_lint").await?;

    let source = Source::open(Side::Source, &reader, 1)?;
    let schema = source.schema().await;
    let rows_denied = D::connect(&reader)
        .await?
        .rows("SELECT id FROM users")
        .await
        .expect_err("the user has no SELECT, so a lint that read rows would fail");
    let rows_denied = format!("{rows_denied:#}");
    source.disconnect().await;
    D::drop_database(&base, database).await?;
    D::drop_user(&base, "tapas_lint").await?;
    let schema = schema?;

    assert!(rows_denied.contains(D::PERMISSION_DENIED), "{rows_denied}");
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
        [
            ("id", "bigint"),
            ("email", D::VARCHAR),
            ("name", D::VARCHAR)
        ]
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
    let output = tapas_command()
        .arg(args[0])
        .arg(&path)
        .args(&args[1..])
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

pub async fn validate_with_a_source_warns_about_gaps_found_in_its_schema<D: Database>() -> Result<()>
{
    let Some(base) = D::url() else { return Ok(()) };
    let database = "tapas_lint_e2e";
    let schema = "
CREATE TABLE users (id INT PRIMARY KEY, email VARCHAR(80), name VARCHAR(40));
CREATE TABLE orders (
  id INT PRIMARY KEY, user_id INT NOT NULL,
  CONSTRAINT orders_user_fk FOREIGN KEY (user_id) REFERENCES users (id)
);
CREATE TABLE events (id INT PRIMARY KEY);
CREATE TABLE audit_log (id INT PRIMARY KEY, note VARCHAR(40));
";
    // Enough events that copying them all is worth a warning.
    let seed = format!(
        "
INSERT INTO users VALUES (1, 'a@example.com', 'ana');
INSERT INTO orders VALUES (1, 1);
INSERT INTO events SELECT i FROM {};
{} users, orders, events, audit_log;
",
        D::series(1_500_000),
        D::ANALYZE
    );
    D::create(&base, database, schema)
        .await?
        .execute(&seed)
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

    D::drop_database(&base, database).await
}
