//! Which database a connection reached, and the refusal to write into the one a run reads.

use std::fmt::{self, Display, Formatter};

use anyhow::{Context, Result};

use super::endpoint::same_database;
use super::{Session, Source};

/// Which database a connection reached, as its server says: equal for two connections to the
/// same database on the same server, whatever their URLs call it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity(Vec<Option<String>>);

impl Identity {
    /// Reads the one row an identity query returned.
    pub(super) fn from_rows(rows: Vec<Vec<Option<String>>>) -> Result<Self> {
        let row = rows.into_iter().next();
        row.map(Self).context("the server didn't say what it is")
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
/// A server that doesn't answer, such as one that lacks what the query reads, is taken for another
/// server: [`refuse_same_url`] is then all that tells the two apart.
pub(crate) async fn refuse_same_server(
    source: &Source,
    target: &mut Session,
) -> Result<(), TargetIsSource> {
    let (Ok(source), Ok(target)) = (source.identity().await, target.identity().await) else {
        return Ok(());
    };
    if source == target {
        return Err(TargetIsSource);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(values: [Option<&str>; 2]) -> Identity {
        let row = values.iter().map(|value| value.map(str::to_string));
        Identity::from_rows(vec![row.collect()]).expect("there is a row")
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
    fn a_server_that_returns_no_row_is_an_error() {
        let error = Identity::from_rows(Vec::new()).expect_err("no row");
        assert_eq!(error.to_string(), "the server didn't say what it is");
    }
}
