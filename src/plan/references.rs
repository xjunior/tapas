//! Which references the plan follows: the samplers `deps` and foreign keys pull in, the ones
//! that add nothing, and the columns references read.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};

use super::build::{Notes, Plan};
use super::sampler_id::SamplerId;
use crate::config::{ColumnRef, Columns, Sampler};
use crate::sanitize::{ReferenceEnd, followed_by};
use crate::schema::ForeignKey;
use crate::since::Since;

impl Plan {
    /// Returns the table a dep reads from: the one it names, or the named sampler's table.
    #[must_use]
    pub fn parent_table<'a>(&'a self, parent: &'a ColumnRef) -> &'a str {
        match self.named.get(&parent.table) {
            Some(&index) => &self.sampler(index).table,
            None => &parent.table,
        }
    }

    /// Returns whether a dep of sampler `index` may hold any non-NULL value, because the rows it
    /// reads from include every row of the parent. A sampler that pulls in parents never may: it
    /// reads the child's values, and a full child points at only some of its parent's rows.
    ///
    /// # Panics
    ///
    /// Panics if `index` isn't a sampler of this plan, or `parent` names neither a table nor a
    /// named sampler of it.
    #[must_use]
    pub fn allows_any(&self, index: SamplerId, parent: &ColumnRef) -> bool {
        if self.notes[index.index()].pulled_in {
            return false;
        }
        match self.named.get(&parent.table) {
            Some(&index) => keeps_every_row(self.sampler(index), self.since),
            None => self.tables[&parent.table].full,
        }
    }

    /// Returns the columns of `table` that references follow, from either side: the columns
    /// children follow, the table's own `of` and `deps` columns, and both ends of the foreign keys
    /// the plan follows. Sanitizing one would break a reference.
    #[must_use]
    pub fn references(&self, table: &str) -> BTreeSet<&str> {
        let Some((table, plan)) = self.tables.get_key_value(table) else {
            return BTreeSet::new();
        };
        let end = |columns| ReferenceEnd { table, columns };
        let kept = plan.keep.iter().map(end);
        let running = plan.samplers.iter().map(|&index| self.sampler(index));
        let own = running.flat_map(|sampler| {
            let named = sampler
                .name
                .as_ref()
                .and_then(|name| self.named_keep.get(name));
            sampler
                .of
                .keys()
                .chain(named.into_iter().flatten())
                .map(end)
        });
        // `deps` belong to the table, even on a sampler that takes no rows and so never runs.
        let deps = self
            .samplers
            .iter()
            .filter(|sampler| &sampler.table == table)
            .flat_map(|sampler| sampler.deps.keys().map(end));
        // A dep on a table that takes every row pulls nothing in, so it isn't in `keep`.
        let parents = self
            .samplers
            .iter()
            .flat_map(|sampler| sampler.deps.values())
            .filter(|parent| &parent.table == table)
            .map(|parent| end(&parent.columns));
        // Nor does a foreign key to such a table, so neither of its ends is above.
        let keys = self
            .followed_keys
            .iter()
            .flat_map(ReferenceEnd::of_foreign_key)
            .filter(|end| end.table == table);
        let ends = kept.chain(own).chain(deps).chain(parents).chain(keys);
        followed_by(ends).remove(table.as_str()).unwrap_or_default()
    }
}

/// A reference that gets a sampler: the rows of `table` point at `parent` through `columns`.
struct Reference {
    table: String,
    columns: Columns,
    parent: ColumnRef,
    /// What brought the reference in, for the pulled sampler's origin.
    source: String,
}

/// Turns `deps`, and the source's `foreign_keys`, into samplers. A dep says this table's rows
/// point at the parent's rows, so the parent gets a sampler for exactly the rows they point at:
/// `of: { parent_column: table.column }`. Deps belong to the table, so the pulled rows include
/// those pointed at by rows other samplers (pulls included) brought in. A parent that keeps every
/// row needs no pull.
///
/// A foreign key counts when its table is one the sample reaches, whether a sampler names it or a
/// reference leads to it. It adds to the declared deps: one that says the same needs no second
/// pull, and one that says the columns point at another table is an error.
///
/// Returns the foreign keys that count and that no dep declares, whether or not they pull
/// anything in.
pub(super) fn pull_referenced_rows(
    samplers: &mut Vec<Sampler>,
    since: Option<Since>,
    foreign_keys: &[ForeignKey],
) -> Result<Vec<ForeignKey>> {
    let full: BTreeSet<&str> = samplers
        .iter()
        .filter(|sampler| keeps_every_row(sampler, since))
        .map(|sampler| sampler.table.as_str())
        .collect();
    let edges = declared_edges(samplers)?;
    let keys = reached_foreign_keys(samplers, &edges, foreign_keys)?;

    let declared = edges
        .into_iter()
        .map(|((table, columns), Declared { parent, .. })| Reference {
            source: format!("{table}.{columns}"),
            table,
            columns,
            parent,
        });
    let from_keys = keys.iter().map(|key| Reference {
        table: key.table.clone(),
        columns: key.columns.clone(),
        parent: key.parent.clone(),
        source: format!("foreign key {}", key.name),
    });
    let pulls: Vec<Sampler> = declared
        .chain(from_keys)
        .filter(|reference| !full.contains(reference.parent.table.as_str()))
        .map(pulled_sampler)
        .collect();
    samplers.extend(pulls);
    Ok(keys.into_iter().cloned().collect())
}

