//! `--create` and `--force-create` bring a MySQL table's triggers over, once its rows are in.
//! Postgres makes them with the table, where they can't fire on the sample, so no scenario shares
//! these.

use anyhow::Result;
use tapas::Options;
use tapas::output::{Create, Transaction};
use tapas::report::{self, Values};

use super::scenarios::{Database, Rows, finish, make_ready};
use super::support::{self, MySql};

/// The source's tables, with rows a trigger would change if it fired on them.
const SOURCE: &str = "
CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(100) NOT NULL);
CREATE TABLE orders (
  id BIGINT AUTO_INCREMENT PRIMARY KEY, user_id BIGINT NOT NULL, total INT NOT NULL DEFAULT 0
);
INSERT INTO users VALUES (1, ' ana '), (2, 'bo');
INSERT INTO orders VALUES (10, 1, 5), (20, 2, 6);
";

/// The source's triggers, created once its rows are in. The second runs several statements, holds
/// the delimiter a SQL file would pick first, and writes to `audit`, a table the source lacks and
/// the plan never names.
///
/// Each is a statement of its own: MySQL keeps the `;` that ends a trigger sent with others as
/// part of its body, and drops it when the trigger is created again.
const TRIGGERS: [&str; 2] = [
    "CREATE TRIGGER users_trim BEFORE INSERT ON users FOR EACH ROW SET NEW.name = TRIM(NEW.name)",
    "CREATE TRIGGER orders_audit AFTER INSERT ON orders FOR EACH ROW BEGIN
  INSERT INTO audit (note) VALUES (CONCAT('order ', NEW.id, '; $$'));
  UPDATE users SET name = UPPER(name) WHERE id = NEW.user_id;
END",
];

/// The table `orders_audit` writes to, which only the target has.
const AUDIT: &str = "CREATE TABLE audit (id BIGINT AUTO_INCREMENT PRIMARY KEY, note VARCHAR(100));";

/// A source with [`SOURCE`] and [`TRIGGERS`], and a target with `target_schema`, called `tapas_{name}_source` and
/// `_target`. Returns a connection to each.
async fn databases(base: &str, name: &str, target_schema: &str) -> Result<(MySql, MySql)> {
    let mut source = MySql::create(base, &format!("tapas_{name}_source"), SOURCE).await?;
    for trigger in TRIGGERS {
        source.execute(trigger).await?;
    }
    let target = MySql::create(base, &format!("tapas_{name}_target"), target_schema).await?;
    Ok((source, target))
}

/// The triggers of `table` in the connection's database, in the order MySQL fires them: name,
/// when it fires, its body, the `sql_mode` it runs under, and who it runs as.
async fn triggers(database: &mut MySql, table: &str) -> Result<Rows> {
    database
        .rows(&format!(
            "SELECT TRIGGER_NAME, ACTION_TIMING, EVENT_MANIPULATION, ACTION_STATEMENT, SQL_MODE, \
             DEFINER FROM information_schema.TRIGGERS \
             WHERE EVENT_OBJECT_SCHEMA = DATABASE() AND EVENT_OBJECT_TABLE = '{table}' \
             ORDER BY EVENT_MANIPULATION, ACTION_TIMING, ACTION_ORDER"
        ))
        .await
}

/// The names of the triggers of `table`, in the order MySQL fires them.
async fn trigger_names(database: &mut MySql, table: &str) -> Result<Vec<String>> {
    let triggers = triggers(database, table).await?;
    Ok(triggers
        .into_iter()
        .filter_map(|trigger| trigger.into_iter().next().flatten())
        .collect())
}

/// Checks that no trigger fired on the sampled rows of `target`: every name is the source's, and
/// `audit` is empty.
async fn assert_no_trigger_fired(target: &mut MySql) -> Result<()> {
    assert_eq!(
        target
            .rows("SELECT name FROM users WHERE id IN (1, 2) ORDER BY id")
            .await?,
        [[Some(" ana ".to_string())], [Some("bo".to_string())]],
        "no trigger trimmed or upper-cased a sampled name"
    );
    assert_eq!(target.count("orders").await?, 2);
    assert_eq!(
        target.count("audit").await?,
        0,
        "no sampled order was noted"
    );
    Ok(())
}

