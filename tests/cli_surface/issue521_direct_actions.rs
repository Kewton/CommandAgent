//! Pins how the CLI selects and runs each direct action (Issue #734, parent #521).
//!
//! Every case runs the real `commandagent` binary in a temporary workspace with an
//! Ollama endpoint that only counts connections. A connection therefore proves the
//! action started a provider client, and zero connections proves it did not. Exit
//! codes, error text, progress output, and the recorded run events are compared
//! after replacing machine-specific values (provider port, workspace path).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use sha2::{Digest, Sha256};

struct Outcome {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    provider_connections: usize,
}

fn run_action(workspace: &Path, args: &[&str]) -> Outcome {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let count = Arc::new(AtomicUsize::new(0));
    let watcher = {
        let (stop, count) = (stop.clone(), count.clone());
        thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        count.fetch_add(1, Ordering::SeqCst);
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                        let mut buffer = [0u8; 256];
                        let _ = stream.read(&mut buffer);
                    }
                    Err(_) => thread::sleep(Duration::from_millis(10)),
                }
            }
        })
    };
    let home = workspace.join("home");
    let state = workspace.join("state");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let host = format!("http://127.0.0.1:{port}");
    let output = Command::new(env!("CARGO_BIN_EXE_commandagent"))
        .args([
            "--provider",
            "ollama",
            "--planner-provider",
            "ollama",
            "--ollama-host",
            &host,
            "--model",
            "m",
            "--planner-model",
            "m",
            "--chat-retries",
            "0",
            "--chat-timeout-secs",
            "2",
            "--no-footer",
            "--cwd",
            workspace.to_str().unwrap(),
            "--state-dir",
            state.to_str().unwrap(),
        ])
        .args(args)
        .env("HOME", &home)
        .env("PATH", "")
        .env_remove("OPENAI_API_KEY")
        .output()
        .unwrap();
    stop.store(true, Ordering::SeqCst);
    watcher.join().unwrap();
    Outcome {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        provider_connections: count.load(Ordering::SeqCst),
    }
}

/// Reads one HTTP request off `stream` and returns its body bytes, or `None`
/// when the peer closed before the request was whole.
fn read_http_body(stream: &mut TcpStream) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    let mut buffer = [0_u8; 4096];
    loop {
        if let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if data.len() >= end + 4 + length {
                return Some(data[end + 4..end + 4 + length].to_vec());
            }
        }
        match stream.read(&mut buffer) {
            Ok(0) => return None,
            Ok(read) => data.extend_from_slice(&buffer[..read]),
            Err(_) => return None,
        }
    }
}

/// A fake OpenAI-compatible chat endpoint. It answers every `chat/completions`
/// request with a fixed body, and the valid closed-candidate JSON when the
/// request's `model` is the classifier's, so the probe's scoring path is
/// exercised without a real provider.
struct FakeChatServer {
    address: String,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl FakeChatServer {
    fn spawn(classifier_model: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let classifier_model = classifier_model.to_string();
        let thread = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(_) => break,
                };
                stream.set_nonblocking(false).unwrap();
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let Some(body) = read_http_body(&mut stream) else {
                    continue;
                };
                let model = serde_json::from_slice::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|value| value["model"].as_str().map(str::to_owned));
                let content = if model.as_deref() == Some(classifier_model.as_str()) {
                    r#"{"profile":"python-cli","intent":"create","family":"filter"}"#
                } else {
                    "done"
                };
                let response_body = format!(
                    r#"{{"id":"fake","model":"{}","choices":[{{"message":{{"content":{}}}}}],"usage":{{"prompt_tokens":10,"completion_tokens":5}}}}"#,
                    model.unwrap_or_default(),
                    serde_json::to_string(content).unwrap(),
                );
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
                    response_body.len(),
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        Self {
            address,
            stop,
            thread: Some(thread),
        }
    }

    fn url(&self) -> String {
        format!("{}/v1", self.address)
    }

    fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Runs the binary with the generic `openai-compatible` transport pointed at
