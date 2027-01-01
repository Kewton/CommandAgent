//! Opt-in container workspace scope: path checks outside the workspace for a
//! disposable container run.
//!
//! This leaf holds the run-scoped thread-local state, the record/state snapshot,
//! the start refusals, and the container-only path checks used by the Read,
//! Write, Edit and Bash tools. Existing workspace path functions stay unchanged;
//! their callers dispatch to the functions here only when the CLI opted in.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::bail;
use clap::ValueEnum;
use serde_json::{Map, Value};

use crate::config::Config;
use crate::tui::boundary_shell::locale::GateOneLocale;

pub(crate) mod bash_decision;
mod bash_grammar;
mod bash_targets;
mod bash_xargs;
pub(crate) mod env;
pub(crate) mod paths;
pub(crate) mod patterns;
pub(crate) mod proc;
pub(crate) mod script_call;

use crate::tools::os_sandbox::secret_locations;

/// The only value accepted by `--workspace-scope`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum WorkspaceScopeArg {
    #[value(name = "container")]
    Container,
}

/// A run's record and state locations, snapshotted when the scope is installed.
#[derive(Debug, Clone)]
pub(crate) struct RecordSnapshot {
    pub(crate) workspace_root: PathBuf,
    pub(crate) state_dir: PathBuf,
    pub(crate) state_dir_real: PathBuf,
    pub(crate) home: PathBuf,
    pub(crate) home_secret_locations: Vec<PathBuf>,
    pub(crate) run_secret_locations: Vec<PathBuf>,
    pub(crate) eval_events_path: Option<PathBuf>,
    pub(crate) eval_events_path_real: Option<PathBuf>,
    pub(crate) protected_event_paths: Vec<PathBuf>,
    pub(crate) completion_contract_path: Option<PathBuf>,
    pub(crate) completion_contract_path_real: Option<PathBuf>,
    pub(crate) spill_root: PathBuf,
    pub(crate) spill_root_real: PathBuf,
}

#[derive(Debug, Clone, Default)]
struct State {
    container: bool,
    detected: bool,
    locale: GateOneLocale,
    snapshot: Option<Arc<RecordSnapshot>>,
    run_tmp_dir: Option<PathBuf>,
    run_tmp_dir_real: Option<PathBuf>,
    passed_env: Option<Arc<env::Decision>>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// Restores the previous thread scope on drop.
#[must_use = "the previous scope is restored when the guard is dropped"]
pub struct ScopeGuard {
    previous: State,
}

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        STATE.with(|state| {
            *state.borrow_mut() = self.previous.clone();
        });
    }
}

/// Whether the container workspace scope is installed on this thread.
pub(crate) fn is_container() -> bool {
    STATE.with(|state| state.borrow().container)
}

/// Whether the run looks like it is inside a container.
pub(crate) fn detected_container() -> bool {
    STATE.with(|state| state.borrow().detected)
}

pub(crate) fn locale() -> GateOneLocale {
    STATE.with(|state| state.borrow().locale)
}

pub(crate) fn snapshot() -> Option<Arc<RecordSnapshot>> {
    STATE.with(|state| state.borrow().snapshot.clone())
}

fn passed_env() -> Option<Arc<env::Decision>> {
    STATE.with(|state| state.borrow().passed_env.clone())
}

pub(crate) fn run_tmp_dir() -> Option<PathBuf> {
    STATE.with(|state| state.borrow().run_tmp_dir.clone())
}

pub(crate) fn run_tmp_dir_real() -> Option<PathBuf> {
    STATE.with(|state| state.borrow().run_tmp_dir_real.clone())
}

/// Record the exact per-run sandbox temp directory that stays usable.
pub(crate) fn set_run_tmp_dir(path: PathBuf) {
    let lexical = paths::normalize_absolute(&path);
    let real = paths::resolve_nearest_existing(&lexical);
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.run_tmp_dir = Some(lexical);
        state.run_tmp_dir_real = Some(real);
    });
}

/// Record roots the macOS container Seatbelt write denial must cover.
#[cfg(target_os = "macos")]
pub(crate) fn protected_record_roots() -> Vec<PathBuf> {
    let Some(snapshot) = snapshot() else {
        return Vec::new();
    };
    let mut roots = Vec::new();
    let mut push = |path: PathBuf| {
        if !roots.contains(&path) {
            roots.push(path);
        }
    };
    push(snapshot.workspace_root.join(".commandagent"));
    push(snapshot.workspace_root.join(".anvil"));
    push(snapshot.state_dir.clone());
    push(snapshot.spill_root.clone());
    if let Some(events) = &snapshot.eval_events_path {
        push(events.clone());
    }
    for path in &snapshot.protected_event_paths {
        push(path.clone());
    }
    if let Some(path) = &snapshot.completion_contract_path {
        push(path.clone());
    }
    roots
}

