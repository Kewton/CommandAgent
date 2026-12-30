use std::path::{Path, PathBuf};

use commandagent::planner::adjudication::contract::IntentId;
use commandagent::planner::profile::ProfileId;
use commandagent::tui::boundary_shell::ambiguity::{
    ClassifierProvenance, ProposalStatus, RouteProposal,
};
use commandagent::tui::boundary_shell::confirmation::{
    ConfirmationIdentity, ExecutionPins, PackSelection,
};
use commandagent::tui::boundary_shell::family_catalog::TaskFamilyId;
use commandagent::tui::boundary_shell::restore::restore_repl_startup;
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

fn workspace(root: &Path, name: &str) -> PathBuf {
    let path = root.join(name);
    std::fs::create_dir_all(&path).unwrap();
    path.canonicalize().unwrap()
}

fn run_events(workspace: &Path, run_id: &str) -> PathBuf {
    workspace
        .join(".commandagent/runs")
        .join(run_id)
        .join("events.jsonl")
}

fn shell(confirmations: &Path, events: &Path, workspace: &Path) -> BoundaryShell {
    BoundaryShell::new(confirmations.to_path_buf(), Some(events.to_path_buf()))
        .with_workspace_root(workspace.to_path_buf())
}

fn confirm_run(
    shell: &mut BoundaryShell,
    workspace: &Path,
    request: &str,
) -> (ConfirmationIdentity, String) {
    let identity = shell
        .begin_gate_one(proposal(), request, workspace, pins(), PackSelection::None)
        .unwrap()
        .clone();
    let card_hash = identity.card_hash().unwrap();
    shell.confirm(&card_hash).unwrap();
    (identity, card_hash)
}

fn emit_stop(events: &Path, command: &str, ok: bool, profile: &str) {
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
            "command": command,
            "ok": ok,
            "status": status,
            "assurance_level": assurance,
            "final_acceptance_status": final_acceptance,
            "effective_profile": profile,
            "profile": profile,
            "stop_reason": reason,
        }),
    );
}

fn emit_route_confirmed(events: &Path, card_hash: &str, confirmation_record: &Path) {
    commandagent::eval_events::emit(
        Some(events),
        json!({
            "event": "route_confirmed",
            "profile": "ingest",
            "intent": "create",
            "task_family": "list",
            "card_hash": card_hash,
            "confirmation_record": confirmation_record,
        }),
    );
}

fn record_path(confirmations: &Path, card_hash: &str) -> PathBuf {
    confirmations.join(format!("{}.json", card_hash.trim_start_matches("sha256:")))
}

fn assert_new_gate_one_starts(shell: &mut BoundaryShell, workspace: &Path, request: &str) {
    let identity = shell
        .begin_gate_one(proposal(), request, workspace, pins(), PackSelection::None)
        .unwrap()
        .clone();
    assert_eq!(identity.request, request);
    let card_hash = identity.card_hash().unwrap();
    assert!(matches!(
        shell.state(),
        BoundaryState::AwaitingConfirmation { card_hash: pending, .. } if pending == &card_hash
    ));
}

#[test]
fn repl_startup_after_a_confirmed_run_starts_collecting_in_the_same_and_another_folder() {
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().join("state");
    let confirmations = state.join("boundary-confirmations");
    let first_folder = workspace(temp.path(), "first");
    let old_events = run_events(&first_folder, "old-run");
    let mut first = shell(&confirmations, &old_events, &first_folder);
    let (identity, _hash) = confirm_run(&mut first, &first_folder, "create the first report");
    emit_stop(&old_events, "/ultra-plan-run", false, &identity.profile);

    let same_events = run_events(&first_folder, "new-run-same-folder");
    let mut restarted = shell(&confirmations, &same_events, &first_folder);
    let restored = restore_repl_startup(&mut restarted);
    assert!(restored.identity().is_none());
    assert!(restored.notices().is_empty(), "{:?}", restored.notices());
    assert!(matches!(restarted.state(), BoundaryState::Collecting));
    assert_new_gate_one_starts(&mut restarted, &first_folder, "a new request");

    let other_folder = workspace(temp.path(), "other");
    let other_events = run_events(&other_folder, "new-run-other-folder");
    let mut other = shell(&confirmations, &other_events, &other_folder);
    let restored = restore_repl_startup(&mut other);
    assert!(restored.identity().is_none());
    assert!(restored.notices().is_empty(), "{:?}", restored.notices());
    assert!(matches!(other.state(), BoundaryState::Collecting));
    assert_new_gate_one_starts(&mut other, &other_folder, "another new request");
}

