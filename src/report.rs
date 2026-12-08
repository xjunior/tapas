//! What a failure tells the user: where it happened, each of its causes once, and what to do.
//!
//! Errors keep anyhow's chain of contexts. The driver calls attach an [`At`], which says which
//! side, which database and which step failed, and [`render`] turns the chain into the text
//! `tapas` prints.

use std::error::Error as StdError;
use std::fmt::{self, Display, Formatter, Write};
use std::io;
use std::time::Duration;

use crate::endpoint::{Endpoint, Side};
use crate::sql::{self, Dialect};

/// Where a failure happened: which side of the run, which database, and what tapas was doing.
#[must_use]
#[derive(Debug, Clone, PartialEq)]
pub struct At {
    /// The side the database is on.
    pub side: Side,
    /// Where the database is.
    pub endpoint: Endpoint,
    /// What tapas was doing there.
    pub step: Step,
}

/// What tapas was doing with a database when it failed.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// Opening a connection, for this purpose.
    Connecting(Purpose),
    /// Reading one of the catalogs.
    Catalog(Catalog),
    /// Asking the optimizer how it would run a query.
    Explaining,
    /// Reading the rows of a table.
    Reading {
        /// The table.
        table: String,
    },
    /// Setting up a new connection's session.
    SettingUp,
    /// Starting a transaction.
    StartingTransaction,
    /// Running the statements that drop, create or empty the tables before the first row.
    Preparing,
    /// Writing rows of a table.
    Writing {
        /// The table.
        table: String,
    },
    /// Committing the tables that just finished.
    Committing {
        /// The tables.
        tables: Vec<String>,
    },
    /// Committing the tables just dropped, created or emptied.
    CommittingPrepared,
    /// Committing the whole run at its end.
    CommittingRun,
    /// Moving the sequences of a Postgres target past the copied rows.
    MovingSequences,
    /// Creating the table where `tapas sanitize` notes the tables it finished.
    CreatingDoneTable,
    /// Reading which tables a past `tapas sanitize` finished.
    ReadingDone,
    /// Setting the secret `tapas sanitize` makes its fakes from.
    SettingSecret,
    /// Finding where the slices of a table end, for `tapas sanitize`.
    Slicing {
        /// The table.
        table: String,
    },
    /// Running the `UPDATE`s that sanitize a table.
    Sanitizing {
        /// The table.
        table: String,
    },
}

/// Why tapas opens a connection.
#[derive(Debug, Clone, PartialEq)]
pub enum Purpose {
    /// To read one of the catalogs.
    Catalog(Catalog),
    /// To ask the optimizer how it would run a query.
    Explaining,
    /// To read the rows of a table.
    Reading {
        /// The table.
        table: String,
    },
    /// To write the sample.
    Writing,
    /// To sanitize it in place.
    Sanitizing,
}

/// A catalog tapas reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Catalog {
    /// The columns of the tables that sanitize rules cover.
    Columns,
    /// The tables and their columns.
    Tables,
    /// The foreign keys.
    ForeignKeys,
    /// The primary keys.
    PrimaryKeys,
    /// The definitions of the tables, for `--create` and `--force-create`.
    Definitions,
}

impl Display for Catalog {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Catalog::Columns => "the columns",
            Catalog::Tables => "the tables",
            Catalog::ForeignKeys => "the foreign keys",
            Catalog::PrimaryKeys => "the primary keys",
            Catalog::Definitions => "the table definitions for --create",
        })
    }
}

impl Display for Purpose {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Purpose::Catalog(catalog) => {
                let catalog = catalog.to_string();
                let what = catalog.strip_prefix("the ").unwrap_or(&catalog);
                write!(f, "to read its {what}")
            }
            Purpose::Explaining => f.write_str("to explain a query"),
            Purpose::Reading { table } => write!(f, "to read {table}"),
            Purpose::Writing => f.write_str("to write the sample"),
            Purpose::Sanitizing => f.write_str("to sanitize it"),
        }
    }
}

/// A step, split into what tapas was doing, the word that joins it to the database, and what
/// follows the database: "reading `orders`" "from" "the source (…)".
struct Phrase {
    doing: String,
    joined_by: &'static str,
    after: String,
}

impl Step {
    fn phrase(&self) -> Phrase {
        let phrase = |doing: String, joined_by| Phrase {
            doing,
            joined_by,
            after: String::new(),
        };
        match self {
            Step::Connecting(purpose) => Phrase {
                doing: "connecting".to_string(),
                joined_by: "to",
                after: format!(" {purpose}"),
            },
            Step::Catalog(catalog) => phrase(format!("reading {catalog}"), "of"),
            Step::Explaining => phrase("explaining a query".to_string(), "on"),
            Step::Reading { table } => phrase(format!("reading {table}"), "from"),
            Step::SettingUp => phrase("setting up".to_string(), ""),
            Step::StartingTransaction => phrase("starting a transaction".to_string(), "on"),
            Step::Preparing => phrase("preparing the tables".to_string(), "on"),
            Step::Writing { table } => phrase(format!("writing {table}"), "to"),
            Step::Committing { tables } => {
                phrase(format!("committing {}", tables.join(", ")), "to")
            }
            Step::CommittingPrepared => phrase("committing the prepared tables".to_string(), "to"),
            Step::CommittingRun => phrase("committing the run".to_string(), "to"),
            Step::MovingSequences => phrase(
                "moving the sequences past the copied rows".to_string(),
                "on",
            ),
            Step::CreatingDoneTable => phrase(format!("creating {}", sql::DONE_TABLE), "on"),
            Step::ReadingDone => phrase(
                "reading which tables a past run sanitized".to_string(),
                "on",
            ),
            Step::SettingSecret => phrase("setting the secret".to_string(), "on"),
            Step::Slicing { table } => phrase(format!("cutting {table} into slices"), "on"),
            Step::Sanitizing { table } => phrase(format!("sanitizing {table}"), "on"),
        }
    }

    /// Returns whether the step belongs to `tapas sanitize`, whose statements need other
    /// privileges than a run's.
    fn sanitizes(&self) -> bool {
        match self {
            Step::Connecting(Purpose::Sanitizing)
            | Step::CreatingDoneTable
            | Step::ReadingDone
            | Step::SettingSecret
            | Step::Slicing { .. }
            | Step::Sanitizing { .. } => true,
            Step::Connecting(
                Purpose::Catalog(_)
                | Purpose::Explaining
                | Purpose::Reading { .. }
                | Purpose::Writing,
            )
            | Step::Catalog(_)
            | Step::Explaining
            | Step::Reading { .. }
            | Step::SettingUp
            | Step::StartingTransaction
            | Step::Preparing
            | Step::Writing { .. }
            | Step::Committing { .. }
            | Step::CommittingPrepared
            | Step::CommittingRun
            | Step::MovingSequences => false,
        }
    }
}

impl At {
    /// Says the connection was lost while doing the step.
    #[must_use]
    fn lost(&self) -> String {
        let Phrase { doing, after, .. } = self.step.phrase();
        format!(
            "lost the connection to {} ({}) while {doing}{after}",
            self.side, self.endpoint
        )
    }
}

impl Display for At {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let Phrase {
            doing,
            joined_by,
            after,
        } = self.step.phrase();
        let joined_by = match joined_by {
            "" => String::new(),
            word => format!(" {word}"),
        };
        write!(
            f,
            "{doing}{joined_by} {} ({}){after}",
            self.side, self.endpoint
        )
    }
}

/// An error, and where it happened. Shows as the place; its source is the error.
#[derive(Debug)]
struct Located {
    at: At,
    error: anyhow::Error,
}

impl Display for Located {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        self.at.fmt(f)
    }
}

impl StdError for Located {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        let error: &(dyn StdError + Send + Sync + 'static) = self.error.as_ref();
        Some(error)
    }
}

/// Says where an error happened.
pub trait AtExt<T> {
    /// Wraps the error, if there is one, with the place `at` gives. `at` runs only on an error,
    /// so a call on a per-row path costs nothing when it works.
    fn at(self, at: impl FnOnce() -> At) -> anyhow::Result<T>;
}

impl<T, E: Into<anyhow::Error>> AtExt<T> for Result<T, E> {
    fn at(self, at: impl FnOnce() -> At) -> anyhow::Result<T> {
        self.map_err(|error| at().wrap(error))
    }
}