/// Build the immutable record snapshot for a run.
fn build_snapshot(
    workspace_root: &Path,
    state_dir: &Path,
    home: &Path,
    eval_events_path: Option<&Path>,
    eval_events_default: bool,
    completion_contract_path: Option<&Path>,
    spill_root: &Path,
) -> Arc<RecordSnapshot> {
    let workspace_root = paths::normalize_absolute(workspace_root);
    let canonical_root = workspace_root
        .canonicalize()
        .unwrap_or_else(|_| workspace_root.clone());
    let state_dir = paths::normalize_absolute(state_dir);
    let state_dir_real = paths::resolve_nearest_existing(&state_dir);
    let home = paths::normalize_absolute(home);
    let cargo_home = std::env::var_os("CARGO_HOME").map(PathBuf::from);
    let home_secret_locations =
        secret_locations::home_secret_locations_with(&home, cargo_home.as_deref());
    let eval_events_path = eval_events_path.map(paths::normalize_absolute);
    let eval_events_path_real = eval_events_path
        .as_ref()
        .map(|path| paths::resolve_nearest_existing(path));
    let mut protected_event_paths = Vec::new();
    if let Some(events) = &eval_events_path {
        if eval_events_default {
            if let Some(parent) = events.parent() {
                push_path_variants(&mut protected_event_paths, parent);
            }
        } else {
            let parent_outside = events
                .parent()
                .is_some_and(|parent| !paths::is_inside_root(&canonical_root, parent));
            if parent_outside {
                push_path_variants(&mut protected_event_paths, events);
                if let Some(parent) = events.parent() {
                    push_path_variants(&mut protected_event_paths, &parent.join("summary.md"));
                    push_path_variants(&mut protected_event_paths, &parent.join("trace"));
                    let names = crate::minimal_loop::evidence::browser_evidence_names().iter();
                    let interaction =
                        crate::minimal_loop::evidence::browser_interaction_evidence_names();
                    for name in names.chain(interaction).chain(&["browser-screen.json"]) {
                        push_path_variants(&mut protected_event_paths, &parent.join(name));
                    }
                }
            }
        }
    }
    let completion_contract_path = completion_contract_path.map(paths::normalize_absolute);
    let completion_contract_path_real = completion_contract_path
        .as_ref()
        .map(|path| paths::resolve_nearest_existing(path));
    let spill_root = paths::normalize_absolute(spill_root);
    let spill_root_real = paths::resolve_nearest_existing(&spill_root);
    Arc::new(RecordSnapshot {
        workspace_root,
        state_dir,
        state_dir_real,
        home,
        home_secret_locations,
        run_secret_locations: secret_locations::run_secret_locations(),
        eval_events_path,
        eval_events_path_real,
        protected_event_paths,
        completion_contract_path,
        completion_contract_path_real,
        spill_root,
        spill_root_real,
    })
}

fn push_path_variants(out: &mut Vec<PathBuf>, path: &Path) {
    let lexical = paths::normalize_absolute(path);
    let real = paths::resolve_nearest_existing(&lexical);
    if !out.contains(&lexical) {
        out.push(lexical);
    }
    if !out.contains(&real) {
        out.push(real);
    }
}

/// Install the scope for a CLI run. `locale` selects the notice language.
pub(crate) fn install_for_run(
    scope: Option<WorkspaceScopeArg>,
    config: &Config,
    locale: GateOneLocale,
    spill_root: &Path,
) -> ScopeGuard {
    let container = matches!(scope, Some(WorkspaceScopeArg::Container));
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let eval_events_default = !crate::eval_events::is_eval_events_override();
    let snapshot = container.then(|| {
        build_snapshot(
            &config.workspace_root,
            &config.state_dir,
            &home,
            config.eval_events_path.as_deref(),
            eval_events_default,
            config.completion_contract_path.as_deref(),
            spill_root,
        )
    });
    let detected = container && container_detection::detect_current();
    let passed_env = container.then(|| env::decide(config));
    STATE.with(|state| {
        let next = State {
            container,
            detected,
            locale,
            snapshot,
            run_tmp_dir: None,
            run_tmp_dir_real: None,
            passed_env,
        };
        let previous = std::mem::replace(&mut *state.borrow_mut(), next);
        ScopeGuard { previous }
    })
}

