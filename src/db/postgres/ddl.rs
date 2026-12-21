//! The statements that make a sample's tables on Postgres, from what its catalogs say of each.
//! A table is several statements: its `CREATE TABLE`, then its indexes, constraints and
//! triggers, and its foreign keys once every table exists, since tables reference each other.
//!
//! They all run before the rows. Rows go in under `session_replication_role = replica`, as the
//! file header sets it, so no foreign key is checked and no trigger made here fires on them.

use super::syntax::Postgres;
use crate::db::dialect::Syntax;
use crate::schema::{KeyDefinition, TableDefinition, TriggerDefinition};

/// The temporary table that lists the tables [`create_missing_tables`] made, so that only those
/// get foreign keys. A session's own, so two loads never share it.
const CREATED: &str = "pg_temp.\"_tapas_created\"";

/// Returns the statements that create the tables of `definitions`, none of which exists.
pub(crate) fn create_tables(definitions: &[TableDefinition]) -> Vec<String> {
    let mut statements = Vec::new();
    for table in definitions {
        statements.push(table.create.clone());
        statements.extend(table.additions.iter().cloned());
        let triggers = table.triggers.iter();
        statements.extend(triggers.map(|trigger| block(&trigger_step(table, trigger))));
    }
    for table in definitions {
        for key in &table.foreign_keys {
            statements.push(match key_step(definitions, table, key) {
                KeyStep::Add(statement) => statement.to_string(),
                KeyStep::AddOrWarn(step) => block(&step),
            });
        }
    }
    statements
}

/// Returns the statements that create the tables of `definitions` that don't exist, and leave
/// the others as they are: a table that exists gets no index, constraint, trigger or foreign key.
/// Postgres has no `IF NOT EXISTS` for most of those, and a foreign key is added long after its
/// table, so each table is made in a block that notes it in [`CREATED`].
pub(crate) fn create_missing_tables(definitions: &[TableDefinition]) -> Vec<String> {
    if definitions.is_empty() {
        return Vec::new();
    }
    let mut statements = vec![
        format!("DROP TABLE IF EXISTS {CREATED}"),
        format!("CREATE TABLE {CREATED} (name text)"),
    ];
    for table in definitions {
        let name = text(&table.table);
        let mut steps = format!(
            "BEGIN IF NOT EXISTS (SELECT FROM pg_class WHERE relname = {name} \
             AND relnamespace = current_schema()::regnamespace) THEN\n{};\n",
            table.create
        );
        for addition in &table.additions {
            steps.push_str(addition);
            steps.push_str(";\n");
        }
        for trigger in &table.triggers {
            steps.push_str(&trigger_step(table, trigger));
            steps.push_str(";\n");
        }
        steps.push_str(&format!(
            "INSERT INTO {CREATED} VALUES ({name});\nEND IF; END"
        ));
        statements.push(block(&steps));
    }
    for table in definitions {
        if table.foreign_keys.is_empty() {
            continue;
        }
        let name = text(&table.table);
        let mut steps =
            format!("BEGIN IF EXISTS (SELECT FROM {CREATED} WHERE name = {name}) THEN\n");
        for key in &table.foreign_keys {
            match key_step(definitions, table, key) {
                KeyStep::Add(statement) => steps.push_str(statement),
                KeyStep::AddOrWarn(step) => steps.push_str(&step),
            }
            steps.push_str(";\n");
        }
        steps.push_str("END IF; END");
        statements.push(block(&steps));
    }
    statements.push(format!("DROP TABLE {CREATED}"));
    statements
}

/// How a foreign key is added.
enum KeyStep<'key> {
    /// By its statement: the table it references is one of those being made, so it exists.
    Add(&'key str),
    /// By a PL/pgSQL step that warns when the database lacks the table it references.
    AddOrWarn(String),
}

/// How `key` of `table` is added, given the tables of `definitions` exist by then.
fn key_step<'key>(
    definitions: &[TableDefinition],
    table: &TableDefinition,
    key: &'key KeyDefinition,
) -> KeyStep<'key> {
    let made = |parent: &String| definitions.iter().any(|table| &table.table == parent);
    if key.parent.as_ref().is_some_and(made) {
        return KeyStep::Add(&key.statement);
    }
    KeyStep::AddOrWarn(or_warning(
        &key.statement,
        "undefined_table",
        Skipped {
            what: "foreign key",
            name: &key.name,
            table: &table.table,
        },
    ))
}

