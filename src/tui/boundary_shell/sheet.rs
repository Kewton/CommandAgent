use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde_json::Value;

use super::confirmation::ConfirmationIdentity;
use super::directive::DirectiveContinuation;
use super::directive::follow_up_scope::{
    FollowUpProjection, FollowUpVerdictState, project_follow_up_from_path,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedSheet {
    pub markdown: String,
    pub full: bool,
    pub section5: Option<String>,
}

pub fn generate(
    identity: &ConfirmationIdentity,
    events_path: Option<&Path>,
    command_succeeded: bool,
) -> anyhow::Result<GeneratedSheet> {
    generate_with_outcome(identity, events_path, command_succeeded)
        .map(|(sheet, _unmeasured_complete)| sheet)
}

pub fn generate_or_failed_fallback(
    identity: &ConfirmationIdentity,
    events_path: Option<&Path>,
    command_succeeded: bool,
    allow_failed_fallback: bool,
) -> anyhow::Result<(GeneratedSheet, bool)> {
    generate_or_failed_fallback_with_reason(
        identity,
        events_path,
        command_succeeded,
        allow_failed_fallback,
        None,
    )
}

/// [`generate_or_failed_fallback`] with the run's real failure reason for the
/// fallback Gate 4; the reason is scrubbed by the sheet writer and terminal
/// presenter that consume the generated markdown, never printed directly.
pub fn generate_or_failed_fallback_with_reason(
    identity: &ConfirmationIdentity,
    events_path: Option<&Path>,
    command_succeeded: bool,
    allow_failed_fallback: bool,
    failure_reason: Option<&str>,
) -> anyhow::Result<(GeneratedSheet, bool)> {
    match generate_with_outcome(identity, events_path, command_succeeded) {
        Ok(generated) => Ok(generated),
        Err(error) if allow_failed_fallback => {
            let reason = failure_reason
                .map(str::to_string)
                .unwrap_or_else(|| error.to_string());
            Ok((
                GeneratedSheet {
                    markdown: format!(
                        "# D-3c acceptance sheet\n\n## 2. Terminal projection\n\n- Status: failed\n\n## 5. Stop reason\n\n{reason}\n"
                    ),
                    full: false,
                    section5: Some(reason),
                },
                false,
            ))
        }
        Err(error) => Err(error),
    }
}

/// [`generate`] plus the structured unmeasured-completion outcome, so callers
/// never have to recover success by scanning untrusted sheet text.
pub fn generate_with_outcome(
    identity: &ConfirmationIdentity,
    events_path: Option<&Path>,
    command_succeeded: bool,
) -> anyhow::Result<(GeneratedSheet, bool)> {
    let event = crate::eval_events::latest_tui_command_stop_event(events_path)
        .context("tui_command_stop is required to generate the acceptance sheet")?;
    let event_profile = string(&event, "effective_profile")
        .or_else(|| string(&event, "profile"))
        .unwrap_or("unknown");
    if canonical_profile(event_profile) != canonical_profile(&identity.profile) {
        bail!(
            "executed profile `{event_profile}` differs from confirmed profile `{}`",
            identity.profile
        );
    }
    let status = string(&event, "status").unwrap_or("unknown");
    let assurance = string(&event, "assurance_level").unwrap_or("unknown");
    let assurance_reason = string(&event, "assurance_reason").unwrap_or("");
    let runtime = string(&event, "runtime_acceptance_status").unwrap_or("not_recorded");
    let final_acceptance = string(&event, "final_acceptance_status").unwrap_or("not_recorded");
    let release_gate = string(&event, "release_gate_status").unwrap_or("not_recorded");
    let stop_reason = string(&event, "stop_reason")
        .or_else(|| string(&event, "primary_reason"))
        .unwrap_or(if command_succeeded {
            "completed"
        } else {
            "unknown failure"
        });
    let generic_profile = super::generic_route::is_generic_profile(&identity.profile);
    let declared_full = generic_profile
        && super::generic_route::declared_full_authorized(identity, &event, events_path);
    let follow_up = project_follow_up_from_path(events_path);
    let follow_up_state = follow_up.as_ref().map(|projection| projection.state);
    let mut full = (!generic_profile || declared_full)
        && command_succeeded
        && assurance == "full"
        && matches!(final_acceptance, "full" | "full_success" | "completed")
        && status == "completed";
    let unmeasured_complete =
        super::generic_route::event_unmeasured_complete(identity, command_succeeded, full, &event)
            && follow_up_state.is_none_or(|state| matches!(state, FollowUpVerdictState::Passed));
    let mut command_display = command_succeeded;
    let mut status_display = status.to_string();
    let mut assurance_display = if generic_profile && assurance == "full" && !declared_full {
        "static".to_string()
    } else {
        assurance.to_string()
    };
    let mut runtime_display = runtime.to_string();
    let mut final_acceptance_display = final_acceptance.to_string();
    let mut release_gate_display = release_gate.to_string();
    let mut stop_reason_display = stop_reason.to_string();
    if let Some(projection) = &follow_up {
        match projection.state {
            FollowUpVerdictState::Running | FollowUpVerdictState::Pending => {
                full = false;
                command_display = false;
                status_display = "verdict_pending".to_string();
                assurance_display = "pending".to_string();
                runtime_display = "pending".to_string();
                final_acceptance_display = "pending".to_string();
                release_gate_display = "pending".to_string();
                stop_reason_display = "verdict_pending".to_string();
            }
            FollowUpVerdictState::Failed => {
                full = false;
                command_display = false;
                status_display = "failed".to_string();
                assurance_display = "failed".to_string();
                final_acceptance_display = "failed".to_string();
                stop_reason_display = projection
                    .stop_reason
                    .clone()
                    .unwrap_or_else(|| "follow-up host verdict failed".to_string());
            }
            FollowUpVerdictState::Passed => {}
        }
    }
    let events_display = events_path
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "not_recorded".to_string());
    let summary_display = events_path
        .and_then(Path::parent)
        .map(|parent| parent.join("summary.md").display().to_string())
        .unwrap_or_else(|| "not_recorded".to_string());
    let section5 = (!full).then(|| stop_reason_display.clone());
    let mut markdown = format!(
        "# D-3c acceptance sheet\n\n\
         ## 1. Confirmed identity\n\n\
         - Card hash: {}\n\
         - Request: {}\n\
         - Workspace: {}\n\
         - Route: {} × {} × {}\n\
         - Contract: {}\n\
         - Full meaning: {}\n\
         - Value tag at confirmation: {} ({}/{}, {})\n\n\
         ## 2. Terminal projection\n\n\
         - Command succeeded: {}\n\
         - Status: {}\n\
         - Assurance: {}{}\n\
         - Runtime acceptance: {}\n\
         - Final acceptance: {}\n\
         - Release gate: {}\n\n\
         ## 3. Definition of done\n\n\
         - Contract checks: {}\n\
         {}\n\n\
         ## 4. Machine evidence\n\n\
         - Event stream: {}\n\
         - Product summary: {}\n\n\
         ## 5. Stop reason\n\n\
         {}\n",
        identity.card_hash()?,
        identity.request,
        identity.workspace,
        identity.profile,
        identity.intent,
        identity.task_family,
        identity.contract_ref,
        if identity.declared_verify.is_empty() {
            identity.full_meaning.as_str()
        } else {
            super::generic_route::DECLARED_FULL_MEANING
        },
        identity.band_rate,
        identity.band_full,
        identity.band_denominator,
        identity.band_arm,
        command_display,
        status_display,
        assurance_display,
        if assurance_reason.is_empty() {
            String::new()
        } else {
            format!(" ({assurance_reason})")
        },
        runtime_display,
        final_acceptance_display,
        release_gate_display,
        identity.contract_checks.join(", "),
        pack_lines(identity),
        events_display,
        summary_display,
        stop_reason_display,
    );
    let added_checks = contract_added_checks(identity, events_path);
    if !added_checks.is_empty() {
        let locale =
            crate::config::lang::resolve(Path::new(&identity.workspace), None).unwrap_or_default();
        let reason = locale.contract_added_check_reason();
        markdown.push_str("\n## Contract-added checks\n\n");
        for check in added_checks {
            markdown.push_str(&format!("- {check}: {reason}\n"));
        }
    }
    if let Some(projection) = &follow_up {
        markdown.push_str(&follow_up_section(projection));
    }
    if let Some(manifest) = identity.draft_manifest.as_ref() {
        let route_line = format!(
            "- Route: {} × {} × {}\n",
            identity.profile, identity.intent, identity.task_family
        );
        let mut manifest_lines = format!(
            "- Manifest: {}\n- Manifest source: {}\n- Manifest hash: {}\n- Assurance ceiling: {}\n",
            manifest.path, manifest.source, manifest.hash, manifest.assurance_ceiling
        );
        if let Some(base) = manifest.base_profile.as_ref() {
            manifest_lines.push_str(&format!("- Overlay base: {base} (admitted)\n"));
        }
        markdown = markdown.replacen(&route_line, &format!("{route_line}{manifest_lines}"), 1);
    }
    Ok((
        GeneratedSheet {
            markdown,
            full,
            section5,
        },
        unmeasured_complete,
    ))
}

