//! Tables that depend on each other, which a run extracts together, in rounds.

use std::collections::{BTreeMap, BTreeSet};

use super::build::{Plan, TablePlan};
use super::sampler_id::SamplerId;
use crate::config::Columns;

impl Plan {
    /// Returns the deps of sampler `index` whose parent is in the sampler's own cycle and doesn't
    /// keep every row. Those values grow while the cycle runs.
    ///
    /// # Panics
    ///
    /// Panics if `index` isn't a sampler of this plan.
    #[must_use]
    pub fn cycle_deps(&self, index: SamplerId) -> Vec<&Columns> {
        let sampler = self.sampler(index);
        let Some(cycle) = self.tables[&sampler.table].cycle else {
            return Vec::new();
        };
        sampler
            .of
            .iter()
            .filter(|(_, parent)| {
                self.tables[self.parent_table(parent)].cycle == Some(cycle)
                    && !self.allows_any(index, parent)
            })
            .map(|(columns, _)| columns)
            .collect()
    }

    /// Returns whether sampler `index` runs in rounds until its cycle stops growing.
    ///
    /// # Panics
    ///
    /// Panics if `index` isn't a sampler of this plan.
    #[must_use]
    pub fn loops(&self, index: SamplerId) -> bool {
        !self.cycle_deps(index).is_empty()
    }
}

/// Returns how many cycles there are and how many tables they hold, such as
/// `cycles: 2 (5 tables)`, or `None` when there are none.
#[must_use]
pub fn summarize_cycles(cycles: &[Vec<String>]) -> Option<String> {
    if cycles.is_empty() {
        return None;
    }
    let tables: usize = cycles.iter().map(Vec::len).sum();
    let noun = if tables == 1 { "table" } else { "tables" };
    Some(format!("cycles: {} ({tables} {noun})", cycles.len()))
}

/// Groups tables into strongly connected components with Tarjan's algorithm. Returns the tables
/// in an order where every table comes after the tables it depends on (members of a cycle sit
/// together, by name), and the cycles: components of several tables, or of one that depends on
/// itself.
#[must_use]
pub(super) fn components(tables: &BTreeMap<String, TablePlan>) -> (Vec<String>, Vec<Vec<String>>) {
    let mut tarjan = Tarjan {
        tables,
        next: 0,
        index: BTreeMap::new(),
        low: BTreeMap::new(),
        stack: Vec::new(),
        on_stack: BTreeSet::new(),
        found: Vec::new(),
    };
    for name in tables.keys() {
        if !tarjan.index.contains_key(name.as_str()) {
            tarjan.visit(name);
        }
    }
    order_and_cycles(tables, tarjan.found)
}

/// Tarjan's algorithm, part way through: what it knows of the tables it has visited.
struct Tarjan<'a> {
    tables: &'a BTreeMap<String, TablePlan>,
    next: usize,
    index: BTreeMap<&'a str, usize>,
    low: BTreeMap<&'a str, usize>,
    stack: Vec<&'a str>,
    on_stack: BTreeSet<&'a str>,
    found: Vec<Vec<&'a str>>,
}

impl<'a> Tarjan<'a> {
    fn visit(&mut self, name: &'a str) {
        self.index.insert(name, self.next);
        self.low.insert(name, self.next);
        self.next += 1;
        self.stack.push(name);
        self.on_stack.insert(name);

        for child in &self.tables[name].children {
            let child = child.as_str();
            if !self.index.contains_key(child) {
                self.visit(child);
                let low = self.low[name].min(self.low[child]);
                self.low.insert(name, low);
            } else if self.on_stack.contains(child) {
                let low = self.low[name].min(self.index[child]);
                self.low.insert(name, low);
            }
        }

        if self.low[name] == self.index[name] {
            let component = self.pop_component(name);
            self.found.push(component);
        }
    }

    /// Pops the stack down to `name`, the root of a component, and returns the component's
    /// tables, by name.
    fn pop_component(&mut self, name: &'a str) -> Vec<&'a str> {
        let mut component = Vec::new();
        loop {
            let member = self
                .stack
                .pop()
                .expect("`name` is on the stack until its component is popped");
            self.on_stack.remove(member);
            component.push(member);
            if member == name {
                break;
            }
        }
        component.sort();
        component
    }
}

/// Returns the tables of the components Tarjan `found`, parents first, and the components that
/// are cycles.
fn order_and_cycles(
    tables: &BTreeMap<String, TablePlan>,
    found: Vec<Vec<&str>>,
) -> (Vec<String>, Vec<Vec<String>>) {
    // Tarjan finds a component only after everything it leads to, so reversed, parents come first.
    let mut order = Vec::with_capacity(tables.len());
    let mut cycles = Vec::new();
    for component in found.into_iter().rev() {
        let names: Vec<String> = component.iter().map(|name| name.to_string()).collect();
        let cyclic = names.len() > 1 || tables[&names[0]].parents.contains(&names[0]);
        if cyclic {
            cycles.push(names.clone());
        }
        order.extend(names);
    }
    (order, cycles)
}
