//! Issue #1414: scope-aware final-sink scrubs for acceptance/directive sheets,
//! directive records, headless JSON, terminal summaries and display sinks.
//! Every value is synthetic and no test mutates the process environment.

use std::path::Path;

use clap::Parser;
use commandagent::planner::adjudication::contract::IntentId;
use commandagent::planner::profile::ProfileId;
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::sensitive_data::{SecretCatalog, install_scope, reset_scopes_for_tests};
use commandagent::state::ConversationMessage;
use commandagent::tools::registry::ToolSpec;
use commandagent::tui::boundary_shell::band_catalog::value_for;
use commandagent::tui::boundary_shell::confirmation::{
    ConfirmationIdentity, ExecutionPins, PackSelection,
};
use commandagent::tui::boundary_shell::family_catalog::TaskFamilyId;
use commandagent::tui::boundary_shell::route::{RouteBasis, RouteCandidate};
use commandagent::tui::boundary_shell::sheet::{self, GeneratedSheet};
use serde_json::json;

static REGISTRY_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn registry_guard() -> std::sync::MutexGuard<'static, ()> {
    REGISTRY_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn identity(root: &Path) -> ConfirmationIdentity {
    let route = RouteCandidate {
        profile: ProfileId::Ingest,
        intent: IntentId::Create,
        family: TaskFamilyId::List,
        bases: vec![RouteBasis {
            rule: "fixture",
            observation: "list".to_string(),
        }],
        contract_ref: "docs/ingest-profile-contract.md",
    };
    ConfirmationIdentity::new(
        "create ingest".to_string(),
        root,
        &route,
        value_for("ingest", IntentId::Create, TaskFamilyId::List).unwrap(),
        ExecutionPins {
            planner_provider: "ollama".to_string(),
            planner_model: "planner".to_string(),
            executor_provider: "ollama".to_string(),
            executor_model: "executor".to_string(),
            preset: "profile".to_string(),
            think: None,
            openai_compatible_base_url: None,
            openai_compatible_context_budget: None,
        },
        PackSelection::None,
    )
    .unwrap()
}

fn write_stop_event(events: &Path, stop_reason: &str) {
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();
    let event = json!({
        "event": "tui_command_stop",
        "effective_profile": "ingest",
        "status": "failed",
        "assurance_level": "failed",
        "runtime_acceptance_status": "failed",
        "final_acceptance_status": "failed",
        "release_gate_status": "failed",
        "stop_reason": stop_reason,
    });
    std::fs::write(events, format!("{event}\n")).unwrap();
}

fn catalog_with(values: &[&str]) -> SecretCatalog {
    let mut catalog = SecretCatalog::new();
    for value in values {
        catalog
            .register_credential("SYNTHETIC_API_KEY", value)
            .unwrap();
    }
    catalog
}

fn assert_no_fragments(text: &str, fragments: &[&str]) {
    for fragment in fragments {
        assert!(!text.contains(fragment), "{fragment:?} leaked: {text}");
    }
    assert!(text.contains("<redacted>"), "no marker: {text}");
}

fn fixture_proposal() -> commandagent::tui::boundary_shell::ambiguity::RouteProposal {
    commandagent::tui::boundary_shell::ambiguity::RouteProposal {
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
        classifier: commandagent::tui::boundary_shell::ambiguity::ClassifierProvenance {
            used: false,
            provider: "ollama".to_string(),
            model: "planner".to_string(),
            prompt_version: "fixture",
            candidate_keys: Vec::new(),
            raw_response_hash: None,
            parse_reason: "deterministic_unique".to_string(),
        },
        status: commandagent::tui::boundary_shell::ambiguity::ProposalStatus::AwaitingConfirmation,
        confirmation_required: true,
    }
}

fn fixture_pins() -> ExecutionPins {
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

fn failure_ready_shell(
    workspace: &Path,
    events: Option<std::path::PathBuf>,
    workspace_root: Option<&Path>,
) -> commandagent::tui::boundary_shell::BoundaryShell {
    if let Some(events) = events.as_deref()
        && let Some(parent) = events.parent()
    {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut shell = commandagent::tui::boundary_shell::BoundaryShell::new(
        workspace.join("state/boundary-confirmations"),
        events,
    );
    if let Some(root) = workspace_root {
        shell = shell.with_workspace_root(root.to_path_buf());
    }
    let card_hash = shell
        .begin_gate_one(
            fixture_proposal(),
            "request",
            workspace,
            fixture_pins(),
            PackSelection::None,
        )
        .unwrap()
        .card_hash()
        .unwrap();
    shell.confirm(&card_hash).unwrap();
    shell.dispatch(|_| Ok("failed".to_string())).unwrap();
    shell
        .present_terminal(
            "# sheet\n\n## 5. Stop reason\nfailed".to_string(),
            false,
            Some("failed".to_string()),
        )
        .unwrap();
    shell
}

fn assert_tree_clean(root: &Path, secret: &str) {
    if !root.exists() {
        return;
    }
    for entry in std::fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            assert_tree_clean(&path, secret);
        } else {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            assert!(
                !text.contains(secret),
                "secret leaked to {}: {text}",
                path.display()
            );
        }
    }
}

#[test]
fn acceptance_sheet_workspace_scope_masks_label_spanning_value_at_persist() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let events = workspace.join("run/events.jsonl");
    let tail = "SYNTHETIC_SHEET_LABEL_TAIL";
    let spanning = format!("## 5. Stop reason\n\n{tail}");
    write_stop_event(&events, tail);
    let identity = identity(&workspace);
    install_scope(catalog_with(&[spanning.as_str()]), Some(&workspace), None);
    commandagent::sensitive_data::set_current(None);
    let generated = sheet::generate(&identity, Some(&events), false).unwrap();
    let state = workspace.join("state");
    let path = sheet::persist(&state, &identity, &generated).unwrap();
    let saved = std::fs::read_to_string(path).unwrap();
    reset_scopes_for_tests();
    assert_no_fragments(&saved, &["SYNTHETIC_SHEET_LABEL", tail]);
}

