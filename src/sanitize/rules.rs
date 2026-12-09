//! From the config's rules to a decision per column.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};

use super::fake::Fake;
use crate::config::{Columns, Replacement, Rule, Sampler, TemplatePart};
use crate::db::Dialect;
use crate::schema::{Column, ForeignKey, TypeFamily};
use crate::sql::{self, Kind};

/// What a sanitized column's values become.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Action {
    /// This literal: NULL, or a configured value.
    Literal(Vec<u8>),
    /// A made-up value, from the original one.
    Fake(Fake),
    /// `CONCAT` of these pieces.
    Template(Vec<Piece>),
}

/// A piece of a template.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Piece {
    Literal(Vec<u8>),
    Column(String),
}

/// One sanitized column of a table.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Sanitized {
    pub(crate) column: String,
    pub(crate) action: Action,
    pub(crate) max_chars: Option<usize>,
    pub(crate) family: TypeFamily,
    pub(crate) data_type: String,
}

/// The columns a reference reads in one table, at one of its ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReferenceEnd<'a> {
    /// The table.
    pub table: &'a str,
    /// The reference's columns in it.
    pub columns: &'a Columns,
}

impl<'a> ReferenceEnd<'a> {
    /// Returns both ends of a foreign key: its own columns, and the parent's it points at.
    #[must_use]
    pub fn of_foreign_key(key: &'a ForeignKey) -> [Self; 2] {
        [
            Self {
                table: &key.table,
                columns: &key.columns,
            },
            Self {
                table: &key.parent.table,
                columns: &key.parent.columns,
            },
        ]
    }
}

/// Returns the columns of each table that a reference follows, given the `ends` of the
/// references to protect. Changing such a column would break the reference, so no sanitize rule
/// may. A reference is protected only when both its ends are given.
#[must_use]
pub fn followed_by<'a>(
    ends: impl IntoIterator<Item = ReferenceEnd<'a>>,
) -> BTreeMap<&'a str, BTreeSet<&'a str>> {
    let mut followed: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for end in ends {
        followed
            .entry(end.table)
            .or_default()
            .extend(end.columns.iter().map(String::as_str));
    }
    followed
}

/// Returns the columns each table has that a reference follows, from either side: the source's
/// `foreign_keys`, and the `deps` and `of` of `samplers`. Changing one would break a join.
/// A reference to a named sampler is to the table that sampler takes rows from.
#[must_use]
pub fn followed_columns<'a>(
    samplers: &'a [Sampler],
    foreign_keys: &'a [ForeignKey],
) -> BTreeMap<&'a str, BTreeSet<&'a str>> {
    let keys = foreign_keys.iter().flat_map(ReferenceEnd::of_foreign_key);
    let declared = samplers.iter().flat_map(|sampler| {
        sampler
            .of
            .iter()
            .chain(&sampler.deps)
            .flat_map(|(columns, parent)| {
                let named = samplers
                    .iter()
                    .find(|other| other.name.as_deref() == Some(parent.table.as_str()));
                [
                    ReferenceEnd {
                        table: &sampler.table,
                        columns,
                    },
                    ReferenceEnd {
                        table: named.map_or(parent.table.as_str(), |other| &other.table),
                        columns: &parent.columns,
                    },
                ]
            })
    });
    followed_by(keys.chain(declared))
}

/// Works out the sanitized columns of `table`, from its `own` rules and the `global` ones.
pub(super) fn resolve(
    dialect: Dialect,
    table: &str,
    own: &[Rule],
    global: &[Rule],
    references: &BTreeSet<&str>,
    columns: &[Column],
) -> Result<Vec<Sanitized>> {
    check_named_columns(table, own, columns)?;
    let chosen = choose(table, own, global, references, columns)?;
    let mut sanitized = Vec::with_capacity(chosen.len());
    for column in &chosen {
        let action = match &column.rule.replacement {
            Replacement::Keep => continue,
            Replacement::Null => Action::Literal(sql::NULL.to_vec()),
            Replacement::Value(text) => value(dialect, table, column, text)?,
            Replacement::Fake(fake) => fake_of(table, column, *fake)?,
            Replacement::Template(template) => {
                template_of(dialect, table, column, &template.parts, &chosen, columns)?
            }
        };
        sanitized.push(Sanitized {
            column: column.column.name.clone(),
            action,
            max_chars: column.column.max_chars,
            family: column.column.family,
            data_type: column.column.data_type.clone(),
        });
    }
    Ok(sanitized)
}

/// A column a rule changes, before it is checked against what the column holds.
struct Chosen<'a> {
    column: &'a Column,
    rule: &'a Rule,
    /// Where the rule is defined, for messages.
    origin: String,
}

