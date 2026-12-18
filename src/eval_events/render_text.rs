use std::path::Path;

use serde_json::Value;

use super::CompletionProjection;
use super::report_mask::{
    collapse_whitespace, final_sink, final_sink_with_format, flatten_newlines, legacy_heuristics,
    snippet_heuristics,
};

const HEADLESS_SCHEMA: &str = "commandagent.headless-summary/v1";

const CARD_FIELD_HEADINGS: &[&str] = &[
    "| persistence_after_reload | ",
    "- Primary stop reason: ",
    "- Phases completed: ",
    "- Resumed from: ",
    "- Telemetry: ",
    "- Time profile: ",
    "- Recovery prompt: ",
    "- Recovery UltraPlan: ",
    "- resume: ",
    "- Suggested command: ",
    "- Suggested YAML command: ",
    "- Next action: ",
];

const FAILURE_FIELD_HEADINGS: &[&str] = &[
    "Task status: ",
    "Failed phase: ",
    "Phases completed: ",
    "Primary stop reason: ",
    "Recovery prompt command: ",
    "Recovery UltraPlan command: ",
    "Run summary: ",
    "=======================================================================",
];

fn raw_render_stop_reason_text(value: &str) -> String {
    let parts = super::parse_stop_reason_parts(value);
    let mut lines = Vec::new();
    let free_text =
        super::truncate_whole_tokens(&collapse_whitespace(&parts.free_text), super::SNIPPET_LIMIT);
    if !free_text.is_empty() {
        lines.push(free_text);
    }
    for (label, values) in [("Paths", &parts.paths), ("Commands", &parts.commands)] {
        let values = values
            .iter()
            .map(|value| collapse_whitespace(value))
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>();
        if values.is_empty() {
            continue;
        }
        lines.push(format!("{label}:"));
        lines.extend(values.into_iter().map(|value| format!("- {value}")));
    }
    if lines.is_empty() {
        "unknown".to_string()
    } else {
        lines.join("\n")
    }
}

fn format_card_stop_reason(value: &str) -> String {
    let rendered = raw_render_stop_reason_text(value);
    let first_line = rendered.lines().next().unwrap_or("unknown");
    super::truncate_whole_tokens(first_line, super::SNIPPET_LIMIT)
}

pub(crate) fn post_catalog_headless_value(marker: &str, value: &mut Value) {
    let is_headless = value
        .get("schema_version")
        .and_then(Value::as_str)
        .is_some_and(|schema| schema == HEADLESS_SCHEMA);
    if !is_headless {
        return;
    }
    if let Some(Value::Array(commands)) = value.get_mut("verify_commands") {
        for item in commands {
            if let Value::String(command) = item {
                let flattened = flatten_newlines(command);
                let clean = snippet_heuristics(&flattened, marker);
                *command = clean.chars().take(super::SNIPPET_LIMIT).collect();
            }
        }
    }
    if let Some(Value::String(stop_reason)) = value.get_mut("stop_reason") {
        let clean = legacy_heuristics(stop_reason, marker);
        *stop_reason = raw_render_stop_reason_text(&clean);
    }
}

pub fn render_tui_completion_output(output: &str, projection: &CompletionProjection) -> String {
    render_tui_completion_output_scoped(None, None, output, projection)
}

pub fn render_tui_completion_output_scoped(
    events_path: Option<&Path>,
    workspace_root: Option<&Path>,
    output: &str,
    projection: &CompletionProjection,
) -> String {
    if projection.release_gate == "not_applicable"
        && projection.final_acceptance == "not_checked"
        && projection.runtime_acceptance == "not_checked"
    {
        return final_sink(output, events_path, workspace_root);
    }
    let mut output = format!(
        "{}\n\nCommand status: {}\nCommand completion: {}\nTask status: {}\nRuntime acceptance: {}\nFinal acceptance: {}\nRelease gate: {}\ncompletion_contract_verification_enabled={}\nexternal_contract_checked={}\nPlanner diagnostics: normalizations={} retries={} quality_warnings={} quality_issues={}\nPlanner release risk: {}\nNext action: {}",
        output,
        projection.command_completion,
        projection.command_completion,
        projection.task_status,
        projection.runtime_acceptance,
        projection.final_acceptance,
        projection.release_gate,
        projection.completion_contract_verification_enabled,
        projection.external_contract_checked,
        projection.planner_verify_normalization_count,
        projection.planner_retry_count,
        projection.planner_quality_warning_count,
        projection.planner_quality_issue_count,
        projection.planner_release_risk,
        projection.next_action
    );
    if !projection.assurance_level.is_empty() {
        output.push_str("\nAssurance: ");
        output.push_str(&projection.assurance_level);
        if !projection.assurance_reason.is_empty() {
            output.push_str(" (");
            output.push_str(&projection.assurance_reason);
            output.push(')');
        }
    }
    if !projection.recovery_ultra_plan_path.is_empty()
        || !projection.suggested_recovery_yaml_command.is_empty()
    {
        output.push_str("\nRecovery UltraPlan: ");
        output.push_str(super::missing_if_empty(
            &projection.recovery_ultra_plan_path,
        ));
        if !projection.suggested_recovery_yaml_command.is_empty() {
            output.push_str("\nSuggested recovery command: ");
            output.push_str(&projection.suggested_recovery_yaml_command);
        }
    } else if !projection.recovery_prompt_path.is_empty()
        || !projection.suggested_recovery_command.is_empty()
    {
        output.push_str("\nRecovery prompt: ");
        output.push_str(super::missing_if_empty(&projection.recovery_prompt_path));
        if !projection.suggested_recovery_command.is_empty() {
            output.push_str("\nSuggested recovery command: ");
            output.push_str(&projection.suggested_recovery_command);
        }
    }
    final_sink(&output, events_path, workspace_root)
}

