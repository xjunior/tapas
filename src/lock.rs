//! Locks a mutex that no thread panics while holding.

use std::sync::{Mutex, MutexGuard};

/// Locks `mutex`. No thread panics while it holds a lock, so a poisoned mutex is a bug.
///
/// # Panics
///
/// Panics if a thread panicked while it held `mutex`. The panic names the caller's line, which
/// says which mutex it was.
#[track_caller]
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .expect("no thread panics while it holds a lock")
}
