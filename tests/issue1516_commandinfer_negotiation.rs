use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use clap::Parser;
use commandagent::cli::Cli;
use commandagent::config::commandinfer::{HostKind, Outcome, is_commandinfer, safe_context_budget};
use commandagent::config::{Config, DEFAULT_MODEL, Provider, ProviderRole};
use commandagent::doctor::{CheckStatus, diagnose_cli};
use commandagent::provider_call::{
    ProviderCallOverrides, ProviderCallScope, ProviderChatRequest,
    chat_with_cancel_and_response_limit_and_overrides,
};
use commandagent::providers::client_from_config;
use commandagent::state::ConversationMessage;

struct MockServer {
    port: u16,
    stop: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<String>>>,
    handle: Option<JoinHandle<()>>,
}

impl MockServer {
    fn start(status: &'static str, body: impl Into<String>) -> Self {
        let body = body.into();
        Self::start_responder(move |_| (status, body.clone()))
    }

    fn start_responder<F>(responder: F) -> Self
    where
        F: Fn(&str) -> (&'static str, String) + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
        Self::start_listener(listener, responder)
    }

    fn start_preferred_port<F>(port: u16, responder: F) -> Self
    where
        F: Fn(&str) -> (&'static str, String) + Send + 'static,
    {
        let listener = TcpListener::bind(("127.0.0.1", port))
            .or_else(|_| TcpListener::bind("127.0.0.1:0"))
            .expect("bind mock");
        Self::start_listener(listener, responder)
    }

    fn start_listener<F>(listener: TcpListener, responder: F) -> Self
    where
        F: Fn(&str) -> (&'static str, String) + Send + 'static,
    {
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
                        assert!(!request.is_empty(), "mock received an empty request");
                        requests_thread
                            .lock()
                            .expect("requests lock")
                            .push(request.clone());
                        let (status, body) = responder(&request);
                        let response = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(response.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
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

#[test]
fn mock_server_waits_for_a_delayed_request() {
    let models = models_body("delayed-model", None);
    let server = MockServer::start_responder(move |request| {
        if request.starts_with("GET /v1/models ") {
            ("200 OK", models.clone())
        } else {
            ("404 Not Found", "{}".to_string())
        }
    });
    let mut stream =
        std::net::TcpStream::connect(("127.0.0.1", server.port)).expect("connect to mock");
    std::thread::sleep(Duration::from_millis(200));
    stream
        .write_all(b"GET /v1/models HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .expect("write delayed request");
    stream.flush().expect("flush delayed request");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read mock response");
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert!(response.contains("delayed-model"), "{response}");
    assert!(!response.contains("404 Not Found"), "{response}");
}

fn stub_empty_local() -> MockServer {
    MockServer::start_responder(|request| {
        if request.starts_with("GET /api/tags ") {
            ("200 OK", r#"{"models":[]}"#.to_string())
        } else {
            ("200 OK", r#"{"object":"list","data":[]}"#.to_string())
        }
    })
}

fn models_body(model: &str, max_model_len: Option<usize>) -> String {
    let entry = match max_model_len {
        Some(max_len) => serde_json::json!({ "id": model, "max_model_len": max_len }),
        None => serde_json::json!({ "id": model }),
    };
    serde_json::json!({ "object": "list", "data": [entry] }).to_string()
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

fn commandinfer_preset(base_url: &str, extra: &str) -> String {
    format!(
        "default_preset = \"ci\"\n\n[preset.ci]\nprovider = \"commandinfer\"\nbase_url = \"{base_url}\"\n{extra}"
    )
}

fn doctor_negotiation_check(dir: &Path) -> commandagent::doctor::DoctorCheck {
    let cwd = dir.to_string_lossy().to_string();
    let state = dir.join("state").to_string_lossy().to_string();
    let cli = Cli::parse_from([
        "commandagent",
        "--cwd",
        &cwd,
        "--state-dir",
        &state,
        "--doctor",
    ]);
    diagnose_cli(&cli)
        .expect("doctor report")
        .checks
        .into_iter()
        .find(|check| check.id == "provider.commandinfer.negotiation")
        .expect("commandinfer negotiation check")
}

#[test]
fn safe_context_budget_clamps_default_with_headroom() {
    assert_eq!(safe_context_budget(Some(8_192)), (6_144, true, Some(2_048)));
    assert_eq!(
        safe_context_budget(Some(32_768)),
        (24_576, true, Some(8_192))
    );
    assert_eq!(
        safe_context_budget(Some(131_072)),
        (65_536, false, Some(8_192))
    );
    assert_eq!(safe_context_budget(Some(4_096)), (3_072, true, Some(1_024)));
    assert_eq!(safe_context_budget(None), (65_536, false, None));
}

#[test]
fn negotiates_model_and_clamps_default_budget_on_loopback() {
    let server = MockServer::start("200 OK", models_body("ci-served", Some(8_192)));
    let dir = tempfile::tempdir().unwrap();
    write_preset(dir.path(), &commandinfer_preset(&server.base_url(), ""));
    let config = config_from(dir.path(), &[]).expect("config resolves");
    assert!(is_commandinfer(&config));
    assert_eq!(config.model, "ci-served");
    assert_eq!(config.field_sources.model, "commandinfer:negotiated");
    assert_eq!(config.context_budget, 6_144);
    assert_eq!(
        config.field_sources.context_budget,
        "default:commandinfer_clamped"
    );
    assert_eq!(config.chat_timeout_secs, 600);
    assert_eq!(config.chat_timeout_source, "default:commandinfer_loopback");
    assert_eq!(
        config.provider_label(ProviderRole::Executor),
        "openai-compatible"
    );
    assert_eq!(
        config.provider_label(ProviderRole::Planner),
        "openai-compatible"
    );
    let compatible = config.openai_compatible.as_ref().unwrap();
    let status = &compatible.commandinfer;
    assert!(status.declared);
    assert_eq!(status.host_kind, Some(HostKind::Loopback));
    assert_eq!(status.outcome, Outcome::Negotiated);
    assert_eq!(status.negotiated_model.as_deref(), Some("ci-served"));
    assert_eq!(status.max_model_len, Some(8_192));
    assert_eq!(status.headroom, Some(2_048));
    assert!(status.budget_clamped);
    assert!(status.timeout_default_applied);
    assert!(
        server
            .requests()
            .iter()
            .all(|request| request.starts_with("GET /v1/models ")),
        "{:?}",
        server.requests()
    );
}

#[test]
fn explicit_budget_above_headroom_is_kept_and_above_max_model_len_is_refused() {
    let server = MockServer::start("200 OK", models_body("ci-served", Some(8_192)));
    let dir = tempfile::tempdir().unwrap();
    for (budget, margin) in [(4_000_isize, None), (7_000, Some(1_192)), (8_192, Some(0))] {
        write_preset(
            dir.path(),
            &commandinfer_preset(
                &server.base_url(),
                &format!("model = \"ci-served\"\ncontext_budget = {budget}\n"),
            ),
        );
        let config = config_from(dir.path(), &[]).expect("explicit budget accepted");
        assert_eq!(config.context_budget as isize, budget);
        assert_eq!(config.field_sources.context_budget, "preset:ci");
        assert_eq!(config.chat_timeout_secs, 600);
        let status = &config.openai_compatible.as_ref().unwrap().commandinfer;
        assert!(!status.budget_clamped);
        let check = doctor_negotiation_check(dir.path());
        match margin {
            Some(margin) => {
                assert_eq!(check.status, CheckStatus::Warn, "{}", check.message);
                assert!(
                    check.message.contains(&format!(
                        "output margin {margin} is below recommended headroom 2048"
                    )),
                    "{}",
                    check.message
                );
                assert_eq!(check.details["output_margin"], margin);
            }
            None => {
                assert_eq!(check.status, CheckStatus::Pass, "{}", check.message);
                assert!(
                    !check.message.contains("output margin"),
                    "{}",
                    check.message
                );
            }
        }
    }

    write_preset(
        dir.path(),
        &commandinfer_preset(
            &server.base_url(),
            "model = \"ci-served\"\ncontext_budget = 8193\n",
        ),
    );
    let error = format!("{:#}", config_from(dir.path(), &[]).unwrap_err());
    assert!(
        error.contains("exceeds CommandInfer server max_model_len 8192"),
        "{error}"
    );
    assert!(error.contains("recommended headroom 2048"), "{error}");
    assert!(error.contains("lower context_budget"), "{error}");
    assert!(!error.contains("127.0.0.1"), "{error}");
}

#[test]
fn absent_max_model_len_keeps_resolution_and_doctor_says_not_reported() {
    let server = MockServer::start("200 OK", models_body("ci-served", None));
    let dir = tempfile::tempdir().unwrap();
    write_preset(dir.path(), &commandinfer_preset(&server.base_url(), ""));
    let config = config_from(dir.path(), &[]).expect("config resolves");
    assert_eq!(config.model, "ci-served");
    assert_eq!(config.context_budget, 65_536);
    assert_eq!(config.field_sources.context_budget, "default");
    let status = &config.openai_compatible.as_ref().unwrap().commandinfer;
    assert_eq!(status.outcome, Outcome::Negotiated);
    assert_eq!(status.max_model_len, None);
    assert!(!status.budget_clamped);

    let cwd = dir.path().to_string_lossy().to_string();
    let state = dir.path().join("state").to_string_lossy().to_string();
    let cli = Cli::parse_from([
        "commandagent",
        "--cwd",
        &cwd,
        "--state-dir",
        &state,
        "--doctor",
    ]);
    let report = diagnose_cli(&cli).expect("doctor report");
    let check = report
        .checks
        .iter()
        .find(|check| check.id == "provider.commandinfer.negotiation")
        .expect("commandinfer negotiation check");
    assert!(
        check.message.contains("max_model_len=not reported"),
        "{}",
        check.message
    );
    assert!(
        check.message.contains("context_budget=65536"),
        "{}",
        check.message
    );
    assert!(!check.message.contains("127.0.0.1"), "{}", check.message);
}

#[test]
fn probe_failure_warns_and_keeps_configured_defaults() {
    let server = MockServer::start("503 Service Unavailable", "{}");
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &commandinfer_preset(&server.base_url(), "model = \"configured-model\"\n"),
    );
    let config = config_from(dir.path(), &[]).expect("probe failure never fails config");
    assert_eq!(config.model, "configured-model");
    assert_eq!(config.context_budget, 65_536);
    assert_eq!(config.field_sources.context_budget, "default");
    assert_eq!(config.chat_timeout_secs, 600);
    let status = &config.openai_compatible.as_ref().unwrap().commandinfer;
    assert!(status.declared);
    assert_eq!(status.host_kind, Some(HostKind::Loopback));
    assert!(matches!(status.outcome, Outcome::NotNegotiated { .. }));

    let cwd = dir.path().to_string_lossy().to_string();
    let state = dir.path().join("state").to_string_lossy().to_string();
    let cli = Cli::parse_from([
        "commandagent",
        "--cwd",
        &cwd,
        "--state-dir",
        &state,
        "--doctor",
    ]);
    let report = diagnose_cli(&cli).expect("doctor report");
    let check = report
        .checks
        .iter()
        .find(|check| check.id == "provider.commandinfer.negotiation")
        .expect("commandinfer negotiation check");
    assert_eq!(check.status, CheckStatus::Warn);
    assert!(
        check.message.contains("not negotiated"),
        "{}",
        check.message
    );
    assert!(check.message.contains("host=loopback"), "{}", check.message);
    assert!(!check.message.contains("127.0.0.1"), "{}", check.message);
}

#[test]
fn offline_skips_remote_commandinfer_and_reports_host_kind() {
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &commandinfer_preset("http://192.0.2.10:8000", "model = \"remote-model\"\n"),
    );
    let config = config_from(dir.path(), &["--offline"]).expect("remote offline config");
    assert_eq!(config.model, "remote-model");
    assert_eq!(config.context_budget, 65_536);
    assert_eq!(config.chat_timeout_secs, 180);
    let status = &config.openai_compatible.as_ref().unwrap().commandinfer;
    assert_eq!(status.host_kind, Some(HostKind::Remote));
    assert_eq!(status.outcome, Outcome::OfflineSkipped);

    let cwd = dir.path().to_string_lossy().to_string();
    let state = dir.path().join("state").to_string_lossy().to_string();
    let cli = Cli::parse_from([
        "commandagent",
        "--cwd",
        &cwd,
        "--state-dir",
        &state,
        "--doctor",
        "--offline",
    ]);
    let report = diagnose_cli(&cli).expect("doctor report");
    let check = report
        .checks
        .iter()
        .find(|check| check.id == "provider.commandinfer.negotiation")
        .expect("commandinfer negotiation check");
    assert!(check.message.contains("host=remote"), "{}", check.message);
    assert!(
        check.message.contains("reason=offline"),
        "{}",
        check.message
    );
    assert!(!check.message.contains("192.0.2.10"), "{}", check.message);
    assert!(!check.message.contains("http://"), "{}", check.message);

    let server = MockServer::start("200 OK", models_body("ci-loopback", Some(8_192)));
    let dir = tempfile::tempdir().unwrap();
    write_preset(dir.path(), &commandinfer_preset(&server.base_url(), ""));
    let loopback = config_from(dir.path(), &["--offline"]).expect("loopback offline config");
    assert_eq!(loopback.context_budget, 6_144);
    assert_eq!(
        loopback
            .openai_compatible
            .as_ref()
            .unwrap()
            .commandinfer
            .outcome,
        Outcome::Negotiated
    );
}

#[test]
fn credential_bearing_url_is_refused_without_echo() {
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &commandinfer_preset("http://user:supersecret@127.0.0.1:9", "model = \"m\"\n"),
    );
    let error = format!("{:#}", config_from(dir.path(), &[]).unwrap_err());
    assert!(error.contains("must not contain credentials"), "{error}");
    assert!(!error.contains("supersecret"), "{error}");
    assert!(!error.contains("127.0.0.1"), "{error}");
}

fn binary(home: &Path, workspace: &Path, args: &[&str]) -> Command {
    let state = workspace.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_commandagent"));
    command
        .env("HOME", home)
        .env("PATH", "")
        .env_remove("COMMANDINFER_BASE_URL")
        .env_remove("VLLM_BASE_URL")
        .args(args)
        .args([
            "--cwd",
            workspace.to_str().unwrap(),
            "--state-dir",
            state.to_str().unwrap(),
        ]);
    command
}

#[test]
fn init_config_and_doctor_report_negotiated_model_and_safe_budget() {
    let server = MockServer::start("200 OK", models_body("ci-served", Some(8_192)));
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();

    let local = stub_empty_local();
    let local_url = local.base_url();
    let output = binary(
        &home,
        &workspace,
        &[
            "--init-config",
            "--ollama-host",
            &local_url,
            "--lm-studio-host",
            &local_url,
        ],
    )
    .env("COMMANDINFER_BASE_URL", server.base_url())
    .output()
    .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains(
            "CommandInfer detected (loopback host): model=ci-served; safe context_budget=6144"
        ),
        "{stdout}"
    );
    assert!(!stdout.contains("127.0.0.1"), "{stdout}");
    let contents = std::fs::read_to_string(workspace.join(".commandagent/config.toml")).unwrap();
    assert!(
        contents.contains("provider = \"commandinfer\""),
        "{contents}"
    );
    assert!(contents.contains("model = \"ci-served\""), "{contents}");
    assert!(contents.contains("context_budget = 6144"), "{contents}");
    assert!(
        contents.contains("base_url = \"${COMMANDINFER_BASE_URL}\""),
        "{contents}"
    );
    assert!(!contents.contains(&server.base_url()), "{contents}");

    let doctor = binary(&home, &workspace, &["--doctor", "--json"])
        .env("COMMANDINFER_BASE_URL", server.base_url())
        .output()
        .unwrap();
    let report: serde_json::Value = serde_json::from_slice(&doctor.stdout).unwrap_or_else(|_| {
        panic!(
            "doctor json: {}\n{}",
            String::from_utf8_lossy(&doctor.stdout),
            String::from_utf8_lossy(&doctor.stderr)
        )
    });
    let checks = report["checks"].as_array().unwrap();
    let provider = checks
        .iter()
        .find(|check| check["id"] == "config.provider")
        .unwrap();
    assert_eq!(provider["details"]["value"], "openai-compatible");
    let budget = checks
        .iter()
        .find(|check| check["id"] == "config.context_budget")
        .unwrap();
    assert_eq!(budget["details"]["value"], 6_144);
    let check = checks
        .iter()
        .find(|check| check["id"] == "provider.commandinfer.negotiation")
        .expect("commandinfer negotiation check");
    assert_eq!(check["status"], "pass");
    let message = check["message"].as_str().unwrap();
    assert!(message.contains("host=loopback"), "{message}");
    assert!(message.contains("model=ci-served"), "{message}");
    assert!(message.contains("max_model_len=8192"), "{message}");
    assert!(message.contains("context_budget=6144"), "{message}");
    assert!(!message.contains("127.0.0.1"), "{message}");
    assert!(
        !check["details"].to_string().contains("127.0.0.1"),
        "{}",
        check["details"]
    );
}

#[test]
fn init_config_offline_skips_remote_commandinfer() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let local = stub_empty_local();
    let local_url = local.base_url();
    let output = binary(
        &home,
        &workspace,
        &[
            "--init-config",
            "--offline",
            "--ollama-host",
            &local_url,
            "--lm-studio-host",
            &local_url,
        ],
    )
    .env("COMMANDINFER_BASE_URL", "http://192.0.2.10:8000")
    .output()
    .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let contents = std::fs::read_to_string(workspace.join(".commandagent/config.toml")).unwrap();
    assert!(!contents.contains("commandinfer"), "{contents}");
    assert!(
        contents.contains("No local Ollama or LM Studio model was detected."),
        "{contents}"
    );
}

#[test]
fn init_config_refuses_credential_url_without_echo() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let output = binary(&home, &workspace, &["--init-config"])
        .env(
            "COMMANDINFER_BASE_URL",
            "http://user:supersecret@127.0.0.1:9/v1",
        )
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!output.status.success(), "{text}");
    assert!(
        text.contains("COMMANDINFER_BASE_URL must be an http(s) base URL without credentials"),
        "{text}"
    );
    assert!(!text.contains("supersecret"), "{text}");
    assert!(!text.contains("127.0.0.1"), "{text}");
    assert!(!workspace.join(".commandagent/config.toml").exists());
}

#[test]
fn doctor_detects_commandinfer_from_environment_only() {
    let server = MockServer::start("200 OK", models_body("ci-served", Some(8_192)));
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    let state = workspace.join("state");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_commandagent"))
        .env("HOME", &home)
        .env("PATH", "")
        .env_remove("VLLM_BASE_URL")
        .env("COMMANDINFER_BASE_URL", server.base_url())
        .args([
            "--doctor",
            "--json",
            "--cwd",
            workspace.to_str().unwrap(),
            "--state-dir",
            state.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "doctor json: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    let checks = report["checks"].as_array().unwrap();
    let check = checks
        .iter()
        .find(|check| check["id"] == "provider.commandinfer.detected")
        .expect("environment detection check");
    assert_eq!(check["status"], "pass");
    let message = check["message"].as_str().unwrap();
    assert!(message.contains("host=loopback"), "{message}");
    assert!(message.contains("model=ci-served"), "{message}");
    assert!(
        message.contains("suggested_context_budget=6144"),
        "{message}"
    );
    assert!(!message.contains("127.0.0.1"), "{message}");
    assert!(!check["details"].to_string().contains("127.0.0.1"));
}

#[test]
fn env_built_openai_compatible_preset_is_recognized_as_commandinfer() {
    let server = MockServer::start("200 OK", models_body("ci-served", Some(8_192)));
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    let state = workspace.join("state");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(workspace.join(".commandagent")).unwrap();
    std::fs::write(
        workspace.join(".commandagent/config.toml"),
        "default_preset = \"ci\"\n\n[preset.ci]\nprovider = \"openai-compatible\"\nbase_url = \"${COMMANDINFER_BASE_URL}\"\nmodel = \"ci-served\"\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_commandagent"))
        .env("HOME", &home)
        .env("PATH", "")
        .env_remove("VLLM_BASE_URL")
        .env("COMMANDINFER_BASE_URL", server.base_url())
        .args([
            "--doctor",
            "--json",
            "--cwd",
            workspace.to_str().unwrap(),
            "--state-dir",
            state.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "doctor json: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    let checks = report["checks"].as_array().unwrap();
    let provider = checks
        .iter()
        .find(|check| check["id"] == "config.provider")
        .unwrap();
    assert_eq!(provider["details"]["value"], "openai-compatible");
    let budget = checks
        .iter()
        .find(|check| check["id"] == "config.context_budget")
        .unwrap();
    assert_eq!(budget["details"]["value"], 6_144);
    let check = checks
        .iter()
        .find(|check| check["id"] == "provider.commandinfer.negotiation")
        .expect("commandinfer negotiation check");
    assert_eq!(check["status"], "pass");
    assert_eq!(check["details"]["host_kind"], "loopback");
    assert_eq!(check["details"]["clamped"], true);
    assert_eq!(check["details"]["chat_timeout_secs"], 600);
    assert_eq!(check["details"]["model"], "ci-served");
}

#[test]
fn preset_without_models_negotiates_every_commandinfer_role() {
    let server = MockServer::start("200 OK", models_body("ci-served", Some(8_192)));
    let dir = tempfile::tempdir().unwrap();
    write_preset(dir.path(), &commandinfer_preset(&server.base_url(), ""));
    let config = config_from(dir.path(), &[]).expect("config resolves");
    for (role, model, source) in [
        (
            ProviderRole::Executor,
            config.model.as_str(),
            config.field_sources.model.as_str(),
        ),
        (
            ProviderRole::Planner,
            config.planner_model.as_str(),
            config.field_sources.planner_model.as_str(),
        ),
        (
            ProviderRole::Classifier,
            config.classifier_model.as_str(),
            config.field_sources.classifier_model.as_str(),
        ),
    ] {
        assert_eq!(model, "ci-served", "{role:?}");
        assert_eq!(source, "commandinfer:negotiated", "{role:?}");
        assert_eq!(config.provider_label(role), "openai-compatible", "{role:?}");
    }
}

#[test]
fn planner_only_commandinfer_keeps_executor_model_and_reports_run_wide_budget() {
    let server = MockServer::start("200 OK", models_body("ci-served", Some(8_192)));
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &format!(
            "default_preset = \"mixed\"\n\n[preset.mixed]\nprovider = \"ollama\"\nplanner_provider = \"commandinfer\"\nplanner_model = \"ci-served\"\nbase_url = \"{}\"\n",
            server.base_url()
        ),
    );
    let config = config_from(dir.path(), &[]).expect("mixed config resolves");
    assert_eq!(config.provider, Provider::Ollama);
    assert_eq!(config.model, DEFAULT_MODEL);
    assert_eq!(config.field_sources.model, "default");
    assert_eq!(config.planner_model, "ci-served");
    assert_eq!(config.classifier_model, "ci-served");
    assert_eq!(config.context_budget, 6_144);
    assert_eq!(
        config.field_sources.context_budget,
        "default:commandinfer_clamped"
    );

    let cwd = dir.path().to_string_lossy().to_string();
    let state = dir.path().join("state").to_string_lossy().to_string();
    let cli = Cli::parse_from([
        "commandagent",
        "--cwd",
        &cwd,
        "--state-dir",
        &state,
        "--doctor",
    ]);
    let report = diagnose_cli(&cli).expect("doctor report");
    let check = report
        .checks
        .iter()
        .find(|check| check.id == "provider.commandinfer.negotiation")
        .expect("commandinfer negotiation check");
    assert!(
        check.message.contains("run-wide context_budget=6144"),
        "{}",
        check.message
    );
    assert_eq!(check.details["context_budget_scope"], "run-wide");
}

#[test]
fn classifier_request_on_commandinfer_config_uses_classifier_cap() {
    let models = models_body("ci-served", None);
    let server = MockServer::start_responder(move |request| {
        if request.starts_with("GET /v1/models ") {
            ("200 OK", models.clone())
        } else if request.starts_with("POST /v1/chat/completions ") {
            (
                "200 OK",
                r#"{"id":"chatcmpl-1","model":"ci-served","choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":2,"completion_tokens":1}}"#.to_string(),
            )
        } else {
            ("404 Not Found", "{}".to_string())
        }
    });
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &commandinfer_preset(&server.base_url(), "num_predict = 4096\n"),
    );
    let config = config_from(dir.path(), &[]).expect("config resolves");
    assert_eq!(config.num_predict, 4_096);
    let mut planner = client_from_config(&config, true).expect("planner client");
    let outcome = chat_with_cancel_and_response_limit_and_overrides(
        planner.as_mut(),
        &config,
        ProviderChatRequest {
            scope: ProviderCallScope::PlannerStep,
            model: &config.classifier_model,
            messages: &[ConversationMessage::user("classify")],
            tools: &[],
            native_tools_enabled: false,
        },
        || false,
        512,
        ProviderCallOverrides::classifier(&config),
    );
    if let Err(error) = outcome.result {
        panic!(
            "classifier reply failed: {error:#}\nrequests: {:?}",
            server.requests()
        );
    }
    let requests = server.requests();
    let chat = requests
        .iter()
        .find(|request| request.starts_with("POST /v1/chat/completions "))
        .expect("classifier request");
    let body = chat.split_once("\r\n\r\n").expect("request body").1;
    let json: serde_json::Value = serde_json::from_str(body).expect("request json");
    assert_eq!(json["model"], "ci-served");
    assert_eq!(json["max_tokens"], 64);
}

#[test]
fn configured_model_not_served_reports_not_negotiated() {
    let server = MockServer::start("200 OK", models_body("other-model", Some(8_192)));
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &commandinfer_preset(&server.base_url(), "model = \"configured-model\"\n"),
    );
    let config = config_from(dir.path(), &[]).expect("probe does not fail config");
    assert_eq!(config.model, "configured-model");
    assert_eq!(config.context_budget, 65_536);
    assert_eq!(config.field_sources.context_budget, "default");
    let status = &config.openai_compatible.as_ref().unwrap().commandinfer;
    assert!(matches!(status.outcome, Outcome::NotNegotiated { .. }));
    assert_eq!(status.max_model_len, None);

    let cwd = dir.path().to_string_lossy().to_string();
    let state = dir.path().join("state").to_string_lossy().to_string();
    let cli = Cli::parse_from([
        "commandagent",
        "--cwd",
        &cwd,
        "--state-dir",
        &state,
        "--doctor",
    ]);
    let report = diagnose_cli(&cli).expect("doctor report");
    let check = report
        .checks
        .iter()
        .find(|check| check.id == "provider.commandinfer.negotiation")
        .expect("commandinfer negotiation check");
    assert_eq!(check.status, CheckStatus::Warn);
    assert!(
        check.message.contains("not negotiated"),
        "{}",
        check.message
    );
    assert!(!check.message.contains("other-model"), "{}", check.message);
}

fn run_child_test(name: &str, workspace: &Path, mode: &str, env: &[(&str, &str)]) {
    let home = workspace.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let mut command = Command::new(std::env::current_exe().expect("test binary"));
    command
        .args(["--exact", name, "--nocapture"])
        .env_clear()
        .env("HOME", &home)
        .env("ISSUE1516_CHILD_MODE", mode)
        .env("ISSUE1516_CHILD_WORKSPACE", workspace);
    for (key, value) in env {
        command.env(key, value);
    }
    let output = command.output().expect("spawn child test");
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "child failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn openai_compatible_child() {
    let Ok(mode) = std::env::var("ISSUE1516_CHILD_MODE") else {
        return;
    };
    assert!(matches!(
        mode.as_str(),
        "vllm_same_value" | "literal_with_env" | "literal_no_env"
    ));
    let workspace = std::path::PathBuf::from(
        std::env::var("ISSUE1516_CHILD_WORKSPACE").expect("child workspace"),
    );
    let config = config_from(&workspace, &[]).expect("config resolves");
    assert!(!is_commandinfer(&config));
    assert_eq!(config.context_budget, 65_536);
    assert_eq!(config.field_sources.context_budget, "default");
    assert_eq!(config.chat_timeout_secs, 180);
    assert_eq!(config.chat_timeout_source, "default:remote_provider");
    assert_eq!(config.model, "vllm-model");
    let compatible = config.openai_compatible.as_ref().expect("compatible");
    assert!(!compatible.commandinfer.declared);
}

#[test]
fn vllm_preset_with_same_value_as_commandinfer_env_is_not_commandinfer() {
    let server = MockServer::start("200 OK", models_body("ci-served", Some(8_192)));
    let workspace = tempfile::tempdir().unwrap();
    write_preset(
        workspace.path(),
        "default_preset = \"vllm\"\n\n[preset.vllm]\nprovider = \"openai-compatible\"\nbase_url = \"${VLLM_BASE_URL}\"\nmodel = \"vllm-model\"\n",
    );
    let mock = server.base_url();
    run_child_test(
        "openai_compatible_child",
        workspace.path(),
        "vllm_same_value",
        &[
            ("VLLM_BASE_URL", mock.as_str()),
            ("COMMANDINFER_BASE_URL", mock.as_str()),
        ],
    );
    assert!(
        server.requests().is_empty(),
        "unexpected probe: {:?}",
        server.requests()
    );
}

#[test]
fn loopback_openai_compatible_without_declaration_probes_zero_times() {
    for (mode, env_value) in [
        ("literal_no_env", None),
        ("literal_with_env", Some("literal_with_env")),
    ] {
        let server = MockServer::start("200 OK", models_body("ci-served", Some(8_192)));
        let workspace = tempfile::tempdir().unwrap();
        write_preset(
            workspace.path(),
            &format!(
                "default_preset = \"vllm\"\n\n[preset.vllm]\nprovider = \"openai-compatible\"\nbase_url = \"{}\"\nmodel = \"vllm-model\"\n",
                server.base_url()
            ),
        );
        let mock = server.base_url();
        let env: Vec<(&str, &str)> = match env_value {
            Some(_) => vec![("COMMANDINFER_BASE_URL", mock.as_str())],
            None => Vec::new(),
        };
        run_child_test("openai_compatible_child", workspace.path(), mode, &env);
        assert!(
            server.requests().is_empty(),
            "{mode}: unexpected probe: {:?}",
            server.requests()
        );
    }
}

#[test]
fn init_config_treats_empty_commandinfer_base_url_as_unset() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let local = stub_empty_local();
    let local_url = local.base_url();
    let output = binary(
        &home,
        &workspace,
        &[
            "--init-config",
            "--offline",
            "--ollama-host",
            &local_url,
            "--lm-studio-host",
            &local_url,
        ],
    )
    .env("COMMANDINFER_BASE_URL", "")
    .output()
    .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    let contents = std::fs::read_to_string(workspace.join(".commandagent/config.toml")).unwrap();
    assert!(
        contents.contains("No local Ollama or LM Studio model was detected."),
        "{contents}"
    );
}

#[test]
fn doctor_treats_empty_commandinfer_base_url_as_unset() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    let state = workspace.join("state");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_commandagent"))
        .env("HOME", &home)
        .env("PATH", "")
        .env_remove("VLLM_BASE_URL")
        .env("COMMANDINFER_BASE_URL", "")
        .args([
            "--doctor",
            "--json",
            "--cwd",
            workspace.to_str().unwrap(),
            "--state-dir",
            state.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "doctor json: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    let checks = report["checks"].as_array().unwrap();
    assert!(
        checks.iter().all(|check| !check["id"]
            .as_str()
            .unwrap_or("")
            .starts_with("provider.commandinfer")),
        "{checks:?}"
    );
}

#[test]
fn init_config_uses_max_model_len_of_chosen_model_only() {
    let body = serde_json::json!({
        "object": "list",
        "data": [
            { "id": "bad id", "max_model_len": 32768 },
            { "id": "ci-good", "max_model_len": 8192 }
        ]
    })
    .to_string();
    let server = MockServer::start("200 OK", body);
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let local = stub_empty_local();
    let local_url = local.base_url();
    let output = binary(
        &home,
        &workspace,
        &[
            "--init-config",
            "--ollama-host",
            &local_url,
            "--lm-studio-host",
            &local_url,
        ],
    )
    .env("COMMANDINFER_BASE_URL", server.base_url())
    .output()
    .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("model=ci-good; safe context_budget=6144"),
        "{stdout}"
    );
    assert!(!stdout.contains("24576"), "{stdout}");
    let contents = std::fs::read_to_string(workspace.join(".commandagent/config.toml")).unwrap();
    assert!(contents.contains("model = \"ci-good\""), "{contents}");
    assert!(contents.contains("context_budget = 6144"), "{contents}");
}

fn multi_models_body(entries: &[(&str, Option<usize>)]) -> String {
    let data = entries
        .iter()
        .map(|(id, max_model_len)| match max_model_len {
            Some(max_len) => serde_json::json!({ "id": id, "max_model_len": max_len }),
            None => serde_json::json!({ "id": id }),
        })
        .collect::<Vec<_>>();
    serde_json::json!({ "object": "list", "data": data }).to_string()
}

#[test]
fn explicit_roles_keep_classifier_inherited_from_planner() {
    let server = MockServer::start("200 OK", multi_models_body(&[("a", None), ("b", None)]));
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &commandinfer_preset(&server.base_url(), "model = \"a\"\nplanner_model = \"b\"\n"),
    );
    let config = config_from(dir.path(), &[]).expect("config resolves");
    assert_eq!(config.model, "a");
    assert_eq!(config.field_sources.model, "preset:ci");
    assert_eq!(config.planner_model, "b");
    assert_eq!(config.field_sources.planner_model, "preset:ci");
    assert_eq!(config.classifier_model, "b");
    assert_eq!(config.field_sources.classifier_model, "default:planner");
}

