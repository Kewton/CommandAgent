use std::path::Path as FsPath;
use std::sync::mpsc;
use std::time::Duration;

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use commandagent::tui::boundary_shell::BoundaryShell;
use commandagent::tui::boundary_shell::directive;
use commandagent::tui::boundary_shell::directive::follow_up_scope::permission::{
    suggested_existing_targets, validate_target_path,
};
use commandagent::tui::boundary_shell::directive::follow_up_scope::{
    CheckAgainError, CheckResult, FollowUpBaseline, FollowUpChange, FollowUpPermission,
    FollowUpProjection, FollowUpScope, HostVerdict, SnapshotLimits, load_check_again_records,
    run_check_again,
};
use commandagent::tui::boundary_shell::directive_session;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::AppState;
use super::delegate::{require_confirmed_openai_compatible_endpoint, spawn_cli_continuation};
use super::error_response::GuiError;
use super::public_projection;
use super::session_paths::SessionPaths;
use super::sessions::{
    CurrentTerminalState, SessionError, bad_request, current_terminal_state, internal, not_found,
    parse_events, read_events, require_current_terminal, require_no_pending_directive,
    require_session_id, require_trial, session_conflict, unprocessable, workspace_conflict,
};
use super::workspace_policy::TrialWorkspace;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectiveRequest {
    directive: String,
    #[serde(default)]
    permission: Option<String>,
    #[serde(default)]
    targets: Option<Vec<String>>,
}

#[derive(Debug, Serialize)]
pub struct DirectiveProposal {
    directive_hash: Option<String>,
    directive_round: u32,
    issued_gate: String,
    scrubbed_directive: String,
    confirmation_required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    proposal_version: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    selection_required: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    permission_options: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    suggested_targets: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    permission: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    targets: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectiveConfirmRequest {
    #[serde(default)]
    permission: Option<String>,
    #[serde(default)]
    targets: Option<Vec<String>>,
}

#[derive(Debug, Serialize)]
pub struct CheckAgainResponse {
    directive_hash: String,
    directive_round: u32,
    target_run_id: String,
    state: &'static str,
    confirmed: bool,
    inspection_incomplete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    confirmation_source: Option<String>,
    stop_reason: String,
    changed_files: Vec<String>,
    changed_file_count: usize,
    changes: Vec<FollowUpChange>,
    out_of_target_files: Vec<String>,
    out_of_target_count: usize,
    excluded_locations: Vec<String>,
    permission: String,
    targets: Vec<String>,
    check_results: Vec<CheckResult>,
}

#[derive(Debug, Serialize)]
pub struct ConfirmedContinuation {
    directive_hash: String,
    directive_round: u32,
    target_run_id: String,
    continuation_plan: String,
    process_generation: String,
    status: &'static str,
}

#[derive(Clone)]
struct ProposalMarker {
    hash: String,
    round: u32,
    target_run_id: String,
    issued_gate: String,
    confirmed: bool,
}

struct CheckAgainLeaseGuard {
    lease: TrialWorkspace,
    id: String,
}

impl Drop for CheckAgainLeaseGuard {
    fn drop(&mut self) {
        self.lease.cancel_start(&self.id);
    }
}

struct StartLeaseGuard {
    lease: TrialWorkspace,
    id: String,
    armed: bool,
}

impl Drop for StartLeaseGuard {
    fn drop(&mut self) {
        if self.armed {
            self.lease.cancel_start(&self.id);
        }
    }
}

fn selection_missing() -> SessionError {
    GuiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "trial_directive_selection_missing",
        "choose only these files or any file in the work folder",
    )
}

fn selection_invalid() -> SessionError {
    GuiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "trial_directive_selection_invalid",
        "the selected permission or targets are not valid",
    )
}

fn selection_changed() -> SessionError {
    GuiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "trial_directive_selection_changed",
        "the selection changed; create a new proposal and confirm again",
    )
}

fn previous_version_proposal() -> SessionError {
    GuiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "trial_directive_proposal_version_unsupported",
        "this directive proposal was created by an earlier version; create the proposal again",
    )
}

fn stale_proposal() -> SessionError {
    GuiError::new(
        StatusCode::PRECONDITION_FAILED,
        "trial_confirmation_stale",
        "this directive proposal is stale; create a new proposal",
    )
}

fn check_again_error(error: CheckAgainError) -> SessionError {
    GuiError::new(StatusCode::CONFLICT, error.code(), error.message())
}

