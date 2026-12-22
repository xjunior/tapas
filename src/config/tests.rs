//! The tests of `config`, which load configs as a user writes them.

use std::fs;
use std::path::PathBuf;
use std::{env, process, slice};

use anyhow::Result;

use super::limit::{Limit, Rows};
use super::rules::ColumnPattern;
use super::*;
use crate::sanitize::fake::Fake;

fn count(rows: u64) -> Option<Limit> {
    Some(Limit {
        rows: Rows::Count(rows),
        since: Vec::new(),
    })
}

#[test]
fn parses_samplers() -> Result<()> {
    let config: Config = r#"
samplers:
  - table: countries
    limit: all
  - table: users
    where: activated_at IS NOT NULL
    order_by: id DESC
    limit: 100
    of:
      country_id: countries.id
"#
    .parse()?;

    assert_eq!(config.samplers.len(), 2);
    assert!(
        config.samplers[0].is_unfiltered(),
        "countries has `limit: all` and no filter: {:?}",
        config.samplers[0]
    );

    let users = &config.samplers[1];
    assert_eq!(users.filter.as_deref(), Some("activated_at IS NOT NULL"));
    assert_eq!(users.order_by.as_deref(), Some("id DESC"));
    assert_eq!(users.limit, count(100));
    assert_eq!(
        users.of[&Columns::from("country_id")],
        ColumnRef {
            table: "countries".to_string(),
            columns: Columns::from("id"),
        }
    );
    assert!(!users.is_unfiltered(), "users has a filter: {users:?}");
    Ok(())
}

#[test]
fn limit_shorthands_equal_their_maps() -> Result<()> {
    let config: Config = r#"
samplers:
  - table: a
    limit: 1000
  - table: b
    limit: { rows: 1000 }
  - table: c
    limit: all
  - table: d
    limit: { rows: all }
  - table: e
    limit: { since: created_at }
  - table: f
    limit: { rows: all, since: [created_at] }
"#
    .parse()?;

    let limits: Vec<&Option<Limit>> = config.samplers.iter().map(|s| &s.limit).collect();
    assert_eq!(limits[0], limits[1], "1000 is `{{ rows: 1000 }}`");
    assert_eq!(limits[2], limits[3], "all is `{{ rows: all }}`");
    assert_eq!(limits[4], limits[5], "rows defaults to all");
    assert_eq!(config.samplers[0].row_cap(), Some(1000));
    assert_eq!(config.samplers[2].row_cap(), None);
    Ok(())
}

#[test]
fn parses_since_columns() -> Result<()> {
    let config: Config = r#"
samplers:
  - table: users
    limit: all
  - table: orders
    limit: { since: created_at }
  - table: events
    limit:
      rows: 50
      since: [created_at, updated_at]
"#
    .parse()?;

    assert!(
        config.samplers[0].since_columns().is_empty(),
        "users has no time window: {:?}",
        config.samplers[0].limit
    );
    assert_eq!(config.samplers[1].since_columns(), ["created_at"]);
    assert!(
        config.samplers[1].is_unfiltered(),
        "a since only filters once --since says how far back"
    );
    assert_eq!(
        config.samplers[2].since_columns(),
        ["created_at", "updated_at"]
    );
    assert_eq!(config.samplers[2].row_cap(), Some(50));
    Ok(())
}

#[test]
fn rejects_bad_limits() {
    let cases = [
        (
            "{}",
            "limit needs rows or since; write limit: all to take every row",
        ),
        ("{ row: 100 }", "row"),
        ("{ since: [] }", "since needs at least one column name"),
        ("{ since: '' }", "since needs at least one column name"),
        (
            "{ since: [created_at, ''] }",
            "since needs at least one column name",
        ),
        ("{ rows: lots }", "rows is a number, `all` or `empty`"),
        (
            "lots",
            "a limit is a number, `all`, `empty`, or a map of `rows` and `since`",
        ),
        (
            "-1",
            "a limit is a number, `all`, `empty`, or a map of `rows` and `since`",
        ),
        (
            "[100]",
            "a limit is a number, `all`, `empty`, or a map of `rows` and `since`",
        ),
    ];
    for (bad, message) in cases {
        let yaml = format!("samplers:\n  - table: users\n    limit: {bad}\n");
        let error = yaml.parse::<Config>().expect_err("the limit is invalid");
        assert!(error.to_string().contains(message), "{bad}: {error}");
    }
}

