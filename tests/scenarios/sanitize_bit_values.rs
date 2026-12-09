//! A `value` rule on a `BIT` column stores that value, whichever way the rules are applied. One
//! database's `BIT` holds a number and the other's a string of bits, so the rule spells the value
//! the way its database reads it, and the scenario compares what lands as bits.

use std::{env, fs, process};

use anyhow::{Context, Result};
use tapas::output::Transaction;
use tapas::sanitize::in_place::Mode;
use tapas::{Config, Options, Output, Plan};

use super::{Database, finish};

const SCHEMA: &str = "CREATE TABLE devices \
                      (id INT PRIMARY KEY, flags BIT(8), active BIT(1), pin BIT(4), kept BIT(4));";

// Device 2 has no bits, which every rule leaves as they are.
const SEED: &str = "INSERT INTO devices VALUES \
                    (1, B'11110000', B'0', B'1001', B'0110'), (2, NULL, NULL, NULL, NULL);";

const SAMPLERS: &str = "samplers:\n  - table: devices\n    limit: all\n";

/// Rules that set `flags` to `00000111` and `active` to `1`, empty `pin`, and keep `kept` from a
/// rule that would empty it.
fn rules<D: Database>() -> String {
    format!(
        "
sanitize:
  columns:
    kept: null
  tables:
    devices:
      flags: {{ value: {} }}
      active: {{ value: {} }}
      pin: null
      kept: keep
",
        D::bit_value("00000111"),
        D::bit_value("1")
    )
}

/// What the rules make of the seed.
const SANITIZED: [&str; 2] = [
    "1: flags set, active set, pin null, kept original",
    "2: flags null, active null, pin null, kept null",
];

/// Each device of `database`, with what each column holds: `null`, `set` for the bits the rules
/// write, `original` for the seed's, or `other`.
async fn devices<D: Database>(database: &mut D) -> Result<Vec<String>> {
    let state = |column: &str, set: &str, original: &str| {
        format!(
            "CASE WHEN {column} IS NULL THEN 'null' WHEN {column} = B'{set}' THEN 'set' \
             WHEN {column} = B'{original}' THEN 'original' ELSE 'other' END"
        )
    };
    let query = format!(
        "SELECT id, {}, {}, {}, {} FROM devices ORDER BY id",
        state("flags", "00000111", "11110000"),
        state("active", "1", "0"),
        state("pin", "1111", "1001"),
        state("kept", "1111", "0110"),
    );
    let rows = database.rows(&query).await?;
    Ok(rows
        .iter()
        .map(|row| {
            let text = |index: usize| row[index].as_deref().unwrap_or_default();
            format!(
                "{}: flags {}, active {}, pin {}, kept {}",
                text(0),
                text(1),
                text(2),
                text(3),
                text(4)
            )
        })
        .collect())
}

/// A seeded `tapas_{name}_source` and an empty `tapas_{name}_target`. Returns the source's URL and
/// a connection to the target.
async fn databases<D: Database>(base: &str, name: &str) -> Result<(String, D)> {
    let mut source = D::create(base, &format!("tapas_{name}_source"), SCHEMA).await?;
    source.execute(SEED).await?;
    let target = D::create(base, &format!("tapas_{name}_target"), SCHEMA).await?;
    Ok((format!("{base}/tapas_{name}_source"), target))
}

fn plan<D: Database>() -> Result<Plan> {
    let config: Config = format!("{SAMPLERS}{}", rules::<D>()).parse()?;
    Plan::try_new(config, None)
}

pub async fn a_run_to_a_file_stores_the_value_of_a_bit_column<D: Database>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let name = "bit_values_file";
    let (source, mut target) = databases::<D>(&base, name).await?;
    let output = env::temp_dir().join(format!("tapas-{name}-{}.sql", process::id()));

    tapas::command::run(
        plan::<D>()?,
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
        .with_context(|| format!("loading the SQL file:\n{sample}"))?;

    assert_eq!(devices(&mut target).await?, SANITIZED, "{sample}");
    finish::<D>(&base, name).await
}

pub async fn a_run_into_a_target_stores_the_value_of_a_bit_column<D: Database>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let name = "bit_values_target";
    let (source, mut target) = databases::<D>(&base, name).await?;

    tapas::command::run(
        plan::<D>()?,
        &source,
        2,
        &Output::Database(format!("{base}/tapas_{name}_target")),
        Options::default(),
    )
    .await?;

    assert_eq!(devices(&mut target).await?, SANITIZED);
    finish::<D>(&base, name).await
}

pub async fn sanitize_in_place_stores_the_value_of_a_bit_column<D: Database>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let name = "tapas_bit_values_place";
    let mut database = D::create(&base, name, SCHEMA).await?;
    database.execute(SEED).await?;
    let rules_file = env::temp_dir().join(format!("tapas-bit-values-place-{}.yml", process::id()));
    fs::write(&rules_file, rules::<D>())?;

    let done = tapas::command::sanitize_command(
        &[rules_file.display().to_string()],
        &format!("{base}/{name}"),
        &Mode::Apply {
            secret: "s3cret".to_string(),
        },
        Transaction::Run,
        50_000,
    )
    .await?;
    fs::remove_file(&rules_file)?;

    assert_eq!(done.tables, ["devices"]);
    assert_eq!(devices(&mut database).await?, SANITIZED);
    D::drop_database(&base, name).await
}
