//! Issue #1416: the minimal loop shows a history-safe guidance line for
//! truncated Bash output and the next turn can read the omitted lines.
//!
//! Each scenario uses a loopback stand-in for the Chat Completions endpoint.
//! No real provider is reached, the default spill root is used unchanged, and
//! the session removes its own spill files on drop.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use commandagent::config::Config;
use commandagent::minimal_loop::loop_run::{RunStopReason, run_session_with_outcome_with_ui};
use commandagent::provider_cli;
use commandagent::providers::client_from_config;
use commandagent::state::SessionSnapshot;
use commandagent::tui::NOOP_UI;
use serde_json::{Value, json};

const MODEL: &str = "issue-1416-fake-model";
const PROMPT: &str = "Run the command and report back.";

struct Server {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<Vec<Value>>,
}

impl Server {
    fn spawn<F>(responder: F) -> Self
    where
        F: Fn(usize, &Value) -> String + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        listener.set_nonblocking(true).expect("nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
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
                let body = read_request(&mut stream);
                let request: Value = serde_json::from_slice(&body).expect("request JSON");
                let index = requests.len();
                let reply = responder(index, &request);
                requests.push(request);
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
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

    fn finish(self) -> Vec<Value> {
        self.stop.store(true, Ordering::SeqCst);
        self.handle.join().expect("server thread")
    }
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

fn bash_reply(command: &str, id: &str) -> String {
    json!({
        "id": "chatcmpl-1416",
        "object": "chat.completion",
        "model": MODEL,
        "created": 1_790_000_000,
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "id": id,
                    "type": "function",
                    "function": {
                        "name": "Bash",
                        "arguments": json!({"command": command}).to_string(),
                    },
                }],
            },
            "finish_reason": "stop",
        }],
        "usage": {"prompt_tokens": 20_000, "completion_tokens": 5},
    })
    .to_string()
}

fn text_reply(content: &str) -> String {
    json!({
        "id": "chatcmpl-1416",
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

fn config_for(root: &Path, address: SocketAddr) -> Config {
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
        "200",
        "--max-iterations",
        "10",
    ])
    .expect("arguments");
    let mut config = Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options)
        .expect("config");
    config.eval_events_path = Some(root.join("events.jsonl"));
    config
}

fn last_tool_content(request: &Value) -> Option<String> {
    request["messages"]
        .as_array()?
        .iter()
        .rev()
        .find(|message| message["role"] == "tool")?["content"]
        .as_str()
        .map(ToOwned::to_owned)
}

fn guidance_line<'a>(content: &'a str, stream: &str) -> Option<&'a str> {
    let prefix = format!("[commandagent: full {stream} ");
    content.lines().find(|line| line.starts_with(&prefix))
}

fn command_from_guidance(line: &str) -> String {
    let after = line
        .split_once("read them with ")
        .expect("read command in guidance")
        .1;
    after
        .split_once(" or ")
        .expect("alternate command in guidance")
        .0
        .trim()
        .to_string()
}

fn parse_line_range(line: &str) -> (usize, usize, usize, usize, usize) {
    let range = line
        .split_once("; lines ")
        .expect("lines phrase")
        .1
        .split_once(" of ")
        .expect("of phrase");
    let (first, last) = range.0.split_once('-').expect("line range");
    let total = range
        .1
        .split_whitespace()
        .next()
        .expect("total lines")
        .parse()
        .expect("total number");
    let sed = line
        .split_once("sed -n '")
        .expect("sed range")
        .1
        .split_once("p'")
        .expect("sed end")
        .0;
    let (sed_first, sed_end) = sed.split_once(',').expect("sed comma");
    (
        first.parse().unwrap(),
        last.parse().unwrap(),
        total,
        sed_first.parse().unwrap(),
        sed_end.parse().unwrap(),
    )
}

enum Shape {
    Lines {
        prefix: String,
        suffix: String,
        count: usize,
    },
    ByteBasis {
        unique: &'static str,
    },
    BothStreams {
        out_prefix: String,
        err_prefix: String,
        suffix: String,
        count: usize,
    },
}

struct Scenario {
    name: &'static str,
    command: String,
    shape: Shape,
}

impl Scenario {
    fn line_text(prefix: &str, suffix: &str, number: usize) -> String {
        format!("{prefix}{number:04}{suffix}")
    }
}

