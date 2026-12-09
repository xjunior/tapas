//! The gaps sanitizing keeps: a NULL, an empty text and an empty binary value stay as they are,
//! whichever way the rules are applied.

use std::{env, fs, process};

use anyhow::{Context, Result};
use tapas::output::Transaction;
use tapas::sanitize::in_place::Mode;
use tapas::{Config, Options, Output, Plan};

use super::{Database, finish};

fn schema<D: Database>() -> String {
    format!(
        "CREATE TABLE files (id INT PRIMARY KEY, token {}, label VARCHAR(40));",
        D::BINARY
    )
}

// File 1 is full, file 2 holds empty values and file 3 none. File 4's label is text that one
// database writes the way it writes a token of no bytes, and text all the same.
fn seed<D: Database>() -> String {
    format!(
        r"INSERT INTO files VALUES
          (1, {}, 'full'), (2, {}, ''), (3, NULL, NULL), (4, NULL, '\x');",
        D::bytes("'secret'"),
        D::bytes("''")
    )
}

const SAMPLERS: &str = "samplers:\n  - table: files\n    limit: all\n";

const RULES: &str = "
sanitize:
  tables:
    files:
      token: { value: Redacted }
      label: { value: Redacted }
";

/// What sanitizing makes of the seed: every value is replaced, and every gap stays.
const SANITIZED: [&str; 4] = [
    "1: token replaced, label replaced",
    "2: token empty, label empty",
    "3: token null, label null",
    "4: token null, label replaced",
];

const NULL_RULES: &str = "
sanitize:
  tables:
    files:
      token: null
      label: null
";

/// What a `null` rule makes of the seed: every value becomes NULL, and an empty one stays empty.
const NULLED: [&str; 4] = [
    "1: token null, label null",
    "2: token empty, label empty",
    "3: token null, label null",
    "4: token null, label null",
];

/// Each file of `database`, with what its token and its label hold: `null`, `empty`, `replaced`,
/// or `original` for anything else.
async fn files<D: Database>(database: &mut D) -> Result<Vec<String>> {
    let query = format!(
        "SELECT id, \
         CASE WHEN token IS NULL THEN 'null' WHEN token = {} THEN 'empty' \
         WHEN token = {} THEN 'replaced' ELSE 'original' END, \
         CASE WHEN label IS NULL THEN 'null' WHEN label = '' THEN 'empty' \
         WHEN label = 'Redacted' THEN 'replaced' ELSE 'original' END \
         FROM files ORDER BY id",
        D::bytes("''"),
        D::bytes("'Redacted'")
    );
    let rows = database.rows(&query).await?;
    Ok(rows
        .iter()
        .map(|row| {
            let text = |index: usize| row[index].as_deref().unwrap_or_default();
            format!("{}: token {}, label {}", text(0), text(1), text(2))
        })
        .collect())
}

/// A seeded `tapas_{name}_source` and an empty `tapas_{name}_target`. Returns the source's URL and
/// a connection to the target.
async fn databases<D: Database>(base: &str, name: &str) -> Result<(String, D)> {
    let schema = schema::<D>();
    let mut source = D::create(base, &format!("tapas_{name}_source"), &schema).await?;
    source.execute(&seed::<D>()).await?;
    let target = D::create(base, &format!("tapas_{name}_target"), &schema).await?;
    Ok((format!("{base}/tapas_{name}_source"), target))
}

fn plan(rules: &str) -> Result<Plan> {
    let config: Config = format!("{SAMPLERS}{rules}").parse()?;
    Plan::try_new(config, None)
}

pub async fn a_run_to_a_file_keeps_null_and_empty_values<D: Database>() -> Result<()> {
    a_run_to_a_file::<D>("blanks_file", RULES, SANITIZED).await
}

pub async fn a_run_to_a_file_keeps_empty_values_under_a_null_rule<D: Database>() -> Result<()> {
    a_run_to_a_file::<D>("blanks_null_file", NULL_RULES, NULLED).await
}

/// Runs `rules` from a seeded source to a file, loads it, and checks the files it made.
async fn a_run_to_a_file<D: Database>(name: &str, rules: &str, expected: [&str; 4]) -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let (source, mut target) = databases::<D>(&base, name).await?;
    let output = env::temp_dir().join(format!("tapas-{name}-{}.sql", process::id()));

    tapas::command::run(
        plan(rules)?,
        &source,
        2,
        &Output::File(output.clone()),
        Options::default(),
    )
    .await?;
    let sample = fs::read_to_string(&output)?;
    fs::remove_file(&output)?;
    target
        .execute(&sample)
        .await
        .context("loading the SQL file")?;

    assert_eq!(files(&mut target).await?, expected, "{sample}");
    finish::<D>(&base, name).await
}

pub async fn a_run_into_a_target_keeps_null_and_empty_values<D: Database>() -> Result<()> {
    a_run_into_a_target::<D>("blanks_target", RULES, SANITIZED).await
}

pub async fn a_run_into_a_target_keeps_empty_values_under_a_null_rule<D: Database>() -> Result<()> {
    a_run_into_a_target::<D>("blanks_null_target", NULL_RULES, NULLED).await
}

/// Runs `rules` from a seeded source into a target, and checks the files it holds.
async fn a_run_into_a_target<D: Database>(
    name: &str,
    rules: &str,
    expected: [&str; 4],
) -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let (source, mut target) = databases::<D>(&base, name).await?;

    tapas::command::run(
        plan(rules)?,
        &source,
        2,
        &Output::Database(format!("{base}/tapas_{name}_target")),
        Options::default(),
    )
    .await?;

    assert_eq!(files(&mut target).await?, expected);
    finish::<D>(&base, name).await
}

pub async fn sanitize_in_place_keeps_null_and_empty_values<D: Database>() -> Result<()> {
    sanitize_in_place::<D>("tapas_blanks_place", RULES, SANITIZED).await
}

pub async fn sanitize_in_place_keeps_empty_values_under_a_null_rule<D: Database>() -> Result<()> {
    sanitize_in_place::<D>("tapas_blanks_null_place", NULL_RULES, NULLED).await
}

/// Runs `tapas sanitize` with `rules` on a seeded database, and checks the files it holds.
async fn sanitize_in_place<D: Database>(
    name: &str,
    rules: &str,
    expected: [&str; 4],
) -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let mut database = D::create(&base, name, &schema::<D>()).await?;
    database.execute(&seed::<D>()).await?;
    let path = env::temp_dir().join(format!("{name}-{}.yml", process::id()));
    fs::write(&path, rules)?;

    let done = tapas::command::sanitize_command(
        &[path.display().to_string()],
        &format!("{base}/{name}"),
        &Mode::Apply {
            secret: "s3cret".to_string(),
        },
        Transaction::Run,
        50_000,
    )
    .await?;
    fs::remove_file(&path)?;

    assert_eq!(done.tables, ["files"]);
    assert_eq!(files(&mut database).await?, expected);
    D::drop_database(&base, name).await
}
