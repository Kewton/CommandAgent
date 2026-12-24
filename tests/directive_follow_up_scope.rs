use std::path::Path;

use commandagent::planner::adjudication::contract::IntentId;
use commandagent::planner::profile::ProfileId;
use commandagent::planner::ultra_plan::parse_ultra_plan;
use commandagent::tui::boundary_shell::ambiguity::{
    ClassifierProvenance, ProposalStatus, RouteProposal,
};
use commandagent::tui::boundary_shell::confirmation::{ExecutionPins, PackSelection};
use commandagent::tui::boundary_shell::directive::follow_up_scope::{
    ACCEPTANCE_SNAPSHOT_MISMATCH_REASON, CheckAgainError, FollowUpPermission, FollowUpScope,
    FollowUpVerdictState, HostChildOutcome, PinnedContractChecks, SnapshotLimits, capture_baseline,
    emit_host_verdict, evaluate_host_verdict, load_baseline, load_check_again_records,
    run_check_again, verify_workspace,
};
use commandagent::tui::boundary_shell::directive_regression::freeze_from_full_with_workspace;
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

const CONTRACT_PATH: &str = ".commandagent/completion-contract-ultra-plan-run.json";

fn write_contract(
    workspace: &Path,
    required_paths: &[&str],
    verify_command: &str,
    script: Option<&str>,
) {
    std::fs::create_dir_all(workspace.join(".commandagent")).unwrap();
    if let Some(script) = script {
        std::fs::write(workspace.join("verify_check.py"), script).unwrap();
    }
    std::fs::write(
        workspace.join(CONTRACT_PATH),
        json!({
            "required_paths": required_paths,
            "verify_commands": [verify_command],
            "goal": "create an ingest report",
        })
        .to_string(),
    )
    .unwrap();
}

fn write_full_stop(events: &Path) {
    let workspace = events.parent().unwrap();
    write_contract(
        workspace,
        &[],
        "python3 verify_check.py",
        Some("print('ok')\n"),
    );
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
            "completion_contract_path": CONTRACT_PATH,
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
    )
    .with_workspace_root(root.to_path_buf());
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

fn event_position(events: &[Value], name: &str) -> usize {
    events
        .iter()
        .position(|event| event.get("event").and_then(Value::as_str) == Some(name))
        .unwrap_or_else(|| panic!("missing event {name}"))
}

