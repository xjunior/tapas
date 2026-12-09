//! The `tapas` command line: parses the arguments and hands them to the subcommand.

use std::process::ExitCode;
use std::time::Instant;

use libmimalloc_sys::mi_option_t;
use mimalloc::MiMalloc;
use tapas::cli::Cli;

// musl's malloc, which the static Linux releases would otherwise use, takes one lock for every
// allocation, and spent over 90% of the CPU time on the benchmark.
#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

/// `mi_option_purge_delay` in `mimalloc.h`, which `libmimalloc_sys` doesn't name.
const PURGE_DELAY: mi_option_t = 15;

fn main() -> ExitCode {
    let started = Instant::now();
    // Before the runtime, while this is the only thread.
    return_freed_memory_at_once();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("the Tokio runtime should start")
        .block_on(tapas::command::dispatch(Cli::from_args().command, started))
}

/// Makes mimalloc return freed pages to the OS at once, instead of after its default second, so
/// peak memory stays at what musl's malloc used.
fn return_freed_memory_at_once() {
    // SAFETY: `mi_option_set` writes the option without synchronization; `main` calls this before
    // starting any other thread.
    unsafe { libmimalloc_sys::mi_option_set(PURGE_DELAY, 0) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freed_memory_goes_back_to_the_os_at_once() {
        // SAFETY: this is the only test in this binary, so nothing writes the option meanwhile.
        let purge_delay = || unsafe { libmimalloc_sys::mi_option_get(PURGE_DELAY) };
        assert_eq!(
            purge_delay(),
            1000,
            "PURGE_DELAY should name mimalloc's purge delay, 1000 ms by default"
        );
        return_freed_memory_at_once();
        assert_eq!(
            purge_delay(),
            0,
            "mimalloc should return freed pages to the OS without waiting"
        );
    }
}
