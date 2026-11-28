//! Issue #1104: `provider_turn_duration` keeps the `finish_reason` CommandAgent
//! synthesizes and adds the finish reason the provider itself reported, as
//! `provider_finish_reason`, and its own native one, as
//! `provider_native_finish_reason`, when it sends one. A body that reports
//! neither leaves both fields absent (never `null`, never a made-up word), and
//! both values are the provider's own strings, so the event scrub is unchanged.
//!
//! The corpus `tests/corpus/apps/provider-finish-reason/` holds the cases: a
//! tool-call turn (`tool_calls` / `tool_use`), a length cut-off (`length`), a
//! normal stop (`stop`), and a body that reports none, for the Chat Completions
//! and Responses clients. Each case is served from a loopback stand-in bound to
//! `127.0.0.1:0` with no credentials, so every turn goes through
//! `provider_call::chat` and no case reaches a real provider.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use commandagent::config::Config;
use commandagent::provider_call::{self, ProviderCallScope};
use commandagent::provider_cli;
use commandagent::providers::ChatClient;
use commandagent::state::ConversationMessage;
use commandagent::tools::registry::ToolRegistry;
use serde_json::{Value, json};

const CORPUS: &str = "tests/corpus/apps/provider-finish-reason";
const MODEL: &str = "compatible-model-1104";
/// The value the synthesized field always has for a reply that parsed and did
/// not time out or fail: it never carries the provider's own value.
const SYNTHESIZED: &str = "stop";

fn corpus_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(CORPUS)
}

fn corpus() -> Value {
    let path = corpus_root().join("fixtures/cases.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn cases(api: &str) -> Vec<Value> {
    corpus()["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["api"] == api)
        .cloned()
        .collect()
}

/// A synthetic Chat Completions body for one case. A `tool_call` shape carries
/// one native `Read` call; a `length` and a `stop` shape carry text; an
/// `unreported` shape carries text and no `finish_reason` at the choice level.
fn chat_body(case: &Value) -> String {
    let shape = case["shape"].as_str().unwrap();
    let message = if shape == "tool_call" {
        json!({
            "content": "",
            "tool_calls": [{
                "id": "call-1104",
                "type": "function",
                "function": {"name": "Read", "arguments": "{\"path\":\"notes.md\"}"}
            }]
        })
    } else {
        json!({"content": "done"})
    };
    let mut choice = json!({"index": 0, "message": message});
    if let Some(reason) = case["provider_finish_reason"].as_str() {
        choice["finish_reason"] = json!(reason);
    }
    if let Some(native) = case["provider_native_finish_reason"].as_str() {
        choice["native_finish_reason"] = json!(native);
    }
    json!({
        "id": "chatcmpl-1104",
        "object": "chat.completion",
        "model": MODEL,
        "created": 1_790_000_000,
        "choices": [choice],
        "usage": {"prompt_tokens": 12, "completion_tokens": 3},
    })
    .to_string()
}

/// A synthetic Responses body for one case. A `tool_call` shape carries one
/// `function_call` item; the other shapes carry a `message` item. The provider
/// finish reasons sit at the top level, the way the stateless translation can
/// report them; an `unreported` shape carries neither.
fn responses_body(case: &Value) -> String {
    let shape = case["shape"].as_str().unwrap();
    let output = if shape == "tool_call" {
        json!([{
            "type": "function_call",
            "id": "fc_1104",
            "call_id": "call-1104",
            "name": "Read",
            "arguments": "{\"path\":\"notes.md\"}"
        }])
    } else {
        json!([{
            "type": "message",
            "id": "msg_1104",
            "status": "completed",
            "role": "assistant",
            "content": [{"type": "output_text", "text": "done", "annotations": [], "logprobs": []}]
        }])
    };
    let mut body = json!({
        "id": "resp_1104",
        "object": "response",
        "model": MODEL,
        "status": "completed",
        "output": output,
        "usage": {"input_tokens": 12, "output_tokens": 3, "total_tokens": 15},
    });
    if let Some(reason) = case["provider_finish_reason"].as_str() {
        body["finish_reason"] = json!(reason);
    }
    if let Some(native) = case["provider_native_finish_reason"].as_str() {
        body["native_finish_reason"] = json!(native);
    }
    body.to_string()
}

struct Request {
    head: String,
    body: Vec<u8>,
}

fn read_request(stream: &mut TcpStream) -> Request {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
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
            return Request {
                head,
                body: data[end + 4..end + 4 + length].to_vec(),
            };
        }
    }
}

