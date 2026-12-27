use super::build_observation::BuildObservation;
use super::*;
use crate::minimal_loop::interaction_probe::screen_only;
use crate::planner::required_checks::{
    ContractRequirement, RequiredCheckObservation, RequiredChecks, is_interaction_requirement,
    resolve_required_checks_with_contract, resolve_required_intent, testimony_performed, unmet,
};

pub(super) fn browser_probe_required(
    runtime: &dyn ProfileRuntime,
    checks: &RequiredChecks,
    signal_text: &str,
    required_capabilities: &[String],
) -> bool {
    if !runtime.browser_release_gate_profile() {
        return false;
    }
    if checks.browser_route() || checks.interaction_state() {
        return true;
    }
    legacy_browser_probe_required(signal_text, required_capabilities)
}

fn legacy_browser_probe_required(goal: &str, required_capabilities: &[String]) -> bool {
    required_capabilities.iter().any(|capability| {
        matches!(
            capability.as_str(),
            "stateful_interaction"
                | "player_control"
                | "user_input_or_action"
                | "visible_state_change"
                | "persistence"
                | "adversary_or_challenge"
                | "progression_or_score"
                | "failure_or_collision_rule"
        )
    }) || signals::contains_browser_probe_token(goal)
}

pub(super) fn interaction_gate_required(
    checks: &RequiredChecks,
    required_capabilities: &[String],
    required_evidence: &[String],
) -> bool {
    if checks.interaction_state() {
        return true;
    }
    if checks.browser_route() {
        return false;
    }
    required_capabilities
        .iter()
        .chain(required_evidence.iter())
        .any(|requirement| is_interaction_requirement(requirement))
}

pub(super) fn acceptance_gate_telemetry_with_checks(
    profile: &str,
    checks: &RequiredChecks,
    signal_text: &str,
    required_capabilities: &[String],
    required_evidence: &[String],
    release_gate: &ReleaseGateSummary,
) -> AcceptanceGateTelemetry {
    let runtime = resolve_profile_runtime(profile);
    let browser_applicable =
        browser_probe_required(runtime, checks, signal_text, required_capabilities);
    let interaction_applicable = browser_applicable
        && interaction_gate_required(checks, required_capabilities, required_evidence);
    AcceptanceGateTelemetry {
        browser_readiness_applicable: browser_applicable,
        browser_readiness_execution_status: gate_execution_status(
            &release_gate.browser_readiness_status,
        ),
        interaction_evidence_applicable: interaction_applicable,
        interaction_evidence_execution_status: gate_execution_status(
            &release_gate.interaction_evidence_status,
        ),
    }
}

pub(super) fn run_ultra_final_browser_checks_before_arbitration(
    config: &Config,
    plan: &UltraPlan,
    effective_profile: &str,
    checks: &RequiredChecks,
    required_capabilities: &[String],
    required_evidence: &[String],
    final_build: BuildObservation,
) -> (Option<BrowserReadinessObservation>, FinalProbeValue) {
    let phase_text = ultra_plan_phase_signal_text(plan);
    let signal_text = ultra_plan_signal_text(plan);
    let runtime = resolve_profile_runtime(effective_profile);
    if !browser_probe_required(runtime, checks, &signal_text, required_capabilities) {
        return (
            None,
            FinalProbeValue::unavailable("browser_check_not_required"),
        );
    }
    let requested_port = effective_requested_port(runtime, &plan.goal, Some(&phase_text));
    let interaction_options =
        browser_interaction_probe_options(required_capabilities, required_evidence);
    let screen_only = checks.browser_route() && !checks.interaction_state();
    // Test-only switch: unit tests that do not enable the browser-probe marker
    // fall back to the dev-route probe when available, otherwise report the
    // probe as unavailable. Production always takes the runtime branch below.
    if !ultra_browser_probe_runtime_enabled(config) {
        if !dev_server_probe_runtime_enabled(config) {
            return (
                None,
                FinalProbeValue::unavailable(
                    "browser_unavailable:dev_server_probe_disabled_in_tests",
                ),
            );
        }
        let requested_port = effective_requested_port(runtime, &plan.goal, Some(&phase_text));
        let path = nextjs_dev_route_evidence_path(config);
        let (readiness_value, outcome) = screen_only::with_active(screen_only, || {
            run_nextjs_dev_route_probe_value_with_interaction_options(
                config,
                &path,
                interaction_options,
                requested_port.as_ref().map(|requested| requested.port),
            )
        });
        write_final_acceptance_readiness_record(config, &path, &readiness_value);
        let probe_value = FinalProbeValue::from_probe_outcome(
            config,
            ProbeEvidenceRecord::new(readiness_value, path.display().to_string()),
            outcome,
            screen_only,
        );
        return (None, probe_value);
    }
    crate::minimal_loop::probe_preflight::emit_interaction_probe_preflight(
        config.eval_events_path.as_deref(),
        &config.workspace_root,
        "ultra_final_acceptance",
    );
    let (observation, outcome) = screen_only::with_active(screen_only, || {
        let require_build = !matches!(final_build, BuildObservation::Passed);
        crate::minimal_loop::browser_probe::probe_browser_readiness_value_with_offline_and_interaction_options_and_build(
            &config.workspace_root,
            effective_profile,
            requested_port.as_ref().map(|requested| requested.port),
            Duration::from_secs(30),
            config.offline,
            interaction_options,
            require_build,
        )
    });
    emit_browser_probe_event(
        config,
        &observation,
        requested_port
            .as_ref()
            .map(|requested| requested.telemetry.clone()),
    );
    let probe_value =
        FinalProbeValue::from_browser_observation(config, &observation, outcome, screen_only);
    probe_value.write_run_dir_records(config);
    (Some(observation), probe_value)
}

