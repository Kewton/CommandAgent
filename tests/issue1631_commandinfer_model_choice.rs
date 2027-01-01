//! Issue #1631 (stage 1): a model chosen for a role — by preset, flag, or
//! inherited from one, including a `/model` choice — is never replaced by the
//! first served model for planning or classification. When nothing is chosen,
//! the automatic first served model is kept. Fake loopback servers only.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use clap::Parser;
use commandagent::cli::Cli;
use commandagent::config::{Config, DEFAULT_MODEL, ProviderRole, cold_start};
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
enum UnusableRead {
    NotFound,
    ServerError,
    EmptyList,
}

#[derive(Clone, Copy)]
enum ServerMode {
    Normal,
    /// Ready from the first read and serving only the built-in default model,
    /// so a refused action's summary matches a never-ready server's.
    ServingDefaultModel,
    ProbeNotFoundThenOk,
    ProbeNotFoundThenOkPlan,
    ColdStartBusyThenReady,
    Always503,
    /// Unready for the first `unusable_reads` model-list reads, and refuses a
    /// chat request for a model it does not serve with 404.
    ServedModelsOnly {
        unusable_reads: usize,
    },
    /// The first `unusable_reads` `/v1/models` reads fail as `kind`; later reads
    /// succeed, so a client that reads again sees the first served model.
    UnusableReadsThenOkPlan {
        kind: UnusableRead,
        unusable_reads: usize,
    },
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
                        let (status, headers, body) = reply_for(mode, &model_list_reads, &request);
                        let mut response = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
                            body.len()
                        );
                        for (name, value) in headers {
                            response.push_str(&format!("{name}: {value}\r\n"));
                        }
                        response.push_str("Connection: close\r\n\r\n");
                        response.push_str(&body);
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

    fn get_count(&self) -> usize {
        self.requests
            .lock()
            .expect("requests lock")
            .iter()
            .filter(|request| request.starts_with("GET /v1/models "))
            .count()
    }

    fn post_count(&self) -> usize {
        self.requests
            .lock()
            .expect("requests lock")
            .iter()
            .filter(|request| request.starts_with("POST /v1/chat/completions "))
            .count()
    }

    fn wait_for_get_count(&self, count: usize, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while self.get_count() < count {
            assert!(
                Instant::now() < deadline,
                "fake provider never saw {count} model-list reads (saw {})",
                self.get_count()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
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

fn chat_reply(content: &str) -> String {
    serde_json::json!({
        "id": "chatcmpl-1",
        "model": "served",
        "choices": [{ "message": { "content": content } }],
        "usage": { "prompt_tokens": 2, "completion_tokens": 1 }
    })
    .to_string()
}

fn step_plan_json() -> &'static str {
    r#"{"goal":"test","steps":[{"id":"s1","kind":"report","instruction":"say done","expected_paths":[],"verify":[],"expected_result":"pass"}]}"#
}

fn reply_for(
    mode: ServerMode,
    model_list_reads: &Arc<AtomicUsize>,
    request: &str,
) -> (&'static str, Vec<(&'static str, String)>, String) {
    if request.starts_with("GET /v1/models ") {
        let read = model_list_reads.fetch_add(1, Ordering::SeqCst) + 1;
        return match mode {
            ServerMode::Normal => ("200 OK", Vec::new(), models_body()),
            ServerMode::ServingDefaultModel => (
                "200 OK",
                Vec::new(),
                serde_json::json!({
                    "object": "list",
                    "data": [{ "id": DEFAULT_MODEL }]
                })
                .to_string(),
            ),
            ServerMode::ProbeNotFoundThenOk | ServerMode::ProbeNotFoundThenOkPlan => {
                if read == 1 {
                    (
                        "404 Not Found",
                        Vec::new(),
                        r#"{"error":"not ready"}"#.to_string(),
                    )
                } else {
                    ("200 OK", Vec::new(), models_body())
                }
            }
            ServerMode::ColdStartBusyThenReady => {
                if read <= 2 {
                    (
                        "503 Service Unavailable",
                        Vec::new(),
                        r#"{"error":"warming"}"#.to_string(),
                    )
                } else {
                    ("200 OK", Vec::new(), models_body())
                }
            }
            ServerMode::Always503 => (
                "503 Service Unavailable",
                vec![("Retry-After", "10".to_string())],
                r#"{"error":"warming"}"#.to_string(),
            ),
            ServerMode::ServedModelsOnly { unusable_reads } => {
                if read <= unusable_reads {
                    (
                        "404 Not Found",
                        Vec::new(),
                        r#"{"error":"not ready"}"#.to_string(),
                    )
                } else {
                    ("200 OK", Vec::new(), models_body())
                }
            }
            ServerMode::UnusableReadsThenOkPlan {
                kind,
                unusable_reads,
            } => {
                if read <= unusable_reads {
                    match kind {
                        UnusableRead::NotFound => (
                            "404 Not Found",
                            Vec::new(),
                            r#"{"error":"not found"}"#.to_string(),
                        ),
                        UnusableRead::ServerError => (
                            "500 Internal Server Error",
                            Vec::new(),
                            r#"{"error":"server error"}"#.to_string(),
                        ),
                        UnusableRead::EmptyList => (
                            "200 OK",
                            Vec::new(),
                            r#"{"object":"list","data":[]}"#.to_string(),
                        ),
                    }
                } else {
                    ("200 OK", Vec::new(), models_body())
                }
            }
        };
    }
    if request.starts_with("POST /v1/chat/completions ") {
        if matches!(mode, ServerMode::ServedModelsOnly { .. })
            && post_model(request).is_none_or(|model| !models_body().contains(&model))
        {
            return (
                "404 Not Found",
                Vec::new(),
                r#"{"error":"model not found"}"#.to_string(),
            );
        }
        let content = match mode {
            ServerMode::ProbeNotFoundThenOkPlan
            | ServerMode::ServedModelsOnly { .. }
            | ServerMode::UnusableReadsThenOkPlan { .. } => step_plan_json(),
            _ => "ok",
        };
        return ("200 OK", Vec::new(), chat_reply(content));
    }
    ("404 Not Found", Vec::new(), "{}".to_string())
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

struct CaseDirs {
    root: PathBuf,
    _root_dir: tempfile::TempDir,
    workspace: PathBuf,
    home: PathBuf,
    state: PathBuf,
    events: PathBuf,
}

fn case_dirs(prefix: &str) -> CaseDirs {
    let root_dir = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .expect("case root");
    let root = root_dir.path().to_path_buf();
    let workspace = root.join("workspace");
    let home = root.join("home");
    let state = root.join("state");
    for dir in [&workspace, &home, &state] {
        std::fs::create_dir_all(dir).expect("case dir");
    }
    let events = root.join("events.jsonl");
    CaseDirs {
        root,
        _root_dir: root_dir,
        workspace,
        home,
        state,
        events,
    }
}

fn commandagent(case: &CaseDirs, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_commandagent"));
    command
        .env_clear()
        .env("HOME", &case.home)
        .env("TMPDIR", &case.root)
        .env("COMMANDAGENT_EVAL_EVENTS", &case.events)
        .arg("--cwd")
        .arg(&case.workspace)
        .arg("--state-dir")
        .arg(&case.state)
        .arg("--yes")
        .arg("--no-footer");
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    command.args(args);
    command
}

fn read_events(path: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).expect("event json"))
        .collect()
}

