//! How a table is doing, as the screen tells it: a glyph, a color and the tab it belongs under.

use ratatui::style::Color;

use super::model::TableInfo;
use crate::progress::board::Summary;

/// How a table is doing, from its samplers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Done,
    Running,
    /// Running, in a group of tables that depend on each other and so run in rounds.
    Cycling,
    Waiting,
    /// Nothing to extract: other tables pull rows in, but no sampler asks for any.
    Empty,
}

impl Status {
    pub fn of(table: &TableInfo, summary: &Summary) -> Self {
        if table.samplers.is_empty() {
            Self::Empty
        } else if summary.done == summary.samplers {
            Self::Done
        } else if summary.running > 0 || summary.done > 0 {
            if table.cycle.is_some() {
                Self::Cycling
            } else {
                Self::Running
            }
        } else {
            Self::Waiting
        }
    }

    pub fn glyph(self) -> char {
        match self {
            Self::Done => '✓',
            Self::Running => '▶',
            Self::Cycling => '↻',
            Self::Waiting => '·',
            Self::Empty => '—',
        }
    }

    pub fn color(self) -> Color {
        match self {
            Self::Done => Color::Green,
            Self::Running => Color::Yellow,
            Self::Cycling => Color::Cyan,
            Self::Waiting | Self::Empty => Color::DarkGray,
        }
    }
}