fn pinned_for(root: &Path, events: &Path) -> PinnedContractChecks {
    let freeze = freeze_from_full_with_workspace(
        &root.join("state/boundary-regression-freezes"),
        root,
        events,
        "run-001",
        "ingest",
        "create",
        &["N1".to_string()],
    )
    .unwrap();
    freeze.artifact().pinned.clone()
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
    write_contract(
        root,
        &["README.md", "src/greet/main.py"],
        "python3 verify_check.py",
        Some("print('ok')\n"),
    );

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
    let pinned = continuation
        .regression_freeze
        .as_ref()
        .unwrap()
        .artifact()
        .pinned
        .clone();
    assert!(pinned.pin_error.is_none(), "{pinned:?}");
    assert!(pinned.contract.is_some());
    assert!(pinned.deliverables.contains(&"README.md".to_string()));
    assert!(
        pinned
            .deliverables
            .contains(&"src/greet/main.py".to_string())
    );
    assert!(pinned.check_file_hashes.contains_key("verify_check.py"));
    assert!(
        !pinned
            .check_file_hashes
            .contains_key(CONTRACT_PATH.trim_start_matches("./"))
    );

    let plan_text = std::fs::read_to_string(&continuation.plan_path).unwrap();
    let plan = parse_ultra_plan(&plan_text).unwrap();
    assert!(
        plan.phases[0]
            .prompt
            .contains("Follow-up permission: any file in the work folder may change"),
        "{}",
        plan.phases[0].prompt
    );
    assert!(
        plan.phases[1].prompt.contains(
            "The list may be truncated. If you changed other out-of-target files, restore them too."
        ),
        "{}",
        plan.phases[1].prompt
    );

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
    let started = event_position(&recorded, "human_directive_continuation_started");
    let verdict = event_position(&recorded, "follow_up_host_verdict");
    let stopped = event_position(&recorded, "human_directive_continuation_stopped");
    assert_eq!(
        recorded[started]["host_verdict_required"],
        Value::Bool(true)
    );
    assert_eq!(recorded[started]["follow_up_verdict_format"], 2);
    assert!(verdict > started && verdict < stopped, "{recorded:?}");
    assert_eq!(recorded[verdict]["ok"], Value::Bool(true));
    assert_eq!(
        recorded[verdict]["verdict"],
        Value::String("passed".to_string())
    );
    assert_eq!(recorded[verdict]["confirmed"], Value::Bool(true));
    assert_eq!(recorded[verdict]["changed_files"], json!(["README.md"]));
    assert_eq!(recorded[verdict]["changed_file_count"], 1);
    assert_eq!(recorded[verdict]["changes"][0]["change"], "modified");
    assert!(
        recorded[verdict]["check_results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "path:README.md" && item["result"] == "passed"),
        "{recorded:?}"
    );
    assert!(
        recorded[verdict]["check_results"]
            .as_array()
            .unwrap()
            .iter()
            .any(
                |item| item["id"] == "verify:python3 verify_check.py" && item["result"] == "passed"
            ),
        "{recorded:?}"
    );
    assert!(
        recorded[verdict]["check_results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["result"] == "passed"),
        "{recorded:?}"
    );
    assert_eq!(recorded[stopped]["ok"], Value::Bool(true));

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
fn documentation_only_follow_up_with_readme_scope_rejects_program_rewrite() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let events = root.join("events.jsonl");
    let (mut shell, identity) = gate_three_shell(root, &events);
    std::fs::create_dir_all(root.join("src/greet")).unwrap();
    std::fs::write(root.join("README.md"), "old example\n").unwrap();
    std::fs::write(root.join("src/greet/main.py"), "print('stable')\n").unwrap();
    let program_before = std::fs::read(root.join("src/greet/main.py")).unwrap();
    write_contract(
        root,
        &["README.md", "src/greet/main.py"],
        "python3 verify_check.py",
        Some("print('ok')\n"),
    );

    let selection = FollowUpScope::only_these_files(vec!["README.md".to_string()]).unwrap();
    let directive = shell
        .begin_directive_with_selection(
            "README.md に使い方の例を 1 つ追加してください。",
            "run-001",
            1,
            Some(selection),
        )
        .unwrap()
        .clone();
    assert_eq!(directive.artifact().issued_gate, "gate_3");
    assert_eq!(
        directive
            .artifact()
            .follow_up_scope
            .as_ref()
            .unwrap()
            .permission,
        FollowUpPermission::OnlyTheseFiles
    );
    assert_eq!(
        directive
            .artifact()
            .follow_up_scope
            .as_ref()
            .unwrap()
            .targets,
        vec!["README.md".to_string()]
    );
    shell.confirm_directive(directive.hash()).unwrap();
    let continuation = shell
        .prepare_confirmed_continuation(root, &events, &identity, &directive)
        .unwrap();

    let closure_root = root.to_path_buf();
    let closure_events = events.clone();
    let error = shell
        .dispatch_directive(&continuation, || {
            std::fs::write(closure_root.join("README.md"), "old example\n\nusage\n").unwrap();
            std::fs::write(
                closure_root.join("src/greet/main.py"),
                "print('rewritten')\n",
            )
            .unwrap();
            emit_full_follow_up_stop(&closure_events);
            Ok("modified".to_string())
        })
        .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("src/greet/main.py"),
        "scope failure must name the rewritten program: {message}"
    );
    assert_eq!(
        std::fs::read(root.join("src/greet/main.py")).unwrap(),
        b"print('rewritten')\n"
    );
    assert_ne!(
        std::fs::read(root.join("src/greet/main.py")).unwrap(),
        program_before
    );

    let recorded = event_lines(&events);
    let verdict = event_position(&recorded, "follow_up_host_verdict");
    let stopped = event_position(&recorded, "human_directive_continuation_stopped");
    assert!(verdict < stopped);
    assert_eq!(recorded[verdict]["ok"], Value::Bool(false));
    assert_eq!(recorded[verdict]["verdict"], "failed");
    assert_eq!(
        recorded[verdict]["changed_files"],
        json!(["README.md", "src/greet/main.py"])
    );
    assert_eq!(
        recorded[verdict]["out_of_target_files"],
        json!(["src/greet/main.py"])
    );
    assert_eq!(recorded[verdict]["out_of_target_count"], 1);
    assert!(
        recorded[verdict]["stop_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("src/greet/main.py")),
        "{recorded:?}"
    );
    assert_eq!(recorded[stopped]["ok"], Value::Bool(false));

    let projection =
        commandagent::tui::boundary_shell::directive::follow_up_scope::project_follow_up_from_path(
            Some(&events),
        )
        .unwrap();
    assert_eq!(projection.state, FollowUpVerdictState::Failed);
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

fn assert_behavior_change_follow_up_passes(selection: FollowUpScope) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let events = root.join("events.jsonl");
    let (mut shell, identity) = gate_three_shell(root, &events);
    std::fs::create_dir_all(root.join("src/greet")).unwrap();
    std::fs::write(root.join("README.md"), "doc\n").unwrap();
    std::fs::write(root.join("src/greet/main.py"), "print('old')\n").unwrap();
    write_contract(
        root,
        &["README.md", "src/greet/main.py"],
        "python3 verify_check.py",
        Some("print('ok')\n"),
    );

    let directive = shell
        .begin_directive_with_selection(
            "src/greet/main.py の出力を変えてください。",
            "run-001",
            1,
            Some(selection),
        )
        .unwrap()
        .clone();
    shell.confirm_directive(directive.hash()).unwrap();
    let continuation = shell
        .prepare_confirmed_continuation(root, &events, &identity, &directive)
        .unwrap();

    let closure_root = root.to_path_buf();
    let closure_events = events.clone();
    let output = shell
        .dispatch_directive(&continuation, || {
            std::fs::write(closure_root.join("src/greet/main.py"), "print('new')\n").unwrap();
            emit_full_follow_up_stop(&closure_events);
            Ok("modified".to_string())
        })
        .unwrap();
    assert_eq!(output, "modified");
    assert_eq!(
        std::fs::read(root.join("src/greet/main.py")).unwrap(),
        b"print('new')\n"
    );

    let recorded = event_lines(&events);
    let verdict = event_position(&recorded, "follow_up_host_verdict");
    let stopped = event_position(&recorded, "human_directive_continuation_stopped");
    assert_eq!(recorded[verdict]["ok"], Value::Bool(true), "{recorded:?}");
    assert_eq!(recorded[verdict]["verdict"], "passed");
    assert_eq!(
        recorded[verdict]["changed_files"],
        json!(["src/greet/main.py"])
    );
    assert_eq!(recorded[verdict]["changed_file_count"], 1);
    assert_eq!(recorded[verdict]["out_of_target_files"], json!([]));
    assert_eq!(recorded[verdict]["out_of_target_count"], 0);
    assert_eq!(recorded[stopped]["ok"], Value::Bool(true));

    let (sheet, _) = sheet::generate_with_outcome(&identity, Some(&events), true).unwrap();
    assert!(sheet.full, "{sheet:?}");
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
    restored.restore_latest_terminal().unwrap().unwrap();
    assert!(matches!(
        restored.state(),
        BoundaryState::AcceptanceReady(_)
    ));
}

#[test]
fn behavior_change_follow_up_with_only_program_target_passes() {
    assert_behavior_change_follow_up_passes(
        FollowUpScope::only_these_files(vec!["src/greet/main.py".to_string()]).unwrap(),
    );
}

#[test]
fn behavior_change_follow_up_with_any_file_passes() {
    assert_behavior_change_follow_up_passes(FollowUpScope::any_file());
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
    write_contract(
        root,
        &["README.md", "src/greet/main.py"],
        "python3 verify_check.py",
        Some("print('ok')\n"),
    );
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
    let verdict = event_position(&recorded, "follow_up_host_verdict");
    let stopped = event_position(&recorded, "human_directive_continuation_stopped");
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
fn pinned_contract_checks_are_rerun_on_the_final_content() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let events = root.join("events.jsonl");
    let (mut shell, identity) = gate_three_shell(root, &events);
    std::fs::write(root.join("README.md"), "doc\n").unwrap();
    write_contract(
        root,
        &["README.md"],
        "python3 verify_check.py",
        Some(
            "from pathlib import Path\nimport sys\nif 'BROKEN' in Path('README.md').read_text():\n    sys.exit(1)\nprint('ok')\n",
        ),
    );
    let directive = shell
        .begin_directive("README.md を更新", "run-001", 1)
        .unwrap()
        .clone();
    shell.confirm_directive(directive.hash()).unwrap();
    let continuation = shell
        .prepare_confirmed_continuation(root, &events, &identity, &directive)
        .unwrap();
    let closure_root = root.to_path_buf();
    let closure_events = events.clone();
    let error = shell
        .dispatch_directive(&continuation, || {
            std::fs::write(closure_root.join("README.md"), "BROKEN\n").unwrap();
            emit_full_follow_up_stop(&closure_events);
            Ok("modified".to_string())
        })
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("pinned completion contract checks failed"),
        "{error:#}"
    );
    let recorded = event_lines(&events);
    let verdict = event_position(&recorded, "follow_up_host_verdict");
    assert_eq!(recorded[verdict]["ok"], Value::Bool(false));
    assert!(
        recorded[verdict]["check_results"]
            .as_array()
            .unwrap()
            .iter()
            .any(
                |item| item["id"] == "verify:python3 verify_check.py" && item["result"] == "failed"
            ),
        "{recorded:?}"
    );
    let (sheet, _) = sheet::generate_with_outcome(&identity, Some(&events), true).unwrap();
    assert!(!sheet.full);
}

#[test]
fn workspace_change_after_pinned_checks_is_not_success() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let events = root.join("events.jsonl");
    let (mut shell, identity) = gate_three_shell(root, &events);
    std::fs::write(root.join("README.md"), "doc\n").unwrap();
    std::fs::write(root.join("notes.txt"), "before\n").unwrap();
    write_contract(
        root,
        &["README.md"],
        "python3 verify_check.py",
        Some("from pathlib import Path\nPath('notes.txt').write_text('after the check')\n"),
    );
    let directive = shell
        .begin_directive("README.md を更新", "run-001", 1)
        .unwrap()
        .clone();
    shell.confirm_directive(directive.hash()).unwrap();
    let continuation = shell
        .prepare_confirmed_continuation(root, &events, &identity, &directive)
        .unwrap();
    let closure_events = events.clone();
    let error = shell
        .dispatch_directive(&continuation, || {
            emit_full_follow_up_stop(&closure_events);
            Ok("modified".to_string())
        })
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("workspace changed while running the pinned checks"),
        "{error:#}"
    );
    let recorded = event_lines(&events);
    let verdict = event_position(&recorded, "follow_up_host_verdict");
    assert_eq!(recorded[verdict]["ok"], Value::Bool(false));
    assert!(
        recorded[verdict]["check_results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "workspace_after_check" && item["result"] == "failed"),
        "{recorded:?}"
    );
    let (sheet, _) = sheet::generate_with_outcome(&identity, Some(&events), true).unwrap();
    assert!(!sheet.full);
}

