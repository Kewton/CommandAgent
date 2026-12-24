//! Cleanup of a bounded command's own process group after its leader exits.
//!
//! The leader stays unreaped while this module signals the group, so the
//! leader's pid (the group id made by `setsid()`) cannot be reused by an
//! unrelated process before the final signal. A group with only the zombie
//! leader is recognized as empty without waiting for the grace.
//!
//! Known limit: a descendant that leaves the group (for example by calling
//! `setsid()` itself) is not chased and may outlive the command.

use std::io;
use std::process::Child;
use std::time::{Duration, Instant};

use super::{DEFAULT_POLL_INTERVAL, GraceClock, terminate_process_group_with_grace};

/// Upper bound for polling the group after SIGKILL, before the leader is
/// reaped.
pub(super) const POST_KILL_GROUP_GONE_BOUND: Duration = Duration::from_millis(500);

#[cfg(unix)]
type LivenessReader = dyn Fn(i32) -> Option<bool>;

#[cfg(all(test, unix))]
type TestLivenessReader = fn(i32) -> Option<bool>;

#[cfg(all(test, unix))]
thread_local! {
    static TEST_LIVENESS_READER: std::cell::Cell<Option<TestLivenessReader>> =
        const { std::cell::Cell::new(None) };
}

/// Runs `f` while a test-only group liveness reader answers for the real
/// process table. `None` means the member list could not be read.
#[cfg(all(test, unix))]
pub(super) fn with_liveness_reader_for_test<T>(
    reader: TestLivenessReader,
    f: impl FnOnce() -> T,
) -> T {
    struct Restore(Option<TestLivenessReader>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_LIVENESS_READER.with(|cell| cell.set(self.0));
        }
    }
    let previous = TEST_LIVENESS_READER.with(|cell| cell.replace(Some(reader)));
    let _restore = Restore(previous);
    f()
}

/// Stops the remaining live members of `child`'s own process group while the
/// leader is still unreaped.
///
/// A group with no live member (for example only the zombie leader) returns
/// without signaling or waiting. An unreadable member list is treated as
/// possibly live and therefore may wait the grace. Cleanup is best-effort:
/// callers keep the command's own result and output even when this returns an
/// error.
pub(super) fn stop_leftover_group<F, C>(
    child: &mut Child,
    grace: Duration,
    is_force_cancelled: F,
    clock: &C,
) -> io::Result<()>
where
    F: Fn() -> bool,
    C: GraceClock,
{
    #[cfg(unix)]
    {
        stop_leftover_group_with_reader(
            child,
            grace,
            is_force_cancelled,
            clock,
            &group_has_live_member,
        )
    }
    #[cfg(not(unix))]
    {
        let _ = (child, grace, is_force_cancelled, clock);
        Ok(())
    }
}

#[cfg(unix)]
fn stop_leftover_group_with_reader<F, C>(
    child: &mut Child,
    grace: Duration,
    is_force_cancelled: F,
    clock: &C,
    liveness: &LivenessReader,
) -> io::Result<()>
where
    F: Fn() -> bool,
    C: GraceClock,
{
    let Some(pgid) = super::signalable_process_group(child.id()) else {
        return Ok(());
    };
    if matches!(liveness(pgid), Some(false)) {
        return Ok(());
    }
    terminate_process_group_with_grace(
        child,
        grace,
        is_force_cancelled,
        |_child| Ok(matches!(liveness(pgid), Some(false))),
        clock,
        true,
    )?;
    Ok(())
}

