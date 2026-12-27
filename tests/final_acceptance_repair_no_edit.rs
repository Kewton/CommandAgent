//! Issue #1551: a final acceptance repair is not ended by an existing required
//! path alone after a read-only or compile-only batch. It needs an edit or real
//! change in the current repair, while final acceptance still decides success.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::planner::run_ultra_plan_with_ui;
use commandagent::planner::ultra_plan::{UltraPhase, UltraPlan};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, ToolCall};
use commandagent::tools::registry::ToolSpec;
use commandagent::tui::status::UiStatus;
use commandagent::tui::{InteractionUi, UiGuard};
use serde_json::{Value, json};

const GOAL: &str =
    "Create a small Python CLI that reads stdin and prints output that changes with the input.";
const REPAIR_MARKER: &str = "Repair the final acceptance failure";

const PYPROJECT: &str = r#"[project]
name = "app"
version = "0.1.0"

[project.scripts]
app = "app.main:main"
"#;

const BROKEN_CLI: &str = r#"def fail(n):
    if n == 0:
        raise TypeError("unsupported operand type(s) for |: " + "x" * 400)
    fail(n - 1)

fail(20)
"#;

const VALID_CLI: &str = r#"import argparse
import sys

parser = argparse.ArgumentParser(prog="app")
parser.parse_args()
data = sys.stdin.read().strip() or "empty"
print(f"app: {data}")
"#;

const HELPER_CLI: &str = r#"import argparse
import sys
import helper

parser = argparse.ArgumentParser(prog="app")
parser.parse_args()
if not helper.OK:
    raise SystemExit(1)
data = sys.stdin.read().strip() or "empty"
print(f"app: {data}")
"#;

const README: &str = "# app\n\n## Usage\n\n```console\n$ printf 'hello\\n' | python3 src/app/main.py\napp: hello\n```\n";
const HELPER_FIX_COMMAND: &str = "cp fix/valid.txt src/app/helper.py";

fn config(root: PathBuf, events: PathBuf) -> Config {
    if !events.exists() {
        if let Some(parent) = events.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
    }
    Config {
        workspace_root: root.clone(),
        state_dir: root.join("state"),
        eval_events_path: Some(events),
        completion_contract_path: None,
        yes: true,
        offline: false,
        context_budget: 2000,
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
        max_iterations: 6,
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
        profile: "python-cli".to_string(),
        profile_explicit: true,
        profile_inference: None,
        style: "default".to_string(),
        action: Action::Repl,
    }
}

#[derive(Clone)]
struct ScriptedClient {
    label: &'static str,
    phase_replies: Arc<Mutex<VecDeque<AssistantReply>>>,
    repair_replies: Arc<Mutex<VecDeque<AssistantReply>>>,
    phase_fallback: AssistantReply,
    repair_prompts: Arc<Mutex<Vec<String>>>,
    pyc_root: Option<PathBuf>,
    pyc_seen: Arc<Mutex<Vec<bool>>>,
    repair_error: Option<String>,
}

impl ScriptedClient {
    fn new(
        label: &'static str,
        phase_replies: Vec<AssistantReply>,
        repair_replies: Vec<AssistantReply>,
        phase_fallback: AssistantReply,
    ) -> Self {
        Self {
            label,
            phase_replies: Arc::new(Mutex::new(phase_replies.into())),
            repair_replies: Arc::new(Mutex::new(repair_replies.into())),
            phase_fallback,
            repair_prompts: Arc::new(Mutex::new(Vec::new())),
            pyc_root: None,
            pyc_seen: Arc::new(Mutex::new(Vec::new())),
            repair_error: None,
        }
    }

    fn with_pyc_root(mut self, root: PathBuf) -> Self {
        self.pyc_root = Some(root);
        self
    }

    fn with_repair_error(mut self, error: &str) -> Self {
        self.repair_error = Some(error.to_string());
        self
    }
}

fn compiled_pyc_files(root: &std::path::Path) -> Vec<PathBuf> {
    fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "pyc") {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(&root.join("src"), &mut out);
    out
}

