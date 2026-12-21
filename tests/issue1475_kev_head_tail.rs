#![cfg(unix)]

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use commandagent::minimal_loop::kev_client::{KevConfig, KevGate, set_cli_kev_enabled};
use commandagent::sensitive_data::{SecretCatalog, install_scope, reset_scopes_for_tests};
use commandagent::tools::bash::{
    BashOutcome, BashOutcomeKind, format_outcome, run_structured,
    run_structured_cancel_and_force_with_spill,
};
use commandagent::tools::output_spill::{FILE_LIMIT_BYTES, SpillStore, dropped_stream_marker};
use commandagent::tools::read;
use commandagent::tools::workspace_policy::WorkspacePolicy;
use commandagent::util::{head_tail_excerpt, head_tail_excerpt_parts};
use serde_json::{Value, json};

const CHILD_SCENARIO: &str = "ISSUE1475_SCENARIO";
const CHILD_OK: &str = "ISSUE1475_CHILD_OK:";
const KEV_LIMIT: usize = 128_000;
const KEV_HEAD: usize = 42_000;
const HEADING: &str = "bash output truncated";
const RUN_TIMEOUT: Duration = Duration::from_secs(60);

fn spawn_child(scenario: &str) -> std::process::Output {
    let exe = std::env::current_exe().expect("current test binary");
    let scratch = tempfile::tempdir().expect("child scratch");
    fs::create_dir_all(scratch.path().join("home")).unwrap();
    let path =
        std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin:/usr/sbin:/sbin".to_string());
    Command::new(exe)
        .args([
            "--exact",
            "child_scenario",
            "--nocapture",
            "--test-threads=1",
        ])
        .env_clear()
        .env("PATH", path)
        .env("HOME", scratch.path().join("home"))
        .env("TMPDIR", scratch.path())
        .env(CHILD_SCENARIO, scenario)
        .current_dir(scratch.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("spawn child scenario")
}

fn assert_scenario_ok(scenario: &str) {
    let output = spawn_child(scenario);
    assert!(
        output.status.success(),
        "scenario {scenario} failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains(&format!("{CHILD_OK}{scenario}")),
        "scenario {scenario} produced no completion line:\n{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

fn workspace_in(temp: &tempfile::TempDir) -> PathBuf {
    let ws = temp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    ws.canonicalize().unwrap()
}

fn run_bash(command: &str, ws: &Path) -> BashOutcome {
    run_structured(command, ws, false, RUN_TIMEOUT, || false).expect("structured bash outcome")
}

fn split_excerpt(text: &str) -> (&str, &str, &str) {
    let start = text.find("[commandagent:").expect("excerpt marker");
    let end = start + text[start..].find('\n').expect("marker newline");
    (&text[..start], &text[start..end], &text[end + 1..])
}

fn marker_line_count(text: &str) -> usize {
    text.lines()
        .filter(|line| line.starts_with("[commandagent: bash output truncated"))
        .count()
}

fn assert_line_excerpt(original: &str, excerpt: &str) {
    assert_eq!(marker_line_count(excerpt), 1, "excerpt:\n{excerpt}");
    let (head, marker, tail) = split_excerpt(excerpt);
    let total_lines = original.lines().count();
    let head_lines = head.lines().count();
    let tail_lines = tail.lines().count();
    let first = head_lines + 1;
    let last = total_lines - tail_lines;
    let omitted_lines = last - first + 1;
    let omitted_bytes = original.len() - head.len() - tail.len();
    let expected = format!(
        "[commandagent: {HEADING}: omitted lines {first}-{last} ({omitted_lines} lines, {omitted_bytes} bytes) of {total_lines}; kept first {} and last {} bytes]",
        head.len(),
        tail.len()
    );
    assert_eq!(marker, expected, "excerpt:\n{excerpt}");
    assert!(!head.is_empty() && !tail.is_empty(), "excerpt:\n{excerpt}");
    assert!(
        head.len() + tail.len() <= KEV_LIMIT,
        "kept {} bytes over {KEV_LIMIT}",
        head.len() + tail.len()
    );
    assert!(
        excerpt.len() <= KEV_LIMIT + expected.len() + 2,
        "marker and newline must sit outside the {KEV_LIMIT} byte budget"
    );
}

#[test]
fn kev_enabled_stream_truncation_keeps_head_and_tail() {
    assert_scenario_ok("stream_truncation");
}

#[test]
fn kev_enabled_blob_and_sed_guidance_use_truncated_body_numbers() {
    assert_scenario_ok("blob_sed");
}

#[test]
fn kev_enabled_secrets_redacted_before_head_tail_cut() {
    assert_scenario_ok("secrets_cuts");
}

#[test]
fn kev_enabled_secrets_cross_original_cuts_before_redaction() {
    assert_scenario_ok("secrets_original_cuts");
}

#[test]
fn kev_disabled_and_read_limit_behaviour_is_unchanged() {
    assert_scenario_ok("disabled_baseline");
    assert_scenario_ok("read_limit");
}

#[test]
fn kev_enabled_dropped_stream_uses_dropped_marker_and_kev_limits() {
    assert_scenario_ok("dropped_stream");
}

#[test]
fn child_scenario() {
    let Ok(scenario) = std::env::var(CHILD_SCENARIO) else {
        return;
    };
    match scenario.as_str() {
        "stream_truncation" => scenario_stream_truncation(),
        "blob_sed" => scenario_blob_sed(),
        "secrets_cuts" => scenario_secrets_cuts(),
        "secrets_original_cuts" => scenario_secrets_original_cuts(),
        "disabled_baseline" => scenario_disabled_baseline(),
        "read_limit" => scenario_read_limit(),
        "dropped_stream" => scenario_dropped_stream(),
        other => panic!("unknown ISSUE1475 scenario: {other}"),
    }
    println!("{CHILD_OK}{scenario}");
}

fn scenario_stream_truncation() {
    set_cli_kev_enabled(true);
    let temp = tempfile::tempdir().unwrap();
    let ws = workspace_in(&temp);

    let lines_payload: String = (1..=9_000)
        .map(|number| format!("out-line-{number:05}\n"))
        .collect();
    assert!(lines_payload.len() > KEV_LIMIT);
    fs::write(ws.join("lines.txt"), &lines_payload).unwrap();
    let outcome = run_bash("cat lines.txt", &ws);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    assert_eq!(
        outcome.stdout,
        head_tail_excerpt(&lines_payload, KEV_LIMIT, KEV_HEAD, HEADING)
    );
    assert_line_excerpt(&lines_payload, &outcome.stdout);
    assert!(outcome.stdout.starts_with("out-line-00001\n"));
    assert!(outcome.stdout.ends_with("out-line-09000\n"));

    let single = "x".repeat(KEV_LIMIT + 5_000);
    fs::write(ws.join("single.txt"), &single).unwrap();
    let outcome = run_bash("cat single.txt", &ws);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    assert_eq!(
        outcome.stdout,
        head_tail_excerpt(&single, KEV_LIMIT, KEV_HEAD, HEADING)
    );
    let (head, marker, tail) = split_excerpt(&outcome.stdout);
    assert_eq!(head.strip_suffix('\n').unwrap_or(head).len(), KEV_HEAD);
    assert_eq!(tail.len(), KEV_LIMIT - KEV_HEAD);
    let tail_start = single.len() - (KEV_LIMIT - KEV_HEAD);
    assert_eq!(
        marker,
        format!(
            "[commandagent: {HEADING}: omitted bytes {}-{tail_start} ({} bytes) on line 1 of 1; kept first {KEV_HEAD} and last {} bytes]",
            KEV_HEAD + 1,
            tail_start - KEV_HEAD,
            KEV_LIMIT - KEV_HEAD
        )
    );

    let multibyte = format!("a{}", "あ".repeat(50_000));
    fs::write(ws.join("multibyte.txt"), &multibyte).unwrap();
    let outcome = run_bash("cat multibyte.txt", &ws);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    assert_eq!(
        outcome.stdout,
        head_tail_excerpt(&multibyte, KEV_LIMIT, KEV_HEAD, HEADING)
    );
    let (head, marker, tail) = split_excerpt(&outcome.stdout);
    let head = head.strip_suffix('\n').unwrap_or(head);
    assert!(!outcome.stdout.contains('\u{FFFD}'));
    assert!(head.len() <= KEV_HEAD && !head.is_empty());
    assert!(tail.len() <= KEV_LIMIT - KEV_HEAD && !tail.is_empty());
    assert!(
        head.ends_with('あ'),
        "head must stop on a character boundary"
    );
    assert!(
        tail.starts_with('あ'),
        "tail must start on a character boundary"
    );
    assert!(marker.contains("omitted bytes 41999-"), "{marker}");

    for (name, payload) in [
        ("exact.txt", "e".repeat(KEV_LIMIT)),
        ("below.txt", "b".repeat(KEV_LIMIT - 1)),
    ] {
        fs::write(ws.join(name), &payload).unwrap();
        let outcome = run_bash(&format!("cat {name}"), &ws);
        assert_eq!(outcome.stdout, payload, "{name}");
        assert!(!outcome.stdout.contains("[commandagent:"), "{name}");
    }

    let stderr_payload: String = (1..=9_000)
        .map(|number| format!("err-line-{number:05}\n"))
        .collect();
    let stdout_payload: String = (1..=9_000)
        .map(|number| format!("out-line-{number:05}\n"))
        .collect();
    fs::write(ws.join("stdout2.txt"), &stdout_payload).unwrap();
    fs::write(ws.join("stderr2.txt"), &stderr_payload).unwrap();
    let outcome = run_bash("cat stdout2.txt; cat stderr2.txt >&2", &ws);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    assert_eq!(
        outcome.stdout,
        head_tail_excerpt(&stdout_payload, KEV_LIMIT, KEV_HEAD, HEADING)
    );
    assert_eq!(
        outcome.stderr,
        head_tail_excerpt(&stderr_payload, KEV_LIMIT, KEV_HEAD, HEADING)
    );
    assert_line_excerpt(&stdout_payload, &outcome.stdout);
    assert_line_excerpt(&stderr_payload, &outcome.stderr);
}

fn scenario_disabled_baseline() {
    let temp = tempfile::tempdir().unwrap();
    let ws = workspace_in(&temp);

    let small = "small line\n".to_string();
    fs::write(ws.join("small.txt"), &small).unwrap();
    let outcome = run_bash("cat small.txt", &ws);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    assert_eq!(outcome.stdout, small);

    let big: String = (1..=12_000)
        .map(|number| format!("line-{number:05}\n"))
        .collect();
    assert!(big.len() > KEV_LIMIT);
    fs::write(ws.join("big.txt"), &big).unwrap();
    let outcome = run_bash("cat big.txt", &ws);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    assert_eq!(
        outcome.stdout,
        head_tail_excerpt(&big, 24_000, 8_000, HEADING)
    );
    assert!(
        outcome
            .stdout
            .contains("[commandagent: bash output truncated: omitted lines ")
    );
    assert!(outcome.stdout.starts_with("line-00001\n"));
    assert!(outcome.stdout.ends_with("line-12000\n"));

    let exact = "a".repeat(KEV_LIMIT);
    fs::write(ws.join("exact.txt"), &exact).unwrap();
    let outcome = run_bash("cat exact.txt", &ws);
    assert_eq!(
        outcome.stdout,
        head_tail_excerpt(&exact, 24_000, 8_000, HEADING)
    );
}

fn scenario_read_limit() {
    set_cli_kev_enabled(true);
    let temp = tempfile::tempdir().unwrap();
    let ws = workspace_in(&temp);
    let mut content = String::new();
    for number in 1..=5_000 {
        content.push_str(&format!("row-{number:04} {}\n", "y".repeat(25)));
    }
    assert!(content.len() > KEV_LIMIT);
    let path = ws.join("big.txt");
    fs::write(&path, &content).unwrap();
    let result = read::run(&ws, &path, None, None, WorkspacePolicy::Normal).expect("read big");
    let numbered = content
        .lines()
        .enumerate()
        .map(|(index, line)| format!("{}: {}", index + 1, line))
        .collect::<Vec<_>>()
        .join("\n");
    let expected_body = commandagent::util::excerpt_with_newline_marker(
        &numbered,
        KEV_LIMIT,
        "[commandagent: output truncated at 128000 bytes]",
    );
    assert!(
        result.ends_with(&expected_body),
        "Read 128KB truncation must stay head-only with the old marker"
    );
    assert!(result.contains("[commandagent: output truncated at 128000 bytes]"));
    assert!(!result.contains("[commandagent: bash output truncated"));
    assert!(!result.contains("row-5000"));
}

#[derive(Debug)]
struct OmittedPointer {
    command: String,
    path: PathBuf,
    start: usize,
    end: usize,
    sed_start: usize,
    sed_end: usize,
}

fn unquote_path(token: &str) -> PathBuf {
    if token.len() >= 2 && token.starts_with('\'') && token.ends_with('\'') {
        PathBuf::from(token[1..token.len() - 1].replace("'\\''", "'"))
    } else {
        PathBuf::from(token)
    }
}

fn parse_omitted_pointers(compressed: &str) -> Vec<OmittedPointer> {
    let mut pointers = Vec::new();
    let mut rest = compressed;
    while let Some(index) = rest.find("[CommandKev omitted lines ") {
        let after = &rest[index + "[CommandKev omitted lines ".len()..];
        let (range_token, _) = after.split_once(' ').expect("omitted range token");
        let (start, end) = range_token.split_once('-').expect("omitted range");
        let start: usize = start.parse().expect("omitted start");
        let end: usize = end.parse().expect("omitted end");
        let tag = "inspect via `";
        let command_start = after.find(tag).expect("pointer command start") + tag.len();
        let command_end = after[command_start..]
            .find('`')
            .expect("pointer command end")
            + command_start;
        let command = after[command_start..command_end].to_string();
        let command_body = command
            .strip_prefix("sed -n '")
            .expect("sed guidance prefix");
        let (sed_range, path_token) = command_body.split_once("p' ").expect("sed guidance range");
        let (sed_start, sed_end) = sed_range.split_once(',').expect("sed range separator");
        let sed_start: usize = sed_start.parse().expect("sed start");
        let sed_end: usize = sed_end.parse().expect("sed end");
        let path = unquote_path(path_token.trim());
        pointers.push(OmittedPointer {
            command,
            path,
            start,
            end,
            sed_start,
            sed_end,
        });
        rest = &after[command_end..];
    }
    pointers
}

struct MockKev {
    base_url: String,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockKev {
    fn spawn() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock Kev");
        let addr: SocketAddr = listener.local_addr().expect("mock Kev address");
        listener
            .set_nonblocking(true)
            .expect("nonblocking mock Kev");
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).ok();
                        stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
                        if let Some((path, body)) = read_http_request(&mut stream) {
                            let response_body = mock_kev_response(&path, &body);
                            let response = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                response_body.len(),
                                response_body
                            );
                            let _ = stream.write_all(response.as_bytes());
                            let _ = stream.flush();
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            base_url: format!("http://{addr}"),
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for MockKev {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_http_request(stream: &mut TcpStream) -> Option<(String, String)> {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let read = stream.read(&mut buf).ok()?;
        if read == 0 {
            return None;
        }
        data.extend_from_slice(&buf[..read]);
        let Some(header_end) = data.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&data[..header_end]).to_string();
        let content_length = head
            .lines()
            .find_map(|line| {
                let (key, value) = line.split_once(':')?;
                if key.eq_ignore_ascii_case("content-length") {
                    value.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);
        let body_start = header_end + 4;
        while data.len() < body_start + content_length {
            let read = stream.read(&mut buf).ok()?;
            if read == 0 {
                break;
            }
            data.extend_from_slice(&buf[..read]);
        }
        let body_end = (body_start + content_length).min(data.len());
        let body = String::from_utf8_lossy(&data[body_start..body_end]).to_string();
        let path = head
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap_or("")
            .to_string();
        return Some((path, body));
    }
}

fn mock_kev_response(path: &str, body: &str) -> String {
    if !path.contains("/v1/kev/score_spans") {
        return "{}".to_string();
    }
    let parsed: Value = serde_json::from_str(body).unwrap_or_else(|_| json!({}));
    let spans: Vec<Value> = parsed["spans"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|span| {
            let protected = span["protected"].as_bool().unwrap_or(false);
            json!({
                "span_id": span["span_id"].clone(),
                "calibrated_prob": if protected { 0.95 } else { 0.1 },
                "selected": protected,
                "protected": protected,
            })
        })
        .collect();
    json!({
        "fallback_used": false,
        "latency_ms": 5.0,
        "spans": spans,
    })
    .to_string()
}

fn run_kev_context_gate(
    ws: &Path,
    store: &SpillStore,
    blob_root: PathBuf,
    session_id: &str,
    command: &str,
    formatted: String,
    bash_failed: bool,
) -> String {
    let mock = MockKev::spawn();
    let cfg = KevConfig {
        enabled: true,
        base_url: mock.base_url.clone(),
        session_id: session_id.to_string(),
        budget_tokens: 1200,
        bypass_tokens: 200,
        timeout_ms: 2_000,
        blob_root,
    };
    let mut gate = KevGate::with_config(cfg, "Fix bug", ws);
    assert!(
        gate.is_enabled(),
        "Kev gate must be enabled with mock server"
    );
    gate.set_spill_handle(store.handle());
    gate.after_tool_result(
        "Bash",
        &json!({"command": command}),
        formatted,
        bash_failed,
        None,
        ws,
        None,
    )
}

fn scenario_blob_sed() {
    set_cli_kev_enabled(true);
    let temp = tempfile::tempdir().unwrap();
    let ws = workspace_in(&temp);
    let store = SpillStore::with_root(
        &temp.path().join("spill"),
        "sess-1475-blob",
        false,
        SystemTime::now(),
        None,
    );
    let mut payload = String::new();
    for index in 1..=90 {
        if index == 90 {
            payload.push_str("FAILED tests/test_tail.py::test_tail_case\n");
        } else {
            payload.push_str(&format!("line-{index:03} {}\n", "x".repeat(1590)));
        }
    }
    assert!(payload.len() > KEV_LIMIT, "{}", payload.len());
    fs::write(ws.join("payload.txt"), &payload).unwrap();
    let outcome = run_structured_cancel_and_force_with_spill(
        "cat payload.txt",
        &ws,
        false,
        RUN_TIMEOUT,
        || false,
        || false,
        &store,
    )
    .expect("structured bash outcome");
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    if let Some(bash_dir) = store.bash_dir() {
        assert_eq!(
            fs::read_dir(&bash_dir).unwrap().count(),
            0,
            "Kev enabled must not write Bash spill files"
        );
    }
    let formatted = format_outcome(&outcome);
    let compressed = run_kev_context_gate(
        &ws,
        &store,
        temp.path().join("blobs"),
        "sess-1475-blob",
        "cat payload.txt",
        formatted.clone(),
        true,
    );

    let pointers = parse_omitted_pointers(&compressed);
    assert!(
        !pointers.is_empty(),
        "compressed output must carry omitted pointers:\n{compressed}"
    );
    let blob_path = pointers[0].path.clone();
    assert!(blob_path.is_file(), "{}", blob_path.display());
    let saved = fs::read_to_string(&blob_path).expect("read blob");
    assert_eq!(saved, formatted, "blob must keep the truncated Bash output");
    assert!(saved.contains("FAILED tests/test_tail.py::test_tail_case"));
    let blob_lines: Vec<&str> = saved.lines().collect();
    assert_eq!(
        blob_lines
            .iter()
            .filter(|line| line.starts_with("[commandagent: bash output truncated"))
            .count(),
        1,
        "the truncated body in the blob must carry one marker line"
    );
    let marker_line = blob_lines
        .iter()
        .position(|line| line.starts_with(&format!("[commandagent: {HEADING}: omitted lines ")))
        .expect("truncation marker line in blob")
        + 1;

    let mut crossed_marker = false;
    for pointer in &pointers {
        assert_eq!(pointer.path, blob_path);
        assert_eq!(pointer.sed_start, pointer.start);
        assert_eq!(pointer.sed_end, pointer.end.min(pointer.start + 199));
        let output = Command::new("sh")
            .arg("-c")
            .arg(&pointer.command)
            .output()
            .expect("run sed guidance");
        assert!(
            output.status.success(),
            "sed command failed: {}",
            pointer.command
        );
        let expected: String = blob_lines[pointer.sed_start - 1..=pointer.sed_end - 1]
            .iter()
            .map(|line| format!("{line}\n"))
            .collect();
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            expected,
            "sed guidance must return the omitted blob lines for {}",
            pointer.command
        );
        if (pointer.sed_start..=pointer.sed_end).contains(&marker_line) {
            crossed_marker = true;
            assert!(
                expected.contains("[commandagent: bash output truncated"),
                "range crossing the marker must include it: {expected}"
            );
        }
    }
    assert!(
        crossed_marker,
        "an omitted range must cross the truncation marker line {marker_line}"
    );
    assert!(
        compressed.contains("FAILED tests/test_tail.py::test_tail_case"),
        "kept tail failure line must stay in the compressed output:\n{compressed}"
    );
}

struct ScopeReset;

impl Drop for ScopeReset {
    fn drop(&mut self) {
        reset_scopes_for_tests();
    }
}

fn craft_redacted(
    total: usize,
    positions: &[usize],
    marker: &str,
    first_newline: usize,
    newline_step: usize,
) -> String {
    let mut bytes = vec![b'a'; total];
    let mut pos = first_newline;
    while pos < total {
        let inside_marker = positions
            .iter()
            .any(|start| (*start..*start + marker.len()).contains(&pos));
        if !inside_marker {
            bytes[pos] = b'\n';
        }
        pos += newline_step;
    }
    for &start in positions {
        bytes[start..start + marker.len()].copy_from_slice(marker.as_bytes());
    }
    String::from_utf8(bytes).expect("ASCII redacted payload")
}

fn scenario_secrets_cuts() {
    set_cli_kev_enabled(true);
    reset_scopes_for_tests();
    let _reset = ScopeReset;
    let temp = tempfile::tempdir().unwrap();
    let ws = workspace_in(&temp);
    let secret = "ISSUE1475_SECRET_VALUE_0123456789_ABCDEFGHIJ";
    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential("ISSUE1475_API_KEY", secret)
        .expect("register secret");
    let marker = catalog.marker().to_string();
    install_scope(catalog, Some(&ws), None);

    let total = 160_000usize;
    let tail_start = total - (KEV_LIMIT - KEV_HEAD);
    let positions = [1_000usize, KEV_HEAD - 7, tail_start - 4, tail_start + 5_000];
    let redacted = craft_redacted(total, &positions, &marker, 45_000, 500);
    let original = redacted.replace(&marker, secret);
    assert_eq!(original.matches(secret).count(), positions.len());
    assert_ne!(original, redacted);
    fs::write(ws.join("payload.txt"), &original).unwrap();
    let outcome = run_bash("cat payload.txt", &ws);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    let expected = head_tail_excerpt(&redacted, KEV_LIMIT, KEV_HEAD, HEADING);
    assert_eq!(outcome.stdout, expected);
    assert!(!outcome.stdout.contains(secret));
    assert!(!outcome.stdout.contains("ISSUE1475_SECRET_VALUE"));
    assert!(outcome.stdout.contains(&marker));
    let (head, marker_line, tail) = split_excerpt(&outcome.stdout);
    assert!(
        marker_line.starts_with(&format!(
            "[commandagent: {HEADING}: omitted bytes {}",
            KEV_HEAD + 1
        )),
        "{marker_line}"
    );
    assert_eq!(head.strip_suffix('\n').unwrap_or(head).len(), KEV_HEAD);
    assert_eq!(tail.len(), KEV_LIMIT - KEV_HEAD);

    let store = SpillStore::with_root(
        &temp.path().join("spill"),
        "sess-1475-secrets",
        false,
        SystemTime::now(),
        None,
    );
    let formatted = format_outcome(&outcome);
    let compressed = run_kev_context_gate(
        &ws,
        &store,
        temp.path().join("blobs"),
        "sess-1475-secrets",
        "cat payload.txt",
        formatted,
        false,
    );
    assert!(!compressed.contains(secret));
    assert!(!compressed.contains("ISSUE1475_SECRET_VALUE"));
    let pointers = parse_omitted_pointers(&compressed);
    assert!(!pointers.is_empty(), "blob guidance missing:\n{compressed}");
    let blob_path = pointers[0].path.clone();
    let saved = fs::read_to_string(&blob_path).expect("read blob");
    assert!(!saved.contains(secret));
    assert!(!saved.contains("ISSUE1475_SECRET_VALUE"));
    assert!(saved.contains(&marker));
}

fn scenario_secrets_original_cuts() {
    set_cli_kev_enabled(true);
    reset_scopes_for_tests();
    let _reset = ScopeReset;
    let temp = tempfile::tempdir().unwrap();
    let ws = workspace_in(&temp);
    let secret = "ISSUE1475_ORIGINAL_CUT_SECRET_0123456789_ABCDEFGH";
    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential("ISSUE1475_ORIGINAL_CUT_API_KEY", secret)
        .expect("register original-cut secret");
    let marker = catalog.marker().to_string();
    install_scope(catalog, Some(&ws), None);

    let total = 160_000usize;
    let secret_len = secret.len();
    let original_head_cut = KEV_HEAD;
    let original_tail_cut = total - (KEV_LIMIT - KEV_HEAD);
    let secret_start_head = original_head_cut - 12;
    let secret_start_tail = original_tail_cut - 12;
    assert!(secret_len > 13, "{secret_len}");
    assert!(
        secret_start_head < original_head_cut && original_head_cut < secret_start_head + secret_len,
        "the first secret must straddle the original head cut"
    );
    assert!(
        secret_start_tail < original_tail_cut && original_tail_cut < secret_start_tail + secret_len,
        "the second secret must straddle the original tail cut"
    );

    let mut bytes = vec![b'a'; total];
    let mut pos = 45_000usize;
    while pos < total {
        let near_cut = (pos >= original_head_cut - 1_000 && pos <= original_head_cut + 1_000)
            || (pos >= original_tail_cut - 1_000 && pos <= original_tail_cut + 1_000);
        let inside_secret = [secret_start_head, secret_start_tail]
            .iter()
            .any(|start| (*start..*start + secret_len).contains(&pos));
        if !near_cut && !inside_secret {
            bytes[pos] = b'\n';
        }
        pos += 500;
    }
    bytes[secret_start_head..secret_start_head + secret_len].copy_from_slice(secret.as_bytes());
    bytes[secret_start_tail..secret_start_tail + secret_len].copy_from_slice(secret.as_bytes());
    let original = String::from_utf8(bytes).expect("ASCII original payload");
    assert_eq!(original.len(), total);
    assert_eq!(original.matches(secret).count(), 2);
    assert!(!original[..original_head_cut].contains('\n'));
    assert!(!original[original_head_cut - 1_000..original_head_cut + 1_000].contains('\n'));
    assert!(!original[original_tail_cut - 1_000..original_tail_cut + 1_000].contains('\n'));

    let head_fragment = &secret[..original_head_cut - secret_start_head];
    let tail_fragment = &secret[original_tail_cut - secret_start_tail..];
    assert!(!head_fragment.is_empty() && head_fragment.len() < secret_len);
    assert!(!tail_fragment.is_empty() && tail_fragment.len() < secret_len);
    assert_ne!(head_fragment, tail_fragment);

    let wrong_order =
        head_tail_excerpt(&original, KEV_LIMIT, KEV_HEAD, HEADING).replace(secret, &marker);
    assert!(
        wrong_order.contains(head_fragment),
        "cutting before redaction keeps the head-side secret fragment"
    );
    assert!(
        wrong_order.contains(tail_fragment),
        "cutting before redaction keeps the tail-side secret fragment"
    );

    fs::write(ws.join("payload.txt"), &original).unwrap();
    let outcome = run_bash("cat payload.txt", &ws);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    let redacted = original.replace(secret, &marker);
    assert_eq!(
        original.len() - redacted.len(),
        2 * (secret_len - marker.len())
    );
    assert_eq!(
        outcome.stdout,
        head_tail_excerpt(&redacted, KEV_LIMIT, KEV_HEAD, HEADING)
    );

    let store = SpillStore::with_root(
        &temp.path().join("spill"),
        "sess-1475-original-cuts",
        false,
        SystemTime::now(),
        None,
    );
    let formatted = format_outcome(&outcome);
    let compressed = run_kev_context_gate(
        &ws,
        &store,
        temp.path().join("blobs"),
        "sess-1475-original-cuts",
        "cat payload.txt",
        formatted,
        false,
    );
    let pointers = parse_omitted_pointers(&compressed);
    assert!(!pointers.is_empty(), "blob guidance missing:\n{compressed}");
    let blob_path = pointers[0].path.clone();
    let saved = fs::read_to_string(&blob_path).expect("read blob");
    for forbidden in [secret, head_fragment, tail_fragment] {
        assert!(
            !outcome.stdout.contains(forbidden),
            "Bash output leaked {forbidden}"
        );
        assert!(
            !compressed.contains(forbidden),
            "Kev output leaked {forbidden}"
        );
        assert!(!saved.contains(forbidden), "Kev blob leaked {forbidden}");
    }
    assert!(saved.contains(&marker));
}

fn fixed_line_bytes(line_count: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(line_count * 64);
    for index in 0..line_count {
        let line = format!("{index:06} {}\n", "z".repeat(56));
        debug_assert_eq!(line.len(), 64);
        bytes.extend_from_slice(line.as_bytes());
    }
    bytes
}

fn dropped_final_line(limit: usize, dropped: u64, total: u64) -> String {
    format!(
        "[commandagent: output exceeded {limit} bytes; {dropped} of {total} bytes were dropped from the middle, so line and byte counts above exclude them]"
    )
}

fn dropped_capture(
    payload: &str,
    limit: usize,
    dropped: usize,
    head_limit: usize,
    tail_limit: usize,
) -> String {
    let seam = format!(
        "[commandagent: {dropped} bytes dropped here; only the first {head_limit} and last {tail_limit} bytes of the output are kept]"
    );
    let final_line = dropped_final_line(limit, dropped as u64, payload.len() as u64);
    let mut out = String::with_capacity(payload.len() + 256);
    out.push_str(&payload[..head_limit]);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&seam);
    out.push('\n');
    out.push_str(&payload[payload.len() - tail_limit..]);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&final_line);
    out
}

fn expected_kev_dropped(captured: &str, dropped: u64) -> String {
    let parts = head_tail_excerpt_parts(captured, KEV_LIMIT, KEV_HEAD, HEADING);
    let Some(marker_range) = parts.marker.clone() else {
        return captured.to_string();
    };
    let marker = dropped_stream_marker(HEADING, dropped);
    format!(
        "{}{}{}",
        &parts.text[..marker_range.start],
        marker,
        &parts.text[marker_range.end..]
    )
}

fn scenario_dropped_stream() {
    set_cli_kev_enabled(true);
    let temp = tempfile::tempdir().unwrap();
    let ws = workspace_in(&temp);
    let limit = 8 * 1024 * 1024usize;
    let head_limit = limit / 2;
    let tail_limit = limit - head_limit;
    let dropped = 4_096usize;
    let total = limit + dropped;
    let line_count = total / 64;
    assert_eq!(line_count * 64, total);
    let payload_bytes = fixed_line_bytes(line_count);
    assert_eq!(payload_bytes.len(), total);
    fs::write(ws.join("dropped.bin"), &payload_bytes).unwrap();
    let payload = String::from_utf8(payload_bytes).expect("ASCII line payload");
    let expected_captured = dropped_capture(&payload, limit, dropped, head_limit, tail_limit);
    let expected = expected_kev_dropped(&expected_captured, dropped as u64);

    let outcome = run_bash("cat dropped.bin", &ws);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    assert_eq!(outcome.stdout, expected);
    assert!(!outcome.stdout.contains("omitted lines"));
    assert!(!outcome.stdout.contains("kept first"));
    assert_eq!(marker_line_count(&outcome.stdout), 1);
    let expected_marker = dropped_stream_marker(HEADING, dropped as u64);
    let (head, marker, tail) = split_excerpt(&outcome.stdout);
    assert_eq!(marker, expected_marker);
    assert!(head.len() <= KEV_HEAD);
    assert!(tail.len() <= KEV_LIMIT - KEV_HEAD);
    assert!(head.len() + tail.len() <= KEV_LIMIT);
    assert_eq!(
        outcome.stdout.len(),
        head.len() + marker.len() + 1 + tail.len()
    );
    assert!(!head.is_empty() && !tail.is_empty());
    assert!(payload.starts_with(head));
    assert!(tail.ends_with(&dropped_final_line(limit, dropped as u64, total as u64)));

    fs::write(ws.join("full-stdout.bin"), &payload).unwrap();
    fs::write(ws.join("full-stderr.bin"), &payload).unwrap();
    let both = run_bash("cat full-stdout.bin; cat full-stderr.bin >&2", &ws);
    assert_eq!(both.kind, BashOutcomeKind::Success);
    assert_eq!(both.stdout, expected);
    assert_eq!(both.stderr, expected);
    let formatted = format_outcome(&both);
    assert!(
        formatted.len() <= FILE_LIMIT_BYTES,
        "combined output exceeds Kev blob FILE_LIMIT_BYTES: {}",
        formatted.len()
    );
    assert!(
        formatted.len() <= 2 * (KEV_LIMIT + expected_marker.len() + 2) + 2_048,
        "kept streams exceed the Kev budget: {}",
        formatted.len()
    );
    let store = SpillStore::with_root(
        &temp.path().join("spill-both"),
        "sess-1475-both",
        false,
        SystemTime::now(),
        None,
    );
    let saved_blob = store
        .save_kev_blob("blob_1475_both", &formatted)
        .expect("combined output must stay within the Kev blob limit");
    assert_eq!(
        fs::read(saved_blob).expect("read saved blob").len(),
        formatted.len()
    );
    let formatted_last_line = formatted
        .lines()
        .last()
        .expect("formatted output has a final line")
        .to_string();

    let cfg = KevConfig {
        enabled: true,
        base_url: "http://127.0.0.1:9".to_string(),
        session_id: "sess-1475-failopen".to_string(),
        budget_tokens: 1200,
        bypass_tokens: 200,
        timeout_ms: 100,
        blob_root: temp.path().join("blobs"),
    };
    let mut gate = KevGate::with_config(cfg, "Fix bug", &ws);
    assert!(gate.is_enabled());
    let capped = gate.after_tool_result(
        "Bash",
        &json!({"command": "cat full-stdout.bin; cat full-stderr.bin >&2"}),
        formatted,
        false,
        None,
        &ws,
        None,
    );
    assert!(
        capped.len() <= 25_000,
        "Kev fail-open cap exceeded: {}",
        capped.len()
    );
    assert!(
        capped.contains("kev fail-open"),
        "{}",
        &capped[..capped.len().min(200)]
    );
    assert!(
        capped.ends_with(&formatted_last_line),
        "Kev fail-open cap must keep the last stderr line: {formatted_last_line}"
    );
}
