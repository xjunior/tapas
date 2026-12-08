//! Where the sample goes: a SQL file, or straight into a target database.

use std::fmt::{self, Display, Formatter};
use std::fs::{self, File};
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use anyhow::{Context, Result};
use clap::ValueEnum;
use flate2::Compression;
use flate2::write::GzEncoder;
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Opts};
use tokio::sync::mpsc;
use tokio::task::JoinHandle as TaskHandle;
use tokio_postgres::Client;

use crate::postgres::Connected;

use crate::activity::{Activity, Commits};
use crate::endpoint::{Endpoint, Side};
use crate::interrupt::{Interrupt, Interrupted};
use crate::postgres;
use crate::report::{self, At, AtExt, Note, ParsingUrl, Purpose, Step};
use crate::sql::{self, Dialect};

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
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Transaction {
    /// Once, when the whole run worked. A failure or Ctrl+C leaves the target as it was.
    Run,
    /// As each table finishes, and together for the tables of a dependency cycle. Once the run
    /// fails, nothing more commits: the tables committed before stay and the rest rolls back. The
    /// default, since a run-long transaction holds its locks for the whole run.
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
    /// The sampler whose rows it holds, as an index into `Plan::samplers`. Nothing for a statement
    /// that holds no rows, like the ones that make the tables ready.
    pub sampler: Option<usize>,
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

/// A target database, and the table each sampler writes, which its errors name.
#[derive(Debug, Clone)]
struct TargetPlace {
    endpoint: Endpoint,
    /// By index into `Plan::samplers`.
    sampler_tables: Vec<String>,
}

impl TargetPlace {
    /// Reads where the target at `url` is, which writes the tables of `sampler_tables`.
    fn try_new(url: &str, sampler_tables: &[&str]) -> Result<Self> {
        Ok(Self {
            endpoint: Endpoint::parse(url).context(ParsingUrl(Side::Target))?,
            sampler_tables: sampler_tables.iter().map(ToString::to_string).collect(),
        })
    }

    /// Says a failure of `step` happened on the target.
    fn at(&self, step: Step) -> At {
        At {
            side: Side::Target,
            endpoint: self.endpoint.clone(),
            step,
        }
    }

    /// Says a failure happened running `statement`: writing a sampler's rows, or making the
    /// tables ready.
    fn running(&self, statement: &Statement) -> At {
        let step = match statement.sampler {
            Some(sampler) => Step::Writing {
                table: self
                    .sampler_tables
                    .get(sampler)
                    .expect("every sampler has a table")
                    .clone(),
            },
            None => Step::Preparing,
        };
        self.at(step)
    }

    /// Says a failure happened committing what `checkpoint` finished.
    fn committing(&self, checkpoint: &Checkpoint) -> At {
        self.at(match checkpoint {
            Checkpoint::Tables(tables) => Step::Committing {
                tables: tables.clone(),
            },
            Checkpoint::Prepared => Step::CommittingPrepared,
        })
    }
}

/// The most statements waiting for a writer. When it is full, the queries wait for the writer
/// instead of filling memory.
const QUEUE: usize = 256;

/// Tells an [`Activity`], when there is one, what a writer is doing. It adds an atomic store or
/// two per statement, which holds hundreds of rows.
#[derive(Debug, Clone, Default)]
struct WriterReport {
    activity: Option<Arc<Activity>>,
}

impl WriterReport {
    /// Says when the writer commits.
    fn commits(&self, commits: Commits) {
        if let Some(activity) = &self.activity {
            activity.set_commits(commits);
        }
    }

    /// Says how many statements wait for the writer.
    fn waiting(&self, statements: usize) {
        if let Some(activity) = &self.activity {
            activity.set_writer_queue(statements, QUEUE);
        }
    }

    /// Says the writer started `statement`.
    fn began(&self, statement: &Statement) {
        if let Some(activity) = &self.activity {
            activity.writer_began(statement.sampler);
        }
    }

    /// Says the writer finished `statement`.
    fn ended(&self, statement: &Statement) {
        if let Some(activity) = &self.activity {
            activity.writer_ended(statement.sampler, statement.rows);
        }
    }

    /// Says the writer started a commit.
    fn committing(&self) {
        if let Some(activity) = &self.activity {
            activity.commit_began();
        }
    }

    /// Says the writer finished its commit.
    fn committed(&self) {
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

/// Receives INSERT statements and writes them to an `Output`.
#[must_use = "call `finish` to wait for the statements and keep or discard them"]
pub enum Sink {
    /// Writes to a SQL file.
    File(SqlFile),
    /// Writes to a MySQL target database.
    MySql(MySqlTarget),
    /// Writes to a Postgres target database.
    Postgres(PostgresTarget),
}

impl Sink {
    /// Opens `output` for the INSERTs into `tables`, written in `dialect`. `sampler_tables` holds
    /// the table of each sampler, by index into `Plan::samplers`, which a target's errors name.
    /// With `debug`, a statement the target refuses shows in full in the error. A target database
    /// commits as `transaction` says, and stops and rolls back what it hasn't committed when
    /// `interrupt` fires. The writer tells `activity`, when there is one, how many statements wait
    /// and which one it runs. Returns the sink and the sender to send statements through.
    #[allow(clippy::too_many_arguments)]
    pub async fn open(
        output: &Output,
        dialect: Dialect,
        tables: &[&str],
        sampler_tables: &[&str],
        debug: bool,
        transaction: Transaction,
        interrupt: Interrupt,
        activity: Option<Arc<Activity>>,
    ) -> Result<(Self, mpsc::Sender<Message>)> {
        Ok(match (output, dialect) {
            (Output::File(path), Dialect::MySql | Dialect::Postgres) => {
                let (file, sender) = SqlFile::create(path, dialect, tables, activity)?;
                (Sink::File(file), sender)
            }
            (Output::Database(url), Dialect::MySql) => {
                let place = TargetPlace::try_new(url, sampler_tables)?;
                let (target, sender) =
                    MySqlTarget::connect(url, place, debug, transaction, interrupt, activity)
                        .await?;
                (Sink::MySql(target), sender)
            }
            (Output::Database(url), Dialect::Postgres) => {
                let place = TargetPlace::try_new(url, sampler_tables)?;
                let (target, sender) = PostgresTarget::connect(
                    url,
                    place,
                    tables,
                    debug,
                    transaction,
                    interrupt,
                    activity,
                )
                .await?;
                (Sink::Postgres(target), sender)
            }
        })
    }

    /// Waits for every statement to be written, then keeps or discards them as `outcome` says.
    /// Drop all senders first. With `Outcome::Discard` the run failed, so the writer runs nothing
    /// more it has queued: it finishes the statement it runs, and stops.
    ///
    /// # Panics
    ///
    /// Panics if the thread or task that writes the statements panicked.
    pub async fn finish(self, outcome: Outcome) -> Finished {
        match self {
            Sink::File(file) => Finished {
                written: file.finish(outcome),
                committed: Vec::new(),
            },
            Sink::MySql(target) => target.finish(outcome).await,
            Sink::Postgres(target) => target.finish(outcome).await,
        }
    }
}

/// How a sink finished.
#[must_use]
#[derive(Debug)]
pub struct Finished {
    /// Whether the statements were written, and kept or discarded as asked.
    pub written: Result<()>,
    /// The tables a target that commits per table committed, in order. Empty for a SQL file, and
    /// for a target that commits only at the end.
    pub committed: Vec<String>,
}

/// Writes INSERT statements to `<path>.partial` on its own thread, gzipped when `path` ends in
/// `.gz`. The file is only moved to `path` by `finish`, so a failed run never leaves something
/// that looks like a full sample.
#[must_use = "call `finish` to wait for the statements and keep or discard them"]
pub struct SqlFile {
    file: PartialFile,
    thread: JoinHandle<Result<()>>,
    stop: Stop,
}

impl SqlFile {
    /// Creates `<path>.partial` and starts the thread that writes to it the INSERTs into
    /// `tables`, between the settings `dialect` needs to load them. The thread tells `activity`,
    /// when there is one, what it does. Returns the file and the sender to send statements
    /// through.
    pub fn create(
        path: &Path,
        dialect: Dialect,
        tables: &[&str],
        activity: Option<Arc<Activity>>,
    ) -> Result<(Self, mpsc::Sender<Message>)> {
        use std::io::Write;

        let (partial, file) = PartialFile::create(path)?;
        let encoding = partial.encoding;
        let (sender, receiver) = mpsc::channel::<Message>(QUEUE);
        let header = sql::file_header(dialect);
        let footer = sql::file_footer(dialect, tables);
        let report = WriterReport { activity };
        let stop = Stop::default();

        let thread = thread::spawn({
            let stop = stop.clone();
            move || -> Result<()> {
                let out = BufWriter::with_capacity(1 << 20, file);
                match encoding {
                    Encoding::Plain => {
                        write_statements(out, header, &footer, receiver, &report, &stop)?.flush()?
                    }
                    Encoding::Gzip => {
                        write_statements(gzip(out), header, &footer, receiver, &report, &stop)?
                            .finish()?
                            .flush()?
                    }
                }
                Ok(())
            }
        });

        Ok((
            Self {
                file: partial,
                thread,
                stop,
            },
            sender,
        ))
    }

    /// Waits for every statement to be written, then moves the file to its path, or removes it
    /// unless the `outcome` is `Keep`. With `Discard`, it writes nothing more it has queued.
    /// Drop all senders first.
    ///
    /// # Panics
    ///
    /// Panics if the thread that writes the file panicked.
    pub fn finish(self, outcome: Outcome) -> Result<()> {
        if outcome == Outcome::Discard {
            self.stop.stop();
        }
        let written = self
            .thread
            .join()
            .expect("the SQL writer thread only returns errors, it doesn't panic");
        self.file.finish(written, outcome)
    }
}

/// A file that appears at its path whole or not at all. It's written to `<path>.partial` and
/// moved to `path` only when kept, so a failed write never leaves something that looks whole.
/// What goes in it is gzipped when `path` ends in `.gz`, in any case.
pub(crate) struct PartialFile {
    path: PathBuf,
    partial: PathBuf,
    /// How to encode what goes in the file.
    pub(crate) encoding: Encoding,
}

impl PartialFile {
    /// Creates `<path>.partial`, and returns it with the file to write to.
    pub(crate) fn create(path: &Path) -> Result<(Self, File)> {
        let partial = PathBuf::from(format!("{}.partial", path.display()));
        let file =
            File::create(&partial).with_context(|| format!("creating {}", partial.display()))?;
        let created = Self {
            path: path.to_path_buf(),
            partial,
            encoding: Encoding::for_path(path),
        };
        Ok((created, file))
    }

    /// Moves the file to its path when it was `written` and the `outcome` is `Keep`, or else
    /// removes it. Returns why writing failed, if it did.
    pub(crate) fn finish(self, written: Result<()>, outcome: Outcome) -> Result<()> {
        let keep = match outcome {
            Outcome::Keep => written.is_ok(),
            Outcome::Discard => false,
        };
        if keep {
            fs::rename(&self.partial, &self.path)
                .with_context(|| format!("moving output to {}", self.path.display()))?;
        } else {
            let _ = fs::remove_file(&self.partial);
        }
        written.with_context(|| format!("writing {}", self.partial.display()))
    }
}

/// Wraps `out` in gzip at the level every file tapas writes uses: fast, since a sample can be
/// large and is read once.
pub(crate) fn gzip<W: io::Write>(out: W) -> GzEncoder<W> {
    GzEncoder::new(out, Compression::fast())
}

/// How a `PartialFile` encodes what it writes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Encoding {
    /// Plain SQL text.
    Plain,
    /// Gzipped SQL text, for a path that ends in `.gz`.
    Gzip,
}

impl Encoding {
    fn for_path(path: &Path) -> Self {
        match path.extension() {
            Some(extension) if extension.eq_ignore_ascii_case("gz") => Encoding::Gzip,
            _ => Encoding::Plain,
        }
    }
}

/// What a target's writer task ends with.
struct Ended<C> {
    /// The connection `C`, and when it last finished a statement or a commit; or why the writer
    /// failed.
    written: Result<(C, Instant)>,
    /// The tables it committed, in order.
    committed: Vec<String>,
}

/// Tells a writer that the run failed, so it runs nothing more it receives.
#[derive(Debug, Clone, Default)]
struct Stop(Arc<AtomicBool>);

impl Stop {
    /// Tells the writer to stop.
    fn stop(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Returns whether the writer was told to stop.
    fn stopped(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Writes `header`, every statement `receiver` gets, and `footer` to `out`, and returns `out` for
/// the caller to flush or finish. Once `stop` says so, it writes nothing more. Tells `report`
/// what it does.
fn write_statements<W: io::Write>(
    mut out: W,
    header: &[u8],
    footer: &[u8],
    mut receiver: mpsc::Receiver<Message>,
    report: &WriterReport,
    stop: &Stop,
) -> io::Result<W> {
    out.write_all(header)?;
    while let Some(message) = receiver.blocking_recv() {
        if stop.stopped() {
            return Ok(out);
        }
        let Message::Statement(statement) = message else {
            continue;
        };
        report.waiting(receiver.len());
        report.began(&statement);
        out.write_all(&statement.sql)?;
        report.ended(&statement);
    }
    out.write_all(footer)?;
    Ok(out)
}

/// Runs INSERT statements against a MySQL target database over one connection, inside a
/// transaction. With `Transaction::Run` there is one, and `finish` commits it only once the whole
/// sample worked; with `Transaction::Table` each finished table commits and starts the next. Any
/// failure, or Ctrl+C, rolls back what isn't committed and closes the connection.
#[must_use = "call `finish` to wait for the statements and commit or roll them back"]
pub struct MySqlTarget {
    task: TaskHandle<Ended<Conn>>,
    report: WriterReport,
    place: TargetPlace,
    stop: Stop,
}

impl MySqlTarget {
    /// Connects to the database at `url`, which `place` names in errors, starts a transaction,
    /// and starts the task that runs the statements. With `debug`, a refused statement shows in
    /// full in the error. When `interrupt` fires, it finishes the statement it runs, rolls back
    /// and stops. The task tells `activity`, when there is one, what it does. Returns the target
    /// and the sender to send statements through.
    async fn connect(
        url: &str,
        place: TargetPlace,
        debug: bool,
        transaction: Transaction,
        mut interrupt: Interrupt,
        activity: Option<Arc<Activity>>,
    ) -> Result<(Self, mpsc::Sender<Message>)> {
        let connection_options = Opts::from_url(url).context(ParsingUrl(Side::Target))?;
        let mut connection = Conn::new(connection_options)
            .await
            .at(|| place.at(Step::Connecting(Purpose::Writing)))?;
        connection
            .query_drop("SET NAMES utf8mb4")
            .await
            .at(|| place.at(Step::SettingUp))?;
        connection
            .query_drop("SET SESSION FOREIGN_KEY_CHECKS = 0")
            .await
            .at(|| place.at(Step::SettingUp))?;
        connection
            .query_drop("START TRANSACTION")
            .await
            .at(|| place.at(Step::StartingTransaction))?;

        let (sender, mut receiver) = mpsc::channel::<Message>(QUEUE);
        let report = WriterReport { activity };
        report.commits(transaction.into());
        let stop = Stop::default();
        let task = tokio::spawn({
            let report = report.clone();
            let place = place.clone();
            let stop = stop.clone();
            async move {
                let mut committed = Vec::new();
                let written = async {
                    loop {
                        let waiting = Instant::now();
                        let message = tokio::select! {
                            biased;
                            () = interrupt.first() => {
                                return Err(abandon_mysql(connection, Interrupted.into()).await);
                            }
                            message = receiver.recv() => message,
                        };
                        let idle = Note::Idle(waiting.elapsed());
                        // Once the run failed, nothing more goes to the target, not even a commit.
                        let message = match message {
                            Some(message) if !stop.stopped() => message,
                            Some(_) | None => return Ok((connection, waiting)),
                        };
                        let statement = match message {
                            Message::Statement(statement) => statement,
                            Message::Checkpoint(checkpoint) => {
                                if transaction == Transaction::Table {
                                    report.committing();
                                    let commit =
                                        commit_mysql(&mut connection, &place, &checkpoint).await;
                                    if let Err(error) = commit {
                                        let error = report::note(error, idle);
                                        return Err(abandon_mysql(connection, error).await);
                                    }
                                    report.committed();
                                    if let Checkpoint::Tables(tables) = checkpoint {
                                        committed.extend(tables);
                                    }
                                }
                                continue;
                            }
                        };
                        report.waiting(receiver.len());
                        report.began(&statement);
                        let ran = connection.query_drop(statement.sql.as_slice()).await;
                        report.ended(&statement);
                        if let Err(error) = ran {
                            let refusal =
                                mysql_refusal(&mut connection, &statement, error, debug).await;
                            let refusal =
                                report::note(place.running(&statement).wrap(refusal), idle);
                            return Err(abandon_mysql(connection, refusal).await);
                        }
                    }
                }
                .await;
                Ended { written, committed }
            }
        });
        Ok((
            Self {
                task,
                report,
                place,
                stop,
            },
            sender,
        ))
    }

    /// Waits for every statement to run, then commits, or rolls back unless the `outcome` is
    /// `Keep`. With `Discard`, it runs nothing more it has queued. Drop all senders first.
    ///
    /// # Panics
    ///
    /// Panics if the task that runs the statements panicked.
    pub async fn finish(mut self, outcome: Outcome) -> Finished {
        if outcome == Outcome::Discard {
            self.stop.stop();
        }
        let Ended { written, committed } = (&mut self.task)
            .await
            .expect("the target writer task only returns errors, it doesn't panic");
        Finished {
            written: self.end(written, outcome).await,
            committed,
        }
    }

    /// Commits or rolls back the transaction the writer `written` left open, as `outcome` says.
    async fn end(&self, written: Result<(Conn, Instant)>, outcome: Outcome) -> Result<()> {
        let (mut connection, active) = written?;
        match outcome {
            Outcome::Keep => {
                self.report.committing();
                let idle = Note::Idle(active.elapsed());
                if let Err(error) = connection.query_drop("COMMIT").await {
                    let error = self.place.at(Step::CommittingRun).wrap(error);
                    return Err(report::note(error, idle));
                }
                self.report.committed();
            }
            Outcome::Discard => {
                connection.query_drop("ROLLBACK").await.ok();
            }
        }
        connection.disconnect().await.ok();
        Ok(())
    }
}

/// Runs INSERT statements against a Postgres target database over one connection, inside a
/// transaction, like `MySqlTarget`. Foreign keys go unchecked while the statements run, and the
/// tables' sequences move past the copied rows before the commit.
#[must_use = "call `finish` to wait for the statements and commit or roll them back"]
pub struct PostgresTarget {
    task: TaskHandle<Ended<Connected>>,
    footer: String,
    report: WriterReport,
    place: TargetPlace,
    stop: Stop,
}

impl PostgresTarget {
    /// Connects to the database at `url`, which `place` names in errors, starts a transaction,
    /// and starts the task that runs the INSERTs into `tables`. With `debug`, a refused statement
    /// shows in full in the error. When `interrupt` fires, it finishes the statement it runs,
    /// rolls back and stops. The task tells `activity`, when there is one, what it does. Returns
    /// the target and the sender to send statements through.
    async fn connect(
        url: &str,
        place: TargetPlace,
        tables: &[&str],
        debug: bool,
        transaction: Transaction,
        mut interrupt: Interrupt,
        activity: Option<Arc<Activity>>,
    ) -> Result<(Self, mpsc::Sender<Message>)> {
        let config = postgres::config(url).context(ParsingUrl(Side::Target))?;
        let client = postgres::connect(&config)
            .await
            .at(|| place.at(Step::Connecting(Purpose::Writing)))?;
        let header = str::from_utf8(sql::file_header(Dialect::Postgres))
            .expect("the Postgres header is ASCII");
        client
            .batch_execute(header)
            .await
            .at(|| place.at(Step::SettingUp))?;
        client
            .batch_execute("BEGIN")
            .await
            .at(|| place.at(Step::StartingTransaction))?;
        let footer = String::from_utf8(sql::file_footer(Dialect::Postgres, tables))
            .expect("the footer holds table names, which are UTF-8");

        let (sender, mut receiver) = mpsc::channel::<Message>(QUEUE);
        let report = WriterReport { activity };
        report.commits(transaction.into());
        let stop = Stop::default();
        let task = tokio::spawn({
            let report = report.clone();
            let place = place.clone();
            let stop = stop.clone();
            async move {
                let mut committed = Vec::new();
                let written = async {
                    loop {
                        let waiting = Instant::now();
                        let message = tokio::select! {
                            biased;
                            () = interrupt.first() => {
                                return Err(abandon_postgres(&client, Interrupted.into()).await);
                            }
                            message = receiver.recv() => message,
                        };
                        let idle = Note::Idle(waiting.elapsed());
                        // Once the run failed, nothing more goes to the target, not even a commit.
                        let message = match message {
                            Some(message) if !stop.stopped() => message,
                            Some(_) | None => return Ok((client, waiting)),
                        };
                        let statement = match message {
                            Message::Statement(statement) => statement,
                            Message::Checkpoint(checkpoint) => {
                                if transaction == Transaction::Table {
                                    report.committing();
                                    if let Err(error) = client.batch_execute("COMMIT; BEGIN").await
                                    {
                                        let error = client.why_closed(error).await;
                                        let error = place.committing(&checkpoint).wrap(error);
                                        let error = report::note(error, idle);
                                        return Err(abandon_postgres(&client, error).await);
                                    }
                                    report.committed();
                                    if let Checkpoint::Tables(tables) = checkpoint {
                                        committed.extend(tables);
                                    }
                                }
                                continue;
                            }
                        };
                        // Postgres sends text, so its values, and the statements made of them, are
                        // UTF-8.
                        let sql = match str::from_utf8(&statement.sql) {
                            Ok(sql) => sql,
                            Err(error) => {
                                let error =
                                    anyhow::Error::new(error).context("a statement isn't UTF-8");
                                let error = place.running(&statement).wrap(error);
                                return Err(abandon_postgres(&client, error).await);
                            }
                        };
                        report.waiting(receiver.len());
                        report.began(&statement);
                        // A refused statement aborts the transaction. With debug, a savepoint before
                        // it lets its rows run again one at a time.
                        let ran = if debug {
                            client
                                .batch_execute(&format!("SAVEPOINT {SAVEPOINT};\n{sql}"))
                                .await
                        } else {
                            client.batch_execute(sql).await
                        };
                        report.ended(&statement);
                        if let Err(error) = ran {
                            let error = client.why_closed(error).await;
                            let refusal =
                                postgres_refusal(&client, &statement, sql, error, debug).await;
                            let refusal =
                                report::note(place.running(&statement).wrap(refusal), idle);
                            return Err(abandon_postgres(&client, refusal).await);
                        }
                    }
                }
                .await;
                Ended { written, committed }
            }
        });
        Ok((
            Self {
                task,
                footer,
                report,
                place,
                stop,
            },
            sender,
        ))
    }

    /// Waits for every statement to run, then moves the sequences and commits, or rolls back
    /// unless the `outcome` is `Keep`. With `Discard`, it runs nothing more it has queued. Drop
    /// all senders first.
    ///
    /// # Panics
    ///
    /// Panics if the task that runs the statements panicked.
    pub async fn finish(mut self, outcome: Outcome) -> Finished {
        if outcome == Outcome::Discard {
            self.stop.stop();
        }
        let Ended { written, committed } = (&mut self.task)
            .await
            .expect("the target writer task only returns errors, it doesn't panic");
        Finished {
            written: self.end(written, outcome).await,
            committed,
        }
    }

    /// Moves the sequences and commits, or rolls back, the transaction the writer `written` left
    /// open, as `outcome` says.
    async fn end(&self, written: Result<(Connected, Instant)>, outcome: Outcome) -> Result<()> {
        let (client, active) = written?;
        match outcome {
            Outcome::Keep => {
                self.report.committing();
                let idle = Note::Idle(active.elapsed());
                if let Err(error) = client.batch_execute(&self.footer).await {
                    let error = client.why_closed(error).await;
                    let error = self.place.at(Step::MovingSequences).wrap(error);
                    return Err(report::note(error, idle));
                }
                if let Err(error) = client.batch_execute("COMMIT").await {
                    let error = client.why_closed(error).await;
                    let error = self.place.at(Step::CommittingRun).wrap(error);
                    return Err(report::note(error, idle));
                }
                self.report.committed();
            }
            Outcome::Discard => {
                client.batch_execute("ROLLBACK").await.ok();
            }
        }
        Ok(())
    }
}

/// Commits `connection`'s transaction, which holds what `checkpoint` finished since the last
/// commit, and starts the next one. `place` names the target in errors.
async fn commit_mysql(
    connection: &mut Conn,
    place: &TargetPlace,
    checkpoint: &Checkpoint,
) -> Result<()> {
    connection
        .query_drop("COMMIT")
        .await
        .at(|| place.committing(checkpoint))?;
    connection
        .query_drop("START TRANSACTION")
        .await
        .at(|| place.at(Step::StartingTransaction))
}

/// Rolls back and closes `connection`, so a failed or interrupted run leaves no transaction
/// open on the target, and returns `error`.
async fn abandon_mysql(mut connection: Conn, error: anyhow::Error) -> anyhow::Error {
    connection.query_drop("ROLLBACK").await.ok();
    connection.disconnect().await.ok();
    error
}

/// Rolls back `client`'s transaction, like `abandon_mysql`, and returns `error`. The connection
/// closes when the client drops.
async fn abandon_postgres(client: &Client, error: anyhow::Error) -> anyhow::Error {
    client.batch_execute("ROLLBACK").await.ok();
    error
}

/// Returns whether a refused `statement` runs again row by row: with `debug`, for a sampler's
/// INSERT, unless the failure was `fatal` to the connection.
fn replays_rows(statement: &Statement, debug: bool, fatal: bool) -> bool {
    debug && !fatal && statement.sampler.is_some()
}

/// The savepoint a Postgres target sets before each statement with `debug`.
const SAVEPOINT: &str = "tapas_debug";

/// The error for a `statement` the MySQL target refused with `error`. When its rows run again
/// (see `replays_rows`), it shows the first row the target refuses, with its reason.
async fn mysql_refusal(
    connection: &mut Conn,
    statement: &Statement,
    error: mysql_async::Error,
    debug: bool,
) -> anyhow::Error {
    if replays_rows(statement, debug, error.is_fatal()) {
        // MySQL undoes a refused statement whole, so none of its rows went in yet.
        for row in sql::split_insert(Dialect::MySql, &statement.sql) {
            if let Err(row_error) = connection.query_drop(row.as_slice()).await {
                return anyhow::Error::new(row_error)
                    .context(format!("running {}", refused(&row, debug)));
            }
        }
    }
    anyhow::Error::new(error).context(format!("running {}", refused(&statement.sql, debug)))
}

/// The error for a `statement` the Postgres target refused with `error`, given its SQL as `text`. When its rows run again
/// (see `replays_rows`), it goes back to the savepoint set before the statement and shows the
/// first row the target refuses, with its reason.
async fn postgres_refusal(
    client: &Client,
    statement: &Statement,
    text: &str,
    error: tokio_postgres::Error,
    debug: bool,
) -> anyhow::Error {
    let rolled_back = replays_rows(statement, debug, error.is_closed())
        && client
            .batch_execute(&format!("ROLLBACK TO SAVEPOINT {SAVEPOINT}"))
            .await
            .is_ok();
    if rolled_back {
        for row in sql::split_insert(Dialect::Postgres, text.as_bytes()) {
            let row =
                String::from_utf8(row).expect("splitting UTF-8 at ASCII bytes keeps it UTF-8");
            if let Err(row_error) = client.batch_execute(&row).await {
                return anyhow::Error::new(row_error)
                    .context(format!("running {}", refused(row.as_bytes(), debug)));
            }
        }
    }
    anyhow::Error::new(error).context(format!("running {}", refused(text.as_bytes(), debug)))
}

/// A refused statement, as its error shows it: in full with `debug`, or else its first line,
/// which names the table (and an INSERT's columns), followed by `…` when more follows, so the
/// error holds no values.
fn refused(statement: &[u8], debug: bool) -> String {
    if debug {
        return String::from_utf8_lossy(statement).trim_end().to_owned();
    }
    let Some(end) = statement.iter().position(|&byte| byte == b'\n') else {
        return String::from_utf8_lossy(statement).trim_end().to_owned();
    };
    let first = String::from_utf8_lossy(&statement[..end]);
    if statement[end..].iter().all(u8::is_ascii_whitespace) {
        return first.trim_end().to_owned();
    }
    format!("{first} …")
}

#[cfg(test)]
mod tests {
    use std::time::Instant;
    use std::{env, process};

    use flate2::read::GzDecoder;

    use super::*;

    fn statement_of(sql: &[u8]) -> Message {
        Message::Statement(Statement {
            sql: sql.to_vec(),
            sampler: Some(0),
            rows: 1,
        })
    }

    /// Writes `statement` through a new `SqlFile` at `path` and finishes it with `outcome`.
    fn write_one(path: &Path, statement: &[u8], outcome: Outcome) -> Result<()> {
        let (file, sender) = SqlFile::create(path, Dialect::MySql, &[], None)?;
        sender.blocking_send(statement_of(statement))?;
        drop(sender);
        file.finish(outcome)
    }

    /// Returns what a MySQL SQL file holding `statements` looks like.
    fn mysql_file(statements: &[u8]) -> Vec<u8> {
        let footer = sql::file_footer(Dialect::MySql, &[]);
        [sql::file_header(Dialect::MySql), statements, &footer].concat()
    }

    fn temp_path(name: &str) -> PathBuf {
        env::temp_dir().join(format!("tapas-output-{name}-{}.sql", process::id()))
    }

    #[test]
    fn a_stopped_writer_writes_nothing_more() -> Result<()> {
        let (sender, receiver) = mpsc::channel(4);
        sender.try_send(statement_of(b"INSERT 1;\n"))?;
        sender.try_send(statement_of(b"INSERT 2;\n"))?;
        drop(sender);
        let stop = Stop::default();
        stop.stop();
        let report = WriterReport { activity: None };
        let out = write_statements(Vec::new(), b"head\n", b"foot\n", receiver, &report, &stop)?;
        assert_eq!(
            String::from_utf8(out)?,
            "head\n",
            "the run failed: the queued statements and the footer are left out"
        );
        Ok(())
    }

    #[test]
    fn sql_file_is_moved_into_place_when_kept() -> Result<()> {
        let path = temp_path("keep");
        write_one(&path, b"INSERT 1;\n", Outcome::Keep)?;

        let written = fs::read(&path)?;
        fs::remove_file(&path)?;
        assert_eq!(written, mysql_file(b"INSERT 1;\n"));
        let partial = PathBuf::from(format!("{}.partial", path.display()));
        assert!(
            !partial.exists(),
            "{} should have been renamed",
            partial.display()
        );
        Ok(())
    }

    #[test]
    fn sql_file_is_gzipped_when_its_path_ends_in_gz() -> Result<()> {
        use std::io::Read;

        let path = temp_path("gzip").with_extension("sql.gz");
        write_one(&path, b"INSERT 1;\n", Outcome::Keep)?;

        let mut written = Vec::new();
        let decoded = GzDecoder::new(File::open(&path)?).read_to_end(&mut written);
        fs::remove_file(&path)?;
        decoded.context("reading the file back as gzip")?;
        assert_eq!(written, mysql_file(b"INSERT 1;\n"));
        Ok(())
    }

    #[test]
    fn sql_file_leaves_nothing_behind_when_discarded() -> Result<()> {
        let path = temp_path("discard");
        write_one(&path, b"INSERT 1;\n", Outcome::Discard)?;

        let partial = PathBuf::from(format!("{}.partial", path.display()));
        assert!(
            !path.exists() && !partial.exists(),
            "a failed run must not leave {} or its .partial",
            path.display()
        );
        Ok(())
    }

    #[test]
    fn sql_file_ignores_checkpoints() -> Result<()> {
        let path = temp_path("checkpoint");
        let (file, sender) = SqlFile::create(&path, Dialect::MySql, &[], None)?;
        sender.blocking_send(statement_of(b"INSERT 1;\n"))?;
        sender.blocking_send(Message::Checkpoint(Checkpoint::Prepared))?;
        sender.blocking_send(statement_of(b"INSERT 2;\n"))?;
        drop(sender);
        file.finish(Outcome::Keep)?;

        let written = fs::read(&path)?;
        fs::remove_file(&path)?;
        assert_eq!(written, mysql_file(b"INSERT 1;\nINSERT 2;\n"));
        Ok(())
    }

    #[test]
    fn sql_file_tells_the_activity_the_rows_it_wrote_for_each_sampler() -> Result<()> {
        let path = temp_path("activity");
        let activity = Arc::new(Activity::new_with_samplers(2));
        let (file, sender) =
            SqlFile::create(&path, Dialect::MySql, &[], Some(Arc::clone(&activity)))?;
        sender.blocking_send(Message::Statement(Statement::without_rows(
            b"TRUNCATE users;\n".to_vec(),
        )))?;
        for rows in [3, 4] {
            sender.blocking_send(Message::Statement(Statement {
                sql: b"INSERT 1;\n".to_vec(),
                sampler: Some(1),
                rows,
            }))?;
        }
        drop(sender);
        file.finish(Outcome::Keep)?;
        fs::remove_file(&path)?;

        let seen = activity.snapshot(Instant::now());
        assert_eq!(seen.landed, [0, 7], "a statement with no rows adds none");
        assert_eq!(seen.writer.written, 3, "and still counts as a statement");
        assert_eq!(seen.writer.commits, Commits::Never, "a file has no commit");
        Ok(())
    }

    #[test]
    fn sql_file_is_framed_for_its_dialect() -> Result<()> {
        let path = temp_path("postgres");
        let (file, sender) = SqlFile::create(&path, Dialect::Postgres, &["users"], None)?;
        sender.blocking_send(statement_of(b"INSERT 1;\n"))?;
        drop(sender);
        file.finish(Outcome::Keep)?;

        let written = fs::read(&path)?;
        fs::remove_file(&path)?;
        let expected = [
            sql::file_header(Dialect::Postgres),
            b"INSERT 1;\n",
            &sql::file_footer(Dialect::Postgres, &["users"]),
        ]
        .concat();
        assert_eq!(written, expected);
        Ok(())
    }

    #[test]
    fn a_refused_statement_shows_its_first_line_and_marks_what_it_leaves_out() {
        let insert = b"INSERT INTO `users` (`id`) VALUES\n(1),\n(2);\n";
        assert_eq!(
            refused(insert, false),
            "INSERT INTO `users` (`id`) VALUES …"
        );
        assert_eq!(
            refused(b"DROP TABLE IF EXISTS `users`, `orders`", false),
            "DROP TABLE IF EXISTS `users`, `orders`",
            "nothing follows, so nothing is left out"
        );
        assert_eq!(
            refused(b"TRUNCATE TABLE `users`;\n", false),
            "TRUNCATE TABLE `users`;"
        );
    }

    #[test]
    fn only_a_sampler_s_insert_runs_again_row_by_row() {
        let insert = Statement {
            sql: b"INSERT INTO `users` (`id`) VALUES\n(1),\n(2);\n".to_vec(),
            sampler: Some(0),
            rows: 2,
        };
        let create = Statement::without_rows(b"CREATE TABLE `users` (\n  `id` int\n)".to_vec());
        assert!(replays_rows(&insert, true, false));
        assert!(!replays_rows(&insert, false, false), "only with --debug");
        assert!(
            !replays_rows(&insert, true, true),
            "not on a connection the failure closed"
        );
        assert!(
            !replays_rows(&create, true, false),
            "a statement without rows would split into fragments"
        );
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
