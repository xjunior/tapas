//! How tapas writes a length of time, wherever one shows: the heartbeat, the screen and the
//! hints.

use std::time::Duration;

/// Writes `duration` as `45s`, `5m07s` or `1h02m`.
#[must_use]
pub(crate) fn format(duration: Duration) -> String {
    let seconds = duration.as_secs();
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3_600 => format!("{}m{:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h{:02}m", seconds / 3_600, seconds % 3_600 / 60),
    }
}
