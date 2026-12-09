//! `tapas sanitize` against a real Postgres server: in place, as a script, and what it refuses.

use std::{env, fs, process};

use anyhow::Result;
use tapas::output::Transaction;
use tapas::report::render;
use tapas::sanitize::in_place::Mode;
use tokio_postgres::Client;

use super::support::{connect, rows, scalar, url};

const SCHEMA: &str = r#"
CREATE TABLE users (
  id bigint PRIMARY KEY,
  email varchar(255),
  first_name varchar(40),
  ssn integer,
  token bytea,
  external_id uuid,
  born date,
  notes text
);
CREATE TABLE orders (
  id bigint PRIMARY KEY,
  user_id bigint NOT NULL REFERENCES users (id),
  customer_email varchar(255),
  placed_at timestamp
);
CREATE TABLE audit_log (line text, email text);
INSERT INTO users
  SELECT i, CASE WHEN i % 5 = 0 THEN NULL WHEN i % 7 = 0 THEN '' ELSE 'person' || i || '@corp.com' END,
         'First' || i, 123456789 + i, decode(md5(i::text), 'hex'), md5(i::text)::uuid,
         date '1980-01-01' + i, 'secret ' || i
  FROM generate_series(1, 20) i;
INSERT INTO orders
  SELECT id * 10 + k, id, upper(email), timestamp '2024-05-17 10:00:00'
  FROM users, generate_series(1, 2) k;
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
      born: { fake: date_of_birth }
      token: { fake: credit_card }
      external_id: null
    orders:
      placed_at: { fake: date_of_birth }
"#;

async fn database(base: &str, name: &str) -> Result<(Client, String)> {
    let database = format!("tapas_sanitize_{name}");
    let admin = connect(&format!("{base}/postgres")).await?;
    admin
        .batch_execute(&format!("DROP DATABASE IF EXISTS {database}"))
        .await?;
    admin
        .batch_execute(&format!("CREATE DATABASE {database}"))
        .await?;
    let client = connect(&format!("{base}/{database}")).await?;
    client.batch_execute(SCHEMA).await?;
    Ok((client, format!("{base}/{database}")))
}

fn config(name: &str, yaml: &str) -> Result<String> {
    let path = env::temp_dir().join(format!("tapas-pg-sanitize-{name}-{}.yml", process::id()));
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
    let (client, url) = database(&base, "pg_place").await?;
    let rules = config("place", RULES)?;

    let done =
        tapas::command::sanitize_command(&[rules], &url, &apply("s3cret"), Transaction::Run, 7)
            .await?;
    assert_eq!(done.tables, ["audit_log", "orders", "users"]);

    // 14 users have an email; each has two orders, which still match it.
    let joined = "SELECT count(*) FROM orders o JOIN users u ON u.id = o.user_id \
                  WHERE o.customer_email = u.email AND u.email <> ''";
    assert_eq!(scalar(&client, joined).await?, "28");
    let changed = "SELECT count(*) FROM users \
                   WHERE email LIKE 'person%' OR notes <> 'Redacted' OR ssn < 900000000";
    assert_eq!(scalar(&client, changed).await?, "0");
    let empty = "SELECT count(*) FROM users WHERE email IS NULL OR email = ''";
    assert_eq!(scalar(&client, empty).await?, "6");
    // A card fake in bytea, NULL for a uuid, a date for a date, a timestamp for a timestamp.
    let shapes = "SELECT count(*) FROM users WHERE external_id IS NULL \
                  AND born < date '2006-01-01' AND length(token) = 16";
    assert_eq!(scalar(&client, shapes).await?, "20");
    let stamps = "SELECT count(*) FROM orders WHERE placed_at < timestamp '2006-01-01'";
    assert_eq!(scalar(&client, stamps).await?, "40");
    let notes = rows(
        &client,
        "SELECT count(*) FROM audit_log a JOIN users u ON u.id = 1 \
                               AND a.email = u.email",
    )
    .await?;
    assert_eq!(notes[0][0].as_deref(), Some("1"));

    let again = tapas::command::sanitize_command(
        &[config("again", RULES)?],
        &url,
        &apply("s3cret"),
        Transaction::Run,
        7,
    )
    .await?;
    assert!(again.tables.is_empty(), "{again:?}");
    assert_eq!(again.already_done, ["audit_log", "orders", "users"]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_makes_what_running_it_in_place_makes() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let (applied, applied_url) = database(&base, "pg_applied").await?;
    let (scripted, scripted_url) = database(&base, "pg_scripted").await?;
    let rules = config("script", RULES)?;
    tapas::command::sanitize_command(
        std::slice::from_ref(&rules),
        &applied_url,
        &apply("shared"),
        Transaction::Table,
        7,
    )
    .await?;

    let path = env::temp_dir().join(format!("tapas-pg-sanitize-{}.sql", process::id()));
    tapas::command::sanitize_command(
        &[rules],
        &scripted_url,
        &Mode::File(path.clone()),
        Transaction::Table,
        7,
    )
    .await?;
    let script = fs::read_to_string(&path)?;
    fs::remove_file(&path)?;
    assert!(!script.contains("shared"), "the secret isn't in the script");
    scripted
        .batch_execute(&script.replace("<your secret>", "shared"))
        .await?;
    for query in [
        "SELECT concat_ws('|', email, first_name, ssn, encode(token, 'hex'), born, notes) \
         FROM users ORDER BY id",
        "SELECT concat_ws('|', customer_email, placed_at) FROM orders ORDER BY id",
    ] {
        assert_eq!(
            rows(&applied, query).await?,
            rows(&scripted, query).await?,
            "{query}"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_a_column_that_a_foreign_key_follows() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let (_client, url) = database(&base, "pg_reference").await?;
    let rules = config(
        "reference",
        "sanitize:\n  tables:\n    orders:\n      user_id: { value: 1 }\n",
    )?;
    let error = tapas::command::sanitize_command(&[rules], &url, &apply("k"), Transaction::Run, 7)
        .await
        .expect_err("a reference follows user_id");
    assert!(
        error
            .to_string()
            .contains("orders.user_id can't be sanitized, because a reference follows it"),
        "{error}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_schema_has_nothing_to_sanitize_and_says_which_schema_tapas_reads() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let database = "tapas_sanitize_pg_empty";
    let admin = connect(&format!("{base}/postgres")).await?;
    admin
        .batch_execute(&format!("DROP DATABASE IF EXISTS {database}"))
        .await?;
    admin
        .batch_execute(&format!("CREATE DATABASE {database}"))
        .await?;
    let error = tapas::command::sanitize_command(
        &[config("pg_empty", RULES)?],
        &format!("{base}/{database}"),
        &apply("k"),
        Transaction::Run,
        7,
    )
    .await
    .expect_err("there are no tables");
    let message = render(&error);
    assert!(
        message.ends_with(&format!(
            "/{database}) has no tables, so there is nothing to sanitize\n\
             \n\
             hint: tapas reads the tables of current_schema(); for another schema, add \
             ?options=-c%20search_path%3Dapp to the URL"
        )),
        "{message}"
    );
    assert!(
        message.starts_with("Error: the target (postgres://"),
        "{message}"
    );
    Ok(())
}
