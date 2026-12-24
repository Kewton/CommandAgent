//! Interactive first-run setup wizard (Issue #1359).
//!
//! `--init` runs the wizard in a terminal; bare `commandagent` in a terminal
//! offers it only when no active `default_preset` and no direct selector were
//! given. Every side effect (probe, output, input, HOME, environment, key
//! presence, store snapshot) arrives through [`Context`] and [`Terminal`] so
//! tests never touch the real user configuration.

pub(crate) mod detect;
pub(crate) mod edit_config;
#[cfg(unix)]
pub(crate) mod secure_fs;
#[cfg(unix)]
mod term;
#[cfg(all(test, unix))]
mod tests;
pub(crate) mod write_config;
pub(crate) mod write_credentials;

use std::fmt;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::cli::Cli;
use crate::config::ProviderCliOptions;
use crate::config::credentials_store::StoreState;

use detect::ProbeEndpoints;

#[derive(Debug)]
pub(crate) struct WizardExit {
    pub code: i32,
}

impl fmt::Display for WizardExit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "setup interrupted (exit {})", self.code)
    }
}

impl std::error::Error for WizardExit {}

pub(crate) const TTY_REQUIRED_MESSAGE: &str =
    "`--init` requires an interactive terminal; use `--init-config` or run it in a terminal";

#[cfg(unix)]
type CreateOps = secure_fs::CreateOps;
#[cfg(not(unix))]
type CreateOps = ();

