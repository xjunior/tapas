//! Runs the same sample onto a target that already has some of it, and commits per table.

use std::collections::BTreeMap;
use std::{env, fs, process};

use anyhow::Result;
use tapas::output::{Conflict, Transaction};
use tapas::{Config, Options, Output, Plan};

use super::{Database, finish};

const SCHEMA: &str = r#"
CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(100));
CREATE TABLE orders (id BIGINT PRIMARY KEY, user_id BIGINT NOT NULL, total INT NOT NULL);
CREATE TABLE audits (note VARCHAR(100));
"#;

/// `SCHEMA` on a target whose names are too short for the sample's.
const SHORT_NAMES: &str = r#"
CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(2));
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

/// A source with `source_schema` and `seed`, and an empty target with `target_schema`, called
/// `tapas_{name}_source` and `_target`. Returns connections to both.
async fn databases<D: Database>(
    base: &str,
    name: &str,
    (source_schema, seed): (&str, &str),
    target_schema: &str,
) -> Result<(D, D)> {
    let mut source = D::create(base, &format!("tapas_{name}_source"), source_schema).await?;
    source.execute(seed).await?;
    let target = D::create(base, &format!("tapas_{name}_target"), target_schema).await?;
    Ok((source, target))
}

/// Samples `samplers` of `tapas_{name}_source` into `tapas_{name}_target`.
async fn run(
    base: &str,
    name: &str,
    samplers: &str,
    options: Options,
) -> Result<BTreeMap<String, u64>> {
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

pub async fn a_rerun_onto_the_same_target_adds_nothing<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "rerun_same";
    let (mut source, mut target) = databases::<D>(&base, name, (SCHEMA, SEED), SCHEMA).await?;

    for transaction in [Transaction::Run, Transaction::Table] {
        for on_conflict in [Conflict::Skip, Conflict::Update] {
            let options = Options {
                on_conflict,
                transaction,
                ..Options::default()
            };
            run(&base, name, SAMPLERS, options).await?;
        }
        for (table, expected) in [("users", 3), ("orders", 3)] {
            assert_eq!(
                target.count(table).await?,
                expected,
                "{table} after two {transaction:?} runs"
            );
        }
    }

    // A table with no unique key can't clash, so each run adds its rows again.
    assert_eq!(target.count("audits").await?, 8, "four runs of two rows");
    let users = "SELECT id, name FROM users ORDER BY id";
    assert_eq!(
        target.rows(users).await?,
        source.rows(users).await?,
        "every user as the source has it"
    );
    let dangling = target
        .scalar(
            "SELECT COUNT(*) FROM orders o \
             WHERE NOT EXISTS (SELECT 1 FROM users u WHERE u.id = o.user_id)",
        )
        .await?;
    assert_eq!(dangling, "0", "every order's user came along");
    finish::<D>(&base, name).await
}

pub async fn skip_keeps_the_targets_row_and_update_overwrites_it<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "rerun_conflict";
    let (_, mut target) = databases::<D>(&base, name, (SCHEMA, SEED), SCHEMA).await?;
    let name_of_user_2 = "SELECT name FROM users WHERE id = 2";

    run(&base, name, SAMPLERS, Options::default()).await?;
    target
        .execute("UPDATE users SET name = 'changed' WHERE id = 2")
        .await?;

    run(&base, name, SAMPLERS, Options::default()).await?;
    assert_eq!(
        target.scalar(name_of_user_2).await?,
        "changed",
        "the default, skip, keeps the target's row"
    );

    let skip = Options {
        on_conflict: Conflict::Skip,
        ..Options::default()
    };
    run(&base, name, SAMPLERS, skip).await?;
    assert_eq!(
        target.scalar(name_of_user_2).await?,
        "changed",
        "skip keeps the target's row"
    );

    let update = Options {
        on_conflict: Conflict::Update,
        ..Options::default()
    };
    run(&base, name, SAMPLERS, update).await?;
    assert_eq!(
        target.scalar(name_of_user_2).await?,
        "bo",
        "update restores the sample's row"
    );
    assert_eq!(target.count("users").await?, 3, "no row doubled");
    finish::<D>(&base, name).await
}

