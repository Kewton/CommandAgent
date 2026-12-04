//! Issue #1171: `compatible_reasoning_replay` as a preset key.
//!
//! These measurements run the real binary against a loopback Chat Completions
//! stand-in bound to `127.0.0.1`, so the preset key, the resolution precedence,
//! and the client wiring are all on the path under test:
//!
//! - `compatible_reasoning_replay = true` replays the provider's reasoning block
//!   on the next turn in both non-streaming and `stream = "on"` SSE modes;
//! - an unset or `false` declaration carries nothing, and two off runs are
//!   byte-identical after the workspace root is normalized;
//! - a non-empty `COMMANDAGENT_COMPATIBLE_REASONING_REPLAY` wins over the preset,
//!   including a false value, while an empty one falls back to the preset;
//! - an invalid value and a `true` without any `openai-compatible` role fail
//!   configuration resolution without echoing the value.
//!
//! Every child runs in its own temporary HOME, workspace, and state dir with a
//! cleared environment; the parent only launches it and reads what was sent.

#![cfg(unix)]

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

const REPLAY_ENV: &str = "COMMANDAGENT_COMPATIBLE_REASONING_REPLAY";
const BLOCK_TEXT: &str = "preset-replay-1171";
const PRESET: &str = "thinking";

/// One child run: its verdict, its streams, the root it ran under, and the exact
/// request bodies the fake received in arrival order.
struct Outcome {
    success: bool,
    stderr: String,
    root: String,
    bodies: Vec<String>,
}

impl Outcome {
    fn normalized(&self, body: &str) -> String {
        body.replace(&self.root, "<ROOT>")
    }
}

// ---------------------------------------------------------------- fake provider

/// A loopback Chat Completions stand-in. The first reply asks for a `Read` tool
/// call so a second turn follows; the second is the final answer. A request that
/// asks for streaming is answered with SSE, otherwise with one JSON body.
struct Server {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: JoinHandle<Vec<String>>,
}

impl Server {
    fn spawn() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        listener.set_nonblocking(true).expect("nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let mut seen = Vec::new();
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
                let body = read_request_body(&mut stream);
                let text = String::from_utf8_lossy(&body).to_string();
                let streaming = text.contains("\"stream\":true");
                let turn = seen.len();
                seen.push(text);
                let (content_type, reply) = if streaming {
                    ("text/event-stream", sse_reply(turn))
                } else {
                    ("application/json", json_reply(turn))
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .expect("response");
                stream.flush().expect("flush");
            }
            seen
        });
        Self {
            address,
            stop,
            handle,
        }
    }

    fn url(&self) -> String {
        format!("http://{}/v1", self.address)
    }

    fn finish(self) -> Vec<String> {
        self.stop.store(true, Ordering::SeqCst);
        self.handle.join().expect("server thread")
    }
}

fn read_request_body(stream: &mut TcpStream) -> Vec<u8> {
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

/// The complete reasoning block the non-streamed reply carries; the streamed
/// pieces assemble to exactly this text.
fn block() -> String {
    format!(r#"{{"type":"reasoning.text","text":"{BLOCK_TEXT}","format":"unknown","index":0}}"#)
}

fn tool_call() -> &'static str {
    r#"{"id":"call_1","type":"function","function":{"name":"Read","arguments":"{\"path\":\"notes.md\"}"}}"#
}

fn json_reply(turn: usize) -> String {
    if turn == 0 {
        format!(
            r#"{{"id":"c-1","model":"m-1","choices":[{{"index":0,"message":{{"role":"assistant","content":"","tool_calls":[{}],"reasoning_details":[{}]}},"finish_reason":"tool_calls"}}],"usage":{{"prompt_tokens":5,"completion_tokens":1}}}}"#,
            tool_call(),
            block()
        )
    } else {
        r#"{"id":"c-2","model":"m-1","choices":[{"index":0,"message":{"role":"assistant","content":"done"},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":1}}"#.to_string()
    }
}

fn sse_reply(turn: usize) -> String {
    if turn == 0 {
        format!(
            "data: {{\"choices\":[{{\"delta\":{{\"reasoning_details\":[{{\"type\":\"reasoning.text\",\"text\":\"{BLOCK_TEXT}\",\"format\":\"unknown\",\"index\":0}}]}}}}]}}\n\n\
             data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"call_1\",\"function\":{{\"name\":\"Read\",\"arguments\":\"{{\\\"path\\\":\\\"notes.md\\\"}}\"}}}}]}}}}]}}\n\n\
             data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}],\"usage\":{{\"prompt_tokens\":5,\"completion_tokens\":1}}}}\n\n\
             data: [DONE]\n\n"
        )
    } else {
        "data: {\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":1}}\n\n\
         data: [DONE]\n\n"
            .to_string()
    }
}

// ---------------------------------------------------------------- child runner

