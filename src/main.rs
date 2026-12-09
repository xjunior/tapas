//! The `tapas` command line: parses the arguments and hands them to the subcommand.

use std::process::ExitCode;
use std::time::{Duration, Instant};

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
    #[cfg(target_os = "linux")]
    keep_transparent_huge_pages_off();
    block_on(tapas::command::dispatch(Cli::from_args().command, started))
}

/// How long the process waits at exit for blocking work still running, such as a hostname
/// lookup that a failed or interrupted run cut off. Dropping the runtime would wait for it.
const EXIT_WAIT: Duration = Duration::from_millis(500);

/// Runs `future` to its end on a new Tokio runtime, then shuts the runtime down, waiting at most
/// `EXIT_WAIT` for blocking work nothing waits for any more.
fn block_on<F: Future>(future: F) -> F::Output {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("the Tokio runtime should start");
    let output = runtime.block_on(future);
    runtime.shutdown_timeout(EXIT_WAIT);
    output
}

/// Makes mimalloc return freed pages to the OS at once, instead of after its default second, so
/// peak memory stays at what musl's malloc used.
fn return_freed_memory_at_once() {
    // SAFETY: `mi_option_set` writes the option without synchronization; `main` calls this before
    // starting any other thread.
    unsafe { libmimalloc_sys::mi_option_set(PURGE_DELAY, 0) };
}

/// Stops the kernel from backing tapas's memory with transparent huge pages. Hosts with THP set to
/// `always` would otherwise grow mimalloc's peak memory past what musl's malloc used. mimalloc's own
/// `allow_thp` option does the same, but only when read at startup, before `main`.
#[cfg(target_os = "linux")]
fn keep_transparent_huge_pages_off() {
    // The result is ignored: a kernel without the option (before 3.15) keeps huge pages, which costs
    // memory, not correctness.
    // SAFETY: PR_SET_THP_DISABLE takes no pointers and only sets a flag on this process.
    unsafe { libc::prctl(libc::PR_SET_THP_DISABLE, 1, 0, 0, 0) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freed_memory_goes_back_to_the_os_at_once() {
        // SAFETY: no other test writes mimalloc's options.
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

    #[test]
    fn the_process_exits_without_waiting_for_blocking_work_it_cut_off() {
        let started = Instant::now();
        // As a hostname lookup that a failed run's connection left on the blocking pool.
        block_on(async {
            drop(tokio::task::spawn_blocking(|| {
                std::thread::sleep(Duration::from_secs(5));
            }));
        });
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "took {:?}, waiting for the blocking work",
            started.elapsed()
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn transparent_huge_pages_stay_off() {
        keep_transparent_huge_pages_off();
        // SAFETY: PR_GET_THP_DISABLE takes no pointers and only reads this process's flag.
        let disabled = unsafe { libc::prctl(libc::PR_GET_THP_DISABLE, 0, 0, 0, 0) };
        assert_eq!(
            disabled, 1,
            "the kernel should not back tapas's memory with huge pages"
        );
    }
}
