//! Runs statements and small queries on one Postgres connection.

use tokio_postgres::{Client, SimpleQueryMessage};

use super::Connected;

/// Runs `statement`, which may be several separated by `;`. When the server ended the connection,
/// the error is the reason it gave.
pub(crate) async fn execute(
    client: &Connected,
    statement: &str,
) -> Result<(), tokio_postgres::Error> {
    match client.batch_execute(statement).await {
        Ok(()) => Ok(()),
        Err(error) => Err(client.why_closed(error).await),
    }
}

/// Runs `query` with the simple query protocol, which sends every value as text, and returns its
/// rows. For the catalog and other small answers: rows of data stream through `rows.rs`.
pub(crate) async fn text_rows(
    client: &Client,
    query: &str,
) -> Result<Vec<Vec<Option<String>>>, tokio_postgres::Error> {
    let messages = client.simple_query(query).await?;
    let rows = messages
        .iter()
        .filter_map(|message| match message {
            SimpleQueryMessage::Row(row) => Some(
                (0..row.len())
                    .map(|index| row.get(index).map(str::to_string))
                    .collect(),
            ),
            _ => None,
        })
        .collect();
    Ok(rows)
}
