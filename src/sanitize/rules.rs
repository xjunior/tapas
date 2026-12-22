//! From the config's rules to a decision per column.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};

use super::Seed;
use super::encrypt::Keys;
use super::fake::Fake;
use crate::config::{Columns, Encrypted, Replacement, Rule, Sampler, Sanitize, TemplatePart};
use crate::db::Dialect;
use crate::schema::{Column, ForeignKey, Holds, TypeFamily};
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

/// What `encrypted` rules need: the encryptions, their keys and the seed IVs start from.
pub(super) struct Encrypting<'a> {
    /// The rules, which name the encryptions.
    pub(super) sanitize: &'a Sanitize,
    /// The key of each encryption a rule uses.
    pub(super) keys: &'a Keys<'a>,
    /// Where `random` IVs start from.
    pub(super) seed: Seed,
}

/// A table whose rules are being resolved.
#[derive(Clone, Copy)]
pub(super) struct Resolving<'a> {
    pub(super) dialect: Dialect,
    /// The table's name.
    pub(super) table: &'a str,
    /// The table's own rules.
    pub(super) own: &'a [Rule],
    /// The rules for every table.
    pub(super) global: &'a [Rule],
    /// The columns of the table that a reference follows.
    pub(super) references: &'a BTreeSet<&'a str>,
    /// The table's columns.
    pub(super) columns: &'a [Column],
}

/// Works out the sanitized columns of a table, from its own rules and the global ones.
pub(super) fn resolve(
    resolving: Resolving<'_>,
    encrypting: &Encrypting<'_>,
) -> Result<Vec<Sanitized>> {
    let Resolving {
        dialect,
        table,
        own,
        global,
        references,
        columns,
    } = resolving;
    check_named_columns(table, own, columns)?;
    let chosen = choose(table, own, global, references, columns)?;
    let chosen = without_written_columns(resolving, encrypting, chosen);
    let mut sanitized = Vec::with_capacity(chosen.len());
    // Every column a rule changes, the ones an encrypted rule writes besides its own included:
    // a template that read one would put its original value back.
    let mut changed: Vec<String> = Vec::with_capacity(chosen.len());
    for column in &chosen {
        changed.push(column.column.name.clone());
        changed.extend(written_names(encrypting, column));
    }
    // The columns an encrypted rule writes besides its own, and the rule that does.
    let mut written: BTreeMap<String, &str> = BTreeMap::new();
    for column in &chosen {
        let action = match &column.rule.replacement {
            Replacement::Keep => continue,
            Replacement::Null => Action::Literal(sql::NULL.to_vec()),
            Replacement::Value(text) => value(dialect, table, column, text)?,
            Replacement::Fake(fake) => fake_of(table, column, *fake)?,
            Replacement::Template(template) => {
                template_of(dialect, table, column, &template.parts, &changed, columns)?
            }
            Replacement::Encrypted(encrypted) => {
                let all = encrypted_columns(resolving, encrypting, column, encrypted)?;
                for other in all
                    .iter()
                    .filter(|other| other.column != column.column.name)
                {
                    let name = other.column.to_lowercase();
                    if let Some(first) = written.insert(name, &column.origin) {
                        bail!(
                            "{}: {table}.{} is already written by {first}",
                            column.origin,
                            other.column
                        );
                    }
                }
                sanitized.extend(all);
                continue;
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

/// Returns the names of the columns `chosen`'s rule writes, when it is an `encrypted` one.
fn written_names(encrypting: &Encrypting<'_>, chosen: &Chosen<'_>) -> Vec<String> {
    let Replacement::Encrypted(encrypted) = &chosen.rule.replacement else {
        return Vec::new();
    };
    let (_, encryption) = encrypting.sanitize.encryption_for(encrypted);
    encryption
        .write
        .iter()
        .map(|column| column.name_for(&chosen.column.name))
        .collect()
}

/// Leaves out of `chosen` the columns that an `encrypted` rule on another column writes, such
/// as its `_iv`, when only a glob chose them: the column belongs to that rule. One that a rule
/// names is refused later, by [`encrypted_columns`].
fn without_written_columns<'a>(
    resolving: Resolving<'_>,
    encrypting: &Encrypting<'_>,
    chosen: Vec<Chosen<'a>>,
) -> Vec<Chosen<'a>> {
    let mut written: Vec<String> = Vec::new();
    for column in &chosen {
        let names = written_names(encrypting, column);
        written.extend(
            names
                .into_iter()
                .filter(|name| !name.eq_ignore_ascii_case(&column.column.name))
                // A column the table lacks is refused later, and matches nothing here.
                .filter(|name| named(resolving.columns, name).is_some()),
        );
    }
    chosen
        .into_iter()
        .filter(|column| {
            column.rule.pattern.is_exact()
                || !written
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&column.column.name))
        })
        .collect()
}

/// Returns the column of `columns` named `name`, ignoring case.
fn named<'a>(columns: &'a [Column], name: &str) -> Option<&'a Column> {
    columns
        .iter()
        .find(|column| column.name.eq_ignore_ascii_case(name))
}

