//! Issue #1418 regression tests for the loop-layer transient provider retry:
//! per-attempt provider telemetry and a fresh retry state per turn.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui;
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, SessionSnapshot, ToolCall};
use commandagent::tools::registry::ToolSpec;
use commandagent::tui::NOOP_UI;
use serde_json::{Value, json};

#[derive(Clone)]
struct Fake {
    replies: Arc<Mutex<Vec<anyhow::Result<AssistantReply>>>>,
}

impl Fake {
    fn new(replies: Vec<anyhow::Result<AssistantReply>>) -> Self {
        Self {
            replies: Arc::new(Mutex::new(replies)),
        }
    }
}

impl ChatClient for Fake {
    fn label(&self) -> &str {
        "fake"
    }

    fn boxed_clone(&self) -> Box<dyn ChatClient> {
        Box::new(self.clone())
    }

    fn supports_native_tools(&self, _model: &str) -> bool {
        true
    }

    fn chat(
        &mut self,
        _model: &str,
        _messages: &[ConversationMessage],
        _tools: &[ToolSpec],
        _native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        let mut replies = self.replies.lock().unwrap();
        if replies.is_empty() {
            anyhow::bail!("fake client has no reply left");
        }
        replies.remove(0)
    }
}

fn config(root: PathBuf, events_path: &Path) -> Config {
    Config {
        workspace_root: root.clone(),
        state_dir: root.join("state"),
        eval_events_path: Some(events_path.to_path_buf()),
        completion_contract_path: None,
        yes: true,
        offline: false,
        context_budget: 1000,
        model: "m".to_string(),
        provider: Provider::Ollama,
        openai_api: OpenAiApi::ChatCompletions,
        tool_protocol: None,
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
        max_iterations: 8,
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
        profile_explicit: false,
        profile_inference: None,
        style: "default".to_string(),
        action: Action::Repl,
    }
}

fn transient_failure() -> anyhow::Error {
    anyhow::anyhow!(
        "provider stream failed after partial output: OpenAI-compatible stream failed with an inline error"
    )
}

fn event_values(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect()
}

fn turn_durations(events: &[Value]) -> Vec<&Value> {
    events
        .iter()
        .filter(|event| event["event"] == "provider_turn_duration")
        .collect()
}

fn event_position(events: &[Value], name: &str, nth: usize) -> usize {
    events
        .iter()
        .enumerate()
        .filter(|(_, event)| event["event"] == name)
        .nth(nth)
        .map(|(index, _)| index)
        .unwrap_or_else(|| panic!("no {name} #{nth} in {events:?}"))
}

fn assert_first_failure_and_order(events: &[Value]) {
    let turns = turn_durations(events);
    assert!(turns.len() >= 2, "{events:?}");
    let first = turns[0];
    assert_eq!(first["ok"], json!(false), "{first}");
    assert_eq!(first["tool_calls_in_response"], json!(0), "{first}");
    assert_eq!(first["write_or_edit_succeeded"], json!(false), "{first}");
    assert!(first.get("num_predict").is_none(), "{first}");
    assert!(first.get("output_limit_reached").is_none(), "{first}");
    let first_at = event_position(events, "provider_turn_duration", 0);
    let retry_at = event_position(events, "provider_transient_retry", 0);
    let second_at = event_position(events, "provider_turn_duration", 1);
    assert!(first_at < retry_at && retry_at < second_at, "{events:?}");
}