fn default_create_ops() -> CreateOps {
    #[cfg(unix)]
    {
        CreateOps::default()
    }
    #[cfg(not(unix))]
    {
        ()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WizardDisposition {
    ContinueRepl,
    Exit,
}

pub(crate) enum LineOutcome {
    Line(Vec<u8>),
    Eof,
}

pub(crate) enum SecretRead {
    Value(write_credentials::SecretInput),
    Skipped,
    Unavailable,
    TooLong,
}

pub(crate) trait Terminal {
    fn stdin_is_tty(&self) -> bool;
    fn stdout_is_tty(&self) -> bool;
    fn print_line(&mut self, text: &str);
    fn print_err_line(&mut self, text: &str);
    fn read_line(&mut self, prompt: &str) -> LineOutcome;
    fn read_secret(&mut self, prompt: &str) -> Result<SecretRead, WizardExit>;
}

pub(crate) struct SystemTerminal;

impl Terminal for SystemTerminal {
    fn stdin_is_tty(&self) -> bool {
        std::io::stdin().is_terminal()
    }

    fn stdout_is_tty(&self) -> bool {
        std::io::stdout().is_terminal()
    }

    fn print_line(&mut self, text: &str) {
        println!("{text}");
    }

    fn print_err_line(&mut self, text: &str) {
        eprintln!("{text}");
    }

    fn read_line(&mut self, prompt: &str) -> LineOutcome {
        print!("{prompt}");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        match std::io::stdin().read_line(&mut line) {
            Ok(0) | Err(_) => LineOutcome::Eof,
            Ok(_) => {
                let line = line.trim_end_matches('\n').trim_end_matches('\r');
                LineOutcome::Line(line.as_bytes().to_vec())
            }
        }
    }

    fn read_secret(&mut self, prompt: &str) -> Result<SecretRead, WizardExit> {
        #[cfg(unix)]
        {
            let mut ops = term::SystemOps::new();
            let result = term::read_hidden_line(&mut ops, 0, prompt);
            if !matches!(&result, Ok(term::HiddenOutcome::Unavailable)) {
                println!();
            }
            match result? {
                term::HiddenOutcome::Line(secret) => {
                    if secret.is_empty() {
                        Ok(SecretRead::Skipped)
                    } else {
                        Ok(SecretRead::Value(secret))
                    }
                }
                term::HiddenOutcome::TooLong => Ok(SecretRead::TooLong),
                term::HiddenOutcome::Unavailable => Ok(SecretRead::Unavailable),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = prompt;
            Ok(SecretRead::Unavailable)
        }
    }
}

pub(crate) struct Context<'a> {
    pub(crate) home: Option<&'a Path>,
    pub(crate) workspace_root: &'a Path,
    pub(crate) env: &'a dyn detect::EnvLookup,
    pub(crate) offline: bool,
    pub(crate) probe_blocked: bool,
    pub(crate) probe_runner: &'a dyn Fn(&ProbeEndpoints, Duration) -> detect::Detection,
    pub(crate) key_present: &'a dyn Fn(&str) -> bool,
    pub(crate) credentials_snapshot: &'a dyn Fn() -> StoreState,
    pub(crate) create_ops: CreateOps,
    pub(crate) probe_deadline: Duration,
    pub(crate) ollama_host: Option<&'a str>,
    pub(crate) lm_studio_host: Option<&'a str>,
}

fn bare_trigger_allowed(cli: &Cli, provider_options: &ProviderCliOptions) -> bool {
    if cli.extensions
        || cli.packs
        || cli.pack_verify.is_some()
        || cli.pack_pin.is_some()
        || cli.workflow.is_some()
        || cli.prompt.is_some()
        || cli.plan_steps
        || cli.plan_run
        || cli.run_plan.is_some()
        || cli.ultra_plan
        || cli.ultra_plan_run
        || cli.run_ultra_plan.is_some()
        || cli.validate_plan.is_some()
        || cli.setup_interaction_probe
        || cli.runs.is_some()
        || cli.ux_demo
        || cli.model_probe
        || cli.doctor
        || cli.operator_check
        || cli.completions.is_some()
        || cli.generate_man
        || cli.init_config
        || cli.validate_manifest.is_some()
        || cli.init_profile.is_some()
        || cli.init
    {
        return false;
    }
    if cli.trailing_goal().is_some() {
        return false;
    }
    if cli.model.is_some()
        || cli.provider.is_some()
        || cli.planner_model.is_some()
        || cli.planner_provider.is_some()
        || cli.preset.is_some()
        || cli.no_preset
        || provider_options.base_url.is_some()
        || provider_options.api_key_env.is_some()
    {
        return false;
    }
    true
}

/// Decide whether bare `commandagent` should offer the wizard. `None` means
/// no prompt: non-TTY, a selector was supplied, the workspace root cannot be
/// canonicalized, or the config could not be resolved cleanly.
pub(crate) fn bare_prompt_decision(
    cli: &Cli,
    provider_options: &ProviderCliOptions,
    stdin_tty: bool,
    stdout_tty: bool,
    resolve_root: &dyn Fn() -> Option<PathBuf>,
    preset_check: &dyn Fn(&Path) -> anyhow::Result<Option<String>>,
) -> Option<PathBuf> {
    if !(stdin_tty && stdout_tty && bare_trigger_allowed(cli, provider_options)) {
        return None;
    }
    let root = resolve_root()?;
    match preset_check(&root) {
        Ok(None) => Some(root),
        Ok(Some(_)) | Err(_) => None,
    }
}

fn process_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn probe_is_blocked() -> bool {
    crate::structured_budget::entry::selected()
        || crate::structured_budget::entry::refuse_a_control_the_start_takes().is_err()
}

fn probe_runner(endpoints: &ProbeEndpoints, deadline: Duration) -> detect::Detection {
    detect::probe(endpoints, deadline)
}

fn key_present(name: &str) -> bool {
    crate::startup_credentials::is_present(name)
}

fn credentials_snapshot() -> StoreState {
    crate::config::credentials_store::snapshot().clone()
}

fn resolve_workspace_root(cli: &Cli) -> anyhow::Result<PathBuf> {
    let root = match cli.cwd.clone() {
        Some(path) => path,
        None => std::env::current_dir()
            .map_err(|error| crate::cli_argument_error(anyhow::anyhow!("{error}")))?,
    };
    root.canonicalize().map_err(|error| {
        crate::cli_argument_error(anyhow::anyhow!(
            "failed to canonicalize workspace root: {error}"
        ))
    })
}

pub(crate) fn run_explicit_init(
    cli: &Cli,
    provider_options: &ProviderCliOptions,
) -> anyhow::Result<bool> {
    let workspace_root = resolve_workspace_root(cli)?;
    let home = process_home();
    let env = detect::ProcessEnv;
    let ctx = Context {
        home: home.as_deref(),
        workspace_root: &workspace_root,
        env: &env,
        offline: cli.offline,
        probe_blocked: probe_is_blocked(),
        probe_runner: &probe_runner,
        key_present: &key_present,
        credentials_snapshot: &credentials_snapshot,
        create_ops: default_create_ops(),
        probe_deadline: detect::PROBE_DEADLINE,
        ollama_host: cli.ollama_host.as_deref(),
        lm_studio_host: Some(&cli.lm_studio_host),
    };
    let mut terminal = SystemTerminal;
    run_explicit_init_with(&mut terminal, &ctx, cli, provider_options)
}

pub(crate) fn run_explicit_init_with(
    terminal: &mut dyn Terminal,
    ctx: &Context,
    _cli: &Cli,
    _provider_options: &ProviderCliOptions,
) -> anyhow::Result<bool> {
    if !(terminal.stdin_is_tty() && terminal.stdout_is_tty()) {
        return Err(crate::cli_argument_error(anyhow::anyhow!(
            TTY_REQUIRED_MESSAGE
        )));
    }
    let disposition = run_wizard(terminal, ctx, Invocation::Explicit)?;
    Ok(disposition == WizardDisposition::Exit)
}

pub(crate) fn run_bare_prompt(
    cli: &Cli,
    provider_options: &ProviderCliOptions,
) -> anyhow::Result<bool> {
    let mut terminal = SystemTerminal;
    if !(terminal.stdin_is_tty() && terminal.stdout_is_tty()) {
        return Ok(false);
    }
    if !bare_trigger_allowed(cli, provider_options) {
        return Ok(false);
    }
    let Some(workspace_root) = bare_workspace_root(cli) else {
        return Ok(false);
    };
    let home = process_home();
    let env = detect::ProcessEnv;
    let ctx = Context {
        home: home.as_deref(),
        workspace_root: &workspace_root,
        env: &env,
        offline: cli.offline,
        probe_blocked: probe_is_blocked(),
        probe_runner: &probe_runner,
        key_present: &key_present,
        credentials_snapshot: &credentials_snapshot,
        create_ops: default_create_ops(),
        probe_deadline: detect::PROBE_DEADLINE,
        ollama_host: cli.ollama_host.as_deref(),
        lm_studio_host: Some(&cli.lm_studio_host),
    };
    run_bare_prompt_with(&mut terminal, &ctx, cli, provider_options, &|root| {
        crate::config::default_preset::resolve_effective_preset_name(root, None, false)
    })
}

fn bare_workspace_root(cli: &Cli) -> Option<PathBuf> {
    let root = match cli.cwd.clone() {
        Some(path) => path,
        None => std::env::current_dir().ok()?,
    };
    root.canonicalize().ok()
}

pub(crate) fn run_bare_prompt_with(
    terminal: &mut dyn Terminal,
    ctx: &Context,
    cli: &Cli,
    provider_options: &ProviderCliOptions,
    preset_check: &dyn Fn(&Path) -> anyhow::Result<Option<String>>,
) -> anyhow::Result<bool> {
    let Some(root) = bare_prompt_decision(
        cli,
        provider_options,
        terminal.stdin_is_tty(),
        terminal.stdout_is_tty(),
        &|| Some(ctx.workspace_root.to_path_buf()),
        preset_check,
    ) else {
        return Ok(false);
    };
    let _ = root;
    let prompt = "設定を始めますか [Y/n] ";
    match terminal.read_line(prompt) {
        LineOutcome::Line(line) if answer_is_yes(&line) => {}
        LineOutcome::Line(_) | LineOutcome::Eof => return Ok(false),
    }
    let disposition = run_wizard(terminal, ctx, Invocation::Bare)?;
    Ok(disposition == WizardDisposition::Exit)
}

fn answer_is_yes(line: &[u8]) -> bool {
    let text = std::str::from_utf8(line).unwrap_or("").trim();
    text.is_empty()
        || text.eq_ignore_ascii_case("y")
        || text.eq_ignore_ascii_case("yes")
        || text == "はい"
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Invocation {
    Explicit,
    Bare,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LocalKind {
    Ollama,
    LmStudio,
    CommandInfer,
    Vllm,
}

impl LocalKind {
    fn display_name(self) -> &'static str {
        match self {
            Self::Ollama => "Ollama",
            Self::LmStudio => "LM Studio",
            Self::CommandInfer => "CommandInfer",
            Self::Vllm => "vLLM",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RemoteKind {
    OpenAi,
    Gemini,
    Anthropic,
}

impl RemoteKind {
    fn key_name(self) -> &'static str {
        match self {
            Self::OpenAi => "OPENAI_API_KEY",
            Self::Gemini => "GEMINI_API_KEY",
            Self::Anthropic => "ANTHROPIC_API_KEY",
        }
    }

    /// Anthropic has no built-in default model, so the wizard asks for one.
    fn default_model(self) -> Option<&'static str> {
        match self {
            Self::OpenAi => Some("gpt-5.6-terra"),
            Self::Gemini => Some("gemini-3.5-flash"),
            Self::Anthropic => None,
        }
    }

    fn provider(self) -> write_config::PresetProvider {
        match self {
            Self::OpenAi => write_config::PresetProvider::OpenAi,
            Self::Gemini => write_config::PresetProvider::Gemini,
            Self::Anthropic => write_config::PresetProvider::Anthropic,
        }
    }
}

enum Choice {
    Local {
        kind: LocalKind,
        models: Vec<detect::ProbedModel>,
    },
    Remote(RemoteKind),
}

fn build_choices(detection: &detect::Detection, offline: bool) -> Vec<Choice> {
    let mut choices = Vec::new();
    if let Some(models) = detection.ollama.as_ref() {
        choices.push(Choice::Local {
            kind: LocalKind::Ollama,
            models: models.clone(),
        });
    }
    if let Some(models) = detection.lm_studio.as_ref() {
        choices.push(Choice::Local {
            kind: LocalKind::LmStudio,
            models: models.clone(),
        });
    }
    if let Some(models) = detection.commandinfer.as_ref() {
        choices.push(Choice::Local {
            kind: LocalKind::CommandInfer,
            models: models.clone(),
        });
    }
    if let Some(models) = detection.vllm.as_ref() {
        choices.push(Choice::Local {
            kind: LocalKind::Vllm,
            models: models.clone(),
        });
    }
    if !offline {
        choices.push(Choice::Remote(RemoteKind::OpenAi));
        choices.push(Choice::Remote(RemoteKind::Gemini));
        choices.push(Choice::Remote(RemoteKind::Anthropic));
    }
    choices
}

fn describe_choice(choice: &Choice) -> String {
    match choice {
        Choice::Local { kind, models } => {
            if models.is_empty() {
                kind.display_name().to_string()
            } else {
                let names = models
                    .iter()
                    .map(detect::ProbedModel::display)
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("{} ({names})", kind.display_name())
            }
        }
        Choice::Remote(remote) => match remote {
            RemoteKind::OpenAi => "OpenAI (remote)".to_string(),
            RemoteKind::Gemini => "Gemini (remote)".to_string(),
            RemoteKind::Anthropic => "Anthropic (remote)".to_string(),
        },
    }
}

fn print_shortest_guidance(terminal: &mut dyn Terminal, offline: bool) {
    terminal.print_line("- Install Ollama and pull a model, then run `commandagent --init` again.");
    if !offline {
        terminal.print_line(
            "- Configure an API key for OpenAI, Gemini, or Anthropic in ~/.commandagent/credentials.env or your shell environment.",
        );
    }
    terminal.print_line("- Try the offline demo: `commandagent --ux-demo`");
}

fn print_manual_key_steps(
    terminal: &mut dyn Terminal,
    key_name: &str,
    home: Option<&Path>,
    include_editor: bool,
) {
    let path_text = home
        .map(|home| {
            write_credentials::credentials_path(home)
                .display()
                .to_string()
        })
        .unwrap_or_else(|| "~/.commandagent/credentials.env".to_string());
    terminal.print_line("To add the key manually:");
    if include_editor {
        terminal.print_line(&format!("  $EDITOR {path_text}"));
        terminal.print_line(&format!("  add the line: {key_name}=<your key>"));
        terminal.print_line("  keep the file mode at 0600");
        terminal.print_line("or, in your shell:");
    } else {
        terminal.print_line("Set it in your shell environment:");
    }
    terminal.print_line(&format!("  export {key_name}=<your key>"));
}

fn selection_prompt(choices: &[Choice]) -> String {
    format!("Select a provider [1-{}] (Enter = 1): ", choices.len())
}

fn choose_provider(
    terminal: &mut dyn Terminal,
    choices: &[Choice],
) -> Result<Option<usize>, WizardExit> {
    loop {
        let line = match terminal.read_line(&selection_prompt(choices)) {
            LineOutcome::Line(line) => line,
            LineOutcome::Eof => return Ok(None),
        };
        let text = std::str::from_utf8(&line).unwrap_or("").trim();
        if text.is_empty() {
            return Ok(Some(0));
        }
        if let Ok(index) = text.parse::<usize>()
            && index >= 1
            && index <= choices.len()
        {
            return Ok(Some(index - 1));
        }
        terminal.print_line("Enter one of the numbers in the list.");
    }
}

fn remote_model_valid(remote: RemoteKind, model: &str) -> bool {
    if !detect::model_id_writable(model) {
        return false;
    }
    match remote {
        RemoteKind::OpenAi => crate::openai_model::validate_strict_id(model, "executor").is_ok(),
        RemoteKind::Gemini | RemoteKind::Anthropic => true,
    }
}

fn prompt_remote_model(
    terminal: &mut dyn Terminal,
    remote: RemoteKind,
) -> Result<Option<String>, WizardExit> {
    let default = remote.default_model();
    loop {
        let prompt = match default {
            Some(default) => format!("Model [{default}]: "),
            None => "Model: ".to_string(),
        };
        let line = match terminal.read_line(&prompt) {
            LineOutcome::Line(line) => line,
            LineOutcome::Eof => return Ok(None),
        };
        let text = std::str::from_utf8(&line).unwrap_or("").trim();
        let candidate = match default {
            Some(default) if text.is_empty() => default,
            // An Anthropic model has no default, so an empty answer is asked again.
            None if text.is_empty() => {
                terminal.print_line("Enter a model ID.");
                continue;
            }
            _ => text,
        };
        if remote_model_valid(remote, candidate) {
            return Ok(Some(candidate.to_string()));
        }
        terminal.print_line("Enter a valid model ID (letters, digits, and . _ : / @ + - only).");
    }
}

fn commandinfer_summary(models: &[detect::ProbedModel], detection: &detect::Detection) -> String {
    let model = models
        .iter()
        .find(|model| model.writable)
        .map(detect::ProbedModel::display)
        .unwrap_or_else(|| "<none>".to_string());
    let host = detection
        .commandinfer_base
        .as_deref()
        .and_then(detect::url_from_base)
        .map(|url| {
            if detect::is_loopback(&url) {
                "loopback"
            } else {
                "remote"
            }
        })
        .unwrap_or("remote");
    let max_model_len = detection.commandinfer_max_model_len;
    let (budget, _, _) = crate::config::commandinfer::safe_context_budget(max_model_len);
    let max_detail = max_model_len
        .map(|value| format!("max_model_len={value}"))
        .unwrap_or_else(|| "max_model_len=not reported".to_string());
    format!(
        "CommandInfer detected ({host} host): model={model}; safe context_budget={budget} ({max_detail})"
    )
}

fn local_draft(
    kind: LocalKind,
    models: &[detect::ProbedModel],
    detection: &detect::Detection,
) -> Option<(write_config::PresetDraft, Option<String>)> {
    let model = models.iter().find(|model| model.writable)?.id.clone();
    let (provider, base_url) = match kind {
        LocalKind::Ollama => (write_config::PresetProvider::Ollama, None),
        LocalKind::LmStudio => {
            let base = detection
                .lm_studio_base
                .as_deref()
                .unwrap_or("http://localhost:1234");
            if base == "http://localhost:1234" {
                (write_config::PresetProvider::LmStudio, None)
            } else {
                (
                    write_config::PresetProvider::OpenAiCompatible,
                    Some(base.to_string()),
                )
            }
        }
        LocalKind::CommandInfer => (
            write_config::PresetProvider::OpenAiCompatible,
            detection.commandinfer_base.clone(),
        ),
        LocalKind::Vllm => (
            write_config::PresetProvider::OpenAiCompatible,
            detection.vllm_base.clone(),
        ),
    };
    let ollama_host = match kind {
        LocalKind::Ollama => {
            crate::config::ollama_host::non_default(detection.ollama_base.as_deref())
        }
        _ => None,
    };
    if provider == write_config::PresetProvider::OpenAiCompatible && base_url.is_none() {
        return None;
    }
    Some((
        write_config::PresetDraft {
            provider,
            base_url,
            model,
        },
        ollama_host,
    ))
}

enum KeyFlow {
    Present,
    Saved,
    Manual,
}

fn key_is_configured(ctx: &Context, name: &str) -> bool {
    if (ctx.key_present)(name) {
        return true;
    }
    match (ctx.credentials_snapshot)() {
        StoreState::Loaded(store) => {
            crate::config::credentials_store::resolve(&store, name).is_some()
        }
        _ => false,
    }
}

fn handle_remote_key(
    terminal: &mut dyn Terminal,
    ctx: &Context,
    remote: RemoteKind,
) -> anyhow::Result<KeyFlow> {
    let key_name = remote.key_name();
    if ctx.home.is_none() && (ctx.key_present)(key_name) {
        return Ok(KeyFlow::Present);
    }
    let home = match ctx.home {
        Some(home) if !home.as_os_str().is_empty() && home.is_absolute() => home,
        Some(home) => {
            return Err(anyhow::anyhow!(
                "{}: base directory must be an absolute path",
                home.display()
            ));
        }
        None => {
            return Err(anyhow::anyhow!(
                "saving a credential requires HOME to be set"
            ));
        }
    };
    let existing = write_credentials::credentials_state(home)?;
    if (ctx.key_present)(key_name) {
        return Ok(KeyFlow::Present);
    }
    let state = (ctx.credentials_snapshot)();
    if let StoreState::Loaded(store) = &state
        && crate::config::credentials_store::resolve(store, key_name).is_some()
    {
        return Ok(KeyFlow::Present);
    }
    let path_text = write_credentials::credentials_path(home)
        .display()
        .to_string();
    if existing {
        match state {
            StoreState::Refused(refusal) => {
                terminal.print_err_line(&refusal.to_string());
                print_manual_key_steps(terminal, key_name, Some(home), false);
            }
            StoreState::Ignored(reason) => {
                terminal.print_err_line(&format!("{path_text}: {reason}"));
                print_manual_key_steps(terminal, key_name, Some(home), false);
            }
            StoreState::Loaded(_) | StoreState::Absent => {
                print_manual_key_steps(terminal, key_name, Some(home), true);
            }
        }
        return Ok(KeyFlow::Manual);
    }
    match state {
        StoreState::Refused(refusal) => {
            terminal.print_err_line(&refusal.to_string());
            print_manual_key_steps(terminal, key_name, Some(home), false);
            return Ok(KeyFlow::Manual);
        }
        StoreState::Ignored(reason) => {
            terminal.print_err_line(&format!("{path_text}: {reason}"));
            print_manual_key_steps(terminal, key_name, Some(home), false);
            return Ok(KeyFlow::Manual);
        }
        StoreState::Loaded(_) => {
            print_manual_key_steps(terminal, key_name, Some(home), false);
            return Ok(KeyFlow::Manual);
        }
        StoreState::Absent => {}
    }
    let path = write_credentials::credentials_path(home);
    let prompt = format!(
        "Save {key_name} to {}? Enter a key, or press Enter to skip: ",
        path.display()
    );
    let outcome = terminal.read_secret(&prompt)?;
    match outcome {
        SecretRead::Value(secret) => {
            let Some(text) = secret.as_str() else {
                terminal.print_line("the entered value is not valid UTF-8");
                print_manual_key_steps(terminal, key_name, Some(home), false);
                return Ok(KeyFlow::Manual);
            };
            if let Err(refusal) = write_credentials::validate_credential_value(key_name, text) {
                terminal.print_line(refusal.message());
                print_manual_key_steps(terminal, key_name, Some(home), false);
                return Ok(KeyFlow::Manual);
            }
            let outcome =
                write_credentials::write_credentials(home, key_name, &secret, &ctx.create_ops)?;
            match outcome {
                write_credentials::CredentialsOutcome::Written(saved) => {
                    terminal.print_line(&format!(
                        "Saved {key_name} to {}. Run `commandagent` again.",
                        saved.display()
                    ));
                    Ok(KeyFlow::Saved)
                }
                write_credentials::CredentialsOutcome::Existing(_) => {
                    print_manual_key_steps(terminal, key_name, Some(home), true);
                    Ok(KeyFlow::Manual)
                }
                write_credentials::CredentialsOutcome::Unsupported(_) => {
                    print_manual_key_steps(terminal, key_name, Some(home), false);
                    Ok(KeyFlow::Manual)
                }
            }
        }
        SecretRead::Skipped | SecretRead::Unavailable => {
            print_manual_key_steps(terminal, key_name, Some(home), false);
            Ok(KeyFlow::Manual)
        }
        SecretRead::TooLong => {
            terminal.print_line("the entered value is too long for an API key");
            print_manual_key_steps(terminal, key_name, Some(home), false);
            Ok(KeyFlow::Manual)
        }
    }
}

fn choose_config_base(ctx: &Context) -> anyhow::Result<PathBuf> {
    if write_config::config_state(ctx.workspace_root)? == write_config::ConfigTargetState::Existing
    {
        return Ok(ctx.workspace_root.to_path_buf());
    }
    match ctx.home {
        Some(home) => {
            let _ = write_config::config_state(home)?;
            Ok(home.to_path_buf())
        }
        None => Ok(ctx.workspace_root.to_path_buf()),
    }
}

fn wizard_endpoints(ctx: &Context) -> anyhow::Result<ProbeEndpoints> {
    let mut endpoints = ProbeEndpoints::from_env(ctx.env, ctx.offline);
    endpoints.commandinfer =
        detect::validated_env_url(ctx.env, crate::config::commandinfer::BASE_URL_ENV)
            .map_err(|message| crate::cli_argument_error(anyhow::anyhow!(message)))?;
    if let Some(host) = ctx.ollama_host {
        endpoints.ollama = detect::url_from_base(host).ok_or_else(|| {
            crate::cli_argument_error(anyhow::anyhow!(
                "--ollama-host is not a valid http(s) base URL"
            ))
        })?;
    }
    if let Some(host) = ctx.lm_studio_host {
        endpoints.lm_studio = detect::url_from_base(host).ok_or_else(|| {
            crate::cli_argument_error(anyhow::anyhow!(
                "--lm-studio-host is not a valid http(s) base URL"
            ))
        })?;
    }
    Ok(endpoints)
}

enum ConfigResult {
    Written,
    Stopped,
}

fn apply_commandinfer_config(
    terminal: &mut dyn Terminal,
    ctx: &Context,
    base: &Path,
    model: &str,
    context_budget: Option<usize>,
) -> anyhow::Result<ConfigResult> {
    let outcome =
        write_config::write_commandinfer_config(base, model, context_budget, &ctx.create_ops)?;
    match outcome {
        write_config::ConfigOutcome::Written(path) => {
            terminal.print_line(&format!("Created config at {}.", path.display()));
            Ok(ConfigResult::Written)
        }
        write_config::ConfigOutcome::Existing { path, fragment } => {
            terminal.print_line(&format!(
                "{} already exists; add this fragment manually:",
                path.display()
            ));
            terminal.print_line(&fragment);
            Ok(ConfigResult::Stopped)
        }
        write_config::ConfigOutcome::Unsupported(path) => {
            terminal.print_line(&format!(
                "Could not write {} on this platform; add this fragment manually:",
                path.display()
            ));
            if let Some(fragment) =
                write_config::commandinfer_preset_toml("default", model, context_budget)
            {
                terminal.print_line(&fragment);
            }
            Ok(ConfigResult::Stopped)
        }
    }
}

fn apply_config(
    terminal: &mut dyn Terminal,
    ctx: &Context,
    base: &Path,
    draft: &write_config::PresetDraft,
    ollama_host: Option<&str>,
) -> anyhow::Result<ConfigResult> {
    let outcome =
        write_config::write_config_with_ollama_host(base, draft, ollama_host, &ctx.create_ops)?;
    match outcome {
        write_config::ConfigOutcome::Written(path) => {
            terminal.print_line(&format!("Created config at {}.", path.display()));
            Ok(ConfigResult::Written)
        }
        write_config::ConfigOutcome::Existing { path, fragment } => {
            terminal.print_line(&format!(
                "{} already exists; add this fragment manually:",
                path.display()
            ));
            terminal.print_line(&fragment);
            Ok(ConfigResult::Stopped)
        }
        write_config::ConfigOutcome::Unsupported(path) => {
            terminal.print_line(&format!(
                "Could not write {} on this platform; add this fragment manually:",
                path.display()
            ));
            if let Some(fragment) =
                write_config::preset_toml_with_ollama_host("default", draft, ollama_host)
            {
                terminal.print_line(&fragment);
            }
            Ok(ConfigResult::Stopped)
        }
    }
}

fn run_wizard(
    terminal: &mut dyn Terminal,
    ctx: &Context,
    _invocation: Invocation,
) -> anyhow::Result<WizardDisposition> {
    let endpoints = wizard_endpoints(ctx)?;
    if ctx.probe_blocked {
        print_shortest_guidance(terminal, ctx.offline);
        return Ok(WizardDisposition::Exit);
    }
    let detection = (ctx.probe_runner)(&endpoints, ctx.probe_deadline);
    let choices = build_choices(&detection, ctx.offline);
    let any_local = detection.ollama.is_some()
        || detection.lm_studio.is_some()
        || detection.commandinfer.is_some()
        || detection.vllm.is_some();
    if !any_local {
        terminal.print_line("No local provider was detected.");
    }
    if detection.kev_reachable {
        terminal
            .print_line("CommandKev is reachable on loopback (informational only; not enabled).");
    }
    if !ctx.offline {
        for name in ["OPENAI_API_KEY", "GEMINI_API_KEY", "ANTHROPIC_API_KEY"] {
            let state = if key_is_configured(ctx, name) {
                "configured"
            } else {
                "not configured"
            };
            terminal.print_line(&format!("{name}: {state}"));
        }
    }
    if choices.is_empty() {
        print_shortest_guidance(terminal, ctx.offline);
        return Ok(WizardDisposition::Exit);
    }
    for (index, choice) in choices.iter().enumerate() {
        terminal.print_line(&format!("{}) {}", index + 1, describe_choice(choice)));
    }
    let Some(selected) = choose_provider(terminal, &choices)? else {
        print_shortest_guidance(terminal, ctx.offline);
        return Ok(WizardDisposition::Exit);
    };
    let base = choose_config_base(ctx)?;
    match &choices[selected] {
        Choice::Local { kind, models } => {
            let commandinfer_from_env = *kind == LocalKind::CommandInfer
                && detect::validated_env_url(ctx.env, crate::config::commandinfer::BASE_URL_ENV)
                    .ok()
                    .flatten()
                    .is_some();
            if commandinfer_from_env {
                let Some(model) = models
                    .iter()
                    .find(|model| model.writable)
                    .map(detect::ProbedModel::display)
                else {
                    terminal.print_line("No usable model ID was detected for that provider.");
                    print_shortest_guidance(terminal, ctx.offline);
                    return Ok(WizardDisposition::Exit);
                };
                terminal.print_line(&commandinfer_summary(models, &detection));
                let (budget, clamped, _) = crate::config::commandinfer::safe_context_budget(
                    detection.commandinfer_max_model_len,
                );
                let config = apply_commandinfer_config(
                    terminal,
                    ctx,
                    &base,
                    &model,
                    clamped.then_some(budget),
                )?;
                return Ok(match config {
                    ConfigResult::Written => WizardDisposition::ContinueRepl,
                    ConfigResult::Stopped => WizardDisposition::Exit,
                });
            }
            let Some((draft, ollama_host)) = local_draft(*kind, models, &detection) else {
                terminal.print_line("No usable model ID was detected for that provider.");
                print_shortest_guidance(terminal, ctx.offline);
                return Ok(WizardDisposition::Exit);
            };
            if *kind == LocalKind::CommandInfer {
                terminal.print_line(&commandinfer_summary(models, &detection));
            }
            let config = apply_config(terminal, ctx, &base, &draft, ollama_host.as_deref())?;
            Ok(match config {
                ConfigResult::Written => WizardDisposition::ContinueRepl,
                ConfigResult::Stopped => WizardDisposition::Exit,
            })
        }
        Choice::Remote(remote) => {
            let Some(model) = prompt_remote_model(terminal, *remote)? else {
                print_shortest_guidance(terminal, ctx.offline);
                return Ok(WizardDisposition::Exit);
            };
            let draft = write_config::PresetDraft {
                provider: remote.provider(),
                base_url: None,
                model,
            };
            let key_flow = handle_remote_key(terminal, ctx, *remote)?;
            let config = apply_config(terminal, ctx, &base, &draft, None)?;
            Ok(match (config, key_flow) {
                (ConfigResult::Stopped, _) => WizardDisposition::Exit,
                (ConfigResult::Written, KeyFlow::Present) => WizardDisposition::ContinueRepl,
                (ConfigResult::Written, KeyFlow::Saved | KeyFlow::Manual) => {
                    WizardDisposition::Exit
                }
            })
        }
    }
}

#[cfg(all(test, unix))]
mod issue1516_tests {
    use std::collections::VecDeque;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use clap::Parser;

    use super::*;
    use crate::config::credentials_store::StoreState;

    struct MapEnv(Vec<(String, String)>);

    impl detect::EnvLookup for MapEnv {
        fn get(&self, name: &str) -> Option<String> {
            self.0
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        }
    }

    struct TtyLines {
        lines: VecDeque<String>,
        out: String,
    }

    impl TtyLines {
        fn new(lines: &[&str]) -> Self {
            Self {
                lines: lines.iter().map(|line| line.to_string()).collect(),
                out: String::new(),
            }
        }
    }

    impl Terminal for TtyLines {
        fn stdin_is_tty(&self) -> bool {
            true
        }

        fn stdout_is_tty(&self) -> bool {
            true
        }

        fn print_line(&mut self, text: &str) {
            self.out.push_str(text);
            self.out.push('\n');
        }

        fn print_err_line(&mut self, text: &str) {
            self.out.push_str(text);
            self.out.push('\n');
        }

        fn read_line(&mut self, prompt: &str) -> LineOutcome {
            self.out.push_str(prompt);
            match self.lines.pop_front() {
                Some(line) => LineOutcome::Line(line.into_bytes()),
                None => LineOutcome::Eof,
            }
        }

        fn read_secret(&mut self, _prompt: &str) -> Result<SecretRead, WizardExit> {
            Ok(SecretRead::Skipped)
        }
    }

    fn serve_models(body: String) -> (String, Arc<AtomicBool>, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
        let port = listener.local_addr().expect("mock address").port();
        listener.set_nonblocking(true).expect("nonblocking mock");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let handle = std::thread::spawn(move || {
            while !stop_thread.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
                        let mut buffer = [0_u8; 4096];
                        let _ = stream.read(&mut buffer);
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(response.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        (format!("http://127.0.0.1:{port}"), stop, handle)
    }

    fn parse_cli() -> (Cli, ProviderCliOptions) {
        let parsed = crate::provider_cli::parse_from(["commandagent"]).expect("parse CLI");
        (parsed.cli, parsed.provider_options)
    }

    #[test]
    fn explicit_init_from_environment_reports_negotiated_model_and_safe_budget() {
        let body = serde_json::json!({
            "object": "list",
            "data": [{ "id": "ci-model", "max_model_len": 8192 }]
        })
        .to_string();
        let (base, stop, handle) = serve_models(body);
        let home = tempfile::tempdir().expect("home");
        let workspace = tempfile::tempdir().expect("workspace");
        let env = MapEnv(vec![(
            crate::config::commandinfer::BASE_URL_ENV.to_string(),
            base.clone(),
        )]);
        let ctx = Context {
            home: Some(home.path()),
            workspace_root: workspace.path(),
            env: &env,
            offline: false,
            probe_blocked: false,
            probe_runner: &probe_runner,
            key_present: &|_| false,
            credentials_snapshot: &|| StoreState::Absent,
            create_ops: default_create_ops(),
            probe_deadline: Duration::from_secs(3),
            ollama_host: Some("http://127.0.0.1:1"),
            lm_studio_host: Some("http://127.0.0.1:1"),
        };
        let (cli, provider_options) = parse_cli();
        let mut terminal = TtyLines::new(&[""]);
        let exit = run_explicit_init_with(&mut terminal, &ctx, &cli, &provider_options)
            .expect("wizard runs");
        stop.store(true, Ordering::SeqCst);
        let _ = handle.join();
        assert!(!exit);
        assert!(
            terminal.out.contains(
                "CommandInfer detected (loopback host): model=ci-model; safe context_budget=6144"
            ),
            "{}",
            terminal.out
        );
        assert!(!terminal.out.contains("127.0.0.1"), "{}", terminal.out);
        let text = std::fs::read_to_string(home.path().join(".commandagent/config.toml"))
            .expect("config text");
        assert!(text.contains("provider = \"commandinfer\""), "{text}");
        assert!(
            text.contains("base_url = \"${COMMANDINFER_BASE_URL}\""),
            "{text}"
        );
        assert!(text.contains("model = \"ci-model\""), "{text}");
        assert!(text.contains("context_budget = 6144"), "{text}");
        assert!(!text.contains(&base), "config wrote the URL value: {text}");
    }

    #[test]
    fn explicit_init_commandinfer_preset_never_overwrites_existing_config() {
        let body = serde_json::json!({
            "object": "list",
            "data": [{ "id": "ci-model", "max_model_len": 8192 }]
        })
        .to_string();
        let (base, stop, handle) = serve_models(body);
        let home = tempfile::tempdir().expect("home");
        let workspace = tempfile::tempdir().expect("workspace");
        std::fs::create_dir_all(home.path().join(".commandagent")).unwrap();
        let existing = "existing = true\n";
        std::fs::write(home.path().join(".commandagent/config.toml"), existing).unwrap();
        let env = MapEnv(vec![(
            crate::config::commandinfer::BASE_URL_ENV.to_string(),
            base.clone(),
        )]);
        let ctx = Context {
            home: Some(home.path()),
            workspace_root: workspace.path(),
            env: &env,
            offline: false,
            probe_blocked: false,
            probe_runner: &probe_runner,
            key_present: &|_| false,
            credentials_snapshot: &|| StoreState::Absent,
            create_ops: default_create_ops(),
            probe_deadline: Duration::from_secs(3),
            ollama_host: Some("http://127.0.0.1:1"),
            lm_studio_host: Some("http://127.0.0.1:1"),
        };
        let (cli, provider_options) = parse_cli();
        let mut terminal = TtyLines::new(&[""]);
        let exit = run_explicit_init_with(&mut terminal, &ctx, &cli, &provider_options)
            .expect("wizard runs");
        stop.store(true, Ordering::SeqCst);
        let _ = handle.join();
        assert!(exit);
        assert!(terminal.out.contains("already exists"), "{}", terminal.out);
        assert!(
            terminal.out.contains("provider = \"commandinfer\""),
            "{}",
            terminal.out
        );
        assert!(
            terminal
                .out
                .contains("base_url = \"${COMMANDINFER_BASE_URL}\""),
            "{}",
            terminal.out
        );
        assert!(!terminal.out.contains(&base), "{}", terminal.out);
        let text = std::fs::read_to_string(home.path().join(".commandagent/config.toml"))
            .expect("existing config");
        assert_eq!(text, existing);
    }

    #[test]
    fn commandinfer_next_start_child() {
        if std::env::var_os("ISSUE1516_NEXT_START").is_none() {
            return;
        }
        let workspace = std::env::var("ISSUE1516_NEXT_START_WORKSPACE").expect("workspace");
        let offline = std::env::var("ISSUE1516_NEXT_START_OFFLINE").is_ok();
        let missing_env = std::env::var("ISSUE1516_NEXT_START_MISSING_ENV").is_ok();
        let state = std::path::Path::new(&workspace).join("state");
        std::fs::create_dir_all(&state).unwrap();
        let mut args = vec![
            "commandagent".to_string(),
            "--cwd".to_string(),
            workspace.clone(),
            "--state-dir".to_string(),
            state.to_string_lossy().to_string(),
        ];
        if offline {
            args.push("--offline".to_string());
        }
        if missing_env {
            let error = format!(
                "{:#}",
                crate::config::Config::from_cli(Cli::parse_from(args))
                    .expect_err("missing env must stop config resolution")
            );
            assert!(
                error.contains("COMMANDINFER_BASE_URL is not set"),
                "{error}"
            );
            return;
        }
        let config = crate::config::Config::from_cli(Cli::parse_from(args)).expect("next start");
        assert!(crate::config::commandinfer::is_commandinfer(&config));
        assert_eq!(config.context_budget, 6_144);
        assert_eq!(config.field_sources.context_budget, "preset:default");
        if offline {
            assert_eq!(config.chat_timeout_secs, 180);
        } else {
            assert_eq!(config.chat_timeout_secs, 600);
            assert_eq!(config.chat_timeout_source, "default:commandinfer_loopback");
        }
    }

    fn run_next_start_child(
        home: &Path,
        workspace: &Path,
        env: &[(&str, &str)],
        offline: bool,
        missing_env: bool,
    ) {
        let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
        command
            .args([
                "--exact",
                "onboarding::issue1516_tests::commandinfer_next_start_child",
                "--nocapture",
            ])
            .env_clear()
            .env("HOME", home)
            .env("ISSUE1516_NEXT_START", "1")
            .env("ISSUE1516_NEXT_START_WORKSPACE", workspace);
        if offline {
            command.env("ISSUE1516_NEXT_START_OFFLINE", "1");
        }
        if missing_env {
            command.env("ISSUE1516_NEXT_START_MISSING_ENV", "1");
        }
        for (key, value) in env {
            command.env(key, value);
        }
        let output = command.output().expect("spawn next start child");
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "child failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn next_start_after_init_keeps_budget_and_applies_loopback_timeout_at_runtime() {
        let body = serde_json::json!({
            "object": "list",
            "data": [{ "id": "ci-model", "max_model_len": 8192 }]
        })
        .to_string();
        let (base, stop, handle) = serve_models(body);
        let home = tempfile::tempdir().expect("home");
        let workspace = tempfile::tempdir().expect("workspace");
        let env = MapEnv(vec![(
            crate::config::commandinfer::BASE_URL_ENV.to_string(),
            base.clone(),
        )]);
        let ctx = Context {
            home: Some(home.path()),
            workspace_root: workspace.path(),
            env: &env,
            offline: false,
            probe_blocked: false,
            probe_runner: &probe_runner,
            key_present: &|_| false,
            credentials_snapshot: &|| StoreState::Absent,
            create_ops: default_create_ops(),
            probe_deadline: Duration::from_secs(3),
            ollama_host: Some("http://127.0.0.1:1"),
            lm_studio_host: Some("http://127.0.0.1:1"),
        };
        let (cli, provider_options) = parse_cli();
        let mut terminal = TtyLines::new(&[""]);
        let exit = run_explicit_init_with(&mut terminal, &ctx, &cli, &provider_options)
            .expect("wizard runs");
        assert!(!exit);
        run_next_start_child(
            home.path(),
            workspace.path(),
            &[("COMMANDINFER_BASE_URL", base.as_str())],
            false,
            false,
        );
        stop.store(true, Ordering::SeqCst);
        let _ = handle.join();
        run_next_start_child(
            home.path(),
            workspace.path(),
            &[("COMMANDINFER_BASE_URL", "http://192.0.2.10:8000")],
            true,
            false,
        );
        run_next_start_child(home.path(), workspace.path(), &[], false, true);
    }

    #[test]
    fn wizard_treats_empty_commandinfer_base_url_as_unset() {
        let home = tempfile::tempdir().expect("home");
        let workspace = tempfile::tempdir().expect("workspace");
        let env = MapEnv(vec![(
            crate::config::commandinfer::BASE_URL_ENV.to_string(),
            String::new(),
        )]);
        let ctx = Context {
            home: Some(home.path()),
            workspace_root: workspace.path(),
            env: &env,
            offline: true,
            probe_blocked: false,
            probe_runner: &probe_runner,
            key_present: &|_| false,
            credentials_snapshot: &|| StoreState::Absent,
            create_ops: default_create_ops(),
            probe_deadline: Duration::from_millis(50),
            ollama_host: Some("http://127.0.0.1:1"),
            lm_studio_host: Some("http://127.0.0.1:1"),
        };
        let endpoints = wizard_endpoints(&ctx).expect("empty env is unset");
        assert!(endpoints.commandinfer.is_none());
        let (cli, provider_options) = parse_cli();
        let mut terminal = TtyLines::new(&[]);
        let exit = run_explicit_init_with(&mut terminal, &ctx, &cli, &provider_options)
            .expect("empty env does not refuse init");
        assert!(exit);
    }

    #[test]
    fn wizard_refuses_credential_bearing_commandinfer_env_without_echo() {
        let home = tempfile::tempdir().expect("home");
        let workspace = tempfile::tempdir().expect("workspace");
        let env = MapEnv(vec![(
            crate::config::commandinfer::BASE_URL_ENV.to_string(),
            "http://user:supersecret@127.0.0.1:9/v1".to_string(),
        )]);
        let ctx = Context {
            home: Some(home.path()),
            workspace_root: workspace.path(),
            env: &env,
            offline: false,
            probe_blocked: false,
            probe_runner: &probe_runner,
            key_present: &|_| false,
            credentials_snapshot: &|| StoreState::Absent,
            create_ops: default_create_ops(),
            probe_deadline: Duration::from_millis(50),
            ollama_host: Some("http://127.0.0.1:1"),
            lm_studio_host: Some("http://127.0.0.1:1"),
        };
        let (cli, provider_options) = parse_cli();
        let mut terminal = TtyLines::new(&[""]);
        let error = format!(
            "{:#}",
            run_explicit_init_with(&mut terminal, &ctx, &cli, &provider_options).unwrap_err()
        );
        assert!(
            error.contains("COMMANDINFER_BASE_URL must be an http(s) base URL without credentials"),
            "{error}"
        );
        assert!(!error.contains("supersecret"), "{error}");
        assert!(!error.contains("127.0.0.1"), "{error}");
    }
}
