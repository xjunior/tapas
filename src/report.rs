//! What a failure tells the user: where it happened, each of its causes once, and what to do.
//!
//! Errors keep anyhow's chain of contexts. The driver calls attach an [`At`], which says which
//! side, which database and which step failed, and [`render`] turns the chain into the text
//! `tapas` prints.

use std::error::Error as StdError;
use std::fmt::{self, Display, Formatter, Write};
use std::io;

use crate::endpoint::{Endpoint, Side};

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

/// What tapas recognises as the reason for a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cause {
    /// The server, or something between, closed the connection.
    ConnectionLost,
}

/// Returns the text `tapas` prints for `error`: `Error: ` and where it happened or its outermost
/// message, then each cause once, as anyhow does but without the drivers' wrappers that repeat
/// what they wrap.
#[must_use]
pub fn render(error: &anyhow::Error) -> String {
    let links: Vec<&(dyn StdError + 'static)> = error.chain().collect();
    let at = links
        .iter()
        .find_map(|link| link.downcast_ref::<Located>())
        .map(|located| &located.at);
    let cause = cause_of(&links, at.map(|at| &at.step));
    let mut shown: Vec<String> = links
        .iter()
        .filter(|link| !hidden(**link))
        .map(ToString::to_string)
        .collect();

    let header = match (at, cause) {
        (Some(at), Some(Cause::ConnectionLost)) => at.lost(),
        (Some(at), None) => at.to_string(),
        (None, Some(Cause::ConnectionLost) | None) if shown.is_empty() => error.to_string(),
        (None, Some(Cause::ConnectionLost) | None) => shown.remove(0),
    };
    let mut text = format!("Error: {header}");
    if !shown.is_empty() {
        text.push_str("\n\nCaused by:");
        let numbered = shown.len() > 1;
        for (number, cause) in shown.iter().enumerate() {
            text.push('\n');
            write_indented(&mut text, cause, numbered.then_some(number));
        }
    }
    text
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

/// Finds what tapas recognises in an error's chain, `links`, at `step`.
fn cause_of(links: &[&(dyn StdError + 'static)], step: Option<&Step>) -> Option<Cause> {
    let connecting = matches!(step, Some(Step::Connecting(_)));
    links.iter().find_map(|link| {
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
        // Once connected, a time-out comes from TCP keepalives or retransmits giving up.
        io::ErrorKind::TimedOut if !connecting => Some(Cause::ConnectionLost),
        _ => None,
    }
}

/// What the MySQL server error `code` means.
fn mysql_cause(code: u16) -> Option<Cause> {
    match code {
        // Server shutdown in progress; connection was killed.
        1053 | 1927 => Some(Cause::ConnectionLost),
        _ => None,
    }
}

/// What the Postgres SQLSTATE `code` means.
fn postgres_cause(code: &str) -> Option<Cause> {
    match code {
        // admin_shutdown, crash_shutdown, cannot_connect_now.
        "57P01" | "57P02" | "57P03" => Some(Cause::ConnectionLost),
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
             2: Connection reset by peer"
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
             Connection refused"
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
}
