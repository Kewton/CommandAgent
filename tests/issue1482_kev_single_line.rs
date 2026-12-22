#![cfg(unix)]

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use commandagent::minimal_loop::kev_client::{KevConfig, KevGate, set_cli_kev_enabled};
use commandagent::sensitive_data::{
    SecretCatalog, install_scope, reset_scopes_for_tests, set_current,
};
use commandagent::tools::bash::{
    BashOutcomeKind, format_outcome, run_structured, run_structured_cancel_and_force_with_spill,
};
use commandagent::tools::output_spill::SpillStore;
use commandagent::util::head_tail_excerpt;
use serde_json::{Value, json};

const CHILD_SCENARIO: &str = "ISSUE1482_SCENARIO";
const CHILD_OK: &str = "ISSUE1482_CHILD_OK:";
const RUN_TIMEOUT: Duration = Duration::from_secs(60);
const KEV_LIMIT: usize = 128_000;
const HEADING: &str = "bash output truncated";
const FAIL_OPEN_CAP: usize = 25_000;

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

fn single_line(tag: &str) -> String {
    format!("{tag}_HEAD_{}{tag}_TAIL_", "x".repeat(200_000))
}

fn split_excerpt(text: &str) -> (&str, &str, &str) {
    let start = text.find("[commandagent:").expect("excerpt marker");
    let end = start + text[start..].find('\n').expect("marker newline");
    (&text[..start], &text[start..end], &text[end + 1..])
}

fn header() -> &'static str {
    "outcome: Success\nstatus: exit status: 0\nelapsed_ms: 5\nsummary: command succeeded\nstdout:\n"
}

fn store_for(temp: &tempfile::TempDir, session_id: &str) -> SpillStore {
    SpillStore::with_root(
        &temp.path().join("spill"),
        session_id,
        false,
        SystemTime::now(),
        None,
    )
}

fn run_kev_gate(
    ws: &Path,
    store: &SpillStore,
    base_url: &str,
    session_id: &str,
    formatted: String,
    timeout_ms: u64,
) -> String {
    let cfg = KevConfig {
        enabled: true,
        base_url: base_url.to_string(),
        session_id: session_id.to_string(),
        budget_tokens: 1200,
        bypass_tokens: 200,
        timeout_ms,
        blob_root: ws.join("blobs"),
    };
    let mut gate = KevGate::with_config(cfg, "Fix bug", ws);
    assert!(gate.is_enabled());
    gate.set_spill_handle(store.handle());
    gate.after_tool_result(
        "Bash",
        &json!({"command": "cat payload.txt"}),
        formatted,
        false,
        None,
        ws,
        None,
    )
}

struct MockKev {
    base_url: String,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    requests: Arc<Mutex<Vec<(String, String)>>>,
}

impl MockKev {
    fn spawn() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock Kev");
        let addr: SocketAddr = listener.local_addr().expect("mock Kev address");
        listener
            .set_nonblocking(true)
            .expect("nonblocking mock Kev");
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let thread_stop = Arc::clone(&stop);
        let thread_requests = Arc::clone(&requests);
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).ok();
                        stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
                        if let Some((path, body)) = read_http_request(&mut stream) {
                            thread_requests
                                .lock()
                                .unwrap()
                                .push((path.clone(), body.clone()));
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
            requests,
        }
    }

    fn score_spans_bodies(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _)| path.contains("/v1/kev/score_spans"))
            .map(|(_, body)| body.clone())
            .collect()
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

fn unquote_path(token: &str) -> PathBuf {
    if token.len() >= 2 && token.starts_with('\'') && token.ends_with('\'') {
        PathBuf::from(token[1..token.len() - 1].replace("'\\''", "'"))
    } else {
        PathBuf::from(token)
    }
}

fn blob_path_from_guidance(compressed: &str) -> PathBuf {
    let marker = "sed -n '";
    let start = compressed.find(marker).expect("blob guidance") + marker.len();
    let after_range = &compressed[start..];
    let range_end = after_range.find("p' ").expect("range end") + 3;
    let rest = &after_range[range_end..];
    let end = rest.find('`').expect("guidance end");
    unquote_path(rest[..end].trim())
}

struct ScopeReset;

impl Drop for ScopeReset {
    fn drop(&mut self) {
        reset_scopes_for_tests();
    }
}

#[test]
fn kev_on_single_line_keeps_head_and_tail_for_fail_open_and_normal_answers() {
    assert_scenario_ok("single_line_fail_open");
    assert_scenario_ok("single_line_normal");
}

