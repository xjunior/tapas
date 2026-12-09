//! Decides what each sanitized column's values become, and rewrites rows' values to match.
//!
//! Rules are checked against the source's columns once, before anything is extracted, so a typo
//! or a rule that would break a reference stops the run before it writes a row.

pub mod fake;
pub mod in_place;
mod rules;
mod seed;
mod values;

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};

use self::rules::{Action, Piece, Sanitized, resolve};
use crate::config::{Rule, Sanitize};
use crate::db::Dialect;
use crate::plan::Plan;
use crate::schema::{Column, TypeFamily};
use crate::sql;

pub use self::rules::followed_columns;
pub use self::seed::Seed;
pub use self::values::{Placed, Scratch};

#[cfg(test)]
use self::fake::Fake;
#[cfg(test)]
use crate::config::Replacement;
#[cfg(test)]
use crate::schema::ForeignKey;
#[cfg(test)]
use crate::sql::Kind;

/// A column an in-place sanitize rewrites, and the SQL expression that makes its new value.
#[derive(Debug, Clone, PartialEq)]
pub struct Assignment {
    /// The column's name.
    pub column: String,
    /// The new value, which can read the row's current values.
    pub expression: String,
}

/// Every table's sanitized columns, and the seed fakes start from.
#[derive(Debug, Clone, PartialEq)]
pub struct Sanitizer {
    seed: Seed,
    dialect: Dialect,
    tables: BTreeMap<String, Vec<Sanitized>>,
}

impl Default for Sanitizer {
    /// Sanitizes nothing.
    fn default() -> Self {
        Self {
            seed: Seed(0),
            dialect: Dialect::default(),
            tables: BTreeMap::new(),
        }
    }
}

impl Sanitizer {
    /// Works out what the plan's rules do to each of its tables, given the source's `columns`
    /// per table and the `dialect` it speaks. Fails on a rule that names a column the table lacks, would break a reference,
    /// or writes something the column can't hold.
    pub fn try_new(
        plan: &Plan,
        columns: &BTreeMap<String, Vec<Column>>,
        dialect: Dialect,
        seed: Seed,
    ) -> Result<Self> {
        let tables = plan.tables.keys().map(String::as_str);
        Self::try_new_for(
            &plan.sanitize,
            tables,
            |table| plan.references(table),
            columns,
            dialect,
            seed,
        )
    }

    /// Like [`Sanitizer::try_new`], for any `tables`, with `references` saying which columns of
    /// a table a reference follows.
    pub fn try_new_for<'tables, 'refs>(
        rules: &Sanitize,
        tables: impl IntoIterator<Item = &'tables str>,
        references: impl Fn(&str) -> BTreeSet<&'refs str>,
        columns: &BTreeMap<String, Vec<Column>>,
        dialect: Dialect,
        seed: Seed,
    ) -> Result<Self> {
        let mut sanitized_tables = BTreeMap::new();
        for table in tables {
            let own: &[Rule] = rules.tables.get(table).map_or(&[], Vec::as_slice);
            if own.is_empty() && rules.columns.is_empty() {
                continue;
            }
            let Some(table_columns) = columns.get(table) else {
                if let Some(rule) = own.first() {
                    bail!(
                        "{}: sanitize.tables.{table}: the source has no table {table}",
                        rule.file
                    );
                }
                continue;
            };
            let sanitized = resolve(
                dialect,
                table,
                own,
                &rules.columns,
                &references(table),
                table_columns,
            )?;
            if !sanitized.is_empty() {
                sanitized_tables.insert(table.to_string(), sanitized);
            }
        }
        Ok(Self {
            seed,
            dialect,
            tables: sanitized_tables,
        })
    }

    /// Returns the tables that have a sanitized column, in name order.
    pub fn tables(&self) -> impl Iterator<Item = &str> {
        self.tables.keys().map(String::as_str)
    }

    /// Returns what each sanitized column of `table` becomes, as SQL expressions over the row's
    /// current values, for an `UPDATE` that sanitizes in place. NULL and empty values stay as
    /// they are.
    #[must_use]
    pub fn assignments(&self, table: &str) -> Vec<Assignment> {
        let sanitized = self.tables.get(table).map_or(&[][..], Vec::as_slice);
        sanitized
            .iter()
            .map(|column| Assignment {
                column: column.column.clone(),
                expression: self.expression(column),
            })
            .collect()
    }

