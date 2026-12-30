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

use regex::Regex;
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

static RESERVED_PORTS: Mutex<Vec<u16>> = Mutex::new(Vec::new());

fn free_port() -> u16 {
    // Five-digit ports keep the embedded baseline's port-derived lengths (such as content_len) identical on Linux and macOS.
    #[cfg(target_os = "macos")]
    const EPHEMERAL_START: u16 = 49_152;
    #[cfg(target_os = "macos")]
    const RANGE_START: u16 = 30_000;
    #[cfg(target_os = "macos")]
    const RANGE_SPAN: u16 = 16_384;
    #[cfg(not(target_os = "macos"))]
    const EPHEMERAL_START: u16 = 32_768;
    #[cfg(not(target_os = "macos"))]
    const RANGE_START: u16 = 10_000;
    #[cfg(not(target_os = "macos"))]
    const RANGE_SPAN: u16 = 22_768;
    for _ in 0..RANGE_SPAN {
        let seed = TcpListener::bind("127.0.0.1:0")
            .expect("free port seed listener")
            .local_addr()
            .expect("free port seed address")
            .port();
        let offset = seed.saturating_sub(EPHEMERAL_START) % RANGE_SPAN;
        let port = RANGE_START + offset;
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) {
            drop(listener);
            let mut reserved = RESERVED_PORTS.lock().expect("reserved ports");
            if !reserved.contains(&port) {
                reserved.push(port);
                return port;
            }
        }
    }
    panic!("no free port in range");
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
        let listener = loop {
            let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
            let port = listener.local_addr().expect("address").port();
            if !RESERVED_PORTS
                .lock()
                .expect("reserved ports")
                .contains(&port)
            {
                break listener;
            }
            drop(listener);
        };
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
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    summary: Option<Value>,
    events: Vec<Value>,
    requests: Vec<Value>,
}

#[derive(Default)]
struct CliRunOptions<'a> {
    offline: bool,
    pinned_host_env: bool,
    summary_json: bool,
    events_override: Option<&'a Path>,
    extra_env: &'a [(&'a str, &'a str)],
    all_address_flags: bool,
}

fn run_cli(workspace: &Path, server: Server, args: &[&str]) -> Run {
    run_cli_inner(
        workspace,
        server,
        args,
        CliRunOptions {
            offline: true,
            summary_json: true,
            ..Default::default()
        },
    )
}

fn run_cli_without_offline(workspace: &Path, server: Server, args: &[&str]) -> Run {
    run_cli_inner(
        workspace,
        server,
        args,
        CliRunOptions {
            summary_json: true,
            ..Default::default()
        },
    )
}

fn run_cli_with_pinned_host_env(workspace: &Path, server: Server, args: &[&str]) -> Run {
    run_cli_inner(
        workspace,
        server,
        args,
        CliRunOptions {
            offline: true,
            pinned_host_env: true,
            summary_json: true,
            ..Default::default()
        },
    )
}

fn run_cli_without_summary_json(workspace: &Path, server: Server, args: &[&str]) -> Run {
    run_cli_inner(
        workspace,
        server,
        args,
        CliRunOptions {
            offline: true,
            ..Default::default()
        },
    )
}

fn run_cli_with_shared_events(
    workspace: &Path,
    server: Server,
    args: &[&str],
    events_path: &Path,
    summary_json: bool,
) -> Run {
    run_cli_inner(
        workspace,
        server,
        args,
        CliRunOptions {
            offline: true,
            summary_json,
            events_override: Some(events_path),
            ..Default::default()
        },
    )
}

fn run_cli_with_env(
    workspace: &Path,
    server: Server,
    args: &[&str],
    extra_env: &[(&str, &str)],
) -> Run {
    run_cli_inner(
        workspace,
        server,
        args,
        CliRunOptions {
            offline: true,
            extra_env,
            ..Default::default()
        },
    )
}

fn run_cli_inner(
    workspace: &Path,
    server: Server,
    args: &[&str],
    options: CliRunOptions<'_>,
) -> Run {
    let CliRunOptions {
        offline,
        pinned_host_env,
        summary_json,
        events_override,
        extra_env,
        all_address_flags,
    } = options;
    let base_url = format!("http://{}/v1", server.address);
    let events_path = events_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| workspace.join(".commandagent/events.jsonl"));
    let state_dir = workspace.join(".commandagent/state");
    let mut command = Command::new(env!("CARGO_BIN_EXE_commandagent"));
    command
        .current_dir(workspace)
        .env("HOME", workspace.join("home"))
        .env("LC_ALL", "C")
        .env("COMMANDAGENT_EVAL_EVENTS", &events_path)
        .env_remove("OPENAI_API_KEY");
    for (key, value) in extra_env {
        command.env(key, value);
    }
    if pinned_host_env {
        command
            .env("NODE_ENV", "production")
            .env_remove("NODE_OPTIONS");
    }
    command.args([
        "--no-preset",
        "--cwd",
        workspace.to_str().unwrap(),
        "--state-dir",
        state_dir.to_str().unwrap(),
        "--provider",
        "openai-compatible",
        "--base-url",
        base_url.as_str(),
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
    ]);
    if offline {
        command.arg("--offline");
    }
    if all_address_flags {
        command.args([
            "--ollama-host",
            base_url.as_str(),
            "--lm-studio-host",
            base_url.as_str(),
        ]);
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        for flag in ["--base-url", "--ollama-host", "--lm-studio-host"] {
            let index = args
                .iter()
                .position(|arg| arg == flag)
                .unwrap_or_else(|| panic!("missing address flag {flag} in {args:?}"));
            assert_eq!(
                args[index + 1],
                base_url,
                "{flag} must point at the fake server before the run"
            );
        }
    }
    if summary_json {
        command.arg("--summary-json");
    }
    command.args(args);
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
        exit_code: output.status.code(),
        stdout,
        stderr,
        summary,
        events,
        requests,
    }
}

fn screen_error_reason(run: &Run) -> String {
    let marker = "error: ";
    let start = run
        .stderr
        .rfind(marker)
        .unwrap_or_else(|| panic!("no error line in stderr:\n{}", run.stderr));
    run.stderr[start + marker.len()..].trim_end().to_string()
}

fn assert_screen_reason_matches_run_stop(label: &str, run: &Run) -> String {
    let run_stop = latest_event_of(run, "run_stop");
    let reason = run_stop["stop_reason"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert_eq!(
        screen_error_reason(run),
        reason.trim_end(),
        "{label}: screen error reason differs from run_stop; stderr:\n{}\nrun_stop: {run_stop}",
        run.stderr
    );
    assert_eq!(
        direct_stop_reason(run),
        reason,
        "{label}: tui_command_stop stop_reason differs from run_stop"
    );
    reason
}

fn replace_workspace_and_port(text: &str, workspace: &Path, port: u16) -> String {
    let mut normalized = text.to_string();
    let workspace_text = workspace.to_string_lossy();
    if !workspace_text.is_empty() {
        normalized = normalized.replace(workspace_text.as_ref(), "<workspace>");
    }
    if let Ok(canonical) = workspace.canonicalize()
        && let Some(canonical) = canonical.to_str()
        && !canonical.is_empty()
    {
        normalized = normalized.replace(canonical, "<workspace>");
    }
    if port != 0 {
        normalized = normalized.replace(&format!("port {port}"), "port <port>");
        normalized = normalized.replace(&format!("{port} (goal)"), "<port> (goal)");
        normalized = normalized.replace(&format!(":{port}"), ":<port>");
        normalized = normalized.replace(&format!("-p {port}"), "-p <port>");
        normalized = normalized.replace(&format!("-p{port}"), "-p<port>");
    }
    normalized
}

fn expand_record_reason_placeholders(run: &Run, template: &str) -> String {
    let mut expected = template.to_string();
    for event in events_of(run, "recovery_prompt_saved") {
        let phase = event["phase_id"].as_str().unwrap_or("");
        let prompt = event["recovery_prompt_path"].as_str().unwrap_or("");
        let yaml = event["recovery_ultra_plan_path"].as_str().unwrap_or("");
        expected = expected.replace(&format!("{{prompt:{phase}}}"), prompt);
        expected = expected.replace(&format!("{{yaml:{phase}}}"), yaml);
    }
    assert!(
        !expected.contains("{prompt:") && !expected.contains("{yaml:"),
        "unexpanded recovery path placeholder: {expected}"
    );
    expected
}

fn assert_record_reason_matches_0d(
    label: &str,
    run: &Run,
    workspace: &Path,
    port: u16,
    template: &str,
) -> String {
    let reason = assert_screen_reason_matches_run_stop(label, run);
    let expected = expand_record_reason_placeholders(run, template);
    assert_eq!(
        replace_workspace_and_port(&reason, workspace, port),
        replace_workspace_and_port(&expected, workspace, port),
        "{label}: record stop reason full text differs from 0d8917f7"
    );
    reason
}

const FIX6B_READ_RECORD_REASON: &str = r#"host write refused by --allow read: phase page-setup failed: recoverable tool error repeated: read_path_missing; incomplete; Recovery artifact check: prompt_parse_ok=true, yaml_parse_ok=true, command_targets_valid=true
Paths:
- repair prompt saved: {prompt:page-setup}
- Recovery UltraPlan YAML saved: {yaml:page-setup}
Commands:
- suggested command: /ultra-plan-run --profile nextjs "$(cat {prompt:page-setup})"
- suggested YAML command: /run-ultra-plan {yaml:page-setup}"#;

const FIX6B_MODEL_RECORD_REASON: &str = r#"model write refused by --allow read: phase page-setup failed: recoverable tool error repeated: allow_policy_rejected; incomplete; Recovery artifact check: prompt_parse_ok=true, yaml_parse_ok=true, command_targets_valid=true
Paths:
- repair prompt saved: {prompt:page-setup}
- Recovery UltraPlan YAML saved: {yaml:page-setup}
Commands:
- suggested command: /ultra-plan-run --profile nextjs "$(cat {prompt:page-setup})"
- suggested YAML command: /run-ultra-plan {yaml:page-setup}"#;

const FIX6B_DEPENDENCY_RECORD_REASON: &str = r#"phase render-ui failed: step build failed verification after bounded repair: host write refused by --allow read: dependency_setup_missing: Next.js build dependency setup missing: node_modules/.bin/next, node_modules/next; failure_kind=dependency_setup_authority_required; incomplete; Recovery artifact check: prompt_parse_ok=true, yaml_parse_ok=true, command_targets_valid=true Paths: - repair prompt saved: {prompt:} - Recovery
Paths:
- repair prompt saved: {prompt:render-ui}
- Recovery UltraPlan YAML saved: {yaml:render-ui}
Commands:
- suggested command: /ultra-plan-run --profile nextjs "$(cat {prompt:render-ui})"
- suggested YAML command: /run-ultra-plan {yaml:render-ui}"#;

const FIX6B_CHMOD_RECORD_REASON: &str = r#"host write refused by --allow read: phase core profile invariant verification failed: Python CLI entrypoint not executable: src/app/main.py; incomplete; Recovery artifact check: prompt_parse_ok=true, yaml_parse_ok=true, command_targets_valid=true
Paths:
- repair prompt saved: {prompt:core}
- Recovery UltraPlan YAML saved: {yaml:core}
Commands:
- suggested command: /ultra-plan-run --profile python-cli "$(cat {prompt:core})"
- suggested YAML command: /run-ultra-plan {yaml:core}"#;

const FIX6B_UNRELATED_RECORD_REASON: &str = r#"ultra final acceptance failed after bounded repair: Python CLI must have exactly one src/<package>/main.py; found 2: src/app/main.py, src/b/main.py; incomplete; Recovery artifact check: prompt_parse_ok=true, yaml_parse_ok=true, command_targets_valid=true
Paths:
- repair prompt saved: {prompt:close-out}
- Recovery UltraPlan YAML saved: {yaml:close-out}
Commands:
- suggested command: /ultra-plan-run --profile python-cli "$(cat {prompt:close-out})"
- suggested YAML command: /run-ultra-plan {yaml:close-out}"#;

fn latest_event_of<'a>(run: &'a Run, name: &str) -> &'a Value {
    run.events
        .iter()
        .rev()
        .find(|event| event.get("event").and_then(Value::as_str) == Some(name))
        .unwrap_or_else(|| panic!("no {name} event: {:#?}", run.events))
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

