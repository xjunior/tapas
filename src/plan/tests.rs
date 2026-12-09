//! The tests of `plan`, which plan configs as a user writes them.

use std::collections::BTreeSet;

use anyhow::Result;

use super::*;
use crate::config::{ColumnRef, Columns, Config, Sampler};
use crate::db::Dialect;
use crate::schema::ForeignKey;
use crate::since::Since;

fn plan(yaml: &str) -> Result<Plan> {
    let config: Config = yaml.parse()?;
    Plan::try_new(config, None)
}

fn plan_since(yaml: &str, since: &str) -> Result<Plan> {
    let config: Config = yaml.parse()?;
    let since: Since = since.parse().map_err(anyhow::Error::msg)?;
    Plan::try_new(config, Some(since))
}

/// Returns where `table` sits in the plan's run order.
fn position(plan: &Plan, table: &str) -> Result<usize> {
    use anyhow::Context;

    plan.order
        .iter()
        .position(|name| name == table)
        .with_context(|| format!("{table} isn't in the run order"))
}

#[test]
fn a_limit_empty_table_is_planned_and_runs_no_query() -> Result<()> {
    let plan = plan(
        "
samplers:
  - table: users
    limit: all
  - table: audit_log
    limit: empty
",
    )?;
    assert!(plan.tables.contains_key("audit_log"), "the plan reaches it");
    assert!(
        plan.tables["audit_log"].samplers.is_empty(),
        "no sampler runs"
    );
    assert!(!plan.tables["audit_log"].full, "it keeps no row");
    assert!(!plan.describe(Dialect::MySql).contains("FROM `audit_log`"));
    assert!(plan.warnings().is_empty(), "{:?}", plan.warnings());
    Ok(())
}

fn warnings(yaml: &str) -> Result<Vec<String>> {
    Ok(plan(yaml)?.warnings())
}

#[test]
fn warns_about_deps_on_a_table_that_keeps_every_row() -> Result<()> {
    let tips = warnings(
        "samplers:\n  - table: countries\n    limit: all\n  - table: users\n    limit: 10\n    \
             deps:\n      country_id: countries.id\n",
    )?;
    assert_eq!(
        tips,
        [
            "config sampler #2 (users): deps users.country_id -> countries.id is not needed, since \
              config sampler #1 (countries) keeps every row of countries"
        ]
    );
    Ok(())
}

#[test]
fn a_sampler_beside_one_that_keeps_every_row_does_not_run() -> Result<()> {
    let plan = plan(
        "samplers:\n  - table: users\n    limit: all\n  - table: users\n    where: admin = 1\n    \
             limit: all\n",
    )?;
    assert_eq!(
        plan.tables["users"].samplers,
        [SamplerId::new(0)],
        "only the full one runs"
    );
    assert!(plan.notes[1].redundant);
    assert!(
        !plan.tables["users"].dedupe,
        "one sampler can't repeat a row"
    );
    Ok(())
}

#[test]
fn a_self_reference_beside_a_full_sampler_is_no_cycle() -> Result<()> {
    let plan = plan(
        "samplers:\n  - table: categories\n    limit: all\n  - table: categories\n    of:\n      \
             parent_id: categories.id\n",
    )?;
    assert!(plan.notes[1].redundant);
    assert!(
        plan.cycles.is_empty(),
        "every category is read once, with no rounds"
    );
    Ok(())
}

#[test]
fn a_named_sampler_beside_a_full_one_still_runs() -> Result<()> {
    let plan = plan(
        "samplers:\n  - table: users\n    limit: all\n  - table: users\n    name: admins\n    \
             where: admin = 1\n    limit: all\n  - table: phones\n    of:\n      user_id: admins.id\n",
    )?;
    assert_eq!(
        plan.tables["users"].samplers,
        [SamplerId::new(0), SamplerId::new(1)],
        "phones follow its rows"
    );
    assert!(!plan.notes[1].redundant);
    Ok(())
}

#[test]
fn a_limit_with_since_makes_others_redundant_only_when_since_is_ever() -> Result<()> {
    let yaml = "samplers:\n  - table: users\n    limit: { since: created_at }\n  - table: users\n    \
                    limit: 5\n";
    assert_eq!(
        plan_since(yaml, "2 weeks")?.tables["users"].samplers,
        [SamplerId::new(0), SamplerId::new(1)]
    );
    assert_eq!(
        plan_since(yaml, "ever")?.tables["users"].samplers,
        [SamplerId::new(0)]
    );
    Ok(())
}

#[test]
fn a_redundant_sampler_leaves_no_trace_of_its_of() -> Result<()> {
    let plan = plan(
        "samplers:\n  - table: users\n    limit: all\n  - table: orders\n    limit: 10\n  - table: users\n    \
             of:\n      id: orders.user_id\n",
    )?;
    assert!(plan.notes[2].redundant);
    assert!(
        plan.tables["orders"].keep.is_empty(),
        "nothing reads orders.user_id"
    );
    assert!(plan.tables["orders"].children.is_empty());
    assert!(
        plan.tables["users"].parents.is_empty(),
        "users waits for nothing"
    );
    Ok(())
}

#[test]
fn warns_about_a_sampler_beside_one_that_keeps_every_row() -> Result<()> {
    let tips = warnings(
        "samplers:\n  - table: users\n    limit: all\n  - table: users\n    where: admin = 1\n    limit: all\n",
    )?;
    assert_eq!(
        tips,
        [
            "config sampler #2 (users) adds nothing, since config sampler #1 (users) keeps every row of users"
        ]
    );
    Ok(())
}