#[test]
fn kev_on_single_line_fail_open_result_does_not_leak_unscrubbed_secret() {
    assert_scenario_ok("secret_fail_open");
}

#[test]
fn kev_fail_open_cut_uses_workspace_scope_marker() {
    assert_scenario_ok("marker_fail_open");
}

#[test]
fn kev_score_spans_requests_never_carry_the_raw_secret() {
    assert_scenario_ok("score_spans_scrubbed");
}

#[test]
fn kev_on_multiline_and_within_limit_outputs_are_unchanged() {
    assert_scenario_ok("multiline_unchanged");
    assert_scenario_ok("within_limit_unchanged");
}

#[test]
fn kev_off_single_line_is_unchanged() {
    assert_scenario_ok("kev_off");
}

#[test]
fn child_scenario() {
    let Ok(scenario) = std::env::var(CHILD_SCENARIO) else {
        return;
    };
    match scenario.as_str() {
        "single_line_fail_open" => scenario_single_line(true),
        "single_line_normal" => scenario_single_line(false),
        "secret_fail_open" => scenario_secret_fail_open(),
        "marker_fail_open" => scenario_marker_fail_open(),
        "score_spans_scrubbed" => scenario_score_spans_scrubbed(),
        "multiline_unchanged" => scenario_multiline_unchanged(),
        "within_limit_unchanged" => scenario_within_limit_unchanged(),
        "kev_off" => scenario_kev_off(),
        other => panic!("unknown ISSUE1482 scenario: {other}"),
    }
    println!("{CHILD_OK}{scenario}");
}

fn scenario_single_line(fail_open: bool) {
    set_cli_kev_enabled(true);
    let temp = tempfile::tempdir().unwrap();
    let ws = workspace_in(&temp);
    let mock = (!fail_open).then(MockKev::spawn);
    for (label, tag, command) in [
        ("stdout", "OUT", "cat payload.txt"),
        ("stderr", "ERR", "cat payload.txt >&2"),
    ] {
        let payload = single_line(tag);
        assert!(payload.len() > KEV_LIMIT);
        fs::write(ws.join("payload.txt"), &payload).unwrap();
        let mode = if fail_open { "failopen" } else { "normal" };
        let session_id = format!("sess-1482-{label}-{mode}");
        let store = store_for(&temp, &session_id);
        let outcome = run_structured_cancel_and_force_with_spill(
            command,
            &ws,
            false,
            RUN_TIMEOUT,
            || false,
            || false,
            &store,
        )
        .expect("structured bash outcome");
        assert_eq!(outcome.kind, BashOutcomeKind::Success);
        let stream = if label == "stdout" {
            &outcome.stdout
        } else {
            &outcome.stderr
        };
        assert!(
            stream.contains(&format!("{tag}_HEAD_")),
            "{label}: Kev-delegated head missing"
        );
        assert!(
            stream.contains(&format!("{tag}_TAIL_")),
            "{label}: Kev-delegated tail missing"
        );
        let (head, marker, tail) = split_excerpt(stream);
        assert!(
            marker.starts_with(&format!("[commandagent: {HEADING}: omitted bytes ")),
            "{label}: marker {marker}"
        );
        let head_len = head.strip_suffix('\n').unwrap_or(head).len();
        assert!(
            head_len <= 42_000 && !tail.is_empty(),
            "{label}: {head_len}"
        );
        assert!(
            head_len + tail.len() <= KEV_LIMIT,
            "{label}: kept {} bytes over {KEV_LIMIT}",
            head_len + tail.len()
        );
        if let Some(bash_dir) = store.bash_dir() {
            assert_eq!(
                fs::read_dir(&bash_dir).unwrap().count(),
                0,
                "{label}: Kev on must not write Bash spill files"
            );
        }
        let formatted = format_outcome(&outcome);
        assert!(formatted.len() > KEV_LIMIT);
        let base_url = mock
            .as_ref()
            .map(|mock| mock.base_url.as_str())
            .unwrap_or("http://127.0.0.1:9");
        let timeout_ms = if fail_open { 100 } else { 2_000 };
        let compressed = run_kev_gate(&ws, &store, base_url, &session_id, formatted, timeout_ms);
        assert!(
            compressed.len() <= FAIL_OPEN_CAP,
            "{label}: fail-open cap exceeded: {}",
            compressed.len()
        );
        assert!(
            compressed.contains(&format!("{tag}_HEAD_")),
            "{label}: model-visible head missing:\n{compressed}"
        );
        assert!(
            compressed.contains(&format!("{tag}_TAIL_")),
            "{label}: model-visible tail missing:\n{compressed}"
        );
    }
}