#[test]
fn says_where_time_column_went() {
    let error = "samplers:\n  - table: orders\n    time_column: created_at\n"
        .parse::<Config>()
        .expect_err("time_column moved into limit");
    assert!(
        error
            .to_string()
            .contains("time_column moved into limit; write `limit: { since: created_at }`"),
        "{error}"
    );
}

#[test]
fn rejects_a_sampler_that_takes_nothing() {
    let error = "samplers:\n  - table: countries\n"
        .parse::<Config>()
        .expect_err("a bare table takes no rows");
    assert!(
        error.to_string().contains(
            "config sampler #1 (countries): takes no rows and declares no deps; write \
                 `limit: all` to copy the whole table"
        ),
        "{error}"
    );
}

#[test]
fn rejects_where_and_order_by_without_a_limit() {
    for key in ["where: x = 1", "order_by: id DESC"] {
        let yaml = format!("samplers:\n  - table: users\n    {key}\n");
        let error = yaml
            .parse::<Config>()
            .expect_err("nothing to apply the key to");
        assert!(
            error.to_string().contains(
                "config sampler #1 (users): `where` and `order_by` need a `limit` to apply \
                     to; write `limit: all` to take every row that matches"
            ),
            "{key}: {error}"
        );
    }
}

#[test]
fn limit_empty_names_a_table_that_takes_no_rows() -> Result<()> {
    for limit in ["empty", "{ rows: empty }"] {
        let yaml = format!("samplers:\n  - table: audit_log\n    limit: {limit}\n");
        let config: Config = yaml.parse()?;
        let sampler = &config.samplers[0];
        assert!(!sampler.takes_rows(), "{limit}: it never runs a query");
        assert!(!sampler.is_unfiltered(), "{limit}: it copies nothing");
        assert_eq!(sampler.row_cap(), Some(0), "{limit}");
    }
    // It may still say what the table's rows point at.
    let config: Config = "
samplers:
  - table: audit_log
    limit: empty
    deps:
      user_id: users.id
"
    .parse()?;
    assert_eq!(config.samplers[0].deps.len(), 1);
    Ok(())
}

#[test]
fn limit_empty_refuses_what_has_nothing_to_apply_to() {
    let cases = [
        (
            "where: id > 1\n    limit: empty",
            "config sampler #1 (audit_log): `limit: empty` takes no rows, so `where` and \
                 `order_by` have nothing to apply to",
        ),
        (
            "order_by: id\n    limit: empty",
            "config sampler #1 (audit_log): `limit: empty` takes no rows, so `where` and \
                 `order_by` have nothing to apply to",
        ),
        (
            "limit: empty\n    of:\n      user_id: users.id",
            "config sampler #1 (audit_log): `limit: empty` takes no rows, so it can't have `of`",
        ),
        (
            "limit: { rows: empty, since: created_at }",
            "`since` has nothing to narrow in `limit: empty`",
        ),
    ];
    for (bad, message) in cases {
        let yaml = format!("samplers:\n  - table: audit_log\n    {bad}\n");
        let error = yaml.parse::<Config>().expect_err("the sampler is invalid");
        assert!(error.to_string().contains(message), "{bad}: {error}");
    }
}

#[test]
fn rejects_a_batch_size_of_zero() {
    let error = "samplers:\n  - table: notes\n    limit: all\n    batch_rows: 0\n"
        .parse::<Config>()
        .expect_err("an INSERT needs at least one row");
    assert_eq!(
        error.to_string(),
        "config sampler #1 (notes): `batch_rows` must be at least 1"
    );
}

#[test]
fn rejects_unknown_fields() {
    let error = "samplers:\n  - table: users\n    limt: 100\n"
        .parse::<Config>()
        .expect_err("`limt` isn't a sampler field");
    assert!(error.to_string().contains("limt"), "{error}");
}

#[test]
fn rejects_bad_column_refs() {
    for bad in ["users", "users.", ".id", "db.users.id"] {
        let yaml = format!("samplers:\n  - table: phones\n    of:\n      user_id: {bad}\n");
        let error = yaml
            .parse::<Config>()
            .expect_err("a dep must be `table.column`");
        assert!(error.to_string().contains("table.column"), "{bad}: {error}");
    }
}

