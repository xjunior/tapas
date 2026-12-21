//! The command line: the subcommands, and the options each one takes.

use std::env;
use std::ffi::OsString;
use std::path::PathBuf;

use crate::output::{Conflict, Create, Transaction};
use crate::sanitize::Seed;
use crate::since::Since;
use anyhow::{Result, bail};
use clap::error::ErrorKind;
use clap::{
    ArgGroup, Args as ClapArgs, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum,
};

/// Extracts a sample of a MySQL or Postgres database that keeps its references intact.
#[derive(Debug, Parser)]
#[command(
    version,
    arg_required_else_help = true,
    after_help = "Without a subcommand, tapas runs `tapas run`, so `tapas tapas.yml -o sample.sql \
                  --source URL` works as it always has. A config file named like a subcommand \
                  needs `tapas run ./plan`."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

/// What tapas does.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Extract the sample into a SQL file or another database. The default subcommand.
    Run(RunArgs),

    /// Print the tables and queries a run would use, and forecast the sample's size.
    ///
    /// Without --source it doesn't connect, and the queries are written for MySQL. With one, they
    /// are written for that database, and the plan ends with a forecast of the rows each table
    /// adds to the sample, from the source's statistics alone (MySQL and Postgres). Every number
    /// is an estimate. The schema warnings of `tapas validate --source` go to stderr.
    Plan(PlanArgs),

    /// Check that the YAML files are valid and plan without errors.
    ///
    /// It prints a summary and warnings, such as a `deps` on a table that keeps every row. Without
    /// --source it doesn't connect and needs no --since, so it suits CI. With --source it also
    /// reads the source's tables and foreign keys, never a row, and warns about a column that
    /// looks sensitive (email, phone, token, ...) with no sanitize rule, a table no sampler
    /// reaches (`limit: empty` leaves one out), a `deps` that repeats a foreign key, and a
    /// `limit: all` on a table estimated at a million rows or more. `keep` counts as a rule.
    Validate(ValidateArgs),

    /// Sanitize a database in place with the sanitize rules, or write the SQL that does.
    ///
    /// Every table the rules cover is rewritten whole, with no sampling, by UPDATE statements
    /// that make each fake from a hash of --secret and the original value, so the same value
    /// gets the same replacement in every row, table and run. It is destructive: choose
    /// --yes to run it, --dry-run to print the SQL, or --output to write it as a script.
    Sanitize(SanitizeArgs),

    /// Write a commented starter tapas.yml from the source's schema.
    ///
    /// It reads the source's catalogs, never a row, and every choice in the draft has a comment
    /// saying why. Edit the draft, then check it with `tapas validate tapas.yml --strict
    /// --source URL`.
    Init(InitArgs),
}

/// What `--debug` shows.
#[derive(Debug, Clone, Copy, PartialEq, ValueEnum)]
pub enum DebugLevel {
    /// The values in errors.
    Values,
    /// The values in errors, and every query as it finishes.
    Full,
}

/// The options that `run`, `plan` and `validate` share: what to read.
#[derive(Debug, ClapArgs)]
pub struct Shared {
    /// YAML files listing the samplers. Glob patterns work too: quote them, as in
    /// 'apps/**/tapas.yml', and tapas expands them itself.
    #[arg(required = true)]
    pub configs: Vec<String>,

    /// How far back samplers whose limit has a `since` reach, such as '2 weeks' or '3 months'.
    /// A run needs it when any limit has a `since`; `ever` keeps every row.
    #[arg(long)]
    pub since: Option<Since>,

    /// Source database, as mysql://user:password@host:port/database or
    /// postgres://user:password@host:port/database.
    #[arg(long, env = "TAPAS_SOURCE_URL", hide_env_values = true)]
    pub source: Option<String>,

    /// Follow only the `deps` and `of` the config declares, not the source's foreign keys.
    /// Overrides `foreign_keys: true` in the config.
    #[arg(long)]
    pub disable_foreign_keys: bool,

