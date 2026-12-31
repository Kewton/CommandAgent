//! Issue #958: the reasoning count of an OpenAI-compatible Chat Completions
//! response, and the one fixed recovery sentence after a reply that hit the
//! output limit, through the public minimal loop.
//!
//! Every scenario is a row of the synthetic corpus fixture
//! `tests/corpus/apps/output-limit-feedback/fixtures/events.jsonl`. A loopback
//! stand-in without credentials serves the row's scripted response bodies to
//! the real `openai-compatible` client, so each turn goes through the Chat
//! Completions parser, the client, `provider_call`, and the loop; no case
//! reaches a real provider.
//!
//! Each row's `base` was recorded from the base commit c84aaa82 before this
//! change: the outcome, the number of requests, a digest of every request
//! body, the event-name sequence, and a digest of every normalized event.
//! With the sentence removed from the requests that carry it, and with the
//! new event and the newly reported `provider_reasoning_tokens` removed from
//! the events, every run must reproduce its base exactly. The `expect`
//! entries come from the rules in the Issue body.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::thread::JoinHandle;
use std::time::Duration;

use commandagent::config::Config;
use commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui;
use commandagent::provider_cli;
use commandagent::state::SessionSnapshot;
use commandagent::tui::NOOP_UI;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const FIXTURE: &str = include_str!("corpus/apps/output-limit-feedback/fixtures/events.jsonl");
const MODEL: &str = "compatible-model-958";
const EVENT: &str = "output_limit_feedback";
const REASONING_FIELD: &str = "provider_reasoning_tokens";
/// Issue #1104: the finish reason the provider itself reported, additive on
/// `provider_turn_duration` beside the synthesized `finish_reason`.
const PROVIDER_FINISH_REASON_FIELD: &str = "provider_finish_reason";
/// Issue #1104: the provider's own native finish reason; no fake here sends one.
const PROVIDER_NATIVE_FINISH_REASON_FIELD: &str = "provider_native_finish_reason";

/// Event numbers the digest does not compare: wall-clock values and the
/// prompt-size estimates, which count the system prompt that names the
/// temporary root or depend on requests made earlier in the same binary.
const NORMALIZED_NUMBER_FIELDS: [&str; 2] = [
    "estimated_prompt_tokens_sent",
    "estimated_stable_prefix_chars",
];

/// The fixed sentence (prompt version 3) for a kind and an output limit that
/// the reply reached.
fn sentence(kind: &str, num_predict: u64) -> String {
    match kind {
        "no_tool_call_at_output_limit" => format!(
            "Your previous response reached the output limit ({num_predict} tokens) before any tool call arrived, so it is not a final answer. Keep your reasoning short. Make the next tool call now, with one small part of the work. Give a short final report only if all requested work is already done."
        ),
        "tool_arguments_truncated_at_output_limit" => format!(
            "Your previous response reached the output limit ({num_predict} tokens) and its tool call arguments were cut off. Keep your reasoning short. Make one smaller tool call now, and do the rest over several turns."
        ),
        other => panic!("unknown kind {other}"),
    }
}

/// The row's sentence of `kind`. The no-tool sentence names the row's required
/// paths: in every row they are still missing at the cut-off reply.
fn row_sentence(row: &Value, kind: &str) -> String {
    let base = sentence(kind, row["num_predict"].as_u64().unwrap());
    let missing: Vec<&str> = row["required_paths"]
        .as_array()
        .unwrap()
        .iter()
        .map(|path| path.as_str().unwrap())
        .collect();
    if missing.is_empty() || kind != "no_tool_call_at_output_limit" {
        return base;
    }
    let named = format!(
        "not a final answer. Required files still missing: {}.",
        missing.join(", ")
    );
    base.replacen("not a final answer.", &named, 1)
}

fn rows() -> Vec<Value> {
    FIXTURE
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn row(id: &str) -> Value {
    rows()
        .into_iter()
        .find(|row| row["id"] == id)
        .unwrap_or_else(|| panic!("missing row {id}"))
}

/// One scripted Chat Completions body. `content` is the reply text,
/// `function` (when present) the raw function object of one tool call,
/// `completion` the reported completion count, and `reasoning` (when
/// present) the raw `completion_tokens_details.reasoning_tokens` value.
fn response_body(step: &Value) -> String {
    let mut message = json!({"content": step["content"].as_str().unwrap_or_default()});
    if let Some(function) = step.get("function") {
        message["tool_calls"] =
            json!([{"id": "call-958", "type": "function", "function": function}]);
    }
    let mut usage = json!({
        // Above any request's size estimate, so the process-wide
        // context-truncation counter never fires.
        "prompt_tokens": 20_000,
        "completion_tokens": step["completion"],
    });
    if let Some(reasoning) = step.get("reasoning") {
        usage["completion_tokens_details"] = json!({"reasoning_tokens": reasoning});
    }
    json!({
        "id": "chatcmpl-958",
        "object": "chat.completion",
        "model": MODEL,
        "created": 1_790_000_000,
        "choices": [{"index": 0, "message": message,
            "finish_reason": step["finish_reason"].as_str().unwrap_or("stop")}],
        "usage": usage,
    })
    .to_string()
}

fn read_request(stream: &mut TcpStream) -> Vec<u8> {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("read timeout");
    let mut data = Vec::new();
    let mut buffer = [0_u8; 8192];
    loop {
        let read = stream.read(&mut buffer).expect("request");
        assert!(read > 0, "client closed before sending the request");
        data.extend_from_slice(&buffer[..read]);
        let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        if data.len() >= end + 4 + length {
            return data[end + 4..end + 4 + length].to_vec();
        }
    }
}

struct Server {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: JoinHandle<Vec<Vec<u8>>>,
}

impl Server {
    /// Serves `bodies` in order, one per connection, and records every
    /// request body it receives, including any beyond the scripted ones. A
    /// body's file, if any, is written before the body is sent.
    fn spawn(bodies: Vec<(u64, Option<PathBuf>, String)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        listener.set_nonblocking(true).expect("nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let mut bodies = bodies.into_iter();
            let mut requests = Vec::new();
            while !thread_stop.load(Ordering::SeqCst) {
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("accept: {error}"),
                };
                stream.set_nonblocking(false).expect("blocking stream");
                requests.push(read_request(&mut stream));
                let (status, body) = match bodies.next() {
                    Some((delay_ms, creates, body)) => {
                        std::thread::sleep(Duration::from_millis(delay_ms));
                        if let Some(path) = creates {
                            std::fs::write(path, "created\n").expect("created file");
                        }
                        ("200 OK", body)
                    }
                    None => (
                        "400 Bad Request",
                        r#"{"error":"script exhausted"}"#.to_string(),
                    ),
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .ok();
                stream.flush().ok();
            }
            requests
        });
        Self {
            address,
            stop,
            handle,
        }
    }

    fn finish(self) -> Vec<Vec<u8>> {
        self.stop.store(true, Ordering::SeqCst);
        self.handle.join().expect("server thread")
    }
}

