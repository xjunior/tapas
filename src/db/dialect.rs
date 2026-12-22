//! The SQL a database speaks. [`Syntax`] is what each dialect knows about itself; [`Dialect`]
//! picks one at run time.

use std::fmt::{self, Display, Formatter};

use super::mysql::syntax::MySql;
use super::postgres::syntax::Postgres;
use super::{mysql, postgres};
use crate::schema::{TableDefinition, Trigger, TypeFamily};
use crate::sql::{Kind, OnConflict};

/// The SQL literal for a missing value.
pub const NULL: &[u8] = b"NULL";

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

/// The SQL a database speaks. MySQL is the default: what `tapas plan` writes without a source, and
/// what a sanitizer with no rules is made for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Dialect {
    /// MySQL: `` `name` ``, `'it\'s'`, `X'00ff'`.
    #[default]
    MySql,
    /// PostgreSQL: `"name"`, `'it''s'`, `'\x00ff'`.
    Postgres,
}

/// What one dialect knows about its own SQL. A new dialect implements this, and the compiler
/// points to the `match`es on [`Dialect`] that need a new arm.
pub(crate) trait Syntax {
    /// The name users know the database by.
    const NAME: &'static str;
    /// The character that quotes a table or column name, doubled inside the name.
    const QUOTE: u8;
    /// What a binary literal starts with, before its hex digits and a closing quote.
    const BINARY_PREFIX: &'static [u8];
    /// The binary literal of no bytes: `BINARY_PREFIX` and the closing quote.
    const EMPTY_BINARY: &'static [u8];
    /// Whether a backslash escapes the byte after it inside a text literal.
    const BACKSLASH_ESCAPES: bool;
    /// What follows the column list of an INSERT.
    const VALUES_CLAUSE: &'static [u8];
    /// What a SQL file of the sample starts with: the settings that let its INSERTs load in any
    /// order.
    const FILE_HEADER: &'static [u8];
    /// The query that lists the foreign keys between tables of the current database or schema,
    /// one row per column: constraint, table, column, parent table, parent column. Rows come
    /// ordered by table and constraint, and by the column's position in the key.
    const FOREIGN_KEYS_QUERY: &'static str;
    /// The query that lists the primary keys of the tables of the current database or schema, one
    /// row per column: table, column. Rows come ordered by table, and by the column's position in
    /// the key.
    const PRIMARY_KEYS_QUERY: &'static str;
    /// The query that lists the base tables of the current database or schema with their
    /// columns, one row per column: table, column, and the table's estimated rows. Reads
    /// the catalogs only, never a table. A table with no columns has one row, without a column.
    /// Rows come ordered by table, and by the column's position.
    const SCHEMA_QUERY: &'static str;
    /// The query that says which database a connection reached, in one row: equal for two
    /// connections to the same database on the same server, whatever host or route each took, and
    /// different for any other two. A user with no privilege can run it.
    const IDENTITY_QUERY: &'static str;
    /// The query that lists the columns of tables in the current database, split around the
    /// list of table names: name, type, and the most characters a value holds.
    const COLUMNS_QUERY: (&'static [u8], &'static [u8]);
    /// Opens, separates and closes the concatenation of a template's pieces. A NULL piece makes
    /// the whole value NULL.
    const CONCAT: (&'static [u8], &'static [u8], &'static [u8]);
    /// The statement that starts a transaction.
    const BEGIN: &'static str;
    /// Whether a statement that drops, creates or empties a table commits the transaction it runs
    /// in, so a run must start a new one after it.
    const DDL_COMMITS: bool;
    /// Whether tapas reads the database's EXPLAIN: how it would run a query, and how many rows it
    /// expects, without running it.
    const EXPLAINS: bool;
    /// Whether one TRUNCATE empties several tables at once, instead of one statement per table.
    const TRUNCATES_TOGETHER: bool;
    /// Whether a target database runs the footer of a SQL file before its last commit, for what the
    /// copied rows need besides the settings, which end with the connection.
    const RUNS_FOOTER: bool;
    /// The type of the key of the table where `tapas sanitize` notes the tables it finished.
    const DONE_TABLE_KEY: &'static str;

    /// Appends `bytes` to `out` as a quoted text literal.
    fn push_text(out: &mut Vec<u8>, bytes: &[u8]);

    /// Appends the value a text `literal` stands for to `out`: the reverse of `push_text`.
    fn push_raw_text(out: &mut Vec<u8>, literal: &[u8]);

    /// Appends what follows the rows of an INSERT into `columns` so a clashing row is handled as
    /// `on_conflict` says: a newline and the clause, or nothing for `Fail`.
    fn push_on_conflict(out: &mut Vec<u8>, on_conflict: OnConflict<'_>, columns: &[String]);

    /// What a SQL file of the sample ends with, after the INSERTs into `tables`: the settings put
    /// back, and whatever else the copied rows need.
    fn file_footer(tables: &[&str]) -> Vec<u8>;

    /// The statements that create `triggers`, in that order, each as its source reads it.
    fn create_triggers(triggers: &[Trigger]) -> Vec<String>;

    /// Appends `statement` to `out`, the text of a SQL file, ended so the database's client runs
    /// it as one statement even when it holds statements of its own, as a trigger's body does.
    fn end_in_file(out: &mut String, statement: &str);

    /// The date `amount` `unit`s before today, as an expression.
    fn cutoff(amount: u32, unit: &str) -> String;

    /// The statement that gives the session `secret`, a quoted literal, for fakes to start from.
    fn set_secret(secret: &str) -> String;

    /// The hex SHA-256 of the session's secret, `:name:` and `value` in lowercase, as an
    /// expression.
    fn fake_hash(name: &str, value: &str) -> String;

    /// The number that the eight hex digits of `hash` from `start` make, up to 2^32 - 1.
    fn hash_number(hash: &str, start: usize) -> String;

    /// The hex digit of `hash` at `index`, as a number from 0 to 9.
    fn hash_digit(hash: &str, index: usize) -> String;

    /// The `choice`th of `list`, a list of literals, counting from 1.
    fn pick(choice: &str, list: &str) -> String;

    /// The `length` characters of `text` from `start`, counting from 1.
    fn substring(text: &str, start: usize, length: usize) -> String;

    /// `expression` as text.
    fn as_text(expression: &str) -> String;

    /// The truth of `condition` as a number: 1 or 0.
    fn truth_as_number(condition: &str) -> String;

    /// What the text expression `value` becomes to be assigned to a column of `data_type`, whose
    /// type is of `family`.
    fn assigned(value: String, family: TypeFamily, data_type: &str) -> String;

    /// What a column of the type `name` holds. `name` is as the catalog spells it, in lowercase
    /// and without a size.
    fn type_family(name: &str) -> TypeFamily;

    fn push_identifier(out: &mut Vec<u8>, name: &str) {
        out.push(Self::QUOTE);
        for &byte in name.as_bytes() {
            if byte == Self::QUOTE {
                out.push(Self::QUOTE);
            }
            out.push(byte);
        }
        out.push(Self::QUOTE);
    }

    fn push_literal(out: &mut Vec<u8>, kind: Kind, bytes: &[u8]) {
        match kind {
            Kind::Number => out.extend_from_slice(bytes),
            Kind::Binary => {
                out.reserve(Self::BINARY_PREFIX.len() + bytes.len() * 2 + 1);
                out.extend_from_slice(Self::BINARY_PREFIX);
                for &byte in bytes {
                    out.push(HEX_DIGITS[usize::from(byte >> 4)]);
                    out.push(HEX_DIGITS[usize::from(byte & 0x0f)]);
                }
                out.push(b'\'');
            }
            Kind::Text => Self::push_text(out, bytes),
        }
    }

    fn push_raw(out: &mut Vec<u8>, kind: Kind, literal: &[u8]) {
        match kind {
            Kind::Number => out.extend_from_slice(literal),
            Kind::Binary => {
                let hex = &literal[Self::BINARY_PREFIX.len()..literal.len() - 1];
                for [high, low] in hex.as_chunks::<2>().0 {
                    out.push(hex_value(*high) << 4 | hex_value(*low));
                }
            }
            Kind::Text => Self::push_raw_text(out, literal),
        }
    }

    fn columns_query(tables: &[&str]) -> Vec<u8> {
        let (start, end) = Self::COLUMNS_QUERY;
        let mut out = start.to_vec();
        for (index, table) in tables.iter().enumerate() {
            if index > 0 {
                out.extend_from_slice(b", ");
            }
            Self::push_text(&mut out, table.as_bytes());
        }
        out.extend_from_slice(end);
        out
    }

    fn split_insert(statement: &[u8]) -> Vec<Vec<u8>> {
        // The first line names the table and columns; each row is a `(...)` after it. Only quoted
        // literals can hold parentheses, so a scan that skips them finds every row. The last row
        // isn't followed by a comma: what comes after it is the conflict clause, if any, which
        // every row takes along.
        let Some(newline) = statement.iter().position(|&byte| byte == b'\n') else {
            return Vec::new();
        };
        let head = &statement[..=newline];
        let mut rows = Vec::new();
        let mut quoted = false;
        let mut escaped = false;
        let mut row_start = 0;
        let mut tail: &[u8] = b"";
        for (index, &byte) in statement.iter().enumerate().skip(head.len()) {
            if quoted {
                // A doubled quote ends the literal and starts it again, which leaves it open.
                if escaped {
                    escaped = false;
                } else if Self::BACKSLASH_ESCAPES && byte == b'\\' {
                    escaped = true;
                } else if byte == b'\'' {
                    quoted = false;
                }
                continue;
            }
            match byte {
                b'\'' => quoted = true,
                b'(' => row_start = index,
                b')' => {
                    rows.push(&statement[row_start..=index]);
                    if statement.get(index + 1) != Some(&b',') {
                        let rest = &statement[index + 1..];
                        tail = rest.strip_suffix(b";\n").unwrap_or(rest);
                        break;
                    }
                }
                _ => {}
            }
        }
        rows.into_iter()
            .map(|row| {
                let mut one = Vec::with_capacity(head.len() + row.len() + tail.len() + 2);
                one.extend_from_slice(head);
                one.extend_from_slice(row);
                one.extend_from_slice(tail);
                one.extend_from_slice(b";\n");
                one
            })
            .collect()
    }
}

fn hex_value(digit: u8) -> u8 {
    match digit {
        b'0'..=b'9' => digit - b'0',
        b'a'..=b'f' => digit - b'a' + 10,
        _ => panic!("push_literal writes lowercase hex, not {digit}"),
    }
}

impl Dialect {
    /// Picks the dialect of the database at `url` from its scheme: `mysql://`, or `postgres://`
    /// or `postgresql://`.
    #[must_use]
    pub fn from_url(url: &str) -> Option<Self> {
        let (scheme, _) = url.split_once("://")?;
        match scheme {
            "mysql" => Some(Dialect::MySql),
            "postgres" | "postgresql" => Some(Dialect::Postgres),
            _ => None,
        }
    }

    /// The binary literal of no bytes, as `literal` writes it.
    #[must_use]
    pub fn empty_binary(self) -> &'static [u8] {
        match self {
            Dialect::MySql => MySql::EMPTY_BINARY,
            Dialect::Postgres => Postgres::EMPTY_BINARY,
        }
    }

    /// Opens, separates and closes the concatenation of a template's pieces.
    #[must_use]
    pub fn concat(self) -> (&'static [u8], &'static [u8], &'static [u8]) {
        match self {
            Dialect::MySql => MySql::CONCAT,
            Dialect::Postgres => Postgres::CONCAT,
        }
    }

    /// The date `amount` `unit`s before today, as an expression.
    #[must_use]
    pub fn cutoff(self, amount: u32, unit: &str) -> String {
        match self {
            Dialect::MySql => MySql::cutoff(amount, unit),
            Dialect::Postgres => Postgres::cutoff(amount, unit),
        }
    }

    /// The statement that starts a transaction.
    #[must_use]
    pub fn begin(self) -> &'static str {
        match self {
            Dialect::MySql => MySql::BEGIN,
            Dialect::Postgres => Postgres::BEGIN,
        }
    }