/// Checks that both triggers fire on rows `target` gets from now on.
async fn assert_triggers_fire_now(target: &mut MySql) -> Result<()> {
    target
        .execute("INSERT INTO users VALUES (3, ' cy ')")
        .await?;
    assert_eq!(
        target.scalar("SELECT name FROM users WHERE id = 3").await?,
        "cy"
    );
    target
        .execute("INSERT INTO orders (user_id, total) VALUES (3, 1)")
        .await?;
    assert_eq!(
        target.scalar("SELECT note FROM audit").await?,
        "order 21; $$"
    );
    assert_eq!(
        target.scalar("SELECT name FROM users WHERE id = 3").await?,
        "CY"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn force_create_gives_the_tables_their_triggers_once_the_rows_are_in() -> Result<()> {
    let Some(base) = MySql::url() else {
        return Ok(());
    };
    for (name, transaction) in [
        ("triggers_force_table", Transaction::Table),
        ("triggers_force_run", Transaction::Run),
    ] {
        // A table of another shape with a trigger of its own, which goes with the table.
        let stale = format!(
            "{AUDIT} CREATE TABLE users (id BIGINT PRIMARY KEY);
             CREATE TRIGGER stale BEFORE INSERT ON users FOR EACH ROW SET NEW.id = NEW.id + 1;"
        );
        let (mut source, mut target) = databases(&base, name, &stale).await?;

        let options = Options {
            create: Create::Replace,
            transaction,
            ..Options::default()
        };
        make_ready::run(&base, name, options).await?;

        assert_no_trigger_fired(&mut target).await?;
        for table in ["users", "orders"] {
            assert_eq!(
                triggers(&mut target, table).await?,
                triggers(&mut source, table).await?,
                "{table} has the source's triggers, word for word"
            );
        }
        assert_triggers_fire_now(&mut target).await?;
        drop(source);
        finish::<MySql>(&base, name).await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn create_gives_only_the_tables_it_makes_their_triggers() -> Result<()> {
    let Some(base) = MySql::url() else {
        return Ok(());
    };
    for (name, truncate, transaction) in [
        ("triggers_create", false, Transaction::Table),
        ("triggers_create_run", false, Transaction::Run),
        ("triggers_create_truncate", true, Transaction::Table),
    ] {
        // `users` exists, without the source's trigger; `orders` doesn't.
        let kept = format!(
            "{AUDIT} CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(100) NOT NULL);
             INSERT INTO users VALUES (99, 'old');"
        );
        let (source, mut target) = databases(&base, name, &kept).await?;
        drop(source);

        let options = Options {
            create: Create::Missing,
            truncate,
            transaction,
            ..Options::default()
        };
        make_ready::run(&base, name, options).await?;

        assert_no_trigger_fired(&mut target).await?;
        let users = if truncate { 2 } else { 3 };
        assert_eq!(target.count("users").await?, users);
        assert!(
            trigger_names(&mut target, "users").await?.is_empty(),
            "users was there, so it stays as it was"
        );
        assert_eq!(
            trigger_names(&mut target, "orders").await?,
            ["orders_audit"]
        );

        // A second run finds both tables, and creates no trigger twice.
        make_ready::run(&base, name, options).await?;
        assert!(trigger_names(&mut target, "users").await?.is_empty());
        assert_eq!(
            trigger_names(&mut target, "orders").await?,
            ["orders_audit"]
        );
        finish::<MySql>(&base, name).await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_with_force_create_loads_its_triggers_with_the_mysql_client() -> Result<()> {
    let Some(base) = MySql::url() else {
        return Ok(());
    };
    let name = "triggers_file_force";
    let (mut source, mut target) = databases(&base, name, AUDIT).await?;
    let options = Options {
        create: Create::Replace,
        ..Options::default()
    };

    let sql = make_ready::file(&base, name, options).await?;
    let rows = sql.find("INSERT INTO `orders`").expect("the file has rows");
    let trigger = sql.find("CREATE TRIGGER").expect("the file has triggers");
    assert!(rows < trigger, "the triggers follow the rows: {sql}");
    assert!(
        sql.contains(
            "DELIMITER $$$\nCREATE TRIGGER `orders_audit` AFTER INSERT ON `orders` FOR EACH ROW \
             BEGIN\n"
        ) && sql.contains("\nEND\n$$$\nDELIMITER ;\n"),
        "a body of several statements has a delimiter it doesn't hold: {sql}"
    );
    assert!(
        sql.contains(
            "\nCREATE TRIGGER `users_trim` BEFORE INSERT ON `users` FOR EACH ROW \
             SET NEW.name = TRIM(NEW.name);\n"
        ),
        "one statement ends as every other does: {sql}"
    );

    // Twice: the second load drops the tables, and their triggers with them.
    for _ in 0..2 {
        if !support::load_with_the_client(&base, &format!("tapas_{name}_target"), &sql)? {
            return Ok(());
        }
        assert_no_trigger_fired(&mut target).await?;
        for table in ["users", "orders"] {
            assert_eq!(
                triggers(&mut target, table).await?,
                triggers(&mut source, table).await?,
                "{table} has the source's triggers, word for word"
            );
        }
    }
    assert_triggers_fire_now(&mut target).await?;
    drop(source);
    finish::<MySql>(&base, name).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_with_create_leaves_the_triggers_out_and_says_so() -> Result<()> {
    let Some(base) = MySql::url() else {
        return Ok(());
    };
    let name = "triggers_file_create";
    let (source, target) = databases(&base, name, AUDIT).await?;
    let options = Options {
        create: Create::Missing,
        ..Options::default()
    };

    let sql = make_ready::file(&base, name, options).await?;

    assert!(!sql.contains("CREATE TRIGGER"), "{sql}");
    assert!(
        sql.contains(
            "\n-- tapas: leaving out 2 triggers of the source: a SQL file written with --create \
             can't tell which tables it makes. --force-create writes them, and so does --create \
             with --target.\n"
        ),
        "{sql}"
    );
    drop((source, target));
    finish::<MySql>(&base, name).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trigger_keeps_its_sql_mode_and_its_order_and_belongs_to_the_user_who_creates_it()
-> Result<()> {
    let Some(base) = MySql::url() else {
        return Ok(());
    };
    let name = "triggers_definer";
    let (mut source, mut target) = databases(&base, name, AUDIT).await?;
    // A definer the server doesn't have, a body only ANSI_QUOTES reads, and a trigger that fires
    // before one created earlier.
    for statement in [
        "CREATE DEFINER = `tapas_ghost`@`nowhere` TRIGGER users_ghost BEFORE UPDATE ON users \
         FOR EACH ROW SET NEW.name = NEW.name",
        "SET sql_mode = 'ANSI_QUOTES'",
        r#"CREATE TRIGGER users_ansi BEFORE INSERT ON "users"
           FOR EACH ROW SET NEW."name" = CONCAT(NEW."name", '"')"#,
        "SET sql_mode = DEFAULT",
        "CREATE TRIGGER users_first BEFORE INSERT ON users \
         FOR EACH ROW PRECEDES users_trim SET NEW.name = CONCAT(' ', NEW.name)",
    ] {
        source.execute(statement).await?;
    }

    let options = Options {
        create: Create::Replace,
        ..Options::default()
    };
    make_ready::run(&base, name, options).await?;

    let made = triggers(&mut target, "users").await?;
    let wanted = triggers(&mut source, "users").await?;
    // Everything but the definer.
    let described = |triggers: &Rows| -> Vec<Vec<Option<String>>> {
        triggers.iter().map(|row| row[..5].to_vec()).collect()
    };
    assert_eq!(described(&made), described(&wanted));
    assert_eq!(
        trigger_names(&mut target, "users").await?,
        ["users_first", "users_trim", "users_ansi", "users_ghost"]
    );
    let user = target
        .scalar("SELECT REPLACE(CURRENT_USER(), '`', '')")
        .await?;
    for trigger in &made {
        assert_eq!(
            trigger[5].as_deref(),
            Some(user.as_str()),
            "the target's user, not the source's definer"
        );
    }
    assert_eq!(
        target.scalar("SELECT @@SESSION.sql_mode").await?,
        source.scalar("SELECT @@SESSION.sql_mode").await?,
    );
    drop(source);
    finish::<MySql>(&base, name).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trigger_the_target_refuses_fails_the_run_and_says_the_rows_stay() -> Result<()> {
    let Some(base) = MySql::url() else {
        return Ok(());
    };
    let name = "triggers_refused";
    // A trigger of the same name on a table the plan lacks: a database has one of each name.
    let taken = format!(
        "{AUDIT} CREATE TRIGGER users_trim BEFORE INSERT ON audit FOR EACH ROW SET NEW.id = NEW.id;"
    );
    let (source, mut target) = databases(&base, name, &taken).await?;
    drop(source);

    let options = Options {
        create: Create::Replace,
        transaction: Transaction::Run,
        ..Options::default()
    };
    let error = make_ready::run(&base, name, options)
        .await
        .expect_err("the target has a trigger of that name");

    let said = report::render(&error, Values::Hidden);
    assert!(
        said.contains("running CREATE TRIGGER `users_trim` BEFORE INSERT ON `users` FOR EACH ROW")
            && said.contains("Trigger already exists"),
        "{said}"
    );
    assert!(
        said.contains(
            "the target kept every row, and the triggers created before this one: creating a \
             trigger commits the rows"
        ),
        "{said}"
    );
    assert_eq!(target.count("users").await?, 2, "as the error says");
    assert_eq!(target.count("orders").await?, 2);
    finish::<MySql>(&base, name).await
}
