//! The `sanitize:` rules: which columns they match, and what their values become.

use std::collections::BTreeMap;
use std::fmt::{self, Display, Formatter};
use std::str::FromStr;

use anyhow::{Result, bail};
use glob::{MatchOptions, Pattern};
use serde::Deserialize;
use serde_yaml_ng::Value;

use crate::sanitize::fake::Fake;

/// The `sanitize:` sections of every file, merged.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sanitize {
    /// `sanitize.columns`: rules for every table. Only one file may have them.
    pub columns: Vec<Rule>,
    /// `sanitize.tables`: rules for one table each, which win over `columns`. Several files may
    /// have rules for the same table, as long as they don't set the same column.
    pub tables: BTreeMap<String, Vec<Rule>>,
}

impl Sanitize {
    /// Returns whether no rule sanitizes anything.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.columns.is_empty() && self.tables.values().all(Vec::is_empty)
    }

    /// Returns whether any rule makes `fake` values, which start from the run's sanitize seed.
    #[must_use]
    pub fn uses_fakes(&self) -> bool {
        let rules = self.columns.iter().chain(self.tables.values().flatten());
        rules
            .into_iter()
            .any(|rule| matches!(rule.replacement, Replacement::Fake(_)))
    }

    /// Adds `other`'s rules. Fails if both have `columns`, or set the same column of a table.
    pub(super) fn merge(&mut self, other: Self) -> Result<()> {
        if let (Some(mine), Some(theirs)) = (self.columns.first(), other.columns.first()) {
            bail!(
                "sanitize.columns is in both {} and {}; keep the rules for every table in one file",
                mine.file,
                theirs.file
            );
        }
        if !other.columns.is_empty() {
            self.columns = other.columns;
        }
        for (table, rules) in other.tables {
            if rules.is_empty() {
                continue;
            }
            let merged = self.tables.entry(table.clone()).or_default();
            for rule in rules {
                if let Some(seen) = merged.iter().find(|seen| seen.pattern == rule.pattern) {
                    bail!(
                        "{}: sanitize.tables.{table} sets `{}`, which {} sets too",
                        rule.file,
                        rule.pattern,
                        seen.file
                    );
                }
                merged.push(rule);
            }
        }
        Ok(())
    }
}

/// One `column: replacement` entry of `sanitize:`.
#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    /// The columns the rule applies to.
    pub pattern: ColumnPattern,
    /// What their values become.
    pub replacement: Replacement,
    /// The file that has the rule, for messages.
    pub file: String,
}

/// A column name, or a glob such as `*email*`, matched against whole column names ignoring
/// case, as MySQL compares them.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct ColumnPattern {
    // Lowercase, so `Email` and `email` are the same pattern.
    glob: Pattern,
}

impl ColumnPattern {
    /// Returns the pattern, in lowercase.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.glob.as_str()
    }

    /// Returns whether the pattern is a plain column name, without `*`, `?` or `[`.
    #[must_use]
    pub fn is_exact(&self) -> bool {
        !self.as_str().contains(['*', '?', '['])
    }

    /// Returns whether `column` matches, ignoring case.
    #[must_use]
    pub fn matches(&self, column: &str) -> bool {
        let options = MatchOptions {
            case_sensitive: false,
            require_literal_separator: false,
            require_literal_leading_dot: false,
        };
        self.glob.matches_with(column, options)
    }
}

impl TryFrom<String> for ColumnPattern {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.trim().is_empty() {
            return Err("a column pattern can't be empty".to_string());
        }
        let glob = Pattern::new(&value.to_lowercase())
            .map_err(|error| format!("`{value}` isn't a valid pattern: {error}"))?;
        Ok(Self { glob })
    }
}

impl Display for ColumnPattern {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a sanitized column's values become. NULL and empty values stay as they are, whatever
/// the replacement.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(try_from = "Value")]
pub enum Replacement {
    /// `keep`: the values are copied as they are, even if another rule matches the column.
    Keep,
    /// `null`: NULL.
    Null,
    /// `{ value: … }`: this text or number.
    Value(String),
    /// `{ fake: … }`: a made-up value. The same original value always makes the same one.
    Fake(Fake),
    /// `{ template: … }`: text with the row's other values in it, such as `user_{id}`.
    Template(Template),
}

impl TryFrom<Value> for Replacement {
    type Error = String;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        const EXPECTED: &str = "a replacement is `keep`, `null`, `{ value: … }`, `{ fake: … }` or \
                                `{ template: … }`";
        let mapping = match value {
            Value::Null => return Ok(Self::Null),
            Value::String(word) if word == "keep" => return Ok(Self::Keep),
            Value::Mapping(mapping) if mapping.len() == 1 => mapping,
            Value::Bool(_)
            | Value::Number(_)
            | Value::String(_)
            | Value::Sequence(_)
            | Value::Mapping(_)
            | Value::Tagged(_) => return Err(EXPECTED.to_string()),
        };
        let Some((key, value)) = mapping.into_iter().next() else {
            unreachable!("the mapping has one entry");
        };
        match (key.as_str(), value) {
            (Some("value"), Value::String(text)) => Ok(Self::Value(text)),
            (Some("value"), Value::Number(number)) => Ok(Self::Value(number.to_string())),
            (Some("fake"), Value::String(name)) => name.parse().map(Self::Fake),
            (Some("template"), Value::String(text)) => text.parse().map(Self::Template),
            _ => Err(EXPECTED.to_string()),
        }
    }
}

impl Display for Replacement {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Keep => f.write_str("keep"),
            Self::Null => f.write_str("null"),
            Self::Value(_) => f.write_str("value"),
            Self::Fake(fake) => write!(f, "fake {fake}"),
            Self::Template(template) => write!(f, "template {template}"),
        }
    }
}

/// Text with the row's other values in it: `user_{id}@example.com`. Braces always mark a column.
#[derive(Debug, Clone, PartialEq)]
pub struct Template {
    /// The text as configured.
    text: String,
    /// The pieces, in order.
    pub parts: Vec<TemplatePart>,
}

/// A piece of a template.
#[derive(Debug, Clone, PartialEq)]
pub enum TemplatePart {
    /// Text written as it is.
    Text(String),
    /// The value of this column of the same row.
    Column(String),
}

impl FromStr for Template {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut parts = Vec::new();
        let mut rest = text;
        while !rest.is_empty() {
            let brace = rest.find(['{', '}']).unwrap_or(rest.len());
            if brace > 0 {
                parts.push(TemplatePart::Text(rest[..brace].to_string()));
            }
            rest = &rest[brace..];
            if rest.starts_with('}') {
                return Err(format!("`{text}` has a `}}` without an opening `{{`"));
            }
            if let Some(after) = rest.strip_prefix('{') {
                let Some(end) = after.find('}') else {
                    return Err(format!("`{text}` has a `{{` without a closing `}}`"));
                };
                let column = after[..end].trim();
                if column.is_empty() {
                    return Err(format!("`{text}` has an empty `{{}}`"));
                }
                if column.contains('{') {
                    return Err(format!("`{text}` has a `{{` without a closing `}}`"));
                }
                parts.push(TemplatePart::Column(column.to_string()));
                rest = &after[end + 1..];
            }
        }
        Ok(Self {
            text: text.to_string(),
            parts,
        })
    }
}

impl Display for Template {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}
