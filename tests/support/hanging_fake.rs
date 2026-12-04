//! Shared bound for test fakes that hang on purpose (Issue #1232).
//!
//! A fake that hangs proves that the product stops a stuck process at its
//! clock. If the test run is killed first (an interrupted `cargo test`, a
//! verify timeout, a killed worker), nothing in the product stops the fake and
//! its body spins one CPU core until someone stops it by hand. This helper
//! gives every such fake a kernel-enforced bound: `ulimit -t` lowers
//! `RLIMIT_CPU`, so the kernel ends the fake at most [`HANGING_FAKE_SECONDS`]
//! of CPU time, even after the process that started the test is gone.
//!
//! The bound is one POSIX shell builtin. It needs no fork, no `/proc`, and no
//! signal to another process, so it also holds inside the strict process
//! sandbox that runs a profile tool (fork and signalling another process are
//! refused there, and `/proc` is not mounted). Lowering a limit is always
//! allowed, so the bound can only tighten what the host already grants.
//!
//! Busy loops are built through [`spin`], [`flood`], and the other builders
//! so that the loop text lives only here; `tests/hanging_fake_guard.rs` fails
//! when test code writes one directly.

#![allow(
    dead_code,
    reason = "each test binary that includes this file uses a different part of it"
)]

/// CPU seconds a hanging fake may burn before the kernel ends it.
///
/// It sits well above every product clock a fake must outlive (30 s for a
/// profile tool) so the product always stops the fake first, and it caps an
/// orphaned fake at one minute of CPU instead of an unbounded spin.
pub const HANGING_FAKE_SECONDS: u64 = 60;

/// Lower this process's CPU limit at the shared bound, for a command prefix.
pub fn bound() -> String {
    bound_for(HANGING_FAKE_SECONDS)
}

/// [`bound`] at an explicit bound.
///
/// The lowering is best effort: a host that refuses it still runs the fake, so
/// the product's own clock remains what every assertion measures, and a fake
/// there is only unbounded in the same way it was before this helper existed.
/// Where the limit is accepted (every place this repository runs), the kernel
/// ends an orphaned fake at the bound without any help from the test.
pub fn bound_for(seconds: u64) -> String {
    format!("ulimit -t {seconds} 2>/dev/null || :; ")
}

/// A busy loop the kernel ends at the shared bound.
pub fn spin() -> String {
    format!("{}while :; do :; done", bound())
}

/// [`spin`] at an explicit shorter bound, for the helper's own test.
pub fn spin_for(seconds: u64) -> String {
    format!("{}while :; do :; done", bound_for(seconds))
}

/// The busy-loop body alone, for a script that is already bounded as a whole.
pub fn spin_body() -> &'static str {
    "while :; do :; done"
}

/// A same-group background child that spins, ended by the shared bound.
///
/// Under the strict policy the fork is refused, so this child never starts; the
/// bound is here for the same reason every other fake has one.
pub fn same_group_child() -> String {
    format!("{}( {} ) &", bound(), spin_body())
}

/// A wait for a shell condition, ended by the shared bound even if the
/// condition never holds (for example the test run was killed first).
pub fn wait_until(condition: &str) -> String {
    format!("{}until {condition}; do :; done", bound())
}

/// A background child in the same process group that keeps writing `x` to
/// `target`, ended by the shared bound.
pub fn heartbeat(target: &str) -> String {
    format!(
        "( {}while :; do printf x >> \"{target}\"; /bin/sleep 0.05; done ) &",
        bound()
    )
}

/// A busy loop that keeps printing `text`, ended by the shared bound.
pub fn flood(text: &str) -> String {
    flood_for(text, false)
}

/// [`flood`] to standard error.
pub fn flood_err(text: &str) -> String {
    flood_for(text, true)
}

fn flood_for(text: &str, stderr: bool) -> String {
    let redirect = if stderr { " >&2" } else { "" };
    format!(
        "{}while :; do printf '%s' '{text}'{redirect}; done",
        bound()
    )
}
