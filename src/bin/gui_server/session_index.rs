use std::collections::HashSet;
use std::path::Path;
use std::time::UNIX_EPOCH;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use commandagent::planner::pack::catalog::PackSource;
use commandagent::tui::boundary_shell::confirmation::{
    ConfirmationIdentity, PackSelection, load_latest_confirmation,
};
use commandagent::tui::boundary_shell::directive::follow_up_scope::{
    FollowUpVerdictState, project_follow_up,
};
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use super::AppState;
use super::session_diagnostics::{FailureDiagnostics, project as project_diagnostics};
use super::sessions::{
    FollowUpSummary, SessionError, display_event_interval, internal, require_trial,
    started_epoch_seconds,
};
use super::workspace_policy::LeaseSnapshot;

const MAX_SESSIONS: usize = 100;
const MAX_EVENTS_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Serialize)]
pub struct SessionIndex {
    sessions: Vec<SessionSummary>,
    lease: LeaseSnapshot,
}

#[derive(Debug, Serialize)]
struct SessionSummary {
    id: String,
    started_epoch_seconds: u64,
    modified_epoch_seconds: u64,
    gate: Option<&'static str>,
    status: String,
    profile: Option<String>,
    intent: Option<String>,
    failure_diagnostics: FailureDiagnostics,
    pack: Option<SessionPack>,
    segments: Vec<SessionSegmentSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    follow_up: Option<FollowUpSummary>,
}

#[derive(Debug, Clone, Serialize)]
struct SessionSegmentSummary {
    gate: Option<&'static str>,
    status: String,
}

#[derive(Debug, Serialize)]
struct SessionPack {
    id: String,
    version: String,
    hash: String,
    source: PackSource,
    source_label: &'static str,
}

#[derive(Debug)]
struct SessionProjection {
    gate: Option<&'static str>,
    status: String,
    failure_diagnostics: FailureDiagnostics,
    segments: Vec<SessionSegmentSummary>,
    follow_up: Option<FollowUpSummary>,
}

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<SessionIndex>, SessionError> {
    let workspace = require_trial(&state, &headers, false)?;
    let lease = state.trial_workspace.lease_snapshot().map_err(internal)?;
    let mut sessions = Vec::new();
    let mut seen = HashSet::new();
    for runs_root in commandagent::runtime_paths::run_read_dirs(&workspace) {
        let mut entries = match tokio::fs::read_dir(&runs_root).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(internal(format!("read {}: {error}", runs_root.display()))),
        };
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|error| internal(format!("read {}: {error}", runs_root.display())))?
        {
            let path = entry.path();
            let file_type = entry
                .file_type()
                .await
                .map_err(|error| internal(format!("inspect {}: {error}", path.display())))?;
            if !file_type.is_dir() || file_type.is_symlink() {
                continue;
            }
            let Some(id) = canonical_session_id(&entry.file_name().to_string_lossy()) else {
                continue;
            };
            let confirmation_root = path.join("state/boundary-confirmations");
            if !has_confirmation_record(&confirmation_root).await {
                continue;
            }
            if !seen.insert(id.clone()) {
                continue;
            }
            let events_path = path.join("events.jsonl");
            let running_under_lease =
                list_running_under_lease(&lease, &id, state.trial_processes.generation_for(&id));
            let projection =
                session_projection(&events_path, &workspace, running_under_lease).await;
            let started_epoch_seconds = started_epoch_seconds(&id, &path, &events_path).await;
            let confirmed = load_latest_confirmation(&confirmation_root).ok().flatten();
            sessions.push(SessionSummary {
                id,
                started_epoch_seconds,
                modified_epoch_seconds: modified_epoch_seconds(&path, &events_path).await,
                gate: projection.gate,
                status: projection.status,
                profile: confirmed
                    .as_ref()
                    .map(|record| record.identity().profile.clone()),
                intent: confirmed
                    .as_ref()
                    .map(|record| record.identity().intent.clone()),
                failure_diagnostics: projection.failure_diagnostics,
                pack: confirmed
                    .as_ref()
                    .and_then(|record| confirmed_pack(record.identity())),
                segments: projection.segments,
                follow_up: projection.follow_up,
            });
        }
    }
    let active_session = match &lease {
        LeaseSnapshot::Idle => None,
        LeaseSnapshot::Running { session_id } | LeaseSnapshot::RecoveryRequired { session_id } => {
            Some(session_id.as_str())
        }
    };
    sessions.sort_by(|left, right| {
        let left_is_active = active_session == Some(left.id.as_str());
        let right_is_active = active_session == Some(right.id.as_str());
        right_is_active
            .cmp(&left_is_active)
            .then_with(|| {
                right
                    .modified_epoch_seconds
                    .cmp(&left.modified_epoch_seconds)
            })
            .then_with(|| right.id.cmp(&left.id))
    });
    sessions.truncate(MAX_SESSIONS);
    Ok(Json(SessionIndex { sessions, lease }))
}

