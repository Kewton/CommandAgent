//! Declared verification values on the completion snapshot and projection
//! (Issue #1515). Runs without a declaration return after the existing intent
//! projection, leaving today's values byte-identical.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

use crate::config::Config;
use crate::eval_events::terminal_report;
use crate::eval_events::{
    CompletionProjection, CompletionSnapshot, DeclaredVerifyResult,
    declared_verify_results_from_value,
};
use crate::minimal_loop::loop_run::workspace_progress;

pub(super) const DECLARED_VERIFY_COMMAND_PASSED_REASON: &str = "declared_verify_command_passed";

struct RecordedDeclaration {
    commands: Vec<String>,
    results: Vec<DeclaredVerifyResult>,
    commands_passed: bool,
    report_ok: bool,
    tree_mark: Option<String>,
    tree_stable: bool,
    veto: String,
    verified_mark: String,
}

struct BaselineInfo {
    commands_passed: bool,
    baseline_unknown: bool,
    tree_mark: Option<String>,
    non_test_diff_hash: Option<String>,
}

pub(super) fn apply_snapshot(config: &Config, snapshot: &mut CompletionSnapshot) {
    super::intent::apply_snapshot(config, snapshot);
    let declared = &config.field_sources.declared_verify;
    if !declared.is_active() {
        return;
    }
    let state = load_recorded_declaration(config);
    snapshot.profile_inference_suppressed = declared
        .suppressed_inference
        .map(|inference| inference.profile.to_string())
        .unwrap_or_default();
    snapshot.declared_verify_commands = state.commands.clone();
    snapshot.declared_verify_results = state.results.clone();
    snapshot.declared_verify_verified_mark = state.verified_mark.clone();
    snapshot.declared_verify_note = evaluate(
        config,
        &state,
        &snapshot.assurance_level,
        &snapshot.final_acceptance_status,
        &snapshot.release_gate_status,
        true,
    )
    .1;
}

pub(super) fn apply_terminal_projection(config: &Config, projection: &mut CompletionProjection) {
    super::intent::apply_terminal_projection(config, projection);
    let declared = &config.field_sources.declared_verify;
    if !declared.is_active() {
        return;
    }
    let state = load_recorded_declaration(config);
    projection.profile_inference_suppressed = declared
        .suppressed_inference
        .map(|inference| inference.profile.to_string())
        .unwrap_or_default();
    projection.declared_verify_commands = state.commands.clone();
    projection.declared_verify_results = state.results.clone();
    projection.declared_verify_verified_mark = state.verified_mark.clone();
    let original_assurance = projection.assurance_level.clone();
    let original_final_acceptance = projection.final_acceptance.clone();
    let original_release_gate = projection.release_gate.clone();
    let run_ok = projection.command_completion == "completed";
    let (full, note) = evaluate(
        config,
        &state,
        &original_assurance,
        &original_final_acceptance,
        &original_release_gate,
        run_ok,
    );
    projection.declared_verify_note = note;
    if full {
        apply_declared_full(projection);
    }
}

fn apply_declared_full(projection: &mut CompletionProjection) {
    projection.assurance_level = "full".to_string();
    projection.assurance_reason = DECLARED_VERIFY_COMMAND_PASSED_REASON.to_string();
    projection.final_acceptance = "full_success".to_string();
    projection.status = crate::planner::adjudication::terminal_status(
        true,
        &projection.release_gate,
        &projection.final_acceptance,
    );
    projection.task_status = crate::planner::adjudication::task_status(
        true,
        &projection.release_gate,
        &projection.final_acceptance,
    );
    projection.next_action = crate::planner::adjudication::next_action(
        true,
        &projection.release_gate,
        &projection.final_acceptance,
    );
    projection.release_quality_completion =
        crate::planner::adjudication::release_quality_completion(
            &projection.release_gate,
            &projection.final_acceptance,
        );
}

struct TreeView {
    mark: String,
    non_test_entries: BTreeMap<String, String>,
}

