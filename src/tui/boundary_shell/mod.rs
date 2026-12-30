pub mod acceptance;
pub mod ambiguity;
pub mod band_catalog;
pub mod compact_presentation;
pub mod confirmation;
pub mod directive;
pub mod directive_regression;
pub mod directive_session;
pub mod family_catalog;
pub mod gate_one_route;
pub mod generic_route;
pub mod interactive_confirm;
pub mod locale;
pub mod next_request;
pub mod pack_catalog;
pub mod pin_check;
pub mod presentation;
pub mod recovery_run;
pub mod restore;
pub mod route;
pub mod route_refusal;
pub mod sheet;
pub mod transcript;
pub mod unmeasured_route;

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde_json::json;

use crate::planner::pack::catalog::PackLocator;
use crate::planner::required_checks::ContractRequirement;

use self::acceptance::{NextAction, TerminalPresentation};
use self::ambiguity::RouteProposal;
use self::confirmation::{ConfirmationIdentity, ConfirmedDispatch, ExecutionPins, PackSelection};
use self::directive::{ConfirmedDirective, DirectiveContinuation, PersistedDirective};

#[derive(Debug, Clone, Copy)]
pub struct GateOneOptions<'a> {
    pub locator: Option<&'a PackLocator>,
    pub recovery_plan_auto_runs: u8,
}

#[derive(Debug, Clone)]
pub struct GateOneContractContext {
    pub requirement: ContractRequirement,
    pub goal: String,
}

/// Declaration fields carried alongside `GateOneOptions`; kept separate so
/// existing out-of-scope GUI `GateOneOptions` literals stay unchanged.
#[derive(Debug, Clone)]
pub struct GateOneDeclarationOptions<'a> {
    pub options: GateOneOptions<'a>,
    pub declared_verify: Vec<String>,
    pub profile_inference_suppressed: String,
    pub contract_context: Option<GateOneContractContext>,
}

impl<'a> GateOneDeclarationOptions<'a> {
    pub fn new(
        options: GateOneOptions<'a>,
        declared_verify: Vec<String>,
        profile_inference_suppressed: String,
    ) -> Self {
        Self {
            options,
            declared_verify,
            profile_inference_suppressed,
            contract_context: None,
        }
    }

