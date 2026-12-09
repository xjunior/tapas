//! Reading a Postgres URL, and connecting to the server it names: over TLS when the server offers
//! it, keeping the reason the server gives for closing.

use std::ops::Deref;
use std::str::FromStr;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::sync::oneshot;
use tokio::time;
use tokio_postgres::config::Host;
use tokio_postgres::{Client, Config};
use tokio_postgres_rustls::MakeRustlsConnect;

use super::Pool;
use crate::db::endpoint::{Address, Server};
use crate::db::timeouts::{CONNECT_TIMEOUT, KEEPALIVE_IDLE};
use crate::db::{Endpoint, Side};
use crate::lock::lock;
use crate::report::{At, AtExt, ParsingUrl, Purpose, Step};

/// Session settings for every Postgres source connection: it only reads, and writes values as
/// text that reads back exactly the same: ISO dates, floats with every digit, and backslashes as
/// plain characters.
const SOURCE_SETTINGS: &str = "-c default_transaction_read_only=on \
                               -c standard_conforming_strings=on \
                               -c DateStyle=ISO -c IntervalStyle=postgres \
                               -c extra_float_digits=1";

/// Parses a `postgres://` URL. Unless it sets its own `connect_timeout` and `keepalives_idle`,
/// gives up connecting after [`CONNECT_TIMEOUT`] and probes idle connections after
/// [`KEEPALIVE_IDLE`].
fn config(url: &str) -> Result<Config> {
    let mut config = Config::from_str(url)?;
    if config.get_connect_timeout().is_none() {
        config.connect_timeout(CONNECT_TIMEOUT);
    }
    // The driver doesn't say whether the URL set it, only whether it differs from its default.
    if config.get_keepalives_idle() == Config::new().get_keepalives_idle() {
        config.keepalives_idle(KEEPALIVE_IDLE);
    }
    Ok(config)
}

/// Reads where the server at `url` is, or nothing when the URL doesn't parse.
pub(in crate::db) fn address(url: &str) -> Option<Address> {
    let config = config(url).ok()?;
    // One port for every host, or one for each.
    let ports = config.get_ports();
    let port = |index: usize| {
        let port = ports.get(index).or(ports.first());
        port.copied().unwrap_or(5432)
    };
    let hosts = config.get_hosts().iter().enumerate();
    let mut servers = hosts.map(|(index, host)| Server {
        host: match host {
            Host::Tcp(name) => name.clone(),
            #[cfg(unix)]
            Host::Unix(path) => path.display().to_string(),
        },
        port: port(index),
    });
    let first = servers.next().unwrap_or_else(|| Server {
        host: "localhost".to_string(),
        port: port(0),
    });
    Some(Address {
        host: first.host,
        port: first.port,
        fallbacks: servers.collect(),
        database: config.get_dbname().map(str::to_string),
        implied_database: config.get_user().map(str::to_string),
    })
}

/// Prepares connections to the database at `url`, at most `connections` at once, each only
/// allowed to read. Nothing connects until the first query.
pub(crate) fn read_only_pool(url: &str, connections: usize) -> Result<Pool> {
    let mut config = config(url)?;
    let settings = match config.get_options() {
        Some(own) => format!("{own} {SOURCE_SETTINGS}"),
        None => SOURCE_SETTINGS.to_string(),
    };
    config.options(settings);
    Ok(Pool::new(config, connections))
}

/// How long a failed query waits for the reason the server gave for ending the connection. The
/// connection closes its channels before it hands the reason over, so the two race.
const REASON_WAIT: Duration = Duration::from_millis(200);

/// The setting that ends a session left idle in a transaction, which a session tapas writes
/// with is while it waits for the source's rows.
const IDLE_IN_TRANSACTION: &str = "idle_in_transaction_session_timeout";

/// Opens one connection to the database at `url`, on `side` at `endpoint`, for `purpose`, like
/// [`open`]. Unless the URL's `options` set it, turns off the idle in transaction timeout.
pub(crate) async fn connect(
    url: &str,
    side: Side,
    endpoint: &Endpoint,
    purpose: Purpose,
) -> Result<Connected> {
    let at = |step| At {
        side,
        endpoint: endpoint.clone(),
        step,
    };
    let config = config(url).context(ParsingUrl(side))?;
    let connected = open(&config).await.at(|| at(Step::Connecting(purpose)))?;
    let url_sets_it = config
        .get_options()
        .is_some_and(|options| options.contains(IDLE_IN_TRANSACTION));
    if !url_sets_it {
        connected
            .batch_execute(&format!("SET {IDLE_IN_TRANSACTION} = 0"))
            .await
            .at(|| at(Step::SettingUp))?;
    }
    Ok(connected)
}

/// Connects with `config`, over TLS if the server offers it, unless its `sslmode` says
/// otherwise. The connection closes once the client is dropped.
pub async fn open(config: &Config) -> Result<Connected> {
    let (client, connection) = config
        .connect(MakeRustlsConnect::with_webpki_roots())
        .await?;
    let (sender, ended) = oneshot::channel();
    // A query on a connection that ended fails with only "connection closed"; the connection
    // itself has the server's reason, such as an idle timeout or a terminated backend.
    tokio::spawn(async move {
        if let Err(error) = connection.await {
            let _ = sender.send(error);
        }
    });
    Ok(Connected {
        client,
        ended: Mutex::new(Some(ended)),
    })
}

/// A client, and the reason its connection ended once it has.
pub struct Connected {
    client: Client,
    ended: Mutex<Option<oneshot::Receiver<tokio_postgres::Error>>>,
}

impl Connected {
    /// Returns the reason the server gave for ending the connection, if `error` says the
    /// connection closed and the server gave one; otherwise `error`.
    pub async fn why_closed(&self, error: tokio_postgres::Error) -> tokio_postgres::Error {
        if !error.is_closed() {
            return error;
        }
        let ended = lock(&self.ended).take();
        let Some(ended) = ended else {
            return error;
        };
        match time::timeout(REASON_WAIT, ended).await {
            Ok(Ok(reason)) => reason,
            Ok(Err(_)) | Err(_) => error,
        }
    }
}

impl Deref for Connected {
    type Target = Client;

    fn deref(&self) -> &Client {
        &self.client
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probes_an_idle_connection_every_minute_unless_the_url_says_otherwise() {
        let keepalive = |url| config(url).expect("the URL parses").get_keepalives_idle();

        assert_eq!(keepalive("postgres://reader@db1/shop"), KEEPALIVE_IDLE);
        assert_eq!(
            keepalive("postgres://reader@db1/shop?keepalives_idle=10"),
            Duration::from_secs(10),
            "the URL's own keepalive stays"
        );
    }

    #[test]
    fn gives_up_connecting_after_the_timeout_unless_the_url_sets_one() {
        let timeout = |url| {
            config(url)
                .expect("the URL parses")
                .get_connect_timeout()
                .copied()
        };

        assert_eq!(timeout("postgres://reader@db1/shop"), Some(CONNECT_TIMEOUT));
        assert_eq!(
            timeout("postgres://reader@db1/shop?connect_timeout=5"),
            Some(Duration::from_secs(5)),
            "the URL's own timeout stays"
        );
    }
}
