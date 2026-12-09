//! `tapas validate`: checks the configs, and the source's schema when there is one.

use anyhow::{Result, bail};

use super::prepared::{Prepared, print_warnings};
use crate::advice::lint::schema_warnings;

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
/// stderr, then a summary to stdout. It opens the source once and reads its schema once. With `strict`, any warning is an error.
///
/// # Errors
///
/// Fails when the schema can't be read, or on a warning with `strict`.
pub async fn validate_command(
    mut prepared: Prepared,
    source: Option<&str>,
    strict: bool,
) -> Result<()> {
    let mut tips = prepared.plan.warnings();
    if let Some(url) = source {
        // Reads the source's catalogs, never a row.
        let source = prepared.open_source(url, 1)?;
        let schema = prepared.schema(&source).await;
        source.disconnect().await;
        tips.extend(schema_warnings(
            &prepared.plan,
            &schema?,
            &prepared.foreign_keys,
        ));
    }
    let plan = &prepared.plan;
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