    pub fn with_contract_context(
        mut self,
        requirement: ContractRequirement,
        goal: impl Into<String>,
    ) -> Self {
        self.contract_context = Some(GateOneContractContext {
            requirement,
            goal: goal.into(),
        });
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundaryState {
    Collecting,
    AwaitingConfirmation {
        identity: ConfirmationIdentity,
        card_hash: String,
    },
    Confirmed(ConfirmedDispatch),
    Running {
        card_hash: String,
    },
    AcceptanceReady(TerminalPresentation),
    FailureReady(TerminalPresentation),
    UnmeasuredComplete(TerminalPresentation),
    AwaitingDirectiveConfirmation {
        directive: PersistedDirective,
        card_hash: String,
    },
    DirectiveConfirmed {
        confirmed: ConfirmedDirective,
        card_hash: String,
    },
    DirectiveRunning {
        card_hash: String,
        directive_hash: String,
        directive_round: u32,
        target_run_id: String,
    },
    NeedsGateOne(NextAction),
    Closed,
}

#[derive(Clone)]
pub struct BoundaryShell {
    state: BoundaryState,
    confirmation_root: PathBuf,
    directive_root: PathBuf,
    directive_confirmation_root: PathBuf,
    directive_run_metadata_root: PathBuf,
    directive_session_root: PathBuf,
    regression_freeze_root: PathBuf,
    audit_events_path: Option<PathBuf>,
    workspace_root: Option<PathBuf>,
    active_profile: Option<String>,
    confirmed_declared_verify: Vec<String>,
}

impl BoundaryShell {
    pub fn new(confirmation_root: PathBuf, audit_events_path: Option<PathBuf>) -> Self {
        let state_root = confirmation_root
            .parent()
            .unwrap_or(&confirmation_root)
            .to_path_buf();
        Self {
            state: BoundaryState::Collecting,
            confirmation_root,
            directive_root: state_root.join("boundary-directives"),
            directive_confirmation_root: state_root.join("boundary-directive-confirmations"),
            directive_run_metadata_root: state_root.join("boundary-directive-runs"),
            directive_session_root: state_root.join("boundary-sessions"),
            regression_freeze_root: state_root.join("boundary-regression-freezes"),
            audit_events_path,
            workspace_root: None,
            active_profile: None,
            confirmed_declared_verify: Vec::new(),
        }
    }

    pub fn with_workspace_root(mut self, workspace_root: PathBuf) -> Self {
        self.workspace_root = Some(workspace_root);
        self
    }

    pub fn state(&self) -> &BoundaryState {
        &self.state
    }

    pub fn restore_latest_terminal(&mut self) -> anyhow::Result<Option<ConfirmationIdentity>> {
        if !matches!(self.state, BoundaryState::Collecting) {
            bail!("boundary terminal restoration requires the collecting state");
        }
        let Some(confirmed) = confirmation::load_latest_confirmation(&self.confirmation_root)?
        else {
            return Ok(None);
        };
        let events_path = self
            .audit_events_path
            .as_deref()
            .context("persisted boundary session requires an event stream")?;
        let follow_up = directive::follow_up_scope::project_follow_up_from_path(Some(events_path));
        if follow_up.as_ref().is_some_and(|projection| {
            matches!(
                projection.state,
                directive::follow_up_scope::FollowUpVerdictState::Running
                    | directive::follow_up_scope::FollowUpVerdictState::Pending
            )
        }) {
            return Ok(None);
        }
        let event = crate::eval_events::latest_tui_command_stop_event(Some(events_path))
            .context("persisted boundary session has no terminal evidence")?;
        let command_succeeded = match follow_up.as_ref() {
            Some(projection) => {
                matches!(
                    projection.state,
                    directive::follow_up_scope::FollowUpVerdictState::Passed
                )
            }
            None => event.get("ok").and_then(serde_json::Value::as_bool) == Some(true),
        };
        let (generated, unmeasured_complete) = sheet::generate_or_failed_fallback(
            confirmed.identity(),
            Some(events_path),
            command_succeeded,
            matches!(
                follow_up.as_ref().map(|projection| projection.state),
                Some(directive::follow_up_scope::FollowUpVerdictState::Failed)
            ),
        )?;
        let mut terminal = TerminalPresentation::new(
            confirmed.card_hash().to_string(),
            generated.markdown,
            generated.full,
            generated.section5,
        )?;
        terminal.unmeasured_complete = unmeasured_complete;
        let identity = confirmed.identity().clone();
        self.active_profile = Some(identity.profile.clone());
        self.confirmed_declared_verify = identity.declared_verify.clone();
        self.state = if terminal.full {
            BoundaryState::AcceptanceReady(terminal)
        } else if terminal.unmeasured_complete {
            BoundaryState::UnmeasuredComplete(terminal)
        } else {
            BoundaryState::FailureReady(terminal)
        };
        Ok(Some(identity))
    }

    pub fn next_directive_round(&self, target_run_id: &str) -> anyhow::Result<u32> {
        directive_session::next_round(
            &self.directive_session_root,
            &self.directive_root,
            target_run_id,
        )
    }

    pub fn begin_gate_one(
        &mut self,
        proposal: RouteProposal,
        request: impl Into<String>,
        workspace: &Path,
        pins: ExecutionPins,
        pack: PackSelection,
    ) -> anyhow::Result<&ConfirmationIdentity> {
        self.begin_gate_one_inner(
            proposal,
            request.into(),
            workspace,
            pins,
            pack,
            GateOneDeclarationOptions::new(
                GateOneOptions {
                    locator: None,
                    recovery_plan_auto_runs: 0,
                },
                Vec::new(),
                String::new(),
            ),
        )
    }

    pub fn begin_gate_one_with_locator(
        &mut self,
        proposal: RouteProposal,
        request: impl Into<String>,
        workspace: &Path,
        pins: ExecutionPins,
        pack: PackSelection,
        locator: &PackLocator,
    ) -> anyhow::Result<&ConfirmationIdentity> {
        self.begin_gate_one_inner(
            proposal,
            request.into(),
            workspace,
            pins,
            pack,
            GateOneDeclarationOptions::new(
                GateOneOptions {
                    locator: Some(locator),
                    recovery_plan_auto_runs: 0,
                },
                Vec::new(),
                String::new(),
            ),
        )
    }

    pub fn begin_gate_one_with_recovery(
        &mut self,
        proposal: RouteProposal,
        request: impl Into<String>,
        workspace: &Path,
        pins: ExecutionPins,
        pack: PackSelection,
        recovery_plan_auto_runs: u8,
    ) -> anyhow::Result<&ConfirmationIdentity> {
        self.begin_gate_one_inner(
            proposal,
            request.into(),
            workspace,
            pins,
            pack,
            GateOneDeclarationOptions::new(
                GateOneOptions {
                    locator: None,
                    recovery_plan_auto_runs,
                },
                Vec::new(),
                String::new(),
            ),
        )
    }

    pub fn begin_gate_one_with_locator_and_recovery(
        &mut self,
        proposal: RouteProposal,
        request: impl Into<String>,
        workspace: &Path,
        pins: ExecutionPins,
        pack: PackSelection,
        options: GateOneOptions<'_>,
    ) -> anyhow::Result<&ConfirmationIdentity> {
        self.begin_gate_one_inner(
            proposal,
            request.into(),
            workspace,
            pins,
            pack,
            GateOneDeclarationOptions::new(options, Vec::new(), String::new()),
        )
    }

    pub fn begin_gate_one_with_locator_and_recovery_and_declaration(
        &mut self,
        proposal: RouteProposal,
        request: impl Into<String>,
        workspace: &Path,
        pins: ExecutionPins,
        pack: PackSelection,
        options: GateOneDeclarationOptions<'_>,
    ) -> anyhow::Result<&ConfirmationIdentity> {
        self.begin_gate_one_inner(proposal, request.into(), workspace, pins, pack, options)
    }

    fn begin_gate_one_inner(
        &mut self,
        proposal: RouteProposal,
        request: String,
        workspace: &Path,
        pins: ExecutionPins,
        pack: PackSelection,
        declaration_options: GateOneDeclarationOptions<'_>,
    ) -> anyhow::Result<&ConfirmationIdentity> {
        let GateOneDeclarationOptions {
            options,
            declared_verify,
            profile_inference_suppressed,
            contract_context,
        } = declaration_options;
        if let Some(refusal) = next_request::shared_gate_one_refusal(&self.state) {
            return Err(anyhow::Error::new(refusal));
        }
        let selected = proposal
            .selected
            .ok_or_else(|| anyhow::Error::new(next_request::GateOneStartRefusal::TypedUnknown))?;
        let generic = generic_route::is_generic_candidate(&selected);
        let mut identity = if let Some(profile) =
            crate::planner::extension_profiles::find(selected.profile.as_str())
        {
            if let Some(locator) = options.locator {
                ConfirmationIdentity::new_draft_with_locator(
                    request, workspace, &selected, pins, pack, profile, locator,
                )?
            } else {
                ConfirmationIdentity::new_draft(request, workspace, &selected, pins, pack, profile)?
            }
        } else {
            let band = selected
                .band()
                .or_else(|| unmeasured_route::band_for(&selected))
                .context("registered route is missing a capability band")?;
            if let Some(locator) = options.locator {
                ConfirmationIdentity::new_with_locator(
                    request, workspace, &selected, band, pins, pack, locator,
                )?
            } else {
                ConfirmationIdentity::new(request, workspace, &selected, band, pins, pack)?
            }
        };
        identity.recovery_plan_auto_runs = options.recovery_plan_auto_runs;
        identity.declared_verify = declared_verify;
        identity.profile_inference_suppressed = profile_inference_suppressed;
        identity.apply_card_contract_context(contract_context.as_ref());
        if !identity.declared_verify.is_empty() {
            identity.full_meaning = generic_route::DECLARED_FULL_MEANING.to_string();
        }
        if generic {
            if !matches!(&identity.pack, PackSelection::None) {
                bail!("generic unmeasured route requires no pack selection");
            }
            identity.contract_checks =
                vec![generic_route::GENERIC_EXECUTION_HONESTY_CHECK.to_string()];
        }
        self.active_profile = Some(identity.profile.clone());
        let card_hash = identity.card_hash()?;
        let (classifier_parse_reason, classifier_length_retry) =
            ambiguity::strip_length_retry_flag(&proposal.classifier.parse_reason);
        let mut route_proposed = json!({
            "event": "route_proposed",
            "profile": identity.profile,
            "intent": identity.intent,
            "task_family": identity.task_family,
            "card_hash": card_hash,
            "confirmation_required": true,
            "classifier_used": proposal.classifier.used,
            "classifier_parse_reason": classifier_parse_reason,
        });
        if classifier_length_retry {
            route_proposed["classifier_length_retry"] = json!(true);
        }
        if !identity.declared_verify.is_empty() {
            route_proposed["declared_verify_commands"] = json!(identity.declared_verify);
        }
        if !identity.profile_inference_suppressed.is_empty() {
            route_proposed["profile_inference_suppressed"] =
                json!(identity.profile_inference_suppressed);
        }
        crate::eval_events::emit(self.audit_events_path.as_deref(), route_proposed);
        self.state = BoundaryState::AwaitingConfirmation {
            identity,
            card_hash,
        };
        match &self.state {
            BoundaryState::AwaitingConfirmation { identity, .. } => Ok(identity),
            _ => unreachable!(),
        }
    }

    pub fn begin_pack_change(
        &mut self,
        previous: &ConfirmationIdentity,
        pack: PackSelection,
    ) -> anyhow::Result<&ConfirmationIdentity> {
        self.begin_pack_change_inner(previous, pack, None)
    }

    /// [`Self::begin_pack_change`] for a REPL or GUI that reads packs from more
    /// than the admitted catalog: the selection is validated against the exact
    /// bytes the same locator sees, not only against the admitted tuple.
    pub fn begin_pack_change_with_locator(
        &mut self,
        previous: &ConfirmationIdentity,
        pack: PackSelection,
        locator: &PackLocator,
    ) -> anyhow::Result<&ConfirmationIdentity> {
        self.begin_pack_change_inner(previous, pack, Some(locator))
    }

    fn begin_pack_change_inner(
        &mut self,
        previous: &ConfirmationIdentity,
        pack: PackSelection,
        locator: Option<&PackLocator>,
    ) -> anyhow::Result<&ConfirmationIdentity> {
        if self
            .active_profile
            .as_deref()
            .is_some_and(generic_route::is_generic_profile)
        {
            bail!("{}", generic_route::GENERIC_SHELL_PACK_MESSAGE);
        }
        if !matches!(self.state, BoundaryState::FailureReady(_)) {
            bail!("pack changes are available only at Gate 4");
        }
        match locator {
            Some(locator) => pack_catalog::validate_selection_with_locator(
                &previous.profile,
                &previous.intent,
                &pack,
                locator,
            )?,
            None => pack_catalog::validate_selection(&previous.profile, &previous.intent, &pack)?,
        }
        self.select_next_action(NextAction::PackChange)?;
        let mut identity = previous.clone();
        identity.pack = pack;
        let card_hash = identity.card_hash()?;
        crate::eval_events::emit(
            self.audit_events_path.as_deref(),
            json!({
                "event": "route_proposed",
                "profile": identity.profile,
                "intent": identity.intent,
                "task_family": identity.task_family,
                "card_hash": card_hash,
                "confirmation_required": true,
                "classifier_used": false,
                "classifier_parse_reason": "gate_4_pack_change",
            }),
        );
        self.state = BoundaryState::AwaitingConfirmation {
            identity,
            card_hash,
        };
        match &self.state {
            BoundaryState::AwaitingConfirmation { identity, .. } => Ok(identity),
            _ => unreachable!(),
        }
    }

    pub fn confirm(&mut self, card_hash: &str) -> anyhow::Result<&ConfirmedDispatch> {
        self.confirm_with_validation(card_hash, |_| Ok(()))
    }

    /// [`Self::confirm`], after revalidating the exact pack the card froze.
    /// `revalidate` runs before any confirmation record, `route_confirmed`
    /// event, or state change exists, so a pack that changed or moved since the
    /// card was shown is refused with its reason and nothing is recorded; the
    /// caller can show it and keep reading input (Issue #1057).
    pub fn confirm_with_validation(
        &mut self,
        card_hash: &str,
        revalidate: impl FnOnce(&ConfirmationIdentity) -> anyhow::Result<()>,
    ) -> anyhow::Result<&ConfirmedDispatch> {
        let BoundaryState::AwaitingConfirmation {
            identity,
            card_hash: expected_hash,
        } = &self.state
        else {
            bail!("no Gate 1 proposal is awaiting confirmation");
        };
        if card_hash != expected_hash {
            bail!("confirmation card identity changed; render Gate 1 again");
        }
        revalidate(identity)?;
        let declared_verify = identity.declared_verify.clone();
        let confirmed =
            confirmation::persist_confirmation(&self.confirmation_root, identity, expected_hash)?;
        crate::eval_events::emit(
            self.audit_events_path.as_deref(),
            json!({
                "event": "route_confirmed",
                "profile": identity.profile,
                "intent": identity.intent,
                "task_family": identity.task_family,
                "card_hash": expected_hash,
                "confirmation_record": confirmed.record_path(),
            }),
        );
        self.confirmed_declared_verify = declared_verify;
        self.state = BoundaryState::Confirmed(confirmed);
        match &self.state {
            BoundaryState::Confirmed(confirmed) => Ok(confirmed),
            _ => unreachable!(),
        }
    }

    pub fn cancel_pending_confirmation(&mut self) -> anyhow::Result<()> {
        if !matches!(self.state, BoundaryState::AwaitingConfirmation { .. }) {
            bail!("no Gate 1 proposal is awaiting confirmation");
        }
        self.state = BoundaryState::Collecting;
        Ok(())
    }

    pub fn dispatch(
        &mut self,
        run: impl FnOnce(&ConfirmationIdentity) -> anyhow::Result<String>,
    ) -> anyhow::Result<String> {
        let BoundaryState::Confirmed(confirmed) = &self.state else {
            bail!("dispatch denied: persisted Gate 1 confirmation is required");
        };
        confirmed.validate()?;
        let identity = confirmed.identity().clone();
        let card_hash = confirmed.card_hash().to_string();
        self.state = BoundaryState::Running { card_hash };
        run(&identity)
    }

    pub fn present_terminal(
        &mut self,
        acceptance_sheet: String,
        full: bool,
        section5: Option<String>,
    ) -> anyhow::Result<&TerminalPresentation> {
        let unmeasured_complete = self.derive_unmeasured_complete(full);
        self.present_terminal_with_unmeasured_complete(
            acceptance_sheet,
            full,
            section5,
            unmeasured_complete,
        )
    }

    pub fn present_terminal_with_unmeasured_complete(
        &mut self,
        acceptance_sheet: String,
        full: bool,
        section5: Option<String>,
        unmeasured_complete: bool,
    ) -> anyhow::Result<&TerminalPresentation> {
        let card_hash = match &self.state {
            BoundaryState::Running { card_hash }
            | BoundaryState::DirectiveRunning { card_hash, .. } => card_hash,
            _ => bail!("a terminal sheet can be presented only after confirmed dispatch"),
        };
        let generic_profile = self
            .active_profile
            .as_deref()
            .is_some_and(generic_route::is_generic_profile);
        let declared_full = !self.confirmed_declared_verify.is_empty()
            && self
                .audit_events_path
                .as_deref()
                .and_then(|path| crate::eval_events::latest_tui_command_stop_event(Some(path)))
                .is_some_and(|event| {
                    generic_route::declared_full_authorized_commands(
                        &self.confirmed_declared_verify,
                        &event,
                        self.audit_events_path.as_deref(),
                    )
                });
        if full && generic_profile && !declared_full {
            bail!("a generic run cannot be presented as a full acceptance");
        }
        let mut presentation =
            TerminalPresentation::new(card_hash.clone(), acceptance_sheet, full, section5)?;
        presentation.unmeasured_complete = unmeasured_complete && !full && generic_profile;
        self.state = if full {
            BoundaryState::AcceptanceReady(presentation)
        } else if presentation.unmeasured_complete {
            BoundaryState::UnmeasuredComplete(presentation)
        } else {
            BoundaryState::FailureReady(presentation)
        };
        match &self.state {
            BoundaryState::AcceptanceReady(presentation)
            | BoundaryState::FailureReady(presentation)
            | BoundaryState::UnmeasuredComplete(presentation) => Ok(presentation),
            _ => unreachable!(),
        }
    }

    fn derive_unmeasured_complete(&self, full: bool) -> bool {
        if full
            || !self
                .active_profile
                .as_deref()
                .is_some_and(generic_route::is_generic_profile)
        {
            return false;
        }
        let Some(events_path) = self.audit_events_path.as_deref() else {
            return false;
        };
        let Some(event) = crate::eval_events::latest_tui_command_stop_event(Some(events_path))
        else {
            return false;
        };
        generic_route::unmeasured_complete(true, true, full, &event)
    }

    fn continuing_follow_up(
        &self,
        target_run_id: &str,
    ) -> Option<directive::follow_up_scope::FollowUpProjection> {
        let events_path = self.audit_events_path.as_deref()?;
        let events = directive::follow_up_scope::read_follow_up_events(events_path).ok()?;
        directive::follow_up_scope::unresolved_follow_up(&events)
            .filter(|projection| projection.directive_target_run_id == target_run_id)
    }

    fn gate_four_recovery_available(&self) -> bool {
        let Some(events_path) = self.audit_events_path.as_deref() else {
            return false;
        };
        directive::gate_four_recovery_available(events_path, self.workspace_root.as_deref())
    }

    pub fn directive_gate(&self, target_run_id: &str) -> anyhow::Result<&'static str> {
        if self
            .active_profile
            .as_deref()
            .is_some_and(generic_route::is_generic_profile)
        {
            bail!("{}", generic_route::GENERIC_DIRECTIVE_SHELL_MESSAGE);
        }
        match &self.state {
            BoundaryState::FailureReady(_) => {
                if self.continuing_follow_up(target_run_id).is_some()
                    && !self.gate_four_recovery_available()
                {
                    Ok("gate_3")
                } else {
                    Ok("gate_4")
                }
            }
            BoundaryState::AcceptanceReady(_) => Ok("gate_3"),
            BoundaryState::UnmeasuredComplete(_) => {
                bail!("{}", generic_route::GENERIC_DIRECTIVE_SHELL_MESSAGE)
            }
            _ => bail!("human directives are available only at Gate 3 or Gate 4"),
        }
    }

    pub fn begin_directive(
        &mut self,
        raw: &str,
        target_run_id: &str,
        round: u32,
    ) -> anyhow::Result<&PersistedDirective> {
        self.begin_directive_with_selection(raw, target_run_id, round, None)
    }

    pub fn begin_directive_with_selection(
        &mut self,
        raw: &str,
        target_run_id: &str,
        round: u32,
        selection: Option<directive::follow_up_scope::FollowUpScope>,
    ) -> anyhow::Result<&PersistedDirective> {
        let issued_gate = self.directive_gate(target_run_id)?;
        let card_hash = match &self.state {
            BoundaryState::AcceptanceReady(terminal) | BoundaryState::FailureReady(terminal) => {
                terminal.card_hash.clone()
            }
            _ => unreachable!(),
        };
        let directive = if issued_gate == "gate_4" {
            // v0 compatibility boundary: preserve the exact Gate 4 artifact bytes.
            directive::persist(
                &self.directive_root,
                raw,
                target_run_id,
                round,
                self.audit_events_path.as_deref(),
                self.workspace_root.as_deref(),
            )?
        } else {
            let selection =
                selection.unwrap_or_else(directive::follow_up_scope::FollowUpScope::any_file);
            directive::persist_for_gate_with_selection(
                &self.directive_root,
                raw,
                target_run_id,
                round,
                issued_gate,
                Some(&selection),
                directive::DirectiveWriteContext {
                    events_path: self.audit_events_path.as_deref(),
                    workspace_root: self.workspace_root.as_deref(),
                },
            )?
        };
        directive_session::record_directive(
            &self.directive_session_root,
            &self.directive_root,
            &directive,
        )?;
        let mut proposed_event = json!({
            "event": "human_directive_proposed",
            "directive_hash": directive.hash(),
            "directive_round": directive.artifact().round,
            "directive_target_run_id": directive.artifact().target_run_id,
            "issued_gate": directive.artifact().issued_gate,
            "confirmation_required": true,
        });
        if issued_gate == "gate_3"
            && let Some(scope) = directive.artifact().follow_up_scope.as_ref()
        {
            proposed_event["proposal_version"] = json!(2);
            proposed_event["permission"] = json!(scope.permission.as_str());
            proposed_event["targets"] = json!(scope.targets);
        }
        crate::eval_events::emit(self.audit_events_path.as_deref(), proposed_event);
        self.state = BoundaryState::AwaitingDirectiveConfirmation {
            directive,
            card_hash,
        };
        match &self.state {
            BoundaryState::AwaitingDirectiveConfirmation { directive, .. } => Ok(directive),
            _ => unreachable!(),
        }
    }

    pub fn restore_directive_proposal(
        &mut self,
        directive_hash: &str,
    ) -> anyhow::Result<&PersistedDirective> {
        if self
            .active_profile
            .as_deref()
            .is_some_and(generic_route::is_generic_profile)
        {
            bail!("{}", generic_route::GENERIC_DIRECTIVE_SHELL_MESSAGE);
        }
        if !matches!(
            self.state,
            BoundaryState::AcceptanceReady(_) | BoundaryState::FailureReady(_)
        ) {
            bail!("directive restoration requires Gate 3 or Gate 4");
        }
        let directive = directive::load(&self.directive_root, directive_hash)?;
        let issued_gate = self.directive_gate(&directive.artifact().target_run_id)?;
        if directive.artifact().issued_gate != issued_gate {
            bail!("persisted directive gate differs from the current terminal gate");
        }
        let card_hash = match &self.state {
            BoundaryState::AcceptanceReady(terminal) | BoundaryState::FailureReady(terminal) => {
                terminal.card_hash.clone()
            }
            _ => unreachable!(),
        };
        self.state = BoundaryState::AwaitingDirectiveConfirmation {
            directive,
            card_hash,
        };
        match &self.state {
            BoundaryState::AwaitingDirectiveConfirmation { directive, .. } => Ok(directive),
            _ => unreachable!(),
        }
    }

    fn load_carried_freeze(
        &self,
        previous: &directive::follow_up_scope::FollowUpProjection,
        target_run_id: &str,
    ) -> anyhow::Result<directive_regression::PersistedRegressionFreeze> {
        let metadata = directive::load_run_metadata(
            &self.directive_run_metadata_root,
            &previous.directive_hash,
        )?
        .context("continuing follow-up has no previous run metadata")?;
        if metadata.target_run_id != target_run_id {
            bail!("continuing follow-up previous metadata targets a different lineage");
        }
        let freeze_hash = metadata
            .regression_freeze_hash
            .context("continuing follow-up has no pinned checks from the last confirmed success")?;
        let freeze = directive_regression::load_freeze(&self.regression_freeze_root, &freeze_hash)?;
        freeze.validate()?;
        if freeze.artifact().target_run_id != target_run_id {
            bail!("continuing follow-up pinned checks target a different lineage");
        }
        Ok(freeze)
    }

    pub fn prepare_confirmed_continuation(
        &self,
        workspace: &Path,
        events_path: &Path,
        identity: &ConfirmationIdentity,
        directive: &PersistedDirective,
    ) -> anyhow::Result<DirectiveContinuation> {
        match directive.artifact().issued_gate.as_str() {
            "gate_4" => directive::prepare_continuation(workspace, events_path, directive),
            "gate_3" => {
                let state_root =
                    directive::follow_up_scope::state_root_from_directive_path(directive.path())?;
                let events = directive::follow_up_scope::read_follow_up_events(events_path)?;
                let continuing =
                    directive::follow_up_scope::continuing_follow_up(&events).filter(|previous| {
                        previous.directive_target_run_id == directive.artifact().target_run_id
                    });
                let freeze = if let Some(previous) = continuing {
                    let freeze =
                        self.load_carried_freeze(&previous, &directive.artifact().target_run_id)?;
                    let previous_baseline = directive::follow_up_scope::load_baseline(
                        &state_root,
                        &previous.directive_hash,
                    )?;
                    let scope = directive
                        .artifact()
                        .follow_up_scope
                        .clone()
                        .unwrap_or_else(directive::follow_up_scope::FollowUpScope::any_file);
                    directive::follow_up_scope::carry_baseline(
                        workspace,
                        &state_root,
                        &previous_baseline,
                        directive.hash(),
                        directive.artifact().round,
                        &directive.artifact().target_run_id,
                        scope,
                    )?;
                    freeze
                } else {
                    directive_regression::freeze_from_full_with_workspace_request(
                        &self.regression_freeze_root,
                        directive_regression::RegressionFreezeSource {
                            workspace,
                            events_path,
                            target_run_id: &directive.artifact().target_run_id,
                            profile: &identity.profile,
                            intent: &identity.intent,
                            request: &identity.request,
                            check_ids: &identity.contract_checks,
                        },
                    )?
                };
                let last = if directive.artifact().round >= 2 {
                    directive_session::record_last_executed_result(
                        &self.directive_session_root,
                        &self.directive_run_metadata_root,
                        &directive.artifact().target_run_id,
                        directive.artifact().round,
                        events_path,
                        Some(workspace),
                    )?
                } else {
                    None
                };
                let history = match last {
                    Some((session, executed_rounds)) => {
                        Some(directive_session::render_history_with_executed_rounds(
                            session.session(),
                            directive.artifact().round,
                            &executed_rounds,
                            directive_session::MAX_HISTORY_RENDERED_BYTES,
                        )?)
                    }
                    None => None,
                };
                directive_regression::prepare_modification_continuation(
                    workspace,
                    directive,
                    freeze,
                    &identity.request,
                    history.as_deref(),
                )
            }
            other => bail!("unsupported directive issue gate `{other}`"),
        }
    }

    pub fn confirm_directive(
        &mut self,
        directive_hash: &str,
    ) -> anyhow::Result<&ConfirmedDirective> {
        self.confirm_directive_with_validation(directive_hash, |_| Ok(()))
    }

    pub fn confirm_directive_with_validation(
        &mut self,
        directive_hash: &str,
        revalidate: impl FnOnce(&PersistedDirective) -> anyhow::Result<()>,
    ) -> anyhow::Result<&ConfirmedDirective> {
        let BoundaryState::AwaitingDirectiveConfirmation {
            directive,
            card_hash,
        } = &self.state
        else {
            bail!("no Gate 4 directive is awaiting confirmation");
        };
        if directive.hash() != directive_hash {
            bail!("directive identity changed; render the Gate 4 directive again");
        }
        revalidate(directive)?;
        if directive.artifact().issued_gate == "gate_3"
            && let Some(workspace) = self.workspace_root.as_deref()
        {
            let events_path = self.audit_events_path.as_deref().context(
                "post-full directive requires an event stream for the follow-up baseline",
            )?;
            let state_root = self
                .directive_root
                .parent()
                .context("follow-up state root is unavailable")?;
            let events = directive::follow_up_scope::read_follow_up_events(events_path)?;
            let continuing =
                directive::follow_up_scope::continuing_follow_up(&events).filter(|previous| {
                    previous.directive_target_run_id == directive.artifact().target_run_id
                });
            let scope = directive
                .artifact()
                .follow_up_scope
                .clone()
                .unwrap_or_else(directive::follow_up_scope::FollowUpScope::any_file);
            if let Some(previous) = continuing {
                self.load_carried_freeze(&previous, &directive.artifact().target_run_id)?;
                let previous_baseline = directive::follow_up_scope::load_baseline(
                    state_root,
                    &previous.directive_hash,
                )?;
                directive::follow_up_scope::carry_baseline(
                    workspace,
                    state_root,
                    &previous_baseline,
                    directive.hash(),
                    directive.artifact().round,
                    &directive.artifact().target_run_id,
                    scope,
                )?;
            } else {
                directive::follow_up_scope::capture_baseline(
                    workspace,
                    state_root,
                    directive.hash(),
                    directive.artifact().round,
                    &directive.artifact().target_run_id,
                    scope,
                    Some(events_path),
                )?;
            }
        }
        let card_hash = card_hash.clone();
        let confirmed = directive::confirm(&self.directive_confirmation_root, directive)?;
        crate::eval_events::emit(
            self.audit_events_path.as_deref(),
            json!({
                "event": "human_directive_confirmed",
                "directive_hash": confirmed.directive().hash(),
                "directive_round": confirmed.directive().artifact().round,
                "directive_target_run_id": confirmed.directive().artifact().target_run_id,
                "confirmation_record": confirmed.record_path(),
            }),
        );
        self.state = BoundaryState::DirectiveConfirmed {
            confirmed,
            card_hash,
        };
        match &self.state {
            BoundaryState::DirectiveConfirmed { confirmed, .. } => Ok(confirmed),
            _ => unreachable!(),
        }
    }

    pub fn dispatch_directive(
        &mut self,
        continuation: &DirectiveContinuation,
        run: impl FnOnce() -> anyhow::Result<String>,
    ) -> anyhow::Result<String> {
        let BoundaryState::DirectiveConfirmed {
            confirmed,
            card_hash,
        } = &self.state
        else {
            bail!("directive dispatch denied: persisted directive confirmation is required");
        };
        confirmed.validate()?;
        if continuation.directive_hash != confirmed.directive().hash()
            || continuation.directive_round != confirmed.directive().artifact().round
            || continuation.target_run_id != confirmed.directive().artifact().target_run_id
        {
            bail!("directive continuation does not match the confirmed directive");
        }
        if !continuation.plan_path.is_file() {
            bail!("confirmed directive continuation plan is missing");
        }
        let issued_gate = confirmed.directive().artifact().issued_gate.as_str();
        if issued_gate == "gate_3" && continuation.regression_freeze.is_none() {
            bail!("post-full directive dispatch denied: regression freeze is required");
        }
        if issued_gate == "gate_4" && continuation.regression_freeze.is_some() {
            bail!("failed-run directive must not carry a post-full regression freeze");
        }
        if let Some(freeze) = &continuation.regression_freeze {
            freeze.validate()?;
        }
        let follow_up = match continuation.regression_freeze.as_ref() {
            Some(_) => {
                self.audit_events_path
                    .as_deref()
                    .context("post-full regression verification requires an event stream")?;
                let state_root = self
                    .directive_root
                    .parent()
                    .context("follow-up state root is unavailable")?
                    .to_path_buf();
                let baseline = directive::follow_up_scope::load_baseline(
                    &state_root,
                    &continuation.directive_hash,
                )?;
                if baseline.directive_hash != continuation.directive_hash
                    || baseline.directive_round != continuation.directive_round
                    || baseline.directive_target_run_id != continuation.target_run_id
                {
                    bail!("follow-up baseline does not match the confirmed continuation");
                }
                let workspace =
                    directive::follow_up_scope::workspace_from_plan_path(&continuation.plan_path)
                        .or_else(|| self.workspace_root.clone())
                        .context("follow-up workspace is unavailable for the host verdict")?;
                Some((baseline, workspace, state_root))
            }
            None => None,
        };
        let card_hash = card_hash.clone();
        self.state = BoundaryState::DirectiveRunning {
            card_hash,
            directive_hash: continuation.directive_hash.clone(),
            directive_round: continuation.directive_round,
            target_run_id: continuation.target_run_id.clone(),
        };
        let mut started_event = json!({
            "event": "human_directive_continuation_started",
            "directive_hash": continuation.directive_hash,
            "directive_round": continuation.directive_round,
            "directive_target_run_id": continuation.target_run_id,
            "continuation_plan_path": continuation.plan_workspace_path,
            "same_workspace": true,
        });
        if follow_up.is_some() {
            started_event["host_verdict_required"] = json!(true);
            started_event["follow_up_verdict_format"] = json!(2);
        }
        if let Some((baseline, _, _)) = &follow_up {
            started_event["follow_up_permission"] = json!(baseline.scope.permission.as_str());
            started_event["follow_up_targets"] = json!(baseline.scope.targets);
        }
        if let Some(events_path) = self.audit_events_path.as_deref() {
            crate::eval_events::append_event_failsafe(Some(events_path), started_event)?;
        }
        let child_result: anyhow::Result<String> = run();
        let mut host_record: Option<(String, String)> = None;
        let mut result = match (&follow_up, continuation.regression_freeze.as_ref()) {
            (Some((baseline, workspace, state_root)), Some(freeze)) => {
                let events_path = self
                    .audit_events_path
                    .as_deref()
                    .context("post-full regression verification requires an event stream")?;
                let child_ok = child_result.is_ok();
                let (child_output, child_error) = match &child_result {
                    Ok(output) => (Some(output.clone()), None),
                    Err(error) => (None, Some(error.to_string())),
                };
                let verification = if child_ok {
                    directive_regression::verify_preserved_full(freeze, events_path)
                        .map_err(|error| error.to_string())
                } else {
                    Ok(())
                };
                let verification_ok = verification.is_ok();
                let child_stop_reason =
                    directive::follow_up_scope::pending_child_failure_reason(Some(events_path));
                let child = directive::follow_up_scope::HostChildOutcome {
                    ok: child_ok,
                    output: child_output,
                    error: child_error.as_deref(),
                    stop_reason: child_stop_reason.as_deref(),
                    verification,
                };
                crate::eval_events::append_event_failsafe(
                    Some(events_path),
                    json!({
                        "event": "follow_up_child_outcome",
                        "directive_hash": continuation.directive_hash,
                        "directive_round": continuation.directive_round,
                        "directive_target_run_id": continuation.target_run_id,
                        "ok": child_ok,
                        "verification_ok": verification_ok,
                    }),
                )?;
                let limits = directive::follow_up_scope::SnapshotLimits::default();
                let contract_absent = freeze.artifact().pinned.contract_absent
                    && freeze.artifact().pinned.contract.is_none();
                let captured = directive::follow_up_scope::capture_against_baseline(
                    workspace, baseline, limits,
                );
                let captured_entries = match &captured {
                    Ok(captured) => Some(captured.entries.clone()),
                    Err(_) => None,
                };
                let verdict = directive::follow_up_scope::evaluate_host_verdict_with_capture(
                    workspace,
                    baseline,
                    &freeze.artifact().pinned,
                    child,
                    &freeze.artifact().check_ids,
                    limits,
                    Some(captured),
                    None,
                );
                let snapshot_write = if contract_absent
                    && child_ok
                    && verdict.confirmation_source.is_some()
                    && let Some(entries) = captured_entries.as_ref()
                {
                    directive::follow_up_scope::persist_acceptance_snapshot(
                        state_root,
                        &continuation.directive_hash,
                        continuation.directive_round,
                        &continuation.target_run_id,
                        entries,
                    )
                } else {
                    Ok(())
                };
                let verdict_write = match snapshot_write {
                    Ok(()) => directive::follow_up_scope::emit_host_verdict(
                        events_path,
                        &continuation.directive_hash,
                        continuation.directive_round,
                        &continuation.target_run_id,
                        &baseline.scope,
                        &verdict,
                    ),
                    Err(error) => Err(error),
                };
                let verdict_write_error = verdict_write.err().map(|error| error.to_string());
                let record_verdict = if verdict_write_error.is_none() && verdict.passed {
                    "passed".to_string()
                } else {
                    "failed".to_string()
                };
                let record_stop_reason = if let Some(error) = &verdict_write_error {
                    format!("could not confirm: failed to write the host verdict: {error}")
                } else {
                    verdict.stop_reason.clone()
                };
                host_record = Some((record_verdict, record_stop_reason));
                if let Some(error) = verdict_write_error {
                    Err(anyhow::anyhow!(format!(
                        "could not confirm: failed to write the host verdict: {error}"
                    )))
                } else if verdict.passed {
                    Ok(verdict.output.unwrap_or_default())
                } else {
                    Err(anyhow::anyhow!(verdict.error_message))
                }
            }
            _ => child_result,
        };
        if let Some((mut record_verdict, mut record_stop_reason)) = host_record {
            if let Err(error) = directive::persist_run_metadata(
                &self.directive_run_metadata_root,
                continuation,
                result.is_ok(),
            ) {
                if result.is_ok() {
                    record_verdict = "failed".to_string();
                    record_stop_reason = error.to_string();
                }
                result = Err(error);
            }
            if let Some(events_path) = self.audit_events_path.as_deref()
                && let Err(error) = directive_session::record_host_verdict_result(
                    &self.directive_session_root,
                    &continuation.target_run_id,
                    continuation.directive_round,
                    &record_verdict,
                    &record_stop_reason,
                    events_path,
                    self.workspace_root.as_deref(),
                )
            {
                record_stop_reason = error.to_string();
                result = Err(error);
            }
            if let Some(events_path) = self.audit_events_path.as_deref() {
                let end_event = json!({
                    "event": "human_directive_continuation_stopped",
                    "directive_hash": continuation.directive_hash,
                    "directive_round": continuation.directive_round,
                    "directive_target_run_id": continuation.target_run_id,
                    "stop_reason": record_stop_reason,
                    "ok": result.is_ok(),
                });
                if let Err(error) =
                    crate::eval_events::append_event_failsafe(Some(events_path), end_event)
                {
                    result = Err(error);
                }
            }
            return result;
        }
        if let Err(error) = directive::persist_run_metadata(
            &self.directive_run_metadata_root,
            continuation,
            result.is_ok(),
        ) {
            result = Err(error);
        }
        if let Some(events_path) = self.audit_events_path.as_deref()
            && let Err(error) = directive_session::record_latest_result(
                &self.directive_session_root,
                &continuation.target_run_id,
                continuation.directive_round,
                events_path,
                self.workspace_root.as_deref(),
            )
        {
            result = Err(error);
        }
        if let Some(events_path) = self.audit_events_path.as_deref() {
            let end_event = json!({
                "event": "human_directive_continuation_stopped",
                "directive_hash": continuation.directive_hash,
                "directive_round": continuation.directive_round,
                "directive_target_run_id": continuation.target_run_id,
                "ok": result.is_ok(),
            });
            if let Err(error) =
                crate::eval_events::append_event_failsafe(Some(events_path), end_event)
            {
                result = Err(error);
            }
        }
        result
    }

    pub fn select_next_action(&mut self, action: NextAction) -> anyhow::Result<()> {
        if !matches!(self.state, BoundaryState::FailureReady(_)) {
            bail!("next actions are available only at Gate 4");
        }
        if action == NextAction::HumanDirective {
            bail!("human_directive requires persisted text through begin_directive");
        }
        crate::eval_events::emit(
            self.audit_events_path.as_deref(),
            json!({
                "event": "next_action_selected",
                "action": action.as_str(),
                "returns_to_gate_one": action != NextAction::Close,
            }),
        );
        self.state = if action == NextAction::Close {
            BoundaryState::Closed
        } else {
            BoundaryState::NeedsGateOne(action)
        };
        Ok(())
    }
}

pub fn execution_slash_requires_gate_one(line: &str) -> bool {
    let command = crate::tui::slash::parse_words(line)
        .into_iter()
        .next()
        .unwrap_or_default();
    crate::tui::slash::slash_command_spec(&command).is_some_and(|spec| {
        matches!(
            spec.kind,
            crate::tui::slash::SlashCommandKind::Resume
                | crate::tui::slash::SlashCommandKind::PlanRun
                | crate::tui::slash::SlashCommandKind::RunPlan
                | crate::tui::slash::SlashCommandKind::UltraPlanRun
                | crate::tui::slash::SlashCommandKind::RunUltraPlan
        )
    })
}

#[cfg(test)]
mod tests {
    use crate::planner::adjudication::contract::IntentId;
    use crate::planner::profile::ProfileId;
    use crate::tui::boundary_shell::ambiguity::{ClassifierProvenance, ProposalStatus};
    use crate::tui::boundary_shell::family_catalog::TaskFamilyId;
    use crate::tui::boundary_shell::route::{RouteBasis, RouteCandidate};

