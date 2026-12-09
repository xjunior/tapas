//! Ctrl+C during `tapas sanitize --yes`, against a real server: what it says, its exit status,
//! and what the database holds afterwards.

use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, ChildStderr, Command, Stdio};
use std::{env, fs, process};

use anyhow::{Context, Result};

use super::{Database, tapas_command, wait_for};

/// Three tables, which tapas sanitizes in this order.
const TABLES: [&str; 3] = ["a_first", "b_second", "c_third"];

/// What tapas prints when the first Ctrl+C finds a statement running.
const WAITING: &str = "Ctrl+C: tapas rolls back once the statement it's running ends. Press Ctrl+C \
                       again to stop waiting";

/// A `tapas sanitize --yes` whose `UPDATE` of `b_second` waits for a row another session holds,
/// after it finished `a_first`.
struct Stuck<D> {
    /// A connection that watches the database.
    watcher: D,
    /// The session that holds the row.
    blocker: D,
    tapas: Child,
    stderr: BufReader<ChildStderr>,
    base: String,
    database: String,
    rules: PathBuf,
}

impl<D: Database> Stuck<D> {
    /// Creates the database `tapas_sanitize_{name}` and starts tapas on it with `--transaction
    /// {transaction}`. Returns once its `UPDATE` waits; nothing without a test server.
    async fn start(name: &str, transaction: &str) -> Result<Option<Self>> {
        let Some(base) = D::url() else {
            return Ok(None);
        };
        let database = format!("tapas_sanitize_{name}");
        let mut schema = String::new();
        for table in TABLES {
            schema.push_str(&format!(
                "CREATE TABLE {table} (id BIGINT PRIMARY KEY, email VARCHAR(50)); \
                 INSERT INTO {table} VALUES (1, 'a@x.com'), (2, 'b@x.com');"
            ));
        }
        let mut watcher = D::create(&base, &database, &schema).await?;
        let url = format!("{base}/{database}");
        let mut blocker = D::connect(&url).await?;
        blocker
            .execute(&format!(
                "{}; UPDATE b_second SET email = email WHERE id = 1",
                D::BEGIN
            ))
            .await?;

        let rules = env::temp_dir().join(format!("tapas-{database}-{}.yml", process::id()));
        fs::write(
            &rules,
            "sanitize:\n  columns:\n    email: { value: same }\n",
        )?;
        let mut tapas = sanitize(&rules, &url, transaction)
            .stderr(Stdio::piped())
            .spawn()?;
        let stderr = BufReader::new(tapas.stderr.take().context("tapas has a stderr")?);
        // Only this test's database: another test's lock wait would send the signal too early.
        wait_for(&mut watcher, &D::lock_waits(&database), |waiting| {
            waiting > 0
        })
        .await?;
        Ok(Some(Self {
            watcher,
            blocker,
            tapas,
            stderr,
            base,
            database,
            rules,
        }))
    }

    /// Sends tapas a Ctrl+C.
    fn press_ctrl_c(&self) -> Result<()> {
        let signalled = Command::new("kill")
            .args(["-INT", &self.tapas.id().to_string()])
            .status()?;
        assert!(signalled.success(), "kill sends the signal");
        Ok(())
    }

    /// Waits for tapas to say it caught the first Ctrl+C. Until it has, freeing the row could
    /// let it finish the table before it knows it was asked to stop.
    fn caught_ctrl_c(&mut self) -> Result<()> {
        let mut line = String::new();
        self.stderr.read_line(&mut line)?;
        assert_eq!(
            line.trim_end(),
            WAITING,
            "what tapas says of the first Ctrl+C"
        );
        Ok(())
    }

    /// Lets go of the row tapas's `UPDATE` waits for.
    async fn free_the_row(&mut self) -> Result<()> {
        self.blocker.execute("ROLLBACK").await
    }

    /// Waits for tapas to end. Returns its exit status and the rest of what it printed.
    fn ended(&mut self) -> Result<(Option<i32>, String)> {
        let mut said = String::new();
        self.stderr.read_to_string(&mut said)?;
        Ok((self.tapas.wait()?.code(), said.trim_end().to_string()))
    }

    /// The rows of each of [`TABLES`] that hold the sanitized email, and the tables noted as
    /// done, once tapas's session is gone and its rollback with it.
    async fn sanitized(&mut self) -> Result<([u64; 3], Vec<Option<String>>)> {
        let others = D::sessions(&self.database, None);
        // The blocker is the one other session left.
        wait_for(&mut self.watcher, &others, |open| open == 1)
            .await
            .context("tapas left its connection to the database open")?;
        let mut rows = [0; 3];
        for (count, table) in rows.iter_mut().zip(TABLES) {
            let query = format!("SELECT COUNT(*) FROM {table} WHERE email = 'same'");
            *count = self.watcher.scalar(&query).await?.parse()?;
        }
        let done = self
            .watcher
            .rows("SELECT table_name FROM _tapas_sanitized ORDER BY table_name")
            .await?;
        Ok((rows, done.into_iter().flatten().collect()))
    }

