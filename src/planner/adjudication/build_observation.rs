use std::path::Path;

use serde_json::Value;

use crate::config::Config;
use crate::minimal_loop::build_verifier::{
    self, BuildVerifierLifecycleObservation, BuildVerifierStatus,
};
use crate::minimal_loop::dependency_setup::NodeDependencySetupAuthority;
use crate::planner::profile::{is_production_build_command, resolve_profile_runtime};
use crate::planner::required_checks::RequiredChecks;
use crate::verification::build_report::{BuildReportMode, BuildStatusInput, push_build_status};
use crate::verification::report::VerificationReport;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BuildObservation {
    NotRun,
    Passed,
    Failed,
}

impl BuildObservation {
    pub(crate) fn ran(self) -> bool {
        !matches!(self, Self::NotRun)
    }
}

pub(crate) fn observe_final_build(
    config: &Config,
    profile: &str,
    goal: &str,
    required_checks: &RequiredChecks,
    external_report: &mut Option<VerificationReport>,
    contract_lifecycles: &[BuildVerifierLifecycleObservation],
) -> BuildObservation {
    let mut builds = contract_lifecycles
        .iter()
        .filter(|lifecycle| is_build_command(profile, &lifecycle.requirement.command))
        .map(|lifecycle| (lifecycle, false))
        .collect::<Vec<_>>();
    let extra_build = if required_checks.build() && builds.is_empty() {
        run_final_build(config, profile, goal)
    } else {
        None
    };
    if let Some(lifecycle) = extra_build.as_ref() {
        builds.push((lifecycle, true));
    }
    resolve_build_observation(&builds, external_report)
}

fn resolve_build_observation(
    builds: &[(&BuildVerifierLifecycleObservation, bool)],
    external_report: &mut Option<VerificationReport>,
) -> BuildObservation {
    if builds.is_empty() {
        return BuildObservation::NotRun;
    }
    let failed = builds
        .iter()
        .filter(|(lifecycle, _)| lifecycle.final_status == BuildVerifierStatus::Failed)
        .map(|(lifecycle, extra)| (*lifecycle, *extra))
        .collect::<Vec<_>>();
    if !failed.is_empty() {
        record_failed_builds(external_report, &failed);
        return BuildObservation::Failed;
    }
    if builds
        .iter()
        .all(|(lifecycle, _)| lifecycle.final_status == BuildVerifierStatus::Passed)
    {
        BuildObservation::Passed
    } else {
        BuildObservation::NotRun
    }
}

fn run_final_build(
    config: &Config,
    profile: &str,
    goal: &str,
) -> Option<BuildVerifierLifecycleObservation> {
    let command = resolve_profile_runtime(profile)
        .quality_expectations(&config.workspace_root, goal)
        .preferred_verify
        .into_iter()
        .find(|command| is_production_build_command(Some(profile), command))?;
    let requirement = build_verifier::requirement_from_deferred(
        &command,
        Some(profile),
        "final verification build",
        "final_verification",
        "required",
    )?;
    Some(build_verifier::observe_requirement_lifecycle_with_offline(
        &config.workspace_root,
        &requirement,
        NodeDependencySetupAuthority::None,
        config.offline,
    ))
}

fn record_failed_builds(
    external_report: &mut Option<VerificationReport>,
    failed: &[(&BuildVerifierLifecycleObservation, bool)],
) {
    let needs_push = failed
        .iter()
        .filter(|(lifecycle, extra)| *extra || !lifecycle.requirement.required_for_completion)
        .collect::<Vec<_>>();
    if needs_push.is_empty() {
        return;
    }
    let report = external_report.get_or_insert_with(VerificationReport::pass);
    for (lifecycle, _) in needs_push {
        let command = &lifecycle.requirement.command;
        if report
            .command_failures
            .iter()
            .any(|failure| failure.command == *command)
        {
            continue;
        }
        let observation = lifecycle.final_observation();
        push_build_status(
            report,
            BuildStatusInput {
                mode: BuildReportMode::Required,
                status: lifecycle.final_status,
                command,
                reason: &lifecycle.final_reason,
                compile_errors: &observation.compile_errors,
            },
        );
    }
}

fn is_build_command(profile: &str, command: &str) -> bool {
    is_production_build_command(Some(profile), command)
}

