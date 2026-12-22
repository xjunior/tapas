//! What the command line refuses before it reads a config or connects to anything.

use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use std::{env, fs, io};

/// The built `tapas` binary, with none of the URLs, secret or seed it reads from the environment,
/// so a developer's shell can't change what a test sees. A test that needs one sets it.
///
/// nextest sets `CARGO_BIN_EXE_tapas` at run time, remapped to where an unpacked archive put the
/// binary; `env!` is fixed at build time and points at the machine that built the archive.
fn tapas_command() -> Command {
    let binary = match env::var_os("CARGO_BIN_EXE_tapas") {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(env!("CARGO_BIN_EXE_tapas")),
    };
    let mut command = Command::new(binary);
    for name in [
        "TAPAS_SOURCE_URL",
        "TAPAS_TARGET_URL",
        "TAPAS_SANITIZE_SECRET",
        "TAPAS_SANITIZE_SEED",
    ] {
        command.env_remove(name);
    }
    command
}

#[test]
fn tui_is_refused_without_a_terminal_before_anything_else_happens() {
    // The config doesn't exist and nothing listens on the source, so any other error would mean
    // tapas got past the terminal check.
    let output = tapas_command()
        .args([
            "no-such-config.yml",
            "--source",
            "mysql://127.0.0.1:1/shop",
            "-o",
            "never-written.sql",
            "--tui",
        ])
        .output()
        .expect("the tapas binary runs");

    assert!(!output.status.success(), "a refused run fails");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        stderr.trim(),
        "Error: --tui needs a terminal, but stdout isn't one; leave --tui out to run without the \
         screen"
    );
}

/// Runs `tapas validate` on a config with the given text and returns the finished process.
fn validate(name: &str, yaml: &str) -> std::process::Output {
    validate_with(name, yaml, &[])
}

/// Like [`validate`], with `extra` options after the config.
fn validate_with(name: &str, yaml: &str, extra: &[&str]) -> std::process::Output {
    // Made at run time: CI runs an unpacked archive, where a build-time path may not exist.
    let dir = env::temp_dir().join("tapas-cli-tests");
    fs::create_dir_all(&dir).expect("the scratch directory is made");
    let path = dir.join(name);
    fs::write(&path, yaml).expect("the scratch config is written");
    tapas_command()
        .arg("validate")
        .arg(&path)
        .args(extra)
        .output()
        .expect("the tapas binary runs")
}

#[test]
fn validate_accepts_a_good_config_without_a_source_or_since() {
    // The sampler has a `since` and no --since is given: a run would refuse, validating doesn't.
    let output = validate(
        "validate-good.yml",
        "samplers:\n  - table: orders\n    limit: { since: created_at }\n",
    );

    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "valid: 1 tables, 1 samplers"
    );
}

#[test]
fn validate_fails_on_a_bad_config_with_the_usual_message() {
    let output = validate(
        "validate-bad.yml",
        "samplers:\n  - table: orders\n    colour: red\n",
    );

    assert!(!output.status.success(), "a bad config fails the run");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unknown field `colour`"), "{stderr}");
    assert!(output.stdout.is_empty(), "nothing is reported as valid");
}

#[test]
fn validate_prints_tips_to_stderr_and_still_succeeds() {
    let output = validate(
        "validate-tips.yml",
        "samplers:\n  - table: countries\n    limit: all\n  - table: users\n    limit: 10\n    deps:\n      \
         country_id: countries.id\n",
    );

    assert!(output.status.success(), "a tip is not an error: {output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "valid: 2 tables, 2 samplers"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with("warning: ") && stderr.contains("deps users.country_id -> countries.id"),
        "{stderr}"
    );
}

const WITH_TIP: &str = "samplers:\n  - table: countries\n    limit: all\n  - table: users\n    limit: 10\n    \
                        deps:\n      country_id: countries.id\n";

#[test]
fn strict_fails_on_a_tip_after_printing_it() {
    let output = validate_with("validate-strict-tip.yml", WITH_TIP, &["--strict"]);

    assert!(!output.status.success(), "--strict makes a tip an error");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with("warning: "),
        "the tip is still shown: {stderr}"
    );
    assert!(
        stderr
            .trim_end()
            .ends_with("Error: --strict: 1 warning found"),
        "{stderr}"
    );
    assert!(
        output.stdout.is_empty(),
        "a refused config isn't reported as valid"
    );
}

#[test]
fn strict_accepts_a_config_without_tips() {
    let output = validate_with(
        "validate-strict-tidy.yml",
        "samplers:\n  - table: orders\n    limit: all\n",
        &["--strict"],
    );

    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "valid: 1 tables, 1 samplers"
    );
}

/// Runs `tapas` with `args` and returns what it printed to stderr and whether it succeeded.
fn refused(args: &[&str]) -> (bool, String) {
    let output = tapas_command()
        .args(args)
        .output()
        .expect("the tapas binary runs");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).trim().to_string(),
    )
}

#[test]
fn explain_is_refused_before_anything_is_read_without_a_source_or_mysql() {
    // The config doesn't exist and nothing listens on the source, so any other error would mean
    // tapas got past the check.
    let cases: [(&[&str], &str); 2] = [
        (
            &["plan", "no-such-config.yml", "--explain"],
            "Error: --explain needs --source, since the source's optimizer does the explaining",
        ),
        (
            &[
                "plan",
                "no-such-config.yml",
                "--explain",
                "--source",
                "postgres://127.0.0.1:1/shop",
            ],
            "Error: --explain works with a MySQL source only, not Postgres",
        ),
    ];
    for (args, message) in cases {
        let (succeeded, stderr) = refused(args);
        assert!(!succeeded, "{args:?} is refused");
        assert_eq!(stderr, message, "{args:?}");
    }
}

