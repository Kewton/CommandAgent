//! Issue #1550: a verify command that the phase check refuses (`npm install`)
//! is returned to the planner with the reason and allowed alternatives within
//! the existing three-attempt budget, and a corrected plan continues.
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::planner::run_ultra_plan_with_ui;
use commandagent::planner::step_plan::StepPlan;
use commandagent::planner::ultra_plan::{UltraPhase, UltraPlan};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, ToolCall};
use commandagent::tools::registry::ToolSpec;
use commandagent::tui::status::UiStatus;
use commandagent::tui::{InteractionUi, UiGuard};
use serde_json::{Value, json};

const CORPUS: &str = "tests/corpus/apps/issue1550-planner-setup-verify-admission";
const GOAL: &str = "Create a simple ToDo app";

const INDEX_HTML: &str = r#"<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>Tasks app</title></head>
<body>
<input id="entry" placeholder="Add a task" />
<button id="add">Add</button>
<ul id="list"></ul>
<script src="app.js"></script>
</body>
</html>
"#;

const APP_JS: &str = r#"let items = JSON.parse(localStorage.getItem("items") || "[]");
function render() {
  const list = document.getElementById("list");
  if (list) list.textContent = items.map((item) => item.text).join(", ");
}
function setItems(next) {
  items = next;
  localStorage.setItem("items", JSON.stringify(items));
  render();
}
document.addEventListener("DOMContentLoaded", () => {
  const input = document.getElementById("entry");
  const add = document.getElementById("add");
  add.addEventListener("click", () => setItems([...items, { text: input.value, done: false }]));
});
"#;

const SMOKE_CHECK: &str = r#"const fs = require("fs");
const assert = require("assert");
const html = fs.readFileSync("index.html", "utf8");
const script = fs.readFileSync("app.js", "utf8");
assert.ok(html.includes("<button"), "index.html must render a button");
assert.ok(script.includes("localStorage"), "app.js must persist items");
"#;

fn fixture_path(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(CORPUS)
        .join(name)
}