#[test]
fn a_redundant_sampler_keeps_its_batch_rows() -> Result<()> {
    let plan = plan(
        "samplers:\n  - table: users\n    limit: all\n  - table: users\n    where: admin = 1\n    \
             limit: all\n    batch_rows: 20\n",
    )?;
    assert_eq!(plan.tables["users"].batch_rows, Some(20));
    Ok(())
}

#[test]
fn a_limit_with_since_is_not_a_full_table() -> Result<()> {
    // Without --since the plan treats it as full, but --since can narrow it.
    let tips = warnings(
        "samplers:\n  - table: orders\n    limit: { since: created_at }\n  - table: items\n    \
             limit: 5\n    deps:\n      order_id: orders.id\n  - table: orders\n    limit: 3\n",
    )?;
    assert!(tips.is_empty(), "{tips:?}");
    Ok(())
}

#[test]
fn a_dep_on_a_full_table_adds_no_sampler_and_keeps_nothing() -> Result<()> {
    let plan = plan(
        "samplers:\n  - table: countries\n    limit: all\n  - table: users\n    limit: 10\n    deps:\n      \
             country_id: countries.id\n",
    )?;
    assert_eq!(plan.samplers.len(), 2, "no sampler is pulled in");
    assert!(plan.tables["countries"].keep.is_empty());
    Ok(())
}

#[test]
fn a_named_sampler_beside_a_full_one_is_no_tip() -> Result<()> {
    // It still runs: the `of` below follows its rows.
    let tips = warnings(
        "samplers:\n  - table: users\n    limit: all\n  - table: users\n    name: admins\n    \
             where: admin = 1\n    limit: all\n  - table: phones\n    of:\n      user_id: admins.id\n",
    )?;
    assert!(tips.is_empty(), "{tips:?}");
    Ok(())
}

#[test]
fn a_tidy_config_has_no_warnings() -> Result<()> {
    assert!(warnings(TIMED)?.is_empty());
    Ok(())
}

const TIMED: &str = r#"
samplers:
  - table: countries
    limit: all
  - table: users
    limit: { since: [created_at, updated_at] }
    of:
      country_id: countries.id
  - table: orders
    limit: { since: created_at }
    of:
      user_id: users.id
"#;

#[test]
fn applies_since_to_samplers_with_a_since_limit() -> Result<()> {
    let plan = plan_since(TIMED, "2 weeks")?;
    assert_eq!(plan.time_filter(SamplerId::new(0), Dialect::MySql), None);
    assert_eq!(
        plan.time_filter(SamplerId::new(1), Dialect::MySql)
            .as_deref(),
        Some(
            "(`created_at` >= CURDATE() - INTERVAL 2 WEEK OR `updated_at` >= CURDATE() - INTERVAL 2 WEEK)"
        )
    );
    assert_eq!(
        plan.time_filter(SamplerId::new(2), Dialect::MySql)
            .as_deref(),
        Some("`created_at` >= CURDATE() - INTERVAL 2 WEEK")
    );
    plan.check_since()
}

#[test]
fn leaves_the_configured_samplers_as_they_were() -> Result<()> {
    let config: Config = TIMED.parse()?;
    let since: Since = "2 weeks".parse().map_err(anyhow::Error::msg)?;
    let plan = Plan::try_new(config.clone(), Some(since))?;
    assert_eq!(
        plan.samplers, config.samplers,
        "--since lives in the plan, not in the samplers"
    );
    Ok(())
}

#[test]
fn a_time_limited_table_is_not_full() -> Result<()> {
    let yaml = "samplers:\n  - table: events\n    limit: { since: created_at }\n";
    assert!(
        !plan_since(yaml, "1 week")?.tables["events"].full,
        "--since 1 week drops older events"
    );
    assert!(
        plan_since(yaml, "ever")?.tables["events"].full,
        "--since ever keeps every event"
    );
    Ok(())
}

#[test]
fn since_ever_keeps_every_row() -> Result<()> {
    let plan = plan_since(TIMED, "ever")?;
    let filters: Vec<Option<String>> = (0..plan.samplers.len())
        .map(|index| plan.time_filter(SamplerId::new(index), Dialect::MySql))
        .collect();
    assert!(
        filters.iter().all(|filter| filter.is_none()),
        "--since ever needs no time filter: {filters:?}"
    );
    plan.check_since()
}

#[test]
fn requires_since_when_a_sampler_has_a_since_limit() -> Result<()> {
    let error = plan(TIMED)?
        .check_since()
        .expect_err("TIMED has time columns and no --since")
        .to_string();
    assert!(
        error.contains("2 sampler(s) have a limit with since"),
        "{error}"
    );
    assert!(error.contains("config sampler #2 (users)"), "{error}");
    assert!(error.contains("--since ever"), "{error}");

    plan(SHOP)?.check_since()
}

#[test]
fn says_how_many_cycles_there_are_and_how_many_tables_they_hold() -> Result<()> {
    let described = plan_since(PROJECTS, "2 weeks")?.describe(Dialect::MySql);
    assert!(described.contains("cycles: 1 (2 tables)\n"), "{described}");

    let plain = plan_since(TIMED, "2 weeks")?.describe(Dialect::MySql);
    assert!(!plain.contains("cycles"), "no cycle, no line: {plain}");
    Ok(())
}

