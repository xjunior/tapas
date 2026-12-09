//! Warnings about gaps between the config and the source's schema, such as a column that looks
//! sensitive and no sanitize rule covers. It works on plain values and does no I/O: the caller
//! reads the [`Schema`] and the foreign keys.

use std::collections::BTreeSet;

use super::sensitive;
use crate::config::{Columns, Rule};
use crate::plan::Plan;
use crate::schema::{ForeignKey, Schema};

/// The estimated rows from which a table is large, and a `limit: all` on it is worth a warning.
pub const LARGE_TABLE_ROWS: u64 = 1_000_000;

/// Returns warnings for what `schema`, the source's tables, shows about `plan`:
///
/// - a column in a table the samplers reach that looks sensitive, and no sanitize rule matches
///   (`keep` counts as a rule: it says the column is fine as it is);
/// - a table in the source that no sampler reaches;
/// - a `deps` entry that says what one of `foreign_keys` already does. Pass none when the plan
///   doesn't follow foreign keys, since then the entry isn't repeating anything;
/// - a `limit: all` that copies a whole table the source estimates at [`LARGE_TABLE_ROWS`] rows or
///   more.
#[must_use]
pub fn schema_warnings(plan: &Plan, schema: &Schema, foreign_keys: &[ForeignKey]) -> Vec<String> {
    let mut tips = unsanitized_columns(plan, schema);
    tips.extend(unreached_tables(plan, schema));
    tips.extend(repeated_foreign_keys(plan, foreign_keys));
    tips.extend(large_full_copies(plan, schema));
    tips
}

/// Warns about each sensitive-looking column of a table whose rows the sample copies that no rule
/// matches. A table named with `limit: empty` that nothing refers to copies none.
fn unsanitized_columns(plan: &Plan, schema: &Schema) -> Vec<String> {
    let mut tips = Vec::new();
    for (table, table_plan) in &plan.tables {
        if table_plan.samplers.is_empty() {
            continue;
        }
        let Some(source) = schema.tables.get(table) else {
            continue;
        };
        let own: &[Rule] = plan.sanitize.tables.get(table).map_or(&[], Vec::as_slice);
        for column in &source.columns {
            let column = column.name.as_str();
            let Some(what) = sensitive::classify(column) else {
                continue;
            };
            let covered = own
                .iter()
                .chain(&plan.sanitize.columns)
                .any(|rule| rule.pattern.matches(column));
            if !covered {
                tips.push(format!(
                    "{table}.{column} looks like {}, but no sanitize rule covers it; add a rule, \
                     or `keep` to leave it as it is",
                    what.describe()
                ));
            }
        }
    }
    tips
}

/// Warns about each table of the source that the plan has no sampler for.
fn unreached_tables(plan: &Plan, schema: &Schema) -> Vec<String> {
    schema
        .tables
        .keys()
        .filter(|table| !plan.tables.contains_key(*table))
        .map(|table| {
            format!(
                "{table}: no sampler reaches this table, so the sample has none of its rows; add \
                 one, or write `limit: empty` to leave it out"
            )
        })
        .collect()
}

/// Warns about each `deps` entry of `plan`'s samplers that one of `foreign_keys` says as well.
fn repeated_foreign_keys(plan: &Plan, foreign_keys: &[ForeignKey]) -> Vec<String> {
    let mut tips = Vec::new();
    // `deps` belongs to the table, so the same entry on several samplers is one tip.
    let mut seen: BTreeSet<(&str, &Columns)> = BTreeSet::new();
    let samplers = plan.samplers.iter().zip(&plan.notes);
    for (sampler, _) in samplers.filter(|(_, notes)| !notes.pulled_in) {
        for (columns, parent) in &sampler.deps {
            let repeated = foreign_keys.iter().find(|key| {
                key.table == sampler.table && key.columns == *columns && key.parent == *parent
            });
            if let Some(key) = repeated
                && seen.insert((&sampler.table, columns))
            {
                tips.push(format!(
                    "{}: deps {}.{columns} -> {parent} repeats foreign key {}, which tapas \
                     follows already",
                    sampler.origin, sampler.table, key.name
                ));
            }
        }
    }
    tips
}

/// Warns about each sampler that copies a whole table the source estimates as large.
fn large_full_copies(plan: &Plan, schema: &Schema) -> Vec<String> {
    let mut tips = Vec::new();
    // `--since` can narrow a `limit` with a `since`, and a redundant sampler takes no rows.
    let copies = plan
        .samplers
        .iter()
        .zip(&plan.notes)
        .filter(|(sampler, notes)| {
            !notes.pulled_in
                && !notes.redundant
                && sampler.is_unfiltered()
                && sampler.since_columns().is_empty()
        });
    for (sampler, _) in copies {
        let estimate = schema
            .tables
            .get(&sampler.table)
            .and_then(|table| table.estimated_rows);
        if let Some(rows) = estimate
            && rows >= LARGE_TABLE_ROWS
        {
            tips.push(format!(
                "{}: `limit: all` copies every row of {}, which the source estimates at {rows} \
                 rows",
                sampler.origin, sampler.table
            ));
        }
    }
    tips
}

