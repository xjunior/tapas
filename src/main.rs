//! The `tapas` command line.

use std::path::PathBuf;
use std::time::Instant;

use anyhow::Context;
use anyhow::Result;
use clap::{Parser, ValueEnum};
use tapas::sanitize::Seed;
use tapas::sql::Dialect;
use tapas::{Config, Options, Output, Plan, Since};

/// Extracts a sample of a MySQL or Postgres database that keeps its references intact.
#[derive(Debug, Parser)]
#[command(version)]
struct Args {
    /// YAML files listing the samplers. Glob patterns work too: quote them, as in
    /// 'apps/**/tapas.yml', and tapas expands them itself.
    #[arg(required = true)]
    configs: Vec<String>,

    /// How far back samplers whose limit has a `since` reach, such as '2 weeks' or '3 months'.
    /// Required when any limit has a `since`; `ever` keeps every row.
    #[arg(long)]
    since: Option<Since>,

    /// Print the tables and queries tapas would run, without connecting. The queries are written
    /// for the --source database, or for MySQL without one.
    #[arg(long)]
    plan: bool,

    /// Source database, as mysql://user:password@host:port/database or
    /// postgres://user:password@host:port/database.
    #[arg(
        long,
        env = "TAPAS_SOURCE_URL",
        hide_env_values = true,
        required_unless_present = "plan"
    )]
    source: Option<String>,

    /// SQL file to write the sample to. A path ending in .gz is gzipped as it's written.
    #[arg(long, short, required_unless_present_any = ["plan", "target"], conflicts_with = "target")]
    output: Option<PathBuf>,

    /// Database to write the sample straight into, of the same kind as the source, as
    /// mysql://user:password@host:port/database or postgres://user:password@host:port/database.
    /// Its tables must exist. Everything goes in one transaction, committed only if the whole
    /// sample worked; a failure or Ctrl+C rolls it back.
    #[arg(long, env = "TAPAS_TARGET_URL", hide_env_values = true)]
    target: Option<String>,

    /// Most connections open to the source at once.
    #[arg(long, default_value_t = 8)]
    connections: usize,

    /// Values per IN (...) list.
    #[arg(long, default_value_t = 5_000)]
    chunk_size: usize,

    /// Rows per INSERT statement.
    #[arg(long, default_value_t = 500)]
    batch_rows: usize,

    /// Stop with an error once the sample holds more rows than this, across all tables, so a
    /// runaway cycle fails fast. The error names the table with the most rows and the sampler
    /// that was running. Without it there is no cap.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    max_rows: Option<u64>,

    /// Any text that fake values start from. With the same seed, the same original value gets
    /// the same fake one in every run; keep it secret. Without it, each run picks its own.
    #[arg(long, env = "TAPAS_SANITIZE_SEED", hide_env_values = true)]
    sanitize_seed: Option<Seed>,

    /// Follow only the `deps` and `of` the config declares, not the source's foreign keys.
    /// Overrides `foreign_keys: true` in the config.
    #[arg(long)]
    disable_foreign_keys: bool,

    /// Show the values in errors, such as every row of an INSERT the target refused. Those rows
    /// are as tapas writes them, so sanitized columns hold their replacements. `--debug=full` also
    /// logs every query as it finishes, with its rows and time.
    #[arg(long, value_enum, num_args = 0..=1, require_equals = true, default_missing_value = "values")]
    debug: Option<DebugLevel>,
}

/// What `--debug` shows.
#[derive(Debug, Clone, Copy, PartialEq, ValueEnum)]
enum DebugLevel {
    /// The values in errors.
    Values,
    /// The values in errors, and every query as it finishes.
    Full,
}

