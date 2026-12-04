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

/// Runs `tapas --validate` on a config with the given text and returns the finished process.
fn validate(name: &str, yaml: &str) -> std::process::Output {
    validate_with(name, yaml, &[])
}

/// Like [`validate`], with `extra` options after `--validate`.
fn validate_with(name: &str, yaml: &str, extra: &[&str]) -> std::process::Output {
    // Made at run time: CI runs an unpacked archive, where a build-time path may not exist.
    let dir = env::temp_dir().join("tapas-cli-tests");
    fs::create_dir_all(&dir).expect("the scratch directory is made");
    let path = dir.join(name);
    fs::write(&path, yaml).expect("the scratch config is written");
    Command::new(tapas_bin())
        .arg(&path)
        .arg("--validate")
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
fn explain_is_refused_before_anything_is_read_without_a_plan_a_source_or_mysql() {
    // The config doesn't exist and nothing listens on the source, so any other error would mean
    // tapas got past the check.
    let cases: [(&[&str], &str); 3] = [
        (
            &[
                "no-such-config.yml",
                "--explain",
                "--source",
                "mysql://127.0.0.1:1/shop",
                "-o",
                "x.sql",
            ],
            "Error: --explain needs --plan; it adds to the plan's output, and a run doesn't use it",
        ),
        (
            &["no-such-config.yml", "--plan", "--explain"],
            "Error: --explain needs --source, since the source's optimizer does the explaining",
        ),
        (
            &[
                "no-such-config.yml",
                "--plan",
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
        .arg(&config)
        .arg("--plan")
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