#[test]
fn describes_the_plan() -> Result<()> {
    let described = plan_since(TIMED, "2 weeks")?.describe(Dialect::MySql);
    assert!(
        described.contains("3 tables, 3 samplers, 2 with a since"),
        "{described}"
    );
    assert!(
        described.contains("--since 2 weeks: limits 2 samplers"),
        "{described}"
    );
    assert!(
        described.contains("users  (after countries; keeps id)"),
        "{described}"
    );
    assert!(
        described.contains(
            "SELECT * FROM `orders` WHERE `created_at` >= CURDATE() - INTERVAL 2 WEEK \
                 AND `user_id` IN (<users.id>)"
        ),
        "{described}"
    );
    assert!(
        described.contains("`country_id` IS NOT NULL"),
        "{described}"
    );

    let unset = plan(TIMED)?.describe(Dialect::MySql);
    assert!(unset.contains("a run would refuse to start"), "{unset}");
    Ok(())
}

#[test]
fn explain_queries_are_those_that_need_no_values_as_the_run_sends_them() -> Result<()> {
    let plan = plan_since(TIMED, "2 weeks")?;

    let explainable = plan.explain_queries(Dialect::MySql);

    let queries: Vec<(&str, String)> = explainable
        .queries
        .iter()
        .map(|query| {
            (
                query.origin.as_str(),
                String::from_utf8_lossy(&query.sql).into_owned(),
            )
        })
        .collect();
    assert_eq!(
        queries,
        [
            (
                "config sampler #1 (countries)",
                "SELECT * FROM `countries`".to_string()
            ),
            (
                "config sampler #2 (users)",
                "SELECT * FROM `users` WHERE (`created_at` >= CURDATE() - INTERVAL 2 WEEK \
                     OR `updated_at` >= CURDATE() - INTERVAL 2 WEEK) AND `country_id` IS NOT NULL"
                    .to_string()
            ),
        ]
    );
    assert_eq!(explainable.needing_values, 1, "orders waits for users.id");
    Ok(())
}

#[test]
fn explain_queries_keep_the_limit_a_run_adds() -> Result<()> {
    let explainable = plan(SHOP)?.explain_queries(Dialect::MySql);

    let sql: Vec<String> = explainable
        .queries
        .iter()
        .map(|query| String::from_utf8_lossy(&query.sql).into_owned())
        .collect();
    assert!(
        sql.iter()
            .any(|sql| sql.ends_with("`country_id` IS NOT NULL ORDER BY id DESC LIMIT 100")),
        "{sql:?}"
    );
    Ok(())
}

#[test]
fn describes_queries_as_the_source_runs_them() -> Result<()> {
    let described = plan_since(TIMED, "2 weeks")?.describe(Dialect::Postgres);
    assert!(
        described.contains(
            "SELECT * FROM \"orders\" WHERE \"created_at\" >= CURRENT_DATE - INTERVAL '2 WEEK' \
                 AND \"user_id\" IN (<users.id>)"
        ),
        "{described}"
    );
    Ok(())
}

const SHOP: &str = r#"
samplers:
  - table: countries
    limit: all
  - table: users
    order_by: id DESC
    limit: 100
    of:
      country_id: countries.id
  - table: users
    limit: all
    where: admin = 1
  - table: phones
    of:
      user_id: users.id
  - table: orders
    of:
      user_id: users.id
  - table: line_items
    of:
      order_id: orders.id
"#;

#[test]
fn orders_parents_before_children() -> Result<()> {
    let plan = plan(SHOP)?;

    assert_eq!(plan.order.len(), 5);
    for (parent, child) in [
        ("countries", "users"),
        ("users", "phones"),
        ("users", "orders"),
        ("orders", "line_items"),
    ] {
        assert!(
            position(&plan, parent)? < position(&plan, child)?,
            "{parent} must run before {child}: {:?}",
            plan.order
        );
    }
    Ok(())
}

#[test]
fn tracks_kept_columns_full_tables_and_dedupe() -> Result<()> {
    let plan = plan(SHOP)?;

    assert_eq!(
        plan.tables["users"].keep,
        BTreeSet::from([Columns::from("id")])
    );
    assert_eq!(
        plan.tables["orders"].keep,
        BTreeSet::from([Columns::from("id")])
    );
    assert!(
        plan.tables["phones"].keep.is_empty(),
        "nothing depends on phones, yet it keeps {:?}",
        plan.tables["phones"].keep
    );

    assert!(
        plan.tables["countries"].full,
        "countries' only sampler keeps every row"
    );
    assert!(
        !plan.tables["users"].full,
        "neither users sampler keeps every row"
    );

    assert!(
        plan.tables["users"].dedupe,
        "users has two samplers that can return the same row"
    );
    assert!(
        !plan.tables["orders"].dedupe,
        "orders has one sampler and no cycle"
    );
    Ok(())
}

#[test]
fn knows_which_columns_references_follow() -> Result<()> {
    let plan = plan(
        r#"
samplers:
  - table: written_off_projects
    limit: all
    name: recent_write_offs
    where: created_at > '2024-01-01'
  - table: projects
    of:
      id: recent_write_offs.project_id
  - table: orders
    limit: all
    deps:
      user_id: users.id
  - table: countries
    limit: all
  - table: addresses
    limit: all
    deps:
      country_code: countries.code
"#,
    )?;
    let references = |table: &str| -> Vec<String> {
        plan.references(table)
            .into_iter()
            .map(str::to_string)
            .collect()
    };
    // Followed by a child through a named sampler, by the child's own `of`, by `deps` from
    // the child's side, and on the parent's side.
    assert_eq!(references("written_off_projects"), ["project_id"]);
    assert_eq!(references("projects"), ["id"]);
    assert_eq!(references("orders"), ["user_id"]);
    assert_eq!(references("users"), ["id"]);
    // countries takes every row, so the dep pulls nothing in, but it's still a reference.
    assert_eq!(references("addresses"), ["country_code"]);
    assert_eq!(references("countries"), ["code"]);
    Ok(())
}

