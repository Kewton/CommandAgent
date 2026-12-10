//! Issue #1325: the set of paths Git tracks at a run's start commit, and the
//! fallback marker table for workspaces where Git cannot answer.
//!
//! `begin_run` reads `git ls-tree` once, at the start of a run session, and
//! stores the answer process-wide under the canonical workspace root. The
//! workspace policy asks [`component_is_visible`] about a build-output
//! component (`target`, `node_modules`, `coverage`, `.next`): the component is
//! visible only when the path through it is tracked at the start commit.
//! Symlink entries (mode 120000) never count: walkers follow symlinks, so a
//! tracked `src/target -> ../.git` would otherwise expose hidden content
//! (Issue #1325 review B2). For the same reason, a hidden-name component that
//! is itself a symlink, or that cannot be lstat'ed, stays hidden under both the
//! tracked and the marker rule (Issue #1325 review r2).
//!
//! Without a snapshot the answer is `false`, so the policy stays fail-closed
//! (the component name alone hides the path). When the workspace is not a Git
//! repository, Git is missing, `HEAD` is absent, or the answer is too large,
//! the marker table applies instead: `target` next to `Cargo.toml`,
//! `pom.xml`, or `build.sbt`; `node_modules`, `coverage`, and `.next` next to
//! `package.json`. Engine-private and cache components are always hidden and
//! never reach that table.
//!
//! Nothing a model does during a run changes the set: only `begin_run` reads
//! it, so the index (`git add`) is never consulted.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::bounded_process::{self, BoundedProcessOutcomeKind};

/// The same bound as the other read-only Git inspection (`git_state.rs`).
const GIT_TIMEOUT: Duration = Duration::from_secs(3);
/// Above these limits the tree is not used and the marker table decides, so a
/// repository that tracks a very large `node_modules/` or `target/` never
/// makes every hidden name visible and the walkers' own bounds still hold.
const TREE_BYTE_CAP: u64 = 8 * 1024 * 1024;
const TREE_ENTRY_CAP: usize = 100_000;

/// Components that stay hidden whatever Git tracks and whatever markers exist.
const ALWAYS_HIDDEN: [&str; 5] = [".git", ".commandagent", ".anvil", "__pycache__", ".cache"];

#[derive(Debug)]
enum RunTree {
    /// Tracked paths at the start commit, sorted so a directory prefix can be
    /// answered with a binary search. Ordinary files and submodule gitlinks
    /// only; symlink entries are excluded.
    Tracked(Vec<PathBuf>),
    /// Not a Git workspace, Git missing, `HEAD` absent, or an oversized answer.
    GitUnavailable,
}

static RUN_TREES: OnceLock<Mutex<HashMap<PathBuf, Arc<RunTree>>>> = OnceLock::new();

fn run_trees() -> &'static Mutex<HashMap<PathBuf, Arc<RunTree>>> {
    RUN_TREES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock_run_trees() -> std::sync::MutexGuard<'static, HashMap<PathBuf, Arc<RunTree>>> {
    run_trees()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn normalized_root(root: &Path) -> PathBuf {
    root.canonicalize().unwrap_or_else(|_| root.to_path_buf())
}

/// Freeze the tracked-path set for the run that starts at `root`.
///
/// Called once by the session entry point before any tool runs. A second call
/// replaces the previous answer for the same root.
pub fn begin_run(root: &Path) {
    let key = normalized_root(root);
    let tree = Arc::new(read_tree(&key));
    lock_run_trees().insert(key, tree);
}

/// Whether a blocked build-output component may be visible at `relative`.
///
/// `relative` is the workspace-relative path through the component (for
/// `a/target/b.rs` that is `a/target`). The answer is `false` for
/// engine-private and cache components, `false` when the component itself is a
/// symlink or cannot be lstat'ed, `false` without a snapshot, and otherwise the
/// tracked-prefix or marker-table answer.
pub(crate) fn component_is_visible(root: &Path, relative: &Path, component: &str) -> bool {
    if ALWAYS_HIDDEN.contains(&component) {
        return false;
    }
    // Issue #1325 review r2: a hidden name is never visible through a symlink,
    // whichever rule would allow it. Walkers follow symlinks, so
    // `plain/target -> ../.git` (marker path) or a tracked `src/target`
    // replaced by a symlink in the working tree (Git path) would otherwise
    // expose hidden content. lstat sees the link itself; a component that
    // cannot be inspected stays hidden (fail-closed).
    match std::fs::symlink_metadata(root.join(relative)) {
        Ok(metadata) if !metadata.file_type().is_symlink() => {}
        _ => return false,
    }
    let Some(tree) = snapshot_for(root) else {
        return false;
    };
    match tree.as_ref() {
        RunTree::Tracked(paths) => tracked_prefix(paths, relative),
        RunTree::GitUnavailable => !marker_hides(root, relative, component),
    }
}