#[test]
fn repl_startup_restores_a_full_run_that_belongs_to_the_current_stream() {
    let temp = tempfile::tempdir().unwrap();
    let confirmations = temp.path().join("state/boundary-confirmations");
    let root = workspace(temp.path(), "workspace");
    let events = run_events(&root, "run-1");
    let mut first = shell(&confirmations, &events, &root);
    let (identity, _) = confirm_run(&mut first, &root, "create the report");
    emit_stop(&events, "/ultra-plan-run", true, &identity.profile);

    let mut restarted = shell(&confirmations, &events, &root);
    let restored = restore_repl_startup(&mut restarted);
    assert_eq!(restored.identity(), Some(&identity));
    assert!(restored.notices().is_empty(), "{:?}", restored.notices());
    assert!(matches!(
        restarted.state(),
        BoundaryState::AcceptanceReady(_)
    ));
}

#[test]
fn repl_startup_restores_a_failed_run_that_belongs_to_the_current_stream() {
    let temp = tempfile::tempdir().unwrap();
    let confirmations = temp.path().join("state/boundary-confirmations");
    let root = workspace(temp.path(), "workspace");
    let events = run_events(&root, "run-1");
    let mut first = shell(&confirmations, &events, &root);
    let (identity, _) = confirm_run(&mut first, &root, "create the report");
    emit_stop(&events, "/ultra-plan-run", false, &identity.profile);

    let mut restarted = shell(&confirmations, &events, &root);
    let restored = restore_repl_startup(&mut restarted);
    assert_eq!(restored.identity(), Some(&identity));
    assert!(restored.notices().is_empty(), "{:?}", restored.notices());
    assert!(matches!(restarted.state(), BoundaryState::FailureReady(_)));
}

#[test]
fn repl_startup_restores_nothing_for_an_interrupted_run() {
    let temp = tempfile::tempdir().unwrap();
    let confirmations = temp.path().join("state/boundary-confirmations");
    let root = workspace(temp.path(), "workspace");
    let events = run_events(&root, "run-1");
    let mut first = shell(&confirmations, &events, &root);
    let (_identity, _) = confirm_run(&mut first, &root, "create the report");

    let mut restarted = shell(&confirmations, &events, &root);
    let restored = restore_repl_startup(&mut restarted);
    assert!(restored.identity().is_none());
    assert!(restored.notices().is_empty(), "{:?}", restored.notices());
    assert!(matches!(restarted.state(), BoundaryState::Collecting));
}

#[test]
fn repl_startup_ignores_a_stop_before_the_last_confirmed_run() {
    let temp = tempfile::tempdir().unwrap();
    let confirmations = temp.path().join("state/boundary-confirmations");
    let root = workspace(temp.path(), "workspace");
    let events = run_events(&root, "run-1");
    let mut first = shell(&confirmations, &events, &root);
    let (identity, _) = confirm_run(&mut first, &root, "run A");
    emit_stop(&events, "/ultra-plan-run", false, &identity.profile);

    let mut second = shell(&confirmations, &events, &root);
    let (_identity_b, _) = confirm_run(&mut second, &root, "run B");

    let mut restarted = shell(&confirmations, &events, &root);
    let restored = restore_repl_startup(&mut restarted);
    assert!(restored.identity().is_none());
    assert!(restored.notices().is_empty(), "{:?}", restored.notices());
    assert!(matches!(restarted.state(), BoundaryState::Collecting));
}

