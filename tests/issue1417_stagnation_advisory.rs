//! Issue #1417: the count-based stagnation advisories through the public
//! minimal loop.
//!
//! Each scenario is served by a loopback stand-in without credentials, so the
//! real `openai-compatible` client, the tool loop, and the event stream run
//! without reaching a real provider. The advisory only appends a line to the
//! tool result; the run's outcome and stop reason must be the same as a run
//! that never crossed a threshold.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use commandagent::config::Config;
use commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui;
use commandagent::provider_cli;
use commandagent::state::SessionSnapshot;
use commandagent::tui::NOOP_UI;
use serde_json::{Value, json};

const MODEL: &str = "compatible-model-1417";
const PROMPT: &str = "Inspect the workspace.";

fn advisory_no_edit(turns: usize) -> String {
    format!(
        "[CommandAgent Advisory] {turns} tool turns elapsed with 0 source edits. Stop broad \
         exploration: form a concrete hypothesis, edit the target file, and run a focused test."
    )
}

fn advisory_read_only(streak: usize) -> String {
    format!(
        "[CommandAgent Advisory] {streak} consecutive read-only turns with 0 source edits. You \
         likely have enough context to test a hypothesis: edit the target file or run a targeted \
         reproduction."
    )
}

/// One scripted Chat Completions body: either a tool call or the final text.
fn response_body(tool: Option<(&str, &str)>, content: &str) -> String {
    let mut message = json!({"content": content});
    if let Some((name, arguments)) = tool {
        message["tool_calls"] = json!([{
            "id": "call-1417",
            "type": "function",
            "function": {"name": name, "arguments": arguments},
        }]);
    }
    json!({
        "id": "chatcmpl-1417",
        "object": "chat.completion",
        "model": MODEL,
        "created": 1_790_000_000,
        "choices": [{"index": 0, "message": message, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 20_000, "completion_tokens": 8},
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

    fn finish(self) -> Vec<Vec<u8>> {
        self.stop.store(true, Ordering::SeqCst);
        self.handle.join().expect("server thread")
    }
}

fn config_for(address: SocketAddr, root: &Path) -> Config {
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
        "100",
        "--max-iterations",
        "40",
    ])
    .expect("arguments");
    let mut config = Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options)
        .expect("config");
    config.eval_events_path = Some(root.join("events.jsonl"));
    config
}

struct Trace {
    outcome: Value,
    requests: Vec<Value>,
    events: Vec<Value>,
}

/// One run of `tool_calls` scripted tool calls followed by the final text.
fn run(tool: Option<(&str, &str)>, tool_calls: usize) -> Trace {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    std::fs::write(root.join("seed.md"), "seed notes\n").unwrap();
    let mut bodies = Vec::new();
    for _ in 0..tool_calls {
        bodies.push(response_body(tool, ""));
    }
    bodies.push(response_body(None, "The workspace is inspected."));
    let server = Server::spawn(bodies);
    let config = config_for(server.address, &root);
    let mut client = commandagent::providers::client_from_config(&config, false).expect("client");
    let result = run_session_with_outcome_with_ui(
        client.as_mut(),
        &mut SessionSnapshot::new(),
        PROMPT,
        &[],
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
    let outcome = match result {
        Ok(outcome) => json!({
            "stop_reason": format!("{:?}", outcome.stop_reason),
            "iterations": outcome.iterations,
        }),
        Err(error) => json!({"error": format!("{error:#}")}),
    };
    Trace {
        outcome,
        requests,
        events,
    }
}

impl Trace {
    fn advisories(&self) -> Vec<&Value> {
        self.events
            .iter()
            .filter(|event| event["event"] == "stagnation_advisory")
            .collect()
    }

    fn has_tool_result_ending_with(&self, text: &str) -> bool {
        self.requests.iter().any(|request| {
            request["messages"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|message| {
                    message["role"] == "tool"
                        && message["content"]
                            .as_str()
                            .is_some_and(|content| content.ends_with(text))
                })
        })
    }
}

#[test]
fn the_no_edit_cap_appends_to_the_tool_result_and_keeps_the_outcome() {
    let control = run(Some(("Bash", r#"{"command":"true"}"#)), 25);
    assert!(control.advisories().is_empty(), "{:?}", control.events);
    assert_eq!(control.outcome["stop_reason"], "AssistantFinal");

    let trace = run(Some(("Bash", r#"{"command":"true"}"#)), 26);
    let advisories = trace.advisories();
    assert_eq!(advisories.len(), 1, "{:?}", trace.events);
    let event = advisories[0];
    assert_eq!(event["trigger"], "no_edit_turn_cap");
    assert_eq!(event["tool_turns"], 26);
    assert_eq!(event["read_only_streak"], 0);
    assert_eq!(event["edit_count"], 0);
    assert_eq!(event["tool"], "Bash");
    assert!(
        trace.has_tool_result_ending_with(&advisory_no_edit(26)),
        "the advisory is not at the end of a tool result"
    );
    assert_eq!(
        trace.outcome["stop_reason"], control.outcome["stop_reason"],
        "the advisory changed the stop reason"
    );
    assert!(
        trace
            .events
            .iter()
            .all(|event| event["event"] != "loop_stop"),
        "the advisory stopped the run: {:?}",
        trace.events
    );
}

#[test]
fn the_read_only_streak_appends_to_the_tool_result() {
    let trace = run(Some(("Read", r#"{"path":"seed.md"}"#)), 14);
    let advisories = trace.advisories();
    assert_eq!(advisories.len(), 1, "{:?}", trace.events);
    let event = advisories[0];
    assert_eq!(event["trigger"], "read_only_streak");
    assert_eq!(event["tool_turns"], 14);
    assert_eq!(event["read_only_streak"], 14);
    assert_eq!(event["edit_count"], 0);
    assert_eq!(event["tool"], "Read");
    assert!(
        trace.has_tool_result_ending_with(&advisory_read_only(14)),
        "the advisory is not at the end of a tool result"
    );
    assert_eq!(trace.outcome["stop_reason"], "AssistantFinal");
}
