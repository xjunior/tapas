//! `tapas validate`: checks the configs, and the source's schema when there is one.

use std::fmt::{self, Display, Formatter};

use anyhow::{Result, bail};

use super::prepared::Prepared;
use crate::advice::lint::schema_warnings;

/// What `tapas validate` found: the warnings, for stderr, and a summary, for stdout.
#[derive(Debug, Clone, PartialEq)]
pub struct Validated {
    /// The plan's warnings, then the source's schema warnings.
    pub warnings: Vec<String>,
    /// How many tables the plan reaches.
    pub tables: usize,
    /// How many samplers it runs.
    pub samplers: usize,
}

impl Validated {
    /// Fails, as `--strict` does, when there is any warning.
    ///
    /// # Errors
    ///
    /// Fails with "--strict: 2 warnings found" for two warnings.
    pub fn check_strict(&self) -> Result<()> {
        if let Some(error) = strict_error(self.warnings.len()) {
            bail!(error);
        }
        Ok(())
    }
}

impl Display for Validated {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "valid: {} tables, {} samplers",
            self.tables, self.samplers
        )
    }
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

/// Finds the plan's warnings, and the source's schema warnings when there is a `source`. It
/// opens the source once and reads its schema once.
///
/// # Errors
///
/// Fails when the schema can't be read.
pub async fn validate_command(mut prepared: Prepared, source: Option<&str>) -> Result<Validated> {
    let mut warnings = prepared.plan.warnings();
    if let Some(url) = source {
        // Reads the source's catalogs, never a row.
        let source = prepared.open_source(url, 1)?;
        let schema = prepared.schema(&source).await;
        source.disconnect().await;
        warnings.extend(schema_warnings(
            &prepared.plan,
            &schema?,
            &prepared.foreign_keys,
        ));
    }
    Ok(Validated {
        warnings,
        tables: prepared.plan.tables.len(),
        samplers: prepared.plan.samplers.len(),
    })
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