fn generated_output_follow_up(change: bool) -> (tempfile::TempDir, anyhow::Result<String>) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    let events = root.join("events.jsonl");
    let (mut shell, identity) = gate_three_shell(&root, &events);
    std::fs::write(
        root.join("test_sample.py"),
        "def test_sample():\n    assert 1 + 1 == 2\n",
    )
    .unwrap();
    write_contract(&root, &["test_sample.py"], "python3 -m pytest -q", None);
    let directive = shell
        .begin_directive("test_sample.py を確かめる", "run-001", 1)
        .unwrap()
        .clone();
    shell.confirm_directive(directive.hash()).unwrap();
    let continuation = shell
        .prepare_confirmed_continuation(&root, &events, &identity, &directive)
        .unwrap();
    let closure_root = root.clone();
    let closure_events = events.clone();
    let result = shell.dispatch_directive(&continuation, || {
        if change {
            std::fs::write(
                closure_root.join("test_sample.py"),
                "def test_sample():\n    assert 1 + 1 == 2\n    assert 2 + 2 == 4\n",
            )
            .unwrap();
        }
        emit_full_follow_up_stop(&closure_events);
        Ok("modified".to_string())
    });
    (temp, result)
}

#[test]
fn host_checks_that_create_generated_output_show_no_difference() {
    let (temp, result) = generated_output_follow_up(true);
    let root = temp.path();
    let events = root.join("events.jsonl");
    let output = result.unwrap();
    assert_eq!(output, "modified");
    let recorded = event_lines(&events);
    let verdict = event_position(&recorded, "follow_up_host_verdict");
    assert_eq!(recorded[verdict]["ok"], Value::Bool(true), "{recorded:?}");
    assert_eq!(
        recorded[verdict]["changed_files"],
        json!(["test_sample.py"])
    );
    let excluded = recorded[verdict]["excluded_locations"].as_array().unwrap();
    assert!(
        excluded.iter().any(|value| value == ".pytest_cache")
            || excluded.iter().any(|value| value == "__pycache__"),
        "{recorded:?}"
    );
    let projection =
        commandagent::tui::boundary_shell::directive::follow_up_scope::project_follow_up_from_path(
            Some(&events),
        )
        .unwrap();
    assert_eq!(
        projection.state,
        commandagent::tui::boundary_shell::directive::follow_up_scope::FollowUpVerdictState::Passed
    );
    assert!(
        projection
            .excluded_locations
            .iter()
            .any(|value| { value == ".pytest_cache" || value == "__pycache__" })
    );
}

#[test]
fn host_checks_that_create_generated_output_only_are_not_passed() {
    let (temp, result) = generated_output_follow_up(false);
    let root = temp.path();
    let events = root.join("events.jsonl");
    assert!(result.is_err(), "unchanged follow-up must not pass");
    let recorded = event_lines(&events);
    let verdict = event_position(&recorded, "follow_up_host_verdict");
    assert_eq!(recorded[verdict]["ok"], Value::Bool(false), "{recorded:?}");
    assert_eq!(recorded[verdict]["changed_file_count"], 0);
    assert_eq!(recorded[verdict]["changed_files"], json!([]));
    assert_eq!(
        recorded[verdict]["stop_reason"],
        json!(
            commandagent::tui::boundary_shell::directive::follow_up_scope::FOLLOW_UP_NO_CHANGE_REASON
        ),
        "{recorded:?}"
    );
    let excluded = recorded[verdict]["excluded_locations"].as_array().unwrap();
    assert!(
        excluded.iter().any(|value| value == ".pytest_cache")
            || excluded.iter().any(|value| value == "__pycache__"),
        "{recorded:?}"
    );
    let projection =
        commandagent::tui::boundary_shell::directive::follow_up_scope::project_follow_up_from_path(
            Some(&events),
        )
        .unwrap();
    assert_eq!(
        projection.state,
        commandagent::tui::boundary_shell::directive::follow_up_scope::FollowUpVerdictState::Failed
    );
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
            "follow_up_verdict_format": 2,
        }),
    );
    emit_full_follow_up_stop(&events);

    let projection =
        commandagent::tui::boundary_shell::directive::follow_up_scope::project_follow_up_from_path(
            Some(&events),
        )
        .unwrap();
    assert_eq!(
        projection.state,
        commandagent::tui::boundary_shell::directive::follow_up_scope::FollowUpVerdictState::Pending
    );
    let (sheet, _) = sheet::generate_with_outcome(&identity, Some(&events), true).unwrap();
    assert!(!sheet.full);
    assert!(sheet.markdown.contains("- Status: verdict_pending"));
    assert_eq!(sheet.section5.as_deref(), Some("verdict_pending"));
}

#[test]
fn only_these_files_marks_out_of_target_changes_and_reports_thirty_paths() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let events = root.join("events.jsonl");
    std::fs::write(root.join("README.md"), "old\n").unwrap();
    std::fs::create_dir_all(root.join("out")).unwrap();
    for index in 0..30 {
        std::fs::write(root.join(format!("out/file-{index:02}.txt")), "before\n").unwrap();
    }
    write_contract(
        root,
        &["README.md"],
        "python3 verify_check.py",
        Some("print('ok')\n"),
    );
    write_full_stop(&events);
    let pinned = pinned_for(root, &events);
    let scope = FollowUpScope::only_these_files(["README.md".to_string()]).unwrap();
    let hash = format!("sha256:{}", "b".repeat(64));
    let baseline = capture_baseline(
        root,
        &root.join("state"),
        &hash,
        1,
        "run-001",
        scope.clone(),
        Some(&events),
    )
    .unwrap();
    for index in 0..30 {
        std::fs::write(root.join(format!("out/file-{index:02}.txt")), "after\n").unwrap();
    }

    let comparison = verify_workspace(root, &baseline, SnapshotLimits::default()).unwrap();
    assert_eq!(comparison.diff.out_of_target_count, 30);
    assert_eq!(comparison.diff.out_of_target_files.len(), 30);
    assert_eq!(comparison.diff.changed_files.len(), 30);

    let verdict = evaluate_host_verdict(
        root,
        &baseline,
        &pinned,
        HostChildOutcome {
            ok: true,
            output: Some("modified".to_string()),
            error: None,
            stop_reason: None,
            verification: Ok(()),
        },
        &["N1".to_string()],
        SnapshotLimits::default(),
    );
    assert!(!verdict.passed);
    assert_eq!(verdict.diff.out_of_target_count, 30);
    for index in 0..30 {
        let path = format!("out/file-{index:02}.txt");
        assert!(verdict.diff.out_of_target_files.contains(&path));
        assert!(
            verdict.stop_reason.contains(&path),
            "{}",
            verdict.stop_reason
        );
        assert!(verdict.error_message.contains(&path));
    }
    assert!(
        verdict
            .stop_reason
            .contains("out/file-00.txt [out-of-target]"),
        "{}",
        verdict.stop_reason
    );

    let event_root = tempfile::tempdir().unwrap();
    let event_path = event_root.path().join("verdict-events.jsonl");
    emit_host_verdict(&event_path, &hash, 1, "run-001", &scope, &verdict).unwrap();
    let recorded = event_lines(&event_path);
    assert_eq!(recorded[0]["changed_file_count"], 30);
    assert_eq!(recorded[0]["out_of_target_count"], 30);
    assert_eq!(recorded[0]["changed_files"].as_array().unwrap().len(), 30);
    assert_eq!(
        recorded[0]["out_of_target_files"].as_array().unwrap().len(),
        30
    );

    for index in 0..30 {
        std::fs::write(root.join(format!("out/file-{index:02}.txt")), "before\n").unwrap();
    }
    let restored = evaluate_host_verdict(
        root,
        &baseline,
        &pinned,
        HostChildOutcome {
            ok: true,
            output: Some("modified".to_string()),
            error: None,
            stop_reason: None,
            verification: Ok(()),
        },
        &["N1".to_string()],
        SnapshotLimits::default(),
    );
    assert!(!restored.passed);
    assert_eq!(
        restored.stop_reason,
        commandagent::tui::boundary_shell::directive::follow_up_scope::FOLLOW_UP_NO_TARGET_CHANGE_REASON
    );
    assert_eq!(
        restored.error_message,
        commandagent::tui::boundary_shell::directive::follow_up_scope::FOLLOW_UP_NO_TARGET_CHANGE_REASON
    );
    assert!(restored.diff.out_of_target_files.is_empty());

    std::fs::write(root.join("README.md"), "after\n").unwrap();
    let changed = evaluate_host_verdict(
        root,
        &baseline,
        &pinned,
        HostChildOutcome {
            ok: true,
            output: Some("modified".to_string()),
            error: None,
            stop_reason: None,
            verification: Ok(()),
        },
        &["N1".to_string()],
        SnapshotLimits::default(),
    );
    assert!(changed.passed, "{}", changed.error_message);
    assert!(changed.diff.out_of_target_files.is_empty());
    assert!(
        changed
            .diff
            .changed_files
            .contains(&"README.md".to_string())
    );
    assert_eq!(scope.permission, FollowUpPermission::OnlyTheseFiles);
}

