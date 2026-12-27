//! The single host-write gate for CommandAgent's own workspace mutations.
//!
//! Model tools check `allow_policy` on their own paths. This leaf applies the
//! same policy decision to host-side writes, copies, removals, chmods and
//! dependency installs. The policy is thread-local and a newly spawned thread
//! has the legacy permissive default, so host mutations remain on the run or
//! dispatch thread.
//!
//! Only a workspace path whose first normalized component under the *current*
//! `workspace_root` is `.commandagent` or `.anvil` is a writable record path.
//! Nested workspaces (for example an automatic Recovery treatment workspace
//! under the outer `.commandagent/recovery-treatments/...`) are judged from
//! their own `workspace_root`, never from an ancestor's path text.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use serde_json::json;

use super::allow_policy::{HostWritePermission, host_write_permission};

pub(crate) const HOST_WRITE_SUPPRESSED: &str = "host_write_suppressed";
pub(crate) const REFUSAL_PREFIX: &str = "host write refused by --allow ";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MutationOutcome {
    Applied,
    NoOp,
    Refused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Operation {
    Write,
    Copy,
    Remove,
    Chmod,
    Install,
}

impl Operation {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Write => "write",
            Self::Copy => "copy",
            Self::Remove => "remove",
            Self::Chmod => "chmod",
            Self::Install => "install",
        }
    }
}

#[derive(Debug, Clone)]
struct SuppressedWrite {
    root: PathBuf,
    events_path: Option<PathBuf>,
    path: String,
    operation: Operation,
    scope: String,
    chmod_before: Option<std::fs::Permissions>,
}

type EmittedRefusalKey = (Option<PathBuf>, PathBuf, String, &'static str);

thread_local! {
    static TEST_EVENTS_PATH: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    static EMITTED: RefCell<BTreeSet<EmittedRefusalKey>> = const { RefCell::new(BTreeSet::new()) };
    static SUPPRESSED: RefCell<Vec<SuppressedWrite>> = const { RefCell::new(Vec::new()) };
}

/// Test-only override for direct unit calls that do not run under the CLI
/// session scope. Production reads `run_exit::current_events_path()`.
#[cfg(test)]
pub(crate) struct TestEventsGuard {
    previous: Option<PathBuf>,
}

#[cfg(test)]
impl TestEventsGuard {
    pub(crate) fn enter(path: &Path) -> Self {
        let previous = TEST_EVENTS_PATH.with(|slot| slot.replace(Some(path.to_path_buf())));
        Self { previous }
    }
}

#[cfg(test)]
impl Drop for TestEventsGuard {
    fn drop(&mut self) {
        TEST_EVENTS_PATH.with(|slot| {
            *slot.borrow_mut() = self.previous.take();
        });
    }
}

#[cfg(test)]
pub(crate) fn reset_for_tests() {
    clear_dispatch_state();
}

/// Start a new confirmed dispatch on this event stream. Dedupe and attribution
/// state are per dispatch so a `/directive` continuation reusing the same
/// events file emits its own refusal event.
pub(crate) fn clear_dispatch_state() {
    EMITTED.with(|set| set.borrow_mut().clear());
    SUPPRESSED.with(|list| list.borrow_mut().clear());
}

fn active_events_path() -> Option<PathBuf> {
    let test_path = TEST_EVENTS_PATH.with(|slot| slot.borrow().clone());
    test_path.or_else(crate::tui::repl::run_exit::current_events_path)
}

enum Placement {
    Record,
    Workspace { root: PathBuf, relative: String },
    Outside,
}

fn normalize_relative(raw: &Path) -> Option<PathBuf> {
    let mut parts = Vec::new();
    for component in raw.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => parts.push(part.to_os_string()),
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    let mut out = PathBuf::new();
    for part in parts {
        out.push(part);
    }
    Some(out)
}

fn resolved_record_path(canonical_root: &Path, canonical_record: &Path, relative: &Path) -> bool {
    let mut current = canonical_root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            return false;
        };
        let next = current.join(part);
        match std::fs::symlink_metadata(&next) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                match std::fs::canonicalize(&next) {
                    Ok(resolved) => current = resolved,
                    Err(_) => return false,
                }
            }
            Ok(_) => current = next,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => current = next,
            Err(_) => return false,
        }
    }
    current == canonical_root || current.starts_with(canonical_record)
}

