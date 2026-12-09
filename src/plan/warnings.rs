//! Advice about a config that plans fine but does more work than it needs to.

use std::collections::BTreeSet;

use super::build::Plan;
use crate::config::{Columns, Sampler};

impl Plan {
    /// Returns performance tips for configs that plan fine but do more work than they need to.
    #[must_use]
    pub fn warnings(&self) -> Vec<String> {
        // Full whatever --since says, so a `limit` with `since` never counts.
        let full_samplers: Vec<&Sampler> = self
            .samplers
            .iter()
            .filter(|sampler| sampler.is_unfiltered() && sampler.since_columns().is_empty())
            .collect();
        let first_full = |table: &str| {
            full_samplers
                .iter()
                .find(|sampler| sampler.table == table)
                .copied()
        };

        let mut tips: Vec<String> = Vec::new();
        let mut seen_deps: BTreeSet<(&str, &Columns)> = BTreeSet::new();
        let configured = self.samplers.iter().zip(&self.notes);
        for (sampler, notes) in configured.filter(|(_, notes)| !notes.pulled_in) {
            if notes.redundant
                && let Some(full) = first_full(&sampler.table)
            {
                tips.push(format!(
                    "{} adds nothing, since {} keeps every row of {}",
                    sampler.origin, full.origin, sampler.table
                ));
            }
            for (columns, parent) in &sampler.deps {
                // `deps` belongs to the table, so the same entry on several samplers is one tip.
                if let Some(full) = first_full(&parent.table)
                    && seen_deps.insert((&sampler.table, columns))
                {
                    tips.push(format!(
                        "{}: deps {}.{columns} -> {parent} is not needed, since {} keeps every \
                         row of {}",
                        sampler.origin, sampler.table, full.origin, parent.table
                    ));
                }
            }
        }
        tips
    }
}
