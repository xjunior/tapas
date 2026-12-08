//! Builds the SQL tapas runs and writes: SELECTs for samplers, literals, and INSERTs.

mod ddl;
mod fake;
mod insert;
mod kind;
mod select;
#[cfg(test)]
mod tests;
mod transaction;
mod update;

// The dialects moved to `db`; this keeps `super::dialect` working in `sql` until its callers move.
use crate::db::dialect;

pub use crate::db::{
    Dialect, NULL, columns_query, file_footer, file_header, foreign_keys_query, identifier,
    literal, primary_keys_query, push_literal, push_raw, schema_query, split_insert,
};
// Postgres's `CREATE TABLE` moved to `db`; this keeps its old path until the tests move.
#[cfg(test)]
use crate::db::postgres::catalog::{ColumnDefinition, postgres_definition};
pub(crate) use ddl::identifiers;
pub use ddl::{create_if_missing, drop_tables, truncate_tables};
pub use fake::fake_expression;
pub use insert::{OnConflict, insert};
pub use kind::Kind;
pub use select::{Allowed, Dep, sampler_queries};
pub use transaction::{COMMIT, ROLLBACK, ROLLBACK_TO_SAVEPOINT, SAVEPOINT, begin};
pub use update::{
    DONE_TABLE, KeyRange, create_done_table, done_tables_query, note_done, set_secret,
    slice_end_query, update,
};
