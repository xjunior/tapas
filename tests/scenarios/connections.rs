//! How tapas connects: it gives up on a server that never answers.

use std::time::Duration;

use anyhow::Result;
use tapas::db::{Session, Side, Source};
use tapas::report::{Purpose, render};
use tokio::time::Instant;

use super::Database;

/// TEST-NET-1, an address kept for documentation that no host answers, so packets to it are
/// dropped as a firewall would.
const UNANSWERED: &str = "192.0.2.1:9";

/// How long tapas waits for a server to answer before it gives up.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Runs on a paused clock, which skips ahead to the timeout as soon as nothing else can happen.
pub async fn gives_up_connecting_to_a_server_that_never_answers<D: Database>() -> Result<()> {
    let url = format!("{}://reader@{UNANSWERED}/shop", D::SCHEME);
    let shown = format!("{}://{UNANSWERED}/shop", D::SCHEME);

    let started = Instant::now();
    let source = Source::open(Side::Source, &url, 1)?;
    let error = source.foreign_keys().await.expect_err("nothing answers");
    assert_timed_out(
        started,
        &render(&error),
        &format!("Error: connecting to the source ({shown}) to read its foreign keys\n"),
    );

    let started = Instant::now();
    let error = match Session::connect(D::DIALECT, &url, Purpose::Writing).await {
        Ok(_) => panic!("nothing answers the target"),
        Err(error) => error,
    };
    assert_timed_out(
        started,
        &render(&error),
        &format!("Error: connecting to the target ({shown}) to write the sample\n"),
    );
    Ok(())
}

/// Checks that a connection that began at `started` gave up after the timeout, with a `message`
/// that starts with `heading`.
fn assert_timed_out(started: Instant, message: &str, heading: &str) {
    let waited = started.elapsed();
    assert!(
        (CONNECT_TIMEOUT..CONNECT_TIMEOUT + Duration::from_secs(1)).contains(&waited),
        "gave up after {waited:?}: {message}"
    );
    assert!(message.starts_with(heading), "{message}");
    assert!(message.contains("connection timed out"), "{message}");
    assert!(
        message.trim_end().ends_with(&format!(
            "hint: the connection to {UNANSWERED} timed out: a firewall, security \
             group or VPN that isn't up"
        )),
        "{message}"
    );
}
