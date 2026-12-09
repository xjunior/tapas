//! What a run remembers between queries: the values each table's children need, the rows a
//! table already has, and the values each query already asked for.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::mem;
use std::sync::Mutex;

use hashbrown::{HashTable, hash_table};
use xxhash_rust::xxh3;

use crate::config::{ColumnRef, Columns};
use crate::lock::lock;
use crate::plan::Plan;
use crate::sql;

/// What a run remembers between queries: per table, the values its children need and the rows it
/// already has; per named sampler, the values of its own rows; and the values each query already
/// asked for.
///
/// It takes its own locks, and none of its methods is `async`, so no lock is ever held across an
/// `.await`, a query or a channel send.
pub(super) struct KeyMemory {
    tables: HashMap<String, Mutex<TableState>>,
    /// Keys of named samplers' own rows; only `keys` is used.
    named: HashMap<String, Mutex<TableState>>,
    requested: Mutex<Requested>,
}

impl KeyMemory {
    /// Starts with nothing remembered, ready to keep the columns that `plan` says children read.
    #[must_use]
    pub(super) fn new(plan: &Plan) -> Self {
        let tables = plan
            .tables
            .iter()
            .map(|(name, table)| {
                let state = TableState {
                    dedupe: table.dedupe,
                    ..TableState::new_with_keys(&table.keep)
                };
                (name.clone(), Mutex::new(state))
            })
            .collect();
        let named = plan
            .named_keep
            .iter()
            .map(|(name, columns)| {
                let state = TableState::new_with_keys(columns);
                (name.clone(), Mutex::new(state))
            })
            .collect();
        Self {
            tables,
            named,
            requested: Mutex::default(),
        }
    }

    /// Remembers the values that children read from a named sampler's own rows, when `keep` says
    /// the rows are a named sampler's, from every row of `batch`, even rows another sampler of the
    /// table already wrote. `tuple` is scratch space for composite keys.
    pub(super) fn remember_named(
        &self,
        keep: &Keep<'_>,
        batch: &[Vec<Vec<u8>>],
        tuple: &mut Vec<u8>,
    ) {
        let Some(named) = &keep.named else {
            return;
        };
        let mut state = lock(&self.named[named.name]);
        for row in batch {
            for column in &named.columns {
                let keys = state
                    .keys
                    .get_mut(column.columns)
                    .expect("a named sampler's state has a key set per kept column");
                remember(keys, row, &column.positions, tuple);
            }
        }
    }

    /// Drops the rows of `batch` that `table` already has, when it drops duplicates, remembers
    /// the values `keep` names in the rest, and counts them. Returns the rows left, in order. It
    /// takes one lock and makes one pass. `tuple` is scratch space for composite keys.
    #[must_use]
    pub(super) fn keep_new(
        &self,
        table: &str,
        keep: &Keep<'_>,
        batch: Vec<Vec<Vec<u8>>>,
        tuple: &mut Vec<u8>,
    ) -> Vec<Vec<Vec<u8>>> {
        let mut state = lock(&self.tables[table]);
        let TableState {
            keys,
            seen,
            rows: written,
            dedupe,
        } = &mut *state;
        let mut rows = Vec::with_capacity(batch.len());
        for row in batch {
            if *dedupe && !seen.insert(identity_hash(&row, &keep.identity)) {
                continue;
            }
            for column in &keep.table {
                let keys = keys
                    .get_mut(column.columns)
                    .expect("a table's state has a key set per kept column");
                remember(keys, &row, &column.positions, tuple);
            }
            rows.push(row);
        }
        *written += rows.len() as u64;
        rows
    }

    /// Returns the values found so far in the columns `parent` reads, from its table or named
    /// sampler. With a `cursor`, returns only the values found since it, and moves it past them.
    #[must_use]
    pub(super) fn values(&self, parent: &ColumnRef, cursor: Option<&mut usize>) -> Vec<Vec<u8>> {
        let state = match self.named.get(&parent.table) {
            Some(named) => lock(named),
            None => lock(&self.tables[&parent.table]),
        };
        let keys = &state.keys[&parent.columns];
        let from = match cursor {
            Some(cursor) => mem::replace(cursor, keys.found()),
            None => 0,
        };
        keys.values_from(from)
    }

    /// Returns the `values` no earlier call asked `table` for in `columns`, once each, and
    /// remembers them as asked.
    #[must_use]
    pub(super) fn unasked(
        &self,
        table: &str,
        columns: &Columns,
        values: Vec<Vec<u8>>,
    ) -> Vec<Vec<u8>> {
        lock(&self.requested).unasked(table, columns, values)
    }

    /// Returns how many rows `table` has written.
    #[must_use]
    pub(super) fn rows(&self, table: &str) -> u64 {
        lock(&self.tables[table]).rows
    }

