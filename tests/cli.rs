//! What the command line refuses before it reads a config or connects to anything.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// The tapas binary. nextest sets `CARGO_BIN_EXE_tapas` at run time, remapped to where an unpacked
/// archive put it; `env!` is fixed at build time and points at the machine that built the archive.
fn tapas_bin() -> PathBuf {
    match env::var_os("CARGO_BIN_EXE_tapas") {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(env!("CARGO_BIN_EXE_tapas")),
    }
}

#[test]
fn tui_is_refused_without_a_terminal_before_anything_else_happens() {
    // The config doesn't exist and nothing listens on the source, so any other error would mean
    // tapas got past the terminal check.
    let output = Command::new(tapas_bin())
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
    Command::new(tapas_bin())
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

/// Runs `tapas` with `args`, with no source URL in the environment, and returns what it printed to
/// stderr and whether it succeeded.
fn refused(args: &[&str]) -> (bool, String) {
    let output = Command::new(tapas_bin())
        .args(args)
        .env_remove("TAPAS_SOURCE_URL")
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
fn plan_without_a_source_prints_no_forecast() {
    let config = env::temp_dir().join(format!("tapas-cli-forecast-{}.yml", std::process::id()));
    fs::write(&config, "samplers:\n  - table: users\n    limit: 10\n").expect("writes a config");

    let output = Command::new(tapas_bin())
        .arg("plan")
        .arg(&config)
        .env_remove("TAPAS_SOURCE_URL")
        .output()
        .expect("the tapas binary runs");
    fs::remove_file(&config).expect("removes the config");

    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("users"), "the plan is printed: {stdout}");
    assert!(
        !stdout.contains("forecast:"),
        "nothing to estimate from: {stdout}"
    );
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

/// Runs `tapas` with `args` and returns the finished process, with no source URL in the
/// environment.
fn tapas(args: &[&str]) -> std::process::Output {
    Command::new(tapas_bin())
        .args(args)
        .env_remove("TAPAS_SOURCE_URL")
        .env_remove("TAPAS_TARGET_URL")
        .output()
        .expect("the tapas binary runs")
}

/// Writes a scratch config named `name` with `yaml` in it and returns its path.
fn scratch_config(name: &str, yaml: &str) -> String {
    let dir = env::temp_dir().join("tapas-cli-tests");
    fs::create_dir_all(&dir).expect("the scratch directory is made");
    let path = dir.join(name);
    fs::write(&path, yaml).expect("the scratch config is written");
    path.to_str().expect("the path is UTF-8").to_string()
}

const TIDY: &str = "samplers:\n  - table: orders\n    limit: all\n";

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
fn an_option_of_another_subcommand_is_refused() {
    for args in [
        &["plan", "tapas.yml", "--strict"][..],
        &["plan", "tapas.yml", "--tui"][..],
        &["plan", "tapas.yml", "-o", "x.sql"][..],
        &["validate", "tapas.yml", "--explain"][..],
        &["validate", "tapas.yml", "--target", "mysql://x/y"][..],
    ] {
        let output = tapas(args);
        assert!(!output.status.success(), "{args:?} is refused");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("unexpected argument"), "{args:?}: {stderr}");
    }
}

const PLAN_WARNING: &str = "warning: --plan is deprecated and will be removed in the next release; use `tapas plan` instead";
const VALIDATE_WARNING: &str = "warning: --validate is deprecated and will be removed in the next release; use `tapas validate` instead";

#[test]
fn the_subcommands_print_no_deprecation_warning() {
    let config = scratch_config("subcommand-quiet.yml", TIDY);
    for name in ["plan", "validate"] {
        let output = tapas(&[name, &config]);
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty(), "{name}: {output:?}");
    }
}

#[test]
fn plan_as_a_flag_still_works_and_names_its_replacement() {
    let config = scratch_config("legacy-plan.yml", TIDY);
    let output = tapas(&[&config, "--plan"]);

    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stderr).trim(), PLAN_WARNING);
    let new = tapas(&["plan", &config]);
    assert_eq!(output.stdout, new.stdout, "the same plan");
}

#[test]
fn validate_as_a_flag_still_works_with_strict_and_names_its_replacement() {
    let config = scratch_config("legacy-validate.yml", TIDY);
    let output = tapas(&[&config, "--validate", "--strict"]);

    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim(),
        VALIDATE_WARNING
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "valid: 1 tables, 1 samplers"
    );

    let tipped = scratch_config("legacy-validate-tip.yml", WITH_TIP);
    let output = tapas(&[&tipped, "--validate", "--strict"]);
    assert!(!output.status.success(), "--strict still fails on a tip");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.starts_with(VALIDATE_WARNING), "{stderr}");
    assert!(
        stderr
            .trim_end()
            .ends_with("Error: --strict: 1 warning found"),
        "{stderr}"
    );
}

#[test]
fn the_old_flags_still_take_the_options_a_run_has() {
    // The old modes accepted every option and ignored the ones they didn't use.
    let config = scratch_config("legacy-ignored.yml", TIDY);
    let output = tapas(&[
        "--plan",
        &config,
        "-o",
        "never-written.sql",
        "--max-rows",
        "5",
    ]);
    assert!(output.status.success(), "{output:?}");
    let output = tapas(&[
        &config,
        "--validate",
        "--connections",
        "2",
        "--chunk-size",
        "9",
    ]);
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn the_old_flags_are_hidden_from_help() {
    let run = tapas(&["run", "--help"]);
    let top = tapas(&["--help"]);
    for text in [run.stdout, top.stdout] {
        let text = String::from_utf8_lossy(&text);
        assert!(
            !text.contains("deprecated") && !text.contains("--plan"),
            "{text}"
        );
    }
}

#[test]
fn explain_and_strict_still_need_their_old_mode_with_the_old_message() {
    let run = [
        "--source",
        "mysql://127.0.0.1:1/shop",
        "-o",
        "never-written.sql",
    ];
    let cases = [
        (
            "--explain",
            "Error: --explain needs --plan; it adds to the plan's output, and a run doesn't use it",
        ),
        (
            "--strict",
            "Error: --strict needs --validate; it has nothing to fail otherwise",
        ),
    ];
    for (flag, message) in cases {
        // The config doesn't exist, so any other error would mean it got past the check.
        let args = [&["no-such-config.yml", flag][..], &run].concat();
        let output = tapas(&args);
        assert!(!output.status.success(), "{flag} alone is refused");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(stderr.lines().last(), Some(message), "{flag}: {stderr}");
    }
}
