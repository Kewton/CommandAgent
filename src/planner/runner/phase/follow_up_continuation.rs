//! Issue #1561: the change obligation of a confirmed-continuation (follow-up) run.
//!
//! A gate-3 modification plan carries the `follow_up_confirmed_continuation: "1"`
//! header mark. While that plan runs, the guard snapshots the work folder once at
//! run start. In the first (`implement-fix`) phase an Implement step is not complete
//! until one of its expected paths differs from that snapshot, and the phase
//! boundary fails with `follow_up_no_change` when nothing changed. Unmarked plans
//! leave the guard inactive, so every first create/fix and Recovery run is unchanged.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use crate::minimal_loop::loop_run::RunSessionStepKind;
use crate::tui::boundary_shell::directive::follow_up_scope::snapshot::{
    SnapshotEntry, SnapshotLimits, snapshot_workspace_for_follow_up_run,
};

pub(crate) const FOLLOW_UP_FIRST_PHASE_ID: &str = "implement-fix";
pub(crate) const FOLLOW_UP_NO_CHANGE_REASON: &str = "follow_up_no_change";
pub(crate) const FOLLOW_UP_NO_CHANGE_MESSAGE: &str =
    "Nothing changed in the work folder; the follow-up is not complete.";
pub(crate) const FOLLOW_UP_INCOMPLETE_PREFIX: &str = "Follow-up is incomplete:";

thread_local! {
    static FOLLOW_UP_RUN: RefCell<Option<FollowUpRun>> = const { RefCell::new(None) };
    /// Issue #1561: whether the current session's Implement step of the first
    /// follow-up phase must end only at the model's final answer (no early ends).
    static FOLLOW_UP_EARLY_ENDS: RefCell<Option<bool>> = const { RefCell::new(None) };
}

struct FollowUpRun {
    root: PathBuf,
    events_path: Option<PathBuf>,
    entries: Option<BTreeMap<String, SnapshotEntry>>,
}

/// Holds the marked run's follow-up-start snapshot on this thread and restores the
/// previous scope when dropped, on errors and unwinding too.
pub(crate) struct FollowUpContinuationGuard {
    previous: Option<FollowUpRun>,
}

impl FollowUpContinuationGuard {
    /// `marked` false returns `None` and leaves the thread untouched.
    pub(crate) fn enter(root: &Path, events_path: Option<&Path>, marked: bool) -> Option<Self> {
        if !marked {
            return None;
        }
        let snapshot =
            snapshot_workspace_for_follow_up_run(root, events_path, SnapshotLimits::default());
        if snapshot.is_err() {
            crate::eval_events::emit(
                events_path,
                serde_json::json!({
                    "event": "follow_up_start_snapshot_unavailable",
                    "reason": "inspection incomplete",
                }),
            );
        }
        let entries = snapshot.ok().map(|snapshot| snapshot.entries);
        let previous = FOLLOW_UP_RUN.with(|cell| {
            cell.replace(Some(FollowUpRun {
                root: root.to_path_buf(),
                events_path: events_path.map(Path::to_path_buf),
                entries,
            }))
        });
        Some(Self { previous })
    }
}

impl Drop for FollowUpContinuationGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        FOLLOW_UP_RUN.with(|cell| *cell.borrow_mut() = previous);
    }
}

/// Issue #1561: holds the current session's early-end deferral and restores the
/// previous value on drop, so a nested session cannot leak the deferral outward.
pub(crate) struct FollowUpEarlyEndGuard {
    previous: Option<bool>,
}

impl FollowUpEarlyEndGuard {
    pub(crate) fn enter(defer: bool) -> Self {
        let previous = FOLLOW_UP_EARLY_ENDS.with(|cell| cell.replace(Some(defer)));
        Self { previous }
    }
}

impl Drop for FollowUpEarlyEndGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        FOLLOW_UP_EARLY_ENDS.with(|cell| *cell.borrow_mut() = previous);
    }
}

/// Whether the session captured for this step is a marked follow-up Implement
/// step of the first phase, which ends only at the model's final answer.
pub(crate) fn session_step_defers_early_ends() -> bool {
    FOLLOW_UP_EARLY_ENDS.with(|cell| cell.borrow().unwrap_or(false))
}

pub(crate) fn deferred_final_answer_feedback() -> &'static str {
    "The host checks the completion contract when you return your final answer. Continue the requested change, use tools as needed, and return your final answer when the change is complete."
}

/// Issue #1561: in a marked follow-up, an Implement step of the first phase does
/// not use the early ends (iteration short circuit, end after a tool, runner
/// pre-satisfaction); it ends only at the model's final answer.
pub(crate) fn implement_step_defers_early_ends(
    root: &Path,
    phase_scope: Option<&str>,
    step_kind: Option<RunSessionStepKind>,
) -> bool {
    run_active(root)
        && phase_scope == Some(FOLLOW_UP_FIRST_PHASE_ID)
        && step_kind == Some(RunSessionStepKind::Implement)
}

