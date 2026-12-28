use crate::config::Config;
use crate::tui::repl::pack_selection::ReplPackContext;

/// The REPL start values a CLI start resolved before dispatch: the pack roots
/// and startup pack its `--pack` resolution used (so a REPL and the CLI cannot
/// read different packs for one selector, Issue #1057), and the run's shared
/// `--summary-json` source, so a model resolved at the start of a REPL request
/// refreshes its metadata.
pub(crate) struct ReplStart {
    pub(crate) pack_context: Option<ReplPackContext>,
    pub(crate) summary_source: Option<crate::headless_summary::SourceHandle>,
}

impl ReplStart {
    pub(crate) fn run(self, config: Config) -> anyhow::Result<()> {
        let context = self
            .pack_context
            .unwrap_or_else(|| ReplPackContext::from_config(&config));
        crate::tui::repl::run_with_pack_context_and_summary(config, context, self.summary_source)
    }
}

/// The public REPL entry: the pack roots are the workspace and the configured
/// top-level `extension_root`.
pub fn run_repl(config: Config) -> anyhow::Result<()> {
    let context = ReplPackContext::from_config(&config);
    run_repl_with_pack_context(config, Some(context))
}

/// The entry for a REPL start with an already resolved pack context: the pack
/// roots and startup pack its `--pack` resolution used, so a REPL and the CLI
/// cannot read different packs for one selector (Issue #1057). A CLI start goes
/// through `ReplStart::run`, which also carries the run's shared `--summary-json`
/// source.
pub(crate) fn run_repl_with_pack_context(
    config: Config,
    context: Option<ReplPackContext>,
) -> anyhow::Result<()> {
    let context = context.unwrap_or_else(|| ReplPackContext::from_config(&config));
    crate::tui::repl::run_with_pack_context(config, context)
}

pub use crate::tui::slash::expand_goal_references;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::slash::{parse_profile_style, parse_words};

    #[test]
    fn slash_command_parse_quoted_prompt() {
        let words = parse_words(r#"/ultra-plan-run --profile nextjs "3011 port app""#);
        assert_eq!(words[0], "/ultra-plan-run");
        assert_eq!(words[2], "nextjs");
        assert_eq!(words[3], "3011 port app");
    }

    #[test]
    fn slash_command_parse_profile_style_and_goal() {
        let config = Config {
            workspace_root: std::path::PathBuf::from("."),
            state_dir: std::path::PathBuf::from("state"),
            eval_events_path: None,
            completion_contract_path: None,
            yes: true,
            offline: false,
            context_budget: 1000,
            model: "m".to_string(),
            provider: crate::config::Provider::Ollama,
            tool_protocol: None,
            openai_api: crate::config::OpenAiApi::ChatCompletions,
            prompt_layout: crate::config::PromptLayout::Stable,
            plan_preset: crate::config::PlanPreset::None,
            intent_override: None,
            planner_model: "m".to_string(),
            planner_provider: crate::config::Provider::Ollama,
            planner_think: Some(crate::config::OllamaThink::False),
            classifier_model: "m".to_string(),
            classifier_provider: crate::config::Provider::Ollama,
            openai_compatible: None,
            ollama_host: "http://localhost:11434".to_string(),
            ollama_think: None,
            lm_studio_host: "http://localhost:1234".to_string(),
            num_predict: 100,
            max_iterations: 4,
            recovery_plan_auto_runs: 0,
            chat_timeout_secs: 1,
            chat_timeout_source: "override:test".to_string(),
            field_sources: crate::config::ConfigFieldSources::default(),
            chat_retries: 1,
            stream: false,
            resume: None,
            fresh_session: false,
            no_footer: false,
            narration: crate::config::NarrationMode::Normal,
            profile: "generic".to_string(),
            profile_explicit: false,
            profile_inference: None,
            style: "default".to_string(),
            action: crate::config::Action::Repl,
        };
        let words = parse_words(r#"/plan-run --profile nextjs --style compact "3011 port app""#);
        let (profile, style, rest) = parse_profile_style(&words[1..], &config);
        assert_eq!(profile, "nextjs");
        assert_eq!(style, "compact");
        assert_eq!(rest, vec!["3011 port app"]);
    }
}