fn scenario_secret_fail_open() {
    reset_scopes_for_tests();
    let _reset = ScopeReset;
    let temp = tempfile::tempdir().unwrap();
    let ws = workspace_in(&temp);
    let secret = "ISSUE1482_SECRET_VALUE_0123456789_ABCDEFGHIJ";
    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential("ISSUE1482_API_KEY", secret)
        .expect("register secret");
    let marker = catalog.marker().to_string();
    let context = install_scope(catalog, Some(&ws), None);
    assert_eq!(marker, "<redacted>");
    assert_eq!(secret.len(), 44);
    assert_eq!(marker.len(), 10);

    // Geometry on the scrubbed string: each secret (44 bytes) becomes the
    // marker `<redacted>` (10 bytes), so the second marker sits
    // marker.len() + tail_after + suffix.len() bytes before the end.
    // To make the scrubbed tail cut (scrubbed_len - 16,000) fall 4 bytes into
    // that marker:
    //   marker.len() + tail_after + suffix.len() == 16_000 + 4
    let suffix = "\nstderr:\n";
    let tail_after = 16_000 + 4 - marker.len() - suffix.len();
    // The prefix before the first secret is unchanged by scrubbing, so the
    // first marker starts at the same offset as the raw secret: 8,000 - 4.
    let prefix = header();
    let head_marker_start = 8_000usize - 4;
    let pad_len = head_marker_start - prefix.len();
    let middle = "m".repeat(120_000);
    let raw = format!(
        "{prefix}{}{secret}{middle}{secret}{}{suffix}",
        "a".repeat(pad_len),
        "z".repeat(tail_after),
    );
    assert!(raw.len() > 128_000);

    let scrubbed = context.scrub_text(&raw);
    assert!(!scrubbed.contains(secret));
    let head_marker = scrubbed.find(&marker).unwrap();
    assert!(
        head_marker < 8_000 && 8_000 < head_marker + marker.len(),
        "scrubbed head marker {head_marker}..{} must straddle 8,000",
        head_marker + marker.len()
    );
    let tail_marker = scrubbed.rfind(&marker).unwrap();
    let scrubbed_tail_cut = scrubbed.len() - 16_000;
    assert!(
        tail_marker < scrubbed_tail_cut && scrubbed_tail_cut < tail_marker + marker.len(),
        "scrubbed tail marker {tail_marker}..{} must straddle {scrubbed_tail_cut}",
        tail_marker + marker.len()
    );

    let store = store_for(&temp, "sess-1482-secret");
    let compressed = run_kev_gate(
        &ws,
        &store,
        "http://127.0.0.1:9",
        "sess-1482-secret",
        raw,
        100,
    );
    assert!(
        compressed.len() <= FAIL_OPEN_CAP,
        "fail-open cap exceeded: {}",
        compressed.len()
    );
    assert!(compressed.starts_with(prefix), "{compressed}");
    assert!(compressed.ends_with(suffix), "{compressed}");
    assert!(
        !compressed.contains(secret),
        "fail-open leaked the registered secret:\n{compressed}"
    );
    for k in 4..secret.len() {
        assert!(
            !compressed.contains(&secret[..k]),
            "fail-open leaked a head fragment of the secret:\n{compressed}"
        );
        assert!(
            !compressed.contains(&secret[secret.len() - k..]),
            "fail-open leaked a tail fragment of the secret:\n{compressed}"
        );
    }
    let stripped = compressed.replace(&marker, "");
    assert!(
        !stripped.contains("<red") && !stripped.contains("redac") && !stripped.contains("acted>"),
        "the fail-open cut split the redaction marker:\n{compressed}"
    );
}