pub fn persist(
    state_root: &Path,
    identity: &ConfirmationIdentity,
    sheet: &GeneratedSheet,
) -> anyhow::Result<PathBuf> {
    persist_for_events(state_root, identity, sheet, None)
}

pub fn persist_for_events(
    state_root: &Path,
    identity: &ConfirmationIdentity,
    sheet: &GeneratedSheet,
    events_path: Option<&Path>,
) -> anyhow::Result<PathBuf> {
    persist_for_events_with_suffix(state_root, identity, sheet, events_path, "")
}

/// [`persist_for_events`] with a suffix for a rotated run (`""` keeps the old
/// name and overwrite behaviour).
pub fn persist_for_events_with_suffix(
    state_root: &Path,
    identity: &ConfirmationIdentity,
    sheet: &GeneratedSheet,
    events_path: Option<&Path>,
    name_suffix: &str,
) -> anyhow::Result<PathBuf> {
    let directory = state_root.join("boundary-sheets");
    std::fs::create_dir_all(&directory)
        .with_context(|| format!("create sheet directory {}", directory.display()))?;
    let path = directory.join(format!(
        "{}{name_suffix}.md",
        identity.card_hash()?.trim_start_matches("sha256:")
    ));
    persist_named_sheet(&path, identity, sheet, events_path)
}

