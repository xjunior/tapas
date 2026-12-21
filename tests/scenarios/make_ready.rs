//! `--truncate`, `--create` and `--force-create` make the target's tables ready before the rows
//! go in.

use std::process::Stdio;
use std::time::Duration;
use std::{env, fs, process};

use anyhow::{Context, Result};
use tapas::db::{Side, Source};
use tapas::output::{Conflict, Create, Transaction};
use tapas::{Config, Options, Output, Plan};

use super::{Database, finish, tapas_command, wait_for};

/// The source's tables, and the tables of a target that has them all.
fn schema<D: Database>() -> String {
    format!(
        "
CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(100) NOT NULL);
CREATE TABLE orders (
  id {} PRIMARY KEY,
  user_id BIGINT NOT NULL,
  total INT NOT NULL DEFAULT 0,
  CONSTRAINT orders_user_fk FOREIGN KEY (user_id) REFERENCES users (id)
);
",
        D::AUTO_ID
    )
}

const SEED: &str = "
INSERT INTO users VALUES (1, 'ana'), (2, 'bo');
INSERT INTO orders VALUES (10, 1, 5), (20, 2, 6);
";

/// A users table with a row the sample lacks, and no orders.
const USERS_ONLY: &str = "
CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(100) NOT NULL);
INSERT INTO users VALUES (99, 'old');
";

/// A users table of another shape, with a row the sample lacks, orders that point at it, and a
/// table the plan lacks.
const OTHER_SHAPES: &str = "
CREATE TABLE users (id BIGINT PRIMARY KEY, nickname TEXT);
INSERT INTO users VALUES (99, 'old');
CREATE TABLE orders (
  id BIGINT PRIMARY KEY, user_id BIGINT NOT NULL, FOREIGN KEY (user_id) REFERENCES users (id)
);
CREATE TABLE unrelated (id INT);
INSERT INTO unrelated VALUES (1);
";

const SAMPLERS: &str = "
samplers:
  - table: users
    limit: all
  - table: orders
    of:
      user_id: users.id
";

/// A source with the schema and `SEED`, and a target with `target_schema`, called
/// `tapas_{name}_source` and `_target`. Returns a connection to the target.
async fn databases<D: Database>(base: &str, name: &str, target_schema: &str) -> Result<D> {
    D::create(base, &format!("tapas_{name}_source"), &schema::<D>())
        .await?
        .execute(SEED)
        .await?;
    D::create(base, &format!("tapas_{name}_target"), target_schema).await
}

/// Samples `tapas_{name}_source` into `tapas_{name}_target`.
pub async fn run(base: &str, name: &str, options: Options) -> Result<()> {
    let config: Config = SAMPLERS.parse()?;
    tapas::command::run(
        Plan::try_new(config, None)?,
        &format!("{base}/tapas_{name}_source"),
        2,
        &Output::Database(format!("{base}/tapas_{name}_target")),
        options,
    )
    .await?;
    Ok(())
}

/// The columns of `table`, in order.
async fn columns<D: Database>(target: &mut D, table: &str) -> Result<Vec<String>> {
    let rows = target
        .rows(&format!(
            "SELECT column_name FROM information_schema.columns \
             WHERE table_schema = {} AND table_name = '{table}' ORDER BY ordinal_position",
            D::CURRENT_SCHEMA
        ))
        .await?;
    Ok(rows.into_iter().flatten().flatten().collect())
}

pub async fn truncate_empties_the_tables_first_even_with_foreign_keys<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "prep_truncate";
    let mut target = databases::<D>(&base, name, &schema::<D>()).await?;
    target
        .execute(
            "INSERT INTO users VALUES (1, 'stale'), (99, 'old'); \
             INSERT INTO orders VALUES (98, 99, 1)",
        )
        .await?;

    let options = Options {
        truncate: true,
        ..Options::default()
    };
    run(&base, name, options).await?;

    assert_eq!(target.count("users").await?, 2, "no user 99");
    assert_eq!(target.count("orders").await?, 2, "no order 98");
    assert_eq!(
        target.scalar("SELECT name FROM users WHERE id = 1").await?,
        "ana",
        "the sampled row replaced the stale one"
    );
    finish::<D>(&base, name).await
}

pub async fn without_truncate_the_targets_rows_stay<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "prep_no_truncate";
    let mut target = databases::<D>(&base, name, &schema::<D>()).await?;
    target
        .execute("INSERT INTO users VALUES (99, 'old')")
        .await?;

    run(&base, name, Options::default()).await?;

    assert_eq!(target.count("users").await?, 3);
    finish::<D>(&base, name).await
}

