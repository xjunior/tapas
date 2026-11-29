//! Owns the terminal and the thread that draws on it.
//!
//! The thread is an OS thread, not a task, and reads the run only through the progress board's
//! atomics. It takes no lock the extraction uses and sends nothing to it except Ctrl+C, so the
//! display can't slow the run down.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyEventKind};

use super::app::{App, Outcome};
use super::model::Model;
use super::view::{self, Report};
use crate::interrupt::Presses;
use crate::plan::Plan;
use crate::progress::Board;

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
    thread: JoinHandle<()>,
}

impl Tui {
    /// Starts showing `board`, the progress of the samplers of `plan`, on the terminal. Ctrl+C
    /// goes to `presses`, since the terminal no longer turns it into a signal.
    ///
    /// The thread takes the terminal over itself, so setting it up overlaps with the run instead
    /// of delaying its start. If that fails, the run goes on without a display.
    ///
    /// # Errors
    ///
    /// Fails if the thread can't start.
    pub fn try_start(
        plan: &Plan,
        board: Arc<Board>,
        title: String,
        presses: Presses,
    ) -> Result<Self> {
        let model = Model::from_plan(plan);
        let stop = Arc::new(AtomicBool::new(false));
        let thread = thread::Builder::new()
            .name("tapas-tui".to_string())
            .spawn({
                let stop = Arc::clone(&stop);
                move || {
                    let Ok(mut terminal) = ratatui::try_init() else {
                        return;
                    };
                    show(&mut terminal, &model, &board, &title, &presses, &stop);
                    ratatui::restore();
                }
            })
            .context("starting the display thread")?;
        Ok(Self { stop, thread })
    }

    /// Gives the terminal back. Returns once the screen is restored, so what is printed next
    /// lands on the ordinary screen.
    pub fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        // A panic in the thread was already reported, and the terminal restored, by the hook
        // `ratatui` installs.
        let _ = self.thread.join();
    }
}

/// Draws until told to stop or the terminal fails, and turns Ctrl+C into a press.
fn show(
    terminal: &mut DefaultTerminal,
    model: &Model,
    board: &Board,
    title: &str,
    presses: &Presses,
    stop: &AtomicBool,
) {
    let mut app = App::default();
    let started = Instant::now();
    let mut drawn: Option<Instant> = None;
    let mut redraw = true;
    while !stop.load(Ordering::Relaxed) {
        if redraw || drawn.is_none_or(|at| at.elapsed() >= REDRAW) {
            let progress = board.snapshot();
            let report = Report {
                title,
                model,
                progress: &progress,
                elapsed: started.elapsed(),
            };
            if terminal
                .draw(|frame| view::draw(frame, &mut app, &report))
                .is_err()
            {
                return;
            }
            drawn = Some(Instant::now());
        }
        match handle_keys(&mut app, model, presses) {
            Ok(pressed) => redraw = pressed,
            // Without a keyboard there's no way to press Ctrl+C. Giving the terminal back makes
            // the signal work again.
            Err(_) => return,
        }
    }
}

/// Handles the keys waiting, if one comes within [`POLL`]. Returns whether one did.
fn handle_keys(app: &mut App, model: &Model, presses: &Presses) -> io::Result<bool> {
    let mut pressed = false;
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
        let shown = app.shown(model).len();
        match app.on_key(key, shown) {
            Outcome::Interrupt => presses.press(),
            Outcome::Continue => {}
        }
    }
    Ok(pressed)
}
