use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::minimal_loop::build_verifier::{BuildVerifierLifecycleObservation, BuildVerifierStatus};
use crate::minimal_loop::completion::CompletionContract;
use crate::minimal_loop::dependency_setup::NodeDependencySetupAuthority;
use crate::planner::verify::VerificationReport;

pub mod permission;
pub mod snapshot;

pub use permission::{FollowUpPermission, FollowUpScope};
pub use snapshot::{
    CapturedWorkspace, FOLLOW_UP_SCOPES_DIR, FollowUpBaseline, FollowUpChange, FollowUpChangeKind,
    FollowUpComparison, FollowUpDiff, RootIdentity, SENSITIVE_PATH_PLACEHOLDER, SnapshotEntry,
    SnapshotLimits, WorkspaceSnapshot, append_changed_files, baseline_path,
    capture_against_baseline, capture_baseline, carry_baseline, diff_snapshots, load_baseline,
    out_of_target_message, snapshot_workspace, state_root_from_directive_path, verify_workspace,
    workspace_from_plan_path,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckResult {
    pub id: String,
    pub result: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinnedContractChecks {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract: Option<CompletionContract>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub contract_absent: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deliverables: Vec<String>,
    #[serde(default, skip_serializing_if = "map_is_empty")]
    pub check_file_hashes: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin_error: Option<String>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn map_is_empty(map: &BTreeMap<String, String>) -> bool {
    map.is_empty()
}

pub const ACCEPTANCE_SNAPSHOT_MISMATCH_REASON: &str =
    "could not confirm. Make another follow-up request.";
/// Issue #1561: a named-file follow-up that changed no named file is not complete.
pub const FOLLOW_UP_NO_TARGET_CHANGE_REASON: &str =
    "No named file changed; the follow-up is not complete.";
/// Issue #1561: an any-file follow-up that changed nothing is not complete.
pub const FOLLOW_UP_NO_CHANGE_REASON: &str =
    "Nothing changed in the work folder; the follow-up is not complete.";
const ACCEPTANCE_SNAPSHOT_SCHEMA_VERSION: u8 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FollowUpAcceptanceSnapshot {
    schema_version: u8,
    pub directive_hash: String,
    pub directive_round: u32,
    pub directive_target_run_id: String,
    pub entries: BTreeMap<String, SnapshotEntry>,
}

fn acceptance_snapshot_path(state_root: &Path, directive_hash: &str) -> anyhow::Result<PathBuf> {
    let suffix = super::directive_hash_suffix(directive_hash)?;
    Ok(state_root
        .join("boundary-follow-up-acceptance")
        .join(format!("{suffix}.json")))
}

pub fn persist_acceptance_snapshot(
    state_root: &Path,
    directive_hash: &str,
    directive_round: u32,
    directive_target_run_id: &str,
    entries: &BTreeMap<String, SnapshotEntry>,
) -> anyhow::Result<()> {
    let snapshot = FollowUpAcceptanceSnapshot {
        schema_version: ACCEPTANCE_SNAPSHOT_SCHEMA_VERSION,
        directive_hash: directive_hash.to_string(),
        directive_round,
        directive_target_run_id: directive_target_run_id.to_string(),
        entries: entries.clone(),
    };
    validate_acceptance_snapshot(
        &snapshot,
        directive_hash,
        directive_round,
        directive_target_run_id,
    )?;
    let path = acceptance_snapshot_path(state_root, directive_hash)?;
    let mut bytes = serde_json::to_vec_pretty(&snapshot)?;
    bytes.push(b'\n');
    std::fs::create_dir_all(
        path.parent()
            .context("acceptance snapshot parent is unavailable")?,
    )?;
    if path.is_file() {
        let existing = std::fs::read(&path)
            .with_context(|| format!("read follow-up acceptance snapshot {}", path.display()))?;
        if existing != bytes {
            bail!("follow-up acceptance snapshot collision or stale snapshot");
        }
    } else {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("create follow-up acceptance snapshot {}", path.display()))?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    Ok(())
}

pub fn load_acceptance_snapshot(
    state_root: &Path,
    directive_hash: &str,
    directive_round: u32,
    directive_target_run_id: &str,
) -> anyhow::Result<Option<FollowUpAcceptanceSnapshot>> {
    let path = acceptance_snapshot_path(state_root, directive_hash)?;
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("read follow-up acceptance snapshot {}", path.display()));
        }
    };
    let snapshot: FollowUpAcceptanceSnapshot = serde_json::from_slice(&bytes)
        .with_context(|| format!("parse follow-up acceptance snapshot {}", path.display()))?;
    validate_acceptance_snapshot(
        &snapshot,
        directive_hash,
        directive_round,
        directive_target_run_id,
    )?;
    Ok(Some(snapshot))
}

fn validate_acceptance_snapshot(
    snapshot: &FollowUpAcceptanceSnapshot,
    directive_hash: &str,
    directive_round: u32,
    directive_target_run_id: &str,
) -> anyhow::Result<()> {
    if snapshot.schema_version != ACCEPTANCE_SNAPSHOT_SCHEMA_VERSION
        || snapshot.directive_hash != directive_hash
        || snapshot.directive_round != directive_round
        || snapshot.directive_target_run_id != directive_target_run_id
    {
        bail!("follow-up acceptance snapshot identity is invalid");
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowUpVerdictState {
    Running,
    Pending,
    Passed,
    Failed,
}

impl FollowUpVerdictState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Pending => "verdict_pending",
            Self::Passed => "passed",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowUpProjection {
    pub state: FollowUpVerdictState,
    pub directive_hash: String,
    pub directive_round: u32,
    pub directive_target_run_id: String,
    pub changed_files: Vec<String>,
    pub changed_file_count: usize,
    pub changes: Vec<FollowUpChange>,
    pub out_of_target_files: Vec<String>,
    pub out_of_target_count: usize,
    pub excluded_locations: Vec<String>,
    pub check_results: Vec<CheckResult>,
    pub permission: FollowUpPermission,
    pub targets: Vec<String>,
    pub stop_reason: Option<String>,
    pub confirmed: bool,
    pub inspection_incomplete: bool,
    pub child_succeeded: bool,
    pub later_run_started: bool,
    pub later_run_running: bool,
    pub plan_workspace_path: Option<String>,
    pub confirmation_source: Option<String>,
}

pub struct HostVerdict {
    pub passed: bool,
    pub confirmed: bool,
    pub inspection_incomplete: bool,
    pub stop_reason: String,
    pub error_message: String,
    pub output: Option<String>,
    pub diff: FollowUpDiff,
    pub excluded_locations: Vec<String>,
    pub check_results: Vec<CheckResult>,
    pub frozen_check_ids: Vec<String>,
    pub confirmation_source: Option<String>,
}

pub struct HostChildOutcome<'a> {
    pub ok: bool,
    pub output: Option<String>,
    pub error: Option<&'a str>,
    pub stop_reason: Option<&'a str>,
    pub verification: Result<(), String>,
}

pub fn host_verdict_event_name() -> &'static str {
    "follow_up_host_verdict"
}

pub fn evaluate_host_verdict(
    workspace: &Path,
    baseline: &FollowUpBaseline,
    pinned: &PinnedContractChecks,
    child: HostChildOutcome<'_>,
    check_ids: &[String],
    limits: SnapshotLimits,
) -> HostVerdict {
    evaluate_host_verdict_inner(
        workspace, baseline, pinned, child, check_ids, limits, None, None, false,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "captured snapshot and pinned acceptance are explicit host verdict inputs"
)]
pub fn evaluate_host_verdict_with_capture(
    workspace: &Path,
    baseline: &FollowUpBaseline,
    pinned: &PinnedContractChecks,
    child: HostChildOutcome<'_>,
    check_ids: &[String],
    limits: SnapshotLimits,
    captured: Option<anyhow::Result<CapturedWorkspace>>,
    pinned_acceptance: Option<&FollowUpAcceptanceSnapshot>,
) -> HostVerdict {
    evaluate_host_verdict_inner(
        workspace,
        baseline,
        pinned,
        child,
        check_ids,
        limits,
        captured,
        pinned_acceptance.map(|snapshot| &snapshot.entries),
        false,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "captured snapshot and pinned acceptance are explicit host verdict inputs"
)]
fn evaluate_host_verdict_inner(
    workspace: &Path,
    baseline: &FollowUpBaseline,
    pinned: &PinnedContractChecks,
    child: HostChildOutcome<'_>,
    check_ids: &[String],
    limits: SnapshotLimits,
    captured: Option<anyhow::Result<CapturedWorkspace>>,
    pinned_acceptance: Option<&BTreeMap<String, SnapshotEntry>>,
    force_unconfirmed_failure: bool,
) -> HostVerdict {
    let HostChildOutcome {
        ok: child_ok,
        output: child_output,
        error: child_error,
        stop_reason: child_stop_reason,
        verification: child_verification,
    } = child;
    let child_verification_error = child_verification.err();
    let child_verification_ok = child_verification_error.is_none();
    let acceptance_ok = child_ok && child_verification_ok;
    let mut inspection_incomplete = false;
    let (pre, comparison_error) = match captured {
        Some(Ok(captured)) => (Some(captured), None),
        Some(Err(error)) => {
            inspection_incomplete = true;
            (None, Some(error.to_string()))
        }
        None => match capture_against_baseline(workspace, baseline, limits) {
            Ok(captured) => (Some(captured), None),
            Err(error) => {
                inspection_incomplete = true;
                (None, Some(error.to_string()))
            }
        },
    };
    let (diff, mut excluded_locations) = match &pre {
        Some(captured) => (captured.diff.clone(), captured.excluded_locations.clone()),
        None => (FollowUpDiff::default(), Vec::new()),
    };
    let mut check_results = Vec::new();
    let mut confirmed = false;
    let mut check_failure: Option<String> = None;
    if let Some(captured) = pre.as_ref() {
        let run = run_pinned_checks(PinnedCheckInputs {
            workspace,
            baseline,
            pinned,
            pre_entries: &captured.entries,
            limits,
            inspection_incomplete: &mut inspection_incomplete,
            acceptance_ok,
            force_unconfirmed_failure,
            pinned_acceptance,
        });
        if !run.excluded_locations.is_empty() {
            let mut merged = excluded_locations
                .into_iter()
                .chain(run.excluded_locations)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            merged.sort();
            excluded_locations = merged;
        }
        check_results = run.results;
        confirmed = run.confirmed;
        check_failure = run.failure_reason;
    } else {
        check_results.push(CheckResult {
            id: "workspace_before_check".to_string(),
            result: "could not confirm".to_string(),
        });
    }
    let acceptance_mismatch = check_failure.as_deref() == Some(ACCEPTANCE_SNAPSHOT_MISMATCH_REASON);
    let scope_ok = comparison_error.is_none() && diff.out_of_target_files.is_empty();
    let existing_passed = child_ok
        && child_verification_ok
        && comparison_error.is_none()
        && scope_ok
        && confirmed
        && check_failure.is_none()
        && !inspection_incomplete;
    let no_change_sentence = match baseline.scope.permission {
        FollowUpPermission::OnlyTheseFiles => FOLLOW_UP_NO_TARGET_CHANGE_REASON,
        FollowUpPermission::AnyFile => FOLLOW_UP_NO_CHANGE_REASON,
    };
    let change_failure = if existing_passed && diff.changed_files.is_empty() {
        Some(no_change_sentence)
    } else {
        None
    };
    let passed = existing_passed && change_failure.is_none();
    let base_error = comparison_error
        .clone()
        .or_else(|| {
            if !confirmed || inspection_incomplete {
                check_failure.clone()
            } else {
                None
            }
        })
        .or_else(|| child_verification_error.clone())
        .or_else(|| check_failure.clone())
        .or_else(|| child_error.map(str::to_string));
    let error_message = if passed {
        "completed".to_string()
    } else if acceptance_mismatch {
        ACCEPTANCE_SNAPSHOT_MISMATCH_REASON.to_string()
    } else if !diff.out_of_target_files.is_empty() {
        let scope_message = out_of_target_message(&diff);
        match base_error {
            Some(base) => format!("{scope_message}; {base}"),
            None => scope_message,
        }
    } else if let Some(base) = base_error {
        append_changed_files(&base, &diff)
    } else if let Some(reason) = change_failure {
        reason.to_string()
    } else {
        append_changed_files("follow-up host verdict failed", &diff)
    };
    let stop_reason = if passed {
        "completed".to_string()
    } else if acceptance_mismatch {
        ACCEPTANCE_SNAPSHOT_MISMATCH_REASON.to_string()
    } else if let Some(error) = comparison_error.as_deref() {
        append_changed_files(error, &diff)
    } else if let Some(reason) = change_failure {
        reason.to_string()
    } else if let Some(reason) = child_stop_reason {
        compose_child_stop_reason(reason, &diff)
    } else {
        error_message.clone()
    };
    let append_no_change = (!child_ok || child_verification_error.is_some())
        && comparison_error.is_none()
        && !inspection_incomplete
        && diff.changed_files.is_empty();
    let with_no_change = |text: String| {
        if append_no_change && !text.contains(no_change_sentence) {
            if text.is_empty() {
                no_change_sentence.to_string()
            } else {
                format!("{text}; {no_change_sentence}")
            }
        } else {
            text
        }
    };
    let error_message = with_no_change(error_message);
    let stop_reason = with_no_change(stop_reason);
    let confirmation_source = if pinned.contract_absent
        && pinned.contract.is_none()
        && pinned.pin_error.is_none()
        && acceptance_ok
        && confirmed
        && check_failure.is_none()
        && !inspection_incomplete
    {
        Some("confirmed by the child's last acceptance".to_string())
    } else {
        None
    };
    HostVerdict {
        passed,
        confirmed: confirmed && !inspection_incomplete,
        inspection_incomplete,
        stop_reason,
        error_message,
        output: child_output,
        diff,
        excluded_locations,
        check_results,
        frozen_check_ids: check_ids.to_vec(),
        confirmation_source,
    }
}