    /// Returns how many rows each table has written, by name.
    #[must_use]
    pub(super) fn rows_by_table(&self) -> BTreeMap<&str, u64> {
        self.tables
            .iter()
            .map(|(name, state)| (name.as_str(), lock(state).rows))
            .collect()
    }
}

/// The columns of a reference whose values are remembered.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct KeptColumn<'plan> {
    pub(super) columns: &'plan Columns,
    /// Where each of the columns sits in the query's rows.
    pub(super) positions: Vec<usize>,
}

/// The columns of a query's rows to remember for the sampler's own name.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct NamedKeep<'plan> {
    pub(super) name: &'plan str,
    pub(super) columns: Vec<KeptColumn<'plan>>,
}

/// Which columns of a query's rows to remember: for the table, and for the sampler's own name.
/// Also which tell the table's rows apart.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Keep<'plan> {
    pub(super) table: Vec<KeptColumn<'plan>>,
    pub(super) named: Option<NamedKeep<'plan>>,
    /// Where the table's primary key columns sit in the query's rows, which tell its rows apart.
    /// Empty when the table has no known key, and whole rows tell them apart.
    pub(super) identity: Vec<usize>,
}

/// The distinct values of one kept column, in the order they were found, so a cycle can ask for
/// just the values found since its last round.
///
/// There can be tens of millions of values, so they share one buffer instead of owning an
/// allocation each: a value costs its bytes, the offset of its end and one slot of the index.
#[derive(Debug, Clone, Default)]
pub(super) struct KeySet {
    /// Every value, one after another, in the order found.
    bytes: Vec<u8>,
    /// Where each value ends in `bytes`.
    ends: Vec<usize>,
    /// The position in `ends` of each value, found by the value's hash.
    index: HashTable<usize>,
}

impl KeySet {
    /// Remembers `value` unless it is already there. Returns whether it was new.
    pub(super) fn insert(&mut self, value: &[u8]) -> bool {
        let Self { bytes, ends, index } = self;
        let entry = index.entry(
            xxh3::xxh3_64(value),
            |&found| nth(bytes, ends, found) == value,
            |&found| xxh3::xxh3_64(nth(bytes, ends, found)),
        );
        let hash_table::Entry::Vacant(slot) = entry else {
            return false;
        };
        bytes.extend_from_slice(value);
        ends.push(bytes.len());
        slot.insert(ends.len() - 1);
        true
    }

    /// Returns how many distinct values were found so far.
    #[must_use]
    pub(super) fn found(&self) -> usize {
        self.ends.len()
    }

    /// Returns the values found after the first `from`, in the order they were found.
    #[must_use]
    pub(super) fn values_from(&self, from: usize) -> Vec<Vec<u8>> {
        let mut values = Vec::with_capacity(self.ends.len() - from);
        for position in from..self.ends.len() {
            values.push(nth(&self.bytes, &self.ends, position).to_vec());
        }
        values
    }
}

/// Returns value number `position` of a key set's `bytes`, which end at `ends`.
fn nth<'bytes>(bytes: &'bytes [u8], ends: &[usize], position: usize) -> &'bytes [u8] {
    let start = if position == 0 { 0 } else { ends[position - 1] };
    &bytes[start..ends[position]]
}

#[derive(Debug, Clone, Default)]
struct TableState {
    /// Literals of the values extracted so far, per kept column.
    keys: BTreeMap<Columns, KeySet>,
    /// Hashes of rows written so far, for tables with more than one sampler.
    seen: HashSet<u128>,
    rows: u64,
    /// Whether the same row can come back twice, so rows already in `seen` are dropped.
    dedupe: bool,
}

impl TableState {
    /// Starts with no rows, keeping the values of `columns`.
    #[must_use]
    fn new_with_keys(columns: &BTreeSet<Columns>) -> Self {
        let keys: BTreeMap<Columns, KeySet> = columns
            .iter()
            .map(|column| (column.clone(), KeySet::default()))
            .collect();
        Self {
            keys,
            ..Self::default()
        }
    }
}

/// The values each query already asked a table for, per column, so no later query asks again.
/// It holds one entry per distinct value asked, which is at most the values children keep.
#[derive(Debug, Default)]
pub(super) struct Requested {
    asked: BTreeMap<(String, Columns), KeySet>,
}

impl Requested {
    /// Returns the `values` no earlier call asked `table` for in `columns`, once each, and
    /// remembers them as asked.
    #[must_use]
    pub(super) fn unasked(
        &mut self,
        table: &str,
        columns: &Columns,
        mut values: Vec<Vec<u8>>,
    ) -> Vec<Vec<u8>> {
        let asked = self
            .asked
            .entry((table.to_string(), columns.clone()))
            .or_default();
        values.retain(|value| asked.insert(value));
        values
    }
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