#[test]
fn could_not_confirm_when_the_pinned_contract_is_unavailable() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let events = root.join("events.jsonl");
    std::fs::write(root.join("README.md"), "doc\n").unwrap();
    write_contract(
        root,
        &["README.md"],
        "python3 verify_check.py",
        Some("print('ok')\n"),
    );
    write_full_stop(&events);
    let baseline = capture_baseline(
        root,
        &root.join("state"),
        &format!("sha256:{}", "f".repeat(64)),
        1,
        "run-001",
        FollowUpScope::any_file(),
        Some(&events),
    )
    .unwrap();
    let verdict = evaluate_host_verdict(
        root,
        &baseline,
        &PinnedContractChecks {
            pin_error: Some("the previous verified contract was unavailable".to_string()),
            ..PinnedContractChecks::default()
        },
        HostChildOutcome {
            ok: true,
            output: Some("modified".to_string()),
            error: None,
            stop_reason: None,
            verification: Ok(()),
        },
        &["N1".to_string()],
        SnapshotLimits::default(),
    );
    assert!(!verdict.passed);
    assert!(!verdict.confirmed);
    assert!(
        verdict.stop_reason.contains("could not confirm"),
        "{}",
        verdict.stop_reason
    );
}

#[test]
fn confirm_refuses_at_the_size_limit_before_confirmed_and_allows_retry() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let events = root.join("events.jsonl");
    let (mut shell, _identity) = gate_three_shell(root, &events);
    let directive = shell
        .begin_directive("README.md に使い方の例を追加", "run-001", 1)
        .unwrap()
        .clone();
    let bulk = tempfile::tempdir_in(root).unwrap();
    for index in 0..4097 {
        std::fs::write(bulk.path().join(format!("file-{index}.txt")), "").unwrap();
    }
    let error = shell.confirm_directive(directive.hash()).unwrap_err();
    assert!(
        error.to_string().contains("file count limit of 4096"),
        "{error}"
    );
    assert!(matches!(
        shell.state(),
        BoundaryState::AwaitingDirectiveConfirmation { .. }
    ));
    drop(bulk);
    shell.confirm_directive(directive.hash()).unwrap();
    assert!(matches!(
        shell.state(),
        BoundaryState::DirectiveConfirmed { .. }
    ));
}

#[test]
fn rewritten_contract_file_is_neither_hashed_nor_used_by_the_host_check() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let events = root.join("events.jsonl");
    let (mut shell, identity) = gate_three_shell(root, &events);
    std::fs::write(root.join("README.md"), "old\n").unwrap();
    write_contract(
        root,
        &["README.md"],
        "python3 verify_check.py",
        Some("print('ok')\n"),
    );
    let original_contract = std::fs::read(root.join(CONTRACT_PATH)).unwrap();
    let directive = shell
        .begin_directive("README.md を更新", "run-001", 1)
        .unwrap()
        .clone();
    shell.confirm_directive(directive.hash()).unwrap();
    let continuation = shell
        .prepare_confirmed_continuation(root, &events, &identity, &directive)
        .unwrap();
    let pinned = continuation
        .regression_freeze
        .as_ref()
        .unwrap()
        .artifact()
        .pinned
        .clone();
    assert!(pinned.pin_error.is_none(), "{pinned:?}");
    assert!(pinned.check_file_hashes.contains_key("verify_check.py"));
    assert!(!pinned.check_file_hashes.contains_key(CONTRACT_PATH));

    let closure_root = root.to_path_buf();
    let closure_events = events.clone();
    let output = shell
        .dispatch_directive(&continuation, || {
            std::fs::write(closure_root.join("README.md"), "new\n").unwrap();
            std::fs::write(
                closure_root.join(".commandagent/rewritten_check.py"),
                "raise SystemExit(1)\n",
            )
            .unwrap();
            std::fs::write(
                closure_root.join(CONTRACT_PATH),
                json!({
                    "required_paths": ["README.md"],
                    "verify_commands": ["python3 .commandagent/rewritten_check.py"],
                    "goal": "rewritten"
                })
                .to_string(),
            )
            .unwrap();
            emit_full_follow_up_stop(&closure_events);
            Ok("modified".to_string())
        })
        .unwrap();
    assert_eq!(output, "modified");
    assert_ne!(
        std::fs::read(root.join(CONTRACT_PATH)).unwrap(),
        original_contract
    );

    let recorded = event_lines(&events);
    let verdict = event_position(&recorded, "follow_up_host_verdict");
    assert_eq!(recorded[verdict]["ok"], Value::Bool(true), "{recorded:?}");
    assert_eq!(
        recorded[verdict]["changed_files"],
        json!(["README.md"]),
        "{recorded:?}"
    );
    let checks = recorded[verdict]["check_results"].as_array().unwrap();
    assert!(
        checks.iter().any(|item| {
            item["id"] == "verify:python3 verify_check.py" && item["result"] == "passed"
        }),
        "{recorded:?}"
    );
    assert!(
        checks
            .iter()
            .all(|item| !item["id"].as_str().unwrap().contains("rewritten_check")),
        "{recorded:?}"
    );
}