fn evaluate(
    config: &Config,
    state: &RecordedDeclaration,
    original_assurance: &str,
    original_final_acceptance: &str,
    original_release_gate: &str,
    run_ok: bool,
) -> (bool, String) {
    let current =
        current_non_test_entries(&config.workspace_root).map(|(mark, non_test_entries)| TreeView {
            mark,
            non_test_entries,
        });
    let baseline = latest_baseline(config);
    evaluate_with(
        state,
        &config.field_sources.declared_verify.commands,
        original_assurance,
        original_final_acceptance,
        original_release_gate,
        run_ok,
        current.as_ref(),
        baseline.as_ref(),
    )
}

fn all_configured_results_passed(results: &[DeclaredVerifyResult], configured: &[String]) -> bool {
    !configured.is_empty()
        && configured.iter().all(|command| {
            results
                .iter()
                .any(|result| result.command.trim() == command.trim() && result.status == "passed")
        })
}

#[allow(
    clippy::too_many_arguments,
    reason = "one evaluation carries the declaration, baseline and projection inputs"
)]
fn evaluate_with(
    state: &RecordedDeclaration,
    configured_commands: &[String],
    original_assurance: &str,
    original_final_acceptance: &str,
    original_release_gate: &str,
    run_ok: bool,
    current: Option<&TreeView>,
    baseline: Option<&BaselineInfo>,
) -> (bool, String) {
    if !run_ok {
        return (false, "declared_verify_run_failed".to_string());
    }
    if !state.commands_passed || !all_configured_results_passed(&state.results, configured_commands)
    {
        let cannot_check = state.results.iter().any(|result| {
            result.status == "not_recorded" && result.note.starts_with("cannot be checked")
        });
        return (
            false,
            if cannot_check {
                "declared_verify_cannot_be_checked"
            } else {
                "declared_verify_commands_failed"
            }
            .to_string(),
        );
    }
    if !state.report_ok {
        return (false, "declared_verify_report_failed".to_string());
    }
    if !matches!(original_final_acceptance, "not_checked" | "full_success") {
        return (
            false,
            "declared_verify_final_acceptance_not_full".to_string(),
        );
    }
    if matches!(original_release_gate, "failed" | "partial") {
        return (false, "declared_verify_release_gate_blocked".to_string());
    }
    if original_assurance == "static" {
        return (false, "declared_verify_static_assurance".to_string());
    }
    if state.veto != "trusted" {
        return (false, "declared_verify_not_trusted".to_string());
    }
    if state.verified_mark.is_empty() {
        return (false, "declared_verify_mark_missing".to_string());
    }
    if !state.tree_stable {
        return (false, "declared_verify_tree_mark_changed".to_string());
    }
    let Some(baseline) = baseline else {
        return (false, "declared_verify_baseline_missing".to_string());
    };
    if baseline.baseline_unknown {
        return (false, "declared_verify_baseline_unknown".to_string());
    }
    let Some(_baseline_tree_mark) = baseline.tree_mark.as_ref() else {
        return (
            false,
            "declared_verify_baseline_tree_unreadable".to_string(),
        );
    };
    let Some(baseline_hash) = baseline.non_test_diff_hash.as_ref() else {
        return (
            false,
            "declared_verify_baseline_tree_unreadable".to_string(),
        );
    };
    let Some(current) = current else {
        return (false, "declared_verify_tree_mark_unavailable".to_string());
    };
    if state.tree_mark.as_deref() != Some(current.mark.as_str()) {
        return (false, "declared_verify_stale_tree_mark".to_string());
    }
    let current_hash =
        crate::minimal_loop::declared_verify::non_test_diff_hash(&current.non_test_entries);
    if current_hash == *baseline_hash {
        let note = if baseline.commands_passed {
            "declared_verify_baseline_passed_without_changes"
        } else {
            "declared_verify_no_non_test_changes"
        };
        return (false, note.to_string());
    }
    (true, String::new())
}

