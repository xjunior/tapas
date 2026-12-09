//! What the MySQL driver's errors mean, and the words of the hints that name MySQL's settings.

use std::error::Error as StdError;
use std::fmt::{self, Display, Formatter};
use std::time::Duration;

use mysql_async::Value;

use crate::db::{Dialect, Side};
use crate::duration;
use crate::report::{Cause, HIDDEN, Hint, NOTABLE_WAIT};

/// The least net_write_timeout tapas gives its source sessions, so a target slower than the
/// server's default doesn't make it close a source query's connection.
pub(crate) const SOURCE_NET_WRITE_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// The error of a value the driver gave in a form the text protocol never sends, which the row
/// loop can't write as a literal: a bug in tapas or the driver. The value is one of the row's, so
/// [`without_values`] hides it.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnexpectedValue {
    /// The value, as the driver's `Debug` writes it.
    value: String,
    table: String,
    column: String,
}

impl UnexpectedValue {
    /// The error of `value`, read from `column` of `table`.
    pub(crate) fn new(value: &Value, table: &str, column: &str) -> Self {
        Self {
            value: format!("{value:?}"),
            table: table.to_string(),
            column: column.to_string(),
        }
    }

    /// What the error says, with `value` where the value goes.
    fn text(&self, value: &str) -> String {
        format!("unexpected value {value} in {}.{}", self.table, self.column)
    }
}

impl Display for UnexpectedValue {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text(&self.value))
    }
}

impl StdError for UnexpectedValue {}

