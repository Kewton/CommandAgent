//! Restoring a persisted Gate 1 terminal at REPL startup.
//!
//! The GUI keeps using [`super::BoundaryShell::restore_latest_terminal`] with its
//! legacy stream fallback. The REPL never restores from a confirmation that the
//! current event stream does not name through its last `route_confirmed` card.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde_json::Value;

use super::acceptance::TerminalPresentation;
use super::confirmation::{self, ConfirmationIdentity};
use super::directive;
use super::sheet;
use super::{BoundaryShell, BoundaryState, execution_slash_requires_gate_one};

#[derive(Debug, Clone)]
pub struct ReplRestore {
    identity: Option<ConfirmationIdentity>,
    notices: Vec<String>,
}

impl ReplRestore {
    pub fn identity(&self) -> Option<&ConfirmationIdentity> {
        self.identity.as_ref()
    }

    pub fn into_identity(self) -> Option<ConfirmationIdentity> {
        self.identity
    }

    pub fn notices(&self) -> &[String] {
        &self.notices
    }
}

pub fn restore_repl_startup(shell: &mut BoundaryShell) -> ReplRestore {
    let mut notices = Vec::new();
    match confirmation::inspect_confirmation_root(&shell.confirmation_root) {
        Ok(inspection) if inspection.damaged_count > 0 => notices.push(damaged_notice(
            inspection.damaged_count,
            inspection.first_damaged.as_deref(),
        )),
        Ok(_) => {}
        Err(error) => {
            notices.push(one_line_notice(format!(
                "could not inspect confirmation records: {error:#}"
            )));
            return ReplRestore {
                identity: None,
                notices,
            };
        }
    }
    let identity = match restore_from_stream(shell, &mut notices) {
        Ok(identity) => identity,
        Err(error) => {
            notices.push(one_line_notice(format!(
                "persisted boundary session was not restored: {error:#}"
            )));
            None
        }
    };
    ReplRestore { identity, notices }
}

fn restore_from_stream(
    shell: &mut BoundaryShell,
    notices: &mut Vec<String>,
) -> anyhow::Result<Option<ConfirmationIdentity>> {
    if !matches!(shell.state, BoundaryState::Collecting) {
        bail!("boundary terminal restoration requires the collecting state");
    }
    let Some(events_path) = shell.audit_events_path.as_deref() else {
        return Ok(None);
    };
    let events = crate::eval_events::event_reader::read_lenient(events_path);
    let Some(route_index) = events
        .iter()
        .rposition(|event| event_name(event) == Some("route_confirmed"))
    else {
        return Ok(None);
    };
    let Some(stop_index) = events
        .iter()
        .rposition(|event| event_name(event) == Some("tui_command_stop"))
    else {
        return Ok(None);
    };
    if stop_index <= route_index {
        return Ok(None);
    }
    let stop = &events[stop_index];
    let Some(command) = stop.get("command").and_then(Value::as_str) else {
        return Ok(None);
    };
    if !execution_slash_requires_gate_one(command) {
        return Ok(None);
    }
    let Some(card_hash) = events[route_index].get("card_hash").and_then(Value::as_str) else {
        return Ok(None);
    };
    if !confirmation::is_valid_card_hash(card_hash) {
        return Ok(None);
    }
    let confirmed =
        match confirmation::load_confirmation_by_card_hash(&shell.confirmation_root, card_hash) {
            Ok(Some(confirmed)) => confirmed,
            Ok(None) => return Ok(None),
            Err(_) => return Ok(None),
        };
    if let Some(current_workspace) = shell.workspace_root.as_deref()
        && !same_workspace(
            current_workspace,
            Path::new(&confirmed.identity().workspace),
        )
    {
        return Ok(None);
    }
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
        None => event.get("ok").and_then(Value::as_bool) == Some(true),
    };
    let (generated, unmeasured_complete) = match sheet::generate_or_failed_fallback(
        confirmed.identity(),
        Some(events_path),
        command_succeeded,
        matches!(
            follow_up.as_ref().map(|projection| projection.state),
            Some(directive::follow_up_scope::FollowUpVerdictState::Failed)
        ),
    ) {
        Ok(generated) => generated,
        Err(error) => {
            notices.push(one_line_notice(format!(
                "persisted boundary session was not restored: {error:#}"
            )));
            return Ok(None);
        }
    };
    let mut terminal = TerminalPresentation::new(
        confirmed.card_hash().to_string(),
        generated.markdown,
        generated.full,
        generated.section5,
    )?;
    terminal.unmeasured_complete = unmeasured_complete;
    let identity = confirmed.identity().clone();
    shell.active_profile = Some(identity.profile.clone());
    shell.confirmed_declared_verify = identity.declared_verify.clone();
    shell.state = if terminal.full {
        BoundaryState::AcceptanceReady(terminal)
    } else if terminal.unmeasured_complete {
        BoundaryState::UnmeasuredComplete(terminal)
    } else {
        BoundaryState::FailureReady(terminal)
    };
    Ok(Some(identity))
}

fn event_name(event: &Value) -> Option<&str> {
    event.get("event").and_then(Value::as_str)
}

fn same_workspace(current: &Path, recorded: &Path) -> bool {
    normalize_workspace(current) == normalize_workspace(recorded)
}

fn normalize_workspace(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn damaged_notice(count: usize, first: Option<&Path>) -> String {
    let noun = if count == 1 { "record" } else { "records" };
    let first = first
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "unknown".to_string());
    one_line_notice(&format!(
        "{count} damaged confirmation {noun} ignored and left in place (first: {first})"
    ))
}

