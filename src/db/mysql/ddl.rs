//! The statements that make a sample's tables on MySQL. Its `SHOW CREATE TABLE` holds every
//! index, key and constraint, so a table is one statement.

use crate::schema::TableDefinition;
use crate::sql;

/// Returns the statements that create the tables of `definitions`, none of which exists.
pub(crate) fn create_tables(definitions: &[TableDefinition]) -> Vec<String> {
    let statements = definitions.iter();
    statements.map(|table| table.create.clone()).collect()
}

/// Returns the statements that create the tables of `definitions` that don't exist, and leave
/// the others as they are.
pub(crate) fn create_missing_tables(definitions: &[TableDefinition]) -> Vec<String> {
    let statements = definitions.iter();
    statements
        .map(|table| sql::create_if_missing(&table.create))
        .collect()
}