#[cfg(test)]
mod tests {
    use anyhow::Result;

    use super::*;
    use crate::config::{ColumnRef, Columns, Config};
    use crate::db::Dialect;
    use crate::schema::{Column, SourceTable};

    fn plan(yaml: &str, foreign_keys: &[ForeignKey]) -> Result<Plan> {
        let config: Config = yaml.parse()?;
        Plan::try_new_with_foreign_keys(config, None, foreign_keys)
    }

    /// A schema of `(table, columns, estimated rows)`.
    fn schema(tables: &[(&str, &[&str], Option<u64>)]) -> Schema {
        let mut schema = Schema::default();
        for (name, columns, estimated_rows) in tables {
            schema.tables.insert(
                (*name).to_string(),
                SourceTable {
                    columns: columns
                        .iter()
                        .map(|column| {
                            Column::new(Dialect::MySql, (*column).to_string(), "text", None)
                        })
                        .collect(),
                    estimated_rows: *estimated_rows,
                    ..SourceTable::default()
                },
            );
        }
        schema
    }

    fn key(name: &str, (table, columns): (&str, &str), (parent, to): (&str, &str)) -> ForeignKey {
        ForeignKey {
            name: name.to_string(),
            table: table.to_string(),
            columns: Columns::from(columns),
            parent: ColumnRef {
                table: parent.to_string(),
                columns: Columns::from(to),
            },
        }
    }

    const USERS: &str = "
samplers:
  - table: users
    limit: all
";

    #[test]
    fn a_sensitive_looking_column_with_no_rule_is_a_warning() -> Result<()> {
        let tips = schema_warnings(
            &plan(USERS, &[])?,
            &schema(&[("users", &["id", "email", "name"], None)]),
            &[],
        );
        assert_eq!(
            tips,
            [
                "users.email looks like an email address, but no sanitize rule covers it; add a \
                 rule, or `keep` to leave it as it is"
            ]
        );
        Ok(())
    }

    #[test]
    fn any_rule_that_matches_the_column_covers_it() -> Result<()> {
        let columns = schema(&[("users", &["id", "email"], None)]);
        for rules in [
            "{ columns: { email: null } }",
            "{ columns: { \"*mail\": { fake: email } } }",
            "{ columns: { EMAIL: keep } }",
            "{ tables: { users: { email: { value: x } } } }",
            "{ tables: { users: { email: keep } } }",
        ] {
            let yaml = format!("{USERS}sanitize: {rules}\n");
            let tips = schema_warnings(&plan(&yaml, &[])?, &columns, &[]);
            assert!(tips.is_empty(), "{rules}: {tips:?}");
        }
        // A rule for another table doesn't.
        let orders = "
samplers:
  - table: users
    limit: all
  - table: orders
    limit: all
";
        let yaml = format!("{orders}sanitize: {{ tables: {{ orders: {{ email: null }} }} }}\n");
        let tips = schema_warnings(
            &plan(&yaml, &[])?,
            &schema(&[
                ("users", &["id", "email"], None),
                ("orders", &["id", "email"], None),
            ]),
            &[],
        );
        assert_eq!(tips.len(), 1, "{tips:?}");
        assert!(tips[0].starts_with("users.email looks like"), "{tips:?}");
        Ok(())
    }

    #[test]
    fn only_tables_the_samplers_reach_are_checked_for_columns() -> Result<()> {
        let orders = "
samplers:
  - table: orders
    limit: all
";
        let source = schema(&[
            ("orders", &["id", "user_id"], None),
            ("users", &["id", "email"], None),
            ("audit_log", &["id", "ip_token"], None),
        ]);
        // Without the foreign key, nothing reaches `users`.
        let tips = schema_warnings(&plan(orders, &[])?, &source, &[]);
        assert_eq!(
            tips,
            [
                "audit_log: no sampler reaches this table, so the sample has none of its rows; add one, or \
                 write `limit: empty` to leave it out",
                "users: no sampler reaches this table, so the sample has none of its rows; add one, or \
                 write `limit: empty` to leave it out"
            ]
        );
        // With it, the rows of `users` come along, so its sensitive columns matter.
        let keys = [key(
            "orders_user_fk",
            ("orders", "user_id"),
            ("users", "id"),
        )];
        let tips = schema_warnings(&plan(orders, &keys)?, &source, &keys);
        assert_eq!(
            tips,
            [
                "users.email looks like an email address, but no sanitize rule covers it; add a \
                 rule, or `keep` to leave it as it is",
                "audit_log: no sampler reaches this table, so the sample has none of its rows; add one, or \
                 write `limit: empty` to leave it out"
            ]
        );
        Ok(())
    }

