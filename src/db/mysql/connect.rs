//! Reading a MySQL URL, and opening connections to the server it names.

use anyhow::{Context, Result};
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Opts, OptsBuilder, PoolConstraints};

use crate::db::endpoint::Address;
use crate::db::{Endpoint, Side};
use crate::report::{At, AtExt, ParsingUrl, Purpose, Step};

/// Parses a `mysql://` URL.
fn options(url: &str) -> Result<Opts> {
    Ok(Opts::from_url(url)?)
}

/// Reads where the server at `url` is, or nothing when the URL doesn't parse.
pub(in crate::db) fn address(url: &str) -> Option<Address> {
    let options = options(url).ok()?;
    Some(Address {
        host: options.ip_or_hostname().to_string(),
        port: options.tcp_port(),
        database: options.db_name().map(str::to_string),
        implied_database: None,
    })
}

/// Prepares connections to the database at `url`, at most `connections` at once, each only
/// allowed to read. Nothing connects until the first query.
pub(crate) fn read_only_pool(url: &str, connections: usize) -> Result<mysql_async::Pool> {
    Ok(mysql_async::Pool::new(read_only_options(url, connections)?))
}

/// The options of the connections `read_only_pool` prepares.
fn read_only_options(url: &str, connections: usize) -> Result<Opts> {
    let connection_options = options(url)?;
    let constraints = PoolConstraints::new(1, connections.max(1)).context("pool size")?;
    // Start from the URL's pool options, so the ones it sets stay; only the size is tapas's.
    let pool_options = connection_options
        .pool_opts()
        .clone()
        .with_constraints(constraints);
    let connection_options = OptsBuilder::from_opts(connection_options)
        .pool_opts(pool_options)
        // tapas only reads; make sure of it.
        .setup(vec!["SET SESSION TRANSACTION READ ONLY"]);
    Ok(Opts::from(connection_options))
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
    let mut connection = Conn::new(options)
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
