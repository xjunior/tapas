//! The database a scenario runs on, as each test binary provides it.

use std::ops::RangeInclusive;

use anyhow::{Context, Result};
use tapas::db::{Dialect, Side};
use tapas::output::Conflict;

/// A setting of the sessions tapas opens on one side.
pub struct SessionSetting {
    /// The side whose sessions have it.
    pub side: Side,
    /// The query that reads it.
    pub query: &'static str,
    /// What the query returns when tapas set it.
    pub tapas: &'static str,
    /// The statement that gives the database `name` a value of its own other than tapas's, where
    /// the server's default isn't already.
    pub own_value: Option<fn(name: &str) -> String>,
    /// What a URL adds to set its own, and what the query then returns; nothing where the driver
    /// gives a URL no way to set it.
    pub from_url: Option<(&'static str, &'static str)>,
}

/// A lock that holds queries on the server until the test lets them go.
pub struct Gate {
    /// The statement that closes it, for the session that runs it.
    pub close: String,
    /// A `where` condition that waits while it is closed, and then holds.
    pub wait: String,
    /// A query that counts the sessions waiting at it.
    pub waiting: String,
    /// The statement that opens it, in the session that closed it.
    pub open: String,
}

/// The rows a query returned, each value as text, or `None` for NULL.
pub type Rows = Vec<Vec<Option<String>>>;

/// A kind of database server, and a connection to one of its databases. `tests/mysql/` and
/// `tests/postgres/` each implement it in their `support.rs`, and run every scenario through it.
///
/// Where the databases really differ, in a type's name or an error's words, this trait says so,
/// so that no scenario asks which database it runs on.
pub trait Database: Sized {
    /// The scheme of the database's URLs, which is also how tapas names it in an error.
    const SCHEME: &'static str;
    /// The SQL the database speaks.
    const DIALECT: Dialect;
    /// The character that quotes a table or column name.
    const QUOTE: char;
    /// The type of a whole number that is never negative, where the database has one.
    const UNSIGNED_INT: &'static str;
    /// The type of a string of bytes.
    const BINARY: &'static str;
    /// The type of a UUID, or of its text where the database has none.
    const UUID: &'static str;
    /// The type of an id the database numbers itself when a row comes without one.
    const AUTO_ID: &'static str;
    /// The type of a date and time without a time zone.
    const DATETIME: &'static str;
    /// The type of a date and time with a time zone, or that the database stores in UTC.
    const DATETIME_WITH_ZONE: &'static str;
    /// The statement that updates the statistics of the tables named after it.
    const ANALYZE: &'static str;
    /// The name the catalogs give a `VARCHAR` column's type.
    const VARCHAR: &'static str;
    /// What the database's error says when a user lacks the privilege to read a table.
    const PERMISSION_DENIED: &'static str;
    /// Whether `--create` gives a table it makes the source's foreign keys. On Postgres it makes
    /// the columns and the primary key only, as `docs/limitations.md` says.
    const CREATE_KEEPS_FOREIGN_KEYS: bool;
    /// The function that names the schema `information_schema` lists the tables of.
    const CURRENT_SCHEMA: &'static str;
    /// The statement that starts a transaction.
    const BEGIN: &'static str;
    /// What the database's error starts with when a row repeats a key.
    const DUPLICATE_KEY: &'static str;
    /// What tapas adds to an error that says the source or the target has no tables, blank line
    /// included; empty if it adds nothing.
    const NO_TABLES_HINT: &'static str;
    /// The words between an INSERT's columns and its rows.
    const VALUES: &'static str;
    /// The words that start the clause of an INSERT that says what to do with a row whose key
    /// the table holds already.
    const ON_CONFLICT: &'static str;
    /// The database every server has, for a URL that must name one.
    const ADMIN_DATABASE: &'static str;
    /// What the database's error says when it refuses a user's password.
    const WRONG_PASSWORD: &'static str;
    /// Whether a URL can name its server by an IPv6 address, like `[::1]`.
    const IPV6_HOSTS: bool;
    /// The session timeout tapas sets on this database for a long run, as `docs/tuning.md` lists
    /// it.
    const LONG_RUN_SETTING: SessionSetting;
    /// Values a `BIT` column can't hold, as a `value` rule spells them, each with what tapas's
    /// refusal says of the column.
    const REFUSED_BIT_VALUES: &'static [(&'static str, &'static str)];

    /// The URL of the test server, with a user that can create databases and no database in the
    /// path; or nothing, when the tests should skip. A missing URL fails under CI.
    fn url() -> Option<String>;

    /// The other ways a URL names the database `name` on the server at `base`, besides
    /// `{base}/{name}`: each is that same database, as this kind of server reads its URLs.
    fn other_spellings(base: &str, name: &str) -> Vec<String>;

