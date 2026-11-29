//! What the command line refuses before it reads a config or connects to anything.

use std::env;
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
