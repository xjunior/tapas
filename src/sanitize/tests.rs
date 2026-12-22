//! The tests of `sanitize`, which sanitize rows and plan `UPDATE`s from configs as a user
//! writes them.

use std::collections::BTreeMap;

use anyhow::Result;

use super::fake::Fake;
use super::*;
use crate::config::{Config, Replacement, Rule};
use crate::db::Dialect;
use crate::plan::Plan;
use crate::schema::{Column, ForeignKey, TypeFamily};
use crate::sql::Kind;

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
    Sanitizer::try_new(
        &plan(PEOPLE)?,
        &columns,
        Dialect::MySql,
        seed,
        &Keys::default(),
    )
}

fn typed(dialect: Dialect, name: &str, data_type: &str, max_chars: Option<u64>) -> Column {
    Column::new(dialect, name.to_string(), data_type, max_chars)
}

fn assignments(yaml: &str, dialect: Dialect, columns: Vec<Column>) -> Result<Vec<Assignment>> {
    let columns = BTreeMap::from([("users".to_string(), columns)]);
    let sanitizer = Sanitizer::try_new(&plan(yaml)?, &columns, dialect, seed(), &Keys::default())?;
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
fn assigns_null_unless_the_value_is_empty() -> Result<()> {
    let yaml = format!("{UPDATE_USERS}      email: null\n      birthday: null\n");
    for (dialect, email, bytes) in [
        (Dialect::MySql, "`email`", "varbinary"),
        (Dialect::Postgres, "\"email\"", "bytea"),
    ] {
        for data_type in ["text", bytes] {
            let columns = vec![
                typed(dialect, "email", data_type, None),
                typed(dialect, "birthday", "date", None),
            ];
            let found = assignments(&yaml, dialect, columns)?;
            assert_eq!(
                found[0].expression,
                format!("CASE WHEN {email} = '' THEN {email} ELSE NULL END"),
                "{data_type} on {dialect}"
            );
            assert_eq!(found[1].expression, "NULL", "a date is never empty");
        }
    }
    Ok(())
}

#[test]
fn only_text_columns_are_compared_with_an_empty_string() -> Result<()> {
    let yaml = format!("{UPDATE_USERS}      score: {{ value: 7 }}\n      born: {{ value: x }}\n");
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
fn writes_the_value_of_a_bit_column_as_a_number() -> Result<()> {
    let yaml =
        format!("{UPDATE_USERS}      flags: {{ value: 7 }}\n      mask: {{ value: \"-1.5e3\" }}\n");
    let bit = |name: &str| typed(Dialect::MySql, name, "bit", None);
    let columns = vec![bit("flags"), bit("mask")];
    let found = assignments(&yaml, Dialect::MySql, columns.clone())?;
    assert_eq!(
        found[0].expression, "CASE WHEN `flags` IS NULL THEN `flags` ELSE 7 END",
        "quoted, the column would store the bytes of the text"
    );
    assert!(
        found[1].expression.ends_with("ELSE -1.5e3 END"),
        "{found:?}"
    );

    let columns = BTreeMap::from([("users".to_string(), columns)]);
    let sanitizer = Sanitizer::try_new(
        &plan(&yaml)?,
        &columns,
        Dialect::MySql,
        seed(),
        &Keys::default(),
    )?;
    let names = ["flags".to_string(), "mask".to_string()];
    let placed = sanitizer.place("users", &names, &[Kind::Binary; 2])?;
    let mut row = vec![b"X'f0'".to_vec(), b"X'01'".to_vec()];
    placed.apply(&mut row, &mut Scratch::default());
    assert_eq!(row, [&b"7"[..], b"-1.5e3"], "as a run writes them");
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
fn in_place_follows_every_foreign_key_and_declared_reference() -> Result<()> {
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
    let columns = |table: &str| -> Vec<&str> { found[table].iter().copied().collect() };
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

/// Sanitizes one value of `t.token`, a column of `family` whose values are written as `kind`,
/// with a rule that replaces it with `Redacted`.
fn redact(dialect: Dialect, family: TypeFamily, kind: Kind, value: &[u8]) -> Result<Vec<u8>> {
    let config = plan(
        "samplers:\n  - table: t\n    limit: all\nsanitize:\n  tables:\n    t:\n      token: { value: Redacted }\n",
    )?;
    let token = Column {
        name: "token".to_string(),
        family,
        ..Column::default()
    };
    let columns = BTreeMap::from([("t".to_string(), vec![token])]);
    let sanitizer = Sanitizer::try_new(&config, &columns, dialect, seed(), &Keys::default())?;
    let placed = sanitizer.place("t", &["token".to_string()], &[kind])?;
    let mut row = [value.to_vec()];
    placed.apply(&mut row, &mut Scratch::default());
    let [value] = row;
    Ok(value)
}

#[test]
fn leaves_an_empty_binary_value_alone_in_every_dialect() -> Result<()> {
    for dialect in [Dialect::MySql, Dialect::Postgres] {
        let empty = crate::sql::literal(dialect, Kind::Binary, Some(b""));
        let full = crate::sql::literal(dialect, Kind::Binary, Some(b"full"));
        // A database writes its bytes as binary literals, or as text that reads the same.
        for kind in [Kind::Binary, Kind::Text] {
            assert_eq!(
                redact(dialect, TypeFamily::Binary, kind, &empty)?,
                empty,
                "{dialect} keeps bytes written as {kind:?} empty"
            );
            assert_eq!(
                redact(dialect, TypeFamily::Binary, kind, &full)?,
                b"'Redacted'",
                "{dialect} replaces bytes written as {kind:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn replaces_text_that_reads_like_an_empty_binary_value() -> Result<()> {
    for dialect in [Dialect::MySql, Dialect::Postgres] {
        let looks_empty = crate::sql::literal(dialect, Kind::Binary, Some(b""));
        assert_eq!(
            redact(dialect, TypeFamily::Text, Kind::Text, &looks_empty)?,
            b"'Redacted'",
            "{dialect} has a text column, whose value is text however it reads"
        );
    }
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
    let sanitizer =
        Sanitizer::try_new(&config, &columns, Dialect::MySql, seed(), &Keys::default())?;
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
    let sanitizer =
        Sanitizer::try_new(&config, &columns, Dialect::MySql, seed(), &Keys::default())?;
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
    let result = plan(yaml).and_then(|plan| {
        Sanitizer::try_new(&plan, &columns, Dialect::MySql, seed(), &Keys::default())
    });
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
    let users = "samplers:\n  - table: users\n    limit: all\nsanitize:\n  tables:\n    users:\n";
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
fn rejects_a_fake_and_a_value_that_is_no_finite_number_on_a_bit_column_of_numbers() -> Result<()> {
    let users = "samplers:\n  - table: users\n    limit: all\nsanitize:\n  tables:\n    users:\n";
    let flags = || vec![typed(Dialect::MySql, "flags", "bit", None)];
    for fake in ["ssn", "credit_card", "email", "date_of_birth"] {
        assert_eq!(
            error(
                &format!("{users}      flags: {{ fake: {fake} }}\n"),
                flags()
            ),
            "config sanitize.tables.users.flags: users.flags holds bits, and no fake makes them",
            "fake {fake}"
        );
    }
    for value in [
        "inf", "nan", "infinity", "+inf", "-inf", "NaN", "Infinity", "1e999", "none",
    ] {
        assert_eq!(
            error(
                &format!("{users}      flags: {{ value: \"{value}\" }}\n"),
                flags()
            ),
            format!(
                "config sanitize.tables.users.flags: users.flags holds a number kept as bits, but \
                 `{value}` isn't a finite number"
            ),
        );
    }
    for rule in ["{ value: 7 }", "{ value: \"-1.5e3\" }", "null"] {
        let found = assignments(
            &format!("{users}      flags: {rule}\n"),
            Dialect::MySql,
            flags(),
        )?;
        assert_eq!(found.len(), 1, "`{rule}` is one the column takes");
    }
    Ok(())
}

#[test]
fn a_float_column_still_takes_a_value_that_is_not_finite() -> Result<()> {
    let users = "samplers:\n  - table: users\n    limit: all\nsanitize:\n  tables:\n    users:\n";
    for value in ["Infinity", "-Infinity", "NaN"] {
        let ratio = typed(Dialect::Postgres, "ratio", "double precision", None);
        let found = assignments(
            &format!("{users}      ratio: {{ value: \"{value}\" }}\n"),
            Dialect::Postgres,
            vec![ratio],
        )?;
        assert!(
            found[0].expression.contains(&format!("'{value}'")),
            "the database reads it as a float: {found:?}"
        );
    }
    Ok(())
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
    let error = Sanitizer::try_new(&plan, &columns, Dialect::MySql, seed(), &Keys::default())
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
    let error = Sanitizer::try_new(
        &plan,
        &BTreeMap::new(),
        Dialect::MySql,
        seed(),
        &Keys::default(),
    )
    .expect_err("the source has no users");
    assert_eq!(
        error.to_string(),
        "config: sanitize.tables.users: the source has no table users"
    );
    Ok(())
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
    let postgres = Sanitizer::try_new(
        &config,
        &postgres_columns,
        Dialect::Postgres,
        seed(),
        &Keys::default(),
    )?;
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

    let mysql = Sanitizer::try_new(&config, &columns, Dialect::MySql, seed(), &Keys::default())?;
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

/// A config whose `ids` table has the encryptions `legacy`, which writes one column, and
/// `with_iv`, which writes two, and then `rules`.
fn encrypting(rules: &str) -> String {
    format!(
        r#"
samplers:
  - table: ids
    limit: all
sanitize:
  encryption:
    legacy:
      cipher: aes-256-cbc
      key: {{ env: KEY }}
      iv: {{ env: IV }}
      encoding: base64_wrapped
      write:
        "{{column}}": "{{ciphertext}}"
    with_iv:
      cipher: aes-256-gcm
      key: {{ env: KEY }}
      iv: random
      encoding: base64
      write:
        "{{column}}": "{{ciphertext+tag}}"
        "{{column}}_iv": "{{iv}}"
{rules}"#
    )
}

fn secrets(missing: Missing) -> Secrets {
    let values = BTreeMap::from([
        ("KEY".to_string(), vec![b'k'; 32]),
        ("IV".to_string(), vec![b'i'; 16]),
    ]);
    Secrets::new(values, missing)
}

fn id_columns() -> Vec<Column> {
    vec![
        number("id"),
        text("encrypted_ssn", 255),
        text("encrypted_number", 255),
        text("encrypted_number_iv", 255),
    ]
}

fn encrypting_sanitizer(rules: &str, columns: Vec<Column>, secrets: &Secrets) -> Result<Sanitizer> {
    sanitizer_of(&encrypting(rules), columns, secrets)
}

/// The sanitizer of `yaml`'s rules for an `ids` table of `columns`, with keys from `secrets`.
fn sanitizer_of(yaml: &str, columns: Vec<Column>, secrets: &Secrets) -> Result<Sanitizer> {
    let columns = BTreeMap::from([("ids".to_string(), columns)]);
    let plan = plan(yaml)?;
    let keys = Keys::try_new(&plan.sanitize, secrets)?;
    Sanitizer::try_new(&plan, &columns, Dialect::MySql, seed(), &keys)
}

fn encrypting_error(rules: &str, columns: Vec<Column>, secrets: &Secrets) -> String {
    match encrypting_sanitizer(rules, columns, secrets) {
        Ok(sanitizer) => panic!("expected an error, got {sanitizer:?}"),
        Err(error) => error.to_string(),
    }
}

const ID_NAMES: [&str; 4] = [
    "id",
    "encrypted_ssn",
    "encrypted_number",
    "encrypted_number_iv",
];

#[test]
fn an_encrypted_value_is_one_literal_for_every_row_and_blanks_stay() -> Result<()> {
    let rules =
        "  tables:\n    ids:\n      encrypted_ssn: { encrypted: \"111111111\", using: legacy }\n";
    let sanitizer = encrypting_sanitizer(rules, id_columns(), &secrets(Missing::Refuse))?;
    let rows = sanitize(
        &sanitizer,
        "ids",
        &ID_NAMES,
        &[
            &["1", "'a'", "'b'", "'c'"],
            &["2", "NULL", "'b'", "'c'"],
            &["3", "''", "'b'", "'c'"],
        ],
    )?;
    // What the same key, IV and value make outside tapas.
    let encrypted = "'h+t84ZqFCg/zCFxeP0r6+w==\\n'";
    assert_eq!(rows[0], ["1", encrypted, "'b'", "'c'"]);
    assert_eq!(rows[1], ["2", "NULL", "'b'", "'c'"]);
    assert_eq!(rows[2], ["3", "''", "'b'", "'c'"]);

    let assignments = sanitizer.assignments("ids");
    assert_eq!(assignments.len(), 1);
    assert_eq!(assignments[0].column, "encrypted_ssn");
    assert_eq!(
        assignments[0].expression,
        format!(
            "CASE WHEN `encrypted_ssn` IS NULL OR `encrypted_ssn` = '' THEN `encrypted_ssn` \
             ELSE {encrypted} END"
        )
    );
    Ok(())
}

#[test]
fn an_encrypted_rule_writes_its_other_columns_too() -> Result<()> {
    // The glob would null the IV: the column belongs to the rule that writes it instead.
    let rules = "  columns:\n    \"*encrypted*\": null\n  tables:\n    ids:\n      \
                 encrypted_number: { encrypted: \"42\", using: with_iv }\n";
    let sanitizer = encrypting_sanitizer(rules, id_columns(), &secrets(Missing::Refuse))?;
    let rows = sanitize(
        &sanitizer,
        "ids",
        &ID_NAMES,
        &[&["1", "'a'", "'b'", "'c'"], &["2", "'a'", "'d'", "'e'"]],
    )?;
    assert_eq!(rows[0][1], "NULL", "the glob still nulls the rest");
    assert!(
        rows[0][2].len() > 20 && rows[0][3].len() == 18,
        "the value with its tag, and 12 bytes of IV in base64 and quotes: {rows:?}"
    );
    assert_eq!(rows[0][2..], rows[1][2..], "the same in every row");
    let columns: Vec<String> = sanitizer
        .assignments("ids")
        .into_iter()
        .map(|assignment| assignment.column)
        .collect();
    assert_eq!(
        columns,
        ["encrypted_ssn", "encrypted_number", "encrypted_number_iv"]
    );
    Ok(())
}

#[test]
fn rejects_an_encrypted_rule_whose_columns_cannot_take_it() {
    let rule = |rest: &str| {
        format!(
            "  tables:\n    ids:\n      encrypted_number: {{ encrypted: \"42\", using: with_iv }}\n{rest}"
        )
    };
    let refuse = secrets(Missing::Refuse);
    let origin = "config sanitize.tables.ids.encrypted_number";
    let without_iv = vec![number("id"), text("encrypted_number", 255)];
    assert_eq!(
        encrypting_error(&rule(""), without_iv, &refuse),
        format!("{origin}: the encryption `with_iv` writes encrypted_number_iv, which ids lacks")
    );
    for other in ["null", "keep"] {
        assert_eq!(
            encrypting_error(
                &rule(&format!("      encrypted_number_iv: {other}\n")),
                id_columns(),
                &refuse
            ),
            format!(
                "config sanitize.tables.ids.encrypted_number_iv: ids.encrypted_number_iv is \
                 written by {origin}, so no other rule may set it"
            )
        );
    }
    let narrow = vec![
        text("encrypted_number", 255),
        text("encrypted_number_iv", 15),
    ];
    assert_eq!(
        encrypting_error(&rule(""), narrow, &refuse),
        format!(
            "{origin}: the encrypted value has 16 characters, but ids.encrypted_number_iv holds 15"
        )
    );
    let numeric = vec![text("encrypted_number", 255), number("encrypted_number_iv")];
    assert_eq!(
        encrypting_error(&rule(""), numeric, &refuse),
        format!("{origin}: ids.encrypted_number_iv holds numbers, but an encrypted value is text")
    );
}

#[test]
fn rejects_an_encrypted_column_that_a_reference_follows() {
    let rules =
        "  tables:\n    ids:\n      encrypted_number: { encrypted: \"42\", using: with_iv }\n";
    let yaml = encrypting(rules).replace(
        "    limit: all\n",
        "    limit: all\n  - table: others\n    deps:\n      number_iv: ids.encrypted_number_iv\n",
    );
    let error = sanitizer_of(&yaml, id_columns(), &secrets(Missing::Refuse))
        .expect_err("a reference follows the IV column");
    assert_eq!(
        error.to_string(),
        "config sanitize.tables.ids.encrypted_number: the encryption `with_iv` writes \
         ids.encrypted_number_iv, which can't be sanitized, because a reference follows it"
    );
}

#[test]
fn an_unset_key_stops_the_run_or_leaves_a_placeholder() -> Result<()> {
    let rules =
        "  tables:\n    ids:\n      encrypted_number: { encrypted: \"42\", using: with_iv }\n";
    let none = Secrets::default();
    assert_eq!(
        encrypting_error(rules, id_columns(), &none),
        "config sanitize.encryption.with_iv: KEY isn't set"
    );
    let short = Secrets::new(
        BTreeMap::from([("KEY".to_string(), b"hunter2".to_vec())]),
        Missing::Refuse,
    );
    let error = encrypting_error(rules, id_columns(), &short);
    assert_eq!(
        error,
        "config sanitize.encryption.with_iv: KEY holds 7 bytes, but aes-256-gcm needs a key of 32"
    );

    let placeholder = Secrets::new(BTreeMap::new(), Missing::Placeholder);
    // The placeholder is longer than the IV column, which only the real value has to fit.
    let narrow = vec![
        number("id"),
        text("encrypted_ssn", 255),
        text("encrypted_number", 255),
        text("encrypted_number_iv", 16),
    ];
    let plan = plan(&encrypting(rules))?;
    let keys = Keys::try_new(&plan.sanitize, &placeholder)?;
    assert_eq!(Vec::from_iter(keys.unset_variables()), ["KEY"]);
    let sanitizer = encrypting_sanitizer(rules, narrow, &placeholder)?;
    let rows = sanitize(&sanitizer, "ids", &ID_NAMES, &[&["1", "'a'", "'b'", "'c'"]])?;
    assert_eq!(
        rows[0],
        [
            "1",
            "'a'",
            "'<encrypted with KEY>'",
            "'<encrypted with KEY>'"
        ]
    );
    Ok(())
}

#[test]
fn an_encryption_no_rule_uses_needs_no_key() -> Result<()> {
    let rules = "  tables:\n    ids:\n      encrypted_ssn: null\n";
    let sanitizer = encrypting_sanitizer(rules, id_columns(), &Secrets::default())?;
    assert_eq!(sanitizer.assignments("ids").len(), 1);
    Ok(())
}

#[test]
fn rejects_two_encrypted_rules_that_write_one_column() -> Result<()> {
    let rules = "  tables:\n    ids:\n      encrypted_ssn: { encrypted: \"1\", using: with_iv }\n      \
                 encrypted_number: { encrypted: \"2\", using: with_iv }\n";
    let yaml = encrypting(rules).replace("\"{column}_iv\"", "\"encrypted_number_iv\"");
    let error = sanitizer_of(&yaml, id_columns(), &secrets(Missing::Refuse))
        .expect_err("both rules write encrypted_number_iv");
    assert_eq!(
        error.to_string(),
        "config sanitize.tables.ids.encrypted_number: ids.encrypted_number_iv is already \
         written by config sanitize.tables.ids.encrypted_ssn"
    );
    Ok(())
}

#[test]
fn rejects_an_encryption_that_writes_one_column_twice() {
    let rules =
        "  tables:\n    ids:\n      encrypted_number: { encrypted: \"42\", using: with_iv }\n";
    let origin = "config sanitize.tables.ids.encrypted_number";
    for (twin, column) in [
        ("\"encrypted_number\": \"{iv}\"", "encrypted_number"),
        ("\"{column}_IV\": \"{iv}\"", "encrypted_number_iv"),
    ] {
        let yaml = encrypting(rules).replace(
            "        \"{column}_iv\": \"{iv}\"\n",
            &format!("        \"{{column}}_iv\": \"{{iv}}\"\n        {twin}\n"),
        );
        let error = sanitizer_of(&yaml, id_columns(), &secrets(Missing::Refuse))
            .expect_err("one column is written twice");
        assert_eq!(
            error.to_string(),
            format!("{origin}: the encryption `with_iv` writes ids.{column} twice")
        );
    }
}

#[test]
fn rejects_a_template_that_reads_a_column_an_encrypted_rule_writes() {
    let rules = "  tables:\n    ids:\n      encrypted_number: { encrypted: \"42\", using: with_iv }\n      \
                 encrypted_ssn: { template: \"{encrypted_number_iv}\" }\n";
    assert_eq!(
        encrypting_error(rules, id_columns(), &secrets(Missing::Refuse)),
        "config sanitize.tables.ids.encrypted_ssn: the template uses encrypted_number_iv, which \
         is sanitized too, so its original value would leak"
    );
}