    /// Whether a statement that drops, creates or empties a table commits the transaction it runs
    /// in.
    #[must_use]
    pub fn ddl_commits(self) -> bool {
        match self {
            Dialect::MySql => MySql::DDL_COMMITS,
            Dialect::Postgres => Postgres::DDL_COMMITS,
        }
    }

    /// Whether tapas reads the database's EXPLAIN: how it would run a query, and how many rows it
    /// expects, without running it.
    #[must_use]
    pub fn explains(self) -> bool {
        match self {
            Dialect::MySql => MySql::EXPLAINS,
            Dialect::Postgres => Postgres::EXPLAINS,
        }
    }

    /// Whether a target database runs the footer of a SQL file before its last commit.
    #[must_use]
    pub fn runs_footer(self) -> bool {
        match self {
            Dialect::MySql => MySql::RUNS_FOOTER,
            Dialect::Postgres => Postgres::RUNS_FOOTER,
        }
    }

    /// Whether one TRUNCATE empties several tables at once.
    #[must_use]
    pub fn truncates_together(self) -> bool {
        match self {
            Dialect::MySql => MySql::TRUNCATES_TOGETHER,
            Dialect::Postgres => Postgres::TRUNCATES_TOGETHER,
        }
    }

    /// Returns the statements that create the tables of `definitions`, none of which exists, in
    /// the order to run them. MySQL's own definition of a table is one statement; Postgres has
    /// none, so each database builds its own.
    #[must_use]
    pub fn create_tables(self, definitions: &[TableDefinition]) -> Vec<String> {
        match self {
            Dialect::MySql => mysql::ddl::create_tables(definitions),
            Dialect::Postgres => postgres::ddl::create_tables(definitions),
        }
    }

