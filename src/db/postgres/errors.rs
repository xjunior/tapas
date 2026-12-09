//! What the Postgres driver's errors mean, and the words of the hints that name Postgres's
//! settings.

use std::error::Error as StdError;
use std::fmt::{self, Formatter};
use std::time::Duration;

use crate::db::{Dialect, Side};
use crate::duration;
use crate::report::{Cause, HIDDEN, Hint, NOTABLE_WAIT};

/// What `link`, one error of a chain, means when it's the driver's.
pub(crate) fn cause(link: &(dyn StdError + 'static)) -> Option<Cause> {
    if let Some(error) = link.downcast_ref::<tokio_postgres::Error>()
        && error.is_closed()
    {
        return Some(Cause::ConnectionLost);
    }
    if let Some(error) = link.downcast_ref::<tokio_postgres::error::DbError>() {
        return cause_of_code(error.code().code());
    }
    None
}

/// What the Postgres SQLSTATE `code` means.
fn cause_of_code(code: &str) -> Option<Cause> {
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

/// Whether `link` is the server saying it can't answer the query that asks what it is.
pub(crate) fn cannot_say_what_it_is(link: &(dyn StdError + 'static)) -> bool {
    let error = link.downcast_ref::<tokio_postgres::error::DbError>();
    error.is_some_and(|error| lacks_what_identity_reads(error.code().code()))
}

/// Whether the SQLSTATE `code` says the server has no such function (42883) or table (42P01), as
/// one that is only compatible with Postgres may not, or doesn't let the user read it (42501).
fn lacks_what_identity_reads(code: &str) -> bool {
    matches!(code, "42883" | "42P01" | "42501")
}

/// The text of `link` with the values it quotes hidden, when it's a server error that may quote
/// the row's values: its DETAIL line, such as `Key (id)=(1) already exists.` or `Failing row
/// contains (…)`, and the value a data exception's message quotes.
pub(crate) fn without_values(link: &(dyn StdError + 'static)) -> Option<String> {
    let error = link.downcast_ref::<tokio_postgres::error::DbError>()?;
    let message = message_without_value(error.code().code(), error.message());
    if message.is_none() && error.detail().is_none() {
        return None;
    }
    let mut text = link.to_string();
    if let Some(message) = message {
        text = text.replacen(error.message(), &message, 1);
    }
    if let Some(detail) = error.detail() {
        text = text.replacen(
            &format!("\nDETAIL: {detail}"),
            &format!("\nDETAIL: {HIDDEN}"),
            1,
        );
    }
    Some(text)
}

/// `message`, of the SQLSTATE `code`, with the value it quotes hidden; `None` when it quotes
/// none. Only data exceptions (class 22) quote one, such as `invalid input syntax for type
/// integer: "abc"` or `value "100000" is out of range for type smallint`.
fn message_without_value(code: &str, message: &str) -> Option<String> {
    if !code.starts_with("22") {
        return None;
    }
    // Postgres doesn't escape a quote inside the value, so the value ends at the last one.
    let start = message.find('"')? + 1;
    let end = message
        .rfind('"')
        .filter(|end| *end >= start)
        .unwrap_or(message.len());
    Some(format!("{}{HIDDEN}{}", &message[..start], &message[end..]))
}

/// Whether `link` is one of the driver's errors that wraps another and repeats its text.
pub(crate) fn is_wrapper(link: &(dyn StdError + 'static)) -> bool {
    link.is::<tokio_postgres::Error>()
}

/// The hint for a database with no tables: Postgres reads `current_schema()`, whatever the URL
/// names.
pub(crate) fn no_tables_hint(_names_database: bool) -> Option<Hint> {
    Some(Hint::CurrentSchema)
}

/// The hint for a source connection lost after its query `waited` for the target: none of
/// Postgres's own.
pub(crate) fn source_lost_hint(_waited: Option<Duration>) -> Option<Hint> {
    None
}

/// The hint for a query `side` cancelled after its statement timeout. A source query that
/// `waited` long for the target likely timed out for it.
pub(crate) fn statement_timeout_hint(side: Side, waited: Option<Duration>) -> Hint {
    match waited {
        Some(waited) if side == Side::Source && waited >= NOTABLE_WAIT => {
            Hint::TimeoutAfterWaiting(waited)
        }
        Some(_) | None => Hint::StatementTimeout {
            side,
            dialect: Dialect::Postgres,
        },
    }
}

/// The hint for a target that refused a privilege while its session was set up: skipping its
/// foreign key checks takes a role that may set session_replication_role.
pub(crate) fn setting_up_privilege_hint() -> Option<Hint> {
    Some(Hint::ReplicationRolePrivilege)
}

/// The setting after which Postgres cancels a query.
pub(crate) const STATEMENT_TIMEOUT: &str = "statement_timeout";

/// Writes the hint for a source query that waited for the target before its statement timeout
/// cancelled it.
pub(crate) fn timeout_after_waiting(f: &mut Formatter<'_>, waited: Duration) -> fmt::Result {
    write!(
        f,
        "the source cancelled the query after its statement_timeout, and it had waited {} \
         at once for the target to take its rows: the slow side is likely the target. Raise \
         statement_timeout for tapas's user on the source, or lower --connections so the \
         target keeps up",
        duration::format(waited)
    )
}

/// Writes the hint for a target connection lost after it sat `idle` in its transaction.
pub(crate) fn target_idle(f: &mut Formatter<'_>, idle: Duration) -> fmt::Result {
    write!(
        f,
        "the connection sat idle in its transaction for {} waiting for the source's rows. \
         tapas turns off idle_in_transaction_session_timeout unless {} URL sets it, \
         so a timeout there, or a proxy or load balancer idle timeout, shorter than that \
         closed it",
        duration::format(idle),
        Side::Target
    )
}

/// Writes the hint for a server certificate tapas doesn't trust.
pub(crate) fn untrusted_certificate(f: &mut Formatter<'_>) -> fmt::Result {
    f.write_str(
        "the server's certificate isn't from a public authority (Amazon RDS uses its own), \
         and tapas trusts only public ones. Adding ?sslmode=disable to the URL connects \
         without TLS, if your network allows it",
    )
}

/// Writes the hint for a connection `side` closed after it sat idle in a transaction. tapas
/// turns the timeout off on the target, unless its URL sets it.
pub(crate) fn idle_timeout(f: &mut Formatter<'_>, side: Side) -> fmt::Result {
    match side {
        Side::Source => write!(
            f,
            "tapas keeps a transaction open on {side} while it waits for the other side, and \
             its idle_in_transaction_session_timeout ended it. Raise it for tapas's user, for \
             example ALTER ROLE <user> SET idle_in_transaction_session_timeout = 0"
        ),
        Side::Target => write!(
            f,
            "tapas keeps a transaction open on {side} while it waits for the other side, and \
             the idle_in_transaction_session_timeout {side} URL sets ended it. Raise it there, \
             or leave it out and tapas turns it off"
        ),
    }
}

/// Writes the hint for a target user that can't skip foreign key checks.
pub(crate) fn replication_role_privilege(f: &mut Formatter<'_>) -> fmt::Result {
    f.write_str(
        "skipping the target's foreign key checks takes a superuser, or on Postgres 15 and \
         later, GRANT SET ON PARAMETER session_replication_role TO the user",
    )
}

/// Writes the hint for a connection pooler that refuses the `options` startup parameter.
pub(crate) fn pooler_refused_options(f: &mut Formatter<'_>) -> fmt::Result {
    f.write_str(
        "tapas sets its read-only and date settings through the `options` startup \
         parameter, which this connection pooler refuses. Point --source at Postgres \
         itself",
    )
}

/// Writes the hint for a database whose current schema has no tables.
pub(crate) fn current_schema(f: &mut Formatter<'_>) -> fmt::Result {
    f.write_str(
        "tapas reads the tables of current_schema(); for another schema, add \
         ?options=-c%20search_path%3Dapp to the URL",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_codes_map_to_their_causes() {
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
            assert_eq!(cause_of_code(code), Some(cause), "{code}");
        }
    }

    #[test]
    fn only_a_server_that_lacks_or_refuses_the_identity_query_cannot_say_what_it_is() {
        for code in ["42883", "42P01", "42501"] {
            assert!(lacks_what_identity_reads(code), "{code}");
        }
        // A cancelled query, a server shutting down, a syntax error.
        for code in ["57014", "57P01", "42601"] {
            assert!(!lacks_what_identity_reads(code), "{code}");
        }
    }

    #[test]
    fn data_exceptions_hide_the_value_they_quote() {
        let quoting = [
            (
                "22P02",
                "invalid input syntax for type integer: \"a\"b\"",
                "invalid input syntax for type integer: \"<hidden>\"",
            ),
            (
                "22003",
                "value \"100000\" is out of range for type smallint",
                "value \"<hidden>\" is out of range for type smallint",
            ),
            (
                "22008",
                "date/time field value out of range: \"2020-13-45\"",
                "date/time field value out of range: \"<hidden>\"",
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
            message_without_value(
                "23505",
                "duplicate key value violates unique constraint \"users_pkey\""
            ),
            None,
            "the constraint's name is no value; the DETAIL line holds it"
        );
    }
}
