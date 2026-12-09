//! `tapas sanitize` against a real server: in place, as a script, and when it fails.

use std::io::Read;
use std::path::PathBuf;
use std::{env, fs, process};

use anyhow::{Context, Result, ensure};
use flate2::read::GzDecoder;
use tapas::output::Transaction;
use tapas::report::{Values, render};
use tapas::sanitize::in_place::Mode;

use super::{Database, tapas_command};

fn schema<D: Database>() -> String {
    format!(
        "
CREATE TABLE users (
  id BIGINT PRIMARY KEY,
  email VARCHAR(255),
  first_name VARCHAR(40),
  ssn {},
  token {},
  external_id {},
  born DATE,
  notes TEXT
);
CREATE TABLE orders (
  id BIGINT PRIMARY KEY,
  user_id BIGINT NOT NULL,
  customer_email VARCHAR(255),
  placed_on DATE,
  placed_at {},
  FOREIGN KEY (user_id) REFERENCES users (id)
);
CREATE TABLE audit_log (line VARCHAR(100), email VARCHAR(255));
",
        D::UNSIGNED_INT,
        D::BINARY,
        D::UUID,
        D::DATETIME
    )
}

// Every fifth user has no email and every seventh an empty one. Orders repeat their user's email
// in capitals.
fn seed<D: Database>() -> String {
    format!(
        "
INSERT INTO users
  SELECT i,
         CASE WHEN i % 5 = 0 THEN NULL WHEN i % 7 = 0 THEN '' ELSE CONCAT('person', i, '@corp.com') END,
         CONCAT('First', i), 123456789 + i, {}, CAST(CONCAT('00000000-0000-0000-0000-', LPAD(CAST(i AS CHAR(12)), 12, '0')) AS {}),
         DATE '1980-01-01', CONCAT('secret ', i)
  FROM {};
INSERT INTO orders
  SELECT id * 10 + i, id, UPPER(email), DATE '2024-05-17', TIMESTAMP '2024-05-17 10:00:00'
  FROM users, {};
INSERT INTO audit_log VALUES ('login', 'person1@corp.com'), ('logout', NULL);
",
        D::bytes("CONCAT('token', i)"),
        D::UUID,
        D::series(20),
        D::series(2)
    )
}

const RULES: &str = r#"
sanitize:
  columns:
    "*email*": { fake: email }
    "*notes*": { value: Redacted }
  tables:
    users:
      first_name: { fake: first_name }
      ssn: { fake: ssn }
      born: { fake: date_of_birth }
      token: { fake: credit_card }
      external_id: null
    orders:
      placed_on: { fake: date_of_birth }
      placed_at: { fake: date_of_birth }
"#;

struct Fixture<D> {
    connection: D,
    base: String,
    url: String,
    name: String,
}

impl<D: Database> Fixture<D> {
    /// Creates the database `tapas_sanitize_{name}` with `sql` in it.
    async fn with(base: &str, name: &str, sql: &str) -> Result<Self> {
        let database = format!("tapas_sanitize_{name}");
        let connection = D::create(base, &database, sql).await?;
        Ok(Self {
            connection,
            base: base.to_string(),
            url: format!("{base}/{database}"),
            name: database,
        })
    }

    /// Creates the database `tapas_sanitize_{name}` with the schema and the seed.
    async fn new(base: &str, name: &str) -> Result<Self> {
        let mut db = Self::with(base, name, &schema::<D>()).await?;
        db.connection.execute(&seed::<D>()).await?;
        Ok(db)
    }

    async fn finish(self) -> Result<()> {
        D::drop_database(&self.base, &self.name).await
    }

    /// The first value of each row `query` returns.
    async fn texts(&mut self, query: &str) -> Result<Vec<Option<String>>> {
        let rows = self.connection.rows(query).await?;
        Ok(rows.into_iter().map(|row| row[0].clone()).collect())
    }

