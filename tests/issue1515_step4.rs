//! Issue #1515 step 4: Gate 1 and REPL behavior for declared verification.

use std::path::Path;
use std::sync::{Arc, Mutex};

use clap::Parser;
use commandagent::cli::Cli;
use commandagent::config::Config;
use commandagent::planner::run_ultra_plan_with_ui;
use commandagent::planner::step_plan::StepPlan;
use commandagent::planner::ultra_plan::{UltraPhase, UltraPlan};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, ToolCall};
use commandagent::tools::registry::ToolSpec;
use commandagent::tui::NOOP_UI;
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
