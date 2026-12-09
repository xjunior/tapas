//! Sanitize rules on Postgres's `bit` and `bit varying` columns, which hold strings of bits: what
//! a run writes into a target and into a SQL file, what `tapas sanitize` leaves in place, and
//! what both refuse. MySQL's `bit` holds a number, so the two databases share only the scenarios
//! of `tests/scenarios/sanitize_bit_values.rs` and `tests/scenarios/sanitize_bit_refusals.rs`.

use std::{env, fs, process};

use anyhow::{Context, Result};
use tapas::output::Transaction;
use tapas::report::{Values, render};
use tapas::sanitize::in_place::Mode;
use tapas::{Config, Options, Output, Plan};

use super::scenarios::Database;
use super::support::Postgres;

const SCHEMA: &str = "
CREATE TABLE devices (id integer PRIMARY KEY, flags bit(8), mask bit varying(16), pin bit(4));
";

// Device 2 has no bits and device 3 an empty mask, which every rule leaves as they are.
const SEED: &str = "
INSERT INTO devices VALUES
  (1, B'10101010', B'101', B'1001'), (2, NULL, NULL, NULL), (3, B'00000001', B'', B'0110');
";

const SAMPLERS: &str = "samplers:\n  - table: devices\n    limit: all\n";

const RULES: &str = r#"
sanitize:
  tables:
    devices:
      flags: { value: "00001111" }
      mask: { value: "1" }
      pin: null
"#;

/// Each device as `id|flags|mask|pin`, with `-` for NULL.
const DEVICES: &str = "SELECT concat_ws('|', id, coalesce(flags::text, '-'), \
                       coalesce(mask::text, '-'), coalesce(pin::text, '-')) \
                       FROM devices ORDER BY id";

const ORIGINAL: [&str; 3] = ["1|10101010|101|1001", "2|-|-|-", "3|00000001||0110"];
const SANITIZED: [&str; 3] = ["1|00001111|1|-", "2|-|-|-", "3|00001111||-"];

/// Creates the database `tapas_pg_bits_{name}` with the devices table, seeded when `seeded`.
async fn database(base: &str, name: &str, seeded: bool) -> Result<Postgres> {
    let mut database = Postgres::create(base, &format!("tapas_pg_bits_{name}"), SCHEMA).await?;
    if seeded {
        database.execute(SEED).await?;
    }
    Ok(database)
}

async fn devices(database: &mut Postgres) -> Result<Vec<String>> {
    let rows = database.rows(DEVICES).await?;
    Ok(rows
        .into_iter()
        .filter_map(|mut row| row.remove(0))
        .collect())
}

fn rules_file(name: &str, yaml: &str) -> Result<String> {
    let path = env::temp_dir().join(format!("tapas-pg-bits-{name}-{}.yml", process::id()));
    fs::write(&path, yaml)?;
    Ok(path.display().to_string())
}

