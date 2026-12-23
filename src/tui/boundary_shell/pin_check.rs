use crate::config::{Config, ProviderRole};

use super::confirmation::ExecutionPins;

pub fn changed_pins(config: &Config, pins: &ExecutionPins) -> Vec<&'static str> {
    let mut changed = Vec::new();
    if pins.executor_provider != config.provider_label(ProviderRole::Executor) {
        changed.push("executor provider");
    }
    if pins.executor_model != config.model {
        changed.push("executor model");
    }
    if pins.planner_provider != config.provider_label(ProviderRole::Planner) {
        changed.push("planner provider");
    }
    if pins.planner_model != config.planner_model {
        changed.push("planner model");
    }
    changed
}

pub fn refresh_pins(config: &Config, pins: &mut ExecutionPins) {
    pins.executor_provider = config.provider_label(ProviderRole::Executor).to_string();
    pins.executor_model = config.model.clone();
    pins.planner_provider = config.provider_label(ProviderRole::Planner).to_string();
    pins.planner_model = config.planner_model.clone();
}

pub(crate) fn display_value(value: &str) -> &str {
    if value
        .chars()
        .any(|ch| matches!(ch, '\n' | '\r' | '\t' | '\u{2028}' | '\u{2029}'))
        || crate::tui::markdown::sanitize(value) != value
    {
        "<name not shown: control characters>"
    } else {
        value
    }
}