#[test]
fn plan_without_a_source_prints_no_forecast_and_says_it_read_no_foreign_keys() {
    const USERS: &str = "samplers:\n  - table: users\n    limit: 10\n";
    let note = "foreign keys: not read, since --source wasn't given";
    let plan = |name: &str, yaml: &str, args: &[&str]| {
        let config = env::temp_dir().join(format!("tapas-cli-{name}-{}.yml", std::process::id()));
        fs::write(&config, yaml).expect("writes a config");
        let output = tapas_command()
            .arg("plan")
            .arg(&config)
            .args(args)
            .output()
            .expect("the tapas binary runs");
        fs::remove_file(&config).expect("removes the config");
        assert!(output.status.success(), "{output:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    };

    let stdout = plan("forecast", USERS, &[]);
    assert!(stdout.contains("users"), "the plan is printed: {stdout}");
    assert!(
        !stdout.contains("forecast:"),
        "nothing to estimate from: {stdout}"
    );
    assert!(
        stdout.starts_with(note),
        "following is the default: {stdout}"
    );

    let stdout = plan("fk-flag", USERS, &["--disable-foreign-keys"]);
    assert!(!stdout.contains(note), "nothing to read: {stdout}");

    let stdout = plan("fk-yaml", &format!("foreign_keys: false\n{USERS}"), &[]);
    assert!(
        !stdout.contains(note),
        "the config turns it off too: {stdout}"
    );
}

#[test]
fn a_reader_that_closes_stdout_early_ends_the_command_quietly() {
    let config = env::temp_dir().join(format!("tapas-cli-closed-{}.yml", std::process::id()));
    fs::write(&config, "samplers:\n  - table: users\n    limit: 10\n").expect("writes a config");
    for command in ["plan", "validate"] {
        // As `tapas plan | head -1` leaves it once head has its line.
        let (reader, writer) = io::pipe().expect("opens a pipe");
        drop(reader);
        let output = tapas_command()
            .arg(command)
            .arg(&config)
            .stdout(writer)
            .output()
            .expect("the tapas binary runs");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && !stderr.contains("panicked"),
            "{command} stops quietly once nobody reads: {:?} {stderr}",
            output.status
        );
    }
    fs::remove_file(&config).expect("removes the config");
}

#[test]
fn plan_refuses_a_source_of_another_kind_the_same_way_with_foreign_keys_off() {
    let config = env::temp_dir().join(format!("tapas-cli-scheme-{}.yml", std::process::id()));
    fs::write(&config, "samplers:\n  - table: users\n    limit: 10\n").expect("writes a config");
    let config_arg = config.to_str().expect("the path is UTF-8");

    for extra in [&[][..], &["--disable-foreign-keys"][..]] {
        let mut args = vec!["plan", config_arg, "--source", "http://127.0.0.1:1/shop"];
        args.extend_from_slice(extra);
        let (succeeded, stderr) = refused(&args);
        assert!(!succeeded, "{args:?} is refused");
        assert_eq!(
            stderr, "Error: the source URL must start with mysql:// or postgres://",
            "{args:?}"
        );
    }
    fs::remove_file(&config).expect("removes the config");
}

#[test]
fn init_needs_a_source() {
    let (succeeded, stderr) = refused(&["init"]);
    assert!(!succeeded, "init has nothing to read without a source");
    assert!(
        stderr.contains("the following required arguments were not provided")
            && stderr.contains("Usage: tapas init --source <SOURCE>"),
        "{stderr}"
    );
}

#[test]
fn init_refuses_an_existing_file_before_it_connects_unless_forced() {
    let dir = env::temp_dir().join("tapas-cli-tests");
    fs::create_dir_all(&dir).expect("the scratch directory is made");
    let path = dir.join("init-existing.yml");
    fs::write(&path, "mine\n").expect("the scratch file is written");
    let path = path.to_str().expect("the path is UTF-8");

    // Nothing listens on the source, so another error would mean it got past the check.
    let args = ["init", "--source", "mysql://127.0.0.1:1/shop", "-o", path];
    let (succeeded, stderr) = refused(&args);
    assert!(!succeeded);
    assert_eq!(
        stderr,
        format!("Error: {path} already exists; pass --force to overwrite it")
    );
    assert_eq!(
        fs::read_to_string(path).expect("the file is still there"),
        "mine\n",
        "a refused run leaves the file alone"
    );

    let (succeeded, stderr) = refused(&[&args[..], &["--force"]].concat());
    assert!(!succeeded, "nothing listens on the source");
    assert!(
        !stderr.contains("already exists"),
        "--force skips the check: {stderr}"
    );
}

#[test]
fn init_refuses_a_source_that_is_neither_mysql_nor_postgres() {
    let (succeeded, stderr) = refused(&["init", "--source", "http://127.0.0.1:1/shop"]);
    assert!(!succeeded);
    assert_eq!(
        stderr,
        "Error: the source URL must start with mysql:// or postgres://"
    );
}

/// Runs `tapas` with `args` and returns the finished process.
fn tapas(args: &[&str]) -> std::process::Output {
    tapas_command()
        .args(args)
        .output()
        .expect("the tapas binary runs")
}

#[test]
fn a_config_without_a_subcommand_is_a_run() {
    // No source anywhere: `run` is the only command that refuses for it, and it names itself.
    for args in [&["tapas.yml"][..], &["run", "tapas.yml"][..]] {
        let output = tapas(args);
        assert!(!output.status.success(), "{args:?} needs a source");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("the following required arguments were not provided")
                && stderr.contains("--source <SOURCE>")
                && stderr.contains("Usage: tapas run "),
            "{args:?}: {stderr}"
        );
    }
}