fn nextjs_goal(port: u16) -> String {
    format!("Create a small Next.js app on port {port}")
}

fn nextjs_ultra_plan(port: u16) -> String {
    format!(
        "goal: \"Create a small Next.js app on port {port}\"\nprofile: \"nextjs\"\nstyle: \"default\"\nintent: \"create\"\nphases:\n  - id: \"page-setup\"\n    prompt: \"Create the Next.js page\"\n  - id: \"finish\"\n    prompt: \"Finish and verify the Next.js app\"\n"
    )
}

const NEXTJS_STEP_PLAN: &str = r#"{"goal":"Scaffold Next.js app","steps":[{"id":"scaffold","kind":"setup","expected_result":"pass","instruction":"Create the Next.js app shell","expected_paths":["package.json","src/app/page.tsx"],"verify":[]}]}"#;

fn nextjs_responder_for(port: u16) -> impl Fn(usize, &Value) -> String + Send + 'static {
    move |_index, body| {
        let text = request_text(body);
        if text.contains("Create an UltraPlan YAML for this task") {
            openai_text(&nextjs_ultra_plan(port))
        } else if text.contains("Create a step plan for this task") {
            openai_text(NEXTJS_STEP_PLAN)
        } else if text.contains("Execute exactly one StepPlan step") {
            openai_text("I cannot create files while writes are refused.")
        } else {
            openai_text("noted")
        }
    }
}

#[test]
fn headless_ultra_plan_entries_read_only_block_nextjs_scaffold_and_stay_non_full() {
    for kind in ["run-ultra-plan", "ultra-plan-run"] {
        let workspace = scratch_workspace(&format!("nextjs-{kind}"));
        let port = free_port();
        let plan_text = nextjs_ultra_plan(port);
        let goal = nextjs_goal(port);
        let plan_path = workspace.join("ultra-plan.yaml");
        std::fs::write(&plan_path, &plan_text).unwrap();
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
                goal.as_str(),
            ]
        };
        let server = Server::spawn(nextjs_responder_for(port));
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
        let port = free_port();
        let plan_text = nextjs_ultra_plan(port);
        let plan_path = workspace.join("ultra-plan.yaml");
        std::fs::write(&plan_path, plan_text).unwrap();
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
        let server = Server::spawn(nextjs_responder_for(port));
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
    std::fs::write(
        workspace.join("src/app/main.py"),
        "#!/usr/bin/env python3\nimport argparse\nimport sys\n\n\ndef main() -> int:\n    parser = argparse.ArgumentParser(prog=\"app\")\n    parser.parse_args()\n    data = sys.stdin.read().strip() or \"empty\"\n    print(f\"app: {data}\")\n    return 0\n\n\nif __name__ == \"__main__\":\n    raise SystemExit(main())\n",
    )
    .unwrap();
    std::fs::write(
        workspace.join("README.md"),
        "# app\n\n```console\n$ python3 src/app/main.py\napp: empty\n```\n",
    )
    .unwrap();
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

fn nextjs_work_phase_plan(port: u16) -> String {
    format!(
        "goal: \"Create a Next.js app on port {port}\"\nprofile: \"nextjs\"\nstyle: \"default\"\nintent: \"create\"\nphases:\n  - id: \"page-work\"\n    prompt: \"Build the page component\"\n  - id: \"finish-work\"\n    prompt: \"Confirm the page component\"\n"
    )
}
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
    let port = free_port();
    std::fs::write(
        workspace.join("ultra-plan.yaml"),
        nextjs_work_phase_plan(port),
    )
    .unwrap();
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
    let port = free_port();
    std::fs::create_dir_all(web.join("src/app")).unwrap();
    let user_package =
        format!(r#"{{"name":"nested-web","scripts":{{"dev":"next dev -p {port}"}}}}"#);
    std::fs::write(web.join("package.json"), &user_package).unwrap();
    std::fs::write(
        workspace.join("ultra-plan.yaml"),
        nextjs_work_phase_plan(port),
    )
    .unwrap();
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
    repl_pty_command_line_for(workspace, state_dir, base_url, "python-cli", Some("2"))
}

fn repl_pty_command_line_for(
    workspace: &Path,
    state_dir: &Path,
    base_url: &str,
    profile: &str,
    max_iterations: Option<&str>,
) -> String {
    let bin = env!("CARGO_BIN_EXE_commandagent");
    let workspace = workspace.to_str().expect("workspace path");
    let state_dir = state_dir.to_str().expect("state path");
    let mut args = vec![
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
    ];
    if let Some(max_iterations) = max_iterations {
        args.push("--max-iterations");
        args.push(max_iterations);
    }
    args.extend([
        "--no-preset",
        "--no-footer",
        "--allow",
        "read",
        "--profile",
        profile,
        "--intent",
        "create",
        "--lang",
        "en",
    ]);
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
        let second_stream = streams
            .iter()
            .find(|path| *path != refused[0])
            .expect("run 2 event stream");
        let second_events = std::fs::read_to_string(second_stream).unwrap_or_default();
        let second_stop_reason = second_events
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .rfind(|event| event["event"] == "tui_command_stop")
            .and_then(|event| event["stop_reason"].as_str().map(str::to_string))
            .unwrap_or_default();
        assert!(
            !second_stop_reason.contains("--allow"),
            "run 2 reason must not inherit run 1's scope refusal: {second_stop_reason}"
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

fn direct_stop_reason(run: &Run) -> String {
    events_of(run, "tui_command_stop")
        .into_iter()
        .last()
        .and_then(|event| event["stop_reason"].as_str())
        .unwrap_or_default()
        .to_string()
}

fn saved_repair_guides(workspace: &Path) -> Vec<(PathBuf, String)> {
    let dir = workspace.join(".commandagent/repairs");
    let mut guides = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Ok(text) = std::fs::read_to_string(&path) {
                guides.push((path, text));
            }
        }
    }
    guides.sort();
    guides
}

fn assert_saved_guides_name_scope_when_reason(workspace: &Path, reason: &str, scope: &str) {
    let guides = saved_repair_guides(workspace);
    let mut checked = false;
    for (path, text) in &guides {
        if text.contains(reason) {
            checked = true;
            assert!(
                text.contains(scope),
                "{} carries `{reason}` without `{scope}`:\n{text}",
                path.display()
            );
        }
    }
    assert!(
        checked,
        "no saved repair guide carries `{reason}`; guides: {:#?}",
        guides.iter().map(|(path, _)| path).collect::<Vec<_>>()
    );
}

fn nextjs_read_only_responder_for(port: u16) -> impl Fn(usize, &Value) -> String + Send + 'static {
    move |_index, body| {
        let text = request_text(body);
        if text.contains("Create an UltraPlan YAML for this task") {
            openai_text(&nextjs_ultra_plan(port))
        } else if text.contains("Create a step plan for this task") {
            openai_text(NEXTJS_STEP_PLAN)
        } else {
            openai_tool_call("Read", json!({"path": "src/app/page.tsx"}))
        }
    }
}

#[test]
fn headless_nextjs_read_only_repeated_missing_read_names_scope() {
    let workspace = scratch_workspace("fix5-read-repeat");
    let port = free_port();
    let goal = nextjs_goal(port);
    let server = Server::spawn(nextjs_read_only_responder_for(port));
    let run = run_cli(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "nextjs",
            "--ultra-plan-run",
            goal.as_str(),
        ],
    );
    let stop_reason = direct_stop_reason(&run);
    assert!(!run.success, "{stop_reason}");
    assert_eq!(run.exit_code, Some(1), "{stop_reason}");
    assert!(
        stop_reason.contains("recoverable tool error repeated: read_path_missing"),
        "final reason must keep the original reason: {stop_reason}"
    );
    assert!(
        stop_reason.contains("--allow read"),
        "final reason must name the --allow scope: {stop_reason}"
    );
    assert!(
        stop_reason.starts_with("host write refused by --allow read: "),
        "CommandAgent's own refused host write must use the host-write sentence: {stop_reason}"
    );
    assert_eq!(
        stop_reason
            .matches("host write refused by --allow read")
            .count(),
        1,
        "the scope part must appear once: {stop_reason}"
    );
    let summary = run
        .summary
        .as_ref()
        .unwrap_or_else(|| panic!("no summary JSON: {}", run.stdout));
    assert!(
        summary["stop_reason"]
            .as_str()
            .unwrap_or_default()
            .contains("--allow read"),
        "{summary}"
    );
    let run_stop = events_of(&run, "run_stop")
        .into_iter()
        .last()
        .unwrap_or_else(|| panic!("no run_stop event"));
    assert!(
        run_stop["stop_reason"]
            .as_str()
            .unwrap_or_default()
            .contains("--allow read"),
        "{run_stop}"
    );
    assert_saved_guides_name_scope_when_reason(&workspace, "read_path_missing", "--allow read");
}

fn nextjs_model_write_responder_for(
    port: u16,
) -> impl Fn(usize, &Value) -> String + Send + 'static {
    move |_index, body| {
        let text = request_text(body);
        if text.contains("Create an UltraPlan YAML for this task") {
            openai_text(&nextjs_ultra_plan(port))
        } else if text.contains("Create a step plan for this task") {
            openai_text(NEXTJS_STEP_PLAN)
        } else {
            openai_tool_call(
                "Write",
                json!({"path": "src/app/page.tsx", "content": "export default function Page(){return null;}\n"}),
            )
        }
    }
}

#[test]
fn headless_nextjs_read_only_model_write_refusal_names_scope() {
    let workspace = scratch_workspace("fix5-model-write");
    let port = free_port();
    let goal = nextjs_goal(port);
    let server = Server::spawn(nextjs_model_write_responder_for(port));
    let run = run_cli(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "nextjs",
            "--ultra-plan-run",
            goal.as_str(),
        ],
    );
    let stop_reason = direct_stop_reason(&run);
    assert!(!run.success, "{stop_reason}");
    assert!(
        stop_reason.contains("recoverable tool error repeated: allow_policy_rejected"),
        "final reason must keep the original reason: {stop_reason}"
    );
    assert!(
        stop_reason.contains("--allow read"),
        "final reason must name the --allow scope: {stop_reason}"
    );
    assert!(
        stop_reason.starts_with("model write refused by --allow read: "),
        "a refused model write must use the model-write sentence: {stop_reason}"
    );
    assert_eq!(
        stop_reason
            .matches("model write refused by --allow read")
            .count(),
        1,
        "the scope part must appear once: {stop_reason}"
    );
    assert!(
        !stop_reason.contains("host write refused"),
        "a refused model write must not use the host-write sentence: {stop_reason}"
    );
    let summary = run
        .summary
        .as_ref()
        .unwrap_or_else(|| panic!("no summary JSON: {}", run.stdout));
    assert!(
        summary["stop_reason"]
            .as_str()
            .unwrap_or_default()
            .contains("--allow read"),
        "{summary}"
    );
    assert_saved_guides_name_scope_when_reason(&workspace, "allow_policy_rejected", "--allow read");
    for (path, text) in saved_repair_guides(&workspace) {
        if text.contains("allow_policy_rejected") {
            assert!(
                !text.contains("host write refused"),
                "{} mixes the model-write refusal with the host-write sentence:\n{text}",
                path.display()
            );
        }
    }
}

