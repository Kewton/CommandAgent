//! Structural origin of each role's model (Issue #1631).
//!
//! The model source strings (`default`, `default:planner`, `repl:inherited`,
//! `commandinfer:negotiated`, `preset:*`, `flag`, ...) stay as they are, so an
//! inherited role records an inheritance marker even when the model it
//! inherited was chosen by the user. This leaf derives two facts from
//! structure instead of reading a single label:
//!
//! - whether the whole inheritance chain of a role ends at the built-in
//!   default model, which is the only case the automatic first-served model may
//!   replace (mirrors `providers::guidance::default_model`), and
//! - whether a role inherited its model from its parent, which is how `/model`
//!   decides whether to propagate into the planner and the classifier.
//!
//! Providers are compared by their role label (`Config::provider_label`), not
//! by the `Provider` enum: CommandInfer and openai-compatible use the same enum
//! value as LM Studio, but a different role label (`openai-compatible`).

use super::{Config, DEFAULT_MODEL, ProviderRole};

/// One role's model facts used to judge its origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RoleModelFact<'a> {
    pub(crate) source: &'a str,
    pub(crate) model: &'a str,
    pub(crate) provider: &'a str,
}

impl<'a> RoleModelFact<'a> {
    pub(crate) const fn new(source: &'a str, model: &'a str, provider: &'a str) -> Self {
        Self {
            source,
            model,
            provider,
        }
    }
}

/// Whether a resolved model source means the built-in default model, not an
/// explicit preset or flag choice.
pub(crate) fn source_uses_builtin_default(source: &str, model: &str) -> bool {
    matches!(source, "default" | "default:planner") && model == DEFAULT_MODEL
}

/// Whether the executor's model is the built-in default model.
pub(crate) fn executor_is_builtin_default(executor: RoleModelFact<'_>) -> bool {
    source_uses_builtin_default(executor.source, executor.model)
}

/// Whether the planner's whole inheritance chain ends at the built-in default.
/// A planner that inherited the executor's model (source `default`) traces the
/// executor only when provider and model match it.
pub(crate) fn planner_is_builtin_default(
    planner: RoleModelFact<'_>,
    executor: RoleModelFact<'_>,
) -> bool {
    if planner.source == "default" {
        return planner.provider == executor.provider
            && planner.model == executor.model
            && executor_is_builtin_default(executor);
    }
    source_uses_builtin_default(planner.source, planner.model)
}

/// Whether the classifier's whole inheritance chain ends at the built-in
/// default. An inherited classifier (source `default:planner`) traces the
/// planner only when provider and model match it, and the planner traces the
/// executor in turn.
pub(crate) fn classifier_is_builtin_default(
    classifier: RoleModelFact<'_>,
    planner: RoleModelFact<'_>,
    executor: RoleModelFact<'_>,
) -> bool {
    if classifier.source == "default:planner" {
        return classifier.provider == planner.provider
            && classifier.model == planner.model
            && planner_is_builtin_default(planner, executor);
    }
    source_uses_builtin_default(classifier.source, classifier.model)
}

/// The model facts one role resolves to, with its role provider label.
pub(crate) fn role_model_fact(config: &Config, role: ProviderRole) -> RoleModelFact<'_> {
    let (source, model) = match role {
        ProviderRole::Executor => (config.field_sources.model.as_str(), config.model.as_str()),
        ProviderRole::Planner => (
            config.field_sources.planner_model.as_str(),
            config.planner_model.as_str(),
        ),
        ProviderRole::Classifier => (
            config.field_sources.classifier_model.as_str(),
            config.classifier_model.as_str(),
        ),
    };
    RoleModelFact::new(source, model, config.provider_label(role))
}

/// Whether this role's whole inheritance chain ends at the built-in default
/// model. Only such a role may be replaced by the automatic first-served model.
pub(crate) fn role_is_builtin_default(config: &Config, role: ProviderRole) -> bool {
    let executor = role_model_fact(config, ProviderRole::Executor);
    match role {
        ProviderRole::Executor => executor_is_builtin_default(executor),
        ProviderRole::Planner => {
            planner_is_builtin_default(role_model_fact(config, ProviderRole::Planner), executor)
        }
        ProviderRole::Classifier => classifier_is_builtin_default(
            role_model_fact(config, ProviderRole::Classifier),
            role_model_fact(config, ProviderRole::Planner),
            executor,
        ),
    }
}