    /// Show the values in errors, such as every row of an INSERT the target refused. Those rows
    /// are as tapas writes them, so sanitized columns hold their replacements. `--debug=full` also
    /// logs every query as it finishes, with its rows and time.
    // This is what a run does with it. `plan` and `validate` say what they do: see
    // `debug_without_a_run`.
    #[arg(long, value_enum, num_args = 0..=1, require_equals = true, default_missing_value = "values")]
    pub debug: Option<DebugLevel>,
}

/// `--debug` as `plan` and `validate` describe it. They read only the source, have no target and
/// log no queries, so the level changes nothing and [`DebugLevel`]'s values aren't listed.
fn debug_without_a_run(debug: clap::Arg) -> clap::Arg {
    debug
        .help(
            "Show the values the source quotes in an error. Without it they read as <hidden>. \
             `--debug=full` does the same here: only `tapas run` logs its queries",
        )
        .hide_possible_values(true)
}

/// The option that `run` and `plan` share: how much to ask of the source.
#[derive(Debug, ClapArgs)]
pub struct PoolArgs {
    /// Most connections open to the source at once.
    #[arg(long, default_value_t = 8)]
    pub connections: usize,
}

/// The options of `tapas run`.
#[derive(Debug, ClapArgs)]
#[command(mut_arg("source", |arg| arg.required(true)))]
pub struct RunArgs {
    #[command(flatten)]
    pub shared: Shared,

    #[command(flatten)]
    pub pool: PoolArgs,

    /// SQL file to write the sample to. A path ending in .gz is gzipped as it's written.
    #[arg(
        long,
        short,
        required_unless_present = "target",
        conflicts_with = "target"
    )]
    pub output: Option<PathBuf>,

    /// Database to write the sample straight into, of the same kind as the source, as
    /// mysql://user:password@host:port/database or postgres://user:password@host:port/database.
    /// Its tables must exist, unless --create or --force-create makes them. By default each table
    /// commits as it finishes, so a failure or Ctrl+C keeps the tables already done and a re-run
    /// completes the sample. See --transaction.
    #[arg(long, env = "TAPAS_TARGET_URL", hide_env_values = true)]
    pub target: Option<String>,

    /// When --target commits. `table` commits as each table finishes, and the tables of a
    /// dependency cycle together, so a failed run keeps the tables already finished and a re-run
    /// completes the sample. `table` needs --sanitize-seed when the config has `fake` rules. It is
    /// the default, since a run-long transaction holds its locks for the whole run. `run` commits
    /// once, when the whole sample worked, and a failure leaves the target as it was.
    #[arg(long, value_enum, default_value_t = Transaction::Table, conflicts_with = "output")]
    pub transaction: Transaction,

    /// What an INSERT does with a row whose key the table already has. `skip` keeps the target's
    /// row; `update` overwrites it with the sampled one. The default is `skip` with --target, and
    /// with --output plain INSERTs that fail on a row that exists; give `skip` or `update` to make
    /// the file loadable onto rows that exist. A table with no unique key has nothing to clash
    /// with, so a re-run adds its rows again.
    #[arg(long, value_enum)]
    pub on_conflict: Option<Conflict>,

    /// Empty the tables of --target before the rows go in, so it ends up with only the sample.
    /// Only the tables the config samples, or pulls in, are emptied. With --output, the SQL file
    /// gets the TRUNCATE statements, and loading the file empties those tables.
    #[arg(long)]
    pub truncate: bool,

    /// Create the tables of --target that don't exist, as the source has them, before the rows go
    /// in, with their indexes, constraints and foreign keys, and on Postgres their triggers.
    /// Tables that exist are kept as they are, and get none of those. With --output, the SQL file
    /// gets the statements, which create only what is missing where the file is loaded.
    #[arg(long)]
    pub create: bool,

    /// Drop the tables of --target if they exist and create them again, as the source has them,
    /// before the rows go in. Everything in those tables is lost. It needs neither --create nor
    /// --truncate, and refuses both. With --output, the SQL file gets the DROP and CREATE
    /// statements, and loading the file drops those tables.
    #[arg(long, conflicts_with_all = ["create", "truncate"])]
    pub force_create: bool,

    /// Values per IN (...) list.
    #[arg(long, default_value_t = 5_000)]
    pub chunk_size: usize,

    /// Rows per INSERT statement.
    #[arg(long, default_value_t = 500)]
    pub batch_rows: usize,

    /// Stop with an error once the sample holds more rows than this, across all tables, so a
    /// runaway cycle fails fast. The error names the table with the most rows and the sampler
    /// that was running. Without it there is no cap.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    pub max_rows: Option<u64>,

    /// Any text that fake values start from. With the same seed, the same original value gets
    /// the same fake one in every run; keep it secret. Without it, each run picks its own.
    #[arg(long, env = "TAPAS_SANITIZE_SEED", hide_env_values = true)]
    pub sanitize_seed: Option<Seed>,

    /// Show a live progress screen: the total, and each table with the progress of the samplers
    /// that pull rows into it. Type to filter tables, Enter opens one. Needs a terminal. It
    /// reads only what the run already counts, so it asks the source for nothing and doesn't
    /// slow the run. The log lines wait until the screen closes.
    #[arg(long)]
    pub tui: bool,
}

