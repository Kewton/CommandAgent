//! Issue #1540: a later phase that rewrites a registered check script is sent
//! back for correction within the existing attempt budget instead of ending the
//! run at once. The corpus plans reproduce the conflict.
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

const CORPUS: &str = "tests/corpus/apps/issue1540-registered-verifier-conflict";

const INDEX_HTML: &str = r#"<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>Memo app</title></head>
<body>
<input id="note" placeholder="Write a note" />
<button id="save">Save</button>
<ul id="list"></ul>
<script src="script.js"></script>
</body>
</html>
"#;

const SCRIPT_PHASE1: &str = r#"let notes = [];
function render() {
  const list = document.getElementById("list");
  if (list) list.textContent = notes.join(", ");
}
function setNotes(next) {
  notes = next;
  render();
}
document.addEventListener("DOMContentLoaded", () => {
  const input = document.getElementById("note");
  const save = document.getElementById("save");
  save.addEventListener("click", () => setNotes([...notes, input.value]));
});
"#;

const SCRIPT_PHASE2: &str = r#"let notes = JSON.parse(localStorage.getItem("notes") || "[]");
function render() {
  const list = document.getElementById("list");
  if (list) list.textContent = notes.join(", ");
}
function setNotes(next) {
  notes = next;
  localStorage.setItem("notes", JSON.stringify(notes));
  render();
}
document.addEventListener("DOMContentLoaded", () => {
  const input = document.getElementById("note");
  const save = document.getElementById("save");
  save.addEventListener("click", () => setNotes([...notes, input.value]));
});
"#;

const SMOKE_CHECK: &str = r#"const fs = require("fs");
const assert = require("assert");
const html = fs.readFileSync("index.html", "utf8");
assert.ok(html.includes("<button"), "index.html must render a button");
"#;

const MEMO_CHECK: &str = r#"const fs = require("fs");
const assert = require("assert");
const script = fs.readFileSync("script.js", "utf8");
assert.ok(script.includes("localStorage"), "script.js must persist notes");
"#;