#[test]
fn failed_follow_up_continues_with_previous_pinned_checks_and_baseline() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let events = root.join("events.jsonl");
    let (mut shell, identity) = gate_three_shell(root, &events);
    std::fs::create_dir_all(root.join("src/greet")).unwrap();
    std::fs::write(root.join("README.md"), "OK\n").unwrap();
    std::fs::write(root.join("src/greet/main.py"), "stable\n").unwrap();
    write_contract(
        root,
        &["README.md", "src/greet/main.py"],
        "python3 verify_check.py",
        Some(
            "from pathlib import Path\nimport sys\nif Path('README.md').read_text().strip() == 'FAIL':\n    sys.exit(1)\nprint('ok')\n",
        ),
    );
    let directive = shell
        .begin_directive("first follow-up", "run-001", 1)
        .unwrap()
        .clone();
    shell.confirm_directive(directive.hash()).unwrap();
    let continuation = shell
        .prepare_confirmed_continuation(root, &events, &identity, &directive)
        .unwrap();
    let freeze_hash = continuation
        .regression_freeze
        .as_ref()
        .unwrap()
        .hash()
        .to_string();
    let baseline = load_baseline(root, directive.hash()).unwrap();

    let closure_root = root.to_path_buf();
    let closure_events = events.clone();
    let error = shell
        .dispatch_directive(&continuation, || {
            std::fs::write(closure_root.join("README.md"), "FAIL\n").unwrap();
            std::fs::write(closure_root.join("src/greet/main.py"), "leftover\n").unwrap();
            std::fs::write(
                closure_root.join(CONTRACT_PATH),
                json!({
                    "required_paths": ["README.md"],
                    "verify_commands": ["python3 rewritten_check.py"],
                    "goal": "rewritten"
                })
                .to_string(),
            )
            .unwrap();
            emit_full_follow_up_stop(&closure_events);
            Ok("modified".to_string())
        })
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("pinned completion contract checks failed"),
        "{error:#}"
    );

    let mut restored =
        BoundaryShell::new(root.join("boundary-confirmations"), Some(events.clone()))
            .with_workspace_root(root.to_path_buf());
    let restored_identity = restored.restore_latest_terminal().unwrap().unwrap();
    assert!(matches!(restored.state(), BoundaryState::FailureReady(_)));
    let round = restored.next_directive_round("run-001").unwrap();
    assert_eq!(round, 2);
    let directive2 = restored
        .begin_directive("second follow-up", "run-001", round)
        .unwrap()
        .clone();
    assert_eq!(directive2.artifact().issued_gate, "gate_3");
    restored.confirm_directive(directive2.hash()).unwrap();
    let continuation2 = restored
        .prepare_confirmed_continuation(root, &events, &restored_identity, &directive2)
        .unwrap();
    let freeze = continuation2.regression_freeze.as_ref().unwrap();
    assert_eq!(freeze.hash(), freeze_hash);
    let pinned = &freeze.artifact().pinned;
    assert_eq!(
        pinned.contract.as_ref().unwrap().verify_commands,
        vec!["python3 verify_check.py".to_string()]
    );
    let carried = load_baseline(root, directive2.hash()).unwrap();
    assert_eq!(carried.entries, baseline.entries);
    assert_eq!(carried.scope, baseline.scope);

    let closure_events = events.clone();
    restored
        .dispatch_directive(&continuation2, || {
            std::fs::write(root.join("README.md"), "PASS\n").unwrap();
            emit_full_follow_up_stop(&closure_events);
            Ok("modified".to_string())
        })
        .unwrap();
    let recorded = event_lines(&events);
    let verdicts = recorded
        .iter()
        .enumerate()
        .filter(|(_, event)| {
            event.get("event").and_then(Value::as_str) == Some("follow_up_host_verdict")
        })
        .collect::<Vec<_>>();
    assert!(verdicts.len() >= 2, "{recorded:?}");
    assert_eq!(
        recorded[verdicts[0].0]["ok"],
        Value::Bool(false),
        "{recorded:?}"
    );
    let verdict = verdicts
        .iter()
        .find_map(|(index, event)| {
            (event.get("directive_hash").and_then(Value::as_str) == Some(directive2.hash()))
                .then_some(*index)
        })
        .unwrap_or_else(|| panic!("missing second follow-up verdict: {recorded:?}"));
    assert_eq!(recorded[verdict]["ok"], Value::Bool(true), "{recorded:?}");
    assert_eq!(
        recorded[verdict]["changed_files"],
        json!(["README.md", "src/greet/main.py"]),
        "{recorded:?}"
    );
    let checks = recorded[verdict]["check_results"].as_array().unwrap();
    assert!(
        checks.iter().any(|item| {
            item["id"] == "verify:python3 verify_check.py" && item["result"] == "passed"
        }),
        "{recorded:?}"
    );
}

#[test]
fn follow_up_dead_ends_continue_as_gate_three_with_last_success_checks_and_baseline() {
    for mode in ["failed_then_recovery", "static", "no_stop"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let events = root.join("events.jsonl");
        let (mut shell, identity) = gate_three_shell(root, &events);
        std::fs::write(root.join("README.md"), "OK\n").unwrap();
        write_contract(
            root,
            &["README.md"],
            "python3 verify_check.py",
            Some("print('ok')\n"),
        );
        let directive = shell
            .begin_directive("first follow-up", "run-001", 1)
            .unwrap()
            .clone();
        shell.confirm_directive(directive.hash()).unwrap();
        let continuation = shell
            .prepare_confirmed_continuation(root, &events, &identity, &directive)
            .unwrap();
        let freeze_hash = continuation
            .regression_freeze
            .as_ref()
            .unwrap()
            .hash()
            .to_string();
        let baseline = load_baseline(root, directive.hash()).unwrap();

        let closure_events = events.clone();
        let closure_root = root.to_path_buf();
        let result = shell.dispatch_directive(&continuation, || -> anyhow::Result<String> {
            match mode {
                "failed_then_recovery" => {
                    commandagent::eval_events::emit(
                        Some(&closure_events),
                        json!({
                            "event": "tui_command_stop",
                            "ok": false,
                            "status": "failed",
                            "stop_reason": "child failed",
                            "effective_profile": "ingest",
                        }),
                    );
                    Err(anyhow::Error::msg("child failed"))
                }
                "static" => {
                    std::fs::write(closure_root.join("README.md"), "static\n").unwrap();
                    commandagent::eval_events::emit(
                        Some(&closure_events),
                        json!({
                            "event": "tui_command_stop",
                            "ok": true,
                            "status": "completed",
                            "assurance_level": "static",
                            "final_acceptance_status": "static",
                            "effective_profile": "ingest",
                        }),
                    );
                    Ok("static".to_string())
                }
                _ => Ok("no stop".to_string()),
            }
        });
        assert!(result.is_err(), "{mode}: {result:?}");
        if mode == "failed_then_recovery" {
            commandagent::eval_events::emit(Some(&events), json!({"event": "run_start"}));
            emit_full_follow_up_stop(&events);
        }

        let mut restored =
            BoundaryShell::new(root.join("boundary-confirmations"), Some(events.clone()))
                .with_workspace_root(root.to_path_buf());
        let restored_identity = restored.restore_latest_terminal().unwrap().unwrap();
        assert!(
            matches!(restored.state(), BoundaryState::FailureReady(_)),
            "{mode}"
        );
        let round = restored.next_directive_round("run-001").unwrap();
        let directive2 = restored
            .begin_directive("second follow-up", "run-001", round)
            .unwrap()
            .clone();
        assert_eq!(directive2.artifact().issued_gate, "gate_3", "{mode}");
        restored.confirm_directive(directive2.hash()).unwrap();
        let continuation2 = restored
            .prepare_confirmed_continuation(root, &events, &restored_identity, &directive2)
            .unwrap();
        let freeze = continuation2.regression_freeze.as_ref().unwrap();
        assert_eq!(freeze.hash(), freeze_hash, "{mode}");
        assert_eq!(
            freeze
                .artifact()
                .pinned
                .contract
                .as_ref()
                .unwrap()
                .verify_commands,
            vec!["python3 verify_check.py".to_string()],
            "{mode}"
        );
        let carried = load_baseline(root, directive2.hash()).unwrap();
        assert_eq!(carried.entries, baseline.entries, "{mode}");
        assert_eq!(carried.scope, baseline.scope, "{mode}");
    }
}

