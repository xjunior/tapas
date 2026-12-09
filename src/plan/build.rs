//! The plan's types, and how a config becomes a plan.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};

use super::cycles::components;
use super::references::{keeps_every_row, mark_redundant, pull_referenced_rows};
use super::sampler_id::{CycleId, SamplerId};
use crate::config::{Columns, Config, Sampler, Sanitize};
use crate::db::Dialect;
use crate::schema::ForeignKey;
use crate::since::Since;
use crate::sql;

/// Holds what the extraction needs to know about one table.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TablePlan {
    /// The table's samplers.
    pub samplers: Vec<SamplerId>,
    /// Tables whose rows this table's samplers filter on.
    pub parents: BTreeSet<String>,
    /// Tables that filter on this table's rows.
    pub children: BTreeSet<String>,
    /// Columns whose values children filter on, so they're kept while extracting.
    pub keep: BTreeSet<Columns>,
    /// Some sampler keeps every row.
    pub full: bool,
    /// The same row can come back twice: the table has several samplers, or is in a cycle.
    pub dedupe: bool,
    /// The table's cycle, when it depends on itself, directly or through others.
    pub cycle: Option<CycleId>,
    /// The most rows in one INSERT for this table, when a sampler of it says so. Without one,
    /// `--batch-rows` applies.
    pub batch_rows: Option<usize>,
}

/// What the planner decided about one sampler.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Notes {
    /// The planner added the sampler to fetch the parents that a `deps` or foreign key points
    /// at. Its `of` names the child, whose values are the ones to fetch.
    pub pulled_in: bool,
    /// Another sampler of the table already keeps every row, so this one adds nothing. It takes
    /// no rows, and only declares what its `deps` say.
    pub redundant: bool,
}

/// Holds every sampler, and what the extraction needs to know to run them in order.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// The configured samplers, followed by the ones `deps` pull in.
    pub samplers: Vec<Sampler>,
    /// What the planner decided about each sampler, by index into `samplers`.
    pub notes: Vec<Notes>,
    /// Every table some sampler extracts from, by name.
    pub tables: BTreeMap<String, TablePlan>,
    /// Tables in an order where each comes after its parents; tables in a cycle sit together.
    pub order: Vec<String>,
    /// Groups of tables that depend on each other. They're extracted together, in rounds.
    pub cycles: Vec<Vec<String>>,
    /// Each named sampler, by name.
    pub named: BTreeMap<String, SamplerId>,
    /// Columns whose values children read from a named sampler's own rows.
    pub named_keep: BTreeMap<String, BTreeSet<Columns>>,
    /// The source's foreign keys that the sample reaches and no `deps` entry declares. Each is a
    /// reference even when its parent keeps every row, so that it pulls nothing in.
    pub followed_keys: Vec<ForeignKey>,
    /// How far back samplers with a `limit.since` reach, when `--since` was given.
    pub since: Option<Since>,
    /// What to write in place of sensitive values.
    pub sanitize: Sanitize,
}

impl Plan {
    /// Plans the extraction of `config`'s samplers, limited by `since`. Fails when the samplers
    /// contradict each other or depend on tables nothing extracts.
    pub fn try_new(config: Config, since: Option<Since>) -> Result<Self> {
        Self::try_new_with_foreign_keys(config, since, &[])
    }

    /// Like [`Plan::try_new`], and the rows that the tables of the sample point at through
    /// `foreign_keys` come along too, as if each key were a `deps` entry. A declared `deps` entry
    /// adds to them, and fails if it says a key's columns point at another table.
    pub fn try_new_with_foreign_keys(
        config: Config,
        since: Option<Since>,
        foreign_keys: &[ForeignKey],
    ) -> Result<Self> {
        let Config {
            mut samplers,
            sanitize,
            foreign_keys: _,
        } = config;
        let configured = samplers.len();
        let followed_keys = pull_referenced_rows(&mut samplers, since, foreign_keys)?;
        let mut notes: Vec<Notes> = (0..samplers.len())
            .map(|index| Notes {
                pulled_in: index >= configured,
                redundant: false,
            })
            .collect();
        mark_redundant(&samplers, &mut notes, since);

        let mut tables = plan_tables(&samplers, &notes, since)?;
        let named = name_samplers(&samplers, &tables)?;
        let named_keep = link_parents(&samplers, &notes, &named, &mut tables)?;
        check_sanitized_tables(&sanitize, &tables)?;
        let (order, cycles) = components(&tables);
        mark_cycles(&mut tables, &cycles);
        mark_dedupe(&mut tables);

        let plan = Self {
            samplers,
            notes,
            tables,
            order,
            cycles,
            named,
            named_keep,
            followed_keys,
            since,
            sanitize,
        };
        plan.check_row_caps()?;
        Ok(plan)
    }