fn compose_child_stop_reason(reason: &str, diff: &FollowUpDiff) -> String {
    if diff.out_of_target_files.is_empty() {
        return append_changed_files(reason, diff);
    }
    format!("{}; {reason}", out_of_target_message(diff))
}

struct PinnedCheckRun {
    confirmed: bool,
    results: Vec<CheckResult>,
    failure_reason: Option<String>,
    excluded_locations: Vec<String>,
}

struct PinnedCheckInputs<'a> {
    workspace: &'a Path,
    baseline: &'a FollowUpBaseline,
    pinned: &'a PinnedContractChecks,
    pre_entries: &'a BTreeMap<String, SnapshotEntry>,
    limits: SnapshotLimits,
    inspection_incomplete: &'a mut bool,
    acceptance_ok: bool,
    force_unconfirmed_failure: bool,
    pinned_acceptance: Option<&'a BTreeMap<String, SnapshotEntry>>,
}

fn run_pinned_checks(inputs: PinnedCheckInputs<'_>) -> PinnedCheckRun {
    let PinnedCheckInputs {
        workspace,
        baseline,
        pinned,
        pre_entries,
        limits,
        inspection_incomplete,
        acceptance_ok,
        force_unconfirmed_failure,
        pinned_acceptance,
    } = inputs;
    if let Some(error) = pinned.pin_error.as_deref() {
        return PinnedCheckRun {
            confirmed: false,
            results: vec![CheckResult {
                id: "pinned_contract".to_string(),
                result: "could not confirm".to_string(),
            }],
            failure_reason: Some(format!("could not confirm: {error}")),
            excluded_locations: Vec::new(),
        };
    }
    if force_unconfirmed_failure {
        return PinnedCheckRun {
            confirmed: false,
            results: vec![
                CheckResult {
                    id: "child_last_acceptance".to_string(),
                    result: "not run".to_string(),
                },
                CheckResult {
                    id: "workspace_after_check".to_string(),
                    result: "not run".to_string(),
                },
            ],
            failure_reason: Some(ACCEPTANCE_SNAPSHOT_MISMATCH_REASON.to_string()),
            excluded_locations: Vec::new(),
        };
    }
    if pinned.contract_absent && pinned.contract.is_none() {
        if let Some(pinned_entries) = pinned_acceptance
            && pre_entries != pinned_entries
        {
            return PinnedCheckRun {
                confirmed: false,
                results: vec![
                    CheckResult {
                        id: "child_last_acceptance".to_string(),
                        result: "not run".to_string(),
                    },
                    CheckResult {
                        id: "workspace_after_check".to_string(),
                        result: "not run".to_string(),
                    },
                ],
                failure_reason: Some(ACCEPTANCE_SNAPSHOT_MISMATCH_REASON.to_string()),
                excluded_locations: Vec::new(),
            };
        }
        if !acceptance_ok {
            return PinnedCheckRun {
                confirmed: false,
                results: vec![
                    CheckResult {
                        id: "child_last_acceptance".to_string(),
                        result: "not run".to_string(),
                    },
                    CheckResult {
                        id: "workspace_after_check".to_string(),
                        result: "not run".to_string(),
                    },
                ],
                failure_reason: None,
                excluded_locations: Vec::new(),
            };
        }
        return match capture_against_baseline(workspace, baseline, limits) {
            Ok(post) => {
                let mut results = Vec::new();
                let failure_reason = if &post.entries != pre_entries {
                    let changed =
                        diff_snapshots(pre_entries, &post.entries, &FollowUpScope::any_file());
                    let message = format!(
                        "workspace changed between the child's acceptance and the verdict: {}",
                        changed.changed_files.join(", ")
                    );
                    results.push(CheckResult {
                        id: "child_last_acceptance".to_string(),
                        result: "failed".to_string(),
                    });
                    results.push(CheckResult {
                        id: "workspace_after_check".to_string(),
                        result: "failed".to_string(),
                    });
                    Some(message)
                } else {
                    results.push(CheckResult {
                        id: "child_last_acceptance".to_string(),
                        result: "passed".to_string(),
                    });
                    results.push(CheckResult {
                        id: "workspace_after_check".to_string(),
                        result: "passed".to_string(),
                    });
                    None
                };
                PinnedCheckRun {
                    confirmed: true,
                    results,
                    failure_reason,
                    excluded_locations: post.excluded_locations,
                }
            }
            Err(error) => {
                *inspection_incomplete = true;
                PinnedCheckRun {
                    confirmed: false,
                    results: vec![CheckResult {
                        id: "workspace_after_check".to_string(),
                        result: "could not confirm".to_string(),
                    }],
                    failure_reason: Some(format!("could not confirm: {error}")),
                    excluded_locations: Vec::new(),
                }
            }
        };
    }
    let Some(contract) = pinned.contract.as_ref() else {
        return PinnedCheckRun {
            confirmed: false,
            results: vec![CheckResult {
                id: "pinned_contract".to_string(),
                result: "could not confirm".to_string(),
            }],
            failure_reason: Some(
                "could not confirm: the previous verified completion contract was not pinned"
                    .to_string(),
            ),
            excluded_locations: Vec::new(),
        };
    };
    let mut results = Vec::new();
    for (path, expected) in &pinned.check_file_hashes {
        if let Err(error) = crate::tools::path_guard::validate_workspace_relative(path) {
            return PinnedCheckRun {
                confirmed: false,
                results: vec![CheckResult {
                    id: format!("check_file:{path}"),
                    result: "could not confirm".to_string(),
                }],
                failure_reason: Some(format!(
                    "could not confirm: pinned check path is invalid: {path}: {error}"
                )),
                excluded_locations: Vec::new(),
            };
        }
        match std::fs::read(workspace.join(path)) {
            Ok(bytes) if sha256_hex(&bytes).as_str() == expected.as_str() => {
                results.push(CheckResult {
                    id: format!("check_file:{path}"),
                    result: "passed".to_string(),
                })
            }
            Ok(_) => {
                results.push(CheckResult {
                    id: format!("check_file:{path}"),
                    result: "could not confirm".to_string(),
                });
                return PinnedCheckRun {
                    confirmed: false,
                    results,
                    failure_reason: Some(format!(
                        "could not confirm: check file changed since it was pinned: {path}"
                    )),
                    excluded_locations: Vec::new(),
                };
            }
            Err(error) => {
                results.push(CheckResult {
                    id: format!("check_file:{path}"),
                    result: "could not confirm".to_string(),
                });
                return PinnedCheckRun {
                    confirmed: false,
                    results,
                    failure_reason: Some(format!(
                        "could not confirm: check file is unavailable: {path}: {error}"
                    )),
                    excluded_locations: Vec::new(),
                };
            }
        }
    }
    let goal = contract.goal.as_deref().unwrap_or("");
    let (report, observations) = contract.verify_with_goal_observed_with_setup_authority(
        workspace,
        goal,
        NodeDependencySetupAuthority::None,
        false,
    );
    results.extend(check_results_for_report(
        contract,
        pinned,
        &report,
        &observations,
    ));
    let mut failure_reason = if report.is_pass() {
        None
    } else {
        Some(format!(
            "pinned completion contract checks failed: {}",
            report.primary_reason()
        ))
    };
    let excluded_locations = match capture_against_baseline(workspace, baseline, limits) {
        Ok(post) => {
            if &post.entries != pre_entries {
                let changed =
                    diff_snapshots(pre_entries, &post.entries, &FollowUpScope::any_file());
                let message = format!(
                    "workspace changed while running the pinned checks: {}",
                    changed.changed_files.join(", ")
                );
                results.push(CheckResult {
                    id: "workspace_after_check".to_string(),
                    result: "failed".to_string(),
                });
                failure_reason = Some(match failure_reason {
                    Some(existing) => format!("{existing}; {message}"),
                    None => message,
                });
            } else {
                results.push(CheckResult {
                    id: "workspace_after_check".to_string(),
                    result: "passed".to_string(),
                });
            }
            post.excluded_locations
        }
        Err(error) => {
            *inspection_incomplete = true;
            results.push(CheckResult {
                id: "workspace_after_check".to_string(),
                result: "could not confirm".to_string(),
            });
            let message = format!("could not confirm: {error}");
            failure_reason = Some(match failure_reason {
                Some(existing) => format!("{existing}; {message}"),
                None => message,
            });
            return PinnedCheckRun {
                confirmed: false,
                results,
                failure_reason,
                excluded_locations: Vec::new(),
            };
        }
    };
    PinnedCheckRun {
        confirmed: true,
        results,
        failure_reason,
        excluded_locations,
    }
}

