use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

mod capture;
use capture::Capture;
mod group_cleanup;

#[cfg(test)]
#[path = "../tests/support/hanging_fake.rs"]
pub(crate) mod hanging_fake;

pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(20);
const DEFAULT_TIMEOUT_KILL_GRACE: Duration = Duration::from_millis(50);
pub const USER_INTERRUPT_KILL_GRACE: Duration = Duration::from_secs(5);
pub const DEFAULT_STREAM_LIMIT_BYTES: usize = 8 * 1024 * 1024;
pub const DEFAULT_EOF_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundedProcessOptions {
    pub stream_limit_bytes: usize,
    pub user_interrupt_grace: Duration,
    pub timeout_kill_grace: Duration,
    pub eof_drain_timeout: Duration,
}

impl Default for BoundedProcessOptions {
    fn default() -> Self {
        Self {
            stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
            user_interrupt_grace: USER_INTERRUPT_KILL_GRACE,
            timeout_kill_grace: DEFAULT_TIMEOUT_KILL_GRACE,
            eof_drain_timeout: DEFAULT_EOF_DRAIN_TIMEOUT,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredServerChild {
    pub pid: u32,
    pub command: String,
    pub origin_phase: String,
    pub workspace_root: PathBuf,
}

static SERVER_CHILDREN: OnceLock<Mutex<Vec<RegisteredServerChild>>> = OnceLock::new();

fn server_children() -> &'static Mutex<Vec<RegisteredServerChild>> {
    SERVER_CHILDREN.get_or_init(|| Mutex::new(Vec::new()))
}

#[cfg(test)]
pub(crate) fn poison_server_child_registry_for_test() {
    let _ = std::thread::spawn(|| {
        let _held = server_children().lock().unwrap();
        panic!("test poison server child registry");
    })
    .join();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundedProcessOutcomeKind {
    Exited,
    TimedOut,
    Cancelled,
    CommandAbortedByUser,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedProcessSeam {
    pub line: Range<usize>,
    pub head_content_end: usize,
    pub tail_content_start: usize,
    pub tail_content_end: usize,
    pub total_bytes: u64,
}

#[derive(Debug)]
pub struct BoundedProcessOutput {
    pub kind: BoundedProcessOutcomeKind,
    pub status: Option<ExitStatus>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub elapsed: Duration,
    pub stdout_dropped_bytes: u64,
    pub stderr_dropped_bytes: u64,
    pub stdout_seam: Option<BoundedProcessSeam>,
    pub stderr_seam: Option<BoundedProcessSeam>,
}

impl BoundedProcessOutput {
    pub fn success(&self) -> bool {
        self.kind == BoundedProcessOutcomeKind::Exited
            && self.status.is_some_and(|status| status.success())
    }
}

pub fn spawn_child(command: &mut Command) -> io::Result<Child> {
    apply_child_env_allowlist(command);
    configure_child_session(command);
    command.spawn()
}

fn apply_child_env_allowlist(command: &mut Command) {
    let explicit_env = command
        .get_envs()
        .map(|(key, value)| (key.to_os_string(), value.map(|value| value.to_os_string())))
        .collect::<Vec<_>>();
    command.env_clear();
    for (key, value) in std::env::vars_os() {
        if child_env_allowed(&key, EnvSource::Parent) {
            command.env(key, value);
        }
    }
    for (key, value) in explicit_env {
        match value {
            Some(value) if child_env_allowed(&key, EnvSource::Explicit) => {
                command.env(key, value);
            }
            Some(_) => {}
            None => {
                command.env_remove(key);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnvSource {
    Parent,
    Explicit,
}

fn child_env_allowed(key: &std::ffi::OsStr, source: EnvSource) -> bool {
    let Some(key) = key.to_str() else {
        return false;
    };
    matches!(key, "PATH" | "HOME" | "LANG" | "TERM")
        || (source == EnvSource::Parent && matches!(key, "RUSTUP_HOME" | "CARGO_HOME"))
        || key.starts_with("LC_")
        || key.starts_with("npm_config_")
        || (source == EnvSource::Parent && crate::tools::workspace_scope::env::passes(key))
        || (source == EnvSource::Explicit
            && (matches!(
                key,
                "NODE_ENV"
                    | "NODE_OPTIONS"
                    | "NODE_PATH"
                    | "PLAYWRIGHT_BROWSERS_PATH"
                    | "NEXT_TELEMETRY_DISABLED"
                    | "PORT"
                    | "TMPDIR"
            ) || [
                "COMMANDAGENT_FOREIGN_TOOLCHAIN_ROOT",
                "COMMANDAGENT_FOREIGN_TOOLCHAIN_EVENTS",
            ]
            .iter()
            .any(|current| crate::env_compat::matches_current_or_legacy(key, current))))
        || (source == EnvSource::Explicit && test_control_env_allowed(key))
}

#[cfg(test)]
fn test_control_env_allowed(key: &str) -> bool {
    [
        "COMMANDAGENT_BROWSER_PROBE_MOCK_CHILD",
        "COMMANDAGENT_BROWSER_PROBE_MOCK_PORT",
        "COMMANDAGENT_BROWSER_PROBE_MOCK_STATUS",
        "COMMANDAGENT_BROWSER_PROBE_MOCK_DELAY_MS",
        "STAGE_SESSION_WORLD",
        "STAGE_SESSION_ROLE",
        "COMMANDAGENT_ADAPTER_CONFIG_ROOT",
        "COMMANDAGENT_NO_INTERRUPT",
    ]
    .iter()
    .any(|current| crate::env_compat::matches_current_or_legacy(key, current))
}

#[cfg(not(test))]
fn test_control_env_allowed(_key: &str) -> bool {
    false
}

pub fn register_server_child(
    child: &Child,
    command: impl Into<String>,
    origin_phase: impl Into<String>,
    workspace_root: &Path,
) {
    let entry = RegisteredServerChild {
        pid: child.id(),
        command: command.into(),
        origin_phase: origin_phase.into(),
        workspace_root: workspace_root.to_path_buf(),
    };
    let mut children = server_children()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    children.retain(|child| child.pid != entry.pid);
    children.push(entry);
}

pub fn unregister_server_child(pid: u32) {
    let mut children = server_children()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    children.retain(|child| child.pid != pid);
}

pub fn registered_server_child(pid: u32) -> Option<RegisteredServerChild> {
    server_children()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .find(|child| child.pid == pid)
        .cloned()
}

pub fn reap_registered_server_child(
    pid: u32,
    eval_events_path: Option<&Path>,
    reason: &str,
) -> bool {
    let Some(child) = registered_server_child(pid) else {
        return false;
    };
    let reaped = terminate_process_group_by_pid(pid).is_ok();
    unregister_server_child(pid);
    emit_server_reaped(eval_events_path, &child, reason, reaped);
    reaped
}

pub fn reap_registered_server_children_for_workspace(
    eval_events_path: Option<&Path>,
    reason: &str,
    workspace_root: &Path,
) -> usize {
    let children = {
        let mut guard = server_children()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut remaining = Vec::new();
        let mut matched = Vec::new();
        for child in std::mem::take(&mut *guard) {
            if same_workspace_root(&child.workspace_root, workspace_root) {
                matched.push(child);
            } else {
                remaining.push(child);
            }
        }
        *guard = remaining;
        matched
    };
    reap_server_children(children, eval_events_path, reason)
}

fn reap_server_children(
    children: Vec<RegisteredServerChild>,
    eval_events_path: Option<&Path>,
    reason: &str,
) -> usize {
    let mut count = 0usize;
    for child in children {
        let reaped = terminate_process_group_by_pid(child.pid).is_ok();
        if reaped {
            count += 1;
        }
        emit_server_reaped(eval_events_path, &child, reason, reaped);
    }
    count
}

fn same_workspace_root(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn emit_server_reaped(
    eval_events_path: Option<&Path>,
    child: &RegisteredServerChild,
    reason: &str,
    ok: bool,
) {
    crate::eval_events::emit(
        eval_events_path,
        json!({
            "event": "server_reaped",
            "pid": child.pid,
            "command": child.command,
            "origin_phase": child.origin_phase,
            "workspace_root": child.workspace_root.display().to_string(),
            "reason": reason,
            "ok": ok,
        }),
    );
}

pub fn run_with_timeout(
    command: &mut Command,
    timeout: Duration,
) -> io::Result<BoundedProcessOutput> {
    run_with_timeout_and_cancel(command, timeout, || false)
}

pub fn run_with_timeout_and_cancel<F>(
    command: &mut Command,
    timeout: Duration,
    is_cancelled: F,
) -> io::Result<BoundedProcessOutput>
where
    F: Fn() -> bool,
{
    run_with_timeout_cancel_and_force(command, timeout, is_cancelled, || false)
}

pub fn run_with_timeout_cancel_and_force<F, G>(
    command: &mut Command,
    timeout: Duration,
    is_cancelled: F,
    is_force_cancelled: G,
) -> io::Result<BoundedProcessOutput>
where
    F: Fn() -> bool,
    G: Fn() -> bool,
{
    run_with_timeout_and_options(
        command,
        timeout,
        is_cancelled,
        is_force_cancelled,
        BoundedProcessOptions::default(),
    )
}

pub fn run_with_timeout_and_options<F, G>(
    command: &mut Command,
    timeout: Duration,
    is_cancelled: F,
    is_force_cancelled: G,
    options: BoundedProcessOptions,
) -> io::Result<BoundedProcessOutput>
where
    F: Fn() -> bool,
    G: Fn() -> bool,
{
    crate::tui::status_bus::publish_command_started(command, timeout);
    let child = match spawn_child(command) {
        Ok(child) => child,
        Err(err) => {
            crate::tui::status_bus::publish_command_finished();
            return Err(err);
        }
    };
    let output = wait_with_timeout_cancel_force_grace_options_and_clock(
        child,
        timeout,
        is_cancelled,
        is_force_cancelled,
        options,
        &SystemGraceClock,
    );
    crate::tui::status_bus::publish_command_finished();
    output
}

pub fn wait_with_timeout(child: Child, timeout: Duration) -> io::Result<BoundedProcessOutput> {
    wait_with_timeout_and_cancel(child, timeout, || false)
}

pub fn wait_with_timeout_and_cancel<F>(
    child: Child,
    timeout: Duration,
    is_cancelled: F,
) -> io::Result<BoundedProcessOutput>
where
    F: Fn() -> bool,
{
    wait_with_timeout_cancel_and_force(child, timeout, is_cancelled, || false)
}

pub fn wait_with_timeout_cancel_and_force<F, G>(
    child: Child,
    timeout: Duration,
    is_cancelled: F,
    is_force_cancelled: G,
) -> io::Result<BoundedProcessOutput>
where
    F: Fn() -> bool,
    G: Fn() -> bool,
{
    wait_with_timeout_cancel_force_and_grace(
        child,
        timeout,
        is_cancelled,
        is_force_cancelled,
        USER_INTERRUPT_KILL_GRACE,
    )
}

pub fn wait_with_timeout_and_options<F, G>(
    child: Child,
    timeout: Duration,
    is_cancelled: F,
    is_force_cancelled: G,
    options: BoundedProcessOptions,
) -> io::Result<BoundedProcessOutput>
where
    F: Fn() -> bool,
    G: Fn() -> bool,
{
    wait_with_timeout_cancel_force_grace_options_and_clock(
        child,
        timeout,
        is_cancelled,
        is_force_cancelled,
        options,
        &SystemGraceClock,
    )
}

fn wait_with_timeout_cancel_force_and_grace<F, G>(
    child: Child,
    timeout: Duration,
    is_cancelled: F,
    is_force_cancelled: G,
    user_interrupt_grace: Duration,
) -> io::Result<BoundedProcessOutput>
where
    F: Fn() -> bool,
    G: Fn() -> bool,
{
    wait_with_timeout_cancel_force_grace_and_clock(
        child,
        timeout,
        is_cancelled,
        is_force_cancelled,
        user_interrupt_grace,
        &SystemGraceClock,
    )
}

fn wait_with_timeout_cancel_force_grace_and_clock<F, G, C>(
    child: Child,
    timeout: Duration,
    is_cancelled: F,
    is_force_cancelled: G,
    user_interrupt_grace: Duration,
    grace_clock: &C,
) -> io::Result<BoundedProcessOutput>
where
    F: Fn() -> bool,
    G: Fn() -> bool,
    C: GraceClock,
{
    let options = BoundedProcessOptions {
        user_interrupt_grace,
        ..BoundedProcessOptions::default()
    };
    wait_with_timeout_cancel_force_grace_options_and_clock(
        child,
        timeout,
        is_cancelled,
        is_force_cancelled,
        options,
        grace_clock,
    )
}

fn wait_with_timeout_cancel_force_grace_options_and_clock<F, G, C>(
    mut child: Child,
    timeout: Duration,
    is_cancelled: F,
    is_force_cancelled: G,
    options: BoundedProcessOptions,
    grace_clock: &C,
) -> io::Result<BoundedProcessOutput>
where
    F: Fn() -> bool,
    G: Fn() -> bool,
    C: GraceClock,
{
    let started = Instant::now();
    let mut reaped = false;
    let mut capture = Capture::new(options.stream_limit_bytes);
    if let Err(error) = capture.start(&mut child) {
        return finish_abnormal(&mut child, &mut capture, &mut reaped, error);
    }
    let timeout_force_cancelled = || false;
    loop {
        let progress = capture.progress();
        if let Some(error) = capture.read_error() {
            return finish_abnormal(&mut child, &mut capture, &mut reaped, error);
        }
        match child_exited_without_reaping(&mut child) {
            Ok(true) if capture.all_finished() => {
                let _ = group_cleanup::stop_leftover_group(
                    &mut child,
                    options.timeout_kill_grace,
                    &is_force_cancelled,
                    grace_clock,
                );
                let status = match reap_child(&mut child) {
                    Ok(status) => {
                        reaped = true;
                        status
                    }
                    Err(error) => {
                        return finish_abnormal(&mut child, &mut capture, &mut reaped, error);
                    }
                };
                capture.join_finished();
                if let Some(error) = capture.read_error() {
                    return finish_abnormal(&mut child, &mut capture, &mut reaped, error);
                }
                return Ok(capture.take_output(
                    BoundedProcessOutcomeKind::Exited,
                    Some(status),
                    started.elapsed(),
                ));
            }
            Ok(_) => {}
            Err(error) => {
                return finish_abnormal(&mut child, &mut capture, &mut reaped, error);
            }
        }
        if is_cancelled() {
            return stop_child_and_collect(
                &mut child,
                &mut capture,
                &mut reaped,
                StopRequest {
                    kind: BoundedProcessOutcomeKind::CommandAbortedByUser,
                    grace: options.user_interrupt_grace,
                    drain_timeout: options.eof_drain_timeout,
                    started,
                },
                &is_force_cancelled,
                grace_clock,
            );
        }
        if started.elapsed() >= timeout {
            return stop_child_and_collect(
                &mut child,
                &mut capture,
                &mut reaped,
                StopRequest {
                    kind: BoundedProcessOutcomeKind::TimedOut,
                    grace: options.timeout_kill_grace,
                    drain_timeout: options.eof_drain_timeout,
                    started,
                },
                &timeout_force_cancelled,
                grace_clock,
            );
        }
        if capture.has_active_reader() {
            capture.wait_for_progress(progress, DEFAULT_POLL_INTERVAL);
        } else {
            thread::sleep(DEFAULT_POLL_INTERVAL);
        }
    }
}

struct StopRequest {
    kind: BoundedProcessOutcomeKind,
    grace: Duration,
    drain_timeout: Duration,
    started: Instant,
}

fn stop_child_and_collect<G, C>(
    child: &mut Child,
    capture: &mut Capture,
    reaped: &mut bool,
    request: StopRequest,
    is_force_cancelled: &G,
    grace_clock: &C,
) -> io::Result<BoundedProcessOutput>
where
    G: Fn() -> bool,
    C: GraceClock,
{
    let stop_started = grace_clock.mark();
    let finished = {
        let capture_ref = &*capture;
        terminate_process_group_with_grace(
            child,
            request.grace,
            is_force_cancelled,
            |child: &mut Child| {
                let exited = child_exited_without_reaping(child)?;
                if exited && !capture_ref.all_finished() {
                    record_event("child-exited-unreaped");
                }
                Ok(exited && capture_ref.all_finished())
            },
            grace_clock,
            false,
        )
    };
    let finished = match finished {
        Ok(finished) => finished,
        Err(error) => return finish_abnormal(child, capture, reaped, error),
    };
    if finished {
        let remaining_grace = request
            .grace
            .saturating_sub(grace_clock.elapsed(stop_started));
        let _ = group_cleanup::stop_leftover_group(
            child,
            remaining_grace,
            is_force_cancelled,
            grace_clock,
        );
    }
    if !finished {
        capture.wait_until_finished(request.drain_timeout);
    }
    let status = match reap_child(child) {
        Ok(status) => {
            *reaped = true;
            status
        }
        Err(error) => return finish_abnormal(child, capture, reaped, error),
    };
    capture.detach_and_join();
    if let Some(error) = capture.read_error() {
        return Err(error);
    }
    Ok(capture.take_output(request.kind, Some(status), request.started.elapsed()))
}

fn finish_abnormal(
    child: &mut Child,
    capture: &mut Capture,
    reaped: &mut bool,
    error: io::Error,
) -> io::Result<BoundedProcessOutput> {
    if is_echild(&error) {
        *reaped = true;
    } else if !*reaped {
        kill_process_group_and_child(child);
        #[cfg(unix)]
        group_cleanup::wait_for_group_gone(child.id());
        match reap_child(child) {
            Ok(_) => *reaped = true,
            Err(reap_error) if is_echild(&reap_error) => *reaped = true,
            Err(_) => {}
        }
    }
    capture.detach_and_join();
    Err(error)
}

fn reap_child(child: &mut Child) -> io::Result<ExitStatus> {
    record_event("reap");
    #[cfg(all(test, unix))]
    if matches!(child_exited_without_reaping(child), Ok(true)) {
        record_event("reap-exited-unreaped");
    }
    child.wait()
}

fn child_exited_without_reaping(child: &mut Child) -> io::Result<bool> {
    #[cfg(unix)]
    {
        loop {
            let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
            // SAFETY: `info` is a valid writable `siginfo_t` and `child.id()` is
            // this child's own pid; `WNOWAIT` observes the exit without reaping.
            let result = unsafe {
                libc::waitid(
                    libc::P_PID,
                    child.id() as libc::id_t,
                    info.as_mut_ptr(),
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if result == 0 {
                // SAFETY: `waitid` returned 0 and initialized `info`.
                let info = unsafe { info.assume_init() };
                return Ok(info.si_signo == libc::SIGCHLD);
            }
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
    }
    #[cfg(not(unix))]
    {
        Ok(child.try_wait()?.is_some())
    }
}

fn is_echild(error: &io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(libc::ECHILD)
    }
    #[cfg(not(unix))]
    {
        let _ = error;
        false
    }
}

pub fn terminate_process_group(child: &mut Child) {
    let _ = terminate_process_group_with_grace(
        child,
        DEFAULT_TIMEOUT_KILL_GRACE,
        || false,
        |child: &mut Child| Ok(child.try_wait().ok().flatten().is_some()),
        &SystemGraceClock,
        false,
    );
}

/// Resolves a spawned child PID into a process-group id that is safe to
/// signal with a negative `kill` target. The child is spawned with
/// `setsid()`, so its PID equals its group id, but `-1` would signal
/// every signalable process and `0`/`1` would target the caller or init.
///
/// This is a value-returning selector, so cargo-mutants can replace the whole
/// body with `Some(1)` (Issue #673). It is listed in `.cargo/mutants.toml`, and
/// every `kill` caller re-checks the converted target with a non-mutatable
/// `assert!(-pgid < -1)` in the function that calls `kill`.
#[cfg(unix)]
fn signalable_process_group(pid: u32) -> Option<i32> {
    let pgid = i32::try_from(pid).ok()?;
    (pgid > 1).then_some(pgid)
}

pub fn terminate_process_group_by_pid(pid: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        let Some(pgid) = signalable_process_group(pid) else {
            return Err(io::Error::other(
                "refusing to signal a process group outside the child range",
            ));
        };
        // Last, non-mutatable defense (Issue #673). cargo-mutants does not
        // rewrite comparisons inside `assert!`, and this is written directly in
        // the function that calls `kill`, so a mutated selector (`Some(0)`,
        // `Some(1)`, `Some(-1)`) panics here instead of executing `kill(0, ...)`
        // (the caller's own group) or `kill(-1, ...)` (every signalable
        // process). The `Err` path above is unchanged.
        assert!(
            -pgid < -1,
            "refusing to signal a process group outside the child range"
        );
        // SAFETY: `pgid` is greater than 1 and derived from a child spawned
        // with `setsid()`, so `-pgid` names only that child's own
        // process group, never pid 0/1 or the caller's group.
        unsafe {
            libc::kill(-pgid, libc::SIGTERM);
        }
        thread::sleep(DEFAULT_TIMEOUT_KILL_GRACE);
        // SAFETY: same checked group identifier as the SIGTERM above.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        Err(io::Error::other(
            "process-group reaping by pid is only supported on Unix",
        ))
    }
}

trait GraceClock {
    type Mark: Copy;

    fn mark(&self) -> Self::Mark;
    fn elapsed(&self, mark: Self::Mark) -> Duration;
    fn wait(&self, duration: Duration);
}

struct SystemGraceClock;

impl GraceClock for SystemGraceClock {
    type Mark = Instant;

    fn mark(&self) -> Self::Mark {
        Instant::now()
    }

    fn elapsed(&self, mark: Self::Mark) -> Duration {
        mark.elapsed()
    }

    fn wait(&self, duration: Duration) {
        thread::sleep(duration);
    }
}

fn terminate_process_group_with_grace<F, C, P>(
    child: &mut Child,
    grace: Duration,
    is_force_cancelled: F,
    mut is_finished: P,
    clock: &C,
    skip_grace_on_missing_group: bool,
) -> io::Result<bool>
where
    F: Fn() -> bool,
    C: GraceClock,
    P: FnMut(&mut Child) -> io::Result<bool>,
{
    #[cfg(unix)]
    {
        if let Some(pgid) = signalable_process_group(child.id()) {
            // Last, non-mutatable defense (Issue #673), written directly in the
            // function that calls `kill`.
            assert!(
                -pgid < -1,
                "refusing to signal a process group outside the child range"
            );
            record_event("term");
            // SAFETY: `pgid` is greater than 1 and was created with
            // `configure_child_session()` for this child, so `-pgid` targets
            // only the child's process group, never pid 0/1 or the caller's.
            let result = unsafe { libc::kill(-pgid, libc::SIGTERM) };
            // Only cleanup treats a missing group as finished. Timeout and
            // cancel callers keep the original flow: check is_finished, use
            // the grace, and end at kill_process_group_and_child.
            if skip_grace_on_missing_group && result == -1 {
                let error = io::Error::last_os_error().raw_os_error();
                if error == Some(libc::ESRCH) || error == Some(libc::EPERM) {
                    return Ok(true);
                }
            }
        }
    }
    let grace_started = clock.mark();
    loop {
        if is_finished(&mut *child)? {
            return Ok(true);
        }
        if is_force_cancelled() || clock.elapsed(grace_started) >= grace {
            break;
        }
        let remaining = grace.saturating_sub(clock.elapsed(grace_started));
        clock.wait(DEFAULT_POLL_INTERVAL.min(remaining));
    }
    kill_process_group_and_child(child);
    #[cfg(unix)]
    group_cleanup::wait_for_group_gone(child.id());
    Ok(false)
}

fn kill_process_group_and_child(child: &mut Child) {
    record_event("kill");
    #[cfg(unix)]
    {
        if let Some(pgid) = signalable_process_group(child.id()) {
            // Last, non-mutatable defense (Issue #673), written directly in the
            // function that calls `kill`.
            assert!(
                -pgid < -1,
                "refusing to signal a process group outside the child range"
            );
            // SAFETY: `pgid` is greater than 1 and was created with
            // `configure_child_session()` for this child, so `-pgid` targets
            // only the child's process group, never pid 0/1 or the caller's.
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
}

#[cfg(test)]
mod event_log {
    use std::cell::RefCell;

    thread_local! {
        static EVENTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    pub(crate) fn record(event: &str) {
        EVENTS.with(|events| events.borrow_mut().push(event.to_string()));
    }

    pub(crate) fn clear() {
        EVENTS.with(|events| events.borrow_mut().clear());
    }

    pub(crate) fn snapshot() -> Vec<String> {
        EVENTS.with(|events| events.borrow().clone())
    }
}

#[cfg(test)]
fn record_event(event: &str) {
    event_log::record(event);
}

#[cfg(not(test))]
fn record_event(_event: &str) {}

/// Put the child in a new session, and so a new process group, with no
/// controlling terminal (Issue #667).
///
/// `setsid()` sets both the session id and the process-group id to the child's
/// pid, so the child's group id still equals its pid and
/// `terminate_process_group*` keeps signalling exactly the child's own group
/// with `-pid`. Dropping the controlling terminal is the point: the kernel only
/// allows `TIOCSTI` when the fd names the caller's controlling terminal, so a
/// child in its own session can no longer inject keystrokes into the terminal
/// the caller was started from (`/dev/tty` also stops resolving for it).
///
/// This replaces `Command::process_group(0)`: `setsid()` fails with `EPERM` for a
/// process that is already a process-group leader, so the two cannot be combined
/// and `setsid()` alone provides the group. Losing the controlling terminal also
/// makes a terminal stdin readable, so [`detach_terminal_stdin`] points it at
/// `/dev/null` in the same `pre_exec`.
fn configure_child_session(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `pre_exec` runs after fork and before exec. The closure calls
        // only `setsid`, `isatty`, `open`, `dup2`, and `close`; it does not
        // allocate, lock, or log. A forked child is never a process-group leader
        // (its pid is new), so `setsid` cannot fail with `EPERM`.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                detach_terminal_stdin()
            });
        }
    }
    #[cfg(not(unix))]
    {
        let _ = command;
    }
}

/// Replace a terminal standard input with `/dev/null` in the freshly forked
/// child.
///
/// Before `setsid()` the child sat in a background process group of the caller's
/// session, so a read from the terminal was refused with `SIGTTIN` (or `EIO`
/// once that signal is ignored). After `setsid()` the child has no controlling
/// terminal, so the job-control check no longer applies and a read would succeed,
/// letting a command read the keys the user types during a run. Pointing a
/// terminal stdin at `/dev/null` restores a non-readable stdin. A stdin that is
/// not a terminal (`Stdio::null()`, a pipe, or a file) is left unchanged, as are
/// every standard output and error.
///
/// # pre_exec contract
///
/// This runs between `fork` and `exec`, so it uses only `isatty`, `open`,
/// `dup2`, and `close` and never allocates, locks, or logs. Errors are built with
/// [`std::io::Error::last_os_error`], which does not allocate.
#[cfg(unix)]
fn detach_terminal_stdin() -> std::io::Result<()> {
    // SAFETY: this is the classic `isatty`/`open`/`dup2`/`close` sequence on the
    // child's own descriptors; the path is a fixed static C string.
    unsafe {
        if libc::isatty(0) != 1 {
            return Ok(());
        }
        let devnull = libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY);
        if devnull < 0 {
            return Err(std::io::Error::last_os_error());
        }
        if libc::dup2(devnull, 0) < 0 {
            let error = std::io::Error::last_os_error();
            libc::close(devnull);
            return Err(error);
        }
        if devnull != 0 {
            libc::close(devnull);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::capture::{ReadFault, fault_injection};
    use super::*;
    use crate::cli_pack::tests::own_process;
    use std::process::Stdio;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Test-only upper bound for children expected to terminate on their own. It
    // only waits for child completion; a fast child returns immediately, so
    // load no longer turns a pass into a timeout and the bound never becomes
    // the reason a run is accepted.
    const TEST_TIMEOUT: Duration = Duration::from_secs(30);

    /// The parent still sees none of `keys`' dummy values at the moment the child,
    /// which was given them, holds. Synchronized by the hold, not by a sleep.
    fn parent_sees_none_of(keys: &[(&str, &str)]) {
        for (key, dummy) in keys {
            assert_ne!(
                std::env::var_os(key).as_deref(),
                Some(std::ffi::OsStr::new(dummy)),
                "the parent process must not see the child's {key}"
            );
        }
    }

    #[test]
    fn run_with_timeout_kills_hanging_child() {
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("sleep 5")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let output = run_with_timeout(&mut command, Duration::from_millis(100)).unwrap();
        assert_eq!(output.kind, BoundedProcessOutcomeKind::TimedOut);
        assert!(output.elapsed < Duration::from_secs(2), "{output:?}");
    }

    /// The child holds with its dummy variables set, and the parent checks, at that instant,
    /// that none of them reached it. A parent that had the values would fail this.
    #[test]
    fn child_env_isolation_does_not_leak_to_parent_while_child_holds_env() {
        const TEST: &str = "bounded_process::tests::child_env_isolation_does_not_leak_to_parent_while_child_holds_env";
        const KEYS: [(&str, &str); 2] = [
            ("OPENAI_API_KEY", "dummy-openai-secret"),
            ("PLAYWRIGHT_BROWSERS_PATH", "/opt/child-browsers"),
        ];
        own_process::run_holding_with_env(
            TEST,
            || {
                for (key, value) in KEYS {
                    assert_eq!(
                        std::env::var_os(key).as_deref(),
                        Some(std::ffi::OsStr::new(value)),
                        "the child must see its own {key}"
                    );
                }
                own_process::hold();
            },
            &KEYS,
            &[],
            || parent_sees_none_of(&KEYS),
        );
    }

    #[test]
    fn child_env_uses_allowlist_without_provider_keys() {
        const TEST: &str = "bounded_process::tests::child_env_uses_allowlist_without_provider_keys";
        const KEYS: [(&str, &str); 4] = [
            ("OLLAMA_API_KEY", "ollama-secret"),
            ("GEMINI_API_KEY", "gemini-secret"),
            ("OPENAI_API_KEY", "openai-secret"),
            ("COMMANDAGENT_TEST_UNRELATED_PARENT_SECRET", "parent-secret"),
        ];
        own_process::run_holding_with_env(
            TEST,
            || {
                let cache_dir = tempfile::tempdir().unwrap();
                let mut command = Command::new("sh");
                command
                    .arg("-c")
                    .arg("env | sort")
                    .env("NODE_ENV", "test")
                    .env("npm_config_cache", cache_dir.path())
                    .env("GEMINI_API_KEY", "explicit-secret")
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());

                let output = run_with_timeout(&mut command, TEST_TIMEOUT).unwrap();

                assert_eq!(output.kind, BoundedProcessOutcomeKind::Exited, "{output:?}");
                assert!(output.success(), "{output:?}");
                let env = String::from_utf8(output.stdout).unwrap();
                assert!(env.contains("PATH="), "{env}");
                assert!(env.contains("NODE_ENV=test"), "{env}");
                assert!(env.contains("npm_config_cache="), "{env}");
                assert!(!env.contains("OLLAMA_API_KEY"), "{env}");
                assert!(!env.contains("GEMINI_API_KEY"), "{env}");
                assert!(!env.contains("OPENAI_API_KEY"), "{env}");
                assert!(
                    !env.contains("COMMANDAGENT_TEST_UNRELATED_PARENT_SECRET"),
                    "{env}"
                );
                own_process::hold();
            },
            &KEYS,
            &[],
            || parent_sees_none_of(&KEYS),
        );
    }

    fn child_env_dump(command: &mut Command) -> String {
        command
            .arg("-c")
            .arg("env | sort")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = run_with_timeout(command, TEST_TIMEOUT).unwrap();
        assert!(output.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    #[test]
    fn explicit_playwright_browsers_path_reaches_child() {
        const TEST: &str =
            "bounded_process::tests::explicit_playwright_browsers_path_reaches_child";
        const KEYS: [(&str, &str); 1] = [("PLAYWRIGHT_BROWSERS_PATH", "/opt/parent-browsers")];
        own_process::run_with_env(
            TEST,
            || {
                let mut command = Command::new("sh");
                command.env("PLAYWRIGHT_BROWSERS_PATH", "/opt/explicit-browsers");
                let env = child_env_dump(&mut command);
                assert!(
                    env.contains("PLAYWRIGHT_BROWSERS_PATH=/opt/explicit-browsers"),
                    "{env}"
                );
            },
            &KEYS,
            &[],
        );
    }

    #[test]
    fn parent_only_playwright_browsers_path_does_not_reach_child() {
        const TEST: &str =
            "bounded_process::tests::parent_only_playwright_browsers_path_does_not_reach_child";
        const KEYS: [(&str, &str); 1] = [("PLAYWRIGHT_BROWSERS_PATH", "/opt/parent-browsers")];
        own_process::run_with_env(
            TEST,
            || {
                let env = child_env_dump(&mut Command::new("sh"));
                assert!(!env.contains("PLAYWRIGHT_BROWSERS_PATH"), "{env}");
            },
            &KEYS,
            &[],
        );
    }

    #[test]
    fn explicit_secret_variables_do_not_reach_child() {
        const TEST: &str = "bounded_process::tests::explicit_secret_variables_do_not_reach_child";
        own_process::run_with_env(
            TEST,
            || {
                let mut command = Command::new("sh");
                command
                    .env("OPENAI_API_KEY", "explicit-openai-secret")
                    .env("PLAYWRIGHT_BROWSERS_PATH", "/opt/explicit-browsers");
                let env = child_env_dump(&mut command);
                assert!(!env.contains("OPENAI_API_KEY"), "{env}");
                assert!(!env.contains("explicit-openai-secret"), "{env}");
            },
            &[],
            &[],
        );
    }

    /// The two states are two child processes of this one: the set child and the unset
    /// child. Neither state is ever made in the process the other tests share. The child
    /// asserts the state it was started with, so the same body serves both.
    #[test]
    fn probe_command_forwards_playwright_browsers_path_only_when_set() {
        const TEST: &str =
            "bounded_process::tests::probe_command_forwards_playwright_browsers_path_only_when_set";
        own_process::run_with_env(
            TEST,
            probe_asserts_the_state_it_was_given,
            &[("PLAYWRIGHT_BROWSERS_PATH", "/opt/parent-browsers")],
            &[],
        );
        own_process::run_with_env(
            TEST,
            probe_asserts_the_state_it_was_given,
            &[],
            &["PLAYWRIGHT_BROWSERS_PATH"],
        );
    }

    fn probe_asserts_the_state_it_was_given() {
        use crate::minimal_loop::interaction_probe::playwright_browsers_path_env;

        let pairs = playwright_browsers_path_env();
        if std::env::var_os("PLAYWRIGHT_BROWSERS_PATH").is_some() {
            assert_eq!(pairs.len(), 1, "{pairs:?}");
            assert_eq!(pairs[0].0, "PLAYWRIGHT_BROWSERS_PATH");
            assert_eq!(pairs[0].1, "/opt/parent-browsers");
        } else {
            assert!(pairs.is_empty(), "{pairs:?}");
        }
    }

    /// As the probe above: the set child and the unset child, each started with its state
    /// given through `Command`, so the setup command's child sees the parent's value.
    #[test]
    fn setup_command_forwards_playwright_browsers_path_only_when_set() {
        const TEST: &str =
            "bounded_process::tests::setup_command_forwards_playwright_browsers_path_only_when_set";
        own_process::run_with_env(
            TEST,
            setup_asserts_the_state_it_was_given,
            &[("PLAYWRIGHT_BROWSERS_PATH", "/opt/parent-browsers")],
            &[],
        );
        own_process::run_with_env(
            TEST,
            setup_asserts_the_state_it_was_given,
            &[],
            &["PLAYWRIGHT_BROWSERS_PATH"],
        );
    }

    fn run_setup_child() -> String {
        use crate::minimal_loop::interaction_probe::run_setup_command;

        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("setup.log");
        run_setup_command(
            dir.path(),
            dir.path(),
            std::ffi::OsStr::new("sh"),
            &["-c", "env"],
            &log,
            TEST_TIMEOUT,
        )
        .unwrap();
        std::fs::read_to_string(log.with_extension("out")).unwrap()
    }

    fn setup_asserts_the_state_it_was_given() {
        let env = run_setup_child();
        if std::env::var_os("PLAYWRIGHT_BROWSERS_PATH").is_some() {
            assert!(
                env.contains("PLAYWRIGHT_BROWSERS_PATH=/opt/parent-browsers"),
                "{env}"
            );
        } else {
            assert!(!env.contains("PLAYWRIGHT_BROWSERS_PATH"), "{env}");
        }
    }

    #[test]
    fn child_env_inherits_toolchain_homes_but_not_unknown_variables() {
        const TEST: &str =
            "bounded_process::tests::child_env_inherits_toolchain_homes_but_not_unknown_variables";
        const KEYS: [(&str, &str); 3] = [
            ("RUSTUP_HOME", "/opt/test-rustup"),
            ("CARGO_HOME", "/opt/test-cargo"),
            ("COMMANDAGENT_TEST_UNKNOWN_PARENT_VAR", "unknown"),
        ];
        own_process::run_holding_with_env(
            TEST,
            || {
                let mut command = Command::new("sh");
                command
                    .arg("-c")
                    .arg("env | sort")
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());

                let output = run_with_timeout(&mut command, TEST_TIMEOUT).unwrap();

                assert!(output.success(), "{output:?}");
                let env = String::from_utf8(output.stdout).unwrap();
                assert!(env.contains("RUSTUP_HOME=/opt/test-rustup"), "{env}");
                assert!(env.contains("CARGO_HOME=/opt/test-cargo"), "{env}");
                assert!(
                    !env.contains("COMMANDAGENT_TEST_UNKNOWN_PARENT_VAR"),
                    "{env}"
                );
                own_process::hold();
            },
            &KEYS,
            &[],
            || parent_sees_none_of(&KEYS),
        );
    }

    /// Issue #669: a toolchain installed outside `$HOME` (the official rust
    /// image: `RUSTUP_HOME=/usr/local/rustup`, `CARGO_HOME=/usr/local/cargo`)
    /// must run `cargo --version` through the real OS sandbox wrap. Without the
    /// two variables the rustup proxy looks under `$HOME/.rustup` and fails.
    ///
    /// Ignored by default: it needs an externally provisioned toolchain. The CI
    /// step "Sandboxed cargo with an external toolchain" runs it with
    /// `--ignored --exact`. When run explicitly, a missing prerequisite is a
    /// failure, never a skipped pass.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs RUSTUP_HOME/CARGO_HOME outside $HOME and an OS sandbox backend; run explicitly with --ignored --exact (CI step)"]
    fn sandboxed_cargo_runs_with_toolchain_outside_home() {
        use crate::tools::os_sandbox::{
            self, SandboxAvailability, SandboxMode, SandboxPolicy, SandboxTestState,
        };

        let _state = SandboxTestState::acquire();

        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .expect("HOME must be set to an absolute path to prove the toolchain is outside it");
        let home_real = home.canonicalize().unwrap_or_else(|_| home.clone());
        let outside_home = |name: &str| {
            let path = std::env::var_os(name)
                .map(PathBuf::from)
                .unwrap_or_else(|| panic!("{name} must be set for this explicit run"));
            assert!(path.is_absolute(), "{name} must be absolute: {path:?}");
            let real = path
                .canonicalize()
                .unwrap_or_else(|error| panic!("{name} must exist: {path:?}: {error}"));
            assert!(
                !real.starts_with(&home) && !real.starts_with(&home_real),
                "{name} must resolve outside $HOME: {real:?}"
            );
            real
        };
        outside_home("RUSTUP_HOME");
        outside_home("CARGO_HOME");
        if let SandboxAvailability::Unavailable(reason) = os_sandbox::probe() {
            panic!("no OS sandbox backend for this explicit run: {reason}");
        }

        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        let run_tmp = dir.path().join("run-tmp");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&run_tmp).unwrap();
        os_sandbox::install_for_test(
            SandboxMode::Required,
            SandboxPolicy::with_home(&workspace, &run_tmp, home),
            SandboxAvailability::Available,
        );

        let mut process = Command::new("sh");
        process
            .arg("-c")
            .arg("cargo --version")
            .current_dir(&workspace);
        let mut process = os_sandbox::wrap_command(process).expect("available sandbox wraps");
        process
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let output = run_with_timeout(&mut process, TEST_TIMEOUT).unwrap();

        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.success(), "stdout={stdout:?} stderr={stderr:?}");
        assert!(stdout.starts_with("cargo "), "stdout={stdout:?}");
    }

    #[test]
    fn child_env_unsets_inherited_node_env() {
        let current_exe = std::env::current_exe().unwrap();
        let status = Command::new(current_exe)
            .args([
                "--ignored",
                "--exact",
                "bounded_process::tests::child_env_unsets_inherited_node_env_child",
                "--nocapture",
            ])
            .env("NODE_ENV", "production")
            .status()
            .unwrap();
        assert!(status.success(), "{status}");
    }

    #[test]
    #[ignore]
    fn child_env_unsets_inherited_node_env_child() {
        let mut inherited = Command::new("sh");
        inherited
            .arg("-c")
            .arg("printf '%s' \"${NODE_ENV-unset}\"")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let inherited_output = run_with_timeout(&mut inherited, TEST_TIMEOUT).unwrap();
        assert_eq!(
            inherited_output.kind,
            BoundedProcessOutcomeKind::Exited,
            "{inherited_output:?}"
        );
        assert!(inherited_output.success(), "{inherited_output:?}");
        assert_eq!(inherited_output.stdout, b"unset");

        let mut explicit = Command::new("sh");
        explicit
            .arg("-c")
            .arg("printf '%s' \"${NODE_ENV-unset}\"")
            .env("NODE_ENV", "test")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let explicit_output = run_with_timeout(&mut explicit, TEST_TIMEOUT).unwrap();
        assert_eq!(
            explicit_output.kind,
            BoundedProcessOutcomeKind::Exited,
            "{explicit_output:?}"
        );
        assert!(explicit_output.success(), "{explicit_output:?}");
        assert_eq!(explicit_output.stdout, b"test");
    }

    #[test]
    fn cancelled_child_is_classified_as_user_abort() {
        struct TestGraceClock(std::cell::Cell<Duration>);

        impl GraceClock for TestGraceClock {
            type Mark = Duration;

            fn mark(&self) -> Self::Mark {
                self.0.get()
            }

            fn elapsed(&self, mark: Self::Mark) -> Duration {
                self.0.get().saturating_sub(mark)
            }

            fn wait(&self, duration: Duration) {
                self.0.set(self.0.get() + duration);
            }
        }

        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(format!(
                "trap '' TERM; printf 'ready\\n'; {}",
                hanging_fake::spin()
            ))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let grace_clock = TestGraceClock(std::cell::Cell::new(Duration::ZERO));
        let mut child = spawn_child(&mut command).unwrap();
        let mut ready = [0_u8; 6];
        std::io::Read::read_exact(child.stdout.as_mut().unwrap(), &mut ready).unwrap();
        assert_eq!(&ready, b"ready\n");
        let output = wait_with_timeout_cancel_force_grace_and_clock(
            child,
            Duration::from_secs(30),
            || true,
            || false,
            Duration::from_millis(100),
            &grace_clock,
        )
        .unwrap();

        assert_eq!(output.kind, BoundedProcessOutcomeKind::CommandAbortedByUser);
        assert_eq!(grace_clock.0.get(), Duration::from_millis(100));
        assert_eq!(USER_INTERRUPT_KILL_GRACE, Duration::from_secs(5));
    }

    #[test]
    fn registered_server_children_are_reaped_with_origin_telemetry() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("sleep 5")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = spawn_child(&mut command).unwrap();
        let pid = child.id();

        register_server_child(&child, "npm run dev", "phase-a", dir.path());
        assert_eq!(
            registered_server_child(pid).unwrap().origin_phase,
            "phase-a"
        );

        assert_eq!(
            reap_registered_server_children_for_workspace(
                Some(&events),
                "terminal_guard",
                dir.path()
            ),
            1
        );
        let _ = child.wait();
        assert!(registered_server_child(pid).is_none());
        let event_text = std::fs::read_to_string(events).unwrap();
        assert!(event_text.contains("\"event\":\"server_reaped\""));
        assert!(event_text.contains("\"origin_phase\":\"phase-a\""));
        assert!(event_text.contains("\"reason\":\"terminal_guard\""));
    }

    #[test]
    fn workspace_scoped_reap_preserves_other_run_children() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let events_a = dir_a.path().join("events.jsonl");
        let events_b = dir_b.path().join("events.jsonl");
        let mut command_a = Command::new("sh");
        command_a
            .arg("-c")
            .arg("sleep 5")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut command_b = Command::new("sh");
        command_b
            .arg("-c")
            .arg("sleep 5")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child_a = spawn_child(&mut command_a).unwrap();
        let mut child_b = spawn_child(&mut command_b).unwrap();
        let pid_a = child_a.id();
        let pid_b = child_b.id();

        register_server_child(&child_a, "npm run dev", "phase-a", dir_a.path());
        register_server_child(&child_b, "npm run dev", "phase-b", dir_b.path());

        assert_eq!(
            reap_registered_server_children_for_workspace(
                Some(&events_a),
                "phase_transition",
                dir_a.path()
            ),
            1
        );
        let _ = child_a.wait();
        assert!(registered_server_child(pid_a).is_none());
        assert!(registered_server_child(pid_b).is_some());

        assert_eq!(
            reap_registered_server_children_for_workspace(Some(&events_b), "cleanup", dir_b.path()),
            1
        );
        let _ = child_b.wait();
        assert!(registered_server_child(pid_b).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn process_group_guard_refuses_non_child_group_ids() {
        assert_eq!(signalable_process_group(0), None);
        assert_eq!(signalable_process_group(1), None);
        assert_eq!(signalable_process_group(2), Some(2));
        assert!(terminate_process_group_by_pid(1).is_err());
    }

    /// Issue #673 対処の方向 4: pass 0 (the caller's own group) and 1 (init)
    /// straight to the function that calls `kill`, skipping the selector's own
    /// assertions, so a mutated `signalable_process_group` reaches the
    /// non-mutatable `assert!` in front of `kill` and panics there instead of
    /// signalling. Runs only in the isolated container.
    #[cfg(unix)]
    #[test]
    fn dangerous_value_terminate_process_group_by_pid_refuses_init_and_caller_group() {
        assert!(terminate_process_group_by_pid(0).is_err());
        assert!(terminate_process_group_by_pid(1).is_err());
    }

    /// Issue #673 sentinel test. It exercises a real `kill(-pgid, ...)`, so it
    /// must run only inside the isolated container: it panics unless
    /// `COMMANDAGENT_ISSUE673_CONTAINER=1` is set, and it is `#[ignore]`d so
    /// `cargo test` never runs it in a host process. Docker command (from the
    /// repository root of a container that shares no host PID namespace):
    ///
    /// ```text
    /// COMMANDAGENT_ISSUE673_CONTAINER=1 \
    ///   cargo test --lib -- --ignored --exact \
    ///   bounded_process::tests::dangerous_sentinel_same_uid_other_group_survives
    /// ```
    ///
    /// It proves the scope of the signal: a same-UID process in a **different**
    /// process group survives, while the target child's group and its
    /// grandchild are terminated.
    #[cfg(unix)]
    #[test]
    #[ignore = "run only inside the isolated container (COMMANDAGENT_ISSUE673_CONTAINER=1)"]
    fn dangerous_sentinel_same_uid_other_group_survives() {
        if std::env::var("COMMANDAGENT_ISSUE673_CONTAINER")
            .ok()
            .as_deref()
            != Some("1")
        {
            panic!("run only inside the isolated container");
        }
        use std::os::unix::process::CommandExt;

        // Sentinel: same UID, its own process group, and not the target group.
        let mut sentinel = Command::new("sh");
        sentinel
            .arg("-c")
            .arg("sleep 30")
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut sentinel = sentinel.spawn().expect("spawn the sentinel");

        // Target: a `setsid` child whose `sh` also leaves a grandchild in the
        // same process group.
        let mut target = Command::new("sh");
        target
            .arg("-c")
            .arg("sh -c 'sleep 30' & sleep 30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut target = spawn_child(&mut target).expect("spawn the target");
        let target_pid = target.id();
        thread::sleep(Duration::from_millis(300));

        terminate_process_group_by_pid(target_pid).expect("reap the target group");
        let _ = target.wait();
        assert!(
            !group_exists(target_pid),
            "the target group must be gone after the reap"
        );
        assert!(
            sentinel.try_wait().expect("poll the sentinel").is_none(),
            "the same-UID sentinel in another group must survive"
        );

        let _ = sentinel.kill();
        let _ = sentinel.wait();
    }

    #[cfg(unix)]
    fn group_exists(pgid: u32) -> bool {
        let Ok(pgid) = i32::try_from(pgid) else {
            return false;
        };
        // SAFETY: signal 0 only probes for the group's existence.
        let rc = unsafe { libc::kill(-pgid, 0) };
        rc == 0
    }

    #[cfg(unix)]
    fn child_was_reaped(pid: u32) -> bool {
        let mut status = 0;
        // SAFETY: `waitpid` writes the status of this process's own child pid.
        let result = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, libc::WNOHANG) };
        result == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD)
    }

    #[test]
    fn abnormal_reader_paths_return_error_and_leave_no_child_or_thread() {
        for case in ["spawn-first", "spawn-second", "read-error", "read-panic"] {
            fault_injection::reset();
            let counter = Arc::new(AtomicUsize::new(0));
            fault_injection::set_live_counter(Arc::clone(&counter));
            match case {
                "spawn-first" => fault_injection::fail_spawn_at(1),
                "spawn-second" => fault_injection::fail_spawn_at(2),
                "read-error" => fault_injection::set_read_fault(ReadFault::ReadError),
                "read-panic" => fault_injection::set_read_fault(ReadFault::Panic),
                _ => unreachable!(),
            }
            let mut command = Command::new("sh");
            command
                .arg("-c")
                .arg("sleep 30")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let child = spawn_child(&mut command).unwrap();
            let pid = child.id();

            let result = wait_with_timeout_cancel_force_grace_and_clock(
                child,
                Duration::from_secs(2),
                || false,
                || false,
                Duration::from_millis(100),
                &SystemGraceClock,
            );

            assert!(result.is_err(), "{case}: expected an error");
            assert_eq!(
                counter.load(Ordering::SeqCst),
                0,
                "{case}: a reader thread is still alive"
            );
            #[cfg(unix)]
            assert!(
                child_was_reaped(pid),
                "{case}: child was not killed and reaped"
            );
            fault_injection::reset();
        }
    }

    #[cfg(unix)]
    fn quote_test_path(path: &std::path::Path) -> String {
        format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
    }

    #[cfg(unix)]
    fn wait_for_signal_file(child: &mut Child, path: &std::path::Path, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !path.exists() {
            if Instant::now() >= deadline {
                let _ = terminate_process_group_by_pid(child.id());
                let _ = child.wait();
                panic!("timed out waiting for {what}");
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    fn wait_for_child_exit_without_reaping(child: &mut Child, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match child_exited_without_reaping(child) {
                Ok(true) => return,
                Ok(false) => {}
                Err(error) => {
                    let _ = terminate_process_group_by_pid(child.id());
                    let _ = child.wait();
                    panic!("waitid failed while waiting for {what}: {error}");
                }
            }
            if Instant::now() >= deadline {
                let _ = terminate_process_group_by_pid(child.id());
                let _ = child.wait();
                panic!("timed out waiting for {what}");
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    #[test]
    fn child_stays_zombie_until_after_final_signal_and_is_reaped_last() {
        event_log::clear();
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let ready_path = quote_test_path(&ready);
        let script = format!(
            "sh -c \"trap '' TERM; touch {ready_path}; exec sleep 3\" & while [ ! -e {ready_path} ]; do sleep 0.02; done; exit 0"
        );
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = spawn_child(&mut command).unwrap();
        let pid = child.id();
        wait_for_signal_file(&mut child, &ready, "term-ignoring grandchild ready signal");
        wait_for_child_exit_without_reaping(&mut child, "parent exit before timeout");

        let output = wait_with_timeout_cancel_force_grace_and_clock(
            child,
            Duration::from_millis(300),
            || false,
            || false,
            Duration::from_millis(100),
            &SystemGraceClock,
        )
        .unwrap();

        assert_eq!(output.kind, BoundedProcessOutcomeKind::TimedOut);
        assert!(!output.success());
        let events = event_log::snapshot();
        let position = |name: &str| {
            events
                .iter()
                .position(|event| event == name)
                .unwrap_or_else(|| panic!("missing {name} in {events:?}"))
        };
        let term = position("term");
        let unreaped = position("child-exited-unreaped");
        let kill = position("kill");
        let reap = position("reap");
        assert!(term < unreaped, "{events:?}");
        assert!(unreaped < kill, "{events:?}");
        assert!(kill < reap, "{events:?}");
        assert!(
            events.iter().any(|event| event == "reap-exited-unreaped"),
            "{events:?}"
        );
        assert_eq!(
            events.iter().filter(|event| *event == "reap").count(),
            1,
            "{events:?}"
        );
        assert!(child_was_reaped(pid), "child must be reaped");
    }

    #[cfg(unix)]
    #[test]
    fn reader_threads_do_not_remain_after_any_return_path() {
        fault_injection::reset();
        let counter = Arc::new(AtomicUsize::new(0));
        fault_injection::set_live_counter(Arc::clone(&counter));
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("printf hello")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = spawn_child(&mut command).unwrap();
        let output = wait_with_timeout_cancel_force_grace_and_clock(
            child,
            Duration::from_secs(10),
            || false,
            || false,
            Duration::from_millis(100),
            &SystemGraceClock,
        )
        .unwrap();
        assert_eq!(output.kind, BoundedProcessOutcomeKind::Exited);
        assert_eq!(
            counter.load(Ordering::SeqCst),
            0,
            "the exited path left a reader thread"
        );

        fault_injection::reset();
        let counter = Arc::new(AtomicUsize::new(0));
        fault_injection::set_live_counter(Arc::clone(&counter));
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("(sleep 0.2; printf tail) & exit 0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = spawn_child(&mut command).unwrap();
        let output = wait_with_timeout_and_options(
            child,
            Duration::from_secs(10),
            || false,
            || false,
            BoundedProcessOptions::default(),
        )
        .unwrap();
        assert_eq!(output.kind, BoundedProcessOutcomeKind::Exited);
        assert_eq!(output.stdout, b"tail");
        assert_eq!(
            counter.load(Ordering::SeqCst),
            0,
            "the grandchild EOF path left a reader thread"
        );

        fault_injection::reset();
        let counter = Arc::new(AtomicUsize::new(0));
        fault_injection::set_live_counter(Arc::clone(&counter));
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("sleep 5")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = spawn_child(&mut command).unwrap();
        let output = wait_with_timeout_cancel_force_grace_and_clock(
            child,
            Duration::from_secs(10),
            || true,
            || false,
            Duration::from_millis(100),
            &SystemGraceClock,
        )
        .unwrap();
        assert_eq!(output.kind, BoundedProcessOutcomeKind::CommandAbortedByUser);
        assert_eq!(
            counter.load(Ordering::SeqCst),
            0,
            "the cancelled path left a reader thread"
        );

        fault_injection::reset();
        let counter = Arc::new(AtomicUsize::new(0));
        fault_injection::set_live_counter(Arc::clone(&counter));
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let ready_path = quote_test_path(&ready);
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(format!(
                "python3 -c 'import os,time,sys; os.setsid(); open(sys.argv[1], \"a\").close(); time.sleep(1.2)' {ready_path} & exit 0"
            ))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = spawn_child(&mut command).unwrap();
        wait_for_signal_file(&mut child, &ready, "setsid grandchild ready signal");
        wait_for_child_exit_without_reaping(&mut child, "parent exit before timeout");
        let output = wait_with_timeout_and_options(
            child,
            Duration::from_millis(200),
            || false,
            || false,
            BoundedProcessOptions {
                eof_drain_timeout: Duration::from_millis(100),
                ..BoundedProcessOptions::default()
            },
        )
        .unwrap();
        assert_eq!(output.kind, BoundedProcessOutcomeKind::TimedOut);
        assert_eq!(
            counter.load(Ordering::SeqCst),
            0,
            "the detached path left a reader thread"
        );

        fault_injection::reset();
        let counter = Arc::new(AtomicUsize::new(0));
        fault_injection::set_live_counter(Arc::clone(&counter));
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let ready_path = quote_test_path(&ready);
        let script = format!(
            "sh -c \"trap '' TERM; touch {ready_path}; exec sleep 3\" & while [ ! -e {ready_path} ]; do sleep 0.02; done; exit 0"
        );
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = spawn_child(&mut command).unwrap();
        wait_for_signal_file(&mut child, &ready, "term-ignoring grandchild ready signal");
        wait_for_child_exit_without_reaping(&mut child, "parent exit before timeout");
        let output = wait_with_timeout_and_options(
            child,
            Duration::from_millis(200),
            || false,
            || false,
            BoundedProcessOptions::default(),
        )
        .unwrap();
        assert_eq!(output.kind, BoundedProcessOutcomeKind::TimedOut);
        assert_eq!(
            counter.load(Ordering::SeqCst),
            0,
            "the killed-grandchild path left a reader thread"
        );
        fault_injection::reset();
    }

    struct RecordingGraceClock(std::cell::Cell<Duration>);

    impl GraceClock for RecordingGraceClock {
        type Mark = Duration;

        fn mark(&self) -> Self::Mark {
            self.0.get()
        }

        fn elapsed(&self, mark: Self::Mark) -> Duration {
            self.0.get().saturating_sub(mark)
        }

        fn wait(&self, duration: Duration) {
            self.0.set(self.0.get() + duration);
        }
    }

    #[cfg(unix)]
    #[test]
    fn timeout_stop_ignores_force_cancel_and_honors_grace() {
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let ready_path = quote_test_path(&ready);
        let script = format!("trap '' TERM; touch {ready_path}; {}", hanging_fake::spin());
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = spawn_child(&mut command).unwrap();
        wait_for_signal_file(&mut child, &ready, "term-ignoring child ready signal");
        let clock = RecordingGraceClock(std::cell::Cell::new(Duration::ZERO));

        let output = wait_with_timeout_cancel_force_grace_and_clock(
            child,
            Duration::ZERO,
            || false,
            || true,
            Duration::from_millis(100),
            &clock,
        )
        .unwrap();

        assert_eq!(output.kind, BoundedProcessOutcomeKind::TimedOut);
        assert_eq!(clock.0.get(), Duration::from_millis(50));
    }

    #[cfg(unix)]
    #[test]
    fn user_cancel_stop_still_honors_force_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let ready_path = quote_test_path(&ready);
        let script = format!("trap '' TERM; touch {ready_path}; {}", hanging_fake::spin());
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = spawn_child(&mut command).unwrap();
        wait_for_signal_file(&mut child, &ready, "term-ignoring child ready signal");
        let clock = RecordingGraceClock(std::cell::Cell::new(Duration::ZERO));

        let output = wait_with_timeout_cancel_force_grace_and_clock(
            child,
            Duration::from_secs(30),
            || true,
            || true,
            Duration::from_millis(100),
            &clock,
        )
        .unwrap();

        assert_eq!(output.kind, BoundedProcessOutcomeKind::CommandAbortedByUser);
        assert_eq!(clock.0.get(), Duration::ZERO);
    }

    #[cfg(unix)]
    fn assert_no_live_group_member(pid: u32) {
        let pgid = i32::try_from(pid).unwrap();
        assert_eq!(
            super::group_cleanup::group_has_live_member(pgid),
            Some(false),
            "a live process remains in group {pid}"
        );
    }

    #[cfg(unix)]
    fn assert_signal_before_reap(events: &[String], label: &str) {
        let position = |name: &str| {
            events
                .iter()
                .position(|event| event == name)
                .unwrap_or_else(|| panic!("{label}: missing {name} in {events:?}"))
        };
        let kill = position("kill");
        let reap = position("reap");
        assert!(kill < reap, "{label}: signal must precede reap: {events:?}");
        assert!(
            events.iter().take(kill).any(|event| event == "term"),
            "{label}: term must precede kill: {events:?}"
        );
    }

    #[cfg(unix)]
    fn silent_term_ignoring_descendant_script(ready: &std::path::Path) -> String {
        let ready_path = quote_test_path(ready);
        format!(
            "sh -c \"trap '' TERM; touch {ready_path}; exec sleep 30\" >/dev/null 2>&1 & while [ ! -e {ready_path} ]; do sleep 0.02; done; exec sleep 30"
        )
    }

    #[cfg(unix)]
    #[test]
    fn leftover_descendant_is_signalled_before_reap() {
        event_log::clear();
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let ready_path = quote_test_path(&ready);
        let script = format!(
            "sh -c \"trap '' TERM; touch {ready_path}; exec sleep 30\" >/dev/null 2>&1 & while [ ! -e {ready_path} ]; do sleep 0.02; done; exit 0"
        );
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = spawn_child(&mut command).unwrap();
        let pid = child.id();

        let output = wait_with_timeout_and_options(
            child,
            Duration::from_secs(30),
            || false,
            || false,
            BoundedProcessOptions::default(),
        )
        .unwrap();

        assert_eq!(output.kind, BoundedProcessOutcomeKind::Exited);
        assert!(output.success(), "{output:?}");
        assert_no_live_group_member(pid);
        let events = event_log::snapshot();
        assert_signal_before_reap(&events, "leftover descendant");
    }

    #[cfg(unix)]
    #[test]
    fn ordinary_command_does_not_consume_cleanup_grace() {
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("printf ok; exit 7")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = spawn_child(&mut command).unwrap();
        let clock = RecordingGraceClock(std::cell::Cell::new(Duration::ZERO));

        let output = wait_with_timeout_cancel_force_grace_and_clock(
            child,
            Duration::from_secs(30),
            || false,
            || false,
            Duration::from_secs(5),
            &clock,
        )
        .unwrap();

        assert_eq!(output.kind, BoundedProcessOutcomeKind::Exited);
        assert_eq!(output.status.unwrap().code(), Some(7));
        assert_eq!(output.stdout, b"ok");
        assert_eq!(
            clock.0.get(),
            Duration::ZERO,
            "ordinary command must not wait for cleanup grace"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn zombie_only_group_returns_at_once_on_macos() {
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("exit 0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = spawn_child(&mut command).unwrap();
        wait_for_child_exit_without_reaping(&mut child, "leader exit before reap");
        let clock = RecordingGraceClock(std::cell::Cell::new(Duration::ZERO));

        super::group_cleanup::stop_leftover_group(
            &mut child,
            Duration::from_secs(5),
            || false,
            &clock,
        )
        .unwrap();

        assert_eq!(
            clock.0.get(),
            Duration::ZERO,
            "zombie-only group must not wait for the grace"
        );
        assert!(matches!(child_exited_without_reaping(&mut child), Ok(true)));
        let _ = child.wait();
    }

    #[cfg(unix)]
    #[test]
    fn timeout_stop_cleans_silent_term_ignoring_descendant_before_reap() {
        event_log::clear();
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let script = silent_term_ignoring_descendant_script(&ready);
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = spawn_child(&mut command).unwrap();
        let pid = child.id();
        wait_for_signal_file(&mut child, &ready, "timeout descendant ready signal");
        let started = Instant::now();

        let output = wait_with_timeout_and_options(
            child,
            Duration::from_millis(150),
            || false,
            || false,
            BoundedProcessOptions::default(),
        )
        .unwrap();

        assert_eq!(output.kind, BoundedProcessOutcomeKind::TimedOut);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert_no_live_group_member(pid);
        assert_signal_before_reap(&event_log::snapshot(), "timeout stop");
    }

    #[cfg(unix)]
    #[test]
    fn user_cancel_stop_cleans_silent_term_ignoring_descendant_before_reap() {
        event_log::clear();
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let script = silent_term_ignoring_descendant_script(&ready);
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = spawn_child(&mut command).unwrap();
        let pid = child.id();
        wait_for_signal_file(&mut child, &ready, "cancel descendant ready signal");
        let started = Instant::now();

        let output = wait_with_timeout_and_options(
            child,
            Duration::from_secs(30),
            || true,
            || false,
            BoundedProcessOptions {
                user_interrupt_grace: Duration::from_millis(200),
                ..BoundedProcessOptions::default()
            },
        )
        .unwrap();

        assert_eq!(output.kind, BoundedProcessOutcomeKind::CommandAbortedByUser);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        assert_no_live_group_member(pid);
        assert_signal_before_reap(&event_log::snapshot(), "user cancel stop");
    }

    #[cfg(unix)]
    struct ForceAfterWaitsClock {
        waits: std::cell::Cell<u32>,
        force: std::rc::Rc<std::cell::Cell<bool>>,
        threshold: u32,
    }

    #[cfg(unix)]
    impl GraceClock for ForceAfterWaitsClock {
        type Mark = Instant;

        fn mark(&self) -> Self::Mark {
            Instant::now()
        }

        fn elapsed(&self, mark: Self::Mark) -> Duration {
            mark.elapsed()
        }

        fn wait(&self, duration: Duration) {
            let next = self.waits.get() + 1;
            self.waits.set(next);
            if next >= self.threshold {
                self.force.set(true);
            }
            thread::sleep(duration);
        }
    }

    #[cfg(unix)]
    #[test]
    fn forced_cancel_during_cleanup_grace_goes_to_sigkill_at_once() {
        event_log::clear();
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let script = silent_term_ignoring_descendant_script(&ready);
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = spawn_child(&mut command).unwrap();
        let pid = child.id();
        wait_for_signal_file(&mut child, &ready, "forced cancel descendant ready signal");
        let force = std::rc::Rc::new(std::cell::Cell::new(false));
        let clock = ForceAfterWaitsClock {
            waits: std::cell::Cell::new(0),
            force: std::rc::Rc::clone(&force),
            threshold: 3,
        };
        let force_for_wait = std::rc::Rc::clone(&force);

        let output = wait_with_timeout_cancel_force_grace_and_clock(
            child,
            Duration::from_secs(30),
            || true,
            || force_for_wait.get(),
            Duration::from_millis(500),
            &clock,
        )
        .unwrap();

        assert_eq!(output.kind, BoundedProcessOutcomeKind::CommandAbortedByUser);
        assert!(
            clock.waits.get() <= 6,
            "forced cancel must SIGKILL without waiting the full grace: waits={}",
            clock.waits.get()
        );
        assert_no_live_group_member(pid);
        assert_signal_before_reap(&event_log::snapshot(), "forced cancel");
    }

    #[cfg(unix)]
    #[test]
    fn child_without_own_group_times_out_without_waiting_for_exit() {
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("exec sleep 4")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = command.spawn().unwrap();
        let started = Instant::now();

        let output = wait_with_timeout(child, Duration::from_millis(200)).unwrap();

        assert_eq!(output.kind, BoundedProcessOutcomeKind::TimedOut);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "timeout waited for the child to exit: {:?}",
            started.elapsed()
        );
    }

    #[cfg(unix)]
    #[test]
    fn left_group_descendant_output_is_read_before_stop_returns() {
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let script = dir.path().join("late.py");
        std::fs::write(
            &script,
            "import os, sys, time\nos.setsid()\nopen(sys.argv[1], \"w\").close()\ntime.sleep(0.2)\nsys.stdout.write(\"late\")\nsys.stdout.flush()\n",
        )
        .unwrap();
        let script_path = quote_test_path(&script);
        let ready_path = quote_test_path(&ready);
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(format!(
                "python3 {script_path} {ready_path} & while [ ! -e {ready_path} ]; do sleep 0.02; done; exit 0"
            ))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = spawn_child(&mut command).unwrap();
        wait_for_signal_file(&mut child, &ready, "left-group descendant ready signal");
        wait_for_child_exit_without_reaping(&mut child, "leader exit before cancel");

        let output = wait_with_timeout_and_options(
            child,
            Duration::from_secs(30),
            || true,
            || false,
            BoundedProcessOptions {
                user_interrupt_grace: Duration::from_secs(2),
                ..BoundedProcessOptions::default()
            },
        )
        .unwrap();

        assert_eq!(output.kind, BoundedProcessOutcomeKind::CommandAbortedByUser);
        assert_eq!(output.stdout, b"late");
        assert!(output.stderr.is_empty(), "{output:?}");
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_of_child_without_own_group_does_no_signal_or_wait() {
        event_log::clear();
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("exit 0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        wait_for_child_exit_without_reaping(&mut child, "child without own group exit");
        let clock = RecordingGraceClock(std::cell::Cell::new(Duration::ZERO));

        super::group_cleanup::stop_leftover_group(
            &mut child,
            Duration::from_secs(5),
            || false,
            &clock,
        )
        .unwrap();

        assert_eq!(clock.0.get(), Duration::ZERO);
        assert!(
            event_log::snapshot().is_empty(),
            "cleanup must not signal a group that does not exist"
        );
        assert!(matches!(child_exited_without_reaping(&mut child), Ok(true)));
        let _ = child.wait();
    }

    #[cfg(unix)]
    fn unreadable_liveness(_pgid: i32) -> Option<bool> {
        None
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_member_list_keeps_normal_command_result() {
        let output =
            super::group_cleanup::with_liveness_reader_for_test(unreadable_liveness, || {
                let mut command = Command::new("sh");
                command
                    .arg("-c")
                    .arg("printf ok; exit 7")
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                run_with_timeout(&mut command, Duration::from_secs(30)).unwrap()
            });

        assert_eq!(output.kind, BoundedProcessOutcomeKind::Exited);
        assert_eq!(output.status.unwrap().code(), Some(7));
        assert_eq!(output.stdout, b"ok");
        assert!(output.stderr.is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn zombie_only_group_before_reap_has_no_live_member() {
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("exit 0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = spawn_child(&mut command).unwrap();
        wait_for_child_exit_without_reaping(&mut child, "zombie leader before reap");
        let pgid = i32::try_from(child.id()).unwrap();

        assert_eq!(
            super::group_cleanup::group_has_live_member(pgid),
            Some(false)
        );
        let _ = child.wait();
    }

    #[cfg(unix)]
    #[test]
    fn normal_command_leaves_no_term_event() {
        event_log::clear();
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("printf ok; exit 7")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let output = run_with_timeout(&mut command, Duration::from_secs(30)).unwrap();

        assert_eq!(output.kind, BoundedProcessOutcomeKind::Exited);
        assert_eq!(output.status.unwrap().code(), Some(7));
        assert_eq!(output.stdout, b"ok");
        let events = event_log::snapshot();
        assert!(
            !events.iter().any(|event| event == "term"),
            "ordinary command must not signal the group: {events:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn leftover_descendant_exiting_on_term_is_not_sigkilled() {
        event_log::clear();
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let ready_path = quote_test_path(&ready);
        let script = format!(
            "sh -c \"touch {ready_path}; exec sleep 30\" >/dev/null 2>&1 & while [ ! -e {ready_path} ]; do sleep 0.02; done; exit 0"
        );
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = spawn_child(&mut command).unwrap();
        let pid = child.id();

        let output = wait_with_timeout_and_options(
            child,
            Duration::from_secs(30),
            || false,
            || false,
            BoundedProcessOptions {
                timeout_kill_grace: Duration::from_secs(5),
                ..BoundedProcessOptions::default()
            },
        )
        .unwrap();

        assert_eq!(output.kind, BoundedProcessOutcomeKind::Exited);
        assert!(output.success(), "{output:?}");
        let events = event_log::snapshot();
        assert!(
            !events.iter().any(|event| event == "kill"),
            "descendant exited on TERM; SIGKILL must not be sent: {events:?}"
        );
        assert!(
            events.iter().any(|event| event == "term"),
            "cleanup should have signalled the descendant: {events:?}"
        );
        assert_no_live_group_member(pid);
    }

    #[cfg(unix)]
    #[test]
    fn wait_for_group_gone_returns_after_sigkill_without_using_limit() {
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("exec sleep 30")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = spawn_child(&mut command).unwrap();
        let pid = child.id();
        kill_process_group_and_child(&mut child);
        let started = Instant::now();

        super::group_cleanup::wait_for_group_gone(pid);

        let elapsed = started.elapsed();
        assert_no_live_group_member(pid);
        assert!(
            elapsed < Duration::from_millis(400),
            "wait_for_group_gone used its 500 ms limit: {elapsed:?}"
        );
        let _ = child.wait();
    }
}