pub async fn a_conflict_does_not_hide_other_errors<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "rerun_errors";
    // The target's names are too short: MySQL's INSERT IGNORE would truncate them and go on.
    let (_, mut target) = databases::<D>(&base, name, (SCHEMA, SEED), SHORT_NAMES).await?;

    let error = run(&base, name, SAMPLERS, Options::default())
        .await
        .expect_err("'ana' doesn't fit");
    assert!(
        format!("{error:#}").contains(&D::too_long("name", 2)),
        "{error:#}"
    );

    // Names that fit, an order the target holds already, and one that breaks a constraint of its
    // own.
    target
        .execute(
            "DROP TABLE users; \
             CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(100)); \
             DELETE FROM orders; \
             INSERT INTO orders VALUES (10, 1, 5); \
             ALTER TABLE orders ADD CONSTRAINT small CHECK (total < 7)",
        )
        .await?;
    let error = run(&base, name, SAMPLERS, Options::default())
        .await
        .expect_err("the order totalling 7 breaks the check");
    assert!(format!("{error:#}").contains("small"), "{error:#}");
    finish::<D>(&base, name).await
}

pub async fn debug_runs_a_refused_statement_row_by_row_with_its_conflict_clause<D: Database>()
-> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "rerun_debug";
    databases::<D>(&base, name, (SCHEMA, SEED), SHORT_NAMES).await?;

    for on_conflict in [Conflict::Skip, Conflict::Update] {
        let options = Options {
            debug: true,
            on_conflict,
            ..Options::default()
        };
        let error = run(&base, name, SAMPLERS, options)
            .await
            .expect_err("'ana' doesn't fit");
        let message = format!("{error:#}");
        // 'ana' is too long, and the first row the target refuses. The error shows that row
        // alone, with the clause it ran with.
        let clause = D::conflict_clause(on_conflict, &["id", "name"]);
        assert!(
            message.contains(&format!("({}, 'ana'){clause}", D::literal(1))),
            "{on_conflict:?} shows the refused row with its clause: {message}"
        );
        assert!(
            !message.contains("'bo'") && !message.contains("),\n("),
            "{on_conflict:?} leaves out the other rows: {message}"
        );
        assert!(
            message.contains(&D::too_long("name", 2)),
            "{on_conflict:?}: {message}"
        );
    }
    finish::<D>(&base, name).await
}

/// Parents, a table that fails, and a cycle that fails inside. The database numbers a new
/// account itself.
fn cycle_schema<D: Database>() -> String {
    format!(
        "
CREATE TABLE accounts (id {} PRIMARY KEY, name VARCHAR(10));
CREATE TABLE teams (id BIGINT PRIMARY KEY, account_id BIGINT NOT NULL, lead_id BIGINT NULL);
CREATE TABLE members (id BIGINT PRIMARY KEY, team_id BIGINT NOT NULL);
",
        D::AUTO_ID
    )
}

const CYCLE_SEED: &str = r#"
INSERT INTO accounts VALUES (1, 'one'), (2, 'two');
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
/// fill, so the cycle fails once `accounts` is done. Returns connections to both.
async fn broken_cycle<D: Database>(base: &str, name: &str) -> Result<(D, D)> {
    let schema = cycle_schema::<D>();
    let (source, mut target) = databases::<D>(base, name, (&schema, CYCLE_SEED), &schema).await?;
    target
        .execute("ALTER TABLE members ADD note VARCHAR(10) NOT NULL")
        .await?;
    Ok((source, target))
}

pub async fn a_failed_run_keeps_the_tables_it_finished_and_a_rerun_completes_the_sample<
    D: Database,
>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };

    for (name, transaction, accounts_kept) in [
        ("rerun_fail_run", Transaction::Run, 0),
        ("rerun_fail_table", Transaction::Table, 2),
    ] {
        let (_, mut target) = broken_cycle::<D>(&base, name).await?;
        let options = Options {
            transaction,
            ..Options::default()
        };
        run(&base, name, CYCLE_SAMPLERS, options)
            .await
            .expect_err("the target's members need a note");
        assert_eq!(
            target.count("accounts").await?,
            accounts_kept,
            "accounts, which finished before the failure, after a failed {transaction:?} run"
        );
        for table in ["teams", "members"] {
            assert_eq!(
                target.count(table).await?,
                0,
                "{table} is in the cycle that failed, so none of it is committed ({transaction:?})"
            );
        }

        // Fix the target, and run again.
        target
            .execute("ALTER TABLE members DROP COLUMN note")
            .await?;
        let rows = run(&base, name, CYCLE_SAMPLERS, options).await?;
        assert_eq!(rows["accounts"], 2);
        for (table, expected) in [("accounts", 2), ("teams", 2), ("members", 3)] {
            assert_eq!(
                target.count(table).await?,
                expected,
                "{table} after the rerun ({transaction:?})"
            );
        }
        // On Postgres, the failed run skipped the sequences' footer, which the rerun ran at its
        // end.
        target
            .execute("INSERT INTO accounts (name) VALUES ('new')")
            .await?;
        let new: u64 = target
            .scalar("SELECT id FROM accounts WHERE name = 'new'")
            .await?
            .parse()?;
        assert!(
            new > 2,
            "the database numbers a new account past the copied ones ({transaction:?}): {new}"
        );
        finish::<D>(&base, name).await?;
    }
    Ok(())
}