fn fix5_nextjs_ui_plan(port: u16) -> String {
    format!(
        "goal: \"Create a small Next.js app on port {port}\"\nprofile: \"nextjs\"\nstyle: \"default\"\nintent: \"create\"\nphases:\n  - id: \"render-ui\"\n    prompt: \"Build the interface for the app\"\n  - id: \"close-out\"\n    prompt: \"Report the result\"\n"
    )
}

fn dependency_setup_authority_responder_for(
    port: u16,
) -> impl Fn(usize, &Value) -> String + Send + 'static {
    move |_index, body| {
        let text = request_text(body);
        if text.contains("Create an UltraPlan YAML for this task") {
            openai_text(&fix5_nextjs_ui_plan(port))
        } else if text.contains("Create a step plan for this task") {
            openai_text(
                r#"{"goal":"Build the interface","steps":[{"id":"build","kind":"verify","expected_result":"pass","instruction":"Verify the Next.js build","expected_paths":[],"verify":["npm run build"]}]}"#,
            )
        } else if last_message_is_tool_result(body) {
            openai_text("done")
        } else {
            openai_tool_call("Read", json!({"path": "src/app/page.js"}))
        }
    }
}

#[test]
fn headless_nextjs_read_only_dependency_setup_failure_names_scope() {
    let workspace = scratch_workspace("fix5-deps-authority");
    let port = free_port();
    let goal = nextjs_goal(port);
    std::fs::create_dir_all(workspace.join("src/app")).unwrap();
    std::fs::write(
        workspace.join("package.json"),
        format!(
            r#"{{"name":"fix5-app","scripts":{{"build":"next build","dev":"next dev -p {port}","start":"next start -p {port}"}},"dependencies":{{"next":"^14.2.0","react":"^18.3.0","react-dom":"^18.3.0"}}}}"#
        ),
    )
    .unwrap();
    std::fs::write(
        workspace.join("src/app/layout.js"),
        "export default function Layout({children}){return children;}\n",
    )
    .unwrap();
    std::fs::write(
        workspace.join("src/app/page.js"),
        "export default function Page(){return <>ok</>;}\n",
    )
    .unwrap();
    std::fs::write(workspace.join("src/app/globals.css"), "body{margin:0}\n").unwrap();
    let server = Server::spawn(dependency_setup_authority_responder_for(port));
    let run = run_cli_without_offline(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "nextjs",
            "--ultra-plan-run",
            goal.as_str(),
        ],
    );
    let stop_reason = direct_stop_reason(&run);
    assert!(!run.success, "{stop_reason}");
    assert!(
        stop_reason.contains("dependency_setup_missing"),
        "final reason must keep the original reason: {stop_reason}"
    );
    assert!(
        stop_reason.contains("dependency_setup_authority_required"),
        "final reason must keep the dependency kind: {stop_reason}"
    );
    assert!(
        stop_reason.contains("--allow read"),
        "final reason must name the --allow scope: {stop_reason}"
    );
    let scope_at = stop_reason
        .find("host write refused by --allow read: ")
        .unwrap_or_else(|| panic!("missing host-write sentence: {stop_reason}"));
    let reason_at = stop_reason
        .find("dependency_setup_missing")
        .unwrap_or_else(|| panic!("missing original reason: {stop_reason}"));
    assert!(scope_at < reason_at, "{stop_reason}");
    assert_eq!(
        stop_reason
            .matches("host write refused by --allow read")
            .count(),
        1,
        "the scope part must appear once: {stop_reason}"
    );
    assert!(
        !events_of(&run, "host_write_suppressed").is_empty(),
        "{:#?}",
        run.events
    );
    let summary = run
        .summary
        .as_ref()
        .unwrap_or_else(|| panic!("no summary JSON: {}", run.stdout));
    assert!(
        summary["stop_reason"]
            .as_str()
            .unwrap_or_default()
            .contains("--allow read"),
        "{summary}"
    );
    assert_saved_guides_name_scope_when_reason(
        &workspace,
        "dependency_setup_missing",
        "--allow read",
    );
}

fn repl_nextjs_read_only_response_for(
    port: u16,
) -> impl Fn(usize, &Value) -> String + Send + 'static {
    move |_index, body| {
        let text = request_text(body);
        if text.contains("Create an UltraPlan YAML for this task") {
            openai_text(&nextjs_ultra_plan(port))
        } else if text.contains("Create a step plan for this task") {
            openai_text(NEXTJS_STEP_PLAN)
        } else {
            openai_tool_call("Read", json!({"path": "src/app/page.tsx"}))
        }
    }
}

#[test]
fn repl_nextjs_read_only_repeated_missing_read_offers_approval_required() {
    let workspace = scratch_workspace("fix5-repl-read-repeat");
    let state_dir = workspace.join(".commandagent/state");
    let port = free_port();
    let goal = nextjs_goal(port);
    let server = Server::spawn(repl_nextjs_read_only_response_for(port));
    let base_url = format!("http://{}/v1", server.address);
    let command_line = repl_pty_command_line_for(&workspace, &state_dir, &base_url, "nextjs", None);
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
        let mark = session.mark();
        let offset = pty_wait::file_len(&transcript);
        session.send(format!("{goal}\r").as_bytes())?;
        let hash = session.wait_for_gate_one_hash(&transcript, offset, pty_wait::STEP_TIMEOUT)?;
        session.wait_for_text_then_prompt("Gate 1", mark, pty_wait::STEP_TIMEOUT)?;
        let mark = session.mark();
        let offset = pty_wait::file_len(&transcript);
        session.send(format!("/confirm {hash}\r").as_bytes())?;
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
        let text = std::fs::read_to_string(&transcript).unwrap();
        let section = text.get(offset..).unwrap_or_default().to_string();
        assert!(
            section.contains("- approval_required: available"),
            "REPL Gate 4 must offer approval_required:\n{section}"
        );
        assert!(
            section.contains(
                "this run's confirmation grants: read; other commands are refused. The refusal message names that scope as --allow."
            ),
            "REPL Gate 4 must name the --allow scope:\n{section}"
        );
        assert!(
            !section.contains("- elevated_model: available"),
            "REPL Gate 4 must not fall back to retry with the same request:\n{section}"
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
    result.expect("repl read-only repeated read session");
}

const FIX5_PYTHON_PLAN: &str = "goal: \"Create a small Python CLI\"\nprofile: \"python-cli\"\nstyle: \"default\"\nintent: \"create\"\nphases:\n  - id: \"core\"\n    prompt: \"Implement the core behavior\"\n  - id: \"close-out\"\n    prompt: \"Report the result\"\n";
const FIX5_PYTHON_COMPILE_STEP_PLAN: &str = r#"{"goal":"Validate the Python CLI","steps":[{"id":"validate-cli","kind":"verify","expected_result":"pass","instruction":"Validate the CLI","expected_paths":[],"verify":["python3 -m compileall -q src"]}]}"#;
const FIX5_PYTHON_MARKER_STEP_PLAN: &str = r#"{"goal":"Verify unrelated marker","steps":[{"id":"marker","kind":"verify","expected_result":"pass","instruction":"Check an unrelated marker","expected_paths":[],"verify":["test -f unrelated-marker.txt"]}]}"#;

fn fix5_python_responder(
    step_plan: &'static str,
) -> impl Fn(usize, &Value) -> String + Send + 'static {
    move |_index, body| {
        let text = request_text(body);
        if text.contains("Create an UltraPlan YAML for this task") {
            openai_text(FIX5_PYTHON_PLAN)
        } else if text.contains("Create a step plan for this task") {
            openai_text(step_plan)
        } else if last_message_is_tool_result(body) {
            openai_text("done")
        } else {
            openai_tool_call("Read", json!({"path": "src/app/main.py"}))
        }
    }
}

fn nextjs_scaffold_done_responder_for(
    port: u16,
) -> impl Fn(usize, &Value) -> String + Send + 'static {
    move |_index, body| {
        let text = request_text(body);
        if text.contains("Create an UltraPlan YAML for this task") {
            openai_text(&nextjs_ultra_plan(port))
        } else if text.contains("Create a step plan for this task") {
            openai_text(NEXTJS_STEP_PLAN)
        } else {
            openai_text("done")
        }
    }
}

const FIX5_NEXTJS_UI_STEP_PLAN: &str = r#"{"goal":"Wire the interface","steps":[{"id":"wire","kind":"implement","instruction":"Wire the UI","expected_paths":[],"verify":[]}]}"#;

fn nextjs_model_bash_responder_for(port: u16) -> impl Fn(usize, &Value) -> String + Send + 'static {
    move |_index, body| {
        let text = request_text(body);
        if text.contains("Create an UltraPlan YAML for this task") {
            openai_text(&fix5_nextjs_ui_plan(port))
        } else if text.contains("Create a step plan for this task") {
            openai_text(FIX5_NEXTJS_UI_STEP_PLAN)
        } else if last_message_is_tool_result(body) {
            openai_text("done")
        } else {
            openai_tool_call("Bash", json!({"command": "npm install"}))
        }
    }
}

fn nextjs_read_unrelated_missing_responder_for(
    port: u16,
) -> impl Fn(usize, &Value) -> String + Send + 'static {
    move |_index, body| {
        let text = request_text(body);
        if text.contains("Create an UltraPlan YAML for this task") {
            openai_text(&nextjs_ultra_plan(port))
        } else if text.contains("Create a step plan for this task") {
            openai_text(NEXTJS_STEP_PLAN)
        } else {
            openai_tool_call("Read", json!({"path": "src/app/unrelated.tsx"}))
        }
    }
}

fn nextjs_model_write_outside_responder_for(
    port: u16,
) -> impl Fn(usize, &Value) -> String + Send + 'static {
    move |_index, body| {
        let text = request_text(body);
        if text.contains("Create an UltraPlan YAML for this task") {
            openai_text(&fix5_nextjs_ui_plan(port))
        } else if text.contains("Create a step plan for this task") {
            openai_text(FIX5_NEXTJS_UI_STEP_PLAN)
        } else if last_message_is_tool_result(body) {
            openai_text("done")
        } else {
            openai_tool_call(
                "Write",
                json!({"path": "../escape.tsx", "content": "export default function Page(){return null;}\n"}),
            )
        }
    }
}

fn write_two_python_packages(workspace: &Path) {
    for package in ["app", "b"] {
        let entrypoint = workspace.join(format!("src/{package}/main.py"));
        std::fs::create_dir_all(entrypoint.parent().unwrap()).unwrap();
        exec_fixture::stage(&entrypoint, Some(PYTHON_WORKSPACE_MAIN), "644");
    }
    std::fs::write(workspace.join("pyproject.toml"), PYTHON_WORKSPACE_PYPROJECT).unwrap();
}

#[test]
fn headless_allow_policy_bash_refusal_is_not_linked_to_host_writes() {
    let workspace = scratch_workspace("fix5-bash-read");
    let port = free_port();
    let goal = nextjs_goal(port);
    let server = Server::spawn(nextjs_model_bash_responder_for(port));
    let run = run_cli(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "nextjs",
            "--ultra-plan-run",
            goal.as_str(),
        ],
    );
    let stop_reason = direct_stop_reason(&run);
    assert!(!run.success, "{stop_reason}");
    assert!(
        stop_reason.contains("recoverable tool error repeated: allow_policy_rejected"),
        "{stop_reason}"
    );
    assert!(
        !stop_reason.contains("--allow"),
        "a refused Bash command must not name the host-write scope: {stop_reason}"
    );
    assert!(
        !stop_reason.contains("host write refused") && !stop_reason.contains("model write refused"),
        "a refused Bash command must not use a write-refusal sentence: {stop_reason}"
    );
}

