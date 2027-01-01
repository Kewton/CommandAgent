//! Issue #1265 (step 3 of #1242): a default-on, guidance-only wrap-up notice
//! when 2-3 model calls remain and the workspace already has live edits.
//!
//! Scenarios live in the synthetic corpus fixture
//! `tests/corpus/apps/post-edit-low-budget-wrap-up/fixtures/events.jsonl` and
//! run through the public minimal loop with a scripted `ChatClient`. The row
//! with `COMMANDAGENT_BUDGET_CLOSING=once` runs in a child process of this test
//! binary, so this file never changes the environment in-process.

use std::cell::Cell;
use std::collections::VecDeque;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui;
use commandagent::providers::streaming::CancelToken;
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, SessionSnapshot, ToolCall};
use commandagent::tools::registry::ToolSpec;
use commandagent::tui::status::UiStatus;
use commandagent::tui::{InteractionUi, UiGuard};
use serde_json::{Value, json};

const FIXTURE: &str =
    include_str!("../corpus/apps/post-edit-low-budget-wrap-up/fixtures/events.jsonl");
const CORPUS_README: &str = include_str!("../corpus/apps/post-edit-low-budget-wrap-up/README.md");
const PROMPT: &str = "Edit the workspace file and check it with shell commands.";
const EVENT: &str = "post_edit_low_budget_wrap_up";
const STEP1_MARKER: &str = "does not complete the run";
const LOW_BUDGET_LEAD: &str = "including this one, and the workspace already has edits.";
const NOTICE_3: &str = "3 model calls remain, including this one, and the workspace already has edits. Do not start new refactors or exploratory loops. If a minimal fix or one concise verification is still needed, do it within these calls, then conclude with a summary of the edits and the verification results you observed. If work is unfinished or unverified (for example, when the host does not have a tool or module), say so honestly; never claim a check passed unless it ran and succeeded. The active completion and verification gates still apply.";
const NOTICE_2: &str = "2 model calls remain, including this one, and the workspace already has edits. Do not start new refactors or exploratory loops. If a minimal fix or one concise verification is still needed, do it within these calls, then conclude with a summary of the edits and the verification results you observed. If work is unfinished or unverified (for example, when the host does not have a tool or module), say so honestly; never claim a check passed unless it ran and succeeded. The active completion and verification gates still apply.";
const NOTICE_1: &str = "1 model call remains, including this one, and the workspace already has edits. Do not start new refactors or exploratory loops. If a minimal fix or one concise verification is still needed, do it within these calls, then conclude with a summary of the edits and the verification results you observed. If work is unfinished or unverified (for example, when the host does not have a tool or module), say so honestly; never claim a check passed unless it ran and succeeded. The active completion and verification gates still apply.";
/// The Issue #958 sentence for this file's `num_predict = 100` row.
const OUTPUT_LIMIT_SENTENCE: &str = "Your previous response reached the output limit (100 tokens) before any tool call arrived, so it is not a final answer. Keep your reasoning short. Make the next tool call now, with one small part of the work. Give a short final report only if all requested work is already done.";
/// Child-process handshake for the `COMMANDAGENT_BUDGET_CLOSING=once` row.
const CHILD_ID: &str = "COMMANDAGENT_LOW_BUDGET_WRAP_UP_CHILD_ID";
const CHILD_OUT: &str = "COMMANDAGENT_LOW_BUDGET_WRAP_UP_CHILD_OUT";

fn notice(remaining_calls: usize) -> &'static str {
    match remaining_calls {
        3 => NOTICE_3,
        2 => NOTICE_2,
        1 => NOTICE_1,
        other => panic!("unexpected remaining_calls {other}"),
    }
}

