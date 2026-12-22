//! `tapas sanitize`: sanitizes a database in place, or writes the SQL that does.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail};

use super::secrets;
use crate::config::Config;
use crate::db::{Dialect, Session, Side, Source};
use crate::interrupt::{self, CtrlC, Interrupt, Interrupted};
use crate::output::{self, Encoding, Outcome, PartialFile, Transaction};
use crate::report::{self, Kept, NoTables, Note, Purpose, SanitizeProgress, Step};
use crate::sanitize::in_place::{Mode, TableWork, groups, script, slicing_key, table_work};
use crate::sanitize::{Keys, Missing, Sanitizer, Seed, followed_columns};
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
    /// What the user should know about the SQL, for stderr.
    pub warnings: Vec<String>,
}

/// Sanitizes the database at `target` with the rules of `configs`: every table they cover, whole,
/// with no sampling. `mode` says whether to run the `UPDATE`s, return them in the report for
/// printing, or write them to a script. With `Transaction::Table` each table commits as it
/// finishes, and a re-run skips the tables already done; with `Transaction::Run` nothing commits
/// until every table worked. Cuts a table with a whole-number primary key into slices of
/// `slice_rows` rows.
///
/// Ctrl+C stops it with an error that says what the database kept. While it only reads, it stops
/// at once. Once it runs the `UPDATE`s, it rolls back what isn't committed when the statement it
/// runs ends, and a second Ctrl+C stops waiting for that.
///
/// # Errors
///
/// Fails when a config is invalid, the rules don't fit the database's columns, a statement fails,
/// the file can't be written, or Ctrl+C stops it.
///
/// # Panics
///
/// Panics outside a Tokio runtime.
pub async fn sanitize_command(
    configs: &[String],
    target: &str,
    mode: &Mode,
    transaction: Transaction,
    slice_rows: u64,
) -> Result<SanitizeReport> {
    let commit_each_table = transaction == Transaction::Table;
    // Before anything is read, so no Ctrl+C from here on ends tapas by the signal.
    let ctrl_c = CtrlC::listen();
    let mut interrupt = ctrl_c.interrupt();
    // Nothing is written yet, so there is nothing to wait for or roll back.
    let pending = tokio::select! {
        pending = work_out(configs, target, mode, slice_rows) => pending?,
        () = interrupt.first() => return Err(interrupted(Kept::Unchanged)),
    };
    let Pending {
        mut session,
        dialect,
        work,
        already_done,
        warnings,
    } = pending;

    let mut printed = None;
    match mode {
        Mode::Apply { secret } => {
            // The step, not the statement, names what failed: the statement holds the secret.
            session
                .execute(&sql::set_secret(dialect, secret), Step::SettingSecret)
                .await?;
            let mut committed = Vec::new();
            let progress = |committed| SanitizeProgress {
                committed,
                each_table: commit_each_table,
            };
            for group in groups(&work, commit_each_table) {
                // Nothing new starts after Ctrl+C, which may have come during the last commit.
                if interrupt.pressed() {
                    return Err(interrupted(Kept::Sanitized(progress(committed))));
                }
                match session.transaction(dialect, &group, &mut interrupt).await {
                    Ok(TransactionEnd::Committed) => {
                        committed.extend(group.iter().map(|table| table.table.clone()));
                    }
                    Ok(TransactionEnd::RolledBack) => {
                        return Err(interrupted(Kept::Sanitized(progress(committed))));
                    }
                    Ok(TransactionEnd::Abandoned) => {
                        let kept = Kept::Sanitized(progress(committed));
                        return Err(interrupt::stopped_waiting(Some(kept)));
                    }
                    Err(error) => {
                        return Err(report::note(error, Note::Sanitize(progress(committed))));
                    }
                }
            }
        }
        Mode::DryRun => printed = Some(script(dialect, &work, commit_each_table)),
        Mode::File(path) => write_script(path, &script(dialect, &work, commit_each_table))?,
    }
    Ok(SanitizeReport {
        tables: work.into_iter().map(|table| table.table).collect(),
        already_done,
        script: printed,
        warnings,
    })
}

/// The error of a sanitize that Ctrl+C stopped, which `kept` this.
fn interrupted(kept: Kept) -> anyhow::Error {
    Interrupted { kept: Some(kept) }.into()
}