    use super::*;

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

    #[test]
    fn dispatch_is_impossible_without_a_persisted_confirmation_record() {
        let dir = tempfile::tempdir().unwrap();
        let mut shell = BoundaryShell::new(dir.path().join("confirmations"), None);
        let mut calls = 0;
        let denied = shell.dispatch(|_| {
            calls += 1;
            Ok("must not run".to_string())
        });
        assert!(denied.is_err());
        assert_eq!(calls, 0);

        shell
            .begin_gate_one(
                proposal(),
                "request",
                dir.path(),
                pins(),
                PackSelection::None,
            )
            .unwrap();
        let denied = shell.dispatch(|_| {
            calls += 1;
            Ok("must not run".to_string())
        });
        assert!(denied.is_err());
        assert_eq!(calls, 0);

        let hash = match shell.state() {
            BoundaryState::AwaitingConfirmation { card_hash, .. } => card_hash.clone(),
            state => panic!("wrong state: {state:?}"),
        };
        shell.confirm(&hash).unwrap();
        let output = shell
            .dispatch(|identity| {
                calls += 1;
                Ok(identity.task_family.clone())
            })
            .unwrap();
        assert_eq!(output, "list");
        assert_eq!(calls, 1);
        assert!(matches!(shell.state(), BoundaryState::Running { .. }));
    }