#[test]
fn options_may_come_before_the_config_of_a_default_run() {
    let output = tapas(&["--since", "2 weeks", "tapas.yml"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Usage: tapas run "), "{stderr}");
}

#[test]
fn help_lists_the_subcommands_and_each_one_only_its_own_options() {
    let top = String::from_utf8_lossy(&tapas(&["--help"]).stdout).to_string();
    for name in ["run", "plan", "validate", "init"] {
        assert!(
            top.contains(&format!("\n  {name} ")),
            "{name} is listed: {top}"
        );
    }
    assert!(
        !top.contains("--target"),
        "run's options stay under run: {top}"
    );
    assert!(
        top.contains("tapas tapas.yml"),
        "the default is explained: {top}"
    );

    let help = |name: &str| String::from_utf8_lossy(&tapas(&[name, "--help"]).stdout).to_string();
    let (run, plan, validate) = (help("run"), help("plan"), help("validate"));
    for flag in [
        "--target",
        "--output",
        "--transaction",
        "--on-conflict",
        "--tui",
        "--max-rows",
    ] {
        assert!(run.contains(flag), "run takes {flag}: {run}");
        assert!(!plan.contains(flag), "plan doesn't take {flag}: {plan}");
        assert!(
            !validate.contains(flag),
            "validate doesn't take {flag}: {validate}"
        );
    }
    assert!(
        plan.contains("--explain") && !validate.contains("--explain") && !run.contains("--explain")
    );
    assert!(
        validate.contains("--strict") && !plan.contains("--strict") && !run.contains("--strict")
    );
    for text in [&run, &plan, &validate] {
        for flag in ["--source", "--since", "--disable-foreign-keys", "--debug"] {
            assert!(text.contains(flag), "{flag} is shared: {text}");
        }
        assert!(
            !text.contains("--plan") && !text.contains("--validate"),
            "{text}"
        );
    }
}

#[test]
fn transaction_help_says_why_table_is_the_default() {
    let help = String::from_utf8_lossy(&tapas(&["run", "--help"]).stdout).to_string();
    // clap may wrap long help, so compare words, not lines.
    let words: Vec<&str> = help.split_whitespace().collect();
    assert!(
        words.join(" ").contains(
            "`table` needs --sanitize-seed when the config has `fake` rules. It is the default, \
             since a run-long transaction holds its locks for the whole run. `run` commits once"
        ),
        "the seed is needed by `table`, not by the run-long transaction: {help}"
    );
}

/// What `tapas <subcommand> --help` says about `flag`, up to the next option, on one line.
fn option_help(subcommand: &str, flag: &str) -> String {
    let help = String::from_utf8_lossy(&tapas(&[subcommand, "--help"]).stdout).into_owned();
    // An option's line starts with its flag, `-o` or `--output`; a value's with `- `.
    let names_an_option = |line: &str| {
        let text = line.trim_start();
        text.starts_with('-') && !text.starts_with("- ")
    };
    let about: Vec<&str> = help
        .lines()
        .skip_while(|line| !line.trim_start().starts_with(flag))
        .skip(1)
        .take_while(|line| !names_an_option(line))
        .collect();
    assert!(
        !about.is_empty(),
        "{subcommand} --help has no {flag}: {help}"
    );
    let words: Vec<&str> = about
        .iter()
        .flat_map(|line| line.split_whitespace())
        .collect();
    words.join(" ")
}

#[test]
fn transaction_help_names_the_default_of_its_own_subcommand_and_no_other() {
    for (subcommand, default, other) in [("run", "table", "run"), ("sanitize", "run", "table")] {
        let help = option_help(subcommand, "--transaction");
        assert!(
            help.ends_with(&format!("[default: {default}]")),
            "{subcommand}: {help}"
        );
        let (_, of_other) = help
            .split_once(&format!("- {other}: "))
            .expect("the help describes each value");
        let of_other = of_other.split(" - ").next().expect("split yields a piece");
        let of_other = of_other.trim_end_matches(&format!("[default: {default}]"));
        assert!(
            !of_other.to_lowercase().contains("default"),
            "{subcommand} --help calls `{other}` the default: {of_other}"
        );
    }
}

#[test]
fn debug_help_promises_plan_and_validate_only_what_they_do() {
    let run = option_help("run", "--debug");
    assert!(
        run.contains("every row of an INSERT the target refused")
            && run.contains("`--debug=full` also logs every query"),
        "a run has a target and logs its queries: {run}"
    );
    for subcommand in ["plan", "validate"] {
        let help = option_help(subcommand, "--debug");
        assert!(
            help.starts_with("Show the values the source quotes in an error"),
            "{subcommand}: {help}"
        );
        for of_a_run in ["target", "INSERT", "also logs", "every query"] {
            assert!(
                !help.contains(of_a_run),
                "{subcommand} has no target and logs no query, but its --debug says \
                 `{of_a_run}`: {help}"
            );
        }
    }
}

#[test]
fn an_option_of_another_subcommand_is_refused() {
    for args in [
        &["plan", "tapas.yml", "--strict"][..],
        &["plan", "tapas.yml", "--tui"][..],
        &["plan", "tapas.yml", "-o", "x.sql"][..],
        &["validate", "tapas.yml", "--explain"][..],
        &["validate", "tapas.yml", "--target", "mysql://x/y"][..],
        &["run", "tapas.yml", "--strict"][..],
        &["run", "tapas.yml", "--explain"][..],
    ] {
        let output = tapas(args);
        assert!(!output.status.success(), "{args:?} is refused");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("unexpected argument"), "{args:?}: {stderr}");
    }
}

#[test]
fn the_old_mode_flags_are_gone() {
    // `--plan` and `--validate` became subcommands, and `--explain` and `--strict` went with them.
    for flag in ["--plan", "--validate", "--explain", "--strict"] {
        let output = tapas(&[
            "tapas.yml",
            flag,
            "--source",
            "mysql://127.0.0.1:1/shop",
            "-o",
            "x.sql",
        ]);
        assert!(!output.status.success(), "{flag} is refused");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!("unexpected argument '{flag}'")),
            "{flag}: {stderr}"
        );
    }
}

/// Runs `tapas run` with `args` after a config and a source. Clap refuses the options before the
/// config is read or the source is reached.
fn run_refused(args: &[&str]) -> String {
    let base = [
        "run",
        "no-such-config.yml",
        "--source",
        "mysql://127.0.0.1:1/shop",
    ];
    let (succeeded, stderr) = refused(&[&base[..], args].concat());
    assert!(!succeeded, "a refused run fails");
    stderr
}