#[test]
fn classifier_only_explicit_model_does_not_choose_executor() {
    let server = MockServer::start(
        "200 OK",
        multi_models_body(&[("first", None), ("small", None)]),
    );
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &commandinfer_preset(&server.base_url(), "classifier_model = \"small\"\n"),
    );
    let config = config_from(dir.path(), &[]).expect("config resolves");
    assert_eq!(config.model, "first");
    assert_eq!(config.field_sources.model, "commandinfer:negotiated");
    assert_eq!(config.planner_model, "first");
    assert_eq!(
        config.field_sources.planner_model,
        "commandinfer:negotiated"
    );
    assert_eq!(config.classifier_model, "small");
    assert_eq!(config.field_sources.classifier_model, "preset:ci");
}

#[test]
fn budget_uses_smallest_max_model_len_across_commandinfer_role_models() {
    let server = MockServer::start(
        "200 OK",
        multi_models_body(&[("a", Some(8_192)), ("b", Some(4_096))]),
    );
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &commandinfer_preset(&server.base_url(), "model = \"a\"\nplanner_model = \"b\"\n"),
    );
    let config = config_from(dir.path(), &[]).expect("config resolves");
    assert_eq!(config.model, "a");
    assert_eq!(config.planner_model, "b");
    assert_eq!(config.classifier_model, "b");
    assert_eq!(config.context_budget, 3_072);
    assert_eq!(
        config.field_sources.context_budget,
        "default:commandinfer_clamped"
    );
    let status = &config.openai_compatible.as_ref().unwrap().commandinfer;
    assert_eq!(status.max_model_len, Some(4_096));
    assert_eq!(status.headroom, Some(1_024));
}