pub fn render_terminal_summary_card(
    path: Option<&Path>,
    primary_stop_reason: &str,
    projection: &CompletionProjection,
) -> String {
    render_terminal_summary_card_for_scope(path, None, primary_stop_reason, projection)
}

pub fn render_terminal_summary_card_for_scope(
    path: Option<&Path>,
    workspace_root: Option<&Path>,
    primary_stop_reason: &str,
    projection: &CompletionProjection,
) -> String {
    let events = super::read_event_values(path);
    let summary_text = super::read_run_summary(path).unwrap_or_default();
    let (completed, total) = super::phase_counts_from_events(&events)
        .or_else(|| super::phase_counts_from_summary(&summary_text))
        .unwrap_or((None, None));
    let mut lines = vec![
        "### Terminal summary".to_string(),
        format!(
            "- Status: {} · Assurance: {}",
            projection.status,
            super::assurance_display(projection)
        ),
        "| Gate | Recorded value |".to_string(),
        "| --- | --- |".to_string(),
        format!("| task_status | {} |", projection.task_status),
        format!("| release_gate_status | {} |", projection.release_gate),
        format!(
            "| final_acceptance_status | {} |",
            projection.final_acceptance
        ),
        format!(
            "| browser_readiness_status | execution={} status={} |",
            projection.browser_readiness_execution_status, projection.browser_readiness
        ),
        format!(
            "| interaction_evidence_status | execution={} status={} |",
            projection.interaction_evidence_execution_status, projection.interaction_evidence
        ),
        format!(
            "| persistence_after_reload | {} |",
            super::persistence_display(projection)
        ),
        format!("- Primary stop reason: {primary_stop_reason}"),
        format!(
            "- Phases completed: {}",
            super::phase_count_display(completed, total)
        ),
    ];
    if let Some(resumed_from) = super::latest_event_field(&events, &["resumed_from"]) {
        lines.push(format!("- Resumed from: {resumed_from}"));
    }
    if let Some(telemetry) = super::terminal_card_telemetry(projection) {
        lines.push(format!("- Telemetry: {telemetry}"));
    }
    let time_profile = crate::time_profile::aggregate_events(&events);
    if time_profile.total_ms() > 0 {
        lines.push(format!("- {}", time_profile.summary_line()));
    }
    if !projection.recovery_prompt_path.is_empty() {
        lines.push(format!(
            "- Recovery prompt: {}",
            projection.recovery_prompt_path
        ));
    }
    if !projection.recovery_ultra_plan_path.is_empty() {
        lines.push(format!(
            "- Recovery UltraPlan: {}",
            projection.recovery_ultra_plan_path
        ));
        if let Some(command) = super::resume_command_for_run(path) {
            lines.push(format!("- resume: {command}"));
        }
    }
    if !projection.suggested_recovery_command.is_empty() {
        lines.push(format!(
            "- Suggested command: {}",
            projection.suggested_recovery_command
        ));
    }
    if !projection.suggested_recovery_yaml_command.is_empty() {
        lines.push(format!(
            "- Suggested YAML command: {}",
            projection.suggested_recovery_yaml_command
        ));
    }
    lines.push(format!("- Next action: {}", projection.next_action));
    let raw = lines.join("\n");
    let formatted = final_sink_with_format(
        &raw,
        path,
        workspace_root,
        CARD_FIELD_HEADINGS,
        |heading, value| match heading {
            "- Primary stop reason: " => Some(format_card_stop_reason(value)),
            "| persistence_after_reload | " => Some(super::truncate_whole_tokens(
                &collapse_whitespace(value),
                super::SNIPPET_LIMIT,
            )),
            _ => None,
        },
    );
    let mut output_lines: Vec<&str> = formatted.lines().collect();
    output_lines.truncate(25);
    output_lines.join("\n")
}

fn raw_primary_stop_reason(events: &[Value], summary_text: &str, stop_reason: &str) -> String {
    let missing_evidence = super::latest_missing_evidence_keys(events, stop_reason);
    if !missing_evidence.is_empty() {
        return missing_evidence.join(", ");
    }
    super::latest_event_field(events, &["primary_reason", "stop_reason", "reason"])
        .or_else(|| super::summary_value(summary_text, &["Failure:", "Stop reason:"]))
        .unwrap_or_else(|| stop_reason.to_string())
}