fn one_line_notice(message: impl AsRef<str>) -> String {
    let flattened = message
        .as_ref()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    format!("warning: {flattened}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::planner::adjudication::contract::IntentId;
    use crate::planner::profile::ProfileId;
    use crate::tui::boundary_shell::ambiguity::{
        ClassifierProvenance, ProposalStatus, RouteProposal,
    };
    use crate::tui::boundary_shell::confirmation::{ExecutionPins, PackSelection};
    use crate::tui::boundary_shell::family_catalog::TaskFamilyId;
    use crate::tui::boundary_shell::route::{RouteBasis, RouteCandidate};
    use clap::Parser;

    #[test]
    fn a_restore_error_keeps_the_shell_unchanged() {
        let temp = tempfile::tempdir().unwrap();
        let workspace_root = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace_root).unwrap();
        let workspace_root = workspace_root.canonicalize().unwrap();
        let confirmations = temp.path().join("state/boundary-confirmations");
        let events = workspace_root.join(".commandagent/runs/run-1/events.jsonl");
        let proposal = RouteProposal {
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
        };
        let pins = ExecutionPins {
            planner_provider: "ollama".to_string(),
            planner_model: "planner".to_string(),
            executor_provider: "ollama".to_string(),
            executor_model: "executor".to_string(),
            preset: "profile".to_string(),
            think: None,
            openai_compatible_base_url: None,
            openai_compatible_context_budget: None,
        };
        let mut first = BoundaryShell::new(confirmations.clone(), Some(events.clone()))
            .with_workspace_root(workspace_root.clone());
        let identity = first
            .begin_gate_one(
                proposal,
                "create the report",
                &workspace_root,
                pins,
                PackSelection::None,
            )
            .unwrap()
            .clone();
        first.confirm(&identity.card_hash().unwrap()).unwrap();
        crate::eval_events::emit(
            Some(&events),
            serde_json::json!({
                "event": "tui_command_stop",
                "command": "/ultra-plan-run",
                "ok": false,
                "status": "failed",
                "assurance_level": "static",
                "final_acceptance_status": "incomplete",
                "effective_profile": "nextjs",
                "profile": "nextjs",
            }),
        );

        let mut restarted =
            BoundaryShell::new(confirmations, Some(events)).with_workspace_root(workspace_root);
        let restored = restore_repl_startup(&mut restarted);
        assert!(restored.identity().is_none());
        assert_eq!(restored.notices().len(), 1, "{:?}", restored.notices());
        assert!(!restored.notices()[0].contains('\n'));
        assert!(matches!(restarted.state(), BoundaryState::Collecting));
        assert!(restarted.active_profile.is_none());
        assert!(restarted.confirmed_declared_verify.is_empty());
    }

    #[test]
    fn state_written_by_the_current_confirm_and_stop_code_reads_as_the_old_state() {
        let temp = tempfile::tempdir().unwrap();
        let workspace_root = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace_root).unwrap();
        let workspace_root = workspace_root.canonicalize().unwrap();
        let events = workspace_root.join(".commandagent/runs/old-run/events.jsonl");
        std::fs::create_dir_all(events.parent().unwrap()).unwrap();
        let mut config = crate::config::Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            workspace_root.to_str().unwrap(),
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
        config.state_dir = temp.path().join("state");
        config.eval_events_path = Some(events.clone());
        config.profile = "ingest".to_string();
        let confirmations = config.state_dir.join("boundary-confirmations");
        let proposal = RouteProposal {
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
        };
        let pins = ExecutionPins {
            planner_provider: "ollama".to_string(),
            planner_model: "planner".to_string(),
            executor_provider: "ollama".to_string(),
            executor_model: "executor".to_string(),
            preset: "profile".to_string(),
            think: None,
            openai_compatible_base_url: None,
            openai_compatible_context_budget: None,
        };
        let restart_proposal = proposal.clone();
        let restart_pins = pins.clone();
        let mut shell = BoundaryShell::new(confirmations.clone(), Some(events.clone()))
            .with_workspace_root(workspace_root.clone());
        let identity = shell
            .begin_gate_one(
                proposal,
                "create the report",
                &workspace_root,
                pins,
                PackSelection::None,
            )
            .unwrap()
            .clone();
        let card_hash = identity.card_hash().unwrap();
        shell.confirm(&card_hash).unwrap();
        let result: anyhow::Result<String> = Ok("done".to_string());
        crate::tui::slash::emit_tui_command_stop(&config, "/ultra-plan-run", &result);
        let record =
            confirmations.join(format!("{}.json", card_hash.trim_start_matches("sha256:")));
        let record_bytes = std::fs::read(&record).unwrap();
        assert!(String::from_utf8_lossy(&record_bytes).contains("\"schema_version\": 1"));

        let mut old_stream_shell = BoundaryShell::new(confirmations.clone(), Some(events.clone()))
            .with_workspace_root(workspace_root.clone());
        let restored = restore_repl_startup(&mut old_stream_shell);
        assert_eq!(restored.identity(), Some(&identity));
        assert!(restored.notices().is_empty(), "{:?}", restored.notices());

        let new_events = workspace_root.join(".commandagent/runs/new-run/events.jsonl");
        let mut new_shell = BoundaryShell::new(confirmations, Some(new_events))
            .with_workspace_root(workspace_root.clone());
        let restored = restore_repl_startup(&mut new_shell);
        assert!(restored.identity().is_none());
        assert!(restored.notices().is_empty(), "{:?}", restored.notices());
        assert!(matches!(new_shell.state(), BoundaryState::Collecting));
        new_shell
            .begin_gate_one(
                restart_proposal,
                "a fresh request",
                &workspace_root,
                restart_pins,
                PackSelection::None,
            )
            .unwrap();
        assert_eq!(std::fs::read(&record).unwrap(), record_bytes);
    }
}