fn list_running_under_lease(
    lease: &LeaseSnapshot,
    session_id: &str,
    process_generation: Option<String>,
) -> bool {
    matches!(
        lease,
        LeaseSnapshot::Running { session_id: active } if active == session_id
    ) && process_generation.is_some()
}

fn confirmed_pack(identity: &ConfirmationIdentity) -> Option<SessionPack> {
    let PackSelection::Pinned {
        id,
        version,
        hash,
        source,
        ..
    } = &identity.pack
    else {
        return None;
    };
    Some(SessionPack {
        id: id.clone(),
        version: version.clone(),
        hash: hash.clone(),
        source: *source,
        source_label: source.japanese_label(),
    })
}

fn canonical_session_id(value: &str) -> Option<String> {
    let id = Uuid::parse_str(value).ok()?;
    (id.to_string() == value).then(|| value.to_string())
}

async fn has_confirmation_record(root: &Path) -> bool {
    if !tokio::fs::symlink_metadata(root)
        .await
        .is_ok_and(|metadata| metadata.file_type().is_dir())
    {
        return false;
    }
    let Ok(mut entries) = tokio::fs::read_dir(root).await else {
        return false;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) == Some("json")
            && entry
                .file_type()
                .await
                .is_ok_and(|file_type| file_type.is_file() && !file_type.is_symlink())
        {
            return true;
        }
    }
    false
}

async fn modified_epoch_seconds(run_root: &Path, events_path: &Path) -> u64 {
    let mut modified = metadata_modified(run_root).await;
    modified = modified.max(metadata_modified(events_path).await);
    modified
}