fn classify(root: &Path, target: &Path) -> Placement {
    let Ok(canonical_root) = std::fs::canonicalize(root) else {
        return Placement::Outside;
    };
    let raw_relative = if target.is_absolute() {
        match target
            .strip_prefix(root)
            .or_else(|_| target.strip_prefix(&canonical_root))
        {
            Ok(relative) => relative.to_path_buf(),
            Err(_) => return Placement::Outside,
        }
    } else {
        target.to_path_buf()
    };
    let Some(relative) = normalize_relative(&raw_relative) else {
        return Placement::Outside;
    };
    let Some(first) = relative
        .components()
        .next()
        .and_then(|component| match component {
            Component::Normal(part) => part.to_str(),
            _ => None,
        })
    else {
        return Placement::Workspace {
            root: canonical_root,
            relative: String::new(),
        };
    };
    if matches!(first, ".commandagent" | ".anvil") {
        let canonical_record = canonical_root.join(first);
        if resolved_record_path(&canonical_root, &canonical_record, &relative) {
            return Placement::Record;
        }
    }
    Placement::Workspace {
        root: canonical_root,
        relative: relative.to_string_lossy().replace('\\', "/"),
    }
}

struct Refusal {
    root: PathBuf,
    events_path: Option<PathBuf>,
    path: String,
    operation: Operation,
    scope: String,
    trigger: &'static str,
    chmod_before: Option<std::fs::Permissions>,
}

impl Refusal {
    fn record(self) -> String {
        let events_path = self.events_path.clone();
        let emitted_key = (
            events_path.clone(),
            self.root.clone(),
            self.path.clone(),
            self.trigger,
        );
        let newly_emitted = EMITTED.with(|set| set.borrow_mut().insert(emitted_key));
        SUPPRESSED.with(|list| {
            list.borrow_mut().push(SuppressedWrite {
                root: self.root.clone(),
                events_path: events_path.clone(),
                path: self.path.clone(),
                operation: self.operation,
                scope: self.scope.clone(),
                chmod_before: self.chmod_before,
            });
        });
        if newly_emitted {
            crate::eval_events::emit(
                events_path.as_deref(),
                json!({
                    "event": HOST_WRITE_SUPPRESSED,
                    "operation": self.operation.as_str(),
                    "path": self.path,
                    "trigger": self.trigger,
                    "allow_scope": self.scope,
                }),
            );
        }
        refusal_text(&self.scope).to_string()
    }
}

fn refusal_text(scope: &str) -> String {
    format!("{REFUSAL_PREFIX}{scope}: write is not granted")
}

pub(crate) fn last_refusal_reason(workspace_root: &Path) -> Option<String> {
    let canonical_root =
        std::fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    SUPPRESSED.with(|list| {
        list.borrow()
            .iter()
            .rev()
            .find(|entry| entry.root == canonical_root)
            .map(|entry| refusal_text(&entry.scope))
    })
}

fn refusal(
    root: &Path,
    target: &Path,
    operation: Operation,
    trigger: &'static str,
) -> Option<Refusal> {
    let (canonical_root, relative) = match classify(root, target) {
        Placement::Workspace { root, relative } => (root, relative),
        Placement::Record | Placement::Outside => return None,
    };
    match host_write_permission() {
        HostWritePermission::Allowed => None,
        HostWritePermission::Refused { scope } => Some(Refusal {
            root: canonical_root,
            events_path: active_events_path(),
            path: relative,
            operation,
            scope,
            trigger,
            chmod_before: None,
        }),
    }
}

pub(crate) fn host_writes_refused() -> bool {
    matches!(host_write_permission(), HostWritePermission::Refused { .. })
}

