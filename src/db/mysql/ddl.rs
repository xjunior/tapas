//! The statements that make a sample's tables on MySQL. Its `SHOW CREATE TABLE` holds every
//! index, key and constraint, so a table is one statement.

use crate::schema::TableDefinition;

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
        .map(|table| create_if_missing(&table.create))
        .collect()
}

/// Returns a `CREATE TABLE` statement that does nothing when the table exists.
fn create_if_missing(definition: &str) -> String {
    match definition.strip_prefix(CREATE_TABLE) {
        Some(rest) => format!("{CREATE_TABLE}IF NOT EXISTS {rest}"),
        None => definition.to_string(),
    }
}

const CREATE_TABLE: &str = "CREATE TABLE ";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_a_table_only_when_it_is_missing() {
        assert_eq!(
            create_if_missing("CREATE TABLE `users` (\n  `id` bigint NOT NULL\n)"),
            "CREATE TABLE IF NOT EXISTS `users` (\n  `id` bigint NOT NULL\n)"
        );
    }
}
