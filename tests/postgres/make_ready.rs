//! `--truncate`, `--create` and `--force-create` on Postgres. The scenarios both databases share
//! are in `tests/scenarios/make_ready.rs`.

use anyhow::Result;
use tapas::Options;
use tapas::output::{Create, Transaction};

use super::scenarios::Database;
use super::scenarios::finish;
use super::scenarios::make_ready::{self, file, log_of_a_run, run};
use super::support::Postgres;

#[tokio::test(flavor = "multi_thread")]
async fn truncate_empties_the_tables_first_even_with_foreign_keys() -> Result<()> {
    make_ready::truncate_empties_the_tables_first_even_with_foreign_keys::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn without_truncate_the_targets_rows_stay() -> Result<()> {
    make_ready::without_truncate_the_targets_rows_stay::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn create_makes_the_missing_tables_and_keeps_the_existing_ones() -> Result<()> {
    make_ready::create_makes_the_missing_tables_and_keeps_the_existing_ones::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn force_create_replaces_the_tables_and_leaves_the_others_alone() -> Result<()> {
    make_ready::force_create_replaces_the_tables_and_leaves_the_others_alone::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn create_and_truncate_together_make_what_is_missing_and_empty_the_rest() -> Result<()> {
    make_ready::create_and_truncate_together_make_what_is_missing_and_empty_the_rest::<Postgres>()
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_in_one_transaction_leaves_the_new_tables_empty() -> Result<()> {
    make_ready::a_failed_run_in_one_transaction_leaves_the_new_tables_empty::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_with_truncate_loads_into_empty_tables_and_into_ones_with_stale_rows() -> Result<()>
{
    make_ready::a_file_with_truncate_loads_into_empty_tables_and_into_ones_with_stale_rows::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_with_create_makes_the_missing_tables_and_keeps_the_existing_ones() -> Result<()> {
    make_ready::a_file_with_create_makes_the_missing_tables_and_keeps_the_existing_ones::<Postgres>(
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_with_force_create_replaces_the_tables_and_leaves_the_others_alone() -> Result<()> {
    make_ready::a_file_with_force_create_replaces_the_tables_and_leaves_the_others_alone::<Postgres>().await
}

/// Tables whose ids the database numbers itself, as only Postgres's catalogs describe them.
const IDENTITIES: &str = "
CREATE TABLE users (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  name varchar(100) NOT NULL DEFAULT 'nobody'
);
CREATE TABLE orders (
  id serial PRIMARY KEY,
  user_id bigint NOT NULL REFERENCES users (id),
  total numeric(10, 2)
);
";

const SEED: &str = "
INSERT INTO users (id, name) OVERRIDING SYSTEM VALUE VALUES (1, 'ana'), (2, 'bo');
INSERT INTO orders (id, user_id, total) VALUES (10, 1, 5.5), (20, 2, 6.5);
";

/// A source with `IDENTITIES` and `SEED`, and a target with `target_schema`, called
/// `tapas_{name}_source` and `_target`. Returns a connection to the target.
async fn databases(base: &str, name: &str, target_schema: &str) -> Result<Postgres> {
    Postgres::create(base, &format!("tapas_{name}_source"), IDENTITIES)
        .await?
        .execute(SEED)
        .await?;
    Postgres::create(base, &format!("tapas_{name}_target"), target_schema).await
}

#[tokio::test(flavor = "multi_thread")]
async fn create_builds_the_missing_tables_with_identities_and_a_key() -> Result<()> {
    let Some(base) = Postgres::url() else {
        return Ok(());
    };
    let name = "pg_prep_create";
    let mut target = databases(&base, name, "").await?;

    let options = Options {
        create: Create::Missing,
        ..Options::default()
    };
    run(&base, name, options).await?;
    // A second run finds the tables and carries on.
    run(&base, name, options).await?;

    assert_eq!(target.count("users").await?, 2);
    assert_eq!(target.count("orders").await?, 2);
    let columns = target
        .rows(
            "SELECT column_name, data_type, is_nullable, is_identity \
             FROM information_schema.columns WHERE table_name = 'users' ORDER BY ordinal_position",
        )
        .await?;
    let shown: Vec<Vec<&str>> = columns
        .iter()
        .map(|row| {
            row.iter()
                .map(|value| value.as_deref().unwrap_or(""))
                .collect()
        })
        .collect();
    assert_eq!(
        shown,
        [
            vec!["id", "bigint", "NO", "YES"],
            vec!["name", "character varying", "NO", "NO"]
        ]
    );
    let key = target
        .scalar(
            "SELECT count(*) FROM pg_constraint \
             WHERE conrelid = 'orders'::regclass AND contype = 'p'",
        )
        .await?;
    assert_eq!(key, "1", "orders has its primary key");
    // The sequences moved past the copied rows, so the database can number a new one itself.
    target
        .execute("INSERT INTO orders (user_id, total) VALUES (1, 1)")
        .await?;
    assert_eq!(target.count("orders").await?, 3);
    finish::<Postgres>(&base, name).await
}

/// MySQL commits a DROP TABLE as it runs, so only Postgres can put the old tables back.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_in_one_transaction_puts_the_old_tables_back() -> Result<()> {
    let Some(base) = Postgres::url() else {
        return Ok(());
    };
    let name = "pg_prep_undo";
    let mut target = databases(&base, name, IDENTITIES).await?;
    target
        .execute("INSERT INTO users (name) VALUES ('keep me')")
        .await?;

    // Postgres runs DDL in the transaction, so the failed run undoes the drop too.
    let options = Options {
        create: Create::Replace,
        transaction: Transaction::Run,
        max_rows: Some(3),
        ..Options::default()
    };
    run(&base, name, options)
        .await
        .expect_err("the cap stops the run");

    assert_eq!(target.scalar("SELECT name FROM users").await?, "keep me");
    finish::<Postgres>(&base, name).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_says_what_it_does_to_the_tables_before_the_first_row() -> Result<()> {
    make_ready::a_run_says_what_it_does_to_the_tables_before_the_first_row::<Postgres>().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_waits_for_the_target_to_prepare_its_tables_before_it_extracts() -> Result<()> {
    make_ready::a_run_waits_for_the_target_to_prepare_its_tables_before_it_extracts::<Postgres>()
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn reading_the_definitions_says_how_many_were_read() -> Result<()> {
    make_ready::reading_the_definitions_says_how_many_were_read::<Postgres>().await
}

/// The function of the trigger in `COMPLETE`, which tapas doesn't create. It would change every
/// name it saw inserted.
const SHOUT: &str = "
CREATE FUNCTION shout() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN NEW.name := upper(NEW.name); RETURN NEW; END $$;
";

/// A table the plan lacks, which `orders` references.
const REGIONS: &str = "CREATE TABLE regions (id bigint PRIMARY KEY);";

/// Tables with what the catalogs hold besides the columns and the primary key: indexes, among
/// them a unique, a partial and an expression one, unique and check constraints, a trigger, and
/// foreign keys: to itself, in a cycle, and to a table the plan lacks. They need `SHOUT` and
/// `REGIONS`.
const COMPLETE: &str = "
CREATE TABLE users (
  id bigint PRIMARY KEY,
  name varchar(100) NOT NULL,
  email text,
  manager_id bigint CONSTRAINT users_manager_fk REFERENCES users (id),
  best_order_id bigint,
  CONSTRAINT users_email_key UNIQUE (email),
  CONSTRAINT users_name_check CHECK (name <> '')
);
CREATE TABLE orders (
  id bigint PRIMARY KEY,
  user_id bigint NOT NULL CONSTRAINT orders_user_fk REFERENCES users (id) ON DELETE CASCADE,
  total int NOT NULL DEFAULT 0,
  region_id bigint CONSTRAINT orders_region_fk REFERENCES regions (id)
);
ALTER TABLE users
  ADD CONSTRAINT users_best_order_fk FOREIGN KEY (best_order_id) REFERENCES orders (id);
CREATE INDEX orders_user_idx ON orders (user_id);
CREATE UNIQUE INDEX orders_big_idx ON orders (user_id, total) WHERE total > 100;
CREATE INDEX users_lower_name_idx ON users (lower(name));
CREATE TRIGGER users_shout BEFORE INSERT ON users FOR EACH ROW EXECUTE FUNCTION shout();
";

/// Rows that reference each other both ways, and names the trigger would change.
const COMPLETE_SEED: &str = "
SET session_replication_role = replica;
INSERT INTO users VALUES (1, 'ana', 'ana@example.com', NULL, 10), (2, 'bo', NULL, 1, NULL);
INSERT INTO orders VALUES (10, 1, 5, NULL), (20, 2, 6, NULL);
";

/// A `users` table with the columns and the primary key only, and a row the sample lacks.
const BARE_USERS: &str = "
CREATE TABLE users (
  id bigint PRIMARY KEY, name varchar(100) NOT NULL, email text, manager_id bigint,
  best_order_id bigint
);
INSERT INTO users VALUES (99, 'old');
";

/// What `BARE_USERS` has besides its columns.
const BARE_USERS_HAS: [&str; 2] = [
    "CREATE UNIQUE INDEX users_pkey ON public.users USING btree (id)",
    "users_pkey PRIMARY KEY (id)",
];

/// A source with `COMPLETE` and its rows, and a target with `target_schema`, called
/// `tapas_{name}_source` and `_target`. Returns a connection to each.
async fn complete(base: &str, name: &str, target_schema: &str) -> Result<(Postgres, Postgres)> {
    let schema = format!("{SHOUT}{REGIONS}{COMPLETE}");
    let mut source = Postgres::create(base, &format!("tapas_{name}_source"), &schema).await?;
    source.execute(COMPLETE_SEED).await?;
    let target = Postgres::create(base, &format!("tapas_{name}_target"), target_schema).await?;
    Ok((source, target))
}

/// What `table` has besides its columns, as the catalogs define it: its indexes, constraints
/// and triggers, in order.
async fn described(database: &mut Postgres, table: &str) -> Result<Vec<String>> {
    let rows = database
        .rows(&format!(
            "SELECT pg_get_indexdef(indexrelid) FROM pg_index \
             WHERE indrelid = '{table}'::regclass \
             UNION ALL SELECT conname || ' ' || pg_get_constraintdef(oid) FROM pg_constraint \
             WHERE conrelid = '{table}'::regclass AND contype <> 'n' \
             UNION ALL SELECT pg_get_triggerdef(oid) FROM pg_trigger \
             WHERE tgrelid = '{table}'::regclass AND NOT tgisinternal ORDER BY 1"
        ))
        .await?;
    Ok(rows.into_iter().flatten().flatten().collect())
}

/// The names of the users, which the trigger would have changed had it fired.
async fn names(database: &mut Postgres) -> Result<String> {
    database
        .scalar("SELECT string_agg(name, ',' ORDER BY id) FROM users")
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_created_table_has_everything_the_source_has_and_no_trigger_fires_on_the_sample()
-> Result<()> {
    let Some(base) = Postgres::url() else {
        return Ok(());
    };
    let name = "pg_prep_complete";
    let ways = [
        (Create::Replace, false),
        (Create::Missing, false),
        (Create::Missing, true),
    ];
    for transaction in [Transaction::Run, Transaction::Table] {
        for (create, truncate) in ways {
            let (mut source, mut target) =
                complete(&base, name, &format!("{SHOUT}{REGIONS}")).await?;
            let said = format!("with {create:?}, {transaction:?} and truncate {truncate}");

            let options = Options {
                create,
                truncate,
                transaction,
                ..Options::default()
            };
            run(&base, name, options).await?;

            for table in ["users", "orders"] {
                assert_eq!(
                    described(&mut target, table).await?,
                    described(&mut source, table).await?,
                    "{table} {said}"
                );
            }
            assert_eq!(
                names(&mut target).await?,
                "ana,bo",
                "the trigger exists and didn't fire on the sample's rows, {said}"
            );
            assert_eq!(target.count("orders").await?, 2, "{said}");
            // Once the sample is in, the trigger fires as it does on the source.
            target
                .execute("INSERT INTO users (id, name) VALUES (3, 'cy')")
                .await?;
            assert_eq!(names(&mut target).await?, "ana,bo,CY", "{said}");
        }
    }
    finish::<Postgres>(&base, name).await
}

#[tokio::test(flavor = "multi_thread")]
async fn create_adds_nothing_to_a_table_that_exists() -> Result<()> {
    let Some(base) = Postgres::url() else {
        return Ok(());
    };
    let name = "pg_prep_kept";
    for transaction in [Transaction::Run, Transaction::Table] {
        for truncate in [false, true] {
            let schema = format!("{SHOUT}{REGIONS}{BARE_USERS}");
            let (mut source, mut target) = complete(&base, name, &schema).await?;
            let said = format!("with {transaction:?} and truncate {truncate}");

            let options = Options {
                create: Create::Missing,
                truncate,
                transaction,
                ..Options::default()
            };
            run(&base, name, options).await?;
            // A second run finds both tables, and adds nothing twice.
            run(&base, name, options).await?;

            assert_eq!(
                described(&mut target, "users").await?,
                BARE_USERS_HAS,
                "users is as it was, {said}"
            );
            assert_eq!(
                described(&mut target, "orders").await?,
                described(&mut source, "orders").await?,
                "orders is new, and has it all, {said}"
            );
            let users = if truncate { 2 } else { 3 };
            assert_eq!(target.count("users").await?, users, "{said}");
            assert_eq!(target.count("orders").await?, 2, "{said}");
        }
    }
    finish::<Postgres>(&base, name).await
}

/// `lines` without the one that starts with `start`.
fn without(mut lines: Vec<String>, start: &str) -> Vec<String> {
    lines.retain(|line| !line.starts_with(start));
    lines
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_target_cannot_take_is_skipped_and_the_log_says_so() -> Result<()> {
    let Some(base) = Postgres::url() else {
        return Ok(());
    };
    let name = "pg_prep_skipped";
    for flag in ["--force-create", "--create"] {
        // A target without the trigger's function, and without the table the plan lacks: with
        // the source's foreign keys off, nothing pulls `regions` in.
        let (mut source, mut target) = complete(&base, name, "").await?;

        let log = log_of_a_run(&base, name, &[flag, "--disable-foreign-keys"])?;

        assert!(
            log.contains(
                "the target warns: tapas skipped the trigger users_shout of the table users: \
                 function shout() does not exist"
            ),
            "{flag}: {log}"
        );
        assert!(
            log.contains(
                "the target warns: tapas skipped the foreign key orders_region_fk of the table \
                 orders: relation \"regions\" does not exist"
            ),
            "{flag}: {log}"
        );
        assert_eq!(
            described(&mut target, "users").await?,
            without(described(&mut source, "users").await?, "CREATE TRIGGER"),
            "{flag}: users has the rest"
        );
        assert_eq!(
            described(&mut target, "orders").await?,
            without(described(&mut source, "orders").await?, "orders_region_fk"),
            "{flag}: orders has the rest"
        );
        assert_eq!(target.count("orders").await?, 2, "{flag}");
    }
    finish::<Postgres>(&base, name).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_makes_the_tables_a_target_would() -> Result<()> {
    let Some(base) = Postgres::url() else {
        return Ok(());
    };
    let name = "pg_prep_file_complete";
    let with_the_rest = format!("{SHOUT}{REGIONS}");

    let (mut source, mut target) = complete(&base, name, &with_the_rest).await?;
    let replace = Options {
        create: Create::Replace,
        ..Options::default()
    };
    let sql = file(&base, name, replace).await?;
    target.execute(&sql).await?;
    // Loading it again drops the tables, foreign keys and all, and makes them again.
    target.execute(&sql).await?;
    for table in ["users", "orders"] {
        assert_eq!(
            described(&mut target, table).await?,
            described(&mut source, table).await?,
            "{table}"
        );
    }
    assert_eq!(names(&mut target).await?, "ana,bo", "no trigger fired");

    let missing = Options {
        create: Create::Missing,
        truncate: true,
        ..Options::default()
    };
    let sql = file(&base, name, missing).await?;
    let mut target = Postgres::create(
        &base,
        &format!("tapas_{name}_target"),
        &format!("{with_the_rest}{BARE_USERS}"),
    )
    .await?;
    target.execute(&sql).await?;
    target.execute(&sql).await?;
    assert_eq!(described(&mut target, "users").await?, BARE_USERS_HAS);
    assert_eq!(
        described(&mut target, "orders").await?,
        described(&mut source, "orders").await?
    );
    assert_eq!(names(&mut target).await?, "ana,bo");

    // A database with neither the function nor the other table still loads the file.
    let mut target = Postgres::create(&base, &format!("tapas_{name}_target"), "").await?;
    target.execute(&sql).await?;
    assert_eq!(
        described(&mut target, "orders").await?,
        without(described(&mut source, "orders").await?, "orders_region_fk")
    );
    finish::<Postgres>(&base, name).await
}
