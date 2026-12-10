//! The Activity tab: what the run reads and writes right now.

use std::time::Duration;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Row, Table};

use super::app::App;
use super::format::thousands;
use super::view::Report;
use crate::duration;
use crate::plan::SamplerId;
use crate::progress::activity::{Busy, Commits, InFlight, Phase, QueryState, Steps, Work, Writer};

/// From this many columns, Reads and Writes sit side by side; below it, one above the other.
const SIDE_BY_SIDE: u16 = 120;
/// How many lines the Writes section gets when it sits below Reads.
const WRITES_BELOW: u16 = 10;
/// Lines Reads keeps for its title and its counts, and the blank one after them.
const READS_SUMMARY: u16 = 4;
/// How many queries Reads shows before it makes room for the slowest finished.
const QUERY_ROWS: u16 = 4;

/// Returns the queries in flight whose table has the typed filter in its name, ignoring case:
/// the ones that run first, then the ones that wait for a connection, each oldest first.
#[must_use]
pub(super) fn matching_queries<'report>(
    app: &App,
    report: &'report Report,
) -> Vec<&'report InFlight> {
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
fn table_of<'report>(report: &'report Report, sampler: SamplerId) -> &'report str {
    report
        .model
        .samplers
        .get(sampler.index())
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
fn phase_words(phase: Phase, steps: Steps) -> String {
    let Steps { done, of } = steps;
    match phase {
        Phase::Starting => "starting".to_string(),
        Phase::ReadingDefinitions => {
            format!("reading table definitions from the source: {done} of {of}")
        }
        Phase::PreparingTables => {
            format!("preparing the target's tables: {done} of {of} statements run")
        }
        Phase::ReadingKeys => "reading primary keys".to_string(),
        Phase::Extracting => "extracting".to_string(),
        Phase::Finishing => {
            "finishing: the writer empties its queue, and a target commits".to_string()
        }
        Phase::Finished => "finished".to_string(),
    }
}

/// Draws what the run is doing right now: its phase, then what it reads and what it writes, side
/// by side when the screen is wide enough and one above the other when it isn't.
pub(super) fn draw(frame: &mut Frame, area: Rect, app: &App, report: &Report) {
    let [phase, body] = Layout::vertical([Constraint::Length(2), Constraint::Min(4)]).areas(area);
    frame.render_widget(
        Paragraph::new(format!(
            " Phase   {}",
            phase_words(report.activity.phase, report.activity.steps)
        )),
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
                duration::format(done.took),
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
            duration::format(running_for)
        ),
        Some(Busy {
            work: Work::Prepare,
            running_for,
        }) => format!(
            "making the tables ready for {}",
            duration::format(running_for)
        ),
        Some(Busy {
            work: Work::Commit,
            running_for,
        }) => format!("committing for {}", duration::format(running_for)),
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
                duration::format(last.ended_ago),
                short_time(last.took)
            ),
            None => "none yet".to_string(),
        }),
    }
}

/// Writes `duration` with a tenth of a second under ten seconds, which a commit often takes, and
/// as [`duration::format`] does after that.
#[must_use]
fn short_time(duration: Duration) -> String {
    if duration < Duration::from_secs(10) {
        format!("{:.1}s", duration.as_secs_f64())
    } else {
        duration::format(duration)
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
                report.progress.get(sampler.index()),
                report.activity.landed.get(sampler.index()),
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
                duration::format(query.age),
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
