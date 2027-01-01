//! REPL `/model` and `/provider`: argument syntax, inherited-role propagation,
//! atomic session swaps, no-argument display, and `--save` persistence
//! (Issue #1366).

use std::time::Duration;

use anyhow::bail;

use crate::config::save_check::{self, SaveOutcome, SettingKey};
use crate::config::{Config, Provider, ProviderRole, model_origin};
use crate::onboarding::detect::{self, Detection, LocalProbeKind, PROBE_DEADLINE};
use crate::providers::ChatClient;
use crate::tui::repl::pack_selection::ReplPackContext;

pub(crate) trait Backend {
    fn build_client(&self, config: &Config, planner: bool) -> anyhow::Result<Box<dyn ChatClient>>;
    fn probe_one(
        &self,
        kind: LocalProbeKind,
        base: &reqwest::Url,
        offline: bool,
        deadline: Duration,
    ) -> Detection;
}

pub(crate) struct RealBackend;

impl Backend for RealBackend {
    fn build_client(&self, config: &Config, planner: bool) -> anyhow::Result<Box<dyn ChatClient>> {
        crate::providers::client_from_config(config, planner)
    }

    fn probe_one(
        &self,
        kind: LocalProbeKind,
        base: &reqwest::Url,
        offline: bool,
        deadline: Duration,
    ) -> Detection {
        detect::probe_one(kind, base, offline, deadline)
    }
}

#[derive(Debug)]
pub(crate) enum Outcome {
    Display(String),
    Applied(String),
}

enum CommandMode<'a> {
    Query,
    Set { value: &'a str, save: bool },
}

fn parse_command<'a>(command: &str, args: &'a [String]) -> anyhow::Result<CommandMode<'a>> {
    let usage = match command {
        "/model" => "usage: /model [<id>] [--save]",
        "/provider" => "usage: /provider [<name>] [--save]",
        _ => bail!("unknown command `{command}`"),
    };
    if args.is_empty() {
        return Ok(CommandMode::Query);
    }
    if args[0].starts_with("--") {
        if args[0] == "--save" {
            bail!("{command} --save requires a value to save ({usage})");
        }
        bail!("{command}: unknown option `{}` ({usage})", args[0]);
    }
    if args.len() > 2 {
        if let Some(unknown) = args
            .iter()
            .skip(1)
            .find(|arg| arg.starts_with("--") && *arg != "--save")
        {
            bail!("{command}: unknown option `{unknown}` ({usage})");
        }
        bail!("{command} accepts one value ({usage})");
    }
    let value = args[0].trim();
    if value.is_empty() {
        bail!("{command} requires a non-empty value ({usage})");
    }
    if args.len() == 2 {
        if args[1] == "--save" {
            return Ok(CommandMode::Set { value, save: true });
        }
        if args[1].starts_with("--") {
            bail!("{command}: unknown option `{}` ({usage})", args[1]);
        }
        bail!("{command} accepts one value ({usage})");
    }
    Ok(CommandMode::Set { value, save: false })
}

fn validate_openai_roles(config: &Config) -> anyhow::Result<()> {
    let roles = [
        (
            ProviderRole::Executor,
            "executor",
            config.provider,
            config.model.as_str(),
        ),
        (
            ProviderRole::Planner,
            "planner",
            config.planner_provider,
            config.planner_model.as_str(),
        ),
        (
            ProviderRole::Classifier,
            "classifier",
            config.classifier_provider,
            config.classifier_model.as_str(),
        ),
    ];
    for (role, role_name, provider, model) in roles {
        let compatible = config
            .openai_compatible
            .as_ref()
            .is_some_and(|compatible| compatible.applies_to(role));
        if !compatible && provider == Provider::Openai {
            crate::openai_model::validate_strict_id(model, role_name)?;
        }
    }
    Ok(())
}

struct Transition {
    config: Config,
    planner_changed: bool,
    canonical_value: String,
}

fn transition_model(config: &Config, value: &str) -> anyhow::Result<Transition> {
    if value.is_empty() || value.chars().any(char::is_whitespace) {
        bail!("/model requires one model ID without whitespace");
    }
    let mut candidate = config.clone();
    let planner_changed = model_origin::planner_inherits_from_executor(&candidate);
    let classifier_changed =
        planner_changed && model_origin::classifier_inherits_from_planner(&candidate);
    candidate.model = value.to_string();
    candidate.field_sources.model = "repl".to_string();
    if planner_changed {
        candidate.planner_model = value.to_string();
        candidate.field_sources.planner_model = "repl:inherited".to_string();
    }
    if classifier_changed {
        candidate.classifier_model = value.to_string();
        candidate.field_sources.classifier_model = "repl:inherited".to_string();
    }
    validate_openai_roles(&candidate)?;
    Ok(Transition {
        config: candidate,
        planner_changed,
        canonical_value: value.to_string(),
    })
}

