//! CommandInfer declaration predicate, capability negotiation, and defaults
//! (Issue #1516).
//!
//! "This is CommandInfer" is decided only from the declaration: an explicit
//! `provider = "commandinfer"` preset, or an `openai-compatible` base URL built
//! from `COMMANDINFER_BASE_URL`. URL shape and model names never decide it.
//! Negotiation probes `/v1/models` once per process with a short bound, never
//! fails the run on a probe failure, never prints the URL, and skips a
//! non-loopback host under `--offline`.

use std::collections::HashMap;
use std::io::Read;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anyhow::bail;

use super::{Config, DEFAULT_CONTEXT_BUDGET, OpenAiCompatibleConfig, Sourced};
use crate::onboarding::detect::{EnvLookup, ProcessEnv};

pub const BASE_URL_ENV: &str = "COMMANDINFER_BASE_URL";
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
pub const LOOPBACK_CHAT_TIMEOUT_SECS: u64 = 600;
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_MODELS: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKind {
    Loopback,
    Remote,
}

impl HostKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Loopback => "loopback",
            Self::Remote => "remote",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Outcome {
    #[default]
    NotDeclared,
    Negotiated,
    NotNegotiated {
        reason: String,
    },
    OfflineSkipped,
}

/// The resolved CommandInfer declaration and negotiation result for one run,
/// kept on the openai-compatible configuration for doctor and #1508.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Status {
    pub declared: bool,
    pub host_kind: Option<HostKind>,
    pub outcome: Outcome,
    pub negotiated_model: Option<String>,
    pub max_model_len: Option<usize>,
    pub headroom: Option<usize>,
    pub budget_clamped: bool,
    pub timeout_default_applied: bool,
}

/// The single CommandInfer predicate #1508 reuses. True only for a resolved
/// configuration whose declaration was CommandInfer.
pub fn is_commandinfer(config: &Config) -> bool {
    config
        .openai_compatible
        .as_ref()
        .is_some_and(|compatible| compatible.commandinfer.declared)
}

/// Whether the resolved declaration is CommandInfer. Only the explicit
/// provider value or the `COMMANDINFER_BASE_URL` origin qualifies.
fn declaration(explicit_provider: bool, base_url: &str) -> bool {
    explicit_provider || env_base_url_matches(base_url)
}

fn env_base_url_matches(base_url: &str) -> bool {
    let raw = match ProcessEnv.get(BASE_URL_ENV) {
        Some(raw) => raw,
        None => return false,
    };
    crate::onboarding::detect::validate_base_url(&raw).is_some_and(|normalized| {
        normalized.trim_end_matches('/') == base_url.trim_end_matches('/')
    })
}

/// Output-token headroom kept below `max_model_len`: a quarter of the window,
/// bounded to 1024..=8192 tokens.
pub fn headroom_for(max_model_len: usize) -> usize {
    (max_model_len / 4).clamp(1024, 8192)
}

/// The automatic safe context budget for a server-reported `max_model_len`:
/// `min(DEFAULT_CONTEXT_BUDGET, max_model_len - headroom)`, and whether the
/// default was clamped.
pub fn safe_context_budget(max_model_len: Option<usize>) -> (usize, bool, Option<usize>) {
    match max_model_len {
        Some(max_len) => {
            let headroom = headroom_for(max_len);
            let capacity = max_len.saturating_sub(headroom).max(1);
            let budget = capacity.min(DEFAULT_CONTEXT_BUDGET);
            (budget, budget < DEFAULT_CONTEXT_BUDGET, Some(headroom))
        }
        None => (DEFAULT_CONTEXT_BUDGET, false, None),
    }
}

fn host_kind(url: &reqwest::Url) -> HostKind {
    if crate::onboarding::detect::is_loopback(url) {
        HostKind::Loopback
    } else {
        HostKind::Remote
    }
}

fn cached_probe(
    base_url: &str,
    kind: HostKind,
) -> Result<Vec<crate::providers::lm_studio::ModelMetadata>, String> {
    type Cache = HashMap<String, Result<Vec<crate::providers::lm_studio::ModelMetadata>, String>>;
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    let mut cache = CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(result) = cache.get(base_url) {
        return result.clone();
    }
    let result = probe(base_url);
    if let Err(reason) = &result {
        eprintln!(
            "warning: CommandInfer negotiation failed at {} host ({reason}); keeping configured model and context budget",
            kind.as_str()
        );
    }
    cache.insert(base_url.to_string(), result.clone());
    result
}

