//! Test-only detector for reads of the process-wide sandbox state from a
//! thread that does not hold [`super::SandboxTestState`] (Issue #1047).
//!
//! #992 serialized the lib tests that install or reset the sandbox state by
//! giving them a guard. A test that reads the same state without that guard can
//! still run beside them and see a foreign policy. The ratchet in
//! `docs/dev/dev-guardrails.md` cannot see this because it counts tokens, not
//! ownership.
//!
//! Every entry point that reads or writes the shared state asks this module
//! whether the calling thread holds a live guard. The guard registers a
//! generation on acquire and clears it on drop, including an unwinding drop, so
//! a later test on a reused thread cannot inherit the ownership. The generation
//! is an `AtomicU64` so a worker thread can only ever be valid while the
//! parent's guard is still alive (see [`adopt_generation`]).
//!
//! Stage 2 (PR d) enforces the check: [`ENFORCE`] is true, so a violation is
//! recorded and then panics. A violation is always written to the file named by
//! `COMMANDAGENT_SANDBOX_GUARD_REPORT` when that variable is set, so a panic
//! swallowed on a worker thread still leaves a record outside the process.

use std::cell::{Cell, RefCell};
use std::io::Write;
use std::ops::{Deref, DerefMut};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// Fail a violation after recording it. Stage 2 (PR d) turns this on now that
/// every measured lib test takes the guard.
const ENFORCE: bool = true;

/// The report the measurement runs read. Unset in a normal test run.
const REPORT_ENV: &str = "COMMANDAGENT_SANDBOX_GUARD_REPORT";

thread_local! {
    /// The generation this thread's guard owns, or 0 when it holds none.
    static OWNED_GENERATION: Cell<u64> = const { Cell::new(0) };
    /// Non-zero while this thread runs a scope that intentionally reads the
    /// shared state without a guard (the #992 negative control).
    static SUSPEND_DEPTH: Cell<u32> = const { Cell::new(0) };
    /// Test-only pause point after a valid ownership check, for ordering a
    /// lock recheck test without sleeping.
    static AFTER_ASSERT_OWNED: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
    /// Test-only pause point after a valid lock recheck, while the lock is held.
    static AFTER_RECHECK_OWNED: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
    /// Test-only pause point after ownership is cleared on unregister.
    static AFTER_UNREGISTER_OWNED: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
    /// Non-zero while a lock guard is deferring detector panics until unlock.
    static DEFERRED_VIOLATION_DEPTH: Cell<u32> = const { Cell::new(0) };
    /// The first violation deferred until the surrounding lock is released.
    static DEFERRED_VIOLATION: RefCell<Option<Violation>> = const { RefCell::new(None) };
}

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
/// The generation of the one live guard, or 0 when none is alive. The shared
/// lock admits one guard at a time, so one value is enough.
static ACTIVE_GENERATION: AtomicU64 = AtomicU64::new(0);
static OWNER_THREAD: Mutex<Option<String>> = Mutex::new(None);

/// A read that the detector saw without a live guard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Violation {
    pub(super) entry: &'static str,
    pub(super) owned_generation: u64,
    pub(super) active_generation: u64,
}

/// Check that the calling thread holds the live guard. Records the violation
/// and, because [`ENFORCE`] is true, panics.
pub(super) fn assert_owned(entry: &'static str) {
    let Some(violation) = violation(entry) else {
        run_after_assert_owned_hook();
        return;
    };
    record(&violation);
    if ENFORCE {
        panic!("{}", message(&violation));
    }
}

/// Recheck ownership after taking a process-wide state lock. On a violation
/// the lock guard is dropped first, so the panic cannot poison the mutex.
pub(super) fn recheck_owned_after_lock<'a, T>(
    entry: &'static str,
    guard: std::sync::MutexGuard<'a, T>,
) -> std::sync::MutexGuard<'a, T> {
    let Some(violation) = violation(entry) else {
        run_after_recheck_owned_hook();
        return guard;
    };
    if ENFORCE {
        drop(guard);
        record(&violation);
        panic!("{}", message(&violation));
    }
    record(&violation);
    guard
}