#[derive(Clone)]
struct ScriptedClient {
    replies: Arc<Mutex<VecDeque<AssistantReply>>>,
    requests: Arc<Mutex<Vec<Vec<ConversationMessage>>>>,
    /// When set, a request carrying the notice raises this flag (the UI then
    /// reports an interrupt) and the call waits until the provider call
    /// cancels it, so the request is interrupted after it reached the client.
    abort_on_notice: Option<Arc<AtomicBool>>,
    cancel: Option<CancelToken>,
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
        if let Some(flag) = &self.abort_on_notice
            && messages
                .iter()
                .any(|message| message.content.contains(LOW_BUDGET_LEAD))
        {
            flag.store(true, Ordering::SeqCst);
            let token = self.cancel.clone().expect("the provider call sets a token");
            let started = std::time::Instant::now();
            while !token.is_cancelled() && started.elapsed() < Duration::from_secs(60) {
                std::thread::sleep(Duration::from_millis(1));
            }
            anyhow::bail!("scripted request interrupted");
        }
        let mut replies = self.replies.lock().unwrap();
        if replies.is_empty() {
            anyhow::bail!("scripted client exhausted");
        }
        Ok(replies.remove(0).expect("scripted reply"))
    }

    fn set_cancel_token(&mut self, token: CancelToken) {
        self.cancel = Some(token);
    }
}

/// A UI that reports an interrupt once the given model call has started, that
/// is, after the request was built and before the client is called.
struct CancelAtModelCall {
    calls: Cell<usize>,
    cancel_at: usize,
    /// Raised by the client once it holds the notice request.
    received_notice: Option<Arc<AtomicBool>>,
}

impl InteractionUi for CancelAtModelCall {
    fn before_model_call(&self, _label: &str) -> UiGuard {
        self.calls.set(self.calls.get() + 1);
        UiGuard::noop()
    }

    fn before_tool_call(&self, _name: &str) -> UiGuard {
        UiGuard::noop()
    }

    fn publish_status(&self, _status: UiStatus) {}

    fn interrupted(&self) -> bool {
        self.calls.get() >= self.cancel_at
            || self
                .received_notice
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
    }
}

fn config(root: &Path, row: &Value) -> Config {
    Config {
        workspace_root: root.to_path_buf(),
        state_dir: root.join(".commandagent/state"),
        eval_events_path: Some(root.join(".commandagent/events.jsonl")),
        completion_contract_path: None,
        yes: true,
        offline: false,
        context_budget: row["context_budget"].as_u64().unwrap_or(100_000) as usize,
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
        num_predict: row["num_predict"].as_u64().unwrap_or(100) as usize,
        max_iterations: row["max_iterations"].as_u64().unwrap() as usize,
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
        profile: row["profile"].as_str().unwrap_or("generic").to_string(),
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
    } else {
        panic!("unknown script call {call}");
    };
    ToolCall {
        id: format!("call-{index}"),
        name: name.to_string(),
        arguments,
    }
}

fn replies(script: &[Value], num_predict: usize) -> Vec<AssistantReply> {
    let mut next_id = 0usize;
    script
        .iter()
        .map(|step| {
            if let Some(text) = step.get("final") {
                return AssistantReply {
                    content: text.as_str().unwrap().to_string(),
                    tool_calls: Vec::new(),
                    prompt_tokens: None,
                    completion_tokens: None,
                };
            }
            if step.get("capped").is_some() {
                return AssistantReply {
                    content: String::new(),
                    tool_calls: Vec::new(),
                    prompt_tokens: None,
                    completion_tokens: Some(num_predict as u64),
                };
            }
            let calls = step
                .as_array()
                .unwrap_or_else(|| panic!("unknown script step {step}"))
                .iter()
                .map(|call| {
                    next_id += 1;
                    tool_call(next_id, call)
                })
                .collect();
            AssistantReply {
                content: String::new(),
                tool_calls: calls,
                prompt_tokens: None,
                completion_tokens: None,
            }
        })
        .collect()
}

fn git(root: &Path, arguments: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(arguments)
        .status()
        .unwrap();
    assert!(status.success(), "git {arguments:?}");
}

fn write_files(root: &Path, files: Option<&Value>) {
    let Some(files) = files.and_then(Value::as_object) else {
        return;
    };
    for (path, content) in files {
        let full = root.join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(full, content.as_str().unwrap()).unwrap();
    }
}