fn last_json_line(stdout: &str) -> serde_json::Value {
    let line = stdout
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .expect("summary line");
    serde_json::from_str(line).unwrap_or_else(|error| {
        panic!("last stdout line is not JSON ({error}): {line}");
    })
}

fn refused_loopback_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("reserve refused port");
    let port = listener.local_addr().expect("address").port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

#[test]
fn headless_unconfigured_plan_reads_once_before_dispatch_and_shows_first_served() {
    let case = case_dirs("issue1631-headless-unconfigured-");
    let provider = FakeProvider::start(ServerMode::ProbeNotFoundThenOkPlan);
    write_preset(
        &case.workspace,
        &commandinfer_preset(&provider.base_url(), "cold_start_timeout_secs = 2\n"),
    );
    let output = commandagent(&case, &["--summary-json", "--plan-steps", "test"])
        .output()
        .expect("run plan-steps");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stdout={stdout}\nstderr={stderr}");
    assert_eq!(
        provider.get_count(),
        2,
        "startup probe plus one /v1/models read before dispatch"
    );
    assert_eq!(
        provider.post_models_since(0),
        vec![FIRST_SERVED.to_string()]
    );
    assert!(
        stdout.contains(FIRST_SERVED),
        "progress/result did not show the sent model:\n{stdout}"
    );
    let summary = last_json_line(&stdout);
    assert_eq!(
        summary["model_metadata"]["executor_model"], FIRST_SERVED,
        "{summary}"
    );
    assert_eq!(
        summary["model_metadata"]["planner_model"], FIRST_SERVED,
        "{summary}"
    );
}

#[test]
fn headless_chosen_plan_does_not_read_the_model_list() {
    let case = case_dirs("issue1631-headless-chosen-");
    let provider = FakeProvider::start(ServerMode::ProbeNotFoundThenOkPlan);
    write_preset(
        &case.workspace,
        &commandinfer_preset(&provider.base_url(), "model = \"chosen-executor\"\n"),
    );
    let output = commandagent(&case, &["--summary-json", "--plan-steps", "test"])
        .output()
        .expect("run plan-steps");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stdout={stdout}\nstderr={stderr}");
    assert_eq!(
        provider.get_count(),
        1,
        "only the startup probe; a chosen model triggers no resolution read"
    );
    assert_eq!(
        provider.post_models_since(0),
        vec![CHOSEN_EXECUTOR.to_string()]
    );
    let summary = last_json_line(&stdout);
    assert_eq!(
        summary["model_metadata"]["planner_model"], CHOSEN_EXECUTOR,
        "{summary}"
    );
}

#[test]
fn headless_unusable_before_display_read_keeps_summary_and_sent_model_equal() {
    for (label, kind) in [
        ("404", UnusableRead::NotFound),
        ("500", UnusableRead::ServerError),
        ("empty", UnusableRead::EmptyList),
    ] {
        let case = case_dirs(&format!("issue1631-headless-unusable-{label}-"));
        let provider = FakeProvider::start(ServerMode::UnusableReadsThenOkPlan {
            kind,
            unusable_reads: 2,
        });
        write_preset(
            &case.workspace,
            &commandinfer_preset(&provider.base_url(), "cold_start_timeout_secs = 2\n"),
        );
        let output = commandagent(&case, &["--summary-json", "--plan-steps", "test"])
            .output()
            .expect("run plan-steps");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "{label}: stdout={stdout}\nstderr={stderr}"
        );
        assert_eq!(
            provider.get_count(),
            2,
            "{label}: startup probe plus one read before display; no client may read the list again"
        );
        assert_eq!(
            provider.post_models_since(0),
            vec![DEFAULT_MODEL.to_string()],
            "{label}: the sent model must equal the shown model"
        );
        let summary = last_json_line(&stdout);
        assert_eq!(
            summary["model_metadata"]["executor_model"], DEFAULT_MODEL,
            "{label}: {summary}"
        );
        assert_eq!(
            summary["model_metadata"]["planner_model"], DEFAULT_MODEL,
            "{label}: {summary}"
        );
    }
}

fn error_line(stderr: &str) -> String {
    stderr
        .lines()
        .find(|line| line.starts_with("error: "))
        .unwrap_or_else(|| panic!("no error line in stderr:\n{stderr}"))
        .to_string()
}

fn event_names(events: &[serde_json::Value]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| event["event"].as_str().map(str::to_string))
        .collect()
}

fn summary_without_run_identity(mut summary: serde_json::Value) -> serde_json::Value {
    if let Some(object) = summary.as_object_mut() {
        for key in [
            "run_id",
            "events_path",
            "artifacts_dir",
            "acceptance_sheet_path",
            "duration_secs",
        ] {
            object.remove(key);
        }
    }
    summary
}