pub(crate) fn run_plan_final_browser_probe(
    config: &Config,
    runtime: &dyn ProfileRuntime,
    signal_text: &str,
    checks: &RequiredChecks,
    required_capabilities: &[String],
    acceptance: Option<&RuntimeAcceptanceReport>,
) -> FinalProbeValue {
    if !browser_probe_required(runtime, checks, signal_text, required_capabilities) {
        return FinalProbeValue::unavailable("browser_check_not_required");
    }
    let acceptance_required_evidence = acceptance
        .map(|report| report.evidence_tiers.keys().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    let interaction_options =
        browser_interaction_probe_options(required_capabilities, &acceptance_required_evidence);
    let requested_port = effective_requested_port(runtime, signal_text, None);
    let screen_only = checks.browser_route() && !checks.interaction_state();
    let path = nextjs_dev_route_evidence_path(config);
    let (readiness_value, outcome) = screen_only::with_active(screen_only, || {
        run_nextjs_dev_route_probe_value_with_interaction_options(
            config,
            &path,
            interaction_options,
            requested_port.as_ref().map(|requested| requested.port),
        )
    });
    write_final_acceptance_readiness_record(config, &path, &readiness_value);
    FinalProbeValue::from_probe_outcome(
        config,
        ProbeEvidenceRecord::new(readiness_value, path.display().to_string()),
        outcome,
        screen_only,
    )
}

pub(crate) fn contract_requirement_for_bound(
    bound: Option<&BoundCompletionContract>,
) -> ContractRequirement {
    bound
        .map(|bound| ContractRequirement::from_bound_contract(&bound.contract, bound.generated))
        .unwrap_or(ContractRequirement::None)
}

pub(crate) fn resolved_required_checks(
    config: &Config,
    runtime: &dyn ProfileRuntime,
    intent: &str,
    goal: &str,
    required_capabilities: &[String],
    required_evidence: &[String],
    contract: &ContractRequirement,
) -> (RequiredChecks, Option<String>, Vec<String>) {
    let resolved = resolve_required_intent(config, intent);
    let base = runtime.required_checks(&resolved.intent, goal);
    let (checks, contract_added_checks) = resolve_required_checks_with_contract(
        base,
        required_capabilities,
        required_evidence,
        contract,
    );
    (checks, resolved.reason, contract_added_checks)
}

pub(super) fn resolved_required_checks_for_plan(
    config: &Config,
    runtime: &dyn ProfileRuntime,
    plan: &UltraPlan,
    required_capabilities: &[String],
    required_evidence: &[String],
    contract: &ContractRequirement,
) -> (RequiredChecks, Option<String>, Vec<String>) {
    resolved_required_checks(
        config,
        runtime,
        &plan.intent,
        &plan.goal,
        required_capabilities,
        required_evidence,
        contract,
    )
}

pub(super) struct AcceptanceGateInputs<'a> {
    pub(super) signal_text: &'a str,
    pub(super) required_capabilities: &'a [String],
    pub(super) required_checks: &'a RequiredChecks,
    pub(super) recovery_reason: Option<&'a str>,
    pub(super) probe: &'a FinalProbeValue,
}