    /// The number `query` returns.
    async fn count(&mut self, query: &str) -> Result<u64> {
        Ok(self.connection.scalar(query).await?.parse()?)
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

/// How a script sets the secret before its user fills it in.
fn placeholder<D: Database>() -> String {
    format!("{};", D::set_secret("'<your secret>'"))
}

pub async fn sanitizes_in_place_and_keeps_joins_working<D: Database>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let mut db = Fixture::<D>::new(&base, "place").await?;
    let before = db.texts("SELECT email FROM users ORDER BY id").await?;
    let rules = config("place", RULES)?;

    // Slices of seven rows cut the twenty users.
    let done =
        tapas::command::sanitize_command(&[rules], &db.url, &apply("s3cret"), Transaction::Run, 7)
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
    let changed = "SELECT COUNT(*) FROM users \
                   WHERE email LIKE 'person%' OR notes <> 'Redacted' OR ssn < 900000000";
    assert_eq!(db.count(changed).await?, 0);
    let empty = "SELECT COUNT(*) FROM users WHERE email IS NULL OR email = ''";
    assert_eq!(db.count(empty).await?, 6);
    // Orders held their user's email in capitals; the 14 users with an email have two orders
    // each, which still match the user's new email.
    let matching = "SELECT COUNT(*) FROM orders o JOIN users u ON u.id = o.user_id \
                    WHERE o.customer_email = u.email AND u.email <> ''";
    assert_eq!(db.count(matching).await?, 2 * 14);
    // Another table's email column made the same fake from the same value.
    assert_eq!(
        db.count("SELECT COUNT(*) FROM audit_log a JOIN users u ON u.id = 1 AND a.email = u.email")
            .await?,
        1
    );
    // The ssn column is numeric, and the date column a date.
    assert_eq!(
        db.count("SELECT COUNT(*) FROM users WHERE ssn >= 900000000")
            .await?,
        20
    );
    assert_eq!(
        db.count(
            "SELECT COUNT(*) FROM orders \
             WHERE placed_on <> '2024-05-17' AND placed_on < '2006-01-01'"
        )
        .await?,
        40
    );
    assert_eq!(
        db.count("SELECT COUNT(*) FROM users WHERE notes = 'Redacted'")
            .await?,
        20
    );
    // A card fake in bytes, NULL for a UUID, a date for a date, a timestamp for a timestamp.
    let shapes = "SELECT COUNT(*) FROM users WHERE external_id IS NULL \
                  AND born < '2006-01-01' AND LENGTH(token) = 16";
    assert_eq!(db.count(shapes).await?, 20);
    let stamps = "SELECT COUNT(*) FROM orders WHERE placed_at < '2006-01-01'";
    assert_eq!(db.count(stamps).await?, 40);
    db.finish().await
}

pub async fn the_same_secret_makes_the_same_fakes_and_another_does_not<D: Database>() -> Result<()>
{
    let Some(base) = D::url() else { return Ok(()) };
    let rules = config("secret", RULES)?;
    let mut emails = Vec::new();
    for (name, secret) in [("one", "alpha"), ("two", "alpha"), ("three", "beta")] {
        let mut db = Fixture::<D>::new(&base, name).await?;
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

pub async fn a_script_ending_in_gz_in_any_case_is_gzipped_and_leaves_no_partial_file<
    D: Database,
>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let rules = config("script-gz", RULES)?;
    let scripted = Fixture::<D>::new(&base, "script_gz").await?;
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
    assert!(script.contains(&placeholder::<D>()), "{script}");
    assert!(
        !partial.exists(),
        "the script was written whole, then moved"
    );
    scripted.finish().await
}

pub async fn a_script_makes_what_running_it_in_place_makes<D: Database>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let rules = config("script", RULES)?;
    for (name, transaction) in [("run", Transaction::Run), ("table", Transaction::Table)] {
        let mut applied = Fixture::<D>::new(&base, &format!("applied_{name}")).await?;
        let mut scripted = Fixture::<D>::new(&base, &format!("scripted_{name}")).await?;
        tapas::command::sanitize_command(
            std::slice::from_ref(&rules),
            &applied.url,
            &apply("shared"),
            transaction,
            7,
        )
        .await?;

        let path: PathBuf =
            env::temp_dir().join(format!("tapas-sanitize-{name}-{}.sql", process::id()));
        let done = tapas::command::sanitize_command(
            std::slice::from_ref(&rules),
            &scripted.url,
            &Mode::File(path.clone()),
            transaction,
            7,
        )
        .await?;
        assert_eq!(done.tables.len(), 3);
        let script = fs::read_to_string(&path)?;
        fs::remove_file(&path)?;
        assert!(!script.contains("shared"), "the secret isn't in the script");
        assert!(script.contains(&placeholder::<D>()), "{script}");
        // Slices of seven rows cut the twenty users, with no gap at either end.
        let quote = D::QUOTE;
        assert!(
            script.contains(&format!("WHERE {quote}id{quote} <= ")),
            "{script}"
        );
        assert!(
            script.contains(&format!("WHERE {quote}id{quote} > ")),
            "{script}"
        );

        let script = script.replace("<your secret>", "shared");
        scripted.connection.execute(&script).await?;
        for query in [
            "SELECT CONCAT_WS('|', email, first_name, ssn, born, notes), token, external_id \
             FROM users ORDER BY id",
            "SELECT CONCAT_WS('|', customer_email, placed_on, placed_at) FROM orders ORDER BY id",
        ] {
            assert_eq!(
                applied.connection.rows(query).await?,
                scripted.connection.rows(query).await?,
                "{name}: {query}"
            );
        }
        applied.finish().await?;
        scripted.finish().await?;
    }
    Ok(())
}

pub async fn a_second_run_leaves_a_sanitized_database_alone<D: Database>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let mut db = Fixture::<D>::new(&base, "twice").await?;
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

pub async fn refuses_a_column_that_a_foreign_key_follows<D: Database>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let db = Fixture::<D>::new(&base, "reference").await?;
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
CREATE TABLE b_unique (id INT PRIMARY KEY, email VARCHAR(50), CONSTRAINT b_email UNIQUE (email));
INSERT INTO a_first VALUES (1, 'a@x.com'), (2, 'b@x.com');
INSERT INTO b_unique VALUES (1, 'a@x.com'), (2, 'b@x.com');
"#;

async fn failing<D: Database>(base: &str, name: &str) -> Result<(Fixture<D>, String)> {
    let db = Fixture::with(base, name, FAILING_SCHEMA).await?;
    let rules = config(name, "sanitize:\n  columns:\n    email: { value: same }\n")?;
    Ok((db, rules))
}

/// `scheme://host:port/database`, as errors name a target: the URL without its user and password.
fn target_of<D: Database>(url: &str) -> String {
    let (_, place) = url.rsplit_once('@').expect("the URL names a user");
    format!("{}://{place}", D::SCHEME)
}

pub async fn one_transaction_leaves_the_database_as_it_was_when_a_table_fails<D: Database>()
-> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let (mut db, rules) = failing::<D>(&base, "all_or_nothing").await?;
    let error =
        tapas::command::sanitize_command(&[rules], &db.url, &apply("k"), Transaction::Run, 50_000)
            .await
            .expect_err("b_unique fails");
    let message = render(&error, Values::Hidden);
    let target = target_of::<D>(&db.url);
    let quote = D::QUOTE;
    assert!(
        message.starts_with(&format!(
            "Error: sanitizing b_unique on the target ({target})\n\
             \n\
             Caused by:\n    \
             0: running statement 2 of 2: UPDATE {quote}b_unique{quote} SET …\n    \
             1: {}",
            D::DUPLICATE_KEY
        )),
        "{message}"
    );
    assert!(
        message
            .ends_with("\n\nhint: nothing was changed: --transaction run rolls back every table"),
        "{message}"
    );
    assert_eq!(
        db.count("SELECT COUNT(*) FROM a_first WHERE email = 'same'")
            .await?,
        0,
        "a_first was rolled back"
    );
    assert_eq!(db.count("SELECT COUNT(*) FROM _tapas_sanitized").await?, 0);
    db.finish().await
}

