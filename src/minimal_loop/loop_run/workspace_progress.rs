//! Issue #1264: detect workspace progress so an edited run that hits the
//! iteration limit reports a distinct stop reason instead of
//! `model_stagnation:no_progress_recorded`. Progress is either a successful
//! `Write`/`Edit` (or a committed profile-tool write) in this run, or a
//! non-excluded workspace diff against the snapshot taken at the start of the
//! run. Pre-existing dirty files that the run leaves alone, runtime
//! directories, and caches created by failing commands never count.
//!
//! Issue #1328 adds a second, expanded view for the opt-in early notice:
//! tracked files under generated/cache directories are visible there, untracked
//! ones are not, and runtime state stays hidden. The legacy view above is
//! unchanged and still decides #1264/#1265.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

use super::super::repair_pressure::NO_PROGRESS_STAGNATION_REASON;
use crate::tools::git_state::{WorkspaceGitSnapshot, WorkspaceStatusEntry, workspace_git_snapshot};

pub(crate) const WORKSPACE_PROGRESS_EXHAUSTED_REASON: &str =
    "budget_exhausted:workspace_progress_recorded";

/// Upper bound on non-excluded dirty/untracked entries. Beyond it the workspace
/// is left uninspected rather than compared from a partial view.
const MAX_PROGRESS_ENTRIES: usize = 4096;

/// Directory names that hold CommandAgent runtime state or tool caches. A path
/// with one of these as a parent directory, or a directory entry with one of
/// these names, is not workspace progress. A regular file may share a name.
/// `dist`, `build` and `out` are intentionally absent: they can be real
/// deliverables.
const EXCLUDED_COMPONENTS: &[&str] = &[
    ".commandagent",
    ".anvil",
    ".commandagent-state",
    ".goal-verify-baseline",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".cache",
    ".next",
    ".turbo",
    ".tox",
    ".nox",
    ".venv",
    "venv",
    "node_modules",
    "target",
    "coverage",
    "htmlcov",
];

/// Issue #1328: the runtime-state subset of [`EXCLUDED_COMPONENTS`]. It stays
/// excluded even when a tracked file lives there, so a repository that tracks
/// its own `.commandagent/` or `.anvil/` never turns those edits into progress.
const ALWAYS_EXCLUDED_COMPONENTS: &[&str] = &[
    ".commandagent",
    ".anvil",
    ".commandagent-state",
    ".goal-verify-baseline",
];

/// Issue #1328: the build/cache subset of [`EXCLUDED_COMPONENTS`]. The expanded
/// view (used only by the opt-in early notice) hides these only while they are
/// untracked; a tracked file under one of them is a real source change.
pub(crate) const GENERATED_COMPONENTS: &[&str] = &[
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".cache",
    ".next",
    ".turbo",
    ".tox",
    ".nox",
    ".venv",
    "venv",
    "node_modules",
    "target",
    "coverage",
    "htmlcov",
];

pub(crate) const EXCLUDED_EXTENSIONS: &[&str] = &["pyc", "pyo"];

/// Issue #1515: a stable tree mark and entries over the dirty/untracked
/// entries that count as workspace changes, using the same exclusions as
/// progress detection.
pub(crate) fn declared_tree_state(root: &Path) -> Option<(String, BTreeMap<String, String>)> {
    let entries = workspace_fingerprint(root)?;
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (path, fingerprint) in &entries {
        for part in [path.as_bytes(), b"=", fingerprint.as_bytes(), b"\n"] {
            for byte in part {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
    }
    Some((format!("{hash:016x}"), entries))
}

pub(crate) fn declared_tree_mark(root: &Path) -> Option<String> {
    declared_tree_state(root).map(|(mark, _)| mark)
}

/// Issue #1328: how the run's workspace differs from its start snapshot. The
/// early low-budget notice is sent for [`Self::UntrackedOnly`] and
/// [`Self::Unchanged`]; a tracked change keeps the Issue #1265 rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkspaceEditState {
    /// (A) A tracked file differs from the start snapshot.
    TrackedChanged,
    /// (B) Something differs, but no tracked change remains.
    UntrackedOnly,
    /// (C) Nothing differs.
    Unchanged,
}

/// Issue #1328: the workspace facts one request of the low-budget leaf needs.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LowBudgetWorkspaceView {
    /// `None` when there is no trustworthy Git start/now comparison (a non-Git
    /// workspace or a failed snapshot). The early notice never fires there.
    pub(crate) edit_state: Option<WorkspaceEditState>,
    /// The Issue #1265 live-edit result, from the legacy view.
    pub(crate) live_edits: bool,
}

