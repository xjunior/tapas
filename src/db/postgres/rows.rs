//! Streams the rows of a query on Postgres, as SQL literals.

use std::pin;
use std::time::Instant;

use anyhow::Result;
use tokio_postgres::SimpleQueryMessage;

use super::Pool;
use crate::db::Dialect;
use crate::db::source::{Queried, RowSink, Source};
use crate::report::{AtExt, Purpose, Step};
use crate::sql::{self, Kind};

/// Runs a query on Postgres with the simple query protocol, which sends every value as text that
/// reads back as the same value, whatever its type. So every value is written as a quoted literal,
/// and Postgres turns it back into the column's type.
pub(crate) async fn postgres_rows<S: RowSink>(
    source: &Source,
    pool: &Pool,
    table: &str,
    query: &[u8],
    connected: impl FnOnce(),
    start: impl FnOnce(&[String], &[Kind]) -> Result<S>,
) -> Result<Queried<S>> {
    use futures_util::StreamExt;

    // Built from the config and from values Postgres sent as text, so always UTF-8.
    let query = str::from_utf8(query)?;
    let asked = Instant::now();
    let connection = pool.get().await.at(|| {
        source.at(Step::Connecting(Purpose::Reading {
            table: table.to_string(),
        }))
    })?;
    let waited = asked.elapsed();
    connected();
    let reading = || {
        source.at(Step::Reading {
            table: table.to_string(),
        })
    };
    let messages = connection.simple_query_raw(query).await.at(reading)?;
    let mut messages = pin::pin!(messages);

    let columns = loop {
        match messages.next().await {
            Some(message) => {
                let message = match message {
                    Ok(message) => message,
                    Err(error) => return Err(reading().wrap(connection.why_closed(error).await)),
                };
                if let SimpleQueryMessage::RowDescription(columns) = message {
                    break columns;
                }
            }
            None => return Ok(Queried { sink: None, waited }),
        }
    };
    let names: Vec<String> = columns
        .iter()
        .map(|column| column.name().to_string())
        .collect();
    let kinds = vec![Kind::Text; names.len()];
    let mut sink = start(&names, &kinds)?;

    while let Some(message) = messages.next().await {
        let message = match message {
            Ok(message) => message,
            Err(error) => return Err(reading().wrap(connection.why_closed(error).await)),
        };
        let SimpleQueryMessage::Row(row) = message else {
            continue;
        };
        let mut literals = Vec::with_capacity(names.len());
        for column in 0..names.len() {
            let value = row.try_get(column).at(reading)?.map(str::as_bytes);
            literals.push(sql::literal(Dialect::Postgres, Kind::Text, value));
        }
        sink.push(literals).await?;
    }
    Ok(Queried {
        sink: Some(sink),
        waited,
    })
}