#[test]
fn force_create_refuses_create_and_truncate_since_it_already_does_both() {
    for other in ["--create", "--truncate"] {
        let stderr = run_refused(&[
            "--target",
            "mysql://127.0.0.1:1/copy",
            "--force-create",
            other,
        ]);
        assert!(
            stderr.contains("cannot be used with")
                && stderr.contains("--force-create")
                && stderr.contains(other),
            "--force-create with {other}: {stderr}"
        );
    }
}

#[test]
fn the_table_options_accept_a_sql_file() {
    // Nothing listens on the source, so any error but clap's refusal means the options got through.
    for option in ["--truncate", "--create", "--force-create"] {
        let stderr = run_refused(&["-o", "sample.sql", option]);
        assert!(
            !stderr.contains("cannot be used with"),
            "{option} with --output: {stderr}"
        );
    }
}

#[test]
fn force_create_still_refuses_create_and_truncate_with_a_sql_file() {
    for other in ["--create", "--truncate"] {
        let stderr = run_refused(&["-o", "sample.sql", "--force-create", other]);
        assert!(
            stderr.contains("cannot be used with")
                && stderr.contains("--force-create")
                && stderr.contains(other),
            "--force-create with {other}: {stderr}"
        );
    }
}

const ENV_TARGET: &str = "mysql://u:s3ntinel@127.0.0.1:1/from_env";

/// Runs `tapas run` on a config of one table named `name`, with no foreign keys to read, from a
/// source where nothing listens, with `args` after it and `TAPAS_TARGET_URL` set to `env_target`
/// when given. Returns what it printed to stderr. A target is reached before the source, and an
/// output file opens before either.
fn run_with_env_target(name: &str, args: &[&str], env_target: Option<&str>) -> String {
    let dir = env::temp_dir().join("tapas-cli-tests");
    fs::create_dir_all(&dir).expect("the scratch directory is made");
    let config = dir.join(name);
    fs::write(&config, "samplers:\n  - table: users\n    limit: all\n").expect("writes a config");
    let mut command = tapas_command();
    command
        .arg("run")
        .arg(&config)
        .args([
            "--disable-foreign-keys",
            "--source",
            "mysql://127.0.0.1:1/shop",
        ])
        .args(args);
    if let Some(url) = env_target {
        command.env("TAPAS_TARGET_URL", url);
    }
    let output = command.output().expect("the tapas binary runs");
    assert!(
        !output.status.success(),
        "nothing listens, so the run fails"
    );
    String::from_utf8_lossy(&output.stderr).trim().to_string()
}

#[test]
fn an_explicit_output_wins_over_a_target_from_the_environment() {
    let missing = env::temp_dir()
        .join("tapas-cli-tests")
        .join("no-such-folder")
        .join("env-target.sql");
    let missing = missing.to_str().expect("the path is UTF-8");

    let stderr = run_with_env_target("env-target-output.yml", &["-o", missing], Some(ENV_TARGET));
    assert!(
        stderr.starts_with(&format!("Error: creating {missing}.partial\n")),
        "the run writes the file and leaves the target alone: {stderr}"
    );
}

#[test]
fn a_target_from_the_environment_is_used_without_an_output() {
    let stderr = run_with_env_target("env-target-used.yml", &[], Some(ENV_TARGET));
    assert!(
        stderr.starts_with(
            "Error: connecting to the target (mysql://127.0.0.1:1/from_env) to write the sample\n"
        ),
        "{stderr}"
    );
}

#[test]
fn a_run_needs_an_output_or_a_target() {
    let stderr = run_with_env_target("env-target-none.yml", &[], None);
    assert!(
        stderr.starts_with(
            "error: the following required arguments were not provided:\n  --output <OUTPUT>\n"
        ),
        "{stderr}"
    );
}

#[test]
fn output_and_target_on_the_command_line_still_refuse_each_other() {
    let args = ["-o", "x.sql", "--target", "mysql://127.0.0.1:1/copy"];
    for env_target in [None, Some(ENV_TARGET)] {
        let stderr = run_with_env_target("env-target-both.yml", &args, env_target);
        assert!(
            stderr.starts_with(
                "error: the argument '--output <OUTPUT>' cannot be used with '--target <TARGET>'\n"
            ),
            "TAPAS_TARGET_URL {env_target:?}: {stderr}"
        );
    }
}

#[test]
fn with_an_output_a_target_from_the_environment_changes_nothing() {
    let stderr = run_with_env_target(
        "env-target-same.yml",
        &["-o", "x.sql", "--transaction=table"],
        Some(ENV_TARGET),
    );
    assert!(
        stderr.starts_with(
            "error: the argument '--output <OUTPUT>' cannot be used with '--transaction \
             <TRANSACTION>'\n"
        ),
        "--transaction needs a target, and the one in the environment doesn't count: {stderr}"
    );
    for args in [
        &["-o", "x.sql", "--transaction=run"][..],
        &["-o", "x.sql", "--force-create", "--create"][..],
        &["-o", "x.sql", "--on-conflict", "nope"][..],
    ] {
        assert_eq!(
            run_with_env_target("env-target-same.yml", args, Some(ENV_TARGET)),
            run_with_env_target("env-target-same.yml", args, None),
            "{args:?}"
        );
    }
}

#[test]
fn sanitize_refuses_to_guess_what_to_do_with_the_sql_before_it_connects() {
    // Nothing listens on the target, so any other error would mean tapas got past the check.
    let output = tapas_command()
        .args([
            "sanitize",
            "tapas.yml",
            "--target",
            "mysql://127.0.0.1:1/shop",
        ])
        .output()
        .expect("the tapas binary runs");

    assert!(!output.status.success(), "a refused sanitize fails");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("the following required arguments were not provided")
            && stderr.contains("<--yes|--dry-run|--output <OUTPUT>>"),
        "{stderr}"
    );
}