    /// Two URLs of the database `name` that list the servers `first`, which starts with the scheme
    /// and the user, and `second` in opposite orders; nothing where a URL names one server only.
    fn reordered_hosts(first: &str, second: &str, name: &str) -> Option<(String, String)>;

    /// Connects to the database at `url`.
    async fn connect(url: &str) -> Result<Self>;

    /// Drops the database `name` on the server at `base` if it exists, creates it afresh, runs
    /// `sql` in it, and returns a connection to it.
    async fn create(base: &str, name: &str, sql: &str) -> Result<Self>;

    /// Drops the database `name` on the server at `base`, closing whatever is still connected
    /// to it.
    async fn drop_database(base: &str, name: &str) -> Result<()>;

    /// Runs `sql`, one statement or several, in this connection's database.
    async fn execute(&mut self, sql: &str) -> Result<()>;

    /// The rows `query` returns.
    async fn rows(&mut self, query: &str) -> Result<Rows>;

    /// The one value `query` returns, as text.
    async fn scalar(&mut self, query: &str) -> Result<String> {
        self.rows(query)
            .await?
            .into_iter()
            .next()
            .and_then(|row| row.into_iter().next().flatten())
            .with_context(|| format!("`{query}` returned no value"))
    }

    /// The number of rows of `table`.
    async fn count(&mut self, table: &str) -> Result<u64> {
        let count = self
            .scalar(&format!("SELECT COUNT(*) FROM {table}"))
            .await?;
        Ok(count.parse()?)
    }

    /// Creates `user`, with the password `pw`, who sees the tables of the database `name` but can
    /// read no row of them, and returns the URL of the database as that user.
    async fn create_user_who_cannot_read(base: &str, name: &str, user: &str) -> Result<String>;

    /// Creates `user`, with the password `pw`, who reads the tables of the database `name` but
    /// whom its server won't tell what it is, and returns the URL of the database as that user;
    /// nothing where a server tells every user.
    async fn create_user_the_server_wont_name_itself_to(
        base: &str,
        name: &str,
        user: &str,
    ) -> Result<Option<String>>;

    /// Drops `user`.
    async fn drop_user(base: &str, user: &str) -> Result<()>;

    /// The estimates the catalogs may give of a table of `rows` rows, just analyzed.
    fn estimates(rows: u64) -> RangeInclusive<u64>;

    /// The expression that turns the text `text` into bytes.
    fn bytes(text: &str) -> String;

    /// How a `value` rule spells `bits`, zeros and ones, for a `BIT` column: as the string of
    /// bits, or as the number they make where the column holds a number.
    fn bit_value(bits: &str) -> String;

    /// The statement that sets the secret the fakes are made with to the literal `secret`.
    fn set_secret(secret: &str) -> String;

    /// The statements a SQL file of the sample empties `tables` with, in that order.
    fn truncate(tables: &[&str]) -> String;

    /// A table of the numbers from 1 to `count`, in a column `i`, to seed rows from, as in
    /// `INSERT INTO users SELECT i FROM {series}`.
    fn series(count: u32) -> String;

    /// A `where` condition that holds once the database has waited `seconds`.
    fn sleep(seconds: f64) -> String;

    /// The gate of the database `name`.
    fn gate(name: &str) -> Gate;

    /// How tapas writes the whole number `number` in the SQL it sends the database.
    fn literal(number: i64) -> String;

    /// What follows the rows of an INSERT that tapas writes with `on_conflict` into a table of
    /// `columns`, the first of them its key, up to its semicolon.
    fn conflict_clause(on_conflict: Conflict, columns: &[&str]) -> String;

    /// What the database's error says when a value is too long for `column`, a
    /// `VARCHAR(length)`.
    fn too_long(column: &str, length: u32) -> String;

    /// What the database's error says when a row breaks the check constraint `name`.
    fn check_violated(name: &str) -> String;

    /// What the database's error says when an INSERT names a column `table` lacks.
    fn unknown_target_column(table: &str, column: &str) -> String;

    /// A query that counts the sessions waiting for a lock in the database `name`.
    fn lock_waits(name: &str) -> String;

    /// What the database's error says when a query names a column its table lacks.
    fn unknown_column(column: &str) -> String;

    /// A query that counts the other sessions connected to the database `name`, only those
    /// running a statement `LIKE` `running` when it is given.
    fn sessions(name: &str, running: Option<&str>) -> String;

    /// Ends the sessions [`Database::sessions`] counts, from the server's side, and returns how
    /// many it ended.
    async fn end_sessions(&mut self, name: &str, running: Option<&str>) -> Result<u64>;
}
