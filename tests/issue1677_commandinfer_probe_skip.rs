//! Issue #1677: the start probe sends no key. With a key configured, every role
//! pinned and a configured context budget it decides nothing, so it is not sent.
//!
//! The provider is a loopback fake that refuses every request without an
//! `Authorization` header. Each run is a child process with its own HOME.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use clap::Parser;
use commandagent::cli::Cli;
use commandagent::config::Config;
use commandagent::config::commandinfer::Outcome;
use commandagent::provider_call::{
    ProviderCallOverrides, ProviderCallScope, ProviderChatRequest,
    chat_with_cancel_and_response_limit_and_overrides,
};
use commandagent::providers::client_from_config;
use commandagent::state::ConversationMessage;
use serde_json::{Value, json};

const KEY_ENV: &str = "ISSUE1677_API_KEY";
const FAKE_KEY: &str = "fake-issue1677-loopback-value";
const CHILD_ENV: &str = "ISSUE1677_CHILD_WORKSPACE";
const OBSERVED: &str = "ISSUE1677_OBSERVED ";
const PINNED: &str = "model = \"pinned\"\ncontext_budget = 4000\n";
const KEYED: &str = "api_key_env = \"ISSUE1677_API_KEY\"\n";
const NEGOTIATION_WARNING: &str = "CommandInfer negotiation failed";

struct KeyedServer {
    port: u16,
    stop: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<String>>>,
    handle: Option<JoinHandle<()>>,
}

impl KeyedServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake");
        let port = listener.local_addr().expect("fake address").port();
        listener.set_nonblocking(true).expect("nonblocking fake");
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (stop_thread, requests_thread) = (stop.clone(), requests.clone());
        let handle = std::thread::spawn(move || {
            while !stop_thread.load(Ordering::SeqCst) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                };
                stream.set_nonblocking(false).expect("blocking stream");
                let request = read_request(&mut stream);
                let (status, body) = respond(&request);
                requests_thread.lock().expect("requests").push(request);
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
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

    /// Request line and whether the request carried a credential header.
    fn seen(&self) -> Vec<(String, bool)> {
        self.requests
            .lock()
            .expect("requests")
            .iter()
            .map(|request| {
                (
                    request.lines().next().unwrap_or_default().to_string(),
                    has_credential(request),
                )
            })
            .collect()
    }
}

impl Drop for KeyedServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn has_credential(request: &str) -> bool {
    request
        .to_ascii_lowercase()
        .contains("\r\nauthorization: bearer ")
}

fn respond(request: &str) -> (&'static str, String) {
    if !has_credential(request) {
        return ("403 Forbidden", "{}".to_string());
    }
    if request.starts_with("GET /v1/models ") {
        let body = json!({ "object": "list", "data": [{ "id": "pinned" }] });
        return ("200 OK", body.to_string());
    }
    let body = json!({
        "id": "chatcmpl-1",
        "model": "pinned",
        "choices": [{ "message": { "content": "ok" } }],
        "usage": { "prompt_tokens": 2, "completion_tokens": 1 },
    });
    ("200 OK", body.to_string())
}

fn read_request(stream: &mut std::net::TcpStream) -> String {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 8192];
    loop {
        if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
            let length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if bytes.len() >= end + 4 + length {
                break;
            }
        }
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => bytes.extend_from_slice(&buffer[..read]),
        }
    }
    String::from_utf8_lossy(&bytes).to_string()
}

struct Case {
    _root: tempfile::TempDir,
    home: std::path::PathBuf,
    workspace: std::path::PathBuf,
}

impl Case {
    fn new(base_url: &str, preset: &str) -> Self {
        let root = tempfile::tempdir().expect("case root");
        let home = root.path().join("home");
        let workspace = root.path().join("workspace");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(workspace.join(".commandagent")).expect("workspace");
        std::fs::write(
            workspace.join(".commandagent/config.toml"),
            format!(
                "default_preset = \"ci\"\n\n[preset.ci]\nprovider = \"commandinfer\"\nbase_url = \"{base_url}\"\n{preset}"
            ),
        )
        .expect("preset");
        Self {
            _root: root,
            home,
            workspace,
        }
    }

    fn command(&self, program: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .env("HOME", &self.home)
            .env_remove(KEY_ENV)
            .env_remove("COMMANDINFER_BASE_URL")
            .env_remove("COMMANDAGENT_RUN_BUDGET");
        command
    }

