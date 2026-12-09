//! What `tapas plan --source` prints about how many rows the sample will have, worked out from the
//! source's catalog statistics alone.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use crate::config::{ColumnRef, Sampler};
use crate::plan::{Plan, SamplerId};
use crate::schema::Schema;

/// A row count that is only a guess.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Estimate {
    /// The guessed rows.
    pub rows: u64,
    /// Whether `rows` is the most the table can give, not the best guess.
    pub upper_bound: bool,
}

/// How many rows one table adds to the sample.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableForecast {
    /// The table's name.
    pub table: String,
    /// The sampler that adds the most rows, or the first one when none can say.
    pub origin: String,
    /// The rows, or nothing when the source has no statistics for the table yet.
    pub estimate: Option<Estimate>,
}

/// The rows each table adds to the sample.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Forecast {
    /// Every table a sampler takes rows from, largest first.
    pub tables: Vec<TableForecast>,
}

/// Estimates the rows each table of `plan` adds to the sample from the `schema`'s statistics.
/// `optimizer` holds the optimizer's row estimate for the samplers, by origin, whose `since`
/// query could be explained.
///
/// Walks the tables parents first. A sampler that waits for a parent not walked yet, because the
/// two are in a cycle, comes after every other sampler, and starts from the rows those took.
#[must_use]
pub fn estimate(plan: &Plan, schema: &Schema, optimizer: &BTreeMap<String, u64>) -> Forecast {
    let mut forecaster = Forecaster {
        plan,
        schema,
        optimizer,
        samplers: vec![None; plan.samplers.len()],
        tables: BTreeMap::new(),
    };
    let mut waiting: Vec<(&str, SamplerId)> = Vec::new();
    for name in &plan.order {
        let Some(stats) = forecaster.table_rows(name) else {
            continue;
        };
        for &index in &plan.tables[name].samplers {
            let sampler = plan.sampler(index);
            if forecaster.waits_for_a_parent(sampler) {
                waiting.push((name, index));
            } else {
                forecaster.samplers[index.index()] = Some(forecaster.sampler_rows(index, stats));
            }
        }
        forecaster.settle(name, stats);
    }
    // In walk order, each reading what the ones before it found.
    for (name, index) in waiting {
        let stats = forecaster.table_rows(name).expect("only known tables wait");
        let rows = forecaster.sampler_rows(index, stats);
        // Rows pulled in may be rows the table took on its own already.
        forecaster.samplers[index.index()] = Some(Estimate {
            upper_bound: rows.upper_bound || plan.notes[index.index()].pulled_in,
            ..rows
        });
        forecaster.settle(name, stats);
    }

    let mut tables: Vec<TableForecast> = Vec::new();
    for name in &plan.order {
        let indexes = &plan.tables[name].samplers;
        let Some(&first) = indexes.first() else {
            continue;
        };
        let (estimate, origin) = match forecaster.table_rows(name) {
            Some(stats) => {
                let (total, origin) = forecaster.total(indexes, stats);
                (Some(total), origin)
            }
            None => (None, plan.sampler(first).origin.as_str()),
        };
        tables.push(TableForecast {
            table: name.clone(),
            origin: origin.to_string(),
            estimate,
        });
    }
    // Stable, so equal tables keep the plan's order. Unknown ones sort last.
    tables.sort_by_key(|table| Reverse(table.estimate.map(|estimate| estimate.rows)));
    Forecast { tables }
}

