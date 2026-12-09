//! Drafts a starter config from a [`Schema`]. It works on plain values and does no I/O: the caller
//! reads the schema from the source's catalogs and writes the text where the user asked.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use anyhow::{Result, bail};

use super::sensitive::{self, Sensitive};
use crate::db::Dialect;
use crate::sanitize::{ReferenceEnd, followed_by};
use crate::schema::{ForeignKey, Schema, SourceTable, TypeFamily};
use crate::sql;

/// The estimated rows up to which a table is kept whole with `limit: all`.
pub const SMALL_TABLE_ROWS: u64 = 10_000;

/// The rows a large table without a timestamp column takes.
pub const NEWEST_ROWS: u64 = 100;

/// Returns the text of a starter config for `schema`, a YAML file full of comments that say why
/// each choice was made. `dialect` is the source's, for the SQL of an `order_by`.
///
/// # Errors
///
/// Fails when `schema` has no tables, since there is nothing to sample.
pub fn draft(schema: &Schema, dialect: Dialect) -> Result<String> {
    if schema.tables.is_empty() {
        bail!("the source has no tables, so there is nothing to sample");
    }
    let drafter = Drafter::new(schema, dialect);
    let mut out = String::new();
    drafter.write_header(&mut out);
    drafter.write_samplers(&mut out);
    drafter.write_sanitize(&mut out);
    Ok(out)
}

/// How a table gets its rows into the sample.
enum Reach<'a> {
    /// Every row: the table is small.
    Whole,
    /// The rows within `--since`, by a timestamp column.
    Since { column: &'a str, choice: Choice },
    /// The newest rows by primary key, or any rows when there is no key.
    Newest { primary_key: &'a [String] },
    /// The rows that belong to rows of the parent that `key` names.
    Child { key: &'a ForeignKey },
}

/// Which timestamp column a `since` uses, for the comment.
#[derive(Clone, Copy)]
enum Choice {
    Created,
    Updated,
    Other,
}

/// A table in the order the draft lists them, and the parents it was listed before.
struct Listed<'a> {
    table: &'a str,
    /// Its parents still unlisted when it came: empty unless it is in a foreign-key cycle.
    unlisted_parents: Vec<&'a str>,
}

struct Drafter<'a> {
    schema: &'a Schema,
    dialect: Dialect,
    reach: BTreeMap<&'a str, Reach<'a>>,
    /// The foreign keys of each table whose parent is in the schema, in the schema's order.
    keys: BTreeMap<&'a str, Vec<&'a ForeignKey>>,
    listing: Vec<Listed<'a>>,
}

impl<'a> Drafter<'a> {
    fn new(schema: &'a Schema, dialect: Dialect) -> Self {
        let mut keys: BTreeMap<&str, Vec<&ForeignKey>> = BTreeMap::new();
        for key in &schema.foreign_keys {
            if schema.tables.contains_key(&key.table)
                && schema.tables.contains_key(&key.parent.table)
            {
                keys.entry(key.table.as_str()).or_default().push(key);
            }
        }
        // A table is a parent when another table points at it.
        let parents: BTreeSet<&str> = keys
            .values()
            .flatten()
            .filter(|key| key.parent.table != key.table)
            .map(|key| key.parent.table.as_str())
            .collect();
        let reach = schema
            .tables
            .iter()
            .map(|(name, table)| {
                let child_key = if parents.contains(name.as_str()) {
                    None
                } else {
                    child_key(name, keys.get(name.as_str()), schema)
                };
                (name.as_str(), reach_of(table, child_key))
            })
            .collect();
        let listing = listing(&keys, schema);
        Self {
            schema,
            dialect,
            reach,
            keys,
            listing,
        }
    }

    fn write_header(&self, out: &mut String) {
        out.push_str(
            "# tapas.yml, drafted by `tapas init` from the source's schema. No row was read: only \
             its catalogs.\n\
             # It is a draft. Every choice has a comment saying why; review each one, then check\n\
             # the file with:\n\
             #   tapas validate tapas.yml --strict --source URL\n",
        );
        if self
            .reach
            .values()
            .any(|reach| matches!(reach, Reach::Since { .. }))
        {
            out.push_str(
                "# Some tables take the rows within --since, so a run needs it, for example:\n\
                 #   tapas tapas.yml --since '2 weeks' -o sample.sql\n",
            );
        }
        let _ = write!(
            out,
            "#\n\
             # Row counts are the source's estimates. A table of up to {SMALL_TABLE_ROWS} rows is kept \
             whole.\n\
             # Views are left out: tapas samples base tables.\n\
             \n\
             # Every foreign key is written out below, as a `deps` or an `of`, so this file says in one\n\
             # place what the sample follows. Delete this line and those entries to follow the\n\
             # source's foreign keys instead.\n\
             foreign_keys: false\n\
             \n\
             samplers:\n"
        );
    }