/// Fails when one of `table`'s `own` rules names a column the table lacks.
fn check_named_columns(table: &str, own: &[Rule], columns: &[Column]) -> Result<()> {
    for rule in own.iter().filter(|rule| rule.pattern.is_exact()) {
        if !columns
            .iter()
            .any(|column| rule.pattern.matches(&column.name))
        {
            bail!(
                "{}: {table} has no column {}",
                origin(rule, Some(table)),
                rule.pattern
            );
        }
    }
    Ok(())
}

/// Returns the columns of `table` that a rule changes, with the rule. Fails on one that a
/// reference follows.
fn choose<'a>(
    table: &str,
    own: &'a [Rule],
    global: &'a [Rule],
    references: &BTreeSet<&str>,
    columns: &'a [Column],
) -> Result<Vec<Chosen<'a>>> {
    let mut chosen = Vec::new();
    for column in columns {
        let Some((rule, origin)) = pick(table, &column.name, own, global)? else {
            continue;
        };
        match rule.replacement {
            Replacement::Keep => continue,
            Replacement::Null
            | Replacement::Value(_)
            | Replacement::Fake(_)
            | Replacement::Template(_) => {}
        }
        if references
            .iter()
            .any(|reference| reference.eq_ignore_ascii_case(&column.name))
        {
            bail!(
                "{origin}: {table}.{} can't be sanitized, because a reference follows it. Add \
                 `{}: keep` under sanitize.tables.{table}",
                column.name,
                column.name
            );
        }
        chosen.push(Chosen {
            column,
            rule,
            origin,
        });
    }
    Ok(chosen)
}

/// Returns the literal `text` for `chosen`, once it fits the column.
fn value(dialect: Dialect, table: &str, chosen: &Chosen<'_>, text: &str) -> Result<Action> {
    let Chosen { column, origin, .. } = chosen;
    let name = &column.name;
    match column.family {
        TypeFamily::WholeNumber | TypeFamily::Decimal | TypeFamily::Float | TypeFamily::Year => {
            if text.parse::<f64>().is_err() {
                bail!("{origin}: {table}.{name} holds numbers, but `{text}` isn't one");
            }
        }
        // Bits can't hold an infinity or a NaN, which a float column takes.
        TypeFamily::Bit => {
            if !text.parse::<f64>().is_ok_and(f64::is_finite) {
                bail!(
                    "{origin}: {table}.{name} holds a number kept as bits, but `{text}` isn't a \
                     finite number"
                );
            }
        }
        TypeFamily::BitString
        | TypeFamily::Text
        | TypeFamily::Binary
        | TypeFamily::DateTime
        | TypeFamily::Other => {}
    }
    if column.family == TypeFamily::BitString && text.bytes().any(|bit| !matches!(bit, b'0' | b'1'))
    {
        bail!("{origin}: {table}.{name} holds bits, but `{text}` isn't made of 0s and 1s");
    }
    let length = text.chars().count();
    if let Some(max) = column.max_chars
        && length > max
    {
        bail!("{origin}: `{text}` has {length} characters, but {table}.{name} holds {max}");
    }
    let kind = value_kind(column.family);
    debug_assert!(
        kind != Kind::Number
            || text
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'+' | b'-' | b'.' | b'e' | b'E')),
        "`{text}` is written without quotes, where anything but a number's digits, sign, point \
         and exponent could read as a column's name"
    );
    Ok(Action::Literal(sql::literal(
        dialect,
        kind,
        Some(text.as_bytes()),
    )))
}

/// Returns how the text of a `value` rule that [`value`] accepted is written for a column of
/// `family`: quoted, for the database to convert to the column's type, or as it is.
fn value_kind(family: TypeFamily) -> Kind {
    match family {
        // A quoted value would fill the column with the text's bytes, so `7` would store 55. The
        // text is a finite number, so bare it can't read as a column's name, as `nan` would.
        TypeFamily::Bit => Kind::Number,
        TypeFamily::WholeNumber
        | TypeFamily::Decimal
        | TypeFamily::Float
        | TypeFamily::BitString
        | TypeFamily::Year
        | TypeFamily::Text
        | TypeFamily::Binary
        | TypeFamily::DateTime
        | TypeFamily::Other => Kind::Text,
    }
}

/// Returns `fake` for `chosen`, once the column can hold what it makes.
fn fake_of(table: &str, chosen: &Chosen<'_>, fake: Fake) -> Result<Action> {
    let Chosen { column, origin, .. } = chosen;
    let name = &column.name;
    match column.family {
        TypeFamily::WholeNumber | TypeFamily::Decimal | TypeFamily::Float | TypeFamily::Year => {
            if !fake.is_digits() {
                bail!("{origin}: {table}.{name} holds numbers, but fake {fake} makes text");
            }
        }
        // A fake is written as text, which fills neither a number kept as bits nor a string of
        // them.
        TypeFamily::Bit | TypeFamily::BitString => {
            bail!("{origin}: {table}.{name} holds bits, and no fake makes them");
        }
        TypeFamily::Text | TypeFamily::Binary | TypeFamily::DateTime | TypeFamily::Other => {}
    }
    Ok(Action::Fake(fake))
}

