//! Draws the display from the app's state and a snapshot of the run.

use std::time::Duration;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, Wrap};

use super::app::{App, View};
use super::entry::{Entry, Kind};
use super::model::{Model, SamplerInfo, TableInfo};
use super::status::Status;
use super::tab::Tab;
use crate::activity::{Busy, Commits, InFlight, Phase, QueryState, Snapshot, Work, Writer};
use crate::board::{SamplerProgress, State, Summary};
use crate::heartbeat::format_duration;
use crate::plan::summarize_cycles;

/// Below this many columns the sidebar replaces the list instead of sitting beside it.
const WIDE: u16 = 80;
const TOTAL_BAR: usize = 30;
const TABLE_BAR: usize = 22;
const SIDEBAR_BAR: usize = 16;
/// From this many columns, Reads and Writes sit side by side; below it, one above the other.
const SIDE_BY_SIDE: u16 = 120;
/// How many lines the Writes section gets when it sits below Reads.
const WRITES_BELOW: u16 = 10;
/// Lines Reads keeps for its title and its counts, and the blank one after them.
const READS_SUMMARY: u16 = 4;
/// How many queries Reads shows before it makes room for the slowest finished.
const QUERY_ROWS: u16 = 4;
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
    draw_tabs(frame, tabs, app.tab(), app.view(), report);
    // The Activity tab filters queries, and every other tab filters tables.
    let (matched, total) = if app.tab() == Tab::Activity {
        (
            matching_queries(app, report).len(),
            report.activity.in_flight.len(),
        )
    } else {
        let matched = shown
            .iter()
            .filter(|entry| entry.kind == Kind::Match)
            .count();
        (matched, model.tables.len())
    };
    let filter_line = format!(" Filter: {}█   {matched} of {total}", app.filter());
    frame.render_widget(Paragraph::new(filter_line), filter);
    frame.render_widget(
        Paragraph::new(if report.finished { HELP_FINISHED } else { HELP })
            .style(Style::new().fg(Color::DarkGray)),
        footer,
    );

    if app.tab() == Tab::Activity {
        draw_activity(frame, body, app, report);
        return;
    }
    let chosen = shown.get(selected).map(|row| &model.tables[row.table]);
    match chosen {
        Some(table) if app.is_open() && frame.area().width < WIDE => {
            draw_sidebar(frame, body, report, table);
        }
        Some(table) if app.is_open() => {
            let [list, side] =
                Layout::horizontal([Constraint::Percentage(60), Constraint::Percentage(40)])
                    .areas(body);
            draw_list(frame, list, app, report, &shown);
            draw_sidebar(frame, side, report, table);
        }
        Some(_) | None if shown.is_empty() => {
            frame.render_widget(
                Paragraph::new(" No tables here.").style(Style::new().fg(Color::DarkGray)),
                body,
            );
        }
        Some(_) | None => draw_list(frame, body, app, report, &shown),
    }
}

/// Returns the queries in flight whose table has the typed filter in its name, ignoring case:
/// the ones that run first, then the ones that wait for a connection, each oldest first.
#[must_use]
fn matching_queries<'report>(app: &App, report: &'report Report) -> Vec<&'report InFlight> {
    let needle = app.filter().to_lowercase();
    let mut queries: Vec<&InFlight> = report
        .activity
        .in_flight
        .iter()
        .filter(|query| matches(table_of(report, query.sampler), &needle))
        .collect();
    // The snapshot is oldest first, and the sort keeps that within each group.
    queries.sort_by_key(|query| query.state == QueryState::Queued);
    queries
}

/// Returns whether `name` has `needle`, which is lowercase, in it, ignoring case.
#[must_use]
fn matches(name: &str, needle: &str) -> bool {
    needle.is_empty() || name.to_lowercase().contains(needle)
}

/// Returns the name of the table sampler `sampler` reads.
#[must_use]
fn table_of<'report>(report: &'report Report, sampler: usize) -> &'report str {
    report
        .model
        .samplers
        .get(sampler)
        .map_or("?", |info| info.table.as_str())
}