#[derive(Debug)]
pub(crate) struct WorkspaceProgress {
    wrote: bool,
    /// The legacy view of the start snapshot (Issues #1264 and #1265).
    start: Option<BTreeMap<String, String>>,
    /// Issue #1328: the same start snapshot with tracked build/cache files
    /// visible. Only the early-notice classification reads it.
    start_expanded: Option<BTreeMap<String, String>>,
}

impl WorkspaceProgress {
    pub(crate) fn start(root: &Path) -> Self {
        let (start, start_expanded) = match snapshot_views(root) {
            Some(views) => (views.legacy, views.expanded),
            None => (None, None),
        };
        Self {
            wrote: false,
            start,
            start_expanded,
        }
    }

    /// Record a successful `Write`/`Edit` (including a committed profile-tool
    /// write). This counts even outside Git, where no diff can be inspected.
    pub(crate) fn note_successful_write(&mut self) {
        self.wrote = true;
    }

    pub(crate) fn has_progress(&self, root: &Path) -> bool {
        if self.wrote {
            return true;
        }
        let Some(start) = &self.start else {
            return false;
        };
        let Some(end) = snapshot(root) else {
            return false;
        };
        end != *start
    }

    /// Issue #1265: whether the workspace holds live edits right now. A Git
    /// workspace with a bounded start snapshot compares against it, so an edit
    /// that was reverted (with `Write`, `Edit`, or `Bash`) no longer counts and
    /// a `Bash`-only edit does. Without such a snapshot the run's own
    /// successful `Write`/`Edit` is the only evidence, so a reverted edit still
    /// counts and a `Bash`-only edit does not.
    ///
    /// Boundaries: in a Git workspace, edits only to `.gitignore`d files or
    /// [`EXCLUDED_COMPONENTS`], edits committed or stashed with `git` in
    /// `Bash`, and same-length edits past the first 64 KiB of a pre-existing
    /// dirty file are not visible here. A failed or rejected `Write`/`Edit`
    /// never counts, because it never reaches `note_successful_write`.
    #[cfg(test)]
    pub(crate) fn has_live_edits(&self, root: &Path) -> bool {
        let Some(start) = &self.start else {
            return self.wrote;
        };
        snapshot(root).map_or(self.wrote, |now| now != *start)
    }

    /// Issue #1328: the legacy live-edit answer and the expanded edit state
    /// from one `git status` read. `edit_state` is `None` without a trustworthy
    /// start/now comparison, so the early notice never fires there and a
    /// non-Git workspace keeps today's fallback.
    pub(crate) fn low_budget_view(&self, root: &Path) -> LowBudgetWorkspaceView {
        let Some(start) = &self.start else {
            return LowBudgetWorkspaceView {
                edit_state: None,
                live_edits: self.wrote,
            };
        };
        let Some(now) = snapshot_views(root) else {
            return LowBudgetWorkspaceView {
                edit_state: None,
                live_edits: self.wrote,
            };
        };
        let live_edits = now.legacy.as_ref().map_or(self.wrote, |now| now != start);
        let edit_state = match (&self.start_expanded, &now.expanded) {
            (Some(start), Some(now)) => Some(classify_workspace_change(start, now)),
            _ => None,
        };
        LowBudgetWorkspaceView {
            edit_state,
            live_edits,
        }
    }

    pub(crate) fn exhaustion_reason(&self, root: &Path) -> &'static str {
        if self.has_progress(root) {
            WORKSPACE_PROGRESS_EXHAUSTED_REASON
        } else {
            NO_PROGRESS_STAGNATION_REASON
        }
    }
}

/// Issue #1419: the current workspace fingerprint for the repeat-failure guard.
pub(super) fn workspace_fingerprint(root: &Path) -> Option<BTreeMap<String, String>> {
    snapshot(root)
}

/// Read the workspace status and fingerprint the entries that count as
/// progress. Returns `None` when Git cannot give a trustworthy, bounded view.
fn snapshot(root: &Path) -> Option<BTreeMap<String, String>> {
    let WorkspaceGitSnapshot::Managed(entries) = workspace_git_snapshot(root) else {
        return None;
    };
    collect_snapshot(root, &entries, ExclusionView::Legacy)
}

/// Issue #1328: both views of one `git status` read. Each view keeps its own
/// [`MAX_PROGRESS_ENTRIES`] bound, so the expanded view can never narrow the
/// legacy one.
struct SnapshotViews {
    legacy: Option<BTreeMap<String, String>>,
    expanded: Option<BTreeMap<String, String>>,
}

