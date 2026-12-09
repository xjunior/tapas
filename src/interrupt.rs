//! Ctrl+C handling: counts the interrupts a command gets, and lets tasks wait for them.

use std::fmt;
use std::io;
use std::sync::Arc;

#[cfg(unix)]
use tokio::signal::unix::{self, SignalKind};
#[cfg(windows)]
use tokio::signal::windows;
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
    /// Starts listening: a Ctrl+C counts from the moment this returns. Only the first two count.
    ///
    /// # Panics
    ///
    /// Panics outside a Tokio runtime.
    pub fn listen() -> Self {
        let (sender, receiver) = watch::channel(0u8);
        let presses = Arc::new(sender);
        // Registered here, not in the task, which may first run after the caller went on: a
        // signal that came before the registration would end the process or be dropped.
        let signals = signals();
        let listener = tokio::spawn({
            let presses = Presses(Arc::clone(&presses));
            async move {
                let Ok(mut signals) = signals else {
                    return;
                };
                for _ in 1..=2 {
                    if signals.recv().await.is_none() {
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

/// Registers for the Ctrl+C signal. Unlike `tokio::signal::ctrl_c`, which registers when it's
/// first polled, the returned listener gets every signal sent after this returns.
#[cfg(unix)]
fn signals() -> io::Result<unix::Signal> {
    unix::signal(SignalKind::interrupt())
}

/// Registers for the Ctrl+C signal, like the Unix `signals`.
#[cfg(windows)]
fn signals() -> io::Result<windows::CtrlC> {
    windows::ctrl_c()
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

/// The error of a run or a sanitize Ctrl+C stopped.
#[must_use]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Interrupted {
    /// What the output, or the sanitized database, kept, once it said.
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

/// What leads the error when a second Ctrl+C stopped tapas from waiting for the rollback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoppedWaiting;

impl fmt::Display for StoppedWaiting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "interrupted again, so the target rolls back once it notices the closed connection",
        )
    }
}

/// The error of a run or a sanitize that a second Ctrl+C stopped from waiting for the rollback,
/// with what it `kept` when it can tell. It says [`StoppedWaiting`] first, and is `Interrupted`
/// underneath, as after one Ctrl+C.
pub fn stopped_waiting(kept: Option<Kept>) -> anyhow::Error {
    anyhow::Error::new(Interrupted { kept }).context(StoppedWaiting)
}

/// Waits for Ctrl+C. The first one asks a run or a sanitize to roll back and stop; a second one
/// gives up waiting for that.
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

    /// Whether Ctrl+C was pressed, for code that is between two steps and has nothing to wait
    /// for.
    #[must_use]
    pub fn pressed(&self) -> bool {
        *self.receiver.borrow() >= 1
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
    #[cfg(unix)]
    use std::env;
    #[cfg(unix)]
    use std::process::{self, Command};
    use std::time::Duration;

    #[cfg(unix)]
    use tokio::runtime::{Builder, Runtime};
    #[cfg(unix)]
    use tokio::signal::unix::{self, SignalKind};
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
        assert!(!interrupt.pressed(), "nothing is pressed yet");
        presses.press();
        assert!(interrupt.pressed(), "one press counts at once");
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

    /// Set in the process that `in_a_process_of_its_own` starts.
    #[cfg(unix)]
    const OWN_PROCESS: &str = "TAPAS_TEST_OWN_PROCESS";

    /// Runs the test named `name` of this module again, alone in a new process, and checks that
    /// it passes there. Returns whether this is that process, which is where the test does its
    /// work.
    ///
    /// A test that sends itself a real Ctrl+C needs it: `cargo test` runs a file's tests as
    /// threads of one process, where the signal would reach every test that listens for it and,
    /// if nothing caught it, end them all.
    #[cfg(unix)]
    fn in_a_process_of_its_own(name: &str) -> bool {
        if env::var_os(OWN_PROCESS).is_some() {
            return true;
        }
        let (_crate, module) = module_path!()
            .split_once("::")
            .expect("the tests are in a module of the crate");
        let output = Command::new(env::current_exe().expect("the test binary has a path"))
            .args(["--exact", &format!("{module}::{name}"), "--nocapture"])
            .env(OWN_PROCESS, "1")
            .output()
            .expect("the test binary runs");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{name} failed in its own process ({}):\n{stdout}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        false
    }

    /// A runtime whose tasks only run inside `block_on`, so a test decides when they do.
    #[cfg(unix)]
    fn runtime() -> Runtime {
        Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the Tokio runtime should start")
    }

    #[cfg(unix)]
    #[test]
    fn a_ctrl_c_counts_as_soon_as_listen_returns() {
        if !in_a_process_of_its_own("a_ctrl_c_counts_as_soon_as_listen_returns") {
            return;
        }
        let watching = runtime();
        // Created first: it installs tokio's handler, so the signal can't end this process, and
        // it tells when tokio has handed the signal to whatever listened by then.
        let mut handed_over = watching
            .block_on(async { unix::signal(SignalKind::interrupt()) })
            .expect("tokio listens for SIGINT");
        let listening = runtime();
        // `block_on` returns without running the task `listen` spawned.
        let ctrl_c = listening.block_on(async { CtrlC::listen() });
        let mut interrupt = ctrl_c.interrupt();

        let signalled = Command::new("kill")
            .args(["-INT", &process::id().to_string()])
            .status()
            .expect("kill runs");
        assert!(signalled.success(), "kill sends the signal");
        watching.block_on(handed_over.recv());

        let caught = listening
            .block_on(async { time::timeout(Duration::from_secs(5), interrupt.first()).await });
        assert!(
            caught.is_ok(),
            "a Ctrl+C sent after `listen` returned, and before its task first ran, was lost"
        );
    }
}
