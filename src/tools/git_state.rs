use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::bounded_process::{self, BoundedProcessOutcomeKind};

const GIT_TIMEOUT: Duration = Duration::from_secs(3);
pub const DIRTY_WARNING: &str = "warning: workspace has uncommitted Git changes before the run; the exit report will include pre-existing changes";
pub const UNMANAGED_WARNING: &str =
    "warning: workspace is not Git-managed; CommandAgent cannot report workspace changes at exit";
pub const EXIT_REPORT_HEADING: &str = "Workspace Git changes at exit:";

#[derive(Debug)]
enum Inspection {
    Managed(Status),
    Unmanaged,
    Unavailable(String),
}

#[derive(Debug, Default)]
struct Status {
    dirty: bool,
    tracked_changes: bool,
    untracked: Vec<String>,
}

pub(crate) struct RunReporter {
    root: PathBuf,
}

impl RunReporter {
    pub(crate) fn start(root: &Path) -> Self {
        match inspect(root) {
            Inspection::Managed(status) if status.dirty => eprintln!("{DIRTY_WARNING}"),
            Inspection::Managed(_) => {}
            Inspection::Unmanaged => eprintln!("{UNMANAGED_WARNING}"),
            Inspection::Unavailable(reason) => {
                eprintln!("warning: workspace Git state could not be inspected: {reason}")
            }
        }
        Self {
            root: root.to_path_buf(),
        }
    }
}

impl Drop for RunReporter {
    fn drop(&mut self) {
        if let Some(report) = render_exit_report(&self.root) {
            eprintln!("{report}");
        }
    }
}

fn inspect(root: &Path) -> Inspection {
    let inside = match run_git(root, &["rev-parse", "--is-inside-work-tree"]) {
        Ok(output) if output.success => output,
        Ok(output) if output.stderr.contains("not a git repository") => {
            return Inspection::Unmanaged;
        }
        Ok(output) => {
            return Inspection::Unavailable(nonempty_error(&output));
        }
        Err(error) => return Inspection::Unavailable(error),
    };
    if inside.stdout.trim() != "true" {
        return Inspection::Unmanaged;
    }
    let scope = change_scope();
    let mut arguments = vec![
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--",
    ];
    arguments.extend(scope.iter().map(String::as_str));
    match run_git(root, &arguments) {
        Ok(output) if output.success => Inspection::Managed(parse_status(&output.stdout)),
        Ok(output) => Inspection::Unavailable(nonempty_error(&output)),
        Err(error) => Inspection::Unavailable(error),
    }
}

/// Pathspecs that scope the workspace change report to the user's files.
///
/// CommandAgent creates its own runtime state inside the workspace — including
/// `.commandagent/lock`, which `workspace_lock::acquire` writes before this
/// inspection runs. Excluding the tool's state keeps a genuinely clean
/// workspace from warning about changes CommandAgent itself produced, while a
/// user's real uncommitted changes still report.
fn change_scope() -> Vec<String> {
    vec![
        ".".to_string(),
        format!(":(exclude){}", crate::runtime_paths::WORKSPACE_DIR),
        format!(":(exclude){}", crate::runtime_paths::LEGACY_WORKSPACE_DIR),
    ]
}

fn render_exit_report(root: &Path) -> Option<String> {
    let Inspection::Managed(status) = inspect(root) else {
        return None;
    };
    if !status.dirty {
        return None;
    }

    let mut lines = vec![EXIT_REPORT_HEADING.to_string()];
    if status.tracked_changes {
        let stat = diff_stat(root);
        lines.push("Tracked/staged diff stat:".to_string());
        if stat.is_empty() {
            lines.push(
                "  (tracked changes reported by git status; diff stat unavailable)".to_string(),
            );
        } else {
            lines.extend(stat.lines().map(|line| format!("  {line}")));
        }
    }
    if !status.untracked.is_empty() {
        lines.push("Untracked files:".to_string());
        lines.extend(status.untracked.iter().map(|path| format!("  - {path}")));
    }
    Some(lines.join("\n"))
}