#[cfg(test)]
pub(super) fn final_acceptance_release_gate_with_checks(
    config: &Config,
    runtime: &dyn ProfileRuntime,
    acceptance: Option<&crate::minimal_loop::evidence::RuntimeAcceptanceReport>,
    check_browser_on_runtime_failure: bool,
    inputs: AcceptanceGateInputs<'_>,
) -> ReleaseGateSummary {
    final_acceptance_release_gate_with_checks_and_testimony(
        config,
        runtime,
        acceptance,
        check_browser_on_runtime_failure,
        inputs,
    )
    .0
}

pub(super) fn final_acceptance_release_gate_with_checks_and_testimony(
    config: &Config,
    runtime: &dyn ProfileRuntime,
    acceptance: Option<&crate::minimal_loop::evidence::RuntimeAcceptanceReport>,
    check_browser_on_runtime_failure: bool,
    inputs: AcceptanceGateInputs<'_>,
) -> (ReleaseGateSummary, Option<&'static str>) {
    let AcceptanceGateInputs {
        signal_text,
        required_capabilities,
        required_checks,
        recovery_reason,
        probe,
    } = inputs;
    let requires_browser =
        browser_probe_required(runtime, required_checks, signal_text, required_capabilities);
    let canvas_surface_expected = requires_canvas_surface(signal_text, required_capabilities);
    let Some(report) = acceptance else {
        return (
            ReleaseGateSummary {
                status: "not_applicable".to_string(),
                reasons: recovery_reason.map(str::to_string).into_iter().collect(),
                browser_readiness_status: "not_applicable".to_string(),
                browser_readiness_evidence_path: String::new(),
                interaction_evidence_status: "not_applicable".to_string(),
                interaction_evidence_path: String::new(),
            },
            None,
        );
    };
    let gate = if !report.passed {
        if requires_browser
            && check_browser_on_runtime_failure
            && runtime_acceptance_has_buildable_nextjs_boundary(report)
        {
            let mut gate = browser_release_gate_from_value(
                config,
                canvas_surface_expected,
                required_checks,
                probe,
            );
            let mut reasons = vec![report.primary_reason.clone()];
            reasons.extend(std::mem::take(&mut gate.reasons));
            gate.status = "failed".to_string();
            gate.reasons = dedup_strings(reasons);
            gate
        } else {
            ReleaseGateSummary {
                status: "failed".to_string(),
                reasons: vec![report.primary_reason.clone()],
                browser_readiness_status: "not_checked".to_string(),
                browser_readiness_evidence_path: String::new(),
                interaction_evidence_status: "not_checked".to_string(),
                interaction_evidence_path: String::new(),
            }
        }
    } else if !report.unverified_evidence.is_empty() {
        let mut gate = if requires_browser {
            browser_release_gate_from_value(config, canvas_surface_expected, required_checks, probe)
        } else {
            ReleaseGateSummary {
                status: "partial".to_string(),
                reasons: Vec::new(),
                browser_readiness_status: "not_applicable".to_string(),
                browser_readiness_evidence_path: String::new(),
                interaction_evidence_status: "not_applicable".to_string(),
                interaction_evidence_path: String::new(),
            }
        };
        let mut reasons = runtime_acceptance_unverified_release_reasons(
            report,
            probe.interaction_probe_performed(),
        );
        reasons.extend(std::mem::take(&mut gate.reasons));
        gate.status = "partial".to_string();
        gate.reasons = dedup_strings(reasons);
        gate
    } else if requires_browser {
        browser_release_gate_from_value(config, canvas_surface_expected, required_checks, probe)
    } else {
        ReleaseGateSummary {
            status: "pass".to_string(),
            reasons: Vec::new(),
            browser_readiness_status: "not_applicable".to_string(),
            browser_readiness_evidence_path: String::new(),
            interaction_evidence_status: "not_applicable".to_string(),
            interaction_evidence_path: String::new(),
        }
    };
    let (mut gate, testimony_status) = if report.passed {
        apply_final_testimony_check(config, runtime, gate, probe)
    } else {
        (gate, None)
    };
    if let Some(reason) = recovery_reason
        && (required_checks.browser_route() || required_checks.interaction_state())
    {
        gate.reasons = dedup_strings(
            gate.reasons
                .iter()
                .cloned()
                .chain(std::iter::once(reason.to_string()))
                .collect(),
        );
    }
    (gate, testimony_status)
}

