//! A second Ctrl+C during a run into a target database, against a real server: what it says, its
//! exit status, and what the target holds afterwards.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use std::{env, fs, process};

use anyhow::{Context, Result};

use super::{Database, Gate, finish, tapas_command, wait_for};

const SCHEMA: &str = "CREATE TABLE users (id BIGINT PRIMARY KEY, name VARCHAR(100)); \
                      CREATE TABLE orders (id BIGINT PRIMARY KEY);";

const SEED: &str =
    "INSERT INTO users VALUES (1, 'ana'), (2, 'bo'); INSERT INTO orders VALUES (10);";

/// A run whose INSERT into the target's `users` waits for a row another session holds.
struct Stuck<D> {
    /// A connection to the source, which watches the server.
    source: D,
    /// The session that holds the row.
    blocker: D,
    tapas: Child,
    base: String,
    name: String,
    config: PathBuf,
}

impl<D: Database> Stuck<D> {
    /// Creates `tapas_{name}_source` and `_target` and starts a run of `samplers`, which sample
    /// `users`, from one into the other, with the source's `gate` closed when one is given.
    /// Returns once the run's INSERT waits; nothing without a test server.
    async fn start(name: &str, samplers: &str, gate: Option<&Gate>) -> Result<Option<Self>> {
        let Some(base) = D::url() else {
            return Ok(None);
        };
        let source_name = format!("tapas_{name}_source");
        let target_name = format!("tapas_{name}_target");
        let mut source = D::create(&base, &source_name, SCHEMA).await?;
        source.execute(SEED).await?;
        if let Some(gate) = gate {
            source.execute(&gate.close).await?;
        }
        drop(D::create(&base, &target_name, SCHEMA).await?);
        // An uncommitted user 2, which the run's own user 2 waits for.
        let mut blocker = D::connect(&format!("{base}/{target_name}")).await?;
        blocker
            .execute(&format!(
                "{}; INSERT INTO users VALUES (2, 'held')",
                D::BEGIN
            ))
            .await?;

        let config = env::temp_dir().join(format!("tapas-{name}-{}.yml", process::id()));
        fs::write(&config, format!("samplers:\n{samplers}"))?;
        let tapas = tapas_command()
            .arg(&config)
            .args(["--source", &format!("{base}/{source_name}")])
            .args(["--target", &format!("{base}/{target_name}")])
            .stderr(Stdio::piped())
            .spawn()?;
        // Only this test's target: another test's lock wait would send the signal too early.
        wait_for(&mut source, &D::lock_waits(&target_name), |waiting| {
            waiting > 0
        })
        .await?;
        Ok(Some(Self {
            source,
            blocker,
            tapas,
            base,
            name: name.to_string(),
            config,
        }))
    }

    /// Presses Ctrl+C until tapas ends, and returns its exit status and the error it printed.
    ///
    /// The row stays held, so the first Ctrl+C can't end the run: only the second one does, by
    /// giving up on the target. tapas says nothing of the first, so nothing tells when it caught
    /// it, and two signals sent before it did would count as one. Presses after the second
    /// count for nothing, so how many it takes changes nothing.
    async fn ended_by_ctrl_c(&mut self) -> Result<(Option<i32>, String)> {
        let mut presses = 0;
        let status = loop {
            if let Some(status) = self.tapas.try_wait()? {
                break status;
            }
            assert!(presses < 200, "tapas still runs after {presses} Ctrl+C");
            let signalled = Command::new("kill")
                .args(["-INT", &self.tapas.id().to_string()])
                .status()?;
            assert!(signalled.success(), "kill sends the signal");
            presses += 1;
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let mut stderr = self.tapas.stderr.take().context("tapas has a stderr")?;
        let mut said = String::new();
        std::io::Read::read_to_string(&mut stderr, &mut said)?;
        let error = said
            .find("Error: ")
            .map_or("", |start| said[start..].trim_end());
        Ok((status.code(), error.to_string()))
    }

    /// Lets go of the row, and returns the rows of the target's `users` once the server has
    /// ended tapas's session there, and rolled it back.
    async fn kept(&mut self) -> Result<u64> {
        let target_name = format!("tapas_{}_target", self.name);
        self.blocker.execute("ROLLBACK").await?;
        // The blocker is the one session left on the target.
        wait_for(&mut self.source, &D::sessions(&target_name, None), |open| {
            open == 1
        })
        .await
        .context("tapas left its connection to the target open")?;
        self.blocker.count("users").await
    }

    async fn finish(self) -> Result<()> {
        fs::remove_file(&self.config)?;
        drop(self.blocker);
        drop(self.source);
        finish::<D>(&self.base, &self.name).await
    }
}

/// What a run says of the second Ctrl+C.
const STOPPED_WAITING: &str = "Error: interrupted again, so the target rolls back once it notices \
                               the closed connection\n\
                               \n\
                               Caused by:\n    \
                               interrupted";

pub async fn a_second_ctrl_c_exits_with_130_once_every_row_is_read<D: Database>() -> Result<()> {
    let samplers = "  - table: users\n    limit: all\n";
    let Some(mut stuck) = Stuck::<D>::start("interrupt_twice_read", samplers, None).await? else {
        return Ok(());
    };

    let (status, said) = stuck.ended_by_ctrl_c().await?;
    assert_eq!(status, Some(130), "Ctrl+C's exit status: {said}");
    assert_eq!(said, STOPPED_WAITING);
    assert_eq!(stuck.kept().await?, 0, "the server rolled the run back");
    stuck.finish().await
}

pub async fn a_second_ctrl_c_exits_with_130_while_the_source_is_read<D: Database>() -> Result<()> {
    let name = "interrupt_twice_reading";
    // The query of `orders` waits at the gate, so the run still reads when Ctrl+C comes.
    let gate = D::gate(&format!("tapas_{name}_source"));
    let samplers = format!(
        "  - table: users\n    limit: all\n  - table: orders\n    limit: all\n    where: {}\n",
        gate.wait
    );
    let Some(mut stuck) = Stuck::<D>::start(name, &samplers, Some(&gate)).await? else {
        return Ok(());
    };
    wait_for(&mut stuck.source, &gate.waiting, |waiting| waiting > 0).await?;

    let (status, said) = stuck.ended_by_ctrl_c().await?;
    assert_eq!(status, Some(130), "Ctrl+C's exit status: {said}");
    assert_eq!(said, STOPPED_WAITING);
    assert_eq!(stuck.kept().await?, 0, "the server rolled the run back");
    stuck.source.execute(&gate.open).await?;
    stuck.finish().await
}
