//! The statements that start and end a transaction, and the savepoint a target sets with
//! `--debug`.

use crate::db::Dialect;

/// The statement that commits a transaction.
pub const COMMIT: &str = "COMMIT";

/// The statement that rolls a transaction back.
pub const ROLLBACK: &str = "ROLLBACK";

/// The savepoint a target sets before each statement with `--debug`, so a refused statement's
/// rows can run again one at a time.
pub const SAVEPOINT: &str = "SAVEPOINT tapas_debug";

/// The statement that goes back to [`SAVEPOINT`].
pub const ROLLBACK_TO_SAVEPOINT: &str = "ROLLBACK TO SAVEPOINT tapas_debug";

/// Returns the statement that starts a transaction.
#[must_use]
pub fn begin(dialect: Dialect) -> &'static str {
    dialect.begin()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_transactions() {
        assert_eq!(begin(Dialect::MySql), "START TRANSACTION");
        assert_eq!(begin(Dialect::Postgres), "BEGIN");
    }
}
