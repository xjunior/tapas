//! Gathers a query's rows into batches and turns each batch into an INSERT statement.

use std::collections::BTreeSet;
use std::mem;
use std::time::Instant;

use anyhow::{Result, anyhow};
use tokio::sync::mpsc::error::TrySendError;

use super::Extraction;
use super::memory::{Keep, KeptColumn, NamedKeep};
use super::query::WriterWait;
use crate::config::Columns;
use crate::db::source::RowSink;
use crate::output::{Conflict, Message, OutputStopped, Statement};
use crate::plan::SamplerId;
use crate::progress::run_report::QueryReport;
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
    /// What the query tells whoever is watching.
    query: &'query QueryReport<'query>,
    /// Where to note how long a send waited for the writer.
    writer_wait: &'query WriterWait,
}

impl<'query> Batcher<'query> {
    /// Starts on the rows of a query of sampler `index`, whose columns are `names`, with values
    /// written as `kinds`. Reports the rows it receives and its waits on `query`, and notes
    /// on `writer_wait` how long a send waits for the writer. Fails if the query lacks a column
    /// that other samplers or a sanitize rule need.
    pub(super) fn try_new(
        context: &'query Extraction,
        index: SamplerId,
        names: &[String],
        kinds: &[Kind],
        query: &'query QueryReport<'query>,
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
            query,
            writer_wait,
        })
    }

    /// Adds a row of literals, and writes the batch out once it's full.
    async fn push_row(&mut self, row: Vec<Vec<u8>>) -> Result<()> {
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
        self.query.add_rows(batch.len() as u64);
        match self.build_statement(batch)? {
            Some(statement) => self.queue(statement).await,
            None => Ok(()),
        }
    }

    /// Turns `batch` into one INSERT: remembers a named sampler's keys, keeps the rows the table
    /// doesn't have yet and remembers theirs, reports them, counts them against the cap,
    /// sanitizes them and writes the INSERT. Returns nothing when no row is left.
    fn build_statement(&self, batch: Vec<Vec<Vec<u8>>>) -> Result<Option<Statement>> {
        let Extraction {
            memory,
            report,
            outbox,
            ..
        } = self.context;
        // Reused for every composite key of the batch.
        let mut tuple: Vec<u8> = Vec::new();
        memory.remember_named(&self.keep, &batch, &mut tuple);
        let returned = batch.len() as u64;
        let mut rows = memory.keep_new(self.table, &self.keep, batch, &mut tuple);
        report.wrote(self.index, returned, rows.len() as u64);
        outbox
            .cap
            .count(rows.len() as u64, || memory.rows_by_table())?;
        // After dedupe and keys, which need the original values, and only for rows that are written.
        sanitize(&self.sanitize, &mut rows);
        if rows.is_empty() {
            return Ok(None);
        }
        Ok(Some(self.insert(&rows)))
    }

    /// Writes the INSERT of `rows`, which does what `--on-conflict` says with a row the table
    /// already has.
    fn insert(&self, rows: &[Vec<Vec<u8>>]) -> Statement {
        let context = self.context;
        let on_conflict = match context.options.on_conflict {
            Conflict::Fail => OnConflict::Fail,
            Conflict::Skip => OnConflict::Skip,
            Conflict::Update => OnConflict::Update {
                key: context
                    .primary_keys
                    .get(self.table)
                    .map_or(&[], Vec::as_slice),
            },
        };
        Statement {
            sql: sql::insert(
                context.source.dialect(),
                self.table,
                &self.names,
                rows,
                on_conflict,
            ),
            sampler: Some(self.index),
            rows: rows.len(),
        }
    }

    /// Hands `statement` to the writer. When its queue is full, the query waits for room, and
    /// says so while it does.
    async fn queue(&self, statement: Statement) -> Result<()> {
        let context = self.context;
        let message = match context.outbox.queue.try_send(Message::Statement(statement)) {
            Ok(()) => {
                context.report.writer_queue(&context.outbox.queue);
                return Ok(());
            }
            Err(TrySendError::Full(message)) => message,
            Err(TrySendError::Closed(_)) => return Err(OutputStopped.into()),
        };
        self.query.waits_for_writer(true);
        context.report.writer_queue(&context.outbox.queue);
        let blocked = Instant::now();
        let sent = context.outbox.queue.send(message).await;
        self.writer_wait.record(blocked.elapsed());
        self.query.waits_for_writer(false);
        sent.map_err(|_| OutputStopped)?;
        context.report.writer_queue(&context.outbox.queue);
        Ok(())
    }
}