fn check_results_for_report(
    contract: &CompletionContract,
    pinned: &PinnedContractChecks,
    report: &VerificationReport,
    observations: &[BuildVerifierLifecycleObservation],
) -> Vec<CheckResult> {
    let mut results = Vec::new();
    let deliverables = pinned
        .deliverables
        .iter()
        .cloned()
        .chain(contract.required_paths.iter().cloned())
        .collect::<BTreeSet<_>>();
    for path in deliverables {
        let result = if report.missing_paths.contains(&path) {
            "failed"
        } else {
            "passed"
        };
        results.push(CheckResult {
            id: format!("path:{path}"),
            result: result.to_string(),
        });
    }
    for command in &contract.verify_commands {
        let observation = observations
            .iter()
            .find(|observation| observation.requirement.command.as_str() == command.as_str());
        let not_run = observation.is_some_and(|observation| {
            matches!(
                observation.final_status,
                BuildVerifierStatus::DependencyMissing
                    | BuildVerifierStatus::PolicyRejected
                    | BuildVerifierStatus::Blocked
            )
        }) || report
            .dependency_missing
            .iter()
            .any(|reason| reason.as_str() == command.as_str());
        let failed = !not_run
            && (report
                .command_failures
                .iter()
                .any(|failure| failure.command.as_str() == command.as_str())
                || report
                    .verifier_command_false_negatives
                    .iter()
                    .any(|failure| failure.command.as_str() == command.as_str())
                || observation.is_some_and(|observation| {
                    observation.final_status == BuildVerifierStatus::Failed
                }));
        results.push(CheckResult {
            id: format!("verify:{command}"),
            result: if failed {
                "failed"
            } else if not_run {
                "not run"
            } else {
                "passed"
            }
            .to_string(),
        });
    }
    if let Some(profile) = contract.profile.as_deref() {
        let failed = !report.profile_failures.is_empty()
            || !report.compile_errors.is_empty()
            || !report.python_tracebacks.is_empty()
            || !report.verifier_command_false_negatives.is_empty();
        let not_run = !failed && !report.dependency_missing.is_empty();
        results.push(CheckResult {
            id: format!("profile:{profile}"),
            result: if failed {
                "failed"
            } else if not_run {
                "not run"
            } else {
                "passed"
            }
            .to_string(),
        });
    }
    if !report.dependency_missing.is_empty() {
        results.push(CheckResult {
            id: "dependencies".to_string(),
            result: "failed".to_string(),
        });
    }
    if !report.is_pass() && results.iter().all(|item| item.result == "passed") {
        results.push(CheckResult {
            id: "verification_report".to_string(),
            result: "failed".to_string(),
        });
    }
    results
}

pub fn emit_host_verdict(
    events_path: &Path,
    directive_hash: &str,
    directive_round: u32,
    directive_target_run_id: &str,
    scope: &FollowUpScope,
    verdict: &HostVerdict,
) -> anyhow::Result<()> {
    crate::eval_events::append_event_failsafe(
        Some(events_path),
        json!({
            "event": host_verdict_event_name(),
            "directive_hash": directive_hash,
            "directive_round": directive_round,
            "directive_target_run_id": directive_target_run_id,
            "ok": verdict.passed,
            "verdict": if verdict.passed { "passed" } else { "failed" },
            "confirmed": verdict.confirmed,
            "inspection_incomplete": verdict.inspection_incomplete,
            "stop_reason": verdict.stop_reason,
            "changed_files": verdict.diff.changed_files,
            "changed_file_count": verdict.diff.changed_file_count,
            "changes": verdict.diff.changes,
            "out_of_target_files": verdict.diff.out_of_target_files,
            "out_of_target_count": verdict.diff.out_of_target_count,
            "excluded_locations": verdict.excluded_locations,
            "excluded_location_count": verdict.excluded_locations.len(),
            "permission": scope.permission.as_str(),
            "targets": scope.targets,
            "check_results": verdict.check_results,
            "frozen_check_ids": verdict.frozen_check_ids,
            "confirmation_source": verdict.confirmation_source,
        }),
    )
}

pub fn pending_child_failure_reason(events_path: Option<&Path>) -> Option<String> {
    let path = events_path?;
    let events = read_follow_up_events(path).ok()?;
    let marker_index = current_follow_up_marker(&events)?;
    let marker = &events[marker_index];
    if !marker_is_host_follow_up(marker) {
        return None;
    }
    let (interval_end, _) = follow_up_interval_end(&events, marker_index);
    let stop = events[marker_index + 1..interval_end]
        .iter()
        .rev()
        .find(|event| string(event, "event") == Some("tui_command_stop"))?;
    let failed = stop.get("ok").and_then(Value::as_bool) == Some(false)
        || matches!(
            string(stop, "status"),
            Some("failed" | "interrupted" | "aborted" | "incomplete" | "partial")
        );
    if !failed {
        return None;
    }
    string(stop, "stop_reason")
        .or_else(|| string(stop, "primary_reason"))
        .map(str::to_string)
}

pub fn read_follow_up_events(path: &Path) -> anyhow::Result<Vec<Value>> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        anyhow::anyhow!("could not confirm: follow-up event stream is unreadable: {error}")
    })?;
    let mut events = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let value = serde_json::from_str::<Value>(line).map_err(|error| {
            anyhow::anyhow!(
                "could not confirm: follow-up event stream is unreadable at line {}: {error}",
                index + 1
            )
        })?;
        events.push(value);
    }
    Ok(events)
}

pub fn project_follow_up_from_path(path: Option<&Path>) -> Option<FollowUpProjection> {
    let path = path?;
    match read_follow_up_events(path) {
        Ok(events) => project_follow_up(&events),
        Err(error) => Some(incomplete_projection(error.to_string())),
    }
}

fn incomplete_projection(reason: String) -> FollowUpProjection {
    FollowUpProjection {
        state: FollowUpVerdictState::Failed,
        directive_hash: String::new(),
        directive_round: 0,
        directive_target_run_id: String::new(),
        changed_files: Vec::new(),
        changed_file_count: 0,
        changes: Vec::new(),
        out_of_target_files: Vec::new(),
        out_of_target_count: 0,
        excluded_locations: Vec::new(),
        check_results: vec![CheckResult {
            id: "event_stream".to_string(),
            result: "could not confirm".to_string(),
        }],
        permission: FollowUpPermission::AnyFile,
        targets: Vec::new(),
        stop_reason: Some(reason),
        confirmed: false,
        inspection_incomplete: true,
        child_succeeded: false,
        later_run_started: false,
        later_run_running: false,
        plan_workspace_path: None,
        confirmation_source: None,
    }
}

pub fn project_follow_up(events: &[Value]) -> Option<FollowUpProjection> {
    let marker_index = current_follow_up_marker(events)?;
    let marker = &events[marker_index];
    if !marker_is_host_follow_up(marker) {
        return None;
    }
    let Some((directive_hash, directive_round, directive_target_run_id)) = marker_identity(marker)
    else {
        return Some(incomplete_projection(
            "could not confirm: follow-up marker identity is incomplete".to_string(),
        ));
    };
    let (interval_end, later_run_started) = follow_up_interval_end(events, marker_index);
    let later_run_running =
        later_run_started && later_run_is_running(&events[interval_end..events.len()]);
    let slice = &events[marker_index + 1..interval_end];
    let segment = follow_up_segment(
        slice,
        &directive_hash,
        directive_round,
        &directive_target_run_id,
    );
    let child_stop = segment.child_stop;
    let full_slice = &events[marker_index + 1..];
    let matches_identity = |event: &Value| {
        string(event, "directive_hash") == Some(directive_hash.as_str())
            && event.get("directive_round").and_then(Value::as_u64) == Some(directive_round)
            && string(event, "directive_target_run_id") == Some(directive_target_run_id.as_str())
    };
    let verdict_event = full_slice.iter().rev().find(|event| {
        string(event, "event") == Some(host_verdict_event_name()) && matches_identity(event)
    });
    let end_event = full_slice.iter().rev().find(|event| {
        string(event, "event") == Some("human_directive_continuation_stopped")
            && matches_identity(event)
    });
    let child_outcome_event = full_slice.iter().rev().find(|event| {
        string(event, "event") == Some("follow_up_child_outcome") && matches_identity(event)
    });
    let mut state = follow_up_state(child_stop, verdict_event, end_event);
    if state == FollowUpVerdictState::Running && child_outcome_event.is_some() {
        state = FollowUpVerdictState::Pending;
    }
    if later_run_running {
        state = FollowUpVerdictState::Running;
    }
    let child_succeeded = child_stop.is_some_and(is_full_stop);
    let verdict_passed = verdict_event.is_some_and(|event| {
        event.get("ok").and_then(Value::as_bool) == Some(true)
            && string(event, "verdict") == Some("passed")
    });
    let end_ok = end_event.and_then(|event| event.get("ok").and_then(Value::as_bool));
    let plan_workspace_path = string(marker, "continuation_plan_path").map(str::to_string);
    let marker_permission = match string(marker, "follow_up_permission") {
        Some("only_these_files") => FollowUpPermission::OnlyTheseFiles,
        _ => FollowUpPermission::AnyFile,
    };
    let marker_targets = string_list(marker.get("follow_up_targets"));
    let mut projection = FollowUpProjection {
        state,
        directive_hash,
        directive_round: directive_round as u32,
        directive_target_run_id,
        changed_files: Vec::new(),
        changed_file_count: 0,
        changes: Vec::new(),
        out_of_target_files: Vec::new(),
        out_of_target_count: 0,
        excluded_locations: Vec::new(),
        check_results: Vec::new(),
        permission: marker_permission,
        targets: marker_targets,
        stop_reason: None,
        confirmed: false,
        inspection_incomplete: false,
        child_succeeded,
        later_run_started,
        later_run_running,
        plan_workspace_path,
        confirmation_source: None,
    };
    if let Some(verdict) = verdict_event {
        projection.changed_files = string_list(verdict.get("changed_files"));
        projection.changed_file_count = verdict
            .get("changed_file_count")
            .and_then(Value::as_u64)
            .map(|value| value as usize)
            .unwrap_or(projection.changed_files.len());
        projection.changes = verdict
            .get("changes")
            .and_then(|value| serde_json::from_value::<Vec<FollowUpChange>>(value.clone()).ok())
            .unwrap_or_default();
        projection.out_of_target_files = string_list(verdict.get("out_of_target_files"));
        projection.out_of_target_count = verdict
            .get("out_of_target_count")
            .and_then(Value::as_u64)
            .map(|value| value as usize)
            .unwrap_or(projection.out_of_target_files.len());
        projection.excluded_locations = string_list(verdict.get("excluded_locations"));
        projection.check_results = verdict
            .get("check_results")
            .and_then(|value| serde_json::from_value::<Vec<CheckResult>>(value.clone()).ok())
            .unwrap_or_default();
        projection.permission = match string(verdict, "permission") {
            Some("only_these_files") => FollowUpPermission::OnlyTheseFiles,
            _ => FollowUpPermission::AnyFile,
        };
        projection.targets = string_list(verdict.get("targets"));
        projection.stop_reason = string(verdict, "stop_reason").map(str::to_string);
        projection.confirmed = verdict
            .get("confirmed")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        projection.inspection_incomplete = verdict
            .get("inspection_incomplete")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        projection.confirmation_source = string(verdict, "confirmation_source").map(str::to_string);
    } else if let Some(stop) = child_stop {
        projection.stop_reason = string(stop, "stop_reason").map(str::to_string);
    }
    let end_stop = end_event
        .and_then(|event| string(event, "stop_reason"))
        .map(str::to_string);
    if state == FollowUpVerdictState::Failed {
        match (verdict_event.is_some(), end_stop) {
            (true, Some(reason)) if !verdict_passed || end_ok != Some(true) => {
                projection.stop_reason = Some(reason);
            }
            (false, Some(reason)) => projection.stop_reason = Some(reason),
            _ => {}
        }
    }
    if projection.stop_reason.is_none() && state == FollowUpVerdictState::Failed {
        projection.stop_reason =
            Some("could not confirm: follow-up records are incomplete".to_string());
    }
    if later_run_running {
        projection.stop_reason = None;
    } else if later_run_started && state != FollowUpVerdictState::Passed {
        let base = projection
            .stop_reason
            .take()
            .unwrap_or_else(|| "the follow-up host verdict is not successful".to_string());
        projection.stop_reason = Some(format!("follow-up confirmation still pending: {base}"));
    }
    Some(projection)
}

