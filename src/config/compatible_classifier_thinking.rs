//! Opt-in thinking disable for the generic `openai-compatible` Classifier
//! (Issue #1143).
//!
//! `classifier_disable_thinking = true | false` is a preset declaration. When
//! true, a role that runs on the generic `openai-compatible` transport and
//! sends as `ProviderRole::Classifier` adds the top-level
//! `"chat_template_kwargs": {"enable_thinking": false}` to its Chat Completions
//! body and sends no `reasoning_effort`, so a thinking model's reply is not cut
//! off by the 64-token classifier cap. It is off by default: an omitted or false
//! value adds nothing, and the request body and `provider_request` event stay
//! byte-identical to before.
//!
//! The value is a declaration, never inferred from a model or host name, and it
//! never applies to `Executor`/`Planner`, LM Studio, OpenAI, Ollama, Gemini, or
//! the Responses API. Validation errors name the file, line, and key only, never
//! the value.

use std::path::Path;

use anyhow::{Context, bail};

use super::openrouter_routing::ResolvedOpenRouterRouting;
use super::{
    OpenAiCompatibleConfig, PresetConfig, ProviderRole, normalize_openai_compatible_base_url,
    sourced, validate_api_key_env_name,
};

pub const CLASSIFIER_DISABLE_THINKING_KEY: &str = "classifier_disable_thinking";

/// Which role a resolved generic OpenAI-compatible configuration covers.
impl OpenAiCompatibleConfig {
    pub fn applies_to(&self, role: ProviderRole) -> bool {
        match role {
            ProviderRole::Executor => self.executor,
            ProviderRole::Planner => self.planner,
            ProviderRole::Classifier => self.classifier,
        }
    }
}

/// The additive `provider_request` field recorded only when the setting is on.
pub(crate) const CLASSIFIER_THINKING_DISABLED_EVENT_KEY: &str = "classifier_thinking_disabled";