#[test]
fn acceptance_sheet_overlap_uses_the_report_catalog_before_masking_once() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let events = workspace.join("run/events.jsonl");
    let alpha = "SYNTHETIC_SHEET_OVERLAP_ALPHA";
    let spanning = format!("Stop reason: {alpha}");
    let tail = "ALPHA_BETA_TAIL";
    let combined = format!("{alpha}_BETA_TAIL");
    write_stop_event(&events, &combined);
    let identity = identity(&workspace);
    install_scope(
        catalog_with(&[spanning.as_str(), tail]),
        Some(&workspace),
        Some(&events),
    );
    commandagent::sensitive_data::set_current(None);
    let generated = sheet::generate(&identity, Some(&events), false).unwrap();
    let state = workspace.join("state");
    let path = sheet::persist_for_events(&state, &identity, &generated, Some(&events)).unwrap();
    let saved = std::fs::read_to_string(path).unwrap();
    reset_scopes_for_tests();
    assert_no_fragments(&saved, &["SYNTHETIC_SHEET_OVERLAP", "BETA_TAIL"]);
}

#[test]
fn directive_sheet_persist_masks_metadata_with_workspace_and_events_scope() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let events = workspace.join("run/events.jsonl");
    write_stop_event(&events, "failed");
    let identity = identity(&workspace);
    let secret = "SYNTHETIC_DIRECTIVE_META_SECRET";
    let sheet = GeneratedSheet {
        markdown: format!(
            "# sheet\n\n## Directive continuation metadata\n\n- Continuation plan: {secret}\n"
        ),
        full: false,
        section5: Some("failed".to_string()),
    };
    let state = workspace.join("state");
    install_scope(catalog_with(&[secret]), Some(&workspace), None);
    commandagent::sensitive_data::set_current(None);
    let path = sheet::persist_directive_round(&state, &identity, &sheet, 2).unwrap();
    let saved = std::fs::read_to_string(path).unwrap();
    reset_scopes_for_tests();
    assert_no_fragments(&saved, &[secret]);

    reset_scopes_for_tests();
    install_scope(catalog_with(&[secret]), None, Some(&events));
    commandagent::sensitive_data::set_current(None);
    let path =
        sheet::persist_directive_round_for_events(&state, &identity, &sheet, 2, Some(&events))
            .unwrap();
    let saved = std::fs::read_to_string(path).unwrap();
    reset_scopes_for_tests();
    assert_no_fragments(&saved, &[secret]);
}

#[test]
fn directive_record_persist_masks_raw_with_the_scope_report_catalog() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let events = workspace.join("run/events.jsonl");
    write_stop_event(&events, "failed");
    let alpha = "SYNTHETIC_DIRECTIVE_OVERLAP_ALPHA";
    let spanning = format!("Instruction: {alpha}");
    let tail = "ALPHA_BETA_TAIL";
    let s1 = "SYNTHETIC_DIRECTIVE_S1_TAIL";
    let s1_spanning = format!("- Directive: {s1}");
    let raw = format!("{s1} Please apply {alpha}_BETA_TAIL");
    install_scope(
        catalog_with(&[spanning.as_str(), tail, s1_spanning.as_str()]),
        None,
        Some(&events),
    );
    commandagent::sensitive_data::set_current(None);
    let mut shell = commandagent::tui::boundary_shell::BoundaryShell::new(
        workspace.join("state/boundary-confirmations"),
        Some(events.clone()),
    );
    let proposal = commandagent::tui::boundary_shell::ambiguity::RouteProposal {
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
        classifier: commandagent::tui::boundary_shell::ambiguity::ClassifierProvenance {
            used: false,
            provider: "ollama".to_string(),
            model: "planner".to_string(),
            prompt_version: "fixture",
            candidate_keys: Vec::new(),
            raw_response_hash: None,
            parse_reason: "deterministic_unique".to_string(),
        },
        status: commandagent::tui::boundary_shell::ambiguity::ProposalStatus::AwaitingConfirmation,
        confirmation_required: true,
    };
    let card_hash = shell
        .begin_gate_one(
            proposal,
            "request",
            &workspace,
            ExecutionPins {
                planner_provider: "ollama".to_string(),
                planner_model: "planner".to_string(),
                executor_provider: "ollama".to_string(),
                executor_model: "executor".to_string(),
                preset: "profile".to_string(),
                think: None,
                openai_compatible_base_url: None,
                openai_compatible_context_budget: None,
            },
            PackSelection::None,
        )
        .unwrap()
        .card_hash()
        .unwrap();
    shell.confirm(&card_hash).unwrap();
    shell.dispatch(|_| Ok("failed".to_string())).unwrap();
    shell
        .present_terminal(
            "# sheet\n\n## 5. Stop reason\nfailed".to_string(),
            false,
            Some("failed".to_string()),
        )
        .unwrap();
    let persisted = shell.begin_directive(&raw, "run-001", 1).unwrap().clone();
    persisted.validate().unwrap();
    let mut config = commandagent::config::Config::from_cli(commandagent::cli::Cli::parse_from([
        "commandagent",
        "--cwd",
        &workspace.to_string_lossy(),
        "--model",
        "directive1414",
        "--offline",
    ]))
    .unwrap();
    config.eval_events_path = Some(events.clone());
    let proposal = commandagent::tui::repl::render_directive_proposal_for_test(
        &config,
        "Gate 4",
        &raw,
        persisted.hash(),
        "run-001",
        1,
    );
    reset_scopes_for_tests();
    assert_no_fragments(
        &persisted.artifact().raw,
        &[
            "SYNTHETIC_DIRECTIVE_OVERLAP",
            "BETA_TAIL",
            "SYNTHETIC_DIRECTIVE_S1",
        ],
    );
    assert_no_fragments(
        &proposal,
        &[
            "SYNTHETIC_DIRECTIVE_OVERLAP",
            "BETA_TAIL",
            "SYNTHETIC_DIRECTIVE_S1",
        ],
    );
}