    /// Returns the statements that create the tables of `definitions` that don't exist, and
    /// leave the others as they are, in the order to run them.
    #[must_use]
    pub fn create_missing_tables(self, definitions: &[TableDefinition]) -> Vec<String> {
        match self {
            Dialect::MySql => mysql::ddl::create_missing_tables(definitions),
            Dialect::Postgres => postgres::ddl::create_missing_tables(definitions),
        }
    }

    /// The type of the key of the table where `tapas sanitize` notes the tables it finished.
    #[must_use]
    pub fn done_table_key(self) -> &'static str {
        match self {
            Dialect::MySql => MySql::DONE_TABLE_KEY,
            Dialect::Postgres => Postgres::DONE_TABLE_KEY,
        }
    }

    /// The statement that gives the session `secret`, a quoted literal, for fakes to start from.
    #[must_use]
    pub fn set_secret(self, secret: &str) -> String {
        match self {
            Dialect::MySql => MySql::set_secret(secret),
            Dialect::Postgres => Postgres::set_secret(secret),
        }
    }

    /// The hex SHA-256 of the session's secret, `:name:` and `value` in lowercase, as an
    /// expression.
    #[must_use]
    pub fn fake_hash(self, name: &str, value: &str) -> String {
        match self {
            Dialect::MySql => MySql::fake_hash(name, value),
            Dialect::Postgres => Postgres::fake_hash(name, value),
        }
    }

    /// The number that the eight hex digits of `hash` from `start` make, up to 2^32 - 1.
    #[must_use]
    pub fn hash_number(self, hash: &str, start: usize) -> String {
        match self {
            Dialect::MySql => MySql::hash_number(hash, start),
            Dialect::Postgres => Postgres::hash_number(hash, start),
        }
    }

    /// The hex digit of `hash` at `index`, as a number from 0 to 9.
    #[must_use]
    pub fn hash_digit(self, hash: &str, index: usize) -> String {
        match self {
            Dialect::MySql => MySql::hash_digit(hash, index),
            Dialect::Postgres => Postgres::hash_digit(hash, index),
        }
    }

    /// The `choice`th of `list`, a list of literals, counting from 1.
    #[must_use]
    pub fn pick(self, choice: &str, list: &str) -> String {
        match self {
            Dialect::MySql => MySql::pick(choice, list),
            Dialect::Postgres => Postgres::pick(choice, list),
        }
    }

    /// The `length` characters of `text` from `start`, counting from 1.
    #[must_use]
    pub fn substring(self, text: &str, start: usize, length: usize) -> String {
        match self {
            Dialect::MySql => MySql::substring(text, start, length),
            Dialect::Postgres => Postgres::substring(text, start, length),
        }
    }

    /// `expression` as text.
    #[must_use]
    pub fn as_text(self, expression: &str) -> String {
        match self {
            Dialect::MySql => MySql::as_text(expression),
            Dialect::Postgres => Postgres::as_text(expression),
        }
    }

    /// The truth of `condition` as a number: 1 or 0.
    #[must_use]
    pub fn truth_as_number(self, condition: &str) -> String {
        match self {
            Dialect::MySql => MySql::truth_as_number(condition),
            Dialect::Postgres => Postgres::truth_as_number(condition),
        }
    }

    /// What the text expression `value` becomes to be assigned to a column of `data_type`, whose
    /// type is of `family`.
    #[must_use]
    pub fn assigned(self, value: String, family: TypeFamily, data_type: &str) -> String {
        match self {
            Dialect::MySql => MySql::assigned(value, family, data_type),
            Dialect::Postgres => Postgres::assigned(value, family, data_type),
        }
    }

    /// What a column of `data_type` holds, as the catalog names it, in any case and with or
    /// without a size: `YEAR`, `int(11)`, `double precision`.
    #[must_use]
    pub fn type_family(self, data_type: &str) -> TypeFamily {
        let name = data_type.split('(').next().unwrap_or_default().trim();
        let name = name.to_ascii_lowercase();
        match self {
            Dialect::MySql => MySql::type_family(&name),
            Dialect::Postgres => Postgres::type_family(&name),
        }
    }
}

