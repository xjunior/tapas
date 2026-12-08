//! Connections to Postgres: TLS when the server offers it, and a pool of reused connections.

use std::ops::Deref;
use std::str::FromStr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::Result;
use tokio::sync::{Semaphore, SemaphorePermit, oneshot};
use tokio::time;
use tokio_postgres::{Client, Config};
use tokio_postgres_rustls::MakeRustlsConnect;

/// Parses a `postgres://` URL.
pub fn config(url: &str) -> Result<Config> {
    Ok(Config::from_str(url)?)
}

/// How long a failed query waits for the reason the server gave for ending the connection. The
/// connection closes its channels before it hands the reason over, so the two race.
const REASON_WAIT: Duration = Duration::from_millis(200);

/// Connects with `config`, over TLS if the server offers it, unless its `sslmode` says
/// otherwise. The connection closes once the client is dropped.
pub async fn connect(config: &Config) -> Result<Connected> {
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
        let ended = self
            .ended
            .lock()
            .expect("no thread panics while it holds the receiver")
            .take();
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

/// Connections to one database, opened as they're needed, at most a set number at once, and
/// reused. Clones share the connections.
#[derive(Clone)]
pub struct Pool {
    inner: Arc<Inner>,
}

struct Inner {
    config: Config,
    idle: Mutex<Vec<Connected>>,
    permits: Semaphore,
}

impl Pool {
    /// Prepares at most `size` connections with `config`. Nothing connects until `get`.
    #[must_use]
    pub fn new(config: Config, size: usize) -> Self {
        Self {
            inner: Arc::new(Inner {
                config,
                idle: Mutex::new(Vec::new()),
                permits: Semaphore::new(size.max(1)),
            }),
        }
    }

    /// Returns an idle connection, or a new one once fewer than the limit are in use.
    pub async fn get(&self) -> Result<Connection<'_>> {
        let permit = self
            .inner
            .permits
            .acquire()
            .await
            .expect("the pool never closes its semaphore");
        let idle = lock(&self.inner.idle).pop();
        let client = match idle {
            Some(client) if !client.is_closed() => client,
            Some(_) | None => connect(&self.inner.config).await?,
        };
        Ok(Connection {
            pool: self,
            client: Some(client),
            _permit: permit,
        })
    }

    /// Closes the idle connections.
    pub fn close(&self) {
        lock(&self.inner.idle).clear();
    }
}

fn lock(idle: &Mutex<Vec<Connected>>) -> MutexGuard<'_, Vec<Connected>> {
    idle.lock()
        .expect("no thread panics while it holds the idle connections")
}

/// A connection from a `Pool`, which goes back to it when dropped.
pub struct Connection<'pool> {
    pool: &'pool Pool,
    // Only `None` while dropped.
    client: Option<Connected>,
    _permit: SemaphorePermit<'pool>,
}

impl Deref for Connection<'_> {
    type Target = Connected;

    fn deref(&self) -> &Connected {
        self.client
            .as_ref()
            .expect("a connection has its client until it's dropped")
    }
}

impl Drop for Connection<'_> {
    fn drop(&mut self) {
        if let Some(client) = self.client.take()
            && !client.is_closed()
        {
            lock(&self.pool.inner.idle).push(client);
        }
    }
}
