use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::config::Config;
use crate::eval_events::{CompletionProjection, CompletionSnapshot};
use crate::planner::fix_runtime::FIX_CONTRACT_ORIGIN;
use crate::planner::profile::canonical_profile_name;
use crate::planner::profiles::python_cli::argv_probe;
use crate::planner::profiles::python_cli::runtime::{
    CliAssurance, CliCheckSummary, EVIDENCE_PATH, classify, first_not_run_reason,
};

const CLI_PROBE_NOT_RUN: &str = "cli_probe_not_run";
const CLI_CLAIMS_ABSENT: &str = "cli_claims_absent";
const CLI_ASSURANCE_FAILED: &str = "cli_assurance_failed";
const CLI_REQUIRED_CHECK_NOT_RUN_C3: &str = "required_check_not_run:C3";
#[cfg(test)]
const FALLBACK_BEHAVIOR_EVIDENCE_PATH: &str = ".commandagent/evidence/python-cli-behavior.json";

pub(crate) fn apply_snapshot_runtime(root: &Path, snapshot: &mut CompletionSnapshot) {
    let verdicts_passed = snapshot_verdicts_passed(snapshot);
    let (assurance, reason) = terminal_completion_assurance(
        root,
        verdicts_passed,
        &snapshot.profile_behavior_probe_status,
    );
    snapshot.assurance_level = assurance.as_str().to_string();
    snapshot.assurance_reason = reason.to_string();
    snapshot.unverified_readme_lines = Vec::new();
}

pub(crate) fn apply_snapshot_runtime_for_config(
    config: &Config,
    snapshot: &mut CompletionSnapshot,
) {
    let verdicts_passed = snapshot_verdicts_passed(snapshot);
    let (assurance, reason) = completion_assurance_for_config(
        &config.workspace_root,
        config,
        verdicts_passed,
        &snapshot.profile_behavior_probe_status,
    );
    snapshot.assurance_level = assurance.as_str().to_string();
    snapshot.assurance_reason = reason.to_string();
    let profile = if snapshot.effective_profile.trim().is_empty() {
        snapshot.profile.clone()
    } else {
        snapshot.effective_profile.clone()
    };
    snapshot.unverified_readme_lines = unverified_readme_lines_for_config(config, &profile);
}

pub(crate) fn apply_terminal_projection_runtime(
    root: &Path,
    projection: &mut CompletionProjection,
) {
    if projection.contract_origin == FIX_CONTRACT_ORIGIN {
        return;
    }
    let verdicts_passed = projection_verdicts_passed(projection);
    let (assurance, reason) = terminal_completion_assurance(
        root,
        verdicts_passed,
        &projection.profile_behavior_probe_status,
    );
    projection.assurance_level = assurance.as_str().to_string();
    projection.assurance_reason = reason.to_string();
    projection.unverified_readme_lines = Vec::new();
}

pub(crate) fn apply_terminal_projection_runtime_for_config(
    config: &Config,
    projection: &mut CompletionProjection,
) {
    if projection.contract_origin == FIX_CONTRACT_ORIGIN {
        return;
    }
    let verdicts_passed = projection_verdicts_passed(projection);
    let (assurance, reason) = completion_assurance_for_config(
        &config.workspace_root,
        config,
        verdicts_passed,
        &projection.profile_behavior_probe_status,
    );
    projection.assurance_level = assurance.as_str().to_string();
    projection.assurance_reason = reason.to_string();
    let profile = if projection.effective_profile.trim().is_empty() {
        projection.profile.clone()
    } else {
        projection.effective_profile.clone()
    };
    projection.unverified_readme_lines = unverified_readme_lines_for_config(config, &profile);
}

pub(crate) fn unverified_readme_lines_for_config(config: &Config, profile: &str) -> Vec<String> {
    let root = &config.workspace_root;
    if !is_cli_profile(profile) || root.join("cli/main.py").is_file() {
        return Vec::new();
    }
    let Some(summary) = read_summary(root) else {
        return Vec::new();
    };
    let expected_key = crate::planner::profiles::python_cli::runtime::run_key_for_config(config);
    if expected_key.is_none() || summary.run_key != expected_key {
        return Vec::new();
    }
    summary.unverified_readme_lines
}

pub(crate) fn unverified_readme_lines_note(lines: &[String], japanese: bool) -> Option<String> {
    if lines.is_empty() {
        return None;
    }
    let first_three = lines.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
    Some(if japanese {
        format!(
            "README のうち、確かめていない行：{} 行（先頭 3 件：{first_three}）",
            lines.len()
        )
    } else {
        crate::eval_events::readme_lines_not_verified_text(lines)
    })
}

fn snapshot_verdicts_passed(snapshot: &CompletionSnapshot) -> bool {
    snapshot.release_gate_status == "pass"
        && matches!(
            snapshot.final_acceptance_status.as_str(),
            "full" | "full_success" | "completed"
        )
        && snapshot.runtime_acceptance_status == "pass"
        && snapshot.profile_behavior_probe_status == "pass"
}

fn projection_verdicts_passed(projection: &CompletionProjection) -> bool {
    projection.release_gate == "pass"
        && matches!(
            projection.final_acceptance.as_str(),
            "full" | "full_success" | "completed"
        )
        && projection.runtime_acceptance == "pass"
        && projection.profile_behavior_probe_status == "pass"
}

fn is_cli_profile(profile: &str) -> bool {
    matches!(
        canonical_profile_name(profile).as_str(),
        "python-cli" | "cli"
    )
}

#[cfg(test)]
pub(crate) fn apply_snapshot(root: &Path, snapshot: &mut CompletionSnapshot) -> bool {
    if !is_cli_profile(&snapshot.effective_profile) {
        return false;
    }
    apply_snapshot_runtime(root, snapshot);
    true
}

#[cfg(test)]
pub(crate) fn apply_terminal_projection(root: &Path, projection: &mut CompletionProjection) {
    if !is_cli_profile(&projection.effective_profile) {
        return;
    }
    apply_terminal_projection_runtime(root, projection);
}

fn assurance_paths(root: &Path) -> [PathBuf; 2] {
    let preferred = argv_probe::evidence_dir(root).join("cli-assurance.json");
    let fallback = if preferred == root.join(EVIDENCE_PATH) {
        root.join(".commandagent/evidence/cli-assurance.json")
    } else {
        root.join(EVIDENCE_PATH)
    };
    [preferred, fallback]
}

fn read_summary(root: &Path) -> Option<CliCheckSummary> {
    assurance_paths(root)
        .into_iter()
        .find_map(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<CliCheckSummary>(&bytes).ok())
}

#[derive(Deserialize)]
struct SimpleBehaviorEvidence {
    profile: String,
    status: String,
    ok: bool,
    #[serde(default)]
    reasons: Vec<String>,
}

fn simple_behavior_result(root: &Path) -> Option<CliAssurance> {
    let candidates = [
        root.join(".commandagent/evidence/python-cli-behavior.json"),
        root.join(".anvil/evidence/python-cli-behavior.json"),
    ];
    let bytes = candidates
        .into_iter()
        .find_map(|path| std::fs::read(path).ok())?;
    let evidence = serde_json::from_slice::<SimpleBehaviorEvidence>(&bytes).ok()?;
    if evidence.profile != "python-cli" {
        return None;
    }
    if evidence.status == "pass" && evidence.ok && evidence.reasons.is_empty() {
        return Some(CliAssurance::Full);
    }
    Some(match evidence.status.as_str() {
        "failed" => CliAssurance::Failed,
        "partial" => CliAssurance::Partial,
        "static" => CliAssurance::Static,
        _ => CliAssurance::Failed,
    })
}

pub(crate) fn completion_assurance(root: &Path) -> (CliAssurance, &'static str) {
    let Some(summary) = read_summary(root) else {
        return (CliAssurance::Static, CLI_PROBE_NOT_RUN);
    };
    let assurance = classify(&summary.evidence);
    if assurance == CliAssurance::Full
        && !root.join("cli/main.py").is_file()
        && let Some(simpler) = simple_behavior_result(root)
        && simpler != CliAssurance::Full
    {
        let reason = match simpler {
            CliAssurance::Partial => CLI_CLAIMS_ABSENT,
            CliAssurance::Static => CLI_PROBE_NOT_RUN,
            _ => CLI_ASSURANCE_FAILED,
        };
        return (simpler, reason);
    }
    let reason = match assurance {
        CliAssurance::Full => "",
        CliAssurance::Partial => {
            if summary
                .reasons
                .iter()
                .any(|reason| reason.starts_with(CLI_REQUIRED_CHECK_NOT_RUN_C3))
            {
                CLI_REQUIRED_CHECK_NOT_RUN_C3
            } else {
                CLI_CLAIMS_ABSENT
            }
        }
        CliAssurance::Static => CLI_PROBE_NOT_RUN,
        CliAssurance::Failed => {
            if !summary.evidence.probe_attempted {
                CLI_PROBE_NOT_RUN
            } else {
                first_not_run_reason(&summary.evidence).unwrap_or(CLI_ASSURANCE_FAILED)
            }
        }
    };
    (assurance, reason)
}

