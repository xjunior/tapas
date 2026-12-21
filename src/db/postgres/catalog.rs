//! What only Postgres's catalog answers: a table's definition, which Postgres doesn't say
//! itself. Its `CREATE TABLE` is built from its columns and primary key, and the catalog's own
//! functions define its indexes, constraints, foreign keys and triggers.

use std::collections::BTreeMap;

use anyhow::{Context, Result};

use crate::db::Dialect;
use crate::db::source::Source;
use crate::report::Catalog;
use crate::schema::{KeyDefinition, TableDefinition, TriggerDefinition};
use crate::sql::{identifier, identifiers};

/// Returns the definition of each of `tables`, in the same order: its `CREATE TABLE`, built from
/// the catalogs with the columns, their types, defaults and NOT NULL, and the primary key, and
/// the statements that add the rest: its other indexes and constraints, its foreign keys and its
/// triggers.
pub(crate) async fn definitions(source: &Source, tables: &[&str]) -> Result<Vec<TableDefinition>> {
    let rows = source
        .text_rows(POSTGRES_DEFINITIONS_QUERY, Catalog::Definitions)
        .await?;
    let mut columns: BTreeMap<String, Vec<ColumnDefinition>> = BTreeMap::new();
    for row in &rows {
        let value = |index: usize| row.get(index).and_then(Option::as_deref);
        let text = |index: usize| value(index).unwrap_or_default().to_string();
        columns.entry(text(0)).or_default().push(ColumnDefinition {
            name: text(1),
            data_type: text(2),
            not_null: value(3) == Some("1"),
            default: value(4).map(str::to_string),
            identity: value(5) == Some("1"),
        });
    }
    let primary_keys = source.primary_keys().await?;
    let rows = source
        .text_rows(POSTGRES_PARTS_QUERY, Catalog::Definitions)
        .await?;
    let mut parts = parts(&rows);
    tables
        .iter()
        .map(|table| {
            let columns = columns.get(*table).with_context(|| source.missing(table))?;
            let key = primary_keys.get(*table).map_or(&[][..], Vec::as_slice);
            let Parts {
                additions,
                triggers,
                foreign_keys,
            } = parts.remove(*table).unwrap_or_default();
            Ok(TableDefinition {
                table: (*table).to_string(),
                create: postgres_definition(table, columns, key),
                additions,
                triggers,
                foreign_keys,
            })
        })
        .collect()
}

/// What a table has besides its columns and primary key.
#[derive(Debug, Default, PartialEq)]
struct Parts {
    additions: Vec<String>,
    triggers: Vec<TriggerDefinition>,
    foreign_keys: Vec<KeyDefinition>,
}

/// The query that lists what the current schema's tables have besides their columns and primary
/// keys, one row each: table, kind, name, definition and, for a foreign key, the table it
/// references when that is in the same schema. The kind is `index`, for an index no constraint
/// owns, `constraint`, for a unique, check or exclusion constraint, `foreign key` or `trigger`.
/// The definitions are the catalog's own, and name a table without its schema, so they run in
/// whichever schema the tables are made in. Rows come ordered by table, kind and name.
const POSTGRES_PARTS_QUERY: &str = "SELECT c.relname::text, 'index', i.relname::text, \
     pg_get_indexdef(x.indexrelid, 0, true), NULL::text \
     FROM pg_index x \
     JOIN pg_class c ON c.oid = x.indrelid \
     JOIN pg_class i ON i.oid = x.indexrelid \
     WHERE c.relnamespace = current_schema()::regnamespace \
     AND c.relkind IN ('r', 'p') AND NOT c.relispartition AND x.indisvalid \
     AND NOT EXISTS (SELECT FROM pg_constraint o \
     WHERE o.conindid = x.indexrelid AND o.contype IN ('p', 'u', 'x')) \
     UNION ALL \
     SELECT c.relname::text, CASE o.contype WHEN 'f' THEN 'foreign key' ELSE 'constraint' END, \
     o.conname::text, pg_get_constraintdef(o.oid, true), p.relname::text \
     FROM pg_constraint o \
     JOIN pg_class c ON c.oid = o.conrelid \
     LEFT JOIN pg_class p ON p.oid = o.confrelid AND p.relnamespace = c.relnamespace \
     WHERE c.relnamespace = current_schema()::regnamespace \
     AND c.relkind IN ('r', 'p') AND NOT c.relispartition \
     AND o.contype IN ('u', 'c', 'x', 'f') AND o.conparentid = 0 \
     UNION ALL \
     SELECT c.relname::text, 'trigger', t.tgname::text, pg_get_triggerdef(t.oid, true), NULL::text \
     FROM pg_trigger t \
     JOIN pg_class c ON c.oid = t.tgrelid \
     WHERE c.relnamespace = current_schema()::regnamespace \
     AND c.relkind IN ('r', 'p') AND NOT c.relispartition \
     AND NOT t.tgisinternal AND t.tgparentid = 0 \
     ORDER BY 1, 2, 3";