pub async fn create_makes_the_missing_tables_and_keeps_the_existing_ones<D: Database>() -> Result<()>
{
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "prep_create";
    let mut target = databases::<D>(&base, name, USERS_ONLY).await?;

    let options = Options {
        create: Create::Missing,
        ..Options::default()
    };
    run(&base, name, options).await?;
    // A second run finds both tables and carries on.
    run(&base, name, options).await?;

    assert_eq!(target.count("users").await?, 3, "users kept its row");
    assert_eq!(target.count("orders").await?, 2);
    let keys = target
        .rows(&format!(
            "SELECT constraint_name FROM information_schema.table_constraints \
             WHERE table_schema = {} AND table_name = 'orders' \
             AND constraint_type = 'FOREIGN KEY'",
            D::CURRENT_SCHEMA
        ))
        .await?;
    let keys: Vec<String> = keys.into_iter().flatten().flatten().collect();
    let made: &[&str] = if D::CREATE_KEEPS_FOREIGN_KEYS {
        &["orders_user_fk"]
    } else {
        &[]
    };
    assert_eq!(keys, made, "the table came with the keys --create makes");
    finish::<D>(&base, name).await
}

pub async fn force_create_replaces_the_tables_and_leaves_the_others_alone<D: Database>()
-> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "prep_force";
    let mut target = databases::<D>(&base, name, OTHER_SHAPES).await?;

    let options = Options {
        create: Create::Replace,
        ..Options::default()
    };
    run(&base, name, options).await?;

    assert_eq!(
        columns(&mut target, "users").await?,
        ["id", "name"],
        "users has the source's shape"
    );
    assert_eq!(target.count("users").await?, 2, "the stale row is gone");
    assert_eq!(target.count("orders").await?, 2);
    assert_eq!(target.count("unrelated").await?, 1, "not in the plan");
    finish::<D>(&base, name).await
}

pub async fn create_and_truncate_together_make_what_is_missing_and_empty_the_rest<D: Database>()
-> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "prep_both";
    let mut target = databases::<D>(&base, name, USERS_ONLY).await?;

    let options = Options {
        create: Create::Missing,
        truncate: true,
        ..Options::default()
    };
    run(&base, name, options).await?;

    assert_eq!(target.count("users").await?, 2);
    assert_eq!(target.count("orders").await?, 2);
    finish::<D>(&base, name).await
}

pub async fn a_failed_run_in_one_transaction_leaves_the_new_tables_empty<D: Database>() -> Result<()>
{
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "prep_rollback";
    let mut target = databases::<D>(&base, name, "").await?;

    // MySQL commits a CREATE TABLE as it runs, so a table it created stays, but the rows the run
    // wrote must still roll back with the run. The cap can stop the run before the writer reached
    // the CREATEs, and then it never runs them.
    let options = Options {
        create: Create::Missing,
        transaction: Transaction::Run,
        max_rows: Some(3),
        ..Options::default()
    };
    let error = run(&base, name, options)
        .await
        .expect_err("the cap stops the run");
    assert!(
        format!("{error:#}").contains("--max-rows"),
        "unexpected error: {error:#}"
    );

    assert_eq!(rows_if_created(&mut target, "users").await?, 0);
    assert_eq!(rows_if_created(&mut target, "orders").await?, 0);
    finish::<D>(&base, name).await
}

/// Returns how many rows `table` holds in the target, or 0 when it doesn't exist.
async fn rows_if_created<D: Database>(target: &mut D, table: &str) -> Result<u64> {
    let exists = target
        .scalar(&format!(
            "SELECT COUNT(*) FROM information_schema.tables \
             WHERE table_schema = {} AND table_name = '{table}'",
            D::CURRENT_SCHEMA
        ))
        .await?;
    match exists.as_str() {
        "0" => Ok(0),
        _ => target.count(table).await,
    }
}

/// Samples the source into a SQL file, and returns what the file holds.
pub async fn file(base: &str, name: &str, options: Options) -> Result<String> {
    let config: Config = SAMPLERS.parse()?;
    let output = env::temp_dir().join(format!("tapas-{name}-{}.sql", process::id()));
    tapas::command::run(
        Plan::try_new(config, None)?,
        &format!("{base}/tapas_{name}_source"),
        2,
        &Output::File(output.clone()),
        // Plain INSERTs, as `tapas run` writes a file without --on-conflict.
        Options {
            on_conflict: Conflict::Fail,
            ..options
        },
    )
    .await?;
    let sql = fs::read_to_string(&output)?;
    fs::remove_file(&output)?;
    Ok(sql)
}

/// Loads `sql` into the target, as the database's own client would.
async fn load<D: Database>(target: &mut D, sql: &str) -> Result<()> {
    target.execute(sql).await.context("loading the SQL file")
}

