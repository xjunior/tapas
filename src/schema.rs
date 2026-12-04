//! What the source says about its tables, read from its catalogs without reading any rows.

use std::collections::BTreeMap;

/// The base tables of the source's current database or schema.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Schema {
    /// Each table's description, by name.
    pub tables: BTreeMap<String, SourceTable>,
}

/// One table of the source.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SourceTable {
    /// The names of its columns, in their order.
    pub columns: Vec<String>,
    /// How many rows the source's statistics say it has, or nothing when it has none yet. Only
    /// an estimate, as old as the statistics.
    pub estimated_rows: Option<u64>,
}

impl Schema {
    /// Joins the rows of a schema query, one per column: table, column, and the table's estimated
    /// rows. A table with no columns comes as one row without a column. Rows of one table come
    /// together and in the columns' order.
    #[must_use]
    pub fn from_rows(rows: Vec<(String, Option<String>, Option<u64>)>) -> Self {
        let mut schema = Self::default();
        for (table, column, estimated_rows) in rows {
            let table = schema.tables.entry(table).or_default();
            table.estimated_rows = estimated_rows;
            table.columns.extend(column);
        }
        schema
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(
        table: &str,
        column: Option<&str>,
        rows: Option<u64>,
    ) -> (String, Option<String>, Option<u64>) {
        (table.to_string(), column.map(str::to_string), rows)
    }

    #[test]
    fn joins_the_columns_of_a_table_in_order() {
        let schema = Schema::from_rows(vec![
            row("orders", Some("id"), Some(10)),
            row("orders", Some("user_id"), Some(10)),
            row("users", Some("id"), None),
        ]);
        assert_eq!(schema.tables.len(), 2);
        assert_eq!(schema.tables["orders"].columns, ["id", "user_id"]);
        assert_eq!(schema.tables["orders"].estimated_rows, Some(10));
        assert_eq!(schema.tables["users"].columns, ["id"]);
        assert_eq!(schema.tables["users"].estimated_rows, None);
    }

    #[test]
    fn a_table_without_columns_is_still_a_table() {
        let schema = Schema::from_rows(vec![row("empty", None, Some(0))]);
        assert!(schema.tables["empty"].columns.is_empty());
        assert_eq!(schema.tables["empty"].estimated_rows, Some(0));
    }
}