pub async fn a_cycle_commits_all_its_tables_at_once<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "rerun_cycle";
    let (mut source, mut target) = broken_cycle::<D>(&base, name).await?;
    target
        .execute("ALTER TABLE members DROP COLUMN note")
        .await?;
    // A table the cycle's children wait for, whose own rows the target refuses: it fails after
    // the cycle's tables are done, which must have committed them together.
    source
        .execute(
            "CREATE TABLE notes (id BIGINT PRIMARY KEY, member_id BIGINT NOT NULL); \
             INSERT INTO notes VALUES (1, 10)",
        )
        .await?;
    target
        .execute(
            "CREATE TABLE notes (id BIGINT PRIMARY KEY, member_id BIGINT NOT NULL, \
             extra INT NOT NULL)",
        )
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
            target.count(table).await?,
            expected,
            "{table}: the cycle and what it waited for are committed, notes is not"
        );
    }
    finish::<D>(&base, name).await
}

pub async fn a_failed_run_keeps_its_finished_tables_without_being_told_to<D: Database>()
-> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "rerun_default";
    let (_, mut target) = broken_cycle::<D>(&base, name).await?;
    run(&base, name, CYCLE_SAMPLERS, Options::default())
        .await
        .expect_err("the target's members need a note");
    assert_eq!(
        target.count("accounts").await?,
        2,
        "accounts finished before the failure, and the default commits per table"
    );
    finish::<D>(&base, name).await
}

/// Samples `SAMPLERS` of `tapas_{name}_source` into a SQL file, and returns what the file holds.
async fn sql_file(base: &str, name: &str, on_conflict: Conflict) -> Result<String> {
    let path = env::temp_dir().join(format!("tapas-{name}-{}.sql", process::id()));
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
    let sql = fs::read_to_string(&path)?;
    fs::remove_file(&path)?;
    Ok(sql)
}

pub async fn a_sql_file_with_skip_or_update_loads_onto_rows_that_exist<D: Database>() -> Result<()>
{
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "rerun_file";
    let (_, mut target) = databases::<D>(&base, name, (SCHEMA, SEED), SCHEMA).await?;
    let name_of_user_2 = "SELECT name FROM users WHERE id = 2";

    // Plain INSERTs, as before: a second load clashes on the first row.
    let plain = sql_file(&base, name, Conflict::Fail).await?;
    assert!(!plain.contains(D::ON_CONFLICT), "{plain}");
    target.execute(&plain).await?;
    let error = target
        .execute(&plain)
        .await
        .expect_err("the rows are there already");
    assert!(format!("{error:#}").contains(D::DUPLICATE_KEY), "{error:#}");

    target
        .execute("UPDATE users SET name = 'changed' WHERE id = 2")
        .await?;
    let skip = sql_file(&base, name, Conflict::Skip).await?;
    let skip_clause = D::conflict_clause(Conflict::Skip, &["id", "name"]);
    assert!(skip.contains(skip_clause.trim_end_matches(';')), "{skip}");
    target.execute(&skip).await?;
    assert_eq!(
        target.scalar(name_of_user_2).await?,
        "changed",
        "skip keeps the target's row"
    );

    let update = sql_file(&base, name, Conflict::Update).await?;
    target.execute(&update).await?;
    assert_eq!(
        target.scalar(name_of_user_2).await?,
        "bo",
        "update overwrites it"
    );
    assert_eq!(target.count("users").await?, 3);
    assert_eq!(target.count("orders").await?, 3);
    finish::<D>(&base, name).await
}
