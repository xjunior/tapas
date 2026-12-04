//! The display's state: what is typed in the filter, which table is selected, and whether its
//! sidebar is open. Keys change it; nothing here draws or reads the run.

use std::time::{Duration, Instant};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::widgets::TableState;

use super::entry::{self, Entry};
use super::model::Model;
use super::status::Status;
use super::tab::Tab;
use crate::board::{SamplerProgress, Summary};

/// How many tables Page Up and Page Down move by.
const PAGE: usize = 10;

/// How soon a second Esc must follow the first to count as a double press.
const DOUBLE_ESC: Duration = Duration::from_millis(500);

/// What a key asks of the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Continue,
    /// Stop the run, as Ctrl+C does.
    Interrupt,
    /// Esc pressed twice in quick succession, which closes the screen once the run is done.
    Close,
}

/// How the tables are laid out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum View {
    /// Each table under the tables it takes rows from.
    #[default]
    Tree,
    /// One line per table, in the plan's order.
    List,
}

#[derive(Debug, Default)]
pub struct App {
    view: View,
    filter: String,
    tab: Tab,
    open: bool,
    table: TableState,
    last_esc: Option<Instant>,
}

impl App {
    /// The text tables are filtered by.
    #[must_use]
    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// How the tables are laid out.
    #[must_use]
    pub fn view(&self) -> View {
        self.view
    }

    /// The tab the list is on.
    #[must_use]
    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// Whether the sidebar of the selected table is open.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The position of the selected table among the ones shown.
    #[must_use]
    pub fn selected(&self) -> usize {
        self.table.selected().unwrap_or(0)
    }

    pub fn table_mut(&mut self) -> &mut TableState {
        &mut self.table
    }

    /// Returns the rows to list: the tables on the current tab whose name has the filter in it,
    /// ignoring case, laid out as the view says.
    #[must_use]
    pub fn shown(&self, model: &Model, progress: &[SamplerProgress]) -> Vec<Entry> {
        let needle = self.filter.to_lowercase();
        let mut matches = Vec::with_capacity(model.tables.len());
        for table in &model.tables {
            let status = Status::of(table, &Summary::of(progress, &table.samplers));
            matches.push(
                self.tab.includes(table, status) && table.name.to_lowercase().contains(&needle),
            );
        }
        match self.view {
            View::Tree => entry::tree(model, &matches),
            View::List => entry::flat(&matches),
        }
    }