fn load_recorded_declaration(config: &Config) -> RecordedDeclaration {
    let events = terminal_report::read_events(config.eval_events_path.as_deref());
    let boundary = latest_boundary(&events, true);
    let event = events[boundary..]
        .iter()
        .rev()
        .find(|event| event.get("event").and_then(Value::as_str) == Some("declared_verify_result"));
    let declared_commands = config.field_sources.declared_verify.commands.clone();
    let Some(event) = event else {
        return not_recorded(&declared_commands);
    };
    let commands = event_string_array(event, "commands");
    let commands = if commands.is_empty() {
        declared_commands
    } else {
        commands
    };
    let mut results = event
        .get("verify_command_results")
        .map(declared_verify_results_from_value)
        .unwrap_or_default();
    if results.is_empty() {
        results = commands
            .iter()
            .map(|command| DeclaredVerifyResult {
                command: command.clone(),
                exit_code: None,
                status: "not_run".to_string(),
                source: "declared".to_string(),
                note: String::new(),
            })
            .collect();
    }
    RecordedDeclaration {
        commands,
        results,
        commands_passed: event
            .get("commands_passed")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        report_ok: event
            .get("report_ok")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        tree_mark: event
            .get("tree_mark")
            .and_then(Value::as_str)
            .filter(|mark| !mark.is_empty())
            .map(ToOwned::to_owned),
        tree_stable: event
            .get("tree_stable")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        veto: event
            .get("veto")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        verified_mark: event
            .get("verified_mark")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    }
}

fn not_recorded(commands: &[String]) -> RecordedDeclaration {
    RecordedDeclaration {
        commands: commands.to_vec(),
        results: commands
            .iter()
            .map(|command| DeclaredVerifyResult {
                command: command.clone(),
                exit_code: None,
                status: "not_run".to_string(),
                source: "declared".to_string(),
                note: String::new(),
            })
            .collect(),
        commands_passed: false,
        report_ok: false,
        tree_mark: None,
        tree_stable: false,
        veto: String::new(),
        verified_mark: String::new(),
    }
}

fn latest_boundary(events: &[Value], include_tui_command: bool) -> usize {
    events
        .iter()
        .rposition(|event| match event.get("event").and_then(Value::as_str) {
            Some("run_start" | "resume_start") => true,
            Some("tui_command_start") => include_tui_command,
            _ => false,
        })
        .map(|index| index + 1)
        .unwrap_or(0)
}

fn latest_baseline(config: &Config) -> Option<BaselineInfo> {
    let events = terminal_report::read_events(config.eval_events_path.as_deref());
    let boundary = latest_boundary(&events, false);
    let event = events[boundary..].iter().rev().find(|event| {
        event.get("event").and_then(Value::as_str) == Some("declared_verify_baseline")
    })?;
    Some(BaselineInfo {
        commands_passed: event
            .get("commands_passed")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        baseline_unknown: event
            .get("baseline_unknown")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        tree_mark: event
            .get("tree_mark")
            .and_then(Value::as_str)
            .filter(|mark| !mark.is_empty())
            .map(ToOwned::to_owned),
        non_test_diff_hash: event
            .get("non_test_diff_hash")
            .and_then(Value::as_str)
            .filter(|hash| !hash.is_empty())
            .map(ToOwned::to_owned),
    })
}

fn current_non_test_entries(root: &Path) -> Option<(String, BTreeMap<String, String>)> {
    let (mark, entries) = workspace_progress::declared_tree_state(root)?;
    let entries = entries
        .into_iter()
        .filter(|(path, _)| !crate::minimal_loop::declared_verify::is_test_path(path))
        .collect();
    Some((mark, entries))
}