/// Returns the marker and the colour that show a query's state.
#[must_use]
fn marker_of(state: QueryState) -> (char, Color) {
    match state {
        QueryState::Running => ('●', Color::Yellow),
        QueryState::Queued => ('○', Color::DarkGray),
        QueryState::Blocked => ('■', Color::Magenta),
    }
}

/// Describes what the run as a whole is doing.
#[must_use]
fn phase_words(phase: Phase) -> &'static str {
    match phase {
        Phase::Starting => "starting",
        Phase::ReadingKeys => "reading primary keys",
        Phase::Extracting => "extracting",
        Phase::Finishing => "finishing: the writer empties its queue, and a target commits",
    }
}

/// Draws what the run is doing right now: its phase, then what it reads and what it writes, side
/// by side when the screen is wide enough and one above the other when it isn't.
fn draw_activity(frame: &mut Frame, area: Rect, app: &App, report: &Report) {
    let [phase, body] = Layout::vertical([Constraint::Length(2), Constraint::Min(4)]).areas(area);
    frame.render_widget(
        Paragraph::new(format!(" Phase   {}", phase_words(report.activity.phase))),
        phase,
    );
    if area.width >= SIDE_BY_SIDE {
        let [reads, writes] = Layout::horizontal([Constraint::Min(60), Constraint::Length(58)])
            .spacing(2)
            .areas(body);
        draw_reads(frame, reads, app, report);
        draw_writes(frame, writes, app, report);
    } else {
        let writes_height = WRITES_BELOW.min(body.height / 2);
        let [reads, writes] =
            Layout::vertical([Constraint::Min(4), Constraint::Length(writes_height)]).areas(body);
        draw_reads(frame, reads, app, report);
        draw_writes(frame, writes, app, report);
    }
}

/// Draws the queries: how many are in each state, the ones in flight that match the filter, and
/// the slowest that finished.
fn draw_reads(frame: &mut Frame, area: Rect, app: &App, report: &Report) {
    let activity = report.activity;
    let count = |state| {
        activity
            .in_flight
            .iter()
            .filter(|query| query.state == state)
            .count()
    };
    let marker = |state| marker_of(state).0;
    let lines = vec![
        Line::styled(" Reads", Style::new().add_modifier(Modifier::BOLD)),
        Line::from(format!(
            " {} {} running · {} {} waiting for a connection",
            marker(QueryState::Running),
            count(QueryState::Running),
            marker(QueryState::Queued),
            count(QueryState::Queued),
        )),
        Line::from(format!(
            " {} {} waiting for the writer · {} finished",
            marker(QueryState::Blocked),
            count(QueryState::Blocked),
            thousands(activity.finished)
        )),
    ];
    // The queries come first: the slowest finished only get what is left once they have their
    // header and a few rows.
    let room = area.height.saturating_sub(READS_SUMMARY + 1 + QUERY_ROWS);
    let slowest_height = if activity.slowest.is_empty() || room < 2 {
        0
    } else {
        (activity.slowest.len() as u16 + 1).min(room)
    };
    let [summary, queries, slowest] = Layout::vertical([
        Constraint::Length(READS_SUMMARY),
        Constraint::Min(2),
        Constraint::Length(slowest_height),
    ])
    .areas(area);
    frame.render_widget(Paragraph::new(lines), summary);
    draw_queries(frame, queries, app, report);
    if slowest_height > 0 {
        let mut lines = vec![Line::styled(
            " Slowest finished",
            Style::new().add_modifier(Modifier::BOLD),
        )];
        for done in &activity.slowest {
            lines.push(Line::from(format!(
                " {:<26} {:>3}/{:<3} {:>7}  {} rows",
                table_of(report, done.sampler),
                done.chunk + 1,
                done.of,
                format_duration(done.took),
                thousands(done.rows)
            )));
        }
        frame.render_widget(Paragraph::new(lines), slowest);
    }
}

/// Draws the writer: what it does now, its queue, what it wrote and how its commits go, then the
/// tables it still has rows for.
fn draw_writes(frame: &mut Frame, area: Rect, app: &App, report: &Report) {
    let lines = writes_lines(report);
    let height = lines.len() as u16 + 1;
    let [summary, tables] =
        Layout::vertical([Constraint::Length(height), Constraint::Min(0)]).areas(area);
    frame.render_widget(Paragraph::new(lines), summary);
    draw_backlog(frame, tables, app, report);
}

