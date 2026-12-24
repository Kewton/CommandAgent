use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::directive::{DirectiveArtifact, PersistedDirective};

const SESSION_SCHEMA_VERSION: u8 = 1;
const MAX_SESSION_ROUNDS: usize = 64;
pub const MAX_HISTORY_RENDERED_BYTES: usize = 24_000;
const MAX_HISTORY_FIELD_BYTES: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectiveRoundResult {
    pub verdict: String,
    pub stop_reason: String,
    pub evidence_source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectiveSessionRound {
    pub round: u32,
    pub directive_hash: String,
    pub artifact_path: String,
    pub raw: String,
    pub epoch: u64,
    pub issued_gate: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<DirectiveRoundResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectiveSession {
    schema_version: u8,
    pub session_id: String,
    pub target_run_id: String,
    pub created_epoch: u64,
    pub rounds: Vec<DirectiveSessionRound>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedDirectiveSession {
    session: DirectiveSession,
    path: PathBuf,
}

impl PersistedDirectiveSession {
    pub fn session(&self) -> &DirectiveSession {
        &self.session
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

pub fn record_directive(
    sessions_root: &Path,
    directive_root: &Path,
    directive: &PersistedDirective,
) -> anyhow::Result<PersistedDirectiveSession> {
    directive.validate()?;
    let artifact = directive.artifact();
    let session_id = session_id(&artifact.target_run_id);
    let session_dir = sessions_root.join(&session_id);
    let path = session_dir.join("session.json");
    let mut session = if path.is_file() {
        read_session(&path)?
    } else {
        DirectiveSession {
            schema_version: SESSION_SCHEMA_VERSION,
            session_id: session_id.clone(),
            target_run_id: artifact.target_run_id.clone(),
            created_epoch: artifact.epoch,
            rounds: legacy_rounds_before(directive_root, artifact)?,
        }
    };
    if session.target_run_id != artifact.target_run_id {
        bail!("directive session target lineage changed");
    }
    let round = round_from(directive);
    if let Some(existing) = session
        .rounds
        .iter_mut()
        .find(|existing| existing.round == artifact.round)
    {
        if !same_directive_identity(existing, &round) {
            if existing.result.is_some() {
                bail!("directive session round collision or stale artifact");
            }
            *existing = round;
        }
    } else {
        let expected = session.rounds.len() as u32 + 1;
        if artifact.round != expected {
            bail!(
                "directive session round must be contiguous: expected {expected}, got {}",
                artifact.round
            );
        }
        session.rounds.push(round);
    }
    validate_session(&session)?;
    std::fs::create_dir_all(&session_dir)
        .with_context(|| format!("create directive session {}", session_dir.display()))?;
    write_session(&path, &session)?;
    Ok(PersistedDirectiveSession { session, path })
}

pub fn record_latest_result(
    sessions_root: &Path,
    target_run_id: &str,
    round: u32,
    events_path: &Path,
    workspace_root: Option<&Path>,
) -> anyhow::Result<PersistedDirectiveSession> {
    let events = read_result_events(events_path)?;
    let projection = super::directive::follow_up_scope::project_follow_up(&events);
    let follow_up = match projection {
        Some(projection)
            if super::directive::directive_hash_suffix(&projection.directive_hash).is_err() =>
        {
            bail!(
                "{}",
                projection.stop_reason.unwrap_or_else(|| {
                    "could not confirm: follow-up records are incomplete".to_string()
                })
            );
        }
        Some(projection)
            if projection.directive_round == round
                && projection.directive_target_run_id == target_run_id =>
        {
            Some(projection)
        }
        _ => None,
    };
    let (verdict, stop_reason) = match follow_up.as_ref() {
        Some(projection) => {
            let stop_reason = projection
                .stop_reason
                .as_deref()
                .map(|value| {
                    if projection.later_run_started {
                        value
                            .strip_prefix("follow-up confirmation still pending: ")
                            .unwrap_or(value)
                            .to_string()
                    } else {
                        value.to_string()
                    }
                })
                .unwrap_or_else(|| "not_recorded".to_string());
            let verdict = if projection.inspection_incomplete {
                "failed".to_string()
            } else {
                projection.state.as_str().to_string()
            };
            (verdict, stop_reason)
        }
        None => {
            let event = latest_stop_event(&events)?;
            (
                event
                    .get("verdict")
                    .or_else(|| event.get("status"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
                event
                    .get("stop_reason")
                    .or_else(|| event.get("primary_reason"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("not_recorded")
                    .to_string(),
            )
        }
    };
    record_result_values(
        sessions_root,
        target_run_id,
        round,
        &verdict,
        &stop_reason,
        events_path,
        workspace_root,
        false,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "round result fields are explicit at the sink"
)]
pub fn record_host_verdict_result(
    sessions_root: &Path,
    target_run_id: &str,
    round: u32,
    verdict: &str,
    stop_reason: &str,
    events_path: &Path,
    workspace_root: Option<&Path>,
) -> anyhow::Result<PersistedDirectiveSession> {
    record_result_values(
        sessions_root,
        target_run_id,
        round,
        verdict,
        stop_reason,
        events_path,
        workspace_root,
        false,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "round result fields are explicit at the sink"
)]
pub fn record_check_again_result(
    sessions_root: &Path,
    target_run_id: &str,
    round: u32,
    verdict: &str,
    stop_reason: &str,
    events_path: &Path,
    workspace_root: Option<&Path>,
) -> anyhow::Result<PersistedDirectiveSession> {
    record_result_values(
        sessions_root,
        target_run_id,
        round,
        verdict,
        stop_reason,
        events_path,
        workspace_root,
        true,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "round result fields are explicit at the sink"
)]
fn record_result_values(
    sessions_root: &Path,
    target_run_id: &str,
    round: u32,
    verdict: &str,
    stop_reason: &str,
    events_path: &Path,
    workspace_root: Option<&Path>,
    allow_update: bool,
) -> anyhow::Result<PersistedDirectiveSession> {
    let persisted = load_for_target(sessions_root, target_run_id)?;
    let mut session = persisted.session;
    let scrub = |value: &str| {
        super::directive::scrub_recorded_text(value, Some(events_path), workspace_root)
    };
    let result = DirectiveRoundResult {
        verdict: scrub(verdict)?,
        stop_reason: scrub(stop_reason)?,
        evidence_source: scrub(&events_path.display().to_string())?,
    };
    let target = session
        .rounds
        .iter_mut()
        .find(|candidate| candidate.round == round)
        .with_context(|| format!("directive session has no round {round}"))?;
    let unchanged = target.result.as_ref() == Some(&result);
    if let Some(existing) = &target.result
        && existing != &result
        && !allow_update
    {
        bail!("directive session round result changed after evidence was recorded");
    }
    target.result = Some(result);
    validate_session(&session)?;
    if !unchanged {
        write_session(&persisted.path, &session)?;
    }
    Ok(PersistedDirectiveSession {
        session,
        path: persisted.path,
    })
}

pub fn record_last_executed_result(
    sessions_root: &Path,
    run_metadata_root: &Path,
    target_run_id: &str,
    current_round: u32,
    events_path: &Path,
    workspace_root: Option<&Path>,
) -> anyhow::Result<Option<(PersistedDirectiveSession, Vec<u32>)>> {
    if current_round < 2 {
        bail!("directive history is injected only from round 2 onward");
    }
    let persisted = load_for_target(sessions_root, target_run_id)?;
    let prior_count = persisted
        .session
        .rounds
        .iter()
        .filter(|round| round.round < current_round)
        .count();
    if prior_count + 1 != current_round as usize {
        bail!("directive history is incomplete for the requested round");
    }
    verify_run_metadata_against_session(run_metadata_root, &persisted.session)?;
    let mut executed_before = Vec::new();
    for round in persisted
        .session
        .rounds
        .iter()
        .filter(|round| round.round < current_round)
    {
        if run_record_matches_session_round(
            run_metadata_root,
            round,
            &persisted.session.target_run_id,
        )? {
            executed_before.push(round.round);
        }
    }
    let Some(last_round) = executed_before.last().copied() else {
        return Ok(None);
    };
    let session = record_latest_result(
        sessions_root,
        target_run_id,
        last_round,
        events_path,
        workspace_root,
    )?;
    Ok(Some((session, executed_before)))
}

fn verify_run_metadata_against_session(
    run_metadata_root: &Path,
    session: &DirectiveSession,
) -> anyhow::Result<()> {
    let entries = match std::fs::read_dir(run_metadata_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "read directive run metadata directory {}",
                    run_metadata_root.display()
                )
            });
        }
    };
    for entry in entries {
        let path = entry?.path();
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let bytes = std::fs::read(&path)
            .with_context(|| format!("read directive run metadata {}", path.display()))?;
        let metadata = super::directive::parse_run_metadata(&bytes, &path)?;
        if metadata.target_run_id != session.target_run_id {
            continue;
        }
        super::directive::validate_run_metadata(&metadata)?;
        let stem = path
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        if stem.len() != 64 || !stem.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            bail!("directive run metadata file name must be 64 hexadecimal characters");
        }
        if format!("sha256:{stem}") != metadata.directive_hash {
            bail!("directive run metadata file name does not match its directive hash");
        }
        if !session.rounds.iter().any(|round| {
            round.round == metadata.directive_round
                && round.directive_hash == metadata.directive_hash
        }) {
            bail!(
                "directive run metadata round {} is not in the directive session",
                metadata.directive_round
            );
        }
    }
    Ok(())
}

fn run_record_matches_session_round(
    run_metadata_root: &Path,
    round: &DirectiveSessionRound,
    target_run_id: &str,
) -> anyhow::Result<bool> {
    let suffix = super::directive::directive_hash_suffix(&round.directive_hash)?;
    let path = run_metadata_root.join(format!("{suffix}.json"));
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("read directive run metadata {}", path.display()));
        }
    };
    let metadata = super::directive::parse_run_metadata(&bytes, &path)?;
    super::directive::validate_run_metadata(&metadata)?;
    if metadata.target_run_id != target_run_id {
        bail!("directive run metadata target lineage differs from the directive session");
    }
    if metadata.directive_hash != round.directive_hash || metadata.directive_round != round.round {
        bail!(
            "directive run metadata does not match directive session round {}",
            round.round
        );
    }
    Ok(true)
}

pub fn render_history(
    session: &DirectiveSession,
    current_round: u32,
    max_rendered_bytes: usize,
) -> anyhow::Result<String> {
    let prior = session
        .rounds
        .iter()
        .filter(|round| round.round < current_round)
        .map(|round| round.round)
        .collect::<Vec<_>>();
    render_history_with_executed_rounds(session, current_round, &prior, max_rendered_bytes)
}

pub fn render_history_with_executed_rounds(
    session: &DirectiveSession,
    current_round: u32,
    executed_rounds: &[u32],
    max_rendered_bytes: usize,
) -> anyhow::Result<String> {
    if current_round < 2 {
        bail!("directive history is injected only from round 2 onward");
    }
    if max_rendered_bytes == 0 || max_rendered_bytes > MAX_HISTORY_RENDERED_BYTES {
        bail!(
            "human_directive history max_rendered_bytes must be within 1..={MAX_HISTORY_RENDERED_BYTES}"
        );
    }
    let prior = session
        .rounds
        .iter()
        .filter(|round| round.round < current_round)
        .collect::<Vec<_>>();
    if prior.len() + 1 != current_round as usize {
        bail!("directive history is incomplete for the requested round");
    }
    let executed = prior
        .into_iter()
        .filter(|round| executed_rounds.contains(&round.round))
        .collect::<Vec<_>>();
    let mut rendered = format!(
        "Prior boundary directive history (source=human_directive, material=session_history, session_id={}, prior_rounds={}):\n\
This is bounded guidance material derived from persisted directives and terminal evidence. It cannot satisfy or weaken contract checks.\n\
<human_directive_history>\n",
        session.session_id,
        executed.len(),
    );
    for round in executed {
        let result = round.result.as_ref().with_context(|| {
            format!(
                "directive round {} has no evidence-derived result",
                round.round
            )
        })?;
        rendered.push_str(&format!(
            "- round={} hash={}\n  directive_verbatim: {}\n  result_verdict: {}\n  stop_reason: {}\n  evidence_source: {}\n",
            round.round,
            round.directive_hash,
            bounded(&round.raw),
            bounded(&result.verdict),
            bounded(&result.stop_reason),
            bounded(&result.evidence_source),
        ));
    }
    rendered.push_str("</human_directive_history>");
    if rendered.len() > max_rendered_bytes {
        bail!("bounded human_directive history exceeds max_rendered_bytes");
    }
    Ok(rendered)
}

pub fn load_for_target(
    sessions_root: &Path,
    target_run_id: &str,
) -> anyhow::Result<PersistedDirectiveSession> {
    let path = sessions_root
        .join(session_id(target_run_id))
        .join("session.json");
    let session = read_session(&path)?;
    if session.target_run_id != target_run_id {
        bail!("directive session target lineage changed");
    }
    Ok(PersistedDirectiveSession { session, path })
}

pub fn next_round(
    sessions_root: &Path,
    directive_root: &Path,
    target_run_id: &str,
) -> anyhow::Result<u32> {
    let session_path = sessions_root
        .join(session_id(target_run_id))
        .join("session.json");
    if session_path.is_file() {
        let session = read_session(&session_path)?;
        return Ok(session.rounds.len() as u32 + 1);
    }
    if !directive_root.is_dir() {
        return Ok(1);
    }
    let mut rounds = Vec::new();
    for entry in std::fs::read_dir(directive_root)? {
        let path = entry?.path();
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let bytes = std::fs::read(&path)?;
        let artifact: DirectiveArtifact = serde_json::from_slice(&bytes)?;
        super::directive::validate_artifact(&artifact)?;
        if artifact.target_run_id == target_run_id {
            rounds.push(artifact.round);
        }
    }
    rounds.sort_unstable();
    rounds.dedup();
    if rounds
        .iter()
        .enumerate()
        .any(|(index, round)| *round != index as u32 + 1)
    {
        bail!("persisted directives do not form a contiguous session history");
    }
    Ok(rounds.len() as u32 + 1)
}

fn legacy_rounds_before(
    directive_root: &Path,
    current: &DirectiveArtifact,
) -> anyhow::Result<Vec<DirectiveSessionRound>> {
    if current.round <= 1 || !directive_root.is_dir() {
        return Ok(Vec::new());
    }
    let mut rounds = Vec::new();
    for entry in std::fs::read_dir(directive_root).with_context(|| {
        format!(
            "read directive artifact directory {}",
            directive_root.display()
        )
    })? {
        let path = entry?.path();
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let bytes = std::fs::read(&path)
            .with_context(|| format!("read legacy directive artifact {}", path.display()))?;
        let artifact: DirectiveArtifact = serde_json::from_slice(&bytes)
            .with_context(|| format!("parse legacy directive artifact {}", path.display()))?;
        super::directive::validate_artifact(&artifact)?;
        if artifact.target_run_id == current.target_run_id && artifact.round < current.round {
            rounds.push(round_from_parts(&artifact, &sha256(&bytes)));
        }
    }
    rounds.sort_by_key(|round| round.round);
    for (index, round) in rounds.iter().enumerate() {
        if round.round != index as u32 + 1 {
            bail!("legacy directive artifacts do not form a contiguous session history");
        }
    }
    Ok(rounds)
}

fn round_from(directive: &PersistedDirective) -> DirectiveSessionRound {
    round_from_parts(directive.artifact(), directive.hash())
}

fn round_from_parts(artifact: &DirectiveArtifact, hash: &str) -> DirectiveSessionRound {
    DirectiveSessionRound {
        round: artifact.round,
        directive_hash: hash.to_string(),
        artifact_path: format!(
            "boundary-directives/{}.json",
            hash.trim_start_matches("sha256:")
        ),
        raw: artifact.raw.clone(),
        epoch: artifact.epoch,
        issued_gate: artifact.issued_gate.clone(),
        result: None,
    }
}

fn same_directive_identity(left: &DirectiveSessionRound, right: &DirectiveSessionRound) -> bool {
    left.round == right.round
        && left.directive_hash == right.directive_hash
        && left.artifact_path == right.artifact_path
        && left.raw == right.raw
        && left.epoch == right.epoch
        && left.issued_gate == right.issued_gate
}

fn read_result_events(path: &Path) -> anyhow::Result<Vec<serde_json::Value>> {
    let file = std::fs::File::open(path)
        .with_context(|| format!("open directive result evidence {}", path.display()))?;
    let mut events = Vec::new();
    for line in BufReader::new(file).lines() {
        let line = line?;
        events.push(
            serde_json::from_str(&line)
                .with_context(|| format!("parse directive result evidence {}", path.display()))?,
        );
    }
    Ok(events)
}

fn latest_stop_event(events: &[serde_json::Value]) -> anyhow::Result<serde_json::Value> {
    events
        .iter()
        .rev()
        .find(|value| {
            value.get("event").and_then(serde_json::Value::as_str) == Some("tui_command_stop")
        })
        .cloned()
        .context("directive result requires tui_command_stop evidence")
}

fn bounded(value: &str) -> String {
    if value.len() <= MAX_HISTORY_FIELD_BYTES {
        return value.replace(['\n', '\r'], " ");
    }
    let mut end = MAX_HISTORY_FIELD_BYTES;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", value[..end].replace(['\n', '\r'], " "))
}

fn read_session(path: &Path) -> anyhow::Result<DirectiveSession> {
    let session: DirectiveSession = serde_json::from_slice(
        &std::fs::read(path)
            .with_context(|| format!("read directive session {}", path.display()))?,
    )
    .with_context(|| format!("parse directive session {}", path.display()))?;
    validate_session(&session)?;
    Ok(session)
}

fn write_session(path: &Path, session: &DirectiveSession) -> anyhow::Result<()> {
    let mut bytes = serde_json::to_vec_pretty(session)?;
    bytes.push(b'\n');
    let temporary = path.with_extension("json.tmp");
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&temporary)
        .with_context(|| format!("write directive session temporary {}", temporary.display()))?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    std::fs::rename(&temporary, path)
        .with_context(|| format!("replace directive session {}", path.display()))?;
    Ok(())
}