/// Polls the group after SIGKILL until no live member remains, bounded so a
/// stuck member cannot hold the command open. Called before the leader is
/// reaped, so the group id cannot name an unrelated process group.
pub(super) fn wait_for_group_gone(pid: u32) {
    #[cfg(unix)]
    {
        let Ok(pgid) = i32::try_from(pid) else {
            return;
        };
        wait_for_group_gone_with_reader(pgid, &group_has_live_member);
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

#[cfg(unix)]
fn wait_for_group_gone_with_reader(pgid: i32, liveness: &LivenessReader) {
    if pgid <= 1 {
        return;
    }
    let started = Instant::now();
    loop {
        if matches!(liveness(pgid), Some(false)) {
            return;
        }
        let elapsed = started.elapsed();
        if elapsed >= POST_KILL_GROUP_GONE_BOUND {
            return;
        }
        let remaining = POST_KILL_GROUP_GONE_BOUND - elapsed;
        std::thread::sleep(DEFAULT_POLL_INTERVAL.min(remaining));
    }
}

#[cfg(unix)]
pub(super) fn group_has_live_member(pgid: i32) -> Option<bool> {
    #[cfg(test)]
    if let Some(reader) = TEST_LIVENESS_READER.with(|cell| cell.get()) {
        return reader(pgid);
    }
    platform_group_has_live_member(pgid)
}

/// Any non-zombie process in the group counts as live. Zombies have ended and
/// only wait for their parents, so the unreaped zombie leader is excluded.
/// macOS lists only the group's own pids with `proc_listpgrppids` (including
/// the zombie leader), grows the buffer if it filled it, and checks each pid
/// with `proc_pidinfo` using the argument that also reports exiting processes
/// and zombies. An exiting process still counts as live until it becomes a
/// zombie; a pid absent with `ESRCH` is truly gone and is skipped.
#[cfg(target_os = "macos")]
fn platform_group_has_live_member(pgid: i32) -> Option<bool> {
    use std::mem::size_of;

    const ZOMBIE: u32 = 5;
    const MAX_CAPACITY: usize = 1 << 20;
    let mut capacity = 16usize;
    loop {
        let bytes = capacity
            .checked_mul(size_of::<i32>())
            .and_then(|bytes| i32::try_from(bytes).ok())?;
        let mut pids = vec![0_i32; capacity];
        // SAFETY: `__error` returns this thread's writable errno slot.
        unsafe {
            *libc::__error() = 0;
        }
        // SAFETY: `pids` holds `bytes` bytes and outlives the call.
        let listed = unsafe {
            libc::proc_listpgrppids(pgid as libc::pid_t, pids.as_mut_ptr().cast(), bytes)
        };
        // SAFETY: `__error` returns this thread's errno slot for the call above.
        let listed_errno = unsafe { *libc::__error() };
        if listed < 0 {
            return None;
        }
        let count = usize::try_from(listed).ok()?;
        // `proc_listpgrppids` reports failure as 0 entries with errno set.
        if count == 0 && listed_errno != 0 {
            return None;
        }
        if count >= capacity {
            if capacity >= MAX_CAPACITY {
                return None;
            }
            capacity = capacity.saturating_mul(2);
            continue;
        }
        for pid in pids.iter().take(count).copied().filter(|pid| *pid > 0) {
            // SAFETY: an all-zero `proc_bsdinfo` is a valid value of this plain struct.
            let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
            let size = i32::try_from(size_of::<libc::proc_bsdinfo>()).ok()?;
            // SAFETY: `__error` returns this thread's writable errno slot.
            unsafe {
                *libc::__error() = 0;
            }
            // The third argument 1 also reads exiting processes and zombies: an
            // exiting process reports status 2 and still holds resources until
            // it becomes a zombie (status 5, excluded below).
            // SAFETY: `info` is writable for `size` bytes and outlives the call.
            let read = unsafe {
                libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 1, (&raw mut info).cast(), size)
            };
            // SAFETY: `__error` returns this thread's errno slot for the call above.
            let read_errno = unsafe { *libc::__error() };
            if read != size {
                if read_errno == libc::ESRCH {
                    // With the full-status read, ESRCH means the pid is gone.
                    continue;
                }
                return None;
            }
            if info.pbi_status != ZOMBIE && i32::try_from(info.pbi_pgid).ok() == Some(pgid) {
                return Some(true);
            }
        }
        return Some(false);
    }
}

/// On Linux a signal to a group whose only member is a zombie can still
/// return success, so liveness is read from `/proc/<pid>/stat` and `Z` states
/// are excluded.
#[cfg(target_os = "linux")]
fn platform_group_has_live_member(pgid: i32) -> Option<bool> {
    let entries = std::fs::read_dir("/proc").ok()?;
    let mut saw_process = false;
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().into_string().ok() else {
            continue;
        };
        if name.parse::<i32>().is_err() {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        saw_process = true;
        let Some(rest) = stat.rfind(')').map(|at| &stat[at + 1..]) else {
            continue;
        };
        let fields = rest.split_whitespace().collect::<Vec<_>>();
        if fields.first() == Some(&"Z") {
            continue;
        }
        if fields.get(2).and_then(|value| value.parse::<i32>().ok()) == Some(pgid) {
            return Some(true);
        }
    }
    saw_process.then_some(false)
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
fn platform_group_has_live_member(_pgid: i32) -> Option<bool> {
    None
}