#[cfg(unix)]
#[test]
fn incomplete_follow_up_comparison_continues_after_the_cause_is_fixed() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let events = root.join("events.jsonl");
    let (mut shell, identity) = gate_three_shell(root, &events);
    std::fs::write(root.join("README.md"), "OK\n").unwrap();
    write_contract(
        root,
        &["README.md"],
        "python3 verify_check.py",
        Some("print('ok')\n"),
    );
    let directive = shell
        .begin_directive("first follow-up", "run-001", 1)
        .unwrap()
        .clone();
    shell.confirm_directive(directive.hash()).unwrap();
    let continuation = shell
        .prepare_confirmed_continuation(root, &events, &identity, &directive)
        .unwrap();
    let freeze_hash = continuation
        .regression_freeze
        .as_ref()
        .unwrap()
        .hash()
        .to_string();
    let baseline = load_baseline(root, directive.hash()).unwrap();
    let blocked = root.join("blocked.txt");
    std::fs::write(&blocked, "blocked\n").unwrap();
    std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o000)).unwrap();

    let closure_events = events.clone();
    let closure_root = root.to_path_buf();
    let result = shell.dispatch_directive(&continuation, || -> anyhow::Result<String> {
        std::fs::write(closure_root.join("README.md"), "updated\n").unwrap();
        emit_full_follow_up_stop(&closure_events);
        Ok("modified".to_string())
    });
    assert!(result.is_err(), "{result:?}");
    let recorded = event_lines(&events);
    let verdict = recorded
        .iter()
        .find(|event| {
            event.get("event").and_then(Value::as_str) == Some("follow_up_host_verdict")
                && event.get("directive_hash").and_then(Value::as_str) == Some(directive.hash())
        })
        .expect("follow-up verdict");
    assert_eq!(verdict["ok"], Value::Bool(false), "{verdict:?}");
    assert_eq!(
        verdict["inspection_incomplete"],
        Value::Bool(true),
        "{verdict:?}"
    );

    std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::remove_file(&blocked).unwrap();
    let mut restored =
        BoundaryShell::new(root.join("boundary-confirmations"), Some(events.clone()))
            .with_workspace_root(root.to_path_buf());
    let restored_identity = restored.restore_latest_terminal().unwrap().unwrap();
    assert!(matches!(restored.state(), BoundaryState::FailureReady(_)));
    let round = restored.next_directive_round("run-001").unwrap();
    let directive2 = restored
        .begin_directive("second follow-up", "run-001", round)
        .unwrap()
        .clone();
    assert_eq!(directive2.artifact().issued_gate, "gate_3");
    restored.confirm_directive(directive2.hash()).unwrap();
    let continuation2 = restored
        .prepare_confirmed_continuation(root, &events, &restored_identity, &directive2)
        .unwrap();
    let freeze = continuation2.regression_freeze.as_ref().unwrap();
    assert_eq!(freeze.hash(), freeze_hash);
    let carried = load_baseline(root, directive2.hash()).unwrap();
    assert_eq!(carried.entries, baseline.entries);
    assert_eq!(carried.scope, baseline.scope);
}

#[test]
fn failed_child_check_again_never_succeeds_and_next_request_prepares() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let events = root.join("events.jsonl");
    let (mut shell, identity) = gate_three_shell(root, &events);
    std::fs::write(root.join("README.md"), "OK\n").unwrap();
    write_contract(
        root,
        &["README.md"],
        "python3 verify_check.py",
        Some("print('ok')\n"),
    );
    let directive = shell
        .begin_directive("first follow-up", "run-001", 1)
        .unwrap()
        .clone();
    shell.confirm_directive(directive.hash()).unwrap();
    let continuation = shell
        .prepare_confirmed_continuation(root, &events, &identity, &directive)
        .unwrap();
    let freeze_hash = continuation
        .regression_freeze
        .as_ref()
        .unwrap()
        .hash()
        .to_string();
    let baseline = load_baseline(root, directive.hash()).unwrap();
    let closure_events = events.clone();
    let result = shell.dispatch_directive(&continuation, || -> anyhow::Result<String> {
        std::fs::write(root.join("README.md"), "updated\n").unwrap();
        emit_full_follow_up_stop(&closure_events);
        Err(anyhow::Error::msg("child exited 1"))
    });
    assert!(result.is_err(), "{result:?}");

    let records = load_check_again_records(root, root, &events).unwrap();
    let verdict = run_check_again(root, &events, &records, SnapshotLimits::default()).unwrap();
    assert!(!verdict.passed);
    assert_eq!(verdict.stop_reason, ACCEPTANCE_SNAPSHOT_MISMATCH_REASON);
    assert!(verdict.confirmation_source.is_none());

    let mut restored =
        BoundaryShell::new(root.join("boundary-confirmations"), Some(events.clone()))
            .with_workspace_root(root.to_path_buf());
    let restored_identity = restored.restore_latest_terminal().unwrap().unwrap();
    assert!(matches!(restored.state(), BoundaryState::FailureReady(_)));
    let round = restored.next_directive_round("run-001").unwrap();
    let directive2 = restored
        .begin_directive("second follow-up", "run-001", round)
        .unwrap()
        .clone();
    assert_eq!(directive2.artifact().issued_gate, "gate_3");
    restored.confirm_directive(directive2.hash()).unwrap();
    let continuation2 = restored
        .prepare_confirmed_continuation(root, &events, &restored_identity, &directive2)
        .unwrap();
    assert_eq!(
        continuation2.regression_freeze.as_ref().unwrap().hash(),
        freeze_hash
    );
    let carried = load_baseline(root, directive2.hash()).unwrap();
    assert_eq!(carried.entries, baseline.entries);
    assert_eq!(carried.scope, baseline.scope);
}

#[test]
fn failed_child_stop_points_check_again_and_next_request_recover() {
    for stop_point in ["before_verdict", "after_verdict_before_metadata"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let events = root.join("events.jsonl");
        let (mut shell, identity) = gate_three_shell(root, &events);
        std::fs::write(root.join("README.md"), "OK\n").unwrap();
        write_contract(
            root,
            &["README.md"],
            "python3 verify_check.py",
            Some("print('ok')\n"),
        );
        let directive = shell
            .begin_directive("first follow-up", "run-001", 1)
            .unwrap()
            .clone();
        shell.confirm_directive(directive.hash()).unwrap();
        let continuation = shell
            .prepare_confirmed_continuation(root, &events, &identity, &directive)
            .unwrap();
        let freeze_hash = continuation
            .regression_freeze
            .as_ref()
            .unwrap()
            .hash()
            .to_string();
        let baseline = load_baseline(root, directive.hash()).unwrap();
        let closure_events = events.clone();
        let result = shell.dispatch_directive(&continuation, || -> anyhow::Result<String> {
            commandagent::eval_events::emit(
                Some(&closure_events),
                json!({
                    "event": "tui_command_stop",
                    "ok": false,
                    "status": "failed",
                    "stop_reason": "child failed",
                    "effective_profile": "ingest",
                }),
            );
            Err(anyhow::Error::msg("child exited 1"))
        });
        assert!(result.is_err(), "{stop_point}: {result:?}");

        let metadata = root.join("boundary-directive-runs").join(format!(
            "{}.json",
            directive.hash().trim_start_matches("sha256:")
        ));
        assert!(metadata.is_file(), "{stop_point}");
        std::fs::remove_file(&metadata).unwrap();
        if stop_point == "before_verdict" {
            let recorded = event_lines(&events);
            let outcome = recorded
                .iter()
                .position(|event| {
                    event.get("event").and_then(Value::as_str) == Some("follow_up_child_outcome")
                })
                .unwrap();
            std::fs::write(
                &events,
                recorded[..=outcome]
                    .iter()
                    .map(Value::to_string)
                    .collect::<Vec<_>>()
                    .join("\n")
                    + "\n",
            )
            .unwrap();
        }

        let records = load_check_again_records(root, root, &events).unwrap();
        let verdict = run_check_again(root, &events, &records, SnapshotLimits::default()).unwrap();
        assert!(!verdict.passed, "{stop_point}");
        assert_eq!(verdict.stop_reason, ACCEPTANCE_SNAPSHOT_MISMATCH_REASON);
        assert!(verdict.confirmation_source.is_none());

        let mut restored =
            BoundaryShell::new(root.join("boundary-confirmations"), Some(events.clone()))
                .with_workspace_root(root.to_path_buf());
        let restored_identity = restored.restore_latest_terminal().unwrap().unwrap();
        assert!(
            matches!(restored.state(), BoundaryState::FailureReady(_)),
            "{stop_point}"
        );
        let round = restored.next_directive_round("run-001").unwrap();
        let directive2 = restored
            .begin_directive("second follow-up", "run-001", round)
            .unwrap()
            .clone();
        assert_eq!(directive2.artifact().issued_gate, "gate_3", "{stop_point}");
        restored.confirm_directive(directive2.hash()).unwrap();
        let continuation2 = restored
            .prepare_confirmed_continuation(root, &events, &restored_identity, &directive2)
            .unwrap();
        assert_eq!(
            continuation2.regression_freeze.as_ref().unwrap().hash(),
            freeze_hash,
            "{stop_point}"
        );
        let carried = load_baseline(root, directive2.hash()).unwrap();
        assert_eq!(carried.entries, baseline.entries, "{stop_point}");
        assert_eq!(carried.scope, baseline.scope, "{stop_point}");
    }
}

