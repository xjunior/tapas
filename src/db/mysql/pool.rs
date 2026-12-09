//! A pool of reused MySQL connections that gives up connecting after a timeout.

use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use anyhow::Result;
use mysql_async::{Conn, Opts};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::connect::within_timeout;

/// Connections to one database, opened as they're needed, at most a set number at once, and
/// reused. Clones share the connections.
///
/// The driver's pool has no connect timeout, and a timeout around it would also count the time a
/// caller waits for a free connection. So callers wait here for a free one first, and the
/// driver's pool, never full, only ever reuses or connects.
#[derive(Clone)]
pub struct Pool {
    pool: mysql_async::Pool,
    free: Arc<Semaphore>,
}

impl Pool {
    /// Prepares at most `size` connections with `options`, whose pool allows as many. Nothing
    /// connects until `get`.
    #[must_use]
    pub fn new(options: Opts, size: usize) -> Self {
        Self {
            pool: mysql_async::Pool::new(options),
            free: Arc::new(Semaphore::new(size)),
        }
    }

    /// Returns an idle connection, or a new one once fewer than the limit are in use.
    pub async fn get(&self) -> Result<Connection> {
        let permit = Arc::clone(&self.free)
            .acquire_owned()
            .await
            .expect("the pool never closes its semaphore");
        let connection = within_timeout(self.pool.get_conn()).await?;
        Ok(Connection {
            connection,
            _permit: permit,
        })
    }

    /// Closes every connection.
    pub async fn disconnect(self) -> Result<()> {
        Ok(self.pool.disconnect().await?)
    }
}

/// A connection from a `Pool`, which goes back to it when dropped.
pub struct Connection {
    // Dropped before the permit, so the driver's pool has it back before another caller may ask.
    connection: Conn,
    _permit: OwnedSemaphorePermit,
}

impl Deref for Connection {
    type Target = Conn;

    fn deref(&self) -> &Conn {
        &self.connection
    }
}

impl DerefMut for Connection {
    fn deref_mut(&mut self) -> &mut Conn {
        &mut self.connection
    }
}