/// The options of `tapas sanitize`.
#[derive(Debug, ClapArgs)]
#[command(group(
    ArgGroup::new("mode")
        .required(true)
        .multiple(false)
        .args(["yes", "dry_run", "output"])
))]
pub struct SanitizeArgs {
    /// YAML files with the `sanitize:` rules. Samplers are ignored. Glob patterns work too:
    /// quote them, as in 'apps/**/tapas.yml', and tapas expands them itself.
    #[arg(required = true)]
    pub configs: Vec<String>,

    /// Database to sanitize, as mysql://user:password@host:port/database or
    /// postgres://user:password@host:port/database. It is read for its tables, columns and keys
    /// in every mode, and changed only with --yes.
    #[arg(long, env = "TAPAS_TARGET_URL", hide_env_values = true)]
    pub target: String,

    /// Run the UPDATEs on --target. This changes its data for good.
    #[arg(long, requires = "secret")]
    pub yes: bool,

    /// Print the SQL that --yes would run to stdout, and change nothing.
    #[arg(long)]
    pub dry_run: bool,

    /// Write the SQL to a script that you run later. The script asks you to set the secret, and
    /// never holds it. A path ending in .gz is gzipped as it's written.
    #[arg(long, short)]
    pub output: Option<PathBuf>,

    /// Any text that fakes start from. The same secret gives the same fake for the same value in
    /// every row, table and run; keep it secret. It is needed to run with --yes.
    #[arg(long, env = "TAPAS_SANITIZE_SECRET", hide_env_values = true)]
    pub secret: Option<String>,

    /// When --yes commits. `run` (default) commits once, when every table worked, so a failure
    /// leaves the database as it was, but it holds its locks for the whole run. `table` commits
    /// as each table finishes, and a re-run skips the tables already done.
    #[arg(long, value_enum, default_value_t = Transaction::Run)]
    pub transaction: Transaction,

    /// Rows per UPDATE for a table with a whole-number primary key. Other tables are one UPDATE.
    #[arg(long, default_value_t = 50_000)]
    pub slice_rows: u64,

    /// Show the values the database quotes in an error, such as the key of a duplicate row.
    /// Without it they read as <hidden>.
    #[arg(long)]
    pub debug: bool,
}

impl RunArgs {
    /// What an INSERT does with a row that exists: `--on-conflict` when given, else `Skip` for a
    /// target and `Fail` (plain INSERTs) for a SQL file.
    pub fn conflict(&self) -> Conflict {
        match (self.on_conflict, &self.target) {
            (Some(conflict), _) => conflict,
            (None, Some(_)) => Conflict::Skip,
            (None, None) => Conflict::Fail,
        }
    }

    /// What happens to the target's tables before the rows go in: `--force-create` replaces
    /// them, `--create` makes the missing ones, and without either nothing is made.
    pub fn create(&self) -> Create {
        match (self.force_create, self.create) {
            (true, _) => Create::Replace,
            (false, true) => Create::Missing,
            (false, false) => Create::Never,
        }
    }
}