/// Wrap a lock guard so a deferred `read_allow_limit` violation panics only
/// after the guard is dropped, keeping the state mutex unpoisoned.
pub(super) struct DeferredViolationGuard<'a, T> {
    guard: Option<std::sync::MutexGuard<'a, T>>,
}

impl<T> Deref for DeferredViolationGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        self.guard.as_ref().expect("guard until drop")
    }
}

impl<T> DerefMut for DeferredViolationGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.guard.as_mut().expect("guard until drop")
    }
}

impl<T> Drop for DeferredViolationGuard<'_, T> {
    fn drop(&mut self) {
        drop(self.guard.take());
        DEFERRED_VIOLATION_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
        let pending = DEFERRED_VIOLATION.with(|slot| slot.borrow_mut().take());
        if let Some(violation) = pending
            && ENFORCE
            && !std::thread::panicking()
        {
            panic!("{}", message(&violation));
        }
    }
}

pub(super) fn defer_violation_until_unlock<'a, T>(
    guard: std::sync::MutexGuard<'a, T>,
) -> DeferredViolationGuard<'a, T> {
    DEFERRED_VIOLATION_DEPTH.with(|depth| depth.set(depth.get() + 1));
    DeferredViolationGuard { guard: Some(guard) }
}

/// Record a violation and, inside a deferred lock scope, postpone its panic
/// until the guard is dropped. Returns true when the caller should use the
/// safe default value instead of the shared state.
#[cfg(target_os = "linux")]
pub(super) fn defer_owned_violation(entry: &'static str) -> bool {
    let Some(violation) = violation(entry) else {
        return false;
    };
    record(&violation);
    if DEFERRED_VIOLATION_DEPTH.with(Cell::get) > 0 {
        if ENFORCE {
            DEFERRED_VIOLATION.with(|slot| {
                let mut slot = slot.borrow_mut();
                if slot.is_none() {
                    *slot = Some(violation);
                }
            });
            return true;
        }
        return false;
    }
    if ENFORCE {
        panic!("{}", message(&violation));
    }
    false
}

/// A runtime-true predicate for the cfg(test) checked-lock path that replaces
/// an inline lock expression without changing the non-test fallback source.
pub(super) fn uses_checked_lock_path() -> bool {
    std::hint::black_box(true)
}

/// Run `f` with `hook` called once after this thread's next valid ownership
/// check. Only tests use it, to order the lock recheck without sleeping.
pub(super) fn with_after_assert_owned_hook<R>(
    hook: impl FnOnce() + 'static,
    f: impl FnOnce() -> R,
) -> R {
    struct Restore;

    impl Drop for Restore {
        fn drop(&mut self) {
            AFTER_ASSERT_OWNED.with(|slot| *slot.borrow_mut() = None);
        }
    }

    AFTER_ASSERT_OWNED.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    let restore = Restore;
    let value = f();
    drop(restore);
    value
}