/// `base_url` and `COMMANDAGENT_EVAL_EVENTS` pointed at `events`.
fn run_openai_compatible_action(
    workspace: &Path,
    base_url: &str,
    events: &Path,
    args: &[&str],
) -> Outcome {
    let home = workspace.join("home");
    let state = workspace.join("state");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_commandagent"))
        .args([
            "--base-url",
            base_url,
            "--chat-retries",
            "0",
            "--chat-timeout-secs",
            "2",
            "--no-footer",
            "--cwd",
            workspace.to_str().unwrap(),
            "--state-dir",
            state.to_str().unwrap(),
        ])
        .args(args)
        .env("HOME", &home)
        .env("PATH", "")
        .env("COMMANDAGENT_EVAL_EVENTS", events)
        .env_remove("OPENAI_API_KEY")
        .output()
        .unwrap();
    Outcome {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        provider_connections: 0,
    }
}

fn normalize(workspace: &Path, text: &str) -> String {
    let mut text = text.to_owned();
    for root in [
        workspace
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        workspace.to_string_lossy().into_owned(),
    ] {
        text = text.replace(&root, "<WS>");
    }
    const SCHEME: &str = "http://127.0.0.1:";
    while let Some(start) = text.find(SCHEME) {
        let digits = text[start + SCHEME.len()..]
            .find(|c: char| !c.is_ascii_digit())
            .map_or(text.len(), |n| start + SCHEME.len() + n);
        text.replace_range(start..digits, "<HOST>");
    }
    text
}

fn event_lines(workspace: &Path) -> Vec<String> {
    let mut files = Vec::new();
    if let Ok(entries) = std::fs::read_dir(workspace.join(".commandagent/runs")) {
        for entry in entries.flatten() {
            files.push(entry.path().join("events.jsonl"));
        }
    }
    files.sort();
    let mut lines = Vec::new();
    for file in files {
        let Ok(text) = std::fs::read_to_string(file) else {
            continue;
        };
        for line in text.lines() {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            let name = value["event"].as_str().unwrap();
            // Sandbox availability and host environment contamination depend on the
            // machine running the test, not on the selected action.
            if matches!(
                name,
                "bash_sandbox_status" | "host_env_contamination" | "host_env_normalized"
            ) {
                continue;
            }
            let field = |key: &str| value[key].as_str().unwrap_or("-").to_owned();
            lines.push(match name {
                "run_start" => format!("run_start action={}", field("action")),
                "tui_command_stop" => format!(
                    "tui_command_stop command={} status={} failure_kind={} stop_reason={}",
                    field("command"),
                    field("status"),
                    field("failure_kind"),
                    field("stop_reason")
                ),
                "run_stop" => format!(
                    "run_stop status={} failure_kind={} stop_reason={}",
                    field("status"),
                    field("failure_kind"),
                    field("stop_reason")
                ),
                other => other.to_owned(),
            });
        }
    }
    lines
}

/// The scrollback line `src/tui/sandbox_status.rs` prints when the sandbox is not
/// applied (Issue #803). Whether it appears depends on the machine, like the
/// `bash_sandbox_status` event skipped in `event_lines`, so it is dropped by exact
/// line match over every sentence the renderer can produce.
fn sandbox_status_lines() -> Vec<String> {
    let mut lines = Vec::new();
    for (mode, outcome) in [
        ("auto", "continuing with lexical checks only"),
        ("required", "commands are refused"),
    ] {
        for backend in ["seatbelt", "landlock", "none"] {
            lines.push(format!(
                "⚠ sandbox not applied (mode={mode}, backend={backend}): {outcome}"
            ));
        }
    }
    lines
}

fn without_sandbox_status_lines(stdout: &str) -> String {
    let known = sandbox_status_lines();
    stdout
        .split_inclusive('\n')
        .filter(|line| !known.iter().any(|k| line.trim_end_matches('\n') == k))
        .collect()
}

/// Exit code, provider connections, stdout, error lines, and event sequence.
fn snapshot(workspace: &Path, outcome: &Outcome) -> String {
    let mut out = format!(
        "exit={:?} provider_connections={}\n--stdout--\n",
        outcome.code, outcome.provider_connections
    );
    out.push_str(&normalize(
        workspace,
        &without_sandbox_status_lines(&outcome.stdout),
    ));
    out.push_str("--stderr--\n");
    for line in outcome.stderr.lines() {
        if line.starts_with("error:") || line.starts_with("Hint:") {
            out.push_str(&normalize(workspace, line));
            out.push('\n');
        }
    }
    out.push_str("--events--\n");
    for line in event_lines(workspace) {
        out.push_str(&normalize(workspace, &line));
        out.push('\n');
    }
    out
}