/// Returns every column the `encrypted` rule of `chosen` writes, with its literal. Fails when
/// the table lacks one, another rule names one, a reference follows one, or one can't hold what
/// is written there.
fn encrypted_columns(
    resolving: Resolving<'_>,
    encrypting: &Encrypting<'_>,
    chosen: &Chosen<'_>,
    encrypted: &Encrypted,
) -> Result<Vec<Sanitized>> {
    let Resolving {
        dialect,
        table,
        own,
        global,
        references,
        columns,
    } = resolving;
    let origin = &chosen.origin;
    let (name, encryption) = encrypting.sanitize.encryption_for(encrypted);
    let keyed = encrypting.keys.of(name);
    let texts = keyed.written(&encrypted.plain, encrypting.seed);
    let mut sanitized = Vec::with_capacity(texts.len());
    for (written, text) in encryption.write.iter().zip(texts) {
        let wanted = written.name_for(&chosen.column.name);
        let Some(column) = named(columns, &wanted) else {
            bail!("{origin}: the encryption `{name}` writes {wanted}, which {table} lacks");
        };
        let column_name = &column.name;
        if sanitized
            .iter()
            .any(|other: &Sanitized| &other.column == column_name)
        {
            bail!("{origin}: the encryption `{name}` writes {table}.{column_name} twice");
        }
        if column.name != chosen.column.name {
            if let Some((rule, other)) = pick(table, column_name, own, global)?
                && rule.pattern.is_exact()
            {
                bail!(
                    "{other}: {table}.{column_name} is written by {origin}, so no other rule \
                     may set it"
                );
            }
            if references
                .iter()
                .any(|reference| reference.eq_ignore_ascii_case(column_name))
            {
                bail!(
                    "{origin}: the encryption `{name}` writes {table}.{column_name}, which \
                     can't be sanitized, because a reference follows it"
                );
            }
        }
        match column.family.holds() {
            Holds::Numbers | Holds::NumberAsBits => {
                bail!(
                    "{origin}: {table}.{column_name} holds numbers, but an encrypted value is text"
                );
            }
            Holds::Bits => {
                bail!("{origin}: {table}.{column_name} holds bits, but an encrypted value is text");
            }
            Holds::Other => {}
        }
        let length = text.chars().count();
        // A placeholder stands for a value whose length only its key can tell.
        if let Some(max) = column.max_chars
            && keyed.unset().is_none()
            && length > max
        {
            bail!(
                "{origin}: the encrypted value has {length} characters, but \
                 {table}.{column_name} holds {max}"
            );
        }
        sanitized.push(Sanitized {
            column: column.name.clone(),
            action: Action::Literal(sql::literal(dialect, Kind::Text, Some(text.as_bytes()))),
            max_chars: column.max_chars,
            family: column.family,
            data_type: column.data_type.clone(),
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
                rule.origin(Some(table)),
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
            | Replacement::Template(_)
            | Replacement::Encrypted(_) => {}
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
    match column.family.holds() {
        Holds::Numbers => {
            if text.parse::<f64>().is_err() {
                bail!("{origin}: {table}.{name} holds numbers, but `{text}` isn't one");
            }
        }
        // Bits can't hold an infinity or a NaN, which a float column takes.
        Holds::NumberAsBits => {
            if !text.parse::<f64>().is_ok_and(f64::is_finite) {
                bail!(
                    "{origin}: {table}.{name} holds a number kept as bits, but `{text}` isn't a \
                     finite number"
                );
            }
        }
        Holds::Bits => {
            if text.bytes().any(|bit| !matches!(bit, b'0' | b'1')) {
                bail!("{origin}: {table}.{name} holds bits, but `{text}` isn't made of 0s and 1s");
            }
        }
        Holds::Other => {}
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
    match family.holds() {
        // A quoted value would fill the column with the text's bytes, so `7` would store 55. The
        // text is a finite number, so bare it can't read as a column's name, as `nan` would.
        Holds::NumberAsBits => Kind::Number,
        Holds::Numbers | Holds::Bits | Holds::Other => Kind::Text,
    }
}

/// Returns `fake` for `chosen`, once the column can hold what it makes.
fn fake_of(table: &str, chosen: &Chosen<'_>, fake: Fake) -> Result<Action> {
    let Chosen { column, origin, .. } = chosen;
    let name = &column.name;
    match column.family.holds() {
        Holds::Numbers => {
            if !fake.is_digits() {
                bail!("{origin}: {table}.{name} holds numbers, but fake {fake} makes text");
            }
        }
        // A fake is written as text, which fills neither a number kept as bits nor a string of
        // them.
        Holds::NumberAsBits | Holds::Bits => {
            bail!("{origin}: {table}.{name} holds bits, and no fake makes them");
        }
        Holds::Other => {}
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
    changed: &[String],
    columns: &[Column],
) -> Result<Action> {
    let Chosen { column, origin, .. } = chosen;
    let name = &column.name;
    match column.family.holds() {
        Holds::Numbers | Holds::NumberAsBits => {
            bail!("{origin}: {table}.{name} holds numbers, but a template makes text");
        }
        Holds::Bits => {
            bail!("{origin}: {table}.{name} holds bits, but a template makes text");
        }
        Holds::Other => {}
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
                if changed
                    .iter()
                    .any(|other| other.eq_ignore_ascii_case(&found.name))
                {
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
        return Ok(Some((rule, rule.origin(Some(table)))));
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
        return Ok(Some((first, first.origin(Some(table)))));
    }
    let rule = global
        .iter()
        .find(exact)
        .or_else(|| global.iter().find(glob));
    Ok(rule.map(|rule| (rule, rule.origin(None))))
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