fn data_proposal() -> RouteProposal {
    RouteProposal {
        selected: Some(RouteCandidate {
            profile: ProfileId::Data,
            intent: IntentId::Create,
            family: TaskFamilyId::Aggregation,
            bases: vec![RouteBasis {
                rule: "fixture",
                observation: "aggregation".to_string(),
            }],
            contract_ref: "docs/data-profile-contract.md",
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

fn gate_three_data_shell(
    root: &Path,
    events: &Path,
) -> (
    BoundaryShell,
    commandagent::tui::boundary_shell::confirmation::ConfirmationIdentity,
) {
    std::fs::write(root.join("README.md"), "doc\n").unwrap();
    std::fs::write(
        events,
        json!({
            "event": "tui_command_stop",
            "ok": true,
            "status": "completed",
            "assurance_level": "full",
            "final_acceptance_status": "full_success",
            "effective_profile": "data",
            "profile": "data",
        })
        .to_string()
            + "\n",
    )
    .unwrap();
    let mut shell = BoundaryShell::new(
        root.join("boundary-confirmations"),
        Some(events.to_path_buf()),
    )
    .with_workspace_root(root.to_path_buf());
    let identity = shell
        .begin_gate_one(
            data_proposal(),
            "analyze sales CSV",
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

fn missing_contract_proposal() -> RouteProposal {
    RouteProposal {
        selected: Some(RouteCandidate {
            profile: ProfileId::PythonCli,
            intent: IntentId::Create,
            family: TaskFamilyId::Generic,
            bases: vec![RouteBasis {
                rule: "fixture",
                observation: "cli".to_string(),
            }],
            contract_ref: "docs/cli-profile-contract.md",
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

fn gate_three_missing_contract_shell(
    root: &Path,
    events: &Path,
) -> (
    BoundaryShell,
    commandagent::tui::boundary_shell::confirmation::ConfirmationIdentity,
) {
    std::fs::write(root.join("README.md"), "doc\n").unwrap();
    std::fs::write(
        events,
        json!({
            "event": "tui_command_stop",
            "ok": true,
            "status": "completed",
            "assurance_level": "full",
            "final_acceptance_status": "full_success",
            "effective_profile": "python-cli",
            "profile": "python-cli",
        })
        .to_string()
            + "\n",
    )
    .unwrap();
    let mut shell = BoundaryShell::new(
        root.join("boundary-confirmations"),
        Some(events.to_path_buf()),
    )
    .with_workspace_root(root.to_path_buf());
    let identity = shell
        .begin_gate_one(
            missing_contract_proposal(),
            "create a Python CLI",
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

fn remove_round_result(root: &Path, round: u32) {
    let sessions = root.join("boundary-sessions");
    let Ok(entries) = std::fs::read_dir(&sessions) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        let Some(rounds) = value.get_mut("rounds").and_then(Value::as_array_mut) else {
            continue;
        };
        let mut changed = false;
        for item in rounds {
            if item.get("round").and_then(Value::as_u64) == Some(u64::from(round))
                && item.get("result").is_some()
                && let Some(object) = item.as_object_mut()
            {
                object.remove("result");
                changed = true;
            }
        }
        if changed {
            let mut bytes = serde_json::to_vec_pretty(&value).unwrap();
            bytes.push(b'\n');
            std::fs::write(&path, bytes).unwrap();
        }
    }
}

#[test]
fn child_exit_failure_through_dispatch_does_not_save_acceptance_snapshot() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let events = root.join("events.jsonl");
    let (mut shell, identity) = gate_three_data_shell(root, &events);
    let directive = shell
        .begin_directive("update the report", "run-001", 1)
        .unwrap()
        .clone();
    assert_eq!(
        directive
            .artifact()
            .follow_up_scope
            .as_ref()
            .unwrap()
            .permission,
        FollowUpPermission::AnyFile
    );
    shell.confirm_directive(directive.hash()).unwrap();
    let continuation = shell
        .prepare_confirmed_continuation(root, &events, &identity, &directive)
        .unwrap();
    assert!(
        continuation
            .regression_freeze
            .as_ref()
            .unwrap()
            .artifact()
            .pinned
            .contract_absent
    );
    let closure_events = events.clone();
    let result = shell.dispatch_directive(&continuation, || -> anyhow::Result<String> {
        std::fs::write(root.join("README.md"), "updated\n").unwrap();
        commandagent::eval_events::emit(
            Some(&closure_events),
            json!({
                "event": "tui_command_stop",
                "ok": true,
                "status": "completed",
                "assurance_level": "full",
                "final_acceptance_status": "full_success",
                "effective_profile": "data",
                "profile": "data",
            }),
        );
        Err(anyhow::Error::msg("child exited 1"))
    });
    assert!(result.is_err(), "{result:?}");
    assert!(
        commandagent::tui::boundary_shell::directive::follow_up_scope::load_acceptance_snapshot(
            root,
            directive.hash(),
            1,
            "run-001",
        )
        .unwrap()
        .is_none()
    );
    let records = load_check_again_records(root, root, &events).unwrap();
    assert!(records.acceptance_snapshot.is_none());
    let verdict = run_check_again(root, &events, &records, SnapshotLimits::default()).unwrap();
    assert!(!verdict.passed);
    assert_eq!(verdict.stop_reason, ACCEPTANCE_SNAPSHOT_MISMATCH_REASON);
}

#[test]
fn stop_point_child_result_contract_matrix_recovers_without_false_success() {
    let stop_points = [
        "normal",
        "before_child_outcome_record",
        "after_child_end_before_verdict",
        "after_snapshot_before_verdict",
        "after_verdict_before_run_record",
        "after_run_record_before_round_result",
        "after_round_result_before_end_event",
    ];
    let child_results = [
        "success_full",
        "success_not_full",
        "exit_nonzero_after_full_stop",
        "no_end_record",
        "normal_failure",
        "no_end_record_nonzero",
        "profile_mismatch",
        "success_full_after_child_change",
    ];
    let contracts = ["contract_present", "contract_absent", "contract_missing"];
    for stop_point in stop_points {
        for child_result in child_results {
            for contract in contracts {
                let row = format!("{stop_point}/{child_result}/{contract}");
                let temp = tempfile::tempdir().unwrap();
                let root = temp.path();
                let events = root.join("events.jsonl");
                let (mut shell, identity, profile) = match contract {
                    "contract_present" => {
                        let (shell, identity) = gate_three_shell(root, &events);
                        (shell, identity, "ingest")
                    }
                    "contract_absent" => {
                        let (shell, identity) = gate_three_data_shell(root, &events);
                        (shell, identity, "data")
                    }
                    _ => {
                        let (shell, identity) = gate_three_missing_contract_shell(root, &events);
                        (shell, identity, "python-cli")
                    }
                };
                std::fs::write(root.join("README.md"), "OK\n").unwrap();
                let directive = shell
                    .begin_directive("update the file", "run-001", 1)
                    .unwrap()
                    .clone();
                shell.confirm_directive(directive.hash()).unwrap();
                let continuation = shell
                    .prepare_confirmed_continuation(root, &events, &identity, &directive)
                    .unwrap();
                let closure_events = events.clone();
                let dispatch_result =
                    shell.dispatch_directive(&continuation, || -> anyhow::Result<String> {
                        std::fs::write(root.join("README.md"), "updated\n").unwrap();
                        let full_stop = |events: &Path| {
                            commandagent::eval_events::emit(
                                Some(events),
                                json!({
                                    "event": "tui_command_stop",
                                    "ok": true,
                                    "status": "completed",
                                    "assurance_level": "full",
                                    "final_acceptance_status": "full_success",
                                    "effective_profile": profile,
                                    "profile": profile,
                                }),
                            );
                        };
                        match child_result {
                            "success_full" | "success_full_after_child_change" => {
                                full_stop(&closure_events);
                                Ok("completed".to_string())
                            }
                            "success_not_full" => {
                                commandagent::eval_events::emit(
                                    Some(&closure_events),
                                    json!({
                                        "event": "tui_command_stop",
                                        "ok": true,
                                        "status": "completed",
                                        "assurance_level": "static",
                                        "final_acceptance_status": "static",
                                        "effective_profile": profile,
                                        "profile": profile,
                                    }),
                                );
                                Ok("static".to_string())
                            }
                            "exit_nonzero_after_full_stop" => {
                                full_stop(&closure_events);
                                Err(anyhow::Error::msg("child exited 1"))
                            }
                            "normal_failure" => {
                                commandagent::eval_events::emit(
                                    Some(&closure_events),
                                    json!({
                                        "event": "tui_command_stop",
                                        "ok": false,
                                        "status": "failed",
                                        "stop_reason": "child failed",
                                        "effective_profile": profile,
                                        "profile": profile,
                                    }),
                                );
                                Err(anyhow::Error::msg("child exited 1"))
                            }
                            "no_end_record_nonzero" => Err(anyhow::Error::msg("child exited 1")),
                            "profile_mismatch" => {
                                let other = if profile == "data" {
                                    "python-cli"
                                } else {
                                    "data"
                                };
                                commandagent::eval_events::emit(
                                    Some(&closure_events),
                                    json!({
                                        "event": "tui_command_stop",
                                        "ok": true,
                                        "status": "completed",
                                        "assurance_level": "full",
                                        "final_acceptance_status": "full_success",
                                        "effective_profile": other,
                                        "profile": other,
                                    }),
                                );
                                Ok("mismatch".to_string())
                            }
                            _ => Ok("no end record".to_string()),
                        }
                    });
                let expected_ok = (child_result == "success_full"
                    || child_result == "success_full_after_child_change")
                    && contract != "contract_missing";
                if expected_ok {
                    assert!(dispatch_result.is_ok(), "{row}: {dispatch_result:?}");
                } else {
                    assert!(dispatch_result.is_err(), "{row}: {dispatch_result:?}");
                }

                let recorded = event_lines(&events);
                let outcome_index = recorded
                    .iter()
                    .rposition(|event| {
                        event.get("event").and_then(Value::as_str)
                            == Some("follow_up_child_outcome")
                    })
                    .unwrap_or_else(|| panic!("{row}: missing child outcome"));
                let verdict_index = recorded
                    .iter()
                    .rposition(|event| {
                        event.get("event").and_then(Value::as_str) == Some("follow_up_host_verdict")
                    })
                    .unwrap_or_else(|| panic!("{row}: missing host verdict"));
                let kept = match stop_point {
                    "normal" => recorded.len(),
                    "before_child_outcome_record" => outcome_index,
                    "after_child_end_before_verdict" | "after_snapshot_before_verdict" => {
                        outcome_index + 1
                    }
                    _ => verdict_index + 1,
                };
                if stop_point != "normal" {
                    std::fs::write(
                        &events,
                        recorded[..kept]
                            .iter()
                            .map(Value::to_string)
                            .collect::<Vec<_>>()
                            .join("\n")
                            + "\n",
                    )
                    .unwrap();
                }
                let metadata = root.join("boundary-directive-runs").join(format!(
                    "{}.json",
                    directive.hash().trim_start_matches("sha256:")
                ));
                if matches!(
                    stop_point,
                    "before_child_outcome_record"
                        | "after_child_end_before_verdict"
                        | "after_snapshot_before_verdict"
                        | "after_verdict_before_run_record"
                ) && metadata.is_file()
                {
                    std::fs::remove_file(&metadata).unwrap();
                }
                let snapshot_path = root.join("boundary-follow-up-acceptance").join(format!(
                    "{}.json",
                    directive.hash().trim_start_matches("sha256:")
                ));
                if matches!(
                    stop_point,
                    "before_child_outcome_record" | "after_child_end_before_verdict"
                ) && snapshot_path.is_file()
                {
                    std::fs::remove_file(&snapshot_path).unwrap();
                }
                if stop_point == "after_snapshot_before_verdict" {
                    assert_eq!(
                        snapshot_path.is_file(),
                        matches!(
                            child_result,
                            "success_full" | "success_full_after_child_change"
                        ) && contract == "contract_absent",
                        "{row}: snapshot boundary"
                    );
                }
                if !matches!(stop_point, "normal" | "after_round_result_before_end_event") {
                    remove_round_result(root, 1);
                }
                if child_result == "success_full_after_child_change" {
                    if contract == "contract_present" {
                        std::fs::write(root.join("verify_check.py"), "raise SystemExit(1)\n")
                            .unwrap();
                    } else {
                        std::fs::write(root.join("README.md"), "changed after child\n").unwrap();
                    }
                }
                let must_pass = child_result == "success_full"
                    && match contract {
                        "contract_present" => matches!(
                            stop_point,
                            "after_child_end_before_verdict"
                                | "after_snapshot_before_verdict"
                                | "after_verdict_before_run_record"
                                | "after_run_record_before_round_result"
                                | "after_round_result_before_end_event"
                        ),
                        "contract_absent" => matches!(
                            stop_point,
                            "after_snapshot_before_verdict"
                                | "after_verdict_before_run_record"
                                | "after_run_record_before_round_result"
                                | "after_round_result_before_end_event"
                        ),
                        _ => false,
                    };

                match load_check_again_records(root, root, &events) {
                    Ok(records) => {
                        let verdict =
                            run_check_again(root, &events, &records, SnapshotLimits::default())
                                .unwrap();
                        if must_pass {
                            assert!(
                                verdict.passed,
                                "{row}: unchanged pending must pass {}",
                                verdict.stop_reason
                            );
                        } else {
                            assert!(
                                !verdict.passed,
                                "{row}: false success {}",
                                verdict.stop_reason
                            );
                        }
                        if verdict.passed && contract == "contract_absent" {
                            assert!(
                                records.acceptance_snapshot.is_some()
                                    || verdict.confirmation_source.is_some(),
                                "{row}: contract-free success without pinned acceptance"
                            );
                        }
                    }
                    Err(CheckAgainError::NotCheckable) => {
                        assert!(
                            stop_point == "normal"
                                && matches!(
                                    child_result,
                                    "success_full" | "success_full_after_child_change"
                                )
                                && matches!(contract, "contract_present" | "contract_absent"),
                            "{row}: unexpectedly not checkable"
                        );
                    }
                    Err(error) => panic!("{row}: check-again records unavailable: {error:?}"),
                }
                if matches!(child_result, "no_end_record" | "no_end_record_nonzero") {
                    // These rows keep RecoveryRequired in the server lock; the
                    // check_again_without_end_record_keeps_recovery_required_and_blocks_next_requests
                    // and follow_up_without_end_record_and_live_grandchild_keeps_recovery_required
                    // API tests assert the 409 and its recovery code for exit 0 and exit 1.
                    continue;
                }

                let mut restored =
                    BoundaryShell::new(root.join("boundary-confirmations"), Some(events.clone()))
                        .with_workspace_root(root.to_path_buf());
                let restored_identity = restored
                    .restore_latest_terminal()
                    .unwrap_or_else(|error| panic!("{row}: restore failed: {error:#}"))
                    .unwrap_or_else(|| panic!("{row}: restore returned no terminal"));
                let round = restored.next_directive_round("run-001").unwrap();
                let next = restored
                    .begin_directive("next request", "run-001", round)
                    .unwrap_or_else(|error| panic!("{row}: begin failed: {error:#}"))
                    .clone();
                restored
                    .confirm_directive(next.hash())
                    .unwrap_or_else(|error| panic!("{row}: confirm failed: {error:#}"));
                restored
                    .prepare_confirmed_continuation(root, &events, &restored_identity, &next)
                    .unwrap_or_else(|error| panic!("{row}: prepare failed: {error:#}"));
            }
        }
    }
}
