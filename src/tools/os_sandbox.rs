//! OS write, read, and (for `--offline`) network sandbox for model Bash,
//! verifier, and dependency-setup commands (Issues #655, #657, and #658).
//!
//! This is the common leaf module of the #502 confinement track. It wraps the
//! `sh -c` launch point of the model Bash tool (including the `bash:verify`
//! interval, which reuses the same function), of verifier commands, and of the
//! dependency-setup launches, so an indirect write the lexical guard cannot see
//! still fails, and since #657 an indirect read of a home secret location (or,
//! on macOS, a workspace credential) fails as well, when the OS backend is
//! available. Since #658 an `--offline` run also blocks outbound network, so an
//! arbitrary program the lexical guard cannot name cannot reach the network.
//!
//! Design (issues #655 and #657, decisions from #502):
//! - The backend writes a fixed profile; locations travel only through `-D`
//!   parameters, never embedded in the profile string.
//! - Availability is probed once at run start and stored process-wide, together
//!   with the mode, so a Bash spawned on another thread still sees it.
//! - `auto` continues with lexical checks only when the backend is unavailable
//!   and records the reason; `required` fails the command honestly with
//!   [`UNAVAILABLE_KIND`]; `off` keeps the previous behavior.
//! - The lexical guard is not weakened or replaced: it still runs first and can
//!   refuse a command before the sandbox is consulted.
//! - macOS uses Seatbelt (stage 1a); Linux uses Landlock (stage 1b). On any
//!   other platform the backend is reported as unavailable rather than silently
//!   pretending isolation.
//! - The read layer is a deny list shared by both backends
//!   ([`secret_locations`]); it is applied together with the write layer, and
//!   `bash_sandbox_status` reports it through the existing `reason` field (a
//!   `reason` that names the read isolation, or `None` for a fully confined
//!   sandbox).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use clap::ValueEnum;

/// The dependency-cache write allowance shared by both backends (Issue #772).
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub mod cache_policy;
/// The run-scoped destination of the downgrade event (Issue #773).
pub mod events_scope;
#[cfg(target_os = "linux")]
pub mod landlock;
#[cfg(target_os = "macos")]
pub mod seatbelt;
pub mod secret_locations;

/// The macOS backend name used in `bash_sandbox_status`.
pub const BACKEND_SEATBELT: &str = "seatbelt";
/// The Linux backend name used in `bash_sandbox_status`.
pub const BACKEND_LANDLOCK: &str = "landlock";
/// The backend name on platforms without an OS sandbox backend in this stage.
pub const BACKEND_NONE: &str = "none";

/// The honest failure kind emitted when `required` cannot apply the sandbox.
pub const UNAVAILABLE_KIND: &str = "bash_sandbox_unavailable";

/// The reason recorded when the sandbox is explicitly disabled.
const DISABLED_REASON: &str = "disabled by --sandbox off";
/// The reason recorded once a run has finished and its sandbox is torn down.
const RUN_FINISHED_REASON: &str = "run finished; the OS sandbox is no longer applied";
/// The refusal reason for a `required` run whose backend is available but whose
/// policy is gone (for example after [`cleanup`]).
const MISSING_POLICY_REASON: &str = "the OS sandbox has no policy to apply";
/// The reason recorded on platforms with no OS backend in 1a/1b/2.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
const NO_PLATFORM_BACKEND: &str = "no OS sandbox backend is available on this platform (macOS Seatbelt and Linux Landlock are supported)";

/// `--sandbox auto|required|off`. `auto` is the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SandboxMode {
    /// Use the backend when available, otherwise continue with lexical checks.
    Auto,
    /// Refuse Bash and verifier commands when the backend is unavailable.
    Required,
    /// Do not use the OS sandbox; keep the previous behavior.
    Off,
}

impl SandboxMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Required => "required",
            Self::Off => "off",
        }
    }

    /// Whether this mode asks the backend to be applied.
    const fn uses_backend(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// Whether the backend could be started. The reason is a human string and never
/// contains a path or a secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxAvailability {
    Available,
    Unavailable(String),
}

/// The resolved write-allow list, the run temp directory, the home whose secret
/// locations are denied for reading (Issue #657), and the network layer of
/// Issue #658.
#[derive(Debug, Clone)]
pub struct SandboxPolicy {
    pub workspace_root: PathBuf,
    pub run_tmp_dir: PathBuf,
    pub caches: CachePaths,
    /// The home whose secret locations the read backend denies. Resolved from
    /// `HOME`; tests pass an explicit tempdir so they never touch the real home.
    pub home: PathBuf,
    /// Whether the run was started with `--offline` (Issue #658). When true the
    /// backend also blocks outbound network — macOS confines it to loopback and
    /// unix sockets, Linux (ABI4) to the dev-server ports — so an arbitrary
    /// program the lexical guard cannot name still cannot reach the network.
    /// When false the network is unchanged, exactly as before this stage.
    pub offline: bool,
    /// The TCP ports an `--offline` run still allows a `connect` to (Linux ABI4,
    /// Issue #658), so a dev server started outside the sandbox stays reachable
    /// while every other destination is refused. macOS allows all of loopback
    /// and ignores this list. Empty by default; `install` does not populate it.
    pub dev_server_ports: Vec<u16>,
    /// Whether the run is in container workspace scope: the secret folders of
    /// the container runtime are denied for reading too. Off by default.
    pub container_scope: bool,
}

impl SandboxPolicy {
    /// Build a policy whose cache locations and read-deny home are resolved from
    /// `HOME`. The network layer is off, so the network is unchanged.
    pub fn new(workspace_root: &Path, run_tmp_dir: &Path) -> Self {
        Self::with_home(workspace_root, run_tmp_dir, home_dir())
    }

    /// Build a policy with an explicit home, so a test can point the read deny
    /// list at a tempdir without racing on the process `HOME`.
    pub fn with_home(workspace_root: &Path, run_tmp_dir: &Path, home: PathBuf) -> Self {
        Self {
            workspace_root: workspace_root.to_path_buf(),
            run_tmp_dir: run_tmp_dir.to_path_buf(),
            caches: resolve_cache_paths(&home),
            home,
            offline: false,
            dev_server_ports: Vec::new(),
            container_scope: false,
        }
    }

    /// Set whether the run is in container workspace scope.
    pub fn with_container_scope(mut self, container_scope: bool) -> Self {
        self.container_scope = container_scope;
        self
    }

    /// Set whether the run is `--offline`, so the backend blocks outbound
    /// network. Off by default.
    pub fn with_offline(mut self, offline: bool) -> Self {
        self.offline = offline;
        self
    }

    /// Set the TCP ports an `--offline` run leaves connectable (Linux ABI4).
    pub fn with_dev_server_ports(mut self, ports: impl IntoIterator<Item = u16>) -> Self {
        self.dev_server_ports = ports.into_iter().collect();
        self
    }
}

/// The process home, or an empty path when `HOME` is unset. An empty home makes
/// the read deny list empty ([`secret_locations::home_secret_locations`]).
fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
}

/// Known dependency caches allowed for writing (decision 2). pnpm and yarn
/// stores are deliberately excluded in this stage.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CachePaths {
    pub cargo_registry: Option<PathBuf>,
    pub cargo_git: Option<PathBuf>,
    pub cargo_package_cache: Option<PathBuf>,
    pub npm: Option<PathBuf>,
    pub pip: Option<PathBuf>,
    pub playwright: Option<PathBuf>,
}

/// The outcome of a run-start install, also the payload of `bash_sandbox_status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxStatus {
    pub mode: SandboxMode,
    pub backend: &'static str,
    pub applied: bool,
    /// Whether the read isolation of Issue #657 is in force for the whole
    /// workspace. It is applied together with the write backend, but is `false`
    /// when no home secret location is known or, on Linux, when a writable
    /// location is a home secret or an ancestor of one (its subtree then stays
    /// readable), so the record never claims isolation the read layer cannot
    /// provide. `bash_sandbox_status` reports it through the existing
    /// [`SandboxStatus::reason`] field rather than a new event field.
    pub read_isolation: bool,
    pub reason: Option<String>,
}

impl SandboxStatus {
    fn from_parts(
        mode: SandboxMode,
        availability: &SandboxAvailability,
        note: Option<String>,
        read_isolation_effective: bool,
    ) -> Self {
        let applied = backend_applied(mode, availability);
        let reason = if mode.uses_backend() {
            match availability {
                SandboxAvailability::Unavailable(reason) => Some(reason.clone()),
                // When the backend is applied, an empty reason means fully confined;
                // a backend note names the best-effort operations it cannot close.
                SandboxAvailability::Available => note,
            }
        } else {
            None
        };
        Self {
            mode,
            backend: backend_name(),
            applied,
            read_isolation: applied && read_isolation_effective,
            reason,
        }
    }
}

