//! What the MySQL driver's errors mean, and the words of the hints that name MySQL's settings.

use std::error::Error as StdError;
use std::fmt::{self, Formatter};
use std::time::Duration;

use crate::db::{Dialect, Side};
use crate::report::{Cause, Hint, NOTABLE_WAIT, seconds};

/// MySQL's default net_write_timeout: a source query whose client doesn't read for this long is
/// closed by the server.
const NET_WRITE_TIMEOUT: Duration = Duration::from_secs(60);

/// The least net_write_timeout tapas gives its source sessions, so a target slower than the
/// server's default doesn't make it close a source query's connection.
pub(crate) const SOURCE_NET_WRITE_TIMEOUT: Duration = Duration::from_secs(60 * 60);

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
    if waited >= NET_WRITE_TIMEOUT {
        return write!(
            f,
            "before this, the query waited {} at once for the target to take its rows. MySQL \
             closes a connection whose client doesn't read for longer than net_write_timeout \
             (60s by default), so the slow side is likely the target. Ask the source's DBA to \
             raise the global net_write_timeout, or lower --connections so the target keeps up",
            seconds(waited)
        );
    }
    write!(
        f,
        "before this, the query waited {waited} at once for the target to take its rows. If \
         the source's net_write_timeout is below {waited}, MySQL closed the connection for \
         it, and the slow side is the target. Ask the source's DBA to raise the global \
         net_write_timeout, or lower --connections so the target keeps up",
        waited = seconds(waited)
    )
}

/// Writes the hint for a target connection lost after it sat `idle`.
pub(crate) fn target_idle(f: &mut Formatter<'_>, idle: Duration) -> fmt::Result {
    write!(
        f,
        "the connection sat idle for {} waiting for the source's rows. A wait_timeout on \
         the target, or a proxy or load balancer idle timeout, shorter than that closes \
         it; ask the target's DBA to raise them",
        seconds(idle)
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
    use super::*;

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
}
