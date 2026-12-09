//! How long tapas waits on a database's connection, the same on every database.

use std::time::Duration;

/// How long connecting may take before tapas gives up: long enough for a slow server or a far
/// region, short enough that a host behind a firewall that drops packets fails the run instead
/// of hanging it.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a connection sits idle before TCP keepalives probe it. Under the idle timeouts of
/// NAT gateways, load balancers and firewalls, the shortest common one being Azure's 4 minutes,
/// so they don't drop a connection that waits on the other side; one empty packet a minute costs
/// nothing.
pub(crate) const KEEPALIVE_IDLE: Duration = Duration::from_secs(60);