    /// Returns sampler `id`.
    ///
    /// # Panics
    ///
    /// Panics if `id` isn't a sampler of this plan.
    #[must_use]
    pub fn sampler(&self, id: SamplerId) -> &Sampler {
        &self.samplers[id.index()]
    }

    /// Returns the tables of cycle `id`.
    ///
    /// # Panics
    ///
    /// Panics if `id` isn't a cycle of this plan.
    #[must_use]
    pub fn cycle(&self, id: CycleId) -> &[String] {
        &self.cycles[id.index()]
    }

    /// Returns whether sampler `index` runs: the config asks it to take rows, and the plan didn't
    /// find it redundant. One that doesn't only declares `deps`.
    ///
    /// # Panics
    ///
    /// Panics if `index` isn't a sampler of this plan.
    #[must_use]
    pub fn takes_rows(&self, index: SamplerId) -> bool {
        !self.notes[index.index()].redundant && self.sampler(index).takes_rows()
    }

    /// Returns the `--since` condition on sampler `index`'s `limit.since`, if it has one.
    ///
    /// # Panics
    ///
    /// Panics if `index` isn't a sampler of this plan.
    #[must_use]
    pub fn time_filter(&self, index: SamplerId, dialect: Dialect) -> Option<String> {
        sql::since_condition(dialect, self.since?, self.sampler(index).since_columns())
    }

    /// Fails unless `--since` was given or no sampler has a `limit.since`. Samplers with a
    /// `since` only run once `--since` says how far back to go, so a forgotten flag can't quietly
    /// copy whole tables.
    pub fn check_since(&self) -> Result<()> {
        if self.since.is_some() {
            return Ok(());
        }
        let timed: Vec<&str> = self
            .samplers
            .iter()
            .filter(|sampler| !sampler.since_columns().is_empty())
            .map(|sampler| sampler.origin.as_str())
            .collect();
        if let Some(first) = timed.first() {
            bail!(
                "{} sampler(s) have a limit with since, starting with {first}. Pass --since, such as \
                 --since '2 weeks', or --since ever to keep every row",
                timed.len()
            );
        }
        Ok(())
    }

    /// Fails when a sampler with a row cap runs in rounds, since the cap can't hold across them.
    fn check_row_caps(&self) -> Result<()> {
        for (index, sampler) in self.samplers.iter().enumerate() {
            let index = SamplerId::new(index);
            if let Some(cycle) = self.tables[&sampler.table].cycle
                && sampler.row_cap().is_some()
                && self.loops(index)
            {
                bail!(
                    "{}: a row limit can't be used on a sampler that depends on its own cycle ({}), \
                     because it runs in rounds",
                    sampler.origin,
                    self.cycle(cycle).join(", ")
                );
            }
        }
        Ok(())
    }
}

/// Returns a plan for each table the samplers name, with the samplers that run, the batch size
/// and whether a sampler keeps every row. Fails when two samplers of a table set different batch
/// sizes.
fn plan_tables(
    samplers: &[Sampler],
    notes: &[Notes],
    since: Option<Since>,
) -> Result<BTreeMap<String, TablePlan>> {
    let mut tables: BTreeMap<String, TablePlan> = BTreeMap::new();
    for (index, sampler) in samplers.iter().enumerate() {
        let table = tables.entry(sampler.table.clone()).or_default();
        // A sampler that takes no rows only declares `deps`, so it never runs.
        if !notes[index].redundant && sampler.takes_rows() {
            table.samplers.push(SamplerId::new(index));
        }
        if let Some(rows) = sampler.batch_rows {
            let conflicting = samplers[..index].iter().find(|other| {
                other.table == sampler.table
                    && other.batch_rows != Some(rows)
                    && other.batch_rows.is_some()
            });
            if let Some(other) = conflicting {
                bail!(
                    "{}: batch_rows is {rows}, but {} says {}",
                    sampler.origin,
                    other.origin,
                    other.batch_rows.expect("found by its batch_rows")
                );
            }
            table.batch_rows = Some(rows);
        }
        table.full |= keeps_every_row(sampler, since);
    }
    Ok(tables)
}