pub fn with_directive_metadata(
    mut sheet: GeneratedSheet,
    continuation: &DirectiveContinuation,
) -> GeneratedSheet {
    sheet.markdown.push_str(&format!(
        "\n## Directive continuation metadata\n\n\
- Directive round: {}\n\
- Directive hash: {}\n\
- Target run ID: {}\n\
- Continuation plan: {}\n",
        continuation.directive_round,
        continuation.directive_hash,
        continuation.target_run_id,
        continuation.plan_workspace_path,
    ));
    sheet
}

pub fn persist_directive_round(
    state_root: &Path,
    identity: &ConfirmationIdentity,
    sheet: &GeneratedSheet,
    round: u32,
) -> anyhow::Result<PathBuf> {
    persist_directive_round_for_events(state_root, identity, sheet, round, None)
}

pub fn persist_directive_round_for_events(
    state_root: &Path,
    identity: &ConfirmationIdentity,
    sheet: &GeneratedSheet,
    round: u32,
    events_path: Option<&Path>,
) -> anyhow::Result<PathBuf> {
    persist_directive_round_for_events_with_suffix(
        state_root,
        identity,
        sheet,
        round,
        events_path,
        "",
    )
}

/// [`persist_directive_round_for_events`] with a suffix for a rotated run
/// (`""` keeps the old name and overwrite behaviour).
pub fn persist_directive_round_for_events_with_suffix(
    state_root: &Path,
    identity: &ConfirmationIdentity,
    sheet: &GeneratedSheet,
    round: u32,
    events_path: Option<&Path>,
    name_suffix: &str,
) -> anyhow::Result<PathBuf> {
    let directory = state_root.join("boundary-sheets");
    std::fs::create_dir_all(&directory)
        .with_context(|| format!("create sheet directory {}", directory.display()))?;
    let path = directory.join(format!(
        "{}-directive-round-{round}{name_suffix}.md",
        identity.card_hash()?.trim_start_matches("sha256:")
    ));
    persist_named_sheet(&path, identity, sheet, events_path)
}