/// Returns the lines that say what the writer is doing: a title, then what it does now, how full
/// its queue is, what it wrote, and, for a target, its commits.
#[must_use]
fn writes_lines(report: &Report) -> Vec<Line<'static>> {
    let activity = report.activity;
    let writer = &activity.writer;
    let now = match writer.busy {
        None => "idle".to_string(),
        Some(Busy {
            work: Work::Statement { sampler },
            running_for,
        }) => format!(
            "{} · running a statement for {}",
            table_of(report, sampler),
            format_duration(running_for)
        ),
        Some(Busy {
            work: Work::Prepare,
            running_for,
        }) => format!(
            "making the tables ready for {}",
            format_duration(running_for)
        ),
        Some(Busy {
            work: Work::Commit,
            running_for,
        }) => format!("committing for {}", format_duration(running_for)),
    };
    let full = writer.capacity > 0 && writer.waiting >= writer.capacity;
    let mut queue = format!(
        " Queue    {}/{} statements",
        writer.waiting, writer.capacity
    );
    if full {
        queue.push_str(" · the queries wait for it");
    }
    let rows: u64 = activity.landed.iter().sum();
    let mut lines = vec![
        Line::styled(" Writes", Style::new().add_modifier(Modifier::BOLD)),
        Line::from(format!(" Now      {now}")),
        if full {
            Line::styled(queue, Style::new().fg(Color::Magenta))
        } else {
            Line::from(queue)
        },
        Line::from(format!(
            " Written  {} statements · {} rows",
            thousands(writer.written),
            thousands(rows)
        )),
    ];
    if let Some(commit) = commit_words(writer) {
        lines.push(Line::from(format!(" Commit   {commit}")));
    }
    if writer.commits == Commits::PerTable && writer.commits_waiting > 0 {
        lines.push(Line::from(format!(
            " Pending  {} commits wait for room in the queue",
            writer.commits_waiting
        )));
    }
    lines
}

/// Says how the writer's commits go, or nothing when it has none.
#[must_use]
fn commit_words(writer: &Writer) -> Option<String> {
    match writer.commits {
        Commits::Never => None,
        Commits::AtTheEnd => Some(match writer.last_commit {
            Some(last) => format!("done, took {}", short_time(last.took)),
            None => "once, when the run ends".to_string(),
        }),
        Commits::PerTable => Some(match writer.last_commit {
            Some(last) => format!(
                "last one {} ago, took {}",
                format_duration(last.ended_ago),
                short_time(last.took)
            ),
            None => "none yet".to_string(),
        }),
    }
}

/// Writes `duration` with a tenth of a second under ten seconds, which a commit often takes, and
/// as [`format_duration`] does after that.
#[must_use]
fn short_time(duration: Duration) -> String {
    if duration < Duration::from_secs(10) {
        format!("{:.1}s", duration.as_secs_f64())
    } else {
        format_duration(duration)
    }
}

/// A table the writer still has rows for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Backlog<'report> {
    table: &'report str,
    /// Rows the writer ran.
    written: u64,
    /// Rows the queries handed over that the writer hasn't run.
    waiting: u64,
    /// Whether the writer runs one of its statements right now.
    current: bool,
}

/// Returns the tables whose name has the typed filter in it and that have rows waiting for the
/// writer, in the plan's order. A table counts only when the activity knows its samplers.
#[must_use]
fn backlog<'report>(app: &App, report: &'report Report) -> Vec<Backlog<'report>> {
    let needle = app.filter().to_lowercase();
    let writing = match report.activity.writer.busy {
        Some(Busy {
            work: Work::Statement { sampler },
            ..
        }) => Some(table_of(report, sampler)),
        Some(Busy {
            work: Work::Prepare | Work::Commit,
            ..
        })
        | None => None,
    };
    let mut tables = Vec::new();
    for table in &report.model.tables {
        if !matches(&table.name, &needle) {
            continue;
        }
        let mut handed_over = 0;
        let mut written = 0;
        for &sampler in &table.samplers {
            let (Some(progress), Some(landed)) = (
                report.progress.get(sampler),
                report.activity.landed.get(sampler),
            ) else {
                continue;
            };
            handed_over += progress.written;
            written += landed;
        }
        let waiting = handed_over.saturating_sub(written);
        if waiting > 0 {
            tables.push(Backlog {
                table: &table.name,
                written,
                waiting,
                current: writing == Some(table.name.as_str()),
            });
        }
    }
    tables
}

