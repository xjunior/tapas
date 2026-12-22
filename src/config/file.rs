//! The shapes of a YAML file, and how serde reads the ones that need more than a derive.

use std::collections::BTreeMap;
use std::fmt::{self, Formatter};

use serde::{Deserialize, Deserializer, de};
use serde_yaml_ng::{Mapping, Value};

use super::columns::{ColumnRef, Columns};
use super::encryption::{
    Cipher, EvpBytesToKey, IvSource, KeySource, Pbkdf2, TextEncoding, Variable, VariableEncoding,
};
use super::rules::{ColumnPattern, Replacement, Rule};
use super::sampler::Sampler;

/// What one file holds. A file can hold only samplers, only `sanitize:`, or both.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct File {
    #[serde(default)]
    pub(super) samplers: Vec<Sampler>,
    #[serde(default)]
    pub(super) sanitize: SanitizeFile,
    pub(super) foreign_keys: Option<bool>,
}

/// The `sanitize:` section of one file.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SanitizeFile {
    #[serde(default)]
    pub(super) columns: RuleList,
    #[serde(default)]
    pub(super) tables: BTreeMap<String, RuleList>,
    #[serde(default)]
    pub(super) encryption: BTreeMap<String, EncryptionFile>,
}

/// A `sanitize.encryption` entry as a file writes it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EncryptionFile {
    pub(super) cipher: Cipher,
    pub(super) key: Option<KeyFile>,
    pub(super) iv: Option<Value>,
    pub(super) key_and_iv: Option<KeyAndIvFile>,
    pub(super) encoding: TextEncoding,
    pub(super) write: Mapping,
}

/// `{ env: NAME }`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvFile {
    env: String,
}

/// Reads `{ env: NAME }` as the variable's name.
pub(super) fn env<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let file = EnvFile::deserialize(deserializer)?;
    variable(file.env).map_err(de::Error::custom)
}

/// Returns `name`, the name of an environment variable, unless it is blank.
fn variable(name: String) -> Result<String, String> {
    if name.trim().is_empty() {
        return Err("`env` needs the name of a variable".to_string());
    }
    Ok(name)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct KeyFile {
    env: Option<String>,
    encoding: Option<VariableEncoding>,
    pbkdf2: Option<Pbkdf2>,
}

impl TryFrom<KeyFile> for KeySource {
    type Error = String;

    fn try_from(key: KeyFile) -> Result<Self, Self::Error> {
        match (key.env, key.pbkdf2) {
            (Some(name), None) => Ok(Self::Env(Variable {
                name: variable(name)?,
                encoding: key.encoding.unwrap_or_default(),
            })),
            (None, Some(_)) if key.encoding.is_some() => {
                Err("`encoding` goes with `env`: a derived key has none".to_string())
            }
            (None, Some(derived)) => Ok(Self::Pbkdf2(derived)),
            (Some(_), Some(_)) | (None, None) => {
                Err("`key` is `{ env: NAME }` or `{ pbkdf2: … }`".to_string())
            }
        }
    }
}

/// `{ env: NAME }`, with an `encoding` or without.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VariableFile {
    env: String,
    #[serde(default)]
    encoding: VariableEncoding,
}

impl TryFrom<Value> for IvSource {
    type Error = String;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        const EXPECTED: &str = "`iv` is `random`, `hmac-sha256` or `{ env: NAME }`";
        match value {
            Value::String(word) if word == "random" => Ok(Self::Random),
            Value::String(word) if word == "hmac-sha256" => Ok(Self::HmacSha256),
            mapping @ Value::Mapping(_) => {
                // serde's own words say which field or encoding it doesn't know.
                let file: VariableFile =
                    serde_yaml_ng::from_value(mapping).map_err(|error| format!("`iv`: {error}"))?;
                Ok(Self::Env(Variable {
                    name: variable(file.env)?,
                    encoding: file.encoding,
                }))
            }
            Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::String(_)
            | Value::Sequence(_)
            | Value::Tagged(_) => Err(EXPECTED.to_string()),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct KeyAndIvFile {
    pub(super) evp_bytes_to_key: EvpBytesToKey,
}

/// The entries of a `column: replacement` map, in the order the file lists them, since the first
/// glob that matches a column wins.
#[derive(Debug, Default)]
pub(super) struct RuleList(Vec<(ColumnPattern, Replacement)>);

impl RuleList {
    pub(super) fn into_rules(self, file: &str) -> Vec<Rule> {
        self.0
            .into_iter()
            .map(|(pattern, replacement)| Rule {
                pattern,
                replacement,
                file: file.to_string(),
            })
            .collect()
    }
}

impl<'de> Deserialize<'de> for RuleList {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl<'de> de::Visitor<'de> for Visitor {
            type Value = RuleList;

            fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
                f.write_str("a map of `column: replacement`")
            }

            fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<RuleList, A::Error> {
                let mut rules: Vec<(ColumnPattern, Replacement)> = Vec::new();
                while let Some((pattern, replacement)) = map.next_entry::<ColumnPattern, _>()? {
                    if rules.iter().any(|(seen, _)| *seen == pattern) {
                        return Err(de::Error::custom(format!("`{pattern}` is listed twice")));
                    }
                    rules.push((pattern, replacement));
                }
                Ok(RuleList(rules))
            }
        }

        deserializer.deserialize_map(Visitor)
    }
}