impl At {
    /// Wraps `error` with this place.
    pub fn wrap(self, error: impl Into<anyhow::Error>) -> anyhow::Error {
        anyhow::Error::new(Located {
            at: self,
            error: error.into(),
        })
    }
}

/// What a run kept of what it wrote to its output when it failed or Ctrl+C stopped it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kept {
    /// A SQL file, at this path, which isn't written unless the whole run works.
    File(String),
    /// A target that commits per table, which kept these tables, committed before the run
    /// stopped, and rolled back the rest.
    Committed(Vec<String>),
    /// A target in one transaction, which rolled back.
    Nothing,
    /// A MySQL target in one transaction, which rolled back the rows, but where a table that
    /// `--create`, `--force-create` or `--truncate` had already changed stays changed, since
    /// MySQL commits those at once.
    PreparedTables,
}

impl Display for Kept {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Kept::File(path) => write!(f, "{path} wasn't written"),
            Kept::Committed(tables) if tables.is_empty() => f.write_str(
                "the target rolled back everything: no table had committed before the run stopped",
            ),
            Kept::Committed(tables) => {
                f.write_str("the target kept ")?;
                write_list(f, tables)?;
                f.write_str(", committed before the run stopped, and rolled back the rest")
            }
            Kept::Nothing => f.write_str("the target rolled back the whole run"),
            Kept::PreparedTables => f.write_str(
                "the target rolled back the rows, but a table that --create, --force-create or \
                 --truncate had already changed stays changed, since MySQL commits those at once",
            ),
        }
    }
}

/// The most tables a list names before it says how many more there are.
const LISTED_TABLES: usize = 5;

/// Writes `tables` as `a`, `a and b`, or `a, b and c`, cut after [`LISTED_TABLES`] as
/// `a, b, c, d, e and 2 more tables`.
fn write_list(f: &mut Formatter<'_>, tables: &[String]) -> fmt::Result {
    let (named, more) = tables.split_at(tables.len().min(LISTED_TABLES));
    for (index, table) in named.iter().enumerate() {
        let joined_by = match (index, named.len() - index, more.len()) {
            (0, _, _) => "",
            (_, 1, 0) => " and ",
            (_, _, _) => ", ",
        };
        write!(f, "{joined_by}{table}")?;
    }
    match more.len() {
        0 => Ok(()),
        count => write!(f, " and {count} more tables"),
    }
}

/// What tapas knows about a failure beyond its chain, for the hints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Note {
    /// What the run's output kept.
    Kept(Kept),
    /// The longest a source query waited at once for the writer to take a statement, before it
    /// failed.
    Waited(Duration),
    /// How long a target connection sat idle, waiting for statements, before what failed.
    Idle(Duration),
    /// What a failed `tapas sanitize` had committed.
    Sanitize(SanitizeProgress),
}

/// What a `tapas sanitize` that failed had committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizeProgress {
    /// The tables it committed, in order.
    pub committed: Vec<String>,
    /// Whether each table commits on its own, or all of them at the end.
    pub each_table: bool,
}

impl Display for SanitizeProgress {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let done = sql::DONE_TABLE;
        match (self.each_table, self.committed.as_slice()) {
            (false, _) => {
                f.write_str("nothing was changed: --transaction run rolls back every table")
            }
            (true, []) => f.write_str(
                "no table was committed: the target rolled back the one it was sanitizing",
            ),
            (true, [table]) => {
                write!(
                    f,
                    "{table} was committed and noted in {done}; a re-run skips it"
                )
            }
            (true, tables) => write!(
                f,
                "{} were committed and noted in {done}; a re-run skips them",
                tables.join(", ")
            ),
        }
    }
}

/// The error of a database with no tables to work on.
#[must_use]
#[derive(Debug, Clone, PartialEq)]
pub struct NoTables {
    /// The side the database is on.
    pub side: Side,
    /// Where the database is.
    pub endpoint: Endpoint,
    /// What tapas came to do: `sample` or `sanitize`.
    pub task: &'static str,
}

impl Display for NoTables {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} ({}) has no tables, so there is nothing to {}",
            self.side, self.endpoint, self.task
        )
    }
}

impl StdError for NoTables {}

/// How long a wait or an idle spell must be before a hint blames it.
const NOTABLE_WAIT: Duration = Duration::from_secs(10);

/// MySQL's default net_write_timeout: a source query whose client doesn't read for this long is
/// closed by the server.
const NET_WRITE_TIMEOUT: Duration = Duration::from_secs(60);

/// Writes `duration` as `75s`, or `9m40s` past a minute.
fn seconds(duration: Duration) -> String {
    let seconds = duration.as_secs();
    match seconds {
        0..60 => format!("{seconds}s"),
        _ => format!("{}m{}s", seconds / 60, seconds % 60),
    }
}

/// An error, and a note about it. It reads exactly as the error does, so a note changes nothing
/// but the hints [`render`] adds.
#[derive(Debug)]
struct Noted {
    note: Note,
    error: anyhow::Error,
}

impl Display for Noted {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&*self.error, f)
    }
}

impl StdError for Noted {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.error.source()
    }
}

/// Adds `note` to `error`, for [`render`]'s hints. The error reads as it did.
pub fn note(error: anyhow::Error, note: Note) -> anyhow::Error {
    anyhow::Error::new(Noted { note, error })
}

/// Two failures of one run: the one that stopped it, and one that came of stopping. It reads as
/// the first; [`render`] adds the second on a line of its own.
#[must_use]
#[derive(Debug)]
pub struct TwoFailures {
    first: anyhow::Error,
    then: anyhow::Error,
}

impl TwoFailures {
    pub fn new(first: anyhow::Error, then: anyhow::Error) -> Self {
        Self { first, then }
    }
}

impl Display for TwoFailures {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&*self.first, f)
    }
}

impl StdError for TwoFailures {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.first.source()
    }
}

/// Returns whether `error`, or an error it wraps, is an `E`. Of two failures, only the first
/// counts.
pub fn has<E: StdError + 'static>(error: &anyhow::Error) -> bool {
    links_of(error).links.iter().any(|link| link.is::<E>())
}

/// What tapas recognises as the reason for a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cause {
    /// The database has no tables.
    NoTables {
        /// The SQL it speaks.
        dialect: Dialect,
        /// Whether its URL names a database.
        names_database: bool,
    },
    /// The server, or something between, closed the connection.
    ConnectionLost,
    /// Nothing accepted the connection.
    Refused,
    /// Connecting took longer than the system waits.
    TimedOut,
    /// The host's name didn't resolve.
    UnknownHost,
    /// The server's certificate isn't signed by an authority tapas trusts.
    UntrustedCertificate,
    /// The server refused the user and password.
    WrongPassword,
    /// The user may not use the database.
    NoAccess,
    /// The database doesn't exist.
    UnknownDatabase,
    /// The server has no room for another connection.
    TooManyConnections,
    /// A statement is bigger than the server's `max_allowed_packet`.
    PacketTooLarge,
    /// The server closed a connection that sat idle, or idle in a transaction, too long.
    IdleTimeout,
    /// The server cancelled a query that ran longer than its statement timeout.
    StatementTimeout,
    /// A lock tapas waited for wasn't released in time.
    LockWait,
    /// Another session deadlocked with tapas.
    Deadlock,
    /// The server takes no writes.
    ReadOnly,
    /// The user lacks a privilege.
    Privilege,
    /// A connection pooler refused the `options` startup parameter.
    PoolerRefusedOptions,
    /// The disk is full.
    StorageFull,
    /// The path can't be written.
    PermissionDenied,
    /// The folder of the path doesn't exist.
    NotFound,
}

impl Cause {
    /// Whether the connection is gone, so the header says it was lost.
    fn lost(self) -> bool {
        match self {
            Cause::ConnectionLost | Cause::IdleTimeout => true,
            Cause::NoTables { .. }
            | Cause::Refused
            | Cause::TimedOut
            | Cause::UnknownHost
            | Cause::UntrustedCertificate
            | Cause::WrongPassword
            | Cause::NoAccess
            | Cause::UnknownDatabase
            | Cause::TooManyConnections
            | Cause::PacketTooLarge
            | Cause::StatementTimeout
            | Cause::LockWait
            | Cause::Deadlock
            | Cause::ReadOnly
            | Cause::Privilege
            | Cause::PoolerRefusedOptions
            | Cause::StorageFull
            | Cause::PermissionDenied
            | Cause::NotFound => false,
        }
    }
}

