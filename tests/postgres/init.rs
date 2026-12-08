//! `tapas init` on Postgres: the draft it writes from the catalogs must pass `validate --strict`
//! and run.

use std::process::{Command, Output};
use std::{env, fs, process};

use anyhow::Result;

use super::{connect, url};

const SCHEMA: &str = "
CREATE TABLE countries (id integer PRIMARY KEY, code char(2) NOT NULL);
CREATE TABLE products (id integer PRIMARY KEY, title text);
CREATE TABLE users (
  id integer PRIMARY KEY, country_id integer NOT NULL, manager_id integer,
  email text NOT NULL, full_name text, created_at timestamptz NOT NULL,
  CONSTRAINT users_country_fk FOREIGN KEY (country_id) REFERENCES countries (id),
  CONSTRAINT users_manager_fk FOREIGN KEY (manager_id) REFERENCES users (id)
);
CREATE TABLE orders (
  id integer PRIMARY KEY, user_id integer NOT NULL, created_at timestamp NOT NULL,
  CONSTRAINT orders_user_fk FOREIGN KEY (user_id) REFERENCES users (id)
);
CREATE TABLE line_items (
  id integer PRIMARY KEY, order_id integer NOT NULL, product_id integer NOT NULL,
  CONSTRAINT line_items_order_fk FOREIGN KEY (order_id) REFERENCES orders (id),
  CONSTRAINT line_items_product_fk FOREIGN KEY (product_id) REFERENCES products (id)
);
CREATE TABLE events (id integer PRIMARY KEY, payload text);
CREATE TABLE departments (id integer PRIMARY KEY, head_id integer);
CREATE TABLE employees (
  id integer PRIMARY KEY, department_id integer NOT NULL,
  CONSTRAINT employees_department_fk FOREIGN KEY (department_id) REFERENCES departments (id)
);
ALTER TABLE departments
  ADD CONSTRAINT departments_head_fk FOREIGN KEY (head_id) REFERENCES employees (id);
CREATE VIEW user_emails AS SELECT id, email FROM users;
INSERT INTO countries VALUES (1, 'BR'), (2, 'PT');
INSERT INTO products VALUES (1, 'a'), (2, 'b');
INSERT INTO users
  SELECT i, 1 + i % 2, NULL, 'user' || i || '@corp.test', 'User ' || i, now()
  FROM generate_series(1, 20000) i;
INSERT INTO orders SELECT i, i, now() FROM generate_series(1, 20000) i;
INSERT INTO line_items SELECT i, i, 1 + i % 2 FROM generate_series(1, 20000) i;
INSERT INTO events SELECT i, 'x' FROM generate_series(1, 20000) i;
INSERT INTO departments VALUES (1, NULL);
INSERT INTO employees VALUES (1, 1);
UPDATE departments SET head_id = 1;
ANALYZE;
";

