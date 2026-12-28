//! Bounded cold-start wait configuration and policy (Issue #1508).
//!
//! `cold_start_timeout_secs` is a preset-only key. Cold-start waiting is off by
//! default, explicitly enabled by that key, or auto-enabled for a declared
//! CommandInfer configuration (reusing [`commandinfer::is_commandinfer`]).
//! `--chat-retries 0` disables it: there is no separate cold-start budget.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;

use super::default_preset;
use super::{
    Config, ProviderRole, commandinfer, expand_env_references, parse_string_value,
    strip_toml_comment,
};

pub const PRESET_KEY: &str = "cold_start_timeout_secs";

/// The ceiling used when CommandInfer is auto-enabled without the preset key.
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;

const AUTO_SOURCE: &str = "default:commandinfer";

#[derive(Debug, Clone)]
struct StageDeadlineSlot {
    inner: Arc<Mutex<Option<Instant>>>,
}

impl Default for StageDeadlineSlot {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(None)),
        }
    }
}

impl StageDeadlineSlot {
    fn get(&self) -> Option<Instant> {
        *self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn set(&self, deadline: Option<Instant>) {
        *self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = deadline;
    }
}

/// Restores the previous stage deadline on drop (stage end, early return or
/// panic) so a finished stage can never bound the next call.
pub struct StageDeadlineGuard {
    slot: StageDeadlineSlot,
    previous: Option<Instant>,
}

impl StageDeadlineGuard {
    pub fn update(&self, deadline: Instant) {
        self.slot.set(Some(deadline));
    }
}

impl Drop for StageDeadlineGuard {
    fn drop(&mut self) {
        self.slot.set(self.previous);
    }
}

#[derive(Debug, Clone)]
struct RenegotiationSettledSlot {
    inner: Arc<Mutex<bool>>,
}

impl Default for RenegotiationSettledSlot {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(false)),
        }
    }
}

impl RenegotiationSettledSlot {
    fn get(&self) -> bool {
        *self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn set(&self, settled: bool) {
        *self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = settled;
    }
}

/// The resolved cold-start wait ceiling for one run.
#[derive(Debug, Clone)]
pub struct Resolved {
    enabled: bool,
    timeout_secs: u64,
    source: String,
    stage_deadline: StageDeadlineSlot,
    renegotiation_settled: RenegotiationSettledSlot,
}

impl Default for Resolved {
    fn default() -> Self {
        Self {
            enabled: false,
            timeout_secs: 0,
            source: "default".to_string(),
            stage_deadline: StageDeadlineSlot::default(),
            renegotiation_settled: RenegotiationSettledSlot::default(),
        }
    }
}

impl PartialEq for Resolved {
    fn eq(&self, other: &Self) -> bool {
        self.enabled == other.enabled
            && self.timeout_secs == other.timeout_secs
            && self.source == other.source
    }
}

impl Eq for Resolved {}

impl Resolved {
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn timeout_secs(&self) -> u64 {
        self.timeout_secs
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn ceiling(&self) -> Duration {
        Duration::from_secs(self.timeout_secs)
    }

    /// The absolute stage deadline currently active for this run, if any.
    pub fn stage_deadline(&self) -> Option<Instant> {
        self.stage_deadline.get()
    }

    /// Install the stage wall-clock end time. `None` for a stage with no
    /// wall-clock limit; the returned guard restores the outer value on drop.
    pub fn enter_stage_deadline(
        &self,
        now: Instant,
        remaining: Duration,
    ) -> Option<StageDeadlineGuard> {
        if remaining.is_zero() || remaining == Duration::MAX {
            return None;
        }
        let deadline = now.checked_add(remaining)?;
        let guard = StageDeadlineGuard {
            slot: self.stage_deadline.clone(),
            previous: self.stage_deadline.get(),
        };
        guard.update(deadline);
        Some(guard)
    }

    /// Whether the before-display `/v1/models` read found no usable model for
    /// this run or session. Every client built for it then keeps the configured
    /// model instead of reading the list again, so the model sent equals the
    /// model shown (Issue #1631).
    pub(crate) fn renegotiation_settled(&self) -> bool {
        self.renegotiation_settled.get()
    }

    pub(crate) fn mark_renegotiation_settled(&self) {
        self.renegotiation_settled.set(true);
    }

    pub(crate) fn reset_renegotiation_settled(&self) {
        self.renegotiation_settled.set(false);
    }
}

/// Which bound stopped a cold-start wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitLimit {
    Ceiling,
    CallTimeout,
    StageDeadline,
}

#[derive(Debug)]
struct ColdStartExhaustedInner(String);

impl std::fmt::Display for ColdStartExhaustedInner {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ColdStartExhaustedInner {}

/// Typed cold-start exhaustion error. Its outer display carries the actionable
/// message, and the inner cause (shown with `{:#}`) carries the limit detail.
#[derive(Debug)]
pub struct ColdStartExhausted {
    outer: String,
    inner: ColdStartExhaustedInner,
}

impl ColdStartExhausted {
    pub fn new(outer: impl Into<String>, inner: impl Into<String>) -> Self {
        Self {
            outer: outer.into(),
            inner: ColdStartExhaustedInner(inner.into()),
        }
    }
}

impl std::fmt::Display for ColdStartExhausted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.outer)
    }
}

