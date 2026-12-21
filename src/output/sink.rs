//! What the extraction sends a writer, and the writer it sends it to: a SQL file or a target
//! database.

use std::fmt::{self, Display, Formatter};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use clap::ValueEnum;
use tokio::sync::mpsc;

use super::file::SqlFile;
use super::target::{Target, TargetPlace};
use crate::db::identity::Unasked;
use crate::db::{Endpoint, Source};
use crate::interrupt::Interrupt;
use crate::plan::SamplerId;
use crate::progress::activity::{Activity, Commits};
use crate::progress::heartbeat::Progress;

/// Where the sample goes.
#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    /// A SQL file of INSERT statements, gzipped when its path ends in `.gz`.
    File(PathBuf),
    /// A database of the same kind as the source, as mysql://user:password@host:port/database
    /// or postgres://user:password@host:port/database.
    Database(String),
}

impl Display for Output {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Output::File(path) => write!(f, "{}", path.display()),
            Output::Database(url) => {
                let location = Endpoint::parse(url).and_then(|endpoint| endpoint.location());
                f.write_str(location.as_deref().unwrap_or("the target database"))
            }
        }
    }
}

/// What an INSERT does with a row whose key the table already holds, so a run, or a SQL file once
/// loaded, can go onto a target that already has some of the sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Conflict {
    /// The statement fails, as a plain INSERT does. It is the default for a SQL file.
    #[value(skip)]
    Fail,
    /// Keep the row the target has, and ignore the sampled one.
    Skip,
    /// Overwrite the target's row with the sampled one.
    Update,
}

/// What a run does about the tables of a target database before it writes any row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Create {
    /// Nothing: the tables must exist.
    Never,
    /// Creates each table that doesn't exist, as the source has it, and keeps the others.
    Missing,
    /// Drops each table and creates it again, as the source has it.
    Replace,
}

/// When a target database commits what it was sent.
///
/// `tapas run --help` and `tapas sanitize --help` both show what each value says here, and their
/// defaults differ, so the default is for each command's `--transaction` to name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Transaction {
    /// Once, when the whole run worked. A failure or Ctrl+C leaves the target as it was.
    Run,
    /// As each table finishes, and together for the tables of a dependency cycle. Once the run
    /// fails, nothing more commits: the tables committed before stay and the rest rolls back.
    Table,
}

/// The error of a send to a writer that stopped taking statements, because it failed. Its own
/// error says why.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputStopped;

impl Display for OutputStopped {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("the output stopped taking statements")
    }
}

impl std::error::Error for OutputStopped {}

/// A statement for a writer to run, and what it holds. The writer tells an [`Activity`], when
/// there is one, which rows it ran.
#[derive(Debug, PartialEq)]
pub struct Statement {
    /// The statement, ready to run.
    pub sql: Vec<u8>,
    /// The sampler whose rows it holds. Nothing for a statement that holds no rows, like the ones
    /// that make the tables ready.
    pub sampler: Option<SamplerId>,
    /// How many rows it holds.
    pub rows: usize,
}

impl Statement {
    /// A statement that holds no rows, like the ones that make the tables ready.
    #[must_use]
    pub fn without_rows(sql: Vec<u8>) -> Self {
        Self {
            sql,
            sampler: None,
            rows: 0,
        }
    }
}

/// What the extraction tells the writer.
#[derive(Debug, PartialEq)]
pub enum Message {
    /// A statement to write: an INSERT, or one that makes the tables ready.
    Statement(Statement),
    /// Every statement of what just finished was sent. A target that commits per table does it
    /// now; every other writer ignores this.
    Checkpoint(Checkpoint),
}

/// What finished when a checkpoint was sent, which its commit's errors name.
#[derive(Debug, Clone, PartialEq)]
pub enum Checkpoint {
    /// These tables: one, or the tables of a cycle.
    Tables(Vec<String>),
    /// The statements that drop, create or empty the tables before the first row.
    Prepared,
}

/// The most statements waiting for a writer. When it is full, the queries wait for the writer
/// instead of filling memory.
pub(super) const QUEUE: usize = 256;

/// Tells the heartbeat's [`Progress`], and an [`Activity`] when there is one, what a writer is
/// doing. The heartbeat costs three relaxed atomic stores and a clock read per statement, which
/// holds hundreds of rows; an activity adds a few more.
#[derive(Debug, Clone, Default)]
pub struct WriterReport {
    progress: Arc<Progress>,
    activity: Option<Arc<Activity>>,
}

impl WriterReport {
    /// Reports to `progress`, and to `activity` when there is one.
    #[must_use]
    pub(crate) fn new(progress: Arc<Progress>, activity: Option<Arc<Activity>>) -> Self {
        Self { progress, activity }
    }

    /// Says when the writer commits.
    pub(super) fn commits(&self, commits: Commits) {
        if let Some(activity) = &self.activity {
            activity.set_commits(commits);
        }
    }

    /// Says the writer started `statement`, with `queued` more statements waiting behind it.
    pub(super) fn began(&self, statement: &Statement, queued: usize) {
        self.progress.writer_writes(queued);
        if let Some(activity) = &self.activity {
            activity.set_writer_queue(queued, QUEUE);
            activity.writer_began(statement.sampler);
        }
    }

    /// Says the writer finished `statement`.
    pub(super) fn ended(&self, statement: &Statement) {
        self.progress.writer_idle();
        self.progress.statement_written();
        if let Some(activity) = &self.activity {
            activity.writer_ended(statement.sampler, statement.rows);
        }
    }

    /// Says a target ran the statements that make its tables ready, and committed them when it
    /// commits per table, with what it warned of as it did.
    pub(super) fn prepared(&self, warnings: Vec<String>) {
        self.progress.tables_prepared(warnings);
    }

