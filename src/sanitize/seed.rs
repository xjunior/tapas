//! The seed fake values start from.

use std::hash::{BuildHasher, RandomState};
use std::str::FromStr;
use std::time::SystemTime;

use xxhash_rust::xxh3;

/// Where fake values start from. The same seed turns the same original value into the same fake
/// one, run after run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seed(pub(super) u64);

impl Seed {
    /// Returns a seed no other run shares.
    #[must_use]
    pub fn random() -> Self {
        Self(RandomState::new().hash_one(SystemTime::now()))
    }
}

/// Any text, such as a passphrase from a secret store.
impl FromStr for Seed {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.is_empty() {
            return Err("the seed can't be empty".to_string());
        }
        Ok(Self(xxh3::xxh3_64(text.as_bytes())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_seeds() {
        assert_eq!("a".parse::<Seed>(), "a".parse::<Seed>());
        assert_ne!("a".parse::<Seed>(), "b".parse::<Seed>());
        assert_eq!(
            "".parse::<Seed>(),
            Err("the seed can't be empty".to_string())
        );
        assert_ne!(Seed::random(), Seed::random());
    }
}
