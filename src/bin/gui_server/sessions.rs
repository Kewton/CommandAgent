use std::collections::BTreeMap;
use std::path::{Path as FilePath, PathBuf};
use std::time::UNIX_EPOCH;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use commandagent::eval_events::failure_explanation::{
    BoundedText, FailureExplanation, ProjectionContext, WorkspaceState, project as project_failure,
};
use commandagent::tui::boundary_shell::confirmation::{
    ConfirmationIdentity, load_latest_confirmation,
};
use commandagent::tui::boundary_shell::directive::follow_up_scope::{
    FollowUpProjection, FollowUpVerdictState, project_follow_up,
};
use commandagent::tui::boundary_shell::sheet;
use commandagent::tui::boundary_shell::{BoundaryShell, BoundaryState};
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use super::AppState;
use super::error_response::GuiError;
use super::session_diagnostics::{FailureDiagnostics, project as project_diagnostics};
use super::session_paths::{SessionPaths, WorkingDirectoryState, relative_path};
use super::trial_access::AccessError;

const MAX_EVENTS_BYTES: u64 = 4 * 1024 * 1024;
const RECOVERY_PLAN_PATH_MAX_CHARS: usize = 512;
const STATUS_PROJECTION_REVISION: &str = "2026-08-25-phase-timing-v1";
const PREVIOUS_RUN_RECOVERY_PLAN_NOTICE_JA: &str =
    "この Recovery Plan は前回の実行で記録されたものです。";
const PREVIOUS_RUN_RECOVERY_PLAN_NOTICE_EN: &str =
    "This Recovery Plan was recorded by a previous execution, not the current execution interval.";