/// Whether a mode and an availability hold commands in the backend. The one rule both
/// [`SandboxStatus::applied`] and [`applied_policy`] read.
fn backend_applied(mode: SandboxMode, availability: &SandboxAvailability) -> bool {
    mode.uses_backend() && matches!(availability, SandboxAvailability::Available)
}

/// A refusal returned when `required` cannot apply the OS sandbox.
#[derive(Debug, Clone)]
pub struct SandboxRefusal {
    pub reason: String,
}

impl SandboxRefusal {
    /// The honest `bash_sandbox_unavailable` summary returned to the caller.
    pub fn summary(&self) -> String {
        format!("{UNAVAILABLE_KIND}: {}", self.reason)
    }
}

struct Installed {
    policy: Option<SandboxPolicy>,
    mode: SandboxMode,
    availability: SandboxAvailability,
    /// The directory that owns the run temp dir (`<state>/sandbox`), stored
    /// independently of `policy.run_tmp_dir` so the recursive cleanup can
    /// re-check the real path against a reference a mutation of the run temp
    /// dir cannot move (Issue #673).
    run_tmp_root: Option<PathBuf>,
}

static INSTALLED: Mutex<Option<Installed>> = Mutex::new(None);

fn backend_name() -> &'static str {
    if cfg!(target_os = "macos") {
        BACKEND_SEATBELT
    } else if cfg!(target_os = "linux") {
        BACKEND_LANDLOCK
    } else {
        BACKEND_NONE
    }
}

/// The read-isolation clause recorded in `bash_sandbox_status`'s reason while
/// the read layer of Issue #657 is effective.
const READ_ISOLATION_APPLIED: &str = "read isolation applied";
/// The clause recorded when no home secret location is known to deny.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const READ_ISOLATION_NO_HOME: &str =
    "read isolation is not effective: no home secret location is known";

/// Whether the read layer is effective for a policy, and the clause that reports
/// it in the `bash_sandbox_status` reason.
struct ReadIsolation {
    effective: bool,
    clause: String,
}

/// Classify the read isolation for a policy. It is ineffective when the home is
/// unknown (an empty deny list) or, on Linux, when a write-allowed location is a
/// home secret or an ancestor of one: the expansion cannot deny a location that
/// the write allow list already grants read on, so those secrets stay readable.
/// On macOS the read deny is applied after `(allow default)`, so a write-allowed
/// location does not re-open a secret.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn read_isolation(policy: Option<&SandboxPolicy>) -> ReadIsolation {
    #[cfg(target_os = "linux")]
    {
        read_isolation_with_limit(policy, read_allow_limit())
    }
    #[cfg(not(target_os = "linux"))]
    {
        read_isolation_checked(policy)
    }
}

/// A test override of the read-allow expansion limit (0 means the default
/// [`landlock::MAX_READ_ALLOW_RULES`]), so an integration test can drive the
/// overflow without a home of thousands of siblings (Issue #668).
#[cfg(target_os = "linux")]
static READ_ALLOW_LIMIT_OVERRIDE: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// The read-allow expansion limit in force.
#[cfg(target_os = "linux")]
pub(crate) fn read_allow_limit() -> usize {
    #[cfg(test)]
    if test_guard::defer_owned_violation("os_sandbox::read_allow_limit") {
        return landlock::MAX_READ_ALLOW_RULES;
    }
    match READ_ALLOW_LIMIT_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) {
        0 => landlock::MAX_READ_ALLOW_RULES,
        limit => limit,
    }
}

/// Override the read-allow expansion limit (`None` restores the default).
/// Tests only; [`reset_for_test`] clears it.
#[cfg(target_os = "linux")]
pub fn set_read_allow_limit_for_test(limit: Option<usize>) {
    #[cfg(test)]
    test_guard::assert_owned("os_sandbox::set_read_allow_limit_for_test");
    READ_ALLOW_LIMIT_OVERRIDE.store(limit.unwrap_or(0), std::sync::atomic::Ordering::Relaxed);
}

