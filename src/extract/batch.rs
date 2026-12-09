//! Gathers a query's rows into batches and turns each batch into an INSERT statement.

use std::collections::{BTreeMap, BTreeSet};
use std::mem;
use std::time::Instant;

use anyhow::{Result, anyhow};
use tokio::sync::mpsc::error::TrySendError;
use xxhash_rust::xxh3;

use super::Extraction;
use super::cap::too_many_rows;
use super::memory::KeySet;
use super::query::WriterWait;
use crate::config::Columns;
use crate::db::source::RowSink;
use crate::lock::lock;
use crate::output::{Conflict, Message, OutputStopped, Statement};
use crate::plan::SamplerId;
use crate::progress::activity::QueryTicket;
use crate::sanitize::{Placed, Scratch};
use crate::sql::{self, Kind, OnConflict};

/// Gathers one query's rows, as literals, into batches, and writes each batch out once it's full.
pub(super) struct Batcher<'query> {
    context: &'query Extraction,
    index: SamplerId,
    table: &'query str,
    names: Vec<String>,
    keep: Keep<'query>,
    sanitize: Placed<'query>,
    batch: Vec<Vec<Vec<u8>>>,
    /// The most rows in a batch: the table's own `batch_rows`, or else `--batch-rows`.
    batch_rows: usize,
    returned: u64,
    /// Where to count the rows the query has received, when something shows them.
    ticket: Option<&'query QueryTicket<'query>>,
    /// Where to note how long a send waited for the writer.
    writer_wait: &'query WriterWait,
}

impl<'query> Batcher<'query> {
    /// Starts on the rows of a query of sampler `index`, whose columns are `names`, with values
    /// written as `kinds`. Counts the rows it receives on `ticket`, when there is one, and notes
    /// on `writer_wait` how long a send waits for the writer. Fails if the query lacks a column
    /// that other samplers or a sanitize rule need.
    pub(super) fn try_new(
        context: &'query Extraction,
        index: SamplerId,
        names: &[String],
        kinds: &[Kind],
        ticket: Option<&'query QueryTicket<'query>>,
        writer_wait: &'query WriterWait,
    ) -> Result<Self> {
        let sampler = context.plan.sampler(index);
        let table = sampler.table.as_str();
        let mut named = None;
        if let Some(name) = &sampler.name
            && let Some(columns) = context.plan.named_keep.get(name)
        {
            named = Some(NamedKeep {
                name,
                columns: kept_columns(columns, names, table)?,
            });
        }
        let keep = Keep {
            table: kept_columns(&context.plan.tables[table].keep, names, table)?,
            named,
            identity: identity_positions(context.primary_keys.get(table), names),
        };
        let sanitize = context.sanitizer.place(table, names, kinds)?;
        let batch_rows = context.plan.tables[table]
            .batch_rows
            .unwrap_or(context.options.batch_rows);
        Ok(Self {
            context,
            index,
            table,
            names: names.to_vec(),
            keep,
            sanitize,
            batch: Vec::with_capacity(batch_rows),
            batch_rows,
            returned: 0,
            ticket,
            writer_wait,
        })
    }

    /// Adds a row of literals, and writes the batch out once it's full.
    pub(super) async fn push_row(&mut self, row: Vec<Vec<u8>>) -> Result<()> {
        self.batch.push(row);
        self.returned += 1;
        if self.batch.len() >= self.batch_rows {
            let full = mem::replace(&mut self.batch, Vec::with_capacity(self.batch_rows));
            self.write(full).await?;
        }
        Ok(())
    }

    /// Writes out the last batch. Returns the number of rows the query returned.
    pub(super) async fn finish(mut self) -> Result<u64> {
        let last = mem::take(&mut self.batch);
        self.write(last).await?;
        Ok(self.returned)
    }

    async fn write(&self, batch: Vec<Vec<Vec<u8>>>) -> Result<()> {
        // Once per batch, never per row.
        if let Some(ticket) = self.ticket {
            ticket.add_rows(batch.len() as u64);
        }
        let statement = build_statement(
            self.context,
            self.index,
            self.table,
            &self.names,
            &self.keep,
            &self.sanitize,
            batch,
        )?;
        match statement {
            Some(statement) => self.queue(statement).await,
            None => Ok(()),
        }
    }