/// The options of `tapas plan`.
#[derive(Debug, ClapArgs)]
#[command(mut_arg("debug", debug_without_a_run))]
pub struct PlanArgs {
    #[command(flatten)]
    pub shared: Shared,

    #[command(flatten)]
    pub pool: PoolArgs,

    /// With a MySQL --source, ask the database how it would run each query that needs no values
    /// from a parent, and list the ones that scan a whole table with the optimizer's row
    /// estimate, largest first. It only plans the queries and reads no rows, so it is safe on a
    /// large database. An estimate is only an estimate.
    #[arg(long)]
    pub explain: bool,
}

/// The options of `tapas validate`.
#[derive(Debug, ClapArgs)]
#[command(mut_arg("debug", debug_without_a_run))]
pub struct ValidateArgs {
    #[command(flatten)]
    pub shared: Shared,

    /// Fail when there is any warning, so CI can hold configs to its tips.
    #[arg(long)]
    pub strict: bool,
}

/// The options of `tapas init`.
#[derive(Debug, ClapArgs)]
pub struct InitArgs {
    /// Source database, as mysql://user:password@host:port/database or
    /// postgres://user:password@host:port/database.
    #[arg(long, env = "TAPAS_SOURCE_URL", hide_env_values = true)]
    pub source: String,

    /// File to write the config to. Without it the config goes to stdout. An existing file is
    /// never overwritten unless --force is given.
    #[arg(long, short)]
    pub output: Option<PathBuf>,

    /// Overwrite --output when it already exists.
    #[arg(long, requires = "output")]
    pub force: bool,
}

impl Cli {
    /// Parses the process's arguments, or prints the usage or the error and exits.
    pub fn from_args() -> Self {
        match Self::try_from_args(env::args_os()) {
            Ok(cli) => cli,
            Err(error) => error.exit(),
        }
    }

