use std::path::Path;

use commandagent::planner::adjudication::contract::IntentId;
use commandagent::planner::profile::ProfileId;
use commandagent::tui::boundary_shell::ambiguity::{
    ClassifierProvenance, ProposalStatus, RouteProposal,
};
use commandagent::tui::boundary_shell::confirmation::{ExecutionPins, PackSelection};
use commandagent::tui::boundary_shell::directive::follow_up_scope::{
    FollowUpPermission, FollowUpScope, FollowUpVerdictState, capture_baseline,
    evaluate_host_verdict, verify_workspace,
};
use commandagent::tui::boundary_shell::family_catalog::TaskFamilyId;
use commandagent::tui::boundary_shell::route::{RouteBasis, RouteCandidate};
use commandagent::tui::boundary_shell::sheet;
use commandagent::tui::boundary_shell::{BoundaryShell, BoundaryState};
use serde_json::{Value, json};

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

fn write_full_stop(events: &Path) {
    std::fs::write(
        events,
        "{\"event\":\"tui_command_stop\",\"ok\":true,\"status\":\"completed\",\"assurance_level\":\"full\",\"final_acceptance_status\":\"full_success\",\"effective_profile\":\"ingest\",\"profile\":\"ingest\"}\n",
    )
    .unwrap();
}

