//! `tapas init` on MySQL. The scenarios both databases share are in `tests/scenarios/init.rs`.

use std::{env, fs, process};

use anyhow::Result;

use super::scenarios::Database;
use super::scenarios::init::{self, tapas, text};
use super::support::MySql;

#[tokio::test]
async fn drafts_a_config_that_passes_strict_validation_and_runs() -> Result<()> {
    init::drafts_a_config_that_passes_strict_validation_and_runs::<MySql>().await
}

#[tokio::test]
async fn refuses_a_source_with_no_tables() -> Result<()> {
    init::refuses_a_source_with_no_tables::<MySql>().await
}

#[tokio::test]
async fn drafts_null_for_a_bit_column_the_run_then_accepts() -> Result<()> {
    init::drafts_null_for_a_bit_column_the_run_then_accepts::<MySql>().await
}

#[tokio::test]
async fn drafts_null_for_a_birth_year_the_run_then_accepts() -> Result<()> {
    let Some(base) = MySql::url() else {
        return Ok(());
    };
    let database = "tapas_init_year";
    MySql::create(
        &base,
        database,
        "CREATE TABLE people (id INT PRIMARY KEY, birth_year YEAR);
         INSERT INTO people VALUES (1, 1990), (2, 2001);",
    )
    .await?;
    let source = format!("{base}/{database}");
    let config = env::temp_dir().join(format!("tapas-init-year-{}.yml", process::id()));
    let sample = env::temp_dir().join(format!("tapas-init-year-{}.sql", process::id()));
    let config_arg = config.to_str().expect("the path is UTF-8");
    let sample_arg = sample.to_str().expect("the path is UTF-8");
    fs::remove_file(&config).ok();

    let written = tapas(&["init", "--source", &source, "-o", config_arg])?;
    assert!(written.status.success(), "{}", text(&written.stderr));
    let draft = fs::read_to_string(&config)?;
    assert!(
        draft.contains("      birth_year: null  # looks like a date of birth; NULL, since"),
        "a YEAR holds numbers, so a text fake can't fill it:\n{draft}"
    );

    let ran = tapas(&[config_arg, "--source", &source, "-o", sample_arg])?;
    assert!(ran.status.success(), "{}", text(&ran.stderr));

    fs::remove_file(&config)?;
    fs::remove_file(&sample)?;
    MySql::drop_database(&base, database).await
}
