//! Issue #1661: the configurable time limit of a Bash command.
//!
//! Every run of the binary is a child process with its own environment, a
//! throwaway `HOME` and workspace, and local fake addresses only.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use commandagent::config::bash_timeout::CallLimit;
use commandagent::tools::bash::{
    dangerous_command_blocked_from_error, environment_listing_blocked_from_error, run_with_limit,
};

const FLAG: &str = "--bash-timeout-secs";
const ENV: &str = "COMMANDAGENT_BASH_TIMEOUT_SECS";
const KEY: &str = "bash_timeout_secs";
const CLOSED: &str = "http://127.0.0.1:9";

fn command(root: &Path, base_url: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_commandagent"));
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", root.join("home"))
        .current_dir(root)
        .arg("--cwd")
        .arg(root)
        .arg("--state-dir")
        .arg(root.join("state"))
        .args(["--provider", "openai-compatible", "--model", "fake"])
        .args(["--base-url", base_url])
        .args(["--ollama-host", CLOSED, "--lm-studio-host", CLOSED]);
    command
}

fn workspace(preset_value: Option<&str>) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("workspace");
    std::fs::create_dir_all(dir.path().join(".commandagent")).expect("config dir");
    if let Some(value) = preset_value {
        std::fs::write(
            dir.path().join(".commandagent/config.toml"),
            format!("[preset.base]\n{KEY} = {value}\n\n[preset.t]\nextends = \"base\"\n"),
        )
        .expect("config");
    }
    dir
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn doctor(flag: Option<&str>, env: Option<&str>, preset: Option<&str>) -> Output {
    let dir = workspace(preset);
    let mut command = command(dir.path(), CLOSED);
    command.arg("--doctor");
    if let Some(value) = flag {
        command.arg(format!("{FLAG}={value}"));
    }
    if let Some(value) = env {
        command.env(ENV, value);
    }
    if preset.is_some() {
        command.args(["--preset", "t"]);
    }
    command.output().expect("run doctor")
}

#[test]
fn doctor_shows_the_value_and_source_in_order() {
    for (flag, env, preset, expected) in [
        (None, None, None, "180 s (source=default)"),
        (None, None, Some("7"), "7 s (source=preset:base)"),
        (None, Some("8"), Some("7"), "8 s (source=env)"),
        (Some("9"), Some("8"), Some("7"), "9 s (source=flag)"),
    ] {
        let shown = text(&doctor(flag, env, preset));
        let line = format!("Bash command time limit: {expected}");
        assert!(shown.contains(&line), "missing `{line}` in:\n{shown}");
    }
}

#[test]
fn a_wrong_flag_value_is_an_error() {
    for value in ["0", "-1", "abc", "1.5"] {
        let output = doctor(Some(value), None, None);
        let shown = text(&output);
        assert!(!output.status.success(), "{value}: {shown}");
        assert!(
            shown.contains("invalid value") && shown.contains(FLAG),
            "{value}: {shown}"
        );
    }
}

#[test]
fn a_wrong_environment_value_is_an_error_also_when_the_flag_wins() {
    for value in ["0", "-1", "abc", ""] {
        for flag in [None, Some("5")] {
            let output = doctor(flag, Some(value), None);
            let shown = text(&output);
            assert!(!output.status.success(), "{value:?} {flag:?}: {shown}");
            assert!(
                shown.contains(&format!("{ENV} must be a positive integer")),
                "{value:?} {flag:?}: {shown}"
            );
        }
    }
}

#[test]
fn a_wrong_preset_value_is_an_error_also_when_another_source_wins() {
    for value in ["0", "-1", "\"abc\""] {
        for (flag, env) in [(None, None), (Some("5"), None), (None, Some("5"))] {
            let output = doctor(flag, env, Some(value));
            let shown = text(&output);
            assert!(!output.status.success(), "{value} {flag:?}: {shown}");
            assert!(
                shown.contains(&format!("preset.base.{KEY}")) && !shown.contains("unknown"),
                "{value} {flag:?}: {shown}"
            );
        }
    }
}

/// A fake provider whose first chat reply calls Bash and whose later replies
/// end the turn. It records every request.
struct FakeProvider {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
}

