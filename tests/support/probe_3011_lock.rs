// Shared serialization for tests that use the fixed port 3011 for a real
// listener. Both the plan-run static-shape acceptance test in
// `tests/issue1610_build_observation.rs` and the runner unit test that binds
// 3011 share this machine-wide advisory lock file, so test processes in
// different worktrees queue on the same lock.

#[cfg(unix)]
static PROBE_3011_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Serializes tests that use port 3011 for a real listener with the plan-run
/// static-shape acceptance test in another test binary and with every other
/// test process/worktree on this machine via the same machine-wide lock file.
#[cfg(unix)]
struct Probe3011Guard {
    _thread: std::sync::MutexGuard<'static, ()>,
    _file: std::fs::File,
}

#[cfg(unix)]
fn acquire_probe_3011_guard() -> Probe3011Guard {
    use std::os::fd::AsRawFd;
    use std::time::{Duration, Instant};
    let thread = PROBE_3011_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = std::env::temp_dir().join("commandagent-issue1610-probe-3011.lock");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .unwrap_or_else(|err| panic!("could not open 3011 lock {}: {err}", path.display()));
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        // SAFETY: `file` is an open descriptor owned by this guard; flock only
        // uses its descriptor and keeps no pointer.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            break;
        }
        let err = std::io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN)
        {
            if Instant::now() >= deadline {
                panic!("could not get the 3011 lock within 120s; another test holds it");
            }
            std::thread::sleep(Duration::from_millis(25));
            continue;
        }
        panic!("could not get the 3011 lock: {err}");
    }
    Probe3011Guard {
        _thread: thread,
        _file: file,
    }
}