#[test]
fn repl_startup_ignores_a_confirmation_followed_only_by_a_model_probe_stop() {
    let temp = tempfile::tempdir().unwrap();
    let confirmations = temp.path().join("state/boundary-confirmations");
    let root = workspace(temp.path(), "workspace");
    let events = run_events(&root, "run-1");
    let mut first = shell(&confirmations, &events, &root);
    let (identity, _) = confirm_run(&mut first, &root, "create the report");
    emit_stop(&events, "/model-probe", true, &identity.profile);

    let mut restarted = shell(&confirmations, &events, &root);
    let restored = restore_repl_startup(&mut restarted);
    assert!(restored.identity().is_none());
    assert!(restored.notices().is_empty(), "{:?}", restored.notices());
    assert!(matches!(restarted.state(), BoundaryState::Collecting));
}

#[test]
fn repl_startup_rejects_noncanonical_card_hashes_and_never_uses_the_event_path() {
    let temp = tempfile::tempdir().unwrap();
    let confirmations = temp.path().join("state/boundary-confirmations");
    let root = workspace(temp.path(), "workspace");
    let real_events = run_events(&root, "real");
    let mut first = shell(&confirmations, &real_events, &root);
    let (identity, real_hash) = confirm_run(&mut first, &root, "real request");

    for bad_hash in ["sha256:../../../outside", "sha256:abc", "not-a-card-hash"] {
        let events = root.join(format!("bad-{}.jsonl", bad_hash.len()));
        let _ = std::fs::remove_file(&events);
        emit_route_confirmed(&events, bad_hash, &record_path(&confirmations, &real_hash));
        emit_stop(&events, "/ultra-plan-run", false, &identity.profile);
        let mut restarted = shell(&confirmations, &events, &root);
        let restored = restore_repl_startup(&mut restarted);
        assert!(restored.identity().is_none(), "{bad_hash}");
        assert!(restored.notices().is_empty(), "{:?}", restored.notices());
        assert!(matches!(restarted.state(), BoundaryState::Collecting));
    }

    let other_root = workspace(temp.path(), "other");
    let other_events = run_events(&other_root, "other");
    let mut other_shell = shell(&confirmations, &other_events, &other_root);
    let (other_identity, other_hash) = confirm_run(&mut other_shell, &other_root, "other request");
    assert_ne!(identity, other_identity);

    let forged_events = root.join("forged.jsonl");
    emit_route_confirmed(
        &forged_events,
        &real_hash,
        &record_path(&confirmations, &other_hash),
    );
    emit_stop(&forged_events, "/ultra-plan-run", false, &identity.profile);
    let mut restarted = shell(&confirmations, &forged_events, &root);
    let restored = restore_repl_startup(&mut restarted);
    assert_eq!(restored.identity(), Some(&identity));
    assert!(matches!(restarted.state(), BoundaryState::FailureReady(_)));
}

#[test]
fn repl_startup_restores_nothing_when_the_workspace_differs() {
    let temp = tempfile::tempdir().unwrap();
    let confirmations = temp.path().join("state/boundary-confirmations");
    let first_root = workspace(temp.path(), "first");
    let other_root = workspace(temp.path(), "other");
    let events = run_events(&first_root, "run-1");
    let mut first = shell(&confirmations, &events, &first_root);
    let (identity, _) = confirm_run(&mut first, &first_root, "create the report");
    emit_stop(&events, "/ultra-plan-run", false, &identity.profile);

    let mut restarted = shell(&confirmations, &events, &other_root);
    let restored = restore_repl_startup(&mut restarted);
    assert!(restored.identity().is_none());
    assert!(restored.notices().is_empty(), "{:?}", restored.notices());
    assert!(matches!(restarted.state(), BoundaryState::Collecting));

    let mut same = shell(&confirmations, &events, &first_root);
    let restored = restore_repl_startup(&mut same);
    assert_eq!(restored.identity(), Some(&identity));
}