#[test]
fn budget_excludes_classifier_model_and_accepts_explicit_budget() {
    let server = MockServer::start(
        "200 OK",
        multi_models_body(&[("big", Some(32_768)), ("small", Some(4_096))]),
    );
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &commandinfer_preset(
            &server.base_url(),
            "model = \"big\"\nclassifier_model = \"small\"\n",
        ),
    );
    let config = config_from(dir.path(), &[]).expect("default budget resolves");
    assert_eq!(config.model, "big");
    assert_eq!(config.planner_model, "big");
    assert_eq!(config.classifier_model, "small");
    assert_eq!(config.context_budget, 24_576);
    assert_eq!(
        config.field_sources.context_budget,
        "default:commandinfer_clamped"
    );
    let status = &config.openai_compatible.as_ref().unwrap().commandinfer;
    assert_eq!(status.max_model_len, Some(32_768));

    write_preset(
        dir.path(),
        &commandinfer_preset(
            &server.base_url(),
            "model = \"big\"\nclassifier_model = \"small\"\ncontext_budget = 16000\n",
        ),
    );
    let config = config_from(dir.path(), &[]).expect("explicit 16000 accepted");
    assert_eq!(config.context_budget, 16_000);
    assert_eq!(config.field_sources.context_budget, "preset:ci");
    let check = doctor_negotiation_check(dir.path());
    assert_eq!(check.status, CheckStatus::Pass, "{}", check.message);
    assert!(
        !check.message.contains("output margin"),
        "{}",
        check.message
    );
}

