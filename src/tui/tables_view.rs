//! The Running, Waiting and Done tabs: a list of tables, and the sidebar of the selected one.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, Wrap};

use super::app::App;
use super::format::{bar, percent, thousands};
use super::model::{SamplerInfo, TableInfo};
use super::status::Status;
use super::view::Report;
use crate::progress::board::{SamplerProgress, State, Summary};

/// Below this many columns the sidebar replaces the list instead of sitting beside it.
const WIDE: u16 = 80;
const TABLE_BAR: usize = 22;
const SIDEBAR_BAR: usize = 16;

/// Draws the tables of the current tab, `shown` by index into `Model::tables`, and the sidebar of
/// the `selected` one when it is open: beside the list, or instead of it on a narrow screen.
pub(super) fn draw(
    frame: &mut Frame,
    area: Rect,
    app: &mut App,
    report: &Report,
    shown: &[usize],
    selected: usize,
) {
    let chosen = shown.get(selected).map(|&at| &report.model.tables[at]);
    match chosen {
        Some(table) if app.is_open() && frame.area().width < WIDE => {
            draw_sidebar(frame, area, report, table);
        }
        Some(table) if app.is_open() => {
            let [list, side] =
                Layout::horizontal([Constraint::Percentage(60), Constraint::Percentage(40)])
                    .areas(area);
            draw_list(frame, list, app, report, shown);
            draw_sidebar(frame, side, report, table);
        }
        Some(_) | None if shown.is_empty() => {
            frame.render_widget(
                Paragraph::new(" No tables here.").style(Style::new().fg(Color::DarkGray)),
                area,
            );
        }
        Some(_) | None => draw_list(frame, area, app, report, shown),
    }
}

fn draw_list(frame: &mut Frame, area: Rect, app: &mut App, report: &Report, shown: &[usize]) {
    let header = Row::new(["Table", "Progress", "%", "Rows", "Samplers"])
        .style(Style::new().add_modifier(Modifier::BOLD));
    let mut rows: Vec<Row> = Vec::with_capacity(shown.len());
    for &at in shown {
        let table = &report.model.tables[at];
        let summary = Summary::of(report.progress, &table.samplers);
        let status = Status::of(table, &summary);
        let name = match table.cycle {
            Some(cycle) => format!(
                "{} {} (cycle {})",
                status.glyph(),
                table.name,
                cycle.index() + 1
            ),
            None => format!("{} {}", status.glyph(), table.name),
        };
        let fraction = summary.fraction.unwrap_or(0.0);
        let measure = match (status, summary.fraction) {
            (Status::Cycling, _) => format!("round {}", round_of(report, table)),
            (_, Some(fraction)) => format!("{:>3}%", percent(fraction)),
            (_, None) => "—".to_string(),
        };
        rows.push(
            Row::new([
                Cell::from(name),
                Cell::from(bar(fraction, TABLE_BAR)),
                Cell::from(measure),
                Cell::from(thousands(summary.written)),
                Cell::from(format!("{}/{}", summary.done, summary.samplers)),
            ])
            .style(Style::new().fg(status.color())),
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
        round = round.max(report.progress[index.index()].round);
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
            cycle.index() + 1,
            relatives(report, &report.model.cycles[cycle.index()])
        )));
    }
    lines.push(Line::from(""));
    for &index in &table.samplers {
        let progress = &report.progress[index.index()];
        let info = &report.model.samplers[index.index()];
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