#[test]
fn headless_allow_policy_write_outside_workspace_is_not_linked() {
    let workspace = scratch_workspace("fix5-write-outside");
    let port = free_port();
    let goal = nextjs_goal(port);
    let server = Server::spawn(nextjs_model_write_outside_responder_for(port));
    let run = run_cli(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "nextjs",
            "--ultra-plan-run",
            goal.as_str(),
        ],
    );
    let stop_reason = direct_stop_reason(&run);
    assert!(!run.success, "{stop_reason}");
    assert!(
        stop_reason.contains("recoverable tool error repeated: allow_policy_rejected"),
        "{stop_reason}"
    );
    assert!(
        !stop_reason.contains("--allow")
            && !stop_reason.contains("model write refused")
            && !stop_reason.contains("host write refused"),
        "a write outside the workspace must not be linked: {stop_reason}"
    );
    assert!(!workspace.parent().unwrap().join("escape.tsx").exists());
}

#[test]
fn headless_read_only_unrelated_missing_read_is_not_linked() {
    let workspace = scratch_workspace("fix5-read-unrelated");
    let port = free_port();
    let goal = nextjs_goal(port);
    let server = Server::spawn(nextjs_read_unrelated_missing_responder_for(port));
    let run = run_cli(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "nextjs",
            "--ultra-plan-run",
            goal.as_str(),
        ],
    );
    let stop_reason = direct_stop_reason(&run);
    assert!(!run.success, "{stop_reason}");
    assert!(
        stop_reason.contains("recoverable tool error repeated: read_path_missing"),
        "{stop_reason}"
    );
    assert!(
        !stop_reason.contains("--allow") && !stop_reason.contains("host write refused"),
        "a read of a path that was not refused must not be linked: {stop_reason}"
    );
}

#[test]
fn read_only_two_package_cardinality_failure_does_not_name_scope() {
    let variants: [(&str, Vec<&str>); 2] =
        [("read", vec!["--allow", "read"]), ("yes", vec!["--yes"])];
    for (label, policy) in variants {
        let workspace = scratch_workspace(&format!("fix5-two-packages-{label}"));
        write_two_python_packages(&workspace);
        let server = Server::spawn(fix5_python_responder(FIX5_PYTHON_COMPILE_STEP_PLAN));
        let mut args = policy;
        args.extend([
            "--profile",
            "python-cli",
            "--ultra-plan-run",
            "Create a small Python CLI",
        ]);
        let run = run_cli(&workspace, server, &args);
        let stop_reason = direct_stop_reason(&run);
        assert!(!run.success, "{label}: {stop_reason}");
        assert!(
            stop_reason.contains("must have exactly one src/<package>/main.py"),
            "{label}: {stop_reason}"
        );
        assert!(
            !stop_reason.contains("--allow"),
            "{label}: the cardinality failure must not name a refused chmod: {stop_reason}"
        );
        if label == "read" {
            assert!(
                events_of(&run, "host_write_suppressed")
                    .iter()
                    .any(|event| event["operation"] == "chmod"),
                "{label}: expected a refused chmod: {:#?}",
                run.events
            );
        }
        for package in ["app", "b"] {
            assert_eq!(
                std::fs::read_to_string(workspace.join(format!("src/{package}/main.py"))).unwrap(),
                PYTHON_WORKSPACE_MAIN
            );
        }
    }
}

#[test]
fn read_only_compile_error_while_refused_path_missing_does_not_name_scope() {
    let workspace = scratch_workspace("fix5-compile-error");
    let entrypoint = workspace.join("src/app/main.py");
    std::fs::create_dir_all(entrypoint.parent().unwrap()).unwrap();
    std::fs::write(&entrypoint, "def broken(:\n    pass\n").unwrap();
    let server = Server::spawn(fix5_python_responder(FIX5_PYTHON_COMPILE_STEP_PLAN));
    let run = run_cli(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "python-cli",
            "--ultra-plan-run",
            "Create a small Python CLI",
        ],
    );
    let stop_reason = direct_stop_reason(&run);
    assert!(!run.success, "{stop_reason}");
    assert!(
        stop_reason.contains("implementation_compile_error"),
        "{stop_reason}"
    );
    assert!(
        !stop_reason.contains("--allow"),
        "a compile-error failure must not name the refused write/path: {stop_reason}"
    );
    let suppressed = events_of(&run, "host_write_suppressed");
    assert!(
        suppressed
            .iter()
            .any(|event| event["path"] == "pyproject.toml" && event["operation"] == "write"),
        "{suppressed:#?}"
    );
    assert!(
        !workspace.join("pyproject.toml").exists(),
        "refused pyproject.toml must stay missing"
    );
}

#[test]
fn read_only_unrelated_verify_failure_does_not_name_scope() {
    let workspace = scratch_workspace("fix5-verify-failure");
    let entrypoint = workspace.join("src/app/main.py");
    std::fs::create_dir_all(entrypoint.parent().unwrap()).unwrap();
    exec_fixture::stage(&entrypoint, Some(PYTHON_WORKSPACE_MAIN), "755");
    let server = Server::spawn(fix5_python_responder(FIX5_PYTHON_MARKER_STEP_PLAN));
    let run = run_cli(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "python-cli",
            "--ultra-plan-run",
            "Create a small Python CLI",
        ],
    );
    let stop_reason = direct_stop_reason(&run);
    assert!(!run.success, "{stop_reason}");
    assert!(
        stop_reason.contains("test -f unrelated-marker.txt"),
        "{stop_reason}"
    );
    assert!(
        !stop_reason.contains("--allow"),
        "an unrelated verify-command failure must not name the refused host write: {stop_reason}"
    );
    assert!(
        events_of(&run, "host_write_suppressed")
            .iter()
            .any(|event| event["path"] == "pyproject.toml"),
        "{:#?}",
        run.events
    );
}

#[test]
fn read_only_invalid_user_build_script_does_not_name_scope() {
    let workspace = scratch_workspace("fix5-c4-invalid-script");
    let port = free_port();
    let goal = nextjs_goal(port);
    std::fs::create_dir_all(workspace.join("src/app")).unwrap();
    let user_package = format!(
        r#"{{"name":"user-web","version":"1.0.0","private":true,"scripts":{{"build":"node build.js","dev":"next dev -p {port}","start":"next start -p {port}"}},"dependencies":{{"next":"^14.2.0","react":"^18.3.0","react-dom":"^18.3.0"}}}}"#
    );
    std::fs::write(workspace.join("package.json"), &user_package).unwrap();
    std::fs::write(
        workspace.join("src/app/layout.js"),
        "export default function Layout({children}){return children;}\n",
    )
    .unwrap();
    std::fs::write(
        workspace.join("src/app/page.js"),
        "export default function Page(){return <>ok</>;}\n",
    )
    .unwrap();
    std::fs::write(workspace.join("src/app/globals.css"), "body{margin:0}\n").unwrap();
    let server = Server::spawn(nextjs_scaffold_done_responder_for(port));
    let run = run_cli(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "nextjs",
            "--ultra-plan-run",
            goal.as_str(),
        ],
    );
    let stop_reason = direct_stop_reason(&run);
    assert!(!run.success, "{stop_reason}");
    assert!(
        stop_reason.contains("scripts.build must be exactly `next build`"),
        "{stop_reason}"
    );
    assert!(
        !stop_reason.contains("--allow"),
        "C4: an invalid script failure must not name the refused package.json repair: {stop_reason}"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join("package.json")).unwrap(),
        user_package,
        "the user's package.json must stay byte-for-byte unchanged"
    );
    assert!(
        events_of(&run, "host_write_suppressed")
            .iter()
            .any(|event| {
                event["path"] == "package.json"
                    && event["operation"] == "write"
                    && event["trigger"] == "manifest_repair"
            }),
        "{:#?}",
        run.events
    );
}

#[test]
fn headless_error_line_names_read_path_refusal_without_summary_json() {
    let workspace = scratch_workspace("fix6-error-read");
    let port = free_port();
    let goal = nextjs_goal(port);
    let server = Server::spawn(nextjs_read_only_responder_for(port));
    let run = run_cli_without_summary_json(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "nextjs",
            "--ultra-plan-run",
            goal.as_str(),
        ],
    );
    assert!(!run.success, "{}\n{}", run.stdout, run.stderr);
    assert_eq!(run.exit_code, Some(1), "{}\n{}", run.stdout, run.stderr);
    let reason =
        assert_record_reason_matches_0d("read", &run, &workspace, port, FIX6B_READ_RECORD_REASON);
    assert!(
        reason.starts_with("host write refused by --allow read: "),
        "{reason}"
    );
    assert!(reason.contains("read_path_missing"), "{reason}");
    assert_eq!(
        reason.matches("host write refused by --allow read").count(),
        1,
        "{reason}"
    );
}

#[test]
fn headless_error_line_names_model_write_refusal_without_summary_json() {
    let workspace = scratch_workspace("fix6-error-model-write");
    let port = free_port();
    let goal = nextjs_goal(port);
    let server = Server::spawn(nextjs_model_write_responder_for(port));
    let run = run_cli_without_summary_json(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "nextjs",
            "--ultra-plan-run",
            goal.as_str(),
        ],
    );
    assert!(!run.success, "{}\n{}", run.stdout, run.stderr);
    assert_eq!(run.exit_code, Some(1), "{}\n{}", run.stdout, run.stderr);
    let reason = assert_record_reason_matches_0d(
        "model-write",
        &run,
        &workspace,
        port,
        FIX6B_MODEL_RECORD_REASON,
    );
    assert!(
        reason.starts_with("model write refused by --allow read: "),
        "{reason}"
    );
    assert!(reason.contains("allow_policy_rejected"), "{reason}");
    assert_eq!(
        reason
            .matches("model write refused by --allow read")
            .count(),
        1,
        "{reason}"
    );
}

#[test]
fn headless_error_line_names_dependency_refusal_once_without_summary_json() {
    let workspace = scratch_workspace("fix6-error-dependency");
    let port = free_port();
    let goal = nextjs_goal(port);
    write_fix5_dependency_workspace(&workspace, port);
    let fixed_path = "/usr/bin:/bin";
    let server = Server::spawn(dependency_setup_authority_responder_for(port));
    let run = run_cli_inner(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "nextjs",
            "--ultra-plan-run",
            goal.as_str(),
        ],
        CliRunOptions {
            offline: false,
            extra_env: &[("PATH", fixed_path)],
            ..Default::default()
        },
    );
    assert!(!run.success, "{}\n{}", run.stdout, run.stderr);
    assert_eq!(run.exit_code, Some(1), "{}\n{}", run.stdout, run.stderr);
    let reason = assert_record_reason_matches_0d(
        "dependency",
        &run,
        &workspace,
        port,
        FIX6B_DEPENDENCY_RECORD_REASON,
    );
    assert!(
        reason.contains("host write refused by --allow read: "),
        "{reason}"
    );
    assert!(reason.contains("dependency_setup_missing"), "{reason}");
    assert_eq!(
        reason.matches("host write refused by --allow read").count(),
        1,
        "{reason}"
    );
}

#[test]
fn headless_error_line_names_chmod_refusal_without_summary_json() {
    let workspace = scratch_workspace("fix6-error-chmod");
    prepare_python_workspace(&workspace, "644");
    let server = Server::spawn(fix5_python_responder(FIX5_PYTHON_COMPILE_STEP_PLAN));
    let run = run_cli_without_summary_json(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "python-cli",
            "--ultra-plan-run",
            "Create a small Python CLI",
        ],
    );
    assert!(!run.success, "{}\n{}", run.stdout, run.stderr);
    assert_eq!(run.exit_code, Some(1), "{}\n{}", run.stdout, run.stderr);
    let reason =
        assert_record_reason_matches_0d("chmod", &run, &workspace, 0, FIX6B_CHMOD_RECORD_REASON);
    assert!(
        reason.starts_with("host write refused by --allow read: "),
        "{reason}"
    );
    assert!(reason.contains("main.py"), "{reason}");
    assert_eq!(
        reason.matches("host write refused by --allow read").count(),
        1,
        "{reason}"
    );
}

