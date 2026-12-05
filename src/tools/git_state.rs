use std::collections::BTreeMap;
use std::io::Read;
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
    if output.kind != BoundedProcessOutcomeKind::Exited {
        return Err(format!("git inspection ended with {:?}", output.kind));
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

/// A bounded, workspace-relative view of a Git workspace's dirty and untracked
/// entries. Issue #1264 uses it to tell whether a run changed the workspace.
#[derive(Debug)]
pub(crate) enum WorkspaceGitSnapshot {
    Managed(BTreeMap<String, String>),
    Unmanaged,
    Unavailable,
}

impl WorkspaceGitSnapshot {
    pub(crate) fn into_managed(self) -> Option<BTreeMap<String, String>> {
        match self {
            Self::Managed(entries) => Some(entries),
            Self::Unmanaged | Self::Unavailable => None,
        }
    }
}

/// Inspect `git status` without printing anything or aborting on a non-Git
/// workspace. Each dirty or untracked path maps to a bounded fingerprint
/// (status plus a capped content digest) so an untouched pre-existing change
/// can be distinguished from one the run modified.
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
    let output = match run_git(
        root,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--",
            ".",
        ],
    ) {
        Ok(output) if output.success => output,
        _ => return WorkspaceGitSnapshot::Unavailable,
    };
    let mut entries = BTreeMap::new();
    let mut tokens = output.stdout.split('\0');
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
        let absolute = top_absolute.join(path);
        entries.insert(relative, fingerprint_entry(status, &absolute));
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

fn fingerprint_entry(status: &str, path: &Path) -> String {
    let mut fingerprint = status.trim_end().to_string();
    fingerprint.push('|');
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            fingerprint.push_str("link:");
            if let Ok(target) = std::fs::read_link(path) {
                fingerprint.push_str(&target.to_string_lossy());
            }
        }
        Ok(meta) if meta.is_file() => {
            fingerprint.push_str("file:");
            fingerprint.push_str(&meta.len().to_string());
            fingerprint.push(':');
            fingerprint.push_str(&bounded_content_digest(path));
        }
        Ok(meta) if meta.is_dir() => fingerprint.push_str("dir"),
        Ok(_) => fingerprint.push_str("special"),
        Err(_) => fingerprint.push_str("missing"),
    }
    fingerprint
}

fn bounded_content_digest(path: &Path) -> String {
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
}
