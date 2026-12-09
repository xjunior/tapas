//! Where a database is, read from its URL without the user or password, and which side of a run
//! it is on.

use std::collections::BTreeSet;
use std::fmt::{self, Display, Formatter};

use anyhow::{Result, bail};

use super::Dialect;
use super::{mysql, postgres};

/// Which side of a run a database is on.
///
/// This is the one place that names a side. It shows as `the source` or `the target`, which is
/// also how a message names its URL: `the target URL`, true whether the URL came from the option
/// or from its environment variable. [`Side::flag`] names both, for a hint that says where to
/// change it.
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
    /// Nothing when an unencoded `/` or `@` in the user or password moved part of them into the
    /// host or the database, so no part can be shown safely.
    address: Option<Address>,
}

/// Where a database is, as each database's `connect.rs` reads it from a URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Address {
    /// The first host the URL names, which is the one shown.
    pub(super) host: String,
    pub(super) port: u16,
    /// The hosts a URL lists after the first, for a database that tries them in turn.
    pub(super) fallbacks: Vec<Server>,
    /// The database the URL names.
    pub(super) database: Option<String>,
    /// The database Postgres connects to when the URL names none: the user's name. Only compared,
    /// never shown.
    pub(super) implied_database: Option<String>,
}

/// A host and the port a server listens on there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Server {
    pub(super) host: String,
    pub(super) port: u16,
}

/// Returns `host` as a name lookup reads it: without letter case, or the dot that ends a full
/// name. A socket's path stays as it is.
fn canonical_host(host: &str) -> String {
    if host.starts_with('/') {
        return host.to_string();
    }
    host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase()
}

impl Address {
    /// The servers the URL names, each host as a name lookup reads it, in an order that doesn't
    /// depend on the URL's.
    fn servers(&self) -> BTreeSet<(String, u16)> {
        let mut servers = BTreeSet::from([(canonical_host(&self.host), self.port)]);
        for server in &self.fallbacks {
            servers.insert((canonical_host(&server.host), server.port));
        }
        servers
    }
}

impl Endpoint {
    /// Reads where the database at `url` is. Returns nothing for a URL that isn't `mysql://` or
    /// `postgres://`, or doesn't parse.
    #[must_use]
    pub fn parse(url: &str) -> Option<Self> {
        let dialect = Dialect::from_url(url)?;
        let address = match dialect {
            Dialect::MySql => mysql::connect::address(url)?,
            Dialect::Postgres => postgres::connect::address(url)?,
        };
        // MySQL ends the password at a `/`, and Postgres at its first `@`: what follows lands in
        // the database or the host.
        let garbled = address.host.contains('@')
            || address
                .database
                .as_deref()
                .is_some_and(|database| database.contains('@'));
        Some(Self {
            dialect,
            address: (!garbled).then_some(address),
        })
    }

    /// Returns `host:port/database`, or `host:port` when the URL names no database. Nothing when
    /// the URL's password needs percent-encoding, since part of it would show.
    #[must_use]
    pub fn location(&self) -> Option<String> {
        let address = self.address.as_ref()?;
        Some(match &address.database {
            Some(database) => format!("{}:{}/{database}", address.host, address.port),
            None => format!("{}:{}", address.host, address.port),
        })
    }

    /// Returns `host:port`, or nothing when the URL's password needs percent-encoding.
    #[must_use]
    pub fn address(&self) -> Option<String> {
        let address = self.address.as_ref()?;
        Some(format!("{}:{}", address.host, address.port))
    }

    /// Returns whether the URL names a database. A URL whose password needs percent-encoding
    /// counts as naming one, since what it names can't be told.
    #[must_use]
    pub fn names_database(&self) -> bool {
        self.address
            .as_ref()
            .is_none_or(|address| address.database.is_some())
    }

    /// Returns the SQL the database speaks.
    #[must_use]
    pub fn dialect(&self) -> Dialect {
        self.dialect
    }

    /// Returns whether the URL's user or password needs percent-encoding: an unencoded `/` or
    /// `@` in it made part of it read as the host or the database.
    #[must_use]
    pub fn needs_encoding(&self) -> bool {
        self.address.is_none()
    }

    /// Returns whether `other` names the same database on the same servers, as far as the two
    /// URLs tell: a host reads the same in any letter case and with a trailing dot, and a list of
    /// hosts in any order. Two names or addresses of one server read as two servers.
    #[must_use]
    pub fn is_same_database(&self, other: &Endpoint) -> bool {
        let (Some(first), Some(second)) = (&self.address, &other.address) else {
            return false;
        };
        let database = |address: &Address| {
            address
                .database
                .clone()
                .or_else(|| address.implied_database.clone())
        };
        self.dialect == other.dialect
            && first.servers() == second.servers()
            && database(first) == database(second)
    }
}

impl Display for Endpoint {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let scheme = match self.dialect {
            Dialect::MySql => "mysql",
            Dialect::Postgres => "postgres",
        };
        match self.location() {
            Some(location) => write!(f, "{scheme}://{location}"),
            None => write!(
                f,
                "a {scheme}:// URL that needs its user or password percent-encoded"
            ),
        }
    }
}

/// Returns the dialect of the database at `url`, the URL of `side`, or says which schemes work.
pub(crate) fn dialect_of(url: &str, side: Side) -> Result<Dialect> {
    match Dialect::from_url(url) {
        Some(dialect) => Ok(dialect),
        None => bail!("{side} URL must start with mysql:// or postgres://"),
    }
}