fn same_bytes(left: &Path, right: &Path) -> bool {
    match (std::fs::read(left), std::fs::read(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn same_permissions(left: &Path, right: &Path) -> bool {
    match (
        std::fs::symlink_metadata(left),
        std::fs::symlink_metadata(right),
    ) {
        (Ok(left), Ok(right)) => left.permissions() == right.permissions(),
        _ => false,
    }
}

/// Check one would-be mutation without changing anything. Returns `true` when
/// the mutation is allowed or is already satisfied under a refusal (a
/// byte-identical, mode-identical no-op emits no event). Otherwise the refusal
/// event is emitted once per root/path/trigger and `false` is returned.
pub(crate) fn permit_unless(
    root: &Path,
    target: &Path,
    operation: Operation,
    trigger: &'static str,
    already_satisfied: bool,
) -> bool {
    let Some(refusal) = refusal(root, target, operation, trigger) else {
        return true;
    };
    if already_satisfied {
        return true;
    }
    refusal.record();
    false
}

/// Write `content` to `path` unless the policy refuses workspace writes. On
/// refusal, a byte-identical existing file is a no-op (no write, no event); the
/// existing file is otherwise left untouched with one event. `Applied` means a
/// write happened; `NoOp` and `Refused` both return `false` from `write_file`.
/// When allowed, the write is performed exactly as before.
pub(crate) fn write_file_status(
    root: &Path,
    path: &Path,
    content: &[u8],
    trigger: &'static str,
) -> anyhow::Result<MutationOutcome> {
    if let Some(refusal) = refusal(root, path, Operation::Write, trigger) {
        if std::fs::read(path).ok().as_deref() == Some(content) {
            return Ok(MutationOutcome::NoOp);
        }
        refusal.record();
        return Ok(MutationOutcome::Refused);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, content)?;
    Ok(MutationOutcome::Applied)
}

pub(crate) fn write_file(
    root: &Path,
    path: &Path,
    content: &[u8],
    trigger: &'static str,
) -> anyhow::Result<bool> {
    Ok(write_file_status(root, path, content, trigger)? == MutationOutcome::Applied)
}

/// Copy `source` to `destination` through `copy` unless the policy refuses.
/// On refusal, a destination whose bytes and permissions already match the
/// source is a no-op with no event; otherwise the destination is left untouched
/// with one event. `Applied` means the copy ran; when allowed the copy always
/// runs exactly as before.
pub(crate) fn copy_file_with_status(
    root: &Path,
    source: &Path,
    destination: &Path,
    trigger: &'static str,
    copy: impl FnOnce(&Path, &Path) -> anyhow::Result<()>,
) -> anyhow::Result<MutationOutcome> {
    if let Some(refusal) = refusal(root, destination, Operation::Copy, trigger) {
        if same_bytes(source, destination) && same_permissions(source, destination) {
            return Ok(MutationOutcome::NoOp);
        }
        refusal.record();
        return Ok(MutationOutcome::Refused);
    }
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent)?;
    }
    copy(source, destination)?;
    Ok(MutationOutcome::Applied)
}

pub(crate) fn remove_file(root: &Path, path: &Path, trigger: &'static str) -> anyhow::Result<bool> {
    if let Some(refusal) = refusal(root, path, Operation::Remove, trigger) {
        refusal.record();
        return Ok(false);
    }
    std::fs::remove_file(path)?;
    Ok(true)
}

pub(crate) fn set_permissions_status(
    root: &Path,
    path: &Path,
    permissions: std::fs::Permissions,
    trigger: &'static str,
) -> anyhow::Result<MutationOutcome> {
    if let Some(mut refusal) = refusal(root, path, Operation::Chmod, trigger) {
        if std::fs::symlink_metadata(path)
            .is_ok_and(|metadata| metadata.permissions() == permissions)
        {
            return Ok(MutationOutcome::NoOp);
        }
        refusal.chmod_before = std::fs::symlink_metadata(path)
            .ok()
            .map(|metadata| metadata.permissions());
        refusal.record();
        return Ok(MutationOutcome::Refused);
    }
    std::fs::set_permissions(path, permissions)?;
    Ok(MutationOutcome::Applied)
}

pub(crate) fn set_permissions(
    root: &Path,
    path: &Path,
    permissions: std::fs::Permissions,
    trigger: &'static str,
) -> anyhow::Result<bool> {
    Ok(set_permissions_status(root, path, permissions, trigger)? == MutationOutcome::Applied)
}

/// Check an install/manifest mutation before it runs. Refusal emits the
/// additive event once per path and trigger and returns the blocked reason;
/// callers use their existing blocked observation/path.
pub(crate) fn permit_install(
    root: &Path,
    path_label: &str,
    operation: Operation,
    trigger: &'static str,
) -> Result<(), String> {
    let target = root.join(path_label);
    if permit_unless(root, &target, operation, trigger, false) {
        Ok(())
    } else {
        Err(last_refusal_reason(root)
            .unwrap_or_else(|| format!("{REFUSAL_PREFIX}policy: write is not granted")))
    }
}

pub(crate) fn is_refusal_reason(text: &str) -> bool {
    text.contains(REFUSAL_PREFIX)
}

/// Whole-component match for a workspace-relative path in free text: the path
/// `main.py` must not match `src/x/main.py`.
pub(crate) fn text_names_path(text: &str, path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let bytes = text.as_bytes();
    let needle = path.as_bytes();
    if needle.len() > bytes.len() {
        return false;
    }
    let is_path_char = |byte: u8| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'/' | b'\\')
    };
    let mut offset = 0;
    while let Some(found) = text[offset..].find(path) {
        let start = offset + found;
        let end = start + needle.len();
        let before_ok = start == 0 || !is_path_char(bytes[start - 1]);
        let after_ok = end == bytes.len() || !is_path_char(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        offset = start + 1;
        if offset >= text.len() {
            break;
        }
    }
    false
}

pub(crate) fn workspace_path_is_missing(root: &Path, relative: &str) -> bool {
    let path = root.join(relative);
    std::fs::symlink_metadata(path).is_err()
}

fn canonical_root(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn chmod_refusal_still_unchanged(workspace_root: &Path, relative: &str) -> bool {
    let root = canonical_root(workspace_root);
    let recorded_before = SUPPRESSED.with(|list| {
        list.borrow()
            .iter()
            .rev()
            .find(|entry| {
                entry.root == root && entry.path == relative && entry.operation == Operation::Chmod
            })
            .and_then(|entry| entry.chmod_before.clone())
    });
    let current = std::fs::symlink_metadata(workspace_root.join(relative))
        .ok()
        .map(|metadata| metadata.permissions());
    match (recorded_before, current) {
        (Some(before), Some(current)) => before == current,
        (None, Some(current)) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                current.mode() & 0o111 == 0
            }
            #[cfg(not(unix))]
            {
                let _ = current;
                false
            }
        }
        _ => false,
    }
}

