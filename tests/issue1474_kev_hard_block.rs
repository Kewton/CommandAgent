//! Issue #1474: a tool call that Kev's guard hard-blocks is counted as a
//! recoverable tool failure, exactly like the other pre-execution refusals.
//!
//! Kev reads `KEV_ENABLED`, `KEV_BASE_URL`, and `KEV_BLOB_DIR` from the
//! process environment. No test mutates this process's environment: every
//! scenario runs in a child copy of this test binary launched with `Command`
//! and its own temporary `HOME`, `KEV_BLOB_DIR`, and loopback mock Kev
//! server. No real provider or real Kev server is contacted.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui;
use commandagent::planner::run_step_plan_with_ui;
use commandagent::planner::step_plan::{PlanStep, StepPlan};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, SessionSnapshot, ToolCall};
use commandagent::tools::registry::ToolSpec;
use commandagent::tui::NOOP_UI;
use serde_json::{Value, json};

const CHILD_ENV: &str = "ISSUE1474_CHILD_SCENARIO";
const CHILD_TEST: &str = "child_scenario";
const RESULT_MARKER: &str = "ISSUE1474_RESULT:";
const FAILING_COMMAND: &str = "printf x >> ran.log; exit 1";
const FAILING_LOOKING_COMMAND: &str = "printf x >> ran.log; echo \"FAILED sentinel\"";
const PROMPT: &str = "Confirm the workspace change.";

// ---------------------------------------------------------------- parent side

struct MockKevServer {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<Vec<String>>>,
}

impl MockKevServer {
    fn spawn(blocked: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock Kev listener");
        let address = listener.local_addr().expect("mock Kev address");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            let mut paths = Vec::new();
            while !thread_stop.load(Ordering::SeqCst) {
                let (mut stream, _) = match listener.accept() {
                    Ok(pair) => pair,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("mock Kev accept: {error}"),
                };
                stream.set_nonblocking(false).expect("blocking connection");
                let Some(request) = read_http_request(&mut stream) else {
                    continue;
                };
                let first_line = request.lines().next().unwrap_or_default();
                let path = first_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_string();
                paths.push(path.clone());
                let body = if path.contains("/v1/kev/guard") {
                    json!({
                        "fallback_used": false,
                        "blocked": blocked,
                        "latency_ms": 1.0,
                        "signal": {
                            "repeat_failure_prob": if blocked { 0.9 } else { 0.1 },
                            "scope_drift_prob": 0.05,
                            "repeat_failure_triggered": blocked,
                            "scope_drift_triggered": false,
                        },
                    })
                    .to_string()
                } else if path.contains("/v1/kev/score_spans") {
                    json!({
                        "fallback_used": false,
                        "latency_ms": 1.0,
                        "spans": [],
                    })
                    .to_string()
                } else if path.contains("/events") {
                    json!({"advisory": null}).to_string()
                } else {
                    json!({"ok": true}).to_string()
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
            paths
        });
        Self {
            address,
            stop,
            handle: Some(handle),
        }
    }

    fn finish(mut self) -> Vec<String> {
        self.stop.store(true, Ordering::SeqCst);
        self.handle
            .take()
            .expect("server handle")
            .join()
            .expect("mock Kev thread")
    }
}

impl Drop for MockKevServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_http_request(stream: &mut TcpStream) -> Option<String> {
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    let mut data = Vec::new();
    let mut buffer = [0_u8; 8192];
    loop {
        let read = stream.read(&mut buffer).ok()?;
        if read == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..read]);
        let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") else {
            if data.len() > 1_048_576 {
                return None;
            }
            continue;
        };
        let head = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        if data.len() >= end + 4 + length {
            return Some(String::from_utf8_lossy(&data).into_owned());
        }
    }
}

struct ChildOutcome {
    stdout: String,
    stderr: String,
}

