//! Names for a plan's samplers and cycles, by their place in the plan.

/// A sampler, by its place in `Plan::samplers`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SamplerId(usize);

impl SamplerId {
    /// Names the sampler at `index` of `Plan::samplers`.
    #[must_use]
    pub const fn new(index: usize) -> Self {
        Self(index)
    }

    /// Returns its place in `Plan::samplers`, which also indexes anything kept per sampler in
    /// the same order.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0
    }
}

/// A group of tables that depend on each other, by its place in `Plan::cycles`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CycleId(usize);

impl CycleId {
    /// Names the cycle at `index` of `Plan::cycles`.
    #[must_use]
    pub const fn new(index: usize) -> Self {
        Self(index)
    }

    /// Returns its place in `Plan::cycles`.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0
    }
}
