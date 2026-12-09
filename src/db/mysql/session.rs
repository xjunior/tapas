//! Runs statements and small queries on one MySQL connection, and writes a sample over it.

use anyhow::{Context, Result};
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Row};

use crate::db::Dialect;
use crate::db::session::{Refusal, Unwritten};
use crate::report::{At, AtExt, Step};
use crate::sql;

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

/// Readies `connection` to write a sample: its foreign keys go unchecked, since a sample's tables
/// can't pass them in the order they're written, and a transaction starts. `at` says where a step
/// failed.
pub(crate) async fn start_writing(connection: &mut Conn, at: impl Fn(Step) -> At) -> Result<()> {
    connection
        .query_drop("SET SESSION FOREIGN_KEY_CHECKS = 0")
        .await
        .at(|| at(Step::SettingUp))?;
    connection
        .query_drop(sql::begin(Dialect::MySql))
        .await
        .at(|| at(Step::StartingTransaction))
}

/// Commits the transaction, which `committing` names in an error, and starts the next one.
pub(crate) async fn commit_and_begin(
    connection: &mut Conn,
    committing: impl FnOnce() -> At,
    at: impl Fn(Step) -> At,
) -> Result<()> {
    connection.query_drop(sql::COMMIT).await.at(committing)?;
    connection
        .query_drop(sql::begin(Dialect::MySql))
        .await
        .at(|| at(Step::StartingTransaction))
}

/// Runs `statement`, one of the sample's. A refusal says whether it ended the connection.
pub(crate) async fn write(connection: &mut Conn, statement: &[u8]) -> Result<(), Unwritten> {
    execute(connection, statement).await.map_err(|error| {
        Unwritten::Refused(Refusal {
            ended_connection: error.is_fatal(),
            error: error.into(),
        })
    })
}

/// Runs the rows of `statement`, an INSERT MySQL refused, one at a time, and returns the first one
/// it refuses, with its error. MySQL undoes a refused statement whole, so none of its rows went in
/// yet.
pub(crate) async fn first_refused_row(
    connection: &mut Conn,
    statement: &[u8],
) -> Option<(Vec<u8>, anyhow::Error)> {
    for row in sql::split_insert(Dialect::MySql, statement) {
        if let Err(error) = execute(connection, &row).await {
            return Some((row, error.into()));
        }
    }
    None
}

/// Rolls back the transaction, and ignores a failure: the connection may be gone.
pub(crate) async fn roll_back(connection: &mut Conn) {
    connection.query_drop(sql::ROLLBACK).await.ok();
}

/// Closes `connection`, politely.
pub(crate) async fn close(connection: Conn) {
    connection.disconnect().await.ok();
}
