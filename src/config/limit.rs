//! A sampler's `limit`: how many rows it takes and how recent they must be.

use serde::{Deserialize, Deserializer, de};
use serde_yaml_ng::Value;

/// How far a sampler reaches: how many rows it takes and how recent they must be.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Limit {
    /// The most rows to take.
    pub rows: Rows,
    /// Columns `--since` filters on. Rows match when any of them is recent enough. Empty means
    /// no time window.
    pub since: Vec<String>,
}

/// The row count of a [`Limit`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Rows {
    /// Every row.
    #[default]
    All,
    /// No row: the table is named so it counts as reached, and its rows come only from what
    /// references them.
    Empty,
    /// At most this many rows.
    Count(u64),
}

impl<'de> Deserialize<'de> for Limit {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Value::deserialize(deserializer)?
            .try_into()
            .map_err(de::Error::custom)
    }
}

impl TryFrom<Value> for Limit {
    type Error = String;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        const EXPECTED: &str =
            "a limit is a number, `all`, `empty`, or a map of `rows` and `since`";
        let Value::Mapping(mapping) = value else {
            return Rows::try_from(value)
                .map(|rows| Self {
                    rows,
                    since: Vec::new(),
                })
                .map_err(|_| EXPECTED.to_string());
        };
        if mapping.is_empty() {
            return Err(
                "limit needs rows or since; write limit: all to take every row".to_string(),
            );
        }
        let mut limit = Self::default();
        for (key, value) in mapping {
            match key.as_str() {
                Some("rows") => limit.rows = Rows::try_from(value)?,
                Some("since") => limit.since = since_columns(value)?,
                _ => {
                    return Err(format!(
                        "unknown key in limit, expected `rows` or `since`: {key:?}"
                    ));
                }
            }
        }
        if limit.rows == Rows::Empty && !limit.since.is_empty() {
            return Err("`since` has nothing to narrow in `limit: empty`".to_string());
        }
        Ok(limit)
    }
}

impl TryFrom<Value> for Rows {
    type Error = String;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        match value {
            Value::String(word) if word == "all" => Ok(Self::All),
            Value::String(word) if word == "empty" => Ok(Self::Empty),
            Value::Number(number) => number
                .as_u64()
                .map(Self::Count)
                .ok_or_else(|| "rows is a number, `all` or `empty`".to_string()),
            Value::Null
            | Value::Bool(_)
            | Value::String(_)
            | Value::Sequence(_)
            | Value::Mapping(_)
            | Value::Tagged(_) => Err("rows is a number, `all` or `empty`".to_string()),
        }
    }
}

/// Reads `since`: one column name, or a list of them.
fn since_columns(value: Value) -> Result<Vec<String>, String> {
    const EXPECTED: &str = "since needs at least one column name";
    let names = match value {
        Value::String(name) => vec![name],
        Value::Sequence(names) => names
            .into_iter()
            .map(|name| match name {
                Value::String(name) => Ok(name),
                Value::Null
                | Value::Bool(_)
                | Value::Number(_)
                | Value::Sequence(_)
                | Value::Mapping(_)
                | Value::Tagged(_) => Err(EXPECTED.to_string()),
            })
            .collect::<Result<Vec<String>, String>>()?,
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Mapping(_) | Value::Tagged(_) => {
            return Err(EXPECTED.to_string());
        }
    };
    if names.is_empty() || names.iter().any(|name| name.trim().is_empty()) {
        return Err(EXPECTED.to_string());
    }
    Ok(names)
}
