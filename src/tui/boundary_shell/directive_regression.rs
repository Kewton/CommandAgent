use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::directive::follow_up_scope::{
    FollowUpPermission, FollowUpScope, PinnedContractChecks, capture_baseline, carry_baseline,
    continuing_follow_up, load_baseline, read_follow_up_events, state_root_from_directive_path,
};
use super::directive::{
    DEFAULT_MAX_RENDERED_BYTES, DirectiveContinuation, PersistedDirective, render,
};
use crate::minimal_loop::completion::CompletionContract;

const REGRESSION_FREEZE_SCHEMA_VERSION: u8 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegressionFreezeArtifact {
    schema_version: u8,
    pub target_run_id: String,
    pub profile: String,
    pub intent: String,
    pub frozen_at_epoch: u64,
    pub source_event: String,
    pub check_ids: Vec<String>,
    #[serde(default)]
    pub pinned: PinnedContractChecks,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedRegressionFreeze {
    artifact: RegressionFreezeArtifact,
    hash: String,
    path: PathBuf,
}

impl PersistedRegressionFreeze {
    pub fn artifact(&self) -> &RegressionFreezeArtifact {
        &self.artifact
    }

    pub fn hash(&self) -> &str {
        &self.hash
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        let bytes = std::fs::read(&self.path)
            .with_context(|| format!("read regression freeze {}", self.path.display()))?;
        let artifact: RegressionFreezeArtifact = serde_json::from_slice(&bytes)
            .with_context(|| format!("parse regression freeze {}", self.path.display()))?;
        validate_artifact(&artifact)?;
        if artifact != self.artifact || sha256(&bytes) != self.hash {
            bail!("persisted regression freeze changed after confirmation");
        }
        Ok(())
    }
}

pub fn load_freeze(root: &Path, hash: &str) -> anyhow::Result<PersistedRegressionFreeze> {
    let suffix = hash
        .strip_prefix("sha256:")
        .context("regression freeze hash must start with sha256:")?;
    if suffix.len() != 64
        || !suffix
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    {
        bail!("regression freeze hash is invalid");
    }
    let path = root.join(format!("{suffix}.json"));
    let bytes = std::fs::read(&path)
        .with_context(|| format!("read regression freeze {}", path.display()))?;
    let artifact: RegressionFreezeArtifact = serde_json::from_slice(&bytes)
        .with_context(|| format!("parse regression freeze {}", path.display()))?;
    validate_artifact(&artifact)?;
    let hash = sha256(&bytes);
    let expected = format!("sha256:{suffix}");
    if hash != expected {
        bail!("persisted regression freeze changed after confirmation");
    }
    let persisted = PersistedRegressionFreeze {
        artifact,
        hash,
        path,
    };
    persisted.validate()?;
    Ok(persisted)
}

pub fn freeze_from_full(
    root: &Path,
    events_path: &Path,
    target_run_id: &str,
    profile: &str,
    intent: &str,
    check_ids: &[String],
) -> anyhow::Result<PersistedRegressionFreeze> {
    freeze_from_full_inner(
        root,
        None,
        events_path,
        target_run_id,
        profile,
        intent,
        "",
        check_ids,
    )
}

pub fn freeze_from_full_with_workspace(
    root: &Path,
    workspace: &Path,
    events_path: &Path,
    target_run_id: &str,
    profile: &str,
    intent: &str,
    check_ids: &[String],
) -> anyhow::Result<PersistedRegressionFreeze> {
    freeze_from_full_inner(
        root,
        Some(workspace),
        events_path,
        target_run_id,
        profile,
        intent,
        "",
        check_ids,
    )
}

pub struct RegressionFreezeSource<'a> {
    pub workspace: &'a Path,
    pub events_path: &'a Path,
    pub target_run_id: &'a str,
    pub profile: &'a str,
    pub intent: &'a str,
    pub request: &'a str,
    pub check_ids: &'a [String],
}

