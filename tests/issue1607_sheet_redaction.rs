//! Issue #1607: the rotated-run sheet name suffix keeps the existing sheet
//! writer's redaction path, and the failed-dispatch fallback carries the real
//! (redacted) result reason.

use std::path::Path;

use commandagent::planner::adjudication::contract::IntentId;
use commandagent::planner::profile::ProfileId;
use commandagent::sensitive_data::{SecretCatalog, install_scope, reset_scopes_for_tests};
use commandagent::tui::boundary_shell::ambiguity::{
    ClassifierProvenance, ProposalStatus, RouteProposal,
};
use commandagent::tui::boundary_shell::confirmation::{ExecutionPins, PackSelection};
use commandagent::tui::boundary_shell::family_catalog::TaskFamilyId;
use commandagent::tui::boundary_shell::route::{RouteBasis, RouteCandidate};
use commandagent::tui::boundary_shell::sheet::{
    generate_or_failed_fallback_with_reason, persist_directive_round_for_events_with_suffix,
    persist_for_events_with_suffix,
};
use commandagent::tui::boundary_shell::{BoundaryShell, BoundaryState};

const CANARY: &str = "ISSUE1607_SHEET_SECRET_VALUE";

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

fn identity(root: &Path) -> commandagent::tui::boundary_shell::confirmation::ConfirmationIdentity {
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let mut shell = BoundaryShell::new(root.join("state/boundary-confirmations"), None);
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
    assert!(matches!(
        shell.state(),
        BoundaryState::AwaitingConfirmation { .. }
    ));
    identity
}

#[test]
fn suffixed_sheet_names_use_the_existing_final_sink_redaction_path() {
    reset_scopes_for_tests();
    let temp = tempfile::tempdir().unwrap();
    let identity = identity(temp.path());
    let workspace = Path::new(&identity.workspace);
    let events = workspace.join(".commandagent/runs/run-2/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();
    let mut catalog = SecretCatalog::new();
    catalog.register_credential("TEST_KEY", CANARY).unwrap();
    let _scope = install_scope(catalog, Some(workspace), Some(&events));

    let (sheet, unmeasured) = generate_or_failed_fallback_with_reason(
        &identity,
        Some(&events),
        false,
        true,
        Some(&format!("TASK FAILED: provider said {CANARY}")),
    )
    .unwrap();
    assert!(!sheet.full);
    assert!(!unmeasured);
    assert!(sheet.section5.as_deref().unwrap().contains(CANARY));

    let state = temp.path().join("state");
    let run_path =
        persist_for_events_with_suffix(&state, &identity, &sheet, Some(&events), "-run-run-2")
            .unwrap();
    let run_text = std::fs::read_to_string(&run_path).unwrap();
    assert_eq!(
        run_path.file_name().unwrap().to_str().unwrap(),
        format!(
            "{}-run-run-2.md",
            identity.card_hash().unwrap().trim_start_matches("sha256:")
        )
    );
    assert!(!run_text.contains(CANARY), "{run_text}");
    assert!(run_text.contains("<redacted>"), "{run_text}");
    assert!(run_text.contains("- Status: failed"), "{run_text}");
    assert!(run_text.contains("## 5. Stop reason"), "{run_text}");

    let directive_path = persist_directive_round_for_events_with_suffix(
        &state,
        &identity,
        &sheet,
        1,
        Some(&events),
        "-run-run-2",
    )
    .unwrap();
    let directive_text = std::fs::read_to_string(&directive_path).unwrap();
    assert_eq!(
        directive_path.file_name().unwrap().to_str().unwrap(),
        format!(
            "{}-directive-round-1-run-run-2.md",
            identity.card_hash().unwrap().trim_start_matches("sha256:")
        )
    );
    assert!(!directive_text.contains(CANARY), "{directive_text}");
    assert!(directive_text.contains("<redacted>"), "{directive_text}");

    // The old entry points keep their exact unsuffixed names and behaviour.
    let old_run = commandagent::tui::boundary_shell::sheet::persist_for_events(
        &state,
        &identity,
        &sheet,
        Some(&events),
    )
    .unwrap();
    assert_eq!(
        old_run.file_name().unwrap().to_str().unwrap(),
        format!(
            "{}.md",
            identity.card_hash().unwrap().trim_start_matches("sha256:")
        )
    );
    let old_directive =
        commandagent::tui::boundary_shell::sheet::persist_directive_round_for_events(
            &state,
            &identity,
            &sheet,
            1,
            Some(&events),
        )
        .unwrap();
    assert_eq!(
        old_directive.file_name().unwrap().to_str().unwrap(),
        format!(
            "{}-directive-round-1.md",
            identity.card_hash().unwrap().trim_start_matches("sha256:")
        )
    );
    reset_scopes_for_tests();
}

#[test]
fn fallback_reason_is_redacted_by_the_terminal_presenter_and_never_full() {
    reset_scopes_for_tests();
    let temp = tempfile::tempdir().unwrap();
    let identity = identity(temp.path());
    let workspace = Path::new(&identity.workspace);
    let events = workspace.join(".commandagent/runs/run-2/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();
    let state = temp.path().join("state");
    let mut config = commandagent::config::Config::from_cli(
        <commandagent::cli::Cli as clap::Parser>::parse_from([
            "commandagent",
            "--cwd",
            workspace.to_str().unwrap(),
            "--state-dir",
            state.to_str().unwrap(),
            "--provider",
            "ollama",
            "--model",
            "executor",
            "--planner-provider",
            "ollama",
            "--planner-model",
            "planner",
            "--no-preset",
        ]),
    )
    .unwrap();
    config.eval_events_path = Some(events.clone());
    let mut catalog = SecretCatalog::new();
    catalog.register_credential("TEST_KEY", CANARY).unwrap();
    let _scope = install_scope(catalog, Some(workspace), Some(&events));

    let (sheet, unmeasured) = generate_or_failed_fallback_with_reason(
        &identity,
        Some(&events),
        false,
        true,
        Some(&format!("provider failed with {CANARY}")),
    )
    .unwrap();
    assert!(!sheet.full);
    assert!(!unmeasured);
    let sheet_path =
        persist_for_events_with_suffix(&state, &identity, &sheet, Some(&events), "-run-run-2")
            .unwrap();
    let terminal = commandagent::tui::boundary_shell::acceptance::TerminalPresentation::new(
        identity.card_hash().unwrap(),
        sheet.markdown,
        sheet.full,
        sheet.section5,
    )
    .unwrap();
    let context = commandagent::tui::repl::pack_selection::ReplPackContext::new(
        workspace.to_path_buf(),
        None,
    );
    let display = commandagent::tui::repl::present_and_record_terminal_for_test(
        &config,
        &identity,
        &terminal,
        &context,
        &sheet_path,
    )
    .unwrap();
    assert!(!display.contains(CANARY), "{display}");
    assert!(display.contains("<redacted>"), "{display}");
    assert!(display.contains("Gate 4"), "{display}");
    assert!(!display.contains("Gate 3"), "{display}");
    let transcript =
        std::fs::read_to_string(config.state_dir.join("boundary-transcript.md")).unwrap();
    assert!(!transcript.contains(CANARY), "{transcript}");
    assert!(transcript.contains("<redacted>"), "{transcript}");
    reset_scopes_for_tests();
}
