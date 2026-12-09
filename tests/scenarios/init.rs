//! `tapas init`: the draft it writes from the catalogs must pass `validate --strict` and run.

use std::process::Output;
use std::{env, fs, process};

use anyhow::Result;

use super::{Database, tapas_command};

/// Runs the tapas binary with `args` and no source URL but the ones in `args`.
pub fn tapas(args: &[&str]) -> Result<Output> {
    Ok(tapas_command().args(args).output()?)
}

pub fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Eight tables of every kind the draft tells apart, and a view, which it leaves out.
fn schema<D: Database>() -> String {
    let (datetime, zoned) = (D::DATETIME, D::DATETIME_WITH_ZONE);
    format!(
        "
CREATE TABLE countries (id INT PRIMARY KEY, code CHAR(2) NOT NULL);
CREATE TABLE products (id INT PRIMARY KEY, title VARCHAR(40));
CREATE TABLE users (
  id INT PRIMARY KEY, country_id INT NOT NULL, manager_id INT NULL,
  email VARCHAR(80) NOT NULL, full_name VARCHAR(60), created_at {zoned} NOT NULL,
  CONSTRAINT users_country_fk FOREIGN KEY (country_id) REFERENCES countries (id),
  CONSTRAINT users_manager_fk FOREIGN KEY (manager_id) REFERENCES users (id)
);
CREATE TABLE orders (
  id INT PRIMARY KEY, user_id INT NOT NULL, created_at {datetime} NOT NULL,
  CONSTRAINT orders_user_fk FOREIGN KEY (user_id) REFERENCES users (id)
);
CREATE TABLE line_items (
  id INT PRIMARY KEY, order_id INT NOT NULL, product_id INT NOT NULL,
  CONSTRAINT line_items_order_fk FOREIGN KEY (order_id) REFERENCES orders (id),
  CONSTRAINT line_items_product_fk FOREIGN KEY (product_id) REFERENCES products (id)
);
CREATE TABLE events (id INT PRIMARY KEY, payload VARCHAR(20));
CREATE TABLE departments (id INT PRIMARY KEY, head_id INT NULL);
CREATE TABLE employees (
  id INT PRIMARY KEY, department_id INT NOT NULL,
  CONSTRAINT employees_department_fk FOREIGN KEY (department_id) REFERENCES departments (id)
);
ALTER TABLE departments
  ADD CONSTRAINT departments_head_fk FOREIGN KEY (head_id) REFERENCES employees (id);
CREATE VIEW user_emails AS SELECT id, email FROM users;
"
    )
}

/// 20,000 rows in the big tables, a few in the small ones.
fn seed<D: Database>() -> String {
    let rows = D::series(20_000);
    format!(
        "
INSERT INTO countries VALUES (1, 'BR'), (2, 'PT');
INSERT INTO products VALUES (1, 'a'), (2, 'b');
INSERT INTO users
  SELECT i, 1 + i % 2, NULL, CONCAT('user', i, '@corp.test'), CONCAT('User ', i), NOW()
  FROM {rows};
INSERT INTO orders SELECT i, i, NOW() FROM {rows};
INSERT INTO line_items SELECT i, i, 1 + i % 2 FROM {rows};
INSERT INTO events SELECT i, 'x' FROM {rows};
INSERT INTO departments VALUES (1, NULL);
INSERT INTO employees VALUES (1, 1);
UPDATE departments SET head_id = 1;
{} countries, products, users, orders, line_items, events, departments, employees;
",
        D::ANALYZE
    )
}

pub async fn drafts_a_config_that_passes_strict_validation_and_runs<D: Database>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let database = "tapas_init_e2e";
    D::create(&base, database, &schema::<D>())
        .await?
        .execute(&seed::<D>())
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
        "rows, too many to keep whole: no timestamp column, so the newest 100 by primary key.",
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
    // The estimate of a big table is exact where the database counts every row, and moves from
    // run to run where it samples them.
    let events = draft
        .lines()
        .find_map(|line| line.strip_prefix("  # events, ~"))
        .and_then(|rest| rest.split_once("k rows, too many to keep whole"))
        .and_then(|(thousands, _)| thousands.parse::<u64>().ok())
        .unwrap_or_else(|| panic!("the draft estimates the events in thousands:\n{draft}"));
    assert!(
        D::estimates(20_000).contains(&(events * 1000)),
        "~{events}k events:\n{draft}"
    );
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
    let quote = D::QUOTE;
    assert!(
        sql.contains(&format!("INSERT INTO {quote}orders{quote}")),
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
    D::drop_database(&base, database).await
}

pub async fn refuses_a_source_with_no_tables<D: Database>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let database = "tapas_init_empty";
    D::create(&base, database, "").await?;
    let source = format!("{base}/{database}");

    let output = tapas(&["init", "--source", &source])?;
    assert!(!output.status.success());
    let (_, server) = base.rsplit_once('@').expect("the URL names a user");
    assert_eq!(
        text(&output.stderr).trim(),
        format!(
            "Error: the source ({}://{server}/{database}) has no tables, so there is nothing to \
             sample{}",
            D::SCHEME,
            D::NO_TABLES_HINT
        )
    );
    assert!(output.stdout.is_empty());
    D::drop_database(&base, database).await
}

pub async fn drafts_null_for_a_bit_column_the_run_then_accepts<D: Database>() -> Result<()> {
    let Some(base) = D::url() else { return Ok(()) };
    let database = "tapas_init_bit";
    D::create(
        &base,
        database,
        "CREATE TABLE people (id INT PRIMARY KEY, ssn BIT(9), credit_card BIT(16), phone BIT(8));
         INSERT INTO people VALUES (1, B'101010101', B'1010101010101010', B'10101010'),
           (2, NULL, NULL, NULL);",
    )
    .await?;
    let source = format!("{base}/{database}");
    let config = env::temp_dir().join(format!("tapas-init-bit-{}.yml", process::id()));
    let sample = env::temp_dir().join(format!("tapas-init-bit-{}.sql", process::id()));
    let config_arg = config.to_str().expect("the path is UTF-8");
    let sample_arg = sample.to_str().expect("the path is UTF-8");
    fs::remove_file(&config).ok();

    let written = tapas(&["init", "--source", &source, "-o", config_arg])?;
    assert!(written.status.success(), "{}", text(&written.stderr));
    let draft = fs::read_to_string(&config)?;
    for rule in [
        // A fake of digits fits a number column, and not a column of bits.
        "      ssn: null  # looks like a government ID; NULL, since no fake makes bits",
        "      credit_card: null  # looks like payment details; NULL, since no fake makes bits",
        "      phone: null  # looks like a phone number; NULL, since no fake makes bits",
    ] {
        assert!(draft.contains(rule), "the draft lacks `{rule}`:\n{draft}");
    }

    let ran = tapas(&[config_arg, "--source", &source, "-o", sample_arg])?;
    assert!(ran.status.success(), "{}", text(&ran.stderr));

    fs::remove_file(&config)?;
    fs::remove_file(&sample)?;
    D::drop_database(&base, database).await
}
