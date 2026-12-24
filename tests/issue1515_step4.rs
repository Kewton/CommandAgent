//! Issue #1515 step 4: Gate 1 and REPL behavior for declared verification.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use clap::Parser;
use commandagent::cli::Cli;
use commandagent::config::Config;
use commandagent::planner::pack::catalog::PackLocator;
use commandagent::planner::run_ultra_plan_with_ui;
use commandagent::planner::step_plan::StepPlan;
use commandagent::planner::ultra_plan::{UltraPhase, UltraPlan};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, ToolCall};
use commandagent::tools::registry::ToolSpec;
use commandagent::tui::NOOP_UI;
use commandagent::tui::boundary_shell::confirmation::{
    ConfirmationIdentity, ExecutionPins, PackSelection,
};
use commandagent::tui::boundary_shell::generic_route::fallback_proposal;
use commandagent::tui::boundary_shell::locale::GateOneLocale;
use commandagent::tui::boundary_shell::presentation::render_gate_one_with_locale;
use commandagent::tui::boundary_shell::route::{
    ExplicitRouteBinding, RouteRequest, deterministic_route,
};
use commandagent::tui::boundary_shell::sheet::generate_with_outcome;
use commandagent::tui::boundary_shell::{BoundaryShell, BoundaryState, GateOneOptions};
use commandagent::tui::slash::handle_command;
use serde_json::{Value, json};

const MODEL: &str = "issue-1515-step4-model";

#[derive(Clone)]
struct ScriptedProvider {
    replies: Arc<Mutex<Vec<AssistantReply>>>,
}

impl ScriptedProvider {
    fn new(replies: Vec<AssistantReply>) -> Self {
        Self {
            replies: Arc::new(Mutex::new(replies)),
        }
    }
}

impl ChatClient for ScriptedProvider {
    fn label(&self) -> &str {
        "issue1515-step4-scripted"
    }

    fn supports_native_tools(&self, _model: &str) -> bool {
        true
    }

    fn boxed_clone(&self) -> Box<dyn ChatClient> {
        Box::new(self.clone())
    }

    fn chat(
        &mut self,
        _model: &str,
        _messages: &[ConversationMessage],
        _tools: &[ToolSpec],
        _native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        let mut replies = self.replies.lock().unwrap();
        anyhow::ensure!(!replies.is_empty(), "scripted provider exhausted");
        Ok(replies.remove(0))
    }
}

fn scripted_write(path: &str, content: &str) -> AssistantReply {
    AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new(
            "Write",
            json!({"path": path, "content": content}),
        )],
        prompt_tokens: None,
        completion_tokens: None,
    }
}

fn config(root: &Path, declared: bool) -> Config {
    let state_dir = root.join(".commandagent/state");
    let mut args = vec![
        "commandagent",
        "--no-preset",
        "--cwd",
        root.to_str().unwrap(),
        "--state-dir",
        state_dir.to_str().unwrap(),
        "--provider",
        "ollama",
        "--model",
        MODEL,
        "--planner-provider",
        "ollama",
        "--planner-model",
        MODEL,
        "--yes",
    ];
    if declared {
        args.extend(["--verify-cmd", "test -f output.txt"]);
    }
    args.extend(["--ultra-plan-run", "Write output file"]);
    let mut config = Config::from_cli(Cli::parse_from(args)).unwrap();
    config.eval_events_path = Some(root.join(".commandagent/events.jsonl"));
    config.yes = true;
    config
}

fn ultra_plan() -> UltraPlan {
    UltraPlan {
        goal: "Write output file".to_string(),
        profile: "generic".to_string(),
        style: "default".to_string(),
        intent: "create".to_string(),
        phases: vec![
            UltraPhase {
                id: "phase-1".to_string(),
                prompt: "Write output.txt".to_string(),
            },
            UltraPhase {
                id: "phase-2".to_string(),
                prompt: "Confirm output.txt".to_string(),
            },
        ],
    }
}

