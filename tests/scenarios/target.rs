//! Writes a sample straight into a target database.

use std::net::{Ipv6Addr, SocketAddr, TcpStream};
use std::process::{Command, Stdio};
use std::time::Duration;
use std::{env, fs, process};

use anyhow::{Context, Result};
use tapas::output::Conflict;
use tapas::report::{Values, render};
use tapas::{Config, Options, Output, Plan};

use super::{Database, finish, tapas_command, wait_for};

/// Users the database numbers itself, and orders that point at them.
fn schema<D: Database>() -> String {
    format!(
        "
CREATE TABLE users (id {} PRIMARY KEY, name VARCHAR(100), token VARCHAR(20));
CREATE TABLE orders (
  id BIGINT PRIMARY KEY,
  user_id BIGINT NOT NULL,
  FOREIGN KEY (user_id) REFERENCES users (id)
);
",
        D::AUTO_ID
    )
}

const SEED: &str = "
INSERT INTO users VALUES (1, 'ana', 'a1'), (2, 'bo', 'b2'), (3, 'cy', 'c3');
INSERT INTO orders VALUES (10, 1), (20, 2), (30, 3), (31, 3);
";

// Orders come first and bring their users, so the target sees orders before users.
const SAMPLERS: &str = "
samplers:
  - table: orders
    limit: all
    where: user_id >= 2
    deps:
      user_id: users.id
";

/// A table of users, the one table most of these scenarios sample.
const USERS: &str = "CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(100));";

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

/// The server and database of `url`, with no user or password, as tapas names it in an error.
fn shown<D: Database>(base: &str, database: &str) -> String {
    let server = base.rsplit('@').next().expect("the URL has a host");
    format!("{}://{server}/{database}", D::SCHEME)
}