/// [`read_isolation`] with an explicit expansion limit, so a test can drive the
/// overflow without a real home of thousands of siblings (Issue #668).
#[cfg(target_os = "linux")]
fn read_isolation_with_limit(policy: Option<&SandboxPolicy>, limit: usize) -> ReadIsolation {
    let checked = read_isolation_checked(policy);
    let Some(policy) = policy else {
        return checked;
    };
    if !checked.effective {
        return checked;
    }
    match landlock::read_allow_plan(policy, limit) {
        landlock::ReadAllowPlan::Full(_) => checked,
        landlock::ReadAllowPlan::HomeClosed(_) => ReadIsolation {
            effective: false,
            clause: format!(
                "read isolation is not effective: the read allow list would exceed {limit} rules, so the whole home is unreadable (tools installed under the home will not run)"
            ),
        },
        landlock::ReadAllowPlan::HomeClosedOverLimit(_) => ReadIsolation {
            effective: false,
            clause: format!(
                "read isolation is not effective: the read allow list exceeds {limit} rules even with the home closed; the home is unreadable (tools installed under the home will not run)"
            ),
        },
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn read_isolation_checked(policy: Option<&SandboxPolicy>) -> ReadIsolation {
    let Some(policy) = policy else {
        return ReadIsolation {
            effective: false,
            clause: "read isolation is not effective: no sandbox policy".to_string(),
        };
    };
    let denied = secret_locations::home_secret_locations(&policy.home);
    if denied.is_empty() {
        return ReadIsolation {
            effective: false,
            clause: READ_ISOLATION_NO_HOME.to_string(),
        };
    }
    #[cfg(target_os = "linux")]
    {
        let gaps = landlock::read_isolation_gaps(&landlock::allowed_paths(policy), &denied);
        if !gaps.is_empty() {
            return ReadIsolation {
                effective: false,
                clause: format!(
                    "read isolation is not effective for {} home secret location(s) overlapped by a writable location",
                    gaps.len()
                ),
            };
        }
    }
    ReadIsolation {
        effective: true,
        clause: READ_ISOLATION_APPLIED.to_string(),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn read_isolation(_policy: Option<&SandboxPolicy>) -> ReadIsolation {
    ReadIsolation {
        effective: false,
        clause: "read isolation is not effective: no backend on this platform".to_string(),
    }
}

/// The note recorded in the `bash_sandbox_status` reason while the sandbox is
/// applied. On Linux it names the write operations an older ABI cannot close,
/// the network-isolation clause of Issue #658 when `--offline` cannot be
/// enforced (no ABI4), and the read-isolation clause (effective or not, in the
/// same words as macOS since Issue #668). Both platforms then name a known
/// dependency cache that was refused, with the reason (Issue #772).
/// macOS enforces the network layer inside Seatbelt, so it has no network
/// clause.
fn backend_note(
    read: &ReadIsolation,
    offline: bool,
    policy: Option<&SandboxPolicy>,
) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let mut parts = Vec::new();
        if let Some(note) = landlock::limitation_note() {
            parts.push(note);
        }
        if let Some(note) = landlock::network_limitation_note(offline) {
            parts.push(note);
        }
        // The same "applied" sentence macOS records (Issue #668), so both
        // platforms report an effective read layer in the same words.
        parts.push(read.clause.clone());
        parts.extend(cache_note(policy));
        Some(parts.join("; "))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = offline;
        let mut parts = vec![read.clause.clone()];
        parts.extend(cache_note(policy));
        Some(parts.join("; "))
    }
}

/// Probe the backend once. On macOS this starts `sandbox-exec` with a do-nothing
/// profile; a nested sandbox fails with rc=71, which is reported as unavailable.
/// On Linux this queries the Landlock ABI and confirms a child can enforce it.
pub fn probe() -> SandboxAvailability {
    #[cfg(target_os = "macos")]
    {
        seatbelt::probe()
    }
    #[cfg(target_os = "linux")]
    {
        landlock::probe()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        SandboxAvailability::Unavailable(NO_PLATFORM_BACKEND.to_string())
    }
}

/// Install the process-wide sandbox state for a run and create its temp
/// directory, without the `--offline` network layer. Returns the status recorded
/// in `bash_sandbox_status`.
///
/// In a unit-test build this is a no-op: many lib tests run in one process and
/// must not observe each other's process-wide state. Integration tests compile
/// the library without `cfg(test)` and exercise the real install, and the
/// `install_for_test` seam drives the explicit states.
pub fn install(mode: SandboxMode, workspace_root: &Path, state_dir: &Path) -> SandboxStatus {
    install_with(mode, workspace_root, state_dir, false, Vec::new())
}

/// [`install`] with the run's `--offline` network layer of Issue #658.
///
/// `offline` is the run's `--offline` flag, so the backend also blocks outbound
/// network. `dev_server_ports` is the set of TCP ports an `--offline` run still
/// allows a `connect` to (Linux ABI4), so the run's dev server stays reachable;
/// macOS confines the network to loopback and ignores the list. Both defaults
/// keep the network unchanged.
pub fn install_with(
    mode: SandboxMode,
    workspace_root: &Path,
    state_dir: &Path,
    offline: bool,
    dev_server_ports: Vec<u16>,
) -> SandboxStatus {
    #[cfg(not(test))]
    {
        install_impl(mode, workspace_root, state_dir, offline, dev_server_ports)
    }
    #[cfg(test)]
    {
        let _ = (workspace_root, state_dir, offline, dev_server_ports);
        SandboxStatus {
            mode,
            backend: backend_name(),
            applied: false,
            read_isolation: false,
            reason: None,
        }
    }
}

/// The TCP port(s) an `--offline` run leaves connectable (Issue #658).
///
/// Landlock (ABI4) is port-scoped and cannot tell addresses apart, so the run's
/// dev-server port must be re-allowed for a sandboxed command to reach it. The
/// port is derived the same way preflight derives it — the port named in the
/// goal, otherwise the profile default — so the allow list matches the port the
/// run actually uses. macOS confines the network to loopback and ignores the
/// list; an empty list leaves the network fully denied.
pub fn dev_server_ports(profile: &str, goal: Option<&str>) -> Vec<u16> {
    let goal_port = goal.and_then(crate::planner::signals::requested_port_from_text);
    let default_port =
        crate::planner::profile::resolve_profile_runtime(profile).default_requested_port();
    match (goal_port, default_port) {
        (Some(port), _) => vec![port],
        (None, Some(default)) => vec![default],
        (None, None) => Vec::new(),
    }
}

#[cfg(not(test))]
fn install_impl(
    mode: SandboxMode,
    workspace_root: &Path,
    state_dir: &Path,
    offline: bool,
    dev_server_ports: Vec<u16>,
) -> SandboxStatus {
    let run_tmp_root = state_dir.join("sandbox");
    let run_tmp_dir = run_tmp_root.join(format!("run-{}", uuid::Uuid::now_v7()));
    if let Err(err) = std::fs::create_dir_all(&run_tmp_dir) {
        let availability =
            SandboxAvailability::Unavailable(format!("run temp directory is unavailable: {err}"));
        return store(mode, None, availability, None);
    }
    let policy = run_policy(workspace_root, &run_tmp_dir, offline, dev_server_ports);
    store(
        mode,
        Some(policy),
        availability_of(mode),
        Some(run_tmp_root),
    )
}

/// The policy a run's install builds over its temporary directory.
fn run_policy(
    workspace_root: &Path,
    run_tmp_dir: &Path,
    offline: bool,
    dev_server_ports: Vec<u16>,
) -> SandboxPolicy {
    SandboxPolicy::new(workspace_root, run_tmp_dir)
        .with_offline(offline)
        .with_dev_server_ports(dev_server_ports)
        .with_container_scope(container_scope_active())
}

/// What an install of `mode` stores as the backend's availability: the probe, or off.
fn availability_of(mode: SandboxMode) -> SandboxAvailability {
    if mode.uses_backend() {
        probe()
    } else {
        SandboxAvailability::Unavailable(DISABLED_REASON.to_string())
    }
}

/// What an install would hold, judged by the same policy, probe, and rule, with nothing made
/// and nothing stored: no `<state_dir>/sandbox/run-*` directory exists for it, and the
/// process-wide state is not read or changed (Issue #1013).
#[derive(Debug, Clone)]
pub(crate) struct SandboxDiagnosis {
    pub(crate) status: SandboxStatus,
    /// The policy commands would be held to, only when the backend would apply it, as
    /// [`applied_policy`] answers for an installed one.
    applied: Option<SandboxPolicy>,
}

impl SandboxDiagnosis {
    pub(crate) fn applied_policy(&self) -> Option<&SandboxPolicy> {
        self.applied.as_ref()
    }
}

/// [`install_with`] without its effects: the run temporary it names is not created, so an
/// install that would fail to create it is not seen here.
pub(crate) fn diagnose(
    mode: SandboxMode,
    workspace_root: &Path,
    state_dir: &Path,
    offline: bool,
    dev_server_ports: Vec<u16>,
) -> SandboxDiagnosis {
    let run_tmp_dir = state_dir
        .join("sandbox")
        .join(format!("run-{}", uuid::Uuid::now_v7()));
    let policy = run_policy(workspace_root, &run_tmp_dir, offline, dev_server_ports);
    diagnosis_of(mode, policy, availability_of(mode))
}

fn diagnosis_of(
    mode: SandboxMode,
    policy: SandboxPolicy,
    availability: SandboxAvailability,
) -> SandboxDiagnosis {
    let status = status_of(mode, Some(&policy), &availability);
    let applied = backend_applied(mode, &availability).then_some(policy);
    SandboxDiagnosis { status, applied }
}

/// A diagnosis over an explicit availability, for a test that cannot rely on the host's backend.
#[cfg(test)]
pub(crate) fn diagnosis_for_test(
    mode: SandboxMode,
    policy: SandboxPolicy,
    availability: SandboxAvailability,
) -> SandboxDiagnosis {
    diagnosis_of(mode, policy, availability)
}

/// Install an explicit policy and availability. Used by tests to simulate an
/// unavailable backend (for example a nested sandbox rc=71).
pub fn install_for_test(
    mode: SandboxMode,
    policy: SandboxPolicy,
    availability: SandboxAvailability,
) -> SandboxStatus {
    #[cfg(test)]
    test_guard::assert_owned("os_sandbox::install_for_test");
    let run_tmp_root = policy.run_tmp_dir.parent().map(Path::to_path_buf);
    store(mode, Some(policy), availability, run_tmp_root)
}

/// The reason recorded when a workflow child node runs in a workspace other than
/// the one the run started in, so the fixed profile would confine it to the wrong
/// workspace.
#[cfg(not(test))]
const DIFFERENT_WORKSPACE_REASON: &str =
    "workflow node runs in a workspace other than the run workspace; the OS sandbox is not applied";

/// Reconcile the installed sandbox with the workspace a workflow child node runs
/// in.
///
/// The profile and the write-allow list are fixed at run start to the run's
/// workspace, so applying them to a node running in another workspace would
/// confine it to the wrong place. When the node's workspace differs, record the
/// sandbox as not applied instead: `auto` continues with lexical checks only and
/// `required` fails the node's Bash and verifier commands, so the record never
/// claims isolation that was not in force. When the workspace matches, nothing
/// changes. Returns the status now in effect, or `None` when no sandbox was
/// installed.
///
/// In a unit-test build this is a no-op, matching [`install`].
pub fn reconcile_workspace(workspace_root: &Path) -> Option<SandboxStatus> {
    #[cfg(not(test))]
    {
        reconcile_workspace_impl(workspace_root)
    }
    #[cfg(test)]
    {
        let _ = workspace_root;
        None
    }
}

#[cfg(not(test))]
fn reconcile_workspace_impl(workspace_root: &Path) -> Option<SandboxStatus> {
    let mut installed = INSTALLED.lock().expect("sandbox state");
    let (mode, availability, policy, run_tmp_root, mismatched) = {
        let state = installed.as_ref()?;
        let mismatched = state
            .policy
            .as_ref()
            .is_some_and(|policy| policy.workspace_root != workspace_root);
        (
            state.mode,
            state.availability.clone(),
            state.policy.clone(),
            state.run_tmp_root.clone(),
            mismatched,
        )
    };
    let read = read_isolation(policy.as_ref());
    let offline = policy.as_ref().is_some_and(|policy| policy.offline);
    if !mismatched || !mode.uses_backend() {
        return Some(SandboxStatus::from_parts(
            mode,
            &availability,
            backend_note(&read, offline, policy.as_ref()),
            read.effective,
        ));
    }
    if !matches!(availability, SandboxAvailability::Available) {
        // The backend is already unavailable; keep the reason the run started
        // with instead of overwriting it.
        return Some(SandboxStatus::from_parts(
            mode,
            &availability,
            backend_note(&read, offline, policy.as_ref()),
            read.effective,
        ));
    }
    let availability = SandboxAvailability::Unavailable(DIFFERENT_WORKSPACE_REASON.to_string());
    let status = SandboxStatus::from_parts(mode, &availability, None, false);
    *installed = Some(Installed {
        policy,
        mode,
        availability,
        run_tmp_root,
    });
    Some(status)
}

fn store(
    mode: SandboxMode,
    policy: Option<SandboxPolicy>,
    availability: SandboxAvailability,
    run_tmp_root: Option<PathBuf>,
) -> SandboxStatus {
    let status = status_of(mode, policy.as_ref(), &availability);
    let mut installed = INSTALLED.lock().expect("sandbox state");
    #[cfg(test)]
    {
        installed = test_guard::recheck_owned_after_lock("os_sandbox::install_for_test", installed);
    }
    *installed = Some(Installed {
        policy,
        mode,
        availability,
        run_tmp_root,
    });
    status
}

fn container_scope_active() -> bool {
    crate::tools::workspace_scope::is_container()
}

/// The status an install records for a mode, a policy, and an availability.
fn status_of(
    mode: SandboxMode,
    policy: Option<&SandboxPolicy>,
    availability: &SandboxAvailability,
) -> SandboxStatus {
    let read = read_isolation(policy);
    let offline = policy.is_some_and(|policy| policy.offline);
    let container_note = container_scope_active()
        && mode.uses_backend()
        && matches!(availability, SandboxAvailability::Available);
    let mut note = backend_note(&read, offline, policy);
    if container_note {
        #[cfg(target_os = "linux")]
        let limitation = landlock::container_limitation_note();
        #[cfg(not(target_os = "linux"))]
        let limitation = None;
        let scope = "container workspace scope: write confinement is disabled for readable model-Bash commands; every other command keeps it";
        let parts = [limitation, note, Some(scope.to_string())];
        note = Some(parts.into_iter().flatten().collect::<Vec<_>>().join("; "));
    }
    SandboxStatus::from_parts(mode, availability, note, read.effective)
}

/// The events file a downgrade is reported to. The run's path is chosen by the
/// binary at run start, so it hands it over with [`events_scope::EventsScope`];
/// without it a downgrade is not written to a file; it is still shown as one TUI line.
static EVENTS_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Tell the sandbox where the run's events file is, so a later downgrade can
/// re-emit `bash_sandbox_status` there (Issue #668). Pass `None` to clear it.
pub fn set_events_path(path: Option<PathBuf>) {
    #[cfg(test)]
    test_guard::assert_owned("os_sandbox::set_events_path");
    #[cfg(test)]
    if test_guard::uses_checked_lock_path() {
        let slot = EVENTS_PATH.lock().expect("sandbox events path");
        let mut slot = test_guard::recheck_owned_after_lock("os_sandbox::set_events_path", slot);
        *slot = path.clone();
        return;
    }
    set_events_path_unchecked(path);
}

fn set_events_path_unchecked(path: Option<PathBuf>) {
    *EVENTS_PATH.lock().expect("sandbox events path") = path;
}

/// The `bash_sandbox_status` event for a status. The same name and fields the
/// run-start event carries; no field is added.
pub fn status_event(status: &SandboxStatus) -> serde_json::Value {
    serde_json::json!({
        "event": "bash_sandbox_status",
        "mode": status.mode.as_str(),
        "backend": status.backend,
        "applied": status.applied,
        "reason": status.reason.clone().unwrap_or_default(),
    })
}

/// Record that the installed backend is no longer applied, for example when a
/// per-command ruleset could not be built even though the run-start probe said
/// the backend was available. Mirrors [`reconcile_workspace`]: the availability
/// becomes [`SandboxAvailability::Unavailable`] with the reason, so
/// [`is_applied`] turns false and later `required` commands refuse. The
/// downgrade is announced once by re-emitting `bash_sandbox_status` (Issue #668)
/// so an `auto` run that fell back to lexical checks does not keep a run-start
/// event that still says applied. The event name and fields are unchanged.
#[cfg(any(target_os = "linux", test))]
fn mark_backend_unavailable(reason: String) {
    #[cfg(test)]
    test_guard::assert_owned("os_sandbox::mark_backend_unavailable");
    let mut installed = INSTALLED.lock().expect("sandbox state");
    #[cfg(test)]
    {
        installed =
            test_guard::recheck_owned_after_lock("os_sandbox::mark_backend_unavailable", installed);
    }
    let Some(state) = installed.as_mut() else {
        return;
    };
    if !matches!(state.availability, SandboxAvailability::Available) {
        return;
    }
    state.availability = SandboxAvailability::Unavailable(reason);
    drop(installed);
    if let Some(status) = status() {
        // Without a path the event goes through `emit` and is shown as one TUI line
        // (Issue #803) but is not recorded on disk.
        let path = events_scope::current_path();
        events_scope::announce(path.as_deref(), status_event(&status));
    }
}

/// Clear the process-wide state. Tests only.
pub fn reset_for_test() {
    let mut installed = INSTALLED.lock().expect("sandbox state");
    *installed = None;
    drop(installed);
    // The reset is part of acquiring or dropping the guard: it must not ask the
    // detector, which registers ownership only after this reset.
    set_events_path_unchecked(None);
    #[cfg(all(target_os = "linux", test))]
    if test_guard::uses_checked_lock_path() {
        READ_ALLOW_LIMIT_OVERRIDE.store(0, std::sync::atomic::Ordering::Relaxed);
        landlock::test_hooks::FORCE_WRAP_FAILURE.store(false, std::sync::atomic::Ordering::SeqCst);
        return;
    }
    #[cfg(target_os = "linux")]
    set_read_allow_limit_for_test(None);
}

/// The one lock every lib test that installs or resets the process-wide
/// sandbox state takes, whichever module it lives in.
#[cfg(test)]
static SANDBOX_STATE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Serializes tests over the process-wide sandbox state (installed policy,
/// events path, read-allow limit override) and clears that state on both ends.
///
/// Lock order, fixed for every caller: a test that also mutates the process
/// environment takes its module's env lock FIRST and this guard SECOND, so the
/// guards drop in the reverse order (this one first). Tests that never touch
/// the environment take only this guard. No path takes them the other way
/// round, so the two locks cannot deadlock. [`Drop`] runs [`reset_for_test`]
/// while `_lock` is still held, so the reset is protected too, on success,
/// failure and unwinding alike.
#[cfg(test)]
pub(crate) struct SandboxTestState {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl SandboxTestState {
    pub(crate) fn acquire() -> Self {
        // A second acquire on this thread would deadlock on the shared lock.
        test_guard::assert_not_nested();
        let lock = SANDBOX_STATE_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // A previous test that unwound before its reset must not leak state.
        reset_for_test();
        test_guard::register_owned();
        Self { _lock: lock }
    }
}

#[cfg(test)]
impl SandboxTestState {
    /// Take the guard unless this thread already owns the live one, so a helper
    /// that may run inside a guarded test never nests (Issue #1047 stage 2).
    pub(crate) fn acquire_unless_owned() -> Option<Self> {
        test_guard::violation("SandboxTestState::acquire_unless_owned")
            .is_some()
            .then(Self::acquire)
    }
}

/// The sandbox guard (unless this thread owns it) and then `lock`, in that
/// fixed order: a test that takes both always takes the sandbox state first, so
/// two tests can never wait on each other's lock.
#[cfg(test)]
pub(crate) fn sandbox_then_lock(
    lock: &'static std::sync::Mutex<()>,
) -> (Option<SandboxTestState>, std::sync::MutexGuard<'static, ()>) {
    let sandbox = SandboxTestState::acquire_unless_owned();
    let lock = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    (sandbox, lock)
}

/// The guard and a fresh temp dir in one binding: `let (_sandbox, dir) = ...`.
/// The temp dir drops first, then the guard resets the shared state.
#[cfg(test)]
pub(crate) fn sandbox_guard_and_tempdir() -> (SandboxTestState, tempfile::TempDir) {
    (SandboxTestState::acquire(), tempfile::tempdir().unwrap())
}

#[cfg(test)]
impl Drop for SandboxTestState {
    fn drop(&mut self) {
        // Clear ownership first: the clear must happen even if a poisoned
        // state lock makes the reset panic while this drop unwinds.
        test_guard::unregister_owned();
        reset_for_test();
    }
}

/// A test guard generation token; its private field is only made by the guard.
#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) struct TestSandboxGeneration(u64);

/// The live generation this test thread's guard owns, for a worker thread.
#[cfg(test)]
pub(crate) fn current_test_sandbox_generation() -> TestSandboxGeneration {
    TestSandboxGeneration(test_guard::current_generation())
}

/// Adopt the test guard's generation on a worker thread; it expires with the guard.
#[cfg(test)]
pub(crate) fn adopt_test_sandbox_generation(generation: TestSandboxGeneration) {
    let generation = generation.0;
    if generation == 0 || test_guard::current_generation() != 0 {
        return;
    }
    test_guard::adopt_generation(generation);
}

/// Remove the installed run temp directory and end the run's sandbox. After this
/// the sandbox is no longer reported as applied and `required` refuses instead of
/// passing a command through, so a child spawned while shutting down never runs
/// without the isolation the run promised. Best effort and idempotent, so it is
/// safe on every exit path (success, failure, interruption, or an unwinding
/// panic). The event stream and the workspace are untouched.
pub fn cleanup() {
    #[cfg(test)]
    test_guard::assert_owned("os_sandbox::cleanup");
    let mut installed = INSTALLED.lock().expect("sandbox state");
    #[cfg(test)]
    {
        installed = test_guard::recheck_owned_after_lock("os_sandbox::cleanup", installed);
    }
    let Some(state) = installed.as_mut() else {
        return;
    };
    if matches!(state.availability, SandboxAvailability::Available) {
        // The backend was applied; mark the run over so the applied verdict is
        // no longer reported and `required` refuses instead of passing through.
        state.availability = SandboxAvailability::Unavailable(RUN_FINISHED_REASON.to_string());
    }
    let run_tmp_dir = state.policy.take().map(|policy| policy.run_tmp_dir);
    let run_tmp_root = state.run_tmp_root.take();
    drop(installed);
    if let Some(run_tmp_dir) = run_tmp_dir {
        // Issue #673: only remove the run temp dir when it is a strict
        // descendant of the `<state>/sandbox` root stored at install time, so a
        // mutation that moves `run_tmp_dir` cannot recursively delete an
        // unrelated directory. The checked real path is the value that is
        // removed.
        if let Some(root) = run_tmp_root.as_deref()
            && let Some(checked) =
                crate::tools::dir_fd::strict_descendant_real_path(root, &run_tmp_dir)
        {
            let _ = std::fs::remove_dir_all(checked);
        }
    }
}

/// Removes the run temp directory when dropped, so a run leaves no temp
/// directory behind regardless of how it ends.
pub struct SandboxCleanupGuard;

impl Drop for SandboxCleanupGuard {
    fn drop(&mut self) {
        cleanup();
    }
}

/// A guard that runs [`cleanup`] on drop.
pub fn cleanup_guard() -> SandboxCleanupGuard {
    SandboxCleanupGuard
}

/// The status recorded at run start, if any.
pub fn status() -> Option<SandboxStatus> {
    #[cfg(test)]
    test_guard::assert_owned("os_sandbox::status");
    let installed = INSTALLED.lock().expect("sandbox state");
    #[cfg(test)]
    let installed = test_guard::defer_violation_until_unlock(test_guard::recheck_owned_after_lock(
        "os_sandbox::status",
        installed,
    ));
    installed.as_ref().map(|installed| {
        status_of(
            installed.mode,
            installed.policy.as_ref(),
            &installed.availability,
        )
    })
}

/// Whether the backend is currently applied for this run.
pub fn is_applied() -> bool {
    status().is_some_and(|status| status.applied)
}

/// The workspace the installed policy holds commands in, if one is installed.
pub(crate) fn installed_workspace_root() -> Option<PathBuf> {
    #[cfg(test)]
    test_guard::assert_owned("os_sandbox::installed_workspace_root");
    let installed = INSTALLED.lock().expect("sandbox state");
    #[cfg(test)]
    let installed =
        test_guard::recheck_owned_after_lock("os_sandbox::installed_workspace_root", installed);
    installed
        .as_ref()?
        .policy
        .as_ref()
        .map(|policy| policy.workspace_root.clone())
}

/// A copy of the policy commands of this run are held to, while the backend applies it. Read only:
/// the installed state is not changed.
pub(crate) fn applied_policy() -> Option<SandboxPolicy> {
    #[cfg(test)]
    test_guard::assert_owned("os_sandbox::applied_policy");
    let installed = INSTALLED.lock().expect("sandbox state");
    #[cfg(test)]
    let installed = test_guard::recheck_owned_after_lock("os_sandbox::applied_policy", installed);
    let state = installed.as_ref()?;
    if !backend_applied(state.mode, &state.availability) {
        return None;
    }
    state.policy.clone()
}

/// The one-time startup warning for `auto` when the backend is unavailable.
pub fn startup_warning() -> Option<String> {
    let status = status()?;
    if status.mode == SandboxMode::Auto && !status.applied {
        let reason = status.reason.as_deref().unwrap_or("unknown reason");
        if container_scope_active() {
            Some(format!(
                "warning: OS sandbox is unavailable ({reason}); in container workspace scope no OS read or network confinement is applied and record/credential protection is lexical only"
            ))
        } else {
            Some(format!(
                "warning: OS sandbox is unavailable ({reason}); Bash and verifier commands continue with lexical path checks only"
            ))
        }
    } else {
        None
    }
}

/// The run temp directory the installed policy allows, for the container
/// scope's exact run-temp record exception.
pub(crate) fn installed_run_tmp_dir() -> Option<PathBuf> {
    let installed = INSTALLED.lock().expect("sandbox state");
    #[cfg(test)]
    let installed =
        test_guard::recheck_owned_after_lock("os_sandbox::installed_run_tmp_dir", installed);
    installed
        .as_ref()
        .and_then(|installed| installed.policy.as_ref())
        .map(|policy| policy.run_tmp_dir.clone())
}

/// Wrap only the model Bash launch in the container policy: write confinement
/// dropped, read/network protections and macOS record write denial kept.
pub fn wrap_command_container(command: Command) -> Result<Command, SandboxRefusal> {
    #[cfg(test)]
    test_guard::assert_owned("os_sandbox::wrap_command_container");
    let (mode, availability) = {
        let installed = INSTALLED.lock().expect("sandbox state");
        #[cfg(test)]
        let installed =
            test_guard::recheck_owned_after_lock("os_sandbox::wrap_command_container", installed);
        match installed.as_ref() {
            Some(installed) => (installed.mode, installed.availability.clone()),
            None => return Ok(command),
        }
    };
    if !mode.uses_backend() {
        return Ok(command);
    }
    match availability {
        SandboxAvailability::Unavailable(reason) => {
            if mode == SandboxMode::Required {
                Err(SandboxRefusal { reason })
            } else {
                Ok(command)
            }
        }
        SandboxAvailability::Available => {
            let policy = {
                let installed = INSTALLED.lock().expect("sandbox state");
                #[cfg(test)]
                let installed = test_guard::recheck_owned_after_lock(
                    "os_sandbox::wrap_command_container",
                    installed,
                );
                installed
                    .as_ref()
                    .and_then(|installed| installed.policy.clone())
            };
            match policy {
                Some(policy) => apply_backend_container(command, &policy, mode),
                None => {
                    if mode == SandboxMode::Required {
                        Err(SandboxRefusal {
                            reason: MISSING_POLICY_REASON.to_string(),
                        })
                    } else {
                        Ok(command)
                    }
                }
            }
        }
    }
}

/// Wrap a model Bash launch by the container answer made for its command: only
/// a relaxed command leaves the workspace write confinement.
pub(crate) fn wrap_command_for(
    command: Command,
    answer: &crate::tools::workspace_scope::bash_decision::BashAnswer,
) -> Result<Command, SandboxRefusal> {
    if answer.is_relaxed() {
        wrap_command_container(command)
    } else {
        wrap_command(command)
    }
}

/// Apply the installed sandbox to a prepared command.
///
/// `Ok(command)` is the (possibly wrapped) command to spawn. When `required` is
/// installed but the backend is unavailable, returns `Err` so the caller fails
/// the command instead of claiming isolation.
pub fn wrap_command(command: Command) -> Result<Command, SandboxRefusal> {
    #[cfg(test)]
    test_guard::assert_owned("os_sandbox::wrap_command");
    let (mode, availability) = {
        let installed = INSTALLED.lock().expect("sandbox state");
        #[cfg(test)]
        let installed = test_guard::recheck_owned_after_lock("os_sandbox::wrap_command", installed);
        match installed.as_ref() {
            Some(installed) => (installed.mode, installed.availability.clone()),
            None => return Ok(command),
        }
    };
    if !mode.uses_backend() {
        return Ok(command);
    }
    match availability {
        SandboxAvailability::Unavailable(reason) => {
            if mode == SandboxMode::Required {
                Err(SandboxRefusal { reason })
            } else {
                Ok(command)
            }
        }
        SandboxAvailability::Available => {
            let policy = {
                let installed = INSTALLED.lock().expect("sandbox state");
                #[cfg(test)]
                let installed =
                    test_guard::recheck_owned_after_lock("os_sandbox::wrap_command", installed);
                installed
                    .as_ref()
                    .and_then(|installed| installed.policy.clone())
            };
            match policy {
                Some(policy) => apply_backend(command, &policy, mode),
                None => {
                    // The state says the backend is available but no policy is
                    // installed (for example once the run's sandbox is torn
                    // down). `required` must refuse rather than pass a command
                    // through unconfined.
                    if mode == SandboxMode::Required {
                        Err(SandboxRefusal {
                            reason: MISSING_POLICY_REASON.to_string(),
                        })
                    } else {
                        Ok(command)
                    }
                }
            }
        }
    }
}

/// Wrap a runtime dependency-setup launch in the OS sandbox (Issue #658).
///
/// The Python `sh -c` (venv and `pip install -e .`, including `setup.py`) and
/// the `npm install` run through here, so an install-time script cannot write
/// outside the workspace and an `--offline` run cannot reach the network. `Err`
/// is the `required` refusal when the backend is unavailable; `auto` and `off`
/// return the command unchanged (unwrapped when the backend is unavailable), so
/// `auto` keeps running the setup outside the sandbox and the run status records
/// it as not applied.
///
/// In a unit-test build this is a no-op: many lib tests run in one process and
/// must not observe each other's process-wide sandbox state. Integration tests
/// compile the library without `cfg(test)` and exercise the real wrap.
pub fn wrap_dependency_setup(command: Command) -> Result<Command, SandboxRefusal> {
    #[cfg(not(test))]
    {
        wrap_command(command)
    }
    #[cfg(test)]
    {
        Ok(command)
    }
}

fn apply_backend_container(
    command: Command,
    policy: &SandboxPolicy,
    mode: SandboxMode,
) -> Result<Command, SandboxRefusal> {
    #[cfg(target_os = "linux")]
    {
        let mut command = command;
        match landlock::wrap_container(&mut command, policy) {
            Ok(()) => Ok(command),
            Err(reason) => {
                mark_backend_unavailable(reason.clone());
                if mode == SandboxMode::Required {
                    Err(SandboxRefusal { reason })
                } else {
                    Ok(command)
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = mode;
        let protected = crate::tools::workspace_scope::protected_record_roots();
        Ok(seatbelt::wrap_container(command, policy, &protected))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (policy, mode);
        Ok(command)
    }
}

fn apply_backend(
    command: Command,
    policy: &SandboxPolicy,
    mode: SandboxMode,
) -> Result<Command, SandboxRefusal> {
    #[cfg(target_os = "linux")]
    {
        let mut command = command;
        match landlock::wrap(&mut command, policy) {
            Ok(()) => Ok(command),
            // The ruleset could not be built even though the backend probed as
            // available. Record the run as no longer applied, so `is_applied()`
            // turns false and later commands do not claim isolation; `required`
            // refuses, `auto` continues with lexical checks only.
            Err(reason) => {
                mark_backend_unavailable(reason.clone());
                if mode == SandboxMode::Required {
                    Err(SandboxRefusal { reason })
                } else {
                    Ok(command)
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = mode;
        Ok(seatbelt::wrap(command, policy))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (policy, mode);
        Ok(command)
    }
}

/// The reason clause naming the known caches that exist but were refused, with
/// the reason for each, or `None` when there are none (Issue #772).
fn cache_note(policy: Option<&SandboxPolicy>) -> Option<String> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let home = &policy?.home;
        cache_policy::refusal_note(&cache_policy::resolve(home, cache_policy::current_os()))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = policy;
        None
    }
}

/// The writable caches for this platform, as resolved by [`cache_policy`]. The
/// backends receive the resolved path of each.
fn resolve_cache_paths(home: &Path) -> CachePaths {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use cache_policy::{CacheSlot, CacheVerdict};
        let mut caches = CachePaths::default();
        for (slot, verdict) in cache_policy::resolve(home, cache_policy::current_os()) {
            let CacheVerdict::Allowed(path) = verdict else {
                continue;
            };
            let field = match slot {
                CacheSlot::CargoRegistry => &mut caches.cargo_registry,
                CacheSlot::CargoGit => &mut caches.cargo_git,
                CacheSlot::CargoPackageCache => &mut caches.cargo_package_cache,
                CacheSlot::Npm => &mut caches.npm,
                CacheSlot::Pip => &mut caches.pip,
                CacheSlot::Playwright => &mut caches.playwright,
            };
            *field = Some(path);
        }
        caches
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = home;
        CachePaths::default()
    }
}

#[cfg(test)]
mod test_guard;
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Issue #658: the `--offline` dev-server allow list is the port the run
    /// will use — the goal's port, else the profile default — so a sandboxed
    /// command can reach the dev server on Linux (ABI4) while every other
    /// connect is denied. macOS ignores the list.
    #[test]
    fn dev_server_ports_follow_the_goal_then_the_profile_default() {
        assert_eq!(
            dev_server_ports("generic", Some("serve the app on port 4000")),
            vec![4000]
        );
        assert_eq!(
            dev_server_ports("generic", Some("serve the app")),
            Vec::<u16>::new()
        );
        assert_eq!(
            dev_server_ports("nextjs", Some("build a landing page")),
            vec![crate::planner::profiles::nextjs::DEFAULT_REQUESTED_PORT]
        );
    }

    fn policy() -> SandboxPolicy {
        SandboxPolicy {
            workspace_root: PathBuf::from("/tmp/os-sandbox-test-work"),
            run_tmp_dir: PathBuf::from("/tmp/os-sandbox-test-tmp"),
            caches: CachePaths::default(),
            home: PathBuf::from("/tmp/os-sandbox-test-home"),
            offline: false,
            dev_server_ports: Vec::new(),
            container_scope: false,
        }
    }

    /// A run policy denies the runtime secret folders, and the status says which
    /// commands leave the write confinement, only in container scope.
    #[test]
    fn container_scope_reaches_the_policy_and_the_status_text() {
        let _state = SandboxTestState::acquire();
        let text = "container workspace scope: write confinement is disabled for readable model-Bash commands; every other command keeps it";
        for container in [false, true] {
            let root = Path::new("/tmp/os-sandbox-test-work");
            let _scope = crate::tools::workspace_scope::install_for_test(
                container,
                root,
                Path::new("/tmp/os-sandbox-test-home"),
                Path::new("/tmp/os-sandbox-test-home/state"),
                None,
                Path::new("/tmp/os-sandbox-test-spill"),
            );
            let policy = run_policy(root, Path::new("/tmp/os-sandbox-test-tmp"), false, vec![]);
            assert_eq!(policy.container_scope, container);
            let status = status_of(
                SandboxMode::Auto,
                Some(&policy),
                &SandboxAvailability::Available,
            );
            let reason = status.reason.unwrap_or_default();
            assert_eq!(reason.contains(text), container, "{reason}");
            // The event at run start holds the text of the public function.
            install_for_test(SandboxMode::Auto, policy, SandboxAvailability::Available);
            let public = super::status().expect("installed").reason;
            assert_eq!(public.unwrap_or_default(), reason);
        }
    }

    /// The commands that the container scope does not read keep the full
    /// wrapper; a relaxed command leaves only the write confinement.
    #[cfg(target_os = "macos")]
    #[test]
    fn only_a_relaxed_container_command_leaves_the_write_confinement() {
        use crate::tools::workspace_scope::{self, bash_decision::decide_in_scope};
        let _state = SandboxTestState::acquire();
        install_for_test(SandboxMode::Auto, policy(), SandboxAvailability::Available);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let _scope = workspace_scope::install_for_test(
            true,
            root,
            Path::new("/tmp/os-sandbox-test-home"),
            Path::new("/tmp/os-sandbox-test-home/state"),
            None,
            Path::new("/tmp/os-sandbox-test-spill"),
        );
        let args = |command: Command| -> Vec<String> {
            command
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect()
        };
        let wrapped = |command: &str| {
            let decision = decide_in_scope(command, root, &[], true);
            args(wrap_command_for(Command::new("sh"), &decision.answer).unwrap())
        };
        let confined = "(deny file-write*)\n(allow file-write* (subpath (param \"WS\")))";
        let full = args(wrap_command(Command::new("sh")).unwrap());
        let listing = format!("cd {} && grep -rn x .", root.display());
        for command in NOT_READABLE_COMMANDS.into_iter().chain([listing.as_str()]) {
            let actual = wrapped(command);
            assert!(actual[1].contains(confined), "{command}");
            assert_eq!(actual, full, "{command}");
        }
        assert!(!wrapped("make install")[1].contains(confined));
    }

    /// A relaxed command cannot write the records of the run, and its profile
    /// denies the runtime secret folders, also where they do not exist.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_relaxed_container_command_cannot_write_records_or_read_run_secrets() {
        use crate::tools::workspace_scope;
        let _state = SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let [root, home, state, tmp, open] =
            ["ws", "home", "state", "tmp", "open"].map(|name| base.join(name));
        for path in [&root.join(".commandagent"), &home, &state, &tmp, &open] {
            std::fs::create_dir_all(path).unwrap();
        }
        let _scope = workspace_scope::install_for_test(
            true,
            &root,
            &home,
            &state,
            None,
            Path::new("/tmp/os-sandbox-test-spill"),
        );
        let policy = SandboxPolicy::with_home(&root, &tmp, home).with_container_scope(true);
        let applied = matches!(probe(), SandboxAvailability::Available);
        install_for_test(SandboxMode::Auto, policy, SandboxAvailability::Available);
        let write = |target: &Path| {
            let mut command = Command::new("sh");
            command.args(["-c", "echo x > \"$1\"", "sh"]).arg(target);
            wrap_command_container(command).unwrap()
        };
        let args: Vec<String> = write(&open)
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let rule = args
            .iter()
            .find_map(|arg| arg.strip_suffix("=/run/secrets"))
            .expect("the folder has a parameter");
        let rule = format!("(deny file-read* (subpath (param \"{rule}\")))");
        assert!(args[1].contains(&rule), "{}", args[1]);

        eprintln!("OS sandbox applied: {applied}");
        if applied {
            let records = [state.join("record"), root.join(".commandagent/record")];
            for record in &records {
                assert!(!write(record).output().unwrap().status.success());
                assert!(!record.exists(), "{}", record.display());
            }
            assert!(write(&open.join("a")).output().unwrap().status.success());
        }
    }

    #[cfg(target_os = "macos")]
    const NOT_READABLE_COMMANDS: [&str; 11] = [
        "sh -c 'cat /etc/hosts'",
        "bash script.sh",
        "eval 'ls'",
        "export FOO=bar",
        "FOO=bar ls",
        "cat \"$D/file\"",
        "ln -s a b",
        "echo $((1+2))",
        "ls -R",
        "find .",
        "du -a .",
    ];

    /// `SandboxPolicy::new` must take the home from the process `HOME` (through
    /// `home_dir`); otherwise the read-deny list is built from an empty home and
    /// every secret stays readable. Reads only the `HOME` value: it does not read
    /// or list the home directory, and it does not mutate the environment.
    #[test]
    fn policy_new_resolves_home_from_the_environment() {
        let Some(home) = std::env::var_os("HOME") else {
            eprintln!("SKIP: HOME is not set");
            return;
        };
        let policy = SandboxPolicy::new(
            Path::new("/commandagent-home-test-ws"),
            Path::new("/commandagent-home-test-tmp"),
        );
        assert_eq!(policy.home, PathBuf::from(home));
    }

    #[test]
    fn required_and_unavailable_is_refused_with_the_honest_kind() {
        let _state = SandboxTestState::acquire();
        install_for_test(
            SandboxMode::Required,
            policy(),
            SandboxAvailability::Unavailable("nested sandbox rc=71".to_string()),
        );

        let error = wrap_command(Command::new("sh")).expect_err("required must refuse");
        assert_eq!(
            error.summary(),
            format!("{UNAVAILABLE_KIND}: nested sandbox rc=71")
        );
    }

    #[test]
    fn auto_and_unavailable_continues_and_warns_once() {
        let _state = SandboxTestState::acquire();
        install_for_test(
            SandboxMode::Auto,
            policy(),
            SandboxAvailability::Unavailable("nested sandbox rc=71".to_string()),
        );

        assert!(wrap_command(Command::new("sh")).is_ok());
        let warning = startup_warning().expect("auto warns");
        assert!(warning.contains("nested sandbox rc=71"), "{warning}");
        let status = status().unwrap();
        assert!(!status.applied);
        assert_eq!(status.reason.as_deref(), Some("nested sandbox rc=71"));
    }

    #[test]
    fn off_never_wraps_and_never_warns() {
        let _state = SandboxTestState::acquire();
        install_for_test(
            SandboxMode::Off,
            policy(),
            SandboxAvailability::Unavailable(DISABLED_REASON.to_string()),
        );

        assert!(wrap_command(Command::new("sh")).is_ok());
        assert!(startup_warning().is_none());
        let status = status().unwrap();
        assert!(!status.applied);
        assert_eq!(status.reason, None);
    }

    /// A run's sandbox is torn down by taking its policy, which can leave the
    /// backend available with no policy. `required` must refuse instead of
    /// passing the command through unconfined.
    #[test]
    fn required_refuses_when_available_without_a_policy() {
        let _state = SandboxTestState::acquire();
        *INSTALLED.lock().expect("sandbox state") = Some(Installed {
            policy: None,
            mode: SandboxMode::Required,
            availability: SandboxAvailability::Available,
            run_tmp_root: None,
        });

        let error = wrap_command(Command::new("sh")).expect_err("required must refuse");
        assert_eq!(
            error.summary(),
            format!("{UNAVAILABLE_KIND}: {MISSING_POLICY_REASON}")
        );
    }

    /// `auto` keeps its previous behavior for the same state.
    #[test]
    fn wrap_auto_continues_when_available_without_a_policy() {
        let _state = SandboxTestState::acquire();
        *INSTALLED.lock().expect("sandbox state") = Some(Installed {
            policy: None,
            mode: SandboxMode::Auto,
            availability: SandboxAvailability::Available,
            run_tmp_root: None,
        });

        assert!(wrap_command(Command::new("sh")).is_ok());
    }

    /// Stage 1b: a substituted Landlock decision that is unavailable (for example
    /// ABI 0) makes `auto` continue with `applied=false` and `required` refuse
    /// with the honest kind. The reason comes from the real pure decision.
    #[cfg(target_os = "linux")]
    #[test]
    fn unavailable_landlock_decision_continues_auto_and_refuses_required() {
        let _state = SandboxTestState::acquire();
        let SandboxAvailability::Unavailable(reason) =
            landlock::decide_availability("5.4.0-generic", Ok(0), Ok(()))
        else {
            panic!("ABI 0 must be unavailable");
        };
        assert!(
            reason.contains("5.4.0-generic") && reason.contains("ABI"),
            "{reason}"
        );

        install_for_test(
            SandboxMode::Auto,
            policy(),
            SandboxAvailability::Unavailable(reason.clone()),
        );
        let status = status().unwrap();
        assert!(!status.applied, "{status:?}");
        assert_eq!(status.reason.as_deref(), Some(reason.as_str()));
        assert!(wrap_command(Command::new("sh")).is_ok(), "auto continues");

        install_for_test(
            SandboxMode::Required,
            policy(),
            SandboxAvailability::Unavailable(reason.clone()),
        );
        let error = wrap_command(Command::new("sh")).expect_err("required must refuse");
        assert_eq!(error.summary(), format!("{UNAVAILABLE_KIND}: {reason}"));
    }

    /// Stage 1b: when the probe was available but `landlock::wrap` fails at run
    /// time, `auto` continues with lexical checks only and the installed sandbox
    /// stops claiming to be applied; `required` refuses.
    #[cfg(target_os = "linux")]
    #[test]
    fn auto_downgrades_when_the_backend_wrap_fails() {
        let _state = SandboxTestState::acquire();
        let _hook = WrapFailureHookGuard;
        landlock::test_hooks::force_wrap_failure(true);

        install_for_test(SandboxMode::Auto, policy(), SandboxAvailability::Available);
        assert!(is_applied());

        assert!(
            wrap_command(Command::new("sh")).is_ok(),
            "auto must continue after a failed wrap"
        );
        assert!(!is_applied(), "a failed wrap must clear the applied claim");
        let status = status().unwrap();
        assert!(!status.applied, "{status:?}");
        assert!(
            status
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("could not be built")),
            "{status:?}"
        );

        install_for_test(
            SandboxMode::Required,
            policy(),
            SandboxAvailability::Available,
        );
        let error = wrap_command(Command::new("sh")).expect_err("required must refuse");
        assert!(
            error.summary().contains(UNAVAILABLE_KIND),
            "{}",
            error.summary()
        );
    }

    /// Issue #668: a downgrade re-emits `bash_sandbox_status` with the same name
    /// and fields, once, so the events file no longer ends on a stale "applied".
    #[test]
    fn a_downgrade_re_emits_the_status_event_once() {
        let _state = SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        install_for_test(SandboxMode::Auto, policy(), SandboxAvailability::Available);
        set_events_path(Some(events.clone()));

        mark_backend_unavailable("ruleset could not be built".to_string());
        mark_backend_unavailable("a second failure".to_string());

        let text = std::fs::read_to_string(&events).expect("the downgrade is emitted");
        let lines: Vec<serde_json::Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 1, "{text}");
        let event = &lines[0];
        assert_eq!(event["event"], "bash_sandbox_status");
        assert_eq!(event["mode"], "auto");
        assert_eq!(event["backend"], backend_name());
        assert_eq!(event["applied"], false);
        assert_eq!(event["reason"], "ruleset could not be built");
        let mut keys: Vec<&str> = event
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "applied",
                "backend",
                "event",
                "mode",
                "reason",
                "schema_version"
            ]
        );
    }

    /// Issue #668: a known cache that is a symlink to a location outside the home
    /// is not granted write and is named in the reason; a link that stays inside
    /// the home is kept.
    #[test]
    fn a_cache_symlinked_outside_the_home_is_not_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let home = base.join("home");
        let outside = base.join("outside");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, home.join(".npm")).unwrap();
        std::fs::create_dir_all(home.join("real-cargo-git")).unwrap();
        std::fs::create_dir_all(home.join(".cargo")).unwrap();
        std::os::unix::fs::symlink(home.join("real-cargo-git"), home.join(".cargo/git")).unwrap();

        let caches = resolve_cache_paths(&home);
        assert_eq!(caches.npm, None, "{caches:?}");
        assert_eq!(
            caches.cargo_git,
            Some(home.join("real-cargo-git")),
            "{caches:?}"
        );

        let policy = SandboxPolicy::with_home(&home, &base.join("run"), home.clone());
        let note = cache_note(Some(&policy)).expect("the refused cache is recorded");
        assert!(note.starts_with("1 dependency cache"), "{note}");
        assert!(cache_note(None).is_none());
    }

    /// Issue #668: only the caches this platform allows are counted as refused.
    #[test]
    fn cache_note_ignores_locations_the_platform_never_allows() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let home = base.join("home");
        let outside = base.join("outside");
        std::fs::create_dir_all(home.join(".cache")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, home.join(".cache/pip")).unwrap();
        let policy = SandboxPolicy::with_home(&base.join("ws"), &base.join("run"), home);

        let note = cache_note(Some(&policy));
        if cfg!(target_os = "linux") {
            assert!(note.is_some_and(|note| note.starts_with("1 ")));
        } else {
            assert_eq!(note, None);
        }
    }

    /// Issue #668: past the expansion limit the read layer is recorded as not
    /// effective instead of applied.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_expansion_over_the_limit_is_not_recorded_as_applied() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        // The workspace and run directory sit beside the home, so no writable
        // location overlaps a home secret.
        let home = base.join("home");
        let workspace = base.join("ws");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        let policy = SandboxPolicy::with_home(&workspace, &base.join("run"), home);

        let within = read_isolation_with_limit(Some(&policy), usize::MAX);
        assert!(within.effective, "{}", within.clause);
        let over = read_isolation_with_limit(Some(&policy), 1);
        assert!(!over.effective, "{}", over.clause);
        assert!(over.clause.contains("not effective"), "{}", over.clause);
        assert!(!over.clause.contains(READ_ISOLATION_APPLIED));
        assert_ne!(within.clause, over.clause);
    }

    /// Issue #992: the upper bound of every wait in the writer/reader controls.
    /// Reaching it fails the test instead of hanging it; it is never a sleep.
    const ISSUE992_BOUND: std::time::Duration = std::time::Duration::from_secs(60);
    const ISSUE992_WRITER_REASON: &str = "issue992 writer holds a foreign policy";

    /// What the reader reported first while the writer still held the guard.
    enum ReaderStep {
        /// The shared lock was taken, so `SandboxTestState::acquire` blocks.
        WaitingForGuard,
        /// The lock was free while the writer held its guard (a broken lock).
        GuardFree,
        Observed(ReaderObservation),
    }

    /// What a reader running a real Bash command in its own workspace saw.
    struct ReaderObservation {
        installed_root: Option<PathBuf>,
        outcome: crate::tools::bash::BashOutcome,
        output: Option<String>,
        writer_released: bool,
    }

    /// Issue #992: the test thread is a writer that holds the shared guard with
    /// a `required` + unavailable policy for its own workspace, and a reader
    /// thread runs `printf ok > output.txt` through the real Bash path in
    /// another workspace. The order is fixed by channels, not by timing. With
    /// `reader_takes_guard`, the reader takes `SandboxTestState::acquire()` as
    /// the fixed lib tests do; without it, it is a reader as before Issue #992.
    /// Returns the reader's first step (sent while the writer held the guard)
    /// and its observation.
    fn writer_holds_guard_while_reader_runs(
        reader_takes_guard: bool,
    ) -> (&'static str, ReaderObservation) {
        let writer_ws = tempfile::tempdir().unwrap();
        let reader_ws = tempfile::tempdir().unwrap();
        let writer_root = writer_ws.path().to_path_buf();
        let reader_root = reader_ws.path().to_path_buf();
        let released = std::sync::Arc::new(AtomicBool::new(false));

        let writer = SandboxTestState::acquire();
        install_for_test(
            SandboxMode::Required,
            SandboxPolicy::new(&writer_root, &writer_root.join("tmp")),
            SandboxAvailability::Unavailable(ISSUE992_WRITER_REASON.to_string()),
        );

        let (tx, rx) = std::sync::mpsc::channel();
        let reader_released = std::sync::Arc::clone(&released);
        let reader = std::thread::spawn(move || {
            let read = || {
                let _state = reader_takes_guard.then(|| {
                    let step = match SANDBOX_STATE_TEST_LOCK.try_lock() {
                        Err(std::sync::TryLockError::WouldBlock) => ReaderStep::WaitingForGuard,
                        _ => ReaderStep::GuardFree,
                    };
                    tx.send(step).unwrap();
                    SandboxTestState::acquire()
                });
                let installed_root = installed_workspace_root();
                let outcome = crate::tools::bash::run_structured(
                    "printf ok > output.txt",
                    &reader_root,
                    false,
                    ISSUE992_BOUND,
                    || false,
                )
                .unwrap();
                let output = std::fs::read_to_string(reader_root.join("output.txt")).ok();
                let writer_released = reader_released.load(Ordering::SeqCst);
                tx.send(ReaderStep::Observed(ReaderObservation {
                    installed_root,
                    outcome,
                    output,
                    writer_released,
                }))
                .unwrap();
            };
            if reader_takes_guard {
                read();
            } else {
                // Issue #1047: the negative control must observe the writer's
                // policy on purpose; no other call site can pause the detector.
                super::test_guard::without_ownership_check(read);
            }
        });

        let first = rx
            .recv_timeout(ISSUE992_BOUND)
            .expect("the reader neither waited for the guard nor ran");
        // A reader's acquire must not reset the policy the writer still uses.
        assert_eq!(installed_workspace_root(), Some(writer_root.clone()));
        released.store(true, Ordering::SeqCst);
        drop(writer);

        let (first, observation) = match first {
            ReaderStep::WaitingForGuard => match rx.recv_timeout(ISSUE992_BOUND) {
                Ok(ReaderStep::Observed(observation)) => ("waiting_for_guard", observation),
                _ => panic!("the reader did not run after the writer released the guard"),
            },
            ReaderStep::GuardFree => panic!("the shared lock was free while the writer held it"),
            ReaderStep::Observed(observation) => ("observed", observation),
        };
        reader.join().expect("the reader thread");
        drop((writer_ws, reader_ws));
        (first, observation)
    }

    /// Issue #992: a reader that takes the shared guard does not reach wrap or
    /// spawn while a writer holds a foreign policy, then runs unconfined by it.
    #[test]
    fn a_guarded_reader_waits_for_the_writer_and_never_takes_its_policy() {
        let (first, observation) = writer_holds_guard_while_reader_runs(true);

        assert_eq!(first, "waiting_for_guard");
        assert!(observation.writer_released, "the reader ran before release");
        assert_eq!(observation.installed_root, None);
        assert_eq!(
            observation.outcome.kind,
            crate::tools::bash::BashOutcomeKind::Success,
            "{}",
            observation.outcome.summary
        );
        assert_eq!(observation.output.as_deref(), Some("ok"));
    }

    /// Issue #992 negative control: the same reader without the guard runs
    /// while the writer holds it and takes the writer's policy, so the
    /// isolation assertions of the guarded control above would fail.
    #[test]
    fn an_unguarded_reader_takes_the_writer_policy() {
        let (first, observation) = writer_holds_guard_while_reader_runs(false);

        assert_eq!(first, "observed");
        assert!(!observation.writer_released);
        assert!(observation.installed_root.is_some());
        assert_eq!(
            observation.outcome.kind,
            crate::tools::bash::BashOutcomeKind::Blocked
        );
        assert_eq!(
            observation.outcome.summary,
            format!("{UNAVAILABLE_KIND}: {ISSUE992_WRITER_REASON}")
        );
        assert_eq!(observation.output, None, "the shell must not have run");
    }

    /// Issue #992: a test that unwinds while holding the guard leaves no policy,
    /// events path or read-allow override for the next holder; the reset runs
    /// in `Drop` under the shared lock. The state is read under that same lock
    /// without the start reset of `acquire`, so only the `Drop` reset can clear it.
    #[test]
    fn unwinding_with_the_guard_leaves_no_state_for_the_next_test() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let unwound = std::thread::spawn(move || {
            let _state = SandboxTestState::acquire();
            install_for_test(
                SandboxMode::Required,
                SandboxPolicy::new(&root, &root.join("tmp")),
                SandboxAvailability::Available,
            );
            set_events_path(Some(root.join("events.jsonl")));
            #[cfg(target_os = "linux")]
            set_read_allow_limit_for_test(Some(1));
            panic!("issue992 test unwound while holding the guard");
        })
        .join();
        assert!(unwound.is_err());

        let _lock = SANDBOX_STATE_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(INSTALLED.lock().expect("sandbox state").is_none());
        assert_eq!(*EVENTS_PATH.lock().expect("sandbox events path"), None);
        #[cfg(target_os = "linux")]
        assert_eq!(
            READ_ALLOW_LIMIT_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "the drop reset must clear the read-allow override"
        );
    }

    /// Resets the Landlock wrap-failure hook on drop.
    #[cfg(target_os = "linux")]
    struct WrapFailureHookGuard;

    #[cfg(target_os = "linux")]
    impl Drop for WrapFailureHookGuard {
        fn drop(&mut self) {
            landlock::test_hooks::force_wrap_failure(false);
        }
    }
}
