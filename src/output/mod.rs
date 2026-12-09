//! Where the sample goes: a SQL file, or straight into a target database.

mod file;
mod sink;
pub(crate) mod tables;
mod target;

pub use file::SqlFile;
pub(crate) use file::{Encoding, PartialFile, gzip};
pub use sink::{
    Checkpoint, Closed, Conflict, Create, Message, Opened, Outcome, Output, OutputStopped, Sink,
    Statement, Transaction, WriterReport,
};
pub use target::Target;
