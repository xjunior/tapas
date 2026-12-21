//! What Postgres does differently.

pub(crate) mod catalog;
pub(crate) mod connect;
pub(crate) mod ddl;
pub(crate) mod errors;
pub(crate) mod pool;
pub(crate) mod rows;
pub(crate) mod session;
pub(crate) mod syntax;

pub(crate) use connect::Connected;
pub(crate) use pool::Pool;