#[test]
fn terminal_card_and_failure_block_mask_overlapping_label_values_with_path_scope() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let events = workspace.join("run/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();
    let alpha = "SYNTHETIC_TERM_OVERLAP_ALPHA";
    let spanning = format!("- Primary stop reason: {alpha}");
    let tail = "ALPHA_BETA_TAIL";
    let combined = format!("{alpha}_BETA_TAIL");
    let event = json!({
        "event": "run_stop",
        "ok": false,
        "status": "failed",
        "primary_reason": combined,
    });
    std::fs::write(&events, format!("{event}\n")).unwrap();
    install_scope(
        catalog_with(&[spanning.as_str(), tail]),
        Some(&workspace),
        Some(&events),
    );
    commandagent::sensitive_data::set_current(None);
    let projection = commandagent::eval_events::project_completion(
        false,
        &commandagent::eval_events::CompletionSnapshot::empty(),
    );
    let card = commandagent::eval_events::render_terminal_summary_card(
        Some(&events),
        &combined,
        &projection,
    );
    let block = commandagent::eval_events::render_tui_command_failure_block(
        Some(&events),
        "fallback",
        &projection,
    );
    reset_scopes_for_tests();
    for (name, text) in [("card", &card), ("block", &block)] {
        for fragment in ["SYNTHETIC_TERM_OVERLAP", "BETA_TAIL"] {
            assert!(
                !text.contains(fragment),
                "{name} leaked {fragment:?}: {text}"
            );
        }
        assert!(text.contains("<redacted>"), "{name} has no marker: {text}");
    }
}

#[test]
fn completion_output_masks_with_report_scope_before_the_early_return_and_scoped_path() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let events = workspace.join("run/events.jsonl");
    write_stop_event(&events, "failed");
    let alpha = "SYNTHETIC_COMPLETION_OVERLAP_ALPHA";
    let spanning = format!("Instruction: {alpha}");
    let tail = "ALPHA_BETA_TAIL";
    let output = format!("failed {alpha}_BETA_TAIL");
    let projection = commandagent::eval_events::project_completion(
        false,
        &commandagent::eval_events::CompletionSnapshot::empty(),
    );
    install_scope(
        catalog_with(&[spanning.as_str(), tail]),
        None,
        Some(&events),
    );
    commandagent::sensitive_data::set_current(None);
    let rendered = commandagent::eval_events::render_tui_completion_output_scoped(
        Some(&events),
        Some(&workspace),
        &output,
        &projection,
    );
    reset_scopes_for_tests();
    assert_no_fragments(&rendered, &["SYNTHETIC_COMPLETION_OVERLAP", "BETA_TAIL"]);
}

struct StaticClient {
    reply: String,
}

impl StaticClient {
    fn new(reply: impl Into<String>) -> Self {
        Self {
            reply: reply.into(),
        }
    }
}

impl ChatClient for StaticClient {
    fn label(&self) -> &str {
        "static-issue1414"
    }

    fn boxed_clone(&self) -> Box<dyn ChatClient> {
        Box::new(Self::new(self.reply.clone()))
    }

    fn chat(
        &mut self,
        _model: &str,
        _messages: &[ConversationMessage],
        _tools: &[ToolSpec],
        _native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        Ok(AssistantReply::text(self.reply.clone()))
    }
}

#[test]
fn slash_command_completion_output_uses_the_events_path_report_catalog() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let s1 = "Stop reason: SYNTHETIC_SLASH_S1_TAIL";
    let s2 = "Instruction: SYNTHETIC_SLASH_S2_PART";
    let overlap_span = "Stop reason: SYNTHETIC_SLASH_OVERLAP_ALPHA";
    let overlap_tail = "ALPHA_BETA_TAIL";
    let workspace_name =
        format!("{s1}__SYNTHETIC_SLASH_S2_PART__SYNTHETIC_SLASH_OVERLAP_ALPHA_BETA_TAIL");
    let workspace = dir.path().join(workspace_name);
    std::fs::create_dir_all(&workspace).unwrap();
    let events = workspace.join("run/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();
    let mut config = commandagent::config::Config::from_cli(commandagent::cli::Cli::parse_from([
        "commandagent",
        "--cwd",
        &workspace.to_string_lossy(),
        "--model",
        "slash1414",
        "--offline",
    ]))
    .unwrap();
    config.eval_events_path = Some(events.clone());
    config.state_dir = workspace.join("state");
    std::fs::create_dir_all(&config.state_dir).unwrap();
    install_scope(
        catalog_with(&[s1, s2, overlap_span, overlap_tail]),
        None,
        Some(&events),
    );
    commandagent::sensitive_data::set_current(None);
    let plan = r#"{"goal":"test","steps":[{"id":"s1","kind":"report","instruction":"say done","expected_paths":[],"verify":[],"expected_result":"pass"}]}"#;
    let mut planner = StaticClient::new(plan);
    let mut execution = StaticClient::new("unused");
    let output = commandagent::tui::slash::handle_command(
        "/plan-steps test",
        &config,
        &mut planner,
        &mut execution,
        &commandagent::tui::NOOP_UI,
    )
    .unwrap();
    reset_scopes_for_tests();
    assert_no_fragments(
        &output,
        &[
            "SYNTHETIC_SLASH_S1",
            "SYNTHETIC_SLASH_S2",
            "SYNTHETIC_SLASH_OVERLAP",
            "BETA_TAIL",
        ],
    );
}