fn validate_session(session: &DirectiveSession) -> anyhow::Result<()> {
    if session.schema_version != SESSION_SCHEMA_VERSION {
        bail!("unsupported directive session schema version");
    }
    if session.session_id != session_id(&session.target_run_id) {
        bail!("directive session ID does not match its target lineage");
    }
    if session.rounds.is_empty() || session.rounds.len() > MAX_SESSION_ROUNDS {
        bail!("directive session rounds must be within 1..={MAX_SESSION_ROUNDS}");
    }
    for (index, round) in session.rounds.iter().enumerate() {
        if round.round != index as u32 + 1 {
            bail!("directive session rounds must be contiguous");
        }
        if super::directive::directive_hash_suffix(&round.directive_hash).is_err()
            || round.raw.trim().is_empty()
        {
            bail!("directive session round is incomplete");
        }
    }
    Ok(())
}

fn session_id(target_run_id: &str) -> String {
    let digest = sha256(target_run_id.as_bytes());
    format!("session-{}", &digest["sha256:".len()..][..24])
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
    fn session_contains_round_one_without_moving_v0_artifact() {
        let root = tempfile::tempdir().unwrap();
        let artifacts = root.path().join("boundary-directives");
        let sessions = root.path().join("boundary-sessions");
        let directive = super::super::directive::persist_at_epoch_for_test(
            &artifacts,
            "repair README",
            "run-001",
            1,
            10,
        )
        .unwrap();
        let artifact_path = directive.path().to_path_buf();
        let artifact_bytes = std::fs::read(&artifact_path).unwrap();

        let persisted = record_directive(&sessions, &artifacts, &directive).unwrap();
        assert_eq!(persisted.session().rounds.len(), 1);
        assert_eq!(persisted.session().rounds[0].raw, "repair README");
        assert_eq!(std::fs::read(artifact_path).unwrap(), artifact_bytes);
    }

    #[test]
    fn round_two_imports_immutable_legacy_round_one() {
        let root = tempfile::tempdir().unwrap();
        let artifacts = root.path().join("boundary-directives");
        let sessions = root.path().join("boundary-sessions");
        let first = super::super::directive::persist_at_epoch_for_test(
            &artifacts,
            "first instruction",
            "run-001",
            1,
            10,
        )
        .unwrap();
        let first_bytes = std::fs::read(first.path()).unwrap();
        let second = super::super::directive::persist_at_epoch_for_test(
            &artifacts,
            "second instruction",
            "run-001",
            2,
            20,
        )
        .unwrap();

        let persisted = record_directive(&sessions, &artifacts, &second).unwrap();
        assert_eq!(persisted.session().rounds.len(), 2);
        assert_eq!(persisted.session().rounds[0].directive_hash, first.hash());
        assert_eq!(persisted.session().rounds[1].directive_hash, second.hash());
        assert_eq!(std::fs::read(first.path()).unwrap(), first_bytes);
    }

    #[test]
    fn history_contains_all_prior_directives_and_evidence_results() {
        let root = tempfile::tempdir().unwrap();
        let artifacts = root.path().join("boundary-directives");
        let sessions = root.path().join("boundary-sessions");
        let first = super::super::directive::persist_at_epoch_for_test(
            &artifacts,
            "first instruction",
            "run-001",
            1,
            10,
        )
        .unwrap();
        record_directive(&sessions, &artifacts, &first).unwrap();
        let second = super::super::directive::persist_at_epoch_for_test(
            &artifacts,
            "second instruction",
            "run-001",
            2,
            20,
        )
        .unwrap();
        record_directive(&sessions, &artifacts, &second).unwrap();
        let events = root.path().join("events.jsonl");
        std::fs::write(
            &events,
            "{\"event\":\"tui_command_stop\",\"status\":\"failed\",\"stop_reason\":\"structural gate failed\"}\n",
        )
        .unwrap();
        let persisted = record_latest_result(&sessions, "run-001", 1, &events, None).unwrap();
        let history = render_history(persisted.session(), 2, MAX_HISTORY_RENDERED_BYTES).unwrap();
        assert!(history.contains("first instruction"));
        assert!(history.contains("result_verdict: failed"));
        assert!(history.contains("stop_reason: structural gate failed"));
        assert!(!history.contains("second instruction"));
    }

    #[test]
    fn recorded_result_uses_the_events_path_report_catalog() {
        crate::sensitive_data::reset_scopes_for_tests();
        let root = tempfile::tempdir().unwrap();
        let artifacts = root.path().join("boundary-directives");
        let sessions = root.path().join("boundary-sessions");
        let first = super::super::directive::persist_at_epoch_for_test(
            &artifacts,
            "first instruction",
            "run-001",
            1,
            10,
        )
        .unwrap();
        record_directive(&sessions, &artifacts, &first).unwrap();
        let events = root.path().join("events.jsonl");
        let alpha = "SYNTHETIC_SESSION_OVERLAP_ALPHA";
        let tail = "ALPHA_BETA_TAIL";
        let spanning = format!("Stop reason: {alpha}");
        let combined = format!("{alpha}_BETA_TAIL");
        std::fs::write(
            &events,
            format!(
                "{}\n",
                serde_json::json!({"event": "tui_command_stop", "status": "failed", "stop_reason": combined})
            ),
        )
        .unwrap();
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        for value in [spanning.as_str(), tail] {
            catalog
                .register_credential("SYNTHETIC_API_KEY", value)
                .unwrap();
        }
        crate::sensitive_data::install_scope(catalog, None, Some(&events));
        crate::sensitive_data::set_current(None);
        let persisted = record_latest_result(&sessions, "run-001", 1, &events, None).unwrap();
        let stored = std::fs::read_to_string(persisted.path()).unwrap();
        crate::sensitive_data::reset_scopes_for_tests();
        for leaked in ["SYNTHETIC_SESSION_OVERLAP", "BETA_TAIL"] {
            assert!(!stored.contains(leaked), "{leaked} leaked: {stored}");
        }
        assert!(stored.contains("<redacted>"), "{stored}");
    }

    fn run_metadata_json(
        directive_round: u32,
        directive_hash: &str,
        target_run_id: &str,
    ) -> Vec<u8> {
        let mut bytes = serde_json::to_vec_pretty(&serde_json::json!({
            "schema_version": 1,
            "directive_round": directive_round,
            "directive_hash": directive_hash,
            "target_run_id": target_run_id,
            "continuation_plan_path": ".anvil/plans/fixture.yaml",
            "same_workspace": true,
            "ok": true,
        }))
        .unwrap();
        bytes.push(b'\n');
        bytes
    }

    fn run_metadata_path(runs: &Path, hash: &str) -> PathBuf {
        runs.join(format!("{}.json", hash.strip_prefix("sha256:").unwrap()))
    }

    #[test]
    fn run_metadata_failures_are_rejected_closed() {
        let root = tempfile::tempdir().unwrap();
        let artifacts = root.path().join("boundary-directives");
        let sessions = root.path().join("boundary-sessions");
        let first = super::super::directive::persist_at_epoch_for_test(
            &artifacts,
            "first instruction",
            "run-001",
            1,
            10,
        )
        .unwrap();
        record_directive(&sessions, &artifacts, &first).unwrap();
        let second = super::super::directive::persist_at_epoch_for_test(
            &artifacts,
            "second instruction",
            "run-001",
            2,
            20,
        )
        .unwrap();
        record_directive(&sessions, &artifacts, &second).unwrap();
        let events = root.path().join("events.jsonl");
        std::fs::write(
            &events,
            "{\"event\":\"tui_command_stop\",\"status\":\"failed\"}\n",
        )
        .unwrap();

        let expect_error = |runs: &Path, expected: &str| {
            let error = record_last_executed_result(&sessions, runs, "run-001", 2, &events, None)
                .unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        };
        let fresh_runs = || {
            let root = tempfile::tempdir().unwrap();
            let runs = root.path().join("boundary-directive-runs");
            std::fs::create_dir_all(&runs).unwrap();
            (root, runs)
        };

        // corrupt JSON at the session round's hash path
        {
            let (_case, runs) = fresh_runs();
            std::fs::write(run_metadata_path(&runs, first.hash()), b"not json").unwrap();
            expect_error(&runs, "parse directive run metadata");
        }

        // wrong schema version
        {
            let (_case, runs) = fresh_runs();
            let mut metadata: serde_json::Value =
                serde_json::from_slice(&run_metadata_json(1, first.hash(), "run-001")).unwrap();
            metadata["schema_version"] = serde_json::json!(2);
            std::fs::write(
                run_metadata_path(&runs, first.hash()),
                serde_json::to_vec_pretty(&metadata).unwrap(),
            )
            .unwrap();
            expect_error(&runs, "unsupported directive run metadata schema version");
        }

        // round mismatch with the session
        {
            let (_case, runs) = fresh_runs();
            std::fs::write(
                run_metadata_path(&runs, first.hash()),
                run_metadata_json(2, first.hash(), "run-001"),
            )
            .unwrap();
            expect_error(
                &runs,
                "directive run metadata round 2 is not in the directive session",
            );
        }

        // hash mismatch with the file name
        {
            let (_case, runs) = fresh_runs();
            std::fs::write(
                run_metadata_path(&runs, first.hash()),
                run_metadata_json(1, second.hash(), "run-001"),
            )
            .unwrap();
            expect_error(
                &runs,
                "directive run metadata file name does not match its directive hash",
            );
        }

        // target mismatch with the session lineage
        {
            let (_case, runs) = fresh_runs();
            std::fs::write(
                run_metadata_path(&runs, first.hash()),
                run_metadata_json(1, first.hash(), "run-002"),
            )
            .unwrap();
            expect_error(
                &runs,
                "directive run metadata target lineage differs from the directive session",
            );
        }

        // invalid directive hash shape
        {
            let (_case, runs) = fresh_runs();
            std::fs::write(
                run_metadata_path(&runs, first.hash()),
                run_metadata_json(1, "sha256:short", "run-001"),
            )
            .unwrap();
            expect_error(
                &runs,
                "directive hash must be sha256 followed by 64 hexadecimal characters",
            );
        }

        // reverse check: a same-target run record for a round not in the session
        {
            let (_case, runs) = fresh_runs();
            let orphan = format!("sha256:{}", "c".repeat(64));
            std::fs::write(
                run_metadata_path(&runs, &orphan),
                run_metadata_json(5, &orphan, "run-001"),
            )
            .unwrap();
            expect_error(
                &runs,
                "directive run metadata round 5 is not in the directive session",
            );
        }

        // file name hash disagrees with the record hash
        {
            let (_case, runs) = fresh_runs();
            let mismatched_stem = "d".repeat(64);
            std::fs::write(
                runs.join(format!("{mismatched_stem}.json")),
                run_metadata_json(1, first.hash(), "run-001"),
            )
            .unwrap();
            expect_error(
                &runs,
                "directive run metadata file name does not match its directive hash",
            );
        }

        // non-hash file name for a same-target record
        {
            let (_case, runs) = fresh_runs();
            std::fs::write(
                runs.join("bad.json"),
                run_metadata_json(1, first.hash(), "run-001"),
            )
            .unwrap();
            expect_error(
                &runs,
                "directive run metadata file name must be 64 hexadecimal characters",
            );
        }

        // missing directory and ignored entries still mean "not executed"
        {
            let missing = tempfile::tempdir().unwrap();
            let runs = missing.path().join("boundary-directive-runs");
            assert!(
                record_last_executed_result(&sessions, &runs, "run-001", 2, &events, None)
                    .unwrap()
                    .is_none()
            );
        }
        {
            let (_case, runs) = fresh_runs();
            std::fs::write(runs.join("notes.txt"), b"ignored").unwrap();
            std::fs::write(
                run_metadata_path(&runs, second.hash()),
                run_metadata_json(2, second.hash(), "run-002"),
            )
            .unwrap();
            assert!(
                record_last_executed_result(&sessions, &runs, "run-001", 2, &events, None)
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[test]
    fn render_history_lists_only_rounds_with_evidence_results() {
        let root = tempfile::tempdir().unwrap();
        let artifacts = root.path().join("boundary-directives");
        let sessions = root.path().join("boundary-sessions");
        for (raw, round, epoch) in [
            ("first executed", 1, 10),
            ("second unexecuted", 2, 20),
            ("third pending", 3, 30),
        ] {
            let directive = super::super::directive::persist_at_epoch_for_test(
                &artifacts, raw, "run-001", round, epoch,
            )
            .unwrap();
            record_directive(&sessions, &artifacts, &directive).unwrap();
        }
        let events = root.path().join("events.jsonl");
        std::fs::write(
            &events,
            "{\"event\":\"tui_command_stop\",\"status\":\"failed\",\"stop_reason\":\"fixture stop\"}\n",
        )
        .unwrap();
        let persisted = record_latest_result(&sessions, "run-001", 1, &events, None).unwrap();
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(persisted.path()).unwrap()).unwrap();
        value["rounds"][1]["result"] = serde_json::json!({
            "verdict": "failed",
            "stop_reason": "invented fake result",
            "evidence_source": "invented-source",
        });
        let mut bytes = serde_json::to_vec_pretty(&value).unwrap();
        bytes.push(b'\n');
        std::fs::write(persisted.path(), &bytes).unwrap();
        let persisted = load_for_target(&sessions, "run-001").unwrap();
        let history = render_history_with_executed_rounds(
            persisted.session(),
            3,
            &[1],
            MAX_HISTORY_RENDERED_BYTES,
        )
        .unwrap();
        assert!(history.contains("prior_rounds=1"), "{history}");
        assert!(history.contains("- round=1 "), "{history}");
        assert!(history.contains("first executed"), "{history}");
        assert!(!history.contains("- round=2 "), "{history}");
        assert!(!history.contains("second unexecuted"), "{history}");
        assert!(!history.contains("invented fake result"), "{history}");
        assert!(!history.contains("third pending"), "{history}");

        let missing = tempfile::tempdir().unwrap();
        let artifacts = missing.path().join("boundary-directives");
        let sessions = missing.path().join("boundary-sessions");
        let first = super::super::directive::persist_at_epoch_for_test(
            &artifacts,
            "executed without result",
            "run-001",
            1,
            10,
        )
        .unwrap();
        record_directive(&sessions, &artifacts, &first).unwrap();
        let second = super::super::directive::persist_at_epoch_for_test(
            &artifacts,
            "second pending",
            "run-001",
            2,
            20,
        )
        .unwrap();
        record_directive(&sessions, &artifacts, &second).unwrap();
        let persisted = load_for_target(&sessions, "run-001").unwrap();
        let error = render_history_with_executed_rounds(
            persisted.session(),
            2,
            &[1],
            MAX_HISTORY_RENDERED_BYTES,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("directive round 1 has no evidence-derived result"),
            "{error}"
        );
    }

    #[test]
    fn session_rejects_directive_hash_shaped_like_a_path() {
        let root = tempfile::tempdir().unwrap();
        let artifacts = root.path().join("boundary-directives");
        let sessions = root.path().join("boundary-sessions");
        let first = super::super::directive::persist_at_epoch_for_test(
            &artifacts,
            "first instruction",
            "run-001",
            1,
            10,
        )
        .unwrap();
        let persisted = record_directive(&sessions, &artifacts, &first).unwrap();
        let session_path = persisted.path().to_path_buf();
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&session_path).unwrap()).unwrap();
        value["rounds"][0]["directive_hash"] = serde_json::json!("sha256:../escape");
        let mut bytes = serde_json::to_vec_pretty(&value).unwrap();
        bytes.push(b'\n');
        std::fs::write(&session_path, &bytes).unwrap();

        let error = load_for_target(&sessions, "run-001").unwrap_err();
        assert!(
            error
                .to_string()
                .contains("directive session round is incomplete"),
            "{error}"
        );
    }

    #[test]
    fn record_latest_result_skips_rewrite_when_result_is_unchanged() {
        let root = tempfile::tempdir().unwrap();
        let artifacts = root.path().join("boundary-directives");
        let sessions = root.path().join("boundary-sessions");
        let first = super::super::directive::persist_at_epoch_for_test(
            &artifacts,
            "first instruction",
            "run-001",
            1,
            10,
        )
        .unwrap();
        record_directive(&sessions, &artifacts, &first).unwrap();
        let events = root.path().join("events.jsonl");
        std::fs::write(
            &events,
            "{\"event\":\"tui_command_stop\",\"status\":\"failed\",\"stop_reason\":\"fixture stop\"}\n",
        )
        .unwrap();
        let persisted = record_latest_result(&sessions, "run-001", 1, &events, None).unwrap();
        let session_path = persisted.path().to_path_buf();
        let compact = serde_json::to_vec(persisted.session()).unwrap();
        std::fs::write(&session_path, &compact).unwrap();

        record_latest_result(&sessions, "run-001", 1, &events, None).unwrap();
        assert_eq!(std::fs::read(&session_path).unwrap(), compact);
    }

    #[test]
    fn record_latest_result_matches_the_final_sink_scrub() {
        let root = tempfile::tempdir().unwrap();
        let artifacts = root.path().join("boundary-directives");
        let sessions = root.path().join("boundary-sessions");
        let first = super::super::directive::persist_at_epoch_for_test(
            &artifacts,
            "first instruction",
            "run-001",
            1,
            10,
        )
        .unwrap();
        record_directive(&sessions, &artifacts, &first).unwrap();
        let events = root.path().join("events.jsonl");
        let stop_reason = "could not use sk-ABCDEFGHIJKLMNOPQRSTUVWX";
        std::fs::write(
            &events,
            format!(
                "{{\"event\":\"tui_command_stop\",\"status\":\"failed\",\"stop_reason\":\"{stop_reason}\"}}\n"
            ),
        )
        .unwrap();
        let persisted = record_latest_result(&sessions, "run-001", 1, &events, None).unwrap();
        let result = persisted.session().rounds[0].result.as_ref().unwrap();
        assert_eq!(
            result.stop_reason,
            crate::eval_events::final_sink(stop_reason, Some(&events), None)
        );
    }

    #[test]
    fn earlier_round_incomplete_comparison_does_not_block_gate_four_result() {
        let root = tempfile::tempdir().unwrap();
        let artifacts = root.path().join("boundary-directives");
        let sessions = root.path().join("boundary-sessions");
        let first = super::super::directive::persist_at_epoch_for_test(
            &artifacts,
            "first instruction",
            "run-001",
            1,
            10,
        )
        .unwrap();
        record_directive(&sessions, &artifacts, &first).unwrap();
        let second = super::super::directive::persist_at_epoch_for_test(
            &artifacts,
            "gate four instruction",
            "run-001",
            2,
            20,
        )
        .unwrap();
        record_directive(&sessions, &artifacts, &second).unwrap();
        let events = root.path().join("events.jsonl");
        let lines = [
            serde_json::json!({
                "event": "human_directive_continuation_started",
                "directive_hash": first.hash(),
                "directive_round": 1,
                "directive_target_run_id": "run-001",
                "host_verdict_required": true,
            }),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": true,
                "status": "completed",
                "assurance_level": "full",
                "final_acceptance_status": "full_success",
                "effective_profile": "python-cli",
            }),
            serde_json::json!({
                "event": "follow_up_host_verdict",
                "directive_hash": first.hash(),
                "directive_round": 1,
                "directive_target_run_id": "run-001",
                "ok": false,
                "verdict": "failed",
                "inspection_incomplete": true,
                "stop_reason": "could not confirm: inspection incomplete",
                "changed_files": [],
                "changed_file_count": 0,
                "changes": [],
                "out_of_target_files": [],
                "out_of_target_count": 0,
                "excluded_locations": [],
                "permission": "any_file",
                "targets": [],
                "check_results": [],
            }),
            serde_json::json!({
                "event": "human_directive_continuation_stopped",
                "directive_hash": first.hash(),
                "directive_round": 1,
                "directive_target_run_id": "run-001",
                "ok": false,
                "stop_reason": "could not confirm: inspection incomplete",
            }),
            serde_json::json!({"event": "run_start"}),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": true,
                "status": "completed",
                "effective_profile": "python-cli",
                "stop_reason": "completed",
            }),
        ];
        std::fs::write(
            &events,
            lines
                .iter()
                .map(|line| line.to_string())
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();

        let persisted = record_latest_result(&sessions, "run-001", 2, &events, None).unwrap();
        let result = persisted.session().rounds[1].result.as_ref().unwrap();
        assert_eq!(result.verdict, "completed");
    }

    #[test]
    fn matching_round_incomplete_comparison_records_failed_not_success() {
        let root = tempfile::tempdir().unwrap();
        let artifacts = root.path().join("boundary-directives");
        let sessions = root.path().join("boundary-sessions");
        let first = super::super::directive::persist_at_epoch_for_test(
            &artifacts,
            "first instruction",
            "run-001",
            1,
            10,
        )
        .unwrap();
        record_directive(&sessions, &artifacts, &first).unwrap();
        let events = root.path().join("events.jsonl");
        let lines = [
            serde_json::json!({
                "event": "human_directive_continuation_started",
                "directive_hash": first.hash(),
                "directive_round": 1,
                "directive_target_run_id": "run-001",
                "host_verdict_required": true,
            }),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": true,
                "status": "completed",
                "assurance_level": "full",
                "final_acceptance_status": "full_success",
                "effective_profile": "python-cli",
            }),
            serde_json::json!({
                "event": "follow_up_host_verdict",
                "directive_hash": first.hash(),
                "directive_round": 1,
                "directive_target_run_id": "run-001",
                "ok": false,
                "verdict": "failed",
                "inspection_incomplete": true,
                "stop_reason": "could not confirm: inspection incomplete",
                "changed_files": [],
                "changed_file_count": 0,
                "changes": [],
                "out_of_target_files": [],
                "out_of_target_count": 0,
                "excluded_locations": [],
                "permission": "any_file",
                "targets": [],
                "check_results": [],
            }),
            serde_json::json!({
                "event": "human_directive_continuation_stopped",
                "directive_hash": first.hash(),
                "directive_round": 1,
                "directive_target_run_id": "run-001",
                "ok": false,
                "stop_reason": "could not confirm: inspection incomplete",
            }),
        ];
        std::fs::write(
            &events,
            lines
                .iter()
                .map(|line| line.to_string())
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();
        let persisted = record_latest_result(&sessions, "run-001", 1, &events, None).unwrap();
        let result = persisted.session().rounds[0].result.as_ref().unwrap();
        assert_eq!(result.verdict, "failed");
        assert!(result.stop_reason.contains("could not confirm"));
    }
}