    /// Runs tapas again, to the end.
    fn run_again(&self, transaction: &str) -> Result<String> {
        let url = format!("{}/{}", self.base, self.database);
        let output = sanitize(&self.rules, &url, transaction).output()?;
        let stderr = String::from_utf8(output.stderr)?;
        assert!(output.status.success(), "the re-run works: {stderr}");
        Ok(stderr)
    }

    async fn finish(self) -> Result<()> {
        fs::remove_file(&self.rules)?;
        drop(self.blocker);
        drop(self.watcher);
        D::drop_database(&self.base, &self.database).await
    }
}

/// `tapas sanitize --yes` with `rules` on the database at `url`.
fn sanitize(rules: &PathBuf, url: &str, transaction: &str) -> Command {
    let mut command = tapas_command();
    command
        .arg("sanitize")
        .arg(rules)
        .args(["--yes", "--secret", "k", "--target", url])
        .args(["--transaction", transaction]);
    command
}

fn done(tables: &[&str]) -> Vec<Option<String>> {
    tables.iter().map(|table| Some(table.to_string())).collect()
}

pub async fn ctrl_c_rolls_back_a_sanitize_that_commits_once<D: Database>() -> Result<()> {
    let Some(mut stuck) = Stuck::<D>::start("interrupt_run", "run").await? else {
        return Ok(());
    };
    stuck.press_ctrl_c()?;
    stuck.caught_ctrl_c()?;
    stuck.free_the_row().await?;

    let (status, said) = stuck.ended()?;
    assert_eq!(
        said,
        "Error: interrupted by Ctrl+C; nothing was changed: --transaction run rolls back every \
         table"
    );
    assert_eq!(status, Some(130), "Ctrl+C's exit status");
    let (rows, noted) = stuck.sanitized().await?;
    assert_eq!(rows, [0, 0, 0], "a_first rolled back with the rest");
    assert_eq!(noted, done(&[]));
    stuck.finish().await
}

pub async fn ctrl_c_keeps_the_tables_a_sanitize_committed<D: Database>() -> Result<()> {
    let Some(mut stuck) = Stuck::<D>::start("interrupt_table", "table").await? else {
        return Ok(());
    };
    stuck.press_ctrl_c()?;
    stuck.caught_ctrl_c()?;
    stuck.free_the_row().await?;

    let (status, said) = stuck.ended()?;
    assert_eq!(
        said,
        "Error: interrupted by Ctrl+C; a_first was committed and noted in _tapas_sanitized; a \
         re-run skips it"
    );
    assert_eq!(status, Some(130), "Ctrl+C's exit status");
    let (rows, noted) = stuck.sanitized().await?;
    assert_eq!(rows, [2, 0, 0], "b_second, in flight, is as it was");
    assert_eq!(noted, done(&["a_first"]));

    let again = stuck.run_again("table")?;
    assert!(
        again.starts_with("skipped a_first: a past run already sanitized it\nsanitized 2 tables"),
        "{again}"
    );
    let (rows, noted) = stuck.sanitized().await?;
    assert_eq!(rows, [2, 2, 2], "the re-run did the rest");
    assert_eq!(noted, done(&TABLES));
    stuck.finish().await
}

pub async fn a_second_ctrl_c_stops_waiting_for_the_statement<D: Database>() -> Result<()> {
    let Some(mut stuck) = Stuck::<D>::start("interrupt_twice", "table").await? else {
        return Ok(());
    };
    stuck.press_ctrl_c()?;
    stuck.caught_ctrl_c()?;
    stuck.press_ctrl_c()?;

    // The row is still held, so tapas ends without its statement.
    let (status, said) = stuck.ended()?;
    assert_eq!(
        said,
        "Error: interrupted again, so the target rolls back once it notices the closed \
         connection\n\
         \n\
         Caused by:\n    \
         interrupted by Ctrl+C; a_first was committed and noted in _tapas_sanitized; a re-run \
         skips it"
    );
    assert_eq!(status, Some(130), "Ctrl+C's exit status");

    stuck.free_the_row().await?;
    let (rows, noted) = stuck.sanitized().await?;
    assert_eq!(rows, [2, 0, 0], "the server rolled b_second back");
    assert_eq!(noted, done(&["a_first"]));
    stuck.finish().await
}