/// Draws the tables the writer still has rows for, one per line, and how many it left out when
/// they don't fit.
fn draw_backlog(frame: &mut Frame, area: Rect, app: &App, report: &Report) {
    if area.height == 0 {
        return;
    }
    let tables = backlog(app, report);
    if tables.is_empty() {
        frame.render_widget(
            Paragraph::new(" Nothing waits for the writer.")
                .style(Style::new().fg(Color::DarkGray)),
            area,
        );
        return;
    }
    let header =
        Row::new([" Table", "Written", "Waiting"]).style(Style::new().add_modifier(Modifier::BOLD));
    let room = usize::from(area.height.saturating_sub(1));
    let shown = if tables.len() > room {
        room.saturating_sub(1)
    } else {
        tables.len()
    };
    let mut rows: Vec<Row> = tables[..shown]
        .iter()
        .map(|entry| {
            let style = if entry.current {
                Style::new().add_modifier(Modifier::BOLD)
            } else {
                Style::new()
            };
            Row::new([
                format!(" {}", entry.table),
                thousands(entry.written),
                thousands(entry.waiting),
            ])
            .style(style)
        })
        .collect();
    if shown < tables.len() {
        rows.push(
            Row::new([format!(" … {} more", tables.len() - shown)])
                .style(Style::new().fg(Color::DarkGray)),
        );
    }
    let widths = [
        Constraint::Min(12),
        Constraint::Length(12),
        Constraint::Length(12),
    ];
    frame.render_widget(Table::new(rows, widths).header(header), area);
}

/// Draws the queries in flight that match the filter, one per line.
fn draw_queries(frame: &mut Frame, area: Rect, app: &App, report: &Report) {
    let queries = matching_queries(app, report);
    if queries.is_empty() {
        let words = if report.activity.in_flight.is_empty() {
            " No queries in flight."
        } else {
            " No query matches the filter."
        };
        frame.render_widget(
            Paragraph::new(words).style(Style::new().fg(Color::DarkGray)),
            area,
        );
        return;
    }
    let header = Row::new([" Table (chunk/of)", "For", "Rows"])
        .style(Style::new().add_modifier(Modifier::BOLD));
    let mut rows: Vec<Row> = Vec::with_capacity(queries.len());
    for query in queries {
        let (marker, color) = marker_of(query.state);
        let received = if query.rows == 0 {
            "—".to_string()
        } else {
            thousands(query.rows)
        };
        rows.push(
            Row::new([
                format!(
                    " {marker} {} ({}/{})",
                    table_of(report, query.sampler),
                    query.chunk + 1,
                    query.of
                ),
                format_duration(query.age),
                received,
            ])
            .style(Style::new().fg(color)),
        );
    }
    let widths = [
        Constraint::Min(12),
        Constraint::Length(9),
        Constraint::Length(14),
    ];
    frame.render_widget(Table::new(rows, widths).header(header), area);
}

