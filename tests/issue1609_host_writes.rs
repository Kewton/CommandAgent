//! Issue #1609: `--allow` without `write` must stop CommandAgent's own
//! workspace mutations. These headless tests drive the real binary against a
//! loopback OpenAI-compatible endpoint; no real provider is contacted.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

#[path = "support/exec_fixture.rs"]
mod exec_fixture;

#[path = "support/pty_wait.rs"]
#[allow(dead_code, reason = "shared PTY wait helpers; this test uses a subset")]
mod pty_wait;

const MODEL: &str = "issue-1609-model";

struct ScratchWorkspace {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl std::ops::Deref for ScratchWorkspace {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.root
    }
}

fn scratch_workspace(label: &str) -> ScratchWorkspace {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/scratch/issue1609-host-writes");
    std::fs::create_dir_all(&base).unwrap();
    let dir = tempfile::Builder::new()
        .prefix(label)
        .tempdir_in(&base)
        .expect("scratch workspace");
    let root = dir.path().to_path_buf();
    std::fs::create_dir_all(root.join("home")).unwrap();
    ScratchWorkspace { _dir: dir, root }
}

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

fn request_text(body: &Value) -> String {
    body.get("messages")
        .and_then(Value::as_array)
        .map(|messages| {
            messages
                .iter()
                .filter_map(|message| message.get("content").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn openai_text(content: &str) -> String {
    json!({
        "id": "chatcmpl-1609",
        "object": "chat.completion",
        "model": MODEL,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": content},
            "finish_reason": "stop",
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5},
    })
    .to_string()
}

struct Run {
    success: bool,
    stdout: String,
    stderr: String,
    summary: Option<Value>,
    events: Vec<Value>,
    requests: Vec<Value>,
}

fn run_cli(workspace: &Path, server: Server, args: &[&str]) -> Run {
    let base_url = format!("http://{}/v1", server.address);
    let events_path = workspace.join(".commandagent/events.jsonl");
    let state_dir = workspace.join(".commandagent/state");
    let mut command = Command::new(env!("CARGO_BIN_EXE_commandagent"));
    command
        .current_dir(workspace)
        .env("HOME", workspace.join("home"))
        .env("LC_ALL", "C")
        .env("COMMANDAGENT_EVAL_EVENTS", &events_path)
        .env_remove("OPENAI_API_KEY")
        .args([
            "--no-preset",
            "--cwd",
            workspace.to_str().unwrap(),
            "--state-dir",
            state_dir.to_str().unwrap(),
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
            "--chat-retries",
            "0",
            "--chat-timeout-secs",
            "15",
            "--no-footer",
            "--offline",
            "--summary-json",
        ])
        .args(args);
    let output = command.output().expect("commandagent output");
    let requests = server.finish();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let summary = stdout
        .lines()
        .rev()
        .find(|line| line.trim_start().starts_with('{'))
        .and_then(|line| serde_json::from_str::<Value>(line).ok());
    let events = std::fs::read_to_string(&events_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect();
    Run {
        success: output.status.success(),
        stdout,
        stderr,
        summary,
        events,
        requests,
    }
}

fn events_of<'a>(run: &'a Run, name: &str) -> Vec<&'a Value> {
    run.events
        .iter()
        .filter(|event| event.get("event").and_then(Value::as_str) == Some(name))
        .collect()
}

const PYTHON_STEP_PLAN: &str = r#"{"goal":"Scaffold a Python CLI","steps":[{"id":"scaffold","kind":"setup","expected_result":"pass","instruction":"Create pyproject.toml and src/app/main.py for the CLI","expected_paths":["pyproject.toml","src/app/main.py"],"verify":[]}]}"#;

#[test]
fn headless_plan_run_read_only_names_scope_and_blocks_python_scaffold() {
    let workspace = scratch_workspace("plan-run");
    let server = Server::spawn(|_, body| {
        if request_text(body).contains("Create a step plan for this task:") {
            openai_text(PYTHON_STEP_PLAN)
        } else {
            openai_text("I cannot create files while writes are refused.")
        }
    });
    let run = run_cli(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "python-cli",
            "--max-iterations",
            "2",
            "--plan-run",
            "Create a small Python CLI",
        ],
    );
    assert!(
        !run.success,
        "a refused required write must not report success\nstdout: {}\nstderr: {}\nevents: {:#?}",
        run.stdout, run.stderr, run.events
    );
    assert!(
        !workspace.join("pyproject.toml").exists(),
        "pyproject.toml must not be scaffolded under --allow read"
    );
    assert!(
        !workspace.join("src/app/main.py").exists(),
        "entrypoint must not be scaffolded under --allow read"
    );
    let suppressed = events_of(&run, "host_write_suppressed");
    assert!(!suppressed.is_empty(), "{:#?}", run.events);
    let pyproject = suppressed
        .iter()
        .find(|event| event["path"] == "pyproject.toml")
        .unwrap_or_else(|| panic!("no pyproject.toml event: {suppressed:#?}"));
    assert_eq!(pyproject["operation"], "write");
    assert_eq!(pyproject["trigger"], "scaffold");
    assert_eq!(pyproject["allow_scope"], "read");
    assert!(
        events_of(&run, "setup_scaffold_completed").is_empty(),
        "no scaffold completion event may be recorded for a refused scaffold"
    );
    let stop = events_of(&run, "tui_command_stop")
        .into_iter()
        .last()
        .unwrap_or_else(|| panic!("no tui_command_stop: {:#?}", run.events));
    let stop_reason = stop["stop_reason"].as_str().unwrap_or_default();
    assert!(
        stop_reason.contains("--allow read"),
        "headless --plan-run stop reason must name the scope: {stop_reason}"
    );
    assert_eq!(stop["status"], "failed", "{stop}");
    let summary = run.summary.as_ref().unwrap_or_else(|| {
        panic!(
            "no summary JSON\nstdout: {}\nstderr: {}",
            run.stdout, run.stderr
        )
    });
    assert_ne!(summary["assurance"], "full", "{summary}");
    assert!(
        summary["stop_reason"]
            .as_str()
            .unwrap_or_default()
            .contains("--allow read"),
        "{summary}"
    );
    assert!(
        run.requests.len() <= 6,
        "the refused run must stay bounded: {} provider requests",
        run.requests.len()
    );
}

#[test]
fn headless_cli_main_layout_read_only_keeps_legacy_entrypoint() {
    let workspace = scratch_workspace("cli-main-layout");
    let legacy = workspace.join("cli/main.py");
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    exec_fixture::stage(&legacy, Some(PYTHON_WORKSPACE_MAIN), "755");
    let legacy_bytes = std::fs::read(&legacy).unwrap();
    let server = Server::spawn(|_, body| {
        if request_text(body).contains("Create a step plan for this task:") {
            openai_text(PYTHON_STEP_PLAN)
        } else {
            openai_text("I cannot create files while writes are refused.")
        }
    });
    let run = run_cli(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "python-cli",
            "--max-iterations",
            "2",
            "--plan-run",
            "Create a small Python CLI",
        ],
    );
    assert!(
        !run.success,
        "a cli/main.py layout cannot finish full under --allow read:\nstdout: {}\nstderr: {}\nevents: {:#?}",
        run.stdout, run.stderr, run.events
    );
    assert_eq!(
        std::fs::read(&legacy).unwrap(),
        legacy_bytes,
        "existing cli/main.py must stay byte-identical"
    );
    assert!(!workspace.join("pyproject.toml").exists());
    assert!(!workspace.join("src/app/main.py").exists());
    let suppressed = events_of(&run, "host_write_suppressed");
    assert!(
        suppressed
            .iter()
            .any(|event| event["path"] == "pyproject.toml"),
        "{suppressed:#?}"
    );
    assert!(
        events_of(&run, "setup_scaffold_completed").is_empty(),
        "{:#?}",
        run.events
    );
    let stop = events_of(&run, "tui_command_stop")
        .into_iter()
        .last()
        .unwrap_or_else(|| panic!("no tui_command_stop: {:#?}", run.events));
    let stop_reason = stop["stop_reason"].as_str().unwrap_or_default();
    assert!(
        stop_reason.contains("--allow read"),
        "cli/main.py layout refusal must name the scope: {stop_reason}"
    );
}