impl ChatClient for ScriptedClient {
    fn label(&self) -> &str {
        self.label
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
        let repairing = messages
            .iter()
            .any(|message| message.content.contains(REPAIR_MARKER));
        if repairing {
            if let Some(root) = &self.pyc_root {
                self.pyc_seen
                    .lock()
                    .unwrap()
                    .push(!compiled_pyc_files(root).is_empty());
            }
            if let Some(last) = messages.iter().rev().find(|message| {
                !message.content.trim().is_empty() && message.content.contains(REPAIR_MARKER)
            }) {
                self.repair_prompts
                    .lock()
                    .unwrap()
                    .push(last.content.clone());
            }
            if let Some(error) = &self.repair_error {
                return Err(anyhow::anyhow!("{error}"));
            }
            let mut replies = self.repair_replies.lock().unwrap();
            return Ok(replies
                .pop_front()
                .unwrap_or_else(|| AssistantReply::text("done")));
        }
        let mut replies = self.phase_replies.lock().unwrap();
        Ok(replies
            .pop_front()
            .unwrap_or_else(|| self.phase_fallback.clone()))
    }
}

#[derive(Default)]
struct QuietUi {
    interrupted: std::sync::atomic::AtomicBool,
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
        self.interrupted.load(std::sync::atomic::Ordering::SeqCst)
    }
}

fn tool_reply(calls: Vec<ToolCall>) -> AssistantReply {
    AssistantReply {
        content: String::new(),
        tool_calls: calls,
        prompt_tokens: None,
        completion_tokens: None,
    }
}

fn write_call(path: &str, content: &str) -> ToolCall {
    ToolCall::new("Write", json!({"path": path, "content": content}))
}

fn bash_reply(command: &str) -> AssistantReply {
    tool_reply(vec![ToolCall::new("Bash", json!({"command": command}))])
}

fn read_and_cat_reply(path: &str) -> AssistantReply {
    tool_reply(vec![
        ToolCall::new("Read", json!({"path": path})),
        ToolCall::new("Bash", json!({"command": format!("cat {path}")})),
    ])
}

struct Flow {
    result: anyhow::Result<String>,
    events: Vec<Value>,
    repair_prompts: Vec<String>,
    pyc_seen: Vec<bool>,
    saved_markdown: Vec<String>,
}

impl Flow {
    fn named(&self, name: &str) -> Vec<&Value> {
        self.events
            .iter()
            .filter(|event| event["event"] == name)
            .collect()
    }

    fn loop_stop_before_first_write(&self) -> bool {
        let start = self
            .events
            .iter()
            .position(|event| event["event"] == "final_acceptance_repair_start")
            .expect("a repair start");
        let write = self.events[start..]
            .iter()
            .position(|event| event["event"] == "tool_execute" && event["name"] == "Write")
            .map(|offset| start + offset);
        let Some(write) = write else {
            return false;
        };
        self.events[start..write].iter().any(|event| {
            event["event"] == "loop_stop"
                && event["reason"] == "required_artifacts_satisfied_after_tool"
        })
    }
}

fn run_flow(repair_replies: Vec<AssistantReply>) -> Flow {
    run_flow_with(repair_replies, BROKEN_CLI, None, None)
}

