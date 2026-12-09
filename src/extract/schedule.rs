//! Starts each sampler and cycle once the tables it depends on are done, and runs a sampler's
//! queries.

use std::collections::{HashMap, HashSet};
use std::mem;
use std::sync::Arc;

use anyhow::{Context, Result};
use tokio::sync::mpsc::error::TrySendError;
use tokio::task::JoinSet;

use super::query::{Chunk, run_query};
use super::{Extraction, log};
use crate::config::Sampler;
use crate::output::{Checkpoint, Message, OutputStopped};
use crate::plan::{CycleId, SamplerId};
use crate::sql::{self, Allowed, Dep};

/// Starts `task` on a task of its own in `running`, with its own handle on the run's state.
pub(super) fn spawn<T, Task>(
    running: &mut JoinSet<Result<T>>,
    context: &Arc<Extraction>,
    task: impl FnOnce(Arc<Extraction>) -> Task,
) where
    T: Send + 'static,
    Task: Future<Output = Result<T>> + Send + 'static,
{
    running.spawn(task(Arc::clone(context)));
}

/// Waits for the next task of `running` to finish, and returns what it did, or nothing once
/// every task has finished. Fails if that task failed, or panicked, which `panicked` says.
pub(super) async fn join_next<T: 'static>(
    running: &mut JoinSet<Result<T>>,
    panicked: &'static str,
) -> Result<Option<T>> {
    match running.join_next().await {
        Some(finished) => Ok(Some(finished.context(panicked)??)),
        None => Ok(None),
    }
}

/// Waits for every task of `running` to finish, ignoring what each returns. Fails on the first that fails or panics, which
/// `panicked` says.
async fn join_all<T: 'static>(
    mut running: JoinSet<Result<T>>,
    panicked: &'static str,
) -> Result<()> {
    while join_next(&mut running, panicked).await?.is_some() {}
    Ok(())
}

/// Sends a checkpoint for the `finished` tables to the writer. When its queue is full, a task in
/// `running` waits for room in its place, so a slow writer doesn't stop waiting tables from
/// starting. The task keeps the checkpoint's turn in the queue, and `extract` waits for it before
/// it returns.
pub(super) fn send_checkpoint(
    context: &Arc<Extraction>,
    running: &mut JoinSet<Result<Job>>,
    finished: Vec<String>,
) -> Result<()> {
    match context
        .outbox
        .queue
        .try_send(Message::Checkpoint(Checkpoint::Tables(finished)))
    {
        Ok(()) => {
            context.report_queue();
            Ok(())
        }
        Err(TrySendError::Full(checkpoint)) => {
            if let Some(board) = &context.board {
                board.activity().commit_waiting();
            }
            spawn(running, context, |context| async move {
                let sent = context.outbox.queue.send(checkpoint).await;
                if let Some(board) = &context.board {
                    board.activity().commit_queued();
                }
                sent.map_err(|_| OutputStopped)?;
                Ok(Job::Checkpoint)
            });
            Ok(())
        }
        Err(TrySendError::Closed(_)) => Err(OutputStopped.into()),
    }
}

/// What a finished task did: extracted one sampler or a whole cycle of tables, or sent a
/// checkpoint that had to wait for room in the writer's queue.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Job {
    /// One sampler.
    Sampler(SamplerId),
    /// Every table of a cycle.
    Cycle(CycleId),
    /// A checkpoint that waited for the writer.
    Checkpoint,
}

/// Which samplers and cycles have a task, by index into `Plan::samplers` and `Plan::cycles`.
#[derive(Debug, Clone)]
pub(super) struct Started {
    pub(super) samplers: Vec<bool>,
    pub(super) cycles: Vec<bool>,
}

