use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::PythonCliProfile;
use super::argv_probe::{self, Invocation};
use super::help_binding;
use super::launch_form;
use super::manifest;
use super::program_location;
use crate::config::Config;
use crate::planner::capability_catalog::{
    CliCapability, CliCheckKind, ProbeCapability, ResolvedCapability,
};
use crate::planner::profile::DomainProfile;
use crate::planner::profile_behavior::BehaviorProbeContext;
use crate::planner::required_checks::{
    RequiredCheckObservation, RequiredChecks, testimony_performed, unmet,
};

pub const EVIDENCE_PATH: &str = "evidence/cli-assurance.json";
pub const C1: &str = "cli_probe";
pub const C2: &str = "help_binding";
pub const C3: &str = "cli_output_claims";
pub const C4: &str = "cli_rerun_consistency";
pub(crate) const CLI_USAGE_EXAMPLE_MISSING_REASON: &str =
    "cli_usage_example_missing: add a `$ ` example and its output to README";
pub(crate) const CLI_USAGE_EXAMPLE_UNREADABLE_REASON: &str =
    "cli_usage_example_unreadable: add a readable `$ ` example and its output to README";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    ClaimsAbsent,
    Failed,
    NotExecuted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CliAssurance {
    Full,
    Partial,
    Static,
    Failed,
}

