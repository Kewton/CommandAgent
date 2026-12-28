//! Wiring from the host-write refusal decision into phase handoffs.

use crate::config::Config;
use crate::planner::verify::VerificationReport;

pub(crate) fn prefix_verification_report_scope_refusal(
    config: &Config,
    report: &VerificationReport,
) -> VerificationReport {
    let prefix = |text: &str| {
        super::prefix_scope_refusal(
            &config.workspace_root,
            config.eval_events_path.as_deref(),
            text,
        )
    };
    let mut report = report.clone();
    report.dependency_missing = report
        .dependency_missing
        .iter()
        .map(|reason| prefix(reason))
        .collect();
    report.profile_failures = report
        .profile_failures
        .iter()
        .map(|reason| prefix(reason))
        .collect();
    for failure in &mut report.command_failures {
        failure.reason = prefix(&failure.reason);
    }
    for failure in &mut report.verifier_command_false_negatives {
        failure.reason = prefix(&failure.reason);
    }
    report
}

pub(crate) fn prefix_scope_refusal_handoff(
    config: &Config,
    raw_reason: &str,
    failure_evidence: &[String],
) -> (String, Vec<String>) {
    let prefixed_reason = if raw_reason.trim().is_empty() {
        raw_reason.to_string()
    } else {
        super::prefix_scope_refusal(
            &config.workspace_root,
            config.eval_events_path.as_deref(),
            raw_reason,
        )
    };
    let prefixed_evidence = if failure_evidence.is_empty() {
        vec![prefixed_reason.clone()]
    } else {
        failure_evidence
            .iter()
            .map(|line| {
                if prefixed_reason != raw_reason && line.contains(raw_reason) {
                    line.replacen(raw_reason, &prefixed_reason, 1)
                } else {
                    line.clone()
                }
            })
            .collect()
    };
    (prefixed_reason, prefixed_evidence)
}
