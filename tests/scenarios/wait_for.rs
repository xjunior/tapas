//! Waiting for the server to reach a state another session is driving it to.

use std::time::Duration;

use anyhow::{Result, bail};

use super::Database;

/// Polls `query` until it returns a number that `done` accepts, and returns it. Fails after ten
/// seconds.
pub async fn wait_for<D: Database>(
    connection: &mut D,
    query: &str,
    done: impl Fn(u64) -> bool,
) -> Result<u64> {
    for _ in 0..200 {
        let value: u64 = connection.scalar(query).await?.parse()?;
        if done(value) {
            return Ok(value);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    bail!("`{query}` never gave the number the test waits for")
}