fn snapshot_views(root: &Path) -> Option<SnapshotViews> {
    let WorkspaceGitSnapshot::Managed(entries) = workspace_git_snapshot(root) else {
        return None;
    };
    Some(SnapshotViews {
        legacy: collect_snapshot(root, &entries, ExclusionView::Legacy),
        expanded: collect_snapshot(root, &entries, ExclusionView::Expanded),
    })
}

/// Fingerprint one view of the dirty/untracked entries. `None` when the entry
/// cap would hide part of the view.
fn collect_snapshot(
    root: &Path,
    entries: &[WorkspaceStatusEntry],
    view: ExclusionView,
) -> Option<BTreeMap<String, String>> {
    let mut progress = BTreeMap::new();
    for entry in entries {
        let Some(fingerprint) = fingerprint_entry_in(root, entry, view) else {
            continue;
        };
        if progress.len() >= MAX_PROGRESS_ENTRIES {
            return None;
        }
        progress.insert(entry.path.clone(), fingerprint);
    }
    Some(progress)
}

/// Issue #1328: classify the expanded start and now snapshots. A tracked entry
/// that disappeared (an edit reverted) is a difference but not a tracked
/// change, because no edit remains.
fn classify_workspace_change(
    start: &BTreeMap<String, String>,
    now: &BTreeMap<String, String>,
) -> WorkspaceEditState {
    let mut tracked_changed = false;
    let mut differs = false;
    for (path, fingerprint) in now {
        if start.get(path) == Some(fingerprint) {
            continue;
        }
        differs = true;
        if !is_new_file_fingerprint(fingerprint) {
            tracked_changed = true;
        }
    }
    if start.keys().any(|path| !now.contains_key(path)) {
        differs = true;
    }
    if tracked_changed {
        WorkspaceEditState::TrackedChanged
    } else if differs {
        WorkspaceEditState::UntrackedOnly
    } else {
        WorkspaceEditState::Unchanged
    }
}

/// A fingerprint whose status is an untracked entry (`??`) or a staged new file
/// (`A`, including `AM`): it adds a file instead of changing an existing one.
fn is_new_file_fingerprint(fingerprint: &str) -> bool {
    let status = fingerprint.split('|').next().unwrap_or_default();
    status == "??" || status.starts_with('A')
}

/// Which exclusion rule a fingerprint is taken under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExclusionView {
    /// Issues #1264 and #1265: every [`EXCLUDED_COMPONENTS`] name is hidden.
    Legacy,
    /// Issue #1328: only untracked [`GENERATED_COMPONENTS`] names are hidden;
    /// tracked files there stay visible. [`ALWAYS_EXCLUDED_COMPONENTS`] stay
    /// hidden in both views.
    Expanded,
}

/// Fingerprint a dirty/untracked entry under the legacy view, or return `None`
/// when it is excluded.
#[cfg(test)]
fn fingerprint_entry(root: &Path, entry: &WorkspaceStatusEntry) -> Option<String> {
    fingerprint_entry_in(root, entry, ExclusionView::Legacy)
}

enum EntryWalk {
    AncestorSymlink,
    MissingAncestor(usize),
    Final(std::fs::Metadata),
    MissingFinal,
}

fn walk_entry(root: &Path, components: &[&str]) -> EntryWalk {
    let Some(last) = components.len().checked_sub(1) else {
        return EntryWalk::MissingFinal;
    };
    let mut current = root.to_path_buf();
    for (index, component) in components.iter().enumerate() {
        current.push(component);
        if index < last {
            match std::fs::symlink_metadata(&current) {
                Ok(meta) if meta.file_type().is_symlink() => return EntryWalk::AncestorSymlink,
                Ok(_) => continue,
                Err(_) => return EntryWalk::MissingAncestor(index),
            }
        }
        return match std::fs::symlink_metadata(&current) {
            Ok(meta) => EntryWalk::Final(meta),
            Err(_) => EntryWalk::MissingFinal,
        };
    }
    EntryWalk::MissingFinal
}