fn emit_full_follow_up_stop(events: &Path) {
    commandagent::eval_events::emit(
        Some(events),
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
}

fn gate_three_shell(
    root: &Path,
    events: &Path,
) -> (
    BoundaryShell,
    commandagent::tui::boundary_shell::confirmation::ConfirmationIdentity,
) {
    write_full_stop(events);
    let mut shell = BoundaryShell::new(
        root.join("boundary-confirmations"),
        Some(events.to_path_buf()),
    );
    let identity = shell
        .begin_gate_one(
            proposal(),
            "create an ingest report",
            root,
            pins(),
            PackSelection::None,
        )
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

fn event_lines(events: &Path) -> Vec<Value> {
    std::fs::read_to_string(events)
        .unwrap()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn event_index(events: &[Value], name: &str) -> usize {
    events
        .iter()
        .position(|event| event.get("event").and_then(Value::as_str) == Some(name))
        .unwrap_or_else(|| panic!("missing event {name}"))
}

#[test]
fn follow_up_host_verdict_lists_changed_files_before_the_existing_end_event() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let events = root.join("events.jsonl");
    let (mut shell, identity) = gate_three_shell(root, &events);
    std::fs::create_dir_all(root.join("src/greet")).unwrap();
    std::fs::write(root.join("README.md"), "old example\n").unwrap();
    std::fs::write(root.join("src/greet/main.py"), "print('stable')\n").unwrap();
    let program_before = std::fs::read(root.join("src/greet/main.py")).unwrap();

    let directive = shell
        .begin_directive(
            "README.md に使い方の例を 1 つ追加してください。",
            "run-001",
            1,
        )
        .unwrap()
        .clone();
    assert_eq!(directive.artifact().issued_gate, "gate_3");
    shell.confirm_directive(directive.hash()).unwrap();
    let continuation = shell
        .prepare_confirmed_continuation(root, &events, &identity, &directive)
        .unwrap();

    let closure_root = root.to_path_buf();
    let closure_events = events.clone();
    let output = shell
        .dispatch_directive(&continuation, || {
            std::fs::write(closure_root.join("README.md"), "old example\n\nusage\n").unwrap();
            emit_full_follow_up_stop(&closure_events);
            Ok("modified".to_string())
        })
        .unwrap();
    assert_eq!(output, "modified");
    assert_eq!(
        std::fs::read(root.join("src/greet/main.py")).unwrap(),
        program_before
    );

    let recorded = event_lines(&events);
    let started = event_index(&recorded, "human_directive_continuation_started");
    let verdict = event_index(&recorded, "follow_up_host_verdict");
    let stopped = event_index(&recorded, "human_directive_continuation_stopped");
    assert_eq!(
        recorded[started]["host_verdict_required"],
        Value::Bool(true)
    );
    assert!(verdict > started && verdict < stopped, "{recorded:?}");
    assert_eq!(recorded[verdict]["ok"], Value::Bool(true));
    assert_eq!(
        recorded[verdict]["verdict"],
        Value::String("passed".to_string())
    );
    assert_eq!(recorded[verdict]["changed_files"], json!(["README.md"]));
    assert_eq!(recorded[verdict]["changes"][0]["change"], "modified");
    let check_ids = identity.contract_checks.clone();
    assert_eq!(
        recorded[verdict]["check_results"].as_array().unwrap().len(),
        check_ids.len()
    );
    assert!(
        recorded[verdict]["check_results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|check| check["result"] == "passed"),
        "{recorded:?}"
    );

    let (sheet, _) = sheet::generate_with_outcome(&identity, Some(&events), true).unwrap();
    assert!(sheet.full);
    assert!(sheet.markdown.contains("## 6. Follow-up host verdict"));
    assert!(sheet.markdown.contains("README.md"));
    assert!(sheet.markdown.contains("modified"));

    let session = commandagent::tui::boundary_shell::directive_session::load_for_target(
        &root.join("boundary-sessions"),
        "run-001",
    )
    .unwrap();
    let result = session.session().rounds[0]
        .result
        .as_ref()
        .expect("recorded result");
    assert_eq!(result.verdict, "passed");
    assert_eq!(result.stop_reason, "completed");

    let mut restored =
        BoundaryShell::new(root.join("boundary-confirmations"), Some(events.clone()));
    let restored_identity = restored.restore_latest_terminal().unwrap().unwrap();
    assert_eq!(restored_identity.profile, identity.profile);
    assert!(matches!(
        restored.state(),
        BoundaryState::AcceptanceReady(_)
    ));
}

#[test]
fn follow_up_host_verdict_failure_lists_changed_files_and_never_reports_success() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let events = root.join("events.jsonl");
    let (mut shell, identity) = gate_three_shell(root, &events);
    std::fs::create_dir_all(root.join("src/greet")).unwrap();
    std::fs::write(root.join("README.md"), "old\n").unwrap();
    std::fs::write(root.join("src/greet/main.py"), "print('one')\n").unwrap();
    let directive = shell
        .begin_directive(
            "README.md に使い方の例を 1 つ追加してください。",
            "run-001",
            1,
        )
        .unwrap()
        .clone();
    shell.confirm_directive(directive.hash()).unwrap();
    let continuation = shell
        .prepare_confirmed_continuation(root, &events, &identity, &directive)
        .unwrap();

    let closure_root = root.to_path_buf();
    let error = shell
        .dispatch_directive(&continuation, || {
            std::fs::write(
                closure_root.join("src/greet/main.py"),
                "print('rewritten')\n",
            )
            .unwrap();
            Ok("modified".to_string())
        })
        .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("files changed since follow-up start: src/greet/main.py"),
        "{message}"
    );

    let recorded = event_lines(&events);
    let verdict = event_index(&recorded, "follow_up_host_verdict");
    let stopped = event_index(&recorded, "human_directive_continuation_stopped");
    assert!(verdict < stopped);
    assert_eq!(recorded[verdict]["ok"], Value::Bool(false));
    assert_eq!(recorded[verdict]["verdict"], "failed");
    assert_eq!(
        recorded[verdict]["changed_files"],
        json!(["src/greet/main.py"])
    );
    assert_eq!(recorded[stopped]["ok"], Value::Bool(false));

    let (sheet, _) = sheet::generate_with_outcome(&identity, Some(&events), true).unwrap();
    assert!(!sheet.full);
    assert!(sheet.markdown.contains("- Status: failed"));
    assert!(
        sheet
            .section5
            .as_deref()
            .is_some_and(|reason| reason.contains("src/greet/main.py")),
        "{sheet:?}"
    );

    let session = commandagent::tui::boundary_shell::directive_session::load_for_target(
        &root.join("boundary-sessions"),
        "run-001",
    )
    .unwrap();
    let result = session.session().rounds[0]
        .result
        .as_ref()
        .expect("recorded result");
    assert_eq!(result.verdict, "failed");
    assert!(
        result.stop_reason.contains("src/greet/main.py"),
        "{result:?}"
    );

    let mut restored =
        BoundaryShell::new(root.join("boundary-confirmations"), Some(events.clone()));
    restored.restore_latest_terminal().unwrap().unwrap();
    assert!(matches!(restored.state(), BoundaryState::FailureReady(_)));
}

#[test]
fn sheet_reports_verdict_pending_between_child_stop_and_host_verdict() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let events = root.join("events.jsonl");
    let (_shell, identity) = gate_three_shell(root, &events);
    commandagent::eval_events::emit(
        Some(&events),
        json!({
            "event": "human_directive_continuation_started",
            "directive_hash": format!("sha256:{}", "a".repeat(64)),
            "directive_round": 1,
            "directive_target_run_id": "run-001",
            "continuation_plan_path": ".commandagent/plans/directive-round-1-fixture.yaml",
            "same_workspace": true,
            "host_verdict_required": true,
        }),
    );
    emit_full_follow_up_stop(&events);

    let projection =
        commandagent::tui::boundary_shell::directive::follow_up_scope::project_follow_up_from_path(
            Some(&events),
        )
        .unwrap();
    assert_eq!(projection.state, FollowUpVerdictState::Pending);
    let (sheet, _) = sheet::generate_with_outcome(&identity, Some(&events), true).unwrap();
    assert!(!sheet.full);
    assert!(sheet.markdown.contains("- Status: verdict_pending"));
    assert_eq!(sheet.section5.as_deref(), Some("verdict_pending"));
}

