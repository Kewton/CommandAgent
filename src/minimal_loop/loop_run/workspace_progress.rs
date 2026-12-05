//! Issue #1264: detect workspace progress so an edited run that hits the
//! iteration limit reports a distinct stop reason instead of
//! `model_stagnation:no_progress_recorded`. Progress is either a successful
//! `Write`/`Edit` (or a committed profile-tool write) in this run, or a
//! non-excluded workspace diff against the snapshot taken at the start of the
//! run. Pre-existing dirty files that the run leaves alone, runtime
//! directories, and caches created by failing commands never count.

use std::collections::BTreeMap;
use std::path::Path;

use super::super::repair_pressure::NO_PROGRESS_STAGNATION_REASON;
use crate::tools::git_state::{WorkspaceGitSnapshot, workspace_git_snapshot};

pub(crate) const WORKSPACE_PROGRESS_EXHAUSTED_REASON: &str =
    "budget_exhausted:workspace_progress_recorded";

/// Directory names that hold CommandAgent runtime state or tool caches. A path
/// with any of these components is not workspace progress. `dist`, `build` and
/// `out` are intentionally absent: they can be real deliverables.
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

const EXCLUDED_EXTENSIONS: &[&str] = &["pyc", "pyo"];

#[derive(Debug)]
pub(crate) struct WorkspaceProgress {
    wrote: bool,
    start: Option<BTreeMap<String, String>>,
}

impl WorkspaceProgress {
    pub(crate) fn start(root: &Path) -> Self {
        Self {
            wrote: false,
            start: workspace_git_snapshot(root)
                .into_managed()
                .map(filter_excluded),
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
        let WorkspaceGitSnapshot::Managed(end) = workspace_git_snapshot(root) else {
            return false;
        };
        filter_excluded(end) != *start
    }

    pub(crate) fn exhaustion_reason(&self, root: &Path) -> &'static str {
        if self.has_progress(root) {
            WORKSPACE_PROGRESS_EXHAUSTED_REASON
        } else {
            NO_PROGRESS_STAGNATION_REASON
        }
    }
}

fn filter_excluded(entries: BTreeMap<String, String>) -> BTreeMap<String, String> {
    entries
        .into_iter()
        .filter(|(path, _)| !is_excluded(path))
        .collect()
}

fn is_excluded(path: &str) -> bool {
    let component_excluded = path.split('/').any(|component| {
        EXCLUDED_COMPONENTS.contains(&component) || component.starts_with(".commandagent-eval-")
    });
    if component_excluded {
        return true;
    }
    path.rsplit('/').next().is_some_and(|name| {
        name.rsplit_once('.')
            .is_some_and(|(_, extension)| EXCLUDED_EXTENSIONS.contains(&extension))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    fn git(root: &Path, arguments: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(arguments)
            .status()
            .unwrap();
        assert!(status.success(), "git {arguments:?}");
    }

    fn init_repo(root: &Path) {
        git(root, &["init", "-q"]);
        fs::write(root.join("tracked.txt"), "before\n").unwrap();
        git(root, &["add", "tracked.txt"]);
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
                "initial",
            ],
        );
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
        fs::create_dir_all(root.join(".commandagent/repairs")).unwrap();
        fs::write(root.join(".commandagent/repairs/x.md"), "state\n").unwrap();
        fs::create_dir_all(root.join("__pycache__")).unwrap();
        fs::write(root.join("__pycache__/mod.cpython-311.pyc"), "bytecode\n").unwrap();
        fs::create_dir_all(root.join(".pytest_cache")).unwrap();
        fs::write(root.join(".pytest_cache/state"), "cache\n").unwrap();
        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        fs::write(root.join("node_modules/pkg/index.js"), "dep\n").unwrap();

        assert!(!progress.has_progress(&root));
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
    fn subdirectory_and_worktree_paths_are_normalized() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);
        let nested = root.join("nested");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("file.txt"), "inside\n").unwrap();

        let snapshot = workspace_git_snapshot(&nested).into_managed().unwrap();
        assert!(snapshot.contains_key("file.txt"), "{snapshot:?}");
        assert!(
            !snapshot.keys().any(|path| path.starts_with('/')),
            "{snapshot:?}"
        );
    }

    #[test]
    fn rename_and_non_ascii_paths_are_parsed_without_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);
        fs::write(root.join("旧名.txt"), "old\n").unwrap();
        git(&root, &["add", "旧名.txt"]);
        git(
            &root,
            &[
                "-c",
                "user.name=CommandAgent Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-q",
                "-m",
                "add non-ascii",
            ],
        );
        git(&root, &["mv", "旧名.txt", "新名 with space.txt"]);

        let snapshot = workspace_git_snapshot(&root).into_managed().unwrap();
        assert!(snapshot.contains_key("新名 with space.txt"), "{snapshot:?}");
        assert!(!snapshot.contains_key("旧名.txt"), "{snapshot:?}");
    }
}
