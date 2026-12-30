use super::*;
use crate::minimal_loop::evidence::RuntimeAcceptanceReport;
use crate::planner::profile_behavior::BehaviorProbeContext;
use crate::planner::profile_contract_observations::registered_probe;

pub(in crate::planner::runner) fn run_profile_behavior_probe(
    config: &Config,
    profile: &str,
    goal: &str,
    required_capabilities: &[String],
    profile_report: &VerificationReport,
) -> ProfileBehaviorProbeReport {
    if !profile_report.is_pass() {
        return ProfileBehaviorProbeReport::pass();
    }
    let profile_id = ProfileId::parse(profile);
    let runtime = resolve_profile_runtime(profile);
    let requires_final_behavior_probe = runtime.plan_final_behavior_probe_required(&profile_id);
    let registered = registered_probe(config, &profile_id);
    if let Some(report) = registered.as_ref()
        && !requires_final_behavior_probe
    {
        emit_probe_event(config, profile, report);
        return report.clone();
    }
    if requires_final_behavior_probe && !config.workspace_root.join("cli/main.py").is_file() {
        eval_events::emit(
            config.eval_events_path.as_deref(),
            json!({
                "event": crate::planner::profiles::python_cli::runtime::FINAL_CHECK_STARTED_EVENT,
            }),
        );
    }
    let recovery = crate::planner::recovery_inspection::has_origin(config).unwrap_or(false)
        || config
            .completion_contract_path
            .as_ref()
            .is_some_and(|path| path.to_string_lossy().contains("recovery-runtime"));
    let context = BehaviorProbeContext {
        run_key: crate::planner::profiles::python_cli::runtime::run_key_for_config(config),
        freeze_binding: true,
        recovery,
        events_path: config.eval_events_path.clone(),
    };
    let runtime_report = match runtime.run_behavior_probe(
        &profile_id,
        &config.workspace_root,
        goal,
        required_capabilities,
        config.offline,
        &context,
    ) {
        Ok(report) => report,
        Err(err) => ProfileBehaviorProbeReport {
            status: "failed",
            reasons: vec![format!("profile_behavior_probe_error: {err}")],
            evidence_path: None,
        },
    };
    let report = if let Some(registered) = registered {
        let mut reasons = registered.reasons.clone();
        reasons.extend(runtime_report.reasons.clone());
        reasons.sort();
        reasons.dedup();
        let status = if registered.status == "failed" || runtime_report.status == "failed" {
            "failed"
        } else if registered.status == "pass" && runtime_report.status == "pass" {
            "pass"
        } else if registered.status == "partial" || runtime_report.status == "partial" {
            "partial"
        } else {
            "static"
        };
        ProfileBehaviorProbeReport {
            status,
            reasons,
            evidence_path: runtime_report.evidence_path.or(registered.evidence_path),
        }
    } else {
        runtime_report
    };
    emit_probe_event(config, profile, &report);
    report
}

pub(super) struct PlanFinalProbe {
    report: Option<ProfileBehaviorProbeReport>,
    cli_assurance: Option<(String, String)>,
}

impl PlanFinalProbe {
    pub(super) fn dispatch(
        config: &Config,
        runtime: &dyn ProfileRuntime,
        profile_id: &ProfileId,
        goal: &str,
        required_capabilities: &[String],
    ) -> Self {
        let resolved_intent = crate::planner::required_checks::resolve_required_intent(
            config,
            config.resolved_intent(goal),
        );
        let intent_is_create = resolved_intent.intent == "create";
        let intent_reason = resolved_intent.reason;
        let report = (intent_is_create && runtime.plan_final_behavior_probe_required(profile_id))
            .then(|| {
                let mut report = run_profile_behavior_probe(
                    config,
                    profile_id.as_str(),
                    goal,
                    required_capabilities,
                    &VerificationReport::pass(),
                );
                if let Some(reason) = &intent_reason
                    && !report.reasons.contains(reason)
                {
                    report.reasons.push(reason.clone());
                }
                report
            });
        let cli_assurance =
            matches!(profile_id, ProfileId::PythonCli | ProfileId::Cli).then(|| {
                // The verdict comes from the probe result returned by value in
                // this run; evidence files are records only, and a matching
                // run_key never makes a record that did not run here pass.
                match report.as_ref() {
                    Some(report) => {
                        let (assurance, reason) =
                            crate::completion_metadata::cli::assurance_from_probe_report(
                                report.status,
                                &report.reasons,
                            );
                        (assurance.as_str().to_string(), reason)
                    }
                    None => ("static".to_string(), "cli_probe_not_run".to_string()),
                }
            });
        Self {
            report,
            cli_assurance,
        }
    }

