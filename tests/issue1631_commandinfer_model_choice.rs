//! Issue #1631 (stage 1): a model chosen for a role — by preset, flag, or
//! inherited from one, including a `/model` choice — is never replaced by the
//! first served model for planning or classification. When nothing is chosen,
//! the automatic first served model is kept. Fake loopback servers only.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use clap::Parser;
use commandagent::cli::Cli;
use commandagent::config::{Config, ProviderRole, cold_start};
use commandagent::provider_call::{
    ProviderCallOverrides, ProviderCallScope, ProviderChatRequest, chat_with_cancel,
    chat_with_cancel_and_response_limit_and_overrides,
};
use commandagent::providers::client_from_config;
use commandagent::state::ConversationMessage;

const FIRST_SERVED: &str = "first-served";
const CHOSEN_EXECUTOR: &str = "chosen-executor";
const CHOSEN_PLANNER: &str = "chosen-planner";
const CHOSEN_CLASSIFIER: &str = "chosen-classifier";

const FIRST_SERVED_MAX_MODEL_LEN: usize = 32_768;
const CHOSEN_MAX_MODEL_LEN: usize = 65_536;
const FIRST_SERVED_BUDGET: usize = 24_576;
const CHOSEN_BUDGET: usize = 57_344;

#[derive(Clone, Copy)]
enum ServerMode {
    Normal,
    ProbeNotFoundThenOk,
    ColdStartBusyThenReady,
}

struct FakeProvider {
    port: u16,
    stop: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<String>>>,
    handle: Option<JoinHandle<()>>,
}

impl FakeProvider {
    fn start(mode: ServerMode) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake provider");
        let port = listener.local_addr().expect("fake provider address").port();
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop_thread = Arc::clone(&stop);
        let requests_thread = Arc::clone(&requests);
        let model_list_reads = Arc::new(AtomicUsize::new(0));
        let handle = std::thread::spawn(move || {
            while !stop_thread.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).expect("blocking stream");
                        let request = read_request(&mut stream);
                        requests_thread
                            .lock()
                            .expect("requests lock")
                            .push(request.clone());
                        let (status, body) = reply_for(mode, &model_list_reads, &request);
                        let response = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        stream
                            .write_all(response.as_bytes())
                            .expect("write fake response");
                        stream.flush().expect("flush fake response");
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(error) => panic!("fake provider accept failed: {error}"),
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

    fn request_count(&self) -> usize {
        self.requests.lock().expect("requests lock").len()
    }

    fn post_models_since(&self, from: usize) -> Vec<String> {
        self.requests
            .lock()
            .expect("requests lock")
            .iter()
            .skip(from)
            .filter_map(|request| post_model(request))
            .collect()
    }
}

impl Drop for FakeProvider {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take()
            && handle.join().is_err()
            && !std::thread::panicking()
        {
            panic!("fake provider thread panicked");
        }
    }
}

fn read_request(stream: &mut std::net::TcpStream) -> String {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 8192];
    let header_end = loop {
        if let Some(position) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break position + 4;
        }
        match stream.read(&mut buffer) {
            Ok(0) => panic!(
                "fake provider received EOF before request headers: {:?}",
                String::from_utf8_lossy(&bytes)
            ),
            Ok(read) => bytes.extend_from_slice(&buffer[..read]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => panic!("fake provider header read failed: {error}"),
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
                "fake provider received EOF before complete body: expected {total} bytes, got {}",
                bytes.len()
            ),
            Ok(read) => bytes.extend_from_slice(&buffer[..read]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => panic!("fake provider body read failed: {error}"),
        }
    }
    String::from_utf8_lossy(&bytes).to_string()
}

fn post_model(request: &str) -> Option<String> {
    if !request.starts_with("POST /v1/chat/completions ") {
        return None;
    }
    let (_, body) = request.split_once("\r\n\r\n")?;
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    value.get("model")?.as_str().map(str::to_string)
}

fn models_body() -> String {
    serde_json::json!({
        "object": "list",
        "data": [
            { "id": FIRST_SERVED, "max_model_len": FIRST_SERVED_MAX_MODEL_LEN },
            { "id": CHOSEN_EXECUTOR, "max_model_len": CHOSEN_MAX_MODEL_LEN },
            { "id": CHOSEN_PLANNER, "max_model_len": CHOSEN_MAX_MODEL_LEN },
            { "id": CHOSEN_CLASSIFIER, "max_model_len": CHOSEN_MAX_MODEL_LEN },
        ]
    })
    .to_string()
}