#[test]
fn headless_error_line_leaves_unrelated_cardinality_failure_unprefixed() {
    let workspace = scratch_workspace("fix6-error-unrelated");
    write_two_python_packages(&workspace);
    let server = Server::spawn(fix5_python_responder(FIX5_PYTHON_COMPILE_STEP_PLAN));
    let run = run_cli_without_summary_json(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "python-cli",
            "--ultra-plan-run",
            "Create a small Python CLI",
        ],
    );
    assert!(!run.success, "{}\n{}", run.stdout, run.stderr);
    assert_eq!(run.exit_code, Some(1), "{}\n{}", run.stdout, run.stderr);
    let reason = assert_record_reason_matches_0d(
        "unrelated",
        &run,
        &workspace,
        0,
        FIX6B_UNRELATED_RECORD_REASON,
    );
    assert!(
        reason.contains("must have exactly one src/<package>/main.py"),
        "{reason}"
    );
    assert!(!reason.contains("--allow"), "{reason}");
    assert!(!run.stderr.contains("--allow"), "{}", run.stderr);
    let compared_stderr = run
        .stderr
        .lines()
        .filter(|line| !line.starts_with("warning: workspace is not Git-managed;"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        compared_stderr,
        format!("error: {reason}"),
        "{}",
        run.stderr
    );
}

#[test]
fn headless_error_line_redacts_secret_value_in_path() {
    let canary = "h1609redactcanary7a";
    let workspace = scratch_workspace("fix6-redact");
    let entrypoint = workspace.join(format!("src/{canary}/main.py"));
    std::fs::create_dir_all(entrypoint.parent().unwrap()).unwrap();
    exec_fixture::stage(&entrypoint, Some(PYTHON_WORKSPACE_MAIN), "644");
    std::fs::write(workspace.join("pyproject.toml"), PYTHON_WORKSPACE_PYPROJECT).unwrap();
    let server = Server::spawn(fix5_python_responder(FIX5_PYTHON_COMPILE_STEP_PLAN));
    let run = run_cli_with_env(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "python-cli",
            "--ultra-plan-run",
            "Create a small Python CLI",
        ],
        &[("OPENAI_API_KEY", canary)],
    );
    assert!(!run.success, "{}\n{}", run.stdout, run.stderr);
    assert_eq!(run.exit_code, Some(1), "{}\n{}", run.stdout, run.stderr);
    let reason = assert_screen_reason_matches_run_stop("redact", &run);
    assert!(
        !reason.contains(canary),
        "secret path value leaked: {reason}"
    );
    assert!(
        reason.contains("<redacted>") || reason.contains("message withheld"),
        "no redaction marker: {reason}"
    );
}

#[test]
fn headless_prefixed_error_line_redacts_secret_value_outside_path() {
    let canary = "product_visible_read_only_observation";
    let workspace = scratch_workspace("tests3-redact-reason");
    prepare_python_workspace(&workspace, "644");
    let server = Server::spawn(fix5_python_responder(FIX5_PYTHON_COMPILE_STEP_PLAN));
    let run = run_cli_with_env(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "python-cli",
            "--recovery-plan-auto-runs",
            "1",
            "--ultra-plan-run",
            "Create a small Python CLI",
        ],
        &[("OPENAI_API_KEY", canary)],
    );
    assert!(!run.success, "{}\n{}", run.stdout, run.stderr);
    let screen = screen_error_reason(&run);
    assert!(
        screen.starts_with("host write refused by --allow read: "),
        "{screen}"
    );
    assert_eq!(
        screen.matches("host write refused by --allow read").count(),
        1,
        "{screen}"
    );
    assert!(
        !run.stderr.contains(canary),
        "secret reason value leaked:\n{}",
        run.stderr
    );
    assert!(
        run.stderr.contains("<redacted>"),
        "no <redacted> marker:\n{}",
        run.stderr
    );
}

fn events_since_last_start(events: &[Value]) -> Vec<Value> {
    let start = events
        .iter()
        .rposition(|event| {
            matches!(
                event["event"].as_str(),
                Some(
                    "run_start"
                        | "human_directive_continuation_started"
                        | "tui_command_start"
                        | "resume_start"
                )
            )
        })
        .unwrap_or(0);
    events[start..].to_vec()
}

#[test]
fn shared_event_file_does_not_link_earlier_refusal_to_later_failure() {
    let workspace = scratch_workspace("fix6-shared-fail");
    let events_path = workspace.join(".commandagent/runs/shared-fail/events.jsonl");
    std::fs::create_dir_all(events_path.parent().unwrap()).unwrap();
    let port = free_port();
    let goal = nextjs_goal(port);
    let server = Server::spawn(nextjs_read_only_responder_for(port));
    let first = run_cli_with_shared_events(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "nextjs",
            "--ultra-plan-run",
            goal.as_str(),
        ],
        &events_path,
        false,
    );
    assert!(!first.success, "{}\n{}", first.stdout, first.stderr);
    let first_guide_paths: Vec<PathBuf> = saved_repair_guides(&workspace)
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    assert!(!first_guide_paths.is_empty(), "first run saved no guide");
    assert!(first.stderr.contains("--allow"), "{}", first.stderr);

    let second_workspace = scratch_workspace("fix6-shared-fail-two");
    let port_two = free_port();
    let goal_two = nextjs_goal(port_two);
    write_fix5_dependency_workspace(&second_workspace, port_two);
    let server_two = Server::spawn(dependency_setup_authority_responder_for(port_two));
    let second = run_cli_with_shared_events(
        &second_workspace,
        server_two,
        &[
            "--yes",
            "--profile",
            "nextjs",
            "--ultra-plan-run",
            goal_two.as_str(),
        ],
        &events_path,
        false,
    );
    assert!(!second.success, "{}\n{}", second.stdout, second.stderr);
    let run_stop = latest_event_of(&second, "run_stop");
    let reason = run_stop["stop_reason"].as_str().unwrap_or_default();
    assert!(reason.contains("dependency_setup_"), "{run_stop}");
    assert!(!reason.contains("--allow"), "{reason}");
    let screen = screen_error_reason(&second);
    assert!(!screen.is_empty(), "{}", second.stderr);
    assert!(!screen.contains("--allow"), "{screen}");
    assert!(
        second
            .stderr
            .ends_with(&format!("error: {}\n", reason.trim_end())),
        "write-allowed stderr changed: {}",
        second.stderr
    );
    let new_guides = saved_repair_guides(&second_workspace);
    assert!(!new_guides.is_empty(), "second run saved no guide");
    for (path, text) in new_guides {
        assert!(
            !text.contains("--allow"),
            "{}: second run guide inherited the prefix:\n{text}",
            path.display()
        );
    }
}

#[test]
fn shared_event_file_second_success_has_no_allow_anywhere() {
    let workspace = scratch_workspace("fix6-shared-success");
    let events_path = workspace.join(".commandagent/runs/shared-success/events.jsonl");
    std::fs::create_dir_all(events_path.parent().unwrap()).unwrap();
    let port = free_port();
    let goal = nextjs_goal(port);
    let server = Server::spawn(nextjs_read_only_responder_for(port));
    let first = run_cli_with_shared_events(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "nextjs",
            "--ultra-plan-run",
            goal.as_str(),
        ],
        &events_path,
        false,
    );
    assert!(!first.success, "{}\n{}", first.stdout, first.stderr);
    assert!(first.stderr.contains("--allow"), "{}", first.stderr);

    prepare_python_workspace(&workspace, "755");
    let plan_path = workspace.join("ultra-plan.yaml");
    let server_two = Server::spawn(python_workspace_responder);
    let second = run_cli_with_shared_events(
        &workspace,
        server_two,
        &[
            "--yes",
            "--profile",
            "python-cli",
            "--max-iterations",
            "1",
            "--run-ultra-plan",
            plan_path.to_str().unwrap(),
        ],
        &events_path,
        true,
    );
    assert!(
        second.success,
        "second run must succeed:\nstdout: {}\nstderr: {}\nevents: {:#?}",
        second.stdout, second.stderr, second.events
    );
    assert_eq!(
        second.exit_code,
        Some(0),
        "{}\n{}",
        second.stdout,
        second.stderr
    );
    let summary = second
        .summary
        .as_ref()
        .unwrap_or_else(|| panic!("no summary JSON: {}", second.stdout));
    assert!(
        !summary.to_string().contains("--allow"),
        "summary JSON leaked --allow: {summary}"
    );
    let summary_md =
        std::fs::read_to_string(events_path.parent().unwrap().join("summary.md")).unwrap();
    assert!(
        !summary_md.contains("--allow"),
        "summary.md leaked --allow:\n{summary_md}"
    );
    let second_events = events_since_last_start(&second.events);
    let second_events_text: String = second_events
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !second_events_text.contains("--allow"),
        "second-run events leaked --allow:\n{second_events_text}"
    );
    assert!(!second.stderr.contains("--allow"), "{}", second.stderr);

    let server_three = Server::spawn(|_, _| "{}".to_string());
    let runs =
        run_cli_with_shared_events(&workspace, server_three, &["--runs"], &events_path, false);
    assert!(
        runs.success,
        "runs must succeed:\nstdout: {}\nstderr: {}",
        runs.stdout, runs.stderr
    );
    assert!(
        !runs.stdout.contains("--allow") && !runs.stderr.contains("--allow"),
        "runs row leaked --allow:\nstdout: {}\nstderr: {}",
        runs.stdout,
        runs.stderr
    );
}

fn run_python_cli_auto_recovery_scene_with_address_flags(all_address_flags: bool) -> Run {
    let workspace = scratch_workspace("fix6b-auto-recovery");
    prepare_python_workspace(&workspace, "644");
    let server = Server::spawn(fix5_python_responder(FIX5_PYTHON_COMPILE_STEP_PLAN));
    run_cli_inner(
        &workspace,
        server,
        &[
            "--allow",
            "read",
            "--profile",
            "python-cli",
            "--recovery-plan-auto-runs",
            "1",
            "--ultra-plan-run",
            "Create a small Python CLI",
        ],
        CliRunOptions {
            offline: true,
            all_address_flags,
            ..Default::default()
        },
    )
}

fn run_python_cli_auto_recovery_scene() -> Run {
    run_python_cli_auto_recovery_scene_with_address_flags(false)
}

const FIX6B_AUTO_RECOVERY_0D_RECORD_REASON: &str = "host write refused by --allow read: automatic Recovery Plan stopped: preflight unavailable: required_capability_has_no_product_visible_read_only_observation:input_output_contract";