fn run_scenario(scenario: &Scenario) -> (Vec<Value>, Vec<Value>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let initial = scenario.command.clone();
    let server = Server::spawn(move |index, request| match index {
        0 => bash_reply(&initial, "call-1416-first"),
        1 => {
            let content = last_tool_content(request).expect("tool result message");
            let stream = if content.contains("[commandagent: full stdout saved to")
                || content.contains("[commandagent: full stdout saved,")
            {
                "stdout"
            } else {
                "stderr"
            };
            let line = guidance_line(&content, stream)
                .unwrap_or_else(|| panic!("no {stream} guidance in {content}"));
            let command = command_from_guidance(line);
            bash_reply(&command, "call-1416-read")
        }
        _ => text_reply("done"),
    });
    let config = config_for(root, server.address);
    let mut client = client_from_config(&config, false).expect("client");
    let outcome = run_session_with_outcome_with_ui(
        client.as_mut(),
        &mut SessionSnapshot::new(),
        PROMPT,
        &[],
        &config,
        &NOOP_UI,
    )
    .expect("loop result");
    assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
    let requests = server.finish();
    let events = std::fs::read_to_string(root.join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("event JSON"))
        .collect();
    (requests, events)
}

fn assert_line_shape(
    scenario: &Scenario,
    prefix: &str,
    suffix: &str,
    count: usize,
    first_message: &str,
    next_message: &str,
) -> usize {
    let guidance = guidance_line(first_message, "stdout")
        .or_else(|| guidance_line(first_message, "stderr"))
        .unwrap_or_else(|| panic!("{}: no guidance in {first_message}", scenario.name));
    assert!(
        guidance.contains("saved to ") && guidance.contains("/bash/") && guidance.contains(".log"),
        "{}: {guidance}",
        scenario.name
    );
    let (first, last, total, sed_first, sed_end) = parse_line_range(guidance);
    assert_eq!(total, count, "{}: {guidance}", scenario.name);
    assert_eq!(sed_first, first, "{}: {guidance}", scenario.name);
    assert!(first >= 1 && first <= last && last <= total);
    assert!(sed_end >= first && sed_end <= last);
    let line = |number: usize| Scenario::line_text(prefix, suffix, number);
    if first > 1 {
        assert!(
            first_message.contains(&line(first - 1)),
            "{}: line {} should be visible: {first_message}",
            scenario.name,
            first - 1
        );
    }
    if last < total {
        assert!(
            first_message.contains(&line(last + 1)),
            "{}: line {} should be visible: {first_message}",
            scenario.name,
            last + 1
        );
    }
    assert!(
        !first_message.contains(&line(first)),
        "{}: line {} should be omitted: {first_message}",
        scenario.name,
        first
    );
    assert!(
        !first_message.contains(&line(last)),
        "{}: line {} should be omitted: {first_message}",
        scenario.name,
        last
    );
    assert!(
        next_message.contains(&line(first)),
        "{}: reading the guidance must return line {}: {next_message}",
        scenario.name,
        first
    );
    sed_end - first + 1
}