#[test]
fn gate_one_render_uses_the_events_path_report_catalog() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let events = workspace.join("run/events.jsonl");
    let config = commandagent::config::Config::from_cli(commandagent::cli::Cli::parse_from([
        "commandagent",
        "--cwd",
        &workspace.to_string_lossy(),
        "--model",
        "gate1414",
        "--offline",
    ]))
    .unwrap();
    let s1 = "SYNTHETIC_GATE_API_S1_TAIL";
    let s1_spanning = format!("依頼: {s1}");
    let s2 = "SYNTHETIC_GATE_API_S2_PART";
    let s2_spanning = format!("Instruction: {s2}");
    let alpha = "SYNTHETIC_GATE_API_OVERLAP_ALPHA";
    let overlap_spanning = format!("Instruction: {alpha}");
    let tail = "ALPHA_BETA_TAIL";
    let combined = format!("{alpha}_BETA_TAIL");
    let spaced = "SYNTHETIC_GATE_API_SPACE_A  SYNTHETIC_GATE_API_SPACE_B";
    let request = format!("依頼: {s1} {s2} {combined} {spaced} short_first\nshort_second");
    install_scope(
        catalog_with(&[
            s1_spanning.as_str(),
            s2_spanning.as_str(),
            overlap_spanning.as_str(),
            tail,
            spaced,
        ]),
        None,
        Some(&events),
    );
    commandagent::sensitive_data::set_current(None);
    let identity = ConfirmationIdentity::new(
        request,
        &config.workspace_root,
        &RouteCandidate {
            profile: ProfileId::Ingest,
            intent: IntentId::Create,
            family: TaskFamilyId::List,
            bases: vec![RouteBasis {
                rule: "fixture",
                observation: "list".to_string(),
            }],
            contract_ref: "docs/ingest-profile-contract.md",
        },
        value_for("ingest", IntentId::Create, TaskFamilyId::List).unwrap(),
        ExecutionPins {
            planner_provider: "ollama".to_string(),
            planner_model: "planner".to_string(),
            executor_provider: "ollama".to_string(),
            executor_model: "executor".to_string(),
            preset: "profile".to_string(),
            think: None,
            openai_compatible_base_url: None,
            openai_compatible_context_budget: None,
        },
        PackSelection::None,
    )
    .unwrap();
    let locator = commandagent::planner::pack::catalog::PackLocator::new(&config.workspace_root);
    let card = commandagent::tui::boundary_shell::presentation::render_gate_one_for_events(
        &identity,
        &locator,
        Some(&events),
    )
    .unwrap();
    reset_scopes_for_tests();
    for leaked in [
        "SYNTHETIC_GATE_API_S1",
        "SYNTHETIC_GATE_API_S2",
        "SYNTHETIC_GATE_API_OVERLAP",
        "BETA_TAIL",
        "SYNTHETIC_GATE_API_SPACE",
    ] {
        assert!(!card.contains(leaked), "{leaked} leaked: {card}");
    }
    assert!(card.contains("<redacted>"), "{card}");
    assert!(card.contains("short_first short_second"), "{card}");
}

#[test]
fn gate_one_card_preserves_draft_manifest_profile_rows() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let events = workspace.join(".commandagent/runs/draft/events.jsonl");
    install_scope(SecretCatalog::new(), None, Some(&events));
    commandagent::sensitive_data::set_current(None);
    let mut identity = identity(&workspace);
    identity.request = "create  ingest\nsecond line".to_string();
    identity.draft_manifest = Some(
        commandagent::tui::boundary_shell::confirmation::DraftManifestIdentity {
            source: "draft-source".to_string(),
            path: "draft/manifest.toml".to_string(),
            hash: "sha256:draftmanifest".to_string(),
            assurance_ceiling: "static".to_string(),
            base_profile: Some("ingest".to_string()),
        },
    );
    let locator = commandagent::planner::pack::catalog::PackLocator::new(&workspace);
    let card = commandagent::tui::boundary_shell::presentation::render_gate_one_for_events(
        &identity,
        &locator,
        Some(&events),
    )
    .unwrap();
    reset_scopes_for_tests();
    let lines: Vec<&str> = card.lines().collect();
    assert!(
        lines.contains(&"- 依頼: create ingest second line"),
        "{card}"
    );
    assert!(
        lines.contains(&"- プロファイル: ingest（draft / 未承認 / 保証上限 static）"),
        "{card}"
    );
    assert!(
        lines.contains(&"- manifest: sha256:draftmanifest"),
        "{card}"
    );
    assert!(
        lines.iter().any(|line| {
            *line
                == "- overlay: ingest / base: ingest（admitted） / source: draft-source / sha256:draftmanifest"
        }),
        "{card}"
    );
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with("- プロファイル:"))
            .count(),
        1,
        "{card}"
    );
}

#[test]
fn card_and_failure_block_collapse_multiline_fields_without_pushing_headings() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let events = workspace.join(".commandagent/runs/multi/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();
    let long_stop = format!("first line\nsecond line\n{}", "x".repeat(800));
    let long_recovery = format!("command first\ncommand second\n{}", "y".repeat(800));
    let long_yaml = format!("yaml first\nyaml second\n{}", "z".repeat(800));
    let event = json!({
        "event": "run_stop",
        "status": "failed",
        "primary_reason": long_stop,
        "suggested_recovery_command": long_recovery,
        "suggested_recovery_yaml_command": long_yaml,
    });
    std::fs::write(&events, format!("{event}\n")).unwrap();
    install_scope(SecretCatalog::new(), None, Some(&events));
    commandagent::sensitive_data::set_current(None);
    let mut snapshot = commandagent::eval_events::CompletionSnapshot::empty();
    snapshot.recovery_prompt_path = ".anvil/repairs/prompt.md".to_string();
    snapshot.recovery_ultra_plan_path = ".anvil/plans/plan.yaml".to_string();
    let projection = commandagent::eval_events::project_completion(false, &snapshot);
    let card = commandagent::eval_events::render_terminal_summary_card_for_scope(
        Some(&events),
        Some(&workspace),
        &long_stop,
        &projection,
    );
    let block = commandagent::eval_events::render_tui_command_failure_block_for_scope(
        Some(&events),
        Some(&workspace),
        "fallback",
        &projection,
    );
    reset_scopes_for_tests();
    assert!(
        card.contains("- Primary stop reason: first line second line"),
        "{card}"
    );
    assert!(
        !card.lines().any(|line| line.trim() == "second line"),
        "{card}"
    );
    assert!(card.contains("- Recovery prompt:"), "{card}");
    assert!(card.contains("- Next action:"), "{card}");
    assert!(card.lines().count() <= 25, "{card}");
    for expected in [
        "Primary stop reason: first line second line",
        "Recovery prompt command: command first command second",
        "Recovery UltraPlan command: yaml first yaml second",
        "Run summary:",
    ] {
        assert!(block.contains(expected), "missing {expected}: {block}");
    }
    for line in block.lines() {
        assert!(
            line.chars().count() <= 525,
            "field line overflowed: {} chars: {line}",
            line.chars().count()
        );
    }
    assert!(
        !block.lines().any(|line| line.trim() == "command second"),
        "{block}"
    );
}