#[test]
fn doctor_names_model_that_supplied_max_model_len_for_multiple_roles() {
    let server = MockServer::start(
        "200 OK",
        multi_models_body(&[("a", Some(8_192)), ("b", Some(4_096))]),
    );
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &commandinfer_preset(&server.base_url(), "model = \"a\"\nplanner_model = \"b\"\n"),
    );
    let config = config_from(dir.path(), &[]).expect("config resolves");
    assert_eq!(config.context_budget, 3_072);
    let check = doctor_negotiation_check(dir.path());
    assert!(
        check.message.contains("max_model_len=4096 (model=b)"),
        "{}",
        check.message
    );
    assert_eq!(check.details["max_model_len_model"], "b");
    assert!(!check.message.contains("http://"), "{}", check.message);
}

#[test]
fn doctor_names_unserved_role_model_without_url() {
    let server = MockServer::start("200 OK", models_body("a", Some(8_192)));
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &commandinfer_preset(&server.base_url(), "model = \"a\"\nplanner_model = \"b\"\n"),
    );
    let config = config_from(dir.path(), &[]).expect("probe never fails config");
    assert_eq!(config.planner_model, "b");
    let check = doctor_negotiation_check(dir.path());
    assert_eq!(check.status, CheckStatus::Warn);
    assert!(
        check.message.contains("configured model is not served: b"),
        "{}",
        check.message
    );
    assert!(!check.message.contains("http://"), "{}", check.message);
    assert!(!check.message.contains("127.0.0.1"), "{}", check.message);
}