    fn write_samplers(&self, out: &mut String) {
        for listed in &self.listing {
            let name = listed.table;
            let table = &self.schema.tables[name];
            let reach = &self.reach[name];
            let mut notes = vec![self.why(name, table, reach)];
            if !listed.unlisted_parents.is_empty() {
                notes.push(format!(
                    "foreign-key cycle: {name} points at {}, listed after it. A cycle can't be \
                     listed parents first, so the table first by name goes first; tapas follows \
                     a cycle in rounds, so the order changes nothing in the sample.",
                    listed.unlisted_parents.join(", ")
                ));
            }
            let mut deps = Vec::new();
            for key in self.keys.get(name).into_iter().flatten() {
                if matches!(reach, Reach::Child { key: of } if std::ptr::eq(*of, *key)) {
                    continue;
                }
                if matches!(self.reach[key.parent.table.as_str()], Reach::Whole) {
                    notes.push(format!(
                        "{} -> {}: kept whole, so no deps needed.",
                        key.columns, key.parent.table
                    ));
                } else {
                    deps.push(*key);
                }
            }
            for note in notes {
                let _ = writeln!(out, "  # {note}");
            }
            let _ = writeln!(out, "  - table: {}", scalar(name));
            self.write_reach(out, reach);
            if !deps.is_empty() {
                out.push_str("    deps:\n");
                for key in deps {
                    let _ = writeln!(
                        out,
                        "      - {}  # foreign key {}",
                        reference(key),
                        key.name
                    );
                }
            }
        }
    }

    /// Says in a comment how `name` was sampled, and why.
    fn why(&self, name: &str, table: &SourceTable, reach: &Reach<'_>) -> String {
        let rows = table.estimated_rows.map(approx);
        let how = match reach {
            Reach::Whole => {
                return format!("{name}, {} rows: kept whole.", rows.unwrap_or_default());
            }
            Reach::Child { key } => {
                let lead = rows.map_or(String::new(), |rows| format!(", {rows} rows"));
                return format!(
                    "{name}{lead}: nothing points at it, so it takes the rows of the {} already \
                     sampled (`of`) and has no limit of its own.",
                    key.parent.table
                );
            }
            Reach::Since { column, choice } => {
                let because = match choice {
                    Choice::Created => "",
                    Choice::Updated => " (it has no created_at)",
                    Choice::Other => {
                        " (no created_at or updated_at, so the first timestamp column)"
                    }
                };
                format!("the rows within --since, by {column}{because}")
            }
            Reach::Newest { primary_key: [] } => {
                format!("no timestamp column and no primary key either, so any {NEWEST_ROWS} rows")
            }
            Reach::Newest { .. } => {
                format!("no timestamp column, so the newest {NEWEST_ROWS} by primary key")
            }
        };
        match rows {
            Some(rows) => format!("{name}, {rows} rows, too many to keep whole: {how}."),
            None => format!("{name}, no row estimate yet, so treated as large: {how}."),
        }
    }

    fn write_reach(&self, out: &mut String, reach: &Reach<'_>) {
        match reach {
            Reach::Whole => out.push_str("    limit: all\n"),
            Reach::Since { column, .. } => {
                let _ = writeln!(out, "    limit: {{ since: {} }}", scalar(column));
            }
            Reach::Newest { primary_key } => {
                if !primary_key.is_empty() {
                    let _ = writeln!(out, "    order_by: {}", self.newest_first(primary_key));
                }
                let _ = writeln!(out, "    limit: {NEWEST_ROWS}");
            }
            Reach::Child { key } if key.columns.as_slice().len() == 1 => {
                let _ = writeln!(out, "    of: {}", reference(key));
            }
            Reach::Child { key } => {
                let _ = writeln!(out, "    of:\n      - {}", reference(key));
            }
        }
    }

    /// Returns the YAML of an `order_by` that sorts by `columns`, last first.
    fn newest_first(&self, columns: &[String]) -> String {
        let simple = columns
            .iter()
            .all(|column| is_plain(column) && column.is_ascii());
        let sql: Vec<String> = columns
            .iter()
            .map(|column| {
                let name = if simple {
                    column.clone()
                } else {
                    sql::identifier(self.dialect, column)
                };
                format!("{name} DESC")
            })
            .collect();
        let sql = sql.join(", ");
        if simple { sql } else { quoted(&sql) }
    }

    fn write_sanitize(&self, out: &mut String) {
        // A rule that changes either end of a foreign key would break the reference.
        let keys = self.schema.foreign_keys.iter();
        let followed = followed_by(keys.flat_map(ReferenceEnd::of_foreign_key));
        let mut tables: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for (name, table) in &self.schema.tables {
            for column in &table.columns {
                let Some(what) = sensitive::classify(&column.name) else {
                    continue;
                };
                let is_followed = followed
                    .get(name.as_str())
                    .is_some_and(|columns| columns.contains(column.name.as_str()));
                let proposal = if is_followed {
                    Proposal::Keep
                } else {
                    proposal_for(what, &column.name, column.family)
                };
                tables.entry(name).or_default().push(format!(
                    "      {}: {}  # looks like {}{}",
                    scalar(&column.name),
                    proposal.yaml(),
                    what.describe(),
                    proposal.reason(),
                ));
            }
        }
        if tables.is_empty() {
            out.push_str(
                "\n# Sanitize: no column name looks sensitive, so there are no rules. Check the \
                 data yourself.\n",
            );
            return;
        }
        out.push_str(
            "\n# Review every rule below before you share a sample. Each column has a name that\n\
             # suggests personal data, and a rule is only a guess at what to do with it. Rules name\n\
             # a table and a column, so one like `email_id` is never touched by mistake. See\n\
             # docs/sanitization.md.\n\
             sanitize:\n  tables:\n",
        );
        for (table, rules) in tables {
            let _ = writeln!(out, "    {}:", scalar(table));
            for rule in rules {
                out.push_str(&rule);
                out.push('\n');
            }
        }
    }
}