    /// Resolves the configuration in a child, optionally sends one chat, and
    /// returns what it resolved and what it printed.
    fn resolve(&self, env: &[(&str, &str)]) -> (Value, String) {
        let mut command = self.command(&std::env::current_exe().expect("test binary"));
        command
            .args([
                "resolve_child",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD_ENV, &self.workspace)
            .envs(env.iter().copied());
        let output = command.output().expect("child runs");
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        let observed = stdout
            .lines()
            .find_map(|line| line.split_once(OBSERVED))
            .map(|(_, observed)| serde_json::from_str(observed).expect("observed json"))
            .expect("child observation");
        (observed, stderr)
    }
}

fn text(output: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn resolve_child() {
    let Some(workspace) = std::env::var_os(CHILD_ENV) else {
        return;
    };
    let workspace = std::path::PathBuf::from(workspace);
    let cli = Cli::parse_from([
        "commandagent".into(),
        "--cwd".into(),
        workspace.clone().into_os_string(),
        "--state-dir".into(),
        workspace.join("state").into_os_string(),
    ] as [std::ffi::OsString; 5]);
    let config = Config::from_cli(cli).expect("config resolves");
    let status = &config
        .openai_compatible
        .as_ref()
        .expect("compatible")
        .commandinfer;
    let outcome = match &status.outcome {
        Outcome::ProbeSkippedConfigured => "skipped",
        Outcome::NotNegotiated { reason } => reason.as_str(),
        Outcome::Negotiated => "negotiated",
        Outcome::OfflineSkipped => "offline",
        Outcome::NotDeclared => "not declared",
    };
    let sources = &config.field_sources;
    println!(
        "{OBSERVED}{}",
        json!({
            "outcome": outcome,
            "resolved": [
                config.model, sources.model,
                config.planner_model, sources.planner_model,
                config.classifier_model, sources.classifier_model,
                config.context_budget, sources.context_budget,
                config.chat_timeout_secs, config.chat_timeout_source,
                status.timeout_default_applied, status.budget_clamped,
            ],
        })
    );
    if std::env::var_os("ISSUE1677_CHILD_CHAT").is_some() {
        let mut client = client_from_config(&config, false).expect("client");
        let chat = chat_with_cancel_and_response_limit_and_overrides(
            client.as_mut(),
            &config,
            ProviderChatRequest {
                scope: ProviderCallScope::PlannerStep,
                model: &config.model,
                messages: &[ConversationMessage::user("hello")],
                tools: &[],
                native_tools_enabled: false,
            },
            || false,
            512,
            ProviderCallOverrides::classifier(&config),
        );
        assert!(chat.result.is_ok(), "chat failed");
    }
}

fn probed_without_key(server: &KeyedServer) -> bool {
    server.seen() == [("GET /v1/models HTTP/1.1".to_string(), false)]
}

#[test]
fn a_configured_keyed_connection_sends_chat_first_and_warns_nothing() {
    let server = KeyedServer::start();
    let case = Case::new(&server.base_url(), &format!("{KEYED}{PINNED}"));
    let (observed, stderr) = case.resolve(&[(KEY_ENV, FAKE_KEY), ("ISSUE1677_CHILD_CHAT", "1")]);
    assert_eq!(observed["outcome"], "skipped", "{stderr}");
    assert!(!stderr.contains(NEGOTIATION_WARNING), "{stderr}");
    assert_eq!(
        server.seen(),
        [("POST /v1/chat/completions HTTP/1.1".to_string(), true)]
    );
}

#[cfg(unix)]
#[test]
fn a_key_from_the_credentials_store_counts_as_configured() {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

    let server = KeyedServer::start();
    let case = Case::new(&server.base_url(), &format!("{KEYED}{PINNED}"));
    let directory = case.home.join(".commandagent");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(directory.join("credentials.env"))
        .unwrap()
        .write_all(format!("{KEY_ENV}={FAKE_KEY}\n").as_bytes())
        .unwrap();
    // Only the binary loads the store, so read the outcome from its doctor.
    let cwd = case.workspace.to_string_lossy().into_owned();
    let output = case
        .command(Path::new(env!("CARGO_BIN_EXE_commandagent")))
        .args(["--cwd", &cwd, "--doctor", "--json"])
        .output()
        .expect("doctor runs");
    let check = negotiation_check(&output);
    assert_eq!(check["details"]["probe_skipped"], true, "{check}");
    assert!(
        server.seen().iter().all(|(_, keyed)| *keyed),
        "{:?}",
        server.seen()
    );
}

#[test]
fn any_missing_condition_still_probes() {
    let cases: [(&str, String, Option<&str>); 6] = [
        ("no api_key_env", PINNED.to_string(), Some(FAKE_KEY)),
        ("key unset", format!("{KEYED}{PINNED}"), None),
        ("key blank", format!("{KEYED}{PINNED}"), Some("   ")),
        (
            "default budget",
            format!("{KEYED}model = \"pinned\"\n"),
            Some(FAKE_KEY),
        ),
        (
            "every role follows first served",
            format!("{KEYED}context_budget = 4000\n"),
            Some(FAKE_KEY),
        ),
        (
            "only the executor follows first served",
            format!(
                "{KEYED}context_budget = 4000\nplanner_model = \"pinned\"\nclassifier_model = \"pinned\"\n"
            ),
            Some(FAKE_KEY),
        ),
    ];
    for (name, preset, key) in cases {
        let server = KeyedServer::start();
        let case = Case::new(&server.base_url(), &preset);
        let env = key.map(|key| [(KEY_ENV, key)]);
        let (observed, stderr) = case.resolve(env.as_ref().map_or(&[], |env| env.as_slice()));
        assert_eq!(observed["outcome"], "HTTP status 403", "{name}: {stderr}");
        assert!(stderr.contains(NEGOTIATION_WARNING), "{name}: {stderr}");
        assert!(probed_without_key(&server), "{name}: {:?}", server.seen());
    }
}

#[test]
fn skipping_resolves_the_same_values_as_a_refused_probe() {
    for extra in [
        "",
        "planner_model = \"planner\"\nclassifier_model = \"classifier\"\nchat_timeout_secs = 45\n",
    ] {
        let server = KeyedServer::start();
        let case = Case::new(&server.base_url(), &format!("{KEYED}{PINNED}{extra}"));
        let (refused, _) = case.resolve(&[]);
        assert!(probed_without_key(&server), "{:?}", server.seen());
        let (skipped, _) = case.resolve(&[(KEY_ENV, FAKE_KEY)]);
        assert_eq!(refused["outcome"], "HTTP status 403");
        assert_eq!(skipped["outcome"], "skipped");
        assert_eq!(skipped["resolved"], refused["resolved"]);
        assert_eq!(server.seen().len(), 1, "{:?}", server.seen());
    }
}

#[test]
fn offline_remote_and_run_budget_keep_their_own_outcome() {
    let preset = format!("{KEYED}{PINNED}");
    let remote = Case::new("http://192.0.2.10:8000", &preset);
    let cwd = remote.workspace.to_string_lossy().into_owned();
    let output = remote
        .command(Path::new(env!("CARGO_BIN_EXE_commandagent")))
        .args(["--cwd", &cwd, "--offline", "--doctor", "--json"])
        .env(KEY_ENV, FAKE_KEY)
        .output()
        .expect("doctor runs");
    let check = negotiation_check(&output);
    assert_eq!(check["details"]["probe_skipped"], false, "{check}");
    assert!(
        check["message"]
            .as_str()
            .unwrap()
            .contains("reason=offline"),
        "{check}"
    );

    let server = KeyedServer::start();
    let case = Case::new(&server.base_url(), &preset);
    let (observed, _) = case.resolve(&[
        (KEY_ENV, FAKE_KEY),
        ("COMMANDAGENT_RUN_BUDGET", "issue1677"),
    ]);
    assert_eq!(observed["outcome"], "run budget selected");
    assert!(server.seen().is_empty(), "{:?}", server.seen());
}

fn negotiation_check(output: &Output) -> Value {
    let (stdout, stderr) = text(output);
    let report: Value =
        serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("doctor: {stdout}\n{stderr}"));
    report["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|check| check["id"] == "provider.commandinfer.negotiation")
        .expect("negotiation check")
        .clone()
}

#[test]
fn doctor_reports_the_skipped_probe_as_a_pass() {
    let server = KeyedServer::start();
    let case = Case::new(&server.base_url(), &format!("{KEYED}{PINNED}"));
    let cwd = case.workspace.to_string_lossy().into_owned();
    let output = case
        .command(Path::new(env!("CARGO_BIN_EXE_commandagent")))
        .args(["--cwd", &cwd, "--doctor", "--json"])
        .env(KEY_ENV, FAKE_KEY)
        .output()
        .expect("doctor runs");
    let (stdout, stderr) = text(&output);
    assert!(!stdout.contains(FAKE_KEY) && !stderr.contains(FAKE_KEY));
    assert!(!stderr.contains(NEGOTIATION_WARNING), "{stderr}");
    let check = negotiation_check(&output);
    assert_eq!(check["status"], "pass", "{check}");
    assert_eq!(check["details"]["probe_skipped"], true, "{check}");
    assert_eq!(check["details"]["negotiated"], false, "{check}");
    assert!(check["remediation"].is_null(), "{check}");
    assert!(
        check["message"].as_str().unwrap().contains("probe skipped"),
        "{check}"
    );
    // The doctor's own model listing still runs, and it carries the key.
    assert!(
        server.seen().iter().all(|(_, keyed)| *keyed),
        "{:?}",
        server.seen()
    );
}
