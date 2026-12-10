//! Draws the display from the app's state and a snapshot of the run: the header and the tab row,
//! then the body of the current tab, which `activity_view` and `tables_view` draw.

use std::time::Duration;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};

use super::app::App;
use super::format::{bar, clock, percent, thousands};
use super::model::Model;
use super::tab::Tab;
use super::{activity_view, tables_view};
use crate::plan::summarize_cycles;
use crate::progress::activity::Snapshot;
use crate::progress::board::{SamplerProgress, Summary};

const TOTAL_BAR: usize = 30;
const HELP: &str = " type to filter · tab views · ↑↓ move · enter open · esc close/clear · ctrl+c stop (rolls back)";
const HELP_FINISHED: &str =
    " done · esc esc or ctrl+c close · type to filter · tab views · ↑↓ move · enter open";

/// What the run looks like at one moment.
#[derive(Debug, Clone, Copy)]
pub struct Report<'a> {
    /// What is being extracted, such as the config files.
    pub title: &'a str,
    pub model: &'a Model,
    /// By index into `Model::samplers`.
    pub progress: &'a [SamplerProgress],
    /// What the run is doing, for the Activity tab.
    pub activity: &'a Snapshot,
    pub elapsed: Duration,
    /// Whether the run is over and the screen waits to be closed.
    pub finished: bool,
}