fn snapshot_for(root: &Path) -> Option<Arc<RunTree>> {
    {
        let trees = lock_run_trees();
        if let Some(tree) = trees.get(root) {
            return Some(tree.clone());
        }
    }
    let canonical = root.canonicalize().ok()?;
    lock_run_trees().get(&canonical).cloned()
}

fn read_tree(root: &Path) -> RunTree {
    match git_tracked_paths(root) {
        Some(paths) => RunTree::Tracked(paths),
        None => RunTree::GitUnavailable,
    }
}

/// One bounded `git ls-tree` over the start commit. The output goes to a
/// temporary file so a large tree cannot block on a full pipe, and the file's
/// size is checked before it is read.
fn git_tracked_paths(root: &Path) -> Option<Vec<PathBuf>> {
    let output_file = tempfile::tempfile().ok()?;
    let mut reader = output_file.try_clone().ok()?;
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(root)
        .args([
            "--no-optional-locks",
            "ls-tree",
            "-r",
            "-z",
            "HEAD",
            "--",
            ".",
        ])
        .stdout(Stdio::from(output_file))
        .stderr(Stdio::null());
    let outcome = bounded_process::run_with_timeout(&mut command, GIT_TIMEOUT).ok()?;
    if outcome.kind != BoundedProcessOutcomeKind::Exited || !outcome.success() {
        return None;
    }
    if reader.metadata().ok()?.len() > TREE_BYTE_CAP {
        return None;
    }
    reader.seek(SeekFrom::Start(0)).ok()?;
    let mut bytes = Vec::new();
    reader.take(TREE_BYTE_CAP).read_to_end(&mut bytes).ok()?;
    let entry_count = bytes
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .count();
    if entry_count > TREE_ENTRY_CAP {
        return None;
    }
    let mut paths = Vec::new();
    for record in bytes
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
    {
        // `<mode> SP <type> SP <object> TAB <path>`; with `-z` the path is raw.
        let Some(tab) = record.iter().position(|byte| *byte == b'\t') else {
            continue;
        };
        let meta = &record[..tab];
        let path = &record[tab + 1..];
        let mode = meta.split(|byte| *byte == b' ').next().unwrap_or_default();
        // Issue #1325 review B2: a symlink entry (mode 120000) must not make a
        // hidden name visible. Walkers follow symlinks, so a tracked
        // `src/target -> ../.git` would expose metadata. Only ordinary files
        // (100644, 100755) and submodule gitlinks (160000) mark a path tracked.
        if !matches!(mode, b"100644" | b"100755" | b"160000") {
            continue;
        }
        if path.is_empty() {
            continue;
        }
        paths.push(PathBuf::from(String::from_utf8_lossy(path).as_ref()));
    }
    paths.sort();
    paths.dedup();
    Some(paths)
}

/// A directory counts as tracked when at least one tracked path is at or below
/// it; a tracked file counts as itself. The sorted list groups every path that
/// starts with `relative` together, so one prefix probe answers both cases.
fn tracked_prefix(paths: &[PathBuf], relative: &Path) -> bool {
    let first = paths.partition_point(|path| path.as_path() < relative);
    paths
        .get(first)
        .is_some_and(|path| path.starts_with(relative))
}

