use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::tools::workspace_policy::WorkspacePolicy;

const BASELINE_SCHEMA_VERSION: u8 = 1;
const SNAPSHOT_HASH_BUFFER_BYTES: usize = 64 * 1024;
const HOST_MANAGED_DIRECTORIES: &[&str] = &[
    "boundary-confirmations",
    "boundary-directives",
    "boundary-directive-confirmations",
    "boundary-directive-runs",
    "boundary-sessions",
    "boundary-regression-freezes",
    "boundary-sheets",
    "boundary-recovery-run-confirmations",
    "boundary-follow-up-scopes",
];

pub const FOLLOW_UP_SCOPES_DIR: &str = "boundary-follow-up-scopes";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotLimits {
    pub max_files: usize,
    pub max_total_bytes: u64,
}

impl Default for SnapshotLimits {
    fn default() -> Self {
        Self {
            max_files: 4096,
            max_total_bytes: 64 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowUpPermission {
    OnlyTheseFiles,
    AnyFile,
}

impl FollowUpPermission {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OnlyTheseFiles => "only_these_files",
            Self::AnyFile => "any_file",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FollowUpScope {
    pub permission: FollowUpPermission,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<String>,
}

impl FollowUpScope {
    pub fn any_file() -> Self {
        Self {
            permission: FollowUpPermission::AnyFile,
            targets: Vec::new(),
        }
    }

    pub fn only_these_files(targets: impl IntoIterator<Item = String>) -> anyhow::Result<Self> {
        let mut normalized = BTreeSet::new();
        for raw in targets {
            normalized.insert(normalize_target(&raw)?);
        }
        if normalized.is_empty() {
            bail!("only-these-files permission requires at least one target file");
        }
        Ok(Self {
            permission: FollowUpPermission::OnlyTheseFiles,
            targets: normalized.into_iter().collect(),
        })
    }

    pub fn allows(&self, path: &str) -> bool {
        match self.permission {
            FollowUpPermission::AnyFile => true,
            FollowUpPermission::OnlyTheseFiles => self.targets.iter().any(|target| target == path),
        }
    }

    fn prompt_targets(&self) -> String {
        if self.targets.is_empty() {
            "(none)".to_string()
        } else {
            self.targets.join(", ")
        }
    }

    pub fn phase_guidance(&self) -> String {
        let permission = match self.permission {
            FollowUpPermission::OnlyTheseFiles => {
                "only these files may change (the confirmed targets below)".to_string()
            }
            FollowUpPermission::AnyFile => "any file in the work folder may change".to_string(),
        };
        format!(
            "Follow-up permission: {permission}.\nFollow-up targets: {}.",
            self.prompt_targets()
        )
    }
}

fn normalize_target(raw: &str) -> anyhow::Result<String> {
    let normalized = raw.trim().replace('\\', "/");
    let normalized = normalized.strip_prefix("./").unwrap_or(&normalized);
    crate::tools::path_guard::validate_workspace_relative(normalized)?;
    let parts = normalized
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect::<Vec<_>>();
    if parts.is_empty() {
        bail!("target path is empty");
    }
    Ok(parts.join("/"))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotEntry {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
}

impl SnapshotEntry {
    fn fingerprint(&self) -> String {
        match self.kind.as_str() {
            "link" => format!("link:{}", self.link_target.as_deref().unwrap_or("")),
            "file" => format!("file:{}", self.sha256.as_deref().unwrap_or("")),
            other => other.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FollowUpBaseline {
    pub schema_version: u8,
    pub directive_hash: String,
    pub directive_round: u32,
    pub directive_target_run_id: String,
    pub scope: FollowUpScope,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignored_paths: Vec<String>,
    pub entries: BTreeMap<String, SnapshotEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_locations: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowUpChangeKind {
    Added,
    Deleted,
    Modified,
    Moved,
    KindChanged,
    LinkTargetChanged,
}

impl FollowUpChangeKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Deleted => "deleted",
            Self::Modified => "modified",
            Self::Moved => "moved",
            Self::KindChanged => "kind_changed",
            Self::LinkTargetChanged => "link_target_changed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FollowUpChange {
    pub path: String,
    pub change: FollowUpChangeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_path: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FollowUpDiff {
    pub changed_files: Vec<String>,
    pub changes: Vec<FollowUpChange>,
    pub out_of_target_files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowUpComparison {
    pub diff: FollowUpDiff,
    pub excluded_locations: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckResult {
    pub id: String,
    pub result: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowUpVerdictState {
    Running,
    Pending,
    Passed,
    Failed,
}

impl FollowUpVerdictState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Pending => "verdict_pending",
            Self::Passed => "passed",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowUpProjection {
    pub state: FollowUpVerdictState,
    pub directive_hash: String,
    pub directive_round: u32,
    pub directive_target_run_id: String,
    pub changed_files: Vec<String>,
    pub changes: Vec<FollowUpChange>,
    pub out_of_target_files: Vec<String>,
    pub excluded_locations: Vec<String>,
    pub check_results: Vec<CheckResult>,
    pub permission: FollowUpPermission,
    pub targets: Vec<String>,
    pub stop_reason: Option<String>,
}

pub fn host_verdict_event_name() -> &'static str {
    "follow_up_host_verdict"
}

pub fn baseline_path(state_root: &Path, directive_hash: &str) -> anyhow::Result<PathBuf> {
    let suffix = super::directive_hash_suffix(directive_hash)?;
    Ok(state_root
        .join(FOLLOW_UP_SCOPES_DIR)
        .join(format!("{suffix}.json")))
}

pub fn state_root_from_directive_path(path: &Path) -> anyhow::Result<PathBuf> {
    path.parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .context("directive artifact has no boundary state root")
}

pub fn workspace_from_plan_path(plan_path: &Path) -> Option<PathBuf> {
    let plans = plan_path.parent()?;
    if plans.file_name()?.to_str()? != "plans" {
        return None;
    }
    let runtime = plans.parent()?;
    if runtime.file_name()?.to_str()? != crate::runtime_paths::WORKSPACE_DIR {
        return None;
    }
    runtime.parent().map(Path::to_path_buf)
}

pub fn capture_baseline(
    workspace: &Path,
    state_root: &Path,
    directive_hash: &str,
    directive_round: u32,
    directive_target_run_id: &str,
    scope: FollowUpScope,
    events_path: Option<&Path>,
) -> anyhow::Result<FollowUpBaseline> {
    capture_baseline_with_limits(
        workspace,
        state_root,
        directive_hash,
        directive_round,
        directive_target_run_id,
        scope,
        events_path,
        SnapshotLimits::default(),
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "capture identity is explicit at the sink"
)]
fn capture_baseline_with_limits(
    workspace: &Path,
    state_root: &Path,
    directive_hash: &str,
    directive_round: u32,
    directive_target_run_id: &str,
    scope: FollowUpScope,
    events_path: Option<&Path>,
    limits: SnapshotLimits,
) -> anyhow::Result<FollowUpBaseline> {
    let path = baseline_path(state_root, directive_hash)?;
    if path.is_file() {
        let bytes = std::fs::read(&path)
            .with_context(|| format!("read follow-up baseline {}", path.display()))?;
        let existing: FollowUpBaseline = serde_json::from_slice(&bytes)
            .with_context(|| format!("parse follow-up baseline {}", path.display()))?;
        validate_baseline(&existing)?;
        if existing.directive_hash != directive_hash
            || existing.directive_round != directive_round
            || existing.directive_target_run_id != directive_target_run_id
        {
            bail!("follow-up baseline identity changed");
        }
        return Ok(existing);
    }
    let ignored_paths = ignored_paths_for(workspace, state_root, events_path);
    let snapshot = snapshot_workspace(workspace, &ignored_paths, limits)?;
    let baseline = FollowUpBaseline {
        schema_version: BASELINE_SCHEMA_VERSION,
        directive_hash: directive_hash.to_string(),
        directive_round,
        directive_target_run_id: directive_target_run_id.to_string(),
        scope,
        ignored_paths,
        entries: snapshot.entries,
        excluded_locations: snapshot.excluded_locations,
    };
    validate_baseline(&baseline)?;
    write_immutable_json(&path, &baseline)?;
    Ok(baseline)
}

pub fn load_baseline(state_root: &Path, directive_hash: &str) -> anyhow::Result<FollowUpBaseline> {
    let path = baseline_path(state_root, directive_hash)?;
    let bytes = std::fs::read(&path)
        .with_context(|| format!("read follow-up baseline {}", path.display()))?;
    let baseline: FollowUpBaseline = serde_json::from_slice(&bytes)
        .with_context(|| format!("parse follow-up baseline {}", path.display()))?;
    validate_baseline(&baseline)?;
    if baseline.directive_hash != directive_hash {
        bail!("follow-up baseline does not match the confirmed directive");
    }
    Ok(baseline)
}

pub fn verify_workspace(
    workspace: &Path,
    baseline: &FollowUpBaseline,
    limits: SnapshotLimits,
) -> anyhow::Result<FollowUpComparison> {
    validate_baseline(baseline)?;
    let snapshot = snapshot_workspace(workspace, &baseline.ignored_paths, limits)?;
    let diff = diff_snapshots(&baseline.entries, &snapshot.entries, &baseline.scope);
    Ok(FollowUpComparison {
        diff,
        excluded_locations: snapshot.excluded_locations,
    })
}

pub fn diff_snapshots(
    before: &BTreeMap<String, SnapshotEntry>,
    after: &BTreeMap<String, SnapshotEntry>,
    scope: &FollowUpScope,
) -> FollowUpDiff {
    let mut changes = Vec::new();
    let mut removed = BTreeMap::<String, Vec<String>>::new();
    let mut added = BTreeMap::<String, Vec<String>>::new();
    for (path, entry) in before {
        match after.get(path) {
            Some(current) if current == entry => {}
            Some(current) => changes.push(diff_common_entry(path, entry, current)),
            None => removed
                .entry(entry.fingerprint())
                .or_default()
                .push(path.clone()),
        }
    }
    for (path, entry) in after {
        if !before.contains_key(path) {
            added
                .entry(entry.fingerprint())
                .or_default()
                .push(path.clone());
        }
    }
    let mut paired = BTreeSet::new();
    for (fingerprint, old_paths) in &removed {
        let Some(new_paths) = added.get(fingerprint) else {
            continue;
        };
        if old_paths.len() == 1 && new_paths.len() == 1 {
            paired.insert(fingerprint.clone());
            changes.push(FollowUpChange {
                path: new_paths[0].clone(),
                change: FollowUpChangeKind::Moved,
                previous_path: Some(old_paths[0].clone()),
            });
        }
    }
    for (fingerprint, paths) in removed {
        if paired.contains(&fingerprint) {
            continue;
        }
        for path in paths {
            changes.push(FollowUpChange {
                path,
                change: FollowUpChangeKind::Deleted,
                previous_path: None,
            });
        }
    }
    for (fingerprint, paths) in added {
        if paired.contains(&fingerprint) {
            continue;
        }
        for path in paths {
            changes.push(FollowUpChange {
                path,
                change: FollowUpChangeKind::Added,
                previous_path: None,
            });
        }
    }
    changes.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then_with(|| left.previous_path.cmp(&right.previous_path))
    });
    let mut changed_files = BTreeSet::new();
    for change in &changes {
        changed_files.insert(change.path.clone());
        if let Some(previous) = &change.previous_path {
            changed_files.insert(previous.clone());
        }
    }
    let changed_files = changed_files.into_iter().collect::<Vec<_>>();
    let out_of_target_files = changed_files
        .iter()
        .filter(|path| !scope.allows(path))
        .cloned()
        .collect::<Vec<_>>();
    FollowUpDiff {
        changed_files,
        changes,
        out_of_target_files,
    }
}

fn diff_common_entry(path: &str, before: &SnapshotEntry, after: &SnapshotEntry) -> FollowUpChange {
    let change = if before.kind != after.kind {
        FollowUpChangeKind::KindChanged
    } else if before.kind == "link" && before.link_target != after.link_target {
        FollowUpChangeKind::LinkTargetChanged
    } else {
        FollowUpChangeKind::Modified
    };
    FollowUpChange {
        path: path.to_string(),
        change,
        previous_path: None,
    }
}

pub fn evaluate_host_verdict(
    workspace: &Path,
    baseline: &FollowUpBaseline,
    child_ok: bool,
    child_output: Option<String>,
    child_error: Option<&str>,
    child_stop_reason: Option<&str>,
    verification: Result<(), String>,
    check_ids: &[String],
    limits: SnapshotLimits,
) -> HostVerdict {
    let verification_error = verification.err();
    let comparison = verify_workspace(workspace, baseline, limits);
    let (diff, excluded_locations, comparison_error) = match comparison {
        Ok(comparison) => (comparison.diff, comparison.excluded_locations, None),
        Err(error) => (FollowUpDiff::default(), Vec::new(), Some(error.to_string())),
    };
    let verification_ok = child_ok && verification_error.is_none();
    let scope_ok = comparison_error.is_none() && diff.out_of_target_files.is_empty();
    let passed = child_ok && verification_ok && scope_ok;
    let checks_ok = verification_ok;
    let check_results = check_ids
        .iter()
        .map(|id| CheckResult {
            id: id.clone(),
            result: if checks_ok { "passed" } else { "failed" }.to_string(),
        })
        .collect::<Vec<_>>();
    let error_message = if passed {
        "completed".to_string()
    } else {
        compose_error_message(
            comparison_error.as_deref(),
            verification_error.as_deref(),
            child_error,
            &diff,
        )
    };
    let stop_reason = if passed {
        "completed".to_string()
    } else if let Some(error) = comparison_error.as_deref() {
        append_changed_files(error, &diff)
    } else if let Some(reason) = child_stop_reason {
        compose_child_stop_reason(reason, &diff)
    } else {
        error_message.clone()
    };
    HostVerdict {
        passed,
        stop_reason,
        error_message,
        output: child_output,
        diff,
        excluded_locations,
        check_results,
    }
}

pub struct HostVerdict {
    pub passed: bool,
    pub stop_reason: String,
    pub error_message: String,
    pub output: Option<String>,
    pub diff: FollowUpDiff,
    pub excluded_locations: Vec<String>,
    pub check_results: Vec<CheckResult>,
}

fn compose_child_stop_reason(reason: &str, diff: &FollowUpDiff) -> String {
    if diff.out_of_target_files.is_empty() {
        return append_changed_files(reason, diff);
    }
    format!("{}; {reason}", out_of_target_message(diff))
}

fn compose_error_message(
    comparison_error: Option<&str>,
    verification_error: Option<&str>,
    child_error: Option<&str>,
    diff: &FollowUpDiff,
) -> String {
    let base = comparison_error.or(verification_error).or(child_error);
    if !diff.out_of_target_files.is_empty() {
        let scope_message = out_of_target_message(diff);
        return match base {
            Some(base) => format!("{scope_message}; {base}"),
            None => scope_message,
        };
    }
    match base {
        Some(base) => append_changed_files(base, diff),
        None => append_changed_files("follow-up host verdict failed", diff),
    }
}

pub fn out_of_target_message(diff: &FollowUpDiff) -> String {
    let marked = diff
        .changed_files
        .iter()
        .map(|path| {
            if diff.out_of_target_files.contains(path) {
                format!("{path} [out-of-target]")
            } else {
                path.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "follow-up changed files outside the confirmed targets: {}; files changed since follow-up start: {marked}",
        diff.out_of_target_files.join(", ")
    )
}

pub fn append_changed_files(base: &str, diff: &FollowUpDiff) -> String {
    if diff.changed_files.is_empty() {
        return base.to_string();
    }
    format!(
        "{base}; files changed since follow-up start: {}",
        diff.changed_files.join(", ")
    )
}

pub fn emit_host_verdict(
    events_path: &Path,
    directive_hash: &str,
    directive_round: u32,
    directive_target_run_id: &str,
    scope: &FollowUpScope,
    verdict: &HostVerdict,
) {
    crate::eval_events::emit(
        Some(events_path),
        json!({
            "event": host_verdict_event_name(),
            "directive_hash": directive_hash,
            "directive_round": directive_round,
            "directive_target_run_id": directive_target_run_id,
            "ok": verdict.passed,
            "verdict": if verdict.passed { "passed" } else { "failed" },
            "stop_reason": verdict.stop_reason,
            "changed_files": verdict.diff.changed_files,
            "changes": verdict.diff.changes,
            "out_of_target_files": verdict.diff.out_of_target_files,
            "excluded_locations": verdict.excluded_locations,
            "permission": scope.permission.as_str(),
            "targets": scope.targets,
            "check_results": verdict.check_results,
        }),
    );
}

pub fn pending_child_failure_reason(events_path: Option<&Path>) -> Option<String> {
    let path = events_path?;
    let text = std::fs::read_to_string(path).ok()?;
    let events = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect::<Vec<_>>();
    let marker_index = current_follow_up_marker(&events)?;
    let marker = &events[marker_index];
    if marker.get("host_verdict_required").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let stop = events[marker_index + 1..]
        .iter()
        .rev()
        .find(|event| string(event, "event") == Some("tui_command_stop"))?;
    let failed = stop.get("ok").and_then(Value::as_bool) == Some(false)
        || matches!(
            string(stop, "status"),
            Some("failed" | "interrupted" | "aborted" | "incomplete" | "partial")
        );
    if !failed {
        return None;
    }
    string(stop, "stop_reason")
        .or_else(|| string(stop, "primary_reason"))
        .map(str::to_string)
}

pub fn project_follow_up_from_path(path: Option<&Path>) -> Option<FollowUpProjection> {
    let path = path?;
    let text = std::fs::read_to_string(path).ok()?;
    let events = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect::<Vec<_>>();
    project_follow_up(&events)
}

pub fn project_follow_up(events: &[Value]) -> Option<FollowUpProjection> {
    let marker_index = current_follow_up_marker(events)?;
    let marker = &events[marker_index];
    if marker.get("host_verdict_required").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let directive_hash = string(marker, "directive_hash")?.to_string();
    let directive_round = marker.get("directive_round").and_then(Value::as_u64)? as u32;
    let directive_target_run_id = string(marker, "directive_target_run_id")
        .unwrap_or_default()
        .to_string();
    let slice = &events[marker_index + 1..];
    let child_stop = slice
        .iter()
        .rev()
        .find(|event| string(event, "event") == Some("tui_command_stop"));
    let verdict_event = slice.iter().rev().find(|event| {
        string(event, "event") == Some(host_verdict_event_name())
            && string(event, "directive_hash") == Some(directive_hash.as_str())
            && event.get("directive_round").and_then(Value::as_u64)
                == Some(u64::from(directive_round))
            && string(event, "directive_target_run_id")
                .is_none_or(|value| value == directive_target_run_id)
    });
    let state = match (child_stop, verdict_event) {
        (None, None) => FollowUpVerdictState::Running,
        (Some(_), None) => FollowUpVerdictState::Pending,
        (child_stop, Some(verdict)) => {
            let ok = verdict.get("ok").and_then(Value::as_bool) == Some(true)
                && string(verdict, "verdict") == Some("passed");
            if ok && child_stop.is_some_and(is_full_stop) {
                FollowUpVerdictState::Passed
            } else {
                FollowUpVerdictState::Failed
            }
        }
    };
    let mut projection = FollowUpProjection {
        state,
        directive_hash,
        directive_round,
        directive_target_run_id,
        changed_files: Vec::new(),
        changes: Vec::new(),
        out_of_target_files: Vec::new(),
        excluded_locations: Vec::new(),
        check_results: Vec::new(),
        permission: FollowUpPermission::AnyFile,
        targets: Vec::new(),
        stop_reason: None,
    };
    if let Some(verdict) = verdict_event {
        projection.changed_files = string_list(verdict.get("changed_files"));
        projection.changes = verdict
            .get("changes")
            .and_then(|value| serde_json::from_value::<Vec<FollowUpChange>>(value.clone()).ok())
            .unwrap_or_default();
        projection.out_of_target_files = string_list(verdict.get("out_of_target_files"));
        projection.excluded_locations = string_list(verdict.get("excluded_locations"));
        projection.check_results = verdict
            .get("check_results")
            .and_then(|value| serde_json::from_value::<Vec<CheckResult>>(value.clone()).ok())
            .unwrap_or_default();
        projection.permission = match string(verdict, "permission") {
            Some("only_these_files") => FollowUpPermission::OnlyTheseFiles,
            _ => FollowUpPermission::AnyFile,
        };
        projection.targets = string_list(verdict.get("targets"));
        projection.stop_reason = string(verdict, "stop_reason").map(str::to_string);
    } else if let Some(stop) = child_stop {
        projection.stop_reason = string(stop, "stop_reason").map(str::to_string);
    }
    Some(projection)
}

fn current_follow_up_marker(events: &[Value]) -> Option<usize> {
    let mut marker = None;
    let mut terminal_since_boundary = false;
    for (index, event) in events.iter().enumerate() {
        match string(event, "event") {
            Some("human_directive_continuation_started") => {
                marker = Some(index);
                terminal_since_boundary = false;
            }
            Some("run_start" | "tui_command_start") if terminal_since_boundary => {
                marker = None;
                terminal_since_boundary = false;
            }
            _ => {}
        }
        if matches!(
            string(event, "event"),
            Some("tui_command_stop" | "gui_trial_stop_completed" | "run_stop")
        ) {
            terminal_since_boundary = true;
        }
    }
    marker
}

fn is_full_stop(event: &Value) -> bool {
    event.get("ok").and_then(Value::as_bool) == Some(true)
        && string(event, "status") == Some("completed")
        && string(event, "assurance_level") == Some("full")
        && matches!(
            string(event, "final_acceptance_status"),
            Some("full" | "full_success" | "completed")
        )
}

fn validate_baseline(baseline: &FollowUpBaseline) -> anyhow::Result<()> {
    if baseline.schema_version != BASELINE_SCHEMA_VERSION {
        bail!("unsupported follow-up baseline schema version");
    }
    super::directive_hash_suffix(&baseline.directive_hash)?;
    if baseline.directive_round == 0 {
        bail!("follow-up baseline round must be positive");
    }
    if baseline.directive_target_run_id.trim().is_empty() {
        bail!("follow-up baseline target run ID must not be empty");
    }
    Ok(())
}

#[derive(Debug)]
struct WorkspaceSnapshot {
    entries: BTreeMap<String, SnapshotEntry>,
    excluded_locations: Vec<String>,
}

fn snapshot_workspace(
    workspace: &Path,
    ignored_paths: &[String],
    limits: SnapshotLimits,
) -> anyhow::Result<WorkspaceSnapshot> {
    let root = workspace
        .canonicalize()
        .with_context(|| format!("follow-up workspace {} is unavailable", workspace.display()))?;
    let mut entries = BTreeMap::new();
    let mut excluded_locations = BTreeSet::new();
    let mut total_bytes = 0u64;
    let mut stack = vec![root.clone()];
    while let Some(directory) = stack.pop() {
        let mut children = std::fs::read_dir(&directory)
            .with_context(|| format!("read follow-up workspace directory {}", directory.display()))?
            .collect::<Result<Vec<_>, _>>()?;
        children.sort_by_key(std::fs::DirEntry::file_name);
        for child in children {
            let path = child.path();
            let relative_raw = path
                .strip_prefix(&root)
                .context("follow-up workspace entry escaped the work folder")?;
            let relative = relative_path(relative_raw);
            if ignored_by_host(&relative, ignored_paths) {
                continue;
            }
            let metadata = std::fs::symlink_metadata(&path)
                .with_context(|| format!("inspect follow-up workspace entry {relative}"))?;
            let file_type = metadata.file_type();
            if file_type.is_dir() {
                if generated_directory_component(&relative) {
                    excluded_locations.insert(relative);
                    continue;
                }
                stack.push(path);
                continue;
            }
            if crate::tools::sensitive_path::relative_path_rule(relative_raw).is_some() {
                continue;
            }
            if file_type.is_symlink() {
                if entries.len() >= limits.max_files {
                    bail!(
                        "follow-up snapshot exceeded the file count limit of {} in the work folder",
                        limits.max_files
                    );
                }
                let target = std::fs::read_link(&path)
                    .ok()
                    .map(|target| target.to_string_lossy().replace('\\', "/"));
                entries.insert(
                    relative,
                    SnapshotEntry {
                        kind: "link".to_string(),
                        sha256: None,
                        link_target: target,
                        bytes: None,
                    },
                );
                continue;
            }
            if file_type.is_file() {
                if entries.len() >= limits.max_files {
                    bail!(
                        "follow-up snapshot exceeded the file count limit of {} in the work folder",
                        limits.max_files
                    );
                }
                total_bytes = total_bytes
                    .checked_add(metadata.len())
                    .context("follow-up snapshot total size overflowed")?;
                if total_bytes > limits.max_total_bytes {
                    bail!(
                        "follow-up snapshot exceeded the total size limit of {} bytes in the work folder",
                        limits.max_total_bytes
                    );
                }
                let sha256 = file_sha256(&path)?;
                entries.insert(
                    relative,
                    SnapshotEntry {
                        kind: "file".to_string(),
                        sha256: Some(sha256),
                        link_target: None,
                        bytes: Some(metadata.len()),
                    },
                );
                continue;
            }
            if entries.len() >= limits.max_files {
                bail!(
                    "follow-up snapshot exceeded the file count limit of {} in the work folder",
                    limits.max_files
                );
            }
            entries.insert(
                relative,
                SnapshotEntry {
                    kind: "special".to_string(),
                    sha256: None,
                    link_target: None,
                    bytes: None,
                },
            );
        }
    }
    Ok(WorkspaceSnapshot {
        entries,
        excluded_locations: excluded_locations.into_iter().collect(),
    })
}

fn ignored_by_host(relative: &str, ignored_paths: &[String]) -> bool {
    if ignored_paths
        .iter()
        .any(|ignored| relative == ignored || relative.starts_with(&format!("{ignored}/")))
    {
        return true;
    }
    relative.split('/').any(|component| {
        host_managed_component(component) || HOST_MANAGED_DIRECTORIES.contains(&component)
    })
}

fn host_managed_component(component: &str) -> bool {
    matches!(
        component,
        ".git"
            | ".commandagent"
            | ".anvil"
            | ".commandagent-state"
            | ".goal-verify-baseline"
            | ".goal-verify-tools"
    ) || component.starts_with(".commandagent-eval-")
}

fn generated_directory_component(relative: &str) -> bool {
    relative.split('/').any(|component| {
        (!WorkspacePolicy::NormalTask.allows_component(component)
            && !host_managed_component(component))
            || crate::planner::side_effect_paths::UNAMBIGUOUS_SIDE_EFFECT_PATHS.contains(&component)
            || crate::planner::side_effect_paths::AMBIGUOUS_SIDE_EFFECT_PATHS.contains(&component)
            || (component.starts_with('.') && component.ends_with("_cache"))
    })
}

fn ignored_paths_for(
    workspace: &Path,
    state_root: &Path,
    events_path: Option<&Path>,
) -> Vec<String> {
    let mut ignored = Vec::new();
    let root = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    if let Some(events) = events_path {
        let events = events
            .canonicalize()
            .unwrap_or_else(|_| events.to_path_buf());
        if let Ok(relative) = events.strip_prefix(&root)
            && !relative.as_os_str().is_empty()
        {
            ignored.push(relative_path(relative));
        }
        if let Some(parent) = events.parent()
            && let Ok(relative) = parent.strip_prefix(&root)
            && !relative.as_os_str().is_empty()
        {
            ignored.push(relative_path(relative));
        }
    }
    let state_root = state_root
        .canonicalize()
        .unwrap_or_else(|_| state_root.to_path_buf());
    match state_root.strip_prefix(&root) {
        Ok(relative) if !relative.as_os_str().is_empty() => {
            ignored.push(relative_path(relative));
        }
        Ok(_) => {
            for name in HOST_MANAGED_DIRECTORIES {
                if workspace.join(name).is_dir() {
                    ignored.push((*name).to_string());
                }
            }
        }
        Err(_) => {}
    }
    ignored.sort();
    ignored.dedup();
    ignored
}

fn relative_path(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn file_sha256(path: &Path) -> anyhow::Result<String> {
    let mut file = std::fs::File::open(path)
        .with_context(|| format!("read follow-up workspace file {}", path.display()))?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; SNAPSHOT_HASH_BUFFER_BYTES];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn write_immutable_json(path: &Path, value: &FollowUpBaseline) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create follow-up baseline directory {}", parent.display()))?;
    }
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    if path.exists() {
        let existing = std::fs::read(path)
            .with_context(|| format!("read existing follow-up baseline {}", path.display()))?;
        if existing != bytes {
            bail!("follow-up baseline collision or stale baseline");
        }
        return Ok(());
    }
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .with_context(|| format!("create follow-up baseline {}", path.display()))?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    Ok(())
}

fn string<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_entry(contents: &str) -> SnapshotEntry {
        SnapshotEntry {
            kind: "file".to_string(),
            sha256: Some(format!("{:x}", Sha256::digest(contents.as_bytes()))),
            link_target: None,
            bytes: Some(contents.len() as u64),
        }
    }

    #[test]
    fn diff_reports_added_deleted_modified_moved_kind_and_link_target_changes() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("src/main.py"), "print('one')\n").unwrap();
        std::fs::write(root.join("src/old.py"), "print('same')\n").unwrap();
        std::fs::write(root.join("docs/guide.md"), "guide\n").unwrap();
        std::fs::write(root.join("kind.txt"), "plain\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("src/main.py", root.join("link")).unwrap();
        let limits = SnapshotLimits::default();
        let baseline = FollowUpBaseline {
            schema_version: BASELINE_SCHEMA_VERSION,
            directive_hash: format!("sha256:{}", "a".repeat(64)),
            directive_round: 1,
            directive_target_run_id: "run-001".to_string(),
            scope: FollowUpScope::any_file(),
            ignored_paths: Vec::new(),
            entries: snapshot_workspace(root, &[], limits).unwrap().entries,
            excluded_locations: Vec::new(),
        };

        std::fs::write(root.join("src/main.py"), "print('two')\n").unwrap();
        std::fs::write(root.join("src/new.py"), "new\n").unwrap();
        std::fs::remove_file(root.join("docs/guide.md")).unwrap();
        std::fs::rename(root.join("src/old.py"), root.join("src/moved.py")).unwrap();
        #[cfg(unix)]
        {
            std::fs::remove_file(root.join("kind.txt")).unwrap();
            std::os::unix::fs::symlink("src/main.py", root.join("kind.txt")).unwrap();
            std::fs::remove_file(root.join("link")).unwrap();
            std::os::unix::fs::symlink("src/moved.py", root.join("link")).unwrap();
        }
        #[cfg(not(unix))]
        {
            std::fs::write(root.join("kind.txt"), "plain two\n").unwrap();
        }

        let comparison = verify_workspace(root, &baseline, limits).unwrap();
        let changes = comparison
            .diff
            .changes
            .iter()
            .map(|change| {
                (
                    change.path.as_str(),
                    change.change,
                    change.previous_path.as_deref(),
                )
            })
            .collect::<Vec<_>>();
        assert!(changes.contains(&("src/main.py", FollowUpChangeKind::Modified, None)));
        assert!(changes.contains(&("src/new.py", FollowUpChangeKind::Added, None)));
        assert!(changes.contains(&("docs/guide.md", FollowUpChangeKind::Deleted, None)));
        assert!(changes.contains(&(
            "src/moved.py",
            FollowUpChangeKind::Moved,
            Some("src/old.py")
        )));
        #[cfg(unix)]
        {
            assert!(changes.contains(&("kind.txt", FollowUpChangeKind::KindChanged, None)));
            assert!(changes.contains(&("link", FollowUpChangeKind::LinkTargetChanged, None)));
        }
        assert!(comparison.diff.out_of_target_files.is_empty());
    }

    #[test]
    fn generated_output_is_excluded_by_path_shape_but_gitignored_files_are_not() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::write(root.join(".gitignore"), "ignored-only.txt\n").unwrap();
        std::fs::write(root.join("README.md"), "doc\n").unwrap();
        let baseline = FollowUpBaseline {
            schema_version: BASELINE_SCHEMA_VERSION,
            directive_hash: format!("sha256:{}", "b".repeat(64)),
            directive_round: 1,
            directive_target_run_id: "run-001".to_string(),
            scope: FollowUpScope::any_file(),
            ignored_paths: Vec::new(),
            entries: snapshot_workspace(root, &[], SnapshotLimits::default())
                .unwrap()
                .entries,
            excluded_locations: Vec::new(),
        };

        std::fs::create_dir_all(root.join("src/__pycache__")).unwrap();
        std::fs::write(root.join("src/__pycache__/main.pyc"), "cache").unwrap();
        std::fs::create_dir_all(root.join(".pytest_cache")).unwrap();
        std::fs::write(root.join(".pytest_cache/state"), "cache").unwrap();
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::fs::write(root.join("node_modules/pkg/index.js"), "dep").unwrap();
        std::fs::create_dir_all(root.join("build")).unwrap();
        std::fs::write(root.join("build/out.txt"), "build").unwrap();
        std::fs::write(root.join("ignored-only.txt"), "created\n").unwrap();

        let comparison = verify_workspace(root, &baseline, SnapshotLimits::default()).unwrap();
        assert_eq!(
            comparison.diff.changed_files,
            vec!["ignored-only.txt".to_string()]
        );
        assert_eq!(comparison.diff.changes[0].change, FollowUpChangeKind::Added);
        assert_eq!(
            comparison.excluded_locations,
            vec![
                ".pytest_cache".to_string(),
                "build".to_string(),
                "node_modules".to_string(),
                "src/__pycache__".to_string(),
            ]
        );
    }

    #[test]
    fn only_these_files_marks_out_of_target_changes() {
        let before = BTreeMap::from([
            ("README.md".to_string(), file_entry("doc")),
            ("src/greet/main.py".to_string(), file_entry("before")),
        ]);
        let after = BTreeMap::from([
            ("README.md".to_string(), file_entry("doc\nmore")),
            ("src/greet/main.py".to_string(), file_entry("after")),
        ]);
        let scope = FollowUpScope::only_these_files(["README.md".to_string()]).unwrap();
        let diff = diff_snapshots(&before, &after, &scope);
        assert_eq!(
            diff.out_of_target_files,
            vec!["src/greet/main.py".to_string()]
        );
        let message = out_of_target_message(&diff);
        assert!(
            message.contains("src/greet/main.py [out-of-target]"),
            "{message}"
        );
        assert!(message.contains("README.md"), "{message}");
    }

    #[test]
    fn snapshot_limits_stop_before_a_partial_snapshot_is_used() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        for index in 0..3 {
            std::fs::write(root.join(format!("file-{index}.txt")), "content\n").unwrap();
        }
        let too_many = SnapshotLimits {
            max_files: 2,
            max_total_bytes: 1024,
        };
        let error = snapshot_workspace(root, &[], too_many).unwrap_err();
        assert!(
            error.to_string().contains("file count limit of 2"),
            "{error}"
        );
        let too_large = SnapshotLimits {
            max_files: 10,
            max_total_bytes: 10,
        };
        let error = snapshot_workspace(root, &[], too_large).unwrap_err();
        assert!(
            error.to_string().contains("total size limit of 10 bytes"),
            "{error}"
        );
    }

    #[test]
    fn snapshot_does_not_follow_links_outside_the_work_folder() {
        let outer = tempfile::tempdir().unwrap();
        let outside = outer.path().join("outside.txt");
        std::fs::write(&outside, "outside\n").unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, root.join("outside-link")).unwrap();
            std::os::unix::fs::symlink(outer.path(), root.join("outside-dir")).unwrap();
        }
        let snapshot = snapshot_workspace(root, &[], SnapshotLimits::default()).unwrap();
        assert!(!snapshot.entries.contains_key("outside.txt"));
        #[cfg(unix)]
        {
            assert_eq!(snapshot.entries.len(), 2);
            assert_eq!(snapshot.entries["outside-link"].kind, "link");
            assert_eq!(snapshot.entries["outside-dir"].kind, "link");
        }
    }

    #[test]
    fn host_verdict_projection_distinguishes_pending_passed_and_failed() {
        let marker = json!({
            "event": "human_directive_continuation_started",
            "directive_hash": "sha256:abc",
            "directive_round": 1,
            "directive_target_run_id": "run-001",
            "host_verdict_required": true,
        });
        let child_full = json!({
            "event": "tui_command_stop",
            "ok": true,
            "status": "completed",
            "assurance_level": "full",
            "final_acceptance_status": "full_success",
            "effective_profile": "python-cli",
        });
        let running = vec![marker.clone()];
        assert_eq!(
            project_follow_up(&running).unwrap().state,
            FollowUpVerdictState::Running
        );
        let pending = vec![marker.clone(), child_full.clone()];
        assert_eq!(
            project_follow_up(&pending).unwrap().state,
            FollowUpVerdictState::Pending
        );
        let verdict = json!({
            "event": "follow_up_host_verdict",
            "directive_hash": "sha256:abc",
            "directive_round": 1,
            "directive_target_run_id": "run-001",
            "ok": true,
            "verdict": "passed",
            "stop_reason": "completed",
            "changed_files": ["README.md"],
            "changes": [{"path": "README.md", "change": "modified"}],
            "out_of_target_files": [],
            "excluded_locations": [],
            "permission": "any_file",
            "targets": [],
            "check_results": [{"id": "C1", "result": "passed"}],
        });
        let passed = vec![marker.clone(), child_full, verdict.clone()];
        let projection = project_follow_up(&passed).unwrap();
        assert_eq!(projection.state, FollowUpVerdictState::Passed);
        assert_eq!(projection.changed_files, vec!["README.md".to_string()]);
        assert_eq!(projection.check_results[0].result, "passed");

        let missing_child = vec![marker.clone(), verdict.clone()];
        assert_eq!(
            project_follow_up(&missing_child).unwrap().state,
            FollowUpVerdictState::Failed
        );
        let failed_verdict = json!({
            "event": "follow_up_host_verdict",
            "directive_hash": "sha256:abc",
            "directive_round": 1,
            "directive_target_run_id": "run-001",
            "ok": false,
            "verdict": "failed",
            "stop_reason": "follow-up changed files outside the confirmed targets",
            "changed_files": ["src/main.py"],
            "changes": [],
            "out_of_target_files": ["src/main.py"],
            "excluded_locations": [],
            "permission": "only_these_files",
            "targets": ["README.md"],
            "check_results": [],
        });
        let failed = vec![
            marker,
            json!({
                "event": "tui_command_stop",
                "ok": true,
                "status": "completed",
                "assurance_level": "full",
                "final_acceptance_status": "full_success",
            }),
            failed_verdict,
        ];
        assert_eq!(
            project_follow_up(&failed).unwrap().state,
            FollowUpVerdictState::Failed
        );
    }
}
