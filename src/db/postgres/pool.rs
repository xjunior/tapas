//! A pool of reused Postgres connections.

use std::ops::Deref;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio_postgres::Config;

use super::connect::{Connected, connect};
use crate::lock::lock;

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