#[test]
fn a_list_item_is_one_reference_over_several_columns() -> Result<()> {
    let config: Config = r#"
samplers:
  - table: memberships
    limit: all
    deps:
      - { user_id: users.id, tenant_id: users.tenant_id }
      - { created_by: users.id }
    of:
      - { shop_id: shops.shop_id, order_id: shops.id }
"#
    .parse()?;
    let sampler = &config.samplers[0];

    let composite = Columns::new(vec!["tenant_id".to_string(), "user_id".to_string()]);
    assert_eq!(
        sampler.deps[&composite],
        ColumnRef {
            table: "users".to_string(),
            columns: Columns::new(vec!["tenant_id".to_string(), "id".to_string()]),
        },
        "columns are paired, and sorted by the child's column so their order doesn't matter"
    );
    assert_eq!(
        sampler.deps[&Columns::from("created_by")].to_string(),
        "users.id",
        "another item is another reference"
    );
    assert_eq!(sampler.deps.len(), 2);
    assert_eq!(sampler.of.len(), 1, "`of` takes the list form too");
    assert_eq!(composite.to_string(), "(tenant_id, user_id)");
    Ok(())
}

#[test]
fn rejects_a_reference_that_points_at_two_tables() {
    let error = r#"
samplers:
  - table: memberships
    limit: all
    deps:
      - { user_id: users.id, shop_id: shops.id }
"#
    .parse::<Config>()
    .expect_err("one reference points at one table");
    assert!(
        error.to_string().contains(
            "one reference's columns must point at one table, but `shop_id` points at shops \
                 and `user_id` at users"
        ),
        "{error}"
    );
}

#[test]
fn rejects_the_same_columns_listed_twice() {
    for deps in [
        "- { user_id: users.id }\n      - { user_id: users.id }",
        "- { a: t.x, b: t.y }\n      - { b: t.y, a: t.x }",
    ] {
        let yaml =
            format!("samplers:\n  - table: memberships\n    limit: all\n    deps:\n      {deps}\n");
        let error = yaml
            .parse::<Config>()
            .expect_err("a reference can't be listed twice");
        assert!(error.to_string().contains("is listed twice"), "{error}");
    }
}

#[test]
fn two_references_may_share_a_column() -> Result<()> {
    let config: Config = r#"
samplers:
  - table: tasks
    limit: all
    deps:
      - { tenant_id: users.tenant_id, user_id: users.id }
      - { tenant_id: projects.tenant_id, project_id: projects.id }
"#
    .parse()?;
    assert_eq!(config.samplers[0].deps.len(), 2, "both keys use tenant_id");
    Ok(())
}

#[test]
fn a_file_says_whether_to_follow_foreign_keys() -> Result<()> {
    let config: Config = "samplers:\n  - table: users\n    limit: all\n".parse()?;
    assert_eq!(
        config.foreign_keys, None,
        "a config that doesn't say leaves it open"
    );

    let config: Config =
        "foreign_keys: false\nsamplers:\n  - table: users\n    limit: all\n".parse()?;
    assert_eq!(config.foreign_keys, Some(false));
    let config: Config =
        "foreign_keys: true\nsamplers:\n  - table: users\n    limit: all\n".parse()?;
    assert_eq!(config.foreign_keys, Some(true));
    Ok(())
}

#[test]
fn rejects_foreign_keys_that_are_not_true_or_false() {
    let error = "foreign_keys: sometimes\nsamplers:\n  - table: users\n    limit: all\n"
        .parse::<Config>()
        .expect_err("`sometimes` isn't a boolean");
    assert!(error.to_string().contains("expected a boolean"), "{error}");
}

#[test]
fn files_must_agree_on_whether_to_follow_foreign_keys() -> Result<()> {
    let dir = TempDir::new("foreign-keys")?;
    let samplers = "samplers:\n  - table: users\n    limit: all\n";
    let off = dir.write("off.yml", &format!("foreign_keys: false\n{samplers}"))?;
    let again = dir.write("again.yml", &format!("foreign_keys: false\n{samplers}"))?;
    let silent = dir.write("silent.yml", samplers)?;
    let on = dir.write("on.yml", &format!("foreign_keys: true\n{samplers}"))?;

    let config = Config::load(&[off.clone(), silent.clone(), again])?;
    assert_eq!(
        config.foreign_keys,
        Some(false),
        "a file that doesn't say takes nothing back"
    );

    let error = Config::load(&[off.clone(), silent, on.clone()]).expect_err("two files disagree");
    assert_eq!(
        error.to_string(),
        format!("foreign_keys is false in {off} and true in {on}")
    );
    Ok(())
}

