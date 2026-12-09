//! `tapas sanitize` against a real MySQL server: in place, as a script, and when it fails.

use std::io::Read;
use std::path::PathBuf;
use std::{env, fs, process};

use anyhow::Result;
use flate2::read::GzDecoder;
use mysql_async::Conn;
use mysql_async::prelude::Queryable;
use tapas::output::Transaction;
use tapas::report::render;
use tapas::sanitize::in_place::Mode;

use super::scenarios::tapas_command;
use super::support::{connect, recreate, scalar, url};

const SCHEMA: &str = r#"
CREATE TABLE users (
  id BIGINT PRIMARY KEY,
  email VARCHAR(255),
  first_name VARCHAR(40),
  ssn INT UNSIGNED,
  notes TEXT
);
CREATE TABLE orders (
  id BIGINT PRIMARY KEY,
  user_id BIGINT NOT NULL,
  customer_email VARCHAR(255),
  placed_on DATE,
  FOREIGN KEY (user_id) REFERENCES users (id)
);
CREATE TABLE audit_log (line VARCHAR(100), email VARCHAR(255));
"#;

// Every fifth user has no email and every seventh an empty one. Orders repeat their user's email
// in capitals.
const SEED: &str = r#"
INSERT INTO users
  WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20)
  SELECT i, CASE WHEN i % 5 = 0 THEN NULL WHEN i % 7 = 0 THEN '' ELSE CONCAT('person', i, '@corp.com') END,
         CONCAT('First', i), 123456789 + i, CONCAT('secret ', i)
  FROM n;
INSERT INTO orders
  SELECT id * 10 + k, id, UPPER(email), '2024-05-17' FROM users, (SELECT 1 k UNION SELECT 2) ks;
INSERT INTO audit_log VALUES ('login', 'person1@corp.com'), ('logout', NULL);
"#;

const RULES: &str = r#"
sanitize:
  columns:
    "*email*": { fake: email }
    "*notes*": { value: Redacted }
  tables:
    users:
      first_name: { fake: first_name }
      ssn: { fake: ssn }
    orders:
      placed_on: { fake: date_of_birth }
"#;

struct Fixture {
    connection: Conn,
    url: String,
    name: String,
}

impl Fixture {
    /// Creates the database `tapas_sanitize_{name}` with the schema and the seed.
    async fn new(base: &str, name: &str) -> Result<Self> {
        let database = format!("tapas_sanitize_{name}");
        let mut connection = connect(base).await?;
        recreate(&mut connection, &database).await?;
        connection
            .query_drop(format!("USE {database}; {SCHEMA} {SEED}"))
            .await?;
        Ok(Self {
            connection,
            url: format!("{base}/{database}"),
            name: database,
        })
    }

    async fn finish(mut self) -> Result<()> {
        self.connection
            .query_drop(format!("DROP DATABASE {}", self.name))
            .await?;
        Ok(())
    }

    async fn texts(&mut self, query: &str) -> Result<Vec<Option<String>>> {
        Ok(self.connection.query(query).await?)
    }
}

fn config(name: &str, yaml: &str) -> Result<String> {
    let path = env::temp_dir().join(format!("tapas-sanitize-{name}-{}.yml", process::id()));
    fs::write(&path, yaml)?;
    Ok(path.display().to_string())
}