pub(crate) fn completion_assurance_for_config(
    root: &Path,
    config: &Config,
    verdicts_passed: bool,
    profile_behavior_probe_status: &str,
) -> (CliAssurance, &'static str) {
    let Some(summary) = read_summary(root) else {
        return (CliAssurance::Static, CLI_PROBE_NOT_RUN);
    };
    let expected_key = crate::planner::profiles::python_cli::runtime::run_key_for_config(config);
    if expected_key.is_none() || summary.run_key != expected_key {
        return (CliAssurance::Static, CLI_PROBE_NOT_RUN);
    }
    if let Some(partial) = missing_example_partial(&summary, profile_behavior_probe_status) {
        return partial;
    }
    let (assurance, reason) = completion_assurance(root);
    if assurance == CliAssurance::Full && !verdicts_passed {
        return (CliAssurance::Failed, CLI_ASSURANCE_FAILED);
    }
    (assurance, reason)
}

fn missing_example_partial(
    summary: &CliCheckSummary,
    profile_behavior_probe_status: &str,
) -> Option<(CliAssurance, &'static str)> {
    use crate::planner::profiles::python_cli::runtime::{
        CLI_USAGE_EXAMPLE_MISSING_REASON, CLI_USAGE_EXAMPLE_UNREADABLE_REASON,
    };
    if summary.assurance != CliAssurance::Failed || profile_behavior_probe_status != "partial" {
        return None;
    }
    if summary
        .reasons
        .iter()
        .any(|reason| reason == CLI_USAGE_EXAMPLE_MISSING_REASON)
    {
        return Some((CliAssurance::Partial, CLI_USAGE_EXAMPLE_MISSING_REASON));
    }
    if summary
        .reasons
        .iter()
        .any(|reason| reason == CLI_USAGE_EXAMPLE_UNREADABLE_REASON)
    {
        return Some((CliAssurance::Partial, CLI_USAGE_EXAMPLE_UNREADABLE_REASON));
    }
    None
}

/// The CLI assurance of the probe result this run returned by value. Files
/// are records only; a matching run key alone must never decide the verdict.
pub(crate) fn assurance_from_probe_report(
    status: &str,
    reasons: &[String],
) -> (CliAssurance, String) {
    match status {
        "pass" => (CliAssurance::Full, String::new()),
        "partial" => {
            let reason = if reasons
                .iter()
                .any(|reason| reason.starts_with(CLI_REQUIRED_CHECK_NOT_RUN_C3))
            {
                CLI_REQUIRED_CHECK_NOT_RUN_C3
            } else {
                CLI_CLAIMS_ABSENT
            };
            (CliAssurance::Partial, reason.to_string())
        }
        "static" => (CliAssurance::Static, CLI_PROBE_NOT_RUN.to_string()),
        _ => {
            let reason = reasons
                .iter()
                .find(|reason| reason.starts_with("required_check_not_run:"))
                .cloned()
                .unwrap_or_else(|| CLI_ASSURANCE_FAILED.to_string());
            (CliAssurance::Failed, reason)
        }
    }
}

