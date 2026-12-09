//! The flags of `tapas run` that set how it works, each through what a user sees it change:
//! `--batch-rows` the rows of each INSERT, `--chunk-size` the values of each query,
//! `--connections` the sessions open on the source, and `--sanitize-seed` the fakes.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};
use std::{env, fs, process};

use anyhow::{Result, bail, ensure};

use super::{Database, tapas_command, wait_for};

/// Seven users, and an order for each of the first five.
const SCHEMA: &str = "
CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(100));
CREATE TABLE orders (id BIGINT PRIMARY KEY, user_id BIGINT NOT NULL);
INSERT INTO users VALUES
  (1, 'ana'), (2, 'bo'), (3, 'cy'), (4, 'di'), (5, 'ed'), (6, 'flo'), (7, 'gus');
INSERT INTO orders VALUES (10, 1), (20, 2), (30, 3), (40, 4), (50, 5);
";

const USERS: &str = "samplers:\n  - table: users\n    limit: all\n";

/// A `tapas run` from a database into a SQL file.
struct Run {
    tapas: Command,
    flags: String,
    config: PathBuf,
    file: PathBuf,
}

/// What a run that worked left: the file's SQL, and what tapas logged.
struct Sample {
    sql: String,
    log: String,
}

impl Run {
    /// Prepares a run of `samplers` from the database `name` with `flags`. Its files are named
    /// after the database, so each scenario has its own.
    fn new(base: &str, name: &str, samplers: &str, flags: &[&str]) -> Result<Self> {
        let config = env::temp_dir().join(format!("{name}-{}.yml", process::id()));
        let file = env::temp_dir().join(format!("{name}-{}.sql", process::id()));
        fs::write(&config, samplers)?;
        let mut tapas = tapas_command();
        tapas
            .arg(&config)
            .args(["--source", &format!("{base}/{name}")])
            .arg("-o")
            .arg(&file)
            .args(flags);
        Ok(Self {
            tapas,
            flags: flags.join(" "),
            config,
            file,
        })
    }

    /// Runs it to its end.
    fn finish(mut self) -> Result<Sample> {
        let output = self.tapas.output()?;
        self.sample(output)
    }

    /// Reads what the run left once it ended with `output`, and removes its files.
    fn sample(self, output: Output) -> Result<Sample> {
        fs::remove_file(&self.config)?;
        let log = String::from_utf8(output.stderr)?;
        ensure!(
            output.status.success(),
            "tapas failed with `{}`: {log}",
            self.flags
        );
        let sql = fs::read_to_string(&self.file)?;
        fs::remove_file(&self.file)?;
        Ok(Sample { sql, log })
    }
}

/// The rows of `sql`, one a line.
fn rows(sql: &str) -> impl Iterator<Item = &str> {
    sql.lines().filter(|line| line.starts_with('('))
}

/// The number of rows in each INSERT of `sql`, in the file's order.
fn rows_per_insert(sql: &str) -> Vec<usize> {
    sql.split("INSERT INTO ")
        .skip(1)
        .map(|insert| rows(insert).count())
        .collect()
}

pub async fn batch_rows_sets_the_rows_of_each_insert<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "tapas_flags_batch_rows";
    D::create(&base, name, SCHEMA).await?;
    let inserts = |flags: &[&str]| -> Result<Vec<usize>> {
        let sample = Run::new(&base, name, USERS, flags)?.finish()?;
        Ok(rows_per_insert(&sample.sql))
    };

    assert_eq!(inserts(&["--batch-rows", "3"])?, [3, 3, 1]);
    assert_eq!(inserts(&[])?, [7], "500 rows by default");
    assert_eq!(
        inserts(&["--batch-rows", "0"])?,
        [1; 7],
        "an INSERT needs a row, so 0 means 1"
    );

    D::drop_database(&base, name).await
}

/// The number of values in the `IN (...)` list of each query `log` holds, as `--debug=full` logs
/// them, the longest list first: queries end in any order.
fn values_per_query(log: &str) -> Vec<usize> {
    let mut values: Vec<usize> = log
        .lines()
        .filter_map(|line| line.split_once(" IN ("))
        .map(|(_, list)| list.split(", ").count())
        .collect();
    values.sort_unstable_by(|first, second| second.cmp(first));
    values
}

pub async fn chunk_size_sets_the_values_of_each_query<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "tapas_flags_chunk_size";
    D::create(&base, name, SCHEMA).await?;
    // Each order brings its user, so tapas asks for the users by the five ids the orders hold.
    let samplers = "
samplers:
  - table: orders
    limit: all
    deps:
      user_id: users.id
";
    let queries = |flags: &[&str]| -> Result<Vec<usize>> {
        let flags = [flags, &["--debug=full"]].concat();
        let sample = Run::new(&base, name, samplers, &flags)?.finish()?;
        Ok(values_per_query(&sample.log))
    };

    assert_eq!(queries(&["--chunk-size", "2"])?, [2, 2, 1]);
    assert_eq!(queries(&[])?, [5], "5000 values by default");
    assert_eq!(
        queries(&["--chunk-size", "0"])?,
        [1; 5],
        "a list needs a value, so 0 means 1"
    );

    D::drop_database(&base, name).await
}