fn marker_hides(root: &Path, relative: &Path, component: &str) -> bool {
    let markers: &[&str] = match component {
        "target" => &["Cargo.toml", "pom.xml", "build.sbt"],
        "node_modules" | "coverage" | ".next" => &["package.json"],
        // No marker rule means the conservative answer: hidden.
        _ => return true,
    };
    let parent = relative.parent().unwrap_or_else(|| Path::new(""));
    markers
        .iter()
        .any(|marker| root.join(parent).join(marker).is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    fn git(root: &Path, arguments: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(arguments)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {arguments:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn commit(root: &Path, paths: &[&str], message: &str) {
        let mut add = vec!["add", "--"];
        add.extend_from_slice(paths);
        git(root, &add);
        git(
            root,
            &[
                "-c",
                "user.name=CommandAgent Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                message,
            ],
        );
    }

    fn write(root: &Path, relative: &str, content: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn tracked_prefix_answers_files_and_directories() {
        let paths = vec![
            PathBuf::from("src/main.rs"),
            PathBuf::from("src/target"),
            PathBuf::from("src/target/mod.rs"),
            PathBuf::from("src/target_notes.md"),
        ];
        for (relative, tracked) in [
            ("src", true),
            ("src/target", true),
            ("src/target/mod.rs", true),
            ("src/target_notes.md", true),
            ("src/target/missing.rs", false),
            ("src/tar", false),
            ("target", false),
            ("src/target_notes.md/child", false),
        ] {
            assert_eq!(
                tracked_prefix(&paths, Path::new(relative)),
                tracked,
                "{relative}"
            );
        }
    }

    #[test]
    fn a_snapshot_is_read_from_the_start_commit_and_not_the_index() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        git(&root, &["init", "-q"]);
        write(&root, "Cargo.toml", "[package]\nname = \"demo\"\n");
        write(&root, "src/target/mod.rs", "pub fn a() {}\n");
        write(&root, "target/untracked.txt", "generated\n");
        commit(&root, &["Cargo.toml", "src/target/mod.rs"], "initial");

        begin_run(&root);
        assert!(component_is_visible(
            &root,
            Path::new("src/target"),
            "target"
        ));
        assert!(component_is_visible(
            &root,
            Path::new("src/target/mod.rs"),
            "target"
        ));
        assert!(!component_is_visible(&root, Path::new("target"), "target"));

        git(&root, &["add", "target/untracked.txt"]);
        assert!(!component_is_visible(&root, Path::new("target"), "target"));

        commit(&root, &["target/untracked.txt"], "commit during the run");
        assert!(!component_is_visible(
            &root,
            Path::new("target/untracked.txt"),
            "target"
        ));

        begin_run(&root);
        assert!(component_is_visible(
            &root,
            Path::new("target/untracked.txt"),
            "target"
        ));
    }

    #[test]
    fn without_a_snapshot_the_answer_is_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        write(&root, "src/target/mod.rs", "pub fn a() {}\n");

        assert!(!component_is_visible(
            &root,
            Path::new("src/target"),
            "target"
        ));
    }

    #[test]
    fn marker_table_applies_when_git_cannot_answer() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        begin_run(&root);

        write(&root, "plain/target/x.rs", "x\n");
        assert!(component_is_visible(
            &root,
            Path::new("plain/target"),
            "target"
        ));

        for marker in ["Cargo.toml", "pom.xml", "build.sbt"] {
            let project = format!("rust-{}", marker.replace('.', "-"));
            write(&root, &format!("{project}/{marker}"), "marker\n");
            write(&root, &format!("{project}/target/x"), "x\n");
            assert!(
                !component_is_visible(&root, Path::new(&format!("{project}/target")), "target"),
                "{marker}"
            );
        }

        write(&root, "plain-node/node_modules/pkg/index.js", "x\n");
        assert!(component_is_visible(
            &root,
            Path::new("plain-node/node_modules"),
            "node_modules"
        ));
        write(&root, "web/package.json", "{}\n");
        write(&root, "web/node_modules/pkg/index.js", "x\n");
        assert!(!component_is_visible(
            &root,
            Path::new("web/node_modules"),
            "node_modules"
        ));
        write(&root, "web/coverage/lcov.info", "x\n");
        assert!(!component_is_visible(
            &root,
            Path::new("web/coverage"),
            "coverage"
        ));
        write(&root, "web/.next/build.js", "x\n");
        assert!(!component_is_visible(
            &root,
            Path::new("web/.next"),
            ".next"
        ));

        for component in ALWAYS_HIDDEN {
            assert!(
                !component_is_visible(&root, Path::new("pkg").join(component).as_path(), component),
                "{component}"
            );
        }
    }
}