    /// Parses `args`, the program name first, with `run` as the subcommand when none is given.
    ///
    /// # Errors
    ///
    /// Fails with what clap says when the arguments don't parse, or asks for help or the version.
    pub fn try_from_args<I, T>(args: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString>,
    {
        Self::try_from_args_with(Self::command(), args)
    }

    /// Like [`Cli::try_from_args`], with `command` describing the arguments.
    ///
    /// An explicit `--output` wins over a `TAPAS_TARGET_URL` from the environment. clap counts an
    /// environment value as given, so `run`'s `--output` conflicts with it; on a conflict the
    /// arguments are parsed again with the variable ignored. A `--target` on the command line
    /// still conflicts, and any other conflict is reported as if the variable weren't set.
    fn try_from_args_with<I, T>(command: clap::Command, args: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString>,
    {
        let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
        let args = with_default_subcommand(args);
        let matches = match command.clone().try_get_matches_from(&args) {
            Err(error) if error.kind() == ErrorKind::ArgumentConflict => command
                .mut_subcommand("run", |run| {
                    run.mut_arg("target", |target| target.env(None))
                })
                .try_get_matches_from(&args)?,
            matches => matches?,
        };
        Self::from_arg_matches(&matches).map_err(|error| error.format(&mut Self::command()))
    }
}

/// Returns `args` with `run` after the program name unless they start with a subcommand, `help`
/// or a flag of the program itself.
///
/// clap has no default subcommand, and flattening a run's options into the top level would list
/// them all in `tapas --help`.
fn with_default_subcommand(mut args: Vec<OsString>) -> Vec<OsString> {
    let Some(first) = args.get(1) else {
        return args;
    };
    let own = ["help", "-h", "--help", "-V", "--version"];
    let command = Cli::command();
    let keeps = first.to_str().is_some_and(|first| {
        own.contains(&first)
            || command
                .get_subcommands()
                .any(|subcommand| subcommand.get_name() == first)
    });
    if !keeps {
        args.insert(1, OsString::from("run"));
    }
    args
}

/// Fails if `--tui` was given and stdout is not a terminal to draw on.
pub fn check_terminal(tui: bool, is_terminal: bool) -> Result<()> {
    if tui && !is_terminal {
        bail!(
            "--tui needs a terminal, but stdout isn't one; leave --tui out to run without the screen"
        );
    }
    Ok(())
}

/// Fails if `--explain` was given without `--source`. What it needs of the source's kind is
/// `tapas plan`'s own check.
pub fn check_explain(explain: bool, source: Option<&str>) -> Result<()> {
    if explain && source.is_none() {
        bail!("--explain needs --source, since the source's optimizer does the explaining");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parses `args` after the program name, with no option read from the environment: the tests
    /// mustn't depend on the shell that runs them. tests/cli.rs covers the environment.
    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        let args = ["tapas"].into_iter().chain(args.iter().copied());
        Cli::try_from_args_with(without_env(Cli::command()), args)
    }

    /// `command` with no argument read from the environment, in it or any subcommand.
    fn without_env(command: clap::Command) -> clap::Command {
        command
            .mut_args(|arg| arg.env(None))
            .mut_subcommands(without_env)
    }

    #[test]
    fn the_unit_tests_read_nothing_from_the_environment() {
        let refused = |args: &[&str]| {
            let error = parse(args).expect_err("nothing in the environment fills the gap");
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::MissingRequiredArgument,
                "{args:?}"
            );
        };
        refused(&["run", "t.yml", "-o", "x.sql"]);
        refused(&["run", "t.yml", "--source", "x"]);
        refused(&["init"]);
        refused(&["sanitize", "t.yml", "--dry-run"]);
        refused(&["sanitize", "t.yml", "--yes", "--target", "y"]);
        let Command::Run(run) = parse(&["run", "t.yml", "--source", "x", "-o", "x.sql"])
            .expect("a run")
            .command
        else {
            panic!("run");
        };
        assert_eq!(run.sanitize_seed, None);
    }

    #[test]
    fn a_config_file_alone_is_a_run_and_options_may_come_first() -> Result<()> {
        for args in [
            &["tapas.yml", "-o", "x.sql", "--source", "mysql://h/d"][..],
            &["run", "tapas.yml", "-o", "x.sql", "--source", "mysql://h/d"][..],
            &[
                "--since",
                "2 weeks",
                "tapas.yml",
                "-o",
                "x.sql",
                "--source",
                "mysql://h/d",
            ][..],
        ] {
            let Command::Run(run) = parse(args)?.command else {
                panic!("{args:?} is a run");
            };
            assert_eq!(run.shared.configs, ["tapas.yml"]);
            assert_eq!(run.output, Some(PathBuf::from("x.sql")));
        }
        Ok(())
    }

    #[test]
    fn a_subcommand_help_and_the_version_are_left_alone() {
        let kept = |args: &[&str]| {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            with_default_subcommand(args.clone()) == args
        };
        for args in [
            &["tapas"][..],
            &["tapas", "plan", "tapas.yml"][..],
            &["tapas", "validate", "tapas.yml"][..],
            &["tapas", "init", "--source", "x"][..],
            &["tapas", "run", "tapas.yml"][..],
            &["tapas", "help", "plan"][..],
            &["tapas", "--help"][..],
            &["tapas", "-h"][..],
            &["tapas", "--version"][..],
            &["tapas", "-V"][..],
        ] {
            assert!(kept(args), "{args:?} is not a default run");
        }
        assert!(!kept(&["tapas", "plans.yml"]), "a config file is a run");
    }

    #[test]
    fn a_subcommand_is_required_after_the_default_is_filled_in() {
        let error = parse(&[]).expect_err("no arguments show the help");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
        );
    }

    const DATABASE: [&str; 2] = ["--target", "mysql://db/shop"];