pub async fn a_duplicate_key_shows_its_value_only_with_debug<D: Database>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let (db, rules) = failing::<D>(&base, "sanitize_debug").await?;
    // The database's own message: from what it says about the duplicate key to the hint.
    let reason = |debug: Option<&str>| -> Result<String> {
        let output = tapas_command()
            .args([
                "sanitize", &rules, "--yes", "--secret", "k", "--target", &db.url,
            ])
            .args(debug)
            .output()?;
        let stderr = String::from_utf8(output.stderr)?;
        let start = stderr
            .find(D::DUPLICATE_KEY)
            .with_context(|| format!("b_unique refuses the duplicate key: {stderr}"))?;
        let reason = &stderr[start..];
        let end = reason.find("\n\n").unwrap_or(reason.len());
        Ok(reason[..end].to_owned())
    };
    // Each run rolls back, so the second fails the same way.
    let hidden = reason(None)?;
    let shown = reason(Some("--debug"))?;
    assert!(
        !hidden.contains("same") && hidden.contains("<hidden>"),
        "keeps the value out without --debug: {hidden}"
    );
    assert!(
        shown.contains("same"),
        "shows the duplicate value with --debug: {shown}"
    );
    db.finish().await
}

pub async fn a_table_by_table_run_keeps_the_tables_it_finished<D: Database>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let (mut db, rules) = failing::<D>(&base, "by_table").await?;
    let error = tapas::command::sanitize_command(
        std::slice::from_ref(&rules),
        &db.url,
        &apply("k"),
        Transaction::Table,
        50_000,
    )
    .await
    .expect_err("b_unique fails");
    let message = render(&error, Values::Hidden);
    assert!(
        message.ends_with(
            "\n\nhint: a_first was committed and noted in _tapas_sanitized; a re-run skips it"
        ),
        "{message}"
    );
    assert_eq!(
        db.count("SELECT COUNT(*) FROM a_first WHERE email = 'same'")
            .await?,
        2,
        "a_first committed"
    );
    // Fix the cause, run again: a_first is skipped, so it isn't sanitized twice.
    db.connection
        .execute("ALTER TABLE b_unique DROP CONSTRAINT b_email")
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