/// The PL/pgSQL step that creates `trigger` of `table`, or warns when the database lacks its
/// function, which tapas doesn't create.
fn trigger_step(table: &TableDefinition, trigger: &TriggerDefinition) -> String {
    or_warning(
        &trigger.statement,
        "undefined_function",
        Skipped {
            what: "trigger",
            name: &trigger.name,
            table: &table.table,
        },
    )
}

/// What a warning names: the part of a table that wasn't made.
struct Skipped<'part> {
    what: &'part str,
    name: &'part str,
    table: &'part str,
}

/// Returns the PL/pgSQL step that runs `statement` and, when the database refuses it with the
/// error `lacking`, warns that it `skipped` it, with the database's reason, and carries on.
fn or_warning(statement: &str, lacking: &str, skipped: Skipped<'_>) -> String {
    format!(
        "BEGIN {statement};\nEXCEPTION WHEN {lacking} THEN \
         RAISE WARNING 'tapas skipped the {} % of the table %: %', {}, {}, SQLERRM;\nEND",
        skipped.what,
        text(skipped.name),
        text(skipped.table)
    )
}

/// Returns the statement that runs the PL/pgSQL `steps`, quoted with a tag they don't hold.
fn block(steps: &str) -> String {
    let mut tag = "$tapas$".to_string();
    let mut number = 0;
    while steps.contains(&tag) {
        number += 1;
        tag = format!("$tapas{number}$");
    }
    format!("DO {tag} {steps} {tag}")
}

