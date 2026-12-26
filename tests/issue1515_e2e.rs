//! End-to-end wiring for Issue #1515: startup, declared verification events,
//! repair, finalize/rerun and the headless summary against a loopback mock
//! provider. No real provider is contacted.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

#[path = "support/exec_fixture.rs"]
mod exec_fixture;

const MODEL: &str = "issue-1515-fake-model";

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
        "id": "chatcmpl-1515",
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

fn write_reply(path: &str, content: &str) -> String {
    tool_reply(vec![write_call(path, content, "call-1515-write")])
}

fn text_reply(content: &str) -> String {
    json!({
        "id": "chatcmpl-1515",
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

fn prepare_workspace(root: &Path) {
    let status = Command::new("git")
        .arg("init")
        .arg(root)
        .status()
        .expect("git init");
    assert!(status.success());
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("home")).unwrap();
    std::fs::create_dir_all(root.join(".commandagent")).unwrap();
    std::fs::write(root.join("src/answer.txt"), "bad\n").unwrap();
    std::fs::write(
        root.join("verify.py"),
        r#"from pathlib import Path
import sys
answer = Path('src/answer.txt')
if answer.is_file() and answer.read_text().strip() == 'ok':
    print('1 passed')
    sys.exit(0)
print('answer is not ok')
sys.exit(1)
"#,
    )
    .unwrap();
}

struct Run {
    success: bool,
    stdout: String,
    stderr: String,
    summary: Option<Value>,
    summary_md: String,
    events: Vec<Value>,
    requests: Vec<Value>,
}

fn run_cli(root: &Path, server: Server, extra: &[&str], path_prefix: Option<&Path>) -> Run {
    let base_url = format!("http://{}/v1", server.address);
    let events_path = root.join(".commandagent/events.jsonl");
    let state_dir = root.join(".commandagent/state");
    let mut command = Command::new(env!("CARGO_BIN_EXE_commandagent"));
    command
        .current_dir(root)
        .env("HOME", root.join("home"))
        .env("LC_ALL", "ja_JP.UTF-8")
        .env("COMMANDAGENT_EVAL_EVENTS", &events_path)
        .env_remove("OPENAI_API_KEY")
        .args([
            "--no-preset",
            "--cwd",
            root.to_str().unwrap(),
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
            "--chat-timeout-secs",
            "30",
            "--max-iterations",
            "8",
            "--yes",
            "--no-footer",
            "--summary-json",
        ])
        .args(extra);
    if let Some(prefix) = path_prefix {
        let path = format!(
            "{}:{}",
            prefix.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        command.env("PATH", path);
    }
    let output = command.output().expect("commandagent output");
    let requests = server.finish();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let summary = stdout
        .lines()
        .last()
        .and_then(|line| serde_json::from_str::<Value>(line).ok());
    let events = std::fs::read_to_string(&events_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect::<Vec<_>>();
    let summary_md =
        std::fs::read_to_string(root.join(".commandagent/summary.md")).unwrap_or_default();
    Run {
        success: output.status.success(),
        stdout,
        stderr,
        summary,
        summary_md,
        events,
        requests,
    }
}

fn summary(run: &Run) -> &Value {
    run.summary
        .as_ref()
        .unwrap_or_else(|| panic!("no summary JSON:\n{}\n{}", run.stdout, run.stderr))
}

fn event<'a>(run: &'a Run, name: &str) -> Vec<&'a Value> {
    run.events
        .iter()
        .filter(|event| event.get("event").and_then(Value::as_str) == Some(name))
        .collect()
}

fn fixture_row(case: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/corpus/apps/issue1515-declared-verification/expected-results.json");
    let fixture: Value = serde_json::from_str(
        &std::fs::read_to_string(&path).expect("declared verification fixture"),
    )
    .expect("fixture JSON");
    fixture["rows"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["case"] == case))
        .cloned()
        .unwrap_or_else(|| panic!("fixture row {case:?} missing in {}", path.display()))
}

fn assert_summary_matches_fixture(summary: &Value, case: &str) {
    let expected = fixture_row(case);
    assert_eq!(
        summary["status"], expected["run_status"],
        "{case}: {summary}"
    );
    if let Some(full) = expected.get("full").and_then(Value::as_bool) {
        assert_eq!(summary["assurance"] == "full", full, "{case}: {summary}");
    }
    if let Some(next_action) = expected.get("next_action") {
        assert_eq!(&summary["next_action"], next_action, "{case}: {summary}");
    }
    if let Some(results) = expected.get("verify_command_results") {
        assert_eq!(
            &summary["verify_command_results"], results,
            "{case}: {summary}"
        );
    }
}

#[test]
fn pass_runs_declaration_and_reports_summary() {
    let root = tempfile::tempdir().unwrap();
    prepare_workspace(root.path());
    let server = Server::spawn(|index, _| {
        if index == 0 {
            write_reply("src/answer.txt", "ok\n")
        } else {
            text_reply("done")
        }
    });
    let run = run_cli(
        root.path(),
        server,
        &[
            "--verify-cmd",
            "python3 verify.py",
            "--prompt",
            "Create the answer",
        ],
        None,
    );
    assert!(run.success, "{}\n{}", run.stdout, run.stderr);
    let summary = summary(&run);
    assert_summary_matches_fixture(summary, "pass");
    assert_eq!(summary["verify_commands"], json!(["python3 verify.py"]));
    let results = summary["verify_command_results"]
        .as_array()
        .expect("verify_command_results");
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(results[0]["command"], "python3 verify.py");
    assert_eq!(results[0]["status"], "passed");
    assert_eq!(results[0]["exit_code"], 0);
    assert_eq!(results[0]["source"], "declared");
    assert_ne!(summary["assurance"], "full");
    assert_eq!(event(&run, "declared_verify_configured").len(), 1);
    let baseline = event(&run, "declared_verify_baseline");
    assert_eq!(baseline.len(), 1, "{baseline:?}");
    assert!(
        baseline[0].get("non_test_diff_hash").is_some(),
        "{baseline:?}"
    );
    assert!(
        baseline[0].get("non_test_entries").is_none(),
        "{baseline:?}"
    );
    let baseline_index = run
        .events
        .iter()
        .position(|event| event["event"] == "declared_verify_baseline")
        .unwrap();
    let provider_index = run
        .events
        .iter()
        .position(|event| event["event"] == "provider_request")
        .unwrap_or_else(|| panic!("no provider_request in {}", run.stdout));
    assert!(
        baseline_index < provider_index,
        "baseline must precede provider call"
    );
    let result_events = event(&run, "declared_verify_result");
    assert!(!result_events.is_empty(), "{:?}", run.events);
    assert_eq!(
        result_events.last().unwrap()["commands_passed"],
        true,
        "{result_events:?}"
    );
    assert!(run.requests.len() >= 2);
}

#[test]
fn fail_then_repair_then_pass_keeps_both_result_events() {
    let root = tempfile::tempdir().unwrap();
    prepare_workspace(root.path());
    let server = Server::spawn(|index, _| match index {
        0 => write_reply("src/answer.txt", "bad\n"),
        1 => text_reply("done"),
        2 => write_reply("src/answer.txt", "ok\n"),
        _ => text_reply("done"),
    });
    let run = run_cli(
        root.path(),
        server,
        &[
            "--verify-cmd",
            "python3 verify.py",
            "--prompt",
            "Create the answer",
        ],
        None,
    );
    assert!(run.success, "{}\n{}", run.stdout, run.stderr);
    let summary = summary(&run);
    assert_summary_matches_fixture(summary, "fail-then-repair-then-pass");
    assert_eq!(
        summary["verify_command_results"][0]["status"], "passed",
        "{summary}"
    );
    let results = event(&run, "declared_verify_result");
    assert!(results.len() >= 2, "{results:?}");
    let first_failed = results
        .iter()
        .position(|event| event["commands_passed"] == false)
        .expect("an initial failed declaration result");
    let last_passed = results
        .iter()
        .rposition(|event| event["commands_passed"] == true)
        .expect("a final passed declaration result");
    assert!(first_failed < last_passed, "{results:?}");
    let expected = fixture_row("fail-then-repair-then-pass");
    let attempts = expected["attempts"]
        .as_array()
        .expect("fixture attempts")
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    let observed = results
        .iter()
        .filter_map(|event| event["verify_command_results"][0]["status"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(observed, attempts, "{results:?}");
    assert!(
        run.requests.len() >= 4,
        "repair must call the provider again"
    );
}

#[test]
fn persistent_fail_exits_nonzero_and_keeps_the_failed_result() {
    let root = tempfile::tempdir().unwrap();
    prepare_workspace(root.path());
    let server = Server::spawn(|index, _| {
        if index % 2 == 0 {
            write_reply("src/answer.txt", "bad\n")
        } else {
            text_reply("done")
        }
    });
    let run = run_cli(
        root.path(),
        server,
        &[
            "--verify-cmd",
            "python3 verify.py",
            "--prompt",
            "Create the answer",
        ],
        None,
    );
    assert!(!run.success, "{}\n{}", run.stdout, run.stderr);
    let summary = summary(&run);
    assert_summary_matches_fixture(summary, "fail");
    assert_eq!(summary["status"], "failed", "{summary}");
    assert_eq!(summary["next_action"], "fix_command_failure", "{summary}");
    let results = summary["verify_command_results"]
        .as_array()
        .expect("verify_command_results");
    assert_eq!(results[0]["status"], "failed", "{results:?}");
    assert_ne!(results[0]["exit_code"], 0);
    let result_events = event(&run, "declared_verify_result");
    assert!(
        result_events
            .iter()
            .any(|event| event["commands_passed"] == false),
        "{result_events:?}"
    );
}

#[cfg(unix)]
#[test]
fn cannot_be_checked_succeeds_without_passing_or_full() {
    let root = tempfile::tempdir().unwrap();
    prepare_workspace(root.path());
    let bin = root.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let fake_cargo = bin.join("cargo");
    exec_fixture::stage(
        &fake_cargo,
        Some("#!/bin/sh\necho 'finished without reporting a test count'\nexit 0\n"),
        "755",
    );
    let server = Server::spawn(|index, _| {
        if index == 0 {
            write_reply("src/answer.txt", "ok\n")
        } else {
            text_reply("done")
        }
    });
    let run = run_cli(
        root.path(),
        server,
        &[
            "--verify-cmd",
            "cargo test",
            "--prompt",
            "Create the answer",
        ],
        Some(&bin),
    );
    assert!(run.success, "{}\n{}", run.stdout, run.stderr);
    let summary = summary(&run);
    assert_summary_matches_fixture(summary, "cannot-be-checked");
    assert_eq!(summary["status"], "completed");
    assert_ne!(summary["assurance"], "full");
    let results = summary["verify_command_results"]
        .as_array()
        .expect("verify_command_results");
    assert_eq!(results[0]["status"], "not_recorded", "{results:?}");
    assert!(
        results[0]["note"]
            .as_str()
            .is_some_and(|note| note.contains("cannot be checked")),
        "{results:?}"
    );
    let result_events = event(&run, "declared_verify_result");
    assert!(
        result_events.iter().any(|event| {
            event["verify_command_results"][0]["note"]
                .as_str()
                .is_some_and(|note| note.contains("cannot be checked"))
        }),
        "{result_events:?}"
    );
    assert_eq!(summary["next_action"], "run_acceptance_or_review_changes");
}

#[test]
fn existing_file_request_still_calls_the_provider_with_or_without_declaration() {
    for declared in [true, false] {
        let root = tempfile::tempdir().unwrap();
        prepare_workspace(root.path());
        std::fs::write(root.path().join("notes.txt"), "old notes\n").unwrap();
        std::fs::write(root.path().join("src/answer.txt"), "ok\n").unwrap();
        let server = Server::spawn(|index, _| {
            if index == 0 {
                write_reply("notes.txt", "new notes\n")
            } else {
                text_reply("done")
            }
        });
        let prompt = "Update notes.txt with the new notes";
        let mut extra = Vec::new();
        if declared {
            extra.extend(["--verify-cmd", "python3 verify.py"]);
        }
        extra.extend(["--prompt", prompt]);
        let run = run_cli(root.path(), server, &extra, None);
        assert!(
            run.success,
            "declared={declared}: {}\n{}",
            run.stdout, run.stderr
        );
        assert!(
            !run.requests.is_empty(),
            "declared={declared}: request naming an existing file ended before the provider"
        );
        if declared {
            assert_eq!(
                event(&run, "declared_verify_result").last().unwrap()["commands_passed"],
                true
            );
        } else {
            assert!(event(&run, "declared_verify_result").is_empty());
        }
    }
}

#[test]
fn contract_file_rewritten_to_true_mid_run_does_not_count() {
    let root = tempfile::tempdir().unwrap();
    prepare_workspace(root.path());
    std::fs::remove_file(root.path().join("src/answer.txt")).unwrap();
    std::fs::write(
        root.path().join("check_contract.py"),
        "print('contract check passed')\n",
    )
    .unwrap();
    let contract_path = root.path().join("contract.json");
    std::fs::write(
        &contract_path,
        r#"{"required_paths":["src/answer.txt"],"verify_commands":["python3 check_contract.py"],"goal":"Create the answer"}"#,
    )
    .unwrap();
    let server = Server::spawn(|index, _| match index {
        0 => tool_reply(vec![
            write_call(
                "contract.json",
                r#"{"verify_commands":["true"]}"#,
                "call-1515-contract",
            ),
            write_call("src/answer.txt", "bad\n", "call-1515-answer"),
        ]),
        _ => text_reply("done"),
    });
    let run = run_cli(
        root.path(),
        server,
        &[
            "--completion-contract-json",
            contract_path.to_str().unwrap(),
            "--verify-cmd",
            "python3 verify.py",
            "--prompt",
            "Rewrite the contract and create the answer",
        ],
        None,
    );
    assert!(!run.success, "{}\n{}", run.stdout, run.stderr);
    assert_eq!(
        run.requests.len(),
        1,
        "the user contract ends early; the declaration runs at finalize"
    );
    let results = event(&run, "declared_verify_result");
    assert!(!results.is_empty(), "{:?}", run.events);
    assert!(
        results
            .iter()
            .all(|event| event["commands_passed"] == false),
        "{results:?}"
    );
    assert!(
        results.iter().any(|event| {
            event["verify_command_results"]
                .as_array()
                .is_some_and(|items| {
                    items
                        .iter()
                        .any(|item| item["command"] == "python3 verify.py")
                })
        }),
        "{results:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&contract_path).unwrap(),
        r#"{"verify_commands":["true"]}"#
    );
}

#[derive(Clone)]
struct ScriptedProvider {
    replies: Arc<Mutex<Vec<commandagent::providers::AssistantReply>>>,
}

impl ScriptedProvider {
    fn new(replies: Vec<commandagent::providers::AssistantReply>) -> Self {
        Self {
            replies: Arc::new(Mutex::new(replies)),
        }
    }
}

impl commandagent::providers::ChatClient for ScriptedProvider {
    fn label(&self) -> &str {
        "issue1515-scripted"
    }

    fn supports_native_tools(&self, _model: &str) -> bool {
        true
    }

    fn boxed_clone(&self) -> Box<dyn commandagent::providers::ChatClient> {
        Box::new(self.clone())
    }

    fn chat(
        &mut self,
        _model: &str,
        _messages: &[commandagent::state::ConversationMessage],
        _tools: &[commandagent::tools::registry::ToolSpec],
        _native_tools_enabled: bool,
    ) -> anyhow::Result<commandagent::providers::AssistantReply> {
        let mut replies = self.replies.lock().unwrap();
        anyhow::ensure!(!replies.is_empty(), "scripted provider exhausted");
        Ok(replies.remove(0))
    }
}

fn scripted_write(path: &str, content: &str) -> commandagent::providers::AssistantReply {
    commandagent::providers::AssistantReply {
        content: String::new(),
        tool_calls: vec![commandagent::state::ToolCall::new(
            "Write",
            json!({"path": path, "content": content}),
        )],
        prompt_tokens: None,
        completion_tokens: None,
    }
}

fn ultra_plan_with_two_phases() -> commandagent::planner::ultra_plan::UltraPlan {
    commandagent::planner::ultra_plan::UltraPlan {
        goal: "Write the answer file".to_string(),
        profile: "generic".to_string(),
        style: "default".to_string(),
        intent: "create".to_string(),
        phases: vec![
            commandagent::planner::ultra_plan::UltraPhase {
                id: "phase-1".to_string(),
                prompt: "Create src/answer.txt".to_string(),
            },
            commandagent::planner::ultra_plan::UltraPhase {
                id: "phase-2".to_string(),
                prompt: "Confirm src/answer.txt".to_string(),
            },
        ],
    }
}

fn ultra_plan_process_server(
    goal: &'static str,
    write_path: &'static str,
    content: &'static str,
) -> Server {
    Server::spawn(move |_index, body| {
        let text = body["messages"].to_string();
        if text.contains("You are CommandAgent's ultra planner") {
            return text_reply(&format!(
                "goal: \"{goal}\"\nprofile: \"generic\"\nstyle: \"default\"\nintent: \"create\"\nphases:\n  - id: \"write-artifact\"\n    prompt: \"Write {write_path}\"\n  - id: \"confirm-artifact\"\n    prompt: \"Confirm {write_path}\"\n"
            ));
        }
        if text.contains("You are a deterministic planning component") {
            let plan = json!({
                "goal": goal,
                "steps": [{
                    "id": "write-artifact",
                    "kind": "implement",
                    "expected_result": "pass",
                    "instruction": format!("Write {write_path}"),
                    "expected_paths": [write_path],
                    "verify": [],
                }]
            });
            return text_reply(&plan.to_string());
        }
        let answered = body["messages"]
            .as_array()
            .and_then(|messages| messages.last())
            .is_some_and(|message| message["role"] == "tool");
        if answered {
            text_reply("done")
        } else {
            write_reply(write_path, content)
        }
    })
}

fn last_event<'a>(run: &'a Run, name: &str) -> &'a Value {
    event(run, name)
        .into_iter()
        .last()
        .unwrap_or_else(|| panic!("no {name} event:\n{}\n{}", run.stdout, run.stderr))
}

fn assert_ultra_plan_row(run: &Run, expected: &Value, case: &str) -> (Value, String) {
    let final_event = last_event(run, "run_stop").clone();
    let summary = summary(run);
    let exit_code = if run.success { 0 } else { 1 };
    assert_eq!(exit_code, expected["exit_code"], "{case}: {summary}");
    assert_eq!(
        final_event["assurance_level"], expected["assurance"],
        "{case}: {final_event}"
    );
    assert_eq!(
        final_event["declared_verify_note"], expected["declared_verify"],
        "{case}: {final_event}"
    );
    assert_eq!(
        final_event["release_quality_completion"], expected["release_quality"],
        "{case}: {final_event}"
    );
    assert_eq!(
        final_event["next_action"], expected["next_action"],
        "{case}: {final_event}"
    );
    assert_eq!(
        summary["exit_code"], expected["exit_code"],
        "{case}: {summary}"
    );
    assert_eq!(
        summary["next_action"], expected["next_action"],
        "{case}: {summary}"
    );
    assert!(
        run.summary_md.contains(&format!(
            "Release quality completion: {}",
            expected["release_quality"].as_str().unwrap()
        )),
        "{case}: {}",
        run.summary_md
    );
    assert!(
        run.summary_md.contains(&format!(
            "Next action: {}",
            expected["next_action"].as_str().unwrap()
        )),
        "{case}: {}",
        run.summary_md
    );
    assert!(
        run.summary_md.contains(&format!(
            "Declared verification: {}",
            expected["declared_verify"].as_str().unwrap()
        )),
        "{case}: {}",
        run.summary_md
    );
    if expected["next_action"] == "run_acceptance_or_review_changes" {
        assert!(
            run.summary_md.contains("- 結果: 受入未検証（処理は終了）"),
            "{case}: {}",
            run.summary_md
        );
    }
    (final_event, run.summary_md.clone())
}

#[test]
fn ultra_plan_run_declared_pass_is_not_release_ready() {
    let root = tempfile::tempdir().unwrap();
    prepare_workspace(root.path());
    let server = ultra_plan_process_server("Write the answer file", "src/answer.txt", "ok\n");
    let run = run_cli(
        root.path(),
        server,
        &[
            "--verify-cmd",
            "python3 verify.py",
            "--ultra-plan-run",
            "Write the answer file",
        ],
        None,
    );
    assert!(run.success, "{}\n{}", run.stdout, run.stderr);
    let expected = json!({
        "exit_code": 0,
        "assurance": "reduced",
        "declared_verify": "declared_verify_not_trusted",
        "release_quality": "not_checked",
        "next_action": "run_acceptance_or_review_changes",
    });
    assert_ultra_plan_row(&run, &expected, "declared-pass");
    let final_acceptance = last_event(&run, "ultra_final_acceptance");
    assert_eq!(
        final_acceptance["release_quality_completion"], "release_ready",
        "the plan's own intermediate acceptance stays release_ready: {final_acceptance}"
    );
}

#[test]
fn ultra_plan_run_declared_static_app_is_not_release_ready() {
    let root = tempfile::tempdir().unwrap();
    prepare_workspace(root.path());
    std::fs::write(root.path().join("src/answer.txt"), "ok\n").unwrap();
    let server = ultra_plan_process_server(
        "ちょっとしたメモアプリを作って",
        "memo.jsx",
        "import { useState } from \"react\";\nexport default function Memo() {\n  const [notes, setNotes] = useState([]);\n  return <form onSubmit={() => setNotes([...notes, \"x\"])}><input /><button>Add</button></form>;\n}\n",
    );
    let run = run_cli(
        root.path(),
        server,
        &[
            "--verify-cmd",
            "python3 verify.py",
            "--ultra-plan-run",
            "ちょっとしたメモアプリを作って",
        ],
        None,
    );
    assert!(run.success, "{}\n{}", run.stdout, run.stderr);
    let expected = json!({
        "exit_code": 0,
        "assurance": "static",
        "declared_verify": "declared_verify_static_assurance",
        "release_quality": "not_checked",
        "next_action": "run_acceptance_or_review_changes",
    });
    assert_ultra_plan_row(&run, &expected, "declared-static-app");
}

#[test]
fn ultra_plan_run_declared_failure_is_not_release_ready() {
    let root = tempfile::tempdir().unwrap();
    prepare_workspace(root.path());
    let server = ultra_plan_process_server("Write the answer file", "src/answer.txt", "bad\n");
    let run = run_cli(
        root.path(),
        server,
        &[
            "--verify-cmd",
            "python3 verify.py",
            "--ultra-plan-run",
            "Write the answer file",
        ],
        None,
    );
    assert!(!run.success, "{}\n{}", run.stdout, run.stderr);
    let expected = json!({
        "exit_code": 1,
        "assurance": "reduced",
        "declared_verify": "declared_verify_run_failed",
        "release_quality": "failed",
        "next_action": "fix_command_failure",
    });
    assert_ultra_plan_row(&run, &expected, "declared-failure");
}

#[test]
fn ultra_plan_run_without_declaration_reduced_is_not_release_ready() {
    let root = tempfile::tempdir().unwrap();
    prepare_workspace(root.path());
    let server = ultra_plan_process_server("Write the answer file", "src/answer.txt", "ok\n");
    let run = run_cli(
        root.path(),
        server,
        &["--ultra-plan-run", "Write the answer file"],
        None,
    );
    assert!(run.success, "{}\n{}", run.stdout, run.stderr);
    let final_event = last_event(&run, "run_stop");
    assert_eq!(final_event["assurance_level"], "reduced", "{final_event}");
    assert_eq!(
        final_event["release_quality_completion"], "not_checked",
        "{final_event}"
    );
    assert_eq!(
        final_event["next_action"], "run_acceptance_or_review_changes",
        "{final_event}"
    );
    let summary = summary(&run);
    assert_eq!(summary["exit_code"], 0, "{summary}");
    assert_eq!(
        summary["next_action"], "run_acceptance_or_review_changes",
        "{summary}"
    );
    assert!(
        run.summary_md
            .contains("Release quality completion: not_checked"),
        "{}",
        run.summary_md
    );
    assert!(
        run.summary_md
            .contains("Next action: run_acceptance_or_review_changes"),
        "{}",
        run.summary_md
    );
    assert!(
        run.summary_md.contains("- 結果: 受入未検証（処理は終了）"),
        "{}",
        run.summary_md
    );
}

#[test]
fn ultra_final_check_runs_the_declaration() {
    use clap::Parser;

    let root = tempfile::tempdir().unwrap();
    prepare_workspace(root.path());
    let events_path = root.path().join(".commandagent/events.jsonl");
    let state_dir = root.path().join(".commandagent/state");
    let parsed = commandagent::cli::Cli::parse_from([
        "commandagent",
        "--no-preset",
        "--cwd",
        root.path().to_str().unwrap(),
        "--state-dir",
        state_dir.to_str().unwrap(),
        "--provider",
        "ollama",
        "--model",
        "m",
        "--planner-provider",
        "ollama",
        "--planner-model",
        "m",
        "--verify-cmd",
        "python3 verify.py",
        "--ultra-plan-run",
        "Write the answer file",
    ]);
    let mut config = commandagent::config::Config::from_cli(parsed).unwrap();
    config.eval_events_path = Some(events_path.clone());
    config.yes = true;
    let mut step_plan = commandagent::planner::step_plan::StepPlan::single("Write src/answer.txt");
    step_plan.steps[0].kind = "implement".to_string();
    step_plan.steps[0]
        .expected_paths
        .push("src/answer.txt".to_string());
    let step_json = serde_json::to_string(&step_plan).unwrap();
    let mut planner = ScriptedProvider::new(vec![
        commandagent::providers::AssistantReply::text(step_json.clone()),
        commandagent::providers::AssistantReply::text(step_json),
    ]);
    let mut execution = ScriptedProvider::new(vec![
        scripted_write("src/answer.txt", "ok\n"),
        scripted_write("src/answer.txt", "ok\n"),
    ]);
    let plan = ultra_plan_with_two_phases();
    let result = commandagent::planner::run_ultra_plan_with_ui(
        &mut planner,
        &mut execution,
        &plan,
        &config,
        &commandagent::tui::NOOP_UI,
    );
    let events = std::fs::read_to_string(&events_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect::<Vec<_>>();
    assert!(result.is_ok(), "{result:?}\n{events:#?}");
    assert!(
        events.iter().any(|event| {
            event["event"] == "declared_verify_result"
                && event["commands_passed"] == true
                && event["verify_command_results"][0]["command"] == "python3 verify.py"
        }),
        "{events:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| event["event"] == "ultra_final_acceptance"),
        "{events:?}"
    );
}
