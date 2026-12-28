use std::any::Any;
use std::panic::{AssertUnwindSafe, PanicHookInfo};
use std::sync::{Arc, Mutex};

use anyhow::bail;
use serde_json::json;

use crate::config::Config;
use crate::providers::ChatClient;

mod command_dispatch;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TuiTerminalStatus {
    Completed,
    Partial,
    Failed,
    Aborted,
    Interrupted,
}

impl TuiTerminalStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Partial => "partial",
            Self::Failed => "failed",
            Self::Aborted => "aborted",
            Self::Interrupted => "interrupted",
        }
    }

    fn ok(self) -> bool {
        matches!(self, Self::Completed | Self::Partial)
    }

    fn failure_kind(self) -> &'static str {
        match self {
            Self::Completed | Self::Partial => "",
            Self::Failed => "tui_command_failed",
            Self::Aborted => "tui_command_aborted",
            Self::Interrupted => "tui_command_interrupted",
        }
    }
}

struct TuiCommandCompletionGuard {
    config: Config,
    command: String,
    finalized: bool,
}

impl TuiCommandCompletionGuard {
    fn new(config: &Config, command: &str) -> Self {
        Self {
            config: config.clone(),
            command: command.to_string(),
            finalized: false,
        }
    }

    fn finalize(
        mut self,
        result: &anyhow::Result<String>,
        status: TuiTerminalStatus,
    ) -> crate::eval_events::CompletionProjection {
        crate::bounded_process::reap_registered_server_children_for_workspace(
            self.config.eval_events_path.as_deref(),
            "tui_command_finalize",
            &self.config.workspace_root,
        );
        let completion = emit_tui_command_stop_with_status(
            &self.config,
            &self.command,
            result,
            status,
            "repl_ready",
            "ready",
        );
        self.finalized = true;
        completion
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PanicDiagnostic {
    message: String,
    location: String,
}

fn install_panic_hook(
    diagnostic: Arc<Mutex<Option<PanicDiagnostic>>>,
) -> crate::cli_panic_boundary::PanicHookGuard {
    crate::cli_panic_boundary::PanicHookGuard::install(record_panic_into(diagnostic))
}

fn record_panic_into(
    diagnostic: Arc<Mutex<Option<PanicDiagnostic>>>,
) -> impl Fn(&PanicHookInfo<'_>) + Sync + Send + 'static {
    move |info| {
        let mut diagnostic = diagnostic
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *diagnostic = Some(PanicDiagnostic::from_hook(info));
    }
}

impl PanicDiagnostic {
    fn from_hook(info: &PanicHookInfo<'_>) -> Self {
        let location = info
            .location()
            .map(|location| {
                format!(
                    "{}:{}:{}",
                    location.file(),
                    location.line(),
                    location.column()
                )
            })
            .unwrap_or_else(|| "unknown".to_string());
        Self {
            message: panic_payload_message(info.payload()),
            location,
        }
    }

    fn from_payload(payload: &(dyn Any + Send)) -> Self {
        Self {
            message: panic_payload_message(payload),
            location: "unknown".to_string(),
        }
    }

    fn stop_reason(&self) -> String {
        format!("panic caught: {} at {}", self.message, self.location)
    }
}

impl Drop for TuiCommandCompletionGuard {
    fn drop(&mut self) {
        if self.finalized {
            return;
        }
        let result: anyhow::Result<String> =
            Err(anyhow::anyhow!("command aborted before completion"));
        crate::bounded_process::reap_registered_server_children_for_workspace(
            self.config.eval_events_path.as_deref(),
            "tui_command_drop",
            &self.config.workspace_root,
        );
        let _ = emit_tui_command_stop_with_status(
            &self.config,
            &self.command,
            &result,
            TuiTerminalStatus::Aborted,
            "repl_ready",
            "ready",
        );
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSlash {
    pub command: String,
    pub profile: String,
    pub profile_explicit: bool,
    pub profile_inference: Option<crate::planner::profile::ProfileInference>,
    pub prompt_layout: crate::config::PromptLayout,
    pub prompt_layout_explicit: bool,
    pub style: String,
    pub style_explicit: bool,
    pub goal: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedInlineRequest {
    pub request: String,
    pub pack: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlashCommandKind {
    Help,
    Confirm,
    Status,
    Model,
    Provider,
    Profile,
    Clear,
    Last,
    Doctor,
    Packs,
    Pack,
    Runs,
    Resume,
    Plan,
    PlanSteps,
    PlanRun,
    RunPlan,
    UltraPlan,
    UltraPlanRun,
    RunUltraPlan,
    SetupInteractionProbe,
    ModelProbe,
    Exit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlashCommandSpec {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub help_usage: &'static str,
    pub description: &'static str,
    pub kind: SlashCommandKind,
}

pub const SLASH_COMMANDS: &[SlashCommandSpec] = &[
    SlashCommandSpec {
        name: "/help",
        aliases: &[],
        help_usage: "/help [command]",
        description: "show grouped commands or detailed command help",
        kind: SlashCommandKind::Help,
    },
    SlashCommandSpec {
        name: "/confirm",
        aliases: &[],
        help_usage: "/confirm <hash>",
        description: "confirm and execute the reviewed Gate 1 card",
        kind: SlashCommandKind::Confirm,
    },
    SlashCommandSpec {
        name: "/status",
        aliases: &[],
        help_usage: "/status",
        description: "show effective configuration and readiness",
        kind: SlashCommandKind::Status,
    },
    SlashCommandSpec {
        name: "/model",
        aliases: &[],
        help_usage: "/model <id>",
        description: "set the executor model for new Gate 1 cards; /model without an id shows current values, and --save persists the change",
        kind: SlashCommandKind::Model,
    },
    SlashCommandSpec {
        name: "/provider",
        aliases: &[],
        help_usage: "/provider <name>",
        description: "set the executor provider for new Gate 1 cards; /provider without a name shows current providers, and --save persists the change",
        kind: SlashCommandKind::Provider,
    },
    SlashCommandSpec {
        name: "/profile",
        aliases: &[],
        help_usage: "/profile <name>",
        description: "set the profile for new Gate 1 cards",
        kind: SlashCommandKind::Profile,
    },
    SlashCommandSpec {
        name: "/clear",
        aliases: &[],
        help_usage: "/clear",
        description: "clear the terminal screen",
        kind: SlashCommandKind::Clear,
    },
    SlashCommandSpec {
        name: "/last",
        aliases: &[],
        help_usage: "/last",
        description: "show the most recent REPL result again",
        kind: SlashCommandKind::Last,
    },
    SlashCommandSpec {
        name: "/doctor",
        aliases: &[],
        help_usage: "/doctor",
        description: "diagnose configuration, providers, probes, and environment",
        kind: SlashCommandKind::Doctor,
    },
    SlashCommandSpec {
        name: "/packs",
        aliases: &[],
        help_usage: "/packs",
        description: "list compatible admitted and local packs",
        kind: SlashCommandKind::Packs,
    },
    SlashCommandSpec {
        name: "/pack",
        aliases: &[],
        help_usage: "/pack <id@version>",
        description: "change the pack from Gate 4 and return to Gate 1",
        kind: SlashCommandKind::Pack,
    },
    SlashCommandSpec {
        name: "/runs",
        aliases: &[],
        help_usage: "/runs",
        description: "list recent runs and recovery availability",
        kind: SlashCommandKind::Runs,
    },
    SlashCommandSpec {
        name: "/resume",
        aliases: &[],
        help_usage: "/resume [run-id|yaml-path]",
        description: "resume from a recovery UltraPlan",
        kind: SlashCommandKind::Resume,
    },
    SlashCommandSpec {
        name: "/plan",
        aliases: &[],
        help_usage: "/plan",
        description: "show the active plan and current activity",
        kind: SlashCommandKind::Plan,
    },
    SlashCommandSpec {
        name: "/plan-steps",
        aliases: &[],
        help_usage: "/plan-steps <goal>",
        description: "write a step plan",
        kind: SlashCommandKind::PlanSteps,
    },
    SlashCommandSpec {
        name: "/plan-run",
        aliases: &[],
        help_usage: "/plan-run <goal>",
        description: "generate and run a step plan",
        kind: SlashCommandKind::PlanRun,
    },
    SlashCommandSpec {
        name: "/run-plan",
        aliases: &[],
        help_usage: "/run-plan <path>",
        description: "run an existing step plan",
        kind: SlashCommandKind::RunPlan,
    },
    SlashCommandSpec {
        name: "/ultra-plan",
        aliases: &[],
        help_usage: "/ultra-plan <goal>",
        description: "write an UltraPlan",
        kind: SlashCommandKind::UltraPlan,
    },
    SlashCommandSpec {
        name: "/ultra-plan-run",
        aliases: &[],
        help_usage: "/ultra-plan-run <goal>",
        description: "generate and run an UltraPlan",
        kind: SlashCommandKind::UltraPlanRun,
    },
    SlashCommandSpec {
        name: "/run-ultra-plan",
        aliases: &[],
        help_usage: "/run-ultra-plan <path>",
        description: "run an existing UltraPlan",
        kind: SlashCommandKind::RunUltraPlan,
    },
    SlashCommandSpec {
        name: "/setup-interaction-probe",
        aliases: &[],
        help_usage: "/setup-interaction-probe",
        description: "install the interaction readiness probe",
        kind: SlashCommandKind::SetupInteractionProbe,
    },
    SlashCommandSpec {
        name: "/model-probe",
        aliases: &[],
        help_usage: "/model-probe",
        description: "run the bounded model behavior probe battery",
        kind: SlashCommandKind::ModelProbe,
    },
    SlashCommandSpec {
        name: "/exit",
        aliases: &["/quit"],
        help_usage: "/exit or /quit",
        description: "leave the TUI",
        kind: SlashCommandKind::Exit,
    },
];

pub fn slash_command_spec(name: &str) -> Option<&'static SlashCommandSpec> {
    SLASH_COMMANDS
        .iter()
        .find(|spec| spec.name == name || spec.aliases.contains(&name))
}

pub fn is_exit_command(name: &str) -> bool {
    slash_command_spec(name).is_some_and(|spec| spec.kind == SlashCommandKind::Exit)
}

/// Whether this slash command line calls a provider role that needs a resolved
/// model (Issue #1631). Commands answered without a model keep working while
/// the CommandInfer server is down.
pub fn command_uses_model(line: &str) -> bool {
    let words = parse_words(line);
    let Some(spec) = words.first().and_then(|name| slash_command_spec(name)) else {
        return false;
    };
    matches!(
        spec.kind,
        SlashCommandKind::PlanSteps
            | SlashCommandKind::PlanRun
            | SlashCommandKind::RunPlan
            | SlashCommandKind::UltraPlan
            | SlashCommandKind::UltraPlanRun
            | SlashCommandKind::RunUltraPlan
            | SlashCommandKind::Resume
            | SlashCommandKind::ModelProbe
    )
}

/// Whether a model-using slash command is already refused before any provider
/// call: the same slash parse and goal check `handle_command` and
/// `command_dispatch` run (Issue #1631). The REPL skips the model-resolving
/// wait for it so the command reports its own refusal.
pub(crate) fn model_command_input_is_refused(line: &str, config: &Config) -> bool {
    let Ok(parsed) = parse_slash(line, config) else {
        return true;
    };
    let Some(spec) = slash_command_spec(&parsed.command) else {
        return true;
    };
    spec.kind == SlashCommandKind::UltraPlan && require_slash_goal(&parsed.goal, spec.name).is_err()
}

pub fn parse_slash(line: &str, config: &Config) -> anyhow::Result<ParsedSlash> {
    let args = parse_words(line);
    let Some(command) = args.first() else {
        bail!("empty command");
    };
    let parsed_profile = parse_profile_style_details(&args[1..], config);
    let goal = expand_goal_references(&parsed_profile.rest.join(" "), config)?;
    let mut profile = parsed_profile.profile;
    let mut profile_inference = None;
    if !parsed_profile.profile_explicit
        && !config.field_sources.declared_verify.is_active()
        && let Some(inference) =
            crate::planner::profile::infer_profile(Some(&goal), &config.workspace_root)
    {
        profile = inference.profile.to_string();
        profile_inference = Some(inference);
    }
    Ok(ParsedSlash {
        command: command.clone(),
        profile,
        profile_explicit: parsed_profile.profile_explicit,
        profile_inference,
        prompt_layout: parsed_profile.prompt_layout,
        prompt_layout_explicit: parsed_profile.prompt_layout_explicit,
        style: parsed_profile.style,
        style_explicit: parsed_profile.style_explicit,
        goal,
    })
}

/// Refuses REPL commands that cannot carry a declared verification contract.
pub(crate) fn declared_verify_command_refusal(line: &str, config: &Config) -> Option<String> {
    if !config.field_sources.declared_verify.is_active() {
        return None;
    }
    let words = parse_words(line);
    let command = words.first()?.as_str();
    match command {
        "/plan-run" | "/run-plan" | "/run-ultra-plan" | "/resume" => Some(format!(
            "{command} is refused while a verification declaration is set; use a create --prompt or /ultra-plan-run request"
        )),
        "/ultra-plan-run" => {
            let parsed = parse_profile_style_details(&words[1..], config);
            (parsed.profile_explicit
                && crate::planner::profile::ProfileId::parse(&parsed.profile)
                    != crate::planner::profile::ProfileId::Generic)
                .then(|| {
                    format!(
                        "/ultra-plan-run --profile {} is refused while a verification declaration is set; use the generic profile",
                        parsed.profile
                    )
                })
        }
        _ => None,
    }
}

pub fn handle_command(
    line: &str,
    config: &Config,
    planner: &mut dyn ChatClient,
    execution: &mut dyn ChatClient,
    ui: &dyn crate::tui::InteractionUi,
) -> anyhow::Result<String> {
    let words = parse_words(line);
    let Some(command_name) = words.first() else {
        bail!("empty command");
    };
    if !command_name.starts_with('/') {
        return Ok(crate::tui::repl_output::render_plain_text_guidance(line));
    }
    if slash_command_spec(command_name).is_none() {
        let candidates = SLASH_COMMANDS
            .iter()
            .flat_map(|spec| std::iter::once(spec.name).chain(spec.aliases.iter().copied()))
            .collect::<Vec<_>>();
        return Ok(crate::tui::repl_output::render_unknown_command(
            command_name,
            &candidates,
        ));
    }
    if let Some(refused) = declared_verify_command_refusal(line, config) {
        bail!("{refused}");
    }
    let parsed = parse_slash(line, config)?;
    let command =
        slash_command_spec(&parsed.command).expect("command was validated before slash parsing");
    let mut config = config.clone();
    config.profile = parsed.profile.clone();
    config.profile_explicit = parsed.profile_explicit;
    config.profile_inference = parsed.profile_inference;
    config.prompt_layout = parsed.prompt_layout;
    if parsed.prompt_layout_explicit {
        config.field_sources.prompt_layout = "slash".to_string();
    }
    config.style = parsed.style.clone();
    let receipt = crate::tui::command_receipt::render(
        line,
        &parsed,
        config.eval_events_path.as_deref(),
        crossterm::terminal::size()
            .map(|(cols, _)| cols)
            .unwrap_or(80),
    );
    ui.render_command_receipt(&receipt)?;
    if let Some(result) = command_dispatch::immediate_result(command, &words, &config) {
        return result;
    }
    crate::structured_budget::command::pin_profile(&config)?;
    crate::tui::presentation::accept_command(&parsed, &config);
    if let Some(inference) = config.profile_inference {
        crate::eval_events::emit(
            config.eval_events_path.as_deref(),
            json!({
                "event": "profile_inferred",
                "profile": inference.profile,
                "from": inference.source.as_str(),
                "lifecycle_stage": "tui_command",
                "command": &parsed.command,
            }),
        );
    }
    crate::eval_events::emit(
        config.eval_events_path.as_deref(),
        json!({
            "event": "tui_command_start",
            "lifecycle_stage": "tui_command",
            "command": &parsed.command,
            "profile": &config.profile,
            "prompt_layout": config.prompt_layout.as_str(),
            "profile_inferred": config
                .profile_inference
                .map(|inference| inference.profile)
                .unwrap_or(""),
            "profile_inference_source": config
                .profile_inference
                .map(|inference| inference.source.as_str())
                .unwrap_or(""),
            "style": &config.style,
            "goal": crate::eval_events::body_snippet(&parsed.goal),
        }),
    );
    let completion_guard = TuiCommandCompletionGuard::new(&config, &parsed.command);
    let panic_diagnostic = Arc::new(Mutex::new(None));
    let panic_hook_guard = install_panic_hook(Arc::clone(&panic_diagnostic));
    let command_result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        if command.kind == SlashCommandKind::UltraPlanRun {
            crate::minimal_loop::declared_verify::run_repl_baseline(&config);
        }
        command_dispatch::run_command(command, &parsed, &config, planner, execution, ui)
    }));
    drop(panic_hook_guard);
    let mut result = match command_result {
        Ok(result) => result,
        Err(payload) => {
            let diagnostic = panic_diagnostic
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
                .unwrap_or_else(|| PanicDiagnostic::from_payload(payload.as_ref()));
            emit_panic_caught(&config, &parsed.command, &diagnostic);
            let result = Err(anyhow::anyhow!(diagnostic.stop_reason()));
            let _ = completion_guard.finalize(&result, TuiTerminalStatus::Aborted);
            std::panic::resume_unwind(payload);
        }
    };
    crate::minimal_loop::declared_verify::finalize_command(
        &config,
        &mut result,
        command.kind == SlashCommandKind::UltraPlanRun,
    );
    let terminal_status = terminal_status_for_result(&result, ui);
    let stop_reason = stop_reason_for_result(&result, terminal_status);
    let completion = completion_guard.finalize(&result, terminal_status);
    match result {
        Err(err) => {
            let markdown = if terminal_status == TuiTerminalStatus::Interrupted {
                crate::tui::repl_output::render_interrupted(line, &stop_reason, &completion)
            } else {
                crate::eval_events::render_tui_command_failure_block_for_scope(
                    config.eval_events_path.as_deref(),
                    Some(&config.workspace_root),
                    &err.to_string(),
                    &completion,
                )
            };
            Err(crate::tui::repl_output::RenderedCommandError::new(markdown).into())
        }
        Ok(output) => {
            if let Some(notice) = crate::eval_events::render_tui_command_incomplete_notice_for_scope(
                config.eval_events_path.as_deref(),
                Some(&config.workspace_root),
                &completion,
            ) {
                eprintln!("{notice}");
            }
            let output = crate::eval_events::render_tui_completion_output_scoped(
                config.eval_events_path.as_deref(),
                Some(&config.workspace_root),
                &output,
                &completion,
            );
            if crate::tui::terminal_summary::applies_to(&parsed.command) {
                let card = crate::eval_events::render_terminal_summary_card_for_scope(
                    config.eval_events_path.as_deref(),
                    Some(&config.workspace_root),
                    &stop_reason,
                    &completion,
                );
                Ok(format!("{output}\n\n{card}"))
            } else {
                Ok(output)
            }
        }
    }
}

pub fn render_help() -> String {
    let mut lines = vec!["Commands:".to_string()];
    for (group, title) in [
        (HelpGroup::Session, "Session"),
        (HelpGroup::Configuration, "Configuration"),
        (HelpGroup::Planning, "Planning and execution"),
        (HelpGroup::Recovery, "Recovery and inspection"),
        (HelpGroup::Diagnostics, "Diagnostics"),
    ] {
        lines.push(format!("{title}:"));
        lines.extend(
            SLASH_COMMANDS
                .iter()
                .filter(|spec| help_group(spec.kind) == group)
                .map(|spec| format!("{} - {}", spec.help_usage, spec.description)),
        );
    }
    lines.push(
        "Footer: use --footer off to disable the fixed footer; breadcrumbs remain in scrollback."
            .to_string(),
    );
    lines.push(
        "Running input: type and Backspace edit pending input; Enter queues up to 10 lines (4096 bytes each)."
            .to_string(),
    );
    lines.push(
        "Multi-line input: end a line with \\ or leave a double quote open; Enter continues at the ... prompt. Submit with quotes closed and no trailing \\."
            .to_string(),
    );
    lines.push(
        "Gate 1 confirmation: in an interactive TTY type y, yes, or /confirm to approve the pending card, or n, no, or /cancel to discard it; empty Enter is refused and strict or non-TTY confirmation requires the explicit hash."
            .to_string(),
    );
    lines.push(
        "Gate 1 detail: while a Gate 1 card awaits confirmation, /detail shows the complete card with the full confirmation ID; strict or non-TTY shows the full card directly."
            .to_string(),
    );
    lines.push(
        "Interrupt: Ctrl-C always interrupts; Esc clears non-empty pending input, otherwise interrupts; a repeated interrupt force-finalizes."
            .to_string(),
    );
    lines.join("\n")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HelpGroup {
    Session,
    Configuration,
    Planning,
    Recovery,
    Diagnostics,
}

fn help_group(kind: SlashCommandKind) -> HelpGroup {
    match kind {
        SlashCommandKind::Help
        | SlashCommandKind::Status
        | SlashCommandKind::Clear
        | SlashCommandKind::Last
        | SlashCommandKind::Exit => HelpGroup::Session,
        SlashCommandKind::Model
        | SlashCommandKind::Provider
        | SlashCommandKind::Profile
        | SlashCommandKind::Packs
        | SlashCommandKind::Pack => HelpGroup::Configuration,
        SlashCommandKind::Confirm
        | SlashCommandKind::PlanSteps
        | SlashCommandKind::PlanRun
        | SlashCommandKind::RunPlan
        | SlashCommandKind::UltraPlan
        | SlashCommandKind::UltraPlanRun
        | SlashCommandKind::RunUltraPlan => HelpGroup::Planning,
        SlashCommandKind::Plan | SlashCommandKind::Runs | SlashCommandKind::Resume => {
            HelpGroup::Recovery
        }
        SlashCommandKind::Doctor
        | SlashCommandKind::SetupInteractionProbe
        | SlashCommandKind::ModelProbe => HelpGroup::Diagnostics,
    }
}

pub fn render_command_help(topic: &str) -> anyhow::Result<String> {
    let topic = topic.trim();
    let canonical = if topic.starts_with('/') {
        topic.to_string()
    } else {
        format!("/{topic}")
    };
    let Some(spec) = slash_command_spec(&canonical) else {
        bail!("unknown help topic `{topic}`; use /help to list commands");
    };
    let aliases = if spec.aliases.is_empty() {
        String::new()
    } else {
        format!("\nAliases: {}", spec.aliases.join(", "))
    };
    Ok(format!(
        "### {}\nUsage: {}\n{}{}\nExample: {}",
        spec.name,
        spec.help_usage,
        spec.description,
        aliases,
        help_example(spec.kind),
    ))
}

fn help_example(kind: SlashCommandKind) -> &'static str {
    match kind {
        SlashCommandKind::Help => "/help model",
        SlashCommandKind::Confirm => "/confirm sha256:77cd5e23",
        SlashCommandKind::Status => "/status",
        SlashCommandKind::Model => "/model gpt-5.6-terra",
        SlashCommandKind::Provider => "/provider openai",
        SlashCommandKind::Profile => "/profile nextjs",
        SlashCommandKind::Clear => "/clear",
        SlashCommandKind::Last => "/last",
        SlashCommandKind::Doctor => "/doctor",
        SlashCommandKind::Packs => "/packs",
        SlashCommandKind::Pack => "/pack cli-assist@1.1.0",
        SlashCommandKind::Runs => "/runs",
        SlashCommandKind::Resume => "/resume",
        SlashCommandKind::Plan => "/plan",
        SlashCommandKind::PlanSteps => "/plan-steps Add focused tests",
        SlashCommandKind::PlanRun => "/plan-run Add focused tests",
        SlashCommandKind::RunPlan => "/run-plan .anvil/plans/step.yaml",
        SlashCommandKind::UltraPlan => "/ultra-plan Build an accessible app",
        SlashCommandKind::UltraPlanRun => "/ultra-plan-run Build an accessible app",
        SlashCommandKind::RunUltraPlan => "/run-ultra-plan .anvil/plans/ultra.yaml",
        SlashCommandKind::SetupInteractionProbe => "/setup-interaction-probe",
        SlashCommandKind::ModelProbe => "/model-probe",
        SlashCommandKind::Exit => "/exit",
    }
}

fn render_ordered_status(config: &Config) -> String {
    let rendered = crate::tui::presentation::render_status_card(config);
    order_status_card(&rendered)
}

fn order_status_card(rendered: &str) -> String {
    let mut lines = rendered.lines();
    let heading = lines.next().unwrap_or("### Status");
    let remaining = lines.collect::<Vec<_>>();
    let split = remaining
        .iter()
        .position(|line| line.starts_with("- Model:"))
        .unwrap_or(remaining.len());
    let (active, configuration) = remaining.split_at(split);
    let mut ordered = vec![heading.to_string(), "#### Current execution".to_string()];
    if active.is_empty() {
        ordered.extend([
            "- Current phase: idle".to_string(),
            "- Current step: none".to_string(),
            "- Current scope: idle".to_string(),
            "- Active command: none".to_string(),
        ]);
    } else {
        for prefix in ["- Current phase:", "- Current step:", "- Current scope:"] {
            ordered.extend(
                active
                    .iter()
                    .filter(|line| line.starts_with(prefix))
                    .map(|line| (*line).to_string()),
            );
        }
        ordered.extend(
            active
                .iter()
                .filter(|line| !line.starts_with("- Current "))
                .map(|line| (*line).to_string()),
        );
    }
    ordered.push("#### Session configuration".to_string());
    ordered.extend(configuration.iter().map(|line| (*line).to_string()));
    ordered.join("\n")
}

fn emit_panic_caught(config: &Config, command: &str, diagnostic: &PanicDiagnostic) {
    crate::eval_events::emit(
        config.eval_events_path.as_deref(),
        json!({
            "event": "panic_caught",
            "lifecycle_stage": "tui_command",
            "command": command,
            "status": "aborted",
            "failure_kind": "panic",
            "message": crate::eval_events::body_snippet(&diagnostic.message),
            "location": diagnostic.location,
            "panic_message": crate::eval_events::body_snippet(&diagnostic.message),
            "panic_location": diagnostic.location,
        }),
    );
}

fn panic_payload_message(payload: &(dyn Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

#[cfg(test)]
pub(crate) fn emit_tui_command_stop(
    config: &Config,
    command: &str,
    result: &anyhow::Result<String>,
) -> crate::eval_events::CompletionProjection {
    emit_tui_command_stop_with_status(
        config,
        command,
        result,
        status_without_ui(result),
        "repl_ready",
        "ready",
    )
}

pub(crate) fn emit_tui_command_stop_with_status(
    config: &Config,
    command: &str,
    result: &anyhow::Result<String>,
    terminal_status: TuiTerminalStatus,
    session_status: &str,
    repl_status: &str,
) -> crate::eval_events::CompletionProjection {
    let requested_ok = terminal_status.ok();
    let mut completion_snapshot =
        crate::eval_events::latest_completion_snapshot(config.eval_events_path.as_deref());
    crate::completion_metadata::apply_config_completion_metadata(config, &mut completion_snapshot);
    let mut completion = crate::eval_events::project_completion(requested_ok, &completion_snapshot);
    crate::completion_metadata::apply_config_completion_projection(config, &mut completion);
    let terminal_status = effective_terminal_status(terminal_status, &completion);
    let ok = terminal_status.ok();
    let failure_kind = terminal_status.failure_kind();
    let stop_reason = stop_reason_for_result(result, terminal_status);
    let event_projection = event_projection_for_terminal_status(&completion, terminal_status);
    let time_profile =
        crate::time_profile::aggregate_event_path(config.eval_events_path.as_deref());
    let time_profile_event = time_profile.to_event_json();
    let mut stop_event = json!({
        "event": "tui_command_stop",
        "lifecycle_stage": "tui_command",
        "command": command,
        "ok": ok,
        "status": terminal_status.as_str(),
        "build_commit": crate::build_info::COMMIT,
        "build_dirty": crate::build_info::dirty(),
        "build_timestamp": crate::build_info::TIMESTAMP,
        "failure_kind": failure_kind,
        "stop_reason": stop_reason,
        "resumed_from": crate::runs::latest_resumed_from(config.eval_events_path.as_deref()).unwrap_or_default(),
        "completion_status": &completion.status,
        "task_status": &event_projection.task_status,
        "profile": &completion.profile,
        "effective_profile": &completion.effective_profile,
        "prompt_layout": config.prompt_layout.as_str(),
        "contract_origin": &completion.contract_origin,
        "assurance_level": &completion.assurance_level,
        "assurance_reason": &completion.assurance_reason,
        "profile_inferred": &completion.profile_inferred,
        "profile_inference_source": &completion.profile_inference_source,
        "requested_port": &completion.requested_port,
        "session_status": session_status,
        "repl_status": repl_status,
        "command_completion_state": &event_projection.command_completion,
        "runtime_acceptance_status": &completion.runtime_acceptance,
        "final_acceptance_status": &completion.final_acceptance,
        "release_gate_status": &completion.release_gate,
        "completion_contract_verification_enabled": completion.completion_contract_verification_enabled,
        "completion_contract_path_merge_enabled": completion.completion_contract_path_merge_enabled,
        "completion_contract_path": &completion.completion_contract_path,
        "completion_contract_generated": completion.completion_contract_generated,
        "external_contract_checked": completion.external_contract_checked,
        "external_contract_ok": completion.external_contract_ok,
        "release_gate_reasons": &completion.release_gate_reasons,
        "browser_readiness_applicable": completion.browser_readiness_applicable,
        "browser_readiness_execution_status": &completion.browser_readiness_execution_status,
        "browser_readiness_status": &completion.browser_readiness,
        "browser_readiness_evidence_path": &completion.browser_readiness_evidence_path,
        "interaction_evidence_applicable": completion.interaction_evidence_applicable,
        "interaction_evidence_execution_status": &completion.interaction_evidence_execution_status,
        "interaction_evidence_status": &completion.interaction_evidence,
        "interaction_evidence_path": &completion.interaction_evidence_path,
        "state_dimensions_changed": &completion.state_dimensions_changed,
        "action_hooks": &completion.action_hooks,
        "text_entry_target": &completion.text_entry_target,
        "typed_token": &completion.typed_token,
        "token_echoed": &completion.token_echoed,
        "text_input_state_change": &completion.text_input_state_change,
        "release_quality_completion": &completion.release_quality_completion,
        "next_action": &event_projection.next_action,
        "recovery_next_action": &event_projection.next_action,
        "recovery_prompt_path": &completion.recovery_prompt_path,
        "recovery_ultra_plan_path": &completion.recovery_ultra_plan_path,
        "suggested_recovery_command": &completion.suggested_recovery_command,
        "suggested_recovery_yaml_command": &completion.suggested_recovery_yaml_command,
        "planner_verify_normalization_count": completion.planner_verify_normalization_count,
        "planner_retry_count": completion.planner_retry_count,
        "planner_quality_warning_count": completion.planner_quality_warning_count,
        "planner_quality_issue_count": completion.planner_quality_issue_count,
        "planner_repaired": completion.planner_repaired,
        "planner_release_risk": completion.planner_release_risk,
        "time_profile_total_ms": time_profile.total_ms(),
        "time_profile_provider_ms": time_profile.provider.total_ms(),
        "time_profile_provider_prompt_eval_duration": time_profile.provider_durations.prompt_eval_duration,
        "time_profile_provider_eval_duration": time_profile.provider_durations.eval_duration,
        "time_profile_provider_load_duration": time_profile.provider_durations.load_duration,
        "time_profile_provider_total_duration": time_profile.provider_durations.total_duration,
        "time_profile_installs_ms": time_profile.installs_ms,
        "time_profile_builds_ms": time_profile.builds_ms,
        "time_profile_probe_ms": time_profile.probe_ms,
        "time_profile": time_profile_event,
    });
    crate::minimal_loop::declared_verify::decorate_terminal_event(&mut stop_event, &completion);
    crate::eval_events::emit(config.eval_events_path.as_deref(), stop_event);
    // Issue #1062: one line for every stop, whatever the measured total, so the event sequence
    // does not depend on the clock.
    crate::eval_events::emit(
        config.eval_events_path.as_deref(),
        crate::time_profile::event_json("tui_command", command, &time_profile),
    );
    crate::eval_events::write_tui_command_completion_summary(
        config.eval_events_path.as_deref(),
        command,
        &stop_reason,
        failure_kind,
        terminal_status.as_str(),
        &completion,
    );
    if !ok {
        crate::eval_events::emit(
            config.eval_events_path.as_deref(),
            json!({
                "event": "loop_stop",
                "lifecycle_stage": "tui_command",
                "reason": failure_kind,
                "primary_reason": stop_reason,
            }),
        );
    }
    if ok { completion } else { event_projection }
}

fn terminal_status_for_result(
    result: &anyhow::Result<String>,
    ui: &dyn crate::tui::InteractionUi,
) -> TuiTerminalStatus {
    match result {
        Ok(_) => TuiTerminalStatus::Completed,
        Err(err) if ui.interrupted() || error_is_interrupted(err) => TuiTerminalStatus::Interrupted,
        Err(_) => TuiTerminalStatus::Failed,
    }
}

#[cfg(test)]
fn status_without_ui(result: &anyhow::Result<String>) -> TuiTerminalStatus {
    match result {
        Ok(_) => TuiTerminalStatus::Completed,
        Err(err) if error_is_interrupted(err) => TuiTerminalStatus::Interrupted,
        Err(_) => TuiTerminalStatus::Failed,
    }
}

fn stop_reason_for_result(
    result: &anyhow::Result<String>,
    terminal_status: TuiTerminalStatus,
) -> String {
    match result {
        Ok(_) => "completed".to_string(),
        Err(err) => {
            let reason = crate::eval_events::render_stop_reason_text(&err.to_string());
            if terminal_status == TuiTerminalStatus::Interrupted && reason.trim().is_empty() {
                "interrupted by user".to_string()
            } else {
                reason
            }
        }
    }
}

fn effective_terminal_status(
    requested: TuiTerminalStatus,
    completion: &crate::eval_events::CompletionProjection,
) -> TuiTerminalStatus {
    if requested == TuiTerminalStatus::Completed
        && completion.release_gate == "partial"
        && completion
            .release_gate_reasons
            .iter()
            .any(|reason| reason.contains("interaction_unverified:probe_unavailable"))
    {
        TuiTerminalStatus::Partial
    } else {
        requested
    }
}

fn error_is_interrupted(err: &anyhow::Error) -> bool {
    err.to_string().contains("interrupted by user")
}

fn event_projection_for_terminal_status(
    completion: &crate::eval_events::CompletionProjection,
    terminal_status: TuiTerminalStatus,
) -> crate::eval_events::CompletionProjection {
    let mut projection = completion.clone();
    if matches!(
        terminal_status,
        TuiTerminalStatus::Completed | TuiTerminalStatus::Partial
    ) {
        return projection;
    }
    projection.status = terminal_status.as_str().to_string();
    projection.command_completion = terminal_status.as_str().to_string();
    projection.task_status = terminal_status.as_str().to_string();
    projection.next_action = match terminal_status {
        TuiTerminalStatus::Interrupted => "resume_or_rerun_command".to_string(),
        TuiTerminalStatus::Aborted => "inspect_summary_and_resume_or_rerun".to_string(),
        TuiTerminalStatus::Failed => "fix_command_failure".to_string(),
        TuiTerminalStatus::Completed | TuiTerminalStatus::Partial => projection.next_action,
    };
    projection
}

pub fn parse_profile_style(args: &[String], config: &Config) -> (String, String, Vec<String>) {
    let parsed = parse_profile_style_details(args, config);
    (parsed.profile, parsed.style, parsed.rest)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedProfileStyle {
    profile: String,
    profile_explicit: bool,
    prompt_layout: crate::config::PromptLayout,
    prompt_layout_explicit: bool,
    style: String,
    style_explicit: bool,
    rest: Vec<String>,
}

fn parse_profile_style_details(args: &[String], config: &Config) -> ParsedProfileStyle {
    let mut profile = config.profile.clone();
    let mut profile_explicit = config.profile_explicit;
    let mut prompt_layout = config.prompt_layout;
    let mut prompt_layout_explicit = false;
    let mut style = config.style.clone();
    let mut style_explicit = false;
    let mut rest = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" if i + 1 < args.len() => {
                profile = args[i + 1].clone();
                profile_explicit = true;
                i += 2;
            }
            "--style" if i + 1 < args.len() => {
                style = args[i + 1].clone();
                style_explicit = true;
                i += 2;
            }
            "--prompt-layout" if i + 1 < args.len() => {
                prompt_layout = match args[i + 1].as_str() {
                    "stable" => crate::config::PromptLayout::Stable,
                    "legacy" => crate::config::PromptLayout::Legacy,
                    _ => prompt_layout,
                };
                prompt_layout_explicit = true;
                i += 2;
            }
            _ => {
                rest.push(args[i].clone());
                i += 1;
            }
        }
    }
    ParsedProfileStyle {
        profile,
        profile_explicit,
        prompt_layout,
        prompt_layout_explicit,
        style,
        style_explicit,
        rest,
    }
}

pub fn expand_goal_references(goal: &str, config: &Config) -> anyhow::Result<String> {
    let mut out = goal.to_string();
    while let Some(start) = out.find("$(cat ") {
        let Some(end_rel) = out[start..].find(')') else {
            break;
        };
        let end = start + end_rel;
        let raw = out[start + "$(cat ".len()..end].trim();
        let path = crate::tools::path_guard::resolve_existing(&config.workspace_root, raw)?;
        let content = std::fs::read_to_string(path)?;
        out.replace_range(start..=end, &content);
    }
    Ok(out)
}

/// Reject a goal-less planning command before it reaches the provider.
///
/// Mirrors the direct CLI, which rejects `--ultra-plan` without a trailing goal
/// (`config::required_goal`). Without this, `/ultra-plan` would send
/// `Goal: (none)` to the planner and fail only at the provider.
fn require_slash_goal(goal: &str, command: &str) -> anyhow::Result<()> {
    if goal.trim().is_empty() {
        bail!("{command} requires a goal; usage: {command} <goal>");
    }
    Ok(())
}

pub fn parse_words(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for ch in input.chars() {
        match ch {
            '"' => quoted = !quoted,
            ' ' | '\t' if !quoted => {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(ch),
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

pub fn parse_inline_request(input: &str) -> anyhow::Result<ParsedInlineRequest> {
    let words = parse_words(input);
    let mut request = Vec::new();
    let mut pack = None;
    let mut index = 0;
    while index < words.len() {
        if words[index] != "--pack" {
            request.push(words[index].clone());
            index += 1;
            continue;
        }
        let selector = words
            .get(index + 1)
            .filter(|value| !value.starts_with("--"))
            .ok_or_else(|| anyhow::anyhow!("--pack requires <id@version>"))?;
        if pack.replace(selector.clone()).is_some() {
            bail!("--pack may be specified only once");
        }
        index += 2;
    }
    if request.is_empty() {
        bail!("a request is required before Gate 1");
    }
    Ok(ParsedInlineRequest {
        request: request.join(" "),
        pack,
    })
}

#[cfg(test)]
pub(crate) fn install_test_panic_hook() -> impl Drop {
    install_panic_hook(Arc::new(Mutex::new(None)))
}

/// Test-only: installs the slash panic hook and returns a reader for what it
/// recorded, as `(message, location)`. Only panics whose message starts with
/// `prefix` reach the slash recorder, so other tests' threads cannot overwrite
/// the record.
#[cfg(test)]
pub(crate) fn install_test_panic_hook_with_record(
    prefix: &'static str,
) -> (impl Drop, impl Fn() -> Option<(String, String)>) {
    let diagnostic = Arc::new(Mutex::new(None));
    let record = record_panic_into(Arc::clone(&diagnostic));
    let guard = crate::cli_panic_boundary::PanicHookGuard::install(move |info| {
        if panic_payload_message(info.payload()).starts_with(prefix) {
            record(info);
        }
    });
    let read = move || {
        diagnostic
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .map(|recorded: PanicDiagnostic| (recorded.message, recorded.location))
    };
    (guard, read)
}

#[cfg(test)]
pub(crate) fn try_install_test_panic_hook() -> Option<impl Drop> {
    crate::cli_panic_boundary::PanicHookGuard::try_install(record_panic_into(Arc::new(Mutex::new(
        None,
    ))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{AssistantReply, ChatClient};
    use crate::state::ConversationMessage;
    use crate::tools::registry::ToolSpec;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Clone)]
    struct DummyClient;

    impl ChatClient for DummyClient {
        fn label(&self) -> &str {
            "dummy"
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
            Ok(AssistantReply::text("unused"))
        }
    }

    #[derive(Clone)]
    struct CountingClient {
        calls: Arc<AtomicUsize>,
    }

    impl ChatClient for CountingClient {
        fn label(&self) -> &str {
            "counting"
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
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(AssistantReply::text("unexpected"))
        }
    }

    fn config() -> Config {
        Config {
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
        }
    }

    #[test]
    fn slash_command_parse_quoted_prompt() {
        let words = parse_words(r#"/ultra-plan-run --profile nextjs "3011 port app""#);
        assert_eq!(words[0], "/ultra-plan-run");
        assert_eq!(words[2], "nextjs");
        assert_eq!(words[3], "3011 port app");
    }

    #[test]
    fn slash_command_parse_profile_style_and_goal() {
        let words = parse_words(r#"/plan-run --profile nextjs --style compact "3011 port app""#);
        let (profile, style, rest) = parse_profile_style(&words[1..], &config());
        assert_eq!(profile, "nextjs");
        assert_eq!(style, "compact");
        assert_eq!(rest, vec!["3011 port app"]);
    }

    #[test]
    fn inline_request_extracts_one_exact_pack_selector() {
        let parsed =
            parse_inline_request(r#"Python CLI の一覧を作る --pack "cli-assist@1.1.0""#).unwrap();
        assert_eq!(parsed.request, "Python CLI の一覧を作る");
        assert_eq!(parsed.pack.as_deref(), Some("cli-assist@1.1.0"));

        assert!(parse_inline_request("依頼 --pack").is_err());
        assert!(
            parse_inline_request("依頼 --pack cli-assist@1.0.0 --pack cli-assist@1.1.0").is_err()
        );
    }

    #[test]
    fn parse_slash_uses_config_defaults() {
        let parsed = parse_slash("/plan-run goal", &config()).unwrap();
        assert_eq!(parsed.profile, "generic");
        assert_eq!(parsed.prompt_layout, crate::config::PromptLayout::Stable);
        assert_eq!(parsed.style, "default");
        assert_eq!(parsed.goal, "goal");
    }

    #[test]
    fn parse_slash_accepts_prompt_layout_override() {
        let parsed = parse_slash("/ultra-plan-run --prompt-layout legacy goal", &config()).unwrap();
        assert_eq!(parsed.prompt_layout, crate::config::PromptLayout::Legacy);
        assert_eq!(parsed.goal, "goal");
    }

    #[test]
    fn parse_slash_infers_profile_from_goal_when_unset() {
        let parsed = parse_slash("/ultra-plan-run Web アプリを作って", &config()).unwrap();
        assert_eq!(parsed.profile, "nextjs");
        assert_eq!(
            parsed
                .profile_inference
                .expect("profile inference")
                .source
                .as_str(),
            "goal"
        );
    }

    #[test]
    fn parse_slash_explicit_generic_wins_over_inference() {
        let parsed = parse_slash(
            "/ultra-plan-run --profile generic Web アプリを作って",
            &config(),
        )
        .unwrap();
        assert_eq!(parsed.profile, "generic");
        assert!(parsed.profile_explicit);
        assert!(parsed.profile_inference.is_none());
    }

    #[test]
    fn help_lists_discovery_commands_and_interrupt_semantics() {
        let help = render_help();
        for expected in [
            "Session:",
            "Configuration:",
            "Planning and execution:",
            "Recovery and inspection:",
            "Diagnostics:",
            "/help [command] - show grouped commands or detailed command help",
            "/confirm <hash> - confirm and execute the reviewed Gate 1 card",
            "/model <id> - set the executor model for new Gate 1 cards",
            "/provider <name> - set the executor provider for new Gate 1 cards",
            "/profile <name> - set the profile for new Gate 1 cards",
            "/clear - clear the terminal screen",
            "/last - show the most recent REPL result again",
            "/ultra-plan-run <goal> - generate and run an UltraPlan",
            "/plan-run <goal> - generate and run a step plan",
            "/plan - show the active plan and current activity",
            "/runs - list recent runs and recovery availability",
            "/resume [run-id|yaml-path] - resume from a recovery UltraPlan",
            "/status - show effective configuration and readiness",
            "/doctor - diagnose configuration, providers, probes, and environment",
            "/packs - list compatible admitted and local packs",
            "/pack <id@version> - change the pack from Gate 4 and return to Gate 1",
            "/setup-interaction-probe - install the interaction readiness probe",
            "/exit or /quit - leave the TUI",
            "Footer: use --footer off to disable the fixed footer; breadcrumbs remain in scrollback.",
            "Running input: type and Backspace edit pending input; Enter queues up to 10 lines (4096 bytes each).",
            "Multi-line input: end a line with \\ or leave a double quote open; Enter continues at the ... prompt. Submit with quotes closed and no trailing \\.",
            "Interrupt: Ctrl-C always interrupts; Esc clears non-empty pending input, otherwise interrupts; a repeated interrupt force-finalizes.",
        ] {
            assert!(help.contains(expected), "{help}");
        }
    }

    #[test]
    fn slash_registry_is_the_help_and_alias_source() {
        assert_eq!(SLASH_COMMANDS.len(), 23);
        let help = render_help();
        for command in SLASH_COMMANDS {
            assert!(
                help.contains(&format!("{} - {}", command.help_usage, command.description)),
                "{help}"
            );
            assert_eq!(slash_command_spec(command.name), Some(command));
        }
        assert_eq!(
            slash_command_spec("/quit").map(|command| command.name),
            Some("/exit")
        );
    }

    #[test]
    fn detailed_help_accepts_bare_or_slash_command_topics() {
        let bare = render_command_help("model").unwrap();
        let slash = render_command_help("/model").unwrap();
        assert_eq!(bare, slash);
        assert!(bare.contains("### /model"), "{bare}");
        assert!(bare.contains("Usage: /model <id>"), "{bare}");
        assert!(bare.contains("Example: /model gpt-5.6-terra"), "{bare}");

        let alias = render_command_help("quit").unwrap();
        assert!(alias.contains("### /exit"), "{alias}");
        assert!(alias.contains("Aliases: /quit"), "{alias}");
        assert!(render_command_help("missing").is_err());
    }

    #[test]
    fn ordered_status_puts_current_execution_before_configuration() {
        let status = order_status_card(
            "### Status\n- Active command: /ultra-plan-run\n- Active Goal: app\n- Current phase: 2/3 implement\n- Current step: write [implement]\n- Current scope: implementing\n- Model: executor (flag)\n- Provider: ollama (flag)",
        );
        let current = status.find("#### Current execution").unwrap();
        let phase = status.find("- Current phase: 2/3 implement").unwrap();
        let active = status.find("- Active command: /ultra-plan-run").unwrap();
        let configuration = status.find("#### Session configuration").unwrap();
        let model = status.find("- Model:").unwrap();
        assert!(
            current < phase && phase < active && active < configuration && configuration < model
        );

        let idle = order_status_card("### Status\n- Model: executor (flag)");
        assert!(idle.contains("- Current phase: idle"), "{idle}");
        assert!(idle.contains("- Active command: none"), "{idle}");
    }

    #[test]
    fn packs_slash_uses_the_same_renderer_as_the_direct_cli_action() {
        let mut config = config();
        config.workspace_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        config.profile = "python-cli".to_string();
        config.profile_explicit = true;
        config.intent_override = Some(crate::config::IntentId::Create);
        let expected = crate::pack_actions::render_list("python-cli", "create", None).unwrap();
        let mut planner = DummyClient;
        let mut execution = DummyClient;
        let actual = handle_command(
            "/packs",
            &config,
            &mut planner,
            &mut execution,
            &crate::tui::NOOP_UI,
        )
        .unwrap();
        assert_eq!(actual, expected);
    }

    #[test]
    fn ultra_plan_execution_slashes_share_the_configured_recovery_limit() {
        let dir = tempfile::tempdir().unwrap();
        let recovery_path = dir.path().join("recovery.yaml");
        std::fs::write(
            &recovery_path,
            crate::planner::ultra_plan::render_ultra_plan(
                &crate::planner::ultra_plan::UltraPlan::deterministic(
                    "resume goal",
                    "generic",
                    "default",
                    "create",
                ),
            ),
        )
        .unwrap();
        for (index, command) in [
            "/ultra-plan-run goal".to_string(),
            "/run-ultra-plan missing.yaml".to_string(),
            "/resume recovery.yaml".to_string(),
        ]
        .into_iter()
        .enumerate()
        {
            let mut config = config();
            let events = dir.path().join(format!("slash-{index}.jsonl"));
            config.workspace_root = dir.path().to_path_buf();
            config.state_dir = dir.path().join(format!("state-{index}"));
            config.eval_events_path = Some(events.clone());
            config.max_iterations = 1;
            config.recovery_plan_auto_runs = 1;
            std::fs::create_dir_all(&config.state_dir).unwrap();
            let mut planner = DummyClient;
            let mut execution = DummyClient;
            let _ = handle_command(
                &command,
                &config,
                &mut planner,
                &mut execution,
                &crate::tui::NOOP_UI,
            );
            let emitted = std::fs::read_to_string(events).unwrap();
            assert!(
                emitted.contains("\"event\":\"recovery_plan_auto_run_configured\""),
                "{command}: {emitted}"
            );
        }
    }

    #[test]
    fn doctor_slash_command_renders_diagnostics_without_provider_calls() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let mut config = config();
        config.workspace_root = dir.path().to_path_buf();
        config.state_dir = state;
        config.provider = crate::config::Provider::Openai;
        config.planner_provider = crate::config::Provider::Openai;
        let mut planner = DummyClient;
        let mut execution = DummyClient;

        let output = handle_command(
            "/doctor",
            &config,
            &mut planner,
            &mut execution,
            &crate::tui::NOOP_UI,
        )
        .unwrap();

        assert!(output.starts_with("CommandAgent doctor:"), "{output}");
        assert!(output.contains("OpenAI key"), "{output}");
        assert!(output.contains("Playwright probe"), "{output}");
    }

    #[test]
    fn ultra_plan_without_a_goal_is_rejected_before_the_provider() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config();
        config.workspace_root = dir.path().to_path_buf();
        config.state_dir = dir.path().join("state");
        std::fs::create_dir_all(&config.state_dir).unwrap();

        let calls = Arc::new(AtomicUsize::new(0));
        let mut planner = CountingClient {
            calls: Arc::clone(&calls),
        };
        let mut execution = CountingClient {
            calls: Arc::clone(&calls),
        };

        let result = handle_command(
            "/ultra-plan",
            &config,
            &mut planner,
            &mut execution,
            &crate::tui::NOOP_UI,
        );

        assert!(result.is_err(), "an empty goal must be rejected");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "the planner provider must not be called for a goal-less /ultra-plan"
        );
        let error = result.unwrap_err().to_string();
        assert!(
            error.contains("requires a goal"),
            "the rejection must name the missing goal: {error}"
        );
    }

    #[test]
    fn unknown_slash_command_suggests_help() {
        let mut planner = DummyClient;
        let mut execution = DummyClient;
        let output = handle_command(
            "/hepl",
            &config(),
            &mut planner,
            &mut execution,
            &crate::tui::NOOP_UI,
        )
        .unwrap();

        assert_eq!(output.lines().count(), 2, "{output}");
        assert!(output.contains("Unknown command: /hepl"), "{output}");
        assert!(output.contains("Did you mean /help?"), "{output}");
    }

    const TODAY_CALLER_FIELDS: &[&str] = &[
        "action_hooks",
        "assurance_level",
        "assurance_reason",
        "browser_readiness_applicable",
        "browser_readiness_evidence_path",
        "browser_readiness_execution_status",
        "browser_readiness_status",
        "build_commit",
        "build_dirty",
        "build_timestamp",
        "command",
        "command_completion_state",
        "completion_contract_generated",
        "completion_contract_path",
        "completion_contract_path_merge_enabled",
        "completion_contract_verification_enabled",
        "completion_status",
        "contract_origin",
        "effective_profile",
        "event",
        "external_contract_checked",
        "external_contract_ok",
        "failure_kind",
        "final_acceptance_status",
        "interaction_evidence_applicable",
        "interaction_evidence_execution_status",
        "interaction_evidence_path",
        "interaction_evidence_status",
        "lifecycle_stage",
        "next_action",
        "occurred_at_epoch_ms",
        "ok",
        "planner_quality_issue_count",
        "planner_quality_warning_count",
        "planner_release_risk",
        "planner_repaired",
        "planner_retry_count",
        "planner_verify_normalization_count",
        "profile",
        "profile_inference_source",
        "profile_inferred",
        "prompt_layout",
        "recovery_next_action",
        "recovery_prompt_path",
        "recovery_ultra_plan_path",
        "release_gate_reasons",
        "release_gate_status",
        "release_quality_completion",
        "repl_status",
        "requested_port",
        "resumed_from",
        "runtime_acceptance_status",
        "schema_version",
        "session_status",
        "state_dimensions_changed",
        "status",
        "stop_reason",
        "suggested_recovery_command",
        "suggested_recovery_yaml_command",
        "task_status",
        "text_entry_target",
        "text_input_state_change",
        "time_profile",
        "time_profile_builds_ms",
        "time_profile_installs_ms",
        "time_profile_probe_ms",
        "time_profile_provider_eval_duration",
        "time_profile_provider_load_duration",
        "time_profile_provider_ms",
        "time_profile_provider_prompt_eval_duration",
        "time_profile_provider_total_duration",
        "time_profile_total_ms",
        "token_echoed",
        "typed_token",
    ];
    fn assert_same_time_shape(left: &serde_json::Value, right: &serde_json::Value, key: &str) {
        match (left, right) {
            (serde_json::Value::Null, serde_json::Value::Null)
            | (serde_json::Value::Bool(_), serde_json::Value::Bool(_))
            | (serde_json::Value::Number(_), serde_json::Value::Number(_))
            | (serde_json::Value::String(_), serde_json::Value::String(_)) => {}
            (serde_json::Value::Array(left), serde_json::Value::Array(right)) => {
                assert_eq!(left.len(), right.len(), "time array shape for {key}");
                for (left, right) in left.iter().zip(right) {
                    assert_same_time_shape(left, right, key);
                }
            }
            (serde_json::Value::Object(left), serde_json::Value::Object(right)) => {
                let mut left_keys: Vec<_> = left.keys().collect();
                let mut right_keys: Vec<_> = right.keys().collect();
                left_keys.sort();
                right_keys.sort();
                assert_eq!(left_keys, right_keys, "time object keys for {key}");
                for key in left_keys {
                    assert_same_time_shape(&left[key], &right[key], key);
                }
            }
            _ => panic!("time/duration field {key} changed shape: {left} vs {right}"),
        }
    }

    fn is_time_or_duration_field(key: &str) -> bool {
        key.contains("time_profile")
            || key.ends_with("_ms")
            || key.contains("duration")
            || matches!(
                key,
                "occurred_at_epoch_ms" | "timestamp" | "started_at" | "created_at"
            )
    }

    #[test]
    fn existing_caller_and_direct_builder_events_compare_with_time_shape_only() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let make_config = |events: &std::path::Path| {
            let mut cfg = config();
            cfg.workspace_root = workspace.clone();
            cfg.eval_events_path = Some(events.to_path_buf());
            cfg
        };
        let caller_events = workspace.join(".commandagent/runs/caller/events.jsonl");
        let direct_events = workspace.join(".commandagent/runs/direct/events.jsonl");
        let caller_cfg = make_config(&caller_events);
        let direct_cfg = make_config(&direct_events);
        let result: anyhow::Result<String> = Err(anyhow::anyhow!("same failure"));
        emit_tui_command_stop(&caller_cfg, "/ultra-plan-run", &result);
        emit_tui_command_stop_with_status(
            &direct_cfg,
            "/ultra-plan-run",
            &result,
            TuiTerminalStatus::Failed,
            "repl_ready",
            "ready",
        );
        let caller = std::fs::read_to_string(&caller_events)
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|event| event["event"] == "tui_command_stop")
            .expect("caller stop event");
        let direct = std::fs::read_to_string(&direct_events)
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|event| event["event"] == "tui_command_stop")
            .expect("direct stop event");
        let caller_map = caller.as_object().unwrap();
        let direct_map = direct.as_object().unwrap();
        let mut caller_keys: Vec<_> = caller_map.keys().map(String::as_str).collect();
        let mut direct_keys: Vec<_> = direct_map.keys().map(String::as_str).collect();
        caller_keys.sort_unstable();
        direct_keys.sort_unstable();
        assert_eq!(caller_keys, direct_keys);
        assert_eq!(caller_keys, TODAY_CALLER_FIELDS);
        for key in caller_keys {
            if is_time_or_duration_field(key) {
                assert_same_time_shape(&caller[key], &direct[key], key);
            } else {
                assert_eq!(caller[key], direct[key], "field {key} changed");
            }
        }
        assert_eq!(caller["session_status"], "repl_ready");
        assert_eq!(caller["repl_status"], "ready");
        assert!(caller["time_profile"].is_object());
        assert!(caller["time_profile_total_ms"].is_number());
    }

    #[test]
    fn tui_command_stop_marks_generic_completion_reduced_assurance() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        let events = workspace.join(".anvil/runs/test/events.jsonl");
        std::fs::create_dir_all(events.parent().unwrap()).unwrap();
        let mut cfg = config();
        cfg.workspace_root = workspace;
        cfg.eval_events_path = Some(events.clone());

        let result: anyhow::Result<String> = Ok("done".to_string());
        let projection = emit_tui_command_stop(&cfg, "/ultra-plan-run", &result);

        assert_eq!(projection.assurance_level, "reduced");
        assert_eq!(projection.task_status, "completed (reduced assurance)");
        let event_text = std::fs::read_to_string(&events).unwrap();
        assert!(event_text.contains(r#""assurance_level":"reduced""#));
        assert!(event_text.contains(r#""task_status":"completed (reduced assurance)""#));
        let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
        assert!(summary.contains(
            "Assurance: reduced (generic profile — no capability contract, no behavioral verification)"
        ));
    }

    #[test]
    fn tui_command_stop_preserves_generic_static_assurance() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        let events = workspace.join(".anvil/runs/test/events.jsonl");
        std::fs::create_dir_all(events.parent().unwrap()).unwrap();
        let mut cfg = config();
        cfg.workspace_root = workspace;
        cfg.eval_events_path = Some(events.clone());
        crate::eval_events::emit(
            cfg.eval_events_path.as_deref(),
            serde_json::json!({
                "event": "ultra_final_acceptance",
                "runtime_acceptance_status": "pass",
                "final_acceptance_status": "full_success",
                "release_gate_status": "pass",
                "assurance_level": "static",
                "assurance_reason": crate::eval_events::GENERIC_STATIC_ASSURANCE_REASON,
            }),
        );

        let result: anyhow::Result<String> = Ok("done".to_string());
        let projection = emit_tui_command_stop(&cfg, "/ultra-plan-run", &result);

        assert_eq!(projection.assurance_level, "static");
        assert_eq!(projection.task_status, "completed (static assurance)");
        let event_text = std::fs::read_to_string(&events).unwrap();
        assert!(event_text.contains(r#""assurance_level":"static""#));
        assert!(event_text.contains(r#""task_status":"completed (static assurance)""#));
        let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
        assert!(summary.contains(
            "Assurance: static (generic profile — minimal interactive contract verified statically; no behavioral verification)"
        ));
    }

    #[test]
    fn tui_command_stop_preserves_known_profile_from_early_death_events() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        let events = workspace.join(".anvil/runs/test/events.jsonl");
        std::fs::create_dir_all(events.parent().unwrap()).unwrap();
        let mut cfg = config();
        cfg.workspace_root = workspace;
        cfg.eval_events_path = Some(events.clone());
        crate::eval_events::emit(
            cfg.eval_events_path.as_deref(),
            serde_json::json!({
                "event": "tui_command_start",
                "command": "/ultra-plan-run",
                "profile": "nextjs",
            }),
        );
        crate::eval_events::emit(
            cfg.eval_events_path.as_deref(),
            serde_json::json!({
                "event": "ultra_context_initialized",
                "profile": "nextjs",
                "requested_port": "3011 (goal)",
            }),
        );

        let result: anyhow::Result<String> =
            Err(anyhow::anyhow!("invalid StepPlan after corrective retries"));
        let projection = emit_tui_command_stop(&cfg, "/ultra-plan-run", &result);

        assert_eq!(projection.effective_profile, "nextjs");
        assert_eq!(projection.assurance_level, "partial");
        assert_eq!(projection.assurance_reason, "acceptance_not_full_success");
        let event_text = std::fs::read_to_string(&events).unwrap();
        let tui_stop = event_text
            .lines()
            .rfind(|line| line.contains(r#""event":"tui_command_stop""#))
            .unwrap();
        assert!(
            tui_stop.contains(r#""effective_profile":"nextjs""#),
            "{tui_stop}"
        );
        assert!(
            tui_stop.contains(r#""assurance_level":"partial""#),
            "{tui_stop}"
        );
        assert!(
            tui_stop.contains(r#""assurance_reason":"acceptance_not_full_success""#),
            "{tui_stop}"
        );
        assert!(!tui_stop.contains("generic_profile_reduced_assurance"));
        let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
        assert!(summary.contains("Effective profile: nextjs"), "{summary}");
        assert!(!summary.contains("Assurance: reduced"), "{summary}");
    }

    /// Issue #1062: the TUI's terminal writer records the same event sequence at 0 ms and at a
    /// positive total: exactly one `time_profile` right after the stop, on success, failure and
    /// interruption. Only the measured value differs; an unobserved value stays null.
    #[test]
    fn a_tui_run_records_the_same_event_sequence_at_0_and_7_ms_after_each_stop() {
        for result in [
            Ok("done".to_string()),
            Err(anyhow::anyhow!("provider failed")),
            Err(anyhow::anyhow!("interrupted by user")),
        ] {
            let mut sequences: Vec<Vec<String>> = Vec::new();
            for duration_ms in [0_u64, 7] {
                let dir = tempfile::tempdir().unwrap();
                let workspace = dir.path().join("workspace");
                let events = workspace.join(".anvil/runs/test/events.jsonl");
                std::fs::create_dir_all(events.parent().unwrap()).unwrap();
                let mut cfg = config();
                cfg.workspace_root = workspace;
                cfg.eval_events_path = Some(events.clone());
                crate::eval_events::emit(
                    cfg.eval_events_path.as_deref(),
                    serde_json::json!({
                        "event": "provider_turn_duration",
                        "caller_scope": "executor",
                        "duration_ms": duration_ms,
                    }),
                );

                emit_tui_command_stop(&cfg, "/plan-steps", &result);

                let recorded: Vec<serde_json::Value> = std::fs::read_to_string(&events)
                    .unwrap()
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect();
                let names: Vec<String> = recorded
                    .iter()
                    .map(|event| event["event"].as_str().unwrap().to_string())
                    .collect();
                let stop = names
                    .iter()
                    .position(|name| name == "tui_command_stop")
                    .unwrap();
                assert_eq!(
                    names[stop + 1],
                    "time_profile",
                    "at {duration_ms} ms: {names:?}"
                );
                assert_eq!(
                    names.iter().filter(|name| *name == "time_profile").count(),
                    1,
                    "at {duration_ms} ms: {names:?}"
                );
                let profile = &recorded[stop + 1];
                assert_eq!(profile["lifecycle_stage"], "tui_command");
                assert_eq!(profile["command"], "/plan-steps");
                assert_eq!(profile["profile"]["total_ms"], duration_ms);
                for key in [
                    "provider_prompt_eval_duration",
                    "provider_eval_duration",
                    "provider_load_duration",
                    "provider_total_duration",
                    "prompt_eval_count",
                    "eval_count",
                ] {
                    assert!(
                        profile["profile"][key].is_null(),
                        "at {duration_ms} ms: {key} is not null"
                    );
                }
                sequences.push(names);
            }
            assert_eq!(
                sequences[0], sequences[1],
                "the event sequence changed with the measured total"
            );
        }
    }

    #[test]
    fn data_early_failure_projection_matches_investigation_run_table() {
        let cases = [
            (
                "run1-script-not-generated",
                false,
                "failed",
                "data_profile_script_not_generated",
            ),
            (
                "run2-generated-and-run-outside-contract-probe",
                true,
                "static",
                "data_profile_probe_not_run",
            ),
            (
                "run3-generated-before-confinement-rejection",
                true,
                "static",
                "data_profile_probe_not_run",
            ),
            (
                "run4-generated-before-authority-denial",
                true,
                "static",
                "data_profile_probe_not_run",
            ),
        ];

        for (case, pipeline_generated, expected_level, expected_reason) in cases {
            let dir = tempfile::tempdir().unwrap();
            let workspace = dir.path().join("workspace");
            let events = workspace.join(".anvil/runs/test/events.jsonl");
            std::fs::create_dir_all(events.parent().unwrap()).unwrap();
            if pipeline_generated {
                std::fs::create_dir_all(workspace.join("pipeline")).unwrap();
                std::fs::write(workspace.join("pipeline/main.py"), "# generated\n").unwrap();
            }
            let mut cfg = config();
            cfg.workspace_root = workspace;
            cfg.eval_events_path = Some(events);
            cfg.profile = "data".to_string();
            cfg.profile_explicit = true;

            let result: anyhow::Result<String> = Err(anyhow::anyhow!("phase failed"));
            let projection = emit_tui_command_stop(&cfg, "/ultra-plan-run", &result);

            assert_eq!(projection.effective_profile, "data", "{case}");
            assert_eq!(projection.assurance_level, expected_level, "{case}");
            assert_eq!(projection.assurance_reason, expected_reason, "{case}");
        }
    }

    #[test]
    fn tui_command_stop_uses_phase_scoped_recovery_paths() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        let events = workspace.join(".anvil/runs/test/events.jsonl");
        let prompt_path = workspace.join(".anvil/repairs/repair-phase.md");
        let yaml_path = workspace.join(".anvil/plans/recovery-phase.yaml");
        std::fs::create_dir_all(events.parent().unwrap()).unwrap();
        let mut cfg = config();
        cfg.workspace_root = workspace.clone();
        cfg.eval_events_path = Some(events.clone());
        crate::eval_events::emit(
            cfg.eval_events_path.as_deref(),
            serde_json::json!({
                "event": "recovery_prompt_saved",
                "recovery_prompt_path": prompt_path.display().to_string(),
                "recovery_ultra_plan_path": yaml_path.display().to_string(),
                "suggested_recovery_command": format!("/ultra-plan-run --profile nextjs \"$(cat {})\"", prompt_path.display()),
                "suggested_recovery_yaml_command": format!("/run-ultra-plan {}", yaml_path.display()),
            }),
        );

        let result: anyhow::Result<String> = Err(anyhow::anyhow!("phase invariant failed"));
        let projection = emit_tui_command_stop(&cfg, "/ultra-plan-run", &result);

        assert_eq!(
            projection.recovery_prompt_path,
            ".anvil/repairs/repair-phase.md"
        );
        assert_eq!(
            projection.recovery_ultra_plan_path,
            ".anvil/plans/recovery-phase.yaml"
        );
        let event_text = std::fs::read_to_string(&events).unwrap();
        let tui_stop = event_text
            .lines()
            .rfind(|line| line.contains(r#""event":"tui_command_stop""#))
            .unwrap();
        assert!(
            tui_stop.contains(r#""recovery_prompt_path":".anvil/repairs/repair-phase.md""#),
            "{tui_stop}"
        );
        assert!(
            tui_stop.contains(r#""recovery_ultra_plan_path":".anvil/plans/recovery-phase.yaml""#),
            "{tui_stop}"
        );
        assert!(
            tui_stop.contains(&format!(
                r#""build_commit":"{}""#,
                crate::build_info::COMMIT
            )),
            "{tui_stop}"
        );
        assert!(tui_stop.contains(r#""suggested_recovery_command":"/ultra-plan-run"#));
        assert!(tui_stop.contains(r#""suggested_recovery_yaml_command":"/run-ultra-plan"#));
    }

    #[test]
    fn tui_command_stop_keeps_control_recovery_after_treatment_rejection() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        let events = workspace.join(".anvil/runs/test/events.jsonl");
        std::fs::create_dir_all(events.parent().unwrap()).unwrap();
        let mut cfg = config();
        cfg.workspace_root = workspace;
        cfg.eval_events_path = Some(events.clone());
        for event in [
            serde_json::json!({
                "event": "recovery_prompt_saved",
                "phase_id": "verify-recovery",
                "recovery_prompt_path": ".commandagent/repairs/control.md",
                "recovery_ultra_plan_path": ".commandagent/plans/control.yaml",
                "suggested_recovery_command": "/ultra-plan-run control",
                "suggested_recovery_yaml_command": "/run-ultra-plan .commandagent/plans/control.yaml",
            }),
            serde_json::json!({
                "event": "recovery_plan_auto_run_start",
                "recovery_plan_auto_run_current": 1,
                "recovery_ultra_plan_path": ".commandagent/plans/control.yaml",
                "recovery_treatment_path": ".commandagent/recovery-treatments/attempt-1/workspace",
            }),
            serde_json::json!({
                "event": "recovery_prompt_saved",
                "phase_id": "verify-recovery",
                "recovery_prompt_path": ".commandagent/recovery-treatments/attempt-1/workspace/.commandagent/repairs/treatment.md",
                "recovery_ultra_plan_path": ".commandagent/recovery-treatments/attempt-1/workspace/.commandagent/plans/treatment.yaml",
                "suggested_recovery_command": "/ultra-plan-run treatment",
                "suggested_recovery_yaml_command": "/run-ultra-plan .commandagent/recovery-treatments/attempt-1/workspace/.commandagent/plans/treatment.yaml",
            }),
            serde_json::json!({
                "event": "recovery_control_retained",
                "recovery_plan_auto_run_current": 1,
            }),
            serde_json::json!({
                "event": "recovery_promotion_decision",
                "recovery_plan_auto_run_current": 1,
                "decision": "rejected",
            }),
        ] {
            crate::eval_events::emit(cfg.eval_events_path.as_deref(), event);
        }

        let result: anyhow::Result<String> = Err(anyhow::anyhow!("treatment rejected"));
        let projection = emit_tui_command_stop(&cfg, "/ultra-plan-run", &result);

        assert_eq!(
            projection.recovery_ultra_plan_path,
            ".commandagent/plans/control.yaml"
        );
        assert_eq!(
            projection.suggested_recovery_yaml_command,
            "/run-ultra-plan .commandagent/plans/control.yaml"
        );
        let stop: serde_json::Value = std::fs::read_to_string(events)
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .rfind(|event: &serde_json::Value| event["event"] == "tui_command_stop")
            .unwrap();
        assert_eq!(
            stop["recovery_ultra_plan_path"],
            ".commandagent/plans/control.yaml"
        );
    }

    #[test]
    fn tui_command_stop_reports_interaction_unverified_as_partial() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        let events = workspace.join(".anvil/runs/test/events.jsonl");
        std::fs::create_dir_all(events.parent().unwrap()).unwrap();
        let mut cfg = config();
        cfg.workspace_root = workspace;
        cfg.eval_events_path = Some(events.clone());
        crate::eval_events::emit(
            cfg.eval_events_path.as_deref(),
            serde_json::json!({
                "event": "ultra_final_acceptance",
                "profile": "nextjs",
                "effective_profile": "nextjs",
                "contract_origin": "promoted_union",
                "runtime_acceptance_status": "pass",
                "final_acceptance_status": "partial",
                "release_gate_status": "partial",
                "release_gate_reasons": [
                    "interaction_unverified:probe_unavailable",
                    crate::minimal_loop::interaction_probe::INTERACTION_PROBE_SETUP_REMEDIATION
                ],
                "browser_readiness_applicable": true,
                "browser_readiness_execution_status": "performed",
                "browser_readiness_status": "passed",
                "browser_readiness_evidence_path": "browser-readiness.json",
                "interaction_evidence_applicable": true,
                "interaction_evidence_execution_status": "unavailable",
                "interaction_evidence_status": "unavailable:playwright_not_installed",
                "interaction_evidence_path": "",
                "completion_contract_verification_enabled": true,
                "completion_contract_path_merge_enabled": true,
                "external_contract_checked": true,
                "external_contract_ok": true,
            }),
        );

        let result: anyhow::Result<String> = Ok("ultra-plan-run complete".to_string());
        let projection = emit_tui_command_stop(&cfg, "/ultra-plan-run", &result);

        assert_eq!(projection.release_gate, "partial");
        assert_eq!(projection.task_status, "partial (interaction unverified)");
        assert_eq!(
            projection.next_action,
            "run_setup_interaction_probe_to_enable_interaction_release_checks"
        );
        let event_text = std::fs::read_to_string(&events).unwrap();
        let tui_stop = event_text
            .lines()
            .rfind(|line| line.contains(r#""event":"tui_command_stop""#))
            .unwrap();
        assert!(tui_stop.contains(r#""status":"partial""#), "{tui_stop}");
        assert!(
            tui_stop.contains(r#""task_status":"partial (interaction unverified)""#),
            "{tui_stop}"
        );
        assert!(
            tui_stop.contains(r#""effective_profile":"nextjs""#),
            "{tui_stop}"
        );
        assert!(
            tui_stop.contains(r#""contract_origin":"promoted_union""#),
            "{tui_stop}"
        );
        assert!(
            tui_stop.contains(r#""browser_readiness_applicable":true"#),
            "{tui_stop}"
        );
        assert!(
            tui_stop.contains(r#""browser_readiness_execution_status":"performed""#),
            "{tui_stop}"
        );
        assert!(
            tui_stop.contains(r#""interaction_evidence_applicable":true"#),
            "{tui_stop}"
        );
        assert!(
            tui_stop.contains(r#""interaction_evidence_execution_status":"unavailable""#),
            "{tui_stop}"
        );
        let summary = std::fs::read_to_string(events.with_file_name("summary.md")).unwrap();
        assert!(summary.contains("Status: partial"), "{summary}");
        assert!(
            summary.contains("interaction_unverified:probe_unavailable"),
            "{summary}"
        );
        assert!(
            summary.contains(
                crate::minimal_loop::interaction_probe::INTERACTION_PROBE_SETUP_REMEDIATION
            ),
            "{summary}"
        );
    }

    #[test]
    fn parses_user_ultra_plan_run_nextjs_command() {
        let parsed = parse_slash(
            "/ultra-plan-run --profile nextjs あなたが考える最高に面白くかっこいいスペースインベーダーゲームを3011ポートで起動可能なnext.jsアプリとして開発してください。",
            &config(),
        )
        .unwrap();
        assert_eq!(parsed.command, "/ultra-plan-run");
        assert_eq!(parsed.profile, "nextjs");
        assert_eq!(
            parsed.goal,
            "あなたが考える最高に面白くかっこいいスペースインベーダーゲームを3011ポートで起動可能なnext.jsアプリとして開発してください。"
        );
    }

    #[test]
    fn slash_hook_records_every_thread_and_forwards_only_other_threads() {
        let sentinel = crate::cli_panic_boundary::TestPanicHookSentinel::install();
        let (guard, read) = install_test_panic_hook_with_record("slash hook test:");

        // Assertions wait until the guard is gone: a guard cannot be removed from
        // a panicking thread.
        let _ = std::thread::spawn(|| panic!("slash hook test: other thread")).join();
        let after_other_thread = read();
        let owner = std::panic::catch_unwind(|| panic!("slash hook test: owner thread"));
        let after_owner_thread = read();
        drop(guard);

        assert!(owner.is_err());
        assert_eq!(sentinel.seen("slash hook test: other thread"), 1);
        assert_eq!(sentinel.seen("slash hook test: owner thread"), 0);
        let (message, location) = after_other_thread.unwrap();
        assert_eq!(message, "slash hook test: other thread");
        assert!(location.contains("slash.rs"), "{location}");
        let (message, location) = after_owner_thread.unwrap();
        assert_eq!(message, "slash hook test: owner thread");
        assert!(location.contains("slash.rs"), "{location}");
        assert!(sentinel.is_installed());
    }
}

#[cfg(test)]
mod declared_verify_survival_tests {
    use clap::Parser;

    use super::{TuiCommandCompletionGuard, declared_verify_command_refusal};
    use crate::cli::Cli;
    use crate::config::Config;

    fn declared_config(root: &std::path::Path) -> Config {
        Config::from_cli(Cli::parse_from([
            "commandagent",
            "--no-preset",
            "--cwd",
            root.to_str().unwrap(),
            "--provider",
            "ollama",
            "--model",
            "m",
            "--planner-provider",
            "ollama",
            "--planner-model",
            "m",
            "--verify-cmd",
            "cargo test",
        ]))
        .unwrap()
    }

    #[test]
    fn slash_dispatch_clone_keeps_the_declaration() {
        let root = tempfile::tempdir().unwrap();
        let config = declared_config(root.path());
        let expected = config.field_sources.declared_verify.clone();
        assert!(expected.is_active());

        let mut dispatch_config = config.clone();
        dispatch_config.profile = "generic".to_string();
        dispatch_config.profile_explicit = true;
        dispatch_config.profile_inference = None;
        assert_eq!(dispatch_config.field_sources.declared_verify, expected);

        let guard = TuiCommandCompletionGuard::new(&dispatch_config, "/ultra-plan-run x");
        assert_eq!(guard.config.field_sources.declared_verify, expected);
    }

    #[test]
    fn declaration_refuses_unsupported_repl_commands() {
        let root = tempfile::tempdir().unwrap();
        let config = declared_config(root.path());
        for line in [
            "/plan-run build an app",
            "/run-plan plan.yaml",
            "/run-ultra-plan plan.yaml",
            "/resume",
            "/ultra-plan-run --profile nextjs build an app",
        ] {
            assert!(
                declared_verify_command_refusal(line, &config).is_some(),
                "{line} should be refused"
            );
        }
        assert!(declared_verify_command_refusal("/ultra-plan-run build an app", &config).is_none());
    }
}