/// Returns what `tapas plan --source` prints: the forecast, one table per line, and the total.
#[must_use]
pub fn report(forecast: &Forecast) -> String {
    let mut out = String::from(
        "forecast: rows each table adds to the sample, largest first (estimates from the \
         source's statistics, not counts)\n",
    );
    let mut total = Estimate::estimated(0);
    let mut unknown: usize = 0;
    for table in &forecast.tables {
        let TableForecast {
            table: name,
            origin,
            estimate,
        } = table;
        match estimate {
            Some(estimate) if estimate.upper_bound => out.push_str(&format!(
                "  <={} rows  {name}  {origin}  (upper bound)\n",
                estimate.rows
            )),
            Some(estimate) => {
                out.push_str(&format!("  ~{} rows  {name}  {origin}\n", estimate.rows));
            }
            None => {
                out.push_str(&format!(
                    "  unknown  {name}  {origin}  (no statistics yet)\n"
                ));
                unknown += 1;
            }
        }
        if let Some(estimate) = estimate {
            total.rows = total.rows.saturating_add(estimate.rows);
            total.upper_bound |= estimate.upper_bound;
        }
    }
    let sign = if total.upper_bound { "<=" } else { "~" };
    out.push_str(&format!("forecast: total {sign}{} rows", total.rows));
    if total.upper_bound {
        out.push_str(" (an upper bound)");
    }
    match unknown {
        0 => {}
        1 => out.push_str(", leaving out 1 table with no statistics yet"),
        count => out.push_str(&format!(
            ", leaving out {count} tables with no statistics yet"
        )),
    }
    out.push('\n');
    out
}

impl Estimate {
    /// A best guess of `rows`.
    fn estimated(rows: u64) -> Self {
        Self {
            rows,
            upper_bound: false,
        }
    }

    /// A count the rows can't pass.
    fn at_most(rows: u64) -> Self {
        Self {
            rows,
            upper_bound: true,
        }
    }

    /// Returns the estimate with at most `cap` rows. It stays a guess or a bound as it was.
    fn capped(self, cap: u64) -> Self {
        Self {
            rows: self.rows.min(cap),
            ..self
        }
    }
}

/// What [`estimate`] knows while it walks the plan in order.
struct Forecaster<'a> {
    plan: &'a Plan,
    schema: &'a Schema,
    optimizer: &'a BTreeMap<String, u64>,
    /// Each sampler's rows, once its table has been walked.
    samplers: Vec<Option<Estimate>>,
    /// Each walked table's rows, whichever sampler brought them.
    tables: BTreeMap<&'a str, Estimate>,
}

impl<'a> Forecaster<'a> {
    /// Returns the statistics' rows of `table`, if the source has any.
    fn table_rows(&self, table: &str) -> Option<u64> {
        self.schema.tables.get(table)?.estimated_rows
    }

    /// Returns the rows sampler `index` adds to its table, which has `stats` rows.
    fn sampler_rows(&self, index: SamplerId, stats: u64) -> Estimate {
        let sampler = self.plan.sampler(index);
        let reach = if self.plan.notes[index.index()].pulled_in {
            self.pulled_in(sampler, stats)
        } else if sampler.of.is_empty() {
            self.unreferenced(sampler, stats)
        } else {
            self.fanned_out(sampler, stats)
        };
        match sampler.row_cap() {
            Some(cap) => reach.capped(cap),
            None => reach,
        }
    }

    /// Returns whether `sampler` reads the rows of a parent that has statistics but no rows
    /// estimated yet.
    fn waits_for_a_parent(&self, sampler: &Sampler) -> bool {
        sampler.of.values().any(|parent| {
            self.table_rows(self.plan.parent_table(parent)).is_some()
                && self.sample_of(parent).is_none()
        })
    }

    /// Adds up the rows of the samplers `indexes` that have them, which add to no more than the
    /// table's `stats`, and names the sampler that adds the most, the first on a tie.
    fn total(&self, indexes: &[SamplerId], stats: u64) -> (Estimate, &str) {
        let mut total = Estimate::estimated(0);
        let mut largest: Option<(u64, &str)> = None;
        for &index in indexes {
            let Some(rows) = self.samplers[index.index()] else {
                continue;
            };
            total.rows = total.rows.saturating_add(rows.rows);
            total.upper_bound |= rows.upper_bound;
            if largest.is_none_or(|(most, _)| rows.rows > most) {
                largest = Some((rows.rows, &self.plan.sampler(index).origin));
            }
        }
        let origin = largest.map_or(self.plan.sampler(indexes[0]).origin.as_str(), |(_, o)| o);
        (total.capped(stats), origin)
    }

    /// Remembers the rows `table`'s samplers have so far, for the samplers of its children.
    fn settle(&mut self, table: &'a str, stats: u64) {
        let indexes = &self.plan.tables[table].samplers;
        if indexes
            .iter()
            .any(|&index| self.samplers[index.index()].is_some())
        {
            let (total, _) = self.total(indexes, stats);
            self.tables.insert(table, total);
        }
    }