fn apply_final_testimony_check(
    config: &Config,
    runtime: &dyn ProfileRuntime,
    mut gate: ReleaseGateSummary,
    probe: &FinalProbeValue,
) -> (ReleaseGateSummary, Option<&'static str>) {
    let (browser, interaction) = probe.testimony_values();
    let mut status = None;
    match runtime.run_final_testimony_check_from_values(
        &config.workspace_root,
        browser,
        interaction,
    ) {
        Ok(Some(report)) => {
            status = Some(report.status);
            if report.status == "failed" {
                gate.status = "failed".to_string();
                gate.reasons =
                    dedup_strings(gate.reasons.iter().cloned().chain(report.reasons).collect());
            } else if report.status == "partial" {
                if gate.status == "pass" {
                    gate.status = "partial".to_string();
                }
                gate.reasons =
                    dedup_strings(gate.reasons.iter().cloned().chain(report.reasons).collect());
            }
        }
        Ok(None) => {}
        Err(error) => {
            status = Some("failed");
            gate.status = "failed".to_string();
            gate.reasons = dedup_strings(
                gate.reasons
                    .iter()
                    .cloned()
                    .chain(std::iter::once(format!(
                        "testimony_binding_runtime_error:{error:#}"
                    )))
                    .collect(),
            );
        }
    }
    (gate, status)
}

fn gate_check_performed(applicable: bool, execution_status: &str) -> bool {
    applicable && matches!(execution_status, "performed" | "performed_failed")
}

pub(super) fn required_check_unmet(
    required: &RequiredChecks,
    gate_telemetry: &AcceptanceGateTelemetry,
    build_observation: BuildObservation,
    testimony_status: Option<&str>,
) -> Vec<String> {
    let build_performed = required.build() && build_observation.ran();
    let browser_performed = required.browser_route()
        && gate_check_performed(
            gate_telemetry.browser_readiness_applicable,
            &gate_telemetry.browser_readiness_execution_status,
        );
    let interaction_performed = required.interaction_state()
        && gate_check_performed(
            gate_telemetry.interaction_evidence_applicable,
            &gate_telemetry.interaction_evidence_execution_status,
        );
    let t1_performed = required.t1_testimony() && testimony_status.is_some_and(testimony_performed);
    let observations = [
        RequiredCheckObservation::new("build", required.build(), build_performed),
        RequiredCheckObservation::new("browser_route", required.browser_route(), browser_performed),
        RequiredCheckObservation::new(
            "interaction_state",
            required.interaction_state(),
            interaction_performed,
        ),
        RequiredCheckObservation::new("T1_testimony", required.t1_testimony(), t1_performed),
    ];
    unmet(required, &observations)
}

#[allow(
    clippy::too_many_arguments,
    reason = "mirrors assurance projection fields"
)]
pub(super) fn earned_assurance_for_completion_with_required(
    profile: &str,
    required_capabilities: &[String],
    contract_bound: bool,
    final_acceptance_status: &str,
    release_gate: &ReleaseGateSummary,
    gate_telemetry: &AcceptanceGateTelemetry,
    profile_behavior_probe: Option<&ProfileBehaviorProbeReport>,
    required_unmet: &[String],
) -> (String, String) {
    let profile_id = ProfileId::parse(profile);
    let runtime = ProfileRuntimeRegistry::resolve(&profile_id);
    let data_profile = profile_id == ProfileId::Data;
    if data_profile {
        let status = profile_behavior_probe.map(|report| report.status);
        if status != Some("pass") {
            let level = match status {
                Some("partial") => "partial",
                Some("failed") => "failed",
                _ => "static",
            };
            let reason = profile_behavior_probe
                .and_then(|report| report.reasons.first())
                .cloned()
                .unwrap_or_else(|| {
                    crate::planner::failure_vocabulary::AssuranceReasonId::data_assurance(level)
                        .to_string()
                });
            return (level.to_string(), reason);
        }
    }
    let (base_level, base_reason) = if data_profile {
        ("full", "")
    } else {
        runtime.assurance_for_completion(&profile_id, required_capabilities)
    };
    crate::planner::adjudication::earned_assurance_from_base(
        profile,
        base_level,
        base_reason,
        contract_bound,
        final_acceptance_status,
        &release_gate.status,
        &release_gate.reasons,
        required_unmet,
        &gate_observations(gate_telemetry, release_gate),
    )
}