fn probes_blocked() -> bool {
    crate::structured_budget::entry::selected()
        || crate::structured_budget::entry::refuse_a_control_the_start_takes().is_err()
}

fn probe(base_url: &str) -> Result<Vec<crate::providers::lm_studio::ModelMetadata>, String> {
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .retry(reqwest::retry::never())
        .pool_max_idle_per_host(0)
        .timeout(PROBE_TIMEOUT)
        .connect_timeout(PROBE_TIMEOUT)
        .build()
        .map_err(|_| "probe client unavailable".to_string())?;
    let request = client.get(format!("{base_url}/v1/models"));
    let response = request.send().map_err(|error| {
        if error.is_timeout() {
            "timeout".to_string()
        } else if error.is_connect() {
            "connection failed".to_string()
        } else {
            "request failed".to_string()
        }
    })?;
    if !response.status().is_success() {
        return Err(format!("HTTP status {}", response.status().as_u16()));
    }
    let mut body = Vec::new();
    let mut limited = response.take(MAX_RESPONSE_BYTES as u64 + 1);
    limited.read_to_end(&mut body).map_err(|error| {
        if error.kind() == std::io::ErrorKind::TimedOut {
            "timeout".to_string()
        } else {
            "response read failed".to_string()
        }
    })?;
    if body.len() > MAX_RESPONSE_BYTES {
        return Err("response too large".to_string());
    }
    let text = std::str::from_utf8(&body).map_err(|_| "unparsable model list".to_string())?;
    let entries = crate::providers::lm_studio::parse_models_metadata(text)
        .map_err(|_| "unparsable model list".to_string())?;
    let entries = entries.into_iter().take(MAX_MODELS).collect::<Vec<_>>();
    if entries.is_empty() {
        return Err("no models reported".to_string());
    }
    Ok(entries)
}

/// Applies CommandInfer defaults and negotiation to a resolved configuration.
/// Probe failures keep today's resolution and only warn (once per process).
#[allow(clippy::too_many_arguments, reason = "wires resolved config fields")]
pub(crate) fn apply(
    compatible: &mut Option<OpenAiCompatibleConfig>,
    explicit_provider: bool,
    offline: bool,
    context_budget: &mut Sourced<usize>,
    model: &mut Sourced<String>,
    chat_timeout_secs: &mut u64,
    chat_timeout_source: &mut String,
) -> anyhow::Result<()> {
    let Some(compatible) = compatible.as_mut() else {
        return Ok(());
    };
    if !declaration(explicit_provider, &compatible.base_url) {
        return Ok(());
    }
    let normalized = super::normalize_openai_compatible_base_url(&compatible.base_url)?;
    let url = reqwest::Url::parse(&normalized)
        .map_err(|_| anyhow::anyhow!("CommandInfer base_url is not a valid http(s) base URL"))?;
    let kind = host_kind(&url);
    let mut status = Status {
        declared: true,
        host_kind: Some(kind),
        ..Status::default()
    };
    if kind == HostKind::Loopback && chat_timeout_source.starts_with("default:") {
        *chat_timeout_secs = LOOPBACK_CHAT_TIMEOUT_SECS;
        *chat_timeout_source = "default:commandinfer_loopback".to_string();
        status.timeout_default_applied = true;
    }
    if offline && kind == HostKind::Remote {
        status.outcome = Outcome::OfflineSkipped;
        compatible.commandinfer = status;
        return Ok(());
    }
    if probes_blocked() {
        status.outcome = Outcome::NotNegotiated {
            reason: "run budget selected".to_string(),
        };
        compatible.commandinfer = status;
        return Ok(());
    }
    match cached_probe(&normalized, kind) {
        Ok(entries) => {
            let model_is_default = model.source == "default";
            let selected = if model_is_default {
                entries
                    .iter()
                    .find(|entry| crate::onboarding::detect::model_id_writable(&entry.id))
            } else {
                entries
                    .iter()
                    .find(|entry| entry.id == model.value)
                    .or_else(|| entries.first())
            };
            let Some(selected) = selected else {
                status.outcome = Outcome::NotNegotiated {
                    reason: "no usable model reported".to_string(),
                };
                compatible.commandinfer = status;
                return Ok(());
            };
            if model_is_default {
                model.value = selected.id.clone();
                model.source = "commandinfer:negotiated".to_string();
            }
            status.negotiated_model = Some(selected.id.clone());
            status.max_model_len = selected.max_model_len;
            status.outcome = Outcome::Negotiated;
            if let Some(max_len) = selected.max_model_len {
                let (capacity_budget, clamped, headroom) = safe_context_budget(Some(max_len));
                let headroom = headroom.unwrap_or(headroom_for(max_len));
                let capacity = max_len.saturating_sub(headroom).max(1);
                status.headroom = Some(headroom);
                if context_budget.source != "default" {
                    if context_budget.value > capacity {
                        bail!(
                            "context_budget {} (from {}) exceeds CommandInfer server capacity {} (max_model_len={}, output headroom={}); lower context_budget to {} or less, or raise the server's max_model_len",
                            context_budget.value,
                            context_budget.source,
                            capacity,
                            max_len,
                            headroom,
                            capacity
                        );
                    }
                } else {
                    context_budget.value = capacity_budget;
                    if clamped {
                        context_budget.source = "default:commandinfer_clamped".to_string();
                        status.budget_clamped = true;
                    }
                }
            }
        }
        Err(reason) => {
            status.outcome = Outcome::NotNegotiated { reason };
        }
    }
    compatible.commandinfer = status;
    Ok(())
}