/// Runs the tapas binary with `args` and no source URL but the ones in `args`.
fn tapas(args: &[&str]) -> Result<Output> {
    // nextest sets the variable to wherever it unpacked the binary.
    let binary =
        env::var("CARGO_BIN_EXE_tapas").unwrap_or_else(|_| env!("CARGO_BIN_EXE_tapas").to_string());
    Ok(Command::new(binary)
        .args(args)
        .env_remove("TAPAS_SOURCE_URL")
        .output()?)
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[tokio::test]
async fn drafts_a_config_that_passes_strict_validation_and_runs() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let database = "tapas_init_e2e";
    let admin = connect(&format!("{base}/postgres")).await?;
    admin
        .batch_execute(&format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)"))
        .await?;
    admin
        .batch_execute(&format!("CREATE DATABASE {database}"))
        .await?;
    connect(&format!("{base}/{database}"))
        .await?
        .batch_execute(SCHEMA)
        .await?;
    let source = format!("{base}/{database}");
    let config = env::temp_dir().join(format!("tapas-init-{}.yml", process::id()));
    let sample = env::temp_dir().join(format!("tapas-init-{}.sql", process::id()));
    let config_arg = config.to_str().expect("the path is UTF-8");
    let sample_arg = sample.to_str().expect("the path is UTF-8");
    fs::remove_file(&config).ok();

    // To a file: nothing on stdout, a note on stderr.
    let written = tapas(&["init", "--source", &source, "-o", config_arg])?;
    assert!(written.status.success(), "{}", text(&written.stderr));
    assert!(written.stdout.is_empty());
    assert!(text(&written.stderr).starts_with(&format!("wrote {config_arg} (8 tables)")));
    let draft = fs::read_to_string(&config)?;

    for line in [
        "foreign_keys: false",
        "  # countries, ~2 rows: kept whole.",
        "  # events, ~20k rows, too many to keep whole: no timestamp column, so the newest 100 by \
         primary key.",
        "    order_by: id DESC",
        "    limit: { since: created_at }",
        "    of: { order_id: orders.id }",
        "      - { user_id: users.id }  # foreign key orders_user_fk",
        "      - { manager_id: users.id }  # foreign key users_manager_fk",
        "  # country_id -> countries: kept whole, so no deps needed.",
        "  # departments, ~1 rows: kept whole.",
        "      email: { fake: email }  # looks like an email address",
        "      full_name: { fake: name }  # looks like a person's name",
    ] {
        assert!(draft.contains(line), "the draft lacks `{line}`:\n{draft}");
    }
    assert!(
        draft.contains("foreign-key cycle: departments points at employees"),
        "{draft}"
    );
    assert!(
        !draft.contains("user_emails"),
        "a view isn't a table:\n{draft}"
    );

    // The draft passes the strictest check, with no warning at all.
    let checked = tapas(&["validate", config_arg, "--strict", "--source", &source])?;
    let stderr = text(&checked.stderr);
    assert!(checked.status.success(), "{stderr}");
    assert!(!stderr.contains("warning"), "{stderr}");
    assert_eq!(text(&checked.stdout).trim(), "valid: 8 tables, 8 samplers");

    // And it runs, with the emails replaced.
    let ran = tapas(&[
        config_arg, "--since", "2 weeks", "--source", &source, "-o", sample_arg,
    ])?;
    assert!(ran.status.success(), "{}", text(&ran.stderr));
    let sql = fs::read_to_string(&sample)?;
    assert!(
        sql.contains("INSERT INTO \"orders\""),
        "{}",
        &sql[..sql.len().min(300)]
    );
    assert!(!sql.contains("corp.test"), "emails are sanitized");

    // It never overwrites by itself.
    let again = tapas(&["init", "--source", &source, "-o", config_arg])?;
    assert!(!again.status.success());
    assert_eq!(
        text(&again.stderr).trim(),
        format!("Error: {config_arg} already exists; pass --force to overwrite it")
    );
    fs::write(&config, "mine\n")?;
    let forced = tapas(&["init", "--source", &source, "-o", config_arg, "--force"])?;
    assert!(forced.status.success(), "{}", text(&forced.stderr));
    assert_eq!(
        fs::read_to_string(&config)?,
        draft,
        "--force writes the draft again"
    );

    // Without -o it goes to stdout, the same text.
    let printed = tapas(&["init", "--source", &source])?;
    assert!(printed.status.success());
    assert_eq!(text(&printed.stdout), draft);
    assert!(printed.stderr.is_empty(), "{}", text(&printed.stderr));

    fs::remove_file(&config)?;
    fs::remove_file(&sample)?;
    admin
        .batch_execute(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .await?;
    Ok(())
}

#[tokio::test]
async fn refuses_a_source_with_no_tables() -> Result<()> {
    let Some(base) = url() else { return Ok(()) };
    let database = "tapas_init_empty";
    let admin = connect(&format!("{base}/postgres")).await?;
    admin
        .batch_execute(&format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)"))
        .await?;
    admin
        .batch_execute(&format!("CREATE DATABASE {database}"))
        .await?;
    let source = format!("{base}/{database}");

    let output = tapas(&["init", "--source", &source])?;
    assert!(!output.status.success());
    let (_, server) = base.rsplit_once('@').expect("the URL names a user");
    assert_eq!(
        text(&output.stderr).trim(),
        format!(
            "Error: the source (postgres://{server}/{database}) has no tables, so there is \
             nothing to sample\n\
             \n\
             hint: tapas reads the tables of current_schema(); for another schema, add \
             ?options=-c%20search_path%3Dapp to the URL"
        )
    );
    assert!(output.stdout.is_empty());
    admin
        .batch_execute(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .await?;
    Ok(())
}