fn run_snapshot(args: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("bad.yaml"), "not: a plan\n").unwrap();
    let outcome = run_action(dir.path(), args);
    snapshot(dir.path(), &outcome)
}

const HINT: &str = "Hint: Start Ollama with `ollama serve`, verify `--ollama-host <HOST>`, then run `commandagent --doctor`.";
const REQUEST_FAILED: &str =
    "Ollama request failed: error sending request for url (<HOST>/api/chat)";

fn provider_failure_snapshot(
    connections: usize,
    stdout: &str,
    action: &str,
    command: &str,
    turns: &[&str],
) -> String {
    let cause = format!("provider request failed after 2 attempts: {REQUEST_FAILED}");
    let turns = turns.iter().map(|t| format!("{t}\n")).collect::<String>();
    format!(
        "exit=Some(1) provider_connections={connections}\n--stdout--\n{stdout}--stderr--\n\
         error: {cause}\n{HINT}\n--events--\n\
         run_start action={action}\nintent_resolved\nplan_preset_resolved\n{turns}\
         tui_command_stop command={command} status=failed failure_kind=direct_cli_command_failed \
         stop_reason={cause} {HINT}\n\
         time_profile\n\
         run_stop status=failed failure_kind=process_failure stop_reason={cause} {HINT}\n"
    )
}

#[test]
fn prompt_runs_the_session_loop_against_the_executor_provider() {
    let expected = format!(
        "exit=Some(1) provider_connections=1\n--stdout--\n\
         → implementing (model turn: m, up to 2s)\n--stderr--\n\
         error: {REQUEST_FAILED}\n{HINT}\n--events--\n\
         run_start action=Prompt(\"hi\")\nintent_resolved\nplan_preset_resolved\n\
         step_obligation_scope\nprovider_turn_duration\nfallback_decision\n\
         tui_command_stop command=--prompt status=failed failure_kind=direct_cli_command_failed \
         stop_reason={REQUEST_FAILED} {HINT}\n\
         time_profile\n\
         run_stop status=failed failure_kind=process_failure \
         stop_reason={REQUEST_FAILED} {HINT}\n"
    );
    assert_eq!(run_snapshot(&["--prompt", "hi"]), expected);
}

#[test]
fn plan_steps_generates_a_step_plan_with_the_planner_provider() {
    let reason = "failed to generate step plan";
    let cause = format!("provider request failed after 2 attempts: {REQUEST_FAILED}");
    let expected = format!(
        "exit=Some(1) provider_connections=2\n--stdout--\n\
         → planning steps (m, up to 2s)\n→ planning steps (m, up to 2s)\n--stderr--\n\
         error: {reason}: {cause}\n{HINT}\n--events--\n\
         run_start action=PlanSteps(\"g\")\nintent_resolved\nplan_preset_resolved\n\
         provider_turn_duration\nprovider_turn_duration\n\
         tui_command_stop command=--plan-steps status=failed \
         failure_kind=direct_cli_command_failed stop_reason={reason}\n\
         time_profile\n\
         run_stop status=failed failure_kind=process_failure stop_reason={reason}\n"
    );
    assert_eq!(run_snapshot(&["--plan-steps", "g"]), expected);
}

#[test]
fn plan_run_plans_and_then_executes_the_plan() {
    let expected = provider_failure_snapshot(
        2,
        "→ planning steps (m, up to 2s)\n→ planning steps (m, up to 2s)\n",
        "PlanRun(\"g\")",
        "--plan-run",
        &["provider_turn_duration", "provider_turn_duration"],
    );
    assert_eq!(run_snapshot(&["--plan-run", "g"]), expected);
}

#[test]
fn ultra_plan_generates_an_ultra_plan_with_the_planner_provider() {
    let expected = provider_failure_snapshot(
        2,
        "→ planning the overall plan (m, up to 2s)\n→ planning the overall plan (m, up to 2s)\n",
        "UltraPlan(\"g\")",
        "--ultra-plan",
        &[
            "ultra_plan_generation_attempt",
            "provider_turn_duration",
            "provider_turn_duration",
        ],
    );
    assert_eq!(run_snapshot(&["--ultra-plan", "g"]), expected);
}

