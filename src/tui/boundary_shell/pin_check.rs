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

pub fn refusal_message(
    head: &str,
    command: &str,
    changed: &[&str],
    pins: &ExecutionPins,
) -> String {
    format!(
        "{head}: model or provider changed since the confirmed run ({}); that run recorded executor {} / {}, planner {} / {}; restore the recorded model/provider with /model or /provider and rerun {command}, or run /exit to start a fresh session",
        changed.join(", "),
        pins.executor_provider,
        pins.executor_model,
        pins.planner_provider,
        pins.planner_model,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::tui::boundary_shell::confirmation::ExecutionPins;
    use clap::Parser;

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
}
