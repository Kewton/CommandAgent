//! CommandAgent's CLI runtime and reusable planning/execution components.
//!
//! [`run`] is the top-level CLI entry point. Callers that consume run evidence
//! may continue to use [`eval_events::emit`] with `serde_json::Value`; internal
//! lifecycle producers use typed schemas before crossing that compatible
//! boundary. Minimal-loop failures expose structured contract data through
//! [`minimal_loop::loop_run::RunSessionErrorContext`] without requiring callers
//! to parse display text.

#![recursion_limit = "256"]

pub mod bounded_process;
pub mod build_info;
pub mod cli;
mod cli_artifacts;
mod cli_completion;
mod cli_config_template;
mod cli_pack;
mod cli_panic_boundary;
mod completion_metadata;
pub mod config;
mod direct_action_dispatch;
pub mod doctor;
pub mod env_compat;
pub mod eval_events;
mod evidence_envelope;
#[cfg(test)]
#[path = "../tests/support/exec_fixture.rs"]
pub(crate) mod exec_fixture;
#[cfg(test)]
pub(crate) mod exec_fixture_copy;
mod extension_inventory;
pub mod fetch_probe;
#[cfg(test)]
mod guide_examples_tests;
mod headless_summary;
pub mod minimal_loop;
pub mod mode;
pub mod model_probe;
mod node_failure;
mod onboarding;
mod openai_model;
mod operator_check;
mod pack_actions;
pub mod planner;
pub mod preflight;
pub mod provider_call;
pub mod provider_cli;
pub mod providers;
pub mod repl;
mod run_trace;
pub mod runs;
pub mod runtime_paths;
pub mod sensitive_data;
pub mod startup_credentials;
pub mod state;
pub(crate) mod structured_budget;
pub use structured_budget::entry::refuse_unmetered_gui_send;
pub mod time_profile;
pub mod tools;
pub mod tui;
pub mod util;
pub mod verification;
pub mod verification_spec;
pub mod workflow;
mod workspace_lock;

use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Context;
use clap::builder::StyledStr;
use clap::error::{ContextKind, ContextValue, ErrorFormatter};
use cli::Cli;
use config::{Action, Config};
use sensitive_data::{RedactionMode, TerminalRedaction};
use serde_json::json;
use signal_hook::consts::SIGINT;
use signal_hook::iterator::{Handle as SignalHandle, Signals};
use tui::OutputRenderer;
use tui::markdown::TerminalMarkdownRenderer;

pub fn install_process_panic_hook() {
    cli_panic_boundary::install_process_panic_hook();
}

struct PreformattedErrorFormatter;

impl ErrorFormatter for PreformattedErrorFormatter {
    fn format_error(error: &clap::error::Error<Self>) -> StyledStr {
        match error.get(ContextKind::Custom) {
            Some(ContextValue::StyledStr(text)) => text.clone(),
            _ => StyledStr::new(),
        }
    }
}

pub fn exit_with_redacted_clap_error(error: clap::Error, command: &clap::Command) -> ! {
    if !error.use_stderr() {
        error.exit();
    }
    let rendered = error.render().ansi().to_string();
    let safe = match sensitive_data::redact_argument_error_text(&rendered) {
        TerminalRedaction::Redacted(text) => text,
        TerminalRedaction::Unavailable(sentence) => format!("error: {sentence}"),
    };
    let mut replacement =
        clap::error::Error::<PreformattedErrorFormatter>::new(error.kind()).with_cmd(command);
    replacement.insert(
        ContextKind::Custom,
        ContextValue::StyledStr(StyledStr::from(safe)),
    );
    replacement.exit();
}

pub fn exit_with_gui_server_error(error: &anyhow::Error) -> ! {
    let raw = format!("Error: {error:?}");
    let line = match sensitive_data::redact_terminal_text(&raw, RedactionMode::FinalError) {
        TerminalRedaction::Redacted(text) => text,
        TerminalRedaction::Unavailable(sentence) => format!("Error: {sentence}"),
    };
    write_terminal_stderr_line(&line);
    std::process::exit(1);
}

fn write_terminal_stderr_line(line: &str) {
    let _ = writeln!(std::io::stderr().lock(), "{line}");
}

pub fn write_final_cli_error_line(error: &anyhow::Error) {
    let line = if let Some(panic) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<cli_panic_boundary::InternalPanicError>())
    {
        format!("error: {panic}")
    } else {
        let raw = format!("error: {error:#}");
        match sensitive_data::redact_terminal_text(&raw, RedactionMode::FinalError) {
            TerminalRedaction::Redacted(text) => text,
            TerminalRedaction::Unavailable(sentence) => format!("error: {sentence}"),
        }
    };
    write_terminal_stderr_line(&line);
}

pub fn run(cli: Cli) -> anyhow::Result<()> {
    run_with_provider_options(cli, config::ProviderCliOptions::default())
}

pub fn run_with_provider_options(
    cli: Cli,
    provider_options: config::ProviderCliOptions,
) -> anyhow::Result<()> {
    minimal_loop::kev_client::set_cli_kev_enabled(cli.enable_kev);
    let _tool_allow_policy = tools::allow_policy::install(cli.yes, &cli.allow);
    let _trace = run_trace::install(cli.trace);
    if extension_inventory::run_if_requested(&cli)? {
        return Ok(());
    }
    if pack_actions::run_if_requested(&cli)? {
        return Ok(());
    }
    if let Some(shell) = cli.completions {
        let stdout = std::io::stdout();
        return cli_artifacts::write_completions(shell, &mut stdout.lock());
    }
    if cli.generate_man {
        let stdout = std::io::stdout();
        return cli_artifacts::write_man_page(&mut stdout.lock())
            .context("failed to write commandagent man page");
    }
    if cli.init_config {
        let path = cli_config_template::create(&cli)?;
        println!("created config template at {}", path.display());
        return Ok(());
    }
    if cli.init && onboarding::run_explicit_init(&cli, &provider_options)? {
        return Ok(());
    }
    if let Some(path) = cli.validate_plan.as_deref() {
        let workspace_root = cli
            .cwd
            .clone()
            .unwrap_or(std::env::current_dir().context("failed to read current directory")?)
            .canonicalize()
            .context("failed to canonicalize workspace root")?;
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            workspace_root.join(path)
        };
        let validation = planner::plan::validate_plan_file(&path, &workspace_root)?;
        println!("{}", validation.render_success(&path));
        return Ok(());
    }
    if let Some(path) = cli.validate_manifest.as_deref() {
        planner::profile_manifest::commands::validate_file(path)?;
        println!("valid external profile manifest: {}", path.display());
        return Ok(());
    }
    if let Some(id) = cli.init_profile.as_deref() {
        let extension_root = cli
            .extension_root
            .as_deref()
            .context("--init-profile requires --extension-root")?;
        let path = planner::profile_manifest::commands::init_profile(extension_root, id)?;
        println!("created profile manifest at {}", path.display());
        return Ok(());
    }
    let workspace_scope_arg = cli.workspace_scope;
    if cli.doctor {
        let _doctor_scope = tools::workspace_scope::install_scope_only(workspace_scope_arg);
        return doctor::run_cli_with_provider_options(cli, provider_options);
    }
    if cli.operator_check {
        let _operator_scope = tools::workspace_scope::install_scope_only(workspace_scope_arg);
        return operator_check::run_cli(cli, provider_options);
    }
    if onboarding::run_bare_prompt(&cli, &provider_options)? {
        return Ok(());
    }
    let pack_cli = cli.clone();
    let summary_json = cli.summary_json;
    let sandbox_mode = cli.sandbox;
    let cli_lang = cli.lang;
    structured_budget::entry::refuse_sandbox_off(sandbox_mode)
        .map_err(|refusal| cli_argument_error(refusal.into()))?;
    tools::workspace_scope::refuse_start_combination(
        workspace_scope_arg,
        sandbox_mode,
        structured_budget::entry::selected(),
    )
    .map_err(cli_argument_error)?;
    let request_pattern = cli.request_pattern;
    let mut config = Config::from_cli_with_provider_options(cli, provider_options)
        .map_err(cli_argument_error)?;
    tools::workspace_scope::refuse_state_dir_conflict(
        workspace_scope_arg,
        &config.workspace_root,
        &config.state_dir,
    )
    .map_err(cli_argument_error)?;
    let run_locale =
        crate::config::lang::resolve(&config.workspace_root, cli_lang).unwrap_or_default();
    let _workspace_scope_guard = tools::workspace_scope::install_for_run(
        workspace_scope_arg,
        &config,
        run_locale,
        &tools::output_spill::spill_root_from_env(),
    );
    for warning in tools::workspace_scope::env::warnings() {
        eprintln!("{warning}");
    }
    let container_scope = tools::workspace_scope::is_container();
    structured_budget::entry::refuse_a_control_named_as_key(&config)
        .and_then(|()| structured_budget::entry::refuse_a_control_the_start_takes())
        .map_err(|refusal| cli_argument_error(refusal.into()))?;
    let resolved_pack = cli_pack::resolve(&pack_cli, &config);
    tools::profile_tools::pre_run::refuse_before_cli_run(&config, &resolved_pack)
        .map_err(|refusal| cli_argument_error(refusal.into()))?;
    let _request_pattern = minimal_loop::request_pattern::install(
        &config.action,
        minimal_loop::request_pattern::settings(request_pattern, &config.workspace_root)
            .map_err(cli_argument_error)?,
    );
    // Only actions that can run model/verifier Bash need the OS write sandbox and
    // its per-run temp directory; read-only actions must not create one. The
    // guard removes the run temp directory on every exit path.
    let _sandbox_cleanup = action_uses_write_sandbox(&config.action).then(|| {
        tools::os_sandbox::install_with(
            sandbox_mode,
            &config.workspace_root,
            &config.state_dir,
            config.offline,
            tools::os_sandbox::dev_server_ports(
                &config.profile,
                crate::config::action_goal(&config.action),
            ),
        );
        if container_scope && let Some(run_tmp) = tools::os_sandbox::installed_run_tmp_dir() {
            tools::workspace_scope::set_run_tmp_dir(run_tmp);
        }
        if let Some(warning) = tools::os_sandbox::startup_warning() {
            eprintln!("{warning}");
        }
        tools::os_sandbox::cleanup_guard()
    });
    structured_budget::entry::open_for_run(action_uses_write_sandbox(&config.action), &mut config)
        .map_err(|refusal| cli_argument_error(refusal.into()))?;
    for profile in planner::extension_profiles::registered() {
        for warning in &profile.warnings {
            eprintln!("warning: {warning}");
        }
    }
    // A startup refusal is displayed before any display boundary exists, so it
    // is masked with the accepted config's registered scope here (Issue #1057).
    let pack = resolved_pack.map_err(cli_argument_error)?;
    // The REPL reads its Gate 1 and Gate 4 packs from the same roots its
    // `--pack` resolved from (Issue #1057). Hand it the resolved startup pack
    // before the guard installs it, so the REPL keeps one pack held for its life.
    let repl_pack_context = matches!(config.action, Action::Repl).then(|| {
        crate::tui::repl::pack_selection::ReplPackContext::from_cli(
            &pack_cli,
            &config,
            pack.clone(),
        )
    });
    let _pack_environment = cli_pack::RuntimeEnvironmentGuard::install(pack.as_ref())?;
    planner::artifact_contract_checks::preflight(&config.workspace_root, &config.profile)
        .map_err(|reason| cli_argument_error(anyhow::anyhow!(reason)))?;
    let summary_source = (summary_json && action_may_project_summary(&config.action)).then(|| {
        Arc::new(std::sync::Mutex::new(
            headless_summary::Source::from_config(&config, pack.as_ref()),
        ))
    });
    let result =
        run_resolved_config_with_summary(config, summary_source.clone(), repl_pack_context);
    if let Some(source) = summary_source {
        let source = headless_summary::lock_source(&source).clone();
        if source.has_persisted_events() || source.has_selected_pack() {
            println!("{}", headless_summary::render(&source));
        }
    }
    result
}

/// A command-line argument or configuration rejection raised before a run starts.
///
/// `cli_error_exit_code` maps this to exit `2`, which is the documented headless
/// contract for pre-run rejection: no run summary exists because nothing ran.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub(crate) struct CliArgumentError {
    message: String,
}

