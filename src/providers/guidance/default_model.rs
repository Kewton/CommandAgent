//! Actionable guidance for the built-in default model when it is missing.
//!
//! `DEFAULT_MODEL` is a specific local quantization tag. A third-party user who
//! omits both `--model` and a preset `model` therefore starts with a model the
//! Ollama host may not have. The generic `ollama pull <model>` hint is not
//! useful then: it asks for the tag the user never chose. This leaf renders the
//! first-run guidance instead. It never picks a model or pulls one.

use crate::config::{DEFAULT_MODEL, Provider};

/// Whether `model` is the built-in default model ID.
pub(crate) fn is_builtin_default(model: &str) -> bool {
    model == DEFAULT_MODEL
}

/// Whether the built-in default model was used because no `--model` or preset
/// `model` supplied it. The source strings are the ones `config::resolution`
/// records, for example `default` and `default:planner`.
pub(crate) fn uses_builtin_default(source: &str, model: &str) -> bool {
    matches!(source, "default" | "default:planner") && is_builtin_default(model)
}

/// Whether the planner used the built-in default. A planner that matched the
/// executor provider inherits the executor model with the source `default`
/// even when that model was supplied by a flag or a preset, so the executor's
/// source decides for an inherited planner.
pub(crate) fn planner_uses_builtin_default(
    planner_source: &str,
    planner_model: &str,
    planner_provider: Provider,
    executor_source: &str,
    executor_model: &str,
    executor_provider: Provider,
) -> bool {
    if planner_source == "default" {
        // `config::resolution` records `default` for a planner model only when
        // it inherited the executor model, so the executor's source decides.
        return planner_provider == executor_provider
            && planner_model == executor_model
            && uses_builtin_default(executor_source, executor_model);
    }
    uses_builtin_default(planner_source, planner_model)
}

/// Whether the classifier used the built-in default. A classifier running with
/// overrides is the classifier role even when its call scope is a planner step,
/// so the classifier's own source decides. `config::resolution` records
/// `default:planner` for a classifier that inherited the planner model, so an
/// inherited classifier traces the planner, and a planner that inherited the
/// executor traces the executor. An explicit classifier model keeps its own
/// guidance even when its ID equals the built-in default.
#[allow(
    clippy::too_many_arguments,
    reason = "one role per argument keeps the inherit chain readable"
)]
pub(crate) fn classifier_uses_builtin_default(
    classifier_source: &str,
    classifier_model: &str,
    classifier_provider: Provider,
    planner_source: &str,
    planner_model: &str,
    planner_provider: Provider,
    executor_source: &str,
    executor_model: &str,
    executor_provider: Provider,
) -> bool {
    if classifier_source == "default:planner" {
        return classifier_provider == planner_provider
            && classifier_model == planner_model
            && planner_uses_builtin_default(
                planner_source,
                planner_model,
                planner_provider,
                executor_source,
                executor_model,
                executor_provider,
            );
    }
    uses_builtin_default(classifier_source, classifier_model)
}

/// Fixed, actionable guidance shown when the built-in default model is absent
/// from the Ollama host. It names the model, says the built-in default was
/// used, and gives the three ways forward without pulling anything.
pub(crate) fn missing_default_model_guidance(model: &str) -> String {
    format!(
        "The built-in default model `{model}` was used because neither `--model` nor a preset `model` was set, but it is not installed on this Ollama server. Run `ollama list` to see local models, then pass one with `commandagent --provider ollama --model \"<id>\"` or set `model` in a `.commandagent/config.toml` preset."
    )
}

