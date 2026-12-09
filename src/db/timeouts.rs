//! How long tapas waits on a database's connection, the same on every database.

use std::time::Duration;

/// How long connecting may take before tapas gives up: long enough for a slow server or a far
/// region, short enough that a host behind a firewall that drops packets fails the run instead
/// of hanging it.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