#[test]
fn headless_auto_recovery_record_reason_matches_0d_and_screen_has_prefix_once() {
    let run = run_python_cli_auto_recovery_scene();
    assert!(!run.success, "{}\n{}", run.stdout, run.stderr);
    let tui_stops = events_of(&run, "tui_command_stop");
    let run_stops = events_of(&run, "run_stop");
    assert_eq!(tui_stops.len(), 1, "{:#?}", run.events);
    assert_eq!(run_stops.len(), 1, "{:#?}", run.events);
    assert_eq!(
        tui_stops[0]["stop_reason"].as_str(),
        Some(FIX6B_AUTO_RECOVERY_0D_RECORD_REASON),
        "tui_command_stop reason must equal 0d8917f7"
    );
    assert_eq!(
        run_stops[0]["stop_reason"].as_str(),
        Some(FIX6B_AUTO_RECOVERY_0D_RECORD_REASON),
        "run_stop reason must equal 0d8917f7"
    );
    assert_eq!(
        direct_stop_reason(&run),
        FIX6B_AUTO_RECOVERY_0D_RECORD_REASON
    );
    let screen = screen_error_reason(&run);
    assert_eq!(
        screen.matches("host write refused by --allow read").count(),
        1,
        "{screen}"
    );
    let prefix = "host write refused by --allow read: ";
    let unprefixed = screen
        .strip_prefix(prefix)
        .unwrap_or_else(|| panic!("screen lacks the refusal prefix: {screen}"));
    let uuid = Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
        .expect("uuid regex");
    let expected_unprefixed = format!(
        "automatic Recovery Plan stopped: preflight unavailable: required_capability_has_no_product_visible_read_only_observation:input_output_contract: phase core profile invariant verification failed: Python CLI entrypoint not executable: src/app/main.py; incomplete; Recovery artifact check: prompt_parse_ok=true, yaml_parse_ok=true, command_targets_valid=true\nPaths:\n- repair prompt saved: .commandagent/repairs/repair-phase-core-{uuid}.md\n- Recovery UltraPlan YAML saved: .commandagent/plans/recovery-ultra-plan-phase-core-{uuid}.yaml\nCommands:\n- suggested command: /ultra-plan-run --profile python-cli \"$(cat .commandagent/repairs/repair-phase-core-{uuid}.md)\"\n- suggested YAML command: /run-ultra-plan .commandagent/plans/recovery-ultra-plan-phase-core-{uuid}.yaml",
        uuid = "<uuid>"
    );
    assert_eq!(
        uuid.replace_all(unprefixed, "<uuid>"),
        expected_unprefixed,
        "screen must be the prefix and then the unprefixed line"
    );
}

#[test]
fn headless_error_with_cause_records_first_message_and_screen_keeps_chain() {
    let run = run_python_cli_auto_recovery_scene();
    assert!(!run.success, "{}\n{}", run.stdout, run.stderr);
    let inner = ": phase core profile invariant verification failed:";
    let tui_reason = direct_stop_reason(&run);
    let run_stop_reason = latest_event_of(&run, "run_stop")["stop_reason"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(
        !tui_reason.contains(inner) && !run_stop_reason.contains(inner),
        "records must keep only the first message: {tui_reason} / {run_stop_reason}"
    );
    let screen = screen_error_reason(&run);
    assert!(
        screen.contains(inner),
        "screen must keep the whole chain: {screen}"
    );
    assert!(
        screen.starts_with(FIX6B_AUTO_RECOVERY_0D_RECORD_REASON),
        "{screen}"
    );
}

#[test]
fn headless_python_cli_auto_recovery_uses_only_fake_address_flags() {
    let run = run_python_cli_auto_recovery_scene_with_address_flags(true);
    assert!(!run.success, "{}\n{}", run.stdout, run.stderr);
    assert!(
        !run.requests.is_empty(),
        "the fake provider received no request"
    );
    assert_eq!(
        direct_stop_reason(&run),
        FIX6B_AUTO_RECOVERY_0D_RECORD_REASON
    );
    let run_stop_reason = latest_event_of(&run, "run_stop")["stop_reason"]
        .as_str()
        .unwrap_or_default();
    assert_eq!(run_stop_reason, FIX6B_AUTO_RECOVERY_0D_RECORD_REASON);
    let screen = screen_error_reason(&run);
    assert_eq!(
        screen.matches("host write refused by --allow read").count(),
        1,
        "{screen}"
    );
    assert!(
        screen.starts_with(FIX6B_AUTO_RECOVERY_0D_RECORD_REASON),
        "{screen}"
    );
    let resumed = events_of(&run, "resume_start");
    if resumed.is_empty() {
        let stopped = latest_event_of(&run, "recovery_plan_auto_run_stopped");
        assert_eq!(
            stopped["recovery_plan_auto_run_stop_reason"].as_str(),
            Some("preflight_unavailable"),
            "{stopped}"
        );
        assert!(
            run_stop_reason.contains(
                "preflight unavailable: required_capability_has_no_product_visible_read_only_observation:input_output_contract"
            ),
            "{run_stop_reason}"
        );
    } else {
        assert!(
            !events_of(&run, "recovery_plan_auto_run_start").is_empty(),
            "resume_start without automatic recovery start"
        );
    }
}

fn fix5_drop_event_field(event_name: &str, key: &str) -> bool {
    const EXACT_DROP: &[&str] = &[
        "occurred_at_epoch_ms",
        "build_commit",
        "build_dirty",
        "build_timestamp",
        "provider_created_epoch",
        "time_profile",
        "estimated_prompt_tokens_sent",
        "tokens_per_second_eval",
    ];
    if EXACT_DROP.contains(&key)
        || key.starts_with("time_profile_")
        || key.ends_with("_ms")
        || key.ends_with("_seconds")
        || key.ends_with("_duration")
    {
        return true;
    }
    match event_name {
        "bash_sandbox_status" => matches!(key, "backend" | "applied" | "reason"),
        "host_env_contamination" => key == "contamination",
        "host_env_normalized" => key == "variables",
        _ => false,
    }
}

fn fix5_canonical_workspace(workspace_root: &str) -> Option<String> {
    if workspace_root.is_empty() {
        return None;
    }
    std::fs::canonicalize(workspace_root)
        .ok()
        .and_then(|path| path.to_str().map(str::to_string))
        .filter(|canonical| canonical != workspace_root)
}

fn fix5_normalize_text(
    text: &str,
    workspace_root: &str,
    canonical_workspace: Option<&str>,
    port: Option<u16>,
    uuid: &Regex,
) -> String {
    let mut normalized = uuid.replace_all(text, "<uuid>").into_owned();
    if !workspace_root.is_empty() {
        normalized = normalized.replace(workspace_root, "<workspace>");
    }
    if let Some(canonical) = canonical_workspace.filter(|canonical| !canonical.is_empty()) {
        normalized = normalized.replace(canonical, "<workspace>");
    }
    if let Some(port) = port.filter(|port| *port != 0) {
        normalized = normalized.replace(&format!("port {port}"), "port <port>");
        normalized = normalized.replace(&format!("{port} (goal)"), "<port> (goal)");
        normalized = normalized.replace(&format!(":{port}"), ":<port>");
        normalized = normalized.replace(&format!("-p {port}"), "-p <port>");
        normalized = normalized.replace(&format!("-p{port}"), "-p<port>");
        normalized = normalized.replace(&format!("--port {port}"), "--port <port>");
        normalized = normalized.replace(&format!("--port={port}"), "--port=<port>");
    }
    normalized
}

fn fix5_normalize_events(
    events: &[Value],
    workspace_root: &str,
    port: u16,
    uuid: &Regex,
) -> Vec<Value> {
    let canonical = fix5_canonical_workspace(workspace_root);
    fn clean(
        value: &Value,
        event_name: &str,
        workspace_root: &str,
        canonical: Option<&str>,
        port: u16,
        uuid: &Regex,
    ) -> Value {
        match value {
            Value::String(text) => Value::String(fix5_normalize_text(
                text,
                workspace_root,
                canonical,
                Some(port),
                uuid,
            )),
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|item| clean(item, event_name, workspace_root, canonical, port, uuid))
                    .collect(),
            ),
            Value::Object(map) => {
                let mut out = serde_json::Map::new();
                for (key, value) in map {
                    if fix5_drop_event_field(event_name, key) {
                        continue;
                    }
                    if key == "requested_port_value" && value.as_u64() == Some(u64::from(port)) {
                        out.insert(key.clone(), Value::String("<port>".to_string()));
                    } else {
                        out.insert(
                            key.clone(),
                            clean(value, event_name, workspace_root, canonical, port, uuid),
                        );
                    }
                }
                Value::Object(out)
            }
            other => other.clone(),
        }
    }
    events
        .iter()
        .map(|event| {
            let event_name = event["event"].as_str().unwrap_or("");
            clean(
                event,
                event_name,
                workspace_root,
                canonical.as_deref(),
                port,
                uuid,
            )
        })
        .collect()
}

fn fix5_compare_event_field(
    label: &str,
    event_name: &str,
    field: &str,
    expected: &Value,
    actual: Option<&Value>,
) {
    let actual = match actual {
        Some(actual) => actual,
        None => panic!(
            "{label}: event {event_name} baseline field {field} is missing in run; baseline={expected} run=<missing>"
        ),
    };
    match (expected, actual) {
        (Value::Object(expected_map), Value::Object(actual_map)) => {
            for (key, expected_value) in expected_map {
                let path = if field.is_empty() {
                    key.clone()
                } else {
                    format!("{field}.{key}")
                };
                fix5_compare_event_field(
                    label,
                    event_name,
                    &path,
                    expected_value,
                    actual_map.get(key),
                );
            }
        }
        _ => assert_eq!(
            expected, actual,
            "{label}: event {event_name} field {field} changed; baseline={expected} run={actual}"
        ),
    }
}

fn fix5_assert_events_match_baseline(label: &str, baseline: &[Value], actual: &[Value]) {
    let baseline_names: Vec<&str> = baseline
        .iter()
        .map(|event| event["event"].as_str().unwrap_or(""))
        .collect();
    let actual_names: Vec<&str> = actual
        .iter()
        .map(|event| event["event"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        actual_names, baseline_names,
        "{label}: event names changed; baseline={baseline_names:?} run={actual_names:?}"
    );
    for (index, expected_event) in baseline.iter().enumerate() {
        let event_name = baseline_names[index];
        let expected_fields = expected_event
            .as_object()
            .unwrap_or_else(|| panic!("{label}: baseline event {event_name} is not an object"));
        let actual_event = actual[index].as_object().unwrap_or_else(|| {
            panic!(
                "{label}: event {event_name} is not an object; run={}",
                actual[index]
            )
        });
        for (key, expected_value) in expected_fields {
            fix5_compare_event_field(
                label,
                event_name,
                key,
                expected_value,
                actual_event.get(key),
            );
        }
    }
}

fn fix5_baseline_events() -> Vec<Value> {
    FIX5_WRITE_ALLOWED_EVENTS
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("baseline event JSON"))
        .collect()
}