fn scenario_marker_fail_open() {
    reset_scopes_for_tests();
    let _reset = ScopeReset;
    let temp = tempfile::tempdir().unwrap();
    let ws = workspace_in(&temp);
    let secret = "ISSUE1482_MARKER_SECRET_0123456789_ABC";
    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential("ISSUE1482_COLLIDE_KEY", "redacted")
        .expect("register colliding value");
    catalog
        .register_credential("ISSUE1482_MARKER_KEY", secret)
        .expect("register secret");
    let marker = catalog.marker().to_string();
    assert_eq!(marker, "[hidden]");
    install_scope(catalog, Some(&ws), None);
    // Simulate a worker thread that has the workspace scope registered but no
    // thread-local current scope: the fail-open cut must use the workspace marker.
    set_current(None);
    assert!(commandagent::sensitive_data::active_for(Some(&ws)).is_some());

    let prefix = header();
    let secret_start = 8_000usize - 5;
    let pad_len = secret_start - prefix.len();
    let raw = format!(
        "{prefix}{}{secret}{}\nstderr:\n",
        "a".repeat(pad_len),
        "m".repeat(120_000),
    );
    assert_eq!(raw.find(secret), Some(secret_start));
    assert!(
        marker.len() > 5,
        "the marker must straddle the head cut: {marker}"
    );

    let store = store_for(&temp, "sess-1482-marker");
    let compressed = run_kev_gate(
        &ws,
        &store,
        "http://127.0.0.1:9",
        "sess-1482-marker",
        raw,
        100,
    );
    assert!(
        compressed.len() <= FAIL_OPEN_CAP,
        "fail-open cap exceeded: {}",
        compressed.len()
    );
    assert!(
        !compressed.contains(secret),
        "fail-open leaked the registered secret:\n{compressed}"
    );
    for k in 4..secret.len() {
        assert!(
            !compressed.contains(&secret[..k]),
            "fail-open leaked a head fragment of the secret:\n{compressed}"
        );
    }
    assert_eq!(
        compressed.matches("[hidd").count(),
        compressed.matches("[hidden]").count(),
        "the fail-open head cut landed inside the workspace marker:\n{compressed}"
    );
    assert_eq!(
        compressed.matches("idden]").count(),
        compressed.matches("[hidden]").count(),
        "the fail-open head cut landed inside the workspace marker:\n{compressed}"
    );
}

fn scenario_score_spans_scrubbed() {
    reset_scopes_for_tests();
    let _reset = ScopeReset;
    let temp = tempfile::tempdir().unwrap();
    let ws = workspace_in(&temp);
    let mock = MockKev::spawn();
    let secret = "ISSUE1482_SPANS_SECRET_0123456789_ABCDEFGH";
    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential("ISSUE1482_SPANS_KEY", secret)
        .expect("register secret");
    let marker = catalog.marker().to_string();
    assert_eq!(marker, "<redacted>");
    install_scope(catalog, Some(&ws), None);

    let mut lines = Vec::with_capacity(200);
    for index in 1..=200 {
        if matches!(index, 1 | 100 | 200) {
            lines.push(format!("line {index:03} {secret} {}", "s".repeat(200)));
        } else {
            lines.push(format!("line {index:03} {}", "s".repeat(300)));
        }
    }
    let formatted = format!("{}{}\nstderr:\n", header(), lines.join("\n"));
    assert!(formatted.len() > 60_000);
    assert!(formatted.len() < KEV_LIMIT);

    let store = store_for(&temp, "sess-1482-spans");
    let cfg = KevConfig {
        enabled: true,
        base_url: mock.base_url.clone(),
        session_id: "sess-1482-spans".to_string(),
        budget_tokens: 1200,
        bypass_tokens: 200,
        timeout_ms: 2_000,
        blob_root: ws.join("blobs"),
    };
    let mut gate = KevGate::with_config(cfg, "Fix bug", &ws);
    assert!(gate.is_enabled());
    gate.set_spill_handle(store.handle());
    let compressed = gate.after_tool_result(
        "Read",
        &json!({"path": "src/big.txt"}),
        formatted,
        false,
        None,
        &ws,
        None,
    );

    let bodies = mock.score_spans_bodies();
    assert!(
        !bodies.is_empty(),
        "Kev must receive score_spans for a chunked output"
    );
    for body in &bodies {
        assert!(
            !body.contains(secret),
            "score_spans request carried the raw secret"
        );
        assert!(
            body.contains(&marker),
            "score_spans request must carry the scrubbed marker"
        );
        for k in 4..secret.len() {
            assert!(
                !body.contains(&secret[..k]),
                "score_spans request carried a head fragment of the secret"
            );
            assert!(
                !body.contains(&secret[secret.len() - k..]),
                "score_spans request carried a tail fragment of the secret"
            );
        }
    }
    assert!(!compressed.contains(secret));
    let blob_path = blob_path_from_guidance(&compressed);
    assert!(blob_path.is_file(), "{}", blob_path.display());
    let saved = fs::read_to_string(&blob_path).unwrap();
    assert!(!saved.contains(secret));
    assert!(saved.contains(&marker));
}

