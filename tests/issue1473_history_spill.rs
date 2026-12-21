#![cfg(unix)]

//! Issue #1473: small Bash outputs (4,000-24,000 bytes) omitted by the
//! history layer are saved to the session spill directory and can be read
//! back through the guidance command.

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use commandagent::config::Config;
use commandagent::minimal_loop::loop_run::{RunStopReason, run_session_with_outcome_with_ui};
use commandagent::provider_cli;
use commandagent::providers::client_from_config;
use commandagent::sensitive_data::{
    REDACTED, SecretCatalog, install_scope, reset_scopes_for_tests,
};
use commandagent::state::SessionSnapshot;
use commandagent::tools::bash::{
    BashOutcome, BashOutcomeKind, format_outcome, run_structured_cancel_and_force,
    run_structured_cancel_and_force_with_spill,
};
use commandagent::tools::output_spill::{
    HISTORY_FILE_LIMIT, SESSION_FILE_LIMIT, SpillSave, SpillSkipReason, SpillStore, StreamKind,
};
use commandagent::tools::spill_history::tool_message;
use commandagent::tui::NOOP_UI;
use serde_json::{Value, json};

static SCOPE_LOCK: Mutex<()> = Mutex::new(());

struct ScopeReset;

impl Drop for ScopeReset {
    fn drop(&mut self) {
        reset_scopes_for_tests();
    }
}

const MODEL: &str = "issue-1473-fake-model";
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
        "id": "chatcmpl-1473",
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
        "id": "chatcmpl-1473",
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
        "12",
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

fn saved_guidance<'a>(content: &'a str, stream: &str) -> Option<&'a str> {
    let full = format!("[commandagent: full {stream} saved to ");
    let truncated = format!("[commandagent: truncated {stream} saved to ");
    content
        .lines()
        .find(|line| line.starts_with(&full) || line.starts_with(&truncated))
}

fn read_command_from_guidance(line: &str) -> String {
    let after = line
        .split_once("read them with ")
        .or_else(|| line.split_once("read it with "))
        .unwrap_or_else(|| panic!("no read command in {line}"))
        .1;
    after
        .split_once(" or ")
        .unwrap_or_else(|| panic!("no alternate command in {line}"))
        .0
        .trim()
        .to_string()
}

fn saved_path_from_guidance(line: &str) -> PathBuf {
    let path = line
        .split_once("saved to ")
        .unwrap_or_else(|| panic!("no saved path in {line}"))
        .1
        .split_once(';')
        .unwrap_or_else(|| panic!("no saved path terminator in {line}"))
        .0
        .trim()
        .trim_matches('\'');
    PathBuf::from(path)
}

fn parse_line_range(line: &str) -> (usize, usize, usize) {
    let range = line
        .split_once("; lines ")
        .unwrap_or_else(|| panic!("no lines phrase in {line}"))
        .1
        .split_once(" of ")
        .unwrap_or_else(|| panic!("no total in {line}"));
    let (first, last) = range
        .0
        .split_once('-')
        .unwrap_or_else(|| panic!("no line range in {line}"));
    let total = range
        .1
        .split_whitespace()
        .next()
        .expect("total")
        .parse()
        .expect("total number");
    (first.parse().unwrap(), last.parse().unwrap(), total)
}

fn parse_byte_range(line: &str) -> (usize, usize, usize) {
    let range = line
        .split_once("; bytes ")
        .unwrap_or_else(|| panic!("no bytes phrase in {line}"))
        .1
        .split_once(" of ")
        .unwrap_or_else(|| panic!("no total bytes in {line}"));
    let (start, end) = range
        .0
        .split_once('-')
        .unwrap_or_else(|| panic!("no byte range in {line}"));
    let total = range
        .1
        .split_whitespace()
        .next()
        .expect("total bytes")
        .parse()
        .expect("total bytes number");
    (start.parse().unwrap(), end.parse().unwrap(), total)
}

/// Builds content of exactly `size` bytes in lines of 50 bytes or less.
fn make_lines(size: usize, prefix: &str) -> (String, Vec<String>) {
    let mut out = String::with_capacity(size);
    let mut lines = Vec::new();
    let mut number = 1usize;
    while out.len() < size {
        let remaining = size - out.len();
        let (body_len, newline) = if remaining == 1 {
            (1, false)
        } else if remaining > 50 {
            (49, true)
        } else {
            (remaining - 1, true)
        };
        let head = format!("{prefix}-{number:04} ");
        let mut line = if body_len >= head.len() {
            head
        } else {
            head.chars().take(body_len).collect()
        };
        let pad = body_len.saturating_sub(line.len());
        line.push_str(&"x".repeat(pad));
        out.push_str(&line);
        if newline {
            out.push('\n');
        }
        lines.push(line);
        number += 1;
    }
    assert_eq!(out.len(), size, "line content size");
    (out, lines)
}

fn single_line_with_marker(size: usize, marker: &str) -> String {
    const OFFSET: usize = 1_600;
    assert!(OFFSET + marker.len() < size);
    format!(
        "{}{}{}",
        "a".repeat(OFFSET),
        marker,
        "b".repeat(size - OFFSET - marker.len())
    )
}

#[derive(Clone)]
enum ExpectedKind {
    Line,
    Byte { marker: String },
}

#[derive(Clone)]
struct ExpectedStream {
    stream: &'static str,
    kind: ExpectedKind,
}

struct CapturedRead {
    stream: &'static str,
    kind: ExpectedKind,
    guidance: String,
    path: PathBuf,
    file_content: String,
    file_count: usize,
    mode: u32,
}

struct Captured {
    first_message: String,
    commands: Vec<String>,
    reads: Vec<CapturedRead>,
}