    #[test]
    fn repl_execution_commands_are_classified_as_gate_one_only() {
        for command in [
            "/plan-run goal",
            "/run-plan plan.json",
            "/ultra-plan-run goal",
            "/run-ultra-plan plan.yaml",
            "/resume run-id",
        ] {
            assert!(execution_slash_requires_gate_one(command), "{command}");
        }
        for command in ["/help", "/status", "/plan-steps goal", "ordinary request"] {
            assert!(!execution_slash_requires_gate_one(command), "{command}");
        }
        let repl_source = include_str!("../repl.rs");
        assert!(
            repl_source.contains("execution_slash_requires_gate_one(line)"),
            "REPL execution boundary bypassed the D-3c guard"
        );
    }

    #[test]
    fn cancel_pending_confirmation_discards_the_card_and_returns_to_collecting() {
        let dir = tempfile::tempdir().unwrap();
        let mut shell = BoundaryShell::new(dir.path().join("confirmations"), None);
        shell
            .begin_gate_one(
                proposal(),
                "request",
                dir.path(),
                pins(),
                PackSelection::None,
            )
            .unwrap();
        assert!(matches!(
            shell.state(),
            BoundaryState::AwaitingConfirmation { .. }
        ));
        shell.cancel_pending_confirmation().unwrap();
        assert_eq!(shell.state(), &BoundaryState::Collecting);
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
        assert!(shell.cancel_pending_confirmation().is_err());
        shell
            .begin_gate_one(
                proposal(),
                "request",
                dir.path(),
                pins(),
                PackSelection::None,
            )
            .unwrap();
        assert!(matches!(
            shell.state(),
            BoundaryState::AwaitingConfirmation { .. }
        ));
    }