#[derive(Debug, Clone, Serialize)]
pub struct PhaseStatus {
    id: String,
    index: u64,
    total: u64,
    stage: String,
    status: String,
    started_at_epoch_ms: Option<u64>,
    ended_at_epoch_ms: Option<u64>,
    duration_ms: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct PolledSession {
    id: String,
    process_generation: Option<String>,
    started_epoch_seconds: u64,
    average_duration_seconds: Option<f64>,
    gate: String,
    status: String,
    verdict: Option<String>,
    assurance: Option<String>,
    assurance_reason: Option<String>,
    stop_reason: Option<String>,
    failure_diagnostics: FailureDiagnostics,
    failure_explanation: Option<FailureExplanation>,
    next_action: Option<String>,
    phases: Vec<PhaseStatus>,
    wall_duration_ms: Option<u64>,
    total_processing_duration_ms: Option<u64>,
    task_progress: super::session_tasks::TaskProgress,
    event_count: usize,
    acceptance_sheet: Option<String>,
    section5: Option<String>,
    events_path: String,
    identity: ConfirmationIdentity,
    recovery_auto_run: RecoveryAutoRunStatus,
    recovery_manual_run: RecoveryManualRunStatus,
    recovery_plan: RecoveryPlanStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    follow_up: Option<FollowUpSummary>,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct FollowUpSummary {
    state: &'static str,
    permission: String,
    targets: Vec<String>,
    changed_files: Vec<String>,
    changed_file_count: usize,
    changes: Vec<FollowUpChangeSummary>,
    out_of_target_files: Vec<String>,
    out_of_target_count: usize,
    excluded_locations: Vec<String>,
    check_results: Vec<CheckResultSummary>,
    stop_reason: Option<String>,
    confirmed: bool,
    inspection_incomplete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    confirmation_source: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct FollowUpChangeSummary {
    path: String,
    change: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct CheckResultSummary {
    id: String,
    result: String,
}

impl FollowUpSummary {
    pub(super) fn from_projection(
        projection: &FollowUpProjection,
        execution_root: &FilePath,
    ) -> Self {
        let redact = |value: &str| super::public_projection::text(value, execution_root);
        Self {
            state: projection.state.as_str(),
            permission: projection.permission.as_str().to_string(),
            targets: projection
                .targets
                .iter()
                .map(|value| redact(value))
                .collect(),
            changed_files: projection
                .changed_files
                .iter()
                .map(|value| redact(value))
                .collect(),
            changed_file_count: projection.changed_file_count,
            changes: projection
                .changes
                .iter()
                .map(|change| FollowUpChangeSummary {
                    path: redact(&change.path),
                    change: change.change.as_str(),
                    previous_path: change.previous_path.as_deref().map(redact),
                })
                .collect(),
            out_of_target_files: projection
                .out_of_target_files
                .iter()
                .map(|value| redact(value))
                .collect(),
            out_of_target_count: projection.out_of_target_count,
            excluded_locations: projection
                .excluded_locations
                .iter()
                .map(|value| redact(value))
                .collect(),
            check_results: projection
                .check_results
                .iter()
                .map(|check| CheckResultSummary {
                    id: redact(&check.id),
                    result: check.result.clone(),
                })
                .collect(),
            stop_reason: projection.stop_reason.as_deref().map(redact),
            confirmed: projection.confirmed,
            inspection_incomplete: projection.inspection_incomplete,
            confirmation_source: projection.confirmation_source.as_deref().map(redact),
        }
    }
}

#[derive(Debug, Default, Serialize)]
struct RecoveryAutoRunStatus {
    current: u64,
    used: u64,
    limit: u64,
    stop_reason: Option<String>,
}

#[derive(Debug, Default, Serialize)]
struct RecoveryManualRunStatus {
    count: u64,
}

#[derive(Debug, Default, Serialize)]
struct RecoveryPlanStatus {
    runnable: bool,
    path: Option<BoundedText>,
    from_previous_run: bool,
    previous_run_notice: Option<RecoveryPlanNotice>,
}

#[derive(Debug, Serialize)]
struct RecoveryPlanNotice {
    ja: &'static str,
    en: &'static str,
}

pub type SessionError = GuiError;

pub async fn workspace_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<super::workspace_policy::LeaseSnapshot>, SessionError> {
    require_trial(&state, &headers, false)?;
    state
        .trial_workspace
        .lease_snapshot()
        .map(Json)
        .map_err(internal)
}

pub async fn status(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, SessionError> {
    let workspace = require_trial(&state, &headers, false)?;
    require_session_id(&id)?;
    let paths = SessionPaths::existing(&workspace, &id)
        .map_err(internal)?
        .ok_or_else(|| not_found("session run was not found"))?;
    let confirmed = load_latest_confirmation(&paths.confirmation_root())
        .map_err(internal)?
        .ok_or_else(|| not_found("session confirmation was not found"))?;
    let events_path = paths.events_path();
    let process_generation = state.trial_processes.generation_for(&id);
    let etag = status_etag(
        confirmed.card_hash(),
        &events_path,
        process_generation.as_deref(),
    )
    .await?;
    if if_none_match(&headers, &etag) {
        return Ok(status_response(StatusCode::NOT_MODIFIED, &etag));
    }
    let text = read_events(&events_path).await?;
    let events = parse_events(&text)?;
    let follow_up = project_follow_up(&events);
    let follow_up_state = follow_up.as_ref().map(|projection| projection.state);
    let process_alive_current = process_generation.is_some();
    let (follow_up_pending, follow_up_running, follow_up_failed) =
        follow_up_visibility(follow_up_state, process_alive_current);
    let (current_event_start, interval_index) = display_event_interval(&events);
    let continuation_index = current_event_start.checked_sub(1);
    let current_events = &events[current_event_start..];
    let cli_terminal = latest_event(current_events, "tui_command_stop");
    let terminal = latest_terminal_event(current_events);
    let run_stop = latest_event(current_events, "run_stop");
    let terminal_is_current = terminal.is_some() && process_generation.is_none();
    let terminal_seen = terminal_is_current && !follow_up_pending && !follow_up_running;
    let mut terminal_details = current_terminal_details(&events, continuation_index, terminal_seen);
    redact_terminal_details(&mut terminal_details, &workspace);
    let mut failure_diagnostics = if terminal_seen {
        project_diagnostics(current_events)
    } else {
        FailureDiagnostics::default()
    };
    let later_run_ended = follow_up
        .as_ref()
        .is_some_and(|projection| projection.later_run_started && !projection.later_run_running);
    let later_run_failed =
        later_run_ended && cli_terminal.or(terminal).is_some_and(terminal_failed_event);
    let preserve_later_reason = follow_up_failed && later_run_failed;
    if follow_up_failed
        && !preserve_later_reason
        && let Some(projection) = &follow_up
    {
        failure_diagnostics.stop_reason = projection
            .stop_reason
            .as_deref()
            .map(|value| super::public_projection::text(value, &workspace));
    }
    failure_diagnostics.redact_execution_root(&workspace);
    let workspace_state = match paths.execution_workspace_state() {
        Ok(WorkingDirectoryState::Available) => WorkspaceState::Available,
        Ok(WorkingDirectoryState::Missing) => WorkspaceState::Missing,
        Err(_) => WorkspaceState::Unknown,
    };
    let mut failure_explanation = if terminal_seen {
        display_failure_explanation(current_events, interval_index, workspace_state)
    } else {
        None
    };
    if let Some(explanation) = &mut failure_explanation {
        explanation.transform_text(|value| super::public_projection::text(value, &workspace));
    }
    let recovery_plan = recovery_plan_status(
        &paths,
        &events,
        &events_path,
        current_event_start,
        &workspace,
    );
    let mut stop_reason = failure_diagnostics
        .stop_reason
        .as_ref()
        .filter(|reason| reason.as_str() != "completed")
        .cloned()
        .or(terminal_details.stop_reason);
    if follow_up_pending {
        stop_reason = Some("verdict_pending".to_string());
    } else if follow_up_failed && !preserve_later_reason {
        stop_reason = follow_up
            .as_ref()
            .and_then(|projection| projection.stop_reason.clone())
            .map(|value| super::public_projection::text(&value, &workspace))
            .or(stop_reason);
    }
    let command_succeeded = if follow_up_pending || follow_up_running || follow_up_failed {
        false
    } else {
        cli_terminal
            .and_then(|event| event.get("ok"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    let mut generated = cli_terminal
        .filter(|_| terminal_seen)
        .map(|_| {
            sheet::generate_or_failed_fallback(
                confirmed.identity(),
                Some(&events_path),
                command_succeeded,
                follow_up_failed,
            )
            .map(|(sheet, _unmeasured_complete)| sheet)
        })
        .transpose()
        .map_err(internal)?;
    if let Some(sheet) = &mut generated {
        sheet.markdown = super::public_projection::text(&sheet.markdown, &workspace);
        sheet.section5 = sheet
            .section5
            .take()
            .map(|section| super::public_projection::text(section, &workspace));
    }
    let mut verdict = failure_explanation
        .as_ref()
        .and_then(FailureExplanation::effective_final_acceptance_status)
        .or_else(|| {
            terminal_seen
                .then(|| project_verdict(current_events))
                .flatten()
        })
        .or_else(|| terminal.and_then(|event| string(event, "assurance_level")))
        .map(str::to_string);
    let mut assurance = cli_terminal
        .filter(|_| terminal_seen)
        .and_then(|event| string(event, "assurance_level"))
        .map(str::to_string);
    if follow_up_pending || follow_up_running {
        verdict = None;
        assurance = None;
        terminal_details.assurance_reason = None;
    } else if follow_up_failed {
        verdict = Some("failed".to_string());
        assurance = Some("failed".to_string());
    }
    let mut gate = match generated.as_ref() {
        Some(sheet) if sheet.full => "gate_3",
        Some(_) => "gate_4",
        None if terminal_seen => "gate_4",
        None => "gate_2",
    };
    if follow_up_pending || follow_up_running {
        gate = "gate_2";
    } else if follow_up_failed {
        gate = "gate_4";
    }
    let mut status = if terminal_is_current && !follow_up_pending && !follow_up_running {
        terminal
            .and_then(|event| string(event, "status"))
            .or_else(|| run_stop.and_then(|event| string(event, "status")))
            .unwrap_or("running")
    } else if events.is_empty() {
        "starting"
    } else {
        "running"
    };
    if follow_up_pending {
        status = "verdict_pending";
    } else if follow_up_failed {
        status = "failed";
    }
    let started_epoch_seconds = started_epoch_seconds(&id, paths.run_root(), &events_path).await;
    let average_duration_seconds =
        super::gate_one::average_duration_seconds(&state.runs_root, confirmed.identity()).await?;
    let phases = phase_statuses(current_events);
    let wall_duration_ms = wall_duration_ms(current_events);
    let total_processing_duration_ms = total_processing_duration_ms(current_events, &phases);
    let state_root = paths.state_root();
    let recovery_manual_run = RecoveryManualRunStatus {
        count: manual_recovery_run_count(&state_root).await,
    };
    let session = PolledSession {
        process_generation,
        id,
        started_epoch_seconds,
        average_duration_seconds,
        gate: gate.to_string(),
        status: status.to_string(),
        verdict,
        assurance,
        assurance_reason: terminal_details.assurance_reason,
        stop_reason,
        failure_diagnostics,
        failure_explanation,
        next_action: terminal_details.next_action,
        phases,
        wall_duration_ms,
        total_processing_duration_ms,
        task_progress: super::session_tasks::project(&events, terminal_is_current),
        event_count: events.len(),
        acceptance_sheet: generated.as_ref().map(|sheet| sheet.markdown.clone()),
        section5: generated.and_then(|sheet| sheet.section5),
        events_path: relative_path(&workspace, &events_path),
        identity: super::public_projection::identity(confirmed.identity(), &workspace),
        recovery_auto_run: recovery_auto_run_status(current_events, confirmed.identity()),
        recovery_manual_run,
        recovery_plan,
        follow_up: follow_up
            .as_ref()
            .map(|projection| FollowUpSummary::from_projection(projection, &workspace)),
    };
    let mut response = Json(session).into_response();
    insert_status_headers(&mut response, &etag);
    Ok(response)
}

fn recovery_auto_run_status(
    events: &[Value],
    identity: &ConfirmationIdentity,
) -> RecoveryAutoRunStatus {
    let latest = events.iter().rev().find(|event| {
        string(event, "event").is_some_and(|name| name.starts_with("recovery_plan_auto_run_"))
    });
    RecoveryAutoRunStatus {
        current: latest
            .and_then(|event| event.get("recovery_plan_auto_run_current"))
            .and_then(Value::as_u64)
            .unwrap_or(0),
        used: latest
            .and_then(|event| event.get("recovery_plan_auto_runs_used"))
            .and_then(Value::as_u64)
            .unwrap_or(0),
        limit: latest
            .and_then(|event| event.get("recovery_plan_auto_runs"))
            .and_then(Value::as_u64)
            .unwrap_or(identity.recovery_plan_auto_runs.into()),
        stop_reason: latest
            .and_then(|event| string(event, "recovery_plan_auto_run_stop_reason"))
            .map(str::to_string),
    }
}

async fn manual_recovery_run_count(state_root: &FilePath) -> u64 {
    let root = state_root.join("boundary-recovery-run-confirmations");
    let mut entries = match tokio::fs::read_dir(&root).await {
        Ok(entries) => entries,
        Err(_) => return 0,
    };
    let mut count = 0;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) == Some("json")
            && entry
                .file_type()
                .await
                .is_ok_and(|file_type| file_type.is_file() && !file_type.is_symlink())
        {
            count += 1;
        }
    }
    count
}

fn display_failure_explanation(
    events: &[Value],
    interval_index: usize,
    workspace_state: WorkspaceState,
) -> Option<FailureExplanation> {
    let context = ProjectionContext::new(interval_index, workspace_state);
    if let Some(explanation) = project_failure(events, context) {
        return Some(explanation);
    }
    let index = events
        .iter()
        .rposition(|event| string(event, "event") == Some("gui_trial_stop_completed"))?;
    let mut projected = events.to_vec();
    let Value::Object(object) = &mut projected[index] else {
        return None;
    };
    object.insert(
        "event".to_string(),
        Value::String("tui_command_stop".to_string()),
    );
    let mut explanation = project_failure(&projected, context)?;
    if let Some(terminal_code) = explanation.technical.machine_codes.items.first_mut()
        && terminal_code.value == "tui_command_stop"
    {
        terminal_code.value = "gui_trial_stop_completed".to_string();
    }
    Some(explanation)
}

fn recovery_plan_status(
    paths: &SessionPaths,
    events: &[Value],
    events_path: &FilePath,
    display_event_start: usize,
    execution_root: &FilePath,
) -> RecoveryPlanStatus {
    let (permission_start, _) = current_event_interval(events);
    let permission_events = &events[permission_start..];
    let terminal_ready = matches!(current_terminal_state(events), CurrentTerminalState::Ready);
    // Original: src/tui/boundary_shell/recovery_run.rs::require_treatment_allows_run; parity: recovery_plan_runnable_matches_recovery_proposal_api_for_each_state.
    let treatment_ready = recovery_treatment_allows_run(permission_events);
    let latest_stop = commandagent::eval_events::latest_tui_command_stop_event(Some(events_path));
    // Original: src/tui/boundary_shell/recovery_run.rs::current_plan (failed terminal check); parity: recovery_plan_runnable_matches_recovery_proposal_api_for_each_state.
    let latest_failed = latest_stop
        .as_ref()
        .and_then(|event| event.get("ok").and_then(Value::as_bool))
        == Some(false);
    // Original: src/tui/boundary_shell/recovery_run.rs::current_plan (plan path lookup); parity: recovery_plan_runnable_matches_recovery_proposal_api_for_each_state.
    let raw_plan_path = latest_stop
        .as_ref()
        .and_then(|event| string(event, "recovery_ultra_plan_path"))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    // Original: src/bin/gui_server/recovery_runs.rs::propose (execution workspace check); parity: recovery_plan_runnable_matches_recovery_proposal_api_for_each_state.
    let execution_workspace = paths.require_execution_workspace().ok();
    // Original: src/tui/boundary_shell/recovery_run.rs::current_plan and propose/validate_proposal; parity: recovery_plan_runnable_matches_recovery_proposal_api_for_each_state.
    let plan_exists = raw_plan_path.as_deref().is_some_and(|raw| {
        execution_workspace
            .as_deref()
            .is_some_and(|workspace| runnable_recovery_plan_exists(raw, workspace))
    });
    // Original: src/bin/gui_server/recovery_runs.rs::gate_four_identity via restore_latest_terminal; parity: recovery_plan_runnable_matches_recovery_proposal_api_for_each_state.
    let failure_ready = gate_four_ready(paths, events_path);
    // Original: src/bin/gui_server/recovery_runs.rs::propose gate combination; parity: recovery_plan_runnable_matches_recovery_proposal_api_for_each_state.
    let runnable =
        terminal_ready && treatment_ready && latest_failed && failure_ready && plan_exists;
    let from_previous_run = raw_plan_path.as_deref().is_some_and(|path| {
        !events[display_event_start..].iter().any(|event| {
            string(event, "recovery_ultra_plan_path")
                .map(str::trim)
                .is_some_and(|value| value == path || value.ends_with(path))
        })
    });
    let path = raw_plan_path
        .as_deref()
        .map(|raw| bounded_recovery_plan_path(raw, execution_root));
    let previous_run_notice = (from_previous_run && path.is_some()).then_some(RecoveryPlanNotice {
        ja: PREVIOUS_RUN_RECOVERY_PLAN_NOTICE_JA,
        en: PREVIOUS_RUN_RECOVERY_PLAN_NOTICE_EN,
    });
    RecoveryPlanStatus {
        runnable,
        path,
        from_previous_run,
        previous_run_notice,
    }
}

// Original: src/bin/gui_server/recovery_runs.rs::gate_four_identity; parity: recovery_plan_runnable_matches_recovery_proposal_api_for_each_state.
fn gate_four_ready(paths: &SessionPaths, events_path: &FilePath) -> bool {
    let mut shell = BoundaryShell::new(paths.confirmation_root(), Some(events_path.to_path_buf()));
    shell.restore_latest_terminal().ok().flatten().is_some()
        && matches!(shell.state(), BoundaryState::FailureReady(_))
}

// Original: src/tui/boundary_shell/recovery_run.rs::require_treatment_allows_run; parity: recovery_plan_runnable_matches_recovery_proposal_api_for_each_state.
fn recovery_treatment_allows_run(events: &[Value]) -> bool {
    enum TreatmentState {
        Ready,
        Pending,
        Rejected,
    }
    let mut state = TreatmentState::Ready;
    for event in events {
        match string(event, "event") {
            Some("recovery_plan_auto_run_start") => state = TreatmentState::Pending,
            Some("recovery_treatment_promoted") => state = TreatmentState::Ready,
            Some("recovery_control_retained") => state = TreatmentState::Rejected,
            Some("recovery_promotion_decision") => match string(event, "decision") {
                Some("promoted") => state = TreatmentState::Ready,
                Some("rejected") => state = TreatmentState::Rejected,
                _ => {}
            },
            _ => {}
        }
    }
    matches!(state, TreatmentState::Ready)
}

fn runnable_recovery_plan_exists(raw: &str, execution_workspace: &FilePath) -> bool {
    // Original: src/tui/boundary_shell/recovery_run.rs::current_plan (workspace plan resolution); parity: recovery_plan_runnable_matches_recovery_proposal_api_for_each_state.
    let Ok(canonical) = execution_workspace.canonicalize() else {
        return false;
    };
    let resolved = if FilePath::new(raw).is_absolute() {
        match FilePath::new(raw).canonicalize() {
            Ok(path) => path,
            Err(_) => return false,
        }
    } else {
        match commandagent::tools::path_guard::resolve_existing(&canonical, raw) {
            Ok(path) => path,
            Err(_) => return false,
        }
    };
    if !resolved.starts_with(&canonical) {
        return false;
    }
    let Ok(bytes) = std::fs::read(&resolved) else {
        return false;
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return false;
    };
    // Original: src/tui/boundary_shell/recovery_run.rs::propose and validate_proposal (plan parse and phases); parity: recovery_plan_runnable_matches_recovery_proposal_api_for_each_state.
    let Ok(plan) = commandagent::planner::ultra_plan::parse_ultra_plan(text) else {
        return false;
    };
    if plan.phases.is_empty() || plan.phases.iter().any(|phase| phase.id.trim().is_empty()) {
        return false;
    }
    let Ok(relative) = resolved.strip_prefix(&canonical) else {
        return false;
    };
    let relative = relative.to_string_lossy().replace('\\', "/");
    commandagent::tools::path_guard::validate_workspace_relative(&relative).is_ok()
}

fn bounded_recovery_plan_path(raw: &str, execution_root: &FilePath) -> BoundedText {
    let redacted = super::public_projection::text(raw, execution_root);
    let trimmed = redacted.trim();
    let truncated = trimmed.chars().count() > RECOVERY_PLAN_PATH_MAX_CHARS;
    BoundedText {
        value: trimmed.chars().take(RECOVERY_PLAN_PATH_MAX_CHARS).collect(),
        truncated,
    }
}

pub(super) fn current_event_interval(events: &[Value]) -> (usize, usize) {
    let mut interval_index = 1usize;
    let mut start = 0usize;
    let mut terminal_since_boundary = false;
    for (index, event) in events.iter().enumerate() {
        let name = string(event, "event");
        if name == Some("human_directive_continuation_started") {
            interval_index += 1;
            start = index + 1;
            terminal_since_boundary = false;
        } else if name == Some("tui_command_start") && terminal_since_boundary {
            interval_index += 1;
            start = index;
            terminal_since_boundary = false;
        }
        if matches!(
            name,
            Some("tui_command_stop" | "run_stop" | "gui_trial_stop_completed")
        ) {
            terminal_since_boundary = true;
        }
    }
    (start, interval_index)
}

pub(super) fn display_event_interval(events: &[Value]) -> (usize, usize) {
    let mut interval_index = 1usize;
    let mut start = 0usize;
    let mut terminal_since_boundary = false;
    for (index, event) in events.iter().enumerate() {
        let name = string(event, "event");
        if name == Some("human_directive_continuation_started") {
            interval_index += 1;
            start = index + 1;
            terminal_since_boundary = false;
        } else if matches!(name, Some("run_start" | "tui_command_start")) && terminal_since_boundary
        {
            interval_index += 1;
            start = index;
            terminal_since_boundary = false;
        }
        if matches!(
            name,
            Some("tui_command_stop" | "run_stop" | "gui_trial_stop_completed")
        ) {
            terminal_since_boundary = true;
        }
    }
    (start, interval_index)
}

#[derive(Debug, Default, PartialEq, Eq)]
struct TerminalDetails {
    assurance_reason: Option<String>,
    stop_reason: Option<String>,
    next_action: Option<String>,
}

fn current_terminal_details(
    events: &[Value],
    continuation_index: Option<usize>,
    terminal_seen: bool,
) -> TerminalDetails {
    if !terminal_seen {
        return TerminalDetails::default();
    }
    let current_event_start = continuation_index.map_or(0, |index| index + 1);
    project_terminal_details(&events[current_event_start..])
}

fn redact_terminal_details(details: &mut TerminalDetails, execution_root: &FilePath) {
    details.assurance_reason = details
        .assurance_reason
        .take()
        .map(|value| super::public_projection::text(value, execution_root));
    details.stop_reason = details
        .stop_reason
        .take()
        .map(|value| super::public_projection::text(value, execution_root));
    details.next_action = details
        .next_action
        .take()
        .map(|value| super::public_projection::text(value, execution_root));
}

fn project_verdict(events: &[Value]) -> Option<&str> {
    events
        .iter()
        .rev()
        .filter(|event| is_acceptance_outcome_event(event))
        .find_map(|event| non_neutral_string(event, "final_acceptance_status"))
        .or_else(|| {
            events
                .iter()
                .rev()
                .filter(|event| is_acceptance_outcome_event(event))
                .find_map(|event| non_neutral_string(event, "verdict"))
        })
}

fn is_acceptance_outcome_event(event: &Value) -> bool {
    matches!(
        string(event, "event"),
        Some("ultra_final_acceptance" | "tui_command_stop" | "run_stop")
    )
}

fn project_terminal_details(events: &[Value]) -> TerminalDetails {
    let terminal = latest_terminal_event(events);
    TerminalDetails {
        assurance_reason: terminal
            .and_then(|event| non_empty_string(event, "assurance_reason"))
            .or_else(|| {
                latest_event(events, "ultra_final_acceptance")
                    .and_then(|event| non_empty_string(event, "assurance_reason"))
            })
            .map(str::to_string),
        stop_reason: terminal
            .and_then(|event| {
                non_empty_string(event, "stop_reason")
                    .or_else(|| non_empty_string(event, "primary_reason"))
                    .or_else(|| non_empty_string(event, "failure_kind"))
            })
            .map(str::to_string),
        next_action: terminal
            .and_then(|event| {
                non_empty_string(event, "next_action")
                    .or_else(|| non_empty_string(event, "recovery_next_action"))
            })
            .or_else(|| {
                latest_event(events, "ultra_final_acceptance")
                    .and_then(|event| non_empty_string(event, "next_action"))
                    .or_else(|| {
                        latest_event(events, "plan_final_contract")
                            .and_then(|event| non_empty_string(event, "next_action"))
                    })
                    .filter(|value| *value != "none")
            })
            .map(str::to_string),
    }
}

fn phase_statuses(events: &[Value]) -> Vec<PhaseStatus> {
    let mut phases = BTreeMap::<(u64, String), PhaseStatus>::new();
    let mut terminal_seen = false;
    for event in events {
        let event_name = string(event, "event").unwrap_or("unknown");
        if matches!(
            event_name,
            "tui_command_stop" | "run_stop" | "gui_trial_stop_completed"
        ) {
            terminal_seen = true;
            let ended_at = event_epoch_ms(event);
            for phase in phases.values_mut() {
                if matches!(phase.status.as_str(), "pending" | "running") {
                    phase.status = "interrupted".to_string();
                    finish_phase_timing(phase, ended_at);
                }
            }
            continue;
        }

        let Some(id) = string(event, "phase_id") else {
            continue;
        };
        let Some(effect) = phase_event_effect(event_name) else {
            continue;
        };
        if terminal_seen && matches!(effect, PhaseEventEffect::Status(status) if status != "failed")
        {
            continue;
        }
        let index = event.get("phase_index").and_then(Value::as_u64);
        let key = match index {
            Some(index) => (index, id.to_string()),
            None => {
                let Some(key) = phases
                    .keys()
                    .rev()
                    .find(|(_, phase_id)| phase_id == id)
                    .cloned()
                else {
                    continue;
                };
                key
            }
        };
        if matches!(effect, PhaseEventEffect::StageOnly) && !phases.contains_key(&key) {
            continue;
        }
        let total = event
            .get("total_phases")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let phase_index = key.0;
        let phase = phases.entry(key).or_insert_with(|| PhaseStatus {
            id: id.to_string(),
            index: phase_index,
            total,
            stage: "queued".to_string(),
            status: "pending".to_string(),
            started_at_epoch_ms: None,
            ended_at_epoch_ms: None,
            duration_ms: None,
        });
        match effect {
            PhaseEventEffect::StageOnly => {
                phase.stage = string(event, "stage").unwrap_or(event_name).to_string();
            }
            PhaseEventEffect::Status(status) => {
                if event_name == "ultra_phase_start" && phase.started_at_epoch_ms.is_none() {
                    phase.started_at_epoch_ms = event_epoch_ms(event);
                }
                if matches!(status, "completed" | "failed") {
                    finish_phase_timing(phase, event_epoch_ms(event));
                }
                let current_status = phase.status.as_str();
                if current_status == "failed"
                    || (current_status == "completed" && status != "failed")
                    || (current_status == "interrupted" && status != "failed")
                {
                    continue;
                }
                phase.stage = string(event, "stage").unwrap_or(event_name).to_string();
                phase.status = status.to_string();
            }
        }
    }
    let mut projected = phases.into_values().collect::<Vec<_>>();
    if let Some(planning) = plan_generation_phase(events) {
        projected.insert(0, planning);
    }
    projected
}

fn plan_generation_phase(events: &[Value]) -> Option<PhaseStatus> {
    let mut status = None;
    let mut started_at_epoch_ms = None;
    let mut ended_at_epoch_ms = None;
    for event in events {
        match string(event, "event").unwrap_or("unknown") {
            "ultra_plan_generation_attempt" => {
                status = Some("running");
                if started_at_epoch_ms.is_none() {
                    started_at_epoch_ms = event_epoch_ms(event);
                }
            }
            "ultra_plan_generation_metadata_normalized"
            | "ultra_plan_generation_retry"
            | "ultra_plan_generation_tool_call_rejected" => status = Some("running"),
            "ultra_plan_generation_succeeded" => {
                status = Some("completed");
                ended_at_epoch_ms = event_epoch_ms(event);
            }
            "ultra_plan_generation_failed" => {
                status = Some("failed");
                ended_at_epoch_ms = event_epoch_ms(event);
            }
            "tui_command_stop" | "run_stop" if status == Some("running") => {
                status = Some("interrupted");
                ended_at_epoch_ms = event_epoch_ms(event);
            }
            _ => {}
        }
    }
    status.map(|status| PhaseStatus {
        id: "plan_generation".to_string(),
        index: 0,
        total: 0,
        stage: if status == "completed" {
            "complete".to_string()
        } else {
            "scaffold".to_string()
        },
        status: status.to_string(),
        started_at_epoch_ms,
        ended_at_epoch_ms,
        duration_ms: phase_duration_ms(started_at_epoch_ms, ended_at_epoch_ms),
    })
}

fn event_epoch_ms(event: &Value) -> Option<u64> {
    event.get("occurred_at_epoch_ms").and_then(Value::as_u64)
}

fn finish_phase_timing(phase: &mut PhaseStatus, ended_at_epoch_ms: Option<u64>) {
    if phase.ended_at_epoch_ms.is_none() {
        phase.ended_at_epoch_ms = ended_at_epoch_ms;
        phase.duration_ms = phase_duration_ms(phase.started_at_epoch_ms, ended_at_epoch_ms);
    }
}

fn phase_duration_ms(
    started_at_epoch_ms: Option<u64>,
    ended_at_epoch_ms: Option<u64>,
) -> Option<u64> {
    ended_at_epoch_ms?.checked_sub(started_at_epoch_ms?)
}

fn total_processing_duration_ms(events: &[Value], phases: &[PhaseStatus]) -> Option<u64> {
    events
        .iter()
        .rev()
        .filter(|event| string(event, "event") == Some("tui_command_stop"))
        .find_map(|event| {
            event
                .get("time_profile")
                .and_then(|profile| profile.get("total_ms"))
                .and_then(Value::as_u64)
                .or_else(|| event.get("time_profile_total_ms").and_then(Value::as_u64))
        })
        .or_else(|| {
            let started = phases
                .iter()
                .filter_map(|phase| phase.started_at_epoch_ms)
                .min()?;
            let ended = phases
                .iter()
                .filter_map(|phase| phase.ended_at_epoch_ms)
                .max()?;
            ended.checked_sub(started)
        })
}

fn is_terminal_stop_event(event: &Value) -> bool {
    matches!(
        string(event, "event"),
        Some("tui_command_stop" | "run_stop" | "gui_trial_stop_completed")
    )
}

fn wall_duration_ms(events: &[Value]) -> Option<u64> {
    let (end_index, end_event) = events
        .iter()
        .enumerate()
        .rev()
        .find(|(_, event)| is_terminal_stop_event(event))?;
    let ended = event_epoch_ms(end_event)?;
    let started = events[..end_index]
        .iter()
        .filter(|event| !is_terminal_stop_event(event))
        .find_map(event_epoch_ms)?;
    ended.checked_sub(started)
}

#[derive(Clone, Copy)]
enum PhaseEventEffect {
    Status(&'static str),
    StageOnly,
}

fn phase_event_effect(event_name: &str) -> Option<PhaseEventEffect> {
    match event_name {
        "ultra_phase_complete" => Some(PhaseEventEffect::Status("completed")),
        "ultra_phase_failed" => Some(PhaseEventEffect::Status("failed")),
        "ultra_phase_start"
        | "ultra_phase_scaffold_complete"
        | "ultra_phase_plan_validated"
        | "ultra_phase_execute_complete"
        | "phase_verification_result"
        | "ultra_phase_profile_check" => Some(PhaseEventEffect::Status("running")),
        "ultra_phase_context_attached"
        | "ultra_phase_context_updated"
        | "recovery_prompt_saved" => Some(PhaseEventEffect::StageOnly),
        _ => None,
    }
}

pub(super) async fn read_events(path: &FilePath) -> Result<String, SessionError> {
    let metadata = match tokio::fs::metadata(path).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(error) => return Err(internal(error)),
    };
    if metadata.len() > MAX_EVENTS_BYTES {
        return Err(GuiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "trial_events_too_large",
            "session event stream exceeds the 4 MiB polling limit",
        ));
    }
    tokio::fs::read_to_string(path).await.map_err(internal)
}

async fn status_etag(
    card_hash: &str,
    events_path: &FilePath,
    process_generation: Option<&str>,
) -> Result<String, SessionError> {
    let revision = match tokio::fs::metadata(events_path).await {
        Ok(metadata) => {
            let modified = metadata
                .modified()
                .map_err(internal)?
                .duration_since(UNIX_EPOCH)
                .map_err(internal)?
                .as_nanos();
            format!("{}-{modified}", metadata.len())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "missing".to_string(),
        Err(error) => return Err(internal(error)),
    };
    let generation = process_generation.unwrap_or("none");
    Ok(format!(
        "W/\"{}-{STATUS_PROJECTION_REVISION}-{generation}-{revision}\"",
        card_hash.trim_start_matches("sha256:")
    ))
}

fn if_none_match(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .any(|candidate| candidate == "*" || weak_etag_eq(candidate, etag))
}

fn weak_etag_eq(left: &str, right: &str) -> bool {
    left.strip_prefix("W/").unwrap_or(left) == right.strip_prefix("W/").unwrap_or(right)
}

fn status_response(status: StatusCode, etag: &str) -> Response {
    let mut response = status.into_response();
    insert_status_headers(&mut response, etag);
    response
}

fn insert_status_headers(response: &mut Response, etag: &str) {
    response.headers_mut().insert(
        header::ETAG,
        HeaderValue::from_str(etag).expect("generated status ETags are valid header values"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
}

pub(super) async fn started_epoch_seconds(
    id: &str,
    run_root: &FilePath,
    events_path: &FilePath,
) -> u64 {
    let uuid_epoch = Uuid::parse_str(id)
        .ok()
        .filter(|id| id.get_version_num() == 7)
        .and_then(|id| id.get_timestamp())
        .map(|timestamp| timestamp.to_unix().0);
    if let Some(epoch) = uuid_epoch {
        return epoch;
    }
    let events_created = metadata_created(events_path).await;
    if events_created > 0 {
        events_created
    } else {
        metadata_created(run_root).await
    }
}

async fn metadata_created(path: &FilePath) -> u64 {
    tokio::fs::symlink_metadata(path)
        .await
        .ok()
        .and_then(|metadata| metadata.created().or_else(|_| metadata.modified()).ok())
        .and_then(|created| created.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CurrentTerminalState {
    Running,
    VerdictPending,
    PendingDirective,
    Ready,
}

fn follow_up_visibility(
    state: Option<FollowUpVerdictState>,
    process_alive: bool,
) -> (bool, bool, bool) {
    let pending = state == Some(FollowUpVerdictState::Pending) && !process_alive;
    let running = state == Some(FollowUpVerdictState::Running)
        || (process_alive
            && matches!(
                state,
                Some(FollowUpVerdictState::Pending | FollowUpVerdictState::Failed)
            ));
    let failed = state == Some(FollowUpVerdictState::Failed) && !process_alive;
    (pending, running, failed)
}

pub(super) fn terminal_failed_event(event: &Value) -> bool {
    event.get("ok").and_then(Value::as_bool) == Some(false)
        || matches!(
            string(event, "status"),
            Some("failed" | "interrupted" | "aborted" | "incomplete" | "partial")
        )
}

pub(super) fn current_terminal_state(events: &[Value]) -> CurrentTerminalState {
    let (start, _) = current_event_interval(events);
    let current = &events[start..];
    if let Some(projection) = project_follow_up(events) {
        match projection.state {
            FollowUpVerdictState::Running => return CurrentTerminalState::Running,
            FollowUpVerdictState::Pending => return CurrentTerminalState::VerdictPending,
            FollowUpVerdictState::Passed | FollowUpVerdictState::Failed => {
                if let Some(terminal) = current.iter().rposition(|event| {
                    matches!(
                        string(event, "event"),
                        Some("tui_command_stop" | "follow_up_host_verdict")
                    )
                }) && has_unconfirmed_proposal(&current[terminal + 1..])
                {
                    return CurrentTerminalState::PendingDirective;
                }
                return CurrentTerminalState::Ready;
            }
        }
    }
    let Some(terminal) = current
        .iter()
        .rposition(|event| string(event, "event") == Some("tui_command_stop"))
    else {
        return CurrentTerminalState::Running;
    };
    if has_unconfirmed_proposal(&current[terminal + 1..]) {
        return CurrentTerminalState::PendingDirective;
    }
    CurrentTerminalState::Ready
}

fn has_unconfirmed_proposal(events: &[Value]) -> bool {
    let Some(proposal) = events
        .iter()
        .rposition(|event| string(event, "event") == Some("human_directive_proposed"))
    else {
        return false;
    };
    let Some(hash) = string(&events[proposal], "directive_hash") else {
        return true;
    };
    !events[proposal + 1..].iter().any(|event| {
        string(event, "event") == Some("human_directive_confirmed")
            && string(event, "directive_hash") == Some(hash)
    })
}

pub(super) async fn require_current_terminal(path: &FilePath) -> Result<(), SessionError> {
    let events = parse_events(&read_events(path).await?)?;
    match current_terminal_state(&events) {
        CurrentTerminalState::Running => {
            return Err(conflict("the current execution interval is still running"));
        }
        CurrentTerminalState::VerdictPending => {
            return Err(conflict("the follow-up host verdict is pending"));
        }
        CurrentTerminalState::PendingDirective | CurrentTerminalState::Ready => {}
    }
    Ok(())
}

pub(super) async fn require_current_active(path: &FilePath) -> Result<(), SessionError> {
    let events = parse_events(&read_events(path).await?)?;
    let (start, _) = current_event_interval(&events);
    if latest_terminal_event(&events[start..]).is_some() {
        return Err(conflict("the session is already terminal"));
    }
    Ok(())
}

pub(super) async fn require_no_pending_directive(path: &FilePath) -> Result<(), SessionError> {
    let events = parse_events(&read_events(path).await?)?;
    match current_terminal_state(&events) {
        CurrentTerminalState::Running => Err(conflict("session has not reached Gate 3 or Gate 4")),
        CurrentTerminalState::VerdictPending => {
            Err(conflict("the follow-up host verdict is pending"))
        }
        CurrentTerminalState::PendingDirective => Err(conflict(
            "the current terminal already has a pending directive proposal",
        )),
        CurrentTerminalState::Ready => Ok(()),
    }
}

pub(super) fn parse_events(text: &str) -> Result<Vec<Value>, SessionError> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).map_err(invalid_events))
        .collect()
}

fn latest_event<'a>(events: &'a [Value], name: &str) -> Option<&'a Value> {
    events
        .iter()
        .rev()
        .find(|event| string(event, "event") == Some(name))
}

fn latest_terminal_event(events: &[Value]) -> Option<&Value> {
    events.iter().rev().find(|event| {
        matches!(
            string(event, "event"),
            Some("tui_command_stop" | "run_stop" | "gui_trial_stop_completed")
        )
    })
}

fn string<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn non_empty_string<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    string(value, key).filter(|value| !value.trim().is_empty())
}

fn non_neutral_string<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    non_empty_string(value, key).filter(|value| {
        !matches!(
            value.trim(),
            "not_applicable" | "not_required" | "not_checked"
        )
    })
}

pub(super) fn require_session_id(id: &str) -> Result<(), SessionError> {
    let parsed = Uuid::parse_str(id).map_err(|_| not_found("invalid session id"))?;
    if parsed.to_string() != id {
        return Err(not_found("invalid session id"));
    }
    Ok(())
}

pub(super) fn require_trial(
    state: &AppState,
    headers: &HeaderMap,
    require_origin: bool,
) -> Result<PathBuf, SessionError> {
    if !state.trial_workspace.is_enabled() {
        return Err(GuiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "trial_execution_disabled",
            "trial execution is disabled; configure --execution-root",
        ));
    }
    let workspace = state
        .trial_workspace
        .require_current()
        .map_err(workspace_conflict)?;
    state
        .trial_access
        .authorize(headers, require_origin)
        .map_err(|error| match error {
            AccessError::Unauthorized => GuiError::new(
                StatusCode::UNAUTHORIZED,
                "trial_token_invalid",
                "a valid GUI trial bearer token is required",
            ),
            AccessError::ForbiddenOrigin => GuiError::new(
                StatusCode::FORBIDDEN,
                "trial_origin_not_allowed",
                "trial request origin is not allowed",
            ),
            AccessError::ForbiddenHost => GuiError::new(
                StatusCode::FORBIDDEN,
                "trial_host_not_allowed",
                "trial request host is not allowed",
            ),
        })?;
    Ok(workspace)
}

pub(super) fn unprocessable(message: impl ToString) -> SessionError {
    GuiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "trial_request_invalid",
        message.to_string(),
    )
}

pub(super) fn ambiguous_intent(message: impl ToString) -> SessionError {
    GuiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "trial_intent_ambiguous",
        message.to_string(),
    )
}