pub async fn a_file_with_truncate_loads_into_empty_tables_and_into_ones_with_stale_rows<
    D: Database,
>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "prep_file_truncate";
    let mut target = databases::<D>(&base, name, &schema::<D>()).await?;
    let options = Options {
        truncate: true,
        ..Options::default()
    };
    let sql = file(&base, name, options).await?;
    assert!(sql.contains(&D::truncate(&["orders", "users"])), "{sql}");
    assert!(!sql.contains(&format!("{};", D::BEGIN)), "{sql}");

    load(&mut target, &sql).await?;
    assert_eq!(target.count("users").await?, 2);
    assert_eq!(target.count("orders").await?, 2);

    // Stale rows, among them one that clashes with the sample: loading the file again empties
    // the tables first.
    target
        .execute(
            "INSERT INTO users VALUES (99, 'old'); \
             INSERT INTO orders VALUES (98, 99, 1)",
        )
        .await?;
    load(&mut target, &sql).await?;
    assert_eq!(target.count("users").await?, 2, "no user 99");
    assert_eq!(target.count("orders").await?, 2, "no order 98");
    finish::<D>(&base, name).await
}

pub async fn a_file_with_create_makes_the_missing_tables_and_keeps_the_existing_ones<
    D: Database,
>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "prep_file_create";
    let options = Options {
        create: Create::Missing,
        ..Options::default()
    };

    // An empty database: both tables are made.
    let mut target = databases::<D>(&base, name, "").await?;
    let sql = file(&base, name, options).await?;
    let quote = D::QUOTE;
    assert!(
        sql.contains(&format!("CREATE TABLE IF NOT EXISTS {quote}users{quote}")),
        "{sql}"
    );
    load(&mut target, &sql).await?;
    assert_eq!(target.count("users").await?, 2);
    assert_eq!(target.count("orders").await?, 2);
    target
        .execute("INSERT INTO orders (user_id, total) VALUES (1, 1)")
        .await
        .context("the database numbers a new order past the copied ones")?;

    // A database with users and a row the sample lacks, and no orders: users keeps its row.
    let mut target = databases::<D>(&base, name, USERS_ONLY).await?;
    load(&mut target, &sql).await?;
    assert_eq!(target.count("users").await?, 3);
    assert_eq!(target.count("orders").await?, 2);

    // Without --truncate the file ends in plain INSERTs, so rows the target holds clash.
    let error = load(&mut target, &sql)
        .await
        .expect_err("the rows are loaded twice");
    assert!(
        format!("{error:#}").contains(D::DUPLICATE_KEY),
        "unexpected error: {error:#}"
    );
    finish::<D>(&base, name).await
}

pub async fn a_file_with_force_create_replaces_the_tables_and_leaves_the_others_alone<
    D: Database,
>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "prep_file_force";
    let options = Options {
        create: Create::Replace,
        ..Options::default()
    };

    // An empty database: nothing to drop, both tables are made.
    let mut target = databases::<D>(&base, name, "").await?;
    let sql = file(&base, name, options).await?;
    let quote = D::QUOTE;
    assert!(
        sql.contains(&format!(
            "DROP TABLE IF EXISTS {quote}orders{quote}, {quote}users{quote};\n"
        )),
        "{sql}"
    );
    load(&mut target, &sql).await?;
    assert_eq!(target.count("users").await?, 2);

    // Tables of other shapes, one with a row that clashes with the sample, and a table the plan
    // lacks.
    let mut target = databases::<D>(&base, name, OTHER_SHAPES).await?;
    target
        .execute("INSERT INTO users VALUES (1, 'clash')")
        .await?;
    load(&mut target, &sql).await?;
    assert_eq!(
        columns(&mut target, "users").await?,
        ["id", "name"],
        "users has the source's shape"
    );
    assert_eq!(target.count("users").await?, 2);
    assert_eq!(target.count("orders").await?, 2);
    assert_eq!(target.count("unrelated").await?, 1);
    finish::<D>(&base, name).await
}

/// What `tapas run` logs with `flags`, sampling `tapas_{name}_source` into `tapas_{name}_target`.
fn log_of_a_run(base: &str, name: &str, flags: &[&str]) -> Result<String> {
    let config = env::temp_dir().join(format!("tapas-{name}-{}.yml", process::id()));
    fs::write(&config, SAMPLERS)?;
    let output = tapas_command()
        .arg(&config)
        .args(["--source", &format!("{base}/tapas_{name}_source")])
        .args(["--target", &format!("{base}/tapas_{name}_target")])
        .args(flags)
        .output()?;
    fs::remove_file(&config)?;
    let log = String::from_utf8(output.stderr)?;
    anyhow::ensure!(
        output.status.success(),
        "tapas failed with {flags:?}: {log}"
    );
    Ok(log)
}

