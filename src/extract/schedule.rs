//! Starts each sampler and cycle once the tables it depends on are done, and runs a sampler's
//! queries.

use std::collections::{HashMap, HashSet};
use std::mem;
use std::sync::Arc;

use anyhow::{Context, Result};
use tokio::sync::mpsc::error::TrySendError;
use tokio::task::{self, JoinSet};

use super::Extraction;
use super::query::{Chunk, run_query};
use crate::config::Sampler;
use crate::output::{Checkpoint, Message, OutputStopped};
use crate::plan::{CycleId, Plan, SamplerId};
use crate::sql::{self, Allowed, Dep};

/// Tasks that each run one job, with the job each runs by its task's id, so a task that panics
/// can say which sampler or cycle it ran.
pub(super) struct Tasks<T> {
    running: JoinSet<Result<T>>,
    jobs: HashMap<task::Id, Job>,
}

impl<T> Default for Tasks<T> {
    fn default() -> Self {
        Self {
            running: JoinSet::new(),
            jobs: HashMap::new(),
        }
    }
}

impl<T: Send + 'static> Tasks<T> {
    /// Starts `task`, which runs `job`, on a task of its own, with its own handle on the run's
    /// state.
    pub(super) fn spawn<Task>(
        &mut self,
        job: Job,
        context: &Arc<Extraction>,
        task: impl FnOnce(Arc<Extraction>) -> Task,
    ) where
        Task: Future<Output = Result<T>> + Send + 'static,
    {
        self.start(job, task(Arc::clone(context)));
    }

    /// Starts `task`, which runs `job`, on a task of its own.
    fn start(&mut self, job: Job, task: impl Future<Output = Result<T>> + Send + 'static) {
        let id = self.running.spawn(task).id();
        self.jobs.insert(id, job);
    }

    /// Waits for the next task to finish, and returns what it did, or nothing once every task
    /// has finished. Fails if that task failed, or panicked, naming its job from `plan`.
    pub(super) async fn join_next(&mut self, plan: &Plan) -> Result<Option<T>> {
        let Some(finished) = self.running.join_next_with_id().await else {
            return Ok(None);
        };
        let (id, done) = match finished {
            Ok(finished) => finished,
            Err(error) => {
                let job = self
                    .jobs
                    .remove(&error.id())
                    .expect("every task's job is kept until it finishes");
                let how = if error.is_panic() {
                    "panicked"
                } else {
                    "was cancelled"
                };
                let name = job.name(plan);
                return Err(anyhow::Error::new(error).context(format!("the task of {name} {how}")));
            }
        };
        self.jobs.remove(&id);
        done.map(Some)
    }

    /// Waits for every task to finish, ignoring what each returns. Fails on the first that fails
    /// or panics, naming its job from `plan`.
    async fn join_all(mut self, plan: &Plan) -> Result<()> {
        while self.join_next(plan).await?.is_some() {}
        Ok(())
    }
}