fn run_missing_plan(
    case: &CaseDirs,
    provider: &FakeProvider,
    flag: &str,
) -> (
    std::process::Output,
    Vec<serde_json::Value>,
    serde_json::Value,
    String,
) {
    write_preset(
        &case.workspace,
        &commandinfer_preset(&provider.base_url(), "cold_start_timeout_secs = 1\n"),
    );
    let output = commandagent(case, &["--summary-json", flag, "missing.json"])
        .output()
        .expect("run missing plan");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let events = read_events(&case.events);
    let summary = last_json_line(&stdout);
    (output, events, summary, error_line(&stderr))
}

#[test]
fn headless_refused_plan_path_skips_the_model_wait_and_matches_a_ready_server() {
    for (label, flag) in [
        ("run-plan", "--run-plan"),
        ("run-ultra-plan", "--run-ultra-plan"),
    ] {
        let never_case = case_dirs(&format!("issue1631-{label}-refused-never-"));
        let never_provider = FakeProvider::start(ServerMode::Always503);
        let (never_output, never_events, never_summary, never_error) =
            run_missing_plan(&never_case, &never_provider, flag);
        assert_eq!(
            never_provider.get_count(),
            1,
            "{label}: only the start read; a refused path must skip the model wait"
        );
        assert_eq!(never_provider.post_count(), 0, "{label}");
        assert_eq!(never_output.status.code(), Some(1), "{label}");
        assert!(
            never_error.contains("path does not exist: missing.json"),
            "{label}: {never_error}"
        );

        let ready_case = case_dirs(&format!("issue1631-{label}-refused-ready-"));
        let ready_provider = FakeProvider::start(ServerMode::ServingDefaultModel);
        let (ready_output, ready_events, ready_summary, ready_error) =
            run_missing_plan(&ready_case, &ready_provider, flag);
        assert_eq!(
            ready_provider.get_count(),
            1,
            "{label}: only the start read with a ready server"
        );
        assert_eq!(ready_provider.post_count(), 0, "{label}");
        assert_eq!(ready_output.status.code(), Some(1), "{label}");

        assert_eq!(never_error, ready_error, "{label}: refusal text");
        assert_eq!(
            event_names(&never_events),
            event_names(&ready_events),
            "{label}: event names in order"
        );
        assert!(
            event_names(&never_events).contains(&"run_start".to_string()),
            "{label}: {:?}",
            event_names(&never_events)
        );
        assert_eq!(
            summary_without_run_identity(never_summary),
            summary_without_run_identity(ready_summary),
            "{label}: summary"
        );
    }
}

#[test]
fn headless_refused_plan_paths_cover_outside_and_invalid_paths_without_waiting() {
    for (label, flag) in [
        ("run-plan", "--run-plan"),
        ("run-ultra-plan", "--run-ultra-plan"),
    ] {
        for (kind, expected) in [
            ("outside", "plan path escapes workspace"),
            ("invalid", "path may not contain .."),
        ] {
            let case = case_dirs(&format!("issue1631-{label}-refused-{kind}-"));
            let outside = case.root.join("outside-plan.yaml");
            std::fs::write(&outside, "goal: outside\n").expect("outside plan");
            let input = if kind == "outside" {
                outside.to_string_lossy().into_owned()
            } else {
                "../outside-plan.yaml".to_string()
            };
            let provider = FakeProvider::start(ServerMode::Always503);
            write_preset(
                &case.workspace,
                &commandinfer_preset(&provider.base_url(), "cold_start_timeout_secs = 1\n"),
            );
            let output = commandagent(&case, &[flag, input.as_str()])
                .output()
                .expect("run refused plan");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{label} {kind}: {stderr}");
            assert_eq!(
                provider.get_count(),
                1,
                "{label} {kind}: only the start read; a refused path must skip the model wait"
            );
            assert_eq!(provider.post_count(), 0, "{label} {kind}");
            assert!(
                error_line(&stderr).contains(expected),
                "{label} {kind}: {stderr}"
            );
        }
    }
}

#[test]
fn headless_wait_exhaustion_keeps_run_stop_summary_and_no_dispatch() {
    let case = case_dirs("issue1631-headless-exhausted-");
    let provider = FakeProvider::start(ServerMode::Always503);
    write_preset(
        &case.workspace,
        &commandinfer_preset(&provider.base_url(), "cold_start_timeout_secs = 1\n"),
    );
    let output = commandagent(&case, &["--summary-json", "--prompt", "hello"])
        .output()
        .expect("run prompt");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout={stdout}\nstderr={stderr}"
    );

    let events = read_events(&case.events);
    let names: Vec<&str> = events
        .iter()
        .filter_map(|event| event["event"].as_str())
        .collect();
    assert!(names.contains(&"run_start"), "{names:?}");
    assert!(
        names.contains(&"provider_cold_start_exhausted"),
        "{names:?}"
    );
    assert!(
        !names.contains(&"provider_request"),
        "dispatch must not start a provider call: {names:?}"
    );
    assert!(
        !names.contains(&"loop_stop"),
        "dispatch must not enter the minimal loop: {names:?}"
    );
    let stop = events
        .iter()
        .find(|event| event["event"] == "tui_command_stop")
        .expect("run_stop event");
    assert_eq!(stop["ok"], false, "{stop}");
    assert_eq!(stop["status"], "failed", "{stop}");
    assert_eq!(stop["failure_kind"], "direct_cli_command_failed", "{stop}");
    assert_eq!(provider.post_count(), 0);

    let summary = last_json_line(&stdout);
    assert_eq!(summary["status"], "failed", "{summary}");
}

