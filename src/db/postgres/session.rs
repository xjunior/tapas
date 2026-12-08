//! Runs statements and small queries on one Postgres connection, and writes a sample over it.

use anyhow::Result;
use tokio_postgres::{Client, SimpleQueryMessage};

use super::Connected;
use crate::db::Dialect;
use crate::db::session::{Refusal, Unwritten};
use crate::report::{At, AtExt, Step};
use crate::sql;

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

/// Readies `client` to write a sample: the settings a SQL file of the sample starts with, then a
/// transaction. `at` says where a step failed.
pub(crate) async fn start_writing(client: &Connected, at: impl Fn(Step) -> At) -> Result<()> {
    let header =
        str::from_utf8(sql::file_header(Dialect::Postgres)).expect("the Postgres header is ASCII");
    client
        .batch_execute(header)
        .await
        .at(|| at(Step::SettingUp))?;
    client
        .batch_execute(sql::begin(Dialect::Postgres))
        .await
        .at(|| at(Step::StartingTransaction))
}

/// Commits the transaction, which `committing` names in an error, and starts the next one, in one
/// round trip.
pub(crate) async fn commit_and_begin(
    client: &Connected,
    committing: impl FnOnce() -> At,
) -> Result<()> {
    let statement = format!("{}; {}", sql::COMMIT, sql::begin(Dialect::Postgres));
    execute(client, &statement).await.at(committing)
}

/// Runs `statement`, one of the sample's. A refused statement aborts the transaction, so with
/// `debug` a savepoint before it lets its rows run again one at a time. A refusal says whether it
/// ended the connection.
pub(crate) async fn write(
    client: &Connected,
    statement: &[u8],
    debug: bool,
) -> Result<(), Unwritten> {
    // Postgres sends text, so its values, and the statements made of them, are UTF-8.
    let statement = str::from_utf8(statement).map_err(|error| {
        Unwritten::NotText(anyhow::Error::new(error).context("a statement isn't UTF-8"))
    })?;
    let ran = if debug {
        client
            .batch_execute(&format!("{};\n{statement}", sql::SAVEPOINT))
            .await
    } else {
        client.batch_execute(statement).await
    };
    match ran {
        Ok(()) => Ok(()),
        Err(error) => {
            let error = client.why_closed(error).await;
            Err(Unwritten::Refused(Refusal {
                ended_connection: error.is_closed(),
                error: error.into(),
            }))
        }
    }
}

/// Goes back to the savepoint `write` set with `debug` before `statement`, an INSERT Postgres
/// refused, runs its rows one at a time, and returns the first one it refuses, with its error.
/// Nothing when it can't go back.
pub(crate) async fn first_refused_row(
    client: &Connected,
    statement: &[u8],
) -> Option<(Vec<u8>, anyhow::Error)> {
    client
        .batch_execute(sql::ROLLBACK_TO_SAVEPOINT)
        .await
        .ok()?;
    for row in sql::split_insert(Dialect::Postgres, statement) {
        let text = str::from_utf8(&row).expect("splitting UTF-8 at ASCII bytes keeps it UTF-8");
        if let Err(error) = client.batch_execute(text).await {
            return Some((row, error.into()));
        }
    }
    None
}

/// Rolls back the transaction, and ignores a failure: the connection may be gone.
pub(crate) async fn roll_back(client: &Connected) {
    client.batch_execute(sql::ROLLBACK).await.ok();
}