pub async fn writes_straight_into_a_target_database<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "target";
    let schema = schema::<D>();
    let (_, mut target) = databases::<D>(&base, name, (&schema, SEED), &schema).await?;
    let config: Config = format!(
        "{SAMPLERS}
sanitize:
  tables:
    users:
      name: {{ template: \"user_{{id}}\" }}
      token: null
"
    )
    .parse()?;
    let plan = Plan::try_new(config, None)?;
    let source = format!("{base}/tapas_{name}_source");

    let error = tapas::command::run(
        plan.clone(),
        &source,
        2,
        &Output::Database(source.clone()),
        Options::default(),
    )
    .await
    .expect_err("tapas refuses to write into its source");
    assert!(error.to_string().contains("source"), "{error}");

    let rows = tapas::command::run(
        plan,
        &source,
        2,
        &Output::Database(format!("{base}/tapas_{name}_target")),
        Options::default(),
    )
    .await?;
    assert_eq!(rows["orders"], 3);
    assert_eq!(rows["users"], 2);

    for (table, expected) in [("orders", 3), ("users", 2)] {
        assert_eq!(target.count(table).await?, expected, "{table}");
    }
    let dangling = target
        .scalar(
            "SELECT COUNT(*) FROM orders o \
             WHERE NOT EXISTS (SELECT 1 FROM users u WHERE u.id = o.user_id)",
        )
        .await?;
    assert_eq!(dangling, "0", "every order's user came along");
    let unsanitized = target
        .scalar("SELECT COUNT(*) FROM users WHERE name <> CONCAT('user_', id) OR token IS NOT NULL")
        .await?;
    assert_eq!(unsanitized, "0", "every user's name and token is replaced");
    target
        .execute("INSERT INTO users (name) VALUES ('new')")
        .await?;
    let new: u64 = target
        .scalar("SELECT id FROM users WHERE name = 'new'")
        .await?
        .parse()?;
    assert!(
        new > 3,
        "the target numbers a new user past the copied ones: {new}"
    );

    finish::<D>(&base, name).await
}

/// What tapas says when the target is the database it reads.
const TARGET_IS_SOURCE: &str =
    "the target is the source database; tapas won't write into what it reads";

/// The pairs of URLs that reach the database `name` on the test server at `base` through two
/// spellings of its host, when it is on this machine: its address and its name, in either letter
/// case, with a trailing dot, and over IPv6 where the server listens on it. A server elsewhere has
/// none, which fails under CI.
fn loopback_spellings<D: Database>(base: &str, name: &str) -> Result<Vec<(String, String)>> {
    let server = base.rsplit('@').next().expect("the URL has a host");
    let credentials = base.strip_suffix(server).expect("the URL ends in its host");
    let local = server
        .rsplit_once(':')
        .filter(|(host, _)| ["127.0.0.1", "localhost"].contains(host));
    let Some((_, port)) = local else {
        // Skipping these under CI would leave the check of two connected servers untested.
        assert!(
            env::var_os("CI").is_none(),
            "the test server must be at 127.0.0.1 or localhost, with its port, in CI: {server}"
        );
        eprintln!("the test server isn't on this machine, skipping its other spellings");
        return Ok(Vec::new());
    };
    let at = |host: &str| format!("{credentials}{host}:{port}/{name}");
    let mut pairs = vec![
        (at("127.0.0.1"), at("localhost")),
        (at("localhost"), at("127.0.0.1")),
        (at("127.0.0.1"), at("LOCALHOST")),
        (at("localhost"), at("LOCALHOST")),
        // Refused before anything connects, so the dotted name needn't resolve.
        (at("localhost"), at("localhost.")),
        (at("LOCALHOST."), at("localhost")),
    ];
    let ipv6 = SocketAddr::from((Ipv6Addr::LOCALHOST, port.parse::<u16>()?));
    if D::IPV6_HOSTS && TcpStream::connect_timeout(&ipv6, Duration::from_secs(2)).is_ok() {
        pairs.push((at("127.0.0.1"), at("[::1]")));
        pairs.push((at("[::1]"), at("localhost")));
    }
    pairs.extend(D::reordered_hosts(
        &format!("{credentials}127.0.0.1:{port}"),
        &format!("localhost:{port}"),
        name,
    ));
    Ok(pairs)
}

pub async fn refuses_to_write_into_the_source_however_its_url_is_spelled<D: Database>() -> Result<()>
{
    let Some(base) = D::url() else {
        return Ok(());
    };
    let (database, other) = ("tapas_same_source", "tapas_same_other");
    // A table with no key takes its own rows again, so a run that wrote into it would show.
    let events = "CREATE TABLE events (name VARCHAR(100));";
    let mut source = D::create(
        &base,
        database,
        &format!("{events} INSERT INTO events VALUES ('a'), ('b'), ('c');"),
    )
    .await?;
    let config = env::temp_dir().join(format!("tapas-same-source-{}.yml", process::id()));
    let samplers = "samplers:\n  - table: events\n    limit: all\n";
    fs::write(&config, samplers)?;
    let url = format!("{base}/{database}");
    let server = base.rsplit('@').next().expect("the URL has a host");
    let mut spellings = vec![
        url.clone(),
        format!("{}://someone:else@{server}/{database}", D::SCHEME),
        format!("{base}/{}", database.replace('_', "%5F")),
    ];
    spellings.extend(D::other_spellings(&base, database));
    let mut pairs: Vec<(String, String)> = spellings
        .into_iter()
        .map(|target| (url.clone(), target))
        .collect();
    let loopback = loopback_spellings::<D>(&base, database)?;
    pairs.extend(loopback.iter().cloned());

    // What empties or drops the target's tables comes before any row, and is refused with them.
    let prepared: [&[&str]; 3] = [&[], &["--truncate"], &["--force-create"]];
    for (source_url, target) in &pairs {
        for flags in prepared {
            let output = tapas_command()
                .arg(&config)
                .args(["--source", source_url, "--target", target])
                .args(flags)
                .output()?;
            assert_eq!(
                (
                    String::from_utf8_lossy(&output.stderr).as_ref(),
                    output.status.code(),
                    source.count("events").await?,
                ),
                (format!("Error: {TARGET_IS_SOURCE}\n").as_str(), Some(1), 3),
                "what tapas said, its exit code and the source's rows, with --source \
                 {source_url} --target {target} {flags:?}"
            );
        }
    }

    // Whatever calls the library is refused too, and another database of the same server, which
    // only its other spelling could be mistaken for the source, takes the sample.
    if let Some((source_url, target)) = loopback.first() {
        let plan = || -> Result<Plan> { Plan::try_new(samplers.parse::<Config>()?, None) };
        let options = || Options {
            truncate: true,
            ..Options::default()
        };
        let refused = tapas::command::run(
            plan()?,
            source_url,
            1,
            &Output::Database(target.clone()),
            options(),
        )
        .await
        .expect_err("the target is the source, spelled another way");
        assert_eq!(refused.to_string(), TARGET_IS_SOURCE);
        assert_eq!(source.count("events").await?, 3);

        let mut copy = D::create(&base, other, events).await?;
        let elsewhere = Output::Database(target.replace(database, other));
        let rows_written =
            tapas::command::run(plan()?, source_url, 1, &elsewhere, options()).await?;
        assert_eq!(rows_written["events"], 3, "{source_url} into {elsewhere}");
        assert_eq!(
            (source.count("events").await?, copy.count("events").await?),
            (3, 3)
        );
        drop(copy);
        D::drop_database(&base, other).await?;
    }

    fs::remove_file(&config)?;
    drop(source);
    D::drop_database(&base, database).await
}

pub async fn a_source_that_wont_say_what_it_is_is_told_from_the_target_by_its_url<D: Database>()
-> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let (source, mut target) = databases::<D>(
        &base,
        "unnamed",
        (USERS, "INSERT INTO users VALUES (1, 'ana');"),
        USERS,
    )
    .await?;
    let user = "tapas_unnamed";
    let reader =
        D::create_user_the_server_wont_name_itself_to(&base, "tapas_unnamed_source", user).await?;
    if let Some(reader) = &reader {
        let config = env::temp_dir().join(format!("tapas-unnamed-{}.yml", process::id()));
        fs::write(&config, "samplers:\n  - table: users\n    limit: all\n")?;
        let output = tapas_command()
            .arg(&config)
            .args(["--source", reader])
            .args(["--target", &format!("{base}/tapas_unnamed_target")])
            .output()?;
        fs::remove_file(&config)?;
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{said}");
        assert_eq!(target.count("users").await?, 1, "{said}");
        // One line of the run's log, which shows no URL.
        let notes: Vec<&str> = said
            .lines()
            .filter_map(|line| line.split_once("] couldn't ask "))
            .map(|(_, note)| note)
            .collect();
        assert_eq!(
            notes,
            ["the source which database it is, so only the URLs told the target from the source"],
            "{said}"
        );
    }

    drop((source, target));
    D::drop_database(&base, "tapas_unnamed_source").await?;
    D::drop_database(&base, "tapas_unnamed_target").await?;
    if reader.is_some() {
        D::drop_user(&base, user).await?;
    }
    Ok(())
}