fn display_or_missing(value: &str) -> &str {
    if value.trim().is_empty() {
        "missing"
    } else {
        value
    }
}

fn phase_progress(completed: Option<usize>, total: Option<usize>) -> String {
    match (completed, total) {
        (Some(completed), Some(total)) => format!("{completed}/{total}"),
        (Some(completed), None) => format!("{completed}/unknown"),
        (None, Some(total)) => format!("unknown/{total}"),
        (None, None) => "unknown".to_string(),
    }
}

pub fn render_tui_command_failure_block(
    path: Option<&Path>,
    stop_reason: &str,
    projection: &CompletionProjection,
) -> String {
    render_tui_command_failure_block_for_scope(path, None, stop_reason, projection)
}

pub fn render_tui_command_failure_block_for_scope(
    path: Option<&Path>,
    workspace_root: Option<&Path>,
    stop_reason: &str,
    projection: &CompletionProjection,
) -> String {
    let events = super::read_event_values(path);
    let summary_text = super::read_run_summary(path).unwrap_or_default();
    let failed_phase = super::latest_event_field(
        &events,
        &["failed_phase_id", "failed_phase", "phase_id", "step_id"],
    )
    .or_else(|| super::failed_phase_from_summary(&summary_text))
    .unwrap_or_else(|| "unknown".to_string());
    let (completed_phases, total_phases) = super::phase_counts_from_events(&events)
        .or_else(|| super::phase_counts_from_summary(&summary_text))
        .unwrap_or((None, None));
    let primary_stop_reason = raw_primary_stop_reason(&events, &summary_text, stop_reason);
    let suggested_recovery_command =
        super::latest_event_field(&events, &["suggested_recovery_command"])
            .filter(|value| !value.is_empty())
            .or_else(|| super::non_empty(projection.suggested_recovery_command.clone()))
            .or_else(|| {
                super::summary_value(
                    &summary_text,
                    &[
                        "Suggested prompt command:",
                        "Suggested command:",
                        "Recovery prompt command:",
                        "Suggested recovery command:",
                    ],
                )
            })
            .unwrap_or_default();
    let suggested_recovery_yaml_command =
        super::latest_event_field(&events, &["suggested_recovery_yaml_command"])
            .filter(|value| !value.is_empty())
            .or_else(|| super::non_empty(projection.suggested_recovery_yaml_command.clone()))
            .or_else(|| {
                super::summary_value(
                    &summary_text,
                    &["Suggested YAML command:", "Recovery UltraPlan command:"],
                )
            })
            .unwrap_or_default();
    let summary_path = super::run_summary_path(path)
        .map(|path| super::handoff_display_path(&path))
        .unwrap_or_default();
    let raw = [
        "================ TASK FAILED (process exited normally) ================".to_string(),
        format!(
            "Task status: {}",
            display_or_missing(&projection.task_status)
        ),
        format!("Failed phase: {}", display_or_missing(&failed_phase)),
        format!(
            "Phases completed: {}",
            phase_progress(completed_phases, total_phases)
        ),
        format!(
            "Primary stop reason: {}",
            display_or_missing(&primary_stop_reason)
        ),
        format!(
            "Recovery prompt command: {}",
            display_or_missing(&suggested_recovery_command)
        ),
        format!(
            "Recovery UltraPlan command: {}",
            display_or_missing(&suggested_recovery_yaml_command)
        ),
        format!("Run summary: {}", display_or_missing(&summary_path)),
        "=======================================================================".to_string(),
    ]
    .join("\n");
    final_sink_with_format(
        &raw,
        path,
        workspace_root,
        FAILURE_FIELD_HEADINGS,
        |heading, value| {
            let collapsed = collapse_whitespace(value);
            match heading {
                "Primary stop reason: "
                | "Recovery prompt command: "
                | "Recovery UltraPlan command: " => Some(super::truncate_whole_tokens(
                    &super::normalize_handoff_display_text(collapsed),
                    super::SNIPPET_LIMIT,
                )),
                "Task status: " | "Failed phase: " | "Phases completed: " | "Run summary: " => {
                    Some(super::truncate_whole_tokens(
                        &collapsed,
                        super::SNIPPET_LIMIT,
                    ))
                }
                _ => None,
            }
        },
    )
}

pub fn render_tui_command_incomplete_notice(
    path: Option<&Path>,
    projection: &CompletionProjection,
) -> Option<String> {
    render_tui_command_incomplete_notice_for_scope(path, None, projection)
}

pub fn render_tui_command_incomplete_notice_for_scope(
    path: Option<&Path>,
    workspace_root: Option<&Path>,
    projection: &CompletionProjection,
) -> Option<String> {
    if projection.command_completion != "completed"
        || !super::command_returned_incomplete(projection)
    {
        return None;
    }
    let raw = crate::tui::status::render_task_incomplete_notice(
        &crate::tui::status::TaskIncompleteNotice {
            status: projection.status.clone(),
            task_status: projection.task_status.clone(),
            summary_path: super::run_summary_path(path)
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
        },
    );
    Some(final_sink(&raw, path, workspace_root))
}
