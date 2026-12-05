//! Issue #1242 (step 1): after five failed `Bash` calls since the last
//! successful Write/Edit, the minimal loop hands the model one wrap-up message
//! that separates a missing host environment from a code failure. The message
//! is guidance only: it never ends the run, never changes a stop reason or an
//! exit code, and never relaxes a gate.
//!
//! Scenarios live in the synthetic corpus fixture
//! `tests/corpus/apps/post-edit-bash-wrap-up/fixtures/events.jsonl` and run
//! through the public minimal loop with a scripted `ChatClient`.

use std::path::Path;
use std::sync::{Arc, Mutex};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::minimal_loop::loop_run::{RunStopReason, run_session_with_outcome_with_ui};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, SessionSnapshot, ToolCall};
use commandagent::tools::registry::ToolSpec;
use commandagent::tui::NOOP_UI;
use serde_json::{Value, json};

const FIXTURE: &str = include_str!("../corpus/apps/post-edit-bash-wrap-up/fixtures/events.jsonl");
const PROMPT: &str = "Fix the notes file and check it with shell commands.";
const EVENT: &str = "post_edit_bash_wrap_up";
const MISSING_ENVIRONMENT: &str = "host environment is missing";
const CODE_FAILURE: &str = "Fix the root cause";
const SHARED_NOTE: &str = "does not complete the run";

#[derive(Clone, Default)]
struct ScriptedClient {
    replies: Arc<Mutex<Vec<AssistantReply>>>,
    requests: Arc<Mutex<Vec<Vec<ConversationMessage>>>>,
}