#[test]
fn issue1416_loop_history_guidance_covers_five_output_shapes() {
    let scenarios = [
        Scenario {
            name: "stdout line-basis",
            command: "awk 'BEGIN { for (i = 1; i <= 1500; i++) printf \"history-out-%04d payload-payload\\n\", i }'".to_string(),
            shape: Shape::Lines {
                prefix: "history-out-".to_string(),
                suffix: " payload-payload".to_string(),
                count: 1500,
            },
        },
        Scenario {
            name: "stderr line-basis",
            command: "awk 'BEGIN { for (i = 1; i <= 1500; i++) printf \"history-err-%04d payload-payload\\n\", i }' >&2".to_string(),
            shape: Shape::Lines {
                prefix: "history-err-".to_string(),
                suffix: " payload-payload".to_string(),
                count: 1500,
            },
        },
        Scenario {
            name: "stdout byte-basis",
            command: "awk 'BEGIN { for (i = 0; i < 1900; i++) printf \"B\"; printf \"UNIQUE-MIDDLE-BYTES\"; for (i = 0; i < 28074; i++) printf \"C\" }'".to_string(),
            shape: Shape::ByteBasis {
                unique: "UNIQUE-MIDDLE-BYTES",
            },
        },
        Scenario {
            name: "both streams",
            command: "awk 'BEGIN { for (i = 1; i <= 1100; i++) printf \"both-out-%04d payloadxx\\n\", i }'; awk 'BEGIN { for (i = 1; i <= 1100; i++) printf \"both-err-%04d payloadxx\\n\", i }' >&2".to_string(),
            shape: Shape::BothStreams {
                out_prefix: "both-out-".to_string(),
                err_prefix: "both-err-".to_string(),
                suffix: " payloadxx".to_string(),
                count: 1100,
            },
        },
        Scenario {
            name: "long lines",
            command: format!(
                "awk 'BEGIN {{ for (i = 1; i <= 800; i++) printf \"longline-%04d {}\\n\", i }}'",
                "x".repeat(56)
            ),
            shape: Shape::Lines {
                prefix: "longline-".to_string(),
                suffix: format!(" {}", "x".repeat(56)),
                count: 800,
            },
        },
    ];

    for scenario in &scenarios {
        let (requests, events) = run_scenario(scenario);
        assert!(requests.len() >= 3, "{}: {requests:?}", scenario.name);
        let first_message = last_tool_content(&requests[1])
            .unwrap_or_else(|| panic!("{}: no first tool result", scenario.name));
        let next_message = last_tool_content(&requests[2])
            .unwrap_or_else(|| panic!("{}: no second tool result", scenario.name));
        assert!(
            first_message.len() <= 4_000,
            "{}: {} bytes",
            scenario.name,
            first_message.len()
        );
        assert!(
            next_message.len() <= 4_000,
            "{}: {} bytes",
            scenario.name,
            next_message.len()
        );
        assert!(
            first_message.contains("/bash/") && first_message.contains(".log"),
            "{}: saved path missing: {first_message}",
            scenario.name
        );
        let policy_events: Vec<&Value> = events
            .iter()
            .filter(|event| event["event"] == "runtime_bash_policy")
            .collect();
        assert!(
            !policy_events
                .iter()
                .any(|event| event["blocked"].as_bool() == Some(true)),
            "{}: {policy_events:?}",
            scenario.name
        );

        match &scenario.shape {
            Shape::Lines {
                prefix,
                suffix,
                count,
            } => {
                let read_lines = assert_line_shape(
                    scenario,
                    prefix,
                    suffix,
                    *count,
                    &first_message,
                    &next_message,
                );
                if scenario.name == "long lines" {
                    assert!(read_lines < 200, "{read_lines} lines requested");
                }
            }
            Shape::ByteBasis { unique } => {
                let guidance = guidance_line(&first_message, "stdout")
                    .unwrap_or_else(|| panic!("no byte guidance: {first_message}"));
                assert!(guidance.contains("; bytes "), "{guidance}");
                assert!(guidance.contains("are omitted above"), "{guidance}");
                assert!(guidance.contains("read them with tail -c +"), "{guidance}");
                assert!(guidance.contains(" | head -c "), "{guidance}");
                assert!(guidance.contains("or grep -n -o PATTERN "), "{guidance}");
                assert!(
                    !first_message.contains(unique),
                    "the byte-basis middle must be omitted: {first_message}"
                );
                assert!(
                    next_message.contains(unique),
                    "reading the byte range must return the omitted bytes: {next_message}"
                );
            }
            Shape::BothStreams {
                out_prefix,
                err_prefix,
                suffix,
                count,
            } => {
                let stdout_guidance = guidance_line(&first_message, "stdout")
                    .unwrap_or_else(|| panic!("no stdout guidance: {first_message}"));
                let stderr_guidance = guidance_line(&first_message, "stderr")
                    .unwrap_or_else(|| panic!("no stderr guidance: {first_message}"));
                assert!(
                    stdout_guidance.contains("001-stdout.log"),
                    "{stdout_guidance}"
                );
                assert!(
                    stderr_guidance.contains("002-stderr.log"),
                    "{stderr_guidance}"
                );
                let (first, last, total, _, _) = parse_line_range(stdout_guidance);
                assert_eq!(total, *count);
                assert!(first >= 1 && first <= last && last <= total);
                assert!(
                    !first_message.contains(&Scenario::line_text(out_prefix, suffix, first)),
                    "stdout omitted first line visible: {first_message}"
                );
                assert!(
                    next_message.contains(&Scenario::line_text(out_prefix, suffix, first)),
                    "stdout read must return line {first}: {next_message}"
                );
                let (err_first, err_last, err_total, _, _) = parse_line_range(stderr_guidance);
                assert_eq!(err_total, *count);
                assert!(err_first >= 1 && err_first <= err_last && err_last <= err_total);
                assert!(
                    !first_message.contains(&Scenario::line_text(err_prefix, suffix, err_first)),
                    "stderr omitted first line visible: {first_message}"
                );
            }
        }
    }
}