fn parse_provider(value: &str) -> anyhow::Result<Provider> {
    match value {
        "ollama" => Ok(Provider::Ollama),
        "lm-studio" => Ok(Provider::LmStudio),
        "openai" => Ok(Provider::Openai),
        "gemini" => Ok(Provider::Gemini),
        "anthropic" => Ok(Provider::Anthropic),
        _ => bail!(
            "unknown provider `{value}`; expected ollama, lm-studio, openai, gemini, or anthropic"
        ),
    }
}

fn transition_provider(config: &Config, value: &str) -> anyhow::Result<Transition> {
    let provider = parse_provider(value)?;
    let mut candidate = config.clone();
    let planner_changed = matches!(
        candidate.field_sources.planner_provider.as_str(),
        "default" | "repl:inherited"
    );
    let classifier_changed = planner_changed
        && matches!(
            candidate.field_sources.classifier_provider.as_str(),
            "default:planner" | "repl:inherited"
        );
    candidate.provider = provider;
    candidate.field_sources.provider = "repl".to_string();
    if let Some(compatible) = candidate.openai_compatible.as_mut() {
        compatible.release_role(ProviderRole::Executor);
    }
    if planner_changed {
        candidate.planner_provider = provider;
        candidate.field_sources.planner_provider = "repl:inherited".to_string();
        if let Some(compatible) = candidate.openai_compatible.as_mut() {
            compatible.release_role(ProviderRole::Planner);
        }
    }
    if classifier_changed {
        candidate.classifier_provider = provider;
        candidate.field_sources.classifier_provider = "repl:inherited".to_string();
        if let Some(compatible) = candidate.openai_compatible.as_mut() {
            compatible.release_role(ProviderRole::Classifier);
        }
    }
    if candidate
        .openai_compatible
        .as_ref()
        .is_some_and(|compatible| !compatible.any_role())
    {
        candidate.openai_compatible = None;
    }
    keep_planner_on_default(config, &mut candidate, planner_changed);
    validate_openai_roles(&candidate)?;
    crate::config::provider_compat::reject_anthropic_responses_api(
        [
            candidate.provider,
            candidate.planner_provider,
            candidate.classifier_provider,
        ],
        candidate.openai_api,
    )?;
    Ok(Transition {
        config: candidate,
        planner_changed,
        canonical_value: provider.as_str().to_string(),
    })
}

/// A pinned planner that nothing was chosen for stays on the built-in default
/// when only the executor moves away (Issue #1639). Its source `default` means
/// "follows the executor", which no longer holds, so it is recorded as the
/// planner's own default. Its model list is then still read before display, and
/// the shown model is the one sent. A classifier sharing its provider follows.
fn keep_planner_on_default(config: &Config, candidate: &mut Config, planner_changed: bool) {
    let compatible = candidate
        .openai_compatible
        .as_ref()
        .is_some_and(|compatible| compatible.applies_to(ProviderRole::Planner));
    if !planner_changed
        && compatible
        && model_origin::role_is_builtin_default(config, ProviderRole::Planner)
        && !model_origin::role_is_builtin_default(candidate, ProviderRole::Planner)
    {
        candidate.field_sources.planner_model = "default:planner".to_string();
    }
}

#[cfg(test)]
pub(crate) fn apply_model(config: &Config, value: &str) -> anyhow::Result<Config> {
    transition_model(config, value).map(|transition| transition.config)
}

#[cfg(test)]
pub(crate) fn apply_provider(config: &Config, value: &str) -> anyhow::Result<Config> {
    transition_provider(config, value).map(|transition| transition.config)
}

fn success_message(command: &str, config: &Config) -> String {
    match command {
        "/model" => format!(
            "Executor model set to `{}` for new Gate 1 cards. Existing cards remain unchanged.",
            config.model
        ),
        "/provider" => format!(
            "Executor provider set to `{}` for new Gate 1 cards. Current model ID is `{}`; run `/model <id>` if the new provider does not have it. Existing cards remain unchanged.",
            config.provider.as_str(),
            config.model
        ),
        _ => String::new(),
    }
}

fn role_line(config: &Config, role: ProviderRole, name: &str, model: &str) -> String {
    let (model_source, provider_source) = match role {
        ProviderRole::Executor => (
            config.field_sources.model.as_str(),
            config.field_sources.provider.as_str(),
        ),
        ProviderRole::Planner => (
            config.field_sources.planner_model.as_str(),
            config.field_sources.planner_provider.as_str(),
        ),
        ProviderRole::Classifier => (
            config.field_sources.classifier_model.as_str(),
            config.field_sources.classifier_provider.as_str(),
        ),
    };
    format!(
        "- {name}: provider={} model=`{model}` (model source: {model_source}, provider source: {provider_source})",
        config.provider_label(role)
    )
}

fn probe_base(config: &Config, kind: LocalProbeKind) -> reqwest::Url {
    let raw = match kind {
        LocalProbeKind::Ollama => config.ollama_host.as_str(),
        LocalProbeKind::LmStudio => config.lm_studio_host.as_str(),
    };
    detect::url_from_base(raw)
        .or_else(|| reqwest::Url::parse(detect::default_base(kind)).ok())
        .expect("fixed default probe URL parses")
}