const FIX5_WRITE_ALLOWED_EVENTS: &str = r#"{"action":"UltraPlanRun(\"Create a small Next.js app on port <port>\")","chat_timeout_secs":15,"chat_timeout_source":"flag","eval_events_override":true,"event":"run_start","model":"issue-1609-model","plan_preset":"none","plan_preset_origin":"default","plan_preset_source":"default","planner_model":"issue-1609-model","planner_provider":"openai-compatible","profile":"nextjs","profile_inference_source":"","profile_inferred":"","prompt_layout":"legacy","provider":"openai-compatible","schema_version":"1","style":"default","workspace_root":"<workspace>"}
{"event":"bash_sandbox_status","mode":"auto","schema_version":"1"}
{"event":"intent_resolved","origin":"default","schema_version":"1","source":"","value":"create"}
{"event":"plan_preset_resolved","origin":"default","plan_preset":"none","schema_version":"1","source":"default"}
{"event":"host_env_contamination","lifecycle_stage":"process","schema_version":"1"}
{"event":"host_env_normalized","lifecycle_stage":"process","schema_version":"1","scope":"bounded_process_children","strategy":"unset_inherited"}
{"degraded":false,"event":"ultra_plan_generation_attempt","intent":"create","planner_model":"issue-1609-model","planner_provider":"openai-compatible","profile":"nextjs","repair_attempt":1,"schema_version":"1","style":"default"}
{"api":"chat_completions","event":"provider_request","model":"issue-1609-model","provider":"openai-compatible","schema_version":"1","tools":0}
{"api":"chat_completions","attempt":1,"event":"provider_response","model":"issue-1609-model","provider":"openai-compatible","response_model":"issue-1609-model","schema_version":"1","system_fingerprint":null,"tool_calls":0}
{"aborted_by_user":false,"caller_scope":"planner_ultra","estimated_stable_prefix_chars":0,"eval_count":5,"event":"provider_turn_duration","finish_reason":"stop","model":"issue-1609-model","native_tools_enabled":false,"ok":true,"prompt_eval_count":10,"prompt_layout":"legacy","provider":"openai-compatible","provider_finish_reason":"stop","provider_model_id":"issue-1609-model","provider_response_id":"chatcmpl-1609","provider_service_tier":null,"schema_version":"1","system_fingerprint":null,"think":"omitted","timed_out":false,"timeout_secs":15,"timeout_source":"flag","tool_calls_in_response":0,"tools":0,"write_or_edit_succeeded":false}
{"attempt":1,"contains_goal_key":true,"contains_intent_key":true,"contains_phases_key":true,"contains_profile_key":true,"contains_style_key":true,"content_len":227,"event":"ultra_plan_raw_output_shape","has_yaml_fence":false,"planner_model":"issue-1609-model","planner_provider":"openai-compatible","preview":"goal: \"Create a small Next.js app on port <port>\" profile: \"nextjs\" style: \"default\" intent: \"create\" phases: - id: \"render-ui\" prompt: \"Build the interface for the app\" - id: \"close-out\" prompt: \"Report the result\"","schema_version":"1"}
{"degraded":false,"event":"ultra_plan_generation_succeeded","phase_count":2,"planner_model":"issue-1609-model","planner_provider":"openai-compatible","repair_attempt":1,"schema_version":"1"}
{"completion_contract_generated":true,"completion_contract_path":".commandagent/completion-contract-ultra-plan-run.json","completion_contract_path_merge_enabled":true,"completion_contract_verification_enabled":true,"event":"completion_contract_bound","evidence_hint_tokens":["small"],"external_contract_checked":true,"external_contract_required":true,"required_capabilities":[],"required_evidence":["nextjs_route_evidence","build_command_or_dependency_missing_boundary"],"required_obligations":["implementation"],"required_paths":["package.json","src/app/layout.js","src/app/page.js","src/app/globals.css"],"schema_version":"1","session_scope":"ultra-plan-run"}
{"context_truncated":false,"event":"ultra_context_initialized","pending_capability_evidence":[],"pending_capability_evidence_count":0,"pending_final_artifacts_count":0,"profile":"nextjs","requested_port":"<port> (goal)","requested_port_value":"<port>","schema_version":"1","session_message_count":0,"shared_execution_session":true,"total_phases":2}
{"event":"ultra_phase_start","final_phase":false,"ok":null,"phase_id":"render-ui","phase_index":1,"reason":"","schema_version":"1","stage":"start","step_count":null,"total_phases":2}
{"changed_path_count":0,"completed_phase_count":0,"context_truncated":false,"event":"ultra_phase_context_attached","has_previous_context":false,"pending_capability_evidence":[],"pending_capability_evidence_count":0,"pending_final_artifacts_count":0,"phase_id":"render-ui","phase_index":1,"schema_version":"1","session_message_count":0,"shared_execution_session":true,"total_phases":2,"unresolved_repair_target_count":0}
{"api":"chat_completions","event":"provider_request","model":"issue-1609-model","provider":"openai-compatible","schema_version":"1","tools":0}
{"api":"chat_completions","attempt":1,"event":"provider_response","model":"issue-1609-model","provider":"openai-compatible","response_model":"issue-1609-model","schema_version":"1","system_fingerprint":null,"tool_calls":0}
{"aborted_by_user":false,"caller_scope":"planner_step","estimated_stable_prefix_chars":0,"eval_count":5,"event":"provider_turn_duration","finish_reason":"stop","model":"issue-1609-model","native_tools_enabled":false,"ok":true,"prompt_eval_count":10,"prompt_layout":"legacy","provider":"openai-compatible","provider_finish_reason":"stop","provider_model_id":"issue-1609-model","provider_response_id":"chatcmpl-1609","provider_service_tier":null,"schema_version":"1","system_fingerprint":null,"think":"omitted","timed_out":false,"timeout_secs":15,"timeout_source":"flag","tool_calls_in_response":0,"tools":0,"write_or_edit_succeeded":false}
{"attempt":1,"contains_goal_key":true,"contains_steps_key":true,"content_len":184,"event":"planner_raw_output_shape","has_json_object":true,"has_yaml_fence":false,"json_extract_status":"ok","planner_model":"issue-1609-model","planner_provider":"openai-compatible","planner_session_mode":"standard","preview":"{\"goal\":\"Build the interface\",\"steps\":[{\"id\":\"build\",\"kind\":\"verify\",\"expected_result\":\"pass\",\"instruction\":\"Verify the Next.js build\",\"expected_paths\":[],\"verify\":[\"npm run build\"]}]}","schema_version":"1"}
{"actions":[{"kind":"goal_truncated","new_len":31,"original_len":5899}],"dropped_commands":[],"dropped_expected_paths":[],"event":"planner_plan_sanitized","goal_truncations":[{"kind":"goal_truncated","new_len":31,"original_len":5899}],"instruction_notes":[],"instruction_truncations":[],"moved_commands":[],"normalized_commands":[],"planner_model":"issue-1609-model","planner_provider":"openai-compatible","planner_stage":"sanitize","removed_commands":[],"repair_attempt":1,"retyped_steps":[],"schema_version":"1","semantic_change_rejections":[],"setup_verify_relocations":[],"shell_control_splits":[],"substituted_commands":[]}
{"event":"planner_quality_warning","planner_error_kind":"planner_quality_warning","planner_error_message":"single-step plan for medium/large task","planner_model":"issue-1609-model","planner_provider":"openai-compatible","planner_stage":"quality","repair_attempt":1,"schema_version":"1"}
{"event":"ultra_phase_scaffold_complete","final_phase":false,"ok":true,"phase_id":"render-ui","phase_index":1,"reason":"","schema_version":"1","stage":"scaffold","step_count":1,"total_phases":2}
{"event":"ultra_phase_plan_validated","final_phase":false,"ok":true,"phase_id":"render-ui","phase_index":1,"reason":"","schema_version":"1","stage":"lint","step_count":1,"total_phases":2}
{"completion_contract_generated":true,"completion_contract_path":".commandagent/completion-contract-plan-run.json","completion_contract_path_merge_enabled":true,"completion_contract_verification_enabled":true,"event":"completion_contract_bound","evidence_hint_tokens":["interface"],"external_contract_checked":true,"external_contract_required":true,"required_capabilities":[],"required_evidence":["nextjs_route_evidence","build_command_or_dependency_missing_boundary"],"required_obligations":["implementation"],"required_paths":[],"schema_version":"1","session_scope":"plan-run"}
{"event":"plan_step_started","mode":"ultra-plan-run","phase_id":"render-ui","plan_execution_id":"<uuid>","plan_step_schema_version":1,"schema_version":"1","session_id":"<uuid>","step_execution_id":"<uuid>","step_id":"build","step_index":1,"step_kind":"verify","total_steps":1}
{"event":"step_prompt_contract","has_bounded_repair_policy":true,"has_expected_paths":true,"has_expected_result":true,"has_overall_goal":true,"has_prior_artifact_context":false,"has_required_final_artifacts":true,"has_required_final_capabilities":true,"has_required_final_evidence":true,"has_verify_commands":true,"prior_artifact_context_applicable":false,"prompt_body_saved":false,"prompt_contract_version":1,"required_final_capabilities":[],"required_final_evidence":["nextjs_route_evidence","build_command_or_dependency_missing_boundary"],"schema_version":"1","step_id":"build","step_kind":"verify"}
{"completion_contract_path_merge_enabled":false,"completion_contract_paths":[],"completion_contract_verification_enabled":false,"contract_enforcement":"observe","contract_paths_merged":false,"effective_required_paths":[],"event":"step_obligation_scope","explicit_required_paths":[],"initially_missing_paths":[],"phase_scope":"render-ui","prompt_extracted_paths":[],"prompt_extracted_paths_enabled":false,"schema_version":"1","session_scope":"plan-run-step","step_kind":"verify"}
{"api":"chat_completions","event":"provider_request","model":"issue-1609-model","provider":"openai-compatible","schema_version":"1","tools":6}
{"api":"chat_completions","attempt":1,"event":"provider_response","model":"issue-1609-model","provider":"openai-compatible","response_model":"issue-1609-model","schema_version":"1","system_fingerprint":null,"tool_calls":1}
{"aborted_by_user":false,"caller_scope":"executor","estimated_stable_prefix_chars":0,"eval_count":5,"event":"provider_turn_duration","finish_reason":"stop","model":"issue-1609-model","native_tools_enabled":true,"num_predict":8192,"ok":true,"output_limit_reached":false,"prompt_eval_count":10,"prompt_layout":"legacy","provider":"openai-compatible","provider_finish_reason":"tool_calls","provider_model_id":"issue-1609-model","provider_response_id":"chatcmpl-1609-tool","provider_service_tier":null,"schema_version":"1","system_fingerprint":null,"think":"omitted","timed_out":false,"timeout_secs":15,"timeout_source":"flag","tool_calls_in_response":1,"tools":6,"write_or_edit_succeeded":false}
{"arguments":{"argument_keys":["path"],"argument_summaries":{"path":{"preview":"src/app/page.js","string_len":15,"type":"string"}},"arguments_type":"object"},"event":"tool_call_raw","name":"Read","schema_version":"1"}
{"event":"tool_execute","name":"Read","schema_version":"1","status":"ok"}
{"event":"loop_stop","reason":"step_tool_observation_completed","schema_version":"1","tool_calls":1}
{"after_attempted":false,"after_status":"","authority":"plan_setup_step","before_attempted":false,"before_status":"dependency_missing","build_rerun_attempted":false,"command":"dependency reconciliation","compile_errors":[],"event":"dependency_build_lifecycle","final_reason":"dependency_setup_blocked_offline","final_status":"blocked","lifecycle_stage":"dependency_setup_build","lifecycle_stages":["dependency_check","setup_authority_selected","setup_blocked","verification_blocked"],"mode":"ultra-plan-run","profile":"nextjs","required_for_completion":true,"requires_dependency_setup":true,"schema_version":"1","setup_attempted":false,"setup_authority":"plan_setup_step","setup_blocked_reason":"dependency_setup_blocked_offline","setup_changed_paths":[],"setup_command":"","setup_kind":"next_build_dependencies","setup_lockfile_created":null,"setup_lockfile_present_after":null,"setup_lockfile_present_before":null,"setup_status":"blocked","setup_timeout_classification":"","step_id":"manifest_repair"}
{"added":[],"attempted":false,"authority":"plan_setup_step","classification":"","command":"","event":"dependency_setup_reconciliation","offline":true,"primary_reason":"dependency_setup_blocked_offline","profile":"nextjs","schema_version":"1","setup_kind":"next_build_dependencies","status":"blocked","trigger":"manifest_repair"}
{"changed_path_count":0,"changed_paths":[],"changed_paths_truncated":false,"completion_count_delta":0,"event":"plan_step_failed","failed_step_id":"build","failure_summary":"dependency_setup_blocked_offline","mode":"ultra-plan-run","ok":false,"outcome":"execution_failed","phase_id":"render-ui","plan_execution_id":"<uuid>","plan_step_schema_version":1,"repair_attempts":0,"rollback_applied":false,"schema_version":"1","session_id":"<uuid>","step_execution_id":"<uuid>","step_id":"build","step_index":1,"step_kind":"verify","terminal_status":"failed","total_steps":1,"verification_failure_count":0,"verification_failures":[],"verification_failures_truncated":false,"verification_status":"not_run"}
{"changed_path_count":0,"completed_phase_count":0,"context_truncated":false,"event":"ultra_phase_context_updated","partial_outcome_recorded":true,"pending_capability_evidence":[],"pending_capability_evidence_count":0,"pending_final_artifacts_count":0,"phase_id":"render-ui","phase_index":1,"recent_repair_changed_path_count":0,"recent_verify_failure_count":1,"schema_version":"1","session_message_count":3,"shared_execution_session":true,"total_phases":2,"unresolved_repair_target_count":0}
{"event":"ultra_phase_failed","final_phase":false,"ok":false,"phase_id":"render-ui","phase_index":1,"reason":"dependency_setup_blocked_offline","schema_version":"1","stage":"execute","step_count":null,"total_phases":2}
{"event":"recovery_prompt_saved","local_repair_exhausted":true,"phase_id":"render-ui","recovery_command_targets_valid":true,"recovery_handoff_kind":"phase_execute_error","recovery_profile":"nextjs","recovery_prompt_exists":true,"recovery_prompt_parse_error":"","recovery_prompt_parse_ok":true,"recovery_prompt_path":".commandagent/repairs/repair-phase-render-ui-<uuid>.md","recovery_ultra_plan_path":".commandagent/plans/recovery-ultra-plan-phase-render-ui-<uuid>.yaml","recovery_yaml_exists":true,"recovery_yaml_missing":false,"recovery_yaml_parse_error":"","recovery_yaml_parse_ok":true,"schema_version":"1","status":"incomplete","suggested_recovery_command":"/ultra-plan-run --profile nextjs \"$(cat .commandagent/repairs/repair-phase-render-ui-<uuid>.md)\"","suggested_recovery_yaml_command":"/run-ultra-plan .commandagent/plans/recovery-ultra-plan-phase-render-ui-<uuid>.yaml"}
{"completed_phase_ids":[],"event":"ultra_partial_artifact_summary","failed_phase_id":"render-ui","failure_kind":"phase_execute_error","pending_phase_ids":["close-out"],"recovery_command_targets_valid":true,"recovery_prompt_exists":true,"recovery_prompt_parse_ok":true,"recovery_prompt_path":".commandagent/repairs/repair-phase-render-ui-<uuid>.md","recovery_ultra_plan_path":".commandagent/plans/recovery-ultra-plan-phase-render-ui-<uuid>.yaml","recovery_yaml_exists":true,"recovery_yaml_missing":false,"recovery_yaml_parse_ok":true,"schema_version":"1","status":"incomplete","suggested_recovery_command":"/ultra-plan-run --profile nextjs \"$(cat .commandagent/repairs/repair-phase-render-ui-<uuid>.md)\"","suggested_recovery_yaml_command":"/run-ultra-plan .commandagent/plans/recovery-ultra-plan-phase-render-ui-<uuid>.yaml"}
{"assurance_level":"partial","assurance_reason":"acceptance_not_full_success","command":"--ultra-plan-run","command_completion_state":"failed","completion_status":"incomplete","contract_origin":"initial","effective_profile":"nextjs","event":"tui_command_stop","failure_kind":"direct_cli_command_failed","final_acceptance_status":"not_checked","lifecycle_stage":"direct_cli_command","next_action":"fix_command_failure","ok":false,"profile":"nextjs","profile_inference_source":"","profile_inferred":"","prompt_layout":"legacy","recovery_next_action":"fix_command_failure","recovery_prompt_path":".commandagent/repairs/repair-phase-render-ui-<uuid>.md","recovery_ultra_plan_path":".commandagent/plans/recovery-ultra-plan-phase-render-ui-<uuid>.yaml","release_gate_status":"not_applicable","repl_status":"not_applicable","runtime_acceptance_status":"not_checked","schema_version":"1","session_status":"process_exited","status":"failed","stop_reason":"phase render-ui failed: dependency_setup_blocked_offline; incomplete; Recovery artifact check: prompt_parse_ok=true, yaml_parse_ok=true, command_targets_valid=true\nPaths:\n- repair prompt saved: .commandagent/repairs/repair-phase-render-ui-<uuid>.md\n- Recovery UltraPlan YAML saved: .commandagent/plans/recovery-ultra-plan-phase-render-ui-<uuid>.yaml\nCommands:\n- suggested command: /ultra-plan-run --profile nextjs \"$(cat .commandagent/repairs/repair-phase-render-ui-<uuid>.md)\"\n- suggested YAML command: /run-ultra-plan .commandagent/plans/recovery-ultra-plan-phase-render-ui-<uuid>.yaml","suggested_recovery_command":"/ultra-plan-run --profile nextjs \"$(cat .commandagent/repairs/repair-phase-render-ui-<uuid>.md)\"","suggested_recovery_yaml_command":"/run-ultra-plan .commandagent/plans/recovery-ultra-plan-phase-render-ui-<uuid>.yaml","task_status":"failed"}
{"command":"--ultra-plan-run","event":"time_profile","lifecycle_stage":"direct_cli_command","profile":{"eval_count":15,"prompt_eval_count":30,"provider_usage_by_role":{"executor":{"generation_tokens":5,"prefill_ratio":null,"prompt_tokens":10,"thinking_tokens":null},"planner":{"generation_tokens":10,"prefill_ratio":null,"prompt_tokens":20,"thinking_tokens":null}}},"schema_version":"1"}
{"action":"UltraPlanRun(\"Create a small Next.js app on port <port>\")","assurance_level":"partial","assurance_reason":"acceptance_not_full_success","browser_readiness_applicable":false,"browser_readiness_evidence_path":"","browser_readiness_execution_status":"not_applicable","browser_readiness_status":"not_applicable","command_completion_state":"failed","completion_contract_generated":true,"completion_contract_path":".commandagent/completion-contract-plan-run.json","completion_contract_path_merge_enabled":true,"completion_contract_verification_enabled":true,"completion_status":"failed","contract_origin":"initial","effective_profile":"nextjs","event":"run_stop","external_contract_checked":true,"external_contract_ok":false,"failure_kind":"process_failure","final_acceptance_status":"not_checked","interaction_evidence_applicable":false,"interaction_evidence_execution_status":"not_applicable","interaction_evidence_path":"","interaction_evidence_status":"not_applicable","lifecycle_stage":"process","next_action":"fix_command_failure","ok":false,"planner_quality_issue_count":0,"planner_quality_warning_count":1,"planner_release_risk":true,"planner_repaired":false,"planner_retry_count":0,"planner_verify_normalization_count":0,"process_completion_state":"failed","profile":"nextjs","profile_inference_source":"","profile_inferred":"","prompt_layout":"legacy","recovery_next_action":"fix_command_failure","recovery_prompt_path":".commandagent/repairs/repair-phase-render-ui-<uuid>.md","recovery_ultra_plan_path":".commandagent/plans/recovery-ultra-plan-phase-render-ui-<uuid>.yaml","release_gate_reasons":[],"release_gate_status":"not_applicable","release_quality_completion":"not_checked","repl_status":"not_applicable","requested_port":"<port> (goal)","runtime_acceptance_status":"not_checked","schema_version":"1","session_status":"process_exited","status":"failed","stop_reason":"phase render-ui failed: dependency_setup_blocked_offline; incomplete; Recovery artifact check: prompt_parse_ok=true, yaml_parse_ok=true, command_targets_valid=true\nPaths:\n- repair prompt saved: .commandagent/repairs/repair-phase-render-ui-<uuid>.md\n- Recovery UltraPlan YAML saved: .commandagent/plans/recovery-ultra-plan-phase-render-ui-<uuid>.yaml\nCommands:\n- suggested command: /ultra-plan-run --profile nextjs \"$(cat .commandagent/repairs/repair-phase-render-ui-<uuid>.md)\"\n- suggested YAML command: /run-ultra-plan .commandagent/plans/recovery-ultra-plan-phase-render-ui-<uuid>.yaml","suggested_recovery_command":"/ultra-plan-run --profile nextjs \"$(cat .commandagent/repairs/repair-phase-render-ui-<uuid>.md)\"","suggested_recovery_yaml_command":"/run-ultra-plan .commandagent/plans/recovery-ultra-plan-phase-render-ui-<uuid>.yaml","task_status":"failed"}"#;

