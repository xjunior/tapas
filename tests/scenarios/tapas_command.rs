//! The `tapas` binary the scenarios and both suites run.

use std::env;
use std::path::PathBuf;
use std::process::Command;

/// The built `tapas` binary, with none of the URLs, secret or seed it reads from the environment,
/// so a developer's shell can't change what a test sees. A test that needs one sets it.
///
/// nextest sets `CARGO_BIN_EXE_tapas` at run time, remapped to where an unpacked archive put the
/// binary; `env!` is fixed at build time and points at the machine that built the archive.
pub fn tapas_command() -> Command {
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
