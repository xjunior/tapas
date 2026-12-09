//! Reading a MySQL URL, and opening connections to the server it names.

use std::io;

use anyhow::{Context, Result};
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Opts, OptsBuilder, PoolConstraints};
use tokio::time;

use super::Pool;
use super::errors::SOURCE_NET_WRITE_TIMEOUT;

use crate::db::endpoint::Address;
use crate::db::timeouts::{CONNECT_TIMEOUT, KEEPALIVE_IDLE};
use crate::db::{Endpoint, Side};
use crate::report::{At, AtExt, ParsingUrl, Purpose, Step};

/// Parses a `mysql://` URL, and probes idle connections after [`KEEPALIVE_IDLE`] unless it sets
/// its own `tcp_keepalive`.
fn options(url: &str) -> Result<Opts> {
    let options = Opts::from_url(url)?;
    if options.tcp_keepalive().is_some() {
        return Ok(options);
    }
    Ok(OptsBuilder::from_opts(options)
        .tcp_keepalive(Some(KEEPALIVE_IDLE))
        .into())
}

/// Reads where the server at `url` is, or nothing when the URL doesn't parse.
pub(in crate::db) fn address(url: &str) -> Option<Address> {
    let options = options(url).ok()?;
    Some(Address {
        host: options.ip_or_hostname().to_string(),
        port: options.tcp_port(),
        fallbacks: Vec::new(),
        database: options.db_name().map(str::to_string),
        implied_database: None,
    })
}

/// Prepares connections to the database at `url`, at most `connections` at once, each only
/// allowed to read. Nothing connects until the first query.
pub(crate) fn read_only_pool(url: &str, connections: usize) -> Result<Pool> {
    let size = connections.max(1);
    Ok(Pool::new(read_only_options(url, size)?, size))
}

/// The options of the connections `read_only_pool` prepares.
fn read_only_options(url: &str, connections: usize) -> Result<Opts> {
    let connection_options = options(url)?;
    let constraints = PoolConstraints::new(1, connections).context("pool size")?;
    // Start from the URL's pool options, so the ones it sets stay; only the size is tapas's.
    let pool_options = connection_options
        .pool_opts()
        .clone()
        .with_constraints(constraints);
    let connection_options = OptsBuilder::from_opts(connection_options)
        .pool_opts(pool_options)
        .setup(vec![
            // tapas only reads; make sure of it.
            "SET SESSION TRANSACTION READ ONLY".to_string(),
            // A slow target stops tapas reading; the server mustn't drop the stream for it.
            // It keeps a higher value the server has. MySQL takes GREATEST's result only as a cast.
            format!(
                "SET SESSION net_write_timeout = \
                 CAST(GREATEST(@@SESSION.net_write_timeout, {}) AS UNSIGNED)",
                SOURCE_NET_WRITE_TIMEOUT.as_secs()
            ),
        ]);
    Ok(Opts::from(connection_options))
}

/// Waits for `connecting` at most [`CONNECT_TIMEOUT`], which the driver has no option for, and
/// fails with an I/O time-out past it, like a connection the system gave up on.
pub(in crate::db) async fn within_timeout<T>(
    connecting: impl Future<Output = mysql_async::Result<T>>,
) -> Result<T> {
    match time::timeout(CONNECT_TIMEOUT, connecting).await {
        Ok(connected) => Ok(connected?),
        Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "connection timed out").into()),
    }
}

/// Opens one connection to the database at `url`, on `side` at `endpoint`, for `purpose`, and
/// sets it to send and take text as utf8mb4.
pub(crate) async fn connect(
    url: &str,
    side: Side,
    endpoint: &Endpoint,
    purpose: Purpose,
) -> Result<Conn> {
    let at = |step| At {
        side,
        endpoint: endpoint.clone(),
        step,
    };
    let options = options(url).context(ParsingUrl(side))?;
    let mut connection = within_timeout(Conn::new(options))
        .await
        .at(|| at(Step::Connecting(purpose)))?;
    connection
        .query_drop("SET NAMES utf8mb4")
        .await
        .at(|| at(Step::SettingUp))?;
    Ok(connection)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn probes_an_idle_connection_every_minute_unless_the_url_says_otherwise() {
        let keepalive = |url| options(url).expect("the URL parses").tcp_keepalive();

        assert_eq!(keepalive("mysql://reader@db1/shop"), Some(KEEPALIVE_IDLE));
        assert_eq!(
            keepalive("mysql://reader@db1/shop?tcp_keepalive=10000"),
            Some(Duration::from_secs(10)),
            "the URL's own keepalive stays"
        );
    }

    #[test]
    fn the_pool_keeps_the_options_the_url_sets() {
        let options = read_only_options(
            "mysql://reader@db1/shop?inactive_connection_ttl=7&pool_max=50",
            4,
        )
        .expect("the URL parses");

        let pool = options.pool_opts();
        assert_eq!(
            pool.inactive_connection_ttl(),
            Duration::from_secs(7),
            "the URL's option stays"
        );
        assert_eq!(
            pool.constraints().max(),
            4,
            "--connections bounds the pool, whatever the URL says"
        );
    }
}
