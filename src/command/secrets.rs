//! Reads the environment variables that the config's encryptions name.

use std::collections::BTreeMap;
use std::env;

use crate::config::{Encryption, Sanitize};
use crate::sanitize::{Missing, Secrets};

/// Returns what the variables that `sanitize`'s encryptions name hold, read from the environment
/// once. A variable that is empty counts as one that isn't set, and `missing` says what an
/// encryption does about it.
pub(super) fn read(sanitize: &Sanitize, missing: Missing) -> Secrets {
    let mut values = BTreeMap::new();
    let variables = sanitize.encryption.values().flat_map(Encryption::variables);
    for variable in variables {
        if let Some(value) = env::var_os(variable)
            && !value.is_empty()
        {
            values.insert(variable.to_string(), value.into_encoded_bytes());
        }
    }
    Secrets::new(values, missing)
}