const NEXTJS_ULTRA_PLAN: &str = "goal: \"Create a small Next.js app\"\nprofile: \"nextjs\"\nstyle: \"default\"\nintent: \"create\"\nphases:\n  - id: \"page-setup\"\n    prompt: \"Create the Next.js page\"\n  - id: \"finish\"\n    prompt: \"Finish and verify the Next.js app\"\n";

const NEXTJS_STEP_PLAN: &str = r#"{"goal":"Scaffold Next.js app","steps":[{"id":"scaffold","kind":"setup","expected_result":"pass","instruction":"Create the Next.js app shell","expected_paths":["package.json","src/app/page.tsx"],"verify":[]}]}"#;

fn nextjs_responder(_index: usize, body: &Value) -> String {
    let text = request_text(body);
    if text.contains("Create an UltraPlan YAML for this task") {
        openai_text(NEXTJS_ULTRA_PLAN)
    } else if text.contains("Create a step plan for this task") {
        openai_text(NEXTJS_STEP_PLAN)
    } else if text.contains("Execute exactly one StepPlan step") {
        openai_text("I cannot create files while writes are refused.")
    } else {
        openai_text("noted")
    }
}

#[test]
fn headless_ultra_plan_entries_read_only_block_nextjs_scaffold_and_stay_non_full() {
    for kind in ["run-ultra-plan", "ultra-plan-run"] {
        let workspace = scratch_workspace(&format!("nextjs-{kind}"));
        let plan_path = workspace.join("ultra-plan.yaml");
        std::fs::write(&plan_path, NEXTJS_ULTRA_PLAN).unwrap();
        let args: Vec<&str> = if kind == "run-ultra-plan" {
            vec![
                "--allow",
                "read",
                "--profile",
                "nextjs",
                "--max-iterations",
                "1",
                "--run-ultra-plan",
                plan_path.to_str().unwrap(),
            ]
        } else {
            vec![
                "--allow",
                "read",
                "--profile",
                "nextjs",
                "--max-iterations",
                "1",
                "--ultra-plan-run",
                "Create a small Next.js app",
            ]
        };
        let server = Server::spawn(nextjs_responder);
        let run = run_cli(&workspace, server, &args);
        assert!(
            !run.success,
            "variant {kind} must fail honestly\nstdout: {}\nstderr: {}\nevents: {:#?}",
            run.stdout, run.stderr, run.events
        );
        for path in [
            "package.json",
            "src/app/page.tsx",
            "src/app/layout.tsx",
            "next.config.js",
        ] {
            assert!(
                !workspace.join(path).exists(),
                "variant {kind} created {path} under --allow read"
            );
        }
        let suppressed = events_of(&run, "host_write_suppressed");
        assert!(
            suppressed
                .iter()
                .any(|event| event["path"] == "package.json"
                    && event["trigger"] == "scaffold"
                    && event["allow_scope"] == "read"),
            "variant {kind} missing package.json suppression: {suppressed:#?}"
        );
        assert!(
            events_of(&run, "setup_scaffold_completed").is_empty(),
            "variant {kind}: {:#?}",
            run.events
        );
        let summary = run
            .summary
            .as_ref()
            .unwrap_or_else(|| panic!("variant {kind} no summary: {}", run.stdout));
        assert_ne!(summary["assurance"], "full", "variant {kind}: {summary}");
        assert!(
            run.requests.len() <= 8,
            "variant {kind} did not stay bounded: {} requests",
            run.requests.len()
        );
    }
}

#[test]
fn headless_nextjs_scaffold_still_writes_when_write_scope_is_granted() {
    let variants: [(&str, Vec<&str>); 3] = [
        ("read-write", vec!["--allow", "read,write"]),
        ("yes", vec!["--yes"]),
        ("default", vec![]),
    ];
    for (label, extra) in variants {
        let workspace = scratch_workspace(&format!("nextjs-allowed-{label}"));
        let plan_path = workspace.join("ultra-plan.yaml");
        std::fs::write(&plan_path, NEXTJS_ULTRA_PLAN).unwrap();
        let args: Vec<&str> = extra
            .into_iter()
            .chain([
                "--profile",
                "nextjs",
                "--max-iterations",
                "1",
                "--run-ultra-plan",
                plan_path.to_str().unwrap(),
            ])
            .collect();
        let server = Server::spawn(nextjs_responder);
        let run = run_cli(&workspace, server, &args);
        assert!(
            events_of(&run, "host_write_suppressed").is_empty(),
            "{label}: {:#?}",
            run.events
        );
        assert!(
            workspace.join("package.json").is_file(),
            "{label} must keep host scaffold writes: stdout {}\nstderr {}",
            run.stdout,
            run.stderr
        );
    }
}