/// A `table.column` as written in YAML.
#[derive(Debug, Deserialize)]
#[serde(try_from = "String")]
struct Target {
    table: String,
    column: String,
}

impl TryFrom<String> for Target {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.split_once('.') {
            Some((table, column))
                if !table.is_empty() && !column.is_empty() && !column.contains('.') =>
            {
                Ok(Self {
                    table: table.to_string(),
                    column: column.to_string(),
                })
            }
            _ => Err(format!("`{value}` must look like `table.column`")),
        }
    }
}

/// One reference written as a list item: the `column: table.column` entries of a composite key.
struct Reference(Vec<(String, Target)>);

impl<'de> Deserialize<'de> for Reference {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl<'de> de::Visitor<'de> for Visitor {
            type Value = Reference;

            fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
                f.write_str("a map of `column: table.column`")
            }

            fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Reference, A::Error> {
                let mut entries: Vec<(String, Target)> = Vec::new();
                while let Some((column, target)) = map.next_entry::<String, Target>()? {
                    if entries.iter().any(|(seen, _)| *seen == column) {
                        return Err(de::Error::custom(format!("`{column}` is listed twice")));
                    }
                    entries.push((column, target));
                }
                Ok(Reference(entries))
            }
        }

        deserializer.deserialize_map(Visitor)
    }
}

impl Reference {
    /// Pairs the columns, sorted by the child's column so the order they're written in doesn't
    /// matter. Fails when they point at different tables.
    fn into_entry(self) -> Result<(Columns, ColumnRef), String> {
        let mut entries = self.0;
        entries.sort_by(|first, second| first.0.cmp(&second.0));
        let Some((first_column, first)) = entries.first() else {
            return Err("a reference needs at least one column".to_string());
        };
        if let Some((column, other)) = entries
            .iter()
            .find(|(_, target)| target.table != first.table)
        {
            return Err(format!(
                "one reference's columns must point at one table, but `{first_column}` points at \
                 {} and `{column}` at {}",
                first.table, other.table
            ));
        }
        let table = first.table.clone();
        let (children, parents): (Vec<String>, Vec<String>) = entries
            .into_iter()
            .map(|(column, target)| (column, target.column))
            .unzip();
        Ok((
            Columns::new(children),
            ColumnRef {
                table,
                columns: Columns::new(parents),
            },
        ))
    }
}

/// Reads `of` or `deps`: a map of `my_column: table.column`, one reference for each entry, or a
/// list of such maps, one reference for each item.
pub(super) fn references<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<Columns, ColumnRef>, D::Error> {
    struct Visitor;

    impl Visitor {
        fn add<E: de::Error>(
            found: &mut BTreeMap<Columns, ColumnRef>,
            reference: Reference,
        ) -> Result<(), E> {
            let (columns, parent) = reference.into_entry().map_err(E::custom)?;
            if found.contains_key(&columns) {
                return Err(E::custom(format!("`{columns}` is listed twice")));
            }
            found.insert(columns, parent);
            Ok(())
        }
    }

    impl<'de> de::Visitor<'de> for Visitor {
        type Value = BTreeMap<Columns, ColumnRef>;

        fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
            f.write_str(
                "a map of `column: table.column`, or a list of such maps, one for each reference",
            )
        }

        fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut found: BTreeMap<Columns, ColumnRef> = BTreeMap::new();
            while let Some((column, target)) = map.next_entry::<String, Target>()? {
                Self::add(&mut found, Reference(vec![(column, target)]))?;
            }
            Ok(found)
        }

        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut found: BTreeMap<Columns, ColumnRef> = BTreeMap::new();
            while let Some(reference) = seq.next_element::<Reference>()? {
                Self::add(&mut found, reference)?;
            }
            Ok(found)
        }
    }

    deserializer.deserialize_any(Visitor)
}