#[test]
fn cli_provider_override_child() {
    let Ok(mode) = std::env::var("ISSUE1516_CHILD_MODE") else {
        return;
    };
    if mode != "cli_override" {
        return;
    }
    let workspace = std::path::PathBuf::from(
        std::env::var("ISSUE1516_CHILD_WORKSPACE").expect("child workspace"),
    );
    let base_url = std::env::var("ISSUE1516_CLI_BASE_URL").expect("cli base url");
    let cwd = workspace.to_string_lossy().to_string();
    let state = workspace.join("state").to_string_lossy().to_string();
    std::fs::create_dir_all(&state).unwrap();
    let parsed = commandagent::provider_cli::parse_from([
        "commandagent",
        "--cwd",
        &cwd,
        "--state-dir",
        &state,
        "--provider",
        "openai-compatible",
        "--base-url",
        &base_url,
        "--model",
        "x",
    ])
    .expect("parse provider cli");
    let config = Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options)
        .expect("config resolves");
    assert!(!is_commandinfer(&config));
    assert_eq!(config.chat_timeout_secs, 180);
    assert_eq!(config.chat_timeout_source, "default:remote_provider");
    assert_eq!(config.context_budget, 6_144);
    assert_eq!(config.field_sources.context_budget, "preset:default");
    let compatible = config.openai_compatible.as_ref().expect("compatible");
    assert!(!compatible.commandinfer.declared);
    assert_eq!(compatible.base_url, base_url);
}

