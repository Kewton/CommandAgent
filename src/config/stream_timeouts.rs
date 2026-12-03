//! Resolved deadlines for streamed provider turns (Issue #1192).
//!
//! A streamed turn is bounded by an idle (inter-chunk) deadline and by a total
//! wall-clock cap. Both are optional and come from the CLI flag or the preset
//! key of the same name, with the same precedence as `chat_timeout_secs`
//! (CLI > preset). Nothing is set by default, and when nothing is set a streamed
//! turn and a non-streamed turn behave exactly as they did before this leaf
//! existed.
//!
//! The resolved values and their sources live together in [`Resolved`], which is
//! carried on `ConfigFieldSources` with a `Default` so the many `Config` literals
//! in the tests need no change (the `run_budget` and
//! `compatible_reasoning_replay::Resolved` precedent). `src/config.rs` only wires
//! the resolution; the decision lives here.

use super::{PresetConfig, Sourced, sourced};

/// The resolved idle deadline and total cap of a streamed turn, with the source
/// of each. `None` means the setting is unset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resolved {
    idle: Option<Sourced<u64>>,
    total: Option<Sourced<u64>>,
}

impl Resolved {
    /// The idle (inter-chunk) deadline in seconds, when set.
    pub fn idle_secs(&self) -> Option<u64> {
        self.idle.as_ref().map(|value| value.value)
    }

    /// The total wall-clock cap in seconds, when set explicitly. Unset means a
    /// streamed turn keeps `chat_timeout_secs` as its total.
    pub fn total_secs(&self) -> Option<u64> {
        self.total.as_ref().map(|value| value.value)
    }

    /// The source of the idle deadline, when set.
    pub fn idle_source(&self) -> Option<&str> {
        self.idle.as_ref().map(|value| value.source.as_str())
    }

    /// The source of the total cap, when set explicitly.
    pub fn total_source(&self) -> Option<&str> {
        self.total.as_ref().map(|value| value.source.as_str())
    }

    /// Whether either stream deadline is set. When false, every streamed turn
    /// keeps the pre-#1192 behavior exactly.
    pub fn is_configured(&self) -> bool {
        self.idle.is_some() || self.total.is_some()
    }

    /// The total cap a streamed turn is bounded by: the explicit total, else the
    /// `chat_timeout_secs` cap (the pre-#1192 total).
    pub fn effective_total_secs(&self, chat_timeout_secs: u64) -> u64 {
        self.total_secs().unwrap_or(chat_timeout_secs)
    }
}

/// Resolve the two stream deadlines from the CLI and the selected preset, with
/// the same precedence as `chat_timeout_secs`.
pub(super) fn resolve(cli: &crate::cli::Cli, preset: Option<&PresetConfig>) -> Resolved {
    Resolved {
        idle: flag_or_preset(
            cli.stream_idle_timeout_secs,
            preset.and_then(|preset| preset.stream_idle_timeout_secs.clone()),
        ),
        total: flag_or_preset(
            cli.stream_total_timeout_secs,
            preset.and_then(|preset| preset.stream_total_timeout_secs.clone()),
        ),
    }
}

fn flag_or_preset(flag: Option<u64>, preset: Option<Sourced<u64>>) -> Option<Sourced<u64>> {
    flag.map(|value| sourced(value, "flag")).or(preset)
}

/// Whether `key` is one of the preset keys this leaf parses: the streaming
/// switch and its two deadlines.
pub(super) fn is_preset_key(key: &str) -> bool {
    matches!(
        key,
        "stream" | "stream_idle_timeout_secs" | "stream_total_timeout_secs"
    )
}

