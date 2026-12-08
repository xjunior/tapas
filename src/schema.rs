//! What the source says about its tables, read from its catalogs without reading any rows.

use std::collections::BTreeMap;

use crate::config::{ColumnRef, Columns};

/// The base tables of the source's current database or schema.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Schema {
    /// Each table's description, by name.
    pub tables: BTreeMap<String, SourceTable>,
    /// The foreign keys between those tables, ordered by table and constraint.
    pub foreign_keys: Vec<ForeignKey>,
}

/// One table of the source.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SourceTable {
    /// Its columns, in their order.
    pub columns: Vec<SourceColumn>,
    /// The columns of its primary key, in key order. Empty when it has none.
    pub primary_key: Vec<String>,
    /// How many rows the source's statistics say it has, or nothing when it has none yet. Only
    /// an estimate, as old as the statistics.
    pub estimated_rows: Option<u64>,
}

/// One column of a table.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SourceColumn {
    /// The column's name.
    pub name: String,
    /// Its type as the source's catalog names it, in lowercase: `bigint` and `datetime` in
    /// MySQL, `bigint` and `timestamp without time zone` in Postgres.
    pub data_type: String,
}

/// A foreign key of the source database: the rows of `table` point at rows of `parent` through
/// `columns`.
#[derive(Debug, Clone, PartialEq)]
pub struct ForeignKey {
    /// The constraint's name.
    pub name: String,
    /// The table that holds the key.
    pub table: String,
    /// The key's columns in `table`.
    pub columns: Columns,
    /// The parent table, and its columns, paired with `columns` by position.
    pub parent: ColumnRef,
}

/// The types that hold numbers, in either database, so a text value can't fill them.
const NUMERIC_TYPES: &[&str] = &[
    "tinyint",
    "smallint",
    "mediumint",
    "int",
    "integer",
    "bigint",
    "decimal",
    "numeric",
    "float",
    "double",
    "year",
    "bit",
    // Postgres's names that MySQL doesn't share.
    "real",
    "double precision",
];

/// Returns whether `data_type` holds numbers. It's a type as either catalog names it, in any
/// case, with or without a size: `YEAR`, `int(11)`, `double precision`.
#[must_use]
pub fn is_numeric(data_type: &str) -> bool {
    let name = data_type.split('(').next().unwrap_or_default().trim();
    NUMERIC_TYPES
        .iter()
        .any(|numeric| name.eq_ignore_ascii_case(numeric))
}

/// What the source says about one column of a table.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnInfo {
    /// The column's name.
    pub name: String,
    /// The column holds numbers, so it can't take text.
    pub numeric: bool,
    /// The most characters a value holds, for text and binary columns.
    pub max_chars: Option<usize>,
    /// The column's `DATA_TYPE`, in lowercase.
    pub data_type: String,
}

impl ColumnInfo {
    /// Describes a column from `information_schema.COLUMNS`: its `DATA_TYPE`, such as `varchar`
    /// or Postgres's `double precision`, and its `CHARACTER_MAXIMUM_LENGTH`.
    #[must_use]
    pub fn new(name: String, data_type: &str, max_chars: Option<u64>) -> Self {
        Self {
            name,
            numeric: is_numeric(data_type),
            max_chars: max_chars.map(|max| usize::try_from(max).unwrap_or(usize::MAX)),
            data_type: data_type.to_ascii_lowercase(),
        }
    }
}

/// One row of a schema query: a column of a table, and the table's estimated rows.
#[derive(Debug, Clone, PartialEq)]
pub struct SchemaRow {
    /// The table's name.
    pub table: String,
    /// The column, or nothing for a table that has none.
    pub column: Option<SourceColumn>,
    /// The table's estimated rows.
    pub estimated_rows: Option<u64>,
}

impl Schema {
    /// Joins the rows of a schema query, one per column. Rows of one table come together and in
    /// the columns' order.
    #[must_use]
    pub fn from_rows(rows: Vec<SchemaRow>) -> Self {
        let mut schema = Self::default();
        for row in rows {
            let table = schema.tables.entry(row.table).or_default();
            table.estimated_rows = row.estimated_rows;
            table.columns.extend(row.column);
        }
        schema
    }

    /// Adds the primary keys, by table, and the foreign keys. A key of a table the schema doesn't
    /// have is dropped.
    #[must_use]
    pub fn with_keys(
        mut self,
        primary_keys: BTreeMap<String, Vec<String>>,
        foreign_keys: Vec<ForeignKey>,
    ) -> Self {
        for (table, key) in primary_keys {
            if let Some(table) = self.tables.get_mut(&table) {
                table.primary_key = key;
            }
        }
        self.foreign_keys = foreign_keys;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ColumnRef, Columns};

    fn row(table: &str, column: Option<(&str, &str)>, estimated_rows: Option<u64>) -> SchemaRow {
        SchemaRow {
            table: table.to_string(),
            column: column.map(|(name, data_type)| SourceColumn {
                name: name.to_string(),
                data_type: data_type.to_string(),
            }),
            estimated_rows,
        }
    }

    fn names(table: &SourceTable) -> Vec<&str> {
        table.columns.iter().map(|c| c.name.as_str()).collect()
    }

    #[test]
    fn joins_the_columns_of_a_table_in_order() {
        let schema = Schema::from_rows(vec![
            row("orders", Some(("id", "bigint")), Some(10)),
            row("orders", Some(("user_id", "int")), Some(10)),
            row("users", Some(("id", "bigint")), None),
        ]);
        assert_eq!(schema.tables.len(), 2);
        assert_eq!(names(&schema.tables["orders"]), ["id", "user_id"]);
        assert_eq!(schema.tables["orders"].columns[1].data_type, "int");
        assert_eq!(schema.tables["orders"].estimated_rows, Some(10));
        assert_eq!(names(&schema.tables["users"]), ["id"]);
        assert_eq!(schema.tables["users"].estimated_rows, None);
    }

    #[test]
    fn a_table_without_columns_is_still_a_table() {
        let schema = Schema::from_rows(vec![row("empty", None, Some(0))]);
        assert!(schema.tables["empty"].columns.is_empty());
        assert_eq!(schema.tables["empty"].estimated_rows, Some(0));
    }

    #[test]
    fn adds_primary_keys_and_foreign_keys_and_drops_those_of_unknown_tables() {
        let key = ForeignKey {
            name: "orders_user_fk".to_string(),
            table: "orders".to_string(),
            columns: Columns::from("user_id"),
            parent: ColumnRef {
                table: "users".to_string(),
                columns: Columns::from("id"),
            },
        };
        let schema = Schema::from_rows(vec![
            row("orders", Some(("id", "bigint")), None),
            row("users", Some(("id", "bigint")), None),
        ])
        .with_keys(
            BTreeMap::from([
                ("orders".to_string(), vec!["id".to_string()]),
                ("gone".to_string(), vec!["id".to_string()]),
            ]),
            vec![key.clone()],
        );
        assert_eq!(schema.tables["orders"].primary_key, ["id"]);
        assert!(schema.tables["users"].primary_key.is_empty());
        assert!(!schema.tables.contains_key("gone"));
        assert_eq!(schema.foreign_keys, [key]);
    }

    #[test]
    fn knows_postgres_numeric_types() {
        for data_type in ["integer", "numeric", "real", "double precision"] {
            let column = ColumnInfo::new("n".to_string(), data_type, None);
            assert!(column.numeric, "{data_type} holds numbers");
        }
        let column = ColumnInfo::new("s".to_string(), "character varying", Some(20));
        assert!(!column.numeric, "character varying holds text");
    }
}
