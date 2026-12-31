//! Issue #1659: Read turns after a Write never complete a direct run. A turn
//! that only repeats Reads already seen since the last Write, Edit, or Bash
//! call gets one hint per series, and an existing limit stops a model that
//! only repeats the same Read.

use std::path::Path;
use std::sync::{Arc, Mutex};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::minimal_loop::loop_run::{
    RunSessionOutcome, RunStopReason, run_session_with_outcome_with_ui,
};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, SessionSnapshot, ToolCall};
use commandagent::tools::registry::ToolSpec;
use commandagent::tui::NOOP_UI;
use serde_json::{Value, json};

const HINT_MARKER: &str = "Finish with a final answer if all work is done, otherwise go on.";
const PROMPT: &str = "Update the notes file.";

#[derive(Clone)]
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
        ollama_host: "http://127.0.0.1:9".to_string(),
        ollama_think: None,
        lm_studio_host: "http://127.0.0.1:9".to_string(),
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

fn tool_reply(name: &str, arguments: Value) -> AssistantReply {
    AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new(name, arguments)],
        prompt_tokens: None,
        completion_tokens: None,
    }
}

fn tool_calls(calls: Vec<(&str, Value)>) -> AssistantReply {
    AssistantReply {
        content: String::new(),
        tool_calls: calls
            .into_iter()
            .enumerate()
            .map(|(index, (name, arguments))| ToolCall {
                id: format!("call-{index}"),
                name: name.to_string(),
                arguments,
            })
            .collect(),
        prompt_tokens: None,
        completion_tokens: None,
    }
}

fn write(path: &str, content: &str) -> AssistantReply {
    tool_reply("Write", json!({"path": path, "content": content}))
}

fn edit(path: &str, old: &str, new_value: &str) -> AssistantReply {
    tool_reply(
        "Edit",
        json!({"path": path, "old_string": old, "new_string": new_value}),
    )
}

fn read(path: &str) -> AssistantReply {
    tool_reply("Read", json!({"path": path}))
}

fn read_range(path: &str, start_line: usize, end_line: usize) -> AssistantReply {
    tool_reply(
        "Read",
        json!({"path": path, "start_line": start_line, "end_line": end_line}),
    )
}

fn bash(command: &str) -> AssistantReply {
    tool_reply("Bash", json!({"command": command}))
}

fn run(
    root: &Path,
    max_iterations: usize,
    required_paths: &[String],
    client: &mut ScriptedClient,
) -> (
    Result<RunSessionOutcome, String>,
    Vec<Vec<ConversationMessage>>,
) {
    let config = config(root, max_iterations);
    let result = run_session_with_outcome_with_ui(
        client,
        &mut SessionSnapshot::new(),
        PROMPT,
        required_paths,
        &config,
        &NOOP_UI,
    )
    .map_err(|error| format!("{error:#}"));
    let requests = client.requests.lock().unwrap().clone();
    (result, requests)
}

fn hint_occurrences(requests: &[Vec<ConversationMessage>]) -> usize {
    requests
        .iter()
        .flatten()
        .map(|message| message.content.matches(HINT_MARKER).count())
        .sum()
}

fn hint_requests(requests: &[Vec<ConversationMessage>]) -> usize {
    requests
        .iter()
        .filter(|messages| {
            messages
                .iter()
                .any(|message| message.content.contains(HINT_MARKER))
        })
        .count()
}

#[test]
fn write_then_two_read_parts_then_edit_reaches_the_edit_and_final_answer() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut client = ScriptedClient::new(vec![
        write("notes.txt", "alpha\nbeta\ngamma\ndelta\n"),
        read_range("notes.txt", 1, 2),
        read_range("notes.txt", 3, 4),
        edit("notes.txt", "beta", "BETA"),
        AssistantReply::text("done"),
    ]);

    let (result, requests) = run(&root, 8, &[], &mut client);

    let outcome = result.unwrap_or_else(|error| panic!("expected a normal final: {error}"));
    assert_eq!(outcome.final_text, "done");
    assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
    assert_eq!(outcome.tool_calls, 4);
    assert_eq!(
        std::fs::read_to_string(root.join("notes.txt")).unwrap(),
        "alpha\nBETA\ngamma\ndelta\n"
    );
    assert!(outcome.changed_paths.iter().any(|path| path == "notes.txt"));
    assert_eq!(hint_occurrences(&requests), 0);
}

#[test]
fn repeated_read_after_write_gets_one_hint_and_stops_at_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut replies = vec![write("notes.txt", "alpha\nbeta\n")];
    replies.extend((0..8).map(|_| read("notes.txt")));
    let mut client = ScriptedClient::new(replies);

    let (result, requests) = run(&root, 2, &[], &mut client);

    assert!(
        result.is_err(),
        "a repeated Read must not complete the run: {:?}",
        result.map(|outcome| outcome.final_text)
    );
    assert!(
        !client.replies.lock().unwrap().is_empty(),
        "scripted replies were exhausted instead of reaching the limit"
    );
    assert_eq!(hint_occurrences(&requests), 1);
    assert_eq!(hint_requests(&requests), 1);
    let events = std::fs::read_to_string(root.join("events.jsonl")).unwrap_or_default();
    assert!(
        !events.contains("post_write_read_confirmation_completed"),
        "{events}"
    );
}

