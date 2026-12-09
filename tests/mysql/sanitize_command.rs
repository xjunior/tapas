//! `tapas sanitize` on MySQL. The scenarios both databases share are in
//! `tests/scenarios/sanitize_command.rs`.

use std::{env, fs, process};

use anyhow::Result;
use tapas::output::Transaction;
use tapas::report::{Values, render};
use tapas::sanitize::in_place::Mode;

use super::scenarios::sanitize_command;
use super::support::{MySql, url};

#[tokio::test(flavor = "multi_thread")]
async fn sanitizes_in_place_and_keeps_joins_working() -> Result<()> {
    sanitize_command::sanitizes_in_place_and_keeps_joins_working::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_same_secret_makes_the_same_fakes_and_another_does_not() -> Result<()> {
    sanitize_command::the_same_secret_makes_the_same_fakes_and_another_does_not::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_ending_in_gz_in_any_case_is_gzipped_and_leaves_no_partial_file() -> Result<()> {
    sanitize_command::a_script_ending_in_gz_in_any_case_is_gzipped_and_leaves_no_partial_file::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_makes_what_running_it_in_place_makes() -> Result<()> {
    sanitize_command::a_script_makes_what_running_it_in_place_makes::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_run_leaves_a_sanitized_database_alone() -> Result<()> {
    sanitize_command::a_second_run_leaves_a_sanitized_database_alone::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_a_column_that_a_foreign_key_follows() -> Result<()> {
    sanitize_command::refuses_a_column_that_a_foreign_key_follows::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn one_transaction_leaves_the_database_as_it_was_when_a_table_fails() -> Result<()> {
    sanitize_command::one_transaction_leaves_the_database_as_it_was_when_a_table_fails::<MySql>()
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_duplicate_key_shows_its_value_only_with_debug() -> Result<()> {
    sanitize_command::a_duplicate_key_shows_its_value_only_with_debug::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_table_by_table_run_keeps_the_tables_it_finished() -> Result<()> {
    sanitize_command::a_table_by_table_run_keeps_the_tables_it_finished::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_a_rule_for_a_table_the_database_lacks() -> Result<()> {
    sanitize_command::refuses_a_rule_for_a_table_the_database_lacks::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_database_has_nothing_to_sanitize() -> Result<()> {
    sanitize_command::an_empty_database_has_nothing_to_sanitize::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dry_run_prints_the_sql_and_changes_nothing() -> Result<()> {
    sanitize_command::a_dry_run_prints_the_sql_and_changes_nothing::<MySql>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn slice_rows_sets_the_rows_of_each_update() -> Result<()> {
    sanitize_command::slice_rows_sets_the_rows_of_each_update::<MySql>().await
}

/// A MySQL URL may name no database, and then the target has no tables. A Postgres URL without
/// one connects to the database named after its user.
#[tokio::test(flavor = "multi_thread")]
async fn a_url_without_a_database_has_nothing_to_sanitize_and_says_to_name_one() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let rules = env::temp_dir().join(format!("tapas-sanitize-no-database-{}.yml", process::id()));
    fs::write(&rules, "sanitize:\n  columns:\n    email: null\n")?;
    let secret = Mode::Apply {
        secret: "k".to_string(),
    };

    let error = tapas::command::sanitize_command(
        &[rules.display().to_string()],
        &base,
        &secret,
        Transaction::Run,
        7,
    )
    .await
    .expect_err("no database, so no tables");
    fs::remove_file(&rules)?;
    let (_, place) = base.rsplit_once('@').expect("the URL names a user");
    assert_eq!(
        render(&error, Values::Hidden),
        format!(
            "Error: the target (mysql://{place}) has no tables, so there is nothing to sanitize\n\
             \n\
             hint: the URL names no database; add it, as in mysql://user@host:3306/shop"
        )
    );
    Ok(())
}
