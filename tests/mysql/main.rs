//! Runs tapas against a real MySQL server. Set TAPAS_TEST_DATABASE_URL to a URL whose user can
//! create databases (no database in the path), e.g. mysql://root:tapas@127.0.0.1:3399
//! Without it the tests skip themselves, unless CI is set, where a missing URL is a failure.

mod batch_rows;
mod board;
mod composite;
mod connections;
mod cycles;
mod dedupe;
mod end_to_end;
mod errors;
mod explain;
mod forecast;
mod foreign_keys;
mod full_children;
mod init;
mod lint;
mod make_ready;
mod max_rows;
mod reach;
mod references;
mod repeated_requests;
mod rerun;
mod run_flags;
#[cfg(unix)]
mod run_interrupt;
mod sanitize;
mod sanitize_bit_refusals;
mod sanitize_bit_values;
mod sanitize_blanks;
mod sanitize_command;
mod sanitize_encrypted;
mod sanitize_fakes;
#[cfg(unix)]
mod sanitize_interrupt;
mod sanitize_references;
#[path = "../scenarios/mod.rs"]
mod scenarios;
mod scheduler;
mod support;
mod target;
mod triggers;
