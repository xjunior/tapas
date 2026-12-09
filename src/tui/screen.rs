//! Owns the terminal and the thread that draws on it.
//!
//! The thread is an OS thread, not a task, and reads the run only through the progress board's
//! atomics. It takes no lock the extraction uses and sends nothing to it except Ctrl+C, so the
//! display can't slow the run down. When the run succeeds the screen stays up, frozen at its end,
//! until the user closes it.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyEventKind};

use super::app::{App, Reaction};
use super::model::Model;
use super::view::{self, Report};
use crate::interrupt::Presses;
use crate::plan::Plan;
use crate::progress::board::Board;

/// How often the screen is redrawn when no key is pressed.
const REDRAW: Duration = Duration::from_millis(100);

/// How long to wait for a key before checking whether to stop. It bounds how long [`Tui::stop`]
/// takes, which is time the run spends waiting for the screen, so it is short. The thread is
/// idle in between, and drawing still happens once per [`REDRAW`].
const POLL: Duration = Duration::from_millis(2);

/// A display of a run's progress. It takes over the terminal until it is stopped.
#[must_use = "the terminal stays taken over until the display is stopped"]
pub struct Tui {
    stop: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

impl Tui {
    /// Starts showing `board`, the progress of the samplers of `plan`, on the terminal. Ctrl+C
    /// goes to `presses`, since the terminal no longer turns it into a signal.
    ///
    /// The terminal is taken over before the thread starts, so a screen that can't start fails
    /// here, before the run writes anything, rather than leaving the run with no screen and no
    /// log.
    ///
    /// # Errors
    ///
    /// Fails, with the terminal given back, if the terminal can't be taken over or the thread
    /// can't start.
    pub fn try_start(
        plan: &Plan,
        board: Arc<Board>,
        title: String,
        presses: Presses,
    ) -> Result<Self> {
        let mut terminal = ratatui::try_init()
            // A failure halfway, such as entering the alternate screen after raw mode, mustn't
            // leave the terminal raw.
            .inspect_err(|_| ratatui::restore())
            .context("the progress screen can't start; leave --tui out to run without it")?;
        let model = Model::from_plan(plan);
        let stop = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let thread = thread::Builder::new()
            .name("tapas-tui".to_string())
            .spawn({
                let stop = Arc::clone(&stop);
                let finished = Arc::clone(&finished);
                move || {
                    show(
                        &mut terminal,
                        &model,
                        &board,
                        &title,
                        &presses,
                        &stop,
                        &finished,
                    );
                    ratatui::restore();
                }
            })
            .inspect_err(|_| ratatui::restore())
            .context("starting the display thread")?;
        Ok(Self {
            stop,
            finished,
            thread,
        })
    }

    /// Marks the run as done, then keeps the screen up until the user closes it with a double
    /// Esc or Ctrl+C. Returns once the screen is restored. It blocks, so call it where blocking
    /// is fine.
    pub fn hold(self) {
        self.finished.store(true, Ordering::Relaxed);
        let _ = self.thread.join();
    }

    /// Gives the terminal back at once, as when the run failed. Returns once the screen is
    /// restored, so what is printed next lands on the ordinary screen.
    pub fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        // A panic in the thread was already reported, and the terminal restored, by the hook
        // `ratatui` installs.
        let _ = self.thread.join();
    }
}

/// Draws until told to stop, the user closes a finished screen, or the terminal fails, and turns
/// Ctrl+C into a press while the run goes.
fn show(
    terminal: &mut DefaultTerminal,
    model: &Model,
    board: &Board,
    title: &str,
    presses: &Presses,
    stop: &AtomicBool,
    finished: &AtomicBool,
) {
    let mut app = App::default();
    let started = Instant::now();
    // The clock stops when the run does.
    let mut ended: Option<Duration> = None;
    let mut drawn: Option<Instant> = None;
    let mut redraw = true;
    while !stop.load(Ordering::Relaxed) {
        if redraw || drawn.is_none_or(|at| at.elapsed() >= REDRAW) {
            let is_finished = finished.load(Ordering::Relaxed);
            if is_finished && ended.is_none() {
                ended = Some(started.elapsed());
            }
            let progress = board.snapshot();
            let activity = board.activity().snapshot(Instant::now());
            let report = Report {
                title,
                model,
                progress: &progress,
                activity: &activity,
                elapsed: ended.unwrap_or_else(|| started.elapsed()),
                finished: is_finished,
            };
            if terminal
                .draw(|frame| view::draw(frame, &mut app, &report))
                .is_err()
            {
                return;
            }
            drawn = Some(Instant::now());
        }
        match handle_keys(
            &mut app,
            model,
            board,
            presses,
            finished.load(Ordering::Relaxed),
        ) {
            Ok(Keys { close: true, .. }) => return,
            Ok(Keys { pressed, .. }) => redraw = pressed,
            // Without a keyboard there's no way to press Ctrl+C. Giving the terminal back makes
            // the signal work again.
            Err(_) => return,
        }
    }
}

/// What the keys handled in one go asked for.
struct Keys {
    /// Whether any key or resize came in, so the screen needs drawing again.
    pressed: bool,
    /// Whether the user closed a finished screen.
    close: bool,
}

/// Handles the keys waiting, if one comes within [`POLL`]. Once the run is `finished` there is
/// nothing left to stop, so Ctrl+C closes the screen, as a double Esc does.
fn handle_keys(
    app: &mut App,
    model: &Model,
    board: &Board,
    presses: &Presses,
    finished: bool,
) -> io::Result<Keys> {
    let mut pressed = false;
    let mut close = false;
    let mut wait = POLL;
    while event::poll(wait)? {
        wait = Duration::ZERO;
        let Event::Key(key) = event::read()? else {
            // A resize or the like: draw again.
            pressed = true;
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        pressed = true;
        let shown = app.shown(model, &board.snapshot()).len();
        match app.on_key(key, shown, Instant::now()) {
            Reaction::Interrupt if finished => close = true,
            Reaction::Interrupt => presses.press(),
            Reaction::Close => close = finished,
            Reaction::Continue => {}
        }
    }
    Ok(Keys { pressed, close })
}