fn scenario_multiline_unchanged() {
    set_cli_kev_enabled(true);
    let temp = tempfile::tempdir().unwrap();
    let ws = workspace_in(&temp);
    let mock = MockKev::spawn();
    let mut payload = String::new();
    for index in 1..=90 {
        payload.push_str(&format!("line-{index:03} {}\n", "x".repeat(1_590)));
    }
    assert!(payload.len() > KEV_LIMIT);
    fs::write(ws.join("payload.txt"), &payload).unwrap();
    let store = store_for(&temp, "sess-1482-multiline");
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
    let (head, marker, tail) = split_excerpt(&outcome.stdout);
    assert!(
        marker.starts_with(&format!("[commandagent: {HEADING}: omitted lines ")),
        "{marker}"
    );
    assert!(
        head.len() + tail.len() <= KEV_LIMIT,
        "kept {} bytes over {KEV_LIMIT}",
        head.len() + tail.len()
    );
    let formatted = format_outcome(&outcome);
    let compressed = run_kev_gate(
        &ws,
        &store,
        &mock.base_url,
        "sess-1482-multiline",
        formatted.clone(),
        2_000,
    );
    assert!(
        compressed.contains("CommandKev omitted lines"),
        "multiline output must still get a blob pointer:\n{compressed}"
    );
    let blob_path = blob_path_from_guidance(&compressed);
    assert!(blob_path.is_file(), "{}", blob_path.display());
    assert_eq!(fs::read_to_string(&blob_path).unwrap(), formatted);
}

fn scenario_within_limit_unchanged() {
    set_cli_kev_enabled(true);
    let temp = tempfile::tempdir().unwrap();
    let ws = workspace_in(&temp);
    let mock = MockKev::spawn();
    let short = "short line stays verbatim\nsecond line\n".to_string();
    fs::write(ws.join("payload.txt"), &short).unwrap();
    let store = store_for(&temp, "sess-1482-short");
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
    assert_eq!(outcome.stdout, short);
    let formatted = format_outcome(&outcome);
    let compressed = run_kev_gate(
        &ws,
        &store,
        &mock.base_url,
        "sess-1482-short",
        formatted.clone(),
        2_000,
    );
    assert_eq!(compressed, formatted);

    let long_under_limit = format!("UNDER_HEAD_{}_UNDER_TAIL_", "u".repeat(40_000));
    assert!(long_under_limit.len() < KEV_LIMIT);
    fs::write(ws.join("payload.txt"), &long_under_limit).unwrap();
    let store = store_for(&temp, "sess-1482-under-limit");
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
    assert_eq!(outcome.stdout, long_under_limit);
    assert!(!outcome.stdout.contains("[commandagent:"));
    let formatted = format_outcome(&outcome);
    let compressed = run_kev_gate(
        &ws,
        &store,
        &mock.base_url,
        "sess-1482-under-limit",
        formatted,
        2_000,
    );
    assert!(compressed.len() <= FAIL_OPEN_CAP);
    assert!(compressed.contains("UNDER_HEAD_"), "{compressed}");
    assert!(compressed.contains("UNDER_TAIL_"), "{compressed}");
}

fn scenario_kev_off() {
    let temp = tempfile::tempdir().unwrap();
    let ws = workspace_in(&temp);
    let payload = single_line("OFF");
    assert!(payload.len() > KEV_LIMIT);
    fs::write(ws.join("payload.txt"), &payload).unwrap();
    let outcome = run_structured("cat payload.txt", &ws, false, RUN_TIMEOUT, || false)
        .expect("structured bash outcome");
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    assert_eq!(
        outcome.stdout,
        head_tail_excerpt(&payload, 24_000, 8_000, HEADING)
    );
    let (head, _, tail) = split_excerpt(&outcome.stdout);
    let head_len = head.strip_suffix('\n').unwrap_or(head).len();
    assert!(head_len <= 8_000 && tail.len() <= 16_000);
    assert!(!head.is_empty() && !tail.is_empty());

    let formatted = format_outcome(&outcome);
    let cfg = KevConfig {
        enabled: false,
        base_url: "http://127.0.0.1:9".to_string(),
        session_id: "sess-1482-off".to_string(),
        budget_tokens: 1200,
        bypass_tokens: 200,
        timeout_ms: 100,
        blob_root: temp.path().join("blobs"),
    };
    let mut gate = KevGate::with_config(cfg, "Fix bug", &ws);
    assert!(!gate.is_enabled());
    let output = gate.after_tool_result(
        "Bash",
        &json!({"command": "cat payload.txt"}),
        formatted.clone(),
        false,
        None,
        &ws,
        None,
    );
    assert_eq!(output, formatted);
}
