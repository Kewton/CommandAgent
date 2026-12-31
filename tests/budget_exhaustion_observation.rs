//! Issue #959: the iteration-budget `loop_stop` carries nine additive
//! observation fields. Scenarios live in the synthetic corpus fixture
//! `tests/corpus/apps/budget-exhaustion-observation/fixtures/events.jsonl` and
//! run through the public minimal loop with a scripted `ChatClient`.
//!
//! Every row pins the behavior of the base commit 20b549fc: the stop reason,
//! the error text, the event-name sequence, the request digests, and the
//! `loop_stop` line were recorded from that source before the observation
//! existed. Only the nine new fields come from the rules in the Issue body.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use clap::Parser;
use commandagent::cli::Cli;
use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui;
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, SessionSnapshot, ToolCall};
use commandagent::tools::registry::ToolSpec;
use commandagent::tui::NOOP_UI;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

const FIXTURE: &str =
    include_str!("corpus/apps/budget-exhaustion-observation/fixtures/events.jsonl");
const PROMPT: &str = "Keep the notes file current and check it with shell commands.";
const NUM_PREDICT: usize = 100;
const BUDGET_FIELDS: [&str; 9] = [
    "iteration_limit",
    "iterations_used",
    "iteration_budget_exhausted",
    "successful_write_count",
    "last_successful_write_iteration",
    "bash_results_after_last_write",
    "bash_failures_after_last_write",
    "last_bash_after_last_write_succeeded",
    "write_failure_after_last_write",
];