/// Install only the container boolean for read-only diagnostics (doctor and
/// operator check); no record snapshot or run-scoped state is needed.
pub(crate) fn install_scope_only(scope: Option<WorkspaceScopeArg>) -> ScopeGuard {
    let container = matches!(scope, Some(WorkspaceScopeArg::Container));
    let detected = container && container_detection::detect_current();
    STATE.with(|state| {
        let next = State {
            container,
            detected,
            locale: GateOneLocale::En,
            snapshot: None,
            run_tmp_dir: None,
            run_tmp_dir_real: None,
            passed_env: None,
        };
        let previous = std::mem::replace(&mut *state.borrow_mut(), next);
        ScopeGuard { previous }
    })
}

/// Install the scope in a test with explicit temporary locations.
#[doc(hidden)]
pub fn install_for_test(
    container: bool,
    workspace_root: &Path,
    home: &Path,
    state_dir: &Path,
    eval_events_path: Option<&Path>,
    spill_root: &Path,
) -> ScopeGuard {
    let snapshot = container.then(|| {
        build_snapshot(
            workspace_root,
            state_dir,
            home,
            eval_events_path,
            false,
            None,
            spill_root,
        )
    });
    let detected = container && container_detection::detect_current();
    STATE.with(|state| {
        let next = State {
            container,
            detected,
            locale: GateOneLocale::En,
            snapshot,
            run_tmp_dir: None,
            run_tmp_dir_real: None,
            passed_env: None,
        };
        let previous = std::mem::replace(&mut *state.borrow_mut(), next);
        ScopeGuard { previous }
    })
}

/// Set the notice locale in a test.
#[doc(hidden)]
pub fn set_locale_for_test(locale: GateOneLocale) {
    STATE.with(|state| state.borrow_mut().locale = locale);
}

/// Set the container hint in a test.
#[doc(hidden)]
pub fn set_detected_for_test(detected: bool) {
    STATE.with(|state| state.borrow_mut().detected = detected);
}

pub(crate) mod container_detection {
    use std::path::Path;

    /// Marker check, pure for tests.
    pub(crate) fn detect_from_markers(
        dockerenv: bool,
        containerenv: bool,
        cgroup: Option<&str>,
    ) -> bool {
        if dockerenv || containerenv {
            return true;
        }
        let Some(cgroup) = cgroup else {
            return false;
        };
        let lower = cgroup.to_ascii_lowercase();
        ["docker", "kubepods", "containerd", "lxc", "podman"]
            .iter()
            .any(|token| lower.contains(token))
    }

    pub(crate) fn detect_current() -> bool {
        let dockerenv = Path::new("/.dockerenv").exists();
        let containerenv = Path::new("/run/.containerenv").exists();
        let cgroup = std::fs::read_to_string("/proc/1/cgroup").ok();
        detect_from_markers(dockerenv, containerenv, cgroup.as_deref())
    }
}

/// Start refusal: `--sandbox required` and `COMMANDAGENT_RUN_BUDGET` cannot be
/// combined with the container scope.
pub(crate) fn refuse_start_combination(
    scope: Option<WorkspaceScopeArg>,
    sandbox: crate::tools::os_sandbox::SandboxMode,
    run_budget_selected: bool,
) -> anyhow::Result<()> {
    if !matches!(scope, Some(WorkspaceScopeArg::Container)) {
        return Ok(());
    }
    if matches!(sandbox, crate::tools::os_sandbox::SandboxMode::Required) {
        bail!("--workspace-scope container cannot be combined with --sandbox required");
    }
    if run_budget_selected {
        bail!("--workspace-scope container cannot be combined with COMMANDAGENT_RUN_BUDGET");
    }
    Ok(())
}

/// Start refusal: the state dir must not equal the workspace or `/`, nor be an
/// ancestor of the workspace.
pub(crate) fn refuse_state_dir_conflict(
    scope: Option<WorkspaceScopeArg>,
    workspace_root: &Path,
    state_dir: &Path,
) -> anyhow::Result<()> {
    if !matches!(scope, Some(WorkspaceScopeArg::Container)) {
        return Ok(());
    }
    let workspace = paths::resolve_for_compare(workspace_root);
    let state = paths::resolve_for_compare(state_dir);
    let root = Path::new("/");
    if state == workspace || state == root || workspace.starts_with(&state) {
        bail!("--workspace-scope container requires a state dir outside the workspace and not /");
    }
    Ok(())
}

/// Optional `run_start` fields when the container scope is active.
pub(crate) fn run_start_fields() -> Option<Map<String, Value>> {
    if !is_container() {
        return None;
    }
    let mut fields = Map::new();
    fields.insert(
        "workspace_scope".to_string(),
        Value::String("container".to_string()),
    );
    fields.insert(
        "workspace_scope_container_detected".to_string(),
        Value::Bool(detected_container()),
    );
    Some(fields)
}