pub(crate) fn release_evidence_compile_output_path_fields(
    value: &Value,
    evidence_path: &Path,
) -> Vec<build_verifier::FullCommandOutput> {
    let mut out: Vec<build_verifier::FullCommandOutput> = Vec::new();
    let base_dir = evidence_path.parent().unwrap_or_else(|| Path::new("."));
    for scope in crate::planner::runner::raw_value_scopes(value) {
        for key in [
            "build_output_path",
            "full_output_path",
            "output_path",
            "stdout_path",
            "stderr_path",
        ] {
            if let Some(raw_path) = scope.get(key).and_then(Value::as_str) {
                let path = Path::new(raw_path);
                let path = if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    base_dir.join(path)
                };
                if let Ok(output) = build_verifier::FullCommandOutput::read_from_path(path)
                    && !output.as_str().trim().is_empty()
                    && !out
                        .iter()
                        .any(|existing| existing.as_str() == output.as_str())
                {
                    out.push(output);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::minimal_loop::build_verifier::{BuildVerifierObservation, BuildVerifierRequirement};

    fn lifecycle(
        status: BuildVerifierStatus,
        reason: &str,
        required: bool,
    ) -> BuildVerifierLifecycleObservation {
        let requirement = BuildVerifierRequirement {
            command: "npm run build".to_string(),
            profile: Some("nextjs".to_string()),
            reason: "test".to_string(),
            authority: "test".to_string(),
            status: if required { "required" } else { "optional" }.to_string(),
            requires_dependency_setup: false,
            required_for_completion: required,
        };
        let observation = BuildVerifierObservation {
            command: requirement.command.clone(),
            profile: requirement.profile.clone(),
            authority: requirement.authority.clone(),
            required_for_completion: required,
            requires_dependency_setup: false,
            dependency_ready: true,
            attempted: true,
            duration_ms: Some(1),
            status,
            primary_reason: reason.to_string(),
            output_snippet: String::new(),
            output_path: String::new(),
            compile_errors: Vec::new(),
            foreign_toolchain: None,
        };
        BuildVerifierLifecycleObservation {
            requirement,
            before_setup: observation.clone(),
            setup: None,
            after_setup: None,
            final_status: status,
            final_reason: reason.to_string(),
        }
    }

    #[test]
    fn failed_build_including_timeout_or_cancel_blocks_full_and_pushes_report() {
        for reason in [
            "command timed out after 120000 ms",
            "command cancelled",
            "interrupted by user",
            "build failed: broken source",
        ] {
            let failed = lifecycle(BuildVerifierStatus::Failed, reason, true);
            let mut report = None;
            assert_eq!(
                resolve_build_observation(&[(&failed, true)], &mut report),
                BuildObservation::Failed,
                "{reason}"
            );
            let report = report.expect("failed build must push into external_report");
            assert!(!report.is_pass(), "{reason}: {report:?}");
        }
    }

    #[test]
    fn blocked_dependency_missing_and_policy_rejected_are_not_run_without_report_failure() {
        for status in [
            BuildVerifierStatus::DependencyMissing,
            BuildVerifierStatus::Blocked,
            BuildVerifierStatus::PolicyRejected,
        ] {
            let lifecycle = lifecycle(status, "not run", true);
            let mut report = Some(VerificationReport::pass());
            assert_eq!(
                resolve_build_observation(&[(&lifecycle, false)], &mut report),
                BuildObservation::NotRun,
                "{status:?}"
            );
            assert!(report.unwrap().is_pass(), "{status:?}");
        }
    }

    #[test]
    fn several_build_records_fail_on_any_failure_and_pass_only_when_all_pass() {
        let passed = lifecycle(BuildVerifierStatus::Passed, "ok", true);
        let blocked = lifecycle(BuildVerifierStatus::Blocked, "blocked", true);
        let optional_failed = lifecycle(BuildVerifierStatus::Failed, "optional failed", false);
        let mut report = None;
        assert_eq!(
            resolve_build_observation(&[(&passed, false), (&optional_failed, false)], &mut report),
            BuildObservation::Failed
        );
        assert!(!report.unwrap().is_pass());
        let mut report = None;
        assert_eq!(
            resolve_build_observation(&[(&passed, false), (&blocked, false)], &mut report),
            BuildObservation::NotRun
        );
        assert!(report.is_none());
        let mut report = None;
        assert_eq!(
            resolve_build_observation(&[(&passed, false), (&passed, true)], &mut report),
            BuildObservation::Passed
        );
        assert!(report.is_none());
        let mut report = None;
        assert_eq!(
            resolve_build_observation(&[(&optional_failed, false)], &mut report),
            BuildObservation::Failed
        );
        assert!(report.is_some_and(|report| !report.is_pass()));
    }
}