pub(super) fn start_ready(
    context: &Arc<Extraction>,
    done: &HashSet<&str>,
    started: &mut Started,
    running: &mut JoinSet<Result<Job>>,
) {
    let plan = &context.plan;

    for (index, sampler) in plan.samplers.iter().enumerate() {
        let index = SamplerId::new(index);
        if started.samplers[index.index()]
            || !plan.takes_rows(index)
            || plan.tables[&sampler.table].cycle.is_some()
            || !sampler
                .of
                .values()
                .all(|parent| done.contains(plan.parent_table(parent)))
        {
            continue;
        }
        started.samplers[index.index()] = true;
        spawn(running, context, move |context| async move {
            let deps = current_deps(&context, index, None);
            run_sampler(&context, index, deps)
                .await
                .with_context(|| context.plan.sampler(index).origin.clone())?;
            Ok(Job::Sampler(index))
        });
    }

    for (cycle, members) in plan.cycles.iter().enumerate() {
        let cycle = CycleId::new(cycle);
        let ready = members.iter().all(|table| {
            plan.tables[table]
                .parents
                .iter()
                .all(|parent| members.contains(parent) || done.contains(parent.as_str()))
        });
        if started.cycles[cycle.index()] || !ready {
            continue;
        }
        started.cycles[cycle.index()] = true;
        spawn(running, context, move |context| async move {
            let _running = context
                .progress
                .start_unit(format!("cycle {}", context.plan.cycle(cycle).join(", ")));
            run_cycle(&context, cycle)
                .await
                .with_context(|| format!("cycle {}", context.plan.cycle(cycle).join(", ")))?;
            Ok(Job::Cycle(cycle))
        });
    }
}

/// Extracts a group of tables that depend on each other. Samplers with no dep inside the cycle
/// run once; the rest run in rounds, each round using only the values found since the last one,
/// until a round writes no new rows.
async fn run_cycle(context: &Arc<Extraction>, cycle: CycleId) -> Result<()> {
    let plan = &context.plan;
    let members = plan.cycle(cycle);
    let samplers: Vec<SamplerId> = members
        .iter()
        .flat_map(|table| plan.tables[table].samplers.iter().copied())
        .collect();
    let (looping, seeds): (Vec<SamplerId>, Vec<SamplerId>) =
        samplers.into_iter().partition(|&index| plan.loops(index));

    let mut running = JoinSet::new();
    for index in seeds {
        spawn(&mut running, context, move |context| async move {
            let deps = current_deps(&context, index, None);
            run_sampler(&context, index, deps)
                .await
                .with_context(|| context.plan.sampler(index).origin.clone())
        });
    }
    join_all(running, "sampler task panicked").await?;

    // Per looping sampler: how many values of its cycle dep it has already used.
    let mut cursors: HashMap<SamplerId, usize> = HashMap::new();
    let mut round: u32 = 0;
    loop {
        round += 1;
        let before = cycle_rows(context, members);
        if let Some(board) = &context.board {
            for &index in &looping {
                board.round(index, round);
            }
        }

        let mut running = JoinSet::new();
        for &index in &looping {
            let deps = current_deps(context, index, Some(&mut cursors));
            spawn(&mut running, context, move |context| async move {
                run_sampler(&context, index, deps)
                    .await
                    .with_context(|| context.plan.sampler(index).origin.clone())
            });
        }
        join_all(running, "sampler task panicked").await?;

        let added = cycle_rows(context, members) - before;
        log(
            context,
            &format!(
                "cycle {}: round {round} added {added} rows",
                members.join(", ")
            ),
        );
        if added == 0 {
            if let Some(board) = &context.board {
                for table in members {
                    for &index in &plan.tables[table].samplers {
                        board.finish(index);
                    }
                }
            }
            return Ok(());
        }
    }
}

#[must_use]
fn cycle_rows(context: &Extraction, members: &[String]) -> u64 {
    members.iter().map(|table| context.memory.rows(table)).sum()
}