/// Parse one `[preset.<name>]` stream key into `preset`.
pub(super) fn parse_into(
    preset: &mut PresetConfig,
    path: &std::path::Path,
    line_no: usize,
    full_key: &str,
    key: &str,
    value: &str,
    source: &str,
) -> anyhow::Result<()> {
    if key == "stream" {
        preset.stream = Some(sourced(
            super::parse_stream_value(path, line_no, full_key, value)?,
            source,
        ));
        return Ok(());
    }
    let parsed = sourced(parse_positive_u64(path, line_no, full_key, value)?, source);
    match key {
        "stream_idle_timeout_secs" => preset.stream_idle_timeout_secs = Some(parsed),
        "stream_total_timeout_secs" => preset.stream_total_timeout_secs = Some(parsed),
        _ => unreachable!("`{key}` is not a stream preset key"),
    }
    Ok(())
}

/// Parse a preset deadline as a positive integer, the same rule the CLI flag
/// enforces (`value_parser = ... .range(1..)`). Zero is rejected, and the value
/// is never echoed.
fn parse_positive_u64(
    path: &std::path::Path,
    line_no: usize,
    full_key: &str,
    value: &str,
) -> anyhow::Result<u64> {
    let parsed = super::parse_u64_value(path, line_no, full_key, value)?;
    if parsed == 0 {
        anyhow::bail!(
            "{}:{} {full_key} must be a positive integer (the value is not shown)",
            path.display(),
            line_no
        );
    }
    Ok(parsed)
}

/// Merge this leaf's preset fields from `source` into `target` (inherited
/// presets: the child wins, an unset field falls through to the parent).
pub(super) fn merge_inherited(target: &mut PresetConfig, source: &PresetConfig) {
    super::resolution::merge_preset_field(
        &mut target.stream_idle_timeout_secs,
        &source.stream_idle_timeout_secs,
    );
    super::resolution::merge_preset_field(
        &mut target.stream_total_timeout_secs,
        &source.stream_total_timeout_secs,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preset(idle: Option<u64>, total: Option<u64>) -> PresetConfig {
        PresetConfig {
            stream_idle_timeout_secs: idle.map(|value| sourced(value, "preset:think")),
            stream_total_timeout_secs: total.map(|value| sourced(value, "preset:think")),
            ..PresetConfig::default()
        }
    }

    #[test]
    fn nothing_set_is_not_configured_and_keeps_the_chat_cap() {
        let resolved = Resolved::default();
        assert!(!resolved.is_configured());
        assert_eq!(resolved.idle_secs(), None);
        assert_eq!(resolved.total_secs(), None);
        assert_eq!(resolved.effective_total_secs(180), 180);
    }

    #[test]
    fn an_unset_total_falls_back_to_the_chat_cap_while_the_idle_is_set() {
        let resolved = Resolved {
            idle: Some(sourced(5, "preset:think")),
            total: None,
        };
        assert!(resolved.is_configured());
        assert_eq!(resolved.idle_secs(), Some(5));
        assert_eq!(resolved.total_secs(), None);
        assert_eq!(resolved.effective_total_secs(180), 180);
    }

    #[test]
    fn a_flag_wins_over_a_preset_for_each_deadline() {
        let parsed = crate::provider_cli::parse_from([
            "commandagent",
            "--stream-idle-timeout-secs",
            "9",
            "--stream-total-timeout-secs",
            "60",
        ])
        .expect("parse");
        let resolved = resolve(&parsed.cli, Some(&preset(Some(3), Some(20))));
        assert_eq!(resolved.idle_secs(), Some(9));
        assert_eq!(resolved.idle_source(), Some("flag"));
        assert_eq!(resolved.total_secs(), Some(60));
        assert_eq!(resolved.total_source(), Some("flag"));
    }

    #[test]
    fn a_preset_supplies_each_deadline_when_the_flag_is_absent() {
        let parsed = crate::provider_cli::parse_from(["commandagent"]).expect("parse");
        let resolved = resolve(&parsed.cli, Some(&preset(Some(3), Some(20))));
        assert_eq!(resolved.idle_secs(), Some(3));
        assert_eq!(resolved.idle_source(), Some("preset:think"));
        assert_eq!(resolved.total_secs(), Some(20));
        assert_eq!(resolved.total_source(), Some("preset:think"));
    }
}