fn run_active(root: &Path) -> bool {
    FOLLOW_UP_RUN.with(|cell| cell.borrow().as_ref().is_some_and(|run| run.root == root))
}

fn run_matches(root: &Path) -> bool {
    FOLLOW_UP_RUN.with(|cell| {
        cell.borrow()
            .as_ref()
            .is_some_and(|run| run.root == root && run.entries.is_some())
    })
}

fn start_entries(root: &Path) -> Option<BTreeMap<String, SnapshotEntry>> {
    FOLLOW_UP_RUN.with(|cell| {
        let borrow = cell.borrow();
        let run = borrow.as_ref()?;
        if run.root != root {
            return None;
        }
        run.entries.clone()
    })
}

fn run_events_path(root: &Path) -> Option<PathBuf> {
    FOLLOW_UP_RUN.with(|cell| {
        let borrow = cell.borrow();
        let run = borrow.as_ref()?;
        if run.root != root {
            return None;
        }
        run.events_path.clone()
    })
}

/// The workspace-relative key of an expected path spelling: `./README.md`, an
/// absolute path inside the root, `a/../README.md`, and a directory spelling all
/// resolve to the same key. `None` for an empty path or one outside the root.
fn relative_key(root: &Path, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut path = PathBuf::from(trimmed);
    if path.is_absolute() {
        let canonical = root.canonicalize().ok();
        let mut stripped = None;
        for candidate in canonical
            .iter()
            .map(PathBuf::as_path)
            .chain(std::iter::once(root))
        {
            if let Ok(relative) = path.strip_prefix(candidate) {
                stripped = Some(relative.to_path_buf());
                break;
            }
        }
        path = stripped?;
    }
    let mut parts: Vec<String> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// The current snapshot for a comparison that needs entry kinds or directory
/// contents; computed at most once per call and only when the snapshot decides.
fn current_snapshot<'a>(
    cache: &'a mut Option<Option<BTreeMap<String, SnapshotEntry>>>,
    root: &Path,
    events_path: Option<&Path>,
) -> Option<&'a BTreeMap<String, SnapshotEntry>> {
    if cache.is_none() {
        let snapshot =
            snapshot_workspace_for_follow_up_run(root, events_path, SnapshotLimits::default())
                .ok()
                .map(|snapshot| snapshot.entries);
        *cache = Some(snapshot);
    }
    cache.as_ref().and_then(Option::as_ref)
}

/// The start hash of one normalized path: only a regular non-sensitive file has
/// one; an absent or non-file path is `None`, matching a current reading of `None`.
fn start_hash(entries: &BTreeMap<String, SnapshotEntry>, key: &str) -> Option<String> {
    let entry = entries.get(key)?;
    if entry.kind != "file" || entry.sensitive {
        return None;
    }
    entry.sha256.clone()
}

/// The one decision shared by every exit of a marked follow-up Implement step and
/// by the runner's pre-satisfaction check: true only when the guard is active, the
/// step is an Implement step of the first phase, it names at least one expected
/// path, and none of those paths differs from the empty-or-run-start snapshot.
pub(crate) fn implement_step_requires_change(
    root: &Path,
    phase_scope: Option<&str>,
    step_kind: Option<RunSessionStepKind>,
    expected_paths: &[String],
    current_hash: &mut dyn FnMut(&str) -> Option<String>,
) -> bool {
    if !run_matches(root)
        || phase_scope != Some(FOLLOW_UP_FIRST_PHASE_ID)
        || step_kind != Some(RunSessionStepKind::Implement)
        || expected_paths.is_empty()
    {
        return false;
    }
    let Some(entries) = start_entries(root) else {
        return false;
    };
    let events_path = run_events_path(root);
    let mut current_cache: Option<Option<BTreeMap<String, SnapshotEntry>>> = None;
    let changed = expected_paths.iter().any(|path| {
        let Some(key) = relative_key(root, path) else {
            return false;
        };
        let prefix = format!("{key}/");
        let start_has_children = entries.keys().any(|entry| entry.starts_with(&prefix));
        let now_is_directory =
            std::fs::metadata(root.join(&key)).is_ok_and(|metadata| metadata.is_dir());
        if start_has_children || now_is_directory {
            let Some(current) = current_snapshot(&mut current_cache, root, events_path.as_deref())
            else {
                return true;
            };
            let start_children = entries
                .iter()
                .filter(|(entry, _)| entry.starts_with(&prefix))
                .collect::<Vec<_>>();
            let current_children = current
                .iter()
                .filter(|(entry, _)| entry.starts_with(&prefix))
                .collect::<Vec<_>>();
            return current_children != start_children;
        }
        match entries.get(&key) {
            Some(entry) if entry.kind == "file" && !entry.sensitive => {
                current_hash(path) != entry.sha256
            }
            Some(entry) => {
                match current_snapshot(&mut current_cache, root, events_path.as_deref()) {
                    Some(current) => current.get(&key) != Some(entry),
                    None => false,
                }
            }
            None => start_hash(&entries, &key) != current_hash(path),
        }
    });
    !changed
}