fn run_after_assert_owned_hook() {
    let hook = AFTER_ASSERT_OWNED.with(|slot| slot.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}

/// Run `f` with `hook` called once after this thread's next valid lock
/// recheck, while that lock is still held.
#[cfg(target_os = "linux")]
pub(super) fn with_after_recheck_owned_hook<R>(
    hook: impl FnOnce() + 'static,
    f: impl FnOnce() -> R,
) -> R {
    struct Restore;

    impl Drop for Restore {
        fn drop(&mut self) {
            AFTER_RECHECK_OWNED.with(|slot| *slot.borrow_mut() = None);
        }
    }

    AFTER_RECHECK_OWNED.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    let restore = Restore;
    let value = f();
    drop(restore);
    value
}

fn run_after_recheck_owned_hook() {
    let hook = AFTER_RECHECK_OWNED.with(|slot| slot.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}

/// Run `f` with `hook` called once after this thread's next ownership
/// unregister (the first step of a guard drop).
#[cfg(target_os = "linux")]
pub(super) fn with_after_unregister_owned_hook<R>(
    hook: impl FnOnce() + 'static,
    f: impl FnOnce() -> R,
) -> R {
    struct Restore;

    impl Drop for Restore {
        fn drop(&mut self) {
            AFTER_UNREGISTER_OWNED.with(|slot| *slot.borrow_mut() = None);
        }
    }

    AFTER_UNREGISTER_OWNED.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    let restore = Restore;
    let value = f();
    drop(restore);
    value
}

/// The violation for `entry` on this thread, or `None` when this thread owns
/// the live guard (or is inside a suspension scope).
pub(super) fn violation(entry: &'static str) -> Option<Violation> {
    if SUSPEND_DEPTH.with(Cell::get) > 0 {
        return None;
    }
    let owned_generation = OWNED_GENERATION.with(Cell::get);
    let active_generation = ACTIVE_GENERATION.load(Ordering::SeqCst);
    if owned_generation != 0 && owned_generation == active_generation {
        return None;
    }
    Some(Violation {
        entry,
        owned_generation,
        active_generation,
    })
}

pub(super) fn message(violation: &Violation) -> String {
    format!(
        "{} read the process-wide sandbox state without SandboxTestState::acquire() \
         (thread-owned generation {}, live generation {})",
        violation.entry, violation.owned_generation, violation.active_generation
    )
}

/// Register this thread as the owner of a new generation. Called by
/// [`super::SandboxTestState::acquire`] after its reset, while the shared lock
/// is held.
pub(super) fn register_owned() {
    let generation = NEXT_GENERATION.fetch_add(1, Ordering::SeqCst);
    ACTIVE_GENERATION.store(generation, Ordering::SeqCst);
    OWNED_GENERATION.with(|owned| owned.set(generation));
    *OWNER_THREAD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) =
        std::thread::current().name().map(str::to_string);
}

/// Clear this thread's ownership. Called from [`super::SandboxTestState`]'s
/// drop, which also resets the state, so an unwinding test leaves neither.
pub(super) fn unregister_owned() {
    OWNED_GENERATION.with(|owned| owned.set(0));
    ACTIVE_GENERATION.store(0, Ordering::SeqCst);
    *OWNER_THREAD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    let hook = AFTER_UNREGISTER_OWNED.with(|slot| slot.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}

/// A same-thread second `acquire` would deadlock on the shared lock. Detect it
/// before taking the lock and fail at once; this applies in every stage.
pub(super) fn assert_not_nested() {
    let generation = OWNED_GENERATION.with(Cell::get);
    if generation != 0 {
        let violation = Violation {
            entry: "SandboxTestState::acquire (nested)",
            owned_generation: generation,
            active_generation: ACTIVE_GENERATION.load(Ordering::SeqCst),
        };
        record(&violation);
        panic!("{}", message(&violation));
    }
}

/// Adopt the generation a guarded parent captured before it spawned this
/// thread. The check still compares it with the live generation, so the token
/// stops working the moment the parent's guard drops. The provider worker
/// adopts it through the `#[cfg(test)]` entry on `os_sandbox`.
pub(super) fn adopt_generation(generation: u64) {
    OWNED_GENERATION.with(|owned| owned.set(generation));
}

/// The parent's generation, to hand to [`adopt_generation`] on a worker thread.
pub(super) fn current_generation() -> u64 {
    OWNED_GENERATION.with(Cell::get)
}

/// Run `f` with the detector paused on this thread. Only
/// [`super::tests`] uses it, for the #992 negative control that must observe a
/// foreign policy on purpose; the scope is private to the `os_sandbox` module
/// tree, and a test outside it cannot reach it.
pub(super) fn without_ownership_check<R>(f: impl FnOnce() -> R) -> R {
    struct Restore;

    impl Drop for Restore {
        fn drop(&mut self) {
            SUSPEND_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
        }
    }

    SUSPEND_DEPTH.with(|depth| depth.set(depth.get() + 1));
    let restore = Restore;
    let value = f();
    drop(restore);
    value
}

fn record(violation: &Violation) {
    let Ok(path) = std::env::var(REPORT_ENV) else {
        return;
    };
    if path.is_empty() {
        return;
    }
    let owner = OWNER_THREAD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
        .unwrap_or_else(|| "<none>".to_string());
    let thread = std::thread::current();
    let thread = thread.name().unwrap_or("<unnamed>");
    let line = format!(
        "{}\t{}\t{}\t{}\t{}\n",
        violation.entry, thread, owner, violation.owned_generation, violation.active_generation
    );
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = file.write_all(line.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::{
        adopt_generation, assert_owned, current_generation, violation,
        with_after_assert_owned_hook, without_ownership_check,
    };
    use crate::tools::os_sandbox::SandboxTestState;

    #[test]
    fn a_thread_without_the_guard_is_a_violation() {
        let seen = std::thread::spawn(|| violation("probe").is_some())
            .join()
            .expect("probe thread");
        assert!(seen, "a thread with no guard must be reported");
    }

    #[test]
    fn the_default_enforcement_panics_an_unguarded_entry_without_forcing() {
        let panicked =
            std::panic::catch_unwind(|| assert_owned("default_enforcement_probe")).is_err();
        assert!(
            panicked,
            "an unguarded entry must panic without with_forced_enforcement"
        );
    }

    #[test]
    fn a_guarded_thread_is_not_a_violation() {
        let _state = SandboxTestState::acquire();
        assert_eq!(violation("probe"), None);
    }

    #[test]
    fn a_nested_acquire_fails_instead_of_deadlocking() {
        let _first = SandboxTestState::acquire();
        let second = std::panic::catch_unwind(SandboxTestState::acquire);
        assert!(second.is_err(), "a nested acquire must panic at once");
    }

    #[test]
    fn unwinding_guard_clears_the_ownership_and_the_live_generation() {
        let (tx, rx) = std::sync::mpsc::channel();
        let unwound = std::thread::spawn(move || {
            let _state = SandboxTestState::acquire();
            assert_eq!(violation("probe"), None);
            tx.send(current_generation()).unwrap();
            panic!("probe unwind");
        })
        .join();
        assert!(unwound.is_err());
        let generation = rx.recv().expect("the guard's generation");
        assert_ne!(
            super::ACTIVE_GENERATION.load(super::Ordering::SeqCst),
            generation,
            "the live generation must be cleared by the drop"
        );
        assert!(violation("probe").is_some());
    }

    #[test]
    fn a_suspension_scope_hides_a_violation_only_inside_it() {
        let inside = without_ownership_check(|| violation("probe").is_none());
        assert!(inside, "the #992 negative control must run unguarded");
        assert!(
            violation("probe").is_some(),
            "the pause must end with the scope"
        );
    }

    #[test]
    fn a_panicking_scope_drop_restores_the_previous_path_before_it_fails() {
        use crate::tools::os_sandbox::events_scope::{EventsScope, current_path};

        let _state = SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        let outer_path = dir.path().join("outer.jsonl");
        let inner_path = dir.path().join("inner.jsonl");
        let outer_scope = EventsScope::enter(Some(outer_path.clone()));
        let inner_scope = EventsScope::enter(Some(inner_path));

        let dropped = std::thread::spawn(move || {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(inner_scope)))
        })
        .join()
        .expect("the scope's drop thread");
        assert!(
            dropped.is_err(),
            "an unguarded drop must fail under the default enforcement"
        );
        assert_eq!(
            current_path(),
            Some(outer_path),
            "the previous path must be restored before the drop panics"
        );

        drop(outer_scope);
        assert_eq!(current_path(), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_lock_held_read_allow_limit_violation_panics_after_unlock_without_poisoning() {
        use crate::tools::os_sandbox::{
            INSTALLED, SandboxAvailability, SandboxMode, SandboxPolicy, SandboxTestState,
            adopt_test_sandbox_generation, current_test_sandbox_generation, install_for_test,
            status,
        };

        let state = SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        install_for_test(
            SandboxMode::Auto,
            SandboxPolicy::new(dir.path(), &dir.path().join("tmp")),
            SandboxAvailability::Available,
        );
        let generation = current_test_sandbox_generation();
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (go_tx, go_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            adopt_test_sandbox_generation(generation);
            super::with_after_recheck_owned_hook(
                move || {
                    locked_tx.send(()).unwrap();
                    go_rx.recv().unwrap();
                },
                || std::panic::catch_unwind(status),
            )
        });
        locked_rx
            .recv()
            .expect("worker holds INSTALLED after the recheck");
        super::with_after_unregister_owned_hook(
            move || {
                go_tx.send(()).expect("release the worker");
            },
            move || drop(state),
        );
        let caught = worker.join().expect("worker");
        assert!(
            caught.is_err(),
            "the read-allow-limit violation must still panic the test"
        );
        drop(dir);
        let after = SandboxTestState::acquire();
        assert!(
            !INSTALLED.is_poisoned(),
            "the INSTALLED mutex must not be poisoned by the deferred panic"
        );
        crate::tools::os_sandbox::reset_for_test();
        assert!(
            !INSTALLED.is_poisoned(),
            "reset_for_test under the guard must keep INSTALLED unpoisoned"
        );
        drop(after);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_unguarded_read_allow_limit_entry_panics() {
        let set = std::panic::catch_unwind(|| {
            crate::tools::os_sandbox::set_read_allow_limit_for_test(Some(1))
        })
        .is_err();
        let read = std::panic::catch_unwind(crate::tools::os_sandbox::read_allow_limit).is_err();
        assert!(
            set,
            "set_read_allow_limit_for_test must panic without the guard"
        );
        assert!(read, "read_allow_limit must panic without the guard");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_unguarded_force_wrap_failure_hook_panics() {
        let changed = std::panic::catch_unwind(|| {
            crate::tools::os_sandbox::landlock::test_hooks::force_wrap_failure(true)
        })
        .is_err();
        let read = std::panic::catch_unwind(
            crate::tools::os_sandbox::landlock::test_hooks::wrap_should_fail,
        )
        .is_err();
        assert!(changed, "force_wrap_failure must panic without the guard");
        assert!(read, "wrap_should_fail must panic without the guard");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_guarded_hook_call_works_and_reset_clears_both() {
        let state = SandboxTestState::acquire();
        crate::tools::os_sandbox::set_read_allow_limit_for_test(Some(7));
        crate::tools::os_sandbox::landlock::test_hooks::force_wrap_failure(true);
        assert_eq!(crate::tools::os_sandbox::read_allow_limit(), 7);
        assert!(crate::tools::os_sandbox::landlock::test_hooks::wrap_should_fail());
        drop(state);

        let _next = SandboxTestState::acquire();
        assert_eq!(
            crate::tools::os_sandbox::read_allow_limit(),
            crate::tools::os_sandbox::landlock::MAX_READ_ALLOW_RULES
        );
        assert!(!crate::tools::os_sandbox::landlock::test_hooks::wrap_should_fail());
    }

    #[test]
    fn an_unguarded_downgrade_for_test_panics_before_taking_the_installed_lock() {
        let installed = crate::tools::os_sandbox::INSTALLED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let panicked = std::panic::catch_unwind(|| {
                crate::tools::os_sandbox::events_scope::downgrade_for_test(
                    "unguarded downgrade probe",
                )
            })
            .is_err();
            tx.send(panicked).unwrap();
        });
        let observed = rx.recv_timeout(std::time::Duration::from_secs(2));
        drop(installed);
        worker.join().expect("worker");
        assert!(
            observed.expect("the guardless call must panic before waiting for INSTALLED"),
            "an unguarded downgrade must panic"
        );
    }

    #[test]
    fn an_adopted_worker_generation_panics_after_the_parent_guard_drops() {
        let state = SandboxTestState::acquire();
        let generation = crate::tools::os_sandbox::current_test_sandbox_generation();
        let (live_tx, live_rx) = std::sync::mpsc::channel();
        let (go_tx, go_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            crate::tools::os_sandbox::adopt_test_sandbox_generation(generation);
            let live = std::panic::catch_unwind(|| assert_owned("live_adopted_worker_probe"));
            live_tx.send(live.is_ok()).unwrap();
            go_rx.recv().unwrap();
            std::panic::catch_unwind(|| assert_owned("expired_adopted_worker_probe"))
        });
        assert!(
            live_rx.recv().expect("worker checked the live generation"),
            "the adopted generation must be valid while the parent guard lives"
        );
        drop(state);
        go_tx.send(()).expect("release the worker");
        let caught = worker.join().expect("worker");
        assert!(
            caught.is_err(),
            "an adopted generation must expire when the parent guard drops"
        );
    }

    #[test]
    fn a_zero_generation_token_does_not_make_an_unguarded_entry_pass() {
        let (token_tx, token_rx) = std::sync::mpsc::channel();
        let panicked = std::thread::spawn(move || {
            let token = crate::tools::os_sandbox::current_test_sandbox_generation();
            token_tx.send(token.0).unwrap();
            crate::tools::os_sandbox::adopt_test_sandbox_generation(token);
            std::panic::catch_unwind(|| assert_owned("zero_adopted_worker_probe")).is_err()
        })
        .join()
        .expect("worker");
        assert_eq!(token_rx.recv().expect("token"), 0);
        assert!(
            panicked,
            "a zero token must not make an unguarded entry pass"
        );
    }

    #[test]
    fn adopting_does_not_overwrite_a_generation_the_thread_already_owns() {
        let first = {
            let state = SandboxTestState::acquire();
            let token = crate::tools::os_sandbox::current_test_sandbox_generation();
            drop(state);
            token
        };
        let _state = SandboxTestState::acquire();
        crate::tools::os_sandbox::adopt_test_sandbox_generation(first);
        assert_eq!(
            violation("probe"),
            None,
            "an older token must not overwrite the owned generation"
        );
        let zero = std::thread::spawn(crate::tools::os_sandbox::current_test_sandbox_generation)
            .join()
            .expect("unguarded thread");
        crate::tools::os_sandbox::adopt_test_sandbox_generation(zero);
        assert_eq!(
            violation("probe"),
            None,
            "a zero token must not overwrite the owned generation"
        );
    }

    #[test]
    fn a_worker_that_takes_the_lock_after_the_parent_guard_drops_panics_without_poisoning() {
        let state = SandboxTestState::acquire();
        let generation = crate::tools::os_sandbox::current_test_sandbox_generation();
        let (checked_tx, checked_rx) = std::sync::mpsc::channel();
        let (go_tx, go_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            crate::tools::os_sandbox::adopt_test_sandbox_generation(generation);
            with_after_assert_owned_hook(
                move || {
                    checked_tx.send(()).unwrap();
                    go_rx.recv().unwrap();
                },
                || std::panic::catch_unwind(crate::tools::os_sandbox::status),
            )
        });
        checked_rx
            .recv()
            .expect("worker passed the check before the lock");
        drop(state);
        let next = SandboxTestState::acquire();
        go_tx.send(()).expect("release the worker");
        let outcome = worker.join().expect("worker");
        assert!(
            outcome.is_err(),
            "a worker that took the lock after the parent guard dropped must panic"
        );
        drop(next);
        let _after = SandboxTestState::acquire();
    }

    #[test]
    fn an_adopted_generation_is_valid_only_while_the_parent_guard_lives() {
        let _state = SandboxTestState::acquire();
        let generation = current_generation();
        assert_ne!(generation, 0);
        assert_eq!(
            std::thread::spawn(move || {
                adopt_generation(generation);
                violation("probe")
            })
            .join()
            .expect("worker"),
            None,
            "the worker must be valid while the parent guard is alive"
        );
        drop(_state);
        let after = std::thread::spawn(move || {
            adopt_generation(generation);
            violation("probe").is_some()
        })
        .join()
        .expect("worker");
        assert!(after, "a generation must expire with the parent guard");
    }
}