#[test]
fn rejects_sanitize_rules_for_tables_nothing_extracts() {
    let error = plan(
            "samplers:\n  - table: users\n    limit: all\nsanitize:\n  tables:\n    user:\n      email: null\n",
        )
        .expect_err("no sampler extracts `user`");
    assert_eq!(
        error.to_string(),
        "config: sanitize.tables.user names a table no sampler extracts"
    );
}

#[test]
fn describes_sanitize_rules() -> Result<()> {
    let described = plan(
        r#"
samplers:
  - table: users
    limit: all
  - table: orders
    limit: all
sanitize:
  columns:
    "*email*": { fake: email }
    ssn: null
  tables:
    users:
      login: { template: "user_{id}" }
      retain_email: keep
"#,
    )?
    .describe(Dialect::MySql);
    assert!(
        described.contains("sanitize: 2 rules for every table, from config\n"),
        "{described}"
    );
    assert!(
        described.contains(
            "users  (every row; sanitizes login: template user_{id}, retain_email: keep)"
        ),
        "{described}"
    );
    assert!(
        described.contains("orders  (every row)\n"),
        "orders has no rules of its own: {described}"
    );

    let plain = plan(SHOP)?.describe(Dialect::MySql);
    assert!(!plain.contains("sanitize"), "{plain}");
    Ok(())
}

#[test]
fn rejects_missing_parents() {
    let error = plan("samplers:\n  - table: phones\n    of:\n      user_id: users.id\n")
        .expect_err("no sampler extracts users");
    assert!(
        error.to_string().contains("no sampler extracts users"),
        "{error}"
    );
}

const PROJECTS: &str = r#"
samplers:
  - table: users
    limit: all
  - table: project_tasks
    limit: { since: updated_at }
  - table: projects
    of:
      id: project_tasks.project_id
  - table: project_tasks
    of:
      project_id: projects.id
  - table: task_notes
    of:
      task_id: project_tasks.id
  - table: projects
    of:
      owner_id: users.id
      id: project_tasks.project_id
"#;

#[test]
fn groups_tables_that_depend_on_each_other() -> Result<()> {
    let plan = plan_since(PROJECTS, "2 weeks")?;

    assert_eq!(plan.cycles, [["project_tasks", "projects"]]);
    assert_eq!(plan.tables["projects"].cycle, Some(CycleId::new(0)));
    assert_eq!(plan.tables["project_tasks"].cycle, Some(CycleId::new(0)));
    assert_eq!(plan.tables["users"].cycle, None);
    assert!(
        plan.tables["project_tasks"].dedupe,
        "a table in a cycle can return the same row in several rounds"
    );

    for (parent, child) in [
        ("users", "projects"),
        ("project_tasks", "task_notes"),
        ("projects", "task_notes"),
    ] {
        assert!(
            position(&plan, parent)? < position(&plan, child)?,
            "{parent} must run before {child}: {:?}",
            plan.order
        );
    }
    Ok(())
}

#[test]
fn knows_which_samplers_run_in_rounds() -> Result<()> {
    let plan = plan_since(PROJECTS, "2 weeks")?;
    assert!(
        !plan.loops(SamplerId::new(1)),
        "the timed project_tasks sampler is a seed"
    );
    assert!(
        plan.loops(SamplerId::new(2)),
        "projects depends on project_tasks in its cycle"
    );
    assert!(
        plan.loops(SamplerId::new(3)),
        "project_tasks depends on projects in its cycle"
    );
    assert!(
        !plan.loops(SamplerId::new(4)),
        "task_notes isn't in the cycle"
    );
    assert_eq!(
        plan.cycle_deps(SamplerId::new(5)),
        [&Columns::from("id")],
        "users.id is outside the cycle"
    );
    Ok(())
}

#[test]
fn a_cycle_needs_no_rounds_when_since_keeps_everything() -> Result<()> {
    // The timed project_tasks sampler keeps every row, so deps on project_tasks need no values.
    let plan = plan_since(PROJECTS, "ever")?;
    assert!(
        plan.tables["project_tasks"].full,
        "--since ever makes the timed project_tasks sampler keep every row"
    );
    assert!(
        !plan.loops(SamplerId::new(2)),
        "projects' only cycle dep allows any value"
    );
    assert!(
        plan.notes[3].redundant,
        "project_tasks keeps every row, so the sampler that follows projects adds nothing"
    );
    assert!(plan.cycles.is_empty(), "so nothing depends on itself");
    Ok(())
}

#[test]
fn plans_self_references() -> Result<()> {
    let plan = plan(
        r#"
samplers:
  - table: employees
    limit: 10
  - table: employees
    of:
      id: employees.manager_id
"#,
    )?;
    assert_eq!(plan.cycles, [["employees"]]);
    assert!(
        !plan.loops(SamplerId::new(0)),
        "the first sampler has no deps"
    );
    assert!(
        plan.loops(SamplerId::new(1)),
        "managers of extracted employees are extracted in rounds"
    );
    Ok(())
}

#[test]
fn a_dep_on_a_full_table_in_the_cycle_does_not_loop() -> Result<()> {
    // Named, so it still runs beside the full sampler.
    let plan = plan(
        r#"
samplers:
  - table: categories
    limit: all
  - table: categories
    name: tree
    of:
      parent_id: categories.id
"#,
    )?;
    assert_eq!(plan.cycles, [["categories"]]);
    assert!(
        !plan.loops(SamplerId::new(1)),
        "every category is extracted, so any parent_id is fine"
    );
    Ok(())
}

#[test]
fn rejects_limits_on_samplers_that_loop() {
    let error = plan(
        r#"
samplers:
  - table: employees
    limit: 10
  - table: employees
    limit: 5
    of:
      id: employees.manager_id
"#,
    )
    .expect_err("the second sampler loops and has a limit");
    assert!(
        error.to_string().contains("a row limit can't be used"),
        "{error}"
    );
    assert!(error.to_string().contains("sampler #2"), "{error}");
}

