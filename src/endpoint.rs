//! Where a database is, read from its URL without the user or password, and which side of a run
//! it is on.

use std::fmt::{self, Display, Formatter};

use mysql_async::Opts;
use tokio_postgres::config::Host;

use crate::postgres;
use crate::sql::Dialect;

/// Which side of a run a database is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// The database tapas reads.
    Source,
    /// The database tapas writes, or sanitizes in place.
    Target,
}

impl Side {
    /// The option, and its environment variable, that gives this side's URL.
    #[must_use]
    pub fn flag(self) -> &'static str {
        match self {
            Side::Source => "--source (or TAPAS_SOURCE_URL)",
            Side::Target => "--target (or TAPAS_TARGET_URL)",
        }
    }
}

impl Display for Side {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Side::Source => "the source",
            Side::Target => "the target",
        })
    }
}

/// Where a database is: its kind, host, port and database, and never its user or password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    dialect: Dialect,
    host: String,
    port: u16,
    /// The database the URL names.
    database: Option<String>,
    /// The database Postgres connects to when the URL names none: the user's name.
    implied_database: Option<String>,
}

impl Endpoint {
    /// Reads where the database at `url` is. Returns nothing for a URL that isn't `mysql://` or
    /// `postgres://`, or doesn't parse.
    #[must_use]
    pub fn parse(url: &str) -> Option<Self> {
        match Dialect::from_url(url)? {
            Dialect::MySql => {
                let options = Opts::from_url(url).ok()?;
                Some(Self {
                    dialect: Dialect::MySql,
                    host: options.ip_or_hostname().to_string(),
                    port: options.tcp_port(),
                    database: options.db_name().map(str::to_string),
                    implied_database: None,
                })
            }
            Dialect::Postgres => {
                let config = postgres::config(url).ok()?;
                let host = match config.get_hosts().first() {
                    Some(Host::Tcp(name)) => name.clone(),
                    #[cfg(unix)]
                    Some(Host::Unix(path)) => path.display().to_string(),
                    None => "localhost".to_string(),
                };
                Some(Self {
                    dialect: Dialect::Postgres,
                    host,
                    port: config.get_ports().first().copied().unwrap_or(5432),
                    database: config.get_dbname().map(str::to_string),
                    implied_database: config.get_user().map(str::to_string),
                })
            }
        }
    }

    /// Returns `host:port/database`.
    #[must_use]
    pub fn location(&self) -> String {
        let database = self
            .database
            .as_deref()
            .or(self.implied_database.as_deref())
            .unwrap_or_default();
        format!("{}:{}/{database}", self.host, self.port)
    }

    /// Returns whether `other` is the same database on the same server.
    #[must_use]
    pub fn is_same_database(&self, other: &Endpoint) -> bool {
        self.dialect == other.dialect && self.location() == other.location()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn location(url: &str) -> String {
        Endpoint::parse(url).expect("the URL parses").location()
    }

    #[test]
    fn reads_the_host_port_and_database() {
        assert_eq!(location("mysql://root:secret@db:3307/shop"), "db:3307/shop");
        assert_eq!(location("mysql://db/shop"), "db:3306/shop");
        assert_eq!(
            location("postgres://root:secret@db:5433/shop"),
            "db:5433/shop"
        );
        assert_eq!(location("postgresql://db/shop"), "db:5432/shop");
    }

    #[test]
    fn refuses_urls_of_other_kinds() {
        assert_eq!(Endpoint::parse("sqlite://secret.db"), None);
        assert_eq!(Endpoint::parse("not a url"), None);
    }
}