    #[test]
    fn limit_empty_leaves_a_table_out_on_purpose() -> Result<()> {
        let yaml = "
samplers:
  - table: users
    limit: all
  - table: audit_log
    limit: empty
";
        let source = schema(&[
            ("users", &["id"], None),
            ("audit_log", &["id", "ip_token"], None),
        ]);
        // Named, so not unreached, and nothing copies its rows, so no rule is missing.
        let tips = schema_warnings(&plan(yaml, &[])?, &source, &[]);
        assert!(tips.is_empty(), "{tips:?}");

        // A foreign key that points at it brings its rows along, and then a rule is missing.
        let yaml = "
samplers:
  - table: orders
    limit: all
  - table: audit_log
    limit: empty
";
        let keys = [key(
            "orders_audit_fk",
            ("orders", "audit_id"),
            ("audit_log", "id"),
        )];
        let source = schema(&[
            ("orders", &["id", "audit_id"], None),
            ("audit_log", &["id", "ip_token"], None),
        ]);
        let tips = schema_warnings(&plan(yaml, &keys)?, &source, &keys);
        assert_eq!(
            tips,
            [
                "audit_log.ip_token looks like a secret, but no sanitize rule covers it; add a \
              rule, or `keep` to leave it as it is"
            ]
        );
        Ok(())
    }

    #[test]
    fn a_dep_that_repeats_a_foreign_key_is_a_warning() -> Result<()> {
        let yaml = "
samplers:
  - table: orders
    limit: all
    deps:
      user_id: users.id
      coupon_id: coupons.id
  - table: users
    limit: all
  - table: coupons
    limit: all
  - table: orders
    where: id > 5
    limit: all
    deps:
      user_id: users.id
";
        let keys = [
            key("orders_user_fk", ("orders", "user_id"), ("users", "id")),
            // Another table, so the dep on it says something the keys don't.
            key("orders_shop_fk", ("orders", "shop_id"), ("shops", "id")),
        ];
        let source = schema(&[
            ("orders", &["id", "user_id", "coupon_id", "shop_id"], None),
            ("users", &["id"], None),
            ("coupons", &["id"], None),
            ("shops", &["id"], None),
        ]);
        let tips = schema_warnings(&plan(yaml, &keys)?, &source, &keys);
        assert_eq!(
            tips,
            [
                "config sampler #1 (orders): deps orders.user_id -> users.id repeats foreign key \
              orders_user_fk, which tapas follows already"
            ],
            "once, though two samplers of orders say it"
        );
        // Not following foreign keys, the dep is the only thing that says it.
        let tips = schema_warnings(&plan(yaml, &[])?, &source, &[]);
        assert!(tips.iter().all(|tip| !tip.contains("repeats")), "{tips:?}");
        Ok(())
    }

    #[test]
    fn a_limit_all_on_a_large_table_is_a_warning() -> Result<()> {
        let source = |rows| schema(&[("events", &["id", "created_at"], rows)]);
        let all = "
samplers:
  - table: events
    limit: all
";
        let tips = schema_warnings(&plan(all, &[])?, &source(Some(5_000_000)), &[]);
        assert_eq!(
            tips,
            [
                "config sampler #1 (events): `limit: all` copies every row of events, which the \
              source estimates at 5000000 rows"
            ]
        );
        let exactly = source(Some(LARGE_TABLE_ROWS));
        assert_eq!(schema_warnings(&plan(all, &[])?, &exactly, &[]).len(), 1);
        for small in [Some(LARGE_TABLE_ROWS - 1), Some(0), None] {
            let tips = schema_warnings(&plan(all, &[])?, &source(small), &[]);
            assert!(tips.is_empty(), "{small:?}: {tips:?}");
        }
        for narrower in [
            "{ table: events, where: id < 100, limit: all }",
            "{ table: events, limit: { rows: all, since: [created_at] } }",
            "{ table: events, limit: 1000 }",
        ] {
            let yaml = format!("samplers:\n  - {narrower}\n");
            let tips = schema_warnings(&plan(&yaml, &[])?, &source(Some(9_000_000)), &[]);
            assert!(tips.is_empty(), "{narrower}: {tips:?}");
        }
        Ok(())
    }

    #[test]
    fn a_tidy_config_has_no_warnings() -> Result<()> {
        let yaml = "
samplers:
  - table: users
    limit: all
sanitize:
  columns:
    \"*email*\": { fake: email }
";
        let tips = schema_warnings(
            &plan(yaml, &[])?,
            &schema(&[("users", &["id", "email", "name"], Some(10))]),
            &[],
        );
        assert!(tips.is_empty(), "{tips:?}");
        Ok(())
    }
}