fn persist_named_sheet(
    path: &Path,
    identity: &ConfirmationIdentity,
    sheet: &GeneratedSheet,
    events_path: Option<&Path>,
) -> anyhow::Result<PathBuf> {
    let content = crate::eval_events::final_sink(
        &sheet.markdown,
        events_path,
        Some(Path::new(&identity.workspace)),
    );
    std::fs::write(path, content.as_bytes())
        .with_context(|| format!("write acceptance sheet {}", path.display()))?;
    Ok(path.to_path_buf())
}

fn contract_added_checks(
    identity: &ConfirmationIdentity,
    events_path: Option<&Path>,
) -> Vec<String> {
    let path = match events_path {
        Some(path) => path,
        None => return Vec::new(),
    };
    let events = crate::eval_events::terminal_report::read_events(Some(path));
    let Some(end) = events
        .iter()
        .rposition(|event| event_name(event) == Some("tui_command_stop"))
    else {
        return Vec::new();
    };
    let start = events[..end]
        .iter()
        .rposition(|event| event_name(event) == Some("tui_command_stop"))
        .map_or(0, |index| index + 1);
    let Some(final_event) = events[start..=end].iter().rev().find(|event| {
        matches!(
            event_name(event),
            Some("ultra_final_acceptance" | "plan_final_contract")
        )
    }) else {
        return Vec::new();
    };
    let mut added = Vec::new();
    if let Some(items) = final_event
        .get("contract_added_checks")
        .and_then(Value::as_array)
    {
        for id in items.iter().filter_map(Value::as_str) {
            if !identity.contract_checks.iter().any(|check| check == id)
                && !added.iter().any(|check| check == id)
            {
                added.push(id.to_string());
            }
        }
    }
    added
}

fn event_name(event: &Value) -> Option<&str> {
    event.get("event").and_then(Value::as_str)
}

fn string<'a>(event: &'a Value, key: &str) -> Option<&'a str> {
    event.get(key).and_then(Value::as_str)
}

