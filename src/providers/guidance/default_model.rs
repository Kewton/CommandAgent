//! Actionable guidance for the built-in default model when it is missing.
//!
//! `DEFAULT_MODEL` is a specific local quantization tag. A third-party user who
//! omits both `--model` and a preset `model` therefore starts with a model the
//! Ollama host may not have. The generic `ollama pull <model>` hint is not
//! useful then: it asks for the tag the user never chose. This leaf renders the
//! first-run guidance instead. It never picks a model or pulls one.

use crate::config::DEFAULT_MODEL;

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

/// Fixed, actionable guidance shown when the built-in default model is absent
/// from the Ollama host. It names the model, says the built-in default was
/// used, and gives the three ways forward without pulling anything.
pub(crate) fn missing_default_model_guidance(model: &str) -> String {
    format!(
        "The built-in default model `{model}` was used because neither `--model` nor a preset `model` was set, but it is not installed on this Ollama server. Run `ollama list` to see local models, then pass one with `commandagent --provider ollama --model \"<id>\"` or set `model` in a `.commandagent/config.toml` preset."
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
}