#[test]
fn normalization_does_not_recreate_registered_values() {
    let _guard = registry_guard();
    let cases: &[(&str, &[&str])] = &[
        ("AB12 CD34", &["AB12  CD34", "AB12\nCD34"]),
        ("AB12\nCD34", &["AB12\nCD34", "AB12  CD34"]),
    ];
    for (registered, inputs) in cases {
        for input in *inputs {
            reset_scopes_for_tests();
            let dir = tempfile::tempdir().unwrap();
            let workspace = std::fs::canonicalize(dir.path()).unwrap();
            let events = workspace.join(".commandagent/runs/norm/events.jsonl");
            std::fs::create_dir_all(events.parent().unwrap()).unwrap();
            write_stop_event(&events, input);
            install_scope(catalog_with(&[registered]), None, Some(&events));
            commandagent::sensitive_data::set_current(None);
            let mut identity = identity(&workspace);
            identity.request = format!("request {input} end");
            let locator = commandagent::planner::pack::catalog::PackLocator::new(&workspace);
            let gate_card =
                commandagent::tui::boundary_shell::presentation::render_gate_one_for_events(
                    &identity,
                    &locator,
                    Some(&events),
                )
                .unwrap();
            let projection = commandagent::eval_events::project_completion(
                false,
                &commandagent::eval_events::CompletionSnapshot::empty(),
            );
            let card = commandagent::eval_events::render_terminal_summary_card_for_scope(
                Some(&events),
                Some(&workspace),
                input,
                &projection,
            );
            let block = commandagent::eval_events::render_tui_command_failure_block_for_scope(
                Some(&events),
                Some(&workspace),
                input,
                &projection,
            );
            reset_scopes_for_tests();
            for (name, text) in [("gate1", &gate_card), ("card", &card), ("failure", &block)] {
                assert!(!text.contains("AB12"), "{name} leaked AB12: {text}");
                let folded = text.split_whitespace().collect::<Vec<_>>().join(" ");
                assert!(
                    !folded.contains("AB12 CD34"),
                    "{name} leaked folded secret: {text}"
                );
                assert!(text.contains("<redacted>"), "{name} has no marker: {text}");
            }
        }
    }
}

#[test]
fn masked_headings_keep_gate_one_card_and_failure_fields_bounded() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let events = workspace.join(".commandagent/runs/masked/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();
    let tail = "x".repeat(800);
    let card_secret = "SYNTHETIC_MASKED_CARD_HEAD";
    let gate_secret = "SYNTHETIC_MASKED_GATE_HEAD";
    let block_secret = "SYNTHETIC_MASKED_BLOCK_HEAD";
    let card_span = format!("- Primary stop reason: {card_secret}");
    let gate_span = format!("- 依頼: {gate_secret}");
    let block_span = format!("Primary stop reason: {block_secret}");
    install_scope(
        catalog_with(&[card_span.as_str(), gate_span.as_str(), block_span.as_str()]),
        None,
        Some(&events),
    );
    commandagent::sensitive_data::set_current(None);
    let mut identity = identity(&workspace);
    identity.request = format!("{gate_secret}{tail}");
    let locator = commandagent::planner::pack::catalog::PackLocator::new(&workspace);
    let gate = commandagent::tui::boundary_shell::presentation::render_gate_one_for_events(
        &identity,
        &locator,
        Some(&events),
    )
    .unwrap();
    let projection = commandagent::eval_events::project_completion(
        false,
        &commandagent::eval_events::CompletionSnapshot::empty(),
    );
    let card = commandagent::eval_events::render_terminal_summary_card_for_scope(
        Some(&events),
        Some(&workspace),
        &format!("{card_secret}{tail}"),
        &projection,
    );
    write_stop_event(&events, &format!("{block_secret}{tail}"));
    let block = commandagent::eval_events::render_tui_command_failure_block_for_scope(
        Some(&events),
        Some(&workspace),
        "fallback",
        &projection,
    );
    reset_scopes_for_tests();
    for (name, text) in [("gate1", &gate), ("card", &card), ("failure", &block)] {
        for secret in [card_secret, gate_secret, block_secret] {
            assert!(!text.contains(secret), "{name} leaked {secret}: {text}");
        }
        if name != "gate1" {
            for line in text.lines() {
                assert!(
                    line.chars().count() <= 525,
                    "{name} line overflowed: {} chars: {line}",
                    line.chars().count()
                );
            }
        }
    }
    assert!(gate.contains("# Gate 1"), "{gate}");
    assert!(card.contains("- Next action:"), "{card}");
    assert!(block.contains("Run summary:"), "{block}");
}