impl FakeProvider {
    fn calling_bash(command: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake");
        listener.set_nonblocking(true).expect("nonblocking");
        let url = format!("http://{}", listener.local_addr().expect("address"));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let arguments = serde_json::json!({ "command": command }).to_string();
        let (seen, done) = (requests.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut chats = 0;
            while !done.load(Ordering::SeqCst) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                };
                stream.set_nonblocking(false).expect("blocking stream");
                let request = read_request(&mut stream);
                let (status, body) = if request.starts_with("POST /v1/chat/completions ") {
                    chats += 1;
                    let message = if chats == 1 {
                        serde_json::json!({"content": null, "tool_calls": [{
                            "id": "call_1", "type": "function",
                            "function": {"name": "Bash", "arguments": arguments}}]})
                    } else {
                        serde_json::json!({"content": "done"})
                    };
                    let body = serde_json::json!({"model": "fake",
                        "choices": [{"message": message}],
                        "usage": {"prompt_tokens": 1, "completion_tokens": 1}});
                    ("200 OK", body.to_string())
                } else {
                    ("404 Not Found", "{}".to_string())
                };
                seen.lock().expect("requests").push(request);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Self {
            url,
            requests,
            stop,
        }
    }
}

impl Drop for FakeProvider {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn read_request(stream: &mut std::net::TcpStream) -> String {
    let mut data = Vec::new();
    let mut buffer = [0_u8; 4096];
    loop {
        let read = stream.read(&mut buffer).unwrap_or(0);
        data.extend_from_slice(&buffer[..read]);
        let text = String::from_utf8_lossy(&data).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if body.len() >= length {
                return text;
            }
        }
        if read == 0 {
            return text;
        }
    }
}

/// A Verify step runs a command of several parts one part at a time.
const VERIFY_PLAN: &str = "goal: check the workspace\nsteps:\n  - id: check\n    kind: verify\n    expected_result: pass\n    instruction: Run the command.\n    verify:\n      - test -e .\n";

/// Everything a run printed, sent to the provider and wrote below its root.
fn run_record(bash: &str, extra: &[&str]) -> String {
    run_record_of(bash, extra, &["--prompt", "Run the command."])
}

fn run_record_of(bash: &str, extra: &[&str], action: &[&str]) -> String {
    let dir = workspace(None);
    std::fs::write(dir.path().join("plan.yaml"), VERIFY_PLAN).expect("plan");
    let provider = FakeProvider::calling_bash(bash);
    let output = command(dir.path(), &provider.url)
        .args(["--yes", "--max-iterations", "3"])
        .args(extra)
        .args(action)
        .output()
        .expect("run the binary");
    let mut record = text(&output);
    record.push_str(&provider.requests.lock().expect("requests").join("\n"));
    append_files(dir.path(), &mut record);
    record
}

fn append_files(directory: &Path, record: &mut String) {
    for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            append_files(&path, record);
        } else if let Ok(content) = std::fs::read_to_string(&path) {
            record.push_str(&content);
        }
    }
}

#[test]
fn a_model_bash_call_uses_the_configured_limit() {
    let record = run_record("sleep 3", &[FLAG, "1"]);
    assert!(
        record.contains("command timed out after 1000 ms (configured limit)"),
        "{record}"
    );
}

#[test]
fn the_bash_tool_description_shows_the_configured_limit() {
    let record = run_record("true", &[FLAG, "7"]);
    assert!(
        record.contains(
            "A command is stopped after 7 seconds, or sooner when the step has less time left."
        ),
        "{record}"
    );
}

/// The step ends with the call, so no later request carries the result: the
/// run record shows that the command was cut at the step's end.
#[test]
fn a_model_bash_call_stops_at_the_time_left_for_the_step() {
    let started = Instant::now();
    let record = run_record("sleep 60", &[FLAG, "60", "--step-wall-clock-cap-secs", "3"]);
    let elapsed = started.elapsed();
    assert!(record.contains("step_wall_clock_exhausted"), "{record}");
    assert!(elapsed < Duration::from_secs(30), "{elapsed:?}\n{record}");
}