const PYTHON_WORKSPACE_PYPROJECT: &str = r#"[project]
name = "app"
version = "0.1.0"
requires-python = ">=3.9"

[project.scripts]
app = "app.main:main"
"#;
const PYTHON_WORKSPACE_MAIN: &str = r#"#!/usr/bin/env python3
import sys


def main() -> int:
    data = sys.stdin.read().strip() or "empty"
    print(f"app: {data}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
"#;
const PYTHON_WORKSPACE_PLAN: &str = "goal: \"Create a small Python CLI that reads stdin and prints output that changes with the input.\"\nprofile: \"python-cli\"\nstyle: \"default\"\nintent: \"create\"\nphases:\n  - id: \"cli-scaffold\"\n    prompt: \"Scaffold the Python CLI package\"\n  - id: \"cli-validation\"\n    prompt: \"Validate the Python CLI\"\n";
const PYTHON_FIX_RUN_PLAN: &str = r#"goal: "Fix the Python CLI entrypoint"
steps:
  - id: "verify-entrypoint"
    kind: "implement"
    expected_result: "pass"
    instruction: "Verify src/app/main.py is executable without changing its bytes"
    expected_paths:
      - "src/app/main.py"
    verify:
      - "test -x src/app/main.py"
"#;

fn openai_tool_call(name: &str, arguments: Value) -> String {
    json!({
        "id": "chatcmpl-1609-tool",
        "object": "chat.completion",
        "model": MODEL,
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "id": "call-1609",
                    "type": "function",
                    "function": {"name": name, "arguments": arguments.to_string()},
                }],
            },
            "finish_reason": "tool_calls",
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5},
    })
    .to_string()
}

fn last_message_is_tool_result(body: &Value) -> bool {
    body.get("messages")
        .and_then(Value::as_array)
        .and_then(|messages| messages.last())
        .and_then(|message| message.get("role"))
        .and_then(Value::as_str)
        == Some("tool")
}

fn python_workspace_responder(_index: usize, body: &Value) -> String {
    if last_message_is_tool_result(body) {
        openai_text("Verification complete.")
    } else {
        openai_tool_call("Read", json!({"path": "pyproject.toml"}))
    }
}

fn prepare_python_workspace(workspace: &Path, mode: &str) {
    let entrypoint = workspace.join("src/app/main.py");
    std::fs::create_dir_all(entrypoint.parent().unwrap()).unwrap();
    exec_fixture::stage(&entrypoint, Some(PYTHON_WORKSPACE_MAIN), mode);
    std::fs::write(workspace.join("pyproject.toml"), PYTHON_WORKSPACE_PYPROJECT).unwrap();
    std::fs::write(workspace.join("ultra-plan.yaml"), PYTHON_WORKSPACE_PLAN).unwrap();
}

#[cfg(unix)]
fn file_is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o111 != 0
}

fn run_python_workspace(label: &str, mode: &str, allow: &str) -> (ScratchWorkspace, Run) {
    let workspace = scratch_workspace(label);
    prepare_python_workspace(&workspace, mode);
    let plan_path = workspace.join("ultra-plan.yaml");
    let server = Server::spawn(python_workspace_responder);
    let run = run_cli(
        &workspace,
        server,
        &[
            "--allow",
            allow,
            "--profile",
            "python-cli",
            "--max-iterations",
            "1",
            "--run-ultra-plan",
            plan_path.to_str().unwrap(),
        ],
    );
    (workspace, run)
}

#[test]
fn complete_python_workspace_reaches_full_under_read_only() {
    let (workspace, run) = run_python_workspace("python-full-read", "755", "read");
    assert!(
        run.success,
        "already-complete python workspace must finish full:\nstdout: {}\nstderr: {}\nevents: {:#?}",
        run.stdout, run.stderr, run.events
    );
    assert!(
        events_of(&run, "host_write_suppressed").is_empty(),
        "{:#?}",
        run.events
    );
    let summary = run
        .summary
        .as_ref()
        .unwrap_or_else(|| panic!("no summary JSON: {}", run.stdout));
    assert_eq!(summary["assurance"], "full", "{summary}");
    assert_eq!(summary["status"], "completed", "{summary}");
    assert!(workspace.join("src/app/main.py").is_file());
    #[cfg(unix)]
    assert!(file_is_executable(&workspace.join("src/app/main.py")));
}

#[test]
fn read_only_chmod_refusal_names_scope_and_read_write_reaches_full() {
    let (workspace, run) = run_python_workspace("python-chmod-read", "644", "read");
    assert!(
        !run.success,
        "644 entrypoint must fail under read-only:\nstdout: {}\nstderr: {}\nevents: {:#?}",
        run.stdout, run.stderr, run.events
    );
    let suppressed = events_of(&run, "host_write_suppressed");
    assert!(
        suppressed.iter().any(|event| {
            event["operation"] == "chmod"
                && event["path"] == "src/app/main.py"
                && event["trigger"] == "entrypoint_chmod"
                && event["allow_scope"] == "read"
        }),
        "{suppressed:#?}"
    );
    let stop = events_of(&run, "tui_command_stop")
        .into_iter()
        .last()
        .unwrap_or_else(|| panic!("no tui_command_stop: {:#?}", run.events));
    let stop_reason = stop["stop_reason"].as_str().unwrap_or_default();
    assert!(
        stop_reason.contains("--allow read"),
        "chmod refusal must name the scope: {stop_reason}"
    );
    let summary = run
        .summary
        .as_ref()
        .unwrap_or_else(|| panic!("no summary JSON: {}", run.stdout));
    assert_ne!(summary["assurance"], "full", "{summary}");
    assert!(
        summary["stop_reason"]
            .as_str()
            .unwrap_or_default()
            .contains("--allow read")
    );
    #[cfg(unix)]
    assert!(!file_is_executable(&workspace.join("src/app/main.py")));

    let (workspace, run) = run_python_workspace("python-chmod-write", "644", "read,write");
    assert!(
        run.success,
        "read,write must allow chmod and finish full:\nstdout: {}\nstderr: {}\nevents: {:#?}",
        run.stdout, run.stderr, run.events
    );
    assert!(
        events_of(&run, "host_write_suppressed").is_empty(),
        "{:#?}",
        run.events
    );
    let summary = run
        .summary
        .as_ref()
        .unwrap_or_else(|| panic!("no summary JSON: {}", run.stdout));
    assert_eq!(summary["assurance"], "full", "{summary}");
    #[cfg(unix)]
    assert!(file_is_executable(&workspace.join("src/app/main.py")));
}