fn run_child(
    scenario: &str,
    parent: &Path,
    kev_env: &[(&str, &str)],
    timeout: Duration,
) -> ChildOutcome {
    let home = parent.join(format!("home-{scenario}"));
    let blobs = parent.join(format!("blobs-{scenario}"));
    let work = parent.join(format!("work-{scenario}"));
    for path in [&home, &blobs, &work] {
        if path.exists() {
            let base = path.file_name().expect("child dir name").to_string_lossy();
            let mut index = 0usize;
            let displaced = loop {
                let candidate = parent.join(format!(".{base}.previous-{index}"));
                if !candidate.exists() {
                    break candidate;
                }
                index += 1;
            };
            std::fs::rename(path, displaced).expect("rename previous child directory");
        }
        std::fs::create_dir_all(path).unwrap();
    }
    let path_env = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string());

    let mut command = Command::new(std::env::current_exe().expect("test binary"));
    command
        .args(["--exact", CHILD_TEST, "--nocapture", "--test-threads=1"])
        .env_clear()
        .env("HOME", &home)
        .env("PATH", path_env)
        .env("KEV_BLOB_DIR", &blobs)
        .env(CHILD_ENV, scenario)
        .current_dir(&work)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in kev_env {
        command.env(key, value);
    }
    let mut child = command.spawn().expect("spawn child test binary");
    let mut stdout_pipe = child.stdout.take().expect("child stdout");
    let mut stderr_pipe = child.stderr.take().expect("child stderr");
    let stdout_reader = thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout_pipe.read_to_string(&mut text);
        text
    });
    let stderr_reader = thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr_pipe.read_to_string(&mut text);
        text
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll child") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let stdout = stdout_reader.join().unwrap_or_default();
            let stderr = stderr_reader.join().unwrap_or_default();
            panic!("child scenario {scenario} timed out:\n{stdout}\n{stderr}");
        }
        thread::sleep(Duration::from_millis(10));
    };
    let stdout = stdout_reader.join().expect("stdout reader");
    let stderr = stderr_reader.join().expect("stderr reader");
    assert!(
        status.success(),
        "child scenario {scenario} failed:\n{stdout}\n{stderr}"
    );
    ChildOutcome { stdout, stderr }
}

fn child_result(outcome: &ChildOutcome) -> Value {
    let line = outcome
        .stdout
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(RESULT_MARKER))
        .unwrap_or_else(|| {
            panic!(
                "child produced no result line\nstdout:\n{}\nstderr:\n{}",
                outcome.stdout, outcome.stderr
            )
        });
    serde_json::from_str(line).expect("child result JSON")
}

fn kev_env(server: &MockKevServer) -> Vec<(String, String)> {
    vec![
        ("KEV_ENABLED".to_string(), "1".to_string()),
        (
            "KEV_BASE_URL".to_string(),
            format!("http://{}", server.address),
        ),
    ]
}

fn env_refs(env: &[(String, String)]) -> Vec<(&str, &str)> {
    env.iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect()
}

#[test]
fn hard_block_skips_the_blocked_command_after_a_soft_nudge() {
    let parent = tempfile::tempdir().unwrap();
    let server = MockKevServer::spawn(true);
    let env = kev_env(&server);
    let outcome = run_child(
        "hard_block_skips",
        parent.path(),
        &env_refs(&env),
        Duration::from_secs(30),
    );
    let result = child_result(&outcome);
    let server_paths = server.finish();
    let guard_calls = server_paths
        .iter()
        .filter(|path| path.contains("/v1/kev/guard"))
        .count();

    assert_eq!(
        result["ran_log"], "xx",
        "hard block executed the command: {result}"
    );
    assert_eq!(result["blocked_messages"], 1, "{result}");
    assert_eq!(
        result["outcome"]["stop_reason"], "AssistantFinal",
        "{result}"
    );
    assert_eq!(result["outcome"]["final_text"], "done", "{result}");
    let events = result["events"].as_array().expect("events array");
    let soft: Vec<&Value> = events
        .iter()
        .filter(|event| event["event"] == "kev_guard_soft_nudge")
        .collect();
    let hard: Vec<&Value> = events
        .iter()
        .filter(|event| event["event"] == "kev_guard_hard_block")
        .collect();
    assert_eq!(soft.len(), 1, "{events:?}");
    assert_eq!(soft[0]["strike"], 1, "{events:?}");
    assert_eq!(hard.len(), 1, "{events:?}");
    assert_eq!(hard[0]["strike"], 2, "{events:?}");
    assert!(
        guard_calls >= 2,
        "the loop queried the Kev guard only {guard_calls} times"
    );
}

