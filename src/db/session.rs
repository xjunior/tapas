//! One connection that runs statements on a database.

use anyhow::{Context, Result};
use mysql_async::Conn;

use crate::db::mysql;
use crate::db::postgres::{self, Connected};
use crate::db::{Dialect, Endpoint, Side};
use crate::report::{At, AtExt, ParsingUrl, Purpose, Step};

/// One connection to the database being sanitized, the target.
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
    /// Connects to the `dialect` database at `url`.
    pub async fn connect(dialect: Dialect, url: &str) -> Result<Self> {
        let endpoint = Endpoint::parse(url).context(ParsingUrl(Side::Target))?;
        let connection = match dialect {
            Dialect::MySql => Connection::MySql(
                mysql::connect::connect(url, Side::Target, &endpoint, Purpose::Sanitizing).await?,
            ),
            Dialect::Postgres => Connection::Postgres(
                postgres::connect::connect(url, Side::Target, &endpoint, Purpose::Sanitizing)
                    .await?,
            ),
        };
        Ok(Self {
            connection,
            endpoint,
        })
    }

    /// Says where a failure at `step` happened.
    pub(crate) fn at(&self, step: Step) -> At {
        At {
            side: Side::Target,
            endpoint: self.endpoint.clone(),
            step,
        }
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
}