impl CliAssurance {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Partial => "partial",
            Self::Static => "static",
            Self::Failed => "failed",
        }
    }

    pub const fn behavior_status(self) -> &'static str {
        match self {
            Self::Full => "pass",
            Self::Partial => "partial",
            Self::Static => "static",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceState {
    pub probe_attempted: bool,
    pub binding_intact: bool,
    pub checks: BTreeMap<String, CheckStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliCheckSummary {
    pub status: String,
    pub assurance: CliAssurance,
    pub evidence: EvidenceState,
    pub reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unverified_readme_lines: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_key: Option<String>,
    /// SHA-256 of the program source files, pyproject and README/USAGE at the
    /// time this summary was produced. Optional for older records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_sha256: Option<String>,
    /// True when the only probe failure is a missing/usage-only usage example
    /// (no readable normal case) so a repair adding a correct example can
    /// reach full. Not serialized; the decision uses the in-process result.
    #[serde(skip)]
    pub(crate) missing_usage_example: bool,
    /// True when there is no readable normal case and unverified output/fence
    /// lines exist (an unreadable output example only); repair cannot reach
    /// full in the same run.
    #[serde(skip)]
    pub(crate) unreadable_usage_example_only: bool,
}

/// SHA-256 over the program source files, `pyproject.toml` and README/USAGE
/// content. Used to tie promoted recovery evidence to the workspace content
/// that the last check evaluated.
pub(crate) fn program_readme_sha256(root: &Path) -> Option<String> {
    let files = crate::planner::recovery_snapshot::source_file_paths(root).ok()?;
    let selected = files
        .into_iter()
        .filter(|(path, _)| {
            path == "README.md"
                || path == "USAGE.md"
                || path == "pyproject.toml"
                || path.ends_with(".py")
        })
        .collect::<Vec<_>>();
    let mut digest = Sha256::new();
    for (path, file_path) in selected {
        let hash = stream_file_sha256(&file_path).ok()?;
        digest.update(path.as_bytes());
        digest.update([0]);
        digest.update(hash.as_bytes());
        digest.update([0]);
    }
    Some(format!("{:x}", digest.finalize()))
}

fn stream_file_sha256(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

pub fn run_manifest_checks(root: &Path) -> anyhow::Result<CliCheckSummary> {
    let context = BehaviorProbeContext {
        freeze_binding: true,
        ..BehaviorProbeContext::default()
    };
    run_manifest_checks_with(root, "", &context)
}

pub(crate) fn run_manifest_checks_with(
    root: &Path,
    goal: &str,
    context: &BehaviorProbeContext,
) -> anyhow::Result<CliCheckSummary> {
    let adapters = adapters()?;
    let probe_adapter = adapter(&adapters, CliCheckKind::Probe)?;
    ensure_same_inputs(&adapters, &probe_adapter)?;
    let usage = probe_adapter
        .usage_paths
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    let timeout = Duration::from_secs(probe_adapter.timeout_seconds.into());
    clear_cli_assurance_records(root);
    let legacy = root.join("cli/main.py").is_file();
    if legacy {
        return run_legacy_manifest_checks(root, goal, context, &probe_adapter, &usage, timeout);
    }
    let prior_check_ran = prior_check_ran(root, context);
    clear_stale_probe_evidence(root);
    if context.freeze_binding && context.run_key.as_deref().is_none_or(str::is_empty) {
        return write_not_full_recovery_summary(
            root,
            "cli_case_binding:run_key_missing: current run has no run identity".to_string(),
            None,
        );
    }
    if context.freeze_binding
        && prior_check_ran
        && !existing_binding_for_run(root, context.run_key.as_deref())
    {
        return write_not_full_recovery_summary(
            root,
            "cli_case_binding:missing_after_check: the frozen record was deleted or is unreadable in this run".to_string(),
            context.run_key.clone(),
        );
    }
    let mut freeze_binding = context.freeze_binding;
    if context.recovery {
        match recovery_binding_decision(root, context) {
            RecoveryBindingDecision::UseExisting => freeze_binding = true,
            RecoveryBindingDecision::FreezeFirstFinalCheck => freeze_binding = true,
            RecoveryBindingDecision::NotFull(reason) => {
                return write_not_full_recovery_summary(root, reason, context.run_key.clone());
            }
        }
    }
    let location = match program_location::resolve(root, goal) {
        Ok(location) => location,
        Err(error) => {
            record_stopped_before_reading(root, context);
            return write_probe_error_summary(
                root,
                format!("cli_probe_error: {error}"),
                context.run_key.clone(),
            );
        }
    };
    let console_scripts = launch_form::console_scripts_for(root, &location);
    let config = argv_probe::Config::resolved(
        location,
        console_scripts,
        &probe_adapter.usage_paths,
        timeout,
        context.run_key.clone(),
        freeze_binding,
        program_location::request_goal(goal)
            .unwrap_or(goal)
            .to_string(),
    )
    .with_prior_check_ran(prior_check_ran);
    let probe = match argv_probe::run(root, config) {
        Ok(probe) => probe,
        Err(error) => {
            record_stopped_before_reading(root, context);
            return write_probe_error_summary(
                root,
                format!("cli_probe_error: {error}"),
                context.run_key.clone(),
            );
        }
    };
    let invocation = Invocation {
        entry: PathBuf::from(&probe.binding.entry),
        launch_form: probe.binding.launch_form,
        console_script: probe.binding.console_script.clone(),
    };
    let normal_args = probe
        .binding
        .cases
        .iter()
        .find(|case| case.id == "normal")
        .or_else(|| probe.binding.cases.first())
        .map(|case| case.args.clone())
        .unwrap_or_default();
    let mut reasons = probe.failure_kinds.clone();
    if !probe.binding_intact {
        reasons.push(
            "cli_case_binding_changed: a frozen README output example was changed or removed; README errors cannot be fixed within the same run, start a new run".to_string(),
        );
        if let Some(source) = probe.binding.cases.first().map(|case| case.source.as_str()) {
            reasons.push(format_failing_source_line(root, source));
        }
    }
    for line in &probe.unverified_lines {
        reasons.push(format!("unverified line: {line}"));
    }
    for line in &probe.resolved_read_as_command_lines {
        reasons.push(format!("read as a command: {line}"));
    }
    for case in &probe.binding.cases {
        if let Some(reason) = &case.unreadable
            && !reason.starts_with("unverified line")
            && let Some(raw) = case.raw.as_deref()
            && !raw.is_empty()
        {
            reasons.push(format!("{} `{raw}` cannot be read; {reason}", case.source));
        }
    }
    let c2 = if probe.binding.cases.len() >= argv_probe::REQUIRED_BOUND_CASES {
        match help_binding::run_with_invocation(root, &invocation, &normal_args, timeout) {
            Ok(help) => {
                reasons.extend(help.failure_kinds);
                match help.status.as_str() {
                    "pass" => CheckStatus::Pass,
                    "claims_absent" => CheckStatus::ClaimsAbsent,
                    _ => CheckStatus::Failed,
                }
            }
            Err(error) => {
                reasons.push(format!("cli_probe_error: {error}"));
                CheckStatus::Failed
            }
        }
    } else {
        reasons.push("cli_case_binding:cases_missing".to_string());
        CheckStatus::Failed
    };
    let claims_failed = probe.output_claims.iter().any(|claim| !claim.matched);
    let mut c3 = if probe.output_claims.is_empty() {
        CheckStatus::ClaimsAbsent
    } else if claims_failed {
        CheckStatus::Failed
    } else {
        CheckStatus::Pass
    };
    if claims_failed {
        reasons.push("cli_output_claims:observed_stdout_mismatch".to_string());
    }
    let unverified_output = &probe.resolved_unverified_output_lines;
    let unverified_usage = &probe.resolved_unverified_usage_only_lines;
    let unverified_fence = &probe.resolved_fence_unverified_lines;
    if !unverified_output.is_empty() || !unverified_fence.is_empty() {
        if c3 == CheckStatus::Pass {
            c3 = CheckStatus::ClaimsAbsent;
        }
        if c3 != CheckStatus::Failed {
            reasons.push("required_check_not_run:C3".to_string());
        }
        if !unverified_output.is_empty() {
            reasons.push(unverified_examples_note(
                unverified_output,
                unverified_usage,
            ));
        }
        for line in unverified_fence {
            reasons.push(format!(
                "{line} fence did not match; write the output under the usage example, or put unrelated fences before the usage example"
            ));
        }
    } else if !unverified_usage.is_empty() {
        reasons.push(unverified_examples_note(&[], unverified_usage));
    }
    if !probe.resolved_heading_lines.is_empty() {
        reasons.push(format!(
            "lines read as headings: {}",
            join_locations(&probe.resolved_heading_lines)
        ));
    }
    let mut checks = BTreeMap::new();
    for spec in manifest::required_check_specs() {
        let not_run = probe
            .failure_kinds
            .iter()
            .any(|kind| kind == &format!("required_check_not_run:{}", spec.card_id));
        let status = if not_run {
            CheckStatus::NotExecuted
        } else {
            match spec.card_id {
                "C1" => status(probe.c1_ok),
                "C2" => c2,
                "C3" => c3,
                "C4" => status(probe.c4_ok),
                _ => CheckStatus::NotExecuted,
            }
        };
        checks.insert(spec.evidence_id.to_string(), status);
    }
    append_unmet_reasons(&mut reasons, &checks);
    let evidence = EvidenceState {
        probe_attempted: true,
        binding_intact: probe.binding_intact,
        checks,
    };
    let assurance = classify(&evidence);
    let cases_missing = probe
        .failure_kinds
        .iter()
        .any(|kind| kind == "cli_case_binding:cases_missing");
    let unresolved_examples = !probe.resolved_unverified_output_lines.is_empty()
        || !probe.resolved_fence_unverified_lines.is_empty();
    let missing_usage_example = probe.binding_intact && cases_missing && !unresolved_examples;
    let unreadable_usage_example_only =
        probe.binding_intact && cases_missing && unresolved_examples;
    if missing_usage_example {
        reasons.push(CLI_USAGE_EXAMPLE_MISSING_REASON.to_string());
    } else if unreadable_usage_example_only {
        reasons.push(CLI_USAGE_EXAMPLE_UNREADABLE_REASON.to_string());
    }
    reasons.sort();
    reasons.dedup();
    let summary = CliCheckSummary {
        status: assurance.as_str().to_string(),
        assurance,
        evidence,
        reasons,
        unverified_readme_lines: probe.unverified_readme_lines.clone(),
        run_key: context.run_key.clone(),
        content_sha256: program_readme_sha256(root),
        missing_usage_example,
        unreadable_usage_example_only,
    };
    argv_probe::write_json(
        root,
        &argv_probe::evidence_relative(root, "cli-assurance.json"),
        &summary,
    )?;
    Ok(summary)
}

fn clear_cli_assurance_records(root: &Path) {
    for path in [
        root.join("evidence/cli-assurance.json"),
        root.join(".commandagent/evidence/cli-assurance.json"),
    ] {
        if path.exists() {
            let _ = crate::tools::host_write::remove_file(root, &path, "cli_assurance_clear");
        }
    }
}

fn clear_stale_probe_evidence(root: &Path) {
    let dir = argv_probe::evidence_dir(root);
    for name in ["cli-assurance.json", "cli-probe.json", "help-binding.json"] {
        let path = dir.join(name);
        if path.exists() {
            let _ = crate::tools::host_write::remove_file(root, &path, "probe_evidence_clear");
        }
    }
}

pub(crate) fn clear_final_check_evidence(root: &Path) {
    clear_cli_assurance_records(root);
    if root.join("cli/main.py").is_file() {
        return;
    }
    for path in [
        root.join(".commandagent/evidence/python-cli-behavior.json"),
        root.join(".anvil/evidence/python-cli-behavior.json"),
    ] {
        if path.exists() {
            let _ = crate::tools::host_write::remove_file(root, &path, "probe_evidence_clear");
        }
    }
}

fn record_stopped_before_reading(root: &Path, context: &BehaviorProbeContext) {
    if !context.freeze_binding {
        return;
    }
    let Some(run_key) = context.run_key.as_deref().filter(|key| !key.is_empty()) else {
        return;
    };
    let _ = argv_probe::write_zero_binding_record(root, run_key);
}

fn existing_binding_for_run(root: &Path, run_key: Option<&str>) -> bool {
    let Some(run_key) = run_key.filter(|key| !key.is_empty()) else {
        return false;
    };
    let path = argv_probe::evidence_dir(root).join("cli-case-binding.json");
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    serde_json::from_slice::<argv_probe::CaseBinding>(&bytes)
        .ok()
        .is_some_and(|binding| binding.run_key.as_deref() == Some(run_key))
}

fn prior_check_ran(root: &Path, context: &BehaviorProbeContext) -> bool {
    if let Some(path) = context.events_path.as_deref() {
        match final_check_state(Some(path), context.run_key.as_deref()) {
            FinalCheckState::Unknown | FinalCheckState::Ran => return true,
            FinalCheckState::NoFinalCheck | FinalCheckState::Started => {}
        }
    }
    let Some(run_key) = context.run_key.as_deref().filter(|key| !key.is_empty()) else {
        return false;
    };
    let probe_path = argv_probe::evidence_dir(root).join("cli-probe.json");
    let Ok(text) = std::fs::read_to_string(probe_path) else {
        return false;
    };
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|value| {
            value
                .pointer("/binding/run_key")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .is_some_and(|recorded| recorded == run_key)
}

fn write_probe_error_summary(
    root: &Path,
    reason: String,
    run_key: Option<String>,
) -> anyhow::Result<CliCheckSummary> {
    let mut checks = BTreeMap::new();
    for spec in manifest::required_check_specs() {
        checks.insert(spec.evidence_id.to_string(), CheckStatus::NotExecuted);
    }
    let mut reasons = vec![reason];
    append_unmet_reasons(&mut reasons, &checks);
    reasons.sort();
    reasons.dedup();
    let summary = CliCheckSummary {
        status: CliAssurance::Failed.as_str().to_string(),
        assurance: CliAssurance::Failed,
        evidence: EvidenceState {
            probe_attempted: true,
            binding_intact: false,
            checks,
        },
        reasons,
        unverified_readme_lines: Vec::new(),
        run_key,
        content_sha256: program_readme_sha256(root),
        missing_usage_example: false,
        unreadable_usage_example_only: false,
    };
    argv_probe::write_json(
        root,
        &argv_probe::evidence_relative(root, "cli-assurance.json"),
        &summary,
    )?;
    Ok(summary)
}

fn write_not_full_recovery_summary(
    root: &Path,
    reason: String,
    run_key: Option<String>,
) -> anyhow::Result<CliCheckSummary> {
    let mut checks = BTreeMap::new();
    for spec in manifest::required_check_specs() {
        checks.insert(spec.evidence_id.to_string(), CheckStatus::NotExecuted);
    }
    let mut reasons = vec![reason];
    append_unmet_reasons(&mut reasons, &checks);
    reasons.sort();
    reasons.dedup();
    let summary = CliCheckSummary {
        status: CliAssurance::Failed.as_str().to_string(),
        assurance: CliAssurance::Failed,
        evidence: EvidenceState {
            probe_attempted: true,
            binding_intact: false,
            checks,
        },
        reasons,
        unverified_readme_lines: Vec::new(),
        run_key,
        content_sha256: program_readme_sha256(root),
        missing_usage_example: false,
        unreadable_usage_example_only: false,
    };
    argv_probe::write_json(
        root,
        &argv_probe::evidence_relative(root, "cli-assurance.json"),
        &summary,
    )?;
    Ok(summary)
}

fn status_word(status: CheckStatus) -> &'static str {
    match status {
        CheckStatus::Pass => "passed",
        CheckStatus::ClaimsAbsent => "claims_absent",
        CheckStatus::Failed => "failed",
        CheckStatus::NotExecuted => "not_executed",
    }
}

fn append_unmet_reasons(reasons: &mut Vec<String>, checks: &BTreeMap<String, CheckStatus>) {
    let specs = manifest::required_check_specs();
    let required = RequiredChecks::new(specs.iter().map(|spec| spec.card_id));
    let observations = specs
        .iter()
        .map(|spec| {
            let performed = testimony_performed(status_word(
                checks
                    .get(spec.evidence_id)
                    .copied()
                    .unwrap_or(CheckStatus::NotExecuted),
            ));
            RequiredCheckObservation::new(spec.card_id, true, performed)
        })
        .collect::<Vec<_>>();
    reasons.extend(unmet(&required, &observations));
}

fn format_failing_source_line(root: &Path, source: &str) -> String {
    let Some((relative, line)) = source.rsplit_once(':') else {
        return format!("failing line: {source}");
    };
    let Ok(number) = line.parse::<usize>() else {
        return format!("failing line: {source}");
    };
    let text = std::fs::read_to_string(root.join(relative))
        .ok()
        .and_then(|contents| {
            contents
                .lines()
                .nth(number.saturating_sub(1))
                .map(str::to_string)
        })
        .unwrap_or_default();
    format!("failing line {source}: {text}")
}

fn run_legacy_manifest_checks(
    root: &Path,
    _goal: &str,
    context: &BehaviorProbeContext,
    probe_adapter: &CliCapability,
    usage: &[&str],
    timeout: Duration,
) -> anyhow::Result<CliCheckSummary> {
    let config = argv_probe::Config::new(probe_adapter.entry.clone(), usage).with_timeout(timeout);
    let probe = match argv_probe::run(root, config) {
        Ok(probe) => probe,
        Err(error) => {
            return write_probe_error_summary(
                root,
                format!("cli_probe_error: {error}"),
                context.run_key.clone(),
            );
        }
    };
    let mut reasons = probe.failure_kinds.clone();
    let entry = Path::new(&probe.binding.entry);
    let c2 = if probe.binding.cases.len() >= argv_probe::REQUIRED_BOUND_CASES {
        let help = match help_binding::run(root, entry, &probe.binding.cases[0].args, timeout) {
            Ok(help) => help,
            Err(error) => {
                return write_probe_error_summary(
                    root,
                    format!("cli_probe_error: {error}"),
                    context.run_key.clone(),
                );
            }
        };
        reasons.extend(help.failure_kinds);
        match help.status.as_str() {
            "pass" => CheckStatus::Pass,
            "claims_absent" => CheckStatus::ClaimsAbsent,
            _ => CheckStatus::Failed,
        }
    } else {
        reasons.push("cli_case_binding:cases_missing".to_string());
        CheckStatus::Failed
    };
    let claims = if probe.output_claims.is_empty() {
        CheckStatus::ClaimsAbsent
    } else if probe.output_claims.iter().all(|claim| claim.matched) {
        CheckStatus::Pass
    } else {
        CheckStatus::Failed
    };
    if claims == CheckStatus::Failed {
        reasons.push("cli_output_claims:observed_stdout_mismatch".to_string());
    }
    let mut checks = BTreeMap::new();
    for spec in manifest::required_check_specs() {
        let status = match spec.card_id {
            "C1" => status(probe.c1_ok),
            "C2" => c2,
            "C3" => claims,
            "C4" => status(probe.c4_ok),
            _ => CheckStatus::NotExecuted,
        };
        checks.insert(spec.evidence_id.to_string(), status);
    }
    append_unmet_reasons(&mut reasons, &checks);
    let evidence = EvidenceState {
        probe_attempted: true,
        binding_intact: probe.binding_intact,
        checks,
    };
    let assurance = classify(&evidence);
    reasons.sort();
    reasons.dedup();
    let summary = CliCheckSummary {
        status: assurance.as_str().to_string(),
        assurance,
        evidence,
        reasons,
        unverified_readme_lines: Vec::new(),
        run_key: context.run_key.clone(),
        content_sha256: program_readme_sha256(root),
        missing_usage_example: false,
        unreadable_usage_example_only: false,
    };
    argv_probe::write_json(
        root,
        &argv_probe::evidence_relative(root, "cli-assurance.json"),
        &summary,
    )?;
    Ok(summary)
}

pub(crate) fn run_python_cli_probe(
    profile: &PythonCliProfile,
    root: &Path,
    goal: &str,
    required_capabilities: &[String],
    offline: bool,
    context: &BehaviorProbeContext,
) -> anyhow::Result<crate::planner::profile::ProfileBehaviorProbeReport> {
    let canonical_relative = argv_probe::evidence_relative(root, "cli-assurance.json");
    if root.join("cli/main.py").is_file() {
        let summary = run_manifest_checks_with(root, goal, context)?;
        if let Some(error) = summary
            .reasons
            .iter()
            .find_map(|reason| reason.strip_prefix("cli_probe_error: "))
        {
            clear_cli_assurance_records(root);
            return Err(anyhow::anyhow!(error.to_string()));
        }
        return Ok(crate::planner::profile::ProfileBehaviorProbeReport {
            status: summary.assurance.behavior_status(),
            reasons: summary.reasons,
            evidence_path: Some(canonical_relative),
        });
    }
    for evidence in [
        root.join(".commandagent/evidence/python-cli-behavior.json"),
        root.join(".anvil/evidence/python-cli-behavior.json"),
    ] {
        if evidence.exists() {
            let _ = crate::tools::host_write::remove_file(root, &evidence, "probe_evidence_clear");
        }
    }
    let c1_result = run_manifest_checks_with(root, goal, context);
    let simpler = profile.behavior_probe(root, goal, required_capabilities, offline);
    let (status, reasons, evidence_path, unverified_readme_lines) = match (c1_result, simpler) {
        (Ok(summary), Ok(simpler)) => {
            let mut reasons = summary.reasons.clone();
            reasons.extend(simpler.reasons.clone());
            let usage_missing = summary.missing_usage_example && simpler.status == "pass";
            let usage_unreadable =
                summary.unreadable_usage_example_only && simpler.status == "pass";
            if usage_missing {
                reasons.push(CLI_USAGE_EXAMPLE_MISSING_REASON.to_string());
            }
            if usage_unreadable {
                reasons.push(CLI_USAGE_EXAMPLE_UNREADABLE_REASON.to_string());
            }
            reasons.sort();
            reasons.dedup();
            let status = if summary.assurance == CliAssurance::Full && simpler.status == "pass" {
                "pass"
            } else if usage_missing || usage_unreadable {
                "partial"
            } else if summary.assurance == CliAssurance::Failed || simpler.status == "failed" {
                "failed"
            } else if summary.assurance == CliAssurance::Partial || simpler.status == "partial" {
                "partial"
            } else {
                "static"
            };
            (
                status,
                reasons,
                Some(canonical_relative),
                summary.unverified_readme_lines.clone(),
            )
        }
        (Err(error), Ok(simpler)) => {
            let mut reasons = vec![format!("cli_probe_error: {error}")];
            reasons.extend(simpler.reasons);
            ("failed", reasons, None, Vec::new())
        }
        (Ok(summary), Err(error)) => {
            let mut reasons = summary.reasons;
            reasons.push(format!("python_cli_behavior_probe_error: {error}"));
            ("failed", reasons, Some(canonical_relative), Vec::new())
        }
        (Err(error), Err(simpler_error)) => (
            "failed",
            vec![
                format!("cli_probe_error: {error}"),
                format!("python_cli_behavior_probe_error: {simpler_error}"),
            ],
            None,
            Vec::new(),
        ),
    };
    let mut reasons = reasons;
    if matches!(status, "pass" | "partial") && !unverified_readme_lines.is_empty() {
        reasons.insert(
            0,
            crate::eval_events::readme_lines_not_verified_text(&unverified_readme_lines),
        );
    }
    Ok(crate::planner::profile::ProfileBehaviorProbeReport {
        status,
        reasons,
        evidence_path,
    })
}

pub(crate) fn unverified_examples_note(
    output_lines: &[String],
    usage_only_lines: &[String],
) -> String {
    let mut lines = output_lines
        .iter()
        .chain(usage_only_lines.iter())
        .cloned()
        .collect::<Vec<_>>();
    lines.sort();
    lines.dedup();
    format!(
        "unverified examples: {} ({})",
        lines.len(),
        join_locations(&lines)
    )
}

fn join_locations(lines: &[String]) -> String {
    lines.join(",")
}

pub fn classify(evidence: &EvidenceState) -> CliAssurance {
    if !evidence.probe_attempted {
        return CliAssurance::Static;
    }
    let get = |evidence_id: &str| {
        evidence
            .checks
            .get(evidence_id)
            .copied()
            .unwrap_or(CheckStatus::NotExecuted)
    };
    let statuses = manifest::required_check_specs()
        .iter()
        .map(|spec| get(spec.evidence_id))
        .collect::<Vec<_>>();
    if !evidence.binding_intact
        || statuses
            .iter()
            .any(|status| matches!(status, CheckStatus::Failed | CheckStatus::NotExecuted))
    {
        return CliAssurance::Failed;
    }
    if statuses.iter().all(|status| *status == CheckStatus::Pass) {
        return CliAssurance::Full;
    }
    if get(C1) == CheckStatus::Pass
        && get(C4) == CheckStatus::Pass
        && matches!(get(C2), CheckStatus::Pass | CheckStatus::ClaimsAbsent)
        && get(C3) == CheckStatus::ClaimsAbsent
    {
        return CliAssurance::Partial;
    }
    CliAssurance::Failed
}

pub(crate) fn first_not_run_reason(evidence: &EvidenceState) -> Option<&'static str> {
    manifest::required_check_specs().iter().find_map(|spec| {
        (evidence
            .checks
            .get(spec.evidence_id)
            .copied()
            .unwrap_or(CheckStatus::NotExecuted)
            == CheckStatus::NotExecuted)
            .then_some(spec.not_run_reason)
    })
}

fn status(ok: bool) -> CheckStatus {
    if ok {
        CheckStatus::Pass
    } else {
        CheckStatus::Failed
    }
}

fn adapters() -> anyhow::Result<Vec<CliCapability>> {
    Ok(manifest::get()
        .resolve()?
        .into_values()
        .flatten()
        .filter_map(|check| match check.capability {
            ResolvedCapability::Probe(ProbeCapability::Cli(capability)) => Some(capability),
            _ => None,
        })
        .collect())
}

fn adapter(adapters: &[CliCapability], kind: CliCheckKind) -> anyhow::Result<CliCapability> {
    adapters
        .iter()
        .find(|adapter| adapter.check == kind)
        .cloned()
        .with_context(|| format!("CLI manifest adapter missing: {kind:?}"))
}

fn ensure_same_inputs(adapters: &[CliCapability], expected: &CliCapability) -> anyhow::Result<()> {
    let kinds = adapters
        .iter()
        .map(|adapter| adapter.check)
        .collect::<BTreeSet<_>>();
    if kinds.len() != 4
        || adapters.iter().any(|adapter| {
            adapter.entry != expected.entry
                || adapter.usage_paths != expected.usage_paths
                || adapter.timeout_seconds != expected.timeout_seconds
        })
    {
        bail!("CLI C1-C4 adapters do not share one frozen execution input");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Run identity and auto-recovery binding policy (A2, B2, code-add1)
// ---------------------------------------------------------------------------

pub(crate) const FINAL_CHECK_STARTED_EVENT: &str = "final_check_started";

/// The event names that start a new CLI run. The last one in the events file
/// identifies the current run; unconfirmed events such as auto-recovery,
/// model actions, `resume_start` and `recovery_plan_auto_run_start` are not
/// run boundaries.
const RUN_BOUNDARY_EVENTS: [&str; 3] = [
    // Process start: a headless launch, a GUI-delegated child, or REPL startup.
    "run_start",
    // Human-confirmed Gate 1 dispatch, including a /pack re-confirmation.
    "route_confirmed",
    // Human-confirmed /directive continuation dispatch.
    "human_directive_continuation_started",
];

#[derive(Debug, Clone)]
struct RunKeyScan {
    key: String,
    boundary_seen: bool,
    final_check_starts: usize,
    malformed_after_boundary: bool,
}

fn events_file_identity(path: &Path) -> Option<String> {
    let canonical = std::fs::canonicalize(path).ok()?;
    let digest = Sha256::digest(canonical.as_os_str().as_encoded_bytes());
    Some(format!("{digest:x}"))
}

fn scan_run_key(path: &Path) -> Option<RunKeyScan> {
    let identity = events_file_identity(path)?;
    let bytes = std::fs::read(path).ok()?;
    let mut offset = 0usize;
    let mut boundary: Option<(&'static str, usize)> = None;
    let mut final_check_starts = 0usize;
    let mut malformed_after_boundary = false;
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        let trimmed = line.strip_suffix(b"\n").unwrap_or(line);
        let trimmed = trimmed.strip_suffix(b"\r").unwrap_or(trimmed);
        if trimmed.iter().all(u8::is_ascii_whitespace) {
            offset += line.len();
            continue;
        }
        match serde_json::from_slice::<serde_json::Value>(trimmed) {
            Ok(value) => {
                if let Some(event) = value.get("event").and_then(serde_json::Value::as_str) {
                    if let Some(name) = RUN_BOUNDARY_EVENTS
                        .into_iter()
                        .find(|candidate| *candidate == event)
                    {
                        boundary = Some((name, offset));
                        final_check_starts = 0;
                        malformed_after_boundary = false;
                    } else if boundary.is_some() && event == FINAL_CHECK_STARTED_EVENT {
                        final_check_starts += 1;
                    }
                }
            }
            Err(_) => {
                if boundary.is_some() {
                    malformed_after_boundary = true;
                }
            }
        }
        offset += line.len();
    }
    let (key, boundary_seen) = match boundary {
        Some((event, boundary_offset)) => {
            (format!("run:v2:{identity}:{event}:{boundary_offset}"), true)
        }
        None => (format!("run:v2:{identity}:file:0"), false),
    };
    Some(RunKeyScan {
        key,
        boundary_seen,
        final_check_starts,
        malformed_after_boundary,
    })
}

pub(crate) fn run_key_for_config(config: &Config) -> Option<String> {
    config
        .eval_events_path
        .as_deref()
        .and_then(run_key_for_events_file)
}

pub(crate) fn run_key_for_events_file(path: &Path) -> Option<String> {
    scan_run_key(path).map(|scan| scan.key)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FinalCheckState {
    Unknown,
    NoFinalCheck,
    Started,
    Ran,
}

fn final_check_state(path: Option<&Path>, run_key: Option<&str>) -> FinalCheckState {
    let (Some(path), Some(run_key)) = (path, run_key) else {
        return FinalCheckState::Unknown;
    };
    let Some(scan) = scan_run_key(path) else {
        return FinalCheckState::Unknown;
    };
    if !scan.boundary_seen || scan.key != run_key || scan.malformed_after_boundary {
        return FinalCheckState::Unknown;
    }
    if scan.final_check_starts >= 2 {
        FinalCheckState::Ran
    } else if scan.final_check_starts == 1 {
        FinalCheckState::Started
    } else {
        FinalCheckState::NoFinalCheck
    }
}

// Single small function for the recovery "missing record" split decision.
fn missing_recovery_binding_decision(
    root: &Path,
    events_path: Option<&Path>,
    run_key: Option<&str>,
) -> RecoveryBindingDecision {
    let _ = root;
    match final_check_state(events_path, run_key) {
        // A single start event belongs to the final check asking right now; a
        // prior interrupted check plus the current one has at least two.
        FinalCheckState::NoFinalCheck | FinalCheckState::Started => {
            RecoveryBindingDecision::FreezeFirstFinalCheck
        }
        FinalCheckState::Ran => RecoveryBindingDecision::NotFull(
            "cli_case_binding: missing frozen record during recovery after a final check ran"
                .to_string(),
        ),
        FinalCheckState::Unknown => RecoveryBindingDecision::NotFull(
            "cli_case_binding: recovery events are unreadable or belong to another run".to_string(),
        ),
    }
}

enum RecoveryBindingDecision {
    UseExisting,
    FreezeFirstFinalCheck,
    NotFull(String),
}

fn recovery_binding_decision(
    root: &Path,
    context: &BehaviorProbeContext,
) -> RecoveryBindingDecision {
    let existing = existing_binding_for_run(root, context.run_key.as_deref());
    if existing {
        return RecoveryBindingDecision::UseExisting;
    }
    missing_recovery_binding_decision(
        root,
        context.events_path.as_deref(),
        context.run_key.as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_frozen_case_binding_is_failed_without_running_help() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("cli")).unwrap();
        std::fs::write(
            dir.path().join("cli/main.py"),
            "import sys\nif '--anvil-invalid-probe' in sys.argv: raise SystemExit(2)\nprint('value=7')\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("README.md"),
            "## Usage\n\n```console\n$ python3 cli/main.py sample.csv\nvalue=7\n```\n",
        )
        .unwrap();
        let binding = dir.path().join(super::argv_probe::CASE_BINDING_PATH);
        std::fs::create_dir_all(binding.parent().unwrap()).unwrap();
        std::fs::write(&binding, r#"{"entry":"cli/main.py","cases":[]}"#).unwrap();

        let summary = run_manifest_checks(dir.path()).unwrap();

        assert_eq!(summary.assurance, CliAssurance::Failed, "{summary:?}");
        assert_eq!(
            summary.evidence.checks.get(C2),
            Some(&CheckStatus::Failed),
            "{summary:?}"
        );
        assert!(
            summary
                .reasons
                .contains(&"cli_case_binding:cases_missing".to_string()),
            "{summary:?}"
        );
        assert!(
            !dir.path().join(super::help_binding::EVIDENCE_PATH).exists(),
            "help binding must be skipped for an unusable frozen binding"
        );
    }
}

#[cfg(test)]
mod issue1616_tests {
    use super::*;
    use crate::planner::profiles::python_cli::PythonCliProfile;

    const FULL_SCRIPT: &str = r#"import argparse
import sys

parser = argparse.ArgumentParser(prog="app")
parser.add_argument("--name", default="app")
parser.add_argument("items", nargs="*")
args = parser.parse_args()
data = " ".join(args.items).strip() or sys.stdin.read().strip()
print(f"{args.name}:{data}")
"#;

    const FULL_README: &str =
        "# app\n\n```console\n$ python3 src/app/main.py hello\napp:hello\n```\n";

    fn src_workspace(package: &str, script: &str, readme: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(format!("src/{package}"))).unwrap();
        std::fs::write(
            dir.path().join("pyproject.toml"),
            format!(
                "[project]\nname = \"{package}\"\nversion = \"0.1.0\"\n\n[project.scripts]\napp = \"{package}.main:main\"\n"
            ),
        )
        .unwrap();
        std::fs::write(dir.path().join(format!("src/{package}/main.py")), script).unwrap();
        std::fs::write(dir.path().join("README.md"), readme).unwrap();
        dir
    }

    #[cfg(unix)]
    #[test]
    fn program_readme_hash_does_not_read_an_unchosen_large_file() {
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::PermissionsExt as _;

        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let unchosen = dir.path().join("data/huge.bin");
        std::fs::create_dir_all(unchosen.parent().unwrap()).unwrap();
        let mut file = std::fs::File::create(&unchosen).unwrap();
        std::io::Write::write_all(&mut file, &vec![0u8; 2 * 1024 * 1024]).unwrap();
        drop(file);
        std::fs::set_permissions(&unchosen, std::fs::Permissions::from_mode(0o000)).unwrap();

        let actual = program_readme_sha256(dir.path()).expect("the unchosen file must not be read");
        let mut selected = vec![
            "README.md".to_string(),
            "pyproject.toml".to_string(),
            "src/app/main.py".to_string(),
        ];
        selected.sort();
        let mut digest = Sha256::new();
        for path in selected {
            let hash = format!(
                "{:x}",
                Sha256::digest(std::fs::read(dir.path().join(&path)).unwrap())
            );
            digest.update(path.as_bytes());
            digest.update([0]);
            digest.update(hash.as_bytes());
            digest.update([0]);
        }
        assert_eq!(actual, format!("{:x}", digest.finalize()));
        std::fs::set_permissions(&unchosen, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn package_workspace(package: &str, script: &str, readme: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(format!("src/{package}"))).unwrap();
        std::fs::write(
            dir.path().join("pyproject.toml"),
            format!(
                "[project]\nname = \"{package}\"\nversion = \"0.1.0\"\n\n[project.scripts]\n{package} = \"{package}.__main__:main\"\n"
            ),
        )
        .unwrap();
        std::fs::write(
            dir.path().join(format!("src/{package}/__main__.py")),
            script,
        )
        .unwrap();
        std::fs::write(dir.path().join("README.md"), readme).unwrap();
        dir
    }

    fn events_with(root: &Path, lines: &[&str]) -> PathBuf {
        let path = root.join(".commandagent/runs/test/events.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut text = String::new();
        for line in lines {
            text.push_str(line);
            text.push('\n');
        }
        std::fs::write(&path, text).unwrap();
        path
    }

    fn context(
        run_key: Option<String>,
        freeze_binding: bool,
        recovery: bool,
        events_path: Option<PathBuf>,
    ) -> BehaviorProbeContext {
        BehaviorProbeContext {
            run_key,
            freeze_binding,
            recovery,
            events_path,
        }
    }

    #[test]
    fn legacy_cli_main_full_keeps_c1_c4_only_and_legacy_evidence() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("cli")).unwrap();
        std::fs::write(
            dir.path().join("cli/main.py"),
            "import argparse\np=argparse.ArgumentParser(prog='legacy')\np.parse_args()\nprint('legacy: ok')\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("README.md"),
            "# legacy\n\n```console\n$ python3 cli/main.py\nlegacy: ok\n```\n",
        )
        .unwrap();
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events);
        let report = run_python_cli_probe(
            &PythonCliProfile,
            dir.path(),
            "create a CLI",
            &[],
            false,
            &context(key, true, false, Some(events)),
        )
        .unwrap();

        assert_eq!(report.status, "pass", "{report:?}");
        assert_eq!(report.reasons, Vec::<String>::new());
        assert_eq!(
            report.evidence_path.as_deref(),
            Some("evidence/cli-assurance.json")
        );
        for name in [
            "cli-case-binding.json",
            "cli-probe.json",
            "help-binding.json",
            "cli-assurance.json",
        ] {
            assert!(dir.path().join("evidence").join(name).is_file(), "{name}");
        }
        assert!(!dir.path().join(".commandagent/evidence").exists());
        let binding =
            std::fs::read_to_string(dir.path().join("evidence/cli-case-binding.json")).unwrap();
        assert!(!binding.contains("launch_form"));
        assert!(!binding.contains("console_script"));
        assert!(!binding.contains("run_key"));
    }

    #[test]
    fn run_key_uses_run_start_identity_and_two_runs_do_not_share_binding() {
        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key1 = run_key_for_events_file(&events).unwrap();
        let summary1 = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key1.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_eq!(summary1.assurance, CliAssurance::Full, "{summary1:?}");
        let binding_path = dir
            .path()
            .join(".commandagent/evidence/cli-case-binding.json");
        let stored: crate::planner::profiles::python_cli::argv_probe::CaseBinding =
            serde_json::from_slice(&std::fs::read(&binding_path).unwrap()).unwrap();
        assert_eq!(stored.run_key.as_deref(), Some(key1.as_str()));

        // Same run key and a rewritten output example is a binding violation.
        let changed = FULL_README.replace("app:hello", "app:changed");
        std::fs::write(dir.path().join("README.md"), &changed).unwrap();
        let same_run = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key1.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_eq!(same_run.assurance, CliAssurance::Failed, "{same_run:?}");
        assert!(
            same_run
                .reasons
                .iter()
                .any(|reason| reason.contains("cli_case_binding_changed"))
        );

        // A second run reusing the same events file gets a different key and
        // does not share the old frozen binding.
        let new_readme = FULL_README
            .replace("main.py hello", "main.py world")
            .replace("app:hello", "app:world");
        std::fs::write(dir.path().join("README.md"), new_readme).unwrap();
        let mut text = std::fs::read_to_string(&events).unwrap();
        text.push_str("{\"event\":\"run_start\"}\n");
        std::fs::write(&events, text).unwrap();
        let key2 = run_key_for_events_file(&events).unwrap();
        assert_ne!(key1, key2);
        let summary2 = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key2.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_eq!(summary2.assurance, CliAssurance::Full, "{summary2:?}");
        let stored: crate::planner::profiles::python_cli::argv_probe::CaseBinding =
            serde_json::from_slice(&std::fs::read(&binding_path).unwrap()).unwrap();
        assert_eq!(stored.run_key.as_deref(), Some(key2.as_str()));
    }

    #[test]
    fn keyless_resolved_probe_is_not_full_and_does_not_persist_binding() {
        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let summary = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(None, true, false, None),
        )
        .unwrap();
        assert_eq!(summary.assurance, CliAssurance::Failed, "{summary:?}");
        assert!(
            summary
                .reasons
                .iter()
                .any(|reason| reason.contains("run_key_missing")),
            "{summary:?}"
        );
        assert!(
            !dir.path()
                .join(".commandagent/evidence/cli-case-binding.json")
                .exists()
        );
    }

    #[test]
    fn recovery_before_first_final_check_freezes_and_allows_full() {
        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let events = events_with(
            dir.path(),
            &[
                "{\"event\":\"run_start\"}",
                "{\"event\":\"step_verify_failure\",\"status\":\"failed\"}",
            ],
        );
        let key = run_key_for_events_file(&events).unwrap();
        let summary = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, true, Some(events)),
        )
        .unwrap();

        assert_eq!(summary.assurance, CliAssurance::Full, "{summary:?}");
        let stored: crate::planner::profiles::python_cli::argv_probe::CaseBinding =
            serde_json::from_slice(
                &std::fs::read(
                    dir.path()
                        .join(".commandagent/evidence/cli-case-binding.json"),
                )
                .unwrap(),
            )
            .unwrap();
        assert_eq!(stored.run_key.as_deref(), Some(key.as_str()));
    }

    #[test]
    fn recovery_after_final_check_with_missing_unreadable_or_foreign_events_is_not_full() {
        for (name, lines, delete_binding, corrupt_binding) in [
            (
                "final-check-ran",
                vec![
                    "{\"event\":\"run_start\"}",
                    "{\"event\":\"final_check_started\"}",
                    "{\"event\":\"final_check_started\"}",
                ],
                true,
                false,
            ),
            (
                "interrupted-first-final-check",
                vec![
                    "{\"event\":\"run_start\"}",
                    "{\"event\":\"final_check_started\"}",
                    "{\"event\":\"final_check_started\"}",
                ],
                true,
                false,
            ),
            (
                "truncated-events",
                vec![
                    "{\"event\":\"run_start\"}",
                    "{\"event\":\"profile_behavior_probe\"",
                ],
                true,
                false,
            ),
            (
                "unreadable-record",
                vec![
                    "{\"event\":\"run_start\"}",
                    "{\"event\":\"final_check_started\"}",
                    "{\"event\":\"final_check_started\"}",
                ],
                false,
                true,
            ),
        ] {
            let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
            let events = events_with(dir.path(), &lines);
            let key = run_key_for_events_file(&events).unwrap();
            // Freeze a valid record first when the case is about corruption.
            let _ = run_manifest_checks_with(
                dir.path(),
                "create a CLI",
                &context(Some(key.clone()), true, false, Some(events.clone())),
            );
            let binding_path = dir
                .path()
                .join(".commandagent/evidence/cli-case-binding.json");
            if delete_binding {
                let _ = std::fs::remove_file(&binding_path);
            }
            if corrupt_binding {
                std::fs::write(&binding_path, b"{not-json").unwrap();
            }
            let summary = run_manifest_checks_with(
                dir.path(),
                "create a CLI",
                &context(Some(key), true, true, Some(events)),
            )
            .unwrap();
            assert_eq!(
                summary.assurance,
                CliAssurance::Failed,
                "{name}: {summary:?}"
            );
            assert!(
                summary
                    .reasons
                    .iter()
                    .any(|reason| reason.starts_with("required_check_not_run:C1")),
                "{name}: {summary:?}"
            );
        }

        // Events that only belong to another run are unknown.
        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let events = events_with(
            dir.path(),
            &["{\"event\":\"run_start\"}", "{\"event\":\"run_start\"}"],
        );
        let summary = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some("run_start:1:0".to_string()), true, true, Some(events)),
        )
        .unwrap();
        assert_eq!(summary.assurance, CliAssurance::Failed, "{summary:?}");
    }

    #[test]
    fn recovery_uses_existing_binding_and_rejects_loosened_readme_but_allows_additions() {
        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let first = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_eq!(first.assurance, CliAssurance::Full, "{first:?}");
        let mut event_text = std::fs::read_to_string(&events).unwrap();
        event_text.push_str("{\"event\":\"final_check_started\"}\n");
        event_text.push_str("{\"event\":\"profile_behavior_probe\"}\n");
        std::fs::write(&events, event_text).unwrap();

        // Adding a new output example is allowed within the same run.
        let added =
            format!("{FULL_README}\n```console\n$ python3 src/app/main.py world\napp:world\n```\n");
        std::fs::write(dir.path().join("README.md"), added).unwrap();
        let recovered = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, true, Some(events.clone())),
        )
        .unwrap();
        assert_eq!(recovered.assurance, CliAssurance::Full, "{recovered:?}");

        // Loosening/rewriting the frozen expected output is not allowed.
        std::fs::write(
            dir.path().join("README.md"),
            FULL_README.replace("app:hello", "app:loosened"),
        )
        .unwrap();
        let recovered = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, true, Some(events)),
        )
        .unwrap();
        assert_eq!(recovered.assurance, CliAssurance::Failed, "{recovered:?}");
        assert!(
            recovered
                .reasons
                .iter()
                .any(|reason| reason.contains("cli_case_binding_changed"))
        );
    }

    const MULTI_README: &str = "# app\n\n```console\n$ printf 'alpha\\n' | python3 src/app/main.py\napp:alpha\n```\n\n```console\n$ python3 src/app/main.py beta\napp:beta\n```\n\n```console\n$ python3 src/app/main.py gamma # app:gamma\n```\n";

    fn failed_binding_workspace() -> (tempfile::TempDir, PathBuf, String) {
        let readme = MULTI_README.replace("app:beta", "app:WRONG");
        let dir = src_workspace("app", FULL_SCRIPT, &readme);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let summary = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_eq!(summary.assurance, CliAssurance::Failed, "{summary:?}");
        assert!(
            dir.path()
                .join(".commandagent/evidence/cli-case-binding.json")
                .is_file()
        );
        (dir, events, key)
    }

    #[test]
    fn failed_first_check_freezes_all_examples_and_rewrite_delete_stdin_comment_are_not_full() {
        for (name, change) in [
            ("rewrite-second-output", "app:WRONG"),
            ("delete-second-example", ""),
            ("change-first-stdin", "printf 'omega\\n'"),
            ("change-comment-output", "# app:different"),
            ("change-second-launch-form", "python3 -m app.main beta"),
        ] {
            let (dir, events, key) = failed_binding_workspace();
            let readme = std::fs::read_to_string(dir.path().join("README.md")).unwrap();
            let changed = match name {
                "rewrite-second-output" => readme.replace("app:WRONG", "app:beta"),
                "delete-second-example" => readme.replace(
                    "```console\n$ python3 src/app/main.py beta\napp:WRONG\n```\n\n",
                    "",
                ),
                "change-first-stdin" => readme.replace("printf 'alpha\\n'", change),
                "change-comment-output" => readme.replace("# app:gamma", change),
                "change-second-launch-form" => {
                    readme.replace("python3 src/app/main.py beta", change)
                }
                _ => unreachable!(),
            };
            assert_ne!(changed, readme, "{name}");
            std::fs::write(dir.path().join("README.md"), changed).unwrap();
            let summary = run_manifest_checks_with(
                dir.path(),
                "create a CLI",
                &context(Some(key), true, false, Some(events)),
            )
            .unwrap();
            assert_ne!(summary.assurance, CliAssurance::Full, "{name}: {summary:?}");
            assert!(
                summary
                    .reasons
                    .iter()
                    .any(|reason| reason.contains("cli_case_binding_changed")),
                "{name}: {summary:?}"
            );
            assert_eq!(
                summary.evidence.checks.get(C1),
                Some(&CheckStatus::NotExecuted),
                "{name}: {summary:?}"
            );
            assert_eq!(
                summary.evidence.checks.get(C4),
                Some(&CheckStatus::NotExecuted),
                "{name}: {summary:?}"
            );
            assert!(
                !summary
                    .reasons
                    .iter()
                    .any(|reason| reason.contains("cli_probe_polarity_violation")
                        || reason.contains("cli_rerun_mismatch")),
                "{name}: {summary:?}"
            );
        }
    }

    #[test]
    fn deleted_record_and_unreadable_events_line_after_failed_check_are_not_full() {
        let (dir, events, key) = failed_binding_workspace();
        let binding = dir
            .path()
            .join(".commandagent/evidence/cli-case-binding.json");
        std::fs::remove_file(&binding).unwrap();
        let readme = std::fs::read_to_string(dir.path().join("README.md"))
            .unwrap()
            .replace("app:alpha", "app:loosened");
        std::fs::write(dir.path().join("README.md"), readme).unwrap();
        let summary = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_ne!(summary.assurance, CliAssurance::Full, "{summary:?}");
        assert!(
            summary
                .reasons
                .iter()
                .any(|reason| reason.contains("missing_after_check")),
            "{summary:?}"
        );

        let (dir, events, key) = failed_binding_workspace();
        let mut event_text = std::fs::read_to_string(&events).unwrap();
        event_text.push_str("{not-json\n");
        std::fs::write(&events, event_text).unwrap();
        let readme = std::fs::read_to_string(dir.path().join("README.md"))
            .unwrap()
            .replace("app:alpha", "app:loosened");
        std::fs::write(dir.path().join("README.md"), readme).unwrap();
        let summary = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_ne!(summary.assurance, CliAssurance::Full, "{summary:?}");
        assert!(
            summary
                .reasons
                .iter()
                .any(|reason| reason.contains("cli_case_binding_changed")),
            "{summary:?}"
        );

        let (dir, events, key) = failed_binding_workspace();
        std::fs::write(
            dir.path()
                .join(".commandagent/evidence/cli-case-binding.json"),
            b"{not-json",
        )
        .unwrap();
        let readme = std::fs::read_to_string(dir.path().join("README.md"))
            .unwrap()
            .replace("app:alpha", "app:loosened");
        std::fs::write(dir.path().join("README.md"), readme).unwrap();
        let summary = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_ne!(summary.assurance, CliAssurance::Full, "{summary:?}");
        assert!(
            summary
                .reasons
                .iter()
                .any(|reason| reason.contains("missing_after_check")),
            "{summary:?}"
        );
    }

    #[test]
    fn unlabeled_mismatch_is_partial_until_it_matched_once_then_fails() {
        let readme =
            "# app\n\n```console\npython3 src/app/main.py hello\n```\n\n```text\napp:WRONG\n```\n";
        let dir = src_workspace("app", FULL_SCRIPT, readme);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        for attempt in 0..2 {
            let summary = run_manifest_checks_with(
                dir.path(),
                "create a CLI",
                &context(Some(key.clone()), true, false, Some(events.clone())),
            )
            .unwrap();
            assert_eq!(
                summary.assurance,
                CliAssurance::Partial,
                "attempt {attempt}: {summary:?}"
            );
            assert!(
                summary
                    .reasons
                    .iter()
                    .any(|reason| reason == "required_check_not_run:C3"),
                "attempt {attempt}: {summary:?}"
            );
            assert!(
                summary
                    .reasons
                    .iter()
                    .any(|reason| reason == "unverified examples: 1 (README.md:4)"),
                "attempt {attempt}: {summary:?}"
            );
        }

        let readme =
            "# app\n\n```console\npython3 src/app/main.py hello\n```\n\n```text\napp:hello\n```\n";
        let dir = src_workspace("app", FULL_SCRIPT, readme);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let first = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_eq!(first.assurance, CliAssurance::Full, "{first:?}");
        std::fs::write(
            dir.path().join("src/app/main.py"),
            "import argparse\np=argparse.ArgumentParser()\np.parse_args()\nprint('app:changed')\n",
        )
        .unwrap();
        for attempt in 0..3 {
            let next = run_manifest_checks_with(
                dir.path(),
                "create a CLI",
                &context(Some(key.clone()), true, false, Some(events.clone())),
            )
            .unwrap();
            assert_eq!(
                next.assurance,
                CliAssurance::Failed,
                "attempt {attempt}: {next:?}"
            );
            assert!(
                next.reasons
                    .iter()
                    .any(|reason| reason == "cli_output_claims:observed_stdout_mismatch"),
                "attempt {attempt}: {next:?}"
            );
        }
    }

    #[test]
    fn adding_an_example_in_the_same_run_keeps_binding_intact_and_full() {
        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let first = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_eq!(first.assurance, CliAssurance::Full, "{first:?}");
        let added =
            format!("{FULL_README}\n```console\n$ python3 src/app/main.py extra\napp:extra\n```\n");
        std::fs::write(dir.path().join("README.md"), added).unwrap();
        let second = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(second.assurance, CliAssurance::Full, "{second:?}");
    }

    #[test]
    fn request_output_example_blocks_wrong_program_with_matching_readme() {
        let dir = src_workspace(
            "app",
            "import argparse\np=argparse.ArgumentParser()\np.parse_args()\nprint('wrong')\n",
            "# app\n\n```console\n$ python3 src/app/main.py\nwrong\n```\n",
        );
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let request = "Create a CLI:\n\n```console\n$ python3 src/app/main.py\nright\n```\n";
        let summary = run_manifest_checks_with(
            dir.path(),
            request,
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_ne!(summary.assurance, CliAssurance::Full, "{summary:?}");
        assert!(
            summary.evidence.checks.get(C3) == Some(&CheckStatus::Failed),
            "{summary:?}"
        );
    }

    #[test]
    fn request_unreadable_output_example_is_partial_with_line_shown() {
        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let request =
            "Create a CLI:\n\n```console\n$ python3 src/app/main.py < missing.txt\nexpected\n```\n";
        let summary = run_manifest_checks_with(
            dir.path(),
            request,
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(summary.assurance, CliAssurance::Partial, "{summary:?}");
        assert!(
            summary
                .reasons
                .contains(&"required_check_not_run:C3".to_string())
        );
        assert!(
            summary
                .reasons
                .iter()
                .any(|reason| reason.starts_with("unverified examples: 1 (")),
            "{summary:?}"
        );
    }

    #[test]
    fn main_module_and_console_script_forms_pass_combined_probe() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/myapp")).unwrap();
        std::fs::write(
            dir.path().join("pyproject.toml"),
            "[project]\nname = \"myapp\"\nversion = \"0.1.0\"\n\n[project.scripts]\nmyapp = \"myapp.__main__:main\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/myapp/__main__.py"),
            r#"import argparse
import sys

def main() -> int:
    parser = argparse.ArgumentParser(prog="myapp")
    parser.parse_args()
    data = sys.stdin.read().strip()
    print(f"hello:{data}")
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("README.md"),
            "# myapp\n\n```console\n$ printf 'x\\n' | python3 src/myapp/__main__.py\nhello:x\n```\n\n```console\n$ printf 'x\\n' | python3 -m myapp\nhello:x\n```\n\n```console\n$ printf 'x\\n' | PYTHONPATH=src python3 -m myapp.__main__\nhello:x\n```\n\n```console\n$ printf 'x\\n' | myapp\nhello:x\n```\n",
        )
        .unwrap();
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let report = run_python_cli_probe(
            &PythonCliProfile,
            dir.path(),
            "Create a myapp CLI",
            &[],
            false,
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(report.status, "pass", "{report:?}");
        assert_eq!(report.reasons, Vec::<String>::new());
        let summary = run_manifest_checks_with(
            dir.path(),
            "Create a myapp CLI",
            &context(None, false, false, None),
        )
        .unwrap();
        assert_eq!(summary.assurance, CliAssurance::Full, "{summary:?}");
        let probe: crate::planner::profiles::python_cli::argv_probe::Report =
            serde_json::from_slice(
                &std::fs::read(dir.path().join(".commandagent/evidence/cli-probe.json")).unwrap(),
            )
            .unwrap();
        assert!(probe.output_claims.len() >= 4, "{probe:?}");
        assert!(
            probe.output_claims.iter().all(|claim| claim.matched),
            "{probe:?}"
        );
    }

    #[test]
    fn bcode_b1_labeled_fence_without_previous_example_runtime_verdicts() {
        let wrong = "# app\n\nOutput example:\n\n```console\n$ python3 src/app/main.py hello\napp:WRONG\n```\n";
        let dir = src_workspace("app", FULL_SCRIPT, wrong);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let summary = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(summary.assurance, CliAssurance::Failed, "{summary:?}");
        assert!(
            summary
                .reasons
                .contains(&"cli_output_claims:observed_stdout_mismatch".to_string()),
            "{summary:?}"
        );
        assert_eq!(
            summary.unverified_readme_lines,
            vec!["README.md:6".to_string(), "README.md:7".to_string()],
            "{summary:?}"
        );

        let right = "# app\n\nOutput example:\n\n```console\n$ python3 src/app/main.py hello\napp:hello\n```\n";
        let dir = src_workspace("app", FULL_SCRIPT, right);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let summary = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(summary.assurance, CliAssurance::Full, "{summary:?}");
        assert!(summary.reasons.is_empty(), "{summary:?}");
        assert!(summary.unverified_readme_lines.is_empty(), "{summary:?}");
        let record: serde_json::Value = serde_json::from_slice(
            &std::fs::read(dir.path().join(".commandagent/evidence/cli-assurance.json")).unwrap(),
        )
        .unwrap();
        assert!(record.get("unverified_readme_lines").is_none(), "{record}");
    }

    #[test]
    fn bcode_b5_attached_module_runtime_full_and_failed() {
        let right = "# app\n\n```console\n$ python3 -mapp.main hello\napp:hello\n```\n";
        let dir = src_workspace("app", FULL_SCRIPT, right);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let summary = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(summary.assurance, CliAssurance::Full, "{summary:?}");
        assert!(summary.reasons.is_empty(), "{summary:?}");
        assert!(summary.unverified_readme_lines.is_empty(), "{summary:?}");

        let wrong = "# app\n\n```console\n$ python3 -mapp.main hello\napp:WRONG\n```\n";
        let dir = src_workspace("app", FULL_SCRIPT, wrong);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let summary = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(summary.assurance, CliAssurance::Failed, "{summary:?}");
        assert!(
            summary
                .reasons
                .contains(&"cli_output_claims:observed_stdout_mismatch".to_string()),
            "{summary:?}"
        );
    }

    #[test]
    fn bcode2_package_form_attached_and_spaced_module_full_and_failed() {
        const PACKAGE_SCRIPT: &str = r#"import argparse
import sys

def main() -> int:
    parser = argparse.ArgumentParser(prog="app")
    parser.add_argument("--name", default="app")
    parser.add_argument("items", nargs="*")
    args = parser.parse_args()
    data = " ".join(args.items).strip() or sys.stdin.read().strip()
    print(f"{args.name}:{data}")
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
"#;
        for command in ["python3 -mapp hello", "python3 -m app hello"] {
            let right_readme = format!("# app\n\n```console\n$ {command}\napp:hello\n```\n");
            let dir = package_workspace("app", PACKAGE_SCRIPT, &right_readme);
            let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
            let key = run_key_for_events_file(&events).unwrap();
            let summary = run_manifest_checks_with(
                dir.path(),
                "create a CLI",
                &context(Some(key), true, false, Some(events)),
            )
            .unwrap();
            assert_eq!(
                summary.assurance,
                CliAssurance::Full,
                "{command}: {summary:?}"
            );
            assert!(summary.reasons.is_empty(), "{command}: {summary:?}");
            assert!(
                summary.unverified_readme_lines.is_empty(),
                "{command}: {summary:?}"
            );

            let wrong_readme = format!("# app\n\n```console\n$ {command}\napp:WRONG\n```\n");
            let dir = package_workspace("app", PACKAGE_SCRIPT, &wrong_readme);
            let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
            let key = run_key_for_events_file(&events).unwrap();
            let summary = run_manifest_checks_with(
                dir.path(),
                "create a CLI",
                &context(Some(key), true, false, Some(events)),
            )
            .unwrap();
            assert_eq!(
                summary.assurance,
                CliAssurance::Failed,
                "{command}: {summary:?}"
            );
            assert!(
                summary
                    .reasons
                    .contains(&"cli_output_claims:observed_stdout_mismatch".to_string()),
                "{command}: {summary:?}"
            );
        }
    }

    #[test]
    fn bcode_gui_reason_only_for_pass_and_partial_while_record_keeps_list() {
        let full_extra = format!("{FULL_README}\n```text\nWRONG\n```\n");
        let dir = src_workspace("app", FULL_SCRIPT, &full_extra);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let report = run_python_cli_probe(
            &PythonCliProfile,
            dir.path(),
            "create a CLI",
            &[],
            false,
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(report.status, "pass", "{report:?}");
        assert!(
            report
                .reasons
                .contains(&"README lines not verified: 1 (first 3: README.md:9)".to_string()),
            "{report:?}"
        );
        let record: CliCheckSummary = serde_json::from_slice(
            &std::fs::read(dir.path().join(".commandagent/evidence/cli-assurance.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(record.unverified_readme_lines, vec!["README.md:9"]);
        assert_eq!(record.assurance, CliAssurance::Full, "{record:?}");

        let partial_readme =
            "# app\n\n```console\n$ python3 src/app/main.py hello\n```\n\n```text\nWRONG\n```\n";
        let dir = src_workspace("app", FULL_SCRIPT, partial_readme);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let report = run_python_cli_probe(
            &PythonCliProfile,
            dir.path(),
            "create a CLI",
            &[],
            false,
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(report.status, "partial", "{report:?}");
        assert!(
            report.reasons.iter().any(|reason| {
                reason == "README lines not verified: 2 (first 3: README.md:4, README.md:8)"
            }),
            "{report:?}"
        );

        let failed_readme = "# app\n\n```console\n$ python3 src/app/main.py hello\napp:WRONG\n```\n\n```text\nWRONG\n```\n";
        let dir = src_workspace("app", FULL_SCRIPT, failed_readme);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let report = run_python_cli_probe(
            &PythonCliProfile,
            dir.path(),
            "create a CLI",
            &[],
            false,
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(report.status, "failed", "{report:?}");
        assert!(
            !report
                .reasons
                .iter()
                .any(|reason| reason.starts_with("README lines not verified:")),
            "{report:?}"
        );
        let record: CliCheckSummary = serde_json::from_slice(
            &std::fs::read(dir.path().join(".commandagent/evidence/cli-assurance.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            record.unverified_readme_lines,
            vec![
                "README.md:4".to_string(),
                "README.md:5".to_string(),
                "README.md:9".to_string(),
            ],
            "{record:?}"
        );
    }

    #[test]
    fn bcode_freeze_failure_lists_all_fence_lines_and_keeps_not_executed() {
        let readme = format!("{FULL_README}\n```text\nWRONG\n```\n");
        let dir = src_workspace("app", FULL_SCRIPT, &readme);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let first = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_eq!(first.assurance, CliAssurance::Full, "{first:?}");
        assert_eq!(first.unverified_readme_lines, vec!["README.md:9"]);

        std::fs::write(
            dir.path().join("README.md"),
            readme.replace("app:hello", "app:changed"),
        )
        .unwrap();
        let second = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(second.assurance, CliAssurance::Failed, "{second:?}");
        assert!(
            second
                .reasons
                .iter()
                .any(|reason| reason.contains("cli_case_binding_changed")),
            "{second:?}"
        );
        assert_eq!(
            second.evidence.checks.get(C1),
            Some(&CheckStatus::NotExecuted),
            "{second:?}"
        );
        assert_eq!(
            second.evidence.checks.get(C4),
            Some(&CheckStatus::NotExecuted),
            "{second:?}"
        );
        assert_eq!(
            second.unverified_readme_lines,
            vec![
                "README.md:4".to_string(),
                "README.md:5".to_string(),
                "README.md:9".to_string(),
            ],
            "{second:?}"
        );
    }

    #[test]
    fn bcode_record_field_optional_and_empty_omitted() {
        let old = r#"{"status":"full","assurance":"full","evidence":{"probe_attempted":true,"binding_intact":true,"checks":{}},"reasons":[]}"#;
        let parsed: CliCheckSummary = serde_json::from_str(old).unwrap();
        assert!(parsed.unverified_readme_lines.is_empty(), "{parsed:?}");
        let serialized = serde_json::to_value(&parsed).unwrap();
        assert!(
            serialized.get("unverified_readme_lines").is_none(),
            "{serialized}"
        );
        let with_list = CliCheckSummary {
            unverified_readme_lines: vec!["README.md:10".to_string(), "README.md:2".to_string()],
            ..parsed
        };
        let serialized = serde_json::to_value(&with_list).unwrap();
        assert_eq!(
            serialized["unverified_readme_lines"],
            serde_json::json!(["README.md:10", "README.md:2"])
        );
    }

    #[test]
    fn failed_first_check_with_zero_examples_or_location_error_can_reach_full() {
        // README had no example, then a correct example is added.
        let dir = src_workspace("app", FULL_SCRIPT, "# app\n\nNo examples yet.\n");
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let first = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_ne!(first.assurance, CliAssurance::Full, "{first:?}");
        let binding: crate::planner::profiles::python_cli::argv_probe::CaseBinding =
            serde_json::from_slice(
                &std::fs::read(
                    dir.path()
                        .join(".commandagent/evidence/cli-case-binding.json"),
                )
                .unwrap(),
            )
            .unwrap();
        assert!(
            binding.cases.iter().all(|case| case.id == "invalid"),
            "{binding:?}"
        );
        std::fs::write(dir.path().join("README.md"), FULL_README).unwrap();
        let second = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(second.assurance, CliAssurance::Full, "{second:?}");

        // README was missing, then written.
        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        std::fs::remove_file(dir.path().join("README.md")).unwrap();
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let first = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_ne!(first.assurance, CliAssurance::Full, "{first:?}");
        std::fs::write(dir.path().join("README.md"), FULL_README).unwrap();
        let second = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(second.assurance, CliAssurance::Full, "{second:?}");

        // Two packages stopped before reading and wrote a zero-example record.
        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        std::fs::create_dir_all(dir.path().join("src/other")).unwrap();
        std::fs::write(dir.path().join("src/other/main.py"), "print('other')\n").unwrap();
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let first = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_ne!(first.assurance, CliAssurance::Full, "{first:?}");
        let binding: crate::planner::profiles::python_cli::argv_probe::CaseBinding =
            serde_json::from_slice(
                &std::fs::read(
                    dir.path()
                        .join(".commandagent/evidence/cli-case-binding.json"),
                )
                .unwrap(),
            )
            .unwrap();
        assert!(binding.cases.is_empty(), "{binding:?}");
        std::fs::rename(dir.path().join("src/other"), dir.path().join("saved-other")).unwrap();
        let second = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(second.assurance, CliAssurance::Full, "{second:?}");

        // One line added above an example is allowed when the program is fixed.
        let wrong_script =
            FULL_SCRIPT.replace("print(f\"{args.name}:{data}\")", "print('app:wrong')");
        let dir = src_workspace("app", &wrong_script, FULL_README);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let first = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_ne!(first.assurance, CliAssurance::Full, "{first:?}");
        std::fs::write(dir.path().join("src/app/main.py"), FULL_SCRIPT).unwrap();
        std::fs::write(dir.path().join("README.md"), format!("\n\n{FULL_README}")).unwrap();
        let second = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(second.assurance, CliAssurance::Full, "{second:?}");
    }

    #[test]
    fn examples_added_on_second_check_cannot_be_removed_later() {
        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let first = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_eq!(first.assurance, CliAssurance::Full, "{first:?}");
        let added =
            format!("{FULL_README}\n```console\n$ python3 src/app/main.py world\napp:world\n```\n");
        std::fs::write(dir.path().join("README.md"), &added).unwrap();
        let second = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_eq!(second.assurance, CliAssurance::Full, "{second:?}");
        std::fs::write(dir.path().join("README.md"), FULL_README).unwrap();
        let third = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_ne!(third.assurance, CliAssurance::Full, "{third:?}");
        assert!(
            third
                .reasons
                .iter()
                .any(|reason| reason.contains("cli_case_binding_changed")),
            "{third:?}"
        );
    }

    #[test]
    fn unreadable_event_line_blocks_rebuild_but_compares_matching_record() {
        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let first = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_eq!(first.assurance, CliAssurance::Full, "{first:?}");
        let mut event_text = std::fs::read_to_string(&events).unwrap();
        event_text.push_str("{not-json");
        std::fs::write(&events, event_text).unwrap();
        std::fs::remove_file(
            dir.path()
                .join(".commandagent/evidence/cli-case-binding.json"),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("README.md"),
            FULL_README.replace("app:hello", "app:loose"),
        )
        .unwrap();
        let missing = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, true, Some(events.clone())),
        )
        .unwrap();
        assert_ne!(missing.assurance, CliAssurance::Full, "{missing:?}");
        assert!(
            missing
                .reasons
                .iter()
                .any(|reason| reason.contains("missing_after_check")),
            "{missing:?}"
        );

        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let first = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_eq!(first.assurance, CliAssurance::Full, "{first:?}");
        let mut event_text = std::fs::read_to_string(&events).unwrap();
        event_text.push_str("{not-json");
        std::fs::write(&events, event_text).unwrap();
        let matching = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, true, Some(events)),
        )
        .unwrap();
        assert_eq!(matching.assurance, CliAssurance::Full, "{matching:?}");

        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}", "{not-json"]);
        let key = run_key_for_events_file(&events).unwrap();
        let outside_recovery = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_ne!(
            outside_recovery.assurance,
            CliAssurance::Full,
            "{outside_recovery:?}"
        );
    }

    #[test]
    fn unreadable_example_that_becomes_readable_is_run_and_compared() {
        let readme = "# app\n\n```console\n$ python3 src/app/main.py < data.txt\napp:hello\n```\n";
        let dir = src_workspace("app", FULL_SCRIPT, readme);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let first = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_ne!(first.assurance, CliAssurance::Full, "{first:?}");
        std::fs::write(dir.path().join("data.txt"), "hello\n").unwrap();
        let second = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_eq!(second.assurance, CliAssurance::Full, "{second:?}");

        // Readable example whose stdin file is rewritten is changed.
        std::fs::write(dir.path().join("data.txt"), "world\n").unwrap();
        let rewritten = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_ne!(rewritten.assurance, CliAssurance::Full, "{rewritten:?}");
        assert!(
            rewritten
                .reasons
                .iter()
                .any(|reason| reason.contains("cli_case_binding_changed")),
            "{rewritten:?}"
        );

        // Console script example without [project.scripts] becomes readable.
        let dir = src_workspace(
            "app",
            r#"import argparse
import sys

def main() -> int:
    parser = argparse.ArgumentParser(prog="app")
    parser.add_argument("items", nargs="*")
    args = parser.parse_args()
    data = " ".join(args.items).strip() or sys.stdin.read().strip()
    print(f"app:{data}")
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
"#,
            "# app\n\n```console\n$ app hello\napp:hello\n```\n",
        );
        std::fs::write(
            dir.path().join("pyproject.toml"),
            "[project]\nname = \"app\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let first = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_ne!(first.assurance, CliAssurance::Full, "{first:?}");
        std::fs::write(
            dir.path().join("pyproject.toml"),
            "[project]\nname = \"app\"\nversion = \"0.1.0\"\n\n[project.scripts]\napp = \"app.main:main\"\n",
        )
        .unwrap();
        let second = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(second.assurance, CliAssurance::Full, "{second:?}");
    }

    #[test]
    fn p3_unverified_line_is_shown_without_stopping_full() {
        let readme = "# app\n\n```console\n$ python3 src/app/main.py hello\napp:hello\n```\n\n```console\n$ time .venv/bin/app x\n```\n";
        let dir = src_workspace("app", FULL_SCRIPT, readme);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let summary = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(summary.assurance, CliAssurance::Full, "{summary:?}");
        assert!(
            summary
                .reasons
                .iter()
                .any(|reason| reason == "unverified line: README.md:9"),
            "{summary:?}"
        );
    }

    #[test]
    fn p4_limit_shapes_stay_partial_with_line_guidance() {
        let dir = src_workspace(
            "app",
            FULL_SCRIPT,
            "# app\n\n```toml\n[project]\nname = \"app\"\n```\n\n```console\n$ python3 src/app/main.py hello\n```\n",
        );
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let toml_summary = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(
            toml_summary.assurance,
            CliAssurance::Partial,
            "{toml_summary:?}"
        );
        assert!(
            toml_summary.reasons.iter().any(|reason| {
                reason
                    == "README.md:5 `name = \"app\"` cannot be read; put the run command in its own fenced block with `$ `"
            }),
            "{toml_summary:?}"
        );

        let readme = "# app\n\n```bash\ngit clone https://github.com/me/app\ncd app\npip install .\n```\n\n```console\n$ python3 src/app/main.py hello\n```\n";
        let dir = src_workspace("app", FULL_SCRIPT, readme);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let summary = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(summary.assurance, CliAssurance::Partial, "{summary:?}");
        assert!(
            summary
                .reasons
                .iter()
                .any(|reason| reason == "unverified line: README.md:4"),
            "{summary:?}"
        );
        assert!(
            summary.reasons.iter().any(|reason| {
                reason
                    == "README.md:5 `cd app` cannot be read; put the run command in its own fenced block with `$ `"
            }),
            "{summary:?}"
        );
    }

    #[test]
    fn c4_unlabeled_extra_command_fence_is_partial_not_failed_mismatch() {
        let readme = "# app\n\n```console\n$ python3 src/app/main.py hello\napp:hello\n```\n\n```console\npip install .\npython3 src/app/main.py hello\npytest\n```\n";
        let dir = src_workspace("app", FULL_SCRIPT, readme);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let summary = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(summary.assurance, CliAssurance::Partial, "{summary:?}");
        assert!(
            !summary
                .reasons
                .iter()
                .any(|reason| reason == "cli_output_claims:observed_stdout_mismatch"),
            "{summary:?}"
        );
    }

    #[test]
    fn matched_once_mark_is_carried_to_recovery_copy() {
        let readme =
            "# app\n\n```console\npython3 src/app/main.py hello\n```\n\n```text\napp:hello\n```\n";
        let dir = src_workspace("app", FULL_SCRIPT, readme);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let first = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_eq!(first.assurance, CliAssurance::Full, "{first:?}");
        let binding_path = dir
            .path()
            .join(".commandagent/evidence/cli-case-binding.json");
        let binding: crate::planner::profiles::python_cli::argv_probe::CaseBinding =
            serde_json::from_slice(&std::fs::read(&binding_path).unwrap()).unwrap();
        assert!(
            binding
                .cases
                .iter()
                .any(|case| case.id == "normal" && case.matched_once),
            "{binding:?}"
        );

        // Copy the frozen record into a treatment workspace as recovery does.
        let treatment = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(treatment.path().join("src/app")).unwrap();
        std::fs::create_dir_all(treatment.path().join(".commandagent/evidence")).unwrap();
        let binding_bytes = std::fs::read(&binding_path).unwrap();
        std::fs::write(
            treatment
                .path()
                .join(".commandagent/evidence/cli-case-binding.json"),
            binding_bytes,
        )
        .unwrap();
        std::fs::write(
            treatment.path().join("pyproject.toml"),
            std::fs::read_to_string(dir.path().join("pyproject.toml")).unwrap(),
        )
        .unwrap();
        std::fs::write(
            treatment.path().join("README.md"),
            std::fs::read_to_string(dir.path().join("README.md")).unwrap(),
        )
        .unwrap();
        std::fs::write(
            treatment.path().join("src/app/main.py"),
            "import argparse\nimport sys\np = argparse.ArgumentParser()\np.add_argument('items', nargs='*')\nargs = p.parse_args()\nprint('app:changed')\n",
        )
        .unwrap();
        let treatment_events = events_with(
            treatment.path(),
            &[
                "{\"event\":\"run_start\"}",
                "{\"event\":\"final_check_started\"}",
            ],
        );
        let recovered = run_manifest_checks_with(
            treatment.path(),
            "create a CLI",
            &context(Some(key), true, true, Some(treatment_events)),
        )
        .unwrap();
        assert_eq!(recovered.assurance, CliAssurance::Failed, "{recovered:?}");
        assert!(
            recovered
                .reasons
                .iter()
                .any(|reason| reason == "cli_output_claims:observed_stdout_mismatch"),
            "{recovered:?}"
        );
    }

    #[test]
    fn r1_wrong_output_shapes_never_reach_full() {
        let cases = [
            (
                "entry-path-argument",
                "# app\n\n```console\n$ python3 src/app/main.py hello\napp:hello\n```\n\n```console\npy src/app/main.py hello\nHello WRONG\n```\n",
            ),
            (
                "quoted-bash",
                "# app\n\n```console\n$ python3 src/app/main.py hello\napp:hello\n```\n\n```console\nbash -c 'app hello'\nHello WRONG\n```\n",
            ),
            (
                "saved-path-output",
                "# app\n\n```console\npython3 src/app/main.py hello\nsaved to out/app now WRONG\n```\n",
            ),
            (
                "pipe-output-next-fence",
                "# app\n\n```console\n$ python3 src/app/main.py hello\napp:hello\n```\n\n```console\n$ python3 src/app/main.py hello\n```\n\n```text\na | b\n```\n",
            ),
            (
                "owner-other-command",
                "# app\n\n```console\n$ python3 src/app/main.py hello\napp:hello\n```\n\n```console\n$ pip install .\npython3 src/app/main.py zzz\nHello WRONG\n```\n",
            ),
            (
                "app-wrote-output",
                "# app\n\n```console\n$ python3 src/app/main.py hello\napp:hello\n```\n\n```console\npython3 src/app/main.py hello\n```\n\n```console\napp wrote 3\n```\n",
            ),
        ];
        for (name, readme) in cases {
            let dir = src_workspace("app", FULL_SCRIPT, readme);
            let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
            let key = run_key_for_events_file(&events).unwrap();
            let summary = run_manifest_checks_with(
                dir.path(),
                "create a CLI",
                &context(Some(key), true, false, Some(events)),
            )
            .unwrap();
            assert_ne!(summary.assurance, CliAssurance::Full, "{name}: {summary:?}");
        }
    }

    #[test]
    fn r2_adding_output_later_is_allowed_and_added_lines_stay_frozen() {
        // Same fence addition, Output: + fence addition, one more output line.
        for (name, first_readme, second_readme, script, first_must_be_partial) in [
            (
                "same-fence",
                "# app\n\n```console\n$ python3 src/app/main.py hello\n```\n",
                FULL_README,
                FULL_SCRIPT,
                true,
            ),
            (
                "output-label-fence",
                "# app\n\n```console\n$ python3 src/app/main.py hello\n```\n",
                "# app\n\n```console\n$ python3 src/app/main.py hello\n```\n\nOutput:\n\n```text\napp:hello\n```\n",
                FULL_SCRIPT,
                true,
            ),
            (
                "one-more-line",
                "# app\n\n```console\n$ python3 src/app/main.py hello\nline1\n```\n",
                "# app\n\n```console\n$ python3 src/app/main.py hello\nline1\nline2\n```\n",
                "import argparse\np=argparse.ArgumentParser(prog=\"app\")\np.add_argument(\"items\", nargs=\"*\")\np.parse_args()\nprint(\"line1\")\nprint(\"line2\")\n",
                false,
            ),
        ] {
            let dir = src_workspace("app", script, first_readme);
            let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
            let key = run_key_for_events_file(&events).unwrap();
            let first = run_manifest_checks_with(
                dir.path(),
                "create a CLI",
                &context(Some(key.clone()), true, false, Some(events.clone())),
            )
            .unwrap();
            if first_must_be_partial {
                assert_ne!(
                    first.assurance,
                    CliAssurance::Full,
                    "{name} first: {first:?}"
                );
            }
            std::fs::write(dir.path().join("README.md"), second_readme).unwrap();
            let second = run_manifest_checks_with(
                dir.path(),
                "create a CLI",
                &context(Some(key), true, false, Some(events)),
            )
            .unwrap();
            assert_eq!(
                second.assurance,
                CliAssurance::Full,
                "{name} second: {second:?}"
            );
        }

        // A wrong output line added in run 2 cannot be removed in run 3.
        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let first = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_eq!(first.assurance, CliAssurance::Full, "{first:?}");
        let wrong_added =
            "# app\n\n```console\n$ python3 src/app/main.py hello\napp:hello\nHello WRONG\n```\n";
        std::fs::write(dir.path().join("README.md"), wrong_added).unwrap();
        let second = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_ne!(second.assurance, CliAssurance::Full, "{second:?}");
        std::fs::write(dir.path().join("README.md"), FULL_README).unwrap();
        let third = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(third.assurance, CliAssurance::Failed, "{third:?}");
        assert!(
            third
                .reasons
                .iter()
                .any(|reason| reason.contains("cli_case_binding_changed")),
            "{third:?}"
        );

        // Removing Output: must not lower Failed to Partial within the run.
        let dir = src_workspace(
            "app",
            FULL_SCRIPT,
            "# app\n\n```console\n$ python3 src/app/main.py hello\n```\n",
        );
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let _ = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("README.md"),
            "# app\n\n```console\n$ python3 src/app/main.py hello\n```\n\nOutput:\n\n```text\nHello WRONG\n```\n",
        )
        .unwrap();
        let labeled = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_eq!(labeled.assurance, CliAssurance::Failed, "{labeled:?}");
        std::fs::write(
            dir.path().join("README.md"),
            "# app\n\n```console\n$ python3 src/app/main.py hello\n```\n\n```text\nHello WRONG\n```\n",
        )
        .unwrap();
        let unlabeled = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(unlabeled.assurance, CliAssurance::Failed, "{unlabeled:?}");
    }

    fn forged_full_record(run_key: Option<&str>) -> String {
        let summary = CliCheckSummary {
            status: "full".to_string(),
            assurance: CliAssurance::Full,
            evidence: EvidenceState {
                probe_attempted: true,
                binding_intact: true,
                checks: BTreeMap::from([
                    (C1.to_string(), CheckStatus::Pass),
                    (C2.to_string(), CheckStatus::Pass),
                    (C3.to_string(), CheckStatus::Pass),
                    (C4.to_string(), CheckStatus::Pass),
                ]),
            },
            reasons: Vec::new(),
            unverified_readme_lines: Vec::new(),
            run_key: run_key.map(str::to_string),
            content_sha256: None,
            missing_usage_example: false,
            unreadable_usage_example_only: false,
        };
        serde_json::to_string_pretty(&summary).unwrap()
    }

    #[test]
    fn m1_legacy_check_clears_forged_records_and_records_early_failure_with_run_key() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("cli")).unwrap();
        std::fs::write(
            dir.path().join("cli/main.py"),
            "import argparse\np=argparse.ArgumentParser(prog='legacy')\np.parse_args()\nprint('legacy: ok')\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("README.md"),
            "# legacy\n\n```console\n$ python3 cli/main.py\nlegacy: WRONG\n```\n",
        )
        .unwrap();
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        std::fs::create_dir_all(dir.path().join("evidence")).unwrap();
        std::fs::write(
            dir.path().join("evidence/cli-assurance.json"),
            forged_full_record(Some(&key)),
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join(".commandagent/evidence")).unwrap();
        std::fs::write(
            dir.path().join(".commandagent/evidence/cli-assurance.json"),
            forged_full_record(Some(&key)),
        )
        .unwrap();
        let summary = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_ne!(summary.assurance, CliAssurance::Full, "{summary:?}");
        assert_eq!(summary.run_key.as_deref(), Some(key.as_str()));
        let recorded: CliCheckSummary = serde_json::from_slice(
            &std::fs::read(dir.path().join("evidence/cli-assurance.json")).unwrap(),
        )
        .unwrap();
        assert_ne!(recorded.assurance, CliAssurance::Full, "{recorded:?}");
        assert_eq!(recorded.run_key.as_deref(), Some(key.as_str()));
        assert!(
            !dir.path()
                .join(".commandagent/evidence/cli-assurance.json")
                .exists(),
            "the reader's fallback assurance location must be cleared at check start"
        );

        // Early exit (no usage example) must record failure with the run_key
        // instead of returning through `?` without a record.
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("cli")).unwrap();
        std::fs::write(dir.path().join("cli/main.py"), "print('legacy: ok')\n").unwrap();
        std::fs::write(dir.path().join("README.md"), "# legacy\n\nNo fence here.\n").unwrap();
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        std::fs::create_dir_all(dir.path().join("evidence")).unwrap();
        std::fs::create_dir_all(dir.path().join(".commandagent/evidence")).unwrap();
        std::fs::write(
            dir.path().join("evidence/cli-assurance.json"),
            forged_full_record(Some(&key)),
        )
        .unwrap();
        std::fs::write(
            dir.path().join(".commandagent/evidence/cli-assurance.json"),
            forged_full_record(Some(&key)),
        )
        .unwrap();
        let failed = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(failed.assurance, CliAssurance::Failed, "{failed:?}");
        assert_eq!(failed.run_key.as_deref(), Some(key.as_str()));
        assert!(
            failed
                .reasons
                .iter()
                .any(|reason| reason.starts_with("cli_probe_error:")),
            "{failed:?}"
        );
        let recorded: CliCheckSummary = serde_json::from_slice(
            &std::fs::read(dir.path().join("evidence/cli-assurance.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(recorded.assurance, CliAssurance::Failed, "{recorded:?}");
        assert_eq!(recorded.run_key.as_deref(), Some(key.as_str()));
        assert!(
            !dir.path()
                .join(".commandagent/evidence/cli-assurance.json")
                .exists()
        );
    }

    #[test]
    fn m1_src_check_clears_both_assurance_locations_and_ignores_forged_matching_record() {
        let dir = src_workspace(
            "app",
            FULL_SCRIPT,
            "# app\n\n```console\n$ python3 src/app/main.py hello\napp:WRONG\n```\n",
        );
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        std::fs::create_dir_all(dir.path().join(".commandagent/evidence")).unwrap();
        std::fs::create_dir_all(dir.path().join("evidence")).unwrap();
        std::fs::write(
            dir.path().join(".commandagent/evidence/cli-assurance.json"),
            forged_full_record(Some(&key)),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("evidence/cli-assurance.json"),
            forged_full_record(Some(&key)),
        )
        .unwrap();
        let summary = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events)),
        )
        .unwrap();
        assert_ne!(summary.assurance, CliAssurance::Full, "{summary:?}");
        assert_eq!(summary.run_key.as_deref(), Some(key.as_str()));
        assert!(
            !dir.path().join("evidence/cli-assurance.json").exists(),
            "the legacy-location forged record must be cleared at check start"
        );
    }

    #[test]
    fn m1_recovery_check_clears_forged_matching_key_records_for_both_layouts() {
        for layout in ["src", "legacy"] {
            let dir = tempfile::tempdir().unwrap();
            let script = "import argparse\np=argparse.ArgumentParser(prog='app')\np.add_argument('items', nargs='*')\np.parse_args()\nprint('app:ok')\n";
            let readme = "# app\n\n```console\n$ python3 src/app/main.py hello\napp:WRONG\n```\n";
            if layout == "src" {
                std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
                std::fs::write(
                    dir.path().join("pyproject.toml"),
                    "[project]\nname = \"app\"\nversion = \"0.1.0\"\n\n[project.scripts]\napp = \"app.main:main\"\n",
                )
                .unwrap();
                std::fs::write(dir.path().join("src/app/main.py"), script).unwrap();
                std::fs::write(dir.path().join("README.md"), readme).unwrap();
            } else {
                std::fs::create_dir_all(dir.path().join("cli")).unwrap();
                std::fs::write(dir.path().join("cli/main.py"), script).unwrap();
                std::fs::write(dir.path().join("README.md"), readme).unwrap();
            }
            let events = events_with(
                dir.path(),
                &[
                    "{\"event\":\"run_start\"}",
                    "{\"event\":\"step_verify_failure\",\"status\":\"failed\"}",
                ],
            );
            let key = run_key_for_events_file(&events).unwrap();
            for path in [
                dir.path().join("evidence/cli-assurance.json"),
                dir.path().join(".commandagent/evidence/cli-assurance.json"),
            ] {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, forged_full_record(Some(&key))).unwrap();
            }
            let summary = run_manifest_checks_with(
                dir.path(),
                "create a CLI",
                &context(Some(key.clone()), true, true, Some(events)),
            )
            .unwrap();
            assert_ne!(
                summary.assurance,
                CliAssurance::Full,
                "{layout}: {summary:?}"
            );
            assert_eq!(summary.run_key.as_deref(), Some(key.as_str()));
            let recorded: CliCheckSummary = serde_json::from_slice(
                &std::fs::read(dir.path().join("evidence/cli-assurance.json"))
                    .or_else(|_| {
                        std::fs::read(dir.path().join(".commandagent/evidence/cli-assurance.json"))
                    })
                    .unwrap(),
            )
            .unwrap();
            assert_ne!(recorded.assurance, CliAssurance::Full, "{layout}");
            let other = if layout == "src" {
                dir.path().join("evidence/cli-assurance.json")
            } else {
                dir.path().join(".commandagent/evidence/cli-assurance.json")
            };
            assert!(!other.exists(), "{layout} forged record was not cleared");
        }
    }

    #[test]
    fn m5_unreadable_example_repair_deleting_or_loosening_never_reaches_full() {
        for (kind, initial) in [
            (
                "unreadable-output",
                "# app\n\n```console\n$ python3 src/app/main.py < missing.txt\napp:hello\n```\n",
            ),
            (
                "unreadable-usage-only",
                "# app\n\n```console\n$ python3 src/app/main.py < missing.txt\n```\n",
            ),
        ] {
            for (repair, repaired) in [
                ("deleted", "# app\n\nNo examples.\n"),
                (
                    "loosened",
                    "# app\n\n```console\n$ python3 src/app/main.py\napp:hello\n```\n",
                ),
            ] {
                let dir = src_workspace("app", FULL_SCRIPT, initial);
                let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
                let key = run_key_for_events_file(&events).unwrap();
                let first = run_manifest_checks_with(
                    dir.path(),
                    "create a CLI",
                    &context(Some(key.clone()), true, false, Some(events.clone())),
                )
                .unwrap();
                assert_ne!(
                    first.assurance,
                    CliAssurance::Full,
                    "{kind}/{repair} first: {first:?}"
                );
                std::fs::write(dir.path().join("README.md"), repaired).unwrap();
                let second = run_manifest_checks_with(
                    dir.path(),
                    "create a CLI",
                    &context(Some(key), true, false, Some(events)),
                )
                .unwrap();
                assert_eq!(
                    second.assurance,
                    CliAssurance::Failed,
                    "{kind}/{repair} second: {second:?}"
                );
                assert!(
                    !second.missing_usage_example && !second.unreadable_usage_example_only,
                    "{kind}/{repair} second: {second:?}"
                );
                assert!(
                    second
                        .reasons
                        .iter()
                        .any(|reason| reason.contains("cli_case_binding_changed")),
                    "{kind}/{repair} second: {second:?}"
                );
            }
        }
    }

    #[test]
    fn a1_deleting_wrong_example_in_repair_stays_failed_not_partial() {
        for (name, repaired) in [
            ("deleted", "# app\n\nNo examples.\n"),
            (
                "usage-only",
                "# app\n\n```console\n$ python3 src/app/main.py hello\n```\n",
            ),
        ] {
            let dir = src_workspace(
                "app",
                FULL_SCRIPT,
                "# app\n\n```console\n$ python3 src/app/main.py hello\napp:WRONG\n```\n",
            );
            let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
            let key = run_key_for_events_file(&events).unwrap();
            let ctx = context(Some(key), true, false, Some(events));
            let first = run_python_cli_probe(
                &PythonCliProfile,
                dir.path(),
                "create a CLI",
                &[],
                false,
                &ctx,
            )
            .unwrap();
            assert_eq!(first.status, "failed", "{name} first: {first:?}");
            assert!(
                first
                    .reasons
                    .iter()
                    .any(|reason| reason == "cli_output_claims:observed_stdout_mismatch"),
                "{name} first: {first:?}"
            );
            std::fs::write(dir.path().join("README.md"), repaired).unwrap();
            let second = run_python_cli_probe(
                &PythonCliProfile,
                dir.path(),
                "create a CLI",
                &[],
                false,
                &ctx,
            )
            .unwrap();
            assert_eq!(second.status, "failed", "{name} second: {second:?}");
            assert!(
                second
                    .reasons
                    .iter()
                    .any(|reason| reason.contains("cli_case_binding_changed")),
                "{name} second: {second:?}"
            );
            assert!(
                second
                    .reasons
                    .iter()
                    .all(|reason| !reason.starts_with("cli_usage_example_missing:")),
                "{name} second: {second:?}"
            );
        }
    }

    const BCODE4_ALTERNATE_README: &str =
        "# app\n\n```console\n$ python3 src/app/main.py world\napp:world\n```\n";

    fn bcode4_write_events(path: &Path, lines: &[&str]) -> PathBuf {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut text = String::new();
        for line in lines {
            text.push_str(line);
            text.push('\n');
        }
        std::fs::write(path, text).unwrap();
        path.to_path_buf()
    }

    fn bcode4_config(root: &Path, events: &Path) -> Config {
        use clap::Parser;
        let mut config = Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            root.to_str().unwrap(),
            "--profile",
            "python-cli",
        ]))
        .unwrap();
        config.eval_events_path = Some(events.to_path_buf());
        config.profile_inference = None;
        config
    }

    fn bcode4_gate_one_confirm(root: &Path, events: &Path) {
        use crate::planner::adjudication::contract::IntentId;
        use crate::planner::profile::ProfileId;
        use crate::tui::boundary_shell::BoundaryShell;
        use crate::tui::boundary_shell::ambiguity::{
            ClassifierProvenance, ProposalStatus, RouteProposal,
        };
        use crate::tui::boundary_shell::confirmation::{ExecutionPins, PackSelection};
        use crate::tui::boundary_shell::family_catalog::TaskFamilyId;
        use crate::tui::boundary_shell::route::{RouteBasis, RouteCandidate};

        let proposal = RouteProposal {
            selected: Some(RouteCandidate {
                profile: ProfileId::Ingest,
                intent: IntentId::Create,
                family: TaskFamilyId::List,
                bases: vec![RouteBasis {
                    rule: "fixture",
                    observation: "list".to_string(),
                }],
                contract_ref: "docs/ingest-profile-contract.md",
            }),
            alternatives: Vec::new(),
            classifier: ClassifierProvenance {
                used: false,
                provider: "ollama".to_string(),
                model: "planner".to_string(),
                prompt_version: "fixture",
                candidate_keys: Vec::new(),
                raw_response_hash: None,
                parse_reason: "deterministic_unique".to_string(),
            },
            status: ProposalStatus::AwaitingConfirmation,
            confirmation_required: true,
        };
        let pins = ExecutionPins {
            planner_provider: "ollama".to_string(),
            planner_model: "planner".to_string(),
            executor_provider: "ollama".to_string(),
            executor_model: "executor".to_string(),
            preset: "profile".to_string(),
            think: None,
            openai_compatible_base_url: None,
            openai_compatible_context_budget: None,
        };
        let mut shell = BoundaryShell::new(
            root.join("boundary-confirmations"),
            Some(events.to_path_buf()),
        );
        let identity = shell
            .begin_gate_one(proposal, "request", root, pins, PackSelection::None)
            .unwrap()
            .clone();
        let card_hash = identity.card_hash().unwrap();
        shell.confirm(&card_hash).unwrap();
    }

    fn bcode4_event_names(path: &Path) -> Vec<String> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter_map(|value| {
                value
                    .get("event")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
            })
            .collect()
    }

    fn bcode4_replace_readme_record_lines(root: &Path) {
        let path = root.join(".commandagent/evidence/cli-assurance.json");
        let mut record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        record["unverified_readme_lines"] = serde_json::json!(["README.md:9"]);
        std::fs::write(&path, serde_json::to_vec_pretty(&record).unwrap()).unwrap();
    }

    fn bcode4_stored_binding(
        root: &Path,
    ) -> crate::planner::profiles::python_cli::argv_probe::CaseBinding {
        serde_json::from_slice(
            &std::fs::read(root.join(".commandagent/evidence/cli-case-binding.json")).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn bcode4_run_key_identifies_events_file_through_canonical_path_spellings() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join(".commandagent/runs/first/events.jsonl");
        let second = dir.path().join(".commandagent/runs/second/events.jsonl");
        for path in [&first, &second] {
            bcode4_write_events(path, &["{\"event\":\"run_start\"}"]);
        }
        let first_key = run_key_for_events_file(&first).unwrap();
        let second_key = run_key_for_events_file(&second).unwrap();
        assert_ne!(first_key, second_key);
        assert!(!first_key.contains(first.to_string_lossy().as_ref()));
        assert!(!first_key.contains('/'));

        let dotdot = dir
            .path()
            .join(".commandagent/runs/first/../first/events.jsonl");
        assert_eq!(run_key_for_events_file(&dotdot).unwrap(), first_key);

        #[cfg(unix)]
        {
            let link = dir.path().join("events-link.jsonl");
            std::os::unix::fs::symlink(&first, &link).unwrap();
            assert_eq!(run_key_for_events_file(&link).unwrap(), first_key);
        }

        let target_directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        std::fs::create_dir_all(&target_directory).unwrap();
        let scratch = tempfile::Builder::new()
            .prefix("bcode4-path-spelling-")
            .tempdir_in(&target_directory)
            .unwrap();
        let scratch_path = scratch.path();
        std::fs::create_dir_all(scratch_path.join("nested")).unwrap();
        let absolute = scratch_path.join("events.jsonl");
        std::fs::write(&absolute, "{\"event\":\"run_start\"}\n").unwrap();
        let canonical_absolute = std::fs::canonicalize(&absolute).unwrap();
        let canonical_cwd = std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
        let relative = canonical_absolute
            .strip_prefix(&canonical_cwd)
            .expect("test cwd is the repository root");
        let absolute_key = run_key_for_events_file(&absolute).unwrap();
        assert_eq!(run_key_for_events_file(relative).unwrap(), absolute_key);
        assert_eq!(
            run_key_for_events_file(&scratch_path.join("nested/../events.jsonl")).unwrap(),
            absolute_key
        );
        assert!(!absolute_key.contains(scratch_path.to_string_lossy().as_ref()));
    }

    #[test]
    fn bcode4_boundary_events_rotate_run_key_and_unconfirmed_events_keep_it() {
        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let initial = run_key_for_events_file(&events).unwrap();
        assert_eq!(
            RUN_BOUNDARY_EVENTS,
            [
                "run_start",
                "route_confirmed",
                "human_directive_continuation_started"
            ]
        );
        for event in [
            "recovery_plan_auto_run_start",
            "resume_start",
            "model_action",
            "step_verify_failure",
            "final_check_started",
            "tui_command_start",
        ] {
            crate::eval_events::emit(Some(&events), serde_json::json!({"event": event}));
            assert_eq!(
                run_key_for_events_file(&events).unwrap(),
                initial,
                "{event} must not start a new run"
            );
        }
        let mut previous = initial.clone();
        for event in [
            "route_confirmed",
            "human_directive_continuation_started",
            "run_start",
        ] {
            crate::eval_events::emit(Some(&events), serde_json::json!({"event": event}));
            let next = run_key_for_events_file(&events).unwrap();
            assert_ne!(next, previous, "{event} must start a new run");
            previous = next;
        }

        let no_start_a = dir
            .path()
            .join(".commandagent/runs/no-start-a/events.jsonl");
        let no_start_b = dir
            .path()
            .join(".commandagent/runs/no-start-b/events.jsonl");
        for path in [&no_start_a, &no_start_b] {
            bcode4_write_events(path, &["{\"event\":\"route_confirmed\"}"]);
        }
        let a = run_key_for_events_file(&no_start_a).unwrap();
        let b = run_key_for_events_file(&no_start_b).unwrap();
        assert_ne!(a, b);
        assert_ne!(a, initial);

        let boundaryless = dir
            .path()
            .join(".commandagent/runs/no-boundary/events.jsonl");
        bcode4_write_events(&boundaryless, &["{\"event\":\"tui_command_start\"}"]);
        let file_key = run_key_for_events_file(&boundaryless).unwrap();
        assert_ne!(file_key, initial);
    }

    #[test]
    fn bcode4_final_check_state_uses_same_boundary_key_and_rejects_old_form() {
        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let events = events_with(
            dir.path(),
            &[
                "{\"event\":\"run_start\"}",
                "{\"event\":\"final_check_started\"}",
                "{\"event\":\"final_check_started\"}",
            ],
        );
        let key = run_key_for_events_file(&events).unwrap();
        assert_eq!(
            final_check_state(Some(&events), Some(&key)),
            FinalCheckState::Ran
        );
        assert_eq!(
            final_check_state(Some(&events), Some("run_start:1:0")),
            FinalCheckState::Unknown
        );

        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({"event": "route_confirmed"}),
        );
        let pack_key = run_key_for_events_file(&events).unwrap();
        assert_ne!(pack_key, key);
        assert_eq!(
            final_check_state(Some(&events), Some(&key)),
            FinalCheckState::Unknown
        );
        assert_eq!(
            final_check_state(Some(&events), Some(&pack_key)),
            FinalCheckState::NoFinalCheck
        );
        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({"event": FINAL_CHECK_STARTED_EVENT}),
        );
        assert_eq!(
            final_check_state(Some(&events), Some(&pack_key)),
            FinalCheckState::Started
        );

        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({"event": "human_directive_continuation_started"}),
        );
        let directive_key = run_key_for_events_file(&events).unwrap();
        assert_ne!(directive_key, pack_key);
        assert_eq!(
            final_check_state(Some(&events), Some(&directive_key)),
            FinalCheckState::NoFinalCheck
        );
        let mut text = std::fs::read_to_string(&events).unwrap();
        text.push_str("{not-json\n");
        std::fs::write(&events, text).unwrap();
        assert_eq!(
            final_check_state(Some(&events), Some(&directive_key)),
            FinalCheckState::Unknown
        );
    }

    #[test]
    fn bcode4_real_repl_headless_gui_event_order_keeps_one_key_during_run() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        for kind in ["headless", "normal_repl", "gui", "confirmed_before_start"] {
            let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
            let events = dir
                .path()
                .join(".commandagent/runs/bcode4-order/events.jsonl");
            std::fs::create_dir_all(events.parent().unwrap()).unwrap();
            let config = bcode4_config(dir.path(), &events);
            match kind {
                "headless" | "gui" => crate::emit_run_start(&config),
                "normal_repl" => {
                    crate::emit_run_start(&config);
                    bcode4_gate_one_confirm(dir.path(), &events);
                }
                "confirmed_before_start" => {
                    // Robustness ordering only, not a real entrance: a real GUI
                    // Gate 1 builds its shell without an events file.
                    bcode4_gate_one_confirm(dir.path(), &events);
                    crate::emit_run_start(&config);
                }
                _ => unreachable!(),
            }
            let names = bcode4_event_names(&events);
            match kind {
                "headless" | "gui" => {
                    assert_eq!(
                        names.first().map(String::as_str),
                        Some("run_start"),
                        "{names:?}"
                    );
                    assert!(
                        !names.iter().any(|name| name == "route_confirmed"),
                        "{names:?}"
                    );
                }
                "normal_repl" => {
                    let run = names
                        .iter()
                        .position(|name| name == "run_start")
                        .unwrap_or_else(|| panic!("{names:?}"));
                    let confirmed = names
                        .iter()
                        .position(|name| name == "route_confirmed")
                        .unwrap_or_else(|| panic!("{names:?}"));
                    assert!(run < confirmed, "{names:?}");
                }
                "confirmed_before_start" => {
                    let confirmed = names
                        .iter()
                        .position(|name| name == "route_confirmed")
                        .unwrap_or_else(|| panic!("{names:?}"));
                    let run = names
                        .iter()
                        .position(|name| name == "run_start")
                        .unwrap_or_else(|| panic!("{names:?}"));
                    assert!(confirmed < run, "{names:?}");
                }
                _ => unreachable!(),
            }
            let boundary_key = run_key_for_events_file(&events).unwrap();
            let summary = run_manifest_checks_with(
                dir.path(),
                "create a CLI",
                &context(
                    Some(boundary_key.clone()),
                    true,
                    false,
                    Some(events.clone()),
                ),
            )
            .unwrap();
            assert_eq!(summary.assurance, CliAssurance::Full, "{kind}: {summary:?}");
            assert_eq!(
                summary.run_key.as_deref(),
                Some(boundary_key.as_str()),
                "{kind}"
            );
            let binding = bcode4_stored_binding(dir.path());
            assert_eq!(
                binding.run_key.as_deref(),
                Some(boundary_key.as_str()),
                "{kind} binding"
            );
            let recorded: CliCheckSummary = serde_json::from_slice(
                &std::fs::read(dir.path().join(".commandagent/evidence/cli-assurance.json"))
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(
                recorded.run_key.as_deref(),
                Some(boundary_key.as_str()),
                "{kind} record"
            );
            assert_eq!(
                run_key_for_events_file(&events).unwrap(),
                boundary_key,
                "{kind} after checks"
            );
            crate::eval_events::emit(
                Some(&events),
                serde_json::json!({"event": FINAL_CHECK_STARTED_EVENT}),
            );
            assert_eq!(
                final_check_state(Some(&events), Some(&boundary_key)),
                FinalCheckState::Started,
                "{kind}"
            );
            assert_eq!(
                run_key_for_events_file(&events).unwrap(),
                boundary_key,
                "{kind} after first final check start"
            );
            crate::eval_events::emit(
                Some(&events),
                serde_json::json!({"event": FINAL_CHECK_STARTED_EVENT}),
            );
            assert_eq!(
                final_check_state(Some(&events), Some(&boundary_key)),
                FinalCheckState::Ran,
                "{kind}"
            );
            assert_eq!(
                run_key_for_events_file(&events).unwrap(),
                boundary_key,
                "{kind} after final check ran"
            );
            crate::eval_events::emit(
                Some(&events),
                serde_json::json!({"event": "ultra_final_acceptance"}),
            );
            assert_eq!(
                run_key_for_config(&config).as_deref(),
                Some(boundary_key.as_str()),
                "{kind} result read"
            );
            assert_eq!(
                run_key_for_events_file(&events).unwrap(),
                boundary_key,
                "{kind} after result event"
            );
        }
    }

    #[test]
    fn bcode4_second_repl_run_without_run_start_reaches_full() {
        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let first_events = dir.path().join(".commandagent/runs/run-1/events.jsonl");
        bcode4_write_events(&first_events, &["{\"event\":\"run_start\"}"]);
        let first_key = run_key_for_events_file(&first_events).unwrap();
        let first = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(
                Some(first_key.clone()),
                true,
                false,
                Some(first_events.clone()),
            ),
        )
        .unwrap();
        assert_eq!(first.assurance, CliAssurance::Full, "{first:?}");

        let second_events = dir.path().join(".commandagent/runs/run-2/events.jsonl");
        std::fs::create_dir_all(second_events.parent().unwrap()).unwrap();
        crate::eval_events::emit(
            Some(&second_events),
            serde_json::json!({"event": "bash_sandbox_status", "mode": "off"}),
        );
        bcode4_gate_one_confirm(dir.path(), &second_events);
        assert!(!bcode4_event_names(&second_events).contains(&"run_start".to_string()));
        let second_key = run_key_for_events_file(&second_events).expect("rotated stream key");
        assert_ne!(second_key, first_key);
        let second = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(
                Some(second_key.clone()),
                true,
                false,
                Some(second_events.clone()),
            ),
        )
        .unwrap();
        assert_eq!(second.assurance, CliAssurance::Full, "{second:?}");
        assert!(
            second
                .reasons
                .iter()
                .all(|reason| !reason.contains("run_key_missing")),
            "{second:?}"
        );
        assert_eq!(
            bcode4_stored_binding(dir.path()).run_key.as_deref(),
            Some(second_key.as_str())
        );
    }

    #[test]
    fn bcode4_restart_with_another_correct_example_reaches_full() {
        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let first_events = dir.path().join(".commandagent/runs/launch-1/events.jsonl");
        bcode4_write_events(&first_events, &["{\"event\":\"run_start\"}"]);
        let first_key = run_key_for_events_file(&first_events).unwrap();
        let first = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(
                Some(first_key.clone()),
                true,
                false,
                Some(first_events.clone()),
            ),
        )
        .unwrap();
        assert_eq!(first.assurance, CliAssurance::Full, "{first:?}");
        assert_eq!(
            bcode4_stored_binding(dir.path()).run_key.as_deref(),
            Some(first_key.as_str())
        );

        std::fs::write(dir.path().join("README.md"), BCODE4_ALTERNATE_README).unwrap();
        let second_events = dir.path().join(".commandagent/runs/launch-2/events.jsonl");
        bcode4_write_events(&second_events, &["{\"event\":\"run_start\"}"]);
        let second_key = run_key_for_events_file(&second_events).unwrap();
        assert_ne!(second_key, first_key);
        let second = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(second_key.clone()), true, false, Some(second_events)),
        )
        .unwrap();
        assert_eq!(second.assurance, CliAssurance::Full, "{second:?}");
        assert!(
            second
                .reasons
                .iter()
                .all(|reason| !reason.contains("cli_case_binding_changed")),
            "{second:?}"
        );
        assert_eq!(
            bcode4_stored_binding(dir.path()).run_key.as_deref(),
            Some(second_key.as_str())
        );
    }

    #[test]
    fn bcode4_run_after_pack_confirmation_does_not_inherit_previous_records() {
        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let events = events_with(
            dir.path(),
            &[
                "{\"event\":\"run_start\"}",
                "{\"event\":\"route_confirmed\"}",
            ],
        );
        let first_key = run_key_for_events_file(&events).unwrap();
        let first = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(first_key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_eq!(first.assurance, CliAssurance::Full, "{first:?}");
        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({"event": FINAL_CHECK_STARTED_EVENT}),
        );
        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({"event": FINAL_CHECK_STARTED_EVENT}),
        );
        assert_eq!(
            final_check_state(Some(&events), Some(&first_key)),
            FinalCheckState::Ran
        );
        bcode4_replace_readme_record_lines(dir.path());
        assert_eq!(
            bcode4_stored_binding(dir.path()).run_key.as_deref(),
            Some(first_key.as_str())
        );

        std::fs::write(dir.path().join("README.md"), BCODE4_ALTERNATE_README).unwrap();
        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({"event": "route_confirmed"}),
        );
        let next_key = run_key_for_events_file(&events).unwrap();
        assert_ne!(next_key, first_key);
        assert_eq!(
            final_check_state(Some(&events), Some(&next_key)),
            FinalCheckState::NoFinalCheck
        );
        let config = bcode4_config(dir.path(), &events);
        assert!(
            crate::completion_metadata::cli::unverified_readme_lines_for_config(
                &config,
                "python-cli"
            )
            .is_empty()
        );
        let second = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(next_key.clone()), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(second.assurance, CliAssurance::Full, "{second:?}");
        assert!(
            second
                .reasons
                .iter()
                .all(|reason| !reason.contains("cli_case_binding_changed")),
            "{second:?}"
        );
        assert_eq!(
            bcode4_stored_binding(dir.path()).run_key.as_deref(),
            Some(next_key.as_str())
        );
    }

    #[test]
    fn bcode4_directive_continuation_does_not_inherit_previous_records() {
        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let events = events_with(
            dir.path(),
            &[
                "{\"event\":\"run_start\"}",
                "{\"event\":\"route_confirmed\"}",
            ],
        );
        let first_key = run_key_for_events_file(&events).unwrap();
        let first = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(first_key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_eq!(first.assurance, CliAssurance::Full, "{first:?}");
        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({"event": FINAL_CHECK_STARTED_EVENT}),
        );
        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({"event": FINAL_CHECK_STARTED_EVENT}),
        );
        assert_eq!(
            final_check_state(Some(&events), Some(&first_key)),
            FinalCheckState::Ran
        );
        bcode4_replace_readme_record_lines(dir.path());
        assert_eq!(
            bcode4_stored_binding(dir.path()).run_key.as_deref(),
            Some(first_key.as_str())
        );

        std::fs::write(dir.path().join("README.md"), BCODE4_ALTERNATE_README).unwrap();
        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({"event": "human_directive_continuation_started"}),
        );
        let next_key = run_key_for_events_file(&events).unwrap();
        assert_ne!(next_key, first_key);
        assert_eq!(
            final_check_state(Some(&events), Some(&next_key)),
            FinalCheckState::NoFinalCheck
        );
        let config = bcode4_config(dir.path(), &events);
        assert!(
            crate::completion_metadata::cli::unverified_readme_lines_for_config(
                &config,
                "python-cli"
            )
            .is_empty()
        );
        let second = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(next_key.clone()), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(second.assurance, CliAssurance::Full, "{second:?}");
        assert!(
            second
                .reasons
                .iter()
                .all(|reason| !reason.contains("cli_case_binding_changed")),
            "{second:?}"
        );
        assert_eq!(
            bcode4_stored_binding(dir.path()).run_key.as_deref(),
            Some(next_key.as_str())
        );
    }

    #[test]
    fn bcode4_auto_recovery_keeps_key_and_frozen_binding() {
        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        let key = run_key_for_events_file(&events).unwrap();
        let first = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_eq!(first.assurance, CliAssurance::Full, "{first:?}");
        assert_eq!(
            bcode4_stored_binding(dir.path()).run_key.as_deref(),
            Some(key.as_str())
        );

        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({"event": "recovery_plan_auto_run_start"}),
        );
        crate::eval_events::emit(Some(&events), serde_json::json!({"event": "resume_start"}));
        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({"event": FINAL_CHECK_STARTED_EVENT}),
        );
        assert_eq!(run_key_for_events_file(&events).unwrap(), key);
        assert_eq!(
            final_check_state(Some(&events), Some(&key)),
            FinalCheckState::Started
        );

        let added =
            format!("{FULL_README}\n```console\n$ python3 src/app/main.py world\napp:world\n```\n");
        std::fs::write(dir.path().join("README.md"), added).unwrap();
        let recovered = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, true, Some(events.clone())),
        )
        .unwrap();
        assert_eq!(recovered.assurance, CliAssurance::Full, "{recovered:?}");
        assert_eq!(run_key_for_events_file(&events).unwrap(), key);
        assert_eq!(
            bcode4_stored_binding(dir.path()).run_key.as_deref(),
            Some(key.as_str())
        );

        std::fs::write(
            dir.path().join("README.md"),
            FULL_README.replace("app:hello", "app:WRONG"),
        )
        .unwrap();
        let changed = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(key.clone()), true, true, Some(events)),
        )
        .unwrap();
        assert_eq!(changed.assurance, CliAssurance::Failed, "{changed:?}");
        assert!(
            changed
                .reasons
                .iter()
                .any(|reason| reason.contains("cli_case_binding_changed")),
            "{changed:?}"
        );
        assert_eq!(
            bcode4_stored_binding(dir.path()).run_key.as_deref(),
            Some(key.as_str())
        );
    }

    #[test]
    fn bcode4_directive_continuation_with_wrong_readme_example_is_not_full() {
        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let events = events_with(
            dir.path(),
            &[
                "{\"event\":\"run_start\"}",
                "{\"event\":\"route_confirmed\"}",
            ],
        );
        let first_key = run_key_for_events_file(&events).unwrap();
        let first = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(first_key.clone()), true, false, Some(events.clone())),
        )
        .unwrap();
        assert_eq!(first.assurance, CliAssurance::Full, "{first:?}");

        std::fs::write(
            dir.path().join("README.md"),
            FULL_README.replace("app:hello", "app:WRONG"),
        )
        .unwrap();
        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({"event": "human_directive_continuation_started"}),
        );
        let next_key = run_key_for_events_file(&events).unwrap();
        assert_ne!(next_key, first_key);
        let continued = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(next_key), true, false, Some(events)),
        )
        .unwrap();
        assert_ne!(continued.assurance, CliAssurance::Full, "{continued:?}");
        assert_eq!(continued.assurance, CliAssurance::Failed, "{continued:?}");
        assert!(
            continued
                .reasons
                .iter()
                .any(|reason| reason.contains("cli_output_claims:observed_stdout_mismatch")),
            "{continued:?}"
        );
    }

    #[test]
    fn bcode4_directive_continuation_request_examples_stay_original() {
        use crate::planner::ultra_plan::{
            UltraPhase, UltraPlan, parse_ultra_plan, render_ultra_plan,
        };
        use crate::tui::boundary_shell::directive::{persist, prepare_continuation};

        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let original_goal =
            "Create a CLI\n\n```console\n$ python3 src/app/main.py world\napp:world\n```\n";
        let plan = UltraPlan {
            goal: original_goal.to_string(),
            profile: "python-cli".to_string(),
            style: "recovery".to_string(),
            intent: "fix".to_string(),
            phases: vec![UltraPhase {
                id: "repair".to_string(),
                prompt: "repair".to_string(),
            }],
        };
        let source_plan = dir.path().join(".commandagent/plans/recovery.yaml");
        std::fs::create_dir_all(source_plan.parent().unwrap()).unwrap();
        std::fs::write(&source_plan, render_ultra_plan(&plan)).unwrap();
        let events = events_with(dir.path(), &["{\"event\":\"run_start\"}"]);
        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": false,
                "recovery_ultra_plan_path": ".commandagent/plans/recovery.yaml",
            }),
        );
        let directive = persist(
            &dir.path().join("boundary-directives"),
            "repair README\n\n```console\n$ python3 src/app/main.py hello\napp:WRONG\n```",
            "run-001",
            1,
            Some(&events),
            Some(dir.path()),
        )
        .unwrap();
        let continuation = prepare_continuation(dir.path(), &events, &directive).unwrap();
        let derived = std::fs::read_to_string(&continuation.plan_path).unwrap();
        let parsed = parse_ultra_plan(&derived).unwrap();
        assert_eq!(parsed.goal, original_goal);
        assert!(!parsed.goal.contains("app:WRONG"));
        assert!(
            parsed
                .phases
                .iter()
                .any(|phase| phase.prompt.contains("app:WRONG")),
            "{derived}"
        );

        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({"event": "human_directive_continuation_started"}),
        );
        let key = run_key_for_events_file(&events).unwrap();
        let summary = run_manifest_checks_with(
            dir.path(),
            &parsed.goal,
            &context(Some(key), true, false, Some(events)),
        )
        .unwrap();
        assert_eq!(summary.assurance, CliAssurance::Full, "{summary:?}");
    }

    #[test]
    fn bcode4_old_form_binding_record_is_not_current_run() {
        let dir = src_workspace("app", FULL_SCRIPT, FULL_README);
        let first_events = dir.path().join(".commandagent/runs/launch-1/events.jsonl");
        bcode4_write_events(&first_events, &["{\"event\":\"run_start\"}"]);
        let first_key = run_key_for_events_file(&first_events).unwrap();
        let first = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(
                Some(first_key.clone()),
                true,
                false,
                Some(first_events.clone()),
            ),
        )
        .unwrap();
        assert_eq!(first.assurance, CliAssurance::Full, "{first:?}");

        let binding_path = dir
            .path()
            .join(".commandagent/evidence/cli-case-binding.json");
        let mut binding: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&binding_path).unwrap()).unwrap();
        binding["run_key"] = serde_json::json!("run_start:1:0");
        std::fs::write(&binding_path, serde_json::to_vec_pretty(&binding).unwrap()).unwrap();

        std::fs::write(dir.path().join("README.md"), BCODE4_ALTERNATE_README).unwrap();
        let second_events = dir.path().join(".commandagent/runs/launch-2/events.jsonl");
        bcode4_write_events(&second_events, &["{\"event\":\"run_start\"}"]);
        let second_key = run_key_for_events_file(&second_events).unwrap();
        assert_ne!(second_key, first_key);
        let second = run_manifest_checks_with(
            dir.path(),
            "create a CLI",
            &context(Some(second_key.clone()), true, false, Some(second_events)),
        )
        .unwrap();
        assert_eq!(second.assurance, CliAssurance::Full, "{second:?}");
        assert!(
            second
                .reasons
                .iter()
                .all(|reason| !reason.contains("cli_case_binding_changed")),
            "{second:?}"
        );
        assert_eq!(
            bcode4_stored_binding(dir.path()).run_key.as_deref(),
            Some(second_key.as_str())
        );
    }
}
