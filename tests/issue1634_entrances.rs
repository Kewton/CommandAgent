//! Issue #1634 through the binary: a project that already holds a Next.js
//! application, an explicit other profile, and a loopback fake provider.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

const MODEL: &str = "issue-1634-fake-model";
const PYPROJECT: &str = "[project]\nname = \"wc\"\nversion = \"0.1.0\"\nrequires-python = \">=3.9\"\n\n[project.scripts]\nwc = \"wc.main:main\"\n";
const SCRIPT: &str = r#"#!/usr/bin/env python3
import argparse
import sys


def main():
    parser = argparse.ArgumentParser(prog="wc")
    parser.add_argument("--name", default="wc")
    parser.add_argument("items", nargs="*")
    args = parser.parse_args()
    data = " ".join(args.items).strip() or sys.stdin.read().strip()
    print(f"{args.name}:{data}")


if __name__ == "__main__":
    main()
"#;
const README: &str = "# wc\n\n```console\n$ python3 src/wc/main.py hello\nwc:hello\n```\n";
const GOAL: &str = "Create a deterministic command line tool";

const CONTRACT: &str = r#"{"required_paths":["pyproject.toml","src/wc/main.py","README.md"],"required_capabilities":["input_output_contract"],"required_evidence":["implementation_artifact"],"required_obligations":["implementation"]}"#;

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
                        let mut recorded = requests.lock().unwrap();
                        let index = recorded.len();
                        recorded.push(body.clone());
                        drop(recorded);
                        responder(index, &body)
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

fn write_call(path: &str, content: &str, id: &str) -> Value {
    json!({
        "id": id,
        "type": "function",
        "function": {
            "name": "Write",
            "arguments": json!({"path": path, "content": content}).to_string(),
        }
    })
}

fn tool_reply(calls: Vec<Value>) -> String {
    json!({
        "id": "chatcmpl-1634",
        "object": "chat.completion",
        "model": MODEL,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "", "tool_calls": calls},
            "finish_reason": "tool_calls",
        }],
        "usage": {"prompt_tokens": 20, "completion_tokens": 5},
    })
    .to_string()
}

fn text_reply(content: &str) -> String {
    json!({
        "id": "chatcmpl-1634",
        "object": "chat.completion",
        "model": MODEL,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": content},
            "finish_reason": "stop",
        }],
        "usage": {"prompt_tokens": 20, "completion_tokens": 5},
    })
    .to_string()
}

/// A Next.js application that was in the folder before the run.
fn next_project(root: &Path) {
    let write = |rel: &str, content: &str| {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    };
    write(
        "package.json",
        "{\"scripts\":{\"build\":\"next build\"},\"dependencies\":{\"next\":\"15\"}}\n",
    );
    write(
        "src/app/page.tsx",
        "import Game from \"../components/Game\";\nexport default function Page() {\n  return <Game />;\n}\n",
    );
    write(
        "src/components/Game.tsx",
        "export default function Game() {\n  return <section>game</section>;\n}\n",
    );
    std::fs::create_dir_all(root.join("home")).unwrap();
}

struct Run {
    success: bool,
    output: String,
    events: Vec<Value>,
    requests: Vec<Value>,
}

fn run_cli(root: &Path, server: Server, extra: &[&str]) -> Run {
    let base_url = format!("http://{}/v1", server.address);
    let events_path = root.join(".commandagent/events.jsonl");
    let state_dir = root.join(".commandagent/state");
    let output = Command::new(env!("CARGO_BIN_EXE_commandagent"))
        .current_dir(root)
        .env("HOME", root.join("home"))
        .env("COMMANDAGENT_EVAL_EVENTS", &events_path)
        .env_remove("OPENAI_API_KEY")
        .args(["--no-preset", "--profile", "python-cli", "--cwd"])
        .arg(root)
        .arg("--state-dir")
        .arg(&state_dir)
        .args(["--provider", "openai-compatible", "--base-url", &base_url])
        .args(["--model", MODEL, "--planner-provider", "openai-compatible"])
        .args(["--planner-model", MODEL, "--chat-timeout-secs", "30"])
        .args(["--max-iterations", "8", "--yes", "--no-footer"])
        .args(extra)
        .output()
        .expect("commandagent output");
    let requests = server.finish();
    let events = std::fs::read_to_string(&events_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect();
    Run {
        success: output.status.success(),
        output: format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
        events,
        requests,
    }
}

/// Plans for the planner runs; the model writes the program, or only the
/// other files when `implement` is false.
fn server(implement: bool) -> Server {
    Server::spawn(move |_index, body| {
        let text = body["messages"].to_string();
        if text.contains("You are CommandAgent's ultra planner") {
            return text_reply(&format!(
                "goal: \"{GOAL}\"\nprofile: \"python-cli\"\nstyle: \"default\"\nintent: \"create\"\nphases:\n  - id: \"write-program\"\n    prompt: \"Write the program\"\n  - id: \"document-program\"\n    prompt: \"Document the program\"\n"
            ));
        }
        if text.contains("You are a deterministic planning component") {
            let mut paths = vec!["pyproject.toml", "README.md"];
            if implement {
                paths.push("src/wc/main.py");
            }
            return text_reply(
                &json!({
                    "goal": GOAL,
                    "steps": [{
                        "id": "write-program",
                        "kind": "implement",
                        "expected_result": "pass",
                        "instruction": "Write the program, pyproject.toml and README.md",
                        "expected_paths": paths,
                        "verify": ["python3 -m compileall -q src"],
                    }]
                })
                .to_string(),
            );
        }
        let answered = body["messages"]
            .as_array()
            .and_then(|messages| messages.last())
            .is_some_and(|message| message["role"] == "tool");
        if answered {
            return text_reply("done");
        }
        let mut calls = vec![
            write_call("pyproject.toml", PYPROJECT, "call-1634-manifest"),
            write_call("README.md", README, "call-1634-readme"),
        ];
        if implement {
            calls.push(write_call("src/wc/main.py", SCRIPT, "call-1634-program"));
        }
        tool_reply(calls)
    })
}

/// Runs one entrance in the project twice: with the program, which must pass,
/// and without it, where the runtime acceptance report itself must name the
/// missing implementation although the folder holds a Next.js page.
fn assert_entrance(extra: &[&str]) {
    for implement in [true, false] {
        let root = tempfile::tempdir().unwrap();
        next_project(root.path());
        let mut contract: Value = serde_json::from_str(CONTRACT).unwrap();
        if !implement {
            contract["required_paths"] = json!(["pyproject.toml", "README.md"]);
        }
        std::fs::write(root.path().join("contract.json"), contract.to_string()).unwrap();
        let run = run_cli(root.path(), server(implement), extra);
        let missing_reported = run.events.iter().any(|event| {
            event["missing_evidence"]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item == "implementation_artifact"))
        });
        assert!(!run.requests.is_empty(), "{}", run.output);
        assert_eq!(run.success, implement, "{}", run.output);
        assert_eq!(missing_reported, !implement, "{:#?}", run.events);
    }
}

#[test]
fn plan_run_reads_the_program_and_not_the_page() {
    assert_entrance(&["--plan-run", GOAL]);
}

#[test]
fn ultra_plan_run_reads_the_program_and_not_the_page() {
    assert_entrance(&["--ultra-plan-run", GOAL]);
}

#[test]
fn prompt_with_a_contract_without_a_profile_reads_the_run_profile() {
    assert_entrance(&[
        "--completion-contract-json",
        "contract.json",
        "--prompt",
        GOAL,
    ]);
}