#[test]
fn fail_closed_returns_fixed_text_without_input_lines() {
    let _guard = registry_guard();
    let input = "# AB12\n\nCD34\n# CD34";
    for registered in ["AB12\nCD34", "AB12 CD34"] {
        reset_scopes_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let workspace = std::fs::canonicalize(dir.path()).unwrap();
        let events = workspace.join(".commandagent/runs/fc/events.jsonl");
        std::fs::create_dir_all(events.parent().unwrap()).unwrap();
        let mut config =
            commandagent::config::Config::from_cli(commandagent::cli::Cli::parse_from([
                "commandagent",
                "--cwd",
                &workspace.to_string_lossy(),
                "--model",
                "fc1414",
                "--offline",
            ]))
            .unwrap();
        config.eval_events_path = Some(events.clone());
        config.state_dir = workspace.join("state");
        std::fs::create_dir_all(&config.state_dir).unwrap();
        install_scope(catalog_with(&[registered]), None, Some(&events));
        commandagent::sensitive_data::set_current(None);
        let persisted = commandagent::tui::boundary_shell::directive::persist(
            &config.state_dir.join("boundary-directives"),
            input,
            "run-fc",
            1,
            Some(&events),
            Some(&workspace),
        )
        .unwrap();
        let projection = commandagent::eval_events::project_completion(
            false,
            &commandagent::eval_events::CompletionSnapshot::empty(),
        );
        let output = commandagent::eval_events::render_tui_completion_output_scoped(
            Some(&events),
            Some(&workspace),
            input,
            &projection,
        );
        let identity = identity(&workspace);
        let terminal = commandagent::tui::boundary_shell::acceptance::TerminalPresentation::new(
            identity.card_hash().unwrap(),
            input.to_string(),
            false,
            Some(input.to_string()),
        )
        .unwrap();
        let pack_context = commandagent::tui::repl::pack_selection::ReplPackContext::new(
            config.workspace_root.clone(),
            None,
        );
        let sheet_path = config.state_dir.join("sheet.md");
        std::fs::write(&sheet_path, "# sheet\n").unwrap();
        let display = commandagent::tui::repl::present_and_record_terminal_for_test(
            &config,
            &identity,
            &terminal,
            &pack_context,
            &sheet_path,
        )
        .unwrap();
        let transcript =
            std::fs::read_to_string(config.state_dir.join("boundary-transcript.md")).unwrap();
        reset_scopes_for_tests();
        for (name, text) in [
            ("directive", persisted.artifact().raw.as_str()),
            ("completion", output.as_str()),
            ("display", display.as_str()),
            ("transcript", transcript.as_str()),
        ] {
            assert!(!text.contains("AB12"), "{name} leaked AB12: {text}");
            assert!(!text.contains("CD34"), "{name} leaked CD34: {text}");
            assert!(text.contains("<redacted>"), "{name} has no marker: {text}");
            assert!(
                !text
                    .lines()
                    .any(|line| line.starts_with("# AB12") || line == "# CD34"),
                "{name} kept an input heading line: {text}"
            );
        }
        assert_eq!(display, "# Gate 4 — Failure and next action\n\n<redacted>");
        assert!(
            transcript.contains(
                "# Gate 4 — Failure and next action\n\n<redacted>\n\nSheet path: <redacted>"
            ),
            "{transcript}"
        );
    }
}

#[test]
fn unbounded_sinks_preserve_long_lines_with_whitespace_and_indentation() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let events = workspace.join(".commandagent/runs/long/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();
    install_scope(SecretCatalog::new(), None, Some(&events));
    commandagent::sensitive_data::set_current(None);
    let line = format!(
        "  {}  {}  {}",
        "a".repeat(200),
        "b".repeat(200),
        "c".repeat(200)
    );
    assert!(line.chars().count() > 600);
    let persisted = commandagent::tui::boundary_shell::directive::persist(
        &workspace.join("state/boundary-directives"),
        &line,
        "run-long",
        1,
        Some(&events),
        Some(&workspace),
    )
    .unwrap();
    let projection = commandagent::eval_events::project_completion(
        false,
        &commandagent::eval_events::CompletionSnapshot::empty(),
    );
    let output = commandagent::eval_events::render_tui_completion_output_scoped(
        Some(&events),
        Some(&workspace),
        &line,
        &projection,
    );
    let identity = identity(&workspace);
    let sheet = GeneratedSheet {
        markdown: format!("# sheet\n\n{line}\n"),
        full: false,
        section5: Some("failed".to_string()),
    };
    let path =
        sheet::persist_for_events(&workspace.join("state"), &identity, &sheet, Some(&events))
            .unwrap();
    let saved = std::fs::read_to_string(path).unwrap();
    reset_scopes_for_tests();
    assert_eq!(persisted.artifact().raw, line);
    assert!(
        output.contains(&line),
        "completion output changed: {output}"
    );
    assert!(saved.contains(&line), "sheet changed: {saved}");
}

#[test]
fn masked_headings_do_not_corrupt_following_fixed_lines() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let events = workspace.join(".commandagent/runs/headings/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();
    let tail = "x".repeat(800);
    let card_secret = "SYNTHETIC_MASKED_TABLE_HEAD";
    let block_secret = "SYNTHETIC_MASKED_PHASE_HEAD";
    let work = "新しい機能を作成 (create): データ取り込みパイプライン (ingest) / 一覧 (list)";
    let card_span = format!("- Primary stop reason: {card_secret}");
    let block_span = format!("Primary stop reason: {block_secret}");
    let work_span = format!("- 作業内容: {work}");
    install_scope(
        catalog_with(&[card_span.as_str(), block_span.as_str(), work_span.as_str()]),
        None,
        Some(&events),
    );
    commandagent::sensitive_data::set_current(None);
    let projection = commandagent::eval_events::project_completion(
        false,
        &commandagent::eval_events::CompletionSnapshot::empty(),
    );
    let card = commandagent::eval_events::render_terminal_summary_card_for_scope(
        Some(&events),
        Some(&workspace),
        &format!("{card_secret}{tail}"),
        &projection,
    );
    write_stop_event(&events, &format!("{block_secret}{tail}"));
    let block = commandagent::eval_events::render_tui_command_failure_block_for_scope(
        Some(&events),
        Some(&workspace),
        "fallback",
        &projection,
    );
    let mut identity = identity(&workspace);
    identity.request = "request".to_string();
    let locator = commandagent::planner::pack::catalog::PackLocator::new(&workspace);
    let gate = commandagent::tui::boundary_shell::presentation::render_gate_one_for_events(
        &identity,
        &locator,
        Some(&events),
    )
    .unwrap();
    reset_scopes_for_tests();
    assert!(
        card.lines()
            .any(|line| line == "| persistence_after_reload | not_applicable |"),
        "{card}"
    );
    assert!(
        block
            .lines()
            .any(|line| line == "Phases completed: unknown"),
        "{block}"
    );
    assert!(gate.lines().any(|line| line == "## 必須チェック"), "{gate}");
    assert!(gate.lines().any(|line| line == "## 確認"), "{gate}");
    assert!(
        gate.lines().any(|line| line.contains("/confirm sha256:")),
        "{gate}"
    );
}