impl std::error::Error for ColdStartExhausted {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.inner)
    }
}

/// Whether the error chain contains a typed cold-start exhaustion error, even
/// when wrapped in anyhow context by a caller.
pub fn is_exhausted(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.downcast_ref::<ColdStartExhausted>().is_some())
}

/// The remaining wait and the limit that produced it, including the absolute
/// stage deadline when a stage wall clock is active.
pub fn wait_budget(
    ceiling: Duration,
    call_timeout: Duration,
    elapsed: Duration,
    stage_deadline: Option<Instant>,
    now: Instant,
) -> (Duration, WaitLimit) {
    let mut remaining = ceiling.saturating_sub(elapsed);
    let mut limit = WaitLimit::Ceiling;
    let call_remaining = call_timeout.saturating_sub(elapsed);
    if call_remaining <= remaining {
        remaining = call_remaining;
        limit = WaitLimit::CallTimeout;
    }
    if let Some(stage_deadline) = stage_deadline {
        let stage_remaining = stage_deadline.saturating_duration_since(now);
        if stage_remaining <= remaining {
            remaining = stage_remaining;
            limit = WaitLimit::StageDeadline;
        }
    }
    (remaining, limit)
}

/// The cold-start resolution for one role. Auto-enabling for CommandInfer is
/// not inherited by a non-CommandInfer role sharing the same run; an explicit
/// preset key still applies to every role it covers.
pub fn for_role(config: &Config, role_is_commandinfer: bool) -> Resolved {
    let resolved = &config.field_sources.cold_start;
    if resolved.source.as_str() == AUTO_SOURCE && !role_is_commandinfer {
        Resolved::default()
    } else {
        resolved.clone()
    }
}

impl Config {
    /// Resolve cold-start configuration after the rest of the config exists,
    /// keeping the call site in `config.rs` to one line.
    pub(super) fn with_resolved_cold_start(
        mut self,
        cli_preset: Option<&str>,
        no_preset: bool,
    ) -> anyhow::Result<Self> {
        let selected_preset = default_preset::resolve_effective_preset_name(
            &self.workspace_root,
            cli_preset,
            no_preset,
        )?;
        let resolved = resolve(selected_preset.as_deref(), &self)?;
        self.field_sources.cold_start = resolved;
        Ok(self)
    }
}

pub(crate) fn parse_u64_value(
    path: &Path,
    line_no: usize,
    key: &str,
    value: &str,
) -> anyhow::Result<u64> {
    let value = if value.starts_with('"') {
        parse_string_value(path, line_no, key, value)?
    } else {
        expand_env_references(value)
            .with_context(|| format!("{}:{} {key}", path.display(), line_no))?
    };
    value
        .parse::<u64>()
        .with_context(|| format!("{}:{} {key} expects an integer", path.display(), line_no))
}

/// Validate the preset key value. The value is never echoed.
pub(super) fn parse_preset_value(
    path: &Path,
    line_no: usize,
    name: &str,
    key: &str,
    value: &str,
) -> anyhow::Result<()> {
    let full_key = format!("preset.{name}.{key}");
    if parse_u64_value(path, line_no, &full_key, value)? == 0 {
        anyhow::bail!(
            "{}:{} {full_key} must be a positive integer (the value is not shown)",
            path.display(),
            line_no
        );
    }
    Ok(())
}

/// Resolve the cold-start ceiling from the already-resolved preset name, else
/// auto-enable for CommandInfer, else keep cold-start off.
pub(super) fn resolve(selected_preset: Option<&str>, config: &Config) -> anyhow::Result<Resolved> {
    if config.chat_retries == 0 {
        return Ok(Resolved::default());
    }
    let workspace_root = &config.workspace_root;
    let explicit = selected_preset
        .map(|name| preset_timeout(workspace_root, name, &mut Vec::new()))
        .transpose()?
        .flatten();
    if let Some((timeout_secs, source)) = explicit {
        return Ok(Resolved {
            enabled: true,
            timeout_secs,
            source,
            stage_deadline: StageDeadlineSlot::default(),
            renegotiation_settled: RenegotiationSettledSlot::default(),
        });
    }
    if commandinfer::is_commandinfer(config) {
        return Ok(Resolved {
            enabled: true,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            source: AUTO_SOURCE.to_string(),
            stage_deadline: StageDeadlineSlot::default(),
            renegotiation_settled: RenegotiationSettledSlot::default(),
        });
    }
    Ok(Resolved::default())
}