/// What the process environment alone declares, for `--doctor` when no active
/// CommandInfer configuration exists yet.
pub(crate) enum EnvProbe {
    Unset,
    Invalid,
    Probed {
        host_kind: HostKind,
        outcome: Outcome,
        negotiated_model: Option<String>,
        max_model_len: Option<usize>,
        headroom: Option<usize>,
        safe_context_budget: usize,
    },
}

pub(crate) fn env_probe(offline: bool) -> EnvProbe {
    let Some(raw) = ProcessEnv.get(BASE_URL_ENV) else {
        return EnvProbe::Unset;
    };
    let Some(normalized) = crate::onboarding::detect::validate_base_url(&raw) else {
        return EnvProbe::Invalid;
    };
    let Ok(url) = reqwest::Url::parse(&normalized) else {
        return EnvProbe::Invalid;
    };
    let kind = host_kind(&url);
    let base = normalized.trim_end_matches('/').to_string();
    if offline && kind == HostKind::Remote {
        return EnvProbe::Probed {
            host_kind: kind,
            outcome: Outcome::OfflineSkipped,
            negotiated_model: None,
            max_model_len: None,
            headroom: None,
            safe_context_budget: DEFAULT_CONTEXT_BUDGET,
        };
    }
    if probes_blocked() {
        return EnvProbe::Probed {
            host_kind: kind,
            outcome: Outcome::NotNegotiated {
                reason: "run budget selected".to_string(),
            },
            negotiated_model: None,
            max_model_len: None,
            headroom: None,
            safe_context_budget: DEFAULT_CONTEXT_BUDGET,
        };
    }
    match cached_probe(&base, kind) {
        Ok(entries) => {
            let selected = entries
                .iter()
                .find(|entry| crate::onboarding::detect::model_id_writable(&entry.id))
                .or_else(|| entries.first());
            let max_model_len = selected
                .and_then(|entry| entry.max_model_len)
                .or_else(|| entries.iter().find_map(|entry| entry.max_model_len));
            let (budget, _, headroom) = safe_context_budget(max_model_len);
            EnvProbe::Probed {
                host_kind: kind,
                outcome: Outcome::Negotiated,
                negotiated_model: selected.map(|entry| entry.id.clone()),
                max_model_len,
                headroom,
                safe_context_budget: budget,
            }
        }
        Err(reason) => EnvProbe::Probed {
            host_kind: kind,
            outcome: Outcome::NotNegotiated { reason },
            negotiated_model: None,
            max_model_len: None,
            headroom: None,
            safe_context_budget: DEFAULT_CONTEXT_BUDGET,
        },
    }
}