#[test]
fn fix_intent_read_only_chmod_refusal_names_scope() {
    let workspace = scratch_workspace("python-fix-read");
    prepare_python_workspace(&workspace, "644");
    std::fs::write(workspace.join("fix-plan.yaml"), PYTHON_FIX_RUN_PLAN).unwrap();
    let server = Server::spawn(python_workspace_responder);
    let run = run_cli(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "python-cli",
            "--intent",
            "fix",
            "--max-iterations",
            "1",
            "--run-plan",
            workspace.join("fix-plan.yaml").to_str().unwrap(),
        ],
    );
    assert!(
        !run.success,
        "fix intent must stay read-only:\nstdout: {}\nstderr: {}\nevents: {:#?}",
        run.stdout, run.stderr, run.events
    );
    assert!(
        events_of(&run, "host_write_suppressed")
            .iter()
            .any(|event| event["operation"] == "chmod" && event["path"] == "src/app/main.py"),
        "{:#?}",
        run.events
    );
    let stop = events_of(&run, "tui_command_stop")
        .into_iter()
        .last()
        .unwrap_or_else(|| panic!("no tui_command_stop: {:#?}", run.events));
    assert!(
        stop["stop_reason"]
            .as_str()
            .unwrap_or_default()
            .contains("--allow read"),
        "{stop}"
    );
    #[cfg(unix)]
    assert!(!file_is_executable(&workspace.join("src/app/main.py")));
}

#[test]
fn two_package_python_workspace_is_not_modified_under_read_only() {
    let workspace = scratch_workspace("python-two-packages");
    for package in ["alpha", "beta"] {
        let entrypoint = workspace.join(format!("src/{package}/main.py"));
        std::fs::create_dir_all(entrypoint.parent().unwrap()).unwrap();
        exec_fixture::stage(&entrypoint, Some(PYTHON_WORKSPACE_MAIN), "755");
    }
    std::fs::write(workspace.join("pyproject.toml"), PYTHON_WORKSPACE_PYPROJECT).unwrap();
    std::fs::write(workspace.join("ultra-plan.yaml"), PYTHON_WORKSPACE_PLAN).unwrap();
    let server = Server::spawn(python_workspace_responder);
    let run = run_cli(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "python-cli",
            "--max-iterations",
            "1",
            "--run-ultra-plan",
            workspace.join("ultra-plan.yaml").to_str().unwrap(),
        ],
    );
    assert!(
        !run.success,
        "two packages cannot be reported full: {}",
        run.stdout
    );
    assert!(
        events_of(&run, "host_write_suppressed").is_empty(),
        "{:#?}",
        run.events
    );
    for package in ["alpha", "beta"] {
        let entrypoint = workspace.join(format!("src/{package}/main.py"));
        assert_eq!(
            std::fs::read_to_string(&entrypoint).unwrap(),
            PYTHON_WORKSPACE_MAIN
        );
    }
}

const NEXTJS_WORK_PHASE_PLAN: &str = "goal: \"Create a Next.js app\"\nprofile: \"nextjs\"\nstyle: \"default\"\nintent: \"create\"\nphases:\n  - id: \"page-work\"\n    prompt: \"Build the page component\"\n  - id: \"finish-work\"\n    prompt: \"Confirm the page component\"\n";
const NEXTJS_PAGE_STEP_PLAN: &str = r#"{"goal":"Build the page component","steps":[{"id":"page-component","kind":"implement","expected_result":"pass","instruction":"Create src/app/page.tsx for the page","expected_paths":["src/app/page.tsx"],"verify":[]}]}"#;
const NEXTJS_NESTED_PAGE_STEP_PLAN: &str = r#"{"goal":"Build the nested page component","steps":[{"id":"nested-page-component","kind":"implement","expected_result":"pass","instruction":"Create web/src/app/page.js for the nested page","expected_paths":["web/src/app/page.js"],"verify":[]}]}"#;

fn nextjs_page_responder(
    step_plan: &'static str,
) -> impl Fn(usize, &Value) -> String + Send + 'static {
    move |_index, body| {
        let text = request_text(body);
        if text.contains("Create a step plan for this task") {
            openai_text(step_plan)
        } else if last_message_is_tool_result(body) {
            openai_text("Page component complete.")
        } else {
            openai_tool_call("Read", json!({"path": "ultra-plan.yaml"}))
        }
    }
}

#[test]
fn headless_nextjs_read_only_stop_reason_names_scope() {
    let workspace = scratch_workspace("nextjs-root-stop");
    std::fs::write(workspace.join("ultra-plan.yaml"), NEXTJS_WORK_PHASE_PLAN).unwrap();
    let server = Server::spawn(nextjs_page_responder(NEXTJS_PAGE_STEP_PLAN));
    let run = run_cli(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "nextjs",
            "--max-iterations",
            "1",
            "--run-ultra-plan",
            workspace.join("ultra-plan.yaml").to_str().unwrap(),
        ],
    );
    assert!(!run.success, "{}\n{}", run.stdout, run.stderr);
    assert!(
        events_of(&run, "host_write_suppressed")
            .iter()
            .any(|event| event["path"] == "src/app/page.tsx"),
        "{:#?}",
        run.events
    );
    let stop = events_of(&run, "tui_command_stop")
        .into_iter()
        .last()
        .unwrap_or_else(|| panic!("no tui_command_stop: {:#?}", run.events));
    let stop_reason = stop["stop_reason"].as_str().unwrap_or_default();
    assert!(
        stop_reason.contains("--allow read"),
        "Next.js refusal must name scope: {stop_reason}\n{:#?}",
        run.events
    );
    let summary = run
        .summary
        .as_ref()
        .unwrap_or_else(|| panic!("no summary JSON: {}", run.stdout));
    assert_ne!(summary["assurance"], "full", "{summary}");
}

