//! What the source says about its tables, read from its catalogs without reading any rows.

use std::collections::BTreeMap;

use crate::config::{ColumnRef, Columns};
use crate::db::Dialect;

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
    pub columns: Vec<Column>,
    /// The columns of its primary key, in key order. Empty when it has none.
    pub primary_key: Vec<String>,
    /// How many rows the source's statistics say it has, or nothing when it has none yet. Only
    /// an estimate, as old as the statistics.
    pub estimated_rows: Option<u64>,
}

/// A trigger of a table, as the source has it, to create once the table's rows are in. One
/// that is made with its table is a [`TriggerDefinition`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Trigger {
    /// The table it fires on.
    pub table: String,
    /// The statement that creates it. It names no owner, so the trigger belongs to whoever runs
    /// the statement.
    pub definition: String,
    /// The modes of the session that created it, as the database lists them, which decide how
    /// its body reads and runs. Empty where the database keeps none.
    pub modes: String,
}

/// One column of a table, as a catalog describes it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Column {
    /// The column's name.
    pub name: String,
    /// Its type as the catalog names it, in lowercase: `bigint` and `datetime` in MySQL, `bigint`
    /// and `timestamp without time zone` in Postgres.
    pub data_type: String,
    /// What its type holds, which its database works out from `data_type`.
    pub family: TypeFamily,
    /// The most characters a value holds, for text and binary columns, when the catalog read
    /// says.
    pub max_chars: Option<usize>,
}

impl Column {
    /// Describes a column of a `dialect` database: its type as the catalog names it, such as
    /// `varchar` or Postgres's `double precision`, and its `CHARACTER_MAXIMUM_LENGTH`.
    #[must_use]
    pub fn new(dialect: Dialect, name: String, data_type: &str, max_chars: Option<u64>) -> Self {
        Self {
            name,
            family: dialect.type_family(data_type),
            max_chars: max_chars.map(|max| usize::try_from(max).unwrap_or(usize::MAX)),
            data_type: data_type.to_ascii_lowercase(),
        }
    }
}

/// What a column's type holds, whichever database names it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TypeFamily {
    /// Whole numbers: `int`, `bigint`, Postgres's `integer`.
    WholeNumber,
    /// Exact decimals: `decimal`, Postgres's `numeric`.
    Decimal,
    /// Floating point: `float`, `double`, Postgres's `real` and `double precision`.
    Float,
    /// MySQL's `bit`, which holds a number.
    Bit,
    /// A string of bits, which is neither a number nor text: Postgres's `bit` and `bit varying`.
    BitString,
    /// MySQL's `year`.
    Year,
    /// Text: `varchar`, `text`, Postgres's `character varying`.
    Text,
    /// Bytes: `varbinary`, `blob`, Postgres's `bytea`.
    Binary,
    /// A date, or a date and a time: `date`, `datetime`, `timestamp`. A time of day alone isn't.
    DateTime,
    /// Anything else: JSON, UUIDs, enums, arrays, times of day.
    #[default]
    Other,
}

/// What a column's values are, to a rule that replaces them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holds {
    /// Numbers.
    Numbers,
    /// A number, kept as bits.
    NumberAsBits,
    /// A string of bits, which is neither a number nor text.
    Bits,
    /// Text, bytes, dates and everything else.
    Other,
}

impl TypeFamily {
    /// Returns what a column of the type holds.
    #[must_use]
    pub fn holds(self) -> Holds {
        match self {
            TypeFamily::WholeNumber
            | TypeFamily::Decimal
            | TypeFamily::Float
            | TypeFamily::Year => Holds::Numbers,
            TypeFamily::Bit => Holds::NumberAsBits,
            TypeFamily::BitString => Holds::Bits,
            TypeFamily::Text | TypeFamily::Binary | TypeFamily::DateTime | TypeFamily::Other => {
                Holds::Other
            }
        }
    }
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

/// How the source defines a table, for `--create` and `--force-create` to make it again.
#[derive(Debug, Clone, PartialEq)]
pub struct TableDefinition {
    /// The table's name.
    pub table: String,
    /// Its `CREATE TABLE` statement.
    pub create: String,
    /// The statements that add what `create` leaves out and nothing else has to exist for: its
    /// indexes, and its unique, check and exclusion constraints. Empty where `create` holds them.
    pub additions: Vec<String>,
    /// Its triggers, where `create` leaves them out.
    pub triggers: Vec<TriggerDefinition>,
    /// Its foreign keys, where `create` leaves them out.
    pub foreign_keys: Vec<KeyDefinition>,
}

/// A trigger of a table. It needs its function, which the database it is made in may lack.
#[derive(Debug, Clone, PartialEq)]
pub struct TriggerDefinition {
    /// The trigger's name.
    pub name: String,
    /// The statement that creates it.
    pub statement: String,
}

/// A foreign key of a table. It needs the table it references, which the database it is made
/// in may lack.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyDefinition {
    /// The constraint's name.
    pub name: String,
    /// The table it references, or nothing when that table is in another schema.
    pub parent: Option<String>,
    /// The statement that adds it.
    pub statement: String,
}

/// One row of a schema query: a column of a table, and the table's estimated rows.
#[derive(Debug, Clone, PartialEq)]
pub struct SchemaRow {
    /// The table's name.
    pub table: String,
    /// The column, or nothing for a table that has none.
    pub column: Option<Column>,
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
            column: column.map(|(name, data_type)| {
                Column::new(Dialect::MySql, name.to_string(), data_type, None)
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
    fn reads_column_types() {
        let id = Column::new(Dialect::MySql, "id".to_string(), "BIGINT", None);
        assert_eq!(id.family.holds(), Holds::Numbers, "{id:?}");
        assert_eq!(id.data_type, "bigint");
        let email = Column::new(Dialect::MySql, "email".to_string(), "varchar", Some(255));
        assert_eq!(email.family.holds(), Holds::Other, "{email:?}");
        assert_eq!(email.max_chars, Some(255));
    }
}
