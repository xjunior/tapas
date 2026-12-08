//! Pulls a sample out of a MySQL or Postgres database into a SQL file or another database of the
//! same kind, keeping every reference intact.

pub mod activity;
pub mod board;
pub(crate) mod config;
pub(crate) mod endpoint;
pub(crate) mod explain;
pub mod extract;
pub mod fake;
pub(crate) mod forecast;
pub(crate) mod heartbeat;
pub(crate) mod init;
pub(crate) mod interrupt;
pub(crate) mod lint;
pub mod output;
pub(crate) mod plan;
pub(crate) mod postgres;
pub mod report;
pub mod rewrite;
mod run;
pub mod sanitize;
pub(crate) mod schema;
pub(crate) mod sensitive;
pub(crate) mod since;
pub mod source;
pub mod sql;
pub(crate) mod target_tables;
pub(crate) mod tui;

pub use config::Config;
pub use extract::Options;
pub use output::Output;
pub use plan::Plan;
pub use run::{
    Prepared, explain, forecast, foreign_keys, init_config, lint_source, plan_command, prepare,
    run, run_command, run_with_board, run_with_tui, sanitize_command, validate_command,
};
pub use schema::ForeignKey;
pub use since::Since;
