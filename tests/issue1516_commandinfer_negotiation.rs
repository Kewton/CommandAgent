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
use commandagent::config::{Config, ProviderRole};
use commandagent::doctor::{CheckStatus, diagnose_cli};

struct MockServer {
    port: u16,
    stop: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<String>>>,
    handle: Option<JoinHandle<()>>,
}

impl MockServer {
    fn start(status: &'static str, body: impl Into<String>) -> Self {
        let body = body.into();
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
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
                        let mut buffer = [0_u8; 4096];
                        let mut request = String::new();
                        if let Ok(read) = stream.read(&mut buffer)
                            && read > 0
                        {
                            request = String::from_utf8_lossy(&buffer[..read]).to_string();
                        }
                        if !request.is_empty() {
                            requests_thread.lock().expect("requests lock").push(request);
                        }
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
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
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
        "commandinfer"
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
fn explicit_budget_within_capacity_is_kept_and_above_is_refused() {
    let server = MockServer::start("200 OK", models_body("ci-served", Some(8_192)));
    let dir = tempfile::tempdir().unwrap();
    write_preset(
        dir.path(),
        &commandinfer_preset(
            &server.base_url(),
            "model = \"ci-served\"\ncontext_budget = 4000\n",
        ),
    );
    let config = config_from(dir.path(), &[]).expect("within capacity");
    assert_eq!(config.context_budget, 4_000);
    assert_eq!(config.field_sources.context_budget, "preset:ci");
    assert_eq!(config.chat_timeout_secs, 600);

    write_preset(
        dir.path(),
        &commandinfer_preset(
            &server.base_url(),
            "model = \"ci-served\"\ncontext_budget = 7000\n",
        ),
    );
    let error = format!("{:#}", config_from(dir.path(), &[]).unwrap_err());
    assert!(
        error.contains("exceeds CommandInfer server capacity 6144"),
        "{error}"
    );
    assert!(error.contains("max_model_len=8192"), "{error}");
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

    let output = binary(
        &home,
        &workspace,
        &[
            "--init-config",
            "--ollama-host",
            "http://127.0.0.1:1",
            "--lm-studio-host",
            "http://127.0.0.1:1",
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
        contents.contains(&format!("base_url = \"{}\"", server.base_url())),
        "{contents}"
    );

    let doctor = binary(&home, &workspace, &["--doctor", "--json"])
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
    assert_eq!(provider["details"]["value"], "commandinfer");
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
    let output = binary(
        &home,
        &workspace,
        &[
            "--init-config",
            "--offline",
            "--ollama-host",
            "http://127.0.0.1:1",
            "--lm-studio-host",
            "http://127.0.0.1:1",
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
    assert_eq!(provider["details"]["value"], "commandinfer");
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