#[test]
fn cli_provider_override_wins_over_init_written_commandinfer_preset() {
    let env_server = MockServer::start("200 OK", models_body("env-model", Some(8_192)));
    let overlay =
        MockServer::start_preferred_port(9000, |_| ("200 OK", models_body("x", Some(8_192))));
    let overlay_url = overlay.base_url();
    let workspace = tempfile::tempdir().unwrap();
    write_preset(
        workspace.path(),
        "default_preset = \"default\"\n\n[preset.default]\nprovider = \"commandinfer\"\nbase_url = \"${COMMANDINFER_BASE_URL}\"\nmodel = \"ci-model\"\ncontext_budget = 6144\n",
    );
    run_child_test(
        "cli_provider_override_child",
        workspace.path(),
        "cli_override",
        &[
            ("COMMANDINFER_BASE_URL", env_server.base_url().as_str()),
            ("ISSUE1516_CLI_BASE_URL", overlay_url.as_str()),
        ],
    );
    assert!(
        overlay.requests().is_empty(),
        "CLI override was probed: {:?}",
        overlay.requests()
    );
    assert!(
        env_server.requests().is_empty(),
        "environment URL was probed: {:?}",
        env_server.requests()
    );
}

fn doctor_env_check(server_url: &str, case: &str) -> serde_json::Value {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    let state = workspace.join("state");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_commandagent"))
        .env("HOME", &home)
        .env("PATH", "")
        .env_remove("VLLM_BASE_URL")
        .env("COMMANDINFER_BASE_URL", server_url)
        .args([
            "--doctor",
            "--json",
            "--cwd",
            workspace.to_str().unwrap(),
            "--state-dir",
            state.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "{case} doctor json: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["id"] == "provider.commandinfer.detected")
        .unwrap_or_else(|| panic!("{case}: missing commandinfer detected check"))
        .clone()
}

#[test]
fn doctor_env_probe_does_not_borrow_another_models_max_model_len() {
    let server = MockServer::start(
        "200 OK",
        multi_models_body(&[("ci-good", None), ("other", Some(8_192))]),
    );
    let check = doctor_env_check(&server.base_url(), "env-no-borrow");
    assert_eq!(check["status"], "pass");
    let message = check["message"].as_str().unwrap();
    assert!(message.contains("model=ci-good"), "{message}");
    assert!(message.contains("max_model_len=not reported"), "{message}");
    assert!(
        message.contains("suggested_context_budget=65536"),
        "{message}"
    );
    assert!(!message.contains("other"), "{message}");
}

#[test]
fn doctor_env_probe_without_writable_model_reports_not_negotiated() {
    let server = MockServer::start("200 OK", multi_models_body(&[("bad id", Some(8_192))]));
    let check = doctor_env_check(&server.base_url(), "env-unwritable");
    assert_eq!(check["status"], "warn");
    let message = check["message"].as_str().unwrap();
    assert!(message.contains("not negotiated"), "{message}");
    assert!(!message.contains("bad id"), "{message}");
    assert!(
        message.contains("suggested_context_budget=65536"),
        "{message}"
    );
}

#[test]
fn commandinfer_next_start_child() {
    let Ok(mode) = std::env::var("ISSUE1516_CHILD_MODE") else {
        return;
    };
    if !matches!(
        mode.as_str(),
        "next_start_loopback" | "next_start_remote_offline" | "next_start_missing_env"
    ) {
        return;
    }
    let workspace = std::path::PathBuf::from(
        std::env::var("ISSUE1516_CHILD_WORKSPACE").expect("child workspace"),
    );
    let state = workspace.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let mut args = vec![
        "commandagent".to_string(),
        "--cwd".to_string(),
        workspace.to_string_lossy().to_string(),
        "--state-dir".to_string(),
        state.to_string_lossy().to_string(),
    ];
    if mode == "next_start_remote_offline" {
        args.push("--offline".to_string());
    }
    if mode == "next_start_missing_env" {
        let error = format!(
            "{:#}",
            Config::from_cli(Cli::parse_from(args))
                .expect_err("missing env must stop config resolution")
        );
        assert!(
            error.contains("COMMANDINFER_BASE_URL is not set"),
            "{error}"
        );
        return;
    }
    let config = Config::from_cli(Cli::parse_from(args)).expect("next start");
    assert!(is_commandinfer(&config));
    assert_eq!(config.context_budget, 6_144);
    assert_eq!(config.field_sources.context_budget, "preset:default");
    if mode == "next_start_remote_offline" {
        assert_eq!(config.chat_timeout_secs, 180);
    } else {
        assert_eq!(config.chat_timeout_secs, 600);
        assert_eq!(config.chat_timeout_source, "default:commandinfer_loopback");
    }
}

#[test]
fn next_start_after_init_keeps_budget_and_applies_loopback_timeout_at_runtime() {
    let server = MockServer::start("200 OK", models_body("ci-model", Some(8_192)));
    let workspace = tempfile::tempdir().unwrap();
    let home = workspace.path().join("home");
    std::fs::create_dir_all(home.join(".commandagent")).unwrap();
    std::fs::write(
        home.join(".commandagent/config.toml"),
        "default_preset = \"default\"\n\n[preset.default]\nprovider = \"commandinfer\"\nbase_url = \"${COMMANDINFER_BASE_URL}\"\nmodel = \"ci-model\"\ncontext_budget = 6144\n",
    )
    .unwrap();
    run_child_test(
        "commandinfer_next_start_child",
        workspace.path(),
        "next_start_loopback",
        &[("COMMANDINFER_BASE_URL", server.base_url().as_str())],
    );
    run_child_test(
        "commandinfer_next_start_child",
        workspace.path(),
        "next_start_remote_offline",
        &[("COMMANDINFER_BASE_URL", "http://192.0.2.10:8000")],
    );
    run_child_test(
        "commandinfer_next_start_child",
        workspace.path(),
        "next_start_missing_env",
        &[],
    );
}