async fn metadata_modified(path: &Path) -> u64 {
    tokio::fs::symlink_metadata(path)
        .await
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

async fn session_projection(
    events_path: &Path,
    execution_root: &Path,
    running_under_lease: bool,
) -> SessionProjection {
    let metadata = match tokio::fs::symlink_metadata(events_path).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return SessionProjection {
                gate: Some("gate_2"),
                status: "starting".to_string(),
                failure_diagnostics: FailureDiagnostics::default(),
                segments: Vec::new(),
                follow_up: None,
            };
        }
        Err(_) => return unreadable_projection(),
    };
    if !metadata.file_type().is_file() || metadata.len() > MAX_EVENTS_BYTES {
        return unreadable_projection();
    }
    let Ok(text) = tokio::fs::read_to_string(events_path).await else {
        return unreadable_projection();
    };
    let mut saw_event = false;
    let mut terminal = None;
    let mut events = Vec::new();
    for (index, line) in text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .enumerate()
    {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            return unreadable_projection();
        };
        saw_event = true;
        let name = event.get("event").and_then(Value::as_str);
        if let Some("tui_command_stop" | "gui_trial_stop_completed") = name {
            let status = recorded_status(&event);
            terminal = Some((
                index,
                status.clone(),
                full_terminal_without_sheet(&event, status.as_deref()),
            ));
        }
        events.push(event);
    }
    if !saw_event {
        return SessionProjection {
            gate: Some("gate_2"),
            status: "starting".to_string(),
            failure_diagnostics: FailureDiagnostics::default(),
            segments: Vec::new(),
            follow_up: None,
        };
    }
    let (interval_start, _) = display_event_interval(&events);
    let current_events = &events[interval_start..];
    let follow_up = project_follow_up(&events);
    let follow_up_state = follow_up.as_ref().map(|projection| projection.state);
    let follow_up_summary = follow_up
        .as_ref()
        .map(|projection| FollowUpSummary::from_projection(projection, execution_root));
    let segments = session_segments(&events, running_under_lease);
    if running_under_lease && follow_up_state == Some(FollowUpVerdictState::Failed) {
        return SessionProjection {
            gate: Some("gate_2"),
            status: "running".to_string(),
            failure_diagnostics: FailureDiagnostics::default(),
            segments,
            follow_up: follow_up_summary,
        };
    }
    if follow_up_state == Some(FollowUpVerdictState::Pending) {
        return SessionProjection {
            gate: Some("gate_2"),
            status: "verdict_pending".to_string(),
            failure_diagnostics: FailureDiagnostics::default(),
            segments,
            follow_up: follow_up_summary,
        };
    }
    if follow_up_state == Some(FollowUpVerdictState::Failed) {
        let later_run_ended = follow_up.as_ref().is_some_and(|projection| {
            projection.later_run_started && !projection.later_run_running
        });
        let later_run_failed = later_run_ended
            && current_events
                .iter()
                .rev()
                .find(|event| {
                    matches!(
                        event.get("event").and_then(Value::as_str),
                        Some("tui_command_stop" | "gui_trial_stop_completed")
                    )
                })
                .is_some_and(super::sessions::terminal_failed_event);
        let mut failure_diagnostics = project_diagnostics(current_events);
        if !later_run_failed {
            failure_diagnostics.stop_reason = follow_up
                .as_ref()
                .and_then(|projection| projection.stop_reason.as_deref())
                .map(|value| super::public_projection::text(value, execution_root));
        }
        failure_diagnostics.redact_execution_root(execution_root);
        return SessionProjection {
            gate: Some("gate_4"),
            status: "failed".to_string(),
            failure_diagnostics,
            segments,
            follow_up: follow_up_summary,
        };
    }
    let passed_follow_up = follow_up_state == Some(FollowUpVerdictState::Passed);
    if running_under_lease && !passed_follow_up {
        return SessionProjection {
            gate: Some("gate_2"),
            status: "running".to_string(),
            failure_diagnostics: FailureDiagnostics::default(),
            segments,
            follow_up: follow_up_summary,
        };
    }
    let terminal_is_current = terminal
        .as_ref()
        .is_some_and(|(terminal_index, _, _)| *terminal_index >= interval_start);
    if !terminal_is_current {
        return SessionProjection {
            gate: Some("gate_2"),
            status: "running".to_string(),
            failure_diagnostics: FailureDiagnostics::default(),
            segments,
            follow_up: follow_up_summary,
        };
    }
    let full = terminal.as_ref().is_some_and(|(_, _, full)| *full);
    let run_stop_status = current_events
        .iter()
        .rev()
        .find(|event| event.get("event").and_then(Value::as_str) == Some("run_stop"))
        .and_then(recorded_status);
    let status = terminal
        .and_then(|(_, status, _)| status)
        .or(run_stop_status)
        .unwrap_or_else(|| "running".to_string());
    let mut failure_diagnostics = project_diagnostics(current_events);
    failure_diagnostics.redact_execution_root(execution_root);
    SessionProjection {
        gate: Some(if full { "gate_3" } else { "gate_4" }),
        status,
        failure_diagnostics,
        segments,
        follow_up: follow_up_summary,
    }
}

fn unreadable_projection() -> SessionProjection {
    SessionProjection {
        gate: None,
        status: "unreadable".to_string(),
        failure_diagnostics: FailureDiagnostics::default(),
        segments: Vec::new(),
        follow_up: None,
    }
}

fn session_segments(events: &[Value], running_under_lease: bool) -> Vec<SessionSegmentSummary> {
    let mut starts = vec![0usize];
    let mut terminal_since_boundary = false;
    for (index, event) in events.iter().enumerate() {
        let name = event.get("event").and_then(Value::as_str);
        if name == Some("human_directive_continuation_started") {
            starts.push(index);
            terminal_since_boundary = false;
        } else if matches!(name, Some("run_start" | "tui_command_start")) && terminal_since_boundary
        {
            starts.push(index);
            terminal_since_boundary = false;
        }
        if let Some("tui_command_stop" | "gui_trial_stop_completed") = name {
            terminal_since_boundary = true;
        } else if name == Some("run_stop") {
            terminal_since_boundary = true;
        }
    }
    let mut slices = Vec::new();
    for (position, start) in starts.iter().copied().enumerate() {
        let end = starts
            .get(position + 1)
            .copied()
            .unwrap_or(events.len())
            .min(events.len());
        let start = start.min(end);
        let slice = &events[start..end];
        if slice.iter().all(is_boundary_marker) {
            continue;
        }
        slices.push(slice);
    }
    let last = slices.len().checked_sub(1);
    slices
        .iter()
        .enumerate()
        .map(|(index, slice)| {
            if running_under_lease
                && Some(index) == last
                && !slice.iter().any(is_segment_stop_event)
            {
                return SessionSegmentSummary {
                    gate: Some("gate_2"),
                    status: "running".to_string(),
                };
            }
            segment_result(slice)
        })
        .collect()
}