/// An error parsing the URL of a side, which never shows the URL.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsingUrl(pub Side);

impl Display for ParsingUrl {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let flag = match self.0 {
            Side::Source => "--source",
            Side::Target => "--target",
        };
        write!(f, "parsing the {flag} URL")
    }
}

/// Advice about a failure tapas recognises.
#[derive(Debug, Clone, PartialEq)]
enum Hint {
    /// Percent-encode the URL of this side.
    EncodeUrl,
    /// The server, or something between, closed the connection of this side.
    Lost(Side),
    /// A commit's outcome is unknown.
    CommitUnknown,
    /// What the run kept.
    Kept(Kept),
    /// A MySQL source query that waited this long for the target before its connection was lost.
    SourceWaited(Duration),
    /// A source query cancelled by its statement timeout had waited this long for the target.
    TimeoutAfterWaiting(Duration),
    /// A target connection that sat idle this long was lost.
    TargetIdle { idle: Duration, dialect: Dialect },
    /// Nothing accepted a connection at this address, given by this side's flag.
    Refused { address: String, side: Side },
    /// Connecting to this address timed out.
    TimedOut { address: String },
    /// The host of this side didn't resolve.
    UnknownHost(Side),
    /// The certificate isn't from a public authority; on Postgres TLS can be turned off.
    UntrustedCertificate(Dialect),
    /// The user and password of this side were refused.
    WrongPassword(Side),
    /// The user of this side may not use its database.
    NoAccess(Side),
    /// The database of this side doesn't exist.
    UnknownDatabase(Side),
    /// This side has no room for another connection.
    TooManyConnections(Side),
    /// A target statement is too big.
    PacketTooLarge,
    /// This side closed an idle connection.
    IdleTimeout { side: Side, dialect: Dialect },
    /// This side cancelled a query after its statement timeout.
    StatementTimeout { side: Side, dialect: Dialect },
    /// Another session holds locks.
    LockWait,
    /// Another session deadlocked with tapas.
    Deadlock,
    /// This side takes no writes.
    ReadOnly(Side),
    /// A Postgres target's user can't skip foreign key checks.
    ReplicationRolePrivilege,
    /// The user of this side lacks a privilege.
    Privilege(Side),
    /// A pooler in front of the source refuses tapas's settings.
    PoolerRefusedOptions,
    /// The disk is full.
    StorageFull,
    /// The path can't be written.
    PermissionDenied,
    /// The folder doesn't exist.
    NotFound,
    /// A MySQL URL that names no database.
    NameTheDatabase,
    /// Postgres reads the tables of `current_schema()`.
    CurrentSchema,
    /// What a failed sanitize had committed.
    SanitizeProgress(SanitizeProgress),
    /// The target's user lacks a privilege sanitize needs.
    SanitizePrivilege,
}

impl Display for Hint {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Hint::EncodeUrl => f.write_str(
                "percent-encode special characters in the user and password (@ as %40, / as %2F, \
                 # as %23, ? as %3F)",
            ),
            Hint::Lost(Side::Source) => f.write_str(
                "the source server, or something between, closed the connection: a KILL, a \
                 restart, a failover, or a network or proxy timeout. Check the source's error log, \
                 then run again",
            ),
            Hint::Lost(Side::Target) => f.write_str(
                "the target server, or something between, closed the connection: a KILL, a \
                 restart or a network drop. Check the target's error log",
            ),
            Hint::CommitUnknown => f.write_str(
                "tapas can't tell whether this commit landed; check those tables on the target \
                 before you run again",
            ),
            Hint::Kept(kept) => kept.fmt(f),
            Hint::SourceWaited(waited) if *waited >= NET_WRITE_TIMEOUT => write!(
                f,
                "before this, the query waited {} at once for the target to take its rows. MySQL \
                 closes a connection whose client doesn't read for longer than net_write_timeout \
                 (60s by default), so the slow side is likely the target. Ask the source's DBA to \
                 raise the global net_write_timeout, or lower --connections so the target keeps up",
                seconds(*waited)
            ),
            Hint::SourceWaited(waited) => write!(
                f,
                "before this, the query waited {waited} at once for the target to take its rows. If \
                 the source's net_write_timeout is below {waited}, MySQL closed the connection for \
                 it, and the slow side is the target. Ask the source's DBA to raise the global \
                 net_write_timeout, or lower --connections so the target keeps up",
                waited = seconds(*waited)
            ),
            Hint::TimeoutAfterWaiting(waited) => write!(
                f,
                "the source cancelled the query after its statement_timeout, and it had waited {} \
                 at once for the target to take its rows: the slow side is likely the target. Raise \
                 statement_timeout for tapas's user on the source, or lower --connections so the \
                 target keeps up",
                seconds(*waited)
            ),
            Hint::TargetIdle {
                idle,
                dialect: Dialect::MySql,
            } => write!(
                f,
                "the connection sat idle for {} waiting for the source's rows. A wait_timeout on \
                 the target, or a proxy or load balancer idle timeout, shorter than that closes \
                 it; ask the target's DBA to raise them",
                seconds(*idle)
            ),
            Hint::TargetIdle {
                idle,
                dialect: Dialect::Postgres,
            } => write!(
                f,
                "the connection sat idle in its transaction for {} waiting for the source's rows. \
                 An idle_in_transaction_session_timeout on the target, or a proxy or load \
                 balancer idle timeout, shorter than that closes it. Raise it for tapas's user, \
                 for example ALTER ROLE <user> SET idle_in_transaction_session_timeout = 0",
                seconds(*idle)
            ),
            Hint::Refused { address, side } => write!(
                f,
                "nothing accepted the connection at {address}. Check the host and port in {}, and \
                 that the server is up and reachable from here",
                side.flag()
            ),
            Hint::TimedOut { address } => write!(
                f,
                "the connection to {address} timed out: a firewall, security group or VPN that \
                 isn't up. tapas has no connect timeout of its own, so this waited for the \
                 system's"
            ),
            Hint::UnknownHost(side) => write!(
                f,
                "the host in {} didn't resolve. Check its spelling, and that your VPN or DNS is up",
                side.flag()
            ),
            Hint::UntrustedCertificate(Dialect::Postgres) => f.write_str(
                "the server's certificate isn't from a public authority (Amazon RDS uses its own), \
                 and tapas trusts only public ones. Adding ?sslmode=disable to the URL connects \
                 without TLS, if your network allows it",
            ),
            Hint::UntrustedCertificate(Dialect::MySql) => f.write_str(
                "the server's certificate isn't from a public authority (Amazon RDS uses its own), \
                 and tapas trusts only public ones",
            ),
            Hint::WrongPassword(side) => write!(
                f,
                "check the user and password in {}; percent-encode special characters in the \
                 password (@ as %40, / as %2F, # as %23)",
                side.flag()
            ),
            Hint::NoAccess(side) => write!(
                f,
                "the user in {} may not use that database; grant it access, or use another user",
                side.flag()
            ),
            Hint::UnknownDatabase(side) => {
                write!(f, "check the database name at the end of {}", side.flag())
            }
            Hint::TooManyConnections(Side::Source) => f.write_str(
                "the source refused another connection; lower --connections, or raise \
                 max_connections or max_user_connections on it",
            ),
            Hint::TooManyConnections(Side::Target) => f.write_str(
                "the target refused the connection; close other sessions, or raise its \
                 max_connections",
            ),
            Hint::PacketTooLarge => f.write_str(
                "put fewer rows in each INSERT: `batch_rows: 50` for that table, or --batch-rows, \
                 or raise max_allowed_packet on the target",
            ),
            Hint::IdleTimeout {
                side,
                dialect: Dialect::MySql,
            } => write!(
                f,
                "{side} closed the connection after it sat idle longer than wait_timeout, while \
                 tapas waited for the other side. MySQL sets it per server, not per user: ask its \
                 DBA to raise the global wait_timeout"
            ),
            Hint::IdleTimeout {
                side,
                dialect: Dialect::Postgres,
            } => write!(
                f,
                "tapas keeps a transaction open on {side} while it waits for the other side, and \
                 its idle_in_transaction_session_timeout ended it. Raise it for tapas's user, for \
                 example ALTER ROLE <user> SET idle_in_transaction_session_timeout = 0"
            ),
            Hint::StatementTimeout { side, dialect } => {
                let setting = match dialect {
                    Dialect::MySql => "max_execution_time",
                    Dialect::Postgres => "statement_timeout",
                };
                write!(
                    f,
                    "{side} cancelled the query after its {setting}; narrow the sampler's `where`, \
                     or raise {setting} for tapas's user"
                )
            }
            Hint::LockWait => f.write_str(
                "another session holds locks tapas needs; end it, or run again once it's done",
            ),
            Hint::Deadlock => f.write_str("another session deadlocked with tapas; run again"),
            Hint::ReadOnly(side) => write!(
                f,
                "{side} is read-only (a replica?); tapas needs a server it can write"
            ),
            Hint::ReplicationRolePrivilege => f.write_str(
                "skipping the target's foreign key checks takes a superuser, or on Postgres 15 and \
                 later, GRANT SET ON PARAMETER session_replication_role TO the user",
            ),
            Hint::Privilege(Side::Source) => {
                f.write_str("tapas's user on the source needs SELECT on the tables it reads")
            }
            Hint::Privilege(Side::Target) => f.write_str(
                "tapas's user on the target lacks a privilege: INSERT on the tables, and CREATE \
                 and DROP for --create or --force-create",
            ),
            Hint::PoolerRefusedOptions => f.write_str(
                "tapas sets its read-only and date settings through the `options` startup \
                 parameter, which this connection pooler refuses. Point --source at Postgres \
                 itself",
            ),
            Hint::StorageFull => {
                f.write_str("free space on that disk, or write somewhere else with -o")
            }
            Hint::PermissionDenied => {
                f.write_str("tapas can't write there; pick another path with -o")
            }
            Hint::NotFound => {
                f.write_str("that folder doesn't exist; create it, or pick another path with -o")
            }
            Hint::NameTheDatabase => {
                f.write_str("the URL names no database; add it, as in mysql://user@host:3306/shop")
            }
            Hint::CurrentSchema => f.write_str(
                "tapas reads the tables of current_schema(); for another schema, add \
                 ?options=-c%20search_path%3Dapp to the URL",
            ),
            Hint::SanitizeProgress(progress) => progress.fmt(f),
            Hint::SanitizePrivilege => write!(
                f,
                "tapas sanitize needs UPDATE on the tables it sanitizes, and CREATE, SELECT and \
                 INSERT on {}",
                sql::DONE_TABLE
            ),
        }
    }
}