#[test]
fn hard_block_counts_as_an_open_failure_for_the_repeated_read_hint() {
    let parent = tempfile::tempdir().unwrap();
    let server = MockKevServer::spawn(true);
    let env = kev_env(&server);
    let outcome = run_child(
        "hard_block_post_write",
        parent.path(),
        &env_refs(&env),
        Duration::from_secs(30),
    );
    let result = child_result(&outcome);
    let server_paths = server.finish();
    let guard_calls = server_paths
        .iter()
        .filter(|path| path.contains("/v1/kev/guard"))
        .count();

    assert_eq!(
        result["ran_log"], "xx",
        "hard block executed the command: {result}"
    );
    assert_eq!(result["blocked_messages"], 1, "{result}");
    assert_eq!(
        result["outcome"]["stop_reason"], "AssistantFinal",
        "{result}"
    );
    assert_eq!(result["outcome"]["final_text"], "done", "{result}");
    let events = result["events"].as_array().expect("events array");
    assert!(
        events.iter().all(|event| !(event["event"] == "loop_stop"
            && event["reason"] == "post_write_read_confirmation_completed")),
        "the read after the hard block completed the run: {events:?}"
    );
    let requests = result["requests"].to_string();
    let hint = "Finish with a final answer if all work is done, otherwise go on.";
    assert_eq!(
        requests.matches(hint).count(),
        0,
        "a repeated-read hint was given while the hard block is an open failure: {result}"
    );
    assert!(
        events
            .iter()
            .any(|event| event["event"] == "kev_guard_hard_block"),
        "{events:?}"
    );
    assert!(
        guard_calls >= 2,
        "the loop queried the Kev guard only {guard_calls} times"
    );
}

#[test]
fn hard_block_does_not_complete_an_unexecuted_plan_step() {
    let parent = tempfile::tempdir().unwrap();
    let server = MockKevServer::spawn(true);
    let env = kev_env(&server);
    let outcome = run_child(
        "hard_block_plan_step",
        parent.path(),
        &env_refs(&env),
        Duration::from_secs(30),
    );
    let result = child_result(&outcome);
    server.finish();

    let events = result["events"].as_array().expect("events array");
    let executed_bash = events
        .iter()
        .filter(|event| event["event"] == "tool_execute" && event["name"] == "Bash")
        .count();
    assert_eq!(
        executed_bash, 2,
        "hard block executed the command: {result}"
    );
    assert!(
        events.iter().all(|event| !(event["event"] == "loop_stop"
            && event["reason"] == "step_tool_observation_completed")),
        "the plan step completed after the blocked call: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| event["event"] == "kev_guard_hard_block"),
        "{events:?}"
    );
    assert!(
        result["client_calls"].as_u64().unwrap_or_default() >= 2,
        "the loop stopped before asking the model for another turn: {result}"
    );
}

