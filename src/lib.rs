//! Pulls a sample out of a MySQL or Postgres database into a SQL file or another database of the
//! same kind, keeping every reference intact.

pub(crate) mod advice;
pub(crate) mod config;
pub mod db;
pub mod extract;
pub mod fake;
pub(crate) mod interrupt;
mod lock;
pub mod output;
pub(crate) mod plan;
pub mod progress;
pub mod report;
pub mod rewrite;
mod run;
pub mod sanitize;
pub(crate) mod schema;
pub(crate) mod since;
pub mod sql;
pub(crate) mod tui;

pub use config::Config;
// `tapas::source` moved to `tapas::db`; this keeps the old path until the tests move.
pub use db::source;
pub use extract::Options;
pub use output::Output;
pub use plan::Plan;
pub use run::{
    Prepared, explain, forecast, foreign_keys, init_config, lint_source, load_plan, plan_command,
    run, run_command, run_with_board, run_with_tui, sanitize_command, validate_command,
};
pub use schema::ForeignKey;
pub use since::Since;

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
        "advice",
        "report.rs",
        "db/dialect.rs",
        "db/mysql/syntax.rs",
        "db/postgres/syntax.rs",
    ];

    /// The modules at the crate's root that talk to a database, a file, the terminal or the
    /// signals.
    const IO_MODULES: &[&str] = &[
        "extract",
        "interrupt",
        "output",
        "progress",
        "rewrite",
        "run",
        "tui",
    ];

    /// The items of `db`, and of `db/mysql` and `db/postgres`, that talk to a database. The rest
    /// of `db` (`Dialect`, `Endpoint`, the hints' words) is pure.
    const DB_IO: &[&str] = &[
        "catalog",
        "connect",
        "Connected",
        "pool",
        "Pool",
        "rows",
        "session",
        "Session",
        "source",
        "Source",
    ];

    /// What only `db/` names: the drivers, and the variants that tell the databases apart.
    const DB_TEXT: &[&str] = &[
        "mysql_async",
        "tokio_postgres",
        "Dialect::MySql",
        "Dialect::Postgres",
        "Dialect::{",
        "Dialect::*",
    ];

    /// What only code that does I/O names: the runtime, the drivers and the screen.
    const IO_TEXT: &[&str] = &[
        "tokio",
        "mysql_async",
        "tokio_postgres",
        "ratatui",
        ".await",
    ];

    /// The code of a file: the text above its `tests` module, without its comment lines and the
    /// one-line `use`s compiled only for tests.
    fn code(path: &Path) -> String {
        let text = fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("{} is unreadable: {error}", path.display()));
        let above_tests = text
            .split_once("#[cfg(test)]\nmod tests {")
            .map_or(text.as_str(), |(code, _)| code);
        let mut lines = Vec::new();
        let mut for_tests = false;
        for line in above_tests.lines() {
            let line_for_tests = for_tests && line.trim_start().starts_with("use ");
            for_tests = line.trim() == "#[cfg(test)]";
            if !(for_tests || line_for_tests || line.trim_start().starts_with("//")) {
                lines.push(line);
            }
        }
        lines.join("\n")
    }

    /// The items a path names after a prefix: the ones in `{...}`, or the one identifier.
    fn items(rest: &str) -> Vec<&str> {
        let Some(group) = rest.strip_prefix('{') else {
            let end = rest.find(|c: char| !c.is_alphanumeric() && c != '_' && c != '*');
            return vec![&rest[..end.unwrap_or(rest.len())]];
        };
        let mut items = Vec::new();
        let (mut depth, mut start) = (0, 0);
        for (index, c) in group.char_indices() {
            match c {
                '{' => depth += 1,
                '}' if depth == 0 => {
                    items.push(group[start..index].trim());
                    break;
                }
                '}' => depth -= 1,
                ',' if depth == 0 => {
                    items.push(group[start..index].trim());
                    start = index + 1;
                }
                _ => {}
            }
        }
        items.retain(|item| !item.is_empty());
        items
    }

    /// The names at the crate's root that lead to I/O: the modules, what `lib.rs` re-exports
    /// from them, such as `Options` and `run_command`, and what it re-exports of `db`'s I/O.
    ///
    /// # Panics
    ///
    /// Panics if a listed module is gone, so a stale list fails loudly.
    fn io_roots() -> Vec<String> {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for module in IO_MODULES {
            assert!(
                src.join(format!("{module}.rs")).is_file() || src.join(module).is_dir(),
                "`{module}` is listed in IO_MODULES, but src/ has no such module; update the list"
            );
        }
        let lib = code(&src.join("lib.rs"));
        let mut roots: Vec<String> = IO_MODULES.iter().map(|name| name.to_string()).collect();
        for statement in lib.split(';') {
            let Some(path) = statement.trim().strip_prefix("pub use ") else {
                continue;
            };
            let Some((module, rest)) = path.split_once("::") else {
                continue;
            };
            for item in items(rest) {
                let name = item
                    .rsplit([' ', ':'])
                    .next()
                    .expect("rsplit yields a piece");
                if IO_MODULES.contains(&module) || (module == "db" && DB_IO.contains(&name)) {
                    roots.push(name.to_string());
                }
            }
        }
        roots
    }

    /// The names `code` reaches at the crate's root: after `crate::`, after enough `super::` to
    /// climb from a module `depth` levels down, and after an alias such as `use crate as root;`.
    fn root_names(code: &str, depth: usize) -> Vec<&str> {
        let mut prefixes = vec!["crate::".to_string(), "super::".repeat(depth)];
        for (index, _) in code.match_indices("crate as ") {
            let alias = items(&code[index + "crate as ".len()..])[0];
            prefixes.push(format!("{alias}::"));
        }
        let mut names = Vec::new();
        for prefix in &prefixes {
            for (index, _) in code.match_indices(prefix.as_str()) {
                let before = code[..index].chars().next_back();
                if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == ':') {
                    continue;
                }
                for item in items(&code[index + prefix.len()..]) {
                    names.push(item.split([':', ' ']).next().expect("split yields a piece"));
                }
            }
        }
        names
    }

    /// The names `code` reaches inside `db` and its databases' folders: after `db::`,
    /// `mysql::` and `postgres::`, and after `super::`, which inside `db/` climbs to them.
    fn db_names(code: &str) -> Vec<&str> {
        let mut names = Vec::new();
        for prefix in ["db::", "mysql::", "postgres::", "super::"] {
            for (index, _) in code.match_indices(prefix) {
                let before = code[..index].chars().next_back();
                if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                    continue;
                }
                for item in items(&code[index + prefix.len()..]) {
                    names.push(item.split([':', ' ']).next().expect("split yields a piece"));
                }
            }
        }
        names
    }

    /// The `.rs` files among `paths`, relative to `src/`, and in the folders among them.
    ///
    /// # Panics
    ///
    /// Panics if a path is neither a folder nor a `.rs` file, so a stale list fails loudly.
    fn rust_files(paths: &[&str]) -> Vec<PathBuf> {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for path in paths {
            let full = src.join(path);
            assert!(
                full.is_dir() || (full.is_file() && path.ends_with(".rs")),
                "`{path}` is listed, but src/{path} is no folder or .rs file; update the list"
            );
        }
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
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let io_roots = io_roots();
        for path in rust_files(PURE) {
            // Tests may use the runtime and the drivers; only the code must stay pure.
            if path.ends_with("tests.rs") {
                continue;
            }
            let code = code(&path);
            let relative = path.strip_prefix(&src).expect("the files are in src/");
            // `plan.rs` and `sql/mod.rs` are one level down, `sql/select.rs` two.
            let depth = relative.components().count() - usize::from(path.ends_with("mod.rs"));
            for name in root_names(&code, depth) {
                assert!(
                    !io_roots.iter().any(|root| root == name),
                    "{} reaches `{name}` at the crate's root, which does I/O, but it must stay \
                     free of I/O",
                    path.display()
                );
            }
            for name in db_names(&code) {
                assert!(
                    !DB_IO.contains(&name),
                    "{} reaches `{name}` in db, which talks to a database, but it must stay free \
                     of I/O",
                    path.display()
                );
            }
            for name in IO_TEXT {
                assert!(
                    !code.contains(name),
                    "{} names `{name}`, but it must stay free of I/O",
                    path.display()
                );
            }
        }
    }

    /// Only `db/` knows which databases exist: the rest names no driver and no `Dialect`
    /// variant, and asks `Dialect` instead.
    #[test]
    fn only_db_names_a_database() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for path in rust_files(&[""]) {
            if path.starts_with(src.join("db")) || path.ends_with("tests.rs") {
                continue;
            }
            let code = code(&path);
            for name in DB_TEXT {
                assert!(
                    !code.contains(name),
                    "{} names `{name}`, but only src/db/ may tell the databases apart",
                    path.display()
                );
            }
        }
    }
}
