//! Opt-in reasoning replay for the generic `openai-compatible` transport
//! (Issue #1171).
//!
//! `compatible_reasoning_replay = true | false` is a preset declaration for the
//! same switch Issue #1103 already exposed through
//! `COMMANDAGENT_COMPATIBLE_REASONING_REPLAY`. A selected preset may now declare
//! it, so a thinking model's spec is complete in one place.
//!
//! Precedence: a non-empty process environment value wins, including a false
//! value, because it is an explicit per-process choice; unset or empty falls to
//! the preset declaration; and when neither exists the setting is off. The
//! declaration is a bare TOML boolean, inherits through `extends` with its
//! source, and a `true` without any generic `openai-compatible` role is a
//! configuration error. Invalid shapes never echo the value.

use std::path::Path;

use anyhow::bail;

use super::{PresetConfig, sourced};

/// The preset key this module parses.
pub const COMPATIBLE_REASONING_REPLAY_KEY: &str = "compatible_reasoning_replay";

/// The source label when the process environment decides the value.
pub const ENV_SOURCE: &str = "env";

/// The source label when nothing declares the value.
pub const DEFAULT_SOURCE: &str = "default";

/// The effective value and where it came from: `env`, `preset:<name>`, or
/// `default`. Never carries reasoning text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub enabled: bool,
    pub source: String,
}

impl Default for Resolved {
    fn default() -> Self {
        Self {
            enabled: false,
            source: DEFAULT_SOURCE.to_string(),
        }
    }
}

/// Parses `compatible_reasoning_replay` into `preset`, recording its source.
pub(super) fn parse_into(
    preset: &mut PresetConfig,
    path: &Path,
    line_no: usize,
    key: &str,
    value: &str,
    source: &str,
) -> anyhow::Result<()> {
    preset.compatible_reasoning_replay =
        Some(sourced(parse_value(path, line_no, key, value)?, source));
    Ok(())
}

/// Decodes a bare TOML boolean. A quoted value, an integer, or any other shape is
/// refused with the fixed text only; the rejected value is never echoed.
fn parse_value(path: &Path, line_no: usize, key: &str, value: &str) -> anyhow::Result<bool> {
    format!("value = {value}")
        .parse::<toml::Table>()
        .ok()
        .and_then(|mut document| document.remove("value"))
        .and_then(|value| match value {
            toml::Value::Boolean(flag) => Some(flag),
            _ => None,
        })
        .ok_or_else(|| {
            anyhow::anyhow!(
                "{}:{} {key} expects true or false (the value is not shown)",
                path.display(),
                line_no
            )
        })
}

/// Carries the declaration from a parent preset when the child omits it, keeping
/// the parent's source.
pub(super) fn merge_inherited(target: &mut PresetConfig, source: &PresetConfig) {
    if target.compatible_reasoning_replay.is_none() {
        target.compatible_reasoning_replay = source.compatible_reasoning_replay.clone();
    }
}

/// The value the process environment declares, or `None` when it is unset or
/// empty. A non-empty value, even one that parses as off, is an explicit choice.
fn env_override() -> Option<bool> {
    crate::providers::reasoning_replay::env_override()
}

/// Resolves the effective setting. `resolve_with` takes the environment decision
/// so the precedence is testable without touching the process environment.
pub(super) fn resolve(
    preset: &Option<PresetConfig>,
    any_openai_compatible: bool,
) -> anyhow::Result<Resolved> {
    resolve_with(preset, any_openai_compatible, env_override())
}

fn resolve_with(
    preset: &Option<PresetConfig>,
    any_openai_compatible: bool,
    environment: Option<bool>,
) -> anyhow::Result<Resolved> {
    let declared = preset
        .as_ref()
        .and_then(|preset| preset.compatible_reasoning_replay.as_ref());
    if let Some(declared) = declared
        && declared.value
        && !any_openai_compatible
    {
        bail!(
            "{COMPATIBLE_REASONING_REPLAY_KEY} (from {}) requires at least one openai-compatible role; it is not sent to lm-studio, ollama, openai, gemini, or anthropic",
            declared.source
        );
    }
    // The requested value and its source are recorded even when no
    // openai-compatible role exists, so diagnostics can say the request is
    // explicitly set but cannot take effect. It never turns replay on for a
    // configuration that cannot replay: the client only reads `enabled` for a
    // compatible role, and `effective` reports it as not applied.
    Ok(match (environment, declared) {
        (Some(enabled), _) => Resolved {
            enabled,
            source: ENV_SOURCE.to_string(),
        },
        (None, Some(declared)) => Resolved {
            enabled: declared.value,
            source: declared.source.clone(),
        },
        (None, None) => Resolved::default(),
    })
}

/// Why an explicit "on" cannot take effect.
pub const NO_COMPATIBLE_ROLE_REASON: &str = "no openai-compatible role";
/// Why an explicit "on" cannot take effect on the Responses API.
pub const RESPONSES_API_REASON: &str = "responses api";

/// The setting as it actually applies, for `--doctor` and `/status`. An explicit
/// "on" that the configuration cannot honour is `enabled: false` with a reason;
/// a request that is not explicitly set stays as recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effective {
    pub enabled: bool,
    pub source: String,
    pub reason: Option<&'static str>,
}

