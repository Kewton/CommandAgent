use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::planner::pack::AssistSource;

pub mod follow_up_scope;

const DIRECTIVE_SCHEMA_VERSION: u8 = 1;
const MAX_DIRECTIVE_BYTES: usize = 8 * 1024;
pub const DEFAULT_MAX_RENDERED_BYTES: usize = 24_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectiveArtifact {
    schema_version: u8,
    pub raw: String,
    pub epoch: u64,
    pub target_run_id: String,
    pub round: u32,
    pub issued_gate: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal_version: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_up_scope: Option<follow_up_scope::FollowUpScope>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedDirective {
    artifact: DirectiveArtifact,
    hash: String,
    path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectiveContinuation {
    pub plan_path: PathBuf,
    pub plan_workspace_path: String,
    pub target_run_id: String,
    pub directive_round: u32,
    pub directive_hash: String,
    pub regression_freeze: Option<super::directive_regression::PersistedRegressionFreeze>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DirectiveRunMetadata {
    pub(super) schema_version: u8,
    pub(super) directive_round: u32,
    pub(super) directive_hash: String,
    pub(super) target_run_id: String,
    continuation_plan_path: String,
    same_workspace: bool,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) regression_freeze_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    regression_check_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectiveConfirmationRecord {
    schema_version: u8,
    directive_hash: String,
    confirmed_at_epoch: u64,
    target_run_id: String,
    round: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmedDirective {
    directive: PersistedDirective,
    record_path: PathBuf,
}

impl ConfirmedDirective {
    pub fn directive(&self) -> &PersistedDirective {
        &self.directive
    }

    pub fn record_path(&self) -> &Path {
        &self.record_path
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        self.directive.validate()?;
        let bytes = std::fs::read(&self.record_path).with_context(|| {
            format!(
                "read directive confirmation record {}",
                self.record_path.display()
            )
        })?;
        let record: DirectiveConfirmationRecord =
            serde_json::from_slice(&bytes).with_context(|| {
                format!(
                    "parse directive confirmation record {}",
                    self.record_path.display()
                )
            })?;
        let artifact = self.directive.artifact();
        if record.schema_version != DIRECTIVE_SCHEMA_VERSION
            || record.directive_hash != self.directive.hash()
            || record.target_run_id != artifact.target_run_id
            || record.round != artifact.round
        {
            bail!("directive confirmation record does not match the frozen artifact");
        }
        Ok(())
    }
}

impl PersistedDirective {
    pub fn artifact(&self) -> &DirectiveArtifact {
        &self.artifact
    }

    pub fn hash(&self) -> &str {
        &self.hash
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        let bytes = std::fs::read(&self.path)
            .with_context(|| format!("read directive artifact {}", self.path.display()))?;
        let actual_hash = sha256(&bytes);
        let artifact: DirectiveArtifact = serde_json::from_slice(&bytes)
            .with_context(|| format!("parse directive artifact {}", self.path.display()))?;
        validate_artifact(&artifact)?;
        if artifact != self.artifact || actual_hash != self.hash {
            bail!("persisted directive does not match its frozen artifact and hash");
        }
        Ok(())
    }
}

pub fn persist(
    root: &Path,
    raw: &str,
    target_run_id: &str,
    round: u32,
    events_path: Option<&Path>,
    workspace_root: Option<&Path>,
) -> anyhow::Result<PersistedDirective> {
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system time before UNIX epoch")?
        .as_secs();
    Ok(into_persisted(persist_at_epoch_scoped(
        root,
        raw,
        target_run_id,
        round,
        epoch,
        events_path,
        workspace_root,
    )?))
}

pub struct DirectiveWriteContext<'a> {
    pub events_path: Option<&'a Path>,
    pub workspace_root: Option<&'a Path>,
}

pub fn persist_for_gate(
    root: &Path,
    raw: &str,
    target_run_id: &str,
    round: u32,
    issued_gate: &str,
    events_path: Option<&Path>,
    workspace_root: Option<&Path>,
) -> anyhow::Result<PersistedDirective> {
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system time before UNIX epoch")?
        .as_secs();
    Ok(into_persisted(persist_at_epoch_for_gate_scoped(
        root,
        raw,
        target_run_id,
        round,
        epoch,
        issued_gate,
        None,
        events_path,
        workspace_root,
        GateSinkMode::Persist,
    )?))
}

pub fn persist_for_gate_with_selection(
    root: &Path,
    raw: &str,
    target_run_id: &str,
    round: u32,
    issued_gate: &str,
    selection: Option<&follow_up_scope::FollowUpScope>,
    context: DirectiveWriteContext<'_>,
) -> anyhow::Result<PersistedDirective> {
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system time before UNIX epoch")?
        .as_secs();
    Ok(into_persisted(persist_at_epoch_for_gate_scoped(
        root,
        raw,
        target_run_id,
        round,
        epoch,
        issued_gate,
        selection,
        context.events_path,
        context.workspace_root,
        GateSinkMode::Persist,
    )?))
}

pub fn scrub_preview(
    raw: &str,
    events_path: Option<&Path>,
    workspace_root: Option<&Path>,
) -> anyhow::Result<String> {
    scrub_via_gate_sink(raw, events_path, workspace_root, GateSinkMode::Preview)
}

pub fn scrub_recorded_text(
    raw: &str,
    events_path: Option<&Path>,
    workspace_root: Option<&Path>,
) -> anyhow::Result<String> {
    scrub_via_gate_sink(raw, events_path, workspace_root, GateSinkMode::Raw)
}

fn scrub_via_gate_sink(
    raw: &str,
    events_path: Option<&Path>,
    workspace_root: Option<&Path>,
    mode: GateSinkMode,
) -> anyhow::Result<String> {
    match persist_at_epoch_for_gate_scoped(
        Path::new("."),
        raw,
        "scrub",
        1,
        0,
        "gate_4",
        None,
        events_path,
        workspace_root,
        mode,
    )? {
        GateSinkOutcome::Scrubbed(value) => Ok(value),
        GateSinkOutcome::Persisted(_) => unreachable!("scrub mode must not persist"),
    }
}

pub(super) fn directive_hash_suffix(hash: &str) -> anyhow::Result<&str> {
    hash.strip_prefix("sha256:")
        .filter(|value| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .context("directive hash must be sha256 followed by 64 hexadecimal characters")
}

pub(super) fn parse_run_metadata(
    bytes: &[u8],
    path: &Path,
) -> anyhow::Result<DirectiveRunMetadata> {
    serde_json::from_slice(bytes)
        .with_context(|| format!("parse directive run metadata {}", path.display()))
}

pub(super) fn validate_run_metadata(metadata: &DirectiveRunMetadata) -> anyhow::Result<()> {
    if metadata.schema_version != DIRECTIVE_SCHEMA_VERSION {
        bail!("unsupported directive run metadata schema version");
    }
    directive_hash_suffix(&metadata.directive_hash)?;
    if metadata.directive_round == 0 {
        bail!("directive run metadata round must be positive");
    }
    if metadata.target_run_id.trim().is_empty() {
        bail!("directive run metadata target run ID must not be empty");
    }
    Ok(())
}

pub(super) fn load_run_metadata(
    root: &Path,
    directive_hash: &str,
) -> anyhow::Result<Option<DirectiveRunMetadata>> {
    let suffix = directive_hash_suffix(directive_hash)?;
    let path = root.join(format!("{suffix}.json"));
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = std::fs::read(&path)
        .with_context(|| format!("read directive run metadata {}", path.display()))?;
    let metadata = parse_run_metadata(&bytes, &path)?;
    validate_run_metadata(&metadata)?;
    if metadata.directive_hash != directive_hash {
        bail!("directive run metadata does not match the requested directive");
    }
    Ok(Some(metadata))
}

pub fn regression_freeze_hash_for(
    root: &Path,
    directive_hash: &str,
) -> anyhow::Result<Option<String>> {
    Ok(load_run_metadata(root, directive_hash)?
        .and_then(|metadata| metadata.regression_freeze_hash))
}

pub fn load(root: &Path, hash: &str) -> anyhow::Result<PersistedDirective> {
    let suffix = directive_hash_suffix(hash)?;
    let path = root.join(format!("{suffix}.json"));
    let bytes = std::fs::read(&path)
        .with_context(|| format!("read directive artifact {}", path.display()))?;
    let artifact: DirectiveArtifact = serde_json::from_slice(&bytes)
        .with_context(|| format!("parse directive artifact {}", path.display()))?;
    let directive = PersistedDirective {
        artifact,
        hash: hash.to_string(),
        path,
    };
    directive.validate()?;
    Ok(directive)
}

pub fn confirm(root: &Path, directive: &PersistedDirective) -> anyhow::Result<ConfirmedDirective> {
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system time before UNIX epoch")?
        .as_secs();
    confirm_at_epoch(root, directive, epoch)
}

fn confirm_at_epoch(
    root: &Path,
    directive: &PersistedDirective,
    epoch: u64,
) -> anyhow::Result<ConfirmedDirective> {
    directive.validate()?;
    std::fs::create_dir_all(root)
        .with_context(|| format!("create directive confirmation directory {}", root.display()))?;
    let record_path = root.join(format!(
        "{}.json",
        directive.hash().trim_start_matches("sha256:")
    ));
    let artifact = directive.artifact();
    let record = DirectiveConfirmationRecord {
        schema_version: DIRECTIVE_SCHEMA_VERSION,
        directive_hash: directive.hash().to_string(),
        confirmed_at_epoch: epoch,
        target_run_id: artifact.target_run_id.clone(),
        round: artifact.round,
    };
    if record_path.exists() {
        let bytes = std::fs::read(&record_path).with_context(|| {
            format!(
                "read existing directive confirmation {}",
                record_path.display()
            )
        })?;
        let existing: DirectiveConfirmationRecord = serde_json::from_slice(&bytes)?;
        if existing.directive_hash != record.directive_hash
            || existing.target_run_id != record.target_run_id
            || existing.round != record.round
        {
            bail!("directive confirmation hash collision or stale record");
        }
    } else {
        let mut bytes = serde_json::to_vec_pretty(&record)?;
        bytes.push(b'\n');
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&record_path)
            .with_context(|| {
                format!(
                    "create directive confirmation record {}",
                    record_path.display()
                )
            })?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    let confirmed = ConfirmedDirective {
        directive: directive.clone(),
        record_path,
    };
    confirmed.validate()?;
    Ok(confirmed)
}

fn persist_at_epoch_scoped(
    root: &Path,
    raw: &str,
    target_run_id: &str,
    round: u32,
    epoch: u64,
    events_path: Option<&Path>,
    workspace_root: Option<&Path>,
) -> anyhow::Result<GateSinkOutcome> {
    persist_at_epoch_for_gate_scoped(
        root,
        raw,
        target_run_id,
        round,
        epoch,
        "gate_4",
        None,
        events_path,
        workspace_root,
        GateSinkMode::Persist,
    )
}

enum GateSinkMode {
    Persist,
    Preview,
    Raw,
}

enum GateSinkOutcome {
    Persisted(PersistedDirective),
    Scrubbed(String),
}

fn into_persisted(outcome: GateSinkOutcome) -> PersistedDirective {
    match outcome {
        GateSinkOutcome::Persisted(persisted) => persisted,
        GateSinkOutcome::Scrubbed(_) => unreachable!("persist mode must return a directive"),
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "persist identity and the two scope paths are explicit at the final sink"
)]
fn persist_at_epoch_for_gate_scoped(
    root: &Path,
    raw: &str,
    target_run_id: &str,
    round: u32,
    epoch: u64,
    issued_gate: &str,
    selection: Option<&follow_up_scope::FollowUpScope>,
    events_path: Option<&Path>,
    workspace_root: Option<&Path>,
    mode: GateSinkMode,
) -> anyhow::Result<GateSinkOutcome> {
    let raw = match mode {
        GateSinkMode::Persist | GateSinkMode::Preview => {
            validate_scrubbed_text(raw)?;
            crate::eval_events::final_sink(raw, events_path, workspace_root)
        }
        GateSinkMode::Raw => crate::eval_events::final_sink(raw, events_path, workspace_root),
    };
    if !matches!(mode, GateSinkMode::Persist) {
        return Ok(GateSinkOutcome::Scrubbed(raw));
    }
    if target_run_id.trim().is_empty() {
        bail!("directive target run ID must not be empty");
    }
    if round == 0 {
        bail!("directive round must be positive");
    }
    let (proposal_version, follow_up_scope) = match issued_gate {
        "gate_3" => (
            Some(2),
            Some(
                selection
                    .cloned()
                    .unwrap_or_else(follow_up_scope::FollowUpScope::any_file),
            ),
        ),
        "gate_4" => (None, None),
        other => bail!("directive issued_gate must be gate_3 or gate_4, got `{other}`"),
    };
    let artifact = DirectiveArtifact {
        schema_version: DIRECTIVE_SCHEMA_VERSION,
        raw,
        epoch,
        target_run_id: target_run_id.to_string(),
        round,
        issued_gate: issued_gate.to_string(),
        proposal_version,
        follow_up_scope,
    };
    validate_artifact(&artifact)?;
    let mut bytes = serde_json::to_vec_pretty(&artifact)?;
    bytes.push(b'\n');
    let hash = sha256(&bytes);
    std::fs::create_dir_all(root)
        .with_context(|| format!("create directive directory {}", root.display()))?;
    let path = root.join(format!("{}.json", hash.trim_start_matches("sha256:")));
    if path.exists() {
        let existing = std::fs::read(&path)
            .with_context(|| format!("read existing directive artifact {}", path.display()))?;
        if existing != bytes {
            bail!("directive hash collision or stale artifact");
        }
    } else {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("create directive artifact {}", path.display()))?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    let persisted = PersistedDirective {
        artifact,
        hash,
        path,
    };
    persisted.validate()?;
    Ok(GateSinkOutcome::Persisted(persisted))
}

#[cfg(test)]
fn persist_at_epoch(
    root: &Path,
    raw: &str,
    target_run_id: &str,
    round: u32,
    epoch: u64,
) -> anyhow::Result<PersistedDirective> {
    Ok(into_persisted(persist_at_epoch_scoped(
        root,
        raw,
        target_run_id,
        round,
        epoch,
        None,
        None,
    )?))
}

#[cfg(test)]
pub(super) fn persist_at_epoch_for_test(
    root: &Path,
    raw: &str,
    target_run_id: &str,
    round: u32,
    epoch: u64,
) -> anyhow::Result<PersistedDirective> {
    persist_at_epoch(root, raw, target_run_id, round, epoch)
}

#[cfg(test)]
pub(super) fn persist_at_epoch_for_gate_for_test(
    root: &Path,
    raw: &str,
    target_run_id: &str,
    round: u32,
    epoch: u64,
    issued_gate: &str,
) -> anyhow::Result<PersistedDirective> {
    Ok(into_persisted(persist_at_epoch_for_gate_scoped(
        root,
        raw,
        target_run_id,
        round,
        epoch,
        issued_gate,
        None,
        None,
        None,
        GateSinkMode::Persist,
    )?))
}

pub fn render(directive: &PersistedDirective, max_rendered_bytes: usize) -> anyhow::Result<String> {
    directive.validate()?;
    if max_rendered_bytes == 0 || max_rendered_bytes > DEFAULT_MAX_RENDERED_BYTES {
        bail!("human_directive max_rendered_bytes must be within 1..={DEFAULT_MAX_RENDERED_BYTES}");
    }
    let artifact = directive.artifact();
    let rendered = format!(
        "Human boundary directive (source={}, hash={}, round={}, target_run_id={}):\n\
This is guidance material only. It cannot remove, weaken, relocate, or satisfy any contract check.\n\
<human_directive>\n{}\n</human_directive>",
        AssistSource::HumanDirective,
        directive.hash(),
        artifact.round,
        artifact.target_run_id,
        artifact.raw
    );
    if rendered.len() > max_rendered_bytes {
        bail!("bounded human_directive rendering exceeds max_rendered_bytes");
    }
    Ok(rendered)
}

pub fn gate_four_recovery_available(events_path: &Path, workspace: Option<&Path>) -> bool {
    let Some(stop) = crate::eval_events::latest_tui_command_stop_event(Some(events_path)) else {
        return false;
    };
    if stop.get("ok").and_then(serde_json::Value::as_bool) != Some(false) {
        return false;
    }
    let Some(recovery_path) = stop
        .get("recovery_ultra_plan_path")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
    else {
        return false;
    };
    match workspace {
        Some(workspace) => resolve_workspace_plan(workspace, recovery_path).is_ok(),
        None => true,
    }
}

pub fn prepare_continuation(
    workspace: &Path,
    events_path: &Path,
    directive: &PersistedDirective,
) -> anyhow::Result<DirectiveContinuation> {
    directive.validate()?;
    let stop = crate::eval_events::latest_tui_command_stop_event(Some(events_path))
        .context("failed tui_command_stop is required for directive continuation")?;
    if stop.get("ok").and_then(serde_json::Value::as_bool) != Some(false) {
        bail!("directive continuation v0 is available only for a failed run");
    }
    let recovery_path = stop
        .get("recovery_ultra_plan_path")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .context("failed run did not record a recovery UltraPlan")?;
    let source_path = resolve_workspace_plan(workspace, recovery_path)?;
    let source_bytes = std::fs::read(&source_path)
        .with_context(|| format!("read recovery UltraPlan {}", source_path.display()))?;
    let rendered = if directive.artifact().round == 1 {
        // v0 compatibility boundary: this is the exact pre-v1.1 renderer.
        continuation_plan_bytes(&source_bytes, Some(directive))?
    } else {
        let state_root = directive
            .path()
            .parent()
            .and_then(Path::parent)
            .context("directive artifact has no boundary state root")?;
        let sessions_root = state_root.join("boundary-sessions");
        let run_metadata_root = state_root.join("boundary-directive-runs");
        let last = super::directive_session::record_last_executed_result(
            &sessions_root,
            &run_metadata_root,
            &directive.artifact().target_run_id,
            directive.artifact().round,
            events_path,
            Some(workspace),
        )?;
        match last {
            Some((session, executed_rounds)) => {
                let history = super::directive_session::render_history_with_executed_rounds(
                    session.session(),
                    directive.artifact().round,
                    &executed_rounds,
                    super::directive_session::MAX_HISTORY_RENDERED_BYTES,
                )?;
                continuation_plan_bytes_with_history(&source_bytes, directive, &history)?
            }
            None => continuation_plan_bytes(&source_bytes, Some(directive))?,
        }
    };
    let directory = crate::runtime_paths::plans_dir(workspace);
    std::fs::create_dir_all(&directory)
        .with_context(|| format!("create continuation plan directory {}", directory.display()))?;
    let hash_token = directive.hash().trim_start_matches("sha256:");
    let path = directory.join(format!(
        "directive-round-{}-{}.yaml",
        directive.artifact().round,
        &hash_token[..12]
    ));
    if path.exists() {
        let existing = std::fs::read(&path)
            .with_context(|| format!("read existing continuation plan {}", path.display()))?;
        if existing != rendered {
            bail!("directive continuation plan collision or stale plan");
        }
    } else {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("create directive continuation plan {}", path.display()))?;
        file.write_all(&rendered)?;
        file.sync_all()?;
    }
    let plan_workspace_path = crate::planner::repair::workspace_relative_handoff_path(&path);
    Ok(DirectiveContinuation {
        plan_path: path,
        plan_workspace_path,
        target_run_id: directive.artifact().target_run_id.clone(),
        directive_round: directive.artifact().round,
        directive_hash: directive.hash().to_string(),
        regression_freeze: None,
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "check-again metadata carries the pinned freeze and round identity explicitly"
)]
pub fn ensure_run_metadata_for_check_again(
    root: &Path,
    directive_hash: &str,
    directive_round: u32,
    target_run_id: &str,
    continuation_plan_path: &str,
    regression_freeze_hash: &str,
    regression_check_ids: &[String],
    ok: bool,
) -> anyhow::Result<PathBuf> {
    let suffix = directive_hash_suffix(directive_hash)?;
    let path = root.join(format!("{suffix}.json"));
    if let Some(existing) = load_run_metadata(root, directive_hash)? {
        if existing.directive_round != directive_round
            || existing.target_run_id != target_run_id
            || existing.regression_freeze_hash.as_deref() != Some(regression_freeze_hash)
            || existing.regression_check_ids.as_deref() != Some(regression_check_ids)
        {
            bail!("existing directive run metadata pins different follow-up records");
        }
        return Ok(path);
    }
    let metadata = DirectiveRunMetadata {
        schema_version: DIRECTIVE_SCHEMA_VERSION,
        directive_round,
        directive_hash: directive_hash.to_string(),
        target_run_id: target_run_id.to_string(),
        continuation_plan_path: continuation_plan_path.to_string(),
        same_workspace: true,
        ok,
        regression_freeze_hash: Some(regression_freeze_hash.to_string()),
        regression_check_ids: Some(regression_check_ids.to_vec()),
    };
    validate_run_metadata(&metadata)?;
    let mut bytes = serde_json::to_vec_pretty(&metadata)?;
    bytes.push(b'\n');
    std::fs::create_dir_all(root)
        .with_context(|| format!("create directive run metadata directory {}", root.display()))?;
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .with_context(|| format!("create directive run metadata {}", path.display()))?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    Ok(path)
}

pub fn persist_run_metadata(
    root: &Path,
    continuation: &DirectiveContinuation,
    ok: bool,
) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(root)
        .with_context(|| format!("create directive run metadata directory {}", root.display()))?;
    let suffix = directive_hash_suffix(&continuation.directive_hash)?;
    let path = root.join(format!("{suffix}.json"));
    let metadata = DirectiveRunMetadata {
        schema_version: DIRECTIVE_SCHEMA_VERSION,
        directive_round: continuation.directive_round,
        directive_hash: continuation.directive_hash.clone(),
        target_run_id: continuation.target_run_id.clone(),
        continuation_plan_path: continuation.plan_workspace_path.clone(),
        same_workspace: true,
        ok,
        regression_freeze_hash: continuation
            .regression_freeze
            .as_ref()
            .map(|freeze| freeze.hash().to_string()),
        regression_check_ids: continuation
            .regression_freeze
            .as_ref()
            .map(|freeze| freeze.artifact().check_ids.clone()),
    };
    let mut bytes = serde_json::to_vec_pretty(&metadata)?;
    bytes.push(b'\n');
    if path.exists() {
        let existing = std::fs::read(&path)
            .with_context(|| format!("read directive run metadata {}", path.display()))?;
        if existing != bytes {
            bail!("directive run metadata already records a different terminal result");
        }
    } else {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("create directive run metadata {}", path.display()))?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    Ok(path)
}

fn continuation_plan_bytes(
    source_bytes: &[u8],
    directive: Option<&PersistedDirective>,
) -> anyhow::Result<Vec<u8>> {
    let Some(directive) = directive else {
        return Ok(source_bytes.to_vec());
    };
    let source_text =
        std::str::from_utf8(source_bytes).context("recovery UltraPlan is not UTF-8")?;
    let mut plan = crate::planner::ultra_plan::parse_ultra_plan(source_text)?;
    let mut repair_phases = plan
        .phases
        .iter_mut()
        .filter(|phase| {
            phase.id == "repair" || phase.id == "implement-fix" || phase.id.starts_with("repair-")
        })
        .collect::<Vec<_>>();
    if repair_phases.len() != 1 {
        bail!(
            "directive continuation requires exactly one implement/repair phase; found {}",
            repair_phases.len()
        );
    }
    let rendered_directive = render(directive, DEFAULT_MAX_RENDERED_BYTES)?;
    repair_phases[0].prompt.push_str("\n\n");
    repair_phases[0].prompt.push_str(&rendered_directive);
    let artifact = directive.artifact();
    let mut rendered = format!(
        "# anvil-directive-continuation\n\
directive_schema_version: \"1\"\n\
directive_round: {}\n\
directive_hash: {}\n\
directive_target_run_id: {}\n",
        artifact.round,
        crate::planner::ultra_plan::quote_yaml_string(directive.hash()),
        crate::planner::ultra_plan::quote_yaml_string(&artifact.target_run_id),
    );
    rendered.push_str(&crate::planner::ultra_plan::render_ultra_plan(&plan));
    Ok(rendered.into_bytes())
}

fn continuation_plan_bytes_with_history(
    source_bytes: &[u8],
    directive: &PersistedDirective,
    history: &str,
) -> anyhow::Result<Vec<u8>> {
    let source_text =
        std::str::from_utf8(source_bytes).context("recovery UltraPlan is not UTF-8")?;
    let mut plan = crate::planner::ultra_plan::parse_ultra_plan(source_text)?;
    let mut repair_phases = plan
        .phases
        .iter_mut()
        .filter(|phase| {
            phase.id == "repair" || phase.id == "implement-fix" || phase.id.starts_with("repair-")
        })
        .collect::<Vec<_>>();
    if repair_phases.len() != 1 {
        bail!(
            "directive continuation requires exactly one implement/repair phase; found {}",
            repair_phases.len()
        );
    }
    let rendered_directive = render(directive, DEFAULT_MAX_RENDERED_BYTES)?;
    repair_phases[0].prompt.push_str("\n\n");
    repair_phases[0].prompt.push_str(history);
    repair_phases[0].prompt.push_str("\n\n");
    repair_phases[0].prompt.push_str(&rendered_directive);
    let artifact = directive.artifact();
    let mut rendered = format!(
        "# anvil-directive-continuation\n\
directive_schema_version: \"1\"\n\
directive_round: {}\n\
directive_hash: {}\n\
directive_target_run_id: {}\n",
        artifact.round,
        crate::planner::ultra_plan::quote_yaml_string(directive.hash()),
        crate::planner::ultra_plan::quote_yaml_string(&artifact.target_run_id),
    );
    rendered.push_str(&crate::planner::ultra_plan::render_ultra_plan(&plan));
    Ok(rendered.into_bytes())
}

fn resolve_workspace_plan(workspace: &Path, raw: &str) -> anyhow::Result<PathBuf> {
    let workspace = workspace
        .canonicalize()
        .context("workspace root is not accessible")?;
    let path = Path::new(raw);
    let resolved = if path.is_absolute() {
        path.canonicalize()
            .with_context(|| format!("resolve recovery UltraPlan {raw}"))?
    } else {
        crate::tools::path_guard::resolve_existing(&workspace, raw)?
    };
    if !resolved.starts_with(&workspace) {
        bail!("recovery UltraPlan escapes the continued workspace");
    }
    Ok(resolved)
}

pub(super) fn validate_artifact(artifact: &DirectiveArtifact) -> anyhow::Result<()> {
    if artifact.schema_version != DIRECTIVE_SCHEMA_VERSION {
        bail!("unsupported directive artifact schema version");
    }
    validate_scrubbed_text(&artifact.raw)?;
    if artifact.target_run_id.trim().is_empty() {
        bail!("directive target run ID must not be empty");
    }
    if artifact.round == 0 {
        bail!("directive round must be positive");
    }
    if !matches!(artifact.issued_gate.as_str(), "gate_3" | "gate_4") {
        bail!("directive issued_gate must be gate_3 or gate_4");
    }
    match artifact.proposal_version {
        Some(version) => {
            if version != 2 {
                bail!("unsupported directive proposal version");
            }
            if artifact.issued_gate != "gate_3" {
                bail!("directive proposal version is allowed only for Gate 3");
            }
            let Some(scope) = &artifact.follow_up_scope else {
                bail!("directive proposal version 2 requires a follow-up selection");
            };
            validate_artifact_scope(scope)?;
        }
        None => {
            if artifact.follow_up_scope.is_some() {
                bail!("directive follow-up selection requires proposal version 2");
            }
        }
    }
    Ok(())
}

fn validate_artifact_scope(scope: &follow_up_scope::FollowUpScope) -> anyhow::Result<()> {
    match scope.permission {
        follow_up_scope::FollowUpPermission::AnyFile => {
            if !scope.targets.is_empty() {
                bail!("any-file follow-up permission must not list targets");
            }
        }
        follow_up_scope::FollowUpPermission::OnlyTheseFiles => {
            if scope.targets.is_empty() {
                bail!("only-these-files permission requires a target");
            }
            if scope.targets.windows(2).any(|pair| pair[0] >= pair[1]) {
                bail!("follow-up targets must be unique and sorted");
            }
            for target in &scope.targets {
                crate::tools::path_guard::validate_workspace_relative(target)?;
            }
        }
    }
    Ok(())
}

fn validate_scrubbed_text(raw: &str) -> anyhow::Result<()> {
    if raw.trim().is_empty() {
        bail!("directive must not be empty");
    }
    if raw.len() > MAX_DIRECTIVE_BYTES {
        bail!("directive exceeds the {MAX_DIRECTIVE_BYTES}-byte bound");
    }
    for pattern in credential_patterns()? {
        if pattern.is_match(raw) {
            bail!("directive rejected by credential scrub; no artifact was written");
        }
    }
    Ok(())
}

fn credential_patterns() -> anyhow::Result<Vec<Regex>> {
    [
        r"sk-[A-Za-z0-9_-]{16,}",
        r"AIza[0-9A-Za-z_-]{35}",
        r"gh[pousr]_[A-Za-z0-9]{30,}",
        r"xox[a-z]-[A-Za-z0-9-]{16,}",
        r"AKIA[0-9A-Z]{16}",
        r"eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}",
        r"-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----",
        r"(?i)(?:api[_-]?key|secret|token|authorization)\s*[:=]\s*[^\s]{16,}",
    ]
    .into_iter()
    .map(Regex::new)
    .collect::<Result<Vec<_>, _>>()
    .context("compile directive credential scrub patterns")
}

fn sha256(bytes: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(bytes);
    format!("sha256:{:x}", digest.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifact_is_exact_byte_hashed_and_rendered_verbatim() {
        let root = tempfile::tempdir().unwrap();
        let raw = "README.mdの出力例を実行結果に合わせて修正してください";
        let directive = persist_at_epoch(root.path(), raw, "run-001", 1, 1_722_400_000).unwrap();
        let bytes = std::fs::read(directive.path()).unwrap();
        assert_eq!(directive.hash(), sha256(&bytes));
        assert_eq!(directive.artifact().raw, raw);
        let rendered = render(&directive, DEFAULT_MAX_RENDERED_BYTES).unwrap();
        assert!(rendered.contains(&format!("source={}", AssistSource::HumanDirective)));
        assert!(rendered.contains(raw));
        assert!(rendered.contains("cannot remove, weaken, relocate, or satisfy"));
    }

    #[test]
    fn credential_scrub_rejects_before_writing() {
        let root = tempfile::tempdir().unwrap();
        let credential = format!("use token={}", "a".repeat(24));
        let error = persist_at_epoch(root.path(), &credential, "run-001", 1, 1).unwrap_err();
        assert!(error.to_string().contains("credential scrub"));
        assert!(std::fs::read_dir(root.path()).unwrap().next().is_none());
    }

    #[test]
    fn scrub_preview_matches_the_final_sink_scrub() {
        let root = tempfile::tempdir().unwrap();
        let events = root.path().join("events.jsonl");
        std::fs::write(&events, "").unwrap();
        let raw = "OPENAI_API_KEY=abc";
        let scrubbed = scrub_preview(raw, Some(&events), Some(root.path())).unwrap();
        assert_eq!(
            scrubbed,
            crate::eval_events::final_sink(raw, Some(&events), Some(root.path()))
        );
        assert!(!scrubbed.contains("abc"));
    }

    #[test]
    fn strict_artifact_rejects_unknown_fields_and_invalid_round() {
        let raw = br#"{
          "schema_version": 1,
          "raw": "repair README",
          "epoch": 1,
          "target_run_id": "run-001",
          "round": 0,
          "issued_gate": "gate_4",
          "unexpected": true
        }"#;
        assert!(serde_json::from_slice::<DirectiveArtifact>(raw).is_err());
        let root = tempfile::tempdir().unwrap();
        assert!(persist_at_epoch(root.path(), "repair README", "run-001", 0, 1).is_err());
    }

    #[test]
    fn persisted_bytes_are_immutable() {
        let root = tempfile::tempdir().unwrap();
        let first = persist_at_epoch(root.path(), "repair README", "run-001", 1, 1).unwrap();
        let second = persist_at_epoch(root.path(), "repair README", "run-001", 1, 1).unwrap();
        assert_eq!(first.hash(), second.hash());
        assert_eq!(first.path(), second.path());
    }

    #[test]
    fn gate_four_artifact_bytes_stay_legacy() {
        let root = tempfile::tempdir().unwrap();
        let directive = persist_at_epoch(root.path(), "repair README", "run-001", 1, 123).unwrap();
        assert!(directive.artifact().proposal_version.is_none());
        assert!(directive.artifact().follow_up_scope.is_none());
        let expected = "{\n  \"schema_version\": 1,\n  \"raw\": \"repair README\",\n  \"epoch\": 123,\n  \"target_run_id\": \"run-001\",\n  \"round\": 1,\n  \"issued_gate\": \"gate_4\"\n}\n";
        assert_eq!(std::fs::read_to_string(directive.path()).unwrap(), expected);
    }

    #[test]
    fn failed_run_recovery_plan_gets_directive_only_in_repair_phase() {
        let root = tempfile::tempdir().unwrap();
        let plans = root.path().join(".anvil/plans");
        std::fs::create_dir_all(&plans).unwrap();
        let source_path = plans.join("recovery.yaml");
        let plan = crate::planner::ultra_plan::UltraPlan {
            goal: "repair the CLI".to_string(),
            profile: "python-cli".to_string(),
            style: "default".to_string(),
            intent: "recover".to_string(),
            phases: vec![
                crate::planner::ultra_plan::UltraPhase {
                    id: "inspect-current-state".to_string(),
                    prompt: "inspect".to_string(),
                },
                crate::planner::ultra_plan::UltraPhase {
                    id: "repair-final-acceptance".to_string(),
                    prompt: "repair".to_string(),
                },
                crate::planner::ultra_plan::UltraPhase {
                    id: "verify-recovery".to_string(),
                    prompt: "verify".to_string(),
                },
            ],
        };
        let source = crate::planner::ultra_plan::render_ultra_plan(&plan);
        std::fs::write(&source_path, &source).unwrap();
        let events = root.path().join("events.jsonl");
        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": false,
                "recovery_ultra_plan_path": ".anvil/plans/recovery.yaml",
            }),
        );
        let directive = persist_at_epoch(
            &root.path().join("boundary-directives"),
            "repair README",
            "run-001",
            1,
            1,
        )
        .unwrap();

        let continuation = prepare_continuation(root.path(), &events, &directive).unwrap();
        assert_eq!(continuation.target_run_id, "run-001");
        assert_eq!(continuation.directive_round, 1);
        assert!(
            continuation
                .plan_workspace_path
                .starts_with(".commandagent/plans/")
        );
        let derived_bytes = std::fs::read(&continuation.plan_path).unwrap();
        assert_eq!(
            derived_bytes,
            continuation_plan_bytes(source.as_bytes(), Some(&directive)).unwrap(),
            "the v0 round-1 continuation bytes are the compatibility fixture"
        );
        let derived = String::from_utf8(derived_bytes).unwrap();
        let parsed = crate::planner::ultra_plan::parse_ultra_plan(&derived).unwrap();
        assert_eq!(parsed.phases[0].prompt, "inspect");
        assert!(parsed.phases[1].prompt.contains("source=human_directive"));
        assert!(parsed.phases[1].prompt.contains("repair README"));
        assert_eq!(parsed.phases[2].prompt, "verify");
        assert_eq!(std::fs::read_to_string(source_path).unwrap(), source);
    }

    #[test]
    fn directive_continuation_uses_retained_control_recovery_plan() {
        let root = tempfile::tempdir().unwrap();
        let control_path = root.path().join(".anvil/plans/control.yaml");
        let treatment_relative = ".commandagent/recovery-treatments/attempt-1/workspace/.commandagent/plans/treatment.yaml";
        let treatment_path = root.path().join(treatment_relative);
        std::fs::create_dir_all(control_path.parent().unwrap()).unwrap();
        std::fs::create_dir_all(treatment_path.parent().unwrap()).unwrap();
        let mut plan = crate::planner::ultra_plan::UltraPlan {
            goal: "continue from control".to_string(),
            profile: "generic".to_string(),
            style: "recovery".to_string(),
            intent: "recover".to_string(),
            phases: vec![crate::planner::ultra_plan::UltraPhase {
                id: "repair-final-acceptance".to_string(),
                prompt: "repair control".to_string(),
            }],
        };
        std::fs::write(
            &control_path,
            crate::planner::ultra_plan::render_ultra_plan(&plan),
        )
        .unwrap();
        plan.goal = "discarded treatment".to_string();
        plan.phases[0].prompt = "repair treatment".to_string();
        std::fs::write(
            &treatment_path,
            crate::planner::ultra_plan::render_ultra_plan(&plan),
        )
        .unwrap();
        let events = root.path().join("events.jsonl");
        for event in [
            serde_json::json!({
                "event": "recovery_prompt_saved",
                "recovery_ultra_plan_path": ".anvil/plans/control.yaml",
            }),
            serde_json::json!({
                "event": "recovery_plan_auto_run_start",
                "recovery_ultra_plan_path": ".anvil/plans/control.yaml",
                "recovery_treatment_path": ".commandagent/recovery-treatments/attempt-1/workspace",
            }),
            serde_json::json!({
                "event": "recovery_prompt_saved",
                "recovery_ultra_plan_path": treatment_relative,
            }),
            serde_json::json!({"event": "recovery_control_retained"}),
            serde_json::json!({
                "event": "recovery_promotion_decision",
                "decision": "rejected",
            }),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": false,
                "recovery_ultra_plan_path": treatment_relative,
            }),
        ] {
            crate::eval_events::emit(Some(&events), event);
        }
        let directive = persist_at_epoch(
            &root.path().join("boundary-directives"),
            "keep the control behavior",
            "run-414",
            1,
            1,
        )
        .unwrap();

        let continuation = prepare_continuation(root.path(), &events, &directive).unwrap();
        let derived = std::fs::read_to_string(continuation.plan_path).unwrap();
        let parsed = crate::planner::ultra_plan::parse_ultra_plan(&derived).unwrap();

        assert_eq!(parsed.goal, "continue from control");
        assert!(
            parsed.phases[0]
                .prompt
                .contains("keep the control behavior")
        );
    }

    #[test]
    fn round_two_prompt_contains_round_one_directive_and_evidence_result() {
        let root = tempfile::tempdir().unwrap();
        let plans = root.path().join(".anvil/plans");
        let artifacts = root.path().join("boundary-directives");
        let sessions = root.path().join("boundary-sessions");
        std::fs::create_dir_all(&plans).unwrap();
        let source_path = plans.join("recovery.yaml");
        let plan = crate::planner::ultra_plan::UltraPlan {
            goal: "repair the CLI".to_string(),
            profile: "python-cli".to_string(),
            style: "default".to_string(),
            intent: "recover".to_string(),
            phases: vec![crate::planner::ultra_plan::UltraPhase {
                id: "repair-final-acceptance".to_string(),
                prompt: "repair".to_string(),
            }],
        };
        std::fs::write(
            &source_path,
            crate::planner::ultra_plan::render_ultra_plan(&plan),
        )
        .unwrap();
        let first = persist_at_epoch(
            &artifacts,
            "README outputを実行結果に合わせる",
            "run-001",
            1,
            10,
        )
        .unwrap();
        super::super::directive_session::record_directive(&sessions, &artifacts, &first).unwrap();
        super::persist_run_metadata(
            &root.path().join("boundary-directive-runs"),
            &DirectiveContinuation {
                plan_path: root.path().join("round-one-plan.yaml"),
                plan_workspace_path: ".anvil/plans/round-one-plan.yaml".to_string(),
                target_run_id: "run-001".to_string(),
                directive_round: 1,
                directive_hash: first.hash().to_string(),
                regression_freeze: None,
            },
            true,
        )
        .unwrap();
        let second =
            persist_at_epoch(&artifacts, "起動例をpython3へ戻す", "run-001", 2, 20).unwrap();
        super::super::directive_session::record_directive(&sessions, &artifacts, &second).unwrap();
        let events = root.path().join("events.jsonl");
        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": false,
                "status": "failed",
                "stop_reason": "cli_readme_structure:cli_invocation_missing",
                "recovery_ultra_plan_path": ".anvil/plans/recovery.yaml",
            }),
        );

        let continuation = prepare_continuation(root.path(), &events, &second).unwrap();
        let derived = std::fs::read_to_string(continuation.plan_path).unwrap();
        let parsed = crate::planner::ultra_plan::parse_ultra_plan(&derived).unwrap();
        let prompt = &parsed.phases[0].prompt;
        assert!(prompt.contains("material=session_history"));
        assert!(prompt.contains("README outputを実行結果に合わせる"));
        assert!(prompt.contains("result_verdict: failed"));
        assert!(prompt.contains("cli_readme_structure:cli_invocation_missing"));
        assert!(prompt.contains("起動例をpython3へ戻す"));
    }

    #[test]
    fn directive_absence_preserves_recovery_plan_bytes_exactly() {
        let source = b"# existing header\r\ngoal: \"x\"\r\ncustom spacing\r\n";
        assert_eq!(continuation_plan_bytes(source, None).unwrap(), source);
    }

    #[test]
    fn full_run_and_plan_without_one_repair_phase_are_rejected() {
        let root = tempfile::tempdir().unwrap();
        let plans = root.path().join(".anvil/plans");
        std::fs::create_dir_all(&plans).unwrap();
        let source = crate::planner::ultra_plan::UltraPlan::deterministic(
            "goal",
            "python-cli",
            "default",
            "create",
        );
        std::fs::write(
            plans.join("recovery.yaml"),
            crate::planner::ultra_plan::render_ultra_plan(&source),
        )
        .unwrap();
        let events = root.path().join("events.jsonl");
        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": true,
                "recovery_ultra_plan_path": ".anvil/plans/recovery.yaml",
            }),
        );
        let directive = persist_at_epoch(
            &root.path().join("boundary-directives"),
            "repair README",
            "run-001",
            1,
            1,
        )
        .unwrap();
        assert!(prepare_continuation(root.path(), &events, &directive).is_err());

        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": false,
                "recovery_ultra_plan_path": ".anvil/plans/recovery.yaml",
            }),
        );
        assert!(prepare_continuation(root.path(), &events, &directive).is_err());
    }

    #[test]
    fn directive_run_metadata_records_only_the_nonzero_round_configuration() {
        let root = tempfile::tempdir().unwrap();
        let continuation = DirectiveContinuation {
            plan_path: root.path().join("plan.yaml"),
            plan_workspace_path: ".anvil/plans/plan.yaml".to_string(),
            target_run_id: "run-001".to_string(),
            directive_round: 1,
            directive_hash: format!("sha256:{}", "a".repeat(64)),
            regression_freeze: None,
        };
        let path = persist_run_metadata(root.path(), &continuation, false).unwrap();
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(value["directive_round"], 1);
        assert_eq!(value["directive_hash"], continuation.directive_hash);
        assert_eq!(value["same_workspace"], true);
        assert_eq!(value["ok"], false);
    }

    #[test]
    fn persisted_directive_loads_only_by_its_exact_sha256_identity() {
        let root = tempfile::tempdir().unwrap();
        let persisted = persist_at_epoch(root.path(), "repair README", "run-001", 1, 10).unwrap();
        let loaded = load(root.path(), persisted.hash()).unwrap();
        assert_eq!(loaded, persisted);
        assert!(load(root.path(), "sha256:../escape").is_err());
        assert!(load(root.path(), &format!("sha256:{}", "0".repeat(64))).is_err());
    }

    fn gate_four_evidence(root: &Path) -> PathBuf {
        let plans = root.join(".anvil/plans");
        std::fs::create_dir_all(&plans).unwrap();
        let plan = crate::planner::ultra_plan::UltraPlan {
            goal: "repair the CLI".to_string(),
            profile: "python-cli".to_string(),
            style: "default".to_string(),
            intent: "recover".to_string(),
            phases: vec![crate::planner::ultra_plan::UltraPhase {
                id: "repair-final-acceptance".to_string(),
                prompt: "repair".to_string(),
            }],
        };
        std::fs::write(
            plans.join("recovery.yaml"),
            crate::planner::ultra_plan::render_ultra_plan(&plan),
        )
        .unwrap();
        let events = root.join("events.jsonl");
        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": false,
                "status": "failed",
                "stop_reason": "fixture stop",
                "recovery_ultra_plan_path": ".anvil/plans/recovery.yaml",
            }),
        );
        events
    }

    fn session_directive(
        artifacts: &Path,
        sessions: &Path,
        raw: &str,
        round: u32,
        epoch: u64,
    ) -> PersistedDirective {
        let directive = persist_at_epoch(artifacts, raw, "run-001", round, epoch).unwrap();
        super::super::directive_session::record_directive(sessions, artifacts, &directive).unwrap();
        directive
    }

    fn mark_executed(root: &Path, directive: &PersistedDirective) {
        persist_run_metadata(
            &root.join("boundary-directive-runs"),
            &DirectiveContinuation {
                plan_path: root.join("fixture-plan.yaml"),
                plan_workspace_path: ".anvil/plans/fixture-plan.yaml".to_string(),
                target_run_id: directive.artifact().target_run_id.clone(),
                directive_round: directive.artifact().round,
                directive_hash: directive.hash().to_string(),
                regression_freeze: None,
            },
            true,
        )
        .unwrap();
    }

    fn inject_result(sessions: &Path, round: u32, result: serde_json::Value) {
        let persisted =
            super::super::directive_session::load_for_target(sessions, "run-001").unwrap();
        let path = persisted.path().to_path_buf();
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        value["rounds"][round as usize - 1]["result"] = result;
        let mut bytes = serde_json::to_vec_pretty(&value).unwrap();
        bytes.push(b'\n');
        std::fs::write(&path, &bytes).unwrap();
    }

    #[test]
    fn gate_four_unconfirmed_restart_keeps_history_free_of_the_unconfirmed_round() {
        let root = tempfile::tempdir().unwrap();
        let events = gate_four_evidence(root.path());
        let artifacts = root.path().join("boundary-directives");
        let sessions = root.path().join("boundary-sessions");
        session_directive(&artifacts, &sessions, "unconfirmed first directive", 1, 10);
        let second = session_directive(&artifacts, &sessions, "confirmed second directive", 2, 20);

        let continuation = prepare_continuation(root.path(), &events, &second).unwrap();
        assert_eq!(continuation.directive_round, 2);
        assert!(
            continuation
                .plan_path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("directive-round-2-")
        );
        let derived = std::fs::read_to_string(continuation.plan_path).unwrap();
        assert!(!derived.contains("<human_directive_history>"), "{derived}");
        assert!(
            !derived.contains("unconfirmed first directive"),
            "{derived}"
        );
        assert!(derived.contains("confirmed second directive"), "{derived}");
        let session =
            super::super::directive_session::load_for_target(&sessions, "run-001").unwrap();
        assert!(session.session().rounds[0].result.is_none());
    }

    #[test]
    fn gate_four_fake_result_before_executed_round_is_excluded_from_history() {
        let root = tempfile::tempdir().unwrap();
        let events = gate_four_evidence(root.path());
        let artifacts = root.path().join("boundary-directives");
        let sessions = root.path().join("boundary-sessions");
        session_directive(
            &artifacts,
            &sessions,
            "fake-result unconfirmed first",
            1,
            10,
        );
        inject_result(
            &sessions,
            1,
            serde_json::json!({
                "verdict": "failed",
                "stop_reason": "invented fake result one",
                "evidence_source": "invented-one",
            }),
        );
        let second = session_directive(&artifacts, &sessions, "executed second directive", 2, 20);
        mark_executed(root.path(), &second);
        super::super::directive_session::record_latest_result(
            &sessions, "run-001", 2, &events, None,
        )
        .unwrap();
        let third = session_directive(&artifacts, &sessions, "confirmed third directive", 3, 30);

        let continuation = prepare_continuation(root.path(), &events, &third).unwrap();
        let derived = std::fs::read_to_string(continuation.plan_path).unwrap();
        assert!(derived.contains("<human_directive_history>"), "{derived}");
        assert!(derived.contains("prior_rounds=1"), "{derived}");
        assert!(derived.contains("- round=2 "), "{derived}");
        assert!(derived.contains("executed second directive"), "{derived}");
        assert!(!derived.contains("- round=1 "), "{derived}");
        assert!(
            !derived.contains("fake-result unconfirmed first"),
            "{derived}"
        );
        assert!(!derived.contains("invented fake result one"), "{derived}");
    }

    #[test]
    fn gate_four_fake_result_after_executed_round_is_excluded_from_history() {
        let root = tempfile::tempdir().unwrap();
        let events = gate_four_evidence(root.path());
        let artifacts = root.path().join("boundary-directives");
        let sessions = root.path().join("boundary-sessions");
        let first = session_directive(&artifacts, &sessions, "executed first directive", 1, 10);
        mark_executed(root.path(), &first);
        super::super::directive_session::record_latest_result(
            &sessions, "run-001", 1, &events, None,
        )
        .unwrap();
        session_directive(
            &artifacts,
            &sessions,
            "fake-result unconfirmed second",
            2,
            20,
        );
        inject_result(
            &sessions,
            2,
            serde_json::json!({
                "verdict": "failed",
                "stop_reason": "invented fake result two",
                "evidence_source": "invented-two",
            }),
        );
        let third = session_directive(&artifacts, &sessions, "confirmed third directive", 3, 30);

        let continuation = prepare_continuation(root.path(), &events, &third).unwrap();
        let derived = std::fs::read_to_string(continuation.plan_path).unwrap();
        assert!(derived.contains("<human_directive_history>"), "{derived}");
        assert!(derived.contains("prior_rounds=1"), "{derived}");
        assert!(derived.contains("- round=1 "), "{derived}");
        assert!(derived.contains("executed first directive"), "{derived}");
        assert!(!derived.contains("- round=2 "), "{derived}");
        assert!(
            !derived.contains("fake-result unconfirmed second"),
            "{derived}"
        );
        assert!(!derived.contains("invented fake result two"), "{derived}");
    }

    #[test]
    fn gate_four_confirmed_unexecuted_round_three_is_excluded_when_preparing_round_four() {
        let root = tempfile::tempdir().unwrap();
        let events = gate_four_evidence(root.path());
        let artifacts = root.path().join("boundary-directives");
        let sessions = root.path().join("boundary-sessions");
        let confirmations = root.path().join("boundary-directive-confirmations");
        let first = session_directive(&artifacts, &sessions, "executed first directive", 1, 10);
        mark_executed(root.path(), &first);
        super::super::directive_session::record_latest_result(
            &sessions, "run-001", 1, &events, None,
        )
        .unwrap();
        session_directive(&artifacts, &sessions, "unconfirmed second directive", 2, 20);
        let third = session_directive(&artifacts, &sessions, "confirmed unexecuted third", 3, 30);
        super::confirm(&confirmations, &third).unwrap();
        let fourth = session_directive(&artifacts, &sessions, "confirmed fourth directive", 4, 40);

        let continuation = prepare_continuation(root.path(), &events, &fourth).unwrap();
        let derived = std::fs::read_to_string(continuation.plan_path).unwrap();
        assert!(derived.contains("<human_directive_history>"), "{derived}");
        assert!(derived.contains("prior_rounds=1"), "{derived}");
        assert!(derived.contains("- round=1 "), "{derived}");
        assert!(derived.contains("executed first directive"), "{derived}");
        assert!(!derived.contains("- round=2 "), "{derived}");
        assert!(!derived.contains("- round=3 "), "{derived}");
        assert!(!derived.contains("confirmed unexecuted third"), "{derived}");
    }

    #[test]
    fn gate_four_two_unconfirmed_restarts_prepare_without_history() {
        let root = tempfile::tempdir().unwrap();
        let events = gate_four_evidence(root.path());
        let artifacts = root.path().join("boundary-directives");
        let sessions = root.path().join("boundary-sessions");
        session_directive(&artifacts, &sessions, "unconfirmed first directive", 1, 10);
        session_directive(&artifacts, &sessions, "unconfirmed second directive", 2, 20);
        let third = session_directive(&artifacts, &sessions, "confirmed third directive", 3, 30);

        let continuation = prepare_continuation(root.path(), &events, &third).unwrap();
        let derived = std::fs::read_to_string(continuation.plan_path).unwrap();
        assert!(!derived.contains("<human_directive_history>"), "{derived}");
        assert!(
            !derived.contains("unconfirmed first directive"),
            "{derived}"
        );
        assert!(
            !derived.contains("unconfirmed second directive"),
            "{derived}"
        );
        assert!(derived.contains("confirmed third directive"), "{derived}");
    }

    #[test]
    fn gate_four_mixed_unconfirmed_after_executed_round_renders_only_executed_history() {
        let root = tempfile::tempdir().unwrap();
        let events = gate_four_evidence(root.path());
        let artifacts = root.path().join("boundary-directives");
        let sessions = root.path().join("boundary-sessions");
        let first = session_directive(&artifacts, &sessions, "executed first directive", 1, 10);
        mark_executed(root.path(), &first);
        super::super::directive_session::record_latest_result(
            &sessions, "run-001", 1, &events, None,
        )
        .unwrap();
        session_directive(&artifacts, &sessions, "unconfirmed second directive", 2, 20);
        let third = session_directive(&artifacts, &sessions, "confirmed third directive", 3, 30);

        let continuation = prepare_continuation(root.path(), &events, &third).unwrap();
        let derived = std::fs::read_to_string(continuation.plan_path).unwrap();
        assert!(derived.contains("<human_directive_history>"), "{derived}");
        assert!(derived.contains("prior_rounds=1"), "{derived}");
        assert!(derived.contains("- round=1 "), "{derived}");
        assert!(derived.contains("executed first directive"), "{derived}");
        assert!(derived.contains("result_verdict: failed"), "{derived}");
        assert!(!derived.contains("- round=2 "), "{derived}");
        assert!(
            !derived.contains("unconfirmed second directive"),
            "{derived}"
        );
    }

    #[test]
    fn gate_four_mixed_unconfirmed_before_executed_round_renders_only_executed_history() {
        let root = tempfile::tempdir().unwrap();
        let events = gate_four_evidence(root.path());
        let artifacts = root.path().join("boundary-directives");
        let sessions = root.path().join("boundary-sessions");
        session_directive(&artifacts, &sessions, "unconfirmed first directive", 1, 10);
        let second = session_directive(&artifacts, &sessions, "executed second directive", 2, 20);
        mark_executed(root.path(), &second);
        super::super::directive_session::record_latest_result(
            &sessions, "run-001", 2, &events, None,
        )
        .unwrap();
        let third = session_directive(&artifacts, &sessions, "confirmed third directive", 3, 30);

        let continuation = prepare_continuation(root.path(), &events, &third).unwrap();
        let derived = std::fs::read_to_string(continuation.plan_path).unwrap();
        assert!(derived.contains("<human_directive_history>"), "{derived}");
        assert!(derived.contains("prior_rounds=1"), "{derived}");
        assert!(derived.contains("- round=2 "), "{derived}");
        assert!(derived.contains("executed second directive"), "{derived}");
        assert!(derived.contains("result_verdict: failed"), "{derived}");
        assert!(!derived.contains("- round=1 "), "{derived}");
        assert!(
            !derived.contains("unconfirmed first directive"),
            "{derived}"
        );
    }

    #[test]
    fn executed_round_without_result_keeps_refusing_with_missing_evidence() {
        let root = tempfile::tempdir().unwrap();
        let events = gate_four_evidence(root.path());
        let artifacts = root.path().join("boundary-directives");
        let sessions = root.path().join("boundary-sessions");
        let first = session_directive(&artifacts, &sessions, "executed first directive", 1, 10);
        mark_executed(root.path(), &first);
        let second = session_directive(&artifacts, &sessions, "executed second directive", 2, 20);
        mark_executed(root.path(), &second);
        super::super::directive_session::record_latest_result(
            &sessions, "run-001", 2, &events, None,
        )
        .unwrap();
        let third = session_directive(&artifacts, &sessions, "confirmed third directive", 3, 30);

        let error = prepare_continuation(root.path(), &events, &third).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("directive round 1 has no evidence-derived result"),
            "{error}"
        );
    }

    #[test]
    fn damaged_session_with_fake_result_stays_usable_without_rewriting() {
        let root = tempfile::tempdir().unwrap();
        let events = gate_four_evidence(root.path());
        let artifacts = root.path().join("boundary-directives");
        let sessions = root.path().join("boundary-sessions");
        let confirmations = root.path().join("boundary-directive-confirmations");
        let first = session_directive(&artifacts, &sessions, "first unconfirmed directive", 1, 10);
        let second = session_directive(&artifacts, &sessions, "second confirmed directive", 2, 20);
        super::confirm(&confirmations, &second).unwrap();
        let persisted =
            super::super::directive_session::load_for_target(&sessions, "run-001").unwrap();
        let session_path = persisted.path().to_path_buf();
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&session_path).unwrap()).unwrap();
        value["rounds"][0]["result"] = serde_json::json!({
            "verdict": "failed",
            "stop_reason": "invented legacy result",
            "evidence_source": "invented-source",
        });
        let mut bytes = serde_json::to_vec_pretty(&value).unwrap();
        bytes.push(b'\n');
        std::fs::write(&session_path, &bytes).unwrap();
        let confirmation_path = confirmations.join(format!(
            "{}.json",
            second.hash().trim_start_matches("sha256:")
        ));
        let before_session = std::fs::read(&session_path).unwrap();
        let before_first = std::fs::read(first.path()).unwrap();
        let before_second = std::fs::read(second.path()).unwrap();
        let before_confirmation = std::fs::read(&confirmation_path).unwrap();

        let continuation = prepare_continuation(root.path(), &events, &second).unwrap();
        let derived = std::fs::read_to_string(continuation.plan_path).unwrap();
        assert!(!derived.contains("<human_directive_history>"), "{derived}");
        assert!(!derived.contains("invented legacy result"), "{derived}");
        assert!(
            !derived.contains("first unconfirmed directive"),
            "{derived}"
        );
        assert!(derived.contains("second confirmed directive"), "{derived}");
        assert_eq!(std::fs::read(&session_path).unwrap(), before_session);
        assert_eq!(std::fs::read(first.path()).unwrap(), before_first);
        assert_eq!(std::fs::read(second.path()).unwrap(), before_second);
        assert_eq!(
            std::fs::read(&confirmation_path).unwrap(),
            before_confirmation
        );

        let existing_rounds =
            super::super::directive_session::load_for_target(&sessions, "run-001")
                .unwrap()
                .session()
                .rounds
                .clone();
        let third = persist_at_epoch(&artifacts, "third directive", "run-001", 3, 30).unwrap();
        super::super::directive_session::record_directive(&sessions, &artifacts, &third).unwrap();
        let grown = super::super::directive_session::load_for_target(&sessions, "run-001").unwrap();
        assert_eq!(
            &grown.session().rounds[..existing_rounds.len()],
            &existing_rounds[..]
        );
        assert_eq!(std::fs::read(first.path()).unwrap(), before_first);
        assert_eq!(std::fs::read(second.path()).unwrap(), before_second);
        assert_eq!(
            std::fs::read(&confirmation_path).unwrap(),
            before_confirmation
        );
    }

    #[test]
    fn damaged_session_with_two_unconfirmed_rounds_and_unexecuted_round_three_stays_usable() {
        let root = tempfile::tempdir().unwrap();
        let events = gate_four_evidence(root.path());
        let artifacts = root.path().join("boundary-directives");
        let sessions = root.path().join("boundary-sessions");
        let confirmations = root.path().join("boundary-directive-confirmations");
        let first = session_directive(&artifacts, &sessions, "first unconfirmed directive", 1, 10);
        let second =
            session_directive(&artifacts, &sessions, "second unconfirmed directive", 2, 20);
        let third = session_directive(&artifacts, &sessions, "third confirmed directive", 3, 30);
        super::confirm(&confirmations, &third).unwrap();
        let persisted =
            super::super::directive_session::load_for_target(&sessions, "run-001").unwrap();
        let session_path = persisted.path().to_path_buf();
        assert!(
            persisted
                .session()
                .rounds
                .iter()
                .all(|round| round.result.is_none())
        );
        let confirmation_path = confirmations.join(format!(
            "{}.json",
            third.hash().trim_start_matches("sha256:")
        ));
        let before_session = std::fs::read(&session_path).unwrap();
        let before_first = std::fs::read(first.path()).unwrap();
        let before_second = std::fs::read(second.path()).unwrap();
        let before_third = std::fs::read(third.path()).unwrap();
        let before_confirmation = std::fs::read(&confirmation_path).unwrap();

        let continuation = prepare_continuation(root.path(), &events, &third).unwrap();
        let derived = std::fs::read_to_string(continuation.plan_path).unwrap();
        assert!(!derived.contains("<human_directive_history>"), "{derived}");
        assert!(
            !derived.contains("first unconfirmed directive"),
            "{derived}"
        );
        assert!(
            !derived.contains("second unconfirmed directive"),
            "{derived}"
        );
        assert!(derived.contains("third confirmed directive"), "{derived}");
        assert_eq!(std::fs::read(&session_path).unwrap(), before_session);
        assert_eq!(std::fs::read(first.path()).unwrap(), before_first);
        assert_eq!(std::fs::read(second.path()).unwrap(), before_second);
        assert_eq!(std::fs::read(third.path()).unwrap(), before_third);
        assert_eq!(
            std::fs::read(&confirmation_path).unwrap(),
            before_confirmation
        );
    }

    #[test]
    fn run_metadata_rejects_invalid_directive_hash_before_path_use() {
        let root = tempfile::tempdir().unwrap();
        let continuation = DirectiveContinuation {
            plan_path: root.path().join("plan.yaml"),
            plan_workspace_path: ".anvil/plans/plan.yaml".to_string(),
            target_run_id: "run-001".to_string(),
            directive_round: 1,
            directive_hash: "sha256:../escape".to_string(),
            regression_freeze: None,
        };
        let error = persist_run_metadata(root.path(), &continuation, true).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("directive hash must be sha256 followed by 64 hexadecimal characters"),
            "{error}"
        );
        assert!(std::fs::read_dir(root.path()).unwrap().next().is_none());
    }
}
