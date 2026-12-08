//! The tabs of the screen: the first shows what the run is doing right now, and the others narrow
//! the table list by how far each table got.

use super::model::Model;
use super::status::Status;
use crate::progress::board::{SamplerProgress, Summary};

/// What the body shows: the run's activity, or the tables in one state, before the typed filter
/// narrows it further. The display opens on the first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tab {
    /// Not a list of tables: the queries in flight, and what the writer is doing.
    #[default]
    Activity,
    /// Tables being extracted, including the ones in a cycle.
    Running,
    Waiting,
    /// Tables that finished, and the ones with nothing to extract.
    Done,
}

impl Tab {
    /// Every tab, in the order they are drawn and switched through.
    pub const TABS: [Self; 4] = [Self::Activity, Self::Running, Self::Waiting, Self::Done];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Activity => "Activity",
            Self::Running => "Running",
            Self::Waiting => "Waiting",
            Self::Done => "Done",
        }
    }

    /// The tab after this one, wrapping to the first.
    #[must_use]
    pub fn next(self) -> Self {
        let position = Self::TABS.iter().position(|&tab| tab == self);
        Self::TABS[position.map_or(0, |at| (at + 1) % Self::TABS.len())]
    }

    /// The tab before this one, wrapping to the last.
    #[must_use]
    pub fn previous(self) -> Self {
        let position = Self::TABS.iter().position(|&tab| tab == self);
        Self::TABS[position.map_or(0, |at| (at + Self::TABS.len() - 1) % Self::TABS.len())]
    }

    /// Returns whether a table in `status` is listed under this tab.
    #[must_use]
    pub fn includes(self, status: Status) -> bool {
        match self {
            // It lists queries, not tables.
            Self::Activity => false,
            Self::Running => matches!(status, Status::Running | Status::Cycling),
            Self::Waiting => status == Status::Waiting,
            Self::Done => matches!(status, Status::Done | Status::Empty),
        }
    }

    /// Returns how many tables of `model` are listed under this tab.
    #[must_use]
    pub fn count(self, model: &Model, progress: &[SamplerProgress]) -> usize {
        let mut count = 0;
        for table in &model.tables {
            let status = Status::of(table, &Summary::of(progress, &table.samplers));
            if self.includes(status) {
                count += 1;
            }
        }
        count
    }
}
