//! The `tapas` command line.

use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::time::Instant;

use anyhow::Context;
use anyhow::{Result, bail};
use clap::{Args as ClapArgs, Parser, Subcommand, ValueEnum};
use tapas::output::{Conflict, Transaction};
use tapas::sanitize::Seed;
use tapas::sql::Dialect;
use tapas::{Config, Options, Output, Plan, Since};

/// Extracts a sample of a MySQL or Postgres database that keeps its references intact.
///
/// `tapas init --source URL` drafts a starter config from the source's schema.
#[derive(Debug, Parser)]
#[command(
    version,
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true
)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,

    /// YAML files listing the samplers. Glob patterns work too: quote them, as in
    /// 'apps/**/tapas.yml', and tapas expands them itself.
    #[arg(required = true)]
    configs: Vec<String>,

    /// How far back samplers whose limit has a `since` reach, such as '2 weeks' or '3 months'.
    /// Required when any limit has a `since`; `ever` keeps every row.
    #[arg(long)]
    since: Option<Since>,

    /// Print the tables and queries tapas would run. Without --source it doesn't connect, and the
    /// queries are written for MySQL. With one, they are written for that database, and the plan
    /// ends with a forecast of the rows each table adds to the sample, from the source's
    /// statistics alone (MySQL and Postgres). Every number is an estimate.
    #[arg(long)]
    plan: bool,

    /// With --plan and a MySQL --source, ask the database how it would run each query that needs
    /// no values from a parent, and list the ones that scan a whole table with the optimizer's
    /// row estimate, largest first. It only plans the queries and reads no rows, so it is safe on
    /// a large database. An estimate is only an estimate.
    #[arg(long)]
    explain: bool,

    /// Check that the YAML files are valid and plan without errors, then exit. It prints a summary
    /// and warnings, such as a `deps` on a table that keeps every row. Without --source it doesn't
    /// connect and needs no --since, so it suits CI. With --source it also reads the source's
    /// tables and foreign keys, never a row, and warns about a column that looks sensitive (email,
    /// phone, token, ...) with no sanitize rule, a table no sampler reaches (`limit: empty` leaves one out), a `deps` that repeats
    /// a foreign key, and a `limit: all` on a table estimated at a million rows or more. `keep`
    /// counts as a rule. --plan --source gives the same warnings.
    #[arg(long, conflicts_with = "plan")]
    validate: bool,

    /// With --validate, fail when it has any warning, so CI can hold configs to its tips.
    #[arg(long)]
    strict: bool,

    /// Source database, as mysql://user:password@host:port/database or
    /// postgres://user:password@host:port/database.
    #[arg(
        long,
        env = "TAPAS_SOURCE_URL",
        hide_env_values = true,
        required_unless_present_any = ["plan", "validate"]
    )]
    source: Option<String>,

    /// SQL file to write the sample to. A path ending in .gz is gzipped as it's written.
    #[arg(long, short, required_unless_present_any = ["plan", "validate", "target"], conflicts_with = "target")]
    output: Option<PathBuf>,

    /// Database to write the sample straight into, of the same kind as the source, as
    /// mysql://user:password@host:port/database or postgres://user:password@host:port/database.
    /// Its tables must exist. By default everything goes in one transaction, committed only if
    /// the whole sample worked; a failure or Ctrl+C rolls it back. See --transaction.
    #[arg(long, env = "TAPAS_TARGET_URL", hide_env_values = true)]
    target: Option<String>,

    /// When --target commits. `run` commits once, when the whole sample worked. `table` commits as
    /// each table finishes, and the tables of a dependency cycle together, so a failed run keeps
    /// the tables already finished and a re-run completes the sample. Needs --sanitize-seed when
    /// the config has `fake` rules.
    #[arg(long, value_enum, default_value_t = Transaction::Run, conflicts_with = "output")]
    transaction: Transaction,

    /// What --target does with a row whose key the table already has. `skip` keeps the target's
    /// row; `update` overwrites it with the sampled one. A table with no unique key has nothing to
    /// clash with, so a re-run adds its rows again.
    #[arg(long, value_enum, default_value_t = Conflict::Skip, conflicts_with = "output")]
    on_conflict: Conflict,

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

    /// Show a live progress screen: the total, and each table with the progress of the samplers
    /// that pull rows into it. Type to filter tables, Enter opens one. Needs a terminal. It
    /// reads only what the run already counts, so it asks the source for nothing and doesn't
    /// slow the run. The log lines wait until the screen closes.
    #[arg(long, conflicts_with_all = ["plan", "validate"])]
    tui: bool,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Write a commented starter tapas.yml from the source's schema.
    ///
    /// It reads the source's catalogs, never a row, and every choice in the draft has a comment
    /// saying why. Edit the draft, then check it with `tapas tapas.yml --validate --strict
    /// --source URL`.
    Init(InitArgs),
}