#[test]
fn disabled_and_non_blocking_kev_leave_requests_and_events_unchanged() {
    let parent = tempfile::tempdir().unwrap();

    let disabled_server = MockKevServer::spawn(false);
    let disabled_env: Vec<(String, String)> = vec![];
    let disabled_outcome = run_child(
        "no_block_baseline",
        parent.path(),
        &env_refs(&disabled_env),
        Duration::from_secs(30),
    );
    let disabled = child_result(&disabled_outcome);
    let disabled_paths = disabled_server.finish();
    assert!(
        disabled_paths.is_empty(),
        "disabled Kev contacted the server: {disabled_paths:?}"
    );

    let allowed_server = MockKevServer::spawn(false);
    let allowed_env = kev_env(&allowed_server);
    let allowed_outcome = run_child(
        "no_block_baseline",
        parent.path(),
        &env_refs(&allowed_env),
        Duration::from_secs(30),
    );
    let allowed = child_result(&allowed_outcome);
    let allowed_paths = allowed_server.finish();
    let guard_calls = allowed_paths
        .iter()
        .filter(|path| path.contains("/v1/kev/guard"))
        .count();

    assert_eq!(disabled["ran_log"], "ab", "{disabled}");
    assert_eq!(allowed["ran_log"], "ab", "{allowed}");
    assert!(
        guard_calls >= 1,
        "the non-blocking Kev run never queried the guard: {allowed_paths:?}"
    );
    for result in [&disabled, &allowed] {
        let events = result["events"].as_array().expect("events array");
        assert!(
            events
                .iter()
                .all(|event| event["event"] != "kev_guard_hard_block"
                    && event["event"] != "kev_guard_soft_nudge"),
            "{events:?}"
        );
    }
    assert_eq!(
        disabled["requests"], allowed["requests"],
        "requests changed when Kev was enabled without blocking"
    );
    assert_eq!(
        disabled["events"], allowed["events"],
        "events changed when Kev was enabled without blocking"
    );
}

#[test]
fn estimated_token_counts_are_normalized_without_dropping_other_fields() {
    let baseline = json!({
        "estimated_prompt_tokens_sent": 583,
        "estimated_stable_prefix_chars": 0,
        "prompt_messages": 3,
    });
    let different_token_counts = json!({
        "estimated_prompt_tokens_sent": 584,
        "estimated_stable_prefix_chars": 640,
        "prompt_messages": 3,
    });
    assert_eq!(
        normalize_value(&baseline),
        normalize_value(&different_token_counts)
    );

    let missing_key = json!({
        "estimated_prompt_tokens_sent": 583,
        "prompt_messages": 3,
    });
    assert_ne!(normalize_value(&baseline), normalize_value(&missing_key));

    let different_neighbor = json!({
        "estimated_prompt_tokens_sent": 583,
        "estimated_stable_prefix_chars": 0,
        "prompt_messages": 4,
    });
    assert_ne!(
        normalize_value(&baseline),
        normalize_value(&different_neighbor)
    );

    let non_number = json!({
        "estimated_prompt_tokens_sent": "583",
        "estimated_stable_prefix_chars": 0,
        "prompt_messages": 3,
    });
    let other_non_number = json!({
        "estimated_prompt_tokens_sent": "584",
        "estimated_stable_prefix_chars": 0,
        "prompt_messages": 3,
    });
    assert_ne!(
        normalize_value(&non_number),
        normalize_value(&other_non_number)
    );
}

// ---------------------------------------------------------------- child side

#[derive(Clone)]
struct ScriptedClient {
    replies: Arc<Mutex<VecDeque<anyhow::Result<AssistantReply>>>>,
    requests: Arc<Mutex<Vec<Vec<ConversationMessage>>>>,
    calls: Arc<AtomicUsize>,
}