#[test]
fn ultra_plan_run_generates_and_runs_an_ultra_plan() {
    let expected = provider_failure_snapshot(
        2,
        "→ planning the overall plan (m, up to 2s)\n→ planning the overall plan (m, up to 2s)\n",
        "UltraPlanRun(\"g\")",
        "--ultra-plan-run",
        &[
            "ultra_plan_generation_attempt",
            "provider_turn_duration",
            "provider_turn_duration",
        ],
    );
    assert_eq!(run_snapshot(&["--ultra-plan-run", "g"]), expected);
}

fn plan_file_failure(action: &str, command: &str, error: &str, stop_reason: &str) -> String {
    format!(
        "exit=Some(1) provider_connections=0\n--stdout--\n--stderr--\nerror: {error}\n\
         --events--\nrun_start action={action}\nintent_resolved\nplan_preset_resolved\n\
         tui_command_stop command={command} status=failed \
         failure_kind=direct_cli_command_failed stop_reason={stop_reason}\n\
         time_profile\n\
         run_stop status=failed failure_kind=process_failure stop_reason={stop_reason}\n"
    )
}

#[test]
fn run_plan_reads_a_step_plan_file_and_fails_before_any_provider_turn() {
    let missing = "path does not exist: missing.yaml";
    assert_eq!(
        run_snapshot(&["--run-plan", "missing.yaml"]),
        plan_file_failure(
            "RunPlan(\"missing.yaml\")",
            "--run-plan",
            &format!("{missing}: No such file or directory (os error 2)"),
            missing,
        )
    );
    assert_eq!(
        run_snapshot(&["--run-plan", "bad.yaml"]),
        plan_file_failure(
            "RunPlan(\"bad.yaml\")",
            "--run-plan",
            "StepPlan missing goal",
            "StepPlan missing goal",
        )
    );
}

#[test]
fn run_ultra_plan_reads_an_ultra_plan_file_and_fails_before_any_provider_turn() {
    let missing = "path does not exist: missing.yaml";
    assert_eq!(
        run_snapshot(&["--run-ultra-plan", "missing.yaml"]),
        plan_file_failure(
            "RunUltraPlan(\"missing.yaml\")",
            "--run-ultra-plan",
            &format!("{missing}: No such file or directory (os error 2)"),
            missing,
        )
    );
    assert_eq!(
        run_snapshot(&["--run-ultra-plan", "bad.yaml"]),
        plan_file_failure(
            "RunUltraPlan(\"bad.yaml\")",
            "--run-ultra-plan",
            "UltraPlan missing goal",
            "UltraPlan missing goal",
        )
    );
}

#[test]
fn model_probe_drives_both_provider_roles_and_prints_the_card() {
    let dir = tempfile::tempdir().unwrap();
    let outcome = run_action(dir.path(), &["--model-probe"]);
    assert_eq!(outcome.code, Some(0));
    assert_eq!(outcome.provider_connections, 12);
    let progress: Vec<&str> = outcome
        .stdout
        .lines()
        .take_while(|line| line.starts_with('→'))
        .collect();
    let mut expected = vec!["→ implementing (model turn: m, up to 2s)"; 10];
    expected.extend(["→ planning steps (m, up to 2s)"; 2]);
    assert_eq!(progress, expected);
    for line in [
        "# Model Probe Card",
        "- Version: model-probe-v3",
        "- Executor: Ollama `m`",
        "- Planner: Ollama `m`",
        "- Classifier: Ollama `m`",
        "- Tasks: 12",
        "- No-network guarantee: passed",
    ] {
        assert!(
            outcome.stdout.lines().any(|candidate| candidate == line),
            "missing card line {line:?}"
        );
    }
    assert_eq!(
        event_lines(dir.path()),
        [
            "run_start action=ModelProbe",
            "intent_resolved",
            "plan_preset_resolved",
            "tui_command_stop command=--model-probe status=completed failure_kind= \
             stop_reason=completed",
            "time_profile",
            "run_stop status=completed failure_kind= stop_reason=completed",
        ]
    );
}