fn is_segment_stop_event(event: &Value) -> bool {
    matches!(
        event.get("event").and_then(Value::as_str),
        Some(
            "tui_command_stop" | "gui_trial_stop_completed" | "run_stop" | "follow_up_host_verdict"
        )
    )
}

fn is_boundary_marker(event: &Value) -> bool {
    matches!(
        event.get("event").and_then(Value::as_str),
        Some("human_directive_continuation_started" | "tui_command_start")
    )
}

fn segment_result(events: &[Value]) -> SessionSegmentSummary {
    if let Some(projection) = project_follow_up(events) {
        match projection.state {
            FollowUpVerdictState::Pending => {
                return SessionSegmentSummary {
                    gate: Some("gate_2"),
                    status: "verdict_pending".to_string(),
                };
            }
            FollowUpVerdictState::Failed => {
                return SessionSegmentSummary {
                    gate: Some("gate_4"),
                    status: "failed".to_string(),
                };
            }
            FollowUpVerdictState::Passed | FollowUpVerdictState::Running => {}
        }
    }
    if let Some(event) = events.iter().rev().find(|event| {
        matches!(
            event.get("event").and_then(Value::as_str),
            Some("tui_command_stop" | "gui_trial_stop_completed")
        )
    }) {
        let event_status = recorded_status(event);
        let full = full_terminal_without_sheet(event, event_status.as_deref());
        let status = event_status
            .or_else(|| latest_run_stop_status(events))
            .unwrap_or_else(|| "running".to_string());
        return SessionSegmentSummary {
            gate: Some(if full { "gate_3" } else { "gate_4" }),
            status,
        };
    }
    if let Some(event) = events
        .iter()
        .rev()
        .find(|event| event.get("event").and_then(Value::as_str) == Some("run_stop"))
    {
        let status = recorded_status(event)
            .or_else(|| {
                event
                    .get("ok")
                    .and_then(Value::as_bool)
                    .map(|ok| if ok { "completed" } else { "failed" }.to_string())
            })
            .unwrap_or_else(|| "failed".to_string());
        let full = full_terminal_without_sheet(event, Some(&status));
        return SessionSegmentSummary {
            gate: Some(if full { "gate_3" } else { "gate_4" }),
            status,
        };
    }
    for event in events.iter().rev() {
        if let Some(status) = segment_failure_status(event) {
            return SessionSegmentSummary {
                gate: Some("gate_4"),
                status,
            };
        }
        if event.get("ok").and_then(Value::as_bool).is_some() || recorded_status(event).is_some() {
            break;
        }
    }
    SessionSegmentSummary {
        gate: Some("gate_2"),
        status: "running".to_string(),
    }
}

fn latest_run_stop_status(events: &[Value]) -> Option<String> {
    events
        .iter()
        .rev()
        .find(|event| event.get("event").and_then(Value::as_str) == Some("run_stop"))
        .and_then(recorded_status)
}

fn segment_failure_status(event: &Value) -> Option<String> {
    let status = recorded_status(event);
    let terminal_status = event
        .get("terminal_status")
        .and_then(Value::as_str)
        .filter(|status| is_failure_status(status))
        .map(str::to_string);
    let ok_failed = event.get("ok").and_then(Value::as_bool) == Some(false);
    let status_failed =
        status.as_deref().is_some_and(is_failure_status) || terminal_status.is_some();
    if !(ok_failed || status_failed) {
        return None;
    }
    Some(
        status
            .or(terminal_status)
            .unwrap_or_else(|| "failed".to_string()),
    )
}

fn is_failure_status(status: &str) -> bool {
    matches!(
        status,
        "failed" | "interrupted" | "aborted" | "incomplete" | "partial" | "unreadable"
    )
}