struct Server {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: JoinHandle<Vec<Request>>,
}

impl Server {
    /// Serves `bodies` in order, one per connection, and records every request.
    fn spawn(bodies: Vec<String>) -> Self {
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
                    Some(body) => ("200 OK", body),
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
                .expect("response");
                stream.flush().expect("flush");
            }
            requests
        });
        Self {
            address,
            stop,
            handle,
        }
    }

    fn finish(self) -> Vec<Request> {
        self.stop.store(true, Ordering::SeqCst);
        self.handle.join().expect("server thread")
    }
}

fn config_for(address: SocketAddr, root: &Path, api: &str) -> Config {
    // The corpus names the clients as the parsers do; the CLI spells one with a
    // hyphen.
    let cli_api = if api == "responses" {
        "responses"
    } else {
        "chat-completions"
    };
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
        "--api",
        cli_api,
        "--base-url",
        &format!("http://{address}/v1"),
        "--chat-timeout-secs",
        "30",
    ])
    .expect("arguments");
    let mut config = Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options)
        .expect("config");
    config.eval_events_path = Some(root.join("events.jsonl"));
    config
}

fn turn_events(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| event["event"] == "provider_turn_duration")
        .collect()
}

/// Runs one provider turn per body with the same client, then returns the turn
/// events and the recorded requests.
fn run_turns(api: &str, bodies: Vec<String>) -> (Vec<Value>, Vec<Request>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let turns = bodies.len();
    let server = Server::spawn(bodies);
    let config = config_for(server.address, dir.path(), api);
    let events_path = config.eval_events_path.clone().expect("events path");
    let mut client: Box<dyn ChatClient> =
        commandagent::providers::client_from_config(&config, false).expect("client");
    let registry = ToolRegistry::default();
    let messages = [ConversationMessage::user("Summarize notes.md.")];
    for turn in 0..turns {
        let outcome = provider_call::chat(
            client.as_mut(),
            &config,
            ProviderCallScope::Executor,
            MODEL,
            &messages,
            registry.specs(),
            true,
        );
        outcome
            .result
            .unwrap_or_else(|error| panic!("turn {turn} failed: {error:#}"));
    }
    let requests = server.finish();
    (turn_events(&events_path), requests)
}

/// The event field's value, or `None` for an unreported case: absent.
fn expected_text(case: &Value, field: &str) -> Option<String> {
    case[field].as_str().map(str::to_string)
}

fn assert_case(case: &Value, event: &Value) {
    let id = case["id"].as_str().unwrap();
    assert_eq!(event["event"], "provider_turn_duration", "{id}");
    assert_eq!(event["ok"], true, "{id}");
    assert_eq!(event["provider"], "openai-compatible", "{id}");

    // The synthesized reason is unchanged; the provider's own values are new.
    assert_eq!(
        event["finish_reason"], SYNTHESIZED,
        "{id}: the synthesized finish_reason must not carry the provider's value"
    );
    match expected_text(case, "expected_provider_finish_reason") {
        Some(reason) => assert_eq!(
            event["provider_finish_reason"], reason,
            "{id}: the provider's own finish reason, exactly as sent"
        ),
        None => assert!(
            event.get("provider_finish_reason").is_none(),
            "{id}: an unreported finish reason leaves the field absent, not null: {event}"
        ),
    }
    match expected_text(case, "expected_provider_native_finish_reason") {
        Some(reason) => assert_eq!(
            event["provider_native_finish_reason"], reason,
            "{id}: the provider's own native finish reason, exactly as sent"
        ),
        None => assert!(
            event.get("provider_native_finish_reason").is_none(),
            "{id}: an unreported native finish reason leaves the field absent, not null: {event}"
        ),
    }

    // The shape still reaches the reply the same way: a tool-call turn has one
    // call, the other shapes have none.
    let tool_call = case["shape"] == "tool_call";
    assert_eq!(
        event["tool_calls_in_response"],
        json!(u8::from(tool_call)),
        "{id}"
    );
}