impl ScriptedClient {
    fn new(replies: Vec<anyhow::Result<AssistantReply>>) -> Self {
        Self {
            replies: Arc::new(Mutex::new(replies.into_iter().collect())),
            requests: Arc::new(Mutex::new(Vec::new())),
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn requests(&self) -> Vec<Vec<ConversationMessage>> {
        self.requests.lock().unwrap().clone()
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl ChatClient for ScriptedClient {
    fn label(&self) -> &str {
        "issue1474-scripted"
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
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().unwrap().push(messages.to_vec());
        let mut replies = self.replies.lock().unwrap();
        replies
            .pop_front()
            .unwrap_or_else(|| anyhow::bail!("scripted client exhausted"))
    }
}

fn tool_reply(name: &str, arguments: Value) -> anyhow::Result<AssistantReply> {
    Ok(AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new(name, arguments)],
        prompt_tokens: None,
        completion_tokens: None,
    })
}

fn bash_reply(command: &str) -> anyhow::Result<AssistantReply> {
    tool_reply("Bash", json!({"command": command}))
}

fn text_reply(text: &str) -> anyhow::Result<AssistantReply> {
    Ok(AssistantReply::text(text))
}

fn write_reply(path: &str, content: &str) -> anyhow::Result<AssistantReply> {
    tool_reply("Write", json!({"path": path, "content": content}))
}

fn read_reply(path: &str) -> anyhow::Result<AssistantReply> {
    tool_reply("Read", json!({"path": path}))
}

fn config_for(root: &Path) -> Config {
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
        max_iterations: 20,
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

fn read_events(root: &Path) -> Vec<Value> {
    std::fs::read_to_string(root.join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).expect("event JSON"))
        .collect()
}

fn ran_log(root: &Path) -> String {
    std::fs::read_to_string(root.join("ran.log")).unwrap_or_default()
}

fn blocked_message_count(session: &SessionSnapshot) -> usize {
    session
        .messages
        .iter()
        .filter(|message| {
            message.role == "tool" && message.content.contains("[System-1 Guard BLOCKED")
        })
        .count()
}

fn normalize_timing_text(text: &str) -> String {
    text.lines()
        .map(|line| {
            if let Some((prefix, _)) = line.split_once("elapsed_ms:") {
                format!("{prefix}elapsed_ms: <time>")
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn normalize_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, _)| {
                    !matches!(
                        key.as_str(),
                        "elapsed_ms"
                            | "duration_ms"
                            | "latency_ms"
                            | "server_latency_ms"
                            | "client_latency_ms"
                    )
                })
                .map(|(key, value)| {
                    let normalized = if matches!(
                        key.as_str(),
                        "estimated_prompt_tokens_sent" | "estimated_stable_prefix_chars"
                    ) && value.is_number()
                    {
                        Value::String("<N>".to_string())
                    } else {
                        normalize_value(value)
                    };
                    (key.clone(), normalized)
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(normalize_value).collect()),
        Value::String(text) => Value::String(normalize_timing_text(text)),
        other => other.clone(),
    }
}

fn canonical_requests(client: &ScriptedClient) -> Value {
    Value::Array(
        client
            .requests()
            .into_iter()
            .map(|messages| {
                Value::Array(
                    messages
                        .iter()
                        .map(|message| {
                            let mut entry = json!({
                                "role": message.role,
                                "content": normalize_timing_text(&message.content),
                            });
                            if let Some(name) = &message.name {
                                entry["name"] = json!(name);
                            }
                            if !message.tool_calls.is_empty() {
                                entry["tool_calls"] = Value::Array(
                                    message
                                        .tool_calls
                                        .iter()
                                        .map(|call| {
                                            json!({"name": call.name, "arguments": call.arguments})
                                        })
                                        .collect(),
                                );
                            }
                            entry
                        })
                        .collect(),
                )
            })
            .collect(),
    )
}

fn result_json(
    root: &Path,
    outcome: Value,
    session: &SessionSnapshot,
    client: &ScriptedClient,
) -> Value {
    json!({
        "outcome": outcome,
        "events": read_events(root)
            .iter()
            .map(normalize_value)
            .collect::<Vec<_>>(),
        "ran_log": ran_log(root),
        "blocked_messages": blocked_message_count(session),
        "client_calls": client.calls(),
        "requests": canonical_requests(client),
    })
}

fn run_minimal(
    replies: Vec<anyhow::Result<AssistantReply>>,
    root: &Path,
) -> (Value, SessionSnapshot, ScriptedClient) {
    let mut client = ScriptedClient::new(replies);
    let mut session = SessionSnapshot::new();
    let config = config_for(root);
    let result =
        run_session_with_outcome_with_ui(&mut client, &mut session, PROMPT, &[], &config, &NOOP_UI);
    let outcome = match result {
        Ok(outcome) => json!({
            "ok": true,
            "final_text": outcome.final_text,
            "stop_reason": format!("{:?}", outcome.stop_reason),
            "iterations": outcome.iterations,
            "tool_calls": outcome.tool_calls,
        }),
        Err(error) => json!({"ok": false, "error": format!("{error:#}")}),
    };
    (outcome, session, client)
}

#[test]
fn child_scenario() {
    let Some(scenario) = std::env::var_os(CHILD_ENV) else {
        return;
    };
    let scenario = scenario.into_string().expect("scenario name");
    let root = std::env::current_dir()
        .expect("child workspace")
        .canonicalize()
        .expect("canonical workspace");
    let result = match scenario.as_str() {
        "hard_block_skips" => {
            let replies = vec![
                bash_reply(FAILING_COMMAND),
                bash_reply(FAILING_COMMAND),
                bash_reply(FAILING_COMMAND),
                text_reply("done"),
            ];
            let (outcome, session, client) = run_minimal(replies, &root);
            result_json(&root, outcome, &session, &client)
        }
        "hard_block_post_write" => {
            let replies = vec![
                write_reply("a.txt", "seed\n"),
                bash_reply(FAILING_LOOKING_COMMAND),
                bash_reply(FAILING_LOOKING_COMMAND),
                bash_reply(FAILING_LOOKING_COMMAND),
                read_reply("a.txt"),
                read_reply("a.txt"),
                text_reply("done"),
            ];
            let (outcome, session, client) = run_minimal(replies, &root);
            result_json(&root, outcome, &session, &client)
        }
        "hard_block_plan_step" => {
            let mut client = ScriptedClient::new(vec![
                Ok(AssistantReply {
                    content: String::new(),
                    tool_calls: vec![
                        ToolCall::new("Bash", json!({"command": "cat missing.txt"})),
                        ToolCall::new("Bash", json!({"command": "cat missing.txt"})),
                        ToolCall::new("Bash", json!({"command": "cat missing.txt"})),
                    ],
                    prompt_tokens: None,
                    completion_tokens: None,
                }),
                text_reply("done"),
                text_reply("done"),
                text_reply("done"),
            ]);
            let plan = StepPlan {
                goal: "Inspect the workspace.".to_string(),
                steps: vec![PlanStep {
                    id: "inspect-step".to_string(),
                    kind: "inspect".to_string(),
                    expected_result: "pass".to_string(),
                    instruction: "Inspect the workspace.".to_string(),
                    expected_paths: Vec::new(),
                    verify: Vec::new(),
                }],
            };
            let config = config_for(&root);
            let result = run_step_plan_with_ui(&mut client, &plan, &config, &NOOP_UI);
            let outcome = match result {
                Ok(summary) => json!({"ok": true, "summary": summary}),
                Err(error) => json!({"ok": false, "error": format!("{error:#}")}),
            };
            let session = SessionSnapshot::new();
            result_json(&root, outcome, &session, &client)
        }
        "no_block_baseline" => {
            let replies = vec![
                bash_reply("printf a >> ran.log; exit 1"),
                bash_reply("printf b >> ran.log; exit 1"),
                text_reply("done"),
            ];
            let (outcome, session, client) = run_minimal(replies, &root);
            result_json(&root, outcome, &session, &client)
        }
        other => panic!("unknown scenario {other}"),
    };
    println!(
        "\n{RESULT_MARKER}{}",
        serde_json::to_string(&result).expect("result JSON")
    );
}
