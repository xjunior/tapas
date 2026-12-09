//! Runs the same sample onto a target that already has some of it, and commits per table.

use std::{env, fs, process};

use anyhow::Result;
use tapas::output::{Conflict, Transaction};
use tapas::{Config, Options, Output, Plan};

use super::support::{
    assert_copied, assert_references_hold, connect, count, create_databases, drop_databases, rerun,
    scalar, url,
};

// Users 291-300, their managers 191-200 and theirs 91-100, the countries, and every order of them.
const RERUN_SAMPLERS: &str = r#"
samplers:
  - table: countries
    limit: all
  - table: users
    limit: all
    where: id > 290
    deps:
      manager_id: users.id
  - table: orders
    of:
      user_id: users.id
"#;

#[tokio::test(flavor = "multi_thread")]
async fn a_rerun_onto_the_same_target_adds_nothing_and_a_table_without_a_key_repeats() -> Result<()>
{
    let Some(base) = url() else {
        return Ok(());
    };
    let databases = ["tapas_pg_rerun_source", "tapas_pg_rerun_target"];
    let admin = create_databases(&base, databases).await?;
    let (source, target) = (
        connect(&format!("{base}/{}", databases[0])).await?,
        connect(&format!("{base}/{}", databases[1])).await?,
    );
    for client in [&source, &target] {
        client
            .batch_execute("CREATE TABLE audits (note text)")
            .await?;
    }
    source
        .batch_execute("INSERT INTO audits VALUES ('a'), ('b')")
        .await?;
    let samplers = format!("{RERUN_SAMPLERS}  - table: audits\n    limit: all\n");

    for (on_conflict, transaction) in [
        (Conflict::Skip, Transaction::Run),
        (Conflict::Update, Transaction::Run),
        (Conflict::Skip, Transaction::Table),
        (Conflict::Update, Transaction::Table),
    ] {
        let options = Options {
            on_conflict,
            transaction,
            ..Options::default()
        };
        rerun(&base, databases, &samplers, options).await?;
    }
    for (table, expected) in [("countries", "5"), ("users", "30"), ("orders", "90")] {
        assert_eq!(
            count(&target, table).await?,
            expected,
            "{table} after four runs onto the same target"
        );
    }
    assert_eq!(
        count(&target, "audits").await?,
        "8",
        "a table with no primary key can't clash, so each of the four runs adds its two rows"
    );
    assert_copied(&source, &target, "users").await?;
    assert_references_hold(&target).await?;

    drop_databases(&admin, databases).await
}

#[tokio::test(flavor = "multi_thread")]
async fn skip_keeps_the_targets_row_and_update_overwrites_it() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let databases = ["tapas_pg_conflict_source", "tapas_pg_conflict_target"];
    let admin = create_databases(&base, databases).await?;
    let target = connect(&format!("{base}/{}", databases[1])).await?;
    let name_of_user_300 = r#"SELECT "displayName" FROM users WHERE id = 300"#;

    rerun(&base, databases, RERUN_SAMPLERS, Options::default()).await?;
    let original = scalar(&target, name_of_user_300).await?;
    target
        .batch_execute(r#"UPDATE users SET "displayName" = 'changed' WHERE id = 300"#)
        .await?;

    rerun(&base, databases, RERUN_SAMPLERS, Options::default()).await?;
    assert_eq!(
        scalar(&target, name_of_user_300).await?,
        "changed",
        "skip keeps the target's row"
    );

    let update = Options {
        on_conflict: Conflict::Update,
        ..Options::default()
    };
    rerun(&base, databases, RERUN_SAMPLERS, update).await?;
    assert_eq!(
        scalar(&target, name_of_user_300).await?,
        original,
        "update restores the sample's row"
    );
    assert_eq!(count(&target, "users").await?, "30");

    // A conflict doesn't hide another error: this row breaks a constraint of its own.
    target
        .batch_execute("ALTER TABLE orders ADD CONSTRAINT small CHECK (total < 20) NOT VALID")
        .await?;
    let error = rerun(&base, databases, RERUN_SAMPLERS, Options::default())
        .await
        .expect_err("orders totalling 28.5 break the check");
    assert!(format!("{error:#}").contains("small"), "{error:#}");

    drop_databases(&admin, databases).await
}