/// What a sensitive column's values become.
enum Proposal {
    Fake(&'static str),
    Null,
    /// A numeric column that a text fake can't fill.
    NullNumeric,
    /// A column of bits, which no fake can fill.
    NullBits,
    /// A reference follows the column, so its values can't change.
    Keep,
}

impl Proposal {
    fn yaml(&self) -> String {
        match self {
            Proposal::Fake(kind) => format!("{{ fake: {kind} }}"),
            Proposal::Null | Proposal::NullNumeric | Proposal::NullBits => "null".to_string(),
            Proposal::Keep => "keep".to_string(),
        }
    }

    /// Returns what follows "looks like ...": why this rule, when it is not obvious.
    fn reason(&self) -> &'static str {
        match self {
            Proposal::Fake(_) => "",
            Proposal::Null => "; NULL, or `{ value: Redacted }` if the column is NOT NULL",
            Proposal::NullNumeric => {
                "; NULL, since a fake of this kind is text and the column is numeric"
            }
            Proposal::NullBits => "; NULL, since no fake makes bits",
            Proposal::Keep => {
                "; kept, since a foreign key follows it and a fake would break the reference"
            }
        }
    }
}

/// Returns the proposal for a column that looks like `what`.
fn proposal_for(what: Sensitive, column: &str, family: TypeFamily) -> Proposal {
    let numeric = match family {
        TypeFamily::Bit | TypeFamily::BitString => return Proposal::NullBits,
        TypeFamily::WholeNumber | TypeFamily::Decimal | TypeFamily::Float | TypeFamily::Year => {
            true
        }
        TypeFamily::Text | TypeFamily::Binary | TypeFamily::DateTime | TypeFamily::Other => false,
    };
    let text = |kind: &'static str| {
        if numeric {
            Proposal::NullNumeric
        } else {
            Proposal::Fake(kind)
        }
    };
    let lowercase = column.to_lowercase();
    match what {
        Sensitive::Email => text("email"),
        Sensitive::Phone => text("phone"),
        Sensitive::Secret => Proposal::Null,
        Sensitive::Name if lowercase.contains("first") => text("first_name"),
        Sensitive::Name if lowercase.contains("last") || lowercase.contains("surname") => {
            text("last_name")
        }
        Sensitive::Name => text("name"),
        Sensitive::Birth => text("date_of_birth"),
        // Digits only, so they fit a numeric column.
        Sensitive::GovernmentId => Proposal::Fake("ssn"),
        Sensitive::Payment => Proposal::Fake("credit_card"),
    }
}

/// Picks how `table` reaches the sample. `child_key` is the key a table nothing points at may
/// follow with `of`.
fn reach_of<'a>(table: &'a SourceTable, child_key: Option<&'a ForeignKey>) -> Reach<'a> {
    if let Some(key) = child_key {
        return Reach::Child { key };
    }
    if table
        .estimated_rows
        .is_some_and(|rows| rows <= SMALL_TABLE_ROWS)
    {
        return Reach::Whole;
    }
    match since_column(table) {
        Some((column, choice)) => Reach::Since { column, choice },
        None => Reach::Newest {
            primary_key: &table.primary_key,
        },
    }
}

/// Returns the key a table that nothing points at follows with `of`: the one to its largest
/// parent, since a parent kept whole narrows nothing. A parent with no estimate counts as large.
fn child_key<'a>(
    name: &str,
    keys: Option<&Vec<&'a ForeignKey>>,
    schema: &Schema,
) -> Option<&'a ForeignKey> {
    let parent_rows = |key: &ForeignKey| {
        let rows = schema.tables[&key.parent.table].estimated_rows;
        (key.parent.table != name).then_some(rows.unwrap_or(u64::MAX))
    };
    let mut best: Option<(&ForeignKey, u64)> = None;
    for key in keys.into_iter().flatten() {
        let Some(rows) = parent_rows(key) else {
            continue;
        };
        if rows > SMALL_TABLE_ROWS && best.is_none_or(|(_, most)| rows > most) {
            best = Some((key, rows));
        }
    }
    best.map(|(key, _)| key)
}

/// Returns the column a `since` window reads: `created_at`, then `updated_at`, then the first
/// timestamp or date column that doesn't say something else, such as a birth date.
fn since_column(table: &SourceTable) -> Option<(&str, Choice)> {
    let stamps: Vec<&str> = table
        .columns
        .iter()
        .filter(|column| column.family == TypeFamily::DateTime)
        .map(|column| column.name.as_str())
        .collect();
    let named = |wanted: &str| stamps.iter().find(|name| name.eq_ignore_ascii_case(wanted));
    if let Some(name) = named("created_at") {
        return Some((name, Choice::Created));
    }
    if let Some(name) = named("updated_at") {
        return Some((name, Choice::Updated));
    }
    stamps
        .into_iter()
        .find(|name| {
            sensitive::classify(name).is_none()
                && !["deleted_at", "discarded_at"]
                    .iter()
                    .any(|stamp| name.eq_ignore_ascii_case(stamp))
        })
        .map(|name| (name, Choice::Other))
}