#[test]
fn reading_two_files_alternately_gives_one_hint() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut client = ScriptedClient::new(vec![
        tool_calls(vec![
            ("Write", json!({"path": "a.txt", "content": "a\n"})),
            ("Write", json!({"path": "b.txt", "content": "b\n"})),
        ]),
        read("a.txt"),
        read("b.txt"),
        read("a.txt"),
        read("b.txt"),
        AssistantReply::text("done"),
    ]);

    let (result, requests) = run(&root, 8, &[], &mut client);

    let outcome = result.unwrap_or_else(|error| panic!("expected a normal final: {error}"));
    assert_eq!(outcome.final_text, "done");
    assert_eq!(hint_occurrences(&requests), 1);
    assert_eq!(hint_requests(&requests), 1);
}

#[test]
fn a_bash_call_starts_a_new_read_series() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut client = ScriptedClient::new(vec![
        write("notes.txt", "alpha\nbeta\n"),
        read("notes.txt"),
        read("notes.txt"),
        bash("true"),
        read("notes.txt"),
        read("notes.txt"),
        AssistantReply::text("done"),
    ]);

    let (result, requests) = run(&root, 8, &[], &mut client);

    let outcome = result.unwrap_or_else(|error| panic!("expected a normal final: {error}"));
    assert_eq!(outcome.final_text, "done");
    assert_eq!(hint_occurrences(&requests), 2);
    assert_eq!(hint_requests(&requests), 2);
}

#[test]
fn glob_and_grep_neither_break_the_series_nor_count_as_reads() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut client = ScriptedClient::new(vec![
        write("notes.txt", "alpha\nbeta\n"),
        read("notes.txt"),
        tool_calls(vec![
            ("Read", json!({"path": "notes.txt"})),
            ("Glob", json!({"pattern": "*.txt"})),
        ]),
        read("notes.txt"),
        tool_reply("Grep", json!({"pattern": "alpha", "path": "."})),
        read("notes.txt"),
        read("notes.txt"),
        AssistantReply::text("done"),
    ]);

    let (result, requests) = run(&root, 10, &[], &mut client);

    let outcome = result.unwrap_or_else(|error| panic!("expected a normal final: {error}"));
    assert_eq!(outcome.final_text, "done");
    assert_eq!(hint_occurrences(&requests), 1);
    assert_eq!(hint_requests(&requests), 1);
}

#[test]
fn reads_without_a_write_get_no_hint() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::write(root.join("notes.txt"), "alpha\nbeta\n").unwrap();
    let mut client = ScriptedClient::new(vec![
        read("notes.txt"),
        read("notes.txt"),
        bash("printf 'changed\\n' > notes.txt"),
        read("notes.txt"),
        read("notes.txt"),
        AssistantReply::text("done"),
    ]);

    let (result, requests) = run(&root, 8, &[], &mut client);

    let outcome = result.unwrap_or_else(|error| panic!("expected a normal final: {error}"));
    assert_eq!(outcome.final_text, "done");
    assert_eq!(hint_occurrences(&requests), 0);
    assert_eq!(
        std::fs::read_to_string(root.join("notes.txt")).unwrap(),
        "changed\n"
    );
}

#[test]
fn a_repeated_read_after_an_edit_gets_one_hint() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::write(root.join("notes.txt"), "alpha\nbeta\n").unwrap();
    let mut client = ScriptedClient::new(vec![
        edit("notes.txt", "beta", "BETA"),
        read("notes.txt"),
        read("notes.txt"),
        AssistantReply::text("done"),
    ]);

    let (result, requests) = run(&root, 8, &[], &mut client);

    let outcome = result.unwrap_or_else(|error| panic!("expected a normal final: {error}"));
    assert_eq!(outcome.final_text, "done");
    assert_eq!(
        std::fs::read_to_string(root.join("notes.txt")).unwrap(),
        "alpha\nBETA\n"
    );
    assert_eq!(hint_occurrences(&requests), 1);
    assert_eq!(hint_requests(&requests), 1);
}

#[test]
fn no_hint_while_a_required_path_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut replies = vec![write("notes.txt", "alpha\nbeta\n")];
    replies.extend((0..8).map(|_| read("notes.txt")));
    let mut client = ScriptedClient::new(replies);
    let required = vec!["missing.txt".to_string()];

    let (result, requests) = run(&root, 2, &required, &mut client);

    assert!(result.is_err());
    assert!(
        !client.replies.lock().unwrap().is_empty(),
        "scripted replies were exhausted instead of reaching the limit"
    );
    assert_eq!(hint_occurrences(&requests), 0);
}