#[cfg(unix)]
#[test]
fn headless_sigint_during_model_wait_exits_130_with_interrupted_summary() {
    let case = case_dirs("issue1631-headless-sigint-");
    let provider = FakeProvider::start(ServerMode::Always503);
    write_preset(
        &case.workspace,
        &commandinfer_preset(&provider.base_url(), "cold_start_timeout_secs = 30\n"),
    );
    let mut child = commandagent(&case, &["--summary-json", "--prompt", "hello"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn prompt child");
    provider.wait_for_get_count(2, Duration::from_secs(10));
    assert!(child.try_wait().expect("child status").is_none());
    // SAFETY: the pid is this test's own child, still unreaped.
    let signal = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) };
    assert_eq!(signal, 0, "send SIGINT");
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().expect("child status") {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "commandagent did not exit after SIGINT"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    let output = child.wait_with_output().expect("wait with output");
    assert_eq!(status.code(), Some(130));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let summary = last_json_line(&stdout);
    assert_eq!(summary["status"], "interrupted", "{summary}");
    assert_eq!(summary["exit_code"], 130, "{summary}");
    assert_eq!(
        summary["stop_class"], "direct_cli_command_interrupted",
        "{summary}"
    );
    assert_eq!(provider.post_count(), 0);
}

#[cfg(unix)]
mod repl_pty {
    use super::*;
    use std::fs::File;
    use std::os::unix::io::FromRawFd;
    use std::os::unix::process::CommandExt;

    pub(super) const EN_WAIT_LINE: &str =
        "Waiting for the CommandInfer server's model list... Ctrl-C stops the wait.";
    pub(super) const EN_USED_UP_LINE: &str =
        "Cold-start wait is used up. Start the server, or choose a model with /model.";
    pub(super) const JA_WAIT_LINE: &str =
        "CommandInfer サーバーのモデル一覧を待機しています… Ctrl-C で待機を停止します。";
    pub(super) const JA_USED_UP_LINE: &str = "cold-start 待機が上限に達しました。サーバーを起動するか、/model でモデルを選択してください。";

    fn open_pty() -> (File, File) {
        // SAFETY: each call is checked, and each descriptor is owned by one File.
        unsafe {
            let master = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
            assert!(master >= 0, "posix_openpt failed");
            assert_eq!(libc::grantpt(master), 0);
            assert_eq!(libc::unlockpt(master), 0);
            let name = libc::ptsname(master);
            assert!(!name.is_null());
            let slave = libc::open(name, libc::O_RDWR | libc::O_NOCTTY);
            assert!(slave >= 0, "the new pseudo-terminal did not open");
            let size = libc::winsize {
                ws_row: 50,
                ws_col: 400,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            assert_eq!(libc::ioctl(master, libc::TIOCSWINSZ as _, &size), 0);
            (File::from_raw_fd(master), File::from_raw_fd(slave))
        }
    }

    pub(super) struct ReplPty {
        child: Child,
        writer: File,
        output: Arc<Mutex<Vec<u8>>>,
        stop: Arc<AtomicBool>,
    }

    impl Drop for ReplPty {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    impl ReplPty {
        pub(super) fn spawn(case: &CaseDirs, locale: &str) -> Self {
            Self::spawn_with(case, locale, &[])
        }

        pub(super) fn spawn_with(case: &CaseDirs, locale: &str, extra: &[&str]) -> Self {
            let (master, slave) = open_pty();
            let mut command = Command::new(env!("CARGO_BIN_EXE_commandagent"));
            command
                .env_clear()
                .env("HOME", &case.home)
                .env("TMPDIR", &case.root)
                .env("COMMANDAGENT_EVAL_EVENTS", &case.events)
                .env("TERM", "xterm")
                .arg("--cwd")
                .arg(&case.workspace)
                .arg("--state-dir")
                .arg(&case.state)
                .arg("--yes")
                .arg("--no-footer")
                .arg("--lang")
                .arg(locale)
                .args(extra)
                .stdin(Stdio::from(slave.try_clone().expect("pty slave stdin")))
                .stdout(Stdio::from(slave.try_clone().expect("pty slave stdout")))
                .stderr(Stdio::from(slave.try_clone().expect("pty slave stderr")));
            if let Some(path) = std::env::var_os("PATH") {
                command.env("PATH", path);
            }
            // SAFETY: only async-signal-safe calls, between fork and exec.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let child = command.spawn().expect("spawn repl pty child");
            drop(slave);
            let writer = master.try_clone().expect("pty master writer");
            let mut answers = writer.try_clone().expect("pty master answers");
            let mut reader = master;
            let output: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let thread_output = Arc::clone(&output);
            let thread_stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let mut chunk = [0_u8; 4096];
                let mut answered = 0;
                while !thread_stop.load(Ordering::SeqCst) {
                    let Ok(read) = reader.read(&mut chunk) else {
                        break;
                    };
                    if read == 0 {
                        break;
                    }
                    let mut output = thread_output.lock().expect("pty output lock");
                    output.extend_from_slice(&chunk[..read]);
                    let asked = output.windows(4).filter(|w| *w == b"\x1b[6n").count();
                    for _ in answered..asked {
                        let _ = answers.write_all(b"\x1b[1;1R");
                    }
                    answered = asked;
                }
            });
            let session = Self {
                child,
                writer,
                output,
                stop,
            };
            session.wait_for_text("commandagent> \r", 0, Duration::from_secs(20));
            session
        }

        pub(super) fn text(&self) -> String {
            String::from_utf8_lossy(&self.output.lock().expect("pty output lock")).into_owned()
        }

        pub(super) fn wait_for_text(&self, needle: &str, from: usize, timeout: Duration) -> usize {
            let deadline = Instant::now() + timeout;
            loop {
                let text = self.text();
                if let Some(found) = text.get(from..).and_then(|tail| tail.find(needle)) {
                    return from + found + needle.len();
                }
                assert!(
                    Instant::now() < deadline,
                    "no `{needle}` after byte {from} within {timeout:?}:\n{text}"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        pub(super) fn send(&mut self, bytes: &[u8]) {
            self.writer.write_all(bytes).expect("write pty input");
            self.writer.flush().expect("flush pty input");
        }

        pub(super) fn run_line(&mut self, line: &str, timeout: Duration) -> String {
            let from = self.text().len();
            self.send(line.as_bytes());
            self.send(b"\r");
            let end = self.wait_for_text("commandagent> \r", from, timeout);
            self.text()[from..end].to_string()
        }
    }

    #[test]
    fn repl_prompt_and_non_model_commands_stay_instant_without_a_server() {
        let case = case_dirs("issue1631-repl-refused-");
        write_preset(
            &case.workspace,
            &commandinfer_preset(&refused_loopback_url(), "cold_start_timeout_secs = 30\n"),
        );
        let mut repl = ReplPty::spawn(&case, "en");
        let help = repl.run_line("/help", Duration::from_secs(2));
        assert!(!help.trim().is_empty(), "{help}");
        let model = repl.run_line("/model", Duration::from_secs(2));
        assert!(
            model.contains("Model settings:"),
            "model segment={model:?}\nfull={:?}",
            repl.text()
        );
        let provider = repl.run_line("/provider", Duration::from_secs(2));
        assert!(provider.contains("Provider settings:"), "{provider}");
    }

    #[test]
    fn repl_wait_and_used_up_lines_are_localized() {
        for (locale, wait_line, used_up_line) in [
            ("en", EN_WAIT_LINE, EN_USED_UP_LINE),
            ("ja", JA_WAIT_LINE, JA_USED_UP_LINE),
        ] {
            let case = case_dirs(&format!("issue1631-repl-locale-{locale}-"));
            let provider = FakeProvider::start(ServerMode::Always503);
            write_preset(
                &case.workspace,
                &commandinfer_preset(&provider.base_url(), "cold_start_timeout_secs = 1\n"),
            );
            let mut repl = ReplPty::spawn(&case, locale);
            let segment = repl.run_line("hello", Duration::from_secs(10));
            assert!(
                segment.contains(wait_line),
                "{locale} waiting line missing:\n{segment}"
            );
            assert!(
                segment.contains(used_up_line),
                "{locale} used-up next-step line missing:\n{segment}"
            );
            assert!(
                !segment.contains("# Gate 1"),
                "{locale} exhaustion must not build a Gate 1 card:\n{segment}"
            );
            assert_eq!(provider.post_count(), 0);
        }
    }

    #[test]
    fn repl_interrupted_wait_returns_to_the_prompt() {
        let case = case_dirs("issue1631-repl-interrupt-");
        let provider = FakeProvider::start(ServerMode::Always503);
        write_preset(
            &case.workspace,
            &commandinfer_preset(&provider.base_url(), "cold_start_timeout_secs = 30\n"),
        );
        let mut repl = ReplPty::spawn(&case, "en");
        let mark = repl.text().len();
        repl.send(b"hello\r");
        repl.wait_for_text(EN_WAIT_LINE, mark, Duration::from_secs(3));
        let interrupt_at = Instant::now();
        repl.send(b"\x03");
        repl.wait_for_text("commandagent> \r", mark, Duration::from_secs(5));
        assert!(
            interrupt_at.elapsed() < Duration::from_secs(5),
            "interrupt took {:?}",
            interrupt_at.elapsed()
        );
        let text = repl.text();
        assert!(
            !text[mark..].contains("# Gate 1"),
            "interrupted wait must not build a Gate 1 card:\n{text}"
        );
        assert_eq!(provider.post_count(), 0);
    }

    fn file_len(path: &Path) -> usize {
        std::fs::metadata(path).map_or(0, |metadata| metadata.len() as usize)
    }

    fn read_after(path: &Path, from: usize) -> String {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        text.get(from..).unwrap_or_default().to_string()
    }

    fn gate_one_hash(text: &str) -> Option<String> {
        let start = text.find("sha256:")?;
        let hash: String = text[start..]
            .chars()
            .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == ':')
            .collect();
        (hash.len() == "sha256:".len() + 64).then_some(hash)
    }

    fn wait_for_gate_one_hash(path: &Path, from: usize, timeout: Duration) -> String {
        let deadline = Instant::now() + timeout;
        loop {
            let tail = read_after(path, from);
            if let Some(hash) = gate_one_hash(&tail) {
                return hash;
            }
            assert!(
                Instant::now() < deadline,
                "no Gate 1 hash after byte {from} in {} within {timeout:?}:\n{tail}",
                path.display()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn confirm_and_wait_for_prompt(repl: &mut ReplPty, hash: &str) -> usize {
        let before = repl.text().len();
        repl.send(format!("/confirm {hash}\r").as_bytes());
        repl.wait_for_text("commandagent> \r", before, Duration::from_secs(30));
        before
    }

    #[test]
    fn repl_unusable_before_display_read_keeps_card_and_sent_model_equal() {
        for (label, kind) in [
            ("404", UnusableRead::NotFound),
            ("500", UnusableRead::ServerError),
            ("empty", UnusableRead::EmptyList),
        ] {
            let case = case_dirs(&format!("issue1631-repl-unusable-{label}-"));
            let provider = FakeProvider::start(ServerMode::UnusableReadsThenOkPlan {
                kind,
                unusable_reads: 3,
            });
            write_preset(
                &case.workspace,
                &commandinfer_preset(&provider.base_url(), "cold_start_timeout_secs = 2\n"),
            );
            let mut repl = ReplPty::spawn(&case, "en");
            let transcript = case.state.join("boundary-transcript.md");
            assert_eq!(
                provider.get_count(),
                2,
                "{label}: config-resolution probe and the REPL startup visibility probe before the prompt"
            );

            let first_card = repl.run_line(
                "Create a CLI --pattern filter command",
                Duration::from_secs(20),
            );
            let first_hash = wait_for_gate_one_hash(&transcript, 0, Duration::from_secs(5));
            assert!(
                first_card.contains(DEFAULT_MODEL),
                "{label}: Gate 1 card did not show the built-in default:\n{first_card}"
            );
            assert_eq!(
                provider.get_count(),
                3,
                "{label}: the startup reads plus one read before display"
            );
            let before_confirm = provider.request_count();
            confirm_and_wait_for_prompt(&mut repl, &first_hash);
            let first_sent = provider.post_models_since(before_confirm);
            assert!(
                !first_sent.is_empty(),
                "{label}: confirmed request sent no provider request"
            );
            assert!(
                provider
                    .post_models_since(0)
                    .iter()
                    .all(|model| model == DEFAULT_MODEL),
                "{label}: card showed {DEFAULT_MODEL} but sent {:?}",
                provider.post_models_since(0)
            );
            assert_eq!(
                provider.get_count(),
                3,
                "{label}: a client read the model list again after the display read found nothing"
            );

            let offset = file_len(&transcript);
            let second_card = repl.run_line("Create a CLI second request", Duration::from_secs(20));
            let second_hash = wait_for_gate_one_hash(&transcript, offset, Duration::from_secs(5));
            assert!(
                second_card.contains(DEFAULT_MODEL),
                "{label}: second Gate 1 card did not show the built-in default:\n{second_card}"
            );
            assert_eq!(
                provider.get_count(),
                3,
                "{label}: the second request must not read the model list again"
            );
            let before_second = provider.request_count();
            confirm_and_wait_for_prompt(&mut repl, &second_hash);
            let second_sent = provider.post_models_since(before_second);
            assert!(
                !second_sent.is_empty(),
                "{label}: second confirmed request sent no provider request"
            );
            assert!(
                provider
                    .post_models_since(0)
                    .iter()
                    .all(|model| model == DEFAULT_MODEL),
                "{label}: second card showed {DEFAULT_MODEL} but sent {:?}",
                provider.post_models_since(0)
            );
            assert_eq!(provider.get_count(), 3, "{label}");

            let model_reply = repl.run_line("/model chosen-executor", Duration::from_secs(5));
            assert!(
                model_reply.contains("Executor model set to")
                    && model_reply.contains("chosen-executor"),
                "{label}: /model reply:\n{model_reply}"
            );
            let offset = file_len(&transcript);
            let third_card = repl.run_line("Create a CLI third request", Duration::from_secs(20));
            let third_hash = wait_for_gate_one_hash(&transcript, offset, Duration::from_secs(5));
            assert!(
                third_card.contains("chosen-executor"),
                "{label}: card after /model did not show the chosen model:\n{third_card}"
            );
            let before_third = provider.request_count();
            confirm_and_wait_for_prompt(&mut repl, &third_hash);
            let third_sent = provider.post_models_since(before_third);
            assert!(
                !third_sent.is_empty(),
                "{label}: request after /model sent no provider request"
            );
            assert!(
                third_sent.iter().all(|model| model == "chosen-executor"),
                "{label}: after /model sent {third_sent:?}"
            );
            assert_eq!(
                provider.get_count(),
                3,
                "{label}: a chosen model must not read the model list"
            );
        }
    }

    /// The two-server setup of Issue #1639: CommandInfer is not usable at
    /// start-up and nothing is chosen; `/provider` then moves the executor alone
    /// to the second server.
    fn switched_executor_case(
        label: &str,
        unusable_reads: usize,
        preset_extra: &str,
    ) -> (CaseDirs, FakeProvider, FakeProvider, ReplPty) {
        let case = case_dirs(&format!("issue1639-{label}-"));
        let commandinfer = FakeProvider::start(ServerMode::ServedModelsOnly { unusable_reads });
        let other = FakeProvider::start(ServerMode::Normal);
        write_preset(
            &case.workspace,
            &commandinfer_preset(
                &commandinfer.base_url(),
                &format!(
                    "planner_provider = \"commandinfer\"\ncold_start_timeout_secs = 2\n{preset_extra}"
                ),
            ),
        );
        let repl = ReplPty::spawn_with(
            &case,
            "en",
            &["--summary-json", "--lm-studio-host", &other.base_url()],
        );
        (case, commandinfer, other, repl)
    }

    /// Send a request, confirm its Gate 1 card, and return the card.
    fn run_confirmed_request(repl: &mut ReplPty, case: &CaseDirs) -> String {
        let transcript = case.state.join("boundary-transcript.md");
        let offset = file_len(&transcript);
        let card = repl.run_line(
            "Create a CLI --pattern filter command",
            Duration::from_secs(20),
        );
        let hash = wait_for_gate_one_hash(&transcript, offset, Duration::from_secs(5));
        confirm_and_wait_for_prompt(repl, &hash);
        card
    }

    fn exit_summary(repl: &mut ReplPty) -> serde_json::Value {
        let from = repl.text().len();
        repl.send(b"/exit\r");
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let text = repl.text();
            // A terminal title sequence may precede the JSON on its line.
            if let Some(summary) = text[from..]
                .lines()
                .filter_map(|line| line.find("{\"").map(|start| &line[start..]))
                .filter_map(|json| serde_json::from_str::<serde_json::Value>(json.trim_end()).ok())
                .find(|value| value.get("model_metadata").is_some())
            {
                return summary;
            }
            assert!(Instant::now() < deadline, "no exit summary:\n{text}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn assert_all_sent(provider: &FakeProvider, from: usize, model: &str, label: &str) {
        let sent = provider.post_models_since(from);
        assert!(!sent.is_empty(), "{label}: nothing was sent");
        assert!(
            sent.iter().all(|sent| sent == model),
            "{label}: expected {model}, sent {sent:?}"
        );
    }

    #[test]
    fn repl_executor_only_provider_switch_keeps_shown_and_sent_models_equal() {
        // Two reads: the server becomes usable after `/provider`. Three: the
        // first request still finds nothing, and the server is usable only later.
        for (label, unusable_reads, request_before_switch) in [
            ("usable-after-switch", 2, false),
            ("settled-before-switch", 3, true),
        ] {
            let (case, commandinfer, other, mut repl) =
                switched_executor_case(label, unusable_reads, "");
            if request_before_switch {
                // While the server is unusable, the shown default is what is sent.
                let before = repl.run_line("/plan-steps first", Duration::from_secs(20));
                assert!(before.contains(DEFAULT_MODEL), "{label}: {before}");
                assert_all_sent(&commandinfer, 0, DEFAULT_MODEL, label);
            }
            repl.run_line("/provider lm-studio", Duration::from_secs(5));

            // Planner: the request succeeds with the first served model.
            let from = commandinfer.request_count();
            let planned = repl.run_line("/plan-steps test", Duration::from_secs(20));
            assert!(
                planned.contains(FIRST_SERVED)
                    && !planned.contains(DEFAULT_MODEL)
                    && planned.contains("/plans/"),
                "{label}: planner request:\n{planned}"
            );
            assert_all_sent(&commandinfer, from, FIRST_SERVED, label);

            // The card's classifier shares the planner's client; confirming it
            // then drives the planner and, on the second server, the executor.
            let from = commandinfer.request_count();
            let other_from = other.request_count();
            let card = run_confirmed_request(&mut repl, &case);
            assert!(
                card.contains(&format!(
                    "Planner model: openai-compatible / {FIRST_SERVED}"
                )) && card.contains(&format!("Executor model: lm-studio / {DEFAULT_MODEL}")),
                "{label}: {card}"
            );
            assert_all_sent(&commandinfer, from, FIRST_SERVED, label);
            assert_all_sent(&other, other_from, DEFAULT_MODEL, label);

            let summary = exit_summary(&mut repl);
            assert_eq!(
                summary["model_metadata"]["planner_model"], FIRST_SERVED,
                "{label}: {summary}"
            );
            assert_eq!(
                summary["model_metadata"]["executor_model"], DEFAULT_MODEL,
                "{label}: {summary}"
            );
        }
    }

    /// The executor is on the default and the planner and classifier have a
    /// chosen model: the switch keeps it.
    #[test]
    fn repl_executor_only_provider_switch_keeps_a_chosen_planner_model() {
        let (case, commandinfer, other, mut repl) =
            switched_executor_case("chosen", 2, "planner_model = \"chosen-planner\"\n");
        repl.run_line("/provider lm-studio", Duration::from_secs(5));
        let from = commandinfer.request_count();
        let card = run_confirmed_request(&mut repl, &case);
        assert!(
            card.contains("Planner model: openai-compatible / chosen-planner"),
            "{card}"
        );
        assert_all_sent(&commandinfer, from, "chosen-planner", "chosen planner");
        assert_all_sent(&other, 0, DEFAULT_MODEL, "chosen executor side");
        let summary = exit_summary(&mut repl);
        assert_eq!(
            summary["model_metadata"]["planner_model"], "chosen-planner",
            "{summary}"
        );
    }

    /// The reverse mix: the executor is on CommandInfer with nothing chosen, and
    /// the planner is pinned to the other server with its own model.
    #[test]
    fn repl_reverse_provider_mix_keeps_shown_and_sent_models_equal() {
        let case = case_dirs("issue1639-reverse-");
        let commandinfer = FakeProvider::start(ServerMode::UnusableReadsThenOkPlan {
            kind: UnusableRead::NotFound,
            unusable_reads: 2,
        });
        let other = FakeProvider::start(ServerMode::UnusableReadsThenOkPlan {
            kind: UnusableRead::NotFound,
            unusable_reads: 0,
        });
        write_preset(
            &case.workspace,
            &commandinfer_preset(
                &commandinfer.base_url(),
                "planner_provider = \"lm-studio\"\nplanner_model = \"chosen-planner\"\ncold_start_timeout_secs = 2\n",
            ),
        );
        let mut repl = ReplPty::spawn_with(&case, "en", &["--lm-studio-host", &other.base_url()]);
        repl.run_line("/provider lm-studio", Duration::from_secs(5));

        let from = other.request_count();
        let planned = repl.run_line("/plan-steps test", Duration::from_secs(20));
        assert!(planned.contains("chosen-planner"), "{planned}");
        assert_all_sent(&other, from, "chosen-planner", "reverse planner");

        let from = other.request_count();
        let card = run_confirmed_request(&mut repl, &case);
        assert!(
            card.contains("Planner model: lm-studio / chosen-planner")
                && card.contains(&format!("Executor model: lm-studio / {DEFAULT_MODEL}")),
            "{card}"
        );
        let sent = other.post_models_since(from);
        assert!(
            sent.iter().any(|model| model == DEFAULT_MODEL)
                && sent
                    .iter()
                    .all(|model| model == DEFAULT_MODEL || model == "chosen-planner"),
            "reverse: {sent:?}"
        );
        assert_eq!(commandinfer.post_count(), 0);
    }

    #[test]
    fn repl_goal_less_ultra_plan_refuses_without_reading_the_model_list() {
        let case = case_dirs("issue1631-repl-goal-less-");
        let provider = FakeProvider::start(ServerMode::Always503);
        write_preset(
            &case.workspace,
            &commandinfer_preset(&provider.base_url(), "cold_start_timeout_secs = 30\n"),
        );
        let mut repl = ReplPty::spawn(&case, "en");
        assert_eq!(
            provider.get_count(),
            2,
            "config-resolution probe and REPL startup visibility probe before the prompt"
        );
        let segment = repl.run_line("/ultra-plan", Duration::from_secs(5));
        assert!(
            segment.contains("/ultra-plan requires a goal; usage: /ultra-plan <goal>"),
            "missing-goal refusal text changed:\n{segment}"
        );
        assert_eq!(
            provider.get_count(),
            2,
            "a goal-less /ultra-plan must not wait for or read the model list"
        );
        assert_eq!(provider.post_count(), 0);
    }

    #[test]
    fn repl_short_request_is_refused_before_the_model_wait() {
        let case = case_dirs("issue1631-repl-short-refused-");
        let provider = FakeProvider::start(ServerMode::Always503);
        write_preset(
            &case.workspace,
            &commandinfer_preset(&provider.base_url(), "cold_start_timeout_secs = 30\n"),
        );
        let mut repl = ReplPty::spawn(&case, "en");
        assert_eq!(
            provider.get_count(),
            2,
            "config-resolution probe and REPL startup visibility probe before the prompt"
        );
        let segment = repl.run_line("y", Duration::from_secs(5));
        assert!(
            segment.contains("This input is not a request; Gate 1 has not started."),
            "short-request refusal text changed:\n{segment}"
        );
        assert_eq!(
            provider.get_count(),
            2,
            "a refused short request must not wait for or read the model list"
        );
        assert_eq!(
            provider.post_count(),
            0,
            "a refused short request sends nothing"
        );
    }
}

#[cfg(not(unix))]
#[test]
fn repl_pty_tests_require_unix() {
    panic!("the REPL PTY screen tests require a POSIX pseudo-terminal");
}

const REPORT_ONLY_PLAN: &str = "goal: \"Report the result\"\nsteps:\n  - id: \"s1\"\n    kind: \"report\"\n    instruction: \"say done\"\n";

fn run_saved_plan(
    label: &str,
    mode: ServerMode,
    flag: &str,
    plan: &str,
    preset_extra: &str,
) -> (
    CaseDirs,
    FakeProvider,
    std::process::Output,
    serde_json::Value,
) {
    let case = case_dirs(&format!("issue1638-{label}-"));
    let provider = FakeProvider::start(mode);
    write_preset(
        &case.workspace,
        &commandinfer_preset(&provider.base_url(), preset_extra),
    );
    std::fs::write(case.workspace.join("plan.yaml"), plan).expect("saved plan");
    let output = commandagent(&case, &["--summary-json", flag, "plan.yaml"])
        .output()
        .expect("run saved plan");
    let summary = last_json_line(&String::from_utf8_lossy(&output.stdout));
    (case, provider, output, summary)
}

/// A saved plan that sends nothing ends the same way whether the server ever
/// becomes usable or not (Issue #1638).
fn assert_no_wait_and_same_as_ready(label: &str, flag: &str, plan: &str, exit: i32) {
    const WAIT: &str = "cold_start_timeout_secs = 1\n";
    let (never_case, never, never_output, never_summary) = run_saved_plan(
        &format!("{label}-never"),
        ServerMode::Always503,
        flag,
        plan,
        WAIT,
    );
    let (ready_case, ready, ready_output, ready_summary) = run_saved_plan(
        &format!("{label}-ready"),
        ServerMode::ServingDefaultModel,
        flag,
        plan,
        WAIT,
    );
    let never_stderr = String::from_utf8_lossy(&never_output.stderr);
    let ready_stderr = String::from_utf8_lossy(&ready_output.stderr);
    assert_eq!(
        never.get_count(),
        1,
        "{label}: only the start read; no model wait\n{never_stderr}"
    );
    assert_eq!(ready.get_count(), 1, "{label}");
    assert_eq!((never.post_count(), ready.post_count()), (0, 0), "{label}");
    assert_eq!(
        never_output.status.code(),
        Some(exit),
        "{label}: {never_stderr}"
    );
    assert_eq!(
        ready_output.status.code(),
        Some(exit),
        "{label}: {ready_stderr}"
    );
    if exit != 0 {
        assert_eq!(
            error_line(&never_stderr),
            error_line(&ready_stderr),
            "{label}"
        );
    }
    assert_eq!(
        event_names(&read_events(&never_case.events)),
        event_names(&read_events(&ready_case.events)),
        "{label}: event names in order"
    );
    assert_eq!(
        summary_without_run_identity(never_summary),
        summary_without_run_identity(ready_summary),
        "{label}: summary"
    );
}

#[test]
fn headless_report_only_saved_plan_does_not_wait_for_a_model() {
    assert_no_wait_and_same_as_ready("report-only", "--run-plan", REPORT_ONLY_PLAN, 0);
}

#[test]
fn headless_saved_plan_with_wrong_content_reports_it_without_waiting() {
    for (label, flag, plan) in [
        ("step-no-goal", "--run-plan", "steps:\n  - id: \"s1\"\n"),
        ("step-no-steps", "--run-plan", "goal: \"x\"\n"),
        ("ultra-no-goal", "--run-ultra-plan", "not an ultra plan\n"),
        ("ultra-no-phases", "--run-ultra-plan", "goal: \"x\"\n"),
    ] {
        assert_no_wait_and_same_as_ready(label, flag, plan, 1);
    }
}

#[test]
fn headless_saved_plan_that_needs_a_model_still_waits() {
    for (label, flag, plan) in [
        (
            "implement",
            "--run-plan",
            "goal: \"x\"\nsteps:\n  - id: \"s1\"\n    kind: \"report\"\n    instruction: \"say\"\n  - id: \"s2\"\n    instruction: \"write a file\"\n    expected_paths:\n      - \"out.txt\"\n",
        ),
        (
            "report-with-verify",
            "--run-plan",
            "goal: \"x\"\nsteps:\n  - id: \"s1\"\n    kind: \"Report\"\n    instruction: \"say\"\n    verify:\n      - \"true\"\n",
        ),
        (
            "ultra",
            "--run-ultra-plan",
            "goal: \"x\"\nphases:\n  - id: \"first\"\n    prompt: \"Do the work\"\n",
        ),
    ] {
        let (case, provider, output, _) = run_saved_plan(
            &format!("needs-model-{label}"),
            ServerMode::Always503,
            flag,
            plan,
            "cold_start_timeout_secs = 1\n",
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{label}: {stderr}");
        assert!(provider.get_count() >= 2, "{label}: no model wait");
        assert_eq!(provider.post_count(), 0, "{label}");
        let names = event_names(&read_events(&case.events));
        assert!(
            names.contains(&"provider_cold_start_exhausted".to_string()),
            "{label}: {names:?}"
        );
    }
}

#[test]
fn headless_saved_plan_that_needs_a_model_shows_the_model_it_sends() {
    let (_case, provider, output, summary) = run_saved_plan(
        "sent-model",
        ServerMode::ProbeNotFoundThenOk,
        "--run-plan",
        "goal: \"x\"\nsteps:\n  - id: \"s1\"\n    instruction: \"say done\"\n    expected_paths:\n      - \"out.txt\"\n",
        "cold_start_timeout_secs = 2\n",
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let sent = provider.post_models_since(0);
    assert!(!sent.is_empty(), "no chat request: {stderr}");
    assert!(sent.iter().all(|model| model == FIRST_SERVED), "{sent:?}");
    assert_eq!(
        summary["model_metadata"]["executor_model"], FIRST_SERVED,
        "{summary}"
    );
}