/// Replaces the generic Ollama model-not-found hint with the built-in-default
/// guidance, and returns any other error unchanged. The caller decides from the
/// configuration source whether the default was used, so an explicit model
/// keeps the `ollama pull` hint even when its ID is the built-in default.
pub(crate) fn rewrite_ollama_model_not_found(error: anyhow::Error, model: &str) -> anyhow::Error {
    let message = error.to_string();
    let is_ollama_not_found = message.starts_with("Ollama request failed: HTTP 404")
        && message.contains(&format!("Model `{model}` was not found"));
    if !is_ollama_not_found {
        return error;
    }
    let head = message
        .lines()
        .next()
        .unwrap_or("Ollama request failed: HTTP 404");
    anyhow::anyhow!(
        "{head}\nHint: {} Then run `commandagent --doctor`.",
        missing_default_model_guidance(model)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_default_is_recognized_and_other_models_are_not() {
        assert!(is_builtin_default(DEFAULT_MODEL));
        assert!(!is_builtin_default("qwen3:latest"));
        assert!(!is_builtin_default(""));
    }

    #[test]
    fn built_in_default_requires_a_default_source() {
        assert!(uses_builtin_default("default", DEFAULT_MODEL));
        assert!(uses_builtin_default("default:planner", DEFAULT_MODEL));
        assert!(!uses_builtin_default("flag", DEFAULT_MODEL));
        assert!(!uses_builtin_default("preset:local", DEFAULT_MODEL));
        assert!(!uses_builtin_default("default", "qwen3:latest"));
    }

    #[test]
    fn guidance_names_the_model_and_every_way_forward() {
        let guidance = missing_default_model_guidance(DEFAULT_MODEL);

        assert!(guidance.contains(DEFAULT_MODEL), "{guidance}");
        assert!(guidance.contains("built-in default"), "{guidance}");
        assert!(guidance.contains("ollama list"), "{guidance}");
        assert!(
            guidance.contains("commandagent --provider ollama --model"),
            "{guidance}"
        );
        assert!(guidance.contains(".commandagent/config.toml"), "{guidance}");
        assert!(guidance.contains("preset"), "{guidance}");
        assert!(!guidance.contains("ollama pull"), "{guidance}");
    }

    #[test]
    fn inherited_planner_uses_the_executor_source() {
        assert!(planner_uses_builtin_default(
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
        ));
        assert!(!planner_uses_builtin_default(
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
            "flag",
            DEFAULT_MODEL,
            Provider::Ollama,
        ));
        assert!(!planner_uses_builtin_default(
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
            "preset:same",
            DEFAULT_MODEL,
            Provider::Ollama,
        ));
    }

    #[test]
    fn explicit_planner_source_wins_over_inheritance() {
        assert!(!planner_uses_builtin_default(
            "flag",
            DEFAULT_MODEL,
            Provider::Ollama,
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
        ));
        assert!(!planner_uses_builtin_default(
            "preset:same",
            DEFAULT_MODEL,
            Provider::Ollama,
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
        ));
    }

    #[test]
    fn classifier_own_source_decides_even_for_a_planner_step() {
        assert!(classifier_uses_builtin_default(
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
            "flag",
            "planner",
            Provider::Ollama,
            "flag",
            "executor",
            Provider::Ollama,
        ));
        assert!(!classifier_uses_builtin_default(
            "preset:same",
            DEFAULT_MODEL,
            Provider::Ollama,
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
        ));
        assert!(!classifier_uses_builtin_default(
            "flag",
            DEFAULT_MODEL,
            Provider::Ollama,
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
        ));
    }

    #[test]
    fn inherited_classifier_traces_the_planner_then_the_executor() {
        assert!(classifier_uses_builtin_default(
            "default:planner",
            DEFAULT_MODEL,
            Provider::Ollama,
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
        ));
        assert!(!classifier_uses_builtin_default(
            "default:planner",
            DEFAULT_MODEL,
            Provider::Ollama,
            "flag",
            DEFAULT_MODEL,
            Provider::Ollama,
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
        ));
        assert!(!classifier_uses_builtin_default(
            "default:planner",
            DEFAULT_MODEL,
            Provider::Ollama,
            "default",
            DEFAULT_MODEL,
            Provider::Ollama,
            "preset:same",
            DEFAULT_MODEL,
            Provider::Ollama,
        ));
    }

    #[test]
    fn ollama_not_found_hint_is_rewritten_for_the_built_in_default() {
        let original = anyhow::anyhow!(
            "Ollama request failed: HTTP 404 Not Found\nHint: Model `{DEFAULT_MODEL}` was not found. Run `ollama pull {DEFAULT_MODEL}`, then run `commandagent --doctor`."
        );

        let rewritten = rewrite_ollama_model_not_found(original, DEFAULT_MODEL).to_string();

        assert!(
            rewritten.starts_with("Ollama request failed: HTTP 404 Not Found\nHint: "),
            "{rewritten}"
        );
        assert!(rewritten.contains("built-in default"), "{rewritten}");
        assert!(rewritten.contains("ollama list"), "{rewritten}");
        assert!(!rewritten.contains("ollama pull"), "{rewritten}");
    }

    #[test]
    fn other_errors_are_not_rewritten() {
        let original = anyhow::anyhow!("Ollama request failed: HTTP 404 Not Found");
        let kept = rewrite_ollama_model_not_found(original, "other:latest").to_string();
        assert_eq!(kept, "Ollama request failed: HTTP 404 Not Found");
    }
}