#[test]
fn transient_retry_keeps_write_reply_telemetry_on_the_successful_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let events_path = dir.path().join("events.jsonl");
    let cfg = config(dir.path().to_path_buf(), &events_path);
    let write = AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new(
            "Write",
            json!({"path": "a.txt", "content": "ok"}),
        )],
        prompt_tokens: None,
        completion_tokens: None,
    };
    let mut fake = Fake::new(vec![
        Err(transient_failure()),
        Ok(write),
        Ok(AssistantReply::text("done")),
    ]);
    let mut session = SessionSnapshot::new();
    let outcome = run_session_with_outcome_with_ui(
        &mut fake,
        &mut session,
        "create a.txt",
        &[],
        &cfg,
        &NOOP_UI,
    )
    .unwrap();
    assert_eq!(outcome.final_text, "done");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "ok"
    );

    let events = event_values(&events_path);
    assert_first_failure_and_order(&events);
    let second = turn_durations(&events)[1];
    assert_eq!(second["ok"], json!(true), "{second}");
    assert_eq!(second["tool_calls_in_response"], json!(1), "{second}");
    assert_eq!(second["num_predict"], json!(100), "{second}");
    assert_eq!(second["output_limit_reached"], json!(false), "{second}");
    assert_eq!(second["write_or_edit_succeeded"], json!(true), "{second}");
}

#[test]
fn transient_retry_keeps_text_reply_telemetry_on_the_successful_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let events_path = dir.path().join("events.jsonl");
    let cfg = config(dir.path().to_path_buf(), &events_path);
    let mut fake = Fake::new(vec![
        Err(transient_failure()),
        Ok(AssistantReply::text("done")),
    ]);
    let mut session = SessionSnapshot::new();
    let outcome = run_session_with_outcome_with_ui(
        &mut fake,
        &mut session,
        "Summarize this workspace.",
        &[],
        &cfg,
        &NOOP_UI,
    )
    .unwrap();
    assert_eq!(outcome.final_text, "done");

    let events = event_values(&events_path);
    assert_first_failure_and_order(&events);
    let turns = turn_durations(&events);
    assert_eq!(turns.len(), 2, "{events:?}");
    let second = turns[1];
    assert_eq!(second["ok"], json!(true), "{second}");
    assert_eq!(second["tool_calls_in_response"], json!(0), "{second}");
    assert_eq!(second["num_predict"], json!(100), "{second}");
    assert_eq!(second["output_limit_reached"], json!(false), "{second}");
    assert_eq!(second["write_or_edit_succeeded"], json!(false), "{second}");
}

#[test]
fn transient_retry_state_is_fresh_for_the_turn_after_a_native_parse_retry() {
    let dir = tempfile::tempdir().unwrap();
    let events_path = dir.path().join("events.jsonl");
    let cfg = config(dir.path().to_path_buf(), &events_path);
    let mut fake = Fake::new(vec![
        Err(transient_failure()),
        Err(anyhow::anyhow!(
            "OpenAI function_call arguments are not valid JSON"
        )),
        Err(transient_failure()),
        Err(transient_failure()),
        Ok(AssistantReply::text("done")),
    ]);
    let mut session = SessionSnapshot::new();
    let outcome = run_session_with_outcome_with_ui(
        &mut fake,
        &mut session,
        "Summarize this workspace.",
        &[],
        &cfg,
        &NOOP_UI,
    )
    .unwrap();
    assert_eq!(outcome.final_text, "done");

    let events = event_values(&events_path);
    let retries = events
        .iter()
        .filter(|event| event["event"] == "provider_transient_retry")
        .collect::<Vec<_>>();
    assert_eq!(retries.len(), 3, "{events:?}");
    let attempts = retries
        .iter()
        .map(|event| event["attempt"].as_u64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(attempts, vec![1, 1, 2], "{retries:?}");
    let limits = retries
        .iter()
        .map(|event| event["attempt_limit"].as_u64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(limits, vec![2, 2, 2], "{retries:?}");
    let backoffs = retries
        .iter()
        .map(|event| event["backoff_ms"].as_u64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(backoffs, vec![1000, 1000, 2000], "{retries:?}");
    assert!(
        !events
            .iter()
            .any(|event| event["event"] == "provider_transient_retry_exhausted"),
        "{events:?}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event["event"] == "native_tool_parse_retry_feedback")
            .count(),
        1,
        "{events:?}"
    );
}
