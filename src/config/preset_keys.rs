//! The preset keys a `[preset.<name>]` section may declare, and the resolution of
//! the step wall-clock cap key.
//!
//! Kept in a leaf so `src/config.rs` stays under its growth budget; the list and
//! the resolved value type are re-exported from `crate::config` under the same
//! names.

use std::path::Path;
use std::time::Duration;

use crate::cli::Cli;

use super::{PresetConfig, bash_timeout, declared_verify, parse_u64_value, sourced};

/// The cap assumed when no flag, environment value, or preset declares one.
pub const DEFAULT_STEP_WALL_CLOCK_CAP_SECS: u64 = 15 * 60;

/// Issue #1236: how many times the same recoverable tool error may occur before a
/// step stops. `N` means "stop on the Nth occurrence", so 3 keeps the historical
/// behaviour of stopping on the third. Kept out of `Config` so every existing
/// struct literal keeps compiling; the loop is the value's only reader.
pub const DEFAULT_RECOVERABLE_TOOL_ERROR_REPEAT_LIMIT: usize = 3;

thread_local! {
    static RECOVERABLE_TOOL_ERROR_REPEAT_LIMIT: std::cell::Cell<usize> =
        const { std::cell::Cell::new(DEFAULT_RECOVERABLE_TOOL_ERROR_REPEAT_LIMIT) };
}

/// The effective repeat limit for this process and thread.
pub fn recoverable_tool_error_repeat_limit() -> usize {
    RECOVERABLE_TOOL_ERROR_REPEAT_LIMIT.with(std::cell::Cell::get)
}

/// Install the accepted run's limit. `None` keeps the default.
pub fn install_recoverable_tool_error_repeat_limit(limit: Option<usize>) {
    let value = limit
        .unwrap_or(DEFAULT_RECOVERABLE_TOOL_ERROR_REPEAT_LIMIT)
        .max(1);
    RECOVERABLE_TOOL_ERROR_REPEAT_LIMIT.with(|cell| cell.set(value));
}

/// The existing environment name, in milliseconds. It stays supported.
pub const STEP_WALL_CLOCK_CAP_ENV: &str = "COMMANDAGENT_STEP_WALL_CLOCK_CAP_MS";

/// The effective step wall-clock cap and where it came from: `flag`, `env`,
/// `preset:<name>`, or `default`. The caller applies this per stage when a run
/// has structured stages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepWallClockCap {
    pub cap: Duration,
    pub source: String,
}

impl Default for StepWallClockCap {
    fn default() -> Self {
        Self {
            cap: Duration::from_secs(DEFAULT_STEP_WALL_CLOCK_CAP_SECS),
            source: "default".to_string(),
        }
    }
}

impl StepWallClockCap {
    /// The value the process environment declares, or `None` when it is unset
    /// or unparsable. An unparsable value falls through to the next layer.
    pub(crate) fn from_environment() -> Option<Self> {
        let value = crate::env_compat::var(STEP_WALL_CLOCK_CAP_ENV).ok()?;
        let millis = value.trim().parse::<u64>().ok()?;
        Some(Self {
            cap: Duration::from_millis(millis),
            source: "env".to_string(),
        })
    }
}

/// CLI > environment > preset > default, the same shape `chat_timeout_secs`
/// follows with the environment inserted before the preset.
pub(super) fn resolve_step_wall_clock_cap(
    cli: &Cli,
    preset: &Option<PresetConfig>,
) -> StepWallClockCap {
    if let Some(secs) = cli.step_wall_clock_cap_secs {
        return StepWallClockCap {
            cap: Duration::from_secs(secs),
            source: "flag".to_string(),
        };
    }
    if let Some(environment) = StepWallClockCap::from_environment() {
        return environment;
    }
    if let Some(preset_cap) = preset_step_wall_clock_cap(preset) {
        return preset_cap;
    }
    StepWallClockCap::default()
}

/// The preset's declared cap, kept so a session that starts after the
/// environment variable disappeared still falls back to the preset.
pub(super) fn preset_step_wall_clock_cap(
    preset: &Option<PresetConfig>,
) -> Option<StepWallClockCap> {
    preset
        .as_ref()
        .and_then(|preset| preset.step_wall_clock_cap_secs.as_ref())
        .map(|declared| StepWallClockCap {
            cap: Duration::from_secs(declared.value),
            source: declared.source.clone(),
        })
}