#[test]
fn card_and_failure_line_cap_applies_to_value_not_heading() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let events = workspace.join(".commandagent/runs/width/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();
    write_stop_event(&events, &"w".repeat(500));
    install_scope(SecretCatalog::new(), None, Some(&events));
    commandagent::sensitive_data::set_current(None);
    let projection = commandagent::eval_events::project_completion(
        false,
        &commandagent::eval_events::CompletionSnapshot::empty(),
    );
    let card = commandagent::eval_events::render_terminal_summary_card_for_scope(
        Some(&events),
        Some(&workspace),
        &"v".repeat(500),
        &projection,
    );
    let block = commandagent::eval_events::render_tui_command_failure_block_for_scope(
        Some(&events),
        Some(&workspace),
        "fallback",
        &projection,
    );
    reset_scopes_for_tests();
    let card_line = card
        .lines()
        .find_map(|line| line.strip_prefix("- Primary stop reason: "))
        .unwrap_or_else(|| panic!("no card primary line: {card}"));
    assert_eq!(card_line.chars().count(), 500, "{card}");
    let block_line = block
        .lines()
        .find_map(|line| line.strip_prefix("Primary stop reason: "))
        .unwrap_or_else(|| panic!("no failure primary line: {block}"));
    assert_eq!(block_line.chars().count(), 500, "{block}");
}

fn directive_continuation(
    workspace: &Path,
    directive: &commandagent::tui::boundary_shell::directive::PersistedDirective,
    target_run_id: &str,
) -> commandagent::tui::boundary_shell::directive::DirectiveContinuation {
    let plan_path = workspace.join("directive-plan.yaml");
    std::fs::write(&plan_path, "goal: directive\n").unwrap();
    commandagent::tui::boundary_shell::directive::DirectiveContinuation {
        plan_path,
        plan_workspace_path: "directive-plan.yaml".to_string(),
        target_run_id: target_run_id.to_string(),
        directive_round: 1,
        directive_hash: directive.hash().to_string(),
        regression_freeze: None,
    }
}

#[test]
fn workspace_only_scope_masks_boundary_shell_directive_records_and_proposal() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let secret = "SYNTHETIC_WS_ONLY_DIRECTIVE_51";
    let events = workspace.join("custom-events/events.jsonl");
    let mut config = commandagent::config::Config::from_cli(commandagent::cli::Cli::parse_from([
        "commandagent",
        "--cwd",
        &workspace.to_string_lossy(),
        "--model",
        "wsonly1414",
        "--offline",
    ]))
    .unwrap();
    config.eval_events_path = Some(events.clone());
    install_scope(catalog_with(&[secret]), Some(&workspace), None);
    commandagent::sensitive_data::set_current(None);
    let mut shell = failure_ready_shell(&workspace, Some(events.clone()), Some(&workspace));
    let raw = format!("apply {secret}");
    let directive = shell.begin_directive(&raw, "run-001", 1).unwrap().clone();
    directive.validate().unwrap();
    assert!(!directive.artifact().raw.contains(secret));
    assert_tree_clean(&workspace.join("state/boundary-directives"), secret);
    assert_tree_clean(&workspace.join("state/boundary-sessions"), secret);
    shell.confirm_directive(directive.hash()).unwrap();
    let continuation = directive_continuation(&workspace, &directive, "run-001");
    shell
        .dispatch_directive(&continuation, || {
            let event = json!({
                "event": "tui_command_stop",
                "status": "failed",
                "verdict": format!("verdict {secret}"),
                "stop_reason": format!("stop {secret}"),
            });
            std::fs::write(&events, format!("{event}\n")).unwrap();
            Ok("done".to_string())
        })
        .unwrap();
    assert_tree_clean(&workspace.join("state/boundary-sessions"), secret);
    let proposal = commandagent::tui::repl::render_directive_proposal_for_test(
        &config,
        "Gate 4",
        &raw,
        directive.hash(),
        "run-001",
        1,
    );
    let projection = commandagent::eval_events::project_completion(
        false,
        &commandagent::eval_events::CompletionSnapshot::empty(),
    );
    let card = commandagent::eval_events::render_terminal_summary_card_for_scope(
        Some(&events),
        Some(&workspace),
        &format!("failed {secret}"),
        &projection,
    );
    let block = commandagent::eval_events::render_tui_command_failure_block_for_scope(
        Some(&events),
        Some(&workspace),
        &format!("failed {secret}"),
        &projection,
    );
    reset_scopes_for_tests();
    for (name, text) in [
        ("proposal", &proposal),
        ("card", &card),
        ("failure", &block),
    ] {
        assert!(!text.contains(secret), "{name} leaked: {text}");
        assert!(text.contains("<redacted>"), "{name} has no marker: {text}");
    }
}