/// Draws one label per tab with the number of tables under it, the current one in brackets, and
/// the layout on the right.
fn draw_tabs(frame: &mut Frame, area: Rect, current: Tab, view: View, report: &Report) {
    let mut line = String::from(" ");
    for tab in Tab::TABS {
        let count = match tab {
            Tab::Activity => report.activity.in_flight.len(),
            Tab::All | Tab::Running | Tab::Waiting | Tab::Done | Tab::Cycles => {
                tab.count(report.model, report.progress)
            }
        };
        if tab == current {
            line.push_str(&format!("[{} {count}]  ", tab.label()));
        } else {
            line.push_str(&format!("{} {count}  ", tab.label()));
        }
    }
    frame.render_widget(Paragraph::new(line.trim_end().to_string()), area);
    let layout = match view {
        View::Tree => "view: tree (ctrl+t) ",
        View::List => "view: list (ctrl+t) ",
    };
    frame.render_widget(
        Paragraph::new(layout)
            .alignment(Alignment::Right)
            .style(Style::new().fg(Color::DarkGray)),
        area,
    );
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

fn draw_list(frame: &mut Frame, area: Rect, app: &mut App, report: &Report, shown: &[Entry]) {
    let header = Row::new(["Table", "Progress", "%", "Rows", "Samplers"])
        .style(Style::new().add_modifier(Modifier::BOLD));
    let mut rows: Vec<Row> = Vec::with_capacity(shown.len());
    for entry in shown {
        let table = &report.model.tables[entry.table];
        let summary = Summary::of(report.progress, &table.samplers);
        let status = Status::of(table, &summary);
        let name = match table.cycle {
            Some(cycle) => format!(
                "{}{} {} (cycle {})",
                entry.prefix,
                status.glyph(),
                table.name,
                cycle + 1
            ),
            None => format!("{}{} {}", entry.prefix, status.glyph(), table.name),
        };
        if entry.kind == Kind::Repeat {
            rows.push(
                Row::new([format!("{name} ⤴ listed above")])
                    .style(Style::new().fg(Color::DarkGray)),
            );
            continue;
        }
        let fraction = summary.fraction.unwrap_or(0.0);
        let measure = match (status, summary.fraction) {
            (Status::Cycling, _) => format!("round {}", round_of(report, table)),
            (_, Some(fraction)) => format!("{:>3}%", percent(fraction)),
            (_, None) => "—".to_string(),
        };
        let mut style = Style::new().fg(status.color());
        if entry.kind == Kind::Context {
            style = style.add_modifier(Modifier::DIM);
        }
        rows.push(
            Row::new([
                Cell::from(name),
                Cell::from(bar(fraction, TABLE_BAR)),
                Cell::from(measure),
                Cell::from(thousands(summary.written)),
                Cell::from(format!("{}/{}", summary.done, summary.samplers)),
            ])
            .style(style),
        );
    }
    let widths = [
        Constraint::Min(12),
        Constraint::Length(TABLE_BAR as u16 + 1),
        Constraint::Length(9),
        Constraint::Length(13),
        Constraint::Length(9),
    ];
    let table = Table::new(rows, widths)
        .header(header)
        .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED));
    frame.render_stateful_widget(table, area, app.table_mut());
}

/// The highest cycle round among the table's samplers.
fn round_of(report: &Report, table: &TableInfo) -> u32 {
    let mut round = 0;
    for &index in &table.samplers {
        round = round.max(report.progress[index].round);
    }
    round
}

/// Returns whether every sampler of the table named `name` is done, or it has none.
fn table_done(report: &Report, name: &str) -> bool {
    match report.model.tables.iter().find(|table| table.name == name) {
        Some(table) => {
            let summary = Summary::of(report.progress, &table.samplers);
            summary.done == summary.samplers
        }
        None => true,
    }
}