/// A `deps` entry: the parent its columns point at, and a sampler that declares it.
struct Declared<'a> {
    parent: ColumnRef,
    origin: &'a str,
}

/// Returns each `deps` entry once, by child table and columns, with its parent and the origin of
/// a sampler that declares it. Fails when a dep names a sampler, or two say the same columns
/// point at different parents.
fn declared_edges(samplers: &[Sampler]) -> Result<BTreeMap<(String, Columns), Declared<'_>>> {
    let names: BTreeSet<&str> = samplers
        .iter()
        .filter_map(|sampler| sampler.name.as_deref())
        .collect();
    let mut edges: BTreeMap<(String, Columns), Declared<'_>> = BTreeMap::new();
    for sampler in samplers {
        for (columns, parent) in &sampler.deps {
            if names.contains(parent.table.as_str()) {
                bail!(
                    "{}: deps point at tables, but `{}` is a sampler name. Use `of` to follow a \
                     named sampler's rows",
                    sampler.origin,
                    parent.table
                );
            }
            let key = (sampler.table.clone(), columns.clone());
            if let Some(Declared {
                parent: other,
                origin,
            }) = edges.get(&key)
                && other != parent
            {
                bail!(
                    "{}: {}.{columns} points at {parent}, but {origin} says it points at {other}",
                    sampler.origin,
                    sampler.table
                );
            }
            edges.insert(
                key,
                Declared {
                    parent: parent.clone(),
                    origin: &sampler.origin,
                },
            );
        }
    }
    Ok(edges)
}

/// Returns the `foreign_keys` whose table the sample reaches, through a sampler, a dep or another
/// such key, that no dep in `edges` declares already. Keys that say the same come back once.
/// Fails when a dep says a key's columns point at another table.
fn reached_foreign_keys<'keys>(
    samplers: &[Sampler],
    edges: &BTreeMap<(String, Columns), Declared<'_>>,
    foreign_keys: &'keys [ForeignKey],
) -> Result<Vec<&'keys ForeignKey>> {
    let mut reached: BTreeSet<String> = samplers
        .iter()
        .map(|sampler| sampler.table.clone())
        .chain(edges.values().map(|declared| declared.parent.table.clone()))
        .collect();
    let mut to_visit: Vec<String> = reached.iter().cloned().collect();
    let mut keys_of: BTreeMap<&str, Vec<&ForeignKey>> = BTreeMap::new();
    for key in foreign_keys {
        keys_of.entry(key.table.as_str()).or_default().push(key);
    }
    let mut keys: Vec<&ForeignKey> = Vec::new();
    while let Some(table) = to_visit.pop() {
        for key in keys_of.get(table.as_str()).into_iter().flatten() {
            match edges.get(&(key.table.clone(), key.columns.clone())) {
                Some(Declared {
                    parent: declared,
                    origin,
                }) if *declared != key.parent => bail!(
                    "{origin}: {}.{} points at {declared}, but foreign key {} says it points at {}",
                    key.table,
                    key.columns,
                    key.name,
                    key.parent
                ),
                Some(_) => {}
                None => {
                    let seen = keys.iter().any(|other| {
                        other.table == key.table
                            && other.columns == key.columns
                            && other.parent == key.parent
                    });
                    if !seen {
                        keys.push(key);
                    }
                }
            }
            if reached.insert(key.parent.table.clone()) {
                to_visit.push(key.parent.table.clone());
            }
        }
    }
    Ok(keys)
}

/// Returns the sampler that fetches the parent rows `reference` points at: its `of` names the
/// child, whose values are the ones to fetch.
fn pulled_sampler(reference: Reference) -> Sampler {
    Sampler {
        origin: format!("pulled in by {}", reference.source),
        table: reference.parent.table,
        of: BTreeMap::from([(
            reference.parent.columns,
            ColumnRef {
                table: reference.table,
                columns: reference.columns,
            },
        )]),
        ..Sampler::default()
    }
}

/// Marks in `notes` the samplers that add nothing, since another sampler of their table keeps
/// every row, so they never run. A named sampler stays, because `of` children follow its own
/// rows.
pub(super) fn mark_redundant(samplers: &[Sampler], notes: &mut [Notes], since: Option<Since>) {
    let mut keeper: BTreeMap<String, usize> = BTreeMap::new();
    for (index, sampler) in samplers.iter().enumerate() {
        if sampler.takes_rows() && keeps_every_row(sampler, since) {
            keeper.entry(sampler.table.clone()).or_insert(index);
        }
    }
    for (index, sampler) in samplers.iter().enumerate() {
        let beside_keeper = keeper
            .get(&sampler.table)
            .is_some_and(|&first| first != index);
        if sampler.takes_rows() && sampler.name.is_none() && beside_keeper {
            notes[index].redundant = true;
        }
    }
}

/// Returns whether `sampler` keeps every row of its table once `since` applies.
#[must_use]
pub(super) fn keeps_every_row(sampler: &Sampler, since: Option<Since>) -> bool {
    sampler.is_unfiltered() && !since.is_some_and(|since| since.narrows(sampler.since_columns()))
}