fn preset_timeout(
    root: &Path,
    name: &str,
    chain: &mut Vec<String>,
) -> anyhow::Result<Option<(u64, String)>> {
    if chain.iter().any(|entry| entry == name) {
        return Ok(None);
    }
    chain.push(name.to_string());
    let mut timeout = None;
    let mut parent = None;
    for path in super::config_paths(root) {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let mut in_section = false;
        for (index, raw_line) in text.lines().enumerate() {
            let line = strip_toml_comment(raw_line).trim();
            if line.is_empty() {
                continue;
            }
            if let Some(section) = line
                .strip_prefix('[')
                .and_then(|line| line.strip_suffix(']'))
            {
                in_section = section.trim().strip_prefix("preset.").map(str::trim) == Some(name);
                continue;
            }
            if !in_section {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            let full_key = format!("preset.{name}.{key}");
            if key == PRESET_KEY && timeout.is_none() {
                parse_preset_value(&path, index + 1, name, key, value)?;
                timeout = Some((
                    parse_u64_value(&path, index + 1, &full_key, value)?,
                    format!("preset:{name}"),
                ));
            } else if key == "extends" && parent.is_none() {
                parent = Some(parse_string_value(&path, index + 1, &full_key, value)?);
            }
        }
    }
    let result = match (timeout, parent) {
        (Some(found), _) => Some(found),
        (None, Some(parent)) => preset_timeout(root, &parent, chain)?,
        (None, None) => None,
    };
    chain.pop();
    Ok(result)
}

/// Responses a cold-start-enabled backend uses while its model or server warms.
pub fn is_cold_start_status(status: u16) -> bool {
    matches!(status, 502..=504)
}

/// Permanent client errors are reported immediately with a typed event.
pub fn is_permanent_failure_status(status: u16) -> bool {
    (400..=499).contains(&status) && status != 429
}

/// Bounded backoff in seconds for the Nth cold-start wait (1, 2, 4, 8).
pub fn backoff_secs(failed_attempt: usize) -> u64 {
    1_u64 << (failed_attempt.saturating_sub(1).min(3) as u32)
}

/// The integer-seconds form of a `Retry-After` header, when present and valid.
pub fn retry_after_secs(value: Option<&str>) -> Option<u64> {
    value?.trim().parse::<u64>().ok()
}

/// Whether this role's client should re-read `/v1/models` before its first
/// chat request: cold-start enabled, declared CommandInfer, default model only.
/// The model origin is derived from structure, so a model chosen by the user
/// (or inherited from a chosen one) is never treated as the built-in default.
pub fn renegotiate_default_model(config: &Config, role: ProviderRole) -> bool {
    if !config.field_sources.cold_start.enabled || !commandinfer::is_commandinfer(config) {
        return false;
    }
    if config.field_sources.cold_start.renegotiation_settled() {
        return false;
    }
    super::model_origin::role_is_builtin_default(config, role)
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::Path;

    use super::*;
    use crate::config::commandinfer::Status;
    use crate::config::{DEFAULT_MODEL, OpenAiCompatibleConfig};
    use crate::tools::profile_tools::effects::config_for_test;

    fn commandinfer_config() -> Config {
        let mut config = config_for_test(Path::new("."));
        config.openai_compatible = Some(OpenAiCompatibleConfig {
            base_url: "http://127.0.0.1:9/v1".to_string(),
            api_key_env: None,
            executor: true,
            planner: true,
            classifier: true,
            openrouter_provider: None,
            classifier_disable_thinking: false,
            commandinfer: Status {
                declared: true,
                ..Status::default()
            },
        });
        config.field_sources.cold_start = Resolved {
            enabled: true,
            timeout_secs: 5,
            source: "preset:test".to_string(),
            stage_deadline: StageDeadlineSlot::default(),
            renegotiation_settled: RenegotiationSettledSlot::default(),
        };
        config
    }

    fn set_inherited_models(config: &mut Config, model: &str) {
        config.model = model.to_string();
        config.planner_model = model.to_string();
        config.classifier_model = model.to_string();
        config.field_sources.model = "default".to_string();
        config.field_sources.planner_model = "default".to_string();
        config.field_sources.classifier_model = "default:planner".to_string();
    }

    #[test]
    fn default_chain_alone_may_renegotiate() {
        let mut config = commandinfer_config();
        set_inherited_models(&mut config, DEFAULT_MODEL);
        for role in [
            ProviderRole::Executor,
            ProviderRole::Planner,
            ProviderRole::Classifier,
        ] {
            assert!(renegotiate_default_model(&config, role), "{role:?}");
        }
    }

    #[test]
    fn a_model_chosen_by_preset_or_flag_is_not_renegotiated_even_when_inherited() {
        let mut config = commandinfer_config();
        set_inherited_models(&mut config, "chosen");
        config.field_sources.model = "preset:ci".to_string();
        for role in [
            ProviderRole::Executor,
            ProviderRole::Planner,
            ProviderRole::Classifier,
        ] {
            assert!(!renegotiate_default_model(&config, role), "{role:?}");
        }

        let mut flagged = commandinfer_config();
        set_inherited_models(&mut flagged, DEFAULT_MODEL);
        flagged.field_sources.model = "flag".to_string();
        for role in [
            ProviderRole::Executor,
            ProviderRole::Planner,
            ProviderRole::Classifier,
        ] {
            assert!(!renegotiate_default_model(&flagged, role), "{role:?}");
        }
    }

    #[test]
    fn cold_start_must_be_enabled_and_commandinfer_declared() {
        let mut config = commandinfer_config();
        set_inherited_models(&mut config, DEFAULT_MODEL);
        config.field_sources.cold_start = Resolved::default();
        assert!(!renegotiate_default_model(&config, ProviderRole::Executor));

        let mut undeclared = commandinfer_config();
        set_inherited_models(&mut undeclared, DEFAULT_MODEL);
        undeclared.openai_compatible.as_mut().unwrap().commandinfer = Status::default();
        assert!(!renegotiate_default_model(
            &undeclared,
            ProviderRole::Executor
        ));
    }

    fn serve_models_once(body: String) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake provider");
        let address = listener.local_addr().expect("fake address");
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buffer = [0_u8; 2048];
            let _ = stream.read(&mut buffer);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream
                .write_all(response.as_bytes())
                .expect("write response");
        });
        (format!("http://{address}"), handle)
    }

    #[test]
    fn resolved_default_models_do_not_change_context_budget_or_status() {
        use crate::config::commandinfer::{HostKind, Outcome};
        let body = serde_json::json!({
            "object": "list",
            "data": [
                { "id": "first-served", "max_model_len": 32_768 },
                { "id": "chosen", "max_model_len": 65_536 }
            ]
        })
        .to_string();
        let (url, server) = serve_models_once(body);
        let mut config = commandinfer_config();
        config.openai_compatible.as_mut().unwrap().base_url = url;
        config.openai_compatible.as_mut().unwrap().commandinfer = Status {
            declared: true,
            host_kind: Some(HostKind::Loopback),
            outcome: Outcome::NotNegotiated {
                reason: "connection failed".to_string(),
            },
            ..Status::default()
        };
        set_inherited_models(&mut config, DEFAULT_MODEL);
        config.context_budget = 12_345;
        config.field_sources.context_budget = "flag".to_string();

        let mut state = crate::providers::startup_model::PendingModelResolution::default();
        let changed = crate::providers::startup_model::resolve_pending_default_models(
            &mut config,
            &|| false,
            &mut state,
        )
        .expect("resolve pending models");
        server.join().expect("fake provider");

        assert!(changed);
        assert_eq!(config.model, "first-served");
        assert_eq!(config.planner_model, "first-served");
        assert_eq!(config.classifier_model, "first-served");
        assert_eq!(config.field_sources.model, "commandinfer:negotiated");
        assert_eq!(
            config.field_sources.planner_model,
            "commandinfer:negotiated"
        );
        assert_eq!(
            config.field_sources.classifier_model,
            "commandinfer:negotiated"
        );
        assert_eq!(
            config.context_budget, 12_345,
            "the re-read must not change context_budget"
        );
        assert_eq!(config.field_sources.context_budget, "flag");
        let status = &config.openai_compatible.as_ref().unwrap().commandinfer;
        assert_eq!(status.max_model_len, None);
        assert_eq!(status.max_model_len_model, None);
        assert!(matches!(status.outcome, Outcome::NotNegotiated { .. }));
    }

    #[test]
    fn a_chosen_inherited_model_is_not_resolved_by_the_startup_hook() {
        let mut config = commandinfer_config();
        set_inherited_models(&mut config, "chosen");
        config.field_sources.model = "preset:ci".to_string();
        let started = Instant::now();
        let mut state = crate::providers::startup_model::PendingModelResolution::default();
        let changed = crate::providers::startup_model::resolve_pending_default_models(
            &mut config,
            &|| false,
            &mut state,
        )
        .expect("no pending roles");
        assert!(!changed);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(config.model, "chosen");
        assert_eq!(config.planner_model, "chosen");
        assert_eq!(config.classifier_model, "chosen");
        assert_eq!(config.field_sources.model, "preset:ci");
        assert_eq!(config.field_sources.planner_model, "default");
        assert_eq!(config.field_sources.classifier_model, "default:planner");
    }
}
