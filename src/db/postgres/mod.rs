//! What Postgres does differently.

pub(crate) mod connect;
pub(crate) mod pool;
pub(crate) mod syntax;

pub(crate) use connect::{Connected, config, connect};
pub(crate) use pool::Pool;