    /// Handles a key press made at `now`, when `shown` tables are listed.
    pub fn on_key(&mut self, key: KeyEvent, shown: usize, now: Instant) -> Outcome {
        let double_esc = key.code == KeyCode::Esc
            && self
                .last_esc
                .is_some_and(|at| now.saturating_duration_since(at) <= DOUBLE_ESC);
        self.last_esc = (key.code == KeyCode::Esc && !double_esc).then_some(now);
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let last = shown.saturating_sub(1);
        match key.code {
            KeyCode::Char('c') if control => return Outcome::Interrupt,
            KeyCode::Char('t') if control => {
                self.view = match self.view {
                    View::Tree => View::List,
                    View::List => View::Tree,
                };
                self.table.select(Some(0));
            }
            KeyCode::Char(letter) if !control => {
                self.filter.push(letter);
                self.table.select(Some(0));
            }
            KeyCode::Backspace => {
                if self.filter.pop().is_some() {
                    self.table.select(Some(0));
                }
            }
            KeyCode::Tab => {
                self.tab = self.tab.next();
                self.table.select(Some(0));
            }
            KeyCode::BackTab => {
                self.tab = self.tab.previous();
                self.table.select(Some(0));
            }
            KeyCode::Up => self.table.select(Some(self.selected().saturating_sub(1))),
            KeyCode::Down => self.table.select(Some((self.selected() + 1).min(last))),
            KeyCode::PageUp => self
                .table
                .select(Some(self.selected().saturating_sub(PAGE))),
            KeyCode::PageDown => self.table.select(Some((self.selected() + PAGE).min(last))),
            KeyCode::Enter | KeyCode::Right => self.open = shown > 0,
            KeyCode::Left => self.open = false,
            KeyCode::Esc => {
                if self.open {
                    self.open = false;
                } else if !self.filter.is_empty() {
                    self.filter.clear();
                    self.table.select(Some(0));
                }
            }
            // Keys the display has no use for, and letters typed with Ctrl or Alt held.
            KeyCode::Char(_)
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::Delete
            | KeyCode::Insert
            | KeyCode::F(_)
            | KeyCode::Null
            | KeyCode::CapsLock
            | KeyCode::ScrollLock
            | KeyCode::NumLock
            | KeyCode::PrintScreen
            | KeyCode::Pause
            | KeyCode::Menu
            | KeyCode::KeypadBegin
            | KeyCode::Media(_)
            | KeyCode::Modifier(_) => {}
        }
        if double_esc {
            Outcome::Close
        } else {
            Outcome::Continue
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::State;
    use crate::tui::model::TableInfo;

    fn model(names: &[&str]) -> Model {
        Model {
            tables: names
                .iter()
                .map(|name| TableInfo {
                    name: (*name).to_string(),
                    ..TableInfo::default()
                })
                .collect(),
            samplers: Vec::new(),
            cycles: Vec::new(),
        }
    }

    /// A table per state: `done` finished, `busy` running, `idle` waiting, `loop` in a cycle.
    fn run() -> (Model, Vec<SamplerProgress>) {
        let mut model = model(&["done", "busy", "idle", "loop"]);
        let states = [State::Done, State::Running, State::Waiting, State::Running];
        let mut progress = Vec::new();
        for (index, state) in states.into_iter().enumerate() {
            model.tables[index].samplers = vec![index];
            progress.push(SamplerProgress {
                state,
                queries: 2,
                queries_done: 0,
                row_cap: None,
                round: 0,
                returned: 0,
                written: 0,
            });
        }
        model.tables[3].cycle = Some(0);
        model.cycles = vec![vec!["loop".to_string()]];
        (model, progress)
    }

    /// The tables the app lists, as indexes into the model.
    fn tables(app: &App, model: &Model, progress: &[SamplerProgress]) -> Vec<usize> {
        app.shown(model, progress)
            .iter()
            .map(|row| row.table)
            .collect()
    }

    fn press(app: &mut App, code: KeyCode, shown: usize) -> Outcome {
        app.on_key(
            KeyEvent::new(code, KeyModifiers::NONE),
            shown,
            Instant::now(),
        )
    }

    fn type_text(app: &mut App, text: &str, shown: usize) {
        for letter in text.chars() {
            press(app, KeyCode::Char(letter), shown);
        }
    }

    #[test]
    fn typing_filters_tables_by_name_ignoring_case() {
        let model = model(&["users", "Orders", "order_items", "invoices"]);
        let mut app = App::default();
        assert_eq!(
            tables(&app, &model, &[]),
            [0, 1, 2, 3],
            "no filter shows everything"
        );

        type_text(&mut app, "ORD", 4);
        assert_eq!(app.filter(), "ORD");
        assert_eq!(tables(&app, &model, &[]), [1, 2]);

        press(&mut app, KeyCode::Backspace, 2);
        press(&mut app, KeyCode::Backspace, 2);
        press(&mut app, KeyCode::Backspace, 2);
        assert_eq!(
            tables(&app, &model, &[]),
            [0, 1, 2, 3],
            "erasing it shows everything again"
        );
        press(&mut app, KeyCode::Backspace, 4);
        assert_eq!(app.filter(), "", "erasing nothing is fine");
    }

    #[test]
    fn up_and_down_move_the_selection_within_the_tables_shown() {
        let mut app = App::default();
        assert_eq!(app.selected(), 0);

        press(&mut app, KeyCode::Down, 3);
        press(&mut app, KeyCode::Down, 3);
        assert_eq!(app.selected(), 2);
        press(&mut app, KeyCode::Down, 3);
        assert_eq!(app.selected(), 2, "it stops at the last table");

        press(&mut app, KeyCode::Up, 3);
        assert_eq!(app.selected(), 1);
        press(&mut app, KeyCode::Up, 3);
        press(&mut app, KeyCode::Up, 3);
        assert_eq!(app.selected(), 0, "and at the first");

        press(&mut app, KeyCode::Down, 0);
        assert_eq!(
            app.selected(),
            0,
            "with nothing listed there is nothing to move to"
        );
    }

    #[test]
    fn typing_goes_back_to_the_first_table() {
        let mut app = App::default();
        press(&mut app, KeyCode::Down, 5);
        press(&mut app, KeyCode::Down, 5);
        assert_eq!(app.selected(), 2);

        type_text(&mut app, "o", 5);
        assert_eq!(
            app.selected(),
            0,
            "the list changed, so the old position means nothing"
        );
    }

    #[test]
    fn enter_opens_the_sidebar_and_esc_closes_it_before_clearing_the_filter() {
        let mut app = App::default();
        type_text(&mut app, "ord", 4);

        press(&mut app, KeyCode::Enter, 2);
        assert!(app.is_open());
        press(&mut app, KeyCode::Esc, 2);
        assert!(!app.is_open(), "the first Esc closes the sidebar");
        assert_eq!(app.filter(), "ord", "and keeps the filter");
        press(&mut app, KeyCode::Esc, 2);
        assert_eq!(app.filter(), "", "the next one clears it");

        press(&mut app, KeyCode::Right, 2);
        assert!(app.is_open(), "right opens it too");
        press(&mut app, KeyCode::Left, 2);
        assert!(!app.is_open(), "and left closes it");
    }

    #[test]
    fn there_is_no_sidebar_without_a_table() {
        let mut app = App::default();
        press(&mut app, KeyCode::Enter, 0);
        assert!(!app.is_open());
    }

    #[test]
    fn ctrl_c_stops_the_run_but_a_plain_c_is_for_the_filter() {
        let mut app = App::default();
        let outcome = app.on_key(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            3,
            Instant::now(),
        );
        assert_eq!(outcome, Outcome::Interrupt);
        assert_eq!(app.filter(), "", "Ctrl+C types nothing");

        assert_eq!(press(&mut app, KeyCode::Char('c'), 3), Outcome::Continue);
        assert_eq!(app.filter(), "c");
    }

    fn esc_at(app: &mut App, at: Instant) -> Outcome {
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 3, at)
    }

    #[test]
    fn two_quick_escapes_close_the_screen() {
        let mut app = App::default();
        let start = Instant::now();
        assert_eq!(esc_at(&mut app, start), Outcome::Continue);
        assert_eq!(
            esc_at(&mut app, start + Duration::from_millis(300)),
            Outcome::Close
        );
    }

    #[test]
    fn escapes_far_apart_or_split_by_another_key_do_not_close_it() {
        let mut app = App::default();
        let start = Instant::now();
        esc_at(&mut app, start);
        assert_eq!(
            esc_at(&mut app, start + Duration::from_secs(2)),
            Outcome::Continue,
            "too slow to be a double press"
        );

        press(&mut app, KeyCode::Char('a'), 3);
        assert_eq!(
            esc_at(&mut app, start + Duration::from_millis(2100)),
            Outcome::Continue,
            "a key in between starts over"
        );
    }

    #[test]
    fn a_third_quick_escape_starts_a_new_double_press() {
        let mut app = App::default();
        let start = Instant::now();
        esc_at(&mut app, start);
        esc_at(&mut app, start + Duration::from_millis(100));
        assert_eq!(
            esc_at(&mut app, start + Duration::from_millis(200)),
            Outcome::Continue,
            "the pair was used up"
        );
    }

    #[test]
    fn a_double_escape_still_closes_the_sidebar_and_clears_the_filter() {
        let mut app = App::default();
        type_text(&mut app, "ord", 4);
        press(&mut app, KeyCode::Enter, 2);
        let start = Instant::now();
        esc_at(&mut app, start);
        esc_at(&mut app, start + Duration::from_millis(100));
        assert!(!app.is_open());
        assert_eq!(app.filter(), "");
    }

    #[test]
    fn tab_and_shift_tab_switch_through_the_tabs_and_wrap() {
        let mut app = App::default();
        assert_eq!(app.tab(), Tab::All);

        let mut seen = Vec::new();
        for _ in 0..6 {
            press(&mut app, KeyCode::Tab, 4);
            seen.push(app.tab());
        }
        assert_eq!(
            seen,
            [
                Tab::Running,
                Tab::Waiting,
                Tab::Done,
                Tab::Cycles,
                Tab::Activity,
                Tab::All
            ],
            "tab goes forward and wraps"
        );

        press(&mut app, KeyCode::BackTab, 4);
        assert_eq!(app.tab(), Tab::Activity, "shift+tab goes back and wraps");
    }

    #[test]
    fn the_activity_tab_lists_no_tables_so_there_is_nothing_to_open_or_move_over() {
        let (model, progress) = run();
        let mut app = App::default();
        press(&mut app, KeyCode::BackTab, 4);
        assert_eq!(app.tab(), Tab::Activity);

        assert_eq!(
            tables(&app, &model, &progress),
            Vec::<usize>::new(),
            "the tab shows queries, not tables"
        );
        press(&mut app, KeyCode::Enter, 0);
        assert!(!app.is_open(), "no table, no sidebar");
    }

    #[test]
    fn each_tab_lists_the_tables_in_that_state() {
        let (model, progress) = run();
        let mut app = App::default();
        let listed = |app: &App| tables(app, &model, &progress);
        assert_eq!(listed(&app), [0, 1, 2, 3]);

        press(&mut app, KeyCode::Tab, 4);
        assert_eq!(listed(&app), [1, 3], "running includes the one in a cycle");
        press(&mut app, KeyCode::Tab, 2);
        assert_eq!(listed(&app), [2]);
        press(&mut app, KeyCode::Tab, 1);
        assert_eq!(listed(&app), [0]);
        press(&mut app, KeyCode::Tab, 1);
        assert_eq!(listed(&app), [3], "cycles lists the tables in one");
    }

    #[test]
    fn a_table_with_nothing_to_extract_counts_as_done() {
        let model = model(&["lookup"]);
        let mut app = App::default();
        for _ in 0..3 {
            press(&mut app, KeyCode::Tab, 1);
        }
        assert_eq!(app.tab(), Tab::Done);
        assert_eq!(tables(&app, &model, &[]), [0]);
    }

    #[test]
    fn the_typed_filter_narrows_the_tab() {
        let (model, progress) = run();
        let mut app = App::default();
        press(&mut app, KeyCode::Tab, 4);
        type_text(&mut app, "o", 2);
        assert_eq!(
            tables(&app, &model, &progress),
            [3],
            "done also has an o, but it is not running"
        );

        type_text(&mut app, "x", 0);
        assert_eq!(tables(&app, &model, &progress), Vec::<usize>::new());
    }

    #[test]
    fn switching_tabs_goes_back_to_the_first_table() {
        let mut app = App::default();
        press(&mut app, KeyCode::Down, 4);
        press(&mut app, KeyCode::Down, 4);
        assert_eq!(app.selected(), 2);

        press(&mut app, KeyCode::Tab, 4);
        assert_eq!(app.selected(), 0, "the old position means nothing");
    }

    fn ctrl_t(app: &mut App, shown: usize) {
        app.on_key(
            KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
            shown,
            Instant::now(),
        );
    }

    /// users has orders, which has items, and countries stands alone, in that plan order.
    fn family() -> Model {
        let mut model = model(&["users", "orders", "items", "countries"]);
        model.tables[0].children = vec!["orders".to_string()];
        model.tables[1].parents = vec!["users".to_string()];
        model.tables[1].children = vec!["items".to_string()];
        model.tables[2].parents = vec!["orders".to_string()];
        model
    }

    #[test]
    fn the_tree_is_the_default_and_ctrl_t_switches_to_the_list_and_back() {
        let mut app = App::default();
        assert_eq!(app.view(), View::Tree);

        ctrl_t(&mut app, 4);
        assert_eq!(app.view(), View::List);
        assert_eq!(app.filter(), "", "Ctrl+T types nothing");
        ctrl_t(&mut app, 4);
        assert_eq!(app.view(), View::Tree);

        press(&mut app, KeyCode::Char('t'), 4);
        assert_eq!(app.view(), View::Tree, "a plain t is for the filter");
        assert_eq!(app.filter(), "t");
    }

    #[test]
    fn the_tree_nests_tables_and_the_list_does_not() {
        let model = family();
        let mut app = App::default();
        let prefixes = |app: &App| -> Vec<String> {
            app.shown(&model, &[])
                .into_iter()
                .map(|row| row.prefix)
                .collect()
        };
        assert_eq!(prefixes(&app), ["", "└─ ", "   └─ ", ""]);

        ctrl_t(&mut app, 4);
        assert_eq!(prefixes(&app), ["", "", "", ""]);
    }

    #[test]
    fn the_tree_keeps_the_parents_of_a_match_in_view() {
        let model = family();
        let mut app = App::default();
        type_text(&mut app, "item", 4);
        assert_eq!(
            tables(&app, &model, &[]),
            [0, 1, 2],
            "its parents come along"
        );

        ctrl_t(&mut app, 3);
        assert_eq!(
            tables(&app, &model, &[]),
            [2],
            "the list shows the match alone"
        );
    }

    #[test]
    fn switching_the_view_goes_back_to_the_first_table() {
        let mut app = App::default();
        press(&mut app, KeyCode::Down, 4);
        press(&mut app, KeyCode::Down, 4);
        assert_eq!(app.selected(), 2);

        ctrl_t(&mut app, 4);
        assert_eq!(app.selected(), 0, "the rows are not the same ones");
    }
}