#[test]
fn headless_nextjs_nested_web_read_only_names_scope_and_keeps_package() {
    let workspace = scratch_workspace("nextjs-nested-web");
    let web = workspace.join("web");
    std::fs::create_dir_all(web.join("src/app")).unwrap();
    let user_package = r#"{"name":"nested-web","scripts":{"dev":"next dev -p 4010"}}"#;
    std::fs::write(web.join("package.json"), user_package).unwrap();
    std::fs::write(workspace.join("ultra-plan.yaml"), NEXTJS_WORK_PHASE_PLAN).unwrap();
    let server = Server::spawn(nextjs_page_responder(NEXTJS_NESTED_PAGE_STEP_PLAN));
    let run = run_cli(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "nextjs",
            "--max-iterations",
            "1",
            "--run-ultra-plan",
            workspace.join("ultra-plan.yaml").to_str().unwrap(),
        ],
    );
    assert!(!run.success, "{}\n{}", run.stdout, run.stderr);
    assert_eq!(
        std::fs::read_to_string(web.join("package.json")).unwrap(),
        user_package
    );
    let suppressed = events_of(&run, "host_write_suppressed");
    assert!(
        suppressed.iter().any(|event| event["path"]
            .as_str()
            .is_some_and(|path| path.starts_with("web/"))),
        "{suppressed:#?}"
    );
    let stop = events_of(&run, "tui_command_stop")
        .into_iter()
        .last()
        .unwrap_or_else(|| panic!("no tui_command_stop: {:#?}", run.events));
    let stop_reason = stop["stop_reason"].as_str().unwrap_or_default();
    assert!(
        stop_reason.contains("--allow read"),
        "nested Next.js refusal must name scope: {stop_reason}\n{:#?}",
        run.events
    );
    let summary = run
        .summary
        .as_ref()
        .unwrap_or_else(|| panic!("no summary JSON: {}", run.stdout));
    assert_ne!(summary["assurance"], "full", "{summary}");
}

#[test]
fn headless_prompt_read_only_keeps_tool_and_host_writes_blocked() {
    let workspace = scratch_workspace("prompt");
    let server = Server::spawn(|_, body| {
        let text = request_text(body);
        if text.contains("Execute exactly one StepPlan step") {
            openai_text("done")
        } else {
            openai_text("No files were changed.")
        }
    });
    let run = run_cli(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "python-cli",
            "--max-iterations",
            "1",
            "--prompt",
            "Create a small Python CLI",
        ],
    );
    assert!(
        events_of(&run, "host_write_suppressed").is_empty(),
        "a read-only direct prompt has no host scaffold write: {:#?}",
        run.events
    );
    assert!(!workspace.join("pyproject.toml").exists());
    assert!(!workspace.join("src/app/main.py").exists());
    assert!(
        run.requests.len() <= 4,
        "the prompt run must stay bounded: {} requests",
        run.requests.len()
    );
}

fn repl_ultra_plan_text(text: &str) -> String {
    let (goal, profile, phase_prompt) = if text.contains("hello") {
        (
            "Create a hello report",
            "generic",
            "Set up the hello report",
        )
    } else {
        (
            "Create a small Python CLI",
            "python-cli",
            "Scaffold the Python CLI",
        )
    };
    format!(
        "goal: \"{goal}\"\nprofile: \"{profile}\"\nstyle: \"default\"\nintent: \"create\"\nphases:\n  - id: \"phase-1\"\n    prompt: \"{phase_prompt}\"\n  - id: \"phase-2\"\n    prompt: \"Report the result\"\n"
    )
}

const REPL_STEP_PLAN: &str = r#"{"goal":"Scaffold a Python CLI","steps":[{"id":"scaffold","kind":"setup","expected_result":"pass","instruction":"Create pyproject.toml and src/app/main.py for the CLI","expected_paths":["pyproject.toml","src/app/main.py"],"verify":[]}]}"#;

fn repl_provider_response(request_text: &str) -> String {
    if request_text.contains("ultra planner") {
        return openai_text(&repl_ultra_plan_text(request_text));
    }
    if request_text.contains("Create a step plan for this task:") {
        return openai_text(REPL_STEP_PLAN);
    }
    openai_text("done")
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn repl_pty_command_line(workspace: &Path, state_dir: &Path, base_url: &str) -> String {
    let bin = env!("CARGO_BIN_EXE_commandagent");
    let workspace = workspace.to_str().expect("workspace path");
    let state_dir = state_dir.to_str().expect("state path");
    let args = [
        "--cwd",
        workspace,
        "--state-dir",
        state_dir,
        "--provider",
        "openai-compatible",
        "--base-url",
        base_url,
        "--model",
        MODEL,
        "--planner-provider",
        "openai-compatible",
        "--planner-model",
        MODEL,
        "--chat-retries",
        "0",
        "--chat-timeout-secs",
        "15",
        "--max-iterations",
        "2",
        "--no-preset",
        "--no-footer",
        "--allow",
        "read",
        "--profile",
        "python-cli",
        "--intent",
        "create",
        "--lang",
        "en",
    ];
    let joined = args
        .iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ");
    format!("stty rows 24 cols 120; exec {} {joined}", shell_quote(bin))
}

fn run_event_streams(workspace: &Path) -> Vec<PathBuf> {
    let runs = workspace.join(".commandagent/runs");
    let mut streams: Vec<PathBuf> = std::fs::read_dir(runs)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path().join("events.jsonl"))
                .filter(|path| path.is_file())
                .collect()
        })
        .unwrap_or_default();
    streams.sort();
    streams
}

fn stream_contains(path: &Path, needle: &str) -> bool {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .contains(needle)
}

