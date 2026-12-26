use std::path::Path;

use serde_json::json;

use super::{
    Config, DependencyReconciliationTrigger, ProfileRuntime, ProfileSnapshot, StepPlan, UltraPhase,
    UltraPlan, UltraRunSetupAuthorityState, VerificationReport,
    confirm_phase_build_after_profile_repair, emit_profile_invariant_repair_event,
    reconcile_run_dependency_setup, verify_invariant_with_hooks,
};
use crate::eval_events;
use crate::planner::profile::resolve_profile_runtime;

#[allow(
    clippy::too_many_arguments,
    reason = "first-pass repair borrows config, plan, phase, snapshot and setup authority separately"
)]
pub(super) fn first_pass(
    config: &Config,
    runtime: &dyn ProfileRuntime,
    plan: &UltraPlan,
    phase: &UltraPhase,
    index: usize,
    profile_snapshot: &ProfileSnapshot,
    failed_report: VerificationReport,
    setup_authority_state: &mut UltraRunSetupAuthorityState,
) -> anyhow::Result<(VerificationReport, Option<String>)> {
    let mut retry = failed_report.clone();
    let deterministic_error =
        match runtime.deterministic_repair(&config.workspace_root, &plan.goal, &failed_report) {
            Ok(changed) => {
                if changed && !runtime.deterministic_repair_preserves_content() {
                    setup_authority_state.grant("manifest_repair");
                    reconcile_run_dependency_setup(
                        config,
                        &plan.profile,
                        DependencyReconciliationTrigger::ManifestRepair,
                        setup_authority_state,
                    )?;
                }
                retry = verify_invariant_with_hooks(config, runtime, plan, profile_snapshot);
                emit_profile_invariant_repair_event(
                    config,
                    plan,
                    phase,
                    index,
                    "deterministic",
                    changed,
                    retry.is_pass(),
                    &retry.primary_reason(),
                );
                None
            }
            Err(err) => {
                let message = err.to_string();
                emit_profile_invariant_repair_event(
                    config,
                    plan,
                    phase,
                    index,
                    "deterministic",
                    false,
                    false,
                    &message,
                );
                Some(message)
            }
        };
    Ok((retry, deterministic_error))
}

#[allow(
    clippy::too_many_arguments,
    reason = "post-model repair borrows config, plan, phase, snapshot and step plan separately"
)]
pub(super) fn after_model(
    config: &Config,
    runtime: &dyn ProfileRuntime,
    plan: &UltraPlan,
    phase: &UltraPhase,
    index: usize,
    profile_snapshot: &ProfileSnapshot,
    failed_report: &VerificationReport,
    step_plan: &StepPlan,
) -> anyhow::Result<Option<VerificationReport>> {
    if !runtime.deterministic_repair_preserves_content() {
        return Ok(None);
    }
    let changed =
        match runtime.deterministic_repair(&config.workspace_root, &plan.goal, failed_report) {
            Ok(changed) => changed,
            Err(err) => {
                emit_profile_invariant_repair_event(
                    config,
                    plan,
                    phase,
                    index,
                    "deterministic",
                    false,
                    false,
                    &err.to_string(),
                );
                return Ok(None);
            }
        };
    let report = verify_invariant_with_hooks(config, runtime, plan, profile_snapshot);
    emit_profile_invariant_repair_event(
        config,
        plan,
        phase,
        index,
        "deterministic",
        changed,
        report.is_pass(),
        &report.primary_reason(),
    );
    if report.is_pass() {
        return Ok(Some(confirm_phase_build_after_profile_repair(
            config, plan, phase, index, step_plan, report,
        )));
    }
    Ok(None)
}

pub(super) fn final_repair_step(plan: &UltraPlan, config: &Config, report: &VerificationReport) {
    let runtime = resolve_profile_runtime(&plan.profile);
    if !runtime.deterministic_repair_preserves_content() {
        return;
    }
    let result = runtime.deterministic_repair(&config.workspace_root, &plan.goal, report);
    handle_final_repair_result(config.eval_events_path.as_deref(), plan, result, || {
        verify_invariant_with_hooks(config, runtime, plan, &ProfileSnapshot::None)
    });
}

fn handle_final_repair_result(
    eval_events_path: Option<&Path>,
    plan: &UltraPlan,
    result: anyhow::Result<bool>,
    check_invariant: impl FnOnce() -> VerificationReport,
) {
    match result {
        Ok(true) => {
            let report = check_invariant();
            emit_final_profile_invariant_repair_event(
                eval_events_path,
                plan,
                true,
                report.is_pass(),
                &report.primary_reason(),
            );
        }
        Ok(false) => {}
        Err(err) => emit_final_profile_invariant_repair_event(
            eval_events_path,
            plan,
            false,
            false,
            &err.to_string(),
        ),
    }
}

fn emit_final_profile_invariant_repair_event(
    eval_events_path: Option<&Path>,
    plan: &UltraPlan,
    changed: bool,
    ok: bool,
    reason: &str,
) {
    let total_phases = plan.phases.len();
    let phase_id = plan
        .phases
        .last()
        .map(|phase| phase.id.as_str())
        .unwrap_or("final");
    eval_events::emit(
        eval_events_path,
        json!({
            "event": "profile_invariant_repair",
            "phase_id": phase_id,
            "phase_index": total_phases,
            "total_phases": total_phases,
            "final_phase": true,
            "method": "deterministic",
            "changed": changed,
            "ok": ok,
            "reason": eval_events::body_snippet(reason),
            "bounded_repair": false,
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> UltraPlan {
        UltraPlan {
            goal: "Create a small Python CLI".to_string(),
            profile: "python-cli".to_string(),
            style: "default".to_string(),
            intent: "create".to_string(),
            phases: vec![
                UltraPhase {
                    id: "scaffold".to_string(),
                    prompt: "Scaffold".to_string(),
                },
                UltraPhase {
                    id: "verify".to_string(),
                    prompt: "Verify".to_string(),
                },
            ],
        }
    }

    fn last_event(path: &Path) -> serde_json::Value {
        let text = std::fs::read_to_string(path).unwrap();
        serde_json::from_str(text.lines().last().unwrap()).unwrap()
    }

    #[test]
    fn final_repair_error_emits_event_without_returning_error() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        handle_final_repair_result(
            Some(&events),
            &plan(),
            Err(anyhow::anyhow!("chmod denied")),
            || panic!("invariant must not be checked after an error"),
        );
        let event = last_event(&events);
        assert_eq!(event["event"], "profile_invariant_repair");
        assert_eq!(event["phase_id"], "verify");
        assert_eq!(event["phase_index"], 2);
        assert_eq!(event["total_phases"], 2);
        assert_eq!(event["final_phase"], json!(true));
        assert_eq!(event["method"], "deterministic");
        assert_eq!(event["changed"], json!(false));
        assert_eq!(event["ok"], json!(false));
        assert_eq!(event["reason"], "chmod denied");
        assert_eq!(event["bounded_repair"], json!(false));
    }

    #[test]
    fn final_repair_change_uses_invariant_recheck_result() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        handle_final_repair_result(Some(&events), &plan(), Ok(true), || {
            VerificationReport::profile_failed("still not executable")
        });
        let event = last_event(&events);
        assert_eq!(event["changed"], json!(true));
        assert_eq!(event["ok"], json!(false));
        assert_eq!(event["reason"], "still not executable");
        assert_eq!(event["final_phase"], json!(true));
    }

    #[test]
    fn final_repair_noop_emits_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        handle_final_repair_result(Some(&events), &plan(), Ok(false), || {
            panic!("noop must not check invariant")
        });
        assert!(!events.exists());
    }
}
