//! What Postgres does differently.

pub(crate) mod connect;
pub(crate) mod pool;
pub(crate) mod syntax;

pub(crate) use connect::Connected;
pub(crate) use pool::Pool;
