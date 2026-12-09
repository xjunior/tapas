//! Which database a connection reached, and the refusal to write into the one a run reads.

use std::fmt::{self, Display, Formatter};

use anyhow::Result;

use super::endpoint::same_database;
use super::errors::cannot_say_what_it_is;
use super::{Session, Side, Source};

/// Which database a connection reached, as its server says: equal for two connections to the
/// same database on the same server, whatever their URLs call it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity(Vec<Option<String>>);

impl Identity {
    /// Reads what an identity query `answered`: its one row. Nothing when the server can't say
    /// what it is, because the query returned no row, or the server lacks or refuses what it
    /// reads.
    ///
    /// # Errors
    ///
    /// Any other failure of the query, such as a lost connection: that server may be the source.
    pub(super) fn from_answer(answered: Result<Vec<Vec<Option<String>>>>) -> Result<Option<Self>> {
        match answered {
            Ok(rows) => Ok(rows.into_iter().next().map(Self)),
            Err(error) if cannot_say_what_it_is(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

/// The error of a run whose target is the database it reads.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetIsSource;

impl Display for TargetIsSource {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("the target is the source database; tapas won't write into what it reads")
    }
}

impl std::error::Error for TargetIsSource {}

/// What a run notes when one side's server couldn't say what it is, so that only the two URLs
/// told the target from the source. It names the side, and no URL.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unasked(pub(crate) Side);

impl Display for Unasked {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "couldn't ask {} which database it is, so only the URLs told the target from the \
             source",
            self.0
        )
    }
}

/// Refuses a target whose URL names the database at `source_url`, before anything connects. Two
/// URLs can name one database in ways only its server can tell, which [`refuse_same_server`]
/// catches.
pub(crate) fn refuse_same_url(source_url: &str, target_url: &str) -> Result<(), TargetIsSource> {
    if same_database(source_url, target_url) {
        return Err(TargetIsSource);
    }
    Ok(())
}

/// Refuses a `target` connected to the database `source` reads, by asking both servers what they
/// are: a round trip on each. Run it before the target is sent anything that writes.
///
/// A server that can't say what it is, because it lacks or refuses what the query reads, is taken
/// for another server: [`refuse_same_url`] is then all that tells the two apart, and the run has
/// that to note. Returns it, or nothing when both servers answered.
///
/// # Errors
///
/// Fails with [`TargetIsSource`] when they are the same database, and with any other failure of
/// either query, such as a lost connection: a run that couldn't ask doesn't write.
pub(crate) async fn refuse_same_server(
    source: &Source,
    target: &mut Session,
) -> Result<Option<Unasked>> {
    let Some(source) = source.identity().await? else {
        return Ok(Some(Unasked(Side::Source)));
    };
    let Some(target) = target.identity().await? else {
        return Ok(Some(Unasked(Side::Target)));
    };
    if source == target {
        return Err(TargetIsSource.into());
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;

    fn identity(values: [Option<&str>; 2]) -> Identity {
        let row = values.iter().map(|value| value.map(str::to_string));
        Identity::from_answer(Ok(vec![row.collect()]))
            .expect("the query worked")
            .expect("there is a row")
    }

    fn server_error(code: u16) -> anyhow::Error {
        let error = mysql_async::ServerError {
            code,
            message: "the server said no".to_owned(),
            state: "HY000".to_owned(),
        };
        anyhow::Error::new(error).context("reading the identity")
    }

    #[test]
    fn the_same_database_name_on_another_server_is_another_database() {
        let shop = identity([Some("server-1"), Some("shop")]);
        assert_eq!(shop, identity([Some("server-1"), Some("shop")]));
        assert_ne!(shop, identity([Some("server-2"), Some("shop")]));
        assert_ne!(shop, identity([Some("server-1"), Some("shop_dev")]));
        assert_eq!(
            identity([Some("server-1"), None]),
            identity([Some("server-1"), None]),
            "two connections with no database chosen are in the same place"
        );
    }

    #[test]
    fn the_note_names_the_side_that_could_not_say_what_it_is() {
        assert_eq!(
            Unasked(Side::Source).to_string(),
            "couldn't ask the source which database it is, so only the URLs told the target from \
             the source"
        );
        assert_eq!(
            Unasked(Side::Target).to_string(),
            "couldn't ask the target which database it is, so only the URLs told the target from \
             the source"
        );
    }

    #[test]
    fn a_server_that_cannot_say_what_it_is_gives_no_identity() {
        assert_eq!(
            Identity::from_answer(Ok(Vec::new())).expect("the query worked"),
            None,
            "no row"
        );
        assert_eq!(
            Identity::from_answer(Err(server_error(1193))).expect("the server lacks the variable"),
            None
        );
    }

    #[test]
    fn a_query_that_failed_for_another_reason_is_an_error() {
        let lost = io::Error::new(io::ErrorKind::ConnectionReset, "Connection reset by peer");
        let lost = anyhow::Error::new(mysql_async::Error::from(lost));
        for error in [lost, server_error(3024), anyhow::anyhow!("no connection")] {
            let shown = error.to_string();
            let failed =
                Identity::from_answer(Err(error)).expect_err("the server may be the source");
            assert_eq!(failed.to_string(), shown);
        }
    }
}