    /// Says the writer started a commit, with `queued` statements waiting behind it.
    pub(super) fn committing(&self, queued: usize) {
        self.progress.writer_commits(queued);
        if let Some(activity) = &self.activity {
            activity.commit_began();
        }
    }

    /// Says the writer finished its commit.
    pub(super) fn committed(&self) {
        self.progress.writer_idle();
        if let Some(activity) = &self.activity {
            activity.commit_ended();
        }
    }
}

impl From<Transaction> for Commits {
    fn from(transaction: Transaction) -> Self {
        match transaction {
            Transaction::Run => Commits::AtTheEnd,
            Transaction::Table => Commits::PerTable,
        }
    }
}

/// What `finish` does with the statements written so far.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Outcome {
    /// The whole sample worked: keep what was written.
    Keep,
    /// Something failed: throw away what was written.
    Discard,
}

/// An output opened for a run.
#[must_use = "call `finish` on the sink to keep or discard what was written"]
pub struct Opened {
    /// The sink, to finish once every statement was sent.
    pub sink: Sink,
    /// Where the statements go.
    pub sender: mpsc::Sender<Message>,
    /// What the run has to note when only the two URLs told a target database from the source,
    /// because a server couldn't say what it is.
    pub unasked: Option<Unasked>,
}

/// Receives INSERT statements and writes them to an `Output`.
#[must_use = "call `finish` to wait for the statements and keep or discard them"]
pub enum Sink {
    /// Writes to a SQL file.
    File(SqlFile),
    /// Writes to a target database.
    Database(Target),
}

impl Sink {
    /// Opens `output` for the INSERTs into `tables` that `source` reads, written in its dialect.
    /// A target database that turns out to be the source's own is refused before anything is
    /// written to it. `sampler_tables` holds
    /// the table of each sampler, by index into `Plan::samplers`, which a target's errors name.
    /// With `debug`, a statement the target refuses shows in full in the error. A target database
    /// commits as `transaction` says, and stops and rolls back what it hasn't committed when
    /// `interrupt` fires. The writer tells `report` how many statements wait and what it runs.
    /// Returns the sink, the sender to send statements through, and what the run has to note when
    /// a server couldn't say what it is.
    #[allow(clippy::too_many_arguments)]
    pub async fn open(
        output: &Output,
        source: &Source,
        tables: &[&str],
        sampler_tables: &[&str],
        debug: bool,
        transaction: Transaction,
        interrupt: Interrupt,
        report: WriterReport,
    ) -> Result<Opened> {
        match output {
            Output::File(path) => {
                let (file, sender) = SqlFile::create(path, source.dialect(), tables, report)?;
                Ok(Opened {
                    sink: Sink::File(file),
                    sender,
                    unasked: None,
                })
            }
            Output::Database(url) => {
                let place = TargetPlace::try_new(url, sampler_tables)?;
                Target::connect(
                    url,
                    source,
                    place,
                    tables,
                    debug,
                    transaction,
                    interrupt,
                    report,
                )
                .await
            }
        }
    }

    /// Waits for every statement to be written, then keeps or discards them as `outcome` says.
    /// Drop all senders first. With `Outcome::Discard` the run failed, so the writer runs nothing
    /// more it has queued: it finishes the statement it runs, and stops.
    ///
    /// # Panics
    ///
    /// Panics if the thread or task that writes the statements panicked.
    pub async fn finish(self, outcome: Outcome) -> Closed {
        match self {
            Sink::File(file) => Closed {
                written: file.finish(outcome),
                committed: Vec::new(),
            },
            Sink::Database(target) => target.finish(outcome).await,
        }
    }
}

/// How a sink finished.
#[must_use]
#[derive(Debug)]
pub struct Closed {
    /// Whether the statements were written, and kept or discarded as asked.
    pub written: Result<()>,
    /// The tables a target that commits per table committed, in order. Empty for a SQL file, and
    /// for a target that commits only at the end.
    pub committed: Vec<String>,
}

/// Tells a writer that the run failed, so it runs nothing more it receives.
#[derive(Debug, Clone, Default)]
pub(super) struct Stop(Arc<AtomicBool>);

impl Stop {
    /// Tells the writer to stop.
    pub(super) fn stop(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Returns whether the writer was told to stop.
    pub(super) fn stopped(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::progress::heartbeat::Writer;

    #[test]
    fn the_writer_tells_the_heartbeat_what_it_does_without_an_activity() {
        let progress = Arc::new(Progress::default());
        let report = WriterReport::new(Arc::clone(&progress), None);
        let writer = || progress.snapshot(Instant::now()).writer;

        let statement = Statement::without_rows(b"INSERT".to_vec());
        report.began(&statement, 7);
        assert!(
            matches!(writer(), Writer::Writing { queued: 7, .. }),
            "{:?}",
            writer()
        );
        report.ended(&statement);
        assert_eq!(writer(), Writer::Idle);

        report.committing(2);
        assert!(
            matches!(writer(), Writer::Committing { queued: 2, .. }),
            "{:?}",
            writer()
        );
        report.committed();
        assert_eq!(writer(), Writer::Idle);
    }

    #[test]
    fn displays_targets_without_their_passwords() {
        let shown = |url: &str| Output::Database(url.to_string()).to_string();
        assert_eq!(shown("mysql://root:secret@db:3307/shop"), "db:3307/shop");
        assert_eq!(shown("postgres://root:secret@db:5433/shop"), "db:5433/shop");
        assert_eq!(
            shown("postgresql://root:secret@db/shop"),
            "db:5432/shop",
            "5432 is Postgres's default port"
        );
        assert_eq!(shown("sqlite://secret.db"), "the target database");
    }
}
