//! Runs the same sample onto a target that already has some of it, and commits per table.

use anyhow::Result;
use mysql_async::Conn;
use mysql_async::prelude::Queryable;
use tapas::output::{Conflict, Transaction};
use tapas::{Config, Options, Output, Plan};

use super::support::{connect, recreate, scalar, url};

const SCHEMA: &str = r#"
CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(100));
CREATE TABLE orders (id BIGINT PRIMARY KEY, user_id BIGINT NOT NULL, total INT NOT NULL);
CREATE TABLE audits (note VARCHAR(100));
"#;

const SEED: &str = r#"
INSERT INTO users VALUES (1, 'ana'), (2, 'bo'), (3, 'cy');
INSERT INTO orders VALUES (10, 1, 5), (20, 2, 6), (30, 3, 7);
INSERT INTO audits VALUES ('a'), ('b');
"#;

const SAMPLERS: &str = r#"
samplers:
  - table: users
    limit: all
  - table: orders
    of:
      user_id: users.id
  - table: audits
    limit: all
"#;

/// A source seeded with `SEED`, and an empty target, both with `schema`. Named `tapas_{name}_*`.
async fn databases(base: &str, name: &str, schema: &str) -> Result<Conn> {
    let mut connection = connect(base).await?;
    for side in ["source", "target"] {
        let database = format!("tapas_{name}_{side}");
        recreate(&mut connection, &database).await?;
        connection
            .query_drop(format!("USE {database}; {schema}"))
            .await?;
    }
    connection
        .query_drop(format!("USE tapas_{name}_source; {SEED}"))
        .await?;
    Ok(connection)
}

async fn drop_databases(mut connection: Conn, name: &str) -> Result<()> {
    connection
        .query_drop(format!(
            "DROP DATABASE tapas_{name}_source; DROP DATABASE tapas_{name}_target"
        ))
        .await?;
    connection.disconnect().await?;
    Ok(())
}

/// Samples `samplers` of database `tapas_{name}_source` into `tapas_{name}_target`.
async fn run(
    base: &str,
    name: &str,
    samplers: &str,
    options: Options,
) -> Result<std::collections::BTreeMap<String, u64>> {
    let config: Config = samplers.parse()?;
    tapas::command::run(
        Plan::try_new(config, None)?,
        &format!("{base}/tapas_{name}_source"),
        2,
        &Output::Database(format!("{base}/tapas_{name}_target")),
        options,
    )
    .await
}

async fn count(connection: &mut Conn, name: &str, table: &str) -> Result<u64> {
    scalar(
        connection,
        &format!("SELECT COUNT(*) FROM tapas_{name}_target.{table}"),
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rerun_onto_the_same_target_adds_nothing() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let name = "rerun_same";
    let mut connection = databases(&base, name, SCHEMA).await?;

    for transaction in [Transaction::Run, Transaction::Table] {
        let options = Options {
            transaction,
            ..Options::default()
        };
        run(&base, name, SAMPLERS, options).await?;
        run(&base, name, SAMPLERS, options).await?;
        for (table, expected) in [("users", 3), ("orders", 3)] {
            assert_eq!(
                count(&mut connection, name, table).await?,
                expected,
                "{table} after two {transaction:?} runs"
            );
        }
    }

    // A table with no unique key can't clash, so each run adds its rows again.
    assert_eq!(
        count(&mut connection, name, "audits").await?,
        8,
        "four runs of two rows"
    );
    drop_databases(connection, name).await
}

#[tokio::test(flavor = "multi_thread")]
async fn skip_keeps_the_targets_row_and_update_overwrites_it() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let name = "rerun_conflict";
    let mut connection = databases(&base, name, SCHEMA).await?;
    let name_of_user_2 = "SELECT name FROM tapas_rerun_conflict_target.users WHERE id = 2";
    let changed = "UPDATE tapas_rerun_conflict_target.users SET name = 'changed' WHERE id = 2";

    run(&base, name, SAMPLERS, Options::default()).await?;
    connection.query_drop(changed).await?;

    let skip = Options {
        on_conflict: Conflict::Skip,
        ..Options::default()
    };
    run(&base, name, SAMPLERS, skip).await?;
    let kept: Option<String> = connection.query_first(name_of_user_2).await?;
    assert_eq!(
        kept.as_deref(),
        Some("changed"),
        "skip keeps the target's row"
    );

    let update = Options {
        on_conflict: Conflict::Update,
        ..Options::default()
    };
    run(&base, name, SAMPLERS, update).await?;
    let overwritten: Option<String> = connection.query_first(name_of_user_2).await?;
    assert_eq!(
        overwritten.as_deref(),
        Some("bo"),
        "update restores the sample's row"
    );
    assert_eq!(
        count(&mut connection, name, "users").await?,
        3,
        "no row doubled"
    );
    drop_databases(connection, name).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conflict_does_not_hide_other_errors() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let name = "rerun_errors";
    // The target's names are too short: INSERT IGNORE would truncate them and go on.
    let mut connection = databases(&base, name, SCHEMA).await?;
    connection
        .query_drop("ALTER TABLE tapas_rerun_errors_target.users MODIFY name VARCHAR(2)")
        .await?;

    let error = run(&base, name, SAMPLERS, Options::default())
        .await
        .expect_err("'ana' doesn't fit");
    assert!(
        format!("{error:#}").contains("Data too long for column 'name'"),
        "{error:#}"
    );
    drop_databases(connection, name).await
}