/// The most hints a failure gets.
const MOST_HINTS: usize = 2;

/// Returns the hints for a failure of `cause`, at `at`, with `notes`. Pure.
fn hints(cause: Option<Cause>, at: Option<&At>, notes: &[&Note], parsing_url: bool) -> Vec<Hint> {
    let mut hints = Vec::new();
    if parsing_url || at.is_some_and(|at| at.endpoint.needs_encoding()) {
        hints.push(Hint::EncodeUrl);
    }
    let side = at.map(|at| at.side);
    let dialect = at.map(|at| at.endpoint.dialect());
    let step = at.map(|at| &at.step);
    match (cause, side) {
        (None, _) => {}
        (
            Some(Cause::NoTables {
                dialect: Dialect::MySql,
                names_database: false,
            }),
            _,
        ) => hints.push(Hint::NameTheDatabase),
        (
            Some(Cause::NoTables {
                dialect: Dialect::Postgres,
                ..
            }),
            _,
        ) => hints.push(Hint::CurrentSchema),
        (
            Some(Cause::NoTables {
                dialect: Dialect::MySql,
                names_database: true,
            }),
            _,
        ) => {}
        (Some(Cause::ConnectionLost), Some(side)) => {
            hints.push(lost(side, dialect, notes));
            if matches!(
                step,
                Some(Step::Committing { .. } | Step::CommittingPrepared | Step::CommittingRun)
            ) {
                hints.push(Hint::CommitUnknown);
            }
        }
        (Some(Cause::Refused), Some(side)) => {
            if let Some(address) = at.and_then(|at| at.endpoint.address()) {
                hints.push(Hint::Refused { address, side });
            }
        }
        (Some(Cause::TimedOut), Some(_)) => {
            if let Some(address) = at.and_then(|at| at.endpoint.address()) {
                hints.push(Hint::TimedOut { address });
            }
        }
        (Some(Cause::UnknownHost), Some(side)) => hints.push(Hint::UnknownHost(side)),
        (Some(Cause::UntrustedCertificate), Some(_)) => {
            hints.push(Hint::UntrustedCertificate(
                dialect.unwrap_or(Dialect::Postgres),
            ));
        }
        (Some(Cause::WrongPassword), Some(side)) => hints.push(Hint::WrongPassword(side)),
        (Some(Cause::NoAccess), Some(side)) => hints.push(Hint::NoAccess(side)),
        (Some(Cause::UnknownDatabase), Some(side)) => hints.push(Hint::UnknownDatabase(side)),
        (Some(Cause::TooManyConnections), Some(side)) => {
            hints.push(Hint::TooManyConnections(side));
        }
        (Some(Cause::PacketTooLarge), Some(Side::Target)) => hints.push(Hint::PacketTooLarge),
        (Some(Cause::IdleTimeout), Some(side)) => hints.push(Hint::IdleTimeout {
            side,
            dialect: dialect.unwrap_or(Dialect::MySql),
        }),
        (Some(Cause::StatementTimeout), Some(side)) => {
            // A Postgres source query that waited long for the target likely timed out for it.
            if side == Side::Source
                && dialect == Some(Dialect::Postgres)
                && let Some(waited) = waited(notes)
                && waited >= NOTABLE_WAIT
            {
                hints.push(Hint::TimeoutAfterWaiting(waited));
            } else {
                hints.push(Hint::StatementTimeout {
                    side,
                    dialect: dialect.unwrap_or(Dialect::MySql),
                });
            }
        }
        (Some(Cause::LockWait), Some(_)) => hints.push(Hint::LockWait),
        (Some(Cause::Deadlock), Some(_)) => hints.push(Hint::Deadlock),
        (Some(Cause::ReadOnly), Some(side)) => hints.push(Hint::ReadOnly(side)),
        (Some(Cause::Privilege), Some(Side::Target))
            if step == Some(&Step::SettingUp) && dialect == Some(Dialect::Postgres) =>
        {
            hints.push(Hint::ReplicationRolePrivilege);
        }
        (Some(Cause::Privilege), Some(Side::Target)) if step.is_some_and(Step::sanitizes) => {
            hints.push(Hint::SanitizePrivilege);
        }
        (Some(Cause::Privilege), Some(side)) => hints.push(Hint::Privilege(side)),
        (Some(Cause::PoolerRefusedOptions), Some(Side::Source)) => {
            hints.push(Hint::PoolerRefusedOptions);
        }
        (Some(Cause::StorageFull), None) => hints.push(Hint::StorageFull),
        (Some(Cause::PermissionDenied), None) => hints.push(Hint::PermissionDenied),
        (Some(Cause::NotFound), None) => hints.push(Hint::NotFound),
        // Causes that make no sense without a database, or on this side: no advice.
        (
            Some(
                Cause::ConnectionLost
                | Cause::Refused
                | Cause::TimedOut
                | Cause::UnknownHost
                | Cause::UntrustedCertificate
                | Cause::WrongPassword
                | Cause::NoAccess
                | Cause::UnknownDatabase
                | Cause::TooManyConnections
                | Cause::IdleTimeout
                | Cause::StatementTimeout
                | Cause::LockWait
                | Cause::Deadlock
                | Cause::ReadOnly
                | Cause::Privilege,
            ),
            None,
        )
        | (Some(Cause::PacketTooLarge | Cause::PoolerRefusedOptions), _)
        | (Some(Cause::StorageFull | Cause::PermissionDenied | Cause::NotFound), Some(_)) => {}
    }
    for note in notes {
        match note {
            Note::Kept(kept) if side == Some(Side::Target) => hints.push(Hint::Kept(kept.clone())),
            Note::Sanitize(progress) => hints.push(Hint::SanitizeProgress(progress.clone())),
            Note::Kept(_) | Note::Waited(_) | Note::Idle(_) => {}
        }
    }
    hints.dedup();
    hints.truncate(MOST_HINTS);
    hints
}

