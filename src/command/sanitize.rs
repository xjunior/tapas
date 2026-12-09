//! `tapas sanitize`: sanitizes a database in place, or writes the SQL that does.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;

use anyhow::{Result, bail};

use crate::config::Config;
use crate::db::{Session, Side, Source};
use crate::output::{self, Encoding, Outcome, PartialFile, Transaction};
use crate::report::{self, NoTables, Note, Purpose, SanitizeProgress, Step};
use crate::rewrite::{Mode, groups, script, slice_ends, slicing_key, table_work};
use crate::sanitize::{Sanitizer, Seed, followed_columns};
use crate::sql;

/// What `sanitize_command` did.
#[derive(Debug, Clone, PartialEq)]
pub struct SanitizeReport {
    /// The tables it sanitized, or wrote the statements for.
    pub tables: Vec<String>,
    /// The tables a past run already sanitized, which this one left alone.
    pub already_done: Vec<String>,
    /// The SQL that `Mode::DryRun` prints, and nothing in the other modes.
    pub script: Option<String>,
}

/// Sanitizes the database at `target` with the rules of `configs`: every table they cover, whole,
/// with no sampling. `mode` says whether to run the `UPDATE`s, return them in the report for
/// printing, or write them to a script. With `Transaction::Table` each table commits as it
/// finishes, and a re-run skips the tables already done; with `Transaction::Run` nothing commits
/// until every table worked. Cuts a table with a whole-number primary key into slices of
/// `slice_rows` rows.
///
/// # Errors
///
/// Fails when a config is invalid, the rules don't fit the database's columns, a statement fails,
/// or the file can't be written.
pub async fn sanitize_command(
    configs: &[String],
    target: &str,
    mode: &Mode,
    transaction: Transaction,
    slice_rows: u64,
) -> Result<SanitizeReport> {
    let commit_each_table = transaction == Transaction::Table;
    let config = Config::load_rules(configs)?;
    // Read like a source, but it is the target: its errors say so.
    let source = Source::open(Side::Target, target, 1)?;
    let dialect = source.dialect();
    let endpoint = source.endpoint().clone();
    let schema = source.schema().await?;
    let names: Vec<&str> = schema
        .tables
        .keys()
        .map(String::as_str)
        .filter(|name| *name != sql::DONE_TABLE)
        .collect();
    if names.is_empty() {
        source.disconnect().await;
        return Err(NoTables {
            side: Side::Target,
            endpoint,
            task: "sanitize",
        }
        .into());
    }
    let columns = source.columns(&names).await?;
    source.disconnect().await;

    // A typo in a table's name would leave its columns unsanitized, so it stops the run.
    for (table, rules) in &config.sanitize.tables {
        if let Some(rule) = rules.first()
            && !columns.contains_key(table)
        {
            bail!(
                "{}: sanitize.tables.{table}: the target ({endpoint}) has no table {table}",
                rule.file
            );
        }
    }
    let followed = followed_columns(&config.samplers, &schema.foreign_keys);
    let sanitizer = Sanitizer::try_new_for(
        &config.sanitize,
        names.iter().copied(),
        |table| {
            followed
                .get(table)
                .map(|columns| columns.iter().map(String::as_str).collect())
                .unwrap_or_default()
        },
        &columns,
        dialect,
        Seed::random(),
    )?;

    let mut session = Session::connect(dialect, target, Purpose::Sanitizing).await?;
    let mut done = BTreeSet::new();
    if matches!(mode, Mode::Apply { .. }) {
        session
            .execute(&sql::create_done_table(dialect), Step::CreatingDoneTable)
            .await?;
        let found = session
            .column_of(&sql::done_tables_query(dialect), Step::ReadingDone)
            .await?;
        done.extend(found);
    }
    let mut work = Vec::new();
    let mut already_done = Vec::new();
    for table in sanitizer.tables() {
        if done.contains(table) {
            already_done.push(table.to_string());
            continue;
        }
        let assignments = sanitizer.assignments(table);
        let sets: Vec<(&str, &str)> = assignments
            .iter()
            .map(|assignment| (assignment.column.as_str(), assignment.expression.as_str()))
            .collect();
        let source_table = &schema.tables[table];
        let key = slicing_key(&source_table.primary_key, &source_table.columns);
        let ends = match key {
            Some(key) => slice_ends(&mut session, dialect, table, key, slice_rows).await?,
            None => Vec::new(),
        };
        work.push(table_work(dialect, table, &sets, key, &ends));
    }

    let mut printed = None;
    match mode {
        Mode::Apply { secret } => {
            // The step, not the statement, names what failed: the statement holds the secret.
            session
                .execute(&sql::set_secret(dialect, secret), Step::SettingSecret)
                .await?;
            let mut committed = Vec::new();
            for group in groups(&work, commit_each_table) {
                if let Err(error) = session.transaction(dialect, &group).await {
                    let progress = SanitizeProgress {
                        committed,
                        each_table: commit_each_table,
                    };
                    return Err(report::note(error, Note::Sanitize(progress)));
                }
                committed.extend(group.iter().map(|table| table.table.clone()));
            }
        }
        Mode::DryRun => printed = Some(script(dialect, &work, commit_each_table)),
        Mode::File(path) => write_script(path, &script(dialect, &work, commit_each_table))?,
    }
    Ok(SanitizeReport {
        tables: work.into_iter().map(|table| table.table).collect(),
        already_done,
        script: printed,
    })
}

/// Writes `text` to `path` the way a run's `--output` is written: through `<path>.partial`, and
/// gzipped when `path` ends in `.gz`, in any case.
fn write_script(path: &Path, text: &str) -> Result<()> {
    let (partial, mut file) = PartialFile::create(path)?;
    let written = match partial.encoding {
        Encoding::Plain => file.write_all(text.as_bytes()),
        Encoding::Gzip => {
            let mut out = output::gzip(file);
            out.write_all(text.as_bytes())
                .and_then(|()| out.finish().map(drop))
        }
    };
    partial.finish(written.map_err(anyhow::Error::from), Outcome::Keep)
}