fn apply(secret: &str) -> Mode {
    Mode::Apply {
        secret: secret.to_string(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sanitizes_in_place_and_keeps_joins_working() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let mut db = Fixture::new(&base, "place").await?;
    let before = db.texts("SELECT email FROM users ORDER BY id").await?;
    let rules = config("place", RULES)?;

    let done = tapas::command::sanitize_command(
        &[rules],
        &db.url,
        &apply("s3cret"),
        Transaction::Run,
        50_000,
    )
    .await?;
    assert_eq!(done.tables, ["audit_log", "orders", "users"]);

    let after = db.texts("SELECT email FROM users ORDER BY id").await?;
    assert_eq!(before.len(), after.len());
    for (old, new) in before.iter().zip(&after) {
        match old.as_deref() {
            None => assert_eq!(new, &None, "NULL stays NULL"),
            Some("") => assert_eq!(new.as_deref(), Some(""), "empty stays empty"),
            Some(old) => assert!(
                new.as_deref()
                    .is_some_and(|new| new != old && new.contains("@example.")),
                "{old} became {new:?}"
            ),
        }
    }
    // Orders held their user's email in capitals; they still match the user's new email.
    let matching = format!(
        "SELECT COUNT(*) FROM {0}.orders o JOIN {0}.users u ON u.id = o.user_id \
         WHERE o.customer_email = u.email AND u.email <> ''",
        db.name
    );
    assert_eq!(scalar(&mut db.connection, &matching).await?, 2 * 14);
    // Another table's email column made the same fake from the same value.
    assert_eq!(
        scalar(
            &mut db.connection,
            "SELECT COUNT(*) FROM audit_log a JOIN users u ON u.id = 1 AND a.email = u.email"
        )
        .await?,
        1
    );
    // The ssn column is numeric, and the date column a date.
    assert_eq!(
        scalar(
            &mut db.connection,
            "SELECT COUNT(*) FROM users WHERE ssn >= 900000000"
        )
        .await?,
        20
    );
    assert_eq!(
        scalar(
            &mut db.connection,
            "SELECT COUNT(*) FROM orders WHERE placed_on <> '2024-05-17' AND placed_on < '2006-01-01'"
        )
        .await?,
        40
    );
    assert_eq!(
        scalar(
            &mut db.connection,
            "SELECT COUNT(*) FROM users WHERE notes = 'Redacted'"
        )
        .await?,
        20
    );
    db.finish().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_same_secret_makes_the_same_fakes_and_another_does_not() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let rules = config("secret", RULES)?;
    let mut emails = Vec::new();
    for (name, secret) in [("one", "alpha"), ("two", "alpha"), ("three", "beta")] {
        let mut db = Fixture::new(&base, name).await?;
        tapas::command::sanitize_command(
            std::slice::from_ref(&rules),
            &db.url,
            &apply(secret),
            Transaction::Run,
            50_000,
        )
        .await?;
        emails.push(db.texts("SELECT email FROM users ORDER BY id").await?);
        db.finish().await?;
    }
    assert_eq!(emails[0], emails[1], "same secret");
    assert_ne!(emails[0], emails[2], "another secret");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_ending_in_gz_in_any_case_is_gzipped_and_leaves_no_partial_file() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let rules = config("script-gz", RULES)?;
    let scripted = Fixture::new(&base, "script_gz").await?;
    let path = env::temp_dir().join(format!("tapas-sanitize-{}.sql.GZ", process::id()));
    let partial = PathBuf::from(format!("{}.partial", path.display()));

    tapas::command::sanitize_command(
        &[rules],
        &scripted.url,
        &Mode::File(path.clone()),
        Transaction::Run,
        7,
    )
    .await?;
    let written = fs::read(&path)?;
    fs::remove_file(&path)?;
    assert!(
        written.starts_with(&[0x1f, 0x8b]),
        "a path ending in .GZ gets gzip, not plain text"
    );
    let mut script = String::new();
    GzDecoder::new(written.as_slice()).read_to_string(&mut script)?;
    assert!(
        script.contains("SET @tapas_secret = '<your secret>';"),
        "{script}"
    );
    assert!(
        !partial.exists(),
        "the script was written whole, then moved"
    );
    scripted.finish().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_makes_what_running_it_in_place_makes() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let rules = config("script", RULES)?;
    let mut applied = Fixture::new(&base, "applied").await?;
    let mut scripted = Fixture::new(&base, "scripted").await?;
    tapas::command::sanitize_command(
        std::slice::from_ref(&rules),
        &applied.url,
        &apply("shared"),
        Transaction::Run,
        7,
    )
    .await?;

    let path: PathBuf = env::temp_dir().join(format!("tapas-sanitize-{}.sql", process::id()));
    let done = tapas::command::sanitize_command(
        &[rules],
        &scripted.url,
        &Mode::File(path.clone()),
        Transaction::Run,
        7,
    )
    .await?;
    assert_eq!(done.tables.len(), 3);
    let script = fs::read_to_string(&path)?;
    fs::remove_file(&path)?;
    assert!(!script.contains("shared"), "the secret isn't in the script");
    assert!(script.contains("SET @tapas_secret = '<your secret>';"));
    // Slices of seven rows cut the twenty users, with no gap at either end.
    assert!(script.contains("WHERE `id` <= "), "{script}");
    assert!(script.contains("WHERE `id` > "), "{script}");

    let script = script.replace("<your secret>", "shared");
    scripted
        .connection
        .query_drop(format!("USE {}; {script}", scripted.name))
        .await?;
    for query in [
        "SELECT CONCAT_WS('|', email, first_name, ssn, notes) FROM users ORDER BY id",
        "SELECT CONCAT_WS('|', customer_email, placed_on) FROM orders ORDER BY id",
    ] {
        assert_eq!(
            applied.texts(query).await?,
            scripted.texts(query).await?,
            "{query}"
        );
    }
    applied.finish().await?;
    scripted.finish().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_run_leaves_a_sanitized_database_alone() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let mut db = Fixture::new(&base, "twice").await?;
    let rules = config("twice", RULES)?;
    tapas::command::sanitize_command(
        std::slice::from_ref(&rules),
        &db.url,
        &apply("k"),
        Transaction::Run,
        50_000,
    )
    .await?;
    let first = db.texts("SELECT email FROM users ORDER BY id").await?;

    let again =
        tapas::command::sanitize_command(&[rules], &db.url, &apply("k"), Transaction::Run, 50_000)
            .await?;
    assert!(again.tables.is_empty(), "{again:?}");
    assert_eq!(again.already_done, ["audit_log", "orders", "users"]);
    assert_eq!(
        first,
        db.texts("SELECT email FROM users ORDER BY id").await?
    );
    db.finish().await
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_a_column_that_a_foreign_key_follows() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let db = Fixture::new(&base, "reference").await?;
    let rules = config(
        "reference",
        "sanitize:\n  tables:\n    orders:\n      user_id: { value: 1 }\n",
    )?;
    let error =
        tapas::command::sanitize_command(&[rules], &db.url, &apply("k"), Transaction::Run, 50_000)
            .await
            .expect_err("a reference follows user_id");
    let message = error.to_string();
    assert!(
        message.contains("orders.user_id can't be sanitized, because a reference follows it"),
        "{message}"
    );
    db.finish().await
}

// `a_first` is fine; `b_unique` can't take one value in two rows of a unique column.
const FAILING_SCHEMA: &str = r#"
CREATE TABLE a_first (id INT PRIMARY KEY, email VARCHAR(50));
CREATE TABLE b_unique (id INT PRIMARY KEY, email VARCHAR(50) UNIQUE);
INSERT INTO a_first VALUES (1, 'a@x.com'), (2, 'b@x.com');
INSERT INTO b_unique VALUES (1, 'a@x.com'), (2, 'b@x.com');
"#;

async fn failing(base: &str, name: &str) -> Result<(Fixture, String)> {
    let database = format!("tapas_sanitize_{name}");
    let mut connection = connect(base).await?;
    recreate(&mut connection, &database).await?;
    connection
        .query_drop(format!("USE {database}; {FAILING_SCHEMA}"))
        .await?;
    let rules = config(name, "sanitize:\n  columns:\n    email: { value: same }\n")?;
    let db = Fixture {
        connection,
        url: format!("{base}/{database}"),
        name: database,
    };
    Ok((db, rules))
}

#[tokio::test(flavor = "multi_thread")]
async fn one_transaction_leaves_the_database_as_it_was_when_a_table_fails() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let (mut db, rules) = failing(&base, "all_or_nothing").await?;
    let error =
        tapas::command::sanitize_command(&[rules], &db.url, &apply("k"), Transaction::Run, 50_000)
            .await
            .expect_err("b_unique fails");
    let message = render(&error);
    let target = target_of(&db.url);
    assert!(
        message.starts_with(&format!(
            "Error: sanitizing b_unique on the target ({target})\n\
             \n\
             Caused by:\n    \
             0: running statement 2 of 2: UPDATE `b_unique` SET …\n    \
             1: ERROR 1062 (23000): Duplicate entry"
        )),
        "{message}"
    );
    assert!(
        message
            .ends_with("\n\nhint: nothing was changed: --transaction run rolls back every table"),
        "{message}"
    );
    assert_eq!(
        scalar(
            &mut db.connection,
            "SELECT COUNT(*) FROM a_first WHERE email = 'same'"
        )
        .await?,
        0,
        "a_first was rolled back"
    );
    assert_eq!(
        scalar(&mut db.connection, "SELECT COUNT(*) FROM _tapas_sanitized").await?,
        0
    );
    db.finish().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_table_by_table_run_keeps_the_tables_it_finished() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let (mut db, rules) = failing(&base, "by_table").await?;
    let error = tapas::command::sanitize_command(
        std::slice::from_ref(&rules),
        &db.url,
        &apply("k"),
        Transaction::Table,
        50_000,
    )
    .await
    .expect_err("b_unique fails");
    let message = render(&error);
    assert!(
        message.ends_with(
            "\n\nhint: a_first was committed and noted in _tapas_sanitized; a re-run skips it"
        ),
        "{message}"
    );
    assert_eq!(
        scalar(
            &mut db.connection,
            "SELECT COUNT(*) FROM a_first WHERE email = 'same'"
        )
        .await?,
        2,
        "a_first committed"
    );
    // Fix the cause, run again: a_first is skipped, so it isn't sanitized twice.
    db.connection
        .query_drop("ALTER TABLE b_unique DROP INDEX email")
        .await?;
    let again = tapas::command::sanitize_command(
        &[rules],
        &db.url,
        &apply("k"),
        Transaction::Table,
        50_000,
    )
    .await?;
    assert_eq!(again.already_done, ["a_first"]);
    assert_eq!(again.tables, ["b_unique"]);
    db.finish().await
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_a_rule_for_a_table_the_database_lacks() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let db = Fixture::new(&base, "typo").await?;
    let rules = config(
        "typo",
        "sanitize:\n  tables:\n    userz:\n      email: null\n",
    )?;
    let error =
        tapas::command::sanitize_command(&[rules], &db.url, &apply("k"), Transaction::Run, 50_000)
            .await
            .expect_err("no table userz");
    let target = target_of(&db.url);
    assert!(
        error.to_string().ends_with(&format!(
            "sanitize.tables.userz: the target ({target}) has no table userz"
        )),
        "{error}"
    );
    db.finish().await
}

/// `mysql://host:port/database`, as errors name a target: the URL without its user and password.
fn target_of(url: &str) -> String {
    let (_, place) = url.rsplit_once('@').expect("the URL names a user");
    format!("mysql://{place}")
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_database_has_nothing_to_sanitize() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let database = "tapas_sanitize_empty";
    let mut connection = connect(&base).await?;
    recreate(&mut connection, database).await?;
    let rules = config("empty", RULES)?;
    let empty = format!("{base}/{database}");
    let error = tapas::command::sanitize_command(
        std::slice::from_ref(&rules),
        &empty,
        &apply("k"),
        Transaction::Run,
        7,
    )
    .await
    .expect_err("there are no tables");
    assert_eq!(
        render(&error),
        format!(
            "Error: the target ({}) has no tables, so there is nothing to sanitize",
            target_of(&empty)
        )
    );

    let error = tapas::command::sanitize_command(&[rules], &base, &apply("k"), Transaction::Run, 7)
        .await
        .expect_err("no database, so no tables");
    assert_eq!(
        render(&error),
        format!(
            "Error: the target ({}) has no tables, so there is nothing to sanitize\n\
             \n\
             hint: the URL names no database; add it, as in mysql://user@host:3306/shop",
            target_of(&base)
        )
    );
    connection
        .query_drop(format!("DROP DATABASE {database}"))
        .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dry_run_prints_the_sql_and_changes_nothing() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let mut db = Fixture::new(&base, "dry").await?;
    let rules = config("dry", RULES)?;
    let before = db.texts("SELECT email FROM users ORDER BY id").await?;

    let output = tapas_command()
        .args(["sanitize", &rules, "--dry-run", "--target", &db.url])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let sql = String::from_utf8(output.stdout)?;
    assert!(
        sql.contains("UPDATE `users` SET `email` = CASE WHEN"),
        "{sql}"
    );
    assert!(
        sql.contains("SET @tapas_secret = '<your secret>';"),
        "{sql}"
    );
    assert_eq!(
        before,
        db.texts("SELECT email FROM users ORDER BY id").await?
    );
    // It wrote nothing, not even the table that notes finished ones.
    assert_eq!(
        scalar(
            &mut db.connection,
            "SELECT COUNT(*) FROM information_schema.tables \
             WHERE table_schema = DATABASE() AND table_name = '_tapas_sanitized'"
        )
        .await?,
        0
    );
    db.finish().await
}
