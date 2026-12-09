//! A run refuses a sanitize rule on a column that a reference follows, whether or not the
//! reference pulls rows in.

use std::{env, fs, process};

use anyhow::Result;

use super::{Database, tapas_command};

/// Every invite points at a user through the user's email, not its id.
const SCHEMA: &str = "
CREATE TABLE users (id BIGINT PRIMARY KEY, email VARCHAR(100) NOT NULL UNIQUE);
CREATE TABLE invites (id BIGINT PRIMARY KEY, account_email VARCHAR(100),
  FOREIGN KEY (account_email) REFERENCES users (email));
INSERT INTO users VALUES (1, 'ana@x.com'), (2, 'bo@x.com');
INSERT INTO invites VALUES (10, 'ana@x.com'), (11, 'bo@x.com');
";

/// Runs the tapas binary with `config` and a rule that fakes `table`'s `column`, on a database
/// `name` of [`SCHEMA`], and checks that it refuses the rule and writes nothing.
async fn refuses_a_rule_on<D: Database>(
    name: &str,
    config: &str,
    table: &str,
    column: &str,
) -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    D::create(&base, name, SCHEMA).await?;
    let path = env::temp_dir().join(format!("tapas-{name}-{}.yml", process::id()));
    let sample = env::temp_dir().join(format!("tapas-{name}-{}.sql", process::id()));
    let rule = format!("sanitize:\n  tables:\n    {table}:\n      {column}: {{ fake: email }}\n");
    fs::write(&path, format!("{config}{rule}"))?;

    let output = tapas_command()
        .arg(&path)
        .args(["--source", &format!("{base}/{name}")])
        .arg("-o")
        .arg(&sample)
        .output()?;
    fs::remove_file(&path)?;
    let written = fs::read_to_string(&sample).ok();
    if written.is_some() {
        fs::remove_file(&sample)?;
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "the rule breaks the reference, but the run wrote: {written:?}"
    );
    assert!(
        stderr.contains(&format!(
            "Error: {} sanitize.tables.{table}.{column}: {table}.{column} can't be sanitized, \
             because a reference follows it. Add `{column}: keep` under sanitize.tables.{table}",
            path.display()
        )),
        "{stderr}"
    );
    assert_eq!(written, None, "the run stops before it writes anything");

    D::drop_database(&base, name).await
}

pub async fn refuses_a_rule_on_a_foreign_key_whose_parent_keeps_every_row<D: Database>()
-> Result<()> {
    let config = "
samplers:
  - table: users
    limit: all
  - table: invites
    limit: all
";
    let name = "tapas_sanitize_key_full_parent";
    refuses_a_rule_on::<D>(name, config, "invites", "account_email").await
}

pub async fn refuses_a_rule_on_the_column_a_foreign_key_points_at<D: Database>() -> Result<()> {
    // The parent keeps every row, so the key pulls nothing in, and the rule is on the parent.
    let config = "
samplers:
  - table: users
    limit: all
  - table: invites
    limit: all
";
    refuses_a_rule_on::<D>("tapas_sanitize_key_parent_end", config, "users", "email").await
}

pub async fn refuses_a_rule_on_a_foreign_key_whose_parent_is_sampled<D: Database>() -> Result<()> {
    let config = "
samplers:
  - table: users
    limit: 1
  - table: invites
    limit: all
";
    let name = "tapas_sanitize_key_sampled_parent";
    refuses_a_rule_on::<D>(name, config, "invites", "account_email").await
}

pub async fn refuses_a_rule_on_a_dep_whose_parent_keeps_every_row<D: Database>() -> Result<()> {
    // Without the foreign key, only the `deps` says that invites point at users.
    let config = "
foreign_keys: false
samplers:
  - table: users
    limit: all
  - table: invites
    limit: all
    deps:
      account_email: users.email
";
    let name = "tapas_sanitize_dep_full_parent";
    refuses_a_rule_on::<D>(name, config, "invites", "account_email").await
}