/// Returns the text `tapas` prints for `error`: `Error: ` and where it happened or its outermost
/// message, then each cause once, as anyhow does but without the drivers' wrappers that repeat
/// what they wrap.
#[must_use]
pub fn render(error: &anyhow::Error) -> String {
    let links = links_of(error);
    let at = located(&links.links);
    let cause = cause_of(&links.links, at.map(|at| &at.step));
    let (header, shown) = headline(error, &links.links, at, cause);
    let mut text = format!("Error: {header}");
    if !shown.is_empty() {
        text.push_str("\n\nCaused by:");
        let numbered = shown.len() > 1;
        for (number, cause) in shown.iter().enumerate() {
            text.push('\n');
            write_indented(&mut text, cause, numbered.then_some(number));
        }
    }
    if let Some(then) = links.then {
        let _ = write!(text, "\n\nalso: {}", one_line(then));
    }
    let parsing_url = error.downcast_ref::<ParsingUrl>().is_some();
    let hints = hints(cause, at, &links.notes, parsing_url);
    if !hints.is_empty() {
        text.push('\n');
    }
    for hint in hints {
        let _ = write!(text, "\nhint: {hint}");
    }
    text
}

/// An error's chain, as [`links_of`] reads it.
struct Links<'error> {
    /// The links, outermost first.
    links: Vec<&'error (dyn StdError + 'static)>,
    /// The notes on them, which read as the error they wrap and so aren't links of their own.
    notes: Vec<&'error Note>,
    /// A failure that came after the one the links describe.
    then: Option<&'error anyhow::Error>,
}