    /// Returns the rows of the sample `parent` names: a named sampler's, or a table's.
    fn sample_of(&self, parent: &ColumnRef) -> Option<Estimate> {
        match self.plan.named.get(&parent.table) {
            Some(&index) => self.samplers[index.index()],
            None => self.tables.get(parent.table.as_str()).copied(),
        }
    }

    /// A sampler that takes its table's rows, a window of them or all.
    fn unreferenced(&self, sampler: &Sampler, stats: u64) -> Estimate {
        let columns = sampler.since_columns();
        if self.plan.since.is_some_and(|since| since.narrows(columns)) {
            return match self.optimizer.get(&sampler.origin) {
                Some(&rows) => Estimate::estimated(rows).capped(stats),
                None => Estimate::at_most(stats),
            };
        }
        // A run needs `--since` to start, but a plan can still tell the most it would take.
        if !columns.is_empty() && self.plan.since.is_none() {
            return Estimate::at_most(stats);
        }
        Estimate::estimated(stats)
    }

    /// A sampler with `of`: its parents' rows times the table's average rows per parent row.
    /// With several references, the smallest wins, since a row must belong to all of them.
    fn fanned_out(&self, sampler: &Sampler, stats: u64) -> Estimate {
        let fanned = sampler.of.values().map(|parent| {
            let parent_stats = self.table_rows(self.plan.parent_table(parent));
            match (self.sample_of(parent), parent_stats) {
                (Some(sample), Some(0)) => Estimate { rows: 0, ..sample },
                (Some(sample), Some(parent_stats)) => {
                    let rows = u128::from(sample.rows) * u128::from(stats);
                    let rows = rows.div_ceil(u128::from(parent_stats));
                    Estimate {
                        rows: u64::try_from(rows).unwrap_or(u64::MAX),
                        ..sample
                    }
                    .capped(stats)
                }
                _ => Estimate::at_most(stats),
            }
        });
        fanned
            .min_by_key(|estimate| estimate.rows)
            .unwrap_or_else(|| Estimate::at_most(stats))
    }