fn full_terminal_without_sheet(event: &Value, status: Option<&str>) -> bool {
    event.get("ok").and_then(Value::as_bool) == Some(true)
        && status == Some("completed")
        && event.get("assurance_level").and_then(Value::as_str) == Some("full")
        && matches!(
            event.get("final_acceptance_status").and_then(Value::as_str),
            Some("full" | "full_success" | "completed")
        )
}

fn recorded_status(event: &Value) -> Option<String> {
    event
        .get("status")
        .and_then(Value::as_str)
        .filter(|status| {
            !status.is_empty()
                && status.len() <= 64
                && status
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        })
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn initial_stop() -> Value {
        serde_json::json!({
            "event": "tui_command_stop",
            "ok": true,
            "status": "completed",
            "assurance_level": "full",
            "final_acceptance_status": "full_success",
        })
    }

    fn marker() -> Value {
        serde_json::json!({
            "event": "human_directive_continuation_started",
            "directive_hash": "sha256:aaa",
            "directive_round": 1,
            "directive_target_run_id": "run-001",
            "host_verdict_required": true,
        })
    }

    fn child_stop() -> Value {
        serde_json::json!({
            "event": "tui_command_stop",
            "ok": true,
            "status": "completed",
            "assurance_level": "full",
            "final_acceptance_status": "full_success",
            "effective_profile": "python-cli",
        })
    }

    fn verdict(ok: bool) -> Value {
        serde_json::json!({
            "event": "follow_up_host_verdict",
            "directive_hash": "sha256:aaa",
            "directive_round": 1,
            "directive_target_run_id": "run-001",
            "ok": ok,
            "verdict": if ok { "passed" } else { "failed" },
            "stop_reason": if ok { "completed" } else { "src/main.py [out-of-target]" },
            "changed_files": ["src/main.py"],
            "changed_file_count": 1,
            "changes": [{"path": "src/main.py", "change": "modified"}],
            "out_of_target_files": if ok { serde_json::json!([]) } else { serde_json::json!(["src/main.py"]) },
            "out_of_target_count": if ok { 0 } else { 1 },
            "excluded_locations": [],
            "permission": "only_these_files",
            "targets": ["README.md"],
            "check_results": [],
        })
    }

    fn end(ok: bool) -> Value {
        serde_json::json!({
            "event": "human_directive_continuation_stopped",
            "directive_hash": "sha256:aaa",
            "directive_round": 1,
            "directive_target_run_id": "run-001",
            "ok": ok,
        })
    }

    #[test]
    fn session_segments_use_the_follow_up_host_verdict() {
        let pending = vec![initial_stop(), marker(), child_stop()];
        let segments = session_segments(&pending, false);
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[1].status, "verdict_pending");
        assert_eq!(segments[1].gate, Some("gate_2"));

        let passed = vec![
            initial_stop(),
            marker(),
            child_stop(),
            verdict(true),
            end(true),
        ];
        let segments = session_segments(&passed, false);
        assert_eq!(segments[1].status, "completed");
        assert_eq!(segments[1].gate, Some("gate_3"));

        let failed = vec![
            initial_stop(),
            marker(),
            child_stop(),
            verdict(false),
            end(false),
        ];
        let segments = session_segments(&failed, false);
        assert_eq!(segments[1].status, "failed");
        assert_eq!(segments[1].gate, Some("gate_4"));
    }

    #[tokio::test]
    async fn session_projection_uses_the_follow_up_host_verdict_for_each_state() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("events.jsonl");
        let write = |events: &[Value]| {
            std::fs::write(
                &path,
                events
                    .iter()
                    .map(|value| value.to_string())
                    .collect::<Vec<_>>()
                    .join("\n")
                    + "\n",
            )
            .unwrap();
        };
        write(&[initial_stop(), marker(), child_stop()]);
        let projection = session_projection(&path, temp.path(), false).await;
        assert_eq!(projection.status, "verdict_pending");
        assert_eq!(projection.gate, Some("gate_2"));
        assert!(projection.follow_up.is_some());

        write(&[
            initial_stop(),
            marker(),
            child_stop(),
            verdict(false),
            end(false),
        ]);
        let projection = session_projection(&path, temp.path(), false).await;
        assert_eq!(projection.status, "failed");
        assert_eq!(projection.gate, Some("gate_4"));
        assert_eq!(
            projection.failure_diagnostics.stop_reason.as_deref(),
            Some("src/main.py [out-of-target]")
        );

        write(&[initial_stop(), marker(), child_stop(), verdict(true)]);
        let projection = session_projection(&path, temp.path(), false).await;
        assert_eq!(projection.status, "verdict_pending");
        assert_eq!(projection.gate, Some("gate_2"));

        write(&[
            initial_stop(),
            marker(),
            child_stop(),
            verdict(true),
            end(true),
        ]);
        let projection = session_projection(&path, temp.path(), false).await;
        assert_eq!(projection.status, "completed");
        assert_eq!(projection.gate, Some("gate_3"));
    }

    #[test]
    fn list_running_lease_requires_the_current_process_generation() {
        let live = LeaseSnapshot::Running {
            session_id: "session-a".to_string(),
        };
        assert!(list_running_under_lease(
            &live,
            "session-a",
            Some("generation-a".to_string())
        ));
        assert!(!list_running_under_lease(&live, "session-a", None));
        assert!(!list_running_under_lease(
            &live,
            "session-b",
            Some("generation-b".to_string())
        ));
        assert!(!list_running_under_lease(
            &LeaseSnapshot::RecoveryRequired {
                session_id: "session-a".to_string(),
            },
            "session-a",
            Some("generation-a".to_string())
        ));
        assert!(!list_running_under_lease(
            &LeaseSnapshot::Idle,
            "session-a",
            Some("generation-a".to_string())
        ));
    }

    #[tokio::test]
    async fn later_run_reports_running_success_and_failure_with_pending_follow_up() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("events.jsonl");
        let write = |events: &[Value]| {
            std::fs::write(
                &path,
                events
                    .iter()
                    .map(|value| value.to_string())
                    .collect::<Vec<_>>()
                    .join("\n")
                    + "\n",
            )
            .unwrap();
        };
        let unresolved = || {
            vec![
                initial_stop(),
                marker(),
                child_stop(),
                verdict(false),
                end(false),
            ]
        };
        write(&unresolved());
        let projection = session_projection(&path, temp.path(), true).await;
        assert_eq!(projection.status, "running");
        assert_eq!(projection.gate, Some("gate_2"));
        let projection = session_projection(&path, temp.path(), false).await;
        assert_eq!(projection.status, "failed");
        assert_eq!(projection.gate, Some("gate_4"));
        let mut running = unresolved();
        running.push(serde_json::json!({"event": "run_start"}));
        write(&running);
        let projection = session_projection(&path, temp.path(), false).await;
        assert_eq!(projection.status, "running");
        assert_eq!(projection.gate, Some("gate_2"));
        let follow_up = serde_json::to_value(&projection.follow_up).unwrap();
        assert_eq!(follow_up["state"], "running");
        assert!(follow_up["stop_reason"].is_null());

        let mut failed = running.clone();
        failed.push(serde_json::json!({
            "event": "tui_command_stop",
            "ok": false,
            "status": "failed",
            "stop_reason": "later run failed",
            "effective_profile": "python-cli",
        }));
        write(&failed);
        let projection = session_projection(&path, temp.path(), false).await;
        assert_eq!(projection.status, "failed");
        assert_eq!(projection.gate, Some("gate_4"));
        assert_eq!(
            projection.failure_diagnostics.stop_reason.as_deref(),
            Some("later run failed")
        );
        let follow_up = serde_json::to_value(&projection.follow_up).unwrap();
        assert!(
            follow_up["stop_reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("follow-up confirmation still pending")),
            "{follow_up}"
        );

        let mut succeeded = unresolved();
        succeeded.push(serde_json::json!({"event": "run_start"}));
        succeeded.push(serde_json::json!({
            "event": "tui_command_stop",
            "ok": true,
            "status": "completed",
            "assurance_level": "full",
            "final_acceptance_status": "full_success",
            "effective_profile": "python-cli",
            "stop_reason": "completed",
        }));
        write(&succeeded);
        let projection = session_projection(&path, temp.path(), false).await;
        assert_ne!(projection.status, "completed");
        assert_eq!(projection.status, "failed");
        assert_eq!(projection.gate, Some("gate_4"));
        assert!(
            projection
                .failure_diagnostics
                .stop_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("follow-up confirmation still pending")),
            "{:?}",
            projection.failure_diagnostics
        );
        let projection = session_projection(&path, temp.path(), true).await;
        assert_eq!(projection.status, "running");
        assert_eq!(projection.gate, Some("gate_2"));
    }
}