pub async fn an_explicit_output_writes_the_file_whatever_target_the_environment_holds<
    D: Database,
>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let database = "tapas_env_target_source";
    D::create(&base, database, &schema::<D>())
        .await?
        .execute(SEED)
        .await?;
    let config = env::temp_dir().join(format!("tapas-env-target-{}.yml", process::id()));
    let sample = env::temp_dir().join(format!("tapas-env-target-{}.sql", process::id()));
    fs::write(&config, SAMPLERS)?;

    let output = tapas_command()
        .arg(&config)
        .args(["--source", &format!("{base}/{database}")])
        .arg("-o")
        .arg(&sample)
        .env("TAPAS_TARGET_URL", format!("{base}/{database}"))
        .output()?;
    fs::remove_file(&config)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let sql = fs::read_to_string(&sample)?;
    fs::remove_file(&sample)?;
    let q = D::QUOTE;
    assert!(sql.contains(&format!("INSERT INTO {q}orders{q}")), "{sql}");
    assert!(
        !sql.contains(D::ON_CONFLICT),
        "a file gets plain INSERTs, as if no target were set: {sql}"
    );

    D::drop_database(&base, database).await
}

pub async fn says_why_the_target_refused_a_statement<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "refused";
    // The target's users table lacks a column the source has, as after a migration the target
    // hasn't run. More statements than the output's channel holds make extraction still be
    // sending when the target refuses the first one.
    databases::<D>(
        &base,
        name,
        (
            USERS,
            &format!("INSERT INTO users SELECT i, 'ana' FROM {}", D::series(1000)),
        ),
        "CREATE TABLE users (id BIGINT PRIMARY KEY);",
    )
    .await?;

    let config: Config = "samplers:\n  - table: users\n    limit: all\n".parse()?;
    let plan = Plan::try_new(config, None)?;
    let source = format!("{base}/tapas_{name}_source");
    let target = Output::Database(format!("{base}/tapas_{name}_target"));
    let options = Options {
        batch_rows: 1,
        ..Options::default()
    };
    let q = D::QUOTE;

    let error = tapas::command::run(plan.clone(), &source, 2, &target, options)
        .await
        .expect_err("the target has no name column");
    let message = format!("{error:#}");
    assert!(
        message.contains(&format!(
            "INSERT INTO {q}users{q} ({q}id{q}, {q}name{q}) {} …",
            D::VALUES
        )),
        "names the statement: {message}"
    );
    assert!(
        message.contains(&D::unknown_target_column("users", "name")),
        "gives the target's reason: {message}"
    );
    assert!(
        !message.contains("'ana'") && !message.contains(&format!("{}\n(", D::VALUES)),
        "keeps the values out without debug: {message}"
    );

    let debug = Options {
        debug: true,
        ..options
    };
    let error = tapas::command::run(plan, &source, 2, &target, debug)
        .await
        .expect_err("the target has no name column");
    let message = format!("{error:#}");
    assert!(
        message.contains(&format!("{}\n(", D::VALUES))
            && message.contains(&format!(
                ", 'ana'){}",
                D::conflict_clause(Conflict::Skip, &["id", "name"])
            )),
        "shows the refused statement's values with debug: {message}"
    );

    finish::<D>(&base, name).await
}