/// Sorts the `rows` of [`POSTGRES_PARTS_QUERY`] by table, each part as the statement that adds
/// it.
fn parts(rows: &[Vec<Option<String>>]) -> BTreeMap<String, Parts> {
    let dialect = Dialect::Postgres;
    let mut tables: BTreeMap<String, Parts> = BTreeMap::new();
    for row in rows {
        let value = |index: usize| row.get(index).and_then(Option::as_deref);
        let text = |index: usize| value(index).unwrap_or_default();
        let (table, name, definition) = (text(0), text(2), text(3));
        let constraint = || {
            format!(
                "ALTER TABLE {} ADD CONSTRAINT {} {definition}",
                identifier(dialect, table),
                identifier(dialect, name)
            )
        };
        let parts = tables.entry(table.to_string()).or_default();
        match text(1) {
            "index" => parts.additions.push(definition.to_string()),
            "constraint" => parts.additions.push(constraint()),
            "foreign key" => parts.foreign_keys.push(KeyDefinition {
                name: name.to_string(),
                parent: value(4).map(str::to_string),
                statement: constraint(),
            }),
            "trigger" => parts.triggers.push(TriggerDefinition {
                name: name.to_string(),
                statement: definition.to_string(),
            }),
            kind => unreachable!("the query lists no `{kind}`"),
        }
    }
    tables
}

/// A column of a Postgres table, as its catalog describes it.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnDefinition {
    /// The column's name.
    pub name: String,
    /// Its type, as `format_type` prints it, such as `character varying(60)`.
    pub data_type: String,
    /// Whether it refuses NULL.
    pub not_null: bool,
    /// Its default expression.
    pub default: Option<String>,
    /// Whether the database numbers it itself.
    pub identity: bool,
}

/// The query that lists the columns of the current schema's tables for [`postgres_definition`],
/// one row per column: table, column, type, `1` when it refuses NULL, default, `1` for an
/// identity. Rows come ordered by table, and by the column's position.
pub const POSTGRES_DEFINITIONS_QUERY: &str = "SELECT c.relname, a.attname, \
     format_type(a.atttypid, a.atttypmod), CASE WHEN a.attnotnull THEN 1 ELSE 0 END, \
     pg_get_expr(d.adbin, d.adrelid), CASE WHEN a.attidentity <> '' THEN 1 ELSE 0 END \
     FROM pg_class c \
     JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped \
     LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
     WHERE c.relnamespace = current_schema()::regnamespace \
     AND c.relkind IN ('r', 'p') AND NOT c.relispartition \
     ORDER BY c.relname, a.attnum";