fn fixture(name: &str) -> StepPlan {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(CORPUS)
        .join(name);
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn config(root: std::path::PathBuf) -> Config {
    let state_dir = root.join("state");
    let eval_events_path = root.join(".commandagent/runs/issue1540/events.jsonl");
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
    phase1: StepPlan,
    phase2: Arc<Mutex<VecDeque<StepPlan>>>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl ChatClient for Planner {
    fn label(&self) -> &str {
        "issue1540-planner"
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
        let plan = if text.contains("Phase id: phase-2")
            || text.contains("registered verifier conflict")
        {
            let mut queue = self.phase2.lock().unwrap();
            if queue.len() > 1 {
                queue.pop_front()
            } else {
                queue.front().cloned()
            }
            .expect("phase2 reply")
        } else {
            self.phase1.clone()
        };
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

impl ChatClient for Execution {
    fn label(&self) -> &str {
        "issue1540-execution"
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
                write_call("script.js", SCRIPT_PHASE1),
            ],
            "create-smoke-check" => vec![write_call("smoke-check.js", SMOKE_CHECK)],
            "implement-memo" => vec![write_call("script.js", SCRIPT_PHASE2)],
            "create-memo-check" => vec![write_call("memo-check.js", MEMO_CHECK)],
            "verify-both-checks" => {
                vec![ToolCall::new("Read", json!({"path": "script.js"}))]
            }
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

struct Flow {
    root: tempfile::TempDir,
    cfg: Config,
    requests: Vec<String>,
    result: anyhow::Result<String>,
}

fn run_flow(phase2_plans: Vec<StepPlan>) -> Flow {
    let root = tempfile::tempdir().unwrap();
    let cfg = config(root.path().to_path_buf());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let mut planner = Planner {
        phase1: fixture("phase1-plan.json"),
        phase2: Arc::new(Mutex::new(phase2_plans.into())),
        requests: Arc::clone(&requests),
    };
    let mut execution = Execution::default();
    let result = run_ultra_plan_with_ui(
        &mut planner,
        &mut execution,
        &ultra_plan(),
        &cfg,
        &QuietUi::default(),
    );
    let requests = requests.lock().unwrap().clone();
    Flow {
        root,
        cfg,
        requests,
        result,
    }
}

fn ultra_plan() -> UltraPlan {
    UltraPlan {
        goal: "Create a simple memo app".into(),
        profile: "generic".into(),
        style: "default".into(),
        intent: "create".into(),
        phases: vec![
            UltraPhase {
                id: "phase-1".into(),
                prompt: "Create the app and its smoke check.".into(),
            },
            UltraPhase {
                id: "phase-2".into(),
                prompt: "Implement the memo behavior and its checks.".into(),
            },
        ],
    }
}

fn conflict_admissions(log: &[Value]) -> Vec<&Value> {
    log.iter()
        .filter(|event| event["event"] == "recovery_verifier_plan_admission")
        .collect()
}

fn assert_both_checks_and_unchanged_smoke(root: &Path, cfg: &Config) {
    let contract_path = cfg
        .eval_events_path
        .as_ref()
        .unwrap()
        .parent()
        .unwrap()
        .join("completion-contract-ultra-plan-run.json");
    let contract: Value = serde_json::from_slice(&std::fs::read(&contract_path).unwrap()).unwrap();
    let verify: Vec<String> = contract["verify_commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|command| command.as_str().unwrap().to_string())
        .collect();
    for command in ["node smoke-check.js", "node memo-check.js"] {
        assert!(
            verify.iter().any(|candidate| candidate == command),
            "{verify:?}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(root.join("smoke-check.js")).unwrap(),
        SMOKE_CHECK
    );
}

fn assert_no_conflict_handoff(log: &[Value]) {
    assert!(
        log.iter().all(|event| {
            event.get("recovery_handoff_kind").and_then(Value::as_str)
                != Some("verifier_obligation_conflict")
        }),
        "the corrected phase must not stop with a verifier obligation conflict"
    );
}

#[test]
fn issue1540_later_phase_conflict_is_replanned_and_both_checks_pass() {
    let Flow {
        root,
        cfg,
        requests,
        result,
    } = run_flow(vec![
        fixture("phase2-conflict-plan.json"),
        fixture("phase2-corrected-plan.json"),
    ]);
    let result = result.unwrap_or_else(|error| panic!("issue1540 flow failed: {error:#}"));
    assert!(result.contains("complete"), "{result}");

    let phase2_request = requests
        .iter()
        .find(|request| {
            request.contains("Phase id: phase-2")
                && !request.contains("registered verifier conflict")
        })
        .expect("phase 2 planning request");
    for needle in [
        "Registered verifier checks from earlier phases",
        "smoke-check.js",
        "node smoke-check.js",
        "create-smoke-check",
        "do not create, overwrite or replace",
        "path that is not yet used",
        "takes precedence over any general example in the instructions that names a check file to create",
    ] {
        assert!(phase2_request.contains(needle), "{needle:?} missing");
    }

    let log = events(&cfg);
    assert!(
        log.iter().any(|event| {
            event["event"] == "speculative_phase_plan_adopted"
                && event["next_phase_id"] == "phase-2"
        }),
        "the speculative prefetch must be adopted with the registered-check guidance"
    );
    let admissions = conflict_admissions(&log);
    assert_eq!(admissions.len(), 1, "{admissions:?}");
    assert_eq!(admissions[0]["phase_id"], "phase-2");
    assert_eq!(admissions[0]["planner_attempt"], 1);
    assert_eq!(admissions[0]["status"], "retry");
    assert_eq!(admissions[0]["retry_allowed"], true);
    assert_eq!(admissions[0]["recovery_budget_changed"], false);
    let reason = admissions[0]["reason"].as_str().unwrap_or_default();
    for needle in [
        "registered verifier conflict",
        "smoke-check.js",
        "create-smoke-check",
        "update-smoke-check",
        "excluded from \"keep all original outputs\"",
        "steps unrelated to the conflict stay as they are",
    ] {
        assert!(reason.contains(needle), "{needle:?} missing from {reason}");
    }
    assert!(
        requests
            .iter()
            .any(|request| request.contains("registered verifier conflict")
                && request.contains("attempt 1/3")),
        "the conflicting plan was sent back for correction"
    );

    assert_both_checks_and_unchanged_smoke(root.path(), &cfg);
    assert_no_conflict_handoff(&log);
}

#[test]
fn issue1540_mixed_step_then_correct_plan_is_replanned_and_passes() {
    let Flow {
        root,
        cfg,
        requests,
        result,
    } = run_flow(vec![
        fixture("phase2-mixed-plan.json"),
        fixture("phase2-corrected-plan.json"),
    ]);
    let result = result.unwrap_or_else(|error| panic!("issue1540 mixed flow failed: {error:#}"));
    assert!(result.contains("complete"), "{result}");

    let log = events(&cfg);
    let admissions = conflict_admissions(&log);
    assert_eq!(admissions.len(), 1, "{admissions:?}");
    assert_eq!(admissions[0]["planner_attempt"], 1);
    assert_eq!(admissions[0]["status"], "retry");
    let reason = admissions[0]["reason"].as_str().unwrap_or_default();
    for needle in [
        "registered verifier conflict",
        "smoke-check.js",
        "create-smoke-check",
        "update-app-and-smoke-check",
        "excluded from \"keep all original outputs\"",
        "steps unrelated to the conflict stay as they are",
    ] {
        assert!(reason.contains(needle), "{needle:?} missing from {reason}");
    }
    assert!(
        requests
            .iter()
            .any(|request| request.contains("registered verifier conflict")
                && request.contains("attempt 1/3")),
        "the mixed plan was sent back for correction"
    );
    assert_both_checks_and_unchanged_smoke(root.path(), &cfg);
    assert_no_conflict_handoff(&log);
}

#[test]
fn issue1540_mixed_then_conflict_then_correct_plan_uses_attempt_three_and_passes() {
    let Flow {
        root,
        cfg,
        requests,
        result,
    } = run_flow(vec![
        fixture("phase2-mixed-plan.json"),
        fixture("phase2-conflict-plan.json"),
        fixture("phase2-corrected-plan.json"),
    ]);
    let result =
        result.unwrap_or_else(|error| panic!("issue1540 attempt-three flow failed: {error:#}"));
    assert!(result.contains("complete"), "{result}");

    let log = events(&cfg);
    let admissions = conflict_admissions(&log);
    assert_eq!(admissions.len(), 2, "{admissions:?}");
    assert_eq!(admissions[0]["planner_attempt"], 1);
    assert_eq!(admissions[0]["status"], "retry");
    assert_eq!(admissions[1]["planner_attempt"], 2);
    assert_eq!(admissions[1]["status"], "retry");
    let first = admissions[0]["reason"].as_str().unwrap_or_default();
    for needle in [
        "registered verifier conflict",
        "update-app-and-smoke-check",
        "excluded from \"keep all original outputs\"",
        "steps unrelated to the conflict stay as they are",
    ] {
        assert!(first.contains(needle), "{needle:?} missing from {first}");
    }
    let second = admissions[1]["reason"].as_str().unwrap_or_default();
    assert!(second.contains("update-smoke-check"), "{second}");
    assert!(
        requests
            .iter()
            .any(|request| request.contains("attempt 1/3"))
    );
    assert!(
        requests
            .iter()
            .any(|request| request.contains("attempt 2/3"))
    );
    assert_both_checks_and_unchanged_smoke(root.path(), &cfg);
    assert_no_conflict_handoff(&log);
}
