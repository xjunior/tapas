//! Everything one database does differently from the other, and the types that pick one.

pub(crate) mod dialect;
pub(crate) mod endpoint;
pub(crate) mod errors;
pub(crate) mod identity;
pub(crate) mod mysql;
pub(crate) mod postgres;
pub(crate) mod session;
pub mod source;
pub(crate) mod timeouts;

pub use dialect::{
    Dialect, NULL, columns_query, create_triggers, end_in_file, file_footer, file_header,
    foreign_keys_query, identifier, literal, primary_keys_query, push_literal, push_raw,
    schema_query, split_insert,
};
pub use endpoint::{Endpoint, Side};
pub use session::Session;
pub use source::Source;
