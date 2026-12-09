//! `tapas init`: drafts a starter config from the source's schema.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::advice::init;
use crate::db::Side;
use crate::db::Source;
use crate::report::NoTables;

/// Checks what `tapas init` is asked to do before it connects: an `output` that exists is only
/// written with `overwrite`.
///
/// # Errors
///
/// Fails when `output` exists and `overwrite` is false, or when it can't be told whether it does.
fn check(output: Option<&Path>, overwrite: bool) -> Result<()> {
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
    Ok(())
}

/// What `tapas init` drafted.
#[derive(Debug, Clone, PartialEq)]
pub struct Drafted {
    /// The config. It's in the file already when there is one.
    pub config: String,
    /// How many tables it covers.
    pub tables: usize,
}

/// Reads the tables of the database at `source_url` from its catalogs, never a row, drafts a
/// config for them with `init::draft`, and writes it to `output` when there is one. Returns the
/// draft.
///
/// # Errors
///
/// Fails before it connects when `output` exists and `overwrite` is false, and fails when the
/// source has no tables or the file can't be written.
pub async fn init_config(
    source_url: &str,
    output: Option<&Path>,
    overwrite: bool,
) -> Result<Drafted> {
    check(output, overwrite)?;
    let source = Source::open(Side::Source, source_url, 1)?;
    let dialect = source.dialect();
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
    if let Some(path) = output {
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
    Ok(Drafted {
        config: text,
        tables: schema.tables.len(),
    })
}