fn event_string_array(event: &Value, key: &str) -> Vec<String> {
    event
        .get(key)
        .and_then(Value::as_array)
        .map(|values| {
            values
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

    fn recorded() -> RecordedDeclaration {
        RecordedDeclaration {
            commands: vec!["cargo test".to_string()],
            results: vec![DeclaredVerifyResult {
                command: "cargo test".to_string(),
                exit_code: Some(0),
                status: "passed".to_string(),
                source: "declared".to_string(),
                note: String::new(),
            }],
            commands_passed: true,
            report_ok: true,
            tree_mark: Some("tree-1".to_string()),
            tree_stable: true,
            veto: "trusted".to_string(),
            verified_mark: "mark-1".to_string(),
        }
    }

    fn current_tree() -> TreeView {
        TreeView {
            mark: "tree-1".to_string(),
            non_test_entries: [("src/main.rs".to_string(), "M|1".to_string())].into(),
        }
    }

    fn baseline_for(entries: &BTreeMap<String, String>, commands_passed: bool) -> BaselineInfo {
        BaselineInfo {
            commands_passed,
            baseline_unknown: false,
            tree_mark: Some("baseline-mark".to_string()),
            non_test_diff_hash: Some(crate::minimal_loop::declared_verify::non_test_diff_hash(
                entries,
            )),
        }
    }

    fn configured() -> Vec<String> {
        vec!["cargo test".to_string()]
    }

    #[test]
    fn full_requires_every_r10_condition_and_readable_baseline() {
        let state = recorded();
        let tree = current_tree();
        let base = baseline_for(&BTreeMap::new(), false);
        let commands = configured();
        let full = |state: &RecordedDeclaration,
                    configured: &[String],
                    assurance: &str,
                    acceptance: &str,
                    gate: &str,
                    run_ok: bool,
                    tree: Option<&TreeView>,
                    base: Option<&BaselineInfo>| {
            evaluate_with(
                state, configured, assurance, acceptance, gate, run_ok, tree, base,
            )
        };
        assert_eq!(
            full(
                &state,
                &commands,
                "reduced",
                "not_checked",
                "not_applicable",
                true,
                Some(&tree),
                Some(&base)
            ),
            (true, String::new())
        );
        assert_eq!(
            full(
                &state,
                &commands,
                "reduced",
                "full_success",
                "pass",
                true,
                Some(&tree),
                Some(&base)
            ),
            (true, String::new())
        );
        assert_eq!(
            full(
                &state,
                &commands,
                "reduced",
                "not_checked",
                "not_applicable",
                false,
                Some(&tree),
                Some(&base)
            )
            .1,
            "declared_verify_run_failed"
        );
        let mut failed_commands = recorded();
        failed_commands.commands_passed = false;
        assert_eq!(
            full(
                &failed_commands,
                &commands,
                "reduced",
                "not_checked",
                "not_applicable",
                true,
                Some(&tree),
                Some(&base)
            )
            .1,
            "declared_verify_commands_failed"
        );
        let two_commands = vec!["cargo test".to_string(), "pytest -q".to_string()];
        assert_eq!(
            full(
                &state,
                &two_commands,
                "reduced",
                "not_checked",
                "not_applicable",
                true,
                Some(&tree),
                Some(&base)
            )
            .1,
            "declared_verify_commands_failed",
            "every configured command needs its own passed result"
        );
        let mut cannot_check = recorded();
        cannot_check.results[0].status = "not_recorded".to_string();
        cannot_check.results[0].note = "cannot be checked: no count".to_string();
        assert_eq!(
            full(
                &cannot_check,
                &commands,
                "reduced",
                "not_checked",
                "not_applicable",
                true,
                Some(&tree),
                Some(&base)
            )
            .1,
            "declared_verify_cannot_be_checked"
        );
        let mut failed_report = recorded();
        failed_report.report_ok = false;
        assert_eq!(
            full(
                &failed_report,
                &commands,
                "reduced",
                "not_checked",
                "not_applicable",
                true,
                Some(&tree),
                Some(&base)
            )
            .1,
            "declared_verify_report_failed"
        );
        for acceptance in ["incomplete", "partial"] {
            assert_eq!(
                full(
                    &state,
                    &commands,
                    "reduced",
                    acceptance,
                    "pass",
                    true,
                    Some(&tree),
                    Some(&base)
                )
                .1,
                "declared_verify_final_acceptance_not_full"
            );
        }
        for gate in ["failed", "partial"] {
            assert_eq!(
                full(
                    &state,
                    &commands,
                    "reduced",
                    "not_checked",
                    gate,
                    true,
                    Some(&tree),
                    Some(&base)
                )
                .1,
                "declared_verify_release_gate_blocked"
            );
        }
        assert_eq!(
            full(
                &state,
                &commands,
                "static",
                "not_checked",
                "not_applicable",
                true,
                Some(&tree),
                Some(&base)
            )
            .1,
            "declared_verify_static_assurance"
        );
        let mut untrusted = recorded();
        untrusted.veto = "cannot_decide".to_string();
        untrusted.verified_mark.clear();
        assert_eq!(
            full(
                &untrusted,
                &commands,
                "reduced",
                "not_checked",
                "not_applicable",
                true,
                Some(&tree),
                Some(&base)
            ),
            (false, "declared_verify_not_trusted".to_string())
        );
        let mut unmarked = recorded();
        unmarked.verified_mark.clear();
        assert_eq!(
            full(
                &unmarked,
                &commands,
                "reduced",
                "not_checked",
                "not_applicable",
                true,
                Some(&tree),
                Some(&base)
            ),
            (false, "declared_verify_mark_missing".to_string())
        );
        let mut unstable = recorded();
        unstable.tree_stable = false;
        assert_eq!(
            full(
                &unstable,
                &commands,
                "reduced",
                "not_checked",
                "not_applicable",
                true,
                Some(&tree),
                Some(&base)
            ),
            (false, "declared_verify_tree_mark_changed".to_string())
        );
        assert_eq!(
            full(
                &state,
                &commands,
                "reduced",
                "not_checked",
                "not_applicable",
                true,
                Some(&tree),
                None
            )
            .1,
            "declared_verify_baseline_missing",
            "no baseline event can never become full"
        );
        let mut unknown = baseline_for(&BTreeMap::new(), true);
        unknown.baseline_unknown = true;
        assert_eq!(
            full(
                &state,
                &commands,
                "reduced",
                "not_checked",
                "not_applicable",
                true,
                Some(&tree),
                Some(&unknown)
            )
            .1,
            "declared_verify_baseline_unknown"
        );
        let mut no_mark = baseline_for(&BTreeMap::new(), true);
        no_mark.tree_mark = None;
        assert_eq!(
            full(
                &state,
                &commands,
                "reduced",
                "not_checked",
                "not_applicable",
                true,
                Some(&tree),
                Some(&no_mark)
            )
            .1,
            "declared_verify_baseline_tree_unreadable"
        );
        let mut no_hash = baseline_for(&BTreeMap::new(), true);
        no_hash.non_test_diff_hash = None;
        assert_eq!(
            full(
                &state,
                &commands,
                "reduced",
                "not_checked",
                "not_applicable",
                true,
                Some(&tree),
                Some(&no_hash)
            )
            .1,
            "declared_verify_baseline_tree_unreadable"
        );
        assert_eq!(
            full(
                &state,
                &commands,
                "reduced",
                "not_checked",
                "not_applicable",
                true,
                None,
                Some(&base)
            ),
            (false, "declared_verify_tree_mark_unavailable".to_string())
        );
        let mut stale = current_tree();
        stale.mark = "tree-2".to_string();
        assert_eq!(
            full(
                &state,
                &commands,
                "reduced",
                "not_checked",
                "not_applicable",
                true,
                Some(&stale),
                Some(&base)
            ),
            (false, "declared_verify_stale_tree_mark".to_string())
        );
        let same_passed = baseline_for(&tree.non_test_entries, true);
        assert_eq!(
            full(
                &state,
                &commands,
                "reduced",
                "not_checked",
                "not_applicable",
                true,
                Some(&tree),
                Some(&same_passed)
            )
            .1,
            "declared_verify_baseline_passed_without_changes"
        );
        let same_not_passed = baseline_for(&tree.non_test_entries, false);
        assert_eq!(
            full(
                &state,
                &commands,
                "reduced",
                "not_checked",
                "not_applicable",
                true,
                Some(&tree),
                Some(&same_not_passed)
            )
            .1,
            "declared_verify_no_non_test_changes"
        );
    }

    #[test]
    fn full_projection_sets_the_declared_acceptance_and_reason() {
        let mut projection = crate::eval_events::project_completion(
            true,
            &crate::eval_events::CompletionSnapshot::empty(),
        );
        projection.assurance_level = "reduced".to_string();
        projection.assurance_reason = "generic".to_string();
        projection.final_acceptance = "not_checked".to_string();
        projection.release_gate = "not_applicable".to_string();
        projection.task_status = "completed (reduced assurance)".to_string();
        projection.next_action = "run_acceptance_or_review_changes".to_string();
        projection.release_quality_completion = "not_checked".to_string();

        apply_declared_full(&mut projection);

        assert_eq!(projection.assurance_level, "full");
        assert_eq!(
            projection.assurance_reason,
            "declared_verify_command_passed"
        );
        assert_eq!(projection.final_acceptance, "full_success");
        assert_eq!(projection.status, "complete");
        assert_eq!(projection.task_status, "complete");
        assert_eq!(projection.next_action, "none");
        assert_eq!(projection.release_quality_completion, "release_ready");
    }
}