fn terminal_completion_assurance(
    root: &Path,
    verdicts_passed: bool,
    profile_behavior_probe_status: &str,
) -> (CliAssurance, &'static str) {
    if let Some(summary) = read_summary(root)
        && let Some(partial) = missing_example_partial(&summary, profile_behavior_probe_status)
    {
        return partial;
    }
    let (assurance, reason) = completion_assurance(root);
    if assurance == CliAssurance::Full && !verdicts_passed {
        return (CliAssurance::Failed, CLI_ASSURANCE_FAILED);
    }
    (assurance, reason)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::cli::Cli;
    use crate::config::Config;
    use crate::eval_events::{latest_completion_snapshot, project_completion};
    use crate::planner::profiles::python_cli::runtime::{
        C1, C2, C3, C4, CheckStatus, EvidenceState,
    };
    use clap::Parser;
    use serde_json::{Value, json};

    fn events_run_key(path: &std::path::Path) -> String {
        crate::planner::profiles::python_cli::runtime::run_key_for_events_file(path)
            .expect("test events file has a run key")
    }

    const FIXTURE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/corpus/apps/test0725_cli_completion_projection/fixtures/projections.jsonl"
    );
    const LUNA_CLAIMS_ABSENT_FIXTURE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/corpus/apps/test0725_cli_completion_projection/fixtures/stats_luna_002-cli-assurance.json"
    );

    #[test]
    fn measured_unexecuted_shapes_project_static_at_both_boundaries() {
        for line in std::fs::read_to_string(FIXTURE).unwrap().lines() {
            let fixture: Value = serde_json::from_str(line).unwrap();
            let name = fixture["fixture"].as_str().unwrap();
            let root = tempfile::tempdir().unwrap();
            let events = root.path().join("events.jsonl");
            std::fs::write(&events, format!("{line}\n")).unwrap();
            let config = cli_config(root.path(), events.clone());
            let mut snapshot = latest_completion_snapshot(Some(&events));

            crate::completion_metadata::apply_config_completion_metadata(&config, &mut snapshot);
            assert_eq!(snapshot.assurance_level, "static", "{name}");
            assert_eq!(snapshot.assurance_reason, CLI_PROBE_NOT_RUN, "{name}");

            let mut projection = project_completion(false, &snapshot);
            crate::completion_metadata::apply_config_completion_projection(
                &config,
                &mut projection,
            );
            assert_eq!(projection.assurance_level, "static", "{name}");
            assert_eq!(projection.assurance_reason, CLI_PROBE_NOT_RUN, "{name}");
        }
    }

    #[test]
    fn contract_assurance_mapping_is_rederived_from_c1_through_c4() {
        let cases = [
            (
                "not-executed",
                state(false, true, CheckStatus::NotExecuted),
                "static",
                CLI_PROBE_NOT_RUN,
            ),
            (
                "polarity-violation",
                state(true, true, CheckStatus::Failed),
                "failed",
                CLI_ASSURANCE_FAILED,
            ),
            (
                "binding-violation",
                state(true, false, CheckStatus::Pass),
                "failed",
                CLI_ASSURANCE_FAILED,
            ),
            (
                "c3-violation-after-other-checks-pass",
                checks_state(
                    CheckStatus::Pass,
                    CheckStatus::Pass,
                    CheckStatus::Failed,
                    CheckStatus::Pass,
                ),
                "failed",
                CLI_ASSURANCE_FAILED,
            ),
            (
                "c4-rerun-violation-after-other-checks-pass",
                checks_state(
                    CheckStatus::Pass,
                    CheckStatus::Pass,
                    CheckStatus::Pass,
                    CheckStatus::Failed,
                ),
                "failed",
                CLI_ASSURANCE_FAILED,
            ),
            (
                "claims-absent",
                claims_absent_state(),
                "partial",
                CLI_CLAIMS_ABSENT,
            ),
            ("all-pass", state(true, true, CheckStatus::Pass), "full", ""),
        ];
        for (name, evidence, expected_level, expected_reason) in cases {
            let root = tempfile::tempdir().unwrap();
            write_evidence(root.path(), evidence);
            let mut snapshot = cli_snapshot();

            apply_snapshot(root.path(), &mut snapshot);
            let mut projection = project_completion(true, &snapshot);
            apply_terminal_projection(root.path(), &mut projection);

            assert_eq!(projection.assurance_level, expected_level, "{name}");
            assert_eq!(projection.assurance_reason, expected_reason, "{name}");
        }
    }

    #[test]
    fn passing_src_package_behavior_evidence_preserves_earned_full_assurance() {
        let root = tempfile::tempdir().unwrap();
        write_src_entrypoint(root.path());
        write_fallback_behavior(root.path(), passing_fallback_behavior(root.path()));
        let mut snapshot = cli_snapshot();

        apply_snapshot(root.path(), &mut snapshot);

        // #1616: the simpler behaviour evidence alone no longer earns full;
        // canonical C1-C4 evidence is required.
        assert_eq!(snapshot.assurance_level, "static");
        assert_eq!(snapshot.assurance_reason, CLI_PROBE_NOT_RUN);
        let mut projection = project_completion(true, &snapshot);
        apply_terminal_projection(root.path(), &mut projection);
        assert_eq!(projection.assurance_level, "static");
        assert_eq!(projection.assurance_reason, CLI_PROBE_NOT_RUN);
    }

    #[test]
    fn nonpassing_fallback_behavior_evidence_never_elevates_assurance() {
        for name in ["missing", "failed", "malformed", "unexecuted"] {
            let root = tempfile::tempdir().unwrap();
            write_src_entrypoint(root.path());
            match name {
                "missing" => {}
                "failed" => {
                    let mut evidence = passing_fallback_behavior(root.path());
                    evidence["status"] = json!("failed");
                    evidence["ok"] = json!(false);
                    evidence["reasons"] = json!(["python_cli_behavior_probe_failed"]);
                    write_fallback_behavior(root.path(), evidence);
                }
                "malformed" => {
                    let path = root.path().join(FALLBACK_BEHAVIOR_EVIDENCE_PATH);
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(path, b"{not-json").unwrap();
                }
                "unexecuted" => {
                    let mut evidence = passing_fallback_behavior(root.path());
                    evidence["details"]["first_exit_code"] = Value::Null;
                    evidence["details"]["first_stdout"] = json!("");
                    evidence["details"]["changed_by_input"] = json!(false);
                    write_fallback_behavior(root.path(), evidence);
                }
                _ => unreachable!(),
            }
            let mut snapshot = cli_snapshot();

            apply_snapshot(root.path(), &mut snapshot);

            assert_eq!(snapshot.assurance_level, "static", "{name}");
            assert_eq!(snapshot.assurance_reason, CLI_PROBE_NOT_RUN, "{name}");
            let mut projection = project_completion(true, &snapshot);
            apply_terminal_projection(root.path(), &mut projection);
            assert_eq!(projection.assurance_level, "static", "{name}");
            assert_eq!(projection.assurance_reason, CLI_PROBE_NOT_RUN, "{name}");
        }
    }

    #[test]
    fn passing_fallback_evidence_cannot_override_failed_current_gates() {
        let root = tempfile::tempdir().unwrap();
        write_src_entrypoint(root.path());
        write_fallback_behavior(root.path(), passing_fallback_behavior(root.path()));
        let mut snapshot = cli_snapshot();
        snapshot.runtime_acceptance_status = "failed".into();
        snapshot.final_acceptance_status = "incomplete".into();
        snapshot.release_gate_status = "failed".into();

        apply_snapshot(root.path(), &mut snapshot);

        assert_eq!(snapshot.assurance_level, "static");
        assert_eq!(snapshot.assurance_reason, CLI_PROBE_NOT_RUN);
    }

    #[test]
    fn passing_fallback_evidence_requires_current_probe_binding() {
        for (name, status, evidence_path) in [
            ("unexecuted", "not_applicable", ""),
            ("failed", "failed", FALLBACK_BEHAVIOR_EVIDENCE_PATH),
            ("wrong-path", "pass", "evidence/other.json"),
        ] {
            let root = tempfile::tempdir().unwrap();
            write_src_entrypoint(root.path());
            write_fallback_behavior(root.path(), passing_fallback_behavior(root.path()));
            let mut snapshot = cli_snapshot();
            snapshot.profile_behavior_probe_status = status.into();
            snapshot.profile_behavior_probe_evidence_path = evidence_path.into();

            apply_snapshot(root.path(), &mut snapshot);

            assert_eq!(snapshot.assurance_level, "static", "{name}");
            assert_eq!(snapshot.assurance_reason, CLI_PROBE_NOT_RUN, "{name}");
        }
    }

    #[test]
    fn measured_luna_c1_c2_c4_pass_and_c3_claims_absent_projects_partial() {
        let measured: CliCheckSummary =
            serde_json::from_str(&std::fs::read_to_string(LUNA_CLAIMS_ABSENT_FIXTURE).unwrap())
                .unwrap();
        assert_eq!(measured.assurance, CliAssurance::Failed);
        assert_eq!(measured.evidence.checks[C1], CheckStatus::Pass);
        assert_eq!(measured.evidence.checks[C2], CheckStatus::Pass);
        assert_eq!(measured.evidence.checks[C3], CheckStatus::ClaimsAbsent);
        assert_eq!(measured.evidence.checks[C4], CheckStatus::Pass);

        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("evidence")).unwrap();
        crate::exec_fixture_copy::copy_via_stage(
            Path::new(LUNA_CLAIMS_ABSENT_FIXTURE),
            &root.path().join(EVIDENCE_PATH),
        );
        let mut snapshot = cli_snapshot();

        apply_snapshot(root.path(), &mut snapshot);
        assert_eq!(snapshot.assurance_level, "partial");
        assert_eq!(snapshot.assurance_reason, CLI_CLAIMS_ABSENT);

        let mut projection = project_completion(false, &snapshot);
        apply_terminal_projection(root.path(), &mut projection);
        assert_eq!(projection.assurance_level, "partial");
        assert_eq!(projection.assurance_reason, CLI_CLAIMS_ABSENT);
    }

    #[test]
    fn non_cli_projection_is_byte_compatible() {
        for profile in ["generic", "data", "nextjs"] {
            let root = tempfile::tempdir().unwrap();
            let mut snapshot = CompletionSnapshot::empty();
            snapshot.profile = profile.into();
            snapshot.effective_profile = profile.into();
            snapshot.assurance_level = "partial".into();
            snapshot.assurance_reason = "existing_reason".into();
            let mut projection = project_completion(false, &snapshot);
            let expected = projection.clone();

            apply_terminal_projection(root.path(), &mut projection);

            assert_eq!(projection, expected, "{profile}");
        }
    }

    #[test]
    fn evidence_reads_both_locations_and_reports_not_run_and_c3_reasons() {
        let root = tempfile::tempdir().unwrap();
        let full = checks_state(
            CheckStatus::Pass,
            CheckStatus::Pass,
            CheckStatus::Pass,
            CheckStatus::Pass,
        );
        let assurance = classify(&full);
        let summary = CliCheckSummary {
            status: assurance.as_str().into(),
            assurance,
            evidence: full,
            reasons: Vec::new(),
            unverified_readme_lines: Vec::new(),
            run_key: None,
            missing_usage_example: false,
            content_sha256: None,
            unreadable_usage_example_only: false,
        };
        let directory = root.path().join(".commandagent/evidence");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("cli-assurance.json"),
            serde_json::to_vec_pretty(&summary).unwrap(),
        )
        .unwrap();
        let mut snapshot = cli_snapshot();
        apply_snapshot(root.path(), &mut snapshot);
        assert_eq!(snapshot.assurance_level, "full");

        let missing_c4 = checks_state(
            CheckStatus::Pass,
            CheckStatus::Pass,
            CheckStatus::Pass,
            CheckStatus::NotExecuted,
        );
        let assurance = classify(&missing_c4);
        let summary = CliCheckSummary {
            status: assurance.as_str().into(),
            assurance,
            evidence: missing_c4,
            reasons: vec!["required_check_not_run:C4".to_string()],
            unverified_readme_lines: Vec::new(),
            run_key: None,
            missing_usage_example: false,
            content_sha256: None,
            unreadable_usage_example_only: false,
        };
        std::fs::write(
            directory.join("cli-assurance.json"),
            serde_json::to_vec_pretty(&summary).unwrap(),
        )
        .unwrap();
        let mut snapshot = cli_snapshot();
        apply_snapshot(root.path(), &mut snapshot);
        assert_eq!(snapshot.assurance_level, "failed");
        assert_eq!(snapshot.assurance_reason, "required_check_not_run:C4");

        let partial = checks_state(
            CheckStatus::Pass,
            CheckStatus::Pass,
            CheckStatus::ClaimsAbsent,
            CheckStatus::Pass,
        );
        let assurance = classify(&partial);
        let summary = CliCheckSummary {
            status: assurance.as_str().into(),
            assurance,
            evidence: partial,
            reasons: vec![
                "required_check_not_run:C3".to_string(),
                "unverified examples: 1 (README.md:12)".to_string(),
            ],
            unverified_readme_lines: Vec::new(),
            run_key: None,
            missing_usage_example: false,
            content_sha256: None,
            unreadable_usage_example_only: false,
        };
        std::fs::write(
            directory.join("cli-assurance.json"),
            serde_json::to_vec_pretty(&summary).unwrap(),
        )
        .unwrap();
        let mut snapshot = cli_snapshot();
        apply_snapshot(root.path(), &mut snapshot);
        assert_eq!(snapshot.assurance_level, "partial");
        assert_eq!(snapshot.assurance_reason, "required_check_not_run:C3");
    }

    #[test]
    fn legacy_location_remains_readable_for_historical_evidence() {
        let root = tempfile::tempdir().unwrap();
        write_evidence(
            root.path(),
            checks_state(
                CheckStatus::Pass,
                CheckStatus::Pass,
                CheckStatus::Pass,
                CheckStatus::Pass,
            ),
        );
        let mut snapshot = cli_snapshot();
        apply_snapshot(root.path(), &mut snapshot);
        assert_eq!(snapshot.assurance_level, "full");
    }

    #[test]
    fn stale_full_evidence_never_shows_full_when_gate_or_final_verdict_failed() {
        let root = tempfile::tempdir().unwrap();
        write_evidence(
            root.path(),
            checks_state(
                CheckStatus::Pass,
                CheckStatus::Pass,
                CheckStatus::Pass,
                CheckStatus::Pass,
            ),
        );
        let mut snapshot = cli_snapshot();
        snapshot.release_gate_status = "failed".into();
        snapshot.final_acceptance_status = "incomplete".into();
        apply_snapshot(root.path(), &mut snapshot);
        assert_eq!(snapshot.assurance_level, "failed");
        assert_eq!(snapshot.assurance_reason, CLI_ASSURANCE_FAILED);
        let mut projection = project_completion(false, &snapshot);
        apply_terminal_projection(root.path(), &mut projection);
        assert_eq!(projection.assurance_level, "failed");
        assert_eq!(projection.assurance_reason, CLI_ASSURANCE_FAILED);
    }

    #[test]
    fn evidence_is_used_only_for_the_current_run_key_from_config() {
        let root = tempfile::tempdir().unwrap();
        let events = root.path().join("events.jsonl");
        std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
        let key = events_run_key(&events);
        let config = cli_config(root.path(), events);
        let directory = root.path().join(".commandagent/evidence");
        std::fs::create_dir_all(&directory).unwrap();
        let full = checks_state(
            CheckStatus::Pass,
            CheckStatus::Pass,
            CheckStatus::Pass,
            CheckStatus::Pass,
        );
        let assurance = classify(&full);
        let mismatched = CliCheckSummary {
            status: assurance.as_str().into(),
            assurance,
            evidence: full.clone(),
            reasons: Vec::new(),
            unverified_readme_lines: Vec::new(),
            run_key: Some("run_start:2:99".to_string()),
            missing_usage_example: false,
            content_sha256: None,
            unreadable_usage_example_only: false,
        };
        std::fs::write(
            directory.join("cli-assurance.json"),
            serde_json::to_vec_pretty(&mismatched).unwrap(),
        )
        .unwrap();
        let mut snapshot = cli_snapshot();
        crate::completion_metadata::apply_config_completion_metadata(&config, &mut snapshot);
        assert_eq!(snapshot.assurance_level, "static");
        assert_eq!(snapshot.assurance_reason, CLI_PROBE_NOT_RUN);

        let matching = CliCheckSummary {
            run_key: Some(key),
            ..mismatched
        };
        std::fs::write(
            directory.join("cli-assurance.json"),
            serde_json::to_vec_pretty(&matching).unwrap(),
        )
        .unwrap();
        let mut snapshot = cli_snapshot();
        crate::completion_metadata::apply_config_completion_metadata(&config, &mut snapshot);
        assert_eq!(snapshot.assurance_level, "full");
        assert_eq!(snapshot.assurance_reason, "");
    }

    #[test]
    fn legacy_cli_main_ignores_stale_simpler_behavior_evidence() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("cli")).unwrap();
        std::fs::write(root.path().join("cli/main.py"), "print('ok')\n").unwrap();
        write_evidence(
            root.path(),
            checks_state(
                CheckStatus::Pass,
                CheckStatus::Pass,
                CheckStatus::Pass,
                CheckStatus::Pass,
            ),
        );
        let behavior = root
            .path()
            .join(".commandagent/evidence/python-cli-behavior.json");
        std::fs::create_dir_all(behavior.parent().unwrap()).unwrap();
        std::fs::write(
            &behavior,
            serde_json::to_vec_pretty(&json!({
                "profile": "python-cli",
                "status": "failed",
                "ok": false,
                "reasons": ["stale failure"],
            }))
            .unwrap(),
        )
        .unwrap();
        let mut snapshot = cli_snapshot();
        apply_snapshot(root.path(), &mut snapshot);
        assert_eq!(snapshot.assurance_level, "full");
        assert_eq!(snapshot.assurance_reason, "");
    }

    #[test]
    fn m1_forged_matching_key_stale_and_check_not_run_records_never_give_full() {
        for (layout, profile) in [("src", "python-cli"), ("legacy", "cli")] {
            for (case, matching_key, verdicts_pass) in [
                ("stale_without_run_key", false, true),
                ("check_not_run_with_matching_key", true, false),
            ] {
                let root = tempfile::tempdir().unwrap();
                if layout == "legacy" {
                    std::fs::create_dir_all(root.path().join("cli")).unwrap();
                    std::fs::write(root.path().join("cli/main.py"), "print('ok')\n").unwrap();
                } else {
                    write_src_entrypoint(root.path());
                }
                let events = root.path().join("events.jsonl");
                std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
                let run_key = matching_key.then(|| events_run_key(&events));
                let mut config = Config::from_cli(Cli::parse_from([
                    "commandagent",
                    "--cwd",
                    root.path().to_str().unwrap(),
                    "--profile",
                    profile,
                ]))
                .unwrap();
                config.eval_events_path = Some(events);
                config.profile_inference = None;
                let evidence = checks_state(
                    CheckStatus::Pass,
                    CheckStatus::Pass,
                    CheckStatus::Pass,
                    CheckStatus::Pass,
                );
                let assurance = classify(&evidence);
                let forged = CliCheckSummary {
                    status: assurance.as_str().into(),
                    assurance,
                    evidence,
                    reasons: Vec::new(),
                    unverified_readme_lines: Vec::new(),
                    run_key,
                    missing_usage_example: false,
                    content_sha256: None,
                    unreadable_usage_example_only: false,
                };
                for path in [
                    root.path().join("evidence/cli-assurance.json"),
                    root.path()
                        .join(".commandagent/evidence/cli-assurance.json"),
                ] {
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(&path, serde_json::to_vec_pretty(&forged).unwrap()).unwrap();
                }
                let mut snapshot = cli_snapshot();
                snapshot.profile = profile.into();
                snapshot.effective_profile = profile.into();
                snapshot.assurance_level = "partial".into();
                if !verdicts_pass {
                    snapshot.profile_behavior_probe_status.clear();
                }
                crate::completion_metadata::apply_config_completion_metadata(
                    &config,
                    &mut snapshot,
                );
                assert_ne!(
                    snapshot.assurance_level, "full",
                    "{layout} {case}: {snapshot:?}"
                );
                if !matching_key {
                    assert_eq!(snapshot.assurance_level, "static", "{layout} {case}");
                    assert_eq!(snapshot.assurance_reason, CLI_PROBE_NOT_RUN);
                } else {
                    assert_eq!(snapshot.assurance_level, "failed", "{layout} {case}");
                    assert_eq!(snapshot.assurance_reason, CLI_ASSURANCE_FAILED);
                    // The root hook without config reads the same record, but a
                    // Run whose check did not run still never reaches Full.
                    let mut root_snapshot = cli_snapshot();
                    root_snapshot.profile = profile.into();
                    root_snapshot.effective_profile = profile.into();
                    root_snapshot.assurance_level = "partial".into();
                    root_snapshot.profile_behavior_probe_status.clear();
                    apply_snapshot(root.path(), &mut root_snapshot);
                    assert_ne!(
                        root_snapshot.assurance_level, "full",
                        "{layout} {case} root: {root_snapshot:?}"
                    );
                }
                let mut projection = project_completion(true, &snapshot);
                crate::completion_metadata::apply_config_completion_projection(
                    &config,
                    &mut projection,
                );
                assert_ne!(
                    projection.assurance_level, "full",
                    "{layout} {case} projection"
                );
            }
        }
    }

    #[test]
    fn non_cli_profiles_displayed_result_and_assurance_are_unchanged() {
        for profile in ["nextjs", "data", "ingest", "generic"] {
            let root = tempfile::tempdir().unwrap();
            let events = root.path().join("events.jsonl");
            std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
            let mut config = Config::from_cli(Cli::parse_from([
                "commandagent",
                "--cwd",
                root.path().to_str().unwrap(),
                "--profile",
                profile,
            ]))
            .unwrap();
            config.eval_events_path = Some(events);
            config.profile_inference = None;
            let mut snapshot = CompletionSnapshot::empty();
            snapshot.profile = profile.into();
            snapshot.effective_profile = profile.into();
            snapshot.prompt_layout = config.prompt_layout.as_str().to_string();
            snapshot.assurance_level = "partial".into();
            snapshot.assurance_reason = "existing_reason".into();
            snapshot.runtime_acceptance_status = "failed".into();
            snapshot.final_acceptance_status = "incomplete".into();
            snapshot.release_gate_status = "failed".into();
            snapshot.profile_behavior_probe_status = "pass".into();

            let mut expected = snapshot.clone();
            crate::completion_metadata::declared::apply_snapshot(&config, &mut expected);
            let mut actual = snapshot.clone();
            crate::completion_metadata::apply_config_completion_metadata(&config, &mut actual);
            assert_eq!(actual, expected, "{profile} snapshot");
            assert_eq!(
                actual.assurance_level, expected.assurance_level,
                "{profile}"
            );
            assert_eq!(
                actual.assurance_reason, expected.assurance_reason,
                "{profile}"
            );

            let mut expected_projection = project_completion(false, &snapshot);
            crate::completion_metadata::declared::apply_terminal_projection(
                &config,
                &mut expected_projection,
            );
            let (level, reason) = (
                &mut expected_projection.assurance_level,
                &mut expected_projection.assurance_reason,
            );
            crate::planner::profile_admission::cap_assurance(
                &expected_projection.effective_profile,
                level,
                reason,
            );
            crate::planner::adjudication::lower_release_completion(
                matches!(
                    expected_projection.command_completion.as_str(),
                    "completed" | "partial"
                ),
                &expected_projection.assurance_level,
                &mut expected_projection.release_quality_completion,
                &mut expected_projection.next_action,
            );
            let mut actual_projection = project_completion(false, &snapshot);
            crate::completion_metadata::apply_config_completion_projection(
                &config,
                &mut actual_projection,
            );
            assert_eq!(
                actual_projection, expected_projection,
                "{profile} projection"
            );
        }
    }

    #[test]
    fn legacy_cli_main_layout_values_are_unchanged_through_the_profile_hook() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("cli")).unwrap();
        std::fs::write(root.path().join("cli/main.py"), "print('legacy: ok')\n").unwrap();
        // PM-approved expectation update (M1): the seeded legacy record carries
        // this test's run_key from its events file. The full expectation is
        // kept; a matching key alone never passes without the probe verdicts
        // below.
        let events = root.path().join("events.jsonl");
        std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
        let key = events_run_key(&events);
        write_evidence_with_run_key(
            root.path(),
            checks_state(
                CheckStatus::Pass,
                CheckStatus::Pass,
                CheckStatus::Pass,
                CheckStatus::Pass,
            ),
            Some(&key),
        );
        let mut config = cli_config(root.path(), events);
        config.profile_inference = None;
        let mut snapshot = cli_snapshot();
        snapshot.prompt_layout = config.prompt_layout.as_str().to_string();

        let mut expected = snapshot.clone();
        apply_snapshot(root.path(), &mut expected);
        let mut actual = snapshot.clone();
        crate::completion_metadata::apply_config_completion_metadata(&config, &mut actual);
        assert_eq!(actual, expected);
        assert_eq!(actual.assurance_level, "full");
        assert_eq!(actual.assurance_reason, "");

        let mut expected_projection = project_completion(true, &snapshot);
        crate::completion_metadata::declared::apply_terminal_projection(
            &config,
            &mut expected_projection,
        );
        let (level, reason) = (
            &mut expected_projection.assurance_level,
            &mut expected_projection.assurance_reason,
        );
        crate::planner::profile_admission::cap_assurance(
            &expected_projection.effective_profile,
            level,
            reason,
        );
        crate::planner::adjudication::lower_release_completion(
            matches!(
                expected_projection.command_completion.as_str(),
                "completed" | "partial"
            ),
            &expected_projection.assurance_level,
            &mut expected_projection.release_quality_completion,
            &mut expected_projection.next_action,
        );
        let mut actual_projection = project_completion(true, &actual);
        crate::completion_metadata::apply_config_completion_projection(
            &config,
            &mut actual_projection,
        );
        assert_eq!(actual_projection, expected_projection);
        assert_eq!(actual_projection.assurance_level, "full");
        assert_eq!(actual_projection.assurance_reason, "");
        assert_eq!(actual_projection.final_acceptance, "full_success");
    }

    #[test]
    fn completion_hooks_and_intents_match_f17_values_for_all_profiles() {
        use crate::planner::adjudication::contract::IntentId;
        use crate::planner::fix_runtime::FIX_CONTRACT_ORIGIN;
        use crate::planner::profile::{ProfileId, resolve_profile_runtime};

        let profiles = [
            "nextjs",
            "community-mini-app",
            "python-cli",
            "data",
            "ingest",
            "generic",
        ];
        for profile in profiles {
            let root = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(root.path().join("cli")).unwrap();
            std::fs::write(root.path().join("cli/main.py"), "print('ok')\n").unwrap();
            // PM-approved expectation update (M1): the seeded record carries
            // this test's run_key from its events file. The comparison with the
            // legacy root hook is kept; a matching key alone never passes
            // without the probe verdicts.
            let events = root.path().join("events.jsonl");
            std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
            let key = events_run_key(&events);
            write_evidence_with_run_key(
                root.path(),
                checks_state(
                    CheckStatus::Pass,
                    CheckStatus::Pass,
                    CheckStatus::Pass,
                    CheckStatus::Pass,
                ),
                Some(&key),
            );
            let mut config = Config::from_cli(Cli::parse_from([
                "commandagent",
                "--cwd",
                root.path().to_str().unwrap(),
                "--profile",
                profile,
            ]))
            .unwrap();
            config.eval_events_path = Some(events);
            config.profile_inference = None;
            config.intent_override = Some(IntentId::Create);
            let mut snapshot = CompletionSnapshot::empty();
            snapshot.profile = profile.into();
            snapshot.effective_profile = profile.into();
            snapshot.prompt_layout = config.prompt_layout.as_str().to_string();
            snapshot.assurance_level = "partial".into();
            snapshot.assurance_reason = "existing_reason".into();
            let profile_id = ProfileId::parse(profile);
            let runtime = resolve_profile_runtime(profile);

            let mut legacy_snapshot = snapshot.clone();
            runtime.apply_completion_snapshot(
                &profile_id,
                &config.workspace_root,
                &mut legacy_snapshot,
            );
            let mut actual_snapshot = snapshot.clone();
            crate::completion_metadata::apply_config_completion_metadata(
                &config,
                &mut actual_snapshot,
            );
            assert_eq!(
                actual_snapshot, legacy_snapshot,
                "{profile} create snapshot"
            );

            let mut legacy_projection = project_completion(true, &snapshot);
            runtime.apply_completion_projection(
                &profile_id,
                &config.workspace_root,
                &mut legacy_projection,
            );
            let mut actual_projection = project_completion(true, &snapshot);
            runtime.apply_config_completion_projection(
                &profile_id,
                &config,
                &mut actual_projection,
            );
            assert_eq!(
                actual_projection, legacy_projection,
                "{profile} create projection"
            );
        }

        // The one intended difference vs f17a6a5e: python-cli src-layout create
        // is run-key/config guarded through the profile hook.
        let root = tempfile::tempdir().unwrap();
        write_src_entrypoint(root.path());
        write_evidence(
            root.path(),
            checks_state(
                CheckStatus::Pass,
                CheckStatus::Pass,
                CheckStatus::Pass,
                CheckStatus::Pass,
            ),
        );
        let events = root.path().join("events.jsonl");
        std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
        let mut config = Config::from_cli(Cli::parse_from([
            "commandagent",
            "--cwd",
            root.path().to_str().unwrap(),
            "--profile",
            "python-cli",
        ]))
        .unwrap();
        config.eval_events_path = Some(events);
        config.profile_inference = None;
        config.intent_override = Some(IntentId::Create);
        let mut snapshot = CompletionSnapshot::empty();
        snapshot.profile = "python-cli".into();
        snapshot.effective_profile = "python-cli".into();
        snapshot.prompt_layout = config.prompt_layout.as_str().to_string();
        snapshot.assurance_level = "partial".into();
        snapshot.assurance_reason = "existing_reason".into();
        snapshot.runtime_acceptance_status = "pass".into();
        snapshot.final_acceptance_status = "full_success".into();
        snapshot.release_gate_status = "pass".into();
        snapshot.profile_behavior_probe_status = "pass".into();
        let profile_id = ProfileId::parse("python-cli");
        let runtime = resolve_profile_runtime("python-cli");
        let mut legacy_snapshot = snapshot.clone();
        runtime.apply_completion_snapshot(
            &profile_id,
            &config.workspace_root,
            &mut legacy_snapshot,
        );
        let mut actual_snapshot = snapshot.clone();
        crate::completion_metadata::apply_config_completion_metadata(&config, &mut actual_snapshot);
        assert_eq!(legacy_snapshot.assurance_level, "full");
        assert_ne!(
            actual_snapshot.assurance_level,
            legacy_snapshot.assurance_level
        );
        assert_eq!(actual_snapshot.assurance_level, "static");

        for profile in profiles {
            let root = tempfile::tempdir().unwrap();
            let events = root.path().join("events.jsonl");
            std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
            let mut create_config = Config::from_cli(Cli::parse_from([
                "commandagent",
                "--cwd",
                root.path().to_str().unwrap(),
                "--profile",
                profile,
            ]))
            .unwrap();
            create_config.eval_events_path = Some(events.clone());
            create_config.profile_inference = None;
            create_config.intent_override = Some(IntentId::Create);
            // Fix intent: contract-origin snapshots return early and keep values.
            let mut fix_config = create_config.clone();
            fix_config.intent_override = Some(IntentId::Fix);
            let make_contract_snapshot = || {
                let mut snapshot = CompletionSnapshot::empty();
                snapshot.profile = profile.into();
                snapshot.effective_profile = profile.into();
                snapshot.prompt_layout = fix_config.prompt_layout.as_str().to_string();
                snapshot.contract_origin = FIX_CONTRACT_ORIGIN.into();
                snapshot.assurance_level = "partial".into();
                snapshot.assurance_reason = "regression_inconclusive:profile_contract".into();
                snapshot
            };
            let mut fix_snapshot = make_contract_snapshot();
            crate::completion_metadata::apply_config_completion_metadata(
                &fix_config,
                &mut fix_snapshot,
            );
            assert_eq!(
                fix_snapshot.assurance_level, "partial",
                "{profile} fix assurance"
            );
            assert_eq!(
                fix_snapshot.assurance_reason, "regression_inconclusive:profile_contract",
                "{profile} fix reason"
            );
            assert_eq!(
                fix_snapshot,
                make_contract_snapshot(),
                "{profile} fix snapshot"
            );

            // Recover intent: the resume of a fix contract keeps the same values.
            let mut recover_config = create_config.clone();
            recover_config.intent_override = None;
            let mut recover_snapshot = make_contract_snapshot();
            crate::completion_metadata::apply_config_completion_metadata(
                &recover_config,
                &mut recover_snapshot,
            );
            assert_eq!(
                recover_snapshot,
                make_contract_snapshot(),
                "{profile} recover snapshot"
            );

            // Investigate intent: investigation assurance is not overwritten.
            let mut investigate_config = create_config.clone();
            investigate_config.intent_override = Some(IntentId::Investigate);
            let mut investigate_snapshot = CompletionSnapshot::empty();
            investigate_snapshot.profile = profile.into();
            investigate_snapshot.effective_profile = profile.into();
            investigate_snapshot.prompt_layout =
                investigate_config.prompt_layout.as_str().to_string();
            investigate_snapshot.assurance_level = "partial".into();
            investigate_snapshot.assurance_reason = "existing_reason".into();
            crate::completion_metadata::apply_config_completion_metadata(
                &investigate_config,
                &mut investigate_snapshot,
            );
            assert_eq!(
                investigate_snapshot.assurance_level, "static",
                "{profile} investigate snapshot"
            );
            assert_eq!(
                investigate_snapshot.assurance_reason, "investigation_probe_not_run",
                "{profile} investigate reason"
            );
            let mut investigate_projection = project_completion(false, &investigate_snapshot);
            crate::completion_metadata::apply_config_completion_projection(
                &investigate_config,
                &mut investigate_projection,
            );
            assert_eq!(
                investigate_projection.assurance_level, "static",
                "{profile} investigate projection"
            );
            assert_eq!(
                investigate_projection.assurance_reason, "investigation_probe_not_run",
                "{profile} investigate projection reason"
            );
        }
    }

    #[test]
    fn before_final_check_hook_clears_evidence_only_for_cli_profiles() {
        use crate::planner::profile::{ProfileId, resolve_profile_runtime};

        for (profile, expected_cleared) in [
            ("nextjs", false),
            ("community-mini-app", false),
            ("python-cli", true),
            ("data", false),
            ("ingest", false),
            ("generic", false),
            ("cli", true),
        ] {
            let root = tempfile::tempdir().unwrap();
            let evidence = root.path().join(".commandagent/evidence");
            std::fs::create_dir_all(&evidence).unwrap();
            for name in ["cli-assurance.json", "python-cli-behavior.json"] {
                std::fs::write(evidence.join(name), "{}").unwrap();
            }
            let config = Config::from_cli(Cli::parse_from([
                "commandagent",
                "--cwd",
                root.path().to_str().unwrap(),
                "--profile",
                profile,
            ]))
            .unwrap();
            resolve_profile_runtime(profile)
                .before_final_check(&ProfileId::parse(profile), &config);
            assert_eq!(
                !evidence.join("cli-assurance.json").exists(),
                expected_cleared,
                "{profile} cli-assurance.json"
            );
            assert_eq!(
                !evidence.join("python-cli-behavior.json").exists(),
                expected_cleared,
                "{profile} python-cli-behavior.json"
            );
        }
    }

    fn state(probe_attempted: bool, binding_intact: bool, status: CheckStatus) -> EvidenceState {
        EvidenceState {
            probe_attempted,
            binding_intact,
            checks: BTreeMap::from([
                (C1.to_string(), status),
                (C2.to_string(), status),
                (C3.to_string(), status),
                (C4.to_string(), status),
            ]),
        }
    }

    fn claims_absent_state() -> EvidenceState {
        checks_state(
            CheckStatus::Pass,
            CheckStatus::ClaimsAbsent,
            CheckStatus::ClaimsAbsent,
            CheckStatus::Pass,
        )
    }

    fn checks_state(
        c1: CheckStatus,
        c2: CheckStatus,
        c3: CheckStatus,
        c4: CheckStatus,
    ) -> EvidenceState {
        EvidenceState {
            probe_attempted: true,
            binding_intact: true,
            checks: BTreeMap::from([
                (C1.to_string(), c1),
                (C2.to_string(), c2),
                (C3.to_string(), c3),
                (C4.to_string(), c4),
            ]),
        }
    }

    fn write_evidence(root: &Path, evidence: EvidenceState) {
        write_evidence_with_run_key(root, evidence, None);
    }

    fn write_evidence_with_run_key(root: &Path, evidence: EvidenceState, run_key: Option<&str>) {
        std::fs::create_dir_all(root.join("evidence")).unwrap();
        let assurance = classify(&evidence);
        let summary = CliCheckSummary {
            status: assurance.as_str().into(),
            assurance,
            evidence,
            reasons: Vec::new(),
            unverified_readme_lines: Vec::new(),
            run_key: run_key.map(str::to_string),
            missing_usage_example: false,
            content_sha256: None,
            unreadable_usage_example_only: false,
        };
        std::fs::write(
            root.join(EVIDENCE_PATH),
            serde_json::to_vec_pretty(&summary).unwrap(),
        )
        .unwrap();
    }

    fn write_src_entrypoint(root: &Path) {
        std::fs::create_dir_all(root.join("src/anvil_app")).unwrap();
        std::fs::write(root.join("src/anvil_app/main.py"), "print('ok')\n").unwrap();
    }

    fn write_fallback_behavior(root: &Path, evidence: Value) {
        let path = root.join(FALLBACK_BEHAVIOR_EVIDENCE_PATH);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::to_vec_pretty(&evidence).unwrap()).unwrap();
    }

    fn passing_fallback_behavior(root: &Path) -> Value {
        json!({
            "profile": "python-cli",
            "status": "pass",
            "ok": true,
            "reasons": [],
            "details": {
                "entrypoint": root.join("src/anvil_app/main.py"),
                "first_exit_code": 0,
                "second_exit_code": 0,
                "first_stdout": "Hello, anvil!",
                "second_stdout": "Hello, profile!",
                "changed_by_input": true
            }
        })
    }

    fn cli_config(root: &Path, events: std::path::PathBuf) -> Config {
        let mut config = Config::from_cli(Cli::parse_from([
            "commandagent",
            "--cwd",
            root.to_str().unwrap(),
            "--profile",
            "cli",
        ]))
        .unwrap();
        config.eval_events_path = Some(events);
        config
    }

    #[test]
    fn bcode_reads_list_only_from_matching_run_key_non_legacy_record() {
        let root = tempfile::tempdir().unwrap();
        let events = root.path().join("events.jsonl");
        std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
        let key = events_run_key(&events);
        let config = cli_config(root.path(), events);
        let directory = root.path().join(".commandagent/evidence");
        std::fs::create_dir_all(&directory).unwrap();
        let full = checks_state(
            CheckStatus::Pass,
            CheckStatus::Pass,
            CheckStatus::Pass,
            CheckStatus::Pass,
        );
        let assurance = classify(&full);
        let summary = CliCheckSummary {
            status: assurance.as_str().into(),
            assurance,
            evidence: full,
            reasons: Vec::new(),
            unverified_readme_lines: vec!["README.md:10".to_string(), "README.md:12".to_string()],
            run_key: Some(key),
            missing_usage_example: false,
            content_sha256: None,
            unreadable_usage_example_only: false,
        };
        std::fs::write(
            directory.join("cli-assurance.json"),
            serde_json::to_vec_pretty(&summary).unwrap(),
        )
        .unwrap();

        let mut snapshot = cli_snapshot();
        crate::completion_metadata::apply_config_completion_metadata(&config, &mut snapshot);
        assert_eq!(
            snapshot.unverified_readme_lines,
            vec!["README.md:10".to_string(), "README.md:12".to_string()]
        );
        assert_eq!(snapshot.assurance_level, "full");
        assert_eq!(snapshot.assurance_reason, "");
        let mut projection = project_completion(true, &snapshot);
        crate::completion_metadata::apply_config_completion_projection(&config, &mut projection);
        assert_eq!(
            projection.unverified_readme_lines,
            vec!["README.md:10".to_string(), "README.md:12".to_string()]
        );
        assert_eq!(projection.assurance_level, "full");
        assert_eq!(projection.assurance_reason, "");

        // A mismatched run key yields no list and no verdict credit.
        let mismatched = CliCheckSummary {
            run_key: Some("run_start:2:0".to_string()),
            ..summary.clone()
        };
        std::fs::write(
            directory.join("cli-assurance.json"),
            serde_json::to_vec_pretty(&mismatched).unwrap(),
        )
        .unwrap();
        let mut snapshot = cli_snapshot();
        crate::completion_metadata::apply_config_completion_metadata(&config, &mut snapshot);
        assert!(snapshot.unverified_readme_lines.is_empty(), "{snapshot:?}");
        assert_eq!(snapshot.assurance_level, "static");
        let mut projection = project_completion(false, &snapshot);
        crate::completion_metadata::apply_config_completion_projection(&config, &mut projection);
        assert!(
            projection.unverified_readme_lines.is_empty(),
            "{projection:?}"
        );

        // No record yields no list.
        std::fs::remove_file(directory.join("cli-assurance.json")).unwrap();
        let mut snapshot = cli_snapshot();
        crate::completion_metadata::apply_config_completion_metadata(&config, &mut snapshot);
        assert!(snapshot.unverified_readme_lines.is_empty(), "{snapshot:?}");

        // Legacy cli/main.py never shows the src-layout list.
        let legacy = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(legacy.path().join("cli")).unwrap();
        std::fs::write(legacy.path().join("cli/main.py"), "print('ok')\n").unwrap();
        let events = legacy.path().join("events.jsonl");
        std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
        let config = cli_config(legacy.path(), events);
        let evidence = legacy.path().join("evidence");
        std::fs::create_dir_all(&evidence).unwrap();
        std::fs::write(
            evidence.join("cli-assurance.json"),
            serde_json::to_vec_pretty(&summary).unwrap(),
        )
        .unwrap();
        let mut snapshot = cli_snapshot();
        crate::completion_metadata::apply_config_completion_metadata(&config, &mut snapshot);
        assert!(snapshot.unverified_readme_lines.is_empty(), "{snapshot:?}");
        snapshot.unverified_readme_lines = vec!["README.md:1".to_string()];
        apply_snapshot(legacy.path(), &mut snapshot);
        assert!(snapshot.unverified_readme_lines.is_empty(), "{snapshot:?}");
    }

    #[test]
    fn bcode2_root_paths_never_attach_a_list_and_non_cli_profiles_get_none() {
        let root = tempfile::tempdir().unwrap();
        let events = root.path().join("events.jsonl");
        std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
        let key = events_run_key(&events);
        let config = cli_config(root.path(), events);
        let directory = root.path().join(".commandagent/evidence");
        std::fs::create_dir_all(&directory).unwrap();
        let full = checks_state(
            CheckStatus::Pass,
            CheckStatus::Pass,
            CheckStatus::Pass,
            CheckStatus::Pass,
        );
        let assurance = classify(&full);
        let summary = CliCheckSummary {
            status: assurance.as_str().into(),
            assurance,
            evidence: full,
            reasons: Vec::new(),
            unverified_readme_lines: vec!["README.md:9".to_string(), "README.md:10".to_string()],
            run_key: Some(key),
            missing_usage_example: false,
            content_sha256: None,
            unreadable_usage_example_only: false,
        };
        std::fs::write(
            directory.join("cli-assurance.json"),
            serde_json::to_vec_pretty(&summary).unwrap(),
        )
        .unwrap();
        assert_eq!(
            unverified_readme_lines_for_config(&config, &config.profile),
            vec!["README.md:9".to_string(), "README.md:10".to_string()]
        );
        let mut generic = config.clone();
        generic.profile = "generic".to_string();
        assert_eq!(
            unverified_readme_lines_for_config(&generic, "python-cli"),
            vec!["README.md:9".to_string(), "README.md:10".to_string()]
        );
        let mut non_cli = config.clone();
        non_cli.profile = "data".to_string();
        non_cli.profile_inference = None;
        assert!(unverified_readme_lines_for_config(&non_cli, "data").is_empty());

        let mut snapshot = cli_snapshot();
        assert!(apply_snapshot(root.path(), &mut snapshot));
        assert!(snapshot.unverified_readme_lines.is_empty(), "{snapshot:?}");
        let mut projection = project_completion(true, &snapshot);
        apply_terminal_projection(root.path(), &mut projection);
        assert!(
            projection.unverified_readme_lines.is_empty(),
            "{projection:?}"
        );
    }

    #[test]
    fn bcode_old_record_without_list_loads_and_note_format_matches_design() {
        let measured: CliCheckSummary =
            serde_json::from_str(&std::fs::read_to_string(LUNA_CLAIMS_ABSENT_FIXTURE).unwrap())
                .unwrap();
        assert!(measured.unverified_readme_lines.is_empty(), "{measured:?}");
        let lines = vec![
            "README.md:10".to_string(),
            "README.md:12".to_string(),
            "README.md:14".to_string(),
            "README.md:20".to_string(),
        ];
        assert_eq!(
            unverified_readme_lines_note(&lines, false).as_deref(),
            Some(
                "README lines not verified: 4 (first 3: README.md:10, README.md:12, README.md:14)"
            )
        );
        assert_eq!(
            unverified_readme_lines_note(&lines, true).as_deref(),
            Some(
                "README のうち、確かめていない行：4 行（先頭 3 件：README.md:10, README.md:12, README.md:14）"
            )
        );
        assert_eq!(unverified_readme_lines_note(&[], false), None);
    }

    #[test]
    fn bcode_summary_and_card_render_neutral_readme_line() {
        let border = tempfile::tempdir().unwrap();
        let events = border.path().join("events.jsonl");
        std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
        let mut snapshot = cli_snapshot();
        snapshot.unverified_readme_lines = vec![
            "README.md:10".to_string(),
            "README.md:12".to_string(),
            "README.md:14".to_string(),
            "README.md:20".to_string(),
        ];
        let projection = project_completion(true, &snapshot);
        assert_eq!(projection.assurance_level, "full");
        assert_eq!(projection.assurance_reason, "");
        let expected =
            "README lines not verified: 4 (first 3: README.md:10, README.md:12, README.md:14)";
        let card = crate::eval_events::render_terminal_summary_card(
            Some(&events),
            "completed",
            &projection,
        );
        assert!(card.contains(&format!("- {expected}")), "{card}");
        crate::eval_events::append_completion_summary(
            Some(&events),
            "tui_command",
            None,
            None,
            "completed",
            "",
            &projection,
        );
        let summary = std::fs::read_to_string(border.path().join("summary.md")).unwrap();
        assert!(summary.contains(expected), "{summary}");
        assert!(summary.contains("Assurance: full"), "{summary}");
        assert_eq!(projection.assurance_reason, "");
    }

    #[test]
    fn bcode_missing_example_partial_still_copies_list_from_matching_record() {
        let root = tempfile::tempdir().unwrap();
        let events = root.path().join("events.jsonl");
        std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
        let key = events_run_key(&events);
        let config = cli_config(root.path(), events);
        let directory = root.path().join(".commandagent/evidence");
        std::fs::create_dir_all(&directory).unwrap();
        let evidence = checks_state(
            CheckStatus::Pass,
            CheckStatus::Pass,
            CheckStatus::ClaimsAbsent,
            CheckStatus::Pass,
        );
        let assurance = classify(&evidence);
        let summary = CliCheckSummary {
            status: assurance.as_str().into(),
            assurance,
            evidence,
            reasons: vec!["required_check_not_run:C3".to_string()],
            unverified_readme_lines: vec!["README.md:4".to_string()],
            run_key: Some(key),
            missing_usage_example: false,
            content_sha256: None,
            unreadable_usage_example_only: false,
        };
        std::fs::write(
            directory.join("cli-assurance.json"),
            serde_json::to_vec_pretty(&summary).unwrap(),
        )
        .unwrap();
        let mut snapshot = cli_snapshot();
        snapshot.final_acceptance_status = "partial".into();
        snapshot.release_gate_status = "partial".into();
        snapshot.profile_behavior_probe_status = "partial".into();
        crate::completion_metadata::apply_config_completion_metadata(&config, &mut snapshot);
        assert_eq!(snapshot.unverified_readme_lines, vec!["README.md:4"]);
        assert_eq!(snapshot.assurance_level, "partial");
        let mut projection = project_completion(false, &snapshot);
        crate::completion_metadata::apply_config_completion_projection(&config, &mut projection);
        assert_eq!(projection.unverified_readme_lines, vec!["README.md:4"]);
        assert_eq!(projection.assurance_level, "partial");
    }

    fn write_full_summary_record(
        root: &Path,
        run_key: Option<&str>,
        unverified_readme_lines: &[&str],
    ) {
        let directory = root.join(".commandagent/evidence");
        std::fs::create_dir_all(&directory).unwrap();
        let evidence = checks_state(
            CheckStatus::Pass,
            CheckStatus::Pass,
            CheckStatus::Pass,
            CheckStatus::Pass,
        );
        let assurance = classify(&evidence);
        let summary = CliCheckSummary {
            status: assurance.as_str().into(),
            assurance,
            evidence,
            reasons: Vec::new(),
            unverified_readme_lines: unverified_readme_lines
                .iter()
                .map(|line| line.to_string())
                .collect(),
            run_key: run_key.map(str::to_string),
            missing_usage_example: false,
            content_sha256: None,
            unreadable_usage_example_only: false,
        };
        std::fs::write(
            directory.join("cli-assurance.json"),
            serde_json::to_vec_pretty(&summary).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn bcode4_previous_launch_record_never_reaches_gate_summary_or_reason() {
        let root = tempfile::tempdir().unwrap();
        write_src_entrypoint(root.path());
        let old_events = root.path().join(".commandagent/runs/old/events.jsonl");
        std::fs::create_dir_all(old_events.parent().unwrap()).unwrap();
        std::fs::write(&old_events, "{\"event\":\"run_start\"}\n").unwrap();
        let old_key = events_run_key(&old_events);
        write_full_summary_record(
            root.path(),
            Some(&old_key),
            &["README.md:9", "README.md:10"],
        );

        let new_events = root.path().join(".commandagent/runs/new/events.jsonl");
        std::fs::create_dir_all(new_events.parent().unwrap()).unwrap();
        std::fs::write(&new_events, "{\"event\":\"run_start\"}\n").unwrap();
        let new_key = events_run_key(&new_events);
        assert_ne!(old_key, new_key);
        let config = cli_config(root.path(), new_events.clone());

        assert!(
            unverified_readme_lines_for_config(&config, "python-cli").is_empty(),
            "previous launch lines must not reach Gate 3/4"
        );
        let mut snapshot = cli_snapshot();
        allow_config_cli_hook(&mut snapshot);
        crate::completion_metadata::apply_config_completion_metadata(&config, &mut snapshot);
        assert_eq!(snapshot.assurance_level, "static");
        assert_eq!(snapshot.assurance_reason, CLI_PROBE_NOT_RUN);
        assert!(snapshot.unverified_readme_lines.is_empty(), "{snapshot:?}");
        let mut projection = project_completion(false, &snapshot);
        crate::completion_metadata::apply_config_completion_projection(&config, &mut projection);
        assert_eq!(projection.assurance_level, "static");
        assert_eq!(projection.assurance_reason, CLI_PROBE_NOT_RUN);
        assert!(
            projection.unverified_readme_lines.is_empty(),
            "{projection:?}"
        );

        let card = crate::eval_events::render_terminal_summary_card(
            Some(&new_events),
            "completed",
            &projection,
        );
        assert!(!card.contains("README.md:9"), "{card}");
        assert!(!card.contains("README lines not verified"), "{card}");
        crate::eval_events::append_completion_summary(
            Some(&new_events),
            "completed",
            None,
            None,
            "",
            "",
            &projection,
        );
        let summary =
            std::fs::read_to_string(new_events.parent().unwrap().join("summary.md")).unwrap();
        assert!(!summary.contains("README.md:9"), "{summary}");
        assert!(!summary.contains("README lines not verified"), "{summary}");
        assert!(summary.contains("Assurance: static"), "{summary}");
    }

    fn allow_config_cli_hook(snapshot: &mut CompletionSnapshot) {
        snapshot.profile = "cli".into();
        snapshot.effective_profile = "cli".into();
        snapshot.assurance_level = "partial".into();
    }

    #[test]
    fn bcode4_previous_launch_full_then_failed_before_checks_is_static_not_partial() {
        let root = tempfile::tempdir().unwrap();
        write_src_entrypoint(root.path());
        let old_events = root.path().join(".commandagent/runs/old/events.jsonl");
        std::fs::create_dir_all(old_events.parent().unwrap()).unwrap();
        std::fs::write(&old_events, "{\"event\":\"run_start\"}\n").unwrap();
        let old_key = events_run_key(&old_events);
        write_full_summary_record(root.path(), Some(&old_key), &[]);
        assert_eq!(
            read_summary(root.path()).map(|summary| summary.assurance),
            Some(CliAssurance::Full)
        );

        let new_events = root.path().join(".commandagent/runs/new/events.jsonl");
        std::fs::create_dir_all(new_events.parent().unwrap()).unwrap();
        std::fs::write(&new_events, "{\"event\":\"run_start\"}\n").unwrap();
        let config = cli_config(root.path(), new_events);
        let mut snapshot = CompletionSnapshot::empty();
        snapshot.profile = "cli".into();
        snapshot.effective_profile = "cli".into();
        snapshot.assurance_level = "partial".into();
        snapshot.runtime_acceptance_status = "not_checked".into();
        snapshot.final_acceptance_status = "not_checked".into();
        snapshot.release_gate_status = "not_checked".into();
        snapshot.profile_behavior_probe_status = "not_checked".into();
        crate::completion_metadata::apply_config_completion_metadata(&config, &mut snapshot);
        assert_eq!(snapshot.assurance_level, "static", "{snapshot:?}");
        assert_eq!(snapshot.assurance_reason, CLI_PROBE_NOT_RUN);
        assert_ne!(snapshot.assurance_level, "full");
        assert_ne!(snapshot.assurance_level, "partial");
        assert!(snapshot.unverified_readme_lines.is_empty(), "{snapshot:?}");
        let mut projection = project_completion(false, &snapshot);
        crate::completion_metadata::apply_config_completion_projection(&config, &mut projection);
        assert_eq!(projection.assurance_level, "static");
        assert_eq!(projection.assurance_reason, CLI_PROBE_NOT_RUN);
        assert!(
            projection.unverified_readme_lines.is_empty(),
            "{projection:?}"
        );
    }

    #[test]
    fn bcode4_old_form_run_key_record_is_not_current_run() {
        let root = tempfile::tempdir().unwrap();
        write_src_entrypoint(root.path());
        let events = root.path().join("events.jsonl");
        std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
        let config = cli_config(root.path(), events);
        write_full_summary_record(root.path(), Some("run_start:1:0"), &["README.md:9"]);
        assert!(unverified_readme_lines_for_config(&config, "python-cli").is_empty());

        let mut snapshot = cli_snapshot();
        allow_config_cli_hook(&mut snapshot);
        crate::completion_metadata::apply_config_completion_metadata(&config, &mut snapshot);
        assert_ne!(snapshot.assurance_level, "full");
        assert_eq!(snapshot.assurance_level, "static");
        assert_eq!(snapshot.assurance_reason, CLI_PROBE_NOT_RUN);
        assert!(snapshot.unverified_readme_lines.is_empty(), "{snapshot:?}");
        let mut projection = project_completion(false, &snapshot);
        crate::completion_metadata::apply_config_completion_projection(&config, &mut projection);
        assert_ne!(projection.assurance_level, "full");
        assert_eq!(projection.assurance_level, "static");
        assert_eq!(projection.assurance_reason, CLI_PROBE_NOT_RUN);
    }

    fn cli_snapshot() -> CompletionSnapshot {
        let mut snapshot = CompletionSnapshot::empty();
        snapshot.profile = "cli".into();
        snapshot.effective_profile = "cli".into();
        snapshot.assurance_level = "full".into();
        snapshot.runtime_acceptance_status = "pass".into();
        snapshot.final_acceptance_status = "full_success".into();
        snapshot.release_gate_status = "pass".into();
        snapshot.profile_behavior_probe_status = "pass".into();
        snapshot.profile_behavior_probe_evidence_path = FALLBACK_BEHAVIOR_EVIDENCE_PATH.into();
        snapshot.completion_contract_verification_enabled = true;
        snapshot
    }
}