/// [`Effective`] for `config`.
pub fn effective(config: &super::Config) -> Effective {
    effective_for(
        &config.field_sources.compatible_reasoning_replay,
        config.openai_compatible.is_some(),
        config.openai_api,
    )
}

/// [`effective`] without a whole [`Config`](super::Config), so the rule is
/// testable on its own.
pub fn effective_for(
    resolved: &Resolved,
    has_compatible_role: bool,
    api: super::OpenAiApi,
) -> Effective {
    let reason = if !resolved.enabled {
        None
    } else if !has_compatible_role {
        Some(NO_COMPATIBLE_ROLE_REASON)
    } else if api == super::OpenAiApi::Responses {
        Some(RESPONSES_API_REASON)
    } else {
        None
    };
    Effective {
        enabled: resolved.enabled && reason.is_none(),
        source: resolved.source.clone(),
        reason,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{Resolved, effective_for, merge_inherited, parse_value, resolve_with};
    use crate::config::{OpenAiApi, PresetConfig, sourced};

    const KEY: &str = "preset.thinking.compatible_reasoning_replay";

    fn parse(value: &str) -> anyhow::Result<bool> {
        parse_value(Path::new("config.toml"), 7, KEY, value)
    }

    fn declared(value: bool, source: &str) -> Option<PresetConfig> {
        Some(PresetConfig {
            compatible_reasoning_replay: Some(sourced(value, source)),
            ..PresetConfig::default()
        })
    }

    #[test]
    fn bare_booleans_are_accepted_and_other_shapes_never_echo() {
        assert!(parse("true").unwrap());
        assert!(!parse("false").unwrap());
        for (raw, secret) in [
            (r#""SECRET-1171-q""#, "SECRET-1171-q"),
            ("SECRET-1171-n", "SECRET-1171-n"),
            ("2", "2"),
        ] {
            let error = format!("{:#}", parse(raw).expect_err(raw));
            assert!(error.contains("expects true or false"), "{error}");
            assert!(!error.contains(secret), "{error}");
        }
    }

    #[test]
    fn environment_wins_only_when_non_empty_and_a_role_exists() {
        let on = declared(true, "preset:thinking");
        assert_eq!(resolve_with(&on, true, Some(false)).unwrap().source, "env");
        assert!(!resolve_with(&on, true, Some(false)).unwrap().enabled);

        let off = declared(false, "preset:thinking");
        assert!(resolve_with(&off, true, Some(true)).unwrap().enabled);

        let resolved = resolve_with(&on, true, None).unwrap();
        assert!(resolved.enabled);
        assert_eq!(resolved.source, "preset:thinking");

        let default = resolve_with(&None, true, None).unwrap();
        assert!(!default.enabled);
        assert_eq!(default.source, "default");
    }

    #[test]
    fn an_explicit_request_without_a_role_is_recorded_but_not_applied() {
        let requested = resolve_with(&None, false, Some(true)).unwrap();
        assert!(requested.enabled);
        assert_eq!(requested.source, "env");
        let effective = effective_for(&requested, false, OpenAiApi::ChatCompletions);
        assert!(!effective.enabled);
        assert_eq!(effective.source, "env");
        assert_eq!(effective.reason, Some(super::NO_COMPATIBLE_ROLE_REASON));

        let error = format!(
            "{:#}",
            resolve_with(&declared(true, "preset:ollama"), false, None).unwrap_err()
        );
        assert!(
            error.contains("requires at least one openai-compatible role"),
            "{error}"
        );
    }

    #[test]
    fn responses_api_is_reported_as_not_applied() {
        let on = Resolved {
            enabled: true,
            source: "preset:thinking".to_string(),
        };
        let effective = effective_for(&on, true, OpenAiApi::Responses);
        assert!(!effective.enabled);
        assert_eq!(effective.source, "preset:thinking");
        assert_eq!(effective.reason, Some(super::RESPONSES_API_REASON));

        let applied = effective_for(&on, true, OpenAiApi::ChatCompletions);
        assert!(applied.enabled);
        assert_eq!(applied.reason, None);

        let off = Resolved::default();
        let defaulted = effective_for(&off, true, OpenAiApi::ChatCompletions);
        assert!(!defaulted.enabled);
        assert_eq!(defaulted.source, "default");
        assert_eq!(defaulted.reason, None);
    }

    #[test]
    fn inheritance_replaces_the_whole_declaration_and_keeps_its_source() {
        let mut child = PresetConfig {
            compatible_reasoning_replay: Some(sourced(false, "preset:child")),
            ..PresetConfig::default()
        };
        let parent = PresetConfig {
            compatible_reasoning_replay: Some(sourced(true, "preset:parent")),
            ..PresetConfig::default()
        };
        merge_inherited(&mut child, &parent);
        let merged = child.compatible_reasoning_replay.unwrap();
        assert!(!merged.value);
        assert_eq!(merged.source, "preset:child");

        let mut inherits = PresetConfig::default();
        merge_inherited(&mut inherits, &parent);
        let inherited = inherits.compatible_reasoning_replay.unwrap();
        assert!(inherited.value);
        assert_eq!(inherited.source, "preset:parent");
    }
}