/// Returns the values each dep of sampler `index` allows right now. With `cursors`, a sampler
/// with a single dep inside its cycle only gets the values found since its previous round; one
/// with several gets them all, since a new row can come from any combination.
#[must_use]
fn current_deps(
    context: &Extraction,
    index: SamplerId,
    cursors: Option<&mut HashMap<SamplerId, usize>>,
) -> Vec<Dep> {
    let plan = &context.plan;
    let sampler = plan.sampler(index);
    let cycle_deps = plan.cycle_deps(index);
    let mut cursors = cursors;

    sampler
        .of
        .iter()
        .map(|(columns, parent)| {
            let columns = columns.clone();
            if plan.allows_any(index, parent) {
                return Dep {
                    columns,
                    allowed: Allowed::AnyValue,
                };
            }
            let cursor = match cursors.as_deref_mut() {
                Some(cursors) if cycle_deps == [&columns] => {
                    Some(cursors.entry(index).or_insert(0))
                }
                _ => None,
            };
            Dep {
                columns,
                allowed: Allowed::Values(context.memory.values(parent, cursor)),
            }
        })
        .collect()
}

/// Drops from `deps` the values an earlier query already asked the sampler's table for. That
/// holds only for a sampler that is nothing but `SELECT ... WHERE column IN (values)`: with a
/// `where`, `limit` or name, an earlier query that asked the same value may have returned
/// other rows, or none the sampler would have kept.
fn skip_requested(context: &Extraction, sampler: &Sampler, deps: &mut [Dep]) {
    let plain = sampler.of.len() == 1
        && sampler.filter.is_none()
        && sampler.order_by.is_none()
        && sampler.limit.is_none()
        && sampler.name.is_none();
    if !plain {
        return;
    }
    if let [
        Dep {
            columns,
            allowed: Allowed::Values(values),
        },
    ] = deps
    {
        let asked = mem::take(values);
        *values = context.memory.unasked(&sampler.table, columns, asked);
    }
}

/// Runs sampler `index` with the values its deps allow, and counts it as done unless it is in a
/// cycle, which runs it again each round and says when it is done.
async fn run_sampler(context: &Arc<Extraction>, index: SamplerId, deps: Vec<Dep>) -> Result<()> {
    run_queries(context, index, deps).await?;
    if let Some(board) = &context.board {
        let table = &context.plan.sampler(index).table;
        if context.plan.tables[table].cycle.is_none() {
            board.finish(index);
        }
    }
    Ok(())
}

async fn run_queries(
    context: &Arc<Extraction>,
    index: SamplerId,
    mut deps: Vec<Dep>,
) -> Result<()> {
    let sampler = context.plan.sampler(index);
    skip_requested(context, sampler, &mut deps);
    let dialect = context.source.dialect();
    let time_filter = context.plan.time_filter(index, dialect);
    let queries = sql::sampler_queries(
        dialect,
        sampler,
        time_filter.as_deref(),
        &deps,
        context.options.chunk_size,
    );
    // The queries hold the values now. Keeping this copy through the run would hold them twice.
    drop(deps);
    if let Some(board) = &context.board {
        board.start(index, queries.len(), sampler.row_cap());
    }
    if queries.is_empty() {
        return Ok(());
    }
    let total = queries.len();
    let _running = context.progress.start_unit(sampler.origin.clone());
    log(
        context,
        &format!("{}: running {total} queries", sampler.origin),
    );

    if let Some(limit) = sampler.row_cap() {
        // Chunks run one after another so the limit holds across all of them.
        let mut remaining = limit;
        for (chunk, query) in queries.into_iter().enumerate() {
            if remaining == 0 {
                break;
            }
            remaining -= run_query(
                context,
                index,
                Chunk {
                    number: chunk,
                    of: total,
                },
                query,
                Some(remaining),
            )
            .await?
            .min(remaining);
        }
    } else {
        let mut running = JoinSet::new();
        for (chunk, query) in queries.into_iter().enumerate() {
            let chunk = Chunk {
                number: chunk,
                of: total,
            };
            spawn(&mut running, context, move |context| async move {
                run_query(&context, index, chunk, query, None).await
            });
        }
        join_all(running, "query task panicked").await?;
    }
    Ok(())
}