/// Whether the planner inherited its model from the executor. Preset/flag
/// pinned planners are not inherited and stay unextended by `/model`.
///
/// The legacy inheritance markers (`default` and `repl:inherited`) keep the
/// before-fix rule: provider label and marker only. An automatically negotiated
/// role (`commandinfer:negotiated`) is not a human pin, so it also requires the
/// model to equal the parent's.
pub(crate) fn planner_inherits_from_executor(config: &Config) -> bool {
    let planner = role_model_fact(config, ProviderRole::Planner);
    let executor = role_model_fact(config, ProviderRole::Executor);
    if planner.provider != executor.provider {
        return false;
    }
    match planner.source {
        "commandinfer:negotiated" => planner.model == executor.model,
        "default" | "repl:inherited" => true,
        _ => false,
    }
}

/// Whether the classifier inherited its model from the planner. Preset/flag
/// pinned classifiers are not inherited and stay unextended by `/model`.
/// Legacy markers (`default:planner` and `repl:inherited`) keep the before-fix
/// rule; `commandinfer:negotiated` also requires the model to equal the
/// planner's.
pub(crate) fn classifier_inherits_from_planner(config: &Config) -> bool {
    let classifier = role_model_fact(config, ProviderRole::Classifier);
    let planner = role_model_fact(config, ProviderRole::Planner);
    if classifier.provider != planner.provider {
        return false;
    }
    match classifier.source {
        "commandinfer:negotiated" => classifier.model == planner.model,
        "default:planner" | "repl:inherited" => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::config::Provider;
    use crate::tools::profile_tools::effects::config_for_test;

    fn config() -> Config {
        let mut config = config_for_test(Path::new("."));
        config.field_sources.model = "flag".to_string();
        config.field_sources.planner_model = "default".to_string();
        config.field_sources.classifier_model = "default:planner".to_string();
        config.model = "chosen".to_string();
        config.planner_model = "chosen".to_string();
        config.classifier_model = "chosen".to_string();
        config
    }

    fn fact<'a>(source: &'a str, model: &'a str, provider: &'a str) -> RoleModelFact<'a> {
        RoleModelFact::new(source, model, provider)
    }

    #[test]
    fn builtin_default_requires_the_default_source_and_the_builtin_model() {
        assert!(source_uses_builtin_default("default", DEFAULT_MODEL));
        assert!(source_uses_builtin_default(
            "default:planner",
            DEFAULT_MODEL
        ));
        assert!(!source_uses_builtin_default("flag", DEFAULT_MODEL));
        assert!(!source_uses_builtin_default("preset:ci", DEFAULT_MODEL));
        assert!(!source_uses_builtin_default("default", "chosen"));
        assert!(!source_uses_builtin_default(
            "commandinfer:negotiated",
            DEFAULT_MODEL
        ));
    }

    #[test]
    fn planner_traces_the_executor_only_when_the_chain_ends_at_the_builtin_default() {
        let builtin = fact("default", DEFAULT_MODEL, "lm-studio");
        assert!(planner_is_builtin_default(
            fact("default", DEFAULT_MODEL, "lm-studio"),
            builtin,
        ));
        // Inherited from a chosen executor model: not built-in.
        let chosen = fact("preset:ci", DEFAULT_MODEL, "lm-studio");
        assert!(!planner_is_builtin_default(
            fact("default", DEFAULT_MODEL, "lm-studio"),
            chosen,
        ));
        // Provider or model mismatch breaks the trace.
        assert!(!planner_is_builtin_default(
            fact("default", DEFAULT_MODEL, "ollama"),
            builtin,
        ));
        assert!(!planner_is_builtin_default(
            fact("default", "chosen", "lm-studio"),
            builtin,
        ));
        // A pinned planner keeps its own origin.
        assert!(!planner_is_builtin_default(
            fact("preset:ci", DEFAULT_MODEL, "lm-studio"),
            builtin,
        ));
    }

    #[test]
    fn classifier_traces_the_planner_then_the_executor() {
        let executor = fact("default", DEFAULT_MODEL, "lm-studio");
        let planner = fact("default", DEFAULT_MODEL, "lm-studio");
        assert!(classifier_is_builtin_default(
            fact("default:planner", DEFAULT_MODEL, "lm-studio"),
            planner,
            executor,
        ));
        assert!(!classifier_is_builtin_default(
            fact("default:planner", DEFAULT_MODEL, "lm-studio"),
            fact("preset:ci", DEFAULT_MODEL, "lm-studio"),
            executor,
        ));
        assert!(!classifier_is_builtin_default(
            fact("default:planner", DEFAULT_MODEL, "lm-studio"),
            fact("default", DEFAULT_MODEL, "ollama"),
            executor,
        ));
        assert!(!classifier_is_builtin_default(
            fact("preset:ci", DEFAULT_MODEL, "lm-studio"),
            planner,
            executor,
        ));
    }

    #[test]
    fn role_origin_reads_the_config_and_compares_provider_labels() {
        let mut config = config();
        config.model = DEFAULT_MODEL.to_string();
        config.planner_model = DEFAULT_MODEL.to_string();
        config.classifier_model = DEFAULT_MODEL.to_string();
        config.field_sources.model = "default".to_string();
        assert!(role_is_builtin_default(&config, ProviderRole::Executor));
        assert!(role_is_builtin_default(&config, ProviderRole::Planner));
        assert!(role_is_builtin_default(&config, ProviderRole::Classifier));

        // Inherited from a chosen executor model: no role is built-in.
        config.field_sources.model = "preset:ci".to_string();
        assert!(!role_is_builtin_default(&config, ProviderRole::Executor));
        assert!(!role_is_builtin_default(&config, ProviderRole::Planner));
        assert!(!role_is_builtin_default(&config, ProviderRole::Classifier));

        // A different planner provider breaks the inheritance trace.
        config.field_sources.model = "default".to_string();
        config.planner_provider = Provider::Ollama;
        assert!(role_is_builtin_default(&config, ProviderRole::Executor));
        assert!(!role_is_builtin_default(&config, ProviderRole::Planner));
        assert!(!role_is_builtin_default(&config, ProviderRole::Classifier));
    }

    #[test]
    fn inheritance_follows_structure_and_automatic_negotiation() {
        let mut config = config();
        assert!(planner_inherits_from_executor(&config));
        assert!(classifier_inherits_from_planner(&config));

        // Automatically negotiated models inherited from the parent count too.
        config.field_sources.planner_model = "commandinfer:negotiated".to_string();
        config.field_sources.classifier_model = "commandinfer:negotiated".to_string();
        assert!(planner_inherits_from_executor(&config));
        assert!(classifier_inherits_from_planner(&config));

        // A repl inheritance marker counts; pinned sources do not.
        config.field_sources.planner_model = "repl:inherited".to_string();
        assert!(planner_inherits_from_executor(&config));
        config.field_sources.planner_model = "preset:ci".to_string();
        assert!(!planner_inherits_from_executor(&config));
        config.field_sources.planner_model = "flag".to_string();
        assert!(!planner_inherits_from_executor(&config));
        config.field_sources.classifier_model = "preset:ci".to_string();
        assert!(!classifier_inherits_from_planner(&config));
        config.field_sources.classifier_model = "flag".to_string();
        assert!(!classifier_inherits_from_planner(&config));

        // Provider mismatches break the structural inheritance.
        config.field_sources.planner_model = "default".to_string();
        config.field_sources.classifier_model = "default:planner".to_string();
        config.planner_provider = Provider::Ollama;
        assert!(!planner_inherits_from_executor(&config));
        assert!(!classifier_inherits_from_planner(&config));
        config.planner_provider = Provider::LmStudio;
        // Legacy markers keep the before-fix rule: provider label and marker
        // only, even when the inherited models differ.
        config.planner_model = "pinned".to_string();
        assert!(planner_inherits_from_executor(&config));
        assert!(classifier_inherits_from_planner(&config));
        // An automatically negotiated marker also requires the model match.
        config.field_sources.planner_model = "commandinfer:negotiated".to_string();
        config.field_sources.classifier_model = "commandinfer:negotiated".to_string();
        assert!(!planner_inherits_from_executor(&config));
        assert!(!classifier_inherits_from_planner(&config));
    }
}
