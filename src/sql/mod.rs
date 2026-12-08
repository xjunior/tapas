//! Builds the SQL tapas runs and writes: SELECTs for samplers, literals, and INSERTs.

mod dialect;
mod fake;
mod insert;
mod kind;
pub mod mysql;
mod postgres;
mod prepare;
mod select;
#[cfg(test)]
mod tests;
mod update;

pub use dialect::{
    Dialect, NULL, columns_query, file_footer, file_header, foreign_keys_query, identifier,
    literal, primary_keys_query, push_literal, push_raw, schema_query, split_insert,
};
pub use fake::fake_expression;
pub use insert::{OnConflict, insert};
pub use kind::Kind;
pub use prepare::{
    ColumnDefinition, POSTGRES_DEFINITIONS_QUERY, create_if_missing, drop_tables,
    postgres_definition, truncate_tables,
};
pub use select::{Allowed, Dep, sampler_queries};
pub use update::{
    DONE_TABLE, KeyRange, begin, create_done_table, done_tables_query, note_done, set_secret,
    slice_end_query, update,
};