/// Feedback returned to the model while a marked follow-up Implement step has not
/// changed any expected path. The existing turn and time limits end the step.
pub(crate) fn incomplete_step_feedback(expected_paths: &[String]) -> String {
    format!(
        "{FOLLOW_UP_INCOMPLETE_PREFIX} no expected path changed since the follow-up started. Edit at least one of these expected paths: {}. Reading them, running checks, or writing identical content does not complete the follow-up.",
        expected_paths.join(", ")
    )
}

/// Decision (b): at the end of the first phase of a marked follow-up, an unchanged
/// work folder fails with `follow_up_no_change` before the confirmation phase.
pub(crate) fn phase_boundary(phase_id: &str, root: &Path) -> anyhow::Result<()> {
    if phase_id != FOLLOW_UP_FIRST_PHASE_ID {
        return Ok(());
    }
    let Some(entries) = start_entries(root) else {
        return Ok(());
    };
    let events_path = run_events_path(root);
    let Ok(current) = snapshot_workspace_for_follow_up_run(
        root,
        events_path.as_deref(),
        SnapshotLimits::default(),
    ) else {
        return Ok(());
    };
    if current.entries == entries {
        anyhow::bail!("{FOLLOW_UP_NO_CHANGE_REASON}: {FOLLOW_UP_NO_CHANGE_MESSAGE}");
    }
    Ok(())
}

const HUMAN_DIRECTIVE_OPEN: &str = "<human_directive>";
const HUMAN_DIRECTIVE_CLOSE: &str = "</human_directive>";
const HOST_RERUN_PREFIX: &str = "The host re-runs the registered checks";
const LIMITED_SCOPE_SENTENCE: &str =
    "Do not plan steps that create or change files other than the files you may change.";
const COMPACT_CONTEXT_FALLBACK_CHARS: usize = 600;

/// The minimal phase context of the compact retry. Without a
/// `<human_directive> ... </human_directive>` block and without a
/// `Follow-up permission:` line it is byte-identical to the previous phase
/// id/task lines (or the bounded single-line fallback). Otherwise the retry keeps
/// the whole request block (when present), the permission and target lines, the
/// host-rerun sentence, the limited-scope sentence and the out-of-scope restore
/// sentence.
pub(crate) fn compact_retry_minimal_context(goal: &str) -> String {
    let minimal_context = phase_id_and_task_text(goal).unwrap_or_else(|| {
        compact_single_line(goal)
            .chars()
            .take(COMPACT_CONTEXT_FALLBACK_CHARS)
            .collect::<String>()
    });
    match follow_up_retry_context(goal) {
        Some(context) => format!("{minimal_context}\n\n{context}"),
        None => minimal_context,
    }
}

fn phase_id_and_task_text(goal: &str) -> Option<String> {
    let mut out = Vec::new();
    for line in goal.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("Phase id:") || trimmed.starts_with("Phase task:") {
            out.push(trimmed.to_string());
        }
    }
    (!out.is_empty()).then(|| out.join("\n"))
}

fn compact_single_line(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn follow_up_retry_context(goal: &str) -> Option<String> {
    let lines = goal.lines().collect::<Vec<_>>();
    let block = lines
        .iter()
        .position(|line| line.trim() == HUMAN_DIRECTIVE_OPEN)
        .and_then(|start| {
            lines
                .iter()
                .enumerate()
                .skip(start + 1)
                .rev()
                .find_map(|(index, line)| {
                    (line.trim() == HUMAN_DIRECTIVE_CLOSE).then_some((start, index))
                })
        });
    let has_permission = lines
        .iter()
        .any(|line| line.trim().starts_with("Follow-up permission:"));
    if block.is_none() && !has_permission {
        return None;
    }
    let mut out = vec!["Follow-up context from the phase instruction:".to_string()];
    if let Some((start, close)) = block {
        out.extend(lines[start..=close].iter().map(|line| (*line).to_string()));
    }
    for line in &lines {
        let trimmed = line.trim();
        if trimmed.starts_with("Follow-up permission:") || trimmed.starts_with("Follow-up targets:")
        {
            out.push(trimmed.to_string());
        }
    }
    if let Some(line) = lines
        .iter()
        .find(|line| line.trim().starts_with(HOST_RERUN_PREFIX))
    {
        out.push(line.trim().to_string());
    }
    if let Some(line) = lines
        .iter()
        .find(|line| line.trim() == LIMITED_SCOPE_SENTENCE)
    {
        out.push(line.trim().to_string());
    }
    if let Some(line) = lines.iter().find(|line| {
        line.trim()
            .starts_with("If the first phase changed files outside the confirmed targets")
    }) {
        out.push(line.trim().to_string());
    }
    Some(out.join("\n"))
}