fn cli_argument_error(error: anyhow::Error) -> anyhow::Error {
    anyhow::Error::new(CliArgumentError {
        message: sensitive_data::scrub_everything(&format!("{error:#}")),
    })
}

pub fn cli_error_exit_code(error: &anyhow::Error) -> i32 {
    if let Some(exit) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<onboarding::WizardExit>())
    {
        return exit.code;
    }
    if error
        .chain()
        .any(|cause| cause.is::<cli_pack::PackCliError>() || cause.is::<CliArgumentError>())
    {
        2
    } else if error_is_interrupted(error) {
        130
    } else {
        1
    }
}

#[cfg(test)]
fn run_resolved_config(config: Config) -> anyhow::Result<()> {
    run_resolved_config_with_summary(config, None, None)
}

fn run_resolved_config_with_summary(
    config: Config,
    summary_source: Option<headless_summary::SourceHandle>,
    repl_pack_context: Option<crate::tui::repl::pack_selection::ReplPackContext>,
) -> anyhow::Result<()> {
    let _workspace_lock = action_uses_workspace_lock(&config.action)
        .then(|| {
            workspace_lock::acquire(&config.workspace_root, config.eval_events_path.as_deref())
        })
        .transpose()?;
    let _git_reporter = (!matches!(
        config.action,
        Action::Runs(_) | Action::UxDemo | Action::ModelProbe
    ))
    .then(|| tools::git_state::RunReporter::start(&config.workspace_root));
    let _exit_scope = crate::tui::repl::run_exit::SessionScope::enter(&config);
    cli_panic_boundary::catch_cli_run(&config, || {
        run_config(config.clone(), repl_pack_context, summary_source)
    })
}

pub(crate) fn run_resolved_config_for_workflow(config: Config) -> anyhow::Result<()> {
    // A child node gets its own session scope: its protected streams and run
    // records belong to the child, and the parent's records come back when the
    // child ends. SESSION is also the panic record target in
    // `cli_panic_boundary`.
    let _session_scope = crate::tui::repl::run_exit::SessionScope::enter(&config);
    // This runs *inside* the outer CLI panic boundary:
    // run_resolved_config_with_summary already wrapped the workflow invocation in
    // catch_cli_run, which holds the process-wide, non-reentrant PANIC_HOOK_LOCK for
    // the whole run. Re-entering catch_cli_run here makes the same thread re-lock that
    // mutex and self-deadlock. Run the resolved config directly; the outer boundary
    // still catches any panic raised by this child node run.
    //
    // The sandbox was installed once, in the parent's workspace. A child node runs
    // in its own origin workspace, so reconcile the installed sandbox with that
    // workspace first: when they differ the sandbox is recorded as not applied
    // (and `required` fails the node) instead of confining it to the wrong place.
    // When they match, this is a no-op.
    tools::os_sandbox::reconcile_workspace(&config.workspace_root);
    tools::profile_tools::pre_run::refuse_before_workflow_node(&config)
        .map_err(|refusal| cli_argument_error(refusal.into()))?;
    planner::artifact_contract_checks::preflight_for_workflow_node(
        &config.workspace_root,
        &config.profile,
    )
    .map_err(|reason| cli_argument_error(anyhow::anyhow!(reason)))?;
    run_config(config, None, None)
}

fn run_config(
    mut config: Config,
    repl_pack_context: Option<crate::tui::repl::pack_selection::ReplPackContext>,
    summary_source: Option<headless_summary::SourceHandle>,
) -> anyhow::Result<()> {
    if let Action::Workflow(definition, origin) = &config.action {
        return workflow::orchestrator::run_workflow(&config, definition, origin);
    }
    if let Action::Runs(request) = &config.action {
        println!(
            "{}",
            runs::render_runs_request(&config.workspace_root, request)?
        );
        return Ok(());
    }
    let _terminal_notification_guard = tui::terminal_notifications::install();
    let _presentation_guard = tui::presentation::install(&config);
    let records_run = action_records_run_evidence(&config.action);
    // Declared before the run start and stop so it drops after them, on every
    // exit path: a nested child gives the parent's destination back (Issue #773).
    let _sandbox_events_scope = records_run.then(|| {
        tools::os_sandbox::events_scope::EventsScope::enter(config.eval_events_path.clone())
    });
    if records_run {
        emit_run_start(&config);
    }
    if let Some(estimate) = tui::footer::startup_duration_estimate(&config) {
        eprintln!("{estimate}");
    }
    let direct_command_guard = if let Some(source) = summary_source.clone() {
        DirectCommandCompletionGuard::start_with_summary(&config, source)
    } else {
        DirectCommandCompletionGuard::start(&config)
    };
    if let Some(warning) =
        tools::approval::startup_warning(&config.action, config.yes, tui::terminal::stdin_is_tty())
    {
        eprintln!("{warning}");
    }
    #[cfg(test)]
    cli_panic_boundary::inject_test_fault_if_requested();
    let mut result = (|| -> anyhow::Result<()> {
        preflight::run_for_action(&config)?;
        let mut resolution = crate::providers::startup_model::PendingModelResolution::default();
        if crate::providers::startup_model::action_resolves_default_models(&config)
            && !crate::providers::startup_model::action_skips_model_wait(&config)
            && crate::providers::startup_model::resolve_pending_default_models(
                &mut config,
                &|| false,
                &mut resolution,
            )?
            && let Some(source) = summary_source.as_ref()
        {
            headless_summary::lock_source(source).refresh_model_metadata(&config);
        }
        crate::minimal_loop::declared_verify::startup(&config);
        direct_action_dispatch::run(
            &config,
            crate::repl::ReplStart {
                pack_context: repl_pack_context,
                summary_source,
            },
        )
    })();
    crate::minimal_loop::declared_verify::finalize_run(&config, &mut result);
    let refusal_prefix = match &result {
        Err(error) => tools::host_write::scope_refusal_prefix(
            &config.workspace_root,
            config.eval_events_path.as_deref(),
            &error.to_string(),
        ),
        Ok(()) => None,
    };
    if let Some(guard) = direct_command_guard.as_ref() {
        guard.finalize(&result);
    }
    if records_run {
        if crate::tui::repl::run_exit::has_protected_paths() {
            let end = match &result {
                Ok(()) => crate::tui::repl::run_exit::normal_end_or_exit(),
                Err(error) => crate::tui::repl::run_exit::EndKind::Error(error.to_string()),
            };
            crate::tui::repl::run_exit::finish_process(end);
        } else {
            emit_run_stop(&config, &result);
        }
    }
    result.map_err(|error| tools::host_write::attach_scope_refusal_prefix(error, refusal_prefix))
}

fn action_uses_workspace_lock(action: &Action) -> bool {
    !matches!(
        action,
        Action::Runs(_) | Action::UxDemo | Action::ModelProbe | Action::Doctor
    )
}

/// Whether the action can run model Bash or verifier commands, so it needs the OS
/// write sandbox and its per-run temp directory. Read-only actions do not, and
/// must not create a temp directory.
fn action_uses_write_sandbox(action: &Action) -> bool {
    !matches!(
        action,
        Action::Runs(_) | Action::UxDemo | Action::ModelProbe | Action::Doctor
    )
}

/// Whether the action starts and stops a run recorded in the event stream.
///
/// `--ux-demo` only renders a scripted demo, so it must not record run
/// start/stop events. `--runs` never reaches the recording points either.
fn action_records_run_evidence(action: &Action) -> bool {
    !matches!(action, Action::Runs(_) | Action::UxDemo)
}

/// Whether the action may project a headless summary at all.
///
/// `--ux-demo` reports a scripted interruption, not a run, so it never projects
/// a summary, even with `--summary-json`. A read-only `--runs` may still project
/// a resolved pack, which is run-independent evidence.
fn action_may_project_summary(action: &Action) -> bool {
    !matches!(action, Action::UxDemo)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirectCommandStatus {
    Completed,
    Partial,
    Failed,
    Interrupted,
}

impl DirectCommandStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Partial => "partial",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
        }
    }

    fn ok(self) -> bool {
        matches!(self, Self::Completed | Self::Partial)
    }

    fn failure_kind(self) -> &'static str {
        match self {
            Self::Completed | Self::Partial => "",
            Self::Failed => "direct_cli_command_failed",
            Self::Interrupted => "direct_cli_command_interrupted",
        }
    }
}

struct DirectCommandCompletionGuard {
    config: Config,
    command: String,
    finalized: Arc<AtomicBool>,
    signal_handle: Option<SignalHandle>,
    _signal_thread: Option<std::thread::JoinHandle<()>>,
}

impl DirectCommandCompletionGuard {
    fn start(config: &Config) -> Option<Self> {
        Self::start_inner(config, None)
    }

    fn start_with_summary(config: &Config, source: headless_summary::SourceHandle) -> Option<Self> {
        Self::start_inner(config, Some(source))
    }

    fn start_inner(
        config: &Config,
        summary_source: Option<headless_summary::SourceHandle>,
    ) -> Option<Self> {
        let command = direct_command_for_action(&config.action)?.to_string();
        tui::terminal_notifications::command_started();
        let finalized = Arc::new(AtomicBool::new(false));
        let mut signal_handle = None;
        let mut signal_thread = None;

        match Signals::new([SIGINT]) {
            Ok(mut signals) => {
                let handle = signals.handle();
                let signal_config = config.clone();
                let signal_command = command.clone();
                let signal_finalized = finalized.clone();
                let signal_workspace_scope = tools::workspace_scope::capture_summary_scope();
                signal_thread = Some(std::thread::spawn(move || {
                    let _summary_scope =
                        tools::workspace_scope::install_summary_scope(signal_workspace_scope);
                    // This product thread may project a headless summary or emit
                    // a stop event. Resolve the run's scope by events path so a
                    // non-installed thread still scrubs registered secrets.
                    if let Some(context) =
                        sensitive_data::active_for(signal_config.eval_events_path.as_deref())
                    {
                        sensitive_data::set_current(Some(context));
                    }
                    if signals.forever().next().is_some() {
                        if !signal_finalized.swap(true, Ordering::AcqRel) {
                            let mut stdout = std::io::stdout().lock();
                            let summary_for_interrupt = summary_source
                                .as_ref()
                                .map(|source| headless_summary::lock_source(source).clone());
                            if let Err(err) = finalize_interrupted_direct_command(
                                &signal_config,
                                &signal_command,
                                summary_for_interrupt.as_ref(),
                                &mut stdout,
                            ) {
                                eprintln!(
                                    "warning: failed to write interrupted headless summary: {err}"
                                );
                            }
                            // Keep stdout locked until exit so the JSON remains the final line.
                            std::process::exit(130);
                        }
                        // Another thread already finalized; still release the run temp
                        // directory, which `std::process::exit` would otherwise leak.
                        tools::os_sandbox::cleanup();
                        std::process::exit(130);
                    }
                }));
                signal_handle = Some(handle);
            }
            Err(err) => {
                eprintln!("warning: failed to install direct CLI SIGINT finalizer: {err}");
            }
        }

        Some(Self {
            config: config.clone(),
            command,
            finalized,
            signal_handle,
            _signal_thread: signal_thread,
        })
    }

    fn finalize(&self, result: &anyhow::Result<()>) {
        let status = match result {
            Ok(()) => DirectCommandStatus::Completed,
            Err(err) if error_is_interrupted(err) => DirectCommandStatus::Interrupted,
            Err(_) => DirectCommandStatus::Failed,
        };
        self.finalize_with_status(result, status);
    }

    fn finalize_with_status(&self, result: &anyhow::Result<()>, status: DirectCommandStatus) {
        #[cfg(test)]
        cli_panic_boundary::inject_test_finalizer_fault_if_requested();
        if self.finalized.swap(true, Ordering::AcqRel) {
            return;
        }
        emit_direct_command_stop_with_status(&self.config, &self.command, result, status);
    }
}