/// Returns the pieces of a template made of `parts` for `chosen`. Fails when the column holds
/// numbers or bits, or the template reads a column the table lacks or one that is sanitized too.
fn template_of(
    dialect: Dialect,
    table: &str,
    chosen: &Chosen<'_>,
    parts: &[TemplatePart],
    all: &[Chosen<'_>],
    columns: &[Column],
) -> Result<Action> {
    let Chosen { column, origin, .. } = chosen;
    if column.family.is_numeric() {
        bail!(
            "{origin}: {table}.{} holds numbers, but a template makes text",
            column.name
        );
    }
    if column.family == TypeFamily::BitString {
        bail!(
            "{origin}: {table}.{} holds bits, but a template makes text",
            column.name
        );
    }
    let mut pieces = Vec::with_capacity(parts.len());
    for part in parts {
        pieces.push(match part {
            TemplatePart::Text(text) => {
                Piece::Literal(sql::literal(dialect, Kind::Text, Some(text.as_bytes())))
            }
            TemplatePart::Column(wanted) => {
                let Some(found) = columns
                    .iter()
                    .find(|column| column.name.eq_ignore_ascii_case(wanted))
                else {
                    bail!("{origin}: the template uses {wanted}, which {table} lacks");
                };
                if all.iter().any(|other| other.column.name == found.name) {
                    bail!(
                        "{origin}: the template uses {wanted}, which is sanitized too, so its \
                         original value would leak"
                    );
                }
                Piece::Column(found.name.clone())
            }
        });
    }
    Ok(Action::Template(pieces))
}

/// Picks the rule for `column`, and says where it's defined. The table's own rules win over
/// global ones, and a rule naming the column wins over a glob. Among globs, the first listed
/// wins; globs from two files that match the same column are an error, since nothing orders them.
fn pick<'rules>(
    table: &str,
    column: &str,
    own: &'rules [Rule],
    global: &'rules [Rule],
) -> Result<Option<(&'rules Rule, String)>> {
    let exact = |rule: &&Rule| rule.pattern.is_exact() && rule.pattern.matches(column);
    let glob = |rule: &&Rule| !rule.pattern.is_exact() && rule.pattern.matches(column);

    if let Some(rule) = own.iter().find(exact) {
        return Ok(Some((rule, origin(rule, Some(table)))));
    }
    let mut globs = own.iter().filter(glob);
    if let Some(first) = globs.next() {
        if let Some(other) = globs.find(|other| other.file != first.file) {
            bail!(
                "{table}.{column} matches `{}` in {} and `{}` in {}; name the column in one of \
                 them",
                first.pattern,
                first.file,
                other.pattern,
                other.file
            );
        }
        return Ok(Some((first, origin(first, Some(table)))));
    }
    let rule = global
        .iter()
        .find(exact)
        .or_else(|| global.iter().find(glob));
    Ok(rule.map(|rule| (rule, origin(rule, None))))
}

/// Says where a rule is defined: `shop.yml sanitize.tables.users.email`.
#[must_use]
fn origin(rule: &Rule, table: Option<&str>) -> String {
    match table {
        Some(table) => format!("{} sanitize.tables.{table}.{}", rule.file, rule.pattern),
        None => format!("{} sanitize.columns.{}", rule.file, rule.pattern),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ColumnRef;

    fn columns(names: &[&str]) -> Columns {
        Columns::new(names.iter().map(|name| name.to_string()).collect())
    }

    #[test]
    fn follows_both_ends_of_each_reference_and_nothing_else() {
        let key = ForeignKey {
            name: "memberships_user".to_string(),
            table: "memberships".to_string(),
            columns: columns(&["tenant_id", "user_id"]),
            parent: ColumnRef {
                table: "users".to_string(),
                columns: columns(&["tenant_id", "id"]),
            },
        };
        let login = columns(&["login"]);
        let one_end = ReferenceEnd {
            table: "users",
            columns: &login,
        };
        let ends = ReferenceEnd::of_foreign_key(&key)
            .into_iter()
            .chain([one_end]);
        let found = followed_by(ends);
        let followed = |table: &str| -> Vec<&str> { found[table].iter().copied().collect() };
        assert_eq!(followed("memberships"), ["tenant_id", "user_id"]);
        assert_eq!(
            followed("users"),
            ["id", "login", "tenant_id"],
            "ends in one table add up"
        );
        assert_eq!(found.len(), 2, "no table without an end: {found:?}");
    }
}