/// Parses the cap key when it is the one at `key`. Returns whether it handled it.
pub(super) fn parse_step_cap(
    preset: &mut PresetConfig,
    path: &Path,
    line_no: usize,
    key: &str,
    value: &str,
    source: &str,
) -> anyhow::Result<bool> {
    if key.ends_with(".verify_commands") {
        preset.declared_verify = Some(declared_verify::parse_preset_commands(
            path, line_no, key, value,
        )?);
        return Ok(true);
    }
    // Checked here; `bash_timeout` reads the value again to follow `extends`.
    if key.ends_with(".bash_timeout_secs") {
        bash_timeout::parse_preset_value(path, line_no, key, value)?;
        return Ok(true);
    }
    if !key.ends_with(".step_wall_clock_cap_secs") {
        return Ok(false);
    }
    preset.step_wall_clock_cap_secs =
        Some(sourced(parse_u64_value(path, line_no, key, value)?, source));
    Ok(true)
}

pub const SUPPORTED_PRESET_KEYS: &[&str] = &[
    "extends",
    "pack",
    "model",
    "provider",
    "base_url",
    "ollama_host",
    "api_key_env",
    "api",
    "tool_protocol",
    "planner_model",
    "planner_provider",
    "planner_think",
    "classifier_model",
    "classifier_provider",
    "context_budget",
    "chat_timeout_secs",
    "bash_timeout_secs",
    "cold_start_timeout_secs",
    "step_wall_clock_cap_secs",
    "num_predict",
    "profile",
    "narration",
    "footer",
    "stream",
    "stream_idle_timeout_secs",
    "stream_total_timeout_secs",
    "prompt_layout",
    "plan_preset",
    "openrouter_provider",
    "classifier_disable_thinking",
    "compatible_reasoning_replay",
    "verify_commands",
];

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{DEFAULT_STEP_WALL_CLOCK_CAP_SECS, resolve_step_wall_clock_cap};
    use crate::config::{PresetConfig, sourced};
    use clap::Parser;

    fn cli(extra: &[&str]) -> crate::cli::Cli {
        let mut arguments = vec!["commandagent"];
        arguments.extend_from_slice(extra);
        crate::cli::Cli::parse_from(arguments)
    }

    fn declared(secs: u64, source: &str) -> Option<PresetConfig> {
        Some(PresetConfig {
            step_wall_clock_cap_secs: Some(sourced(secs, source)),
            ..PresetConfig::default()
        })
    }

    #[test]
    fn the_default_is_fifteen_minutes_from_default() {
        let resolved = resolve_step_wall_clock_cap(&cli(&[]), &None);
        assert_eq!(
            resolved.cap,
            Duration::from_secs(DEFAULT_STEP_WALL_CLOCK_CAP_SECS)
        );
        assert_eq!(resolved.source, "default");
    }

    #[test]
    fn a_preset_declares_the_cap_and_keeps_its_source() {
        let resolved = resolve_step_wall_clock_cap(&cli(&[]), &declared(300, "preset:slow"));
        assert_eq!(resolved.cap, Duration::from_secs(300));
        assert_eq!(resolved.source, "preset:slow");
    }

    #[test]
    fn a_flag_wins_over_the_preset() {
        let resolved = resolve_step_wall_clock_cap(
            &cli(&["--step-wall-clock-cap-secs", "120"]),
            &declared(300, "preset:slow"),
        );
        assert_eq!(resolved.cap, Duration::from_secs(120));
        assert_eq!(resolved.source, "flag");
    }

    #[test]
    fn the_preset_key_is_parsed_into_its_source() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        std::fs::write(&path, "[preset.slow]\nstep_wall_clock_cap_secs = 300\n").unwrap();
        let file = crate::config::parse_config_file_if_present(&path, Some("slow"))
            .unwrap()
            .expect("the preset file parses");
        let declared = file
            .presets
            .get("slow")
            .unwrap()
            .step_wall_clock_cap_secs
            .as_ref()
            .unwrap();
        assert_eq!(declared.value, 300);
        assert!(declared.source.starts_with("preset:"));
    }
}
