//! What a run remembers between queries: the values each table's children need, the rows a
//! table already has, and the values each query already asked for.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Mutex;

use hashbrown::{HashTable, hash_table};
use xxhash_rust::xxh3;

use crate::config::Columns;
use crate::plan::Plan;

/// What a run remembers between queries: per table, the values its children need and the rows it
/// already has; per named sampler, the values of its own rows; and the values each query already
/// asked for.
pub(super) struct KeyMemory {
    pub(super) tables: HashMap<String, Mutex<TableState>>,
    /// Keys of named samplers' own rows; only `keys` is used.
    pub(super) named: HashMap<String, Mutex<TableState>>,
    pub(super) requested: Mutex<Requested>,
}

impl KeyMemory {
    /// Starts with nothing remembered, ready to keep the columns that `plan` says children read.
    #[must_use]
    pub(super) fn new(plan: &Plan) -> Self {
        let tables = plan
            .tables
            .iter()
            .map(|(name, table)| {
                let state = TableState::new_with_keys(&table.keep);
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
pub(super) struct TableState {
    /// Literals of the values extracted so far, per kept column.
    pub(super) keys: BTreeMap<Columns, KeySet>,
    /// Hashes of rows written so far, for tables with more than one sampler.
    pub(super) seen: HashSet<u128>,
    pub(super) rows: u64,
}

impl TableState {
    /// Starts with no rows, keeping the values of `columns`.
    #[must_use]
    pub(super) fn new_with_keys(columns: &BTreeSet<Columns>) -> Self {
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