/// The work the direct-CLI SIGINT finalizer runs before `std::process::exit`,
/// which skips `Drop`: reap server children, emit the interrupted stop event,
/// write the interrupted headless summary, then release the run temp directory.
/// The cleanup always runs, even when the summary write fails, so the exit leaks
/// no temp directory.
fn finalize_interrupted_direct_command(
    config: &Config,
    command: &str,
    summary_source: Option<&headless_summary::Source>,
    output: &mut impl Write,
) -> std::io::Result<()> {
    let result: anyhow::Result<()> = Err(anyhow::anyhow!("interrupted by user"));
    bounded_process::reap_registered_server_children_for_workspace(
        config.eval_events_path.as_deref(),
        "direct_cli_sigint",
        &config.workspace_root,
    );
    emit_direct_command_stop_with_status(
        config,
        command,
        &result,
        DirectCommandStatus::Interrupted,
    );
    tui::terminal_notifications::finish_process();
    let write_result = write_interrupted_headless_summary(
        summary_source,
        config.eval_events_path.as_deref(),
        output,
    );
    tools::os_sandbox::cleanup();
    write_result.map(|_| ())
}

fn write_interrupted_headless_summary(
    source: Option<&headless_summary::Source>,
    events_path: Option<&std::path::Path>,
    output: &mut impl Write,
) -> std::io::Result<bool> {
    let Some(source) = source else {
        return Ok(false);
    };
    if events_path
        .is_none_or(|path| eval_events::terminal_report::read_events(Some(path)).is_empty())
    {
        return Ok(false);
    }
    let source = source
        .clone()
        .with_terminal_status(headless_summary::TerminalStatus::Interrupted)
        .with_exit_code(130);
    writeln!(output, "{}", headless_summary::render(&source))?;
    output.flush()?;
    Ok(true)
}

impl Drop for DirectCommandCompletionGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.signal_handle.take() {
            handle.close();
        }
        if self.finalized.load(Ordering::Acquire) {
            return;
        }
        let reason = if std::thread::panicking() {
            "internal_panic"
        } else {
            "direct CLI command exited before completion finalizer"
        };
        let result: anyhow::Result<()> = Err(anyhow::anyhow!(reason));
        if std::thread::panicking() {
            if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.finalize_with_status(&result, DirectCommandStatus::Failed);
            })) {
                cli_panic_boundary::report_secondary_panic(
                    "finalizing a panicking direct CLI command",
                    payload,
                );
            }
        } else {
            self.finalize_with_status(&result, DirectCommandStatus::Failed);
        }
    }
}

fn direct_command_for_action(action: &Action) -> Option<&'static str> {
    match action {
        Action::Repl | Action::Runs(_) | Action::UxDemo => None,
        Action::Prompt(_) => Some("--prompt"),
        Action::PlanSteps(_) => Some("--plan-steps"),
        Action::PlanRun(_) => Some("--plan-run"),
        Action::RunPlan(_) => Some("--run-plan"),
        Action::UltraPlan(_) => Some("--ultra-plan"),
        Action::UltraPlanRun(_) => Some("--ultra-plan-run"),
        Action::RunUltraPlan(_) => Some("--run-ultra-plan"),
        Action::SetupInteractionProbe => Some("--setup-interaction-probe"),
        Action::ModelProbe => Some("--model-probe"),
        Action::Doctor => Some("--doctor"),
        Action::Workflow(..) => Some("--workflow"),
    }
}