/// Lists the tables parents first, by name within each step. A foreign-key cycle has no first
/// table, so the first by name and with the fewest parents still unlisted goes next, and the
/// listing says which parents it came before.
fn listing<'a>(
    keys: &BTreeMap<&'a str, Vec<&'a ForeignKey>>,
    schema: &'a Schema,
) -> Vec<Listed<'a>> {
    // A table that points at itself is no cycle of its own: it orders nothing.
    let parents: BTreeMap<&str, BTreeSet<&str>> = schema
        .tables
        .keys()
        .map(|name| {
            let parents = keys
                .get(name.as_str())
                .into_iter()
                .flatten()
                .map(|key| key.parent.table.as_str())
                .filter(|parent| parent != name)
                .collect();
            (name.as_str(), parents)
        })
        .collect();
    let mut remaining: BTreeSet<&str> = parents.keys().copied().collect();
    let mut listing = Vec::with_capacity(remaining.len());
    while !remaining.is_empty() {
        let unlisted = |table: &str| -> Vec<&str> {
            parents[table]
                .iter()
                .copied()
                .filter(|parent| remaining.contains(parent))
                .collect()
        };
        let ready: Vec<&str> = remaining
            .iter()
            .copied()
            .filter(|table| unlisted(table).is_empty())
            .collect();
        if ready.is_empty() {
            let (table, unlisted_parents) = remaining
                .iter()
                .map(|table| (*table, unlisted(table)))
                .min_by_key(|(table, unlisted)| (unlisted.len(), *table))
                .expect("something remains");
            remaining.remove(table);
            listing.push(Listed {
                table,
                unlisted_parents,
            });
        } else {
            for table in ready {
                remaining.remove(table);
                listing.push(Listed {
                    table,
                    unlisted_parents: Vec::new(),
                });
            }
        }
    }
    listing
}

/// Writes a row estimate as a reader would say it: `~240`, `~12k`, `~2.4M`.
fn approx(rows: u64) -> String {
    match rows {
        0..1_000 => format!("~{rows}"),
        1_000..1_000_000 => format!("~{}k", rows / 1_000),
        _ => {
            let tenths = rows / 100_000;
            match tenths % 10 {
                0 => format!("~{}M", tenths / 10),
                tenth => format!("~{}.{tenth}M", tenths / 10),
            }
        }
    }
}

/// Returns the YAML of a reference: `{ order_id: orders.id }`, or for several columns, which a
/// list item holds, `{ tenant_id: orders.tenant_id, order_id: orders.id }`.
fn reference(key: &ForeignKey) -> String {
    let pairs: Vec<String> = key
        .columns
        .iter()
        .zip(key.parent.columns.iter())
        .map(|(column, parent)| {
            let value = if is_plain(&key.parent.table) && is_plain(parent) {
                format!("{}.{parent}", key.parent.table)
            } else {
                quoted(&format!("{}.{parent}", key.parent.table))
            };
            format!("{}: {value}", scalar(column))
        })
        .collect();
    format!("{{ {} }}", pairs.join(", "))
}

/// Returns `name` as YAML text: as it is when it reads as a plain word, quoted otherwise.
fn scalar(name: &str) -> String {
    if is_plain(name) {
        name.to_string()
    } else {
        quoted(name)
    }
}

/// Returns whether `name` is a plain YAML word that stays a string: letters, digits and
/// underscores, not starting with a digit, and not one YAML reads as a boolean or null.
fn is_plain(name: &str) -> bool {
    let mut chars = name.chars();
    let starts_well = chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_');
    starts_well
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !matches!(
            name.to_ascii_lowercase().as_str(),
            "true" | "false" | "null" | "yes" | "no" | "on" | "off" | "y" | "n"
        )
}

