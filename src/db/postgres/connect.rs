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
use crate::db::endpoint::Address;
use crate::db::timeouts::CONNECT_TIMEOUT;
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

/// Parses a `postgres://` URL, and gives up connecting after [`CONNECT_TIMEOUT`] unless it sets
/// its own `connect_timeout`.
fn config(url: &str) -> Result<Config> {
    let mut config = Config::from_str(url)?;
    if config.get_connect_timeout().is_none() {
        config.connect_timeout(CONNECT_TIMEOUT);
    }
    Ok(config)
}

/// Reads where the server at `url` is, or nothing when the URL doesn't parse.
pub(in crate::db) fn address(url: &str) -> Option<Address> {
    let config = config(url).ok()?;
    let host = match config.get_hosts().first() {
        Some(Host::Tcp(name)) => name.clone(),
        #[cfg(unix)]
        Some(Host::Unix(path)) => path.display().to_string(),
        None => "localhost".to_string(),
    };
    Some(Address {
        host,
        port: config.get_ports().first().copied().unwrap_or(5432),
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

/// Opens one connection to the database at `url`, on `side` at `endpoint`, for `purpose`, like
/// [`open`].
pub(crate) async fn connect(
    url: &str,
    side: Side,
    endpoint: &Endpoint,
    purpose: Purpose,
) -> Result<Connected> {
    let config = config(url).context(ParsingUrl(side))?;
    open(&config).await.at(|| At {
        side,
        endpoint: endpoint.clone(),
        step: Step::Connecting(purpose),
    })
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
