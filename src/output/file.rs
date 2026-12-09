//! Writes the sample to a SQL file.

use std::fs::{self, File};
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};

use anyhow::{Context, Result};
use flate2::Compression;
use flate2::write::GzEncoder;
use tokio::sync::mpsc;

use super::sink::{Message, Outcome, QUEUE, Stop, WriterReport};
use crate::db::Dialect;
use crate::sql;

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
    /// `tables`, between the settings `dialect` needs to load them. The thread tells `report`
    /// what it does. Returns the file and the sender to send statements
    /// through.
    pub fn create(
        path: &Path,
        dialect: Dialect,
        tables: &[&str],
        report: WriterReport,
    ) -> Result<(Self, mpsc::Sender<Message>)> {
        use std::io::Write;

        let (partial, file) = PartialFile::create(path)?;
        let encoding = partial.encoding;
        let (sender, receiver) = mpsc::channel::<Message>(QUEUE);
        let header = sql::file_header(dialect);
        let footer = sql::file_footer(dialect, tables);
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
        report.began(&statement, receiver.len());
        out.write_all(&statement.sql)?;
        report.ended(&statement);
    }
    out.write_all(footer)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;
    use std::{env, process};

    use flate2::read::GzDecoder;

    use super::*;
    use crate::output::{Checkpoint, Statement};
    use crate::plan::SamplerId;
    use crate::progress::activity::{Activity, Commits};

    fn statement_of(sql: &[u8]) -> Message {
        Message::Statement(Statement {
            sql: sql.to_vec(),
            sampler: Some(SamplerId::new(0)),
            rows: 1,
        })
    }

    /// Writes `statement` through a new `SqlFile` at `path` and finishes it with `outcome`.
    fn write_one(path: &Path, statement: &[u8], outcome: Outcome) -> Result<()> {
        let (file, sender) = SqlFile::create(path, Dialect::MySql, &[], WriterReport::default())?;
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
        let report = WriterReport::default();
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
        let (file, sender) = SqlFile::create(&path, Dialect::MySql, &[], WriterReport::default())?;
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
        let (file, sender) = SqlFile::create(
            &path,
            Dialect::MySql,
            &[],
            WriterReport::new(Arc::default(), Some(Arc::clone(&activity))),
        )?;
        sender.blocking_send(Message::Statement(Statement::without_rows(
            b"TRUNCATE users;\n".to_vec(),
        )))?;
        for rows in [3, 4] {
            sender.blocking_send(Message::Statement(Statement {
                sql: b"INSERT 1;\n".to_vec(),
                sampler: Some(SamplerId::new(1)),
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
        let (file, sender) = SqlFile::create(
            &path,
            Dialect::Postgres,
            &["users"],
            WriterReport::default(),
        )?;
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
}