fn assert_requests(requests: &[Request], api: &str, turns: usize) {
    assert_eq!(requests.len(), turns, "one HTTP request per provider turn");
    let path = if api == "responses" {
        "post /v1/responses http/1.1"
    } else {
        "post /v1/chat/completions http/1.1"
    };
    for request in requests {
        assert!(request.head.starts_with(path), "{}", request.head);
        assert!(
            !request.head.contains("authorization:"),
            "no credential is configured or sent"
        );
        let body: Value = serde_json::from_slice(&request.body).expect("request json");
        assert_eq!(body["model"], MODEL);
    }
}

#[test]
fn chat_completions_records_the_provider_finish_reason_and_adds_it_beside_the_synthesized_one() {
    let cases = cases("chat_completions");
    assert_eq!(
        cases.len(),
        4,
        "a tool-call, a length, a stop and an unreported body"
    );
    let bodies = cases.iter().map(chat_body).collect::<Vec<_>>();
    let (events, requests) = run_turns("chat_completions", bodies);
    assert_eq!(events.len(), cases.len(), "{events:?}");
    for (case, event) in cases.iter().zip(&events) {
        assert_case(case, event);
    }
    assert_requests(&requests, "chat_completions", cases.len());
}

#[test]
fn responses_records_the_provider_finish_reason_and_adds_it_beside_the_synthesized_one() {
    let cases = cases("responses");
    assert_eq!(
        cases.len(),
        4,
        "a tool-call, a length, a stop and an unreported body"
    );
    let bodies = cases.iter().map(responses_body).collect::<Vec<_>>();
    let (events, requests) = run_turns("responses", bodies);
    assert_eq!(events.len(), cases.len(), "{events:?}");
    for (case, event) in cases.iter().zip(&events) {
        assert_case(case, event);
    }
    assert_requests(&requests, "responses", cases.len());
}

/// The three shapes of one client agree: the provider value is what that body
/// sent, and the synthesized reason stays `stop` for all of them.
#[test]
fn the_three_shapes_are_told_apart_only_by_the_provider_value() {
    for api in ["chat_completions", "responses"] {
        let cases = cases(api);
        for shape in ["tool_call", "length", "stop"] {
            let case = cases
                .iter()
                .find(|case| case["shape"] == shape)
                .unwrap_or_else(|| panic!("{api}: no {shape} case"));
            assert_eq!(
                case["expected_provider_finish_reason"].as_str(),
                Some(match shape {
                    "tool_call" => "tool_calls",
                    "length" => "length",
                    _ => "stop",
                }),
                "{api}: {shape}"
            );
            assert_eq!(
                case["expected_synthesized_finish_reason"].as_str(),
                Some(SYNTHESIZED),
                "{api}: {shape}"
            );
        }
    }
}

/// The corpus separates the two clients and keeps every case synthetic; no body,
/// prompt, or credential of a real provider is stored here.
#[test]
fn the_corpus_is_synthetic_and_names_both_clients() {
    let corpus = corpus();
    assert_eq!(corpus["issue"], "#1104");
    assert_eq!(corpus["event"], "provider_turn_duration");
    assert_eq!(corpus["event_field"], "provider_finish_reason");
    assert_eq!(
        corpus["event_field_native"],
        "provider_native_finish_reason"
    );
    assert_eq!(corpus["synthesized_field"], "finish_reason");
    let bytes = std::fs::read(corpus_root().join("fixtures/cases.json")).unwrap();
    let text = String::from_utf8(bytes).unwrap();
    for forbidden in ["/Users/", "/Volumes/", "/home/", "Bearer", "sk-", "api_key"] {
        assert!(!text.contains(forbidden), "fixture contains {forbidden}");
    }
    for case in corpus["cases"].as_array().unwrap() {
        assert_eq!(case["kind"], "synthetic", "{case}");
        assert!(
            case["api"] == "chat_completions" || case["api"] == "responses",
            "{case}"
        );
    }
}
