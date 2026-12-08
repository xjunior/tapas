//! What tapas tells the user about a config and a source: the lint's warnings, the size forecast,
//! the queries that scan a whole table, the starter config `init` drafts, and which columns look
//! sensitive. All of it is pure: the commands in `run` read the source and print the advice.

pub(crate) mod explain;
pub(crate) mod forecast;
pub(crate) mod init;
pub(crate) mod lint;
pub(crate) mod sensitive;
