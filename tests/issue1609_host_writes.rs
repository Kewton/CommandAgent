//! Issue #1609: `--allow` without `write` must stop CommandAgent's own
//! workspace mutations. These headless tests drive the real binary against a
//! loopback OpenAI-compatible endpoint; no real provider is contacted.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

const MODEL: &str = "issue-1609-model";

static SCRATCH_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn scratch_workspace(label: &str) -> PathBuf {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/scratch/issue1609-host-writes");
    let sequence = SCRATCH_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = base.join(format!("{label}-{}-{sequence}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("home")).unwrap();
    dir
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
        .rev()
        .next()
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

const MUTATION_PATTERNS: &[&str] = &[
    "std::fs::write(",
    "std::fs::create_dir(",
    "std::fs::create_dir_all(",
    "std::fs::remove_file(",
    "std::fs::remove_dir(",
    "std::fs::remove_dir_all(",
    "std::fs::rename(",
    "std::fs::set_permissions(",
    "OpenOptions::new(",
];

fn fs_copy_call() -> String {
    ["std::fs::", "copy("].concat()
}

/// Host mutation calls already present in profile production code that the
/// Issue boundary audited and excludes: verification probe fixtures/cleanup
/// and evidence writers. These are matched only by the enclosing function
/// name, never by file name.
const AUDITED_FUNCTIONS: &[(&str, &str)] = &[
    ("write_json", "evidence envelope writer"),
    ("write_evidence", "evidence envelope writer"),
    ("write_summary", "data assurance evidence writer"),
    ("finish", "ingest stage2 evidence writer"),
    (
        "verify_build_and_smoke",
        "verification command temp bundle cleanup",
    ),
    (
        "cleanup_created",
        "required_option_values probe fixture cleanup",
    ),
    (
        "ensure_real_directory",
        "required_option_values probe fixture dir",
    ),
    ("derive", "required_option_values probe fixture writer"),
    (
        "write_fixture_pair",
        "required_option_values probe fixture writer",
    ),
    ("rewrite", "required_option_probe no-help fixture rewrite"),
    ("drop", "required_option_probe fixture cleanup"),
    (
        "create_new_file",
        "required_option_probe no-help fixture writer",
    ),
    (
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

fn command_program(line: &str) -> Option<&str> {
    let index = line.find("Command::new(\"")?;
    let rest = &line[index + "Command::new(\"".len()..];
    let end = rest.find('"')?;
    Some(&rest[..end])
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
    let mut hits = Vec::new();
    let mut depth = 0i32;
    let mut skip_item: Option<(i32, bool)> = None;
    let mut pending_cfg_test = false;
    let mut fn_stack: Vec<(i32, String, bool)> = Vec::new();
    for (index, (raw, code)) in raw_lines.iter().zip(sanitized.iter()).enumerate() {
        let trimmed = code.trim();
        let brace_delta = code.matches('{').count() as i32 - code.matches('}').count() as i32;

        if let Some((start_depth, opened)) = skip_item {
            let now_open = opened || code.contains('{');
            depth += brace_delta;
            if !now_open && trimmed.ends_with(';') {
                skip_item = None;
            } else if now_open && depth <= start_depth {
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
            if trimmed.ends_with(';') && !now_open {
                skip_item = None;
            } else if now_open && depth <= start_depth {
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
        let mut matched_operation = None;
        if code.contains(&fs_copy_call()) {
            matched_operation = Some(["std::fs::", "copy"].concat());
        }
        if matched_operation.is_none() {
            for pattern in MUTATION_PATTERNS {
                if code.contains(*pattern) {
                    matched_operation = Some((*pattern).trim_end_matches('(').to_string());
                    break;
                }
            }
        }
        if let Some(program) = command_program(raw)
            && matches!(
                program,
                "npm"
                    | "npx"
                    | "pnpm"
                    | "yarn"
                    | "pip"
                    | "pip3"
                    | "uv"
                    | "poetry"
                    | "python"
                    | "python3"
            )
        {
            matched_operation = Some(format!("Command::new({program})"));
        }
        if let Some(operation) = matched_operation {
            let audited = current_fn.is_some_and(|name| {
                AUDITED_FUNCTIONS
                    .iter()
                    .any(|(allowed, _)| *allowed == name)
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
    let sample = synthetic.path().join("sample.rs");
    std::fs::write(
        &sample,
        "fn sneaky(root: &Path) {\n    std::fs::write(root.join(\"x\"), b\"x\").unwrap();\n}\n",
    )
    .unwrap();
    let detected = direct_write_hits(&sample);
    assert_eq!(detected.len(), 1, "{detected:?}");
    assert!(detected[0].contains("`sneaky`"), "{detected:?}");
}