    /// Writes what `column`'s values become as an expression.
    fn expression(&self, column: &Sanitized) -> String {
        let dialect = self.dialect;
        let name = sql::identifier(dialect, &column.column);
        let body = match &column.action {
            Action::Literal(literal) if literal == sql::NULL => return "NULL".to_string(),
            Action::Literal(literal) => String::from_utf8_lossy(literal).into_owned(),
            Action::Fake(fake) => {
                let made = sql::fake_expression(dialect, *fake, &name);
                // Fakes are ASCII, so this cuts between characters. A strict database refuses
                // what is too long instead.
                match column.max_chars {
                    Some(max) => format!("LEFT({made}, {max})"),
                    None => made,
                }
            }
            Action::Template(pieces) => {
                let (open, separator, close) = dialect.concat();
                let mut text = String::from_utf8_lossy(open).into_owned();
                for (index, piece) in pieces.iter().enumerate() {
                    if index > 0 {
                        text.push_str(&String::from_utf8_lossy(separator));
                    }
                    match piece {
                        Piece::Literal(literal) => text.push_str(&String::from_utf8_lossy(literal)),
                        Piece::Column(other) => text.push_str(&sql::identifier(dialect, other)),
                    }
                }
                text.push_str(&String::from_utf8_lossy(close));
                match column.max_chars {
                    Some(max) => format!("LEFT({text}, {max})"),
                    None => text,
                }
            }
        };
        let body = dialect.assigned(body, column.family, &column.data_type);
        // Comparing a number, date or UUID with '' fails or means something else.
        let blank = if matches!(column.family, TypeFamily::Text | TypeFamily::Binary) {
            format!("{name} IS NULL OR {name} = ''")
        } else {
            format!("{name} IS NULL")
        };
        format!("CASE WHEN {blank} THEN {name} ELSE {body} END")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn plan(yaml: &str) -> Result<Plan> {
        let config: Config = yaml.parse()?;
        Plan::try_new(config, None)
    }

    /// A MySQL `varchar` column.
    fn text(name: &str, max_chars: u64) -> Column {
        typed(Dialect::MySql, name, "varchar", Some(max_chars))
    }

    /// A MySQL `bigint` column.
    fn number(name: &str) -> Column {
        typed(Dialect::MySql, name, "bigint", None)
    }

    fn seed() -> Seed {
        "test".parse().expect("a seed")
    }

    /// Sanitizes `rows` of `table` (literals as strings), whose columns are all text but `id`.
    fn sanitize(
        sanitizer: &Sanitizer,
        table: &str,
        names: &[&str],
        rows: &[&[&str]],
    ) -> Result<Vec<Vec<String>>> {
        let names: Vec<String> = names.iter().map(|name| name.to_string()).collect();
        let kinds: Vec<Kind> = names
            .iter()
            .map(|name| {
                if name == "id" {
                    Kind::Number
                } else {
                    Kind::Text
                }
            })
            .collect();
        let placed = sanitizer.place(table, &names, &kinds)?;
        let mut scratch = Scratch::default();
        let mut out = Vec::new();
        for row in rows {
            let mut row: Vec<Vec<u8>> = row.iter().map(|value| value.as_bytes().to_vec()).collect();
            placed.apply(&mut row, &mut scratch);
            out.push(
                row.into_iter()
                    .map(|value| String::from_utf8(value).expect("UTF-8"))
                    .collect(),
            );
        }
        Ok(out)
    }

    const PEOPLE: &str = r#"
samplers:
  - table: users
    limit: all
  - table: contacts
    limit: all
sanitize:
  columns:
    "*_id": keep
    "*email*": { fake: email }
    notes: { value: "Redacted" }
    "*notes*": null
  tables:
    users:
      notes: keep
      "*name*": { fake: first_name }
      login: { template: "user_{id}" }
"#;

    fn people() -> Result<Sanitizer> {
        people_seeded(seed())
    }

    fn people_seeded(seed: Seed) -> Result<Sanitizer> {
        let columns = BTreeMap::from([
            (
                "users".to_string(),
                vec![
                    number("id"),
                    text("email", 255),
                    text("first_name", 40),
                    text("login", 20),
                    text("notes", 255),
                    text("legacy_notes", 255),
                    text("external_id", 40),
                ],
            ),
            (
                "contacts".to_string(),
                vec![number("id"), text("email_address", 255), text("notes", 255)],
            ),
        ]);
        Sanitizer::try_new(&plan(PEOPLE)?, &columns, Dialect::MySql, seed)
    }

    fn typed(dialect: Dialect, name: &str, data_type: &str, max_chars: Option<u64>) -> Column {
        Column::new(dialect, name.to_string(), data_type, max_chars)
    }

    fn assignments(yaml: &str, dialect: Dialect, columns: Vec<Column>) -> Result<Vec<Assignment>> {
        let columns = BTreeMap::from([("users".to_string(), columns)]);
        let sanitizer = Sanitizer::try_new(&plan(yaml)?, &columns, dialect, seed())?;
        Ok(sanitizer.assignments("users"))
    }

    const UPDATE_USERS: &str =
        "samplers:\n  - table: users\n    limit: all\nsanitize:\n  tables:\n    users:\n";

    #[test]
    fn assigns_a_fake_unless_the_value_is_blank() -> Result<()> {
        let yaml = format!("{UPDATE_USERS}      email: {{ fake: email }}\n");
        let found = assignments(
            &yaml,
            Dialect::MySql,
            vec![number("id"), text("email", 255)],
        )?;
        let fake = crate::sql::fake_expression(Dialect::MySql, Fake::Email, "`email`");
        assert_eq!(
            found,
            [Assignment {
                column: "email".to_string(),
                expression: format!(
                    "CASE WHEN `email` IS NULL OR `email` = '' THEN `email` ELSE LEFT({fake}, 255) END"
                ),
            }]
        );
        Ok(())
    }

    #[test]
    fn assigns_null_without_a_guard() -> Result<()> {
        let yaml = format!("{UPDATE_USERS}      birthday: null\n");
        let found = assignments(
            &yaml,
            Dialect::MySql,
            vec![typed(Dialect::MySql, "birthday", "date", None)],
        )?;
        assert_eq!(found[0].expression, "NULL");
        Ok(())
    }

    #[test]
    fn only_text_columns_are_compared_with_an_empty_string() -> Result<()> {
        let yaml =
            format!("{UPDATE_USERS}      score: {{ value: 7 }}\n      born: {{ value: x }}\n");
        let found = assignments(
            &yaml,
            Dialect::MySql,
            vec![number("score"), typed(Dialect::MySql, "born", "date", None)],
        )?;
        assert_eq!(
            found[0].expression,
            "CASE WHEN `score` IS NULL THEN `score` ELSE '7' END"
        );
        assert!(
            !found[1].expression.contains("= ''"),
            "{}",
            found[1].expression
        );
        Ok(())
    }

    #[test]
    fn assigns_a_template_cut_to_the_column() -> Result<()> {
        let yaml = format!("{UPDATE_USERS}      login: {{ template: \"user_{{id}}\" }}\n");
        let found = assignments(&yaml, Dialect::MySql, vec![number("id"), text("login", 20)])?;
        assert_eq!(
            found[0].expression,
            "CASE WHEN `login` IS NULL OR `login` = '' THEN `login` ELSE LEFT(CONCAT('user_', `id`), 20) END"
        );
        Ok(())
    }

    #[test]
    fn postgres_casts_what_a_text_expression_makes_to_the_column_type() -> Result<()> {
        let yaml = format!(
            "{UPDATE_USERS}      ssn: {{ fake: ssn }}\n      born: {{ fake: date_of_birth }}\n"
        );
        let found = assignments(
            &yaml,
            Dialect::Postgres,
            vec![
                typed(Dialect::Postgres, "ssn", "integer", None),
                typed(Dialect::Postgres, "born", "date", None),
            ],
        )?;
        assert!(
            found[0].expression.contains("ELSE CAST(CAST("),
            "{}",
            found[0].expression
        );
        assert!(
            found[0].expression.ends_with(" AS numeric) END"),
            "{}",
            found[0].expression
        );
        assert!(
            found[1].expression.ends_with(" AS date) END"),
            "{}",
            found[1].expression
        );
        assert!(
            !found[1].expression.contains("= ''"),
            "{}",
            found[1].expression
        );
        Ok(())
    }

    #[test]
    fn cuts_a_fake_to_the_column_so_a_strict_database_accepts_it() -> Result<()> {
        let yaml = format!("{UPDATE_USERS}      email: {{ fake: email }}\n");
        for (dialect, varchar) in [
            (Dialect::MySql, "varchar"),
            (Dialect::Postgres, "character varying"),
        ] {
            let email = typed(dialect, "email", varchar, Some(20));
            let found = assignments(&yaml, dialect, vec![email])?;
            let fake = crate::sql::fake_expression(
                dialect,
                Fake::Email,
                &crate::sql::identifier(dialect, "email"),
            );
            assert!(
                found[0]
                    .expression
                    .ends_with(&format!("ELSE LEFT({fake}, 20) END")),
                "{}",
                found[0].expression
            );
        }
        Ok(())
    }

    #[test]
    fn postgres_turns_text_into_bytes_for_a_bytea_column() -> Result<()> {
        let yaml = format!("{UPDATE_USERS}      token: {{ fake: credit_card }}\n");
        let found = assignments(
            &yaml,
            Dialect::Postgres,
            vec![typed(Dialect::Postgres, "token", "bytea", None)],
        )?;
        assert!(
            found[0].expression.contains("ELSE convert_to("),
            "{}",
            found[0].expression
        );
        assert!(
            found[0].expression.ends_with(", 'UTF8') END"),
            "{}",
            found[0].expression
        );
        assert!(
            found[0].expression.contains("\"token\" = ''"),
            "bytea is compared with ''"
        );
        Ok(())
    }

    #[test]
    fn lists_the_tables_that_have_something_to_sanitize() -> Result<()> {
        let sanitizer = people()?;
        assert_eq!(
            sanitizer.tables().collect::<Vec<_>>(),
            ["contacts", "users"]
        );
        Ok(())
    }

    #[test]
    fn finds_the_columns_that_references_follow_on_both_sides() -> Result<()> {
        let config: Config = "samplers:
  - table: orders
    limit: all
    deps:
      user_id: users.id
  - table: line_items
    name: items
    of:
      order_id: orders.id
  - table: notes
    limit: all
    deps:
      item_id: items.id
"
        .parse()?;
        let foreign_keys = [ForeignKey {
            name: "orders_shop".to_string(),
            table: "orders".to_string(),
            columns: crate::config::Columns::new(vec!["shop_id".to_string()]),
            parent: crate::config::ColumnRef {
                table: "shops".to_string(),
                columns: crate::config::Columns::new(vec!["id".to_string()]),
            },
        }];
        let found = followed_columns(&config.samplers, &foreign_keys);
        let columns =
            |table: &str| -> Vec<&str> { found[table].iter().map(String::as_str).collect() };
        assert_eq!(columns("orders"), ["id", "shop_id", "user_id"]);
        assert_eq!(columns("users"), ["id"]);
        assert_eq!(columns("shops"), ["id"]);
        assert_eq!(columns("line_items"), ["id", "order_id"]);
        assert_eq!(columns("notes"), ["item_id"]);
        Ok(())
    }

    #[test]
    fn picks_the_most_specific_rule() -> Result<()> {
        let sanitizer = people()?;
        let rows = sanitize(
            &sanitizer,
            "users",
            &USERS,
            &[&["7", "'ana@x.com'", "'Ana'", "'ana'", "'n'", "'old'", "'e7'"]],
        )?;
        let row = &rows[0];
        assert_eq!(row[0], "7", "id has no rule");
        assert!(
            row[1].contains("@example."),
            "the global glob fakes email: {row:?}"
        );
        assert_ne!(row[2], "'Ana'", "the table's glob fakes first_name");
        assert_eq!(row[3], "LEFT(CONCAT('user_', 7), 20)", "the template");
        assert_eq!(row[4], "'n'", "the table's keep wins over the global value");
        assert_eq!(row[5], "NULL", "the global glob");
        assert_eq!(row[6], "'e7'", "the global keep comes first");

        let rows = sanitize(
            &sanitizer,
            "contacts",
            &["id", "email_address", "notes"],
            &[&["1", "'x'", "'secret'"]],
        )?;
        assert_eq!(
            rows[0][2], "'Redacted'",
            "the global exact name wins over the global glob listed after it"
        );
        Ok(())
    }

    const USERS: [&str; 7] = [
        "id",
        "email",
        "first_name",
        "login",
        "notes",
        "legacy_notes",
        "external_id",
    ];

    #[test]
    fn leaves_null_and_empty_values_alone() -> Result<()> {
        let blank = ["1", "NULL", "''", "NULL", "''", "NULL", "''"];
        let rows = sanitize(&people()?, "users", &USERS, &[&blank])?;
        assert_eq!(rows[0], blank);
        Ok(())
    }

    #[test]
    fn the_same_value_gets_the_same_fake_everywhere() -> Result<()> {
        let sanitizer = people()?;
        let users_input = [
            ["1", "'ana@x.com'", "NULL", "NULL", "NULL", "NULL", "NULL"],
            ["2", "'bo@x.com'", "NULL", "NULL", "NULL", "NULL", "NULL"],
            ["3", "'ANA@x.com'", "NULL", "NULL", "NULL", "NULL", "NULL"],
        ];
        let rows: Vec<&[&str]> = users_input.iter().map(|row| &row[..]).collect();
        let users = sanitize(&sanitizer, "users", &USERS, &rows)?;
        let contacts = sanitize(
            &sanitizer,
            "contacts",
            &["id", "email_address", "notes"],
            &[&["9", "'ana@x.com'", "NULL"]],
        )?;
        assert_eq!(
            users[0][1], contacts[0][1],
            "the same email in another table and column"
        );
        assert_eq!(users[0][1], users[2][1], "case doesn't matter");
        assert_ne!(users[0][1], users[1][1], "another email gets another fake");

        let reseeded = people_seeded("another".parse().map_err(anyhow::Error::msg)?)?;
        let again = sanitize(&reseeded, "users", &USERS, &[&users_input[0]])?;
        assert_ne!(again[0][1], users[0][1], "another seed makes other fakes");
        Ok(())
    }

    #[test]
    fn reads_binary_and_numeric_values_by_what_they_hold() -> Result<()> {
        let config = plan(
            "samplers:\n  - table: t\n    limit: all\nsanitize:\n  columns:\n    \"*\": { fake: ssn }\n",
        )?;
        let columns = BTreeMap::from([(
            "t".to_string(),
            vec![number("a"), text("b", 20), text("c", 20)],
        )]);
        let sanitizer = Sanitizer::try_new(&config, &columns, Dialect::MySql, seed())?;
        let names = ["a".to_string(), "b".to_string(), "c".to_string()];
        let placed = sanitizer.place("t", &names, &[Kind::Number, Kind::Text, Kind::Binary])?;
        // 123456789 as a number, as text, and as binary.
        let mut row = vec![
            b"123456789".to_vec(),
            b"'123456789'".to_vec(),
            b"X'313233343536373839'".to_vec(),
        ];
        placed.apply(&mut row, &mut Scratch::default());
        assert!(row[0] == row[1] && row[1] == row[2], "{row:?}");
        Ok(())
    }

    #[test]
    fn cuts_fakes_to_fit() -> Result<()> {
        let config = plan(
            "samplers:\n  - table: t\n    limit: all\nsanitize:\n  columns:\n    email: { fake: email }\n",
        )?;
        let columns = BTreeMap::from([("t".to_string(), vec![text("email", 6)])]);
        let sanitizer = Sanitizer::try_new(&config, &columns, Dialect::MySql, seed())?;
        let rows = sanitize(&sanitizer, "t", &["email"], &[&["'someone@x.com'"]])?;
        assert_eq!(
            rows[0][0].len(),
            8,
            "six characters and two quotes: {rows:?}"
        );
        Ok(())
    }

    fn error(yaml: &str, columns: Vec<Column>) -> String {
        let columns = BTreeMap::from([("users".to_string(), columns)]);
        let result =
            plan(yaml).and_then(|plan| Sanitizer::try_new(&plan, &columns, Dialect::MySql, seed()));
        match result {
            Ok(sanitizer) => panic!("expected an error, got {sanitizer:?}"),
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn rejects_rules_that_break_references() {
        let message = error(
            r#"
samplers:
  - table: users
    limit: all
  - table: orders
    limit: all
    deps:
      user_email: users.email
sanitize:
  columns:
    "*email*": { fake: email }
"#,
            vec![number("id"), text("email", 255)],
        );
        assert_eq!(
            message,
            "config sanitize.columns.*email*: users.email can't be sanitized, because a \
             reference follows it. Add `email: keep` under sanitize.tables.users"
        );
    }

    #[test]
    fn rejects_rules_the_columns_cant_take() {
        let users =
            "samplers:\n  - table: users\n    limit: all\nsanitize:\n  tables:\n    users:\n";
        for (rule, message) in [
            (
                "emial: null",
                "config sanitize.tables.users.emial: users has no column emial",
            ),
            (
                "id: { fake: email }",
                "config sanitize.tables.users.id: users.id holds numbers, but fake email makes \
                 text",
            ),
            (
                "id: { value: none }",
                "config sanitize.tables.users.id: users.id holds numbers, but `none` isn't one",
            ),
            (
                "id: { template: 'x{email}' }",
                "config sanitize.tables.users.id: users.id holds numbers, but a template makes \
                 text",
            ),
            (
                "login: { value: much too long }",
                "config sanitize.tables.users.login: `much too long` has 13 characters, but \
                 users.login holds 5",
            ),
            (
                "login: { template: 'u{uid}' }",
                "config sanitize.tables.users.login: the template uses uid, which users lacks",
            ),
            (
                "login: { template: 'u{email}' }\n      email: null",
                "config sanitize.tables.users.login: the template uses email, which is \
                 sanitized too, so its original value would leak",
            ),
        ] {
            let found = error(
                &format!("{users}      {rule}\n"),
                vec![number("id"), text("email", 255), text("login", 5)],
            );
            assert_eq!(found, message, "{rule}");
        }
    }

    #[test]
    fn rejects_globs_from_two_files_on_one_column() -> Result<()> {
        let mut config: Config = "samplers:\n  - table: users\n    limit: all\n".parse()?;
        for (file, pattern) in [("a.yml", "*mail*"), ("b.yml", "e*")] {
            config
                .sanitize
                .tables
                .entry("users".to_string())
                .or_default()
                .push(Rule {
                    pattern: pattern.to_string().try_into().map_err(anyhow::Error::msg)?,
                    replacement: Replacement::Null,
                    file: file.to_string(),
                });
        }
        let plan = Plan::try_new(config, None)?;
        let columns = BTreeMap::from([("users".to_string(), vec![text("email", 255)])]);
        let error = Sanitizer::try_new(&plan, &columns, Dialect::MySql, seed())
            .expect_err("an unordered clash");
        assert_eq!(
            error.to_string(),
            "users.email matches `*mail*` in a.yml and `e*` in b.yml; name the column in one of \
             them"
        );
        Ok(())
    }

    #[test]
    fn rejects_tables_missing_from_the_source() -> Result<()> {
        let plan = plan(
            "samplers:\n  - table: users\n    limit: all\nsanitize:\n  tables:\n    users:\n      email: null\n",
        )?;
        let error = Sanitizer::try_new(&plan, &BTreeMap::new(), Dialect::MySql, seed())
            .expect_err("the source has no users");
        assert_eq!(
            error.to_string(),
            "config: sanitize.tables.users: the source has no table users"
        );
        Ok(())
    }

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

    #[test]
    fn writes_postgres_replacements() -> Result<()> {
        let config = plan(
            "samplers:\n  - table: users\n    limit: all\nsanitize:\n  columns:\n    \
             login: { template: \"it's_{id}\" }\n    bio: { value: \"it's\" }\n    \
             email: { fake: email }\n",
        )?;
        let typed_columns = |dialect, number: &str, text: &str| {
            let column = |name, data_type, max_chars| typed(dialect, name, data_type, max_chars);
            BTreeMap::from([(
                "users".to_string(),
                vec![
                    column("id", number, None),
                    column("login", text, Some(40)),
                    column("bio", text, Some(100)),
                    column("email", text, Some(100)),
                ],
            )])
        };
        let columns = typed_columns(Dialect::MySql, "bigint", "varchar");
        let names = ["id", "login", "bio", "email"];
        let postgres_columns = typed_columns(Dialect::Postgres, "bigint", "character varying");
        let postgres = Sanitizer::try_new(&config, &postgres_columns, Dialect::Postgres, seed())?;
        let rows = sanitize(
            &postgres,
            "users",
            &names,
            &[
                &["'7'", "'x'", "'x'", "'it''s@x.com'"],
                &["'8'", "'x'", "'x'", "''"],
            ],
        )?;
        assert_eq!(
            rows[0][1], "LEFT(CAST('it''s_' || '7' AS text), 40)",
            "|| keeps a NULL piece's NULL, as MySQL's CONCAT does"
        );
        assert_eq!(rows[0][2], "'it''s'");
        assert_eq!(rows[1][3], "''", "empty values stay empty");

        let mysql = Sanitizer::try_new(&config, &columns, Dialect::MySql, seed())?;
        let mysql_rows = sanitize(
            &mysql,
            "users",
            &names,
            &[&["7", "'x'", "'x'", r"'it\'s@x.com'"]],
        )?;
        assert_eq!(
            rows[0][3], mysql_rows[0][3],
            "a value gets the same fake whichever database it comes from"
        );
        Ok(())
    }
}