#[test]
fn describes_cycles() -> Result<()> {
    let described = plan_since(PROJECTS, "2 weeks")?.describe(Dialect::MySql);
    assert!(
        described.contains("projects  (cycle: project_tasks, projects;"),
        "{described}"
    );
    assert!(
        described.contains("sampler #3 (projects)  (in rounds)"),
        "{described}"
    );
    Ok(())
}

const WRITE_OFFS: &str = r#"
samplers:
  - table: written_off_projects
    limit: all
  - table: written_off_projects
    name: recent_write_offs
    limit: { since: updated_at }
  - table: projects
    of:
      id: recent_write_offs.project_id
"#;

#[test]
fn deps_can_name_a_sampler() -> Result<()> {
    let plan = plan_since(WRITE_OFFS, "2 weeks")?;
    assert_eq!(plan.named["recent_write_offs"], SamplerId::new(1));
    assert_eq!(
        plan.named_keep["recent_write_offs"],
        BTreeSet::from([Columns::from("project_id")])
    );
    assert!(
        plan.tables["written_off_projects"].keep.is_empty(),
        "the named sampler keeps the values, not the table: {:?}",
        plan.tables["written_off_projects"].keep
    );
    assert!(
        plan.tables["written_off_projects"].full,
        "the unnamed sampler keeps every write-off"
    );
    assert_eq!(
        plan.tables["projects"].parents,
        BTreeSet::from(["written_off_projects".to_string()])
    );

    // The table keeps every row, but the named sampler doesn't, so its values matter.
    let parent = &plan.samplers[2].of[&Columns::from("id")];
    assert_eq!(plan.parent_table(parent), "written_off_projects");
    assert!(
        !plan.allows_any(SamplerId::new(2), parent),
        "recent_write_offs only keeps recent rows"
    );
    let described = plan.describe(Dialect::MySql);
    assert!(
        described.contains("`id` IN (<recent_write_offs.project_id>)"),
        "{described}"
    );
    Ok(())
}

#[test]
fn a_dep_of_a_full_table_pulls_only_the_rows_it_points_at() -> Result<()> {
    let yaml = "samplers:\n  - table: orders\n    limit: all\n    deps:\n      user_id: users.id\n";
    let described = plan(yaml)?.describe(Dialect::MySql);
    assert!(
        described.contains("`id` IN (<orders.user_id>)"),
        "orders keeps every row, but only the users it points at matter: {described}"
    );
    assert!(
        !described.contains("IS NOT NULL"),
        "IS NOT NULL would copy the whole users table: {described}"
    );
    Ok(())
}

#[test]
fn an_of_on_a_full_parent_still_needs_no_values() -> Result<()> {
    let yaml = "samplers:\n  - table: users\n    limit: all\n  - table: orders\n    of:\n      user_id: users.id\n";
    let described = plan(yaml)?.describe(Dialect::MySql);
    assert!(described.contains("`user_id` IS NOT NULL"), "{described}");
    Ok(())
}

#[test]
fn a_named_sampler_that_keeps_everything_allows_any_value() -> Result<()> {
    let plan = plan_since(WRITE_OFFS, "ever")?;
    assert!(
        plan.allows_any(
            SamplerId::new(2),
            &plan.samplers[2].of[&Columns::from("id")]
        ),
        "--since ever makes recent_write_offs keep every row"
    );
    Ok(())
}

#[test]
fn rejects_bad_names() {
    let clash = "samplers:\n  - table: users\n    limit: all\n  - table: orders\n    limit: all\n    name: users\n";
    let error = plan(clash)
        .expect_err("a sampler can't be named after a table")
        .to_string();
    assert!(error.contains("name `users` is also a table"), "{error}");

    let twice = "samplers:\n  - table: users\n    limit: all\n    name: a\n  - table: orders\n    limit: all\n    name: a\n";
    let error = plan(twice)
        .expect_err("two samplers can't share a name")
        .to_string();
    assert!(error.contains("name `a` is already used"), "{error}");
}

/// The example from the design discussion, as written.
const REFERENCES: &str = r#"
samplers:
  - table: users
    limit: all
    deps:
      territory_id: territories.id
    where: age > 25

  - table: orders
    deps:
      user_id: users.id
    limit: { since: created_at }

  - table: territories
    limit: all
"#;

#[test]
fn composite_deps_pull_in_the_rows_they_point_at() -> Result<()> {
    let plan = plan(
        r#"
samplers:
  - table: memberships
    limit: 10
    deps:
      - { tenant_id: users.tenant_id, user_id: users.id }
"#,
    )?;
    let composite = Columns::new(vec!["tenant_id".to_string(), "id".to_string()]);
    let child = Columns::new(vec!["tenant_id".to_string(), "user_id".to_string()]);

    let pulled = plan.sampler(plan.tables["users"].samplers[0]);
    assert_eq!(
        pulled.origin,
        "pulled in by memberships.(tenant_id, user_id)"
    );
    assert_eq!(
        pulled.of[&composite].to_string(),
        "memberships.(tenant_id, user_id)"
    );
    assert_eq!(plan.tables["memberships"].keep, BTreeSet::from([child]));
    assert_eq!(
        plan.references("users"),
        BTreeSet::from(["id", "tenant_id"]),
        "sanitizing either column would break the reference"
    );
    assert_eq!(
        plan.references("memberships"),
        BTreeSet::from(["tenant_id", "user_id"])
    );
    let described = plan.describe(Dialect::MySql);
    assert!(
        described.contains("(`tenant_id`, `id`) IN (<memberships.(tenant_id, user_id)>)"),
        "{described}"
    );
    assert!(
        described.contains("keeps (tenant_id, user_id)"),
        "{described}"
    );
    Ok(())
}