impl Display for Dialect {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Dialect::MySql => MySql::NAME,
            Dialect::Postgres => Postgres::NAME,
        })
    }
}

/// Quotes a table or column name.
#[must_use]
pub fn identifier(dialect: Dialect, name: &str) -> String {
    let mut out = Vec::with_capacity(name.len() + 2);
    push_identifier(&mut out, dialect, name);
    String::from_utf8(out).expect("quoting only adds ASCII to a str")
}

/// Appends `name` to `out`, quoted as a table or column name.
pub fn push_identifier(out: &mut Vec<u8>, dialect: Dialect, name: &str) {
    match dialect {
        Dialect::MySql => MySql::push_identifier(out, name),
        Dialect::Postgres => Postgres::push_identifier(out, name),
    }
}

/// Writes a value read with the text protocol as a SQL literal.
#[must_use]
pub fn literal(dialect: Dialect, kind: Kind, value: Option<&[u8]>) -> Vec<u8> {
    let Some(bytes) = value else {
        return NULL.to_vec();
    };
    let capacity = match kind {
        Kind::Number => bytes.len(),
        Kind::Text => bytes.len() + 2,
        Kind::Binary => bytes.len() * 2 + 4,
    };
    let mut out = Vec::with_capacity(capacity);
    push_literal(&mut out, dialect, kind, bytes);
    out
}

