//! `--truncate`, `--create` and `--force-create` on Postgres. The scenarios both databases share
//! are in `tests/scenarios/make_ready.rs`.

use anyhow::Result;
use tapas::Options;
use tapas::output::{Create, Transaction};

use super::scenarios::Database;
use super::scenarios::finish;
use super::scenarios::make_ready::{self, run};
use super::support::Postgres;

#[tokio::test(flavor = "multi_thread")]
async fn truncate_empties_the_tables_first_even_with_foreign_keys() -> Result<()> {
    make_ready::truncate_empties_the_tables_first_even_with_foreign_keys::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn without_truncate_the_targets_rows_stay() -> Result<()> {
    make_ready::without_truncate_the_targets_rows_stay::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn create_makes_the_missing_tables_and_keeps_the_existing_ones() -> Result<()> {
    make_ready::create_makes_the_missing_tables_and_keeps_the_existing_ones::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn force_create_replaces_the_tables_and_leaves_the_others_alone() -> Result<()> {
    make_ready::force_create_replaces_the_tables_and_leaves_the_others_alone::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn create_and_truncate_together_make_what_is_missing_and_empty_the_rest() -> Result<()> {
    make_ready::create_and_truncate_together_make_what_is_missing_and_empty_the_rest::<Postgres>()
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_in_one_transaction_leaves_the_new_tables_empty() -> Result<()> {
    make_ready::a_failed_run_in_one_transaction_leaves_the_new_tables_empty::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_with_truncate_loads_into_empty_tables_and_into_ones_with_stale_rows() -> Result<()>
{
    make_ready::a_file_with_truncate_loads_into_empty_tables_and_into_ones_with_stale_rows::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_with_create_makes_the_missing_tables_and_keeps_the_existing_ones() -> Result<()> {
    make_ready::a_file_with_create_makes_the_missing_tables_and_keeps_the_existing_ones::<Postgres>(
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_with_force_create_replaces_the_tables_and_leaves_the_others_alone() -> Result<()> {
    make_ready::a_file_with_force_create_replaces_the_tables_and_leaves_the_others_alone::<Postgres>().await
}

/// Tables whose ids the database numbers itself, as only Postgres's catalogs describe them.
const IDENTITIES: &str = "
CREATE TABLE users (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  name varchar(100) NOT NULL DEFAULT 'nobody'
);
CREATE TABLE orders (
  id serial PRIMARY KEY,
  user_id bigint NOT NULL REFERENCES users (id),
  total numeric(10, 2)
);
";

const SEED: &str = "
INSERT INTO users (id, name) OVERRIDING SYSTEM VALUE VALUES (1, 'ana'), (2, 'bo');
INSERT INTO orders (id, user_id, total) VALUES (10, 1, 5.5), (20, 2, 6.5);
";

/// A source with `IDENTITIES` and `SEED`, and a target with `target_schema`, called
/// `tapas_{name}_source` and `_target`. Returns a connection to the target.
async fn databases(base: &str, name: &str, target_schema: &str) -> Result<Postgres> {
    Postgres::create(base, &format!("tapas_{name}_source"), IDENTITIES)
        .await?
        .execute(SEED)
        .await?;
    Postgres::create(base, &format!("tapas_{name}_target"), target_schema).await
}

#[tokio::test(flavor = "multi_thread")]
async fn create_builds_the_missing_tables_with_identities_and_a_key() -> Result<()> {
    let Some(base) = Postgres::url() else {
        return Ok(());
    };
    let name = "pg_prep_create";
    let mut target = databases(&base, name, "").await?;

    let options = Options {
        create: Create::Missing,
        ..Options::default()
    };
    run(&base, name, options).await?;
    // A second run finds the tables and carries on.
    run(&base, name, options).await?;

    assert_eq!(target.count("users").await?, 2);
    assert_eq!(target.count("orders").await?, 2);
    let columns = target
        .rows(
            "SELECT column_name, data_type, is_nullable, is_identity \
             FROM information_schema.columns WHERE table_name = 'users' ORDER BY ordinal_position",
        )
        .await?;
    let shown: Vec<Vec<&str>> = columns
        .iter()
        .map(|row| {
            row.iter()
                .map(|value| value.as_deref().unwrap_or(""))
                .collect()
        })
        .collect();
    assert_eq!(
        shown,
        [
            vec!["id", "bigint", "NO", "YES"],
            vec!["name", "character varying", "NO", "NO"]
        ]
    );
    let key = target
        .scalar(
            "SELECT count(*) FROM pg_constraint \
             WHERE conrelid = 'orders'::regclass AND contype = 'p'",
        )
        .await?;
    assert_eq!(key, "1", "orders has its primary key");
    // The sequences moved past the copied rows, so the database can number a new one itself.
    target
        .execute("INSERT INTO orders (user_id, total) VALUES (1, 1)")
        .await?;
    assert_eq!(target.count("orders").await?, 3);
    finish::<Postgres>(&base, name).await
}

/// MySQL commits a DROP TABLE as it runs, so only Postgres can put the old tables back.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_in_one_transaction_puts_the_old_tables_back() -> Result<()> {
    let Some(base) = Postgres::url() else {
        return Ok(());
    };
    let name = "pg_prep_undo";
    let mut target = databases(&base, name, IDENTITIES).await?;
    target
        .execute("INSERT INTO users (name) VALUES ('keep me')")
        .await?;

    // Postgres runs DDL in the transaction, so the failed run undoes the drop too.
    let options = Options {
        create: Create::Replace,
        transaction: Transaction::Run,
        max_rows: Some(3),
        ..Options::default()
    };
    run(&base, name, options)
        .await
        .expect_err("the cap stops the run");

    assert_eq!(target.scalar("SELECT name FROM users").await?, "keep me");
    finish::<Postgres>(&base, name).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_says_what_it_does_to_the_tables_before_the_first_row() -> Result<()> {
    make_ready::a_run_says_what_it_does_to_the_tables_before_the_first_row::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_waits_for_the_target_to_prepare_its_tables_before_it_extracts() -> Result<()> {
    make_ready::a_run_waits_for_the_target_to_prepare_its_tables_before_it_extracts::<Postgres>()
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn reading_the_definitions_says_how_many_were_read() -> Result<()> {
    make_ready::reading_the_definitions_says_how_many_were_read::<Postgres>().await
}