#[test]
fn repl_startup_reports_an_owning_record_error_in_one_line_and_leaves_collecting() {
    let temp = tempfile::tempdir().unwrap();
    let confirmations = temp.path().join("state/boundary-confirmations");
    let root = workspace(temp.path(), "workspace");
    let events = run_events(&root, "run-1");
    let mut first = shell(&confirmations, &events, &root);
    let (_identity, _) = confirm_run(&mut first, &root, "create the report");
    emit_stop(&events, "/ultra-plan-run", false, "nextjs");

    let mut restarted = shell(&confirmations, &events, &root);
    let restored = restore_repl_startup(&mut restarted);
    assert!(restored.identity().is_none());
    assert_eq!(restored.notices().len(), 1, "{:?}", restored.notices());
    assert!(!restored.notices()[0].contains('\n'));
    assert!(matches!(restarted.state(), BoundaryState::Collecting));

    emit_stop(&events, "/ultra-plan-run", false, "ingest");
    let restored = restore_repl_startup(&mut restarted);
    assert!(restored.identity().is_some());
    assert!(restored.notices().is_empty(), "{:?}", restored.notices());
    assert!(matches!(restarted.state(), BoundaryState::FailureReady(_)));
}

#[test]
fn repl_startup_reports_many_damaged_records_once_and_never_deletes_them() {
    let temp = tempfile::tempdir().unwrap();
    let confirmations = temp.path().join("state/boundary-confirmations");
    std::fs::create_dir_all(&confirmations).unwrap();
    let first_bad = confirmations.join(format!("{}.json", "a".repeat(64)));
    let second_bad = confirmations.join(format!("{}.json", "b".repeat(64)));
    let first_bytes = b"{broken secret-shaped content".to_vec();
    let second_bytes = b"not json either".to_vec();
    std::fs::write(&first_bad, &first_bytes).unwrap();
    std::fs::write(&second_bad, &second_bytes).unwrap();

    let root = workspace(temp.path(), "workspace");
    let events = run_events(&root, "new-run");
    let mut restarted = shell(&confirmations, &events, &root);
    let restored = restore_repl_startup(&mut restarted);
    assert!(restored.identity().is_none());
    assert_eq!(restored.notices().len(), 1, "{:?}", restored.notices());
    let notice = &restored.notices()[0];
    assert!(
        notice.contains("2 damaged confirmation records"),
        "{notice}"
    );
    assert!(notice.contains(first_bad.to_str().unwrap()), "{notice}");
    assert!(!notice.contains(second_bad.to_str().unwrap()), "{notice}");
    assert!(!notice.contains("broken"), "{notice}");
    assert!(!notice.contains('\n'), "{notice}");
    assert_eq!(std::fs::read(&first_bad).unwrap(), first_bytes);
    assert_eq!(std::fs::read(&second_bad).unwrap(), second_bytes);
    assert!(first_bad.exists() && second_bad.exists());
    assert!(matches!(restarted.state(), BoundaryState::Collecting));
    assert_new_gate_one_starts(&mut restarted, &root, "after damaged records");
}