fn apply() -> Mode {
    Mode::Apply {
        secret: "s3cret".to_string(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_writes_a_value_and_null_into_bit_columns_of_a_target_and_a_file() -> Result<()> {
    let Some(base) = Postgres::url() else {
        return Ok(());
    };
    database(&base, "run_source", true).await?;
    let mut target = database(&base, "run_target", false).await?;
    let mut loaded = database(&base, "run_loaded", false).await?;
    let config: Config = format!("{SAMPLERS}{RULES}").parse()?;
    let plan = Plan::try_new(config, None)?;
    let source = format!("{base}/tapas_pg_bits_run_source");

    tapas::command::run(
        plan.clone(),
        &source,
        2,
        &Output::Database(format!("{base}/tapas_pg_bits_run_target")),
        Options::default(),
    )
    .await?;
    assert_eq!(devices(&mut target).await?, SANITIZED, "in the target");

    let output = env::temp_dir().join(format!("tapas-pg-bits-{}.sql", process::id()));
    tapas::command::run(
        plan,
        &source,
        2,
        &Output::File(output.clone()),
        Options::default(),
    )
    .await?;
    let sample = fs::read_to_string(&output)?;
    fs::remove_file(&output)?;
    loaded
        .execute(&sample)
        .await
        .context("loading the SQL file")?;
    assert_eq!(devices(&mut loaded).await?, SANITIZED, "from the SQL file");

    for name in ["run_source", "run_target", "run_loaded"] {
        Postgres::drop_database(&base, &format!("tapas_pg_bits_{name}")).await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn sanitize_writes_a_value_and_null_into_bit_columns_in_place() -> Result<()> {
    let Some(base) = Postgres::url() else {
        return Ok(());
    };
    let mut place = database(&base, "place", true).await?;
    let rules = rules_file("place", RULES)?;

    let done = tapas::command::sanitize_command(
        std::slice::from_ref(&rules),
        &format!("{base}/tapas_pg_bits_place"),
        &apply(),
        Transaction::Run,
        50_000,
    )
    .await?;
    assert_eq!(done.tables, ["devices"]);
    assert_eq!(devices(&mut place).await?, SANITIZED);

    fs::remove_file(&rules)?;
    Postgres::drop_database(&base, "tapas_pg_bits_place").await
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_a_rule_that_makes_no_bits_before_it_writes_anything() -> Result<()> {
    let Some(base) = Postgres::url() else {
        return Ok(());
    };
    let mut source = database(&base, "refused_source", true).await?;
    let mut target = database(&base, "refused_target", false).await?;
    let source_url = format!("{base}/tapas_pg_bits_refused_source");

    for (rule, refusal) in [
        (
            // Digits, which a number column takes.
            "flags: { fake: ssn }",
            "devices.flags holds bits, and no fake makes them",
        ),
        (
            "mask: { fake: email }",
            "devices.mask holds bits, and no fake makes them",
        ),
        (
            // A number, and not a string of bits.
            "flags: { value: 12 }",
            "devices.flags holds bits, but `12` isn't made of 0s and 1s",
        ),
        (
            "mask: { value: x0F }",
            "devices.mask holds bits, but `x0F` isn't made of 0s and 1s",
        ),
        (
            "mask: { template: \"{id}\" }",
            "devices.mask holds bits, but a template makes text",
        ),
        (
            "flags: { value: \"111100001\" }",
            "`111100001` has 9 characters, but devices.flags holds 8",
        ),
    ] {
        let sanitize = format!("sanitize:\n  tables:\n    devices:\n      {rule}\n");

        let config: Config = format!("{SAMPLERS}{sanitize}").parse()?;
        let error = tapas::command::run(
            Plan::try_new(config, None)?,
            &source_url,
            2,
            &Output::Database(format!("{base}/tapas_pg_bits_refused_target")),
            // One transaction, so a fake needs no seed.
            Options {
                transaction: Transaction::Run,
                ..Options::default()
            },
        )
        .await
        .expect_err(rule);
        assert_eq!(
            render(&error, Values::Hidden),
            format!(
                "Error: config sanitize.tables.devices.{}: {refusal}",
                column_of(rule)
            ),
            "a run with `{rule}`"
        );
        assert_eq!(target.count("devices").await?, 0, "`{rule}` wrote nothing");

        let rules = rules_file("refused", &sanitize)?;
        let error = tapas::command::sanitize_command(
            std::slice::from_ref(&rules),
            &source_url,
            &apply(),
            Transaction::Run,
            50_000,
        )
        .await
        .expect_err(rule);
        assert_eq!(
            render(&error, Values::Hidden),
            format!(
                "Error: {rules} sanitize.tables.devices.{}: {refusal}",
                column_of(rule)
            ),
            "tapas sanitize with `{rule}`"
        );
        assert_eq!(
            devices(&mut source).await?,
            ORIGINAL,
            "`{rule}` changed nothing"
        );
        fs::remove_file(&rules)?;
    }

    for name in ["refused_source", "refused_target"] {
        Postgres::drop_database(&base, &format!("tapas_pg_bits_{name}")).await?;
    }
    Ok(())
}

/// The column a `column: replacement` rule names.
fn column_of(rule: &str) -> &str {
    let (column, _) = rule.split_once(':').expect("a rule names its column");
    column
}