fn run_flow_with(
    repair_replies: Vec<AssistantReply>,
    main_cli: &'static str,
    helper: Option<(&'static str, &'static str)>,
    repair_error: Option<&str>,
) -> Flow {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        compiled_pyc_files(dir.path()).is_empty(),
        "fresh temp directory must not start with a .pyc"
    );
    let events_path = dir.path().join(".commandagent/runs/issue1551/events.jsonl");
    let cfg = config(dir.path().to_path_buf(), events_path.clone());
    let scaffold_plan = r#"{"goal":"Scaffold Python CLI","steps":[{"id":"scaffold","kind":"setup","expected_result":"pass","instruction":"Create pyproject.toml and src/app/main.py for a Python CLI","expected_paths":["pyproject.toml","src/app/main.py"],"verify":[]}]}"#;
    let deps_plan = r#"{"goal":"Prepare Python CLI dependencies","steps":[{"id":"deps","kind":"verify","expected_result":"pass","instruction":"Verify syntax","expected_paths":["pyproject.toml","src/app/main.py"],"verify":["python3 -m compileall -q src"]}]}"#;
    let implement_plan = r#"{"goal":"Implement Python CLI behavior","steps":[{"id":"implement","kind":"implement","expected_result":"pass","instruction":"Implement the CLI so stdin changes the output","expected_paths":["src/app/main.py"],"verify":["python3 -m compileall -q src"]}]}"#;
    let mut planner = ScriptedClient::new(
        "planner",
        vec![
            AssistantReply::text(scaffold_plan),
            AssistantReply::text(deps_plan),
            AssistantReply::text(implement_plan),
        ],
        Vec::new(),
        AssistantReply::text("unused"),
    );
    let mut initial_writes = vec![
        write_call("pyproject.toml", PYPROJECT),
        write_call("src/app/main.py", main_cli),
        write_call("README.md", README),
    ];
    if let Some((helper_source, fix_source)) = helper {
        initial_writes.push(write_call("src/app/helper.py", helper_source));
        initial_writes.push(write_call("fix/valid.txt", fix_source));
    }
    let execution_replies = vec![
        tool_reply(initial_writes),
        AssistantReply::text("dependency verification complete"),
        tool_reply(vec![write_call("src/app/main.py", main_cli)]),
    ];
    let mut execution = ScriptedClient::new(
        "exec",
        execution_replies,
        repair_replies,
        tool_reply(vec![write_call("src/app/main.py", main_cli)]),
    )
    .with_pyc_root(dir.path().to_path_buf());
    if let Some(error) = repair_error {
        execution = execution.with_repair_error(error);
    }
    let repair_prompts = execution.repair_prompts.clone();
    let pyc_seen = execution.pyc_seen.clone();
    let phase = |id: &str, prompt: &str| UltraPhase {
        id: id.to_string(),
        prompt: prompt.to_string(),
    };
    let plan = UltraPlan {
        goal: GOAL.to_string(),
        profile: "python-cli".to_string(),
        style: "default".to_string(),
        intent: "create".to_string(),
        phases: vec![
            phase("scaffold", "Scaffold the Python CLI"),
            phase("deps", "Prepare dependencies"),
            phase("implement", "Implement CLI behavior"),
        ],
    };
    let result = run_ultra_plan_with_ui(
        &mut planner,
        &mut execution,
        &plan,
        &cfg,
        &QuietUi::default(),
    );
    let events = std::fs::read_to_string(&events_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let repairs_dir = dir.path().join(".commandagent/repairs");
    let mut saved_markdown = std::fs::read_dir(&repairs_dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "md"))
                .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    saved_markdown.sort();
    Flow {
        result,
        events,
        repair_prompts: repair_prompts.lock().unwrap().clone(),
        pyc_seen: pyc_seen.lock().unwrap().clone(),
        saved_markdown,
    }
}

#[test]
fn compile_only_final_repair_does_not_end_before_edit() {
    let flow = run_flow(vec![
        bash_reply("python3 -m compileall -q src"),
        tool_reply(vec![write_call("src/app/main.py", VALID_CLI)]),
    ]);

    assert!(
        !flow.loop_stop_before_first_write(),
        "a compile-only batch must not end the repair before the edit"
    );
    assert_eq!(
        flow.named("final_acceptance_repair_no_source_change").len(),
        0
    );
    let complete = flow.named("final_acceptance_repair_complete");
    assert_eq!(complete.len(), 1, "{complete:?}");
    assert_eq!(
        complete[0]["changed_paths"],
        json!(["src/app/main.py"]),
        "{complete:?}"
    );
    assert!(flow.result.is_ok(), "{:?}", flow.result);
    assert!(
        flow.repair_prompts.iter().any(|prompt| {
            prompt.contains("Profile behavior failure detail:")
                && prompt.contains("TypeError: unsupported operand type(s)")
        }),
        "{:?}",
        flow.repair_prompts
    );
    assert!(
        flow.pyc_seen.len() >= 2 && flow.pyc_seen[..2].iter().all(|seen| *seen),
        "compileall must write a .pyc after plan/deps compile and before the repair edit: {:?}",
        flow.pyc_seen
    );
}

