//! Issue #1305: a `Read` of an out-of-workspace absolute path whose components
//! contain the workspace directory name (`/opt/miniconda3/envs/testbed/...`)
//! must not be salvaged into a fabricated workspace-relative path and must not
//! end the run. The confinement refusal stays recoverable, and the existing
//! limits still stop repeated attempts.
//!
//! Every run drives the real minimal loop and the real Chat Completions client
//! against a disposable fake on 127.0.0.1. No real provider is reached.

use std::collections::VecDeque;
use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use commandagent::config::Config;
use commandagent::minimal_loop::loop_run::{RunStopReason, run_session_with_outcome_with_ui};
use commandagent::provider_cli;
use commandagent::providers::client_from_config;
use commandagent::state::SessionSnapshot;
use commandagent::tui::NOOP_UI;
use serde_json::{Value, json};

const MODEL: &str = "issue-1305-fake-model";
const OUTSIDE_READ: &str =
    "/opt/miniconda3/envs/testbed/lib/python3.9/site-packages/matplotlib/ticker.py";

struct FakeProvider {
    url: String,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<Vec<String>>>,
}

impl FakeProvider {
    fn start(replies: Vec<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        listener.set_nonblocking(true).expect("nonblocking");
        let url = format!("http://{}", listener.local_addr().expect("address"));
        let stop = Arc::new(AtomicBool::new(false));
        let replies = Arc::new(Mutex::new(VecDeque::from(replies)));
        let thread = {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let mut requests = Vec::new();
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            requests.push(serve(stream, &replies));
                        }
                        Err(_) => std::thread::sleep(std::time::Duration::from_millis(2)),
                    }
                }
                requests
            })
        };
        Self {
            url,
            stop,
            thread: Some(thread),
        }
    }

    fn finish(mut self) -> Vec<String> {
        self.stop.store(true, Ordering::SeqCst);
        self.thread.take().expect("thread").join().expect("join")
    }
}

fn serve(mut stream: std::net::TcpStream, replies: &Mutex<VecDeque<String>>) -> String {
    stream.set_nonblocking(false).expect("blocking stream");
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 8192];
    let body_start = loop {
        let read = stream.read(&mut chunk).unwrap_or(0);
        if read == 0 {
            return String::new();
        }
        bytes.extend_from_slice(&chunk[..read]);
        if let Some(position) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break position + 4;
        }
    };
    let head = String::from_utf8_lossy(&bytes[..body_start]).to_ascii_lowercase();
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while bytes.len() < body_start + length {
        let read = stream.read(&mut chunk).unwrap_or(0);
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    let request = String::from_utf8_lossy(&bytes[body_start..]).to_string();
    let reply = replies
        .lock()
        .expect("replies")
        .pop_front()
        .unwrap_or_else(|| text_reply("script exhausted"));
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
        reply.len()
    );
    let _ = stream.write_all(response.as_bytes());
    request
}

fn text_reply(content: &str) -> String {
    json!({
        "id": "chatcmpl-1305",
        "object": "chat.completion",
        "model": MODEL,
        "created": 1_790_000_000,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": content},
            "finish_reason": "stop",
        }],
        "usage": {"prompt_tokens": 20_000, "completion_tokens": 5},
    })
    .to_string()
}

fn read_reply(path: &str) -> String {
    json!({
        "id": "chatcmpl-1305",
        "object": "chat.completion",
        "model": MODEL,
        "created": 1_790_000_000,
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "id": "call-1305",
                    "type": "function",
                    "function": {"name": "Read", "arguments": json!({"path": path}).to_string()},
                }],
            },
            "finish_reason": "stop",
        }],
        "usage": {"prompt_tokens": 20_000, "completion_tokens": 5},
    })
    .to_string()
}

fn config_for(root: &Path, base_url: &str, max_iterations: usize) -> Config {
    let cwd = root.to_string_lossy().to_string();
    let state_dir = root.join("state").to_string_lossy().to_string();
    let iterations = max_iterations.to_string();
    let parsed = provider_cli::parse_from([
        "commandagent",
        "--cwd",
        &cwd,
        "--state-dir",
        &state_dir,
        "--model",
        MODEL,
        "--provider",
        "openai-compatible",
        "--base-url",
        base_url,
        "--chat-timeout-secs",
        "30",
        "--yes",
        "--max-iterations",
        &iterations,
    ])
    .expect("arguments");
    Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options).expect("config")
}

struct Run {
    outcome: Result<RunStopReason, String>,
    requests: Vec<String>,
    events: Vec<Value>,
}