fn diff_stat(root: &Path) -> String {
    let has_head =
        run_git(root, &["rev-parse", "--verify", "HEAD"]).is_ok_and(|output| output.success);
    let prefixes: &[&[&str]] = if has_head {
        &[&["diff", "--stat", "HEAD"]]
    } else {
        &[&["diff", "--stat"], &["diff", "--cached", "--stat"]]
    };
    let scope = change_scope();
    prefixes
        .iter()
        .filter_map(|prefix| {
            let mut arguments = prefix.to_vec();
            arguments.push("--");
            arguments.extend(scope.iter().map(String::as_str));
            run_git(root, &arguments).ok()
        })
        .filter(|output| output.success)
        .map(|output| output.stdout.trim().to_string())
        .filter(|output| !output.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn parse_status(output: &str) -> Status {
    let entries = output
        .split('\0')
        .filter(|entry| !entry.is_empty())
        .collect::<Vec<_>>();
    let untracked = entries
        .iter()
        .filter_map(|entry| entry.strip_prefix("?? ").map(ToOwned::to_owned))
        .collect::<Vec<_>>();
    Status {
        dirty: !entries.is_empty(),
        tracked_changes: entries.iter().any(|entry| !entry.starts_with("?? ")),
        untracked,
    }
}

struct GitOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

fn run_git(root: &Path, arguments: &[&str]) -> Result<GitOutput, String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(root).args(arguments);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let output = bounded_process::run_with_timeout(&mut command, GIT_TIMEOUT)
        .map_err(|error| format!("failed to launch git: {error}"))?;
    git_output_from_inspection(arguments, output)
}

fn git_output_from_inspection(
    arguments: &[&str],
    output: bounded_process::BoundedProcessOutput,
) -> Result<GitOutput, String> {
    if output.kind != BoundedProcessOutcomeKind::Exited {
        return Err(format!("git inspection ended with {:?}", output.kind));
    }
    if output.stdout_dropped_bytes > 0 {
        return Err(format!(
            "git {:?} output exceeded the capture limit",
            arguments
        ));
    }
    Ok(GitOutput {
        success: output.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn nonempty_error(output: &GitOutput) -> String {
    let message = output.stderr.trim();
    if message.is_empty() {
        "git command failed without diagnostic output".to_string()
    } else {
        crate::eval_events::body_snippet(message)
    }
}

/// One dirty or untracked entry as `git status` reports it, with a path
/// normalized to the workspace root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceStatusEntry {
    pub(crate) status: String,
    pub(crate) path: String,
}

/// A bounded, workspace-relative view of a Git workspace's dirty and untracked
/// entries. Issue #1264 uses it to tell whether a run changed the workspace.
#[derive(Debug)]
pub(crate) enum WorkspaceGitSnapshot {
    Managed(Vec<WorkspaceStatusEntry>),
    Unmanaged,
    Unavailable,
}

/// `git status` writes to this many bytes at most. Beyond it the workspace is
/// left uninspected rather than compared from a partial view.
const STATUS_OUTPUT_BYTE_CAP: u64 = 8 * 1024 * 1024;
const STATUS_ENTRY_CAP: usize = 100_000;

/// Inspect `git status` without printing anything, aborting on a non-Git
/// workspace, or blocking on a pipe. The child's stdout goes to a temporary
/// file, so a status larger than the OS pipe capacity still finishes inside the
/// 3-second bound instead of deadlocking the wait.
pub(crate) fn workspace_git_snapshot(root: &Path) -> WorkspaceGitSnapshot {
    let inside = match run_git(root, &["rev-parse", "--is-inside-work-tree"]) {
        Ok(output) if output.success => output,
        Ok(_) => return WorkspaceGitSnapshot::Unmanaged,
        Err(_) => return WorkspaceGitSnapshot::Unavailable,
    };
    if inside.stdout.trim() != "true" {
        return WorkspaceGitSnapshot::Unmanaged;
    }
    let top = match run_git(root, &["rev-parse", "--show-toplevel"]) {
        Ok(output) if output.success => output.stdout.trim().to_string(),
        _ => return WorkspaceGitSnapshot::Unavailable,
    };
    if top.is_empty() {
        return WorkspaceGitSnapshot::Unavailable;
    }
    let top_path = PathBuf::from(top);
    let top_absolute = top_path.canonicalize().unwrap_or(top_path);
    let root_absolute = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let Ok(prefix) = root_absolute.strip_prefix(&top_absolute) else {
        return WorkspaceGitSnapshot::Unavailable;
    };
    let prefix = prefix.to_path_buf();

    let output_file = match tempfile::tempfile() {
        Ok(file) => file,
        Err(_) => return WorkspaceGitSnapshot::Unavailable,
    };
    let Ok(mut reader) = output_file.try_clone() else {
        return WorkspaceGitSnapshot::Unavailable;
    };
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(root)
        .args(["--no-optional-locks", "status", "--porcelain=v1", "-z"])
        .args(["--untracked-files=all", "--"])
        .arg(".")
        .stdout(Stdio::from(output_file))
        .stderr(Stdio::null());
    let outcome = match bounded_process::run_with_timeout(&mut command, GIT_TIMEOUT) {
        Ok(outcome) => outcome,
        Err(_) => return WorkspaceGitSnapshot::Unavailable,
    };
    if outcome.kind != BoundedProcessOutcomeKind::Exited || !outcome.success() {
        return WorkspaceGitSnapshot::Unavailable;
    }
    if reader.seek(SeekFrom::Start(0)).is_err() {
        return WorkspaceGitSnapshot::Unavailable;
    }
    let oversized = match reader.metadata() {
        Ok(meta) => meta.len() > STATUS_OUTPUT_BYTE_CAP,
        Err(_) => true,
    };
    if oversized {
        return WorkspaceGitSnapshot::Unavailable;
    }
    let mut bytes = Vec::new();
    if reader
        .take(STATUS_OUTPUT_BYTE_CAP + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > STATUS_OUTPUT_BYTE_CAP
    {
        return WorkspaceGitSnapshot::Unavailable;
    }
    let text = String::from_utf8_lossy(&bytes);

    let mut entries = Vec::new();
    let mut tokens = text.split('\0');
    while let Some(token) = tokens.next() {
        if token.len() < 4 {
            continue;
        }
        let (status, rest) = token.split_at(2);
        let path = rest.strip_prefix(' ').unwrap_or(rest);
        if status.contains('R') || status.contains('C') {
            // Rename/copy entries carry a second NUL-terminated path.
            tokens.next();
        }
        let Some(relative) = workspace_relative_path(path, &prefix) else {
            continue;
        };
        entries.push(WorkspaceStatusEntry {
            status: status.trim_end().to_string(),
            path: relative,
        });
        if entries.len() > STATUS_ENTRY_CAP {
            return WorkspaceGitSnapshot::Unavailable;
        }
    }
    WorkspaceGitSnapshot::Managed(entries)
}

fn workspace_relative_path(path: &str, prefix: &Path) -> Option<String> {
    let path = Path::new(path);
    let relative = if prefix.as_os_str().is_empty() {
        path
    } else {
        path.strip_prefix(prefix).ok()?
    };
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn git(root: &Path, arguments: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(arguments)
            .status()
            .unwrap();
        assert!(status.success(), "git {arguments:?}");
    }

    #[test]
    fn unmanaged_workspace_has_an_explicit_warning() {
        let root = tempfile::tempdir().unwrap();
        assert!(matches!(inspect(root.path()), Inspection::Unmanaged));
    }

    #[test]
    fn dirty_workspace_reports_tracked_stat_and_untracked_files() {
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "-q"]);
        fs::write(root.path().join("tracked.txt"), "before\n").unwrap();
        git(root.path(), &["add", "tracked.txt"]);
        git(
            root.path(),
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
        fs::write(root.path().join("tracked.txt"), "after\n").unwrap();
        fs::write(root.path().join("new.txt"), "new\n").unwrap();

        let inspection = inspect(root.path());
        let Inspection::Managed(status) = inspection else {
            panic!("expected managed workspace, got {inspection:?}");
        };
        assert!(status.dirty);
        assert!(status.tracked_changes);
        assert_eq!(status.untracked, ["new.txt"]);

        let report = render_exit_report(root.path()).unwrap();
        assert!(report.contains(EXIT_REPORT_HEADING), "{report}");
        assert!(report.contains("tracked.txt"), "{report}");
        assert!(report.contains("Untracked files:\n  - new.txt"), "{report}");
    }

    #[test]
    fn commandagent_runtime_state_is_not_a_workspace_change() {
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "-q"]);
        fs::write(root.path().join("tracked.txt"), "committed\n").unwrap();
        git(root.path(), &["add", "tracked.txt"]);
        git(
            root.path(),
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
        fs::create_dir_all(root.path().join(".commandagent/runs/run-1")).unwrap();
        fs::write(root.path().join(".commandagent/lock"), "{}\n").unwrap();
        fs::write(
            root.path().join(".commandagent/runs/run-1/events.jsonl"),
            "",
        )
        .unwrap();

        let Inspection::Managed(status) = inspect(root.path()) else {
            panic!("expected managed workspace");
        };
        assert!(
            !status.dirty,
            "the tool's own runtime state must not count as a change"
        );
        assert!(render_exit_report(root.path()).is_none());

        fs::write(root.path().join("user-note.txt"), "mine\n").unwrap();
        let Inspection::Managed(status) = inspect(root.path()) else {
            panic!("expected managed workspace");
        };
        assert!(status.dirty, "a real user change must still report");
        assert_eq!(status.untracked, ["user-note.txt"]);
    }

    fn inspection_output(
        stdout: &[u8],
        stdout_dropped_bytes: u64,
    ) -> bounded_process::BoundedProcessOutput {
        let status = Command::new("sh").arg("-c").arg("exit 0").status().unwrap();
        bounded_process::BoundedProcessOutput {
            kind: BoundedProcessOutcomeKind::Exited,
            status: Some(status),
            stdout: stdout.to_vec(),
            stderr: Vec::new(),
            elapsed: Duration::ZERO,
            stdout_dropped_bytes,
            stderr_dropped_bytes: 0,
            stdout_seam: None,
            stderr_seam: None,
        }
    }

    #[test]
    fn git_output_is_error_when_stdout_dropped_bytes() {
        let complete = inspection_output(b"true\n", 0);
        let output = git_output_from_inspection(&["status"], complete).unwrap();
        assert!(output.success);
        assert_eq!(output.stdout, "true\n");

        let dropped = inspection_output(b"true\n", 1);
        assert!(git_output_from_inspection(&["status"], dropped).is_err());
    }
}