fn reply_for(
    mode: ServerMode,
    model_list_reads: &Arc<AtomicUsize>,
    request: &str,
) -> (&'static str, String) {
    if request.starts_with("GET /v1/models ") {
        let read = model_list_reads.fetch_add(1, Ordering::SeqCst) + 1;
        return match mode {
            ServerMode::Normal => ("200 OK", models_body()),
            ServerMode::ProbeNotFoundThenOk => {
                if read == 1 {
                    ("404 Not Found", r#"{"error":"not ready"}"#.to_string())
                } else {
                    ("200 OK", models_body())
                }
            }
            ServerMode::ColdStartBusyThenReady => {
                if read <= 2 {
                    (
                        "503 Service Unavailable",
                        r#"{"error":"warming"}"#.to_string(),
                    )
                } else {
                    ("200 OK", models_body())
                }
            }
        };
    }
    if request.starts_with("POST /v1/chat/completions ") {
        return (
            "200 OK",
            r#"{"id":"chatcmpl-1","model":"served","choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":2,"completion_tokens":1}}"#.to_string(),
        );
    }
    ("404 Not Found", "{}".to_string())
}

struct Row {
    name: &'static str,
    preset_extra: &'static str,
    cli: &'static [&'static str],
    mode: ServerMode,
    /// Sent model for executor, planner and classifier respectively.
    expected_sent: [&'static str; 3],
    /// Resolved field sources for executor, planner and classifier.
    expected_sources: [&'static str; 3],
    /// `cold_start::renegotiate_default_model` for each role.
    expected_renegotiate: [bool; 3],
    expected_budget: Option<(usize, &'static str)>,
    /// When true, apply the config state a `/model <id>` choice produces.
    apply_model_transition: bool,
}

fn rows() -> Vec<Row> {
    vec![
        Row {
            name: "nothing chosen, probe succeeds",
            preset_extra: "",
            cli: &[],
            mode: ServerMode::Normal,
            expected_sent: [FIRST_SERVED, FIRST_SERVED, FIRST_SERVED],
            expected_sources: [
                "commandinfer:negotiated",
                "commandinfer:negotiated",
                "commandinfer:negotiated",
            ],
            expected_renegotiate: [false, false, false],
            expected_budget: Some((FIRST_SERVED_BUDGET, FIRST_SERVED)),
            apply_model_transition: false,
        },
        Row {
            name: "nothing chosen, startup probe fails once then server is ready",
            preset_extra: "",
            cli: &[],
            mode: ServerMode::ProbeNotFoundThenOk,
            expected_sent: [FIRST_SERVED, FIRST_SERVED, FIRST_SERVED],
            expected_sources: ["default", "default", "default:planner"],
            expected_renegotiate: [true, true, true],
            expected_budget: None,
            apply_model_transition: false,
        },
        Row {
            name: "nothing chosen, cold start then first served model",
            preset_extra: "cold_start_timeout_secs = 5\n",
            cli: &[],
            mode: ServerMode::ColdStartBusyThenReady,
            expected_sent: [FIRST_SERVED, FIRST_SERVED, FIRST_SERVED],
            expected_sources: ["default", "default", "default:planner"],
            expected_renegotiate: [true, true, true],
            expected_budget: None,
            apply_model_transition: false,
        },
        Row {
            name: "preset model only (planner and classifier inherit)",
            preset_extra: "model = \"chosen-executor\"\n",
            cli: &[],
            mode: ServerMode::Normal,
            expected_sent: [CHOSEN_EXECUTOR, CHOSEN_EXECUTOR, CHOSEN_EXECUTOR],
            expected_sources: ["preset:ci", "default", "default:planner"],
            expected_renegotiate: [false, false, false],
            expected_budget: Some((CHOSEN_BUDGET, CHOSEN_EXECUTOR)),
            apply_model_transition: false,
        },
        Row {
            name: "flag model (planner and classifier inherit)",
            preset_extra: "",
            cli: &["--model", "chosen-executor"],
            mode: ServerMode::Normal,
            expected_sent: [CHOSEN_EXECUTOR, CHOSEN_EXECUTOR, CHOSEN_EXECUTOR],
            expected_sources: ["flag", "default", "default:planner"],
            expected_renegotiate: [false, false, false],
            expected_budget: Some((CHOSEN_BUDGET, CHOSEN_EXECUTOR)),
            apply_model_transition: false,
        },
        Row {
            name: "flag model and flag planner model (classifier inherits planner)",
            preset_extra: "",
            cli: &[
                "--model",
                "chosen-executor",
                "--planner-model",
                "chosen-planner",
            ],
            mode: ServerMode::Normal,
            expected_sent: [CHOSEN_EXECUTOR, CHOSEN_PLANNER, CHOSEN_PLANNER],
            expected_sources: ["flag", "flag", "default:planner"],
            expected_renegotiate: [false, false, false],
            expected_budget: Some((CHOSEN_BUDGET, CHOSEN_EXECUTOR)),
            apply_model_transition: false,
        },
        Row {
            name: "preset model and preset planner model (classifier inherits planner)",
            preset_extra: "model = \"chosen-executor\"\nplanner_model = \"chosen-planner\"\n",
            cli: &[],
            mode: ServerMode::Normal,
            expected_sent: [CHOSEN_EXECUTOR, CHOSEN_PLANNER, CHOSEN_PLANNER],
            expected_sources: ["preset:ci", "preset:ci", "default:planner"],
            expected_renegotiate: [false, false, false],
            expected_budget: Some((CHOSEN_BUDGET, CHOSEN_EXECUTOR)),
            apply_model_transition: false,
        },
        Row {
            name: "preset model, planner model and explicit classifier model",
            preset_extra: "model = \"chosen-executor\"\nplanner_model = \"chosen-planner\"\nclassifier_model = \"chosen-classifier\"\n",
            cli: &[],
            mode: ServerMode::Normal,
            expected_sent: [CHOSEN_EXECUTOR, CHOSEN_PLANNER, CHOSEN_CLASSIFIER],
            expected_sources: ["preset:ci", "preset:ci", "preset:ci"],
            expected_renegotiate: [false, false, false],
            expected_budget: Some((CHOSEN_BUDGET, CHOSEN_EXECUTOR)),
            apply_model_transition: false,
        },
        Row {
            name: "preset classifier model only (executor and planner stay unconfigured)",
            preset_extra: "classifier_model = \"chosen-classifier\"\n",
            cli: &[],
            mode: ServerMode::Normal,
            expected_sent: [FIRST_SERVED, FIRST_SERVED, CHOSEN_CLASSIFIER],
            expected_sources: [
                "commandinfer:negotiated",
                "commandinfer:negotiated",
                "preset:ci",
            ],
            expected_renegotiate: [false, false, false],
            expected_budget: Some((FIRST_SERVED_BUDGET, FIRST_SERVED)),
            apply_model_transition: false,
        },
        Row {
            name: "preset planner model only (executor stays unconfigured)",
            preset_extra: "planner_model = \"chosen-planner\"\n",
            cli: &[],
            mode: ServerMode::Normal,
            expected_sent: [FIRST_SERVED, CHOSEN_PLANNER, CHOSEN_PLANNER],
            expected_sources: ["commandinfer:negotiated", "preset:ci", "default:planner"],
            expected_renegotiate: [false, false, false],
            expected_budget: Some((FIRST_SERVED_BUDGET, FIRST_SERVED)),
            apply_model_transition: false,
        },
        Row {
            name: "flag planner model only (executor stays unconfigured)",
            preset_extra: "",
            cli: &["--planner-model", "chosen-planner"],
            mode: ServerMode::Normal,
            expected_sent: [FIRST_SERVED, CHOSEN_PLANNER, CHOSEN_PLANNER],
            expected_sources: ["commandinfer:negotiated", "flag", "default:planner"],
            expected_renegotiate: [false, false, false],
            expected_budget: Some((FIRST_SERVED_BUDGET, FIRST_SERVED)),
            apply_model_transition: false,
        },
        Row {
            name: "/model chosen state (executor and inherited roles)",
            preset_extra: "",
            cli: &[],
            mode: ServerMode::Normal,
            expected_sent: [CHOSEN_EXECUTOR, CHOSEN_EXECUTOR, CHOSEN_EXECUTOR],
            expected_sources: ["repl", "repl:inherited", "repl:inherited"],
            expected_renegotiate: [false, false, false],
            expected_budget: None,
            apply_model_transition: true,
        },
    ]
}

fn commandinfer_preset(base_url: &str, extra: &str) -> String {
    format!(
        "default_preset = \"ci\"\n\n[preset.ci]\nprovider = \"commandinfer\"\nbase_url = \"{base_url}\"\n{extra}"
    )
}

fn write_preset(dir: &Path, body: &str) {
    std::fs::create_dir_all(dir.join(".commandagent")).expect("preset directory");
    std::fs::write(dir.join(".commandagent/config.toml"), body).expect("preset file");
}

fn resolve_config(workspace: &Path, base_url: &str, row: &Row) -> Config {
    write_preset(workspace, &commandinfer_preset(base_url, row.preset_extra));
    let cwd = workspace.to_string_lossy().to_string();
    let state = workspace.join("state");
    std::fs::create_dir_all(&state).expect("state directory");
    let state = state.to_string_lossy().to_string();
    let mut args: Vec<String> = vec![
        "commandagent".to_string(),
        "--cwd".to_string(),
        cwd,
        "--state-dir".to_string(),
        state,
    ];
    args.extend(row.cli.iter().map(|arg| arg.to_string()));
    Config::from_cli(Cli::parse_from(args))
        .unwrap_or_else(|error| panic!("config resolution for `{}` failed: {error:#}", row.name))
}

fn apply_model_state(config: &mut Config) {
    config.model = CHOSEN_EXECUTOR.to_string();
    config.planner_model = CHOSEN_EXECUTOR.to_string();
    config.classifier_model = CHOSEN_EXECUTOR.to_string();
    config.field_sources.model = "repl".to_string();
    config.field_sources.planner_model = "repl:inherited".to_string();
    config.field_sources.classifier_model = "repl:inherited".to_string();
}

fn call_role(config: &Config, provider: &FakeProvider, role: ProviderRole, row: &str) -> String {
    let before = provider.request_count();
    let messages = vec![ConversationMessage::user("hello")];
    let outcome = match role {
        ProviderRole::Executor => {
            let mut client = client_from_config(config, false).expect("executor client");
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
                || false,
            )
        }
        ProviderRole::Planner => {
            let mut client = client_from_config(config, true).expect("planner client");
            chat_with_cancel(
                client.as_mut(),
                config,
                ProviderChatRequest {
                    scope: ProviderCallScope::PlannerStep,
                    model: &config.planner_model,
                    messages: &messages,
                    tools: &[],
                    native_tools_enabled: false,
                },
                || false,
            )
        }
        ProviderRole::Classifier => {
            let mut client =
                client_from_config(config, true).expect("planner client for classifier call");
            chat_with_cancel_and_response_limit_and_overrides(
                client.as_mut(),
                config,
                ProviderChatRequest {
                    scope: ProviderCallScope::PlannerStep,
                    model: &config.classifier_model,
                    messages: &messages,
                    tools: &[],
                    native_tools_enabled: false,
                },
                || false,
                512,
                ProviderCallOverrides::gate_one_classifier(config),
            )
        }
    };
    if let Err(error) = outcome.result {
        panic!("`{row}` {role:?} call failed: {error:#}");
    }
    let models = provider.post_models_since(before);
    assert_eq!(
        models.len(),
        1,
        "`{row}` {role:?} sent {} chat requests: {models:?}",
        models.len()
    );
    models.into_iter().next().expect("chat model")
}

#[test]
fn role_choice_sends_and_keeps_the_chosen_model() {
    let root = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("test root");
    let table = rows();
    for (index, row) in table.iter().enumerate() {
        let workspace = root.path().join(format!("row-{index}"));
        let home = workspace.join("home");
        std::fs::create_dir_all(&home).expect("fake home");
        let events = workspace.join("events.jsonl");
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", "role_choice_child", "--nocapture"])
            .env_clear()
            .env("HOME", &home)
            .env("COMMANDAGENT_EVAL_EVENTS", &events)
            .env("ISSUE1631_ROW", index.to_string())
            .env("ISSUE1631_WORKSPACE", &workspace)
            .output()
            .expect("spawn row child");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "`{}` child failed:\n{stdout}\n{stderr}",
            row.name
        );
    }
}

#[test]
fn role_choice_child() {
    let Ok(index) = std::env::var("ISSUE1631_ROW") else {
        return;
    };
    let index: usize = index.parse().expect("row index");
    let workspace =
        std::path::PathBuf::from(std::env::var("ISSUE1631_WORKSPACE").expect("row workspace"));
    let row = rows().into_iter().nth(index).expect("row index in range");
    let provider = FakeProvider::start(row.mode);
    std::fs::create_dir_all(&workspace).expect("row workspace");
    let mut config = resolve_config(&workspace, &provider.base_url(), &row);
    if row.apply_model_transition {
        apply_model_state(&mut config);
    }

    let roles = [
        ProviderRole::Executor,
        ProviderRole::Planner,
        ProviderRole::Classifier,
    ];
    let sources = [
        config.field_sources.model.as_str(),
        config.field_sources.planner_model.as_str(),
        config.field_sources.classifier_model.as_str(),
    ];
    assert_eq!(
        sources, row.expected_sources,
        "`{}` resolved sources",
        row.name
    );
    for (position, role) in roles.iter().enumerate() {
        assert_eq!(
            cold_start::renegotiate_default_model(&config, *role),
            row.expected_renegotiate[position],
            "`{}` {role:?} default-model renegotiation",
            row.name
        );
    }
    if let Some((budget, max_model_len_model)) = row.expected_budget {
        let status = &config
            .openai_compatible
            .as_ref()
            .expect("commandinfer compatible config")
            .commandinfer;
        assert_eq!(
            config.context_budget, budget,
            "`{}` context budget",
            row.name
        );
        assert_eq!(
            status.max_model_len_model.as_deref(),
            Some(max_model_len_model),
            "`{}` budget model",
            row.name
        );
    }

    for (position, role) in roles.iter().enumerate() {
        let sent = call_role(&config, &provider, *role, row.name);
        assert_eq!(
            sent, row.expected_sent[position],
            "`{}` {role:?} sent model",
            row.name
        );
    }
}
