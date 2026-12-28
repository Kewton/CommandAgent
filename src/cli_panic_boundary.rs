use std::any::Any;
use std::fmt;
use std::io::Write;
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, PanicHookInfo};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::ThreadId;

use serde_json::{Value, json};

use crate::config::Config;
use crate::sensitive_data::{RedactionMode, TerminalRedaction};

type PanicHook = Box<dyn Fn(&PanicHookInfo<'_>) + Sync + Send + 'static>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct PanicDiagnostic {
    message: String,
    location: String,
}

#[derive(Debug, Clone)]
struct PanicBoundaryContext {
    workspace_root: PathBuf,
    eval_events_path: Option<PathBuf>,
    action: String,
    profile: String,
    prompt_layout: String,
    reproduction_command: String,
}

impl PanicBoundaryContext {
    fn from_config(config: &Config) -> Self {
        Self {
            workspace_root: config.workspace_root.clone(),
            eval_events_path: config.eval_events_path.clone(),
            action: format!("{:?}", config.action),
            profile: config.profile.clone(),
            prompt_layout: config.prompt_layout.as_str().to_string(),
            reproduction_command: current_reproduction_command(),
        }
    }
}

/// Who may replace the process-wide panic hook. One thread at a time owns it;
/// the owner may nest guards, and every other thread waits until it is free.
struct PanicHookOwner {
    thread: Option<ThreadId>,
    depth: usize,
    #[cfg(test)]
    waiting: Vec<ThreadId>,
}

static PANIC_HOOK_OWNER: Mutex<PanicHookOwner> = Mutex::new(PanicHookOwner {
    thread: None,
    depth: 0,
    #[cfg(test)]
    waiting: Vec::new(),
});
static PANIC_HOOK_OWNER_CHANGED: Condvar = Condvar::new();

fn lock_panic_hook_owner() -> MutexGuard<'static, PanicHookOwner> {
    PANIC_HOOK_OWNER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// One level of panic hook ownership. It is not `Send`, so it is released on
/// the thread that took it.
struct PanicHookLease {
    _same_thread: PhantomData<*const ()>,
}

impl PanicHookLease {
    fn acquire() -> Self {
        let me = std::thread::current().id();
        let mut owner = lock_panic_hook_owner();
        if owner.thread != Some(me) {
            #[cfg(test)]
            {
                owner.waiting.push(me);
                PANIC_HOOK_OWNER_CHANGED.notify_all();
            }
            while owner.thread.is_some() {
                owner = PANIC_HOOK_OWNER_CHANGED
                    .wait(owner)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            #[cfg(test)]
            owner.waiting.retain(|waiting| *waiting != me);
            owner.thread = Some(me);
        }
        owner.depth += 1;
        Self {
            _same_thread: PhantomData,
        }
    }

    #[cfg(test)]
    fn try_acquire() -> Option<Self> {
        let me = std::thread::current().id();
        let mut owner = lock_panic_hook_owner();
        if owner.thread.is_some_and(|thread| thread != me) {
            return None;
        }
        owner.thread = Some(me);
        owner.depth += 1;
        Some(Self {
            _same_thread: PhantomData,
        })
    }
}

impl Drop for PanicHookLease {
    fn drop(&mut self) {
        let mut owner = lock_panic_hook_owner();
        owner.depth -= 1;
        if owner.depth == 0 {
            owner.thread = None;
            PANIC_HOOK_OWNER_CHANGED.notify_all();
        }
    }
}

fn swap_process_hook<T>(build: impl FnOnce(PanicHook) -> (PanicHook, T)) -> T {
    let previous = std::panic::take_hook();
    let (hook, value) = build(previous);
    std::panic::set_hook(hook);
    value
}

/// The guarded path that replaces the process-wide panic hook (Issue #1012).
///
/// `record` sees every panic while the guard is installed. A panic on the
/// installing thread stops there; a panic on any other thread also reaches the
/// hook that was installed before. Guards from different threads never
/// overlap, guards on one thread nest, and dropping a guard puts back the
/// exact hook it replaced.
pub(crate) struct PanicHookGuard {
    previous: Option<Arc<PanicHook>>,
    _lease: PanicHookLease,
}

impl PanicHookGuard {
    pub(crate) fn install(record: impl Fn(&PanicHookInfo<'_>) + Sync + Send + 'static) -> Self {
        Self::replace(PanicHookLease::acquire(), record)
    }

    #[cfg(test)]
    pub(crate) fn try_install(
        record: impl Fn(&PanicHookInfo<'_>) + Sync + Send + 'static,
    ) -> Option<Self> {
        PanicHookLease::try_acquire().map(|lease| Self::replace(lease, record))
    }

    fn replace(
        lease: PanicHookLease,
        record: impl Fn(&PanicHookInfo<'_>) + Sync + Send + 'static,
    ) -> Self {
        let owner = std::thread::current().id();
        let previous = swap_process_hook(move |previous| {
            let previous = Arc::new(previous);
            let previous_for_other_threads = Arc::clone(&previous);
            let hook: PanicHook = Box::new(move |info| {
                record(info);
                if std::thread::current().id() != owner {
                    previous_for_other_threads(info);
                }
            });
            (hook, previous)
        });
        Self {
            previous: Some(previous),
            _lease: lease,
        }
    }
}

impl Drop for PanicHookGuard {
    fn drop(&mut self) {
        // Dropping the installed hook releases its handle on the previous hook,
        // so the previous hook itself goes back, not a wrapper around it.
        drop(std::panic::take_hook());
        if let Some(previous) = self.previous.take() {
            let previous: PanicHook = match Arc::try_unwrap(previous) {
                Ok(previous) => previous,
                Err(shared) => Box::new(move |info| shared(info)),
            };
            std::panic::set_hook(previous);
        }
    }
}

#[cfg(test)]
fn panic_hook_address(hook: &PanicHook) -> *const () {
    let hook: &(dyn Fn(&PanicHookInfo<'_>) + Sync + Send + 'static) = &**hook;
    (hook as *const (dyn Fn(&PanicHookInfo<'_>) + Sync + Send + 'static)).cast::<()>()
}

/// Test-only: owns the panic hook for the whole test, installs a sentinel that
/// keeps the message of every panic it sees, and puts the original hook back on
/// drop. Other tests' threads can panic at any time, so a test asks whether the
/// sentinel saw its own message instead of counting calls.
#[cfg(test)]
pub(crate) struct TestPanicHookSentinel {
    seen: Arc<Mutex<Vec<String>>>,
    address: *const (),
    original: Option<PanicHook>,
    _lease: PanicHookLease,
}

#[cfg(test)]
impl TestPanicHookSentinel {
    pub(crate) fn install() -> Self {
        let lease = PanicHookLease::acquire();
        let original = std::panic::take_hook();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let sentinel: PanicHook = Box::new(move |info| {
            sink.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(panic_payload_message(info.payload()));
        });
        let address = panic_hook_address(&sentinel);
        std::panic::set_hook(sentinel);
        Self {
            seen,
            address,
            original: Some(original),
            _lease: lease,
        }
    }

    /// How many panics with exactly this message reached the sentinel.
    pub(crate) fn seen(&self, message: &str) -> usize {
        self.seen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .filter(|seen| *seen == message)
            .count()
    }

    /// True when the installed hook is the sentinel itself, not a wrapper.
    pub(crate) fn is_installed(&self) -> bool {
        let current = std::panic::take_hook();
        let installed = panic_hook_address(&current) == self.address;
        std::panic::set_hook(current);
        installed
    }
}

#[cfg(test)]
impl Drop for TestPanicHookSentinel {
    fn drop(&mut self) {
        // The hook cannot be replaced from a panicking thread; a failed assertion
        // must report as a failure, not abort the test binary.
        if std::thread::panicking() {
            return;
        }
        if let Some(original) = self.original.take() {
            std::panic::set_hook(original);
        }
    }
}

/// Test-only: blocks until `thread` is waiting to own the panic hook.
#[cfg(test)]
pub(crate) fn wait_until_waiting_for_panic_hook(thread: ThreadId) {
    let mut owner = lock_panic_hook_owner();
    while !owner.waiting.contains(&thread) {
        owner = PANIC_HOOK_OWNER_CHANGED
            .wait(owner)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
    }
}

fn install_panic_hook(diagnostics: Arc<Mutex<Vec<PanicDiagnostic>>>) -> PanicHookGuard {
    #[cfg(test)]
    TEST_PANIC_HOOK_INSTALL_COUNT.with(|count| count.set(count.get() + 1));
    PanicHookGuard::install(move |info| {
        // Provider workers can resume their panic on the CLI thread, so retain a bounded
        // set and later match the caught payload instead of assuming one panic thread.
        let mut diagnostics = diagnostics
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if diagnostics.len() == 16 {
            diagnostics.remove(0);
        }
        diagnostics.push(PanicDiagnostic::from_hook(info));
    })
}

const BACKTRACE_NOTE: &str =
    "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace";

fn terminal_redacted(text: &str, mode: RedactionMode) -> String {
    match crate::sensitive_data::redact_terminal_text(text, mode) {
        TerminalRedaction::Redacted(text) => text,
        TerminalRedaction::Unavailable(sentence) => sentence,
    }
}

fn write_stderr_fd2(mut bytes: &[u8]) {
    #[cfg(unix)]
    {
        while !bytes.is_empty() {
            // SAFETY: `bytes` is readable for its length and fd 2 is the process stderr.
            let written = unsafe { libc::write(2, bytes.as_ptr().cast(), bytes.len()) };
            if written > 0 {
                bytes = &bytes[written as usize..];
            } else if written == 0 {
                break;
            } else {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = std::io::stderr().write_all(bytes);
    }
}

fn panic_terminal_block(
    raw_name: &str,
    location: &str,
    raw_message: &str,
    raw_backtrace: Option<&str>,
    include_backtrace_note: bool,
) -> String {
    let name = terminal_redacted(raw_name, RedactionMode::InPanic);
    let (message, redaction_available) =
        match crate::sensitive_data::redact_terminal_text(raw_message, RedactionMode::InPanic) {
            TerminalRedaction::Redacted(text) => (text, true),
            TerminalRedaction::Unavailable(sentence) => (sentence, false),
        };
    let extra = if redaction_available {
        if let Some(raw_backtrace) = raw_backtrace {
            match crate::sensitive_data::redact_terminal_text(raw_backtrace, RedactionMode::InPanic)
            {
                TerminalRedaction::Redacted(text) => Some(text),
                TerminalRedaction::Unavailable(_) => None,
            }
        } else if include_backtrace_note {
            Some(BACKTRACE_NOTE.to_string())
        } else {
            None
        }
    } else {
        None
    };
    let mut block = format!("thread '{name}' panicked at {location}:\n{message}\n");
    if let Some(extra) = extra {
        block.push_str(&extra);
        if !extra.ends_with('\n') {
            block.push('\n');
        }
    }
    block
}

fn print_process_panic(info: &PanicHookInfo<'_>) {
    let raw_name = match std::thread::current().name() {
        Some(name) => name.to_string(),
        None => "<unnamed>".to_string(),
    };
    let location = match info.location() {
        Some(location) => format!(
            "{}:{}:{}",
            location.file(),
            location.line(),
            location.column()
        ),
        None => "unknown".to_string(),
    };
    let raw_message = panic_payload_message(info.payload());
    let backtrace = std::backtrace::Backtrace::capture();
    let status = backtrace.status();
    let raw_backtrace = match status {
        std::backtrace::BacktraceStatus::Captured => Some(format!("{backtrace}")),
        _ => None,
    };
    let include_backtrace_note = matches!(status, std::backtrace::BacktraceStatus::Disabled);
    let block = panic_terminal_block(
        &raw_name,
        &location,
        &raw_message,
        raw_backtrace.as_deref(),
        include_backtrace_note,
    );
    write_stderr_fd2(block.as_bytes());
}

pub(crate) fn install_process_panic_hook() {
    let lease = PanicHookLease::acquire();
    let previous = swap_process_hook(|previous| {
        let hook: PanicHook = Box::new(move |info| {
            print_process_panic(info);
        });
        (hook, previous)
    });
    drop(previous);
    drop(lease);
}

impl PanicDiagnostic {
    fn from_hook(info: &PanicHookInfo<'_>) -> Self {
        let location = info
            .location()
            .map(|location| {
                format!(
                    "{}:{}:{}",
                    location.file(),
                    location.line(),
                    location.column()
                )
            })
            .unwrap_or_else(|| "unknown".to_string());
        Self {
            message: panic_payload_message(info.payload()),
            location,
        }
    }

    fn from_payload(payload: &(dyn Any + Send)) -> Self {
        Self {
            message: panic_payload_message(payload),
            location: "unknown".to_string(),
        }
    }
}

#[derive(Debug, Default)]
struct RecoveryNoteOutcome {
    relative_path: String,
    error: String,
}

#[derive(Debug)]
pub(crate) struct InternalPanicError {
    message: String,
    location: String,
    recovery_suffix: String,
    interrupted: bool,
}

impl InternalPanicError {
    pub(crate) fn is_interrupted(&self) -> bool {
        self.interrupted
    }
}

impl fmt::Display for InternalPanicError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "internal_panic: {} at {}{}",
            self.message, self.location, self.recovery_suffix
        )
    }
}

impl std::error::Error for InternalPanicError {}

pub(crate) fn catch_cli_run<F>(config: &Config, operation: F) -> anyhow::Result<()>
where
    F: FnOnce() -> anyhow::Result<()>,
{
    catch_with_context(PanicBoundaryContext::from_config(config), operation)
}

fn catch_with_context<F>(context: PanicBoundaryContext, operation: F) -> anyhow::Result<()>
where
    F: FnOnce() -> anyhow::Result<()>,
{
    let captured = Arc::new(Mutex::new(Vec::new()));
    let hook_guard = install_panic_hook(Arc::clone(&captured));
    let outcome = std::panic::catch_unwind(AssertUnwindSafe(operation));
    if let Err(payload) = std::panic::catch_unwind(AssertUnwindSafe(|| drop(hook_guard))) {
        let detail = terminal_redacted(
            &panic_payload_message(payload.as_ref()),
            RedactionMode::FinalError,
        );
        stderr_line(&format!(
            "internal panic boundary: panic while restoring panic hook: {detail}"
        ));
    }

    match outcome {
        Ok(result) => result,
        Err(payload) => {
            let payload_message = panic_payload_message(payload.as_ref());
            let current_diagnostic = crate::tui::repl::run_exit::current_events_path()
                .and_then(|path| nested_panic_diagnostic(Some(&path)));
            let diagnostic = captured
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .iter()
                .rev()
                .find(|diagnostic| diagnostic.message == payload_message)
                .cloned()
                .or(current_diagnostic)
                .or_else(|| nested_panic_diagnostic(context.eval_events_path.as_deref()))
                .unwrap_or_else(|| PanicDiagnostic::from_payload(payload.as_ref()));
            let recovery = finalize_internal_panic(&context, &diagnostic);
            let recovery_suffix = if recovery.relative_path.is_empty() {
                String::new()
            } else {
                format!("; recovery note: {}", recovery.relative_path)
            };
            let raw_error_text = format!(
                "internal_panic: {} at {}{}",
                diagnostic.message, diagnostic.location, recovery_suffix
            );
            let interrupted = raw_error_text.contains("interrupted by user");
            let message = terminal_redacted(&diagnostic.message, RedactionMode::FinalError);
            let location = diagnostic.location;
            Err(anyhow::Error::new(InternalPanicError {
                message,
                location,
                recovery_suffix,
                interrupted,
            }))
        }
    }
}

fn finalize_internal_panic(
    context: &PanicBoundaryContext,
    diagnostic: &PanicDiagnostic,
) -> RecoveryNoteOutcome {
    let message = terminal_redacted(&diagnostic.message, RedactionMode::FinalError);
    stderr_line(&format!(
        "internal panic caught: {message} at {}",
        diagnostic.location
    ));

    let recovery = save_recovery_note_safely(context, diagnostic);
    run_finalizer_step("reaping registered server children", || {
        let reap_path =
            crate::tui::repl::run_exit::reap_events_path(context.eval_events_path.as_deref());
        crate::bounded_process::reap_registered_server_children_for_workspace(
            reap_path.as_deref(),
            "internal_panic",
            &context.workspace_root,
        );
        Ok(())
    });
    let mut protected = false;
    run_finalizer_step("closing protected run streams", || {
        protected =
            crate::tui::repl::run_exit::is_protected_path(context.eval_events_path.as_deref());
        if crate::tui::repl::run_exit::has_protected_paths() {
            crate::tui::repl::run_exit::finish_process(
                crate::tui::repl::run_exit::EndKind::Panic {
                    location: diagnostic.location.clone(),
                },
            );
        }
        Ok(())
    });
    if !protected {
        run_finalizer_step("writing internal panic terminal event", || {
            crate::eval_events::append_event_failsafe(
                context.eval_events_path.as_deref(),
                internal_panic_stop_event(context, diagnostic, &recovery),
            )
        });
        run_finalizer_step("writing internal panic run summary", || {
            write_internal_panic_summary(context, diagnostic, &recovery);
            Ok(())
        });
    }
    recovery
}

fn save_recovery_note_safely(
    context: &PanicBoundaryContext,
    diagnostic: &PanicDiagnostic,
) -> RecoveryNoteOutcome {
    match std::panic::catch_unwind(AssertUnwindSafe(|| save_recovery_note(context, diagnostic))) {
        Ok(Ok(path)) => RecoveryNoteOutcome {
            relative_path: display_workspace_path(&context.workspace_root, &path),
            error: String::new(),
        },
        Ok(Err(err)) => {
            let detail = terminal_redacted(&format!("{err:#}"), RedactionMode::FinalError);
            stderr_line(&format!(
                "internal panic boundary: failed to write recovery note: {detail}"
            ));
            RecoveryNoteOutcome {
                relative_path: String::new(),
                error: err.to_string(),
            }
        }
        Err(payload) => {
            let error = format!(
                "panic while writing recovery note: {}",
                panic_payload_message(payload.as_ref())
            );
            let detail = terminal_redacted(&error, RedactionMode::FinalError);
            stderr_line(&format!("internal panic boundary: {detail}"));
            RecoveryNoteOutcome {
                relative_path: String::new(),
                error,
            }
        }
    }
}

fn save_recovery_note(
    context: &PanicBoundaryContext,
    diagnostic: &PanicDiagnostic,
) -> anyhow::Result<PathBuf> {
    let dir = crate::runtime_paths::repairs_dir(&context.workspace_root);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("repair-internal-panic-{}.md", uuid::Uuid::now_v7()));
    let message = crate::eval_events::render_stop_reason_text(&diagnostic.message);
    let command_is_redacted = scrub_note(&context.workspace_root, &context.reproduction_command)
        != context.reproduction_command;
    let mut note = format!(
        "# Internal panic recovery note\n\n\
Status: failed\n\
Reason: internal_panic\n\
Panic message: {message}\n\
Panic location: {}\n\n\
Reproduction command:\n\n    {}\n",
        diagnostic.location, context.reproduction_command
    );
    if command_is_redacted {
        note.push_str(
            "\nRedaction note: the reproduction command above was redacted and cannot be re-run as written.\n",
        );
    }
    let note = scrub_note(&context.workspace_root, &note);
    std::fs::write(&path, note)?;
    Ok(path)
}

/// Scrub a persisted panic recovery note with the run scope registered for the
/// workspace, so the panic message, location, and reproduction command never
/// write a registered secret value to disk.
fn scrub_note(root: &Path, text: &str) -> String {
    crate::sensitive_data::active_for(Some(root))
        .map(|context| context.scrub_text(text))
        .unwrap_or_else(|| text.to_string())
}

fn internal_panic_stop_event(
    context: &PanicBoundaryContext,
    diagnostic: &PanicDiagnostic,
    recovery: &RecoveryNoteOutcome,
) -> Value {
    // A direct-command drop may already have emitted its terminal projection during unwind.
    // Mirror those fields so the process-level stop remains compatible while naming the panic.
    let terminal =
        crate::eval_events::latest_tui_command_stop_event(context.eval_events_path.as_deref())
            .filter(|event| event.get("ok").and_then(Value::as_bool) == Some(false));
    let completion_status = terminal_field(&terminal, "completion_status", "failed");
    let task_status = terminal_field(&terminal, "task_status", "failed");
    let assurance_level = terminal_field(&terminal, "assurance_level", "partial");
    let assurance_reason = terminal_field(&terminal, "assurance_reason", "internal_panic");
    let effective_profile = terminal_field(&terminal, "effective_profile", &context.profile);
    let contract_origin = terminal_field(&terminal, "contract_origin", "initial");
    let runtime_acceptance = terminal_field(&terminal, "runtime_acceptance_status", "not_checked");
    let final_acceptance = terminal_field(&terminal, "final_acceptance_status", "not_checked");
    let release_gate = terminal_field(&terminal, "release_gate_status", "not_applicable");
    let release_quality = terminal_field(&terminal, "release_quality_completion", "incomplete");
    let next_action = terminal_field(&terminal, "next_action", "inspect_internal_panic");
    let panic_message = crate::eval_events::body_snippet(&diagnostic.message);

    json!({
        "event": "run_stop",
        "ok": false,
        "lifecycle_stage": "process",
        "action": context.action,
        "reason": "internal_panic",
        "stop_reason": "internal_panic",
        "failure_kind": "internal_panic",
        "status": "failed",
        "completion_status": completion_status,
        "task_status": task_status,
        "profile": context.profile,
        "effective_profile": effective_profile,
        "prompt_layout": context.prompt_layout,
        "contract_origin": contract_origin,
        "assurance_level": assurance_level,
        "assurance_reason": assurance_reason,
        "session_status": "process_exited",
        "repl_status": "not_applicable",
        "process_completion_state": "failed",
        "command_completion_state": "failed",
        "runtime_acceptance_status": runtime_acceptance,
        "final_acceptance_status": final_acceptance,
        "release_gate_status": release_gate,
        "release_quality_completion": release_quality,
        "next_action": next_action,
        "recovery_next_action": "inspect_internal_panic",
        "recovery_prompt_path": recovery.relative_path,
        "recovery_note_path": recovery.relative_path,
        "recovery_note_error": recovery.error,
        "recovery_ultra_plan_path": "",
        "suggested_recovery_command": context.reproduction_command,
        "suggested_recovery_yaml_command": "",
        "panic_message": panic_message,
        "panic_location": diagnostic.location,
        "build_commit": crate::build_info::COMMIT,
        "build_dirty": crate::build_info::dirty(),
        "build_timestamp": crate::build_info::TIMESTAMP,
    })
}

fn write_internal_panic_summary(
    context: &PanicBoundaryContext,
    diagnostic: &PanicDiagnostic,
    recovery: &RecoveryNoteOutcome,
) {
    let recovery_line = if recovery.relative_path.is_empty() {
        format!("Recovery note: unavailable ({})", recovery.error)
    } else {
        format!("Recovery note: {}", recovery.relative_path)
    };
    crate::eval_events::write_run_summary(
        context.eval_events_path.as_deref(),
        &format!(
            "Status: failed\n\
Lifecycle stage: process\n\
Action: {}\n\
Failure kind: internal_panic\n\
Stop reason: internal_panic\n\
Panic message: {}\n\
Panic location: {}\n\
{}\n\
Reproduction command: {}",
            context.action,
            crate::eval_events::body_snippet(&diagnostic.message),
            diagnostic.location,
            recovery_line,
            context.reproduction_command
        ),
    );
}

fn run_finalizer_step(label: &str, operation: impl FnOnce() -> anyhow::Result<()>) {
    match std::panic::catch_unwind(AssertUnwindSafe(operation)) {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            let detail = terminal_redacted(&format!("{err:#}"), RedactionMode::FinalError);
            stderr_line(&format!(
                "internal panic boundary: failed while {label}: {detail}"
            ));
        }
        Err(payload) => {
            let detail = terminal_redacted(
                &panic_payload_message(payload.as_ref()),
                RedactionMode::FinalError,
            );
            stderr_line(&format!(
                "internal panic boundary: panic while {label}: {detail}"
            ));
        }
    }
}

fn terminal_field(terminal: &Option<Value>, key: &str, fallback: &str) -> String {
    terminal
        .as_ref()
        .and_then(|event| event.get(key))
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(fallback)
        .to_string()
}

fn nested_panic_diagnostic(path: Option<&Path>) -> Option<PanicDiagnostic> {
    let text = std::fs::read_to_string(path?).ok()?;
    text.lines().rev().find_map(|line| {
        let event = serde_json::from_str::<Value>(line).ok()?;
        if event.get("event").and_then(Value::as_str) != Some("panic_caught") {
            return None;
        }
        Some(PanicDiagnostic {
            message: event
                .get("panic_message")
                .or_else(|| event.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("non-string panic payload")
                .to_string(),
            location: event
                .get("panic_location")
                .or_else(|| event.get("location"))
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
        })
    })
}

fn current_reproduction_command() -> String {
    let command = std::env::args_os()
        .map(|argument| shell_quote(&argument.to_string_lossy()))
        .collect::<Vec<_>>()
        .join(" ");
    if command.is_empty() {
        "commandagent".to_string()
    } else {
        command
    }
}

fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "_-./:=+,".contains(ch))
    {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\"'\"'"))
    }
}

fn display_workspace_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn panic_payload_message(payload: &(dyn Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

fn stderr_line(message: &str) {
    let _ = writeln!(std::io::stderr().lock(), "{message}");
}

pub(crate) fn report_secondary_panic(label: &str, payload: Box<dyn Any + Send>) {
    let detail = terminal_redacted(
        &panic_payload_message(payload.as_ref()),
        RedactionMode::InPanic,
    );
    stderr_line(&format!(
        "internal panic boundary: panic while {label}: {detail}"
    ));
}

#[cfg(test)]
thread_local! {
    static TEST_FAULT_REQUESTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TEST_FINALIZER_FAULT_REQUESTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TEST_PANIC_HOOK_INSTALL_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_test_panic_hook_install_count() {
    TEST_PANIC_HOOK_INSTALL_COUNT.with(|count| count.set(0));
}

#[cfg(test)]
pub(crate) fn test_panic_hook_install_count() -> usize {
    TEST_PANIC_HOOK_INSTALL_COUNT.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(crate) fn request_test_fault() {
    TEST_FAULT_REQUESTED.with(|requested| requested.set(true));
}

#[cfg(test)]
pub(crate) fn inject_test_fault_if_requested() {
    let requested = TEST_FAULT_REQUESTED.with(|requested| requested.replace(false));
    if requested {
        panic!("fault injection: CLI run panic boundary");
    }
}

#[cfg(test)]
pub(crate) fn request_test_finalizer_fault() {
    TEST_FINALIZER_FAULT_REQUESTED.with(|requested| requested.set(true));
}

#[cfg(test)]
pub(crate) fn inject_test_finalizer_fault_if_requested() {
    let requested = TEST_FINALIZER_FAULT_REQUESTED.with(|requested| requested.replace(false));
    if requested {
        panic!("fault injection: direct completion finalizer panic");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(root: &Path, events: &Path) -> PanicBoundaryContext {
        PanicBoundaryContext {
            workspace_root: root.to_path_buf(),
            eval_events_path: Some(events.to_path_buf()),
            action: "UltraPlanRun(\"fault injection\")".to_string(),
            profile: "nextjs".to_string(),
            prompt_layout: "legacy".to_string(),
            reproduction_command: "commandagent --ultra-plan-run 'fault injection'".to_string(),
        }
    }

    fn read_events(path: &Path) -> Vec<Value> {
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn fault_injection_writes_terminal_event_and_recovery_note() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join(".anvil/runs/fault/events.jsonl");
        request_test_fault();

        let result = catch_with_context(context(dir.path(), &events), || {
            inject_test_fault_if_requested();
            Ok(())
        });

        let err = result.expect_err("fault injection must fail");
        assert!(err.to_string().contains("internal_panic"), "{err:#}");
        let events = read_events(&events);
        let stop = events.last().unwrap();
        assert_eq!(stop.get("event").and_then(Value::as_str), Some("run_stop"));
        assert_eq!(
            stop.get("reason").and_then(Value::as_str),
            Some("internal_panic")
        );
        assert_eq!(stop.get("ok").and_then(Value::as_bool), Some(false));
        assert_eq!(
            stop.get("panic_message").and_then(Value::as_str),
            Some("fault injection: CLI run panic boundary")
        );
        assert!(
            stop.get("panic_location")
                .and_then(Value::as_str)
                .is_some_and(|location| location.contains("cli_panic_boundary.rs")),
            "{stop:#}"
        );
        let recovery_path = stop
            .get("recovery_note_path")
            .and_then(Value::as_str)
            .unwrap();
        assert!(recovery_path.starts_with(".commandagent/repairs/repair-internal-panic-"));
        let note = std::fs::read_to_string(dir.path().join(recovery_path)).unwrap();
        assert!(note.contains("Reason: internal_panic"), "{note}");
        assert!(
            note.contains("Panic message: fault injection: CLI run panic boundary"),
            "{note}"
        );
        assert!(note.contains("Panic location:"), "{note}");
        assert!(
            note.contains("commandagent --ultra-plan-run 'fault injection'"),
            "{note}"
        );
    }

    #[test]
    fn resumed_worker_panic_keeps_original_location() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join(".anvil/runs/worker-fault/events.jsonl");

        let result = catch_with_context(context(dir.path(), &events), || {
            let payload = std::thread::spawn(|| {
                panic!("fault injection: resumed worker panic");
            })
            .join()
            .expect_err("worker must panic");
            std::panic::resume_unwind(payload)
        });

        assert!(result.unwrap_err().to_string().contains("internal_panic"));
        let events = read_events(&events);
        let stop = events.last().unwrap();
        assert_eq!(
            stop.get("panic_message").and_then(Value::as_str),
            Some("fault injection: resumed worker panic")
        );
        assert!(
            stop.get("panic_location")
                .and_then(Value::as_str)
                .is_some_and(|location| location.contains("cli_panic_boundary.rs")),
            "{stop:#}"
        );
        assert_ne!(
            stop.get("panic_location").and_then(Value::as_str),
            Some("unknown")
        );
    }

    #[test]
    fn normal_result_does_not_add_terminal_event_or_recovery_note() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join(".anvil/runs/normal/events.jsonl");
        let event_path = events.clone();

        let result = catch_with_context(context(dir.path(), &events), || {
            crate::eval_events::emit(
                Some(&event_path),
                json!({"event": "normal_marker", "status": "completed"}),
            );
            Ok(())
        });

        result.unwrap();
        let events = read_events(&events);
        assert_eq!(events.len(), 1, "{events:#?}");
        assert_eq!(
            events[0].get("event").and_then(Value::as_str),
            Some("normal_marker")
        );
        assert!(!dir.path().join(".commandagent/repairs").exists());
    }

    #[test]
    fn recovery_note_and_terminal_event_scrub_a_registered_secret() {
        // The panic boundary module is private to the crate, so the note/model
        // boundary is exercised here rather than from an integration test. Only
        // the thread-local scope is set, so this never disturbs a sibling lib
        // test's process-global scope registry.
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join(".commandagent/runs/secret/events.jsonl");
        let canary = "H01_CANARY_JwtStyle_NonPrefix_29486";
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register(canary);
        crate::sensitive_data::set_current(Some(
            crate::sensitive_data::RedactionContext::from_catalog(catalog),
        ));
        let mut context = context(dir.path(), &events);
        context.reproduction_command = format!("commandagent --ultra-plan-run '{canary}'");

        let result = catch_with_context(context, || {
            panic!("panic carrying {canary}");
        });
        assert!(result.unwrap_err().to_string().contains("internal_panic"));

        let events = read_events(&events);
        let stop = events.last().unwrap();
        let relative = stop
            .get("recovery_note_path")
            .and_then(Value::as_str)
            .unwrap();
        assert!(!relative.is_empty(), "{stop:#}");
        let note = std::fs::read_to_string(dir.path().join(relative)).unwrap();
        assert!(!note.contains(canary), "recovery note leaked: {note}");
        assert!(note.contains("<redacted>"), "{note}");
        assert!(!note.contains("H01_CANARY"), "{note}");
        let rendered = format!("{stop:#}");
        assert!(
            !rendered.contains(canary),
            "terminal event leaked: {rendered}"
        );
        assert!(
            !std::fs::read_to_string(dir.path().join(".commandagent/runs/secret/summary.md"))
                .unwrap_or_default()
                .contains(canary)
        );
        crate::sensitive_data::set_current(None);
    }

    fn read_recovery_note(root: &Path) -> String {
        std::fs::read_dir(root.join(".commandagent/repairs"))
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| std::fs::read_to_string(entry.path()).unwrap())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn r20_panic_note_is_scrubbed_on_a_thread_without_a_current_scope() {
        // The scope registry is process-global, so run this in a child process:
        // a concurrent `reset_scopes_for_tests` in a sibling lib test would
        // otherwise clear this test's registered scope.
        let exe = std::env::current_exe().unwrap();
        let status = std::process::Command::new(exe)
            .args(["--ignored", "--nocapture", "r20_scope_registry_child"])
            .status()
            .unwrap();
        assert!(status.success(), "r20 child exited with {status}");
    }

    #[test]
    #[ignore]
    fn r20_scope_registry_child() {
        // The panicking thread installs no thread-local scope; the note is still
        // scrubbed because the boundary resolves the workspace scope by path.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let events = root.join(".commandagent/runs/thread/events.jsonl");
        let canary = "H01_CANARY_JwtStyle_NonPrefix_29486";
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register(canary);
        crate::sensitive_data::install_scope(catalog, Some(&root), Some(&events));

        let thread_root = root.clone();
        let thread_events = events.clone();
        let handle = std::thread::spawn(move || {
            crate::sensitive_data::set_current(None);
            let mut ctx = context(&thread_root, &thread_events);
            ctx.reproduction_command = format!("commandagent --token {canary}");
            let result = catch_with_context(ctx, || panic!("thread panic {canary}"));
            assert!(result.unwrap_err().to_string().contains("internal_panic"));
            let note = read_recovery_note(&thread_root);
            assert!(!note.contains(canary), "{note}");
        });
        handle.join().unwrap();
    }

    #[test]
    fn r21_multibyte_panic_scrub_does_not_double_panic() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join(".commandagent/runs/mb/events.jsonl");
        let canary = "H09_日本語_Canary_秘密値_5521";
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register(canary);
        crate::sensitive_data::set_current(Some(
            crate::sensitive_data::RedactionContext::from_catalog(catalog),
        ));

        let mut ctx = context(dir.path(), &events);
        ctx.reproduction_command = format!("commandagent --token {canary}");
        let result = catch_with_context(ctx, || panic!("multibyte {canary}"));
        assert!(result.unwrap_err().to_string().contains("internal_panic"));
        let note = read_recovery_note(dir.path());
        assert!(!note.contains(canary), "{note}");
        assert!(!note.contains("日本語"), "{note}");
        crate::sensitive_data::set_current(None);
    }

    #[test]
    fn r22_redacted_reproduction_command_is_marked_not_rerunnable() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join(".commandagent/runs/rerun/events.jsonl");
        let canary = "H01_CANARY_JwtStyle_NonPrefix_29486";
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register(canary);
        crate::sensitive_data::set_current(Some(
            crate::sensitive_data::RedactionContext::from_catalog(catalog),
        ));

        let mut ctx = context(dir.path(), &events);
        ctx.reproduction_command = format!("commandagent --ultra-plan-run '{canary}'");
        let result = catch_with_context(ctx, || panic!("boom"));
        assert!(result.unwrap_err().to_string().contains("internal_panic"));
        let note = read_recovery_note(dir.path());
        assert!(!note.contains(canary), "{note}");
        assert!(
            note.contains("cannot be re-run as written"),
            "the redacted command must be marked not re-runnable: {note}"
        );
        crate::sensitive_data::set_current(None);
    }

    #[test]
    fn recovery_note_io_failure_is_recorded_without_second_unwind() {
        let dir = tempfile::tempdir().unwrap();
        let workspace_file = dir.path().join("workspace-file");
        std::fs::write(&workspace_file, "not a directory").unwrap();
        let events = dir.path().join("events.jsonl");
        request_test_fault();

        let result = catch_with_context(context(&workspace_file, &events), || {
            inject_test_fault_if_requested();
            Ok(())
        });

        assert!(result.unwrap_err().to_string().contains("internal_panic"));
        let events = read_events(&events);
        let stop = events.last().unwrap();
        assert_eq!(
            stop.get("recovery_note_path").and_then(Value::as_str),
            Some("")
        );
        assert!(
            stop.get("recovery_note_error")
                .and_then(Value::as_str)
                .is_some_and(|error| !error.is_empty()),
            "{stop:#}"
        );
    }

    #[test]
    fn overlapping_slash_guard_cannot_take_the_boundary_owner_panic() {
        // Forces the order from Issue #1012: the boundary guard is installed, a slash
        // guard on another thread tries to install while it is held, then the boundary
        // owner thread panics. The boundary must still record the panic location.
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join(".anvil/runs/overlap/events.jsonl");
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let (tried_tx, tried_rx) = std::sync::mpsc::channel::<bool>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let slash = std::thread::spawn(move || {
            go_rx.recv().unwrap();
            let guard = crate::tui::slash::try_install_test_panic_hook();
            let overlapped = guard.is_some();
            tried_tx.send(overlapped).unwrap();
            done_rx.recv().unwrap();
            drop(guard);
            overlapped
        });
        request_test_fault();

        let result = catch_with_context(context(dir.path(), &events), || {
            go_tx.send(()).unwrap();
            tried_rx.recv().unwrap();
            inject_test_fault_if_requested();
            Ok(())
        });
        done_tx.send(()).unwrap();
        let overlapped = slash.join().unwrap();

        assert!(result.unwrap_err().to_string().contains("internal_panic"));
        let events = read_events(&events);
        let stop = events.last().unwrap();
        assert_eq!(
            stop.get("panic_message").and_then(Value::as_str),
            Some("fault injection: CLI run panic boundary")
        );
        assert!(
            stop.get("panic_location")
                .and_then(Value::as_str)
                .is_some_and(|location| location.contains("cli_panic_boundary.rs")),
            "{stop:#}"
        );
        assert!(
            !overlapped,
            "a slash panic hook must not be installed while the boundary hook is held"
        );
    }

    #[test]
    fn slash_guard_on_another_thread_waits_until_the_boundary_guard_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join(".anvil/runs/wait/events.jsonl");
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let (installed_tx, installed_rx) = std::sync::mpsc::channel::<()>();
        let slash = std::thread::spawn(move || {
            go_rx.recv().unwrap();
            let guard = crate::tui::slash::install_test_panic_hook();
            installed_tx.send(()).unwrap();
            drop(guard);
        });
        let slash_thread = slash.thread().id();
        let mut installed_while_held = None;
        request_test_fault();

        let result = catch_with_context(context(dir.path(), &events), || {
            go_tx.send(()).unwrap();
            wait_until_waiting_for_panic_hook(slash_thread);
            installed_while_held = Some(installed_rx.try_recv());
            inject_test_fault_if_requested();
            Ok(())
        });
        installed_rx.recv().unwrap();
        slash.join().unwrap();

        assert_eq!(
            installed_while_held,
            Some(Err(std::sync::mpsc::TryRecvError::Empty)),
            "the slash guard must not be installed while the boundary guard is held"
        );
        assert!(result.unwrap_err().to_string().contains("internal_panic"));
        let events = read_events(&events);
        let stop = events.last().unwrap();
        assert!(
            stop.get("panic_location")
                .and_then(Value::as_str)
                .is_some_and(|location| location.contains("cli_panic_boundary.rs")),
            "{stop:#}"
        );
    }

    #[test]
    fn nested_guards_restore_the_exact_previous_hook() {
        let sentinel = TestPanicHookSentinel::install();
        let captured = Arc::new(Mutex::new(Vec::new()));

        // Assertions wait until the guards are gone: a guard cannot be removed
        // from a panicking thread.
        let boundary = install_panic_hook(Arc::clone(&captured));
        let replaced_by_boundary = !sentinel.is_installed();
        let slash = crate::tui::slash::install_test_panic_hook();
        let replaced_by_slash = !sentinel.is_installed();
        drop(slash);
        let still_replaced_by_boundary = !sentinel.is_installed();
        drop(boundary);

        assert!(replaced_by_boundary);
        assert!(replaced_by_slash);
        assert!(still_replaced_by_boundary);
        assert!(sentinel.is_installed());
        let _ = std::thread::spawn(|| panic!("nested guards: after the guards are removed")).join();
        assert_eq!(
            sentinel.seen("nested guards: after the guards are removed"),
            1
        );
        assert!(
            !captured
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .iter()
                .any(|diagnostic| diagnostic.message.starts_with("nested guards:"))
        );
    }

    #[test]
    fn other_thread_panic_reaches_the_previous_hook_and_owner_panic_does_not() {
        let sentinel = TestPanicHookSentinel::install();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let guard = install_panic_hook(Arc::clone(&captured));

        let _ = std::thread::spawn(|| panic!("boundary other thread panic")).join();
        let owner = std::panic::catch_unwind(|| panic!("boundary owner thread panic"));
        drop(guard);

        assert!(owner.is_err());
        assert_eq!(sentinel.seen("boundary other thread panic"), 1);
        assert_eq!(sentinel.seen("boundary owner thread panic"), 0);

        // Other tests' threads may panic while the guard is installed; keep only
        // this test's panics.
        let captured = captured
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .filter(|diagnostic| diagnostic.message.starts_with("boundary "))
            .cloned()
            .collect::<Vec<_>>();
        let messages = captured
            .iter()
            .map(|diagnostic| diagnostic.message.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            messages,
            ["boundary other thread panic", "boundary owner thread panic"]
        );
        assert!(
            captured
                .iter()
                .all(|diagnostic| diagnostic.location.contains("cli_panic_boundary.rs")),
            "{captured:?}"
        );
        assert!(sentinel.is_installed());
    }

    #[test]
    fn slash_guard_nested_inside_the_boundary_guard_on_one_thread_returns() {
        // The REPL installs the slash guard inside the CLI boundary guard on the
        // same thread (lib.rs catch_cli_run -> repl -> slash::handle_command). A
        // shared lock that cannot be re-entered would deadlock here, so the run is
        // on its own thread and a bounded wait turns a stop into a failure.
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let dir = tempfile::tempdir().unwrap();
            let events = dir.path().join(".anvil/runs/nested/events.jsonl");
            let sentinel = TestPanicHookSentinel::install();
            let mut slash_record = None;
            let mut inner_caught = false;
            let result = catch_with_context(context(dir.path(), &events), || {
                let (slash, read) =
                    crate::tui::slash::install_test_panic_hook_with_record("nested on one thread:");
                let inner =
                    std::panic::catch_unwind(|| panic!("nested on one thread: slash command"));
                inner_caught = inner.is_err();
                drop(slash);
                slash_record = read();
                panic!("nested on one thread: boundary run");
            });
            let stop = read_events(&events).last().cloned().unwrap();
            let restored = sentinel.is_installed();
            let forwarded = sentinel.seen("nested on one thread: slash command")
                + sentinel.seen("nested on one thread: boundary run");
            drop(sentinel);
            done_tx
                .send((
                    result.map_err(|err| err.to_string()),
                    stop,
                    (inner_caught, slash_record),
                    restored,
                    forwarded,
                ))
                .unwrap();
        });

        let (result, stop, (inner_caught, slash_record), restored, forwarded) = done_rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("nesting the slash guard inside the boundary guard must not stop");

        assert!(inner_caught);
        assert!(result.unwrap_err().contains("internal_panic"));
        let (message, location) = slash_record.expect("the slash hook records its panic");
        assert_eq!(message, "nested on one thread: slash command");
        assert!(location.contains("cli_panic_boundary.rs"), "{location}");
        assert_eq!(
            stop.get("panic_message").and_then(Value::as_str),
            Some("nested on one thread: boundary run")
        );
        assert!(
            stop.get("panic_location")
                .and_then(Value::as_str)
                .is_some_and(|location| location.contains("cli_panic_boundary.rs")),
            "{stop:#}"
        );
        assert!(restored, "the hook from before the guards must be back");
        assert_eq!(forwarded, 0, "owner-thread panics stay with the guards");
    }
    fn protected_test_config(workspace: &Path, events: &Path) -> Config {
        let mut config = Config::from_cli(<crate::cli::Cli as clap::Parser>::parse_from([
            "commandagent",
            "--cwd",
            workspace.to_str().unwrap(),
            "--state-dir",
            workspace.join("state").to_str().unwrap(),
            "--provider",
            "ollama",
            "--model",
            "m",
            "--planner-provider",
            "ollama",
            "--planner-model",
            "m",
            "--no-preset",
        ]))
        .unwrap();
        config.eval_events_path = Some(events.to_path_buf());
        config
    }

    fn write_test_events(path: &Path, events: &[Value]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut text = String::new();
        for event in events {
            text.push_str(&serde_json::to_string(event).unwrap());
            text.push('\n');
        }
        std::fs::write(path, text).unwrap();
    }

    struct ProtectedFixture {
        _temp: tempfile::TempDir,
        workspace: PathBuf,
        startup: PathBuf,
        startup_summary: PathBuf,
        bad: PathBuf,
        good: PathBuf,
        config: Config,
    }

    fn protected_fixture() -> ProtectedFixture {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let startup = workspace.join(".commandagent/runs/z-startup/events.jsonl");
        let bad = workspace.join(".commandagent/runs/a-bad/events.jsonl");
        let good = workspace.join(".commandagent/runs/b-good/events.jsonl");
        write_test_events(
            &startup,
            &[
                json!({"event": "run_start"}),
                json!({"event": "route_confirmed"}),
                json!({"event": "tui_command_stop", "ok": true, "status": "completed"}),
                json!({"event": "run_stop", "ok": true, "status": "completed"}),
            ],
        );
        write_test_events(&bad, &[json!({"event": "route_confirmed"})]);
        write_test_events(&good, &[json!({"event": "route_confirmed"})]);
        let startup_summary = startup.with_file_name("summary.md");
        std::fs::write(&startup_summary, "Status: completed\n").unwrap();
        let config = protected_test_config(&workspace, &startup);
        ProtectedFixture {
            _temp: temp,
            workspace,
            startup,
            startup_summary,
            bad,
            good,
            config,
        }
    }

    fn protect_fixture(fixture: &ProtectedFixture) {
        let config = &fixture.config;
        crate::tui::repl::run_exit::protect_rotation(None, config, &fixture.startup, config);
        crate::tui::repl::run_exit::protect_rotation(
            Some(&fixture.startup),
            config,
            &fixture.bad,
            config,
        );
        crate::tui::repl::run_exit::record_dispatch_start(
            Some(&fixture.bad),
            config,
            "/ultra-plan-run --profile python-cli bad",
        );
        crate::tui::repl::run_exit::protect_rotation(
            Some(&fixture.bad),
            config,
            &fixture.good,
            config,
        );
        crate::tui::repl::run_exit::record_dispatch_start(
            Some(&fixture.good),
            config,
            "/ultra-plan-run --profile python-cli good",
        );
    }

    fn spawn_registered_test_child(workspace: &Path) -> std::process::Child {
        use std::os::unix::process::CommandExt;
        let mut command = std::process::Command::new("sleep");
        command.arg("30");
        command.process_group(0);
        let child = command.spawn().unwrap();
        crate::bounded_process::register_server_child(&child, "sleep 30", "test", workspace);
        child
    }

    fn assert_test_child_stopped(mut child: std::process::Child) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "child was not stopped"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert!(!status.success(), "{status}");
    }

    fn assert_protected_finalization(
        fixture: &ProtectedFixture,
        startup_bytes: &[u8],
        startup_summary: &str,
        result: anyhow::Result<()>,
        child: std::process::Child,
    ) {
        let error = result.expect_err("panic boundary must return an error");
        let text = error.to_string();
        assert!(text.contains("internal_panic"), "{text}");
        assert!(
            text.contains("recovery note: .commandagent/repairs/"),
            "{text}"
        );
        assert_eq!(crate::cli_error_exit_code(&error), 1);
        let note_path = text
            .split("recovery note: ")
            .nth(1)
            .and_then(|tail| tail.split(' ').next())
            .expect("recovery note path")
            .trim_end_matches(';');
        let note = std::fs::read_to_string(fixture.workspace.join(note_path)).unwrap();
        assert!(note.contains("Reason: internal_panic"), "{note}");
        assert_test_child_stopped(child);
        assert_eq!(std::fs::read(&fixture.startup).unwrap(), startup_bytes);
        assert_eq!(
            std::fs::read_to_string(&fixture.startup_summary).unwrap(),
            startup_summary
        );
        let good = read_events(&fixture.good);
        let good_stop = good
            .iter()
            .rev()
            .find(|event| event.get("event").and_then(Value::as_str) == Some("tui_command_stop"))
            .expect("remaining open stream was not closed");
        assert_eq!(
            good_stop.get("status").and_then(Value::as_str),
            Some("aborted")
        );
        assert_eq!(
            good_stop.get("failure_kind").and_then(Value::as_str),
            Some("tui_command_aborted")
        );
        assert_eq!(
            good_stop.get("command").and_then(Value::as_str),
            Some("/ultra-plan-run --profile python-cli good")
        );
        assert_eq!(
            good_stop.get("session_status").and_then(Value::as_str),
            Some("process_exited")
        );
        assert_eq!(
            good_stop.get("repl_status").and_then(Value::as_str),
            Some("not_applicable")
        );
    }

    #[cfg(unix)]
    #[test]
    fn panic_boundary_survives_second_stream_panic_and_closes_remaining_streams() {
        let fixture = protected_fixture();
        let _scope = crate::tui::repl::run_exit::SessionScope::enter(&fixture.config);
        protect_fixture(&fixture);
        crate::tui::repl::run_exit::set_test_stream_failure(
            &fixture.bad,
            crate::tui::repl::run_exit::TestStreamFailure::Panic,
        );
        let startup_bytes = std::fs::read(&fixture.startup).unwrap();
        let startup_summary = std::fs::read_to_string(&fixture.startup_summary).unwrap();
        let child = spawn_registered_test_child(&fixture.workspace);
        request_test_fault();
        let result = catch_with_context(context(&fixture.workspace, &fixture.startup), || {
            inject_test_fault_if_requested();
            Ok(())
        });
        assert_protected_finalization(&fixture, &startup_bytes, &startup_summary, result, child);
    }

    #[cfg(unix)]
    #[test]
    fn panic_boundary_recovers_poisoned_registry_and_closes_remaining_streams() {
        crate::cli_pack::tests::own_process::run(
            "cli_panic_boundary::tests::panic_boundary_recovers_poisoned_registry_and_closes_remaining_streams",
            poisoned_registry_scenario,
        );
    }

    #[cfg(unix)]
    fn poisoned_registry_scenario() {
        let fixture = protected_fixture();
        let _scope = crate::tui::repl::run_exit::SessionScope::enter(&fixture.config);
        protect_fixture(&fixture);
        let startup_bytes = std::fs::read(&fixture.startup).unwrap();
        let startup_summary = std::fs::read_to_string(&fixture.startup_summary).unwrap();
        let child = spawn_registered_test_child(&fixture.workspace);
        crate::bounded_process::poison_server_child_registry_for_test();
        request_test_fault();
        let result = catch_with_context(context(&fixture.workspace, &fixture.startup), || {
            inject_test_fault_if_requested();
            Ok(())
        });
        assert_protected_finalization(&fixture, &startup_bytes, &startup_summary, result, child);
    }

    #[cfg(unix)]
    const STDERR_CHILD_ENV: &str = "COMMANDAGENT_TEST_ISSUE1607_STDERR_CHILD";
    #[cfg(unix)]
    const STDERR_RESULT_ENV: &str = "COMMANDAGENT_TEST_ISSUE1607_STDERR_RESULT";
    #[cfg(unix)]
    const STDERR_TEST_NAME: &str = "cli_panic_boundary::tests::panic_boundary_survives_closed_stderr_and_closes_remaining_streams";

    #[cfg(unix)]
    #[test]
    fn panic_boundary_survives_closed_stderr_and_closes_remaining_streams() {
        if std::env::var_os(STDERR_CHILD_ENV).is_some() {
            let result_path = std::path::PathBuf::from(
                std::env::var_os(STDERR_RESULT_ENV).expect("closed-stderr result path"),
            );
            let probe = std::panic::catch_unwind(|| {
                eprintln!("issue1607 closed stderr probe");
            });
            assert!(
                probe.is_err(),
                "eprintln! must panic when stderr has no reader"
            );
            run_closed_stderr_boundary_scenario();
            std::fs::write(result_path, "ok").unwrap();
            return;
        }
        use std::os::fd::FromRawFd;
        let mut fds = [0_i32; 2];
        // SAFETY: `fds` is a valid two-element array for `pipe`; success fills
        // both owned descriptors.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: `fds[0]` is the pipe read end, closed before the child starts
        // so every write to the inherited write end fails with EPIPE.
        unsafe {
            libc::close(fds[0]);
        }
        // SAFETY: `fds[1]` is the owned pipe write end moved into `OwnedFd`.
        let stderr = unsafe { std::os::fd::OwnedFd::from_raw_fd(fds[1]) };
        let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let result_path = scratch.join(format!("issue1607-stderr-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&result_path);
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", STDERR_TEST_NAME, "--nocapture"])
            .env(STDERR_CHILD_ENV, "1")
            .env(STDERR_RESULT_ENV, &result_path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::from(stderr));
        let output = command.output().unwrap();
        let recorded = std::fs::read_to_string(&result_path).unwrap_or_default();
        let _ = std::fs::remove_file(&result_path);
        assert!(
            output.status.success(),
            "closed-stderr child failed: {output:?}\nstdout={}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert_eq!(
            recorded,
            "ok",
            "closed-stderr child did not record success: stdout={}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    #[cfg(unix)]
    fn run_closed_stderr_boundary_scenario() {
        let fixture = protected_fixture();
        let _scope = crate::tui::repl::run_exit::SessionScope::enter(&fixture.config);
        protect_fixture(&fixture);
        let mut permissions = std::fs::metadata(&fixture.bad).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&fixture.bad, permissions).unwrap();
        let startup_bytes = std::fs::read(&fixture.startup).unwrap();
        let startup_summary = std::fs::read_to_string(&fixture.startup_summary).unwrap();
        let child = spawn_registered_test_child(&fixture.workspace);
        request_test_fault();
        let result = catch_with_context(context(&fixture.workspace, &fixture.startup), || {
            inject_test_fault_if_requested();
            Ok(())
        });
        assert_protected_finalization(&fixture, &startup_bytes, &startup_summary, result, child);
    }

    #[test]
    fn panic_after_rotation_reads_panic_location_from_current_stream_first() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let startup = workspace.join(".commandagent/runs/startup/events.jsonl");
        let current = workspace.join(".commandagent/runs/current/events.jsonl");
        write_test_events(
            &startup,
            &[json!({
                "event": "panic_caught",
                "panic_message": "old panic",
                "panic_location": "src/old.rs:1:1",
            })],
        );
        write_test_events(
            &current,
            &[json!({
                "event": "panic_caught",
                "panic_message": "rotated slash panic",
                "panic_location": "src/current.rs:42:7",
            })],
        );
        let config = protected_test_config(&workspace, &startup);
        let _scope = crate::tui::repl::run_exit::SessionScope::enter(&config);
        crate::tui::repl::run_exit::update_current(Some(&current));
        let result = catch_with_context(context(&workspace, &startup), || {
            std::panic::resume_unwind(Box::new("rotated slash panic"));
        });
        let error = result.expect_err("panic boundary must return an error");
        let text = error.to_string();
        assert!(text.contains("src/current.rs:42:7"), "{text}");
        assert!(!text.contains("src/old.rs:1:1"), "{text}");
        let note_path = text
            .split("recovery note: ")
            .nth(1)
            .and_then(|tail| tail.split(' ').next())
            .expect("recovery note path")
            .trim_end_matches(';');
        let note = std::fs::read_to_string(workspace.join(note_path)).unwrap();
        assert!(
            note.contains("Panic location: src/current.rs:42:7"),
            "{note}"
        );
        assert!(!note.contains("src/old.rs:1:1"), "{note}");
    }

    fn issue1613_scratch_dir(label: &str) -> PathBuf {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/scratch/issue1613-unit")
            .join(format!("{}-{label}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn issue1613_internal_panic_stderr_is_redacted() {
        let exe = std::env::current_exe().unwrap();
        let output = std::process::Command::new(exe)
            .args([
                "--ignored",
                "--exact",
                "cli_panic_boundary::tests::issue1613_child_internal_panic_stderr",
                "--nocapture",
            ])
            .env("COMMANDAGENT_ISSUE1613_UNIT_CHILD", "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "child failed:\n{stderr}");
        assert!(
            !stderr.contains("H1613_UNIT_CANARY_4d2e9f"),
            "raw canary on stderr:\n{stderr}"
        );
        assert!(
            stderr.contains("<redacted>") || stderr.contains("message withheld"),
            "no redaction marker on stderr:\n{stderr}"
        );
        assert!(stderr.contains("internal panic caught:"), "{stderr}");
    }

    #[test]
    #[ignore]
    fn issue1613_child_internal_panic_stderr() {
        if std::env::var_os("COMMANDAGENT_ISSUE1613_UNIT_CHILD").is_none() {
            return;
        }
        const CANARY: &str = "H1613_UNIT_CANARY_4d2e9f";
        let dir = issue1613_scratch_dir("internal-panic");
        let events = dir.join("events.jsonl");
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register(CANARY);
        crate::sensitive_data::set_current(Some(
            crate::sensitive_data::RedactionContext::from_catalog(catalog),
        ));
        let ctx = context(&dir, &events);
        let result = catch_with_context(ctx, || panic!("unit panic {CANARY}"));
        let error = result.expect_err("panic boundary must return an error");
        eprintln!("error: {error:#}");
        assert!(error.to_string().contains("internal_panic"));
        crate::sensitive_data::set_current(None);
    }

    #[test]
    fn issue1613_resumed_unwind_stderr_is_redacted() {
        let exe = std::env::current_exe().unwrap();
        let output = std::process::Command::new(exe)
            .args([
                "--ignored",
                "--exact",
                "cli_panic_boundary::tests::issue1613_child_resumed_unwind_stderr",
                "--nocapture",
            ])
            .env("COMMANDAGENT_ISSUE1613_UNIT_CHILD", "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "child failed:\n{stderr}");
        assert!(
            !stderr.contains("H1613_UNIT_RESUME_CANARY_9b1c"),
            "raw canary on stderr:\n{stderr}"
        );
        assert!(
            stderr.contains("<redacted>") || stderr.contains("message withheld"),
            "no redaction marker on stderr:\n{stderr}"
        );
    }

    #[test]
    #[ignore]
    fn issue1613_child_resumed_unwind_stderr() {
        if std::env::var_os("COMMANDAGENT_ISSUE1613_UNIT_CHILD").is_none() {
            return;
        }
        const CANARY: &str = "H1613_UNIT_RESUME_CANARY_9b1c";
        let dir = issue1613_scratch_dir("resumed-unwind");
        let events = dir.join("events.jsonl");
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register(CANARY);
        crate::sensitive_data::set_current(Some(
            crate::sensitive_data::RedactionContext::from_catalog(catalog),
        ));
        let ctx = context(&dir, &events);
        let result = catch_with_context(ctx, || {
            std::panic::resume_unwind(Box::new(format!("resumed unwind {CANARY}")));
        });
        let error = result.expect_err("panic boundary must return an error");
        eprintln!("error: {error:#}");
        assert!(error.to_string().contains("internal_panic"));
        crate::sensitive_data::set_current(None);
    }

    #[test]
    fn issue1613_secondary_panic_stderr_is_redacted() {
        let exe = std::env::current_exe().unwrap();
        let output = std::process::Command::new(exe)
            .args([
                "--ignored",
                "--exact",
                "cli_panic_boundary::tests::issue1613_child_secondary_panic_stderr",
                "--nocapture",
            ])
            .env("COMMANDAGENT_ISSUE1613_UNIT_CHILD", "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "child failed:\n{stderr}");
        assert!(
            !stderr.contains("H1613_UNIT_SECONDARY_CANARY_3e7d"),
            "raw canary on stderr:\n{stderr}"
        );
        assert!(
            stderr.contains("<redacted>") || stderr.contains("message withheld"),
            "no redaction marker on stderr:\n{stderr}"
        );
    }

    #[test]
    #[ignore]
    fn issue1613_child_secondary_panic_stderr() {
        if std::env::var_os("COMMANDAGENT_ISSUE1613_UNIT_CHILD").is_none() {
            return;
        }
        const CANARY: &str = "H1613_UNIT_SECONDARY_CANARY_3e7d";
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register(CANARY);
        crate::sensitive_data::set_current(Some(
            crate::sensitive_data::RedactionContext::from_catalog(catalog),
        ));
        report_secondary_panic("unit cleanup", Box::new(format!("secondary {CANARY}")));
        crate::sensitive_data::set_current(None);
    }

    fn run_issue1613_child(
        test: &str,
        marker: &str,
        extra_env: &[(&str, &str)],
    ) -> std::process::Output {
        let exe = std::env::current_exe().unwrap();
        let name = format!("cli_panic_boundary::tests::{test}");
        let home = issue1613_scratch_dir("child-env");
        let mut command = std::process::Command::new(exe);
        command
            .args(["--ignored", "--exact", &name, "--nocapture"])
            .env_clear()
            .env(marker, "1")
            .env("HOME", &home)
            .env("TMPDIR", &home)
            .stdin(std::process::Stdio::null());
        for (key, value) in extra_env {
            command.env(key, value);
        }
        let mut child = command
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let status = loop {
            match child.try_wait().unwrap() {
                Some(status) => break status,
                None => {
                    if std::time::Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        panic!(
                            "hook waited on the stderr lock: child {test} did not finish within 10 seconds"
                        );
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        };
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        if let Some(mut handle) = child.stdout.take() {
            let _ = std::io::Read::read_to_end(&mut handle, &mut stdout);
        }
        if let Some(mut handle) = child.stderr.take() {
            let _ = std::io::Read::read_to_end(&mut handle, &mut stderr);
        }
        std::process::Output {
            status,
            stdout,
            stderr,
        }
    }

    #[test]
    fn issue1613_registry_lock_held_panic_fails_closed() {
        let output = run_issue1613_child(
            "issue1613_child_registry_lock_held_panic",
            "COMMANDAGENT_ISSUE1613_UNIT_CHILD",
            &[],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "child failed:\n{stderr}");
        assert!(!stderr.contains("H1613_UNIT_LOCK_CANARY_6f2a"), "{stderr}");
        assert!(
            stderr.contains("message withheld (terminal redaction unavailable)"),
            "{stderr}"
        );
        assert!(
            stderr.contains("panicked at src/sensitive_data.rs"),
            "{stderr}"
        );
    }

    #[test]
    #[ignore]
    fn issue1613_child_registry_lock_held_panic() {
        if std::env::var_os("COMMANDAGENT_ISSUE1613_UNIT_CHILD").is_none() {
            return;
        }
        const CANARY: &str = "H1613_UNIT_LOCK_CANARY_6f2a";
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register(CANARY);
        crate::sensitive_data::set_current(Some(
            crate::sensitive_data::RedactionContext::from_catalog(catalog),
        ));
        install_process_panic_hook();
        let caught = std::panic::catch_unwind(|| {
            crate::sensitive_data::panic_while_holding_registry_lock_for_test(&format!(
                "held lock {CANARY}"
            ));
        });
        assert!(caught.is_err());
        let after_poison = crate::sensitive_data::redact_terminal_text(
            &format!("after poison {CANARY}"),
            RedactionMode::FinalError,
        );
        assert_eq!(
            after_poison,
            TerminalRedaction::Unavailable(
                crate::sensitive_data::TERMINAL_REDACTION_UNAVAILABLE.to_string()
            )
        );
        crate::sensitive_data::set_current(None);
    }

    #[test]
    fn issue1613_process_hook_redacts_and_keeps_location() {
        let output = run_issue1613_child(
            "issue1613_child_process_hook",
            "COMMANDAGENT_ISSUE1613_UNIT_CHILD",
            &[],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "child failed:\n{stderr}");
        assert!(
            !stderr.contains("H1613_PROCESS_HOOK_CANARY_1a7e"),
            "{stderr}"
        );
        assert!(stderr.contains("<redacted>"), "{stderr}");
        assert!(stderr.contains("issue1613-panic-thread"), "{stderr}");
        assert!(
            stderr.contains("panicked at src/cli_panic_boundary.rs"),
            "{stderr}"
        );
    }

    #[test]
    #[ignore]
    fn issue1613_child_process_hook() {
        if std::env::var_os("COMMANDAGENT_ISSUE1613_UNIT_CHILD").is_none() {
            return;
        }
        const CANARY: &str = "H1613_PROCESS_HOOK_CANARY_1a7e";
        let dir = issue1613_scratch_dir("process-hook");
        let events = dir.join("events.jsonl");
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register(CANARY);
        crate::sensitive_data::install_scope(catalog, Some(&dir), Some(&events));
        install_process_panic_hook();
        let sibling = std::thread::Builder::new()
            .name("issue1613-panic-thread".to_string())
            .spawn(|| panic!("other thread {CANARY}"))
            .unwrap();
        let _ = sibling.join();
        let owner = std::panic::catch_unwind(|| panic!("owner thread {CANARY}"));
        assert!(owner.is_err());
        crate::sensitive_data::set_current(None);
    }

    #[test]
    fn issue1613_process_hook_unavailable_prints_fixed_sentence_without_backtrace() {
        let output = run_issue1613_child(
            "issue1613_child_process_hook_unavailable",
            "COMMANDAGENT_ISSUE1613_UNIT_CHILD",
            &[],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "child failed:\n{stderr}");
        assert!(
            stderr.contains("message withheld (terminal redaction unavailable)"),
            "{stderr}"
        );
        assert!(
            stderr.contains("panicked at src/cli_panic_boundary.rs"),
            "{stderr}"
        );
        assert!(!stderr.contains("H1613_UNAVAILABLE_HOOK_5d1c"), "{stderr}");
        assert!(!stderr.contains("RUST_BACKTRACE"), "{stderr}");
    }

    #[test]
    #[ignore]
    fn issue1613_child_process_hook_unavailable() {
        if std::env::var_os("COMMANDAGENT_ISSUE1613_UNIT_CHILD").is_none() {
            return;
        }
        const CANARY: &str = "H1613_UNAVAILABLE_HOOK_5d1c";
        let _guard = crate::sensitive_data::terminal::install_test_sources(
            crate::sensitive_data::terminal::SourceSnapshot {
                current: Ok(Vec::new()),
                staging: Ok(Vec::new()),
                registry: Ok(Vec::new()),
                base: crate::sensitive_data::terminal::BaseOutcome::NotBuilt,
                extra: Ok(Vec::new()),
            },
        );
        install_process_panic_hook();
        let _ = std::panic::catch_unwind(|| panic!("unavailable {CANARY}"));
    }

    #[test]
    fn issue1613_stderr_lock_held_panic_finishes_quickly() {
        let output = run_issue1613_child(
            "issue1613_child_stderr_lock_held",
            "COMMANDAGENT_ISSUE1613_UNIT_CHILD",
            &[],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "child failed:\n{stderr}");
        assert!(
            !stderr.contains("H1613_STDERR_LOCK_CANARY_2b9d"),
            "{stderr}"
        );
        assert!(stderr.contains("<redacted>"), "{stderr}");
        assert!(
            stderr.contains("panicked at src/cli_panic_boundary.rs"),
            "{stderr}"
        );
    }

    #[test]
    #[ignore]
    fn issue1613_child_stderr_lock_held() {
        if std::env::var_os("COMMANDAGENT_ISSUE1613_UNIT_CHILD").is_none() {
            return;
        }
        const CANARY: &str = "H1613_STDERR_LOCK_CANARY_2b9d";
        let dir = issue1613_scratch_dir("stderr-lock");
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register(CANARY);
        crate::sensitive_data::install_scope(catalog, Some(&dir), None);
        install_process_panic_hook();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let _lock = std::io::stderr().lock();
            let _ = ready_tx.send(());
            let _ = release_rx.recv();
        });
        ready_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        let started = std::time::Instant::now();
        let caught = std::panic::catch_unwind(|| panic!("stderr lock held {CANARY}"));
        let elapsed = started.elapsed();
        let _ = release_tx.send(());
        holder.join().unwrap();
        assert!(caught.is_err());
        assert!(
            elapsed < std::time::Duration::from_millis(200),
            "panic hook waited on the stderr lock: {elapsed:?}"
        );
        crate::sensitive_data::set_current(None);
    }

    #[test]
    fn issue1613_unavailable_boundary_keeps_location_recovery_and_exit() {
        let output = run_issue1613_child(
            "issue1613_child_unavailable_boundary",
            "COMMANDAGENT_ISSUE1613_UNIT_CHILD",
            &[],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "child failed:\n{stderr}");
        assert!(
            !stderr.contains("H1613_BOUNDARY_UNAVAILABLE_CANARY_7c3e"),
            "{stderr}"
        );
        assert!(
            stderr.contains("message withheld (terminal redaction unavailable)"),
            "{stderr}"
        );
        assert!(stderr.contains("at src/cli_panic_boundary.rs"), "{stderr}");
        assert!(
            stderr.contains("recovery note: .commandagent/repairs/"),
            "{stderr}"
        );
    }

    #[test]
    #[ignore]
    fn issue1613_child_unavailable_boundary() {
        if std::env::var_os("COMMANDAGENT_ISSUE1613_UNIT_CHILD").is_none() {
            return;
        }
        const CANARY: &str = "H1613_BOUNDARY_UNAVAILABLE_CANARY_7c3e";
        let dir = issue1613_scratch_dir("unavailable-boundary");
        let events = dir.join("events.jsonl");
        let _guard = crate::sensitive_data::terminal::install_test_sources(
            crate::sensitive_data::terminal::SourceSnapshot {
                current: Err(()),
                staging: Ok(Vec::new()),
                registry: Ok(Vec::new()),
                base: crate::sensitive_data::terminal::BaseOutcome::Values(Vec::new()),
                extra: Ok(Vec::new()),
            },
        );
        let ctx = context(&dir, &events);
        let result = catch_with_context(ctx, || panic!("boundary unavailable {CANARY}"));
        let error = result.expect_err("panic boundary must return an error");
        eprintln!("error: {error:#}");
        assert_eq!(crate::cli_error_exit_code(&error), 1);
        let text = error.to_string();
        assert!(
            text.contains("message withheld (terminal redaction unavailable)"),
            "{text}"
        );
        assert!(
            text.contains("recovery note: .commandagent/repairs/"),
            "{text}"
        );
        assert!(text.contains("cli_panic_boundary.rs"), "{text}");
        assert!(!text.contains(CANARY), "{text}");
    }

    #[cfg(unix)]
    #[test]
    fn issue1613_drop_panic_during_unwind_keeps_same_ending_and_redacts_text() {
        let without = run_issue1613_child(
            "issue1613_child_drop_panic_unwind",
            "COMMANDAGENT_ISSUE1613_ABORT_CHILD",
            &[("COMMANDAGENT_ISSUE1613_INSTALL_HOOK", "0")],
        );
        let with = run_issue1613_child(
            "issue1613_child_drop_panic_unwind",
            "COMMANDAGENT_ISSUE1613_ABORT_CHILD",
            &[("COMMANDAGENT_ISSUE1613_INSTALL_HOOK", "1")],
        );
        use std::os::unix::process::ExitStatusExt;
        assert!(without.status.code().is_none(), "{without:?}");
        assert!(with.status.code().is_none(), "{with:?}");
        assert_eq!(without.status.signal(), with.status.signal());
        let stderr = String::from_utf8_lossy(&with.stderr);
        assert!(!stderr.contains("H1613_DROP_ABORT_CANARY_4a8b"), "{stderr}");
        assert!(
            stderr.contains("<redacted>")
                || stderr.contains("message withheld (terminal redaction unavailable)"),
            "{stderr}"
        );
        assert!(
            stderr.contains("panicked at src/cli_panic_boundary.rs"),
            "{stderr}"
        );
    }

    #[cfg(unix)]
    #[test]
    #[ignore]
    fn issue1613_child_drop_panic_unwind() {
        if std::env::var_os("COMMANDAGENT_ISSUE1613_ABORT_CHILD").is_none() {
            return;
        }
        const CANARY: &str = "H1613_DROP_ABORT_CANARY_4a8b";
        let dir = issue1613_scratch_dir("drop-abort");
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register(CANARY);
        crate::sensitive_data::install_scope(catalog, Some(&dir), None);
        if std::env::var_os("COMMANDAGENT_ISSUE1613_INSTALL_HOOK").as_deref()
            == Some(std::ffi::OsStr::new("1"))
        {
            install_process_panic_hook();
        }
        struct PanicOnDrop;
        impl Drop for PanicOnDrop {
            fn drop(&mut self) {
                panic!("drop {CANARY}");
            }
        }
        let _ = std::thread::spawn(|| {
            let _guard = PanicOnDrop;
            panic!("first {CANARY}");
        })
        .join();
    }

    #[cfg(unix)]
    #[test]
    fn issue1613_thread_local_destructor_panic_keeps_same_ending_and_redacts_text() {
        let without = run_issue1613_child(
            "issue1613_child_tls_destructor_panic",
            "COMMANDAGENT_ISSUE1613_ABORT_CHILD",
            &[("COMMANDAGENT_ISSUE1613_INSTALL_HOOK", "0")],
        );
        let with = run_issue1613_child(
            "issue1613_child_tls_destructor_panic",
            "COMMANDAGENT_ISSUE1613_ABORT_CHILD",
            &[("COMMANDAGENT_ISSUE1613_INSTALL_HOOK", "1")],
        );
        use std::os::unix::process::ExitStatusExt;
        assert!(without.status.code().is_none(), "{without:?}");
        assert!(with.status.code().is_none(), "{with:?}");
        assert_eq!(without.status.signal(), with.status.signal());
        let stderr = String::from_utf8_lossy(&with.stderr);
        assert!(!stderr.contains("H1613_TLS_ABORT_CANARY_8e6f"), "{stderr}");
        assert!(
            stderr.contains("<redacted>")
                || stderr.contains("message withheld (terminal redaction unavailable)"),
            "{stderr}"
        );
        assert!(
            stderr.contains("panicked at src/cli_panic_boundary.rs"),
            "{stderr}"
        );
    }

    #[cfg(unix)]
    #[test]
    #[ignore]
    fn issue1613_child_tls_destructor_panic() {
        if std::env::var_os("COMMANDAGENT_ISSUE1613_ABORT_CHILD").is_none() {
            return;
        }
        const CANARY: &str = "H1613_TLS_ABORT_CANARY_8e6f";
        let dir = issue1613_scratch_dir("tls-abort");
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register(CANARY);
        crate::sensitive_data::install_scope(catalog, Some(&dir), None);
        if std::env::var_os("COMMANDAGENT_ISSUE1613_INSTALL_HOOK").as_deref()
            == Some(std::ffi::OsStr::new("1"))
        {
            install_process_panic_hook();
        }
        thread_local! {
            static PANIC_TLS: PanicTls = const { PanicTls };
        }
        struct PanicTls;
        impl Drop for PanicTls {
            fn drop(&mut self) {
                panic!("tls destructor {CANARY}");
            }
        }
        let _ = std::thread::spawn(|| {
            PANIC_TLS.try_with(|_| ()).ok();
        })
        .join();
    }

    #[test]
    fn issue1613_panic_block_redacts_backtrace_text() {
        const CANARY: &str = "H1613_BACKTRACE_CANARY_3f7c";
        let _guard = crate::sensitive_data::terminal::install_test_sources(
            crate::sensitive_data::terminal::SourceSnapshot {
                current: Ok(Vec::new()),
                staging: Ok(Vec::new()),
                registry: Ok(Vec::new()),
                base: crate::sensitive_data::terminal::BaseOutcome::Values(vec![
                    CANARY.to_string(),
                ]),
                extra: Ok(Vec::new()),
            },
        );
        let raw_backtrace = format!("   0: backtrace {CANARY}");
        let block = panic_terminal_block(
            &format!("thread-{CANARY}"),
            "src/file.rs:7:9",
            &format!("panic {CANARY}"),
            Some(&raw_backtrace),
            false,
        );
        assert!(!block.contains(CANARY), "{block}");
        assert!(block.contains("<redacted>"), "{block}");
        assert!(block.contains("src/file.rs:7:9"), "{block}");
        let note = panic_terminal_block(
            "plain-thread",
            "src/file.rs:7:9",
            "plain message",
            None,
            true,
        );
        assert!(note.contains("RUST_BACKTRACE=1"), "{note}");
    }

    #[test]
    fn issue1613_process_hook_rust_backtrace_output_is_redacted() {
        let output = run_issue1613_child(
            "issue1613_child_process_hook_with_backtrace",
            "COMMANDAGENT_ISSUE1613_UNIT_CHILD",
            &[("RUST_BACKTRACE", "1")],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "child failed:\n{stderr}");
        assert!(
            !stderr.contains("H1613_HOOK_BACKTRACE_CANARY_2c5d"),
            "{stderr}"
        );
        assert!(stderr.contains("<redacted>"), "{stderr}");
        assert!(
            stderr.contains("panicked at src/cli_panic_boundary.rs"),
            "{stderr}"
        );
        assert!(
            stderr.contains("backtrace"),
            "no backtrace frames:\n{stderr}"
        );
    }

    #[test]
    #[ignore]
    fn issue1613_child_process_hook_with_backtrace() {
        if std::env::var_os("COMMANDAGENT_ISSUE1613_UNIT_CHILD").is_none() {
            return;
        }
        const CANARY: &str = "H1613_HOOK_BACKTRACE_CANARY_2c5d";
        let dir = issue1613_scratch_dir("hook-backtrace");
        let events = dir.join("events.jsonl");
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register(CANARY);
        crate::sensitive_data::install_scope(catalog, Some(&dir), Some(&events));
        install_process_panic_hook();
        let _ = std::panic::catch_unwind(|| panic!("backtrace hook {CANARY}"));
        crate::sensitive_data::set_current(None);
    }

    #[test]
    fn issue1613_interrupted_panic_exit_code_is_130_and_redacted() {
        let output = run_issue1613_child(
            "issue1613_child_interrupted_panic",
            "COMMANDAGENT_ISSUE1613_UNIT_CHILD",
            &[],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "child failed:\n{stderr}");
        assert!(
            !stderr.contains("H1613_INTERRUPTED_CANARY_5b2d"),
            "{stderr}"
        );
        assert_eq!(stderr.matches("exit-code=130").count(), 2, "{stderr}");
        assert!(
            stderr.contains("message withheld (terminal redaction unavailable)"),
            "{stderr}"
        );
    }

    #[test]
    #[ignore]
    fn issue1613_child_interrupted_panic() {
        if std::env::var_os("COMMANDAGENT_ISSUE1613_UNIT_CHILD").is_none() {
            return;
        }
        const CANARY: &str = "H1613_INTERRUPTED_CANARY_5b2d";
        let dir = issue1613_scratch_dir("interrupted-redacted");
        let events = dir.join("events.jsonl");
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register(CANARY);
        crate::sensitive_data::set_current(Some(
            crate::sensitive_data::RedactionContext::from_catalog(catalog),
        ));
        let ctx = context(&dir, &events);
        let error = catch_with_context(ctx, || panic!("interrupted by user {CANARY}"))
            .expect_err("panic boundary must return an error");
        let code = crate::cli_error_exit_code(&error);
        eprintln!("exit-code={code}");
        eprintln!("error: {error:#}");
        assert_eq!(code, 130);
        assert!(!error.to_string().contains(CANARY));
        crate::sensitive_data::set_current(None);

        let dir = issue1613_scratch_dir("interrupted-unavailable");
        let events = dir.join("events.jsonl");
        let _guard = crate::sensitive_data::terminal::install_test_sources(
            crate::sensitive_data::terminal::SourceSnapshot {
                current: Err(()),
                staging: Ok(Vec::new()),
                registry: Ok(Vec::new()),
                base: crate::sensitive_data::terminal::BaseOutcome::Values(Vec::new()),
                extra: Ok(Vec::new()),
            },
        );
        let ctx = context(&dir, &events);
        let error = catch_with_context(ctx, || panic!("interrupted by user {CANARY}"))
            .expect_err("panic boundary must return an error");
        let code = crate::cli_error_exit_code(&error);
        eprintln!("exit-code={code}");
        eprintln!("error: {error:#}");
        assert_eq!(code, 130);
        let text = error.to_string();
        assert!(
            text.contains("message withheld (terminal redaction unavailable)"),
            "{text}"
        );
        assert!(!text.contains(CANARY));
    }
}