#[test]
fn repl_startup_handles_a_damaged_owning_record_and_reconfirm_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let confirmations = temp.path().join("state/boundary-confirmations");
    let root = workspace(temp.path(), "workspace");
    let old_events = run_events(&root, "old-run");
    let mut first = shell(&confirmations, &old_events, &root);
    let (identity, card_hash) = confirm_run(&mut first, &root, "create the report");
    let damaged_path = record_path(&confirmations, &card_hash);
    let damaged_bytes = b"{broken".to_vec();
    std::fs::write(&damaged_path, &damaged_bytes).unwrap();
    emit_stop(&old_events, "/ultra-plan-run", false, &identity.profile);

    let new_events = run_events(&root, "new-run");
    let mut restarted = shell(&confirmations, &new_events, &root);
    let restored = restore_repl_startup(&mut restarted);
    assert!(restored.identity().is_none());
    assert_eq!(restored.notices().len(), 1, "{:?}", restored.notices());
    let notice = &restored.notices()[0];
    assert!(notice.contains("1 damaged confirmation record"), "{notice}");
    assert!(notice.contains(damaged_path.to_str().unwrap()), "{notice}");
    assert!(!notice.contains("broken"), "{notice}");
    assert!(!notice.contains('\n'), "{notice}");
    assert_eq!(std::fs::read(&damaged_path).unwrap(), damaged_bytes);
    assert!(matches!(restarted.state(), BoundaryState::Collecting));

    let pending = restarted
        .begin_gate_one(
            proposal(),
            "create the report",
            &root,
            pins(),
            PackSelection::None,
        )
        .unwrap()
        .clone();
    assert_eq!(pending, identity);
    assert!(restarted.confirm(&card_hash).is_err());
    assert_eq!(std::fs::read(&damaged_path).unwrap(), damaged_bytes);
    assert!(matches!(
        restarted.state(),
        BoundaryState::AwaitingConfirmation { .. }
    ));
    restarted.cancel_pending_confirmation().unwrap();
    assert!(matches!(restarted.state(), BoundaryState::Collecting));
}

#[test]
fn unchanged_restore_latest_terminal_still_errors_where_the_repl_entry_restores_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let confirmations = temp.path().join("state/boundary-confirmations");
    let root = workspace(temp.path(), "workspace");
    let old_events = run_events(&root, "old-run");
    let mut first = shell(&confirmations, &old_events, &root);
    let (identity, _) = confirm_run(&mut first, &root, "create the report");
    emit_stop(&old_events, "/ultra-plan-run", false, &identity.profile);

    let new_events = run_events(&root, "new-run");
    let mut legacy = shell(&confirmations, &new_events, &root);
    let error = legacy
        .restore_latest_terminal()
        .expect_err("the unchanged base startup call must keep its terminal-evidence error");
    assert!(
        error
            .to_string()
            .contains("persisted boundary session has no terminal evidence"),
        "{error:#}"
    );
    assert!(matches!(legacy.state(), BoundaryState::Collecting));

    let mut repl = shell(&confirmations, &new_events, &root);
    let restored = restore_repl_startup(&mut repl);
    assert!(restored.identity().is_none());
    assert!(restored.notices().is_empty(), "{:?}", restored.notices());
    assert!(matches!(repl.state(), BoundaryState::Collecting));
}

#[test]
fn repl_startup_reports_a_damaged_record_and_still_restores_its_valid_run() {
    let temp = tempfile::tempdir().unwrap();
    let confirmations = temp.path().join("state/boundary-confirmations");
    let root = workspace(temp.path(), "workspace");
    let events = run_events(&root, "run-1");
    let mut first = shell(&confirmations, &events, &root);
    let (identity, _) = confirm_run(&mut first, &root, "create the report");
    emit_stop(&events, "/ultra-plan-run", false, &identity.profile);
    let bad = confirmations.join(format!("{}.json", "c".repeat(64)));
    let bad_bytes = b"garbage".to_vec();
    std::fs::write(&bad, &bad_bytes).unwrap();

    let mut restarted = shell(&confirmations, &events, &root);
    let restored = restore_repl_startup(&mut restarted);
    assert_eq!(restored.identity(), Some(&identity));
    assert_eq!(restored.notices().len(), 1, "{:?}", restored.notices());
    assert!(restored.notices()[0].contains("1 damaged confirmation record"));
    assert!(!restored.notices()[0].contains("garbage"));
    assert_eq!(std::fs::read(&bad).unwrap(), bad_bytes);
    assert!(matches!(restarted.state(), BoundaryState::FailureReady(_)));
}