/// Returns `text` as a double-quoted YAML string.
fn quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::advice::lint::schema_warnings;
    use crate::config::{ColumnRef, Columns, Config};
    use crate::plan::Plan;
    use crate::schema::{Column, SourceTable};

    /// A table of a MySQL source.
    fn table(columns: &[(&str, &str)], primary_key: &[&str], rows: Option<u64>) -> SourceTable {
        table_of(Dialect::MySql, columns, primary_key, rows)
    }

    fn table_of(
        dialect: Dialect,
        columns: &[(&str, &str)],
        primary_key: &[&str],
        rows: Option<u64>,
    ) -> SourceTable {
        SourceTable {
            columns: columns
                .iter()
                .map(|(name, data_type)| Column::new(dialect, (*name).to_string(), data_type, None))
                .collect(),
            primary_key: primary_key
                .iter()
                .map(|column| (*column).to_string())
                .collect(),
            estimated_rows: rows,
        }
    }

    /// A table of an `id` and `columns`, with `rows` estimated.
    fn with(columns: &[(&str, &str)], rows: u64) -> SourceTable {
        let mut all = vec![("id", "bigint")];
        all.extend_from_slice(columns);
        table(&all, &["id"], Some(rows))
    }

    /// A table of only an `id`.
    fn plain(rows: u64) -> SourceTable {
        with(&[], rows)
    }

    fn columns(names: &[&str]) -> Columns {
        Columns::new(names.iter().map(|name| (*name).to_string()).collect())
    }

    /// A foreign key from `from`, a table and its columns, to `to`.
    fn key(from: (&str, &[&str]), to: (&str, &[&str])) -> ForeignKey {
        ForeignKey {
            name: format!("{}_{}_fk", from.0, from.1.join("_")),
            table: from.0.to_string(),
            columns: columns(from.1),
            parent: ColumnRef {
                table: to.0.to_string(),
                columns: columns(to.1),
            },
        }
    }

    fn schema(tables: Vec<(&str, SourceTable)>, foreign_keys: Vec<ForeignKey>) -> Schema {
        Schema {
            tables: tables
                .into_iter()
                .map(|(name, table)| (name.to_string(), table))
                .collect(),
            foreign_keys,
        }
    }

    /// Drafts `schema` for MySQL and checks the draft the way `tapas validate --strict` would,
    /// without a database: it must parse, plan, and have nothing to warn about.
    fn drafted(schema: &Schema) -> String {
        let yaml = draft(schema, Dialect::MySql).expect("the schema has tables");
        let config: Config = yaml
            .parse()
            .unwrap_or_else(|error| panic!("the draft isn't a valid config: {error}\n{yaml}"));
        assert_eq!(
            config.foreign_keys,
            Some(false),
            "the draft writes every reference out, so it must not also follow the keys:\n{yaml}"
        );
        let plan = Plan::try_new_with_foreign_keys(config, None, &[])
            .unwrap_or_else(|error| panic!("the draft doesn't plan: {error}\n{yaml}"));
        let mut tips = plan.warnings();
        tips.extend(schema_warnings(&plan, schema, &[]));
        assert!(tips.is_empty(), "the draft has warnings {tips:?}:\n{yaml}");
        yaml
    }

    /// The text of the sampler of `name`, from its comments to the line before the next one.
    fn sampler(yaml: &str, name: &str) -> String {
        let lines: Vec<&str> = yaml.lines().collect();
        let marker = format!("  - table: {name}");
        let at = lines
            .iter()
            .position(|line| *line == marker)
            .unwrap_or_else(|| panic!("no sampler for {name}:\n{yaml}"));
        let mut start = at;
        while start > 0 && lines[start - 1].starts_with("  #") {
            start -= 1;
        }
        let mut end = at + 1;
        while end < lines.len() && lines[end].starts_with("    ") {
            end += 1;
        }
        lines[start..end].join("\n")
    }

    #[test]
    fn a_table_up_to_the_small_limit_is_kept_whole() {
        let yaml = drafted(&schema(
            vec![
                ("countries", plain(SMALL_TABLE_ROWS)),
                ("regions", plain(240)),
            ],
            vec![],
        ));
        assert_eq!(
            sampler(&yaml, "countries"),
            "  # countries, ~10k rows: kept whole.\n  - table: countries\n    limit: all"
        );
        assert!(sampler(&yaml, "regions").contains("# regions, ~240 rows: kept whole."));
    }

    #[test]
    fn a_larger_table_takes_the_rows_inside_since_by_created_at_first() {
        let stamps = [
            ("occurred_at", "datetime"),
            ("updated_at", "datetime"),
            ("created_at", "datetime"),
        ];
        let yaml = drafted(&schema(
            vec![("events", with(&stamps, SMALL_TABLE_ROWS + 1))],
            vec![],
        ));
        assert_eq!(
            sampler(&yaml, "events"),
            "  # events, ~10k rows, too many to keep whole: the rows within --since, by \
             created_at.\n  - table: events\n    limit: { since: created_at }"
        );
    }

    #[test]
    fn updated_at_comes_next_and_then_any_timestamp_type() {
        let yaml = drafted(&schema(
            vec![
                (
                    "a_updated",
                    with(
                        &[("seen_at", "datetime"), ("updated_at", "timestamp")],
                        50_000,
                    ),
                ),
                (
                    "b_any",
                    table_of(
                        Dialect::Postgres,
                        &[
                            ("id", "bigint"),
                            ("n", "integer"),
                            ("logged", "timestamp without time zone"),
                        ],
                        &["id"],
                        Some(50_000),
                    ),
                ),
                ("c_date", with(&[("day", "date")], 50_000)),
            ],
            vec![],
        ));
        assert!(sampler(&yaml, "a_updated").contains("limit: { since: updated_at }"));
        assert!(sampler(&yaml, "a_updated").contains("it has no created_at"));
        assert!(sampler(&yaml, "b_any").contains("limit: { since: logged }"));
        assert!(sampler(&yaml, "c_date").contains("limit: { since: day }"));
    }

    #[test]
    fn a_column_that_only_looks_like_a_window_is_not_one() {
        // A birth date or a soft-delete stamp says nothing about how recent a row is.
        let yaml = drafted(&schema(
            vec![(
                "people",
                with(
                    &[
                        ("date_of_birth", "date"),
                        ("deleted_at", "datetime"),
                        ("created", "text"),
                    ],
                    50_000,
                ),
            )],
            vec![],
        ));
        assert!(sampler(&yaml, "people").contains("order_by: id DESC\n    limit: 100"));
    }

    #[test]
    fn a_larger_table_without_a_timestamp_takes_its_newest_rows_by_primary_key() {
        let composite = table(
            &[("tenant", "int"), ("number", "int")],
            &["tenant", "number"],
            Some(50_000),
        );
        let yaml = drafted(&schema(
            vec![
                ("logs", with(&[("line", "text")], 50_000)),
                ("slots", composite),
                ("loose", table(&[("line", "text")], &[], Some(50_000))),
            ],
            vec![],
        ));
        assert_eq!(
            sampler(&yaml, "logs"),
            "  # logs, ~50k rows, too many to keep whole: no timestamp column, so the newest 100 \
             by primary key.\n  - table: logs\n    order_by: id DESC\n    limit: 100"
        );
        assert!(sampler(&yaml, "slots").contains("order_by: tenant DESC, number DESC\n"));
        let loose = sampler(&yaml, "loose");
        assert!(
            loose.contains("no primary key either, so any 100 rows"),
            "{loose}"
        );
        assert!(
            !loose.contains("order_by"),
            "there is nothing to order by:\n{loose}"
        );
    }

    #[test]
    fn a_table_with_no_estimate_is_treated_as_large() {
        let none = table(&[("id", "bigint")], &["id"], None);
        let yaml = drafted(&schema(vec![("fresh", none)], vec![]));
        let fresh = sampler(&yaml, "fresh");
        assert!(
            fresh.contains("no row estimate yet, so treated as large"),
            "{fresh}"
        );
        assert!(fresh.contains("limit: 100"), "bounded, not whole:\n{fresh}");
    }

    #[test]
    fn order_by_quotes_a_name_the_source_would_misread() {
        let odd = table(&[("Order No", "int")], &["Order No"], Some(50_000));
        let schema = schema(vec![("odd", odd)], vec![]);
        let mysql = draft(&schema, Dialect::MySql).expect("a table");
        assert!(mysql.contains("order_by: \"`Order No` DESC\"\n"), "{mysql}");
        let postgres = draft(&schema, Dialect::Postgres).expect("a table");
        assert!(
            postgres.contains("order_by: \"\\\"Order No\\\" DESC\"\n"),
            "{postgres}"
        );
    }

    #[test]
    fn a_table_with_foreign_keys_follows_each_parent_that_is_not_kept_whole() {
        let yaml = drafted(&schema(
            vec![
                ("countries", plain(200)),
                (
                    "users",
                    with(
                        &[("country_id", "bigint"), ("created_at", "datetime")],
                        90_000,
                    ),
                ),
                (
                    "orders",
                    with(
                        &[
                            ("user_id", "bigint"),
                            ("country_id", "bigint"),
                            ("created_at", "datetime"),
                        ],
                        2_000_000,
                    ),
                ),
                ("line_items", with(&[("order_id", "bigint")], 5_000_000)),
            ],
            vec![
                key(("users", &["country_id"]), ("countries", &["id"])),
                key(("orders", &["user_id"]), ("users", &["id"])),
                key(("orders", &["country_id"]), ("countries", &["id"])),
                key(("line_items", &["order_id"]), ("orders", &["id"])),
            ],
        ));
        let orders = sampler(&yaml, "orders");
        assert!(
            orders.contains("    deps:\n      - { user_id: users.id }"),
            "{orders}"
        );
        assert!(
            orders.contains("country_id -> countries: kept whole, so no deps needed"),
            "a parent kept whole needs no deps, and the comment says so:\n{orders}"
        );
        assert!(!orders.contains("countries.id"), "{orders}");
        let users = sampler(&yaml, "users");
        assert!(
            users.contains("country_id -> countries: kept whole"),
            "{users}"
        );
        assert!(!users.contains("deps:"), "no entry to list:\n{users}");
    }

    #[test]
    fn a_composite_foreign_key_is_one_reference() {
        let yaml = drafted(&schema(
            vec![
                (
                    "members",
                    table(
                        &[
                            ("tenant_id", "bigint"),
                            ("id", "bigint"),
                            ("created_at", "datetime"),
                        ],
                        &["tenant_id", "id"],
                        Some(90_000),
                    ),
                ),
                (
                    "notes",
                    with(
                        &[
                            ("tenant_id", "bigint"),
                            ("member_id", "bigint"),
                            ("created_at", "datetime"),
                        ],
                        90_000,
                    ),
                ),
                (
                    "replies",
                    with(&[("tenant_id", "bigint"), ("note_id", "bigint")], 90_000),
                ),
            ],
            vec![
                key(
                    ("notes", &["tenant_id", "member_id"]),
                    ("members", &["tenant_id", "id"]),
                ),
                key(("replies", &["note_id"]), ("notes", &["id"])),
            ],
        ));
        assert!(
            sampler(&yaml, "notes")
                .contains("- { tenant_id: members.tenant_id, member_id: members.id }"),
            "{yaml}"
        );
    }

    #[test]
    fn a_table_nothing_points_at_takes_the_rows_of_a_sampled_parent_with_of() {
        let yaml = drafted(&schema(
            vec![
                ("products", plain(300)),
                ("orders", with(&[("created_at", "datetime")], 2_000_000)),
                (
                    "line_items",
                    with(
                        &[("order_id", "bigint"), ("product_id", "bigint")],
                        5_000_000,
                    ),
                ),
            ],
            vec![
                key(("line_items", &["order_id"]), ("orders", &["id"])),
                key(("line_items", &["product_id"]), ("products", &["id"])),
            ],
        ));
        assert_eq!(
            sampler(&yaml, "line_items"),
            "  # line_items, ~5M rows: nothing points at it, so it takes the rows of the orders \
             already sampled (`of`) and has no limit of its own.\n  \
             # product_id -> products: kept whole, so no deps needed.\n  \
             - table: line_items\n    of: { order_id: orders.id }"
        );
    }

    #[test]
    fn a_child_whose_parents_are_all_kept_whole_has_a_limit_of_its_own() {
        let yaml = drafted(&schema(
            vec![
                ("users", plain(300)),
                (
                    "sessions",
                    with(
                        &[("user_id", "bigint"), ("created_at", "datetime")],
                        5_000_000,
                    ),
                ),
                ("tags", with(&[("user_id", "bigint")], 40)),
            ],
            vec![
                key(("sessions", &["user_id"]), ("users", &["id"])),
                key(("tags", &["user_id"]), ("users", &["id"])),
            ],
        ));
        let sessions = sampler(&yaml, "sessions");
        assert!(
            sessions.contains("limit: { since: created_at }"),
            "{sessions}"
        );
        assert!(
            !sessions.contains("of:"),
            "`of` users would copy every row:\n{sessions}"
        );
        assert!(sampler(&yaml, "tags").contains("limit: all"));
    }

    #[test]
    fn parents_are_listed_before_their_children() {
        let yaml = drafted(&schema(
            vec![
                ("a_items", with(&[("order_id", "bigint")], 50_000)),
                ("b_orders", with(&[("user_id", "bigint")], 50_000)),
                ("c_users", plain(50_000)),
            ],
            vec![
                key(("a_items", &["order_id"]), ("b_orders", &["id"])),
                key(("b_orders", &["user_id"]), ("c_users", &["id"])),
            ],
        ));
        let at = |name: &str| yaml.find(&format!("  - table: {name}\n")).expect("listed");
        assert!(
            at("c_users") < at("b_orders") && at("b_orders") < at("a_items"),
            "{yaml}"
        );
    }

    #[test]
    fn a_cycle_is_broken_by_name_and_the_comment_says_so() {
        let yaml = drafted(&schema(
            vec![
                ("accounts", with(&[("owner_id", "bigint")], 50_000)),
                ("users", with(&[("account_id", "bigint")], 50_000)),
            ],
            vec![
                key(("accounts", &["owner_id"]), ("users", &["id"])),
                key(("users", &["account_id"]), ("accounts", &["id"])),
            ],
        ));
        let accounts = sampler(&yaml, "accounts");
        assert!(
            accounts.contains("foreign-key cycle: accounts points at users, listed after it"),
            "the first table by name is listed first and the comment names the edge:\n{accounts}"
        );
        assert!(yaml.find("table: accounts") < yaml.find("table: users"));
        // Both references are still followed: tapas runs a cycle in rounds.
        assert!(accounts.contains("- { owner_id: users.id }"), "{accounts}");
        assert!(sampler(&yaml, "users").contains("- { account_id: accounts.id }"));
        // The same schema drafts the same text.
        assert_eq!(
            yaml,
            drafted(&schema(
                vec![
                    ("users", with(&[("account_id", "bigint")], 50_000)),
                    ("accounts", with(&[("owner_id", "bigint")], 50_000)),
                ],
                vec![
                    key(("users", &["account_id"]), ("accounts", &["id"])),
                    key(("accounts", &["owner_id"]), ("users", &["id"])),
                ],
            ))
        );
    }

    #[test]
    fn a_table_that_points_at_itself_does_not_loop() {
        let yaml = drafted(&schema(
            vec![
                ("employees", with(&[("manager_id", "bigint")], 50_000)),
                ("teams", with(&[("lead_id", "bigint")], 40)),
                ("badges", with(&[("holder_id", "bigint")], 50)),
            ],
            vec![
                key(("employees", &["manager_id"]), ("employees", &["id"])),
                key(("teams", &["lead_id"]), ("teams", &["id"])),
                key(("badges", &["holder_id"]), ("employees", &["id"])),
            ],
        ));
        let employees = sampler(&yaml, "employees");
        assert!(
            employees.contains("- { manager_id: employees.id }"),
            "{employees}"
        );
        assert!(
            !employees.contains("cycle"),
            "a self reference orders nothing:\n{employees}"
        );
        let teams = sampler(&yaml, "teams");
        assert!(
            teams.contains("manager") || teams.contains("lead_id -> teams: kept whole"),
            "{teams}"
        );
    }

    #[test]
    fn a_sensitive_column_gets_an_active_rule_that_says_it_needs_review() {
        let users = with(
            &[
                ("email", "varchar"),
                ("first_name", "varchar"),
                ("last_name", "varchar"),
                ("full_name", "varchar"),
                ("phone", "varchar"),
                ("password_digest", "varchar"),
                ("ssn", "varchar"),
                ("birth_date", "date"),
                ("card_number_credit_card", "varchar"),
                ("email_id", "bigint"),
            ],
            100,
        );
        let yaml = drafted(&schema(vec![("users", users)], vec![]));
        let rules = [
            "      email: { fake: email }",
            "      first_name: { fake: first_name }",
            "      last_name: { fake: last_name }",
            "      full_name: { fake: name }",
            "      phone: { fake: phone }",
            "      password_digest: null",
            "      ssn: { fake: ssn }",
            "      birth_date: { fake: date_of_birth }",
            "      card_number_credit_card: { fake: credit_card }",
        ];
        for rule in rules {
            assert!(yaml.contains(rule), "missing `{rule}`:\n{yaml}");
        }
        assert!(
            !yaml.contains("email_id:"),
            "a column that only points at an email isn't one"
        );
        assert!(
            yaml.contains("sanitize:\n  tables:\n    users:\n"),
            "{yaml}"
        );
        assert!(yaml.contains("Review every rule"), "{yaml}");
    }

    #[test]
    fn a_sensitive_column_a_reference_follows_is_kept() {
        let accounts = table(
            &[("email", "varchar"), ("full_name", "varchar")],
            &["email"],
            Some(50_000),
        );
        let invites = with(&[("account_email", "varchar")], 50_000);
        let yaml = drafted(&schema(
            vec![("accounts", accounts), ("invites", invites)],
            vec![key(
                ("invites", &["account_email"]),
                ("accounts", &["email"]),
            )],
        ));
        assert!(
            yaml.contains("      email: keep"),
            "changing it would break the reference:\n{yaml}"
        );
        assert!(yaml.contains("      account_email: keep"), "{yaml}");
        assert!(yaml.contains("      full_name: { fake: name }"), "{yaml}");
    }

    #[test]
    fn a_numeric_sensitive_column_gets_no_text_fake() {
        let people = with(&[("phone", "bigint"), ("ssn", "int")], 100);
        let yaml = drafted(&schema(vec![("people", people)], vec![]));
        assert!(
            yaml.contains("      phone: null"),
            "a phone fake is text:\n{yaml}"
        );
        assert!(
            yaml.contains("      ssn: { fake: ssn }"),
            "an ssn fake is digits:\n{yaml}"
        );
    }

    #[test]
    fn a_sensitive_bit_column_that_holds_a_number_gets_no_fake() {
        let people = with(
            &[("phone", "bit"), ("ssn", "bit"), ("credit_card", "bit")],
            100,
        );
        let yaml = drafted(&schema(vec![("people", people)], vec![]));
        for rule in [
            "      phone: null  # looks like a phone number; NULL, since no fake makes bits",
            "      ssn: null  # looks like a government ID; NULL, since no fake makes bits",
            "      credit_card: null  # looks like payment details; NULL, since no fake makes bits",
        ] {
            assert!(yaml.contains(rule), "the draft lacks `{rule}`:\n{yaml}");
        }
    }

    #[test]
    fn with_nothing_sensitive_it_says_so_and_adds_no_rules() {
        let yaml = drafted(&schema(vec![("things", plain(5))], vec![]));
        assert!(!yaml.contains("\nsanitize:"), "{yaml}");
        assert!(yaml.contains("no column name looks sensitive"), "{yaml}");
    }

    #[test]
    fn a_name_yaml_would_misread_is_quoted() {
        let odd = table(&[("on", "int"), ("my col", "int")], &[], Some(5));
        let yaml = drafted(&schema(vec![("no", odd), ("my table", plain(5))], vec![]));
        assert!(yaml.contains("  - table: \"no\"\n"), "{yaml}");
        assert!(
            yaml.contains("  - table: my table\n") || yaml.contains("  - table: \"my table\"\n"),
            "{yaml}"
        );
    }

    #[test]
    fn the_header_says_what_was_read_and_how_to_run_the_draft() {
        let plain_schema = schema(vec![("things", plain(5))], vec![]);
        let yaml = drafted(&plain_schema);
        assert!(
            yaml.starts_with("# tapas.yml, drafted by `tapas init`"),
            "{yaml}"
        );
        assert!(yaml.contains("No row was read"), "{yaml}");
        assert!(
            yaml.contains("tapas validate tapas.yml --strict --source"),
            "{yaml}"
        );
        assert!(yaml.contains("Views are left out"), "{yaml}");
        assert!(
            !yaml.contains("--since"),
            "nothing in it needs --since:\n{yaml}"
        );

        let windowed = schema(
            vec![("things", with(&[("created_at", "datetime")], 50_000))],
            vec![],
        );
        assert!(
            drafted(&windowed).contains("--since '2 weeks'"),
            "a window needs --since"
        );
    }

    #[test]
    fn a_schema_without_tables_is_an_error() {
        let error = draft(&Schema::default(), Dialect::MySql).expect_err("nothing to sample");
        assert_eq!(
            error.to_string(),
            "the source has no tables, so there is nothing to sample"
        );
    }
}