fn run_loop_scenario(
    name: &str,
    files: Vec<(&str, String)>,
    command: String,
    expected: Vec<ExpectedStream>,
) -> (Vec<Value>, Vec<Value>, Captured) {
    let name = name.to_string();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    for (file, content) in &files {
        fs::write(root.join(file), content).expect("write fixture");
    }
    let captured = Arc::new(Mutex::new(Captured {
        first_message: String::new(),
        commands: Vec::new(),
        reads: Vec::new(),
    }));
    let captured_in_server = Arc::clone(&captured);
    let expected_in_server = expected.clone();
    let initial = command.clone();
    let name_in_server = name.clone();
    let server = Server::spawn(move |index, request| match index {
        0 => bash_reply(&initial, "call-1473-first"),
        1 => {
            let content = last_tool_content(request).expect("tool result message");
            let mut reads = Vec::new();
            let mut commands = Vec::new();
            for expected in &expected_in_server {
                let line = saved_guidance(&content, expected.stream).unwrap_or_else(|| {
                    panic!(
                        "{name_in_server}: no {} guidance in {content}",
                        expected.stream
                    )
                });
                let path = saved_path_from_guidance(line);
                let file_content = fs::read_to_string(&path).unwrap_or_else(|error| {
                    panic!("{name_in_server}: read {}: {error}", path.display())
                });
                let file_count = fs::read_dir(path.parent().expect("bash dir"))
                    .expect("read bash dir")
                    .count();
                let mode = fs::symlink_metadata(&path)
                    .expect("metadata")
                    .permissions()
                    .mode()
                    & 0o777;
                commands.push(read_command_from_guidance(line));
                reads.push(CapturedRead {
                    stream: expected.stream,
                    kind: expected.kind.clone(),
                    guidance: line.to_string(),
                    path,
                    file_content,
                    file_count,
                    mode,
                });
            }
            {
                let mut captured = captured_in_server.lock().expect("captured");
                captured.first_message = content;
                captured.commands = commands.clone();
                captured.reads = reads;
            }
            bash_reply(&commands[0], "call-1473-read-0")
        }
        2 => {
            let commands = captured_in_server
                .lock()
                .expect("captured")
                .commands
                .clone();
            if commands.len() > 1 {
                bash_reply(&commands[1], "call-1473-read-1")
            } else {
                text_reply("done")
            }
        }
        3 => {
            let commands = captured_in_server
                .lock()
                .expect("captured")
                .commands
                .clone();
            if commands.len() > 2 {
                bash_reply(&commands[2], "call-1473-read-2")
            } else {
                text_reply("done")
            }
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
    let events = fs::read_to_string(root.join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("event JSON"))
        .collect();
    let captured = Arc::try_unwrap(captured)
        .unwrap_or_else(|_| panic!("captured arc"))
        .into_inner()
        .expect("captured");
    (requests, events, captured)
}

#[test]
fn issue1473_loop_small_history_spill_covers_sizes_and_shapes() {
    let mut scenarios = Vec::new();

    // success stdout, 4,100 bytes, line basis.
    let (content, lines) = make_lines(4_100, "ok-out");
    scenarios.push((
        "success stdout 4100",
        vec![("out.txt", content.clone())],
        "cat out.txt".to_string(),
        vec![ExpectedStream {
            stream: "stdout",
            kind: ExpectedKind::Line,
        }],
        Some(content),
        Some(lines),
    ));

    // failure stderr, 8,000 bytes, line basis.
    let (content, lines) = make_lines(8_000, "fail-err");
    scenarios.push((
        "failure stderr 8000",
        vec![("err.txt", content.clone())],
        "cat err.txt >&2; exit 1".to_string(),
        vec![ExpectedStream {
            stream: "stderr",
            kind: ExpectedKind::Line,
        }],
        Some(content),
        Some(lines),
    ));

    // failure stdout, 23,950 bytes, line basis.
    let (content, lines) = make_lines(23_950, "fail-out");
    scenarios.push((
        "failure stdout 23950",
        vec![("out.txt", content.clone())],
        "cat out.txt; exit 1".to_string(),
        vec![ExpectedStream {
            stream: "stdout",
            kind: ExpectedKind::Line,
        }],
        Some(content),
        Some(lines),
    ));

    // failure both streams, 24,000 bytes each, line basis.
    let (out, _out_lines) = make_lines(24_000, "both-out");
    let (err, _err_lines) = make_lines(24_000, "both-err");
    scenarios.push((
        "failure both 24000",
        vec![("out.txt", out.clone()), ("err.txt", err.clone())],
        "cat out.txt; cat err.txt >&2; exit 1".to_string(),
        vec![
            ExpectedStream {
                stream: "stdout",
                kind: ExpectedKind::Line,
            },
            ExpectedStream {
                stream: "stderr",
                kind: ExpectedKind::Line,
            },
        ],
        Some(format!("{out}\n{err}")),
        None,
    ));

    // one line with no newline, 8,000 bytes, byte basis.
    let marker = "UNIQUE-ONE-LINE-MARKER-1473";
    let one = single_line_with_marker(8_000, marker);
    scenarios.push((
        "one line 8000",
        vec![("one.txt", one.clone())],
        "cat one.txt".to_string(),
        vec![ExpectedStream {
            stream: "stdout",
            kind: ExpectedKind::Byte {
                marker: marker.to_string(),
            },
        }],
        Some(one),
        None,
    ));

    // first line long, second line short, 23,950 bytes, byte basis.
    let marker_two = "UNIQUE-LONG-FIRST-LINE-MARKER-1473";
    let second = "second-line-visible!\n";
    let first_len = 23_950 - 1 - second.len();
    let first_line = format!(
        "{}{}{}",
        "a".repeat(1_600),
        marker_two,
        "b".repeat(first_len - 1_600 - marker_two.len())
    );
    let two = format!("{first_line}\n{second}");
    assert_eq!(two.len(), 23_950);
    scenarios.push((
        "long first line 23950",
        vec![("two.txt", two.clone())],
        "cat two.txt".to_string(),
        vec![ExpectedStream {
            stream: "stdout",
            kind: ExpectedKind::Byte {
                marker: marker_two.to_string(),
            },
        }],
        Some(two),
        None,
    ));

    // multiline summary, 8,000 bytes, whole-text cut shape.
    let (content, lines) = make_lines(8_000, "error-multi");
    scenarios.push((
        "multiline summary 8000",
        vec![("multi.txt", content.clone())],
        "cat multi.txt; exit 1".to_string(),
        vec![ExpectedStream {
            stream: "stdout",
            kind: ExpectedKind::Line,
        }],
        Some(content),
        Some(lines),
    ));

    // 24,001 bytes: the tool layer truncates and saves exactly one file.
    let (content, lines) = make_lines(24_001, "big-out");
    scenarios.push((
        "big 24001",
        vec![("big.txt", content.clone())],
        "cat big.txt".to_string(),
        vec![ExpectedStream {
            stream: "stdout",
            kind: ExpectedKind::Line,
        }],
        Some(content),
        Some(lines),
    ));

    // Mixed large stdout (24,001 bytes) and small stderr (4,100 bytes).
    let (big, _big_lines) = make_lines(24_001, "mixed-big");
    let (small, _small_lines) = make_lines(4_100, "mixed-small");
    scenarios.push((
        "mixed big stdout and small stderr",
        vec![("big.txt", big.clone()), ("small.txt", small.clone())],
        "cat big.txt; cat small.txt >&2".to_string(),
        vec![
            ExpectedStream {
                stream: "stdout",
                kind: ExpectedKind::Line,
            },
            ExpectedStream {
                stream: "stderr",
                kind: ExpectedKind::Line,
            },
        ],
        Some(format!("{big}\n{small}")),
        None,
    ));

    // Ensure every required size and shape appears somewhere.
    for (name, files, command, expected, _content, _lines) in scenarios {
        let expected_streams: Vec<&str> = expected.iter().map(|item| item.stream).collect();
        let (requests, _events, captured) = run_loop_scenario(name, files, command, expected);
        assert!(
            requests.len() >= expected_streams.len() + 2,
            "{name}: {requests:?}"
        );
        let first_message = last_tool_content(&requests[1])
            .unwrap_or_else(|| panic!("{name}: no first tool result"));
        assert_eq!(first_message, captured.first_message, "{name}");
        assert!(
            first_message.len() <= 4_000,
            "{name}: {} bytes",
            first_message.len()
        );
        assert!(
            first_message.contains("/bash/") && first_message.contains(".log"),
            "{name}: saved path missing in {first_message}"
        );
        assert_eq!(
            captured.reads.len(),
            expected_streams.len(),
            "{name}: saved files"
        );
        for (index, read) in captured.reads.iter().enumerate() {
            assert_eq!(read.mode, 0o600, "{name}: mode of {}", read.path.display());
            assert_eq!(
                read.file_count,
                expected_streams.len(),
                "{name}: {} file(s) under bash/",
                read.file_count
            );
            let next_message = last_tool_content(&requests[2 + index])
                .unwrap_or_else(|| panic!("{name}: no read result for {}", read.stream));
            assert!(
                next_message.len() <= 4_000,
                "{name}: read result {} bytes",
                next_message.len()
            );
            match &read.kind {
                ExpectedKind::Line => {
                    let (first, last, total) = parse_line_range(&read.guidance);
                    let lines: Vec<&str> = read.file_content.lines().collect();
                    assert_eq!(total, lines.len(), "{name}: total lines");
                    assert!(
                        first >= 1 && first <= last && last <= total,
                        "{name}: {first}-{last} of {total}"
                    );
                    let last_line = lines[last - 1];
                    assert!(
                        !first_message.contains(last_line),
                        "{name}: omitted line {last} is visible: {last_line}"
                    );
                    if first <= total {
                        let first_line = lines[first - 1];
                        assert!(
                            !first_message.contains(first_line),
                            "{name}: omitted line {first} is visible: {first_line}"
                        );
                        assert!(
                            next_message.contains(first_line),
                            "{name}: reading {} must return line {first}: {next_message}",
                            read.stream
                        );
                    }
                    if last < total {
                        let after_last = lines[last];
                        assert!(
                            first_message.contains(after_last),
                            "{name}: line {} after the omitted range is not visible: {first_message}",
                            last + 1
                        );
                    }
                }
                ExpectedKind::Byte { marker } => {
                    let (start, end, total) = parse_byte_range(&read.guidance);
                    assert_eq!(
                        total,
                        read.file_content.len(),
                        "{name}: total bytes for {}",
                        read.stream
                    );
                    assert!(
                        start >= 1 && start <= end && end <= total,
                        "{name}: {start}-{end} of {total}"
                    );
                    assert!(
                        !first_message.contains(marker),
                        "{name}: omitted marker visible in {first_message}"
                    );
                    assert!(
                        next_message.contains(marker),
                        "{name}: reading {} must return the omitted bytes; guidance={}; command={}; read={next_message}",
                        read.stream,
                        read.guidance,
                        captured.commands[index]
                    );
                }
            }
        }
    }
}

fn workspace_store(label: &str) -> (tempfile::TempDir, PathBuf, SpillStore) {
    let temp = tempfile::tempdir().expect("tempdir");
    let ws = temp.path().join("ws");
    fs::create_dir_all(&ws).expect("workspace");
    let ws = ws.canonicalize().expect("canonical workspace");
    let store = SpillStore::with_root(
        &temp.path().join("spill"),
        label,
        false,
        SystemTime::now(),
        None,
    );
    (temp, ws, store)
}

fn run_bash_cmd(command: &str, ws: &Path, store: &SpillStore, timeout: Duration) -> BashOutcome {
    run_structured_cancel_and_force_with_spill(
        command,
        ws,
        false,
        timeout,
        || false,
        || false,
        store,
    )
    .expect("structured outcome")
}

fn history_message(outcome: &BashOutcome, store: &SpillStore, id: &str) -> String {
    let formatted = format_outcome(outcome);
    tool_message(store, "Bash", Some(id.to_string()), formatted).content
}

fn bash_file_count(store: &SpillStore) -> usize {
    store
        .bash_dir()
        .map(|dir| fs::read_dir(dir).expect("read bash dir").count())
        .unwrap_or(0)
}

fn write_fixture(ws: &Path, name: &str, content: &str) {
    fs::write(ws.join(name), content).expect("write fixture");
}

fn mode_of(path: &Path) -> u32 {
    fs::symlink_metadata(path)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777
}

fn exact_filler(size: usize) -> String {
    let mut out = "a\n".repeat(size / 2);
    if size % 2 == 1 {
        out.push('a');
    }
    assert_eq!(out.len(), size);
    out
}

fn outcome_at_formatted_len(target: usize, ws: &Path, store: &SpillStore) -> (BashOutcome, String) {
    let data = ws.join("data.txt");
    let mut size = target.saturating_sub(100);
    for _ in 0..12 {
        fs::write(&data, exact_filler(size)).expect("write data");
        let outcome = run_bash_cmd("cat data.txt", ws, store, Duration::from_secs(60));
        assert_eq!(outcome.kind, BashOutcomeKind::Success);
        let formatted = format_outcome(&outcome);
        if formatted.len() == target {
            return (outcome, formatted);
        }
        let delta = target as isize - formatted.len() as isize;
        size = (size as isize + delta).max(1) as usize;
    }
    panic!("could not reach formatted length {target}");
}

#[test]
fn issue1473_exact_formatted_budget_boundary_and_4001_saves() {
    let (_temp, ws, store) = workspace_store("sess-boundary-1473");
    for target in [3_000usize, 3_999, 4_000] {
        let (_outcome, formatted) = outcome_at_formatted_len(target, &ws, &store);
        let message = tool_message(
            &store,
            "Bash",
            Some(format!("call-boundary-{target}")),
            formatted.clone(),
        )
        .content;
        assert_eq!(message, formatted, "target {target}");
        assert!(message.len() <= 4_000, "target {target}");
        assert_eq!(bash_file_count(&store), 0, "target {target}");
    }

    let (outcome, formatted) = outcome_at_formatted_len(4_001, &ws, &store);
    assert_eq!(formatted.len(), 4_001);
    let message = tool_message(
        &store,
        "Bash",
        Some("call-boundary-4001".to_string()),
        formatted,
    )
    .content;
    assert!(message.len() <= 4_000, "{} bytes", message.len());
    let line =
        saved_guidance(&message, "stdout").unwrap_or_else(|| panic!("no guidance in {message}"));
    let path = saved_path_from_guidance(line);
    assert_eq!(bash_file_count(&store), 1);
    assert_eq!(fs::read_to_string(&path).unwrap(), outcome.stdout);
    assert_eq!(mode_of(&path), 0o600);
}

#[test]
fn issue1473_unomitted_stream_is_not_saved_and_reservation_omission_is_saved() {
    // small stdout, large stderr: only stderr is omitted and saved.
    let (_temp, ws, store) = workspace_store("sess-unomitted-a");
    let (small, _) = make_lines(100, "small-out");
    let (big, _) = make_lines(8_000, "big-err");
    write_fixture(&ws, "small.txt", &small);
    write_fixture(&ws, "big.txt", &big);
    let outcome = run_bash_cmd(
        "cat small.txt; cat big.txt >&2",
        &ws,
        &store,
        Duration::from_secs(60),
    );
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    let message = history_message(&outcome, &store, "call-unomitted-a");
    assert!(message.len() <= 4_000);
    assert!(saved_guidance(&message, "stderr").is_some(), "{message}");
    assert!(saved_guidance(&message, "stdout").is_none(), "{message}");
    assert!(message.contains(small.lines().next().unwrap()), "{message}");
    assert_eq!(bash_file_count(&store), 1);

    // large stdout, small stderr: only stdout is omitted and saved.
    let (_temp, ws, store) = workspace_store("sess-unomitted-b");
    let (big, _) = make_lines(8_000, "big-out");
    let (small, _) = make_lines(100, "small-err");
    write_fixture(&ws, "big.txt", &big);
    write_fixture(&ws, "small.txt", &small);
    let outcome = run_bash_cmd(
        "cat big.txt; cat small.txt >&2",
        &ws,
        &store,
        Duration::from_secs(60),
    );
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    let message = history_message(&outcome, &store, "call-unomitted-b");
    assert!(message.len() <= 4_000);
    assert!(saved_guidance(&message, "stdout").is_some(), "{message}");
    assert!(saved_guidance(&message, "stderr").is_none(), "{message}");
    assert!(message.contains(small.lines().next().unwrap()), "{message}");
    assert_eq!(bash_file_count(&store), 1);

    // stderr fits without the stdout guidance reservation, then becomes
    // omitted when that reservation is made.
    let (_temp, ws, store) = workspace_store("sess-unomitted-c");
    let (stdout, _) = make_lines(3_000, "res-out");
    let (stderr, _) = make_lines(1_850, "res-err");
    write_fixture(&ws, "out.txt", &stdout);
    write_fixture(&ws, "err.txt", &stderr);
    let outcome = run_bash_cmd(
        "cat out.txt; cat err.txt >&2",
        &ws,
        &store,
        Duration::from_secs(60),
    );
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    let message = history_message(&outcome, &store, "call-unomitted-c");
    assert!(message.len() <= 4_000);
    assert!(saved_guidance(&message, "stdout").is_some(), "{message}");
    assert!(saved_guidance(&message, "stderr").is_some(), "{message}");
    assert_eq!(bash_file_count(&store), 2);
}

const GUARD_NOTICE: &str = "[CommandAgent Guard Notice] The same command failed before and nothing has changed since (no edit, no workspace change, no successful command). Before retrying the same command, inspect root cause lines or modify code hypothesis.";

#[test]
fn issue1473_outcome_and_format_outcome_match_and_failure_notes_unchanged() {
    let (_temp, ws, store) = workspace_store("sess-outcome-1473");
    let (content, _) = make_lines(8_000, "same-out");
    write_fixture(&ws, "out.txt", &content);
    let outcome_with = run_bash_cmd("cat out.txt", &ws, &store, Duration::from_secs(60));
    let formatted_with = format_outcome(&outcome_with);
    let snapshot = (
        outcome_with.kind,
        outcome_with.status.clone(),
        outcome_with.stdout.clone(),
        outcome_with.stderr.clone(),
        outcome_with.summary.clone(),
    );
    let message = history_message(&outcome_with, &store, "call-outcome");
    assert!(saved_guidance(&message, "stdout").is_some(), "{message}");
    assert_eq!(format_outcome(&outcome_with), formatted_with);
    assert_eq!(
        (
            outcome_with.kind,
            outcome_with.status.clone(),
            outcome_with.stdout.clone(),
            outcome_with.stderr.clone(),
            outcome_with.summary.clone(),
        ),
        snapshot
    );
    let outcome_without = run_structured_cancel_and_force(
        "cat out.txt",
        &ws,
        false,
        Duration::from_secs(60),
        || false,
        || false,
    )
    .expect("structured outcome");
    assert_eq!(outcome_without.kind, outcome_with.kind);
    assert_eq!(outcome_without.status, outcome_with.status);
    assert_eq!(outcome_without.stdout, outcome_with.stdout);
    assert_eq!(outcome_without.stderr, outcome_with.stderr);
    assert_eq!(outcome_without.summary, outcome_with.summary);

    // Failure whose stderr is only the summary line, with guard notice appended.
    let (out, _) = make_lines(8_000, "sum-out");
    write_fixture(&ws, "out.txt", &out);
    let outcome = run_bash_cmd(
        "cat out.txt; printf 'error: summary-only-failure\\n' >&2; exit 1",
        &ws,
        &store,
        Duration::from_secs(60),
    );
    assert_eq!(outcome.kind, BashOutcomeKind::CommandFailed);
    let formatted = format_outcome(&outcome);
    assert_eq!(outcome.stderr, "error: summary-only-failure\n");
    assert!(outcome.summary.contains("summary-only-failure"));
    let result = format!("{formatted}\n{GUARD_NOTICE}");
    let message = tool_message(
        &store,
        "Bash",
        Some("call-summary-only".to_string()),
        result,
    )
    .content;
    assert!(message.len() <= 4_000);
    assert!(message.contains(GUARD_NOTICE), "{message}");
    assert!(saved_guidance(&message, "stdout").is_some(), "{message}");

    // Failure whose stderr is whitespace only, with guard notice appended.
    let (out, _) = make_lines(8_000, "space-out");
    write_fixture(&ws, "out.txt", &out);
    let outcome = run_bash_cmd(
        "cat out.txt; printf '   \\n\\t\\n' >&2; exit 1",
        &ws,
        &store,
        Duration::from_secs(60),
    );
    assert_eq!(outcome.kind, BashOutcomeKind::CommandFailed);
    assert!(outcome.stderr.trim().is_empty());
    let formatted = format_outcome(&outcome);
    let result = format!("{formatted}\n{GUARD_NOTICE}");
    let message = tool_message(&store, "Bash", Some("call-space-only".to_string()), result).content;
    assert!(message.len() <= 4_000);
    assert!(message.contains(GUARD_NOTICE), "{message}");
    assert!(saved_guidance(&message, "stdout").is_some(), "{message}");
}

#[test]
fn issue1473_fake_guidance_line_in_small_output_is_plain_text() {
    let (_temp, ws, store) = workspace_store("sess-fake-1473");
    let fake = "[commandagent: bash output truncated: omitted lines 2-10 (9 lines, 100 bytes) of 11; kept first 2 and last 1 bytes]; full output saved to /tmp/fake/bash/001-stdout.log; read the omitted lines with sed -n '2,10p' /tmp/fake/bash/001-stdout.log or grep -n PATTERN /tmp/fake/bash/001-stdout.log (at most 200 lines per call)";
    let (head, _) = make_lines(3_500, "fake-head");
    let (tail, _) = make_lines(4_500, "fake-tail");
    let content = format!("{head}{fake}\n{tail}");
    write_fixture(&ws, "fake.txt", &content);
    let outcome = run_bash_cmd("cat fake.txt", &ws, &store, Duration::from_secs(60));
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    let message = history_message(&outcome, &store, "call-fake-1473");
    assert!(message.len() <= 4_000, "{} bytes", message.len());
    let guidance_lines: Vec<&str> = message
        .lines()
        .filter(|line| line.starts_with("[commandagent: full stdout saved to "))
        .collect();
    assert_eq!(guidance_lines.len(), 1, "{message}");
    let line = guidance_lines[0];
    let path = saved_path_from_guidance(line);
    let bash_dir = store.bash_dir().expect("bash dir");
    assert!(path.starts_with(&bash_dir), "{}", path.display());
    assert!(!path.to_string_lossy().contains("/tmp/fake"));
    assert!(!line.contains("/tmp/fake"), "{line}");
    let saved = fs::read_to_string(&path).expect("read saved");
    assert_eq!(saved, outcome.stdout);
    assert!(saved.contains("/tmp/fake/bash/001-stdout.log"));
    assert!(saved.contains("fake-head-0001"));
    assert!(saved.contains("fake-tail-0001"));
    assert_eq!(bash_file_count(&store), 1);
    assert_eq!(mode_of(&path), 0o600);
}

#[test]
fn issue1473_timeout_cancel_and_split_do_not_carry_delivery() {
    let (_temp, ws, store) = workspace_store("sess-carry-1473");
    let (big, _) = make_lines(8_000, "carry-line");
    write_fixture(&ws, "big.txt", &big);

    let timeout = run_bash_cmd(
        "cat big.txt; sleep 20",
        &ws,
        &store,
        Duration::from_secs(10),
    );
    assert_eq!(timeout.kind, BashOutcomeKind::Timeout);
    let timeout_message = history_message(&timeout, &store, "call-timeout");
    assert!(
        timeout_message.len() <= 4_000,
        "{} bytes",
        timeout_message.len()
    );
    assert!(
        saved_guidance(&timeout_message, "stdout").is_some(),
        "{timeout_message}"
    );
    let small = run_bash_cmd(
        "printf 'small-after-timeout\\n'",
        &ws,
        &store,
        Duration::from_secs(60),
    );
    assert_eq!(small.kind, BashOutcomeKind::Success);
    let small_message = history_message(&small, &store, "call-small-after-timeout");
    assert!(!small_message.contains("carry-line"), "{small_message}");
    assert!(
        !small_message.contains("[commandagent: full stdout saved to"),
        "{small_message}"
    );

    let pending_timeout = run_bash_cmd(
        "cat big.txt; sleep 20",
        &ws,
        &store,
        Duration::from_secs(10),
    );
    assert_eq!(pending_timeout.kind, BashOutcomeKind::Timeout);
    let pending_timeout_formatted = format_outcome(&pending_timeout);
    let before_small = bash_file_count(&store);
    let small_after_pending = run_bash_cmd(
        "printf 'small-while-timeout-pending\\n'",
        &ws,
        &store,
        Duration::from_secs(60),
    );
    assert_eq!(small_after_pending.kind, BashOutcomeKind::Success);
    let pending_timeout_message = tool_message(
        &store,
        "Bash",
        Some("call-timeout-pending".to_string()),
        pending_timeout_formatted,
    )
    .content;
    assert!(
        pending_timeout_message.len() <= 4_000,
        "{} bytes",
        pending_timeout_message.len()
    );
    assert!(
        !pending_timeout_message.contains("[commandagent: full stdout saved to"),
        "{pending_timeout_message}"
    );
    assert_eq!(
        bash_file_count(&store),
        before_small,
        "{pending_timeout_message}"
    );

    let big_outcome = run_bash_cmd("cat big.txt", &ws, &store, Duration::from_secs(60));
    let big_formatted = format_outcome(&big_outcome);
    let cancelled = run_structured_cancel_and_force_with_spill(
        "sleep 1",
        &ws,
        false,
        Duration::from_secs(30),
        || true,
        || false,
        &store,
    )
    .expect("cancelled outcome");
    assert_eq!(cancelled.kind, BashOutcomeKind::Cancelled);
    let cancelled_message = tool_message(
        &store,
        "Bash",
        Some("call-cancelled".to_string()),
        big_formatted.clone(),
    )
    .content;
    assert!(
        cancelled_message.len() <= 4_000,
        "{} bytes",
        cancelled_message.len()
    );
    assert!(
        !cancelled_message.contains("[commandagent: full stdout saved to"),
        "{cancelled_message}"
    );
    assert_eq!(bash_file_count(&store), 1);

    let _big = run_bash_cmd("cat big.txt", &ws, &store, Duration::from_secs(60));
    let split_result = "combined_outcome: Success\nsegment 1 command: echo ok\noutcome: Success\nstatus: exit status: 0\nelapsed_ms: 1\nsummary: command succeeded\nstdout:\nok\nstderr:\n".to_string();
    let split_message = tool_message(
        &store,
        "Bash",
        Some("call-split".to_string()),
        split_result.clone(),
    )
    .content;
    assert_eq!(split_message, split_result);
    let next = run_bash_cmd(
        "printf 'after-split\\n'",
        &ws,
        &store,
        Duration::from_secs(60),
    );
    let next_message = history_message(&next, &store, "call-after-split");
    assert!(!next_message.contains("carry-line"), "{next_message}");
    let _big = run_bash_cmd("cat big.txt", &ws, &store, Duration::from_secs(60));
    let fresh = run_bash_cmd("cat big.txt", &ws, &store, Duration::from_secs(60));
    let fresh_message = history_message(&fresh, &store, "call-fresh-after-split");
    assert!(
        saved_guidance(&fresh_message, "stdout").is_some(),
        "{fresh_message}"
    );
}

#[test]
fn issue1473_history_save_limit_leaves_64_slots_for_big_and_kev() {
    assert_eq!(SESSION_FILE_LIMIT, 256);
    let (_temp, _ws, store) = workspace_store("sess-limit-1473");
    for index in 0..HISTORY_FILE_LIMIT {
        let saved = store.save_history_stream(StreamKind::Stdout, &format!("small-{index}\n"));
        assert!(
            matches!(saved, SpillSave::Saved(_)),
            "history save {index}: {saved:?}"
        );
    }
    assert_eq!(bash_file_count(&store), HISTORY_FILE_LIMIT);
    let over = store.save_history_stream(StreamKind::Stderr, "small-over\n");
    assert_eq!(over, SpillSave::Skipped(SpillSkipReason::SpillLimit));
    assert_eq!(bash_file_count(&store), HISTORY_FILE_LIMIT);
    let big = store.save_bash(StreamKind::Stdout, &"x".repeat(25_000));
    assert!(matches!(big, SpillSave::Saved(_)), "{big:?}");
    let kev = store.save_kev_blob("blob_1473", "kev-data\n");
    assert!(kev.is_some());
    assert_eq!(bash_file_count(&store), HISTORY_FILE_LIMIT + 1);
    assert_eq!(fs::read_dir(store.kev_dir().unwrap()).unwrap().count(), 1);
    assert_eq!(
        store.save_history_stream(StreamKind::Stdout, "again-small\n"),
        SpillSave::Skipped(SpillSkipReason::SpillLimit)
    );
}

#[test]
fn issue1473_small_history_spill_scrubs_bounds_ranges_and_secret_files() {
    let _lock = SCOPE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _reset = ScopeReset;
    reset_scopes_for_tests();
    let (_temp, ws, store) = workspace_store("sess-scrub-1473");
    let secret = "SYNTHETIC_1473_REGISTERED_SECRET_0123456789";
    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential("SYNTHETIC_1473_API_KEY", secret)
        .unwrap();
    install_scope(catalog, Some(&ws), None);
    let (head, _) = make_lines(1_000, "scrub-head");
    let (tail, _) = make_lines(7_000, "scrub-tail");
    let content = format!(
        "{head}line with {secret} inside\nline with sk-live0123456789abcdef token\nline with /Users/alice/project/data.txt path\n{tail}"
    );
    write_fixture(&ws, "out.txt", &content);
    let outcome = run_bash_cmd("cat out.txt", &ws, &store, Duration::from_secs(60));
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    assert!(!outcome.stdout.contains(secret));
    assert!(outcome.stdout.contains(REDACTED));
    let message = history_message(&outcome, &store, "call-scrub-1473");
    assert!(message.len() <= 4_000, "{} bytes", message.len());
    assert!(!message.contains(secret), "{message}");
    assert!(!message.contains("alice"), "{message}");
    assert!(!message.contains("sk-live0123456789abcdef"), "{message}");
    let line =
        saved_guidance(&message, "stdout").unwrap_or_else(|| panic!("no guidance in {message}"));
    let path = saved_path_from_guidance(line);
    assert_eq!(mode_of(&path), 0o600);
    let saved = fs::read_to_string(&path).expect("read saved");
    assert_eq!(saved, outcome.stdout);
    assert!(!saved.contains(secret));
    assert!(line.contains("; lines "), "{line}");
    assert!(!line.contains("; bytes "), "{line}");
    let (first, last, total) = parse_line_range(line);
    let saved_lines: Vec<&str> = saved.lines().collect();
    assert_eq!(total, saved_lines.len(), "{line}");
    assert!(first >= 1 && first <= last && last <= total, "{line}");
    assert!(
        !message.contains(saved_lines[first - 1]),
        "first omitted line visible: {line}"
    );
    assert!(
        !message.contains(saved_lines[last - 1]),
        "last omitted line visible: {line}"
    );

    // Scrub changes the number of newlines: ranges are not guessed.
    let (_temp, ws, store) = workspace_store("sess-newline-1473");
    let (head, _) = make_lines(3_000, "nl-head");
    let (tail, _) = make_lines(5_000, "nl-tail");
    let content = format!("{head}/Users/\n/x line\n{tail}");
    write_fixture(&ws, "out.txt", &content);
    let outcome = run_bash_cmd("cat out.txt", &ws, &store, Duration::from_secs(60));
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    let message = history_message(&outcome, &store, "call-newline-1473");
    assert!(message.len() <= 4_000, "{} bytes", message.len());
    let line =
        saved_guidance(&message, "stdout").unwrap_or_else(|| panic!("no guidance in {message}"));
    assert!(line.contains("part of it is omitted above"), "{line}");
    assert!(!line.contains("; lines "), "{line}");
    assert!(!line.contains("; bytes "), "{line}");
    let path = saved_path_from_guidance(line);
    assert_eq!(fs::read_to_string(&path).unwrap(), outcome.stdout);
    assert_eq!(bash_file_count(&store), 1);

    // Tail replacement lengths cancel out but the content changed: no end range.
    let (_temp, ws, store) = workspace_store("sess-cancel-tail-1473");
    let prefix_len = 8_000 - " sk- sk-xxxxxxxxxxxxxx".len();
    let content = format!("{} sk- sk-xxxxxxxxxxxxxx", "a".repeat(prefix_len));
    assert_eq!(content.len(), 8_000);
    write_fixture(&ws, "out.txt", &content);
    let outcome = run_bash_cmd("cat out.txt", &ws, &store, Duration::from_secs(60));
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    let message = history_message(&outcome, &store, "call-cancel-tail-1473");
    assert!(message.len() <= 4_000, "{} bytes", message.len());
    let line =
        saved_guidance(&message, "stdout").unwrap_or_else(|| panic!("no guidance in {message}"));
    assert!(line.contains("part of it is omitted above"), "{line}");
    assert!(!line.contains("; bytes "), "{line}");
    assert!(!message.contains("sk-"), "{message}");
    let path = saved_path_from_guidance(line);
    assert_eq!(fs::read_to_string(&path).unwrap(), outcome.stdout);
    assert_eq!(bash_file_count(&store), 1);
}

#[test]
fn issue1473_reading_saved_output_does_not_add_copies_and_grep_pattern_path_saves() {
    let temp = tempfile::tempdir_in("/tmp").expect("tempdir in /tmp");
    let ws = temp.path().join("ws");
    fs::create_dir_all(&ws).expect("workspace");
    let ws = ws.canonicalize().expect("canonical workspace");
    let store = SpillStore::with_root(
        &temp.path().join("spill"),
        "sess-read-1473",
        false,
        SystemTime::now(),
        None,
    );
    let saved_content = make_lines(8_000, "needle").0;
    let SpillSave::Saved(saved) = store.save_history_stream(StreamKind::Stdout, &saved_content)
    else {
        panic!("save history file");
    };
    let canonical = fs::canonicalize(&saved.path).expect("canonical saved");
    let mut variants = vec![saved.path.clone()];
    if canonical != saved.path {
        variants.push(canonical);
    }
    for path in &variants {
        let p = path.to_string_lossy();
        let commands = vec![
            format!("sed -n '1,200p' {p}"),
            format!("grep -n needle {p}"),
            format!("tail -c +1 {p} | head -c 5000"),
            format!("cd {} && sed -n '1,200p' {p}", ws.display()),
        ];
        for command in commands {
            assert_eq!(bash_file_count(&store), 1, "pre {command}");
            let outcome = run_bash_cmd(&command, &ws, &store, Duration::from_secs(60));
            assert_eq!(
                outcome.kind,
                BashOutcomeKind::Success,
                "{command}: {}",
                outcome.summary
            );
            assert!(
                outcome.stdout.len() > 4_000,
                "{command}: {} bytes",
                outcome.stdout.len()
            );
            let message = history_message(&outcome, &store, "call-read-saved-1473");
            assert!(message.len() <= 4_000, "{command}");
            assert_eq!(bash_file_count(&store), 1, "duplicated file for {command}");
            assert!(
                saved_guidance(&message, "stdout").is_none(),
                "{command}: {message}"
            );
        }
    }

    let p = variants[0].to_string_lossy().to_string();
    let mut src = String::new();
    for index in 0..100 {
        src.push_str(&format!("match {index} {p}\n"));
    }
    write_fixture(&ws, "src", &src);
    let command = format!("grep -n {p} src");
    let outcome = run_bash_cmd(&command, &ws, &store, Duration::from_secs(60));
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    assert!(
        outcome.stdout.len() > 4_000,
        "{} bytes",
        outcome.stdout.len()
    );
    let message = history_message(&outcome, &store, "call-grep-pattern-1473");
    assert!(message.len() <= 4_000);
    assert_eq!(
        bash_file_count(&store),
        2,
        "a search pattern path must save normally: {message}"
    );
    assert!(saved_guidance(&message, "stdout").is_some(), "{message}");
}

fn long_store_root(temp: &tempfile::TempDir, components: usize, width: usize) -> PathBuf {
    let mut root = temp.path().to_path_buf();
    for index in 0..components {
        let component = char::from(b'a' + (index % 26) as u8)
            .to_string()
            .repeat(width);
        root = root.join(component);
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder.create(&root).expect("create long root");
    root
}

#[test]
fn issue1473_long_saved_path_stays_within_history_budget() {
    let temp = tempfile::tempdir().expect("tempdir");
    let ws = temp.path().join("ws");
    fs::create_dir_all(&ws).expect("workspace");
    let (content, _) = make_lines(8_000, "long-path");
    write_fixture(&ws, "out.txt", &content);

    let root = long_store_root(&temp, 3, 60);
    let store = SpillStore::with_root(&root, "sess-long-path", false, SystemTime::now(), None);
    assert!(store.bash_dir().is_some(), "long root must be usable");
    let outcome = run_bash_cmd("cat out.txt", &ws, &store, Duration::from_secs(60));
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    let message = history_message(&outcome, &store, "call-long-path");
    assert!(message.len() <= 4_000, "{} bytes", message.len());
    let line = saved_guidance(&message, "stdout")
        .unwrap_or_else(|| panic!("expected saved guidance in {message}"));
    let path = saved_path_from_guidance(line);
    assert_eq!(fs::read_to_string(&path).unwrap(), outcome.stdout);

    let extreme = long_store_root(&temp, 7, 100);
    let store = SpillStore::with_root(
        &extreme,
        "sess-extreme-path",
        false,
        SystemTime::now(),
        None,
    );
    assert!(store.bash_dir().is_some(), "extreme root must be usable");
    let outcome = run_bash_cmd("cat out.txt", &ws, &store, Duration::from_secs(60));
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    let message = history_message(&outcome, &store, "call-extreme-path");
    assert!(message.len() <= 4_000, "{} bytes", message.len());
    assert!(saved_guidance(&message, "stdout").is_none(), "{message}");
    assert_eq!(bash_file_count(&store), 0, "{message}");
}

#[test]
fn issue1473_hard_block_refusal_without_delivery_saves_nothing_and_adds_no_guidance() {
    let (_temp, _ws, store) = workspace_store("sess-hard-block-1473");
    let block = "[System-1 Guard BLOCKED (consecutive repeat_failure p=0.90, drift p=0.05, no file edits since last failure): Execution skipped to save time budget. You MUST either (1) inspect omitted context/source files or (2) apply a concrete code edit before re-running tests.]";
    let before = bash_file_count(&store);
    let message = tool_message(
        &store,
        "Bash",
        Some("call-hard-block".to_string()),
        block.to_string(),
    )
    .content;
    assert_eq!(message, block);
    assert!(!message.contains("[commandagent: full "), "{message}");
    assert!(!message.contains(".log"), "{message}");
    assert_eq!(bash_file_count(&store), before);
    assert_eq!(bash_file_count(&store), 0);
}

#[test]
fn issue1472_dropped_stream_shrunk_to_small_is_not_saved_as_pending() {
    let _lock = SCOPE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _reset = ScopeReset;
    reset_scopes_for_tests();
    let (_temp, ws, store) = workspace_store("sess-dropped-small-1472");
    let secret = format!("SEC1472_{}", "Q".repeat(16_000 - 8));
    assert_eq!(secret.len(), 16_000);
    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential("SYNTHETIC_1472_DROPPED", &secret)
        .unwrap();
    install_scope(catalog, Some(&ws), None);
    let mut stdout = String::new();
    for index in 0..600 {
        stdout.push_str(&format!("out-{index:05} {secret}\n"));
    }
    assert!(stdout.len() > 8 * 1024 * 1024);
    write_fixture(&ws, "out.txt", &stdout);
    let (stderr, _) = make_lines(5_000, "small-err");
    write_fixture(&ws, "err.txt", &stderr);

    let outcome = run_bash_cmd(
        "cat out.txt; cat err.txt >&2",
        &ws,
        &store,
        Duration::from_secs(60),
    );
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    assert!(!outcome.stdout.contains(&secret));
    assert!(
        outcome.stdout.len() > 4_000 && outcome.stdout.len() <= 24_000,
        "{} bytes",
        outcome.stdout.len()
    );
    let message = history_message(&outcome, &store, "call-dropped-small-1472");
    assert!(message.len() <= 4_000, "{} bytes", message.len());

    assert_eq!(
        bash_file_count(&store),
        1,
        "only the other normal small stream must be saved"
    );
    let dropped_guidance = message
        .lines()
        .find(|line| line.starts_with("[commandagent: truncated stdout output not saved: "))
        .unwrap_or_else(|| panic!("missing dropped stream guidance in {message}"));
    assert!(!dropped_guidance.contains("full"), "{dropped_guidance}");
    assert!(!dropped_guidance.contains("lines "), "{dropped_guidance}");
    assert!(!dropped_guidance.contains("; bytes "), "{dropped_guidance}");
    assert!(
        !dropped_guidance.contains("original lines"),
        "{dropped_guidance}"
    );
    assert!(!dropped_guidance.contains("sed -n"), "{dropped_guidance}");
    assert!(!message.contains("full stdout"), "{message}");
    assert!(!message.contains("-stdout.log"), "{message}");

    let stderr_guidance = saved_guidance(&message, "stderr")
        .unwrap_or_else(|| panic!("missing normal stderr guidance in {message}"));
    assert!(
        stderr_guidance.contains("full stderr saved to "),
        "{stderr_guidance}"
    );
    let saved = saved_path_from_guidance(stderr_guidance);
    assert!(
        saved
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with("-stderr.log")),
        "{}",
        saved.display()
    );
    assert_eq!(fs::read_to_string(&saved).unwrap(), outcome.stderr);
}