pub fn freeze_from_full_with_workspace_request(
    root: &Path,
    source: RegressionFreezeSource<'_>,
) -> anyhow::Result<PersistedRegressionFreeze> {
    freeze_from_full_inner(
        root,
        Some(source.workspace),
        source.events_path,
        source.target_run_id,
        source.profile,
        source.intent,
        source.request,
        source.check_ids,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "freeze identity and the workspace pin source are explicit at the sink"
)]
fn freeze_from_full_inner(
    root: &Path,
    workspace: Option<&Path>,
    events_path: &Path,
    target_run_id: &str,
    profile: &str,
    intent: &str,
    request: &str,
    check_ids: &[String],
) -> anyhow::Result<PersistedRegressionFreeze> {
    let event = latest_stop_event(events_path)?;
    if !is_full(&event) {
        bail!("post-full directive requires an immediately preceding full terminal");
    }
    let event_profile = event
        .get("effective_profile")
        .or_else(|| event.get("profile"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    if canonical_profile(event_profile) != canonical_profile(profile) {
        bail!("regression freeze profile differs from the confirmed profile");
    }
    if check_ids.is_empty() {
        bail!("post-full directive cannot start without a frozen contract check set");
    }
    let mut unique = check_ids.to_vec();
    unique.dedup();
    if unique.len() != check_ids.len() || unique.iter().any(|check| check.trim().is_empty()) {
        bail!("regression freeze check IDs must be non-empty and unique");
    }
    let pinned = match pin_verified_contract(workspace, events_path, profile, request) {
        Ok(pinned) => pinned,
        Err(reason) => PinnedContractChecks {
            pin_error: Some(reason),
            ..PinnedContractChecks::default()
        },
    };
    let artifact = RegressionFreezeArtifact {
        schema_version: REGRESSION_FREEZE_SCHEMA_VERSION,
        target_run_id: target_run_id.to_string(),
        profile: profile.to_string(),
        intent: intent.to_string(),
        frozen_at_epoch: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("system time before UNIX epoch")?
            .as_secs(),
        source_event: events_path.display().to_string(),
        check_ids: check_ids.to_vec(),
        pinned,
    };
    validate_artifact(&artifact)?;
    let mut bytes = serde_json::to_vec_pretty(&artifact)?;
    bytes.push(b'\n');
    let hash = sha256(&bytes);
    std::fs::create_dir_all(root)
        .with_context(|| format!("create regression freeze directory {}", root.display()))?;
    let path = root.join(format!("{}.json", hash.trim_start_matches("sha256:")));
    if path.is_file() {
        if std::fs::read(&path)? != bytes {
            bail!("regression freeze hash collision or stale artifact");
        }
    } else {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("create regression freeze {}", path.display()))?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    let persisted = PersistedRegressionFreeze {
        artifact,
        hash,
        path,
    };
    persisted.validate()?;
    Ok(persisted)
}

fn pin_verified_contract(
    workspace: Option<&Path>,
    events_path: &Path,
    profile: &str,
    request_goal: &str,
) -> Result<PinnedContractChecks, String> {
    let workspace = workspace.ok_or_else(|| {
        "the follow-up workspace was unavailable when the checks were pinned".to_string()
    })?;
    let events = read_follow_up_events(events_path).map_err(|error| error.to_string())?;
    let stop_index = events
        .iter()
        .rposition(|event| string(event, "event") == Some("tui_command_stop"))
        .ok_or_else(|| "the last successful interval has no stop record".to_string())?;
    let stop = &events[stop_index];
    let interval_start = events[..stop_index]
        .iter()
        .rposition(|event| {
            matches!(
                string(event, "event"),
                Some("human_directive_continuation_started" | "run_start" | "tui_command_start")
            )
        })
        .unwrap_or(0);
    let interval = &events[interval_start..=stop_index];
    let plan_final = interval
        .iter()
        .rev()
        .find(|event| string(event, "event") == Some("plan_final_contract"));
    let bound = interval
        .iter()
        .rev()
        .find(|event| string(event, "event") == Some("completion_contract_bound"));
    let contract_raw = non_empty(string(stop, "completion_contract_path"))
        .or_else(|| {
            plan_final.and_then(|event| non_empty(string(event, "completion_contract_path")))
        })
        .or_else(|| bound.and_then(|event| non_empty(string(event, "completion_contract_path"))));
    let Some(contract_raw) = contract_raw else {
        let profile_id = crate::planner::profile::ProfileId::parse(profile);
        if matches!(profile_id, crate::planner::profile::ProfileId::Other(_)) {
            return Err(
                "the completion contract requirement for the confirmed profile could not be determined"
                    .to_string(),
            );
        }
        let runtime = crate::planner::profile::resolve_profile_runtime(profile);
        let mut capabilities = runtime.required_capabilities(request_goal);
        for event in interval {
            let Some(items) = event.get("required_capabilities").and_then(Value::as_array) else {
                continue;
            };
            for capability in items.iter().filter_map(Value::as_str) {
                if !capabilities.iter().any(|existing| existing == capability) {
                    capabilities.push(capability.to_string());
                }
            }
        }
        if runtime.requires_completion_contract(&profile_id, request_goal, &capabilities) {
            return Err(
                "the last successful interval did not record a completion contract path. Start a new Trial."
                    .to_string(),
            );
        }
        let mut deliverables = BTreeSet::new();
        let event_deliverables = plan_final
            .map(|event| string_array(event, "required_final_artifacts"))
            .unwrap_or_default()
            .into_iter()
            .chain(
                bound
                    .map(|event| string_array(event, "required_paths"))
                    .unwrap_or_default(),
            );
        for path in event_deliverables {
            crate::tools::path_guard::validate_workspace_relative(&path)
                .map_err(|error| format!("invalid deliverable path {path}: {error}"))?;
            deliverables.insert(path);
        }
        return Ok(PinnedContractChecks {
            contract_absent: true,
            deliverables: deliverables.into_iter().collect(),
            ..PinnedContractChecks::default()
        });
    };
    let root = workspace
        .canonicalize()
        .map_err(|error| format!("the work folder is unavailable: {error}"))?;
    let raw_path = Path::new(contract_raw);
    let candidate = if raw_path.is_absolute() {
        raw_path.to_path_buf()
    } else {
        root.join(raw_path)
    };
    let canonical = candidate
        .canonicalize()
        .map_err(|error| format!("cannot read completion contract {contract_raw}: {error}"))?;
    if !canonical.starts_with(&root) {
        return Err(format!(
            "completion contract escapes the work folder: {contract_raw}"
        ));
    }
    let bytes = std::fs::read(&canonical)
        .map_err(|error| format!("cannot read completion contract {contract_raw}: {error}"))?;
    let contract_hash = sha256_hex(&bytes);
    let parsed: CompletionContract = serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid completion contract {contract_raw}: {error}"))?;
    let mut contract = parsed
        .validate(&root)
        .map_err(|error| format!("invalid completion contract {contract_raw}: {error}"))?;
    let mut deliverables = BTreeSet::new();
    let event_deliverables = plan_final
        .map(|event| string_array(event, "required_final_artifacts"))
        .unwrap_or_default()
        .into_iter()
        .chain(
            bound
                .map(|event| string_array(event, "required_paths"))
                .unwrap_or_default(),
        )
        .chain(contract.required_paths.iter().cloned());
    for path in event_deliverables {
        crate::tools::path_guard::validate_workspace_relative(&path)
            .map_err(|error| format!("invalid deliverable path {path}: {error}"))?;
        deliverables.insert(path);
    }
    for path in &deliverables {
        if !contract.required_paths.contains(path) {
            contract.required_paths.push(path.clone());
        }
    }
    contract.required_paths.sort();
    contract.required_paths.dedup();
    let relative_contract = canonical
        .strip_prefix(&root)
        .map_err(|_| format!("completion contract escapes the work folder: {contract_raw}"))?;
    let relative_contract = relative_contract.to_string_lossy().replace('\\', "/");
    let mut check_file_hashes = BTreeMap::new();
    let scripts = crate::planner::recovery_contract_authority::verifier_obligations::scripts(
        &contract.verify_commands,
    );
    for script in scripts {
        crate::tools::path_guard::validate_workspace_relative(&script)
            .map_err(|error| format!("invalid check file path {script}: {error}"))?;
        let script_path = root.join(&script);
        let bytes = std::fs::read(&script_path)
            .map_err(|error| format!("cannot pin check file {script}: {error}"))?;
        check_file_hashes.insert(script, sha256_hex(&bytes));
    }
    Ok(PinnedContractChecks {
        contract: Some(contract),
        contract_path: Some(relative_contract),
        contract_sha256: Some(contract_hash),
        deliverables: deliverables.into_iter().collect(),
        check_file_hashes,
        pin_error: None,
        ..PinnedContractChecks::default()
    })
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn string<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn string_array(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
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

pub fn prepare_modification_continuation(
    workspace: &Path,
    directive: &PersistedDirective,
    freeze: PersistedRegressionFreeze,
    goal: &str,
    history: Option<&str>,
) -> anyhow::Result<DirectiveContinuation> {
    directive.validate()?;
    freeze.validate()?;
    if directive.artifact().issued_gate != "gate_3" {
        bail!("post-full modification requires a Gate 3 directive");
    }
    if directive.artifact().target_run_id != freeze.artifact.target_run_id {
        bail!("directive and regression freeze target different lineages");
    }
    let state_root = state_root_from_directive_path(directive.path())?;
    let events_path = Path::new(&freeze.artifact().source_event);
    let events = read_follow_up_events(events_path)?;
    let continuing = continuing_follow_up(&events)
        .filter(|previous| previous.directive_target_run_id == directive.artifact().target_run_id);
    let scope = directive
        .artifact()
        .follow_up_scope
        .clone()
        .unwrap_or_else(FollowUpScope::any_file);
    let baseline = if let Some(previous) = continuing {
        let previous_baseline = load_baseline(&state_root, &previous.directive_hash)?;
        carry_baseline(
            workspace,
            &state_root,
            &previous_baseline,
            directive.hash(),
            directive.artifact().round,
            &directive.artifact().target_run_id,
            scope,
        )?
    } else {
        capture_baseline(
            workspace,
            &state_root,
            directive.hash(),
            directive.artifact().round,
            &directive.artifact().target_run_id,
            scope,
            Some(events_path),
        )?
    };
    let scope = baseline.scope.clone();
    let scope_guidance = scope.phase_guidance();
    let rendered_directive = render(directive, DEFAULT_MAX_RENDERED_BYTES)?;
    let limited_scope_instruction = match scope.permission {
        FollowUpPermission::OnlyTheseFiles => {
            "Do not plan steps that create or change files other than the files you may change.\n"
        }
        FollowUpPermission::AnyFile => "",
    };
    let mut prompt = format!(
        "Apply the confirmed post-full modification in the existing workspace, starting from the deliverables it already holds. Preserve every frozen contract check.\n\
The host re-runs the registered checks after this run. Do not create check files, runners or substitute implementations that the confirmed request does not ask for. Plan the change the confirmed request asks for.\n\
{limited_scope_instruction}{scope_guidance}\n\
The follow-up request is the confirmed human directive below. Start from the existing files; do not recreate the project. A step that rewrites an existing file must be needed by the confirmed request; leave every file outside the confirmed targets unchanged.\n\
Regression freeze: {}\n\
Frozen checks: {}",
        freeze.hash,
        freeze.artifact.check_ids.join(", ")
    );
    if let Some(history) = history {
        prompt.push_str("\n\n");
        prompt.push_str(history);
    }
    prompt.push_str("\n\n");
    prompt.push_str(&rendered_directive);
    let confirmation_prompt = format!(
        "Re-run the frozen contract checks in the existing workspace and repair only regressions. Preserve every frozen contract check.\n\
The host re-runs the registered checks after this phase. Do not create check files or substitute tests. If nothing fails, no edit is needed. Only fix real regressions and restore out-of-scope changes.\n\
{limited_scope_instruction}{scope_guidance}\n\
If the first phase changed files outside the confirmed targets (see Created or changed paths in the prior ultra context), put those files back to their pre-follow-up content before re-running the checks. The list may be truncated. If you changed other out-of-target files, restore them too. The host does not restore files for you.\n\
Regression freeze: {}\n\
Frozen checks: {}",
        freeze.hash,
        freeze.artifact.check_ids.join(", ")
    );
    let plan = crate::planner::ultra_plan::UltraPlan {
        goal: goal.to_string(),
        profile: freeze.artifact.profile.clone(),
        style: "default".to_string(),
        intent: freeze.artifact.intent.clone(),
        phases: vec![
            crate::planner::ultra_plan::UltraPhase {
                id: "implement-fix".to_string(),
                prompt,
            },
            crate::planner::ultra_plan::UltraPhase {
                id: "confirm-regressions".to_string(),
                prompt: confirmation_prompt,
            },
        ],
    };
    let mut rendered = format!(
        "# anvil-directive-modification\n\
directive_schema_version: \"1\"\n\
directive_round: {}\n\
directive_hash: {}\n\
directive_target_run_id: {}\n\
regression_freeze_hash: {}\n\
regression_check_ids: {}\n\
{}: \"1\"\n",
        directive.artifact().round,
        crate::planner::ultra_plan::quote_yaml_string(directive.hash()),
        crate::planner::ultra_plan::quote_yaml_string(&directive.artifact().target_run_id),
        crate::planner::ultra_plan::quote_yaml_string(freeze.hash()),
        crate::planner::ultra_plan::quote_yaml_string(&freeze.artifact().check_ids.join(",")),
        crate::planner::ultra_plan::CONFIRMED_CONTINUATION_HEADER,
    );
    rendered.push_str(&crate::planner::ultra_plan::render_ultra_plan(&plan));
    let directory = crate::runtime_paths::plans_dir(workspace);
    std::fs::create_dir_all(&directory)
        .with_context(|| format!("create modification plan directory {}", directory.display()))?;
    let path = directory.join(format!(
        "directive-round-{}-{}.yaml",
        directive.artifact().round,
        &directive.hash().trim_start_matches("sha256:")[..12]
    ));
    write_immutable(&path, rendered.as_bytes())?;
    Ok(DirectiveContinuation {
        plan_workspace_path: crate::planner::repair::workspace_relative_handoff_path(&path),
        plan_path: path,
        target_run_id: directive.artifact().target_run_id.clone(),
        directive_round: directive.artifact().round,
        directive_hash: directive.hash().to_string(),
        regression_freeze: Some(freeze),
    })
}

pub fn verify_preserved_full(
    freeze: &PersistedRegressionFreeze,
    events_path: &Path,
) -> anyhow::Result<()> {
    freeze.validate()?;
    let event = stop_event_after_continuation_start(events_path)?;
    let Some(event) = event else {
        bail!(
            "post-full modification has no stop event after continuation start for frozen checks: {}",
            freeze.artifact.check_ids.join(", ")
        );
    };
    if !is_full(&event) {
        bail!(
            "post-full modification regressed frozen checks: {}",
            freeze.artifact.check_ids.join(", ")
        );
    }
    let event_profile = event
        .get("effective_profile")
        .or_else(|| event.get("profile"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    if canonical_profile(event_profile) != canonical_profile(&freeze.artifact.profile) {
        bail!("post-full modification changed the frozen profile");
    }
    Ok(())
}

fn stop_event_after_continuation_start(path: &Path) -> anyhow::Result<Option<serde_json::Value>> {
    let file = std::fs::File::open(path)
        .with_context(|| format!("open regression evidence {}", path.display()))?;
    let mut after_continuation_start = false;
    let mut latest = None;
    for line in BufReader::new(file).lines() {
        let line = line?;
        let value: serde_json::Value = serde_json::from_str(&line)
            .with_context(|| format!("parse regression evidence {}", path.display()))?;
        match value.get("event").and_then(serde_json::Value::as_str) {
            Some("human_directive_continuation_started") => {
                after_continuation_start = true;
                latest = None;
            }
            Some("tui_command_stop") if after_continuation_start => latest = Some(value),
            _ => {}
        }
    }
    Ok(latest)
}

fn latest_stop_event(path: &Path) -> anyhow::Result<serde_json::Value> {
    let file = std::fs::File::open(path)
        .with_context(|| format!("open regression evidence {}", path.display()))?;
    let mut latest = None;
    for line in BufReader::new(file).lines() {
        let line = line?;
        let value: serde_json::Value = serde_json::from_str(&line)
            .with_context(|| format!("parse regression evidence {}", path.display()))?;
        if value.get("event").and_then(serde_json::Value::as_str) == Some("tui_command_stop") {
            latest = Some(value);
        }
    }
    latest.context("regression freeze requires tui_command_stop evidence")
}

fn is_full(event: &serde_json::Value) -> bool {
    event.get("ok").and_then(serde_json::Value::as_bool) == Some(true)
        && event.get("status").and_then(serde_json::Value::as_str) == Some("completed")
        && event
            .get("assurance_level")
            .and_then(serde_json::Value::as_str)
            == Some("full")
        && matches!(
            event
                .get("final_acceptance_status")
                .and_then(serde_json::Value::as_str),
            Some("full" | "full_success" | "completed")
        )
}

fn validate_artifact(artifact: &RegressionFreezeArtifact) -> anyhow::Result<()> {
    if artifact.schema_version != REGRESSION_FREEZE_SCHEMA_VERSION
        || artifact.target_run_id.trim().is_empty()
        || artifact.profile.trim().is_empty()
        || artifact.intent.trim().is_empty()
        || artifact.check_ids.is_empty()
    {
        bail!("regression freeze artifact is incomplete");
    }
    if artifact.pinned.contract_absent
        && (artifact.pinned.contract.is_some() || artifact.pinned.pin_error.is_some())
    {
        bail!("regression freeze contract absence is inconsistent");
    }
    Ok(())
}

fn write_immutable(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    if path.is_file() {
        if std::fs::read(path)? != bytes {
            bail!("directive modification plan collision or stale plan");
        }
        return Ok(());
    }
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .with_context(|| format!("create directive modification plan {}", path.display()))?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn canonical_profile(profile: &str) -> &str {
    match profile {
        "cli" => "python-cli",
        other => other,
    }
}

fn sha256(bytes: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(bytes);
    format!("sha256:{:x}", digest.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full_event(path: &Path) {
        std::fs::write(
            path,
            "{\"event\":\"tui_command_stop\",\"ok\":true,\"status\":\"completed\",\"assurance_level\":\"full\",\"final_acceptance_status\":\"full_success\",\"effective_profile\":\"python-cli\"}\n",
        )
        .unwrap();
    }

    #[test]
    fn full_check_set_is_frozen_and_bound_to_modification_plan() {
        let root = tempfile::tempdir().unwrap();
        let events = root.path().join("events.jsonl");
        full_event(&events);
        let checks = vec!["C1".into(), "C2".into(), "C3".into(), "C4".into()];
        let freeze = freeze_from_full(
            &root.path().join("freezes"),
            &events,
            "run-001",
            "python-cli",
            "create",
            &checks,
        )
        .unwrap();
        let directive = super::super::directive::persist_at_epoch_for_gate_for_test(
            &root.path().join("boundary-directives"),
            "change README",
            "run-001",
            1,
            10,
            "gate_3",
        )
        .unwrap();
        let continuation = prepare_modification_continuation(
            root.path(),
            &directive,
            freeze,
            "create a Python CLI",
            None,
        )
        .unwrap();
        let plan = std::fs::read_to_string(continuation.plan_path).unwrap();
        assert!(plan.contains("regression_check_ids: \"C1,C2,C3,C4\""));
        let parsed = crate::planner::ultra_plan::parse_ultra_plan(&plan).unwrap();
        assert_eq!(parsed.goal, "create a Python CLI");
        assert_eq!(parsed.phases.len(), 2);
        assert_eq!(parsed.phases[0].id, "implement-fix");
        assert_eq!(parsed.phases[1].id, "confirm-regressions");
        assert!(continuation.regression_freeze.is_some());
    }

    #[test]
    fn verification_ignores_the_earlier_success_and_requires_a_stop_after_continuation_start() {
        let root = tempfile::tempdir().unwrap();
        let events = root.path().join("events.jsonl");
        full_event(&events);
        let checks = vec!["C1".into(), "C2".into()];
        let freeze = freeze_from_full(
            &root.path().join("freezes"),
            &events,
            "run-001",
            "python-cli",
            "create",
            &checks,
        )
        .unwrap();
        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({ "event": "human_directive_continuation_started" }),
        );
        assert!(verify_preserved_full(&freeze, &events).is_err());

        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": false,
                "status": "failed",
                "effective_profile": "python-cli",
            }),
        );
        assert!(verify_preserved_full(&freeze, &events).is_err());

        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": true,
                "status": "completed",
                "assurance_level": "full",
                "final_acceptance_status": "full_success",
                "effective_profile": "python-cli",
            }),
        );
        verify_preserved_full(&freeze, &events).unwrap();
    }

    #[test]
    fn modification_cannot_start_without_a_full_terminal_or_checks() {
        let root = tempfile::tempdir().unwrap();
        let events = root.path().join("events.jsonl");
        std::fs::write(
            &events,
            "{\"event\":\"tui_command_stop\",\"ok\":false,\"status\":\"failed\"}\n",
        )
        .unwrap();
        assert!(
            freeze_from_full(
                root.path(),
                &events,
                "run-001",
                "python-cli",
                "create",
                &["C1".into()]
            )
            .is_err()
        );
        full_event(&events);
        assert!(
            freeze_from_full(root.path(), &events, "run-001", "python-cli", "create", &[]).is_err()
        );
    }

    #[test]
    fn no_contract_record_is_explicit_and_contract_profiles_still_fail() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path();
        let events = workspace.join("events.jsonl");
        let stop = |profile: &str| {
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": true,
                "status": "completed",
                "assurance_level": "full",
                "final_acceptance_status": "full_success",
                "effective_profile": profile,
                "profile": profile,
            })
        };
        std::fs::write(&events, format!("{}\n", stop("data"))).unwrap();
        let freeze = freeze_from_full_with_workspace_request(
            &workspace.join("freezes"),
            RegressionFreezeSource {
                workspace,
                events_path: &events,
                target_run_id: "run-001",
                profile: "data",
                intent: "inspect",
                request: "analyze sales CSV",
                check_ids: &["C1".to_string()],
            },
        )
        .unwrap();
        let pinned = &freeze.artifact().pinned;
        assert!(pinned.contract_absent);
        assert!(pinned.contract.is_none());
        assert!(pinned.pin_error.is_none());

        std::fs::write(&events, format!("{}\n", stop("python-cli"))).unwrap();
        let freeze = freeze_from_full_with_workspace_request(
            &workspace.join("freezes"),
            RegressionFreezeSource {
                workspace,
                events_path: &events,
                target_run_id: "run-001",
                profile: "python-cli",
                intent: "create",
                request: "create a Python CLI",
                check_ids: &["C1".to_string()],
            },
        )
        .unwrap();
        let pinned = &freeze.artifact().pinned;
        assert!(!pinned.contract_absent);
        assert!(pinned.contract.is_none());
        assert!(
            pinned
                .pin_error
                .as_deref()
                .is_some_and(|reason| reason.contains("completion contract path")),
            "{pinned:?}"
        );

        std::fs::write(&events, format!("{}\n", stop("nextjs"))).unwrap();
        let freeze = freeze_from_full_with_workspace(
            &workspace.join("freezes"),
            workspace,
            &events,
            "run-001",
            "nextjs",
            "create",
            &["C1".to_string()],
        )
        .unwrap();
        let pinned = &freeze.artifact().pinned;
        assert!(!pinned.contract_absent);
        assert!(pinned.contract.is_none());
        assert!(
            pinned
                .pin_error
                .as_deref()
                .is_some_and(|reason| reason.contains("completion contract path")),
            "{pinned:?}"
        );
    }
}