/// Where the line of `log` that holds `words` starts.
fn line_at(log: &str, words: &str) -> Result<usize> {
    log.find(words)
        .with_context(|| format!("no line says `{words}`: {log}"))
}

pub async fn a_run_says_what_it_does_to_the_tables_before_the_first_row<D: Database>() -> Result<()>
{
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "prep_log";
    databases::<D>(&base, name, &schema::<D>()).await?;
    let reading = "reading the definitions of 2 tables from the source";
    let first_row = "users: done";

    let replaced = log_of_a_run(&base, name, &["--force-create"])?;
    let dropping = line_at(&replaced, "dropping and creating 2 tables in the target")?;
    assert!(line_at(&replaced, reading)? < dropping, "{replaced}");
    assert!(dropping < line_at(&replaced, first_row)?, "{replaced}");

    let created = log_of_a_run(&base, name, &["--create"])?;
    let creating = line_at(
        &created,
        "creating 2 tables in the target, unless they exist",
    )?;
    assert!(line_at(&created, reading)? < creating, "{created}");
    assert!(!created.contains("emptying"), "{created}");

    let both = log_of_a_run(&base, name, &["--create", "--truncate"])?;
    line_at(
        &both,
        "creating 2 tables in the target, unless they exist, and emptying them",
    )?;

    let emptied = log_of_a_run(&base, name, &["--truncate"])?;
    let emptying = line_at(&emptied, "emptying 2 tables in the target")?;
    assert!(emptying < line_at(&emptied, first_row)?, "{emptied}");
    assert!(!emptied.contains("definitions"), "it reads none: {emptied}");

    let plain = log_of_a_run(&base, name, &[])?;
    assert!(
        !plain.contains("definitions") && !plain.contains("in the target"),
        "it leaves the tables alone: {plain}"
    );
    finish::<D>(&base, name).await
}

pub async fn a_run_waits_for_the_target_to_prepare_its_tables_before_it_extracts<D: Database>()
-> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "prep_wait";
    let target_name = format!("tapas_{name}_target");
    drop(databases::<D>(&base, name, &schema::<D>()).await?);
    let mut watcher = D::connect(&format!("{base}/tapas_{name}_source")).await?;
    // An uncommitted row, which holds up the statement that empties `users`.
    let mut blocker = D::connect(&format!("{base}/{target_name}")).await?;
    blocker
        .execute(&format!(
            "{}; INSERT INTO users VALUES (99, 'held')",
            D::BEGIN
        ))
        .await?;
    let config = env::temp_dir().join(format!("tapas-{name}-{}.yml", process::id()));
    fs::write(&config, SAMPLERS)?;
    let tapas = tapas_command()
        .arg(&config)
        .args(["--source", &format!("{base}/tapas_{name}_source")])
        .args(["--target", &format!("{base}/{target_name}")])
        .arg("--truncate")
        .stderr(Stdio::piped())
        .spawn()?;
    wait_for(
        &mut watcher,
        &D::sessions(&target_name, Some("TRUNCATE%")),
        |emptying| emptying > 0,
    )
    .await?;
    // Long enough for a run that didn't wait to start its first query.
    tokio::time::sleep(Duration::from_millis(500)).await;
    blocker.execute("ROLLBACK").await?;

    let output = tapas.wait_with_output()?;
    fs::remove_file(&config)?;
    let log = String::from_utf8(output.stderr)?;
    assert!(output.status.success(), "{log}");
    let ready = line_at(&log, "the target's tables are ready")?;
    assert!(
        line_at(&log, "emptying 2 tables in the target")? < ready,
        "{log}"
    );
    assert!(
        ready < line_at(&log, "running 1 queries")?,
        "no query runs while the target still empties its tables: {log}"
    );
    drop(blocker);
    drop(watcher);
    finish::<D>(&base, name).await
}

pub async fn reading_the_definitions_says_how_many_were_read<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "prep_count";
    drop(databases::<D>(&base, name, &schema::<D>()).await?);
    let source = Source::open(Side::Source, &format!("{base}/tapas_{name}_source"), 1)?;

    let mut counts = Vec::new();
    let definitions = source
        .definitions(&["users", "orders"], |read| counts.push(read))
        .await?;
    source.disconnect().await;

    assert_eq!(definitions.len(), 2);
    assert_eq!(
        counts.last(),
        Some(&2),
        "the last count is every table, so a display never ends short of the total"
    );
    finish::<D>(&base, name).await
}