    #[test]
    fn terminal_and_next_action_lifecycle_returns_consequences_to_gate_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut shell = BoundaryShell::new(dir.path().join("confirmations"), None);
        shell
            .begin_gate_one(
                proposal(),
                "request",
                dir.path(),
                pins(),
                PackSelection::None,
            )
            .unwrap();
        let hash = match shell.state() {
            BoundaryState::AwaitingConfirmation { card_hash, .. } => card_hash.clone(),
            _ => unreachable!(),
        };
        shell.confirm(&hash).unwrap();
        shell.dispatch(|_| Ok("failed".to_string())).unwrap();
        shell
            .present_terminal(
                "# Acceptance sheet\n\n## 5. Stop reason\nfailed".to_string(),
                false,
                Some("failed".to_string()),
            )
            .unwrap();
        shell.select_next_action(NextAction::ElevatedModel).unwrap();
        assert_eq!(
            shell.state(),
            &BoundaryState::NeedsGateOne(NextAction::ElevatedModel)
        );
    }

    #[test]
    fn directive_cannot_dispatch_without_exact_persisted_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut shell = BoundaryShell::new(
            dir.path().join("boundary-confirmations"),
            Some(events.clone()),
        );
        shell
            .begin_gate_one(
                proposal(),
                "request",
                dir.path(),
                pins(),
                PackSelection::None,
            )
            .unwrap();
        let card_hash = match shell.state() {
            BoundaryState::AwaitingConfirmation { card_hash, .. } => card_hash.clone(),
            _ => unreachable!(),
        };
        shell.confirm(&card_hash).unwrap();
        shell.dispatch(|_| Ok("failed".to_string())).unwrap();
        shell
            .present_terminal(
                "# sheet\n\n## 5. Stop reason\nfailed".to_string(),
                false,
                Some("failed".to_string()),
            )
            .unwrap();
        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({
                "event": "tui_command_stop",
                "ok": false,
                "status": "failed",
                "stop_reason": "fixture failure",
            }),
        );
        let directive = shell
            .begin_directive("repair README", "run-001", 1)
            .unwrap()
            .clone();
        let plan_path = dir.path().join("continuation.yaml");
        std::fs::write(&plan_path, "goal: x").unwrap();
        let continuation = DirectiveContinuation {
            plan_path,
            plan_workspace_path: ".anvil/plans/directive.yaml".to_string(),
            target_run_id: "run-001".to_string(),
            directive_round: 1,
            directive_hash: directive.hash().to_string(),
            regression_freeze: None,
        };

        let mut calls = 0;
        let denied = shell.dispatch_directive(&continuation, || {
            calls += 1;
            Ok("must not run".to_string())
        });
        assert!(denied.is_err());
        assert_eq!(calls, 0);
        assert!(shell.confirm_directive("sha256:wrong").is_err());
        assert_eq!(calls, 0);

        shell.confirm_directive(directive.hash()).unwrap();
        let result = shell
            .dispatch_directive(&continuation, || {
                calls += 1;
                Ok("continued".to_string())
            })
            .unwrap();
        assert_eq!(result, "continued");
        assert_eq!(calls, 1);
        assert!(matches!(
            shell.state(),
            BoundaryState::DirectiveRunning {
                directive_round: 1,
                ..
            }
        ));
        let event_text = std::fs::read_to_string(events).unwrap();
        assert!(event_text.contains("\"event\":\"human_directive_continuation_started\""));
        assert!(event_text.contains("\"directive_round\":1"));
        assert!(event_text.contains("\"directive_target_run_id\":\"run-001\""));
    }

    #[test]
    fn gate_three_directive_cannot_dispatch_without_regression_freeze() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut shell = BoundaryShell::new(dir.path().join("boundary-confirmations"), Some(events));
        shell
            .begin_gate_one(
                proposal(),
                "request",
                dir.path(),
                pins(),
                PackSelection::None,
            )
            .unwrap();
        let card_hash = match shell.state() {
            BoundaryState::AwaitingConfirmation { card_hash, .. } => card_hash.clone(),
            _ => unreachable!(),
        };
        shell.confirm(&card_hash).unwrap();
        shell.dispatch(|_| Ok("full".to_string())).unwrap();
        shell
            .present_terminal("# full sheet".to_string(), true, None)
            .unwrap();
        let directive = shell
            .begin_directive("change report", "run-001", 1)
            .unwrap()
            .clone();
        assert_eq!(directive.artifact().issued_gate, "gate_3");
        shell.confirm_directive(directive.hash()).unwrap();
        let plan_path = dir.path().join("continuation.yaml");
        std::fs::write(&plan_path, "goal: x").unwrap();
        let continuation = DirectiveContinuation {
            plan_path,
            plan_workspace_path: ".anvil/plans/directive.yaml".to_string(),
            target_run_id: "run-001".to_string(),
            directive_round: 1,
            directive_hash: directive.hash().to_string(),
            regression_freeze: None,
        };
        let mut calls = 0;
        let error = shell
            .dispatch_directive(&continuation, || {
                calls += 1;
                Ok("must not run".to_string())
            })
            .unwrap_err();
        assert!(error.to_string().contains("regression freeze is required"));
        assert_eq!(calls, 0);
    }

    #[test]
    fn persisted_confirmation_and_terminal_evidence_restore_the_session_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let confirmations = dir.path().join("boundary-confirmations");
        let events = dir.path().join("events.jsonl");
        let mut first = BoundaryShell::new(confirmations.clone(), Some(events.clone()));
        first
            .begin_gate_one(
                proposal(),
                "request",
                dir.path(),
                pins(),
                PackSelection::None,
            )
            .unwrap();
        let card_hash = match first.state() {
            BoundaryState::AwaitingConfirmation { card_hash, .. } => card_hash.clone(),
            _ => unreachable!(),
        };
        first.confirm(&card_hash).unwrap();
        std::fs::write(
            &events,
            "{\"event\":\"tui_command_stop\",\"ok\":false,\"status\":\"failed\",\"assurance_level\":\"static\",\"final_acceptance_status\":\"incomplete\",\"effective_profile\":\"ingest\",\"stop_reason\":\"fixture stop\"}\n",
        )
        .unwrap();

        let mut resumed = BoundaryShell::new(confirmations.clone(), Some(events.clone()));
        let identity = resumed.restore_latest_terminal().unwrap().unwrap();
        assert_eq!(identity.profile, "ingest");
        assert!(matches!(resumed.state(), BoundaryState::FailureReady(_)));
        let directive = resumed
            .begin_directive("repair README", "run-001", 1)
            .unwrap()
            .clone();

        let mut restarted = BoundaryShell::new(confirmations, Some(events));
        restarted.restore_latest_terminal().unwrap().unwrap();
        assert!(
            restarted
                .restore_directive_proposal("sha256:wrong")
                .is_err()
        );
        let restored = restarted
            .restore_directive_proposal(directive.hash())
            .unwrap();
        assert_eq!(restored, &directive);
        let mut calls = 0;
        assert!(
            restarted
                .dispatch_directive(
                    &DirectiveContinuation {
                        plan_path: dir.path().join("missing.yaml"),
                        plan_workspace_path: ".anvil/plans/missing.yaml".to_string(),
                        target_run_id: "run-001".to_string(),
                        directive_round: 1,
                        directive_hash: directive.hash().to_string(),
                        regression_freeze: None,
                    },
                    || {
                        calls += 1;
                        Ok("must not run".to_string())
                    },
                )
                .is_err()
        );
        assert_eq!(calls, 0);
    }

    fn write_full_stop_event(events: &Path) {
        let workspace = events.parent().unwrap();
        std::fs::create_dir_all(workspace.join(".commandagent")).unwrap();
        std::fs::write(workspace.join("verify_check.py"), "print('ok')\n").unwrap();
        std::fs::write(
            workspace.join(".commandagent/completion-contract-ultra-plan-run.json"),
            json!({
                "required_paths": ["events.jsonl"],
                "verify_commands": ["python3 verify_check.py"],
                "goal": "fixture"
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            events,
            json!({
                "event": "tui_command_stop",
                "ok": true,
                "status": "completed",
                "assurance_level": "full",
                "final_acceptance_status": "full_success",
                "effective_profile": "ingest",
                "profile": "ingest",
                "completion_contract_path": ".commandagent/completion-contract-ultra-plan-run.json",
                "completion_contract_verification_enabled": true,
                "external_contract_checked": true,
                "external_contract_ok": true,
                "completion_contract_generated": true,
            })
            .to_string()
                + "\n",
        )
        .unwrap();
    }

    fn write_failed_stop_event(dir: &Path, events: &Path) {
        write_recovery_plan(dir);
        crate::eval_events::emit(
            Some(events),
            json!({
                "event": "tui_command_stop",
                "ok": false,
                "status": "failed",
                "stop_reason": "fixture failure",
                "effective_profile": "ingest",
                "profile": "ingest",
                "recovery_ultra_plan_path": ".anvil/plans/recovery.yaml",
            }),
        );
    }

    fn inject_session_result(dir: &Path, round: u32, result: serde_json::Value) {
        let sessions = dir.join("boundary-sessions");
        let persisted = directive_session::load_for_target(&sessions, "run-001").unwrap();
        let path = persisted.path().to_path_buf();
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        value["rounds"][round as usize - 1]["result"] = result;
        let mut bytes = serde_json::to_vec_pretty(&value).unwrap();
        bytes.push(b'\n');
        std::fs::write(&path, &bytes).unwrap();
    }

    fn gate_four_shell(dir: &Path, events: &Path) -> (BoundaryShell, ConfirmationIdentity) {
        write_failed_stop_event(dir, events);
        let mut shell = BoundaryShell::new(
            dir.join("boundary-confirmations"),
            Some(events.to_path_buf()),
        );
        let identity = shell
            .begin_gate_one(proposal(), "request", dir, pins(), PackSelection::None)
            .unwrap()
            .clone();
        let card_hash = identity.card_hash().unwrap();
        shell.confirm(&card_hash).unwrap();
        shell.dispatch(|_| Ok("failed".to_string())).unwrap();
        shell
            .present_terminal(
                "# failed sheet".to_string(),
                false,
                Some("failed".to_string()),
            )
            .unwrap();
        (shell, identity)
    }

    fn gate_three_shell(dir: &Path, events: &Path) -> (BoundaryShell, ConfirmationIdentity) {
        write_full_stop_event(events);
        let mut shell = BoundaryShell::new(
            dir.join("boundary-confirmations"),
            Some(events.to_path_buf()),
        );
        let identity = shell
            .begin_gate_one(proposal(), "request", dir, pins(), PackSelection::None)
            .unwrap()
            .clone();
        let card_hash = identity.card_hash().unwrap();
        shell.confirm(&card_hash).unwrap();
        shell.dispatch(|_| Ok("full".to_string())).unwrap();
        shell
            .present_terminal("# full sheet".to_string(), true, None)
            .unwrap();
        (shell, identity)
    }

    fn write_recovery_plan(dir: &Path) {
        let plans = dir.join(".anvil/plans");
        std::fs::create_dir_all(&plans).unwrap();
        let plan = crate::planner::ultra_plan::UltraPlan {
            goal: "repair the CLI".to_string(),
            profile: "ingest".to_string(),
            style: "default".to_string(),
            intent: "recover".to_string(),
            phases: vec![crate::planner::ultra_plan::UltraPhase {
                id: "repair-final-acceptance".to_string(),
                prompt: "repair".to_string(),
            }],
        };
        std::fs::write(
            plans.join("recovery.yaml"),
            crate::planner::ultra_plan::render_ultra_plan(&plan),
        )
        .unwrap();
    }

    #[test]
    fn gate_three_restart_after_unconfirmed_round_prepares_without_history() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let (mut shell, _identity) = gate_three_shell(dir.path(), &events);
        let first = shell
            .begin_directive("unconfirmed round one", "run-001", 1)
            .unwrap()
            .clone();
        assert_eq!(first.artifact().issued_gate, "gate_3");

        let mut restored = BoundaryShell::new(
            dir.path().join("boundary-confirmations"),
            Some(events.clone()),
        );
        let identity = restored.restore_latest_terminal().unwrap().unwrap();
        assert_eq!(restored.next_directive_round("run-001").unwrap(), 2);
        let second = restored
            .begin_directive("confirmed round two", "run-001", 2)
            .unwrap()
            .clone();
        restored.confirm_directive(second.hash()).unwrap();
        let continuation = restored
            .prepare_confirmed_continuation(dir.path(), &events, &identity, &second)
            .unwrap();
        assert_eq!(continuation.directive_round, 2);
        let derived = std::fs::read_to_string(continuation.plan_path).unwrap();
        assert!(!derived.contains("<human_directive_history>"), "{derived}");
        assert!(!derived.contains("unconfirmed round one"), "{derived}");
        assert!(derived.contains("confirmed round two"), "{derived}");
        let sessions = dir.path().join("boundary-sessions");
        let session = directive_session::load_for_target(&sessions, "run-001").unwrap();
        assert!(session.session().rounds[0].result.is_none());
    }

    #[test]
    fn gate_four_restart_after_unconfirmed_round_prepares_without_history() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let (mut shell, _identity) = gate_four_shell(dir.path(), &events);
        let first = shell
            .begin_directive("unconfirmed round one", "run-001", 1)
            .unwrap()
            .clone();
        assert_eq!(first.artifact().issued_gate, "gate_4");

        let mut restored = BoundaryShell::new(
            dir.path().join("boundary-confirmations"),
            Some(events.clone()),
        );
        let identity = restored.restore_latest_terminal().unwrap().unwrap();
        assert_eq!(restored.next_directive_round("run-001").unwrap(), 2);
        let second = restored
            .begin_directive("confirmed round two", "run-001", 2)
            .unwrap()
            .clone();
        restored.confirm_directive(second.hash()).unwrap();
        let continuation = restored
            .prepare_confirmed_continuation(dir.path(), &events, &identity, &second)
            .unwrap();
        assert_eq!(continuation.directive_round, 2);
        assert!(
            continuation
                .plan_path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("directive-round-2-")
        );
        let derived = std::fs::read_to_string(continuation.plan_path).unwrap();
        assert!(!derived.contains("<human_directive_history>"), "{derived}");
        assert!(!derived.contains("unconfirmed round one"), "{derived}");
        assert!(derived.contains("confirmed round two"), "{derived}");
        let sessions = dir.path().join("boundary-sessions");
        let session = directive_session::load_for_target(&sessions, "run-001").unwrap();
        assert!(session.session().rounds[0].result.is_none());
    }

    #[test]
    fn gate_three_fake_result_before_executed_round_is_excluded_from_history() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let (mut shell, _identity) = gate_three_shell(dir.path(), &events);
        shell
            .begin_directive("fake-result unconfirmed round one", "run-001", 1)
            .unwrap();
        inject_session_result(
            dir.path(),
            1,
            json!({
                "verdict": "failed",
                "stop_reason": "invented fake result one",
                "evidence_source": "invented-one",
            }),
        );

        let confirmations = dir.path().join("boundary-confirmations");
        let mut second_shell = BoundaryShell::new(confirmations.clone(), Some(events.clone()));
        let second_identity = second_shell.restore_latest_terminal().unwrap().unwrap();
        let second = second_shell
            .begin_directive("executed round two", "run-001", 2)
            .unwrap()
            .clone();
        second_shell.confirm_directive(second.hash()).unwrap();
        let continuation = second_shell
            .prepare_confirmed_continuation(dir.path(), &events, &second_identity, &second)
            .unwrap();
        let result = second_shell
            .dispatch_directive(&continuation, || {
                std::fs::write(dir.path().join("notes.txt"), "changed\n").unwrap();
                crate::eval_events::emit(
                    Some(&events),
                    json!({
                        "event": "tui_command_stop",
                        "ok": true,
                        "status": "completed",
                        "assurance_level": "full",
                        "final_acceptance_status": "full_success",
                        "effective_profile": "ingest",
                        "profile": "ingest",
                    }),
                );
                Ok("modified".to_string())
            })
            .unwrap();
        assert_eq!(result, "modified");

        let mut third_shell = BoundaryShell::new(confirmations, Some(events.clone()));
        let third_identity = third_shell.restore_latest_terminal().unwrap().unwrap();
        assert_eq!(third_shell.next_directive_round("run-001").unwrap(), 3);
        let third = third_shell
            .begin_directive("confirmed round three", "run-001", 3)
            .unwrap()
            .clone();
        third_shell.confirm_directive(third.hash()).unwrap();
        let continuation = third_shell
            .prepare_confirmed_continuation(dir.path(), &events, &third_identity, &third)
            .unwrap();
        let derived = std::fs::read_to_string(continuation.plan_path).unwrap();
        assert!(derived.contains("<human_directive_history>"), "{derived}");
        assert!(derived.contains("prior_rounds=1"), "{derived}");
        assert!(derived.contains("- round=2 "), "{derived}");
        assert!(derived.contains("executed round two"), "{derived}");
        assert!(!derived.contains("- round=1 "), "{derived}");
        assert!(
            !derived.contains("fake-result unconfirmed round one"),
            "{derived}"
        );
        assert!(!derived.contains("invented fake result one"), "{derived}");
    }

    #[test]
    fn gate_three_unchanged_follow_up_dispatch_fails() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let (mut shell, identity) = gate_three_shell(dir.path(), &events);
        let directive = shell
            .begin_directive("README.md を更新", "run-001", 1)
            .unwrap()
            .clone();
        shell.confirm_directive(directive.hash()).unwrap();
        let continuation = shell
            .prepare_confirmed_continuation(dir.path(), &events, &identity, &directive)
            .unwrap();
        let error = shell
            .dispatch_directive(&continuation, || {
                crate::eval_events::emit(
                    Some(&events),
                    json!({
                        "event": "tui_command_stop",
                        "ok": true,
                        "status": "completed",
                        "assurance_level": "full",
                        "final_acceptance_status": "full_success",
                        "effective_profile": "ingest",
                        "profile": "ingest",
                    }),
                );
                Ok("modified".to_string())
            })
            .unwrap_err();
        assert!(
            error.to_string().contains(
                crate::tui::boundary_shell::directive::follow_up_scope::FOLLOW_UP_NO_CHANGE_REASON
            ),
            "{error:#}"
        );
        let text = std::fs::read_to_string(&events).unwrap();
        let verdict = text
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .rfind(|event| event["event"] == "follow_up_host_verdict")
            .expect("host verdict");
        assert_eq!(verdict["ok"], false);
        assert_eq!(
            verdict["stop_reason"],
            crate::tui::boundary_shell::directive::follow_up_scope::FOLLOW_UP_NO_CHANGE_REASON
        );
    }

    #[test]
    fn gate_three_fake_result_after_executed_round_is_excluded_from_history() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let (mut shell, identity) = gate_three_shell(dir.path(), &events);
        let first = shell
            .begin_directive("executed round one", "run-001", 1)
            .unwrap()
            .clone();
        shell.confirm_directive(first.hash()).unwrap();
        let continuation = shell
            .prepare_confirmed_continuation(dir.path(), &events, &identity, &first)
            .unwrap();
        shell
            .dispatch_directive(&continuation, || {
                std::fs::write(dir.path().join("notes.txt"), "changed\n").unwrap();
                crate::eval_events::emit(
                    Some(&events),
                    json!({
                        "event": "tui_command_stop",
                        "ok": true,
                        "status": "completed",
                        "assurance_level": "full",
                        "final_acceptance_status": "full_success",
                        "effective_profile": "ingest",
                        "profile": "ingest",
                    }),
                );
                Ok("modified".to_string())
            })
            .unwrap();

        let confirmations = dir.path().join("boundary-confirmations");
        let mut second_shell = BoundaryShell::new(confirmations.clone(), Some(events.clone()));
        second_shell.restore_latest_terminal().unwrap();
        assert_eq!(second_shell.next_directive_round("run-001").unwrap(), 2);
        second_shell
            .begin_directive("fake-result unconfirmed round two", "run-001", 2)
            .unwrap();
        inject_session_result(
            dir.path(),
            2,
            json!({
                "verdict": "failed",
                "stop_reason": "invented fake result two",
                "evidence_source": "invented-two",
            }),
        );

        let mut third_shell = BoundaryShell::new(confirmations, Some(events.clone()));
        let third_identity = third_shell.restore_latest_terminal().unwrap().unwrap();
        assert_eq!(third_shell.next_directive_round("run-001").unwrap(), 3);
        let third = third_shell
            .begin_directive("confirmed round three", "run-001", 3)
            .unwrap()
            .clone();
        third_shell.confirm_directive(third.hash()).unwrap();
        let continuation = third_shell
            .prepare_confirmed_continuation(dir.path(), &events, &third_identity, &third)
            .unwrap();
        let derived = std::fs::read_to_string(continuation.plan_path).unwrap();
        assert!(derived.contains("<human_directive_history>"), "{derived}");
        assert!(derived.contains("prior_rounds=1"), "{derived}");
        assert!(derived.contains("- round=1 "), "{derived}");
        assert!(derived.contains("executed round one"), "{derived}");
        assert!(!derived.contains("- round=2 "), "{derived}");
        assert!(
            !derived.contains("fake-result unconfirmed round two"),
            "{derived}"
        );
        assert!(!derived.contains("invented fake result two"), "{derived}");
    }

    #[test]
    fn gate_three_two_unconfirmed_restarts_prepare_without_history() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let (mut shell, _identity) = gate_three_shell(dir.path(), &events);
        shell
            .begin_directive("unconfirmed round one", "run-001", 1)
            .unwrap();

        let confirmations = dir.path().join("boundary-confirmations");
        let mut first_restart = BoundaryShell::new(confirmations.clone(), Some(events.clone()));
        first_restart.restore_latest_terminal().unwrap();
        first_restart
            .begin_directive("unconfirmed round two", "run-001", 2)
            .unwrap();

        let mut second_restart = BoundaryShell::new(confirmations, Some(events.clone()));
        let identity = second_restart.restore_latest_terminal().unwrap().unwrap();
        assert_eq!(second_restart.next_directive_round("run-001").unwrap(), 3);
        let third = second_restart
            .begin_directive("confirmed round three", "run-001", 3)
            .unwrap()
            .clone();
        second_restart.confirm_directive(third.hash()).unwrap();
        let continuation = second_restart
            .prepare_confirmed_continuation(dir.path(), &events, &identity, &third)
            .unwrap();
        let derived = std::fs::read_to_string(continuation.plan_path).unwrap();
        assert!(!derived.contains("<human_directive_history>"), "{derived}");
        assert!(!derived.contains("unconfirmed round one"), "{derived}");
        assert!(!derived.contains("unconfirmed round two"), "{derived}");
        assert!(derived.contains("confirmed round three"), "{derived}");
    }

    #[test]
    fn gate_three_damaged_session_stays_usable_without_rewriting() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let (mut shell, _identity) = gate_three_shell(dir.path(), &events);
        let first = shell
            .begin_directive("first unconfirmed directive", "run-001", 1)
            .unwrap()
            .clone();

        let mut restored = BoundaryShell::new(
            dir.path().join("boundary-confirmations"),
            Some(events.clone()),
        );
        let identity = restored.restore_latest_terminal().unwrap().unwrap();
        let second = restored
            .begin_directive("second confirmed directive", "run-001", 2)
            .unwrap()
            .clone();
        restored.confirm_directive(second.hash()).unwrap();
        let sessions = dir.path().join("boundary-sessions");
        let persisted = directive_session::load_for_target(&sessions, "run-001").unwrap();
        let session_path = persisted.path().to_path_buf();
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&session_path).unwrap()).unwrap();
        value["rounds"][0]["result"] = json!({
            "verdict": "failed",
            "stop_reason": "invented legacy result",
            "evidence_source": "invented-source",
        });
        let mut bytes = serde_json::to_vec_pretty(&value).unwrap();
        bytes.push(b'\n');
        std::fs::write(&session_path, &bytes).unwrap();
        let confirmation_path = dir
            .path()
            .join("boundary-directive-confirmations")
            .join(format!(
                "{}.json",
                second.hash().trim_start_matches("sha256:")
            ));
        let before_session = std::fs::read(&session_path).unwrap();
        let before_first = std::fs::read(first.path()).unwrap();
        let before_second = std::fs::read(second.path()).unwrap();
        let before_confirmation = std::fs::read(&confirmation_path).unwrap();

        let continuation = restored
            .prepare_confirmed_continuation(dir.path(), &events, &identity, &second)
            .unwrap();
        let derived = std::fs::read_to_string(continuation.plan_path).unwrap();
        assert!(!derived.contains("<human_directive_history>"), "{derived}");
        assert!(!derived.contains("invented legacy result"), "{derived}");
        assert!(
            !derived.contains("first unconfirmed directive"),
            "{derived}"
        );
        assert!(derived.contains("second confirmed directive"), "{derived}");
        assert_eq!(std::fs::read(&session_path).unwrap(), before_session);
        assert_eq!(std::fs::read(first.path()).unwrap(), before_first);
        assert_eq!(std::fs::read(second.path()).unwrap(), before_second);
        assert_eq!(
            std::fs::read(&confirmation_path).unwrap(),
            before_confirmation
        );
    }

    #[test]
    fn gate_three_regression_failure_records_run_and_stops_before_returning_error() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        write_recovery_plan(dir.path());
        let (mut shell, identity) = gate_three_shell(dir.path(), &events);
        let directive = shell
            .begin_directive("first gate three directive", "run-001", 1)
            .unwrap()
            .clone();
        shell.confirm_directive(directive.hash()).unwrap();
        let continuation = shell
            .prepare_confirmed_continuation(dir.path(), &events, &identity, &directive)
            .unwrap();
        assert!(continuation.regression_freeze.is_some());

        let error = shell
            .dispatch_directive(&continuation, || {
                crate::eval_events::emit(
                    Some(&events),
                    json!({
                        "event": "tui_command_stop",
                        "ok": false,
                        "status": "failed",
                        "stop_reason": "regression fixture failed",
                        "effective_profile": "ingest",
                        "profile": "ingest",
                        "recovery_ultra_plan_path": ".anvil/plans/recovery.yaml",
                    }),
                );
                Ok("modified".to_string())
            })
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "post-full modification regressed frozen checks: N1, N2, N3, N4, N5"
        );

        let metadata_path = dir.path().join("boundary-directive-runs").join(format!(
            "{}.json",
            directive.hash().trim_start_matches("sha256:")
        ));
        let metadata: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&metadata_path).unwrap()).unwrap();
        assert_eq!(metadata["ok"], false);
        assert_eq!(metadata["directive_round"], 1);
        assert_eq!(metadata["directive_hash"], directive.hash());

        let event_text = std::fs::read_to_string(&events).unwrap();
        let stopped = event_text
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .rfind(|value| value["event"] == "human_directive_continuation_stopped")
            .expect("continuation stop event");
        assert_eq!(stopped["ok"], false);
        assert_eq!(stopped["directive_round"], 1);

        let sessions = dir.path().join("boundary-sessions");
        let recorded = directive_session::load_for_target(&sessions, "run-001").unwrap();
        let result = recorded.session().rounds[0]
            .result
            .as_ref()
            .expect("recorded result for executed round 1");
        assert_eq!(result.verdict, "failed");
        assert_eq!(result.stop_reason, "regression fixture failed");

        let mut restored = BoundaryShell::new(
            dir.path().join("boundary-confirmations"),
            Some(events.clone()),
        );
        let restored_identity = restored.restore_latest_terminal().unwrap().unwrap();
        assert_eq!(restored.next_directive_round("run-001").unwrap(), 2);
        let second = restored
            .begin_directive("second gate four directive", "run-001", 2)
            .unwrap()
            .clone();
        restored.confirm_directive(second.hash()).unwrap();
        let continuation = restored
            .prepare_confirmed_continuation(dir.path(), &events, &restored_identity, &second)
            .unwrap();
        let derived = std::fs::read_to_string(continuation.plan_path).unwrap();
        assert!(derived.contains("<human_directive_history>"), "{derived}");
        assert!(derived.contains("first gate three directive"), "{derived}");
        assert!(derived.contains("result_verdict: failed"), "{derived}");
        assert!(
            derived.contains("stop_reason: regression fixture failed"),
            "{derived}"
        );
    }

    #[test]
    fn follow_up_host_records_are_written_after_the_provider_turn_finishes() {
        let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let (mut shell, identity) = gate_three_shell(dir.path(), &events);
        let directive = shell
            .begin_directive("README.md を更新", "run-001", 1)
            .unwrap()
            .clone();
        shell.confirm_directive(directive.hash()).unwrap();
        let continuation = shell
            .prepare_confirmed_continuation(dir.path(), &events, &identity, &directive)
            .unwrap();
        let closure_events = events.clone();
        shell
            .dispatch_directive(&continuation, || {
                let mut turn = crate::eval_events::provider_turn::ExecutionTelemetry::new(Some(
                    closure_events.as_path(),
                ));
                std::fs::write(dir.path().join("notes.txt"), "changed\n").unwrap();
                crate::eval_events::emit(
                    Some(&closure_events),
                    json!({
                        "event": "provider_turn_duration",
                        "caller_scope": "executor",
                        "tools": 0,
                        "tool_calls_in_response": 0,
                        "write_or_edit_succeeded": false,
                        "eval_count": 12,
                        "duration_ms": 10,
                    }),
                );
                turn.finish().unwrap();
                drop(turn);
                crate::eval_events::emit(
                    Some(&closure_events),
                    json!({
                        "event": "tui_command_stop",
                        "ok": true,
                        "status": "completed",
                        "assurance_level": "full",
                        "final_acceptance_status": "full_success",
                        "effective_profile": "ingest",
                        "profile": "ingest",
                    }),
                );
                Ok("modified".to_string())
            })
            .unwrap();
        let text = std::fs::read_to_string(&events).unwrap();
        let names = text
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter_map(|event| event["event"].as_str().map(str::to_string))
            .collect::<Vec<_>>();
        let turn = names
            .iter()
            .position(|name| name == "provider_turn_duration")
            .expect("provider turn record");
        let started = names
            .iter()
            .position(|name| name == "human_directive_continuation_started")
            .expect("start record");
        let verdict = names
            .iter()
            .position(|name| name == "follow_up_host_verdict")
            .expect("verdict record");
        let stopped = names
            .iter()
            .position(|name| name == "human_directive_continuation_stopped")
            .expect("end record");
        assert!(started < turn, "{names:?}");
        assert!(turn < verdict, "{names:?}");
        assert!(verdict < stopped, "{names:?}");
        assert!(text.contains("\"confirmed\":true"), "{text}");
    }
}
