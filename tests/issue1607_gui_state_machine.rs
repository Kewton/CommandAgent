//! Issue #1607: the GUI server's shared boundary-shell paths do not change,
//! and shared refusals never print internal boundary state.

use std::path::{Path, PathBuf};

use commandagent::planner::adjudication::contract::IntentId;
use commandagent::planner::pack::catalog::PackLocator;
use commandagent::planner::profile::ProfileId;
use commandagent::tui::boundary_shell::ambiguity::{
    ClassifierProvenance, ProposalStatus, RouteProposal,
};
use commandagent::tui::boundary_shell::confirmation::{
    ConfirmationIdentity, ExecutionPins, PackSelection,
};
use commandagent::tui::boundary_shell::family_catalog::TaskFamilyId;
use commandagent::tui::boundary_shell::next_request::refusal_is_typed_unknown;
use commandagent::tui::boundary_shell::presentation::render_gate_one_for_gui;
use commandagent::tui::boundary_shell::route::{RouteBasis, RouteCandidate};
use commandagent::tui::boundary_shell::{BoundaryShell, BoundaryState};
use serde_json::json;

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

fn workspace(root: &Path) -> PathBuf {
    let path = root.join("workspace");
    std::fs::create_dir_all(&path).unwrap();
    path.canonicalize().unwrap()
}

fn gui_gate_one(
    root: &Path,
    workspace: &Path,
    events: &Path,
) -> (BoundaryShell, ConfirmationIdentity) {
    let locator = PackLocator::new(env!("CARGO_MANIFEST_DIR"));
    let mut shell = BoundaryShell::new(
        root.join("state/boundary-confirmations"),
        Some(events.to_path_buf()),
    )
    .with_workspace_root(workspace.to_path_buf());
    let identity = shell
        .begin_gate_one_with_locator_and_recovery(
            proposal(),
            "create the report",
            workspace,
            pins(),
            PackSelection::None,
            commandagent::tui::boundary_shell::GateOneOptions {
                locator: Some(&locator),
                recovery_plan_auto_runs: 0,
            },
        )
        .unwrap()
        .clone();
    let card = render_gate_one_for_gui(&identity, &locator).unwrap();
    assert!(card.contains("Gate 1"), "{card}");
    assert!(matches!(
        shell.state(),
        BoundaryState::AwaitingConfirmation { .. }
    ));
    (shell, identity)
}

fn emit_stop(events: &Path, ok: bool) {
    let (status, assurance, final_acceptance, reason) = if ok {
        ("completed", "full", "full_success", "completed")
    } else {
        ("failed", "static", "incomplete", "fixture failure")
    };
    commandagent::eval_events::emit(
        Some(events),
        json!({
            "event": "tui_command_stop",
            "lifecycle_stage": "tui_command",
            "command": "/ultra-plan-run",
            "ok": ok,
            "status": status,
            "assurance_level": assurance,
            "final_acceptance_status": final_acceptance,
            "effective_profile": "ingest",
            "profile": "ingest",
            "stop_reason": reason,
        }),
    );
}

#[test]
fn gui_proposal_confirm_and_restore_paths_are_unchanged() {
    for ok in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let workspace = workspace(temp.path());
        let events = workspace.join(".commandagent/runs/run-1/events.jsonl");
        let (mut shell, identity) = gui_gate_one(temp.path(), &workspace, &events);
        assert!(shell.dispatch(|_| Ok("must not run".to_string())).is_err());
        let hash = identity.card_hash().unwrap();
        shell.confirm(&hash).unwrap();
        assert_eq!(shell.dispatch(|_| Ok("done".to_string())).unwrap(), "done");
        emit_stop(&events, ok);

        let mut restored = BoundaryShell::new(
            temp.path().join("state/boundary-confirmations"),
            Some(events.clone()),
        )
        .with_workspace_root(workspace.clone());
        let identity2 = restored.restore_latest_terminal().unwrap().unwrap();
        assert_eq!(
            identity2.card_hash().unwrap(),
            identity.card_hash().unwrap()
        );
        if ok {
            assert!(matches!(
                restored.state(),
                BoundaryState::AcceptanceReady(_)
            ));
            assert_eq!(restored.directive_gate("run-1").unwrap(), "gate_3");
        } else {
            assert!(matches!(restored.state(), BoundaryState::FailureReady(_)));
            assert_eq!(restored.directive_gate("run-1").unwrap(), "gate_4");
        }

        // The shared begin entry keeps refusing a restored terminal, now without
        // printing the state or blaming the request.
        let error = restored
            .begin_gate_one(
                proposal(),
                "a new request",
                &workspace,
                pins(),
                PackSelection::None,
            )
            .unwrap_err();
        let text = error.to_string();
        assert!(!text.contains("FailureReady("), "{text}");
        assert!(!text.contains("AcceptanceReady("), "{text}");
        assert!(!text.contains("TerminalPresentation"), "{text}");
        assert!(!text.contains("card_hash:"), "{text}");
        assert!(!text.contains("correct or clarify"), "{text}");
        assert!(!refusal_is_typed_unknown(&error), "{text}");
        assert!(matches!(
            restored.state(),
            BoundaryState::AcceptanceReady(_) | BoundaryState::FailureReady(_)
        ));
    }
}

#[test]
fn typed_unknown_is_a_typed_refusal_without_state_text() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = workspace(temp.path());
    let mut shell = BoundaryShell::new(temp.path().join("state/boundary-confirmations"), None)
        .with_workspace_root(workspace.clone());
    let mut proposal = proposal();
    proposal.selected = None;
    let error = shell
        .begin_gate_one(
            proposal,
            "create the report",
            &workspace,
            pins(),
            PackSelection::None,
        )
        .unwrap_err();
    assert!(refusal_is_typed_unknown(&error));
    assert!(
        error
            .to_string()
            .contains("typed unknown route requires human correction before Gate 1")
    );
    assert!(!error.to_string().contains("FailureReady("));
    assert!(!error.to_string().contains("AcceptanceReady("));
    assert!(!error.to_string().contains("card_hash:"));
}