pub(super) fn bad_request(error: impl ToString) -> SessionError {
    GuiError::new(
        StatusCode::BAD_REQUEST,
        "trial_request_invalid",
        error.to_string(),
    )
}

pub(super) fn not_found(message: impl ToString) -> SessionError {
    GuiError::new(
        StatusCode::NOT_FOUND,
        "trial_session_not_found",
        message.to_string(),
    )
}

pub(super) fn session_conflict(message: impl ToString) -> SessionError {
    GuiError::new(
        StatusCode::CONFLICT,
        "trial_session_conflict",
        message.to_string(),
    )
}

fn conflict(message: impl ToString) -> SessionError {
    session_conflict(message)
}

pub(super) fn workspace_conflict(message: impl ToString) -> SessionError {
    let message = message.to_string();
    let code = if message.contains("already running session") {
        "trial_workspace_running"
    } else if message.contains("requires recovery for non-terminal session") {
        "trial_workspace_recovery_required"
    } else {
        "trial_workspace_conflict"
    };
    let session_id = (code == "trial_workspace_recovery_required")
        .then(|| message.rsplit_once(' ').map(|(_, id)| id))
        .flatten()
        .filter(|id| Uuid::parse_str(id).is_ok_and(|parsed| parsed.to_string() == *id))
        .map(str::to_string);
    let public_message = if code == "trial_workspace_conflict" {
        "trial workspace changed or became unavailable; verify --execution-root and restart"
            .to_string()
    } else if code == "trial_workspace_recovery_required" {
        match session_id.as_deref() {
            Some(session_id) => format!(
                "trial workspace requires recovery for non-terminal session {session_id}: stop the server, confirm no process remains, move the run with the documented procedure, restart, then copy the artifacts and choose that folder in a new Trial (docs/user/gui-trial.md#workspace-lease-inspection-and-recovery)."
            ),
            None => message,
        }
    } else {
        message
    };
    let error = GuiError::new(StatusCode::CONFLICT, code, public_message);
    match session_id {
        Some(session_id) => error.with_session_id(session_id),
        None => error,
    }
}