/// Prefix a failure reason once, and only when a refused host write for this
/// workspace is linked to what is still missing or failed. Dependency blocked
/// reasons already carry the refusal text, so they are left unchanged.
pub(crate) fn prefix_scope_refusal(
    workspace_root: &Path,
    events_path: Option<&Path>,
    rendered_reason: &str,
) -> String {
    if is_refusal_reason(rendered_reason) {
        return rendered_reason.to_string();
    }
    let root = canonical_root(workspace_root);
    let recorded_missing_paths = events_path.map(|path| {
        let events = read_event_values(Some(path));
        let prior = if events
            .last()
            .is_some_and(|event| event_name(event) == Some("tui_command_stop"))
        {
            latest_failure_event_before(&events, events.len().saturating_sub(1))
        } else {
            latest_failure_event_at_end(&events)
        };
        missing_paths_from_event(prior)
    });
    let suppressed = SUPPRESSED.with(|list| list.borrow().clone());
    for entry in suppressed.into_iter().rev() {
        if entry.root != root {
            continue;
        }
        if entry.events_path.as_deref() != events_path {
            continue;
        }
        let named_by_missing_paths = match recorded_missing_paths.as_ref().and_then(Option::as_ref)
        {
            Some(missing) => missing
                .iter()
                .any(|candidate| normalize_match_path(candidate) == entry.path),
            None => text_names_path(rendered_reason, &entry.path),
        };
        let linked = match entry.operation {
            Operation::Write | Operation::Copy => {
                workspace_path_is_missing(workspace_root, &entry.path) && named_by_missing_paths
            }
            Operation::Chmod => {
                chmod_refusal_still_unchanged(workspace_root, &entry.path)
                    && text_names_path(rendered_reason, &entry.path)
            }
            Operation::Install => {
                rendered_reason.contains("dependency_setup_blocked")
                    || rendered_reason.contains("dependency_setup_lifecycle_failed")
                    || rendered_reason.contains("host write refused by --allow")
            }
            Operation::Remove => false,
        };
        if linked {
            return format!("{REFUSAL_PREFIX}{}: {rendered_reason}", entry.scope);
        }
    }
    rendered_reason.to_string()
}