pub async fn refuses_a_rule_for_a_table_the_database_lacks<D: Database>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let db = Fixture::<D>::new(&base, "typo").await?;
    let rules = config(
        "typo",
        "sanitize:\n  tables:\n    userz:\n      email: null\n",
    )?;
    let error =
        tapas::command::sanitize_command(&[rules], &db.url, &apply("k"), Transaction::Run, 50_000)
            .await
            .expect_err("no table userz");
    let target = target_of::<D>(&db.url);
    assert!(
        error.to_string().ends_with(&format!(
            "sanitize.tables.userz: the target ({target}) has no table userz"
        )),
        "{error}"
    );
    db.finish().await
}

pub async fn an_empty_database_has_nothing_to_sanitize<D: Database>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let db = Fixture::<D>::with(&base, "empty", "").await?;
    let rules = config("empty", RULES)?;
    let error = tapas::command::sanitize_command(
        std::slice::from_ref(&rules),
        &db.url,
        &apply("k"),
        Transaction::Run,
        7,
    )
    .await
    .expect_err("there are no tables");
    assert_eq!(
        render(&error, Values::Hidden),
        format!(
            "Error: the target ({}) has no tables, so there is nothing to sanitize{}",
            target_of::<D>(&db.url),
            D::NO_TABLES_HINT
        )
    );
    db.finish().await
}

pub async fn a_dry_run_prints_the_sql_and_changes_nothing<D: Database>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let mut db = Fixture::<D>::new(&base, "dry").await?;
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
    let quote = D::QUOTE;
    assert!(
        sql.contains(&format!(
            "UPDATE {quote}users{quote} SET {quote}email{quote} = CASE WHEN"
        )),
        "{sql}"
    );
    assert!(sql.contains(&placeholder::<D>()), "{sql}");
    assert_eq!(
        before,
        db.texts("SELECT email FROM users ORDER BY id").await?
    );
    // It wrote nothing, not even the table that notes finished ones.
    assert_eq!(
        db.count(&format!(
            "SELECT COUNT(*) FROM information_schema.tables \
             WHERE table_schema = {} AND table_name = '_tapas_sanitized'",
            D::CURRENT_SCHEMA
        ))
        .await?,
        0
    );
    db.finish().await
}

pub async fn slice_rows_sets_the_rows_of_each_update<D: Database>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let db = Fixture::<D>::with(
        &base,
        "slices",
        "CREATE TABLE users (id INT PRIMARY KEY, email VARCHAR(100));
         INSERT INTO users VALUES (1, 'ana@corp.com'), (2, 'bo@corp.com'), (3, 'cy@corp.com');",
    )
    .await?;
    let rules = config(
        "slices",
        "sanitize:\n  tables:\n    users:\n      email: { fake: email }\n",
    )?;
    // What follows each UPDATE's one assignment: the keys of its slice.
    let slices = |flags: &[&str]| -> Result<Vec<String>> {
        let output = tapas_command()
            .args(["sanitize", &rules, "--dry-run", "--target", &db.url])
            .args(flags)
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let sql = String::from_utf8(output.stdout)?;
        let updates = sql.lines().filter(|line| line.starts_with("UPDATE "));
        Ok(updates
            .filter_map(|update| update.rsplit_once(" END"))
            .map(|(_, slice)| slice.to_string())
            .collect())
    };
    let id = format!("{quote}id{quote}", quote = D::QUOTE);

    assert_eq!(
        slices(&["--slice-rows", "2"])?,
        [format!(" WHERE {id} <= 2;"), format!(" WHERE {id} > 2;")]
    );
    assert_eq!(slices(&[])?, [";"], "50000 rows by default");
    assert_eq!(
        slices(&["--slice-rows", "0"])?,
        [
            format!(" WHERE {id} <= 1;"),
            format!(" WHERE {id} > 1 AND {id} <= 2;"),
            format!(" WHERE {id} > 2 AND {id} <= 3;"),
            format!(" WHERE {id} > 3;"),
        ],
        "an UPDATE needs a row, so 0 means 1"
    );
    db.finish().await
}
