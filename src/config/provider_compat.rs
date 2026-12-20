//! Provider combination checks for the built-in Anthropic provider (Issue #1367).
//!
//! Anthropic uses the Messages API, so it cannot be combined with the OpenAI
//! Responses API, and it has no built-in default model: a role that resolves to
//! Anthropic must name a model explicitly. Both checks run after resolution, so
//! `Config::from_cli` and `save_check::validate_next_start` share one entry.

use anyhow::bail;

use crate::providers::guidance::default_model;

use super::resolution::ProviderResolution;
use super::{OpenAiApi, Provider};

/// Refuses `--api responses` when any role uses Anthropic. The REPL calls this
/// too, after a `/provider` switch.
pub(crate) fn reject_anthropic_responses_api(
    providers: [Provider; 3],
    openai_api: OpenAiApi,
) -> anyhow::Result<()> {
    if openai_api == OpenAiApi::Responses && providers.contains(&Provider::Anthropic) {
        bail!(
            "the Responses API cannot be used with the Anthropic provider; it uses the Messages API at /v1/messages. Use `--api chat-completions` (the default) or remove the Anthropic role"
        );
    }
    Ok(())
}

/// The single entry `resolution.rs` calls after building its result.
pub(super) fn validate_resolution(resolved: &ProviderResolution) -> anyhow::Result<()> {
    reject_anthropic_responses_api(
        [
            resolved.provider.value.provider(),
            resolved.planner_provider.value.provider(),
            resolved.classifier_provider.value.provider(),
        ],
        resolved.openai_api.value,
    )?;
    reject_anthropic_builtin_default_model(resolved)
}

/// Refuses a role that uses Anthropic with the built-in default model, which is
/// an Ollama tag. The inherit chain is the one `default_model` already defines,
/// so the rule is not written twice.
fn reject_anthropic_builtin_default_model(resolved: &ProviderResolution) -> anyhow::Result<()> {
    let executor_provider = resolved.provider.value.provider();
    let planner_provider = resolved.planner_provider.value.provider();
    let classifier_provider = resolved.classifier_provider.value.provider();
    let executor_default =
        default_model::uses_builtin_default(&resolved.model.source, &resolved.model.value);
    let planner_default = default_model::planner_uses_builtin_default(
        &resolved.planner_model.source,
        &resolved.planner_model.value,
        planner_provider,
        &resolved.model.source,
        &resolved.model.value,
        executor_provider,
    );
    let classifier_default = default_model::classifier_uses_builtin_default(
        &resolved.classifier_model.source,
        &resolved.classifier_model.value,
        classifier_provider,
        &resolved.planner_model.source,
        &resolved.planner_model.value,
        planner_provider,
        &resolved.model.source,
        &resolved.model.value,
        executor_provider,
    );
    if (executor_provider == Provider::Anthropic && executor_default)
        || (planner_provider == Provider::Anthropic && planner_default)
        || (classifier_provider == Provider::Anthropic && classifier_default)
    {
        bail!(
            "Anthropic has no built-in default model. Set `--model <claude-model>` (or the preset `model`, `planner_model`, or `classifier_model`) for every Anthropic role"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::config::Config;

    fn config(root: &Path, args: &[&str]) -> anyhow::Result<Config> {
        let cwd = root.to_string_lossy().into_owned();
        let mut argv = vec!["commandagent".to_string(), "--cwd".to_string(), cwd];
        argv.extend(args.iter().map(|arg| arg.to_string()));
        let parsed = crate::provider_cli::parse_from(argv).expect("cli");
        Config::from_cli(parsed.cli)
    }

    #[test]
    fn an_explicit_anthropic_model_passes() {
        let root = tempfile::tempdir().unwrap();
        let config = config(
            root.path(),
            &["--provider", "anthropic", "--model", "claude-x"],
        )
        .unwrap();
        assert_eq!(config.provider, Provider::Anthropic);
    }

    #[test]
    fn anthropic_without_a_model_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let error = config(root.path(), &["--provider", "anthropic"])
            .unwrap_err()
            .to_string();
        assert!(error.contains("no built-in default model"), "{error}");
        assert!(error.contains("--model"), "{error}");
    }

    #[test]
    fn a_preset_that_only_names_anthropic_is_refused() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join(".commandagent")).unwrap();
        std::fs::write(
            root.path().join(".commandagent/config.toml"),
            "[preset.claude]\nprovider = \"anthropic\"\n",
        )
        .unwrap();
        let error = config(root.path(), &["--preset", "claude"])
            .unwrap_err()
            .to_string();
        assert!(error.contains("no built-in default model"), "{error}");
    }

    #[test]
    fn an_anthropic_planner_with_a_model_passes_against_an_ollama_executor() {
        let root = tempfile::tempdir().unwrap();
        let config = config(
            root.path(),
            &[
                "--provider",
                "ollama",
                "--model",
                "qwen3",
                "--planner-provider",
                "anthropic",
                "--planner-model",
                "claude-x",
            ],
        )
        .unwrap();
        assert_eq!(config.provider, Provider::Ollama);
        assert_eq!(config.planner_provider, Provider::Anthropic);
    }

    #[test]
    fn responses_api_is_refused_for_each_anthropic_role() {
        for providers in [
            [Provider::Anthropic, Provider::Ollama, Provider::Ollama],
            [Provider::Ollama, Provider::Anthropic, Provider::Ollama],
            [Provider::Ollama, Provider::Ollama, Provider::Anthropic],
        ] {
            let error = reject_anthropic_responses_api(providers, OpenAiApi::Responses)
                .unwrap_err()
                .to_string();
            assert!(error.contains("Responses API"), "{error}");
            assert!(error.contains("/v1/messages"), "{error}");
        }
        assert!(
            reject_anthropic_responses_api(
                [Provider::Anthropic, Provider::Ollama, Provider::Ollama],
                OpenAiApi::ChatCompletions,
            )
            .is_ok()
        );
        assert!(
            reject_anthropic_responses_api(
                [Provider::Openai, Provider::Ollama, Provider::Ollama],
                OpenAiApi::Responses,
            )
            .is_ok()
        );
    }

    #[test]
    fn a_responses_anthropic_run_is_refused_after_resolution() {
        let root = tempfile::tempdir().unwrap();
        let error = config(
            root.path(),
            &[
                "--provider",
                "anthropic",
                "--model",
                "claude-x",
                "--api",
                "responses",
            ],
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("Responses API"), "{error}");
    }

    #[test]
    fn a_non_anthropic_default_run_is_unchanged() {
        let root = tempfile::tempdir().unwrap();
        let config = config(root.path(), &["--provider", "ollama", "--model", "qwen3"]).unwrap();
        assert_eq!(config.provider, Provider::Ollama);
        assert_eq!(config.model, "qwen3");
    }
}