fn payload_too_large() -> SessionError {
    GuiError::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        "trial_request_invalid",
        "request body exceeds the allowed size",
    )
}

fn body_rejection_is_too_large(rejection: &JsonRejection) -> bool {
    matches!(
        rejection,
        JsonRejection::BytesRejection(
            axum::extract::rejection::BytesRejection::FailedToBufferBody(
                axum::extract::rejection::FailedToBufferBody::LengthLimitError(_)
            )
        )
    )
}

fn parse_selection_scope(
    workspace: &FsPath,
    permission_raw: &str,
    targets: Option<&[String]>,
    allow_missing_any_file_targets: bool,
) -> Result<FollowUpScope, SessionError> {
    let Some(permission) = FollowUpPermission::parse(permission_raw) else {
        return Err(selection_invalid());
    };
    match permission {
        FollowUpPermission::AnyFile => {
            let Some(targets) = targets else {
                if allow_missing_any_file_targets {
                    return Ok(FollowUpScope::any_file());
                }
                return Err(selection_missing());
            };
            if !targets.is_empty() {
                return Err(selection_invalid());
            }
            Ok(FollowUpScope::any_file())
        }
        FollowUpPermission::OnlyTheseFiles => {
            let Some(targets) = targets else {
                return Err(selection_missing());
            };
            if targets.is_empty() {
                return Err(selection_invalid());
            }
            let mut normalized = std::collections::BTreeSet::new();
            for raw in targets {
                if super::public_projection::text(raw.as_str(), workspace) != raw.as_str() {
                    return Err(selection_invalid());
                }
                let target =
                    validate_target_path(workspace, raw).map_err(|_| selection_invalid())?;
                if !normalized.insert(target) {
                    return Err(selection_invalid());
                }
            }
            FollowUpScope::only_these_files(normalized).map_err(|_| selection_invalid())
        }
    }
}

fn parse_proposal_selection(
    workspace: &FsPath,
    request: &DirectiveRequest,
) -> Result<Option<FollowUpScope>, SessionError> {
    let Some(permission) = request.permission.as_deref() else {
        return Ok(None);
    };
    parse_selection_scope(workspace, permission, request.targets.as_deref(), true).map(Some)
}

fn parse_confirm_selection(
    workspace: &FsPath,
    request: &DirectiveConfirmRequest,
) -> Result<FollowUpScope, SessionError> {
    let Some(permission) = request.permission.as_deref() else {
        return Err(selection_missing());
    };
    parse_selection_scope(workspace, permission, request.targets.as_deref(), false)
}

fn event_string<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn latest_proposal_marker(events: &[Value]) -> Option<ProposalMarker> {
    let terminal = events.iter().rposition(|event| {
        matches!(
            event_string(event, "event"),
            Some(
                "tui_command_stop"
                    | "gui_trial_stop_completed"
                    | "run_stop"
                    | "follow_up_host_verdict"
            )
        )
    });
    let start = terminal.map(|index| index + 1).unwrap_or(0);
    let tail = &events[start..];
    let index = tail
        .iter()
        .rposition(|event| event_string(event, "event") == Some("human_directive_proposed"))?;
    let proposal = &tail[index];
    let hash = event_string(proposal, "directive_hash")?.to_string();
    let round = u32::try_from(proposal.get("directive_round")?.as_u64()?).ok()?;
    let target_run_id = event_string(proposal, "directive_target_run_id")?.to_string();
    let issued_gate = event_string(proposal, "issued_gate")?.to_string();
    let confirmed = tail[index + 1..].iter().any(|event| {
        event_string(event, "event") == Some("human_directive_confirmed")
            && event_string(event, "directive_hash") == Some(hash.as_str())
    });
    Some(ProposalMarker {
        hash,
        round,
        target_run_id,
        issued_gate,
        confirmed,
    })
}

fn proposal_round(
    shell: &BoundaryShell,
    events: &[Value],
    target_run_id: &str,
) -> Result<u32, SessionError> {
    if let Some(marker) = latest_proposal_marker(events)
        && !marker.confirmed
        && marker.target_run_id == target_run_id
        && marker.issued_gate == "gate_3"
    {
        return Ok(marker.round);
    }
    shell.next_directive_round(target_run_id).map_err(internal)
}