/// Appends `bytes`, a value read with the text protocol, to `out` as a SQL literal.
pub fn push_literal(out: &mut Vec<u8>, dialect: Dialect, kind: Kind, bytes: &[u8]) {
    match dialect {
        Dialect::MySql => MySql::push_literal(out, kind, bytes),
        Dialect::Postgres => Postgres::push_literal(out, kind, bytes),
    }
}

/// Appends the value a non-NULL `literal` of this kind stands for to `out`: the reverse of
/// `push_literal`.
pub fn push_raw(out: &mut Vec<u8>, dialect: Dialect, kind: Kind, literal: &[u8]) {
    match dialect {
        Dialect::MySql => MySql::push_raw(out, kind, literal),
        Dialect::Postgres => Postgres::push_raw(out, kind, literal),
    }
}

/// Builds the query that lists the columns of `tables` in the current database: name, type, and
/// the most characters a value holds.
#[must_use]
pub fn columns_query(dialect: Dialect, tables: &[&str]) -> Vec<u8> {
    match dialect {
        Dialect::MySql => MySql::columns_query(tables),
        Dialect::Postgres => Postgres::columns_query(tables),
    }
}

/// Returns the query that lists the foreign keys between tables of the current database or
/// schema, one row per column: constraint, table, column, parent table, parent column. Rows come
/// ordered by table and constraint, and by the column's position in the key.
#[must_use]
pub fn foreign_keys_query(dialect: Dialect) -> &'static str {
    match dialect {
        Dialect::MySql => MySql::FOREIGN_KEYS_QUERY,
        Dialect::Postgres => Postgres::FOREIGN_KEYS_QUERY,
    }
}