/// Returns whether to follow the source's foreign keys: always, unless the command line or the
/// config turns it off.
#[must_use]
fn follows_foreign_keys(disabled: bool, config: Option<bool>) -> bool {
    !disabled && config.unwrap_or(true)
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let started = Instant::now();

    let config = Config::load(&args.configs)?;
    let mut foreign_keys = Vec::new();
    let mut unread = false;
    if follows_foreign_keys(args.disable_foreign_keys, config.foreign_keys) {
        match args.source.as_deref() {
            Some(source) => foreign_keys = tapas::foreign_keys(source).await?,
            // Only --plan runs without a source.
            None => unread = true,
        }
    }
    let plan = Plan::try_new_with_foreign_keys(config, args.since, &foreign_keys)?;
    if args.plan {
        let dialect = match args.source.as_deref() {
            Some(url) => Dialect::from_url(url)
                .context("--source must start with mysql:// or postgres://")?,
            None => Dialect::MySql,
        };
        if unread {
            println!("foreign keys: not read, since --source wasn't given");
        }
        print!("{}", plan.describe(dialect));
        return Ok(());
    }

    let Some(source) = args.source else {
        unreachable!("clap requires --source without --plan");
    };
    let output = match (args.output, args.target) {
        (Some(path), _) => Output::File(path),
        (None, Some(url)) => Output::Database(url),
        (None, None) => unreachable!("clap requires --output or --target without --plan"),
    };
    let options = Options {
        chunk_size: args.chunk_size.max(1),
        batch_rows: args.batch_rows.max(1),
        sanitize_seed: args.sanitize_seed,
        debug: args.debug.is_some(),
        log_queries: args.debug == Some(DebugLevel::Full),
        max_rows: args.max_rows,
    };
    let rows = tapas::run(plan, &source, args.connections, &output, options).await?;

    let total: u64 = rows.values().sum();
    eprintln!();
    for (table, count) in &rows {
        eprintln!("{count:>12}  {table}");
    }
    eprintln!(
        "{total:>12}  rows in {:.2}s -> {output}",
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreign_keys_are_followed_unless_disabled() -> Result<()> {
        let args = Args::try_parse_from(["tapas", "tapas.yml", "--plan"])?;
        assert!(!args.disable_foreign_keys, "foreign keys are on by default");
        let args =
            Args::try_parse_from(["tapas", "tapas.yml", "--plan", "--disable-foreign-keys"])?;
        assert!(args.disable_foreign_keys);
        Ok(())
    }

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

    #[test]
    fn debug_is_off_unless_asked_for() -> Result<()> {
        let args = Args::try_parse_from(["tapas", "tapas.yml", "--plan"])?;
        assert_eq!(args.debug, None, "errors keep values out by default");
        let args = Args::try_parse_from(["tapas", "tapas.yml", "--plan", "--debug"])?;
        assert_eq!(args.debug, Some(DebugLevel::Values), "--debug turns it on");
        Ok(())
    }

    #[test]
    fn debug_full_also_logs_every_query() -> Result<()> {
        let args = Args::try_parse_from(["tapas", "tapas.yml", "--plan", "--debug=full"])?;
        assert_eq!(args.debug, Some(DebugLevel::Full));
        let args = Args::try_parse_from(["tapas", "tapas.yml", "--plan", "--debug=values"])?;
        assert_eq!(args.debug, Some(DebugLevel::Values));
        let refused = Args::try_parse_from(["tapas", "tapas.yml", "--plan", "--debug=loud"]);
        assert!(refused.is_err(), "only values and full are levels");
        Ok(())
    }

    #[test]
    fn max_rows_is_a_positive_number_when_given() -> Result<()> {
        let args = Args::try_parse_from(["tapas", "tapas.yml", "--plan"])?;
        assert_eq!(args.max_rows, None, "there is no cap by default");
        let args = Args::try_parse_from(["tapas", "tapas.yml", "--plan", "--max-rows", "1000"])?;
        assert_eq!(args.max_rows, Some(1_000));
        let error = Args::try_parse_from(["tapas", "tapas.yml", "--plan", "--max-rows", "0"])
            .expect_err("a cap of 0 would stop the first row");
        assert!(error.to_string().contains("0 is not in 1.."), "{error}");
        Ok(())
    }
}