#[test]
fn composite_and_single_references_to_one_table_stay_apart() -> Result<()> {
    let plan = plan(
        r#"
samplers:
  - table: tasks
    limit: all
    deps:
      - { tenant_id: users.tenant_id, user_id: users.id }
      - { created_by: users.id }
"#,
    )?;
    assert_eq!(
        plan.tables["users"].samplers.len(),
        2,
        "one pull for each reference"
    );
    Ok(())
}

fn key(name: &str, table: &str, columns: &[&str], parent: &str, to: &[&str]) -> ForeignKey {
    let columns_of =
        |names: &[&str]| Columns::new(names.iter().map(|name| name.to_string()).collect());
    ForeignKey {
        name: name.to_string(),
        table: table.to_string(),
        columns: columns_of(columns),
        parent: ColumnRef {
            table: parent.to_string(),
            columns: columns_of(to),
        },
    }
}

fn plan_with(yaml: &str, keys: &[ForeignKey]) -> Result<Plan> {
    Plan::try_new_with_foreign_keys(yaml.parse()?, None, keys)
}

/// The tables of `plan` that have rows, with the samplers' origins that bring them.
fn pulls_of<'a>(plan: &'a Plan, table: &str) -> Vec<&'a str> {
    plan.tables[table]
        .samplers
        .iter()
        .map(|&index| plan.sampler(index).origin.as_str())
        .collect()
}

const ORDERS: &str = "samplers:\n  - table: orders\n    where: id < 5\n    limit: all\n";

#[test]
fn foreign_keys_pull_in_the_rows_they_point_at_all_the_way_up() -> Result<()> {
    let keys = [
        key("orders_user_fk", "orders", &["user_id"], "users", &["id"]),
        key(
            "users_territory_fk",
            "users",
            &["territory_id"],
            "territories",
            &["id"],
        ),
        key(
            "invoices_customer_fk",
            "invoices",
            &["customer_id"],
            "customers",
            &["id"],
        ),
    ];
    let plan = plan_with(ORDERS, &keys)?;

    assert_eq!(
        plan.tables.keys().map(String::as_str).collect::<Vec<_>>(),
        ["orders", "territories", "users"],
        "invoices and customers aren't reached from orders"
    );
    assert_eq!(
        pulls_of(&plan, "users"),
        ["pulled in by foreign key orders_user_fk"]
    );
    assert_eq!(
        pulls_of(&plan, "territories"),
        ["pulled in by foreign key users_territory_fk"]
    );
    assert_eq!(
        plan.tables["orders"].keep,
        BTreeSet::from([Columns::from("user_id")])
    );
    assert!(
        plan.order.iter().position(|table| table == "territories")
            > plan.order.iter().position(|table| table == "users"),
        "parents run first: {:?}",
        plan.order
    );
    Ok(())
}

#[test]
fn declared_deps_add_to_foreign_keys() -> Result<()> {
    let keys = [key(
        "orders_user_fk",
        "orders",
        &["user_id"],
        "users",
        &["id"],
    )];
    let yaml = format!("{ORDERS}    deps:\n      created_by: staff.id\n");
    let plan = plan_with(&yaml, &keys)?;

    assert_eq!(
        pulls_of(&plan, "users"),
        ["pulled in by foreign key orders_user_fk"]
    );
    assert_eq!(pulls_of(&plan, "staff"), ["pulled in by orders.created_by"]);
    Ok(())
}

#[test]
fn a_dep_that_agrees_with_a_foreign_key_pulls_once() -> Result<()> {
    let keys = [key(
        "orders_user_fk",
        "orders",
        &["user_id"],
        "users",
        &["id"],
    )];
    let yaml = format!("{ORDERS}    deps:\n      user_id: users.id\n");
    let plan = plan_with(&yaml, &keys)?;

    assert_eq!(
        pulls_of(&plan, "users"),
        ["pulled in by orders.user_id"],
        "the declared dep and the key are the same reference"
    );
    Ok(())
}

#[test]
fn a_dep_that_disagrees_with_a_foreign_key_is_an_error() {
    let keys = [key(
        "orders_user_fk",
        "orders",
        &["user_id"],
        "users",
        &["id"],
    )];
    let yaml = format!("{ORDERS}    deps:\n      user_id: accounts.id\n");
    let error = plan_with(&yaml, &keys).expect_err("the dep and the key disagree");
    assert_eq!(
        error.to_string(),
        "config sampler #1 (orders): orders.user_id points at accounts.id, but foreign key \
             orders_user_fk says it points at users.id"
    );
}

#[test]
fn a_composite_foreign_key_is_a_composite_dep() -> Result<()> {
    let keys = [key(
        "memberships_user_fk",
        "memberships",
        &["tenant_id", "user_id"],
        "users",
        &["tenant_id", "id"],
    )];
    let plan = plan_with(
        "samplers:\n  - table: memberships\n    where: id < 5\n    limit: all\n",
        &keys,
    )?;

    let pulled = plan.sampler(plan.tables["users"].samplers[0]);
    assert_eq!(
        pulled.origin,
        "pulled in by foreign key memberships_user_fk"
    );
    let described = plan.describe(Dialect::MySql);
    assert!(
        described.contains("(`tenant_id`, `id`) IN (<memberships.(tenant_id, user_id)>)"),
        "{described}"
    );
    Ok(())
}