fn run_promotion_flow(declared: bool) -> Vec<Value> {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("pyproject.toml"),
        "[project]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let config = config(root.path(), declared);
    let mut step_plan = StepPlan::single("Write output.txt");
    step_plan.steps[0].kind = "implement".to_string();
    step_plan.steps[0]
        .expected_paths
        .push("output.txt".to_string());
    let step_json = serde_json::to_string(&step_plan).unwrap();
    let mut planner = ScriptedProvider::new(vec![
        AssistantReply::text(step_json.clone()),
        AssistantReply::text(step_json),
    ]);
    let mut execution = ScriptedProvider::new(vec![
        scripted_write("output.txt", "done\n"),
        scripted_write("output.txt", "done\n"),
    ]);
    let _result = run_ultra_plan_with_ui(
        &mut planner,
        &mut execution,
        &ultra_plan(),
        &config,
        &NOOP_UI,
    );
    std::fs::read_to_string(config.eval_events_path.as_ref().unwrap())
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

#[test]
fn declared_verification_refuses_profile_promotion_at_phase_boundary() {
    let declared_events = run_promotion_flow(true);
    assert!(
        !declared_events
            .iter()
            .any(|event| event["event"] == "profile_reinferred"),
        "{declared_events:#?}"
    );
    let final_acceptance = declared_events
        .iter()
        .find(|event| event["event"] == "ultra_final_acceptance")
        .unwrap_or_else(|| panic!("{declared_events:#?}"));
    assert_eq!(final_acceptance["profile"], "generic");

    let undeclared_events = run_promotion_flow(false);
    assert!(
        undeclared_events
            .iter()
            .any(|event| event["event"] == "profile_reinferred"),
        "{undeclared_events:#?}"
    );
}

fn pins() -> ExecutionPins {
    ExecutionPins {
        planner_provider: "ollama".to_string(),
        planner_model: MODEL.to_string(),
        executor_provider: "ollama".to_string(),
        executor_model: MODEL.to_string(),
        preset: "profile".to_string(),
        think: None,
        openai_compatible_base_url: None,
        openai_compatible_context_budget: None,
    }
}

fn declared_identity(
    root: &Path,
    events: &Path,
    declared: &[&str],
    suppressed: &str,
) -> (BoundaryShell, ConfirmationIdentity) {
    let deterministic = deterministic_route(RouteRequest {
        request: "Create the answer",
        workspace: root,
        explicit: ExplicitRouteBinding::default(),
    });
    let proposal = fallback_proposal(&deterministic, "Create the answer", "ollama", MODEL, None);
    let locator = PackLocator::new(root);
    let mut shell = BoundaryShell::new(
        root.join(".commandagent/boundary-confirmations"),
        Some(events.to_path_buf()),
    );
    let identity = shell
        .begin_gate_one_with_locator_and_recovery_and_declaration(
            proposal,
            "Create the answer",
            root,
            pins(),
            PackSelection::None,
            commandagent::tui::boundary_shell::GateOneDeclarationOptions::new(
                GateOneOptions {
                    locator: Some(&locator),
                    recovery_plan_auto_runs: 0,
                },
                declared
                    .iter()
                    .map(|command| (*command).to_string())
                    .collect(),
                suppressed.to_string(),
            ),
        )
        .unwrap()
        .clone();
    (shell, identity)
}

fn write_events(path: &Path, events: &[Value]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path,
        events
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .unwrap();
}

fn full_generic_events(mark: &str, commands: &[&str]) -> Vec<Value> {
    vec![
        json!({"event": "tui_command_start", "command": "/ultra-plan-run"}),
        json!({
            "event": "declared_verify_result",
            "commands": commands,
            "commands_passed": !mark.is_empty(),
            "verified_mark": mark,
            "verify_command_results": commands.iter().map(|command| json!({
                "command": command,
                "exit_code": 0,
                "status": "passed",
                "source": "declared",
            })).collect::<Vec<_>>(),
        }),
        json!({
            "event": "tui_command_stop",
            "effective_profile": "generic",
            "profile": "generic",
            "status": "completed",
            "ok": true,
            "assurance_level": "full",
            "assurance_reason": "declared_verify_command_passed",
            "runtime_acceptance_status": "pass",
            "final_acceptance_status": "full",
            "release_gate_status": "pass",
            "declared_verify_commands": commands,
            "verified_mark": mark,
        }),
    ]
}

#[test]
fn repl_card_approval_runs_declared_baseline_before_first_provider_call() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("marker.py"),
        "from pathlib import Path\nPath('marker.txt').write_text('ran')\n",
    )
    .unwrap();
    let state_dir = root.path().join(".commandagent/state");
    let events_path = root.path().join(".commandagent/events.jsonl");
    let config = Config::from_cli(Cli::parse_from([
        "commandagent",
        "--no-preset",
        "--cwd",
        root.path().to_str().unwrap(),
        "--state-dir",
        state_dir.to_str().unwrap(),
        "--provider",
        "ollama",
        "--model",
        MODEL,
        "--planner-provider",
        "ollama",
        "--planner-model",
        MODEL,
        "--verify-cmd",
        "python3 marker.py",
    ]))
    .unwrap();
    let (mut shell, identity) =
        declared_identity(root.path(), &events_path, &["python3 marker.py"], "");
    let locator = PackLocator::new(root.path());
    let card = render_gate_one_with_locale(&identity, &locator, GateOneLocale::En).unwrap();
    assert!(card.contains("python3 marker.py"), "{card}");
    assert!(
        !root.path().join("marker.txt").exists(),
        "no run at card display"
    );
    shell.confirm(&identity.card_hash().unwrap()).unwrap();
    assert!(
        !root.path().join("marker.txt").exists(),
        "no run before dispatch after approval"
    );

    struct CheckingProvider {
        marker: PathBuf,
        calls: Arc<AtomicUsize>,
    }
    impl ChatClient for CheckingProvider {
        fn label(&self) -> &str {
            "baseline-marker-check"
        }
        fn supports_native_tools(&self, _model: &str) -> bool {
            true
        }
        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(Self {
                marker: self.marker.clone(),
                calls: Arc::clone(&self.calls),
            })
        }
        fn chat(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            assert!(
                self.marker.is_file(),
                "the declared baseline must run before the first provider call"
            );
            self.calls.fetch_add(1, Ordering::SeqCst);
            anyhow::bail!("stop after recording the baseline")
        }
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let mut planner = CheckingProvider {
        marker: root.path().join("marker.txt"),
        calls: Arc::clone(&calls),
    };
    let mut execution = CheckingProvider {
        marker: root.path().join("marker.txt"),
        calls: Arc::clone(&calls),
    };
    let mut dispatch_config = config.clone();
    dispatch_config.eval_events_path = Some(events_path.clone());
    dispatch_config.profile = "generic".to_string();
    dispatch_config.profile_explicit = true;
    dispatch_config.profile_inference = None;
    let result = shell.dispatch(|_| {
        handle_command(
            "/ultra-plan-run --profile generic Create the answer",
            &dispatch_config,
            &mut planner,
            &mut execution,
            &NOOP_UI,
        )
    });
    assert!(result.is_err(), "provider stopped the run after recording");
    assert!(root.path().join("marker.txt").is_file());
    assert!(calls.load(Ordering::SeqCst) >= 1);
    let events = std::fs::read_to_string(&events_path).unwrap();
    let values = events
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect::<Vec<_>>();
    assert!(
        values
            .iter()
            .any(|event| event["event"] == "declared_verify_baseline"),
        "{values:#?}"
    );
}

