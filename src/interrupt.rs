//! Ctrl+C handling: counts the interrupts a run gets, and lets tasks wait for them.

use std::fmt;
use std::sync::Arc;

use tokio::signal;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::report::Kept;

/// Listens for Ctrl+C while it lives. Once it's dropped, Ctrl+C does nothing: tokio keeps its
/// signal handler for the life of the process, so the signal no longer stops it.
#[must_use = "Ctrl+C is only caught while this is alive"]
pub struct CtrlC {
    interrupt: Interrupt,
    presses: Arc<watch::Sender<u8>>,
    listener: JoinHandle<()>,
}

impl CtrlC {
    /// Starts listening. Only the first two Ctrl+Cs count.
    pub fn listen() -> Self {
        let (sender, receiver) = watch::channel(0u8);
        let presses = Arc::new(sender);
        let listener = tokio::spawn({
            let presses = Presses(Arc::clone(&presses));
            async move {
                for _ in 1..=2 {
                    if signal::ctrl_c().await.is_err() {
                        return;
                    }
                    presses.press();
                }
            }
        });
        Self {
            interrupt: Interrupt { receiver },
            presses,
            listener,
        }
    }

    /// Returns a handle that counts as pressing Ctrl+C, for a display that reads the keyboard
    /// itself and so never gets the signal.
    pub fn presses(&self) -> Presses {
        Presses(Arc::clone(&self.presses))
    }

    /// Returns a handle for a task to wait for Ctrl+C with.
    pub fn interrupt(&self) -> Interrupt {
        self.interrupt.clone()
    }
}

impl Drop for CtrlC {
    fn drop(&mut self) {
        self.listener.abort();
    }
}

/// Counts a Ctrl+C that didn't come as a signal.
#[derive(Debug, Clone)]
pub struct Presses(Arc<watch::Sender<u8>>);

impl Presses {
    /// Counts one Ctrl+C. Only the first two count.
    pub fn press(&self) {
        self.0.send_modify(|count| *count = (*count + 1).min(2));
    }
}

/// The error of a run Ctrl+C stopped.
#[must_use]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Interrupted {
    /// What the output kept, once it said.
    pub kept: Option<Kept>,
}

impl fmt::Display for Interrupted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kept {
            Some(kept) => write!(f, "interrupted by Ctrl+C; {kept}"),
            None => f.write_str("interrupted"),
        }
    }
}

impl std::error::Error for Interrupted {}

/// Waits for Ctrl+C. The first one asks a run to roll back and stop; a second one gives up
/// waiting for that.
#[derive(Debug, Clone)]
pub struct Interrupt {
    receiver: watch::Receiver<u8>,
}

impl Interrupt {
    /// Returns when Ctrl+C was pressed once, or right away if it already was. Pending forever if
    /// nothing listens for Ctrl+C any more.
    pub async fn first(&mut self) {
        self.wait(1).await;
    }

    /// Returns when Ctrl+C was pressed twice, like `first`.
    pub async fn second(&mut self) {
        self.wait(2).await;
    }

    async fn wait(&mut self, presses: u8) {
        if self
            .receiver
            .wait_for(|count| *count >= presses)
            .await
            .is_err()
        {
            std::future::pending::<()>().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn pressing_ctrl_c_by_hand_counts_like_the_signal() {
        let ctrl_c = CtrlC::listen();
        let mut interrupt = ctrl_c.interrupt();
        let presses = ctrl_c.presses();
        let soon = Duration::from_millis(200);

        assert!(
            time::timeout(Duration::from_millis(20), interrupt.first())
                .await
                .is_err(),
            "nothing is pressed yet"
        );
        presses.press();
        assert!(
            time::timeout(soon, interrupt.first()).await.is_ok(),
            "one press is the first interrupt"
        );
        assert!(
            time::timeout(Duration::from_millis(20), interrupt.second())
                .await
                .is_err(),
            "but not the second"
        );
        presses.press();
        presses.press();
        assert!(
            time::timeout(soon, interrupt.second()).await.is_ok(),
            "a second press is the second interrupt, and more change nothing"
        );
    }
}