/// Returns `value` as a text literal.
fn text(value: &str) -> String {
    let mut out = Vec::with_capacity(value.len() + 2);
    Postgres::push_text(&mut out, value.as_bytes());
    String::from_utf8(out).expect("quoting only adds ASCII to a str")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn users() -> TableDefinition {
        TableDefinition {
            table: "users".to_string(),
            create: "CREATE TABLE \"users\" (\n  \"id\" bigint\n)".to_string(),
            additions: vec!["CREATE INDEX users_name_idx ON users USING btree (name)".to_string()],
            triggers: vec![TriggerDefinition {
                name: "users_audit".to_string(),
                statement: "CREATE TRIGGER users_audit AFTER INSERT ON users FOR EACH ROW \
                            EXECUTE FUNCTION audit()"
                    .to_string(),
            }],
            foreign_keys: vec![KeyDefinition {
                name: "users_order_fk".to_string(),
                parent: Some("orders".to_string()),
                statement: "ALTER TABLE \"users\" ADD CONSTRAINT \"users_order_fk\" FOREIGN KEY \
                            (order_id) REFERENCES orders(id)"
                    .to_string(),
            }],
        }
    }

    fn orders() -> TableDefinition {
        let key = |name: &str, parent: &str| KeyDefinition {
            name: name.to_string(),
            parent: Some(parent.to_string()),
            statement: format!(
                "ALTER TABLE \"orders\" ADD CONSTRAINT \"{name}\" FOREIGN KEY ({parent}_id) \
                 REFERENCES {parent}(id)"
            ),
        };
        TableDefinition {
            table: "orders".to_string(),
            create: "CREATE TABLE \"orders\" (\n  \"id\" bigint\n)".to_string(),
            additions: Vec::new(),
            triggers: Vec::new(),
            foreign_keys: vec![
                key("orders_user_fk", "users"),
                key("orders_region_fk", "regions"),
            ],
        }
    }

    const TRIGGER: &str = "BEGIN CREATE TRIGGER users_audit AFTER INSERT ON users FOR EACH ROW \
         EXECUTE FUNCTION audit();\n\
         EXCEPTION WHEN undefined_function THEN RAISE WARNING \
         'tapas skipped the trigger % of the table %: %', 'users_audit', 'users', SQLERRM;\n\
         END";

    const OUTSIDE_KEY: &str = "BEGIN ALTER TABLE \"orders\" ADD CONSTRAINT \"orders_region_fk\" \
         FOREIGN KEY (regions_id) REFERENCES regions(id);\n\
         EXCEPTION WHEN undefined_table THEN RAISE WARNING \
         'tapas skipped the foreign key % of the table %: %', 'orders_region_fk', 'orders', \
         SQLERRM;\n\
         END";

    #[test]
    fn creates_each_table_with_its_parts_then_the_foreign_keys_of_them_all() {
        assert_eq!(
            create_tables(&[users(), orders()]),
            [
                "CREATE TABLE \"users\" (\n  \"id\" bigint\n)".to_string(),
                "CREATE INDEX users_name_idx ON users USING btree (name)".to_string(),
                // A trigger whose function the target lacks is skipped with a warning.
                format!("DO $tapas$ {TRIGGER} $tapas$"),
                "CREATE TABLE \"orders\" (\n  \"id\" bigint\n)".to_string(),
                // Tables reference each other, so every key waits for every table.
                "ALTER TABLE \"users\" ADD CONSTRAINT \"users_order_fk\" FOREIGN KEY (order_id) \
                 REFERENCES orders(id)"
                    .to_string(),
                "ALTER TABLE \"orders\" ADD CONSTRAINT \"orders_user_fk\" FOREIGN KEY (users_id) \
                 REFERENCES users(id)"
                    .to_string(),
                // A key to a table that isn't made here is skipped with a warning without it.
                format!("DO $tapas$ {OUTSIDE_KEY} $tapas$"),
            ]
        );
    }

    #[test]
    fn creates_a_missing_table_whole_and_adds_nothing_to_one_that_exists() {
        let exists = |table: &str| {
            format!(
                "SELECT FROM pg_class WHERE relname = '{table}' \
                 AND relnamespace = current_schema()::regnamespace"
            )
        };
        assert_eq!(
            create_missing_tables(&[users(), orders()]),
            [
                "DROP TABLE IF EXISTS pg_temp.\"_tapas_created\"".to_string(),
                "CREATE TABLE pg_temp.\"_tapas_created\" (name text)".to_string(),
                format!(
                    "DO $tapas$ BEGIN IF NOT EXISTS ({}) THEN\n\
                     CREATE TABLE \"users\" (\n  \"id\" bigint\n);\n\
                     CREATE INDEX users_name_idx ON users USING btree (name);\n\
                     {TRIGGER};\n\
                     INSERT INTO pg_temp.\"_tapas_created\" VALUES ('users');\n\
                     END IF; END $tapas$",
                    exists("users")
                ),
                format!(
                    "DO $tapas$ BEGIN IF NOT EXISTS ({}) THEN\n\
                     CREATE TABLE \"orders\" (\n  \"id\" bigint\n);\n\
                     INSERT INTO pg_temp.\"_tapas_created\" VALUES ('orders');\n\
                     END IF; END $tapas$",
                    exists("orders")
                ),
                "DO $tapas$ BEGIN IF EXISTS (SELECT FROM pg_temp.\"_tapas_created\" \
                 WHERE name = 'users') THEN\n\
                 ALTER TABLE \"users\" ADD CONSTRAINT \"users_order_fk\" FOREIGN KEY (order_id) \
                 REFERENCES orders(id);\n\
                 END IF; END $tapas$"
                    .to_string(),
                format!(
                    "DO $tapas$ BEGIN IF EXISTS (SELECT FROM pg_temp.\"_tapas_created\" \
                     WHERE name = 'orders') THEN\n\
                     ALTER TABLE \"orders\" ADD CONSTRAINT \"orders_user_fk\" FOREIGN KEY \
                     (users_id) REFERENCES users(id);\n\
                     {OUTSIDE_KEY};\n\
                     END IF; END $tapas$"
                ),
                "DROP TABLE pg_temp.\"_tapas_created\"".to_string(),
            ]
        );
        assert!(create_missing_tables(&[]).is_empty(), "nothing to note");
    }

    #[test]
    fn a_block_is_quoted_with_a_tag_its_steps_do_not_hold_and_names_are_literals() {
        assert_eq!(
            block("BEGIN PERFORM '$tapas$'; END"),
            "DO $tapas1$ BEGIN PERFORM '$tapas$'; END $tapas1$"
        );
        assert_eq!(text("it's"), "'it''s'");
    }
}
