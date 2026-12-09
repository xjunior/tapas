//! `tapas init` on Postgres. The scenarios both databases share are in `tests/scenarios/init.rs`.

use std::{env, fs, process};

use anyhow::Result;

use super::scenarios::Database;
use super::scenarios::init::{self, tapas, text};
use super::support::Postgres;

#[tokio::test]
async fn drafts_a_config_that_passes_strict_validation_and_runs() -> Result<()> {
    init::drafts_a_config_that_passes_strict_validation_and_runs::<Postgres>().await
}

#[tokio::test]
async fn refuses_a_source_with_no_tables() -> Result<()> {
    init::refuses_a_source_with_no_tables::<Postgres>().await
}

#[tokio::test]
async fn drafts_null_for_a_bit_column_the_run_then_accepts() -> Result<()> {
    init::drafts_null_for_a_bit_column_the_run_then_accepts::<Postgres>().await
}

#[tokio::test]
async fn drafts_null_for_bit_columns_the_run_then_accepts() -> Result<()> {
    let Some(base) = Postgres::url() else {
        return Ok(());
    };
    let database = "tapas_init_bits";
    Postgres::create(
        &base,
        database,
        "CREATE TABLE people (id integer PRIMARY KEY, ssn_bits bit(9), phone_mask bit varying(16));
         INSERT INTO people VALUES (1, B'101010101', B'1'), (2, B'000000001', B'10');",
    )
    .await?;
    let source = format!("{base}/{database}");
    let config = env::temp_dir().join(format!("tapas-init-bits-{}.yml", process::id()));
    let sample = env::temp_dir().join(format!("tapas-init-bits-{}.sql", process::id()));
    let config_arg = config.to_str().expect("the path is UTF-8");
    let sample_arg = sample.to_str().expect("the path is UTF-8");
    fs::remove_file(&config).ok();

    let written = tapas(&["init", "--source", &source, "-o", config_arg])?;
    assert!(written.status.success(), "{}", text(&written.stderr));
    let draft = fs::read_to_string(&config)?;
    for rule in [
        // An ssn fake is digits, which fit a number and not a string of bits.
        "      ssn_bits: null  # looks like a government ID; NULL, since no fake makes bits",
        "      phone_mask: null  # looks like a phone number; NULL, since no fake makes bits",
    ] {
        assert!(draft.contains(rule), "the draft lacks `{rule}`:\n{draft}");
    }

    let ran = tapas(&[config_arg, "--source", &source, "-o", sample_arg])?;
    assert!(ran.status.success(), "{}", text(&ran.stderr));

    fs::remove_file(&config)?;
    fs::remove_file(&sample)?;
    Postgres::drop_database(&base, database).await
}