#[test]
fn issue1416_loop_runtime_policy_refuses_mutating_form_for_saved_output() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let initial = "awk 'BEGIN { for (i = 1; i <= 1500; i++) printf \"history-out-%04d payload-payload\\n\", i }'".to_string();
    let observed = Arc::new(Mutex::new(None::<String>));
    let observed_in_server = Arc::clone(&observed);
    let saved_path = Arc::new(Mutex::new(None::<String>));
    let saved_path_in_server = Arc::clone(&saved_path);
    let server = Server::spawn(move |index, request| match index {
        0 => bash_reply(&initial, "call-1416-first"),
        1 => {
            let content = last_tool_content(request).expect("tool result message");
            let line = guidance_line(&content, "stdout").expect("stdout guidance");
            let path = line
                .split_once("saved to ")
                .expect("saved path")
                .1
                .split_once(';')
                .expect("saved path terminator")
                .0
                .trim()
                .to_string();
            *saved_path_in_server.lock().expect("saved path") = Some(path.clone());
            let command = format!("sed -i '' 's/history-out/changed-out/' {path}");
            bash_reply(&command, "call-1416-mutate")
        }
        _ => {
            if let Some(path) = saved_path_in_server.lock().expect("saved path").as_deref() {
                let content = std::fs::read_to_string(path).unwrap_or_default();
                *observed_in_server.lock().expect("observed") = Some(content);
            }
            text_reply("done")
        }
    });
    let config = config_for(root, server.address);
    let mut client = client_from_config(&config, false).expect("client");
    let outcome = run_session_with_outcome_with_ui(
        client.as_mut(),
        &mut SessionSnapshot::new(),
        PROMPT,
        &[],
        &config,
        &NOOP_UI,
    )
    .expect("loop result");
    assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
    let requests = server.finish();
    assert!(requests.len() >= 3, "{requests:?}");
    let blocked_message = last_tool_content(&requests[2]).expect("blocked tool result");
    assert!(
        blocked_message.contains("bash_path_confinement_error"),
        "{blocked_message}"
    );
    assert!(
        blocked_message
            .contains("saved command output is read-only: use cat, head, tail, sed -n 'A,Bp', grep or wc, optionally joined by |"),
        "{blocked_message}"
    );
    let events: Vec<Value> = std::fs::read_to_string(root.join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("event JSON"))
        .collect();
    let blocked: Vec<&Value> = events
        .iter()
        .filter(|event| {
            event["event"] == "runtime_bash_policy"
                && event["blocked"].as_bool() == Some(true)
                && event["policy_error_kind"] == "bash_path_confinement_error"
        })
        .collect();
    assert_eq!(blocked.len(), 1, "{events:?}");
    assert!(
        blocked[0]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("saved command output is read-only")),
        "{}",
        blocked[0]
    );
    let observed = observed.lock().expect("observed").clone();
    let content = observed.expect("saved file must still exist during the run");
    assert!(content.contains("history-out-0001"), "{content}");
    assert!(!content.contains("changed-out"), "{content}");
}

fn run_with_responder<F>(responder: F) -> (Vec<Value>, Vec<Value>)
where
    F: Fn(usize, &Value) -> String + Send + 'static,
{
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let server = Server::spawn(responder);
    let config = config_for(root, server.address);
    let mut client = client_from_config(&config, false).expect("client");
    let outcome = run_session_with_outcome_with_ui(
        client.as_mut(),
        &mut SessionSnapshot::new(),
        PROMPT,
        &[],
        &config,
        &NOOP_UI,
    )
    .expect("loop result");
    assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
    let requests = server.finish();
    let events = std::fs::read_to_string(root.join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("event JSON"))
        .collect();
    (requests, events)
}