/// How long a run's queries stay at the gate once as many wait there as the run may have open: a
/// run that opens more has the time to show it.
const HELD: Duration = Duration::from_millis(200);

/// Runs `tapas run` on `samplers` from the database `name` with `flags`, and returns the most
/// sessions it had open on that database at once, as `source` saw them. The run's queries wait
/// at the database's gate, which opens [`HELD`] after `queries` of them got there.
async fn most_sessions<D: Database>(
    source: &mut D,
    base: &str,
    name: &str,
    samplers: &str,
    flags: &[&str],
    queries: u64,
) -> Result<u64> {
    let gate = D::gate(name);
    let sessions = D::sessions(name, None);
    // The server takes a moment to end the sessions of a run that just exited.
    wait_for(source, &sessions, |open| open == 0).await?;
    source.execute(&gate.close).await?;
    let mut run = Run::new(base, name, samplers, flags)?;
    let mut tapas = run.tapas.stderr(Stdio::piped()).spawn()?;
    let started = Instant::now();
    let mut most = 0;
    let mut closed = true;
    // When `queries` of them first waited at the gate.
    let mut all_waited: Option<Instant> = None;
    while tapas.try_wait()?.is_none() {
        let open: u64 = source.scalar(&sessions).await?.parse()?;
        most = most.max(open);
        if closed {
            let waiting: u64 = source.scalar(&gate.waiting).await?.parse()?;
            if waiting >= queries {
                all_waited.get_or_insert_with(Instant::now);
            }
            if all_waited.is_some_and(|since| since.elapsed() > HELD) {
                source.execute(&gate.open).await?;
                closed = false;
            }
        }
        if started.elapsed() > Duration::from_secs(20) {
            tapas.kill()?;
            tapas.wait()?;
            bail!(
                "tapas still ran after 20 seconds with `{}`, and had at most {most} sessions open",
                run.flags
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    run.sample(tapas.wait_with_output()?)?;
    Ok(most)
}

pub async fn connections_sets_the_most_sessions_open_on_the_source<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "tapas_flags_connections";
    let tables = ["north", "south", "east", "west"];
    let schema: String = tables
        .iter()
        .map(|table| {
            format!("CREATE TABLE {table} (id INT PRIMARY KEY); INSERT INTO {table} VALUES (1);")
        })
        .collect();
    let mut source = D::create(&base, name, &schema).await?;
    // Nothing joins the tables, so their four queries start at once, and each waits at the gate
    // on the session it got. The sessions are counted while they wait, not as they pass.
    let wait = D::gate(name).wait;
    let samplers: String = tables
        .iter()
        .map(|table| format!("  - table: {table}\n    limit: all\n    where: {wait}\n"))
        .collect();
    let samplers = format!("samplers:\n{samplers}");

    for (flags, sessions, why) in [
        (&["--connections", "3"][..], 3, "three of the four queries"),
        (
            &["--connections", "1", "--disable-foreign-keys"][..],
            1,
            "a run that reads no foreign keys opens its source later, with the same bound",
        ),
        (
            &["--connections", "0"][..],
            1,
            "a run needs a connection, so 0 means 1",
        ),
    ] {
        assert_eq!(
            most_sessions(&mut source, &base, name, &samplers, flags, sessions).await?,
            sessions,
            "{why}"
        );
    }

    drop(source);
    D::drop_database(&base, name).await
}

pub async fn the_same_sanitize_seed_makes_the_same_fakes_and_another_does_not<D: Database>()
-> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let name = "tapas_flags_sanitize_seed";
    D::create(&base, name, SCHEMA).await?;
    let samplers =
        format!("{USERS}sanitize:\n  tables:\n    users:\n      name: {{ fake: first_name }}\n");
    // Sorted, since a table's rows come in the order the source gives them.
    let fakes = |run: Run| -> Result<Vec<String>> {
        let sample = run.finish()?;
        let mut users: Vec<String> = rows(&sample.sql).map(str::to_string).collect();
        users.sort();
        Ok(users)
    };
    let seeded = |seed: &str| Run::new(&base, name, &samplers, &["--sanitize-seed", seed]);

    let first = fakes(seeded("one")?)?;
    assert_eq!(first.len(), 7, "every user: {first:?}");
    assert!(
        !first.iter().any(|user| user.contains("'ana'")),
        "the names are fakes: {first:?}"
    );
    assert_eq!(fakes(seeded("one")?)?, first, "the same seed");
    assert_ne!(fakes(seeded("two")?)?, first, "another seed");
    let mut from_the_environment = Run::new(&base, name, &samplers, &[])?;
    from_the_environment.tapas.env("TAPAS_SANITIZE_SEED", "one");
    assert_eq!(
        fakes(from_the_environment)?,
        first,
        "TAPAS_SANITIZE_SEED gives the seed too"
    );

    D::drop_database(&base, name).await
}