fn emit_direct_command_stop_with_status(
    config: &Config,
    command: &str,
    result: &anyhow::Result<()>,
    requested_status: DirectCommandStatus,
) -> eval_events::CompletionProjection {
    bounded_process::reap_registered_server_children_for_workspace(
        config.eval_events_path.as_deref(),
        "direct_cli_stop",
        &config.workspace_root,
    );
    let requested_ok = requested_status.ok();
    let mut completion_snapshot =
        eval_events::latest_completion_snapshot(config.eval_events_path.as_deref());
    completion_metadata::apply_config_completion_metadata(config, &mut completion_snapshot);
    let mut completion = eval_events::project_completion(requested_ok, &completion_snapshot);
    completion_metadata::apply_config_completion_projection(config, &mut completion);
    let terminal_status = effective_direct_status(requested_status, &completion);
    let ok = terminal_status.ok();
    let failure_kind = terminal_status.failure_kind();
    let stop_reason = direct_stop_reason_for_result(config, result, terminal_status);
    let event_projection = direct_event_projection_for_status(&completion, terminal_status);
    // Issue #1015: the wallet and the stages as they stand now, before the stop and the summary
    // that read them. Both the normal end and the SIGINT finalizer come through here.
    headless_summary::emit_end_of_run(config);
    let time_profile = time_profile::aggregate_event_path(config.eval_events_path.as_deref());
    let time_profile_event = time_profile.to_event_json();

    let mut stop_event = json!({
        "event": "tui_command_stop",
        "lifecycle_stage": "direct_cli_command",
        "command": command,
        "ok": ok,
        "status": terminal_status.as_str(),
        "build_commit": build_info::COMMIT,
        "build_dirty": build_info::dirty(),
        "build_timestamp": build_info::TIMESTAMP,
        "failure_kind": failure_kind,
        "stop_reason": stop_reason,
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
        "session_status": "process_exited",
        "repl_status": "not_applicable",
        "command_completion_state": &event_projection.command_completion,
        "runtime_acceptance_status": &completion.runtime_acceptance,
        "final_acceptance_status": &completion.final_acceptance,
        "release_gate_status": &completion.release_gate,
        "next_action": &event_projection.next_action,
        "recovery_next_action": &event_projection.next_action,
        "recovery_prompt_path": &completion.recovery_prompt_path,
        "recovery_ultra_plan_path": &completion.recovery_ultra_plan_path,
        "suggested_recovery_command": &completion.suggested_recovery_command,
        "suggested_recovery_yaml_command": &completion.suggested_recovery_yaml_command,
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
    eval_events::emit(config.eval_events_path.as_deref(), stop_event);
    // Issue #1062: one line for every stop, whatever the measured total, so the event sequence
    // does not depend on the clock.
    eval_events::emit(
        config.eval_events_path.as_deref(),
        time_profile::event_json("direct_cli_command", command, &time_profile),
    );
    eval_events::write_tui_command_completion_summary(
        config.eval_events_path.as_deref(),
        command,
        &stop_reason,
        failure_kind,
        terminal_status.as_str(),
        &completion,
    );
    if tui::terminal_summary::applies_to(command) {
        render_terminal_summary_card_to_stdout(
            config.eval_events_path.as_deref(),
            &stop_reason,
            &event_projection,
        );
    }
    event_projection
}

fn direct_stop_reason_for_result(
    config: &Config,
    result: &anyhow::Result<()>,
    terminal_status: DirectCommandStatus,
) -> String {
    match result {
        Ok(()) => "completed".to_string(),
        Err(err) => {
            let raw = err.to_string();
            let prefixed = tools::host_write::prefix_scope_refusal(
                &config.workspace_root,
                config.eval_events_path.as_deref(),
                &raw,
            );
            let reason = eval_events::render_stop_reason_text(&prefixed);
            if terminal_status == DirectCommandStatus::Interrupted && reason.trim().is_empty() {
                "interrupted by user".to_string()
            } else {
                reason
            }
        }
    }
}

fn effective_direct_status(
    requested: DirectCommandStatus,
    completion: &eval_events::CompletionProjection,
) -> DirectCommandStatus {
    if requested == DirectCommandStatus::Completed
        && completion.release_gate == "partial"
        && completion
            .release_gate_reasons
            .iter()
            .any(|reason| reason.contains("interaction_unverified:probe_unavailable"))
    {
        DirectCommandStatus::Partial
    } else {
        requested
    }
}

fn direct_event_projection_for_status(
    completion: &eval_events::CompletionProjection,
    terminal_status: DirectCommandStatus,
) -> eval_events::CompletionProjection {
    let mut projection = completion.clone();
    if matches!(
        terminal_status,
        DirectCommandStatus::Completed | DirectCommandStatus::Partial
    ) {
        return projection;
    }
    projection.status = terminal_status.as_str().to_string();
    projection.command_completion = terminal_status.as_str().to_string();
    projection.task_status = terminal_status.as_str().to_string();
    projection.next_action = match terminal_status {
        DirectCommandStatus::Interrupted => "resume_or_rerun_command".to_string(),
        DirectCommandStatus::Failed => "fix_command_failure".to_string(),
        DirectCommandStatus::Completed | DirectCommandStatus::Partial => projection.next_action,
    };
    projection
}

fn error_is_interrupted(err: &anyhow::Error) -> bool {
    err.chain().any(
        |cause| match cause.downcast_ref::<cli_panic_boundary::InternalPanicError>() {
            Some(panic) => panic.is_interrupted(),
            None => cause.to_string().contains("interrupted by user"),
        },
    )
}

fn emit_run_start(config: &Config) {
    let host_env_contamination = minimal_loop::verifier_env::host_env_contamination();
    let inherited_node_env_normalized = host_env_contamination
        .iter()
        .any(|entry| entry.starts_with("NODE_ENV="));
    let mut run_start = json!({
        "event": "run_start",
        "workspace_root": eval_events::body_snippet(&config.workspace_root.display().to_string()),
        "provider": config.provider_label(config::ProviderRole::Executor),
        "model": eval_events::body_snippet(&config.model),
        "planner_provider": config.provider_label(config::ProviderRole::Planner),
        "planner_model": eval_events::body_snippet(&config.planner_model),
        "chat_timeout_secs": config.chat_timeout_secs,
        "chat_timeout_source": config.chat_timeout_source,
        "prompt_layout": config.prompt_layout.as_str(),
        "plan_preset": config.plan_preset.as_str(),
        "plan_preset_origin": config.plan_preset_origin(),
        "plan_preset_source": config.field_sources.plan_preset,
        "profile": config.profile,
        "profile_inferred": config
            .profile_inference
            .map(|inference| inference.profile)
            .unwrap_or(""),
        "profile_inference_source": config
            .profile_inference
            .map(|inference| inference.source.as_str())
            .unwrap_or(""),
        "style": config.style,
        "action": format!("{:?}", config.action),
        "eval_events_override": eval_events::is_eval_events_override(),
        "build_commit": build_info::COMMIT,
        "build_dirty": build_info::dirty(),
        "build_timestamp": build_info::TIMESTAMP,
    });
    let container_scope = tools::workspace_scope::is_container();
    if container_scope
        && let Some(fields) = tools::workspace_scope::run_start_fields()
        && let Some(map) = run_start.as_object_mut()
    {
        for (key, value) in fields {
            map.insert(key, value);
        }
    }
    eval_events::emit(config.eval_events_path.as_deref(), run_start);
    if let Some(sandbox) = tools::os_sandbox::status() {
        eval_events::emit(
            config.eval_events_path.as_deref(),
            json!({
                "event": "bash_sandbox_status",
                "mode": sandbox.mode.as_str(),
                "backend": sandbox.backend,
                "applied": sandbox.applied,
                "reason": sandbox.reason.unwrap_or_default(),
            }),
        );
    }
    eval_events::emit(
        config.eval_events_path.as_deref(),
        json!({
            "event": "intent_resolved",
            "value": config.resolved_run_intent().as_str(),
            "origin": config.intent_origin(),
            "source": config.intent_source(),
        }),
    );
    eval_events::emit(
        config.eval_events_path.as_deref(),
        json!({
            "event": "plan_preset_resolved",
            "plan_preset": config.plan_preset.as_str(),
            "origin": config.plan_preset_origin(),
            "source": config.field_sources.plan_preset,
        }),
    );
    if let Some(inference) = config.profile_inference {
        eval_events::emit(
            config.eval_events_path.as_deref(),
            json!({
                "event": "profile_inferred",
                "profile": inference.profile,
                "from": inference.source.as_str(),
                "lifecycle_stage": "process",
            }),
        );
    }
    if !host_env_contamination.is_empty() {
        eval_events::emit(
            config.eval_events_path.as_deref(),
            json!({
                "event": "host_env_contamination",
                "contamination": host_env_contamination.clone(),
                "lifecycle_stage": "process",
            }),
        );
    }
    if inherited_node_env_normalized {
        eval_events::emit(
            config.eval_events_path.as_deref(),
            json!({
                "event": "host_env_normalized",
                "variables": ["NODE_ENV"],
                "strategy": "unset_inherited",
                "scope": "bounded_process_children",
                "lifecycle_stage": "process",
            }),
        );
    }
    let events_path = config
        .eval_events_path
        .as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "unavailable".to_string());
    let host_env_line = if host_env_contamination.is_empty() {
        String::new()
    } else {
        format!(
            "\nHost env: {} detected (verifiers ran with a cleaned environment)",
            host_env_contamination.join(", ")
        )
    };
    let workspace_scope_line = tools::workspace_scope::summary_line()
        .map(|line| format!("\n{line}"))
        .unwrap_or_default();
    eval_events::write_run_summary(
        config.eval_events_path.as_deref(),
        &format!(
            "Status: running\nAction: {:?}\nEvents: {}{}{}{}",
            config.action,
            events_path,
            config
                .profile_inference
                .map(|inference| format!("\n{}", inference.summary_line()))
                .unwrap_or_default(),
            host_env_line,
            workspace_scope_line
        ),
    );
}

fn emit_run_stop(config: &Config, result: &anyhow::Result<()>) {
    if crate::tui::repl::run_exit::is_protected_path(config.eval_events_path.as_deref()) {
        return;
    }
    let reap_path =
        crate::tui::repl::run_exit::reap_events_path(config.eval_events_path.as_deref());
    write_run_stop_record(config, result, reap_path.as_deref());
}

pub(crate) fn write_run_stop_record(
    config: &Config,
    result: &anyhow::Result<()>,
    reap_events_path: Option<&std::path::Path>,
) {
    bounded_process::reap_registered_server_children_for_workspace(
        reap_events_path,
        "run_stop",
        &config.workspace_root,
    );
    write_run_stop_record_body(config, result);
}

pub(crate) fn write_run_stop_record_without_reap(config: &Config, result: &anyhow::Result<()>) {
    write_run_stop_record_body(config, result);
}

fn write_run_stop_record_body(config: &Config, result: &anyhow::Result<()>) {
    let (ok, stop_reason, failure_kind) = match result {
        Ok(()) => (true, "completed".to_string(), ""),
        Err(err) => {
            let text = err.to_string();
            let failure_kind = if text.starts_with("community_profile_violation:") {
                "community_profile_violation"
            } else {
                "process_failure"
            };
            let prefixed = tools::host_write::prefix_scope_refusal(
                &config.workspace_root,
                config.eval_events_path.as_deref(),
                &text,
            );
            (
                false,
                eval_events::render_stop_reason_text(&prefixed),
                failure_kind,
            )
        }
    };
    let mut completion_snapshot =
        eval_events::latest_completion_snapshot(config.eval_events_path.as_deref());
    completion_metadata::apply_config_completion_metadata(config, &mut completion_snapshot);
    let terminal_stop =
        eval_events::latest_tui_command_stop_event(config.eval_events_path.as_deref());
    let terminal_ok = terminal_stop
        .as_ref()
        .and_then(|event| event.get("ok").and_then(serde_json::Value::as_bool))
        .unwrap_or(ok);
    let mut completion = eval_events::project_completion(terminal_ok, &completion_snapshot);
    if let Some(event) = terminal_stop.as_ref() {
        eval_events::apply_tui_command_stop_projection(&mut completion, event);
    }
    completion_metadata::apply_config_completion_projection(config, &mut completion);
    if !ok {
        crate::planner::adjudication::lower_release_completion(
            ok,
            &completion.assurance_level,
            &mut completion.release_quality_completion,
            &mut completion.next_action,
        );
    }
    let mut stop_event = json!({
        "event": "run_stop",
        "ok": ok,
        "lifecycle_stage": "process",
        "action": format!("{:?}", config.action),
        "stop_reason": stop_reason,
        "failure_kind": failure_kind,
        "status": &completion.status,
        "completion_status": &completion.status,
        "task_status": &completion.task_status,
        "profile": &completion.profile,
        "effective_profile": &completion.effective_profile,
        "prompt_layout": config.prompt_layout.as_str(),
        "contract_origin": &completion.contract_origin,
        "assurance_level": &completion.assurance_level,
        "assurance_reason": &completion.assurance_reason,
        "profile_inferred": &completion.profile_inferred,
        "profile_inference_source": &completion.profile_inference_source,
        "requested_port": &completion.requested_port,
        "session_status": "process_exited",
        "repl_status": "not_applicable",
        "process_completion_state": &completion.command_completion,
        "command_completion_state": &completion.command_completion,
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
        "release_quality_completion": &completion.release_quality_completion,
        "next_action": &completion.next_action,
        "recovery_next_action": &completion.next_action,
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
    });
    crate::minimal_loop::declared_verify::decorate_terminal_event(&mut stop_event, &completion);
    eval_events::emit(config.eval_events_path.as_deref(), stop_event);
    eval_events::append_completion_summary(
        config.eval_events_path.as_deref(),
        "process",
        Some(&format!("{:?}", config.action)),
        None,
        &stop_reason,
        failure_kind,
        &completion,
    );
}

fn render_terminal_summary_card_to_stdout(
    path: Option<&std::path::Path>,
    stop_reason: &str,
    projection: &eval_events::CompletionProjection,
) {
    if !tui::terminal::stdout_is_tty() && !tui::markdown::capture::is_active() {
        return;
    }
    let card = eval_events::render_terminal_summary_card(path, stop_reason, projection);
    let renderer = TerminalMarkdownRenderer::for_stdout();
    let _ = renderer.render_assistant(&card);
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::config::{Action, Provider};
    use crate::direct_action_dispatch::run_ultra_plan_action_with_ui;
    use crate::providers::{AssistantReply, ChatClient};
    use crate::state::ConversationMessage;
    use crate::tools::registry::ToolSpec;
    use clap::Parser;
    use serde_json::{Value, json};

    fn config(root: PathBuf) -> Config {
        Config {
            workspace_root: root,
            state_dir: PathBuf::from("state"),
            eval_events_path: None,
            completion_contract_path: None,
            yes: true,
            offline: false,
            context_budget: 1000,
            model: "m".to_string(),
            provider: Provider::Ollama,
            tool_protocol: None,
            openai_api: crate::config::OpenAiApi::ChatCompletions,
            prompt_layout: crate::config::PromptLayout::Stable,
            plan_preset: crate::config::PlanPreset::None,
            intent_override: None,
            planner_model: "m".to_string(),
            planner_provider: Provider::Ollama,
            planner_think: Some(crate::config::OllamaThink::False),
            classifier_model: "m".to_string(),
            classifier_provider: Provider::Ollama,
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
            action: Action::Repl,
        }
    }

    #[derive(Clone)]
    struct RoutingClient;

    impl ChatClient for RoutingClient {
        fn label(&self) -> &str {
            "routing-test"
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
            Ok(AssistantReply::text("not a valid plan"))
        }
    }

    #[test]
    fn both_top_level_ultra_plan_actions_route_through_shared_auto_recovery() {
        let dir = tempfile::tempdir().unwrap();
        for (index, action) in [
            Action::UltraPlanRun("goal".to_string()),
            Action::RunUltraPlan(PathBuf::from("missing.yaml")),
        ]
        .into_iter()
        .enumerate()
        {
            let mut cfg = config(dir.path().to_path_buf());
            let events = dir.path().join(format!("events-{index}.jsonl"));
            cfg.action = action.clone();
            cfg.eval_events_path = Some(events.clone());
            cfg.recovery_plan_auto_runs = 1;
            let mut planner = RoutingClient;
            let mut execution = RoutingClient;
            assert!(
                run_ultra_plan_action_with_ui(
                    &action,
                    &mut planner,
                    &mut execution,
                    &cfg,
                    &tui::NOOP_UI,
                )
                .is_err()
            );
            let emitted = std::fs::read_to_string(events).unwrap();
            assert!(
                emitted.contains("\"event\":\"recovery_plan_auto_run_configured\""),
                "{emitted}"
            );
        }
    }

    #[test]
    fn workspace_lock_covers_execution_but_not_read_only_observers() {
        assert!(action_uses_workspace_lock(&Action::Repl));
        assert!(action_uses_workspace_lock(&Action::PlanSteps(
            "goal".to_string()
        )));
        assert!(action_uses_workspace_lock(&Action::RunPlan(PathBuf::from(
            "plan.yaml"
        ))));
        assert!(!action_uses_workspace_lock(&Action::Runs(
            crate::config::RunsRequest::default()
        )));
        assert!(!action_uses_workspace_lock(&Action::ModelProbe));
        assert!(!action_uses_workspace_lock(&Action::Doctor));
    }

    #[test]
    fn workflow_child_execution_does_not_install_nested_panic_hook() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config(dir.path().to_path_buf());
        cfg.action = Action::Runs(crate::config::RunsRequest::default());
        cli_panic_boundary::reset_test_panic_hook_install_count();

        run_resolved_config_for_workflow(cfg).unwrap();

        assert_eq!(cli_panic_boundary::test_panic_hook_install_count(), 0);
    }

    #[test]
    fn cli_exit_code_maps_nested_interruption_to_130() {
        let interrupted = anyhow::anyhow!("interrupted by user").context("provider stopped");

        assert_eq!(cli_error_exit_code(&interrupted), 130);
        assert_eq!(
            cli_error_exit_code(&anyhow::anyhow!("validation failed")),
            1
        );
    }

    #[test]
    fn run_lifecycle_writes_events_and_summary_for_tui_exit() {
        let (_sandbox, dir) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
        let events = dir.path().join(".anvil/runs/test-run/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events.clone());

        emit_run_start(&cfg);
        let result: anyhow::Result<()> = Ok(());
        emit_run_stop(&cfg, &result);

        let event_text = std::fs::read_to_string(&events).unwrap();
        assert!(event_text.contains("\"event\":\"run_start\""));
        assert!(event_text.contains("\"event\":\"run_stop\""));
        let first_event = event_text.lines().next().unwrap();
        let first_event: serde_json::Value = serde_json::from_str(first_event).unwrap();
        assert_eq!(
            first_event
                .get("build_commit")
                .and_then(|value| value.as_str()),
            Some(build_info::COMMIT)
        );
        assert_eq!(
            first_event
                .get("build_dirty")
                .and_then(|value| value.as_bool()),
            Some(build_info::dirty())
        );
        assert_eq!(
            first_event
                .get("build_timestamp")
                .and_then(|value| value.as_str()),
            Some(build_info::TIMESTAMP)
        );
        assert!(event_text.contains("\"task_status\":\"completed (reduced assurance)\""));
        assert!(event_text.contains("\"assurance_level\":\"reduced\""));
        assert!(event_text.contains("\"session_status\":\"process_exited\""));
        assert!(event_text.contains("\"repl_status\":\"not_applicable\""));
        let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
        assert!(
            summary.starts_with(&format!("{}\n", build_info::summary_line())),
            "{summary}"
        );
        assert!(summary.contains("Status: running"));
        assert!(summary.contains("Action: Repl"));
        assert!(summary.contains("Status: complete"));
        assert!(summary.contains("Command status: completed"));
        assert!(summary.contains("Command completion: completed"));
        assert!(summary.contains("Task status: completed (reduced assurance)"));
        assert!(summary.contains(
            "Assurance: reduced (generic profile — no capability contract, no behavioral verification)"
        ));
        assert!(summary.contains("Session/REPL status: process_exited"));
        assert!(summary.contains("Final acceptance: not_checked"));
        assert!(summary.contains("Stop reason: completed"));
    }

    #[test]
    fn run_start_records_plan_preset_value_and_origin() {
        let (_sandbox, dir) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
        let events = dir.path().join("events.jsonl");
        let cwd = dir.path().to_string_lossy().to_string();
        let mut cfg = Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--planner-model",
            "qwen3.6:27b-coding-nvfp4",
        ]))
        .unwrap();
        cfg.eval_events_path = Some(events.clone());

        emit_run_start(&cfg);

        let event_text = std::fs::read_to_string(&events).unwrap();
        assert!(event_text.contains("\"event\":\"run_start\""));
        assert!(event_text.contains("\"plan_preset\":\"none\""));
        assert!(event_text.contains("\"plan_preset_origin\":\"default\""));
        assert!(event_text.contains("\"plan_preset_source\":\"default:qwen27_planner\""));
        assert!(event_text.contains("\"event\":\"plan_preset_resolved\""));
        assert!(event_text.contains("\"origin\":\"default\""));
        assert!(event_text.contains("\"source\":\"default:qwen27_planner\""));
    }

    #[test]
    fn run_start_records_hyphenated_lm_studio_provider_identity() {
        let (_sandbox, dir) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
        let events = dir.path().join("events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.provider = Provider::LmStudio;
        cfg.planner_provider = Provider::LmStudio;
        cfg.eval_events_path = Some(events.clone());

        emit_run_start(&cfg);

        let event = std::fs::read_to_string(events).unwrap();
        let start: Value = serde_json::from_str(event.lines().next().unwrap()).unwrap();
        assert_eq!(start["provider"], "lm-studio");
        assert_eq!(start["planner_provider"], "lm-studio");
    }

    #[test]
    fn run_start_emits_one_default_intent_resolution() {
        let (_sandbox, dir) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
        let events = dir.path().join("events.jsonl");
        let cwd = dir.path().to_string_lossy().to_string();
        let mut cfg = Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--ultra-plan-run",
            "parserを修正して",
        ]))
        .unwrap();
        cfg.eval_events_path = Some(events.clone());

        emit_run_start(&cfg);

        let resolved = std::fs::read_to_string(events)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|event| event.get("event").and_then(Value::as_str) == Some("intent_resolved"))
            .collect::<Vec<_>>();
        assert_eq!(resolved.len(), 1);
        assert_eq!(
            resolved[0].get("value").and_then(Value::as_str),
            Some("fix")
        );
        assert_eq!(
            resolved[0].get("origin").and_then(Value::as_str),
            Some("default")
        );
        assert_eq!(resolved[0].get("source").and_then(Value::as_str), Some(""));
    }

    #[test]
    fn run_start_records_explicit_intent_source_value() {
        let (_sandbox, dir) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
        let events = dir.path().join("events.jsonl");
        let cwd = dir.path().to_string_lossy().to_string();
        let mut cfg = Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--intent",
            "create",
            "--ultra-plan-run",
            "parserを修正して",
        ]))
        .unwrap();
        cfg.eval_events_path = Some(events.clone());

        emit_run_start(&cfg);

        let resolved = std::fs::read_to_string(events)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|event| event.get("event").and_then(Value::as_str) == Some("intent_resolved"))
            .unwrap();
        assert_eq!(
            resolved.get("value").and_then(Value::as_str),
            Some("create")
        );
        assert_eq!(resolved.get("origin").and_then(Value::as_str), Some("cli"));
        assert_eq!(
            resolved.get("source").and_then(Value::as_str),
            Some("create")
        );
    }

    #[test]
    fn run_stop_uses_tui_terminal_projection_after_failed_command() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join(".anvil/runs/test-run/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events.clone());
        eval_events::emit(
            cfg.eval_events_path.as_deref(),
            json!({
                "event": "tui_command_stop",
                "ok": false,
                "status": "failed",
                "command_completion_state": "failed",
                "completion_status": "incomplete",
                "task_status": "failed",
                "profile": "nextjs",
                "effective_profile": "nextjs",
                "contract_origin": "initial",
                "assurance_level": "partial",
                "assurance_reason": "missing_required_evidence:restart_or_recoverable_state_evidence",
                "runtime_acceptance_status": "failed",
                "final_acceptance_status": "incomplete",
                "release_gate_status": "failed",
                "release_quality_completion": "failed",
                "next_action": "repair_release_gate_failure",
            }),
        );

        let result: anyhow::Result<()> = Ok(());
        emit_run_stop(&cfg, &result);

        let event_text = std::fs::read_to_string(&events).unwrap();
        let run_stop = event_text
            .lines()
            .rfind(|line| line.contains(r#""event":"run_stop""#))
            .unwrap();
        let run_stop: serde_json::Value = serde_json::from_str(run_stop).unwrap();
        assert_eq!(
            run_stop.get("ok").and_then(|value| value.as_bool()),
            Some(true)
        );
        assert_eq!(
            run_stop.get("status").and_then(|value| value.as_str()),
            Some("failed")
        );
        assert_eq!(
            run_stop
                .get("completion_status")
                .and_then(|value| value.as_str()),
            Some("failed")
        );
        assert_eq!(
            run_stop.get("task_status").and_then(|value| value.as_str()),
            Some("failed")
        );
        assert_eq!(
            run_stop
                .get("release_quality_completion")
                .and_then(|value| value.as_str()),
            Some("failed")
        );
        assert_eq!(
            run_stop.get("next_action").and_then(|value| value.as_str()),
            Some("repair_release_gate_failure")
        );
    }

    #[test]
    fn run_stop_process_failure_lowers_a_previous_command_success_by_assurance() {
        for (assurance, expected_release) in [
            ("full", "failed"),
            ("reduced", "not_checked"),
            ("static", "not_checked"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let events = dir.path().join(".anvil/runs/test-run/events.jsonl");
            let mut cfg = config(dir.path().to_path_buf());
            cfg.eval_events_path = Some(events.clone());
            eval_events::emit(
                cfg.eval_events_path.as_deref(),
                json!({
                    "event": "tui_command_stop",
                    "ok": true,
                    "status": "completed",
                    "command_completion_state": "completed",
                    "completion_status": "complete",
                    "task_status": "complete",
                    "profile": "generic",
                    "effective_profile": "generic",
                    "assurance_level": assurance,
                    "assurance_reason": "previous_command_succeeded",
                    "runtime_acceptance_status": "pass",
                    "final_acceptance_status": "full_success",
                    "release_gate_status": "pass",
                    "next_action": "none",
                }),
            );

            let result: anyhow::Result<()> = Err(anyhow::anyhow!("process failed"));
            emit_run_stop(&cfg, &result);

            let event_text = std::fs::read_to_string(&events).unwrap();
            let run_stop = event_text
                .lines()
                .rfind(|line| line.contains(r#""event":"run_stop""#))
                .unwrap();
            let run_stop: serde_json::Value = serde_json::from_str(run_stop).unwrap();
            assert_eq!(
                run_stop["assurance_level"], assurance,
                "assurance={assurance}: {run_stop}"
            );
            assert_eq!(
                run_stop["release_quality_completion"], expected_release,
                "assurance={assurance}: {run_stop}"
            );
            assert_eq!(
                run_stop["next_action"], "fix_command_failure",
                "assurance={assurance}: {run_stop}"
            );

            let mut release_quality = run_stop["release_quality_completion"]
                .as_str()
                .unwrap()
                .to_string();
            let mut next_action = run_stop["next_action"].as_str().unwrap().to_string();
            crate::planner::adjudication::lower_release_completion(
                false,
                assurance,
                &mut release_quality,
                &mut next_action,
            );
            assert_eq!(
                (release_quality, next_action),
                (
                    expected_release.to_string(),
                    "fix_command_failure".to_string()
                ),
                "applying the failure rule twice must give the same values"
            );
        }
    }

    #[test]
    fn run_stop_process_failure_keeps_a_specific_next_action() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join(".anvil/runs/test-run/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events.clone());
        eval_events::emit(
            cfg.eval_events_path.as_deref(),
            json!({
                "event": "tui_command_stop",
                "ok": true,
                "status": "completed",
                "command_completion_state": "completed",
                "completion_status": "complete",
                "task_status": "complete",
                "profile": "generic",
                "effective_profile": "generic",
                "assurance_level": "full",
                "assurance_reason": "previous_command_succeeded",
                "runtime_acceptance_status": "pass",
                "final_acceptance_status": "full_success",
                "release_gate_status": "pass",
                "next_action": "repair_final_acceptance_failure",
            }),
        );

        let result: anyhow::Result<()> = Err(anyhow::anyhow!("process failed"));
        emit_run_stop(&cfg, &result);

        let event_text = std::fs::read_to_string(&events).unwrap();
        let run_stop = event_text
            .lines()
            .rfind(|line| line.contains(r#""event":"run_stop""#))
            .unwrap();
        let run_stop: serde_json::Value = serde_json::from_str(run_stop).unwrap();
        assert_eq!(run_stop["release_quality_completion"], "failed");
        assert_eq!(
            run_stop["next_action"], "repair_final_acceptance_failure",
            "{run_stop}"
        );
    }

    #[test]
    fn data_full_evidence_projects_to_both_terminal_events() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
            "tests/corpus/apps/test0715_data_b2j_terminal_projection/fixtures/data7_gemma31_profile_001",
        );
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join(".anvil/runs/test-run/events.jsonl");
        let mut cfg = config(fixture);
        cfg.eval_events_path = Some(events.clone());
        cfg.profile = "data".to_string();
        cfg.profile_explicit = true;
        cfg.action = Action::UltraPlanRun("measured data full".to_string());
        eval_events::emit(
            cfg.eval_events_path.as_deref(),
            json!({
                "event": "ultra_final_acceptance",
                "profile": "data",
                "effective_profile": "data",
                "runtime_acceptance_status": "pass",
                "final_acceptance_status": "full_success",
                "release_gate_status": "pass",
                "assurance_level": "full",
                "completion_contract_verification_enabled": false,
                "external_contract_checked": false,
            }),
        );
        let result: anyhow::Result<()> = Ok(());

        let projection = emit_direct_command_stop_with_status(
            &cfg,
            "--ultra-plan-run",
            &result,
            DirectCommandStatus::Completed,
        );
        emit_run_stop(&cfg, &result);

        assert_eq!(projection.assurance_level, "full");
        assert!(projection.assurance_reason.is_empty());
        let terminal_events = std::fs::read_to_string(events)
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|event| {
                matches!(
                    event.get("event").and_then(serde_json::Value::as_str),
                    Some("tui_command_stop" | "run_stop")
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(terminal_events.len(), 2);
        for event in terminal_events {
            assert_eq!(
                event
                    .get("assurance_level")
                    .and_then(serde_json::Value::as_str),
                Some("full")
            );
            assert_eq!(
                event
                    .get("assurance_reason")
                    .and_then(serde_json::Value::as_str),
                Some("")
            );
        }
    }

    #[test]
    fn unadmitted_profile_caps_full_terminal_projection() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
            "tests/corpus/apps/test0715_data_b2j_terminal_projection/fixtures/data7_qwen35_none_001",
        );
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut cfg = config(fixture);
        cfg.eval_events_path = Some(events.clone());
        cfg.profile = "external-draft".to_string();
        eval_events::emit(
            cfg.eval_events_path.as_deref(),
            json!({
                "event": "ultra_final_acceptance",
                "profile": "external-draft",
                "effective_profile": "external-draft",
                "runtime_acceptance_status": "pass",
                "final_acceptance_status": "full_success",
                "release_gate_status": "pass",
                "assurance_level": "full",
            }),
        );
        let result: anyhow::Result<()> = Ok(());

        let projection = emit_direct_command_stop_with_status(
            &cfg,
            "--ultra-plan-run",
            &result,
            DirectCommandStatus::Completed,
        );

        assert_eq!(projection.assurance_level, "static");
        assert_eq!(
            projection.assurance_reason,
            planner::profile_admission::PROFILE_NOT_ADMITTED_REASON
        );
    }

    #[test]
    fn repl_run_stop_with_static_assurance_lowers_release_ready() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join(".anvil/runs/test-run/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        assert!(matches!(cfg.action, Action::Repl));
        cfg.eval_events_path = Some(events.clone());
        eval_events::emit(
            cfg.eval_events_path.as_deref(),
            json!({
                "event": "ultra_final_acceptance",
                "profile": "generic",
                "effective_profile": "generic",
                "assurance_level": "static",
                "runtime_acceptance_status": "pass",
                "final_acceptance_status": "full_success",
                "release_gate_status": "pass",
            }),
        );

        let result: anyhow::Result<()> = Ok(());
        emit_run_stop(&cfg, &result);

        let event_text = std::fs::read_to_string(&events).unwrap();
        let run_stop = event_text
            .lines()
            .rfind(|line| line.contains(r#""event":"run_stop""#))
            .unwrap();
        let run_stop: serde_json::Value = serde_json::from_str(run_stop).unwrap();
        assert_eq!(run_stop["assurance_level"], "static");
        assert_eq!(run_stop["release_quality_completion"], "not_checked");
        assert_eq!(
            run_stop["next_action"], "run_acceptance_or_review_changes",
            "{run_stop}"
        );
    }

    #[test]
    fn run_stop_command_completion_partial_is_not_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join(".anvil/runs/test-run/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events.clone());
        eval_events::emit(
            cfg.eval_events_path.as_deref(),
            json!({
                "event": "tui_command_stop",
                "ok": true,
                "status": "partial",
                "command_completion_state": "partial",
                "completion_status": "complete_with_partial_release_gate",
                "task_status": "partial",
                "profile": "generic",
                "effective_profile": "generic",
                "assurance_level": "reduced",
                "assurance_reason": "previous_command_succeeded",
                "runtime_acceptance_status": "pass",
                "final_acceptance_status": "full_success",
                "release_gate_status": "pass",
                "next_action": "none",
            }),
        );

        let result: anyhow::Result<()> = Ok(());
        emit_run_stop(&cfg, &result);

        let event_text = std::fs::read_to_string(&events).unwrap();
        let run_stop = event_text
            .lines()
            .rfind(|line| line.contains(r#""event":"run_stop""#))
            .unwrap();
        let run_stop: serde_json::Value = serde_json::from_str(run_stop).unwrap();
        assert_eq!(run_stop["release_quality_completion"], "not_checked");
        assert_eq!(
            run_stop["next_action"], "run_acceptance_or_review_changes",
            "a partial command completion (exit 0 side) must not be treated as failure: {run_stop}"
        );
    }

    #[test]
    fn draft_profile_after_cap_assurance_lowers_release_ready() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
            "tests/corpus/apps/test0715_data_b2j_terminal_projection/fixtures/data7_qwen35_none_001",
        );
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut cfg = config(fixture);
        cfg.eval_events_path = Some(events.clone());
        cfg.profile = "external-draft".to_string();
        eval_events::emit(
            cfg.eval_events_path.as_deref(),
            json!({
                "event": "ultra_final_acceptance",
                "profile": "external-draft",
                "effective_profile": "external-draft",
                "runtime_acceptance_status": "pass",
                "final_acceptance_status": "full_success",
                "release_gate_status": "pass",
                "assurance_level": "full",
            }),
        );
        let result: anyhow::Result<()> = Ok(());

        let projection = emit_direct_command_stop_with_status(
            &cfg,
            "--ultra-plan-run",
            &result,
            DirectCommandStatus::Completed,
        );

        assert_eq!(projection.assurance_level, "static");
        assert_eq!(
            projection.assurance_reason,
            planner::profile_admission::PROFILE_NOT_ADMITTED_REASON
        );
        assert_eq!(projection.release_quality_completion, "not_checked");
        assert_eq!(projection.next_action, "run_acceptance_or_review_changes");
    }

    #[test]
    fn run_stop_preserves_known_profile_from_early_death_events() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join(".anvil/runs/test-run/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events.clone());
        eval_events::emit(
            cfg.eval_events_path.as_deref(),
            json!({
                "event": "tui_command_start",
                "command": "/ultra-plan-run",
                "profile": "nextjs",
            }),
        );
        eval_events::emit(
            cfg.eval_events_path.as_deref(),
            json!({
                "event": "ultra_context_initialized",
                "profile": "nextjs",
                "requested_port": "3011 (goal)",
            }),
        );
        eval_events::emit(
            cfg.eval_events_path.as_deref(),
            json!({
                "event": "planner_error",
                "planner_error_kind": "verify_command_policy_error",
            }),
        );

        let result: anyhow::Result<()> =
            Err(anyhow::anyhow!("invalid StepPlan after corrective retries"));
        emit_run_stop(&cfg, &result);

        let event_text = std::fs::read_to_string(&events).unwrap();
        let run_stop = event_text
            .lines()
            .rfind(|line| line.contains(r#""event":"run_stop""#))
            .unwrap();
        assert!(
            run_stop.contains(r#""effective_profile":"nextjs""#),
            "{run_stop}"
        );
        assert!(
            run_stop.contains(r#""assurance_level":"partial""#),
            "{run_stop}"
        );
        assert!(
            run_stop.contains(r#""assurance_reason":"acceptance_not_full_success""#),
            "{run_stop}"
        );
        assert!(!run_stop.contains("generic_profile_reduced_assurance"));
        let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
        assert!(summary.contains("Effective profile: nextjs"), "{summary}");
        assert!(!summary.contains("Assurance: reduced"), "{summary}");
    }

    #[test]
    fn direct_cli_ultra_plan_run_finalizer_rewrites_interrupted_summary() {
        let (_sandbox, dir) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
        let events = dir
            .path()
            .join(".anvil/runs/direct-ultra-plan-run/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.action = Action::UltraPlanRun("Create a smoke app".to_string());
        cfg.eval_events_path = Some(events.clone());

        emit_run_start(&cfg);
        let guard = DirectCommandCompletionGuard::start(&cfg).expect("direct command guard");
        let result: anyhow::Result<()> = Err(anyhow::anyhow!("interrupted by user"));
        guard.finalize_with_status(&result, DirectCommandStatus::Interrupted);
        drop(guard);

        let event_text = std::fs::read_to_string(&events).unwrap();
        assert!(event_text.contains("\"event\":\"tui_command_stop\""));
        assert!(event_text.contains("\"lifecycle_stage\":\"direct_cli_command\""));
        assert!(event_text.contains("\"command\":\"--ultra-plan-run\""));
        assert!(event_text.contains("\"status\":\"interrupted\""));
        assert!(event_text.contains("\"failure_kind\":\"direct_cli_command_interrupted\""));

        let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
        assert!(summary.contains("Status: interrupted"), "{summary}");
        assert!(summary.contains("Command status: interrupted"), "{summary}");
        assert!(!summary.contains("Status: running"), "{summary}");
    }

    #[test]
    fn interrupted_headless_summary_requires_evidence_and_projects_exit_130() {
        let (_sandbox, dir) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
        let events = dir.path().join(".anvil/runs/interrupted/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.action = Action::UltraPlanRun("Create a smoke app".to_string());
        cfg.eval_events_path = Some(events.clone());
        let source = headless_summary::Source::from_config(&cfg, None);
        let mut output = Vec::new();

        assert!(
            !write_interrupted_headless_summary(Some(&source), Some(&events), &mut output).unwrap()
        );
        assert!(output.is_empty());

        std::fs::create_dir_all(events.parent().unwrap()).unwrap();
        std::fs::File::create(&events).unwrap();
        assert!(
            !write_interrupted_headless_summary(Some(&source), Some(&events), &mut output).unwrap()
        );
        assert!(output.is_empty());

        emit_run_start(&cfg);
        assert!(
            write_interrupted_headless_summary(Some(&source), Some(&events), &mut output).unwrap()
        );

        assert!(output.ends_with(b"\n"));
        let text = String::from_utf8(output).unwrap();
        assert_eq!(text.lines().count(), 1, "{text}");
        let value: Value = serde_json::from_str(text.trim_end()).unwrap();
        assert_eq!(value["schema_version"], "commandagent.headless-summary/v1");
        assert_eq!(value["status"], "interrupted");
        assert_eq!(value["exit_code"], 130);
        assert_eq!(value["events_path"], events.display().to_string());
    }

    #[test]
    fn direct_non_execution_actions_skip_generic_terminal_gate_card() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(
            dir.path()
                .join(".anvil/runs/direct-summary-audit/events.jsonl"),
        );
        let result: anyhow::Result<()> = Ok(());

        for command in [
            "--setup-interaction-probe",
            "--model-probe",
            "--plan-steps",
            "--ultra-plan",
        ] {
            let capture = tui::markdown::capture::start();
            emit_direct_command_stop_with_status(
                &cfg,
                command,
                &result,
                DirectCommandStatus::Completed,
            );
            assert_eq!(capture.output(), "", "{command}");
        }

        let capture = tui::markdown::capture::start();
        emit_direct_command_stop_with_status(
            &cfg,
            "--ultra-plan-run",
            &result,
            DirectCommandStatus::Completed,
        );
        let output = capture.output();
        assert!(output.contains("### Terminal summary"), "{output}");
    }

    #[test]
    fn direct_cli_error_finalizes_before_run_stop() {
        let _state = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("state");
        let cli = Cli::parse_from([
            "commandagent".to_string(),
            "--cwd".to_string(),
            dir.path().display().to_string(),
            "--state-dir".to_string(),
            state_dir.display().to_string(),
            "--run-plan".to_string(),
            "missing-plan.yaml".to_string(),
            "--model".to_string(),
            "m".to_string(),
            "--yes".to_string(),
        ]);

        let err = run(cli).expect_err("missing run plan should fail");

        assert!(
            err.to_string().contains("missing-plan.yaml")
                || err.to_string().contains("No such file")
                || err.to_string().contains("failed to"),
            "{err:?}"
        );
        let runs_dir = dir.path().join(".commandagent/runs");
        assert!(!dir.path().join(".anvil").exists());
        let events_path = std::fs::read_dir(&runs_dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.path().join("events.jsonl"))
            .find(|path| path.is_file())
            .expect("events path");
        let event_text = std::fs::read_to_string(events_path).unwrap();
        assert!(
            !event_text.contains("direct CLI command exited before completion finalizer"),
            "{event_text}"
        );
        let command_stop = event_text.find("\"event\":\"tui_command_stop\"").unwrap();
        let run_stop = event_text.find("\"event\":\"run_stop\"").unwrap();
        assert!(command_stop < run_stop, "{event_text}");
        assert!(event_text.contains("\"command\":\"--run-plan\""));
        assert!(event_text.contains("\"status\":\"failed\""));
        assert!(event_text.contains("\"failure_kind\":\"direct_cli_command_failed\""));
    }

    #[test]
    fn cli_run_fault_injection_finalizes_with_internal_panic_handoff() {
        let _state = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join(".anvil/runs/internal-panic/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.action = Action::UltraPlanRun("fault injection".to_string());
        cfg.eval_events_path = Some(events.clone());
        cli_panic_boundary::request_test_fault();

        let err = run_resolved_config(cfg).expect_err("fault injection must fail");

        assert!(err.to_string().contains("internal_panic"), "{err:#}");
        let event_text = std::fs::read_to_string(&events).unwrap();
        let event_values = event_text
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>();
        let command_stops = event_values
            .iter()
            .filter(|event| {
                event.get("event").and_then(serde_json::Value::as_str) == Some("tui_command_stop")
            })
            .collect::<Vec<_>>();
        let run_stops = event_values
            .iter()
            .filter(|event| {
                event.get("event").and_then(serde_json::Value::as_str) == Some("run_stop")
            })
            .collect::<Vec<_>>();
        assert_eq!(command_stops.len(), 1, "{event_text}");
        assert_eq!(run_stops.len(), 1, "{event_text}");
        assert_eq!(
            command_stops[0]
                .get("stop_reason")
                .and_then(serde_json::Value::as_str),
            Some("internal_panic")
        );
        let stop = run_stops[0];
        assert_eq!(
            stop.get("reason").and_then(serde_json::Value::as_str),
            Some("internal_panic")
        );
        assert_eq!(
            stop.get("panic_message")
                .and_then(serde_json::Value::as_str),
            Some("fault injection: CLI run panic boundary")
        );
        assert!(
            stop.get("panic_location")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|location| location.contains("cli_panic_boundary.rs")),
            "{stop:#}"
        );
        for field in [
            "completion_status",
            "task_status",
            "assurance_level",
            "assurance_reason",
            "effective_profile",
            "contract_origin",
            "runtime_acceptance_status",
            "final_acceptance_status",
            "release_gate_status",
            "release_quality_completion",
            "next_action",
        ] {
            if let Some(expected) = command_stops[0].get(field) {
                assert_eq!(stop.get(field), Some(expected), "{field}");
            }
        }
        let recovery = stop
            .get("recovery_note_path")
            .and_then(serde_json::Value::as_str)
            .unwrap();
        assert!(recovery.starts_with(".commandagent/repairs/repair-internal-panic-"));
        assert!(dir.path().join(recovery).is_file());
        let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
        assert!(summary.contains("Status: failed"), "{summary}");
        assert!(
            summary.contains("Failure kind: internal_panic"),
            "{summary}"
        );
        assert!(!summary.contains("Status: running"), "{summary}");
    }

    #[test]
    fn cli_run_keeps_handoff_when_completion_drop_also_panics() {
        let _state = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join(".anvil/runs/double-panic/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.action = Action::UltraPlanRun("double panic fault injection".to_string());
        cfg.eval_events_path = Some(events.clone());
        cli_panic_boundary::request_test_fault();
        cli_panic_boundary::request_test_finalizer_fault();

        let err = run_resolved_config(cfg).expect_err("fault injection must fail");

        assert!(err.to_string().contains("internal_panic"), "{err:#}");
        assert!(
            err.to_string()
                .contains("fault injection: CLI run panic boundary"),
            "{err:#}"
        );
        let event_text = std::fs::read_to_string(&events).unwrap();
        let event_values = event_text
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            event_values
                .iter()
                .filter(|event| {
                    event.get("event").and_then(serde_json::Value::as_str) == Some("run_stop")
                })
                .count(),
            1,
            "{event_text}"
        );
        assert!(
            event_values.iter().all(|event| {
                event.get("event").and_then(serde_json::Value::as_str) != Some("tui_command_stop")
            }),
            "{event_text}"
        );
        let stop = event_values.last().unwrap();
        assert_eq!(
            stop.get("reason").and_then(serde_json::Value::as_str),
            Some("internal_panic")
        );
        assert_eq!(
            stop.get("panic_message")
                .and_then(serde_json::Value::as_str),
            Some("fault injection: CLI run panic boundary")
        );
        let recovery = stop
            .get("recovery_note_path")
            .and_then(serde_json::Value::as_str)
            .unwrap();
        assert!(dir.path().join(recovery).is_file());
    }

    #[test]
    fn run_lifecycle_does_not_label_known_profile_full_without_acceptance() {
        let (_sandbox, dir) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
        let events = dir.path().join(".anvil/runs/test-run/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.profile = "nextjs".to_string();
        cfg.eval_events_path = Some(events.clone());

        emit_run_start(&cfg);
        let result: anyhow::Result<()> = Ok(());
        emit_run_stop(&cfg, &result);

        let event_text = std::fs::read_to_string(&events).unwrap();
        assert!(event_text.contains("\"assurance_level\":\"partial\""));
        assert!(!event_text.contains("\"assurance_level\":\"full\""));
        let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
        assert!(summary.contains("Assurance: partial"));
        assert!(!summary.contains("Assurance: full"));
        assert!(summary.contains("Task status: complete"));
        assert!(!summary.contains("completed (full assurance)"));
    }

    #[test]
    fn run_start_reports_host_env_contamination_once() {
        let status = run_ignored_self_test(
            "tests::run_start_reports_host_env_contamination_once_child",
            &[("NODE_ENV", "production")],
        );
        assert!(status.success(), "{status}");
    }

    #[test]
    #[ignore]
    fn run_start_reports_host_env_contamination_once_child() {
        let (_sandbox, dir) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
        let events = dir.path().join(".anvil/runs/test-run/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events.clone());

        emit_run_start(&cfg);

        let event_text = std::fs::read_to_string(&events).unwrap();
        assert_eq!(
            event_text
                .matches("\"event\":\"host_env_contamination\"")
                .count(),
            1
        );
        assert_eq!(
            event_text
                .matches("\"event\":\"host_env_normalized\"")
                .count(),
            1
        );
        assert!(event_text.contains("NODE_ENV=production"), "{event_text}");
        assert!(
            event_text.contains("\"variables\":[\"NODE_ENV\"]"),
            "{event_text}"
        );
        assert!(
            event_text.contains("\"strategy\":\"unset_inherited\""),
            "{event_text}"
        );
        assert!(
            event_text.contains("\"scope\":\"bounded_process_children\""),
            "{event_text}"
        );
        let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
        assert!(
            summary.contains(
                "Host env: NODE_ENV=production detected (verifiers ran with a cleaned environment)"
            ),
            "{summary}"
        );
    }

    #[test]
    fn sigint_finalizer_releases_the_run_temp_dir_before_exit() {
        let status = run_ignored_self_test(
            "tests::sigint_finalizer_releases_the_run_temp_dir_before_exit_child",
            &[],
        );
        assert!(status.success(), "{status}");
    }

    #[test]
    #[ignore]
    fn sigint_finalizer_releases_the_run_temp_dir_before_exit_child() {
        let (_sandbox, dir) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
        let events = dir.path().join(".anvil/runs/test-run/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events);

        let run_tmp = dir.path().join("sandbox/run-test");
        std::fs::create_dir_all(&run_tmp).unwrap();
        crate::tools::os_sandbox::install_for_test(
            crate::tools::os_sandbox::SandboxMode::Auto,
            crate::tools::os_sandbox::SandboxPolicy::new(dir.path(), &run_tmp),
            crate::tools::os_sandbox::SandboxAvailability::Unavailable("test".to_string()),
        );

        let mut output = Vec::new();
        finalize_interrupted_direct_command(&cfg, "--prompt", None, &mut output).unwrap();

        assert!(
            !run_tmp.exists(),
            "the SIGINT finalizer must remove the run temp directory"
        );
        crate::tools::os_sandbox::reset_for_test();
    }

    /// Issue #1015: the SIGINT finalizer meets a wallet whose ledger lock a send still holds. Its
    /// bounded wait runs out, and the record it writes is `unavailable`, with no amount and no 0,
    /// in the event, in the interrupted `--summary-json`, and in `summary.md`.
    #[test]
    fn sigint_finalizer_records_a_held_wallet_as_unavailable() {
        let status = run_ignored_self_test(
            "tests::sigint_finalizer_records_a_held_wallet_as_unavailable_child",
            &[],
        );
        assert!(status.success(), "{status}");
    }

    #[test]
    #[ignore]
    fn sigint_finalizer_records_a_held_wallet_as_unavailable_child() {
        use std::sync::{Barrier, mpsc};

        let wallet = crate::structured_budget::test_support::TestWallet::open(|_| {});
        wallet.send(50, None).unwrap();
        let (_sandbox, dir) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
        let events = dir.path().join(".anvil/runs/test-run/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events.clone());
        cfg.field_sources.run_budget = Some(wallet.handle.clone());
        let source = headless_summary::Source::from_config(&cfg, None);

        let handle = wallet.handle.clone();
        let held = Arc::new(Barrier::new(2));
        let (release, released) = mpsc::channel::<()>();
        let holder = {
            let held = held.clone();
            std::thread::spawn(move || {
                handle.with_ledger_locked(|| {
                    held.wait();
                    released.recv().unwrap();
                });
            })
        };
        held.wait();
        let mut output = Vec::new();
        let started = std::time::Instant::now();
        finalize_interrupted_direct_command(&cfg, "--prompt", Some(&source), &mut output).unwrap();
        // N2: the record is unavailable because the wait ran out, not for another reason.
        assert!(
            started.elapsed() >= crate::structured_budget::summary::END_OF_RUN_WAIT,
            "{:?}",
            started.elapsed()
        );
        release.send(()).unwrap();
        holder.join().unwrap();

        let records = |path: &std::path::Path| {
            std::fs::read_to_string(path)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .filter(|event| event["event"] == "run_budget_summary")
                .collect::<Vec<_>>()
        };
        let recorded = records(&events);
        assert_eq!(recorded.len(), 1, "{recorded:?}");
        let record = &recorded[0];
        assert_eq!(record["record"], "unavailable");
        assert_eq!(record["accounting_basis"], "provider_billed");
        // The wallet refused nothing in this command, so the typed refusal it keeps is null.
        assert!(record["stop"].is_null(), "{record}");
        for key in [
            "limit_usd",
            "spent_usd",
            "held_usd",
            "declared_tariff_charge_usd_total",
            "sends",
            "unknown",
            "latch",
        ] {
            assert!(record.get(key).is_none(), "{key}: {record}");
        }

        let printed = String::from_utf8(output).unwrap();
        let summary: Value = serde_json::from_str(printed.trim_end()).unwrap();
        assert_eq!(summary["status"], "interrupted");
        assert_eq!(summary["exit_code"], 130);
        assert_eq!(
            summary["run_budget"],
            json!({"record": "unavailable", "accounting_basis": "provider_billed", "stop": null})
        );
        assert!(
            !summary["run_budget"].to_string().contains('0'),
            "{summary}"
        );

        let markdown =
            std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
        assert!(
            markdown.contains("Run budget (provider_billed): record unavailable"),
            "{markdown}"
        );
        assert!(
            !markdown.contains("Run budget (provider_billed, "),
            "{markdown}"
        );

        // The control: with the lock released, the same call on another stream is observed.
        let control = dir.path().join(".anvil/runs/control-run/events.jsonl");
        cfg.eval_events_path = Some(control.clone());
        let source = headless_summary::Source::from_config(&cfg, None);
        let mut output = Vec::new();
        finalize_interrupted_direct_command(&cfg, "--prompt", Some(&source), &mut output).unwrap();
        let recorded = records(&control);
        assert_eq!(recorded.len(), 1, "{recorded:?}");
        assert_eq!(recorded[0]["record"], "observed");
        assert_eq!(recorded[0]["sends"]["settled"], 1);
        let summary: Value =
            serde_json::from_str(String::from_utf8(output).unwrap().trim_end()).unwrap();
        assert_eq!(summary["run_budget"]["record"], "observed");
    }

    /// Codex-3 S (PM: direct commands only): a REPL session records neither object. Its events,
    /// `summary.md`, and summary are as before #1015, with no key, no section, and no zero, even
    /// with a wallet selected.
    #[test]
    fn a_repl_session_records_no_wallet_or_stage_state() {
        let wallet = crate::structured_budget::test_support::TestWallet::open(|_| {});
        wallet.send(50, None).unwrap();
        let (_sandbox, dir) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
        let events = dir.path().join(".anvil/runs/test-run/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events.clone());
        cfg.field_sources.run_budget = Some(wallet.handle.clone());
        assert!(matches!(cfg.action, Action::Repl));
        assert!(DirectCommandCompletionGuard::start(&cfg).is_none());

        emit_run_start(&cfg);
        emit_run_stop(&cfg, &Ok(()));

        let text = std::fs::read_to_string(&events).unwrap();
        for name in [
            "run_budget_summary",
            "structured_stages_summary",
            "structured_stage_checks",
        ] {
            assert!(!text.contains(name), "{name}: {text}");
        }
        let markdown =
            std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
        assert!(!markdown.contains("Run budget"), "{markdown}");
        assert!(!markdown.contains("Structured stages"), "{markdown}");
        let summary: Value = serde_json::from_str(&headless_summary::render(
            &headless_summary::Source::from_config(&cfg, None),
        ))
        .unwrap();
        assert!(summary.get("run_budget").is_none(), "{summary}");
        assert!(summary.get("structured_stages").is_none(), "{summary}");
    }

    #[test]
    fn run_lifecycle_records_incomplete_stop_reason() {
        let (_sandbox, dir) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
        let events = dir.path().join(".anvil/runs/test-run/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events.clone());

        emit_run_start(&cfg);
        let result: anyhow::Result<()> = Err(anyhow::anyhow!("boom"));
        emit_run_stop(&cfg, &result);

        let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
        assert!(summary.contains("Status: incomplete"));
        assert!(summary.contains("Command status: failed"));
        assert!(summary.contains("Command completion: failed"));
        assert!(summary.contains("Task status: failed"));
        assert!(summary.contains("Process: REPL exited cleanly (not task status)"));
        assert!(summary.contains("Session/REPL status: process_exited"));
        assert!(summary.contains("Recovery next action: fix_command_failure"));
        assert!(summary.contains("Stop reason: boom"));
        assert!(summary.contains("Failure kind: process_failure"));
    }

    #[test]
    fn run_lifecycle_does_not_mask_partial_release_gate_as_complete() {
        let (_sandbox, dir) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
        let events = dir.path().join(".anvil/runs/test-run/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events.clone());

        emit_run_start(&cfg);
        eval_events::emit(
            cfg.eval_events_path.as_deref(),
            json!({
                "event": "ultra_final_acceptance",
                "runtime_acceptance_passed": true,
                "runtime_acceptance_status": "pass",
                "final_acceptance_status": "partial",
                "release_gate_status": "partial",
                "release_gate_reasons": ["browser_readiness_or_interaction_evidence_required:browser_readiness_evidence_missing"],
                "browser_readiness_status": "unavailable:browser_readiness_evidence_missing",
                "interaction_evidence_status": "unavailable:interaction_evidence_missing",
            }),
        );
        let result: anyhow::Result<()> = Ok(());
        emit_run_stop(&cfg, &result);

        let event_text = std::fs::read_to_string(&events).unwrap();
        assert!(
            event_text.contains("\"completion_status\":\"complete_with_partial_release_gate\"")
        );
        assert!(event_text.contains("\"task_status\":\"partial\""));
        assert!(event_text.contains("\"release_gate_status\":\"partial\""));
        let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
        assert!(summary.contains("Status: complete_with_partial_release_gate"));
        assert!(summary.contains("Task status: partial"));
        assert!(summary.contains("Command completion: completed"));
        assert!(summary.contains("Runtime acceptance: pass"));
        assert!(summary.contains("Final acceptance: partial"));
        assert!(summary.contains("Release gate: partial"));
        assert!(
            summary.contains(
                "Next action: collect_missing_release_evidence_or_continue_release_recovery"
            ),
            "{summary}"
        );
        assert!(!summary.contains("\nStatus: complete\nAction: Repl\nStop reason: completed"));
    }

    #[test]
    fn run_lifecycle_does_not_mask_browser_http_500_release_failure_as_complete() {
        let (_sandbox, dir) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
        let events = dir.path().join(".anvil/runs/test-run/events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events.clone());

        emit_run_start(&cfg);
        eval_events::emit(
            cfg.eval_events_path.as_deref(),
            json!({
                "event": "ultra_final_acceptance",
                "runtime_acceptance_passed": true,
                "runtime_acceptance_status": "pass",
                "final_acceptance_status": "incomplete",
                "release_gate_status": "failed",
                "release_gate_reasons": ["browser_readiness_failed:http_500"],
                "browser_readiness_status": "failed:http_500",
                "interaction_evidence_status": "not_checked",
            }),
        );
        let result: anyhow::Result<()> = Ok(());
        emit_run_stop(&cfg, &result);

        let event_text = std::fs::read_to_string(&events).unwrap();
        assert!(event_text.contains("\"completion_status\":\"incomplete_release_gate_failed\""));
        assert!(event_text.contains("\"task_status\":\"failed\""));
        assert!(event_text.contains("\"browser_readiness_status\":\"failed:http_500\""));
        let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
        assert!(summary.contains("Status: incomplete_release_gate_failed"));
        assert!(summary.contains("Task status: failed"));
        assert!(summary.contains("Release gate: failed"));
        assert!(summary.contains("- browser_readiness_failed:http_500"));
        assert!(!summary.contains("\nStatus: complete\nAction: Repl\nStop reason: completed"));
    }

    #[test]
    fn read_only_actions_do_not_need_the_write_sandbox() {
        for action in [
            Action::Runs(crate::config::RunsRequest::default()),
            Action::UxDemo,
            Action::ModelProbe,
            Action::Doctor,
        ] {
            assert!(!action_uses_write_sandbox(&action), "{action:?}");
        }
        for action in [
            Action::Repl,
            Action::Prompt("goal".into()),
            Action::Workflow(PathBuf::from("def.yaml"), PathBuf::from("origin")),
        ] {
            assert!(action_uses_write_sandbox(&action), "{action:?}");
        }
    }

    /// Issue #1062: the direct CLI's terminal writer records the same event sequence at 0 ms and
    /// at a positive total: exactly one `time_profile` right after the stop, on success, failure
    /// and interruption. Only the measured value differs; an unobserved value stays null.
    #[test]
    fn a_direct_run_records_the_same_event_sequence_at_0_and_7_ms_after_each_stop() {
        for (status, result) in [
            (DirectCommandStatus::Completed, Ok(())),
            (
                DirectCommandStatus::Failed,
                Err(anyhow::anyhow!("provider failed")),
            ),
            (
                DirectCommandStatus::Interrupted,
                Err(anyhow::anyhow!("interrupted by user")),
            ),
        ] {
            let mut sequences: Vec<Vec<String>> = Vec::new();
            for duration_ms in [0_u64, 7] {
                let dir = tempfile::tempdir().unwrap();
                let events = dir.path().join(".anvil/runs/test-run/events.jsonl");
                std::fs::create_dir_all(events.parent().unwrap()).unwrap();
                let mut cfg = config(dir.path().to_path_buf());
                cfg.eval_events_path = Some(events.clone());
                eval_events::emit(
                    cfg.eval_events_path.as_deref(),
                    json!({
                        "event": "provider_turn_duration",
                        "caller_scope": "executor",
                        "duration_ms": duration_ms,
                    }),
                );

                emit_direct_command_stop_with_status(&cfg, "--prompt", &result, status);

                let recorded: Vec<Value> = std::fs::read_to_string(&events)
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
                    "{status:?} at {duration_ms} ms: {names:?}"
                );
                assert_eq!(
                    names.iter().filter(|name| *name == "time_profile").count(),
                    1,
                    "{status:?} at {duration_ms} ms: {names:?}"
                );
                let profile = &recorded[stop + 1];
                assert_eq!(profile["lifecycle_stage"], "direct_cli_command");
                assert_eq!(profile["command"], "--prompt");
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
                        "{status:?} at {duration_ms} ms: {key} is not null"
                    );
                }
                sequences.push(names);
            }
            assert_eq!(
                sequences[0], sequences[1],
                "{status:?}: the event sequence changed with the measured total"
            );
        }
    }

    #[test]
    fn protected_path_end_kind_record_keeps_raw_reason_without_prefix() {
        let _state = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let events = root.join("events-a.jsonl");
        let protected = root.join("events-b.jsonl");
        let protected_other = root.join("events-c.jsonl");
        for path in [&protected, &protected_other] {
            std::fs::write(
                path,
                format!(
                    "{}\n",
                    json!({"event": "route_confirmed", "profile": "ingest"})
                ),
            )
            .unwrap();
        }
        let _allow = crate::tools::allow_policy::install(
            false,
            &[crate::tools::allow_policy::AllowTarget::Read],
        );
        let _events = crate::tools::host_write::TestEventsGuard::enter(&events);
        crate::tools::host_write::reset_for_tests();
        assert!(
            !crate::tools::host_write::write_file(
                &root,
                &root.join("missing-plan.yaml"),
                b"x",
                "scaffold"
            )
            .unwrap()
        );
        let mut cfg = config(root.clone());
        cfg.eval_events_path = Some(events.clone());
        cfg.state_dir = root.join("state");
        cfg.action = Action::RunPlan(PathBuf::from("missing-plan.yaml"));
        let _scope = crate::tui::repl::run_exit::SessionScope::enter(&cfg);
        let mut protected_cfg = cfg.clone();
        protected_cfg.eval_events_path = Some(protected.clone());
        crate::tui::repl::run_exit::test_protect_failure_and_command(
            &protected,
            &protected_cfg,
            "/run-plan missing-plan.yaml",
            None,
        );
        let mut protected_other_cfg = cfg.clone();
        protected_other_cfg.eval_events_path = Some(protected_other.clone());
        crate::tui::repl::run_exit::test_protect_failure_and_command(
            &protected_other,
            &protected_other_cfg,
            "/other protected command",
            None,
        );
        let error = run_config(cfg, None, None).expect_err("missing plan must fail");
        let raw_reason = error
            .chain()
            .nth(1)
            .map(ToString::to_string)
            .unwrap_or_else(|| panic!("no original reason: {error:#}"));
        let prefix = "host write refused by --allow read";
        let screen = format!("{error:#}");
        assert!(screen.starts_with(&format!("{prefix}: ")), "{screen}");
        assert_eq!(screen.matches(prefix).count(), 1, "{screen}");
        assert!(screen.contains(&raw_reason), "{screen}");
        assert!(raw_reason.contains("missing-plan.yaml"), "{raw_reason}");
        for (path, label) in [(&protected, "first"), (&protected_other, "second")] {
            let event_text = std::fs::read_to_string(path).unwrap();
            let stop: Value = event_text
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .rfind(|event| event["event"] == "tui_command_stop")
                .unwrap_or_else(|| panic!("no {label} protected tui_command_stop: {event_text}"));
            let reason = stop["stop_reason"].as_str().unwrap_or_default();
            assert_eq!(reason, raw_reason, "{label}: {reason}");
            assert!(!reason.contains("host write refused"), "{label}: {reason}");
            assert!(reason.contains("missing-plan.yaml"), "{label}: {reason}");
        }
    }

    #[test]
    fn community_profile_violation_keeps_failure_kind_with_prefix() {
        let _state = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let events = root.join("events.jsonl");
        let _allow = crate::tools::allow_policy::install(
            false,
            &[crate::tools::allow_policy::AllowTarget::Read],
        );
        let _events = crate::tools::host_write::TestEventsGuard::enter(&events);
        crate::tools::host_write::reset_for_tests();
        assert!(
            !crate::tools::host_write::write_file(
                &root,
                &root.join("community_schema_missing"),
                b"x",
                "scaffold"
            )
            .unwrap()
        );
        let mut cfg = config(root.clone());
        cfg.eval_events_path = Some(events.clone());
        cfg.state_dir = root.join("state");
        cfg.offline = true;
        cfg.profile = "community-mini-app".to_string();
        cfg.action = Action::Prompt("build the example counter app".to_string());
        let error = run_config(cfg, None, None).expect_err("community verification must fail");
        let event_text = std::fs::read_to_string(&events).unwrap();
        let stop: Value = event_text
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .rfind(|event| event["event"] == "run_stop")
            .unwrap_or_else(|| panic!("no run_stop: {event_text}"));
        assert_eq!(
            stop["failure_kind"].as_str(),
            Some("community_profile_violation"),
            "{stop}"
        );
        assert_eq!(
            stop["stop_reason"].as_str(),
            Some(
                "host write refused by --allow read: community_profile_violation:community_schema_missing"
            ),
            "{stop}"
        );
        let screen = format!("{error:#}");
        assert!(
            screen.starts_with("host write refused by --allow read: community_profile_violation:"),
            "{screen}"
        );
    }

    #[test]
    fn refusal_context_keeps_original_exit_code_classification() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let events = root.join("events.jsonl");
        let events_text = format!(
            "{}\n{}\n{}\n",
            json!({"event": "run_start"}),
            json!({
                "event": "host_write_suppressed",
                "operation": "write",
                "path": "src/interrupted.tsx",
                "trigger": "scaffold",
                "allow_scope": "read",
            }),
            json!({
                "event": "loop_stop",
                "missing_paths": ["src/interrupted.tsx"],
                "reason": "scaffold_artifact_follow_through_exhausted",
            }),
        );
        std::fs::write(&events, events_text).unwrap();
        let cases = [
            (
                "argument",
                cli_argument_error(anyhow::anyhow!("invalid argument")),
                2,
            ),
            ("interrupted", anyhow::anyhow!("interrupted by user"), 130),
            (
                "refused path with interrupted word",
                anyhow::anyhow!("missing scaffold paths: src/interrupted.tsx"),
                1,
            ),
        ];
        for (label, error, expected_code) in cases {
            let first_message = error.to_string();
            let chain = format!("{error:#}");
            let before = cli_error_exit_code(&error);
            assert_eq!(before, expected_code, "{label}: before prefix: {error:#}");
            let prefix =
                tools::host_write::scope_refusal_prefix(&root, Some(&events), &first_message)
                    .unwrap_or_else(|| panic!("{label}: no refusal decision: {first_message}"));
            let attached =
                tools::host_write::attach_scope_refusal_prefix(error, Some(prefix.clone()));
            assert_eq!(
                cli_error_exit_code(&attached),
                before,
                "{label}: exit code changed after prefix: {attached:#}"
            );
            let displayed = format!("{attached:#}");
            assert_eq!(
                displayed,
                format!("{prefix}: {chain}"),
                "{label}: screen line"
            );
            assert_eq!(
                displayed.matches(&prefix).count(),
                1,
                "{label}: {displayed}"
            );
        }
    }

    fn run_ignored_self_test(test_name: &str, envs: &[(&str, &str)]) -> std::process::ExitStatus {
        let exe = std::env::current_exe().unwrap();
        let mut command = std::process::Command::new(exe);
        command.args(["--ignored", "--exact", test_name, "--nocapture"]);
        for (key, value) in envs {
            command.env(key, value);
        }
        command.status().unwrap()
    }
}
