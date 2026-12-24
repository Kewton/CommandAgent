//! Bounded cold-start wait configuration and policy (Issue #1508).
//!
//! `cold_start_timeout_secs` is a preset-only key. Cold-start waiting is off by
//! default, explicitly enabled by that key, or auto-enabled for a declared
//! CommandInfer configuration (reusing [`commandinfer::is_commandinfer`]).
//! `--chat-retries 0` disables it: there is no separate cold-start budget.

use std::path::Path;
use std::time::Duration;

use super::default_preset;
use super::{
    Config, ProviderRole, commandinfer, parse_string_value, parse_u64_value, strip_toml_comment,
};

pub const PRESET_KEY: &str = "cold_start_timeout_secs";

/// The ceiling used when CommandInfer is auto-enabled without the preset key.
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;

/// The resolved cold-start wait ceiling for one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    enabled: bool,
    timeout_secs: u64,
    source: String,
}

impl Default for Resolved {
    fn default() -> Self {
        Self {
            enabled: false,
            timeout_secs: 0,
            source: "default".to_string(),
        }
    }
}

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

/// Resolve the cold-start ceiling from the selected preset, else auto-enable
/// for CommandInfer, else keep cold-start off.
pub(super) fn resolve(
    workspace_root: &Path,
    cli_preset: Option<&str>,
    no_preset: bool,
    config: &Config,
) -> anyhow::Result<Resolved> {
    if config.chat_retries == 0 {
        return Ok(Resolved::default());
    }
    let explicit =
        default_preset::resolve_effective_preset_name(workspace_root, cli_preset, no_preset)?
            .map(|name| preset_timeout(workspace_root, &name, &mut Vec::new()))
            .transpose()?
            .flatten();
    if let Some((timeout_secs, source)) = explicit {
        return Ok(Resolved {
            enabled: true,
            timeout_secs,
            source,
        });
    }
    if commandinfer::is_commandinfer(config) {
        return Ok(Resolved {
            enabled: true,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            source: "default:commandinfer".to_string(),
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
    matches!(status, 502 | 503 | 504)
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

/// Whether a resolved model source means the built-in default, not an explicit
/// preset or flag choice.
pub fn is_default_model_source(source: &str) -> bool {
    matches!(source, "default" | "default:planner")
}

/// Whether this role's client should re-read `/v1/models` before its first
/// chat request: cold-start enabled, declared CommandInfer, default model only.
pub fn renegotiate_default_model(config: &Config, role: ProviderRole) -> bool {
    if !config.field_sources.cold_start.enabled || !commandinfer::is_commandinfer(config) {
        return false;
    }
    let source = match role {
        ProviderRole::Executor => &config.field_sources.model,
        ProviderRole::Planner => &config.field_sources.planner_model,
        ProviderRole::Classifier => &config.field_sources.classifier_model,
    };
    is_default_model_source(source)
}
