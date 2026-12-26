//! Issue #1601: the confirmed-run scope has one definition shared with the GUI
//! and the cards, the missing-approval next action is a typed value, and
//! headless runs without --yes keep refusing mutating tools.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use commandagent::tools::allow_policy::{
    AllowTarget, CONFIRMED_RUN_POLICY, ConfirmedScope, confirmed_run_targets,
    effective_confirmed_scope,
};
use commandagent::tui::boundary_shell::acceptance::NextAction;
use commandagent::tui::boundary_shell::locale::GateOneLocale;
use serde_json::{Value, json};

const MODEL: &str = "issue-1601-fake-model";

#[test]
fn confirmed_scope_definition_and_card_lines_cover_the_three_policies() {
    assert_eq!(CONFIRMED_RUN_POLICY, "read,write,bash:verify");
    assert_eq!(
        confirmed_run_targets(),
        BTreeSet::from([
            AllowTarget::Read,
            AllowTarget::Write,
            AllowTarget::BashVerify,
        ])
    );
    assert_eq!(
        effective_confirmed_scope(),
        ConfirmedScope::Targets(BTreeSet::from([
            AllowTarget::Read,
            AllowTarget::Write,
            AllowTarget::BashVerify,
        ]))
    );

    let full = ConfirmedScope::Targets(BTreeSet::from([
        AllowTarget::Read,
        AllowTarget::Write,
        AllowTarget::BashVerify,
    ]));
    for locale in [GateOneLocale::En, GateOneLocale::Ja] {
        let line = locale.granted_scope_line(&full);
        assert_eq!(line.lines().count(), 1, "{line}");
        assert!(line.contains("read"), "{line}");
        assert!(line.contains("write"), "{line}");
        assert!(line.contains("bash:verify"), "{line}");
    }
    let narrow = ConfirmedScope::Targets(BTreeSet::from([AllowTarget::Read, AllowTarget::Write]));
    for locale in [GateOneLocale::En, GateOneLocale::Ja] {
        let line = locale.granted_scope_line(&narrow);
        assert!(line.contains("read"), "{line}");
        assert!(line.contains("write"), "{line}");
        assert!(!line.contains("bash:verify"), "{line}");
    }
    let everything = ConfirmedScope::All;
    assert!(everything.allows(AllowTarget::BashVerify));
    let en_all = GateOneLocale::En.granted_scope_line(&everything);
    assert!(en_all.contains("all tools (--yes)"), "{en_all}");
    assert!(!en_all.contains("other commands are refused"), "{en_all}");
    let ja_all = GateOneLocale::Ja.granted_scope_line(&everything);
    assert!(ja_all.contains("すべてのツール（--yes）"), "{ja_all}");
    assert!(
        !ja_all.contains("その他のコマンドは拒否されます"),
        "{ja_all}"
    );
}

#[test]
fn approval_required_is_a_typed_next_action() {
    assert_eq!(NextAction::ApprovalRequired.as_str(), "approval_required");
    assert_eq!(NextAction::ElevatedModel.as_str(), "elevated_model");
}

struct Server {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<Vec<Value>>,
}

impl Server {
    fn spawn() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        listener.set_nonblocking(true).expect("nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let requests = Arc::new(Mutex::new(Vec::new()));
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
                let (head, body) = read_request(&mut stream);
                let first_line = head.lines().next().unwrap_or_default().to_ascii_lowercase();
                let path = first_line.split_whitespace().nth(1).unwrap_or_default();
                let reply =
                    if first_line.starts_with("post ") && path.ends_with("/chat/completions") {
                        let index = {
                            let mut recorded = requests.lock().unwrap();
                            let index = recorded.len();
                            recorded.push(body.clone());
                            index
                        };
                        if index == 0 {
                            tool_reply()
                        } else {
                            text_reply("done")
                        }
                    } else if path.ends_with("/models") {
                        json!({"object": "list", "data": [{"id": MODEL}]}).to_string()
                    } else {
                        "{}".to_string()
                    };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .expect("response");
                stream.flush().expect("flush");
            }
            Arc::try_unwrap(requests)
                .expect("single owner")
                .into_inner()
                .unwrap()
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

fn read_request(stream: &mut TcpStream) -> (String, Value) {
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
        let head = String::from_utf8_lossy(&data[..end]).to_string();
        let length = head
            .to_ascii_lowercase()
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        if data.len() >= end + 4 + length {
            let body = if length == 0 {
                Value::Null
            } else {
                serde_json::from_slice(&data[end + 4..end + 4 + length]).expect("request JSON")
            };
            return (head, body);
        }
    }
}

fn tool_reply() -> String {
    json!({
        "id": "chatcmpl-1601",
        "object": "chat.completion",
        "model": MODEL,
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "id": "call-1601-write",
                    "type": "function",
                    "function": {
                        "name": "Write",
                        "arguments": json!({"path": "src/answer.txt", "content": "ok\n"}).to_string(),
                    }
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {"prompt_tokens": 20, "completion_tokens": 5},
    })
    .to_string()
}

fn text_reply(content: &str) -> String {
    json!({
        "id": "chatcmpl-1601",
        "object": "chat.completion",
        "model": MODEL,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": content},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 20, "completion_tokens": 5},
    })
    .to_string()
}

fn run_headless(root: &Path, address: SocketAddr, extra: &[&str]) -> std::process::Output {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    let home = tempfile::Builder::new()
        .prefix("issue1601-home-")
        .tempdir_in(&scratch)
        .unwrap();
    let state = root.join("state");
    let base_url = format!("http://{address}/v1");
    let mut command = Command::new(env!("CARGO_BIN_EXE_commandagent"));
    command
        .current_dir(root)
        .env("HOME", home.path())
        .env("LC_ALL", "ja_JP.UTF-8")
        .env_remove("OPENAI_API_KEY")
        .args([
            "--no-preset",
            "--cwd",
            root.to_str().unwrap(),
            "--state-dir",
            state.to_str().unwrap(),
            "--provider",
            "openai-compatible",
            "--base-url",
            &base_url,
            "--model",
            MODEL,
            "--planner-provider",
            "openai-compatible",
            "--planner-model",
            MODEL,
            "--chat-timeout-secs",
            "30",
            "--max-iterations",
            "4",
            "--no-footer",
            "--prompt",
            "Create src/answer.txt",
        ])
        .args(extra);
    command.output().expect("commandagent output")
}

#[test]
fn headless_without_yes_or_allow_still_refuses_write() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    let server = Server::spawn();
    let output = run_headless(&root, server.address, &[]);
    let requests = server.finish();
    let text = String::from_utf8_lossy(&output.stdout).to_string()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{text}");
    assert!(
        text.contains("approval required for Write"),
        "headless refusal changed: {text}"
    );
    assert!(!requests.is_empty(), "provider was never called: {text}");
    assert!(
        !root.join("src/answer.txt").exists(),
        "headless run without --yes wrote the file: {text}"
    );
}

#[test]
fn headless_with_yes_behaves_as_before() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    let server = Server::spawn();
    let output = run_headless(&root, server.address, &["--yes"]);
    let requests = server.finish();
    let text = String::from_utf8_lossy(&output.stdout).to_string()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}");
    assert!(requests.len() >= 2, "{text}");
    assert_eq!(
        std::fs::read_to_string(root.join("src/answer.txt")).unwrap(),
        "ok\n"
    );
}
