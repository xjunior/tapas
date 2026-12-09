//! The YAML config: which tables to sample, how their rows depend on each other, and what to write
//! in place of sensitive values.

mod columns;
mod file;
mod limit;
mod load;
mod rules;
mod sampler;
#[cfg(test)]
mod tests;

pub use columns::{ColumnRef, Columns};
pub use load::Config;
pub use rules::{Replacement, Rule, Sanitize, TemplatePart};
pub use sampler::Sampler;
