//! A rule that a `BIT` column can't hold is refused before anything is read or written, by a run
//! and by `tapas sanitize`: no fake makes bits, and a `value` must be one the column takes. Which
//! values those are differs, so each database names the ones it refuses.

use std::{env, fs, process};

use anyhow::Result;
use tapas::output::Transaction;
use tapas::report::{Values, render};
use tapas::sanitize::in_place::Mode;
use tapas::{Config, Options, Output, Plan};

use super::{Database, finish};

const SCHEMA: &str = "CREATE TABLE devices (id INT PRIMARY KEY, flags BIT(8));";

// Device 2 has no bits.
const SEED: &str = "INSERT INTO devices VALUES (1, B'10101010'), (2, NULL);";

const SAMPLERS: &str = "samplers:\n  - table: devices\n    limit: all\n";

/// The fakes of digits, which a number column takes, and one of text.
const FAKES: [&str; 3] = ["ssn", "credit_card", "email"];

/// How many devices of `database` still hold the seed's bits, and how many none.
async fn untouched<D: Database>(database: &mut D) -> Result<(String, String)> {
    let original = database
        .scalar("SELECT COUNT(*) FROM devices WHERE flags = B'10101010'")
        .await?;
    let empty = database
        .scalar("SELECT COUNT(*) FROM devices WHERE flags IS NULL")
        .await?;
    Ok((original, empty))
}

pub async fn refuses_a_rule_a_bit_column_cannot_hold_before_it_writes_anything<D: Database>()
-> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let name = "bit_refusals";
    let mut source = D::create(&base, &format!("tapas_{name}_source"), SCHEMA).await?;
    source.execute(SEED).await?;
    let mut target = D::create(&base, &format!("tapas_{name}_target"), SCHEMA).await?;
    let source_url = format!("{base}/tapas_{name}_source");

    let fakes = FAKES.iter().map(|fake| {
        (
            format!("{{ fake: {fake} }}"),
            "holds bits, and no fake makes them".to_string(),
        )
    });
    let values = D::REFUSED_BIT_VALUES
        .iter()
        .map(|(value, refusal)| (format!("{{ value: {value} }}"), (*refusal).to_string()));
    let rules: Vec<(String, String)> = fakes.chain(values).collect();
    for (rule, refusal) in &rules {
        let sanitize = format!("sanitize:\n  tables:\n    devices:\n      flags: {rule}\n");

        let config: Config = format!("{SAMPLERS}{sanitize}").parse()?;
        let error = tapas::command::run(
            Plan::try_new(config, None)?,
            &source_url,
            2,
            &Output::Database(format!("{base}/tapas_{name}_target")),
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
            format!("Error: config sanitize.tables.devices.flags: devices.flags {refusal}"),
            "a run with `{rule}`"
        );
        assert_eq!(target.count("devices").await?, 0, "`{rule}` wrote nothing");

        let rules_file = env::temp_dir().join(format!("tapas-bit-refusals-{}.yml", process::id()));
        fs::write(&rules_file, &sanitize)?;
        let rules_arg = rules_file.display().to_string();
        let result = tapas::command::sanitize_command(
            std::slice::from_ref(&rules_arg),
            &source_url,
            &Mode::Apply {
                secret: "s3cret".to_string(),
            },
            Transaction::Run,
            50_000,
        )
        .await;
        fs::remove_file(&rules_file)?;
        assert_eq!(
            untouched(&mut source).await?,
            ("1".to_string(), "1".to_string()),
            "`{rule}` changed nothing in place"
        );
        let error = result.expect_err(rule);
        assert_eq!(
            render(&error, Values::Hidden),
            format!("Error: {rules_arg} sanitize.tables.devices.flags: devices.flags {refusal}"),
            "tapas sanitize with `{rule}`"
        );
    }

    finish::<D>(&base, name).await
}