#[tokio::test(flavor = "multi_thread")]
async fn debug_runs_a_refused_statement_row_by_row_with_its_conflict_clause() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let databases = ["tapas_pg_rerun_debug_source", "tapas_pg_rerun_debug_target"];
    let admin = create_databases(&base, databases).await?;
    connect(&format!("{base}/{}", databases[1]))
        .await?
        .batch_execute("ALTER TABLE orders ADD CONSTRAINT small CHECK (total < 28)")
        .await?;

    for (on_conflict, clause) in [
        (Conflict::Skip, "\nON CONFLICT DO NOTHING;"),
        (
            Conflict::Update,
            "\nON CONFLICT (\"id\") DO UPDATE SET \"user_id\" = EXCLUDED.\"user_id\", \
             \"total\" = EXCLUDED.\"total\", \"placed_at\" = EXCLUDED.\"placed_at\";",
        ),
    ] {
        let options = Options {
            debug: true,
            on_conflict,
            ..Options::default()
        };
        let samplers = "samplers:\n  - table: orders\n    limit: all\n";
        let error = rerun(&base, databases, samplers, options)
            .await
            .expect_err("the target refuses totals of 28 and over");
        let message = format!("{error:#}");
        assert!(
            message.contains("'28.5'") && message.contains(clause),
            "{on_conflict:?} shows the refused row with its clause: {message}"
        );
        assert!(
            !message.contains("),\n("),
            "{on_conflict:?} leaves out the other rows: {message}"
        );
    }

    drop_databases(&admin, databases).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_keeps_the_tables_it_finished_and_a_rerun_completes_the_sample() -> Result<()>
{
    let Some(base) = url() else {
        return Ok(());
    };
    let databases = ["tapas_pg_tables_source", "tapas_pg_tables_target"];
    let admin = create_databases(&base, databases).await?;
    let target = connect(&format!("{base}/{}", databases[1])).await?;
    // Users follow their managers, so they are a cycle of one table. The target refuses the
    // managers found in the last round, 91-100, after the rounds before them were sent.
    target
        .batch_execute("ALTER TABLE users ADD CONSTRAINT no_top CHECK (id NOT BETWEEN 91 AND 100)")
        .await?;

    let run = Options {
        transaction: Transaction::Run,
        ..Options::default()
    };
    rerun(&base, databases, RERUN_SAMPLERS, run)
        .await
        .expect_err("the target refuses users 91-100");
    for table in ["countries", "users", "orders"] {
        assert_eq!(
            count(&target, table).await?,
            "0",
            "{table} after a failed run"
        );
    }

    let per_table = Options {
        transaction: Transaction::Table,
        ..Options::default()
    };
    rerun(&base, databases, RERUN_SAMPLERS, per_table)
        .await
        .expect_err("the target refuses users 91-100");
    assert_eq!(
        count(&target, "countries").await?,
        "5",
        "countries finished before the failure"
    );
    for table in ["users", "orders"] {
        assert_eq!(
            count(&target, table).await?,
            "0",
            "{table} didn't finish, and the users' cycle commits as a whole"
        );
    }

    target
        .batch_execute("ALTER TABLE users DROP CONSTRAINT no_top")
        .await?;
    rerun(&base, databases, RERUN_SAMPLERS, per_table).await?;
    for (table, expected) in [("countries", "5"), ("users", "30"), ("orders", "90")] {
        assert_eq!(
            count(&target, table).await?,
            expected,
            "{table} after the rerun"
        );
    }

    // The failed run in `Transaction::Table` mode skipped the sequences' footer, which the rerun
    // ran at its end.
    let next: i64 = scalar(&target, "SELECT nextval('orders_id_seq')")
        .await?
        .parse()?;
    assert!(
        next > 900,
        "orders' sequence moved past the copied rows: {next}"
    );

    drop_databases(&admin, databases).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sql_file_with_skip_or_update_loads_onto_rows_that_exist() -> Result<()> {
    let Some(base) = url() else {
        return Ok(());
    };
    let databases = ["tapas_pg_file_rerun_source", "tapas_pg_file_rerun_target"];
    let admin = create_databases(&base, databases).await?;
    let target = connect(&format!("{base}/{}", databases[1])).await?;
    let file = |on_conflict: Conflict| {
        let base = base.clone();
        async move {
            let path = env::temp_dir().join(format!("tapas-pg-rerun-{}.sql", process::id()));
            let config: Config = RERUN_SAMPLERS.parse()?;
            tapas::command::run(
                Plan::try_new(config, None)?,
                &format!("{base}/{}", databases[0]),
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
            anyhow::Ok(sql)
        }
    };
    let code_of_country_1 = "SELECT code FROM countries WHERE id = 1";

    // Plain INSERTs, as before: a second load clashes on the first row.
    let plain = file(Conflict::Fail).await?;
    assert!(!plain.contains("ON CONFLICT"), "{plain}");
    target.batch_execute(&plain).await?;
    let error = target
        .batch_execute(&plain)
        .await
        .expect_err("the rows are there already");
    assert!(format!("{error:?}").contains("duplicate key"), "{error:?}");

    target
        .batch_execute("UPDATE countries SET code = 'XX' WHERE id = 1")
        .await?;
    let skip = file(Conflict::Skip).await?;
    assert!(skip.contains("ON CONFLICT DO NOTHING"), "{skip}");
    target.batch_execute(&skip).await?;
    assert_eq!(
        scalar(&target, code_of_country_1).await?,
        "XX",
        "skip keeps the target's row"
    );

    let update = file(Conflict::Update).await?;
    target.batch_execute(&update).await?;
    assert_eq!(
        scalar(&target, code_of_country_1).await?,
        "C1",
        "update overwrites it"
    );
    assert_eq!(count(&target, "countries").await?, "5");

    drop_databases(&admin, databases).await?;
    Ok(())
}