/// Returns each named sampler, by name. Fails when a name is also a table, or names
/// two samplers.
fn name_samplers(
    samplers: &[Sampler],
    tables: &BTreeMap<String, TablePlan>,
) -> Result<BTreeMap<String, SamplerId>> {
    let mut named: BTreeMap<String, SamplerId> = BTreeMap::new();
    for (index, sampler) in samplers.iter().enumerate() {
        let Some(name) = &sampler.name else { continue };
        if tables.contains_key(name) {
            bail!("{}: name `{name}` is also a table", sampler.origin);
        }
        if let Some(&other) = named.get(name) {
            bail!(
                "{}: name `{name}` is already used by {}",
                sampler.origin,
                samplers[other.index()].origin
            );
        }
        named.insert(name.clone(), SamplerId::new(index));
    }
    Ok(named)
}

/// Links each table to the parents its running samplers' `of` reads, and keeps the parents'
/// columns. Returns the columns children read from each named sampler's own rows. Fails when an
/// `of` names a table no sampler extracts.
fn link_parents(
    samplers: &[Sampler],
    notes: &[Notes],
    named: &BTreeMap<String, SamplerId>,
    tables: &mut BTreeMap<String, TablePlan>,
) -> Result<BTreeMap<String, BTreeSet<Columns>>> {
    let mut named_keep: BTreeMap<String, BTreeSet<Columns>> = BTreeMap::new();
    // A sampler that never runs reads no parent's values, so it leaves no `of` edge.
    let running = samplers
        .iter()
        .zip(notes)
        .filter(|(_, notes)| !notes.redundant);
    for (sampler, _) in running {
        for (columns, parent) in &sampler.of {
            // A dep names a table, or a named sampler of one.
            let parent_table = match named.get(&parent.table) {
                Some(&index) => {
                    named_keep
                        .entry(parent.table.clone())
                        .or_default()
                        .insert(parent.columns.clone());
                    samplers[index.index()].table.clone()
                }
                None => {
                    let Some(parent_plan) = tables.get_mut(&parent.table) else {
                        bail!(
                            "{}: {}.{columns} depends on {parent}, but no sampler extracts {}",
                            sampler.origin,
                            sampler.table,
                            parent.table
                        );
                    };
                    parent_plan.keep.insert(parent.columns.clone());
                    parent.table.clone()
                }
            };
            tables
                .get_mut(&parent_table)
                .expect("every sampler's table, named or not, has a plan")
                .children
                .insert(sampler.table.clone());
            tables
                .get_mut(&sampler.table)
                .expect("every sampler's table has a plan")
                .parents
                .insert(parent_table);
        }
    }
    Ok(named_keep)
}

/// Fails when `sanitize.tables` has rules for a table no sampler extracts.
fn check_sanitized_tables(sanitize: &Sanitize, tables: &BTreeMap<String, TablePlan>) -> Result<()> {
    for (table, rules) in &sanitize.tables {
        if !tables.contains_key(table)
            && let Some(rule) = rules.first()
        {
            bail!(
                "{}: sanitize.tables.{table} names a table no sampler extracts",
                rule.file
            );
        }
    }
    Ok(())
}

/// Marks each table of `cycles` with the index of its cycle.
fn mark_cycles(tables: &mut BTreeMap<String, TablePlan>, cycles: &[Vec<String>]) {
    for (index, cycle) in cycles.iter().enumerate() {
        for name in cycle {
            tables
                .get_mut(name)
                .expect("components only returns planned tables")
                .cycle = Some(CycleId::new(index));
        }
    }
}

/// Marks the tables that can meet the same row twice: those with several samplers, or in a cycle.
fn mark_dedupe(tables: &mut BTreeMap<String, TablePlan>) {
    for table in tables.values_mut() {
        table.dedupe = table.samplers.len() > 1 || table.cycle.is_some();
    }
}