    /// Hands `statement` to the writer. When its queue is full, the query waits for room, and
    /// says so while it does.
    async fn queue(&self, statement: Statement) -> Result<()> {
        let context = self.context;
        let message = match context.outbox.queue.try_send(Message::Statement(statement)) {
            Ok(()) => {
                context.report_queue();
                return Ok(());
            }
            Err(TrySendError::Full(message)) => message,
            Err(TrySendError::Closed(_)) => return Err(OutputStopped.into()),
        };
        if let Some(ticket) = self.ticket {
            ticket.waits_for_writer(true);
        }
        context.report_queue();
        let blocked = Instant::now();
        let sent = context.outbox.queue.send(message).await;
        self.writer_wait.record(blocked.elapsed());
        if let Some(ticket) = self.ticket {
            ticket.waits_for_writer(false);
        }
        sent.map_err(|_| OutputStopped)?;
        context.report_queue();
        Ok(())
    }
}

impl RowSink for Batcher<'_> {
    async fn push(&mut self, row: Vec<Vec<u8>>) -> Result<()> {
        self.push_row(row).await
    }
}

/// The columns of a reference whose values are remembered.
#[derive(Debug, Clone, PartialEq)]
struct KeptColumn<'plan> {
    columns: &'plan Columns,
    /// Where each of the columns sits in the query's rows.
    positions: Vec<usize>,
}

/// The columns of a query's rows to remember for the sampler's own name.
#[derive(Debug, Clone, PartialEq)]
struct NamedKeep<'plan> {
    name: &'plan str,
    columns: Vec<KeptColumn<'plan>>,
}

/// Which columns of a query's rows to remember: for the table, and for the sampler's own name.
/// Also which tell the table's rows apart.
#[derive(Debug, Clone, PartialEq)]
struct Keep<'plan> {
    table: Vec<KeptColumn<'plan>>,
    named: Option<NamedKeep<'plan>>,
    /// Where the table's primary key columns sit in the query's rows, which tell its rows apart.
    /// Empty when the table has no known key, and whole rows tell them apart.
    identity: Vec<usize>,
}

/// Finds where each of `columns` sits among a query's column `names`. Fails if `table` lacks one.
fn kept_columns<'plan>(
    kept_columns: &'plan BTreeSet<Columns>,
    names: &[String],
    table: &str,
) -> Result<Vec<KeptColumn<'plan>>> {
    let mut kept = Vec::with_capacity(kept_columns.len());
    for columns in kept_columns {
        let mut positions = Vec::with_capacity(columns.as_slice().len());
        for name in columns.iter() {
            let position = names
                .iter()
                .position(|found| found == name)
                .ok_or_else(|| {
                    anyhow!("{table} has no column {name}, which another sampler depends on")
                })?;
            positions.push(position);
        }
        kept.push(KeptColumn { columns, positions });
    }
    Ok(kept)
}

/// Finds where the columns of a table's primary key `key` sit among a query's column `names`.
/// Returns none when the table has no known key or the query lacks one of its columns, so whole
/// rows tell its rows apart.
#[must_use]
fn identity_positions(key: Option<&Vec<String>>, names: &[String]) -> Vec<usize> {
    let Some(key) = key else {
        return Vec::new();
    };
    let positions: Option<Vec<usize>> = key
        .iter()
        .map(|column| names.iter().position(|name| name == column))
        .collect();
    positions.unwrap_or_default()
}