#[test]
fn sanitize_yes_refuses_to_run_without_a_secret() {
    let output = tapas_command()
        .args([
            "sanitize",
            "tapas.yml",
            "--target",
            "mysql://127.0.0.1:1/shop",
            "--yes",
        ])
        .output()
        .expect("the tapas binary runs");

    assert!(!output.status.success(), "a refused sanitize fails");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--secret <SECRET>"), "{stderr}");
}

/// A config whose one rule encrypts under a key in `TAPAS_TEST_UNSET_KEY`, which a test sets
/// only when it needs the key, written where a command can read it. Returns its path.
fn encrypting_config(name: &str) -> String {
    let path = std::env::temp_dir().join(format!("tapas-cli-{name}-{}.yml", std::process::id()));
    let config = r#"
foreign_keys: false
samplers:
  - table: users
    limit: all
sanitize:
  encryption:
    ssn:
      cipher: aes-256-cbc
      key: { env: TAPAS_TEST_UNSET_KEY }
      iv: { env: TAPAS_TEST_UNSET_IV }
      encoding: hex
      write:
        "{column}": "{ciphertext}"
  tables:
    users:
      ssn: { encrypted: "000-00-0000" }
"#;
    std::fs::write(&path, config).expect("the config is written");
    path.display().to_string()
}

#[test]
fn an_unset_encryption_key_is_refused_before_anything_connects() {
    // Nothing listens on these ports, so a refused connection would mean tapas got past the
    // check.
    let config = encrypting_config("unset-key");
    let run = [
        config.as_str(),
        "--source",
        "mysql://127.0.0.1:1/shop",
        "--target",
        "mysql://127.0.0.1:2/shop",
    ];
    let sanitize = [
        "sanitize",
        config.as_str(),
        "--target",
        "mysql://127.0.0.1:1/shop",
        "--yes",
        "--secret",
        "s3cret",
    ];
    for args in [&run[..], &sanitize[..]] {
        let output = tapas_command()
            .args(args)
            .env_remove("TAPAS_TEST_UNSET_KEY")
            .env_remove("TAPAS_TEST_UNSET_IV")
            .output()
            .expect("the tapas binary runs");
        assert!(!output.status.success(), "{args:?} needs the key");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!(
                "{config} sanitize.encryption.ssn: TAPAS_TEST_UNSET_KEY isn't set"
            )),
            "{stderr}"
        );
        assert!(!stderr.contains("refused"), "{stderr}");
    }
    std::fs::remove_file(&config).expect("the config is removed");
}

#[test]
fn sanitize_yes_refuses_an_empty_secret_before_it_connects() {
    let config = encrypting_config("empty-secret");
    let output = tapas_command()
        .args(["sanitize", &config, "--target", "mysql://127.0.0.1:1/shop"])
        .args(["--yes", "--secret", ""])
        .env("TAPAS_TEST_UNSET_KEY", "0123456789abcdef0123456789abcdef")
        .env("TAPAS_TEST_UNSET_IV", "0123456789abcdef")
        .output()
        .expect("the tapas binary runs");
    std::fs::remove_file(&config).expect("the config is removed");
    assert!(!output.status.success(), "an empty secret is refused");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--secret can't be empty: an `encrypted` rule makes its IVs from it"),
        "{stderr}"
    );
    assert!(!stderr.contains("refused"), "{stderr}");
}

#[test]
fn sanitize_yes_takes_an_empty_secret_when_no_rule_encrypts() {
    // Nothing listens on the target: reaching it means the empty secret was let through.
    let path = std::env::temp_dir().join(format!("tapas-cli-plain-{}.yml", std::process::id()));
    std::fs::write(&path, "sanitize:\n  columns:\n    notes: null\n")
        .expect("the config is written");
    let config = path.display().to_string();
    let output = tapas(&[
        "sanitize",
        &config,
        "--target",
        "mysql://127.0.0.1:1/shop",
        "--yes",
        "--secret",
        "",
    ]);
    std::fs::remove_file(&path).expect("the config is removed");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("--secret"), "{stderr}");
    assert!(stderr.contains("refused"), "{stderr}");
}

#[test]
fn a_refused_connection_is_reported_once() {
    // Nothing listens on port 1.
    let output = tapas(&["init", "--source", "mysql://u:s3ntinel@127.0.0.1:1/shop"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("Input/output error"),
        "the driver's wrappers add nothing: {stderr}"
    );
    assert_eq!(
        stderr.matches("Connection refused").count(),
        1,
        "the reason shows once: {stderr}"
    );
    assert!(!stderr.contains("s3ntinel"), "{stderr}");
}

#[test]
fn a_refused_source_is_named_with_its_side_endpoint_and_step() {
    for (url, shown) in [
        (
            "mysql://u:s3ntinel@127.0.0.1:1/shop",
            "mysql://127.0.0.1:1/shop",
        ),
        (
            "postgres://u:s3ntinel@127.0.0.1:1/shop",
            "postgres://127.0.0.1:1/shop",
        ),
    ] {
        let output = tapas(&["init", "--source", url]);
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.starts_with(&format!(
                "Error: connecting to the source ({shown}) to read its tables\n"
            )),
            "{stderr}"
        );
        assert!(stderr.contains("Connection refused"), "{stderr}");
        assert!(
            stderr.trim_end().ends_with(
                "\n\nhint: nothing accepted the connection at 127.0.0.1:1. Check the host and port \
                 in --source (or TAPAS_SOURCE_URL), and that the server is up and reachable from \
                 here"
            ),
            "{stderr}"
        );
        assert!(
            !stderr.contains("s3ntinel") && !stderr.contains("u:"),
            "{stderr}"
        );
    }
}