fn multi_bash_reply(calls: &[(&str, &str)]) -> String {
    let tool_calls: Vec<Value> = calls
        .iter()
        .map(|(command, id)| {
            json!({
                "id": id,
                "type": "function",
                "function": {
                    "name": "Bash",
                    "arguments": json!({"command": command}).to_string(),
                },
            })
        })
        .collect();
    json!({
        "id": "chatcmpl-1416",
        "object": "chat.completion",
        "model": MODEL,
        "created": 1_790_000_000,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "", "tool_calls": tool_calls},
            "finish_reason": "stop",
        }],
        "usage": {"prompt_tokens": 20_000, "completion_tokens": 5},
    })
    .to_string()
}

fn read_after_failure(initial: &str, stream: &'static str) -> (Vec<Value>, Vec<Value>) {
    let initial = initial.to_string();
    run_with_responder(move |index, request| match index {
        0 => bash_reply(&initial, "call-fail-0"),
        1 => {
            let content = last_tool_content(request).expect("tool result message");
            let line = guidance_line(&content, stream)
                .unwrap_or_else(|| panic!("no {stream} guidance in {content}"));
            bash_reply(&command_from_guidance(line), "call-fail-read")
        }
        _ => text_reply("done"),
    })
}

fn assert_failure_read(requests: &[Value], stream: &str, prefix: &str, suffix: &str, count: usize) {
    assert!(requests.len() >= 3, "{requests:?}");
    let first = last_tool_content(&requests[1]).expect("first failure result");
    assert!(first.len() <= 4_000, "{} bytes", first.len());
    let line =
        guidance_line(&first, stream).unwrap_or_else(|| panic!("no {stream} guidance in {first}"));
    let (first_omitted, last_omitted, total, _, _) = parse_line_range(line);
    assert_eq!(total, count, "{line}");
    let read_back = last_tool_content(&requests[2]).expect("read result");
    assert!(read_back.len() <= 4_000, "{} bytes", read_back.len());
    let target = Scenario::line_text(prefix, suffix, first_omitted);
    assert!(read_back.contains(&target), "{read_back}");
    assert!(
        !first.lines().any(|stored| stored == target),
        "omitted line visible in first message: {first}"
    );
    if first_omitted > 1 {
        assert!(
            first.contains(&Scenario::line_text(prefix, suffix, first_omitted - 1)),
            "{first}"
        );
    }
    if last_omitted < total {
        assert!(
            first.contains(&Scenario::line_text(prefix, suffix, last_omitted + 1)),
            "{first}"
        );
    }
}

#[test]
fn issue1416_loop_failure_guidance_covers_stderr_stdout_and_multiline_summary() {
    let stderr_command = r#"awk 'BEGIN { for (i = 1; i <= 1500; i++) printf "fail-err-%04d payload-payload\n", i; exit 1 }' >&2"#;
    let (requests, _) = read_after_failure(stderr_command, "stderr");
    assert_failure_read(&requests, "stderr", "fail-err-", " payload-payload", 1_500);

    let stdout_command = r#"awk 'BEGIN { for (i = 1; i <= 1500; i++) printf "fail-out-%04d payload-payload\n", i; exit 1 }'"#;
    let (requests, _) = read_after_failure(stdout_command, "stdout");
    assert_failure_read(&requests, "stdout", "fail-out-", " payload-payload", 1_500);

    let summary_command = r#"awk 'BEGIN { for (i = 1; i <= 1500; i++) printf "fail-sum-%04d error payload-payload\n", i; exit 1 }'"#;
    let (requests, _) = read_after_failure(summary_command, "stdout");
    assert_failure_read(
        &requests,
        "stdout",
        "fail-sum-",
        " error payload-payload",
        1_500,
    );
    let first = last_tool_content(&requests[1]).expect("failure result");
    assert!(first.contains("outcome: CommandFailed"), "{first}");
    assert!(first.contains("summary: fail-sum-0001"), "{first}");
}