/// The same for a command that runs in parts.
#[test]
fn a_model_bash_call_in_parts_stops_at_the_time_left_for_the_step() {
    let started = Instant::now();
    let record = run_record_of(
        "sleep 60 && sleep 60",
        &[FLAG, "60", "--step-wall-clock-cap-secs", "3"],
        &["--run-plan", "plan.yaml"],
    );
    let elapsed = started.elapsed();
    assert!(record.contains("step_wall_clock_exhausted"), "{record}");
    // One part is named, not the whole command: the call ran in parts.
    assert!(record.contains("command `sleep 60` took"), "{record}");
    assert!(elapsed < Duration::from_secs(30), "{elapsed:?}\n{record}");
}

fn run_limited(
    bash: &str,
    root: &Path,
    limit: CallLimit,
    is_cancelled: impl Fn() -> bool,
) -> (String, Duration) {
    let started = Instant::now();
    let error = run_with_limit(bash, root, true, limit, is_cancelled, || false)
        .expect_err("the command is stopped");
    (error.to_string(), started.elapsed())
}

#[test]
fn a_timeout_names_the_limit_that_applied() {
    let dir = tempfile::tempdir().expect("workspace");
    let one = Duration::from_secs(1);
    let two = Duration::from_secs(2);
    for (limit, expected) in [
        (CallLimit::configured(one), "1000 ms (configured limit)"),
        (
            CallLimit::within_step(one, two),
            "1000 ms (configured limit)",
        ),
        (
            CallLimit::within_step(two, one),
            "1000 ms (time left for the step)",
        ),
    ] {
        let (message, elapsed) = run_limited("sleep 30", dir.path(), limit, || false);
        assert!(
            message.starts_with("command_timeout: sleep 30\n"),
            "{message}"
        );
        assert!(message.contains(expected), "{message}");
        assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    }
}

/// A refused environment listing is judged before the time limit, so it is no
/// timeout even with no time left; a timeout is no refusal of either class.
#[test]
fn a_refusal_and_a_timeout_stay_apart() {
    let dir = tempfile::tempdir().expect("workspace");
    let run = |bash: &str, step_remaining: Duration| {
        let limit = CallLimit::within_step(Duration::from_secs(60), step_remaining);
        run_with_limit(bash, dir.path(), true, limit, || false, || false)
            .expect_err("the command is stopped")
    };
    // Were it ever run, it would print nothing.
    let refused = run("printenv COMMANDAGENT_NO_SUCH_VARIABLE", Duration::ZERO);
    assert!(
        environment_listing_blocked_from_error(&refused),
        "{refused}"
    );
    let timeout = run("sleep 30", Duration::from_millis(100));
    assert!(
        timeout.to_string().starts_with("command_timeout: "),
        "{timeout}"
    );
    assert!(
        !environment_listing_blocked_from_error(&timeout),
        "{timeout}"
    );
    assert!(!dangerous_command_blocked_from_error(&timeout), "{timeout}");
}

#[test]
fn a_timed_out_command_leaves_no_process_of_its_group() {
    let dir = tempfile::tempdir().expect("workspace");
    let limit = CallLimit::configured(Duration::from_secs(1));
    std::fs::write(
        dir.path().join("child.sh"),
        "sleep 30 &\necho $! > child.pid\nwait\n",
    )
    .expect("script");
    let (message, _) = run_limited("sh child.sh", dir.path(), limit, || false);
    assert!(message.starts_with("command_timeout: "), "{message}");
    let pid = std::fs::read_to_string(dir.path().join("child.pid")).expect("child pid");
    let alive = || {
        Command::new("ps")
            .args(["-p", pid.trim()])
            .output()
            .expect("probe the child")
            .status
            .success()
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    while alive() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!alive(), "process {pid} is still there");
}

#[test]
fn interrupting_works_at_once_under_a_long_limit() {
    let dir = tempfile::tempdir().expect("workspace");
    let limit = CallLimit::configured(Duration::from_secs(600));
    let started = Instant::now();
    let interrupted = move || started.elapsed() >= Duration::from_millis(200);
    let (message, elapsed) = run_limited("sleep 30", dir.path(), limit, interrupted);
    assert!(message.starts_with("command_aborted_by_user"), "{message}");
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
}
