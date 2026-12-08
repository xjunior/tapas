//! Runs statements and small queries on one MySQL connection.

use anyhow::{Context, Result};
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Row};

/// Runs `statement`.
pub(crate) async fn execute(
    connection: &mut Conn,
    statement: &[u8],
) -> Result<(), mysql_async::Error> {
    connection.query_drop(statement).await
}

/// Runs `query` and returns its rows, with every value as text. For the catalog and other small
/// answers: rows of data stream through `rows.rs`.
pub(crate) async fn text_rows(
    connection: &mut Conn,
    query: &str,
) -> Result<Vec<Vec<Option<String>>>> {
    let rows: Vec<Row> = connection.query(query).await?;
    let mut texts = Vec::with_capacity(rows.len());
    for row in rows {
        let mut values = Vec::with_capacity(row.len());
        for value in row.unwrap() {
            let value: Option<String> =
                mysql_async::from_value_opt(value).context("reading a value as text")?;
            values.push(value);
        }
        texts.push(values);
    }
    Ok(texts)
}