impl ScriptedClient {
    fn new(replies: Vec<AssistantReply>) -> Self {
        Self {
            replies: Arc::new(Mutex::new(replies)),
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl ChatClient for ScriptedClient {
    fn label(&self) -> &str {
        "scripted"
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
        self.requests.lock().unwrap().push(messages.to_vec());
        let mut replies = self.replies.lock().unwrap();
        if replies.is_empty() {
            anyhow::bail!("scripted client exhausted");
        }
        Ok(replies.remove(0))
    }
}

fn config(root: &Path, max_iterations: usize) -> Config {
    Config {
        workspace_root: root.to_path_buf(),
        state_dir: root.join("state"),
        eval_events_path: Some(root.join("events.jsonl")),
        completion_contract_path: None,
        yes: true,
        offline: false,
        context_budget: 100_000,
        model: "m".to_string(),
        provider: Provider::Ollama,
        tool_protocol: None,
        openai_api: OpenAiApi::ChatCompletions,
        prompt_layout: PromptLayout::Stable,
        plan_preset: PlanPreset::None,
        intent_override: None,
        planner_model: "m".to_string(),
        planner_provider: Provider::Ollama,
        planner_think: Some(OllamaThink::False),
        classifier_model: "m".to_string(),
        classifier_provider: Provider::Ollama,
        openai_compatible: None,
        ollama_host: "http://localhost:11434".to_string(),
        ollama_think: None,
        lm_studio_host: "http://localhost:1234".to_string(),
        num_predict: 100,
        max_iterations,
        recovery_plan_auto_runs: 0,
        chat_timeout_secs: 30,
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

fn tool_call(index: usize, call: &Value) -> ToolCall {
    let (name, arguments) = if let Some(write) = call.get("write") {
        ("Write", json!({"path": write[0], "content": write[1]}))
    } else if let Some(edit) = call.get("edit") {
        (
            "Edit",
            json!({"path": edit[0], "old_string": edit[1], "new_string": edit[2]}),
        )
    } else if let Some(command) = call.get("bash") {
        ("Bash", json!({"command": command}))
    } else {
        panic!("unknown script call {call}");
    };
    ToolCall {
        id: format!("call-{index}"),
        name: name.to_string(),
        arguments,
    }
}

fn replies(script: &[Value]) -> Vec<AssistantReply> {
    let mut next_id = 0usize;
    script
        .iter()
        .map(|step| {
            if let Some(final_text) = step.get("final") {
                return AssistantReply {
                    content: final_text.as_str().unwrap().to_string(),
                    tool_calls: Vec::new(),
                    prompt_tokens: None,
                    completion_tokens: None,
                };
            }
            let tool_calls = step
                .as_array()
                .unwrap()
                .iter()
                .map(|call| {
                    next_id += 1;
                    tool_call(next_id, call)
                })
                .collect();
            AssistantReply {
                content: String::new(),
                tool_calls,
                prompt_tokens: None,
                completion_tokens: None,
            }
        })
        .collect()
}

struct Trace {
    result: anyhow::Result<commandagent::minimal_loop::loop_run::RunSessionOutcome>,
    requests: Vec<Vec<ConversationMessage>>,
    events: Vec<Value>,
}

impl Trace {
    /// How often `marker` appears across the messages of every request.
    fn occurrences(&self, marker: &str) -> usize {
        self.requests
            .iter()
            .flatten()
            .map(|message| message.content.matches(marker).count())
            .sum()
    }

    fn named(&self, name: &str) -> Vec<&Value> {
        self.events
            .iter()
            .filter(|event| event["event"] == name)
            .collect()
    }
}

fn run(row: &Value) -> Trace {
    let dir = tempfile::tempdir().unwrap();
    let prompt = row["prompt"].as_str().unwrap_or(PROMPT);
    let mut client = ScriptedClient::new(replies(row["script"].as_array().unwrap()));
    let root = dir.path().canonicalize().unwrap();
    let result = run_session_with_outcome_with_ui(
        &mut client,
        &mut SessionSnapshot::new(),
        prompt,
        &[],
        &config(&root, row["max_iterations"].as_u64().unwrap() as usize),
        &NOOP_UI,
    );
    let events = std::fs::read_to_string(root.join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect();
    let requests = client.requests.lock().unwrap().clone();
    Trace {
        result,
        requests,
        events,
    }
}

fn rows() -> Vec<Value> {
    FIXTURE
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .inspect(|row| assert_eq!(row["kind"], "synthetic", "{row}"))
        .collect()
}

fn row(id: &str) -> Value {
    rows()
        .into_iter()
        .find(|row| row["id"] == id)
        .unwrap_or_else(|| panic!("missing fixture row {id}"))
}

fn assert_nudges(row: &Value, trace: &Trace) {
    let id = row["id"].as_str().unwrap();
    let expect = &row["expect"];
    let nudges = expect["nudges"].as_u64().unwrap() as usize;

    let events = trace.named(EVENT);
    assert_eq!(events.len(), nudges, "{id}: one guidance event per nudge");
    if let Some(marker) = expect["guidance"].as_str() {
        assert_eq!(trace.occurrences(marker), nudges, "{id}: guidance text");
        assert_eq!(trace.occurrences(SHARED_NOTE), nudges, "{id}: shared note");
        for event in &events {
            assert_eq!(event["bash_failures_after_last_write"], 5, "{id}");
        }
    } else {
        assert_eq!(trace.occurrences(MISSING_ENVIRONMENT), 0, "{id}");
        assert_eq!(trace.occurrences(CODE_FAILURE), 0, "{id}");
        assert_eq!(trace.occurrences(SHARED_NOTE), 0, "{id}");
    }
}

/// The nudge is guidance only: it never converts a hard budget stop into a
/// success. This row exhausts the iteration budget after the nudge, so the run
/// still ends with a non-zero status and the distinct workspace-progress reason.
#[test]
fn the_nudge_does_not_turn_a_budget_exhausted_run_into_a_success() {
    let row = row("nudge-never-makes-a-budget-exhausted-run-a-success");
    let trace = run(&row);
    assert_nudges(&row, &trace);
    let error = trace
        .result
        .as_ref()
        .err()
        .map(|error| format!("{error:#}"))
        .unwrap_or_else(|| panic!("a budget-exhausted run must fail, not succeed"));
    assert!(
        error.contains(
            row["expect"]["error_contains"]
                .as_str()
                .expect("error_contains")
        ),
        "{error}"
    );
}

#[test]
fn missing_environment_failures_receive_one_wrap_up_nudge() {
    let row = row("missing-environment-wrap-up");
    let trace = run(&row);
    assert_nudges(&row, &trace);
    let events = trace.named(EVENT);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["classification"], "missing_environment");
}

#[test]
fn fixable_code_failures_receive_the_fix_nudge() {
    let row = row("code-failure-continuation");
    let trace = run(&row);
    assert_nudges(&row, &trace);
    let events = trace.named(EVENT);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["classification"], "code_failure");
    // The run continued after the nudge and concluded on its own: the edit
    // that followed the nudge made the check pass, and the outcome is not 0
    // because of the guidance.
    assert!(trace.result.is_ok());
}

#[test]
fn a_new_edit_resets_the_count_and_the_nudge_reappears_once() {
    let row = row("new-edit-resets-and-nudges-again");
    let trace = run(&row);
    assert_nudges(&row, &trace);
    let outcome = trace.result.as_ref().expect("the run concludes on its own");
    assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
    assert_eq!(trace.named(EVENT).len(), 2);
}

#[test]
fn a_run_without_an_edit_never_receives_the_nudge() {
    let row = row("no-edit-never-nudges");
    let trace = run(&row);
    assert_nudges(&row, &trace);
    assert!(trace.named(EVENT).is_empty());
    let outcome = trace.result.as_ref().expect("the run concludes on its own");
    assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
}
