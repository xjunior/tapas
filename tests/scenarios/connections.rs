//! How tapas connects: it gives up on a server that never answers, and sets the session
//! timeouts a long run needs.

use std::time::Duration;

use anyhow::{Context, Result};
use tapas::db::source::RowSink;
use tapas::db::{Session, Side, Source};
use tapas::report::{self, Purpose, Step, render};
use tokio::time::Instant;

use super::{Database, SessionSetting};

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
        &render(&error, report::Values::Hidden),
        &format!("Error: connecting to the source ({shown}) to read its foreign keys\n"),
    );

    let started = Instant::now();
    let error = match Session::connect(D::DIALECT, &url, Purpose::Writing).await {
        Ok(_) => panic!("nothing answers the target"),
        Err(error) => error,
    };
    assert_timed_out(
        started,
        &render(&error, report::Values::Hidden),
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

pub async fn a_long_run_gets_the_session_timeouts_it_needs<D: Database>() -> Result<()> {
    let Some(base) = D::url() else {
        return Ok(());
    };
    let setting = D::LONG_RUN_SETTING;
    let name = "tapas_session_settings";
    let own_value = setting.own_value.map(|own_value| own_value(name));
    D::create(&base, name, own_value.as_deref().unwrap_or_default()).await?;
    let url = format!("{base}/{name}");

    assert_eq!(
        read::<D>(&setting, &url).await?,
        setting.tapas,
        "{}",
        setting.query
    );
    if let Some((parameter, own)) = setting.from_url {
        assert_eq!(
            read::<D>(&setting, &format!("{url}?{parameter}")).await?,
            own,
            "a URL that sets {} keeps its own",
            setting.query
        );
    }
    D::drop_database(&base, name).await
}

/// Reads `setting` in a session tapas opens at `url`, on the setting's side.
async fn read<D: Database>(setting: &SessionSetting, url: &str) -> Result<String> {
    match setting.side {
        Side::Source => {
            let source = Source::open(Side::Source, url, 1)?;
            let queried = source
                .query(
                    "settings",
                    setting.query.as_bytes(),
                    || {},
                    |_, _| Ok(Values::default()),
                )
                .await?;
            source.disconnect().await;
            let values = queried.sink.context("the query returns rows")?.0;
            values
                .into_iter()
                .next()
                .context("the query returns a value")
        }
        Side::Target => {
            let mut session = Session::connect(D::DIALECT, url, Purpose::Writing).await?;
            let rows = session.text_rows(setting.query, Step::SettingUp).await?;
            rows.into_iter()
                .next()
                .and_then(|row| row.into_iter().next().flatten())
                .context("the query returns a value")
        }
    }
}

/// The first value of every row a query returns, as text.
#[derive(Default)]
struct Values(Vec<String>);

impl RowSink for Values {
    async fn push(&mut self, row: Vec<Vec<u8>>) -> Result<()> {
        let value = row.into_iter().next().context("the row has a value")?;
        self.0.push(String::from_utf8(value)?);
        Ok(())
    }
}