/// Issue #1175: with `provider = "openai-compatible"` the card names the generic
/// transport, and the Classifier's provider request/response land in the same
/// `COMMANDAGENT_EVAL_EVENTS` file as the Executor's and Planner's, while the
/// Classifier's turn events stay in the scratch file the probe reads them from.
#[test]
fn model_probe_labels_openai_compatible_and_records_classifier_events_in_caller_file() {
    const CLASSIFIER_MODEL: &str = "probe-class";
    const PRESET: &str = "\
[preset.probe1175]
provider = \"openai-compatible\"
planner_provider = \"openai-compatible\"
classifier_provider = \"openai-compatible\"
model = \"probe-exec\"
planner_model = \"probe-plan\"
classifier_model = \"probe-class\"
classifier_disable_thinking = true
";
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path().join(".commandagent");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(config_dir.join("config.toml"), PRESET).unwrap();
    let events = dir.path().join("caller-events.jsonl");
    let server = FakeChatServer::spawn(CLASSIFIER_MODEL);
    let outcome = run_openai_compatible_action(
        dir.path(),
        &server.url(),
        &events,
        &["--preset", "probe1175", "--model-probe"],
    );
    server.stop();

    assert_eq!(outcome.code, Some(0), "stderr: {}", outcome.stderr);
    for line in [
        "- Executor: openai-compatible `probe-exec`",
        "- Planner: openai-compatible `probe-plan`",
        "- Classifier: openai-compatible `probe-class`",
    ] {
        assert!(
            outcome.stdout.lines().any(|candidate| candidate == line),
            "missing card line {line:?}\n{}",
            outcome.stdout
        );
    }

    // The Classifier is still scored from the scratch turn events.
    let classifier_row = outcome
        .stdout
        .lines()
        .find(|line| line.starts_with("| classifier |"))
        .unwrap_or_else(|| panic!("no classifier row\n{}", outcome.stdout));
    let columns: Vec<&str> = classifier_row.split('|').map(str::trim).collect();
    assert_eq!(columns[2], "`complete`", "{classifier_row}");
    assert_eq!(columns[3], "1/1", "{classifier_row}");
    assert_eq!(
        columns[4], "1",
        "classifier provider turns: {classifier_row}"
    );

    let text = std::fs::read_to_string(&events).unwrap();
    let parsed = text
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .collect::<Vec<_>>();
    let named = |event: &str, model: &str| {
        parsed
            .iter()
            .filter(|value| value["event"] == event && value["model"] == model)
            .count()
    };
    assert!(
        named("provider_request", "probe-exec") > 0,
        "executor request"
    );
    assert!(
        named("provider_request", "probe-plan") > 0,
        "planner request"
    );
    assert_eq!(named("provider_request", CLASSIFIER_MODEL), 1);
    assert_eq!(named("provider_response", CLASSIFIER_MODEL), 1);
    let classifier_request = parsed
        .iter()
        .find(|value| value["event"] == "provider_request" && value["model"] == CLASSIFIER_MODEL)
        .unwrap();
    assert_eq!(
        classifier_request["classifier_thinking_disabled"],
        serde_json::json!(true)
    );
    // Turn events belong to the scratch file the probe diffs, not the caller's.
    assert_eq!(
        parsed
            .iter()
            .filter(|value| value["event"] == "provider_turn_duration")
            .count(),
        0,
        "provider_turn_duration must stay in the probe's scratch file"
    );
}

fn write_community_schema(workspace: &Path, schema: &str, pin: Option<&str>) {
    let dir = workspace.join("schema");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("app-spec.schema.yaml"), schema).unwrap();
    if let Some(pin) = pin {
        std::fs::write(dir.join("app-spec.schema.sha256"), pin).unwrap();
    }
}