#[test]
fn edit_then_second_repair_without_edit_continues_to_a_later_edit() {
    let flow = run_flow(vec![
        tool_reply(vec![write_call("smoke_check.py", "print('pending')\n")]),
        read_and_cat_reply("src/app/main.py"),
        tool_reply(vec![write_call("src/app/main.py", VALID_CLI)]),
    ]);

    assert_eq!(
        flow.named("final_acceptance_repair_start").len(),
        2,
        "cycle 1 edits but still fails, cycle 2 is the second repair"
    );
    assert_eq!(
        flow.named("final_acceptance_repair_no_source_change").len(),
        0
    );
    let complete = flow.named("final_acceptance_repair_complete");
    assert_eq!(
        complete.last().map(|event| event["attempt"].clone()),
        Some(json!(2)),
        "{complete:?}"
    );
    assert_eq!(
        complete.last().unwrap()["changed_paths"],
        json!(["src/app/main.py"]),
        "{complete:?}"
    );
    assert!(flow.result.is_ok(), "{:?}", flow.result);
    assert!(
        !flow.loop_stop_before_first_write(),
        "the second repair's read-only batch must not end it"
    );
}

#[test]
fn bash_fix_outside_starting_paths_costs_one_extra_reply_and_passes() {
    let flow = run_flow_with(
        vec![
            bash_reply(HELPER_FIX_COMMAND),
            AssistantReply::text("helper fixed"),
        ],
        HELPER_CLI,
        Some(("OK = False\n", "OK = True\n")),
        None,
    );

    assert!(flow.result.is_ok(), "{:?}", flow.result);
    assert!(
        flow.named("final_acceptance_repair_no_source_change")
            .is_empty()
    );
    let complete = flow.named("final_acceptance_repair_complete");
    assert_eq!(complete.len(), 1, "{complete:?}");
    assert_eq!(
        complete[0]["changed_paths"],
        json!(["src/app/helper.py"]),
        "{complete:?}"
    );
    assert_eq!(
        flow.repair_prompts.len(),
        2,
        "a Bash-only helper fix outside the starting paths costs one extra model reply"
    );
}

#[test]
fn repair_error_saves_markdown_with_last_traceback_line() {
    let flow = run_flow_with(
        Vec::new(),
        BROKEN_CLI,
        None,
        Some("repair provider timeout"),
    );

    assert!(flow.result.is_err(), "{:?}", flow.result);
    assert_eq!(flow.named("final_acceptance_repair_failed").len(), 1);
    let markdown = flow
        .saved_markdown
        .iter()
        .find(|markdown| markdown.contains("kind: final_acceptance_repair_failed"))
        .expect("saved final acceptance repair failure markdown");
    assert!(
        markdown
            .contains("profile behavior failure: TypeError: unsupported operand type(s) for |: "),
        "{markdown}"
    );
    assert!(markdown.contains("repair provider timeout"), "{markdown}");
}

#[test]
fn read_only_final_repair_stops_as_non_success_without_an_edit() {
    let flow = run_flow(vec![
        bash_reply("python3 -m compileall -q src"),
        bash_reply("python3 -m compileall -q src"),
        bash_reply("python3 -m compileall -q src"),
        bash_reply("python3 -m compileall -q src"),
    ]);

    assert!(!flow.loop_stop_before_first_write());
    assert!(flow.result.is_err(), "{:?}", flow.result);
    let complete = flow.named("final_acceptance_repair_complete");
    let first = complete.first().expect("a repair completion");
    assert_eq!(first["changed_path_count"], 0, "{first}");
    assert!(
        !flow
            .named("final_acceptance_repair_no_source_change")
            .is_empty()
    );
    let final_acceptances = flow.named("ultra_final_acceptance");
    let final_status = final_acceptances.last().expect("a final acceptance event");
    assert_ne!(final_status["final_acceptance_status"], "full_success");
}
