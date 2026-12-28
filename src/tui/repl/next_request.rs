//! Swaps one complete REPL run boundary for the next request.
//!
//! The next request gets a fresh boundary shell and, when the current stream
//! already holds a confirmed run, a fresh event stream with rebuilt provider
//! clients, the same secret scope catalog and the sandbox events path moved
//! with it. The original run's state is kept by value and swapped back when the
//! new card is cancelled.

use std::path::PathBuf;

use crate::config::Config;
use crate::providers::ChatClient;
use crate::sensitive_data::RedactionContext;
use crate::tui::boundary_shell::BoundaryShell;
use crate::tui::boundary_shell::BoundaryState;
use crate::tui::boundary_shell::confirmation::ConfirmationIdentity;
use crate::tui::repl::pack_selection::ReplPackContext;

pub(crate) struct RunParts {
    pub config: Config,
    pub planner: Box<dyn ChatClient>,
    pub execution: Box<dyn ChatClient>,
    pub boundary_shell: BoundaryShell,
}

/// The one run assembly shared by REPL startup and rotation: clients from the
/// config, a boundary shell for the config's state directory and event stream.
pub(crate) fn build_run(
    mut config: Config,
    events_path: Option<PathBuf>,
) -> anyhow::Result<RunParts> {
    if let Some(path) = events_path {
        config.eval_events_path = Some(path);
    }
    let planner = crate::providers::client_from_config(&config, true)?;
    let execution = crate::providers::client_from_config(&config, false)?;
    let boundary_shell = BoundaryShell::new(
        config.state_dir.join("boundary-confirmations"),
        config.eval_events_path.clone(),
    )
    .with_workspace_root(config.workspace_root.clone());
    Ok(RunParts {
        config,
        planner,
        execution,
        boundary_shell,
    })
}

pub(crate) struct RunRefs<'a> {
    pub config: &'a mut Config,
    pub planner: &'a mut Box<dyn ChatClient>,
    pub execution: &'a mut Box<dyn ChatClient>,
    pub boundary_shell: &'a mut BoundaryShell,
    pub active_identity: &'a mut Option<ConfirmationIdentity>,
    pub active_pack_directory: &'a mut Option<PathBuf>,
    pub directive_round: &'a mut u32,
}

impl<'a> RunRefs<'a> {
    #[allow(
        clippy::too_many_arguments,
        reason = "explicit REPL run-scoped references"
    )]
    pub(crate) fn new(
        config: &'a mut Config,
        planner: &'a mut Box<dyn ChatClient>,
        execution: &'a mut Box<dyn ChatClient>,
        boundary_shell: &'a mut BoundaryShell,
        active_identity: &'a mut Option<ConfirmationIdentity>,
        active_pack_directory: &'a mut Option<PathBuf>,
        directive_round: &'a mut u32,
    ) -> Self {
        Self {
            config,
            planner,
            execution,
            boundary_shell,
            active_identity,
            active_pack_directory,
            directive_round,
        }
    }
}

pub(crate) fn render_gate_one_full_card(
    config: &Config,
    identity: &ConfirmationIdentity,
    pack_context: &ReplPackContext,
    note: Option<&str>,
) -> anyhow::Result<String> {
    crate::tui::boundary_shell::presentation::render_gate_one_for_events_with_locale_and_note(
        identity,
        pack_context.locator(),
        config.eval_events_path.as_deref(),
        pack_context.locale(),
        note,
    )
}

pub(crate) fn render_gate_one_card(
    config: &Config,
    identity: &ConfirmationIdentity,
    pack_context: &ReplPackContext,
    interactive_tty: bool,
    strict_confirmation: bool,
    note: Option<&str>,
) -> anyhow::Result<String> {
    if interactive_tty && !strict_confirmation {
        return crate::tui::boundary_shell::compact_presentation::render_gate_one_compact_with_locale_and_note(
            identity,
            pack_context.locator(),
            config.eval_events_path.as_deref(),
            pack_context.locale(),
            note,
        );
    }
    render_gate_one_full_card(config, identity, pack_context, note)
}

pub(crate) fn cancel_destination(state: &BoundaryState) -> &'static str {
    if matches!(
        state,
        BoundaryState::AcceptanceReady(_)
            | BoundaryState::FailureReady(_)
            | BoundaryState::UnmeasuredComplete(_)
    ) {
        "the finished run's actions"
    } else {
        "Collecting"
    }
}