fn fixture(name: &str) -> StepPlan {
    let bytes = std::fs::read(fixture_path(name)).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn config(root: std::path::PathBuf) -> Config {
    let state_dir = root.join("state");
    let eval_events_path = root.join(".commandagent/runs/issue1550/events.jsonl");
    std::fs::create_dir_all(eval_events_path.parent().unwrap()).unwrap();
    Config {
        workspace_root: root,
        state_dir,
        eval_events_path: Some(eval_events_path),
        completion_contract_path: None,
        yes: true,
        offline: true,
        context_budget: 1000,
        model: "m".to_string(),
        provider: Provider::Ollama,
        tool_protocol: None,
        openai_api: OpenAiApi::ChatCompletions,
        prompt_layout: PromptLayout::Stable,
        plan_preset: PlanPreset::None,
        intent_override: None,
        planner_model: "pm".to_string(),
        planner_provider: Provider::Gemini,
        planner_think: Some(OllamaThink::False),
        classifier_model: "pm".to_string(),
        classifier_provider: Provider::Gemini,
        openai_compatible: None,
        ollama_host: "http://localhost:11434".to_string(),
        ollama_think: None,
        lm_studio_host: "http://localhost:1234".to_string(),
        num_predict: 100,
        max_iterations: 4,
        recovery_plan_auto_runs: 0,
        chat_timeout_secs: 1,
        chat_timeout_source: "override:test".to_string(),
        field_sources: ConfigFieldSources::default(),
        chat_retries: 1,
        stream: false,
        resume: None,
        fresh_session: false,
        no_footer: false,
        narration: NarrationMode::Normal,
        profile: "generic".to_string(),
        profile_explicit: true,
        profile_inference: None,
        style: "default".to_string(),
        action: Action::Repl,
    }
}

fn joined(messages: &[ConversationMessage]) -> String {
    messages
        .iter()
        .map(|message| message.content.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Clone)]
struct Planner {
    phase1: Arc<Mutex<VecDeque<StepPlan>>>,
    phase2: Arc<Mutex<VecDeque<StepPlan>>>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Planner {
    fn new(phase1: Vec<StepPlan>) -> Self {
        Self {
            phase1: Arc::new(Mutex::new(phase1.into())),
            phase2: Arc::new(Mutex::new(vec![fixture("corrected-plan.json")].into())),
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    fn requests_for(&self, phase_id: &str) -> Vec<String> {
        self.requests()
            .into_iter()
            .filter(|request| request.contains(&format!("Phase id: {phase_id}")))
            .collect()
    }
}

impl ChatClient for Planner {
    fn label(&self) -> &str {
        "issue1550-planner"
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
        messages: &[ConversationMessage],
        _tools: &[ToolSpec],
        _native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        let text = joined(messages);
        self.requests.lock().unwrap().push(text.clone());
        let queue = if text.contains("Phase id: phase-2") {
            Arc::clone(&self.phase2)
        } else {
            Arc::clone(&self.phase1)
        };
        let mut queue = queue.lock().unwrap();
        let plan = if queue.len() > 1 {
            queue.pop_front()
        } else {
            queue.front().cloned()
        }
        .ok_or_else(|| anyhow::anyhow!("issue1550 planner queue exhausted"))?;
        Ok(AssistantReply::text(serde_json::to_string(&plan)?))
    }
}

fn write_call(path: &str, content: &str) -> ToolCall {
    ToolCall::new("Write", json!({"path": path, "content": content}))
}

#[derive(Clone, Default)]
struct Execution {
    requests: Arc<Mutex<Vec<String>>>,
}

impl Execution {
    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

impl ChatClient for Execution {
    fn label(&self) -> &str {
        "issue1550-execution"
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
        messages: &[ConversationMessage],
        _tools: &[ToolSpec],
        _native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        self.requests.lock().unwrap().push(joined(messages));
        let last = messages.last().expect("execution messages");
        if last.role == "tool" {
            return Ok(AssistantReply::text("done"));
        }
        let step_id = last
            .content
            .split_once("Current step id:\n")
            .map(|(_, rest)| rest.lines().next().unwrap_or_default().trim().to_string())
            .unwrap_or_default();
        let writes = match step_id.as_str() {
            "create-app" => vec![
                write_call("index.html", INDEX_HTML),
                write_call("app.js", APP_JS),
            ],
            "create-smoke-check" => vec![write_call("smoke-check.js", SMOKE_CHECK)],
            _ => return Ok(AssistantReply::text("done")),
        };
        Ok(AssistantReply {
            content: String::new(),
            tool_calls: writes,
            prompt_tokens: None,
            completion_tokens: None,
        })
    }
}

#[derive(Default)]
struct QuietUi {
    interrupted: AtomicBool,
}

impl InteractionUi for QuietUi {
    fn before_model_call(&self, _label: &str) -> UiGuard {
        UiGuard::noop()
    }
    fn before_tool_call(&self, _name: &str) -> UiGuard {
        UiGuard::noop()
    }
    fn publish_status(&self, _status: UiStatus) {}
    fn interrupted(&self) -> bool {
        self.interrupted.load(Ordering::SeqCst)
    }
}

fn events(config: &Config) -> Vec<Value> {
    std::fs::read_to_string(config.eval_events_path.as_ref().unwrap())
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn ultra_plan() -> UltraPlan {
    UltraPlan {
        goal: GOAL.into(),
        profile: "generic".into(),
        style: "default".into(),
        intent: "create".into(),
        phases: vec![
            UltraPhase {
                id: "phase-1".into(),
                prompt: "Implement the ToDo app and its smoke check.".into(),
            },
            UltraPhase {
                id: "phase-2".into(),
                prompt: "Verify the ToDo app and its smoke check.".into(),
            },
        ],
    }
}

struct Flow {
    config: Config,
    planner: Planner,
    execution: Execution,
    result: anyhow::Result<String>,
    _root: tempfile::TempDir,
}

fn run_flow(plans: Vec<StepPlan>) -> Flow {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path().to_path_buf());
    let planner = Planner::new(plans);
    let mut planner_client = planner.clone();
    let mut execution = Execution::default();
    let result = run_ultra_plan_with_ui(
        &mut planner_client,
        &mut execution,
        &ultra_plan(),
        &config,
        &QuietUi::default(),
    );
    Flow {
        config,
        planner,
        execution,
        result,
        _root: root,
    }
}

const REASON: &str = "verify command may not perform setup or start a dev server; allowed alternatives: put dependency setup in a setup step, then verify with `npm run build` or `test -f relative/path`";

#[test]
fn issue1550_reconstructed_plan_is_returned_with_reason_and_alternatives_then_corrected_plan_continues()
 {
    let Flow {
        config,
        planner,
        result,
        _root,
        ..
    } = run_flow(vec![
        fixture("reconstructed-attempt-2-plan.json"),
        fixture("corrected-plan.json"),
    ]);
    let result = result.unwrap_or_else(|error| panic!("corrected plan must continue: {error:#}"));
    assert!(result.contains("complete"), "{result}");

    let phase1_requests = planner.requests_for("phase-1");
    assert_eq!(phase1_requests.len(), 2, "requests={phase1_requests:?}");
    for needle in [REASON, "npm install", "attempt 1/3"] {
        assert!(
            phase1_requests[1].contains(needle),
            "{needle:?} missing from retry request: {}",
            phase1_requests[1]
        );
    }
    let log = events(&config);
    let policy_error = log
        .iter()
        .find(|event| {
            event["event"] == "planner_error"
                && event["planner_stage"] == "verify_policy"
                && event["planner_error_kind"] == "verify_command_policy_error"
                && event["repair_attempt"] == 1
        })
        .unwrap_or_else(|| panic!("missing verify_policy planner_error: {log:?}"));
    assert_eq!(policy_error["original_command"], "npm install");
    assert_eq!(policy_error["step_id"], "verify-build-and-contract");
    assert_eq!(policy_error["violation_kind"], "setup_or_dev_server");
    assert!(
        policy_error["planner_error_message"]
            .as_str()
            .unwrap_or_default()
            .contains(REASON)
    );
    assert!(
        log.iter()
            .all(|event| !(event["event"] == "ultra_phase_failed" && event["stage"] == "scaffold"))
    );
}

#[test]
fn issue1550_three_invalid_attempts_stop_with_the_same_reason() {
    let reconstructed = fixture("reconstructed-attempt-2-plan.json");
    let Flow {
        config,
        planner,
        execution,
        result,
        _root,
        ..
    } = run_flow(vec![
        reconstructed.clone(),
        reconstructed.clone(),
        reconstructed,
    ]);
    let error = result.expect_err("three invalid attempts must stop");
    let text = format!("{error:#}");
    assert!(text.contains(REASON), "{text}");
    assert_eq!(planner.requests_for("phase-1").len(), 3);
    assert!(
        execution.requests().is_empty(),
        "no step may execute after exhaustion"
    );

    let log = events(&config);
    assert!(
        log.iter().any(|event| event["event"] == "planner_error"
            && event["planner_stage"] == "verify_policy"
            && event["repair_attempt"] == 3),
        "{log:?}"
    );
    assert!(
        log.iter()
            .all(|event| !(event["event"] == "ultra_phase_scaffold_complete"))
    );
}

#[test]
fn issue1550_reconstructed_plan_fixture_contains_the_refused_command() {
    let raw = serde_json::from_slice::<Value>(
        &std::fs::read(fixture_path("reconstructed-attempt-2-plan.json")).unwrap(),
    )
    .unwrap();
    let steps = raw["steps"].as_array().unwrap();
    let verify_step = steps
        .iter()
        .find(|step| step["id"] == "verify-build-and-contract")
        .expect("reconstructed verify step");
    assert_eq!(verify_step["kind"], "verify");
    assert_eq!(verify_step["verify"], json!(["npm install"]));

    let corrected = fixture("corrected-plan.json");
    assert!(
        corrected
            .steps
            .iter()
            .flat_map(|step| step.verify.iter())
            .all(|command| command != "npm install")
    );
    let verify_commands: Vec<&str> = corrected
        .steps
        .iter()
        .flat_map(|step| step.verify.iter().map(String::as_str))
        .collect();
    assert!(verify_commands.contains(&"node smoke-check.js"));
    let reconstructed_plan = fixture("reconstructed-attempt-2-plan.json");
    let reconstructed_verify: Vec<&str> = reconstructed_plan
        .steps
        .iter()
        .flat_map(|step| step.verify.iter().map(String::as_str))
        .collect();
    assert_eq!(
        reconstructed_verify,
        ["grep -q \"button\" index.html", "npm install"]
    );
}
