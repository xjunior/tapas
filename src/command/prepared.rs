//! What every subcommand but `init` starts from: the plan, and the foreign keys it follows.

use anyhow::Result;

use crate::config::Config;
use crate::db::{Side, Source};
use crate::plan::Plan;
use crate::schema::{ForeignKey, Schema};
use crate::since::Since;

/// Returns the foreign keys between tables of the database at `source_url`, which
/// [`Plan::try_new_with_foreign_keys`] turns into references.
pub async fn foreign_keys(source_url: &str) -> Result<Vec<ForeignKey>> {
    let source = Source::open(Side::Source, source_url, 1)?;
    let keys = source.foreign_keys().await;
    source.disconnect().await;
    keys
}

/// What every subcommand but `init` starts from: the plan, the foreign keys it was made with, and
/// the source they came from.
pub struct Prepared {
    /// The plan the configs and the source's foreign keys make.
    pub plan: Plan,
    /// The source's foreign keys, empty when the plan doesn't follow them or can't read them.
    pub foreign_keys: Vec<ForeignKey>,
    /// Whether the plan follows foreign keys but there was no source to read them from.
    pub foreign_keys_unread: bool,
    /// The source the foreign keys were read from, kept open for the command's next steps.
    /// Nothing when the plan doesn't follow them, there is no source, or a command took it.
    source: Option<Source>,
    /// Whether the foreign keys came from the source, rather than being turned off or left unread.
    foreign_keys_read: bool,
}

impl Prepared {
    /// Takes the source the foreign keys were read from, still open, if there is one.
    pub fn take_source(&mut self) -> Option<Source> {
        self.source.take()
    }

    /// Takes the source the foreign keys were read from, or else opens the one at `url`, with at
    /// most `connections` connections.
    ///
    /// # Errors
    ///
    /// Fails when a new source's URL has no known scheme or doesn't parse.
    pub fn open_source(&mut self, url: &str, connections: usize) -> Result<Source> {
        match self.take_source() {
            Some(source) => Ok(source),
            None => Source::open(Side::Source, url, connections),
        }
    }

    /// Reads the schema of `source`, from [`Prepared::open_source`]. Foreign keys the plan was
    /// made with aren't read again.
    pub async fn schema(&self, source: &Source) -> Result<Schema> {
        if self.foreign_keys_read {
            source
                .schema_with_foreign_keys(self.foreign_keys.clone())
                .await
        } else {
            source.schema().await
        }
    }
}

/// Reads the configs, and the foreign keys of `source` unless they are turned off, and plans.
/// A source it reads stays open, with at most `connections` connections, for the command's next
/// steps.
///
/// # Errors
///
/// Fails when a config is invalid, the source's foreign keys can't be read, or the plan has an
/// error.
pub async fn load_plan(
    configs: &[String],
    since: Option<Since>,
    disable_foreign_keys: bool,
    source: Option<&str>,
    connections: usize,
) -> Result<Prepared> {
    let config = Config::load(configs)?;
    let mut foreign_keys = Vec::new();
    let mut foreign_keys_unread = false;
    let mut opened = None;
    if follows_foreign_keys(disable_foreign_keys, config.foreign_keys) {
        match source {
            Some(url) => {
                let source = Source::open(Side::Source, url, connections)?;
                match source.foreign_keys().await {
                    Ok(keys) => foreign_keys = keys,
                    Err(error) => {
                        source.disconnect().await;
                        return Err(error);
                    }
                }
                opened = Some(source);
            }
            // Only `plan` and `validate` run without a source.
            None => foreign_keys_unread = true,
        }
    }
    let plan = match Plan::try_new_with_foreign_keys(config, since, &foreign_keys) {
        Ok(plan) => plan,
        Err(error) => {
            if let Some(source) = opened {
                source.disconnect().await;
            }
            return Err(error);
        }
    };
    Ok(Prepared {
        plan,
        foreign_keys,
        foreign_keys_unread,
        foreign_keys_read: opened.is_some(),
        source: opened,
    })
}

/// Returns whether to follow the source's foreign keys: always, unless the command line or the
/// config turns it off.
#[must_use]
fn follows_foreign_keys(disabled: bool, config: Option<bool>) -> bool {
    !disabled && config.unwrap_or(true)
}

/// Prints each of `tips` to stderr as a warning.
pub(super) fn print_warnings(tips: &[String]) {
    for tip in tips {
        eprintln!("warning: {tip}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_line_and_the_config_can_each_turn_foreign_keys_off() {
        assert!(follows_foreign_keys(false, None), "on by default");
        assert!(follows_foreign_keys(false, Some(true)));
        assert!(
            !follows_foreign_keys(false, Some(false)),
            "the config turns it off"
        );
        assert!(
            !follows_foreign_keys(true, None),
            "the command line turns it off"
        );
        assert!(
            !follows_foreign_keys(true, Some(true)),
            "the command line wins over the config"
        );
    }
}