/// Returns whether two URLs name the same database on the same servers, like
/// [`Endpoint::is_same_database`].
#[must_use]
pub(crate) fn same_database(first: &str, second: &str) -> bool {
    match (Endpoint::parse(first), Endpoint::parse(second)) {
        (Some(first), Some(second)) => first.is_same_database(&second),
        (None, _) | (_, None) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn location(url: &str) -> String {
        Endpoint::parse(url)
            .and_then(|endpoint| endpoint.location())
            .expect("the URL parses")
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
    fn shows_no_part_of_a_password_or_user() {
        let shown = |url: &str| {
            let endpoint = Endpoint::parse(url).expect("the URL parses");
            (endpoint.to_string(), endpoint.location())
        };
        assert_eq!(
            shown("mysql://u:s3ntinel@db:3307/shop?max_allowed_packet=1024"),
            (
                "mysql://db:3307/shop".to_string(),
                Some("db:3307/shop".to_string())
            ),
            "the query string isn't shown"
        );
        assert_eq!(
            shown("postgres://u:s3ntinel@db/shop?sslmode=disable"),
            (
                "postgres://db:5432/shop".to_string(),
                Some("db:5432/shop".to_string())
            )
        );
        assert_eq!(
            shown("postgres://alice@db"),
            (
                "postgres://db:5432".to_string(),
                Some("db:5432".to_string())
            ),
            "Postgres connects to the database named after the user, which isn't shown"
        );
        assert_eq!(
            shown("mysql://u@db"),
            ("mysql://db:3306".to_string(), Some("db:3306".to_string()))
        );
        // A `/` ends the user and password early, and an `@` in Postgres's ends it at the first.
        for url in [
            "mysql://u:1234/s3ntinel@db/shop",
            "postgres://u:p@s3ntinel@db/shop",
        ] {
            let (text, location) = shown(url);
            assert!(
                !text.contains("s3ntinel") && !text.contains("1234") && !text.contains("u:"),
                "{url} shows {text}"
            );
            assert_eq!(location, None, "{url}");
        }
        assert_eq!(
            shown("mysql://u:1234/s3ntinel@db/shop").0,
            "a mysql:// URL that needs its user or password percent-encoded"
        );
        assert_eq!(
            Endpoint::parse("mysql://u:p#ss@db/shop"),
            None,
            "MySQL refuses a # in the password"
        );
    }

    #[test]
    fn refuses_urls_of_other_kinds() {
        assert_eq!(Endpoint::parse("sqlite://secret.db"), None);
        assert_eq!(Endpoint::parse("not a url"), None);
    }

    #[test]
    fn same_database_compares_host_port_and_database() {
        assert!(
            same_database(
                "mysql://reader@db:3306/shop",
                "mysql://root:secret@db:3306/shop"
            ),
            "users and passwords don't make it another database"
        );
        assert!(
            !same_database("mysql://db:3306/shop", "mysql://db:3306/shop_dev"),
            "another database on the same server is fine"
        );
        assert!(
            !same_database("mysql://db:3306/shop", "mysql://db:3307/shop"),
            "the same name on another port is another server"
        );
        assert!(
            !same_database("not a url", "not a url"),
            "URLs that don't parse fail later, with their own error"
        );
    }

    #[test]
    fn same_database_reads_a_host_without_letter_case_or_a_trailing_dot() {
        assert!(same_database(
            "mysql://DB.Internal/shop",
            "mysql://db.internal/shop"
        ));
        assert!(same_database(
            "mysql://db.internal./shop",
            "mysql://db.internal/shop"
        ));
        assert!(same_database(
            "postgres://LOCALHOST./shop",
            "postgres://localhost/shop"
        ));
        assert!(
            !same_database("mysql://db1/shop", "mysql://db2/shop"),
            "the same name on another server is another database"
        );
        assert!(
            !same_database("mysql://db/shop", "mysql://db/SHOP"),
            "only the host is read without letter case"
        );
    }

    #[test]
    fn same_database_takes_the_hosts_of_a_postgres_url_in_any_order() {
        assert!(same_database(
            "postgres://a:5433,b:5434/shop",
            "postgres://B:5434,a.:5433/shop"
        ));
        assert!(
            !same_database(
                "postgres://a:5433,b:5434/shop",
                "postgres://a:5434,b:5433/shop"
            ),
            "each host keeps its own port"
        );
        assert!(
            !same_database("postgres://a,b/shop", "postgres://a/shop"),
            "a URL that lists another server may reach it"
        );
    }

    #[test]
    fn same_database_compares_postgres_urls_too() {
        assert!(
            same_database(
                "postgres://reader@db/shop",
                "postgresql://root:secret@db:5432/shop"
            ),
            "5432 is Postgres's default port, and both schemes mean Postgres"
        );
        assert!(
            same_database("postgres://shop@db", "postgres://db/shop"),
            "without a database in the URL, Postgres uses the user's name"
        );
        assert!(!same_database(
            "postgres://db/shop",
            "postgres://db/shop_dev"
        ));
        assert!(
            !same_database("postgres://db:3306/shop", "mysql://db:3306/shop"),
            "a MySQL database and a Postgres one are never the same"
        );
    }
}
