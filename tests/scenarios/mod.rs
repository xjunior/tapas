//! The scenarios that run on every database. `tests/mysql/` and `tests/postgres/` each include
//! this folder and run each scenario as a test of their own, of the same name, through their
//! [`Database`].
//!
//! It has no `main.rs`, so cargo doesn't build it as a test binary of its own.

pub mod board;
pub mod connections;
mod database;
pub mod errors;
mod finish;
pub mod forecast;
pub mod init;
pub mod lint;
pub mod make_ready;
pub mod rerun;
pub mod run_flags;
#[cfg(unix)]
pub mod run_interrupt;
pub mod sanitize_bit_refusals;
pub mod sanitize_bit_values;
pub mod sanitize_blanks;
pub mod sanitize_command;
pub mod sanitize_encrypted;
pub mod sanitize_fakes;
#[cfg(unix)]
pub mod sanitize_interrupt;
pub mod sanitize_references;
mod tapas_command;
pub mod target;
mod wait_for;

pub use database::{Database, Gate, Rows, SessionSetting};
pub use finish::finish;
pub use tapas_command::tapas_command;
pub use wait_for::wait_for;