#[derive(Debug, ClapArgs)]
struct InitArgs {
    /// Source database, as mysql://user:password@host:port/database or
    /// postgres://user:password@host:port/database.
    #[arg(long, env = "TAPAS_SOURCE_URL", hide_env_values = true)]
    source: String,

    /// File to write the config to. Without it the config goes to stdout. An existing file is
    /// never overwritten unless --force is given.
    #[arg(long, short)]
    output: Option<PathBuf>,

    /// Overwrite --output when it already exists.
    #[arg(long, requires = "output")]
    force: bool,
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

/// Fails if `--tui` was given and stdout is not a terminal to draw on.
fn check_terminal(tui: bool, is_terminal: bool) -> Result<()> {
    if tui && !is_terminal {
        bail!(
            "--tui needs a terminal, but stdout isn't one; leave --tui out to run without the screen"
        );
    }
    Ok(())
}

/// Fails if `--explain` was given without what it needs: `--plan`, and a MySQL `--source`.
fn check_explain(explain: bool, plan: bool, source: Option<&str>) -> Result<()> {
    if !explain {
        return Ok(());
    }
    if !plan {
        bail!("--explain needs --plan; it adds to the plan's output, and a run doesn't use it");
    }
    let Some(source) = source else {
        bail!("--explain needs --source, since the source's optimizer does the explaining");
    };
    if Dialect::from_url(source) == Some(Dialect::Postgres) {
        bail!("--explain works with a MySQL source only, not Postgres");
    }
    Ok(())
}

/// Fails if `--strict` was given without `--validate`, which is all it applies to.
fn check_strict(strict: bool, validate: bool) -> Result<()> {
    if strict && !validate {
        bail!("--strict needs --validate; it has nothing to fail otherwise");
    }
    Ok(())
}

/// Prints each of `tips` to stderr as a warning.
fn print_warnings(tips: &[String]) {
    for tip in tips {
        eprintln!("warning: {tip}");
    }
}

/// Returns the error that `--strict` raises for `warnings` warnings, or `None` when there are none.
#[must_use]
fn strict_error(warnings: usize) -> Option<String> {
    match warnings {
        0 => None,
        1 => Some("--strict: 1 warning found".to_string()),
        count => Some(format!("--strict: {count} warnings found")),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    if let Some(Command::Init(init)) = &args.command {
        let tables = tapas::init_config(&init.source, init.output.as_deref(), init.force).await?;
        if let Some(path) = &init.output {
            eprintln!(
                "wrote {} ({tables} tables). Review it, then check it with:\n  tapas {} --validate \
                 --strict --source URL",
                path.display(),
                path.display()
            );
        }
        return Ok(());
    }
    // Before anything is read or connected to, so a refused run costs nothing.
    check_terminal(args.tui, io::stdout().is_terminal())?;
    check_strict(args.strict, args.validate)?;
    check_explain(args.explain, args.plan, args.source.as_deref())?;
    let started = Instant::now();

    let config = Config::load(&args.configs)?;
    let mut foreign_keys = Vec::new();
    let mut unread = false;
    if follows_foreign_keys(args.disable_foreign_keys, config.foreign_keys) {
        match args.source.as_deref() {
            Some(source) => foreign_keys = tapas::foreign_keys(source).await?,
            // Only --plan and --validate run without a source.
            None => unread = true,
        }
    }
    let plan = Plan::try_new_with_foreign_keys(config, args.since, &foreign_keys)?;
    if args.validate {
        let mut tips = plan.warnings();
        if let Some(source) = args.source.as_deref() {
            tips.extend(tapas::lint_source(&plan, source, &foreign_keys).await?);
        }
        print_warnings(&tips);
        if args.strict
            && let Some(error) = strict_error(tips.len())
        {
            bail!(error);
        }
        println!(
            "valid: {} tables, {} samplers",
            plan.tables.len(),
            plan.samplers.len()
        );
        return Ok(());
    }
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
        if args.explain {
            let source = args.source.as_deref().expect("--explain needs --source");
            println!();
            print!("{}", tapas::explain(&plan, source, args.connections).await?);
        }
        if let Some(source) = args.source.as_deref() {
            println!();
            print!(
                "{}",
                tapas::forecast(&plan, source, args.connections).await?
            );
            print_warnings(&tapas::lint_source(&plan, source, &foreign_keys).await?);
        }
        return Ok(());
    }

    let Some(source) = args.source else {
        unreachable!("clap requires --source without --plan or --validate");
    };
    let output = match (args.output, args.target) {
        (Some(path), _) => Output::File(path),
        (None, Some(url)) => Output::Database(url),
        (None, None) => {
            unreachable!("clap requires --output or --target without --plan or --validate")
        }
    };
    let options = Options {
        chunk_size: args.chunk_size.max(1),
        batch_rows: args.batch_rows.max(1),
        sanitize_seed: args.sanitize_seed,
        debug: args.debug.is_some(),
        log_queries: args.debug == Some(DebugLevel::Full),
        max_rows: args.max_rows,
        on_conflict: args.on_conflict,
        transaction: args.transaction,
    };
    let rows = if args.tui {
        tapas::run_with_tui(plan, &source, args.connections, &output, options).await?
    } else {
        tapas::run(plan, &source, args.connections, &output, options).await?
    };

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
    fn explain_needs_a_plan_and_a_mysql_source() {
        let refused = |plan, source| {
            check_explain(true, plan, source)
                .expect_err("--explain is refused")
                .to_string()
        };

        assert_eq!(
            refused(false, Some("mysql://db/shop")),
            "--explain needs --plan; it adds to the plan's output, and a run doesn't use it"
        );
        assert_eq!(
            refused(true, None),
            "--explain needs --source, since the source's optimizer does the explaining"
        );
        assert_eq!(
            refused(true, Some("postgres://db/shop")),
            "--explain works with a MySQL source only, not Postgres"
        );
    }

    #[test]
    fn explain_is_accepted_with_a_plan_and_a_mysql_source_and_otherwise_unasked() {
        assert!(check_explain(true, true, Some("mysql://db/shop")).is_ok());
        assert!(
            check_explain(false, false, None).is_ok(),
            "not asked for, not checked"
        );
        assert!(check_explain(false, true, Some("postgres://db/shop")).is_ok());
    }

    #[test]
    fn tui_is_off_unless_asked_for_and_never_with_plan() -> Result<()> {
        let args = Args::try_parse_from(["tapas", "tapas.yml", "--plan"])?;
        assert!(!args.tui, "a quiet run is the default");
        let args = Args::try_parse_from([
            "tapas",
            "tapas.yml",
            "-o",
            "out.sql",
            "--source",
            "x",
            "--tui",
        ])?;
        assert!(args.tui);
        let refused = Args::try_parse_from(["tapas", "tapas.yml", "--plan", "--tui"]);
        assert!(refused.is_err(), "--plan runs nothing to show");
        Ok(())
    }

    #[test]
    fn tui_needs_a_terminal_to_draw_on() {
        assert!(
            check_terminal(false, false).is_ok(),
            "without --tui nothing is drawn"
        );
        assert!(check_terminal(true, true).is_ok());
        let error = check_terminal(true, false).expect_err("a pipe can't show a screen");
        assert_eq!(
            error.to_string(),
            "--tui needs a terminal, but stdout isn't one; leave --tui out to run without the screen"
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

    #[test]
    fn validate_needs_no_source_or_output_and_runs_nothing_else() -> Result<()> {
        let args = Args::try_parse_from(["tapas", "tapas.yml", "--validate"])?;
        assert!(args.validate);
        for other in ["--plan", "--tui"] {
            let refused = Args::try_parse_from(["tapas", "tapas.yml", "--validate", other]);
            assert!(refused.is_err(), "--validate conflicts with {other}");
        }
        Ok(())
    }

    #[test]
    fn validate_takes_a_source_to_check_its_schema() -> Result<()> {
        let args = Args::try_parse_from([
            "tapas",
            "tapas.yml",
            "--validate",
            "--source",
            "mysql://db/shop",
        ])?;
        assert!(args.validate);
        assert_eq!(args.source.as_deref(), Some("mysql://db/shop"));
        Ok(())
    }

    #[test]
    fn strict_is_off_unless_asked_for() -> Result<()> {
        let args = Args::try_parse_from(["tapas", "tapas.yml", "--validate"])?;
        assert!(!args.strict, "tips are only warnings by default");
        let args = Args::try_parse_from(["tapas", "tapas.yml", "--validate", "--strict"])?;
        assert!(args.strict);
        Ok(())
    }

    #[test]
    fn strict_needs_validate() {
        assert!(check_strict(false, false).is_ok());
        assert!(check_strict(true, true).is_ok());
        let error = check_strict(true, false).expect_err("nothing to fail without --validate");
        assert_eq!(
            error.to_string(),
            "--strict needs --validate; it has nothing to fail otherwise"
        );
    }

    #[test]
    fn strict_counts_the_warnings() {
        assert_eq!(strict_error(0), None);
        assert_eq!(
            strict_error(1).as_deref(),
            Some("--strict: 1 warning found")
        );
        assert_eq!(
            strict_error(3).as_deref(),
            Some("--strict: 3 warnings found")
        );
    }

    #[test]
    fn a_target_runs_in_one_transaction_and_skips_conflicts_unless_told_otherwise() -> Result<()> {
        let args = Args::try_parse_from(["tapas", "tapas.yml", "--plan"])?;
        assert_eq!(
            args.transaction,
            Transaction::Run,
            "one transaction is the default"
        );
        assert_eq!(
            args.on_conflict,
            Conflict::Skip,
            "a re-run skips what is there"
        );

        let args = Args::try_parse_from([
            "tapas",
            "tapas.yml",
            "--source",
            "mysql://x/y",
            "--target",
            "mysql://x/z",
            "--transaction",
            "table",
            "--on-conflict",
            "update",
        ])?;
        assert_eq!(args.transaction, Transaction::Table);
        assert_eq!(args.on_conflict, Conflict::Update);
        Ok(())
    }

    #[test]
    fn transaction_and_on_conflict_take_only_their_own_values() {
        for (flag, value) in [
            ("--transaction", "cycle"),
            ("--transaction", "rows"),
            ("--on-conflict", "fail"),
            ("--on-conflict", "ignore"),
        ] {
            let refused = Args::try_parse_from([
                "tapas",
                "tapas.yml",
                "--target",
                "mysql://x/y",
                flag,
                value,
            ]);
            assert!(refused.is_err(), "{flag} {value} is not a choice");
        }
    }

    #[test]
    fn transaction_and_on_conflict_need_a_target() {
        for flag in ["--transaction=table", "--on-conflict=update"] {
            let refused = Args::try_parse_from([
                "tapas",
                "tapas.yml",
                "-o",
                "out.sql",
                "--source",
                "x",
                flag,
            ]);
            assert!(refused.is_err(), "{flag} means nothing for a SQL file");
        }
    }

    #[test]
    fn init_takes_a_source_an_output_and_force() -> Result<()> {
        let args = Args::try_parse_from(["tapas", "init", "--source", "mysql://h/d"])?;
        let Some(Command::Init(init)) = args.command else {
            panic!("`init` is a subcommand, not a config file");
        };
        assert_eq!(init.source, "mysql://h/d");
        assert_eq!(init.output, None, "no -o writes to stdout");
        assert!(!init.force);

        let args = Args::try_parse_from([
            "tapas",
            "init",
            "--source",
            "mysql://h/d",
            "-o",
            "tapas.yml",
            "--force",
        ])?;
        let Some(Command::Init(init)) = args.command else {
            panic!("`init` is a subcommand");
        };
        assert_eq!(init.output, Some(PathBuf::from("tapas.yml")));
        assert!(init.force);
        Ok(())
    }

    #[test]
    fn a_config_file_is_still_a_config_file() -> Result<()> {
        let args = Args::try_parse_from(["tapas", "init.yml", "--plan"])?;
        assert!(args.command.is_none());
        assert_eq!(args.configs, ["init.yml"]);
        Ok(())
    }
}