pub async fn propose(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<DirectiveRequest>,
) -> Result<Json<DirectiveProposal>, SessionError> {
    let workspace = require_trial(&state, &headers, true)?;
    require_session_id(&id)?;
    let paths = SessionPaths::existing(&workspace, &id)
        .map_err(|_| not_found("session run path is not safely readable"))?
        .ok_or_else(|| not_found("session run was not found"))?;
    let workspace_path = paths
        .require_execution_workspace()
        .map_err(|_| not_found("session working directory is not safely available"))?;
    let events_path = paths.events_path();
    require_current_terminal(&events_path).await?;
    if public_projection::contains_provider_key_secret(&request.directive) {
        return Err(unprocessable(
            "directive must not contain a configured secret",
        ));
    }
    let events = parse_events(&read_events(&events_path).await?)?;
    let mut shell = BoundaryShell::new(paths.confirmation_root(), Some(events_path.clone()))
        .with_workspace_root(paths.execution_workspace().to_path_buf());
    shell.restore_latest_terminal().map_err(bad_request)?;
    let issued_gate = shell.directive_gate(&id).map_err(unprocessable)?;
    let redact = |value: &str| public_projection::text(value, &workspace_path);
    if issued_gate == "gate_4" {
        require_no_pending_directive(&events_path).await?;
        let round = shell.next_directive_round(&id).map_err(internal)?;
        let directive = shell
            .begin_directive(&request.directive, &id, round)
            .map_err(unprocessable)?;
        return Ok(Json(DirectiveProposal {
            directive_hash: Some(directive.hash().to_string()),
            directive_round: directive.artifact().round,
            issued_gate: directive.artifact().issued_gate.clone(),
            scrubbed_directive: directive.artifact().raw.clone(),
            confirmation_required: true,
            proposal_version: None,
            target_run_id: None,
            selection_required: None,
            permission_options: None,
            suggested_targets: None,
            permission: None,
            targets: None,
        }));
    }
    let suggestions = suggested_existing_targets(&workspace_path, &request.directive)
        .into_iter()
        .map(|path| redact(&path))
        .collect::<Vec<_>>();
    let permission_options = vec!["only_these_files".to_string(), "any_file".to_string()];
    match parse_proposal_selection(&workspace_path, &request)? {
        None => {
            let scrubbed = directive::scrub_preview(
                &request.directive,
                Some(&events_path),
                Some(&workspace_path),
            )
            .map_err(unprocessable)?;
            let round = proposal_round(&shell, &events, &id)?;
            Ok(Json(DirectiveProposal {
                directive_hash: None,
                directive_round: round,
                issued_gate: "gate_3".to_string(),
                scrubbed_directive: redact(&scrubbed),
                confirmation_required: false,
                proposal_version: Some(2),
                target_run_id: Some(id),
                selection_required: Some(true),
                permission_options: Some(permission_options),
                suggested_targets: Some(suggestions),
                permission: Some(None),
                targets: Some(Vec::new()),
            }))
        }
        Some(selection) => {
            let round = proposal_round(&shell, &events, &id)?;
            let directive = shell
                .begin_directive_with_selection(
                    &request.directive,
                    &id,
                    round,
                    Some(selection.clone()),
                )
                .map_err(unprocessable)?;
            let bound = directive
                .artifact()
                .follow_up_scope
                .as_ref()
                .unwrap_or(&selection);
            Ok(Json(DirectiveProposal {
                directive_hash: Some(directive.hash().to_string()),
                directive_round: directive.artifact().round,
                issued_gate: directive.artifact().issued_gate.clone(),
                scrubbed_directive: redact(&directive.artifact().raw),
                confirmation_required: true,
                proposal_version: Some(2),
                target_run_id: Some(directive.artifact().target_run_id.clone()),
                selection_required: Some(false),
                permission_options: Some(permission_options),
                suggested_targets: Some(suggestions),
                permission: Some(Some(bound.permission.as_str().to_string())),
                targets: Some(bound.targets.iter().map(|path| redact(path)).collect()),
            }))
        }
    }
}