    /// A sampler the plan added for a `deps` or foreign key. Its `of` names the child, and each
    /// child row points at one row of this table.
    fn pulled_in(&self, sampler: &Sampler, stats: u64) -> Estimate {
        let pulled = sampler
            .of
            .values()
            .map(|child| match self.sample_of(child) {
                Some(sample) => sample.capped(stats),
                None => Estimate::at_most(stats),
            });
        pulled
            .min_by_key(|estimate| estimate.rows)
            .unwrap_or_else(|| Estimate::at_most(stats))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{Column, SchemaRow};
    use crate::since::Since;

    fn plan(samplers: &str, since: Option<&str>) -> Plan {
        let config = samplers.parse().expect("the test config is valid");
        let since: Option<Since> = since.map(|span| span.parse().expect("a valid span"));
        Plan::try_new(config, since).expect("the test config plans")
    }

    fn schema(tables: &[(&str, Option<u64>)]) -> Schema {
        Schema::from_rows(
            tables
                .iter()
                .map(|&(table, rows)| SchemaRow {
                    table: table.to_string(),
                    column: Some(Column {
                        name: "id".to_string(),
                        ..Column::default()
                    }),
                    estimated_rows: rows,
                })
                .collect(),
        )
    }

    fn rows_of(forecast: &Forecast, table: &str) -> Option<(u64, bool)> {
        let found = forecast.tables.iter().find(|found| found.table == table);
        let found = found.unwrap_or_else(|| panic!("{table} is forecast: {forecast:?}"));
        found.estimate.map(|e| (e.rows, e.upper_bound))
    }

    fn none() -> BTreeMap<String, u64> {
        BTreeMap::new()
    }

    #[test]
    fn a_limit_gives_at_most_that_many_rows_and_never_more_than_the_table_has() {
        let plan = plan(
            "samplers:\n  - table: users\n    limit: 100\n  - table: tags\n    limit: 100\n",
            None,
        );
        let schema = schema(&[("users", Some(1_000)), ("tags", Some(40))]);

        let forecast = estimate(&plan, &schema, &none());

        assert_eq!(rows_of(&forecast, "users"), Some((100, false)));
        assert_eq!(rows_of(&forecast, "tags"), Some((40, false)));
    }

    #[test]
    fn limit_all_gives_the_tables_estimate() {
        let plan = plan("samplers:\n  - table: users\n    limit: all\n", None);

        let forecast = estimate(&plan, &schema(&[("users", Some(1_000))]), &none());

        assert_eq!(rows_of(&forecast, "users"), Some((1_000, false)));
    }

    #[test]
    fn a_since_limit_uses_the_optimizers_estimate_when_there_is_one() {
        let plan = plan(
            "samplers:\n  - table: events\n    limit: { since: created_at }\n",
            Some("2 weeks"),
        );
        let optimizer = BTreeMap::from([("config sampler #1 (events)".to_string(), 120)]);

        let forecast = estimate(&plan, &schema(&[("events", Some(9_000))]), &optimizer);

        assert_eq!(rows_of(&forecast, "events"), Some((120, false)));
    }

    #[test]
    fn a_since_limit_without_an_optimizer_estimate_is_an_upper_bound() {
        let plan = plan(
            "samplers:\n  - table: events\n    limit: { since: created_at }\n",
            Some("2 weeks"),
        );

        let forecast = estimate(&plan, &schema(&[("events", Some(9_000))]), &none());

        assert_eq!(rows_of(&forecast, "events"), Some((9_000, true)));
    }

    #[test]
    fn a_since_limit_is_an_upper_bound_without_since_and_exact_with_since_ever() {
        let config = "samplers:\n  - table: events\n    limit: { since: created_at }\n";
        let schema = schema(&[("events", Some(9_000))]);

        let unset = estimate(&plan(config, None), &schema, &none());
        let ever = estimate(&plan(config, Some("ever")), &schema, &none());

        assert_eq!(rows_of(&unset, "events"), Some((9_000, true)));
        assert_eq!(rows_of(&ever, "events"), Some((9_000, false)));
    }

    #[test]
    fn a_since_limit_with_a_row_count_stays_under_the_count() {
        let plan = plan(
            "samplers:\n  - table: events\n    limit: { rows: 50, since: created_at }\n",
            Some("2 weeks"),
        );

        let forecast = estimate(&plan, &schema(&[("events", Some(9_000))]), &none());

        assert_eq!(rows_of(&forecast, "events"), Some((50, true)));
    }

    #[test]
    fn a_sampler_with_of_gets_its_parents_rows_times_the_average_fan_out() {
        let plan = plan(
            "samplers:\n  - table: users\n    limit: 10\n  - table: orders\n    of:\n      \
             user_id: users.id\n",
            None,
        );
        // 5 orders per user on average.
        let schema = schema(&[("users", Some(200)), ("orders", Some(1_000))]);

        let forecast = estimate(&plan, &schema, &none());

        assert_eq!(rows_of(&forecast, "users"), Some((10, false)));
        assert_eq!(rows_of(&forecast, "orders"), Some((50, false)));
    }

    #[test]
    fn of_a_named_sampler_counts_only_that_samplers_rows() {
        let plan = plan(
            "samplers:\n  - table: users\n    name: vips\n    limit: 10\n  - table: users\n    \
             limit: 100\n  - table: orders\n    of:\n      user_id: vips.id\n",
            None,
        );
        let schema = schema(&[("users", Some(200)), ("orders", Some(1_000))]);

        let forecast = estimate(&plan, &schema, &none());

        assert_eq!(rows_of(&forecast, "orders"), Some((50, false)));
    }

    #[test]
    fn a_sampler_with_of_never_passes_the_tables_estimate_or_its_own_limit() {
        let plan = plan(
            "samplers:\n  - table: users\n    limit: all\n  - table: orders\n    limit: 7\n    \
             of:\n      user_id: users.id\n  - table: notes\n    of:\n      user_id: users.id\n",
            None,
        );
        let schema = schema(&[
            ("users", Some(200)),
            ("orders", Some(1_000)),
            ("notes", Some(30)),
        ]);

        let forecast = estimate(&plan, &schema, &none());

        assert_eq!(rows_of(&forecast, "orders"), Some((7, false)));
        assert_eq!(rows_of(&forecast, "notes"), Some((30, false)));
    }

    #[test]
    fn an_of_whose_parent_has_no_statistics_is_an_upper_bound() {
        let plan = plan(
            "samplers:\n  - table: users\n    limit: 10\n  - table: orders\n    of:\n      \
             user_id: users.id\n",
            None,
        );
        let schema = schema(&[("users", None), ("orders", Some(1_000))]);

        let forecast = estimate(&plan, &schema, &none());

        assert_eq!(rows_of(&forecast, "orders"), Some((1_000, true)));
    }

    #[test]
    fn deps_pull_in_at_most_the_referenced_tables_estimate() {
        let plan = plan(
            "samplers:\n  - table: orders\n    limit: 500\n    deps:\n      user_id: users.id\n  \
             - table: items\n    limit: 5\n    deps:\n      order_id: orders.id\n",
            None,
        );
        let schema = schema(&[
            ("users", Some(120)),
            ("orders", Some(10_000)),
            ("items", Some(90_000)),
        ]);

        let forecast = estimate(&plan, &schema, &none());

        // Each order points at one user, but there are only 120 users.
        assert_eq!(rows_of(&forecast, "users"), Some((120, false)));
        // The 500 orders it takes, and the 5 that the items point at.
        assert_eq!(rows_of(&forecast, "orders"), Some((505, false)));
        assert_eq!(rows_of(&forecast, "items"), Some((5, false)));
    }

    #[test]
    fn deps_pull_in_no_more_rows_than_the_children_kept() {
        let plan = plan(
            "samplers:\n  - table: orders\n    limit: 5\n    deps:\n      user_id: users.id\n",
            None,
        );
        let schema = schema(&[("users", Some(120)), ("orders", Some(10_000))]);

        let forecast = estimate(&plan, &schema, &none());

        assert_eq!(rows_of(&forecast, "users"), Some((5, false)));
    }

    #[test]
    fn a_cycle_starts_from_the_rows_its_tables_take_on_their_own() {
        // The orders of the users it takes point back at users, which makes a cycle.
        let plan = plan(
            "samplers:\n  - table: users\n    limit: 100\n  - table: orders\n    of:\n      \
             user_id: users.id\n    deps:\n      user_id: users.id\n",
            None,
        );
        // 4 orders per user on average.
        let schema = schema(&[("users", Some(5_000)), ("orders", Some(20_000))]);

        let forecast = estimate(&plan, &schema, &none());

        assert_eq!(rows_of(&forecast, "orders"), Some((400, false)));
        // The users it takes, and the ones the orders point at: some are the same.
        assert_eq!(rows_of(&forecast, "users"), Some((500, true)));
    }

    #[test]
    fn several_samplers_on_a_table_never_add_up_past_its_estimate() {
        let plan = plan(
            "samplers:\n  - table: users\n    limit: 800\n  - table: users\n    where: id > 5\n    \
             limit: 900\n",
            None,
        );

        let forecast = estimate(&plan, &schema(&[("users", Some(1_000))]), &none());

        assert_eq!(rows_of(&forecast, "users"), Some((1_000, false)));
        assert_eq!(forecast.tables[0].origin, "config sampler #2 (users)");
    }

    #[test]
    fn the_sampler_that_adds_the_most_rows_is_named() {
        let plan = plan(
            "samplers:\n  - table: users\n    limit: 5\n  - table: users\n    where: id > 5\n    \
             limit: 90\n",
            None,
        );

        let forecast = estimate(&plan, &schema(&[("users", Some(1_000))]), &none());

        assert_eq!(rows_of(&forecast, "users"), Some((95, false)));
        assert_eq!(forecast.tables[0].origin, "config sampler #2 (users)");
    }

    #[test]
    fn a_table_without_statistics_is_unknown_even_when_the_source_never_heard_of_it() {
        let plan = plan(
            "samplers:\n  - table: users\n    limit: 5\n  - table: fresh\n    limit: all\n  - \
             table: ghost\n    limit: 3\n",
            None,
        );

        let forecast = estimate(
            &plan,
            &schema(&[("users", Some(9)), ("fresh", None)]),
            &none(),
        );

        assert_eq!(rows_of(&forecast, "fresh"), None);
        assert_eq!(rows_of(&forecast, "ghost"), None);
    }

    #[test]
    fn tables_come_largest_first_then_unknown_ones_in_plan_order() {
        let plan = plan(
            "samplers:\n  - table: small\n    limit: all\n  - table: fresh\n    limit: all\n  - \
             table: huge\n    limit: all\n  - table: twin\n    limit: all\n",
            None,
        );
        let schema = schema(&[
            ("small", Some(10)),
            ("fresh", None),
            ("huge", Some(5_000)),
            ("twin", Some(10)),
        ]);

        let forecast = estimate(&plan, &schema, &none());

        let order: Vec<&str> = forecast.tables.iter().map(|t| t.table.as_str()).collect();
        let run_order = |first: &str, second: &str| {
            let position = |table: &str| plan.order.iter().position(|name| name == table);
            position(first) < position(second)
        };
        assert_eq!(order[0], "huge");
        assert_eq!(order[3], "fresh");
        assert_eq!(order[1] == "small", run_order("small", "twin"), "{order:?}");
    }

    #[test]
    fn a_table_no_sampler_takes_rows_from_is_not_forecast() {
        let plan = plan(
            "samplers:\n  - table: users\n    limit: 5\n  - table: audit\n    limit: empty\n",
            None,
        );

        let forecast = estimate(
            &plan,
            &schema(&[("users", Some(9)), ("audit", Some(9))]),
            &none(),
        );

        assert_eq!(forecast.tables.len(), 1);
    }

    fn known(table: &str, rows: u64, upper_bound: bool) -> TableForecast {
        TableForecast {
            table: table.to_string(),
            origin: format!("config sampler #1 ({table})"),
            estimate: Some(Estimate { rows, upper_bound }),
        }
    }

    fn unknown(table: &str) -> TableForecast {
        TableForecast {
            table: table.to_string(),
            origin: format!("config sampler #2 ({table})"),
            estimate: None,
        }
    }

    #[test]
    fn the_report_lists_each_table_and_labels_every_number_an_estimate() {
        let forecast = Forecast {
            tables: vec![
                known("orders", 1_200_000, false),
                known("users", 300, false),
            ],
        };

        assert_eq!(
            report(&forecast),
            "forecast: rows each table adds to the sample, largest first (estimates from the \
             source's statistics, not counts)\n\
             \x20 ~1200000 rows  orders  config sampler #1 (orders)\n\
             \x20 ~300 rows  users  config sampler #1 (users)\n\
             forecast: total ~1200300 rows\n"
        );
    }

    #[test]
    fn the_report_marks_upper_bounds_and_the_total_that_holds_one() {
        let forecast = Forecast {
            tables: vec![known("events", 9_000, true), known("users", 300, false)],
        };

        assert_eq!(
            report(&forecast),
            "forecast: rows each table adds to the sample, largest first (estimates from the \
             source's statistics, not counts)\n\
             \x20 <=9000 rows  events  config sampler #1 (events)  (upper bound)\n\
             \x20 ~300 rows  users  config sampler #1 (users)\n\
             forecast: total <=9300 rows (an upper bound)\n"
        );
    }

    #[test]
    fn the_report_says_which_tables_the_total_leaves_out() {
        let forecast = Forecast {
            tables: vec![
                known("users", 300, false),
                unknown("fresh"),
                unknown("logs"),
            ],
        };

        assert_eq!(
            report(&forecast),
            "forecast: rows each table adds to the sample, largest first (estimates from the \
             source's statistics, not counts)\n\
             \x20 ~300 rows  users  config sampler #1 (users)\n\
             \x20 unknown  fresh  config sampler #2 (fresh)  (no statistics yet)\n\
             \x20 unknown  logs  config sampler #2 (logs)  (no statistics yet)\n\
             forecast: total ~300 rows, leaving out 2 tables with no statistics yet\n"
        );
        let one = Forecast {
            tables: vec![unknown("fresh")],
        };
        assert!(
            report(&one)
                .ends_with("forecast: total ~0 rows, leaving out 1 table with no statistics yet\n"),
            "{}",
            report(&one)
        );
    }
}