fn invalid_events(error: impl ToString) -> SessionError {
    GuiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "trial_session_events_invalid",
        error.to_string(),
    )
}

pub(super) fn internal(error: impl ToString) -> SessionError {
    GuiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "trial_internal_error",
        error.to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_interval_starts_at_a_new_cli_command_after_a_terminal() {
        let events = vec![
            serde_json::json!({"event": "tui_command_start"}),
            serde_json::json!({"event": "tui_command_stop", "ok": false}),
            serde_json::json!({"event": "tui_command_start"}),
            serde_json::json!({"event": "ultra_phase_start", "phase_id": "repair"}),
        ];

        assert_eq!(current_event_interval(&events), (2, 2));
    }

    #[test]
    fn current_interval_keeps_the_execution_boundary_for_a_run_start_after_a_terminal() {
        let events = vec![
            serde_json::json!({"event": "run_start"}),
            serde_json::json!({"event": "tui_command_stop", "ok": false, "status": "failed"}),
            serde_json::json!({"event": "run_start"}),
            serde_json::json!({"event": "ultra_phase_start", "phase_id": "recovery"}),
        ];

        assert_eq!(current_event_interval(&events), (0, 1));
    }

    #[test]
    fn display_interval_starts_at_a_run_start_after_a_terminal() {
        let events = vec![
            serde_json::json!({"event": "run_start"}),
            serde_json::json!({"event": "tui_command_stop", "ok": false, "status": "failed"}),
            serde_json::json!({"event": "run_start"}),
            serde_json::json!({"event": "ultra_phase_start", "phase_id": "recovery"}),
        ];

        assert_eq!(display_event_interval(&events), (2, 2));
    }

    #[test]
    fn follow_up_state_is_running_while_the_current_process_is_alive() {
        assert_eq!(
            follow_up_visibility(Some(FollowUpVerdictState::Failed), true),
            (false, true, false)
        );
        assert_eq!(
            follow_up_visibility(Some(FollowUpVerdictState::Failed), false),
            (false, false, true)
        );
        assert_eq!(
            follow_up_visibility(Some(FollowUpVerdictState::Pending), true),
            (false, true, false)
        );
        assert_eq!(
            follow_up_visibility(Some(FollowUpVerdictState::Pending), false),
            (true, false, false)
        );
        assert_eq!(
            follow_up_visibility(Some(FollowUpVerdictState::Running), false),
            (false, true, false)
        );
        assert_eq!(follow_up_visibility(None, true), (false, false, false));
    }

    #[test]
    fn gui_result_display_fixture_projects_recorded_wall_duration() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/corpus/apps/gui-result-display/fixtures/events.jsonl");
        let events = parse_events(&std::fs::read_to_string(path).unwrap()).unwrap();
        let stopped = events
            .iter()
            .find(|event| string(event, "event") == Some("gui_trial_stop_completed"))
            .unwrap();

        assert_eq!(event_epoch_ms(stopped), Some(9_000));
        assert_eq!(wall_duration_ms(&events), Some(8_000));
    }

    #[test]
    fn wall_duration_requires_recorded_start_and_end_times() {
        let recorded = vec![
            serde_json::json!({"event": "run_start"}),
            serde_json::json!({
                "event": "ultra_plan_generation_attempt",
                "occurred_at_epoch_ms": 1_000
            }),
            serde_json::json!({"event": "tui_command_stop", "occurred_at_epoch_ms": 47_000}),
        ];
        let missing_start = vec![
            serde_json::json!({"event": "run_start"}),
            serde_json::json!({"event": "tui_command_stop", "occurred_at_epoch_ms": 47_000}),
        ];
        let missing_end = vec![
            serde_json::json!({"event": "run_start"}),
            serde_json::json!({"event": "ultra_phase_start", "occurred_at_epoch_ms": 1_000}),
            serde_json::json!({"event": "tui_command_stop"}),
        ];

        assert_eq!(wall_duration_ms(&recorded), Some(46_000));
        assert_eq!(wall_duration_ms(&missing_start), None);
        assert_eq!(wall_duration_ms(&missing_end), None);
    }

    #[test]
    fn wall_duration_starts_from_the_displayed_interval_first_recorded_time() {
        let events = vec![
            serde_json::json!({"event": "run_start"}),
            serde_json::json!({
                "event": "ultra_phase_start",
                "phase_id": "previous",
                "occurred_at_epoch_ms": 1_000
            }),
            serde_json::json!({"event": "tui_command_stop", "occurred_at_epoch_ms": 2_000}),
            serde_json::json!({"event": "run_start"}),
            serde_json::json!({
                "event": "ultra_phase_start",
                "phase_id": "follow_up",
                "occurred_at_epoch_ms": 10_000
            }),
            serde_json::json!({"event": "tui_command_stop", "occurred_at_epoch_ms": 12_000}),
        ];

        let (start, _) = display_event_interval(&events);
        assert_eq!(start, 3);
        assert_eq!(wall_duration_ms(&events[start..]), Some(2_000));
    }

    #[test]
    fn wall_duration_does_not_derive_a_start_from_the_run_id() {
        let events = vec![
            serde_json::json!({
                "event": "run_start",
                "run_id": "0198b9c8-fab8-7000-8000-000000000150"
            }),
            serde_json::json!({"event": "tui_command_stop", "occurred_at_epoch_ms": 47_000}),
        ];

        assert_eq!(wall_duration_ms(&events), None);
    }

    #[tokio::test]
    async fn status_etag_includes_process_generation() {
        let temp = tempfile::tempdir().unwrap();
        let events_path = temp.path().join("events.jsonl");
        std::fs::write(&events_path, "{\"event\":\"run_start\"}\n").unwrap();

        let none = status_etag("sha256:card", &events_path, None)
            .await
            .unwrap();
        let first = status_etag("sha256:card", &events_path, Some("generation-a"))
            .await
            .unwrap();
        let second = status_etag("sha256:card", &events_path, Some("generation-b"))
            .await
            .unwrap();

        assert!(first.contains("generation-a"), "{first}");
        assert_ne!(none, first);
        assert_ne!(first, second);
    }

    #[tokio::test]
    async fn manual_recovery_count_uses_confirmation_records() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("state");
        let root = state.join("boundary-recovery-run-confirmations");
        std::fs::DirBuilder::new()
            .recursive(true)
            .create(&root)
            .unwrap();
        std::fs::write(root.join("one.json"), "{}\n").unwrap();
        std::fs::write(root.join("two.json"), "{}\n").unwrap();
        std::fs::write(root.join("notes.txt"), "{}\n").unwrap();

        assert_eq!(manual_recovery_run_count(&state).await, 2);
        assert_eq!(
            manual_recovery_run_count(&temp.path().join("missing")).await,
            0
        );
    }

    #[test]
    fn directive_marker_and_its_cli_start_create_only_one_new_interval() {
        let events = vec![
            serde_json::json!({"event": "tui_command_stop", "ok": false}),
            serde_json::json!({"event": "human_directive_continuation_started"}),
            serde_json::json!({"event": "tui_command_start"}),
        ];

        assert_eq!(current_event_interval(&events), (2, 2));
    }

    #[test]
    fn phase_statuses_attach_unindexed_events_without_creating_ghost_rows() {
        let events = vec![
            serde_json::json!({
                "event": "ultra_phase_start",
                "phase_id": "setup",
                "phase_index": 1,
                "total_phases": 1
            }),
            serde_json::json!({
                "event": "recovery_prompt_saved",
                "phase_id": "setup"
            }),
            serde_json::json!({
                "event": "ultra_phase_start",
                "phase_id": "ghost",
                "total_phases": 1
            }),
        ];

        let phases = phase_statuses(&events);

        assert_eq!(phases.len(), 1);
        assert_eq!(phases[0].index, 1);
        assert_eq!(phases[0].stage, "recovery_prompt_saved");
        assert_eq!(phases[0].status, "running");
    }

    #[test]
    fn phase_statuses_project_plan_generation_before_numbered_phases() {
        let events = vec![
            serde_json::json!({"event": "tui_command_start"}),
            serde_json::json!({"event": "ultra_plan_generation_attempt", "attempt": 1}),
            serde_json::json!({
                "event": "ultra_plan_generation_metadata_normalized",
                "fields": ["goal"]
            }),
        ];

        let phases = phase_statuses(&events);

        assert_eq!(phases.len(), 1);
        assert_eq!(phases[0].id, "plan_generation");
        assert_eq!(phases[0].index, 0);
        assert_eq!(phases[0].total, 0);
        assert_eq!(phases[0].stage, "scaffold");
        assert_eq!(phases[0].status, "running");
    }

    #[test]
    fn phase_statuses_project_recorded_boundaries_and_total_duration() {
        let events = vec![
            serde_json::json!({
                "event": "ultra_plan_generation_attempt",
                "attempt": 1,
                "occurred_at_epoch_ms": 1_000
            }),
            serde_json::json!({
                "event": "ultra_plan_generation_succeeded",
                "phase_count": 1,
                "occurred_at_epoch_ms": 2_000
            }),
            serde_json::json!({
                "event": "ultra_phase_start",
                "phase_id": "implementation",
                "phase_index": 1,
                "total_phases": 1,
                "occurred_at_epoch_ms": 3_000
            }),
            serde_json::json!({
                "event": "ultra_phase_complete",
                "phase_id": "implementation",
                "phase_index": 1,
                "total_phases": 1,
                "stage": "complete",
                "occurred_at_epoch_ms": 8_000
            }),
            serde_json::json!({
                "event": "tui_command_stop",
                "status": "completed",
                "occurred_at_epoch_ms": 9_000,
                "time_profile": {"total_ms": 9_000}
            }),
        ];

        let phases = phase_statuses(&events);

        assert_eq!(phases.len(), 2);
        assert_eq!(phases[0].id, "plan_generation");
        assert_eq!(phases[0].started_at_epoch_ms, Some(1_000));
        assert_eq!(phases[0].ended_at_epoch_ms, Some(2_000));
        assert_eq!(phases[0].duration_ms, Some(1_000));
        assert_eq!(phases[1].id, "implementation");
        assert_eq!(phases[1].started_at_epoch_ms, Some(3_000));
        assert_eq!(phases[1].ended_at_epoch_ms, Some(8_000));
        assert_eq!(phases[1].duration_ms, Some(5_000));
        assert_eq!(total_processing_duration_ms(&events, &phases), Some(9_000));
    }

    #[test]
    fn phase_statuses_leave_legacy_boundaries_unknown() {
        let events = vec![
            serde_json::json!({
                "event": "ultra_phase_start",
                "phase_id": "implementation",
                "phase_index": 1,
                "total_phases": 1
            }),
            serde_json::json!({
                "event": "ultra_phase_complete",
                "phase_id": "implementation",
                "phase_index": 1,
                "total_phases": 1
            }),
        ];

        let phases = phase_statuses(&events);

        assert_eq!(phases[0].started_at_epoch_ms, None);
        assert_eq!(phases[0].ended_at_epoch_ms, None);
        assert_eq!(phases[0].duration_ms, None);
        assert_eq!(total_processing_duration_ms(&events, &phases), None);
    }

    #[tokio::test]
    async fn status_etag_includes_projection_revision() {
        let temp = tempfile::tempdir().unwrap();
        let events_path = temp.path().join("events.jsonl");
        std::fs::write(&events_path, "{\"event\":\"tui_command_start\"}\n").unwrap();

        let etag = status_etag("sha256:card", &events_path, None)
            .await
            .unwrap();

        assert!(etag.contains(STATUS_PROJECTION_REVISION), "{etag}");
    }

    #[test]
    fn phase_statuses_keep_plan_generation_outcomes_honest() {
        let completed = phase_statuses(&[
            serde_json::json!({"event": "ultra_plan_generation_attempt", "attempt": 1}),
            serde_json::json!({"event": "ultra_plan_generation_succeeded", "phase_count": 2}),
        ]);
        let failed = phase_statuses(&[
            serde_json::json!({"event": "ultra_plan_generation_attempt", "attempt": 1}),
            serde_json::json!({"event": "ultra_plan_generation_failed", "attempt": 1}),
        ]);
        let absent = phase_statuses(&[serde_json::json!({"event": "tui_command_start"})]);

        assert_eq!(completed[0].stage, "complete");
        assert_eq!(completed[0].status, "completed");
        assert_eq!(failed[0].stage, "scaffold");
        assert_eq!(failed[0].status, "failed");
        assert!(absent.is_empty());
    }

    #[test]
    fn phase_statuses_do_not_restore_running_after_completion() {
        let events = vec![
            serde_json::json!({
                "event": "ultra_phase_start",
                "phase_id": "setup",
                "phase_index": 1,
                "total_phases": 1
            }),
            serde_json::json!({
                "event": "ultra_phase_complete",
                "phase_id": "setup",
                "phase_index": 1,
                "total_phases": 1,
                "stage": "complete"
            }),
            serde_json::json!({
                "event": "ultra_phase_context_updated",
                "phase_id": "setup",
                "phase_index": 1,
                "total_phases": 1
            }),
        ];

        let phases = phase_statuses(&events);

        assert_eq!(phases.len(), 1);
        assert!(phases.iter().all(|phase| phase.status != "running"));
        assert_eq!(phases[0].stage, "ultra_phase_context_updated");
        assert_eq!(phases[0].status, "completed");
    }

    #[test]
    fn phase_statuses_keep_failures_terminal() {
        let events = vec![
            serde_json::json!({
                "event": "ultra_phase_start",
                "phase_id": "setup",
                "phase_index": 1,
                "total_phases": 1
            }),
            serde_json::json!({
                "event": "ultra_phase_failed",
                "phase_id": "setup",
                "phase_index": 1,
                "total_phases": 1,
                "stage": "execute"
            }),
            serde_json::json!({
                "event": "recovery_prompt_saved",
                "phase_id": "setup"
            }),
            serde_json::json!({
                "event": "future_phase_annotation",
                "phase_id": "setup",
                "phase_index": 1,
                "total_phases": 1
            }),
        ];

        let phases = phase_statuses(&events);

        assert_eq!(phases.len(), 1);
        assert_eq!(phases[0].stage, "recovery_prompt_saved");
        assert_eq!(phases[0].status, "failed");
    }

    #[test]
    fn phase_statuses_interrupt_running_phases_at_terminal() {
        let events = vec![
            serde_json::json!({
                "event": "ultra_phase_start",
                "phase_id": "setup",
                "phase_index": 1,
                "total_phases": 2
            }),
            serde_json::json!({
                "event": "ultra_phase_start",
                "phase_id": "build",
                "phase_index": 2,
                "total_phases": 2
            }),
            serde_json::json!({
                "event": "ultra_phase_complete",
                "phase_id": "build",
                "phase_index": 2,
                "total_phases": 2,
                "stage": "complete"
            }),
            serde_json::json!({"event": "tui_command_stop", "status": "failed"}),
            serde_json::json!({"event": "run_stop", "status": "failed"}),
            serde_json::json!({
                "event": "ultra_phase_context_updated",
                "phase_id": "setup",
                "phase_index": 1,
                "total_phases": 2
            }),
        ];

        let phases = phase_statuses(&events);

        assert_eq!(phases.len(), 2);
        assert_eq!(phases[0].status, "interrupted");
        assert_eq!(phases[1].status, "completed");
        assert!(phases.iter().all(|phase| phase.status != "running"));
    }

    #[test]
    fn gui_smoke_events_project_one_failed_phase() {
        let events = parse_events(include_str!(
            "../../../tests/fixtures/gui-smoke/g1-gui-smoke/root-events.jsonl"
        ))
        .unwrap();

        let phases = phase_statuses(&events);

        assert_eq!(phases.len(), 2);
        assert_eq!(phases[0].id, "plan_generation");
        assert_eq!(phases[0].index, 0);
        assert_eq!(phases[0].status, "completed");
        assert_eq!(phases[1].id, "setup-project");
        assert_eq!(phases[1].index, 1);
        assert_eq!(phases[1].total, 5);
        assert_eq!(phases[1].stage, "recovery_prompt_saved");
        assert_eq!(phases[1].status, "failed");
    }

    #[test]
    fn terminal_details_project_recorded_result_without_changing_it() {
        let events = vec![
            serde_json::json!({
                "event": "ultra_final_acceptance",
                "assurance_reason": "cli_probe_not_run",
                "next_action": "repair_release_gate_failure"
            }),
            serde_json::json!({
                "event": "tui_command_stop",
                "assurance_reason": "cli_probe_not_run",
                "stop_reason": "completed",
                "next_action": "fix_command_failure"
            }),
            serde_json::json!({
                "event": "run_stop",
                "assurance_reason": "cli_probe_not_run",
                "stop_reason": "verification failed",
                "recovery_next_action": "resume_or_rerun_command"
            }),
        ];

        assert_eq!(
            project_terminal_details(&events),
            TerminalDetails {
                assurance_reason: Some("cli_probe_not_run".to_string()),
                stop_reason: Some("verification failed".to_string()),
                next_action: Some("resume_or_rerun_command".to_string()),
            }
        );
    }

    #[test]
    fn terminal_details_use_current_acceptance_fallbacks_only() {
        let events = vec![
            serde_json::json!({
                "event": "ultra_final_acceptance",
                "assurance_reason": "acceptance_not_full_success",
                "next_action": "repair_release_gate_failure"
            }),
            serde_json::json!({
                "event": "tui_command_stop",
                "primary_reason": "release gate failed"
            }),
        ];

        assert_eq!(
            project_terminal_details(&events),
            TerminalDetails {
                assurance_reason: Some("acceptance_not_full_success".to_string()),
                stop_reason: Some("release gate failed".to_string()),
                next_action: Some("repair_release_gate_failure".to_string()),
            }
        );
        assert_eq!(project_terminal_details(&[]), TerminalDetails::default());
    }

    #[test]
    fn terminal_details_drop_intermediate_none_when_the_final_event_has_none() {
        let events = vec![
            serde_json::json!({
                "event": "ultra_final_acceptance",
                "next_action": "none"
            }),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": true,
                "status": "completed",
                "assurance_level": "reduced"
            }),
        ];

        assert_eq!(
            project_terminal_details(&events),
            TerminalDetails {
                assurance_reason: None,
                stop_reason: None,
                next_action: None,
            }
        );

        let final_none = vec![
            serde_json::json!({
                "event": "plan_final_contract",
                "next_action": "repair_release_gate_failure"
            }),
            serde_json::json!({
                "event": "ultra_final_acceptance",
                "next_action": "none"
            }),
            serde_json::json!({
                "event": "run_stop",
                "next_action": "none"
            }),
        ];
        assert_eq!(
            project_terminal_details(&final_none).next_action,
            Some("none".to_string())
        );
    }

    #[test]
    fn terminal_details_do_not_leak_a_prior_directive_round() {
        let events = vec![
            serde_json::json!({
                "event": "tui_command_stop",
                "assurance_reason": "stale_reason",
                "stop_reason": "stale stop",
                "next_action": "stale_action"
            }),
            serde_json::json!({"event": "human_directive_continuation_started"}),
            serde_json::json!({
                "event": "tui_command_stop",
                "assurance_reason": "cli_probe_not_run",
                "stop_reason": "current stop",
                "next_action": "fix_command_failure"
            }),
        ];

        assert_eq!(
            current_terminal_details(&events, Some(1), true),
            TerminalDetails {
                assurance_reason: Some("cli_probe_not_run".to_string()),
                stop_reason: Some("current stop".to_string()),
                next_action: Some("fix_command_failure".to_string()),
            }
        );
        assert_eq!(
            current_terminal_details(&events, Some(1), false),
            TerminalDetails::default()
        );
    }

    #[test]
    fn verdict_projection_prefers_current_acceptance_and_ignores_unrelated_verdicts() {
        let fixture = include_str!(
            "../../../tests/corpus/apps/issue364-gui-terminal-outcomes/fixtures/events.jsonl"
        );
        let events = fixture
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();

        assert_eq!(project_verdict(&events[..3]), Some("full_success"));
        assert_eq!(project_verdict(&events[13..]), Some("full_success"));
        assert_eq!(project_verdict(&events[12..13]), None);

        let unrelated_before_and_after = [
            serde_json::json!({"event": "verify_repair_progress", "verdict": "degraded"}),
            serde_json::json!({
                "event": "ultra_final_acceptance",
                "verdict": "full",
                "final_acceptance_status": "full_success"
            }),
            serde_json::json!({"event": "verify_repair_progress", "verdict": "unchanged"}),
            serde_json::json!({
                "event": "run_stop",
                "verdict": "legacy_terminal_verdict",
                "final_acceptance_status": "not_applicable"
            }),
        ];
        assert_eq!(
            project_verdict(&unrelated_before_and_after),
            Some("full_success")
        );

        let legacy_only = [
            serde_json::json!({"event": "verify_repair_progress", "verdict": "unchanged"}),
            serde_json::json!({"event": "ultra_final_acceptance", "verdict": "full"}),
            serde_json::json!({"event": "verify_repair_progress", "verdict": "degraded"}),
        ];
        assert_eq!(project_verdict(&legacy_only), Some("full"));
    }

    fn follow_up_marker() -> Value {
        serde_json::json!({
            "event": "human_directive_continuation_started",
            "directive_hash": "sha256:aaa",
            "directive_round": 1,
            "directive_target_run_id": "run-001",
            "host_verdict_required": true,
        })
    }

    fn follow_up_child_stop() -> Value {
        serde_json::json!({
            "event": "tui_command_stop",
            "ok": true,
            "status": "completed",
            "assurance_level": "full",
            "final_acceptance_status": "full_success",
            "effective_profile": "python-cli",
        })
    }

    fn follow_up_verdict(ok: bool) -> Value {
        serde_json::json!({
            "event": "follow_up_host_verdict",
            "directive_hash": "sha256:aaa",
            "directive_round": 1,
            "directive_target_run_id": "run-001",
            "ok": ok,
            "verdict": if ok { "passed" } else { "failed" },
            "stop_reason": if ok { "completed" } else { "src/greet/main.py [out-of-target]" },
            "changed_files": ["src/greet/main.py"],
            "changed_file_count": 1,
            "changes": [{"path": "src/greet/main.py", "change": "modified"}],
            "out_of_target_files": ["src/greet/main.py"],
            "out_of_target_count": 1,
            "excluded_locations": [],
            "permission": "only_these_files",
            "targets": ["README.md"],
            "check_results": [{"id": "C1", "result": if ok { "passed" } else { "failed" }}],
        })
    }

    fn follow_up_end(ok: bool) -> Value {
        serde_json::json!({
            "event": "human_directive_continuation_stopped",
            "directive_hash": "sha256:aaa",
            "directive_round": 1,
            "directive_target_run_id": "run-001",
            "ok": ok,
        })
    }

    #[test]
    fn pending_follow_up_verdict_blocks_next_request_and_recovery_until_the_verdict() {
        let initial = serde_json::json!({
            "event": "tui_command_stop",
            "ok": true,
            "status": "completed",
            "assurance_level": "full",
            "final_acceptance_status": "full_success",
        });
        let pending = vec![initial.clone(), follow_up_marker(), follow_up_child_stop()];
        assert_eq!(
            current_terminal_state(&pending),
            CurrentTerminalState::VerdictPending
        );
        let passed = vec![
            initial.clone(),
            follow_up_marker(),
            follow_up_child_stop(),
            follow_up_verdict(true),
            follow_up_end(true),
        ];
        assert_eq!(current_terminal_state(&passed), CurrentTerminalState::Ready);
        let missing_end = vec![
            initial.clone(),
            follow_up_marker(),
            follow_up_child_stop(),
            follow_up_verdict(true),
        ];
        assert_eq!(
            current_terminal_state(&missing_end),
            CurrentTerminalState::VerdictPending
        );
        let failed = vec![
            initial.clone(),
            follow_up_marker(),
            follow_up_child_stop(),
            follow_up_verdict(false),
            follow_up_end(false),
        ];
        assert_eq!(current_terminal_state(&failed), CurrentTerminalState::Ready);
        let mut proposed = passed;
        proposed.push(serde_json::json!({"event": "human_directive_proposed"}));
        assert_eq!(
            current_terminal_state(&proposed),
            CurrentTerminalState::PendingDirective
        );
    }

    #[tokio::test]
    async fn pending_follow_up_verdict_rejects_a_new_directive_and_a_recovery_run() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("events.jsonl");
        let lines = [
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": true,
                "status": "completed",
                "assurance_level": "full",
                "final_acceptance_status": "full_success",
            }),
            follow_up_marker(),
            follow_up_child_stop(),
        ];
        std::fs::write(
            &path,
            lines
                .iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();
        assert!(require_current_terminal(&path).await.is_err());
        assert!(require_no_pending_directive(&path).await.is_err());

        let mut resolved = lines.to_vec();
        resolved.push(follow_up_verdict(true));
        resolved.push(follow_up_end(true));
        std::fs::write(
            &path,
            resolved
                .iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();
        require_current_terminal(&path).await.unwrap();
        require_no_pending_directive(&path).await.unwrap();
    }

    #[tokio::test]
    async fn confirmed_proposal_does_not_stay_pending_for_the_next_step() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("events.jsonl");
        let base = vec![
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": true,
                "status": "completed",
                "assurance_level": "full",
                "final_acceptance_status": "full_success",
            }),
            follow_up_marker(),
            follow_up_child_stop(),
            follow_up_verdict(false),
            follow_up_end(false),
            serde_json::json!({
                "event": "human_directive_proposed",
                "directive_hash": "sha256:next",
                "directive_round": 2,
                "directive_target_run_id": "run-001",
            }),
        ];
        assert_eq!(
            current_terminal_state(&base),
            CurrentTerminalState::PendingDirective
        );
        let mut confirmed = base;
        confirmed.push(serde_json::json!({
            "event": "human_directive_confirmed",
            "directive_hash": "sha256:next",
            "directive_round": 2,
            "directive_target_run_id": "run-001",
        }));
        assert_eq!(
            current_terminal_state(&confirmed),
            CurrentTerminalState::Ready
        );
        std::fs::write(
            &path,
            confirmed
                .iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();
        require_no_pending_directive(&path).await.unwrap();
    }
}