pub fn refusal_message(
    head: &str,
    command: &str,
    changed: &[&str],
    pins: &ExecutionPins,
) -> String {
    format!(
        "{head}: model or provider changed since the confirmed run ({}); that run recorded executor {} / {}, planner {} / {}; restore the recorded model/provider with /model or /provider and rerun {command}, or run /exit to start a fresh session",
        changed.join(", "),
        display_value(&pins.executor_provider),
        display_value(&pins.executor_model),
        display_value(&pins.planner_provider),
        display_value(&pins.planner_model),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::tui::boundary_shell::confirmation::ExecutionPins;
    use clap::Parser;

    const FIXED: &str = "<name not shown: control characters>";

    struct ScopeReset;

    impl Drop for ScopeReset {
        fn drop(&mut self) {
            crate::sensitive_data::reset_scopes_for_tests();
        }
    }

    fn config(root: &std::path::Path) -> Config {
        Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            root.to_str().unwrap(),
            "--no-preset",
            "--provider",
            "ollama",
            "--model",
            "executor-m",
            "--planner-provider",
            "gemini",
            "--planner-model",
            "planner-m",
        ]))
        .unwrap()
    }

    fn pins() -> ExecutionPins {
        ExecutionPins {
            planner_provider: "gemini".to_string(),
            planner_model: "planner-m".to_string(),
            executor_provider: "ollama".to_string(),
            executor_model: "executor-m".to_string(),
            preset: "saved-preset".to_string(),
            think: Some(crate::config::OllamaThink::Low),
            openai_compatible_base_url: None,
            openai_compatible_context_budget: None,
        }
    }

    #[test]
    fn changed_pins_reports_only_the_four_provider_and_model_roles() {
        let root = tempfile::tempdir().unwrap();
        let config = config(root.path());
        assert!(changed_pins(&config, &pins()).is_empty());

        let mut other = pins();
        other.preset = "different-preset".to_string();
        other.think = None;
        assert!(changed_pins(&config, &other).is_empty());

        let mut all = pins();
        all.executor_provider = "lm-studio".to_string();
        all.executor_model = "executor-other".to_string();
        all.planner_provider = "anthropic".to_string();
        all.planner_model = "planner-other".to_string();
        assert_eq!(
            changed_pins(&config, &all),
            vec![
                "executor provider",
                "executor model",
                "planner provider",
                "planner model",
            ]
        );

        for (role, mutate) in [
            ("executor provider", 0usize),
            ("executor model", 1),
            ("planner provider", 2),
            ("planner model", 3),
        ] {
            let mut single = pins();
            match mutate {
                0 => single.executor_provider = "lm-studio".to_string(),
                1 => single.executor_model = "executor-other".to_string(),
                2 => single.planner_provider = "anthropic".to_string(),
                _ => single.planner_model = "planner-other".to_string(),
            }
            assert_eq!(changed_pins(&config, &single), vec![role]);
        }
    }

    #[test]
    fn refresh_pins_updates_only_the_four_roles_and_keeps_preset_and_think() {
        let root = tempfile::tempdir().unwrap();
        let config = config(root.path());
        let mut pins = pins();
        pins.executor_provider = "lm-studio".to_string();
        pins.executor_model = "executor-other".to_string();
        pins.planner_provider = "anthropic".to_string();
        pins.planner_model = "planner-other".to_string();

        refresh_pins(&config, &mut pins);

        assert_eq!(pins.executor_provider, "ollama");
        assert_eq!(pins.executor_model, "executor-m");
        assert_eq!(pins.planner_provider, "gemini");
        assert_eq!(pins.planner_model, "planner-m");
        assert_eq!(pins.preset, "saved-preset");
        assert_eq!(pins.think, Some(crate::config::OllamaThink::Low));
    }

    fn refusal_pins() -> ExecutionPins {
        ExecutionPins {
            planner_provider: "PLANNER_PROVIDER_VAL".to_string(),
            planner_model: "PLANNER_MODEL_VAL".to_string(),
            executor_provider: "EXECUTOR_PROVIDER_VAL".to_string(),
            executor_model: "EXECUTOR_MODEL_VAL".to_string(),
            preset: "saved-preset".to_string(),
            think: Some(crate::config::OllamaThink::Low),
            openai_compatible_base_url: None,
            openai_compatible_context_budget: None,
        }
    }

    #[test]
    fn refusal_message_hides_only_the_recorded_value_with_control_or_line_breaking_characters() {
        let values = [
            "EXECUTOR_PROVIDER_VAL",
            "EXECUTOR_MODEL_VAL",
            "PLANNER_PROVIDER_VAL",
            "PLANNER_MODEL_VAL",
        ];
        for character in [
            '\n', '\r', '\t', '\u{001b}', '\u{202E}', '\u{2028}', '\u{2029}',
        ] {
            for role in 0..4 {
                let mut pins = refusal_pins();
                let hidden = format!("{}TAIL_PART{character}MORE_PART", values[role]);
                match role {
                    0 => pins.executor_provider = hidden,
                    1 => pins.executor_model = hidden,
                    2 => pins.planner_provider = hidden,
                    _ => pins.planner_model = hidden,
                }
                let message = refusal_message(
                    "Directive refused",
                    "/directive",
                    &["executor model"],
                    &pins,
                );
                assert_eq!(
                    message.matches(FIXED).count(),
                    1,
                    "role {role} char {character:?}: {message:?}"
                );
                assert!(
                    !message.contains(values[role]),
                    "role {role} char {character:?} kept the hidden value: {message:?}"
                );
                assert!(
                    !message.contains("TAIL_PART") && !message.contains("MORE_PART"),
                    "role {role} char {character:?} kept a hidden fragment: {message:?}"
                );
                for (other_role, other) in values.iter().enumerate() {
                    if other_role != role {
                        assert!(
                            message.contains(other),
                            "role {role} char {character:?} dropped {other}: {message:?}"
                        );
                    }
                }
                assert!(
                    !message.contains('\n') && !message.contains('\r'),
                    "role {role} char {character:?} broke the line: {message:?}"
                );
                assert!(
                    !message.chars().any(char::is_control),
                    "role {role} char {character:?} kept a control character: {message:?}"
                );
                assert!(
                    !message.chars().any(|ch| matches!(
                        ch,
                        '\u{202A}'..='\u{202E}'
                            | '\u{2066}'..='\u{2069}'
                            | '\u{200E}'
                            | '\u{200F}'
                            | '\u{061C}'
                            | '\u{2028}'
                            | '\u{2029}'
                    )),
                    "role {role} char {character:?} kept a Bidi or line separator: {message:?}"
                );
            }
        }
    }

    #[test]
    fn refusal_message_leaves_no_line_of_a_registered_secret_with_a_newline_model_name() {
        use crate::sensitive_data::{SecretCatalog, install_scope};

        crate::sensitive_data::reset_scopes_for_tests();
        let _reset = ScopeReset;
        let secret_lines = ["SYNTHETIC_PIN_LINE_ONE", "SYNTHETIC_PIN_LINE_TWO"];
        let secret = format!("{}\n{}", secret_lines[0], secret_lines[1]);
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_API_KEY", &secret)
            .unwrap();
        let root = tempfile::tempdir().unwrap();
        install_scope(catalog, Some(root.path()), None);
        let mut pins = refusal_pins();
        pins.executor_model = secret;
        let message = refusal_message(
            "Directive confirmation refused",
            "/confirm-directive",
            &["executor model"],
            &pins,
        );
        assert!(message.contains(FIXED), "{message:?}");
        for line in secret_lines {
            assert!(!message.contains(line), "{message:?}");
        }
        assert!(
            !message.contains('\n') && !message.contains('\r'),
            "{message:?}"
        );
        assert!(!message.chars().any(char::is_control), "{message:?}");
    }

    #[test]
    fn refusal_message_keeps_ordinary_recorded_values_byte_for_byte() {
        let pins = ExecutionPins {
            planner_provider: "計画者:A/B".to_string(),
            planner_model: "プランナー: x/y z".to_string(),
            executor_provider: "実行者 ollama".to_string(),
            executor_model: "モデル: a/b".to_string(),
            preset: "saved-preset".to_string(),
            think: Some(crate::config::OllamaThink::Low),
            openai_compatible_base_url: None,
            openai_compatible_context_budget: None,
        };
        let message = refusal_message(
            "Directive confirmation refused",
            "/confirm-directive",
            &["executor provider", "planner model"],
            &pins,
        );
        assert_eq!(
            message,
            "Directive confirmation refused: model or provider changed since the confirmed run (executor provider, planner model); that run recorded executor 実行者 ollama / モデル: a/b, planner 計画者:A/B / プランナー: x/y z; restore the recorded model/provider with /model or /provider and rerun /confirm-directive, or run /exit to start a fresh session"
        );
    }
}