const FIX5_WRITE_ALLOWED_STOP_REASON: &str = "phase render-ui failed: dependency_setup_blocked_offline; incomplete; Recovery artifact check: prompt_parse_ok=true, yaml_parse_ok=true, command_targets_valid=true\nPaths:\n- repair prompt saved: .commandagent/repairs/repair-phase-render-ui-<uuid>.md\n- Recovery UltraPlan YAML saved: .commandagent/plans/recovery-ultra-plan-phase-render-ui-<uuid>.yaml\nCommands:\n- suggested command: /ultra-plan-run --profile nextjs \"$(cat .commandagent/repairs/repair-phase-render-ui-<uuid>.md)\"\n- suggested YAML command: /run-ultra-plan .commandagent/plans/recovery-ultra-plan-phase-render-ui-<uuid>.yaml";

fn write_fix5_dependency_workspace(workspace: &Path, port: u16) {
    std::fs::create_dir_all(workspace.join("src/app")).unwrap();
    std::fs::write(
        workspace.join("package.json"),
        format!(
            r#"{{"name":"fix5-app","scripts":{{"build":"next build","dev":"next dev -p {port}","start":"next start -p {port}"}},"dependencies":{{"next":"^14.2.0","react":"^18.3.0","react-dom":"^18.3.0"}}}}"#
        ),
    )
    .unwrap();
    std::fs::write(
        workspace.join("src/app/layout.js"),
        "export default function Layout({children}){return children;}\n",
    )
    .unwrap();
    std::fs::write(
        workspace.join("src/app/page.js"),
        "export default function Page(){return <>ok</>;}\n",
    )
    .unwrap();
    std::fs::write(workspace.join("src/app/globals.css"), "body{margin:0}\n").unwrap();
}

#[test]
fn write_allowed_failing_run_matches_a685045a_reason_events_and_exit_code() {
    let uuid = Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
        .expect("uuid regex");
    let variants: [(&str, &[&str]); 3] = [
        ("yes", &["--yes"]),
        ("no-option", &[]),
        ("read-write-verify", &["--allow", "read,write,bash:verify"]),
    ];
    let baseline = fix5_baseline_events();
    assert_eq!(baseline.len(), 44, "baseline event count");
    for (label, extra) in variants {
        let workspace = scratch_workspace(&format!("fix5-pin-{label}"));
        let port = free_port();
        let goal = nextjs_goal(port);
        write_fix5_dependency_workspace(&workspace, port);
        let mut args = extra.to_vec();
        args.extend(["--profile", "nextjs", "--ultra-plan-run", goal.as_str()]);
        let server = Server::spawn(dependency_setup_authority_responder_for(port));
        let run = run_cli_with_pinned_host_env(&workspace, server, &args);
        let stop_reason = direct_stop_reason(&run);
        assert!(!run.success, "{label}: {stop_reason}");
        assert_eq!(run.exit_code, Some(1), "{label}: {stop_reason}");
        let workspace_root = run
            .events
            .iter()
            .find(|event| event["event"] == "run_start")
            .and_then(|event| event["workspace_root"].as_str())
            .unwrap_or_default();
        let canonical = fix5_canonical_workspace(workspace_root);
        assert_eq!(
            fix5_normalize_text(
                &stop_reason,
                workspace_root,
                canonical.as_deref(),
                Some(port),
                &uuid
            ),
            FIX5_WRITE_ALLOWED_STOP_REASON,
            "{label}: stop reason changed from a685045a"
        );
        assert!(
            events_of(&run, "host_write_suppressed").is_empty(),
            "{label}: write-allowed run recorded a host-write refusal: {:#?}",
            run.events
        );
        let normalized = fix5_normalize_events(&run.events, workspace_root, port, &uuid);
        fix5_assert_events_match_baseline(label, &baseline, &normalized);
    }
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