/// Sends a checkpoint for the `finished` tables to the writer. When its queue is full, a task in
/// `running` waits for room in its place, so a slow writer doesn't stop waiting tables from
/// starting. The task keeps the checkpoint's turn in the queue, and `extract` waits for it before
/// it returns.
pub(super) fn send_checkpoint(
    context: &Arc<Extraction>,
    running: &mut Tasks<Job>,
    finished: Vec<String>,
) -> Result<()> {
    match context
        .outbox
        .queue
        .try_send(Message::Checkpoint(Checkpoint::Tables(finished)))
    {
        Ok(()) => {
            context.report.writer_queue(&context.outbox.queue);
            Ok(())
        }
        Err(TrySendError::Full(checkpoint)) => {
            context.report.commit_waiting();
            running.spawn(Job::Checkpoint, context, |context| async move {
                let sent = context.outbox.queue.send(checkpoint).await;
                context.report.commit_queued();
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

impl Job {
    /// The job as an error names it, from `plan`: the sampler's origin, or the cycle's tables.
    fn name(self, plan: &Plan) -> String {
        match self {
            Job::Sampler(index) => plan.sampler(index).origin.clone(),
            Job::Cycle(cycle) => format!("cycle {}", plan.cycle(cycle).join(", ")),
            Job::Checkpoint => "a checkpoint that waited for the writer".to_owned(),
        }
    }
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
    running: &mut Tasks<Job>,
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
        running.spawn(Job::Sampler(index), context, move |context| async move {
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
        running.spawn(Job::Cycle(cycle), context, move |context| async move {
            let _running = context
                .report
                .unit_started(format!("cycle {}", context.plan.cycle(cycle).join(", ")));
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

    let mut running = Tasks::default();
    for index in seeds {
        running.spawn(Job::Sampler(index), context, move |context| async move {
            let deps = current_deps(&context, index, None);
            run_sampler(&context, index, deps)
                .await
                .with_context(|| context.plan.sampler(index).origin.clone())
        });
    }
    running.join_all(plan).await?;

    // Per looping sampler: how many values of its cycle dep it has already used.
    let mut cursors: HashMap<SamplerId, usize> = HashMap::new();
    let mut round: u32 = 0;
    loop {
        round += 1;
        let before = cycle_rows(context, members);
        context.report.round(&looping, round);

        let mut running = Tasks::default();
        for &index in &looping {
            let deps = current_deps(context, index, Some(&mut cursors));
            running.spawn(Job::Sampler(index), context, move |context| async move {
                run_sampler(&context, index, deps)
                    .await
                    .with_context(|| context.plan.sampler(index).origin.clone())
            });
        }
        running.join_all(plan).await?;

        let added = cycle_rows(context, members) - before;
        context.report.log(&format!(
            "cycle {}: round {round} added {added} rows",
            members.join(", ")
        ));
        if added == 0 {
            for table in members {
                for &index in &plan.tables[table].samplers {
                    context.report.sampler_finished(index);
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
    let table = &context.plan.sampler(index).table;
    if context.plan.tables[table].cycle.is_none() {
        context.report.sampler_finished(index);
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
    context
        .report
        .sampler_started(index, queries.len(), sampler.row_cap());
    if queries.is_empty() {
        return Ok(());
    }
    let total = queries.len();
    let _running = context.report.unit_started(sampler.origin.clone());
    context
        .report
        .log(&format!("{}: running {total} queries", sampler.origin));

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
        // Each query's task names its sampler when it panics.
        let mut running = Tasks::default();
        for (chunk, query) in queries.into_iter().enumerate() {
            let chunk = Chunk {
                number: chunk,
                of: total,
            };
            running.spawn(Job::Sampler(index), context, move |context| async move {
                run_query(&context, index, chunk, query, None).await
            });
        }
        running.join_all(&context.plan).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Config;

    #[tokio::test]
    async fn a_task_that_panics_names_its_sampler_or_cycle() {
        let config: Config = "samplers:\n  - table: users\n    limit: all\n"
            .parse()
            .expect("the config parses");
        let plan = Plan::try_new(config, None).expect("the plan builds");
        let sampler = SamplerId::new(0);
        let mut tasks: Tasks<Job> = Tasks::default();
        tasks.start(Job::Sampler(sampler), async { panic!("boom") });
        let error = tasks.join_next(&plan).await.expect_err("the task panicked");
        let message = format!("{error:#}");
        assert!(
            message.starts_with(&format!(
                "the task of {} panicked",
                plan.sampler(sampler).origin
            )),
            "names the sampler whose task panicked: {message}"
        );
        assert!(
            message.contains("boom"),
            "keeps the panic's message: {message}"
        );

        let cycle = CycleId::new(0);
        assert_eq!(
            Job::Cycle(cycle).name(&cyclic()),
            "cycle a, b",
            "a cycle is named by its tables"
        );
    }

    /// A plan whose one cycle is tables `a` and `b`.
    fn cyclic() -> Plan {
        let config: Config = CYCLE.parse().expect("the config parses");
        Plan::try_new(config, None).expect("the plan builds")
    }

    const CYCLE: &str = "
samplers:
  - table: a
    limit: 10
  - table: b
    of: { a_id: a.id }
  - table: a
    of: { b_id: b.id }
";
}
