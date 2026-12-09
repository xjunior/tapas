//! `tapas init`: drafts a starter config from the source's schema.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::advice::init;
use crate::db::Side;
use crate::db::Source;
use crate::db::endpoint::dialect_of;
use crate::report::NoTables;

/// Reads the tables of the database at `source_url` from its catalogs, never a row, drafts a
/// config for them with `init::draft`, and writes it to `output`, or to stdout without one.
/// Returns how many tables the draft covers.
///
/// # Errors
///
/// Fails before it connects when `output` exists and `overwrite` is false, and fails when the
/// source has no tables or the file can't be written.
pub async fn init_config(
    source_url: &str,
    output: Option<&Path>,
    overwrite: bool,
) -> Result<usize> {
    if let Some(path) = output
        && !overwrite
        && path
            .try_exists()
            .with_context(|| format!("looking for {}", path.display()))?
    {
        bail!(
            "{} already exists; pass --force to overwrite it",
            path.display()
        );
    }
    let dialect = dialect_of(source_url, "source")?;
    let source = Source::try_new(dialect, source_url, 1)?;
    let endpoint = source.endpoint().clone();
    let schema = source.schema().await;
    source.disconnect().await;
    let schema = schema?;
    if schema.tables.is_empty() {
        return Err(NoTables {
            side: Side::Source,
            endpoint,
            task: "sample",
        }
        .into());
    }
    let text = init::draft(&schema, dialect)?;
    match output {
        Some(path) => {
            let mut options = OpenOptions::new();
            options.write(true);
            if overwrite {
                options.create(true).truncate(true);
            } else {
                // Not `create`: a file that appeared since the check above is not overwritten.
                options.create_new(true);
            }
            options
                .open(path)
                .and_then(|mut file| file.write_all(text.as_bytes()))
                .with_context(|| format!("writing {}", path.display()))?;
        }
        None => io::stdout()
            .write_all(text.as_bytes())
            .context("writing the config")?,
    }
    Ok(schema.tables.len())
}
