//! Pulls a sample out of a MySQL or Postgres database into a SQL file or another database of the
//! same kind, keeping every reference intact.

pub(crate) mod config;
pub(crate) mod endpoint;
pub(crate) mod explain;
pub mod extract;
pub mod fake;
pub(crate) mod forecast;
pub(crate) mod init;
pub(crate) mod interrupt;
pub(crate) mod lint;
mod lock;
pub mod output;
pub(crate) mod plan;
pub(crate) mod postgres;
pub mod progress;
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
    Prepared, explain, forecast, foreign_keys, init_config, lint_source, load_plan, plan_command,
    run, run_command, run_with_board, run_with_tui, sanitize_command, validate_command,
};
pub use schema::ForeignKey;
pub use since::Since;

// The old paths, until the tests use `progress`.
pub use progress::{activity, board};

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    /// The files and folders of `src/` that hold pure logic, as `design.md` describes it.
    const PURE: &[&str] = &[
        "config.rs",
        "plan.rs",
        "schema.rs",
        "sanitize.rs",
        "sql",
        "fake.rs",
        "since.rs",
        "lint.rs",
        "forecast.rs",
        "explain.rs",
        "init.rs",
        "sensitive.rs",
    ];

    /// What only code that does I/O names: the modules that talk to a database, a file, the
    /// terminal or the signals, the runtime, the drivers and the screen.
    const IO: &[&str] = &[
        "crate::activity",
        "crate::board",
        "crate::extract",
        "crate::interrupt",
        "crate::output",
        "crate::postgres",
        "crate::progress",
        "crate::rewrite",
        "crate::run",
        "crate::source",
        "crate::target_tables",
        "crate::tui",
        "tokio",
        "mysql_async",
        "tokio_postgres",
        "ratatui",
        ".await",
    ];

    /// The `.rs` files among `paths`, relative to `src/`, and in the folders among them.
    fn rust_files(paths: &[&str]) -> Vec<PathBuf> {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut pending: Vec<PathBuf> = paths.iter().map(|path| src.join(path)).collect();
        let mut files = Vec::new();
        while let Some(path) = pending.pop() {
            if path.is_dir() {
                let entries = fs::read_dir(&path).expect("the source folders are readable");
                for entry in entries {
                    pending.push(entry.expect("the source folders are readable").path());
                }
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                files.push(path);
            }
        }
        files
    }

    /// The pure modules name no driver, no runtime and no module that does I/O, and await nothing.
    #[test]
    fn pure_modules_do_no_io() {
        for path in rust_files(PURE) {
            // Tests may use the runtime and the drivers; only the code must stay pure.
            if path.ends_with("tests.rs") {
                continue;
            }
            let text = fs::read_to_string(&path).unwrap_or_else(|error| {
                panic!("{} is listed but unreadable: {error}", path.display())
            });
            let code = text
                .split_once("#[cfg(test)]\nmod tests {")
                .map_or(text.as_str(), |(code, _)| code);
            for name in IO {
                assert!(
                    !code.contains(name),
                    "{} names `{name}`, but it must stay free of I/O",
                    path.display()
                );
            }
        }
    }
}