fn config_for(address: SocketAddr, root: &Path, row: &Value) -> Config {
    let num_predict = row["num_predict"].as_u64().unwrap().to_string();
    let max_iterations = row["max_iterations"].as_u64().unwrap_or(6).to_string();
    let parsed = provider_cli::parse_from([
        "commandagent",
        "--cwd",
        &root.to_string_lossy(),
        "--state-dir",
        &root.join("state").to_string_lossy(),
        "--model",
        MODEL,
        "--provider",
        "openai-compatible",
        "--base-url",
        &format!("http://{address}/v1"),
        "--chat-timeout-secs",
        "30",
        "--yes",
        "--num-predict",
        &num_predict,
        "--max-iterations",
        &max_iterations,
    ])
    .expect("arguments");
    let mut config = Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options)
        .expect("config");
    if let Some(secs) = row["step_wall_clock_cap_secs"].as_u64() {
        config.field_sources.step_wall_clock_cap.cap = Duration::from_secs(secs);
        config.field_sources.step_wall_clock_cap.source = "flag".to_string();
    }
    config.eval_events_path = Some(root.join("events.jsonl"));
    config
}

struct Trace {
    root: PathBuf,
    address: SocketAddr,
    _dir: tempfile::TempDir,
    outcome: Value,
    requests: Vec<Value>,
    events: Vec<Value>,
}

/// Issue #957's opt-in switch, read by the loop on every run.
const CLOSING_ENV: &str = "COMMANDAGENT_BUDGET_CLOSING";
/// The opening sentence of the #957 closing notice.
const NOTICE_MARKER: &str = "残りの呼出しは現在の回を含めて3回です。";

/// Every run reads [`CLOSING_ENV`] under this lock; only a run that sets it
/// holds it for writing, so no other run in this binary sees the setting.
static ENV_LOCK: RwLock<()> = RwLock::new(());

fn run(row: &Value) -> Trace {
    let _env = ENV_LOCK.read().unwrap_or_else(PoisonError::into_inner);
    run_unlocked(row)
}