#[test]
fn workspace_scope_fallback_from_standard_events_path_masks_directive_and_cards() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let secret = "SYNTHETIC_WS_FALLBACK_SECRET_52";
    let events = workspace.join(".commandagent/runs/run-fallback/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();
    install_scope(catalog_with(&[secret]), Some(&workspace), None);
    commandagent::sensitive_data::set_current(None);
    let mut shell = failure_ready_shell(&workspace, Some(events.clone()), None);
    let raw = format!("apply {secret}");
    let directive = shell
        .begin_directive(&raw, "run-fallback", 1)
        .unwrap()
        .clone();
    assert!(!directive.artifact().raw.contains(secret));
    assert_tree_clean(&workspace.join("state/boundary-directives"), secret);
    shell.confirm_directive(directive.hash()).unwrap();
    let continuation = directive_continuation(&workspace, &directive, "run-fallback");
    shell
        .dispatch_directive(&continuation, || {
            let event = json!({
                "event": "tui_command_stop",
                "status": "failed",
                "verdict": format!("verdict {secret}"),
                "stop_reason": format!("stop {secret}"),
            });
            std::fs::write(&events, format!("{event}\n")).unwrap();
            Ok("done".to_string())
        })
        .unwrap();
    assert_tree_clean(&workspace.join("state/boundary-sessions"), secret);
    let projection = commandagent::eval_events::project_completion(
        false,
        &commandagent::eval_events::CompletionSnapshot::empty(),
    );
    let card = commandagent::eval_events::render_terminal_summary_card(
        Some(&events),
        &format!("failed {secret}"),
        &projection,
    );
    let block = commandagent::eval_events::render_tui_command_failure_block(
        Some(&events),
        &format!("failed {secret}"),
        &projection,
    );
    reset_scopes_for_tests();
    for (name, text) in [("card", &card), ("failure", &block)] {
        assert!(!text.contains(secret), "{name} leaked: {text}");
        assert!(text.contains("<redacted>"), "{name} has no marker: {text}");
    }
}

#[test]
fn terminal_card_and_failure_block_scrub_cross_line_values() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let events = workspace.join("run/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();
    let card_secret = "AB12\n- Phases completed";
    let primary_secret = "AB12\nRecovery prompt command";
    let summary_secret = "AB12\nRun summary";
    let event = json!({
        "event": "fixture",
        "suggested_recovery_yaml_command": "AB12",
    });
    std::fs::write(&events, format!("{event}\n")).unwrap();
    install_scope(
        catalog_with(&[card_secret, primary_secret, summary_secret]),
        Some(&workspace),
        Some(&events),
    );
    commandagent::sensitive_data::set_current(None);
    let projection = commandagent::eval_events::project_completion(
        false,
        &commandagent::eval_events::CompletionSnapshot::empty(),
    );
    let card =
        commandagent::eval_events::render_terminal_summary_card(Some(&events), "AB12", &projection);
    let block = commandagent::eval_events::render_tui_command_failure_block(
        Some(&events),
        "AB12",
        &projection,
    );
    reset_scopes_for_tests();
    for (name, text) in [("card", &card), ("block", &block)] {
        assert!(!text.contains("AB12"), "{name} leaked AB12: {text}");
        assert!(!text.contains(card_secret), "{name} leaked S1: {text}");
        assert!(text.contains("<redacted>"), "{name} has no marker: {text}");
    }
}

#[test]
fn acceptance_sheet_generate_keeps_raw_values_for_the_final_sink() {
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let events = workspace.join("run/events.jsonl");
    let secret = "SYNTHETIC_SHEET_RAW_TRANSFER_42";
    write_stop_event(&events, &format!("failed {secret}"));
    let identity = identity(&workspace);
    install_scope(catalog_with(&[secret]), Some(&workspace), Some(&events));
    commandagent::sensitive_data::set_current(None);
    let generated = sheet::generate(&identity, Some(&events), false).unwrap();
    assert!(
        generated.markdown.contains(secret),
        "{}",
        generated.markdown
    );
    assert!(
        generated
            .section5
            .as_deref()
            .unwrap_or_default()
            .contains(secret),
        "{:?}",
        generated.section5
    );
    let state = workspace.join("state");
    let path = sheet::persist_for_events(&state, &identity, &generated, Some(&events)).unwrap();
    let saved = std::fs::read_to_string(path).unwrap();
    reset_scopes_for_tests();
    assert_no_fragments(&saved, &[secret]);
}

#[test]
fn corpus_fixture_covers_final_sink_fragments() {
    let fixture = include_str!("corpus/apps/issue1414-final-sink-scrub/fixtures/cases.json");
    let value: serde_json::Value = serde_json::from_str(fixture).unwrap();
    let cases = value["cases"].as_array().unwrap();
    assert!(cases.len() >= 6, "{fixture}");
    let groups: Vec<&str> = cases
        .iter()
        .filter_map(|case| case["group"].as_str())
        .collect();
    for expected in ["s1-label-spanning", "s2-partial-value", "s1-s2-overlap"] {
        assert!(
            groups.contains(&expected),
            "fixture missing group {expected}: {groups:?}"
        );
    }
    let _guard = registry_guard();
    reset_scopes_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let events = workspace.join("run/events.jsonl");
    let identity = identity(&workspace);
    let state = workspace.join("state");
    for case in cases {
        let value = case["value"].as_str().unwrap();
        let fragments: Vec<&str> = case["fragments"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|value| value.as_str())
            .collect();
        let values: Vec<&str> = case["values"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|value| value.as_str())
            .collect();
        reset_scopes_for_tests();
        write_stop_event(&events, value);
        install_scope(catalog_with(&values), Some(&workspace), Some(&events));
        commandagent::sensitive_data::set_current(None);
        let generated = sheet::generate(&identity, Some(&events), false).unwrap();
        let path = sheet::persist_for_events(&state, &identity, &generated, Some(&events)).unwrap();
        let saved = std::fs::read_to_string(path).unwrap();
        assert_no_fragments(&saved, &fragments);
    }
    reset_scopes_for_tests();
}
