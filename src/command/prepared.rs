//! What every subcommand but `init` starts from: the plan, and the foreign keys it follows.

use anyhow::Result;

use crate::config::Config;
use crate::db::Source;
use crate::db::endpoint::dialect_of;
use crate::plan::Plan;
use crate::schema::ForeignKey;
use crate::since::Since;

/// Returns the foreign keys between tables of the database at `source_url`, which
/// [`Plan::try_new_with_foreign_keys`] turns into references.
pub async fn foreign_keys(source_url: &str) -> Result<Vec<ForeignKey>> {
    let dialect = dialect_of(source_url, "source")?;
    let source = Source::try_new(dialect, source_url, 1)?;
    let keys = source.foreign_keys().await;
    source.disconnect().await;
    keys
}

/// What every subcommand but `init` starts from: the plan, and the foreign keys it was made with.
#[derive(Debug)]
pub struct Prepared {
    /// The plan the configs and the source's foreign keys make.
    pub plan: Plan,
    /// The source's foreign keys, empty when the plan doesn't follow them or can't read them.
    pub foreign_keys: Vec<ForeignKey>,
    /// Whether the plan follows foreign keys but there was no source to read them from.
    pub foreign_keys_unread: bool,
}

/// Reads the configs, and the foreign keys of `source` unless they are turned off, and plans.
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
) -> Result<Prepared> {
    let config = Config::load(configs)?;
    let mut foreign_keys = Vec::new();
    let mut foreign_keys_unread = false;
    if follows_foreign_keys(disable_foreign_keys, config.foreign_keys) {
        match source {
            Some(source) => foreign_keys = self::foreign_keys(source).await?,
            // Only `plan` and `validate` run without a source.
            None => foreign_keys_unread = true,
        }
    }
    let plan = Plan::try_new_with_foreign_keys(config, since, &foreign_keys)?;
    Ok(Prepared {
        plan,
        foreign_keys,
        foreign_keys_unread,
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