#[tokio::test(flavor = "multi_thread")]
async fn debug_runs_a_refused_statement_row_by_row_with_its_conflict_clause() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let name = "rerun_debug";
    let mut connection = databases(&base, name, SCHEMA).await?;
    connection
        .query_drop("ALTER TABLE tapas_rerun_debug_target.users MODIFY name VARCHAR(2)")
        .await?;

    for (on_conflict, clause) in [
        (Conflict::Skip, "\nON DUPLICATE KEY UPDATE `id` = `id`;"),
        (
            Conflict::Update,
            "\nAS new\nON DUPLICATE KEY UPDATE `id` = new.`id`, `name` = new.`name`;",
        ),
    ] {
        let options = Options {
            debug: true,
            on_conflict,
            ..Options::default()
        };
        let error = run(&base, name, SAMPLERS, options)
            .await
            .expect_err("'ana' and 'cy' don't fit");
        let message = format!("{error:#}");
        // 'ana' is too long, and the first row the target refuses. The error shows that row
        // alone, with the clause it ran with.
        assert!(
            message.contains(&format!("(1, 'ana'){clause}")),
            "{on_conflict:?} shows the refused row with its clause: {message}"
        );
        assert!(
            !message.contains("'bo'"),
            "{on_conflict:?} leaves out the other rows: {message}"
        );
        assert!(
            message.contains("Data too long for column 'name'"),
            "{on_conflict:?}: {message}"
        );
    }
    drop_databases(connection, name).await
}

/// Parents, a table that fails, and a cycle that fails inside.
const CYCLE_SCHEMA: &str = r#"
CREATE TABLE accounts (id BIGINT PRIMARY KEY);
CREATE TABLE teams (id BIGINT PRIMARY KEY, account_id BIGINT NOT NULL, lead_id BIGINT NULL);
CREATE TABLE members (id BIGINT PRIMARY KEY, team_id BIGINT NOT NULL);
"#;

const CYCLE_SEED: &str = r#"
INSERT INTO accounts VALUES (1), (2);
INSERT INTO teams VALUES (1, 1, 10), (2, 2, NULL);
INSERT INTO members VALUES (10, 1), (11, 2), (12, 1);
"#;

const CYCLE_SAMPLERS: &str = r#"
samplers:
  - table: accounts
    limit: all
  - table: teams
    of:
      account_id: accounts.id
  - table: teams
    of:
      lead_id: members.id
  - table: members
    of:
      team_id: teams.id
"#;