pub async fn confirm(
    State(state): State<AppState>,
    Path((id, hash)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Json<DirectiveConfirmRequest>, JsonRejection>,
) -> Result<impl IntoResponse, SessionError> {
    let workspace = require_trial(&state, &headers, true)?;
    require_session_id(&id)?;
    let rejection_too_large = body.as_ref().err().is_some_and(body_rejection_is_too_large);
    if rejection_too_large {
        return Err(payload_too_large());
    }
    let malformed_body = body.as_ref().err().is_some();
    let request_body = body.ok().map(|Json(request)| request);
    let paths = SessionPaths::existing(&workspace, &id)
        .map_err(|_| not_found("session run path is not safely readable"))?
        .ok_or_else(|| not_found("session run was not found"))?;
    let events_path = paths.events_path();
    require_current_terminal(&events_path).await?;
    let workspace_path = paths
        .require_execution_workspace()
        .map_err(|_| not_found("session working directory is not safely available"))?;
    let mut shell = BoundaryShell::new(paths.confirmation_root(), Some(events_path.clone()))
        .with_workspace_root(paths.execution_workspace().to_path_buf());
    let identity = shell
        .restore_latest_terminal()
        .map_err(bad_request)?
        .ok_or_else(|| not_found("confirmed terminal identity was not found"))?;
    let directive_loaded = directive::load(&paths.state_root().join("boundary-directives"), &hash)
        .map_err(bad_request)?;
    let expected_gate = shell
        .directive_gate(&directive_loaded.artifact().target_run_id)
        .map_err(unprocessable)?;
    if directive_loaded.artifact().issued_gate != expected_gate {
        return Err(bad_request(
            "persisted directive gate differs from the current terminal gate",
        ));
    }
    if expected_gate == "gate_3" {
        if directive_loaded.artifact().proposal_version != Some(2)
            || directive_loaded.artifact().follow_up_scope.is_none()
        {
            return Err(previous_version_proposal());
        }
        if malformed_body {
            return Err(unprocessable(
                "confirmation request body must be a valid JSON object",
            ));
        }
        let events = parse_events(&read_events(&events_path).await?)?;
        let Some(marker) = latest_proposal_marker(&events) else {
            return Err(stale_proposal());
        };
        if marker.hash != hash || marker.confirmed {
            return Err(stale_proposal());
        }
        let Some(request) = request_body.as_ref() else {
            return Err(selection_missing());
        };
        let selection = parse_confirm_selection(&workspace_path, request)?;
        let bound = directive_loaded
            .artifact()
            .follow_up_scope
            .as_ref()
            .ok_or_else(previous_version_proposal)?;
        if &selection != bound {
            return Err(selection_changed());
        }
    }
    let directive = shell
        .restore_directive_proposal(&hash)
        .map_err(bad_request)?
        .clone();
    require_confirmed_openai_compatible_endpoint(&state, &identity)?;
    state
        .trial_workspace
        .acquire(&id)
        .map_err(workspace_conflict)?;
    let start_guard = StartLeaseGuard {
        lease: state.trial_workspace.clone(),
        id: id.clone(),
        armed: true,
    };
    if let Err(error) = shell.confirm_directive(&hash) {
        return Err(bad_request(error));
    }
    let continuation = shell.prepare_confirmed_continuation(
        paths.execution_workspace(),
        &events_path,
        &identity,
        &directive,
    );
    let continuation = match continuation {
        Ok(continuation) => continuation,
        Err(error) => return Err(bad_request(error)),
    };
    let response = ConfirmedContinuation {
        directive_hash: continuation.directive_hash.clone(),
        directive_round: continuation.directive_round,
        target_run_id: continuation.target_run_id.clone(),
        continuation_plan: continuation.plan_workspace_path.clone(),
        process_generation: super::trial_process::TrialProcesses::new_generation(),
        status: "starting",
    };
    let process_generation = response.process_generation.clone();
    let (started_tx, started_rx) = mpsc::channel();
    let lease = state.trial_workspace.clone();
    let lease_id = id.clone();
    let lease_events = events_path.clone();
    std::thread::spawn(move || {
        let mut start_guard = start_guard;
        let mut process_tree_gone = false;
        let mut child_started = false;
        let error_tx = started_tx.clone();
        let result = shell.dispatch_directive(&continuation, || {
            let (process, child) = spawn_cli_continuation(
                &state,
                &paths,
                &identity,
                &continuation,
                &lease_id,
                &process_generation,
                &mut || child_started = true,
            )?;
            let _ = started_tx.send(Ok(()));
            let completion = state.trial_processes.wait(&process, child)?;
            process_tree_gone = completion.process_tree_gone;
            if !completion.status.success() {
                anyhow::bail!("delegated CLI exited with {}", completion.status);
            }
            Ok("delegated directive completed".to_string())
        });
        if child_started {
            start_guard.armed = false;
        }
        drop(start_guard);
        lease.complete_after_process(&lease_id, &lease_events, process_tree_gone);
        if let Err(error) = result {
            let _ = error_tx.send(Err(error.to_string()));
            eprintln!("GUI directive continuation failed: {error:#}");
        }
    });
    match started_rx.recv_timeout(Duration::from_secs(2)) {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return Err(internal(error)),
        Err(error) => {
            return Err(internal(format!(
                "directive start acknowledgement: {error}"
            )));
        }
    }
    Ok((StatusCode::ACCEPTED, Json(response)))
}

pub async fn check_again(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<serde_json::Map<String, Value>>, JsonRejection>,
) -> Result<Json<CheckAgainResponse>, SessionError> {
    let workspace = require_trial(&state, &headers, true)?;
    require_session_id(&id)?;
    match body {
        Ok(Json(map)) => {
            if !map.is_empty() {
                return Err(unprocessable(
                    "check-again request body must be an empty JSON object",
                ));
            }
        }
        Err(rejection) => {
            if body_rejection_is_too_large(&rejection) {
                return Err(payload_too_large());
            }
            if !matches!(rejection, JsonRejection::MissingJsonContentType(_)) {
                return Err(unprocessable(
                    "check-again request body must be an empty JSON object",
                ));
            }
        }
    }
    let paths = SessionPaths::existing(&workspace, &id)
        .map_err(|_| not_found("session run path is not safely readable"))?
        .ok_or_else(|| not_found("session run was not found"))?;
    let execution_workspace = paths
        .require_execution_workspace()
        .map_err(|_| not_found("session working directory is not safely available"))?;
    let events_path = paths.events_path();
    state
        .trial_workspace
        .acquire(&id)
        .map_err(workspace_conflict)?;
    let lease_guard = CheckAgainLeaseGuard {
        lease: state.trial_workspace.clone(),
        id: id.clone(),
    };
    let events = parse_events(&read_events(&events_path).await?)?;
    let process_alive = state.trial_processes.generation_for(&id).is_some();
    match current_terminal_state(&events) {
        CurrentTerminalState::Running if !process_alive => {}
        CurrentTerminalState::Running => {
            return Err(session_conflict(
                "the current execution interval is still running",
            ));
        }
        CurrentTerminalState::PendingDirective => {
            return Err(session_conflict(
                "the current terminal already has a pending directive proposal",
            ));
        }
        CurrentTerminalState::VerdictPending | CurrentTerminalState::Ready => {}
    }
    if let Some(marker) = latest_proposal_marker(&events)
        && !marker.confirmed
    {
        return Err(session_conflict(
            "the current terminal already has a pending directive proposal",
        ));
    }
    let state_root = paths.state_root();
    let records = load_check_again_records(&state_root, &execution_workspace, &events_path)
        .map_err(check_again_error)?;
    let spawn_workspace = execution_workspace.clone();
    let spawn_events = events_path.clone();
    let sessions_root = state_root.join("boundary-sessions");
    let target_run_id = records.projection.directive_target_run_id.clone();
    let round = records.projection.directive_round;
    let outcome = tokio::task::spawn_blocking(
        move || -> Result<(HostVerdict, FollowUpProjection, FollowUpBaseline), String> {
            let _guard = lease_guard;
            let verdict = run_check_again(
                &spawn_workspace,
                &spawn_events,
                &records,
                SnapshotLimits::default(),
            )
            .map_err(|error| public_projection::text(error.to_string(), &spawn_workspace))?;
            let verdict_label = if verdict.passed { "passed" } else { "failed" };
            directive_session::record_check_again_result(
                &sessions_root,
                &target_run_id,
                round,
                verdict_label,
                &verdict.stop_reason,
                &spawn_events,
                Some(&spawn_workspace),
            )
            .map_err(|error| public_projection::text(error.to_string(), &spawn_workspace))?;
            Ok((verdict, records.projection, records.baseline))
        },
    )
    .await
    .map_err(|error| internal(format!("follow-up check worker failed: {error}")))?
    .map_err(internal)?;
    let (verdict, projection, baseline) = outcome;
    let redact = |value: &str| public_projection::text(value, &execution_workspace);
    let diff = verdict.diff;
    let changed_file_count = diff.changed_file_count;
    let out_of_target_count = diff.out_of_target_count;
    let changed_files = diff.changed_files.iter().map(|path| redact(path)).collect();
    let changes = diff
        .changes
        .into_iter()
        .map(|change| FollowUpChange {
            path: redact(&change.path),
            change: change.change,
            previous_path: change.previous_path.as_deref().map(redact),
        })
        .collect();
    let out_of_target_files = diff
        .out_of_target_files
        .iter()
        .map(|path| redact(path))
        .collect();
    let excluded_locations = verdict
        .excluded_locations
        .iter()
        .map(|path| redact(path))
        .collect();
    let check_results = verdict
        .check_results
        .into_iter()
        .map(|result| CheckResult {
            id: redact(&result.id),
            result: redact(&result.result),
        })
        .collect();
    Ok(Json(CheckAgainResponse {
        directive_hash: projection.directive_hash,
        directive_round: projection.directive_round,
        target_run_id: projection.directive_target_run_id,
        state: if verdict.passed { "passed" } else { "failed" },
        confirmed: verdict.confirmed,
        inspection_incomplete: verdict.inspection_incomplete,
        confirmation_source: verdict.confirmation_source.as_deref().map(redact),
        stop_reason: redact(&verdict.stop_reason),
        changed_files,
        changed_file_count,
        changes,
        out_of_target_files,
        out_of_target_count,
        excluded_locations,
        permission: baseline.scope.permission.as_str().to_string(),
        targets: baseline
            .scope
            .targets
            .iter()
            .map(|path| redact(path))
            .collect(),
        check_results,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(
        directive: &str,
        permission: Option<&str>,
        targets: Option<Vec<&str>>,
    ) -> DirectiveRequest {
        DirectiveRequest {
            directive: directive.to_string(),
            permission: permission.map(str::to_string),
            targets: targets.map(|values| values.into_iter().map(str::to_string).collect()),
        }
    }

    #[test]
    fn any_file_proposal_accepts_omitted_targets_but_confirmation_requires_them() {
        let workspace = tempfile::tempdir().unwrap();
        let proposal_request = request("update it", Some("any_file"), None);
        let proposal = parse_proposal_selection(workspace.path(), &proposal_request)
            .unwrap()
            .unwrap();
        assert_eq!(proposal.permission, FollowUpPermission::AnyFile);
        assert!(proposal.targets.is_empty());

        let explicit_empty = request("update it", Some("any_file"), Some(Vec::new()));
        assert!(
            parse_proposal_selection(workspace.path(), &explicit_empty)
                .unwrap()
                .is_some()
        );

        let confirm = DirectiveConfirmRequest {
            permission: Some("any_file".to_string()),
            targets: None,
        };
        let error = parse_confirm_selection(workspace.path(), &confirm).unwrap_err();
        assert!(
            format!("{error:?}").contains("trial_directive_selection_missing"),
            "{error:?}"
        );
        let confirm_empty = DirectiveConfirmRequest {
            permission: Some("any_file".to_string()),
            targets: Some(Vec::new()),
        };
        assert_eq!(
            parse_confirm_selection(workspace.path(), &confirm_empty).unwrap(),
            FollowUpScope::any_file()
        );
    }

    #[test]
    fn selection_validation_refuses_redacted_or_missing_or_control_targets() {
        let workspace = tempfile::tempdir().unwrap();
        let canonical = workspace.path().canonicalize().unwrap();
        let redacted_target = format!("notes-{}.md", canonical.display());
        let error = parse_selection_scope(
            &canonical,
            "only_these_files",
            Some(&[redacted_target.clone()]),
            false,
        )
        .unwrap_err();
        let rendered = format!("{error:?}");
        assert!(
            rendered.contains("trial_directive_selection_invalid"),
            "{rendered}"
        );
        assert!(
            !rendered.contains(&canonical.to_string_lossy().to_string()),
            "{rendered}"
        );

        std::fs::write(canonical.join("README.md"), "doc\n").unwrap();
        for (permission, targets, expected_code) in [
            (
                "only_these_files",
                None::<Vec<String>>,
                "trial_directive_selection_missing",
            ),
            (
                "only_these_files",
                Some(vec![]),
                "trial_directive_selection_invalid",
            ),
            (
                "only_these_files",
                Some(vec!["bad\nname.md".to_string()]),
                "trial_directive_selection_invalid",
            ),
            ("unknown", Some(vec![]), "trial_directive_selection_invalid"),
            (
                "any_file",
                Some(vec!["README.md".to_string()]),
                "trial_directive_selection_invalid",
            ),
        ] {
            let error = parse_selection_scope(&canonical, permission, targets.as_deref(), false)
                .unwrap_err();
            let rendered = format!("{error:?}");
            assert!(rendered.contains(expected_code), "{permission}: {rendered}");
        }
    }
}