fn draw_sidebar(frame: &mut Frame, area: Rect, report: &Report, table: &TableInfo) {
    let summary = Summary::of(report.progress, &table.samplers);
    let fraction = summary.fraction.unwrap_or(0.0);
    let mut lines: Vec<Line> = vec![
        Line::from(format!(
            "{} {:>3}%",
            bar(fraction, SIDEBAR_BAR),
            percent(fraction)
        )),
        Line::from(format!(
            "{} rows · {}/{} samplers done",
            thousands(summary.written),
            summary.done,
            summary.samplers
        )),
        Line::from(format!("parents: {}", relatives(report, &table.parents))),
        Line::from(format!("children: {}", names_or_none(&table.children))),
    ];
    if let Some(cycle) = table.cycle {
        lines.push(Line::from(format!(
            "cycle {}: {}",
            cycle + 1,
            relatives(report, &report.model.cycles[cycle])
        )));
    }
    lines.push(Line::from(""));
    for &index in &table.samplers {
        let progress = &report.progress[index];
        let info = &report.model.samplers[index];
        let color = match progress.state {
            State::Done => Color::Green,
            State::Running => Color::Yellow,
            State::Waiting => Color::DarkGray,
        };
        let glyph = match progress.state {
            State::Done => '✓',
            State::Running if table.cycle.is_some() => '↻',
            State::Running => '▶',
            State::Waiting => '·',
        };
        lines.push(Line::styled(
            format!("{glyph} {}", info.origin),
            Style::new().fg(color),
        ));
        lines.extend(sampler_details(report, info, progress));
    }
    let block = Block::new()
        .borders(Borders::ALL)
        .title(format!(" {} ", table.name));
    // Long sampler names wrap instead of being cut off.
    let sidebar = Paragraph::new(lines)
        .block(block)
        .wrap(Wrap { trim: false });
    frame.render_widget(sidebar, area);
}

/// Returns `names` joined, or `none` when there are no names.
fn names_or_none(names: &[String]) -> String {
    if names.is_empty() {
        "none".to_string()
    } else {
        names.join(", ")
    }
}

/// Lists `names` of tables, each marked as done or not.
fn relatives(report: &Report, names: &[String]) -> String {
    if names.is_empty() {
        return "none".to_string();
    }
    let mut marked: Vec<String> = Vec::with_capacity(names.len());
    for name in names {
        let mark = if table_done(report, name) {
            '✓'
        } else {
            '·'
        };
        marked.push(format!("{name} {mark}"));
    }
    marked.join("  ")
}

/// The lines under a sampler: what it waits on, or how far it got.
fn sampler_details(
    report: &Report,
    info: &SamplerInfo,
    progress: &SamplerProgress,
) -> Vec<Line<'static>> {
    if progress.state == State::Waiting {
        let mut pending: Vec<&str> = Vec::new();
        for name in &info.waits_on {
            if !table_done(report, name) {
                pending.push(name);
            }
        }
        let waiting = if pending.is_empty() {
            "  waiting to start".to_string()
        } else {
            format!("  waiting on {}", pending.join(", "))
        };
        return vec![Line::from(waiting)];
    }
    let round = if progress.round > 0 {
        format!(" · round {}", progress.round)
    } else {
        String::new()
    };
    vec![
        Line::from(format!(
            "  {} {:>3}%  {}/{} q{round}",
            bar(progress.fraction(), SIDEBAR_BAR),
            percent(progress.fraction()),
            progress.queries_done,
            progress.queries,
        )),
        Line::from(format!(
            "  {} returned · {} written",
            thousands(progress.returned),
            thousands(progress.written)
        )),
    ]
}

/// Returns `fraction` as a whole number of percent.
fn percent(fraction: f64) -> u64 {
    (fraction * 100.0).round() as u64
}

/// Returns a bar `width` cells wide, filled for `fraction` of it.
fn bar(fraction: f64, width: usize) -> String {
    let filled = (fraction.clamp(0.0, 1.0) * width as f64).round() as usize;
    format!("{}{}", "█".repeat(filled), "░".repeat(width - filled))
}

