//! One connection that runs statements on a database.

use anyhow::{Context, Result};
use mysql_async::Conn;

use crate::db::dialect::identity_query;
use crate::db::identity::Identity;
use crate::db::mysql;
use crate::db::postgres::{self, Connected};
use crate::db::{Dialect, Endpoint, Side};
use crate::report::{At, AtExt, Catalog, ParsingUrl, Purpose, Step};
use crate::sql;

/// One connection that runs statements on the target: a database being written, or one
/// sanitized in place.
pub struct Session {
    connection: Connection,
    endpoint: Endpoint,
}

/// A connection to a server of either dialect.
enum Connection {
    /// A MySQL server.
    MySql(Conn),
    /// A Postgres server.
    Postgres(Connected),
}

impl Session {
    /// Connects to the `dialect` database at `url`, for `purpose`.
    pub async fn connect(dialect: Dialect, url: &str, purpose: Purpose) -> Result<Self> {
        let endpoint = Endpoint::parse(url).context(ParsingUrl(Side::Target))?;
        let side = Side::Target;
        let connection = match dialect {
            Dialect::MySql => {
                Connection::MySql(mysql::connect::connect(url, side, &endpoint, purpose).await?)
            }
            Dialect::Postgres => Connection::Postgres(
                postgres::connect::connect(url, side, &endpoint, purpose).await?,
            ),
        };
        Ok(Self {
            connection,
            endpoint,
        })
    }

    /// Says where a failure at `step` happened.
    pub(crate) fn at(&self, step: Step) -> At {
        place(&self.endpoint, step)
    }

    /// Runs `statement`, the work of `step`.
    pub async fn execute(&mut self, statement: &str, step: Step) -> Result<()> {
        self.run(statement).await.at(|| self.at(step))
    }

    /// Runs `statement`, and returns the driver's error.
    pub(crate) async fn run(&mut self, statement: &str) -> Result<()> {
        match &mut self.connection {
            Connection::MySql(connection) => {
                mysql::session::execute(connection, statement.as_bytes()).await?;
            }
            Connection::Postgres(client) => postgres::session::execute(client, statement).await?,
        }
        Ok(())
    }

    /// Returns the rows `query`, the work of `step`, returns, with every value as text. For small
    /// answers: rows of data stream through a [`Source`](super::Source).
    pub async fn text_rows(&mut self, query: &str, step: Step) -> Result<Vec<Vec<Option<String>>>> {
        let rows = match &mut self.connection {
            Connection::MySql(connection) => mysql::session::text_rows(connection, query).await,
            Connection::Postgres(client) => {
                match postgres::session::text_rows(client, query).await {
                    Ok(rows) => Ok(rows),
                    Err(error) => Err(client.why_closed(error).await.into()),
                }
            }
        };
        rows.at(|| self.at(step))
    }

    /// Asks the server which database the connection reached.
    /// Nothing when it can't say.
    pub(super) async fn identity(&mut self) -> Result<Option<Identity>> {
        let dialect = match &self.connection {
            Connection::MySql(_) => Dialect::MySql,
            Connection::Postgres(_) => Dialect::Postgres,
        };
        let step = Step::Catalog(Catalog::Identity);
        Identity::from_answer(self.text_rows(identity_query(dialect), step).await)
    }

    /// Returns the first column of every row `query`, the work of `step`, returns, leaving out
    /// NULLs.
    pub async fn column_of(&mut self, query: &str, step: Step) -> Result<Vec<String>> {
        let rows = self.text_rows(query, step).await?;
        Ok(rows
            .into_iter()
            .filter_map(|row| row.into_iter().next().flatten())
            .collect())
    }

    /// Returns the two columns of the first row `query`, the work of `step`, returns, as text.
    pub async fn pair(
        &mut self,
        query: &str,
        step: Step,
    ) -> Result<Option<(Option<String>, Option<String>)>> {
        let rows = self.text_rows(query, step).await?;
        Ok(rows.into_iter().next().map(|row| {
            let mut values = row.into_iter();
            (values.next().flatten(), values.next().flatten())
        }))
    }