#[test]
fn a_refused_target_is_named_with_its_side_endpoint_and_step() {
    let dir = env::temp_dir().join("tapas-cli-tests");
    fs::create_dir_all(&dir).expect("the scratch directory is made");
    let config = dir.join("target-refused.yml");
    fs::write(&config, "samplers:\n  - table: users\n    limit: all\n").expect("writes a config");
    // Without sanitize rules or foreign keys to read, the target is reached before the source.
    let output = tapas(&[
        "run",
        config.to_str().expect("the path is UTF-8"),
        "--disable-foreign-keys",
        "--source",
        "mysql://127.0.0.1:1/shop",
        "--target",
        "mysql://u:s3ntinel@127.0.0.1:1/t",
    ]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with(
            "Error: connecting to the target (mysql://127.0.0.1:1/t) to write the sample\n"
        ),
        "{stderr}"
    );
    assert!(!stderr.contains("s3ntinel"), "{stderr}");
}

#[test]
fn a_refused_sanitize_target_is_named_with_its_endpoint_and_step() {
    let dir = env::temp_dir().join("tapas-cli-tests");
    fs::create_dir_all(&dir).expect("the scratch directory is made");
    let config = dir.join("sanitize-refused.yml");
    fs::write(&config, "sanitize:\n  columns:\n    email: { value: x }\n")
        .expect("writes a config");
    let output = tapas(&[
        "sanitize",
        config.to_str().expect("the path is UTF-8"),
        "--target",
        "mysql://u:s3ntinel@127.0.0.1:1/shop",
        "--dry-run",
    ]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with(
            "Error: connecting to the target (mysql://127.0.0.1:1/shop) to read its tables\n"
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains("Check the host and port in --target (or TAPAS_TARGET_URL)"),
        "{stderr}"
    );
    assert!(!stderr.contains("s3ntinel"), "{stderr}");
}

#[test]
fn a_target_url_is_named_the_same_from_the_flag_and_from_the_environment() {
    let dir = env::temp_dir().join("tapas-cli-tests");
    fs::create_dir_all(&dir).expect("the scratch directory is made");
    let config = dir.join("sanitize-url.yml");
    fs::write(&config, "sanitize:\n  columns:\n    email: { value: x }\n")
        .expect("writes a config");
    let sanitize = [
        "sanitize",
        config.to_str().expect("the path is UTF-8"),
        "--dry-run",
    ];
    for (url, expected) in [
        (
            "http://127.0.0.1:1/shop",
            "Error: the target URL must start with mysql:// or postgres://\n",
        ),
        (
            "mysql://u:s3ntinel@127.0.0.1:port/shop",
            "Error: parsing the target URL\n",
        ),
    ] {
        let from_flag = tapas_command()
            .args(sanitize)
            .args(["--target", url])
            .output();
        let from_environment = tapas_command()
            .args(sanitize)
            .env("TAPAS_TARGET_URL", url)
            .output();
        for output in [from_flag, from_environment] {
            let output = output.expect("the tapas binary runs");
            assert!(!output.status.success(), "{url} is refused");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.starts_with(expected), "{url}: {stderr}");
            assert!(!stderr.contains("s3ntinel"), "{stderr}");
        }
    }
}

#[test]
fn a_sql_file_in_a_missing_folder_says_so() {
    let dir = env::temp_dir().join("tapas-cli-tests");
    fs::create_dir_all(&dir).expect("the scratch directory is made");
    let config = dir.join("missing-folder.yml");
    fs::write(&config, "samplers:\n  - table: users\n    limit: all\n").expect("writes a config");
    let missing = dir.join("no-such-folder").join("sample.sql");
    // Nothing reaches the source: the file opens first.
    let output = tapas(&[
        "run",
        config.to_str().expect("the path is UTF-8"),
        "--disable-foreign-keys",
        "--source",
        "mysql://127.0.0.1:1/shop",
        "-o",
        missing.to_str().expect("the path is UTF-8"),
    ]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with(&format!("Error: creating {}.partial\n", missing.display())),
        "{stderr}"
    );
    assert!(
        stderr.trim_end().ends_with(
            "\n\nhint: that folder doesn't exist; create it, or pick another path with -o"
        ),
        "{stderr}"
    );
}

/// Whether an option takes a value, as `--help` and `docs/cli.md` write it: `--tui`,
/// `--since <SINCE>` or `--debug[=<DEBUG>]`.
#[derive(Debug, PartialEq, Eq)]
enum Takes {
    Nothing,
    Value,
    OptionalValue,
}

impl Takes {
    fn of(option: &str) -> Self {
        if option.contains("[=<") {
            Takes::OptionalValue
        } else if option.contains(" <") {
            Takes::Value
        } else {
            Takes::Nothing
        }
    }
}

/// One option of a subcommand, as its `--help` describes it.
#[derive(Debug)]
struct HelpOption {
    long: String,
    short: Option<String>,
    takes: Takes,
    default: Option<String>,
    env: Option<String>,
    values: Vec<String>,
}

/// The options `tapas <subcommand> --help` lists, but `--help` and `--version`.
fn help_options(subcommand: &str) -> Vec<HelpOption> {
    let help = String::from_utf8_lossy(&tapas(&[subcommand, "--help"]).stdout).into_owned();
    let mut options: Vec<HelpOption> = Vec::new();
    let mut in_values = false;
    for line in help.lines() {
        let text = line.trim_start();
        let indent = line.len() - text.len();
        // clap indents an option's name by 2 or 6 columns, and what it says about it by 10.
        if text.starts_with('-') && indent <= 6 {
            let (short, long) = match text.split_once(", ") {
                Some((short, long)) => (Some(short.to_string()), long),
                None => (None, text),
            };
            let name_end = long.find([' ', '[']).unwrap_or(long.len());
            options.push(HelpOption {
                long: long[..name_end].to_string(),
                short,
                takes: Takes::of(long),
                default: None,
                env: None,
                values: Vec::new(),
            });
            in_values = false;
            continue;
        }
        let Some(option) = options.last_mut() else {
            continue;
        };
        if let Some(default) = text.strip_prefix("[default: ") {
            option.default = Some(default.trim_end_matches(']').to_string());
        } else if let Some(env) = text.strip_prefix("[env: ") {
            option.env = Some(env.trim_end_matches(']').to_string());
        } else if text == "Possible values:" {
            in_values = true;
        } else if in_values && let Some(value) = text.strip_prefix("- ") {
            let name = value.split(':').next().expect("split yields a piece");
            option.values.push(name.to_string());
        } else if text.is_empty() {
            in_values = false;
        }
    }
    options.retain(|option| option.long != "--help" && option.long != "--version");
    options
}