fn prepare_workspace(row: &Value, root: &Path) {
    if row["git"] == true {
        git(root, &["init", "-q"]);
        if row.get("committed").is_some() {
            write_files(root, row.get("committed"));
            git(root, &["add", "-A"]);
            git(
                root,
                &[
                    "-c",
                    "user.name=CommandAgent Test",
                    "-c",
                    "user.email=test@example.invalid",
                    "commit",
                    "-q",
                    "-m",
                    "initial",
                ],
            );
        }
    }
    write_files(root, row.get("dirty"));
    write_files(root, row.get("untracked"));
    std::fs::create_dir_all(root.join(".commandagent")).unwrap();
}

#[derive(Debug)]
struct Trace {
    outcome: Option<String>,
    error: Option<String>,
    requests: Vec<Vec<ConversationMessage>>,
    events: Vec<Value>,
    remaining_replies: usize,
}

impl Trace {
    fn requests_with(&self, marker: &str) -> Vec<usize> {
        self.requests
            .iter()
            .enumerate()
            .filter(|(_, messages)| {
                messages
                    .iter()
                    .any(|message| message.content.contains(marker))
            })
            .map(|(index, _)| index + 1)
            .collect()
    }

    fn event_count(&self, name: &str) -> usize {
        self.events
            .iter()
            .filter(|event| event["event"] == name)
            .count()
    }
}

