//! Builds the SQL tapas runs and writes: SELECTs for samplers, literals, and INSERTs.

mod ddl;
mod fake;
mod insert;
mod kind;
mod replacement;
mod select;
mod since;
#[cfg(test)]
mod tests;
mod transaction;
mod update;

pub use crate::db::{
    NULL, columns_query, create_triggers, end_in_file, file_footer, file_header,
    foreign_keys_query, identifier, literal, primary_keys_query, push_literal, push_raw,
    schema_query, split_insert,
};
pub(crate) use ddl::identifiers;
pub use ddl::{create_if_missing, drop_tables, truncate_tables};
pub(crate) use fake::assignment;
pub use fake::fake_expression;
pub use insert::{OnConflict, insert};
pub use kind::Kind;
pub(crate) use replacement::write_replacement;
pub use select::{Allowed, Dep, push_limit, sampler_outline, sampler_queries};
pub use since::since_condition;
pub use transaction::{COMMIT, ROLLBACK, ROLLBACK_TO_SAVEPOINT, SAVEPOINT, begin};
pub use update::{
    DONE_TABLE, KeyRange, create_done_table, done_tables_query, note_done, set_secret,
    slice_end_query, update,
};
