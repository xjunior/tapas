//! Writes the sample into a target database.

use std::time::Instant;

use anyhow::{Context, Result};
use tokio::sync::mpsc;
use tokio::task::JoinHandle as TaskHandle;

use super::sink::{
    Checkpoint, Closed, Message, Opened, Outcome, QUEUE, Sink, Statement, Stop, Transaction,
    WriterReport,
};
use crate::db::identity::refuse_same_server;
use crate::db::session::{Refusal, Unwritten};
use crate::db::{Endpoint, Session, Side, Source};
use crate::interrupt::{Interrupt, Interrupted};
use crate::report::{self, At, Note, ParsingUrl, Purpose, Step};
use crate::sql;

/// A target database, and the table each sampler writes, which its errors name.
#[derive(Debug, Clone)]
pub(super) struct TargetPlace {
    endpoint: Endpoint,
    /// By index into `Plan::samplers`.
    sampler_tables: Vec<String>,
}

impl TargetPlace {
    /// Reads where the target at `url` is, which writes the tables of `sampler_tables`.
    pub(super) fn try_new(url: &str, sampler_tables: &[&str]) -> Result<Self> {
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
                    .get(sampler.index())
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

/// What a target's writer task ends with.
struct Ended {
    /// The session, and when it last finished a statement or a commit; or why the writer failed.
    written: Result<(Session, Instant)>,
    /// The tables it committed, in order.
    committed: Vec<String>,
}

/// Runs INSERT statements against a target database over one connection, inside a transaction.
/// With `Transaction::Run` there is one, and `finish` commits it only once the whole sample worked;
/// with `Transaction::Table` each finished table commits and starts the next. Foreign keys go
/// unchecked while the statements run, and the footer the dialect needs, such as moving Postgres's
/// sequences past the copied rows, runs before the last commit. Any failure, or Ctrl+C, rolls back
/// what isn't committed and closes the connection.
#[must_use = "call `finish` to wait for the statements and commit or roll them back"]
pub struct Target {
    task: TaskHandle<Ended>,
    footer: String,
    report: WriterReport,
    stop: Stop,
}

impl Target {
    /// Connects to the database at `url`, of the dialect of `source`, which `place` names in
    /// errors. Refuses it when it is the database `source` reads, before it runs anything that
    /// writes. Then starts a transaction, and the task that runs the INSERTs into `tables`. With
    /// `debug`, a refused statement shows in full in the error. When `interrupt` fires, it
    /// finishes the statement it runs, rolls back and stops. The task tells `report` what it
    /// does. Returns the target, the sender to send statements through, and what the
    /// run has to note when a server couldn't say what it is.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn connect(
        url: &str,
        source: &Source,
        place: TargetPlace,
        tables: &[&str],
        debug: bool,
        transaction: Transaction,
        mut interrupt: Interrupt,
        report: WriterReport,
    ) -> Result<Opened> {
        let dialect = source.dialect();
        let mut session = Session::connect(dialect, url, Purpose::Writing).await?;
        let unasked = match refuse_same_server(source, &mut session).await {
            Ok(unasked) => unasked,
            Err(error) => {
                session.close().await;
                return Err(error);
            }
        };
        session.start_writing().await?;
        let footer = if dialect.runs_footer() {
            String::from_utf8(sql::file_footer(dialect, tables))
                .expect("the footer holds table names, which are UTF-8")
        } else {
            String::new()
        };

        let (sender, mut receiver) = mpsc::channel::<Message>(QUEUE);
        report.commits(transaction.into());
        let stop = Stop::default();
        let task = tokio::spawn({
            let report = report.clone();
            let stop = stop.clone();
            async move {
                let mut committed = Vec::new();
                let written = async {
                    loop {
                        let waiting = Instant::now();
                        let message = tokio::select! {
                            biased;
                            () = interrupt.first() => {
                                return Err(abandon(session, Interrupted::default().into()).await);
                            }
                            message = receiver.recv() => message,
                        };
                        let idle = Note::Idle(waiting.elapsed());
                        // Once the run failed, nothing more goes to the target, not even a commit.
                        let message = match message {
                            Some(message) if !stop.stopped() => message,
                            Some(_) | None => return Ok((session, waiting)),
                        };
                        let statement = match message {
                            Message::Statement(statement) => statement,
                            Message::Checkpoint(checkpoint) => {
                                if transaction == Transaction::Table {
                                    report.committing(receiver.len());
                                    let commit = session
                                        .commit_and_begin(|| place.committing(&checkpoint))
                                        .await;
                                    if let Err(error) = commit {
                                        let error = report::note(error, idle);
                                        return Err(abandon(session, error).await);
                                    }
                                    report.committed();
                                }
                                match checkpoint {
                                    Checkpoint::Tables(tables) => {
                                        if transaction == Transaction::Table {
                                            committed.extend(tables);
                                        }
                                    }
                                    // The run waits for this before it asks for the first row.
                                    Checkpoint::Prepared => {
                                        report.prepared(session.take_warnings());
                                    }
                                }
                                continue;
                            }
                        };
                        report.began(&statement, receiver.len());
                        let refusal = match session.write(&statement.sql, debug).await {
                            Ok(()) => None,
                            Err(Unwritten::Refused(refusal)) => Some(refusal),
                            Err(Unwritten::NotText(error)) => {
                                let error = place.running(&statement).wrap(error);
                                return Err(abandon(session, error).await);
                            }
                        };
                        report.ended(&statement);
                        if let Some(refusal) = refusal {
                            let refusal =
                                refused_error(&mut session, &statement, refusal, debug).await;
                            let refusal =
                                report::note(place.running(&statement).wrap(refusal), idle);
                            return Err(abandon(session, refusal).await);
                        }
                    }
                }
                .await;
                Ended { written, committed }
            }
        });
        Ok(Opened {
            sink: Sink::Database(Self {
                task,
                footer,
                report,
                stop,
            }),
            sender,
            unasked,
        })
    }

    /// Waits for every statement to run, then runs the footer and commits, or rolls back unless
    /// the `outcome` is `Keep`. With `Discard`, it runs nothing more it has queued. Drop all
    /// senders first.
    ///
    /// # Panics
    ///
    /// Panics if the task that runs the statements panicked.
    pub async fn finish(mut self, outcome: Outcome) -> Closed {
        if outcome == Outcome::Discard {
            self.stop.stop();
        }
        let Ended { written, committed } = (&mut self.task)
            .await
            .expect("the target writer task only returns errors, it doesn't panic");
        Closed {
            written: self.end(written, outcome).await,
            committed,
        }
    }

    /// Runs the footer and commits, or rolls back, the transaction the writer `written` left
    /// open, as `outcome` says.
    async fn end(&self, written: Result<(Session, Instant)>, outcome: Outcome) -> Result<()> {
        let (mut session, active) = written?;
        match outcome {
            Outcome::Keep => {
                self.report.committing(0);
                let idle = Note::Idle(active.elapsed());
                if let Err(error) = session.commit(&self.footer).await {
                    return Err(report::note(error, idle));
                }
                self.report.committed();
            }
            Outcome::Discard => session.roll_back().await,
        }
        session.close().await;
        Ok(())
    }
}

/// Rolls back and closes `session`, so a failed or interrupted run leaves no transaction open on
/// the target, and returns `error`.
async fn abandon(mut session: Session, error: anyhow::Error) -> anyhow::Error {
    session.roll_back().await;
    session.close().await;
    error
}

/// Returns whether a refused `statement` runs again row by row: with `debug`, for a sampler's
/// INSERT, unless the failure was `fatal` to the connection.
fn replays_rows(statement: &Statement, debug: bool, fatal: bool) -> bool {
    debug && !fatal && statement.sampler.is_some()
}

/// The error for a `statement` the target refused. When its rows run again (see
/// `replays_rows`), it shows the first row the target refuses, with its reason.
async fn refused_error(
    session: &mut Session,
    statement: &Statement,
    refusal: Refusal,
    debug: bool,
) -> anyhow::Error {
    if replays_rows(statement, debug, refusal.ended_connection)
        && let Some((row, error)) = session.first_refused_row(&statement.sql).await
    {
        return error.context(format!("running {}", refused(&row, debug)));
    }
    refusal
        .error
        .context(format!("running {}", refused(&statement.sql, debug)))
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
    use super::*;
    use crate::plan::SamplerId;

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
            sampler: Some(SamplerId::new(0)),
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
}
