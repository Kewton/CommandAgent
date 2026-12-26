use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TerminalStatus {
    Completed,
    Failed,
    Interrupted,
}

impl TerminalStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
        }
    }

    fn default_exit_code(self) -> i32 {
        match self {
            Self::Completed => 0,
            Self::Failed => 1,
            Self::Interrupted => 130,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VerificationStatus {
    Passed,
    Failed,
    TimedOut,
    NotRun,
    NotRecorded,
}

impl VerificationStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
            Self::NotRun => "not_run",
            Self::NotRecorded => "not_recorded",
        }
    }

    fn from_value(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "pass" | "passed" | "success" | "succeeded" | "ok" => Self::Passed,
            "fail" | "failed" | "error" => Self::Failed,
            "timeout" | "timed_out" => Self::TimedOut,
            "not_run" | "not_attempted" | "skipped" | "not_applicable" => Self::NotRun,
            _ => Self::NotRecorded,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerificationObservation {
    pub(crate) command: String,
    pub(crate) status: VerificationStatus,
    pub(crate) exit_code: Option<i32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TerminalReport {
    pub(crate) status: Option<TerminalStatus>,
    pub(crate) assurance: Option<String>,
    pub(crate) gate: Option<String>,
    pub(crate) stop_reason: Option<String>,
    /// The `next_action` string to display. A closed action word is a fixed
    /// identifier and is shown as-is, so the renderer's acceptance-unverified
    /// comparison and the display read the same value.
    pub(crate) next_action: Option<String>,
    pub(crate) changed_files: Vec<String>,
    pub(crate) changed_files_recorded: bool,
    pub(crate) changed_files_truncated: bool,
    pub(crate) verifications: Vec<VerificationObservation>,
    pub(crate) exit_code: Option<i32>,
}

pub(crate) fn project(
    events: &[Value],
    events_path: Option<&Path>,
    workspace_root: Option<&Path>,
    status_override: Option<TerminalStatus>,
    exit_code_override: Option<i32>,
) -> TerminalReport {
    let terminal = latest_terminal(events);
    let status = status_override.or_else(|| terminal.and_then(status_from_event));
    let workspace = workspace_root
        .map(Path::to_path_buf)
        .or_else(|| workspace_from_events(events))
        .or_else(|| events_path.and_then(workspace_from_standard_events_path));
    let assurance = terminal
        .and_then(|event| text(event, "assurance_level"))
        .or_else(|| latest_event_text(events, "ultra_final_acceptance", "assurance_level"));
    let gate = terminal
        .and_then(|event| text(event, "release_gate_status"))
        .or_else(|| latest_event_text(events, "ultra_final_acceptance", "release_gate_status"))
        .or_else(|| latest_event_text(events, "plan_final_contract", "release_gate_status"));
    let context = crate::sensitive_data::report_context_for(events_path, workspace_root);
    let stop_reason = terminal
        .and_then(|event| {
            text(event, "stop_reason")
                .or_else(|| text(event, "primary_reason"))
                .or_else(|| text(event, "failure_kind"))
        })
        .map(|reason| {
            let scrubbed = mask_projected(context.as_ref(), Some(reason), CLOSED_STOP_REASON)
                .unwrap_or_default();
            super::render_stop_reason_text(&scrubbed)
        })
        .or_else(|| (status == Some(TerminalStatus::Completed)).then(|| "completed".to_string()));
    let next_action = terminal
        .and_then(|event| {
            text(event, "next_action").or_else(|| text(event, "recovery_next_action"))
        })
        .or_else(|| {
            latest_event_text(events, "ultra_final_acceptance", "next_action")
                .or_else(|| latest_event_text(events, "plan_final_contract", "next_action"))
                .filter(|value| value != "none")
        });
    let exit_code = exit_code_override.or_else(|| status.map(TerminalStatus::default_exit_code));

    // Every projected string is masked here, before it reaches the renderer:
    // it comes from the events file and never passes through `summary_body`'s
    // scrub. A closed value the product defines keeps its identity (the
    // renderer compares some of them, and the language translates them); any
    // other value is one free-text value, masked as a whole so a multi-line
    // value still matches.
    let assurance = mask_projected(context.as_ref(), assurance, CLOSED_ASSURANCE);
    let gate = mask_projected(context.as_ref(), gate, CLOSED_GATE);
    // A closed action word is a fixed identifier, so `register_credential`
    // refuses it and the display can keep it as-is: the acceptance-unverified
    // decision compares exactly what the report shows.
    let next_action = mask_projected(context.as_ref(), next_action, CLOSED_NEXT_ACTION);
    let protected =
        events_path.is_some_and(|path| crate::tui::repl::run_exit::is_protected_path(Some(path)));
    let (changed_files, changed_files_truncated) = if protected {
        match changed_paths_from_events(events) {
            Some(collected) if !collected.paths.is_empty() || collected.truncated => {
                (Some(collected.paths), collected.truncated)
            }
            _ => (None, false),
        }
    } else {
        match workspace.as_deref() {
            Some(workspace) => match git_changed_files(workspace) {
                Some(paths) => (Some(paths), false),
                None => match changed_paths_from_events(events) {
                    Some(collected) => (Some(collected.paths), collected.truncated),
                    None => (None, false),
                },
            },
            None => match changed_paths_from_events(events) {
                Some(collected) => (Some(collected.paths), collected.truncated),
                None => (Some(Vec::new()), false),
            },
        }
    };
    let changed_files_recorded = changed_files.is_some();
    let changed_files = changed_files
        .unwrap_or_default()
        .into_iter()
        .map(|path| mask_projected_text(context.as_ref(), &path))
        .collect();
    let verifications = verification_observations(events, context.as_ref());

    TerminalReport {
        status,
        assurance,
        gate,
        stop_reason,
        next_action,
        changed_files,
        changed_files_recorded,
        changed_files_truncated,
        verifications,
        exit_code,
    }
}

/// Assurance levels the product defines. Any other projected value is free text.
const CLOSED_ASSURANCE: &[&str] = &["full", "partial", "static", "failed", "reduced"];

/// Release-gate statuses the product defines.
const CLOSED_GATE: &[&str] = &[
    "pass",
    "passed",
    "failed",
    "partial",
    "not_applicable",
    "not_checked",
    "not_recorded",
];

/// Stop reasons the product defines; the renderer and the language recognize
/// these. Every other stop reason is free text.
const CLOSED_STOP_REASON: &[&str] = &["completed", "interrupted by user"];

/// The closed `next_action` vocabulary. These are fixed identifiers
/// (`sensitive_data/fixed_identifiers.rs`), so a credential equal to one is
/// refused at registration and the display can show it unmasked — the same
/// value the acceptance-unverified decision compares.
const CLOSED_NEXT_ACTION: &[&str] = &[
    "none",
    "fix_command_failure",
    "resume_or_rerun_command",
    "inspect_summary_and_resume_or_rerun",
    "inspect_process_tree",
    "inspect_internal_panic",
    "run_acceptance_or_review_changes",
    "run_setup_interaction_probe_to_enable_interaction_release_checks",
    "collect_missing_release_evidence_or_continue_release_recovery",
    "collect_missing_final_acceptance_evidence",
    "repair_release_gate_failure",
    "repair_final_acceptance_failure",
    "terminal_handoff",
    "retry_once",
];

/// Mask a projected value unless it is one of the product's closed values.
fn mask_projected(
    context: Option<&crate::sensitive_data::RedactionContext>,
    value: Option<String>,
    closed: &[&str],
) -> Option<String> {
    value.map(|value| {
        if closed.contains(&value.as_str()) {
            value
        } else {
            mask_projected_text(context, &value)
        }
    })
}

fn mask_projected_text(
    context: Option<&crate::sensitive_data::RedactionContext>,
    value: &str,
) -> String {
    match context {
        Some(context) => context.scrub_text(value),
        None => value.to_string(),
    }
}

/// Every line that is one JSON value, in file order. A line cut inside a
/// multi-byte character or otherwise malformed is skipped on its own; the whole
/// lines around it are still returned.
pub(crate) fn read_events(path: Option<&Path>) -> Vec<Value> {
    super::event_reader::read_lenient_opt(path)
}

fn latest_terminal(events: &[Value]) -> Option<&Value> {
    events
        .iter()
        .rev()
        .find(|event| event_name(event) == Some("run_stop"))
        .or_else(|| {
            events
                .iter()
                .rev()
                .find(|event| event_name(event) == Some("tui_command_stop"))
        })
}

fn status_from_event(event: &Value) -> Option<TerminalStatus> {
    let recorded = event.get("status").and_then(Value::as_str).unwrap_or("");
    if matches!(recorded, "interrupted" | "aborted") {
        return Some(TerminalStatus::Interrupted);
    }
    event
        .get("ok")
        .and_then(Value::as_bool)
        .map(|ok| {
            if ok {
                TerminalStatus::Completed
            } else {
                TerminalStatus::Failed
            }
        })
        .or(match recorded {
            "completed" | "complete" | "partial" => Some(TerminalStatus::Completed),
            "failed" | "incomplete" => Some(TerminalStatus::Failed),
            _ => None,
        })
}

fn latest_event_text(events: &[Value], name: &str, key: &str) -> Option<String> {
    events.iter().rev().find_map(|event| {
        (event_name(event) == Some(name))
            .then(|| text(event, key))
            .flatten()
    })
}

fn event_name(event: &Value) -> Option<&str> {
    event.get("event").and_then(Value::as_str)
}

fn text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn workspace_from_events(events: &[Value]) -> Option<PathBuf> {
    let value = events.iter().rev().find_map(|event| {
        (event_name(event) == Some("run_start"))
            .then(|| text(event, "workspace_root"))
            .flatten()
    })?;
    (!value.contains("<user>"))
        .then(|| PathBuf::from(value))
        .filter(|path| path.is_dir())
}

fn workspace_from_standard_events_path(path: &Path) -> Option<PathBuf> {
    let run_dir = path.parent()?;
    let runs_dir = run_dir.parent()?;
    let state_dir = runs_dir.parent()?;
    if path.file_name()?.to_str()? == "events.jsonl"
        && runs_dir.file_name()?.to_str()? == "runs"
        && matches!(state_dir.file_name()?.to_str()?, ".commandagent" | ".anvil")
    {
        state_dir.parent().map(Path::to_path_buf)
    } else {
        None
    }
}

fn git_changed_files(workspace: &Path) -> Option<Vec<String>> {
    let mut command = Command::new("git");
    command
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(workspace)
        .args([
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--",
            ".",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let Ok(output) = crate::bounded_process::run_with_timeout(&mut command, Duration::from_secs(2))
    else {
        return None;
    };
    if !output.success() || output.stdout_dropped_bytes > 0 {
        return None;
    }
    Some(changed_files_from_output(&output))
}

struct EventChangedPaths {
    paths: Vec<String>,
    truncated: bool,
}

fn changed_paths_from_events(events: &[Value]) -> Option<EventChangedPaths> {
    let mut recorded = false;
    let mut truncated = false;
    let mut paths = Vec::new();
    for event in events {
        if event
            .get("changed_paths_truncated")
            .and_then(Value::as_bool)
            == Some(true)
        {
            truncated = true;
        }
        let Some(changed) = event.get("changed_paths").and_then(Value::as_array) else {
            continue;
        };
        recorded = true;
        for path in changed {
            if let Some(path) = path.as_str().map(str::trim).filter(|path| !path.is_empty()) {
                paths.push(path.to_string());
            }
        }
    }
    if recorded || truncated {
        paths.sort();
        paths.dedup();
        Some(EventChangedPaths { paths, truncated })
    } else {
        None
    }
}

#[cfg(test)]
fn changed_files(workspace: &Path) -> Vec<String> {
    git_changed_files(workspace).unwrap_or_default()
}

fn changed_files_from_output(output: &crate::bounded_process::BoundedProcessOutput) -> Vec<String> {
    if !output.success() || output.stdout_dropped_bytes > 0 {
        return Vec::new();
    }
    parse_porcelain_v1_z(&output.stdout)
}

fn parse_porcelain_v1_z(bytes: &[u8]) -> Vec<String> {
    let records = bytes.split(|byte| *byte == 0).collect::<Vec<_>>();
    let mut paths = Vec::new();
    let mut index = 0usize;
    while index < records.len() {
        let record = records[index];
        index += 1;
        if record.len() < 4 || record[2] != b' ' {
            continue;
        }
        let renamed_or_copied =
            matches!(record[0], b'R' | b'C') || matches!(record[1], b'R' | b'C');
        let path = String::from_utf8_lossy(&record[3..]).trim().to_string();
        if !path.is_empty() {
            paths.push(path);
        }
        if renamed_or_copied && index < records.len() {
            index += 1;
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

fn verification_observations(
    events: &[Value],
    context: Option<&crate::sensitive_data::RedactionContext>,
) -> Vec<VerificationObservation> {
    let mut observations = BTreeMap::<String, VerificationObservation>::new();
    let current_run_start = events
        .iter()
        .rposition(|event| event.get("event").and_then(Value::as_str) == Some("run_start"))
        .unwrap_or(0);
    for (index, event) in events.iter().enumerate() {
        collect_declared_commands(event, &mut observations, context);
        if index >= current_run_start {
            collect_declared_verification_event(event, &mut observations, context);
        }
        collect_verify_command_observation(event, &mut observations, context);
        collect_declarative_command_check(event, &mut observations, context);
        collect_build_verifier_observations(event, &mut observations, context);
        collect_timeout_observation(event, &mut observations, context);
    }
    observations.into_values().collect()
}

fn collect_verify_command_observation(
    event: &Value,
    observations: &mut BTreeMap<String, VerificationObservation>,
    context: Option<&crate::sensitive_data::RedactionContext>,
) {
    if event_name(event) != Some("verify_command_observed") {
        return;
    }
    let Some(command) = text(event, "effective_command") else {
        return;
    };
    let status = text(event, "status")
        .as_deref()
        .map(VerificationStatus::from_value)
        .unwrap_or(VerificationStatus::NotRecorded);
    record_observation(observations, command, status, None, context);
}

fn collect_declared_verification_event(
    event: &Value,
    observations: &mut BTreeMap<String, VerificationObservation>,
    context: Option<&crate::sensitive_data::RedactionContext>,
) {
    match event_name(event) {
        Some("declared_verify_configured") => {
            for command in string_array(event, "commands") {
                record_observation(
                    observations,
                    command,
                    VerificationStatus::NotRun,
                    None,
                    context,
                );
            }
        }
        Some("declared_verify_result") => {
            for result in event
                .get("verify_command_results")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let Some(command) = text(result, "command") else {
                    continue;
                };
                let status = text(result, "status")
                    .as_deref()
                    .map(VerificationStatus::from_value)
                    .unwrap_or(VerificationStatus::NotRecorded);
                let exit_code = result
                    .get("exit_code")
                    .and_then(Value::as_i64)
                    .and_then(|code| i32::try_from(code).ok());
                record_observation(observations, command, status, exit_code, context);
            }
        }
        _ => {}
    }
}

fn collect_declared_commands(
    event: &Value,
    observations: &mut BTreeMap<String, VerificationObservation>,
    context: Option<&crate::sensitive_data::RedactionContext>,
) {
    let recorded_status = event
        .get("verification_summary")
        .and_then(|summary| summary.get("status"))
        .and_then(Value::as_str)
        .map(VerificationStatus::from_value)
        .unwrap_or(VerificationStatus::NotRecorded);
    for key in ["verify", "verify_commands"] {
        for command in string_array(event, key) {
            record_observation(observations, command, recorded_status, None, context);
        }
    }
}

fn collect_declarative_command_check(
    event: &Value,
    observations: &mut BTreeMap<String, VerificationObservation>,
    context: Option<&crate::sensitive_data::RedactionContext>,
) {
    if event_name(event) != Some("declarative_command_check_result") {
        return;
    }
    let command = event
        .get("argv")
        .and_then(Value::as_array)
        .map(|argv| {
            argv.iter()
                .filter_map(Value::as_str)
                .map(shell_display_arg)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|command| !command.is_empty());
    let Some(command) = command else {
        return;
    };
    let status = text(event, "status")
        .as_deref()
        .map(VerificationStatus::from_value)
        .unwrap_or(VerificationStatus::NotRecorded);
    let exit_code = event
        .get("observed_exit_code")
        .and_then(Value::as_i64)
        .and_then(|code| i32::try_from(code).ok());
    record_observation(observations, command, status, exit_code, context);
}

fn collect_build_verifier_observations(
    event: &Value,
    observations: &mut BTreeMap<String, VerificationObservation>,
    context: Option<&crate::sensitive_data::RedactionContext>,
) {
    if let Some(values) = event
        .get("build_verifier_observations")
        .and_then(Value::as_array)
    {
        for value in values {
            collect_build_observation(value, observations, context);
        }
    }
    if let Some(values) = event
        .get("build_verifier_lifecycle")
        .and_then(Value::as_array)
    {
        for lifecycle in values {
            if let Some(observation) = lifecycle
                .get("after_setup")
                .filter(|value| !value.is_null())
                .or_else(|| lifecycle.get("before_setup"))
            {
                collect_build_observation(observation, observations, context);
            }
        }
    }
}

fn collect_build_observation(
    value: &Value,
    observations: &mut BTreeMap<String, VerificationObservation>,
    context: Option<&crate::sensitive_data::RedactionContext>,
) {
    let Some(command) = text(value, "command") else {
        return;
    };
    let status = text(value, "status")
        .as_deref()
        .map(VerificationStatus::from_value)
        .unwrap_or(VerificationStatus::NotRecorded);
    record_observation(observations, command, status, None, context);
}

fn collect_timeout_observation(
    event: &Value,
    observations: &mut BTreeMap<String, VerificationObservation>,
    context: Option<&crate::sensitive_data::RedactionContext>,
) {
    match event_name(event) {
        Some("verify_command_timeout") => {
            if let Some(command) = text(event, "command") {
                record_observation(
                    observations,
                    command,
                    VerificationStatus::TimedOut,
                    None,
                    context,
                );
            }
        }
        Some("verify_command_timeout_substitution") => {
            if let Some(command) = text(event, "substitution") {
                let status = text(event, "status")
                    .as_deref()
                    .map(VerificationStatus::from_value)
                    .unwrap_or(VerificationStatus::NotRecorded);
                record_observation(observations, command, status, None, context);
            }
        }
        _ => {}
    }
}

fn record_observation(
    observations: &mut BTreeMap<String, VerificationObservation>,
    command: String,
    status: VerificationStatus,
    exit_code: Option<i32>,
    context: Option<&crate::sensitive_data::RedactionContext>,
) {
    let command = mask_projected_text(context, command.trim());
    let command = super::body_snippet(&command);
    if command.is_empty() {
        return;
    }
    let current = observations.get(&command);
    if status == VerificationStatus::NotRecorded
        && current.is_some_and(|observation| observation.status != VerificationStatus::NotRecorded)
    {
        return;
    }
    observations.insert(
        command.clone(),
        VerificationObservation {
            command,
            status,
            exit_code,
        },
    );
}

fn string_array(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn shell_display_arg(value: &str) -> String {
    if value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/' | ':'))
    {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The review of Issue #1059: once a broken line no longer hides the whole
    /// line before it, the terminal report projects that line's free text
    /// (`Next action`, `Stop reason`) ahead of the caller's body, past
    /// `summary_body`'s scrub. Both summary writers must scrub the rendered
    /// document with the events path's scope, so a registered value that only
    /// the kept line holds never reaches `summary.md`, while the fixed status
    /// and the ordinary event fields still render.
    #[test]
    fn a_projected_next_action_is_scrubbed_before_the_summary_is_saved() {
        crate::eval_events::summary_language::with_language_for_test(
            crate::eval_events::summary_language::SummaryLanguage::English,
            projected_next_action_summary,
        );
    }

    fn projected_next_action_summary() {
        let secret = "SYNTHETIC_NEXT_ACTION_SECRET_42";
        let root = tempfile::tempdir().unwrap();
        let path = root
            .path()
            .join(".commandagent/runs/review-run/events.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let failed = json!({
            "event": "run_stop", "ok": false, "status": "failed",
            "stop_reason": format!("verification failed ({secret})"),
            "next_action": format!("resume_with {secret}"),
        });
        let mut bytes = serde_json::to_vec(&failed).unwrap();
        bytes.push(b'\n');
        // Line 2 is cut inside a multi-byte character and holds no secret.
        bytes.extend_from_slice(b"{\"event\":\"fixture\",\"text\":\"\xE8\xA9\"}\n");
        std::fs::write(&path, &bytes).unwrap();

        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register_credential("review_token", secret).unwrap();
        crate::sensitive_data::install_scope(catalog, Some(root.path()), Some(&path));

        crate::eval_events::write_run_summary(
            Some(&path),
            "Status: failed\nCompleted phases:\n- scaffold",
        );
        let summary = std::fs::read_to_string(path.parent().unwrap().join("summary.md")).unwrap();
        assert!(!summary.contains(secret), "{summary}");
        assert!(summary.contains("<redacted>"), "{summary}");
        assert!(summary.contains("- Result: failed"), "{summary}");
        assert!(
            summary.contains("- Stop reason: verification failed"),
            "{summary}"
        );

        crate::eval_events::append_run_summary(Some(&path), "TUI command failed: phase failed");
        let summary = std::fs::read_to_string(path.parent().unwrap().join("summary.md")).unwrap();
        assert!(!summary.contains(secret), "{summary}");
        assert!(summary.contains("<redacted>"), "{summary}");
        assert!(summary.contains("- Result: failed"), "{summary}");
        assert!(
            summary.contains("---\n\nTUI command failed: phase failed"),
            "{summary}"
        );
        assert!(summary.contains("- scaffold"), "{summary}");

        // Only this test's scope is restored: drop its thread-local scope. The
        // registry entry stays, and the summary writer resolves it by path.
        crate::sensitive_data::set_current(None);
    }

    /// The reviewer's second reproduction: with `Machine details` registered
    /// (and the value kept out of the events file and the body), the
    /// `## Machine details` boundary must survive both writers, so
    /// `append_run_summary` still finds it and renders exactly one
    /// `# Run result` heading. The renderer's fixed text is never scrubbed now;
    /// only the projected values are.
    #[test]
    fn fixed_summary_boundaries_survive_a_registered_heading_value() {
        crate::eval_events::summary_language::with_language_for_test(
            crate::eval_events::summary_language::SummaryLanguage::English,
            fixed_summary_boundaries,
        );
    }

    fn fixed_summary_boundaries() {
        let root = tempfile::tempdir().unwrap();
        let path = root
            .path()
            .join(".commandagent/runs/heading-run/events.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register_unfiltered_for_test("Machine details");
        crate::sensitive_data::install_scope(catalog, Some(root.path()), Some(&path));

        crate::eval_events::write_run_summary(
            Some(&path),
            "Status: failed\nCompleted phases:\n- scaffold",
        );
        let summary = std::fs::read_to_string(path.parent().unwrap().join("summary.md")).unwrap();
        assert!(summary.contains("## Machine details"), "{summary}");

        crate::eval_events::append_run_summary(Some(&path), "TUI command failed: phase failed");
        let summary = std::fs::read_to_string(path.parent().unwrap().join("summary.md")).unwrap();
        assert!(summary.contains("## Machine details"), "{summary}");
        assert_eq!(
            summary.matches("# Run result").count(),
            1,
            "the boundary broke and the previous header was appended twice: {summary}"
        );
        assert!(
            summary.contains("---\n\nTUI command failed: phase failed"),
            "{summary}"
        );

        crate::sensitive_data::set_current(None);
    }

    /// Every projected string field is masked at projection time, except a
    /// closed value the product defines. Each shape below is checked after
    /// `write_run_summary` and again after `append_run_summary`:
    /// a single-line value (in `next_action` and `stop_reason`), the reviewer's
    /// multi-line value whose second line looks like a `Stop reason:` label
    /// (r3), a value equal to the fixed `Machine details` label (the boundary
    /// must survive), a value in `assurance_level` and `release_gate_status`
    /// (r4 blocker 1), a body written with only the path scope registered
    /// (r4 blocker 2), and `run_acceptance_or_review_changes` in `next_action`
    /// (the closed value the "acceptance unverified" decision needs, r4
    /// blocker 3).
    #[test]
    fn projected_fields_are_masked_for_every_value_shape() {
        crate::eval_events::summary_language::with_language_for_test(
            crate::eval_events::summary_language::SummaryLanguage::English,
            every_projected_value_shape,
        );
    }

    fn every_projected_value_shape() {
        let single = "SYNTHETIC_SINGLE_SECRET_42";
        let assurance_secret = "SYNTHETIC_ASSURANCE_SECRET_42";
        let gate_secret = "SYNTHETIC_GATE_SECRET_42";
        let body_secret = "SYNTHETIC_BODY_SECRET_42";
        let multiline = "SYNTHETIC_MULTILINE_SECRET_42\nStop reason: still_a_secret";

        #[derive(Clone, Copy)]
        enum Case {
            Single,
            Multiline,
            FixedLabel,
            AssuranceGate,
            BodyOnlyPathScope,
            AcceptanceUnverified,
        }

        let cases: [(&str, Case, Vec<&str>); 6] = [
            ("single-line", Case::Single, vec![single]),
            ("multiline", Case::Multiline, vec![multiline]),
            ("fixed-label", Case::FixedLabel, vec!["Machine details"]),
            (
                "assurance-gate",
                Case::AssuranceGate,
                vec![assurance_secret, gate_secret],
            ),
            (
                "body-path-scope",
                Case::BodyOnlyPathScope,
                vec![body_secret],
            ),
            (
                "acceptance-unverified",
                Case::AcceptanceUnverified,
                vec![crate::eval_events::ACCEPTANCE_UNVERIFIED_NEXT_ACTION],
            ),
        ];

        for (id, case, registered) in cases {
            let root = tempfile::tempdir().unwrap();
            let path = root
                .path()
                .join(".commandagent/runs")
                .join(id)
                .join("events.jsonl");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();

            let (event, body) = match case {
                Case::Single => (
                    json!({
                        "event": "run_stop", "ok": false, "status": "failed",
                        "stop_reason": format!("verification failed ({single})"),
                        "next_action": format!("resume_with {single}"),
                    }),
                    "Status: failed\nCompleted phases:\n- scaffold",
                ),
                Case::Multiline => (
                    json!({
                        "event": "run_stop", "ok": false, "status": "failed",
                        "next_action": multiline,
                    }),
                    "Status: failed\nCompleted phases:\n- scaffold",
                ),
                Case::FixedLabel => (
                    json!({
                        "event": "run_stop", "ok": false, "status": "failed",
                        "stop_reason": "verification failed",
                        "next_action": "resume_or_rerun_command",
                    }),
                    "Status: failed\nCompleted phases:\n- scaffold",
                ),
                Case::AssuranceGate => (
                    json!({
                        "event": "run_stop", "ok": false, "status": "failed",
                        "assurance_level": assurance_secret,
                        "release_gate_status": gate_secret,
                        "stop_reason": "verification failed",
                        "next_action": "resume_or_rerun_command",
                    }),
                    "Status: failed\nCompleted phases:\n- scaffold",
                ),
                Case::BodyOnlyPathScope => (
                    json!({
                        "event": "run_stop", "ok": false, "status": "failed",
                        "stop_reason": "verification failed",
                        "next_action": "resume_or_rerun_command",
                    }),
                    "Status: failed\nCompleted phases:\n- scaffold\nSYNTHETIC_BODY_SECRET_42",
                ),
                Case::AcceptanceUnverified => (
                    json!({
                        "event": "run_stop", "ok": true, "status": "completed",
                        "next_action": crate::eval_events::ACCEPTANCE_UNVERIFIED_NEXT_ACTION,
                    }),
                    "Status: completed",
                ),
            };
            std::fs::write(&path, format!("{event}\n")).unwrap();
            let mut catalog = crate::sensitive_data::SecretCatalog::new();
            for value in &registered {
                if matches!(case, Case::FixedLabel) {
                    // Issue #1079: the product refuses fixed labels at the
                    // normal entry points, so force this fixture value in.
                    catalog.register_unfiltered_for_test(value);
                    continue;
                }
                // The closed acceptance word and other fixed identifiers are
                // refused here (r8); the other shapes register normally.
                let _ = catalog.register_credential("SYNTHETIC_VALUE", value);
            }
            crate::sensitive_data::install_scope(catalog, Some(root.path()), Some(&path));
            if matches!(case, Case::BodyOnlyPathScope) {
                // Only the path scope is left: the body must still be masked.
                crate::sensitive_data::set_current(None);
            }

            let check = |summary: &str, stage: &str| match case {
                Case::FixedLabel => {
                    assert!(
                        summary.contains("## Machine details"),
                        "{id} {stage}: boundary rewritten: {summary}"
                    );
                    assert_eq!(
                        summary.matches("# Run result").count(),
                        1,
                        "{id} {stage}: header duplicated: {summary}"
                    );
                }
                Case::AcceptanceUnverified => {
                    // r8 (2): a closed action word is a fixed identifier, so it
                    // cannot be registered; the display shows it and the decision
                    // compares that same value.
                    for value in &registered {
                        assert!(
                            crate::sensitive_data::SecretCatalog::new()
                                .register_credential("SYNTHETIC_CLOSED_VALUE", value)
                                .is_err(),
                            "{id}: {value} must not be registrable"
                        );
                    }
                    assert!(
                        summary.contains("acceptance unverified"),
                        "{id} {stage}: decision lost: {summary}"
                    );
                    assert!(
                        summary.contains(&format!(
                            "- Next action: {}",
                            crate::eval_events::ACCEPTANCE_UNVERIFIED_NEXT_ACTION
                        )),
                        "{id} {stage}: decision and display disagree: {summary}"
                    );
                    assert_eq!(
                        summary.matches("# Run result").count(),
                        1,
                        "{id} {stage}: header duplicated: {summary}"
                    );
                }
                _ => {
                    for value in &registered {
                        for line in value.split('\n') {
                            assert!(!summary.contains(line), "{id} {stage}: {summary}");
                        }
                    }
                    assert!(summary.contains("<redacted>"), "{id} {stage}: {summary}");
                }
            };

            crate::eval_events::write_run_summary(Some(&path), body);
            let summary =
                std::fs::read_to_string(path.parent().unwrap().join("summary.md")).unwrap();
            check(&summary, "after write");

            crate::eval_events::append_run_summary(Some(&path), "TUI command failed: phase failed");
            let summary =
                std::fs::read_to_string(path.parent().unwrap().join("summary.md")).unwrap();
            check(&summary, "after append");
            assert!(
                summary.contains("---\n\nTUI command failed: phase failed"),
                "{id}: {summary}"
            );

            // Only this test's scope is restored.
            crate::sensitive_data::set_current(None);
        }
    }

    /// r6 blocker 1: appending re-renders the body read back from `summary.md`,
    /// and that body grows with every append. Masking it must not apply
    /// `summary_body`'s 8,000-character cap, or the accumulated previous body
    /// is truncated the next time the summary is appended to. The registered
    /// value is still masked.
    #[test]
    fn appending_does_not_truncate_the_existing_body() {
        crate::eval_events::summary_language::with_language_for_test(
            crate::eval_events::summary_language::SummaryLanguage::English,
            append_keeps_existing_body,
        );
    }

    fn append_keeps_existing_body() {
        let secret = "SYNTHETIC_APPEND_SECRET_42";
        let written = format!(
            "Status: failed\nWRITE_HEAD_1059\n{}\nWRITE_TAIL_1059\nvalue: {secret}",
            "x".repeat(4_500)
        );
        let appended = format!(
            "APPENDED_HEAD_1059\n{}\nAPPENDED_TAIL_1059",
            "y".repeat(4_500)
        );

        let root = tempfile::tempdir().unwrap();
        let path = root
            .path()
            .join(".commandagent/runs/append-truncation/events.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let event = json!({
            "event": "run_stop", "ok": false, "status": "failed",
            "stop_reason": "verification failed",
            "next_action": "resume_or_rerun_command",
        });
        std::fs::write(&path, format!("{event}\n")).unwrap();

        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register(secret);
        crate::sensitive_data::install_scope(catalog, Some(root.path()), Some(&path));

        // Saved twice, then appended to twice. After the first append the body
        // read back on the second append is already over 8,000 characters.
        crate::eval_events::write_run_summary(Some(&path), &written);
        crate::eval_events::write_run_summary(Some(&path), &written);
        crate::eval_events::append_run_summary(Some(&path), &appended);
        crate::eval_events::append_run_summary(Some(&path), "TUI command failed: phase failed");
        let summary = std::fs::read_to_string(path.parent().unwrap().join("summary.md")).unwrap();

        assert!(summary.contains("WRITE_HEAD_1059"), "{summary}");
        assert!(summary.contains("WRITE_TAIL_1059"), "{summary}");
        assert!(
            summary.contains("APPENDED_HEAD_1059"),
            "the appended body was truncated: {}",
            summary.chars().count()
        );
        assert!(
            summary.contains("APPENDED_TAIL_1059"),
            "the previous body's tail was truncated: {}",
            summary.chars().count()
        );
        assert!(!summary.contains(secret), "{summary}");
        assert!(summary.contains("<redacted>"), "{summary}");
        assert!(
            summary.contains("---\n\nTUI command failed: phase failed"),
            "{summary}"
        );

        // Only this test's scope is restored.
        crate::sensitive_data::set_current(None);
    }

    /// Issue #1059 (2026-11-22): the closed values the projection compares are
    /// fixed identifiers, so a credential equal to one is refused. Nothing gets
    /// registered, so the acceptance decision and the displayed next action see
    /// the same value, and the result stays "acceptance unverified".
    #[test]
    fn a_closed_next_action_cannot_be_registered_as_a_credential() {
        crate::eval_events::summary_language::with_language_for_test(
            crate::eval_events::summary_language::SummaryLanguage::English,
            closed_next_action_is_not_registrable,
        );
    }

    fn closed_next_action_is_not_registrable() {
        let value = crate::eval_events::ACCEPTANCE_UNVERIFIED_NEXT_ACTION;
        let root = tempfile::tempdir().unwrap();
        let path = root
            .path()
            .join(".commandagent/runs/closed-value/events.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let event = json!({
            "event": "run_stop", "ok": true, "status": "completed",
            "next_action": value,
        });
        std::fs::write(&path, format!("{event}\n")).unwrap();

        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        // Refused at the source, which is the whole protection.
        assert!(
            catalog
                .register_credential("SYNTHETIC_CLOSED_VALUE", value)
                .is_err()
        );
        assert!(catalog.is_empty());
        crate::sensitive_data::install_scope(catalog, Some(root.path()), Some(&path));

        for stage in ["write", "append"] {
            if stage == "write" {
                crate::eval_events::write_run_summary(Some(&path), "Status: completed");
            } else {
                crate::eval_events::append_run_summary(Some(&path), "Follow-up detail");
            }
            let summary =
                std::fs::read_to_string(path.parent().unwrap().join("summary.md")).unwrap();
            assert!(
                summary.contains("- Result: acceptance unverified (process completed)"),
                "{stage}: {summary}"
            );
            assert!(
                summary.contains(&format!("- Next action: {value}")),
                "{stage}: the decision and the display disagree: {summary}"
            );
        }

        // Only this test's scope is restored.
        crate::sensitive_data::set_current(None);
    }

    /// r5 blocker 2: `append_run_summary` reads the previous `summary.md` body
    /// back and re-renders it. A value already sitting in that body (written
    /// before the scope, or by another writer) must be masked before the
    /// combined document is saved, and the caller's appended text must not
    /// revive it.
    #[test]
    fn an_existing_summary_body_is_masked_before_it_is_appended() {
        crate::eval_events::summary_language::with_language_for_test(
            crate::eval_events::summary_language::SummaryLanguage::English,
            existing_summary_body_is_masked,
        );
    }

    fn existing_summary_body_is_masked() {
        let secret = "SYNTHETIC_EXISTING_BODY_SECRET_42";
        let root = tempfile::tempdir().unwrap();
        let path = root
            .path()
            .join(".commandagent/runs/existing-body/events.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let event = json!({
            "event": "run_stop", "ok": false, "status": "failed",
            "stop_reason": "verification failed",
            "next_action": "resume_or_rerun_command",
        });
        std::fs::write(&path, format!("{event}\n")).unwrap();
        // A body already on disk that carries the registered value.
        std::fs::write(
            path.parent().unwrap().join("summary.md"),
            format!("Status: failed\nOld detail: {secret}\n"),
        )
        .unwrap();

        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register(secret);
        crate::sensitive_data::install_scope(catalog, Some(root.path()), Some(&path));
        // Only the path scope is registered: the body must still be masked.
        crate::sensitive_data::set_current(None);

        crate::eval_events::append_run_summary(Some(&path), "TUI command failed: phase failed");
        let summary = std::fs::read_to_string(path.parent().unwrap().join("summary.md")).unwrap();
        assert!(!summary.contains(secret), "{summary}");
        assert!(summary.contains("<redacted>"), "{summary}");
        assert!(summary.contains("Old detail: <redacted>"), "{summary}");
        assert!(
            summary.contains("---\n\nTUI command failed: phase failed"),
            "{summary}"
        );

        crate::sensitive_data::set_current(None);
    }

    /// Issue #1197: the scope registry is process-global, so a sibling test's
    /// `reset_scopes_for_tests` used to delete this thread's registration while
    /// the summary writer still needed it. `append_run_summary` resolves the
    /// scope by events path after the thread-local one is dropped, so the body
    /// came back unmasked under parallel load. The reproduction is
    /// deterministic: install, drop the thread-local scope, reset on another
    /// thread, then append.
    #[test]
    fn a_reset_on_another_thread_keeps_this_threads_masked_scope() {
        crate::eval_events::summary_language::with_language_for_test(
            crate::eval_events::summary_language::SummaryLanguage::English,
            cross_thread_reset_keeps_the_scope,
        );
    }

    fn cross_thread_reset_keeps_the_scope() {
        let secret = "SYNTHETIC_CROSS_THREAD_SECRET_42";
        let root = tempfile::tempdir().unwrap();
        let path = root
            .path()
            .join(".commandagent/runs/cross-thread/events.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let event = json!({
            "event": "run_stop", "ok": false, "status": "failed",
            "stop_reason": "verification failed",
            "next_action": "resume_or_rerun_command",
        });
        std::fs::write(&path, format!("{event}\n")).unwrap();
        // A body already on disk that carries the registered value.
        std::fs::write(
            path.parent().unwrap().join("summary.md"),
            format!("Status: failed\nOld detail: {secret}\n"),
        )
        .unwrap();

        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register(secret);
        crate::sensitive_data::install_scope(catalog, Some(root.path()), Some(&path));
        // Only the path scope is registered: the body must still be masked.
        crate::sensitive_data::set_current(None);

        // A sibling test's reset runs on its own thread before the append.
        std::thread::spawn(crate::sensitive_data::reset_scopes_for_tests)
            .join()
            .unwrap();

        crate::eval_events::append_run_summary(Some(&path), "TUI command failed: phase failed");
        let summary = std::fs::read_to_string(path.parent().unwrap().join("summary.md")).unwrap();
        assert!(!summary.contains(secret), "{summary}");
        assert!(summary.contains("Old detail: <redacted>"), "{summary}");
        assert!(
            summary.contains("---\n\nTUI command failed: phase failed"),
            "{summary}"
        );

        // The registration belongs to this thread, so its own reset removes it.
        crate::sensitive_data::reset_scopes_for_tests();
    }

    /// The per-thread reset keeps its original meaning for its own thread: it
    /// still removes every scope the calling thread installed and drops the
    /// thread-local one, so a test that starts from "reset leaves nothing I
    /// installed" is not weakened by the cross-thread isolation above.
    #[test]
    fn a_reset_on_the_calling_thread_removes_its_own_scope() {
        let root = tempfile::tempdir().unwrap();
        let path = root
            .path()
            .join(".commandagent/runs/own-reset/events.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register("SYNTHETIC_OWN_RESET_SECRET_42");
        crate::sensitive_data::install_scope(catalog, Some(root.path()), Some(&path));
        assert!(
            crate::sensitive_data::registered_for(Some(root.path())).is_some(),
            "the install registered the workspace root"
        );
        assert!(
            crate::sensitive_data::registered_for(Some(&path)).is_some(),
            "the install registered the events path"
        );
        assert!(
            crate::sensitive_data::current().is_some(),
            "the install set the thread-local scope"
        );

        crate::sensitive_data::reset_scopes_for_tests();

        assert!(
            crate::sensitive_data::registered_for(Some(root.path())).is_none(),
            "reset left this thread's workspace scope registered"
        );
        assert!(
            crate::sensitive_data::registered_for(Some(&path)).is_none(),
            "reset left this thread's events scope registered"
        );
        assert!(
            crate::sensitive_data::current().is_none(),
            "reset left the thread-local scope installed"
        );
    }

    #[test]
    fn porcelain_parser_returns_destination_paths_and_handles_spaces() {
        let parsed = parse_porcelain_v1_z(
            b" M src/main.rs\0?? notes with spaces.md\0R  src/new.rs\0src/old.rs\0",
        );
        assert_eq!(
            parsed,
            ["notes with spaces.md", "src/main.rs", "src/new.rs"]
        );
    }

    #[test]
    fn git_changed_files_are_sorted_and_deduplicated() {
        let root = tempfile::tempdir().unwrap();
        assert!(
            Command::new("git")
                .args(["init", "--quiet"])
                .current_dir(root.path())
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(root.path().join("tracked.txt"), "before\n").unwrap();
        assert!(
            Command::new("git")
                .args(["add", "tracked.txt"])
                .current_dir(root.path())
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(root.path().join("tracked.txt"), "after\n").unwrap();
        std::fs::write(root.path().join("new file.txt"), "new\n").unwrap();

        assert_eq!(changed_files(root.path()), ["new file.txt", "tracked.txt"]);
    }

    fn successful_bounded_output(
        stdout: &[u8],
        stdout_dropped_bytes: u64,
    ) -> crate::bounded_process::BoundedProcessOutput {
        let status = Command::new("sh").arg("-c").arg("exit 0").status().unwrap();
        crate::bounded_process::BoundedProcessOutput {
            kind: crate::bounded_process::BoundedProcessOutcomeKind::Exited,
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
    fn changed_files_is_empty_when_stdout_dropped_bytes() {
        let output = successful_bounded_output(b" M src/main.rs\0", 0);
        assert_eq!(changed_files_from_output(&output), ["src/main.rs"]);

        let dropped = successful_bounded_output(b" M src/main.rs\0", 1);
        assert!(changed_files_from_output(&dropped).is_empty());
    }

    #[test]
    fn changed_files_falls_back_to_events_when_git_is_unavailable() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let events = vec![
            json!({
                "event": "plan_step_completed",
                "changed_paths": ["src/app.rs", "docs/guide.md", "src/app.rs"],
            }),
            json!({"event": "tui_command_stop", "ok": true, "status": "completed"}),
        ];

        let report = project(&events, None, Some(&workspace), None, None);

        assert!(report.changed_files_recorded);
        assert_eq!(report.changed_files, ["docs/guide.md", "src/app.rs"]);
    }

    #[test]
    fn changed_files_stay_zero_when_git_succeeds_with_no_changes() {
        let root = tempfile::tempdir().unwrap();
        assert!(
            Command::new("git")
                .args(["init", "--quiet"])
                .current_dir(root.path())
                .status()
                .unwrap()
                .success()
        );
        let events = vec![json!({"event": "plan_step_completed", "changed_paths": ["src/app.rs"]})];

        let report = project(&events, None, Some(root.path()), None, None);

        assert!(report.changed_files_recorded);
        assert!(report.changed_files.is_empty());
    }

    #[test]
    fn changed_files_are_unrecorded_when_git_and_events_have_none() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let events = vec![json!({"event": "tui_command_stop", "ok": true, "status": "completed"})];

        let report = project(&events, None, Some(&workspace), None, None);

        assert!(!report.changed_files_recorded);
        assert!(report.changed_files.is_empty());
    }

    #[test]
    fn changed_paths_collected_from_events_still_pass_redaction() {
        let secret = "SYNTHETIC_CHANGED_PATH_SECRET_42";
        let root = tempfile::tempdir().unwrap();
        let path = root
            .path()
            .join(".commandagent/runs/changed-paths/events.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let event = json!({
            "event": "plan_step_completed",
            "changed_paths": [format!("src/{secret}.rs")],
        });
        std::fs::write(&path, format!("{event}\n")).unwrap();
        let workspace = root.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register(secret);
        crate::sensitive_data::install_scope(catalog, Some(root.path()), Some(&path));

        let report = project(&[event], Some(&path), Some(&workspace), None, None);

        assert!(report.changed_files_recorded);
        assert_eq!(report.changed_files.len(), 1);
        assert!(
            !report.changed_files[0].contains(secret),
            "{:?}",
            report.changed_files
        );
        assert!(
            report.changed_files[0].contains("<redacted>"),
            "{:?}",
            report.changed_files
        );
        crate::sensitive_data::set_current(None);
    }

    #[test]
    fn truncated_event_changed_paths_are_a_lower_bound() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let paths = (1..=16)
            .map(|index| format!("src/file-{index}.rs"))
            .collect::<Vec<_>>();
        let events = vec![json!({
            "event": "plan_step_completed",
            "changed_paths": paths,
            "changed_path_count": 20,
            "changed_paths_truncated": true,
        })];

        let report = project(&events, None, Some(&workspace), None, None);

        assert!(report.changed_files_recorded);
        assert!(report.changed_files_truncated);
        assert_eq!(report.changed_files.len(), 16);
    }

    #[test]
    fn gui_run_record_standard_events_path_always_derives_a_workspace() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        for state_dir in [".commandagent", ".anvil"] {
            let events_path = workspace
                .join(state_dir)
                .join("runs")
                .join("session-id")
                .join("events.jsonl");
            assert_eq!(
                workspace_from_standard_events_path(&events_path),
                Some(workspace.clone()),
                "{state_dir}"
            );
            let events = vec![json!({
                "event": "tui_command_stop", "ok": true, "status": "completed"
            })];
            let report = project(&events, Some(&events_path), None, None, None);
            assert!(!report.changed_files_recorded, "{state_dir}");
            assert!(report.changed_files.is_empty(), "{state_dir}");
        }
    }

    #[test]
    fn projection_keeps_unproven_verification_not_recorded() {
        let events = vec![
            json!({
                "event": "planner_fallback_plan",
                "verify": ["cargo test --test focused"]
            }),
            json!({
                "event": "step_short_circuited",
                "verify_commands": ["test -f output.txt"],
                "verification_summary": {"status": "pass"}
            }),
            json!({
                "event": "declarative_command_check_result",
                "argv": ["python", "-m", "pytest", "tests/smoke test.py"],
                "observed_exit_code": 1,
                "status": "failed"
            }),
            json!({
                "event": "tui_command_stop",
                "ok": false,
                "status": "failed",
                "assurance_level": "failed",
                "release_gate_status": "failed",
                "stop_reason": "verification failed",
                "next_action": "fix_command_failure"
            }),
        ];

        let report = project(&events, None, None, None, None);
        assert_eq!(report.status, Some(TerminalStatus::Failed));
        assert_eq!(report.exit_code, Some(1));
        assert_eq!(report.gate.as_deref(), Some("failed"));
        assert_eq!(report.stop_reason.as_deref(), Some("verification failed"));
        assert_eq!(report.verifications.len(), 3);
        assert_eq!(
            report.verifications[0],
            VerificationObservation {
                command: "cargo test --test focused".to_string(),
                status: VerificationStatus::NotRecorded,
                exit_code: None,
            }
        );
        assert_eq!(report.verifications[2].status, VerificationStatus::Passed);
    }

    #[test]
    fn plan_verify_execution_observations_populate_verify_commands() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(
            "tests/corpus/apps/issue513-plan-verify-projection/fixtures/plan-verify-events.jsonl",
        );
        let events = read_events(Some(&path));

        let report = project(&events, Some(&path), None, None, None);

        assert!(
            !report.verifications.is_empty(),
            "a run that executed plan verify must not project empty verify_commands"
        );
        let by_command = report
            .verifications
            .iter()
            .map(|observation| (observation.command.as_str(), observation.status))
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(
            by_command.get("cargo test --test smoke"),
            Some(&VerificationStatus::Passed)
        );
        assert_eq!(
            by_command.get("python3 -m pytest tests"),
            Some(&VerificationStatus::Passed)
        );
        assert_eq!(
            by_command.get("npm run build"),
            Some(&VerificationStatus::Failed)
        );
        assert_eq!(
            by_command.get("test -f artifacts/report.json"),
            Some(&VerificationStatus::NotRecorded),
            "a declared-only command must not be upgraded to success"
        );
        assert_eq!(report.status, Some(TerminalStatus::Failed));
    }

    #[test]
    fn explicit_terminal_override_supports_interrupt_consumer() {
        let report = project(
            &[],
            None,
            None,
            Some(TerminalStatus::Interrupted),
            Some(130),
        );
        assert_eq!(report.status, Some(TerminalStatus::Interrupted));
        assert_eq!(report.exit_code, Some(130));
    }

    #[test]
    fn process_failure_is_authoritative_over_an_earlier_tui_success() {
        let events = vec![
            json!({"event": "tui_command_stop", "ok": true, "status": "completed"}),
            json!({"event": "run_stop", "ok": false, "status": "complete"}),
        ];

        let report = project(&events, None, None, None, None);

        assert_eq!(report.status, Some(TerminalStatus::Failed));
        assert_eq!(report.exit_code, Some(1));
    }
    #[test]
    fn force_stopped_intermediate_none_is_not_projected_as_a_successful_next_action() {
        let force_stopped = vec![json!({
            "event": "ultra_final_acceptance",
            "next_action": "none",
        })];

        let report = project(&force_stopped, None, None, None, None);

        assert_eq!(report.next_action, None);
    }

    #[test]
    fn intermediate_none_drops_the_whole_fallback_without_reaching_the_older_event() {
        let events = vec![
            json!({
                "event": "plan_final_contract",
                "next_action": "repair_release_gate_failure",
            }),
            json!({
                "event": "ultra_final_acceptance",
                "next_action": "none",
            }),
        ];

        let report = project(&events, None, None, None, None);

        assert_eq!(report.next_action, None);
    }

    #[test]
    fn final_event_none_and_other_intermediate_fallbacks_are_kept() {
        let final_none = vec![
            json!({
                "event": "ultra_final_acceptance",
                "next_action": "none",
            }),
            json!({"event": "run_stop", "next_action": "none"}),
        ];
        assert_eq!(
            project(&final_none, None, None, None, None)
                .next_action
                .as_deref(),
            Some("none")
        );

        let other_fallback = vec![json!({
            "event": "ultra_final_acceptance",
            "next_action": "repair_final_acceptance_failure",
        })];
        assert_eq!(
            project(&other_fallback, None, None, None, None)
                .next_action
                .as_deref(),
            Some("repair_final_acceptance_failure")
        );
    }

    #[test]
    fn declared_verification_events_feed_verification_observations() {
        let events = vec![
            json!({
                "event": "declared_verify_configured",
                "commands": ["cargo test", "pytest -q"],
            }),
            json!({
                "event": "declared_verify_result",
                "verify_command_results": [
                    {
                        "command": "cargo test",
                        "exit_code": 0,
                        "status": "passed",
                        "source": "declared",
                    },
                    {
                        "command": "pytest -q",
                        "exit_code": null,
                        "status": "timed_out",
                        "source": "declared",
                    },
                ],
            }),
        ];

        let report = project(&events, None, None, None, None);

        assert_eq!(
            report.verifications,
            vec![
                VerificationObservation {
                    command: "cargo test".to_string(),
                    status: VerificationStatus::Passed,
                    exit_code: Some(0),
                },
                VerificationObservation {
                    command: "pytest -q".to_string(),
                    status: VerificationStatus::TimedOut,
                    exit_code: None,
                },
            ]
        );
    }
}