#[derive(Clone)]
struct ScriptedClient {
    replies: Arc<Mutex<Vec<AssistantReply>>>,
    requests: Arc<Mutex<Vec<Vec<ConversationMessage>>>>,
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

/// The iteration budget is parsed from `--max-iterations`, as the binary does.
fn parsed_max_iterations(value: u64) -> usize {
    Cli::parse_from(["commandagent", "--max-iterations", &value.to_string()]).max_iterations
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
        num_predict: NUM_PREDICT,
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
    } else if let Some(path) = call.get("read") {
        ("Read", json!({"path": path}))
    } else if let Some(pattern) = call.get("glob") {
        ("Glob", json!({"pattern": pattern}))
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
            if step.get("capped").is_some() {
                return AssistantReply {
                    content: String::new(),
                    tool_calls: Vec::new(),
                    prompt_tokens: None,
                    completion_tokens: Some(NUM_PREDICT as u64),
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
    root: PathBuf,
    _dir: tempfile::TempDir,
    error: Option<String>,
    requests: Vec<Vec<ConversationMessage>>,
    remaining_replies: usize,
    lines: Vec<String>,
}

impl Trace {
    fn normalize(&self, text: &str) -> String {
        let mut text = text.to_string();
        if let Ok(canonical) = self.root.canonicalize() {
            text = text.replace(&canonical.display().to_string(), "<ROOT>");
        }
        text = text.replace(&self.root.display().to_string(), "<ROOT>");
        // Wall-clock durations and generated recovery-file ids differ per run.
        for (pattern, replacement) in [
            (r"elapsed_ms: [0-9]+", "elapsed_ms: <N>"),
            (r"total_duration_ms=[0-9]+", "total_duration_ms=<N>"),
            (
                r#""max_length_no_tool_call_duration_ms":[0-9]+"#,
                "\"max_length_no_tool_call_duration_ms\":\"<N>\"",
            ),
            (
                r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}",
                "<ID>",
            ),
        ] {
            text = regex::Regex::new(pattern)
                .unwrap()
                .replace_all(&text, replacement)
                .into_owned();
        }
        text
    }

    fn request_digests(&self) -> Vec<String> {
        self.requests
            .iter()
            .map(|messages| {
                let text = self.normalize(&serde_json::to_string(messages).unwrap());
                Sha256::digest(text.as_bytes())
                    .iter()
                    .take(8)
                    .map(|byte| format!("{byte:02x}"))
                    .collect()
            })
            .collect()
    }

    fn events(&self) -> Vec<Value> {
        self.lines
            .iter()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn event_names(&self) -> Vec<String> {
        self.events()
            .iter()
            .map(|event| event["event"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    /// The single `loop_stop` line exactly as it was written.
    fn loop_stop_line(&self) -> String {
        let stops: Vec<&String> = self
            .lines
            .iter()
            .filter(|line| serde_json::from_str::<Value>(line).unwrap()["event"] == "loop_stop")
            .collect();
        assert_eq!(stops.len(), 1, "{:?}", self.lines);
        self.normalize(stops[0])
    }
}

fn run(row: &Value) -> Trace {
    let dir = tempfile::tempdir().unwrap();
    let max_iterations = parsed_max_iterations(row["max_iterations"].as_u64().unwrap());
    let required_paths: Vec<String> = row["required_paths"]
        .as_array()
        .map(|paths| {
            paths
                .iter()
                .map(|path| path.as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default();
    let mut client = ScriptedClient {
        replies: Arc::new(Mutex::new(replies(row["script"].as_array().unwrap()))),
        requests: Arc::new(Mutex::new(Vec::new())),
    };
    // The canonical root keeps tool output the same on every platform: Read
    // shows a path relative to the workspace root only when the resolved path
    // starts with it, and macOS's temporary directory is behind a symlink.
    let root = dir.path().canonicalize().unwrap();
    let mut config = config(&root, max_iterations);
    if let Some(contract) = row.get("contract") {
        let path = root.join("completion-contract.json");
        std::fs::write(&path, serde_json::to_vec_pretty(contract).unwrap()).unwrap();
        config.completion_contract_path = Some(path);
    }
    let result = run_session_with_outcome_with_ui(
        &mut client,
        &mut SessionSnapshot::new(),
        PROMPT,
        &required_paths,
        &config,
        &NOOP_UI,
    );
    let lines = std::fs::read_to_string(root.join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    let requests = client.requests.lock().unwrap().clone();
    let remaining_replies = client.replies.lock().unwrap().len();
    let mut trace = Trace {
        root,
        _dir: dir,
        error: None,
        requests,
        remaining_replies,
        lines,
    };
    trace.error = result
        .err()
        .map(|error| trace.normalize(&format!("{error:#}")));
    trace
}

fn rows() -> Vec<Value> {
    FIXTURE
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .inspect(|row| assert_eq!(row["kind"], "synthetic", "{row}"))
        // Plan-step rows need crate-internal options; the leaf tests run them.
        .filter(|row| row.get("entry").is_none())
        .collect()
}

fn row(id: &str) -> Value {
    rows()
        .into_iter()
        .find(|row| row["id"] == id)
        .unwrap_or_else(|| panic!("missing fixture row {id}"))
}

/// `--max-iterations` + 3 empty-response recovery iterations, plus the
/// existing completion-contract allowance (3 per required path, at least one
/// path, and one more) when the row carries a contract.
fn expected_iteration_limit(row: &Value) -> u64 {
    let base = row["max_iterations"].as_u64().unwrap() + 3;
    let Some(contract) = row.get("contract") else {
        return base;
    };
    let required = contract["required_paths"].as_array().unwrap().len() as u64;
    base + 3 * required.max(1) + 1
}

/// The base behavior the row pins: everything except the nine new fields.
fn assert_base_behavior(row: &Value, trace: &Trace) {
    let id = row["id"].as_str().unwrap();
    let expect = &row["expect"];
    assert_eq!(expect["source"], "20b549fc", "{id}");
    assert_eq!(
        trace.error.as_deref(),
        expect["error"].as_str(),
        "{id}: error text"
    );
    assert_eq!(
        trace.remaining_replies, 0,
        "{id}: every scripted reply used"
    );
    assert_eq!(
        json!(trace.request_digests()),
        expect["request_digests"],
        "{id}: requests"
    );
    assert_eq!(
        json!(trace.event_names()),
        expect["event_names"],
        "{id}: event sequence"
    );
}

fn budget_object(row: &Value, trace: &Trace) -> Map<String, Value> {
    let line = trace.loop_stop_line();
    let Value::Object(object) = serde_json::from_str::<Value>(&line).unwrap() else {
        panic!("loop_stop is not an object: {line}");
    };
    assert_eq!(object["reason"], row["expect"]["reason"], "{line}");
    object
}

// Issue #1265: the default-on low-budget wrap-up notice. Keep the exact texts
// in this test, never import the production wording, so a drift fails here.

const LOW_BUDGET_EVENT: &str = "post_edit_low_budget_wrap_up";
const LOW_BUDGET_LEAD: &str = "including this one, and the workspace already has edits.";
const LOW_BUDGET_NOTICE_3: &str = "3 model calls remain, including this one, and the workspace already has edits. Do not start new refactors or exploratory loops. If a minimal fix or one concise verification is still needed, do it within these calls, then conclude with a summary of the edits and the verification results you observed. If work is unfinished or unverified (for example, when the host does not have a tool or module), say so honestly; never claim a check passed unless it ran and succeeded. The active completion and verification gates still apply.";
const LOW_BUDGET_NOTICE_2: &str = "2 model calls remain, including this one, and the workspace already has edits. Do not start new refactors or exploratory loops. If a minimal fix or one concise verification is still needed, do it within these calls, then conclude with a summary of the edits and the verification results you observed. If work is unfinished or unverified (for example, when the host does not have a tool or module), say so honestly; never claim a check passed unless it ran and succeeded. The active completion and verification gates still apply.";

fn low_budget_notice(remaining_calls: usize) -> &'static str {
    match remaining_calls {
        3 => LOW_BUDGET_NOTICE_3,
        2 => LOW_BUDGET_NOTICE_2,
        other => panic!("unexpected remaining_calls {other}"),
    }
}

#[derive(Debug, Clone, Copy)]
struct LowBudgetRow {
    id: &'static str,
    request: usize,
    remaining_calls: usize,
}

const LOW_BUDGET_ROWS: [LowBudgetRow; 8] = [
    LowBudgetRow {
        id: "all-tools-default-budget",
        request: 13,
        remaining_calls: 3,
    },
    LowBudgetRow {
        id: "max-iterations-four",
        request: 5,
        remaining_calls: 3,
    },
    LowBudgetRow {
        id: "no-bash-after-last-write",
        request: 3,
        remaining_calls: 3,
    },
    LowBudgetRow {
        id: "write-failure-after-last-write",
        request: 3,
        remaining_calls: 3,
    },
    LowBudgetRow {
        id: "environment-blocker",
        request: 2,
        remaining_calls: 3,
    },
    LowBudgetRow {
        id: "repeated-success",
        request: 3,
        remaining_calls: 2,
    },
    LowBudgetRow {
        id: "write-rejected",
        request: 2,
        remaining_calls: 3,
    },
    LowBudgetRow {
        id: "policy-blocked-bash",
        request: 2,
        remaining_calls: 3,
    },
];

fn low_budget_occurrences(text: &str) -> usize {
    text.matches(LOW_BUDGET_LEAD).count()
}

fn event_of(line: &str) -> Value {
    serde_json::from_str(line).unwrap()
}

/// Issue #1265: verify the exact notice (and its event) on the one request the
/// allowlist names, then strip both so the caller compares the rest against the
/// unchanged base. Rows outside the allowlist must carry neither.
fn strip_low_budget_notice(row: &Value, trace: &mut Trace) {
    let id = row["id"].as_str().unwrap();
    let total: usize = trace
        .requests
        .iter()
        .flatten()
        .map(|message| low_budget_occurrences(&message.content))
        .sum();
    let indexes: Vec<usize> = trace
        .lines
        .iter()
        .enumerate()
        .filter(|(_, line)| event_of(line)["event"] == LOW_BUDGET_EVENT)
        .map(|(index, _)| index)
        .collect();
    let Some(expected) = LOW_BUDGET_ROWS.iter().find(|row| row.id == id) else {
        assert_eq!(total, 0, "{id}: unexpected #1265 notice");
        assert!(indexes.is_empty(), "{id}: unexpected #1265 event");
        return;
    };
    assert_eq!(total, 1, "{id}: the #1265 notice must appear exactly once");
    assert_eq!(indexes.len(), 1, "{id}: one #1265 event: {indexes:?}");
    let index = indexes[0];
    let event = event_of(&trace.lines[index]);
    assert_eq!(event["event"], LOW_BUDGET_EVENT, "{id}");
    assert_eq!(event["prompt_version"], 1, "{id}");
    assert_eq!(event["iteration"], expected.request as u64, "{id}");
    assert_eq!(
        event["iteration_limit"],
        expected_iteration_limit(row),
        "{id}"
    );
    assert_eq!(
        event["remaining_calls"], expected.remaining_calls as u64,
        "{id}"
    );
    let mut keys = event
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    keys.sort();
    let mut expected_keys = [
        "event",
        "schema_version",
        "prompt_version",
        "iteration",
        "iteration_limit",
        "remaining_calls",
    ]
    .iter()
    .map(|key| key.to_string())
    .collect::<Vec<_>>();
    expected_keys.sort();
    assert_eq!(keys, expected_keys, "{id}: {event}");
    let durations_before = trace.lines[..index]
        .iter()
        .filter(|line| event_of(line)["event"] == "provider_turn_duration")
        .count();
    assert_eq!(durations_before, expected.request, "{id}");
    assert_eq!(
        event_of(&trace.lines[index - 1])["event"],
        "provider_turn_duration",
        "{id}"
    );
    trace.lines.remove(index);
    let messages = trace
        .requests
        .get_mut(expected.request - 1)
        .unwrap_or_else(|| panic!("{id}: request {} is missing", expected.request));
    let last = messages
        .last_mut()
        .unwrap_or_else(|| panic!("{id}: request {} is empty", expected.request));
    assert_eq!(last.role, "user", "{id}");
    assert_eq!(
        last.content,
        low_budget_notice(expected.remaining_calls),
        "{id}"
    );
    messages.pop();
    let remaining: usize = trace
        .requests
        .iter()
        .flatten()
        .map(|message| low_budget_occurrences(&message.content))
        .sum();
    assert_eq!(remaining, 0, "{id}: the notice was not fully stripped");
}

/// Rows outside Issue #1265's allowlist must carry neither the notice nor its
/// event.
fn assert_no_low_budget_notice(id: &str, trace: &Trace) {
    let total: usize = trace
        .requests
        .iter()
        .flatten()
        .map(|message| low_budget_occurrences(&message.content))
        .sum();
    assert_eq!(total, 0, "{id}: unexpected #1265 notice");
    assert!(
        !trace
            .lines
            .iter()
            .any(|line| event_of(line)["event"] == LOW_BUDGET_EVENT),
        "{id}: unexpected #1265 event"
    );
}

// Issue #1419: the default-on repeat-failure guard. Keep the exact text here,
// never import the production wording, so a drift fails this test.

const REPEAT_FAILURE_EVENT: &str = "repeat_failure_guard";
const REPEAT_FAILURE_NOTICE: &str = "[CommandAgent Guard Notice] The same command failed before and nothing has changed since (no edit, no workspace change, no successful command). Before retrying the same command, inspect root cause lines or modify code hypothesis.";
const REPEAT_FAILURE_NOTICE_ROW: &str = "no-writes";
const REPEAT_FAILURE_EVENT_ROWS: [&str; 2] = ["no-writes", "same-response-reset"];

/// Issue #1419: verify the guard event on the two rows it fires on, assert no
/// blocked event anywhere, and strip the event before the base comparison.
fn without_repeat_failure_event(id: &str, lines: &mut Vec<String>) {
    let is_event = |line: &String| {
        serde_json::from_str::<Value>(line).unwrap()["event"] == REPEAT_FAILURE_EVENT
    };
    let events: Vec<Value> = lines
        .iter()
        .filter(|line| is_event(line))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for event in &events {
        assert_ne!(
            event["stage"], "blocked",
            "{id}: unexpected #1419 blocked event {event}"
        );
    }
    if !REPEAT_FAILURE_EVENT_ROWS.contains(&id) {
        assert!(
            events.is_empty(),
            "{id}: unexpected #1419 guard event {events:?}"
        );
        return;
    }
    assert_eq!(events.len(), 1, "{id}: one #1419 guard event: {events:?}");
    let event = &events[0];
    assert_eq!(event["stage"], "notice", "{id}");
    assert_eq!(event["strike"], 1, "{id}");
    assert!(
        event["history_len"].as_u64().is_some_and(|len| len >= 1),
        "{id}: {event}"
    );
    assert_eq!(event["reason"], "same_command", "{id}");
    assert_eq!(event["classification"], "code_failure", "{id}");
    lines.retain(|line| !is_event(line));
}

fn repeat_failure_notice_occurrences(text: &str) -> usize {
    text.matches(REPEAT_FAILURE_NOTICE).count()
}

/// Issue #1419: the notice is appended to the last tool result of turn four and
/// reaches the fifth request only on `no-writes`. Verify it and strip it before
/// the base request comparison.
fn without_repeat_failure_notice(id: &str, requests: &mut [Vec<ConversationMessage>]) {
    let total: usize = requests
        .iter()
        .flatten()
        .map(|message| repeat_failure_notice_occurrences(&message.content))
        .sum();
    if id != REPEAT_FAILURE_NOTICE_ROW {
        assert_eq!(total, 0, "{id}: unexpected #1419 notice");
        return;
    }
    assert_eq!(total, 1, "{id}: the #1419 notice must appear exactly once");
    let fifth = requests
        .get_mut(4)
        .unwrap_or_else(|| panic!("{id}: request 5 is missing"));
    let index = fifth
        .iter()
        .rposition(|message| message.role == "tool")
        .unwrap_or_else(|| panic!("{id}: no tool message in request 5"));
    let message = &mut fifth[index];
    assert!(
        message.content.ends_with(REPEAT_FAILURE_NOTICE),
        "{id}: the #1419 notice must end the last tool message: {}",
        message.content
    );
    let stripped = message.content.strip_suffix(REPEAT_FAILURE_NOTICE).unwrap();
    let stripped = stripped.strip_suffix('\n').unwrap_or(stripped);
    message.content = stripped.to_string();
    let remaining: usize = requests
        .iter()
        .flatten()
        .map(|message| repeat_failure_notice_occurrences(&message.content))
        .sum();
    assert_eq!(remaining, 0, "{id}: the notice was not fully stripped");
}

fn check_budget_row(row: &Value) -> Map<String, Value> {
    let id = row["id"].as_str().unwrap();
    let mut trace = run(row);
    strip_low_budget_notice(row, &mut trace);
    without_repeat_failure_event(id, &mut trace.lines);
    without_repeat_failure_notice(id, &mut trace.requests);
    assert_base_behavior(row, &trace);
    let mut object = budget_object(row, &trace);
    let expected = row["expect"]["budget_fields"].as_object().unwrap();
    assert_eq!(expected.len(), BUDGET_FIELDS.len(), "{id}");
    for field in BUDGET_FIELDS {
        let actual = object
            .remove(field)
            .unwrap_or_else(|| panic!("{id}: loop_stop lacks {field}"));
        assert!(
            actual.is_number() || actual.is_boolean() || actual.is_null(),
            "{id}: {field} must be a number, bool, or null: {actual}"
        );
        assert_eq!(&actual, &expected[field], "{id}: {field}");
    }
    let limit = expected_iteration_limit(row);
    assert_eq!(
        expected["iteration_limit"], limit,
        "{id}: limit is --max-iterations + contract allowance + 3"
    );
    assert_eq!(expected["iterations_used"], limit, "{id}");
    assert_eq!(expected["iteration_budget_exhausted"], true, "{id}");
    // With the nine fields removed, the line is byte-for-byte the base line.
    let base = row["expect"]["base_loop_stop"].as_str().unwrap();
    assert_eq!(serde_json::to_string(&object).unwrap(), base, "{id}");
    let roundtrip = serde_json::to_string(&serde_json::from_str::<Value>(base).unwrap()).unwrap();
    assert_eq!(roundtrip, base, "{id}: base line is canonical");
    expected.clone()
}

/// Issue #958/#1173: the fixed recovery sentence (prompt version 3) the minimal loop
/// appends to the request after a tool-less reply at the output limit, here
/// with this file's `NUM_PREDICT`. Kept as the exact text, never a pattern.
const OUTPUT_LIMIT_SENTENCE: &str = "Your previous response reached the output limit (100 tokens) before any tool call arrived, so it is not a final answer. Keep your reasoning short. Make the next tool call now, with one small part of the work. Give a short final report only if all requested work is already done.";
/// The one row whose second request follows a tool-less reply at the limit.
const OUTPUT_LIMIT_SENTENCE_ROW: &str = "other-site-max-length";

/// Takes the #958 sentence back out of the requests of
/// [`OUTPUT_LIMIT_SENTENCE_ROW`]: it must appear exactly once in the whole run,
/// at the end of the last message of its request, after `"\n\n"` or as the
/// whole message, the same two forms the loop composes. Every other row must
/// carry no sentence at all. The digests are then compared with the base
/// unchanged.
fn without_output_limit_sentence(id: &str, requests: &mut [Vec<ConversationMessage>]) {
    let count: usize = requests
        .iter()
        .flatten()
        .map(|message| message.content.matches(OUTPUT_LIMIT_SENTENCE).count())
        .sum();
    if id != OUTPUT_LIMIT_SENTENCE_ROW {
        assert_eq!(count, 0, "{id}: unexpected #958 sentence");
        return;
    }
    assert_eq!(count, 1, "{id}: the #958 sentence must appear exactly once");
    let suffix = format!("\n\n{OUTPUT_LIMIT_SENTENCE}");
    let mut removed = 0usize;
    for messages in requests.iter_mut() {
        let Some(last) = messages.last_mut() else {
            continue;
        };
        if last.content == OUTPUT_LIMIT_SENTENCE {
            messages.pop();
            removed += 1;
        } else if let Some(kept) = last.content.strip_suffix(&suffix) {
            last.content = kept.to_string();
            removed += 1;
        }
    }
    assert_eq!(removed, 1, "{id}: the #958 sentence must end a request");
}

/// Takes the one #958 `output_limit_feedback` event that records the sentence
/// sent in [`OUTPUT_LIMIT_SENTENCE_ROW`] back out of the event lines; every
/// other row must have none. The event sequence is then compared with the
/// base unchanged.
fn without_output_limit_event(id: &str, lines: &mut Vec<String>) {
    let is_event = |line: &String| {
        serde_json::from_str::<Value>(line).unwrap()["event"] == "output_limit_feedback"
    };
    let events: Vec<Value> = lines
        .iter()
        .filter(|line| is_event(line))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    if id != OUTPUT_LIMIT_SENTENCE_ROW {
        assert!(events.is_empty(), "{id}: unexpected #958 event {events:?}");
        return;
    }
    assert_eq!(events.len(), 1, "{id}: {events:?}");
    assert_eq!(events[0]["kind"], "no_tool_call_at_output_limit", "{id}");
    assert_eq!(events[0]["attempt"], 1, "{id}");
    assert_eq!(events[0]["num_predict"], NUM_PREDICT, "{id}");
    lines.retain(|line| !is_event(line));
}

fn check_other_site_row(row: &Value) {
    let id = row["id"].as_str().unwrap();
    assert!(row["expect"]["budget_fields"].is_null(), "{id}");
    let mut trace = run(row);
    assert_no_low_budget_notice(id, &trace);
    without_output_limit_sentence(id, &mut trace.requests);
    without_output_limit_event(id, &mut trace.lines);
    without_repeat_failure_event(id, &mut trace.lines);
    without_repeat_failure_notice(id, &mut trace.requests);
    assert_base_behavior(row, &trace);
    let object = budget_object(row, &trace);
    for field in BUDGET_FIELDS {
        assert!(!object.contains_key(field), "{id}: {field} leaked");
    }
    let base = row["expect"]["base_loop_stop"].as_str().unwrap();
    assert_eq!(trace.loop_stop_line(), base, "{id}: bytes as at base");
}

const BUDGET_ROWS: [&str; 11] = [
    "contract-allowance-budget",
    "all-tools-default-budget",
    "max-iterations-four",
    "no-writes",
    "no-bash-after-last-write",
    "write-failure-after-last-write",
    "environment-blocker",
    "same-response-reset",
    "repeated-success",
    "write-rejected",
    "policy-blocked-bash",
];
const OTHER_SITE_ROWS: [&str; 3] = [
    "other-site-post-write-read",
    "other-site-recoverable-repeat",
    "other-site-max-length",
];

#[test]
fn every_public_fixture_row_has_a_test() {
    let mut ids: Vec<String> = rows()
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_string())
        .collect();
    ids.sort();
    let mut named: Vec<String> = BUDGET_ROWS
        .iter()
        .chain(OTHER_SITE_ROWS.iter())
        .map(|id| id.to_string())
        .collect();
    named.sort();
    assert_eq!(ids, named);
}

#[test]
fn fifteen_tool_turns_exhaust_the_default_budget_with_the_observation() {
    let row = row("all-tools-default-budget");
    assert_eq!(row["script"].as_array().unwrap().len(), 15);
    let fields = check_budget_row(&row);
    assert_eq!(fields["iteration_limit"], 15);
    assert_eq!(fields["iterations_used"], 15);
    assert_eq!(fields["successful_write_count"], 7);
    assert_eq!(fields["last_successful_write_iteration"], 13);
    assert_eq!(fields["bash_results_after_last_write"], 2);
    assert_eq!(fields["bash_failures_after_last_write"], 1);
    assert_eq!(fields["last_bash_after_last_write_succeeded"], false);
    assert_eq!(
        row["expect"]["reason"],
        "budget_exhausted:workspace_progress_recorded"
    );
}

#[test]
fn max_iterations_flag_sets_the_limit_instead_of_fifteen() {
    let row = row("max-iterations-four");
    assert_eq!(parsed_max_iterations(4), 4);
    let fields = check_budget_row(&row);
    assert_eq!(fields["iteration_limit"], 7);
    assert_eq!(fields["iterations_used"], 7);
    assert_eq!(fields["successful_write_count"], 2);
    assert_eq!(fields["last_successful_write_iteration"], 3);
    assert_eq!(fields["bash_results_after_last_write"], 4);
    assert_eq!(fields["last_bash_after_last_write_succeeded"], true);
}

#[test]
fn a_run_without_writes_counts_bash_from_the_start() {
    let fields = check_budget_row(&row("no-writes"));
    assert_eq!(fields["successful_write_count"], 0);
    assert_eq!(fields["last_successful_write_iteration"], Value::Null);
    assert_eq!(fields["bash_results_after_last_write"], 5);
    assert_eq!(fields["bash_failures_after_last_write"], 3);
    assert_eq!(fields["write_failure_after_last_write"], false);
}

#[test]
fn no_bash_after_the_last_write_leaves_zero_and_null() {
    let fields = check_budget_row(&row("no-bash-after-last-write"));
    assert_eq!(fields["last_successful_write_iteration"], 2);
    assert_eq!(fields["bash_results_after_last_write"], 0);
    assert_eq!(fields["bash_failures_after_last_write"], 0);
    assert_eq!(fields["last_bash_after_last_write_succeeded"], Value::Null);
}

#[test]
fn an_edit_failure_after_the_last_write_stays_flagged() {
    let fields = check_budget_row(&row("write-failure-after-last-write"));
    assert_eq!(fields["write_failure_after_last_write"], true);
    assert_eq!(fields["bash_results_after_last_write"], 2);
    assert_eq!(fields["last_bash_after_last_write_succeeded"], true);
}

#[test]
fn a_blocker_keeps_loop_progress_exhausted_and_carries_the_fields() {
    let row = row("environment-blocker");
    assert_eq!(row["expect"]["reason"], "loop_progress_exhausted");
    let fields = check_budget_row(&row);
    assert_eq!(fields["bash_results_after_last_write"], 2);
    assert_eq!(fields["bash_failures_after_last_write"], 1);
    assert_eq!(fields["last_bash_after_last_write_succeeded"], false);
}

#[test]
fn a_write_between_two_bash_calls_of_one_reply_resets_in_tool_order() {
    let fields = check_budget_row(&row("same-response-reset"));
    assert_eq!(fields["last_successful_write_iteration"], 4);
    assert_eq!(fields["bash_results_after_last_write"], 1);
    assert_eq!(fields["bash_failures_after_last_write"], 0);
    assert_eq!(fields["last_bash_after_last_write_succeeded"], true);
}

#[test]
fn a_repeated_successful_command_counts_as_success() {
    let fields = check_budget_row(&row("repeated-success"));
    assert_eq!(fields["bash_results_after_last_write"], 3);
    assert_eq!(fields["bash_failures_after_last_write"], 0);
    assert_eq!(fields["last_bash_after_last_write_succeeded"], true);
}

#[test]
fn a_refused_write_sets_the_failure_flag() {
    let fields = check_budget_row(&row("write-rejected"));
    assert_eq!(fields["successful_write_count"], 1);
    assert_eq!(fields["write_failure_after_last_write"], true);
}

#[test]
fn a_completion_contract_adds_its_allowance_to_the_limit() {
    let row = row("contract-allowance-budget");
    assert_eq!(parsed_max_iterations(1), 1);
    // 1 (--max-iterations) + 3 x 1 required path + 1 (contract) + 3 (recovery).
    assert_eq!(expected_iteration_limit(&row), 8);
    assert_eq!(row["script"].as_array().unwrap().len(), 8);
    let fields = check_budget_row(&row);
    assert_eq!(fields["iteration_limit"], 8);
    assert_eq!(fields["iterations_used"], 8);
    assert_eq!(fields["successful_write_count"], 4);
    assert_eq!(fields["last_successful_write_iteration"], 7);
    assert_eq!(fields["bash_results_after_last_write"], 1);
    assert_eq!(fields["last_bash_after_last_write_succeeded"], true);
    assert_eq!(row["expect"]["reason"], "artifact_follow_through_exhausted");
}

#[test]
fn policy_blocked_bash_is_not_counted() {
    let fields = check_budget_row(&row("policy-blocked-bash"));
    assert_eq!(fields["bash_results_after_last_write"], 1);
    assert_eq!(fields["bash_failures_after_last_write"], 0);
    assert_eq!(fields["last_bash_after_last_write_succeeded"], true);
}

#[test]
fn other_stop_sites_keep_their_base_bytes_without_the_fields() {
    for id in OTHER_SITE_ROWS {
        check_other_site_row(&row(id));
    }
}
