//! The tabs that narrow the table list by how far each table got.

use super::model::{Model, TableInfo};
use super::status::Status;
use crate::board::{SamplerProgress, Summary};

/// Which tables the list shows, before the typed filter narrows it further.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    All,
    /// Tables being extracted, including the ones in a cycle.
    Running,
    Waiting,
    /// Tables that finished, and the ones with nothing to extract.
    Done,
    /// Tables that depend on themselves or each other, in whatever state.
    Cycles,
}

impl Tab {
    /// Every tab, in the order they are drawn and switched through.
    pub const TABS: [Self; 5] = [
        Self::All,
        Self::Running,
        Self::Waiting,
        Self::Done,
        Self::Cycles,
    ];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Running => "Running",
            Self::Waiting => "Waiting",
            Self::Done => "Done",
            Self::Cycles => "Cycles",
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

    /// Returns whether `table`, in `status`, is listed under this tab.
    #[must_use]
    pub fn includes(self, table: &TableInfo, status: Status) -> bool {
        match self {
            Self::All => true,
            Self::Running => matches!(status, Status::Running | Status::Cycling),
            Self::Waiting => status == Status::Waiting,
            Self::Done => matches!(status, Status::Done | Status::Empty),
            Self::Cycles => table.cycle.is_some(),
        }
    }

    /// Returns how many tables of `model` are listed under this tab.
    #[must_use]
    pub fn count(self, model: &Model, progress: &[SamplerProgress]) -> usize {
        let mut count = 0;
        for table in &model.tables {
            let status = Status::of(table, &Summary::of(progress, &table.samplers));
            if self.includes(table, status) {
                count += 1;
            }
        }
        count
    }
}