pub(crate) struct AcceptanceRequiredChecks {
    required_checks: RequiredChecks,
    testimony_status: Option<&'static str>,
}

impl AcceptanceRequiredChecks {
    pub(crate) fn apply(
        &self,
        config: &Config,
        goal: &str,
        release_gate: &mut ReleaseGateSummary,
        build_observation: BuildObservation,
    ) -> Vec<String> {
        let telemetry = acceptance_gate_telemetry_with_checks(
            &config.profile,
            &self.required_checks,
            goal,
            &[],
            &[],
            release_gate,
        );
        let required_unmet = if self.required_checks.browser_route()
            || self.required_checks.interaction_state()
            || self.required_checks.build()
        {
            required_check_unmet(
                &self.required_checks,
                &telemetry,
                build_observation,
                self.testimony_status,
            )
        } else {
            Vec::new()
        };
        if !required_unmet.is_empty() {
            if release_gate.status == "pass" {
                release_gate.status = "partial".to_string();
            }
            release_gate.reasons = dedup_strings(
                required_unmet
                    .iter()
                    .cloned()
                    .chain(release_gate.reasons.iter().cloned())
                    .collect(),
            );
        }
        required_unmet
    }
}

pub(crate) fn cap_required(level: &mut String, reason: &mut String, required_unmet: &[String]) {
    if level == "full"
        && let Some(first) = required_unmet.first()
    {
        *level = "partial".to_string();
        *reason = first.clone();
    }
}

pub(crate) struct FinalAcceptanceGateInputs<'a> {
    pub(crate) goal: &'a str,
    pub(crate) required_capabilities: &'a [String],
    pub(crate) required_evidence: &'a [String],
    pub(crate) contract: &'a ContractRequirement,
    pub(crate) probe: &'a FinalProbeValue,
}

pub(crate) fn final_acceptance_gate_with_checks(
    config: &Config,
    runtime: &dyn ProfileRuntime,
    inputs: FinalAcceptanceGateInputs<'_>,
    acceptance: Option<&crate::minimal_loop::evidence::RuntimeAcceptanceReport>,
    check_browser_on_runtime_failure: bool,
) -> (ReleaseGateSummary, AcceptanceRequiredChecks) {
    let FinalAcceptanceGateInputs {
        goal,
        required_capabilities,
        required_evidence,
        contract,
        probe,
    } = inputs;
    let (checks, recovery_reason, _) = resolved_required_checks(
        config,
        runtime,
        config.resolved_intent(goal),
        goal,
        required_capabilities,
        required_evidence,
        contract,
    );
    let (gate, testimony_status) = final_acceptance_release_gate_with_checks_and_testimony(
        config,
        runtime,
        acceptance,
        check_browser_on_runtime_failure,
        AcceptanceGateInputs {
            signal_text: goal,
            required_capabilities,
            required_checks: &checks,
            recovery_reason: recovery_reason.as_deref(),
            probe,
        },
    );
    (
        gate,
        AcceptanceRequiredChecks {
            required_checks: checks,
            testimony_status,
        },
    )
}

#[cfg(test)]
pub(crate) fn final_acceptance_release_gate_with_runtime(
    config: &Config,
    runtime: &dyn ProfileRuntime,
    goal: &str,
    required_capabilities: &[String],
    acceptance: Option<&crate::minimal_loop::evidence::RuntimeAcceptanceReport>,
    check_browser_on_runtime_failure: bool,
) -> ReleaseGateSummary {
    let contract = ContractRequirement::from_config(config);
    let probe = FinalProbeValue::unavailable("test_gate_without_probe");
    final_acceptance_gate_with_checks(
        config,
        runtime,
        FinalAcceptanceGateInputs {
            goal,
            required_capabilities,
            required_evidence: &[],
            contract: &contract,
            probe: &probe,
        },
        acceptance,
        check_browser_on_runtime_failure,
    )
    .0
}