#[test]
fn second_repl_run_in_same_session_does_not_show_run_one_refusal() {
    let workspace = scratch_workspace("repl-two-runs");
    let state_dir = workspace.join(".commandagent/state");
    let server = Server::spawn(|_, body| repl_provider_response(&request_text(body)));
    let base_url = format!("http://{}/v1", server.address);
    let command_line = repl_pty_command_line(&workspace, &state_dir, &base_url);
    let mut command = pty_wait::script_command(&command_line);
    command
        .env_clear()
        .env("HOME", workspace.join("home"))
        .env("TERM", "xterm")
        .env("LC_ALL", "C")
        .env("COMMANDAGENT_NO_SPINNER", "1")
        .env("COMMANDAGENT_NO_MARKDOWN", "1")
        .env("COMMANDAGENT_NO_INTERRUPT", "1");
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    let transcript = state_dir.join("boundary-transcript.md");
    let mut session = pty_wait::PtySession::spawn(command).expect("spawn repl pty");
    let result = (|| -> std::io::Result<()> {
        session.wait_for_prompt(0, pty_wait::STARTUP_TIMEOUT)?;
        // Run 1: the python-cli scaffold write is refused under --allow read.
        let mark = session.mark();
        let offset = pty_wait::file_len(&transcript);
        session.send(b"Create a small Python CLI\r")?;
        let first_hash =
            session.wait_for_gate_one_hash(&transcript, offset, pty_wait::STEP_TIMEOUT)?;
        session.wait_for_text_then_prompt("Gate 1", mark, pty_wait::STEP_TIMEOUT)?;
        let mark = session.mark();
        let offset = pty_wait::file_len(&transcript);
        session.send(format!("/confirm {first_hash}\r").as_bytes())?;
        session.wait_for_transcript_text(
            &transcript,
            "## Gate 4",
            offset,
            Duration::from_secs(60),
        )?;
        session.wait_for_text_then_prompt(
            "Failure and next action",
            mark,
            Duration::from_secs(60),
        )?;
        let after_first = std::fs::read_to_string(&transcript).unwrap();
        let first_section = after_first.get(offset..).unwrap_or_default().to_string();
        assert!(
            first_section.contains("- approval_required: available"),
            "run 1 must show approval_required:\n{first_section}"
        );
        assert!(
            first_section.contains(
                "this run's confirmation grants: read; other commands are refused. The refusal message names that scope as --allow."
            ),
            "run 1 must name the --allow scope:\n{first_section}"
        );
        assert!(!workspace.join("pyproject.toml").exists());

        // Run 2 in the same session: switch to generic so no host write is needed.
        let mark = session.mark();
        session.send(b"/profile generic\r")?;
        session.wait_for_text_then_prompt(
            "Profile set to `generic`",
            mark,
            pty_wait::STEP_TIMEOUT,
        )?;
        let mark = session.mark();
        let offset = pty_wait::file_len(&transcript);
        session.send(b"Create a hello report\r")?;
        session.wait_for_text("Note: new run event stream:", mark, Duration::from_secs(30))?;
        session.wait_for_text_then_prompt("Gate 1", mark, pty_wait::STEP_TIMEOUT)?;
        let second_hash =
            session.wait_for_gate_one_hash(&transcript, offset, pty_wait::STEP_TIMEOUT)?;
        assert_ne!(first_hash, second_hash);
        let mark = session.mark();
        let offset = pty_wait::file_len(&transcript);
        session.send(format!("/confirm {second_hash}\r").as_bytes())?;
        session.wait_for_transcript_text(
            &transcript,
            "## Gate 4",
            offset,
            Duration::from_secs(60),
        )?;
        session.wait_for_text_then_prompt(
            "Failure and next action",
            mark,
            Duration::from_secs(60),
        )?;
        let after_second = std::fs::read_to_string(&transcript).unwrap();
        let second_section = after_second.get(offset..).unwrap_or_default().to_string();
        assert!(
            !second_section.contains("- approval_required: available"),
            "run 2 must not inherit run 1's approval refusal:\n{second_section}"
        );
        assert!(
            second_section.contains("- elevated_model: available"),
            "run 2 must render its own non-refusal next action:\n{second_section}"
        );
        assert!(
            !second_section.contains(
                "this run's confirmation grants: read; other commands are refused. The refusal message names that scope as --allow."
            ),
            "run 2 must not inherit run 1's refusal reason:\n{second_section}"
        );

        let streams = run_event_streams(&workspace);
        assert_eq!(
            streams.len(),
            2,
            "expected two rotated run streams: {streams:?}"
        );
        let refused: Vec<&PathBuf> = streams
            .iter()
            .filter(|path| stream_contains(path, "\"event\":\"host_write_suppressed\""))
            .collect();
        assert_eq!(
            refused.len(),
            1,
            "only the read-only run 1 stream may hold a host write refusal: {streams:?}"
        );
        assert!(
            stream_contains(refused[0], "pyproject.toml"),
            "{:?}",
            refused[0]
        );
        session.send(b"/exit\r")?;
        Ok(())
    })();
    let _ = session.finish(Duration::from_secs(30));
    let requests = server.finish();
    assert!(
        !requests.is_empty(),
        "the fake provider received no request"
    );
    result.expect("repl two-run session");
}

const MUTATION_VERBS: &[&str] = &[
    "write",
    "create_dir",
    "create_dir_all",
    "remove_file",
    "remove_dir",
    "remove_dir_all",
    "rename",
    "set_permissions",
    "hard_link",
    "symlink",
    "symlink_file",
    "symlink_dir",
];

const INSTALLERS: &[&str] = &[
    "npm", "npx", "pnpm", "yarn", "pip", "pip3", "uv", "poetry", "python", "python3",
];