pub async fn debug_shows_the_row_the_target_refused<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    // One name is too long for the target, by its type and then by a check, and all four rows
    // go in one statement.
    for (name, target_schema, reason) in [
        (
            "row",
            "CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(5));",
            D::too_long("name", 5),
        ),
        (
            "row_check",
            "CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(100), \
             CONSTRAINT small CHECK (LENGTH(name) < 6));",
            D::check_violated("small"),
        ),
    ] {
        databases::<D>(
            &base,
            name,
            (
                USERS,
                "INSERT INTO users VALUES (1, 'ana'), (2, 'bo'), (3, 'Maximiliana'), (4, 'di');",
            ),
            target_schema,
        )
        .await?;

        let config: Config = "samplers:\n  - table: users\n    limit: all\n".parse()?;
        let error = tapas::command::run(
            Plan::try_new(config, None)?,
            &format!("{base}/tapas_{name}_source"),
            2,
            &Output::Database(format!("{base}/tapas_{name}_target")),
            Options {
                debug: true,
                ..Options::default()
            },
        )
        .await
        .expect_err("the target's names are too short");
        let message = format!("{error:#}");
        let q = D::QUOTE;
        assert!(
            message.contains(&format!(
                "running INSERT INTO {q}users{q} ({q}id{q}, {q}name{q}) {}\n({}, 'Maximiliana'){}",
                D::VALUES,
                D::literal(3),
                D::conflict_clause(Conflict::Skip, &["id", "name"])
            )),
            "shows the refused row: {message}"
        );
        assert!(
            !message.contains("'ana'") && !message.contains("),\n("),
            "leaves out the rows the target took: {message}"
        );
        assert!(
            message.contains(&reason),
            "gives the target's reason: {message}"
        );

        finish::<D>(&base, name).await?;
    }
    Ok(())
}

pub async fn a_duplicate_key_shows_its_value_only_with_debug<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "duplicate_value";
    // The sampled row takes the target's name 'ana' and token 'b2', each unique to another row.
    // An update keyed on id can't settle that, so the target refuses it on both databases.
    let (_, mut target) = databases::<D>(
        &base,
        name,
        (&schema::<D>(), "INSERT INTO users VALUES (1, 'ana', 'b2');"),
        "CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(100) UNIQUE, \
         token VARCHAR(20) UNIQUE);",
    )
    .await?;
    target
        .execute("INSERT INTO users VALUES (5, 'ana', 't5'), (6, 'n6', 'b2');")
        .await?;
    let config = env::temp_dir().join(format!("tapas-{name}-{}.yml", process::id()));
    fs::write(&config, "samplers:\n  - table: users\n    limit: all\n")?;

    // The database's own message, which follows the statement the error names.
    let reason = |debug: Option<&str>| -> Result<String> {
        let output = tapas_command()
            .arg(&config)
            .args(["--source", &format!("{base}/tapas_{name}_source")])
            .args(["--target", &format!("{base}/tapas_{name}_target")])
            .args(["--on-conflict", "update"])
            .args(debug)
            .output()?;
        let stderr = String::from_utf8(output.stderr)?;
        let start = stderr
            .find(D::DUPLICATE_KEY)
            .with_context(|| format!("the target refuses the duplicate key: {stderr}"))?;
        let reason = &stderr[start..];
        let end = reason.find("\n\n").unwrap_or(reason.len());
        Ok(reason[..end].to_owned())
    };
    let hidden = reason(None)?;
    let shown = reason(Some("--debug"))?;
    fs::remove_file(&config)?;

    assert!(
        !hidden.contains("ana") && !hidden.contains("b2") && hidden.contains("<hidden>"),
        "keeps the values out without --debug: {hidden}"
    );
    assert!(
        shown.contains("ana") || shown.contains("b2"),
        "shows the duplicate value with --debug: {shown}"
    );

    finish::<D>(&base, name).await
}