/// Draws the whole display. `app` is borrowed mutably because the table scrolls to keep its
/// selected row in view.
pub fn draw(frame: &mut Frame, app: &mut App, report: &Report) {
    let [header, tabs, filter, body, footer] = Layout::vertical([
        Constraint::Length(4),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    let model = report.model;
    let shown = app.shown(model, report.progress);
    let selected = app.selected().min(shown.len().saturating_sub(1));
    app.table_mut().select(if shown.is_empty() {
        None
    } else {
        Some(selected)
    });

    draw_header(frame, header, report);
    draw_tabs(frame, tabs, app.tab(), report);
    // The Activity tab filters queries, and every other tab filters tables.
    let (matched, total) = match app.tab() {
        Tab::Activity => (
            activity_view::matching_queries(app, report).len(),
            report.activity.in_flight.len(),
        ),
        Tab::Running | Tab::Waiting | Tab::Done => (shown.len(), model.tables.len()),
    };
    let filter_line = format!(" Filter: {}█   {matched} of {total}", app.filter());
    frame.render_widget(Paragraph::new(filter_line), filter);
    frame.render_widget(
        Paragraph::new(if report.finished { HELP_FINISHED } else { HELP })
            .style(Style::new().fg(Color::DarkGray)),
        footer,
    );

    match app.tab() {
        Tab::Activity => activity_view::draw(frame, body, app, report),
        Tab::Running | Tab::Waiting | Tab::Done => {
            tables_view::draw(frame, body, app, report, &shown, selected);
        }
    }
}

/// Draws one label per tab with the number of tables under it, the current one in brackets.
fn draw_tabs(frame: &mut Frame, area: Rect, current: Tab, report: &Report) {
    let mut line = String::from(" ");
    for tab in Tab::TABS {
        let count = match tab {
            Tab::Activity => report.activity.in_flight.len(),
            Tab::Running | Tab::Waiting | Tab::Done => tab.count(report.model, report.progress),
        };
        if tab == current {
            line.push_str(&format!("[{} {count}]  ", tab.label()));
        } else {
            line.push_str(&format!("{} {count}  ", tab.label()));
        }
    }
    frame.render_widget(Paragraph::new(line.trim_end().to_string()), area);
}

fn draw_header(frame: &mut Frame, area: Rect, report: &Report) {
    let extracting = report.model.extracting();
    let total = Summary::of(report.progress, &extracting);
    let (done, running, waiting) = (
        Tab::Done.count(report.model, report.progress),
        Tab::Running.count(report.model, report.progress),
        Tab::Waiting.count(report.model, report.progress),
    );
    let fraction = total.fraction.unwrap_or(1.0);
    let mut tables_line =
        format!("        tables: {done} done · {running} running · {waiting} waiting");
    if let Some(cycles) = summarize_cycles(&report.model.cycles) {
        tables_line.push_str(&format!(" · {cycles}"));
    }
    let lines = vec![
        Line::from(format!(
            " Total  {} {:>3}%   {}/{} samplers   {} rows",
            bar(fraction, TOTAL_BAR),
            percent(fraction),
            total.done,
            total.samplers,
            thousands(total.written),
        )),
        Line::from(tables_line),
    ];
    let block = Block::new()
        .borders(Borders::ALL)
        .title(format!(" tapas · {} ", report.title))
        .title_top(Line::from(format!(" {} ", clock(report.elapsed))).right_aligned());
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::*;
    use crate::plan::{CycleId, SamplerId};
    use crate::progress::activity::{
        Busy, Commits, Finished, InFlight, LastCommit, Phase, QueryState, Steps, Work, Writer,
    };
    use crate::progress::board::State;
    use crate::tui::model::{SamplerInfo, TableInfo};

    fn sampler(state: State, queries: u64, queries_done: u64, written: u64) -> SamplerProgress {
        SamplerProgress {
            state,
            queries,
            queries_done,
            row_cap: None,
            round: 0,
            returned: written,
            written,
        }
    }

    fn table(name: &str, samplers: &[usize], parents: &[&str], children: &[&str]) -> TableInfo {
        TableInfo {
            name: name.to_string(),
            samplers: samplers.iter().copied().map(SamplerId::new).collect(),
            parents: parents.iter().map(|name| (*name).to_string()).collect(),
            children: children.iter().map(|name| (*name).to_string()).collect(),
            cycle: None,
        }
    }

    fn info(table: &str, origin: &str, waits_on: &[&str]) -> SamplerInfo {
        SamplerInfo {
            table: table.to_string(),
            origin: origin.to_string(),
            waits_on: waits_on.iter().map(|name| (*name).to_string()).collect(),
        }
    }

    /// users is done, orders is half way, and invoices waits on orders.
    fn run() -> (Model, Vec<SamplerProgress>) {
        let model = Model {
            tables: vec![
                table("users", &[0], &[], &["orders"]),
                table("orders", &[1, 2], &["users"], &["invoices"]),
                table("invoices", &[3], &["orders"], &[]),
            ],
            samplers: vec![
                info("users", "users sampler", &[]),
                info("orders", "orders sampler #1", &["users"]),
                info("orders", "orders sampler #2", &["users"]),
                info("invoices", "invoices sampler", &["orders"]),
            ],
            cycles: Vec::new(),
        };
        let progress = vec![
            sampler(State::Done, 1, 1, 1_000_000),
            sampler(State::Running, 4, 2, 234_567),
            sampler(State::Waiting, 0, 0, 0),
            sampler(State::Waiting, 0, 0, 0),
        ];
        (model, progress)
    }

    /// Draws a `width` by `height` screen and returns its text, one line per row.
    fn screen(app: &mut App, width: u16, height: u16) -> String {
        screen_of(app, width, height, false)
    }

    fn screen_of(app: &mut App, width: u16, height: u16, finished: bool) -> String {
        let (model, progress) = run();
        draw_text(app, width, height, finished, &model, &progress)
    }

    /// Like `run`, but orders and invoices follow each other in one cycle.
    fn run_with_cycle() -> (Model, Vec<SamplerProgress>) {
        let (mut model, progress) = run();
        model.tables[1].cycle = Some(CycleId::new(0));
        model.tables[2].cycle = Some(CycleId::new(0));
        model.cycles = vec![vec!["orders".to_string(), "invoices".to_string()]];
        (model, progress)
    }

    fn screen_with_cycle(app: &mut App, width: u16, height: u16) -> String {
        let (model, progress) = run_with_cycle();
        draw_text(app, width, height, false, &model, &progress)
    }

    fn draw_text(
        app: &mut App,
        width: u16,
        height: u16,
        finished: bool,
        model: &Model,
        progress: &[SamplerProgress],
    ) -> String {
        draw_with(
            app,
            width,
            height,
            finished,
            model,
            progress,
            &Snapshot::default(),
        )
    }

    fn draw_with(
        app: &mut App,
        width: u16,
        height: u16,
        finished: bool,
        model: &Model,
        progress: &[SamplerProgress],
        activity: &Snapshot,
    ) -> String {
        let report = Report {
            title: "shop.yml",
            model,
            progress,
            activity,
            elapsed: Duration::from_secs(161),
            finished,
        };
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("a test backend");
        terminal
            .draw(|frame| draw(frame, app, &report))
            .expect("drawing to a test backend");
        let buffer = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..height {
            for x in 0..width {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        text
    }

    /// Returns an app switched to `tab` with Tab presses, as a user would.
    fn on(tab: Tab) -> App {
        let mut app = App::default();
        while app.tab() != tab {
            press(&mut app, KeyCode::Tab, 0);
        }
        app
    }

    /// Draws `tab` of the `run()` fixture and returns the line that names `table`.
    fn line_on(tab: Tab, table: &str) -> String {
        let text = screen(&mut on(tab), 100, 24);
        line_with(&text, table).to_string()
    }

    fn press(app: &mut App, code: KeyCode, shown: usize) {
        app.on_key(
            KeyEvent::new(code, KeyModifiers::NONE),
            shown,
            Instant::now(),
        );
    }

    #[test]
    fn a_finished_run_says_how_to_close_the_screen() {
        let running = screen_of(&mut App::default(), 100, 24, false);
        assert!(running.contains("ctrl+c stop (rolls back)"), "{running}");
        assert!(!running.contains("esc esc"), "{running}");
        assert!(running.contains("tab views"), "{running}");

        let finished = screen_of(&mut App::default(), 100, 24, true);
        assert!(
            finished.contains("done · esc esc or ctrl+c close"),
            "{finished}"
        );
        assert!(
            !finished.contains("rolls back"),
            "nothing is left to roll back: {finished}"
        );
    }

    #[test]
    fn the_tab_row_starts_with_activity_counts_each_tab_and_marks_the_current_one() {
        let text = screen(&mut App::default(), 100, 24);
        let row = line_with(&text, "Activity");
        assert_eq!(
            row.trim_end(),
            " [Activity 0]  Running 1  Waiting 1  Done 1",
            "{text}"
        );

        let text = screen(&mut on(Tab::Running), 100, 24);
        assert!(
            text.contains(" Activity 0  [Running 1]  Waiting 1"),
            "the mark moves: {text}"
        );
    }

    #[test]
    fn the_list_shows_only_the_tables_of_the_current_tab() {
        let mut app = on(Tab::Waiting);
        let text = screen(&mut app, 100, 24);
        assert!(text.contains("[Waiting 1]"), "{text}");
        assert!(text.contains("1 of 3"), "{text}");
        assert!(text.contains("invoices"), "{text}");
        assert!(!text.contains("users"), "{text}");
        assert!(!text.contains("orders"), "{text}");
    }

    #[test]
    fn a_tab_with_no_tables_says_so() {
        let (model, mut progress) = run();
        for sampler in &mut progress {
            sampler.state = State::Done;
        }
        let text = draw_text(&mut on(Tab::Waiting), 100, 24, false, &model, &progress);
        assert!(text.contains("[Waiting 0]"), "{text}");
        assert!(text.contains("No tables here."), "{text}");
    }

    #[test]
    fn each_table_is_listed_once_without_branch_lines() {
        let (mut model, progress) = run();
        model.tables[2].parents.push("users".to_string());
        model.tables[0].children.push("invoices".to_string());
        let text = draw_text(&mut on(Tab::Waiting), 100, 24, false, &model, &progress);
        let invoices = text
            .lines()
            .filter(|line| line.contains("invoices"))
            .count();
        assert_eq!(invoices, 1, "two parents, one line: {text}");
        assert!(!text.contains("└─ "), "no branches: {text}");
        assert!(!text.contains("view:"), "no layout to switch: {text}");
    }

    #[test]
    fn the_header_shows_the_total_and_the_clock() {
        let text = screen(&mut App::default(), 100, 24);
        assert!(text.contains("shop.yml"), "{text}");
        assert!(text.contains("00:02:41"), "{text}");
        // users is done, orders' first sampler is half way, the other two wait: 1.5 of 4.
        assert!(text.contains("38%"), "{text}");
        assert!(text.contains("1/4 samplers"), "{text}");
        assert!(text.contains("1,234,567 rows"), "{text}");
        assert!(text.contains("1 done · 1 running · 1 waiting"), "{text}");
    }

    #[test]
    fn the_header_counts_the_cycles_and_the_tables_in_them() {
        let text = screen_with_cycle(&mut App::default(), 100, 24);
        assert!(text.contains("cycles: 1 (2 tables)"), "{text}");

        let plain = screen(&mut App::default(), 100, 24);
        assert!(
            !plain.contains("cycles"),
            "no cycle, nothing to say: {plain}"
        );
    }

    #[test]
    fn a_table_in_a_cycle_says_which_one() {
        let line_on = |tab: Tab, name: &str| {
            let text = screen_with_cycle(&mut on(tab), 100, 24);
            line_with(&text, name).to_string()
        };
        assert!(line_on(Tab::Running, "orders").contains("cycle 1"));
        assert!(line_on(Tab::Waiting, "invoices").contains("cycle 1"));
        assert!(!line_on(Tab::Done, "users").contains("cycle"));
    }

    #[test]
    fn the_sidebar_lists_the_tables_of_the_cycle() {
        let mut app = on(Tab::Running);
        press(&mut app, KeyCode::Enter, 1);
        let text = screen_with_cycle(&mut app, 120, 30);
        assert!(text.contains("cycle 1: orders ·  invoices ·"), "{text}");
    }

    #[test]
    fn every_table_shows_its_state_progress_and_rows() {
        let users = line_on(Tab::Done, "users");
        for expected in ["✓ users", "100%", "1,000,000"] {
            assert!(users.contains(expected), "{expected} in {users:?}");
        }
        let orders = line_on(Tab::Running, "orders");
        for expected in ["▶ orders", "25%", "0/2"] {
            assert!(orders.contains(expected), "{expected} in {orders:?}");
        }
        let invoices = line_on(Tab::Waiting, "invoices");
        for expected in ["· invoices", "0%"] {
            assert!(invoices.contains(expected), "{expected} in {invoices:?}");
        }
    }

    #[test]
    fn typing_narrows_the_list_to_the_tables_that_match() {
        let (model, mut progress) = run();
        for sampler in &mut progress {
            sampler.state = State::Done;
        }
        let mut app = on(Tab::Done);
        for letter in "ord".chars() {
            press(&mut app, KeyCode::Char(letter), 3);
        }
        let text = draw_text(&mut app, 100, 24, false, &model, &progress);
        assert!(text.contains("Filter: ord"), "{text}");
        assert!(text.contains("1 of 3"), "{text}");
        assert!(text.contains("orders"), "{text}");
        assert!(!text.contains("invoices"), "{text}");
        assert!(!text.contains("users"), "{text}");
    }

    #[test]
    fn the_sidebar_shows_each_sampler_of_the_selected_table() {
        let mut app = on(Tab::Running);
        press(&mut app, KeyCode::Enter, 1);
        let text = screen(&mut app, 120, 30);
        assert!(text.contains("orders sampler #1"), "{text}");
        assert!(text.contains("2/4 q"), "{text}");
        assert!(text.contains("234,567 returned"), "{text}");
        assert!(text.contains("orders sampler #2"), "{text}");
        assert!(text.contains("users ✓"), "its parent is done: {text}");
        assert!(text.contains("invoices"), "its child: {text}");
        assert!(
            !text.contains("invoices sampler"),
            "other tables' samplers stay out: {text}"
        );
    }

    #[test]
    fn a_waiting_sampler_says_what_it_waits_on() {
        let mut app = on(Tab::Waiting);
        press(&mut app, KeyCode::Enter, 1);
        let text = screen(&mut app, 120, 30);
        assert!(text.contains("waiting on orders"), "{text}");
        assert!(text.contains("children: none"), "{text}");
    }

    #[test]
    fn a_long_sampler_name_wraps_instead_of_being_cut_off() {
        let (mut model, progress) = run();
        model.samplers[0].origin = format!("{}END", "x".repeat(90));
        let report = Report {
            title: "shop.yml",
            model: &model,
            progress: &progress,
            activity: &Snapshot::default(),
            elapsed: Duration::ZERO,
            finished: false,
        };
        let mut app = on(Tab::Done);
        press(&mut app, KeyCode::Enter, 1);
        let mut terminal = Terminal::new(TestBackend::new(110, 30)).expect("a test backend");
        terminal
            .draw(|frame| draw(frame, &mut app, &report))
            .expect("drawing to a test backend");
        let buffer = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..30 {
            for x in 0..110 {
                text.push_str(buffer[(x, y)].symbol());
            }
        }
        assert!(
            text.contains("END"),
            "the end of the name is still on screen"
        );
    }

    #[test]
    fn a_narrow_screen_shows_the_sidebar_instead_of_the_list() {
        let mut app = on(Tab::Running);
        press(&mut app, KeyCode::Enter, 1);
        let text = screen(&mut app, 60, 24);
        assert!(text.contains("orders sampler #1"), "{text}");
        assert!(!text.contains("Progress"), "no table header: {text}");
    }

    fn flight(
        sampler: usize,
        chunk: usize,
        of: usize,
        state: QueryState,
        secs: u64,
        rows: u64,
    ) -> InFlight {
        InFlight {
            sampler: SamplerId::new(sampler),
            chunk,
            of,
            state,
            age: Duration::from_secs(secs),
            rows,
        }
    }

    /// Draws the Activity tab of the `run()` fixture, with `activity` going on.
    fn activity_screen(app: &mut App, activity: &Snapshot) -> String {
        activity_screen_of(app, 120, 30, activity)
    }

    fn activity_screen_of(app: &mut App, width: u16, height: u16, activity: &Snapshot) -> String {
        let (model, progress) = run();
        draw_with(app, width, height, false, &model, &progress, activity)
    }

    fn line_with<'text>(text: &'text str, needle: &str) -> &'text str {
        text.lines()
            .find(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("no line with {needle}: {text}"))
    }

    #[test]
    fn the_tab_row_counts_the_queries_in_flight_under_activity() {
        let activity = Snapshot {
            in_flight: vec![
                flight(0, 0, 1, QueryState::Running, 5, 0),
                flight(1, 0, 2, QueryState::Queued, 1, 0),
            ],
            ..Snapshot::default()
        };
        let (model, progress) = run();
        let other = draw_with(
            &mut on(Tab::Running),
            120,
            30,
            false,
            &model,
            &progress,
            &activity,
        );
        assert!(other.contains("Activity 2"), "{other}");
        assert!(!other.contains("[Activity"), "not the current tab: {other}");

        let current = activity_screen(&mut App::default(), &activity);
        assert!(current.contains("[Activity 2]"), "{current}");
    }

    #[test]
    fn the_activity_tab_lists_each_query_with_its_state_age_and_rows() {
        let activity = Snapshot {
            in_flight: vec![
                flight(1, 2, 5, QueryState::Running, 760, 4_500),
                flight(0, 0, 1, QueryState::Running, 9, 0),
            ],
            ..Snapshot::default()
        };
        let text = activity_screen(&mut App::default(), &activity);

        let orders = line_with(&text, "orders");
        for expected in ["● orders (3/5)", "12m40s", "4,500"] {
            assert!(orders.contains(expected), "{expected} in {orders:?}");
        }
        let users = line_with(&text, "users");
        for expected in ["● users (1/1)", "9s", "—"] {
            assert!(users.contains(expected), "{expected} in {users:?}");
        }
        assert!(
            text.find("orders") < text.find("users"),
            "the one that has run longest comes first: {text}"
        );
    }

    #[test]
    fn queries_waiting_for_a_connection_are_counted_and_listed_after_the_running_ones() {
        // The snapshot is oldest first, and the queued query is the oldest.
        let activity = Snapshot {
            in_flight: vec![
                flight(3, 0, 1, QueryState::Queued, 400, 0),
                flight(0, 0, 1, QueryState::Running, 5, 0),
            ],
            ..Snapshot::default()
        };
        let text = activity_screen(&mut App::default(), &activity);

        assert!(
            text.contains("● 1 running · ○ 1 waiting for a connection"),
            "{text}"
        );
        assert!(
            line_with(&text, "invoices").contains("○ invoices"),
            "{text}"
        );
        assert!(
            text.find("users") < text.find("invoices"),
            "what runs comes before what waits: {text}"
        );
    }

    #[test]
    fn queries_that_wait_for_the_writer_are_counted_apart_from_those_that_wait_for_a_connection() {
        let activity = Snapshot {
            in_flight: vec![
                flight(1, 0, 2, QueryState::Blocked, 90, 500),
                flight(0, 0, 1, QueryState::Running, 5, 0),
                flight(3, 0, 1, QueryState::Queued, 3, 0),
            ],
            ..Snapshot::default()
        };
        let text = activity_screen(&mut App::default(), &activity);

        assert!(
            line_with(&text, "● 1 running").contains("○ 1 waiting for a connection"),
            "{text}"
        );
        assert!(
            line_with(&text, "■ 1 waiting for the writer").contains("0 finished"),
            "{text}"
        );
        assert!(line_with(&text, "orders").contains("■ orders"), "{text}");
    }

    #[test]
    fn the_queries_table_has_three_columns_and_marks_each_state_instead_of_naming_it() {
        let activity = Snapshot {
            in_flight: vec![
                flight(1, 2, 5, QueryState::Running, 60, 4_500),
                flight(0, 0, 1, QueryState::Queued, 3, 0),
                flight(3, 0, 1, QueryState::Blocked, 30, 500),
            ],
            ..Snapshot::default()
        };
        let text = activity_screen(&mut App::default(), &activity);

        let header = line_with(&text, "Table (chunk/of)");
        assert!(
            header.contains("For") && header.contains("Rows"),
            "{header:?}"
        );
        for word in ["State", "Query"] {
            assert!(!header.contains(word), "{word} is no column: {header:?}");
        }
        for word in ["running", "queued", "blocked"] {
            let rows: Vec<&str> = text
                .lines()
                .filter(|line| line.contains("(") && line.contains(word))
                .collect();
            assert!(rows.is_empty(), "no row names its state: {rows:?}");
        }
        assert!(
            line_with(&text, "orders (3/5)").starts_with(" ● "),
            "{text}"
        );
        assert!(line_with(&text, "users (1/1)").starts_with(" ○ "), "{text}");
        assert!(
            line_with(&text, "invoices (1/1)").starts_with(" ■ "),
            "{text}"
        );
    }

    #[test]
    fn the_activity_tab_says_the_phase_and_how_the_writer_is_doing() {
        let activity = Snapshot {
            phase: Phase::Extracting,
            writer: Writer {
                waiting: 3,
                capacity: 256,
                written: 1_203,
                ..Writer::default()
            },
            landed: vec![0, 700, 503, 0],
            finished: 12,
            ..Snapshot::default()
        };
        let text = activity_screen(&mut App::default(), &activity);

        assert!(line_with(&text, "Phase").contains("extracting"), "{text}");
        assert!(line_with(&text, "Now").contains("idle"), "{text}");
        assert!(
            line_with(&text, "Queue").contains("3/256 statements"),
            "{text}"
        );
        assert!(
            !text.contains("the queries wait for it"),
            "a queue with room slows nothing: {text}"
        );
        let written = line_with(&text, "Written");
        for expected in ["1,203 statements", "1,203 rows"] {
            assert!(written.contains(expected), "{expected} in {written:?}");
        }
        assert!(text.contains("12 finished"), "{text}");
    }

    #[test]
    fn a_full_writer_queue_says_the_queries_wait_for_the_writer() {
        let activity = Snapshot {
            writer: Writer {
                waiting: 256,
                capacity: 256,
                written: 9,
                busy: Some(Busy {
                    work: Work::Statement {
                        sampler: SamplerId::new(1),
                    },
                    running_for: Duration::from_secs(40),
                }),
                ..Writer::default()
            },
            ..Snapshot::default()
        };
        let text = activity_screen(&mut App::default(), &activity);

        let queue = line_with(&text, "Queue");
        for expected in ["256/256 statements", "the queries wait for it"] {
            assert!(queue.contains(expected), "{expected} in {queue:?}");
        }
        let now = line_with(&text, "Now");
        for expected in ["orders", "running a statement for 40s"] {
            assert!(now.contains(expected), "{expected} in {now:?}");
        }
    }

    #[test]
    fn at_120_columns_reads_and_writes_sit_side_by_side() {
        let text = activity_screen_of(&mut App::default(), 120, 30, &Snapshot::default());

        let line = line_with(&text, "Reads");
        assert!(
            line.contains("Writes"),
            "one line holds both titles: {text}"
        );
        assert!(line.find("Reads") < line.find("Writes"), "{line:?}");
    }

    #[test]
    fn below_120_columns_writes_sit_below_reads() {
        for width in [119, 100, 80] {
            let text = activity_screen_of(&mut App::default(), width, 30, &Snapshot::default());

            assert!(
                !text
                    .lines()
                    .any(|line| line.contains("Reads") && line.contains("Writes")),
                "at {width} columns they stack: {text}"
            );
            let row_of = |word: &str| text.lines().position(|line| line.contains(word));
            assert!(row_of("Reads") < row_of("Writes"), "{text}");
            assert!(row_of("Writes") < row_of("Written"), "{text}");
        }
    }

    #[test]
    fn the_writes_section_says_what_the_writer_does_now() {
        let now = |busy: Option<Busy>| {
            let activity = Snapshot {
                writer: Writer {
                    busy,
                    ..Writer::default()
                },
                ..Snapshot::default()
            };
            let text = activity_screen(&mut App::default(), &activity);
            line_with(&text, "Now").to_string()
        };
        let statement = now(Some(Busy {
            work: Work::Statement {
                sampler: SamplerId::new(2),
            },
            running_for: Duration::from_secs(3),
        }));
        assert!(
            statement.contains("orders · running a statement for 3s"),
            "{statement:?}"
        );
        let preparing = now(Some(Busy {
            work: Work::Prepare,
            running_for: Duration::from_secs(4),
        }));
        assert!(
            preparing.contains("making the tables ready for 4s"),
            "{preparing:?}"
        );
        let commit = now(Some(Busy {
            work: Work::Commit,
            running_for: Duration::from_secs(125),
        }));
        assert!(commit.contains("committing for 2m05s"), "{commit:?}");
        let idle = now(None);
        assert!(
            idle.contains("idle"),
            "a writer with no work is idle: {idle:?}"
        );
    }

    #[test]
    fn the_commit_line_says_when_a_target_commits_and_how_the_last_one_went() {
        let commit_line = |writer: Writer| {
            let activity = Snapshot {
                writer,
                ..Snapshot::default()
            };
            let text = activity_screen(&mut App::default(), &activity);
            text.lines()
                .find(|line| line.contains("Commit "))
                .map(str::to_string)
        };
        assert_eq!(commit_line(Writer::default()), None, "a file has no commit");

        let per_table = Writer {
            commits: Commits::PerTable,
            ..Writer::default()
        };
        let before_any = commit_line(per_table);
        assert!(
            before_any
                .as_deref()
                .is_some_and(|line| line.contains("none yet")),
            "a target that commits per table says none has yet: {before_any:?}"
        );
        let committed = Writer {
            last_commit: Some(LastCommit {
                ended_ago: Duration::from_secs(12),
                took: Duration::from_millis(400),
            }),
            commits_waiting: 2,
            ..per_table
        };
        let line = commit_line(committed).expect("a commit line");
        for expected in ["last one 12s ago", "took 0.4s"] {
            assert!(line.contains(expected), "{expected} in {line:?}");
        }
        let text = activity_screen(
            &mut App::default(),
            &Snapshot {
                writer: committed,
                ..Snapshot::default()
            },
        );
        assert!(
            line_with(&text, "Pending").contains("2 commits wait for room in the queue"),
            "{text}"
        );
        let at_the_end = Writer {
            commits: Commits::AtTheEnd,
            ..Writer::default()
        };
        let end_only = commit_line(at_the_end);
        assert!(
            end_only
                .as_deref()
                .is_some_and(|line| line.contains("once, when the run ends")),
            "a target that commits once says when: {end_only:?}"
        );
    }

    #[test]
    fn the_writes_section_lists_the_tables_whose_rows_wait_for_the_writer() {
        // Users' 1,000,000 rows all landed, and orders' 234,567 have 200,000 so far.
        let activity = Snapshot {
            landed: vec![1_000_000, 200_000, 0, 0],
            ..Snapshot::default()
        };
        let text = activity_screen(&mut App::default(), &activity);

        let header = text
            .lines()
            .find(|line| line.contains("Table") && line.contains("Waiting"))
            .unwrap_or_else(|| panic!("a header for the tables: {text}"));
        assert!(header.contains("Written"), "{header:?}");
        let orders = line_with(&text, "orders");
        for expected in ["200,000", "34,567"] {
            assert!(orders.contains(expected), "{expected} in {orders:?}");
        }
        assert!(!text.contains("users"), "users has nothing waiting: {text}");
    }

    #[test]
    fn a_short_screen_leaves_out_the_slowest_finished_to_keep_room_for_the_queries() {
        let activity = Snapshot {
            in_flight: (0..8)
                .map(|chunk| flight(1, chunk, 8, QueryState::Running, 5, 100))
                .collect(),
            slowest: vec![Finished {
                sampler: SamplerId::new(3),
                chunk: 0,
                of: 2,
                took: Duration::from_secs(540),
                rows: 12,
            }],
            ..Snapshot::default()
        };
        let short = activity_screen_of(&mut App::default(), 80, 24, &activity);
        assert!(!short.contains("Slowest finished"), "{short}");
        let shown = short
            .lines()
            .filter(|line| line.contains("orders ("))
            .count();
        assert!(shown >= 3, "{shown} queries fit: {short}");

        let tall = activity_screen_of(&mut App::default(), 80, 50, &activity);
        assert!(tall.contains("Slowest finished"), "{tall}");
    }

    #[test]
    fn with_nothing_waiting_the_writes_section_says_so() {
        let activity = Snapshot {
            landed: vec![1_000_000, 234_567, 0, 0],
            ..Snapshot::default()
        };
        let text = activity_screen(&mut App::default(), &activity);

        assert!(text.contains("Nothing waits for the writer"), "{text}");
    }

    #[test]
    fn typing_narrows_the_tables_the_writer_has_rows_for() {
        let activity = Snapshot {
            landed: vec![0, 0, 0, 0],
            ..Snapshot::default()
        };
        let mut app = App::default();
        for letter in "ord".chars() {
            press(&mut app, KeyCode::Char(letter), 3);
        }
        let text = activity_screen(&mut app, &activity);

        let orders = line_with(&text, "orders");
        assert!(orders.contains("234,567"), "orders still waits: {orders:?}");
        assert!(!text.contains("users"), "users doesn't match: {text}");
    }

    #[test]
    fn a_long_list_of_waiting_tables_is_cut_to_fit_and_says_how_many_it_left_out() {
        let tables: Vec<TableInfo> = (0..30)
            .map(|number| table(&format!("table_{number}"), &[number], &[], &[]))
            .collect();
        let model = Model {
            samplers: (0..30)
                .map(|number| info(&format!("table_{number}"), "sampler", &[]))
                .collect(),
            tables,
            cycles: Vec::new(),
        };
        let progress: Vec<SamplerProgress> =
            (0..30).map(|_| sampler(State::Running, 1, 0, 10)).collect();
        let activity = Snapshot {
            landed: vec![0; 30],
            ..Snapshot::default()
        };
        let text = draw_with(
            &mut App::default(),
            120,
            20,
            false,
            &model,
            &progress,
            &activity,
        );

        assert!(text.contains("table_0"), "{text}");
        assert!(text.contains("more"), "it says it left some out: {text}");
        assert!(!text.contains("table_29"), "{text}");
    }

    #[test]
    fn every_phase_has_its_own_words() {
        let phase = |phase| {
            let activity = Snapshot {
                phase,
                ..Snapshot::default()
            };
            let text = activity_screen(&mut App::default(), &activity);
            line_with(&text, "Phase").to_string()
        };
        assert!(phase(Phase::Starting).contains("starting"));
        assert!(phase(Phase::ReadingKeys).contains("reading primary keys"));
        let counted = |phase| {
            let activity = Snapshot {
                phase,
                steps: Steps {
                    done: 645,
                    of: 1743,
                },
                ..Snapshot::default()
            };
            let text = activity_screen(&mut App::default(), &activity);
            line_with(&text, "Phase").to_string()
        };
        assert!(
            counted(Phase::ReadingDefinitions)
                .contains("reading table definitions from the source: 645 of 1743"),
            "a long read shows how far it got"
        );
        assert!(
            counted(Phase::PreparingTables)
                .contains("preparing the target's tables: 645 of 1743 statements run"),
            "so do the statements that create or empty the tables"
        );
        assert!(phase(Phase::Extracting).contains("extracting"));
        assert!(
            phase(Phase::Finishing).contains("finishing"),
            "it is the writer emptying its queue, and a target committing"
        );
        assert_eq!(
            phase(Phase::Finished).trim(),
            "Phase   finished",
            "a run that is over says nothing about a writer still at work"
        );
    }

    #[test]
    fn the_activity_tab_lists_the_slowest_finished_queries() {
        let activity = Snapshot {
            finished: 3,
            slowest: vec![
                Finished {
                    sampler: SamplerId::new(3),
                    chunk: 0,
                    of: 2,
                    took: Duration::from_secs(540),
                    rows: 12,
                },
                Finished {
                    sampler: SamplerId::new(0),
                    chunk: 1,
                    of: 2,
                    took: Duration::from_secs(7),
                    rows: 4_000,
                },
            ],
            ..Snapshot::default()
        };
        let text = activity_screen(&mut App::default(), &activity);

        assert!(text.contains("Slowest finished"), "{text}");
        let slowest = line_with(&text, "invoices");
        for expected in ["1/2", "9m00s", "12"] {
            assert!(slowest.contains(expected), "{expected} in {slowest:?}");
        }
        assert!(
            text.find("invoices") < text.find("users"),
            "slowest first: {text}"
        );
    }

    #[test]
    fn typing_narrows_the_activity_to_the_matching_tables() {
        let activity = Snapshot {
            in_flight: vec![
                flight(1, 0, 1, QueryState::Running, 30, 0),
                flight(0, 0, 1, QueryState::Running, 20, 0),
            ],
            ..Snapshot::default()
        };
        let mut app = App::default();
        for letter in "ord".chars() {
            press(&mut app, KeyCode::Char(letter), 3);
        }
        let text = activity_screen(&mut app, &activity);

        assert!(text.contains("orders"), "{text}");
        assert!(!text.contains("users"), "{text}");
        assert!(text.contains("1 of 2"), "{text}");
    }

    #[test]
    fn an_idle_activity_tab_says_no_query_runs() {
        let text = activity_screen(&mut App::default(), &Snapshot::default());
        assert!(text.contains("No queries in flight"), "{text}");
    }
}