/// Host mutation calls already present in profile production code that the
/// Issue boundary audited and excludes: verification probe fixtures/cleanup
/// and evidence writers. Keyed by (workspace-relative file, enclosing
/// function), never by bare function name.
const AUDITED_FUNCTIONS: &[(&str, &str, &str)] = &[
    (
        "src/planner/profiles/data/checks.rs",
        "write_evidence",
        "evidence envelope writer",
    ),
    (
        "src/planner/profiles/data/inspection_schema.rs",
        "write_evidence",
        "evidence envelope writer",
    ),
    (
        "src/planner/profiles/data/runtime.rs",
        "write_summary",
        "data assurance evidence writer",
    ),
    (
        "src/planner/profiles/ingest/accounting.rs",
        "write_json",
        "evidence envelope writer",
    ),
    (
        "src/planner/profiles/ingest/runtime.rs",
        "write_json",
        "evidence envelope writer",
    ),
    (
        "src/planner/profiles/ingest/source_binding.rs",
        "write_evidence",
        "evidence envelope writer",
    ),
    (
        "src/planner/profiles/ingest/stage2.rs",
        "finish",
        "ingest stage2 evidence writer",
    ),
    (
        "src/planner/profiles/nextjs/route_reachability.rs",
        "write_evidence",
        "evidence envelope writer",
    ),
    (
        "src/planner/profiles/nextjs/testimony_binding.rs",
        "write_evidence",
        "evidence envelope writer",
    ),
    (
        "src/planner/profiles/python_cli/argv_probe.rs",
        "write_json",
        "evidence envelope writer",
    ),
    (
        "src/planner/profiles/community_mini_app.rs",
        "verify_build_and_smoke",
        "verification command temp bundle cleanup",
    ),
    (
        "src/planner/profiles/python_cli/required_option_values.rs",
        "cleanup_created",
        "required_option_values probe fixture cleanup",
    ),
    (
        "src/planner/profiles/python_cli/required_option_values.rs",
        "ensure_real_directory",
        "required_option_values probe fixture dir",
    ),
    (
        "src/planner/profiles/python_cli/required_option_values.rs",
        "derive",
        "required_option_values probe fixture writer",
    ),
    (
        "src/planner/profiles/python_cli/required_option_values.rs",
        "write_fixture_pair",
        "required_option_values probe fixture writer",
    ),
    (
        "src/planner/profiles/python_cli/required_option_probe.rs",
        "rewrite",
        "required_option_probe no-help fixture rewrite",
    ),
    (
        "src/planner/profiles/python_cli/required_option_probe.rs",
        "drop",
        "required_option_probe fixture cleanup",
    ),
    (
        "src/planner/profiles/python_cli/required_option_probe.rs",
        "create_new_file",
        "required_option_probe no-help fixture writer",
    ),
    (
        "src/planner/profiles/python_cli/required_option_probe.rs",
        "remove_created_dirs",
        "required_option_probe fixture cleanup",
    ),
];