fn sha256_hex(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn community_snapshot(prepare: impl Fn(&Path)) -> String {
    let dir = tempfile::tempdir().unwrap();
    prepare(dir.path());
    let outcome = run_action(
        dir.path(),
        &[
            "--prompt",
            "hi",
            "--profile",
            "community-mini-app",
            "--offline",
        ],
    );
    snapshot(dir.path(), &outcome)
}

fn community_failure(violation: &str) -> String {
    let reason = format!("community_profile_violation:{violation}");
    format!(
        "exit=Some(1) provider_connections=0\n--stdout--\n--stderr--\nerror: {reason}\n\
         --events--\nrun_start action=Prompt(\"hi\")\nintent_resolved\nplan_preset_resolved\n\
         community_profile_verification\n\
         tui_command_stop command=--prompt status=failed \
         failure_kind=direct_cli_command_failed stop_reason={reason}\n\
         time_profile\n\
         run_stop status=failed failure_kind=community_profile_violation stop_reason={reason}\n"
    )
}

#[test]
fn offline_community_profile_prompt_verifies_the_workspace_without_a_provider() {
    assert_eq!(
        community_snapshot(|_| {}),
        community_failure("community_schema_missing")
    );
    let schema = "schema_version: x\n";
    assert_eq!(
        community_snapshot(|ws| write_community_schema(ws, schema, None)),
        community_failure("community_schema_pin_missing")
    );
    let wrong = "0".repeat(64);
    assert_eq!(
        community_snapshot(|ws| write_community_schema(ws, schema, Some(&wrong))),
        community_failure(&format!(
            "community_schema_pin_mismatch:{wrong}!={}",
            sha256_hex(schema)
        ))
    );
    let broken = "a: [\n";
    assert_eq!(
        community_snapshot(|ws| write_community_schema(ws, broken, Some(&sha256_hex(broken)))),
        community_failure("community_schema_invalid")
    );
    assert_eq!(
        community_snapshot(|ws| write_community_schema(ws, schema, Some(&sha256_hex(schema)))),
        community_failure("community_schema_version_invalid")
    );
}

#[test]
fn community_profile_prompt_only_short_circuits_when_offline() {
    let dir = tempfile::tempdir().unwrap();
    let outcome = run_action(
        dir.path(),
        &["--prompt", "hi", "--profile", "community-mini-app"],
    );
    assert_eq!(outcome.provider_connections, 1);
    assert!(
        !event_lines(dir.path())
            .iter()
            .any(|line| line == "community_profile_verification")
    );
}

#[test]
fn setup_interaction_probe_never_starts_a_provider() {
    let expected = "exit=Some(1) provider_connections=0\n--stdout--\n\
         interaction probe setup: using <WS>/home/.commandagent/tools/interaction-probe\n\
         interaction probe setup: npm install playwright\n--stderr--\n\
         error: failed to spawn npm: No such file or directory (os error 2)\n--events--\n\
         run_start action=SetupInteractionProbe\nintent_resolved\nplan_preset_resolved\n\
         tui_command_stop command=--setup-interaction-probe status=failed \
         failure_kind=direct_cli_command_failed stop_reason=failed to spawn npm\n\
         time_profile\n\
         run_stop status=failed failure_kind=process_failure stop_reason=failed to spawn npm\n";
    assert_eq!(run_snapshot(&["--setup-interaction-probe"]), expected);
}

#[test]
fn repl_without_a_terminal_is_rejected_before_any_provider_turn() {
    let expected = "exit=Some(1) provider_connections=0\n--stdout--\n--stderr--\n\
         error: stdin is not a TTY; pass --prompt or an action flag\n--events--\n\
         run_start action=Repl\nintent_resolved\nplan_preset_resolved\n\
         run_stop status=incomplete failure_kind=process_failure \
         stop_reason=stdin is not a TTY; pass --prompt or an action flag\n";
    assert_eq!(run_snapshot(&[]), expected);
}

const UX_DEMO_BODY: [&str; 34] = [
    "model=m (flag) provider=ollama (flag) planner=m (flag) planner_provider=ollama (flag)",
    "context_budget=65536 (default) timeout=2s (flag) profile=generic (default) prompt_layout=legacy (default) narration=normal (default) footer=off (flag) stream=off (default:non_interactive) yes=false",
    "start: plain-text request → review Gate 1 → /confirm <hash> | help: /help",
    "### Plan",
    "- Goal: UX demo: build a tiny web app and recover from an interruption",
    "- Profile: generic",
    "- Port: not specified",
    "- UltraPlan accepted: 2 phases; first: scaffold",
    "- Phase list:",
    "1. ○ scaffold - Create the app shell and first route",
    "2. ○ verify - Run browser checks, repair evidence, and summarize recovery",
    "── Phase 1/2: scaffold ──",
    "#### Phase: scaffold",
    "1. ○ [implement] Write src/app/page.tsx and supporting styles (verify 1)",
    "→ Write src/app/page.tsx",
    "✓ Write ok",
    "✗ verify missing path browser-readiness.json",
    "↻ repair 1/2: browser evidence",
    "→ planning steps for phase 1/2 scaffold (m, up to 600s)",
    "planning steps 0s/10m00s",
    "planning steps 1s/10m00s",
    "… still waiting (60s/600s)",
    "planning steps 2s/10m00s",
    "[stopping: aborting current operation…] planning steps 10s/10m00s",
    "### Terminal summary",
    "- Status: interrupted · Assurance: partial (demo interrupted during provider turn)",
    "| Gate | Recorded value |",
    "| --- | --- |",
    "| task_status | interrupted |",
    "| release_gate_status | partial |",
    "| final_acceptance_status | interrupted |",
    "| browser_readiness_status | execution=not_applicable status=not_applicable |",
    "| interaction_evidence_status | execution=not_applicable status=not_applicable |",
    "| persistence_after_reload | not_applicable |",
];

#[test]
fn ux_demo_prints_the_scripted_interruption_without_recording_a_run() {
    let dir = tempfile::tempdir().unwrap();
    let outcome = run_action(dir.path(), &["--ux-demo"]);
    assert_eq!(outcome.code, Some(0));
    assert_eq!(outcome.provider_connections, 0);
    assert!(outcome.stderr.is_empty(), "{}", outcome.stderr);
    assert!(event_lines(dir.path()).is_empty());
    let stdout = normalize(dir.path(), &outcome.stdout);
    let body: Vec<&str> = stdout
        .lines()
        .filter(|line| {
            !line.starts_with("commandagent ")
                && !line.starts_with("mode=")
                && !line.starts_with("run_log=")
                && !line.starts_with("warning: build stamp is dirty")
        })
        .collect();
    assert_eq!(body[..UX_DEMO_BODY.len()], UX_DEMO_BODY);
    assert_eq!(
        body[UX_DEMO_BODY.len()..],
        [
            "- Primary stop reason: interrupted by user during demo provider turn",
            "- Phases completed: unknown",
            "- Recovery prompt: .anvil/repairs/ux-demo-recovery.md",
            "- Recovery UltraPlan: .anvil/plans/ux-demo-recovery.yaml",
            "- Suggested YAML command: /run-ultra-plan .anvil/plans/ux-demo-recovery.yaml",
            "- Next action: resume_or_rerun_command",
        ]
    );
}

#[test]
fn runs_lists_recorded_runs_without_a_provider_or_a_run_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let outcome = run_action(dir.path(), &["--runs"]);
    assert_eq!(outcome.code, Some(0));
    assert_eq!(outcome.provider_connections, 0);
    assert_eq!(outcome.stdout, "No runs found for this workspace.\n");
    assert!(event_lines(dir.path()).is_empty());
}