fn later_run_is_running(events: &[Value]) -> bool {
    let mut running = false;
    for event in events {
        match string(event, "event") {
            Some("run_start" | "tui_command_start" | "human_directive_continuation_started") => {
                running = true;
            }
            Some("tui_command_stop" | "gui_trial_stop_completed" | "run_stop") => {
                running = false;
            }
            _ => {}
        }
    }
    running
}

pub fn unresolved_follow_up(events: &[Value]) -> Option<FollowUpProjection> {
    let projection = project_follow_up(events)?;
    if matches!(
        projection.state,
        FollowUpVerdictState::Pending | FollowUpVerdictState::Failed
    ) && !projection.directive_hash.is_empty()
    {
        Some(projection)
    } else {
        None
    }
}

pub fn continuing_follow_up(events: &[Value]) -> Option<FollowUpProjection> {
    unresolved_follow_up(events)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckAgainError {
    NotCheckable,
    RecordsUnavailable,
}

impl CheckAgainError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotCheckable => "trial_follow_up_not_checkable",
            Self::RecordsUnavailable => "trial_follow_up_records_unavailable",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::NotCheckable => "the latest follow-up has no unresolved host verdict to check",
            Self::RecordsUnavailable => {
                "the pinned checks or snapshot for the last confirmed success are unavailable"
            }
        }
    }
}

pub struct CheckAgainRecords {
    pub state_root: PathBuf,
    pub projection: FollowUpProjection,
    pub baseline: FollowUpBaseline,
    pub pinned: PinnedContractChecks,
    pub check_ids: Vec<String>,
    pub freeze_hash: String,
    pub child_outcome: Option<RecordedChildOutcome>,
    pub acceptance_snapshot: Option<FollowUpAcceptanceSnapshot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordedChildOutcome {
    pub ok: bool,
    pub verification_ok: bool,
}

pub fn load_check_again_records(
    state_root: &Path,
    workspace: &Path,
    events_path: &Path,
) -> Result<CheckAgainRecords, CheckAgainError> {
    let events =
        read_follow_up_events(events_path).map_err(|_| CheckAgainError::RecordsUnavailable)?;
    let projection = project_follow_up(&events).ok_or(CheckAgainError::NotCheckable)?;
    if !matches!(
        projection.state,
        FollowUpVerdictState::Running
            | FollowUpVerdictState::Pending
            | FollowUpVerdictState::Failed
    ) || projection.directive_hash.is_empty()
    {
        return Err(CheckAgainError::NotCheckable);
    }
    let baseline = load_baseline(state_root, &projection.directive_hash)
        .map_err(|_| CheckAgainError::RecordsUnavailable)?;
    validate_baseline_for_continuation(
        &baseline,
        &projection.directive_hash,
        projection.directive_round,
        &projection.directive_target_run_id,
    )
    .map_err(|_| CheckAgainError::RecordsUnavailable)?;
    let freeze_hash = crate::tui::boundary_shell::directive::regression_freeze_hash_for(
        &state_root.join("boundary-directive-runs"),
        &projection.directive_hash,
    )
    .map_err(|_| CheckAgainError::RecordsUnavailable)?
    .or_else(|| freeze_hash_from_plan(workspace, projection.plan_workspace_path.as_deref()))
    .ok_or(CheckAgainError::RecordsUnavailable)?;
    let freeze = crate::tui::boundary_shell::directive_regression::load_freeze(
        &state_root.join("boundary-regression-freezes"),
        &freeze_hash,
    )
    .map_err(|_| CheckAgainError::RecordsUnavailable)?;
    freeze
        .validate()
        .map_err(|_| CheckAgainError::RecordsUnavailable)?;
    if freeze.artifact().target_run_id != projection.directive_target_run_id {
        return Err(CheckAgainError::RecordsUnavailable);
    }
    let pinned = freeze.artifact().pinned.clone();
    if pinned.pin_error.is_none() && pinned.contract.is_none() && !pinned.contract_absent {
        return Err(CheckAgainError::RecordsUnavailable);
    }
    let child_outcome = events
        .iter()
        .rev()
        .find(|event| {
            string(event, "event") == Some("follow_up_child_outcome")
                && string(event, "directive_hash") == Some(projection.directive_hash.as_str())
                && event.get("directive_round").and_then(Value::as_u64)
                    == Some(u64::from(projection.directive_round))
                && string(event, "directive_target_run_id")
                    == Some(projection.directive_target_run_id.as_str())
        })
        .map(|event| RecordedChildOutcome {
            ok: event.get("ok").and_then(Value::as_bool) == Some(true),
            verification_ok: event.get("verification_ok").and_then(Value::as_bool) == Some(true),
        });
    let acceptance_snapshot = if pinned.contract_absent && pinned.contract.is_none() {
        load_acceptance_snapshot(
            state_root,
            &projection.directive_hash,
            projection.directive_round,
            &projection.directive_target_run_id,
        )
        .map_err(|_| CheckAgainError::RecordsUnavailable)?
    } else {
        None
    };
    Ok(CheckAgainRecords {
        state_root: state_root.to_path_buf(),
        projection,
        baseline,
        pinned,
        check_ids: freeze.artifact().check_ids.clone(),
        freeze_hash,
        child_outcome,
        acceptance_snapshot,
    })
}

fn freeze_hash_from_plan(workspace: &Path, plan_relative: Option<&str>) -> Option<String> {
    let plan_relative = plan_relative?;
    let plan = crate::tools::path_guard::resolve_existing(workspace, plan_relative).ok()?;
    let text = std::fs::read_to_string(plan).ok()?;
    for line in text.lines() {
        if let Some(rest) = line.trim().strip_prefix("regression_freeze_hash:") {
            let value = rest.trim().trim_matches('"').trim_matches('\'');
            if value.starts_with("sha256:") && value.len() == 71 {
                return Some(value.to_string());
            }
        }
    }
    None
}

pub fn run_check_again(
    workspace: &Path,
    events_path: &Path,
    records: &CheckAgainRecords,
    limits: SnapshotLimits,
) -> anyhow::Result<HostVerdict> {
    let acceptance_snapshot_missing = records.pinned.contract_absent
        && records.pinned.contract.is_none()
        && records.acceptance_snapshot.is_none();
    let child_evidence_ok = match &records.child_outcome {
        Some(outcome) => {
            outcome.ok && outcome.verification_ok && records.projection.child_succeeded
        }
        None => {
            records.pinned.contract_absent
                && records.pinned.contract.is_none()
                && records.acceptance_snapshot.is_some()
                && records.projection.child_succeeded
        }
    };
    let force_unconfirmed_failure =
        !child_evidence_ok || acceptance_snapshot_missing || records.pinned.pin_error.is_some();
    let verdict = evaluate_host_verdict_inner(
        workspace,
        &records.baseline,
        &records.pinned,
        HostChildOutcome {
            ok: true,
            output: None,
            error: None,
            stop_reason: None,
            verification: Ok(()),
        },
        &records.check_ids,
        limits,
        None,
        records
            .acceptance_snapshot
            .as_ref()
            .map(|snapshot| &snapshot.entries),
        force_unconfirmed_failure,
    );
    emit_host_verdict(
        events_path,
        &records.projection.directive_hash,
        records.projection.directive_round,
        &records.projection.directive_target_run_id,
        &records.baseline.scope,
        &verdict,
    )?;
    super::ensure_run_metadata_for_check_again(
        &records.state_root.join("boundary-directive-runs"),
        &records.projection.directive_hash,
        records.projection.directive_round,
        &records.projection.directive_target_run_id,
        records
            .projection
            .plan_workspace_path
            .as_deref()
            .unwrap_or_default(),
        &records.freeze_hash,
        &records.check_ids,
        verdict.passed,
    )?;
    let sessions_root = records.state_root.join("boundary-sessions");
    if sessions_root.is_dir() {
        crate::tui::boundary_shell::directive_session::record_check_again_result(
            &sessions_root,
            &records.projection.directive_target_run_id,
            records.projection.directive_round,
            if verdict.passed { "passed" } else { "failed" },
            &verdict.stop_reason,
            events_path,
            Some(workspace),
        )?;
    }
    crate::eval_events::append_event_failsafe(
        Some(events_path),
        json!({
            "event": "human_directive_continuation_stopped",
            "directive_hash": records.projection.directive_hash,
            "directive_round": records.projection.directive_round,
            "directive_target_run_id": records.projection.directive_target_run_id,
            "stop_reason": verdict.stop_reason,
            "ok": verdict.passed,
        }),
    )?;
    Ok(verdict)
}

fn marker_identity(marker: &Value) -> Option<(String, u64, String)> {
    if marker.get("host_verdict_required").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let hash = string(marker, "directive_hash")?.to_string();
    let round = marker.get("directive_round")?.as_u64()?;
    let run = string(marker, "directive_target_run_id")
        .filter(|value| !value.is_empty())?
        .to_string();
    Some((hash, round, run))
}

fn marker_is_host_follow_up(marker: &Value) -> bool {
    string(marker, "event") == Some("human_directive_continuation_started")
        && marker.get("host_verdict_required").and_then(Value::as_bool) == Some(true)
}

struct FollowUpSegment<'a> {
    state: FollowUpVerdictState,
    child_stop: Option<&'a Value>,
}