#[cfg(unix)]
pub async fn ctrl_c_rolls_back_the_target_and_closes_its_connection<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "interrupt";
    let target_name = format!("tapas_{name}_target");
    let (mut source, _) = databases::<D>(
        &base,
        name,
        (USERS, "INSERT INTO users VALUES (1, 'ana'), (2, 'bo')"),
        USERS,
    )
    .await?;

    // Another session holds an uncommitted user 2, so tapas's INSERT waits for it.
    let mut blocker = D::connect(&format!("{base}/{target_name}")).await?;
    blocker
        .execute(&format!(
            "{}; INSERT INTO users VALUES (2, 'held')",
            D::BEGIN
        ))
        .await?;

    let config = env::temp_dir().join(format!("tapas-interrupt-{}.yml", process::id()));
    fs::write(&config, "samplers:\n  - table: users\n    limit: all\n")?;
    let tapas = tapas_command()
        .arg(&config)
        .args(["--source", &format!("{base}/tapas_{name}_source")])
        .args(["--target", &format!("{base}/{target_name}")])
        .stderr(Stdio::piped())
        .spawn()?;

    // Only this test's target: another test's lock wait would send the signal too early.
    wait_for(&mut source, &D::lock_waits(&target_name), |waiting| {
        waiting > 0
    })
    .await?;
    let signalled = Command::new("kill")
        .args(["-INT", &tapas.id().to_string()])
        .status()?;
    assert!(signalled.success(), "kill sends the signal");
    // Let tapas see the signal, then free the statement it is stuck on.
    tokio::time::sleep(Duration::from_millis(300)).await;
    blocker.execute("ROLLBACK").await?;
    drop(blocker);

    let output = tokio::task::spawn_blocking(move || tapas.wait_with_output()).await??;
    fs::remove_file(&config)?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(130),
        "tapas exits with Ctrl+C's code instead of dying to the signal: {stderr}"
    );
    assert!(
        stderr.contains(
            "Error: interrupted by Ctrl+C; the target rolled back everything: no table had \
             committed before the run stopped"
        ),
        "says why it stopped and what was kept: {stderr}"
    );
    assert!(
        !stderr.contains("writing to the target"),
        "Ctrl+C isn't a write that failed: {stderr}"
    );

    let mut target = D::connect(&format!("{base}/{target_name}")).await?;
    assert_eq!(target.count("users").await?, 0, "nothing was kept");
    drop(target);
    wait_for(&mut source, &D::sessions(&target_name, None), |open| {
        open == 0
    })
    .await
    .context("tapas left its connection to the target open")?;

    drop(source);
    finish::<D>(&base, name).await
}

pub async fn fails_at_once_when_the_target_drops_the_connection_mid_run<D: Database>() -> Result<()>
{
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "dropped";
    let (source_name, target_name) = (
        format!("tapas_{name}_source"),
        format!("tapas_{name}_target"),
    );
    // The source answers slowly, one row at a time, so its query still has about a minute of
    // rows to send when the target's connection goes away. The rows are wide, so the server's
    // network buffer fills, and rows keep coming, every second or two.
    let wide = "CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(255));";
    let (mut source, _) = databases::<D>(
        &base,
        name,
        (
            wide,
            &format!(
                "INSERT INTO users SELECT i, REPEAT('a', 200) FROM {}",
                D::series(3000)
            ),
        ),
        wide,
    )
    .await?;

    let config: Config = format!(
        "samplers:\n  - table: users\n    limit: all\n    where: {}\n",
        D::sleep(0.02)
    )
    .parse()?;
    let plan = Plan::try_new(config, None)?;
    let source_url = format!("{base}/{source_name}");
    let target = Output::Database(format!("{base}/{target_name}"));
    let options = Options {
        batch_rows: 10,
        ..Options::default()
    };
    let run =
        tokio::spawn(
            async move { tapas::command::run(plan, &source_url, 2, &target, options).await },
        );

    // Once the target has a session and some statements to run, close it from the server's side.
    wait_for(&mut source, &D::sessions(&target_name, None), |open| {
        open > 0
    })
    .await?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    source.end_sessions(&target_name, None).await?;

    let finished = tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .context("tapas hung after the target closed its connection")??;
    let message = render(&finished.expect_err("the target went away"), Values::Hidden);
    assert!(
        message.starts_with(&format!(
            "Error: lost the connection to the target ({}) while writing users\n",
            shown::<D>(&base, &target_name)
        )),
        "says the target's connection closed: {message}"
    );
    assert!(!message.contains(&base), "no user or password: {message}");
    assert!(
        message.ends_with(
            "\n\nhint: the target server, or something between, closed the connection: a KILL, a \
             restart or a network drop. Check the target's error log\n\
             hint: the target rolled back everything: no table had committed before the run \
             stopped"
        ),
        "says what to check and what was kept: {message}"
    );

    // The source still sends the rest of the cut-off query, which would hold up the DROP.
    source.end_sessions(&source_name, None).await?;
    drop(source);
    finish::<D>(&base, name).await
}

