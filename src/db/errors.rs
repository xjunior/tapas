//! What a failure means on each database: its driver's errors, and the hints that name its
//! settings. Each database's `errors.rs` says it for its own.

use std::error::Error as StdError;
use std::fmt::{self, Formatter};
use std::time::Duration;

use super::{Dialect, Side, mysql, postgres};
use crate::report::{Cause, Hint};

pub(crate) use mysql::errors::{name_the_database, packet_too_large, source_waited};
pub(crate) use postgres::errors::{
    current_schema, pooler_refused_options, replication_role_privilege, timeout_after_waiting,
};

/// What `link`, one error of a chain, means when it's one of a driver's.
pub(crate) fn driver_cause(link: &(dyn StdError + 'static)) -> Option<Cause> {
    mysql::errors::cause(link).or_else(|| postgres::errors::cause(link))
}

/// Whether `error` is a server saying it can't answer the query that asks what it is, because it
/// lacks or refuses what the query reads. Any other failure, such as a lost connection, isn't.
pub(crate) fn cannot_say_what_it_is(error: &anyhow::Error) -> bool {
    let mut links = error.chain();
    links.any(|link| {
        mysql::errors::cannot_say_what_it_is(link) || postgres::errors::cannot_say_what_it_is(link)
    })
}

/// The text of `link` with the row values it quotes hidden, when it's one of a driver's errors
/// that quotes them, or an error of a database's row loop about a value.
pub(crate) fn driver_text_without_values(link: &(dyn StdError + 'static)) -> Option<String> {
    mysql::errors::without_values(link).or_else(|| postgres::errors::without_values(link))
}

/// Whether `link` is one of a driver's errors that wraps another and repeats its text.
pub(crate) fn is_driver_wrapper(link: &(dyn StdError + 'static)) -> bool {
    mysql::errors::is_wrapper(link) || postgres::errors::is_wrapper(link)
}

impl Dialect {
    /// The hint for a database with no tables, whose URL `names_database` or not.
    pub(crate) fn no_tables_hint(self, names_database: bool) -> Option<Hint> {
        match self {
            Dialect::MySql => mysql::errors::no_tables_hint(names_database),
            Dialect::Postgres => postgres::errors::no_tables_hint(names_database),
        }
    }

    /// The hint for a source connection lost after its query `waited` for the target, when the
    /// database blames the wait; otherwise nothing.
    pub(crate) fn source_lost_hint(self, waited: Option<Duration>) -> Option<Hint> {
        match self {
            Dialect::MySql => mysql::errors::source_lost_hint(waited),
            Dialect::Postgres => postgres::errors::source_lost_hint(waited),
        }
    }

    /// The hint for a query `side` cancelled after its statement timeout, which `waited` for the
    /// target before.
    pub(crate) fn statement_timeout_hint(self, side: Side, waited: Option<Duration>) -> Hint {
        match self {
            Dialect::MySql => mysql::errors::statement_timeout_hint(side, waited),
            Dialect::Postgres => postgres::errors::statement_timeout_hint(side, waited),
        }
    }

    /// The hint for a target that refused a privilege while its session was set up, if the
    /// database has one of its own.
    pub(crate) fn setting_up_privilege_hint(self) -> Option<Hint> {
        match self {
            Dialect::MySql => mysql::errors::setting_up_privilege_hint(),
            Dialect::Postgres => postgres::errors::setting_up_privilege_hint(),
        }
    }

    /// The setting after which the database cancels a query.
    pub(crate) fn statement_timeout(self) -> &'static str {
        match self {
            Dialect::MySql => mysql::errors::STATEMENT_TIMEOUT,
            Dialect::Postgres => postgres::errors::STATEMENT_TIMEOUT,
        }
    }

    /// Writes the hint for a target connection lost after it sat `idle`.
    pub(crate) fn write_target_idle(self, f: &mut Formatter<'_>, idle: Duration) -> fmt::Result {
        match self {
            Dialect::MySql => mysql::errors::target_idle(f, idle),
            Dialect::Postgres => postgres::errors::target_idle(f, idle),
        }
    }

    /// Writes the hint for a server certificate tapas doesn't trust.
    pub(crate) fn write_untrusted_certificate(self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Dialect::MySql => mysql::errors::untrusted_certificate(f),
            Dialect::Postgres => postgres::errors::untrusted_certificate(f),
        }
    }

    /// Writes the hint for a connection `side` closed after it sat idle.
    pub(crate) fn write_idle_timeout(self, f: &mut Formatter<'_>, side: Side) -> fmt::Result {
        match self {
            Dialect::MySql => mysql::errors::idle_timeout(f, side),
            Dialect::Postgres => postgres::errors::idle_timeout(f, side),
        }
    }
}