fn sanitize_rust_line(line: &str, block_comment: &mut usize, raw: &mut Option<usize>) -> String {
    let mut out = String::new();
    let chars: Vec<char> = line.chars().collect();
    let mut index = 0usize;
    while index < chars.len() {
        if let Some(hashes) = *raw {
            if chars[index] == '"' {
                let mut end = index + 1;
                let mut matched = 0usize;
                while matched < hashes && end < chars.len() && chars[end] == '#' {
                    matched += 1;
                    end += 1;
                }
                if matched == hashes {
                    *raw = None;
                    out.push_str("\"\"");
                    index = end;
                    continue;
                }
            }
            index += 1;
            continue;
        }
        if *block_comment > 0 {
            if chars[index] == '/' && chars.get(index + 1) == Some(&'*') {
                *block_comment += 1;
                index += 2;
            } else if chars[index] == '*' && chars.get(index + 1) == Some(&'/') {
                *block_comment -= 1;
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if chars[index] == '/' && chars.get(index + 1) == Some(&'/') {
            break;
        }
        if chars[index] == '/' && chars.get(index + 1) == Some(&'*') {
            *block_comment = 1;
            index += 2;
            continue;
        }
        // Raw string starts: r"..." or r#"..."# (also br#"..."#).
        if chars[index] == 'r' {
            let mut cursor = index + 1;
            let mut hashes = 0usize;
            while cursor < chars.len() && chars[cursor] == '#' {
                hashes += 1;
                cursor += 1;
            }
            if cursor < chars.len() && chars[cursor] == '"' {
                *raw = Some(hashes);
                out.push_str("\"\"");
                index = cursor + 1;
                continue;
            }
        }
        if chars[index] == '"' {
            index += 1;
            while index < chars.len() {
                if chars[index] == '\\' {
                    index += 2;
                } else if chars[index] == '"' {
                    index += 1;
                    break;
                } else {
                    index += 1;
                }
            }
            out.push_str("\"\"");
            continue;
        }
        if chars[index] == '\'' {
            let is_escaped = chars.get(index + 1) == Some(&'\\');
            let is_single_char = chars.get(index + 2) == Some(&'\'');
            if is_escaped || is_single_char {
                index += 1;
                while index < chars.len() {
                    if chars[index] == '\\' {
                        index += 2;
                    } else if chars[index] == '\'' {
                        index += 1;
                        break;
                    } else {
                        index += 1;
                    }
                }
                out.push_str("''");
                continue;
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

fn fn_declared(line: &str) -> Option<String> {
    let index = line.find("fn ")?;
    if line[..index]
        .chars()
        .last()
        .is_some_and(|c| c.is_alphanumeric() || c == '_')
    {
        return None;
    }
    let rest = line[index + 3..].trim_start();
    let name: String = rest
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    (!name.is_empty()).then_some(name)
}

fn fs_mutation_call(code: &str) -> Option<String> {
    let copy_needle = ["fs::", "copy("].concat();
    if code.contains(&copy_needle) {
        return Some(["fs::", "copy"].concat());
    }
    for verb in MUTATION_VERBS {
        let needle = format!("fs::{verb}(");
        if code.contains(&needle) {
            return Some(if code.contains(&format!("std::{needle}")) {
                format!("std::{needle}").trim_end_matches('(').to_string()
            } else {
                needle.trim_end_matches('(').to_string()
            });
        }
    }
    for needle in ["File::create(", "File::options(", "OpenOptions::new("] {
        if code.contains(needle) {
            return Some(needle.trim_end_matches('(').to_string());
        }
    }
    None
}

fn command_spawn_operation(raw_lines: &[&str], index: usize) -> Option<String> {
    if !raw_lines[index].contains("Command::new(") {
        return None;
    }
    let mut statement = String::new();
    for line in raw_lines.iter().skip(index).take(10) {
        statement.push_str(line);
        statement.push('\n');
        if line.contains(';') {
            break;
        }
    }
    if statement.contains("\"install\"") {
        return Some("Command::new(... install)".to_string());
    }
    let start = statement.find("Command::new(\"")?;
    let rest = &statement[start + "Command::new(\"".len()..];
    let end = rest.find('"')?;
    let program = &rest[..end];
    INSTALLERS
        .contains(&program)
        .then(|| format!("Command::new({program})"))
}

fn direct_write_hits(path: &Path) -> Vec<String> {
    let source = std::fs::read_to_string(path).unwrap();
    let raw_lines: Vec<&str> = source.lines().collect();
    let mut block_comment = 0usize;
    let mut raw_string = None;
    let sanitized: Vec<String> = raw_lines
        .iter()
        .map(|line| sanitize_rust_line(line, &mut block_comment, &mut raw_string))
        .collect();
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let file_key = path
        .strip_prefix(manifest)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");
    let mut hits = Vec::new();
    let mut depth = 0i32;
    let mut skip_item: Option<(i32, bool)> = None;
    let mut pending_cfg_test = false;
    let mut fn_stack: Vec<(i32, String, bool)> = Vec::new();
    for (index, code) in sanitized.iter().enumerate() {
        let trimmed = code.trim();
        let brace_delta = code.matches('{').count() as i32 - code.matches('}').count() as i32;

        if let Some((start_depth, opened)) = skip_item {
            let now_open = opened || code.contains('{');
            depth += brace_delta;
            if (!now_open && trimmed.ends_with(';')) || (now_open && depth <= start_depth) {
                skip_item = None;
            } else {
                skip_item = Some((start_depth, now_open));
            }
            continue;
        }

        if !trimmed.is_empty() && trimmed.starts_with("#[") {
            if trimmed.starts_with("#[cfg(test)]")
                || trimmed.starts_with("#[cfg(all(test")
                || trimmed.starts_with("#[cfg(any(test")
            {
                pending_cfg_test = true;
            }
            continue;
        }
        if pending_cfg_test {
            if trimmed.is_empty() || trimmed.starts_with("#[") {
                continue;
            }
            pending_cfg_test = false;
            let start_depth = depth;
            let now_open = code.contains('{');
            depth += brace_delta;
            if (trimmed.ends_with(';') && !now_open) || (now_open && depth <= start_depth) {
                skip_item = None;
            } else {
                skip_item = Some((start_depth, now_open));
            }
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }

        if let Some(name) = fn_declared(code) {
            fn_stack.push((depth, name, false));
        }
        depth += brace_delta;
        if let Some(frame) = fn_stack.last_mut()
            && !frame.2
            && code.contains('{')
        {
            frame.2 = true;
        }
        while let Some((start_depth, _, opened)) = fn_stack.last() {
            let (start_depth, opened) = (*start_depth, *opened);
            if opened && depth <= start_depth {
                fn_stack.pop();
            } else {
                break;
            }
        }
        let current_fn = fn_stack.last().map(|(_, name, _)| name.as_str());
        let operation =
            fs_mutation_call(code).or_else(|| command_spawn_operation(&raw_lines, index));
        if let Some(operation) = operation {
            let audited = current_fn.is_some_and(|name| {
                AUDITED_FUNCTIONS
                    .iter()
                    .any(|(file, function, _)| *file == file_key && *function == name)
            });
            if !audited {
                hits.push(format!(
                    "{}:{}: `{}` in `{}`",
                    path.display(),
                    index + 1,
                    operation,
                    current_fn.unwrap_or("<none>")
                ));
            }
        }
    }
    hits
}

#[test]
fn profile_production_code_has_no_unaudited_direct_workspace_write() {
    fn visit(dir: &Path, out: &mut Vec<PathBuf>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                visit(&path, out);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("");
                if name != "tests.rs" && !name.ends_with("_tests.rs") {
                    out.push(path);
                }
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/planner/profiles");
    let mut files = Vec::new();
    visit(&root, &mut files);
    let hits: Vec<String> = files
        .iter()
        .flat_map(|path| direct_write_hits(path))
        .collect();
    assert!(
        hits.is_empty(),
        "unaudited direct workspace write in profiles production code:\n{}",
        hits.join("\n")
    );

    let synthetic = tempfile::tempdir().unwrap();
    let samples = [
        (
            "fs_write_imported",
            "use std::fs;\nfn sneaky(root: &Path) {\n    fs::write(root.join(\"x\"), b\"x\").unwrap();\n}\n".to_string(),
        ),
        (
            "file_create",
            "fn sneaky(root: &Path) {\n    std::fs::File::create(root.join(\"x\")).unwrap();\n}\n".to_string(),
        ),
        (
            "hard_link",
            "fn sneaky(root: &Path) {\n    std::fs::hard_link(root.join(\"a\"), root.join(\"b\")).unwrap();\n}\n".to_string(),
        ),
        (
            "generic_finish_name_not_exempt_by_name",
            "fn finish(root: &Path) {\n    std::fs::write(root.join(\"x\"), b\"x\").unwrap();\n}\n".to_string(),
        ),
        (
            "variable_installer",
            "fn sneaky(npm: &str) {\n    let _ = Command::new(npm).arg(\"install\");\n}\n".to_string(),
        ),
        (
            "file_options",
            "fn sneaky(path: &Path) {\n    let _ = std::fs::File::options().write(true).open(path);\n}\n".to_string(),
        ),
        (
            "symlink",
            "fn sneaky(source: &Path, target: &Path) {\n    std::fs::symlink(source, target).unwrap();\n}\n".to_string(),
        ),
        (
            "copy_verb",
            concat!(
                "fn sneaky(source: &Path, target: &Path) {\n",
                "    std::fs::",
                "copy(source, target).unwrap();\n",
                "}\n"
            )
            .to_string(),
        ),
    ];
    for (name, source) in samples {
        let sample = synthetic.path().join(format!("{name}.rs"));
        std::fs::write(&sample, source).unwrap();
        let detected = direct_write_hits(&sample);
        assert_eq!(detected.len(), 1, "{name}: {detected:?}");
        assert!(
            detected[0].contains("sneaky") || detected[0].contains("finish"),
            "{name}: {detected:?}"
        );
    }
}