/// A run with [`CLOSING_ENV`] set to `setting` for its duration.
fn run_with_closing(row: &Value, setting: &str) -> Trace {
    let _env = ENV_LOCK.write().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: every run in this test binary holds `ENV_LOCK` (this one for
    // writing), and nothing else in it reads the environment.
    unsafe { std::env::set_var(CLOSING_ENV, setting) };
    let trace = run_unlocked(row);
    // SAFETY: as above.
    unsafe { std::env::remove_var(CLOSING_ENV) };
    trace
}

fn run_unlocked(row: &Value) -> Trace {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    std::fs::write(root.join("seed.md"), "seed notes\n").unwrap();
    let bodies = row["script"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| {
            (
                step["delay_ms"].as_u64().unwrap_or(0),
                step["creates"].as_str().map(|name| root.join(name)),
                response_body(step),
            )
        })
        .collect();
    let server = Server::spawn(bodies);
    let address = server.address;
    let mut config = config_for(address, &root, row);
    if let Some(contract) = row.get("contract") {
        let path = root.join("completion-contract.json");
        std::fs::write(&path, serde_json::to_vec(contract).unwrap()).unwrap();
        config.completion_contract_path = Some(path);
    }
    let mut client = commandagent::providers::client_from_config(&config, false).expect("client");
    let required: Vec<String> = row["required_paths"]
        .as_array()
        .map(|paths| {
            paths
                .iter()
                .map(|path| path.as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default();
    let result = run_session_with_outcome_with_ui(
        client.as_mut(),
        &mut SessionSnapshot::new(),
        row["prompt"].as_str().unwrap(),
        &required,
        &config,
        &NOOP_UI,
    );
    let requests = server
        .finish()
        .iter()
        .map(|body| serde_json::from_slice(body).expect("request JSON"))
        .collect();
    let events = std::fs::read_to_string(root.join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect();
    let mut trace = Trace {
        root,
        address,
        _dir: dir,
        outcome: Value::Null,
        requests,
        events,
    };
    trace.outcome = match result {
        Ok(outcome) => json!({
            "stop_reason": format!("{:?}", outcome.stop_reason),
            "iterations": outcome.iterations,
        }),
        Err(error) => json!({"error": trace.normalize(&format!("{error:#}"))}),
    };
    trace
}

fn digest(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl Trace {
    fn normalize(&self, text: &str) -> String {
        let mut text = text.to_string();
        if let Ok(canonical) = self.root.canonicalize() {
            text = text.replace(&canonical.display().to_string(), "<ROOT>");
        }
        text = text.replace(&self.root.display().to_string(), "<ROOT>");
        text = text.replace(&self.address.to_string(), "<ADDR>");
        for (pattern, replacement) in [
            (r"elapsed_ms: [0-9]+", "elapsed_ms: <N>"),
            (r"total_duration_ms=[0-9]+", "total_duration_ms=<N>"),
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

    fn normalize_value(&self, value: &Value) -> Value {
        match value {
            Value::Object(object) => Value::Object(
                object
                    .iter()
                    .map(|(key, value)| {
                        let wall_clock = key.ends_with("_ms") || key.ends_with("_epoch_ms");
                        let value = if value.is_number()
                            && (wall_clock || NORMALIZED_NUMBER_FIELDS.contains(&key.as_str()))
                        {
                            json!("<N>")
                        } else {
                            self.normalize_value(value)
                        };
                        (key.clone(), value)
                    })
                    .collect(),
            ),
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|item| self.normalize_value(item))
                    .collect(),
            ),
            Value::String(text) => Value::String(self.normalize(text)),
            other => other.clone(),
        }
    }

    /// The request bodies with the sentence taken back out: from the end of
    /// the last message's text, or the whole message when it was the
    /// sentence alone.
    fn requests_without_sentence(&self, row: &Value) -> Vec<Value> {
        let sentences = [
            row_sentence(row, "no_tool_call_at_output_limit"),
            row_sentence(row, "tool_arguments_truncated_at_output_limit"),
        ];
        self.requests
            .iter()
            .map(|request| {
                let mut request = request.clone();
                let messages = request["messages"].as_array_mut().unwrap();
                let last = messages.last().unwrap()["content"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                for sentence in &sentences {
                    if last == *sentence {
                        messages.pop();
                    } else if let Some(kept) = last.strip_suffix(&format!("\n\n{sentence}")) {
                        let at = messages.len() - 1;
                        messages[at]["content"] = json!(kept);
                    }
                }
                request
            })
            .collect()
    }

    /// The events without the new event and with the newly reported
    /// reasoning count and provider finish reason left out of
    /// `provider_turn_duration`.
    fn events_as_at_base(&self) -> Vec<Value> {
        self.events
            .iter()
            .filter(|event| event["event"] != EVENT)
            .map(|event| {
                let mut event = event.clone();
                if event["event"] == "provider_turn_duration" {
                    let object = event.as_object_mut().unwrap();
                    object.remove(REASONING_FIELD);
                    // Issue #1104: the provider-reported finish reason, additive and only when
                    // reported; the synthesized `finish_reason` is untouched.
                    object.remove(PROVIDER_FINISH_REASON_FIELD);
                    object.remove(PROVIDER_NATIVE_FINISH_REASON_FIELD);
                    // Issue #1658: additive, only for a cut-off reply.
                    object.remove("reply_cut_off");
                }
                if event["event"] == "loop_stop" {
                    let object = event.as_object_mut().unwrap();
                    object.remove("max_length_no_tool_call_session_count");
                    object.remove("max_length_no_tool_call_session_limit");
                }
                event
            })
            .collect()
    }

    /// The view of this run the base commit recorded.
    fn base_view(&self, row: &Value) -> Value {
        let requests: Vec<String> = self
            .requests_without_sentence(row)
            .iter()
            .map(|request| digest(&self.normalize(&request.to_string())))
            .collect();
        let events = self.events_as_at_base();
        let names: Vec<&str> = events
            .iter()
            .map(|event| event["event"].as_str().unwrap_or_default())
            .collect();
        let lines: Vec<String> = events
            .iter()
            .map(|event| self.normalize_value(event).to_string())
            .collect();
        json!({
            "outcome": self.outcome,
            "calls": self.requests.len(),
            "request_digests": requests,
            "event_names": names,
            "event_digest": digest(&lines.join("\n")),
        })
    }

    fn feedback_events(&self) -> Vec<Value> {
        self.events
            .iter()
            .filter(|event| event["event"] == EVENT)
            .cloned()
            .collect()
    }

    fn sentence_count(&self, index: usize, sentence: &str) -> usize {
        self.requests[index]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|message| {
                message["content"]
                    .as_str()
                    .unwrap_or_default()
                    .matches(sentence)
                    .count()
            })
            .sum()
    }
}

/// The reasoning value a scripted step reports, under the #928 rule.
fn kept_reasoning(step: &Value) -> Option<u64> {
    let reasoning = step.get("reasoning")?.as_u64()?;
    let completion = step["completion"].as_u64();
    match completion {
        Some(total) if reasoning > total => None,
        _ => Some(reasoning),
    }
}

/// Issue #1104: the first way one turn's provider finish reason is not what its
/// scripted step reported, or `None` when it is. A parsed step reports the
/// string `"stop"`; a step that fails to parse (`step` is `None`) reports
/// nothing, so the field is **absent**, never `null` or another type. No fake
/// here sends a native finish reason. Pure, so a test pins each failure.
fn provider_finish_reason_problem(step: Option<&Value>, turn: &Value) -> Option<String> {
    match step {
        Some(_) => {
            if turn.get(PROVIDER_FINISH_REASON_FIELD) != Some(&json!("stop")) {
                return Some(format!(
                    "a parsed reply must report the string \"stop\": {turn}"
                ));
            }
        }
        None => {
            if turn.get(PROVIDER_FINISH_REASON_FIELD).is_some() {
                return Some(format!(
                    "an unparsed reply must leave the field absent, never null or another type: {turn}"
                ));
            }
        }
    }
    if turn.get(PROVIDER_NATIVE_FINISH_REASON_FIELD).is_some() {
        return Some(format!("a fake sent no native finish reason: {turn}"));
    }
    None
}

/// Runs one row and checks it against its recorded base and its
/// expectations.
fn check(id: &str) {
    let row = row(id);
    let trace = run(&row);
    // Issue #1104: the per-turn provider finish reason is checked before the base
    // comparison, so a `null` or another type on an unreported turn cannot hide
    // behind the removal `base_view` performs.
    let turns: Vec<&Value> = trace
        .events
        .iter()
        .filter(|event| event["event"] == "provider_turn_duration")
        .collect();
    let script = row["script"].as_array().unwrap();
    for (index, turn) in turns.iter().enumerate() {
        let step = script.get(index).filter(|step| step["fails"] != true);
        if let Some(problem) = provider_finish_reason_problem(step, turn) {
            panic!("{id}: turn {index} {problem}");
        }
    }
    let view = trace.base_view(&row);
    if view != row["base"] {
        println!("observed {id}: {view}");
    }
    assert_eq!(
        view, row["base"],
        "{id}: the run differs from its base apart from the sentence, the new event, and the reasoning count"
    );

    // Requests: the sentence appears exactly where expected, once.
    let expected = row["expect"]["feedback"].as_array().unwrap();
    for index in 0..trace.requests.len() {
        let wanted = expected
            .iter()
            .find(|entry| entry["request"].as_u64() == Some(index as u64));
        for kind in [
            "no_tool_call_at_output_limit",
            "tool_arguments_truncated_at_output_limit",
        ] {
            let count = trace.sentence_count(index, &row_sentence(&row, kind));
            let want = usize::from(wanted.is_some_and(|entry| entry["kind"] == kind));
            assert_eq!(count, want, "{id}: request {index} sentence {kind}");
        }
        if let Some(wanted) = wanted {
            let messages = trace.requests[index]["messages"].as_array().unwrap();
            let last = messages.last().unwrap()["content"].as_str().unwrap();
            let kind = wanted["kind"].as_str().unwrap();
            assert!(last.ends_with(&row_sentence(&row, kind)));
        }
    }
    // The request the loop sends after switching to XML fallback carries no
    // native tool schemas, and the requests before it do.
    if let Some(index) = row["expect"]["xml_fallback_request"].as_u64() {
        let index = index as usize;
        for (at, request) in trace.requests.iter().enumerate() {
            assert_eq!(
                request.get("tools").is_some(),
                at < index,
                "{id}: request {at} tools"
            );
        }
        let system = trace.requests[index]["messages"][0]["content"]
            .as_str()
            .unwrap();
        assert!(system.contains("XML fallback"), "{id}: {system}");
    }
    for entry in row["expect"]["contains"].as_array().into_iter().flatten() {
        let index = entry["request"].as_u64().unwrap() as usize;
        let text = entry["text"].as_str().unwrap();
        let last = trace.requests[index]["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["content"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(last.contains(text), "{id}: request {index}: {last}");
    }

    // Events: one per sent sentence, with counts only.
    let written = trace.feedback_events();
    assert_eq!(written.len(), expected.len(), "{id}: {written:?}");
    for (event, entry) in written.iter().zip(expected) {
        let mut want = json!({
            "event": EVENT,
            "kind": entry["kind"],
            "attempt": entry["attempt"],
            "num_predict": row["num_predict"],
            "completion_tokens": entry["completion_tokens"],
            "prompt_version": 3,
            "schema_version": "1",
        });
        if let Some(reasoning) = entry.get(REASONING_FIELD) {
            want[REASONING_FIELD] = reasoning.clone();
        }
        assert_eq!(*event, want, "{id}");
    }
    // Each new event follows the provider turn of the request it rode on.
    let names: Vec<&str> = trace
        .events
        .iter()
        .map(|event| event["event"].as_str().unwrap_or_default())
        .collect();
    for (at, name) in names.iter().enumerate() {
        if *name == EVENT {
            assert!(
                names[..at].contains(&"provider_turn_duration"),
                "{id}: {names:?}"
            );
        }
    }

    // The reasoning count reaches `provider_turn_duration` only when the
    // turn's response reported a value the #928 rule keeps. (The two #1104
    // provider finish reasons were checked above, before the base comparison.)
    let turns: Vec<&Value> = trace
        .events
        .iter()
        .filter(|event| event["event"] == "provider_turn_duration")
        .collect();
    let script = row["script"].as_array().unwrap();
    for (index, turn) in turns.iter().enumerate() {
        // A body that fails to parse (`fails`) and a request beyond the
        // script have no metadata.
        let step = script.get(index).filter(|step| step["fails"] != true);
        let want = step.and_then(kept_reasoning);
        assert_eq!(
            turn.get(REASONING_FIELD)
                .map(|value| value.as_u64().unwrap()),
            want,
            "{id}: turn {index}"
        );
    }
}

#[test]
fn no_tool_reply_at_the_limit_names_the_missing_artifact() {
    check("no-tool-missing-artifact");
}

#[test]
fn an_empty_reply_at_the_limit_is_only_cut_off() {
    check("empty-stage-rewrite");
}

#[test]
fn an_empty_reply_at_the_limit_does_not_start_the_fresh_session_retry() {
    check("fresh-session-retry");
}

#[test]
fn the_default_guard_stop_sends_nothing_more() {
    check("guard-default-stop");
}

#[test]
fn a_final_text_at_the_limit_is_asked_again() {
    check("accepted-final-at-limit");
}

#[test]
fn a_long_reply_with_a_tool_call_gets_no_sentence() {
    check("long-tool-call");
}

#[test]
fn arguments_cut_off_at_the_limit_add_the_sentence_to_the_malformed_feedback() {
    check("truncated-at-limit");
}

#[test]
fn arguments_cut_off_below_the_limit_keep_only_the_malformed_feedback() {
    check("truncated-below-limit");
}

#[test]
fn another_syntax_error_at_the_limit_keeps_only_the_malformed_feedback() {
    check("syntax-error-at-limit");
}

#[test]
fn a_missing_name_at_the_limit_keeps_only_the_malformed_feedback() {
    check("missing-name-at-limit");
}

#[test]
fn missing_arguments_at_the_limit_keep_only_the_malformed_feedback() {
    check("missing-arguments-at-limit");
}

#[test]
fn non_object_arguments_at_the_limit_keep_only_the_malformed_feedback() {
    check("non-object-at-limit");
}

/// Two native retries, then the third cut-off error switches the loop to XML
/// fallback; the XML fallback request carries the malformed feedback and the
/// sentence once each, and its event is the third attempt.
#[test]
fn the_xml_fallback_request_after_an_exhausted_retry_carries_the_sentence() {
    check("truncated-retry-exhausted");
}

/// The same sequence below the limit: the XML fallback request keeps only
/// the malformed feedback.
#[test]
fn the_xml_fallback_request_below_the_limit_gets_no_sentence() {
    check("truncated-below-limit-xml-fallback");
}

#[test]
fn a_zero_output_limit_never_adds_the_sentence() {
    check("num-predict-zero");
}

#[test]
fn malformed_reasoning_counts_stay_unreported() {
    check("reasoning-malformed-values");
}

#[test]
fn the_event_never_borrows_another_turns_reasoning_count() {
    check("reasoning-other-turn");
}

/// With Issue #957's `COMMANDAGENT_BUDGET_CLOSING=once`, `--max-iterations 2`
/// leaves three calls at the third request, right after the reply at the
/// limit: that one request carries the #957 notice, then the sentence, each
/// once, and each leaf writes its own event once. Not a fixture row: the base of this file's rows runs without the
/// setting.
#[test]
fn with_the_closing_notice_the_sentence_follows_it_in_the_same_request() {
    let row = json!({
        "id": "closing-notice-and-sentence",
        "prompt": "Write the notes file.",
        "required_paths": ["notes.md"],
        "num_predict": 100,
        "max_iterations": 2,
        "script": [
            {"function": {"name": "Read", "arguments": "{\"path\":\"seed.md\"}"}, "completion": 20},
            {"content": "I will plan the notes first.", "completion": 100, "reasoning": 96},
            {"function": {"name": "Write", "arguments": "{\"path\":\"notes.md\",\"content\":\"notes\\n\"}"}, "completion": 20},
            {"content": "The notes file is written.", "completion": 8},
        ],
    });
    let sentence = row_sentence(&row, "no_tool_call_at_output_limit");
    let trace = run_with_closing(&row, "once");
    let last_contents: Vec<String> = trace
        .requests
        .iter()
        .map(|request| {
            let messages = request["messages"].as_array().unwrap();
            messages.last().unwrap()["content"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    for (index, content) in last_contents.iter().enumerate() {
        let (notices, sentences) = (
            content.matches(NOTICE_MARKER).count(),
            content.matches(&sentence).count(),
        );
        let wanted = usize::from(index == 2);
        assert_eq!((notices, sentences), (wanted, wanted), "request {index}");
    }
    let shared = &last_contents[2];
    let notice_at = shared.find(NOTICE_MARKER).unwrap();
    // Issue #1658: a cut-off reply is handled before the missing-path check,
    // so no other feedback precedes the notice.
    assert_eq!(notice_at, 0, "{shared}");
    assert!(shared.ends_with(&format!("\n\n{sentence}")), "{shared}");
    let named = |name: &str| -> Vec<&Value> {
        trace
            .events
            .iter()
            .filter(|event| event["event"] == name)
            .collect()
    };
    let notices: Vec<&Value> = named("budget_closing")
        .into_iter()
        .filter(|event| event["phase"] == "notice")
        .collect();
    assert_eq!(notices.len(), 1, "{notices:?}");
    let feedback = named(EVENT);
    assert_eq!(feedback.len(), 1, "{feedback:?}");
    assert_eq!(feedback[0]["attempt"], 1);
    assert_eq!(feedback[0][REASONING_FIELD], 96);
}

/// Issue #1104 reviewer blocker 2: the per-turn check tells "the field is absent" apart from
/// `null` and from another type, for a parsed turn and for one whose body failed to parse.
#[test]
fn a_provider_finish_reason_is_a_string_or_absent_never_null_or_another_type() {
    let parsed = json!({"event": "provider_turn_duration", "provider_finish_reason": "stop"});
    assert!(provider_finish_reason_problem(Some(&json!({})), &parsed).is_none());
    for wrong in [json!(null), json!(7), json!(true), json!("tool_calls")] {
        let mut turn = parsed.clone();
        turn["provider_finish_reason"] = wrong.clone();
        assert!(
            provider_finish_reason_problem(Some(&json!({})), &turn).is_some(),
            "a parsed reply with {wrong}"
        );
    }
    let missing = json!({"event": "provider_turn_duration"});
    assert!(
        provider_finish_reason_problem(Some(&json!({})), &missing).is_some(),
        "a parsed reply must carry the string"
    );
    // An unparsed reply reports nothing: absent only.
    assert!(provider_finish_reason_problem(None, &missing).is_none());
    for wrong in [json!(null), json!(7), json!("stop"), json!(true)] {
        let mut turn = json!({"event": "provider_turn_duration"});
        turn["provider_finish_reason"] = wrong.clone();
        assert!(
            provider_finish_reason_problem(None, &turn).is_some(),
            "an unparsed reply with {wrong}"
        );
    }
    // The native name is never reported here.
    let native = json!({"event": "provider_turn_duration", "provider_native_finish_reason": null});
    assert!(provider_finish_reason_problem(None, &native).is_some());
}

#[test]
fn the_fixture_rows_are_synthetic_and_each_has_a_test() {
    let source = include_str!("output_limit_feedback.rs");
    for row in rows() {
        assert_eq!(row["kind"], "synthetic");
        assert_eq!(row["source"], "c84aaa82");
        let id = row["id"].as_str().unwrap();
        assert!(
            source.contains(&format!("check(\"{id}\")")),
            "{id} has no test"
        );
        assert!(row["base"].is_object(), "{id} has no recorded base");
    }
}

/// Issue #1173, blocker 1: a preset `num_predict` whose value cannot be resolved
/// fails without echoing the declared value — not in the process error a normal
/// startup prints, and not in `--doctor --json`. The binary runs in a stripped
/// child environment so the non-Unicode value is this case's own.
mod num_predict_redaction {
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::process::Command;

    const PRESET: &str = "synthetic";
    const SYNTHETIC: &str = "${synthetic-value-1173}";
    const NON_UTF8_NAME: &str = "COMMANDAGENT_ISSUE1173_NON_UTF8";
    /// Bytes that decode to a non-Unicode value and never appear in either error.
    const NON_UTF8_BYTES: &[u8] = b"raw\xff";

    fn command(root: &Path, non_utf8: bool) -> Command {
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(root.join("work/.commandagent")).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_commandagent"));
        command
            .env_clear()
            .env("HOME", &home)
            .env("LC_ALL", "C")
            .env("LANG", "C")
            .current_dir(root.join("work"));
        if non_utf8 {
            command.env(NON_UTF8_NAME, std::ffi::OsStr::from_bytes(NON_UTF8_BYTES));
        }
        command
    }

    fn text(bytes: &[u8], root: &Path) -> String {
        String::from_utf8_lossy(bytes).replace(&root.display().to_string(), "<ROOT>")
    }

    fn check(body: &str, non_utf8: bool, leaked: &str) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("work/.commandagent")).unwrap();
        std::fs::write(root.join("work/.commandagent/config.toml"), body).unwrap();

        // A normal startup: exit 2, and the diagnostic on stderr.
        let startup = command(root, non_utf8)
            .arg("--preset")
            .arg(PRESET)
            .output()
            .unwrap();
        assert_eq!(startup.status.code(), Some(2), "{body}");
        let stderr = text(&startup.stderr, root);
        assert!(stderr.contains(".num_predict"), "{body}: {stderr}");

        // `--doctor --json`: exit 1, its `config.resolution` check in stdout.
        let doctor = command(root, non_utf8)
            .args(["--doctor", "--json", "--preset", PRESET])
            .output()
            .unwrap();
        assert_eq!(doctor.status.code(), Some(1), "{body}");
        let stdout = text(&doctor.stdout, root);
        assert!(stdout.contains("\"config.resolution\""), "{body}: {stdout}");

        for (surface, output) in [("startup", &stderr), ("doctor", &stdout)] {
            assert!(
                !output.contains(leaked),
                "{body}: {surface} leaked {leaked:?}: {output}"
            );
        }
    }

    #[test]
    fn an_invalid_reference_is_not_echoed_by_startup_or_doctor() {
        check(
            &format!("[preset.{PRESET}]\nnum_predict = \"{SYNTHETIC}\"\n"),
            false,
            SYNTHETIC,
        );
    }

    #[test]
    fn a_non_unicode_environment_value_is_not_echoed_by_startup_or_doctor() {
        check(
            &format!("[preset.{PRESET}]\nnum_predict = \"${{{NON_UTF8_NAME}}}\"\n"),
            true,
            "raw",
        );
    }
}

/// Issue #1658: a reply cut off at the output limit. Each scenario is inline,
/// because it states the new rule and has no base recording.
mod cut_off_replies {
    use super::*;

    const STOP: &str = "max_length_no_tool_call_repeated";

    fn cut(content: &str) -> Value {
        json!({"content": content, "completion": 100})
    }

    fn marked(content: &str) -> Value {
        json!({"content": content, "completion": 20, "finish_reason": "length"})
    }

    fn tool(name: &str, arguments: Value) -> Value {
        json!({
            "function": {"name": name, "arguments": arguments.to_string()},
            "completion": 20,
        })
    }

    fn read() -> Value {
        tool("Read", json!({"path": "seed.md"}))
    }

    fn bash(command: &str) -> Value {
        tool("Bash", json!({"command": command}))
    }

    fn done() -> Value {
        json!({"content": "The work is done.", "completion": 8})
    }

    fn scenario(script: Vec<Value>) -> Value {
        json!({
            "id": "cut-off",
            "prompt": "Explain in one sentence what a notes file is for.",
            "num_predict": 100,
            "max_iterations": 12,
            "script": script,
        })
    }

    fn assert_not_a_final(trace: &Trace, calls: usize) {
        assert_eq!(trace.requests.len(), calls, "{}", trace.outcome);
        assert_eq!(
            trace.outcome["stop_reason"], "AssistantFinal",
            "{}",
            trace.outcome
        );
    }

    fn assert_stopped(trace: &Trace, calls: usize) {
        assert!(
            trace.outcome["error"]
                .as_str()
                .is_some_and(|error| error.contains(STOP)),
            "{}",
            trace.outcome
        );
        assert_eq!(trace.requests.len(), calls, "{}", trace.outcome);
    }

    fn last_message(trace: &Trace, index: usize) -> String {
        trace.requests[index]["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["content"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    #[test]
    fn a_text_reply_at_the_limit_is_not_a_completion() {
        let trace = run(&scenario(vec![
            cut("Now I'll write the two scripts."),
            done(),
        ]));
        assert_not_a_final(&trace, 2);
    }

    #[test]
    fn a_reply_the_provider_marked_below_the_limit_is_not_a_completion() {
        let trace = run(&scenario(vec![marked("Now I'll write them."), done()]));
        assert_not_a_final(&trace, 2);
        let guidance = last_message(&trace, 1);
        assert!(guidance.contains("cut off"), "{guidance}");
        assert!(!guidance.contains("100 tokens"), "{guidance}");
    }

    #[test]
    fn two_replies_the_provider_marked_stop_the_run() {
        let trace = run(&scenario(vec![
            marked("Plan."),
            marked("Plan again."),
            done(),
        ]));
        assert_stopped(&trace, 2);
    }

    #[test]
    fn a_successful_bash_command_gives_one_more_try() {
        let trace = run(&scenario(vec![
            cut("Plan."),
            bash("mkdir built"),
            cut("Plan again."),
            done(),
        ]));
        assert_not_a_final(&trace, 4);
    }

    #[test]
    fn two_text_replies_with_nothing_in_between_stop_the_run() {
        let trace = run(&scenario(vec![cut("Plan."), cut("Plan again."), done()]));
        assert_stopped(&trace, 2);
    }

    #[test]
    fn two_empty_replies_at_the_limit_stop_the_run() {
        let trace = run(&scenario(vec![cut(""), cut(""), done()]));
        assert_stopped(&trace, 2);
    }

    #[test]
    fn reads_by_tool_or_bash_do_not_give_another_try() {
        let trace = run(&scenario(vec![
            cut(""),
            read(),
            bash("cat seed.md; ls | head -n 3"),
            cut(""),
            done(),
        ]));
        assert_stopped(&trace, 4);
    }

    #[test]
    fn replies_that_alternate_with_work_stop_at_five() {
        let mut script = Vec::new();
        for index in 0..5 {
            script.push(cut("Plan."));
            script.push(bash(&format!("mkdir built{index}")));
        }
        script.push(done());
        let trace = run(&scenario(script));
        assert_stopped(&trace, 9);
    }

    #[test]
    fn a_cut_off_reply_in_the_last_iteration_is_not_a_completion() {
        // `--max-iterations 1` leaves four calls: one and the three extra ones.
        let mut row = scenario(vec![
            read(),
            tool("Glob", json!({"pattern": "*.md"})),
            tool("Grep", json!({"pattern": "seed"})),
            cut("Now I'll explain."),
        ]);
        row["max_iterations"] = json!(1);
        let trace = run(&row);
        assert_eq!(trace.requests.len(), 4, "{}", trace.outcome);
        assert_ne!(
            trace.outcome["stop_reason"], "AssistantFinal",
            "{}",
            trace.outcome
        );
    }

    #[test]
    fn the_guidance_names_the_missing_required_paths() {
        let mut row = scenario(vec![
            cut("Plan."),
            tool("Write", json!({"path": "notes.md", "content": "notes\n"})),
            done(),
        ]);
        row["required_paths"] = json!(["notes.md"]);
        let trace = run(&row);
        let guidance = last_message(&trace, 1);
        assert!(guidance.contains("still missing: notes.md"), "{guidance}");
        assert!(
            !trace
                .events
                .iter()
                .any(|event| event["event"] == "artifact_stagnation_feedback"),
            "a cut-off reply is not stalled creation"
        );
    }

    #[test]
    fn the_event_marks_a_reply_the_provider_cut_off() {
        let trace = run(&scenario(vec![marked("Plan."), done()]));
        let turn = trace
            .events
            .iter()
            .find(|event| event["event"] == "provider_turn_duration")
            .unwrap();
        assert_eq!(turn["output_limit_reached"], false, "{turn}");
        assert_eq!(turn["reply_cut_off"], true, "{turn}");
    }

    /// Issue #1659's repeated-read hint and the sentence of a cut-off reply
    /// both happen in one run, never in one request. The cut-off reply is not a
    /// read turn: it gives no hint and does not end the series.
    #[test]
    fn a_cut_off_reply_and_the_repeated_read_hint_never_share_a_request() {
        const HINT: &str = "Finish with a final answer if all work is done, otherwise go on.";
        let trace = run(&scenario(vec![
            tool("Write", json!({"path": "notes.md", "content": "notes\n"})),
            read(),
            cut("Now I'll check it."),
            read(),
            done(),
        ]));
        assert_not_a_final(&trace, 5);
        let seen: Vec<(bool, bool)> = (0..5)
            .map(|index| {
                let last = last_message(&trace, index);
                (
                    last.contains(HINT),
                    last.contains("before any tool call arrived"),
                )
            })
            .collect();
        let none = (false, false);
        assert_eq!(seen, [none, none, none, (false, true), (true, false)]);
    }

    /// A cut-off reply counts only as cut off: it neither raises nor clears the
    /// count of empty replies.
    #[test]
    fn a_cut_off_reply_leaves_the_empty_reply_count_alone() {
        let empty = json!({"content": "", "completion": 8});
        for cut_off in [cut(""), cut("Plan.")] {
            let trace = run(&scenario(vec![
                empty.clone(),
                cut_off,
                empty.clone(),
                done(),
            ]));
            assert_not_a_final(&trace, 4);
            let stages: Vec<&str> = trace
                .events
                .iter()
                .filter(|event| event["event"] == "empty_response_escalation")
                .map(|event| event["stage"].as_str().unwrap())
                .collect();
            assert_eq!(stages, ["nudge_1", "nudge_2"], "{}", trace.outcome);
        }
    }

    fn write(path: &str, content: &str) -> Value {
        tool("Write", json!({"path": path, "content": content}))
    }

    /// A run whose contract requires `required` and runs `check`.
    fn contract_scenario(required: &str, check: &str, script: Vec<Value>) -> Value {
        let mut row = scenario(script);
        row["prompt"] = json!("Write the notes file.");
        row["required_paths"] = json!([required]);
        row["contract"] = json!({"required_paths": [required], "verify_commands": [check]});
        row
    }

    const SENTENCE_PART: &str = "before any tool call arrived";

    /// The feedback the cut-off request carried comes back with the sentence.
    fn assert_carried_again(trace: &Trace, cut_request: usize, feedback_part: &str) {
        assert!(
            trace.requests.len() > cut_request + 1,
            "asked again: {} requests, {}",
            trace.requests.len(),
            trace.outcome
        );
        let before = last_message(trace, cut_request);
        assert!(before.contains(feedback_part), "{before}");
        let after = last_message(trace, cut_request + 1);
        assert!(after.contains(feedback_part), "{after}");
        assert!(after.contains(SENTENCE_PART), "{after}");
    }

    #[test]
    fn missing_import_feedback_survives_a_cut_off_reply() {
        let trace = run(&contract_scenario(
            "app.js",
            "test -f app.js",
            vec![
                write("app.js", "import { help } from './help.js';\nhelp();\n"),
                cut("Now I'll write the helper."),
                write("help.js", "export function help() {}\n"),
                done(),
            ],
        ));
        assert_carried_again(&trace, 1, "help.js");
        assert!(trace.root.join("help.js").is_file(), "{}", trace.outcome);
    }

    #[test]
    fn a_failed_contract_check_survives_a_cut_off_reply() {
        let trace = run(&contract_scenario(
            "notes.md",
            "test -f ready.md",
            vec![
                write("notes.md", "notes\n"),
                cut("Now I'll fix the check."),
                write("ready.md", "ready\n"),
                done(),
            ],
        ));
        assert_carried_again(&trace, 1, "test -f ready.md");
    }

    /// The required file appears while the cut-off reply is on its way, so
    /// the check passes and no other feedback is waiting.
    #[test]
    fn a_satisfied_contract_does_not_end_the_run_right_after_a_cut_off_reply() {
        let mut cut_off = cut("Now I'll write the notes.");
        cut_off["creates"] = json!("notes.md");
        let mut row = contract_scenario("notes.md", "test -f notes.md", vec![cut_off, done()]);
        // Not an action prompt, so the final reply needs no write first.
        row["prompt"] = scenario(Vec::new())["prompt"].clone();
        let trace = run(&row);
        assert_eq!(trace.requests.len(), 2, "{}", trace.outcome);
        let after = last_message(&trace, 1);
        assert!(after.contains(SENTENCE_PART), "{after}");
    }

    #[test]
    fn the_repeated_read_hint_is_not_sent_again_with_the_sentence() {
        const HINT: &str = "Finish with a final answer if all work is done, otherwise go on.";
        let trace = run(&scenario(vec![
            write("notes.md", "notes\n"),
            read(),
            read(),
            cut("Now I'll check it."),
            done(),
        ]));
        assert_not_a_final(&trace, 5);
        let hinted = last_message(&trace, 3);
        assert!(hinted.contains(HINT), "{hinted}");
        let after = last_message(&trace, 4);
        assert!(after.contains(SENTENCE_PART), "{after}");
        assert!(!after.contains(HINT), "{after}");
    }

    #[test]
    fn the_step_time_limit_applies_during_the_retry() {
        let mut late = read();
        late["delay_ms"] = json!(2500);
        let mut row = scenario(vec![cut(""), late, done()]);
        row["step_wall_clock_cap_secs"] = json!(1);
        let trace = run(&row);
        assert!(
            trace.outcome["error"]
                .as_str()
                .is_some_and(|error| error.contains("step_wall_clock_exhausted")),
            "{}",
            trace.outcome
        );
        assert_eq!(trace.requests.len(), 2);
    }
}

/// Issue #1658: the lower effort of the one retry after a cut-off reply. The
/// client reads both variables from its environment, so each case runs in a
/// child process of this test binary with its own values.
mod retry_effort {
    use super::*;

    const EFFORT: &str = "COMMANDAGENT_COMPATIBLE_REASONING_EFFORT";
    const RETRY: &str = "COMMANDAGENT_COMPATIBLE_RETRY_REASONING_EFFORT";
    const EXPECTED: &str = "COMMANDAGENT_ISSUE1658_EXPECTED_EFFORTS";

    /// Runs only as the child of the tests below.
    #[test]
    fn child() {
        let Ok(expected) = std::env::var(EXPECTED) else {
            return;
        };
        let script = json!([
            {"content": "", "completion": 100},
            {"function": {"name": "Bash", "arguments": "{\"command\":\"mkdir built\"}"}, "completion": 20},
            {"content": "", "completion": 20, "finish_reason": "length"},
            {"content": "A notes file keeps notes.", "completion": 8},
        ]);
        let trace = run(&json!({
            "id": "retry-effort",
            "prompt": "Explain in one sentence what a notes file is for.",
            "num_predict": 100,
            "script": script,
        }));
        let efforts: Vec<&str> = trace
            .requests
            .iter()
            .map(|request| request["reasoning_effort"].as_str().unwrap_or("-"))
            .collect();
        assert_eq!(efforts.join(","), expected, "{}", trace.outcome);
    }

    /// Runs only as the child of the test below. The cut-off request carries
    /// the empty-response nudge, so its retry is recorded as `repair`.
    #[test]
    fn repair_child() {
        let Ok(expected) = std::env::var(EXPECTED) else {
            return;
        };
        let trace = run(&json!({
            "id": "retry-effort-repair",
            "prompt": "Explain in one sentence what a notes file is for.",
            "num_predict": 100,
            "script": [
                {"content": "", "completion": 5},
                {"content": "", "completion": 100},
                {"function": {"name": "Bash", "arguments": "{\"command\":\"mkdir built\"}"}, "completion": 20},
                {"content": "A notes file keeps notes.", "completion": 8},
            ],
        }));
        let scopes = trace
            .events
            .iter()
            .filter(|event| event["event"] == "provider_turn_duration")
            .map(|event| event["caller_scope"].as_str().unwrap_or("-"));
        let turns: Vec<String> = trace
            .requests
            .iter()
            .zip(scopes)
            .map(|(request, scope)| {
                let effort = request["reasoning_effort"].as_str().unwrap_or("-");
                format!("{effort}/{scope}")
            })
            .collect();
        assert_eq!(turns.join(","), expected, "{}", trace.outcome);
    }

    fn check(effort: Option<&str>, retry: Option<&str>, expected: &str) {
        check_child("retry_effort::child", effort, retry, expected);
    }

    fn check_child(child: &str, effort: Option<&str>, retry: Option<&str>, expected: &str) {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", child, "--nocapture"])
            .env_remove(EFFORT)
            .env_remove(RETRY)
            .env(EXPECTED, expected);
        for (name, value) in [(EFFORT, effort), (RETRY, retry)] {
            if let Some(value) = value {
                command.env(name, value);
            }
        }
        let output = command.output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{text}");
        assert!(text.contains("1 passed"), "{text}");
    }

    #[test]
    fn the_retry_uses_the_lower_effort_and_the_next_request_the_normal_one() {
        check(Some("high"), Some("low"), "high,low,high,low");
    }

    #[test]
    fn a_retry_recorded_as_repair_uses_the_lower_effort_too() {
        check_child(
            "retry_effort::repair_child",
            Some("high"),
            Some("low"),
            "high/executor,high/repair,low/repair,high/executor",
        );
    }

    #[test]
    fn without_the_retry_value_every_request_is_as_before() {
        check(Some("high"), None, "high,high,high,high");
        check(None, None, "-,-,-,-");
    }

    #[test]
    fn without_a_normal_effort_only_the_retry_carries_one() {
        check(None, Some("low"), "-,low,-,low");
    }

    #[test]
    fn thinking_switched_off_sends_no_retry_effort() {
        check(Some("none"), Some("low"), "none,none,none,none");
    }
}