/// The subcommands `tapas --help` lists, but `help`.
fn help_subcommands() -> Vec<String> {
    let help = String::from_utf8_lossy(&tapas(&["--help"]).stdout).into_owned();
    let commands = help
        .split_once("Commands:\n")
        .and_then(|(_, rest)| rest.split_once("\n\n"))
        .map(|(commands, _)| commands)
        .expect("tapas --help lists its commands");
    let names = commands
        .lines()
        .filter_map(|line| line.split_whitespace().next());
    names
        .filter(|name| *name != "help")
        .map(String::from)
        .collect()
}

fn cli_md() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/cli.md");
    fs::read_to_string(&path).expect("docs/cli.md is readable")
}

/// The section of `docs/cli.md` about `tapas <subcommand>`, up to the next `## ` heading.
fn section<'doc>(doc: &'doc str, subcommand: &str) -> Option<&'doc str> {
    let (_, rest) = doc.split_once(&format!("\n## `tapas {subcommand}`\n"))?;
    Some(
        rest.split_once("\n## ")
            .map_or(rest, |(section, _)| section),
    )
}

/// The pieces of `text` in backticks.
fn code_spans(text: &str) -> Vec<&str> {
    text.split('`').skip(1).step_by(2).collect()
}

/// One row of an option table in `docs/cli.md`.
#[derive(Debug)]
struct DocOption<'doc> {
    long: &'doc str,
    short: Option<&'doc str>,
    takes: Takes,
    /// The cell of the `Default` column, for a table that has one.
    default: Option<&'doc str>,
    row: &'doc str,
}

/// The rows of the option tables in `section`: those whose first cell names a flag.
fn doc_options(section: &str) -> Vec<DocOption<'_>> {
    let mut options = Vec::new();
    let mut default_column = false;
    for row in section.lines().filter(|line| line.starts_with("| ")) {
        let cells: Vec<&str> = row.split(" | ").collect();
        if cells[0] == "| Option" {
            default_column = cells.get(1) == Some(&"Default");
            continue;
        }
        let spans = code_spans(cells[0]);
        let Some(long) = spans.iter().find(|span| span.starts_with("--")) else {
            continue;
        };
        let name_end = long.find([' ', '[']).unwrap_or(long.len());
        options.push(DocOption {
            long: &long[..name_end],
            short: spans.iter().find(|span| !span.starts_with("--")).copied(),
            takes: Takes::of(long),
            default: default_column.then(|| cells[1]),
            row,
        });
    }
    options
}

#[test]
fn cli_md_has_a_section_for_each_subcommand_and_no_other() {
    let doc = cli_md();
    let subcommands = help_subcommands();
    for subcommand in &subcommands {
        assert!(
            section(&doc, subcommand).is_some(),
            "docs/cli.md has no `## \\`tapas {subcommand}\\`` section"
        );
    }
    for heading in doc
        .lines()
        .filter_map(|line| line.strip_prefix("## `tapas "))
    {
        let name = heading.trim_end_matches('`');
        assert!(
            subcommands.iter().any(|subcommand| subcommand == name),
            "docs/cli.md documents `tapas {name}`, which tapas --help doesn't list"
        );
    }
}

#[test]
fn cli_md_documents_every_flag_as_help_describes_it() {
    let doc = cli_md();
    for subcommand in help_subcommands() {
        let section = section(&doc, &subcommand).expect("the section exists");
        let documented = doc_options(section);
        let options = help_options(&subcommand);
        for option in &options {
            let long = &option.long;
            let Some(row) = documented.iter().find(|row| row.long == long) else {
                panic!("docs/cli.md lists no {long} under `tapas {subcommand}`");
            };
            assert_eq!(
                row.short,
                option.short.as_deref(),
                "{subcommand} {long}: the short flag in docs/cli.md"
            );
            assert_eq!(
                row.takes, option.takes,
                "{subcommand} {long}: whether it takes a value, in docs/cli.md"
            );
            if let Some(default) = &option.default {
                match row.default {
                    Some(cell) => assert_eq!(
                        cell,
                        format!("`{default}`"),
                        "{subcommand} {long}: the default in docs/cli.md"
                    ),
                    None => assert!(
                        row.row.contains(default.as_str())
                            && row.row.to_lowercase().contains("default"),
                        "{subcommand} {long}: docs/cli.md says the default is {default}: {}",
                        row.row
                    ),
                }
            }
            let named: Vec<&str> = code_spans(row.row)
                .into_iter()
                .filter(|span| span.starts_with("TAPAS_"))
                .collect();
            assert_eq!(
                named,
                option.env.as_deref().into_iter().collect::<Vec<_>>(),
                "{subcommand} {long}: the environment variable in docs/cli.md"
            );
            for value in &option.values {
                assert!(
                    doc.contains(&format!("`{value}`"))
                        || doc.contains(&format!("`{long}={value}`")),
                    "{subcommand} {long}: docs/cli.md never names the value {value}"
                );
            }
        }
        for row in &documented {
            assert!(
                options.iter().any(|option| option.long == row.long),
                "docs/cli.md lists {} under `tapas {subcommand}`, which its --help doesn't",
                row.long
            );
        }
    }
}

