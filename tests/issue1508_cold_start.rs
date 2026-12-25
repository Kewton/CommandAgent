//! Issue #1508: bounded cold-start wait and retry handling for on-demand
//! inference backends. Uses a local fake HTTP server only.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use clap::Parser;
use commandagent::cli::Cli;
use commandagent::config::{Config, DEFAULT_MODEL, cold_start};
use commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui;
use commandagent::planner::generate_step_plan;
use commandagent::provider_call::{
    ProviderCallOutcome, ProviderCallScope, ProviderChatRequest, chat_with_cancel,
};
use commandagent::providers::client_from_config;
use commandagent::state::{ConversationMessage, SessionSnapshot};
use commandagent::tui::NOOP_UI;
use serde_json::Value;

#[derive(Clone)]
struct MockReply {
    status: &'static str,
    headers: Vec<(&'static str, String)>,
    body: String,
}

impl MockReply {
    fn new(status: &'static str, body: impl Into<String>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.into(),
        }
    }

    fn retry_after(mut self, secs: u64) -> Self {
        self.headers.push(("Retry-After", secs.to_string()));
        self
    }

    fn s503() -> Self {
        Self::new("503 Service Unavailable", r#"{"error":"warming"}"#)
    }

    fn ok_chat() -> Self {
        Self::new(
            "200 OK",
            r#"{"id":"chatcmpl-1","model":"served","choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":2,"completion_tokens":1}}"#,
        )
    }
}

struct MockServer {
    port: u16,
    stop: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<String>>>,
    handle: Option<JoinHandle<()>>,
}

impl MockServer {
    fn start_responder<F>(responder: F) -> Self
    where
        F: Fn(&str) -> MockReply + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
        let port = listener.local_addr().expect("mock address").port();
        listener.set_nonblocking(true).expect("nonblocking mock");
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop_thread = stop.clone();
        let requests_thread = requests.clone();
        let handle = std::thread::spawn(move || {
            while !stop_thread.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream
                            .set_nonblocking(false)
                            .expect("mock stream blocking mode");
                        let request = read_request(&mut stream);
                        requests_thread
                            .lock()
                            .expect("requests lock")
                            .push(request.clone());
                        let reply = responder(&request);
                        let mut response = format!(
                            "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                            reply.status,
                            reply.body.len()
                        );
                        for (name, value) in &reply.headers {
                            response.push_str(&format!("{name}: {value}\r\n"));
                        }
                        response.push_str("\r\n");
                        response.push_str(&reply.body);
                        stream
                            .write_all(response.as_bytes())
                            .expect("mock response write");
                        stream.flush().expect("mock response flush");
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(error) => panic!("mock accept failed: {error}"),
                }
            }
        });
        Self {
            port,
            stop,
            requests,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().expect("requests lock").clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take()
            && handle.join().is_err()
            && !std::thread::panicking()
        {
            panic!("mock server thread panicked");
        }
    }
}

fn read_request(stream: &mut std::net::TcpStream) -> String {
    stream
        .set_nonblocking(false)
        .expect("mock stream blocking mode");
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 8192];
    let header_end = loop {
        if let Some(position) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break position + 4;
        }
        match stream.read(&mut buffer) {
            Ok(0) => panic!(
                "mock received EOF before request headers: {:?}",
                String::from_utf8_lossy(&bytes)
            ),
            Ok(read) => bytes.extend_from_slice(&buffer[..read]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => panic!("mock request header read failed: {error}"),
        }
    };
    let headers = String::from_utf8_lossy(&bytes[..header_end]).to_string();
    let content_length = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())?
        })
        .unwrap_or(0);
    let total = header_end + content_length;
    while bytes.len() < total {
        match stream.read(&mut buffer) {
            Ok(0) => panic!(
                "mock received EOF before complete request body: expected {total} bytes, got {}",
                bytes.len()
            ),
            Ok(read) => bytes.extend_from_slice(&buffer[..read]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => panic!("mock request body read failed: {error}"),
        }
    }
    String::from_utf8_lossy(&bytes).to_string()
}

fn models_body(model: &str) -> String {
    serde_json::json!({ "object": "list", "data": [{ "id": model }] }).to_string()
}

fn write_preset(dir: &Path, body: &str) {
    std::fs::create_dir_all(dir.join(".commandagent")).unwrap();
    std::fs::write(dir.join(".commandagent/config.toml"), body).unwrap();
}

fn config_from(dir: &Path, extra: &[&str]) -> anyhow::Result<Config> {
    let cwd = dir.to_string_lossy().to_string();
    let state = dir.join("state").to_string_lossy().to_string();
    std::fs::create_dir_all(dir.join("state")).unwrap();
    let mut args = vec![
        "commandagent".to_string(),
        "--cwd".to_string(),
        cwd,
        "--state-dir".to_string(),
        state,
    ];
    args.extend(extra.iter().map(|arg| arg.to_string()));
    Config::from_cli(Cli::parse_from(args))
}

fn openai_compatible_preset(base_url: &str, extra: &str) -> String {
    format!(
        "default_preset = \"ci\"\n\n[preset.ci]\nprovider = \"openai-compatible\"\nbase_url = \"{base_url}\"\nmodel = \"test-model\"\n{extra}"
    )
}

fn commandinfer_preset(base_url: &str, extra: &str) -> String {
    format!(
        "default_preset = \"ci\"\n\n[preset.ci]\nprovider = \"commandinfer\"\nbase_url = \"{base_url}\"\n{extra}"
    )
}

fn config_with_events(dir: &Path, extra: &[&str]) -> (Config, std::path::PathBuf) {
    let mut config = config_from(dir, extra).expect("config resolves");
    let events = dir.join("events.jsonl");
    config.eval_events_path = Some(events.clone());
    (config, events)
}

fn run_chat_outcome(config: &Config, is_cancelled: impl Fn() -> bool) -> ProviderCallOutcome {
    let mut client = client_from_config(config, false).expect("client");
    let messages = vec![ConversationMessage::user("hello")];
    chat_with_cancel(
        client.as_mut(),
        config,
        ProviderChatRequest {
            scope: ProviderCallScope::Executor,
            model: &config.model,
            messages: &messages,
            tools: &[],
            native_tools_enabled: false,
        },
        is_cancelled,
    )
}