#[test]
fn two_keys_on_one_column_pull_both_parents() -> Result<()> {
    let keys = [
        key("orders_user_fk", "orders", &["owner_id"], "users", &["id"]),
        key(
            "orders_account_fk",
            "orders",
            &["owner_id"],
            "accounts",
            &["id"],
        ),
    ];
    let plan = plan_with(ORDERS, &keys)?;
    assert_eq!(pulls_of(&plan, "users").len(), 1);
    assert_eq!(pulls_of(&plan, "accounts").len(), 1);
    Ok(())
}

#[test]
fn a_table_that_keeps_every_row_is_not_pulled_again() -> Result<()> {
    let keys = [key(
        "orders_user_fk",
        "orders",
        &["user_id"],
        "users",
        &["id"],
    )];
    let yaml = format!("{ORDERS}  - table: users\n    limit: all\n");
    let plan = plan_with(&yaml, &keys)?;
    assert_eq!(pulls_of(&plan, "users").len(), 1, "only its own sampler");
    Ok(())
}

#[test]
fn a_foreign_key_that_pulls_nothing_in_is_still_a_reference() -> Result<()> {
    let keys = [key(
        "invites_account_fk",
        "invites",
        &["account_email"],
        "users",
        &["email"],
    )];
    let yaml = "samplers:\n  - table: users\n    limit: all\n  - table: invites\n    limit: all\n";
    let plan = plan_with(yaml, &keys)?;

    assert_eq!(pulls_of(&plan, "users").len(), 1, "only its own sampler");
    assert_eq!(
        plan.references("invites"),
        BTreeSet::from(["account_email"]),
        "sanitizing the key's column would break the reference"
    );
    assert_eq!(
        plan.references("users"),
        BTreeSet::from(["email"]),
        "and so would sanitizing the column it points at"
    );
    Ok(())
}

#[test]
fn a_foreign_key_to_its_own_table_makes_a_cycle() -> Result<()> {
    let keys = [key(
        "manager_fk",
        "employees",
        &["manager_id"],
        "employees",
        &["id"],
    )];
    let plan = plan_with(
        "samplers:\n  - table: employees\n    where: id = 40\n    limit: all\n",
        &keys,
    )?;
    assert_eq!(plan.cycles, [["employees".to_string()]]);
    Ok(())
}

#[test]
fn without_foreign_keys_the_plan_is_the_declared_one() -> Result<()> {
    let keys = [key(
        "orders_user_fk",
        "orders",
        &["user_id"],
        "users",
        &["id"],
    )];
    let with = plan_with(ORDERS, &[])?;
    assert_eq!(with, plan(ORDERS)?, "no keys, nothing added");
    assert_ne!(with, plan_with(ORDERS, &keys)?);
    Ok(())
}

#[test]
fn deps_pull_in_the_rows_they_point_at() -> Result<()> {
    let plan = plan_since(REFERENCES, "2 weeks")?;

    // users: its own sampler, plus one for the users the orders point at.
    let users: Vec<&Sampler> = plan.tables["users"]
        .samplers
        .iter()
        .map(|&index| plan.sampler(index))
        .collect();
    assert_eq!(users.len(), 2);
    assert_eq!(users[0].filter.as_deref(), Some("age > 25"));
    assert!(
        users[0].of.is_empty(),
        "deps don't narrow the users sampler"
    );
    assert_eq!(users[1].origin, "pulled in by orders.user_id");
    assert_eq!(
        users[1].of[&Columns::from("id")].to_string(),
        "orders.user_id"
    );

    // orders: only its time window; it runs before the users it points at.
    let orders_index = plan.tables["orders"].samplers[0];
    let orders = plan.sampler(orders_index);
    assert!(
        orders.of.is_empty(),
        "deps don't narrow the orders sampler: {:?}",
        orders.of
    );
    assert!(
        plan.time_filter(orders_index, Dialect::MySql).is_some(),
        "orders has a since and --since is given"
    );
    assert_eq!(
        plan.tables["orders"].keep,
        BTreeSet::from([Columns::from("user_id")])
    );
    assert!(
        position(&plan, "orders")? < position(&plan, "users")?,
        "orders must run before the users they pull in: {:?}",
        plan.order
    );

    // territories keeps every row, so nothing needs pulling there.
    assert_eq!(plan.tables["territories"].samplers.len(), 1);
    assert!(
        plan.cycles.is_empty(),
        "nothing depends on itself: {:?}",
        plan.cycles
    );
    Ok(())
}

#[test]
fn a_referenced_table_needs_no_sampler_of_its_own() -> Result<()> {
    let plan = plan_since(
        "samplers:\n  - table: orders\n    limit: { since: created_at }\n    deps:\n      user_id: users.id\n",
        "1 week",
    )?;
    assert_eq!(plan.tables["users"].samplers.len(), 1);
    assert!(
        !plan.tables["users"].full,
        "the pulled users sampler only keeps users that orders point at"
    );
    Ok(())
}

const INVOICES: &str = r#"
samplers:
  - table: invoices
    deps:
      customer_id: customers.id
  - table: orders
    limit: all
    deps:
      invoice_id: invoices.id
"#;

#[test]
fn a_sampler_with_only_deps_takes_no_rows_but_its_deps_still_pull() -> Result<()> {
    let plan = plan(INVOICES)?;

    // Orders pull the invoices they point at; the declared invoices sampler never runs.
    assert_eq!(
        plan.tables["invoices"].samplers.len(),
        1,
        "only the sampler pulled in by orders.invoice_id runs"
    );
    let pulled = plan.sampler(plan.tables["invoices"].samplers[0]);
    assert_eq!(pulled.origin, "pulled in by orders.invoice_id");
    assert!(
        !plan.tables["invoices"].full,
        "invoices keeps no rows of its own"
    );
    // Those invoices bring their customers.
    assert_eq!(plan.tables["customers"].samplers.len(), 1);
    assert_eq!(
        plan.sampler(plan.tables["customers"].samplers[0]).origin,
        "pulled in by invoices.customer_id"
    );
    Ok(())
}