    /// Readies the connection to write a sample: the settings its statements need, and a
    /// transaction.
    pub(crate) async fn start_writing(&mut self) -> Result<()> {
        let at = |step| place(&self.endpoint, step);
        match &mut self.connection {
            Connection::MySql(connection) => mysql::session::start_writing(connection, at).await,
            Connection::Postgres(client) => postgres::session::start_writing(client, at).await,
        }
    }

    /// Runs `statement`, one of the sample's, with a savepoint before it with `debug` where the
    /// database needs one to run its rows again.
    pub(crate) async fn write(&mut self, statement: &[u8], debug: bool) -> Result<(), Unwritten> {
        match &mut self.connection {
            Connection::MySql(connection) => mysql::session::write(connection, statement).await,
            Connection::Postgres(client) => {
                postgres::session::write(client, statement, debug).await
            }
        }
    }

    /// Runs the rows of `statement`, an INSERT that `write` with `debug` was refused, one at a
    /// time, and returns the first one the database refuses, with its error. Nothing when every
    /// row went in, or the database couldn't go back to before the statement.
    pub(crate) async fn first_refused_row(
        &mut self,
        statement: &[u8],
    ) -> Option<(Vec<u8>, anyhow::Error)> {
        match &mut self.connection {
            Connection::MySql(connection) => {
                mysql::session::first_refused_row(connection, statement).await
            }
            Connection::Postgres(client) => {
                postgres::session::first_refused_row(client, statement).await
            }
        }
    }

    /// Commits the transaction, which `committing` names in an error, and starts the next one.
    pub(crate) async fn commit_and_begin(&mut self, committing: impl FnOnce() -> At) -> Result<()> {
        let at = |step| place(&self.endpoint, step);
        match &mut self.connection {
            Connection::MySql(connection) => {
                mysql::session::commit_and_begin(connection, committing, at).await
            }
            Connection::Postgres(client) => {
                postgres::session::commit_and_begin(client, committing).await
            }
        }
    }

    /// Runs `footer`, unless it's empty, then commits the transaction: the end of a run.
    pub(crate) async fn commit(&mut self, footer: &str) -> Result<()> {
        if !footer.is_empty() {
            self.execute(footer, Step::MovingSequences).await?;
        }
        self.execute(sql::COMMIT, Step::CommittingRun).await
    }

    /// Returns what the server warned of since the last call, in order. Postgres sends its
    /// warnings as it raises them; MySQL only counts them, and tapas doesn't ask it for them.
    pub(crate) fn take_warnings(&mut self) -> Vec<String> {
        match &mut self.connection {
            Connection::MySql(_) => Vec::new(),
            Connection::Postgres(client) => client.take_warnings(),
        }
    }

    /// Rolls back the transaction, and ignores a failure: the connection may be gone.
    pub(crate) async fn roll_back(&mut self) {
        match &mut self.connection {
            Connection::MySql(connection) => mysql::session::roll_back(connection).await,
            Connection::Postgres(client) => postgres::session::roll_back(client).await,
        }
    }

    /// Closes the connection.
    pub(crate) async fn close(self) {
        match self.connection {
            Connection::MySql(connection) => mysql::session::close(connection).await,
            // The connection closes when its client drops.
            Connection::Postgres(_) => {}
        }
    }
}

/// Says where a failure at `step` happened, on the target at `endpoint`.
fn place(endpoint: &Endpoint, step: Step) -> At {
    At {
        side: Side::Target,
        endpoint: endpoint.clone(),
        step,
    }
}

/// Why a statement of the sample wasn't written.
pub(crate) enum Unwritten {
    /// It isn't text, which the database takes statements as. It never ran.
    NotText(anyhow::Error),
    /// The database refused it.
    Refused(Refusal),
}

/// A statement the database refused.
pub(crate) struct Refusal {
    /// The database's error.
    pub(crate) error: anyhow::Error,
    /// Whether the error ended the connection, so nothing more can run on it.
    pub(crate) ended_connection: bool,
}