/// Once the run fails, the writer runs nothing it still has queued: not the rows, and not the
/// commit of a table that finished before the failure but waited behind a slow statement.
pub async fn a_failed_run_commits_nothing_it_still_had_queued<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "stop";
    let (source_name, target_name) = (
        format!("tapas_{name}_source"),
        format!("tapas_{name}_target"),
    );
    let tables = "CREATE TABLE early (id BIGINT PRIMARY KEY);
                  CREATE TABLE queued (id BIGINT PRIMARY KEY, early_id BIGINT);
                  CREATE TABLE sleeper (id BIGINT PRIMARY KEY);";
    let (_, mut target) = databases::<D>(
        &base,
        name,
        (
            tables,
            "INSERT INTO early VALUES (1), (2), (3);
             INSERT INTO queued VALUES (1, 1), (2, 1), (3, 2), (4, 3), (5, 3);
             INSERT INTO sleeper VALUES (1);",
        ),
        tables,
    )
    .await?;

    // Another session holds an uncommitted queued 1, so the writer waits on it once early has
    // committed, while the rest of queued and its commit wait in the queue behind it.
    let mut blocker = D::connect(&format!("{base}/{target_name}")).await?;
    blocker
        .execute(&format!("{}; INSERT INTO queued VALUES (1, 0)", D::BEGIN))
        .await?;

    // sleeper's query sits in the source until it is ended: the failure.
    let sleep = D::sleep(60.0);
    let config: Config = format!(
        "samplers:
  - table: early
    limit: all
  - table: queued
    of:
      early_id: early.id
  - table: sleeper
    where: {sleep}
    limit: all
"
    )
    .parse()?;
    let plan = Plan::try_new(config, None)?;
    let source_url = format!("{base}/{source_name}");
    let output = Output::Database(format!("{base}/{target_name}"));
    let options = Options {
        batch_rows: 1,
        ..Options::default()
    };
    let run =
        tokio::spawn(
            async move { tapas::command::run(plan, &source_url, 3, &output, options).await },
        );

    wait_for(&mut target, &D::lock_waits(&target_name), |waiting| {
        waiting > 0
    })
    .await?;
    // Let queued finish reading, so its commit is queued too.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let ended = target
        .end_sessions(&source_name, Some(&format!("%{sleep}%")))
        .await?;
    assert_eq!(ended, 1, "sleeper's query runs");
    // Let tapas see the failure, then free the statement the writer is stuck on.
    tokio::time::sleep(Duration::from_secs(2)).await;
    blocker.execute("ROLLBACK").await?;

    let finished = tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .context("tapas hung after the source failed")??;
    let message = render(&finished.expect_err("the source failed"), Values::Hidden);
    assert!(
        message.starts_with(&format!(
            "Error: lost the connection to the source ({}) while reading sleeper\n",
            shown::<D>(&base, &source_name)
        )),
        "the source's failure, not the output's: {message}"
    );
    assert_eq!(
        target.count("early").await?,
        3,
        "early committed before the failure, so it stays"
    );
    assert_eq!(
        target.count("queued").await?,
        0,
        "queued's commit waited in the queue when the run failed, so it never ran"
    );

    drop((blocker, target));
    finish::<D>(&base, name).await
}