fn read_event_values(path: Option<&Path>) -> Vec<serde_json::Value> {
    let Some(path) = path else {
        return Vec::new();
    };
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

fn event_name(event: &serde_json::Value) -> Option<&str> {
    event.get("event").and_then(|value| value.as_str())
}

fn latest_failure_event_before(
    events: &[serde_json::Value],
    end: usize,
) -> Option<&serde_json::Value> {
    events[..end.min(events.len())].iter().rev().find(|event| {
        matches!(
            event_name(event),
            Some("loop_stop") | Some("step_verify_failure")
        )
    })
}

fn latest_failure_event_at_end(events: &[serde_json::Value]) -> Option<&serde_json::Value> {
    events.iter().rev().find(|event| {
        matches!(
            event_name(event),
            Some("loop_stop") | Some("step_verify_failure")
        )
    })
}

fn missing_paths_from_event(event: Option<&serde_json::Value>) -> Option<Vec<String>> {
    let paths = event?.get("missing_paths")?.as_array()?;
    let missing: Vec<String> = paths
        .iter()
        .filter_map(|value| value.as_str())
        .map(ToOwned::to_owned)
        .collect();
    (!missing.is_empty()).then_some(missing)
}

fn failure_stop_reason_text(events: &[serde_json::Value], terminal_index: usize) -> String {
    let terminal = &events[terminal_index];
    if let Some(reason) = terminal.get("stop_reason").and_then(|value| value.as_str()) {
        return reason.to_string();
    }
    latest_failure_event_before(events, terminal_index)
        .map(|event| {
            ["primary_reason", "reason"]
                .into_iter()
                .filter_map(|key| event.get(key).and_then(|value| value.as_str()))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

pub(crate) fn workspace_root_for_events(events_path: Option<&Path>) -> Option<PathBuf> {
    let events_path = events_path?;
    SUPPRESSED.with(|list| {
        list.borrow()
            .iter()
            .rev()
            .find(|entry| entry.events_path.as_deref() == Some(events_path))
            .map(|entry| entry.root.clone())
    })
}

/// Read-only helpers for the REPL approval check. Returns whether the failed
/// run's stop reason names a refused host write as the reason.
pub(crate) fn failure_names_host_write_refusal(
    workspace_root: &Path,
    events: &[serde_json::Value],
) -> bool {
    let Some(terminal_index) = events
        .iter()
        .rposition(|event| event_name(event) == Some("tui_command_stop"))
    else {
        return false;
    };
    let terminal = &events[terminal_index];
    if terminal.get("status").and_then(|value| value.as_str()) != Some("failed")
        && terminal.get("ok").and_then(|value| value.as_bool()) != Some(false)
    {
        return false;
    }
    let prior = latest_failure_event_before(events, terminal_index);
    let failure_text = failure_stop_reason_text(events, terminal_index);
    if is_refusal_reason(&failure_text) {
        return true;
    }
    let missing_paths = missing_paths_from_event(prior);
    for event in events[..=terminal_index].iter().rev() {
        if event_name(event) != Some(HOST_WRITE_SUPPRESSED) {
            continue;
        }
        let operation = event
            .get("operation")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        let path = event
            .get("path")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        if path.is_empty() {
            continue;
        }
        let linked = match operation {
            "install" => {
                failure_text.contains("dependency_setup_blocked")
                    || failure_text.contains("dependency_setup_lifecycle_failed")
                    || failure_text.contains("dependency_setup_reconciliation_failed")
            }
            "chmod" => {
                chmod_refusal_still_unchanged(workspace_root, path)
                    && text_names_path(&failure_text, path)
            }
            "write" | "copy" => {
                if !workspace_path_is_missing(workspace_root, path) {
                    continue;
                }
                match &missing_paths {
                    Some(missing) => missing
                        .iter()
                        .any(|candidate| normalize_match_path(candidate) == path),
                    None => text_names_path(&failure_text, path),
                }
            }
            _ => false,
        };
        if linked {
            return true;
        }
    }
    false
}

fn normalize_match_path(path: &str) -> String {
    path.replace('\\', "/").trim_start_matches("./").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::allow_policy::{AllowTarget, install};
    use serde_json::{Value, json};

    fn read_events(path: &Path) -> Vec<Value> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    fn suppression_events(path: &Path) -> Vec<Value> {
        read_events(path)
            .into_iter()
            .filter(|event| event["event"] == HOST_WRITE_SUPPRESSED)
            .collect()
    }

    fn copy_bytes(source: &Path, target: &Path) -> anyhow::Result<()> {
        let bytes = std::fs::read(source)?;
        std::fs::write(target, bytes)?;
        Ok(())
    }

    #[test]
    fn decision_is_false_only_when_explicit_without_write() {
        let cases: [(&[AllowTarget], bool); 8] = [
            (&[AllowTarget::Read], false),
            (&[AllowTarget::BashVerify], false),
            (&[AllowTarget::Read, AllowTarget::BashVerify], false),
            (&[AllowTarget::Write], true),
            (&[AllowTarget::Read, AllowTarget::Write], true),
            (
                &[
                    AllowTarget::Read,
                    AllowTarget::Write,
                    AllowTarget::BashVerify,
                ],
                true,
            ),
            (&[], true),
            (&[AllowTarget::Read], false),
        ];
        for (targets, allowed) in cases {
            let _guard = install(false, targets);
            assert_eq!(
                matches!(host_write_permission(), HostWritePermission::Allowed),
                allowed,
                "{targets:?}"
            );
        }
        let _yes = install(true, &[AllowTarget::Read]);
        assert!(matches!(
            host_write_permission(),
            HostWritePermission::Allowed
        ));
        let other_thread =
            std::thread::spawn(|| matches!(host_write_permission(), HostWritePermission::Allowed))
                .join()
                .unwrap();
        assert!(other_thread, "new thread uses legacy permissive default");
    }

    #[test]
    fn refused_write_emits_once_per_path_and_trigger_and_keeps_content() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let events = root.join(".commandagent/runs/test/events.jsonl");
        let _events = TestEventsGuard::enter(&events);
        reset_for_tests();
        let _policy = install(false, &[AllowTarget::Read]);
        let path = root.join("src/app/page.tsx");
        assert!(!write_file(&root, &path, b"new", "scaffold").unwrap());
        assert!(!write_file(&root, &path, b"new", "scaffold").unwrap());
        assert!(!path.exists());
        let first = suppression_events(&events);
        assert_eq!(first.len(), 1, "{first:?}");
        assert_eq!(first[0]["operation"], "write");
        assert_eq!(first[0]["path"], "src/app/page.tsx");
        assert_eq!(first[0]["trigger"], "scaffold");
        assert_eq!(first[0]["allow_scope"], "read");
        assert!(!write_file(&root, &path, b"new", "manifest_repair").unwrap());
        assert_eq!(suppression_events(&events).len(), 2);
    }

    #[test]
    fn refused_identical_write_is_noop_without_event() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let events = root.join("events.jsonl");
        let _events = TestEventsGuard::enter(&events);
        reset_for_tests();
        let path = root.join("package.json");
        std::fs::write(&path, b"same").unwrap();
        let _policy = install(false, &[AllowTarget::Read]);
        assert!(!write_file(&root, &path, b"same", "scaffold").unwrap());
        assert!(suppression_events(&events).is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), b"same");
        assert!(permit_unless(
            &root,
            &path,
            Operation::Write,
            "scaffold",
            true
        ));
        assert!(suppression_events(&events).is_empty());
        assert!(!permit_unless(
            &root,
            &path,
            Operation::Write,
            "scaffold",
            false
        ));
        assert_eq!(suppression_events(&events).len(), 1);
    }

    #[test]
    fn refused_identical_copy_and_chmod_are_noops_without_event() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let events = root.join("events.jsonl");
            let _events = TestEventsGuard::enter(&events);
            reset_for_tests();
            let source = root.join(".commandagent/source.txt");
            std::fs::create_dir_all(source.parent().unwrap()).unwrap();
            std::fs::write(&source, b"same").unwrap();
            std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o644)).unwrap();
            let target = root.join("src/target.txt");
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            copy_bytes(&source, &target).unwrap();
            let _policy = install(false, &[AllowTarget::Read]);
            assert_eq!(
                copy_file_with_status(&root, &source, &target, "recovery_sync", |_, _| {
                    panic!("identical refused copy must not run")
                })
                .unwrap(),
                MutationOutcome::NoOp
            );
            let permissions = std::fs::metadata(&target).unwrap().permissions();
            assert_eq!(
                set_permissions_status(&root, &target, permissions, "recovery_sync").unwrap(),
                MutationOutcome::NoOp
            );
            assert!(suppression_events(&events).is_empty());
        }
    }

    #[test]
    fn allowed_write_always_writes_without_event() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let events = root.join("events.jsonl");
        let _events = TestEventsGuard::enter(&events);
        reset_for_tests();
        let _policy = install(false, &[AllowTarget::Read, AllowTarget::Write]);
        let path = root.join("src/note.txt");
        assert!(write_file(&root, &path, b"same", "scaffold").unwrap());
        assert!(path.exists());
        assert!(write_file(&root, &path, b"same", "scaffold").unwrap());
        assert!(suppression_events(&events).is_empty());
    }

    #[test]
    fn allowed_copy_and_chmod_run_even_when_identical() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let events = root.join("events.jsonl");
        let _events = TestEventsGuard::enter(&events);
        reset_for_tests();
        let source = root.join(".commandagent/source.txt");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(&source, b"same").unwrap();
        let target = root.join("src/target.txt");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        copy_bytes(&source, &target).unwrap();
        let permissions = std::fs::metadata(&target).unwrap().permissions();
        let _policy = install(false, &[AllowTarget::Read, AllowTarget::Write]);
        let mut copied = false;
        assert_eq!(
            copy_file_with_status(&root, &source, &target, "recovery_sync", |s, t| {
                copied = true;
                copy_bytes(s, t)
            })
            .unwrap(),
            MutationOutcome::Applied
        );
        assert!(copied);
        assert_eq!(
            set_permissions_status(&root, &target, permissions, "recovery_sync").unwrap(),
            MutationOutcome::Applied
        );
        assert!(suppression_events(&events).is_empty());
    }

    #[test]
    fn record_namespace_is_first_component_under_current_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let events = root.join("events.jsonl");
        let _events = TestEventsGuard::enter(&events);
        reset_for_tests();
        let _policy = install(false, &[AllowTarget::Read]);
        assert!(
            write_file(
                &root,
                &root.join(".commandagent/evidence/a.json"),
                b"ok",
                "test"
            )
            .unwrap()
        );
        assert!(write_file(&root, &root.join(".anvil/runs/a.jsonl"), b"ok", "test").unwrap());
        assert!(
            !write_file(
                &root,
                &root.join(".commandagent/../src/a.ts"),
                b"no",
                "test"
            )
            .unwrap()
        );
        assert!(!write_file(&root, &root.join("src/a.ts"), b"no", "test").unwrap());
        let nested = root.join(".commandagent/recovery-treatments/attempt-1/workspace");
        std::fs::create_dir_all(&nested).unwrap();
        assert!(!write_file(&nested, &nested.join("src/a.ts"), b"no", "recovery_sync").unwrap());
        assert!(
            write_file(
                &nested,
                &nested.join(".commandagent/evidence/a.json"),
                b"ok",
                "test"
            )
            .unwrap()
        );
        #[cfg(unix)]
        {
            std::fs::create_dir_all(root.join("src")).unwrap();
            std::os::unix::fs::symlink(root.join("src"), root.join(".commandagent-link")).unwrap();
            assert!(
                !write_file(&root, &root.join(".commandagent-link/a.ts"), b"no", "test").unwrap()
            );
            let record = root.join(".commandagent/real");
            std::fs::create_dir_all(&record).unwrap();
            std::os::unix::fs::symlink(record, root.join("link")).unwrap();
            assert!(!write_file(&root, &root.join("link/a.json"), b"no", "test").unwrap());
            std::os::unix::fs::symlink(root.join("src"), root.join(".commandagent/escape"))
                .unwrap();
            assert!(
                !write_file(
                    &root,
                    &root.join(".commandagent/escape/a.ts"),
                    b"no",
                    "test"
                )
                .unwrap()
            );
        }
        let events = suppression_events(&events);
        let paths: Vec<_> = events
            .iter()
            .map(|event| event["path"].as_str().unwrap())
            .collect();
        assert!(paths.contains(&"src/a.ts"), "{paths:?}");
        assert!(paths.contains(&".commandagent/../src/a.ts") || paths.contains(&"src/a.ts"));
    }

    #[test]
    fn all_wrappers_refuse_and_events_are_deduplicated() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let events = root.join("events.jsonl");
        let _events = TestEventsGuard::enter(&events);
        reset_for_tests();
        let source = root.join(".commandagent/source.txt");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(&source, b"x").unwrap();
        let dest = root.join("src/copy.txt");
        let _policy = install(false, &[AllowTarget::Read]);
        assert_eq!(
            copy_file_with_status(
                &root,
                &source,
                &dest,
                "hook_snapshot_restore",
                |source, target| { copy_bytes(source, target) }
            )
            .unwrap(),
            MutationOutcome::Refused
        );
        assert!(!remove_file(&root, &root.join("src/remove.txt"), "recovery_sync").unwrap());
        let permissions = std::fs::metadata(&source).unwrap().permissions();
        assert!(
            !set_permissions(
                &root,
                &root.join("src/copied.txt"),
                permissions,
                "entrypoint_chmod"
            )
            .unwrap()
        );
        assert!(
            permit_install(
                &root,
                "node_modules",
                Operation::Install,
                "dependency_setup"
            )
            .is_err()
        );
        assert!(
            permit_install(
                &root,
                "node_modules",
                Operation::Install,
                "dependency_setup"
            )
            .is_err()
        );
        let events = suppression_events(&events);
        let count = |path: &str, trigger: &str| {
            events
                .iter()
                .filter(|event| event["path"] == path && event["trigger"] == trigger)
                .count()
        };
        assert_eq!(count("src/copy.txt", "hook_snapshot_restore"), 1);
        assert_eq!(count("src/remove.txt", "recovery_sync"), 1);
        assert_eq!(count("src/copied.txt", "entrypoint_chmod"), 1);
        assert_eq!(count("node_modules", "dependency_setup"), 1);
    }

    #[test]
    fn whole_path_text_matching_rejects_suffixes() {
        assert!(!text_names_path(
            "missing scaffold paths: src/x/main.py",
            "main.py"
        ));
        assert!(text_names_path(
            "missing scaffold paths: src/x/main.py; other",
            "src/x/main.py"
        ));
        assert!(text_names_path("path is `a/b.txt`,", "a/b.txt"));
    }

    #[test]
    fn prefix_and_failure_link_require_missing_refused_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let events = root.join("events.jsonl");
        let _events = TestEventsGuard::enter(&events);
        reset_for_tests();
        let _policy = install(false, &[AllowTarget::Read]);
        let missing = root.join("src/app/page.tsx");
        assert!(!write_file(&root, &missing, b"x", "scaffold").unwrap());
        let reason = "phase phase-1 failed: scaffold_artifact_follow_through_exhausted: missing scaffold paths: src/app/page.tsx";
        assert!(
            prefix_scope_refusal(&root, Some(&events), reason)
                .starts_with("host write refused by --allow read:")
        );
        let unrelated = "phase phase-1 failed: compile error in src/app/other.tsx";
        assert_eq!(
            prefix_scope_refusal(&root, Some(&events), unrelated),
            unrelated
        );
        let fs_events = read_events(&events);
        let linked = vec![
            json!({"event": "tui_command_start"}),
            fs_events[0].clone(),
            json!({"event": "tool_execute", "status": "ok"}),
            json!({"event": "loop_stop", "missing_paths": ["src/app/page.tsx"], "reason": "scaffold_artifact_follow_through_exhausted"}),
            json!({"event": "tui_command_stop", "status": "failed", "ok": false, "stop_reason": reason}),
        ];
        assert!(failure_names_host_write_refusal(&root, &linked));
        let other_cause = vec![
            json!({"event": "tui_command_start"}),
            fs_events[0].clone(),
            json!({"event": "tui_command_stop", "status": "failed", "ok": false, "stop_reason": "compile error in src/app/other.tsx"}),
        ];
        assert!(!failure_names_host_write_refusal(&root, &other_cause));
    }

    #[test]
    fn refused_existing_repair_does_not_match_missing_failure() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let events = root.join("events.jsonl");
        let _events = TestEventsGuard::enter(&events);
        reset_for_tests();
        let package = root.join("package.json");
        std::fs::write(&package, b"{\"name\":\"user\"}\n").unwrap();
        let _policy = install(false, &[AllowTarget::Read]);
        assert!(!write_file(&root, &package, b"changed", "manifest_repair").unwrap());
        assert_eq!(std::fs::read(&package).unwrap(), b"{\"name\":\"user\"}\n");
        assert_eq!(suppression_events(&events).len(), 1);
        let reason = "final acceptance failed: package.json invalid";
        assert_eq!(prefix_scope_refusal(&root, Some(&events), reason), reason);
        let events = read_events(&events);
        let terminal = vec![
            json!({"event": "tui_command_start"}),
            events[0].clone(),
            json!({"event": "loop_stop", "missing_paths": ["package.json"]}),
            json!({"event": "tui_command_stop", "status": "failed", "ok": false, "stop_reason": reason}),
        ];
        assert!(!failure_names_host_write_refusal(&root, &terminal));
    }

    #[test]
    fn attribution_uses_final_failure_and_empty_missing_paths_falls_back_to_reason_text() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let events = root.join("events.jsonl");
        let _events = TestEventsGuard::enter(&events);
        reset_for_tests();
        let _policy = install(false, &[AllowTarget::Read]);
        let missing = root.join("src/app/page.tsx");
        assert!(!write_file(&root, &missing, b"x", "scaffold").unwrap());
        assert!(
            permit_install(
                &root,
                "node_modules",
                Operation::Install,
                "dependency_setup"
            )
            .is_err()
        );

        let compile_error = "compile error in src/app/other.tsx";
        let early_dependency = vec![
            json!({"event": "tui_command_start"}),
            json!({"event": "host_write_suppressed", "operation": "install", "path": "node_modules", "trigger": "dependency_setup", "allow_scope": "read"}),
            json!({"event": "loop_stop", "reason": "dependency_setup_blocked", "missing_paths": ["node_modules"]}),
            json!({"event": "tui_command_stop", "status": "failed", "ok": false, "stop_reason": compile_error}),
        ];
        assert!(!failure_names_host_write_refusal(&root, &early_dependency));
        assert_eq!(
            prefix_scope_refusal(&root, Some(&events), compile_error),
            compile_error
        );

        let existing = std::fs::read_to_string(&events).unwrap();
        let appended = format!(
            "{existing}{}\n{}\n",
            json!({"event": "loop_stop", "missing_paths": [], "reason": "exhausted"}),
            json!({"event": "tui_command_stop", "status": "failed", "ok": false, "stop_reason": "missing scaffold paths: src/app/page.tsx"}),
        );
        std::fs::write(&events, appended).unwrap();
        let reason = "missing scaffold paths: src/app/page.tsx";
        assert!(prefix_scope_refusal(&root, Some(&events), reason).starts_with(REFUSAL_PREFIX));
        let values = read_events(&events);
        assert!(failure_names_host_write_refusal(&root, &values));
    }

    #[test]
    fn chmod_refusal_links_while_mode_unchanged_and_reason_names_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let events = root.join("events.jsonl");
        let _events = TestEventsGuard::enter(&events);
        reset_for_tests();
        let _policy = install(false, &[AllowTarget::Read]);
        let path = root.join("src/app/main.py");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"print('ok')\n").unwrap();
        let mut restricted = std::fs::metadata(&path).unwrap().permissions();
        restricted.set_readonly(true);
        assert_eq!(
            set_permissions_status(&root, &path, restricted.clone(), "entrypoint_chmod").unwrap(),
            MutationOutcome::Refused
        );
        let reason = "Python CLI entrypoint not executable: src/app/main.py";
        assert!(prefix_scope_refusal(&root, Some(&events), reason).starts_with(REFUSAL_PREFIX));
        let values = read_events(&events);
        let linked = vec![
            json!({"event": "tui_command_start"}),
            values[0].clone(),
            json!({"event": "loop_stop", "missing_paths": [], "reason": "verify failed"}),
            json!({"event": "tui_command_stop", "status": "failed", "ok": false, "stop_reason": reason}),
        ];
        assert!(failure_names_host_write_refusal(&root, &linked));

        std::fs::set_permissions(&path, restricted).unwrap();
        assert_eq!(prefix_scope_refusal(&root, Some(&events), reason), reason);
        assert!(!failure_names_host_write_refusal(&root, &linked));
    }

    #[test]
    fn clearing_dispatch_state_allows_event_again_on_same_stream() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let events = root.join("events.jsonl");
        let _events = TestEventsGuard::enter(&events);
        reset_for_tests();
        let _policy = install(false, &[AllowTarget::Read]);
        let path = root.join("src/app/page.tsx");
        assert!(!write_file(&root, &path, b"x", "scaffold").unwrap());
        clear_dispatch_state();
        assert!(!write_file(&root, &path, b"x", "scaffold").unwrap());
        assert_eq!(suppression_events(&events).len(), 2);
    }
}