#[test]
fn only_these_files_marks_out_of_target_changes_before_starting_the_follow_up() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let state_root = root.join("state");
    std::fs::create_dir_all(root.join("src/greet")).unwrap();
    std::fs::write(root.join("README.md"), "old\n").unwrap();
    std::fs::write(root.join("src/greet/main.py"), "print('one')\n").unwrap();
    let events = root.join("events.jsonl");
    write_full_stop(&events);
    let scope = FollowUpScope::only_these_files(["README.md".to_string()]).unwrap();
    let hash = format!("sha256:{}", "b".repeat(64));
    let baseline = capture_baseline(
        root,
        &state_root,
        &hash,
        1,
        "run-001",
        scope.clone(),
        Some(&events),
    )
    .unwrap();
    std::fs::write(root.join("README.md"), "new\n").unwrap();
    std::fs::write(root.join("src/greet/main.py"), "print('rewritten')\n").unwrap();

    let comparison = verify_workspace(root, &baseline, Default::default()).unwrap();
    assert_eq!(
        comparison.diff.changed_files,
        vec!["README.md".to_string(), "src/greet/main.py".to_string()]
    );
    assert_eq!(
        comparison.diff.out_of_target_files,
        vec!["src/greet/main.py".to_string()]
    );

    let verdict = evaluate_host_verdict(
        root,
        &baseline,
        true,
        Some("modified".to_string()),
        None,
        None,
        Ok(()),
        &["N1".to_string()],
        Default::default(),
    );
    assert!(!verdict.passed);
    assert_eq!(verdict.diff.out_of_target_files, vec!["src/greet/main.py"]);
    assert!(
        verdict
            .stop_reason
            .contains("src/greet/main.py [out-of-target]")
    );
    assert!(
        verdict
            .error_message
            .contains("src/greet/main.py [out-of-target]")
    );
    assert_eq!(verdict.check_results[0].result, "passed");
    assert_eq!(scope.permission, FollowUpPermission::OnlyTheseFiles);
}

#[test]
fn prepare_refuses_before_starting_when_the_follow_up_snapshot_exceeds_the_file_limit() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let events = root.join("events.jsonl");
    let (mut shell, identity) = gate_three_shell(root, &events);
    let directive = shell
        .begin_directive("README.md に使い方の例を追加", "run-001", 1)
        .unwrap()
        .clone();
    shell.confirm_directive(directive.hash()).unwrap();
    let bulk = root.join("bulk");
    std::fs::create_dir_all(&bulk).unwrap();
    for index in 0..4097 {
        std::fs::write(bulk.join(format!("file-{index}.txt")), "").unwrap();
    }
    let error = shell
        .prepare_confirmed_continuation(root, &events, &identity, &directive)
        .unwrap_err();
    assert!(
        error.to_string().contains("file count limit of 4096"),
        "{error}"
    );
    let plan_path = root.join(".commandagent/plans").join(format!(
        "directive-round-1-{}.yaml",
        &directive.hash().trim_start_matches("sha256:")[..12]
    ));
    assert!(!plan_path.exists());
}