fn follow_up_state(
    child_stop: Option<&Value>,
    verdict: Option<&Value>,
    end: Option<&Value>,
) -> FollowUpVerdictState {
    let verdict_passed = verdict.is_some_and(|event| {
        event.get("ok").and_then(Value::as_bool) == Some(true)
            && string(event, "verdict") == Some("passed")
    });
    let end_ok = end.and_then(|event| event.get("ok").and_then(Value::as_bool));
    match (child_stop, verdict, end) {
        (None, None, None) => FollowUpVerdictState::Running,
        (None, None, Some(_)) => {
            if end_ok == Some(true) {
                FollowUpVerdictState::Pending
            } else {
                FollowUpVerdictState::Failed
            }
        }
        (Some(_), None, None) => FollowUpVerdictState::Pending,
        (Some(_), None, Some(_)) => {
            if end_ok == Some(true) {
                FollowUpVerdictState::Pending
            } else {
                FollowUpVerdictState::Failed
            }
        }
        (_, Some(_), None) => {
            if verdict_passed {
                FollowUpVerdictState::Pending
            } else {
                FollowUpVerdictState::Failed
            }
        }
        (child_stop, Some(_), Some(_)) => {
            if verdict_passed && end_ok == Some(true) && child_stop.is_some_and(is_full_stop) {
                FollowUpVerdictState::Passed
            } else {
                FollowUpVerdictState::Failed
            }
        }
    }
}

fn follow_up_segment<'a>(
    slice: &'a [Value],
    hash: &str,
    round: u64,
    run: &str,
) -> FollowUpSegment<'a> {
    let child_stop = slice
        .iter()
        .rev()
        .find(|event| string(event, "event") == Some("tui_command_stop"));
    let matches_identity = |event: &Value| {
        string(event, "directive_hash") == Some(hash)
            && event.get("directive_round").and_then(Value::as_u64) == Some(round)
            && string(event, "directive_target_run_id") == Some(run)
    };
    let verdict = slice.iter().rev().find(|event| {
        string(event, "event") == Some(host_verdict_event_name()) && matches_identity(event)
    });
    let end = slice.iter().rev().find(|event| {
        string(event, "event") == Some("human_directive_continuation_stopped")
            && matches_identity(event)
    });
    let state = follow_up_state(child_stop, verdict, end);
    FollowUpSegment { state, child_stop }
}

fn follow_up_interval_end(events: &[Value], marker_index: usize) -> (usize, bool) {
    let mut terminal = false;
    for (index, event) in events.iter().enumerate().skip(marker_index + 1) {
        let name = string(event, "event");
        if terminal
            && matches!(
                name,
                Some("run_start" | "tui_command_start" | "human_directive_continuation_started")
            )
        {
            return (index, true);
        }
        if matches!(
            name,
            Some("tui_command_stop" | "gui_trial_stop_completed" | "run_stop")
        ) {
            terminal = true;
        }
    }
    (events.len(), false)
}

fn follow_up_succeeded_before(events: &[Value], marker_index: usize, end_index: usize) -> bool {
    let Some((hash, round, run)) = marker_identity(&events[marker_index]) else {
        return false;
    };
    follow_up_segment(&events[marker_index + 1..end_index], &hash, round, &run).state
        == FollowUpVerdictState::Passed
}

fn current_follow_up_marker(events: &[Value]) -> Option<usize> {
    let mut marker = None;
    let mut terminal_since_marker = false;
    for (index, event) in events.iter().enumerate() {
        let name = string(event, "event");
        if name == Some("human_directive_continuation_started") {
            if marker_is_host_follow_up(event) {
                marker = Some(index);
                terminal_since_marker = false;
            } else if let Some(current) = marker {
                if !marker_is_host_follow_up(&events[current])
                    || follow_up_succeeded_before(events, current, index)
                {
                    marker = Some(index);
                    terminal_since_marker = false;
                }
            } else {
                marker = Some(index);
                terminal_since_marker = false;
            }
            continue;
        }
        if matches!(name, Some("run_start" | "tui_command_start"))
            && marker.is_some()
            && terminal_since_marker
        {
            let current = marker.expect("checked marker");
            if !marker_is_host_follow_up(&events[current])
                || follow_up_succeeded_before(events, current, index)
            {
                marker = None;
                terminal_since_marker = false;
            }
            continue;
        }
        if marker.is_some()
            && matches!(
                name,
                Some("tui_command_stop" | "gui_trial_stop_completed" | "run_stop")
            )
        {
            terminal_since_marker = true;
        }
    }
    marker
}

