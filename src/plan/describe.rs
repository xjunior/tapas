//! Showing the plan: what `tapas plan` prints, and the queries a database can explain.

use std::collections::BTreeSet;
use std::fmt::Display;

use super::build::Plan;
use super::cycles::summarize_cycles;
use crate::db::Dialect;
use crate::since::Since;
use crate::sql::{self, Allowed, Dep};

impl Plan {
    /// The SELECT that sampler `index` runs, without its LIMIT, with each list of values written
    /// as the column they come from, as in `IN (<users.id>)`.
    #[must_use]
    pub fn query_outline(&self, index: usize, dialect: Dialect) -> Vec<u8> {
        let sampler = &self.samplers[index];
        let deps: Vec<Dep> = sampler
            .of
            .iter()
            .map(|(columns, parent)| {
                let allowed = if self.allows_any(index, parent) {
                    Allowed::AnyValue
                } else {
                    Allowed::Values(vec![format!("<{parent}>").into_bytes()])
                };
                Dep {
                    columns: columns.clone(),
                    allowed,
                }
            })
            .collect();
        // Every dep allows one placeholder value, so there's exactly one query.
        let time_filter = self.time_filter(index, dialect);
        sql::sampler_queries(dialect, sampler, time_filter.as_deref(), &deps, 1).remove(0)
    }

    /// Returns the queries a database can explain before a run: those of the samplers that need
    /// no values from a parent, written as a run sends them, in run order. Counts the samplers
    /// that need values, whose queries stay unknown until the parent's rows are read.
    #[must_use]
    pub fn explain_queries(&self, dialect: Dialect) -> ExplainQueries {
        let mut explainable = ExplainQueries {
            queries: Vec::new(),
            needing_values: 0,
        };
        for name in &self.order {
            for &index in &self.tables[name].samplers {
                let sampler = &self.samplers[index];
                if !self.takes_rows(index) {
                    continue;
                }
                let any_value = |parent| self.allows_any(index, parent);
                if !sampler.of.values().all(any_value) {
                    explainable.needing_values += 1;
                    continue;
                }
                let deps: Vec<Dep> = sampler
                    .of
                    .keys()
                    .map(|columns| Dep {
                        columns: columns.clone(),
                        allowed: Allowed::AnyValue,
                    })
                    .collect();
                let time_filter = self.time_filter(index, dialect);
                let mut sql =
                    sql::sampler_queries(dialect, sampler, time_filter.as_deref(), &deps, 1)
                        .remove(0);
                if let Some(limit) = sampler.row_cap() {
                    sql.extend_from_slice(format!(" LIMIT {limit}").as_bytes());
                }
                explainable.queries.push(ExplainQuery {
                    origin: sampler.origin.clone(),
                    sql,
                });
            }
        }
        explainable
    }

    /// Returns what `tapas plan` prints: each table in run order, with the queries its samplers will
    /// run.
    #[must_use]
    pub fn describe(&self, dialect: Dialect) -> String {
        let timed = self
            .samplers
            .iter()
            .filter(|sampler| !sampler.since_columns().is_empty())
            .count();
        let limited = self
            .samplers
            .iter()
            .filter(|sampler| {
                self.since
                    .is_some_and(|since| since.narrows(sampler.since_columns()))
            })
            .count();
        let mut out = format!(
            "{} tables, {} samplers, {timed} with a since\n",
            self.tables.len(),
            self.samplers.len()
        );
        if let Some(summary) = summarize_cycles(&self.cycles) {
            out.push_str(&summary);
            out.push('\n');
        }
        let since_line: String = match self.since {
            None if timed > 0 => "--since: not given, so a run would refuse to start\n".to_string(),
            None => "--since: not needed\n".to_string(),
            Some(Since::Ever) => "--since ever: limit since ignored, every row kept\n".to_string(),
            Some(since @ Since::Back { .. }) => {
                format!("--since {since}: limits {limited} samplers\n")
            }
        };
        out.push_str(&since_line);
        if let Some(rule) = self.sanitize.columns.first() {
            out.push_str(&format!(
                "sanitize: {} rules for every table, from {}\n",
                self.sanitize.columns.len(),
                rule.file
            ));
        }

        for name in &self.order {
            let table = &self.tables[name];
            let mut notes: Vec<String> = Vec::new();
            if let Some(cycle) = table.cycle {
                notes.push(format!("cycle: {}", self.cycles[cycle].join(", ")));
            }
            if !table.parents.is_empty() {
                notes.push(format!("after {}", join(&table.parents)));
            }
            if !table.keep.is_empty() {
                notes.push(format!("keeps {}", join(&table.keep)));
            }
            if table.full {
                notes.push("every row".to_string());
            }
            if table.samplers.is_empty() {
                notes.push("no rows".to_string());
            }
            if let Some(rules) = self.sanitize.tables.get(name) {
                let rules: Vec<String> = rules
                    .iter()
                    .map(|rule| format!("{}: {}", rule.pattern, rule.replacement))
                    .collect();
                notes.push(format!("sanitizes {}", rules.join(", ")));
            }
            out.push_str(&format!("\n{name}"));
            if !notes.is_empty() {
                out.push_str(&format!("  ({})", notes.join("; ")));
            }
            out.push('\n');

            for &index in &table.samplers {
                let sampler = &self.samplers[index];
                let mut query = self.query_outline(index, dialect);
                if let Some(limit) = sampler.row_cap() {
                    query.extend_from_slice(format!(" LIMIT {limit}").as_bytes());
                }
                let rounds = if self.loops(index) {
                    "  (in rounds)"
                } else {
                    ""
                };
                out.push_str(&format!(
                    "  {}{rounds}\n    {}\n",
                    sampler.origin,
                    String::from_utf8_lossy(&query)
                ));
            }
        }
        out
    }
}

/// A query of a sampler that needs no values from a parent.
#[derive(Debug, Clone, PartialEq)]
pub struct ExplainQuery {
    /// The sampler that sends the query.
    pub origin: String,
    /// The query as a run sends it.
    pub sql: Vec<u8>,
}

/// What a database can explain about a plan before a run.
#[derive(Debug, Clone, PartialEq)]
pub struct ExplainQueries {
    /// The queries that need no values, in run order.
    pub queries: Vec<ExplainQuery>,
    /// How many samplers send queries that need values, which a database can't explain yet.
    pub needing_values: usize,
}

#[must_use]
fn join<T: Display>(names: &BTreeSet<T>) -> String {
    let names: Vec<String> = names.iter().map(ToString::to_string).collect();
    names.join(", ")
}
