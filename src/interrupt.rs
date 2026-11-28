//! Ctrl+C handling: counts the interrupts a run gets, and lets tasks wait for them.

use tokio::signal;
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// Listens for Ctrl+C while it lives. Once it's dropped, Ctrl+C stops the process again.
#[must_use = "Ctrl+C is only caught while this is alive"]
pub struct CtrlC {
    interrupt: Interrupt,
    listener: JoinHandle<()>,
}

impl CtrlC {
    /// Starts listening. Only the first two Ctrl+Cs count.
    pub fn listen() -> Self {
        let (sender, receiver) = watch::channel(0u8);
        let listener = tokio::spawn(async move {
            for count in 1..=2 {
                if signal::ctrl_c().await.is_err() {
                    return;
                }
                sender.send_replace(count);
            }
        });
        Self {
            interrupt: Interrupt { receiver },
            listener,
        }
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