/// Returns the query that lists the primary keys of the tables of the current database or
/// schema, one row per column: table, column. Rows come ordered by table, and by the column's
/// position in the key.
#[must_use]
pub fn primary_keys_query(dialect: Dialect) -> &'static str {
    match dialect {
        Dialect::MySql => MySql::PRIMARY_KEYS_QUERY,
        Dialect::Postgres => Postgres::PRIMARY_KEYS_QUERY,
    }
}

/// Returns the query that lists the base tables of the current database or schema with their
/// columns, one row per column: table, column, the column's type, and the table's estimated rows.
/// It reads the catalogs only, never a table. A table with no columns has one row, without a column.
/// Rows come ordered by table, and by the column's position.
#[must_use]
pub fn schema_query(dialect: Dialect) -> &'static str {
    match dialect {
        Dialect::MySql => MySql::SCHEMA_QUERY,
        Dialect::Postgres => Postgres::SCHEMA_QUERY,
    }
}

/// Returns the query that says which database a connection reached, in one row: equal for two
/// connections to the same database on the same server, and different for any other two.
pub(crate) fn identity_query(dialect: Dialect) -> &'static str {
    match dialect {
        Dialect::MySql => MySql::IDENTITY_QUERY,
        Dialect::Postgres => Postgres::IDENTITY_QUERY,
    }
}

/// What follows the column list of an INSERT.
pub(crate) fn values_clause(dialect: Dialect) -> &'static [u8] {
    match dialect {
        Dialect::MySql => MySql::VALUES_CLAUSE,
        Dialect::Postgres => Postgres::VALUES_CLAUSE,
    }
}

/// Appends to `out` what follows the rows of an INSERT into `columns` so a clashing row is handled
/// as `on_conflict` says.
pub(crate) fn push_on_conflict(
    out: &mut Vec<u8>,
    dialect: Dialect,
    on_conflict: OnConflict<'_>,
    columns: &[String],
) {
    match dialect {
        Dialect::MySql => MySql::push_on_conflict(out, on_conflict, columns),
        Dialect::Postgres => Postgres::push_on_conflict(out, on_conflict, columns),
    }
}

/// Splits an INSERT that `insert` built into one INSERT per row, in order, so the rows can run
/// one at a time.
#[must_use]
pub fn split_insert(dialect: Dialect, statement: &[u8]) -> Vec<Vec<u8>> {
    match dialect {
        Dialect::MySql => MySql::split_insert(statement),
        Dialect::Postgres => Postgres::split_insert(statement),
    }
}

/// What a SQL file of the sample starts with: the settings that let its INSERTs load in any
/// order.
#[must_use]
pub fn file_header(dialect: Dialect) -> &'static [u8] {
    match dialect {
        Dialect::MySql => MySql::FILE_HEADER,
        Dialect::Postgres => Postgres::FILE_HEADER,
    }
}

/// Returns the statements that create `triggers`, in that order, each as its source reads it.
#[must_use]
pub fn create_triggers(dialect: Dialect, triggers: &[Trigger]) -> Vec<String> {
    match dialect {
        Dialect::MySql => MySql::create_triggers(triggers),
        Dialect::Postgres => Postgres::create_triggers(triggers),
    }
}

/// Appends `statement` to `out`, the text of a SQL file, ended so the database's client runs it
/// as one statement even when it holds statements of its own, as a trigger's body does.
pub fn end_in_file(dialect: Dialect, out: &mut String, statement: &str) {
    match dialect {
        Dialect::MySql => MySql::end_in_file(out, statement),
        Dialect::Postgres => Postgres::end_in_file(out, statement),
    }
}

/// What a SQL file of the sample ends with, after the INSERTs into `tables`: the settings put
/// back and, for Postgres, the tables' sequences moved past the copied rows.
#[must_use]
pub fn file_footer(dialect: Dialect, tables: &[&str]) -> Vec<u8> {
    match dialect {
        Dialect::MySql => MySql::file_footer(tables),
        Dialect::Postgres => Postgres::file_footer(tables),
    }
}
