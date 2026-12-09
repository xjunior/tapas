//! The sanitize rules a run refuses on MySQL because a reference follows their column, from the
//! scenarios in `tests/scenarios/sanitize_references.rs`.

use anyhow::Result;

use super::scenarios::sanitize_references;
use super::support::MySql;

#[tokio::test]
async fn refuses_a_rule_on_a_foreign_key_whose_parent_keeps_every_row() -> Result<()> {
    sanitize_references::refuses_a_rule_on_a_foreign_key_whose_parent_keeps_every_row::<MySql>()
        .await
}

#[tokio::test]
async fn refuses_a_rule_on_the_column_a_foreign_key_points_at() -> Result<()> {
    sanitize_references::refuses_a_rule_on_the_column_a_foreign_key_points_at::<MySql>().await
}

#[tokio::test]
async fn refuses_a_rule_on_a_foreign_key_whose_parent_is_sampled() -> Result<()> {
    sanitize_references::refuses_a_rule_on_a_foreign_key_whose_parent_is_sampled::<MySql>().await
}

#[tokio::test]
async fn refuses_a_rule_on_a_dep_whose_parent_keeps_every_row() -> Result<()> {
    sanitize_references::refuses_a_rule_on_a_dep_whose_parent_keeps_every_row::<MySql>().await
}