/// Returns `number` with a comma between each group of three digits.
fn thousands(number: u64) -> String {
    let digits = number.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (position, digit) in digits.chars().enumerate() {
        if position > 0 && (digits.len() - position).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// Returns `elapsed` as hours, minutes and seconds.
fn clock(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3_600,
        seconds / 60 % 60,
        seconds % 60
    )
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::*;
    use crate::activity::{Commits, Finished, InFlight, LastCommit, Phase, QueryState, Writer};
    use crate::board::State;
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
            samplers: samplers.to_vec(),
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
        model.tables[1].cycle = Some(0);
        model.tables[2].cycle = Some(0);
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

    /// An app showing the flat list, where each table is on its own line whatever its parents.
    fn list_app() -> App {
        let mut app = App::default();
        app.on_key(
            KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
            3,
            Instant::now(),
        );
        app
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
    fn the_tab_row_counts_the_tables_of_each_tab_and_marks_the_current_one() {
        let text = screen(&mut App::default(), 100, 24);
        assert!(
            text.contains("[All 3]  Running 1  Waiting 1  Done 1  Cycles 0"),
            "{text}"
        );

        let mut app = App::default();
        press(&mut app, KeyCode::Tab, 3);
        let text = screen(&mut app, 100, 24);
        assert!(
            text.contains("All 3  [Running 1]  Waiting 1"),
            "the mark moves: {text}"
        );

        let text = screen_with_cycle(&mut App::default(), 100, 24);
        assert!(text.contains("Cycles 2"), "{text}");
    }

    #[test]
    fn the_list_shows_only_the_tables_of_the_current_tab() {
        let mut app = list_app();
        press(&mut app, KeyCode::Tab, 3);
        press(&mut app, KeyCode::Tab, 1);
        let text = screen(&mut app, 100, 24);
        assert!(text.contains("[Waiting 1]"), "{text}");
        assert!(text.contains("1 of 3"), "{text}");
        assert!(text.contains("invoices"), "{text}");
        assert!(!text.contains("users"), "{text}");
        assert!(!text.contains("orders"), "{text}");
    }

    #[test]
    fn a_tab_with_no_tables_says_so() {
        let mut app = App::default();
        for _ in 0..4 {
            press(&mut app, KeyCode::Tab, 0);
        }
        let text = screen(&mut app, 100, 24);
        assert!(text.contains("[Cycles 0]"), "{text}");
        assert!(text.contains("No tables here."), "{text}");
    }

    #[test]
    fn the_tree_draws_each_table_under_the_one_it_takes_rows_from() {
        let text = screen(&mut App::default(), 100, 24);
        assert!(text.contains("view: tree"), "{text}");
        let line = |name: &str| {
            text.lines()
                .find(|line| line.contains(name))
                .unwrap_or_else(|| panic!("no line for {name}: {text}"))
        };
        assert!(line("users").contains("✓ users"), "{text}");
        assert!(line("orders").contains("└─ ▶ orders"), "{text}");
        assert!(line("invoices").contains("   └─ · invoices"), "{text}");
    }

    #[test]
    fn ctrl_t_swaps_the_tree_for_the_list_and_back() {
        let mut app = list_app();
        let text = screen(&mut app, 100, 24);
        assert!(text.contains("view: list"), "{text}");
        assert!(!text.contains("└─ "), "no branches in the list: {text}");

        app.on_key(
            KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
            3,
            Instant::now(),
        );
        let text = screen(&mut app, 100, 24);
        assert!(text.contains("view: tree"), "{text}");
    }

    #[test]
    fn the_tree_keeps_the_parents_of_a_match_but_counts_only_the_matches() {
        let mut app = App::default();
        press(&mut app, KeyCode::Tab, 3);
        press(&mut app, KeyCode::Tab, 1);
        let text = screen(&mut app, 100, 24);
        assert!(text.contains("[Waiting 1]"), "{text}");
        assert!(text.contains("1 of 3"), "only invoices waits: {text}");
        for name in ["users", "orders", "invoices"] {
            assert!(text.contains(name), "{name} is in the way to it: {text}");
        }
    }

    #[test]
    fn a_table_with_two_parents_points_back_to_where_it_is_listed() {
        let (mut model, progress) = run();
        model.tables[2].parents.push("users".to_string());
        model.tables[0].children.push("invoices".to_string());
        let text = draw_text(&mut App::default(), 100, 24, false, &model, &progress);
        let lines: Vec<&str> = text.lines().filter(|l| l.contains("invoices")).collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(!lines[0].contains("above"), "{text}");
        assert!(lines[1].contains("└─ · invoices ⤴ listed above"), "{text}");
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
        let text = screen_with_cycle(&mut App::default(), 100, 24);
        let line = |name: &str| {
            text.lines()
                .find(|line| line.contains(name))
                .unwrap_or_else(|| panic!("no line for {name}: {text}"))
        };
        assert!(line("orders").contains("cycle 1"), "{text}");
        assert!(line("invoices").contains("cycle 1"), "{text}");
        assert!(!line("users").contains("cycle"), "{text}");
    }

    #[test]
    fn the_sidebar_lists_the_tables_of_the_cycle() {
        let mut app = App::default();
        press(&mut app, KeyCode::Down, 3);
        press(&mut app, KeyCode::Enter, 3);
        let text = screen_with_cycle(&mut app, 120, 30);
        assert!(text.contains("cycle 1: orders ·  invoices ·"), "{text}");
    }

    #[test]
    fn every_table_shows_its_state_progress_and_rows() {
        let text = screen(&mut App::default(), 100, 24);
        let line = |name: &str| {
            text.lines()
                .find(|line| line.contains(name))
                .unwrap_or_else(|| panic!("no line for {name}: {text}"))
        };
        assert!(
            line("users").contains('✓') && line("users").contains("100%"),
            "{text}"
        );
        assert!(line("users").contains("1,000,000"), "{text}");
        assert!(
            line("orders").contains('▶') && line("orders").contains("25%"),
            "{text}"
        );
        assert!(line("orders").contains("0/2"), "{text}");
        assert!(
            line("invoices").contains('·') && line("invoices").contains("0%"),
            "{text}"
        );
    }

    #[test]
    fn typing_narrows_the_list_to_the_tables_that_match() {
        let mut app = list_app();
        for letter in "ord".chars() {
            press(&mut app, KeyCode::Char(letter), 3);
        }
        let text = screen(&mut app, 100, 24);
        assert!(text.contains("Filter: ord"), "{text}");
        assert!(text.contains("1 of 3"), "{text}");
        assert!(text.contains("orders"), "{text}");
        assert!(!text.contains("invoices"), "{text}");
    }

    #[test]
    fn the_sidebar_shows_each_sampler_of_the_selected_table() {
        let mut app = App::default();
        press(&mut app, KeyCode::Down, 3);
        press(&mut app, KeyCode::Enter, 3);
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
        let mut app = App::default();
        press(&mut app, KeyCode::Down, 3);
        press(&mut app, KeyCode::Down, 3);
        press(&mut app, KeyCode::Enter, 3);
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
        let mut app = App::default();
        press(&mut app, KeyCode::Enter, 3);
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
        let mut app = App::default();
        press(&mut app, KeyCode::Down, 3);
        press(&mut app, KeyCode::Enter, 3);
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
            sampler,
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
        press(app, KeyCode::BackTab, 3);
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
            &mut App::default(),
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
                    work: Work::Statement { sampler: 1 },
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
            work: Work::Statement { sampler: 2 },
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
                sampler: 3,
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
        let mut app = App::default();
        press(&mut app, KeyCode::BackTab, 30);
        let text = draw_with(&mut app, 120, 20, false, &model, &progress, &activity);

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
        assert!(phase(Phase::Extracting).contains("extracting"));
        assert!(
            phase(Phase::Finishing).contains("finishing"),
            "it is the writer emptying its queue, and a target committing"
        );
    }

    #[test]
    fn the_activity_tab_lists_the_slowest_finished_queries() {
        let activity = Snapshot {
            finished: 3,
            slowest: vec![
                Finished {
                    sampler: 3,
                    chunk: 0,
                    of: 2,
                    took: Duration::from_secs(540),
                    rows: 12,
                },
                Finished {
                    sampler: 0,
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

    #[test]
    fn bars_fill_in_proportion_and_never_overflow() {
        assert_eq!(bar(0.0, 10), "░░░░░░░░░░");
        assert_eq!(bar(0.5, 10), "█████░░░░░");
        assert_eq!(bar(1.0, 10), "██████████");
        assert_eq!(bar(7.0, 4), "████", "more than all is all");
        assert_eq!(bar(-1.0, 4), "░░░░", "less than nothing is nothing");
    }

    #[test]
    fn numbers_get_commas_and_the_clock_counts_hours() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_000), "1,000");
        assert_eq!(thousands(1_284_903), "1,284,903");
        assert_eq!(clock(Duration::from_secs(161)), "00:02:41");
        assert_eq!(clock(Duration::from_secs(3_600 * 26 + 5)), "26:00:05");
    }
}