/// Fingerprint a dirty/untracked entry, or return `None` when the view excludes
/// it. The path is walked one component at a time: an intermediate symlink
/// stops the walk with a distinct fingerprint, so a file outside the workspace
/// is never opened. Only the final component may be read.
fn fingerprint_entry_in(
    root: &Path,
    entry: &WorkspaceStatusEntry,
    view: ExclusionView,
) -> Option<String> {
    let components = entry.path.split('/').collect::<Vec<_>>();
    let last = components.len().checked_sub(1)?;
    for component in &components[..last] {
        if excludes_component(view, component, &entry.status) {
            return None;
        }
    }
    let final_name = components[last];
    if has_excluded_extension(final_name) {
        return None;
    }

    let full = components
        .iter()
        .fold(root.to_path_buf(), |mut path, component| {
            path.push(component);
            path
        });
    let metadata = match walk_entry(root, &components) {
        EntryWalk::AncestorSymlink => {
            return Some(format!("{}|ancestor-symlink", entry.status));
        }
        EntryWalk::MissingAncestor(index) => {
            return Some(format!("{}|missing-ancestor:{index}", entry.status));
        }
        EntryWalk::Final(metadata) => metadata,
        EntryWalk::MissingFinal => return Some(format!("{}|missing", entry.status)),
    };
    Some(match metadata {
        meta if meta.file_type().is_symlink() => {
            let target = std::fs::read_link(&full)
                .map(|target| target.to_string_lossy().into_owned())
                .unwrap_or_default();
            format!("{}|link:{target}", entry.status)
        }
        meta if meta.is_dir() => {
            if excludes_component(view, final_name, &entry.status) {
                return None;
            }
            format!("{}|dir", entry.status)
        }
        meta if meta.is_file() => format!(
            "{}|file:{}:{}",
            entry.status,
            meta.len(),
            bounded_digest(&full)
        ),
        _ => format!("{}|special", entry.status),
    })
}

fn is_excluded_dir_component(component: &str) -> bool {
    EXCLUDED_COMPONENTS.contains(&component) || component.starts_with(".commandagent-eval-")
}

/// Issue #1551: whether a path is a by-product under the legacy workspace
/// snapshot rule used for run progress. The last component is excluded by
/// name only when it is a directory, matching `fingerprint_entry_in`.
pub(super) fn path_is_excluded(root: &Path, path: &str) -> bool {
    let normalized = path.trim().trim_start_matches("./").replace('\\', "/");
    let components = normalized
        .split('/')
        .filter(|component| !component.is_empty() && *component != ".")
        .collect::<Vec<_>>();
    let Some((last, parents)) = components.split_last() else {
        return true;
    };
    if parents
        .iter()
        .any(|component| is_excluded_dir_component(component))
    {
        return true;
    }
    if has_excluded_extension(last) {
        return true;
    }
    if !is_excluded_dir_component(last) {
        return false;
    }
    matches!(
        walk_entry(root, &components),
        EntryWalk::Final(metadata) if metadata.is_dir()
    )
}

/// Issue #1328: component exclusion per view. The legacy view keeps its exact
/// rule. In the expanded view runtime state is always hidden and a generated
/// directory is hidden only while untracked.
fn excludes_component(view: ExclusionView, component: &str, status: &str) -> bool {
    match view {
        ExclusionView::Legacy => is_excluded_dir_component(component),
        ExclusionView::Expanded => {
            if ALWAYS_EXCLUDED_COMPONENTS.contains(&component)
                || component.starts_with(".commandagent-eval-")
            {
                true
            } else if !GENERATED_COMPONENTS.contains(&component) {
                false
            } else {
                status == "??"
            }
        }
    }
}

fn has_excluded_extension(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, extension)| EXCLUDED_EXTENSIONS.contains(&extension))
}

fn bounded_digest(path: &Path) -> String {
    const CAP: u64 = 64 * 1024;
    let Ok(file) = std::fs::File::open(path) else {
        return "unreadable".to_string();
    };
    let mut reader = std::io::BufReader::new(file).take(CAP);
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut buffer = [0u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                for byte in &buffer[..read] {
                    hash ^= u64::from(*byte);
                    hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
                }
            }
            Err(_) => return "readerror".to_string(),
        }
    }
    format!("{hash:016x}")
}

