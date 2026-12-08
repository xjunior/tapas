//! One connection that runs statements on a database.

use anyhow::{Context, Result};
use mysql_async::Conn;
use mysql_async::prelude::Queryable;
use tokio_postgres::SimpleQueryMessage;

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
            Connection::MySql(connection) => connection.query_drop(statement).await?,
            Connection::Postgres(client) => {
                if let Err(error) = client.batch_execute(statement).await {
                    return Err(client.why_closed(error).await.into());
                }
            }
        }
        Ok(())
    }

    /// Returns the first column of every row `query`, the work of `step`, returns, leaving out
    /// NULLs.
    pub async fn column_of(&mut self, query: &str, step: Step) -> Result<Vec<String>> {
        let values = match &mut self.connection {
            Connection::MySql(connection) => connection.query(query).await.map_err(Into::into),
            Connection::Postgres(client) => match client.simple_query(query).await {
                Ok(messages) => Ok(messages
                    .iter()
                    .filter_map(|message| match message {
                        SimpleQueryMessage::Row(row) => row.get(0).map(str::to_string),
                        _ => None,
                    })
                    .collect()),
                Err(error) => Err(anyhow::Error::from(client.why_closed(error).await)),
            },
        };
        values.at(|| self.at(step))
    }

    /// Returns the two columns of the first row `query`, the work of `step`, returns, as text.
    pub async fn pair(
        &mut self,
        query: &str,
        step: Step,
    ) -> Result<Option<(Option<String>, Option<String>)>> {
        let pair = match &mut self.connection {
            Connection::MySql(connection) => {
                connection.query_first(query).await.map_err(Into::into)
            }
            Connection::Postgres(client) => match client.simple_query(query).await {
                Ok(messages) => Ok(messages.iter().find_map(|message| match message {
                    SimpleQueryMessage::Row(row) => {
                        let text = |index: usize| row.get(index).map(str::to_string);
                        Some((text(0), text(1)))
                    }
                    _ => None,
                })),
                Err(error) => Err(anyhow::Error::from(client.why_closed(error).await)),
            },
        };
        pair.at(|| self.at(step))
    }
}