fn run(root: &Path, replies: Vec<String>, max_iterations: usize) -> Run {
    let events_path = root.join("events.jsonl");
    let provider = FakeProvider::start(replies);
    let mut config = config_for(root, &provider.url, max_iterations);
    config.eval_events_path = Some(events_path.clone());
    let mut client = client_from_config(&config, false).expect("client");
    let result = run_session_with_outcome_with_ui(
        client.as_mut(),
        &mut SessionSnapshot::new(),
        "Read the requested file and report back.",
        &[],
        &config,
        &NOOP_UI,
    );
    let requests = provider.finish();
    let events = std::fs::read_to_string(&events_path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).expect("event JSON"))
        .collect();
    Run {
        outcome: result
            .map(|outcome| outcome.stop_reason)
            .map_err(|error| format!("{error:#}")),
        requests,
        events,
    }
}

fn events_named<'a>(events: &'a [Value], name: &str) -> Vec<&'a Value> {
    events
        .iter()
        .filter(|event| event["event"] == name)
        .collect()
}

fn temp_root() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("envs/testbed");
    std::fs::create_dir_all(&root).expect("root");
    (dir, root)
}

/// Issue #1305 AC7: one outside `Read` is reported as a recoverable
/// confinement error and the run continues; the same-error limit (3) and the
/// run-wide escape limit (5) still end repeated attempts.
#[test]
fn out_of_workspace_read_recovers_and_respects_run_limit() {
    // One outside Read, then a workspace Read, then a final answer: the first
    // call does not end the run and nothing is reported as salvaged.
    let (_dir, root) = temp_root();
    std::fs::write(root.join("notes.md"), "workspace facts\n").expect("notes");
    let recovered = run(
        &root,
        vec![
            read_reply(OUTSIDE_READ),
            read_reply("notes.md"),
            text_reply("done"),
        ],
        6,
    );

    assert_eq!(
        recovered.outcome.as_ref().expect("the run continues"),
        &RunStopReason::AssistantFinal,
        "{:?}",
        recovered.outcome
    );
    let failures = events_named(&recovered.events, "tool_validation_error");
    assert_eq!(failures.len(), 1, "{:?}", recovered.events);
    assert_eq!(failures[0]["name"], "Read");
    assert_eq!(failures[0]["error_kind"], "path_confinement_error");
    assert_eq!(failures[0]["repeat_count"], 1);
    assert!(
        events_named(&recovered.events, "loop_stop").is_empty(),
        "{:?}",
        recovered.events
    );
    assert!(
        events_named(&recovered.events, "tool_args_path_salvaged").is_empty(),
        "{:?}",
        recovered.events
    );
    // The model was told why and could correct itself on the next turn.
    assert!(recovered.requests.len() >= 2, "{:?}", recovered.requests);
    assert!(
        recovered.requests[1].contains("path escapes workspace"),
        "{}",
        recovered.requests[1]
    );

    // The same error on the third occurrence stops the step (limit 3).
    let (_dir, root) = temp_root();
    let repeated = run(
        &root,
        vec![
            read_reply(OUTSIDE_READ),
            read_reply(OUTSIDE_READ),
            read_reply(OUTSIDE_READ),
            read_reply(OUTSIDE_READ),
        ],
        8,
    );
    let error = repeated.outcome.as_ref().expect_err("the step stops");
    assert!(error.contains("recoverable tool error repeated"), "{error}");
    assert_eq!(
        events_named(&repeated.events, "tool_validation_error").len(),
        3,
        "{:?}",
        repeated.events
    );
    let stops = events_named(&repeated.events, "loop_stop");
    assert_eq!(stops.len(), 1, "{:?}", repeated.events);
    assert_eq!(stops[0]["reason"], "recoverable_tool_error_repeated");
    assert_eq!(stops[0]["error_kind"], "path_confinement_error");
    assert!(
        events_named(&repeated.events, "tool_args_path_salvaged").is_empty(),
        "{:?}",
        repeated.events
    );

    // Renaming the outside path does not buy more allowance: five refusals
    // are handed back, and the sixth ends the step (run limit 5). Two escaping
    // spellings alternate so the identical-message limit does not fire first
    // (the same shape #1236 uses for Write).
    let (_dir, root) = temp_root();
    let renamed = (0..7)
        .map(|index| {
            if index % 2 == 0 {
                read_reply(&format!(
                    "/opt/miniconda3/envs/testbed/lib/python3.9/site-packages/matplotlib/ticker_{index}.py"
                ))
            } else {
                read_reply(&format!("nested/../../escape_{index}.txt"))
            }
        })
        .collect();
    let accumulated = run(&root, renamed, 20);
    let error = accumulated.outcome.as_ref().expect_err("the step stops");
    assert!(error.contains("path_confinement_error"), "{error}");
    assert_eq!(
        events_named(&accumulated.events, "tool_validation_error").len(),
        6,
        "{:?}",
        accumulated.events
    );
    let stops = events_named(&accumulated.events, "loop_stop");
    assert_eq!(stops.len(), 1, "{:?}", accumulated.events);
    assert_eq!(stops[0]["reason"], "recoverable_tool_error_repeated");
    assert_eq!(stops[0]["error_kind"], "path_confinement_error");
    assert!(
        events_named(&accumulated.events, "tool_args_path_salvaged").is_empty(),
        "{:?}",
        accumulated.events
    );
}