#[test]
fn summary_json_is_projected_for_failed_runs_but_not_for_ux_demo_or_empty_runs() {
    let dir = tempfile::tempdir().unwrap();
    let failed = run_action(dir.path(), &["--summary-json", "--plan-steps", "g"]);
    let summary: serde_json::Value =
        serde_json::from_str(failed.stdout.lines().last().unwrap()).unwrap();
    assert_eq!(
        summary["schema_version"],
        "commandagent.headless-summary/v1"
    );
    assert_eq!(summary["status"], "failed");
    assert_eq!(summary["exit_code"], 1);
    assert_eq!(summary["verdict"], "reduced");
    assert_eq!(summary["stop_class"], "direct_cli_command_failed");
    assert_eq!(summary["stop_reason"], "failed to generate step plan");
    assert_eq!(summary["next_action"], "fix_command_failure");

    let demo = run_action(dir.path(), &["--summary-json", "--ux-demo"]);
    assert_eq!(demo.code, Some(0));
    assert!(!demo.stdout.contains("headless-summary"), "{}", demo.stdout);

    let empty = tempfile::tempdir().unwrap();
    let runs = run_action(empty.path(), &["--summary-json", "--runs"]);
    assert_eq!(runs.stdout, "No runs found for this workspace.\n");
}

