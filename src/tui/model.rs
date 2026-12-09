//! What the display knows about a plan before the run starts: which tables it has, in what order,
//! and what each sampler waits on.

use crate::plan::{CycleId, Plan, SamplerId};

/// The tables and samplers of a plan, ready to show.
#[derive(Debug, Clone, Default)]
pub struct Model {
    /// In the plan's order: parents before their children.
    pub tables: Vec<TableInfo>,
    /// By index into `Plan::samplers`.
    pub samplers: Vec<SamplerInfo>,
    /// Each group of tables that depend on each other, by name.
    pub cycles: Vec<Vec<String>>,
}

#[derive(Debug, Clone, Default)]
pub struct TableInfo {
    pub name: String,
    /// Its samplers that take rows, which also index `Model::samplers`.
    pub samplers: Vec<SamplerId>,
    pub parents: Vec<String>,
    pub children: Vec<String>,
    /// The group this table depends on itself through, which also indexes `Model::cycles`.
    pub cycle: Option<CycleId>,
}

#[derive(Debug, Clone, Default)]
pub struct SamplerInfo {
    pub origin: String,
    /// The table it reads.
    pub table: String,
    /// The tables whose rows it needs before it can start.
    pub waits_on: Vec<String>,
}

impl Model {
    /// Describes `plan`.
    #[must_use]
    pub fn from_plan(plan: &Plan) -> Self {
        let samplers: Vec<SamplerInfo> = plan
            .samplers
            .iter()
            .map(|sampler| {
                let mut waits_on: Vec<String> = Vec::new();
                for parent in sampler.of.values() {
                    let table = plan.parent_table(parent);
                    // A table that follows itself doesn't wait on itself.
                    if table != sampler.table && !waits_on.iter().any(|known| known == table) {
                        waits_on.push(table.to_string());
                    }
                }
                SamplerInfo {
                    origin: sampler.origin.clone(),
                    table: sampler.table.clone(),
                    waits_on,
                }
            })
            .collect();
        let tables: Vec<TableInfo> = plan
            .order
            .iter()
            .map(|name| {
                let table = &plan.tables[name];
                TableInfo {
                    name: name.clone(),
                    samplers: table.samplers.clone(),
                    parents: table.parents.iter().cloned().collect(),
                    children: table.children.iter().cloned().collect(),
                    cycle: table.cycle,
                }
            })
            .collect();
        Self {
            tables,
            samplers,
            cycles: plan.cycles.clone(),
        }
    }

    /// Returns the samplers that take rows, which is what progress counts.
    #[must_use]
    pub fn extracting(&self) -> Vec<SamplerId> {
        self.tables
            .iter()
            .flat_map(|table| table.samplers.iter().copied())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn describes_tables_in_plan_order_with_what_their_samplers_wait_on() -> anyhow::Result<()> {
        let config: Config = "
samplers:
  - table: users
    limit: all
  - table: orders
    of:
      user_id: users.id
"
        .parse()?;
        let plan = Plan::try_new(config, None)?;

        let model = Model::from_plan(&plan);

        let names: Vec<&str> = model
            .tables
            .iter()
            .map(|table| table.name.as_str())
            .collect();
        assert_eq!(names, ["users", "orders"], "parents come first");
        let orders = &model.tables[1];
        assert_eq!(orders.parents, ["users"]);
        assert_eq!(model.tables[0].children, ["orders"]);
        assert_eq!(orders.samplers.len(), 1);
        let sampler = &model.samplers[orders.samplers[0].index()];
        assert_eq!(sampler.waits_on, ["users"]);
        assert!(
            sampler.origin.contains("orders"),
            "origin: {}",
            sampler.origin
        );
        assert_eq!(sampler.table, "orders", "the table its queries read");
        assert_eq!(model.extracting().len(), 2);
        Ok(())
    }

    #[test]
    fn knows_which_tables_share_a_cycle() -> anyhow::Result<()> {
        let config: Config = "
samplers:
  - table: users
    limit: all
  - table: employees
    limit: all
    where: id = 40
    deps:
      manager_id: employees.id
"
        .parse()?;
        let plan = Plan::try_new(config, None)?;

        let model = Model::from_plan(&plan);

        assert_eq!(model.cycles, [["employees"]]);
        let cycle_of = |name: &str| {
            model
                .tables
                .iter()
                .find(|table| table.name == name)
                .map(|table| table.cycle)
        };
        assert_eq!(cycle_of("employees"), Some(Some(CycleId::new(0))));
        assert_eq!(cycle_of("users"), Some(None));
        Ok(())
    }
}
