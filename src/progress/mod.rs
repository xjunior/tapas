//! What a run is doing, for the screen and the log: the board's counts per sampler, the activity
//! of the queries and the writer right now, and the heartbeat's line every minute.

pub mod activity;
pub mod board;
pub(crate) mod heartbeat;
pub(crate) mod run_report;
