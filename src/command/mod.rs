//! The subcommands: one file each, and what they share.

mod dispatch;
mod init;
mod plan;
mod prepared;
mod run;
mod sanitize;
mod validate;

pub use dispatch::dispatch;
pub use init::{Drafted, init_config};
pub use plan::{Planned, Unfinished, explain, forecast, plan_command};
// A bridge for `cli::check_explain`, until its tests move.
pub(crate) use plan::check as check_plan;
pub use prepared::{Prepared, foreign_keys, load_plan};
pub use run::{Ran, run, run_command, run_with_board, run_with_tui};
pub use sanitize::{SanitizeReport, sanitize_command};
pub use validate::{Validated, validate_command};