/// What a sanitize is about to do, and the connection it does it on.
struct Pending {
    /// The connection to the database, with no transaction open.
    session: Session,
    /// The database's dialect.
    dialect: Dialect,
    /// The statements of each table left to sanitize.
    work: Vec<TableWork>,
    /// The tables a past run already sanitized.
    already_done: Vec<String>,
    /// What the user should know about the statements.
    warnings: Vec<String>,
}

/// Works out what sanitizing the database at `target` with the rules of `configs` takes, from
/// its tables, columns and keys, in slices of `slice_rows` rows. In `Mode::Apply` it also makes
/// the table that notes the finished tables, and leaves out the ones a past run noted there.
async fn work_out(
    configs: &[String],
    target: &str,
    mode: &Mode,
    slice_rows: u64,
) -> Result<Pending> {
    let config = Config::load_rules(configs)?;
    // SQL that is only printed or written can be read without the keys.
    let missing = match mode {
        Mode::Apply { .. } => Missing::Refuse,
        Mode::DryRun | Mode::File(_) => Missing::Placeholder,
    };
    let keys = Keys::try_new(&config.sanitize, &secrets::read(&config.sanitize, missing))?;
    // The secret seeds the IVs marked `random`, so a second run with it writes the same bytes.
    // Only an encrypted rule reads the seed: without one, an empty secret runs as it always did.
    let seed = match mode {
        Mode::Apply { secret } => match secret.parse() {
            Ok(seed) => seed,
            Err(_) if keys.is_empty() => Seed::random(),
            Err(_) => bail!("--secret can't be empty: an `encrypted` rule makes its IVs from it"),
        },
        Mode::DryRun | Mode::File(_) => Seed::random(),
    };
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
        |table| followed.get(table).cloned().unwrap_or_default(),
        &columns,
        dialect,
        seed,
        &keys,
    )?;
    let warnings = keys
        .unset_variables()
        .into_iter()
        .map(|variable| {
            format!(
                "{variable} isn't set: `<encrypted with {variable}>` stands for each value it \
                 encrypts, so this SQL can't run as written"
            )
        })
        .collect();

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
    Ok(Pending {
        session,
        dialect,
        work,
        already_done,
        warnings,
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

/// How a transaction of `tapas sanitize` ended, unless a statement failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransactionEnd {
    /// It committed.
    Committed,
    /// Ctrl+C stopped it: the statement it ran ended, and it rolled back.
    RolledBack,
    /// A second Ctrl+C stopped waiting for its statement or its rollback. The database rolls it
    /// back once it notices that the connection, which the caller must drop, is closed.
    Abandoned,
}

/// What Ctrl+C did while a statement ran.
enum Pressed {
    /// Once, and the statement has ended since.
    Once,
    /// Twice, and the statement still runs.
    Twice,
}

/// Waits for `statement`, which is running. A first Ctrl+C on `interrupt` still waits for it,
/// and says so on stderr, since only a statement that ended can be rolled back on its connection;
/// a second one stops waiting.
async fn ends_or_stops<T>(
    statement: impl Future<Output = T>,
    interrupt: &mut Interrupt,
) -> Result<T, Pressed> {
    tokio::pin!(statement);
    tokio::select! {
        biased;
        ended = &mut statement => return Ok(ended),
        () = interrupt.first() => {}
    }
    eprintln!(
        "Ctrl+C: tapas rolls back once the statement it's running ends. Press Ctrl+C again to \
         stop waiting"
    );
    tokio::select! {
        _ = &mut statement => Err(Pressed::Once),
        () = interrupt.second() => Err(Pressed::Twice),
    }
}

/// Waits for `rollback`, the `ROLLBACK` a first Ctrl+C asked for, and says how the transaction
/// ended. A failed one counts as done: the connection is gone, and the transaction with it.
/// A second Ctrl+C on `interrupt` stops waiting for it, as it does for a statement: a rollback
/// can take as long as what it undoes.
async fn rolled_back<T>(
    rollback: impl Future<Output = T>,
    interrupt: &mut Interrupt,
) -> TransactionEnd {
    tokio::select! {
        _ = rollback => TransactionEnd::RolledBack,
        () = interrupt.second() => TransactionEnd::Abandoned,
    }
}

impl Session {
    /// Runs the statements of `tables` in one transaction, which a failure or a Ctrl+C on
    /// `interrupt` rolls back. A Ctrl+C counts while a statement runs, not during the commit.
    /// The caller checks for one before it starts the next transaction.
    async fn transaction(
        &mut self,
        dialect: Dialect,
        tables: &[&TableWork],
        interrupt: &mut Interrupt,
    ) -> Result<TransactionEnd> {
        self.execute(sql::begin(dialect), Step::StartingTransaction)
            .await?;
        for work in tables {
            let count = work.statements.len();
            for (index, statement) in work.statements.iter().enumerate() {
                let error = match ends_or_stops(self.run(statement), interrupt).await {
                    Ok(Ok(())) => continue,
                    Ok(Err(error)) => error,
                    Err(Pressed::Once) => {
                        return Ok(rolled_back(self.run(sql::ROLLBACK), interrupt).await);
                    }
                    Err(Pressed::Twice) => return Ok(TransactionEnd::Abandoned),
                };
                // A dropped connection rolls back too; this just doesn't wait for it.
                self.run(sql::ROLLBACK).await.ok();
                let error = error.context(format!(
                    "running statement {} of {count}: {}",
                    index + 1,
                    shown(statement)
                ));
                return Err(self
                    .at(Step::Sanitizing {
                        table: work.table.clone(),
                    })
                    .wrap(error));
            }
        }
        let tables = tables.iter().map(|work| work.table.clone()).collect();
        self.execute(sql::COMMIT, Step::Committing { tables })
            .await?;
        Ok(TransactionEnd::Committed)
    }
}

/// A sanitize statement as an error shows it: an `UPDATE` without its assignments, which hold
/// the rules' expressions, but with the `WHERE` that says which slice it was on.
fn shown(statement: &str) -> String {
    let Some((head, rest)) = statement.split_once(" SET ") else {
        return statement.to_string();
    };
    match rest.rfind(" WHERE ") {
        Some(start) => format!("{head} SET …{}", &rest[start..]),
        None => format!("{head} SET …"),
    }
}

/// Returns where each slice of `table` ends but the last, going by `key` in slices of
/// `slice_rows` rows. A table that fits in one slice has none.
pub async fn slice_ends(
    session: &mut Session,
    dialect: Dialect,
    table: &str,
    key: &str,
    slice_rows: u64,
) -> Result<Vec<i128>> {
    let mut ends = Vec::new();
    let mut after = None;
    loop {
        let query = sql::slice_end_query(dialect, table, key, after, slice_rows);
        let found = session
            .pair(
                &query,
                Step::Slicing {
                    table: table.to_string(),
                },
            )
            .await?;
        let Some((Some(end), Some(count))) = found else {
            return Ok(ends);
        };
        let count: u64 = count.parse().context("counting a slice's rows")?;
        if count < slice_rows {
            // The last slice: the open-ended one after the final end covers it.
            return Ok(ends);
        }
        let end: i128 = end
            .parse()
            .with_context(|| format!("{table}.{key} holds {end}, which isn't a whole number"))?;
        ends.push(end);
        after = Some(end);
    }
}

#[cfg(test)]
mod tests {
    use std::future;
    use std::time::Duration;

    use tokio::time;

    use super::*;
    use crate::sql::KeyRange;

    #[tokio::test(start_paused = true)]
    async fn a_second_ctrl_c_stops_waiting_for_the_rollback_too() {
        let ctrl_c = CtrlC::listen();
        let mut interrupt = ctrl_c.interrupt();
        let presses = ctrl_c.presses();
        presses.press();
        assert_eq!(
            rolled_back(future::ready(()), &mut interrupt).await,
            TransactionEnd::RolledBack,
            "a rollback that ends is waited for"
        );

        presses.press();
        // A rollback can take as long as the statements it undoes did.
        let endless = future::pending::<()>();
        let ended =
            time::timeout(Duration::from_secs(1), rolled_back(endless, &mut interrupt)).await;
        assert_eq!(
            ended,
            Ok(TransactionEnd::Abandoned),
            "a second Ctrl+C left tapas waiting for the rollback"
        );
    }

    #[test]
    fn a_failed_statement_shows_its_slice_but_not_the_rules_expressions() {
        let range = KeyRange {
            key: "id",
            after: Some(100),
            through: Some(200),
        };
        let sets = [("email", "CONCAT('person', `id`, '@x.com')")];
        assert_eq!(
            shown(&sql::update(Dialect::MySql, "users", &sets, Some(range))),
            "UPDATE `users` SET … WHERE `id` > 100 AND `id` <= 200"
        );
        assert_eq!(
            shown(&sql::update(Dialect::Postgres, "users", &sets, None)),
            "UPDATE \"users\" SET …"
        );
        let note = sql::note_done(Dialect::MySql, "users");
        assert_eq!(shown(&note), note, "it holds nothing to hide");
    }
}