/// The answer for one command text, for tests: `relaxed`,
/// `not relaxed`, or `refused: <message>`. Nothing is run.
#[doc(hidden)]
pub fn bash_answer_for_test(
    command: &str,
    root: &Path,
    allowed_read_dirs: &[PathBuf],
    relaxation_allowed: bool,
) -> String {
    use bash_decision::BashAnswer;
    match bash_decision::decide_in_scope(command, root, allowed_read_dirs, relaxation_allowed)
        .answer
    {
        BashAnswer::Relaxed => "relaxed".to_string(),
        BashAnswer::Refused(refusal) => format!("refused: {}", refusal.message),
        BashAnswer::NotReadable { .. } => "not relaxed".to_string(),
    }
}

/// Decide as the loop does for an ordinary step, then run with that answer.
#[doc(hidden)]
pub fn bash_run_for_test(command: &str, root: &Path) -> anyhow::Result<String> {
    let decision = bash_decision::decide_in_scope(command, root, &[], true);
    let answer = bash_decision::answer_in_tool(command, Some(&decision), root);
    crate::tools::bash::run_with_answer(command, root, false, || false, || false, None, &answer)
}

pub(crate) fn screen_line_for(detected: bool, locale: GateOneLocale) -> String {
    let text = match (locale, detected) {
        (GateOneLocale::Ja, true) => {
            "workspace scope: container — Bash / Read / Write / Edit のパス制限を緩和します。資格情報ファイル、/proc の環境パス、記録・状態は保護したままです"
        }
        (GateOneLocale::Ja, false) => {
            "警告: --workspace-scope container が指定されましたが、コンテナ内のように見えません。この run ではパス制限が緩和されます"
        }
        (GateOneLocale::En, true) => {
            "workspace scope: container — path confinement for Bash, Read, Write, and Edit is relaxed; credential files, /proc environment paths, and CommandAgent records/state stay protected"
        }
        (GateOneLocale::En, false) => {
            "warning: --workspace-scope container was given, but this does not look like a container; path confinement is relaxed for this run"
        }
    };
    text.to_string()
}

/// The summary-only state copied to a completion thread, such as the SIGINT
/// finalizer, that writes `summary.md` away from the run's own thread.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SummaryScope {
    container: bool,
    detected: bool,
    locale: GateOneLocale,
}

pub(crate) fn capture_summary_scope() -> SummaryScope {
    STATE.with(|state| {
        let state = state.borrow();
        SummaryScope {
            container: state.container,
            detected: state.detected,
            locale: state.locale,
        }
    })
}

/// Install the captured summary state on the calling thread until the guard
/// drops. No record snapshot or run temp directory is carried across threads.
pub(crate) fn install_summary_scope(scope: SummaryScope) -> ScopeGuard {
    STATE.with(|state| {
        let next = State {
            container: scope.container,
            detected: scope.detected,
            locale: scope.locale,
            snapshot: None,
            run_tmp_dir: None,
            run_tmp_dir_real: None,
            passed_env: None,
        };
        let previous = std::mem::replace(&mut *state.borrow_mut(), next);
        ScopeGuard { previous }
    })
}

/// Optional line appended to the run summary text.
pub(crate) fn summary_line() -> Option<String> {
    if !is_container() {
        return None;
    }
    let suffix = if detected_container() {
        ""
    } else {
        " (warning: not detected as a container)"
    };
    Some(format!(
        "Workspace scope: container (Bash, Read, Write, Edit path checks relaxed outside the workspace){suffix}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_start_fields_exist_only_when_container_scope_is_active() {
        let default_guard = install_for_test(
            false,
            Path::new("/workspace"),
            Path::new("/root"),
            Path::new("/root/state"),
            None,
            Path::new("/tmp/spill"),
        );
        assert!(run_start_fields().is_none());
        drop(default_guard);
        let container_guard = install_for_test(
            true,
            Path::new("/workspace"),
            Path::new("/root"),
            Path::new("/root/state"),
            None,
            Path::new("/tmp/spill"),
        );
        let fields = run_start_fields().expect("container fields");
        assert_eq!(
            fields.get("workspace_scope").and_then(Value::as_str),
            Some("container")
        );
        assert!(fields.contains_key("workspace_scope_container_detected"));
        drop(container_guard);
    }

    #[test]
    fn a_tool_call_without_a_decision_is_never_relaxed() {
        use bash_decision::{BashAnswer, answer_in_tool};
        let root = Path::new("/workspace");
        for scope in [None, Some(WorkspaceScopeArg::Container)] {
            let guard = install_scope_only(scope);
            assert_eq!(answer_in_tool("echo ok", None, root), BashAnswer::UNDECIDED);
            let refused = matches!(
                answer_in_tool("ls | xargs rm", None, root),
                BashAnswer::Refused(_)
            );
            assert_eq!(refused, scope.is_some());
            drop(guard);
        }
    }
}
