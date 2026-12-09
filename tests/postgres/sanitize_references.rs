//! The sanitize rules a run refuses on Postgres because a reference follows their column, from
//! the scenarios in `tests/scenarios/sanitize_references.rs`.

use anyhow::Result;

use super::scenarios::sanitize_references;
use super::support::Postgres;

#[tokio::test]
async fn refuses_a_rule_on_a_foreign_key_whose_parent_keeps_every_row() -> Result<()> {
    sanitize_references::refuses_a_rule_on_a_foreign_key_whose_parent_keeps_every_row::<Postgres>()
        .await
}

#[tokio::test]
async fn refuses_a_rule_on_the_column_a_foreign_key_points_at() -> Result<()> {
    sanitize_references::refuses_a_rule_on_the_column_a_foreign_key_points_at::<Postgres>().await
}

#[tokio::test]
async fn refuses_a_rule_on_a_foreign_key_whose_parent_is_sampled() -> Result<()> {
    sanitize_references::refuses_a_rule_on_a_foreign_key_whose_parent_is_sampled::<Postgres>().await
}

#[tokio::test]
async fn refuses_a_rule_on_a_dep_whose_parent_keeps_every_row() -> Result<()> {
    sanitize_references::refuses_a_rule_on_a_dep_whose_parent_keeps_every_row::<Postgres>().await
}
