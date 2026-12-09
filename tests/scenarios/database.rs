//! The database a scenario runs on, as each test binary provides it.

use std::ops::RangeInclusive;

use anyhow::Result;

/// A kind of database server, and a connection to one of its databases. `tests/mysql/` and
/// `tests/postgres/` each implement it in their `support.rs`, and run every scenario through it.
///
/// Where the databases really differ, in a type's name or an error's words, this trait says so,
/// so that no scenario asks which database it runs on.
#[allow(
    async_fn_in_trait,
    reason = "the scenarios use it through generics, never `Send` bounds"
)]
pub trait Database: Sized {
    /// The scheme of the database's URLs, which is also how tapas names it in an error.
    const SCHEME: &'static str;
    /// The character that quotes a table or column name.
    const QUOTE: char;
    /// The type of a date and time without a time zone.
    const DATETIME: &'static str;
    /// The type of a date and time with a time zone, or that the database stores in UTC.
    const DATETIME_WITH_ZONE: &'static str;
    /// The statement that updates the statistics of the tables named after it.
    const ANALYZE: &'static str;
    /// What tapas adds to an error that says the source or the target has no tables, blank line
    /// included; empty if it adds nothing.
    const NO_TABLES_HINT: &'static str;

    /// The URL of the test server, with a user that can create databases and no database in the
    /// path; or nothing, when the tests should skip. A missing URL fails under CI.
    fn url() -> Option<String>;

    /// Drops the database `name` on the server at `base` if it exists, creates it afresh, runs
    /// `sql` in it, and returns a connection to it.
    async fn create(base: &str, name: &str, sql: &str) -> Result<Self>;

    /// Drops the database `name` on the server at `base`, closing whatever is still connected
    /// to it.
    async fn drop_database(base: &str, name: &str) -> Result<()>;

    /// Runs `sql`, one statement or several, in this connection's database.
    async fn execute(&mut self, sql: &str) -> Result<()>;

    /// The estimates the catalogs may give of a table of `rows` rows, just analyzed.
    fn estimates(rows: u64) -> RangeInclusive<u64>;

    /// A table of the numbers from 1 to `count`, in a column `i`, to seed rows from, as in
    /// `INSERT INTO users SELECT i FROM {series}`.
    fn series(count: u32) -> String;

    /// A `where` condition that holds once the database has waited `seconds`.
    fn sleep(seconds: u32) -> String;
}