fn follow_up_section(projection: &FollowUpProjection) -> String {
    let changes = if projection.changes.is_empty() {
        "  none".to_string()
    } else {
        projection
            .changes
            .iter()
            .map(|change| match change.previous_path.as_deref() {
                Some(previous) => format!(
                    "  - {previous} -> {} ({})",
                    change.path,
                    change.change.as_str()
                ),
                None => format!("  - {} ({})", change.path, change.change.as_str()),
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let list = |values: &[String]| {
        if values.is_empty() {
            "none".to_string()
        } else {
            values.join(", ")
        }
    };
    let checks = if projection.check_results.is_empty() {
        "none".to_string()
    } else {
        projection
            .check_results
            .iter()
            .map(|check| format!("{}={}", check.id, check.result))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let confirmation_source = projection
        .confirmation_source
        .as_deref()
        .map(|source| format!("- Confirmation source: {source}\n"))
        .unwrap_or_default();
    format!(
        "\n\n## 6. Follow-up host verdict\n\n\
         - Verdict: {}\n\
         - Confirmed: {}\n\
         {confirmation_source}\
         - Inspection incomplete: {}\n\
         - Permission: {}\n\
         - Targets: {}\n\
         - Changed files ({}): {}\n\
         - Changes:\n{changes}\n\
         - Out-of-target files ({}): {}\n\
         - Excluded locations ({}): {}\n\
         - Check results: {checks}\n",
        projection.state.as_str(),
        projection.confirmed,
        projection.inspection_incomplete,
        projection.permission.as_str(),
        list(&projection.targets),
        projection.changed_file_count,
        list(&projection.changed_files),
        projection.out_of_target_count,
        list(&projection.out_of_target_files),
        projection.excluded_locations.len(),
        list(&projection.excluded_locations),
    )
}

fn canonical_profile(profile: &str) -> &str {
    match profile {
        "cli" => "python-cli",
        other => other,
    }
}

fn pack_label(identity: &ConfirmationIdentity) -> String {
    match &identity.pack {
        super::confirmation::PackSelection::None => "no pack".to_string(),
        super::confirmation::PackSelection::Pinned {
            id, version, hash, ..
        } => format!("{id}@{version} / {hash}"),
    }
}

fn pack_lines(identity: &ConfirmationIdentity) -> String {
    let label = pack_label(identity);
    match &identity.pack {
        super::confirmation::PackSelection::None => format!("- Pack: {label}"),
        super::confirmation::PackSelection::Pinned { source, .. } => format!(
            "- Pack: {label}\n- Pack source: {}",
            source.japanese_label()
        ),
    }
}

#[cfg(test)]
mod tests {
    use crate::planner::adjudication::contract::IntentId;
    use crate::planner::pack::catalog::{ADMITTED_PACKS, PackSource};
    use crate::planner::profile::ProfileId;
    use crate::tui::boundary_shell::band_catalog::value_for;
    use crate::tui::boundary_shell::confirmation::{ExecutionPins, PackSelection};
    use crate::tui::boundary_shell::family_catalog::TaskFamilyId;
    use crate::tui::boundary_shell::route::{RouteBasis, RouteCandidate};

    use super::*;

    fn identity(root: &Path) -> ConfirmationIdentity {
        let route = RouteCandidate {
            profile: ProfileId::Ingest,
            intent: IntentId::Create,
            family: TaskFamilyId::List,
            bases: vec![RouteBasis {
                rule: "fixture",
                observation: "list".to_string(),
            }],
            contract_ref: "docs/ingest-profile-contract.md",
        };
        ConfirmationIdentity::new(
            "create ingest".to_string(),
            root,
            &route,
            value_for("ingest", IntentId::Create, TaskFamilyId::List).unwrap(),
            ExecutionPins {
                planner_provider: "ollama".to_string(),
                planner_model: "planner".to_string(),
                executor_provider: "ollama".to_string(),
                executor_model: "executor".to_string(),
                preset: "profile".to_string(),
                think: None,
                openai_compatible_base_url: None,
                openai_compatible_context_budget: None,
            },
            PackSelection::None,
        )
        .unwrap()
    }

    #[test]
    fn sheet_uses_terminal_event_without_upgrading_a_failed_run() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({
                "event": "tui_command_stop",
                "effective_profile": "ingest",
                "status": "failed",
                "assurance_level": "failed",
                "assurance_reason": "source_binding_violation",
                "runtime_acceptance_status": "failed",
                "final_acceptance_status": "failed",
                "release_gate_status": "failed",
                "stop_reason": "N2 rejected an invented event",
            }),
        );
        let sheet = generate(&identity(dir.path()), Some(&events), false).unwrap();
        assert!(!sheet.full);
        assert_eq!(
            sheet.section5.as_deref(),
            Some("N2 rejected an invented event")
        );
        assert!(sheet.markdown.contains("Assurance: failed"));
        assert!(
            sheet
                .markdown
                .contains("Contract checks: N1, N2, N3, N4, N5")
        );
    }

    #[test]
    fn pack_lines_add_a_supply_source_only_for_a_pinned_pack() {
        let dir = tempfile::tempdir().unwrap();
        let mut identity = identity(dir.path());
        assert_eq!(pack_lines(&identity), "- Pack: no pack");

        identity.pack = PackSelection::Pinned {
            id: "cli-assist".to_string(),
            version: "1.1.0".to_string(),
            hash: ADMITTED_PACKS[1].hash.to_string(),
            point: "cli-validation".to_string(),
            source: PackSource::Admitted,
        };
        assert_eq!(
            pack_lines(&identity),
            format!(
                "- Pack: cli-assist@1.1.0 / {}\n- Pack source: 承認済み",
                ADMITTED_PACKS[1].hash
            )
        );
    }
}