/// Parses `classifier_disable_thinking` into `preset`, recording its source.
pub(super) fn parse_into(
    preset: &mut PresetConfig,
    path: &Path,
    line_no: usize,
    key: &str,
    value: &str,
    source: &str,
) -> anyhow::Result<()> {
    preset.classifier_disable_thinking =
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

/// The resolved value: false unless the selected preset declares true. A true
/// declaration without any generic OpenAI-compatible role is a configuration
/// error, as it is never sent to `lm-studio`, `ollama`, `openai`, or `gemini`.
pub(super) fn resolve(
    preset: Option<&PresetConfig>,
    any_openai_compatible: bool,
) -> anyhow::Result<bool> {
    let Some(declared) = preset.and_then(|preset| preset.classifier_disable_thinking.as_ref())
    else {
        return Ok(false);
    };
    if declared.value && !any_openai_compatible {
        bail!(
            "{CLASSIFIER_DISABLE_THINKING_KEY} (from {}) requires at least one openai-compatible role; it is not sent to lm-studio, ollama, openai, or gemini",
            declared.source
        );
    }
    Ok(declared.value)
}

/// Builds the resolved generic OpenAI-compatible configuration: the required
/// base URL, the optional key variable, the roles it covers, the declared
/// `openrouter_provider`, and this issue's `classifier_disable_thinking`. Nothing
/// is built when no role runs on the generic transport.
pub(super) fn resolve_config(
    preset: Option<&PresetConfig>,
    roles: (bool, bool, bool),
    configured_base_url: Option<String>,
    configured_api_key_env: Option<String>,
    routing: Option<ResolvedOpenRouterRouting>,
) -> anyhow::Result<Option<OpenAiCompatibleConfig>> {
    let any_openai_compatible = roles.0 || roles.1 || roles.2;
    let classifier_disable_thinking = resolve(preset, any_openai_compatible)?;
    if !any_openai_compatible {
        return Ok(None);
    }
    let base_url = configured_base_url
        .context("openai-compatible requires --base-url or preset key base_url")?;
    let api_key_env = configured_api_key_env
        .map(|value| validate_api_key_env_name(&value))
        .transpose()?;
    Ok(Some(OpenAiCompatibleConfig {
        base_url: normalize_openai_compatible_base_url(&base_url)?,
        api_key_env,
        executor: roles.0,
        planner: roles.1,
        classifier: roles.2,
        openrouter_provider: routing,
        classifier_disable_thinking,
        commandinfer: Default::default(),
    }))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{parse_value, resolve};
    use crate::config::{PresetConfig, sourced};

    const KEY: &str = "preset.glm.classifier_disable_thinking";

    fn parse(value: &str) -> anyhow::Result<bool> {
        parse_value(Path::new("config.toml"), 7, KEY, value)
    }

    fn rejected(value: &str, reason: &str, secret: &str) {
        let error = format!("{:#}", parse(value).expect_err(value));
        assert!(
            error.starts_with("config.toml:7 preset.glm.classifier_disable_thinking"),
            "{error}"
        );
        assert!(error.contains(reason), "{error}");
        assert!(!secret.is_empty() && !error.contains(secret), "{error}");
    }

    #[test]
    fn bare_booleans_are_accepted() {
        assert!(parse("true").unwrap());
        assert!(!parse("false").unwrap());
        assert!(parse(" true ").unwrap());
    }

    #[test]
    fn other_shapes_are_refused_without_the_value() {
        rejected(
            r#""SECRET-1143-q""#,
            "expects true or false",
            "SECRET-1143-q",
        );
        rejected("SECRET-1143-n", "expects true or false", "SECRET-1143-n");
        rejected("2", "expects true or false", "2");
        rejected(
            r#"["SECRET-1143-a"]"#,
            "expects true or false",
            "SECRET-1143-a",
        );
        rejected(
            r#"{ v = "SECRET-1143-m" }"#,
            "expects true or false",
            "SECRET-1143-m",
        );
    }

    #[test]
    fn true_without_an_openai_compatible_role_is_refused() {
        let preset = PresetConfig {
            classifier_disable_thinking: Some(sourced(true, "preset:glm")),
            ..PresetConfig::default()
        };
        let error = format!("{:#}", resolve(Some(&preset), false).unwrap_err());
        assert!(
            error.contains("requires at least one openai-compatible role"),
            "{error}"
        );
        assert!(error.contains("preset:glm"), "{error}");
        assert!(resolve(Some(&preset), true).unwrap());
    }

    #[test]
    fn false_and_absent_resolve_to_off_even_without_a_role() {
        let off = PresetConfig {
            classifier_disable_thinking: Some(sourced(false, "preset:glm")),
            ..PresetConfig::default()
        };
        assert!(!resolve(Some(&off), false).unwrap());
        assert!(!resolve(Some(&PresetConfig::default()), false).unwrap());
        assert!(!resolve(None, false).unwrap());
        assert!(!resolve(None, true).unwrap());
    }

    #[test]
    fn inheritance_replaces_the_whole_declaration_and_keeps_its_source() {
        let mut child = PresetConfig {
            classifier_disable_thinking: Some(sourced(false, "preset:child")),
            ..PresetConfig::default()
        };
        let parent = PresetConfig {
            classifier_disable_thinking: Some(sourced(true, "preset:parent")),
            ..PresetConfig::default()
        };
        crate::config::resolution::merge_inherited_preset(&mut child, &parent);
        let merged = child.classifier_disable_thinking.unwrap();
        assert!(!merged.value);
        assert_eq!(merged.source, "preset:child");

        let mut inherits = PresetConfig::default();
        crate::config::resolution::merge_inherited_preset(&mut inherits, &parent);
        let inherited = inherits.classifier_disable_thinking.unwrap();
        assert!(inherited.value);
        assert_eq!(inherited.source, "preset:parent");
    }

    #[test]
    fn the_key_is_declared_reserved_and_needs_a_compatible_role() {
        use clap::Parser;

        use crate::cli::Cli;
        use crate::config::Config;

        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_string_lossy().to_string();
        let path = dir.path().join(".commandagent/config.toml");
        std::fs::create_dir_all(dir.path().join(".commandagent")).unwrap();
        let resolve = || {
            Config::from_cli(Cli::parse_from([
                "commandagent",
                "--cwd",
                &cwd,
                "--preset",
                "thinking",
            ]))
        };

        std::fs::write(
            &path,
            "[preset.thinking]\nprovider = \"openai-compatible\"\nbase_url = \"http://127.0.0.1:9\"\nclassifier_disable_thinking = true\n",
        )
        .unwrap();
        let config = resolve().unwrap();
        assert!(
            config
                .openai_compatible
                .unwrap()
                .classifier_disable_thinking
        );

        std::fs::write(
            &path,
            "[preset.thinking]\nprovider = \"ollama\"\nclassifier_disable_thinking = true\n",
        )
        .unwrap();
        let error = resolve().unwrap_err().to_string();
        assert!(
            error.contains("requires at least one openai-compatible role"),
            "{error}"
        );

        let secret = "SECRET-1143-echo";
        std::fs::write(
            &path,
            format!(
                "[preset.thinking]\nprovider = \"openai-compatible\"\nbase_url = \"http://127.0.0.1:9\"\nclassifier_disable_thinking = \"{secret}\"\n"
            ),
        )
        .unwrap();
        let error = resolve().unwrap_err().to_string();
        assert!(error.contains("expects true or false"), "{error}");
        assert!(!error.contains(secret), "{error}");
    }
}