    #[test]
    fn sanitize_defaults_to_one_transaction_in_slices_of_fifty_thousand() -> Result<()> {
        let mut args = vec!["sanitize", "tapas.yml", "--dry-run"];
        args.extend(DATABASE);
        let Command::Sanitize(sanitize) = parse(&args)?.command else {
            panic!("a sanitize");
        };
        assert_eq!(sanitize.configs, ["tapas.yml"]);
        assert_eq!(sanitize.transaction, Transaction::Run);
        assert_eq!(sanitize.slice_rows, 50_000);
        assert!(sanitize.dry_run && !sanitize.yes);
        assert!(!sanitize.debug, "errors keep values out by default");

        args.push("--debug");
        let Command::Sanitize(sanitize) = parse(&args)?.command else {
            panic!("a sanitize");
        };
        assert!(sanitize.debug, "--debug turns it on");
        Ok(())
    }

    #[test]
    fn sanitize_needs_one_way_to_say_what_to_do_with_the_sql() {
        let mut args = vec!["sanitize", "tapas.yml"];
        args.extend(DATABASE);
        let error = parse(&args).expect_err("no mode");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        let message = error.to_string();
        for flag in ["--yes", "--dry-run", "--output"] {
            assert!(message.contains(flag), "{message}");
        }
        for pair in [["--yes", "--dry-run"], ["--dry-run", "-o"], ["--yes", "-o"]] {
            let mut args = vec!["sanitize", "tapas.yml", "--secret", "s"];
            args.extend(DATABASE);
            args.extend(pair);
            if pair.contains(&"-o") {
                args.push("x.sql");
            }
            let error = parse(&args).expect_err("two modes");
            assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
        }
    }

    #[test]
    fn running_a_sanitize_needs_the_secret() -> Result<()> {
        let mut args = vec!["sanitize", "tapas.yml", "--yes"];
        args.extend(DATABASE);
        let error = parse(&args).expect_err("no secret");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        assert!(error.to_string().contains("--secret"), "{error}");
        args.extend(["--secret", "s3cret"]);
        parse(&args)?;
        // A script and a dry run never need it.
        let mut args = vec!["sanitize", "tapas.yml", "-o", "x.sql"];
        args.extend(DATABASE);
        parse(&args)?;
        Ok(())
    }

    #[test]
    fn every_subcommand_shares_what_it_reads() -> Result<()> {
        let source = ["--source", "mysql://db/shop"];
        for command in ["run", "plan", "validate"] {
            let mut args = vec![command, "a.yml", "b.yml", "--since", "ever"];
            args.extend(source);
            args.extend(["--disable-foreign-keys", "--debug=full"]);
            if command == "run" {
                args.extend(["-o", "x.sql"]);
            }
            let shared = match parse(&args)?.command {
                Command::Run(run) => run.shared,
                Command::Plan(plan) => plan.shared,
                Command::Validate(validate) => validate.shared,
                Command::Init(_) | Command::Sanitize(_) => {
                    panic!("{command} is neither init nor sanitize")
                }
            };
            assert_eq!(shared.configs, ["a.yml", "b.yml"], "{command}");
            assert_eq!(shared.since, Some(Since::Ever), "{command}");
            assert_eq!(
                shared.source.as_deref(),
                Some("mysql://db/shop"),
                "{command}"
            );
            assert!(shared.disable_foreign_keys, "{command}");
            assert_eq!(shared.debug, Some(DebugLevel::Full), "{command}");
        }
        Ok(())
    }

    #[test]
    fn foreign_keys_are_followed_and_errors_hide_values_unless_asked() -> Result<()> {
        let Command::Plan(plan) = parse(&["plan", "tapas.yml"])?.command else {
            panic!("plan");
        };
        assert!(
            !plan.shared.disable_foreign_keys,
            "foreign keys are on by default"
        );
        assert_eq!(plan.shared.debug, None, "errors keep values out by default");
        let Command::Plan(plan) = parse(&["plan", "tapas.yml", "--debug"])?.command else {
            panic!("plan");
        };
        assert_eq!(
            plan.shared.debug,
            Some(DebugLevel::Values),
            "--debug turns it on"
        );
        let refused = parse(&["plan", "tapas.yml", "--debug=loud"]);
        assert!(refused.is_err(), "only values and full are levels");
        Ok(())
    }