/// Sets up the cycle's databases, where the target's `members` has a column the sample can't
/// fill, so the cycle fails once `accounts` is done.
async fn broken_cycle(base: &str, name: &str) -> Result<Conn> {
    let mut connection = connect(base).await?;
    for side in ["source", "target"] {
        let database = format!("tapas_{name}_{side}");
        recreate(&mut connection, &database).await?;
        connection
            .query_drop(format!("USE {database}; {CYCLE_SCHEMA}"))
            .await?;
    }
    connection
        .query_drop(format!("USE tapas_{name}_source; {CYCLE_SEED}"))
        .await?;
    connection
        .query_drop(format!(
            "ALTER TABLE tapas_{name}_target.members ADD note VARCHAR(10) NOT NULL"
        ))
        .await?;
    Ok(connection)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_keeps_the_tables_it_finished_and_a_rerun_completes_the_sample() -> Result<()>
{
    let Some(base) = url() else {
        return Ok(());
    };

    for (name, transaction, accounts_kept) in [
        ("rerun_fail_run", Transaction::Run, 0),
        ("rerun_fail_table", Transaction::Table, 2),
    ] {
        let mut connection = broken_cycle(&base, name).await?;
        let options = Options {
            transaction,
            ..Options::default()
        };
        run(&base, name, CYCLE_SAMPLERS, options)
            .await
            .expect_err("the target's members need a note");
        assert_eq!(
            count(&mut connection, name, "accounts").await?,
            accounts_kept,
            "accounts, which finished before the failure, after a failed {transaction:?} run"
        );
        for table in ["teams", "members"] {
            assert_eq!(
                count(&mut connection, name, table).await?,
                0,
                "{table} is in the cycle that failed, so none of it is committed ({transaction:?})"
            );
        }

        // Fix the target, and run again.
        connection
            .query_drop(format!(
                "ALTER TABLE tapas_{name}_target.members DROP COLUMN note"
            ))
            .await?;
        let rows = run(&base, name, CYCLE_SAMPLERS, options).await?;
        assert_eq!(rows["accounts"], 2);
        for (table, expected) in [("accounts", 2), ("teams", 2), ("members", 3)] {
            assert_eq!(
                count(&mut connection, name, table).await?,
                expected,
                "{table} after the rerun ({transaction:?})"
            );
        }
        drop_databases(connection, name).await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cycle_commits_all_its_tables_at_once() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let name = "rerun_cycle";
    let mut connection = broken_cycle(&base, name).await?;
    connection
        .query_drop(format!(
            "ALTER TABLE tapas_{name}_target.members DROP COLUMN note"
        ))
        .await?;
    // A table the cycle's children wait for, whose own rows the target refuses: it fails after
    // the cycle's tables are done, which must have committed them together.
    connection
        .query_drop(format!(
            "USE tapas_{name}_source; CREATE TABLE notes (id BIGINT PRIMARY KEY, member_id BIGINT NOT NULL);
             INSERT INTO notes VALUES (1, 10);
             USE tapas_{name}_target; CREATE TABLE notes (id BIGINT PRIMARY KEY, member_id BIGINT NOT NULL, extra INT NOT NULL);"
        ))
        .await?;
    let samplers =
        format!("{CYCLE_SAMPLERS}  - table: notes\n    of:\n      member_id: members.id\n");
    let options = Options {
        transaction: Transaction::Table,
        ..Options::default()
    };
    run(&base, name, &samplers, options)
        .await
        .expect_err("notes can't be written");
    for (table, expected) in [("accounts", 2), ("teams", 2), ("members", 3), ("notes", 0)] {
        assert_eq!(
            count(&mut connection, name, table).await?,
            expected,
            "{table}: the cycle and what it waited for are committed, notes is not"
        );
    }
    drop_databases(connection, name).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_keeps_its_finished_tables_without_being_told_to() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let name = "rerun_default";
    let mut connection = broken_cycle(&base, name).await?;
    run(&base, name, CYCLE_SAMPLERS, Options::default())
        .await
        .expect_err("the target's members need a note");
    assert_eq!(
        count(&mut connection, name, "accounts").await?,
        2,
        "accounts finished before the failure, and the default commits per table"
    );
    drop_databases(connection, name).await
}

/// Samples `SAMPLERS` of `tapas_{name}_source` into a SQL file, and returns what the file holds.
async fn sql_file(base: &str, name: &str, on_conflict: Conflict) -> Result<String> {
    let path = std::env::temp_dir().join(format!("tapas-{name}-{}.sql", std::process::id()));
    let config: Config = SAMPLERS.parse()?;
    tapas::command::run(
        Plan::try_new(config, None)?,
        &format!("{base}/tapas_{name}_source"),
        2,
        &Output::File(path.clone()),
        Options {
            on_conflict,
            ..Options::default()
        },
    )
    .await?;
    let sql = std::fs::read_to_string(&path)?;
    std::fs::remove_file(&path)?;
    Ok(sql)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sql_file_with_skip_or_update_loads_onto_rows_that_exist() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let name = "rerun_file";
    let mut connection = databases(&base, name, SCHEMA).await?;
    let load = |sql: &str| format!("USE tapas_{name}_target; {sql}");
    let name_of_user_2 = format!("SELECT name FROM tapas_{name}_target.users WHERE id = 2");
    let changed = format!("UPDATE tapas_{name}_target.users SET name = 'changed' WHERE id = 2");

    // Plain INSERTs, as before: a second load clashes on the first row.
    let plain = sql_file(&base, name, Conflict::Fail).await?;
    assert!(!plain.contains("ON DUPLICATE KEY"), "{plain}");
    connection.query_drop(load(&plain)).await?;
    let error = connection
        .query_drop(load(&plain))
        .await
        .expect_err("the rows are there already");
    assert!(error.to_string().contains("Duplicate entry"), "{error}");

    connection.query_drop(changed).await?;
    let skip = sql_file(&base, name, Conflict::Skip).await?;
    assert!(
        skip.contains("ON DUPLICATE KEY UPDATE `id` = `id`"),
        "{skip}"
    );
    connection.query_drop(load(&skip)).await?;
    let kept: Option<String> = connection.query_first(&name_of_user_2).await?;
    assert_eq!(
        kept.as_deref(),
        Some("changed"),
        "skip keeps the target's row"
    );

    let update = sql_file(&base, name, Conflict::Update).await?;
    connection.query_drop(load(&update)).await?;
    let overwritten: Option<String> = connection.query_first(&name_of_user_2).await?;
    assert_eq!(overwritten.as_deref(), Some("bo"), "update overwrites it");
    assert_eq!(count(&mut connection, name, "users").await?, 3);
    assert_eq!(count(&mut connection, name, "orders").await?, 3);
    drop_databases(connection, name).await
}