#[test]
fn a_table_with_only_a_deps_sampler_has_no_rows() -> Result<()> {
    let plan =
        plan("samplers:\n  - table: invoices\n    deps:\n      customer_id: customers.id\n")?;

    assert!(
        plan.tables["invoices"].samplers.is_empty(),
        "nothing runs for invoices: {:?}",
        plan.tables["invoices"]
    );
    assert!(!plan.tables["invoices"].full);
    let described = plan.describe(Dialect::MySql);
    assert!(
        described.contains("invoices  (keeps customer_id; no rows)"),
        "{described}"
    );
    Ok(())
}

#[test]
fn deps_of_a_sampler_that_takes_no_rows_are_references() -> Result<()> {
    let plan =
        plan("samplers:\n  - table: invoices\n    deps:\n      customer_id: customers.id\n")?;

    assert_eq!(
        plan.references("invoices"),
        BTreeSet::from(["customer_id"]),
        "sanitizing customer_id would break the reference"
    );
    Ok(())
}

#[test]
fn a_row_cap_and_since_combine_into_one_query() -> Result<()> {
    let plan = plan_since(
        "samplers:\n  - table: events\n    order_by: id DESC\n    limit:\n      rows: 100\n      since: created_at\n",
        "2 weeks",
    )?;

    let described = plan.describe(Dialect::MySql);
    assert!(
        described.contains(
            "SELECT * FROM `events` WHERE `created_at` >= CURDATE() - INTERVAL 2 WEEK \
                 ORDER BY id DESC LIMIT 100"
        ),
        "{described}"
    );
    assert!(!plan.tables["events"].full);
    Ok(())
}

#[test]
fn since_limits_are_fine_in_a_cycle_but_row_caps_are_not() -> Result<()> {
    let cycle = |limit: &str| {
        plan(&format!(
            "samplers:\n  - table: employees\n    where: id = 40\n    limit: all\n  - table: employees\n    limit: {limit}\n    of:\n      id: employees.manager_id\n"
        ))
    };

    let planned = cycle("{ since: updated_at }")?;
    assert!(
        planned.loops(SamplerId::new(1)),
        "the second sampler runs in rounds"
    );
    let error =
        cycle("{ rows: 5, since: updated_at }").expect_err("a row cap can't hold across rounds");
    assert!(
        error.to_string().contains("a row limit can't be used"),
        "{error}"
    );
    Ok(())
}

#[test]
fn deps_on_a_table_that_points_at_itself_form_a_cycle() -> Result<()> {
    let plan = plan(
        "samplers:\n  - table: employees\n    limit: all\n    where: id = 40\n    deps:\n      manager_id: employees.id\n",
    )?;
    assert_eq!(plan.cycles, [["employees"]]);
    assert!(
        plan.loops(SamplerId::new(1)),
        "the pull follows managers of pulled managers"
    );
    Ok(())
}

#[test]
fn rejects_deps_on_sampler_names_and_conflicting_deps() {
    let named = "samplers:\n  - table: users\n    limit: all\n    name: adults\n  - table: orders\n    limit: all\n    deps:\n      user_id: adults.id\n";
    let error = plan(named)
        .expect_err("deps can't point at a sampler name")
        .to_string();
    assert!(error.contains("Use `of`"), "{error}");

    let conflict = "samplers:\n  - table: orders\n    limit: all\n    deps:\n      user_id: users.id\n  - table: orders\n    limit: all\n    where: total > 0\n    deps:\n      user_id: people.id\n";
    let error = plan(conflict)
        .expect_err("orders.user_id can't point at two tables")
        .to_string();
    assert!(
        error.contains("orders.user_id points at people.id"),
        "{error}"
    );
}

#[test]
fn a_table_takes_its_batch_size_from_any_of_its_samplers() -> Result<()> {
    let plan = plan(
        "samplers:\n  - table: users\n    limit: 10\n    order_by: id DESC\n  - table: users\n    where: admin = 1\n    limit: all\n    batch_rows: 20\n  - table: orders\n    limit: all\n    deps:\n      user_id: users.id\n",
    )?;
    assert_eq!(plan.tables["users"].batch_rows, Some(20));
    assert_eq!(plan.tables["orders"].batch_rows, None);
    Ok(())
}

#[test]
fn a_batch_size_on_a_sampler_that_only_declares_deps_still_counts() -> Result<()> {
    let plan = plan(
        "samplers:\n  - table: users\n    limit: all\n  - table: users\n    batch_rows: 5\n    deps:\n      country_id: countries.id\n  - table: countries\n    limit: all\n",
    )?;
    assert_eq!(plan.tables["users"].batch_rows, Some(5));
    Ok(())
}

#[test]
fn rejects_two_different_batch_sizes_for_one_table() {
    let error = plan(
            "samplers:\n  - table: users\n    limit: 10\n    batch_rows: 20\n  - table: users\n    limit: all\n    batch_rows: 30\n",
        )
        .expect_err("a table has one batch size")
        .to_string();
    assert_eq!(
        error,
        "config sampler #2 (users): batch_rows is 30, but config sampler #1 (users) says 20"
    );
    plan("samplers:\n  - table: users\n    limit: 10\n    batch_rows: 20\n  - table: users\n    limit: all\n    batch_rows: 20\n")
            .expect("the same size twice is no conflict");
}