fn run_inner(row: &Value) -> Trace {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    prepare_workspace(row, &root);
    let mut config = config(&root, row);
    if let Some(contract) = row.get("contract") {
        let path = root.join("completion-contract.json");
        std::fs::write(&path, serde_json::to_vec_pretty(contract).unwrap()).unwrap();
        config.completion_contract_path = Some(path);
    }
    let required_paths: Vec<String> = row["required_paths"]
        .as_array()
        .map(|paths| {
            paths
                .iter()
                .map(|path| path.as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default();
    let num_predict = config.num_predict;
    let received_notice =
        (row["abort_on_notice"] == true).then(|| Arc::new(AtomicBool::new(false)));
    let mut client = ScriptedClient {
        replies: Arc::new(Mutex::new(
            replies(row["script"].as_array().unwrap(), num_predict).into(),
        )),
        requests: Arc::new(Mutex::new(Vec::new())),
        abort_on_notice: received_notice.clone(),
        cancel: None,
    };
    let ui = CancelAtModelCall {
        calls: Cell::new(0),
        cancel_at: row["cancel_at_request"]
            .as_u64()
            .map_or(usize::MAX, |value| value as usize),
        received_notice,
    };
    let result = run_session_with_outcome_with_ui(
        &mut client,
        &mut SessionSnapshot::new(),
        PROMPT,
        &required_paths,
        &config,
        &ui,
    );
    let events = std::fs::read_to_string(root.join(".commandagent/events.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect();
    let requests = client.requests.lock().unwrap().clone();
    let remaining_replies = client.replies.lock().unwrap().len();
    let (outcome, error) = match result {
        Ok(outcome) => (Some(format!("{:?}", outcome.stop_reason)), None),
        Err(error) => (None, Some(format!("{error:#}"))),
    };
    Trace {
        outcome,
        error,
        requests,
        events,
        remaining_replies,
    }
}

fn run_child(row: &Value) -> Trace {
    let id = row["id"].as_str().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("trace.json");
    let mut command = Command::new(std::env::current_exe().expect("test binary"));
    command.args(["low_budget_wrap_up::child_row", "--exact", "--nocapture"]);
    command
        .env(CHILD_ID, id)
        .env(CHILD_OUT, &out)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    for (key, value) in row["env"].as_object().unwrap() {
        command.env(key, value.as_str().unwrap());
    }
    let status = command.status().expect("spawn the child test");
    assert!(status.success(), "{id}: the child test failed");
    let summary: Value = serde_json::from_slice(
        &std::fs::read(&out)
            .unwrap_or_else(|error| panic!("{id}: the child wrote no trace: {error}")),
    )
    .unwrap();
    Trace {
        outcome: summary["outcome"].as_str().map(str::to_string),
        error: summary["error"].as_str().map(str::to_string),
        requests: serde_json::from_value(summary["requests"].clone()).unwrap(),
        events: serde_json::from_value(summary["events"].clone()).unwrap(),
        remaining_replies: summary["remaining_replies"].as_u64().unwrap() as usize,
    }
}

fn run(row: &Value) -> Trace {
    if row.get("env").is_some() {
        run_child(row)
    } else {
        run_inner(row)
    }
}

/// The row's own run, executed in a child process with the row's environment.
/// With no handshake variables it does nothing, so a normal test run ignores it.
#[test]
fn child_row() {
    let Ok(id) = std::env::var(CHILD_ID) else {
        return;
    };
    let Ok(out) = std::env::var(CHILD_OUT) else {
        return;
    };
    let trace = run_inner(&row(&id));
    let summary = json!({
        "outcome": trace.outcome,
        "error": trace.error,
        "requests": trace.requests,
        "events": trace.events,
        "remaining_replies": trace.remaining_replies,
    });
    std::fs::write(out, serde_json::to_vec(&summary).unwrap()).unwrap();
}

fn rows() -> Vec<Value> {
    FIXTURE
        .lines()
        .filter(|line| !line.trim().is_empty())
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

/// `--max-iterations` + 3 empty-response recovery iterations, plus the existing
/// completion-contract allowance when the row carries a contract.
fn iteration_limit(row: &Value) -> u64 {
    let base = row["max_iterations"].as_u64().unwrap() + 3;
    let Some(contract) = row.get("contract") else {
        return base;
    };
    let required = contract["required_paths"].as_array().unwrap().len() as u64;
    base + 3 * required.max(1) + 1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NoticeAt {
    request: usize,
    remaining_calls: usize,
}

/// Every occurrence of the fixed Issue #1265 notice, with its 1-based request
/// and the count it states.
fn notices(trace: &Trace) -> Vec<NoticeAt> {
    let mut found = Vec::new();
    for (index, messages) in trace.requests.iter().enumerate() {
        for message in messages {
            if message.role != "user" {
                continue;
            }
            for remaining_calls in [3usize, 2, 1] {
                for _ in 0..message.content.matches(notice(remaining_calls)).count() {
                    found.push(NoticeAt {
                        request: index + 1,
                        remaining_calls,
                    });
                }
            }
        }
    }
    found
}

fn assert_event_shape(row: &Value, trace: &Trace, event: &Value, notice: NoticeAt) {
    let id = row["id"].as_str().unwrap();
    assert_eq!(event["event"], EVENT, "{id}");
    assert_eq!(event["prompt_version"], 1, "{id}");
    assert_eq!(event["iteration"], notice.request as u64, "{id}");
    assert_eq!(event["iteration_limit"], iteration_limit(row), "{id}");
    assert_eq!(
        event["remaining_calls"], notice.remaining_calls as u64,
        "{id}"
    );
    let mut keys = event
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    keys.sort();
    let mut expected = [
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
    expected.sort();
    assert_eq!(keys, expected, "{id}: {event}");
    // The event is written right after the provider turn that dispatched it.
    let index = trace
        .events
        .iter()
        .position(|candidate| candidate == event)
        .unwrap();
    let durations_before = trace.events[..index]
        .iter()
        .filter(|candidate| candidate["event"] == "provider_turn_duration")
        .count();
    assert_eq!(durations_before, notice.request, "{id}");
}

fn check_row(row: &Value) -> Trace {
    let id = row["id"].as_str().unwrap();
    let trace = run(row);
    let expect = &row["expect"];
    if let Some(reason) = expect.get("stop_reason").and_then(Value::as_str) {
        assert_eq!(
            trace.outcome.as_deref(),
            Some(reason),
            "{id}: {:?}",
            trace.error
        );
    } else if expect.get("is_error") == Some(&json!(true)) {
        let error = trace
            .error
            .as_deref()
            .unwrap_or_else(|| panic!("{id}: expected an error, got {:?}", trace.outcome));
        if let Some(marker) = expect.get("error_contains").and_then(Value::as_str) {
            assert!(error.contains(marker), "{id}: {error}");
        }
    } else if let Some(marker) = expect.get("error_contains").and_then(Value::as_str) {
        let error = trace.error.as_deref().unwrap_or_default();
        assert!(error.contains(marker), "{id}: {error}");
    }

    let found = notices(&trace);
    let expected = expect["notices"].as_u64().unwrap() as usize;
    assert_eq!(found.len(), expected, "{id}: {found:?}");
    let events: Vec<&Value> = trace
        .events
        .iter()
        .filter(|event| event["event"] == EVENT)
        .collect();
    assert_eq!(events.len(), expected, "{id}: one event per notice");
    if expected == 1 {
        let notice = found[0];
        assert_eq!(
            notice.request,
            expect["notice_request"].as_u64().unwrap() as usize,
            "{id}"
        );
        assert_eq!(
            notice.remaining_calls,
            expect["remaining_calls"].as_u64().unwrap() as usize,
            "{id}"
        );
        assert_event_shape(row, &trace, events[0], notice);
    }

    if let Some(expected_step1) = expect.get("step1_requests").and_then(Value::as_array) {
        let actual = trace.requests_with(STEP1_MARKER);
        let expected_step1 = expected_step1
            .iter()
            .map(|value| value.as_u64().unwrap() as usize)
            .collect::<Vec<_>>();
        assert_eq!(actual, expected_step1, "{id}: step 1 requests");
        for notice in &found {
            assert!(
                !actual.contains(&notice.request),
                "{id}: step 1 and the notice share request {}",
                notice.request
            );
        }
    } else if expected > 0 {
        assert!(
            trace.requests_with(STEP1_MARKER).is_empty(),
            "{id}: unexpected step 1 nudge"
        );
    }

    if let Some(expected) = expect.get("output_limit_events").and_then(Value::as_u64) {
        assert_eq!(
            trace.event_count("output_limit_feedback"),
            expected as usize,
            "{id}"
        );
    }
    if let Some(expected) = expect.get("budget_closing_notices").and_then(Value::as_u64) {
        let notices = trace
            .events
            .iter()
            .filter(|event| event["event"] == "budget_closing" && event["phase"] == "notice")
            .count();
        assert_eq!(notices, expected as usize, "{id}");
    }
    trace
}

const ROW_IDS: [&str; 23] = [
    "threshold-fires-once-with-edits",
    "bash-only-edit-in-git",
    "late-first-edit-at-remaining-two",
    "late-first-edit-at-remaining-one",
    "zero-edit-silence",
    "reverted-write-in-git-silence",
    "failed-writes-silence",
    "preexisting-dirty-silence",
    "cache-only-silence",
    "limit-three-silence",
    "budget-closing-once-silence",
    "step-1-deferral",
    "honest-missing-environment-after-failed-bash",
    "earlier-step1-nudge",
    "exhaustion-keeps-workspace-progress-nonzero",
    "dangerous-cap-after-notice",
    "required-path-gate-after-notice",
    "compaction-on-notice-turn",
    "output-limit-on-notice-turn",
    "cancel-before-notice-request",
    "interrupt-after-notice-dispatch",
    "contract-silence",
    "non-generic-silence",
];

#[test]
fn every_fixture_row_has_a_test() {
    let mut ids = rows()
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    ids.sort();
    let mut named = ROW_IDS.iter().map(|id| id.to_string()).collect::<Vec<_>>();
    named.sort();
    assert_eq!(ids, named);
}

#[test]
fn every_fixture_scenario_is_named_in_the_readme() {
    for id in ROW_IDS {
        assert!(
            CORPUS_README.contains(&format!("`{id}`")),
            "the corpus README does not name the {id} scenario"
        );
    }
}

#[test]
fn fires_once_at_threshold_with_max_iterations_four() {
    let row = row("threshold-fires-once-with-edits");
    assert_eq!(iteration_limit(&row), 7);
    let trace = check_row(&row);
    assert_eq!(trace.requests.len(), 7);
    let found = notices(&trace);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].request, 5);
    assert_eq!(found[0].remaining_calls, 3);
    assert_eq!(trace.event_count(EVENT), 1);
}

#[test]
fn fires_once_with_bash_only_edit_in_git() {
    let trace = check_row(&row("bash-only-edit-in-git"));
    // The run never used Write/Edit: the live edit came from Bash and the Git
    // snapshot comparison.
    let write_or_edit = trace
        .events
        .iter()
        .filter(|event| {
            event["event"] == "tool_execute"
                && matches!(event["name"].as_str(), Some("Write" | "Edit"))
        })
        .count();
    assert_eq!(write_or_edit, 0);
}

#[test]
fn late_first_edit_fires_at_remaining_two_and_one() {
    for (id, request, remaining) in [
        ("late-first-edit-at-remaining-two", 6, 2),
        ("late-first-edit-at-remaining-one", 7, 1),
    ] {
        let trace = check_row(&row(id));
        let found = notices(&trace);
        assert_eq!(found.len(), 1, "{id}");
        assert_eq!(found[0].request, request, "{id}");
        assert_eq!(found[0].remaining_calls, remaining, "{id}");
    }
}

#[test]
fn silent_without_edits_or_failed_writes() {
    for id in [
        "zero-edit-silence",
        "failed-writes-silence",
        "preexisting-dirty-silence",
        "cache-only-silence",
    ] {
        let trace = check_row(&row(id));
        assert_eq!(notices(&trace).len(), 0, "{id}");
        assert_eq!(trace.event_count(EVENT), 0, "{id}");
    }
}

#[test]
fn silent_when_write_edit_reverted_in_git() {
    let trace = check_row(&row("reverted-write-in-git-silence"));
    assert_eq!(notices(&trace).len(), 0);
    assert_eq!(trace.event_count(EVENT), 0);
}

#[test]
fn silent_when_limit_at_most_three() {
    let trace = check_row(&row("limit-three-silence"));
    assert_eq!(notices(&trace).len(), 0);
    assert_eq!(trace.event_count(EVENT), 0);
}

#[test]
fn honest_missing_environment_final_after_failed_bash_not_deferred() {
    let trace = check_row(&row("honest-missing-environment-after-failed-bash"));
    assert_eq!(trace.outcome.as_deref(), Some("AssistantFinal"));
    // The final was accepted even though the last Bash attempt failed: no
    // #957-style deferral was added.
    assert!(
        trace
            .events
            .iter()
            .any(|event| event["event"] == "tool_execute" && event["status"] == "ok")
    );
}

#[test]
fn exhaustion_keeps_workspace_progress_nonzero() {
    let trace = check_row(&row("exhaustion-keeps-workspace-progress-nonzero"));
    let error = trace
        .error
        .as_deref()
        .expect("a hard budget stop stays non-zero");
    assert!(
        error.starts_with("budget_exhausted:workspace_progress_recorded:"),
        "{error}"
    );
}

#[test]
fn does_not_relax_gates_or_dangerous_cap() {
    let dangerous = check_row(&row("dangerous-cap-after-notice"));
    let error = dangerous.error.as_deref().expect("the cap stops the run");
    assert!(
        error.contains("recoverable tool error repeated: dangerous_command"),
        "{error}"
    );
    let required = check_row(&row("required-path-gate-after-notice"));
    assert!(
        required.outcome.is_none(),
        "the required artifact gate still blocks a normal final"
    );
}

#[test]
fn silent_on_contract_and_non_generic() {
    // The corpus row stops on its first contract repair attempt: the verify
    // command fails on the first write, and the following Bash turn changes no
    // file, so the run ends after two requests. Pin that stop and the error
    // flag first.
    let contract = check_row(&row("contract-silence"));
    assert!(
        contract.outcome.is_none(),
        "the contract run stops on an error, not on a final"
    );
    let error = contract
        .error
        .as_deref()
        .expect("the contract repair stops the run");
    assert!(
        error.contains("completion contract verify repair made no file changes"),
        "{error}"
    );

    // The same contract scope must also stay silent once the run reaches the
    // notice threshold. The fixture's verify command stops the run before that
    // point, and the fixture is outside this issue's scope, so this test
    // derives the same row with the verify command removed: the contract is
    // still present, which is what excludes the notice.
    let mut threshold_row = row("contract-silence");
    threshold_row["contract"]
        .as_object_mut()
        .unwrap()
        .remove("verify_commands");
    let trace = check_row(&threshold_row);
    assert_eq!(notices(&trace).len(), 0);
    assert_eq!(trace.event_count(EVENT), 0);
    assert!(
        trace.outcome.is_none(),
        "the threshold run stops on an error, not on a final"
    );
    let error = trace
        .error
        .as_deref()
        .expect("the derived contract run ends with a budget error");
    assert!(
        error.starts_with("budget_exhausted:workspace_progress_recorded:"),
        "{error}"
    );
    assert_eq!(
        trace.remaining_replies, 0,
        "the threshold run left scripted replies unused"
    );
    assert!(
        trace.requests.len() >= 6,
        "the threshold run made only {} requests",
        trace.requests.len()
    );

    let trace = check_row(&row("non-generic-silence"));
    assert_eq!(notices(&trace).len(), 0);
    assert_eq!(trace.event_count(EVENT), 0);
}

#[test]
fn budget_closing_once_stays_silent() {
    let trace = check_row(&row("budget-closing-once-silence"));
    assert_eq!(notices(&trace).len(), 0);
    assert_eq!(trace.event_count(EVENT), 0);
    let closing_notices = trace
        .events
        .iter()
        .filter(|event| event["event"] == "budget_closing" && event["phase"] == "notice")
        .count();
    assert_eq!(closing_notices, 1);
}

#[test]
fn skips_when_step1_nudge_on_same_turn_and_fires_next_turn() {
    let trace = check_row(&row("step-1-deferral"));
    assert_eq!(trace.requests_with(STEP1_MARKER), vec![8]);
    let found = notices(&trace);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].request, 9);
    assert_eq!(found[0].remaining_calls, 2);
}

#[test]
fn earlier_step1_nudge_does_not_suppress_later_threshold() {
    let trace = check_row(&row("earlier-step1-nudge"));
    assert_eq!(trace.requests_with(STEP1_MARKER), vec![7]);
    let found = notices(&trace);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].request, 8);
    assert_eq!(found[0].remaining_calls, 3);
}

#[test]
fn survives_compaction_on_same_turn() {
    let trace = check_row(&row("compaction-on-notice-turn"));
    let found = notices(&trace);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].request, 5);
    // The notice is in the final message of the request that compaction fed.
    let last = trace.requests[4].last().expect("a final user message");
    assert!(last.content.contains(notice(3)), "{}", last.content);
    // Compaction must be recorded on that turn, not only the notice survive:
    // the one-token budget records one over-budget compaction before every
    // request, so the notice turn carries its own record.
    let notice_index = trace
        .events
        .iter()
        .position(|event| event["event"] == EVENT)
        .expect("the notice event");
    let compactions_before = trace.events[..notice_index]
        .iter()
        .filter(|event| event["event"] == "compaction_over_budget")
        .count();
    assert_eq!(
        compactions_before, found[0].request,
        "every request, including the notice turn, records its compaction"
    );
}

#[test]
fn coexists_with_output_limit_feedback_on_same_turn() {
    let trace = check_row(&row("output-limit-on-notice-turn"));
    let last = trace.requests[4].last().expect("a final user message");
    assert!(last.content.contains(notice(3)), "{}", last.content);
    assert!(
        last.content.contains(OUTPUT_LIMIT_SENTENCE),
        "{}",
        last.content
    );
    assert_eq!(trace.event_count("output_limit_feedback"), 1);
    assert_eq!(trace.event_count(EVENT), 1);
}

#[test]
fn cancel_in_before_model_call_records_nothing() {
    let trace = check_row(&row("cancel-before-notice-request"));
    assert_eq!(trace.requests.len(), 4);
    assert_eq!(trace.event_count(EVENT), 0);
    assert!(
        trace
            .error
            .as_deref()
            .is_some_and(|error| error.contains("interrupted"))
    );
}

#[test]
fn interrupt_after_dispatch_records_once() {
    let trace = check_row(&row("interrupt-after-notice-dispatch"));
    assert_eq!(trace.requests.len(), 5);
    assert_eq!(trace.event_count(EVENT), 1);
    assert!(
        trace
            .error
            .as_deref()
            .is_some_and(|error| error.contains("interrupted"))
    );
}