fn events(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect()
}

fn named<'a>(events: &'a [Value], name: &str) -> Vec<&'a Value> {
    events
        .iter()
        .filter(|event| event["event"] == name)
        .collect()
}

fn assert_events_scrubbed(raw: &str, base_url: &str) {
    assert!(!raw.contains(base_url), "events leaked base_url: {raw}");
    assert!(!raw.contains("127.0.0.1"), "events leaked host: {raw}");
    assert!(!raw.contains("http://"), "events leaked URL: {raw}");
    assert!(!raw.contains("Bearer"), "events leaked bearer: {raw}");
}

#[test]
fn preset_key_parses_and_validates_without_a_cli_flag() {
    let server = MockServer::start_responder(|_| MockReply::new("404 Not Found", "{}"));
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &openai_compatible_preset(&server.base_url(), "cold_start_timeout_secs = 3\n"),
    );
    let (config, _) = config_with_events(dir.path(), &[]);
    let resolved = &config.field_sources.cold_start;
    assert!(resolved.enabled());
    assert_eq!(resolved.timeout_secs(), 3);
    assert_eq!(resolved.source(), "preset:ci");

    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &openai_compatible_preset(&server.base_url(), "cold_start_timeout_secs = 3\n"),
    );
    let (disabled, _) = config_with_events(dir.path(), &["--chat-retries", "0"]);
    assert!(!disabled.field_sources.cold_start.enabled());
    assert_eq!(disabled.chat_retries, 0);

    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &openai_compatible_preset(&server.base_url(), "cold_start_timeout_secs = 0\n"),
    );
    let error = format!("{:#}", config_from(dir.path(), &[]).unwrap_err());
    assert!(error.contains("cold_start_timeout_secs"), "{error}");
    assert!(error.contains("positive integer"), "{error}");
}

#[test]
fn preset_key_is_inherited_from_an_extended_preset() {
    let server = MockServer::start_responder(|_| MockReply::new("404 Not Found", "{}"));
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &format!(
            "default_preset = \"child\"\n\n[preset.base]\nprovider = \"openai-compatible\"\nbase_url = \"{}\"\nmodel = \"test-model\"\ncold_start_timeout_secs = 4\n\n[preset.child]\nextends = \"base\"\n",
            server.base_url()
        ),
    );
    let (config, _) = config_with_events(dir.path(), &[]);
    let resolved = &config.field_sources.cold_start;
    assert!(resolved.enabled());
    assert_eq!(resolved.timeout_secs(), 4);
    assert_eq!(resolved.source(), "preset:base");
}