fn probe_description(models: &Option<Vec<detect::ProbedModel>>, kind: LocalProbeKind) -> String {
    let name = match kind {
        LocalProbeKind::Ollama => "Ollama",
        LocalProbeKind::LmStudio => "LM Studio",
    };
    match models {
        Some(models) if models.is_empty() => format!("{name} is reachable but reported no models"),
        Some(models) => format!(
            "Available {name} models: {}",
            models
                .iter()
                .map(detect::ProbedModel::display)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        None => format!("{name} is not reachable"),
    }
}

pub(crate) fn describe_current(config: &Config, command: &str, backend: &dyn Backend) -> String {
    let heading = if command == "/model" {
        "Model settings:"
    } else {
        "Provider settings:"
    };
    let mut lines = vec![
        heading.to_string(),
        role_line(config, ProviderRole::Executor, "executor", &config.model),
        role_line(
            config,
            ProviderRole::Planner,
            "planner",
            &config.planner_model,
        ),
        role_line(
            config,
            ProviderRole::Classifier,
            "classifier",
            &config.classifier_model,
        ),
        "Available providers: ollama, lm-studio, openai, gemini, anthropic".to_string(),
    ];
    let executor_compatible = config
        .openai_compatible
        .as_ref()
        .is_some_and(|compatible| compatible.applies_to(ProviderRole::Executor));
    if !executor_compatible {
        let kind = match config.provider {
            Provider::Ollama => Some(LocalProbeKind::Ollama),
            Provider::LmStudio => Some(LocalProbeKind::LmStudio),
            Provider::Openai | Provider::Gemini | Provider::Anthropic => None,
        };
        if let Some(kind) = kind {
            let base = probe_base(config, kind);
            let detection = backend.probe_one(kind, &base, config.offline, PROBE_DEADLINE);
            let models = match kind {
                LocalProbeKind::Ollama => &detection.ollama,
                LocalProbeKind::LmStudio => &detection.lm_studio,
            };
            lines.push(probe_description(models, kind));
        }
    }
    lines.join("\n")
}

fn save_refusal_line(refusal: &save_check::SaveRefusal) -> String {
    if refusal.wrote {
        format!("Save interrupted: {}", refusal.message)
    } else {
        format!("Not saved: {}", refusal.message)
    }
}

pub(crate) fn handle_command(
    config: &mut Config,
    execution: &mut Box<dyn ChatClient>,
    planner: &mut Box<dyn ChatClient>,
    command: &str,
    args: &[String],
    context: &ReplPackContext,
    backend: &dyn Backend,
) -> anyhow::Result<Outcome> {
    let mode = parse_command(command, args)?;
    let CommandMode::Set { value, save } = mode else {
        return Ok(Outcome::Display(describe_current(config, command, backend)));
    };
    let transition = match command {
        "/model" => transition_model(config, value)?,
        "/provider" => transition_provider(config, value)?,
        _ => bail!("unknown command `{command}`"),
    };
    let new_execution = backend.build_client(&transition.config, false)?;
    let new_planner = if transition.planner_changed {
        Some(backend.build_client(&transition.config, true)?)
    } else {
        None
    };
    *config = transition.config.clone();
    *execution = new_execution;
    if let Some(new_planner) = new_planner {
        *planner = new_planner;
    }
    let mut message = success_message(command, config);
    if save {
        let key = if command == "/model" {
            SettingKey::Model
        } else {
            SettingKey::Provider
        };
        let outcome = save_check::save_setting(
            &config.workspace_root,
            context.home(),
            context.preset(),
            context.no_preset(),
            config,
            key,
            &transition.canonical_value,
        );
        match outcome {
            SaveOutcome::Saved { path, notes } => {
                message.push_str(&format!(
                    "\nSaved {} = `{}` to {}.",
                    key.as_str(),
                    transition.canonical_value,
                    path.display()
                ));
                for note in notes {
                    message.push('\n');
                    message.push_str(&note);
                }
            }
            SaveOutcome::Refused(refusal) => {
                message.push('\n');
                message.push_str(&save_refusal_line(&refusal));
            }
        }
    }
    Ok(Outcome::Applied(message))
}

#[cfg(all(test, unix))]
mod tests {
    use std::cell::RefCell;
    use std::os::unix::fs::DirBuilderExt;
    use std::path::Path;

    use clap::Parser;

    use super::*;
    use crate::cli::Cli;
    use crate::providers::AssistantReply;
    use crate::state::ConversationMessage;
    use crate::tools::registry::ToolSpec;

    #[derive(Clone)]
    struct DummyClient {
        label: String,
    }

    impl DummyClient {
        fn new(label: &str) -> Self {
            Self {
                label: label.to_string(),
            }
        }
    }

    impl ChatClient for DummyClient {
        fn label(&self) -> &str {
            &self.label
        }

        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }

        fn chat(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            bail!("the test client is not called")
        }
    }

    struct FakeBackend {
        fail_executor: bool,
        fail_planner: bool,
        probe: Detection,
        client_calls: RefCell<Vec<(bool, Config)>>,
        probe_calls: RefCell<Vec<(LocalProbeKind, String, bool, Duration)>>,
    }

    impl FakeBackend {
        fn ok() -> Self {
            Self {
                fail_executor: false,
                fail_planner: false,
                probe: Detection::empty(),
                client_calls: RefCell::new(Vec::new()),
                probe_calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl Backend for FakeBackend {
        fn build_client(
            &self,
            config: &Config,
            planner: bool,
        ) -> anyhow::Result<Box<dyn ChatClient>> {
            self.client_calls
                .borrow_mut()
                .push((planner, config.clone()));
            if (planner && self.fail_planner) || (!planner && self.fail_executor) {
                bail!("injected client failure");
            }
            Ok(Box::new(DummyClient::new(if planner {
                "fake-planner"
            } else {
                "fake-executor"
            })))
        }

        fn probe_one(
            &self,
            kind: LocalProbeKind,
            base: &reqwest::Url,
            offline: bool,
            deadline: Duration,
        ) -> Detection {
            self.probe_calls
                .borrow_mut()
                .push((kind, base.to_string(), offline, deadline));
            self.probe.clone()
        }
    }

    fn args(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    fn config_no_preset(workspace: &Path, extra: &[&str]) -> Config {
        let mut argv: Vec<String> = vec![
            "commandagent".to_string(),
            "--cwd".to_string(),
            workspace.to_str().unwrap().to_string(),
            "--no-preset".to_string(),
        ];
        argv.extend(extra.iter().map(|arg| arg.to_string()));
        Config::from_cli(Cli::parse_from(argv)).unwrap()
    }

    fn compat_config(workspace: &Path) -> Config {
        let parsed = crate::provider_cli::parse_from([
            "commandagent",
            "--cwd",
            workspace.to_str().unwrap(),
            "--no-preset",
            "--provider",
            "openai-compatible",
            "--base-url",
            "http://127.0.0.1:9/v1",
            "--model",
            "m1",
        ])
        .unwrap();
        Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options).unwrap()
    }

    fn clients() -> (Box<dyn ChatClient>, Box<dyn ChatClient>) {
        (
            Box::new(DummyClient::new("orig-executor")),
            Box::new(DummyClient::new("orig-planner")),
        )
    }

    #[test]
    fn argument_syntax_accepts_one_value_and_rejects_flags_and_extra_values() {
        let workspace = tempfile::tempdir().unwrap();
        let backend = FakeBackend::ok();
        let context = ReplPackContext::new(workspace.path().to_path_buf(), None);
        let mut config =
            config_no_preset(workspace.path(), &["--provider", "ollama", "--model", "m1"]);
        let (mut execution, mut planner) = clients();
        for command in ["/model", "/provider"] {
            for invalid in [
                vec!["--save"],
                vec!["--unknown"],
                vec!["a", "b"],
                vec!["a", "--unknown"],
            ] {
                assert!(
                    handle_command(
                        &mut config,
                        &mut execution,
                        &mut planner,
                        command,
                        &args(&invalid),
                        &context,
                        &backend,
                    )
                    .is_err(),
                    "accepted {invalid:?} for {command}"
                );
            }
        }
    }

    #[test]
    fn model_propagation_follows_inherited_roles_twice_and_preserves_pinned_planner() {
        let workspace = tempfile::tempdir().unwrap();
        let backend = FakeBackend::ok();
        let context = ReplPackContext::new(workspace.path().to_path_buf(), None);
        let mut config =
            config_no_preset(workspace.path(), &["--provider", "ollama", "--model", "m1"]);
        assert_eq!(config.planner_model, "m1");
        assert_eq!(config.classifier_model, "m1");
        let (mut execution, mut planner) = clients();
        handle_command(
            &mut config,
            &mut execution,
            &mut planner,
            "/model",
            &args(&["m2"]),
            &context,
            &backend,
        )
        .unwrap();
        assert_eq!(config.model, "m2");
        assert_eq!(config.planner_model, "m2");
        assert_eq!(config.classifier_model, "m2");
        assert_eq!(config.field_sources.model, "repl");
        assert_eq!(config.field_sources.planner_model, "repl:inherited");
        assert_eq!(config.field_sources.classifier_model, "repl:inherited");
        assert_eq!(execution.label(), "fake-executor");
        assert_eq!(planner.label(), "fake-planner");

        handle_command(
            &mut config,
            &mut execution,
            &mut planner,
            "/model",
            &args(&["m3"]),
            &context,
            &backend,
        )
        .unwrap();
        assert_eq!(config.model, "m3");
        assert_eq!(config.planner_model, "m3");
        assert_eq!(config.classifier_model, "m3");

        let mut pinned = config_no_preset(
            workspace.path(),
            &[
                "--provider",
                "ollama",
                "--model",
                "m1",
                "--planner-model",
                "pinned",
            ],
        );
        assert_eq!(pinned.planner_model, "pinned");
        assert_eq!(pinned.classifier_model, "pinned");
        let (mut pinned_execution, mut pinned_planner) = clients();
        let pinned_backend = FakeBackend::ok();
        handle_command(
            &mut pinned,
            &mut pinned_execution,
            &mut pinned_planner,
            "/model",
            &args(&["m2"]),
            &context,
            &pinned_backend,
        )
        .unwrap();
        assert_eq!(pinned.model, "m2");
        assert_eq!(pinned.planner_model, "pinned");
        assert_eq!(pinned.classifier_model, "pinned");
        assert_eq!(pinned.field_sources.planner_model, "flag");
        assert_eq!(pinned_backend.client_calls.borrow().len(), 1);
        assert_eq!(pinned_planner.label(), "orig-planner");
    }

    #[test]
    fn provider_propagation_clears_openai_compatible_bindings_and_reminds_about_the_model() {
        let workspace = tempfile::tempdir().unwrap();
        let backend = FakeBackend::ok();
        let context = ReplPackContext::new(workspace.path().to_path_buf(), None);
        let mut config = compat_config(workspace.path());
        assert!(
            config
                .openai_compatible
                .as_ref()
                .unwrap()
                .applies_to(ProviderRole::Executor)
        );
        let (mut execution, mut planner) = clients();
        let outcome = handle_command(
            &mut config,
            &mut execution,
            &mut planner,
            "/provider",
            &args(&["ollama"]),
            &context,
            &backend,
        )
        .unwrap();
        let Outcome::Applied(message) = outcome else {
            panic!("expected applied outcome");
        };
        assert!(message.contains("`m1`"), "{message}");
        assert!(message.contains("/model <id>"), "{message}");
        assert!(config.openai_compatible.is_none());
        assert_eq!(config.provider, Provider::Ollama);
        assert_eq!(config.planner_provider, Provider::Ollama);
        assert_eq!(config.classifier_provider, Provider::Ollama);
        assert_eq!(config.field_sources.provider, "repl");
        assert_eq!(config.field_sources.planner_provider, "repl:inherited");
        assert_eq!(config.field_sources.classifier_provider, "repl:inherited");
        {
            let calls = backend.client_calls.borrow();
            assert_eq!(calls.len(), 2);
            assert!(!calls[0].0);
            assert!(calls[1].0);
            assert_eq!(calls[0].1.provider, Provider::Ollama);
            assert!(calls[0].1.openai_compatible.is_none());
        }

        handle_command(
            &mut config,
            &mut execution,
            &mut planner,
            "/provider",
            &args(&["lm-studio"]),
            &context,
            &backend,
        )
        .unwrap();
        assert_eq!(config.provider, Provider::LmStudio);
        assert_eq!(config.planner_provider, Provider::LmStudio);
        assert_eq!(config.classifier_provider, Provider::LmStudio);
        assert_eq!(config.field_sources.planner_provider, "repl:inherited");
        assert_eq!(backend.client_calls.borrow().len(), 4);
    }

    #[test]
    fn an_explicit_planner_provider_or_classifier_is_preserved_on_provider_switch() {
        let workspace = tempfile::tempdir().unwrap();
        let backend = FakeBackend::ok();
        let context = ReplPackContext::new(workspace.path().to_path_buf(), None);
        let mut config = config_no_preset(
            workspace.path(),
            &[
                "--provider",
                "ollama",
                "--model",
                "m1",
                "--planner-provider",
                "gemini",
                "--planner-model",
                "pinned",
            ],
        );
        let (mut execution, mut planner) = clients();
        handle_command(
            &mut config,
            &mut execution,
            &mut planner,
            "/provider",
            &args(&["lm-studio"]),
            &context,
            &backend,
        )
        .unwrap();
        assert_eq!(config.provider, Provider::LmStudio);
        assert_eq!(config.planner_provider, Provider::Gemini);
        assert_eq!(config.classifier_provider, Provider::Gemini);
        assert_eq!(backend.client_calls.borrow().len(), 1);
        assert_eq!(planner.label(), "orig-planner");
    }

    #[test]
    fn a_client_build_failure_or_invalid_openai_id_changes_nothing() {
        let workspace = tempfile::tempdir().unwrap();
        let context = ReplPackContext::new(workspace.path().to_path_buf(), None);
        let mut config = compat_config(workspace.path());
        let original_provider = config.provider;
        assert!(config.openai_compatible.is_some());
        let (mut execution, mut planner) = clients();
        let mut backend = FakeBackend::ok();
        backend.fail_planner = true;
        let error = handle_command(
            &mut config,
            &mut execution,
            &mut planner,
            "/provider",
            &args(&["ollama"]),
            &context,
            &backend,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("injected client failure"),
            "{error}"
        );
        assert_eq!(config.provider, original_provider);
        assert!(config.openai_compatible.is_some());
        assert_eq!(execution.label(), "orig-executor");
        assert_eq!(planner.label(), "orig-planner");

        let mut strict = config_no_preset(
            workspace.path(),
            &["--provider", "openai", "--model", "gpt-5.6-terra"],
        );
        let (mut strict_execution, mut strict_planner) = clients();
        let strict_backend = FakeBackend::ok();
        assert!(
            handle_command(
                &mut strict,
                &mut strict_execution,
                &mut strict_planner,
                "/model",
                &args(&["gpt-5.6"]),
                &context,
                &strict_backend,
            )
            .is_err()
        );
        assert_eq!(strict.model, "gpt-5.6-terra");
        assert_eq!(strict_execution.label(), "orig-executor");
        assert_eq!(strict_planner.label(), "orig-planner");
        assert!(strict_backend.client_calls.borrow().is_empty());
    }

    #[test]
    fn a_refused_save_keeps_the_session_change_and_reports_it_separately() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let backend = FakeBackend::ok();
        let context = ReplPackContext::new(workspace.path().to_path_buf(), None).with_save_env(
            None,
            true,
            Some(home.path().to_path_buf()),
        );
        let mut config =
            config_no_preset(workspace.path(), &["--provider", "ollama", "--model", "m1"]);
        let (mut execution, mut planner) = clients();
        let outcome = handle_command(
            &mut config,
            &mut execution,
            &mut planner,
            "/model",
            &args(&["m2", "--save"]),
            &context,
            &backend,
        )
        .unwrap();
        let Outcome::Applied(message) = outcome else {
            panic!("expected applied outcome");
        };
        assert!(message.contains("Executor model set to `m2`"), "{message}");
        assert!(message.contains("Not saved:"), "{message}");
        assert!(message.contains("--no-preset"), "{message}");
        assert_eq!(config.model, "m2");
        assert_eq!(config.planner_model, "m2");
        assert_eq!(config.classifier_model, "m2");
        assert!(!home.path().join(".commandagent").exists());
    }

    #[test]
    fn save_updates_the_active_preset_owner_and_reports_the_path() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let dir = workspace.path().join(".commandagent");
        std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let path = dir.join("config.toml");
        let original =
            "default_preset = \"work\"\n\n[preset.work]\nprovider = \"ollama\"\nmodel = \"old\"\n";
        std::fs::write(&path, original).unwrap();
        let backend = FakeBackend::ok();
        let context = ReplPackContext::new(workspace.path().to_path_buf(), None).with_save_env(
            None,
            false,
            Some(home.path().to_path_buf()),
        );
        let mut config = config_no_preset(
            workspace.path(),
            &["--provider", "ollama", "--model", "old"],
        );
        let (mut execution, mut planner) = clients();
        let outcome = handle_command(
            &mut config,
            &mut execution,
            &mut planner,
            "/model",
            &args(&["new", "--save"]),
            &context,
            &backend,
        )
        .unwrap();
        let Outcome::Applied(message) = outcome else {
            panic!("expected applied outcome");
        };
        assert!(message.contains("Saved model = `new`"), "{message}");
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "default_preset = \"work\"\n\n[preset.work]\nprovider = \"ollama\"\nmodel = \"new\"\n"
        );
    }

    #[test]
    fn no_argument_display_probes_only_the_executor_local_provider() {
        let workspace = tempfile::tempdir().unwrap();
        let backend = FakeBackend::ok();
        let config = config_no_preset(workspace.path(), &["--provider", "ollama", "--model", "m1"]);
        let display = describe_current(&config, "/model", &backend);
        assert!(display.contains("executor"), "{display}");
        assert!(display.contains("m1"), "{display}");
        assert!(display.contains("model source: flag"), "{display}");
        assert!(
            display.contains("Available providers: ollama, lm-studio, openai, gemini, anthropic"),
            "{display}"
        );
        {
            let calls = backend.probe_calls.borrow();
            assert_eq!(calls.len(), 1, "{calls:?}");
            assert_eq!(calls[0].0, LocalProbeKind::Ollama);
            assert!(!calls[0].2);
            assert_eq!(calls[0].3, PROBE_DEADLINE);
        }

        let mut backend_with_models = FakeBackend::ok();
        backend_with_models.probe = Detection {
            ollama: Some(vec![detect::ProbedModel {
                id: "candidate-1".to_string(),
                writable: true,
            }]),
            ..Detection::empty()
        };
        let display = describe_current(&config, "/model", &backend_with_models);
        assert!(display.contains("candidate-1"), "{display}");
    }

    #[test]
    fn no_argument_display_does_not_probe_an_openai_compatible_executor() {
        let workspace = tempfile::tempdir().unwrap();
        let backend = FakeBackend::ok();
        let config = compat_config(workspace.path());
        let display = describe_current(&config, "/provider", &backend);
        assert!(display.contains("openai-compatible"), "{display}");
        assert!(display.contains("m1"), "{display}");
        assert!(
            display.contains("Available providers: ollama, lm-studio, openai, gemini, anthropic"),
            "{display}"
        );
        assert!(backend.probe_calls.borrow().is_empty());
    }

    #[test]
    fn switching_to_anthropic_keeps_the_current_model() {
        let workspace = tempfile::tempdir().unwrap();
        let config = config_no_preset(workspace.path(), &["--provider", "ollama", "--model", "m1"]);

        let switched = apply_provider(&config, "anthropic").unwrap();

        assert_eq!(switched.provider, Provider::Anthropic);
        assert_eq!(switched.model, "m1");
    }

    #[test]
    fn switching_to_anthropic_is_refused_with_the_responses_api() {
        let workspace = tempfile::tempdir().unwrap();
        let config = config_no_preset(
            workspace.path(),
            &[
                "--provider",
                "ollama",
                "--model",
                "m1",
                "--api",
                "responses",
            ],
        );

        let error = apply_provider(&config, "anthropic")
            .unwrap_err()
            .to_string();

        assert!(error.contains("Responses API"), "{error}");
        assert_eq!(config.provider, Provider::Ollama);
    }

    #[test]
    fn a_provider_switch_without_save_ignores_think_and_replay_settings() {
        let workspace = tempfile::tempdir().unwrap();
        let backend = FakeBackend::ok();
        let context = ReplPackContext::new(workspace.path().to_path_buf(), None);
        let mut config = config_no_preset(
            workspace.path(),
            &["--provider", "ollama", "--model", "m1", "--think"],
        );
        assert!(config.ollama_think.is_some());
        let (mut execution, mut planner) = clients();
        let outcome = handle_command(
            &mut config,
            &mut execution,
            &mut planner,
            "/provider",
            &args(&["lm-studio"]),
            &context,
            &backend,
        )
        .unwrap();
        assert!(matches!(outcome, Outcome::Applied(_)));
        assert_eq!(config.provider, Provider::LmStudio);
        assert!(config.ollama_think.is_some());

        let mut compat = compat_config(workspace.path());
        compat.field_sources.compatible_reasoning_replay =
            crate::config::compatible_reasoning_replay::Resolved {
                enabled: true,
                source: "preset:replay".to_string(),
            };
        assert!(compat.openai_compatible.is_some());
        let (mut execution, mut planner) = clients();
        let outcome = handle_command(
            &mut compat,
            &mut execution,
            &mut planner,
            "/provider",
            &args(&["ollama"]),
            &context,
            &backend,
        )
        .unwrap();
        assert!(matches!(outcome, Outcome::Applied(_)));
        assert_eq!(compat.provider, Provider::Ollama);
        assert!(compat.openai_compatible.is_none());
    }

    #[test]
    fn rule_two_save_after_switching_from_openai_compatible_writes_the_new_provider() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let backend = FakeBackend::ok();
        let context = ReplPackContext::new(workspace.path().to_path_buf(), None).with_save_env(
            None,
            false,
            Some(home.path().to_path_buf()),
        );
        let mut config = compat_config(workspace.path());
        let (mut execution, mut planner) = clients();
        handle_command(
            &mut config,
            &mut execution,
            &mut planner,
            "/provider",
            &args(&["ollama"]),
            &context,
            &backend,
        )
        .unwrap();
        assert_eq!(config.provider, Provider::Ollama);
        assert!(config.openai_compatible.is_none());
        let outcome = handle_command(
            &mut config,
            &mut execution,
            &mut planner,
            "/model",
            &args(&["m2", "--save"]),
            &context,
            &backend,
        )
        .unwrap();
        let Outcome::Applied(message) = outcome else {
            panic!("expected applied outcome");
        };
        assert!(message.contains("Saved model = `m2`"), "{message}");
        let saved =
            std::fs::read_to_string(home.path().join(".commandagent").join("config.toml")).unwrap();
        assert!(saved.contains("provider = \"ollama\""), "{saved}");
        assert!(saved.contains("model = \"m2\""), "{saved}");
        assert!(!saved.contains("lm-studio"), "{saved}");
        assert!(!saved.contains("openai-compatible"), "{saved}");
    }

    #[test]
    fn save_refusal_heading_separates_a_write_from_a_plain_refusal() {
        let not_saved = save_check::SaveRefusal {
            message: "reason".to_string(),
            wrote: false,
        };
        assert_eq!(save_refusal_line(&not_saved), "Not saved: reason");
        let interrupted = save_check::SaveRefusal {
            message: "reason".to_string(),
            wrote: true,
        };
        assert_eq!(save_refusal_line(&interrupted), "Save interrupted: reason");
    }

    #[test]
    fn model_propagation_covers_automatically_negotiated_inherited_roles() {
        let workspace = tempfile::tempdir().unwrap();
        let mut config = compat_config(workspace.path());
        config.field_sources.model = "commandinfer:negotiated".to_string();
        config.field_sources.planner_model = "commandinfer:negotiated".to_string();
        config.field_sources.classifier_model = "commandinfer:negotiated".to_string();
        assert_eq!(config.model, "m1");
        assert_eq!(config.planner_model, "m1");
        assert_eq!(config.classifier_model, "m1");

        let switched = apply_model(&config, "m2").unwrap();

        assert_eq!(switched.model, "m2");
        assert_eq!(switched.planner_model, "m2");
        assert_eq!(switched.classifier_model, "m2");
        assert_eq!(switched.field_sources.model, "repl");
        assert_eq!(switched.field_sources.planner_model, "repl:inherited");
        assert_eq!(switched.field_sources.classifier_model, "repl:inherited");
    }

    #[test]
    fn model_propagation_keeps_a_preset_pinned_classifier_while_the_planner_extends() {
        let workspace = tempfile::tempdir().unwrap();
        let mut config = compat_config(workspace.path());
        config.field_sources.classifier_model = "preset:ci".to_string();

        let switched = apply_model(&config, "m2").unwrap();

        assert_eq!(switched.model, "m2");
        assert_eq!(switched.planner_model, "m2");
        assert_eq!(switched.classifier_model, "m1");
        assert_eq!(switched.field_sources.classifier_model, "preset:ci");
    }

    #[test]
    fn model_propagation_compares_provider_labels_not_the_shared_transport_enum() {
        let workspace = tempfile::tempdir().unwrap();
        let parsed = crate::provider_cli::parse_from([
            "commandagent",
            "--cwd",
            workspace.path().to_str().unwrap(),
            "--no-preset",
            "--provider",
            "lm-studio",
            "--model",
            "m1",
            "--planner-provider",
            "openai-compatible",
            "--planner-model",
            "m1",
            "--base-url",
            "http://127.0.0.1:9/v1",
        ])
        .unwrap();
        let mut config =
            Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options).unwrap();
        // An inherited planner marker (as when the planner took the executor
        // model) while the planner is pinned to a different compatible provider.
        config.field_sources.planner_model = "default".to_string();
        assert_eq!(config.provider, Provider::LmStudio);
        assert_eq!(config.planner_provider, Provider::LmStudio);
        assert_eq!(config.provider_label(ProviderRole::Executor), "lm-studio");
        assert_eq!(
            config.provider_label(ProviderRole::Planner),
            "openai-compatible"
        );

        let switched = apply_model(&config, "m2").unwrap();

        assert_eq!(switched.model, "m2");
        assert_eq!(switched.planner_model, "m1");
        assert_eq!(switched.classifier_model, "m1");
        assert_eq!(switched.field_sources.planner_model, "default");
        assert_eq!(switched.field_sources.classifier_model, "default:planner");
    }

    #[test]
    fn model_propagation_legacy_markers_follow_after_a_provider_round_trip() {
        let workspace = tempfile::tempdir().unwrap();
        let dir = workspace.path().join(".commandagent");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.toml"),
            "default_preset = \"work\"\n\n[preset.work]\nprovider = \"ollama\"\nplanner_provider = \"ollama\"\nmodel = \"zz-old\"\n",
        )
        .unwrap();
        let config = Config::from_cli(Cli::parse_from([
            "commandagent",
            "--cwd",
            workspace.path().to_str().unwrap(),
            "--state-dir",
            workspace.path().join("state").to_str().unwrap(),
            "--preset",
            "work",
        ]))
        .unwrap();
        assert_eq!(config.field_sources.planner_provider, "preset:work");
        assert_eq!(config.field_sources.planner_model, "default");
        assert_eq!(config.field_sources.classifier_model, "default:planner");

        let executor_lm_studio = apply_provider(&config, "lm-studio").unwrap();
        assert_eq!(
            executor_lm_studio.provider_label(ProviderRole::Executor),
            "lm-studio"
        );
        assert_eq!(
            executor_lm_studio.provider_label(ProviderRole::Planner),
            "ollama"
        );

        let executor_new = apply_model(&executor_lm_studio, "zz-new").unwrap();
        assert_eq!(executor_new.model, "zz-new");
        assert_eq!(executor_new.planner_model, "zz-old");
        assert_eq!(executor_new.classifier_model, "zz-old");
        assert_eq!(executor_new.field_sources.planner_model, "default");

        let executor_ollama = apply_provider(&executor_new, "ollama").unwrap();
        assert_eq!(
            executor_ollama.provider_label(ProviderRole::Executor),
            "ollama"
        );
        assert_eq!(
            executor_ollama.provider_label(ProviderRole::Planner),
            "ollama"
        );

        let final_config = apply_model(&executor_ollama, "zz-exec").unwrap();
        assert_eq!(final_config.model, "zz-exec");
        assert_eq!(final_config.planner_model, "zz-exec");
        assert_eq!(final_config.classifier_model, "zz-exec");
        assert_eq!(final_config.field_sources.planner_model, "repl:inherited");
        assert_eq!(
            final_config.field_sources.classifier_model,
            "repl:inherited"
        );
    }
}