    pub(super) fn bind_release_gate(&self, release_gate: &mut ReleaseGateSummary) {
        let Some(report) = self.report.as_ref() else {
            return;
        };
        if report.status == "failed" {
            release_gate.status = "failed".to_string();
            release_gate.reasons = crate::planner::adjudication::profile_behavior_failure_reasons(
                &release_gate.reasons,
                &report.reasons,
                report.evidence_path.as_deref(),
            );
        } else if matches!(report.status, "partial" | "static") {
            release_gate.status = "partial".to_string();
            release_gate.reasons = dedup_strings(
                release_gate
                    .reasons
                    .iter()
                    .cloned()
                    .chain(std::iter::once(format!(
                        "profile_behavior_probe_{}",
                        report.status
                    )))
                    .collect(),
            );
        }
    }

    pub(super) fn runtime_acceptance_passed(&self, runtime_ok: bool) -> bool {
        runtime_ok
            && self
                .report
                .as_ref()
                .is_none_or(|report| report.status != "failed")
    }

    pub(super) fn runtime_acceptance_status(
        &self,
        runtime_ok: bool,
        runtime_acceptance: Option<&RuntimeAcceptanceReport>,
    ) -> &'static str {
        match self.report.as_ref().map(|report| report.status) {
            Some("failed") => "failed",
            Some("partial") => "partial",
            Some("static") => "static",
            _ => super::runtime_acceptance_status(runtime_ok, runtime_acceptance),
        }
    }

    pub(super) fn assurance(
        &self,
        root: &Path,
        base: (&'static str, &'static str),
        verdicts_passed: bool,
    ) -> (String, String) {
        if self.cli_assurance.is_some() && root.join("cli/main.py").is_file() {
            if self.report.is_none() {
                return ("static".to_string(), "cli_probe_not_run".to_string());
            }
            let (assurance, reason) = crate::completion_metadata::cli::completion_assurance(root);
            let assurance = assurance.as_str().to_string();
            if assurance == "full" && !verdicts_passed {
                return ("failed".to_string(), "cli_assurance_failed".to_string());
            }
            return (assurance, reason.to_string());
        }
        if let Some((assurance, reason)) = &self.cli_assurance {
            if assurance == "full" && !verdicts_passed {
                return ("failed".to_string(), "cli_assurance_failed".to_string());
            }
            return (assurance.clone(), reason.clone());
        }
        match self.report.as_ref() {
            Some(report) if report.status != "pass" => {
                let (assurance, reason) =
                    crate::completion_metadata::cli::completion_assurance(root);
                (assurance.as_str().to_string(), reason.to_string())
            }
            _ => (base.0.to_string(), base.1.to_string()),
        }
    }

    pub(super) fn event_status(&self) -> &'static str {
        self.report
            .as_ref()
            .map(|report| report.status)
            .unwrap_or("not_applicable")
    }

    pub(super) fn reasons(&self) -> &[String] {
        self.report
            .as_ref()
            .map(|report| report.reasons.as_slice())
            .unwrap_or_default()
    }

    pub(super) fn evidence_path(&self) -> &str {
        self.report
            .as_ref()
            .and_then(|report| report.evidence_path.as_deref())
            .unwrap_or_default()
    }
}

#[cfg(test)]
#[path = "plan_final_probe/tests.rs"]
mod tests;