/// Runs `commandagent` in a fresh workspace whose `[preset.thinking]` is
/// `preset`, with `replay_env` applied only when given. The provider is the
/// loopback `openai-compatible` server.
fn run_with_server(preset: &str, replay_env: Option<&OsStr>) -> Outcome {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    write_preset(workspace.path(), preset);
    let server = Server::spawn();
    let url = server.url();
    let root = workspace
        .path()
        .canonicalize()
        .expect("canonical root")
        .to_string_lossy()
        .to_string();

    let output = child(
        workspace.path(),
        home.path(),
        replay_env,
        &[
            "--provider",
            "openai-compatible",
            "--base-url",
            &url,
            "--api",
            "chat-completions",
            "--model",
            "m-1",
            "--num-predict",
            "500",
            "--preset",
            PRESET,
            "--chat-retries",
            "0",
            "--chat-timeout-secs",
            "30",
            "--prompt",
            "inspect notes",
        ],
    );
    let bodies = server.finish();
    Outcome {
        success: output.status.success(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        root,
        bodies,
    }
}

/// Runs `commandagent` for a configuration that must fail before any request.
fn run_expecting_config_error(preset: &str, replay_env: Option<&OsStr>, args: &[&str]) -> Outcome {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    write_preset(workspace.path(), preset);
    let root = workspace
        .path()
        .canonicalize()
        .expect("canonical root")
        .to_string_lossy()
        .to_string();
    let output = child(workspace.path(), home.path(), replay_env, args);
    Outcome {
        success: output.status.success(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        root,
        bodies: Vec::new(),
    }
}

fn write_preset(root: &Path, preset: &str) {
    let directory = root.join(".commandagent");
    std::fs::create_dir_all(&directory).expect("config dir");
    std::fs::write(
        directory.join("config.toml"),
        format!("[preset.{PRESET}]\n{preset}"),
    )
    .expect("config");
}

fn child(
    workspace: &Path,
    home: &Path,
    replay_env: Option<&OsStr>,
    extra: &[&str],
) -> std::process::Output {
    let cwd = workspace.to_string_lossy().to_string();
    let state = home.join("state");
    let state = state.to_string_lossy().to_string();
    let mut command = Command::new(env!("CARGO_BIN_EXE_commandagent"));
    command
        .env_clear()
        .current_dir(workspace)
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("COMMANDAGENT_EVAL_EVENTS", home.join("events.jsonl"))
        .args(["--cwd", &cwd])
        .args(["--state-dir", &state])
        .args(["--sandbox", "auto", "--yes"])
        .args(extra);
    if let Some(value) = replay_env {
        command.env(REPLAY_ENV, value);
    }
    command.output().expect("binary")
}

fn assert_replayed(outcome: &Outcome) {
    assert!(outcome.success, "the run failed:\n{}", outcome.stderr);
    assert_eq!(outcome.bodies.len(), 2, "one request per turn");
    let second = &outcome.bodies[1];
    assert!(
        second.contains(BLOCK_TEXT) && second.contains("reasoning_details"),
        "the second turn replays the block: {second}"
    );
    assert!(
        !outcome.bodies[0].contains(BLOCK_TEXT),
        "the first turn has nothing to replay"
    );
}

fn assert_not_replayed(outcome: &Outcome) {
    assert!(outcome.success, "the run failed:\n{}", outcome.stderr);
    assert_eq!(outcome.bodies.len(), 2, "one request per turn");
    for body in &outcome.bodies {
        assert!(
            !body.contains(BLOCK_TEXT)
                && !body.contains("reasoning_details")
                && !body.contains("reasoning_content"),
            "no reasoning member is sent: {body}"
        );
    }
}

// ---------------------------------------------------------------- measurements

#[test]
fn preset_true_replays_non_streaming() {
    assert_replayed(&run_with_server(
        "compatible_reasoning_replay = true\n",
        None,
    ));
}

#[test]
fn preset_true_replays_over_sse_when_stream_is_on() {
    let outcome = run_with_server(
        "compatible_reasoning_replay = true\nstream = \"on\"\n",
        None,
    );
    assert_replayed(&outcome);
    assert!(
        outcome.bodies[0].contains("\"stream\":true"),
        "the first request asked for SSE: {}",
        outcome.bodies[0]
    );
}

#[test]
fn unset_and_false_carry_nothing_and_are_byte_identical() {
    let unset = run_with_server("model = \"m-1\"\n", None);
    let false_run = run_with_server("compatible_reasoning_replay = false\n", None);
    assert_not_replayed(&unset);
    assert_not_replayed(&false_run);
    let unset_bodies = unset
        .bodies
        .iter()
        .map(|body| unset.normalized(body))
        .collect::<Vec<_>>();
    let false_bodies = false_run
        .bodies
        .iter()
        .map(|body| false_run.normalized(body))
        .collect::<Vec<_>>();
    assert_eq!(
        unset_bodies, false_bodies,
        "off runs are byte-identical after the root is normalized"
    );
}

#[test]
fn a_non_empty_environment_value_wins_over_the_preset() {
    // A false environment value beats a true preset.
    assert_not_replayed(&run_with_server(
        "compatible_reasoning_replay = true\n",
        Some(OsStr::new("0")),
    ));
    // A true environment value turns a false or absent preset on.
    assert_replayed(&run_with_server(
        "compatible_reasoning_replay = false\n",
        Some(OsStr::new("1")),
    ));
    assert_replayed(&run_with_server(
        "model = \"m-1\"\n",
        Some(OsStr::new("on")),
    ));
    // An exactly empty environment value falls back to the preset.
    assert_replayed(&run_with_server(
        "compatible_reasoning_replay = true\n",
        Some(OsStr::new("")),
    ));
}

/// Issue #1171 review: a value that is set but not an on-word is an explicit
/// choice and wins over the preset. Whitespace-only and non-UTF-8 bytes are off,
/// so a true preset is suppressed instead of replayed.
#[test]
fn whitespace_and_non_utf8_environment_values_suppress_a_true_preset() {
    for value in [OsStr::new("   "), OsStr::new("\t")] {
        assert_not_replayed(&run_with_server(
            "compatible_reasoning_replay = true\n",
            Some(value),
        ));
    }
    let invalid_utf8 = OsStr::from_bytes(&[0xFF]);
    assert_not_replayed(&run_with_server(
        "compatible_reasoning_replay = true\n",
        Some(invalid_utf8),
    ));
}

/// Runs `--doctor --json --offline` and returns the parsed report.
fn run_doctor_json(preset: &str, replay_env: Option<&OsStr>, args: &[&str]) -> serde_json::Value {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    write_preset(workspace.path(), preset);
    let mut full = vec!["--doctor", "--json", "--offline"];
    full.extend_from_slice(args);
    let output = child(workspace.path(), home.path(), replay_env, &full);
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "doctor JSON: {error}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn replay_check(report: &serde_json::Value) -> &serde_json::Value {
    report["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|check| check["id"] == "config.compatible_reasoning_replay")
        .expect("a replay check")
}

#[test]
fn doctor_reports_an_env_request_without_a_compatible_role_as_not_applied() {
    let report = run_doctor_json(
        "model = \"m-1\"\n",
        Some(OsStr::new("on")),
        &["--provider", "ollama", "--model", "m-1", "--preset", PRESET],
    );
    let check = replay_check(&report);
    assert_eq!(check["details"]["enabled"], false, "{check}");
    assert_eq!(check["details"]["source"], "env", "{check}");
    assert_eq!(check["details"]["requested"], true, "{check}");
    assert_eq!(
        check["details"]["reason"], "no openai-compatible role",
        "{check}"
    );
    assert!(check["message"].as_str().unwrap().contains("not applied"));
}

#[test]
fn doctor_reports_the_responses_api_as_not_applied() {
    let report = run_doctor_json(
        "model = \"m-1\"\n",
        Some(OsStr::new("on")),
        &[
            "--provider",
            "openai-compatible",
            "--base-url",
            "http://127.0.0.1:9/v1",
            "--api",
            "responses",
            "--model",
            "m-1",
            "--preset",
            PRESET,
        ],
    );
    let check = replay_check(&report);
    assert_eq!(check["details"]["enabled"], false, "{check}");
    assert_eq!(check["details"]["source"], "env", "{check}");
    assert_eq!(check["details"]["reason"], "responses api", "{check}");
}

#[test]
fn invalid_values_and_missing_roles_fail_without_echoing() {
    let secret = "SECRET-1171-echo";
    let invalid = run_expecting_config_error(
        &format!("compatible_reasoning_replay = \"{secret}\"\n"),
        None,
        &[
            "--provider",
            "openai-compatible",
            "--base-url",
            "http://127.0.0.1:9/v1",
            "--model",
            "m-1",
            "--preset",
            PRESET,
            "--prompt",
            "x",
        ],
    );
    assert!(!invalid.success, "{}", invalid.stderr);
    assert!(
        invalid.stderr.contains("expects true or false"),
        "{}",
        invalid.stderr
    );
    assert!(!invalid.stderr.contains(secret), "{}", invalid.stderr);

    let no_role = run_expecting_config_error(
        "compatible_reasoning_replay = true\n",
        None,
        &[
            "--provider",
            "ollama",
            "--model",
            "m-1",
            "--preset",
            PRESET,
            "--prompt",
            "x",
        ],
    );
    assert!(!no_role.success, "{}", no_role.stderr);
    assert!(
        no_role
            .stderr
            .contains("requires at least one openai-compatible role"),
        "{}",
        no_role.stderr
    );
}