/// Returns the `CREATE TABLE` statement for a Postgres table with `columns` and `primary_key`.
/// A `serial` column's default calls a sequence the new table won't have, so it becomes an
/// identity column instead.
#[must_use]
pub fn postgres_definition(
    table: &str,
    columns: &[ColumnDefinition],
    primary_key: &[String],
) -> String {
    let dialect = Dialect::Postgres;
    let mut lines: Vec<String> = Vec::with_capacity(columns.len() + 1);
    for column in columns {
        let mut line = format!("{} {}", identifier(dialect, &column.name), column.data_type);
        let serial = column
            .default
            .as_deref()
            .is_some_and(|default| default.starts_with("nextval("));
        match &column.default {
            _ if column.identity || serial => line.push_str(" GENERATED BY DEFAULT AS IDENTITY"),
            Some(default) => {
                line.push_str(" DEFAULT ");
                line.push_str(default);
            }
            None => {}
        }
        if column.not_null {
            line.push_str(" NOT NULL");
        }
        lines.push(line);
    }
    if !primary_key.is_empty() {
        let key: Vec<&str> = primary_key.iter().map(String::as_str).collect();
        lines.push(format!("PRIMARY KEY ({})", identifiers(dialect, &key)));
    }
    format!(
        "CREATE TABLE {} (\n  {}\n)",
        identifier(dialect, table),
        lines.join(",\n  ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(name: &str, data_type: &str) -> ColumnDefinition {
        ColumnDefinition {
            name: name.to_string(),
            data_type: data_type.to_string(),
            not_null: false,
            default: None,
            identity: false,
        }
    }

    #[test]
    fn defines_a_postgres_table_from_its_columns_and_primary_key() {
        let columns = [
            ColumnDefinition {
                not_null: true,
                identity: true,
                ..column("id", "bigint")
            },
            column("displayName", "character varying(60)"),
            ColumnDefinition {
                not_null: true,
                default: Some("'new'::text".to_string()),
                ..column("status", "text")
            },
        ];
        assert_eq!(
            postgres_definition("users", &columns, &["id".to_string()]),
            "CREATE TABLE \"users\" (\n  \"id\" bigint GENERATED BY DEFAULT AS IDENTITY NOT NULL,\n  \
             \"displayName\" character varying(60),\n  \"status\" text DEFAULT 'new'::text NOT NULL,\n  \
             PRIMARY KEY (\"id\")\n)"
        );
    }

    #[test]
    fn sorts_what_a_table_has_into_the_statements_that_add_it() {
        let row = |values: [&str; 5]| -> Vec<Option<String>> {
            let values = values.iter();
            values
                .map(|value| (!value.is_empty()).then(|| value.to_string()))
                .collect()
        };
        let rows = [
            row([
                "orders",
                "constraint",
                "orders_total_check",
                "CHECK (total >= 0)",
                "",
            ]),
            row([
                "orders",
                "foreign key",
                "orders_user_fk",
                "FOREIGN KEY (user_id) REFERENCES users(id)",
                "users",
            ]),
            row([
                "orders",
                "index",
                "orders_user_idx",
                "CREATE INDEX orders_user_idx ON orders USING btree (user_id)",
                "",
            ]),
            row([
                "orders",
                "trigger",
                "orders_audit",
                "CREATE TRIGGER orders_audit AFTER INSERT ON orders FOR EACH ROW EXECUTE FUNCTION audit()",
                "",
            ]),
        ];
        let tables = parts(&rows);
        assert_eq!(
            tables.get("orders"),
            Some(&Parts {
                additions: vec![
                    "ALTER TABLE \"orders\" ADD CONSTRAINT \"orders_total_check\" CHECK (total >= 0)"
                        .to_string(),
                    "CREATE INDEX orders_user_idx ON orders USING btree (user_id)".to_string(),
                ],
                triggers: vec![TriggerDefinition {
                    name: "orders_audit".to_string(),
                    statement: "CREATE TRIGGER orders_audit AFTER INSERT ON orders FOR EACH ROW \
                                EXECUTE FUNCTION audit()"
                        .to_string(),
                }],
                foreign_keys: vec![KeyDefinition {
                    name: "orders_user_fk".to_string(),
                    parent: Some("users".to_string()),
                    statement: "ALTER TABLE \"orders\" ADD CONSTRAINT \"orders_user_fk\" FOREIGN KEY \
                                (user_id) REFERENCES users(id)"
                        .to_string(),
                }],
            })
        );
    }

    #[test]
    fn a_serial_default_becomes_an_identity_and_a_table_may_have_no_key() {
        let columns = [
            ColumnDefinition {
                not_null: true,
                default: Some("nextval('orders_id_seq'::regclass)".to_string()),
                ..column("id", "integer")
            },
            column("total", "numeric"),
        ];
        assert_eq!(
            postgres_definition("orders", &columns, &[]),
            "CREATE TABLE \"orders\" (\n  \"id\" integer GENERATED BY DEFAULT AS IDENTITY NOT NULL,\n  \
             \"total\" numeric\n)"
        );
    }
}