#[test]
fn cli_md_lists_each_environment_variable_with_its_flag_and_subcommands() {
    let doc = cli_md();
    let table = doc
        .split_once("\n## Environment variables\n")
        .map(|(_, rest)| rest.split_once("\n## ").map_or(rest, |(table, _)| table))
        .expect("docs/cli.md has an Environment variables section");
    let mut documented: Vec<(String, String, Vec<String>)> = Vec::new();
    for row in table.lines().filter(|line| line.starts_with("| `TAPAS_")) {
        let cells: Vec<&str> = row.split(" | ").collect();
        let subcommands = code_spans(cells[2]).into_iter().map(String::from).collect();
        documented.push((
            code_spans(cells[0])[0].to_string(),
            code_spans(cells[1])[0].to_string(),
            subcommands,
        ));
    }

    let mut from_help: Vec<(String, String, Vec<String>)> = Vec::new();
    for subcommand in help_subcommands() {
        for option in help_options(&subcommand) {
            let Some(env) = option.env else {
                continue;
            };
            match from_help.iter_mut().find(|(name, _, _)| *name == env) {
                Some((_, _, used_by)) => used_by.push(subcommand.clone()),
                None => from_help.push((env, option.long, vec![subcommand.clone()])),
            }
        }
    }
    documented.sort();
    from_help.sort();
    assert_eq!(documented, from_help, "docs/cli.md's Environment variables");
}

/// A scratch directory for the runs below.
fn scratch() -> PathBuf {
    let dir = env::temp_dir().join("tapas-cli-tests");
    fs::create_dir_all(&dir).expect("the scratch directory is made");
    dir
}

/// Starts `tapas run` on a config of one table called `name`, from `source` into `output`, the
/// arguments that say where the sample goes, with no foreign keys to read. A target is reached
/// before the source.
fn start_run(name: &str, source: &str, output: &[&str]) -> std::process::Child {
    let config = scratch().join(format!("{name}.yml"));
    fs::write(&config, "samplers:\n  - table: users\n    limit: all\n").expect("writes a config");
    tapas_command()
        .arg("run")
        .arg(&config)
        .args(["--disable-foreign-keys", "--source", source])
        .args(output)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the tapas binary runs")
}

/// Starts `tapas run` like `start_run`, into a SQL file.
fn start_run_into_a_file(name: &str, source: &str) -> std::process::Child {
    let file = scratch().join(format!("{name}.sql"));
    start_run(
        name,
        source,
        &["-o", file.to_str().expect("the path is UTF-8")],
    )
}

/// Nothing listens on port 1.
const NOWHERE: &str = "mysql://127.0.0.1:1/shop";

#[test]
fn a_failed_source_exits_with_3() {
    let output = start_run_into_a_file("exit-source", NOWHERE)
        .wait_with_output()
        .expect("the run ends");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("the source"), "the source failed: {stderr}");
    assert_eq!(output.status.code(), Some(3), "{stderr}");
}

#[test]
fn a_failed_target_exits_with_4() {
    let output = start_run(
        "exit-target",
        NOWHERE,
        &["--target", "mysql://127.0.0.1:1/copy"],
    )
    .wait_with_output()
    .expect("the run ends");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("the target"), "the target failed: {stderr}");
    assert_eq!(output.status.code(), Some(4), "{stderr}");
}

/// Sends Ctrl+C to `tapas` once it connects to `silent`, and checks that it exits with 130
/// within a second. Returns what it printed to stderr.
#[cfg(unix)]
fn interrupt_once_connected(tapas: std::process::Child, silent: &TcpListener) -> String {
    // By now tapas catches the signal: `CtrlC::listen` registers for it before it returns, and
    // the run calls it before it opens the output or reads a row, which is when these runs, with
    // no sanitize rules, first connect to either side. A sanitize calls it before anything else.
    let (_connection, _) = silent.accept().expect("tapas connects");
    let signalled = Command::new("kill")
        .args(["-INT", &tapas.id().to_string()])
        .status()
        .expect("kill runs");
    assert!(signalled.success(), "kill sends the signal");
    let interrupted = Instant::now();
    let output = tapas.wait_with_output().expect("the run ends");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(130), "{stderr}");
    assert!(
        interrupted.elapsed() < Duration::from_secs(1),
        "took {:?} to exit: {stderr}",
        interrupted.elapsed()
    );
    stderr.into_owned()
}

/// A port that takes a connection and never answers, as a host that drops packets would hang.
fn silent_port() -> (TcpListener, u16) {
    let silent = TcpListener::bind("127.0.0.1:0").expect("binds a port");
    let port = silent.local_addr().expect("has an address").port();
    (silent, port)
}

#[cfg(unix)]
#[test]
fn ctrl_c_exits_with_130_at_once_while_the_source_hangs() {
    let (silent, port) = silent_port();
    let tapas = start_run_into_a_file(
        "exit-interrupted",
        &format!("mysql://127.0.0.1:{port}/shop"),
    );
    let _stderr = interrupt_once_connected(tapas, &silent);
}

#[cfg(unix)]
#[test]
fn ctrl_c_exits_with_130_at_once_while_the_target_connects() {
    let (silent, port) = silent_port();
    let target = format!("mysql://127.0.0.1:{port}/copy");
    let tapas = start_run("exit-interrupted-target", NOWHERE, &["--target", &target]);
    let _stderr = interrupt_once_connected(tapas, &silent);
}

#[cfg(unix)]
#[test]
fn ctrl_c_exits_with_130_at_once_while_a_sanitize_reads_the_database() {
    let (silent, port) = silent_port();
    let rules = scratch().join("exit-interrupted-sanitize.yml");
    fs::write(&rules, "sanitize:\n  columns:\n    email: null\n").expect("writes the rules");
    let tapas = tapas_command()
        .arg("sanitize")
        .arg(&rules)
        .args(["--yes", "--secret", "k"])
        .args(["--target", &format!("mysql://127.0.0.1:{port}/shop")])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the tapas binary runs");
    let stderr = interrupt_once_connected(tapas, &silent);
    assert_eq!(
        stderr.trim_end(),
        "Error: interrupted by Ctrl+C; no row was changed"
    );
}