fn is_full_stop(event: &Value) -> bool {
    event.get("ok").and_then(Value::as_bool) == Some(true)
        && string(event, "status") == Some("completed")
        && string(event, "assurance_level") == Some("full")
        && matches!(
            string(event, "final_acceptance_status"),
            Some("full" | "full_success" | "completed")
        )
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn string<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

pub fn validate_baseline_for_continuation(
    baseline: &FollowUpBaseline,
    directive_hash: &str,
    directive_round: u32,
    target_run_id: &str,
) -> anyhow::Result<()> {
    if baseline.directive_hash != directive_hash
        || baseline.directive_round != directive_round
        || baseline.directive_target_run_id != target_run_id
    {
        bail!("follow-up baseline does not match the confirmed continuation");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_verdict_projection_requires_verdict_and_end_records() {
        let marker = json!({
            "event": "human_directive_continuation_started",
            "directive_hash": "sha256:abc",
            "directive_round": 1,
            "directive_target_run_id": "run-001",
            "host_verdict_required": true,
        });
        let child_full = json!({
            "event": "tui_command_stop",
            "ok": true,
            "status": "completed",
            "assurance_level": "full",
            "final_acceptance_status": "full_success",
            "effective_profile": "python-cli",
        });
        let end_ok = json!({
            "event": "human_directive_continuation_stopped",
            "directive_hash": "sha256:abc",
            "directive_round": 1,
            "directive_target_run_id": "run-001",
            "ok": true,
        });
        let verdict = json!({
            "event": "follow_up_host_verdict",
            "directive_hash": "sha256:abc",
            "directive_round": 1,
            "directive_target_run_id": "run-001",
            "ok": true,
            "verdict": "passed",
            "confirmed": true,
            "inspection_incomplete": false,
            "stop_reason": "completed",
            "changed_files": ["README.md"],
            "changed_file_count": 1,
            "changes": [{"path": "README.md", "change": "modified"}],
            "out_of_target_files": [],
            "out_of_target_count": 0,
            "excluded_locations": [],
            "permission": "any_file",
            "targets": [],
            "check_results": [{"id": "verify:python3 check.py", "result": "passed"}],
            "frozen_check_ids": ["C1"],
        });
        let running = vec![marker.clone()];
        assert_eq!(
            project_follow_up(&running).unwrap().state,
            FollowUpVerdictState::Running
        );
        let pending = vec![marker.clone(), child_full.clone()];
        assert_eq!(
            project_follow_up(&pending).unwrap().state,
            FollowUpVerdictState::Pending
        );
        let missing_end = vec![marker.clone(), child_full.clone(), verdict.clone()];
        assert_eq!(
            project_follow_up(&missing_end).unwrap().state,
            FollowUpVerdictState::Pending
        );
        let passed = vec![
            marker.clone(),
            child_full.clone(),
            verdict.clone(),
            end_ok.clone(),
        ];
        let projection = project_follow_up(&passed).unwrap();
        assert_eq!(projection.state, FollowUpVerdictState::Passed);
        assert_eq!(projection.changed_files, vec!["README.md".to_string()]);
        assert_eq!(projection.changed_file_count, 1);
        assert_eq!(projection.check_results[0].id, "verify:python3 check.py");

        let missing_child = vec![marker.clone(), verdict.clone(), end_ok.clone()];
        assert_eq!(
            project_follow_up(&missing_child).unwrap().state,
            FollowUpVerdictState::Failed
        );
        let failed_end = json!({
            "event": "human_directive_continuation_stopped",
            "directive_hash": "sha256:abc",
            "directive_round": 1,
            "directive_target_run_id": "run-001",
            "ok": false,
        });
        let failed = vec![
            marker.clone(),
            child_full.clone(),
            verdict.clone(),
            failed_end,
        ];
        assert_eq!(
            project_follow_up(&failed).unwrap().state,
            FollowUpVerdictState::Failed
        );
        let missing_run_id = json!({
            "event": "human_directive_continuation_started",
            "directive_hash": "sha256:abc",
            "directive_round": 1,
            "host_verdict_required": true,
        });
        assert_eq!(
            project_follow_up(&[missing_run_id, child_full])
                .unwrap()
                .state,
            FollowUpVerdictState::Failed
        );
    }

    #[test]
    fn malformed_event_stream_is_not_success() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("events.jsonl");
        std::fs::write(
            &path,
            "{\"event\":\"human_directive_continuation_started\",\"directive_hash\":\"sha256:abc\",\"directive_round\":1,\"directive_target_run_id\":\"run-001\",\"host_verdict_required\":true}\n{broken\n",
        )
        .unwrap();
        let projection = project_follow_up_from_path(Some(&path)).unwrap();
        assert_eq!(projection.state, FollowUpVerdictState::Failed);
        assert!(projection.inspection_incomplete);
        assert!(
            projection
                .stop_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("could not confirm")),
            "{projection:?}"
        );
    }

    #[test]
    fn host_check_failure_is_recorded_per_item() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::create_dir_all(root.join(".commandagent")).unwrap();
        std::fs::write(root.join("README.md"), "doc\n").unwrap();
        std::fs::write(root.join("verify_check.py"), "raise SystemExit(1)\n").unwrap();
        let contract_path = ".commandagent/contract.json";
        std::fs::write(
            root.join(contract_path),
            json!({
                "required_paths": ["README.md"],
                "verify_commands": ["python3 verify_check.py"],
                "goal": "fixture"
            })
            .to_string(),
        )
        .unwrap();
        let contract: CompletionContract =
            serde_json::from_str(&std::fs::read_to_string(root.join(contract_path)).unwrap())
                .unwrap();
        let contract = contract.validate(root).unwrap();
        let pinned = PinnedContractChecks {
            contract: Some(contract),
            contract_path: Some(contract_path.to_string()),
            contract_sha256: Some(sha256_hex(
                &std::fs::read(root.join(contract_path)).unwrap(),
            )),
            contract_absent: false,
            deliverables: vec!["README.md".to_string()],
            check_file_hashes: BTreeMap::from([(
                "verify_check.py".to_string(),
                sha256_hex(&std::fs::read(root.join("verify_check.py")).unwrap()),
            )]),
            pin_error: None,
        };
        let baseline = capture_baseline(
            root,
            &root.join("state"),
            &format!("sha256:{}", "d".repeat(64)),
            1,
            "run-001",
            FollowUpScope::any_file(),
            None,
        )
        .unwrap();
        let verdict = evaluate_host_verdict(
            root,
            &baseline,
            &pinned,
            HostChildOutcome {
                ok: true,
                output: Some("ok".to_string()),
                error: None,
                stop_reason: None,
                verification: Ok(()),
            },
            &["C1".to_string()],
            SnapshotLimits::default(),
        );
        assert!(!verdict.passed);
        assert!(verdict.confirmed);
        assert!(verdict.check_results.iter().any(|item| {
            item.id == "verify:python3 verify_check.py" && item.result == "failed"
        }));
        assert!(
            verdict
                .stop_reason
                .contains("pinned completion contract checks failed"),
            "{}",
            verdict.stop_reason
        );
    }

    #[test]
    fn pinned_check_file_change_is_not_success() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::create_dir_all(root.join(".commandagent")).unwrap();
        std::fs::write(root.join("README.md"), "doc\n").unwrap();
        std::fs::write(root.join("verify_check.py"), "print('ok')\n").unwrap();
        let contract_path = ".commandagent/contract.json";
        std::fs::write(
            root.join(contract_path),
            json!({
                "required_paths": ["README.md"],
                "verify_commands": ["python3 verify_check.py"],
                "goal": "fixture"
            })
            .to_string(),
        )
        .unwrap();
        let contract: CompletionContract =
            serde_json::from_str(&std::fs::read_to_string(root.join(contract_path)).unwrap())
                .unwrap();
        let contract = contract.validate(root).unwrap();
        let pinned = PinnedContractChecks {
            contract: Some(contract),
            contract_path: Some(contract_path.to_string()),
            contract_sha256: None,
            contract_absent: false,
            deliverables: vec!["README.md".to_string()],
            check_file_hashes: BTreeMap::from([(
                "verify_check.py".to_string(),
                "0000".to_string(),
            )]),
            pin_error: None,
        };
        let baseline = capture_baseline(
            root,
            &root.join("state"),
            &format!("sha256:{}", "e".repeat(64)),
            1,
            "run-001",
            FollowUpScope::any_file(),
            None,
        )
        .unwrap();
        let verdict = evaluate_host_verdict(
            root,
            &baseline,
            &pinned,
            HostChildOutcome {
                ok: true,
                output: Some("ok".to_string()),
                error: None,
                stop_reason: None,
                verification: Ok(()),
            },
            &[],
            SnapshotLimits::default(),
        );
        assert!(!verdict.passed);
        assert!(!verdict.confirmed);
        assert!(
            verdict
                .stop_reason
                .contains("check file changed since it was pinned"),
            "{}",
            verdict.stop_reason
        );
    }

    #[test]
    fn checks_that_did_not_run_are_not_passed() {
        let workspace = tempfile::tempdir().unwrap();
        let contract: CompletionContract = serde_json::from_str::<CompletionContract>(
            r#"{"required_paths":[],"verify_commands":["python3 verify_check.py"]}"#,
        )
        .unwrap()
        .validate(workspace.path())
        .unwrap();
        let pinned = PinnedContractChecks::default();
        let failed_run = check_results_for_report(
            &contract,
            &pinned,
            &VerificationReport::dependency_missing("python3 verify_check.py"),
            &[],
        );
        assert!(
            failed_run
                .iter()
                .any(|item| item.id == "verify:python3 verify_check.py"
                    && item.result == "not run"),
            "{failed_run:?}"
        );
        let passed_run =
            check_results_for_report(&contract, &pinned, &VerificationReport::pass(), &[]);
        assert!(
            passed_run.contains(&CheckResult {
                id: "verify:python3 verify_check.py".to_string(),
                result: "passed".to_string(),
            }),
            "{passed_run:?}"
        );
    }

    #[test]
    fn unresolved_follow_up_survives_later_runs_and_lists_changes() {
        let marker = json!({
            "event": "human_directive_continuation_started",
            "directive_hash": "sha256:abc",
            "directive_round": 1,
            "directive_target_run_id": "run-001",
            "host_verdict_required": true,
        });
        let child_full = json!({
            "event": "tui_command_stop",
            "ok": true,
            "status": "completed",
            "assurance_level": "full",
            "final_acceptance_status": "full_success",
            "effective_profile": "python-cli",
        });
        let failed_verdict = json!({
            "event": "follow_up_host_verdict",
            "directive_hash": "sha256:abc",
            "directive_round": 1,
            "directive_target_run_id": "run-001",
            "ok": false,
            "verdict": "failed",
            "stop_reason": "out.txt [out-of-target]",
            "changed_files": ["out.txt"],
            "changed_file_count": 1,
            "changes": [{"path": "out.txt", "change": "modified"}],
            "out_of_target_files": ["out.txt"],
            "out_of_target_count": 1,
            "excluded_locations": [],
            "permission": "only_these_files",
            "targets": ["README.md"],
            "check_results": [],
        });
        let failed_end = json!({
            "event": "human_directive_continuation_stopped",
            "directive_hash": "sha256:abc",
            "directive_round": 1,
            "directive_target_run_id": "run-001",
            "ok": false,
            "stop_reason": "out.txt [out-of-target]",
        });
        let later_success = vec![
            marker.clone(),
            child_full.clone(),
            failed_verdict.clone(),
            failed_end.clone(),
            json!({"event": "run_start"}),
            child_full.clone(),
        ];
        let projection = project_follow_up(&later_success).unwrap();
        assert_eq!(projection.state, FollowUpVerdictState::Failed);
        assert!(projection.later_run_started);
        assert!(projection.child_succeeded);
        assert_eq!(projection.changed_files, vec!["out.txt".to_string()]);
        assert!(
            projection
                .stop_reason
                .as_deref()
                .is_some_and(
                    |reason| reason.contains("follow-up confirmation still pending")
                        && reason.contains("out.txt")
                ),
            "{projection:?}"
        );
        assert!(continuing_follow_up(&later_success).is_some());

        let gate_four_later = vec![
            marker.clone(),
            child_full.clone(),
            failed_verdict.clone(),
            failed_end.clone(),
            json!({
                "event": "human_directive_continuation_started",
                "directive_hash": "sha256:def",
                "directive_round": 2,
                "directive_target_run_id": "run-001",
                "same_workspace": true,
            }),
            child_full.clone(),
        ];
        let projection = project_follow_up(&gate_four_later).unwrap();
        assert_eq!(projection.state, FollowUpVerdictState::Failed);
        assert_eq!(projection.changed_files, vec!["out.txt".to_string()]);
        assert!(
            projection
                .stop_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("follow-up confirmation still pending")),
            "{projection:?}"
        );

        let passed_verdict = json!({
            "event": "follow_up_host_verdict",
            "directive_hash": "sha256:abc",
            "directive_round": 1,
            "directive_target_run_id": "run-001",
            "ok": true,
            "verdict": "passed",
            "stop_reason": "completed",
            "changed_files": [],
            "changed_file_count": 0,
            "changes": [],
            "out_of_target_files": [],
            "out_of_target_count": 0,
            "excluded_locations": [],
            "permission": "any_file",
            "targets": [],
            "check_results": [],
        });
        let passed_end = json!({
            "event": "human_directive_continuation_stopped",
            "directive_hash": "sha256:abc",
            "directive_round": 1,
            "directive_target_run_id": "run-001",
            "ok": true,
        });
        let resolved_later = vec![
            marker,
            child_full.clone(),
            passed_verdict,
            passed_end,
            json!({"event": "run_start"}),
            child_full,
        ];
        assert!(project_follow_up(&resolved_later).is_none());
    }

    #[test]
    fn later_run_running_is_running_until_it_ends() {
        let marker = json!({
            "event": "human_directive_continuation_started",
            "directive_hash": "sha256:abc",
            "directive_round": 1,
            "directive_target_run_id": "run-001",
            "host_verdict_required": true,
        });
        let child_full = json!({
            "event": "tui_command_stop",
            "ok": true,
            "status": "completed",
            "assurance_level": "full",
            "final_acceptance_status": "full_success",
            "effective_profile": "python-cli",
        });
        let failed_verdict = json!({
            "event": "follow_up_host_verdict",
            "directive_hash": "sha256:abc",
            "directive_round": 1,
            "directive_target_run_id": "run-001",
            "ok": false,
            "verdict": "failed",
            "stop_reason": "out.txt [out-of-target]",
            "changed_files": ["out.txt"],
            "changed_file_count": 1,
            "changes": [{"path": "out.txt", "change": "modified"}],
            "out_of_target_files": ["out.txt"],
            "out_of_target_count": 1,
            "excluded_locations": [],
            "permission": "only_these_files",
            "targets": ["README.md"],
            "check_results": [],
        });
        let failed_end = json!({
            "event": "human_directive_continuation_stopped",
            "directive_hash": "sha256:abc",
            "directive_round": 1,
            "directive_target_run_id": "run-001",
            "ok": false,
            "stop_reason": "out.txt [out-of-target]",
        });
        let running = vec![
            marker.clone(),
            child_full.clone(),
            failed_verdict.clone(),
            failed_end.clone(),
            json!({"event": "run_start"}),
        ];
        let projection = project_follow_up(&running).unwrap();
        assert_eq!(projection.state, FollowUpVerdictState::Running);
        assert!(projection.later_run_running);
        assert!(projection.stop_reason.is_none(), "{projection:?}");

        let mut ended_failed = running;
        ended_failed.push(json!({
            "event": "tui_command_stop",
            "ok": false,
            "status": "failed",
            "stop_reason": "later run failed",
            "effective_profile": "python-cli",
        }));
        let projection = project_follow_up(&ended_failed).unwrap();
        assert_eq!(projection.state, FollowUpVerdictState::Failed);
        assert!(!projection.later_run_running);
        assert_eq!(projection.changed_files, vec!["out.txt".to_string()]);
        assert!(
            projection
                .stop_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("follow-up confirmation still pending")),
            "{projection:?}"
        );
    }

    fn contract_absent_stand_in_verdict(root: &Path, change: bool) -> HostVerdict {
        let state = tempfile::tempdir().unwrap();
        let baseline = capture_baseline(
            root,
            state.path(),
            &format!("sha256:{}", "a".repeat(64)),
            1,
            "run-001",
            FollowUpScope::any_file(),
            None,
        )
        .unwrap();
        if change {
            std::fs::write(root.join("README.md"), "changed\n").unwrap();
        }
        let pinned = PinnedContractChecks {
            contract_absent: true,
            deliverables: vec!["README.md".to_string()],
            ..PinnedContractChecks::default()
        };
        evaluate_host_verdict(
            root,
            &baseline,
            &pinned,
            HostChildOutcome {
                ok: true,
                output: Some("done".to_string()),
                error: None,
                stop_reason: None,
                verification: Ok(()),
            },
            &["N1".to_string()],
            SnapshotLimits::default(),
        )
    }

    #[test]
    fn contract_absent_stand_in_names_the_child_acceptance_source() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::write(root.join("README.md"), "doc\n").unwrap();
        let verdict = contract_absent_stand_in_verdict(root, true);
        assert!(verdict.passed, "{}", verdict.stop_reason);
        assert_eq!(
            verdict.confirmation_source.as_deref(),
            Some("confirmed by the child's last acceptance")
        );
        assert!(
            verdict
                .check_results
                .iter()
                .any(|item| { item.id == "child_last_acceptance" && item.result == "passed" })
        );
    }

    #[test]
    fn contract_absent_stand_in_unchanged_is_not_passed() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::write(root.join("README.md"), "doc\n").unwrap();
        let verdict = contract_absent_stand_in_verdict(root, false);
        assert!(!verdict.passed);
        assert_eq!(verdict.stop_reason, FOLLOW_UP_NO_CHANGE_REASON);
        assert_eq!(verdict.error_message, FOLLOW_UP_NO_CHANGE_REASON);
    }

    #[test]
    fn contract_absent_child_failure_is_not_run_without_source() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::write(root.join("README.md"), "doc\n").unwrap();
        let baseline = capture_baseline(
            root,
            &root.join("state"),
            &format!("sha256:{}", "b".repeat(64)),
            1,
            "run-001",
            FollowUpScope::any_file(),
            None,
        )
        .unwrap();
        let pinned = PinnedContractChecks {
            contract_absent: true,
            deliverables: vec!["README.md".to_string()],
            ..PinnedContractChecks::default()
        };
        let verdict = evaluate_host_verdict(
            root,
            &baseline,
            &pinned,
            HostChildOutcome {
                ok: true,
                output: Some("done".to_string()),
                error: None,
                stop_reason: None,
                verification: Err("not full".to_string()),
            },
            &["N1".to_string()],
            SnapshotLimits::default(),
        );
        assert!(!verdict.passed);
        assert!(!verdict.confirmed);
        assert!(verdict.confirmation_source.is_none());
        assert!(
            verdict
                .check_results
                .iter()
                .any(|item| { item.id == "child_last_acceptance" && item.result == "not run" })
        );
    }

    #[test]
    fn contract_absent_pinned_acceptance_rejects_later_changes() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        let state = tempfile::tempdir().unwrap();
        std::fs::write(root.join("README.md"), "doc\n").unwrap();
        let hash = format!("sha256:{}", "c".repeat(64));
        let baseline = capture_baseline(
            root,
            state.path(),
            &hash,
            1,
            "run-001",
            FollowUpScope::any_file(),
            None,
        )
        .unwrap();
        let pinned = PinnedContractChecks {
            contract_absent: true,
            deliverables: vec!["README.md".to_string()],
            ..PinnedContractChecks::default()
        };
        let limits = SnapshotLimits::default();
        let accepted = capture_against_baseline(root, &baseline, limits).unwrap();
        persist_acceptance_snapshot(state.path(), &hash, 1, "run-001", &accepted.entries).unwrap();
        let snapshot = load_acceptance_snapshot(state.path(), &hash, 1, "run-001")
            .unwrap()
            .unwrap();
        let unchanged = evaluate_host_verdict_with_capture(
            root,
            &baseline,
            &pinned,
            HostChildOutcome {
                ok: true,
                output: Some("done".to_string()),
                error: None,
                stop_reason: None,
                verification: Ok(()),
            },
            &["N1".to_string()],
            limits,
            None,
            Some(&snapshot),
        );
        assert!(!unchanged.passed);
        assert_eq!(unchanged.stop_reason, FOLLOW_UP_NO_CHANGE_REASON);
        assert_eq!(unchanged.error_message, FOLLOW_UP_NO_CHANGE_REASON);

        std::fs::write(root.join("README.md"), "changed\n").unwrap();
        let changed = evaluate_host_verdict_with_capture(
            root,
            &baseline,
            &pinned,
            HostChildOutcome {
                ok: true,
                output: Some("done".to_string()),
                error: None,
                stop_reason: None,
                verification: Ok(()),
            },
            &["N1".to_string()],
            limits,
            None,
            Some(&snapshot),
        );
        assert!(!changed.passed);
        assert_eq!(changed.stop_reason, ACCEPTANCE_SNAPSHOT_MISMATCH_REASON);
        assert!(changed.confirmation_source.is_none());
        assert!(
            changed
                .check_results
                .iter()
                .any(|item| { item.id == "child_last_acceptance" && item.result == "not run" })
        );
    }

    #[test]
    fn contract_absent_pinned_acceptance_accepts_the_follow_up_change() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        let state = tempfile::tempdir().unwrap();
        std::fs::write(root.join("README.md"), "doc\n").unwrap();
        let hash = format!("sha256:{}", "c".repeat(64));
        let baseline = capture_baseline(
            root,
            state.path(),
            &hash,
            1,
            "run-001",
            FollowUpScope::any_file(),
            None,
        )
        .unwrap();
        std::fs::write(root.join("README.md"), "changed\n").unwrap();
        let pinned = PinnedContractChecks {
            contract_absent: true,
            deliverables: vec!["README.md".to_string()],
            ..PinnedContractChecks::default()
        };
        let limits = SnapshotLimits::default();
        let accepted = capture_against_baseline(root, &baseline, limits).unwrap();
        persist_acceptance_snapshot(state.path(), &hash, 1, "run-001", &accepted.entries).unwrap();
        let snapshot = load_acceptance_snapshot(state.path(), &hash, 1, "run-001")
            .unwrap()
            .unwrap();
        let changed = evaluate_host_verdict_with_capture(
            root,
            &baseline,
            &pinned,
            HostChildOutcome {
                ok: true,
                output: Some("done".to_string()),
                error: None,
                stop_reason: None,
                verification: Ok(()),
            },
            &["N1".to_string()],
            limits,
            None,
            Some(&snapshot),
        );
        assert!(changed.passed, "{}", changed.stop_reason);
        assert_eq!(
            changed.confirmation_source.as_deref(),
            Some("confirmed by the child's last acceptance")
        );
        assert!(
            changed
                .check_results
                .iter()
                .any(|item| { item.id == "child_last_acceptance" && item.result == "passed" })
        );
    }

    #[test]
    fn contract_absent_change_between_snapshots_fails() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::write(root.join("README.md"), "doc\n").unwrap();
        let hash = format!("sha256:{}", "e".repeat(64));
        let baseline = capture_baseline(
            root,
            &root.join("state"),
            &hash,
            1,
            "run-001",
            FollowUpScope::any_file(),
            None,
        )
        .unwrap();
        let pinned = PinnedContractChecks {
            contract_absent: true,
            deliverables: vec!["README.md".to_string()],
            ..PinnedContractChecks::default()
        };
        let limits = SnapshotLimits::default();
        let captured = capture_against_baseline(root, &baseline, limits).unwrap();
        std::fs::write(root.join("README.md"), "changed\n").unwrap();
        let verdict = evaluate_host_verdict_with_capture(
            root,
            &baseline,
            &pinned,
            HostChildOutcome {
                ok: true,
                output: Some("done".to_string()),
                error: None,
                stop_reason: None,
                verification: Ok(()),
            },
            &["N1".to_string()],
            limits,
            Some(Ok(captured)),
            None,
        );
        assert!(!verdict.passed);
        assert!(verdict.confirmation_source.is_none());
        assert!(
            verdict
                .check_results
                .iter()
                .any(|item| { item.id == "workspace_after_check" && item.result == "failed" })
        );
    }

    fn contract_free_check_again_fixture(
        workspace: &Path,
        state_root: &Path,
        events: &Path,
        hash: &str,
        pending: bool,
        child_profile: &str,
        write_metadata: bool,
    ) -> String {
        std::fs::write(workspace.join("README.md"), "doc\n").unwrap();
        std::fs::write(
            events,
            format!(
                "{}\n",
                json!({
                    "event": "tui_command_stop",
                    "ok": true,
                    "status": "completed",
                    "assurance_level": "full",
                    "final_acceptance_status": "full_success",
                    "effective_profile": "data",
                    "profile": "data",
                })
            ),
        )
        .unwrap();
        let freeze =
            crate::tui::boundary_shell::directive_regression::freeze_from_full_with_workspace_request(
                &state_root.join("boundary-regression-freezes"),
                crate::tui::boundary_shell::directive_regression::RegressionFreezeSource {
                    workspace,
                    events_path: events,
                    target_run_id: "run-001",
                    profile: "data",
                    intent: "inspect",
                    request: "analyze sales CSV",
                    check_ids: &["C1".to_string()],
                },
            )
            .unwrap();
        assert!(freeze.artifact().pinned.contract_absent);
        let plan_relative = ".commandagent/plans/round1.yaml";
        let plan_path = workspace.join(plan_relative);
        std::fs::create_dir_all(plan_path.parent().unwrap()).unwrap();
        std::fs::write(
            &plan_path,
            format!("regression_freeze_hash: \"{}\"\n", freeze.hash()),
        )
        .unwrap();
        capture_baseline(
            workspace,
            state_root,
            hash,
            1,
            "run-001",
            FollowUpScope::any_file(),
            Some(events),
        )
        .unwrap();
        if write_metadata {
            crate::tui::boundary_shell::directive::ensure_run_metadata_for_check_again(
                &state_root.join("boundary-directive-runs"),
                hash,
                1,
                "run-001",
                plan_relative,
                freeze.hash(),
                &freeze.artifact().check_ids,
                false,
            )
            .unwrap();
        }
        crate::eval_events::emit(
            Some(events),
            json!({
                "event": "human_directive_continuation_started",
                "directive_hash": hash,
                "directive_round": 1,
                "directive_target_run_id": "run-001",
                "host_verdict_required": true,
                "follow_up_verdict_format": 2,
                "continuation_plan_path": plan_relative,
                "same_workspace": true,
                "follow_up_permission": "any_file",
                "follow_up_targets": [],
            }),
        );
        crate::eval_events::emit(
            Some(events),
            json!({
                "event": "tui_command_stop",
                "ok": true,
                "status": "completed",
                "assurance_level": "full",
                "final_acceptance_status": "full_success",
                "effective_profile": child_profile,
                "profile": child_profile,
            }),
        );
        crate::eval_events::emit(
            Some(events),
            json!({
                "event": "follow_up_child_outcome",
                "directive_hash": hash,
                "directive_round": 1,
                "directive_target_run_id": "run-001",
                "ok": true,
                "verification_ok": child_profile == "data",
            }),
        );
        if !pending {
            crate::eval_events::emit(
                Some(events),
                json!({
                    "event": "follow_up_host_verdict",
                    "directive_hash": hash,
                    "directive_round": 1,
                    "directive_target_run_id": "run-001",
                    "ok": false,
                    "verdict": "failed",
                    "confirmed": false,
                    "inspection_incomplete": false,
                    "stop_reason": "child failed",
                    "changed_files": [],
                    "changed_file_count": 0,
                    "changes": [],
                    "out_of_target_files": [],
                    "out_of_target_count": 0,
                    "excluded_locations": [],
                    "permission": "any_file",
                    "targets": [],
                    "check_results": [],
                    "frozen_check_ids": ["C1"],
                }),
            );
            crate::eval_events::emit(
                Some(events),
                json!({
                    "event": "human_directive_continuation_stopped",
                    "directive_hash": hash,
                    "directive_round": 1,
                    "directive_target_run_id": "run-001",
                    "ok": false,
                    "stop_reason": "child failed",
                }),
            );
        }
        freeze.hash().to_string()
    }

    #[test]
    fn check_again_with_existing_failure_and_no_snapshot_never_succeeds() {
        for child_profile in ["data", "python-cli"] {
            let workspace = tempfile::tempdir().unwrap();
            let state = tempfile::tempdir().unwrap();
            let events = state.path().join("events.jsonl");
            let hash = format!("sha256:{}", "f".repeat(64));
            contract_free_check_again_fixture(
                workspace.path(),
                state.path(),
                &events,
                &hash,
                false,
                child_profile,
                true,
            );
            let records =
                load_check_again_records(state.path(), workspace.path(), &events).unwrap();
            assert!(records.acceptance_snapshot.is_none());
            let verdict = run_check_again(
                workspace.path(),
                &events,
                &records,
                SnapshotLimits::default(),
            )
            .unwrap();
            assert!(
                !verdict.passed,
                "{child_profile}: {:?}",
                verdict.stop_reason
            );
            assert_eq!(verdict.stop_reason, ACCEPTANCE_SNAPSHOT_MISMATCH_REASON);
            assert!(verdict.confirmation_source.is_none());
        }
    }

    #[test]
    fn check_again_pending_without_snapshot_records_failed_and_writes_run_metadata() {
        let workspace = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let events = state.path().join("events.jsonl");
        let hash = format!("sha256:{}", "1".repeat(64));
        let freeze_hash = contract_free_check_again_fixture(
            workspace.path(),
            state.path(),
            &events,
            &hash,
            true,
            "data",
            false,
        );
        let records = load_check_again_records(state.path(), workspace.path(), &events).unwrap();
        assert!(records.acceptance_snapshot.is_none());
        let verdict = run_check_again(
            workspace.path(),
            &events,
            &records,
            SnapshotLimits::default(),
        )
        .unwrap();
        assert!(!verdict.passed);
        assert_eq!(verdict.stop_reason, ACCEPTANCE_SNAPSHOT_MISMATCH_REASON);
        assert!(verdict.confirmation_source.is_none());
        assert!(
            verdict
                .check_results
                .iter()
                .any(|item| { item.id == "child_last_acceptance" && item.result == "not run" })
        );
        assert_eq!(
            crate::tui::boundary_shell::directive::regression_freeze_hash_for(
                &state.path().join("boundary-directive-runs"),
                &hash
            )
            .unwrap()
            .as_deref(),
            Some(freeze_hash.as_str())
        );
        let follow = load_check_again_records(state.path(), workspace.path(), &events).unwrap();
        assert_eq!(follow.projection.state, FollowUpVerdictState::Failed);
        assert!(follow.acceptance_snapshot.is_none());
    }

    #[test]
    fn run_check_again_contract_free_requires_pinned_acceptance_snapshot() {
        let workspace = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let events = state.path().join("events.jsonl");
        let hash = format!("sha256:{}", "2".repeat(64));
        contract_free_check_again_fixture(
            workspace.path(),
            state.path(),
            &events,
            &hash,
            true,
            "data",
            false,
        );
        let baseline = load_baseline(state.path(), &hash).unwrap();
        let captured =
            capture_against_baseline(workspace.path(), &baseline, SnapshotLimits::default())
                .unwrap();
        persist_acceptance_snapshot(state.path(), &hash, 1, "run-001", &captured.entries).unwrap();

        let records = load_check_again_records(state.path(), workspace.path(), &events).unwrap();
        let unchanged = run_check_again(
            workspace.path(),
            &events,
            &records,
            SnapshotLimits::default(),
        )
        .unwrap();
        assert!(!unchanged.passed);
        assert_eq!(unchanged.stop_reason, FOLLOW_UP_NO_CHANGE_REASON);
        assert_eq!(unchanged.error_message, FOLLOW_UP_NO_CHANGE_REASON);

        let changed_workspace = tempfile::tempdir().unwrap();
        let changed_state = tempfile::tempdir().unwrap();
        let changed_events = changed_state.path().join("events.jsonl");
        let changed_hash = format!("sha256:{}", "3".repeat(64));
        contract_free_check_again_fixture(
            changed_workspace.path(),
            changed_state.path(),
            &changed_events,
            &changed_hash,
            true,
            "data",
            false,
        );
        let baseline = load_baseline(changed_state.path(), &changed_hash).unwrap();
        std::fs::write(changed_workspace.path().join("README.md"), "changed\n").unwrap();
        let captured = capture_against_baseline(
            changed_workspace.path(),
            &baseline,
            SnapshotLimits::default(),
        )
        .unwrap();
        persist_acceptance_snapshot(
            changed_state.path(),
            &changed_hash,
            1,
            "run-001",
            &captured.entries,
        )
        .unwrap();
        let records = load_check_again_records(
            changed_state.path(),
            changed_workspace.path(),
            &changed_events,
        )
        .unwrap();
        let passed = run_check_again(
            changed_workspace.path(),
            &changed_events,
            &records,
            SnapshotLimits::default(),
        )
        .unwrap();
        assert!(passed.passed, "{}", passed.stop_reason);
        assert_eq!(
            passed.confirmation_source.as_deref(),
            Some("confirmed by the child's last acceptance")
        );

        let later_workspace = tempfile::tempdir().unwrap();
        let later_state = tempfile::tempdir().unwrap();
        let later_events = later_state.path().join("events.jsonl");
        let later_hash = format!("sha256:{}", "6".repeat(64));
        contract_free_check_again_fixture(
            later_workspace.path(),
            later_state.path(),
            &later_events,
            &later_hash,
            true,
            "data",
            false,
        );
        let baseline = load_baseline(later_state.path(), &later_hash).unwrap();
        let captured =
            capture_against_baseline(later_workspace.path(), &baseline, SnapshotLimits::default())
                .unwrap();
        persist_acceptance_snapshot(
            later_state.path(),
            &later_hash,
            1,
            "run-001",
            &captured.entries,
        )
        .unwrap();
        std::fs::write(later_workspace.path().join("README.md"), "changed\n").unwrap();
        let records =
            load_check_again_records(later_state.path(), later_workspace.path(), &later_events)
                .unwrap();
        let changed = run_check_again(
            later_workspace.path(),
            &later_events,
            &records,
            SnapshotLimits::default(),
        )
        .unwrap();
        assert!(!changed.passed);
        assert_eq!(changed.stop_reason, ACCEPTANCE_SNAPSHOT_MISMATCH_REASON);
        assert!(changed.confirmation_source.is_none());
    }

    #[test]
    fn check_again_orphaned_running_state_records_failed_instead_of_refusing() {
        let workspace = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let events = state.path().join("events.jsonl");
        let hash = format!("sha256:{}", "4".repeat(64));
        contract_free_check_again_fixture(
            workspace.path(),
            state.path(),
            &events,
            &hash,
            true,
            "data",
            true,
        );
        let recorded = std::fs::read_to_string(&events).unwrap();
        let lines = recorded.lines().collect::<Vec<_>>();
        std::fs::write(&events, format!("{}\n{}\n", lines[0], lines[1])).unwrap();
        let records = load_check_again_records(state.path(), workspace.path(), &events).unwrap();
        assert_eq!(records.projection.state, FollowUpVerdictState::Running);
        let verdict = run_check_again(
            workspace.path(),
            &events,
            &records,
            SnapshotLimits::default(),
        )
        .unwrap();
        assert!(!verdict.passed);
        assert_eq!(verdict.stop_reason, ACCEPTANCE_SNAPSHOT_MISMATCH_REASON);
        assert!(verdict.confirmation_source.is_none());
    }

    #[test]
    fn check_again_pending_contract_missing_records_failed_without_running_checks() {
        let workspace = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let events = state.path().join("events.jsonl");
        let hash = format!("sha256:{}", "5".repeat(64));
        std::fs::write(workspace.path().join("README.md"), "doc\n").unwrap();
        std::fs::write(
            &events,
            format!(
                "{}\n",
                json!({
                    "event": "tui_command_stop",
                    "ok": true,
                    "status": "completed",
                    "assurance_level": "full",
                    "final_acceptance_status": "full_success",
                    "effective_profile": "python-cli",
                    "profile": "python-cli",
                })
            ),
        )
        .unwrap();
        let freeze =
            crate::tui::boundary_shell::directive_regression::freeze_from_full_with_workspace_request(
                &state.path().join("boundary-regression-freezes"),
                crate::tui::boundary_shell::directive_regression::RegressionFreezeSource {
                    workspace: workspace.path(),
                    events_path: &events,
                    target_run_id: "run-001",
                    profile: "python-cli",
                    intent: "create",
                    request: "create a Python CLI",
                    check_ids: &["C1".to_string()],
                },
            )
            .unwrap();
        assert!(freeze.artifact().pinned.pin_error.is_some());
        assert!(!freeze.artifact().pinned.contract_absent);
        let plan_relative = ".commandagent/plans/round1.yaml";
        let plan_path = workspace.path().join(plan_relative);
        std::fs::create_dir_all(plan_path.parent().unwrap()).unwrap();
        std::fs::write(
            &plan_path,
            format!("regression_freeze_hash: \"{}\"\n", freeze.hash()),
        )
        .unwrap();
        capture_baseline(
            workspace.path(),
            state.path(),
            &hash,
            1,
            "run-001",
            FollowUpScope::any_file(),
            Some(&events),
        )
        .unwrap();
        crate::eval_events::emit(
            Some(&events),
            json!({
                "event": "human_directive_continuation_started",
                "directive_hash": hash,
                "directive_round": 1,
                "directive_target_run_id": "run-001",
                "host_verdict_required": true,
                "follow_up_verdict_format": 2,
                "continuation_plan_path": plan_relative,
                "same_workspace": true,
                "follow_up_permission": "any_file",
                "follow_up_targets": [],
            }),
        );
        crate::eval_events::emit(
            Some(&events),
            json!({
                "event": "tui_command_stop",
                "ok": true,
                "status": "completed",
                "assurance_level": "full",
                "final_acceptance_status": "full_success",
                "effective_profile": "python-cli",
                "profile": "python-cli",
            }),
        );
        crate::eval_events::emit(
            Some(&events),
            json!({
                "event": "follow_up_child_outcome",
                "directive_hash": hash,
                "directive_round": 1,
                "directive_target_run_id": "run-001",
                "ok": true,
                "verification_ok": true,
            }),
        );
        let records = load_check_again_records(state.path(), workspace.path(), &events).unwrap();
        assert_eq!(records.projection.state, FollowUpVerdictState::Pending);
        assert!(records.pinned.pin_error.is_some());
        let verdict = run_check_again(
            workspace.path(),
            &events,
            &records,
            SnapshotLimits::default(),
        )
        .unwrap();
        assert!(!verdict.passed);
        assert_eq!(
            verdict.stop_reason,
            format!(
                "could not confirm: {}",
                records.pinned.pin_error.as_deref().unwrap()
            )
        );
        assert!(verdict.stop_reason.contains("Start a new Trial."));
        assert!(verdict.confirmation_source.is_none());
        assert_eq!(
            crate::tui::boundary_shell::directive::regression_freeze_hash_for(
                &state.path().join("boundary-directive-runs"),
                &hash
            )
            .unwrap()
            .as_deref(),
            Some(freeze.hash())
        );
    }
}
