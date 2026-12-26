use super::{
    Config, DependencyReconciliationTrigger, ProfileRuntime, ProfileSnapshot, StepPlan, UltraPhase,
    UltraPlan, UltraRunSetupAuthorityState, VerificationReport,
    confirm_phase_build_after_profile_repair, emit_profile_invariant_repair_event,
    reconcile_run_dependency_setup, verify_invariant_with_hooks,
};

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

pub(super) fn final_repair_step(
    plan: &UltraPlan,
    config: &Config,
    report: &VerificationReport,
) -> anyhow::Result<bool> {
    let runtime = crate::planner::profile::resolve_profile_runtime(&plan.profile);
    if !runtime.deterministic_repair_preserves_content() {
        return Ok(false);
    }
    runtime.deterministic_repair(&config.workspace_root, &plan.goal, report)
}