/// Returns the links of `error`'s chain, and its notes. Of two failures, the links are the
/// first's.
fn links_of(error: &anyhow::Error) -> Links<'_> {
    let mut links = Links {
        links: Vec::new(),
        notes: Vec::new(),
        then: None,
    };
    let top: &(dyn StdError + Send + Sync + 'static) = error.as_ref();
    let mut next: Option<&(dyn StdError + 'static)> = Some(top);
    while let Some(link) = next {
        let wrapped = if let Some(noted) = link.downcast_ref::<Noted>() {
            links.notes.push(&noted.note);
            &noted.error
        } else if let Some(two) = link.downcast_ref::<TwoFailures>() {
            links.then = Some(&two.then);
            &two.first
        } else {
            links.links.push(link);
            next = link.source();
            continue;
        };
        let wrapped: &(dyn StdError + Send + Sync + 'static) = wrapped.as_ref();
        next = Some(wrapped);
    }
    links
}

/// The place in `links`, if one says where the failure happened.
fn located<'error>(links: &[&'error (dyn StdError + 'static)]) -> Option<&'error At> {
    links
        .iter()
        .find_map(|link| link.downcast_ref::<Located>())
        .map(|located| &located.at)
}

/// Returns the first line `error` shows, and the causes under it: the place when there is one,
/// worded for a lost connection when that is the `cause`, or else the first link shown.
fn headline(
    error: &anyhow::Error,
    links: &[&(dyn StdError + 'static)],
    at: Option<&At>,
    cause: Option<Cause>,
) -> (String, Vec<String>) {
    let mut shown: Vec<String> = links
        .iter()
        .filter(|link| !hidden(**link))
        .map(ToString::to_string)
        .collect();
    let header = match at {
        Some(at) if cause.is_some_and(Cause::lost) => at.lost(),
        Some(at) => at.to_string(),
        None if shown.is_empty() => error.to_string(),
        None => shown.remove(0),
    };
    (header, shown)
}

/// `error` on one line: its first line and its causes, joined by `: `.
fn one_line(error: &anyhow::Error) -> String {
    let links = links_of(error);
    let at = located(&links.links);
    let cause = cause_of(&links.links, at.map(|at| &at.step));
    let (header, shown) = headline(error, &links.links, at, cause);
    let mut line = header;
    for cause in shown {
        let _ = write!(line, ": {cause}");
    }
    line.replace('\n', " ")
}

/// Writes `cause` as anyhow does: indented, after its number when there is one, with each
/// further line lined up under the first.
fn write_indented(text: &mut String, cause: &str, number: Option<usize>) {
    for (index, line) in cause.split('\n').enumerate() {
        match (index, number) {
            (0, Some(number)) => {
                let _ = write!(text, "{number:>5}: ");
            }
            (0, None) => text.push_str("    "),
            (_, Some(_)) => text.push_str("\n       "),
            (_, None) => text.push_str("\n    "),
        }
        text.push_str(line);
    }
}

/// Whether a link of an error's chain stays out of the causes: the place, shown as the header,
/// and the drivers' wrappers, whose text repeats the error they wrap.
fn hidden(link: &(dyn StdError + 'static)) -> bool {
    let wraps = link.source().is_some();
    link.is::<Located>()
        || (wraps && link.is::<mysql_async::Error>())
        || (wraps && link.is::<mysql_async::IoError>())
        || (wraps && link.is::<tokio_postgres::Error>())
}

/// The hint for a connection to `side` that was lost: the long wait or idle spell before it when
/// there was one, or else where to look.
fn lost(side: Side, dialect: Option<Dialect>, notes: &[&Note]) -> Hint {
    let idle = notes.iter().find_map(|note| match note {
        Note::Idle(idle) => Some(*idle),
        Note::Kept(_) | Note::Waited(_) | Note::Sanitize(_) => None,
    });
    match (side, dialect) {
        (Side::Source, Some(Dialect::MySql)) => match waited(notes) {
            Some(waited) if waited >= NOTABLE_WAIT => Hint::SourceWaited(waited),
            Some(_) | None => Hint::Lost(side),
        },
        (Side::Target, Some(dialect)) => match idle {
            Some(idle) if idle >= NOTABLE_WAIT => Hint::TargetIdle { idle, dialect },
            Some(_) | None => Hint::Lost(side),
        },
        (Side::Source, Some(Dialect::Postgres) | None) | (Side::Target, None) => Hint::Lost(side),
    }
}

/// How long the source query last waited for the writer, if `notes` say.
fn waited(notes: &[&Note]) -> Option<Duration> {
    notes.iter().find_map(|note| match note {
        Note::Waited(waited) => Some(*waited),
        Note::Kept(_) | Note::Idle(_) | Note::Sanitize(_) => None,
    })
}

/// Finds what tapas recognises in an error's chain, `links`, at `step`.
fn cause_of(links: &[&(dyn StdError + 'static)], step: Option<&Step>) -> Option<Cause> {
    let connecting = matches!(step, Some(Step::Connecting(_)));
    links.iter().find_map(|link| {
        // The drivers' own words for these, pinned to their versions in Cargo.lock.
        let text = link.to_string();
        if text.contains("failed to lookup address information") {
            return Some(Cause::UnknownHost);
        }
        if text.contains("invalid peer certificate: UnknownIssuer") {
            return Some(Cause::UntrustedCertificate);
        }
        if text.contains("larger than max_allowed_packet") {
            return Some(Cause::PacketTooLarge);
        }
        if text.contains("unsupported startup parameter") {
            return Some(Cause::PoolerRefusedOptions);
        }
        if let Some(no_tables) = link.downcast_ref::<NoTables>() {
            return Some(Cause::NoTables {
                dialect: no_tables.endpoint.dialect(),
                names_database: no_tables.endpoint.names_database(),
            });
        }
        // tokio-util's codec, when the connection ends in the middle of a packet.
        if text == "bytes remaining on stream" {
            return Some(Cause::ConnectionLost);
        }
        if let Some(error) = link.downcast_ref::<io::Error>() {
            return io_cause(error.kind(), connecting);
        }
        if let Some(mysql_async::DriverError::ConnectionClosed) =
            link.downcast_ref::<mysql_async::DriverError>()
        {
            return Some(Cause::ConnectionLost);
        }
        if let Some(error) = link.downcast_ref::<mysql_async::ServerError>() {
            return mysql_cause(error.code);
        }
        if let Some(error) = link.downcast_ref::<tokio_postgres::Error>()
            && error.is_closed()
        {
            return Some(Cause::ConnectionLost);
        }
        if let Some(error) = link.downcast_ref::<tokio_postgres::error::DbError>() {
            return postgres_cause(error.code().code());
        }
        None
    })
}

/// What an I/O error of `kind` means, `connecting` or later.
fn io_cause(kind: io::ErrorKind, connecting: bool) -> Option<Cause> {
    match kind {
        io::ErrorKind::ConnectionReset
        | io::ErrorKind::ConnectionAborted
        | io::ErrorKind::BrokenPipe
        | io::ErrorKind::UnexpectedEof
        | io::ErrorKind::NotConnected => Some(Cause::ConnectionLost),
        io::ErrorKind::ConnectionRefused => Some(Cause::Refused),
        io::ErrorKind::TimedOut if connecting => Some(Cause::TimedOut),
        // Once connected, a time-out comes from TCP keepalives or retransmits giving up.
        io::ErrorKind::TimedOut => Some(Cause::ConnectionLost),
        io::ErrorKind::StorageFull => Some(Cause::StorageFull),
        io::ErrorKind::PermissionDenied => Some(Cause::PermissionDenied),
        io::ErrorKind::NotFound => Some(Cause::NotFound),
        _ => None,
    }
}

/// What the MySQL server error `code` means.
fn mysql_cause(code: u16) -> Option<Cause> {
    match code {
        // Server shutdown in progress; connection was killed.
        1053 | 1927 => Some(Cause::ConnectionLost),
        1040 | 1203 | 1226 => Some(Cause::TooManyConnections),
        1044 => Some(Cause::NoAccess),
        1045 => Some(Cause::WrongPassword),
        1049 => Some(Cause::UnknownDatabase),
        // Access denied for a table; for a privilege such as SUPER.
        1142 | 1227 => Some(Cause::Privilege),
        // The server's own max_allowed_packet, past a proxy or a client limit set higher.
        1153 => Some(Cause::PacketTooLarge),
        1205 => Some(Cause::LockWait),
        1213 => Some(Cause::Deadlock),
        1290 | 1792 => Some(Cause::ReadOnly),
        3024 => Some(Cause::StatementTimeout),
        4031 => Some(Cause::IdleTimeout),
        _ => None,
    }
}

/// What the Postgres SQLSTATE `code` means.
fn postgres_cause(code: &str) -> Option<Cause> {
    match code {
        // admin_shutdown, crash_shutdown, cannot_connect_now.
        "57P01" | "57P02" | "57P03" => Some(Cause::ConnectionLost),
        "28P01" => Some(Cause::WrongPassword),
        "28000" => Some(Cause::NoAccess),
        "3D000" => Some(Cause::UnknownDatabase),
        "53300" => Some(Cause::TooManyConnections),
        "25P03" => Some(Cause::IdleTimeout),
        "57014" => Some(Cause::StatementTimeout),
        "55P03" => Some(Cause::LockWait),
        "40P01" => Some(Cause::Deadlock),
        "25006" => Some(Cause::ReadOnly),
        "42501" => Some(Cause::Privilege),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use anyhow::{Context, anyhow};

    use super::*;

    fn endpoint() -> Endpoint {
        Endpoint::parse("mysql://reader:s3ntinel@db1:3306/shop").expect("the URL parses")
    }

    fn at(step: Step) -> At {
        At {
            side: Side::Source,
            endpoint: endpoint(),
            step,
        }
    }

    fn reset() -> mysql_async::Error {
        io::Error::new(io::ErrorKind::ConnectionReset, "Connection reset by peer").into()
    }

    #[test]
    fn an_error_without_causes_is_one_line() {
        assert_eq!(render(&anyhow!("no samplers")), "Error: no samplers");
    }

    #[test]
    fn a_lost_source_names_its_side_endpoint_and_table_once() {
        let error = Err::<(), _>(reset())
            .at(|| {
                at(Step::Reading {
                    table: "orders".to_string(),
                })
            })
            .context("running SELECT * FROM `orders` WHERE `user_id` IN (<users.id>)")
            .context("tapas.yml sampler #3 (orders)")
            .expect_err("it failed");
        assert_eq!(
            render(&error),
            "Error: lost the connection to the source (mysql://db1:3306/shop) while reading \
             orders\n\
             \n\
             Caused by:\n    \
             0: tapas.yml sampler #3 (orders)\n    \
             1: running SELECT * FROM `orders` WHERE `user_id` IN (<users.id>)\n    \
             2: Connection reset by peer\n\
             \n\
             hint: the source server, or something between, closed the connection: a KILL, a \
             restart, a failover, or a network or proxy timeout. Check the source's error log, \
             then run again"
        );
        assert!(
            format!("{error:#}").contains("reading orders from the source (mysql://db1:3306/shop)"),
            "the place shows in the one-line form too: {error:#}"
        );
    }

    #[test]
    fn a_server_error_shows_once_and_a_single_cause_unnumbered() {
        let refused = mysql_async::Error::Server(mysql_async::ServerError {
            code: 1146,
            message: "Table 'shop.userz' doesn't exist".to_string(),
            state: "42S02".to_string(),
        });
        let error = Err::<(), _>(refused)
            .at(|| at(Step::Catalog(Catalog::ForeignKeys)))
            .expect_err("it failed");
        assert_eq!(
            render(&error),
            "Error: reading the foreign keys of the source (mysql://db1:3306/shop)\n\
             \n\
             Caused by:\n    \
             ERROR 1146 (42S02): Table 'shop.userz' doesn't exist"
        );
    }

    #[test]
    fn without_a_place_the_outermost_message_leads() {
        let error = Err::<(), _>(reset())
            .context("writing the SQL file")
            .expect_err("it failed");
        assert_eq!(
            render(&error),
            "Error: writing the SQL file\n\nCaused by:\n    Connection reset by peer"
        );
        let bare = anyhow::Error::new(reset());
        assert_eq!(render(&bare), "Error: Connection reset by peer");
    }

    #[test]
    fn causes_over_several_lines_stay_lined_up() {
        let error = anyhow!("ERROR: duplicate key\nDETAIL: Key (id)=(1) exists.")
            .context("running INSERT")
            .context("tapas.yml sampler #1 (users)");
        assert_eq!(
            render(&error),
            "Error: tapas.yml sampler #1 (users)\n\
             \n\
             Caused by:\n    \
             0: running INSERT\n    \
             1: ERROR: duplicate key\n       \
             DETAIL: Key (id)=(1) exists."
        );
        let error = anyhow!("first\nsecond").context("top");
        assert_eq!(
            render(&error),
            "Error: top\n\nCaused by:\n    first\n    second"
        );
    }

    #[test]
    fn connecting_names_why() {
        let refused = io::Error::new(io::ErrorKind::ConnectionRefused, "Connection refused");
        let error = Err::<(), _>(mysql_async::Error::from(refused))
            .at(|| at(Step::Connecting(Purpose::Catalog(Catalog::ForeignKeys))))
            .expect_err("it failed");
        assert_eq!(
            render(&error),
            "Error: connecting to the source (mysql://db1:3306/shop) to read its foreign keys\n\
             \n\
             Caused by:\n    \
             Connection refused\n\
             \n\
             hint: nothing accepted the connection at db1:3306. Check the host and port in \
             --source (or TAPAS_SOURCE_URL), and that the server is up and reachable from here"
        );
    }

    #[test]
    fn a_time_out_loses_the_connection_only_once_connected() {
        let timed_out = || io::Error::new(io::ErrorKind::TimedOut, "Operation timed out");
        let connecting = Err::<(), _>(mysql_async::Error::from(timed_out()))
            .at(|| at(Step::Connecting(Purpose::Writing)))
            .expect_err("it failed");
        assert!(render(&connecting).starts_with("Error: connecting to the source"));
        let reading = Err::<(), _>(mysql_async::Error::from(timed_out()))
            .at(|| {
                at(Step::Reading {
                    table: "users".to_string(),
                })
            })
            .expect_err("it failed");
        assert!(render(&reading).starts_with("Error: lost the connection to the source"));
    }

    #[test]
    fn a_connection_that_ends_mid_packet_is_lost() {
        let cut = io::Error::other("bytes remaining on stream");
        let error = Err::<(), _>(mysql_async::Error::from(cut))
            .at(|| at(reading()))
            .expect_err("it failed");
        assert!(render(&error).starts_with("Error: lost the connection to the source"));
    }

    #[test]
    fn a_closed_connection_or_a_shutdown_is_a_lost_connection() {
        let target = |error: anyhow::Error| {
            let error = Err::<(), _>(error)
                .at(|| At {
                    side: Side::Target,
                    endpoint: endpoint(),
                    step: Step::Committing {
                        tables: vec!["orders".to_string(), "order_items".to_string()],
                    },
                })
                .expect_err("it failed");
            render(&error)
        };
        let closed = mysql_async::Error::Driver(mysql_async::DriverError::ConnectionClosed);
        let shutdown = mysql_async::Error::Server(mysql_async::ServerError {
            code: 1053,
            message: "Server shutdown in progress".to_string(),
            state: "08S01".to_string(),
        });
        for error in [closed, shutdown] {
            let text = target(error.into());
            assert!(
                text.starts_with(
                    "Error: lost the connection to the target (mysql://db1:3306/shop) while \
                     committing orders, order_items\n"
                ),
                "{text}"
            );
        }
    }

    #[test]
    fn the_steps_read_as_sentences() {
        let shown = |step| at(step).to_string();
        assert_eq!(
            shown(Step::Catalog(Catalog::Definitions)),
            "reading the table definitions for --create of the source (mysql://db1:3306/shop)"
        );
        assert_eq!(
            shown(Step::SettingUp),
            "setting up the source (mysql://db1:3306/shop)"
        );
        assert_eq!(
            shown(Step::Connecting(Purpose::Reading {
                table: "users".to_string()
            })),
            "connecting to the source (mysql://db1:3306/shop) to read users"
        );
    }

    /// The hints a failure gets, as text.
    fn hinted(cause: Cause, side: Side, step: Step, notes: &[&Note]) -> Vec<String> {
        let at = At {
            side,
            endpoint: endpoint(),
            step,
        };
        hints(Some(cause), Some(&at), notes, false)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    fn reading() -> Step {
        Step::Reading {
            table: "users".to_string(),
        }
    }

    fn writing() -> Step {
        Step::Writing {
            table: "users".to_string(),
        }
    }

    #[test]
    fn a_refused_connection_says_where_and_which_flag() {
        let connecting = Step::Connecting(Purpose::Writing);
        assert_eq!(
            hinted(Cause::Refused, Side::Target, connecting, &[]),
            [
                "nothing accepted the connection at db1:3306. Check the host and port in --target \
              (or TAPAS_TARGET_URL), and that the server is up and reachable from here"
            ]
        );
    }

    #[test]
    fn what_a_target_kept_names_the_tables_it_committed() {
        let kept = |tables: &[&str]| {
            Kept::Committed(tables.iter().map(ToString::to_string).collect()).to_string()
        };
        assert_eq!(
            kept(&[]),
            "the target rolled back everything: no table had committed before the run stopped"
        );
        assert_eq!(
            kept(&["users"]),
            "the target kept users, committed before the run stopped, and rolled back the rest"
        );
        assert_eq!(
            kept(&["users", "orders"]),
            "the target kept users and orders, committed before the run stopped, and rolled back \
             the rest"
        );
        assert_eq!(
            kept(&["users", "orders", "invoices"]),
            "the target kept users, orders and invoices, committed before the run stopped, and \
             rolled back the rest"
        );
        assert_eq!(
            kept(&["a", "b", "c", "d", "e", "f", "g"]),
            "the target kept a, b, c, d, e and 2 more tables, committed before the run stopped, \
             and rolled back the rest",
            "a long list is cut"
        );
    }

    #[test]
    fn a_lost_connection_says_which_side_and_what_the_target_kept() {
        let kept = Note::Kept(Kept::Committed(vec!["users".to_string()]));
        assert_eq!(
            hinted(Cause::ConnectionLost, Side::Source, reading(), &[&kept]),
            [
                "the source server, or something between, closed the connection: a KILL, a \
              restart, a failover, or a network or proxy timeout. Check the source's error log, \
              then run again"
            ],
            "what the target kept is about target failures"
        );
        assert_eq!(
            hinted(Cause::ConnectionLost, Side::Target, writing(), &[&kept]),
            [
                "the target server, or something between, closed the connection: a KILL, a \
                 restart or a network drop. Check the target's error log",
                "the target kept users, committed before the run stopped, and rolled back the rest"
            ]
        );
        let committing = Step::Committing {
            tables: vec!["users".to_string()],
        };
        let hints = hinted(Cause::ConnectionLost, Side::Target, committing, &[&kept]);
        assert_eq!(
            hints[1],
            "tapas can't tell whether this commit landed; check those tables on the target \
             before you run again"
        );
        assert_eq!(hints.len(), MOST_HINTS, "at most two hints");
    }

    #[test]
    fn a_time_out_blames_the_network_only_while_connecting() {
        let connecting = Step::Connecting(Purpose::Writing);
        assert!(
            hinted(Cause::TimedOut, Side::Target, connecting, &[])[0]
                .starts_with("the connection to db1:3306 timed out: a firewall")
        );
        let timed_out = || io::Error::new(io::ErrorKind::TimedOut, "timed out");
        let error = anyhow::Error::new(timed_out());
        let links: Vec<&(dyn StdError + 'static)> = error.chain().collect();
        assert_eq!(
            cause_of(&links, Some(&reading())),
            Some(Cause::ConnectionLost)
        );
    }

    #[test]
    fn server_codes_map_to_their_causes() {
        let mysql = [
            (1040, Cause::TooManyConnections),
            (1044, Cause::NoAccess),
            (1045, Cause::WrongPassword),
            (1049, Cause::UnknownDatabase),
            (1053, Cause::ConnectionLost),
            (1142, Cause::Privilege),
            (1153, Cause::PacketTooLarge),
            (1205, Cause::LockWait),
            (1213, Cause::Deadlock),
            // A user's own MAX_USER_CONNECTIONS; 1203 is the server-wide max_user_connections.
            (1226, Cause::TooManyConnections),
            (1290, Cause::ReadOnly),
            (3024, Cause::StatementTimeout),
            (4031, Cause::IdleTimeout),
        ];
        for (code, cause) in mysql {
            assert_eq!(mysql_cause(code), Some(cause), "{code}");
        }
        assert_eq!(mysql_cause(1146), None, "a missing table needs no hint");
        let postgres = [
            ("28P01", Cause::WrongPassword),
            ("3D000", Cause::UnknownDatabase),
            ("53300", Cause::TooManyConnections),
            ("25P03", Cause::IdleTimeout),
            ("57014", Cause::StatementTimeout),
            ("57P01", Cause::ConnectionLost),
            ("42501", Cause::Privilege),
        ];
        for (code, cause) in postgres {
            assert_eq!(postgres_cause(code), Some(cause), "{code}");
        }
    }

    #[test]
    fn auth_hints_tell_a_wrong_password_from_a_missing_grant() {
        let connecting = || Step::Connecting(Purpose::Catalog(Catalog::Tables));
        assert_eq!(
            hinted(Cause::WrongPassword, Side::Source, connecting(), &[]),
            [
                "check the user and password in --source (or TAPAS_SOURCE_URL); percent-encode \
              special characters in the password (@ as %40, / as %2F, # as %23)"
            ]
        );
        assert_eq!(
            hinted(Cause::NoAccess, Side::Source, connecting(), &[]),
            [
                "the user in --source (or TAPAS_SOURCE_URL) may not use that database; grant it \
              access, or use another user"
            ]
        );
    }

    #[test]
    fn idle_and_statement_timeouts_name_each_database_s_setting() {
        let postgres = |side| At {
            side,
            endpoint: Endpoint::parse("postgres://db2/shop").expect("the URL parses"),
            step: writing(),
        };
        let shown = |cause, at: &At| {
            hints(Some(cause), Some(at), &[], false)
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        };
        assert!(
            shown(Cause::IdleTimeout, &postgres(Side::Target))[0]
                .contains("ALTER ROLE <user> SET idle_in_transaction_session_timeout = 0")
        );
        assert!(
            hinted(Cause::IdleTimeout, Side::Target, writing(), &[])[0]
                .contains("ask its DBA to raise the global wait_timeout"),
            "MySQL has no per-user wait_timeout"
        );
        assert!(
            shown(Cause::StatementTimeout, &postgres(Side::Source))[0]
                .starts_with("the source cancelled the query after its statement_timeout")
        );
    }

    #[test]
    fn a_postgres_target_that_cant_skip_foreign_keys_is_told_how() {
        let at = |step| At {
            side: Side::Target,
            endpoint: Endpoint::parse("postgres://db2/shop").expect("the URL parses"),
            step,
        };
        assert_eq!(
            hints(
                Some(Cause::Privilege),
                Some(&at(Step::SettingUp)),
                &[],
                false
            ),
            [Hint::ReplicationRolePrivilege]
        );
        assert_eq!(
            hints(Some(Cause::Privilege), Some(&at(writing())), &[], false),
            [Hint::Privilege(Side::Target)]
        );
    }

    #[test]
    fn file_hints_come_only_without_a_database() {
        assert_eq!(
            hints(Some(Cause::StorageFull), None, &[], false),
            [Hint::StorageFull]
        );
        let error = anyhow::Error::new(io::Error::new(io::ErrorKind::NotFound, "No such file"))
            .context("creating out/sample.sql.partial");
        assert!(
            render(&error).ends_with(
                "\n\nhint: that folder doesn't exist; create it, or pick another path with -o"
            ),
            "{}",
            render(&error)
        );
    }

    #[test]
    fn a_url_that_needs_encoding_says_so_and_never_echoes_it() {
        let error =
            anyhow!("URL parse error: invalid port number").context(ParsingUrl(Side::Source));
        assert_eq!(
            render(&error),
            "Error: parsing the --source URL\n\nCaused by:\n    URL parse error: invalid port \
             number\n\nhint: percent-encode special characters in the user and password (@ as \
             %40, / as %2F, # as %23, ? as %3F)"
        );
        let garbled = At {
            side: Side::Source,
            endpoint: Endpoint::parse("mysql://u:1234/s3ntinel@db/shop").expect("it parses"),
            step: Step::Connecting(Purpose::Writing),
        };
        let shown = render(&garbled.wrap(anyhow!("failed to lookup address information")));
        assert!(
            !shown.contains("s3ntinel") && !shown.contains("1234"),
            "{shown}"
        );
        assert!(
            shown.contains("hint: percent-encode special characters"),
            "{shown}"
        );
    }

    #[test]
    fn a_note_changes_only_the_hints() {
        let error = Err::<(), _>(reset())
            .at(|| At {
                side: Side::Target,
                endpoint: endpoint(),
                step: writing(),
            })
            .context("running INSERT INTO `users` …")
            .expect_err("it failed");
        let before = format!("{error:#}");
        let noted = note(error, Note::Kept(Kept::Nothing));
        assert_eq!(
            format!("{noted:#}"),
            before,
            "a note reads as the error it wraps"
        );
        let shown = render(&noted);
        assert!(
            shown.starts_with(
                "Error: lost the connection to the target (mysql://db1:3306/shop) while writing \
                 users\n"
            ),
            "{shown}"
        );
        assert!(
            shown.ends_with("\nhint: the target rolled back the whole run"),
            "{shown}"
        );
    }

    #[test]
    fn a_second_failure_shows_on_one_line_after_the_first() {
        let first = Err::<(), _>(reset())
            .at(|| {
                at(Step::Reading {
                    table: "orders".to_string(),
                })
            })
            .context("tapas.yml sampler #3 (orders)")
            .expect_err("it failed");
        let then = Err::<(), _>(reset())
            .at(|| At {
                side: Side::Target,
                endpoint: endpoint(),
                step: Step::CommittingRun,
            })
            .expect_err("it failed");
        let error = note(
            TwoFailures::new(first, then).into(),
            Note::Kept(Kept::Nothing),
        );
        let shown = render(&error);
        assert!(
            shown.starts_with(
                "Error: lost the connection to the source (mysql://db1:3306/shop) while reading \
                 orders\n\
                 \n\
                 Caused by:\n    \
                 0: tapas.yml sampler #3 (orders)\n    \
                 1: Connection reset by peer\n\
                 \n\
                 also: lost the connection to the target (mysql://db1:3306/shop) while \
                 committing the run: Connection reset by peer\n\
                 \n\
                 hint: the source server"
            ),
            "the first failure leads, with its hints: {shown}"
        );
        assert!(
            shown.ends_with("then run again"),
            "the hints are the first failure's, and a source's failure gets no note on what the \
             target kept: {shown}"
        );
        assert!(
            has::<io::Error>(&error),
            "the first failure's cause is found"
        );
    }

    #[test]
    fn a_failed_sanitize_says_what_it_committed() {
        let hint = |committed: &[&str], each_table| {
            let progress = SanitizeProgress {
                committed: committed.iter().map(ToString::to_string).collect(),
                each_table,
            };
            hinted(
                Cause::Deadlock,
                Side::Target,
                Step::Sanitizing {
                    table: "accounts".to_string(),
                },
                &[&Note::Sanitize(progress)],
            )
            .remove(1)
        };
        let nothing = "nothing was changed: --transaction run rolls back every table";
        assert_eq!(hint(&[], false), nothing);
        assert_eq!(
            hint(&["users"], false),
            nothing,
            "with --transaction run the commit comes only at the end"
        );
        assert_eq!(
            hint(&[], true),
            "no table was committed: the target rolled back the one it was sanitizing"
        );
        assert_eq!(
            hint(&["users"], true),
            "users was committed and noted in _tapas_sanitized; a re-run skips it"
        );
        assert_eq!(
            hint(&["users", "orders"], true),
            "users, orders were committed and noted in _tapas_sanitized; a re-run skips them"
        );
    }

    #[test]
    fn a_missing_privilege_names_what_the_command_needs() {
        let sanitizing = Step::Sanitizing {
            table: "users".to_string(),
        };
        assert_eq!(
            hinted(Cause::Privilege, Side::Target, sanitizing, &[]),
            [
                "tapas sanitize needs UPDATE on the tables it sanitizes, and CREATE, SELECT and \
              INSERT on _tapas_sanitized"
            ]
        );
        assert!(
            hinted(Cause::Privilege, Side::Target, writing(), &[])[0]
                .contains("INSERT on the tables"),
            "a run writes rows"
        );
    }

    #[test]
    fn a_long_wait_for_the_target_is_blamed_only_past_ten_seconds() {
        let waited = |seconds| {
            let note = Note::Waited(Duration::from_secs(seconds));
            hinted(Cause::ConnectionLost, Side::Source, reading(), &[&note]).remove(0)
        };
        assert!(waited(9).starts_with("the source server, or something between"));
        assert_eq!(
            waited(10),
            "before this, the query waited 10s at once for the target to take its rows. If the \
             source's net_write_timeout is below 10s, MySQL closed the connection for it, and the \
             slow side is the target. Ask the source's DBA to raise the global \
             net_write_timeout, or lower --connections so the target keeps up"
        );
        assert!(waited(59).contains("If the source's net_write_timeout is below 59s"));
        assert_eq!(
            waited(75),
            "before this, the query waited 1m15s at once for the target to take its rows. MySQL \
             closes a connection whose client doesn't read for longer than net_write_timeout \
             (60s by default), so the slow side is likely the target. Ask the source's DBA to \
             raise the global net_write_timeout, or lower --connections so the target keeps up"
        );
    }

    #[test]
    fn a_long_idle_spell_on_the_target_is_blamed_only_past_ten_seconds() {
        let idle = |seconds| {
            let note = Note::Idle(Duration::from_secs(seconds));
            hinted(Cause::ConnectionLost, Side::Target, writing(), &[&note]).remove(0)
        };
        assert!(idle(9).starts_with("the target server, or something between"));
        assert_eq!(
            idle(580),
            "the connection sat idle for 9m40s waiting for the source's rows. A wait_timeout on \
             the target, or a proxy or load balancer idle timeout, shorter than that closes it; \
             ask the target's DBA to raise them"
        );
    }

    #[test]
    fn a_postgres_statement_timeout_after_a_wait_blames_the_target() {
        let at = At {
            side: Side::Source,
            endpoint: Endpoint::parse("postgres://db1/shop").expect("the URL parses"),
            step: reading(),
        };
        let note = Note::Waited(Duration::from_secs(12));
        let shown = hints(Some(Cause::StatementTimeout), Some(&at), &[&note], false);
        assert_eq!(shown, [Hint::TimeoutAfterWaiting(Duration::from_secs(12))]);
        let note = Note::Waited(Duration::from_secs(3));
        let shown = hints(Some(Cause::StatementTimeout), Some(&at), &[&note], false);
        assert!(matches!(shown[..], [Hint::StatementTimeout { .. }]));
    }
}