#[test]
fn commandinfer_auto_enables_cold_start_without_the_preset_key() {
    let models = models_body("ci-served");
    let server = MockServer::start_responder(move |request| {
        if request.starts_with("GET /v1/models ") {
            MockReply::new("200 OK", models.clone())
        } else {
            MockReply::new("404 Not Found", "{}")
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_preset(dir.path(), &commandinfer_preset(&server.base_url(), ""));
    let (config, _) = config_with_events(dir.path(), &[]);
    let resolved = &config.field_sources.cold_start;
    assert!(resolved.enabled());
    assert_eq!(resolved.timeout_secs(), 120);
    assert_eq!(resolved.source(), "default:commandinfer");
    assert_eq!(config.model, "ci-served");

    let dir = tempfile::tempdir().unwrap();
    write_preset(dir.path(), &commandinfer_preset(&server.base_url(), ""));
    let (disabled, _) = config_with_events(dir.path(), &["--chat-retries", "0"]);
    assert!(!disabled.field_sources.cold_start.enabled());
}

#[test]
fn waits_on_503_with_retry_after_then_completes() {
    let calls = Arc::new(Mutex::new(0usize));
    let calls_responder = calls.clone();
    let server = MockServer::start_responder(move |request| {
        if !request.starts_with("POST /v1/chat/completions ") {
            return MockReply::new("404 Not Found", "{}");
        }
        let mut count = calls_responder.lock().unwrap();
        *count += 1;
        if *count == 1 {
            MockReply::s503().retry_after(1)
        } else {
            MockReply::ok_chat()
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &openai_compatible_preset(&server.base_url(), "cold_start_timeout_secs = 5\n"),
    );
    let (config, events_path) = config_with_events(dir.path(), &[]);
    let started = Instant::now();
    let outcome = run_chat_outcome(&config, || false);
    let elapsed = started.elapsed();
    let reply = outcome.result.expect("turn completes after cold start");
    assert_eq!(reply.content, "ok");
    assert_eq!(server.requests().len(), 2);
    assert!(elapsed >= Duration::from_millis(800), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(4), "{elapsed:?}");

    let all = events(&events_path);
    let waits = named(&all, "provider_cold_start_wait");
    assert_eq!(waits.len(), 1, "{all:?}");
    assert_eq!(waits[0]["status"], 503);
    assert_eq!(waits[0]["ceiling_secs"], 5);
    assert_eq!(waits[0]["attempt"], 1);
    assert_eq!(waits[0]["waited_secs"], 1);
    assert!(named(&all, "provider_cold_start_exhausted").is_empty());
    let raw = std::fs::read_to_string(&events_path).unwrap();
    assert_events_scrubbed(&raw, &server.base_url());
}

#[test]
fn waits_on_503_without_retry_after_then_completes() {
    let calls = Arc::new(Mutex::new(0usize));
    let calls_responder = calls.clone();
    let server = MockServer::start_responder(move |request| {
        if !request.starts_with("POST /v1/chat/completions ") {
            return MockReply::new("404 Not Found", "{}");
        }
        let mut count = calls_responder.lock().unwrap();
        *count += 1;
        if *count == 1 {
            MockReply::s503()
        } else {
            MockReply::ok_chat()
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &openai_compatible_preset(&server.base_url(), "cold_start_timeout_secs = 5\n"),
    );
    let (config, events_path) = config_with_events(dir.path(), &[]);
    let started = Instant::now();
    let outcome = run_chat_outcome(&config, || false);
    let elapsed = started.elapsed();
    assert_eq!(outcome.result.expect("turn completes").content, "ok");
    assert_eq!(server.requests().len(), 2);
    assert!(elapsed >= Duration::from_millis(800), "{elapsed:?}");
    let all = events(&events_path);
    let waits = named(&all, "provider_cold_start_wait");
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0]["attempt"], 1);
    assert_events_scrubbed(
        &std::fs::read_to_string(&events_path).unwrap(),
        &server.base_url(),
    );
}

fn run_both_503_case(with_retry_after: bool, extra_wait: Option<u64>) {
    let models_calls = Arc::new(Mutex::new(0usize));
    let chat_calls = Arc::new(Mutex::new(0usize));
    let models_calls_responder = models_calls.clone();
    let chat_calls_responder = chat_calls.clone();
    let models = models_body("ci-served");
    let server = MockServer::start_responder(move |request| {
        if request.starts_with("GET /v1/models ") {
            let mut count = models_calls_responder.lock().unwrap();
            *count += 1;
            match *count {
                1 => MockReply::s503(),
                2 if with_retry_after => {
                    let reply = MockReply::s503();
                    if let Some(secs) = extra_wait {
                        reply.retry_after(secs)
                    } else {
                        reply
                    }
                }
                2 => MockReply::s503(),
                _ => MockReply::new("200 OK", models.clone()),
            }
        } else if request.starts_with("POST /v1/chat/completions ") {
            let mut count = chat_calls_responder.lock().unwrap();
            *count += 1;
            if *count == 1 {
                let reply = MockReply::s503();
                if with_retry_after {
                    reply.retry_after(extra_wait.unwrap_or(1))
                } else {
                    reply
                }
            } else {
                MockReply::ok_chat()
            }
        } else {
            MockReply::new("404 Not Found", "{}")
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &commandinfer_preset(&server.base_url(), "cold_start_timeout_secs = 6\n"),
    );
    let (config, events_path) = config_with_events(dir.path(), &[]);
    assert_eq!(config.model, DEFAULT_MODEL);
    assert_eq!(config.field_sources.model, "default");
    let started = Instant::now();
    let outcome = run_chat_outcome(&config, || false);
    let elapsed = started.elapsed();
    if let Err(error) = outcome.result {
        panic!("turn failed: {error:#}\nrequests: {:?}", server.requests());
    }
    assert!(elapsed < Duration::from_secs(8), "{elapsed:?}");
    let requests = server.requests();
    let models_requests = requests
        .iter()
        .filter(|request| request.starts_with("GET /v1/models "))
        .count();
    assert_eq!(models_requests, 3, "{requests:?}");
    let chat_requests: Vec<&String> = requests
        .iter()
        .filter(|request| request.starts_with("POST /v1/chat/completions "))
        .collect();
    assert_eq!(chat_requests.len(), 2, "{requests:?}");
    let body = chat_requests[0]
        .split_once("\r\n\r\n")
        .expect("request body")
        .1;
    let json: Value = serde_json::from_str(body).expect("request json");
    assert_eq!(json["model"], "ci-served");
    let all = events(&events_path);
    let waits = named(&all, "provider_cold_start_wait");
    assert_eq!(waits.len(), 2, "{all:?}");
    assert!(named(&all, "provider_cold_start_exhausted").is_empty());
    assert_events_scrubbed(
        &std::fs::read_to_string(&events_path).unwrap(),
        &server.base_url(),
    );
}

#[test]
fn both_models_and_chat_503_with_retry_after_then_200() {
    run_both_503_case(true, Some(1));
}

#[test]
fn both_models_and_chat_503_without_retry_after_then_200() {
    run_both_503_case(false, None);
}

#[test]
fn explicit_model_is_not_renegotiated() {
    let models_calls = Arc::new(Mutex::new(0usize));
    let models_calls_responder = models_calls.clone();
    let models = models_body("other-model");
    let server = MockServer::start_responder(move |request| {
        if request.starts_with("GET /v1/models ") {
            let mut count = models_calls_responder.lock().unwrap();
            *count += 1;
            if *count == 1 {
                MockReply::s503()
            } else {
                MockReply::new("200 OK", models.clone())
            }
        } else if request.starts_with("POST /v1/chat/completions ") {
            let body = request
                .split_once("\r\n\r\n")
                .map(|(_, body)| body)
                .unwrap_or("");
            let json: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            if json["model"] == "explicit-model" {
                MockReply::ok_chat()
            } else {
                MockReply::new("404 Not Found", r#"{"error":"model not found"}"#)
            }
        } else {
            MockReply::new("404 Not Found", "{}")
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &commandinfer_preset(
            &server.base_url(),
            "model = \"explicit-model\"\ncold_start_timeout_secs = 5\n",
        ),
    );
    let (config, _) = config_with_events(dir.path(), &[]);
    assert_eq!(config.model, "explicit-model");
    assert_eq!(config.field_sources.model, "preset:ci");
    let outcome = run_chat_outcome(&config, || false);
    assert_eq!(outcome.result.expect("explicit model works").content, "ok");
    let requests = server.requests();
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.starts_with("GET /v1/models "))
            .count(),
        1,
        "{requests:?}"
    );
    let chat = requests
        .iter()
        .find(|request| request.starts_with("POST /v1/chat/completions "))
        .expect("chat request");
    let body = chat.split_once("\r\n\r\n").expect("request body").1;
    let json: Value = serde_json::from_str(body).expect("request json");
    assert_eq!(json["model"], "explicit-model");
}

#[test]
fn exceeds_cold_start_budget_with_typed_event() {
    let server = MockServer::start_responder(|request| {
        if request.starts_with("POST /v1/chat/completions ") {
            MockReply::s503().retry_after(10)
        } else {
            MockReply::new("404 Not Found", "{}")
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &openai_compatible_preset(&server.base_url(), "cold_start_timeout_secs = 1\n"),
    );
    let (config, events_path) = config_with_events(dir.path(), &[]);
    let started = Instant::now();
    let outcome = run_chat_outcome(&config, || false);
    let elapsed = started.elapsed();
    let err = outcome.result.unwrap_err();
    let outer = err.to_string();
    assert!(
        outer.contains("stopped by the cold-start ceiling"),
        "{outer}"
    );
    assert!(!outer.to_ascii_lowercase().contains("timeout"), "{outer}");
    assert!(!outer.to_ascii_lowercase().contains("timed out"), "{outer}");
    assert!(!outer.contains("request failed:"), "{outer}");
    assert!(!outer.to_ascii_lowercase().contains("parse"), "{outer}");
    let error = format!("{err:#}");
    assert!(error.contains("cold_start_timeout_secs"), "{error}");
    assert!(error.contains("raise cold_start_timeout_secs"), "{error}");
    assert!(!error.contains("stage wall-clock deadline"), "{error}");
    assert!(!error.contains("chat_timeout_secs call limit"), "{error}");
    assert!(error.contains("HTTP 503"), "{error}");
    assert!(error.contains("Hint:"), "{error}");
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
    assert_eq!(server.requests().len(), 2);
    let all = events(&events_path);
    let exhausted = named(&all, "provider_cold_start_exhausted");
    assert_eq!(exhausted.len(), 1, "{all:?}");
    assert_eq!(exhausted[0]["status"], 503);
    assert_eq!(exhausted[0]["ceiling_secs"], 1);
    assert!(exhausted[0]["waited_secs"].as_u64().unwrap() >= 1);
    assert!(exhausted[0]["attempt"].as_u64().unwrap() >= 2);
    assert_events_scrubbed(
        &std::fs::read_to_string(&events_path).unwrap(),
        &server.base_url(),
    );
}

#[test]
fn permanent_4xx_fails_promptly_without_retry_and_records_typed_event() {
    for (status, expected_status) in [
        ("401 Unauthorized", 401_u64),
        ("400 Bad Request", 400),
        ("404 Not Found", 404),
    ] {
        let server = MockServer::start_responder(move |request| {
            if request.starts_with("POST /v1/chat/completions ") {
                MockReply::new(status, r#"{"error":"permanent"}"#)
            } else {
                MockReply::new("404 Not Found", "{}")
            }
        });
        let dir = tempfile::tempdir().unwrap();
        write_preset(
            dir.path(),
            &openai_compatible_preset(&server.base_url(), "cold_start_timeout_secs = 5\n"),
        );
        let (config, events_path) = config_with_events(dir.path(), &[]);
        let started = Instant::now();
        let outcome = run_chat_outcome(&config, || false);
        let elapsed = started.elapsed();
        let error = format!("{:#}", outcome.result.unwrap_err());
        assert!(error.contains(&expected_status.to_string()), "{error}");
        assert!(error.contains("Hint:"), "{error}");
        assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
        assert_eq!(
            server
                .requests()
                .iter()
                .filter(|request| request.starts_with("POST /v1/chat/completions "))
                .count(),
            1,
            "permanent status {status} must not retry"
        );
        let all = events(&events_path);
        let permanent = named(&all, "provider_cold_start_permanent_failure");
        assert_eq!(permanent.len(), 1, "{all:?}");
        assert_eq!(permanent[0]["status"], expected_status);
        assert_eq!(permanent[0]["attempt"], 1);
        assert_eq!(permanent[0]["ceiling_secs"], 5);
        assert_eq!(permanent[0]["waited_secs"], 0);
        assert!(named(&all, "provider_cold_start_wait").is_empty());
        assert_events_scrubbed(
            &std::fs::read_to_string(&events_path).unwrap(),
            &server.base_url(),
        );
    }
}

#[test]
fn permanent_failure_after_cold_start_wait_reports_waited_seconds() {
    let calls = Arc::new(Mutex::new(0usize));
    let calls_responder = calls.clone();
    let server = MockServer::start_responder(move |request| {
        if !request.starts_with("POST /v1/chat/completions ") {
            return MockReply::new("404 Not Found", "{}");
        }
        let mut count = calls_responder.lock().unwrap();
        *count += 1;
        if *count == 1 {
            MockReply::s503().retry_after(1)
        } else {
            MockReply::new("404 Not Found", r#"{"error":"model not found"}"#)
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &openai_compatible_preset(&server.base_url(), "cold_start_timeout_secs = 5\n"),
    );
    let (config, events_path) = config_with_events(dir.path(), &[]);
    let started = Instant::now();
    let outcome = run_chat_outcome(&config, || false);
    let elapsed = started.elapsed();
    let error = format!("{:#}", outcome.result.unwrap_err());
    assert!(error.contains("404"), "{error}");
    assert!(elapsed >= Duration::from_secs(1), "{elapsed:?}");
    let all = events(&events_path);
    let permanent = named(&all, "provider_cold_start_permanent_failure");
    assert_eq!(permanent.len(), 1, "{all:?}");
    assert_eq!(permanent[0]["status"], 404);
    assert!(permanent[0]["waited_secs"].as_u64().unwrap() >= 1);
    assert_events_scrubbed(
        &std::fs::read_to_string(&events_path).unwrap(),
        &server.base_url(),
    );
}

#[test]
fn chat_retries_zero_disables_cold_start_wait() {
    let server = MockServer::start_responder(|request| {
        if request.starts_with("POST /v1/chat/completions ") {
            MockReply::s503().retry_after(1)
        } else {
            MockReply::new("404 Not Found", "{}")
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &openai_compatible_preset(&server.base_url(), "cold_start_timeout_secs = 5\n"),
    );
    let (config, events_path) = config_with_events(dir.path(), &["--chat-retries", "0"]);
    assert!(!config.field_sources.cold_start.enabled());
    let started = Instant::now();
    let outcome = run_chat_outcome(&config, || false);
    let elapsed = started.elapsed();
    assert!(outcome.result.is_err());
    assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
    assert_eq!(server.requests().len(), 1);
    let all = events(&events_path);
    assert!(
        named(&all, "provider_cold_start_wait").is_empty(),
        "{all:?}"
    );
    assert!(
        named(&all, "provider_cold_start_exhausted").is_empty(),
        "{all:?}"
    );
}

#[test]
fn connection_refused_is_warming_only_in_cold_start_mode() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("pick closed port");
    let port = listener.local_addr().expect("local address").port();
    drop(listener);
    let base_url = format!("http://127.0.0.1:{port}");

    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &openai_compatible_preset(&base_url, "cold_start_timeout_secs = 1\n"),
    );
    let (config, events_path) = config_with_events(dir.path(), &[]);
    assert!(config.field_sources.cold_start.enabled());
    let started = Instant::now();
    let outcome = run_chat_outcome(&config, || false);
    let elapsed = started.elapsed();
    let error = format!("{:#}", outcome.result.unwrap_err());
    assert!(error.contains("cold_start_timeout_secs"), "{error}");
    assert!(error.contains("refused"), "{error}");
    assert!(elapsed >= Duration::from_millis(800), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
    let all = events(&events_path);
    let waits = named(&all, "provider_cold_start_wait");
    assert_eq!(waits.len(), 1, "{all:?}");
    assert_eq!(waits[0]["status"], 0);
    assert_eq!(waits[0]["ceiling_secs"], 1);
    let exhausted = named(&all, "provider_cold_start_exhausted");
    assert_eq!(exhausted.len(), 1, "{all:?}");
    assert_eq!(exhausted[0]["status"], 0);
    assert_events_scrubbed(&std::fs::read_to_string(&events_path).unwrap(), &base_url);

    let dir = tempfile::tempdir().unwrap();
    write_preset(dir.path(), &openai_compatible_preset(&base_url, ""));
    let (config, events_path) = config_with_events(dir.path(), &[]);
    assert!(!config.field_sources.cold_start.enabled());
    let started = Instant::now();
    let outcome = run_chat_outcome(&config, || false);
    let elapsed = started.elapsed();
    let error = format!("{:#}", outcome.result.unwrap_err());
    assert!(!error.contains("cold_start_timeout_secs"), "{error}");
    assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
    let all = events(&events_path);
    assert!(
        named(&all, "provider_cold_start_wait").is_empty(),
        "{all:?}"
    );
    assert!(
        named(&all, "provider_cold_start_exhausted").is_empty(),
        "{all:?}"
    );
}

#[test]
fn ordinary_openai_compatible_keeps_existing_retry_behavior() {
    let server = MockServer::start_responder(|request| {
        if request.starts_with("POST /v1/chat/completions ") {
            MockReply::s503()
        } else {
            MockReply::new("404 Not Found", "{}")
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &openai_compatible_preset(&server.base_url(), ""),
    );
    let (config, events_path) = config_with_events(dir.path(), &[]);
    assert!(!config.field_sources.cold_start.enabled());
    let started = Instant::now();
    let outcome = run_chat_outcome(&config, || false);
    let elapsed = started.elapsed();
    assert!(outcome.result.is_err());
    assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
    assert_eq!(
        server.requests().len(),
        2,
        "chat-retries default is one retry"
    );
    let all = events(&events_path);
    assert_eq!(named(&all, "provider_retry").len(), 1, "{all:?}");
    assert!(
        named(&all, "provider_cold_start_wait").is_empty(),
        "{all:?}"
    );
    assert!(
        named(&all, "provider_cold_start_exhausted").is_empty(),
        "{all:?}"
    );
}

#[test]
fn cold_start_event_names_are_fixed_identifiers() {
    for name in [
        "provider_cold_start_wait",
        "provider_cold_start_exhausted",
        "provider_cold_start_permanent_failure",
    ] {
        assert!(
            commandagent::sensitive_data::is_fixed_identifier(name),
            "{name} must be a fixed identifier"
        );
    }
}

#[test]
fn cancellation_interrupts_cold_start_wait_promptly() {
    let server = MockServer::start_responder(|request| {
        if request.starts_with("POST /v1/chat/completions ") {
            MockReply::s503().retry_after(10)
        } else {
            MockReply::new("404 Not Found", "{}")
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &openai_compatible_preset(&server.base_url(), "cold_start_timeout_secs = 10\n"),
    );
    let (config, events_path) = config_with_events(dir.path(), &[]);
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancelled_check = cancelled.clone();
    let canceller = cancelled.clone();
    let thread = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        canceller.store(true, Ordering::SeqCst);
    });
    let started = Instant::now();
    let outcome = run_chat_outcome(&config, || cancelled_check.load(Ordering::SeqCst));
    let elapsed = started.elapsed();
    thread.join().unwrap();
    assert!(outcome.aborted_by_user, "expected abort outcome");
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
    assert_eq!(
        server.requests().len(),
        1,
        "no retry may leave after cancel"
    );
    let all = events(&events_path);
    assert!(named(&all, "provider_cold_start_wait").len() <= 1);
    assert!(named(&all, "provider_response").is_empty());
}

#[test]
fn exhausted_cold_start_is_not_retried_by_minimal_loop() {
    let server = MockServer::start_responder(|request| {
        if request.starts_with("POST /v1/chat/completions ") {
            MockReply::s503().retry_after(10)
        } else {
            MockReply::new("404 Not Found", "{}")
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &openai_compatible_preset(&server.base_url(), "cold_start_timeout_secs = 1\n"),
    );
    let (config, events_path) = config_with_events(dir.path(), &[]);
    let mut client = client_from_config(&config, false).expect("client");
    let mut session = SessionSnapshot::new();
    let started = Instant::now();
    let result = run_session_with_outcome_with_ui(
        client.as_mut(),
        &mut session,
        "hello",
        &[],
        &config,
        &NOOP_UI,
    );
    let elapsed = started.elapsed();
    let err = result.expect_err("exhausted cold start ends the loop");
    let outer = err.to_string();
    assert!(
        outer.contains("stopped by the cold-start ceiling"),
        "{outer}"
    );
    assert!(!outer.to_ascii_lowercase().contains("timeout"), "{outer}");
    assert!(!outer.to_ascii_lowercase().contains("timed out"), "{outer}");
    assert!(!outer.contains("request failed:"), "{outer}");
    assert!(!outer.to_ascii_lowercase().contains("parse"), "{outer}");
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
    let all = events(&events_path);
    assert_eq!(
        named(&all, "provider_cold_start_exhausted").len(),
        1,
        "{all:?}"
    );
    assert!(
        named(&all, "provider_transient_retry").is_empty(),
        "{all:?}"
    );
    assert!(
        named(&all, "provider_transient_retry_exhausted").is_empty(),
        "{all:?}"
    );
    let posts = server
        .requests()
        .iter()
        .filter(|request| request.starts_with("POST /v1/chat/completions "))
        .count();
    assert_eq!(posts, 2, "one cold-start sequence only: {all:?}");
}

#[test]
fn cold_start_remaining_wait_avoids_double_subtraction() {
    let (remaining, limit) = cold_start::wait_budget(
        Duration::from_secs(12),
        Duration::from_secs(18),
        Duration::from_millis(9_300),
        None,
        Instant::now(),
    );
    assert_eq!(remaining, Duration::from_millis(2_700));
    assert_eq!(limit, cold_start::WaitLimit::Ceiling);

    let calls = Arc::new(Mutex::new(0usize));
    let calls_responder = calls.clone();
    let server = MockServer::start_responder(move |request| {
        if !request.starts_with("POST /v1/chat/completions ") {
            return MockReply::new("404 Not Found", "{}");
        }
        let mut count = calls_responder.lock().unwrap();
        *count += 1;
        if *count <= 3 {
            MockReply::s503()
        } else {
            MockReply::ok_chat()
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &openai_compatible_preset(
            &server.base_url(),
            "cold_start_timeout_secs = 5\nchat_timeout_secs = 6\n",
        ),
    );
    let (config, events_path) = config_with_events(dir.path(), &[]);
    let started = Instant::now();
    let outcome = run_chat_outcome(&config, || false);
    let elapsed = started.elapsed();
    assert_eq!(
        outcome
            .result
            .expect("the third wait stays inside the ceiling")
            .content,
        "ok"
    );
    assert!(elapsed >= Duration::from_secs(2), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(7), "{elapsed:?}");
    let posts = server
        .requests()
        .iter()
        .filter(|request| request.starts_with("POST /v1/chat/completions "))
        .count();
    assert_eq!(posts, 4);
    let all = events(&events_path);
    assert_eq!(named(&all, "provider_cold_start_wait").len(), 3);
    assert!(named(&all, "provider_cold_start_exhausted").is_empty());
}

#[test]
fn slow_503_response_time_counts_toward_the_cold_start_ceiling() {
    let server = MockServer::start_responder(|request| {
        if request.starts_with("POST /v1/chat/completions ") {
            std::thread::sleep(Duration::from_millis(1_200));
            MockReply::s503().retry_after(10)
        } else {
            MockReply::new("404 Not Found", "{}")
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &openai_compatible_preset(&server.base_url(), "cold_start_timeout_secs = 1\n"),
    );
    let (config, events_path) = config_with_events(dir.path(), &[]);
    let started = Instant::now();
    let outcome = run_chat_outcome(&config, || false);
    let elapsed = started.elapsed();
    let err = outcome.result.unwrap_err();
    let outer = err.to_string();
    assert!(!outer.to_ascii_lowercase().contains("timeout"), "{outer}");
    assert!(elapsed >= Duration::from_secs(1), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
    let all = events(&events_path);
    assert!(
        named(&all, "provider_cold_start_wait").is_empty(),
        "{all:?}"
    );
    let exhausted = named(&all, "provider_cold_start_exhausted");
    assert_eq!(exhausted.len(), 1, "{all:?}");
    assert!(exhausted[0]["waited_secs"].as_u64().unwrap() >= 1);
    let posts = server
        .requests()
        .iter()
        .filter(|request| request.starts_with("POST /v1/chat/completions "))
        .count();
    assert_eq!(posts, 1, "the ceiling expired during the first response");
    assert_events_scrubbed(
        &std::fs::read_to_string(&events_path).unwrap(),
        &server.base_url(),
    );
}

#[test]
fn slow_models_response_time_counts_toward_the_cold_start_ceiling() {
    let models_calls = Arc::new(Mutex::new(0usize));
    let models_calls_responder = models_calls.clone();
    let server = MockServer::start_responder(move |request| {
        if request.starts_with("GET /v1/models ") {
            let mut count = models_calls_responder.lock().unwrap();
            *count += 1;
            if *count == 1 {
                MockReply::s503()
            } else {
                std::thread::sleep(Duration::from_millis(1_200));
                MockReply::s503().retry_after(10)
            }
        } else if request.starts_with("POST /v1/chat/completions ") {
            MockReply::ok_chat()
        } else {
            MockReply::new("404 Not Found", "{}")
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &commandinfer_preset(&server.base_url(), "cold_start_timeout_secs = 1\n"),
    );
    let (config, events_path) = config_with_events(dir.path(), &[]);
    let started = Instant::now();
    let outcome = run_chat_outcome(&config, || false);
    let elapsed = started.elapsed();
    let err = outcome.result.unwrap_err();
    let outer = err.to_string();
    assert!(!outer.to_ascii_lowercase().contains("timeout"), "{outer}");
    assert!(elapsed >= Duration::from_secs(1), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
    let requests = server.requests();
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.starts_with("GET /v1/models "))
            .count(),
        2,
        "{requests:?}"
    );
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.starts_with("POST /v1/chat/completions "))
            .count(),
        0,
        "the re-read exhausted before any chat request"
    );
    let all = events(&events_path);
    assert_eq!(
        named(&all, "provider_cold_start_exhausted").len(),
        1,
        "{all:?}"
    );
    assert_events_scrubbed(
        &std::fs::read_to_string(&events_path).unwrap(),
        &server.base_url(),
    );
}

#[test]
fn unresolvable_host_fails_without_cold_start_wait() {
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &openai_compatible_preset(
            "http://issue1508.invalid:9",
            "cold_start_timeout_secs = 6\nchat_timeout_secs = 1\n",
        ),
    );
    let (config, events_path) = config_with_events(dir.path(), &[]);
    let started = Instant::now();
    let outcome = run_chat_outcome(&config, || false);
    let elapsed = started.elapsed();
    assert!(outcome.result.is_err());
    assert!(elapsed < Duration::from_secs(4), "{elapsed:?}");
    let all = events(&events_path);
    assert!(
        named(&all, "provider_cold_start_wait").is_empty(),
        "{all:?}"
    );
    assert!(
        named(&all, "provider_cold_start_exhausted").is_empty(),
        "{all:?}"
    );
}

#[test]
fn auto_cold_start_does_not_apply_to_non_commandinfer_roles() {
    let models = models_body("ci-served");
    let ci_server = MockServer::start_responder(move |request| {
        if request.starts_with("GET /v1/models ") {
            MockReply::new("200 OK", models.clone())
        } else {
            MockReply::new("404 Not Found", "{}")
        }
    });
    let lm_server = MockServer::start_responder(|request| {
        if request.starts_with("POST /v1/chat/completions ") {
            MockReply::s503()
        } else {
            MockReply::new("404 Not Found", "{}")
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &format!(
            "default_preset = \"mixed\"\n\n[preset.mixed]\nprovider = \"commandinfer\"\nbase_url = \"{}\"\nplanner_provider = \"lm-studio\"\nplanner_model = \"planner-model\"\n",
            ci_server.base_url()
        ),
    );
    let lm_url = lm_server.base_url();
    let (config, events_path) =
        config_with_events(dir.path(), &["--lm-studio-host", lm_url.as_str()]);
    assert!(config.field_sources.cold_start.enabled());
    assert_eq!(
        config.field_sources.cold_start.source(),
        "default:commandinfer"
    );
    let mut planner = client_from_config(&config, true).expect("planner client");
    let messages = vec![ConversationMessage::user("hello")];
    let started = Instant::now();
    let outcome = chat_with_cancel(
        planner.as_mut(),
        &config,
        ProviderChatRequest {
            scope: ProviderCallScope::PlannerStep,
            model: &config.planner_model,
            messages: &messages,
            tools: &[],
            native_tools_enabled: false,
        },
        || false,
    );
    let elapsed = started.elapsed();
    assert!(outcome.result.is_err());
    assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
    let posts = lm_server
        .requests()
        .iter()
        .filter(|request| request.starts_with("POST /v1/chat/completions "))
        .count();
    assert_eq!(posts, 2, "LM Studio keeps its ordinary retry behavior");
    let all = events(&events_path);
    assert!(
        named(&all, "provider_cold_start_wait").is_empty(),
        "{all:?}"
    );
    assert!(
        named(&all, "provider_cold_start_exhausted").is_empty(),
        "{all:?}"
    );
}

#[test]
fn stage_deadline_bounds_cold_start_wait_without_loop_retry() {
    let server = MockServer::start_responder(|request| {
        if request.starts_with("POST /v1/chat/completions ") {
            MockReply::s503().retry_after(10)
        } else {
            MockReply::new("404 Not Found", "{}")
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &openai_compatible_preset(&server.base_url(), "cold_start_timeout_secs = 120\n"),
    );
    let (config, events_path) =
        config_with_events(dir.path(), &["--step-wall-clock-cap-secs", "2"]);
    let mut client = client_from_config(&config, false).expect("client");
    let mut session = SessionSnapshot::new();
    let started = Instant::now();
    let result = run_session_with_outcome_with_ui(
        client.as_mut(),
        &mut session,
        "hello",
        &[],
        &config,
        &NOOP_UI,
    );
    let elapsed = started.elapsed();
    assert!(result.is_err());
    assert!(
        config.field_sources.cold_start.stage_deadline().is_none(),
        "the stage deadline must clear when the stage ends"
    );
    assert!(elapsed >= Duration::from_millis(1_500), "{elapsed:?}");
    assert!(
        elapsed < Duration::from_secs(4),
        "the 120s ceiling must not apply inside a 2s stage: {elapsed:?}"
    );
    let all = events(&events_path);
    assert_eq!(
        named(&all, "provider_cold_start_exhausted").len(),
        1,
        "{all:?}"
    );
    assert!(
        named(&all, "provider_transient_retry").is_empty(),
        "{all:?}"
    );
    let posts = server
        .requests()
        .iter()
        .filter(|request| request.starts_with("POST /v1/chat/completions "))
        .count();
    assert_eq!(posts, 2, "one cold-start sequence only: {all:?}");
}

#[test]
fn stage_deadline_guard_restores_nested_values_and_clears_on_panic() {
    let server = MockServer::start_responder(|_| MockReply::new("404 Not Found", "{}"));
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &openai_compatible_preset(&server.base_url(), "cold_start_timeout_secs = 5\n"),
    );
    let (config, _) = config_with_events(dir.path(), &[]);
    let resolved = config.field_sources.cold_start.clone();
    assert!(resolved.stage_deadline().is_none());
    assert!(
        resolved
            .enter_stage_deadline(Instant::now(), Duration::MAX)
            .is_none()
    );
    assert!(resolved.stage_deadline().is_none());
    assert!(
        resolved
            .enter_stage_deadline(Instant::now(), Duration::ZERO)
            .is_none()
    );
    assert!(resolved.stage_deadline().is_none());

    let outer = resolved
        .enter_stage_deadline(Instant::now(), Duration::from_secs(5))
        .expect("outer stage guard");
    let outer_deadline = resolved.stage_deadline().expect("outer deadline");
    let inner = resolved
        .enter_stage_deadline(Instant::now(), Duration::from_secs(1))
        .expect("inner stage guard");
    let inner_deadline = resolved.stage_deadline().expect("inner deadline");
    assert!(inner_deadline <= outer_deadline);
    drop(inner);
    assert_eq!(resolved.stage_deadline(), Some(outer_deadline));
    drop(outer);
    assert!(resolved.stage_deadline().is_none());

    let guard = resolved
        .enter_stage_deadline(Instant::now(), Duration::from_secs(5))
        .expect("panic guard");
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _guard = guard;
        panic!("unwind clears the stage deadline");
    }));
    assert!(outcome.is_err());
    assert!(resolved.stage_deadline().is_none());
}

#[test]
fn exhausted_error_names_stage_deadline_limit() {
    let server = MockServer::start_responder(|request| {
        if request.starts_with("POST /v1/chat/completions ") {
            MockReply::s503().retry_after(10)
        } else {
            MockReply::new("404 Not Found", "{}")
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &openai_compatible_preset(&server.base_url(), "cold_start_timeout_secs = 120\n"),
    );
    let (config, _) = config_with_events(dir.path(), &[]);
    let guard = config
        .field_sources
        .cold_start
        .enter_stage_deadline(Instant::now(), Duration::from_secs(1))
        .expect("stage guard");
    let started = Instant::now();
    let outcome = run_chat_outcome(&config, || false);
    let elapsed = started.elapsed();
    drop(guard);
    let err = outcome.result.unwrap_err();
    let outer = err.to_string();
    assert!(outer.contains("stopped by the stage limit"), "{outer}");
    assert!(!outer.to_ascii_lowercase().contains("timeout"), "{outer}");
    assert!(!outer.to_ascii_lowercase().contains("timed out"), "{outer}");
    assert!(!outer.contains("request failed:"), "{outer}");
    assert!(!outer.to_ascii_lowercase().contains("parse"), "{outer}");
    let error = format!("{err:#}");
    assert!(error.contains("stage wall-clock deadline"), "{error}");
    assert!(error.contains("remaining step/run time"), "{error}");
    assert!(!error.contains("raise cold_start_timeout_secs"), "{error}");
    assert!(!error.contains("chat_timeout_secs call limit"), "{error}");
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
}

#[test]
fn exhausted_error_names_call_timeout_limit() {
    let server = MockServer::start_responder(|request| {
        if request.starts_with("POST /v1/chat/completions ") {
            MockReply::s503().retry_after(10)
        } else {
            MockReply::new("404 Not Found", "{}")
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &openai_compatible_preset(
            &server.base_url(),
            "cold_start_timeout_secs = 120\nchat_timeout_secs = 1\n",
        ),
    );
    let (config, _) = config_with_events(dir.path(), &[]);
    let mut client = client_from_config(&config, false).expect("client");
    let messages = vec![ConversationMessage::user("hello")];
    let started = Instant::now();
    let err = client
        .chat(&config.model, &messages, &[], false)
        .expect_err("call timeout stops the wait");
    let elapsed = started.elapsed();
    let outer = err.to_string();
    assert!(outer.contains("stopped by the request limit"), "{outer}");
    assert!(!outer.to_ascii_lowercase().contains("timeout"), "{outer}");
    assert!(!outer.to_ascii_lowercase().contains("timed out"), "{outer}");
    assert!(!outer.contains("request failed:"), "{outer}");
    assert!(!outer.to_ascii_lowercase().contains("parse"), "{outer}");
    let error = format!("{err:#}");
    assert!(error.contains("chat_timeout_secs call limit"), "{error}");
    assert!(!error.contains("raise cold_start_timeout_secs"), "{error}");
    assert!(!error.contains("stage wall-clock deadline"), "{error}");
    assert!(elapsed < Duration::from_secs(4), "{elapsed:?}");
}

#[test]
fn is_exhausted_recognizes_wrapped_typed_error_only() {
    let direct = anyhow::Error::new(cold_start::ColdStartExhausted::new("outer", "inner"));
    assert!(cold_start::is_exhausted(&direct));
    let wrapped = direct.context("outer context");
    assert!(cold_start::is_exhausted(&wrapped));
    let twice = wrapped.context("second context");
    assert!(cold_start::is_exhausted(&twice));
    let other = anyhow::anyhow!("cold_start_timeout_secs ceiling reached");
    assert!(!cold_start::is_exhausted(&other));
    let other_wrapped = other.context("wrapped text error");
    assert!(!cold_start::is_exhausted(&other_wrapped));
}

#[test]
fn planner_does_not_retry_exhausted_cold_start() {
    let server = MockServer::start_responder(|request| {
        if request.starts_with("POST /v1/chat/completions ") {
            MockReply::s503().retry_after(10)
        } else {
            MockReply::new("404 Not Found", "{}")
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &openai_compatible_preset(&server.base_url(), "cold_start_timeout_secs = 1\n"),
    );
    let (config, events_path) = config_with_events(dir.path(), &[]);
    let mut planner = client_from_config(&config, true).expect("planner client");
    let started = Instant::now();
    let result = generate_step_plan(planner.as_mut(), "Write notes.txt.", &config);
    let elapsed = started.elapsed();
    assert!(result.is_err());
    let all = events(&events_path);
    assert_eq!(
        named(&all, "provider_cold_start_exhausted").len(),
        1,
        "{all:?}"
    );
    assert_eq!(
        named(&all, "provider_request").len(),
        1,
        "one planner request sequence only: {all:?}"
    );
    let posts = server
        .requests()
        .iter()
        .filter(|request| request.starts_with("POST /v1/chat/completions "))
        .count();
    assert_eq!(posts, 2, "one provider call sequence only: {all:?}");
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
}

#[test]
fn planner_keeps_two_attempts_for_plain_503_without_cold_start() {
    let server = MockServer::start_responder(|request| {
        if request.starts_with("POST /v1/chat/completions ") {
            MockReply::s503()
        } else {
            MockReply::new("404 Not Found", "{}")
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &openai_compatible_preset(&server.base_url(), ""),
    );
    let (config, events_path) = config_with_events(dir.path(), &[]);
    assert!(!config.field_sources.cold_start.enabled());
    let mut planner = client_from_config(&config, true).expect("planner client");
    let result = generate_step_plan(planner.as_mut(), "Write notes.txt.", &config);
    assert!(result.is_err());
    let all = events(&events_path);
    assert!(
        named(&all, "provider_cold_start_exhausted").is_empty(),
        "{all:?}"
    );
    assert_eq!(
        named(&all, "provider_request").len(),
        2,
        "the planner still makes its two attempts: {all:?}"
    );
}

#[test]
fn previous_stage_deadline_does_not_leak_into_next_call() {
    let calls = Arc::new(Mutex::new(0usize));
    let calls_responder = calls.clone();
    let server = MockServer::start_responder(move |request| {
        if !request.starts_with("POST /v1/chat/completions ") {
            return MockReply::new("404 Not Found", "{}");
        }
        let mut count = calls_responder.lock().unwrap();
        *count += 1;
        if *count == 1 {
            MockReply::s503().retry_after(1)
        } else {
            MockReply::ok_chat()
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &openai_compatible_preset(&server.base_url(), "cold_start_timeout_secs = 5\n"),
    );
    let (config, events_path) = config_with_events(dir.path(), &[]);
    let resolved = config.field_sources.cold_start.clone();
    let expired = resolved
        .enter_stage_deadline(Instant::now(), Duration::from_secs(1))
        .expect("expired stage guard");
    let past = Instant::now()
        .checked_sub(Duration::from_millis(100))
        .unwrap_or_else(Instant::now);
    expired.update(past);
    drop(expired);
    assert!(resolved.stage_deadline().is_none());
    let outcome = run_chat_outcome(&config, || false);
    assert_eq!(
        outcome.result.expect("the old deadline is gone").content,
        "ok"
    );
    let all = events(&events_path);
    assert_eq!(named(&all, "provider_cold_start_wait").len(), 1);
    assert!(named(&all, "provider_cold_start_exhausted").is_empty());
}