/// Turns the `batch` of sampler `index`'s rows into one INSERT. Drops the rows the table already
/// has, remembers the values the table's children need, and replaces the sanitized values. Returns
/// nothing when no row is left.
fn build_statement(
    context: &Extraction,
    index: SamplerId,
    table: &str,
    names: &[String],
    keep: &Keep<'_>,
    sanitize: &Placed<'_>,
    batch: Vec<Vec<Vec<u8>>>,
) -> Result<Option<Statement>> {
    // Reused for every composite key of the batch.
    let mut tuple: Vec<u8> = Vec::new();

    // A named sampler's keys come from every row it returned, even rows another sampler of the
    // table already wrote.
    if let Some(named) = &keep.named {
        let mut state = lock(&context.memory.named[named.name]);
        for row in &batch {
            for column in &named.columns {
                let keys = state
                    .keys
                    .get_mut(column.columns)
                    .expect("a named sampler's state has a key set per kept column");
                remember(keys, row, &column.positions, &mut tuple);
            }
        }
    }

    let returned = batch.len() as u64;
    let mut rows = {
        let dedupe = context.plan.tables[table].dedupe;
        let mut state = lock(&context.memory.tables[table]);
        let mut rows = Vec::with_capacity(batch.len());
        for row in batch {
            if dedupe && !state.seen.insert(identity_hash(&row, &keep.identity)) {
                continue;
            }
            for column in &keep.table {
                let keys = state
                    .keys
                    .get_mut(column.columns)
                    .expect("a table's state has a key set per kept column");
                remember(keys, &row, &column.positions, &mut tuple);
            }
            rows.push(row);
        }
        state.rows += rows.len() as u64;
        context.progress.add_rows(rows.len() as u64);
        rows
    };
    if let Some(board) = &context.board {
        board.wrote(index, returned, rows.len() as u64);
    }
    if let Err(written) = context.outbox.cap.add(rows.len() as u64) {
        let max = context
            .options
            .max_rows
            .expect("only a run with a cap goes over it");
        // Only on the way out, so locking each table here costs nothing on the hot path.
        let counts: BTreeMap<&str, u64> = context
            .memory
            .tables
            .iter()
            .map(|(name, state)| (name.as_str(), lock(state).rows))
            .collect();
        return Err(too_many_rows(written, max, counts.into_iter()));
    }

    // After dedupe and keys, which need the original values, and only for rows that are written.
    if !sanitize.is_empty() {
        let mut scratch = Scratch::default();
        for row in &mut rows {
            sanitize.apply(row, &mut scratch);
        }
    }

    if rows.is_empty() {
        return Ok(None);
    }
    let on_conflict = match context.options.on_conflict {
        Conflict::Fail => OnConflict::Fail,
        Conflict::Skip => OnConflict::Skip,
        Conflict::Update => OnConflict::Update {
            key: context.primary_keys.get(table).map_or(&[], Vec::as_slice),
        },
    };
    let sql = sql::insert(context.source.dialect(), table, names, &rows, on_conflict);
    Ok(Some(Statement {
        sql,
        sampler: Some(index),
        rows: rows.len(),
    }))
}

/// Remembers the value `row` holds in a kept column in `keys`: its literal, or for a composite
/// reference the literals of its columns as a tuple, such as `(1, 2)`, which `IN` takes as it is.
/// A NULL in any of the columns points at nothing, so nothing is remembered. `tuple` is scratch
/// space, reused from row to row.
pub(super) fn remember(
    keys: &mut KeySet,
    row: &[Vec<u8>],
    positions: &[usize],
    tuple: &mut Vec<u8>,
) {
    if let [position] = positions {
        if row[*position] != sql::NULL {
            keys.insert(&row[*position]);
        }
        return;
    }
    tuple.clear();
    tuple.push(b'(');
    for (index, &position) in positions.iter().enumerate() {
        if row[position] == sql::NULL {
            return;
        }
        if index > 0 {
            tuple.extend_from_slice(b", ");
        }
        tuple.extend_from_slice(&row[position]);
    }
    tuple.push(b')');
    keys.insert(tuple);
}

/// Hashes the values that tell a row apart: the ones at `identity`, or every value when it is
/// empty.
#[must_use]
fn identity_hash(row: &[Vec<u8>], identity: &[usize]) -> u128 {
    if identity.is_empty() {
        row_hash(row)
    } else {
        hash_literals(identity.iter().map(|&position| &row[position]))
    }
}

#[must_use]
pub(super) fn row_hash(row: &[Vec<u8>]) -> u128 {
    hash_literals(row.iter())
}

#[must_use]
fn hash_literals<'row>(literals: impl Iterator<Item = &'row Vec<u8>>) -> u128 {
    // Each value's length goes first, so moving a byte between columns changes the hash.
    let mut hasher = xxh3::Xxh3::new();
    for literal in literals {
        hasher.update(&(literal.len() as u64).to_le_bytes());
        hasher.update(literal);
    }
    hasher.digest128()
}
