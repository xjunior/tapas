//! `tapas validate`: checks the configs, and the source's schema when there is one.

use anyhow::{Result, bail};

use super::prepared::{Prepared, print_warnings};
use crate::advice::lint::schema_warnings;
use crate::db::Source;
use crate::db::endpoint::dialect_of;
use crate::plan::Plan;
use crate::schema::ForeignKey;

/// Reads the tables of the database at `source_url` from its catalogs, never a row, and returns
/// the warnings `lint::schema_warnings` finds for `plan`. `foreign_keys` are the ones the plan was
/// made with: none when it doesn't follow them.
pub async fn lint_source(
    plan: &Plan,
    source_url: &str,
    foreign_keys: &[ForeignKey],
) -> Result<Vec<String>> {
    let dialect = dialect_of(source_url, "source")?;
    let source = Source::try_new(dialect, source_url, 1)?;
    let schema = source.schema().await;
    source.disconnect().await;
    Ok(schema_warnings(plan, &schema?, foreign_keys))
}

/// Returns the error that `strict` raises for `warnings` warnings, or `None` when there are none.
#[must_use]
fn strict_error(warnings: usize) -> Option<String> {
    match warnings {
        0 => None,
        1 => Some("--strict: 1 warning found".to_string()),
        count => Some(format!("--strict: {count} warnings found")),
    }
}

/// Prints the plan's warnings, and the source's schema warnings when there is a `source`, to
/// stderr, then a summary to stdout. With `strict`, any warning is an error.
///
/// # Errors
///
/// Fails when the schema can't be read, or on a warning with `strict`.
pub async fn validate_command(
    prepared: &Prepared,
    source: Option<&str>,
    strict: bool,
) -> Result<()> {
    let plan = &prepared.plan;
    let mut tips = plan.warnings();
    if let Some(source) = source {
        tips.extend(lint_source(plan, source, &prepared.foreign_keys).await?);
    }
    print_warnings(&tips);
    if strict && let Some(error) = strict_error(tips.len()) {
        bail!(error);
    }
    println!(
        "valid: {} tables, {} samplers",
        plan.tables.len(),
        plan.samplers.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_counts_the_warnings() {
        assert_eq!(strict_error(0), None);
        assert_eq!(
            strict_error(1).as_deref(),
            Some("--strict: 1 warning found")
        );
        assert_eq!(
            strict_error(3).as_deref(),
            Some("--strict: 3 warnings found")
        );
    }
}
