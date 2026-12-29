#[path = "repl/confirmed_scope.rs"]
mod confirmed_scope;
#[path = "repl/keep_open.rs"]
mod keep_open;
#[path = "repl/model_switch.rs"]
pub mod model_switch;
#[path = "repl/next_request.rs"]
mod next_request;
#[path = "repl/pack_selection.rs"]
pub mod pack_selection;
pub(crate) mod run_exit;

use std::io::{self, IsTerminal, Write};
use std::path::Path;

use anyhow::{Context, bail};
use rustyline::error::ReadlineError;

use crate::config::Config;
use crate::tools::profile_tools::pre_run::refused_before_gate_one;
#[cfg(test)]
use crate::tui::boundary_shell::interactive_confirm::cancel_pending_gate_one;
#[cfg(test)]
use crate::tui::boundary_shell::interactive_confirm::handle_gate_one_input;
use crate::tui::boundary_shell::interactive_confirm::{
    GateOneInput, awaiting_confirmation_hash, handle_gate_one_input_with_explicit,
};
use crate::tui::editor::{PromptInterruptAction, ReplEditor, normalize_multiline_input};
use crate::tui::markdown::TerminalMarkdownRenderer;
use crate::tui::{InteractionUi, OutputRenderer, TerminalUi};

pub fn run(config: Config) -> anyhow::Result<()> {
    let context = pack_selection::ReplPackContext::from_config(&config);
    run_with_pack_context(config, context, None)
}

pub(crate) fn run_with_pack_context(
    config: Config,
    pack_context: pack_selection::ReplPackContext,
    summary_source: Option<crate::headless_summary::SourceHandle>,
) -> anyhow::Result<()> {
    crate::planner::structured_stages::session_policy::resolve_from_env()?;
    let stdin_is_terminal = io::stdin().is_terminal();
    let interactive_tty = stdin_is_terminal && io::stdout().is_terminal();
    if !stdin_is_terminal {
        if !config.fresh_session
            && let Some(resume) = config.resume.as_deref()
        {
            validate_saved_session_resume(&config.state_dir, resume)?;
        }
        bail!("stdin is not a TTY; pass --prompt or an action flag");
    }

    crate::tui::banner::print_startup_banner(&config)?;
    for warning in crate::providers::startup::warnings(&config, stdin_is_terminal)
        .into_iter()
        .chain(crate::config::workspace_dotenv_notice(&config))
    {
        eprintln!("{warning}");
    }
    let ui = TerminalUi::new_with_input_queue(&config);
    let renderer = TerminalMarkdownRenderer::for_stdout();
    let next_request::RunParts {
        mut config,
        mut planner,
        mut execution,
        mut boundary_shell,
    } = next_request::build_run(config, None)?;
    let restored = crate::tui::boundary_shell::restore::restore_repl_startup(&mut boundary_shell);
    for notice in restored.notices() {
        eprintln!("{notice}");
    }
    let mut active_identity = restored.into_identity();
    // The exact directory the latest Gate 1 card froze, if it pinned a pack. Its
    // confirmation revalidates this directory, not a re-searched selector.
    let mut active_pack_directory: Option<std::path::PathBuf> = None;
    let mut directive_round = 0_u32;
    let mut next_request = next_request::NextRequest::new(config.eval_events_path.clone());
    macro_rules! run_refs {
        () => {
            next_request::RunRefs::new(
                &mut config,
                &mut planner,
                &mut execution,
                &mut boundary_shell,
                &mut active_identity,
                &mut active_pack_directory,
                &mut directive_round,
            )
        };
    }
    let mut editor = ReplEditor::new(&config)?;
    let history_path = crate::tui::history::prepare_workspace_history_path(
        &config.state_dir,
        &config.workspace_root,
    )
    .ok();
    if let Some(history_path) = history_path.as_deref() {
        let _ = editor.load_history(history_path);
    }
    let mut last_result = None;
    let mut resolution_state = crate::providers::startup_model::PendingModelResolution::default();

    loop {
        let (line, from_queue) = if let Some(line) = ui.take_queued_input() {
            eprintln!(
                "processing queued: {}",
                crate::tui::input_queue::preview(&line)
            );
            (line, true)
        } else {
            let _prompt_guard = ui.pause_for_prompt();
            let pending = ui.take_pending_input().unwrap_or_default();
            match editor.readline_with_initial("commandagent> ", (&pending, "")) {
                Ok(line) => (line, false),
                Err(ReadlineError::Interrupted) => match editor.take_interrupt_action() {
                    PromptInterruptAction::ClearLine => continue,
                    PromptInterruptAction::WarnBeforeExit => {
                        eprintln!("press Ctrl+C again to exit");
                        continue;
                    }
                    PromptInterruptAction::Exit => {
                        run_exit::record_normal_end(run_exit::NormalEnd::CtrlC);
                        break;
                    }
                },
                Err(ReadlineError::Eof) => {
                    run_exit::record_normal_end(run_exit::NormalEnd::Eof);
                    break;
                }
                Err(err) => return Err(err.into()),
            }
        };
        let raw_line = line;
        let line = normalize_multiline_input(&raw_line);
        let line = line.trim();
        let strict_confirmation = strict_confirmation_enabled();
        let pending_confirm = match handle_gate_one_input_with_explicit(
            &raw_line,
            line.strip_prefix("/confirm ").map(str::trim),
            awaiting_confirmation_hash(boundary_shell.state()),
            strict_confirmation,
            interactive_tty,
            from_queue,
        ) {
            GateOneInput::EmptyRefused { message } => {
                render_and_remember(&renderer, &mut last_result, message)?;
                ui.reset_interrupt();
                continue;
            }
            GateOneInput::Cancel => {
                match next_request.restore(run_refs!(), next_request::RestoreTarget::Cancel) {
                    Ok(()) => {
                        let destination = next_request::cancel_destination(boundary_shell.state());
                        render_and_remember(
                            &renderer,
                            &mut last_result,
                            format!(
                                "Cancelled the pending Gate 1 card; returning to {destination}."
                            ),
                        )?;
                    }
                    Err(error) => {
                        render_and_remember(
                            &renderer,
                            &mut last_result,
                            format!("Cancellation refused: {error}"),
                        )?;
                    }
                }
                ui.reset_interrupt();
                continue;
            }
            GateOneInput::ShorthandRefused { message } => {
                render_and_remember(
                    &renderer,
                    &mut last_result,
                    format!("Confirmation refused: {message}"),
                )?;
                ui.reset_interrupt();
                continue;
            }
            GateOneInput::Confirm { supplied_hash } => Some(supplied_hash),
            GateOneInput::Other => None,
        };
        if line.is_empty() {
            continue;
        }
        crate::structured_budget::outcome::begin_command(&config);
        if crate::tui::slash::is_exit_command(line) {
            run_exit::record_normal_end(run_exit::NormalEnd::Exit);
            break;
        }
        let _ = editor.add_history_entry(line);
        let words = crate::tui::slash::parse_words(line);
        match words.first().map(String::as_str) {
            Some("/model") | Some("/provider") => {
                let command = words[0].as_str();
                let result = model_switch::handle_command(
                    &mut config,
                    &mut execution,
                    &mut planner,
                    command,
                    &words[1..],
                    &pack_context,
                    &model_switch::RealBackend,
                )
                .map(|outcome| match outcome {
                    model_switch::Outcome::Applied(message) => {
                        resolution_state.reset();
                        config
                            .field_sources
                            .cold_start
                            .reset_renegotiation_settled();
                        ui.publish_status(crate::tui::status::UiStatus::from_config(&config));
                        message
                    }
                    model_switch::Outcome::Display(message) => message,
                });
                render_command_result(&renderer, &mut last_result, result)?;
                ui.reset_interrupt();
                continue;
            }
            Some("/profile") => {
                let result = update_profile(&config, &words).map(|updated| {
                    config = updated;
                    ui.publish_status(crate::tui::status::UiStatus::from_config(&config));
                    format!(
                        "Profile set to `{}` for new Gate 1 cards. Existing cards remain unchanged.",
                        config.profile
                    )
                });
                render_command_result(&renderer, &mut last_result, result)?;
                ui.reset_interrupt();
                continue;
            }
            Some("/clear") => {
                let result = require_no_arguments(&words, "/clear").and_then(|()| clear_screen());
                if let Err(error) = result {
                    render_and_remember(&renderer, &mut last_result, error.to_string())?;
                }
                ui.reset_interrupt();
                continue;
            }
            Some("/last") => {
                if let Err(error) = require_no_arguments(&words, "/last") {
                    render_and_remember(&renderer, &mut last_result, error.to_string())?;
                } else {
                    renderer.render_assistant(
                        last_result
                            .as_deref()
                            .unwrap_or("No previous REPL result is available."),
                    )?;
                }
                ui.reset_interrupt();
                continue;
            }
            Some("/detail") => {
                let detail = match require_no_arguments(&words, "/detail") {
                    Ok(()) => {
                        render_gate_one_detail(&config, boundary_shell.state(), &pack_context)
                    }
                    Err(error) => Err(error),
                };
                render_command_result(&renderer, &mut last_result, detail)?;
                ui.reset_interrupt();
                continue;
            }
            _ => {}
        }
        if line == "/packs" {
            let (profile, intent) = active_identity
                .as_ref()
                .map(|identity| (identity.profile.as_str(), identity.intent.as_str()))
                .unwrap_or_else(|| {
                    (
                        config.profile.as_str(),
                        config.resolved_run_intent().as_str(),
                    )
                });
            // One line per selector a card can choose, resolved through the same
            // locator a card uses, so the list and a card cannot read different
            // supply sources for one selector (Issue #1057).
            render_command_result(
                &renderer,
                &mut last_result,
                Ok(crate::pack_actions::render_repl_list(
                    profile,
                    intent,
                    pack_context.locator(),
                )),
            )?;
            ui.reset_interrupt();
            continue;
        }
        if line == "/runs" {
            let listed = crate::tui::slash::handle_command(
                line,
                &config,
                &mut *planner,
                &mut *execution,
                &ui,
            )
            .map(|_| {
                crate::runs::render_runs_table_with_current(
                    &config.workspace_root,
                    config.eval_events_path.as_deref(),
                )
            });
            render_command_result(&renderer, &mut last_result, listed)?;
            ui.reset_interrupt();
            continue;
        }
        if line == "/pack" || line.starts_with("/pack ") {
            let selector = line.strip_prefix("/pack").unwrap_or_default().trim();
            let Some(identity) = active_identity.clone() else {
                render_and_remember(
                    &renderer,
                    &mut last_result,
                    "Pack change refused: no failed confirmed run is active at Gate 4.",
                )?;
                ui.reset_interrupt();
                continue;
            };
            if let Some(message) = generic_pack_refusal(&identity) {
                render_and_remember(&renderer, &mut last_result, message)?;
                ui.reset_interrupt();
                continue;
            }
            let _ = next_request.begin(run_refs!(), next_request::BeginKind::PackStart);
            let changed = begin_gate_four_pack_change(
                &mut boundary_shell,
                &identity,
                &config,
                selector,
                &pack_context,
            );
            let (changed, changed_directory) = match changed {
                Ok(result) => result,
                Err(error) => {
                    render_and_remember(
                        &renderer,
                        &mut last_result,
                        format!("Pack change refused: {error}"),
                    )?;
                    ui.reset_interrupt();
                    continue;
                }
            };
            let changed = changed.clone();
            let full_card = match render_gate_one_full_card(&config, &changed, &pack_context) {
                Ok(card) => card,
                Err(error) => {
                    let outcome = next_request.take_rollback(run_refs!());
                    let notice = keep_open::card_failure_notice(
                        &config,
                        &pack_context,
                        strict_confirmation,
                        interactive_tty,
                        &format!("{error:#}"),
                        &outcome,
                        boundary_shell.state(),
                    );
                    render_and_remember(&renderer, &mut last_result, notice)?;
                    ui.reset_interrupt();
                    continue;
                }
            };
            let record_notice = match crate::tui::boundary_shell::transcript::append(
                &config.state_dir,
                "Gate 1 pack change proposal",
                &full_card,
            ) {
                Ok(_) => None,
                Err(error) => Some(keep_open::proposal_record_notice(
                    pack_context.locale(),
                    keep_open::ProposalKind::GateOnePackChange,
                    &format!("{error:#}"),
                )),
            };
            let card = match render_gate_one_card(
                &config,
                &changed,
                &pack_context,
                interactive_tty,
                strict_confirmation,
            ) {
                Ok(card) => card,
                Err(error) => {
                    let outcome = next_request.take_rollback(run_refs!());
                    let notice = keep_open::card_failure_notice(
                        &config,
                        &pack_context,
                        strict_confirmation,
                        interactive_tty,
                        &format!("{error:#}"),
                        &outcome,
                        boundary_shell.state(),
                    );
                    render_and_remember(&renderer, &mut last_result, notice)?;
                    ui.reset_interrupt();
                    continue;
                }
            };
            let card = match record_notice {
                Some(notice) => format!("{notice}\n\n{card}"),
                None => card,
            };
            render_and_remember(&renderer, &mut last_result, card)?;
            active_pack_directory = changed_directory;
            ui.reset_interrupt();
            continue;
        }
        if let Some(raw) = line.strip_prefix("/directive ").map(str::trim) {
            let target_run_id = match boundary_run_id(config.eval_events_path.as_deref()) {
                Ok(run_id) => run_id,
                Err(error) => {
                    render_and_remember(
                        &renderer,
                        &mut last_result,
                        format!("Directive refused: {error}"),
                    )?;
                    ui.reset_interrupt();
                    continue;
                }
            };
            let next_round = match boundary_shell.next_directive_round(&target_run_id) {
                Ok(round) => round.max(directive_round.saturating_add(1)),
                Err(error) => {
                    render_and_remember(
                        &renderer,
                        &mut last_result,
                        format!("Directive refused: {error}"),
                    )?;
                    ui.reset_interrupt();
                    continue;
                }
            };
            let _ = next_request.begin(run_refs!(), next_request::BeginKind::DirectiveStart);
            let directive = match begin_directive_for(
                &mut boundary_shell,
                active_identity.as_ref(),
                &config,
                raw,
                &target_run_id,
                next_round,
            ) {
                Ok(directive) => directive,
                Err(refused) => {
                    render_and_remember(&renderer, &mut last_result, refused)?;
                    ui.reset_interrupt();
                    continue;
                }
            };
            let gate_label = if directive.artifact().issued_gate == "gate_3" {
                "Gate 3"
            } else {
                "Gate 4"
            };
            let proposal = render_directive_proposal(
                &config,
                gate_label,
                raw,
                directive.hash(),
                &directive.artifact().target_run_id,
                directive.artifact().round,
            );
            let record_notice = match crate::tui::boundary_shell::transcript::append(
                &config.state_dir,
                &format!("{gate_label} directive proposal"),
                &proposal,
            ) {
                Ok(_) => None,
                Err(error) => Some(keep_open::proposal_record_notice(
                    pack_context.locale(),
                    keep_open::ProposalKind::Directive,
                    &format!("{error:#}"),
                )),
            };
            let proposal = match record_notice {
                Some(notice) => format!("{notice}\n\n{proposal}"),
                None => proposal,
            };
            render_and_remember(&renderer, &mut last_result, proposal)?;
            ui.reset_interrupt();
            continue;
        }
        if let Some(directive_hash) = line.strip_prefix("/confirm-directive ").map(str::trim) {
            let Some(identity) = active_identity.clone() else {
                render_and_remember(
                    &renderer,
                    &mut last_result,
                    "Directive confirmation refused: no confirmed terminal run is active.",
                )?;
                ui.reset_interrupt();
                continue;
            };
            if let Some(message) = crate::tui::boundary_shell::generic_route::is_generic_profile(
                &identity.profile,
            )
            .then_some(
                crate::tui::boundary_shell::generic_route::GENERIC_CONFIRM_DIRECTIVE_OUT_OF_SCOPE,
            ) {
                render_and_remember(&renderer, &mut last_result, message)?;
                ui.reset_interrupt();
                continue;
            }
            let directive = match confirm_directive_for(
                &mut boundary_shell,
                &identity,
                &config,
                directive_hash,
            ) {
                Ok(directive) => directive,
                Err(refused) => {
                    render_and_remember(&renderer, &mut last_result, refused)?;
                    ui.reset_interrupt();
                    continue;
                }
            };
            let Some(events_path) = config.eval_events_path.clone() else {
                let outcome = next_request.settle(run_refs!());
                let message = keep_open::directive_continuation_refusal(
                    pack_context.locale(),
                    "Directive continuation refused: the failed run has no event stream.",
                    &outcome,
                );
                render_and_remember(&renderer, &mut last_result, message)?;
                ui.reset_interrupt();
                continue;
            };
            let continuation = match boundary_shell.prepare_confirmed_continuation(
                &config.workspace_root,
                &events_path,
                &identity,
                &directive,
            ) {
                Ok(continuation) => continuation,
                Err(error) => {
                    let outcome = next_request.settle(run_refs!());
                    let message = keep_open::directive_continuation_refusal(
                        pack_context.locale(),
                        &format!("Directive continuation refused: {error}"),
                        &outcome,
                    );
                    render_and_remember(&renderer, &mut last_result, message)?;
                    ui.reset_interrupt();
                    continue;
                }
            };
            let mut dispatch_config = config.clone();
            apply_confirmed_identity(&mut dispatch_config, &identity);
            let command = format!("/run-ultra-plan {}", continuation.plan_workspace_path);
            run_exit::record_dispatch_start(
                config.eval_events_path.as_deref(),
                &dispatch_config,
                &command,
            );
            let confirmed_text = format!(
                "Persisted directive confirmation: `{}`\n\nContinuing target run `{}` at directive round {} in the same workspace.",
                continuation.directive_hash,
                continuation.target_run_id,
                continuation.directive_round,
            );
            let transcript_label = if directive.artifact().issued_gate == "gate_3" {
                "Gate 3 directive confirmation"
            } else {
                "Gate 4 directive confirmation"
            };
            if let Err(error) = crate::tui::boundary_shell::transcript::append(
                &config.state_dir,
                transcript_label,
                &confirmed_text,
            ) {
                let reason = format!("{error:#}");
                let failed: anyhow::Result<String> = Err(anyhow::Error::msg(reason.clone()));
                run_exit::record_dispatch_result(config.eval_events_path.as_deref(), &failed);
                let outcome = next_request.settle(run_refs!());
                let notice = keep_open::confirmation_transcript_notice(
                    pack_context.locale(),
                    keep_open::ConfirmationKind::Directive,
                    &reason,
                    &outcome,
                );
                render_and_remember(&renderer, &mut last_result, notice)?;
                ui.reset_interrupt();
                continue;
            }
            render_and_remember(&renderer, &mut last_result, confirmed_text)?;
            let mut run_started = false;
            let result = boundary_shell.dispatch_directive(&continuation, || {
                run_started = true;
                with_confirmed_pack_in(&pack_context, &dispatch_config, &identity, || {
                    crate::tui::slash::handle_command(
                        &command,
                        &dispatch_config,
                        &mut *planner,
                        &mut *execution,
                        &ui,
                    )
                })
            });
            run_exit::record_dispatch_result(config.eval_events_path.as_deref(), &result);
            if !run_started {
                let reason = keep_open::result_error_text(&result);
                let outcome = next_request.settle(run_refs!());
                let notice = keep_open::dispatch_not_started_notice(
                    pack_context.locale(),
                    &reason,
                    &outcome,
                );
                render_and_remember(&renderer, &mut last_result, notice)?;
                ui.reset_interrupt();
                continue;
            }
            let outcome = match next_request::sheet_for_result(&identity, &config, &result) {
                Ok((generated, unmeasured_complete)) => {
                    let generated = crate::tui::boundary_shell::sheet::with_directive_metadata(
                        generated,
                        &continuation,
                    );
                    let persisted = next_request
                        .persist_directive_sheet(
                            &config.state_dir,
                            &identity,
                            &generated,
                            continuation.directive_round,
                            config.eval_events_path.as_deref(),
                        )
                        .map_err(|error| format!("{error:#}"));
                    keep_open::SheetOutcome::Ready {
                        sheet: generated,
                        unmeasured_complete,
                        persisted,
                    }
                }
                Err(error) => keep_open::SheetOutcome::BuildFailed(format!("{error:#}")),
            };
            let rendered = keep_open::present_dispatched_outcome(
                &mut boundary_shell,
                &config,
                &identity,
                &pack_context,
                &result,
                outcome,
            );
            render_and_remember(&renderer, &mut last_result, rendered)?;
            directive_round = continuation.directive_round;
            next_request.discard();
            ui.reset_interrupt();
            continue;
        }
        if let Some(card_hash) = pending_confirm.as_deref() {
            let resolved_hash = match resolve_confirmation_hash(
                boundary_shell.state(),
                card_hash,
                strict_confirmation,
            ) {
                Ok(hash) => hash,
                Err(error) => {
                    render_and_remember(
                        &renderer,
                        &mut last_result,
                        format!("Confirmation refused: {error}"),
                    )?;
                    ui.reset_interrupt();
                    continue;
                }
            };
            let identity = match confirm_gate_one(
                &mut boundary_shell,
                &config,
                &pack_context,
                active_pack_directory.as_deref(),
                &resolved_hash,
            ) {
                Ok(identity) => identity,
                Err(refused) => {
                    render_and_remember(&renderer, &mut last_result, refused)?;
                    // The refused card stays unconfirmed; the next card needs a
                    // fresh confirmation. No dispatch or terminal follows.
                    ui.reset_interrupt();
                    continue;
                }
            };
            let mut dispatch_config = config.clone();
            apply_confirmed_identity(&mut dispatch_config, &identity);
            let command = format!(
                "/ultra-plan-run --profile {} {}",
                identity.profile, identity.request
            );
            // The route_confirmed event is already in the stream; record the
            // confirmation's command and dispatch config before any rendering
            // or transcript write can fail or panic.
            run_exit::record_dispatch_start(
                config.eval_events_path.as_deref(),
                &dispatch_config,
                &command,
            );
            let confirmed_text = format!(
                "Persisted confirmation: `{}`\n\nDispatching {} × {} × {}.",
                resolved_hash, identity.profile, identity.intent, identity.task_family
            );
            if let Err(error) = crate::tui::boundary_shell::transcript::append(
                &config.state_dir,
                "Gate 1 confirmation",
                &confirmed_text,
            ) {
                let reason = format!("{error:#}");
                let failed: anyhow::Result<String> = Err(anyhow::Error::msg(reason.clone()));
                run_exit::record_dispatch_result(config.eval_events_path.as_deref(), &failed);
                keep_open::protect_current_stream(&config);
                let outcome = next_request.settle(run_refs!());
                let notice = keep_open::confirmation_transcript_notice(
                    pack_context.locale(),
                    keep_open::ConfirmationKind::GateOne,
                    &reason,
                    &outcome,
                );
                render_and_remember(&renderer, &mut last_result, notice)?;
                ui.reset_interrupt();
                continue;
            }
            render_and_remember(&renderer, &mut last_result, confirmed_text)?;
            let mut run_started = false;
            let result = boundary_shell.dispatch(|_| {
                run_started = true;
                with_confirmed_pack_in(&pack_context, &dispatch_config, &identity, || {
                    crate::tui::slash::handle_command(
                        &command,
                        &dispatch_config,
                        &mut *planner,
                        &mut *execution,
                        &ui,
                    )
                })
            });
            run_exit::record_dispatch_result(config.eval_events_path.as_deref(), &result);
            if !run_started {
                keep_open::protect_current_stream(&config);
                let reason = keep_open::result_error_text(&result);
                let outcome = next_request.settle(run_refs!());
                let notice = keep_open::dispatch_not_started_notice(
                    pack_context.locale(),
                    &reason,
                    &outcome,
                );
                render_and_remember(&renderer, &mut last_result, notice)?;
                ui.reset_interrupt();
                continue;
            }
            let outcome = match next_request::sheet_for_result(&identity, &config, &result) {
                Ok((generated, unmeasured_complete)) => {
                    let persisted = next_request
                        .persist_run_sheet(
                            &config.state_dir,
                            &identity,
                            &generated,
                            config.eval_events_path.as_deref(),
                        )
                        .map_err(|error| format!("{error:#}"));
                    keep_open::SheetOutcome::Ready {
                        sheet: generated,
                        unmeasured_complete,
                        persisted,
                    }
                }
                Err(error) => keep_open::SheetOutcome::BuildFailed(format!("{error:#}")),
            };
            let rendered = keep_open::present_dispatched_outcome(
                &mut boundary_shell,
                &config,
                &identity,
                &pack_context,
                &result,
                outcome,
            );
            render_and_remember(&renderer, &mut last_result, rendered)?;
            active_identity = Some(identity);
            next_request.discard();
            ui.reset_interrupt();
            continue;
        }
        if let Some(refused) = crate::tui::slash::declared_verify_command_refusal(line, &config) {
            render_and_remember(&renderer, &mut last_result, refused)?;
            ui.reset_interrupt();
            continue;
        }
        if let Some(error) = resume_preflight_error(&config.workspace_root, line) {
            render_and_remember(
                &renderer,
                &mut last_result,
                format!("Resume unavailable: {error:#}"),
            )?;
            ui.reset_interrupt();
            continue;
        }
        if crate::tui::boundary_shell::execution_slash_requires_gate_one(line) {
            render_and_remember(
                &renderer,
                &mut last_result,
                crate::tui::repl_output::GATE_ONE_REQUIRED_GUIDANCE,
            )?;
            ui.reset_interrupt();
            continue;
        }
        if !line.starts_with('/') {
            if let Some(refused) = pack_context.startup_refusal() {
                render_and_remember(
                    &renderer,
                    &mut last_result,
                    format!("Gate 1 request refused: {refused}"),
                )?;
                ui.reset_interrupt();
                continue;
            }
            if let Some(refused) = refused_before_gate_one(&config, &*execution) {
                render_and_remember(&renderer, &mut last_result, refused)?;
                ui.reset_interrupt();
                continue;
            }
            let parsed_request = match crate::tui::slash::parse_inline_request(line) {
                Ok(parsed) => parsed,
                Err(error) => {
                    render_and_remember(
                        &renderer,
                        &mut last_result,
                        format!("Gate 1 request refused: {error}"),
                    )?;
                    ui.reset_interrupt();
                    continue;
                }
            };
            if let Some(refusal) = keep_open::short_request_refusal(
                &parsed_request.request,
                boundary_shell.state(),
                pack_context.locale(),
                strict_confirmation,
                interactive_tty,
            ) {
                render_and_remember(&renderer, &mut last_result, refusal)?;
                ui.reset_interrupt();
                continue;
            }
            if let Err(error) = ensure_request_models_resolved(
                &mut config,
                &mut planner,
                &mut execution,
                &ui,
                pack_context.locale(),
                &mut resolution_state,
                summary_source.as_ref(),
            ) {
                render_and_remember(
                    &renderer,
                    &mut last_result,
                    render_resolution_failure(pack_context.locale(), &error),
                )?;
                ui.reset_interrupt();
                continue;
            }
            let card_note =
                match next_request.begin(run_refs!(), next_request::BeginKind::PlainRequest) {
                    Ok(note) => note,
                    Err(refused) => {
                        render_and_remember(
                            &renderer,
                            &mut last_result,
                            format!("Gate 1 request refused: {refused}"),
                        )?;
                        ui.reset_interrupt();
                        continue;
                    }
                };
            let (proposal, pack, suppressed_profile, route_note) =
                match route_gate_one_with_profile_and_note(
                    &config,
                    &pack_context,
                    &parsed_request,
                    &mut *planner,
                    &|| ui.interrupted(),
                ) {
                    Ok(routed) => routed,
                    Err(refused) => {
                        let _ = next_request
                            .restore(run_refs!(), next_request::RestoreTarget::Rollback);
                        render_and_remember(&renderer, &mut last_result, refused)?;
                        ui.reset_interrupt();
                        continue;
                    }
                };
            let card_note = match (route_note, card_note) {
                (Some(route), Some(existing)) => Some(format!("{existing}\n{route}")),
                (Some(route), None) => Some(route),
                (None, existing) => existing,
            };
            let pins = crate::tui::boundary_shell::confirmation::ExecutionPins {
                planner_provider: config
                    .provider_label(crate::config::ProviderRole::Planner)
                    .to_string(),
                planner_model: config.planner_model.clone(),
                executor_provider: config
                    .provider_label(crate::config::ProviderRole::Executor)
                    .to_string(),
                executor_model: config.model.clone(),
                preset: "profile".to_string(),
                think: None,
                openai_compatible_base_url: None,
                openai_compatible_context_budget: None,
            };
            let card_profile = proposal
                .selected
                .as_ref()
                .map(|selected| selected.profile.as_str())
                .unwrap_or(config.profile.as_str());
            let card_goal = crate::tui::boundary_shell::confirmation::card_goal_for_dispatch(
                &config,
                card_profile,
                &parsed_request.request,
            );
            let contract_requirement =
                crate::planner::required_checks::ContractRequirement::from_config(&config);
            let identity = match boundary_shell
                .begin_gate_one_with_locator_and_recovery_and_declaration(
                    proposal,
                    &parsed_request.request,
                    &config.workspace_root,
                    pins,
                    pack.selection.clone(),
                    crate::tui::boundary_shell::GateOneDeclarationOptions::new(
                        crate::tui::boundary_shell::GateOneOptions {
                            locator: Some(pack_context.locator()),
                            recovery_plan_auto_runs: config.recovery_plan_auto_runs,
                        },
                        config.field_sources.declared_verify.commands.clone(),
                        suppressed_profile.unwrap_or_default(),
                    )
                    .with_contract_context(contract_requirement, card_goal),
                ) {
                Ok(identity) => (*identity).clone(),
                Err(error) => {
                    let outcome = next_request.take_rollback(run_refs!());
                    let (heading, message) =
                        crate::tui::boundary_shell::next_request::refusal_output(&error);
                    let mut message = message;
                    if let Err(record_error) = crate::tui::boundary_shell::transcript::append(
                        &config.state_dir,
                        heading,
                        &message,
                    ) {
                        message.push('\n');
                        message.push_str(&keep_open::proposal_record_notice(
                            pack_context.locale(),
                            keep_open::ProposalKind::RequestRefusal,
                            &format!("{record_error:#}"),
                        ));
                        if outcome.restored {
                            message.push(' ');
                            message.push_str(match pack_context.locale() {
                                crate::tui::boundary_shell::locale::GateOneLocale::En => {
                                    "The request was rolled back."
                                }
                                crate::tui::boundary_shell::locale::GateOneLocale::Ja => {
                                    "依頼を元に戻しました。"
                                }
                            });
                        }
                    }
                    if let Some(rollback_error) = &outcome.error {
                        message.push('\n');
                        message.push_str(&match pack_context.locale() {
                            crate::tui::boundary_shell::locale::GateOneLocale::En => {
                                format!("Rolling back failed: {rollback_error}.")
                            }
                            crate::tui::boundary_shell::locale::GateOneLocale::Ja => {
                                format!("元に戻す操作に失敗しました: {rollback_error}。")
                            }
                        });
                    }
                    render_and_remember(&renderer, &mut last_result, message)?;
                    ui.reset_interrupt();
                    continue;
                }
            };
            let full_card = match next_request::render_gate_one_full_card(
                &config,
                &identity,
                &pack_context,
                card_note.as_deref(),
            ) {
                Ok(card) => card,
                Err(error) => {
                    let outcome = next_request.take_rollback(run_refs!());
                    let notice = keep_open::card_failure_notice(
                        &config,
                        &pack_context,
                        strict_confirmation,
                        interactive_tty,
                        &format!("{error:#}"),
                        &outcome,
                        boundary_shell.state(),
                    );
                    render_and_remember(&renderer, &mut last_result, notice)?;
                    ui.reset_interrupt();
                    continue;
                }
            };
            let record_notice = match crate::tui::boundary_shell::transcript::append(
                &config.state_dir,
                "Gate 1 proposal",
                &full_card,
            ) {
                Ok(_) => None,
                Err(error) => Some(keep_open::proposal_record_notice(
                    pack_context.locale(),
                    keep_open::ProposalKind::GateOne,
                    &format!("{error:#}"),
                )),
            };
            let card = match next_request::render_gate_one_card(
                &config,
                &identity,
                &pack_context,
                interactive_tty,
                strict_confirmation,
                card_note.as_deref(),
            ) {
                Ok(card) => card,
                Err(error) => {
                    let outcome = next_request.take_rollback(run_refs!());
                    let notice = keep_open::card_failure_notice(
                        &config,
                        &pack_context,
                        strict_confirmation,
                        interactive_tty,
                        &format!("{error:#}"),
                        &outcome,
                        boundary_shell.state(),
                    );
                    render_and_remember(&renderer, &mut last_result, notice)?;
                    ui.reset_interrupt();
                    continue;
                }
            };
            let card = match record_notice {
                Some(notice) => format!("{notice}\n\n{card}"),
                None => card,
            };
            render_and_remember(&renderer, &mut last_result, card)?;
            // Keep the exact directory this card froze, so its confirmation
            // revalidates that directory rather than re-searching the selector.
            active_pack_directory = pack.directory;
            ui.reset_interrupt();
            continue;
        }
        if crate::tui::slash::command_uses_model(line)
            && !crate::tui::slash::model_command_input_is_refused(line, &config)
            && let Err(error) = ensure_request_models_resolved(
                &mut config,
                &mut planner,
                &mut execution,
                &ui,
                pack_context.locale(),
                &mut resolution_state,
                summary_source.as_ref(),
            )
        {
            render_and_remember(
                &renderer,
                &mut last_result,
                render_resolution_failure(pack_context.locale(), &error),
            )?;
            ui.reset_interrupt();
            continue;
        }
        render_command_result(
            &renderer,
            &mut last_result,
            crate::tui::slash::handle_command(line, &config, &mut *planner, &mut *execution, &ui),
        )?;
        ui.reset_interrupt();
    }
    if let Some(history_path) = history_path.as_deref() {
        let _ = editor.save_history(history_path);
    }
    Ok(())
}

/// Gate 1 up to its card: the routed proposal and the pack it freezes, or the refusal the
/// REPL shows.
#[cfg(test)]
fn route_gate_one(
    config: &Config,
    pack_context: &pack_selection::ReplPackContext,
    parsed_request: &crate::tui::slash::ParsedInlineRequest,
    planner: &mut dyn crate::providers::ChatClient,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<
    (
        crate::tui::boundary_shell::ambiguity::RouteProposal,
        GateOnePack,
    ),
    String,
> {
    route_gate_one_with_profile(config, pack_context, parsed_request, planner, is_cancelled)
        .map(|(proposal, pack, _)| (proposal, pack))
}

#[cfg(test)]
fn route_gate_one_with_profile(
    config: &Config,
    pack_context: &pack_selection::ReplPackContext,
    parsed_request: &crate::tui::slash::ParsedInlineRequest,
    planner: &mut dyn crate::providers::ChatClient,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<
    (
        crate::tui::boundary_shell::ambiguity::RouteProposal,
        GateOnePack,
        Option<String>,
    ),
    String,
> {
    route_gate_one_with_profile_and_note(
        config,
        pack_context,
        parsed_request,
        planner,
        is_cancelled,
    )
    .map(|(proposal, pack, suppressed, _)| (proposal, pack, suppressed))
}

fn restart_step_reaches_card(
    config: &Config,
    request_text: &str,
    profile: &str,
    intent: Option<crate::planner::adjudication::contract::IntentId>,
) -> bool {
    let profile_id = crate::planner::profile::ProfileId::parse(profile);
    let deterministic = crate::tui::boundary_shell::route::deterministic_route(
        crate::tui::boundary_shell::route::RouteRequest {
            request: request_text,
            workspace: &config.workspace_root,
            explicit: crate::tui::boundary_shell::route::ExplicitRouteBinding {
                profile: Some(profile_id.clone()),
                intent,
                family: None,
            },
        },
    );
    let resolved = crate::tui::boundary_shell::gate_one_route::resolve_gate_one_route(
        &deterministic,
        Some(&profile_id),
        None,
        crate::tui::boundary_shell::gate_one_route::GateOneSurface::Repl,
    );
    matches!(
        resolved,
        crate::tui::boundary_shell::gate_one_route::GateOneRouteResolution::Selected { .. }
            | crate::tui::boundary_shell::gate_one_route::GateOneRouteResolution::GenericFallback { .. }
    )
}

fn working_restart_steps(
    config: &Config,
    request_text: &str,
) -> crate::tui::boundary_shell::route_refusal::WorkingRestartSteps {
    let mut profiles = Vec::new();
    for (profile, _) in crate::tui::boundary_shell::generic_route::supported_profile_catalog() {
        if restart_step_reaches_card(config, request_text, profile, config.intent_override) {
            profiles.push(profile.to_string());
        }
    }
    let mut pairs = Vec::new();
    for &(profile, intent) in crate::tui::boundary_shell::unmeasured_route::UNMEASURED_PAIRS {
        if restart_step_reaches_card(config, request_text, profile, Some(intent)) {
            pairs.push((profile.to_string(), intent));
        }
    }
    crate::tui::boundary_shell::route_refusal::WorkingRestartSteps {
        profiles,
        pairs,
        intent_override: config.intent_override,
    }
}

fn render_repl_route_refusal(
    config: &Config,
    pack_context: &pack_selection::ReplPackContext,
    request_text: &str,
    refusal: &crate::tui::boundary_shell::route_refusal::RouteRefusal,
) -> String {
    let working = working_restart_steps(config, request_text);
    crate::tui::boundary_shell::route_refusal::render_route_refusal_with_working_restart_steps(
        refusal,
        pack_context.locale(),
        config.eval_events_path.as_deref(),
        crate::tui::boundary_shell::route_refusal::classifier_disable_thinking_available(config),
        &working,
    )
}

fn route_gate_one_with_profile_and_note(
    config: &Config,
    pack_context: &pack_selection::ReplPackContext,
    parsed_request: &crate::tui::slash::ParsedInlineRequest,
    planner: &mut dyn crate::providers::ChatClient,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<
    (
        crate::tui::boundary_shell::ambiguity::RouteProposal,
        GateOnePack,
        Option<String>,
        Option<String>,
    ),
    String,
> {
    if let Some(refused) = parsed_request
        .pack
        .as_deref()
        .and_then(|selector| refused_gate_one_pack(pack_context, selector))
    {
        return Err(format!("Gate 1 request refused: {refused}"));
    }
    let explicit_profile = config
        .profile_explicit
        .then(|| crate::planner::profile::ProfileId::parse(&config.profile));
    let deterministic = crate::tui::boundary_shell::route::deterministic_route(
        crate::tui::boundary_shell::route::RouteRequest {
            request: &parsed_request.request,
            workspace: &config.workspace_root,
            explicit: crate::tui::boundary_shell::route::ExplicitRouteBinding {
                profile: explicit_profile.clone(),
                intent: config.intent_override,
                family: None,
            },
        },
    );
    if config.field_sources.declared_verify.is_active() {
        let suppressed_profile = declared_verify_observed_profile(&deterministic).or_else(|| {
            config
                .field_sources
                .declared_verify
                .suppressed_inference
                .map(|inference| inference.profile.to_string())
        });
        let proposal = crate::tui::boundary_shell::generic_route::fallback_proposal(
            &deterministic,
            &parsed_request.request,
            config.provider_label(crate::config::ProviderRole::Planner),
            &config.planner_model,
            config.intent_override,
        );
        let non_create = proposal.selected.as_ref().is_some_and(|selected| {
            selected.intent != crate::planner::adjudication::contract::IntentId::Create
        }) || config
            .intent_override
            .is_some_and(|intent| intent != crate::config::IntentId::Create);
        if non_create {
            return Err(
                "Gate 1 request refused: a verification declaration supports only the create route; fix and investigate are refused. Use --prompt for a declared create request."
                    .to_string(),
            );
        }
        let pack = gate_one_pack(
            pack_context,
            proposal.selected.as_ref(),
            parsed_request.pack.clone(),
        )
        .map_err(|reason| format!("Gate 1 request refused: {reason}"))?;
        return Ok((proposal, pack, suppressed_profile, None));
    }
    let provider_label = config.provider_label(crate::config::ProviderRole::Planner);
    let resolved = crate::tui::boundary_shell::gate_one_route::resolve_gate_one_route(
        &deterministic,
        explicit_profile.as_ref(),
        None,
        crate::tui::boundary_shell::gate_one_route::GateOneSurface::Repl,
    );
    let (proposal, note) = match resolved {
        crate::tui::boundary_shell::gate_one_route::GateOneRouteResolution::Selected {
            candidate,
            unmeasured,
            ..
        } => {
            let parse_reason = if unmeasured {
                "gui_unmeasured_family"
            } else {
                "deterministic_unique"
            };
            (
                crate::tui::boundary_shell::ambiguity::RouteProposal {
                    selected: Some(candidate),
                    alternatives: deterministic.candidates.clone(),
                    classifier: crate::tui::boundary_shell::ambiguity::ClassifierProvenance {
                        used: false,
                        provider: provider_label.to_string(),
                        model: config.planner_model.clone(),
                        prompt_version: "d3c-route-v1",
                        candidate_keys: Vec::new(),
                        raw_response_hash: None,
                        parse_reason: parse_reason.to_string(),
                    },
                    status:
                        crate::tui::boundary_shell::ambiguity::ProposalStatus::AwaitingConfirmation,
                    confirmation_required: true,
                },
                None,
            )
        }
        crate::tui::boundary_shell::gate_one_route::GateOneRouteResolution::GenericFallback {
            empty_model,
            ..
        } => {
            let proposal = crate::tui::boundary_shell::generic_route::fallback_proposal(
                &deterministic,
                &parsed_request.request,
                provider_label,
                &config.planner_model,
                config.intent_override,
            );
            let intent = proposal
                .selected
                .as_ref()
                .map(|candidate| candidate.intent)
                .unwrap_or(crate::planner::adjudication::contract::IntentId::Create);
            let note = generic_card_note(
                config,
                pack_context.locale(),
                &deterministic,
                intent,
                empty_model,
            );
            (proposal, note)
        }
        crate::tui::boundary_shell::gate_one_route::GateOneRouteResolution::Refused(refusal) => {
            crate::tui::boundary_shell::route_refusal::emit_route_refused(
                config.eval_events_path.as_deref(),
                &refusal,
            );
            return Err(render_repl_route_refusal(
                config,
                pack_context,
                &parsed_request.request,
                &refusal,
            ));
        }
        crate::tui::boundary_shell::gate_one_route::GateOneRouteResolution::NeedsClassifier => {
            let mut proposal = crate::tui::boundary_shell::ambiguity::propose_route(
                deterministic.clone(),
                &parsed_request.request,
                provider_label,
                &config.planner_model,
                planner,
                config,
                is_cancelled,
            );
            let after_model = crate::tui::boundary_shell::gate_one_route::resolve_gate_one_route(
                &deterministic,
                explicit_profile.as_ref(),
                Some(&proposal),
                crate::tui::boundary_shell::gate_one_route::GateOneSurface::Repl,
            );
            match after_model {
                crate::tui::boundary_shell::gate_one_route::GateOneRouteResolution::Selected {
                    candidate,
                    classifier_length_retry,
                    ..
                } => {
                    proposal.selected = Some(candidate);
                    let note = classifier_length_retry.then(|| {
                        crate::tui::boundary_shell::route_refusal::retry_notice(
                            pack_context.locale(),
                        )
                        .to_string()
                    });
                    (proposal, note)
                }
                crate::tui::boundary_shell::gate_one_route::GateOneRouteResolution::GenericFallback {
                    empty_model,
                    classifier_length_retry,
                } => {
                    let selected =
                        crate::tui::boundary_shell::generic_route::generic_fallback_candidate(
                            &parsed_request.request,
                            config.intent_override,
                        );
                    let intent = selected.intent;
                    proposal.selected = Some(selected);
                    if classifier_length_retry
                        && !proposal.classifier.parse_reason.starts_with(
                            crate::tui::boundary_shell::ambiguity::LENGTH_RETRY_PREFIX,
                        )
                    {
                        proposal.classifier.parse_reason = format!(
                            "{}{}",
                            crate::tui::boundary_shell::ambiguity::LENGTH_RETRY_PREFIX,
                            proposal.classifier.parse_reason
                        );
                    }
                    let mut note = generic_card_note(
                        config,
                        pack_context.locale(),
                        &deterministic,
                        intent,
                        empty_model,
                    );
                    if classifier_length_retry {
                        let retry = crate::tui::boundary_shell::route_refusal::retry_notice(
                            pack_context.locale(),
                        )
                        .to_string();
                        note = Some(match note {
                            Some(existing) => format!("{retry} {existing}"),
                            None => retry,
                        });
                    }
                    (proposal, note)
                }
                crate::tui::boundary_shell::gate_one_route::GateOneRouteResolution::Refused(
                    refusal,
                ) => {
                    crate::tui::boundary_shell::route_refusal::emit_route_refused(
                        config.eval_events_path.as_deref(),
                        &refusal,
                    );
                    return Err(render_repl_route_refusal(
                config,
                pack_context,
                &parsed_request.request,
                &refusal,
            ));
                }
                crate::tui::boundary_shell::gate_one_route::GateOneRouteResolution::NeedsClassifier => {
                    let refusal = crate::tui::boundary_shell::route_refusal::RouteRefusal {
                        reason: crate::tui::boundary_shell::route_refusal::RouteRefusalReason::Unsettled,
                        words_read: deterministic.words_read.clone(),
                        choices: crate::tui::boundary_shell::gate_one_route::candidate_choices(
                            &deterministic,
                        ),
                        profile: None,
                        intent: None,
                        task_family: Some("unknown".to_string()),
                        classifier_length_retry: false,
                    };
                    crate::tui::boundary_shell::route_refusal::emit_route_refused(
                        config.eval_events_path.as_deref(),
                        &refusal,
                    );
                    return Err(render_repl_route_refusal(
                config,
                pack_context,
                &parsed_request.request,
                &refusal,
            ));
                }
            }
        }
    };
    let pack = gate_one_pack(
        pack_context,
        proposal.selected.as_ref(),
        parsed_request.pack.clone(),
    )
    .map_err(|reason| format!("Gate 1 request refused: {reason}"))?;
    Ok((proposal, pack, None, note))
}

fn selected_preset_name(config: &Config) -> Option<String> {
    let sources = [
        &config.field_sources.model,
        &config.field_sources.provider,
        &config.field_sources.planner_model,
        &config.field_sources.planner_provider,
        &config.field_sources.planner_think,
        &config.field_sources.classifier_model,
        &config.field_sources.classifier_provider,
        &config.field_sources.context_budget,
        &config.field_sources.chat_timeout_secs,
        &config.field_sources.num_predict,
        &config.field_sources.prompt_layout,
        &config.field_sources.plan_preset,
        &config.field_sources.profile,
        &config.field_sources.narration,
        &config.field_sources.footer,
        &config.field_sources.stream,
    ];
    sources.into_iter().find_map(|source| {
        source
            .strip_prefix("preset:")
            .filter(|name| !name.is_empty())
            .map(str::to_string)
    })
}

fn preset_file_contains(path: &std::path::Path, preset: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(value) = text.parse::<toml::Value>() else {
        return false;
    };
    value
        .get("preset")
        .and_then(|presets| presets.get(preset))
        .is_some_and(toml::Value::is_table)
}

fn preset_source_in_paths(
    config: &Config,
    paths: &[std::path::PathBuf],
) -> Option<(String, String)> {
    let name = selected_preset_name(config)?;
    paths
        .iter()
        .find(|path| preset_file_contains(path, &name))
        .map(|path| (name.clone(), path.display().to_string()))
}

fn generic_card_note(
    config: &Config,
    locale: crate::tui::boundary_shell::locale::GateOneLocale,
    deterministic: &crate::tui::boundary_shell::route::DeterministicRouteResult,
    intent: crate::planner::adjudication::contract::IntentId,
    empty_model: bool,
) -> Option<String> {
    generic_card_note_with_paths(
        config,
        locale,
        deterministic,
        intent,
        empty_model,
        &crate::config::config_paths(&config.workspace_root),
    )
}

fn generic_card_note_with_paths(
    config: &Config,
    locale: crate::tui::boundary_shell::locale::GateOneLocale,
    deterministic: &crate::tui::boundary_shell::route::DeterministicRouteResult,
    intent: crate::planner::adjudication::contract::IntentId,
    empty_model: bool,
    config_paths: &[std::path::PathBuf],
) -> Option<String> {
    let no_evidence_choices =
        crate::tui::boundary_shell::generic_route::no_word_evidence_profile_choices(
            &deterministic.observations,
            intent,
        );
    let suggestion = crate::tui::boundary_shell::generic_route::supported_profile_suggestion(
        &deterministic.observations,
        intent,
    );
    let mut parts = Vec::new();
    if empty_model {
        parts.push(match locale {
            crate::tui::boundary_shell::locale::GateOneLocale::En => {
                "The model's answer was empty, so the family is not decided.".to_string()
            }
            crate::tui::boundary_shell::locale::GateOneLocale::Ja => {
                "モデルの応答が空だったため、family は決まっていません。".to_string()
            }
        });
    }
    if let Some(choices) = no_evidence_choices {
        let catalog = crate::tui::boundary_shell::generic_route::supported_profile_catalog()
            .into_iter()
            .map(|(profile, intents)| format!("{profile} ({})", intents.join(", ")))
            .collect::<Vec<_>>()
            .join(", ");
        let commands = choices
            .iter()
            .map(|profile| format!("`--profile {profile}`"))
            .collect::<Vec<_>>()
            .join(", ");
        let intent_label = intent.as_str();
        parts.push(match locale {
            crate::tui::boundary_shell::locale::GateOneLocale::En => format!(
                "Choosing a profile gives more checks; if you want more checks, choose a profile from {catalog} and specify it with `--profile <name>` (for {intent_label}: {commands})."
            ),
            crate::tui::boundary_shell::locale::GateOneLocale::Ja => format!(
                "プロファイルを選ぶとより多くのチェックが実行されます。より多くのチェックを希望する場合は、{catalog} からプロファイルを選び、`--profile <name>` で指定してください（{intent_label} の場合: {commands}）。"
            ),
        });
    } else if let Some(profile) = suggestion {
        parts.push(match locale {
            crate::tui::boundary_shell::locale::GateOneLocale::En => format!(
                "Choosing a profile gives more checks; if you want more checks, use --profile {profile}."
            ),
            crate::tui::boundary_shell::locale::GateOneLocale::Ja => format!(
                "プロファイルを選ぶとより多くのチェックが実行されます。より多くのチェックを希望する場合は --profile {profile} を指定してください。"
            ),
        });
    }
    if empty_model {
        let disable_thinking_available =
            crate::tui::boundary_shell::route_refusal::classifier_disable_thinking_available(
                config,
            );
        let advice = if disable_thinking_available {
            match preset_source_in_paths(config, config_paths) {
                Some((preset, path)) => match locale {
                    crate::tui::boundary_shell::locale::GateOneLocale::En => format!(
                        "To disable thinking for the route classifier, set classifier_disable_thinking = true in preset \"{preset}\" of {path}."
                    ),
                    crate::tui::boundary_shell::locale::GateOneLocale::Ja => format!(
                        "ルート分類器の thinking を無効にするには、{path} の preset \"{preset}\" に classifier_disable_thinking = true を設定してください。"
                    ),
                },
                None => match locale {
                    crate::tui::boundary_shell::locale::GateOneLocale::En => {
                        "To disable thinking for the route classifier, set classifier_disable_thinking = true in the selected preset.".to_string()
                    }
                    crate::tui::boundary_shell::locale::GateOneLocale::Ja => {
                        "ルート分類器の thinking を無効にするには、選択した preset に classifier_disable_thinking = true を設定してください。".to_string()
                    }
                },
            }
        } else {
            match locale {
                crate::tui::boundary_shell::locale::GateOneLocale::En => {
                    "Choose a non-thinking model for the route/classifier role.".to_string()
                }
                crate::tui::boundary_shell::locale::GateOneLocale::Ja => {
                    "ルート分類器の役割には、思考しないモデルを選んでください。".to_string()
                }
            }
        };
        parts.push(advice);
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn declared_verify_observed_profile(
    deterministic: &crate::tui::boundary_shell::route::DeterministicRouteResult,
) -> Option<String> {
    deterministic.candidates.iter().find_map(|candidate| {
        let canonical =
            crate::planner::profile_descriptor::descriptor_for_name(candidate.profile.as_str())?
                .canonical;
        (canonical != crate::planner::profile_descriptor::GENERIC_PROFILE_ID)
            .then(|| canonical.to_string())
    })
}

/// The pack a Gate 1 card froze: the selection, and the exact directory that
/// answered for it. The directory is compared again before the confirmation is
/// recorded, so a selector that moved to another directory with the same bytes
/// cannot be confirmed under the old card (Issue #1057).
#[derive(Debug, Clone)]
struct GateOnePack {
    selection: crate::tui::boundary_shell::confirmation::PackSelection,
    directory: Option<std::path::PathBuf>,
}

impl GateOnePack {
    fn none() -> Self {
        Self {
            selection: crate::tui::boundary_shell::confirmation::PackSelection::None,
            directory: None,
        }
    }
}

/// The pack a Gate 1 request freezes, given the route it was proposed and the
/// selector it named. This is the one place a card reads its pack, so a card,
/// the `/packs` list, and the confirmation all resolve the same bytes.
fn gate_one_pack(
    pack_context: &pack_selection::ReplPackContext,
    route: Option<&crate::tui::boundary_shell::route::RouteCandidate>,
    selector: Option<String>,
) -> Result<GateOnePack, String> {
    match (route, selector.as_deref()) {
        // A REPL started with `--pack` fixes that pack on a request that names
        // none (the 2026-11-21 decision in Issue #1057). A held pack the route
        // cannot read is refused with its reason; a request without a held pack
        // stays as it was: no pack.
        (Some(route), None) => match pack_context.startup_selection() {
            Ok(None) => Ok(GateOnePack::none()),
            Ok(Some((located, selection))) => {
                if let Some(reason) = pack_selection::compatibility_refusal(
                    &located,
                    route.profile.as_str(),
                    route.intent.as_str(),
                ) {
                    return Err(reason);
                }
                Ok(GateOnePack {
                    selection,
                    directory: Some(located.directory),
                })
            }
            Err(error) => Err(pack_selection::refusal_reason(&error)),
        },
        (Some(route), Some(selector)) => {
            let (selection, directory) = pack_context
                .select_frozen(route.profile.as_str(), route.intent.as_str(), selector)
                .map_err(|error| pack_selection::refusal_reason(&error))?;
            Ok(GateOnePack {
                selection,
                directory: Some(directory),
            })
        }
        (None, Some(_)) => Err("choose a typed route before selecting a pack.".to_string()),
        (None, None) => Ok(GateOnePack::none()),
    }
}

/// `/confirm`: persists the Gate 1 card awaiting confirmation, or returns the refusal the
/// REPL shows. The pack the card froze is revalidated against its exact directory
/// before anything is recorded; a pack that changed or moved is refused with the
/// reason, nothing is confirmed, and a new card is needed (Issue #1057).
fn confirm_gate_one(
    boundary_shell: &mut crate::tui::boundary_shell::BoundaryShell,
    config: &Config,
    pack_context: &pack_selection::ReplPackContext,
    active_pack_directory: Option<&std::path::Path>,
    card_hash: &str,
) -> Result<crate::tui::boundary_shell::confirmation::ConfirmationIdentity, String> {
    if let crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation { identity, .. } =
        boundary_shell.state()
        && let Some(refused) = refused_for_held_pack(&identity.pack)
    {
        return Err(format!("Confirmation refused: {refused}"));
    }
    boundary_shell
        .confirm_with_validation(card_hash, |identity| {
            revalidate_confirmed_model_and_provider(config, identity)?;
            revalidate_confirmed_pack(pack_context, identity, active_pack_directory).map_err(
                |error| {
                    anyhow::anyhow!(
                        "the pack changed since the Gate 1 card was shown; render Gate 1 again: {}",
                        pack_selection::refusal_reason(&error)
                    )
                },
            )
        })
        .map(|confirmed| confirmed.identity().clone())
        .map_err(|error| format!("Confirmation refused: {error}"))
}

/// The model/provider revalidation a Gate 1 confirmation makes before recording.
/// A `/model` or `/provider` switch while the card awaited changes the live
/// config; confirming the older card would record the old pins while executing
/// the new settings, so it is refused instead.
fn revalidate_confirmed_model_and_provider(
    config: &Config,
    identity: &crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
) -> anyhow::Result<()> {
    let changed = crate::tui::boundary_shell::pin_check::changed_pins(config, &identity.pins);
    if changed.is_empty() {
        return Ok(());
    }
    bail!(
        "model or provider changed since the Gate 1 card was shown ({}); submit the request again to review a new Gate 1 card, restore the previous model/provider, or run /cancel",
        changed.join(", ")
    )
}

/// The pack-level revalidation a Gate 1 confirmation makes before recording.
fn revalidate_confirmed_pack(
    pack_context: &pack_selection::ReplPackContext,
    identity: &crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
    active_pack_directory: Option<&std::path::Path>,
) -> anyhow::Result<()> {
    let crate::tui::boundary_shell::confirmation::PackSelection::Pinned { .. } = &identity.pack
    else {
        return Ok(());
    };
    let Some(directory) = active_pack_directory else {
        // A card restored without a frozen directory cannot be revalidated
        // against it; fall back to the roots so a moved/removed pack is still
        // refused rather than confirmed.
        return pack_context.validate(&identity.profile, &identity.intent, &identity.pack);
    };
    pack_context.revalidate_frozen(
        &identity.profile,
        &identity.intent,
        &identity.pack,
        directory,
    )
}

/// The boundary shell of the REPL's state directory and event stream, in its collecting
/// state.
#[cfg(test)]
fn boundary_shell_for(config: &Config) -> crate::tui::boundary_shell::BoundaryShell {
    crate::tui::boundary_shell::BoundaryShell::new(
        config.state_dir.join("boundary-confirmations"),
        config.eval_events_path.clone(),
    )
    .with_workspace_root(config.workspace_root.clone())
}

const DETAIL_REQUIRES_GATE_ONE: &str = "No Gate 1 card is awaiting confirmation; /detail shows the complete card only while a Gate 1 card awaits confirmation.";

fn render_gate_one_full_card(
    config: &Config,
    identity: &crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
    pack_context: &pack_selection::ReplPackContext,
) -> anyhow::Result<String> {
    next_request::render_gate_one_full_card(config, identity, pack_context, None)
}

fn render_gate_one_card(
    config: &Config,
    identity: &crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
    pack_context: &pack_selection::ReplPackContext,
    interactive_tty: bool,
    strict_confirmation: bool,
) -> anyhow::Result<String> {
    next_request::render_gate_one_card(
        config,
        identity,
        pack_context,
        interactive_tty,
        strict_confirmation,
        None,
    )
}

fn render_gate_one_detail(
    config: &Config,
    state: &crate::tui::boundary_shell::BoundaryState,
    pack_context: &pack_selection::ReplPackContext,
) -> anyhow::Result<String> {
    match state {
        crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation { identity, .. } => {
            let note = gate_one_detail_pin_note(config, identity);
            crate::tui::boundary_shell::presentation::render_gate_one_for_events_with_locale_and_note(
                identity,
                pack_context.locator(),
                config.eval_events_path.as_deref(),
                pack_context.locale(),
                note.as_deref(),
            )
        }
        _ => Ok(DETAIL_REQUIRES_GATE_ONE.to_string()),
    }
}

/// A short note appended to `/detail` when the live model/provider settings no
/// longer match the pins the awaiting Gate 1 card froze. It names the changed
/// roles, says the approval will be refused, and gives the recovery steps. The
/// caller passes it to the Gate 1 renderer so the card and the note share one
/// final sink.
fn gate_one_detail_pin_note(
    config: &Config,
    identity: &crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
) -> Option<String> {
    let changed = crate::tui::boundary_shell::pin_check::changed_pins(config, &identity.pins);
    if changed.is_empty() {
        return None;
    }
    let display = crate::tui::boundary_shell::pin_check::display_value;
    Some(format!(
        "Note: model or provider changed since this Gate 1 card was shown ({}); approval of this card will be refused. Current settings: executor {} / {}, planner {} / {}. Submit the request again to review a new Gate 1 card, restore the previous model/provider, or run /cancel.",
        changed.join(", "),
        display(config.provider_label(crate::config::ProviderRole::Executor)),
        display(&config.model),
        display(config.provider_label(crate::config::ProviderRole::Planner)),
        display(&config.planner_model),
    ))
}

fn generic_pack_refusal(
    identity: &crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
) -> Option<&'static str> {
    crate::tui::boundary_shell::generic_route::is_generic_profile(&identity.profile)
        .then_some(crate::tui::boundary_shell::generic_route::GENERIC_PACK_UNAVAILABLE_MESSAGE)
}

/// `/directive`: proposes a directive for the run of `identity` at Gate 3 or Gate 4, or
/// returns the refusal the REPL shows.
fn begin_directive_for<'a>(
    boundary_shell: &'a mut crate::tui::boundary_shell::BoundaryShell,
    identity: Option<&crate::tui::boundary_shell::confirmation::ConfirmationIdentity>,
    config: &Config,
    raw: &str,
    target_run_id: &str,
    round: u32,
) -> Result<&'a crate::tui::boundary_shell::directive::PersistedDirective, String> {
    // A run of another pack can never be continued while this pack is held, so the
    // directive is refused before a proposal, its artifact, or its session round exists,
    // and the shell stays at its gate.
    if let Some(refused) = identity.and_then(|identity| refused_for_held_pack(&identity.pack)) {
        return Err(format!("Directive refused: {refused}"));
    }
    if let Some(identity) = identity
        && crate::tui::boundary_shell::generic_route::is_generic_profile(&identity.profile)
    {
        return Err(
            crate::tui::boundary_shell::generic_route::GENERIC_DIRECTIVE_OUT_OF_SCOPE.to_string(),
        );
    }
    if let Some(identity) = identity
        && matches!(
            boundary_shell.state(),
            crate::tui::boundary_shell::BoundaryState::FailureReady(_)
                | crate::tui::boundary_shell::BoundaryState::AcceptanceReady(_)
        )
    {
        let changed = crate::tui::boundary_shell::pin_check::changed_pins(config, &identity.pins);
        if !changed.is_empty() {
            return Err(crate::tui::boundary_shell::pin_check::refusal_message(
                "Directive refused",
                "/directive",
                &changed,
                &identity.pins,
            ));
        }
    }
    boundary_shell
        .begin_directive(raw, target_run_id, round)
        .map_err(|error| format!("Directive refused: {error}"))
}

/// `/confirm-directive`: persists the directive awaiting confirmation for the run of
/// `identity`, or returns the refusal the REPL shows. `/directive` already refuses a run
/// of a pack other than the held one; this check is the last guard and changes no state.
fn confirm_directive_for(
    boundary_shell: &mut crate::tui::boundary_shell::BoundaryShell,
    identity: &crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
    config: &Config,
    directive_hash: &str,
) -> Result<crate::tui::boundary_shell::directive::PersistedDirective, String> {
    if crate::tui::boundary_shell::generic_route::is_generic_profile(&identity.profile) {
        return Err(
            crate::tui::boundary_shell::generic_route::GENERIC_CONFIRM_DIRECTIVE_OUT_OF_SCOPE
                .to_string(),
        );
    }
    if let Some(refused) = refused_for_held_pack(&identity.pack) {
        return Err(format!("Directive confirmation refused: {refused}"));
    }
    let result = boundary_shell.confirm_directive_with_validation(directive_hash, |_| {
        let changed = crate::tui::boundary_shell::pin_check::changed_pins(config, &identity.pins);
        if changed.is_empty() {
            return Ok(());
        }
        bail!(
            "{}",
            crate::tui::boundary_shell::pin_check::refusal_message(
                "Directive confirmation refused",
                "/confirm-directive",
                &changed,
                &identity.pins,
            )
        )
    });
    match result {
        Ok(confirmed) => Ok(confirmed.directive().clone()),
        Err(error) => {
            let message = error.to_string();
            let prefix = "Directive confirmation refused: ";
            if message.starts_with(prefix) {
                Err(message)
            } else {
                Err(format!("{prefix}{message}"))
            }
        }
    }
}

fn validate_saved_session_resume(state_dir: &Path, resume: &str) -> anyhow::Result<()> {
    crate::state::SessionStore::new(state_dir.to_path_buf())
        .load(resume)
        .map(|_| ())
        .with_context(|| format!("no resumable saved session `{resume}` could be loaded"))
}

fn resume_preflight_error(root: &Path, line: &str) -> Option<anyhow::Error> {
    let words = crate::tui::slash::parse_words(line);
    if words.first().map(String::as_str) != Some("/resume") {
        return None;
    }
    let target = words[1..].join(" ");
    crate::runs::prepare_resume(root, &target).err()
}

fn update_profile(config: &Config, words: &[String]) -> anyhow::Result<Config> {
    if config.field_sources.declared_verify.is_active() {
        bail!(
            "/profile is refused while a verification declaration is set; restart without --verify-cmd to change profiles"
        );
    }
    let value = single_argument(words, "/profile", "<name>")?;
    let Some(profile) = crate::planner::profile_descriptor::descriptor_for_name(value) else {
        bail!("unknown profile `{value}`; use Tab after `/profile ` to list profiles");
    };
    let mut updated = config.clone();
    updated.profile = profile.canonical.to_string();
    updated.profile_explicit = true;
    updated.profile_inference = None;
    updated.field_sources.profile = "repl".to_string();
    crate::structured_budget::command::pin_profile(&updated)?;
    Ok(updated)
}

fn single_argument<'a>(
    words: &'a [String],
    command: &str,
    value_name: &str,
) -> anyhow::Result<&'a str> {
    if words.len() != 2 || words[1].is_empty() {
        bail!("usage: {command} {value_name}");
    }
    Ok(&words[1])
}

fn require_no_arguments(words: &[String], command: &str) -> anyhow::Result<()> {
    if words.len() != 1 {
        bail!("usage: {command}");
    }
    Ok(())
}

fn clear_screen() -> anyhow::Result<()> {
    let mut stdout = io::stdout();
    crossterm::execute!(
        stdout,
        crossterm::cursor::MoveTo(0, 0),
        crossterm::terminal::Clear(crossterm::terminal::ClearType::All)
    )?;
    stdout.flush()?;
    Ok(())
}

fn strict_confirmation_enabled() -> bool {
    crate::env_compat::var("COMMANDAGENT_STRICT_CONFIRM")
        .ok()
        .as_deref()
        == Some("1")
}

fn resolve_confirmation_hash(
    state: &crate::tui::boundary_shell::BoundaryState,
    supplied: &str,
    strict: bool,
) -> anyhow::Result<String> {
    let crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation {
        card_hash: expected,
        ..
    } = state
    else {
        bail!("no Gate 1 proposal is awaiting confirmation");
    };
    if supplied == expected {
        return Ok(expected.clone());
    }
    if strict {
        bail!("COMMANDAGENT_STRICT_CONFIRM=1 requires the full Gate 1 confirmation hash");
    }
    let Some(prefix) = supplied.strip_prefix("sha256:") else {
        bail!("confirmation prefixes must use the `sha256:` form shown on the Gate 1 card");
    };
    if !(8..64).contains(&prefix.len()) {
        bail!("confirmation prefixes require 8 to 63 lowercase hexadecimal digits");
    }
    if !prefix
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        bail!("confirmation prefixes require lowercase hexadecimal digits");
    }
    let Some(expected_digest) = expected.strip_prefix("sha256:") else {
        bail!("the pending Gate 1 card has an invalid confirmation identity");
    };
    if !expected_digest.starts_with(prefix) {
        bail!("confirmation prefix does not match the latest Gate 1 card");
    }
    Ok(expected.clone())
}

fn apply_confirmed_identity(
    config: &mut Config,
    identity: &crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
) {
    if identity.declared_verify.is_empty() {
        config.field_sources.declared_verify = crate::config::declared_verify::Resolved::default();
    } else {
        let mut declared = config.field_sources.declared_verify.clone();
        declared.commands = identity.declared_verify.clone();
        if declared.source.is_empty() {
            declared.source = "repl".to_string();
        }
        declared.suppressed_inference = if identity.profile_inference_suppressed.is_empty() {
            None
        } else {
            crate::planner::profile_descriptor::descriptor_for_name(
                &identity.profile_inference_suppressed,
            )
            .map(|descriptor| {
                let source = crate::planner::profile::infer_profile(
                    Some(&identity.request),
                    &config.workspace_root,
                )
                .filter(|inference| inference.profile == descriptor.canonical)
                .map(|inference| inference.source)
                .unwrap_or(crate::planner::profile::ProfileInferenceSource::Workspace);
                crate::planner::profile::ProfileInference {
                    profile: descriptor.canonical,
                    source,
                }
            })
        };
        config.field_sources.declared_verify = declared;
    }
    config.profile = identity.profile.clone();
    config.profile_explicit = true;
    config.profile_inference = None;
    config.intent_override = match identity.intent.as_str() {
        "create" => Some(crate::config::IntentId::Create),
        "fix" => Some(crate::config::IntentId::Fix),
        "investigate" => Some(crate::config::IntentId::Investigate),
        _ => None,
    };
    config.plan_preset = crate::config::PlanPreset::Profile;
    config.recovery_plan_auto_runs = identity.recovery_plan_auto_runs;
}

fn begin_gate_four_pack_change<'a>(
    boundary_shell: &'a mut crate::tui::boundary_shell::BoundaryShell,
    identity: &crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
    config: &Config,
    selector: &str,
    pack_context: &pack_selection::ReplPackContext,
) -> anyhow::Result<(
    &'a crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
    Option<std::path::PathBuf>,
)> {
    if selector.is_empty() {
        bail!("/pack requires <id@version>");
    }
    let (pack, directory) = pack_context
        .select_frozen(&identity.profile, &identity.intent, selector)
        .map_err(|error| anyhow::anyhow!("{}", pack_selection::refusal_reason(&error)))?;
    if let Some(refused) = refused_for_held_pack(&pack) {
        bail!("{refused}");
    }
    let mut refreshed = identity.clone();
    crate::tui::boundary_shell::pin_check::refresh_pins(config, &mut refreshed.pins);
    let changed =
        boundary_shell.begin_pack_change_with_locator(&refreshed, pack, pack_context.locator())?;
    Ok((changed, Some(directory)))
}

/// The dispatch entry for tests and callers that read packs from the workspace
/// alone. The REPL itself dispatches through [`with_confirmed_pack_in`].
#[cfg(test)]
fn with_confirmed_pack<T>(
    config: &Config,
    identity: &crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
    run: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let context = pack_selection::ReplPackContext::from_config(config);
    with_confirmed_pack_in(&context, config, identity, run)
}

/// Install and record the pack a confirmed card froze. The directory and the
/// pin are read through the same roots the card was read from, so a dispatch
/// cannot fall back to a same-named pack in another root (Issue #1057).
fn with_confirmed_pack_in<T>(
    pack_context: &pack_selection::ReplPackContext,
    config: &Config,
    identity: &crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
    run: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    use crate::tui::boundary_shell::confirmation::PackSelection;

    let _grant = crate::tools::allow_policy::install_confirmed_scope();
    confirmed_scope::mark_dispatch_start(config.eval_events_path.as_deref());
    let PackSelection::Pinned {
        id,
        version,
        hash,
        point,
        source,
    } = &identity.pack
    else {
        return run();
    };
    // Revalidate the frozen exact bytes through the same locator a card used.
    // A pack that changed, was removed, or now resolves from another supply
    // source is refused before any provider is called.
    pack_context.validate(&identity.profile, &identity.intent, &identity.pack)?;
    let directory = pack_context.directory(*source, id, version)?;
    let observed_hash = pack_context
        .observed_pin(&identity.pack)?
        .unwrap_or_default();
    if observed_hash != *hash {
        bail!(
            "confirmed pack changed before dispatch: expected `{hash}`, observed `{observed_hash}`"
        );
    }
    // A REPL started with `--pack` holds that pack for its whole life. Installing again
    // would take the held lock a second time on this thread (Issue #1036), and replacing
    // the held environment is not allowed: the same pack dispatches under it, and another
    // pack is refused before the dispatch.
    let _pack_environment = match crate::cli_pack::HeldPack::on_this_thread() {
        Some(held) if held.is(id, version, hash) => None,
        Some(held) => bail!("{}", held_pack_conflict(&held, id, version, Some(hash))),
        None => {
            let resolved = crate::cli_pack::ResolvedPack {
                id: id.clone(),
                version: version.clone(),
                hash: hash.clone(),
                source: match source {
                    crate::planner::pack::catalog::PackSource::Local => {
                        crate::cli_pack::SelectionSource::ExtensionRoot
                    }
                    crate::planner::pack::catalog::PackSource::Admitted
                    | crate::planner::pack::catalog::PackSource::Repository => {
                        crate::cli_pack::SelectionSource::Repository
                    }
                },
                directory,
                declared: None,
            };
            Some(crate::cli_pack::RuntimeEnvironmentGuard::install(Some(
                &resolved,
            ))?)
        }
    };
    crate::eval_events::emit(
        config.eval_events_path.as_deref(),
        serde_json::json!({
            "event": "pack_injected",
            "lifecycle_stage": "tui_confirmed_dispatch",
            "pack_id": id,
            "pack_version": version,
            "pack_hash": hash,
            "pack_point": point,
            "pack_source": source.as_str(),
            "card_hash": identity.card_hash()?,
        }),
    );
    run()
}

/// Why a pack selection is refused in a REPL that holds the `--pack` it was started with:
/// the held pack, the selected one, and what to do. `hash` is the selected exact-byte hash,
/// or `None` for a Gate 1 selector the admitted catalog does not list, which no restart
/// makes selectable. Restarting with the same selector in `--pack` would resolve the same
/// held bytes again, so only a restart without `--pack` is offered.
fn held_pack_conflict(
    held: &crate::cli_pack::HeldPack,
    id: &str,
    version: &str,
    hash: Option<&str>,
) -> String {
    let selector = format!("{id}@{version}");
    let Some(hash) = hash else {
        // Only Gate 1 names a pack without its hash: the admitted catalog has none for it.
        return format!(
            "this REPL was started with `--pack {}` ({}), which stays in place until the REPL exits, and `{selector}` is not an admitted pack, so Gate 1 cannot select it, in this REPL or after a restart.",
            held.selector(),
            held.hash,
        );
    };
    let selected = format!("`{selector}` ({hash})");
    let difference = if selector == held.selector() {
        "does not resolve to the same bytes"
    } else {
        "is a different pack"
    };
    format!(
        "this REPL was started with `--pack {}` ({}), which stays in place until the REPL exits, and {selected} {difference}. Restart the REPL without `--pack` to select {selected} here.",
        held.selector(),
        held.hash,
    )
}

/// The refusal of a selected pack that is not the pack this REPL holds, if it holds one.
fn refused_for_held_pack(
    pack: &crate::tui::boundary_shell::confirmation::PackSelection,
) -> Option<String> {
    let held = crate::cli_pack::HeldPack::on_this_thread()?;
    let crate::tui::boundary_shell::confirmation::PackSelection::Pinned {
        id, version, hash, ..
    } = pack
    else {
        return None;
    };
    (!held.is(id, version, hash)).then(|| held_pack_conflict(&held, id, version, Some(hash)))
}

/// The refusal of a Gate 1 `--pack` selector under a held pack, decided before the planner
/// is asked to route the request. The selector is resolved under the CLI's roots (extension
/// root first, then workspace), so a pack that `--pack` held from the extension root is
/// exactly the one the same selector resolves to here. Only the held hash, whatever route
/// is proposed, makes it acceptable. A malformed selector keeps the error a selection gives
/// it, and a selector the roots cannot read is refused with the loader's reason.
fn refused_gate_one_pack(
    pack_context: &pack_selection::ReplPackContext,
    selector: &str,
) -> Option<String> {
    let held = crate::cli_pack::HeldPack::on_this_thread()?;
    let Some((id, version)) = selector.trim().split_once('@') else {
        return Some(format!(
            "pack selector `{selector}` must pin id@MAJOR.MINOR.PATCH"
        ));
    };
    match pack_context.resolved_hash(selector) {
        Some(hash) if held.is(id, version, &hash) => None,
        Some(hash) => Some(held_pack_conflict(&held, id, version, Some(&hash))),
        None => Some(format!(
            "pack selector `{selector}` cannot be selected from the extension root or workspace: {}",
            pack_context.selector_refusal(selector)
        )),
    }
}

fn boundary_run_id(events_path: Option<&std::path::Path>) -> anyhow::Result<String> {
    events_path
        .and_then(std::path::Path::parent)
        .and_then(std::path::Path::file_name)
        .and_then(std::ffi::OsStr::to_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| anyhow::anyhow!("the failed run has no stable event-stream run ID"))
}

#[cfg(test)]
fn render_terminal(
    identity: &crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
    terminal: &crate::tui::boundary_shell::acceptance::TerminalPresentation,
    pack_context: &pack_selection::ReplPackContext,
    approval_refusal: bool,
) -> anyhow::Result<String> {
    render_terminal_with_unverified(identity, terminal, pack_context, approval_refusal, &[])
}

fn render_terminal_with_unverified(
    identity: &crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
    terminal: &crate::tui::boundary_shell::acceptance::TerminalPresentation,
    pack_context: &pack_selection::ReplPackContext,
    approval_refusal: bool,
    unverified: &[String],
) -> anyhow::Result<String> {
    if terminal.full {
        return crate::tui::boundary_shell::presentation::render_gate_three_with_locator_and_unverified(
            identity,
            terminal,
            pack_context.locator(),
            unverified,
        );
    }
    let generic_profile =
        crate::tui::boundary_shell::generic_route::is_generic_profile(&identity.profile);
    // "Available" means a card could actually choose it under the REPL's roots,
    // not merely that the admitted catalog lists one (Issue #1057).
    let pack_change_available = !generic_profile
        && pack_context
            .locator()
            .selectable(&identity.profile, &identity.intent)
            .iter()
            .any(|candidate| match &identity.pack {
                crate::tui::boundary_shell::confirmation::PackSelection::None => true,
                crate::tui::boundary_shell::confirmation::PackSelection::Pinned {
                    id,
                    version,
                    ..
                } => candidate.id != *id || candidate.version != *version,
            });
    let approval_reason = approval_refusal.then(confirmed_scope::approval_required_reason);
    let mut actions: Vec<(
        crate::tui::boundary_shell::acceptance::NextAction,
        bool,
        &str,
    )> = vec![
        (
            crate::tui::boundary_shell::acceptance::NextAction::Retry,
            true,
            "human confirmation required",
        ),
        (
            crate::tui::boundary_shell::acceptance::NextAction::RecoveryCircle,
            false,
            "availability must be earned by workflow evidence",
        ),
    ];
    if let Some(reason) = approval_reason.as_deref() {
        actions.push((
            crate::tui::boundary_shell::acceptance::NextAction::ApprovalRequired,
            true,
            reason,
        ));
    } else {
        actions.push((
            crate::tui::boundary_shell::acceptance::NextAction::ElevatedModel,
            true,
            "returns to Gate 1 with a new model pin",
        ));
    }
    actions.extend([
        (
            crate::tui::boundary_shell::acceptance::NextAction::PackChange,
            pack_change_available,
            if generic_profile {
                "generic の profile には検証パックのカタログがない"
            } else if pack_change_available {
                "enter `/pack <id@version>`; returns to Gate 1"
            } else {
                "no alternative compatible admitted pack"
            },
        ),
        (
            crate::tui::boundary_shell::acceptance::NextAction::HumanDirective,
            !generic_profile,
            if generic_profile {
                "generic の profile では追加指示の継続は対象外"
            } else {
                "enter `/directive <instruction>`; persisted confirmation is required"
            },
        ),
        (
            crate::tui::boundary_shell::acceptance::NextAction::Close,
            true,
            "records no further action",
        ),
    ]);
    crate::tui::boundary_shell::presentation::render_gate_four_with_locator_and_locale_and_unverified(
        identity,
        terminal,
        &actions,
        pack_context.locator(),
        pack_context.locale(),
        unverified,
    )
}

fn render_directive_proposal(
    config: &Config,
    gate_label: &str,
    raw: &str,
    directive_hash: &str,
    target_run_id: &str,
    round: u32,
) -> String {
    let scope_line = crate::tui::boundary_shell::locale::GateOneLocale::En
        .granted_scope_line(&crate::tools::allow_policy::effective_confirmed_scope());
    let raw = format!(
        "# {gate_label} — Directive confirmation\n\n\
- Directive: {raw}\n\
- Directive hash: {directive_hash}\n\
- Target run ID: {target_run_id}\n\
- Directive round: {round}\n\
- Source: human_directive (bounded verbatim)\n\
{scope_line}\n\
- Contract floor: unchanged\n\n\
Confirm with `/confirm-directive {directive_hash}` before continuation dispatch.",
    );
    crate::eval_events::final_sink(
        &raw,
        config.eval_events_path.as_deref(),
        Some(&config.workspace_root),
    )
}

#[doc(hidden)]
pub fn render_directive_proposal_for_test(
    config: &Config,
    gate_label: &str,
    raw: &str,
    directive_hash: &str,
    target_run_id: &str,
    round: u32,
) -> String {
    render_directive_proposal(
        config,
        gate_label,
        raw,
        directive_hash,
        target_run_id,
        round,
    )
}

const GATE3_TRANSCRIPT_FAIL_CLOSED: &str =
    "# Gate 3 — Acceptance\n\n{marker}\n\nSheet path: {marker}";
const GATE4_TRANSCRIPT_FAIL_CLOSED: &str =
    "# Gate 4 — Failure and next action\n\n{marker}\n\nSheet path: {marker}";
const GATE3_DISPLAY_FAIL_CLOSED: &str = "# Gate 3 — Acceptance\n\n{marker}";
const GATE4_DISPLAY_FAIL_CLOSED: &str = "# Gate 4 — Failure and next action\n\n{marker}";

/// Render and record the Gate 3/Gate 4 terminal for a confirmed run, after its
/// stop event and sheet are recorded. A pack that changed or moved during the
/// run fails revalidation here; the terminal is still recorded and shown with
/// the masked reason, so the transcript is not lost and the caller keeps reading
/// input rather than ending the REPL (Issue #1057 r2).
fn present_and_record_terminal(
    config: &Config,
    identity: &crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
    terminal: &crate::tui::boundary_shell::acceptance::TerminalPresentation,
    pack_context: &pack_selection::ReplPackContext,
    sheet: impl Into<keep_open::SheetRecord>,
) -> anyhow::Result<String> {
    let sheet = sheet.into();
    let context = crate::sensitive_data::registered_for(config.eval_events_path.as_deref())
        .or_else(|| crate::sensitive_data::registered_for(Some(&config.workspace_root)))
        .or_else(crate::sensitive_data::current);
    let approval_refusal =
        confirmed_scope::approval_refusal_after_dispatch(config.eval_events_path.as_deref());
    let unverified = crate::completion_metadata::cli::unverified_readme_lines_for_config(
        config,
        &identity.profile,
    );
    let rendered = match render_terminal_with_unverified(
        identity,
        terminal,
        pack_context,
        approval_refusal,
        &unverified,
    ) {
        Ok(rendered) => rendered,
        Err(error) => {
            render_terminal_after_pack_change(identity, terminal, &error, &|text| text.to_string())
        }
    };
    let gate = if terminal.full {
        "Gate 3"
    } else if terminal.unmeasured_complete {
        "Unmeasured completion"
    } else {
        "Gate 4"
    };
    let (transcript_template, display_template) = if terminal.full {
        (GATE3_TRANSCRIPT_FAIL_CLOSED, GATE3_DISPLAY_FAIL_CLOSED)
    } else {
        (GATE4_TRANSCRIPT_FAIL_CLOSED, GATE4_DISPLAY_FAIL_CLOSED)
    };
    let raw_body = match &sheet {
        keep_open::SheetRecord::Saved(path) => {
            format!("{rendered}\n\nSheet path: {}", path.display())
        }
        keep_open::SheetRecord::Unsaved { error } => {
            format!("{rendered}\n\nSheet: could not be saved ({error})")
        }
    };
    let body = crate::eval_events::final_sink_with_format(
        &raw_body,
        config.eval_events_path.as_deref(),
        Some(&config.workspace_root),
        &[],
        &[],
        None,
        Some(transcript_template),
        |_, _| None,
    );
    let display = crate::eval_events::final_sink_with_format(
        &rendered,
        config.eval_events_path.as_deref(),
        Some(&config.workspace_root),
        &[],
        &[],
        None,
        Some(display_template),
        |_, _| None,
    );
    let transcript_path = config.state_dir.join("boundary-transcript.md");
    let saved = std::fs::read_to_string(&transcript_path).unwrap_or_default();
    let separator_choice = if saved.is_empty() {
        Some(None)
    } else {
        crate::sensitive_data::safe_report_separator_line(context.as_ref()).map(Some)
    };
    let entry = |body: &str| format!("\n## {gate}\n\n{body}\n\n");
    let mut held = false;
    let mut marker_choice = None;
    if let (Some(context), Some(separator_line)) = (&context, &separator_choice) {
        let prefix = separator_line
            .as_ref()
            .map(|separator| format!("\n{separator}\n"))
            .unwrap_or_default();
        // The final net and the marker choice read only what this append
        // writes (the separator line and the new entry) and the display;
        // previous entries cannot be changed by an append.
        let written = |body: &str, display: &str| {
            vec![format!("{prefix}{}", entry(body)), display.to_string()]
        };
        held = written(&body, &display)
            .iter()
            .any(|text| crate::sensitive_data::report_still_holds(context, text));
        if held {
            let full = terminal.full;
            marker_choice = crate::sensitive_data::safe_masking_marker(context, |marker| {
                written(
                    &crate::eval_events::masked_gate_transcript(full, marker),
                    &crate::eval_events::masked_gate_display(full, marker),
                )
            });
        }
    }
    match terminal_record(
        terminal.full,
        separator_choice,
        held,
        marker_choice,
        body,
        display,
    ) {
        TerminalRecord::Write {
            separator,
            body,
            display,
        } => {
            let mut record_error = None;
            if let Some(separator) = separator
                && let Err(error) = append_transcript_separator(&transcript_path, &separator)
            {
                record_error = Some(format!("{error:#}"));
            }
            if record_error.is_none()
                && let Err(error) =
                    crate::tui::boundary_shell::transcript::append(&config.state_dir, gate, &body)
            {
                record_error = Some(format!("{error:#}"));
            }
            match record_error {
                Some(error) => Ok(format!(
                    "{display}\n\n{}",
                    keep_open::terminal_record_notice(pack_context.locale(), &error)
                )),
                None => Ok(display),
            }
        }
        // Fail closed: when no safe separator line or masking marker exists,
        // neither the transcript nor the display receives this entry.
        TerminalRecord::Omit => Ok(String::new()),
    }
}

enum TerminalRecord {
    Write {
        separator: Option<String>,
        body: String,
        display: String,
    },
    Omit,
}

fn terminal_record(
    full: bool,
    separator_choice: Option<Option<String>>,
    held: bool,
    marker_choice: Option<String>,
    body: String,
    display: String,
) -> TerminalRecord {
    let Some(separator) = separator_choice else {
        return TerminalRecord::Omit;
    };
    if held {
        let Some(marker) = marker_choice else {
            return TerminalRecord::Omit;
        };
        return TerminalRecord::Write {
            separator,
            body: crate::eval_events::masked_gate_transcript(full, &marker),
            display: crate::eval_events::masked_gate_display(full, &marker),
        };
    }
    TerminalRecord::Write {
        separator,
        body,
        display,
    }
}

/// Append a separator line of `separator` to the boundary transcript before
/// the next entry, so no registered value can match across the entry boundary.
fn append_transcript_separator(path: &std::path::Path, separator: &str) -> anyhow::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("open boundary transcript {}", path.display()))?;
    writeln!(file, "\n{separator}")?;
    file.sync_all()?;
    Ok(())
}

/// Present and record a Gate 3/Gate 4 terminal through the same path the REPL
/// takes after a confirmed dispatch. Exposed for the Issue #1079 regression
/// tests.
#[doc(hidden)]
pub fn present_and_record_terminal_for_test(
    config: &Config,
    identity: &crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
    terminal: &crate::tui::boundary_shell::acceptance::TerminalPresentation,
    pack_context: &pack_selection::ReplPackContext,
    sheet_path: &std::path::Path,
) -> anyhow::Result<String> {
    present_and_record_terminal(config, identity, terminal, pack_context, sheet_path)
}

/// The terminal transcript for a confirmed run whose pack no longer
/// revalidates after dispatch. The run's stop event and sheet are already
/// recorded and are left untouched; this records and shows the terminal with
/// the masked reason, so the Gate 3/Gate 4 transcript is not lost and the REPL
/// can keep reading input (Issue #1057 r2).
fn render_terminal_after_pack_change(
    identity: &crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
    terminal: &crate::tui::boundary_shell::acceptance::TerminalPresentation,
    error: &anyhow::Error,
    scrub: &dyn Fn(&str) -> String,
) -> String {
    let gate = if terminal.full {
        "Gate 3 — Acceptance"
    } else {
        "Gate 4 — Failure and next action"
    };
    // Mask with the run's registered scope before display, as a startup refusal
    // does; never quote the pack's bytes.
    let reason = scrub(&format!("{error:#}"));
    let card_hash = identity
        .card_hash()
        .unwrap_or_else(|_| "<unavailable>".to_string());
    format!(
        "# {gate}\n\n\
         - 実行後の検証パック再確認に失敗しました: {reason}\n\
         - この実行の停止 event と acceptance sheet は記録済みです。\n\
         - Confirmation ID: {card_hash}\n\n{}",
        terminal.acceptance_sheet
    )
}

fn render_command_result(
    renderer: &dyn OutputRenderer,
    last_result: &mut Option<String>,
    result: anyhow::Result<String>,
) -> anyhow::Result<()> {
    let output = result.unwrap_or_else(|error| error.to_string());
    render_and_remember(renderer, last_result, output)
}

fn render_and_remember(
    renderer: &dyn OutputRenderer,
    last_result: &mut Option<String>,
    output: impl Into<String>,
) -> anyhow::Result<()> {
    let output = output.into();
    renderer.render_assistant(&output)?;
    *last_result = Some(output);
    Ok(())
}

fn pending_model_wait_notice(locale: crate::tui::boundary_shell::locale::GateOneLocale) -> String {
    use crate::tui::boundary_shell::locale::GateOneLocale;
    match locale {
        GateOneLocale::En => {
            "Waiting for the CommandInfer server's model list... Ctrl-C stops the wait.".to_string()
        }
        GateOneLocale::Ja => {
            "CommandInfer サーバーのモデル一覧を待機しています… Ctrl-C で待機を停止します。"
                .to_string()
        }
    }
}

fn pending_model_used_up_notice(
    locale: crate::tui::boundary_shell::locale::GateOneLocale,
) -> String {
    use crate::tui::boundary_shell::locale::GateOneLocale;
    match locale {
        GateOneLocale::En => {
            "Cold-start wait is used up. Start the server, or choose a model with /model."
                .to_string()
        }
        GateOneLocale::Ja => {
            "cold-start 待機が上限に達しました。サーバーを起動するか、/model でモデルを選択してください。"
                .to_string()
        }
    }
}

fn ensure_request_models_resolved(
    config: &mut Config,
    planner: &mut Box<dyn crate::providers::ChatClient>,
    execution: &mut Box<dyn crate::providers::ChatClient>,
    ui: &TerminalUi,
    locale: crate::tui::boundary_shell::locale::GateOneLocale,
    state: &mut crate::providers::startup_model::PendingModelResolution,
    summary_source: Option<&crate::headless_summary::SourceHandle>,
) -> anyhow::Result<()> {
    if !crate::providers::startup_model::will_resolve_pending_default_models(config, state) {
        return Ok(());
    }
    ui.render_command_receipt(&pending_model_wait_notice(locale))?;
    let mut resolved = config.clone();
    let changed = crate::providers::startup_model::resolve_pending_default_models(
        &mut resolved,
        &|| ui.interrupted(),
        state,
    )?;
    if changed {
        let execution_client = crate::providers::client_from_config(&resolved, false)?;
        let planner_client = crate::providers::client_from_config(&resolved, true)?;
        *config = resolved;
        *execution = execution_client;
        *planner = planner_client;
        ui.publish_status(crate::tui::status::UiStatus::from_config(config));
        if let Some(source) = summary_source {
            crate::headless_summary::lock_source(source).refresh_model_metadata(config);
        }
    }
    Ok(())
}

fn render_resolution_failure(
    locale: crate::tui::boundary_shell::locale::GateOneLocale,
    error: &anyhow::Error,
) -> String {
    let mut message = format!("{error:#}");
    if crate::config::cold_start::is_exhausted(error) {
        message.push_str("\n\n");
        message.push_str(&pending_model_used_up_notice(locale));
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::planner::adjudication::contract::IntentId;
    use crate::planner::pack::catalog::PackLocator;
    use crate::planner::profile::ProfileId;
    use crate::tui::boundary_shell::ambiguity::{
        ClassifierProvenance, ProposalStatus, RouteProposal,
    };
    use crate::tui::boundary_shell::confirmation::{ExecutionPins, PackSelection};
    use crate::tui::boundary_shell::family_catalog::TaskFamilyId;
    use crate::tui::boundary_shell::locale::GateOneLocale;
    use crate::tui::boundary_shell::route::{RouteBasis, RouteCandidate};
    use clap::Parser;

    /// Issue #1079 fix3: when separator or marker candidates run out, the
    /// fail-closed decision omits both the transcript entry and the display.
    #[test]
    fn terminal_record_omits_the_entry_when_candidates_are_exhausted() {
        assert!(matches!(
            terminal_record(
                false,
                None,
                false,
                None,
                "body".to_string(),
                "display".to_string()
            ),
            TerminalRecord::Omit
        ));
        assert!(matches!(
            terminal_record(
                false,
                Some(None),
                true,
                None,
                "body".to_string(),
                "display".to_string()
            ),
            TerminalRecord::Omit
        ));
        assert!(matches!(
            terminal_record(
                false,
                Some(None),
                false,
                None,
                "body".to_string(),
                "display".to_string()
            ),
            TerminalRecord::Write { .. }
        ));
    }

    #[test]
    fn missing_repl_resume_is_reported_before_gate_one() {
        let root = tempfile::tempdir().unwrap();

        let missing = resume_preflight_error(root.path(), "/resume").unwrap();
        let named = resume_preflight_error(root.path(), "/resume missing-run").unwrap();

        assert!(
            missing.to_string().contains("no resumable run exists"),
            "{missing:#}"
        );
        assert!(
            named
                .to_string()
                .contains("no resumable run `missing-run` exists"),
            "{named:#}"
        );
    }

    #[test]
    fn valid_repl_resume_continues_to_the_gate_one_check() {
        let root = tempfile::tempdir().unwrap();
        let plan = root.path().join(".anvil/plans/recover.yaml");
        let events = root
            .path()
            .join(".anvil/runs/018f3333-resumable/events.jsonl");
        std::fs::create_dir_all(plan.parent().unwrap()).unwrap();
        std::fs::create_dir_all(events.parent().unwrap()).unwrap();
        std::fs::write(
            &plan,
            "goal: \"recover\"\nphases:\n  - id: \"repair\"\n    prompt: \"repair\"\n",
        )
        .unwrap();
        std::fs::write(
            &events,
            format!(
                "{}\n",
                serde_json::json!({
                    "event": "run_stop",
                    "ok": false,
                    "status": "failed",
                    "recovery_ultra_plan_path": ".anvil/plans/recover.yaml"
                })
            ),
        )
        .unwrap();

        assert!(
            resume_preflight_error(root.path(), "/resume 018f3333").is_none(),
            "a valid recovery must continue to the existing Gate 1 guard"
        );
    }

    #[test]
    fn non_tty_resume_explains_missing_saved_session() {
        let state = tempfile::tempdir().unwrap();

        let error = validate_saved_session_resume(state.path(), "missing-session").unwrap_err();

        assert!(
            error
                .to_string()
                .contains("no resumable saved session `missing-session` could be loaded"),
            "{error:#}"
        );
    }

    #[test]
    fn non_tty_resume_accepts_an_existing_saved_session_before_tty_check() {
        let state = tempfile::tempdir().unwrap();
        let store = crate::state::SessionStore::new(state.path().to_path_buf());
        let session = crate::state::SessionSnapshot::new();
        store.save(&session).unwrap();

        validate_saved_session_resume(state.path(), &session.id).unwrap();
    }

    fn python_cli_proposal() -> RouteProposal {
        RouteProposal {
            selected: Some(RouteCandidate {
                profile: ProfileId::PythonCli,
                intent: IntentId::Create,
                family: TaskFamilyId::Filter,
                bases: vec![RouteBasis {
                    rule: "fixture",
                    observation: "python CLI filter".to_string(),
                }],
                contract_ref: "docs/python-cli-profile-contract.md",
            }),
            alternatives: Vec::new(),
            classifier: ClassifierProvenance {
                used: false,
                provider: "ollama".to_string(),
                model: "planner".to_string(),
                prompt_version: "fixture",
                candidate_keys: Vec::new(),
                raw_response_hash: None,
                parse_reason: "deterministic_unique".to_string(),
            },
            status: ProposalStatus::AwaitingConfirmation,
            confirmation_required: true,
        }
    }

    fn pins() -> ExecutionPins {
        ExecutionPins {
            planner_provider: "ollama".to_string(),
            planner_model: "planner".to_string(),
            executor_provider: "ollama".to_string(),
            executor_model: "executor".to_string(),
            preset: "profile".to_string(),
            think: None,
            openai_compatible_base_url: None,
            openai_compatible_context_budget: None,
        }
    }

    fn pins_for(config: &Config) -> ExecutionPins {
        ExecutionPins {
            planner_provider: config
                .provider_label(crate::config::ProviderRole::Planner)
                .to_string(),
            planner_model: config.planner_model.clone(),
            executor_provider: config
                .provider_label(crate::config::ProviderRole::Executor)
                .to_string(),
            executor_model: config.model.clone(),
            preset: "profile".to_string(),
            think: None,
            openai_compatible_base_url: None,
            openai_compatible_context_budget: None,
        }
    }

    fn failed_shell(
        root: &std::path::Path,
    ) -> (
        crate::tui::boundary_shell::BoundaryShell,
        crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
    ) {
        let mut shell = crate::tui::boundary_shell::BoundaryShell::new(
            root.join("confirmations"),
            Some(root.join("events.jsonl")),
        );
        shell
            .begin_gate_one(
                python_cli_proposal(),
                "Python CLI filter",
                root,
                pins(),
                PackSelection::None,
            )
            .unwrap();
        let (hash, identity) = match shell.state() {
            crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation {
                card_hash,
                identity,
            } => (card_hash.clone(), identity.clone()),
            state => panic!("unexpected state: {state:?}"),
        };
        shell.confirm(&hash).unwrap();
        shell.dispatch(|_| Ok("failed".to_string())).unwrap();
        shell
            .present_terminal(
                "# sheet\n\n## 5. Stop reason\nfailed".to_string(),
                false,
                Some("failed".to_string()),
            )
            .unwrap();
        (shell, identity)
    }

    #[test]
    fn command_error_is_sent_through_markdown_renderer_once_without_error_prefix() {
        let capture = crate::tui::markdown::capture::start();
        let renderer = TerminalMarkdownRenderer::for_stdout();
        let mut last_result = None;

        render_command_result(
            &renderer,
            &mut last_result,
            Err(crate::tui::repl_output::RenderedCommandError::new(
                "================ TASK FAILED ================".to_string(),
            )
            .into()),
        )
        .unwrap();

        let output = capture.output();
        assert_eq!(output.matches("TASK FAILED").count(), 1, "{output}");
        assert!(!output.contains("error:"), "{output}");
        assert_eq!(
            last_result.as_deref(),
            Some("================ TASK FAILED ================")
        );
    }

    fn session_config() -> Config {
        Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            env!("CARGO_MANIFEST_DIR"),
            "--provider",
            "ollama",
            "--model",
            "executor-old",
            "--planner-provider",
            "gemini",
            "--planner-model",
            "planner-fixed",
        ]))
        .unwrap()
    }

    struct NoProbeBackend;

    impl model_switch::Backend for NoProbeBackend {
        fn build_client(
            &self,
            _config: &Config,
            _planner: bool,
        ) -> anyhow::Result<Box<dyn crate::providers::ChatClient>> {
            bail!("the display test builds no client")
        }

        fn probe_one(
            &self,
            _kind: crate::onboarding::detect::LocalProbeKind,
            _base: &reqwest::Url,
            _offline: bool,
            _deadline: std::time::Duration,
        ) -> crate::onboarding::detect::Detection {
            crate::onboarding::detect::Detection::empty()
        }
    }

    #[test]
    fn session_switches_are_validated_and_preserve_planner_settings() {
        let config = session_config();

        let model = model_switch::apply_model(&config, "executor-new").unwrap();
        assert_eq!(model.model, "executor-new");
        assert_eq!(model.provider, crate::config::Provider::Ollama);
        assert_eq!(model.planner_model, "planner-fixed");
        assert_eq!(model.planner_provider, crate::config::Provider::Gemini);
        assert_eq!(model.field_sources.model, "repl");

        let provider = model_switch::apply_provider(&model, "lm-studio").unwrap();
        assert_eq!(provider.provider, crate::config::Provider::LmStudio);
        assert_eq!(provider.planner_provider, crate::config::Provider::Gemini);
        assert_eq!(provider.field_sources.provider, "repl");

        let profile = update_profile(
            &provider,
            &crate::tui::slash::parse_words("/profile next.js"),
        )
        .unwrap();
        assert_eq!(profile.profile, "nextjs");
        assert!(profile.profile_explicit);
        assert!(profile.profile_inference.is_none());
        assert_eq!(profile.field_sources.profile, "repl");

        assert!(model_switch::apply_provider(&config, "unknown").is_err());
        assert!(
            update_profile(&config, &crate::tui::slash::parse_words("/profile missing")).is_err()
        );
        let display = model_switch::describe_current(&config, "/model", &NoProbeBackend);
        assert!(display.contains("executor"), "{display}");
        assert!(display.contains("executor-old"), "{display}");
        assert!(display.contains("planner-fixed"), "{display}");
        assert!(
            display.contains("Available providers: ollama, lm-studio, openai, gemini"),
            "{display}"
        );
    }

    /// Issue #976 (3e): `/profile` under a wallet pins the profile in it once, the same one again
    /// goes on, and another is refused and leaves the configuration as it was.
    #[test]
    fn repl_profile_is_pinned_in_the_wallet_once() {
        use crate::structured_budget::entry::EntryRefusal;
        use crate::structured_budget::ledger::LedgerRefusal;
        let wallet = crate::structured_budget::test_support::TestWallet::open(|_| {});
        let mut config = session_config();
        config.field_sources.run_budget = Some(wallet.handle.clone());
        let words = |line: &str| crate::tui::slash::parse_words(line);
        let pinned = update_profile(&config, &words("/profile next.js")).unwrap();
        assert_eq!(
            wallet.handle.wallet().unwrap().profile.as_deref(),
            Some("nextjs")
        );
        assert!(update_profile(&pinned, &words("/profile nextjs")).is_ok());
        let error = update_profile(&pinned, &words("/profile python-cli")).unwrap_err();
        assert_eq!(
            error.downcast_ref::<EntryRefusal>(),
            Some(&EntryRefusal::Wallet(LedgerRefusal::ProfileChanged))
        );
        assert_eq!(
            wallet.handle.wallet().unwrap().profile.as_deref(),
            Some("nextjs")
        );
    }

    #[test]
    fn confirmed_gate_one_identity_preserves_recovery_limit_for_dispatch() {
        let root = tempfile::tempdir().unwrap();
        let mut shell = crate::tui::boundary_shell::BoundaryShell::new(
            root.path().join("confirmations"),
            Some(root.path().join("events.jsonl")),
        );
        let identity = shell
            .begin_gate_one_with_recovery(
                python_cli_proposal(),
                "Python CLI filter",
                root.path(),
                pins(),
                PackSelection::None,
                7,
            )
            .unwrap()
            .clone();
        let mut config = session_config();
        config.recovery_plan_auto_runs = 0;

        apply_confirmed_identity(&mut config, &identity);

        assert_eq!(config.recovery_plan_auto_runs, 7);
    }

    #[test]
    fn confirmation_accepts_only_matching_bounded_prefix_unless_strict() {
        let root = tempfile::tempdir().unwrap();
        let mut shell = crate::tui::boundary_shell::BoundaryShell::new(
            root.path().join("confirmations"),
            Some(root.path().join("events.jsonl")),
        );
        shell
            .begin_gate_one(
                python_cli_proposal(),
                "Python CLI filter",
                root.path(),
                pins(),
                PackSelection::None,
            )
            .unwrap();
        let expected = match shell.state() {
            crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation {
                card_hash, ..
            } => card_hash.clone(),
            state => panic!("unexpected state: {state:?}"),
        };
        let digest = expected.strip_prefix("sha256:").unwrap();
        let prefix = format!("sha256:{}", &digest[..8]);

        assert_eq!(
            resolve_confirmation_hash(shell.state(), &prefix, false).unwrap(),
            expected
        );
        assert_eq!(
            resolve_confirmation_hash(shell.state(), &expected, true).unwrap(),
            expected
        );
        assert!(resolve_confirmation_hash(shell.state(), &prefix, true).is_err());
        assert!(
            resolve_confirmation_hash(shell.state(), &format!("sha256:{}", &digest[..7]), false)
                .is_err()
        );
        assert!(resolve_confirmation_hash(shell.state(), "sha256:00000000", false).is_err());
        assert!(resolve_confirmation_hash(shell.state(), "sha256:ABCDEF12", false).is_err());

        let expanded = resolve_confirmation_hash(shell.state(), &prefix, false).unwrap();
        let confirmed = shell.confirm(&expanded).unwrap();
        assert_eq!(confirmed.card_hash(), expected);
    }

    fn awaiting_card_hash(shell: &crate::tui::boundary_shell::BoundaryShell) -> String {
        awaiting_confirmation_hash(shell.state())
            .expect("a Gate 1 card is awaiting confirmation")
            .to_string()
    }

    #[test]
    fn gate_one_shorthand_confirm_persists_full_hash_record_and_matches_explicit_hash() {
        let root = tempfile::tempdir().unwrap();
        let config = session_config();
        let context = workspace_context(root.path());

        let mut shorthand_shell = crate::tui::boundary_shell::BoundaryShell::new(
            root.path().join("shorthand/confirmations"),
            Some(root.path().join("shorthand/events.jsonl")),
        );
        shorthand_shell
            .begin_gate_one(
                python_cli_proposal(),
                "Python CLI filter",
                root.path(),
                pins_for(&config),
                PackSelection::None,
            )
            .unwrap();
        let expected = awaiting_card_hash(&shorthand_shell);
        let shorthand_decision = handle_gate_one_input(
            "y\n",
            "y",
            awaiting_confirmation_hash(shorthand_shell.state()),
            false,
            true,
            false,
        );
        let GateOneInput::Confirm { supplied_hash } = shorthand_decision else {
            panic!("shorthand was not confirmed: {shorthand_decision:?}");
        };
        assert_eq!(supplied_hash, expected);
        let resolved =
            resolve_confirmation_hash(shorthand_shell.state(), &supplied_hash, false).unwrap();
        let shorthand_identity =
            confirm_gate_one(&mut shorthand_shell, &config, &context, None, &resolved).unwrap();

        let mut explicit_shell = crate::tui::boundary_shell::BoundaryShell::new(
            root.path().join("explicit/confirmations"),
            Some(root.path().join("explicit/events.jsonl")),
        );
        explicit_shell
            .begin_gate_one(
                python_cli_proposal(),
                "Python CLI filter",
                root.path(),
                pins_for(&config),
                PackSelection::None,
            )
            .unwrap();
        let explicit_expected = awaiting_card_hash(&explicit_shell);
        assert_eq!(expected, explicit_expected);
        let explicit_line = format!("/confirm {explicit_expected}");
        let explicit_decision = handle_gate_one_input(
            &explicit_line,
            &explicit_line,
            awaiting_confirmation_hash(explicit_shell.state()),
            false,
            true,
            false,
        );
        let GateOneInput::Confirm {
            supplied_hash: explicit_supplied,
        } = explicit_decision
        else {
            panic!("explicit hash was not accepted: {explicit_decision:?}");
        };
        assert_eq!(explicit_supplied, explicit_expected);
        let explicit_resolved =
            resolve_confirmation_hash(explicit_shell.state(), &explicit_supplied, false).unwrap();
        let explicit_identity = confirm_gate_one(
            &mut explicit_shell,
            &config,
            &context,
            None,
            &explicit_resolved,
        )
        .unwrap();
        assert_eq!(shorthand_identity, explicit_identity);
        assert_eq!(resolved, explicit_expected);
        assert_eq!(expected.len(), "sha256:".len() + 64, "{expected}");

        let record_path = match shorthand_shell.state() {
            crate::tui::boundary_shell::BoundaryState::Confirmed(confirmed) => {
                assert_eq!(confirmed.card_hash(), expected);
                confirmed.record_path().to_path_buf()
            }
            state => panic!("unexpected state: {state:?}"),
        };
        let record: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&record_path).unwrap()).unwrap();
        assert_eq!(record["card_hash"], expected);
        let events = std::fs::read_to_string(root.path().join("shorthand/events.jsonl")).unwrap();
        assert!(events.contains("\"event\":\"route_confirmed\""), "{events}");
        assert!(
            events.contains(&format!("\"card_hash\":\"{expected}\"")),
            "{events}"
        );
    }

    #[test]
    fn gate_one_cancel_discards_pending_card_and_returns_to_collecting() {
        let root = tempfile::tempdir().unwrap();
        let mut shell = crate::tui::boundary_shell::BoundaryShell::new(
            root.path().join("confirmations"),
            Some(root.path().join("events.jsonl")),
        );
        shell
            .begin_gate_one(
                python_cli_proposal(),
                "Python CLI filter",
                root.path(),
                pins(),
                PackSelection::None,
            )
            .unwrap();
        let expected = awaiting_card_hash(&shell);
        for line in ["n", "no", "/cancel"] {
            assert_eq!(
                handle_gate_one_input(
                    line,
                    line,
                    awaiting_confirmation_hash(shell.state()),
                    false,
                    true,
                    false,
                ),
                GateOneInput::Cancel,
                "{line:?}"
            );
        }
        let mut active_pack_directory = Some(root.path().join("packs/frozen"));
        cancel_pending_gate_one(&mut shell, &mut active_pack_directory).unwrap();
        assert!(active_pack_directory.is_none());
        assert_eq!(
            shell.state(),
            &crate::tui::boundary_shell::BoundaryState::Collecting
        );
        assert!(resolve_confirmation_hash(shell.state(), &expected, false).is_err());
        let mut calls = 0;
        assert!(
            shell
                .dispatch(|_| {
                    calls += 1;
                    Ok("must not run".to_string())
                })
                .is_err()
        );
        assert_eq!(calls, 0);
        let record_path = root
            .path()
            .join("confirmations")
            .join(format!("{}.json", expected.trim_start_matches("sha256:")));
        assert!(
            !record_path.exists(),
            "cancelled card persisted a confirmation record"
        );
    }

    #[test]
    fn gate_one_shorthand_refused_under_strict_or_non_tty_keeps_explicit_hash_validation() {
        let root = tempfile::tempdir().unwrap();
        let mut shell = crate::tui::boundary_shell::BoundaryShell::new(
            root.path().join("confirmations"),
            Some(root.path().join("events.jsonl")),
        );
        shell
            .begin_gate_one(
                python_cli_proposal(),
                "Python CLI filter",
                root.path(),
                pins(),
                PackSelection::None,
            )
            .unwrap();
        let expected = awaiting_card_hash(&shell);
        let digest = expected.strip_prefix("sha256:").unwrap();
        let prefix = format!("sha256:{}", &digest[..8]);

        for line in ["y", "yes", "/confirm"] {
            match handle_gate_one_input(
                line,
                line,
                awaiting_confirmation_hash(shell.state()),
                true,
                true,
                false,
            ) {
                GateOneInput::ShorthandRefused { message } => {
                    assert!(
                        message.contains("full Gate 1 confirmation hash"),
                        "{line:?}: {message}"
                    );
                }
                other => panic!("{line:?}: {other:?}"),
            }
            match handle_gate_one_input(
                line,
                line,
                awaiting_confirmation_hash(shell.state()),
                false,
                false,
                false,
            ) {
                GateOneInput::ShorthandRefused { message } => {
                    assert!(
                        message.contains("explicit Gate 1 hash"),
                        "{line:?}: {message}"
                    );
                }
                other => panic!("{line:?}: {other:?}"),
            }
        }
        assert_eq!(
            resolve_confirmation_hash(shell.state(), &expected, true).unwrap(),
            expected
        );
        assert!(resolve_confirmation_hash(shell.state(), &prefix, true).is_err());
        assert_eq!(
            resolve_confirmation_hash(shell.state(), &prefix, false).unwrap(),
            expected
        );
        let confirmed = shell.confirm(&expected).unwrap();
        assert_eq!(confirmed.card_hash(), expected);
    }

    /// The REPL pack context of a workspace-only REPL, as the tests that pin
    /// admitted packs read them.
    fn workspace_context(workspace: &std::path::Path) -> pack_selection::ReplPackContext {
        pack_selection::ReplPackContext::new(workspace.to_path_buf(), None)
    }

    #[test]
    fn gate_four_pack_change_creates_a_new_gate_one_boundary() {
        let root = tempfile::tempdir().unwrap();
        let (mut shell, identity) = failed_shell(root.path());
        let config = Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            root.path().to_str().unwrap(),
            "--no-preset",
            "--provider",
            "ollama",
            "--model",
            "executor",
            "--planner-model",
            "planner",
        ]))
        .unwrap();
        assert_eq!(pins_for(&config), identity.pins);
        let (changed, _directory) = begin_gate_four_pack_change(
            &mut shell,
            &identity,
            &config,
            "cli-assist@1.1.0",
            &workspace_context(std::path::Path::new(env!("CARGO_MANIFEST_DIR"))),
        )
        .unwrap();
        assert_eq!(changed.request, identity.request);
        assert_eq!(changed.pins, identity.pins);
        assert!(matches!(
            &changed.pack,
            PackSelection::Pinned { id, version, .. }
                if id == "cli-assist" && version == "1.1.0"
        ));
        let card = crate::tui::boundary_shell::presentation::render_gate_one(
            changed,
            &PackLocator::new(env!("CARGO_MANIFEST_DIR")),
        )
        .unwrap();
        assert!(card.contains("cli-assist@1.1.0"), "{card}");
        assert!(
            card.contains(
                "sha256:3d11e126d3afbcd8a53e23367d53859924c700aeaf5345fa366060d66c917c82"
            ),
            "{card}"
        );
        assert!(card.contains("検証パックの供給元: 承認済み"), "{card}");
        assert!(card.contains("検証箇所: cli-validation"), "{card}");
        assert!(matches!(
            shell.state(),
            crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation { .. }
        ));
        let events = std::fs::read_to_string(root.path().join("events.jsonl")).unwrap();
        assert!(events.contains("\"action\":\"pack_change\""), "{events}");
        assert!(events.contains("\"classifier_parse_reason\":\"gate_4_pack_change\""));
    }

    const PACK_ENV_KEYS: [&str; 4] = [
        "COMMANDAGENT_PACK_DIRECTORY",
        "COMMANDAGENT_PACK_ID",
        "COMMANDAGENT_PACK_VERSION",
        "COMMANDAGENT_PACK_HASH",
    ];

    fn pack_environment() -> [Option<std::ffi::OsString>; 4] {
        PACK_ENV_KEYS.map(std::env::var_os)
    }

    /// The python-cli × create confirmation of this repository's `cli-assist@1.1.0`.
    fn confirmed_python_cli_pack(
        events: &std::path::Path,
    ) -> (
        Config,
        crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
    ) {
        let repository = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut config = Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            repository.to_str().unwrap(),
            "--profile",
            "python-cli",
            "--intent",
            "create",
        ]))
        .unwrap();
        config.eval_events_path = Some(events.to_path_buf());
        let identity = crate::tui::boundary_shell::confirmation::ConfirmationIdentity::new(
            "Python CLI filter".to_string(),
            repository,
            python_cli_proposal().selected.as_ref().unwrap(),
            crate::tui::boundary_shell::band_catalog::value_for(
                "python-cli",
                IntentId::Create,
                TaskFamilyId::Filter,
            )
            .unwrap(),
            pins_for(&config),
            crate::tui::boundary_shell::pack_catalog::select(
                "python-cli",
                "create",
                "cli-assist@1.1.0",
            )
            .unwrap(),
        )
        .unwrap();
        (config, identity)
    }

    /// What a Next.js × create run reads of the pack selection: its final acceptance
    /// checks and its phase material.
    fn nextjs_reader(root: &std::path::Path) -> anyhow::Result<Option<String>> {
        let checks = crate::planner::pack::runtime::run_final_acceptance_checks_from_environment(
            root, "nextjs", "create", None,
        )?;
        assert!(checks.is_none(), "a Next.js reader ran pack checks");
        let prompt = crate::planner::pack::runtime::append_phase_material_from_environment(
            "phase prompt".to_string(),
            root,
            "nextjs",
            "create",
            "phase-1",
        )?;
        Ok(Some(prompt))
    }

    /// The control for the shared-process hazard: in one process, a Next.js reader on
    /// another thread, run while the REPL's confirmed python-cli pack is installed, takes
    /// that selection and is refused. It changes the process environment, so it runs in a
    /// process of its own.
    #[test]
    fn a_confirmed_pack_held_in_one_process_is_selected_by_a_nextjs_reader_there() {
        crate::cli_pack::tests::own_process::run(
            "tui::repl::tests::a_confirmed_pack_held_in_one_process_is_selected_by_a_nextjs_reader_there",
            || {
                let root = tempfile::tempdir().unwrap();
                let reader_root = tempfile::tempdir().unwrap();
                let (config, identity) =
                    confirmed_python_cli_pack(&root.path().join("events.jsonl"));
                assert_eq!(pack_environment(), [None, None, None, None]);
                assert_eq!(
                    nextjs_reader(reader_root.path()).unwrap().as_deref(),
                    Some("phase prompt")
                );
                with_confirmed_pack(&config, &identity, || {
                    // The writer holds the selection until this reader has returned.
                    let read = std::thread::scope(|scope| {
                        scope.spawn(|| nextjs_reader(reader_root.path())).join()
                    })
                    .unwrap();
                    let error = format!("{:#}", read.unwrap_err());
                    assert!(
                        error.contains(
                            "selected pack is for python-cli × create, not nextjs × create"
                        ),
                        "{error}"
                    );
                    Ok(())
                })
                .unwrap();
                assert_eq!(pack_environment(), [None, None, None, None]);
                assert_eq!(
                    nextjs_reader(reader_root.path()).unwrap().as_deref(),
                    Some("phase prompt")
                );
            },
        );
    }

    /// The REPL installs its confirmed pack in the process environment, so its body runs in
    /// a process of its own. While that process holds the pack, this process keeps its own
    /// four keys, and its Next.js reader does not take the selection.
    #[test]
    fn confirmed_repl_pack_is_installed_for_dispatch_and_recorded() {
        let before = pack_environment();
        let reader_root = tempfile::tempdir().unwrap();
        crate::cli_pack::tests::own_process::run_holding(
            "tui::repl::tests::confirmed_repl_pack_is_installed_for_dispatch_and_recorded",
            confirmed_repl_pack_is_installed_in_its_own_process,
            || {
                assert_eq!(pack_environment(), before);
                assert_eq!(before, [None, None, None, None]);
                assert_eq!(
                    nextjs_reader(reader_root.path())
                        .map_err(|error| format!("{error:#}"))
                        .unwrap()
                        .as_deref(),
                    Some("phase prompt")
                );
            },
        );
        assert_eq!(pack_environment(), before);
    }

    fn confirmed_repl_pack_is_installed_in_its_own_process() {
        let root = tempfile::tempdir().unwrap();
        let (config, identity) = confirmed_python_cli_pack(&root.path().join("events.jsonl"));
        let previous_environment = pack_environment();
        let previous = std::env::var_os("COMMANDAGENT_PACK_ID");
        with_confirmed_pack(&config, &identity, || {
            assert_eq!(std::env::var("COMMANDAGENT_PACK_ID").unwrap(), "cli-assist");
            assert_eq!(std::env::var("COMMANDAGENT_PACK_VERSION").unwrap(), "1.1.0");
            crate::cli_pack::tests::own_process::hold();
            Ok(())
        })
        .unwrap();
        assert_eq!(std::env::var_os("COMMANDAGENT_PACK_ID"), previous);
        assert_eq!(pack_environment(), previous_environment);
        let events = std::fs::read_to_string(config.eval_events_path.unwrap()).unwrap();
        assert!(events.contains("\"event\":\"pack_injected\""), "{events}");
        assert!(events.contains("\"pack_id\":\"cli-assist\""), "{events}");
        assert!(events.contains("\"pack_version\":\"1.1.0\""), "{events}");
    }

    /// Longest a pack selection made in a REPL that already holds a pack may take to
    /// dispatch or be refused. Taking the held, non-reentrant pack lock again on the same
    /// thread never returns (Issue #1036), so the deadline turns that hang into a failure.
    const HELD_PACK_DEADLINE: std::time::Duration = std::time::Duration::from_secs(60);

    /// Runs `body` on a thread of its own and returns what it returned, or fails when it
    /// has not returned within `HELD_PACK_DEADLINE`.
    fn within_held_pack_deadline<T: Send + 'static>(
        body: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        let (sender, receiver) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _ = sender.send(body());
        });
        match receiver.recv_timeout(HELD_PACK_DEADLINE) {
            Ok(value) => {
                worker.join().unwrap();
                value
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => panic!(
                "a pack selection under a held pack neither dispatched nor was refused within {HELD_PACK_DEADLINE:?}: the pack lock was taken twice on one thread"
            ),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                std::panic::resume_unwind(worker.join().unwrap_err())
            }
        }
    }

    /// The confirmation of `cli-assist@1.0.0`, which is not the pack the outer scope holds.
    fn other_python_cli_pack(
        identity: &crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
    ) -> crate::tui::boundary_shell::confirmation::ConfirmationIdentity {
        let mut other = identity.clone();
        other.pack = crate::tui::boundary_shell::pack_catalog::select(
            "python-cli",
            "create",
            "cli-assist@1.0.0",
        )
        .unwrap();
        other
    }

    /// Issue #1036: a REPL started with `--pack` holds that pack for its whole life. A
    /// confirmed selection of the same pack dispatches, within the deadline, under the held
    /// environment instead of installing it again. The outer pack is held by the REPL's own
    /// production install; the body writes the process environment, so it runs alone.
    #[test]
    fn a_held_pack_confirmed_again_dispatches_without_a_second_install() {
        crate::cli_pack::tests::own_process::run(
            "tui::repl::tests::a_held_pack_confirmed_again_dispatches_without_a_second_install",
            || {
                within_held_pack_deadline(|| {
                    let root = tempfile::tempdir().unwrap();
                    let (config, identity) =
                        confirmed_python_cli_pack(&root.path().join("events.jsonl"));
                    assert_eq!(pack_environment(), [None, None, None, None]);
                    with_confirmed_pack(&config, &identity, || {
                        let held = pack_environment();
                        let dispatched = std::cell::Cell::new(false);
                        with_confirmed_pack(&config, &identity, || {
                            dispatched.set(true);
                            assert_eq!(pack_environment(), held);
                            Ok(())
                        })
                        .unwrap();
                        assert!(dispatched.get(), "the same pack was not dispatched");
                        assert_eq!(pack_environment(), held, "the held pack was not kept");
                        assert_eq!(std::env::var("COMMANDAGENT_PACK_ID").unwrap(), "cli-assist");
                        assert_eq!(std::env::var("COMMANDAGENT_PACK_VERSION").unwrap(), "1.1.0");
                        Ok(())
                    })
                    .unwrap();
                    assert_eq!(pack_environment(), [None, None, None, None]);
                    let events = std::fs::read_to_string(config.eval_events_path.unwrap()).unwrap();
                    assert_eq!(
                        events.matches("\"event\":\"pack_injected\"").count(),
                        2,
                        "{events}"
                    );
                });
            },
        );
    }

    /// Issue #1036: under a held pack, a confirmed selection of another pack is refused,
    /// with its reason, before the dispatch (the provider) runs, and the held environment
    /// is not overwritten.
    #[test]
    fn a_different_pack_under_a_held_pack_is_refused_before_dispatch() {
        crate::cli_pack::tests::own_process::run(
            "tui::repl::tests::a_different_pack_under_a_held_pack_is_refused_before_dispatch",
            || {
                within_held_pack_deadline(|| {
                    let root = tempfile::tempdir().unwrap();
                    let (config, identity) =
                        confirmed_python_cli_pack(&root.path().join("events.jsonl"));
                    let other = other_python_cli_pack(&identity);
                    with_confirmed_pack(&config, &identity, || {
                        let held = pack_environment();
                        let dispatched = std::cell::Cell::new(false);
                        let error = with_confirmed_pack(&config, &other, || {
                            dispatched.set(true);
                            Ok(())
                        })
                        .unwrap_err();
                        let error = format!("{error:#}");
                        assert!(!dispatched.get(), "a different pack reached the dispatch");
                        assert!(error.contains("--pack cli-assist@1.1.0"), "{error}");
                        assert!(error.contains("cli-assist@1.0.0"), "{error}");
                        assert!(error.contains("Restart the REPL"), "{error}");
                        assert_eq!(pack_environment(), held, "the held pack was overwritten");
                        Ok(())
                    })
                    .unwrap();
                    let events = std::fs::read_to_string(config.eval_events_path.unwrap()).unwrap();
                    assert_eq!(
                        events.matches("\"event\":\"pack_injected\"").count(),
                        1,
                        "{events}"
                    );
                    assert!(!events.contains("\"pack_version\":\"1.0.0\""), "{events}");
                });
            },
        );
    }

    /// Issue #1036: the Gate 1 request and the Gate 4 `/pack` change refuse another pack
    /// before anything is asked of a provider, and accept the held one; without a held
    /// pack, neither refuses (the REPL without `--pack` is unchanged).
    #[test]
    fn gate_one_and_gate_four_refuse_another_pack_under_a_held_pack() {
        let repository = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let unheld = workspace_context(repository);
        for selector in ["cli-assist@1.0.0", "cli-assist@1.1.0", "nextjs-acme@1.0.0"] {
            assert_eq!(refused_gate_one_pack(&unheld, selector), None, "{selector}");
        }
        crate::cli_pack::tests::own_process::run(
            "tui::repl::tests::gate_one_and_gate_four_refuse_another_pack_under_a_held_pack",
            || {
                within_held_pack_deadline(|| {
                    let root = tempfile::tempdir().unwrap();
                    let (config, identity) =
                        confirmed_python_cli_pack(&root.path().join("events.jsonl"));
                    let shell_root = tempfile::tempdir().unwrap();
                    let context = workspace_context(&config.workspace_root);
                    with_confirmed_pack(&config, &identity, || {
                        assert_eq!(refused_gate_one_pack(&context, "cli-assist@1.1.0"), None);
                        assert_eq!(refused_gate_one_pack(&context, " cli-assist@1.1.0 "), None);
                        let refused = refused_gate_one_pack(&context, "cli-assist@1.0.0").unwrap();
                        assert!(refused.contains("--pack cli-assist@1.1.0"), "{refused}");
                        assert!(refused.contains("`cli-assist@1.0.0`"), "{refused}");
                        assert!(refused.contains("Restart the REPL"), "{refused}");

                        let (mut shell, failed) = failed_shell(shell_root.path());
                        let error = begin_gate_four_pack_change(
                            &mut shell,
                            &failed,
                            &config,
                            "cli-assist@1.0.0",
                            &context,
                        )
                        .unwrap_err()
                        .to_string();
                        assert_eq!(error, refused);
                        let events =
                            std::fs::read_to_string(shell_root.path().join("events.jsonl"))
                                .unwrap_or_default();
                        assert!(!events.contains("\"action\":\"pack_change\""), "{events}");
                        let (changed, _directory) = begin_gate_four_pack_change(
                            &mut shell,
                            &failed,
                            &config,
                            "cli-assist@1.1.0",
                            &context,
                        )
                        .unwrap();
                        assert!(matches!(
                            &changed.pack,
                            PackSelection::Pinned { id, version, .. }
                                if id == "cli-assist" && version == "1.1.0"
                        ));
                        Ok(())
                    })
                    .unwrap();
                    assert_eq!(refused_gate_one_pack(&context, "cli-assist@1.0.0"), None);
                });
            },
        );
    }

    /// A planner that counts its calls; any call is a provider request Gate 1 must not make
    /// for a pack the REPL cannot dispatch.
    #[derive(Clone)]
    struct CountingPlanner {
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl crate::providers::ChatClient for CountingPlanner {
        fn label(&self) -> &str {
            "counting-planner"
        }

        fn boxed_clone(&self) -> Box<dyn crate::providers::ChatClient> {
            Box::new(self.clone())
        }

        fn chat(
            &mut self,
            _model: &str,
            _messages: &[crate::state::ConversationMessage],
            _tools: &[crate::tools::registry::ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<crate::providers::AssistantReply> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(crate::providers::AssistantReply::text("unexpected"))
        }
    }

    /// A planner that counts its calls and returns a fixed reply, for classifier answers
    /// such as the explicit no-candidate object.
    #[derive(Clone)]
    struct FixedPlanner {
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        reply: String,
    }

    impl FixedPlanner {
        fn responding(reply: &str) -> Self {
            Self {
                calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                reply: reply.to_string(),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl crate::providers::ChatClient for FixedPlanner {
        fn label(&self) -> &str {
            "fixed-planner"
        }

        fn boxed_clone(&self) -> Box<dyn crate::providers::ChatClient> {
            Box::new(self.clone())
        }

        fn chat(
            &mut self,
            _model: &str,
            _messages: &[crate::state::ConversationMessage],
            _tools: &[crate::tools::registry::ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<crate::providers::AssistantReply> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(crate::providers::AssistantReply::text(self.reply.clone()))
        }
    }

    /// `cli-assist@1.1.0` with bytes other than the admitted ones, as a repository pack of
    /// `root`, and the confirmation that holds it: the same selector, another exact-byte hash.
    fn reshaped_python_cli_pack(
        root: &std::path::Path,
    ) -> (
        Config,
        crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
    ) {
        let (mut config, identity) = confirmed_python_cli_pack(&root.join("events.jsonl"));
        let source =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("packs/cli-assist/1.1.0");
        let directory = root.join("workspace/packs/cli-assist/1.1.0");
        std::fs::create_dir_all(&directory).unwrap();
        let mut assist = std::fs::read(source.join("assist.yaml")).unwrap();
        assist.extend_from_slice(b"\n# the same pack, reshaped\n");
        std::fs::write(directory.join("assist.yaml"), &assist).unwrap();
        // A complete pack carries its own pin; without one the loader refuses
        // it, and a dispatch revalidation would be reading a broken pack.
        let hash = crate::planner::pack::exact_byte_hash(Some(&assist), None);
        std::fs::write(directory.join("pack.sha256"), format!("{hash}\n")).unwrap();
        config.workspace_root = root.join("workspace");
        let hash = PackLocator::new(&config.workspace_root)
            .observed_hash(
                crate::planner::pack::catalog::PackSource::Repository,
                "cli-assist",
                "1.1.0",
            )
            .unwrap();
        let mut reshaped = identity.clone();
        let PackSelection::Pinned {
            hash: admitted,
            point,
            ..
        } = &identity.pack
        else {
            panic!("the confirmation pins no pack");
        };
        assert_ne!(&hash, admitted, "the reshaped bytes kept the admitted hash");
        reshaped.pack = PackSelection::Pinned {
            id: "cli-assist".to_string(),
            version: "1.1.0".to_string(),
            hash,
            point: point.clone(),
            source: crate::planner::pack::catalog::PackSource::Repository,
        };
        (config, reshaped)
    }

    /// Issue #1036 B1: under a held `cli-assist@1.1.0` whose bytes are not the admitted
    /// ones, a Gate 1 request naming that same selector resolves to the admitted bytes, so
    /// it is refused, with its reason, before the planner is asked anything. The request is
    /// one the planner would be asked to route.
    #[test]
    fn gate_one_refuses_the_held_selector_with_other_bytes_before_the_planner() {
        crate::cli_pack::tests::own_process::run(
            "tui::repl::tests::gate_one_refuses_the_held_selector_with_other_bytes_before_the_planner",
            || {
                within_held_pack_deadline(|| {
                    let root = tempfile::tempdir().unwrap();
                    let (mut routing, _) =
                        confirmed_python_cli_pack(&root.path().join("events.jsonl"));
                    routing.profile_explicit = false;
                    routing.intent_override = None;
                    let (held_config, held) = reshaped_python_cli_pack(root.path());
                    let request = crate::tui::slash::parse_inline_request(
                        "Create a small tool --pack cli-assist@1.1.0",
                    )
                    .unwrap();
                    // The selector resolves under the repository root, whose
                    // `cli-assist@1.1.0` is the admitted one; the held pack's
                    // bytes are the reshaped ones, so they differ.
                    let repository = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
                    let routing_context = workspace_context(repository);
                    let held_context = workspace_context(repository);
                    // Without a held pack this request goes to the planner.
                    let planner = CountingPlanner {
                        calls: Default::default(),
                    };
                    let unheld = route_gate_one(
                        &routing,
                        &routing_context,
                        &request,
                        &mut planner.clone(),
                        &|| false,
                    );
                    assert_eq!(
                        planner.calls.load(std::sync::atomic::Ordering::SeqCst),
                        1,
                        "the request is not one the planner routes: {unheld:?}"
                    );
                    let planner = CountingPlanner {
                        calls: Default::default(),
                    };
                    with_confirmed_pack(&held_config, &held, || {
                        let refused = route_gate_one(
                            &routing,
                            &held_context,
                            &request,
                            &mut planner.clone(),
                            &|| false,
                        )
                        .unwrap_err();
                        assert_eq!(
                            planner.calls.load(std::sync::atomic::Ordering::SeqCst),
                            0,
                            "the planner was asked before the refusal: {refused}"
                        );
                        assert!(refused.starts_with("Gate 1 request refused: "), "{refused}");
                        assert!(refused.contains("--pack cli-assist@1.1.0"), "{refused}");
                        assert!(
                            refused.contains("does not resolve to the same bytes"),
                            "{refused}"
                        );
                        assert!(refused.contains("without `--pack`"), "{refused}");
                        assert!(!refused.contains("Restart the REPL with `"), "{refused}");
                        // N3: a malformed selector keeps its own error.
                        let malformed = crate::tui::slash::parse_inline_request(
                            "Create a small tool --pack cli-assist",
                        )
                        .unwrap();
                        let refused = route_gate_one(
                            &routing,
                            &held_context,
                            &malformed,
                            &mut planner.clone(),
                            &|| false,
                        )
                        .unwrap_err();
                        assert!(
                            refused.contains("must pin id@MAJOR.MINOR.PATCH"),
                            "{refused}"
                        );
                        assert!(!refused.contains("different pack"), "{refused}");
                        assert_eq!(planner.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
                        Ok(())
                    })
                    .unwrap();
                });
            },
        );
    }

    fn general_repository() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.path().join("src")).unwrap();
        std::fs::write(root.path().join("src/main.rs"), "fn main() {}\n").unwrap();
        root
    }

    fn general_repository_config(root: &std::path::Path, extra: &[&str]) -> Config {
        let cwd = root.to_str().unwrap();
        let mut args = vec!["commandagent", "--cwd", cwd, "--provider", "ollama"];
        args.extend_from_slice(extra);
        let mut config = Config::from_cli(crate::cli::Cli::parse_from(args)).unwrap();
        config.eval_events_path = Some(root.join("events.jsonl"));
        config.state_dir = root.join("state");
        config
    }

    fn openai_compatible_config_without_preset(root: &std::path::Path) -> Config {
        let cwd = root.to_str().unwrap();
        let parsed = crate::provider_cli::parse_from([
            "commandagent",
            "--cwd",
            cwd,
            "--no-preset",
            "--provider",
            "openai-compatible",
            "--model",
            "m",
            "--base-url",
            "http://127.0.0.1:9/v1",
        ])
        .unwrap();
        let mut config =
            Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options).unwrap();
        config.eval_events_path = Some(root.join("events.jsonl"));
        config.state_dir = root.join("state");
        config
    }

    #[test]
    fn declared_repl_route_uses_generic_card_without_classifier_and_shows_p13() {
        for (layout, expected_profile) in [("cli", "python-cli"), ("nextjs", "nextjs")] {
            let root = tempfile::tempdir().unwrap();
            match layout {
                "cli" => {
                    std::fs::create_dir_all(root.path().join("cli")).unwrap();
                    std::fs::write(root.path().join("cli/main.py"), "print('ok')\n").unwrap();
                }
                "nextjs" => {
                    std::fs::create_dir_all(root.path().join("app")).unwrap();
                    std::fs::write(root.path().join("package.json"), "{}").unwrap();
                    std::fs::write(
                        root.path().join("app/page.tsx"),
                        "export default function Page(){return null;}\n",
                    )
                    .unwrap();
                }
                _ => unreachable!(),
            }
            let config = general_repository_config(root.path(), &["--verify-cmd", "cargo test"]);
            assert!(config.field_sources.declared_verify.is_active());
            let context = workspace_context(root.path());
            let request = crate::tui::slash::parse_inline_request("Create a small tool").unwrap();
            let planner = CountingPlanner {
                calls: Default::default(),
            };
            let (proposal, pack, suppressed) = route_gate_one_with_profile(
                &config,
                &context,
                &request,
                &mut planner.clone(),
                &|| false,
            )
            .unwrap();
            assert_eq!(
                planner.calls.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "{layout}: the classifier must not be called"
            );
            assert_eq!(suppressed.as_deref(), Some(expected_profile), "{layout}");
            let selected = proposal.selected.as_ref().expect("generic declared route");
            assert_eq!(selected.profile.as_str(), "generic", "{layout}");
            assert_eq!(pack.selection, PackSelection::None, "{layout}");

            let mut shell = boundary_shell_for(&config);
            let identity = shell
                .begin_gate_one_with_locator_and_recovery_and_declaration(
                    proposal,
                    &request.request,
                    &config.workspace_root,
                    pins(),
                    pack.selection.clone(),
                    crate::tui::boundary_shell::GateOneDeclarationOptions::new(
                        crate::tui::boundary_shell::GateOneOptions {
                            locator: Some(context.locator()),
                            recovery_plan_auto_runs: 0,
                        },
                        config.field_sources.declared_verify.commands.clone(),
                        suppressed.clone().unwrap_or_default(),
                    ),
                )
                .unwrap()
                .clone();
            assert_eq!(identity.profile, "generic");
            assert_eq!(identity.declared_verify, vec!["cargo test".to_string()]);
            assert_eq!(identity.profile_inference_suppressed, expected_profile);

            for locale in [GateOneLocale::En, GateOneLocale::Ja] {
                let card =
                    crate::tui::boundary_shell::presentation::render_gate_one_for_events_with_locale(
                        &identity,
                        context.locator(),
                        config.eval_events_path.as_deref(),
                        locale,
                    )
                    .unwrap();
                let (profile_check_text, full_meaning_text) = match locale {
                    GateOneLocale::En => (
                        "that profile's checks are not run",
                        "the declared command passed on the final tree",
                    ),
                    GateOneLocale::Ja => (
                        "このプロファイルのチェックは実行されません",
                        "宣言したコマンドが最終ツリーで合格していること",
                    ),
                };
                assert!(card.contains("cargo test"), "{layout} {card}");
                assert!(card.contains(profile_check_text), "{layout} {card}");
                assert!(card.contains(full_meaning_text), "{layout} {card}");
                if locale == GateOneLocale::Ja {
                    assert!(
                        !card.contains("that profile's checks are not run"),
                        "{layout} {card}"
                    );
                }
                let compact = crate::tui::boundary_shell::compact_presentation::render_gate_one_compact_with_locale(
                    &identity,
                    context.locator(),
                    config.eval_events_path.as_deref(),
                    locale,
                )
                .unwrap();
                assert!(compact.contains("cargo test"), "{layout} {compact}");
                assert!(compact.contains(expected_profile), "{layout} {compact}");
                assert!(compact.contains(profile_check_text), "{layout} {compact}");
            }
            let fix_request =
                crate::tui::slash::parse_inline_request("Fix the failing tool").unwrap();
            let planner = CountingPlanner {
                calls: Default::default(),
            };
            let refused = route_gate_one_with_profile(
                &config,
                &context,
                &fix_request,
                &mut planner.clone(),
                &|| false,
            )
            .unwrap_err();
            assert!(refused.contains("create route"), "{layout} {refused}");
            assert!(refused.contains("--prompt"), "{layout} {refused}");
            assert_eq!(
                planner.calls.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "{layout}: refusal must happen before the classifier"
            );
        }
    }

    #[test]
    fn general_repository_ambiguous_requests_with_no_candidate_answer_get_generic() {
        let root = general_repository();
        let config = general_repository_config(root.path(), &[]);
        assert!(!config.profile_explicit);
        let context = workspace_context(root.path());
        for (request_text, expected_intent) in [
            ("Add unit tests for src/main.rs", IntentId::Create),
            ("Create a README", IntentId::Create),
            ("Fix the panic in src/main.rs", IntentId::Fix),
            ("Investigate why cargo test fails", IntentId::Investigate),
        ] {
            let request = crate::tui::slash::parse_inline_request(request_text).unwrap();
            let planner = FixedPlanner::responding(r#"{"none": true}"#);
            let (proposal, pack) =
                route_gate_one(&config, &context, &request, &mut planner.clone(), &|| false)
                    .unwrap();
            assert_eq!(planner.calls(), 1, "{request_text}");
            assert_eq!(
                proposal.classifier.parse_reason,
                crate::tui::boundary_shell::ambiguity::PARSE_REASON_CLASSIFIER_NO_CANDIDATE,
                "{request_text}"
            );
            let selected = proposal.selected.expect("generic fallback route");
            assert_eq!(selected.profile, ProfileId::Generic, "{request_text}");
            assert_eq!(selected.intent, expected_intent, "{request_text}");
            assert_eq!(
                selected.contract_ref,
                crate::tui::boundary_shell::generic_route::GENERIC_UNMEASURED_CONTRACT_REF
            );
            assert_eq!(pack.selection, PackSelection::None);
        }
    }

    #[test]
    fn general_repository_ambiguous_requests_call_the_classifier_and_stop() {
        let root = general_repository();
        let config = general_repository_config(root.path(), &[]);
        assert!(!config.profile_explicit);
        let context = workspace_context(root.path());
        for request_text in [
            "Add unit tests for src/main.rs",
            "Create a README",
            "Fix the panic in src/main.rs",
            "Investigate why cargo test fails",
        ] {
            let request = crate::tui::slash::parse_inline_request(request_text).unwrap();
            let planner = CountingPlanner {
                calls: Default::default(),
            };
            let refused =
                route_gate_one(&config, &context, &request, &mut planner.clone(), &|| false)
                    .expect_err("invalid classifier output is a structured refusal");
            assert_eq!(
                planner.calls.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "{request_text}"
            );
            assert!(
                refused.contains("Route remains typed unknown"),
                "{request_text}: {refused}"
            );
            assert!(
                refused.contains("invalid shape") || refused.contains("形が不正"),
                "{request_text}: {refused}"
            );
            assert!(
                refused.contains("Choices:") || refused.contains("選択肢:"),
                "{request_text}: {refused}"
            );
            assert!(
                refused.contains("Next step:") || refused.contains("次の手順:"),
                "{request_text}: {refused}"
            );
        }
    }

    #[test]
    fn unknown_route_in_general_repository_falls_back_to_generic() {
        let root = general_repository();
        let config = general_repository_config(root.path(), &[]);
        assert!(!config.profile_explicit);
        let context = workspace_context(root.path());
        let request =
            crate::tui::slash::parse_inline_request("Fix the pipe failure in this script").unwrap();
        let planner = CountingPlanner {
            calls: Default::default(),
        };
        let (proposal, pack) =
            route_gate_one(&config, &context, &request, &mut planner.clone(), &|| false).unwrap();
        assert_eq!(planner.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        let selected = proposal.selected.expect("generic fallback route");
        assert_eq!(selected.profile, ProfileId::Generic);
        assert_eq!(selected.intent, IntentId::Fix);
        assert_eq!(
            selected.contract_ref,
            crate::tui::boundary_shell::generic_route::GENERIC_UNMEASURED_CONTRACT_REF
        );
        assert_eq!(pack.selection, PackSelection::None);
    }

    #[test]
    fn explicit_non_generic_profile_does_not_fall_back_to_generic() {
        let root = general_repository();
        let config = general_repository_config(root.path(), &["--profile", "python-cli"]);
        assert!(config.profile_explicit);
        let context = workspace_context(root.path());

        // Unsupported pair refuses only with explicit --profile, before the model.
        let planner = CountingPlanner {
            calls: Default::default(),
        };
        let fix = crate::tui::slash::parse_inline_request("Fix the panic in src/main.rs").unwrap();
        let refused =
            route_gate_one(&config, &context, &fix, &mut planner.clone(), &|| false).unwrap_err();
        assert_eq!(planner.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(
            refused.contains("pair") || refused.contains("ルート"),
            "{refused}"
        );
        assert!(refused.contains("python-cli"), "{refused}");

        // Settled profile+intent with no family word reaches Gate 1 unmeasured, without model.
        let planner = CountingPlanner {
            calls: Default::default(),
        };
        let create = crate::tui::slash::parse_inline_request("Create a CLI tool").unwrap();
        let (proposal, _) =
            route_gate_one(&config, &context, &create, &mut planner.clone(), &|| false).unwrap();
        assert_eq!(planner.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        let selected = proposal.selected.expect("unmeasured route");
        assert_eq!(selected.profile, ProfileId::PythonCli);
        assert_eq!(selected.family, TaskFamilyId::Unknown);

        // Unsettled intent refuses safely; explicit profile is never switched.
        let request =
            crate::tui::slash::parse_inline_request("Add unit tests for src/main.rs").unwrap();
        let planner = FixedPlanner::responding(r#"{"none": true}"#);
        let refused = route_gate_one(&config, &context, &request, &mut planner.clone(), &|| false)
            .unwrap_err();
        assert_eq!(planner.calls(), 1);
        assert!(refused.contains("Route remains typed unknown"), "{refused}");
        assert!(!refused.contains("generic ×"), "{refused}");
    }

    #[test]
    fn generic_repl_refuses_pack_and_directive_continuations() {
        let root = general_repository();
        let config = general_repository_config(root.path(), &[]);
        let context = workspace_context(root.path());
        let request =
            crate::tui::slash::parse_inline_request("Create a pipe failure report").unwrap();
        let planner = CountingPlanner {
            calls: Default::default(),
        };
        let (proposal, pack) =
            route_gate_one(&config, &context, &request, &mut planner.clone(), &|| false).unwrap();
        let mut shell = boundary_shell_for(&config);
        let identity = shell
            .begin_gate_one_with_locator_and_recovery(
                proposal,
                &request.request,
                &config.workspace_root,
                pins(),
                pack.selection.clone(),
                crate::tui::boundary_shell::GateOneOptions {
                    locator: Some(context.locator()),
                    recovery_plan_auto_runs: 0,
                },
            )
            .unwrap()
            .clone();
        assert_eq!(
            generic_pack_refusal(&identity),
            Some(crate::tui::boundary_shell::generic_route::GENERIC_PACK_UNAVAILABLE_MESSAGE)
        );
        let mut other = identity.clone();
        other.profile = "python-cli".to_string();
        assert_eq!(generic_pack_refusal(&other), None);

        let error =
            begin_directive_for(&mut shell, Some(&identity), &config, "repair", "run-001", 1)
                .unwrap_err();
        assert_eq!(
            error,
            crate::tui::boundary_shell::generic_route::GENERIC_DIRECTIVE_OUT_OF_SCOPE
        );
        let error =
            confirm_directive_for(&mut shell, &identity, &config, "sha256:fixture").unwrap_err();
        assert_eq!(
            error,
            crate::tui::boundary_shell::generic_route::GENERIC_CONFIRM_DIRECTIVE_OUT_OF_SCOPE
        );
    }

    #[test]
    fn generic_terminal_rendering_distinguishes_completion_from_failure() {
        for (command_succeeded, event, expected_complete) in [
            (
                true,
                serde_json::json!({
                    "event": "tui_command_stop",
                    "effective_profile": "generic",
                    "status": "completed",
                    "ok": true,
                    "assurance_level": "static",
                    "final_acceptance_status": "full_success",
                }),
                true,
            ),
            (
                false,
                serde_json::json!({
                    "event": "tui_command_stop",
                    "effective_profile": "generic",
                    "status": "failed",
                    "ok": false,
                    "assurance_level": "failed",
                    "final_acceptance_status": "failed",
                    "stop_reason": "boom",
                }),
                false,
            ),
        ] {
            let root = general_repository();
            let config = general_repository_config(root.path(), &[]);
            let context = workspace_context(root.path());
            let request =
                crate::tui::slash::parse_inline_request("Create a pipe failure report").unwrap();
            let planner = CountingPlanner {
                calls: Default::default(),
            };
            let (proposal, pack) =
                route_gate_one(&config, &context, &request, &mut planner.clone(), &|| false)
                    .unwrap();
            let mut shell = boundary_shell_for(&config);
            let identity = shell
                .begin_gate_one_with_locator_and_recovery(
                    proposal,
                    &request.request,
                    &config.workspace_root,
                    pins(),
                    pack.selection.clone(),
                    crate::tui::boundary_shell::GateOneOptions {
                        locator: Some(context.locator()),
                        recovery_plan_auto_runs: 0,
                    },
                )
                .unwrap()
                .clone();
            let card_hash = match shell.state() {
                crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation {
                    card_hash,
                    ..
                } => card_hash.clone(),
                state => panic!("unexpected state: {state:?}"),
            };
            shell.confirm(&card_hash).unwrap();
            shell
                .dispatch(|_| {
                    Ok(if command_succeeded {
                        "done".to_string()
                    } else {
                        "failed".to_string()
                    })
                })
                .unwrap();
            let events = config.eval_events_path.clone().unwrap();
            std::fs::write(&events, format!("{event}\n")).unwrap();
            let (generated, unmeasured_complete) =
                crate::tui::boundary_shell::sheet::generate_with_outcome(
                    &identity,
                    Some(&events),
                    command_succeeded,
                )
                .unwrap();
            assert_eq!(unmeasured_complete, expected_complete);
            let sheet_path = crate::tui::boundary_shell::sheet::persist_for_events(
                &config.state_dir,
                &identity,
                &generated,
                Some(&events),
            )
            .unwrap();
            let terminal = shell
                .present_terminal_with_unmeasured_complete(
                    generated.markdown,
                    generated.full,
                    generated.section5,
                    unmeasured_complete,
                )
                .unwrap();
            let rendered = render_terminal(&identity, terminal, &context, false).unwrap();
            if expected_complete {
                assert!(
                    rendered.contains(
                        crate::tui::boundary_shell::generic_route::GENERIC_UNMEASURED_TERMINAL_NOTICE
                    ),
                    "{rendered}"
                );
                assert!(!rendered.contains("# Gate 4 — Failure"), "{rendered}");
            } else {
                assert!(
                    rendered.contains("# Gate 4 — Failure and next action"),
                    "{rendered}"
                );
                assert!(!rendered.contains(
                    crate::tui::boundary_shell::generic_route::GENERIC_UNMEASURED_TERMINAL_NOTICE
                ));
            }
            let display = present_and_record_terminal_for_test(
                &config,
                &identity,
                terminal,
                &context,
                &sheet_path,
            )
            .unwrap();
            if expected_complete {
                assert!(
                    display.contains(
                        crate::tui::boundary_shell::generic_route::GENERIC_UNMEASURED_TERMINAL_NOTICE
                    ),
                    "{display}"
                );
            } else {
                assert!(
                    display.contains("# Gate 4 — Failure and next action"),
                    "{display}"
                );
            }
        }
    }

    /// Issue #1036 B1: a Gate 4 `/pack` naming the held selector with other bytes makes no
    /// pack-change card.
    #[test]
    fn gate_four_refuses_the_held_selector_with_other_bytes() {
        crate::cli_pack::tests::own_process::run(
            "tui::repl::tests::gate_four_refuses_the_held_selector_with_other_bytes",
            || {
                within_held_pack_deadline(|| {
                    let root = tempfile::tempdir().unwrap();
                    let shell_root = tempfile::tempdir().unwrap();
                    let (held_config, held) = reshaped_python_cli_pack(root.path());
                    // The selector resolves under the repository root, whose
                    // `cli-assist@1.1.0` is the admitted one, not the reshaped
                    // bytes the REPL holds.
                    let context =
                        workspace_context(std::path::Path::new(env!("CARGO_MANIFEST_DIR")));
                    with_confirmed_pack(&held_config, &held, || {
                        let (mut shell, failed) = failed_shell(shell_root.path());
                        let refused = begin_gate_four_pack_change(
                            &mut shell,
                            &failed,
                            &held_config,
                            "cli-assist@1.1.0",
                            &context,
                        )
                        .unwrap_err()
                        .to_string();
                        assert!(
                            refused.contains("does not resolve to the same bytes"),
                            "{refused}"
                        );
                        assert!(refused.contains("without `--pack`"), "{refused}");
                        let events =
                            std::fs::read_to_string(shell_root.path().join("events.jsonl"))
                                .unwrap_or_default();
                        assert!(!events.contains("\"action\":\"pack_change\""), "{events}");
                        // N3: a malformed selector keeps its own error.
                        let refused = begin_gate_four_pack_change(
                            &mut shell,
                            &failed,
                            &held_config,
                            "cli-assist",
                            &context,
                        )
                        .unwrap_err()
                        .to_string();
                        assert!(
                            refused.contains("must pin id@MAJOR.MINOR.PATCH"),
                            "{refused}"
                        );
                        Ok(())
                    })
                    .unwrap();
                });
            },
        );
    }

    /// Issue #1036 B2: a confirmed card whose pack a REPL holding another `--pack` cannot
    /// dispatch is refused at `/confirm` and `/confirm-directive`, and what the REPL shows
    /// names the held pack, the card's pack, and what to do. Nothing is confirmed.
    #[test]
    fn confirmation_shows_why_a_card_for_another_pack_is_not_dispatched() {
        crate::cli_pack::tests::own_process::run(
            "tui::repl::tests::confirmation_shows_why_a_card_for_another_pack_is_not_dispatched",
            || {
                within_held_pack_deadline(|| {
                    let root = tempfile::tempdir().unwrap();
                    let shell_root = tempfile::tempdir().unwrap();
                    let (config, identity) =
                        confirmed_python_cli_pack(&root.path().join("events.jsonl"));
                    let other = other_python_cli_pack(&identity);
                    with_confirmed_pack(&config, &identity, || {
                        let mut shell = crate::tui::boundary_shell::BoundaryShell::new(
                            shell_root.path().join("confirmations"),
                            Some(shell_root.path().join("events.jsonl")),
                        );
                        let card = shell
                            .begin_gate_one(
                                python_cli_proposal(),
                                "Python CLI filter",
                                shell_root.path(),
                                pins_for(&config),
                                other.pack.clone(),
                            )
                            .unwrap()
                            .card_hash()
                            .unwrap();
                        let context_for_confirm =
                            workspace_context(&config.workspace_root);
                        let shown = confirm_gate_one(
                            &mut shell,
                            &config,
                            &context_for_confirm,
                            None,
                            &card,
                        )
                        .unwrap_err();
                        assert!(shown.starts_with("Confirmation refused: "), "{shown}");
                        assert!(shown.contains("--pack cli-assist@1.1.0"), "{shown}");
                        assert!(shown.contains("`cli-assist@1.0.0`"), "{shown}");
                        assert!(shown.contains("without `--pack`"), "{shown}");
                        assert!(
                            matches!(
                                shell.state(),
                                crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation { .. }
                            ),
                            "the card was confirmed"
                        );
                        let events = std::fs::read_to_string(shell_root.path().join("events.jsonl"))
                            .unwrap_or_default();
                        assert!(!events.contains("\"event\":\"route_confirmed\""), "{events}");

                        let shown = confirm_directive_for(
                            &mut shell,
                            &other,
                            &config,
                            &"0".repeat(64),
                        )
                        .unwrap_err();
                        assert!(shown.starts_with("Directive confirmation refused: "), "{shown}");
                        assert!(shown.contains("--pack cli-assist@1.1.0"), "{shown}");
                        assert!(shown.contains("`cli-assist@1.0.0`"), "{shown}");
                        assert!(shown.contains("without `--pack`"), "{shown}");
                        Ok(())
                    })
                    .unwrap();
                });
            },
        );
    }

    /// The failed run of a confirmed card for `pack`, taken to its Gate 4 in `shell`, as a
    /// restored or finished run is: the identity it ran.
    fn fail_at_gate_four(
        shell: &mut crate::tui::boundary_shell::BoundaryShell,
        config: &Config,
        pack: PackSelection,
    ) -> crate::tui::boundary_shell::confirmation::ConfirmationIdentity {
        let card = shell
            .begin_gate_one(
                python_cli_proposal(),
                "Python CLI filter",
                &config.workspace_root,
                pins_for(config),
                pack,
            )
            .unwrap()
            .card_hash()
            .unwrap();
        let ran = shell.confirm(&card).unwrap().identity().clone();
        finish_failed(shell, config);
        ran
    }

    /// Ends the dispatched run in `shell` as failed, at its Gate 4.
    fn finish_failed(shell: &mut crate::tui::boundary_shell::BoundaryShell, config: &Config) {
        shell.dispatch(|_| Ok("failed".to_string())).unwrap();
        crate::eval_events::emit(
            config.eval_events_path.as_deref(),
            serde_json::json!({
                "event": "tui_command_stop",
                "profile": "python-cli",
                "status": "failed",
                "ok": false,
                "stop_reason": "failed",
            }),
        );
        shell
            .present_terminal(
                "# sheet\n\n## 5. Stop reason\nfailed".to_string(),
                false,
                Some("failed".to_string()),
            )
            .unwrap();
    }

    /// A REPL configuration whose state directory and event stream are its own.
    fn held_pack_session(
        root: &std::path::Path,
    ) -> (
        Config,
        crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
    ) {
        let events = root.join("run-1036").join("events.jsonl");
        std::fs::create_dir_all(events.parent().unwrap()).unwrap();
        let (mut config, identity) = confirmed_python_cli_pack(&events);
        config.state_dir = root.join("state");
        (config, identity)
    }

    fn count_entries(directory: &std::path::Path) -> usize {
        std::fs::read_dir(directory).map_or(0, |entries| entries.count())
    }

    /// Issue #1036 D2: a REPL holding `cli-assist@1.1.0` restores a failed run of
    /// `cli-assist@1.0.0`. `/directive` for that run is refused, with its reason, before a
    /// proposal, its artifact, or its session round exists, and the shell stays at Gate 4,
    /// where `/pack cli-assist@1.1.0` makes a pack-change card.
    #[test]
    fn a_directive_for_another_pack_run_is_refused_before_it_is_proposed() {
        crate::cli_pack::tests::own_process::run(
            "tui::repl::tests::a_directive_for_another_pack_run_is_refused_before_it_is_proposed",
            || {
                within_held_pack_deadline(|| {
                    let root = tempfile::tempdir().unwrap();
                    let (config, identity) = held_pack_session(root.path());
                    let other = other_python_cli_pack(&identity);
                    with_confirmed_pack(&config, &identity, || {
                        let mut shell = boundary_shell_for(&config);
                        let ran = fail_at_gate_four(&mut shell, &config, other.pack.clone());
                        let target = boundary_run_id(config.eval_events_path.as_deref()).unwrap();
                        let round = shell.next_directive_round(&target).unwrap();
                        let artifacts = config.state_dir.join("boundary-directives");
                        let sessions = config.state_dir.join("boundary-sessions");
                        let before = (count_entries(&artifacts), count_entries(&sessions));

                        let refused = begin_directive_for(
                            &mut shell,
                            Some(&ran),
                            &config,
                            "retry",
                            &target,
                            round,
                        )
                        .map(|directive| directive.hash().to_string())
                        .unwrap_err();
                        assert!(refused.starts_with("Directive refused: "), "{refused}");
                        assert!(refused.contains("--pack cli-assist@1.1.0"), "{refused}");
                        assert!(refused.contains("`cli-assist@1.0.0`"), "{refused}");
                        assert!(refused.contains("without `--pack`"), "{refused}");
                        assert_eq!(
                            (count_entries(&artifacts), count_entries(&sessions)),
                            before,
                            "the refused directive left an artifact or a session round"
                        );
                        assert_eq!(shell.next_directive_round(&target).unwrap(), round);
                        assert!(
                            matches!(
                                shell.state(),
                                crate::tui::boundary_shell::BoundaryState::FailureReady(_)
                            ),
                            "{:?}",
                            shell.state()
                        );
                        let (changed, _directory) = begin_gate_four_pack_change(
                            &mut shell,
                            &ran,
                            &config,
                            "cli-assist@1.1.0",
                            &workspace_context(&config.workspace_root),
                        )
                        .unwrap();
                        assert!(matches!(
                            &changed.pack,
                            PackSelection::Pinned { id, version, .. }
                                if id == "cli-assist" && version == "1.1.0"
                        ));
                        Ok(())
                    })
                    .unwrap();
                });
            },
        );
    }

    /// Issue #1036 D2-1: while the `/pack cli-assist@1.1.0` card awaits confirmation, a
    /// `/confirm-directive` with a stale hash for the restored `cli-assist@1.0.0` run is
    /// refused and changes nothing, and `/confirm` of the card still goes through.
    #[test]
    fn an_unrelated_directive_confirmation_keeps_the_pack_change_card() {
        crate::cli_pack::tests::own_process::run(
            "tui::repl::tests::an_unrelated_directive_confirmation_keeps_the_pack_change_card",
            || {
                within_held_pack_deadline(|| {
                    let root = tempfile::tempdir().unwrap();
                    let (config, identity) = held_pack_session(root.path());
                    let other = other_python_cli_pack(&identity);
                    with_confirmed_pack(&config, &identity, || {
                        let mut shell = boundary_shell_for(&config);
                        let ran = fail_at_gate_four(&mut shell, &config, other.pack.clone());
                        let card = begin_gate_four_pack_change(
                            &mut shell,
                            &ran,
                            &config,
                            "cli-assist@1.1.0",
                            &workspace_context(&config.workspace_root),
                        )
                        .unwrap()
                        .0
                        .card_hash()
                        .unwrap();
                        let awaiting = format!("{:?}", shell.state());

                        let refused = confirm_directive_for(
                            &mut shell,
                            &ran,
                            &config,
                            &format!("sha256:{}", "0".repeat(64)),
                        )
                        .unwrap_err();
                        assert!(
                            refused.starts_with("Directive confirmation refused: "),
                            "{refused}"
                        );
                        assert!(refused.contains("`cli-assist@1.0.0`"), "{refused}");
                        assert_eq!(format!("{:?}", shell.state()), awaiting);
                        let confirmed = confirm_gate_one(
                            &mut shell,
                            &config,
                            &workspace_context(&config.workspace_root),
                            None,
                            &card,
                        )
                        .unwrap();
                        assert!(matches!(
                            &confirmed.pack,
                            PackSelection::Pinned { id, version, .. }
                                if id == "cli-assist" && version == "1.1.0"
                        ));
                        Ok(())
                    })
                    .unwrap();
                });
            },
        );
    }

    /// Issue #1036 D2-3: a directive refused for the held pack is not history. After the
    /// REPL goes on to a run of the held pack and proposes a directive for it, the history a
    /// later round of that lineage is given holds that directive and not the refused one.
    #[test]
    fn a_refused_directive_never_reaches_a_later_round_history() {
        crate::cli_pack::tests::own_process::run(
            "tui::repl::tests::a_refused_directive_never_reaches_a_later_round_history",
            || {
                within_held_pack_deadline(|| {
                    let root = tempfile::tempdir().unwrap();
                    let (config, identity) = held_pack_session(root.path());
                    let other = other_python_cli_pack(&identity);
                    with_confirmed_pack(&config, &identity, || {
                        let mut shell = boundary_shell_for(&config);
                        let ran = fail_at_gate_four(&mut shell, &config, other.pack.clone());
                        let target = boundary_run_id(config.eval_events_path.as_deref()).unwrap();
                        let round = shell.next_directive_round(&target).unwrap();
                        let _ = begin_directive_for(
                            &mut shell,
                            Some(&ran),
                            &config,
                            "REFUSED use the 1.0.0 rules",
                            &target,
                            round,
                        )
                        .map(|directive| directive.hash().to_string());

                        // The REPL goes on: a run of the held pack, failed at its Gate 4.
                        let mut shell = boundary_shell_for(&config);
                        let ran = fail_at_gate_four(&mut shell, &config, other.pack.clone());
                        let card = begin_gate_four_pack_change(
                            &mut shell,
                            &ran,
                            &config,
                            "cli-assist@1.1.0",
                            &workspace_context(&config.workspace_root),
                        )
                        .unwrap()
                        .0
                        .card_hash()
                        .unwrap();
                        let held_run = confirm_gate_one(
                            &mut shell,
                            &config,
                            &workspace_context(&config.workspace_root),
                            None,
                            &card,
                        )
                        .unwrap();
                        finish_failed(&mut shell, &config);
                        let round = shell.next_directive_round(&target).unwrap();
                        begin_directive_for(
                            &mut shell,
                            Some(&held_run),
                            &config,
                            "LEGIT keep the held rules",
                            &target,
                            round,
                        )
                        .unwrap();

                        // What the next round of the lineage is given.
                        let sessions = config.state_dir.join("boundary-sessions");
                        let events = config.eval_events_path.clone().unwrap();
                        let recorded =
                            crate::tui::boundary_shell::directive_session::load_for_target(
                                &sessions, &target,
                            )
                            .unwrap();
                        for prior in &recorded.session().rounds {
                            crate::tui::boundary_shell::directive_session::record_latest_result(
                                &sessions,
                                &target,
                                prior.round,
                                &events,
                                None,
                            )
                            .unwrap();
                        }
                        let session =
                            crate::tui::boundary_shell::directive_session::load_for_target(
                                &sessions, &target,
                            )
                            .unwrap();
                        let next = session.session().rounds.len() as u32 + 1;
                        let history = crate::tui::boundary_shell::directive_session::render_history(
                            session.session(),
                            next,
                            crate::tui::boundary_shell::directive_session::MAX_HISTORY_RENDERED_BYTES,
                        )
                        .unwrap();
                        assert!(history.contains("LEGIT keep the held rules"), "{history}");
                        assert!(!history.contains("REFUSED"), "{history}");
                        Ok(())
                    })
                    .unwrap();
                });
            },
        );
    }

    /// Issue #1036 N1: Gate 1 resolves a `--pack` selector against the admitted catalog
    /// before routing (`refused_gate_one_pack`), and that gives what `pack_catalog::select`
    /// gives only while one id@version has one hash in the catalog. A row that breaks this
    /// fails here: review that lookup before adding it.
    #[test]
    fn gate_one_pack_lookup_matches_select_only_while_each_id_at_version_has_one_hash() {
        let mut hashes =
            std::collections::BTreeMap::<String, std::collections::BTreeSet<&str>>::new();
        for pack in crate::planner::pack::catalog::admitted_packs() {
            hashes
                .entry(format!("{}@{}", pack.id, pack.version))
                .or_default()
                .insert(pack.hash);
        }
        for (selector, found) in &hashes {
            assert_eq!(
                found.len(),
                1,
                "the admitted catalog gives `{selector}` {} hashes; Gate 1 resolves a held-pack selector before routing and no longer matches pack_catalog::select",
                found.len()
            );
        }
        for pack in crate::planner::pack::catalog::admitted_packs() {
            let selector = format!("{}@{}", pack.id, pack.version);
            let selected = crate::tui::boundary_shell::pack_catalog::select(
                pack.profile,
                pack.intent,
                &selector,
            )
            .unwrap();
            assert!(
                matches!(&selected, PackSelection::Pinned { hash, .. } if hash == pack.hash),
                "{selector}: {selected:?}"
            );
        }
    }

    /// Issue #1036 N1: a held pack the admitted catalog does not list cannot be selected at
    /// Gate 1 in this REPL or after a restart, so the refusal does not offer a restart.
    #[test]
    fn a_held_selector_without_an_admitted_pack_is_not_offered_a_restart() {
        let held = crate::cli_pack::HeldPack {
            id: "local-assist".to_string(),
            version: "1.0.0".to_string(),
            hash: "sha256:local".to_string(),
        };
        let refused = held_pack_conflict(&held, "local-assist", "1.0.0", None);
        assert!(refused.contains("--pack local-assist@1.0.0"), "{refused}");
        assert!(refused.contains("is not an admitted pack"), "{refused}");
        assert!(!refused.contains("Restart the REPL"), "{refused}");
    }

    fn python_cli_route() -> crate::tui::boundary_shell::route::RouteCandidate {
        python_cli_proposal().selected.unwrap()
    }

    /// A schema-valid `cli-assist`-style pack under `root/<id>/<version>`, with
    /// `marker` in its bytes, pinned. Returns its exact-byte hash.
    fn pinned_pack(root: &std::path::Path, id: &str, marker: &str) -> String {
        pack_selection::tests::write_pack(
            root,
            id,
            "1.0.0",
            &pack_selection::tests::assist(id, "1.0.0", marker),
        )
    }

    /// Issue #1057: a pack that exists only under `--extension-root` is held by
    /// `--pack`; the Gate 1 card shows it with its source and hash, and the
    /// dispatch injects that same source and hash, not admitted bytes.
    #[test]
    fn a_held_extension_pack_shows_and_dispatches_from_the_extension_root() {
        crate::cli_pack::tests::own_process::run(
            "tui::repl::tests::a_held_extension_pack_shows_and_dispatches_from_the_extension_root",
            || {
                within_held_pack_deadline(|| {
                    let temp = tempfile::tempdir().unwrap();
                    let workspace = temp.path().join("workspace");
                    let extension = temp.path().join("extension");
                    std::fs::create_dir_all(&workspace).unwrap();
                    let hash = pinned_pack(&extension, "canary-pack", "held-extension");

                    let mut config = Config::from_cli(crate::cli::Cli::parse_from([
                        "commandagent",
                        "--cwd",
                        workspace.to_str().unwrap(),
                        "--profile",
                        "python-cli",
                        "--intent",
                        "create",
                    ]))
                    .unwrap();
                    config.eval_events_path = Some(temp.path().join("events.jsonl"));
                    config.state_dir = temp.path().join("state");

                    let startup = crate::cli_pack::ResolvedPack {
                        id: "canary-pack".to_string(),
                        version: "1.0.0".to_string(),
                        hash: hash.clone(),
                        source: crate::cli_pack::SelectionSource::ExtensionRoot,
                        directory: extension.join("canary-pack/1.0.0"),
                        declared: None,
                    };
                    let context = pack_selection::ReplPackContext::with_startup(
                        workspace.clone(),
                        Some(extension.clone()),
                        Some(startup.clone()),
                    );

                    let card = gate_one_pack(&context, Some(&python_cli_route()), None).unwrap();
                    let rendered = crate::tui::boundary_shell::presentation::render_gate_one(
                        &boundary_identity(&config, card.selection.clone(), context.locator()),
                        context.locator(),
                    )
                    .unwrap();
                    assert!(rendered.contains("canary-pack@1.0.0"), "{rendered}");
                    assert!(rendered.contains(&hash), "{rendered}");
                    assert!(
                        rendered.contains("検証パックの供給元: ローカル"),
                        "a local pack must not read as admitted: {rendered}"
                    );

                    let mut shell = boundary_shell_for(&config);
                    shell
                        .begin_gate_one_with_locator_and_recovery(
                            python_cli_proposal(),
                            "Python CLI filter",
                            &config.workspace_root,
                            pins(),
                            card.selection.clone(),
                            crate::tui::boundary_shell::GateOneOptions {
                                locator: Some(context.locator()),
                                recovery_plan_auto_runs: 0,
                            },
                        )
                        .unwrap();
                    let card_hash = match shell.state() {
                        crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation {
                            card_hash,
                            ..
                        } => card_hash.clone(),
                        state => panic!("unexpected state: {state:?}"),
                    };
                    shell.confirm(&card_hash).unwrap();
                    // The production entry installs the pack's environment under
                    // its own guard; this test never touches it directly.
                    let ran = shell
                        .dispatch(|identity| {
                            with_confirmed_pack_in(&context, &config, identity, || Ok(()))
                                .map(|()| "ran".to_string())
                        })
                        .unwrap();
                    assert_eq!(ran, "ran");

                    let events =
                        std::fs::read_to_string(config.eval_events_path.as_ref().unwrap()).unwrap();
                    assert!(
                        events.contains("\"pack_source\":\"local\""),
                        "the dispatch did not inject the local pack: {events}"
                    );
                    assert!(
                        events.contains(&format!("\"pack_hash\":\"{hash}\"")),
                        "{events}"
                    );
                    assert!(
                        !events.contains("\"pack_source\":\"admitted\""),
                        "the local pack was treated as admitted: {events}"
                    );
                    // The refusals and the events never quote the pack bytes.
                    assert!(!events.contains("held-extension"), "{events}");
                    // The second measurement point: the same context against a
                    // startup pack whose bytes changed is refused, not dispatched.
                    std::fs::write(
                        extension.join("canary-pack/1.0.0/assist.yaml"),
                        pack_selection::tests::assist("canary-pack", "1.0.0", "changed"),
                    )
                    .unwrap();
                    let refused = context.startup_refusal().unwrap();
                    assert!(refused.contains("--pack canary-pack@1.0.0"), "{refused}");
                    assert!(!refused.contains("changed"), "{refused}");
                });
            },
        );
    }

    /// A `--pack` that holds an admitted repository pack still revalidates: the
    /// same bytes resolve from the repository root as admitted, and a source
    /// that merely names the same root must not refuse them.
    #[test]
    fn a_held_admitted_repository_pack_revalidates_without_a_false_refusal() {
        let repository = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let hash = crate::planner::pack::catalog::admitted_packs()
            .iter()
            .find(|pack| pack.id == "cli-assist" && pack.version == "1.1.0")
            .unwrap()
            .hash
            .to_string();
        let startup = crate::cli_pack::ResolvedPack {
            id: "cli-assist".to_string(),
            version: "1.1.0".to_string(),
            hash,
            source: crate::cli_pack::SelectionSource::Repository,
            directory: repository.join("packs/cli-assist/1.1.0"),
            declared: None,
        };
        let context = pack_selection::ReplPackContext::with_startup(
            repository.to_path_buf(),
            None,
            Some(startup),
        );
        assert_eq!(context.startup_refusal(), None);
        let (_, selection) = context.startup_selection().unwrap().unwrap();
        assert!(matches!(
            selection,
            PackSelection::Pinned {
                source: crate::planner::pack::catalog::PackSource::Admitted,
                ..
            }
        ));
    }

    /// Issue #1057: after a card is confirmed, changing the frozen pack's bytes
    /// makes dispatch refuse it, and it never falls back to another root's pack.
    /// Nothing is injected, and the refusal does not quote the pack's contents.
    #[test]
    fn a_confirmed_pack_changed_before_dispatch_is_refused_without_falling_back() {
        use crate::tui::boundary_shell::confirmation::PackSelection;

        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let extension = temp.path().join("extension");
        let hash = pinned_pack(&extension, "canary-pack", "confirmed-a");
        pinned_pack(&workspace.join("packs"), "canary-pack", "workspace-other");
        let mut config = Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            workspace.to_str().unwrap(),
            "--profile",
            "python-cli",
            "--intent",
            "create",
        ]))
        .unwrap();
        config.eval_events_path = Some(temp.path().join("events.jsonl"));
        let context =
            pack_selection::ReplPackContext::new(workspace.clone(), Some(extension.clone()));

        let mut identity = boundary_identity(&config, PackSelection::None, context.locator());
        let selection = context
            .select("python-cli", "create", "canary-pack@1.0.0")
            .unwrap();
        identity.pack = selection;
        assert!(matches!(
            &identity.pack,
            PackSelection::Pinned { hash: h, source, .. }
                if h == &hash && *source == crate::planner::pack::catalog::PackSource::Local
        ));

        // The card changed after it was confirmed: the same selector, other
        // bytes under the extension root.
        std::fs::write(
            extension.join("canary-pack/1.0.0/assist.yaml"),
            pack_selection::tests::assist("canary-pack", "1.0.0", "changed-after-confirm"),
        )
        .unwrap();
        let refused = with_confirmed_pack_in(&context, &config, &identity, || Ok(()))
            .unwrap_err()
            .to_string();
        assert!(!refused.contains("changed-after-confirm"), "{refused}");
        assert!(!refused.contains("workspace-other"), "{refused}");
        let events =
            std::fs::read_to_string(config.eval_events_path.as_ref().unwrap()).unwrap_or_default();
        assert!(!events.contains("pack_injected"), "{events}");
        assert!(!events.contains("workspace-other"), "{events}");
    }

    /// Build the Gate 1 identity a card is rendered from, for the pack test. It
    /// is validated through the same locator the card renders through.
    fn boundary_identity(
        config: &Config,
        pack: PackSelection,
        locator: &PackLocator,
    ) -> crate::tui::boundary_shell::confirmation::ConfirmationIdentity {
        crate::tui::boundary_shell::confirmation::ConfirmationIdentity::new_with_locator(
            "Python CLI filter".to_string(),
            &config.workspace_root,
            &python_cli_route(),
            crate::tui::boundary_shell::band_catalog::value_for(
                "python-cli",
                IntentId::Create,
                TaskFamilyId::Filter,
            )
            .unwrap(),
            pins(),
            pack,
            locator,
        )
        .unwrap()
    }

    /// Issue #1057: a `--pack` held at startup fixes that pack on a request that
    /// names no selector, and a request the held pack cannot serve is refused
    /// with its reason instead of ending the REPL.
    #[test]
    fn a_held_pack_defaults_a_selector_less_request_and_a_mismatch_is_refused() {
        crate::cli_pack::tests::own_process::run(
            "tui::repl::tests::a_held_pack_defaults_a_selector_less_request_and_a_mismatch_is_refused",
            || {
                within_held_pack_deadline(|| {
                    let temp = tempfile::tempdir().unwrap();
                    let workspace = temp.path().join("workspace");
                    let extension = temp.path().join("extension");
                    std::fs::create_dir_all(&workspace).unwrap();
                    let hash = pinned_pack(&extension, "canary-pack", "held-default");

                    let startup = crate::cli_pack::ResolvedPack {
                        id: "canary-pack".to_string(),
                        version: "1.0.0".to_string(),
                        hash: hash.clone(),
                        source: crate::cli_pack::SelectionSource::ExtensionRoot,
                        directory: extension.join("canary-pack/1.0.0"),
                        declared: None,
                    };
                    let context = pack_selection::ReplPackContext::with_startup(
                        workspace.clone(),
                        Some(extension.clone()),
                        Some(startup),
                    );

                    let frozen = gate_one_pack(&context, Some(&python_cli_route()), None).unwrap();
                    assert!(
                        matches!(
                            &frozen.selection,
                            PackSelection::Pinned { id, hash: pinned, source, .. }
                                if id == "canary-pack"
                                    && pinned == &hash
                                    && *source == crate::planner::pack::catalog::PackSource::Local
                        ),
                        "{frozen:?}"
                    );

                    // A held pack that a different route cannot serve is refused
                    // with its reason before anything is chosen.
                    let nextjs = crate::tui::boundary_shell::route::RouteCandidate {
                        profile: ProfileId::Nextjs,
                        intent: IntentId::Create,
                        family: TaskFamilyId::Quiz,
                        bases: vec![RouteBasis {
                            rule: "fixture",
                            observation: "quiz".to_string(),
                        }],
                        contract_ref: "docs/nextjs-profile-contract.md",
                    };
                    let refused = gate_one_pack(&context, Some(&nextjs), None).unwrap_err();
                    assert!(refused.contains("canary-pack@1.0.0"), "{refused}");
                    assert!(!refused.contains("held-default"), "{refused}");

                    // A selectorless request under no held pack stays as it was.
                    let unheld = pack_selection::ReplPackContext::new(
                        workspace.clone(),
                        Some(extension.clone()),
                    );
                    assert!(matches!(
                        gate_one_pack(&unheld, Some(&python_cli_route()), None)
                            .unwrap()
                            .selection,
                        PackSelection::None
                    ));
                });
            },
        );
    }

    /// Issue #1057: a Gate 1 selector resolves through the CLI's roots whatever
    /// route will be proposed. The extension root shadows the workspace, a
    /// selector outside the roots is refused with a reason that never quotes the
    /// pack, and the REPL keeps taking input. (The refusal under a *held* pack
    /// is covered by `gate_one_and_gate_four_refuse_another_pack_under_a_held_pack`.)
    #[test]
    fn a_gate_one_selector_resolves_through_the_extension_root_first() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let extension = temp.path().join("extension");
        std::fs::create_dir_all(&workspace).unwrap();
        let local = pinned_pack(&extension, "canary-pack", "held-selector");
        let repository = pinned_pack(&workspace.join("packs"), "canary-pack", "workspace-other");
        assert_ne!(local, repository, "the roots must hold different bytes");

        let context =
            pack_selection::ReplPackContext::new(workspace.clone(), Some(extension.clone()));
        assert_eq!(context.resolved_hash("canary-pack@1.0.0"), Some(local));

        // The selector is not under the roots.
        assert!(context.resolved_hash("missing-pack@1.0.0").is_none());
        let missing = context.selector_refusal("missing-pack@1.0.0");
        assert!(!missing.contains("held-selector"), "{missing}");

        // Changing the held pack's bytes under the extension root makes the
        // selector unreadable there. The workspace copy is never adopted, and
        // the reason does not quote the bytes.
        std::fs::write(
            extension.join("canary-pack/1.0.0/assist.yaml"),
            pack_selection::tests::assist("canary-pack", "1.0.0", "changed"),
        )
        .unwrap();
        // The REPL keeps taking input after a refusal.
        assert!(context.resolved_hash("canary-pack@1.0.0").is_none());
        assert!(
            !context
                .selector_refusal("canary-pack@1.0.0")
                .contains("changed")
        );
        assert!(
            !context
                .selector_refusal("canary-pack@1.0.0")
                .contains("workspace-other")
        );
    }

    // ---- Issue #1057 review regressions (independent review, 3 blockers) ----

    /// Blocker 1: a startup rejection must not print a registered value. Before
    /// the REPL prompt exists, the process entry point prints `error: {err:#}`,
    /// so the refusal is masked with the run's registered scope and the pin file
    /// value is never transcribed.
    #[test]
    fn a_startup_pin_mismatch_never_prints_the_registered_value() {
        use crate::sensitive_data::{SecretCatalog, install_scope, reset_scopes_for_tests};

        const CANARY: &str = "PACK_CANARY_27_canary_4f1";
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();

        // A valid local pack whose pin is made inconsistent, holding the canary
        // as the pin file's value.
        let pack_root = temp.path().join("extension");
        crate::tui::repl::pack_selection::tests::write_pack(
            &pack_root,
            "canary-pack",
            "1.0.0",
            &crate::tui::repl::pack_selection::tests::assist("canary-pack", "1.0.0", "startup-pin"),
        );
        std::fs::write(
            pack_root.join("canary-pack/1.0.0/pack.sha256"),
            format!("{CANARY}\n"),
        )
        .unwrap();

        // Register the same value as a credential in the run's scope, as the
        // config path does for a `${ENV}` expansion.
        reset_scopes_for_tests();
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_KEY", CANARY)
            .unwrap();
        let _scope = install_scope(catalog, Some(&workspace), None);

        let cli = crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            workspace.to_str().unwrap(),
            "--profile",
            "python-cli",
            "--intent",
            "create",
            "--extension-root",
            pack_root.to_str().unwrap(),
            "--pack",
            "canary-pack@1.0.0",
        ]);
        let config = Config::from_cli(cli.clone()).unwrap();
        let refusal = crate::cli_pack::resolve(&cli, &config)
            .unwrap_err()
            .to_string();
        reset_scopes_for_tests();

        // The rejection names the failing check and the observed hash, never the
        // registered value the pin file carried.
        assert!(refusal.contains("pin"), "{refusal}");
        assert!(
            !refusal.contains(CANARY),
            "the registered value reached the refusal: {refusal}"
        );
    }

    /// Blocker 2: a confirmed card whose pack changed since it was shown is
    /// refused before any confirmation, dispatch, or terminal is recorded, and
    /// the REPL keeps reading input. The same selector with the same bytes in
    /// the `packs/` compatibility layout must not pass for the old directory.
    #[test]
    fn a_pack_changed_after_the_card_is_refused_before_confirmation_and_records_nothing() {
        use crate::tui::boundary_shell::confirmation::PackSelection;

        crate::cli_pack::tests::own_process::run(
            "tui::repl::tests::a_pack_changed_after_the_card_is_refused_before_confirmation_and_records_nothing",
            || {
                within_held_pack_deadline(|| {
                    let temp = tempfile::tempdir().unwrap();
                    let workspace = temp.path().join("workspace");
                    let extension = temp.path().join("extension");
                    std::fs::create_dir_all(&workspace).unwrap();
                    let bytes =
                        pack_selection::tests::assist("canary-pack", "1.0.0", "card-freeze");
                    let hash = pack_selection::tests::write_pack(
                        &extension,
                        "canary-pack",
                        "1.0.0",
                        &bytes,
                    );

                    let mut config = Config::from_cli(crate::cli::Cli::parse_from([
                        "commandagent",
                        "--cwd",
                        workspace.to_str().unwrap(),
                        "--profile",
                        "python-cli",
                        "--intent",
                        "create",
                    ]))
                    .unwrap();
                    config.eval_events_path = Some(temp.path().join("events.jsonl"));
                    config.state_dir = temp.path().join("state");
                    let context = pack_selection::ReplPackContext::new(
                        workspace.clone(),
                        Some(extension.clone()),
                    );

                    // Gate 1 freezes this directory.
                    let (selection, directory) = context
                        .select_frozen("python-cli", "create", "canary-pack@1.0.0")
                        .unwrap();
                    assert_eq!(
                        selection,
                        PackSelection::Pinned {
                            id: "canary-pack".to_string(),
                            version: "1.0.0".to_string(),
                            hash: hash.clone(),
                            point: "cli-validation".to_string(),
                            source: crate::planner::pack::catalog::PackSource::Local,
                        }
                    );
                    assert_eq!(directory, extension.join("canary-pack/1.0.0"));

                    let mut shell = boundary_shell_for(&config);
                    shell
                        .begin_gate_one_with_locator_and_recovery(
                            python_cli_proposal(),
                            "Python CLI filter",
                            &config.workspace_root,
                            pins_for(&config),
                            selection.clone(),
                            crate::tui::boundary_shell::GateOneOptions {
                                locator: Some(context.locator()),
                                recovery_plan_auto_runs: 0,
                            },
                        )
                        .unwrap();

                    // The pack changes (same selector, other bytes, re-pinned)
                    // after the card was shown. Confirmation is refused before
                    // anything is recorded, and no confirmation record or event
                    // exists.
                    let changed =
                        pack_selection::tests::assist("canary-pack", "1.0.0", "changed-after-card");
                    std::fs::write(extension.join("canary-pack/1.0.0/assist.yaml"), &changed)
                        .unwrap();
                    let changed_hash =
                        crate::planner::pack::exact_byte_hash(Some(changed.as_bytes()), None);
                    assert_ne!(changed_hash, hash, "the bytes did not change");
                    std::fs::write(
                        extension.join("canary-pack/1.0.0/pack.sha256"),
                        format!("{changed_hash}\n"),
                    )
                    .unwrap();
                    let card_hash = match shell.state() {
                        crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation {
                            card_hash,
                            ..
                        } => card_hash.clone(),
                        state => panic!("unexpected state: {state:?}"),
                    };
                    let refused = confirm_gate_one(
                        &mut shell,
                        &config,
                        &context,
                        Some(&directory),
                        &card_hash,
                    )
                    .unwrap_err();
                    assert!(refused.starts_with("Confirmation refused: "), "{refused}");
                    assert!(
                        refused.contains("changed since the Gate 1 card was shown"),
                        "{refused}"
                    );
                    assert!(!refused.contains("changed-after-card"), "{refused}");
                    assert!(matches!(
                        shell.state(),
                        crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation { .. }
                    ));
                    let confirmations = config.state_dir.join("boundary-confirmations");
                    assert_eq!(
                        std::fs::read_dir(&confirmations).map_or(0, |e| e.count()),
                        0,
                        "a refused confirmation wrote a record"
                    );
                    let events = std::fs::read_to_string(config.eval_events_path.as_ref().unwrap())
                        .unwrap_or_default();
                    assert!(
                        !events.contains("\"event\":\"route_confirmed\""),
                        "{events}"
                    );
                    assert!(!events.contains("pack_injected"), "{events}");

                    // The REPL keeps reading input: a fresh card for the new
                    // bytes confirms against its own frozen directory.
                    let (fresh, fresh_directory) = context
                        .select_frozen("python-cli", "create", "canary-pack@1.0.0")
                        .unwrap();
                    assert_eq!(
                        fresh_directory, directory,
                        "the changed bytes stay in the same directory"
                    );
                    assert!(
                        matches!(
                            &fresh,
                            PackSelection::Pinned { hash: h, .. } if h == &changed_hash
                        ),
                        "{fresh:?}"
                    );
                    let mut shell = boundary_shell_for(&config);
                    shell
                        .begin_gate_one_with_locator_and_recovery(
                            python_cli_proposal(),
                            "Python CLI filter",
                            &config.workspace_root,
                            pins_for(&config),
                            fresh,
                            crate::tui::boundary_shell::GateOneOptions {
                                locator: Some(context.locator()),
                                recovery_plan_auto_runs: 0,
                            },
                        )
                        .unwrap();
                    let fresh_hash = match shell.state() {
                        crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation {
                            card_hash,
                            ..
                        } => card_hash.clone(),
                        state => panic!("unexpected state: {state:?}"),
                    };
                    confirm_gate_one(
                        &mut shell,
                        &config,
                        &context,
                        Some(&fresh_directory),
                        &fresh_hash,
                    )
                    .unwrap();
                });
            },
        );
    }

    /// Blocker 2 (compatible layout): removing the served directory while the
    /// same bytes remain under `packs/` must not confirm the old ID. The frozen
    /// directory is verified directly, never re-searched.
    #[test]
    fn a_frozen_directory_removed_from_a_compatible_layout_does_not_rebind() {
        crate::cli_pack::tests::own_process::run(
            "tui::repl::tests::a_frozen_directory_removed_from_a_compatible_layout_does_not_rebind",
            || {
                within_held_pack_deadline(|| {
                    let temp = tempfile::tempdir().unwrap();
                    let workspace = temp.path().join("workspace");
                    let extension = temp.path().join("extension");
                    std::fs::create_dir_all(&workspace).unwrap();
                    let bytes = pack_selection::tests::assist("canary-pack", "1.0.0", "compat");

                    // The served directory is the direct layout; the same bytes
                    // also sit under the `packs/` compatibility layout.
                    pack_selection::tests::write_pack(&extension, "canary-pack", "1.0.0", &bytes);
                    pack_selection::tests::write_pack(
                        &extension.join("packs"),
                        "canary-pack",
                        "1.0.0",
                        &bytes,
                    );

                    let context = pack_selection::ReplPackContext::new(
                        workspace.clone(),
                        Some(extension.clone()),
                    );
                    let (selection, directory) = context
                        .select_frozen("python-cli", "create", "canary-pack@1.0.0")
                        .unwrap();
                    assert_eq!(directory, extension.join("canary-pack/1.0.0"));

                    // The served direct directory is moved away; the same bytes
                    // remain under `packs/`, which must not be adopted for the
                    // old card.
                    std::fs::rename(
                        extension.join("canary-pack"),
                        extension.join("canary-pack-moved"),
                    )
                    .unwrap();
                    assert!(!directory.exists());

                    let refused = context
                        .revalidate_frozen("python-cli", "create", &selection, &directory)
                        .is_err();
                    assert!(refused, "the moved pack was revalidated");
                    // The old card never re-binds to the compatible layout: a
                    // fresh selection answers from `packs/`, which is a different
                    // directory and a different card.
                    let served = context
                        .select_frozen("python-cli", "create", "canary-pack@1.0.0")
                        .map(|(_, served)| served)
                        .unwrap();
                    assert_eq!(
                        served,
                        extension.join("packs/canary-pack/1.0.0"),
                        "only the compatibility layout remains"
                    );
                    assert_ne!(
                        served, directory,
                        "the compatibility layout is not the confirmed directory"
                    );
                });
            },
        );
    }

    /// Blocker 3: a rightly confirmed local pack renders and records its Gate 4
    /// terminal, not an admitted-only error. Same for a repository pack.
    #[test]
    fn a_confirmed_local_pack_renders_and_records_its_gate_four_terminal() {
        use crate::tui::boundary_shell::confirmation::PackSelection;

        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let extension = temp.path().join("extension");
        std::fs::create_dir_all(&workspace).unwrap();
        let hash = pack_selection::tests::write_pack(
            &extension,
            "canary-pack",
            "1.0.0",
            &pack_selection::tests::assist("canary-pack", "1.0.0", "terminal"),
        );

        let mut config = Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            workspace.to_str().unwrap(),
            "--profile",
            "python-cli",
            "--intent",
            "create",
        ]))
        .unwrap();
        config.eval_events_path = Some(temp.path().join("events.jsonl"));
        config.state_dir = temp.path().join("state");
        let context =
            pack_selection::ReplPackContext::new(workspace.clone(), Some(extension.clone()));

        let selection = PackSelection::Pinned {
            id: "canary-pack".to_string(),
            version: "1.0.0".to_string(),
            hash,
            point: "cli-validation".to_string(),
            source: crate::planner::pack::catalog::PackSource::Local,
        };
        let mut shell = boundary_shell_for(&config);
        let identity = shell
            .begin_gate_one_with_locator_and_recovery(
                python_cli_proposal(),
                "Python CLI filter",
                &config.workspace_root,
                pins(),
                selection.clone(),
                crate::tui::boundary_shell::GateOneOptions {
                    locator: Some(context.locator()),
                    recovery_plan_auto_runs: 0,
                },
            )
            .unwrap()
            .clone();
        let card = identity.card_hash().unwrap();
        shell.confirm(&card).unwrap();
        shell.dispatch(|_| Ok("failed".to_string())).unwrap();
        crate::eval_events::emit(
            config.eval_events_path.as_deref(),
            serde_json::json!({
                "event": "tui_command_stop",
                "profile": "python-cli",
                "status": "failed",
                "ok": false,
                "stop_reason": "failed",
            }),
        );
        let generated = crate::tui::boundary_shell::sheet::generate(
            &identity,
            config.eval_events_path.as_deref(),
            false,
        )
        .unwrap();
        let terminal = shell
            .present_terminal(generated.markdown, generated.full, generated.section5)
            .unwrap();

        // The admitted-only renderer refuses this local pack; the locator-aware
        // one, which the REPL uses, renders and records the terminal.
        assert!(
            crate::tui::boundary_shell::presentation::render_gate_four(&identity, terminal, &[],)
                .is_err(),
            "the admitted-only renderer must refuse a local pack"
        );
        let rendered = render_terminal(&identity, terminal, &context, false).unwrap();
        assert!(rendered.contains("# Gate 4"), "{rendered}");
        assert!(rendered.contains("canary-pack@1.0.0"), "{rendered}");
    }

    // ---- Issue #1057 review r2 regressions (dispatch-time pack changes) ----

    /// Blocker 1 (r2): a pin that changes *during* the run makes the terminal
    /// render fail, and that failure must be masked with the run's registered
    /// scope before it is displayed — exactly as a startup refusal is. The
    /// catalog's pin-mismatch reason also never transcribes the pin value.
    #[test]
    fn a_runtime_pin_change_is_masked_before_the_terminal_error_is_displayed() {
        use crate::sensitive_data::{SecretCatalog, install_scope, reset_scopes_for_tests};

        const CANARY: &str = "PACK_CANARY_r2_pin_9c3";
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let extension = temp.path().join("extension");
        std::fs::create_dir_all(&workspace).unwrap();
        let bytes = pack_selection::tests::assist("canary-pack", "1.0.0", "runtime-pin");
        pack_selection::tests::write_pack(&extension, "canary-pack", "1.0.0", &bytes);
        let context =
            pack_selection::ReplPackContext::new(workspace.clone(), Some(extension.clone()));

        // Register the canary, then make the served pin equal it (mismatched
        // against the observed bytes).
        reset_scopes_for_tests();
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_KEY", CANARY)
            .unwrap();
        let _scope = install_scope(catalog, Some(&workspace), None);
        std::fs::write(
            extension.join("canary-pack/1.0.0/pack.sha256"),
            format!("{CANARY}\n"),
        )
        .unwrap();

        let selection = crate::tui::boundary_shell::confirmation::PackSelection::Pinned {
            id: "canary-pack".to_string(),
            version: "1.0.0".to_string(),
            hash: crate::planner::pack::exact_byte_hash(Some(bytes.as_bytes()), None),
            point: "cli-validation".to_string(),
            source: crate::planner::pack::catalog::PackSource::Local,
        };
        let directory = extension.join("canary-pack/1.0.0");
        // (a) The catalog's own pin-mismatch reason never transcribes the pin
        // value, even before any masking.
        let catalog_error = context
            .revalidate_frozen("python-cli", "create", &selection, &directory)
            .unwrap_err();
        assert!(
            !format!("{catalog_error:#}").contains(CANARY),
            "the pin value leaked from the catalog reason"
        );

        // (b) A failure that *does* carry a registered value (as the r2 error
        // did) is masked before it reaches the terminal. The render function is
        // the display boundary under test.
        let identity = crate::tui::boundary_shell::confirmation::ConfirmationIdentity::new(
            "Python CLI filter".to_string(),
            &workspace,
            &python_cli_route(),
            crate::tui::boundary_shell::band_catalog::value_for(
                "python-cli",
                IntentId::Create,
                TaskFamilyId::Filter,
            )
            .unwrap(),
            pins(),
            crate::tui::boundary_shell::confirmation::PackSelection::None,
        )
        .unwrap();
        let value_carrying = anyhow::anyhow!(
            "pack `canary-pack@1.0.0` pin mismatch: expected `{CANARY}`, observed `sha256:other`"
        );
        let report = crate::sensitive_data::current()
            .map(|context| crate::sensitive_data::report_context(&context));
        let scrub = |text: &str| {
            let staged = crate::sensitive_data::config_staging_scrub(text);
            match &report {
                Some(report) => report.scrub_text(&staged),
                None => staged,
            }
        };
        let rendered = render_terminal_after_pack_change(
            &identity,
            &terminal_for(&identity, false),
            &value_carrying,
            &scrub,
        );
        reset_scopes_for_tests();

        assert!(rendered.contains("再確認に失敗"), "{rendered}");
        assert!(
            !rendered.contains(CANARY),
            "the registered value reached the terminal: {rendered}"
        );
        assert!(rendered.contains("<redacted>"), "{rendered}");
    }

    /// Blocker 2 (r2): when the pack moves *during* the run, its post-dispatch
    /// revalidation fails. The terminal must still be recorded to the transcript
    /// with the masked reason, the run's stop event and sheet must be untouched,
    /// and no error may escape to end the REPL.
    #[test]
    fn a_runtime_pack_move_still_records_the_gate_four_transcript() {
        use crate::sensitive_data::{SecretCatalog, install_scope, reset_scopes_for_tests};

        const CANARY: &str = "PACK_CANARY_r2_move_5b1";
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let extension = temp.path().join("extension");
        std::fs::create_dir_all(&workspace).unwrap();
        let bytes = pack_selection::tests::assist("canary-pack", "1.0.0", "runtime-move");
        let hash = pack_selection::tests::write_pack(&extension, "canary-pack", "1.0.0", &bytes);

        let mut config = Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            workspace.to_str().unwrap(),
            "--profile",
            "python-cli",
            "--intent",
            "create",
        ]))
        .unwrap();
        config.eval_events_path = Some(temp.path().join("events.jsonl"));
        config.state_dir = temp.path().join("state");
        let context =
            pack_selection::ReplPackContext::new(workspace.clone(), Some(extension.clone()));

        let selection = crate::tui::boundary_shell::confirmation::PackSelection::Pinned {
            id: "canary-pack".to_string(),
            version: "1.0.0".to_string(),
            hash,
            point: "cli-validation".to_string(),
            source: crate::planner::pack::catalog::PackSource::Local,
        };
        let identity = selection_identity_for(&workspace, Some(&extension), &selection);
        let mut shell = boundary_shell_for(&config);
        let card = shell
            .begin_gate_one_with_locator_and_recovery(
                python_cli_proposal(),
                "Python CLI filter",
                &config.workspace_root,
                pins(),
                selection.clone(),
                crate::tui::boundary_shell::GateOneOptions {
                    locator: Some(context.locator()),
                    recovery_plan_auto_runs: 0,
                },
            )
            .unwrap()
            .card_hash()
            .unwrap();
        shell.confirm(&card).unwrap();
        shell.dispatch(|_| Ok("failed".to_string())).unwrap();
        // The run's stop evidence is recorded before the pack moves.
        let stop = serde_json::json!({
            "event": "tui_command_stop",
            "profile": "python-cli",
            "status": "failed",
            "ok": false,
            "stop_reason": "failed",
            "runtime_acceptance_status": "failed",
        });
        crate::eval_events::emit(config.eval_events_path.as_deref(), stop);
        let generated = crate::tui::boundary_shell::sheet::generate(
            &identity,
            config.eval_events_path.as_deref(),
            false,
        )
        .unwrap();
        let sheet_path =
            crate::tui::boundary_shell::sheet::persist(&config.state_dir, &identity, &generated)
                .unwrap();
        let stop_before =
            std::fs::read_to_string(config.eval_events_path.as_ref().unwrap()).unwrap();
        let terminal = shell
            .present_terminal(generated.markdown, generated.full, generated.section5)
            .unwrap();

        // The pack moves during the run; revalidation now fails.
        std::fs::rename(
            extension.join("canary-pack"),
            extension.join("canary-pack-moved"),
        )
        .unwrap();
        reset_scopes_for_tests();
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_KEY", CANARY)
            .unwrap();
        let _scope = install_scope(catalog, Some(&workspace), None);

        let rendered =
            present_and_record_terminal(&config, &identity, terminal, &context, &sheet_path)
                .unwrap();
        reset_scopes_for_tests();

        // No error escaped (the call above returned Ok): the REPL can continue.
        // The Gate 4 transcript is recorded with the masked reason.
        let transcript =
            std::fs::read_to_string(config.state_dir.join("boundary-transcript.md")).unwrap();
        assert!(transcript.contains("## Gate 4"), "{transcript}");
        assert!(transcript.contains("再確認に失敗"), "{transcript}");
        assert!(transcript.contains("Sheet path:"), "{transcript}");
        assert!(!transcript.contains(CANARY), "{transcript}");
        assert!(
            rendered.contains("## Gate 4") || rendered.contains("# Gate 4"),
            "{rendered}"
        );
        // The run's stop event and sheet are unchanged.
        assert_eq!(
            std::fs::read_to_string(config.eval_events_path.as_ref().unwrap()).unwrap(),
            stop_before,
            "the stop event changed"
        );
        assert!(sheet_path.exists(), "the sheet was removed");
    }

    /// Blocker (r3): the transcript's `Sheet path:` line must be masked with the
    /// run's registered scope, exactly as the reason text is, for a normal run
    /// and a revalidation-failing run alike. A `--state-dir` that contains a
    /// registered value must not persist it through the sheet path.
    #[test]
    fn a_sheet_path_in_the_transcript_is_masked_for_normal_and_failing_runs() {
        use crate::sensitive_data::{SecretCatalog, install_scope, reset_scopes_for_tests};

        const CANARY: &str = "PACK_CANARY_r3_sheet_7a4";
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let extension = temp.path().join("extension");
        std::fs::create_dir_all(&workspace).unwrap();
        let bytes = pack_selection::tests::assist("canary-pack", "1.0.0", "runtime-sheet");
        let hash = pack_selection::tests::write_pack(&extension, "canary-pack", "1.0.0", &bytes);

        let mut config = Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            workspace.to_str().unwrap(),
            "--profile",
            "python-cli",
            "--intent",
            "create",
        ]))
        .unwrap();
        // The state dir (and so the persisted sheet path) contains the value.
        config.state_dir = temp.path().join(format!("state-{CANARY}"));
        let context =
            pack_selection::ReplPackContext::new(workspace.clone(), Some(extension.clone()));

        let selection = crate::tui::boundary_shell::confirmation::PackSelection::Pinned {
            id: "canary-pack".to_string(),
            version: "1.0.0".to_string(),
            hash,
            point: "cli-validation".to_string(),
            source: crate::planner::pack::catalog::PackSource::Local,
        };
        let identity = selection_identity_for(&workspace, Some(&extension), &selection);
        let terminal = terminal_for(&identity, false);
        let generated = crate::tui::boundary_shell::sheet::GeneratedSheet {
            markdown: "# sheet".to_string(),
            full: false,
            section5: Some("failed".to_string()),
        };
        let sheet_path =
            crate::tui::boundary_shell::sheet::persist(&config.state_dir, &identity, &generated)
                .unwrap();
        assert!(
            sheet_path.display().to_string().contains(CANARY),
            "the fixture does not put the value in the sheet path"
        );

        reset_scopes_for_tests();
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_KEY", CANARY)
            .unwrap();
        let _scope = install_scope(catalog, Some(&workspace), None);

        // A normal run: the pack is readable, so the terminal renders.
        let normal =
            present_and_record_terminal(&config, &identity, &terminal, &context, &sheet_path)
                .unwrap();
        // A revalidation-failing run: the pack moves during the run.
        std::fs::rename(
            extension.join("canary-pack"),
            extension.join("canary-pack-moved"),
        )
        .unwrap();
        let failing =
            present_and_record_terminal(&config, &identity, &terminal, &context, &sheet_path)
                .unwrap();
        reset_scopes_for_tests();

        let transcript =
            std::fs::read_to_string(config.state_dir.join("boundary-transcript.md")).unwrap();
        // Both terminals are recorded, each with a `Sheet path:` line.
        assert_eq!(transcript.matches("## Gate 4").count(), 2, "{transcript}");
        assert_eq!(transcript.matches("Sheet path:").count(), 2, "{transcript}");
        assert!(transcript.contains("<redacted>"), "{transcript}");
        // The value never reaches the transcript or the terminal.
        assert!(
            !transcript.contains(CANARY),
            "the sheet path leaked into the transcript: {transcript}"
        );
        assert!(!normal.contains(CANARY), "{normal}");
        assert!(!failing.contains(CANARY), "{failing}");
    }

    /// Blocker (r4): the fixed label `Sheet path: ` must not itself be masked.
    /// Registering that label as a value must leave the record's structure intact
    /// for a normal run and a revalidation-failing run alike.
    #[test]
    fn the_sheet_path_label_survives_when_it_is_a_registered_value() {
        use crate::sensitive_data::{SecretCatalog, install_scope, reset_scopes_for_tests};

        const LABEL: &str = "Sheet path: ";
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let extension = temp.path().join("extension");
        std::fs::create_dir_all(&workspace).unwrap();
        let bytes = pack_selection::tests::assist("canary-pack", "1.0.0", "r4-label");
        let hash = pack_selection::tests::write_pack(&extension, "canary-pack", "1.0.0", &bytes);

        let mut config = Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            workspace.to_str().unwrap(),
            "--profile",
            "python-cli",
            "--intent",
            "create",
        ]))
        .unwrap();
        config.state_dir = temp.path().join("state");
        let context =
            pack_selection::ReplPackContext::new(workspace.clone(), Some(extension.clone()));
        let selection = crate::tui::boundary_shell::confirmation::PackSelection::Pinned {
            id: "canary-pack".to_string(),
            version: "1.0.0".to_string(),
            hash,
            point: "cli-validation".to_string(),
            source: crate::planner::pack::catalog::PackSource::Local,
        };
        let identity = selection_identity_for(&workspace, Some(&extension), &selection);
        let terminal = terminal_for(&identity, false);
        let generated = crate::tui::boundary_shell::sheet::GeneratedSheet {
            markdown: "# sheet".to_string(),
            full: false,
            section5: Some("failed".to_string()),
        };
        let sheet_path =
            crate::tui::boundary_shell::sheet::persist(&config.state_dir, &identity, &generated)
                .unwrap();

        reset_scopes_for_tests();
        let mut catalog = SecretCatalog::new();
        assert!(matches!(
            catalog.register_credential("SYNTHETIC_KEY", LABEL),
            Err(crate::sensitive_data::RegistrationRefusal::Reserved {
                kind: crate::sensitive_data::ReservedKind::FixedIdentifier,
                ..
            })
        ));
        catalog.register(LABEL);
        assert!(catalog.is_empty());
        let _scope = install_scope(catalog, Some(&workspace), None);

        let normal =
            present_and_record_terminal(&config, &identity, &terminal, &context, &sheet_path)
                .unwrap();
        std::fs::rename(
            extension.join("canary-pack"),
            extension.join("canary-pack-moved"),
        )
        .unwrap();
        let failing =
            present_and_record_terminal(&config, &identity, &terminal, &context, &sheet_path)
                .unwrap();
        reset_scopes_for_tests();

        let transcript =
            std::fs::read_to_string(config.state_dir.join("boundary-transcript.md")).unwrap();
        // The structure is intact: the label is not rewritten to a marker.
        assert_eq!(
            transcript.matches("Sheet path: ").count(),
            2,
            "the Sheet path label was masked: {transcript}"
        );
        assert!(!transcript.contains("<redacted>Sheet path"), "{transcript}");
        // The terminal output is the render, which never carries the label.
        assert!(!normal.contains(LABEL), "{normal}");
        assert!(!failing.contains(LABEL), "{failing}");
    }

    // ---- Issue #1082 regressions (Gate 1 keeps its refusal reason) ----

    /// Issue #1082: a local pack whose pin disagrees with its bytes is refused
    /// by Gate 1 with the pin-mismatch reason, without adopting the workspace
    /// copy and without quoting the pin value or the pack's bytes.
    #[test]
    fn gate_one_refuses_a_pin_mismatch_with_its_reason() {
        const PIN_CANARY: &str = "PACK_CANARY_1082_pin_7d2";
        const BODY_CANARY: &str = "PACK_CANARY_1082_body_3e9";
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let extension = temp.path().join("extension");
        std::fs::create_dir_all(&workspace).unwrap();
        pack_selection::tests::write_pack(
            &extension,
            "canary-pack",
            "1.0.0",
            &pack_selection::tests::assist("canary-pack", "1.0.0", BODY_CANARY),
        );
        // A same-named workspace candidate that must not be adopted.
        pack_selection::tests::write_pack(
            &workspace.join("packs"),
            "canary-pack",
            "1.0.0",
            &pack_selection::tests::assist("canary-pack", "1.0.0", "workspace-fallback"),
        );
        // Break the higher candidate's pin, carrying a value that must not be
        // transcribed.
        std::fs::write(
            extension.join("canary-pack/1.0.0/pack.sha256"),
            format!("{PIN_CANARY}\n"),
        )
        .unwrap();

        let context =
            pack_selection::ReplPackContext::new(workspace.clone(), Some(extension.clone()));
        let refused = gate_one_pack(
            &context,
            Some(&python_cli_route()),
            Some("canary-pack@1.0.0".to_string()),
        )
        .unwrap_err();

        assert!(
            refused.contains("pin does not match its bytes"),
            "the refusal dropped the reason: {refused}"
        );
        assert!(!refused.contains(PIN_CANARY), "{refused}");
        assert!(!refused.contains(BODY_CANARY), "{refused}");
        assert!(!refused.contains("workspace-fallback"), "{refused}");
        assert!(
            context
                .locator()
                .selectable("python-cli", "create")
                .iter()
                .all(|pack| pack.id != "canary-pack"),
            "the invalid candidate fell back to another pack"
        );
    }

    /// Issue #1082: a pack directory that is a symlink out of its supply root
    /// is refused by Gate 1 with the non-symlink-directory reason, without
    /// quoting the pack's bytes.
    #[cfg(unix)]
    #[test]
    fn gate_one_refuses_a_symlink_out_of_the_root_with_its_reason() {
        const BODY_CANARY: &str = "PACK_CANARY_1082_symlink_c41";
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let extension = temp.path().join("extension");
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(extension.join("canary-pack")).unwrap();
        // A real pack outside the root, reachable only through the symlink.
        pack_selection::tests::write_pack(
            &outside,
            "canary-pack",
            "1.0.0",
            &pack_selection::tests::assist("canary-pack", "1.0.0", BODY_CANARY),
        );
        // Replace the in-root directory with a symlink to the pack outside it.
        std::fs::remove_dir(extension.join("canary-pack")).unwrap();
        std::os::unix::fs::symlink(outside.join("canary-pack"), extension.join("canary-pack"))
            .unwrap();

        let context =
            pack_selection::ReplPackContext::new(workspace.clone(), Some(extension.clone()));
        let refused = gate_one_pack(
            &context,
            Some(&python_cli_route()),
            Some("canary-pack@1.0.0".to_string()),
        )
        .unwrap_err();

        assert!(
            refused.contains("is not a non-symlink directory"),
            "the refusal dropped the reason: {refused}"
        );
        assert!(!refused.contains(BODY_CANARY), "{refused}");
        assert!(
            context
                .locator()
                .selectable("python-cli", "create")
                .iter()
                .all(|pack| pack.id != "canary-pack"),
            "the symlinked candidate fell back to another pack"
        );
    }

    /// Issue #1082 follow-up: a pack without `pack.sha256` is refused by Gate 1
    /// with both the pack it named and the cause, without adopting another
    /// candidate and without quoting the pack's bytes.
    #[test]
    fn gate_one_refuses_a_missing_pin_with_the_pack_and_the_cause() {
        const BODY_CANARY: &str = "PACK_CANARY_1082_nopin_5a8";
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let extension = temp.path().join("extension");
        std::fs::create_dir_all(&workspace).unwrap();
        pack_selection::tests::write_pack(
            &extension,
            "canary-pack",
            "1.0.0",
            &pack_selection::tests::assist("canary-pack", "1.0.0", BODY_CANARY),
        );
        // A pack with no pin: resolution must name the pack and the missing
        // file, not print a bare OS error.
        std::fs::remove_file(extension.join("canary-pack/1.0.0/pack.sha256")).unwrap();
        // A same-named workspace candidate that must not be adopted.
        pack_selection::tests::write_pack(
            &workspace.join("packs"),
            "canary-pack",
            "1.0.0",
            &pack_selection::tests::assist("canary-pack", "1.0.0", "workspace-fallback"),
        );

        let context =
            pack_selection::ReplPackContext::new(workspace.clone(), Some(extension.clone()));
        let refused = gate_one_pack(
            &context,
            Some(&python_cli_route()),
            Some("canary-pack@1.0.0".to_string()),
        )
        .unwrap_err();

        assert!(refused.contains("canary-pack@1.0.0"), "{refused}");
        assert!(
            refused.contains("No such file or directory"),
            "the refusal dropped the cause: {refused}"
        );
        assert!(!refused.contains(BODY_CANARY), "{refused}");
        assert!(!refused.contains("workspace-fallback"), "{refused}");
        assert!(
            context
                .locator()
                .selectable("python-cli", "create")
                .iter()
                .all(|pack| pack.id != "canary-pack"),
            "the unreadable candidate fell back to another pack"
        );
    }

    /// The confirmed identity of `pack` for the python-cli filter route, as the
    /// run loop builds it, validated through the same roots the pack was read
    /// from.
    fn selection_identity_for(
        workspace: &std::path::Path,
        extension_root: Option<&std::path::Path>,
        pack: &crate::tui::boundary_shell::confirmation::PackSelection,
    ) -> crate::tui::boundary_shell::confirmation::ConfirmationIdentity {
        let locator = crate::planner::pack::catalog::PackLocator::with_extension_root(
            workspace,
            extension_root.map(std::path::Path::to_path_buf),
        );
        crate::tui::boundary_shell::confirmation::ConfirmationIdentity::new_with_locator(
            "Python CLI filter".to_string(),
            workspace,
            &python_cli_route(),
            crate::tui::boundary_shell::band_catalog::value_for(
                "python-cli",
                IntentId::Create,
                TaskFamilyId::Filter,
            )
            .unwrap(),
            pins(),
            pack.clone(),
            &locator,
        )
        .unwrap()
    }

    #[test]
    fn gate_and_directive_display_use_the_events_path_report_catalog() {
        crate::sensitive_data::reset_scopes_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let mut config = Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            &workspace.to_string_lossy(),
            "--model",
            "issue1414-model",
            "--offline",
        ]))
        .unwrap();
        config.eval_events_path = Some(workspace.join("events.jsonl"));
        config.state_dir = workspace.join("state");
        std::fs::create_dir_all(&config.state_dir).unwrap();
        let s1 = "SYNTHETIC_GATE_S1_TAIL";
        let s1_spanning = format!("- 依頼: {s1}");
        let s2 = "SYNTHETIC_GATE_S2_PART";
        let s2_spanning = format!("Instruction: {s2}");
        let overlap_alpha = "SYNTHETIC_GATE_OVERLAP_ALPHA";
        let overlap_spanning = format!("Instruction: {overlap_alpha}");
        let overlap_tail = "ALPHA_BETA_TAIL";
        let combined = format!("{overlap_alpha}_BETA_TAIL");
        let spaced = "SYNTHETIC_GATE_SPACE_A  SYNTHETIC_GATE_SPACE_B";
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        for value in [
            s1_spanning.as_str(),
            s2_spanning.as_str(),
            overlap_spanning.as_str(),
            overlap_tail,
            spaced,
        ] {
            catalog
                .register_credential("SYNTHETIC_API_KEY", value)
                .unwrap();
        }
        crate::sensitive_data::install_scope(catalog, None, config.eval_events_path.as_deref());
        crate::sensitive_data::set_current(None);
        let pack_context =
            pack_selection::ReplPackContext::new(config.workspace_root.clone(), None);
        let cases = [
            (s1.to_string(), vec!["SYNTHETIC_GATE_S1"], None),
            (s2.to_string(), vec!["SYNTHETIC_GATE_S2"], None),
            (
                combined.clone(),
                vec!["SYNTHETIC_GATE_OVERLAP", "BETA_TAIL"],
                None,
            ),
            (
                format!("left   {spaced}   right"),
                vec!["SYNTHETIC_GATE_SPACE"],
                Some("- 依頼: left <redacted> right"),
            ),
            (
                "short_first\nshort_second".to_string(),
                vec![],
                Some("- 依頼: short_first short_second"),
            ),
        ];
        for (request, leaked, card_contains) in &cases {
            let identity = crate::tui::boundary_shell::confirmation::ConfirmationIdentity::new(
                request.clone(),
                &config.workspace_root,
                &python_cli_route(),
                crate::tui::boundary_shell::band_catalog::value_for(
                    "python-cli",
                    IntentId::Create,
                    TaskFamilyId::Filter,
                )
                .unwrap(),
                pins(),
                crate::tui::boundary_shell::confirmation::PackSelection::None,
            )
            .unwrap();
            let card =
                render_gate_one_card(&config, &identity, &pack_context, false, false).unwrap();
            for fragment in leaked {
                assert!(!card.contains(fragment), "{fragment} leaked: {card}");
            }
            if !leaked.is_empty() {
                assert!(card.contains("<redacted>"), "{card}");
            }
            if let Some(expected) = card_contains {
                assert!(card.contains(expected), "expected {expected:?}: {card}");
            }
            let proposal = render_directive_proposal(
                &config,
                "Gate 4",
                request,
                &format!("sha256:{}", "a".repeat(64)),
                "run-001",
                1,
            );
            for fragment in leaked {
                assert!(
                    !proposal.contains(fragment),
                    "proposal leaked {fragment}: {proposal}"
                );
            }
            assert!(proposal.contains("- Directive: "), "{proposal}");
        }
        crate::sensitive_data::reset_scopes_for_tests();
    }

    #[derive(Clone)]
    struct ReplFakeClient;

    impl crate::providers::ChatClient for ReplFakeClient {
        fn label(&self) -> &str {
            "repl-fake"
        }

        fn boxed_clone(&self) -> Box<dyn crate::providers::ChatClient> {
            Box::new(self.clone())
        }

        fn chat(
            &mut self,
            _model: &str,
            _messages: &[crate::state::ConversationMessage],
            _tools: &[crate::tools::registry::ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<crate::providers::AssistantReply> {
            anyhow::bail!("the repl test client is not called")
        }
    }

    struct ReplFakeBackend;

    impl model_switch::Backend for ReplFakeBackend {
        fn build_client(
            &self,
            _config: &Config,
            _planner: bool,
        ) -> anyhow::Result<Box<dyn crate::providers::ChatClient>> {
            Ok(Box::new(ReplFakeClient))
        }

        fn probe_one(
            &self,
            _kind: crate::onboarding::detect::LocalProbeKind,
            _base: &reqwest::Url,
            _offline: bool,
            _deadline: std::time::Duration,
        ) -> crate::onboarding::detect::Detection {
            crate::onboarding::detect::Detection::empty()
        }
    }

    fn run_model_switch_command(
        config: &mut Config,
        command: &str,
        args: &[&str],
    ) -> anyhow::Result<model_switch::Outcome> {
        let mut execution: Box<dyn crate::providers::ChatClient> = Box::new(ReplFakeClient);
        let mut planner: Box<dyn crate::providers::ChatClient> = Box::new(ReplFakeClient);
        let context = pack_selection::ReplPackContext::new(config.workspace_root.clone(), None);
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        model_switch::handle_command(
            config,
            &mut execution,
            &mut planner,
            command,
            &args,
            &context,
            &ReplFakeBackend,
        )
    }

    fn gate_one_switching_config(root: &std::path::Path) -> Config {
        Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            root.to_str().unwrap(),
            "--no-preset",
            "--provider",
            "ollama",
            "--model",
            "m1",
        ]))
        .unwrap()
    }

    fn gate_one_shell(
        root: &std::path::Path,
        config: &Config,
    ) -> (crate::tui::boundary_shell::BoundaryShell, String) {
        let mut shell = crate::tui::boundary_shell::BoundaryShell::new(
            root.join("confirmations"),
            Some(root.join("events.jsonl")),
        );
        shell
            .begin_gate_one(
                python_cli_proposal(),
                "Python CLI filter",
                root,
                pins_for(config),
                PackSelection::None,
            )
            .unwrap();
        let card = awaiting_card_hash(&shell);
        (shell, card)
    }

    fn resolve_approval(
        shell: &crate::tui::boundary_shell::BoundaryShell,
        card: &str,
        shorthand: bool,
    ) -> String {
        let supplied = if shorthand {
            match handle_gate_one_input(
                "y",
                "y",
                awaiting_confirmation_hash(shell.state()),
                false,
                true,
                false,
            ) {
                GateOneInput::Confirm { supplied_hash } => supplied_hash,
                other => panic!("shorthand was not confirmed: {other:?}"),
            }
        } else {
            let line = format!("/confirm {card}");
            match handle_gate_one_input(
                &line,
                &line,
                awaiting_confirmation_hash(shell.state()),
                false,
                true,
                false,
            ) {
                GateOneInput::Confirm { supplied_hash } => supplied_hash,
                other => panic!("explicit hash was not confirmed: {other:?}"),
            }
        };
        resolve_confirmation_hash(shell.state(), &supplied, false).unwrap()
    }

    #[test]
    fn switching_model_or_provider_while_gate_one_awaits_is_refused_for_both_approvals() {
        for (command, args) in [("/model", vec!["m2"]), ("/provider", vec!["lm-studio"])] {
            for shorthand in [true, false] {
                let root = tempfile::tempdir().unwrap();
                let mut config = gate_one_switching_config(root.path());
                let context = workspace_context(root.path());
                let (mut shell, card) = gate_one_shell(root.path(), &config);
                let outcome = run_model_switch_command(&mut config, command, &args).unwrap();
                assert!(matches!(outcome, model_switch::Outcome::Applied(_)));
                let resolved = resolve_approval(&shell, &card, shorthand);
                let refused =
                    confirm_gate_one(&mut shell, &config, &context, None, &resolved).unwrap_err();
                assert!(refused.starts_with("Confirmation refused: "), "{refused}");
                assert!(refused.contains("Gate 1 card"), "{refused}");
                assert!(refused.contains("/cancel"), "{refused}");
                assert!(matches!(
                    shell.state(),
                    crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation { .. }
                ));
                assert_eq!(count_entries(&root.path().join("confirmations")), 0);
                let events =
                    std::fs::read_to_string(root.path().join("events.jsonl")).unwrap_or_default();
                assert!(
                    !events.contains("\"event\":\"route_confirmed\""),
                    "{events}"
                );
            }
        }
    }

    #[test]
    fn a_new_card_after_switching_model_or_provider_confirms() {
        for shorthand in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let mut config = gate_one_switching_config(root.path());
            let context = workspace_context(root.path());
            let (old_shell, _old_card) = gate_one_shell(root.path(), &config);
            let outcome =
                run_model_switch_command(&mut config, "/provider", &["lm-studio"]).unwrap();
            assert!(matches!(outcome, model_switch::Outcome::Applied(_)));
            assert!(matches!(
                old_shell.state(),
                crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation { .. }
            ));
            let fresh_dir = root.path().join("fresh");
            let mut shell = crate::tui::boundary_shell::BoundaryShell::new(
                fresh_dir.join("confirmations"),
                Some(fresh_dir.join("events.jsonl")),
            );
            shell
                .begin_gate_one(
                    python_cli_proposal(),
                    "Python CLI filter",
                    root.path(),
                    pins_for(&config),
                    PackSelection::None,
                )
                .unwrap();
            let card = awaiting_card_hash(&shell);
            let resolved = resolve_approval(&shell, &card, shorthand);
            let confirmed =
                confirm_gate_one(&mut shell, &config, &context, None, &resolved).unwrap();
            assert_eq!(confirmed.pins.executor_provider, "lm-studio");
            assert_eq!(confirmed.pins.planner_provider, "lm-studio");
            assert!(count_entries(&fresh_dir.join("confirmations")) > 0);
            let events = std::fs::read_to_string(fresh_dir.join("events.jsonl")).unwrap();
            assert!(events.contains("\"event\":\"route_confirmed\""), "{events}");
        }
    }

    #[test]
    fn display_only_and_refused_model_commands_keep_the_pending_card_confirmable() {
        let cases: [(&str, Vec<&str>, bool); 4] = [
            ("/model", vec![], true),
            ("/provider", vec![], true),
            ("/provider", vec!["unknown"], false),
            ("/model", vec!["--unknown"], false),
        ];
        for (command, args, expect_display) in cases {
            let root = tempfile::tempdir().unwrap();
            let mut config = gate_one_switching_config(root.path());
            let context = workspace_context(root.path());
            let (mut shell, card) = gate_one_shell(root.path(), &config);
            let before = (
                config.provider,
                config.model.clone(),
                config.planner_provider,
                config.planner_model.clone(),
            );
            let outcome = run_model_switch_command(&mut config, command, &args);
            if expect_display {
                assert!(matches!(
                    outcome.unwrap(),
                    model_switch::Outcome::Display(_)
                ));
            } else {
                assert!(outcome.is_err());
            }
            assert_eq!(
                (
                    config.provider,
                    config.model.clone(),
                    config.planner_provider,
                    config.planner_model.clone(),
                ),
                before
            );
            let resolved = resolve_approval(&shell, &card, false);
            let confirmed =
                confirm_gate_one(&mut shell, &config, &context, None, &resolved).unwrap();
            assert_eq!(confirmed.pins, pins_for(&config));
        }
    }

    #[test]
    fn gate_one_card_is_compact_only_in_non_strict_interactive_tty() {
        let root = tempfile::tempdir().unwrap();
        let mut config = session_config();
        config.workspace_root = root.path().to_path_buf();
        config.state_dir = root.path().join("state");
        config.eval_events_path = Some(root.path().join("events.jsonl"));
        let context = workspace_context(root.path());
        let identity = boundary_identity(&config, PackSelection::None, context.locator());

        let compact = render_gate_one_card(&config, &identity, &context, true, false).unwrap();
        assert!(compact.lines().count() <= 15, "{compact}");
        assert!(compact.contains("- 変更可能な範囲:"), "{compact}");
        assert!(
            compact.contains("- 確認: [y] 実行 / [n] キャンセル / [/detail] 詳細表示"),
            "{compact}"
        );
        assert!(!compact.contains("確認 ID"), "{compact}");

        for (interactive_tty, strict) in [(false, false), (true, true)] {
            let full = render_gate_one_card(&config, &identity, &context, interactive_tty, strict)
                .unwrap();
            assert!(
                full.contains("確認 ID (内容が1つでも変わると ID も変わります): sha256:"),
                "{full}"
            );
            assert!(full.contains(&identity.card_hash().unwrap()), "{full}");
        }
    }

    #[test]
    fn gate_one_card_render_follows_the_pack_context_locale() {
        let root = tempfile::tempdir().unwrap();
        let mut config = session_config();
        config.workspace_root = root.path().to_path_buf();
        config.state_dir = root.path().join("state");
        config.eval_events_path = Some(root.path().join("events.jsonl"));
        let context = workspace_context(root.path());
        let identity = boundary_identity(&config, PackSelection::None, context.locator());

        let english_context = context.clone().with_locale(GateOneLocale::En);
        let compact =
            render_gate_one_card(&config, &identity, &english_context, true, false).unwrap();
        let full =
            render_gate_one_card(&config, &identity, &english_context, false, false).unwrap();

        assert!(compact.contains("- Request:"), "{compact}");
        assert!(
            compact.contains("- Confirm: [y] run / [n] cancel / [/detail] details"),
            "{compact}"
        );
        assert!(!compact.contains("- 依頼:"), "{compact}");
        assert!(full.contains("## What will run"), "{full}");
        assert!(full.contains("- Request:"), "{full}");
        assert!(!full.contains("- 依頼:"), "{full}");

        let japanese = render_gate_one_card(&config, &identity, &context, false, false).unwrap();
        assert!(japanese.contains("- 依頼:"), "{japanese}");
        assert!(!japanese.contains("- Request:"), "{japanese}");
    }

    #[test]
    fn detail_shows_the_full_card_only_while_gate_one_awaits_confirmation() {
        let root = tempfile::tempdir().unwrap();
        let mut config = session_config();
        config.workspace_root = root.path().to_path_buf();
        config.state_dir = root.path().join("state");
        config.eval_events_path = Some(root.path().join("events.jsonl"));
        let context = workspace_context(root.path());
        let mut shell = crate::tui::boundary_shell::BoundaryShell::new(
            root.path().join("confirmations"),
            Some(root.path().join("events.jsonl")),
        );

        assert_eq!(
            render_gate_one_detail(&config, shell.state(), &context).unwrap(),
            DETAIL_REQUIRES_GATE_ONE
        );

        let identity = shell
            .begin_gate_one(
                python_cli_proposal(),
                "Python CLI filter",
                root.path(),
                pins(),
                PackSelection::None,
            )
            .unwrap()
            .clone();
        let before = shell.state().clone();
        let detail = render_gate_one_detail(&config, shell.state(), &context).unwrap();
        assert_eq!(shell.state(), &before);
        assert!(detail.contains("# Gate 1 — 実行前の確認"), "{detail}");
        assert!(
            detail.contains("確認 ID (内容が1つでも変わると ID も変わります): "),
            "{detail}"
        );
        assert!(detail.contains(&identity.card_hash().unwrap()), "{detail}");
        assert!(detail.contains("追加の検証パック: 選択なし"), "{detail}");
        assert!(detail.contains("ほかに利用可能な検証パック:"), "{detail}");
    }

    #[test]
    fn detail_renders_the_full_generic_gate_one_card() {
        let root = tempfile::tempdir().unwrap();
        let mut config = session_config();
        config.workspace_root = root.path().to_path_buf();
        config.state_dir = root.path().join("state");
        config.eval_events_path = Some(root.path().join("events.jsonl"));
        let context = workspace_context(root.path());
        let mut identity = boundary_identity(&config, PackSelection::None, context.locator());
        identity.profile = "generic".to_string();
        identity.task_family = TaskFamilyId::Unknown.as_str().to_string();
        identity.contract_ref =
            crate::tui::boundary_shell::generic_route::GENERIC_UNMEASURED_CONTRACT_REF.to_string();
        identity.contract_checks = vec![
            crate::tui::boundary_shell::generic_route::GENERIC_EXECUTION_HONESTY_CHECK.to_string(),
        ];
        identity.band_full = 0;
        identity.band_denominator = 0;
        identity.band_rate = "未計測".to_string();
        identity.band_arm = "未計測".to_string();
        identity.band_measurement = "未計測".to_string();
        identity.band_source = "未計測".to_string();
        identity.full_meaning =
            crate::tui::boundary_shell::generic_route::GENERIC_FULL_MEANING.to_string();
        let card_hash = identity.card_hash().unwrap();
        let state = crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation {
            identity,
            card_hash: card_hash.clone(),
        };

        let detail = render_gate_one_detail(&config, &state, &context).unwrap();

        assert!(detail.contains("# Gate 1 — 実行前の確認"), "{detail}");
        assert!(
            detail.contains(crate::tui::boundary_shell::generic_route::GENERIC_GATE_ONE_NOTICE),
            "{detail}"
        );
        assert!(
            detail.contains("- プロファイル: generic（未計測）"),
            "{detail}"
        );
        assert!(detail.contains("generic_execution_honesty"), "{detail}");
        assert!(detail.contains(&card_hash), "{detail}");
        assert!(!detail.contains("（概要）"), "{detail}");
    }

    #[test]
    fn detail_slash_is_other_input_and_refuses_arguments() {
        let hash = format!("sha256:{}", "a".repeat(64));
        for line in ["/detail", "/detail extra", "/detail  extra"] {
            assert_eq!(
                handle_gate_one_input(line, line, Some(&hash), false, true, false,),
                GateOneInput::Other,
                "{line}"
            );
        }
        assert!(
            require_no_arguments(&crate::tui::slash::parse_words("/detail"), "/detail").is_ok()
        );
        assert_eq!(
            require_no_arguments(&crate::tui::slash::parse_words("/detail extra"), "/detail")
                .unwrap_err()
                .to_string(),
            "usage: /detail"
        );
    }

    /// Issue #1455: on the compact card (interactive TTY, non-strict) a model or
    /// provider switch while the card awaits is shown by `/detail` as the
    /// original card plus a note, the card stays awaiting confirmation, and
    /// `y`, bare `/confirm`, and `/confirm <hash>` are all refused without
    /// recording a confirmation or event.
    #[test]
    fn compact_card_sequence_switch_detail_note_and_refusals() {
        for (command, args, changed_role) in [
            ("/model", vec!["m2"], "executor model"),
            ("/provider", vec!["lm-studio"], "executor provider"),
        ] {
            for approval in ["y", "/confirm", "explicit"] {
                let root = tempfile::tempdir().unwrap();
                let workspace = root.path().canonicalize().unwrap();
                let mut config = gate_one_switching_config(&workspace);
                config.eval_events_path = Some(workspace.join("events.jsonl"));
                let context = workspace_context(&workspace);
                let (mut shell, card) = gate_one_shell(&workspace, &config);
                let identity = match shell.state() {
                    crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation {
                        identity,
                        ..
                    } => identity.clone(),
                    state => panic!("unexpected state: {state:?}"),
                };
                let compact =
                    render_gate_one_card(&config, &identity, &context, true, false).unwrap();
                assert!(compact.lines().count() <= 15, "{compact}");
                assert!(compact.contains("[/detail]"), "{compact}");

                let before_switch =
                    render_gate_one_detail(&config, shell.state(), &context).unwrap();
                assert!(
                    !before_switch.contains("model or provider changed"),
                    "{before_switch}"
                );

                let outcome = run_model_switch_command(&mut config, command, &args).unwrap();
                assert!(matches!(outcome, model_switch::Outcome::Applied(_)));

                let awaiting = format!("{:?}", shell.state());
                let detail = render_gate_one_detail(&config, shell.state(), &context).unwrap();
                assert_eq!(format!("{:?}", shell.state()), awaiting);
                assert!(matches!(
                    shell.state(),
                    crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation { .. }
                ));
                assert!(
                    detail.starts_with(&format!("{before_switch}\n\n")),
                    "the original card is not the byte-for-byte prefix: {detail}"
                );
                assert!(detail.contains(changed_role), "{detail}");
                assert!(
                    detail.contains("approval of this card will be refused"),
                    "{detail}"
                );
                assert!(detail.contains("Submit the request again"), "{detail}");
                assert!(
                    detail.contains("restore the previous model/provider"),
                    "{detail}"
                );
                assert!(detail.contains("/cancel"), "{detail}");

                let line = match approval {
                    "y" => "y".to_string(),
                    "/confirm" => "/confirm".to_string(),
                    _ => format!("/confirm {card}"),
                };
                let GateOneInput::Confirm { supplied_hash } = handle_gate_one_input(
                    &line,
                    &line,
                    awaiting_confirmation_hash(shell.state()),
                    false,
                    true,
                    false,
                ) else {
                    panic!("{approval} was not a confirmation input");
                };
                let resolved =
                    resolve_confirmation_hash(shell.state(), &supplied_hash, false).unwrap();
                let refused =
                    confirm_gate_one(&mut shell, &config, &context, None, &resolved).unwrap_err();
                assert!(refused.starts_with("Confirmation refused: "), "{refused}");
                assert!(refused.contains("model or provider changed"), "{refused}");
                assert!(refused.contains(changed_role), "{refused}");
                assert_eq!(format!("{:?}", shell.state()), awaiting);
                assert!(matches!(
                    shell.state(),
                    crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation { .. }
                ));
                assert_eq!(count_entries(&workspace.join("confirmations")), 0);
                let events =
                    std::fs::read_to_string(workspace.join("events.jsonl")).unwrap_or_default();
                assert!(
                    !events.contains("\"event\":\"route_confirmed\""),
                    "{events}"
                );
            }
        }
    }

    /// Issue #1455: without a switch, `/detail` is byte-identical to the full
    /// card it showed before.
    #[test]
    fn detail_without_a_pin_switch_is_byte_identical_to_the_full_card() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let mut config = gate_one_switching_config(&workspace);
        config.eval_events_path = Some(workspace.join("events.jsonl"));
        let context = workspace_context(&workspace);
        let (shell, _card) = gate_one_shell(&workspace, &config);
        let identity = match shell.state() {
            crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation {
                identity, ..
            } => identity.clone(),
            state => panic!("unexpected state: {state:?}"),
        };

        let detail = render_gate_one_detail(&config, shell.state(), &context).unwrap();
        let card = render_gate_one_full_card(&config, &identity, &context).unwrap();

        assert_eq!(detail, card);
        assert!(!detail.contains("model or provider changed"), "{detail}");
    }

    /// Issue #1455: a registered secret used as the switched-to model name is
    /// masked on the `/detail` note path, not only on the card path.
    #[test]
    fn detail_pin_note_masks_a_registered_secret_model_name() {
        use crate::sensitive_data::{SecretCatalog, install_scope};

        const CANARY: &str = "SYNTHETIC_DETAIL_PIN_MODEL_1455";
        crate::sensitive_data::reset_scopes_for_tests();
        let _reset = ScopeReset;
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let mut config = gate_one_switching_config(&workspace);
        config.eval_events_path = Some(workspace.join("events.jsonl"));
        let context = workspace_context(&workspace);
        let (shell, _card) = gate_one_shell(&workspace, &config);
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_API_KEY", CANARY)
            .unwrap();
        install_scope(
            catalog,
            Some(&workspace),
            config.eval_events_path.as_deref(),
        );
        crate::sensitive_data::set_current(None);

        run_model_switch_command(&mut config, "/model", &[CANARY]).unwrap();
        let detail = render_gate_one_detail(&config, shell.state(), &context).unwrap();

        assert!(!detail.contains(CANARY), "{detail}");
        assert!(detail.contains("<redacted>"), "{detail}");
        assert!(detail.contains("executor model"), "{detail}");
        assert!(
            detail.contains("approval of this card will be refused"),
            "{detail}"
        );
        assert!(matches!(
            shell.state(),
            crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation { .. }
        ));
    }

    /// Issue #1455 fix1: control-character and Bidi names in the `/detail`
    /// note are replaced with the fixed placeholder.
    #[test]
    fn detail_pin_note_hides_control_and_bidi_names() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let mut config = gate_one_switching_config(&workspace);
        config.eval_events_path = Some(workspace.join("events.jsonl"));
        let context = workspace_context(&workspace);
        let (shell, _card) = gate_one_shell(&workspace, &config);
        let control = "executor\u{001b}name";
        let bidi = "planner\u{202E}name";
        config.model = control.to_string();
        config.planner_model = bidi.to_string();

        let detail = render_gate_one_detail(&config, shell.state(), &context).unwrap();

        assert!(!detail.contains(control), "{detail}");
        assert!(!detail.contains(bidi), "{detail}");
        assert!(!detail.contains('\u{001b}'), "{detail}");
        assert!(!detail.contains('\u{202E}'), "{detail}");
        assert_eq!(
            detail
                .matches("<name not shown: control characters>")
                .count(),
            2,
            "{detail}"
        );
        assert!(detail.contains("executor model"), "{detail}");
        assert!(detail.contains("planner model"), "{detail}");
    }

    /// Issue #1455 fix4b: a request heading and double spaces in the executor
    /// model name keep the `/detail` note line identical to the note source.
    /// 注記の行頭の形は守らない：注記はいつも固定の文 `Note: …` で始まり、差し込む値は `display_value` が改行と制御文字を含む名前を置き換えるので、注記の中に新しい行頭はできない。
    #[test]
    fn detail_pin_note_model_name_with_request_heading_stays_plain() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let mut config = gate_one_switching_config(&workspace);
        config.eval_events_path = Some(workspace.join("events.jsonl"));
        let (shell, _card) = gate_one_shell(&workspace, &config);
        let identity = match shell.state() {
            crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation {
                identity, ..
            } => identity.clone(),
            state => panic!("unexpected state: {state:?}"),
        };

        for locale in [GateOneLocale::Ja, GateOneLocale::En] {
            let context = workspace_context(&workspace).with_locale(locale);
            let heading = locale.copy().request_heading;
            config.model = format!("model {heading}first  second");
            let expected_note = gate_one_detail_pin_note(&config, &identity).unwrap();
            let detail = render_gate_one_detail(&config, shell.state(), &context).unwrap();
            assert!(
                detail.ends_with(&format!("\n\n{expected_note}")),
                "{locale:?}: {detail}"
            );
            assert_eq!(
                detail.lines().find(|line| line.starts_with("Note: ")),
                Some(expected_note.as_str()),
                "{locale:?}: {detail}"
            );
        }
    }

    /// Issue #1455 fix4b: a newline plus request heading text in an executor or
    /// planner model name cannot create a new heading line in the `/detail` note.
    /// 注記の行頭の形は守らない：注記はいつも固定の文 `Note: …` で始まり、差し込む値は `display_value` が改行と制御文字を含む名前を置き換えるので、注記の中に新しい行頭はできない。
    #[test]
    fn detail_pin_note_newlines_in_model_names_cannot_make_a_heading_line() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let mut base = gate_one_switching_config(&workspace);
        base.eval_events_path = Some(workspace.join("events.jsonl"));
        let (shell, _card) = gate_one_shell(&workspace, &base);
        let identity = match shell.state() {
            crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation {
                identity, ..
            } => identity.clone(),
            state => panic!("unexpected state: {state:?}"),
        };

        for locale in [GateOneLocale::Ja, GateOneLocale::En] {
            let context = workspace_context(&workspace).with_locale(locale);
            let heading = locale.copy().request_heading;
            for newline in ['\n', '\r', '\u{2028}', '\u{2029}'] {
                for planner in [false, true] {
                    let mut config = base.clone();
                    let value = format!("value{newline}{heading}tail");
                    if planner {
                        config.planner_model = value;
                    } else {
                        config.model = value;
                    }
                    let expected_note = gate_one_detail_pin_note(&config, &identity).unwrap();
                    assert!(
                        !expected_note
                            .chars()
                            .any(|ch| matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}')),
                        "{locale:?} planner={planner} {newline:?}: {expected_note:?}"
                    );
                    assert!(
                        expected_note.contains("<name not shown: control characters>"),
                        "{locale:?} planner={planner} {newline:?}: {expected_note:?}"
                    );
                    let detail = render_gate_one_detail(&config, shell.state(), &context).unwrap();
                    assert!(
                        detail.ends_with(&format!("\n\n{expected_note}")),
                        "{locale:?} planner={planner} {newline:?}: {detail}"
                    );
                    let note = detail.rsplit("\n\n").next().unwrap();
                    assert!(!note.contains('\n'), "{note:?}");
                    assert!(!note.starts_with(heading), "{note:?}");
                    assert_eq!(
                        detail
                            .lines()
                            .filter(|line| line.starts_with(heading))
                            .count(),
                        1,
                        "{locale:?} planner={planner} {newline:?}: {detail}"
                    );
                }
            }
        }
    }

    /// Issue #1455 fix4b: every provider display label has no line break or
    /// control character and passes through `display_value` unchanged.
    #[test]
    fn provider_display_labels_pass_display_value_unchanged() {
        use crate::config::{Provider, ProviderRole};

        let display_value = crate::tui::boundary_shell::pin_check::display_value;
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let mut config = pin_config(&workspace, "ollama", "m1", "m1");
        let providers = [
            Provider::Ollama,
            Provider::LmStudio,
            Provider::Openai,
            Provider::Gemini,
            Provider::Anthropic,
        ];
        for provider in providers {
            let expected = match provider {
                Provider::Ollama => "ollama",
                Provider::LmStudio => "lm-studio",
                Provider::Openai => "openai",
                Provider::Gemini => "gemini",
                Provider::Anthropic => "anthropic",
            };
            config.provider = provider;
            config.planner_provider = provider;
            for role in [ProviderRole::Executor, ProviderRole::Planner] {
                let label = config.provider_label(role);
                assert_eq!(label, expected, "{provider:?} {role:?}");
                assert!(!label.chars().any(char::is_control), "{label:?}");
                assert!(
                    !label
                        .chars()
                        .any(|ch| matches!(ch, '\u{2028}' | '\u{2029}')),
                    "{label:?}"
                );
                assert_eq!(display_value(label), label, "{label:?}");
            }
        }
        let compat = compatible_pin_config(&workspace, "m1", "m1");
        let label = compat.provider_label(ProviderRole::Executor);
        assert_eq!(label, "openai-compatible");
        assert!(!label.chars().any(char::is_control), "{label:?}");
        assert!(
            !label
                .chars()
                .any(|ch| matches!(ch, '\u{2028}' | '\u{2029}')),
            "{label:?}"
        );
        assert_eq!(display_value(label), label, "{label:?}");
    }

    #[test]
    fn compact_card_scrubs_spaced_and_multiline_secrets_without_losing_its_lines() {
        crate::sensitive_data::reset_scopes_for_tests();
        let root = tempfile::tempdir().unwrap();
        let mut config = session_config();
        config.workspace_root = root.path().to_path_buf();
        config.state_dir = root.path().join("state");
        config.eval_events_path = Some(root.path().join("events.jsonl"));
        let spaced = "SYNTHETIC_GATE_SPACE_A  SYNTHETIC_GATE_SPACE_B";
        let multiline = "SYNTHETIC_GATE_NL_A\nSYNTHETIC_GATE_NL_B";
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        for value in [spaced, multiline] {
            catalog
                .register_credential("SYNTHETIC_API_KEY", value)
                .unwrap();
        }
        crate::sensitive_data::install_scope(catalog, None, config.eval_events_path.as_deref());
        crate::sensitive_data::set_current(None);
        let context = workspace_context(root.path());

        for request in [
            format!("left   {spaced}   right"),
            format!("left {multiline} right"),
        ] {
            let identity = crate::tui::boundary_shell::confirmation::ConfirmationIdentity::new(
                request.clone(),
                &config.workspace_root,
                &python_cli_route(),
                crate::tui::boundary_shell::band_catalog::value_for(
                    "python-cli",
                    IntentId::Create,
                    TaskFamilyId::Filter,
                )
                .unwrap(),
                pins(),
                crate::tui::boundary_shell::confirmation::PackSelection::None,
            )
            .unwrap();
            let card = render_gate_one_card(&config, &identity, &context, true, false).unwrap();
            assert!(card.lines().count() <= 15, "{card}");
            assert!(card.contains("- 依頼: left <redacted> right"), "{card}");
            assert!(!card.contains(spaced), "{card}");
            assert!(!card.contains(multiline), "{card}");
            for required in [
                "- 変更可能な範囲:",
                "- 計画モデル: ollama / planner",
                "- 実行モデル: ollama / executor",
                "- 必須チェック: C1 — 実行動作",
                "- 追加の検証パック: 選択なし",
                "- 確認: [y] 実行 / [n] キャンセル / [/detail] 詳細表示",
            ] {
                assert!(card.contains(required), "{card}");
            }
        }
        crate::sensitive_data::reset_scopes_for_tests();
    }

    /// A terminal presentation for `identity`, using its own card hash.
    fn terminal_for(
        identity: &crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
        full: bool,
    ) -> crate::tui::boundary_shell::acceptance::TerminalPresentation {
        crate::tui::boundary_shell::acceptance::TerminalPresentation::new(
            identity.card_hash().unwrap(),
            "# sheet\n\n- Command succeeded: false\n\n## 5. Stop reason\nfailed".to_string(),
            full,
            (!full).then(|| "failed".to_string()),
        )
        .unwrap()
    }

    fn pin_config(
        workspace: &std::path::Path,
        provider: &str,
        model: &str,
        planner_model: &str,
    ) -> Config {
        let mut config = Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            workspace.to_str().unwrap(),
            "--no-preset",
            "--provider",
            provider,
            "--model",
            model,
            "--planner-model",
            planner_model,
        ]))
        .unwrap();
        config.state_dir = workspace.join("state");
        config.eval_events_path = Some(workspace.join("events.jsonl"));
        config
    }

    fn compatible_pin_config(
        workspace: &std::path::Path,
        model: &str,
        planner_model: &str,
    ) -> Config {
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
            model,
            "--planner-model",
            planner_model,
        ])
        .unwrap();
        let mut config =
            Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options).unwrap();
        config.state_dir = workspace.join("state");
        config.eval_events_path = Some(workspace.join("events.jsonl"));
        config
    }

    fn write_stop_evidence(config: &Config, gate: &str) {
        let events = config.eval_events_path.as_ref().unwrap();
        std::fs::create_dir_all(events.parent().unwrap()).unwrap();
        let event = match gate {
            "gate_3" => serde_json::json!({
                "event": "tui_command_stop",
                "ok": true,
                "status": "completed",
                "assurance_level": "full",
                "final_acceptance_status": "full_success",
                "effective_profile": "python-cli",
                "profile": "python-cli",
            }),
            _ => serde_json::json!({
                "event": "tui_command_stop",
                "ok": false,
                "status": "failed",
                "effective_profile": "python-cli",
                "profile": "python-cli",
                "stop_reason": "failed",
                "recovery_ultra_plan_path": ".commandagent/plans/recovery.yaml",
            }),
        };
        std::fs::write(events, format!("{event}\n")).unwrap();
    }

    fn shell_at_gate_with_pins(
        workspace: &std::path::Path,
        config: &Config,
        gate: &str,
        pins: ExecutionPins,
    ) -> (
        crate::tui::boundary_shell::BoundaryShell,
        crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
    ) {
        write_stop_evidence(config, gate);
        let mut shell = boundary_shell_for(config);
        let identity = shell
            .begin_gate_one(
                python_cli_proposal(),
                "Python CLI filter",
                workspace,
                pins,
                PackSelection::None,
            )
            .unwrap()
            .clone();
        let card = identity.card_hash().unwrap();
        shell.confirm(&card).unwrap();
        shell.dispatch(|_| Ok("done".to_string())).unwrap();
        let full = gate == "gate_3";
        shell
            .present_terminal(
                "# sheet\n\n- Command succeeded: false\n\n## 5. Stop reason\nfailed".to_string(),
                full,
                (!full).then(|| "failed".to_string()),
            )
            .unwrap();
        if full {
            assert!(matches!(
                shell.state(),
                crate::tui::boundary_shell::BoundaryState::AcceptanceReady(_)
            ));
        } else {
            assert!(matches!(
                shell.state(),
                crate::tui::boundary_shell::BoundaryState::FailureReady(_)
            ));
        }
        (shell, identity)
    }

    fn shell_at_gate(
        workspace: &std::path::Path,
        config: &Config,
        gate: &str,
    ) -> (
        crate::tui::boundary_shell::BoundaryShell,
        crate::tui::boundary_shell::confirmation::ConfirmationIdentity,
    ) {
        shell_at_gate_with_pins(workspace, config, gate, pins_for(config))
    }

    fn write_recovery_plan(workspace: &std::path::Path) {
        let plans = workspace.join(".commandagent/plans");
        std::fs::create_dir_all(&plans).unwrap();
        std::fs::write(
            plans.join("recovery.yaml"),
            "goal: \"repair the CLI\"\nprofile: \"python-cli\"\nstyle: \"default\"\nintent: \"recover\"\nphases:\n  - id: \"repair\"\n    prompt: \"repair the failing run\"\n",
        )
        .unwrap();
    }

    fn directive_round_plans(workspace: &std::path::Path) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(crate::runtime_paths::plans_dir(workspace))
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().path())
                    .filter(|path| {
                        path.file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| name.starts_with("directive-round-"))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn snapshot_tree(root: &std::path::Path) -> std::collections::BTreeMap<String, Vec<u8>> {
        fn visit(
            root: &std::path::Path,
            dir: &std::path::Path,
            files: &mut std::collections::BTreeMap<String, Vec<u8>>,
        ) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    visit(root, &path, files);
                } else {
                    let relative = path
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned();
                    files.insert(relative, std::fs::read(&path).unwrap());
                }
            }
        }
        let mut files = std::collections::BTreeMap::new();
        visit(root, root, &mut files);
        files
    }

    #[test]
    fn directive_confirmation_refuses_switched_pins_for_gate_three_and_gate_four() {
        for gate in ["gate_3", "gate_4"] {
            for (command, args, changed_role) in [
                ("/model", vec!["executor-m2"], "executor model"),
                ("/provider", vec!["lm-studio"], "executor provider"),
            ] {
                let root = tempfile::tempdir().unwrap();
                let workspace = root.path().canonicalize().unwrap();
                let original = pin_config(&workspace, "ollama", "executor-m1", "planner-m1");
                let mut config = original.clone();
                write_recovery_plan(&workspace);
                let (mut shell, identity) = shell_at_gate(&workspace, &config, gate);
                let directive = begin_directive_for(
                    &mut shell,
                    Some(&identity),
                    &config,
                    "repair the CLI",
                    "run-001",
                    1,
                )
                .unwrap()
                .clone();
                let directive_hash = directive.hash().to_string();
                let awaiting = format!("{:?}", shell.state());
                let recorded = identity.pins.clone();

                let outcome = run_model_switch_command(&mut config, command, &args).unwrap();
                assert!(matches!(outcome, model_switch::Outcome::Applied(_)));

                let refused =
                    confirm_directive_for(&mut shell, &identity, &config, &directive_hash)
                        .unwrap_err();
                assert!(
                    refused.starts_with("Directive confirmation refused: "),
                    "{refused}"
                );
                assert!(refused.contains(changed_role), "{refused}");
                if command == "/provider" {
                    assert!(refused.contains("planner provider"), "{refused}");
                    assert!(
                        refused.contains("(executor provider, planner provider)"),
                        "{refused}"
                    );
                } else {
                    assert!(refused.contains("(executor model)"), "{refused}");
                }
                for value in [
                    recorded.executor_provider.as_str(),
                    recorded.executor_model.as_str(),
                    recorded.planner_provider.as_str(),
                    recorded.planner_model.as_str(),
                ] {
                    assert!(refused.contains(value), "{refused}");
                }
                assert!(refused.contains("/confirm-directive"), "{refused}");
                assert!(refused.contains("/exit"), "{refused}");
                assert!(!refused.contains("/cancel"), "{refused}");
                assert!(!refused.contains("http://"), "{refused}");
                assert!(!refused.contains("https://"), "{refused}");
                assert!(!refused.contains("start again"), "{refused}");

                let confirmation_root = config.state_dir.join("boundary-directive-confirmations");
                let freeze_root = config.state_dir.join("boundary-regression-freezes");
                assert_eq!(count_entries(&confirmation_root), 0);
                assert_eq!(count_entries(&freeze_root), 0);
                assert!(directive_round_plans(&workspace).is_empty());
                let events =
                    std::fs::read_to_string(config.eval_events_path.as_ref().unwrap()).unwrap();
                assert!(
                    !events.contains("\"event\":\"human_directive_confirmed\""),
                    "{events}"
                );
                assert_eq!(format!("{:?}", shell.state()), awaiting);

                config = original;
                let restored =
                    confirm_directive_for(&mut shell, &identity, &config, &directive_hash).unwrap();
                assert_eq!(restored.hash(), directive_hash);
                let continuation = shell
                    .prepare_confirmed_continuation(
                        &config.workspace_root,
                        config.eval_events_path.as_deref().unwrap(),
                        &identity,
                        &restored,
                    )
                    .unwrap();
                assert_eq!(continuation.directive_hash, directive_hash);
                assert!(continuation.plan_path.is_file());
                assert_eq!(directive_round_plans(&workspace).len(), 1);
                if gate == "gate_3" {
                    assert!(count_entries(&freeze_root) > 0);
                } else {
                    assert_eq!(count_entries(&freeze_root), 0);
                }
            }
        }
    }

    #[test]
    fn directive_refuses_switched_pins_before_proposal_at_gate_three_and_gate_four() {
        let repository = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        for gate in ["gate_3", "gate_4"] {
            for restored_startup in [false, true] {
                let root = tempfile::tempdir().unwrap();
                let workspace = root.path().canonicalize().unwrap();
                let config_a = pin_config(&workspace, "ollama", "executor-m1", "planner-m1");
                let (mut shell, identity) = shell_at_gate(&workspace, &config_a, gate);
                let identity = if restored_startup {
                    begin_directive_for(
                        &mut shell,
                        Some(&identity),
                        &config_a,
                        "prior directive",
                        "run-001",
                        1,
                    )
                    .unwrap()
                    .hash()
                    .to_string();
                    let mut restored = boundary_shell_for(&config_a);
                    let restored_identity = restored.restore_latest_terminal().unwrap().unwrap();
                    shell = restored;
                    restored_identity
                } else {
                    identity
                };
                let config_after = if restored_startup {
                    pin_config(&workspace, "ollama", "executor-m2", "planner-m1")
                } else {
                    let mut switched = config_a.clone();
                    run_model_switch_command(&mut switched, "/model", &["executor-m2"]).unwrap();
                    switched
                };
                let directives = config_a.state_dir.join("boundary-directives");
                let sessions = config_a.state_dir.join("boundary-sessions");
                let before_directives = snapshot_tree(&directives);
                let before_sessions = snapshot_tree(&sessions);
                let before_events =
                    std::fs::read_to_string(config_a.eval_events_path.as_ref().unwrap()).unwrap();
                let before_state = format!("{:?}", shell.state());
                let before_round = shell.next_directive_round("run-001").unwrap();
                let recorded = identity.pins.clone();

                let refused = begin_directive_for(
                    &mut shell,
                    Some(&identity),
                    &config_after,
                    "blocked directive",
                    "run-001",
                    before_round,
                )
                .unwrap_err();
                assert!(refused.starts_with("Directive refused: "), "{refused}");
                assert!(refused.contains("model or provider changed"), "{refused}");
                assert!(refused.contains("executor model"), "{refused}");
                for value in [
                    recorded.executor_provider.as_str(),
                    recorded.executor_model.as_str(),
                    recorded.planner_provider.as_str(),
                    recorded.planner_model.as_str(),
                ] {
                    assert!(refused.contains(value), "{refused}");
                }
                assert!(refused.contains("/directive"), "{refused}");
                assert!(refused.contains("/exit"), "{refused}");
                assert!(!refused.contains("/cancel"), "{refused}");
                assert!(!refused.contains("start again"), "{refused}");
                assert!(!refused.contains("http://"), "{refused}");

                assert_eq!(snapshot_tree(&directives), before_directives);
                assert_eq!(snapshot_tree(&sessions), before_sessions);
                assert_eq!(
                    std::fs::read_to_string(config_a.eval_events_path.as_ref().unwrap()).unwrap(),
                    before_events
                );
                assert_eq!(format!("{:?}", shell.state()), before_state);
                assert_eq!(shell.next_directive_round("run-001").unwrap(), before_round);

                if gate == "gate_4" {
                    let (changed, _directory) = begin_gate_four_pack_change(
                        &mut shell,
                        &identity,
                        &config_after,
                        "cli-assist@1.1.0",
                        &workspace_context(repository),
                    )
                    .unwrap();
                    assert!(matches!(
                        &changed.pack,
                        PackSelection::Pinned { id, version, .. }
                            if id == "cli-assist" && version == "1.1.0"
                    ));
                    assert_eq!(changed.pins, pins_for(&config_after));
                }
            }
        }
    }

    #[test]
    fn directive_pin_refusal_reports_planner_only_and_openai_compatible_records() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let config_a = pin_config(&workspace, "ollama", "executor-m1", "planner-m1");
        let (mut shell, identity) = shell_at_gate(&workspace, &config_a, "gate_4");
        let planner_only = pin_config(&workspace, "ollama", "executor-m1", "planner-m2");
        let refused = begin_directive_for(
            &mut shell,
            Some(&identity),
            &planner_only,
            "repair",
            "run-001",
            1,
        )
        .unwrap_err();
        assert!(refused.starts_with("Directive refused: "), "{refused}");
        assert!(refused.contains("(planner model)"), "{refused}");
        assert!(!refused.contains("(executor model"), "{refused}");
        assert!(!refused.contains("executor provider"), "{refused}");
        assert!(!refused.contains("planner provider"), "{refused}");
        assert!(matches!(
            shell.state(),
            crate::tui::boundary_shell::BoundaryState::FailureReady(_)
        ));
        assert_eq!(
            count_entries(&config_a.state_dir.join("boundary-directives")),
            0
        );

        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let mut config = compatible_pin_config(&workspace, "served-model-a", "planner-model-a");
        let (mut shell, identity) = shell_at_gate(&workspace, &config, "gate_4");
        let directive =
            begin_directive_for(&mut shell, Some(&identity), &config, "repair", "run-001", 1)
                .unwrap()
                .clone();
        let outcome = run_model_switch_command(&mut config, "/provider", &["ollama"]).unwrap();
        assert!(matches!(outcome, model_switch::Outcome::Applied(_)));
        let refused =
            confirm_directive_for(&mut shell, &identity, &config, directive.hash()).unwrap_err();
        assert!(
            refused.starts_with("Directive confirmation refused: "),
            "{refused}"
        );
        assert!(
            refused.contains("(executor provider, planner provider)"),
            "{refused}"
        );
        assert!(refused.contains("openai-compatible"), "{refused}");
        assert!(refused.contains("served-model-a"), "{refused}");
        assert!(refused.contains("planner-model-a"), "{refused}");
        assert!(!refused.contains("127.0.0.1"), "{refused}");
        assert!(!refused.contains("http://"), "{refused}");
        assert!(!refused.contains("https://"), "{refused}");
        assert!(matches!(
            shell.state(),
            crate::tui::boundary_shell::BoundaryState::AwaitingDirectiveConfirmation { .. }
        ));
        assert_eq!(
            count_entries(&config.state_dir.join("boundary-directive-confirmations")),
            0
        );
    }

    #[test]
    fn gate_four_pack_change_refreshes_card_pins_and_matches_route_event() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let mut config = pin_config(&workspace, "ollama", "executor-m1", "planner-m1");
        let mut initial_pins = pins_for(&config);
        initial_pins.preset = "saved-preset".to_string();
        initial_pins.think = Some(crate::config::OllamaThink::Low);
        let (mut shell, identity) =
            shell_at_gate_with_pins(&workspace, &config, "gate_4", initial_pins);
        let context = workspace_context(std::path::Path::new(env!("CARGO_MANIFEST_DIR")));
        run_model_switch_command(&mut config, "/provider", &["lm-studio"]).unwrap();
        let old_hash = identity.card_hash().unwrap();
        let (new_hash, directory) = {
            let (changed, directory) = begin_gate_four_pack_change(
                &mut shell,
                &identity,
                &config,
                "cli-assist@1.1.0",
                &context,
            )
            .unwrap();
            assert_eq!(changed.request, identity.request);
            assert_eq!(changed.pins.executor_provider, "lm-studio");
            assert_eq!(changed.pins.executor_model, "executor-m1");
            assert_eq!(changed.pins.planner_provider, "lm-studio");
            assert_eq!(changed.pins.planner_model, "planner-m1");
            assert_eq!(changed.pins.preset, "saved-preset");
            assert_eq!(changed.pins.think, Some(crate::config::OllamaThink::Low));
            assert!(matches!(
                &changed.pack,
                PackSelection::Pinned { id, version, .. }
                    if id == "cli-assist" && version == "1.1.0"
            ));
            let new_hash = changed.card_hash().unwrap();
            let mut stale = changed.clone();
            stale.pins = identity.pins.clone();
            let stale_hash = stale.card_hash().unwrap();
            assert_ne!(new_hash, old_hash);
            assert_ne!(new_hash, stale_hash);

            let full_card = render_gate_one_full_card(&config, changed, &context).unwrap();
            let compact_card =
                render_gate_one_card(&config, changed, &context, true, false).unwrap();
            for (name, card) in [("full", &full_card), ("compact", &compact_card)] {
                for expected in ["lm-studio / executor-m1", "lm-studio / planner-m1"] {
                    assert!(
                        card.contains(expected),
                        "{name} card missing {expected}: {card}"
                    );
                }
                for stale_value in ["ollama / executor-m1", "ollama / planner-m1"] {
                    assert!(
                        !card.contains(stale_value),
                        "{name} card kept {stale_value}: {card}"
                    );
                }
            }
            assert!(full_card.contains("saved-preset"), "{full_card}");

            let events =
                std::fs::read_to_string(config.eval_events_path.as_ref().unwrap()).unwrap();
            let route = events
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .rfind(|value| {
                    value.get("event").and_then(serde_json::Value::as_str) == Some("route_proposed")
                        && value
                            .get("classifier_parse_reason")
                            .and_then(serde_json::Value::as_str)
                            == Some("gate_4_pack_change")
                })
                .expect("gate 4 route_proposed event");
            assert_eq!(
                route.get("card_hash").and_then(serde_json::Value::as_str),
                Some(new_hash.as_str())
            );
            assert_ne!(
                route.get("card_hash").and_then(serde_json::Value::as_str),
                Some(stale_hash.as_str())
            );
            (new_hash, directory)
        };
        let confirmed = confirm_gate_one(
            &mut shell,
            &config,
            &context,
            directory.as_deref(),
            &new_hash,
        )
        .unwrap();
        assert_eq!(confirmed.pins.executor_provider, "lm-studio");
        assert_eq!(confirmed.pins.planner_provider, "lm-studio");
        assert_eq!(confirmed.pins.preset, "saved-preset");
        assert_eq!(confirmed.pins.think, Some(crate::config::OllamaThink::Low));
    }

    #[test]
    fn switching_again_after_a_pack_change_card_is_refused_at_gate_one() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let mut config = pin_config(&workspace, "ollama", "executor-m1", "planner-m1");
        let (mut shell, identity) = shell_at_gate(&workspace, &config, "gate_4");
        let context = workspace_context(std::path::Path::new(env!("CARGO_MANIFEST_DIR")));
        run_model_switch_command(&mut config, "/provider", &["lm-studio"]).unwrap();
        let card = begin_gate_four_pack_change(
            &mut shell,
            &identity,
            &config,
            "cli-assist@1.1.0",
            &context,
        )
        .unwrap()
        .0
        .card_hash()
        .unwrap();
        run_model_switch_command(&mut config, "/model", &["executor-m3"]).unwrap();
        let refused = confirm_gate_one(&mut shell, &config, &context, None, &card).unwrap_err();
        assert!(refused.starts_with("Confirmation refused: "), "{refused}");
        assert!(refused.contains("Gate 1 card"), "{refused}");
        assert!(refused.contains("executor model"), "{refused}");
        assert!(matches!(
            shell.state(),
            crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation { .. }
        ));
        let events = std::fs::read_to_string(config.eval_events_path.as_ref().unwrap()).unwrap();
        assert_eq!(
            events.matches("\"event\":\"route_confirmed\"").count(),
            1,
            "{events}"
        );
    }

    #[test]
    fn directive_pin_check_follows_state_then_hash_then_pins() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let config_a = pin_config(&workspace, "ollama", "executor-m1", "planner-m1");
        let config_b = pin_config(&workspace, "ollama", "executor-m2", "planner-m1");
        let (mut shell, identity) = shell_at_gate(&workspace, &config_a, "gate_4");
        let wrong_hash = format!("sha256:{}", "0".repeat(64));
        let before_state = format!("{:?}", shell.state());
        let state_refusal =
            confirm_directive_for(&mut shell, &identity, &config_b, &wrong_hash).unwrap_err();
        assert!(
            state_refusal.starts_with("Directive confirmation refused: "),
            "{state_refusal}"
        );
        assert!(
            state_refusal.contains("no Gate 4 directive is awaiting confirmation"),
            "{state_refusal}"
        );
        assert!(
            !state_refusal.contains("model or provider changed"),
            "{state_refusal}"
        );
        assert_eq!(format!("{:?}", shell.state()), before_state);

        let directive = begin_directive_for(
            &mut shell,
            Some(&identity),
            &config_a,
            "repair",
            "run-001",
            1,
        )
        .unwrap()
        .clone();
        let hash_refusal =
            confirm_directive_for(&mut shell, &identity, &config_b, &wrong_hash).unwrap_err();
        assert!(
            hash_refusal.starts_with("Directive confirmation refused: "),
            "{hash_refusal}"
        );
        assert!(
            hash_refusal.contains("directive identity changed"),
            "{hash_refusal}"
        );
        assert!(
            !hash_refusal.contains("model or provider changed"),
            "{hash_refusal}"
        );
        assert!(matches!(
            shell.state(),
            crate::tui::boundary_shell::BoundaryState::AwaitingDirectiveConfirmation { .. }
        ));
        let pin_refusal =
            confirm_directive_for(&mut shell, &identity, &config_b, directive.hash()).unwrap_err();
        assert!(
            pin_refusal.contains("model or provider changed"),
            "{pin_refusal}"
        );
        assert_eq!(
            count_entries(&config_a.state_dir.join("boundary-directive-confirmations")),
            0
        );

        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let config = pin_config(&workspace, "ollama", "executor-m1", "planner-m1");
        let mut collecting = boundary_shell_for(&config);
        let refused = begin_directive_for(
            &mut collecting,
            Some(&identity),
            &config_b,
            "repair",
            "run-001",
            1,
        )
        .unwrap_err();
        assert!(refused.starts_with("Directive refused: "), "{refused}");
        assert!(
            refused.contains("human directives are available only at Gate 3 or Gate 4"),
            "{refused}"
        );
        assert!(!refused.contains("model or provider changed"), "{refused}");
        assert_eq!(
            count_entries(&config.state_dir.join("boundary-directives")),
            0
        );
    }

    #[test]
    fn directive_paths_pass_without_a_switch_and_on_unchanged_model_commands() {
        let cases: [Option<(&str, &[&str])>; 5] = [
            None,
            Some(("/model", &[])),
            Some(("/provider", &[])),
            Some(("/provider", &["unknown"])),
            Some(("/model", &["--unknown"])),
        ];
        for case in cases {
            let root = tempfile::tempdir().unwrap();
            let workspace = root.path().canonicalize().unwrap();
            let mut config = pin_config(&workspace, "ollama", "executor-m1", "planner-m1");
            let (mut shell, identity) = shell_at_gate(&workspace, &config, "gate_4");
            let before = (
                config.provider,
                config.model.clone(),
                config.planner_provider,
                config.planner_model.clone(),
            );
            if let Some((command, args)) = case {
                let outcome = run_model_switch_command(&mut config, command, args);
                if args.is_empty() {
                    assert!(matches!(
                        outcome.unwrap(),
                        model_switch::Outcome::Display(_)
                    ));
                } else {
                    assert!(outcome.is_err());
                }
            }
            assert_eq!(
                (
                    config.provider,
                    config.model.clone(),
                    config.planner_provider,
                    config.planner_model.clone(),
                ),
                before
            );
            let directive =
                begin_directive_for(&mut shell, Some(&identity), &config, "repair", "run-001", 1)
                    .unwrap()
                    .clone();
            let confirmed =
                confirm_directive_for(&mut shell, &identity, &config, directive.hash()).unwrap();
            assert_eq!(confirmed.hash(), directive.hash());
            assert!(matches!(
                shell.state(),
                crate::tui::boundary_shell::BoundaryState::DirectiveConfirmed { .. }
            ));
            let events =
                std::fs::read_to_string(config.eval_events_path.as_ref().unwrap()).unwrap();
            assert!(
                events.contains("\"event\":\"human_directive_confirmed\""),
                "{events}"
            );
        }

        for (raw, expected) in [
            ("", "directive must not be empty"),
            (
                "use token=aaaaaaaaaaaaaaaaaaaaaaaa",
                "directive rejected by credential scrub; no artifact was written",
            ),
        ] {
            let root = tempfile::tempdir().unwrap();
            let workspace = root.path().canonicalize().unwrap();
            let config = pin_config(&workspace, "ollama", "executor-m1", "planner-m1");
            let (mut shell, identity) = shell_at_gate(&workspace, &config, "gate_4");
            let refused =
                begin_directive_for(&mut shell, Some(&identity), &config, raw, "run-001", 1)
                    .unwrap_err();
            assert_eq!(refused, format!("Directive refused: {expected}"));
            assert!(matches!(
                shell.state(),
                crate::tui::boundary_shell::BoundaryState::FailureReady(_)
            ));
            assert_eq!(
                count_entries(&config.state_dir.join("boundary-directives")),
                0
            );
        }
    }

    #[test]
    fn pack_change_failures_after_a_switch_leave_state_pins_and_events_unchanged() {
        let repository = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        for gate in ["gate_3", "gate_4"] {
            let root = tempfile::tempdir().unwrap();
            let workspace = root.path().canonicalize().unwrap();
            let mut config = pin_config(&workspace, "ollama", "executor-m1", "planner-m1");
            let (mut shell, identity) = shell_at_gate(&workspace, &config, gate);
            run_model_switch_command(&mut config, "/model", &["executor-m2"]).unwrap();
            let context = workspace_context(repository);
            let confirmations = config.state_dir.join("boundary-confirmations");
            let before_state = format!("{:?}", shell.state());
            let before_events =
                std::fs::read_to_string(config.eval_events_path.as_ref().unwrap()).unwrap();
            let before_pins = identity.pins.clone();
            let before_record =
                crate::tui::boundary_shell::confirmation::load_latest_confirmation(&confirmations)
                    .unwrap()
                    .unwrap()
                    .identity()
                    .pins
                    .clone();
            assert_eq!(before_record, before_pins);
            let selectors: &[&str] = if gate == "gate_4" {
                &["cli-assist@9.9.9", "data-assist@1.0.0", "cli-assist", ""]
            } else {
                &["cli-assist@1.1.0"]
            };
            for selector in selectors {
                let error =
                    begin_gate_four_pack_change(&mut shell, &identity, &config, selector, &context)
                        .unwrap_err()
                        .to_string();
                if gate == "gate_3" {
                    assert!(
                        error.contains("pack changes are available only at Gate 4"),
                        "{error}"
                    );
                }
                assert_eq!(format!("{:?}", shell.state()), before_state);
                assert_eq!(identity.pins, before_pins);
                let events =
                    std::fs::read_to_string(config.eval_events_path.as_ref().unwrap()).unwrap();
                assert!(
                    !events.contains("\"event\":\"next_action_selected\""),
                    "{events}"
                );
                assert_eq!(
                    events.matches("\"event\":\"route_proposed\"").count(),
                    before_events
                        .matches("\"event\":\"route_proposed\"")
                        .count()
                );
            }
            let after_record =
                crate::tui::boundary_shell::confirmation::load_latest_confirmation(&confirmations)
                    .unwrap()
                    .unwrap()
                    .identity()
                    .pins
                    .clone();
            assert_eq!(after_record, before_pins);
        }
    }

    #[test]
    fn gate_one_pin_refusal_message_is_unchanged_and_gui_confirm_directive_is_unchanged() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let config_a = pin_config(&workspace, "ollama", "executor-old", "planner-old");
        let config_b = pin_config(&workspace, "lm-studio", "executor-new", "planner-new");
        let mut shell = boundary_shell_for(&config_a);
        let identity = shell
            .begin_gate_one(
                python_cli_proposal(),
                "Python CLI filter",
                &workspace,
                pins_for(&config_a),
                PackSelection::None,
            )
            .unwrap()
            .clone();
        let card = identity.card_hash().unwrap();
        let context = workspace_context(&workspace);
        let refused = confirm_gate_one(&mut shell, &config_b, &context, None, &card).unwrap_err();
        assert_eq!(
            refused,
            "Confirmation refused: model or provider changed since the Gate 1 card was shown (executor provider, executor model, planner provider, planner model); submit the request again to review a new Gate 1 card, restore the previous model/provider, or run /cancel"
        );
        assert!(matches!(
            shell.state(),
            crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation { .. }
        ));
        assert_eq!(
            count_entries(&config_a.state_dir.join("boundary-confirmations")),
            0
        );

        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let config_a = pin_config(&workspace, "ollama", "executor-m1", "planner-m1");
        let config_b = pin_config(&workspace, "lm-studio", "executor-m2", "planner-m2");
        assert_ne!(pins_for(&config_a), pins_for(&config_b));
        let (mut shell, identity) = shell_at_gate(&workspace, &config_a, "gate_4");
        let directive = begin_directive_for(
            &mut shell,
            Some(&identity),
            &config_a,
            "repair",
            "run-001",
            1,
        )
        .unwrap()
        .clone();
        let confirmed = shell.confirm_directive(directive.hash()).unwrap();
        assert_eq!(confirmed.directive(), &directive);
        assert!(matches!(
            shell.state(),
            crate::tui::boundary_shell::BoundaryState::DirectiveConfirmed { .. }
        ));
        let events = std::fs::read_to_string(config_a.eval_events_path.as_ref().unwrap()).unwrap();
        assert!(
            events.contains("\"event\":\"human_directive_confirmed\""),
            "{events}"
        );
        assert_eq!(
            count_entries(&config_a.state_dir.join("boundary-directive-confirmations")),
            1
        );
    }

    struct ScopeReset;

    impl Drop for ScopeReset {
        fn drop(&mut self) {
            crate::sensitive_data::reset_scopes_for_tests();
        }
    }

    #[test]
    fn directive_confirmation_passes_after_restoring_pins_with_model_and_provider_commands() {
        for gate in ["gate_3", "gate_4"] {
            for (command, switch_args, restore_args) in [
                ("/model", vec!["executor-m2"], vec!["executor-m1"]),
                ("/provider", vec!["lm-studio"], vec!["ollama"]),
            ] {
                let root = tempfile::tempdir().unwrap();
                let workspace = root.path().canonicalize().unwrap();
                let mut config = pin_config(&workspace, "ollama", "executor-m1", "planner-m1");
                let (mut shell, identity) = shell_at_gate(&workspace, &config, gate);
                let directive = begin_directive_for(
                    &mut shell,
                    Some(&identity),
                    &config,
                    "repair",
                    "run-001",
                    1,
                )
                .unwrap()
                .clone();
                let outcome = run_model_switch_command(&mut config, command, &switch_args).unwrap();
                assert!(matches!(outcome, model_switch::Outcome::Applied(_)));
                let refused =
                    confirm_directive_for(&mut shell, &identity, &config, directive.hash())
                        .unwrap_err();
                assert!(
                    refused.starts_with("Directive confirmation refused: "),
                    "{refused}"
                );
                let outcome =
                    run_model_switch_command(&mut config, command, &restore_args).unwrap();
                assert!(matches!(outcome, model_switch::Outcome::Applied(_)));
                assert_eq!(pins_for(&config), identity.pins);
                let confirmed =
                    confirm_directive_for(&mut shell, &identity, &config, directive.hash())
                        .unwrap();
                assert_eq!(confirmed.hash(), directive.hash());
                assert!(matches!(
                    shell.state(),
                    crate::tui::boundary_shell::BoundaryState::DirectiveConfirmed { .. }
                ));
            }
        }
    }

    #[test]
    fn restored_terminal_allows_directive_and_confirm_directive_with_the_same_config() {
        for gate in ["gate_3", "gate_4"] {
            let root = tempfile::tempdir().unwrap();
            let workspace = root.path().canonicalize().unwrap();
            let config = pin_config(&workspace, "ollama", "executor-m1", "planner-m1");
            let (_original_shell, original_identity) = shell_at_gate(&workspace, &config, gate);
            let mut shell = boundary_shell_for(&config);
            let identity = shell.restore_latest_terminal().unwrap().unwrap();
            assert_eq!(identity.pins, original_identity.pins);
            let directive =
                begin_directive_for(&mut shell, Some(&identity), &config, "repair", "run-001", 1)
                    .unwrap()
                    .clone();
            let confirmed =
                confirm_directive_for(&mut shell, &identity, &config, directive.hash()).unwrap();
            assert_eq!(confirmed.hash(), directive.hash());
            assert!(matches!(
                shell.state(),
                crate::tui::boundary_shell::BoundaryState::DirectiveConfirmed { .. }
            ));
        }
    }

    #[test]
    fn confirm_directive_refusal_masks_a_registered_secret_model_name() {
        use crate::sensitive_data::{SecretCatalog, install_scope};

        const CANARY: &str = "SYNTHETIC_CONFIRM_MODEL_1454";
        crate::sensitive_data::reset_scopes_for_tests();
        let _reset = ScopeReset;
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let mut config = pin_config(&workspace, "ollama", CANARY, "planner-m1");
        let (mut shell, identity) = shell_at_gate(&workspace, &config, "gate_4");
        let directive =
            begin_directive_for(&mut shell, Some(&identity), &config, "repair", "run-001", 1)
                .unwrap()
                .clone();
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_API_KEY", CANARY)
            .unwrap();
        install_scope(
            catalog,
            Some(&workspace),
            config.eval_events_path.as_deref(),
        );
        run_model_switch_command(&mut config, "/model", &["another-model"]).unwrap();
        let refused =
            confirm_directive_for(&mut shell, &identity, &config, directive.hash()).unwrap_err();
        let capture = crate::tui::markdown::capture::start();
        let renderer = TerminalMarkdownRenderer::for_stdout();
        let mut last_result = None;
        render_and_remember(&renderer, &mut last_result, refused).unwrap();
        let output = capture.output();
        assert!(!output.contains(CANARY), "{output}");
        assert!(output.contains("<redacted>"), "{output}");
        assert!(
            output.contains("Directive confirmation refused: model or provider changed"),
            "{output}"
        );
        assert!(matches!(
            shell.state(),
            crate::tui::boundary_shell::BoundaryState::AwaitingDirectiveConfirmation { .. }
        ));
    }

    #[test]
    fn directive_pin_refusal_masks_a_registered_secret_model_name() {
        use crate::sensitive_data::{SecretCatalog, install_scope};

        const CANARY: &str = "SYNTHETIC_PIN_MODEL_1454";
        crate::sensitive_data::reset_scopes_for_tests();
        let _reset = ScopeReset;
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let config = pin_config(&workspace, "ollama", CANARY, "planner-m1");
        let (mut shell, identity) = shell_at_gate(&workspace, &config, "gate_4");
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_API_KEY", CANARY)
            .unwrap();
        install_scope(
            catalog,
            Some(&workspace),
            config.eval_events_path.as_deref(),
        );
        let mut switched = config.clone();
        run_model_switch_command(&mut switched, "/model", &["another-model"]).unwrap();
        let refused = begin_directive_for(
            &mut shell,
            Some(&identity),
            &switched,
            "repair",
            "run-001",
            1,
        )
        .unwrap_err();
        let capture = crate::tui::markdown::capture::start();
        let renderer = TerminalMarkdownRenderer::for_stdout();
        let mut last_result = None;
        render_and_remember(&renderer, &mut last_result, refused).unwrap();
        let output = capture.output();
        assert!(!output.contains(CANARY), "{output}");
        assert!(output.contains("<redacted>"), "{output}");
        assert!(output.contains("model or provider changed"), "{output}");
        assert!(output.contains("executor"), "{output}");
    }

    #[test]
    fn bcode2_gate_three_and_four_show_unverified_lines_only_for_matching_cli_run() {
        crate::sensitive_data::reset_scopes_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let events = workspace.join("events.jsonl");
        std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
        let mut config = Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            workspace.to_str().unwrap(),
            "--profile",
            "python-cli",
        ]))
        .unwrap();
        config.eval_events_path = Some(events);
        config.state_dir = workspace.join("state");
        config.profile = "generic".to_string();
        config.profile_inference = None;
        std::fs::create_dir_all(&config.state_dir).unwrap();
        let context = pack_selection::ReplPackContext::new(workspace.clone(), None);
        let sheet_path = workspace.join("sheet.md");
        let write_record = |run_key: Option<&str>| {
            let evidence = workspace.join(".commandagent/evidence");
            std::fs::create_dir_all(&evidence).unwrap();
            let mut record = serde_json::json!({
                "status": "full",
                "assurance": "full",
                "evidence": {
                    "probe_attempted": true,
                    "binding_intact": true,
                    "checks": {}
                },
                "reasons": [],
                "unverified_readme_lines": ["README.md:9", "README.md:10"]
            });
            if let Some(run_key) = run_key {
                record["run_key"] = serde_json::Value::String(run_key.to_string());
            }
            std::fs::write(
                evidence.join("cli-assurance.json"),
                serde_json::to_vec_pretty(&record).unwrap(),
            )
            .unwrap();
        };
        let identity = selection_identity_for(&workspace, None, &PackSelection::None);
        let gate_four = terminal_for(&identity, false);
        let gate_three = terminal_for(&identity, true);

        write_record(Some(
            &crate::planner::profiles::python_cli::runtime::run_key_for_config(&config)
                .expect("run key for test events"),
        ));
        let rendered =
            present_and_record_terminal(&config, &identity, &gate_four, &context, &sheet_path)
                .unwrap();
        assert!(rendered.contains("## Typed next actions"), "{rendered}");
        assert!(rendered.contains("README.md:9, README.md:10"), "{rendered}");
        let rendered =
            present_and_record_terminal(&config, &identity, &gate_three, &context, &sheet_path)
                .unwrap();
        assert!(rendered.contains("# Gate 3"), "{rendered}");
        assert!(rendered.contains("## Continued modification"), "{rendered}");
        assert!(rendered.contains("README.md:9, README.md:10"), "{rendered}");

        let other_events = workspace.join("other-events.jsonl");
        std::fs::write(&other_events, "{\"event\":\"run_start\"}\n").unwrap();
        let other_key =
            crate::planner::profiles::python_cli::runtime::run_key_for_events_file(&other_events)
                .unwrap();
        write_record(Some(&other_key));
        let rendered =
            present_and_record_terminal(&config, &identity, &gate_four, &context, &sheet_path)
                .unwrap();
        assert!(rendered.contains("## Typed next actions"), "{rendered}");
        assert!(
            !rendered.contains("README.md:9, README.md:10"),
            "{rendered}"
        );
        let rendered =
            present_and_record_terminal(&config, &identity, &gate_three, &context, &sheet_path)
                .unwrap();
        assert!(rendered.contains("## Continued modification"), "{rendered}");
        assert!(
            !rendered.contains("README.md:9, README.md:10"),
            "{rendered}"
        );

        write_record(None);
        let rendered =
            present_and_record_terminal(&config, &identity, &gate_four, &context, &sheet_path)
                .unwrap();
        assert!(rendered.contains("## Typed next actions"), "{rendered}");
        assert!(
            !rendered.contains("README.md:9, README.md:10"),
            "{rendered}"
        );
        let rendered =
            present_and_record_terminal(&config, &identity, &gate_three, &context, &sheet_path)
                .unwrap();
        assert!(rendered.contains("## Continued modification"), "{rendered}");
        assert!(
            !rendered.contains("README.md:9, README.md:10"),
            "{rendered}"
        );

        write_record(Some(
            &crate::planner::profiles::python_cli::runtime::run_key_for_config(&config)
                .expect("run key for test events"),
        ));
        let non_cli_config = config.clone();
        let mut non_cli_identity = selection_identity_for(&workspace, None, &PackSelection::None);
        non_cli_identity.profile = "data".to_string();
        let non_cli_terminal = terminal_for(&non_cli_identity, false);
        let non_cli_three = terminal_for(&non_cli_identity, true);
        let rendered = present_and_record_terminal(
            &non_cli_config,
            &non_cli_identity,
            &non_cli_terminal,
            &context,
            &sheet_path,
        )
        .unwrap();
        assert!(rendered.contains("## Typed next actions"), "{rendered}");
        assert!(
            !rendered.contains("README.md:9, README.md:10"),
            "{rendered}"
        );
        let rendered = present_and_record_terminal(
            &non_cli_config,
            &non_cli_identity,
            &non_cli_three,
            &context,
            &sheet_path,
        )
        .unwrap();
        assert!(rendered.contains("## Continued modification"), "{rendered}");
        assert!(
            !rendered.contains("README.md:9, README.md:10"),
            "{rendered}"
        );
        crate::sensitive_data::reset_scopes_for_tests();
    }

    #[test]
    fn bcode4_previous_launch_record_does_not_appear_on_gate_three_or_four() {
        crate::sensitive_data::reset_scopes_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let old_events = workspace.join("old-events.jsonl");
        std::fs::write(&old_events, "{\"event\":\"run_start\"}\n").unwrap();
        let old_key =
            crate::planner::profiles::python_cli::runtime::run_key_for_events_file(&old_events)
                .unwrap();
        let events = workspace.join("events.jsonl");
        std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
        let mut config = Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            workspace.to_str().unwrap(),
            "--profile",
            "python-cli",
        ]))
        .unwrap();
        config.eval_events_path = Some(events);
        config.state_dir = workspace.join("state");
        config.profile = "generic".to_string();
        config.profile_inference = None;
        std::fs::create_dir_all(&config.state_dir).unwrap();
        let evidence = workspace.join(".commandagent/evidence");
        std::fs::create_dir_all(&evidence).unwrap();
        std::fs::write(
            evidence.join("cli-assurance.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "status": "full",
                "assurance": "full",
                "evidence": {
                    "probe_attempted": true,
                    "binding_intact": true,
                    "checks": {}
                },
                "reasons": [],
                "unverified_readme_lines": ["README.md:9", "README.md:10"],
                "run_key": old_key
            }))
            .unwrap(),
        )
        .unwrap();
        let context = pack_selection::ReplPackContext::new(workspace.clone(), None);
        let sheet_path = workspace.join("sheet.md");
        let identity = selection_identity_for(&workspace, None, &PackSelection::None);
        let gate_four = terminal_for(&identity, false);
        let gate_three = terminal_for(&identity, true);
        let rendered =
            present_and_record_terminal(&config, &identity, &gate_four, &context, &sheet_path)
                .unwrap();
        assert!(rendered.contains("## Typed next actions"), "{rendered}");
        assert!(!rendered.contains("README.md:9"), "{rendered}");
        assert!(
            !rendered.contains("README lines not verified"),
            "{rendered}"
        );
        let rendered =
            present_and_record_terminal(&config, &identity, &gate_three, &context, &sheet_path)
                .unwrap();
        assert!(rendered.contains("# Gate 3"), "{rendered}");
        assert!(rendered.contains("## Continued modification"), "{rendered}");
        assert!(!rendered.contains("README.md:9"), "{rendered}");
        assert!(
            !rendered.contains("README lines not verified"),
            "{rendered}"
        );
        crate::sensitive_data::reset_scopes_for_tests();
    }

    #[test]
    fn create_a_cli_reaches_gate_one_unmeasured_without_asking_the_model() {
        let root = general_repository();
        let config = general_repository_config(root.path(), &[]);
        let context = workspace_context(root.path());
        let request = crate::tui::slash::parse_inline_request("Create a CLI tool").unwrap();
        let planner = CountingPlanner {
            calls: Default::default(),
        };
        let (proposal, _) =
            route_gate_one(&config, &context, &request, &mut planner.clone(), &|| false).unwrap();
        assert_eq!(planner.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        let selected = proposal.selected.expect("unmeasured candidate");
        assert_eq!(selected.profile, ProfileId::PythonCli);
        assert_eq!(selected.family, TaskFamilyId::Unknown);
    }

    #[test]
    fn investigate_without_profile_evidence_asks_model_and_does_not_choose_data() {
        let root = general_repository();
        let config = general_repository_config(root.path(), &[]);
        let context = workspace_context(root.path());
        let request =
            crate::tui::slash::parse_inline_request("Investigate why cargo test fails").unwrap();
        let planner = FixedPlanner::responding(r#"{"none": true}"#);
        let (proposal, _) =
            route_gate_one(&config, &context, &request, &mut planner.clone(), &|| false).unwrap();
        assert_eq!(planner.calls(), 1);
        let selected = proposal.selected.expect("generic fallback");
        assert_eq!(selected.profile, ProfileId::Generic);
        assert_eq!(selected.intent, IntentId::Investigate);
    }

    #[test]
    fn generic_card_note_guides_profile_only_for_supported_pairs() {
        let root = general_repository();
        let config = general_repository_config(root.path(), &[]);
        let context = workspace_context(root.path());
        let none = FixedPlanner::responding(r#"{"none": true}"#);
        let request = crate::tui::slash::parse_inline_request("Create a README").unwrap();
        let (_, _, _, note) = route_gate_one_with_profile_and_note(
            &config,
            &context,
            &request,
            &mut none.clone(),
            &|| false,
        )
        .unwrap();
        let note = note.expect("generic guidance note");
        assert!(note.contains("--profile nextjs"), "{note}");

        let schema = FixedPlanner::responding(r#"{"none": true}"#);
        let request = crate::tui::slash::parse_inline_request("Fix a schema checker").unwrap();
        let (_, _, _, note) = route_gate_one_with_profile_and_note(
            &config,
            &context,
            &request,
            &mut schema.clone(),
            &|| false,
        )
        .unwrap();
        assert!(
            note.as_deref()
                .is_none_or(|note| !note.contains("--profile")),
            "unsupported data × fix must suggest no profile: {note:?}"
        );

        let investigate = FixedPlanner::responding(r#"{"none": true}"#);
        let request =
            crate::tui::slash::parse_inline_request("Investigate why the build fails").unwrap();
        let (_, _, _, note) = route_gate_one_with_profile_and_note(
            &config,
            &context,
            &request,
            &mut investigate.clone(),
            &|| false,
        )
        .unwrap();
        if let Some(note) = note {
            assert!(note.contains("--profile data"), "{note}");
            assert!(!note.contains("--profile nextjs"), "{note}");
            assert!(!note.contains("--profile python-cli"), "{note}");
        }
    }

    #[test]
    fn generic_card_note_localizes_conditional_guidance_for_both_locales() {
        let root = general_repository();
        let config = general_repository_config(root.path(), &[]);
        let context = workspace_context(root.path());
        let request = crate::tui::slash::parse_inline_request("Create a README").unwrap();
        let deterministic = crate::tui::boundary_shell::route::deterministic_route(
            crate::tui::boundary_shell::route::RouteRequest {
                request: &request.request,
                workspace: &config.workspace_root,
                explicit: crate::tui::boundary_shell::route::ExplicitRouteBinding::default(),
            },
        );
        let _ = context;
        let en = generic_card_note(
            &config,
            GateOneLocale::En,
            &deterministic,
            IntentId::Create,
            false,
        )
        .expect("English guidance");
        assert!(en.contains("if you want more checks"), "{en}");
        assert!(en.contains("--profile nextjs"), "{en}");
        let ja = generic_card_note(
            &config,
            GateOneLocale::Ja,
            &deterministic,
            IntentId::Create,
            false,
        )
        .expect("Japanese guidance");
        assert!(ja.contains("希望する場合"), "{ja}");
        assert!(ja.contains("--profile nextjs"), "{ja}");
    }

    #[test]
    fn empty_model_answer_with_profile_evidence_is_unmeasured_and_without_it_is_generic_with_config_guidance()
     {
        let root = general_repository();
        let context = workspace_context(root.path());

        let with_profile = general_repository_config(root.path(), &["--profile", "nextjs"]);
        let request = crate::tui::slash::parse_inline_request("Create a toy").unwrap();
        let empty = FixedPlanner::responding("");
        let (proposal, _, _, _) = route_gate_one_with_profile_and_note(
            &with_profile,
            &context,
            &request,
            &mut empty.clone(),
            &|| false,
        )
        .unwrap();
        let selected = proposal.selected.expect("profile unmeasured");
        assert_eq!(selected.profile, ProfileId::Nextjs);
        assert_eq!(selected.family, TaskFamilyId::Unknown);

        let no_profile = general_repository_config(root.path(), &[]);
        let request = crate::tui::slash::parse_inline_request("Create something unusual").unwrap();
        let empty = FixedPlanner::responding("");
        let (proposal, _, _, note) = route_gate_one_with_profile_and_note(
            &no_profile,
            &context,
            &request,
            &mut empty.clone(),
            &|| false,
        )
        .unwrap();
        let selected = proposal.selected.expect("generic fallback");
        assert_eq!(selected.profile, ProfileId::Generic);
        let note = note.expect("empty model generic note");
        assert!(
            note.contains("answer was empty") || note.contains("モデルの応答が空"),
            "{note}"
        );
        assert!(
            note.contains("family is not decided") || note.contains("family は決まっていません"),
            "{note}"
        );
        assert!(note.contains("--profile nextjs"), "{note}");
        assert!(
            note.contains("non-thinking model") || note.contains("思考しないモデル"),
            "{note}"
        );
        assert!(!note.contains("classifier_disable_thinking"), "{note}");
        assert!(!note.contains("config.toml"), "{note}");
        assert!(!note.contains("preset \""), "{note}");
    }

    #[test]
    fn generic_card_note_shows_checks_and_profile_guidance_with_compact_limit() {
        let root = general_repository();
        let config = general_repository_config(root.path(), &[]);
        let context = workspace_context(root.path());
        let request = crate::tui::slash::parse_inline_request("Create a README").unwrap();
        let planner = FixedPlanner::responding(r#"{"none": true}"#);
        let (proposal, pack, _, note) = route_gate_one_with_profile_and_note(
            &config,
            &context,
            &request,
            &mut planner.clone(),
            &|| false,
        )
        .unwrap();
        let note = note.expect("generic guidance note");
        let mut shell = boundary_shell_for(&config);
        let identity = shell
            .begin_gate_one_with_locator_and_recovery(
                proposal,
                &request.request,
                &config.workspace_root,
                pins(),
                pack.selection.clone(),
                crate::tui::boundary_shell::GateOneOptions {
                    locator: Some(context.locator()),
                    recovery_plan_auto_runs: 0,
                },
            )
            .unwrap()
            .clone();
        let full = crate::tui::boundary_shell::presentation::render_gate_one_for_events_with_locale_and_note(
            &identity,
            context.locator(),
            config.eval_events_path.as_deref(),
            context.locale(),
            Some(&note),
        )
        .unwrap();
        assert!(full.contains("generic_execution_honesty"), "{full}");
        assert!(full.contains("--profile nextjs"), "{full}");
        let compact =
            crate::tui::boundary_shell::compact_presentation::render_gate_one_compact_with_locale_and_note(
                &identity,
                context.locator(),
                config.eval_events_path.as_deref(),
                context.locale(),
                Some(&note),
            )
            .unwrap();
        assert!(compact.contains("--profile nextjs"), "{compact}");
        assert!(
            compact.lines().count() <= 15,
            "{} lines:\n{compact}",
            compact.lines().count()
        );
    }

    #[derive(Clone)]
    struct CutoffPlanner {
        replies: std::sync::Arc<std::sync::Mutex<Vec<(String, bool)>>>,
        current_cutoff: bool,
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl crate::providers::ChatClient for CutoffPlanner {
        fn label(&self) -> &str {
            "cutoff-planner"
        }
        fn boxed_clone(&self) -> Box<dyn crate::providers::ChatClient> {
            Box::new(self.clone())
        }
        fn take_length_cutoff(&mut self) -> bool {
            std::mem::take(&mut self.current_cutoff)
        }
        fn chat(
            &mut self,
            _model: &str,
            _messages: &[crate::state::ConversationMessage],
            _tools: &[crate::tools::registry::ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<crate::providers::AssistantReply> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let (content, cutoff) = self.replies.lock().unwrap().remove(0);
            self.current_cutoff = cutoff;
            Ok(crate::providers::AssistantReply::text(content))
        }
    }

    #[test]
    fn retried_classifier_puts_the_localized_retry_line_on_the_card_note() {
        let root = general_repository();
        let config = general_repository_config(root.path(), &[]);
        let context = workspace_context(root.path());
        let request = crate::tui::slash::parse_inline_request("Create something unusual").unwrap();
        for (locale, expected) in [
            (
                GateOneLocale::En,
                "The classifier answer was cut off before returning text; checked once more with a larger limit.",
            ),
            (
                GateOneLocale::Ja,
                "分類器の応答が途中で切れて本文が空だったため、上限を広げてもう一度確認しました。",
            ),
        ] {
            let context = context.clone().with_locale(locale);
            let planner = CutoffPlanner {
                replies: std::sync::Arc::new(std::sync::Mutex::new(vec![
                    (String::new(), true),
                    (
                        r#"{"profile":"nextjs","intent":"create","family":"list"}"#.to_string(),
                        false,
                    ),
                ])),
                current_cutoff: false,
                calls: Default::default(),
            };
            let (proposal, _, _, note) = route_gate_one_with_profile_and_note(
                &config,
                &context,
                &request,
                &mut planner.clone(),
                &|| false,
            )
            .unwrap();
            assert_eq!(planner.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
            assert!(
                proposal
                    .classifier
                    .parse_reason
                    .starts_with(crate::tui::boundary_shell::ambiguity::LENGTH_RETRY_PREFIX),
                "{}",
                proposal.classifier.parse_reason
            );
            let note = note.expect("retry note");
            assert_eq!(note, expected, "{locale:?}");
        }
    }

    #[test]
    fn library_name_only_request_is_not_refused_and_reaches_gate_one_card() {
        let root = general_repository();
        let config = general_repository_config(root.path(), &[]);
        let context = workspace_context(root.path());
        let request = crate::tui::slash::parse_inline_request(
            "Add the click dependency and the console script entry",
        )
        .unwrap();
        let planner = FixedPlanner::responding(r#"{"none": true}"#);
        let (proposal, pack) =
            route_gate_one(&config, &context, &request, &mut planner.clone(), &|| false)
                .expect("library-name-only request must not be refused");
        assert_eq!(planner.calls(), 1, "the model chose the route");
        let selected = proposal.selected.as_ref().expect("route to a Gate 1 card");
        assert_eq!(selected.profile, ProfileId::Generic);
        let mut shell = boundary_shell_for(&config);
        let identity = shell
            .begin_gate_one_with_locator_and_recovery(
                proposal,
                &request.request,
                &config.workspace_root,
                pins(),
                pack.selection.clone(),
                crate::tui::boundary_shell::GateOneOptions {
                    locator: Some(context.locator()),
                    recovery_plan_auto_runs: 0,
                },
            )
            .unwrap()
            .clone();
        let card =
            crate::tui::boundary_shell::presentation::render_gate_one(&identity, context.locator())
                .unwrap();
        assert!(card.contains("Gate 1"), "{card}");
        assert!(card.contains("generic_execution_honesty"), "{card}");
    }

    #[test]
    fn workspace_python_cli_evidence_applies_unchanged_to_library_name_only_request() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("cli")).unwrap();
        std::fs::write(root.path().join("cli/main.py"), "print('ok')\n").unwrap();
        let config = general_repository_config(root.path(), &[]);
        let context = workspace_context(root.path());
        let request = crate::tui::slash::parse_inline_request(
            "Create a tool with the click dependency and the console script entry",
        )
        .unwrap();
        let planner = CountingPlanner {
            calls: Default::default(),
        };
        let (proposal, _) =
            route_gate_one(&config, &context, &request, &mut planner.clone(), &|| false)
                .expect("workspace evidence routes without refusal");
        assert_eq!(
            planner.calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "workspace evidence decides the unmeasured profile without the model"
        );
        let selected = proposal.selected.expect("unmeasured route");
        assert_eq!(selected.profile, ProfileId::PythonCli);
        assert_eq!(selected.intent, IntentId::Create);
        assert_eq!(selected.family, TaskFamilyId::Unknown);
        assert!(
            selected
                .bases
                .iter()
                .any(|basis| basis.rule == "workspace.cli_main"),
            "{:?}",
            selected.bases
        );
    }

    #[test]
    fn ollama_only_preset_gets_no_classifier_disable_thinking_advice() {
        let root = general_repository();
        std::fs::create_dir_all(root.path().join(".commandagent")).unwrap();
        std::fs::write(
            root.path().join(".commandagent/config.toml"),
            "default_preset = \"ollama_only\"\n[preset.ollama_only]\nprovider = \"ollama\"\nplanner_provider = \"ollama\"\nmodel = \"m\"\nplanner_model = \"m\"\n",
        )
        .unwrap();
        let config = general_repository_config(root.path(), &[]);
        assert!(
            config.openai_compatible.is_none(),
            "{:?}",
            config.openai_compatible
        );
        assert!(
            !crate::tui::boundary_shell::route_refusal::classifier_disable_thinking_available(
                &config
            )
        );
        let context = workspace_context(root.path()).with_locale(GateOneLocale::En);
        let request = crate::tui::slash::parse_inline_request("Create something unusual").unwrap();
        let empty = FixedPlanner::responding("");
        let (_, _, _, note) = route_gate_one_with_profile_and_note(
            &config,
            &context,
            &request,
            &mut empty.clone(),
            &|| false,
        )
        .unwrap();
        let note = note.expect("empty model note");
        assert!(!note.contains("classifier_disable_thinking"), "{note}");
        assert!(note.contains("non-thinking model"), "{note}");
        assert!(!note.contains("preset \""), "{note}");
        assert!(!note.contains("config.toml"), "{note}");

        let request = crate::tui::slash::parse_inline_request("Tidy up").unwrap();
        let empty = FixedPlanner::responding("");
        let refused = route_gate_one_with_profile_and_note(
            &config,
            &context,
            &request,
            &mut empty.clone(),
            &|| false,
        )
        .unwrap_err();
        assert!(
            refused.contains("choose a non-thinking model for the route/classifier role"),
            "{refused}"
        );
        assert!(
            !refused.contains("classifier_disable_thinking"),
            "{refused}"
        );
    }

    #[test]
    fn openai_compatible_preset_guidance_names_the_workspace_preset_and_file() {
        let root = general_repository();
        std::fs::create_dir_all(root.path().join(".commandagent")).unwrap();
        let config_path = root.path().join(".commandagent/config.toml");
        std::fs::write(
            &config_path,
            "default_preset = \"compat\"\n[preset.compat]\nprovider = \"openai-compatible\"\nplanner_provider = \"openai-compatible\"\nbase_url = \"http://127.0.0.1:9/v1\"\nmodel = \"m\"\nplanner_model = \"m\"\n",
        )
        .unwrap();
        let config = general_repository_config(root.path(), &[]);
        assert!(
            crate::tui::boundary_shell::route_refusal::classifier_disable_thinking_available(
                &config
            )
        );
        let context = workspace_context(root.path()).with_locale(GateOneLocale::En);
        let request = crate::tui::slash::parse_inline_request("Create something unusual").unwrap();
        let empty = FixedPlanner::responding("");
        let (_, _, _, note) = route_gate_one_with_profile_and_note(
            &config,
            &context,
            &request,
            &mut empty.clone(),
            &|| false,
        )
        .unwrap();
        let note = note.expect("empty model note");
        assert!(
            note.contains("classifier_disable_thinking = true"),
            "{note}"
        );
        assert!(note.contains("preset \"compat\""), "{note}");
        assert!(note.contains(&config_path.display().to_string()), "{note}");

        let request = crate::tui::slash::parse_inline_request("Tidy up").unwrap();
        let empty = FixedPlanner::responding("");
        let refused = route_gate_one_with_profile_and_note(
            &config,
            &context,
            &request,
            &mut empty.clone(),
            &|| false,
        )
        .unwrap_err();
        assert!(
            refused.contains("classifier_disable_thinking = true"),
            "{refused}"
        );
    }

    #[test]
    fn home_only_config_uses_home_file_and_no_preset_omits_name_and_file() {
        let workspace = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(workspace.path().join(".commandagent")).unwrap();
        let workspace_config = workspace.path().join(".commandagent/config.toml");
        std::fs::write(&workspace_config, "[preset.other]\nmodel = \"m\"\n").unwrap();
        let home = tempfile::tempdir().unwrap();
        let home_config = home.path().join(".commandagent/config.toml");
        std::fs::create_dir_all(home_config.parent().unwrap()).unwrap();
        std::fs::write(&home_config, "[preset.homeonly]\nmodel = \"m\"\n").unwrap();
        let paths = vec![
            workspace_config.clone(),
            workspace.path().join(".anvil/config.toml"),
            home_config.clone(),
            home.path().join(".anvil/config.toml"),
        ];
        let mut config = openai_compatible_config_without_preset(workspace.path());
        config.field_sources.model = "preset:homeonly".to_string();
        assert_eq!(selected_preset_name(&config).as_deref(), Some("homeonly"));
        let request = crate::tui::slash::parse_inline_request("Create a README").unwrap();
        let deterministic = crate::tui::boundary_shell::route::deterministic_route(
            crate::tui::boundary_shell::route::RouteRequest {
                request: &request.request,
                workspace: &config.workspace_root,
                explicit: crate::tui::boundary_shell::route::ExplicitRouteBinding::default(),
            },
        );
        let note = generic_card_note_with_paths(
            &config,
            GateOneLocale::En,
            &deterministic,
            IntentId::Create,
            true,
            &paths,
        )
        .expect("home guidance note");
        assert!(
            note.contains("classifier_disable_thinking = true"),
            "{note}"
        );
        assert!(note.contains("preset \"homeonly\""), "{note}");
        assert!(note.contains(&home_config.display().to_string()), "{note}");
        assert!(
            !note.contains(&workspace_config.display().to_string()),
            "{note}"
        );

        let config_without_preset = openai_compatible_config_without_preset(workspace.path());
        assert_eq!(selected_preset_name(&config_without_preset), None);
        let note = generic_card_note_with_paths(
            &config_without_preset,
            GateOneLocale::En,
            &deterministic,
            IntentId::Create,
            true,
            &paths,
        )
        .expect("no-preset guidance note");
        assert!(
            note.contains("classifier_disable_thinking = true"),
            "{note}"
        );
        assert!(note.contains("in the selected preset"), "{note}");
        assert!(!note.contains("config.toml"), "{note}");
        assert!(!note.contains("preset \""), "{note}");
        let production_note = generic_card_note(
            &config_without_preset,
            GateOneLocale::En,
            &deterministic,
            IntentId::Create,
            true,
        )
        .expect("production no-preset note");
        assert!(
            !production_note.contains("config.toml"),
            "{production_note}"
        );
        assert!(!production_note.contains("preset \""), "{production_note}");
    }

    #[test]
    fn two_profile_evidence_refuses_contradiction_for_three_requests_and_answer_kinds() {
        let root = general_repository();
        let config = general_repository_config(root.path(), &[]);
        let context = workspace_context(root.path()).with_locale(GateOneLocale::En);
        for request_text in [
            "Create a Next.js app with a CLI",
            "Fix the Next.js CLI",
            "Create a snapshot csv viewer",
        ] {
            let request = crate::tui::slash::parse_inline_request(request_text).unwrap();
            for reply in ["", r#"{"none": true}"#, "not json"] {
                let planner = FixedPlanner::responding(reply);
                let refused =
                    route_gate_one(&config, &context, &request, &mut planner.clone(), &|| false)
                        .expect_err("contradicting profile evidence must refuse");
                assert_eq!(planner.calls(), 1, "{request_text} / {reply:?}");
                assert!(
                    refused.contains("contradicts"),
                    "{request_text} / {reply:?}: {refused}"
                );
                assert!(
                    refused.contains("Read:"),
                    "{request_text} / {reply:?}: {refused}"
                );
                assert!(
                    refused.contains("Next step:"),
                    "{request_text} / {reply:?}: {refused}"
                );
            }
        }
    }

    #[test]
    fn malformed_answer_naming_empty_output_is_refused_as_invalid_shape() {
        let root = general_repository();
        let config = general_repository_config(root.path(), &[]);
        let context = workspace_context(root.path()).with_locale(GateOneLocale::En);
        let request = crate::tui::slash::parse_inline_request("Create a toy").unwrap();
        let planner = FixedPlanner::responding(r#"{"empty_output": 1}"#);
        let refused = route_gate_one(&config, &context, &request, &mut planner.clone(), &|| false)
            .expect_err("a malformed answer naming empty_output must be refused");
        assert_eq!(planner.calls(), 1);
        assert!(refused.contains("invalid shape"), "{refused}");
        assert!(!refused.contains("model answer was empty"), "{refused}");
    }

    #[test]
    fn provider_error_text_with_empty_words_is_refused_as_provider_error() {
        #[derive(Clone)]
        struct ErrorPlanner {
            calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        }
        impl crate::providers::ChatClient for ErrorPlanner {
            fn label(&self) -> &str {
                "error-planner"
            }
            fn boxed_clone(&self) -> Box<dyn crate::providers::ChatClient> {
                Box::new(self.clone())
            }
            fn chat(
                &mut self,
                _model: &str,
                _messages: &[crate::state::ConversationMessage],
                _tools: &[crate::tools::registry::ToolSpec],
                _native_tools_enabled: bool,
            ) -> anyhow::Result<crate::providers::AssistantReply> {
                self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                anyhow::bail!("provider said empty_length empty_output")
            }
        }
        let root = general_repository();
        let config = general_repository_config(root.path(), &[]);
        let context = workspace_context(root.path()).with_locale(GateOneLocale::En);
        let request = crate::tui::slash::parse_inline_request("Create a toy").unwrap();
        let planner = ErrorPlanner {
            calls: Default::default(),
        };
        let refused = route_gate_one(&config, &context, &request, &mut planner.clone(), &|| false)
            .expect_err("provider error text containing empty words must be refused");
        assert_eq!(planner.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(refused.contains("classifier provider error"), "{refused}");
        assert!(!refused.contains("model answer was empty"), "{refused}");
        assert!(!refused.contains("cut off"), "{refused}");
    }

    #[test]
    fn two_profile_evidence_model_selection_reaches_the_selected_profiles_card() {
        let nextjs_workspace = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(nextjs_workspace.path().join("app")).unwrap();
        std::fs::write(nextjs_workspace.path().join("package.json"), "{}").unwrap();
        std::fs::write(
            nextjs_workspace.path().join("app/page.tsx"),
            "export default function Page() { return null; }\n",
        )
        .unwrap();
        let nextjs_config = general_repository_config(nextjs_workspace.path(), &[]);
        let nextjs_context = workspace_context(nextjs_workspace.path());
        let empty_workspace = tempfile::tempdir().unwrap();
        let empty_config = general_repository_config(empty_workspace.path(), &[]);
        let empty_context = workspace_context(empty_workspace.path());
        for (config, context, request_text, reply, expected_profile) in [
            (
                &nextjs_config,
                &nextjs_context,
                "Create a csv export button",
                r#"{"profile":"nextjs","intent":"create","family":"list"}"#,
                "nextjs",
            ),
            (
                &nextjs_config,
                &nextjs_context,
                "Fix the csv export",
                r#"{"profile":"nextjs","intent":"fix","family":"list"}"#,
                "nextjs",
            ),
            (
                &nextjs_config,
                &nextjs_context,
                "Fix the cli flag",
                r#"{"profile":"nextjs","intent":"fix","family":"list"}"#,
                "nextjs",
            ),
            (
                &empty_config,
                &empty_context,
                "Create a CLI that converts csv to json",
                r#"{"profile":"python-cli","intent":"create","family":"list"}"#,
                "python-cli",
            ),
            (
                &empty_config,
                &empty_context,
                "CSVを集計するコマンドラインツールを作って",
                r#"{"profile":"python-cli","intent":"create","family":"list"}"#,
                "python-cli",
            ),
            (
                &empty_config,
                &empty_context,
                "Create a Next.js app that shows a csv file",
                r#"{"profile":"nextjs","intent":"create","family":"list"}"#,
                "nextjs",
            ),
        ] {
            let request = crate::tui::slash::parse_inline_request(request_text).unwrap();
            let planner = FixedPlanner::responding(reply);
            let (proposal, _) =
                route_gate_one(config, context, &request, &mut planner.clone(), &|| false)
                    .unwrap_or_else(|refused| {
                        panic!("{request_text}: expected the selected profile card, got {refused}")
                    });
            assert_eq!(planner.calls(), 1, "{request_text}");
            let selected = proposal.selected.expect("selected profile card");
            assert_eq!(
                selected.profile,
                crate::planner::profile::ProfileId::parse(expected_profile),
                "{request_text}"
            );
            assert_eq!(selected.family, TaskFamilyId::Unknown, "{request_text}");
        }
    }

    #[test]
    fn two_profile_contradiction_guidance_applies_via_profile_command_and_startup_flag() {
        let root = general_repository();
        let config = general_repository_config(root.path(), &[]);
        let context = workspace_context(root.path()).with_locale(GateOneLocale::En);
        let request =
            crate::tui::slash::parse_inline_request("Create a Next.js app with a CLI").unwrap();
        let empty = FixedPlanner::responding("");
        let screen = route_gate_one_with_profile_and_note(
            &config,
            &context,
            &request,
            &mut empty.clone(),
            &|| false,
        )
        .expect_err("two profiles with an empty answer refuse");
        let examples = screen
            .split("type `/profile ")
            .skip(1)
            .map(|rest| rest.split('`').next().unwrap().to_string())
            .collect::<Vec<_>>();
        assert_eq!(examples, vec!["nextjs", "python-cli"], "{screen}");
        for profile in &examples {
            assert!(screen.contains(&format!("--profile {profile}")), "{screen}");
            let switched = update_profile(&config, &["/profile".to_string(), profile.clone()])
                .unwrap_or_else(|error| panic!("apply /profile {profile}: {error}"));
            let planner = CountingPlanner {
                calls: Default::default(),
            };
            let (proposal, pack) =
                route_gate_one(&switched, &context, &request, &mut planner.clone(), &|| {
                    false
                })
                .unwrap_or_else(|refused| {
                    panic!("after /profile {profile}: expected a card, got {refused}")
                });
            assert_eq!(
                planner.calls.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "/profile {profile} resolves without the model"
            );
            let selected = proposal.selected.as_ref().expect("profile card");
            assert_eq!(selected.profile, ProfileId::parse(profile));
            assert_eq!(selected.family, TaskFamilyId::Unknown);
            let mut shell = boundary_shell_for(&switched);
            let identity = shell
                .begin_gate_one_with_locator_and_recovery(
                    proposal,
                    &request.request,
                    &switched.workspace_root,
                    pins(),
                    pack.selection.clone(),
                    crate::tui::boundary_shell::GateOneOptions {
                        locator: Some(context.locator()),
                        recovery_plan_auto_runs: 0,
                    },
                )
                .unwrap()
                .clone();
            let card = crate::tui::boundary_shell::presentation::render_gate_one(
                &identity,
                context.locator(),
            )
            .unwrap();
            assert!(card.contains("Gate 1"), "{card}");

            let startup = general_repository_config(root.path(), &["--profile", profile]);
            let planner = CountingPlanner {
                calls: Default::default(),
            };
            let (proposal, _) =
                route_gate_one(&startup, &context, &request, &mut planner.clone(), &|| {
                    false
                })
                .unwrap_or_else(|refused| {
                    panic!("startup --profile {profile}: expected a card, got {refused}")
                });
            assert_eq!(
                planner.calls.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "startup --profile {profile} resolves without the model"
            );
            let selected = proposal.selected.expect("startup profile card");
            assert_eq!(selected.profile, ProfileId::parse(profile));
            assert_eq!(selected.family, TaskFamilyId::Unknown);
        }
    }

    fn printed_profile_names(screen: &str, needle: &str) -> Vec<String> {
        let mut profiles = Vec::new();
        for (index, _) in screen.match_indices(needle) {
            let rest = &screen[index + needle.len()..];
            let name = rest
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
                .collect::<String>();
            if !name.is_empty() && !profiles.contains(&name) {
                profiles.push(name);
            }
        }
        profiles
    }

    fn printed_profile_steps(screen: &str) -> Vec<String> {
        let repl = printed_profile_names(screen, "/profile ");
        let restart = printed_profile_names(screen, "--profile ");
        assert_eq!(
            repl, restart,
            "every printed profile example must appear for /profile and --profile: {screen}"
        );
        repl
    }

    fn follow_printed_profile_steps_and_assert_cards(
        root: &std::path::Path,
        config: &Config,
        context: &pack_selection::ReplPackContext,
        request_text: &str,
        screen: &str,
    ) -> Vec<String> {
        let profiles = printed_profile_steps(screen);
        let request = crate::tui::slash::parse_inline_request(request_text).unwrap();
        for profile in &profiles {
            let switched = update_profile(config, &["/profile".to_string(), profile.clone()])
                .unwrap_or_else(|error| panic!("apply /profile {profile}: {error}\n{screen}"));
            let planner = CountingPlanner {
                calls: Default::default(),
            };
            let (proposal, _) =
                route_gate_one(&switched, context, &request, &mut planner.clone(), &|| {
                    false
                })
                .unwrap_or_else(|refused| {
                    panic!("after /profile {profile} for {request_text}: {refused}\n{screen}")
                });
            let selected = proposal.selected.expect("profile card");
            assert_eq!(
                selected.profile,
                ProfileId::parse(profile),
                "{request_text} /profile {profile}"
            );
            let startup = general_repository_config(root, &["--profile", profile.as_str()]);
            let planner = CountingPlanner {
                calls: Default::default(),
            };
            let (proposal, _) =
                route_gate_one(&startup, context, &request, &mut planner.clone(), &|| false)
                    .unwrap_or_else(|refused| {
                        panic!(
                            "startup --profile {profile} for {request_text}: {refused}\n{screen}"
                        )
                    });
            let selected = proposal.selected.expect("startup profile card");
            assert_eq!(
                selected.profile,
                ProfileId::parse(profile),
                "{request_text} --profile {profile}"
            );
        }
        profiles
    }

    fn follow_start_another_folder_and_assert_card(
        request_text: &str,
        explicit_profile: Option<&str>,
        expected_profile: &str,
    ) {
        let root = tempfile::tempdir().unwrap();
        let extra = explicit_profile
            .map(|profile| vec!["--profile", profile])
            .unwrap_or_default();
        let config = general_repository_config(root.path(), &extra);
        let context = workspace_context(root.path()).with_locale(GateOneLocale::En);
        let request = crate::tui::slash::parse_inline_request(request_text).unwrap();
        let planner = CountingPlanner {
            calls: Default::default(),
        };
        let (proposal, _) =
            route_gate_one(&config, &context, &request, &mut planner.clone(), &|| false)
                .unwrap_or_else(|refused| {
                    panic!(
                        "another work folder for {request_text} / {explicit_profile:?}: {refused}"
                    )
                });
        let selected = proposal.selected.expect("card in another work folder");
        assert_eq!(
            selected.profile,
            ProfileId::parse(expected_profile),
            "{request_text} / {explicit_profile:?}"
        );
    }

    #[test]
    fn workspace_contradicting_profile_examples_are_omitted_and_valid_examples_work() {
        let nextjs = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(nextjs.path().join("app")).unwrap();
        std::fs::write(nextjs.path().join("package.json"), "{}").unwrap();
        std::fs::write(
            nextjs.path().join("app/page.tsx"),
            "export default function Page() { return null; }\n",
        )
        .unwrap();
        let cli = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(cli.path().join("cli")).unwrap();
        std::fs::write(cli.path().join("cli/main.py"), "print('ok')\n").unwrap();

        let en = |workspace: &std::path::Path| {
            workspace_context(workspace).with_locale(GateOneLocale::En)
        };
        let ja = |workspace: &std::path::Path| {
            workspace_context(workspace).with_locale(GateOneLocale::Ja)
        };

        // Example 1: Next.js folder, no explicit profile, Investigate the csv export.
        // The workspace profile pair is unsupported; only another work folder works.
        let config = general_repository_config(nextjs.path(), &[]);
        let request_text = "Investigate the csv export";
        let request = crate::tui::slash::parse_inline_request(request_text).unwrap();
        let planner = FixedPlanner::responding("");
        let screen = route_gate_one_with_profile_and_note(
            &config,
            &en(nextjs.path()),
            &request,
            &mut planner.clone(),
            &|| false,
        )
        .expect_err("workspace profile pair is unsupported");
        assert!(screen.contains("start in another work folder"), "{screen}");
        assert!(
            !screen.contains("ask with the profile that matches the work folder"),
            "{screen}"
        );
        assert!(printed_profile_steps(&screen).is_empty(), "{screen}");
        follow_start_another_folder_and_assert_card(request_text, None, "data");
        let ja_planner = FixedPlanner::responding("");
        let ja_screen = route_gate_one_with_profile_and_note(
            &config,
            &ja(nextjs.path()),
            &request,
            &mut ja_planner.clone(),
            &|| false,
        )
        .expect_err("Japanese workspace profile pair is unsupported");
        assert!(
            ja_screen.contains("別の作業フォルダで始める"),
            "{ja_screen}"
        );
        assert!(
            !ja_screen.contains("作業フォルダに合う profile"),
            "{ja_screen}"
        );
        assert!(printed_profile_steps(&ja_screen).is_empty(), "{ja_screen}");
        follow_start_another_folder_and_assert_card(request_text, None, "data");

        // Example 2: CLI folder, --profile data, Fix the bug.
        // Neither a workspace-matching profile pair nor the explicit profile pair exists.
        let data_config = general_repository_config(cli.path(), &["--profile", "data"]);
        let request_text = "Fix the bug";
        let request = crate::tui::slash::parse_inline_request(request_text).unwrap();
        let planner = FixedPlanner::responding("");
        let screen = route_gate_one_with_profile_and_note(
            &data_config,
            &en(cli.path()),
            &request,
            &mut planner.clone(),
            &|| false,
        )
        .expect_err("no supported workspace or explicit pair");
        assert!(
            screen.contains(
                "Remove the conflicting wording, or correct --profile/--intent to match the request or workspace, then resend."
            ),
            "{screen}"
        );
        assert!(!screen.contains("start in another work folder"), "{screen}");
        assert!(
            !screen.contains("ask with the profile that matches the work folder"),
            "{screen}"
        );
        assert!(printed_profile_steps(&screen).is_empty(), "{screen}");
        let ja_planner = FixedPlanner::responding("");
        let ja_screen = route_gate_one_with_profile_and_note(
            &data_config,
            &ja(cli.path()),
            &request,
            &mut ja_planner.clone(),
            &|| false,
        )
        .expect_err("Japanese no supported pair");
        assert!(
            ja_screen
                .contains("依頼・作業フォルダに合う --profile/--intent に直して再送してください。"),
            "{ja_screen}"
        );
        assert!(
            !ja_screen.contains("別の作業フォルダで始める"),
            "{ja_screen}"
        );
        assert!(
            !ja_screen.contains("作業フォルダに合う profile"),
            "{ja_screen}"
        );
        assert!(printed_profile_steps(&ja_screen).is_empty(), "{ja_screen}");

        // Example 3: CLI folder, --profile data, Create a CLI tool.
        // The explicit profile contradicts the CLI request words; the workspace profile works.
        let request_text = "Create a CLI tool";
        let request = crate::tui::slash::parse_inline_request(request_text).unwrap();
        let planner = FixedPlanner::responding("");
        let screen = route_gate_one_with_profile_and_note(
            &data_config,
            &en(cli.path()),
            &request,
            &mut planner.clone(),
            &|| false,
        )
        .expect_err("explicit data contradicts the CLI request words");
        assert!(
            screen.contains("ask with the profile that matches the work folder"),
            "{screen}"
        );
        assert!(!screen.contains("start in another work folder"), "{screen}");
        assert!(!screen.contains("/profile data"), "{screen}");
        assert!(!screen.contains("--profile data"), "{screen}");
        assert_eq!(
            follow_printed_profile_steps_and_assert_cards(
                cli.path(),
                &data_config,
                &en(cli.path()),
                request_text,
                &screen
            ),
            vec!["python-cli"]
        );
        let ja_planner = FixedPlanner::responding("");
        let ja_screen = route_gate_one_with_profile_and_note(
            &data_config,
            &ja(cli.path()),
            &request,
            &mut ja_planner.clone(),
            &|| false,
        )
        .expect_err("Japanese explicit data contradicts the CLI request words");
        assert!(
            ja_screen.contains("作業フォルダに合う profile"),
            "{ja_screen}"
        );
        assert!(ja_screen.contains("`/profile python-cli`"), "{ja_screen}");
        assert!(ja_screen.contains("`--profile python-cli`"), "{ja_screen}");
        assert!(
            !ja_screen.contains("別の作業フォルダで始める"),
            "{ja_screen}"
        );
        assert!(!ja_screen.contains("いずれか"), "{ja_screen}");
        follow_printed_profile_steps_and_assert_cards(
            cli.path(),
            &data_config,
            &ja(cli.path()),
            request_text,
            &ja_screen,
        );

        // Next.js folder, no explicit profile, Create a csv export button:
        // both the workspace-matching profile and another work folder work.
        let nextjs_config = general_repository_config(nextjs.path(), &[]);
        let request_text = "Create a csv export button";
        let request = crate::tui::slash::parse_inline_request(request_text).unwrap();
        let planner = FixedPlanner::responding("");
        let screen = route_gate_one_with_profile_and_note(
            &nextjs_config,
            &en(nextjs.path()),
            &request,
            &mut planner.clone(),
            &|| false,
        )
        .expect_err("workspace and request profiles disagree");
        assert!(
            screen.contains("ask with the profile that matches the work folder"),
            "{screen}"
        );
        assert!(screen.contains("start in another work folder"), "{screen}");
        assert!(!screen.contains("/profile data"), "{screen}");
        assert!(!screen.contains("--profile data"), "{screen}");
        assert_eq!(
            follow_printed_profile_steps_and_assert_cards(
                nextjs.path(),
                &nextjs_config,
                &en(nextjs.path()),
                request_text,
                &screen
            ),
            vec!["nextjs"]
        );
        follow_start_another_folder_and_assert_card(request_text, None, "data");
        let ja_planner = FixedPlanner::responding("");
        let ja_screen = route_gate_one_with_profile_and_note(
            &nextjs_config,
            &ja(nextjs.path()),
            &request,
            &mut ja_planner.clone(),
            &|| false,
        )
        .expect_err("Japanese workspace and request profiles disagree");
        assert!(
            ja_screen
                .contains("矛盾する語を除いてください。作業フォルダに合う profile で依頼するには"),
            "{ja_screen}"
        );
        assert!(
            ja_screen.contains("別の作業フォルダで始めることもできます"),
            "{ja_screen}"
        );
        assert!(!ja_screen.contains("/profile data"), "{ja_screen}");
        assert!(!ja_screen.contains("いずれか"), "{ja_screen}");
        assert_eq!(
            follow_printed_profile_steps_and_assert_cards(
                nextjs.path(),
                &nextjs_config,
                &ja(nextjs.path()),
                request_text,
                &ja_screen,
            ),
            vec!["nextjs"]
        );
        follow_start_another_folder_and_assert_card(request_text, None, "data");

        // Next.js folder, explicit python-cli matches the CLI request words:
        // the workspace profile and another work folder with the explicit profile both work.
        let cli_words_config =
            general_repository_config(nextjs.path(), &["--profile", "python-cli"]);
        let request_text = "Create a CLI tool";
        let request = crate::tui::slash::parse_inline_request(request_text).unwrap();
        let planner = FixedPlanner::responding("");
        let screen = route_gate_one_with_profile_and_note(
            &cli_words_config,
            &en(nextjs.path()),
            &request,
            &mut planner.clone(),
            &|| false,
        )
        .expect_err("explicit python-cli contradicts the line workspace");
        assert!(
            screen.contains("ask with the profile that matches the work folder"),
            "{screen}"
        );
        assert!(screen.contains("start in another work folder"), "{screen}");
        assert_eq!(
            follow_printed_profile_steps_and_assert_cards(
                nextjs.path(),
                &cli_words_config,
                &en(nextjs.path()),
                request_text,
                &screen
            ),
            vec!["nextjs"]
        );
        follow_start_another_folder_and_assert_card(request_text, Some("python-cli"), "python-cli");

        // Next.js folder, explicit data matches the csv request words:
        // the workspace profile and another work folder with the explicit profile both work.
        let data_in_nextjs = general_repository_config(nextjs.path(), &["--profile", "data"]);
        let request_text = "Create a csv export button";
        let request = crate::tui::slash::parse_inline_request(request_text).unwrap();
        let planner = FixedPlanner::responding("");
        let screen = route_gate_one_with_profile_and_note(
            &data_in_nextjs,
            &en(nextjs.path()),
            &request,
            &mut planner.clone(),
            &|| false,
        )
        .expect_err("explicit data contradicts the nextjs workspace");
        assert!(
            screen.contains("ask with the profile that matches the work folder"),
            "{screen}"
        );
        assert!(screen.contains("start in another work folder"), "{screen}");
        assert_eq!(
            follow_printed_profile_steps_and_assert_cards(
                nextjs.path(),
                &data_in_nextjs,
                &en(nextjs.path()),
                request_text,
                &screen
            ),
            vec!["nextjs"]
        );
        follow_start_another_folder_and_assert_card(request_text, Some("data"), "data");
    }

    fn printed_restart_steps(screen: &str) -> Vec<(String, String)> {
        let mut steps = Vec::new();
        let mut rest = screen;
        while let Some(index) = rest.find("--profile ") {
            let after = &rest[index + "--profile ".len()..];
            let profile = after
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
                .collect::<String>();
            if profile.is_empty() {
                rest = &after[1..];
                continue;
            }
            let after_profile = &after[profile.len()..];
            if let Some(after_intent) = after_profile.strip_prefix(" --intent ") {
                let intent = after_intent
                    .chars()
                    .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
                    .collect::<String>();
                if !intent.is_empty()
                    && !steps.iter().any(|(known_profile, known_intent)| {
                        known_profile == &profile && known_intent == &intent
                    })
                {
                    steps.push((profile.clone(), intent));
                }
            }
            rest = &after[profile.len()..];
        }
        steps
    }

    #[test]
    fn refusal_restart_steps_without_intent_word_reach_cards() {
        for (request_text, expected_steps, rephrased) in [
            (
                "Tidy up",
                vec![
                    ("nextjs", "create"),
                    ("nextjs", "fix"),
                    ("data", "create"),
                    ("data", "investigate"),
                    ("python-cli", "create"),
                    ("ingest", "create"),
                ],
                "Create a CSV export",
            ),
            (
                "CSV export",
                vec![("data", "create"), ("data", "investigate")],
                "Create a CSV export",
            ),
        ] {
            for locale in [GateOneLocale::En, GateOneLocale::Ja] {
                let root = tempfile::tempdir().unwrap();
                let config = general_repository_config(root.path(), &[]);
                let context = workspace_context(root.path()).with_locale(locale);
                let request = crate::tui::slash::parse_inline_request(request_text).unwrap();
                let planner = FixedPlanner::responding("");
                let screen = route_gate_one_with_profile_and_note(
                    &config,
                    &context,
                    &request,
                    &mut planner.clone(),
                    &|| false,
                )
                .expect_err("a refusal without an intent word");
                let steps = printed_restart_steps(&screen);
                let expected = expected_steps
                    .iter()
                    .map(|(profile, intent)| ((*profile).to_string(), (*intent).to_string()))
                    .collect::<Vec<_>>();
                assert_eq!(steps, expected, "{request_text} {locale:?}: {screen}");
                match locale {
                    GateOneLocale::En => {
                        assert!(screen.contains("rephrase the request"), "{screen}");
                        assert!(!screen.contains("from the choices"), "{screen}");
                    }
                    GateOneLocale::Ja => {
                        assert!(screen.contains("依頼を言い直す"), "{screen}");
                        assert!(!screen.contains("選択肢から profile"), "{screen}");
                        assert!(!screen.contains("いずれか"), "{screen}");
                    }
                }
                for (profile, intent) in &steps {
                    let startup = general_repository_config(
                        root.path(),
                        &["--profile", profile.as_str(), "--intent", intent.as_str()],
                    );
                    let planner = CountingPlanner {
                        calls: Default::default(),
                    };
                    let (proposal, _) =
                        route_gate_one(&startup, &context, &request, &mut planner.clone(), &|| {
                            false
                        })
                        .unwrap_or_else(|refused| {
                            panic!(
                                "{request_text} / --profile {profile} --intent {intent}: {refused}\n{screen}"
                            )
                        });
                    assert_eq!(
                        planner.calls.load(std::sync::atomic::Ordering::SeqCst),
                        0,
                        "{request_text} / --profile {profile} --intent {intent}"
                    );
                    let selected = proposal.selected.expect("restart profile card");
                    assert_eq!(selected.profile, ProfileId::parse(profile));
                    assert_eq!(selected.intent.as_str(), intent.as_str());
                }
                let rephrased_request = crate::tui::slash::parse_inline_request(rephrased).unwrap();
                let planner = CountingPlanner {
                    calls: Default::default(),
                };
                let (proposal, _) = route_gate_one(
                    &config,
                    &context,
                    &rephrased_request,
                    &mut planner.clone(),
                    &|| false,
                )
                .unwrap_or_else(|refused| panic!("rephrased {request_text}: {refused}\n{screen}"));
                let selected = proposal.selected.expect("rephrased card");
                assert_eq!(selected.profile, ProfileId::Data);
                assert_eq!(selected.intent, IntentId::Create);
            }
        }

        let root = tempfile::tempdir().unwrap();
        let base = general_repository_config(root.path(), &[]);
        let switched =
            update_profile(&base, &["/profile".to_string(), "data".to_string()]).unwrap();
        let context = workspace_context(root.path()).with_locale(GateOneLocale::En);
        let request = crate::tui::slash::parse_inline_request("CSV export").unwrap();
        let planner = FixedPlanner::responding("");
        let screen = route_gate_one_with_profile_and_note(
            &switched,
            &context,
            &request,
            &mut planner.clone(),
            &|| false,
        )
        .expect_err("/profile data alone does not settle the intent");
        assert_eq!(
            printed_restart_steps(&screen),
            vec![
                ("data".to_string(), "create".to_string()),
                ("data".to_string(), "investigate".to_string())
            ],
            "{screen}"
        );

        let invalid_shape_root = tempfile::tempdir().unwrap();
        let invalid_shape_config = general_repository_config(invalid_shape_root.path(), &[]);
        let invalid_shape_context =
            workspace_context(invalid_shape_root.path()).with_locale(GateOneLocale::En);
        let planner = FixedPlanner::responding(r#"{"none": true}"#);
        let screen = route_gate_one_with_profile_and_note(
            &invalid_shape_config,
            &invalid_shape_context,
            &request,
            &mut planner.clone(),
            &|| false,
        )
        .expect_err("a none answer with profile evidence is refused as invalid shape");
        assert!(screen.contains("invalid shape"), "{screen}");
        let steps = printed_restart_steps(&screen);
        assert_eq!(
            steps,
            vec![
                ("data".to_string(), "create".to_string()),
                ("data".to_string(), "investigate".to_string())
            ],
            "{screen}"
        );
        for (profile, intent) in &steps {
            let startup = general_repository_config(
                invalid_shape_root.path(),
                &["--profile", profile.as_str(), "--intent", intent.as_str()],
            );
            let planner = CountingPlanner {
                calls: Default::default(),
            };
            let (proposal, _) = route_gate_one(
                &startup,
                &invalid_shape_context,
                &request,
                &mut planner.clone(),
                &|| false,
            )
            .unwrap_or_else(|refused| {
                panic!(
                    "invalid shape restart --profile {profile} --intent {intent}: {refused}\n{screen}"
                )
            });
            let selected = proposal.selected.expect("restart card");
            assert_eq!(selected.profile, ProfileId::parse(profile));
            assert_eq!(selected.intent.as_str(), intent.as_str());
        }
    }

    #[test]
    fn two_profile_refusal_screen_names_two_profiles_and_keeps_event_reason() {
        let root = tempfile::tempdir().unwrap();
        let config = general_repository_config(root.path(), &[]);
        for locale in [GateOneLocale::En, GateOneLocale::Ja] {
            let context = workspace_context(root.path()).with_locale(locale);
            let request =
                crate::tui::slash::parse_inline_request("Create a Next.js app with a CLI").unwrap();
            let planner = FixedPlanner::responding("");
            let refused = route_gate_one_with_profile_and_note(
                &config,
                &context,
                &request,
                &mut planner.clone(),
                &|| false,
            )
            .expect_err("two request profiles refuse");
            match locale {
                GateOneLocale::En => {
                    assert!(
                        refused.contains("the request words point to two profiles"),
                        "{refused}"
                    );
                    assert!(
                        !refused.contains("explicit profile or intent contradicts"),
                        "{refused}"
                    );
                    assert!(refused.contains("contradicts"), "{refused}");
                }
                GateOneLocale::Ja => {
                    assert!(
                        refused.contains("依頼の語が2つの profile を示して"),
                        "{refused}"
                    );
                    assert!(!refused.contains("明示した profile"), "{refused}");
                }
            }
        }
        let events = std::fs::read_to_string(config.eval_events_path.as_ref().unwrap()).unwrap();
        let refusal = events
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|event| event["event"] == "route_refused")
            .expect("route_refused event");
        assert_eq!(refusal["reason"], "contradiction");
    }

    fn start_slow_http_server() -> (
        std::net::SocketAddr,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
        std::thread::JoinHandle<()>,
    ) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_thread = stop.clone();
        let handle = std::thread::spawn(move || {
            let mut held = Vec::new();
            while !stop_thread.load(std::sync::atomic::Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(true);
                        held.push(stream);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
            drop(held);
        });
        (address, stop, handle)
    }

    fn start_refusing_http_server() -> (
        std::net::SocketAddr,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
        std::thread::JoinHandle<()>,
    ) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_thread = stop.clone();
        let handle = std::thread::spawn(move || {
            while !stop_thread.load(std::sync::atomic::Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => drop(stream),
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        (address, stop, handle)
    }

    fn provider_timeout_test_config(
        root: &std::path::Path,
        provider: &str,
        address: std::net::SocketAddr,
    ) -> Config {
        match provider {
            "ollama" => {
                let host = format!("http://{address}");
                general_repository_config(
                    root,
                    &[
                        "--chat-timeout-secs",
                        "1",
                        "--chat-retries",
                        "0",
                        "--ollama-host",
                        &host,
                    ],
                )
            }
            "openai-compatible" => {
                let base_url = format!("http://{address}/v1");
                let parsed = crate::provider_cli::parse_from([
                    "commandagent",
                    "--cwd",
                    root.to_str().unwrap(),
                    "--no-preset",
                    "--provider",
                    "openai-compatible",
                    "--planner-provider",
                    "openai-compatible",
                    "--base-url",
                    &base_url,
                    "--model",
                    "m",
                    "--planner-model",
                    "m",
                    "--chat-timeout-secs",
                    "1",
                    "--chat-retries",
                    "0",
                ])
                .unwrap();
                let mut config =
                    Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options)
                        .unwrap();
                config.eval_events_path = Some(root.join("events.jsonl"));
                config.state_dir = root.join("state");
                config
            }
            other => panic!("unknown provider {other}"),
        }
    }

    fn route_refused_event(config: &Config) -> serde_json::Value {
        std::fs::read_to_string(config.eval_events_path.as_ref().unwrap())
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|event| event["event"] == "route_refused")
            .expect("route_refused event")
    }

    #[test]
    fn slow_provider_server_times_out_for_ollama_and_openai_compatible() {
        let request = crate::tui::slash::parse_inline_request("Create a toy").unwrap();
        for provider in ["ollama", "openai-compatible"] {
            let root = tempfile::tempdir().unwrap();
            let (address, stop, handle) = start_slow_http_server();
            let config = provider_timeout_test_config(root.path(), provider, address);
            let context = workspace_context(root.path()).with_locale(GateOneLocale::En);
            let mut planner = crate::providers::client_from_config(&config, true).unwrap();
            let refused = route_gate_one_with_profile_and_note(
                &config,
                &context,
                &request,
                &mut *planner,
                &|| false,
            )
            .expect_err("a slow provider times out");
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
            handle.join().unwrap();
            assert!(
                refused.contains("classifier timed out"),
                "{provider}: {refused}"
            );
            assert!(
                !refused.contains("classifier provider error"),
                "{provider}: {refused}"
            );
            let event = route_refused_event(&config);
            assert_eq!(event["reason"], "provider_error", "{provider}: {event}");
            assert_eq!(event["task_family"], "unknown", "{provider}: {event}");
        }
    }

    #[test]
    fn refusing_provider_server_stays_provider_error_for_ollama_and_openai_compatible() {
        let request = crate::tui::slash::parse_inline_request("Create a toy").unwrap();
        for provider in ["ollama", "openai-compatible"] {
            let root = tempfile::tempdir().unwrap();
            let (address, stop, handle) = start_refusing_http_server();
            let config = provider_timeout_test_config(root.path(), provider, address);
            let context = workspace_context(root.path()).with_locale(GateOneLocale::En);
            let mut planner = crate::providers::client_from_config(&config, true).unwrap();
            let refused = route_gate_one_with_profile_and_note(
                &config,
                &context,
                &request,
                &mut *planner,
                &|| false,
            )
            .expect_err("a refusing provider fails as provider error");
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
            handle.join().unwrap();
            assert!(
                refused.contains("classifier provider error"),
                "{provider}: {refused}"
            );
            assert!(
                !refused.contains("classifier timed out"),
                "{provider}: {refused}"
            );
            let event = route_refused_event(&config);
            assert_eq!(event["reason"], "provider_error", "{provider}: {event}");
            assert_eq!(event["task_family"], "unknown", "{provider}: {event}");
        }
    }

    #[test]
    fn two_profile_model_selection_card_shows_model_choice_note() {
        let root = tempfile::tempdir().unwrap();
        let config = general_repository_config(root.path(), &[]);
        let context = workspace_context(root.path()).with_locale(GateOneLocale::En);
        let request =
            crate::tui::slash::parse_inline_request("Create a Next.js app with a CLI").unwrap();
        let planner =
            FixedPlanner::responding(r#"{"profile":"nextjs","intent":"create","family":"list"}"#);
        let (proposal, pack, _, _) = route_gate_one_with_profile_and_note(
            &config,
            &context,
            &request,
            &mut planner.clone(),
            &|| false,
        )
        .unwrap();
        assert_eq!(planner.calls(), 1);
        let selected = proposal.selected.as_ref().expect("model-selected card");
        assert!(
            selected
                .bases
                .iter()
                .any(|basis| basis.rule == "model.profile" && basis.observation == "nextjs"),
            "{:?}",
            selected.bases
        );
        let mut shell = boundary_shell_for(&config);
        let identity = shell
            .begin_gate_one_with_locator_and_recovery(
                proposal,
                &request.request,
                &config.workspace_root,
                pins(),
                pack.selection.clone(),
                crate::tui::boundary_shell::GateOneOptions {
                    locator: Some(context.locator()),
                    recovery_plan_auto_runs: 0,
                },
            )
            .unwrap()
            .clone();
        for (locale, expected) in [
            (
                GateOneLocale::En,
                "- Note: The model chose this profile. If it is wrong, change it with /profile <name> or --profile <name>, or rephrase the request.",
            ),
            (
                GateOneLocale::Ja,
                "- 注: この profile は model が選びました。違う場合は、/profile <名> か --profile <名> で変えるか、依頼を言い直してください。",
            ),
        ] {
            let full = crate::tui::boundary_shell::presentation::render_gate_one_for_events_with_locale_and_note(
                &identity,
                context.locator(),
                config.eval_events_path.as_deref(),
                locale,
                None,
            )
            .unwrap();
            assert!(full.contains(expected), "{locale:?}: {full}");
            assert!(!full.contains("/profile nextjs"), "{locale:?}: {full}");
            assert!(!full.contains("--profile nextjs"), "{locale:?}: {full}");
            let compact =
                crate::tui::boundary_shell::compact_presentation::render_gate_one_compact_with_locale(
                    &identity,
                    context.locator(),
                    config.eval_events_path.as_deref(),
                    locale,
                )
                .unwrap();
            assert!(compact.contains(expected), "{locale:?}: {compact}");
            assert!(
                !compact.contains("/profile nextjs"),
                "{locale:?}: {compact}"
            );
            assert!(
                !compact.contains("--profile nextjs"),
                "{locale:?}: {compact}"
            );
            assert!(
                compact.lines().count() <= 15,
                "{locale:?}: {} lines:\n{compact}",
                compact.lines().count()
            );
        }
    }

    #[test]
    fn explicit_profile_matching_workspace_card_shows_request_profile_mismatch_line() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("app")).unwrap();
        std::fs::write(root.path().join("package.json"), "{}").unwrap();
        std::fs::write(
            root.path().join("app/page.tsx"),
            "export default function Page() { return null; }\n",
        )
        .unwrap();
        let config = general_repository_config(root.path(), &["--profile", "nextjs"]);
        let context = workspace_context(root.path()).with_locale(GateOneLocale::En);
        let request = crate::tui::slash::parse_inline_request(
            "Create a Python CLI that converts temperatures between Celsius and Fahrenheit",
        )
        .unwrap();
        let planner = CountingPlanner {
            calls: Default::default(),
        };
        let (proposal, pack, _, _) = route_gate_one_with_profile_and_note(
            &config,
            &context,
            &request,
            &mut planner.clone(),
            &|| false,
        )
        .unwrap();
        let selected = proposal.selected.as_ref().expect("kept nextjs card");
        assert_eq!(selected.profile, ProfileId::Nextjs);
        let mut shell = boundary_shell_for(&config);
        let identity = shell
            .begin_gate_one_with_locator_and_recovery(
                proposal,
                &request.request,
                &config.workspace_root,
                pins(),
                pack.selection.clone(),
                crate::tui::boundary_shell::GateOneOptions {
                    locator: Some(context.locator()),
                    recovery_plan_auto_runs: 0,
                },
            )
            .unwrap()
            .clone();
        let full = crate::tui::boundary_shell::presentation::render_gate_one_for_events_with_locale_and_note(
            &identity,
            context.locator(),
            config.eval_events_path.as_deref(),
            GateOneLocale::En,
            None,
        )
        .unwrap();
        assert!(
            full.contains(
                "The request words (cli) point to python-cli; the chosen profile is nextjs."
            ),
            "{full}"
        );
    }

    #[test]
    fn generic_card_note_lists_selectable_profiles_without_fixed_recommendation() {
        let root = tempfile::tempdir().unwrap();
        let config = general_repository_config(root.path(), &[]);
        let context = workspace_context(root.path()).with_locale(GateOneLocale::En);
        let request =
            crate::tui::slash::parse_inline_request("a script that backs up a folder to zip")
                .unwrap();
        let planner = FixedPlanner::responding(r#"{"none": true}"#);
        let (_, _, _, note) = route_gate_one_with_profile_and_note(
            &config,
            &context,
            &request,
            &mut planner.clone(),
            &|| false,
        )
        .unwrap();
        let note = note.expect("generic guidance note");
        for expected in [
            "nextjs (create, fix)",
            "data (create, investigate)",
            "python-cli (create)",
            "ingest (create)",
            "`--profile <name>`",
            "`--profile nextjs`",
            "`--profile data`",
            "`--profile python-cli`",
            "`--profile ingest`",
        ] {
            assert!(note.contains(expected), "{note}");
        }
        assert!(!note.contains("use --profile nextjs"), "{note}");
    }

    #[test]
    fn explicit_profile_restart_steps_never_offer_workspace_contradicting_pairs() {
        for locale in [GateOneLocale::En, GateOneLocale::Ja] {
            // Example A: Next.js workspace, explicit nextjs, request words point to data.
            let nextjs = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(nextjs.path().join("app")).unwrap();
            std::fs::write(nextjs.path().join("package.json"), "{}").unwrap();
            std::fs::write(
                nextjs.path().join("app/page.tsx"),
                "export default function Page() { return null; }\n",
            )
            .unwrap();
            let nextjs_config = general_repository_config(nextjs.path(), &["--profile", "nextjs"]);
            let context = workspace_context(nextjs.path()).with_locale(locale);
            let request = crate::tui::slash::parse_inline_request("CSV export").unwrap();
            let planner = FixedPlanner::responding("");
            let screen = route_gate_one_with_profile_and_note(
                &nextjs_config,
                &context,
                &request,
                &mut planner.clone(),
                &|| false,
            )
            .expect_err("empty answer with explicit nextjs");
            assert_eq!(
                printed_restart_steps(&screen),
                vec![
                    ("nextjs".to_string(), "create".to_string()),
                    ("nextjs".to_string(), "fix".to_string())
                ],
                "{screen}"
            );
            for (profile, intent) in printed_restart_steps(&screen) {
                let startup = general_repository_config(
                    nextjs.path(),
                    &["--profile", profile.as_str(), "--intent", intent.as_str()],
                );
                let planner = CountingPlanner {
                    calls: Default::default(),
                };
                let (proposal, _) =
                    route_gate_one(&startup, &context, &request, &mut planner.clone(), &|| {
                        false
                    })
                    .unwrap_or_else(|refused| {
                        panic!("example A {profile} {intent}: {refused}\n{screen}")
                    });
                let selected = proposal.selected.expect("example A card");
                assert_eq!(selected.profile, ProfileId::parse(&profile));
                assert_eq!(selected.intent.as_str(), intent.as_str());
            }

            // Example B: CLI workspace, explicit python-cli, request intent fix is unsupported.
            let cli = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(cli.path().join("cli")).unwrap();
            std::fs::write(cli.path().join("cli/main.py"), "print('ok')\n").unwrap();
            let cli_config = general_repository_config(cli.path(), &["--profile", "python-cli"]);
            let context = workspace_context(cli.path()).with_locale(locale);
            let request = crate::tui::slash::parse_inline_request("Fix the csv export").unwrap();
            let planner = FixedPlanner::responding("");
            let screen = route_gate_one_with_profile_and_note(
                &cli_config,
                &context,
                &request,
                &mut planner.clone(),
                &|| false,
            )
            .expect_err("explicit python-cli with fix is unsupported");
            assert_eq!(
                printed_restart_steps(&screen),
                vec![("python-cli".to_string(), "create".to_string())],
                "{screen}"
            );
            for (profile, intent) in printed_restart_steps(&screen) {
                let startup = general_repository_config(
                    cli.path(),
                    &["--profile", profile.as_str(), "--intent", intent.as_str()],
                );
                let planner = CountingPlanner {
                    calls: Default::default(),
                };
                let (proposal, _) =
                    route_gate_one(&startup, &context, &request, &mut planner.clone(), &|| {
                        false
                    })
                    .unwrap_or_else(|refused| {
                        panic!("example B {profile} {intent}: {refused}\n{screen}")
                    });
                let selected = proposal.selected.expect("example B card");
                assert_eq!(selected.profile, ProfileId::parse(&profile));
                assert_eq!(selected.intent.as_str(), intent.as_str());
            }
        }
    }

    #[test]
    fn multi_profile_contradiction_without_intent_prints_restart_steps_with_intent() {
        let root = tempfile::tempdir().unwrap();
        let config = general_repository_config(root.path(), &[]);
        let context = workspace_context(root.path()).with_locale(GateOneLocale::En);
        let request = crate::tui::slash::parse_inline_request("Next.js CLI").unwrap();
        let planner = FixedPlanner::responding("");
        let screen = route_gate_one_with_profile_and_note(
            &config,
            &context,
            &request,
            &mut planner.clone(),
            &|| false,
        )
        .expect_err("two profiles without an intent word refuse");
        let steps = printed_restart_steps(&screen);
        assert_eq!(
            steps,
            vec![
                ("nextjs".to_string(), "create".to_string()),
                ("nextjs".to_string(), "fix".to_string()),
                ("python-cli".to_string(), "create".to_string())
            ],
            "{screen}"
        );
        assert!(!screen.contains("/profile "), "{screen}");
        assert!(screen.contains("--intent create"), "{screen}");
        for (profile, intent) in &steps {
            let startup = general_repository_config(
                root.path(),
                &["--profile", profile.as_str(), "--intent", intent.as_str()],
            );
            let planner = CountingPlanner {
                calls: Default::default(),
            };
            let (proposal, _) =
                route_gate_one(&startup, &context, &request, &mut planner.clone(), &|| {
                    false
                })
                .unwrap_or_else(|refused| panic!("{profile} {intent}: {refused}\n{screen}"));
            let selected = proposal.selected.expect("restart card");
            assert_eq!(selected.profile, ProfileId::parse(profile));
            assert_eq!(selected.intent.as_str(), intent.as_str());
        }
    }

    #[test]
    fn explicit_profile_without_workspace_contradicting_request_offers_working_request_profile_steps()
     {
        let root = tempfile::tempdir().unwrap();
        let config = general_repository_config(root.path(), &["--profile", "data"]);
        let request = crate::tui::slash::parse_inline_request("Next.js").unwrap();
        for locale in [GateOneLocale::En, GateOneLocale::Ja] {
            let context = workspace_context(root.path()).with_locale(locale);
            let planner = FixedPlanner::responding("");
            let screen = route_gate_one_with_profile_and_note(
                &config,
                &context,
                &request,
                &mut planner.clone(),
                &|| false,
            )
            .expect_err("explicit data contradicts the Next.js request words");
            assert_eq!(
                printed_restart_steps(&screen),
                vec![
                    ("nextjs".to_string(), "create".to_string()),
                    ("nextjs".to_string(), "fix".to_string())
                ],
                "{screen}"
            );
            assert!(!screen.contains("--profile data --intent"), "{screen}");
            for (profile, intent) in printed_restart_steps(&screen) {
                let startup = general_repository_config(
                    root.path(),
                    &["--profile", profile.as_str(), "--intent", intent.as_str()],
                );
                let planner = CountingPlanner {
                    calls: Default::default(),
                };
                let (proposal, _) =
                    route_gate_one(&startup, &context, &request, &mut planner.clone(), &|| {
                        false
                    })
                    .unwrap_or_else(|refused| panic!("{profile} {intent}: {refused}\n{screen}"));
                assert_eq!(
                    planner.calls.load(std::sync::atomic::Ordering::SeqCst),
                    0,
                    "{profile} {intent}"
                );
                let selected = proposal.selected.expect("restart card");
                assert_eq!(selected.profile, ProfileId::parse(&profile));
                assert_eq!(selected.intent.as_str(), intent.as_str());
            }
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum PrintedRestartStep {
        SlashProfile(String),
        StartupProfile(String),
        StartupPair(String, String),
    }

    fn all_printed_restart_steps(screen: &str) -> Vec<PrintedRestartStep> {
        let mut steps = Vec::new();
        let name_chars = |rest: &str| {
            rest.chars()
                .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
                .collect::<String>()
        };
        let mut rest = screen;
        while let Some(index) = rest.find("/profile ") {
            let after = &rest[index + "/profile ".len()..];
            let profile = name_chars(after);
            if profile.is_empty() {
                rest = if after.is_empty() { after } else { &after[1..] };
                continue;
            }
            let step = PrintedRestartStep::SlashProfile(profile.clone());
            if !steps.contains(&step) {
                steps.push(step);
            }
            rest = &after[profile.len()..];
        }
        let mut rest = screen;
        while let Some(index) = rest.find("--profile ") {
            let after = &rest[index + "--profile ".len()..];
            let profile = name_chars(after);
            if profile.is_empty() {
                rest = if after.is_empty() { after } else { &after[1..] };
                continue;
            }
            let after_profile = &after[profile.len()..];
            if let Some(after_intent) = after_profile.strip_prefix(" --intent ") {
                let intent = name_chars(after_intent);
                if intent.is_empty() {
                    rest = after_profile;
                    continue;
                }
                let step = PrintedRestartStep::StartupPair(profile, intent.clone());
                if !steps.contains(&step) {
                    steps.push(step);
                }
                rest = &after_intent[intent.len()..];
            } else {
                let step = PrintedRestartStep::StartupProfile(profile);
                if !steps.contains(&step) {
                    steps.push(step);
                }
                rest = after_profile;
            }
        }
        steps
    }

    #[test]
    fn printed_restart_steps_reach_cards_in_every_route_combination() {
        let request_kinds = [
            ("none", "something useful"),
            ("one", "csv export"),
            ("two", "Next.js csv export"),
            ("contradicting", "CLI export"),
            ("fix-no-route", "Fix the csv export"),
        ];
        let explicit_profiles = [
            None,
            Some("nextjs"),
            Some("python-cli"),
            Some("data"),
            Some("ingest"),
        ];
        let startup_intents = [None, Some("create"), Some("fix"), Some("investigate")];
        let mut total_cases = 0usize;
        let mut refusal_cases = 0usize;
        let mut applied_steps = 0usize;
        let mut saw_no_route_refusal = false;
        for workspace_kind in ["empty", "nextjs", "cli", "snapshot", "data"] {
            let root = tempfile::tempdir().unwrap();
            match workspace_kind {
                "empty" => {}
                "nextjs" => {
                    std::fs::create_dir_all(root.path().join("app")).unwrap();
                    std::fs::write(root.path().join("package.json"), "{}").unwrap();
                    std::fs::write(
                        root.path().join("app/page.tsx"),
                        "export default function Page() { return null; }\n",
                    )
                    .unwrap();
                }
                "cli" => {
                    std::fs::create_dir_all(root.path().join("cli")).unwrap();
                    std::fs::write(root.path().join("cli/main.py"), "print('ok')\n").unwrap();
                }
                "snapshot" => {
                    std::fs::create_dir_all(root.path().join("data/snapshots")).unwrap();
                    std::fs::write(
                        root.path().join("data/snapshots/events-list.html"),
                        "<html></html>",
                    )
                    .unwrap();
                }
                "data" => {
                    std::fs::create_dir_all(root.path().join("pipeline")).unwrap();
                    std::fs::write(root.path().join("pipeline/main.py"), "print('ok')\n").unwrap();
                    std::fs::write(root.path().join("input.csv"), "a,b\n1,2\n").unwrap();
                }
                other => panic!("unknown workspace {other}"),
            }
            for explicit in explicit_profiles {
                for startup_intent in startup_intents {
                    let mut args = Vec::new();
                    if let Some(profile) = explicit {
                        args.push("--profile");
                        args.push(profile);
                    }
                    if let Some(intent) = startup_intent {
                        args.push("--intent");
                        args.push(intent);
                    }
                    let config = general_repository_config(root.path(), &args);
                    for (request_kind, base_request) in request_kinds {
                        for intent_present in [false, true] {
                            let request_text = if intent_present {
                                format!("Create {base_request}")
                            } else {
                                base_request.to_string()
                            };
                            let request =
                                crate::tui::slash::parse_inline_request(&request_text).unwrap();
                            for locale in [GateOneLocale::En, GateOneLocale::Ja] {
                                total_cases += 1;
                                let context = workspace_context(root.path()).with_locale(locale);
                                let planner = FixedPlanner::responding("");
                                let result = route_gate_one_with_profile_and_note(
                                    &config,
                                    &context,
                                    &request,
                                    &mut planner.clone(),
                                    &|| false,
                                );
                                let Err(screen) = result else {
                                    continue;
                                };
                                refusal_cases += 1;
                                let case = format!(
                                    "{workspace_kind}/{explicit:?}/{request_kind}/intent_word={intent_present}/startup_intent={startup_intent:?}/{locale:?}"
                                );
                                if screen.to_ascii_lowercase().contains("no route")
                                    || screen.contains("ルートがありません")
                                {
                                    saw_no_route_refusal = true;
                                }
                                assert!(
                                    screen.contains("Gate 1")
                                        || screen.contains("Route remains typed unknown"),
                                    "{case}: {screen}"
                                );
                                let steps = all_printed_restart_steps(&screen);
                                for step in steps {
                                    applied_steps += 1;
                                    match &step {
                                        PrintedRestartStep::SlashProfile(profile) => {
                                            let switched = update_profile(
                                                &config,
                                                &["/profile".to_string(), profile.clone()],
                                            )
                                            .unwrap_or_else(|error| {
                                                panic!("{case} {step:?}: {error}\n{screen}")
                                            });
                                            let planner = CountingPlanner {
                                                calls: Default::default(),
                                            };
                                            let outcome = route_gate_one(
                                                &switched,
                                                &context,
                                                &request,
                                                &mut planner.clone(),
                                                &|| false,
                                            );
                                            assert!(
                                                outcome.is_ok(),
                                                "{case} {step:?} was refused: {outcome:?}\n{screen}"
                                            );
                                            assert_eq!(
                                                planner
                                                    .calls
                                                    .load(std::sync::atomic::Ordering::SeqCst),
                                                0,
                                                "{case} {step:?}"
                                            );
                                        }
                                        PrintedRestartStep::StartupProfile(profile) => {
                                            let startup = general_repository_config(
                                                root.path(),
                                                &["--profile", profile.as_str()],
                                            );
                                            let planner = CountingPlanner {
                                                calls: Default::default(),
                                            };
                                            let outcome = route_gate_one(
                                                &startup,
                                                &context,
                                                &request,
                                                &mut planner.clone(),
                                                &|| false,
                                            );
                                            assert!(
                                                outcome.is_ok(),
                                                "{case} {step:?} was refused: {outcome:?}\n{screen}"
                                            );
                                            assert_eq!(
                                                planner
                                                    .calls
                                                    .load(std::sync::atomic::Ordering::SeqCst),
                                                0,
                                                "{case} {step:?}"
                                            );
                                        }
                                        PrintedRestartStep::StartupPair(profile, intent) => {
                                            let startup = general_repository_config(
                                                root.path(),
                                                &[
                                                    "--profile",
                                                    profile.as_str(),
                                                    "--intent",
                                                    intent.as_str(),
                                                ],
                                            );
                                            let planner = CountingPlanner {
                                                calls: Default::default(),
                                            };
                                            let outcome = route_gate_one(
                                                &startup,
                                                &context,
                                                &request,
                                                &mut planner.clone(),
                                                &|| false,
                                            );
                                            assert!(
                                                outcome.is_ok(),
                                                "{case} {step:?} was refused: {outcome:?}\n{screen}"
                                            );
                                            assert_eq!(
                                                planner
                                                    .calls
                                                    .load(std::sync::atomic::Ordering::SeqCst),
                                                0,
                                                "{case} {step:?}"
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        assert!(total_cases > 0);
        assert!(refusal_cases > 0, "table never produced a refusal");
        assert!(applied_steps > 0, "table never printed a restart step");
        assert!(
            saw_no_route_refusal,
            "the table never covered a no-route-for-the-pair refusal"
        );
    }

    #[test]
    fn refusal_reason_names_more_than_one_profile_and_workspace_request_conflict() {
        let root = tempfile::tempdir().unwrap();
        let config = general_repository_config(root.path(), &[]);
        let request =
            crate::tui::slash::parse_inline_request("Create a Next.js csv snapshot CLI").unwrap();
        for (locale, expected, forbidden) in [
            (
                GateOneLocale::En,
                "the request words point to more than one profile (data, ingest, nextjs, python-cli)",
                "point to two profiles",
            ),
            (
                GateOneLocale::Ja,
                "依頼の語が複数の profile（data, ingest, nextjs, python-cli）を示して",
                "2つの profile",
            ),
        ] {
            let context = workspace_context(root.path()).with_locale(locale);
            let planner = FixedPlanner::responding("");
            let refused = route_gate_one_with_profile_and_note(
                &config,
                &context,
                &request,
                &mut planner.clone(),
                &|| false,
            )
            .expect_err("four request profiles refuse");
            assert!(refused.contains(expected), "{refused}");
            assert!(!refused.contains(forbidden), "{refused}");
        }

        let nextjs = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(nextjs.path().join("app")).unwrap();
        std::fs::write(nextjs.path().join("package.json"), "{}").unwrap();
        std::fs::write(
            nextjs.path().join("app/page.tsx"),
            "export default function Page() { return null; }\n",
        )
        .unwrap();
        let nextjs_config = general_repository_config(nextjs.path(), &[]);
        let request = crate::tui::slash::parse_inline_request("Create a CLI tool").unwrap();
        for (locale, expected) in [
            (
                GateOneLocale::En,
                "the request words point to python-cli, but the work folder looks like nextjs",
            ),
            (
                GateOneLocale::Ja,
                "依頼の語は python-cli を示していますが、作業フォルダは nextjs のようです",
            ),
        ] {
            let context = workspace_context(nextjs.path()).with_locale(locale);
            let planner = FixedPlanner::responding("");
            let refused = route_gate_one_with_profile_and_note(
                &nextjs_config,
                &context,
                &request,
                &mut planner.clone(),
                &|| false,
            )
            .expect_err("workspace and request profiles conflict");
            assert!(refused.contains(expected), "{refused}");
            assert!(!refused.contains("explicit profile"), "{refused}");
            assert!(!refused.contains("明示した profile"), "{refused}");
        }
    }
}

#[cfg(test)]
mod declared_verify_survival_tests {
    use clap::Parser;

    use super::{apply_confirmed_identity, update_profile};
    use crate::cli::Cli;
    use crate::config::Config;
    use crate::tui::boundary_shell::confirmation::{
        ConfirmationIdentity, ExecutionPins, PackSelection,
    };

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

    fn identity(root: &std::path::Path) -> ConfirmationIdentity {
        ConfirmationIdentity {
            request: "Create an app".to_string(),
            workspace: root.display().to_string(),
            profile: "generic".to_string(),
            intent: "create".to_string(),
            task_family: "generic".to_string(),
            route_bases: Vec::new(),
            contract_ref: String::new(),
            contract_checks: Vec::new(),
            band_full: 0,
            band_denominator: 1,
            band_rate: "0".to_string(),
            band_arm: String::new(),
            band_measurement: String::new(),
            band_source: String::new(),
            full_meaning: String::new(),
            pins: ExecutionPins {
                planner_provider: "ollama".to_string(),
                planner_model: "m".to_string(),
                executor_provider: "ollama".to_string(),
                executor_model: "m".to_string(),
                preset: "default".to_string(),
                think: None,
                openai_compatible_base_url: None,
                openai_compatible_context_budget: None,
            },
            pack: PackSelection::None,
            draft_manifest: None,
            declared_verify: Vec::new(),
            profile_inference_suppressed: String::new(),
            recovery_plan_auto_runs: 0,
        }
    }

    #[test]
    fn confirmed_repl_dispatch_clone_keeps_the_declaration() {
        let root = tempfile::tempdir().unwrap();
        let config = declared_config(root.path());
        let expected = config.field_sources.declared_verify.clone();
        assert!(expected.is_active());

        let mut confirmed = identity(root.path());
        confirmed.declared_verify = expected.commands.clone();
        confirmed.profile_inference_suppressed = "nextjs".to_string();
        let mut dispatch_config = config.clone();
        apply_confirmed_identity(&mut dispatch_config, &confirmed);
        assert_eq!(
            dispatch_config.field_sources.declared_verify.commands,
            expected.commands
        );
        assert_eq!(
            dispatch_config
                .field_sources
                .declared_verify
                .suppressed_inference
                .map(|inference| inference.profile),
            Some("nextjs")
        );
        assert_eq!(dispatch_config.profile, "generic");
    }

    #[test]
    fn profile_switch_is_refused_while_a_declaration_is_set() {
        let root = tempfile::tempdir().unwrap();
        let config = declared_config(root.path());
        let error =
            update_profile(&config, &["/profile".to_string(), "nextjs".to_string()]).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("/profile is refused while a verification declaration is set"),
            "{error}"
        );
    }
}