#[cfg(test)]
pub(super) fn git_for_test(root: &Path, arguments: &[&str]) {
    tests::git(root, arguments);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    pub(super) fn git(root: &Path, arguments: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(arguments)
            .status()
            .unwrap();
        assert!(status.success(), "git {arguments:?}");
    }

    fn commit_all(root: &Path, message: &str) {
        git(root, &["add", "-A"]);
        git(
            root,
            &[
                "-c",
                "user.name=CommandAgent Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-q",
                "-m",
                message,
            ],
        );
    }

    fn init_repo(root: &Path) {
        git(root, &["init", "-q"]);
        fs::write(root.join("tracked.txt"), "before\n").unwrap();
        commit_all(root, "initial");
    }

    #[test]
    fn zero_edit_non_git_workspace_reports_the_old_reason() {
        let dir = tempfile::tempdir().unwrap();
        let progress = WorkspaceProgress::start(dir.path());
        assert!(!progress.has_progress(dir.path()));
        assert_eq!(
            progress.exhaustion_reason(dir.path()),
            NO_PROGRESS_STAGNATION_REASON
        );
    }

    #[test]
    fn successful_write_counts_without_git() {
        let dir = tempfile::tempdir().unwrap();
        let mut progress = WorkspaceProgress::start(dir.path());
        progress.note_successful_write();
        assert!(progress.has_progress(dir.path()));
        assert_eq!(
            progress.exhaustion_reason(dir.path()),
            WORKSPACE_PROGRESS_EXHAUSTED_REASON
        );
    }

    #[test]
    fn committed_profile_tool_write_counts_without_git() {
        // `registry.take_committed_paths()` reaches this same entry point in
        // `loop_run.rs`, so a committed profile-tool write counts outside Git.
        let dir = tempfile::tempdir().unwrap();
        let mut progress = WorkspaceProgress::start(dir.path());
        progress.note_successful_write();
        assert!(progress.has_progress(dir.path()));
    }

    #[test]
    fn preexisting_dirty_and_untracked_files_do_not_count() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);
        fs::write(root.join("tracked.txt"), "dirty before\n").unwrap();
        fs::write(root.join("untracked.txt"), "untracked before\n").unwrap();

        let progress = WorkspaceProgress::start(&root);
        assert!(!progress.has_progress(&root));
    }

    #[test]
    fn modifying_a_preexisting_dirty_file_counts_as_progress() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);
        fs::write(root.join("tracked.txt"), "dirty before\n").unwrap();

        let progress = WorkspaceProgress::start(&root);
        fs::write(root.join("tracked.txt"), "changed during the run\n").unwrap();
        assert!(progress.has_progress(&root));
    }

    #[test]
    fn deleting_or_reverting_a_preexisting_dirty_file_counts_as_progress() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);
        fs::write(root.join("tracked.txt"), "dirty before\n").unwrap();

        let progress = WorkspaceProgress::start(&root);
        fs::remove_file(root.join("tracked.txt")).unwrap();
        assert!(progress.has_progress(&root));

        fs::write(root.join("tracked.txt"), "dirty before\n").unwrap();
        let progress = WorkspaceProgress::start(&root);
        fs::write(root.join("tracked.txt"), "before\n").unwrap();
        assert!(progress.has_progress(&root));
    }

    #[test]
    fn a_new_untracked_file_counts_as_progress() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);

        let progress = WorkspaceProgress::start(&root);
        fs::write(root.join("new.txt"), "written by the run\n").unwrap();
        assert!(progress.has_progress(&root));
    }

    #[test]
    fn runtime_directories_and_caches_do_not_count() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);

        let progress = WorkspaceProgress::start(&root);
        for component in EXCLUDED_COMPONENTS {
            let nested = root.join(component).join("state");
            fs::create_dir_all(nested.parent().unwrap()).unwrap();
            fs::write(nested, "state\n").unwrap();
        }
        fs::create_dir_all(root.join(".commandagent-eval-1")).unwrap();
        fs::write(root.join(".commandagent-eval-1/state"), "state\n").unwrap();
        fs::write(root.join("mod.cpython-311.pyc"), "bytecode\n").unwrap();
        fs::write(root.join("mod.pyo"), "bytecode\n").unwrap();

        assert!(!progress.has_progress(&root));
    }

    #[test]
    fn regular_files_named_after_excluded_directories_count() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);

        let progress = WorkspaceProgress::start(&root);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("target"), "a file named target\n").unwrap();
        fs::write(root.join("src/target"), "a nested file named target\n").unwrap();
        fs::write(root.join(".cache"), "a file named .cache\n").unwrap();
        assert!(progress.has_progress(&root));
    }

    #[test]
    fn dist_build_and_out_count_as_progress() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);

        let progress = WorkspaceProgress::start(&root);
        for directory in ["dist", "build", "out"] {
            fs::create_dir_all(root.join(directory)).unwrap();
            fs::write(root.join(directory).join("bundle.js"), directory).unwrap();
        }
        assert!(progress.has_progress(&root));
    }

    #[test]
    fn non_cache_files_under_an_untouched_dirty_directory_still_count_when_written() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/app.txt"), "pre-existing\n").unwrap();

        let progress = WorkspaceProgress::start(&root);
        fs::write(root.join("src/app.txt"), "run wrote this\n").unwrap();
        assert!(progress.has_progress(&root));
    }

    #[test]
    fn subdirectory_paths_are_normalized() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);
        let nested = root.join("nested");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("file.txt"), "inside\n").unwrap();

        let map = snapshot(&nested).unwrap();
        assert!(map.contains_key("file.txt"), "{map:?}");
        assert!(!map.keys().any(|path| path.starts_with('/')), "{map:?}");
    }

    #[test]
    fn linked_worktree_paths_are_normalized() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let main = base.join("main");
        let linked = base.join("linked");
        fs::create_dir_all(&main).unwrap();
        git(&main, &["init", "-q"]);
        fs::write(main.join("tracked.txt"), "before\n").unwrap();
        commit_all(&main, "initial");
        git(
            &main,
            &["worktree", "add", "--detach", linked.to_str().unwrap()],
        );

        fs::write(linked.join("worktree-file.txt"), "inside\n").unwrap();
        let map = snapshot(&linked).unwrap();
        assert!(map.contains_key("worktree-file.txt"), "{map:?}");
    }

    #[test]
    fn rename_and_non_ascii_paths_are_parsed_without_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);
        fs::write(root.join("旧名.txt"), "old\n").unwrap();
        commit_all(&root, "add non-ascii");
        git(&root, &["mv", "旧名.txt", "新名 with space.txt"]);

        let map = snapshot(&root).unwrap();
        assert!(map.contains_key("新名 with space.txt"), "{map:?}");
        assert!(!map.contains_key("旧名.txt"), "{map:?}");
    }

    #[test]
    fn corrupt_git_directory_falls_back_without_error() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::write(root.join(".git"), "not a git directory\n").unwrap();
        let mut progress = WorkspaceProgress::start(&root);
        progress.note_successful_write();
        assert!(progress.has_progress(&root));
        let progress = WorkspaceProgress::start(&root);
        assert!(!progress.has_progress(&root));
    }

    #[test]
    fn non_excluded_entry_cap_falls_back_without_partial_progress() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);

        let progress = WorkspaceProgress::start(&root);
        for index in 0..=MAX_PROGRESS_ENTRIES {
            fs::write(root.join(format!("flood-{index}.txt")), "x").unwrap();
        }
        assert!(!progress.has_progress(&root));
        assert_eq!(
            progress.exhaustion_reason(&root),
            NO_PROGRESS_STAGNATION_REASON
        );
    }

    #[test]
    fn fingerprint_does_not_follow_an_ancestor_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret.txt"), "one\n").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("sub")).unwrap();
        let entry = WorkspaceStatusEntry {
            status: " M".to_string(),
            path: "sub/secret.txt".to_string(),
        };

        let first = fingerprint_entry(&root, &entry).unwrap();
        fs::write(outside.path().join("secret.txt"), "two\n").unwrap();
        let second = fingerprint_entry(&root, &entry).unwrap();
        assert_eq!(first, second);
        assert!(first.contains("ancestor-symlink"), "{first}");
    }

    #[test]
    fn final_symlink_does_not_read_outside_content() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("target.txt");
        fs::write(&target, "one\n").unwrap();
        std::os::unix::fs::symlink(&target, root.join("link.txt")).unwrap();
        let entry = WorkspaceStatusEntry {
            status: "??".to_string(),
            path: "link.txt".to_string(),
        };

        let first = fingerprint_entry(&root, &entry).unwrap();
        fs::write(&target, "two\n").unwrap();
        let second = fingerprint_entry(&root, &entry).unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn broken_symlink_is_fingerprinted_without_error() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::os::unix::fs::symlink("missing-target", root.join("broken")).unwrap();
        let entry = WorkspaceStatusEntry {
            status: "??".to_string(),
            path: "broken".to_string(),
        };
        assert!(
            fingerprint_entry(&root, &entry)
                .unwrap()
                .contains("missing-target")
        );
    }

    #[test]
    fn fifo_is_fingerprinted_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let status = Command::new("mkfifo")
            .arg(root.join("pipe"))
            .status()
            .unwrap();
        assert!(status.success());
        let entry = WorkspaceStatusEntry {
            status: "??".to_string(),
            path: "pipe".to_string(),
        };
        assert!(
            fingerprint_entry(&root, &entry)
                .unwrap()
                .contains("special")
        );
    }

    #[test]
    fn oversized_file_is_fingerprinted_without_hang() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let content = vec![b'a'; 128 * 1024];
        fs::write(root.join("big.bin"), content).unwrap();
        let entry = WorkspaceStatusEntry {
            status: "??".to_string(),
            path: "big.bin".to_string(),
        };
        assert!(
            fingerprint_entry(&root, &entry)
                .unwrap()
                .contains("file:131072:")
        );
    }

    #[test]
    fn read_only_loop_takes_precedence_over_recorded_progress() {
        use crate::minimal_loop::repair_pressure::{
            PressureInputs, PressureTerminalReason, exhaustion_reason,
        };

        let dir = tempfile::tempdir().unwrap();
        let mut progress = WorkspaceProgress::start(dir.path());
        progress.note_successful_write();
        assert!(progress.has_progress(dir.path()));
        assert_eq!(
            exhaustion_reason(&PressureInputs {
                read_only_streak: 3,
                ..PressureInputs::default()
            }),
            Some(PressureTerminalReason::ReadOnlyLoop)
        );
    }

    // Issue #1265: live-edit detection for the low-budget wrap-up notice.

    #[test]
    fn live_edits_ignore_untouched_preexisting_dirty_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);
        fs::write(root.join("tracked.txt"), "dirty before\n").unwrap();
        fs::write(root.join("untracked.txt"), "untracked before\n").unwrap();

        let progress = WorkspaceProgress::start(&root);
        assert!(!progress.has_live_edits(&root));
    }

    #[test]
    fn live_edits_follow_a_write_and_a_revert_in_git() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);

        let mut progress = WorkspaceProgress::start(&root);
        fs::write(root.join("notes.txt"), "written by the run\n").unwrap();
        progress.note_successful_write();
        assert!(progress.has_live_edits(&root));

        // The same edit reverted: the Git snapshot is back to the start, so the
        // notice must not fire even though `note_successful_write` ran.
        fs::remove_file(root.join("notes.txt")).unwrap();
        assert!(!progress.has_live_edits(&root));
        assert!(progress.has_progress(&root), "step 2 keeps its rule");
    }

    #[test]
    fn live_edits_count_a_reverted_edit_back_to_the_committed_content() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);

        let mut progress = WorkspaceProgress::start(&root);
        fs::write(root.join("tracked.txt"), "changed\n").unwrap();
        progress.note_successful_write();
        assert!(progress.has_live_edits(&root));

        fs::write(root.join("tracked.txt"), "before\n").unwrap();
        assert!(!progress.has_live_edits(&root));
    }

    #[test]
    fn live_edits_count_a_bash_only_edit_in_git() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);

        let progress = WorkspaceProgress::start(&root);
        fs::write(root.join("script.sh"), "echo changed\n").unwrap();
        assert!(progress.has_live_edits(&root));
        assert!(!progress.wrote, "no Write/Edit reached the tracker");
    }

    #[test]
    fn live_edits_ignore_excluded_and_gitignored_entries_in_git() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);
        fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
        commit_all(&root, "ignore");

        let progress = WorkspaceProgress::start(&root);
        for component in EXCLUDED_COMPONENTS {
            let nested = root.join(component).join("state");
            fs::create_dir_all(nested.parent().unwrap()).unwrap();
            fs::write(nested, "state\n").unwrap();
        }
        fs::write(root.join("ignored.txt"), "ignored by git\n").unwrap();
        assert!(!progress.has_live_edits(&root));
    }

    #[test]
    fn live_edits_fall_back_to_wrote_outside_git() {
        let dir = tempfile::tempdir().unwrap();
        let mut progress = WorkspaceProgress::start(dir.path());
        fs::write(dir.path().join("notes.txt"), "bash only\n").unwrap();
        assert!(!progress.has_live_edits(dir.path()));

        progress.note_successful_write();
        assert!(progress.has_live_edits(dir.path()));
    }

    #[test]
    fn live_edits_fall_back_to_wrote_when_the_snapshot_fails() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::write(root.join(".git"), "not a git directory\n").unwrap();
        let mut progress = WorkspaceProgress::start(&root);
        assert!(!progress.has_live_edits(&root));
        progress.note_successful_write();
        assert!(progress.has_live_edits(&root));
    }

    #[test]
    fn live_edits_are_false_when_the_entry_cap_hides_the_diff() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);

        let progress = WorkspaceProgress::start(&root);
        for index in 0..=MAX_PROGRESS_ENTRIES {
            fs::write(root.join(format!("flood-{index}.txt")), "x").unwrap();
        }
        assert!(!progress.has_live_edits(&root));
    }

    // Issue #1328: the expanded view used only by the opt-in early notice.

    #[test]
    fn the_expanded_view_names_every_legacy_exclusion() {
        for component in EXCLUDED_COMPONENTS {
            assert!(
                ALWAYS_EXCLUDED_COMPONENTS.contains(component)
                    || GENERATED_COMPONENTS.contains(component),
                "{component}"
            );
        }
    }

    #[test]
    fn an_untracked_reproduction_script_is_state_b() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);

        let progress = WorkspaceProgress::start(&root);
        fs::write(root.join("repro.py"), "print('repro')\n").unwrap();
        let view = progress.low_budget_view(&root);
        assert_eq!(view.edit_state, Some(WorkspaceEditState::UntrackedOnly));
        assert!(view.live_edits);
    }

    #[test]
    fn a_tracked_file_under_target_is_state_a() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);
        fs::create_dir_all(root.join("target")).unwrap();
        fs::write(root.join("target/managed.py"), "before\n").unwrap();
        commit_all(&root, "track a generated directory file");

        let progress = WorkspaceProgress::start(&root);
        fs::write(root.join("target/managed.py"), "changed by the run\n").unwrap();
        let view = progress.low_budget_view(&root);
        assert_eq!(view.edit_state, Some(WorkspaceEditState::TrackedChanged));
        // The legacy view is unchanged: a tracked target/ edit stays hidden
        // from #1264/#1265 when the switch is off.
        assert!(!view.live_edits);
        assert!(!progress.has_progress(&root));
        assert!(!progress.has_live_edits(&root));
    }

    #[test]
    fn a_tracked_file_under_node_modules_is_state_a() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);
        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        fs::write(root.join("node_modules/pkg/index.js"), "before\n").unwrap();
        commit_all(&root, "track a generated dependency file");

        let progress = WorkspaceProgress::start(&root);
        fs::write(root.join("node_modules/pkg/index.js"), "changed\n").unwrap();
        assert_eq!(
            progress.low_budget_view(&root).edit_state,
            Some(WorkspaceEditState::TrackedChanged)
        );
    }

    #[test]
    fn an_untracked_build_output_under_target_is_not_state_a() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);

        let progress = WorkspaceProgress::start(&root);
        fs::create_dir_all(root.join("target/debug")).unwrap();
        fs::write(root.join("target/debug/app"), "build output\n").unwrap();
        let view = progress.low_budget_view(&root);
        assert_ne!(view.edit_state, Some(WorkspaceEditState::TrackedChanged));
        assert_eq!(view.edit_state, Some(WorkspaceEditState::Unchanged));
        assert!(!view.live_edits);
    }

    #[test]
    fn runtime_state_stays_excluded_even_when_tracked() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);
        fs::create_dir_all(root.join(".commandagent")).unwrap();
        fs::write(root.join(".commandagent/state.json"), "before\n").unwrap();
        commit_all(&root, "track runtime state");

        let progress = WorkspaceProgress::start(&root);
        fs::write(root.join(".commandagent/state.json"), "changed\n").unwrap();
        assert_eq!(
            progress.low_budget_view(&root).edit_state,
            Some(WorkspaceEditState::Unchanged)
        );
    }

    #[test]
    fn a_staged_new_file_is_state_b() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);

        let progress = WorkspaceProgress::start(&root);
        fs::write(root.join("new.txt"), "written by the run\n").unwrap();
        git(&root, &["add", "new.txt"]);
        let view = progress.low_budget_view(&root);
        assert_eq!(view.edit_state, Some(WorkspaceEditState::UntrackedOnly));
        assert!(view.live_edits);
    }

    #[test]
    fn a_reverted_preexisting_tracked_change_is_not_state_a() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);
        fs::write(root.join("tracked.txt"), "dirty before\n").unwrap();

        let progress = WorkspaceProgress::start(&root);
        fs::write(root.join("tracked.txt"), "before\n").unwrap();
        let view = progress.low_budget_view(&root);
        assert_eq!(view.edit_state, Some(WorkspaceEditState::UntrackedOnly));
    }

    #[test]
    fn a_clean_tracked_edit_reverted_to_the_start_is_state_c() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);

        let progress = WorkspaceProgress::start(&root);
        fs::write(root.join("tracked.txt"), "changed\n").unwrap();
        assert_eq!(
            progress.low_budget_view(&root).edit_state,
            Some(WorkspaceEditState::TrackedChanged)
        );
        fs::write(root.join("tracked.txt"), "before\n").unwrap();
        assert_eq!(
            progress.low_budget_view(&root).edit_state,
            Some(WorkspaceEditState::Unchanged)
        );
    }

    #[test]
    fn an_untouched_preexisting_dirty_file_is_state_c() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);
        fs::write(root.join("tracked.txt"), "dirty before\n").unwrap();

        let progress = WorkspaceProgress::start(&root);
        let view = progress.low_budget_view(&root);
        assert_eq!(view.edit_state, Some(WorkspaceEditState::Unchanged));
        assert!(!view.live_edits);
    }

    #[test]
    fn a_non_git_workspace_has_no_early_state_and_keeps_the_write_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let mut progress = WorkspaceProgress::start(dir.path());
        let view = progress.low_budget_view(dir.path());
        assert_eq!(view.edit_state, None);
        assert!(!view.live_edits);

        progress.note_successful_write();
        let view = progress.low_budget_view(dir.path());
        assert_eq!(view.edit_state, None);
        assert!(view.live_edits);
    }
}