#[test]
fn rejects_empty_config() {
    let parsed: Result<Config> = "samplers: []\n".parse();
    assert!(parsed.is_err(), "a config needs a sampler: {parsed:?}");
}

/// A fresh directory under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Result<Self> {
        let dir = env::temp_dir().join(format!("tapas-{name}-{}", process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn write(&self, name: &str, text: &str) -> Result<String> {
        let path = self.0.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&path, text)?;
        Ok(path.display().to_string())
    }

    fn pattern(&self, pattern: &str) -> String {
        self.0.join(pattern).display().to_string()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn merges_files_and_globs() -> Result<()> {
    let dir = TempDir::new("globs")?;
    let shop = dir.write(
        "shop/tapas.yml",
        "samplers:\n  - table: users\n    limit: all\n  - table: orders\n    limit: all\n",
    )?;
    dir.write(
        "billing/tapas.yml",
        "samplers:\n  - table: invoices\n    limit: all\n",
    )?;
    dir.write("empty/tapas.yml", "samplers: []\n")?;
    dir.write(
        "other.yml",
        "samplers:\n  - table: ignored\n    limit: all\n",
    )?;

    // The glob also matches the file named explicitly; it's only loaded once.
    let config = Config::load(&[shop.clone(), dir.pattern("**/tapas.yml")])?;
    let tables: Vec<&str> = config
        .samplers
        .iter()
        .map(|sampler| sampler.table.as_str())
        .collect();
    assert_eq!(tables, ["users", "orders", "invoices"]);
    assert_eq!(
        config.samplers[1].origin,
        format!("{shop} sampler #2 (orders)")
    );
    Ok(())
}

#[test]
fn rejects_globs_that_match_nothing() -> Result<()> {
    let dir = TempDir::new("no-match")?;
    let pattern = dir.pattern("*.yml");
    let error =
        Config::load(slice::from_ref(&pattern)).expect_err("the directory has no YAML files");
    assert_eq!(error.to_string(), format!("{pattern} matches no files"));
    Ok(())
}

#[test]
fn names_the_file_that_fails() -> Result<()> {
    let dir = TempDir::new("bad-file")?;
    dir.write("good.yml", "samplers:\n  - table: users\n    limit: all\n")?;
    let bad = dir.write("bad.yml", "samplers:\n  - table: users\n    limt: 1\n")?;
    let error = Config::load(&[dir.pattern("*.yml")]).expect_err("bad.yml has a typo");
    assert_eq!(error.to_string(), format!("parsing {bad}"));
    Ok(())
}

#[test]
fn parses_sanitize_rules_in_order() -> Result<()> {
    let config: Config = r#"
samplers:
  - table: users
    limit: all
sanitize:
  columns:
    "*_id": keep
    Email: { fake: email }
    "*notes*": { value: Redacted for privacy }
    balance: { value: 0 }
    "*encrypted*": null
  tables:
    users:
      login: { template: "user_{id}@example.com" }
"#
    .parse()?;

    let global: Vec<(&str, &Replacement)> = config
        .sanitize
        .columns
        .iter()
        .map(|rule| (rule.pattern.as_str(), &rule.replacement))
        .collect();
    assert_eq!(
        global,
        [
            ("*_id", &Replacement::Keep),
            ("email", &Replacement::Fake(Fake::Email)),
            (
                "*notes*",
                &Replacement::Value("Redacted for privacy".to_string())
            ),
            ("balance", &Replacement::Value("0".to_string())),
            ("*encrypted*", &Replacement::Null),
        ]
    );
    assert_eq!(config.sanitize.columns[0].file, "config");

    let login = &config.sanitize.tables["users"][0];
    assert_eq!(login.pattern.as_str(), "login");
    let Replacement::Template(template) = &login.replacement else {
        panic!("login should be a template: {login:?}");
    };
    assert_eq!(
        template.parts,
        [
            TemplatePart::Text("user_".to_string()),
            TemplatePart::Column("id".to_string()),
            TemplatePart::Text("@example.com".to_string()),
        ]
    );
    Ok(())
}

#[test]
fn matches_columns_ignoring_case() -> Result<()> {
    let exact: ColumnPattern = "Email".to_string().try_into().map_err(anyhow::Error::msg)?;
    assert!(exact.is_exact(), "no wildcards");
    assert!(exact.matches("EMAIL") && exact.matches("email"));
    assert!(
        !exact.matches("email_2"),
        "an exact name matches the whole name"
    );

    let glob: ColumnPattern = "*email*"
        .to_string()
        .try_into()
        .map_err(anyhow::Error::msg)?;
    assert!(!glob.is_exact(), "has a wildcard");
    for column in ["email", "recipient_email", "Account_Email_2"] {
        assert!(glob.matches(column), "{column}");
    }
    assert!(!glob.matches("e_mail"));
    Ok(())
}

#[test]
fn rejects_bad_sanitize_rules() {
    for (rules, message) in [
        (
            "email: keepit",
            "a replacement is `keep`, `null`, `{ value: … }`, `{ fake: … }`, `{ template: … }` or \
             `{ encrypted: … }`",
        ),
        (
            "email: { fake: e-mail }",
            "`e-mail` isn't a fake; use one of first_name,",
        ),
        (
            "email: { value: a, fake: email }",
            "a replacement is `keep`",
        ),
        (
            "login: { template: 'user_{id' }",
            "`user_{id` has a `{` without a closing `}`",
        ),
        (
            "login: { template: 'user_{}' }",
            "`user_{}` has an empty `{}`",
        ),
        (
            "login: { template: 'user_}' }",
            "`user_}` has a `}` without an opening `{`",
        ),
        ("email: keep\n      EMAIL: null", "`email` is listed twice"),
        ("'': keep", "a column pattern can't be empty"),
    ] {
        let yaml = format!(
            "samplers:\n  - table: users\n    limit: all\nsanitize:\n  tables:\n    users:\n      {rules}\n"
        );
        let error = yaml.parse::<Config>().expect_err("the rule is invalid");
        assert!(
            format!("{error:#}").contains(message),
            "{rules}: expected {message:?} in {error:#}"
        );
    }
}

#[test]
fn merges_sanitize_rules_across_files() -> Result<()> {
    let dir = TempDir::new("sanitize-merge")?;
    let shared = dir.write(
        "shared.yml",
        "sanitize:\n  columns:\n    \"*email*\": { fake: email }\n",
    )?;
    let payroll = dir.write(
            "payroll/tapas.yml",
            "samplers:\n  - table: payroll_runs\n    limit: all\nsanitize:\n  tables:\n    employees:\n      \
             ssn: { fake: ssn }\n",
        )?;
    let people = dir.write(
            "people/tapas.yml",
            "samplers:\n  - table: employees\n    limit: all\nsanitize:\n  tables:\n    employees:\n      \
             first_name: { fake: first_name }\n",
        )?;

    let config = Config::load(&[shared.clone(), payroll.clone(), people.clone()])?;
    assert_eq!(config.samplers.len(), 2, "shared.yml holds no samplers");
    assert_eq!(config.sanitize.columns[0].file, shared);
    let employees: Vec<(&str, &str)> = config.sanitize.tables["employees"]
        .iter()
        .map(|rule| (rule.pattern.as_str(), rule.file.as_str()))
        .collect();
    assert_eq!(
        employees,
        [("ssn", payroll.as_str()), ("first_name", people.as_str())]
    );
    Ok(())
}

#[test]
fn rejects_sanitize_rules_that_clash_across_files() -> Result<()> {
    let dir = TempDir::new("sanitize-clash")?;
    let first = dir.write(
            "a.yml",
            "samplers:\n  - table: users\n    limit: all\nsanitize:\n  columns:\n    ssn: { fake: ssn }\n  \
             tables:\n    users:\n      email: { fake: email }\n",
        )?;
    let second = dir.write("b.yml", "sanitize:\n  columns:\n    ssn: null\n")?;
    let error = Config::load(&[first.clone(), second.clone()])
        .expect_err("two files set rules for every table");
    assert_eq!(
        error.to_string(),
        format!(
            "sanitize.columns is in both {first} and {second}; keep the rules for every table \
                 in one file"
        )
    );

    let third = dir.write(
        "c.yml",
        "sanitize:\n  tables:\n    users:\n      EMAIL: null\n",
    )?;
    let error =
        Config::load(&[first.clone(), third.clone()]).expect_err("two files set users.email");
    assert_eq!(
        error.to_string(),
        format!("{third}: sanitize.tables.users sets `email`, which {first} sets too")
    );
    Ok(())
}

/// The lines of one encryption, under its name.
const RECIPE: &str = "      cipher: aes-256-cbc\n      key: { env: KEY }\n      iv: { env: IV }\n      \
                      encoding: hex\n      write:\n        \"{column}\": \"{ciphertext}\"\n";

#[test]
fn one_file_holds_the_encryptions_that_every_file_uses() -> Result<()> {
    let encryption = format!("sanitize:\n  encryption:\n    ssn:\n{RECIPE}");
    let dir = TempDir::new("sanitize-encryption")?;
    let shared = dir.write("shared.yml", &encryption)?;

    let users = dir.write(
        "users.yml",
        "samplers:\n  - table: users\n    limit: all\nsanitize:\n  tables:\n    users:\n      \
         ssn: { encrypted: x }\n",
    )?;
    let config = Config::load(&[users.clone(), shared.clone()])?;
    assert_eq!(config.sanitize.encryption["ssn"].file, shared);

    let other = dir.write("other.yml", &encryption)?;
    let error = Config::load(&[users.clone(), shared.clone(), other.clone()])
        .expect_err("two files define encryptions");
    assert_eq!(
        error.to_string(),
        format!(
            "sanitize.encryption is in both {shared} and {other}; keep the encryptions in one file"
        )
    );

    let error = Config::load(slice::from_ref(&users)).expect_err("no file defines the encryption");
    assert_eq!(
        error.to_string(),
        format!(
            "{users} sanitize.tables.users.ssn: an `encrypted` value needs an encryption: add \
             one under sanitize.encryption"
        )
    );
    Ok(())
}

#[test]
fn rejects_when_no_file_has_samplers() -> Result<()> {
    let dir = TempDir::new("all-empty")?;
    dir.write("a.yml", "samplers: []\n")?;
    let b = dir.write("b.yml", "samplers: []\n")?;
    let error = Config::load(&[dir.pattern("*.yml")]).expect_err("a.yml has no samplers");
    let a = dir.pattern("a.yml");
    assert_eq!(
        error.to_string(),
        format!("no samplers defined in {a}, {b}: add a `samplers:` list")
    );
    Ok(())
}

#[test]
fn an_empty_file_says_so() -> Result<()> {
    let dir = TempDir::new("empty-file")?;
    for text in ["", "\n", "# samplers to come\n\n  # and rules\n"] {
        let path = dir.write("tapas.yml", text)?;
        let error = Config::load(slice::from_ref(&path)).expect_err("the file is empty");
        assert_eq!(
            error.to_string(),
            format!("{path} is empty: add `samplers:` or `sanitize:`, or leave it out"),
            "{text:?}"
        );
    }
    Ok(())
}

#[test]
fn only_fake_rules_use_the_seed() -> Result<()> {
    let uses_fakes = |sanitize: &str| -> Result<bool> {
        let config: Config =
            format!("samplers:\n  - table: users\n    limit: all\nsanitize:\n{sanitize}")
                .parse()?;
        Ok(config.sanitize.uses_fakes())
    };
    assert!(!uses_fakes("  columns: {}\n")?, "no rules, no fakes");
    assert!(!uses_fakes(
        "  columns:\n    a: keep\n    b: null\n    c: { value: x }\n    d: { template: \"{a}\" }\n"
    )?);
    assert!(uses_fakes("  columns:\n    email: { fake: email }\n")?);
    assert!(
        uses_fakes("  tables:\n    users:\n      email: { fake: email }\n")?,
        "a rule for one table counts too"
    );
    Ok(())
}

const RULES_ONLY: &str = "sanitize:\n  columns:\n    \"*email*\": { fake: email }\n";

#[test]
fn loads_rules_without_samplers() -> Result<()> {
    let dir = TempDir::new("config-rules")?;
    let path = dir.write("tapas.yml", RULES_ONLY)?;
    let config = Config::load_rules(&[path])?;
    assert!(config.samplers.is_empty());
    assert!(!config.sanitize.is_empty());
    Ok(())
}

#[test]
fn a_run_still_needs_samplers() -> Result<()> {
    let dir = TempDir::new("config-samplers")?;
    let path = dir.write("tapas.yml", RULES_ONLY)?;
    let error = Config::load(slice::from_ref(&path)).expect_err("no samplers");
    assert_eq!(
        error.to_string(),
        format!(
            "no samplers defined in {path}: add a `samplers:` list; a file with only \
                 `sanitize:` rules is for `tapas sanitize`"
        )
    );
    Ok(())
}

#[test]
fn sanitizing_needs_rules() -> Result<()> {
    let dir = TempDir::new("config-no-rules")?;
    let path = dir.write("tapas.yml", "samplers:\n  - table: users\n    limit: all\n")?;
    let error = Config::load_rules(slice::from_ref(&path)).expect_err("no rules");
    assert_eq!(
        error.to_string(),
        format!("no sanitize rules in {path}: add a `sanitize:` section")
    );
    Ok(())
}

/// A config whose `users.ssn` is `rule`, with the encryptions `names`.
fn with_rule(rule: &str, names: &[&str]) -> String {
    let mut yaml = "samplers:\n  - table: users\n    limit: all\nsanitize:\n".to_string();
    if !names.is_empty() {
        yaml.push_str("  encryption:\n");
    }
    for name in names {
        yaml.push_str(&format!("    {name}:\n{RECIPE}"));
    }
    yaml.push_str(&format!("  tables:\n    users:\n      ssn: {rule}\n"));
    yaml
}

#[test]
fn an_encrypted_rule_uses_the_only_encryption_or_the_one_it_names() -> Result<()> {
    let config: Config = with_rule("{ encrypted: \"Plain Value\" }", &["ssn"]).parse()?;
    let rule = &config.sanitize.tables["users"][0];
    let Replacement::Encrypted(encrypted) = &rule.replacement else {
        panic!("an encrypted rule, not {:?}", rule.replacement);
    };
    assert_eq!(
        encrypted,
        &Encrypted {
            plain: "Plain Value".to_string(),
            using: None,
        }
    );
    assert_eq!(rule.replacement.to_string(), "encrypted");
    let (name, _) = config
        .sanitize
        .encryption_for(encrypted)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(name, "ssn");

    let config: Config = with_rule("{ encrypted: \"42\", using: pii }", &["ssn", "pii"]).parse()?;
    let Replacement::Encrypted(encrypted) = &config.sanitize.tables["users"][0].replacement else {
        panic!("an encrypted rule");
    };
    assert_eq!(encrypted.plain, "42");
    let (name, _) = config
        .sanitize
        .encryption_for(encrypted)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(name, "pii");
    Ok(())
}

#[test]
fn rejects_an_encrypted_rule_whose_encryption_cannot_be_told() {
    for (rule, names, expected) in [
        (
            "{ encrypted: x }",
            &[][..],
            "config sanitize.tables.users.ssn: an `encrypted` value needs an encryption: add \
             one under sanitize.encryption",
        ),
        (
            "{ encrypted: x }",
            &["ssn", "pii"][..],
            "config sanitize.tables.users.ssn: say which encryption with `using:`: \
             sanitize.encryption has `pii`, `ssn`",
        ),
        (
            "{ encrypted: x, using: pi }",
            &["ssn", "pii"][..],
            "config sanitize.tables.users.ssn: `using: pi` names no encryption: \
             sanitize.encryption has `pii`, `ssn`",
        ),
        (
            "{ encrypted: x, using: pii }",
            &[][..],
            "config sanitize.tables.users.ssn: `using: pii` names an encryption, but \
             sanitize.encryption has none",
        ),
    ] {
        let error = with_rule(rule, names)
            .parse::<Config>()
            .expect_err(expected);
        assert_eq!(error.to_string(), expected);
    }
    for (rule, expected) in [
        (
            "{ encrypted: { fake: email } }",
            "an encrypted value is `{ encrypted: \"text\" }`, with `using: <encryption>` when \
             sanitize.encryption has several",
        ),
        (
            "{ encrypted: 1.50 }",
            "an encrypted value is text: put it in quotes",
        ),
        (
            "{ encrypted: \"\" }",
            "an encrypted value can't be empty: use `{ value: \"\" }`",
        ),
        (
            "{ encryptd: x }",
            "a replacement is `keep`, `null`, `{ value: … }`, `{ fake: … }`, \
             `{ template: … }` or `{ encrypted: … }`",
        ),
    ] {
        let error = with_rule(rule, &["ssn"])
            .parse::<Config>()
            .expect_err(expected);
        assert!(
            error.to_string().contains(expected),
            "{error} should say: {expected}"
        );
    }
}
