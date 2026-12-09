//! The end of a scenario that samples one database into another.

use anyhow::Result;

use super::Database;

/// Drops `tapas_{name}_source` and `_target`. Scenarios call it last, so a failing one leaves
/// them to look at.
pub async fn finish<D: Database>(base: &str, name: &str) -> Result<()> {
    D::drop_database(base, &format!("tapas_{name}_source")).await?;
    D::drop_database(base, &format!("tapas_{name}_target")).await
}