#[test]
fn issue1416_loop_failure_with_both_streams_reads_both_back() {
    let initial = r#"awk 'BEGIN { for (i = 1; i <= 1000; i++) printf "fail-both-out-%04d payloadxx\n", i }'; awk 'BEGIN { for (i = 1; i <= 1000; i++) printf "fail-both-err-%04d payloadxx\n", i }' >&2; exit 1"#.to_string();
    let queued = Arc::new(Mutex::new(Vec::<String>::new()));
    let queued_in_server = Arc::clone(&queued);
    let (requests, _) = run_with_responder(move |index, request| match index {
        0 => bash_reply(&initial, "call-fail-both-0"),
        1 => {
            let content = last_tool_content(request).expect("tool result message");
            let stdout_line = guidance_line(&content, "stdout").expect("stdout failure guidance");
            let stderr_line = guidance_line(&content, "stderr").expect("stderr failure guidance");
            let commands = vec![
                command_from_guidance(stdout_line),
                command_from_guidance(stderr_line),
            ];
            *queued_in_server.lock().expect("queued") = commands.clone();
            bash_reply(&commands[0], "call-fail-both-stdout")
        }
        2 => {
            let commands = queued_in_server.lock().expect("queued").clone();
            bash_reply(&commands[1], "call-fail-both-stderr")
        }
        _ => text_reply("done"),
    });
    assert!(requests.len() >= 4, "{requests:?}");
    let first = last_tool_content(&requests[1]).expect("first failure result");
    assert!(first.len() <= 4_000, "{} bytes", first.len());
    let stdout_line = guidance_line(&first, "stdout").expect("stdout guidance");
    let stderr_line = guidance_line(&first, "stderr").expect("stderr guidance");
    let (stdout_first, _, stdout_total, _, _) = parse_line_range(stdout_line);
    let (stderr_first, _, stderr_total, _, _) = parse_line_range(stderr_line);
    assert_eq!(stdout_total, 1_000);
    assert_eq!(stderr_total, 1_000);
    let stdout_read = last_tool_content(&requests[2]).expect("stdout read result");
    let stderr_read = last_tool_content(&requests[3]).expect("stderr read result");
    assert!(
        stdout_read.contains(&Scenario::line_text(
            "fail-both-out-",
            " payloadxx",
            stdout_first
        )),
        "{stdout_read}"
    );
    assert!(
        stderr_read.contains(&Scenario::line_text(
            "fail-both-err-",
            " payloadxx",
            stderr_first
        )),
        "{stderr_read}"
    );
    assert!(
        !first.contains(&Scenario::line_text(
            "fail-both-out-",
            " payloadxx",
            stdout_first
        )),
        "{first}"
    );
    assert!(
        !first.contains(&Scenario::line_text(
            "fail-both-err-",
            " payloadxx",
            stderr_first
        )),
        "{first}"
    );
}

#[test]
fn issue1416_loop_two_bash_calls_in_one_response_keep_their_own_spill_paths() {
    let first = r#"awk 'BEGIN { for (i = 1; i <= 1500; i++) printf "call-one-%04d payload-payload\n", i }'"#;
    let second = r#"awk 'BEGIN { for (i = 1; i <= 1500; i++) printf "call-two-%04d payload-payload\n", i }'"#;
    let (requests, _) = run_with_responder(move |index, _request| match index {
        0 => multi_bash_reply(&[(first, "call-bash-1"), (second, "call-bash-2")]),
        _ => text_reply("done"),
    });
    assert!(requests.len() >= 2, "{requests:?}");
    let messages: Vec<String> = requests[1]["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| {
            message["content"]
                .as_str()
                .expect("tool content")
                .to_string()
        })
        .collect();
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert!(messages[0].contains("call-one-0001"), "{}", messages[0]);
    assert!(!messages[0].contains("call-two-0001"), "{}", messages[0]);
    assert!(messages[1].contains("call-two-0001"), "{}", messages[1]);
    assert!(!messages[1].contains("call-one-0001"), "{}", messages[1]);
    let guidance_one = guidance_line(&messages[0], "stdout").expect("first guidance");
    let guidance_two = guidance_line(&messages[1], "stdout").expect("second guidance");
    assert!(guidance_one.contains("001-stdout.log"), "{guidance_one}");
    assert!(guidance_two.contains("002-stdout.log"), "{guidance_two}");
    assert_ne!(guidance_one, guidance_two);
}