#[test]
fn declared_generic_full_requires_matching_current_mark_and_declaration() {
    let root = tempfile::tempdir().unwrap();
    let events_path = root.path().join(".commandagent/events.jsonl");
    let (mut shell, identity) =
        declared_identity(root.path(), &events_path, &["cargo test"], "nextjs");

    write_events(
        &events_path,
        &full_generic_events("sha256:mark", &["cargo test"]),
    );
    let (sheet, unmeasured) = generate_with_outcome(&identity, Some(&events_path), true).unwrap();
    assert!(sheet.full, "{}", sheet.markdown);
    assert!(!unmeasured);
    assert!(
        sheet.markdown.contains("- Assurance: full"),
        "{}",
        sheet.markdown
    );
    assert!(
        sheet
            .markdown
            .contains("- Full meaning: the declared command passed on the final tree"),
        "{}",
        sheet.markdown
    );
    shell.confirm(&identity.card_hash().unwrap()).unwrap();
    shell.dispatch(|_| Ok("done".to_string())).unwrap();
    let terminal = shell
        .present_terminal_with_unmeasured_complete(
            sheet.markdown.clone(),
            sheet.full,
            sheet.section5.clone(),
            unmeasured,
        )
        .unwrap()
        .clone();
    assert!(matches!(shell.state(), BoundaryState::AcceptanceReady(_)));
    let rendered = commandagent::tui::boundary_shell::presentation::render_gate_three_with_locator(
        &identity,
        &terminal,
        &PackLocator::new(root.path()),
    )
    .unwrap();
    assert!(rendered.contains("# Gate 3 — Acceptance"), "{rendered}");
    assert!(
        rendered.contains("the declared command passed on the final tree"),
        "{rendered}"
    );
    assert!(
        rendered.contains("human_directive: not applicable"),
        "{rendered}"
    );
    assert!(
        !rendered.contains("human_directive: available"),
        "{rendered}"
    );

    // Without a verified mark, the generic full stays static and cannot pass the shell guard.
    let mut unmarked = full_generic_events("", &["cargo test"]);
    unmarked[2]["verified_mark"] = json!("");
    unmarked[1]["verified_mark"] = json!("");
    write_events(&events_path, &unmarked);
    let (unmarked_sheet, _) = generate_with_outcome(&identity, Some(&events_path), true).unwrap();
    assert!(!unmarked_sheet.full);
    assert!(
        unmarked_sheet.markdown.contains("- Assurance: static"),
        "{}",
        unmarked_sheet.markdown
    );
    let (mut unmarked_shell, unmarked_identity) =
        declared_identity(root.path(), &events_path, &["cargo test"], "nextjs");
    unmarked_shell
        .confirm(&unmarked_identity.card_hash().unwrap())
        .unwrap();
    unmarked_shell.dispatch(|_| Ok("done".to_string())).unwrap();
    let err = unmarked_shell
        .present_terminal_with_unmeasured_complete(
            unmarked_sheet.markdown,
            true,
            unmarked_sheet.section5,
            false,
        )
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("cannot be presented as a full acceptance"),
        "{err}"
    );

    // A mark and declaration from an earlier request cannot authorize this one.
    let stale = vec![
        json!({"event": "tui_command_start", "command": "/ultra-plan-run first"}),
        json!({
            "event": "declared_verify_result",
            "commands": ["cargo test"],
            "commands_passed": true,
            "verified_mark": "sha256:old",
        }),
        json!({
            "event": "tui_command_stop",
            "effective_profile": "generic",
            "status": "completed",
            "ok": true,
            "assurance_level": "full",
            "final_acceptance_status": "full",
            "declared_verify_commands": ["cargo test"],
            "verified_mark": "sha256:old",
        }),
        json!({"event": "tui_command_start", "command": "/ultra-plan-run second"}),
        json!({
            "event": "tui_command_stop",
            "effective_profile": "generic",
            "status": "completed",
            "ok": true,
            "assurance_level": "full",
            "final_acceptance_status": "full",
            "declared_verify_commands": ["cargo test"],
            "verified_mark": "sha256:old",
        }),
    ];
    write_events(&events_path, &stale);
    let (stale_sheet, _) = generate_with_outcome(&identity, Some(&events_path), true).unwrap();
    assert!(!stale_sheet.full, "{}", stale_sheet.markdown);
    assert!(
        stale_sheet.markdown.contains("- Assurance: static"),
        "{}",
        stale_sheet.markdown
    );

    // Even with no earlier mark, a current request needs its own result event.
    let no_result = vec![
        json!({"event": "tui_command_start", "command": "/ultra-plan-run"}),
        json!({
            "event": "tui_command_stop",
            "effective_profile": "generic",
            "status": "completed",
            "ok": true,
            "assurance_level": "full",
            "final_acceptance_status": "full",
            "declared_verify_commands": ["cargo test"],
            "verified_mark": "sha256:mark",
        }),
    ];
    write_events(&events_path, &no_result);
    let (no_result_sheet, _) = generate_with_outcome(&identity, Some(&events_path), true).unwrap();
    assert!(!no_result_sheet.full, "{}", no_result_sheet.markdown);
    assert!(
        no_result_sheet.markdown.contains("- Assurance: static"),
        "{}",
        no_result_sheet.markdown
    );

    let mismatched = full_generic_events("sha256:mark", &["pytest"]);
    write_events(&events_path, &mismatched);
    let (mismatched_sheet, _) = generate_with_outcome(&identity, Some(&events_path), true).unwrap();
    assert!(!mismatched_sheet.full, "{}", mismatched_sheet.markdown);
}

#[test]
fn declaration_changes_card_hash_when_present_but_not_when_empty() {
    let root = tempfile::tempdir().unwrap();
    let events_path = root.path().join(".commandagent/events.jsonl");
    let (_, identity) = declared_identity(root.path(), &events_path, &[], "");
    let base_hash = identity.card_hash().unwrap();
    let mut declared = identity.clone();
    declared.declared_verify = vec!["cargo test".to_string()];
    assert_ne!(declared.card_hash().unwrap(), base_hash);
    let mut suppressed = identity.clone();
    suppressed.profile_inference_suppressed = "nextjs".to_string();
    assert_ne!(suppressed.card_hash().unwrap(), base_hash);
}