#[test]
fn summary_json_reports_the_community_profile_violation_without_a_provider() {
    let dir = tempfile::tempdir().unwrap();
    let outcome = run_action(
        dir.path(),
        &[
            "--summary-json",
            "--prompt",
            "hi",
            "--profile",
            "community-mini-app",
            "--offline",
        ],
    );
    assert_eq!(outcome.code, Some(1));
    assert_eq!(outcome.provider_connections, 0);
    let summary: serde_json::Value =
        serde_json::from_str(outcome.stdout.lines().last().unwrap()).unwrap();
    assert_eq!(summary["status"], "failed");
    assert_eq!(summary["exit_code"], 1);
    assert_eq!(summary["assurance"], "partial");
    assert_eq!(summary["stop_class"], "community_profile_violation");
    assert_eq!(
        summary["stop_reason"],
        "community_profile_violation:community_schema_missing"
    );
}

#[test]
fn argument_rejections_exit_two_before_any_run_starts() {
    let dir = tempfile::tempdir().unwrap();
    let outcome = run_action(dir.path(), &["--workflow", "missing.yaml"]);
    assert_eq!(
        snapshot(dir.path(), &outcome),
        "exit=Some(2) provider_connections=0\n--stdout--\n--stderr--\n\
         error: --workflow requires --origin\n--events--\n"
    );
}

#[test]
fn doctor_reports_failed_checks_without_recording_a_run() {
    let dir = tempfile::tempdir().unwrap();
    let outcome = run_action(dir.path(), &["--doctor", "--json"]);
    assert_eq!(outcome.code, Some(1));
    let report: serde_json::Value = serde_json::from_str(&outcome.stdout).unwrap();
    assert!(
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|check| check["id"] == "provider.ollama.reachable" && check["status"] == "fail")
    );
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line == "error: doctor found failed checks")
    );
    assert!(event_lines(dir.path()).is_empty());
}

fn write_events(dir: &Path, names: &[&str]) {
    let run = dir.join(".commandagent/runs/r1");
    std::fs::create_dir_all(&run).unwrap();
    let body: String = names
        .iter()
        .map(|name| format!("{{\"event\":\"{name}\"}}\n"))
        .collect();
    std::fs::write(run.join("events.jsonl"), body).unwrap();
}

fn lines_for(names: &[&str]) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    write_events(dir.path(), names);
    event_lines(dir.path())
}

#[test]
fn event_lines_keeps_time_profile_where_the_run_put_it() {
    let without = lines_for(&["run_start", "tui_command_stop", "run_stop"]);
    // Issue #1062: the line is part of the comparison, so a run with it differs from one
    // without it, at the position the run recorded it.
    let with = lines_for(&["run_start", "tui_command_stop", "time_profile", "run_stop"]);
    assert_eq!(
        with,
        [&without[0], &without[1], "time_profile", &without[2]]
    );
    assert_ne!(with, without);
    assert_eq!(
        lines_for(&["run_start", "time_profile", "tui_command_stop", "run_stop"]),
        [&without[0], "time_profile", &without[1], &without[2]]
    );
    assert_eq!(
        lines_for(&[
            "run_start",
            "tui_command_stop",
            "time_profile",
            "time_profile",
            "run_stop"
        ]),
        [
            &without[0],
            &without[1],
            "time_profile",
            "time_profile",
            &without[2]
        ]
    );
}

#[test]
fn only_the_fixed_sandbox_status_line_is_dropped_from_stdout() {
    let fixed = "⚠ sandbox not applied (mode=auto, backend=seatbelt): continuing with lexical checks only\n";
    let kept = [
        "→ implementing (model turn: m, up to 2s)\n",
        "⚠ sandbox not applied (mode=auto, backend=seatbelt): continuing with lexical checks only extra\n",
        "x ⚠ sandbox not applied (mode=auto, backend=seatbelt): continuing with lexical checks only\n",
        "⚠ sandbox not applied (mode=off, backend=seatbelt): continuing with lexical checks only\n",
        "⚠ sandbox not applied\n",
    ]
    .concat();
    assert_eq!(
        without_sandbox_status_lines(&format!("{fixed}{kept}")),
        kept
    );
    assert_eq!(
        without_sandbox_status_lines(&format!("{kept}{fixed}")),
        kept
    );
    let required =
        "⚠ sandbox not applied (mode=required, backend=landlock): commands are refused\n";
    assert_eq!(without_sandbox_status_lines(required), "");
}