impl RowSink for Batcher<'_> {
    async fn push(&mut self, row: Vec<Vec<u8>>) -> Result<()> {
        self.push_row(row).await
    }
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

/// Replaces the values `sanitize` covers in each of `rows`.
fn sanitize(sanitize: &Placed<'_>, rows: &mut [Vec<Vec<u8>>]) {
    if sanitize.is_empty() {
        return;
    }
    let mut scratch = Scratch::default();
    for row in rows {
        sanitize.apply(row, &mut scratch);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use tokio::sync::mpsc;

    use super::*;
    use crate::db::Side;
    use crate::db::source::Source;
    use crate::extract::Options;
    use crate::plan::Plan;
    use crate::progress::run_report::RunReport;
    use crate::sanitize::Sanitizer;

    const TWO_SAMPLERS: &str = "samplers:\n  - table: users\n    limit: 10\n  \
        - table: users\n    where: id > 0\n    limit: all\n";

    /// The statements that a run of `TWO_SAMPLERS` wrote when each sampler read id 1 and
    /// `second_status` came back changed, as a live table's row does between two queries.
    async fn inserts_of_a_row_that_changed(
        primary_key: Option<&[&str]>,
        second_status: &[u8],
    ) -> Result<String> {
        let plan = Plan::try_new(TWO_SAMPLERS.parse()?, None)?;
        let source = Source::open(Side::Source, "mysql://root@127.0.0.1:1/shop", 1)?;
        let (output, mut written) = mpsc::channel(8);
        let primary_keys: HashMap<String, Vec<String>> = primary_key
            .map(|columns| {
                let columns = columns.iter().map(|column| column.to_string()).collect();
                ("users".to_string(), columns)
            })
            .into_iter()
            .collect();
        let context = Extraction::new(
            plan,
            source,
            Options {
                on_conflict: Conflict::Fail,
                ..Options::default()
            },
            Sanitizer::default(),
            output,
            RunReport::new(None),
            primary_keys,
        );
        let names = vec!["id".to_string(), "status".to_string()];
        let kinds = [Kind::Number, Kind::Text];
        for (sampler, status) in [(0, &b"'idle'"[..]), (1, second_status)] {
            let sampler = SamplerId::new(sampler);
            let report = context.report.query_started(sampler, 0, 1);
            let wait = WriterWait::default();
            let mut batcher = Batcher::try_new(&context, sampler, &names, &kinds, &report, &wait)?;
            batcher
                .push_row(vec![b"1".to_vec(), status.to_vec()])
                .await?;
            batcher.finish().await?;
        }
        drop(context);
        let mut statements = String::new();
        while let Some(message) = written.recv().await {
            if let Message::Statement(statement) = message {
                statements.push_str(&String::from_utf8(statement.sql)?);
            }
        }
        Ok(statements)
    }

    #[tokio::test]
    async fn a_row_that_changed_between_two_queries_is_written_once_by_its_primary_key()
    -> Result<()> {
        let statements = inserts_of_a_row_that_changed(Some(&["id"]), b"'on_call'").await?;

        assert_eq!(statements.matches("(1, ").count(), 1, "{statements}");
        assert!(
            statements.contains("'idle'"),
            "the first read stays: {statements}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn without_a_primary_key_a_changed_row_still_counts_as_another_row() -> Result<()> {
        let statements = inserts_of_a_row_that_changed(None, b"'on_call'").await?;

        assert_eq!(statements.matches("(1, ").count(), 2, "{statements}");
        Ok(())
    }

    #[tokio::test]
    async fn an_unchanged_row_is_written_once_with_or_without_a_primary_key() -> Result<()> {
        for primary_key in [Some(&["id"][..]), None] {
            let statements = inserts_of_a_row_that_changed(primary_key, b"'idle'").await?;

            assert_eq!(statements.matches("(1, ").count(), 1, "{statements}");
        }
        Ok(())
    }
}