    #[test]
    fn a_run_needs_a_source_and_an_output_or_a_target() {
        assert!(
            parse(&["run", "t.yml", "-o", "x.sql"]).is_err(),
            "no source"
        );
        assert!(
            parse(&["run", "t.yml", "--source", "x"]).is_err(),
            "nowhere to write"
        );
        assert!(parse(&["run", "t.yml", "--source", "x", "-o", "x.sql"]).is_ok());
        assert!(parse(&["run", "t.yml", "--source", "x", "--target", "y"]).is_ok());
        assert!(
            parse(&[
                "run", "t.yml", "--source", "x", "-o", "x.sql", "--target", "y"
            ])
            .is_err(),
            "one place to write"
        );
    }

    #[test]
    fn plan_and_validate_need_no_source_or_output() -> Result<()> {
        assert!(matches!(
            parse(&["plan", "t.yml"])?.command,
            Command::Plan(_)
        ));
        assert!(matches!(
            parse(&["validate", "t.yml"])?.command,
            Command::Validate(_)
        ));
        Ok(())
    }

    #[test]
    fn only_a_run_takes_the_options_of_a_run() {
        for args in [
            &["plan", "t.yml", "--tui"][..],
            &["plan", "t.yml", "-o", "x.sql"][..],
            &["plan", "t.yml", "--target", "mysql://x/y"][..],
            &["plan", "t.yml", "--max-rows", "1000"][..],
            &["validate", "t.yml", "--tui"][..],
            &["validate", "t.yml", "--transaction", "table"][..],
            &["validate", "t.yml", "--connections", "2"][..],
        ] {
            let error = parse(args).expect_err("an option of another subcommand");
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::UnknownArgument,
                "{args:?}"
            );
        }
    }

    #[test]
    fn explain_and_strict_belong_to_plan_and_validate() -> Result<()> {
        let Command::Plan(plan) = parse(&["plan", "t.yml", "--explain"])?.command else {
            panic!("plan");
        };
        assert!(plan.explain);
        let Command::Plan(plan) = parse(&["plan", "t.yml"])?.command else {
            panic!("plan");
        };
        assert!(!plan.explain, "off unless asked for");
        let Command::Validate(validate) = parse(&["validate", "t.yml", "--strict"])?.command else {
            panic!("validate");
        };
        assert!(validate.strict);
        let Command::Validate(validate) = parse(&["validate", "t.yml"])?.command else {
            panic!("validate");
        };
        assert!(!validate.strict, "tips are only warnings by default");
        for args in [
            &["plan", "t.yml", "--strict"][..],
            &["validate", "t.yml", "--explain"][..],
            &["run", "t.yml", "--strict", "--source", "x", "-o", "x.sql"][..],
            &["run", "t.yml", "--plan", "--source", "x", "-o", "x.sql"][..],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
        Ok(())
    }

    #[test]
    fn explain_needs_a_source() {
        assert_eq!(
            check_explain(true, None)
                .expect_err("--explain is refused")
                .to_string(),
            "--explain needs --source, since the source's optimizer does the explaining"
        );
        assert!(check_explain(true, Some("mysql://db/shop")).is_ok());
        assert!(
            check_explain(false, None).is_ok(),
            "not asked for, not checked"
        );
    }

    #[test]
    fn tui_is_off_unless_asked_for() -> Result<()> {
        let Command::Run(run) = parse(&["t.yml", "-o", "x.sql", "--source", "x"])?.command else {
            panic!("run");
        };
        assert!(!run.tui, "a quiet run is the default");
        let Command::Run(run) = parse(&["t.yml", "-o", "x.sql", "--source", "x", "--tui"])?.command
        else {
            panic!("run");
        };
        assert!(run.tui);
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
    fn max_rows_is_a_positive_number_when_given() -> Result<()> {
        let run = ["run", "t.yml", "--source", "x", "-o", "x.sql"];
        let Command::Run(parsed) = parse(&run)?.command else {
            panic!("run");
        };
        assert_eq!(parsed.max_rows, None, "there is no cap by default");
        let Command::Run(parsed) = parse(&[&run[..], &["--max-rows", "1000"]].concat())?.command
        else {
            panic!("run");
        };
        assert_eq!(parsed.max_rows, Some(1_000));
        let error = parse(&[&run[..], &["--max-rows", "0"]].concat())
            .expect_err("a cap of 0 would stop the first row");
        assert!(error.to_string().contains("0 is not in 1.."), "{error}");
        Ok(())
    }

    #[test]
    fn a_target_commits_per_table_and_skips_conflicts_unless_told_otherwise() -> Result<()> {
        let run = [
            "t.yml",
            "--source",
            "mysql://x/y",
            "--target",
            "mysql://x/z",
        ];
        let Command::Run(parsed) = parse(&run)?.command else {
            panic!("run");
        };
        assert_eq!(
            parsed.transaction,
            Transaction::Table,
            "committing per table is the default"
        );
        assert_eq!(
            parsed.conflict(),
            Conflict::Skip,
            "a re-run skips what is there"
        );

        let Command::Run(parsed) = parse(
            &[
                &run[..],
                &["--transaction", "table", "--on-conflict", "update"],
            ]
            .concat(),
        )?
        .command
        else {
            panic!("run");
        };
        assert_eq!(parsed.transaction, Transaction::Table);
        assert_eq!(parsed.conflict(), Conflict::Update);

        let Command::Run(parsed) = parse(&[&run[..], &["--transaction", "run"]].concat())?.command
        else {
            panic!("run");
        };
        assert_eq!(
            parsed.transaction,
            Transaction::Run,
            "one transaction is still there to ask for"
        );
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
            let refused = parse(&[
                "t.yml",
                "--source",
                "x",
                "--target",
                "mysql://x/y",
                flag,
                value,
            ]);
            assert!(refused.is_err(), "{flag} {value} is not a choice");
        }
    }

    #[test]
    fn transaction_needs_a_target() {
        let refused = parse(&[
            "t.yml",
            "-o",
            "out.sql",
            "--source",
            "x",
            "--transaction=table",
        ]);
        assert!(
            refused.is_err(),
            "--transaction means nothing for a SQL file"
        );
    }

    #[test]
    fn a_sql_file_has_plain_inserts_unless_on_conflict_asks_for_more() -> Result<()> {
        let file = ["t.yml", "-o", "out.sql", "--source", "x"];
        let Command::Run(parsed) = parse(&file)?.command else {
            panic!("run");
        };
        assert_eq!(parsed.conflict(), Conflict::Fail, "a file isn't loaded yet");

        for (value, expected) in [("skip", Conflict::Skip), ("update", Conflict::Update)] {
            let Command::Run(parsed) =
                parse(&[&file[..], &["--on-conflict", value]].concat())?.command
            else {
                panic!("run");
            };
            assert_eq!(
                parsed.conflict(),
                expected,
                "--on-conflict {value} with a file"
            );
        }
        Ok(())
    }

    #[test]
    fn init_takes_a_source_an_output_and_force() -> Result<()> {
        let Command::Init(init) = parse(&["init", "--source", "mysql://h/d"])?.command else {
            panic!("`init` is a subcommand, not a config file");
        };
        assert_eq!(init.source, "mysql://h/d");
        assert_eq!(init.output, None, "no -o writes to stdout");
        assert!(!init.force);

        let Command::Init(init) = parse(&[
            "init",
            "--source",
            "mysql://h/d",
            "-o",
            "tapas.yml",
            "--force",
        ])?
        .command
        else {
            panic!("`init` is a subcommand");
        };
        assert_eq!(init.output, Some(PathBuf::from("tapas.yml")));
        assert!(init.force);
        Ok(())
    }

    #[test]
    fn a_config_named_like_init_is_still_a_config_file_with_a_suffix() -> Result<()> {
        let Command::Plan(plan) = parse(&["plan", "init.yml"])?.command else {
            panic!("plan");
        };
        assert_eq!(plan.shared.configs, ["init.yml"]);
        Ok(())
    }
}