/// What `link`, one error of a chain, means when it's the driver's.
pub(crate) fn cause(link: &(dyn StdError + 'static)) -> Option<Cause> {
    if let Some(mysql_async::DriverError::ConnectionClosed) =
        link.downcast_ref::<mysql_async::DriverError>()
    {
        return Some(Cause::ConnectionLost);
    }
    if let Some(error) = link.downcast_ref::<mysql_async::ServerError>() {
        return cause_of_code(error.code);
    }
    None
}

/// What the MySQL server error `code` means.
fn cause_of_code(code: u16) -> Option<Cause> {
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

/// Whether `link` is the server saying it can't answer the query that asks what it is: it has no
/// such system variable (1193), as a server that is only compatible with MySQL may not.
pub(crate) fn cannot_say_what_it_is(link: &(dyn StdError + 'static)) -> bool {
    let error = link.downcast_ref::<mysql_async::ServerError>();
    error.is_some_and(|error| error.code == 1193)
}

/// The text of `link` with the value it quotes hidden, when it's a server error that quotes one
/// of the row's values, or the row loop's [`UnexpectedValue`].
pub(crate) fn without_values(link: &(dyn StdError + 'static)) -> Option<String> {
    if let Some(unexpected) = link.downcast_ref::<UnexpectedValue>() {
        return Some(unexpected.text(HIDDEN));
    }
    let error = link.downcast_ref::<mysql_async::ServerError>()?;
    let message = message_without_value(error.code, &error.message)?;
    Some(link.to_string().replacen(&error.message, &message, 1))
}

/// `message`, of the server error `code`, with the value it quotes hidden; `None` when it quotes
/// none. 1264 (out of range) and 1406 (too long) name only the column.
fn message_without_value(code: u16, message: &str) -> Option<String> {
    match code {
        // Duplicate entry '…' for key '…'; Incorrect datetime value: '…' for column '…' at row 1;
        // Incorrect integer value: '…' for column '…' at row 1.
        1062 | 1292 | 1366 => {}
        _ => return None,
    }
    // MySQL doesn't escape a quote inside the value, so the value ends at the last `' for `.
    let start = message.find('\'')? + 1;
    let end = message
        .rfind("' for ")
        .or_else(|| message.rfind('\''))
        .filter(|end| *end >= start)
        .unwrap_or(message.len());
    Some(format!("{}{HIDDEN}{}", &message[..start], &message[end..]))
}

/// Whether `link` is one of the driver's errors that wraps another and repeats its text.
pub(crate) fn is_wrapper(link: &(dyn StdError + 'static)) -> bool {
    link.is::<mysql_async::Error>() || link.is::<mysql_async::IoError>()
}

/// The hint for a database with no tables, whose URL `names_database` or not.
pub(crate) fn no_tables_hint(names_database: bool) -> Option<Hint> {
    (!names_database).then_some(Hint::NameTheDatabase)
}

/// The hint for a source connection lost after its query `waited` for the target, when the wait
/// likely caused it: MySQL closes a connection whose client doesn't read for longer than
/// net_write_timeout.
pub(crate) fn source_lost_hint(waited: Option<Duration>) -> Option<Hint> {
    waited
        .filter(|waited| *waited >= NOTABLE_WAIT)
        .map(Hint::SourceWaited)
}

/// The hint for a query `side` cancelled after its statement timeout.
pub(crate) fn statement_timeout_hint(side: Side, _waited: Option<Duration>) -> Hint {
    Hint::StatementTimeout {
        side,
        dialect: Dialect::MySql,
    }
}

/// The hint for a target that refused a privilege while its session was set up: none of
/// MySQL's own.
pub(crate) fn setting_up_privilege_hint() -> Option<Hint> {
    None
}

/// The setting after which MySQL cancels a query.
pub(crate) const STATEMENT_TIMEOUT: &str = "max_execution_time";

/// Writes the hint for a source query that `waited` for the target before the source closed its
/// connection.
pub(crate) fn source_waited(f: &mut Formatter<'_>, waited: Duration) -> fmt::Result {
    if waited >= SOURCE_NET_WRITE_TIMEOUT {
        return write!(
            f,
            "before this, the query waited {} at once for the target to take its rows. MySQL \
             closes a connection whose client doesn't read for longer than net_write_timeout, \
             which tapas raises to an hour, so the slow side is likely the target. Lower \
             --connections so the target keeps up, or ask the source's DBA to raise the global \
             net_write_timeout",
            duration::format(waited)
        );
    }
    write!(
        f,
        "before this, the query waited {} at once for the target to take its rows. tapas raises \
         the source's net_write_timeout to an hour, so a proxy or load balancer between with a \
         shorter idle timeout likely closed the connection, and the slow side is the target. \
         Raise that idle timeout, or lower --connections so the target keeps up",
        duration::format(waited)
    )
}

/// Writes the hint for a target connection lost after it sat `idle`.
pub(crate) fn target_idle(f: &mut Formatter<'_>, idle: Duration) -> fmt::Result {
    write!(
        f,
        "the connection sat idle for {} waiting for the source's rows. A wait_timeout on \
         the target, or a proxy or load balancer idle timeout, shorter than that closes \
         it; ask the target's DBA to raise them",
        duration::format(idle)
    )
}

/// Writes the hint for a server certificate tapas doesn't trust.
pub(crate) fn untrusted_certificate(f: &mut Formatter<'_>) -> fmt::Result {
    f.write_str(
        "the server's certificate isn't from a public authority (Amazon RDS uses its own), \
         and tapas trusts only public ones",
    )
}

/// Writes the hint for a statement bigger than max_allowed_packet.
pub(crate) fn packet_too_large(f: &mut Formatter<'_>) -> fmt::Result {
    f.write_str(
        "put fewer rows in each INSERT: `batch_rows: 50` for that table, or --batch-rows, \
         or raise max_allowed_packet on the target",
    )
}

/// Writes the hint for a connection `side` closed after it sat idle.
pub(crate) fn idle_timeout(f: &mut Formatter<'_>, side: Side) -> fmt::Result {
    write!(
        f,
        "{side} closed the connection after it sat idle longer than wait_timeout, while \
         tapas waited for the other side. MySQL sets it per server, not per user: ask its \
         DBA to raise the global wait_timeout"
    )
}

/// Writes the hint for a URL that names no database.
pub(crate) fn name_the_database(f: &mut Formatter<'_>) -> fmt::Result {
    f.write_str("the URL names no database; add it, as in mysql://user@host:3306/shop")
}

#[cfg(test)]
mod tests {
    use anyhow::Context;

    use super::*;
    use crate::report::{self, Values};

    #[test]
    fn a_value_the_row_loop_cannot_write_shows_only_with_debug() {
        let unexpected = UnexpectedValue::new(&Value::Int(4111), "cards", "number");
        let error = Err::<(), _>(unexpected)
            .context("running SELECT * FROM `cards`")
            .expect_err("it failed");
        assert_eq!(
            report::render(&error, Values::Hidden),
            "Error: running SELECT * FROM `cards`\n\nCaused by:\n    unexpected value <hidden> \
             in cards.number"
        );
        assert_eq!(
            report::render(&error, Values::Shown),
            "Error: running SELECT * FROM `cards`\n\nCaused by:\n    unexpected value Int(4111) \
             in cards.number"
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
            assert_eq!(cause_of_code(code), Some(cause), "{code}");
        }
        assert_eq!(cause_of_code(1146), None, "a missing table needs no hint");
    }

    #[test]
    fn messages_that_quote_a_value_hide_it() {
        let quoting = [
            (
                1062,
                "Duplicate entry 'O'Brien-1' for key 'users.name'",
                "Duplicate entry '<hidden>' for key 'users.name'",
            ),
            (
                1292,
                "Incorrect datetime value: '2020-13-45' for column 'd' at row 1",
                "Incorrect datetime value: '<hidden>' for column 'd' at row 1",
            ),
            (
                1292,
                "Truncated incorrect DOUBLE value: 'abc'",
                "Truncated incorrect DOUBLE value: '<hidden>'",
            ),
            (
                1366,
                "Incorrect integer value: 'abc' for column 'n' at row 1",
                "Incorrect integer value: '<hidden>' for column 'n' at row 1",
            ),
        ];
        for (code, message, hidden) in quoting {
            assert_eq!(
                message_without_value(code, message).as_deref(),
                Some(hidden),
                "{code}"
            );
        }
        assert_eq!(
            message_without_value(1406, "Data too long for column 'token' at row 1"),
            None,
            "names only the column"
        );
    }

    #[test]
    fn a_server_error_shows_with_its_value_hidden() {
        let error = mysql_async::ServerError {
            code: 1062,
            message: "Duplicate entry 'b2' for key 'users.token'".to_owned(),
            state: "23000".to_owned(),
        };
        assert_eq!(
            without_values(&error).as_deref(),
            Some("ERROR 1062 (23000): Duplicate entry '<hidden>' for key 'users.token'")
        );
    }
}