pub(crate) fn sheet_for_result(
    identity: &ConfirmationIdentity,
    config: &Config,
    result: &anyhow::Result<String>,
) -> anyhow::Result<(crate::tui::boundary_shell::sheet::GeneratedSheet, bool)> {
    let failure_reason = result.as_ref().err().map(ToString::to_string);
    crate::tui::boundary_shell::sheet::generate_or_failed_fallback_with_reason(
        identity,
        config.eval_events_path.as_deref(),
        result.is_ok(),
        true,
        failure_reason.as_deref(),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BeginKind {
    PlainRequest,
    PackStart,
    DirectiveStart,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RestoreTarget {
    Rollback,
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RestoreOutcome {
    pub(crate) restored: bool,
    pub(crate) error: Option<String>,
}

struct Snapshot {
    config: Config,
    planner: Box<dyn ChatClient>,
    execution: Box<dyn ChatClient>,
    boundary_shell: BoundaryShell,
    active_identity: Option<ConfirmationIdentity>,
    active_pack_directory: Option<PathBuf>,
    directive_round: u32,
    scope: Option<RedactionContext>,
    sandbox_path: Option<PathBuf>,
    sheet_suffix: Option<String>,
    notice: Option<String>,
}

impl Clone for Snapshot {
    fn clone(&self) -> Self {
        Self {
            config: self.config.clone(),
            planner: self.planner.boxed_clone(),
            execution: self.execution.boxed_clone(),
            boundary_shell: self.boundary_shell.clone(),
            active_identity: self.active_identity.clone(),
            active_pack_directory: self.active_pack_directory.clone(),
            directive_round: self.directive_round,
            scope: self.scope.clone(),
            sandbox_path: self.sandbox_path.clone(),
            sheet_suffix: self.sheet_suffix.clone(),
            notice: self.notice.clone(),
        }
    }
}

impl Snapshot {
    fn capture(
        run: &RunRefs<'_>,
        sandbox_path: &Option<PathBuf>,
        sheet_suffix: &Option<String>,
        notice: &Option<String>,
    ) -> Self {
        Self {
            config: run.config.clone(),
            planner: run.planner.boxed_clone(),
            execution: run.execution.boxed_clone(),
            boundary_shell: run.boundary_shell.clone(),
            active_identity: run.active_identity.clone(),
            active_pack_directory: run.active_pack_directory.clone(),
            directive_round: *run.directive_round,
            scope: crate::sensitive_data::current(),
            sandbox_path: sandbox_path.clone(),
            sheet_suffix: sheet_suffix.clone(),
            notice: notice.clone(),
        }
    }
}

struct Saved {
    snapshot: Snapshot,
    cancel_return: Option<Snapshot>,
    control_return: Option<Snapshot>,
    request_in_flight: bool,
}

pub(crate) struct NextRequest {
    sandbox_path: Option<PathBuf>,
    pub(crate) sheet_suffix: Option<String>,
    notice: Option<String>,
    rollback: Option<Saved>,
    cancel_return: Option<Snapshot>,
    control_return: Option<Snapshot>,
    request_in_flight: bool,
}

impl NextRequest {
    pub(crate) fn new(sandbox_path: Option<PathBuf>) -> Self {
        Self {
            sandbox_path,
            sheet_suffix: None,
            notice: None,
            rollback: None,
            cancel_return: None,
            control_return: None,
            request_in_flight: false,
        }
    }

    pub(crate) fn begin(
        &mut self,
        run: RunRefs<'_>,
        kind: BeginKind,
    ) -> Result<Option<String>, String> {
        match kind {
            BeginKind::PackStart => {
                if !is_terminal(run.boundary_shell.state()) {
                    return Ok(None);
                }
                let previous_control_return = self.control_return.clone();
                if matches!(
                    run.boundary_shell.state(),
                    crate::tui::boundary_shell::BoundaryState::FailureReady(_)
                ) {
                    self.control_return = Some(Snapshot::capture(
                        &run,
                        &self.sandbox_path,
                        &self.sheet_suffix,
                        &self.notice,
                    ));
                }
                let pre =
                    Snapshot::capture(&run, &self.sandbox_path, &self.sheet_suffix, &self.notice);
                self.rollback = Some(Saved {
                    snapshot: pre,
                    cancel_return: None,
                    control_return: previous_control_return,
                    request_in_flight: false,
                });
                self.cancel_return = None;
                self.request_in_flight = false;
                return Ok(None);
            }
            BeginKind::DirectiveStart => {
                if !is_terminal(run.boundary_shell.state()) {
                    return Ok(None);
                }
                let previous_control_return = self.control_return.clone();
                self.control_return = Some(Snapshot::capture(
                    &run,
                    &self.sandbox_path,
                    &self.sheet_suffix,
                    &self.notice,
                ));
                let pre =
                    Snapshot::capture(&run, &self.sandbox_path, &self.sheet_suffix, &self.notice);
                self.rollback = Some(Saved {
                    snapshot: pre,
                    cancel_return: None,
                    control_return: previous_control_return,
                    request_in_flight: false,
                });
                self.cancel_return = None;
                self.request_in_flight = false;
                return Ok(None);
            }
            BeginKind::PlainRequest => {}
        }
        if let Some(refusal) = crate::tui::boundary_shell::next_request::repl_request_refusal(
            run.boundary_shell.state(),
        ) {
            return Err(refusal.to_string());
        }
        crate::tui::repl::run_exit::update_current(run.config.eval_events_path.as_deref());
        let pre = Snapshot::capture(&run, &self.sandbox_path, &self.sheet_suffix, &self.notice);
        let state = run.boundary_shell.state().clone();
        let cancel_return = if self.request_in_flight {
            self.cancel_return.clone().unwrap_or_else(|| pre.clone())
        } else if matches!(
            state,
            crate::tui::boundary_shell::BoundaryState::AwaitingDirectiveConfirmation { .. }
                | crate::tui::boundary_shell::BoundaryState::DirectiveConfirmed { .. }
                | crate::tui::boundary_shell::BoundaryState::AwaitingConfirmation { .. }
        ) && self.control_return.is_some()
        {
            self.control_return.clone().unwrap_or_else(|| pre.clone())
        } else {
            pre.clone()
        };
        let shared_allows =
            crate::tui::boundary_shell::next_request::shared_gate_one_allows(&state);
        let rotate = crate::tui::boundary_shell::next_request::stream_has_confirmed_run(
            run.config.eval_events_path.as_deref(),
        ) || !shared_allows;
        let saved = Saved {
            snapshot: pre,
            cancel_return: self.cancel_return.clone(),
            control_return: self.control_return.clone(),
            request_in_flight: self.request_in_flight,
        };
        if !rotate {
            self.rollback = Some(saved);
            self.cancel_return = Some(cancel_return);
            self.control_return = None;
            self.request_in_flight = true;
            return Ok(self.notice.clone());
        }
        let new_path = crate::eval_events::default_run_events_path(&run.config.workspace_root);
        let parts = build_run(run.config.clone(), Some(new_path.clone()))
            .map_err(|error| format!("could not rebuild provider clients: {error}"))?;
        crate::tui::repl::run_exit::protect_rotation(
            run.config.eval_events_path.as_deref(),
            run.config,
            &new_path,
            &parts.config,
        );
        let catalog = current_catalog(run.config);
        let _new_scope = crate::sensitive_data::install_scope(
            catalog,
            Some(&parts.config.workspace_root),
            Some(&new_path),
        );
        crate::tools::os_sandbox::set_events_path(Some(new_path.clone()));
        if let Some(status) = crate::tools::os_sandbox::status() {
            crate::eval_events::emit(
                Some(&new_path),
                crate::tools::os_sandbox::status_event(&status),
            );
        }
        *run.config = parts.config;
        *run.planner = parts.planner;
        *run.execution = parts.execution;
        *run.boundary_shell = parts.boundary_shell;
        *run.active_identity = None;
        *run.active_pack_directory = None;
        *run.directive_round = 0;
        let suffix = format!(
            "-run-{}",
            crate::tui::boundary_shell::next_request::run_id_token(&new_path)
        );
        let notice = format!("Note: new run event stream: {}", new_path.display());
        self.sandbox_path = Some(new_path);
        self.sheet_suffix = Some(suffix);
        self.notice = Some(notice.clone());
        self.rollback = Some(saved);
        self.cancel_return = Some(cancel_return);
        self.control_return = None;
        self.request_in_flight = true;
        Ok(Some(notice))
    }

    pub(crate) fn take_rollback(&mut self, mut run: RunRefs<'_>) -> RestoreOutcome {
        let Some(saved) = self.rollback.take() else {
            return RestoreOutcome {
                restored: false,
                error: None,
            };
        };
        if let Err(error) = restore_snapshot(&saved.snapshot, &mut run) {
            self.rollback = Some(saved);
            return RestoreOutcome {
                restored: false,
                error: Some(error),
            };
        }
        self.sandbox_path = saved.snapshot.sandbox_path.clone();
        crate::tools::os_sandbox::set_events_path(self.sandbox_path.clone());
        self.sheet_suffix = saved.snapshot.sheet_suffix.clone();
        self.notice = saved.snapshot.notice.clone();
        crate::tui::repl::run_exit::update_current(run.config.eval_events_path.as_deref());
        self.cancel_return = saved.cancel_return;
        self.control_return = saved.control_return;
        self.request_in_flight = saved.request_in_flight;
        RestoreOutcome {
            restored: true,
            error: None,
        }
    }

    /// Return to the settled state before the request chain, never to a previous
    /// awaiting card. A snapshot is used only when its saved state is settled.
    pub(crate) fn settle(&mut self, mut run: RunRefs<'_>) -> RestoreOutcome {
        if let Some(snapshot) = self.cancel_return.clone()
            && is_settled(snapshot.boundary_shell.state())
        {
            return match restore_snapshot(&snapshot, &mut run) {
                Ok(()) => {
                    self.sandbox_path = snapshot.sandbox_path;
                    crate::tools::os_sandbox::set_events_path(self.sandbox_path.clone());
                    self.sheet_suffix = snapshot.sheet_suffix;
                    self.notice = snapshot.notice;
                    crate::tui::repl::run_exit::update_current(
                        run.config.eval_events_path.as_deref(),
                    );
                    self.clear_pending();
                    RestoreOutcome {
                        restored: true,
                        error: None,
                    }
                }
                Err(error) => RestoreOutcome {
                    restored: false,
                    error: Some(error),
                },
            };
        }
        let Some(saved) = self.rollback.take() else {
            return RestoreOutcome {
                restored: false,
                error: None,
            };
        };
        if !is_settled(saved.snapshot.boundary_shell.state()) {
            self.rollback = Some(saved);
            return RestoreOutcome {
                restored: false,
                error: None,
            };
        }
        if let Err(error) = restore_snapshot(&saved.snapshot, &mut run) {
            self.rollback = Some(saved);
            return RestoreOutcome {
                restored: false,
                error: Some(error),
            };
        }
        self.sandbox_path = saved.snapshot.sandbox_path.clone();
        crate::tools::os_sandbox::set_events_path(self.sandbox_path.clone());
        self.sheet_suffix = saved.snapshot.sheet_suffix.clone();
        self.notice = saved.snapshot.notice.clone();
        crate::tui::repl::run_exit::update_current(run.config.eval_events_path.as_deref());
        self.clear_pending();
        RestoreOutcome {
            restored: true,
            error: None,
        }
    }

    pub(crate) fn restore(
        &mut self,
        mut run: RunRefs<'_>,
        target: RestoreTarget,
    ) -> Result<(), String> {
        match target {
            RestoreTarget::Rollback => {
                let outcome = self.take_rollback(run);
                match outcome.error {
                    Some(error) => Err(error),
                    None => Ok(()),
                }
            }
            RestoreTarget::Cancel => {
                if let Some(snapshot) = self.cancel_return.clone() {
                    restore_snapshot(&snapshot, &mut run)?;
                    self.sandbox_path = snapshot.sandbox_path;
                    crate::tools::os_sandbox::set_events_path(self.sandbox_path.clone());
                    self.sheet_suffix = snapshot.sheet_suffix;
                    self.notice = snapshot.notice;
                    crate::tui::repl::run_exit::update_current(
                        run.config.eval_events_path.as_deref(),
                    );
                    self.clear_pending();
                    return Ok(());
                }
                run.boundary_shell
                    .cancel_pending_confirmation()
                    .map_err(|error| error.to_string())?;
                *run.active_pack_directory = None;
                crate::tui::repl::run_exit::update_current(run.config.eval_events_path.as_deref());
                self.clear_pending();
                Ok(())
            }
        }
    }

    pub(crate) fn discard(&mut self) {
        self.clear_pending();
    }

    pub(crate) fn persist_run_sheet(
        &self,
        state_dir: &std::path::Path,
        identity: &ConfirmationIdentity,
        sheet: &crate::tui::boundary_shell::sheet::GeneratedSheet,
        events_path: Option<&std::path::Path>,
    ) -> anyhow::Result<PathBuf> {
        crate::tui::boundary_shell::sheet::persist_for_events_with_suffix(
            state_dir,
            identity,
            sheet,
            events_path,
            self.sheet_suffix.as_deref().unwrap_or(""),
        )
    }

    pub(crate) fn persist_directive_sheet(
        &self,
        state_dir: &std::path::Path,
        identity: &ConfirmationIdentity,
        sheet: &crate::tui::boundary_shell::sheet::GeneratedSheet,
        round: u32,
        events_path: Option<&std::path::Path>,
    ) -> anyhow::Result<PathBuf> {
        crate::tui::boundary_shell::sheet::persist_directive_round_for_events_with_suffix(
            state_dir,
            identity,
            sheet,
            round,
            events_path,
            self.sheet_suffix.as_deref().unwrap_or(""),
        )
    }

    fn clear_pending(&mut self) {
        self.rollback = None;
        self.cancel_return = None;
        self.control_return = None;
        self.request_in_flight = false;
    }
}

fn is_terminal(state: &crate::tui::boundary_shell::BoundaryState) -> bool {
    matches!(
        state,
        crate::tui::boundary_shell::BoundaryState::AcceptanceReady(_)
            | crate::tui::boundary_shell::BoundaryState::FailureReady(_)
            | crate::tui::boundary_shell::BoundaryState::UnmeasuredComplete(_)
    )
}

pub(crate) fn is_settled(state: &crate::tui::boundary_shell::BoundaryState) -> bool {
    is_terminal(state) || matches!(state, crate::tui::boundary_shell::BoundaryState::Collecting)
}

fn current_catalog(config: &Config) -> crate::sensitive_data::SecretCatalog {
    crate::sensitive_data::current()
        .map(|context| context.catalog().clone())
        .or_else(|| {
            crate::sensitive_data::registered_for(config.eval_events_path.as_deref())
                .map(|context| context.catalog().clone())
        })
        .or_else(|| {
            crate::sensitive_data::registered_for(Some(&config.workspace_root))
                .map(|context| context.catalog().clone())
        })
        .unwrap_or_default()
}

fn client_settings_changed(saved: &Config, current: &Config) -> bool {
    saved.model != current.model
        || saved.provider != current.provider
        || saved.planner_model != current.planner_model
        || saved.planner_provider != current.planner_provider
        || saved.classifier_model != current.classifier_model
        || saved.classifier_provider != current.classifier_provider
        || saved.openai_api != current.openai_api
        || saved.openai_compatible != current.openai_compatible
        || saved.ollama_host != current.ollama_host
        || saved.lm_studio_host != current.lm_studio_host
        || saved.planner_think != current.planner_think
        || saved.ollama_think != current.ollama_think
        || saved.num_predict != current.num_predict
        || saved.chat_timeout_secs != current.chat_timeout_secs
        || saved.chat_retries != current.chat_retries
        || saved.stream != current.stream
}

fn restore_snapshot(snapshot: &Snapshot, run: &mut RunRefs<'_>) -> Result<(), String> {
    if client_settings_changed(&snapshot.config, run.config) {
        let mut rebuilt = run.config.clone();
        rebuilt.eval_events_path = snapshot.config.eval_events_path.clone();
        let planner = crate::providers::client_from_config(&rebuilt, true)
            .map_err(|error| format!("could not rebuild provider clients: {error}"))?;
        let execution = crate::providers::client_from_config(&rebuilt, false)
            .map_err(|error| format!("could not rebuild provider clients: {error}"))?;
        run.config.eval_events_path = snapshot.config.eval_events_path.clone();
        *run.planner = planner;
        *run.execution = execution;
    } else {
        run.config.eval_events_path = snapshot.config.eval_events_path.clone();
        *run.planner = snapshot.planner.boxed_clone();
        *run.execution = snapshot.execution.boxed_clone();
    }
    *run.boundary_shell = snapshot.boundary_shell.clone();
    *run.active_identity = snapshot.active_identity.clone();
    *run.active_pack_directory = snapshot.active_pack_directory.clone();
    *run.directive_round = snapshot.directive_round;
    crate::sensitive_data::set_current(snapshot.scope.clone());
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use clap::Parser;
    use serde_json::json;

    use super::*;
    use crate::planner::adjudication::contract::IntentId;
    use crate::planner::profile::ProfileId;
    use crate::providers::AssistantReply;
    use crate::state::ConversationMessage;
    use crate::tools::registry::ToolSpec;
    use crate::tui::boundary_shell::BoundaryState;
    use crate::tui::boundary_shell::acceptance::NextAction;
    use crate::tui::boundary_shell::ambiguity::{
        ClassifierProvenance, ProposalStatus, RouteProposal,
    };
    use crate::tui::boundary_shell::confirmation::{ExecutionPins, PackSelection};
    use crate::tui::boundary_shell::family_catalog::TaskFamilyId;
    use crate::tui::boundary_shell::route::{RouteBasis, RouteCandidate};

    fn proposal() -> RouteProposal {
        RouteProposal {
            selected: Some(RouteCandidate {
                profile: ProfileId::Ingest,
                intent: IntentId::Create,
                family: TaskFamilyId::List,
                bases: vec![RouteBasis {
                    rule: "fixture",
                    observation: "list".to_string(),
                }],
                contract_ref: "docs/ingest-profile-contract.md",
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

    fn generic_proposal() -> RouteProposal {
        RouteProposal {
            selected: Some(RouteCandidate {
                profile: ProfileId::Generic,
                intent: IntentId::Create,
                family: TaskFamilyId::Unknown,
                bases: vec![RouteBasis {
                    rule:
                        crate::tui::boundary_shell::generic_route::GENERIC_UNMEASURED_FALLBACK_RULE,
                    observation: "generic".to_string(),
                }],
                contract_ref:
                    crate::tui::boundary_shell::generic_route::GENERIC_UNMEASURED_CONTRACT_REF,
            }),
            alternatives: Vec::new(),
            classifier: ClassifierProvenance {
                used: false,
                provider: "ollama".to_string(),
                model: "planner".to_string(),
                prompt_version: "fixture",
                candidate_keys: Vec::new(),
                raw_response_hash: None,
                parse_reason: "generic_fallback:no_profile_or_family_evidence".to_string(),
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

    struct PathClient {
        label: &'static str,
        path: Arc<Mutex<PathBuf>>,
    }

    impl PathClient {
        fn boxed(label: &'static str, path: PathBuf) -> Box<dyn ChatClient> {
            Box::new(Self {
                label,
                path: Arc::new(Mutex::new(path)),
            })
        }
    }

    impl ChatClient for PathClient {
        fn label(&self) -> &str {
            self.label
        }

        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(Self {
                label: self.label,
                path: Arc::clone(&self.path),
            })
        }

        fn chat(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            anyhow::bail!("test client never sends")
        }
    }

    fn workspace(root: &Path) -> PathBuf {
        let path = root.join("workspace");
        std::fs::create_dir_all(&path).unwrap();
        path.canonicalize().unwrap()
    }

    fn test_config(root: &Path) -> Config {
        let workspace = workspace(root);
        let mut config = Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            workspace.to_str().unwrap(),
            "--state-dir",
            root.join("state").to_str().unwrap(),
            "--provider",
            "ollama",
            "--model",
            "executor",
            "--planner-provider",
            "ollama",
            "--planner-model",
            "planner",
            "--no-preset",
        ]))
        .unwrap();
        config.eval_events_path = Some(workspace.join(".commandagent/runs/run-1/events.jsonl"));
        config
    }

    struct Locals {
        config: Config,
        planner: Box<dyn ChatClient>,
        execution: Box<dyn ChatClient>,
        boundary_shell: BoundaryShell,
        active_identity: Option<ConfirmationIdentity>,
        active_pack_directory: Option<PathBuf>,
        directive_round: u32,
        workspace: PathBuf,
        old_events: PathBuf,
    }

    impl Locals {
        fn refs(&mut self) -> RunRefs<'_> {
            RunRefs {
                config: &mut self.config,
                planner: &mut self.planner,
                execution: &mut self.execution,
                boundary_shell: &mut self.boundary_shell,
                active_identity: &mut self.active_identity,
                active_pack_directory: &mut self.active_pack_directory,
                directive_round: &mut self.directive_round,
            }
        }
    }

    fn finished_locals(root: &Path, generic_unmeasured: bool) -> Locals {
        let config = test_config(root);
        let workspace = PathBuf::from(&config.workspace_root);
        let old_events = config.eval_events_path.clone().unwrap();
        let mut shell = BoundaryShell::new(
            config.state_dir.join("boundary-confirmations"),
            Some(old_events.clone()),
        )
        .with_workspace_root(workspace.clone());
        let identity = if generic_unmeasured {
            let identity = shell
                .begin_gate_one(
                    generic_proposal(),
                    "create a generic note",
                    &workspace,
                    pins(),
                    PackSelection::None,
                )
                .unwrap()
                .clone();
            let hash = identity.card_hash().unwrap();
            shell.confirm(&hash).unwrap();
            shell.dispatch(|_| Ok("done".to_string())).unwrap();
            shell
                .present_terminal_with_unmeasured_complete(
                    "# sheet\n\n## 5. Stop reason\ncomplete".to_string(),
                    false,
                    Some("complete".to_string()),
                    true,
                )
                .unwrap();
            assert!(matches!(
                shell.state(),
                BoundaryState::UnmeasuredComplete(_)
            ));
            identity
        } else {
            let identity = shell
                .begin_gate_one(
                    proposal(),
                    "create the report",
                    &workspace,
                    pins(),
                    PackSelection::None,
                )
                .unwrap()
                .clone();
            let hash = identity.card_hash().unwrap();
            shell.confirm(&hash).unwrap();
            shell.dispatch(|_| Ok("done".to_string())).unwrap();
            shell
                .present_terminal(
                    "# sheet\n\n## 5. Stop reason\nfixture failure".to_string(),
                    false,
                    Some("fixture failure".to_string()),
                )
                .unwrap();
            assert!(matches!(shell.state(), BoundaryState::FailureReady(_)));
            identity
        };
        Locals {
            config,
            planner: PathClient::boxed("old-planner", old_events.clone()),
            execution: PathClient::boxed("old-executor", old_events.clone()),
            boundary_shell: shell,
            active_identity: Some(identity),
            active_pack_directory: None,
            directive_round: 0,
            workspace,
            old_events,
        }
    }

    fn pack_context(workspace: &Path) -> ReplPackContext {
        ReplPackContext::new(workspace.to_path_buf(), None)
    }

    #[test]
    fn failed_stream_without_stop_rotates_before_route_and_restores_on_cancel() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = tempfile::tempdir().unwrap();
        let mut locals = finished_locals(temp.path(), false);
        let old_bytes = std::fs::read(&locals.old_events).unwrap();
        assert!(
            old_bytes
                .windows(b"\"route_confirmed\"".len())
                .any(|w| w == b"\"route_confirmed\"")
        );
        assert!(
            !old_bytes
                .windows(b"\"tui_command_stop\"".len())
                .any(|w| w == b"\"tui_command_stop\"")
        );

        let catalog_secret = format!("ISSUE1607_SCOPE_{}", "SECRET");
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog
            .register_credential("TEST_KEY", &catalog_secret)
            .unwrap();
        let _scope = crate::sensitive_data::install_scope(
            catalog,
            Some(&locals.workspace),
            Some(&locals.old_events),
        );
        let mut next = NextRequest::new(Some(locals.old_events.clone()));
        let notice = next
            .begin(locals.refs(), BeginKind::PlainRequest)
            .unwrap()
            .expect("rotation shows a notice");
        let new_path = locals.config.eval_events_path.clone().unwrap();
        assert_ne!(new_path, locals.old_events);
        assert_eq!(std::fs::read(&locals.old_events).unwrap(), old_bytes);
        assert!(notice.contains(&new_path.display().to_string()), "{notice}");
        assert!(matches!(
            locals.boundary_shell.state(),
            BoundaryState::Collecting
        ));
        assert_eq!(locals.planner.label(), "ollama");
        assert_eq!(locals.execution.label(), "ollama");
        assert!(
            next.sheet_suffix
                .as_deref()
                .is_some_and(|s| s.starts_with("-run-"))
        );
        assert!(crate::sensitive_data::registered_for(Some(&new_path)).is_some());
        assert_eq!(
            crate::sensitive_data::current()
                .unwrap()
                .scrub_text(&catalog_secret),
            "<redacted>"
        );

        // A classified/refused route after rotation rolls everything back.
        crate::eval_events::emit(
            locals.config.eval_events_path.as_deref(),
            json!({"event": "provider_turn_duration", "provider": "ollama"}),
        );
        next.restore(locals.refs(), RestoreTarget::Rollback)
            .unwrap();
        assert_eq!(
            locals.config.eval_events_path,
            Some(locals.old_events.clone())
        );
        assert_eq!(locals.planner.label(), "old-planner");
        assert_eq!(locals.execution.label(), "old-executor");
        assert!(matches!(
            locals.boundary_shell.state(),
            BoundaryState::FailureReady(_)
        ));
        assert_eq!(std::fs::read(&locals.old_events).unwrap(), old_bytes);
        assert_eq!(
            crate::sensitive_data::current()
                .unwrap()
                .scrub_text(&catalog_secret),
            "<redacted>"
        );

        // Rotate again, create a card that needs its own confirmation, then cancel.
        let _notice = next.begin(locals.refs(), BeginKind::PlainRequest).unwrap();
        let card = locals
            .boundary_shell
            .begin_gate_one(
                proposal(),
                "create the report",
                &locals.workspace,
                pins(),
                PackSelection::None,
            )
            .unwrap()
            .clone();
        let card_hash = card.card_hash().unwrap();
        let mut ran = false;
        assert!(
            locals
                .boundary_shell
                .dispatch(|_| {
                    ran = true;
                    Ok("must not run".to_string())
                })
                .is_err()
        );
        assert!(!ran, "a new card must be confirmed again");
        next.restore(locals.refs(), RestoreTarget::Cancel).unwrap();
        assert!(matches!(
            locals.boundary_shell.state(),
            BoundaryState::FailureReady(_)
        ));
        assert_eq!(
            locals.config.eval_events_path,
            Some(locals.old_events.clone())
        );
        assert_eq!(locals.planner.label(), "old-planner");
        assert_eq!(locals.execution.label(), "old-executor");
        assert!(locals.active_identity.is_some());
        assert_eq!(std::fs::read(&locals.old_events).unwrap(), old_bytes);
        assert_ne!(card_hash, "");
    }

    #[test]
    fn rotation_writes_one_sandbox_status_event_without_run_start() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = tempfile::tempdir().unwrap();
        let mut locals = finished_locals(temp.path(), false);
        let tmp = temp.path().join("sandbox-tmp");
        std::fs::create_dir_all(&tmp).unwrap();
        let policy = crate::tools::os_sandbox::SandboxPolicy::with_home(
            &locals.workspace,
            &tmp,
            temp.path().join("home"),
        );
        crate::tools::os_sandbox::install_for_test(
            crate::tools::os_sandbox::SandboxMode::Off,
            policy,
            crate::tools::os_sandbox::SandboxAvailability::Available,
        );
        crate::tools::os_sandbox::set_events_path(Some(locals.old_events.clone()));
        let _ = crate::tools::os_sandbox::status().expect("sandbox status installed");
        let mut next = NextRequest::new(Some(locals.old_events.clone()));
        next.begin(locals.refs(), BeginKind::PlainRequest).unwrap();
        let new_path = locals.config.eval_events_path.clone().unwrap();
        let events = crate::eval_events::event_reader::read_lenient(&new_path);
        let status_events: Vec<_> = events
            .iter()
            .filter(|event| {
                event.get("event").and_then(|v| v.as_str()) == Some("bash_sandbox_status")
            })
            .collect();
        assert_eq!(status_events.len(), 1, "{events:?}");
        let event = status_events[0];
        for key in ["mode", "backend", "applied", "reason"] {
            assert!(event.get(key).is_some(), "missing {key}: {event}");
        }
        assert!(
            !events
                .iter()
                .any(|event| event.get("event").and_then(|v| v.as_str()) == Some("run_start"))
        );
        assert_eq!(
            crate::tools::os_sandbox::events_scope::current_path(),
            Some(new_path)
        );
        next.restore(locals.refs(), RestoreTarget::Cancel).unwrap();
        assert_eq!(
            crate::tools::os_sandbox::events_scope::current_path(),
            Some(locals.old_events.clone())
        );
    }

    #[test]
    fn rotation_skips_sandbox_status_when_no_status_is_installed() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = tempfile::tempdir().unwrap();
        let mut locals = finished_locals(temp.path(), false);
        assert!(crate::tools::os_sandbox::status().is_none());
        let mut next = NextRequest::new(Some(locals.old_events.clone()));
        next.begin(locals.refs(), BeginKind::PlainRequest).unwrap();
        let new_path = locals.config.eval_events_path.clone().unwrap();
        let events = crate::eval_events::event_reader::read_lenient(&new_path);
        assert!(!events.iter().any(
            |event| event.get("event").and_then(|v| v.as_str()) == Some("bash_sandbox_status")
        ));
    }

    #[test]
    fn model_provider_choice_survives_cancel_by_rebuilding_clients() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = tempfile::tempdir().unwrap();
        let mut locals = finished_locals(temp.path(), false);
        let mut next = NextRequest::new(Some(locals.old_events.clone()));
        let context = pack_context(&locals.workspace);
        next.begin(locals.refs(), BeginKind::PlainRequest).unwrap();
        locals
            .boundary_shell
            .begin_gate_one(
                proposal(),
                "second request",
                &locals.workspace,
                pins_for(&locals.config),
                PackSelection::None,
            )
            .unwrap();
        let outcome = crate::tui::repl::model_switch::handle_command(
            &mut locals.config,
            &mut locals.execution,
            &mut locals.planner,
            "/provider",
            &["lm-studio".to_string()],
            &context,
            &crate::tui::repl::model_switch::RealBackend,
        )
        .unwrap();
        assert!(matches!(
            outcome,
            crate::tui::repl::model_switch::Outcome::Applied(_)
        ));
        next.restore(locals.refs(), RestoreTarget::Cancel).unwrap();
        assert_eq!(
            locals.config.eval_events_path,
            Some(locals.old_events.clone())
        );
        assert_eq!(
            locals.execution.label(),
            locals
                .config
                .provider_label(crate::config::ProviderRole::Executor)
        );
        assert_eq!(
            locals.planner.label(),
            locals
                .config
                .provider_label(crate::config::ProviderRole::Planner)
        );
        next.begin(locals.refs(), BeginKind::PlainRequest).unwrap();
        let card = locals
            .boundary_shell
            .begin_gate_one(
                proposal(),
                "third request",
                &locals.workspace,
                pins_for(&locals.config),
                PackSelection::None,
            )
            .unwrap()
            .clone();
        assert_eq!(
            card.pins.executor_provider,
            locals
                .config
                .provider_label(crate::config::ProviderRole::Executor)
        );
        assert_eq!(card.pins.executor_provider, "lm-studio");
    }

    #[test]
    fn cancel_rebuild_failure_keeps_the_card_and_stream() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = tempfile::tempdir().unwrap();
        let mut locals = finished_locals(temp.path(), false);
        let mut next = NextRequest::new(Some(locals.old_events.clone()));
        next.begin(locals.refs(), BeginKind::PlainRequest).unwrap();
        let card = locals
            .boundary_shell
            .begin_gate_one(
                proposal(),
                "second request",
                &locals.workspace,
                pins_for(&locals.config),
                PackSelection::None,
            )
            .unwrap()
            .clone();
        let card_hash = card.card_hash().unwrap();
        let new_path = locals.config.eval_events_path.clone().unwrap();
        locals.config.provider = crate::config::Provider::LmStudio;
        locals.config.model = "changed-model".to_string();
        locals.config.lm_studio_host = "://not a url".to_string();
        let error = next
            .restore(locals.refs(), RestoreTarget::Cancel)
            .unwrap_err();
        assert!(
            error.contains("could not rebuild provider clients"),
            "{error}"
        );
        assert!(matches!(
            locals.boundary_shell.state(),
            BoundaryState::AwaitingConfirmation { card_hash: pending, .. } if *pending == card_hash
        ));
        assert_eq!(locals.config.eval_events_path, Some(new_path));
        assert!(next.cancel_return.is_some());
    }

    fn simulate_pack_card(locals: &mut Locals) {
        locals
            .boundary_shell
            .select_next_action(NextAction::PackChange)
            .unwrap();
        locals
            .boundary_shell
            .begin_gate_one(
                proposal(),
                "pack change card",
                &locals.workspace,
                pins(),
                PackSelection::None,
            )
            .unwrap();
    }

    #[test]
    fn pack_paths_keep_finished_state_and_rotate_the_next_request() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = tempfile::tempdir().unwrap();
        let mut locals = finished_locals(temp.path(), false);
        let mut next = NextRequest::new(Some(locals.old_events.clone()));
        next.begin(locals.refs(), BeginKind::PackStart).unwrap();
        simulate_pack_card(&mut locals);
        assert!(matches!(
            locals.boundary_shell.state(),
            BoundaryState::AwaitingConfirmation { .. }
        ));
        // Cancelling only the pack card returns to Collecting as before.
        next.restore(locals.refs(), RestoreTarget::Cancel).unwrap();
        assert!(matches!(
            locals.boundary_shell.state(),
            BoundaryState::Collecting
        ));
        assert_eq!(
            locals.config.eval_events_path,
            Some(locals.old_events.clone())
        );
        let bytes_before_request = std::fs::read(&locals.old_events).unwrap();
        // The next plain request still rotates because the stream has route_confirmed.
        let notice = next.begin(locals.refs(), BeginKind::PlainRequest).unwrap();
        assert!(notice.is_some());
        assert_ne!(
            locals.config.eval_events_path,
            Some(locals.old_events.clone())
        );
        assert_eq!(
            std::fs::read(&locals.old_events).unwrap(),
            bytes_before_request
        );
    }

    #[test]
    fn plain_request_from_pack_card_returns_to_finished_state_before_pack() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = tempfile::tempdir().unwrap();
        let mut locals = finished_locals(temp.path(), false);
        let mut next = NextRequest::new(Some(locals.old_events.clone()));
        next.begin(locals.refs(), BeginKind::PackStart).unwrap();
        simulate_pack_card(&mut locals);
        let old_bytes = std::fs::read(&locals.old_events).unwrap();
        let pack_shell = locals.boundary_shell.clone();
        // A refused plain request keeps the pack card and its stream.
        next.begin(locals.refs(), BeginKind::PlainRequest).unwrap();
        assert_ne!(
            locals.config.eval_events_path,
            Some(locals.old_events.clone())
        );
        next.restore(locals.refs(), RestoreTarget::Rollback)
            .unwrap();
        assert_eq!(
            format!("{:?}", locals.boundary_shell.state()),
            format!("{:?}", pack_shell.state())
        );
        assert_eq!(
            locals.config.eval_events_path,
            Some(locals.old_events.clone())
        );
        assert_eq!(std::fs::read(&locals.old_events).unwrap(), old_bytes);
        // An accepted replacement card returns on n to the finished state before /pack.
        next.begin(locals.refs(), BeginKind::PlainRequest).unwrap();
        locals
            .boundary_shell
            .begin_gate_one(
                proposal(),
                "replacement card",
                &locals.workspace,
                pins(),
                PackSelection::None,
            )
            .unwrap();
        next.restore(locals.refs(), RestoreTarget::Cancel).unwrap();
        assert!(matches!(
            locals.boundary_shell.state(),
            BoundaryState::FailureReady(_)
        ));
        assert_eq!(
            locals.config.eval_events_path,
            Some(locals.old_events.clone())
        );
        assert_eq!(std::fs::read(&locals.old_events).unwrap(), old_bytes);
    }

    #[test]
    fn directive_states_allow_new_request_and_cancel_returns_before_directive() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        for confirmed in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let mut locals = finished_locals(temp.path(), false);
            let mut next = NextRequest::new(Some(locals.old_events.clone()));
            next.begin(locals.refs(), BeginKind::DirectiveStart)
                .unwrap();
            let directive = locals
                .boundary_shell
                .begin_directive("repair the report", "run-1", 1)
                .unwrap()
                .clone();
            if confirmed {
                locals
                    .boundary_shell
                    .confirm_directive(directive.hash())
                    .unwrap();
                assert!(matches!(
                    locals.boundary_shell.state(),
                    BoundaryState::DirectiveConfirmed { .. }
                ));
            } else {
                assert!(matches!(
                    locals.boundary_shell.state(),
                    BoundaryState::AwaitingDirectiveConfirmation { .. }
                ));
            }
            let old_bytes = std::fs::read(&locals.old_events).unwrap();
            let artifact = directive.path().to_path_buf();
            let notice = next.begin(locals.refs(), BeginKind::PlainRequest).unwrap();
            assert!(notice.is_some());
            assert!(matches!(
                locals.boundary_shell.state(),
                BoundaryState::Collecting
            ));
            next.restore(locals.refs(), RestoreTarget::Cancel).unwrap();
            assert!(matches!(
                locals.boundary_shell.state(),
                BoundaryState::FailureReady(_)
            ));
            assert_eq!(
                locals.config.eval_events_path,
                Some(locals.old_events.clone())
            );
            assert!(artifact.is_file(), "recorded directive proposal must stay");
            assert_eq!(std::fs::read(&locals.old_events).unwrap(), old_bytes);
        }
    }

    #[test]
    fn running_states_refuse_with_next_step_and_no_state_name() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = tempfile::tempdir().unwrap();
        let mut locals = finished_locals(temp.path(), false);
        let mut next = NextRequest::new(Some(locals.old_events.clone()));
        let mut running_shell = BoundaryShell::new(
            locals.config.state_dir.join("boundary-confirmations"),
            Some(locals.old_events.clone()),
        )
        .with_workspace_root(locals.workspace.clone());
        let identity = running_shell
            .begin_gate_one(
                proposal(),
                "running request",
                &locals.workspace,
                pins(),
                PackSelection::None,
            )
            .unwrap()
            .clone();
        let hash = identity.card_hash().unwrap();
        running_shell.confirm(&hash).unwrap();
        running_shell
            .dispatch(|_| Ok("started".to_string()))
            .unwrap();
        assert!(matches!(
            running_shell.state(),
            BoundaryState::Running { .. }
        ));
        locals.boundary_shell = running_shell;
        let refused = next
            .begin(locals.refs(), BeginKind::PlainRequest)
            .unwrap_err();
        assert!(
            refused.contains("wait for it to finish or interrupt it"),
            "{refused}"
        );
        for forbidden in ["Running", "FailureReady", "AcceptanceReady", "card_hash:"] {
            assert!(!refused.contains(forbidden), "{refused}");
        }
        let directive_running = BoundaryState::DirectiveRunning {
            card_hash: "sha256:card".to_string(),
            directive_hash: "sha256:directive".to_string(),
            directive_round: 1,
            target_run_id: "run-1".to_string(),
        };
        let refusal =
            crate::tui::boundary_shell::next_request::repl_request_refusal(&directive_running)
                .expect("DirectiveRunning refused");
        assert!(
            refusal
                .to_string()
                .contains("wait for it to finish or interrupt it")
        );
        for forbidden in ["DirectiveRunning", "Running", "card_hash:"] {
            assert!(!refusal.to_string().contains(forbidden), "{refusal}");
        }
    }

    #[test]
    fn unmeasured_complete_stream_rotates_and_cancel_restores_it() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = tempfile::tempdir().unwrap();
        let mut locals = finished_locals(temp.path(), true);
        let old_bytes = std::fs::read(&locals.old_events).unwrap();
        let mut next = NextRequest::new(Some(locals.old_events.clone()));
        let notice = next.begin(locals.refs(), BeginKind::PlainRequest).unwrap();
        assert!(notice.is_some());
        assert_ne!(
            locals.config.eval_events_path,
            Some(locals.old_events.clone())
        );
        assert_eq!(std::fs::read(&locals.old_events).unwrap(), old_bytes);
        next.restore(locals.refs(), RestoreTarget::Cancel).unwrap();
        assert!(matches!(
            locals.boundary_shell.state(),
            BoundaryState::UnmeasuredComplete(_)
        ));
        assert_eq!(
            locals.config.eval_events_path,
            Some(locals.old_events.clone())
        );
        assert_eq!(std::fs::read(&locals.old_events).unwrap(), old_bytes);
    }

    #[test]
    fn acceptance_ready_stream_rotates_and_cancel_restores_it() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = tempfile::tempdir().unwrap();
        let mut locals = finished_locals(temp.path(), false);
        let mut shell = BoundaryShell::new(
            locals.config.state_dir.join("boundary-confirmations"),
            Some(locals.old_events.clone()),
        )
        .with_workspace_root(locals.workspace.clone());
        let identity = shell
            .begin_gate_one(
                proposal(),
                "full request",
                &locals.workspace,
                pins(),
                PackSelection::None,
            )
            .unwrap()
            .clone();
        let hash = identity.card_hash().unwrap();
        shell.confirm(&hash).unwrap();
        shell.dispatch(|_| Ok("done".to_string())).unwrap();
        shell
            .present_terminal(
                "# sheet\n\n## 5. Stop reason\ncompleted".to_string(),
                true,
                Some("completed".to_string()),
            )
            .unwrap();
        assert!(matches!(shell.state(), BoundaryState::AcceptanceReady(_)));
        locals.boundary_shell = shell;
        let old_bytes = std::fs::read(&locals.old_events).unwrap();
        let mut next = NextRequest::new(Some(locals.old_events.clone()));
        let notice = next.begin(locals.refs(), BeginKind::PlainRequest).unwrap();
        assert!(notice.is_some());
        assert_ne!(
            locals.config.eval_events_path,
            Some(locals.old_events.clone())
        );
        assert_eq!(std::fs::read(&locals.old_events).unwrap(), old_bytes);
        next.restore(locals.refs(), RestoreTarget::Cancel).unwrap();
        assert!(matches!(
            locals.boundary_shell.state(),
            BoundaryState::AcceptanceReady(_)
        ));
        assert_eq!(
            locals.config.eval_events_path,
            Some(locals.old_events.clone())
        );
        assert_eq!(std::fs::read(&locals.old_events).unwrap(), old_bytes);
    }

    #[test]
    fn sheet_for_result_fallback_carries_the_real_reason_and_is_not_full() {
        let temp = tempfile::tempdir().unwrap();
        let locals = finished_locals(temp.path(), false);
        let identity = locals.active_identity.clone().unwrap();
        let result: anyhow::Result<String> =
            Err(anyhow::anyhow!("second run failed before writing its stop"));
        let (sheet, unmeasured) = sheet_for_result(&identity, &locals.config, &result).unwrap();
        assert!(!sheet.full);
        assert!(!unmeasured);
        assert!(
            sheet
                .section5
                .as_deref()
                .is_some_and(|reason| reason.contains("second run failed before writing its stop")),
            "{:?}",
            sheet.section5
        );
        assert!(sheet.markdown.contains("## 5. Stop reason"));
        assert!(sheet.markdown.contains("Status: failed"));
        assert!(!sheet.markdown.contains("Gate 3"));
    }

    #[test]
    fn refused_replacement_keeps_first_card_and_its_stream() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = tempfile::tempdir().unwrap();
        let mut locals = finished_locals(temp.path(), false);
        let mut next = NextRequest::new(Some(locals.old_events.clone()));
        let notice = next
            .begin(locals.refs(), BeginKind::PlainRequest)
            .unwrap()
            .expect("rotation shows a notice");
        let first = locals
            .boundary_shell
            .begin_gate_one(
                proposal(),
                "first new card",
                &locals.workspace,
                pins(),
                PackSelection::None,
            )
            .unwrap()
            .clone();
        let first_hash = first.card_hash().unwrap();
        let stream = locals.config.eval_events_path.clone();
        let stream_bytes = std::fs::read(stream.as_ref().unwrap()).unwrap();
        let replacement_notice = next.begin(locals.refs(), BeginKind::PlainRequest).unwrap();
        assert_eq!(
            replacement_notice.as_deref(),
            Some(notice.as_str()),
            "a replacement card on the rotated stream keeps the notice"
        );
        next.restore(locals.refs(), RestoreTarget::Rollback)
            .unwrap();
        assert_eq!(locals.config.eval_events_path, stream);
        assert_eq!(
            std::fs::read(stream.as_ref().unwrap()).unwrap(),
            stream_bytes
        );
        assert!(matches!(
            locals.boundary_shell.state(),
            BoundaryState::AwaitingConfirmation { card_hash, .. } if *card_hash == first_hash
        ));
        next.restore(locals.refs(), RestoreTarget::Cancel).unwrap();
        assert!(matches!(
            locals.boundary_shell.state(),
            BoundaryState::FailureReady(_)
        ));
    }

    fn add_gate_one_card(locals: &mut Locals, request: &str) -> (ConfirmationIdentity, String) {
        let identity = locals
            .boundary_shell
            .begin_gate_one(
                proposal(),
                request,
                &locals.workspace,
                pins(),
                PackSelection::None,
            )
            .unwrap()
            .clone();
        let hash = identity.card_hash().unwrap();
        (identity, hash)
    }

    #[test]
    fn pack_and_directive_snapshots_are_taken_only_in_settled_states() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = tempfile::tempdir().unwrap();
        let mut locals = finished_locals(temp.path(), false);
        let mut next = NextRequest::new(Some(locals.old_events.clone()));
        next.begin(locals.refs(), BeginKind::PackStart).unwrap();
        assert!(next.rollback.is_some());
        assert!(next.cancel_return.is_none());
        assert!(!next.request_in_flight);
        assert!(next.control_return.is_some());
        next.restore(locals.refs(), RestoreTarget::Rollback)
            .unwrap();
        assert!(matches!(
            locals.boundary_shell.state(),
            BoundaryState::FailureReady(_)
        ));

        let failed_state = format!("{:?}", locals.boundary_shell.state());
        next.begin(locals.refs(), BeginKind::PlainRequest).unwrap();
        assert!(next.rollback.is_some());
        assert_ne!(
            locals.config.eval_events_path,
            Some(locals.old_events.clone())
        );
        next.begin(locals.refs(), BeginKind::PackStart).unwrap();
        assert!(next.rollback.is_some());
        next.begin(locals.refs(), BeginKind::DirectiveStart)
            .unwrap();
        assert!(
            next.rollback.is_some(),
            "a non-settled /pack or /directive keeps the previous snapshot"
        );
        next.restore(locals.refs(), RestoreTarget::Rollback)
            .unwrap();
        assert_eq!(format!("{:?}", locals.boundary_shell.state()), failed_state);
        assert_eq!(
            locals.config.eval_events_path,
            Some(locals.old_events.clone())
        );

        let mut next = NextRequest::new(Some(locals.old_events.clone()));
        next.begin(locals.refs(), BeginKind::DirectiveStart)
            .unwrap();
        assert!(next.rollback.is_some());
        assert!(next.control_return.is_some());
        next.restore(locals.refs(), RestoreTarget::Rollback)
            .unwrap();
        assert!(matches!(
            locals.boundary_shell.state(),
            BoundaryState::FailureReady(_)
        ));
    }

    #[test]
    fn take_rollback_of_a_replacement_request_restores_the_previous_awaiting_card() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = tempfile::tempdir().unwrap();
        let mut locals = finished_locals(temp.path(), false);
        let mut next = NextRequest::new(Some(locals.old_events.clone()));
        next.begin(locals.refs(), BeginKind::PlainRequest).unwrap();
        let (_first, first_hash) = add_gate_one_card(&mut locals, "first card");
        next.begin(locals.refs(), BeginKind::PlainRequest).unwrap();
        let outcome = next.take_rollback(locals.refs());
        assert!(outcome.restored);
        assert!(matches!(
            locals.boundary_shell.state(),
            BoundaryState::AwaitingConfirmation { card_hash, .. } if *card_hash == first_hash
        ));
        locals.boundary_shell.confirm(&first_hash).unwrap();
        assert!(matches!(
            locals.boundary_shell.state(),
            BoundaryState::Confirmed(_)
        ));
    }

    #[test]
    fn settle_returns_to_the_settled_state_before_the_request_never_a_waiting_card() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = tempfile::tempdir().unwrap();
        let mut locals = finished_locals(temp.path(), false);
        let mut next = NextRequest::new(Some(locals.old_events.clone()));
        next.begin(locals.refs(), BeginKind::PlainRequest).unwrap();
        add_gate_one_card(&mut locals, "first card");
        assert!(matches!(
            locals.boundary_shell.state(),
            BoundaryState::AwaitingConfirmation { .. }
        ));
        next.begin(locals.refs(), BeginKind::PlainRequest).unwrap();
        let (_second, second_hash) = add_gate_one_card(&mut locals, "second card");
        locals.boundary_shell.confirm(&second_hash).unwrap();
        assert!(matches!(
            locals.boundary_shell.state(),
            BoundaryState::Confirmed(_)
        ));
        let outcome = next.settle(locals.refs());
        assert!(outcome.restored, "{:?}", outcome.error);
        assert!(matches!(
            locals.boundary_shell.state(),
            BoundaryState::FailureReady(_)
        ));
        assert_eq!(
            locals.config.eval_events_path,
            Some(locals.old_events.clone())
        );
        assert!(next.begin(locals.refs(), BeginKind::PlainRequest).is_ok());
    }

    #[test]
    fn settle_and_rollback_with_missing_snapshot_do_nothing() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = tempfile::tempdir().unwrap();
        let mut locals = finished_locals(temp.path(), false);
        let mut next = NextRequest::new(None);
        let outcome = next.settle(locals.refs());
        assert!(!outcome.restored);
        assert!(outcome.error.is_none());
        assert!(matches!(
            locals.boundary_shell.state(),
            BoundaryState::FailureReady(_)
        ));
        let outcome = next.take_rollback(locals.refs());
        assert!(!outcome.restored);
        assert!(outcome.error.is_none());
    }

    #[test]
    fn settle_reports_the_rollback_error_when_clients_cannot_rebuild() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = tempfile::tempdir().unwrap();
        let mut locals = finished_locals(temp.path(), false);
        let mut next = NextRequest::new(Some(locals.old_events.clone()));
        next.begin(locals.refs(), BeginKind::PlainRequest).unwrap();
        add_gate_one_card(&mut locals, "second card");
        locals.config.provider = crate::config::Provider::LmStudio;
        locals.config.model = "changed-model".to_string();
        locals.config.lm_studio_host = "://not a url".to_string();
        let outcome = next.settle(locals.refs());
        assert!(!outcome.restored);
        assert!(
            outcome
                .error
                .as_deref()
                .is_some_and(|error| error.contains("could not rebuild provider clients")),
            "{:?}",
            outcome.error
        );
    }

    #[test]
    fn missing_confirmation_record_keeps_dispatch_closure_uncalled_and_settles() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = tempfile::tempdir().unwrap();
        let mut locals = finished_locals(temp.path(), false);
        let mut next = NextRequest::new(Some(locals.old_events.clone()));
        next.begin(locals.refs(), BeginKind::PlainRequest).unwrap();
        let (_identity, hash) = add_gate_one_card(&mut locals, "second card");
        locals.boundary_shell.confirm(&hash).unwrap();
        let record = match locals.boundary_shell.state() {
            BoundaryState::Confirmed(confirmed) => confirmed.record_path().to_path_buf(),
            state => panic!("unexpected state: {state:?}"),
        };
        std::fs::remove_file(&record).unwrap();
        let mut run_started = false;
        let result = locals.boundary_shell.dispatch(|_| {
            run_started = true;
            Ok("must not run".to_string())
        });
        assert!(result.is_err());
        assert!(!run_started, "the closure must not be called");
        let reason = crate::tui::repl::keep_open::result_error_text(&result);
        let outcome = next.settle(locals.refs());
        let notice = crate::tui::repl::keep_open::dispatch_not_started_notice(
            crate::tui::boundary_shell::locale::GateOneLocale::En,
            &reason,
            &outcome,
        );
        assert!(notice.contains("the run was not started"), "{notice}");
        assert!(!notice.contains("already started"), "{notice}");
        assert!(outcome.restored, "{:?}", outcome.error);
        assert!(matches!(
            locals.boundary_shell.state(),
            BoundaryState::FailureReady(_)
        ));
        assert!(next.begin(locals.refs(), BeginKind::PlainRequest).is_ok());
    }

    #[test]
    fn missing_continuation_plan_keeps_dispatch_directive_closure_uncalled_and_settles() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = tempfile::tempdir().unwrap();
        let mut locals = finished_locals(temp.path(), false);
        let mut next = NextRequest::new(Some(locals.old_events.clone()));
        next.begin(locals.refs(), BeginKind::DirectiveStart)
            .unwrap();
        let directive = locals
            .boundary_shell
            .begin_directive("repair the report", "run-1", 1)
            .unwrap()
            .clone();
        locals
            .boundary_shell
            .confirm_directive(directive.hash())
            .unwrap();
        let continuation = crate::tui::boundary_shell::directive::DirectiveContinuation {
            plan_path: locals.workspace.join("missing-continuation-plan.yaml"),
            plan_workspace_path: ".commandagent/plans/missing-continuation-plan.yaml".to_string(),
            target_run_id: directive.artifact().target_run_id.clone(),
            directive_round: directive.artifact().round,
            directive_hash: directive.hash().to_string(),
            regression_freeze: None,
        };
        let mut ran = false;
        let result = locals.boundary_shell.dispatch_directive(&continuation, || {
            ran = true;
            Ok("must not run".to_string())
        });
        assert!(result.is_err());
        assert!(!ran, "the closure must not be called");
        let outcome = next.settle(locals.refs());
        assert!(outcome.restored, "{:?}", outcome.error);
        assert!(matches!(
            locals.boundary_shell.state(),
            BoundaryState::FailureReady(_)
        ));
        assert!(next.begin(locals.refs(), BeginKind::PlainRequest).is_ok());
    }

    #[test]
    fn unwritable_start_event_keeps_dispatch_directive_closure_uncalled_and_settles() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = tempfile::tempdir().unwrap();
        let mut locals = finished_locals(temp.path(), false);
        let mut next = NextRequest::new(Some(locals.old_events.clone()));
        next.begin(locals.refs(), BeginKind::DirectiveStart)
            .unwrap();
        let directive = locals
            .boundary_shell
            .begin_directive("repair the report", "run-1", 1)
            .unwrap()
            .clone();
        locals
            .boundary_shell
            .confirm_directive(directive.hash())
            .unwrap();
        let plan_path = locals.workspace.join("continuation-plan.yaml");
        std::fs::write(&plan_path, "goal: continuation\n").unwrap();
        let continuation = crate::tui::boundary_shell::directive::DirectiveContinuation {
            plan_path,
            plan_workspace_path: "continuation-plan.yaml".to_string(),
            target_run_id: directive.artifact().target_run_id.clone(),
            directive_round: directive.artifact().round,
            directive_hash: directive.hash().to_string(),
            regression_freeze: None,
        };
        std::fs::remove_file(&locals.old_events).unwrap();
        std::fs::create_dir_all(&locals.old_events).unwrap();
        let mut ran = false;
        let result = locals.boundary_shell.dispatch_directive(&continuation, || {
            ran = true;
            Ok("must not run".to_string())
        });
        assert!(result.is_err());
        assert!(!ran, "the closure must not be called");
        let outcome = next.settle(locals.refs());
        assert!(outcome.restored, "{:?}", outcome.error);
        assert!(matches!(
            locals.boundary_shell.state(),
            BoundaryState::FailureReady(_)
        ));
        assert!(next.begin(locals.refs(), BeginKind::PlainRequest).is_ok());
    }

    #[test]
    fn discard_after_post_dispatch_failure_keeps_this_runs_settled_state() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let temp = tempfile::tempdir().unwrap();
        let mut locals = finished_locals(temp.path(), false);
        let old_state = format!("{:?}", locals.boundary_shell.state());
        let mut next = NextRequest::new(Some(locals.old_events.clone()));
        next.begin(locals.refs(), BeginKind::PlainRequest).unwrap();
        let (identity, hash) = add_gate_one_card(&mut locals, "second run");
        locals.boundary_shell.confirm(&hash).unwrap();
        locals
            .boundary_shell
            .dispatch(|_| Ok("failed".to_string()))
            .unwrap();
        locals
            .boundary_shell
            .present_terminal(
                "# sheet\n\n## 5. Stop reason\nfailed".to_string(),
                false,
                Some("failed".to_string()),
            )
            .unwrap();
        let run_events = locals.config.eval_events_path.clone().unwrap();
        assert_ne!(run_events, locals.old_events);
        locals.active_identity = Some(identity);
        let new_state = format!("{:?}", locals.boundary_shell.state());
        assert_ne!(new_state, old_state);
        next.discard();
        assert!(
            locals.active_identity.is_some(),
            "/pack and /directive still see the failed confirmed run"
        );
        next.begin(locals.refs(), BeginKind::PlainRequest).unwrap();
        add_gate_one_card(&mut locals, "third run");
        next.restore(locals.refs(), RestoreTarget::Cancel).unwrap();
        assert_eq!(format!("{:?}", locals.boundary_shell.state()), new_state);
        assert_eq!(locals.config.eval_events_path, Some(run_events));
    }
}
