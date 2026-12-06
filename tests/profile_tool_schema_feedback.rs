//! Issue #997: a profile tool's schema refusal reaches the model through the 500-character
//! history snippet with its stage, at least one whole violation, and the counts.
//!
//! Every run drives the real Chat Completions client against a disposable fake on
//! 127.0.0.1, which answers the first request with a call the schema refuses. What is
//! judged is the tool message of the second request: the bytes the provider received.
//! No model, real key, external provider, or Jev call is used.

use std::collections::VecDeque;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui;
use commandagent::providers::client_from_config;
use commandagent::sensitive_data::{SecretCatalog, install_scope, reset_scopes_for_tests};
use commandagent::state::{ConversationMessage, SessionSnapshot};
use commandagent::tools::profile_tools::{
    ProfileToolReadExecutor, ReadToolOutput, register_read_executor,
};
use commandagent::tui::NOOP_UI;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const REGISTRY_ENV: &str = "COMMANDAGENT_ADAPTER_CONFIG_ROOT";
const PROFILE: &str = "schema-feedback";
const TOOL_ID: &str = "feedback-submit";
const TOOL: &str = "SubmitFeedback";
const RUNTIME: &str = "schema-feedback-runtime";
/// A pinned process tool: on macOS it can start, so a refusal must keep it from starting.
const PROCESS_PROFILE: &str = "schema-feedback-process";
const PROCESS_TOOL_ID: &str = "feedback-propose";
#[cfg(target_os = "macos")]
const PROCESS_TOOL: &str = "ProposeFeedback";
/// Issue #1234: a tool whose schema mirrors the nested-array `anyOf` that stopped
/// the real evaluation at `/payload/requirements/*/verification/checks`.
const UNION_PROFILE: &str = "schema-feedback-union";
const UNION_TOOL_ID: &str = "feedback-union";
const UNION_TOOL: &str = "SubmitUnionFeedback";
const DUMMY_SECRET: &str = "fake-dummy-credential-997-not-a-real-key";
const SNIPPET_LIMIT: usize = 500;
/// Issue #1183: the one fixed sentence a `wrong_type` refusal adds, in the bytes
/// the provider receives.
const SENTENCE: &str =
    "Send values in the JSON type the schema declares; never wrap objects or arrays in a string.";
/// What the model was left with before #997, for a refusal too long for the snippet.
const LOST: &str = "profile_tool_refused: schema_violation:";

static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn set_env(name: &str, value: Option<&str>) {
    // SAFETY: every env mutation in this binary holds `LOCK`.
    unsafe {
        match value {
            Some(value) => std::env::set_var(name, value),
            None => std::env::remove_var(name),
        }
    }
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

// ---------------------------------------------------------------------------
// The fake provider: 127.0.0.1, one scripted reply per request.
// ---------------------------------------------------------------------------

struct FakeHttp {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl FakeHttp {
    fn start(replies: Vec<String>) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests: Arc<Mutex<Vec<String>>> = Arc::default();
        let replies = Arc::new(Mutex::new(VecDeque::from(replies)));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (requests, stop) = (requests.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => serve(stream, &requests, &replies),
                        Err(_) => std::thread::sleep(std::time::Duration::from_millis(2)),
                    }
                }
            })
        };
        Self {
            url,
            requests,
            stop,
            thread: Some(thread),
        }
    }

    fn finish(mut self) -> Vec<String> {
        self.stop.store(true, Ordering::SeqCst);
        self.thread.take().unwrap().join().unwrap();
        self.requests.lock().unwrap().clone()
    }
}

fn serve(
    mut stream: std::net::TcpStream,
    requests: &Mutex<Vec<String>>,
    replies: &Mutex<VecDeque<String>>,
) {
    stream.set_nonblocking(false).unwrap();
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 8192];
    let body_start = loop {
        let read = stream.read(&mut chunk).unwrap_or(0);
        if read == 0 {
            return;
        }
        bytes.extend_from_slice(&chunk[..read]);
        if let Some(position) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break position + 4;
        }
    };
    let head = String::from_utf8_lossy(&bytes[..body_start]).to_ascii_lowercase();
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while bytes.len() < body_start + length {
        let read = stream.read(&mut chunk).unwrap_or(0);
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    requests
        .lock()
        .unwrap()
        .push(String::from_utf8_lossy(&bytes[body_start..]).to_string());
    let reply = replies
        .lock()
        .unwrap()
        .pop_front()
        .unwrap_or_else(|| text_reply("script exhausted"));
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
        reply.len()
    );
    let _ = stream.write_all(response.as_bytes());
}

fn text_reply(content: &str) -> String {
    json!({"choices": [{"message": {"role": "assistant", "content": content}}]}).to_string()
}

fn tool_reply(tool: &str, raw: &str) -> String {
    json!({"choices": [{"message": {"role": "assistant", "content": "", "tool_calls": [{
        "id": "call-0",
        "type": "function",
        "function": {"name": tool, "arguments": raw},
    }]}}]})
    .to_string()
}

// ---------------------------------------------------------------------------
// The operator: a recording executor, one profile, one descriptor.
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct RecordingReader {
    calls: Mutex<Vec<Value>>,
}

impl ProfileToolReadExecutor for RecordingReader {
    fn read(&self, _workspace_root: &Path, arguments: &Value) -> anyhow::Result<ReadToolOutput> {
        self.calls.lock().unwrap().push(arguments.clone());
        Ok(ReadToolOutput {
            text: "accepted by the fake".to_string(),
            usage: None,
        })
    }
}

fn schema() -> Value {
    json!({
        "protocol": "profile-tool.schema/v1",
        "root": {
            "type": "object",
            "additionalProperties": false,
            "required": ["mode"],
            "properties": {
                "mode": {"type": "string", "enum": ["fast", "safe"]},
                "limits": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {"retries": {"type": "integer", "minimum": 1, "maximum": 3}},
                },
                "targets": {"type": "array", "maxItems": 1, "items": {"type": "string"}},
                "name": {"type": "string", "maxLength": 3},
            },
        },
    })
}

fn extension() {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for (profile, tool_id, effect) in [
            (PROFILE, TOOL_ID, "read"),
            (PROCESS_PROFILE, PROCESS_TOOL_ID, "propose-artifacts"),
            (UNION_PROFILE, UNION_TOOL_ID, "read"),
        ] {
            let directory = root.join(format!("profiles/{profile}"));
            std::fs::create_dir_all(&directory).unwrap();
            let manifest = format!(
                "[metadata]\nid = \"{profile}\"\ndisplay_name = \"Schema feedback {profile}\"\nschema_version = \"v2\"\ntask_family = \"generic\"\n[plan]\nintent = \"create\"\nphases = [\n  {{ id = \"implementation\", prompt = \"Write the notes for {{goal}}.\" }},\n]\n[artifacts]\nrequired = [\"notes.txt\"]\n[guidance.variants.contract]\ntriggers = [{{ condition = \"always\" }}]\nmessages = {{ instruction = \"Write notes.txt.\" }}\n[[checks.final]]\nid = \"scaffold_files_present\"\nparams = {{ files = [\"notes.txt\"] }}\n[profile_tools]\nschema_version = \"profile-tool.declaration/v1\"\nbuiltin_tools = [\"Read\"]\ntools = [\n  {{ id = \"{tool_id}\", effect = \"{effect}\" }},\n]\n"
            );
            std::fs::write(directory.join("manifest.toml"), manifest).unwrap();
        }
        commandagent::planner::extension_profiles::register(&root).unwrap();
        root
    });
}

fn base_config(root: &Path, evidence: &Path, profile: &str, url: &str) -> Config {
    Config {
        workspace_root: root.to_path_buf(),
        state_dir: evidence.join("state"),
        eval_events_path: Some(evidence.join("events.jsonl")),
        completion_contract_path: None,
        yes: true,
        offline: false,
        context_budget: 100_000,
        model: "m".to_string(),
        provider: Provider::LmStudio,
        tool_protocol: None,
        openai_api: OpenAiApi::ChatCompletions,
        prompt_layout: PromptLayout::Stable,
        plan_preset: PlanPreset::None,
        intent_override: None,
        planner_model: "m".to_string(),
        planner_provider: Provider::LmStudio,
        planner_think: Some(OllamaThink::False),
        classifier_model: "m".to_string(),
        classifier_provider: Provider::LmStudio,
        openai_compatible: None,
        ollama_host: "http://localhost:11434".to_string(),
        ollama_think: None,
        lm_studio_host: url.to_string(),
        num_predict: 100,
        max_iterations: 8,
        recovery_plan_auto_runs: 0,
        chat_timeout_secs: 30,
        chat_timeout_source: "override:test".to_string(),
        field_sources: ConfigFieldSources::default(),
        chat_retries: 1,
        stream: false,
        resume: None,
        fresh_session: false,
        no_footer: false,
        narration: NarrationMode::Normal,
        profile: profile.to_string(),
        profile_explicit: true,
        profile_inference: None,
        style: "default".to_string(),
        action: Action::Repl,
    }
}

fn descriptor_named(name: &str) -> Value {
    let schema = schema();
    json!({
        "protocol": "profile-tool.descriptor/v1",
        "tool_id": TOOL_ID,
        "name": name,
        "version": "1.0.0",
        "description": "Submit one object for a synthetic fixture.",
        "effect": "read",
        "parameters": [],
        "schema": schema,
        "schema_sha256": sha256(serde_json::to_string(&schema).unwrap().as_bytes()),
        "runtime": {"kind": "in_process", "id": RUNTIME},
        "requires": [],
        "limits": {"max_input_bytes": 1 << 20, "max_output_bytes": 4096},
    })
}

/// Issue #1234: `payload.requirements[]` is an array of objects whose
/// `verification.checks` is an `anyOf`. This mirrors the schema that stopped the
/// real evaluation, so a refused element reaches the model with its path and the
/// variants the union allows.
fn union_schema() -> Value {
    json!({
        "protocol": "profile-tool.schema/v1",
        "root": {
            "type": "object",
            "additionalProperties": false,
            "required": ["payload"],
            "properties": {
                "payload": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["requirements"],
                    "properties": {
                        "requirements": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["verification"],
                                "properties": {
                                    "verification": {
                                        "type": "object",
                                        "additionalProperties": false,
                                        "required": ["checks"],
                                        "properties": {
                                            "checks": {"anyOf": [
                                                {"type": "object", "additionalProperties": false,
                                                 "required": ["kind", "run"],
                                                 "properties": {
                                                     "kind": {"type": "string", "enum": ["command"]},
                                                     "run": {"type": "string"},
                                                 }},
                                                {"type": "object", "additionalProperties": false,
                                                 "required": ["kind", "expect"],
                                                 "properties": {
                                                     "kind": {"type": "string", "enum": ["assert"]},
                                                     "expect": {"type": "string"},
                                                 }},
                                            ]},
                                        },
                                    },
                                },
                            },
                        },
                    },
                },
            },
        },
    })
}

fn union_descriptor() -> Value {
    let schema = union_schema();
    json!({
        "protocol": "profile-tool.descriptor/v1",
        "tool_id": UNION_TOOL_ID,
        "name": UNION_TOOL,
        "version": "1.0.0",
        "description": "Submit one nested union object for a synthetic fixture.",
        "effect": "read",
        "parameters": [],
        "schema": schema,
        "schema_sha256": sha256(serde_json::to_string(&schema).unwrap().as_bytes()),
        "runtime": {"kind": "in_process", "id": RUNTIME},
        "requires": [],
        "limits": {"max_input_bytes": 1 << 20, "max_output_bytes": 4096},
    })
}

struct Env {
    _workspace: tempfile::TempDir,
    _evidence: tempfile::TempDir,
    _operator: tempfile::TempDir,
    root: PathBuf,
    evidence: PathBuf,
    operator: PathBuf,
    profile: &'static str,
    tool: &'static str,
}

impl Env {
    /// Sets the registry variable; the caller holds `LOCK`.
    fn new() -> Self {
        extension();
        let workspace = tempfile::tempdir().unwrap();
        let evidence = tempfile::tempdir().unwrap();
        let operator = tempfile::tempdir().unwrap();
        let operator_path = std::fs::canonicalize(operator.path()).unwrap();
        let descriptor = descriptor_named(TOOL);
        let env = Self {
            root: std::fs::canonicalize(workspace.path()).unwrap(),
            evidence: std::fs::canonicalize(evidence.path()).unwrap(),
            operator: operator_path,
            _workspace: workspace,
            _evidence: evidence,
            _operator: operator,
            profile: PROFILE,
            tool: TOOL,
        };
        env.write_descriptor(TOOL_ID, &descriptor);
        set_env(REGISTRY_ENV, env.operator.join("registry").to_str());
        env
    }

    /// A tool whose advertised name is the given identifier. The descriptor is
    /// rewritten before the registry is read.
    fn with_tool_name(mut self, name: &'static str) -> Self {
        self.tool = name;
        self.write_descriptor(TOOL_ID, &descriptor_named(name));
        self
    }

    /// Issue #1234: a tool whose nested-array `anyOf` mirrors the schema that
    /// stopped the real evaluation.
    fn union() -> Self {
        extension();
        let workspace = tempfile::tempdir().unwrap();
        let evidence = tempfile::tempdir().unwrap();
        let operator = tempfile::tempdir().unwrap();
        let operator_path = std::fs::canonicalize(operator.path()).unwrap();
        let env = Self {
            root: std::fs::canonicalize(workspace.path()).unwrap(),
            evidence: std::fs::canonicalize(evidence.path()).unwrap(),
            operator: operator_path,
            _workspace: workspace,
            _evidence: evidence,
            _operator: operator,
            profile: UNION_PROFILE,
            tool: UNION_TOOL,
        };
        env.write_descriptor(UNION_TOOL_ID, &union_descriptor());
        set_env(REGISTRY_ENV, env.operator.join("registry").to_str());
        env
    }

    fn write_descriptor(&self, tool_id: &str, descriptor: &Value) {
        let directory = self.operator.join("registry/profile-tools");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join(format!("{tool_id}.json")),
            descriptor.to_string(),
        )
        .unwrap();
    }

    fn config(&self) -> Config {
        base_config(&self.root, &self.evidence, self.profile, "http://unused")
    }

    fn events(&self) -> Vec<Value> {
        std::fs::read_to_string(self.evidence.join("events.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

struct Run {
    executed: Vec<Value>,
    requests: Vec<String>,
    result: Result<String, String>,
}

impl Run {
    /// The tool message of the second request, as the provider received it.
    fn feedback(&self) -> String {
        assert_eq!(self.requests.len(), 2, "{:?}", self.result);
        let body: Value = serde_json::from_str(&self.requests[1]).unwrap();
        let last = body["messages"].as_array().unwrap().last().unwrap().clone();
        assert_eq!(last["role"], "tool", "{last}");
        last["content"].as_str().unwrap().to_string()
    }
}

/// One refused call and then `done`. `secret` installs a dummy credential first.
fn run(env: &Env, raw: &str, secret: bool) -> Run {
    run_registered(env, raw, secret.then_some(DUMMY_SECRET))
}

/// One refused call and then `done`. `credential` is registered before the run.
fn run_registered(env: &Env, raw: &str, credential: Option<&str>) -> Run {
    match credential {
        Some(credential) => run_with_credentials(env, raw, &[credential]),
        None => run_with_credentials(env, raw, &[]),
    }
}

/// One refused call and then `done`, with every credential registered first.
fn run_with_credentials(env: &Env, raw: &str, credentials: &[&str]) -> Run {
    let reader = Arc::new(RecordingReader::default());
    register_read_executor(RUNTIME, reader.clone());
    let http = FakeHttp::start(vec![tool_reply(env.tool, raw), text_reply("done")]);
    let mut config = env.config();
    config.lm_studio_host = http.url.clone();
    if !credentials.is_empty() {
        let mut catalog = SecretCatalog::new();
        for credential in credentials {
            catalog
                .register_credential("DUMMY_API_KEY", credential)
                .unwrap();
        }
        install_scope(catalog, Some(&env.root), config.eval_events_path.as_deref());
    }
    let mut client = client_from_config(&config, false).unwrap();
    let result = run_session_with_outcome_with_ui(
        client.as_mut(),
        &mut SessionSnapshot::new(),
        "Submit the object.",
        &[],
        &config,
        &NOOP_UI,
    )
    .map(|outcome| outcome.final_text)
    .map_err(|error| format!("{error:#}"));
    let requests = http.finish();
    let executed = reader.calls.lock().unwrap().clone();
    Run {
        executed,
        requests,
        result,
    }
}

/// The summary's own part, before the fixed sentence or the refusal's text that
/// follows it (Issue #1183).
fn summary_part(feedback: &str) -> &str {
    let start = feedback
        .find("schema_violation stage=")
        .unwrap_or_else(|| panic!("no summary: {feedback}"));
    let end = feedback[start..]
        .find(SENTENCE)
        .map_or(feedback.len(), |offset| start + offset);
    let end = feedback[start..end]
        .find("extension_tool_rejected:")
        .map_or(end, |offset| start + offset);
    &feedback[start..end]
}

/// The shown violations: `code@pointer` tokens after the counts.
fn shown(feedback: &str) -> Vec<(String, String)> {
    let part = summary_part(feedback);
    let (_, items) = part.split_once(": ").unwrap();
    items
        .split_whitespace()
        .map(|token| {
            let (code, pointer) = token
                .split_once('@')
                .unwrap_or_else(|| panic!("`{token}` is not code@pointer: {feedback}"));
            (code.to_string(), pointer.to_string())
        })
        .collect()
}

/// Plan C wrong_type output: nothing ran, the run went on, and the body stays
/// within the snippet. The quoted JSON path keeps its spelling, so the history
/// heuristic's second pass is not an identity here.
fn assert_fail_closed_bounded(run: &Run, label: &str) -> String {
    assert_eq!(
        run.executed,
        Vec::<Value>::new(),
        "{label}: the executor ran"
    );
    assert_eq!(run.result.as_deref(), Ok("done"), "{label}");
    let feedback = run.feedback();
    assert!(
        feedback.chars().count() <= SNIPPET_LIMIT,
        "{label}: {} chars: {feedback}",
        feedback.chars().count()
    );
    feedback
}

/// What every refusal keeps: nothing ran, the run went on, the history stayed bounded,
/// and the same history policy run again changes nothing.
fn assert_bounded_refusal(run: &Run, label: &str) -> String {
    assert_eq!(
        run.executed,
        Vec::<Value>::new(),
        "{label}: the executor ran"
    );
    assert_eq!(run.result.as_deref(), Ok("done"), "{label}");
    let feedback = run.feedback();
    assert!(
        feedback.chars().count() <= SNIPPET_LIMIT,
        "{label}: {} chars: {feedback}",
        feedback.chars().count()
    );
    let again = ConversationMessage::tool(TOOL, feedback.clone()).content;
    assert_eq!(
        again, feedback,
        "{label}: a second pass changed the history"
    );
    feedback
}

/// Nine violations; the validator reports its most, eight. The refusal's JSON alone is
/// over the limit. `/targets/1` is the ninth, the one the validator leaves out.
const MANY: &str = r#"{"mode":"slow","limits":{"retries":9,"extra_limit_key":1},"targets":[1,2],"name":"toolong","alpha_extra_key":1,"bravo_extra_key":2}"#;
/// `MANY` without `bravo_extra_key`: exactly eight, the validator's most.
const EIGHT: &str = r#"{"mode":"slow","limits":{"retries":9,"extra_limit_key":1},"targets":[1,2],"name":"toolong","alpha_extra_key":1}"#;
/// `MANY` without either extra top-level key: seven, under the validator's most.
const SEVEN: &str = r#"{"mode":"slow","limits":{"retries":9,"extra_limit_key":1},"targets":[1,2],"name":"toolong"}"#;

#[test]
fn a_long_refusal_reaches_the_provider_with_its_stage_a_whole_violation_and_the_counts() {
    let _guard = lock();
    let env = Env::new();
    let run = run(&env, MANY, false);
    let feedback = assert_bounded_refusal(&run, "many");
    // Before #997 the snippet ended right here, with no stage, code or pointer.
    assert!(
        feedback.contains("stage=received_native"),
        "the stage did not reach the provider: {feedback}"
    );
    // The validator stopped at eight, so the count says there may be more.
    assert!(
        feedback.contains("violations=8+ shown=3 omitted=5+:"),
        "{feedback}"
    );
    // The first three, in the validator's order (its object walk is by sorted key).
    assert_eq!(
        shown(&feedback),
        [
            ("unknown_key", "/alpha_extra_key"),
            ("unknown_key", "/bravo_extra_key"),
            ("unknown_key", "/limits/extra_limit_key"),
        ]
        .map(|(code, pointer)| (code.to_string(), pointer.to_string())),
        "{feedback}"
    );
    // The quoted JSON is either whole and parseable or absent.
    if let Some(data) = feedback
        .split_once(LOST)
        .map(|(_, data)| data.trim())
        .filter(|data| data.starts_with('{'))
    {
        let mut stream = serde_json::Deserializer::from_str(data).into_iter::<Value>();
        assert!(matches!(stream.next(), Some(Ok(_))), "{feedback}");
    }
    assert!(!feedback.contains("\"violations\""), "{feedback}");
    assert!(feedback.ends_with(LOST), "{feedback}");
    assert!(feedback.chars().count() <= SNIPPET_LIMIT, "{feedback}");
    set_env(REGISTRY_ENV, None);
}

/// The feedback before #997, built here the way base `fea0a54e` wrote it: the refusal's
/// data is the validator's JSON of `(code, path)` pairs at `received_native`.
fn today(tool: &str, violations: &[(&str, &str)]) -> String {
    let violations = violations
        .iter()
        .map(|(code, path)| json!({"code": code, "path": path}))
        .collect::<Vec<_>>();
    let data = json!({"stage": "received_native", "violations": violations});
    format!(
        "Tool call `{tool}` was rejected with a recoverable validation error: extension_tool_rejected: `{tool}`: profile_tool_refused: schema_violation: {data}. Retry with the same tool or another available tool using a valid JSON object that matches the tool schema."
    )
}

/// Two unknown keys, `a…` and `b…`, the second sized so that today's feedback has exactly
/// `total` characters. The keys sort in this order, which is the validator's walk.
fn sized_keys(total: usize) -> (String, String, String) {
    let first = format!("a{}", "x".repeat(59));
    let fixed = today(
        TOOL,
        &[("unknown_key", &format!("/{first}")), ("unknown_key", "/b")],
    )
    .chars()
    .count();
    let second = format!("b{}", "y".repeat(total - fixed));
    let expected = today(
        TOOL,
        &[
            ("unknown_key", &format!("/{first}")),
            ("unknown_key", &format!("/{second}")),
        ],
    );
    assert_eq!(expected.chars().count(), total);
    (first, second, expected)
}

#[test]
fn a_short_refusal_is_today_s_feedback_byte_for_byte() {
    let _guard = lock();
    let env = Env::new();
    let run = run(&env, r#"{"mode":"slow"}"#, false);
    let feedback = assert_bounded_refusal(&run, "short");
    assert_eq!(feedback, today(TOOL, &[("enum_mismatch", "/mode")]));
    set_env(REGISTRY_ENV, None);
}

/// The refusal that failed `tests/profile_tool_schema.rs:683` when a summary went first:
/// four violations fit today, and a summary in front would push the JSON out.
/// Issue #1183: none of the four is a `wrong_type`, since only that one adds the
/// fixed sentence and so no longer fits.
#[test]
fn a_four_violation_refusal_that_fits_today_is_today_s_feedback_byte_for_byte() {
    let _guard = lock();
    let env = Env::new();
    let raw = r#"{"mode":"slow","limits":{"retries":9},"targets":["ok"],"name":"toolong","zzz":1}"#;
    let run = run(&env, raw, false);
    let feedback = assert_bounded_refusal(&run, "four");
    let expected = today(
        TOOL,
        &[
            ("above_maximum", "/limits/retries"),
            ("enum_mismatch", "/mode"),
            ("string_too_long", "/name"),
            ("unknown_key", "/zzz"),
        ],
    );
    let length = expected.chars().count();
    assert!(length <= SNIPPET_LIMIT, "{length}");
    assert!(
        length > SNIPPET_LIMIT - 150,
        "{length}: too short to need this case"
    );
    assert_eq!(feedback, expected);
    set_env(REGISTRY_ENV, None);
}

#[test]
fn a_refusal_of_exactly_the_snippet_limit_is_today_s_feedback_byte_for_byte() {
    let _guard = lock();
    let env = Env::new();
    let (first, second, expected) = sized_keys(SNIPPET_LIMIT);
    let raw = json!({"mode": "fast", first: 1, second: 2}).to_string();
    let run = run(&env, &raw, false);
    let feedback = assert_bounded_refusal(&run, "limit");
    assert_eq!(feedback.chars().count(), SNIPPET_LIMIT);
    assert_eq!(feedback, expected);
    set_env(REGISTRY_ENV, None);
}

// ---------------------------------------------------------------------------
// Issue #1183: `wrong_type` adds one fixed sentence; no other refusal changes.
// ---------------------------------------------------------------------------

const LAST_SENTENCE_TEXT: &str = "Retry with the same tool or another available tool using a valid JSON object that matches the tool schema.";

/// Today's bytes, with the host type guidance and the sentence between the
/// refusal's own text and the fixed last sentence (`guidance` is `None` for a
/// refusal that names no measured type).
fn today_with_sentence(tool: &str, violations: &[(&str, &str)], guidance: Option<&str>) -> String {
    let violations = violations
        .iter()
        .map(|(code, path)| json!({"code": code, "path": path}))
        .collect::<Vec<_>>();
    let data = json!({"stage": "received_native", "violations": violations});
    let guidance = guidance.map_or_else(String::new, |guidance| format!("{guidance} "));
    format!(
        "Tool call `{tool}` was rejected with a recoverable validation error: extension_tool_rejected: `{tool}`: profile_tool_refused: schema_violation: {data}. {guidance}{SENTENCE} {LAST_SENTENCE_TEXT}"
    )
}

/// A `wrong_type` refusal that still fits with the guidance and the sentence reaches
/// the model with the refusal's own data, the expected and measured types, the
/// marker and the sentence, whole.
#[test]
fn a_wrong_type_refusal_that_fits_with_the_sentence_keeps_its_data_and_gains_it() {
    let _guard = lock();
    let env = Env::new();
    let run = run(&env, r#"{"mode":1}"#, false);
    let feedback = assert_bounded_refusal(&run, "wrong type");
    assert!(feedback.contains(SENTENCE), "{feedback}");
    assert!(
        feedback.contains("wrong_type")
            && feedback.contains("profile_tool_refused: schema_violation: "),
        "{feedback}"
    );
    assert!(
        feedback.contains("/mode: expected string, got integer."),
        "{feedback}"
    );
    assert_eq!(
        feedback,
        today_with_sentence(
            TOOL,
            &[("wrong_type", "/mode")],
            Some("/mode: expected string, got integer.")
        )
    );
    set_env(REGISTRY_ENV, None);
}

/// A refusal without `wrong_type` never names the sentence, so today's bytes stand.
#[test]
fn a_refusal_without_wrong_type_never_names_the_sentence() {
    let _guard = lock();
    for raw in [
        r#"{"mode":"slow"}"#,
        r#"{"mode":"slow","limits":{"retries":9},"name":"toolong"}"#,
    ] {
        let env = Env::new();
        let run = run(&env, raw, false);
        let feedback = assert_bounded_refusal(&run, raw);
        assert!(!feedback.contains(SENTENCE), "{raw}: {feedback}");
        set_env(REGISTRY_ENV, None);
    }
}

/// A `wrong_type` refusal that fits today but not with the sentence leads with the
/// summary, as every cut refusal does. The sentence follows the summary, so it and
/// the refusal's own text are what a cut reaches first, never a shown violation.
#[test]
fn a_wrong_type_refusal_too_long_with_the_sentence_keeps_every_shown_violation() {
    let _guard = lock();
    let env = Env::new();
    let run = run(
        &env,
        r#"{"mode":"slow","limits":{"retries":9},"targets":[1],"name":"toolong"}"#,
        false,
    );
    let feedback = assert_bounded_refusal(&run, "wrong type, four");
    assert!(feedback.contains(SENTENCE), "{feedback}");
    assert!(
        feedback.contains("schema_violation stage=received_native violations=4 shown=3 omitted=1:"),
        "{feedback}"
    );
    assert_eq!(
        shown(&feedback),
        [
            ("above_maximum", "/limits/retries"),
            ("enum_mismatch", "/mode"),
            ("string_too_long", "/name"),
        ]
        .map(|(code, pointer)| (code.to_string(), pointer.to_string())),
        "{feedback}"
    );
    let sentence_at = feedback.find(SENTENCE).expect("the sentence");
    for pointer in ["/limits/retries", "/mode", "/name"] {
        assert!(
            feedback.find(pointer).expect(pointer) < sentence_at,
            "{feedback}"
        );
    }
    // Plan C (4): the normal refusal keeps the guidance before the summary.
    let guidance_at = feedback
        .find("/targets/0: expected string, got integer.")
        .expect("the guidance");
    let summary_at = feedback
        .find("schema_violation stage=")
        .expect("the summary");
    assert!(guidance_at < summary_at, "{feedback}");
    set_env(REGISTRY_ENV, None);
}

#[test]
fn a_refusal_one_character_over_the_limit_leads_with_the_summary() {
    let _guard = lock();
    let env = Env::new();
    let (first, second, expected) = sized_keys(SNIPPET_LIMIT + 1);
    assert_eq!(expected.chars().count(), SNIPPET_LIMIT + 1);
    let raw = json!({"mode": "fast", first.as_str(): 1, second.as_str(): 2}).to_string();
    let run = run(&env, &raw, false);
    let feedback = assert_bounded_refusal(&run, "limit + 1");
    assert!(
        feedback.contains("schema_violation stage=received_native violations=2 shown=2 omitted=0:"),
        "{feedback}"
    );
    assert_eq!(
        shown(&feedback),
        vec![
            ("unknown_key".to_string(), format!("/{first}")),
            ("unknown_key".to_string(), format!("/{second}")),
        ],
        "{feedback}"
    );
    set_env(REGISTRY_ENV, None);
}

/// Issue #1222 plan C (fail-closed): a registered word in the fixed sentence is
/// masked with it, while an input-derived path that held the same value is masked
/// too. Nothing is held out of the scrub.
#[test]
fn a_registered_word_in_the_sentence_is_masked() {
    let _guard = lock();
    let env = Env::new();
    let run = run_registered(&env, r#"{"mode":1,"declares":1}"#, Some("declares"));
    reset_scopes_for_tests();
    let feedback = assert_bounded_refusal(&run, "declares");
    assert!(!feedback.contains("declares"), "{feedback}");
    // The fixed text is masked with the value.
    assert!(!feedback.contains(SENTENCE), "{feedback}");
    assert!(feedback.contains("<redacted>"), "{feedback}");
    // The path that held the value is redacted; the no-collision guidance stays.
    assert!(feedback.contains("unknown_key@/<redacted>"), "{feedback}");
    assert!(feedback.contains("wrong_type@/mode"), "{feedback}");
    assert!(
        feedback.contains("/mode: expected string, got integer."),
        "{feedback}"
    );
    set_env(REGISTRY_ENV, None);
}

/// Issue #1222 plan C: a registered value that is not one of the sentence's words
/// is masked wherever it came from, inside a `wrong_type` refusal's path as in any
/// other; the fixed sentence itself stays.
#[test]
fn a_registered_value_not_in_the_sentence_never_survives() {
    let _guard = lock();
    let env = Env::new();
    let run = run(&env, &json!({"mode": 1, DUMMY_SECRET: 1}).to_string(), true);
    reset_scopes_for_tests();
    let feedback = assert_bounded_refusal(&run, "wrong type, secret");
    assert!(feedback.contains(SENTENCE), "{feedback}");
    for fragment in [DUMMY_SECRET, &DUMMY_SECRET[..12]] {
        assert!(!feedback.contains(fragment), "`{fragment}`: {feedback}");
        assert!(
            !run.requests[1].contains(fragment),
            "`{fragment}` in the request"
        );
    }
    assert!(feedback.contains("unknown_key@/<redacted>"), "{feedback}");
    assert!(feedback.contains("wrong_type@/mode"), "{feedback}");
    assert!(
        feedback.contains("/mode: expected string, got integer."),
        "{feedback}"
    );
    set_env(REGISTRY_ENV, None);
}

// ---------------------------------------------------------------------------
// Issue #1222: a `wrong_type` refusal names the expected and measured types.
// ---------------------------------------------------------------------------

/// The fixed clause the collision tests use.
const TYPE_CLAUSE: &str = "expected string, got integer";

/// Issue #1222: a long `wrong_type` refusal still keeps one path with its two type
/// names inside the 500-character history snippet. `MANY`'s `/targets/0` is the
/// only `wrong_type`, and the summary cannot show it, so the guidance must.
#[test]
fn a_long_wrong_type_refusal_keeps_one_path_and_its_types_within_the_snippet() {
    let _guard = lock();
    let env = Env::new();
    let run = run(&env, MANY, false);
    let feedback = assert_bounded_refusal(&run, "long, typed");
    assert!(
        feedback.contains("/targets/0: expected string, got integer."),
        "{feedback}"
    );
    set_env(REGISTRY_ENV, None);
}

/// Plan C: a registered value in fixed text is masked, as is the same value in a
/// path.
#[test]
fn a_registered_word_in_the_guidance_is_masked() {
    let _guard = lock();
    let env = Env::new();
    let raw = format!(r#"{{"mode":1,"{TYPE_CLAUSE}":1}}"#);
    let run = run_registered(&env, &raw, Some(TYPE_CLAUSE));
    reset_scopes_for_tests();
    let feedback = assert_bounded_refusal(&run, "typed clause");
    assert!(!feedback.contains(TYPE_CLAUSE), "{feedback}");
    // The fixed text is masked with the value.
    assert!(feedback.contains("/mode: <redacted>."), "{feedback}");
    // The input key that held the same value is redacted in the summary.
    assert!(feedback.contains("unknown_key@/<redacted>"), "{feedback}");
    // The fixed sentence carries no collision, so it stays.
    assert!(feedback.contains(SENTENCE), "{feedback}");
    set_env(REGISTRY_ENV, None);
}

/// Plan C: neither a value in fixed text nor a value elsewhere survives in the
/// request. The whole body is scrubbed.
#[test]
fn the_type_guidance_opens_no_path_for_a_registered_value() {
    let _guard = lock();
    let env = Env::new();
    const SECOND: &str = "another-dummy-credential-1222-not-a-real-key";
    let raw = format!(r#"{{"mode":1,"{TYPE_CLAUSE}":1,"{SECOND}":1}}"#);
    let run = run_with_credentials(&env, &raw, &[TYPE_CLAUSE, SECOND]);
    reset_scopes_for_tests();
    let feedback = assert_bounded_refusal(&run, "typed secrets");
    assert!(!feedback.contains(TYPE_CLAUSE), "{feedback}");
    assert!(!feedback.contains(SECOND), "{feedback}");
    assert!(feedback.contains("/mode: <redacted>."), "{feedback}");
    assert!(feedback.contains("unknown_key@/<redacted>"), "{feedback}");
    let mut outside = run.requests[1].clone();
    outside = outside.replace(SENTENCE, "");
    for secret in [TYPE_CLAUSE, SECOND, &SECOND[..12]] {
        assert!(!outside.contains(secret), "`{secret}`: {outside}");
    }
    set_env(REGISTRY_ENV, None);
}

/// Plan C: a registered tool name is masked in the model-facing message. (The
/// request's tool declaration keeps a protocol name; this checks the body.)
#[test]
fn a_registered_tool_name_is_masked() {
    let _guard = lock();
    let env = Env::new();
    let run = run_registered(&env, r#"{"mode":1}"#, Some(TOOL));
    reset_scopes_for_tests();
    let feedback = assert_bounded_refusal(&run, "tool name");
    assert!(!feedback.contains(TOOL), "{feedback}");
    assert!(feedback.contains("<redacted>"), "{feedback}");
    assert!(
        feedback.contains("/mode: expected string, got integer."),
        "{feedback}"
    );
    set_env(REGISTRY_ENV, None);
}

/// Plan C: a registered value is not sent in the refusal feedback.
#[test]
fn a_registered_value_across_text_is_not_sent() {
    let _guard = lock();
    let env = Env::new();
    const SPANNING: &str = "mode: expected";
    let run = run_registered(&env, r#"{"mode":1}"#, Some(SPANNING));
    reset_scopes_for_tests();
    let feedback = assert_bounded_refusal(&run, "spanning boundary");
    assert!(!feedback.contains(SPANNING), "{feedback}");
    assert!(!run.requests[1].contains(SPANNING), "{}", run.requests[1]);
    set_env(REGISTRY_ENV, None);
}

/// Plan C: a path is scrubbed in its raw form before JSON escaping.
#[test]
fn a_path_with_a_json_escape_is_scrubbed_before_escaping() {
    let _guard = lock();
    let env = Env::new().with_tool_name("T");
    const SECRET: &str = "abcd\"efgh";
    let raw = r#"{"mode":1,"abcd\"efgh":1}"#;
    let run = run_registered(&env, raw, Some(SECRET));
    reset_scopes_for_tests();
    let feedback = assert_fail_closed_bounded(&run, "escaped path");
    assert!(!feedback.contains("abcd"), "{feedback}");
    set_env(REGISTRY_ENV, None);
}

/// Plan C: the same guarantee holds for array and nested paths.
#[test]
fn registered_values_in_array_and_nested_paths_are_not_sent() {
    let _guard = lock();
    let env = Env::new();
    const ARRAY: &str = "0: expected";
    const NESTED: &str = "retries: expected";
    let raw = r#"{"mode":"fast","targets":[1],"limits":{"retries":"x"}}"#;
    let run = run_with_credentials(&env, raw, &[ARRAY, NESTED]);
    reset_scopes_for_tests();
    let feedback = assert_bounded_refusal(&run, "spanning nested");
    for secret in [ARRAY, NESTED] {
        assert!(!feedback.contains(secret), "`{secret}`: {feedback}");
        assert!(
            !run.requests[1].contains(secret),
            "`{secret}`: {}",
            run.requests[1]
        );
    }
    set_env(REGISTRY_ENV, None);
}

/// Plan C: a registered value is not sent in the refusal feedback.
#[test]
fn a_registered_value_after_the_guidance_path_is_not_sent() {
    let _guard = lock();
    let env = Env::new();
    const SPANNING: &str = "mode: expected string, got integer. Send values";
    let run = run_registered(&env, r#"{"mode":1}"#, Some(SPANNING));
    reset_scopes_for_tests();
    let feedback = assert_bounded_refusal(&run, "spanning sentence");
    assert!(!feedback.contains(SPANNING), "{feedback}");
    assert!(!run.requests[1].contains(SPANNING), "{}", run.requests[1]);
    set_env(REGISTRY_ENV, None);
}

/// Plan C: the quoted JSON path keeps its spelling, and a registered value with a
/// spaced path is not sent.
#[test]
fn a_registered_value_with_a_spaced_path_is_not_sent() {
    let _guard = lock();
    let env = Env::new().with_tool_name("T");
    const SECRET: &str = "a b\"},{\"code";
    let raw = r#"{"mode":1,"a  b":1}"#;
    let run = run_registered(&env, raw, Some(SECRET));
    reset_scopes_for_tests();
    let feedback = assert_fail_closed_bounded(&run, "spaced path");
    assert!(!feedback.contains(SECRET), "{feedback}");
    assert!(!run.requests[1].contains(SECRET), "{}", run.requests[1]);
    assert!(feedback.contains(r#""path":"/a  b""#), "{feedback}");
    set_env(REGISTRY_ENV, None);
}

/// Plan C: an input-derived path is not rewritten by display formatting.
#[test]
fn input_path_text_is_not_rewritten() {
    let _guard = lock();
    let env = Env::new();
    let path_text: String = std::iter::once('\u{E101}')
        .chain(std::iter::repeat_n('\u{E801}', 7))
        .collect();
    let raw = format!(r#"{{"mode":1,"{path_text}":1}}"#);
    let run = run_registered(&env, &raw, None);
    reset_scopes_for_tests();
    let feedback = assert_bounded_refusal(&run, "input path");
    assert!(feedback.contains(&path_text), "{feedback:?}");
    assert!(
        feedback.contains("/mode: expected string, got integer."),
        "{feedback}"
    );
    set_env(REGISTRY_ENV, None);
}

/// Plan C: short, multibyte and marker-like registered values do not survive in
/// the request's dynamic parts.
#[test]
fn short_and_multibyte_registered_values_never_survive() {
    let _guard = lock();
    let env = Env::new();
    const SHORT: &str = "s3cr3t-8"; // exactly MIN_GENERIC_SECRET_LEN
    const MULTIBYTE: &str = "日本語秘密値テスト";
    const MARKER_LIKE: &str = "redacted-near-marker-1222";
    let raw = format!(r#"{{"mode":1,"{SHORT}":1,"{MULTIBYTE}":1,"{MARKER_LIKE}":1}}"#);
    let run = run_with_credentials(&env, &raw, &[SHORT, MULTIBYTE, MARKER_LIKE]);
    reset_scopes_for_tests();
    let feedback = assert_bounded_refusal(&run, "secret shapes");
    let host = "/mode: expected string, got integer.";
    assert!(feedback.contains(host), "{feedback}");
    let mut outside = run.requests[1].clone();
    outside = outside.replace(host, "");
    outside = outside.replace(SENTENCE, "");
    for secret in [SHORT, MULTIBYTE, MARKER_LIKE] {
        assert!(!outside.contains(secret), "`{secret}`: {outside}");
    }
    let feedback_outside = feedback.replace(host, "").replace(SENTENCE, "");
    assert!(!feedback_outside.contains(SHORT), "{feedback}");
    assert!(!feedback.contains(MULTIBYTE), "{feedback}");
    assert!(!feedback.contains(MARKER_LIKE), "{feedback}");
    set_env(REGISTRY_ENV, None);
}

/// Exactly the validator's most is marked like more, since the validator cannot tell them
/// apart; one fewer is a plain count. Both are too long for the snippet.
#[test]
fn the_count_is_marked_once_the_validator_s_limit_is_reached() {
    let _guard = lock();
    for (raw, head) in [
        (EIGHT, "violations=8+ shown=3 omitted=5+:"),
        (SEVEN, "violations=7 shown=3 omitted=4:"),
    ] {
        let env = Env::new();
        let run = run(&env, raw, false);
        let feedback = assert_bounded_refusal(&run, head);
        assert!(
            feedback.contains(&format!("schema_violation stage=received_native {head}")),
            "{feedback}"
        );
        assert_eq!(shown(&feedback).len(), 3, "{feedback}");
        set_env(REGISTRY_ENV, None);
    }
}

/// Like [`sized_keys`], with multi-byte characters in both keys: lengths are characters,
/// and the text is over 500 bytes while it is at most 500 characters. Each pointer stays
/// under the validator's 128 bytes.
fn sized_multibyte_keys(total: usize) -> (String, String, String) {
    let first = format!("a{}{}", "日".repeat(20), "x".repeat(39));
    let fixed = today(
        TOOL,
        &[("unknown_key", &format!("/{first}")), ("unknown_key", "/b")],
    )
    .chars()
    .count();
    let second = format!("b{}", "é".repeat(total - fixed));
    let expected = today(
        TOOL,
        &[
            ("unknown_key", &format!("/{first}")),
            ("unknown_key", &format!("/{second}")),
        ],
    );
    assert_eq!(expected.chars().count(), total);
    assert!(
        expected.len() > SNIPPET_LIMIT + 50,
        "{} bytes",
        expected.len()
    );
    for key in [&first, &second] {
        assert!(key.len() < 127, "{} bytes", key.len());
    }
    (first, second, expected)
}

#[test]
fn a_multibyte_refusal_of_exactly_the_snippet_limit_is_today_s_feedback_byte_for_byte() {
    let _guard = lock();
    let env = Env::new();
    let (first, second, expected) = sized_multibyte_keys(SNIPPET_LIMIT);
    let raw = json!({"mode": "fast", first.as_str(): 1, second.as_str(): 2}).to_string();
    let run = run(&env, &raw, false);
    let feedback = assert_bounded_refusal(&run, "multibyte limit");
    assert_eq!(feedback.chars().count(), SNIPPET_LIMIT);
    assert!(feedback.len() > SNIPPET_LIMIT, "{} bytes", feedback.len());
    assert_eq!(feedback, expected);
    set_env(REGISTRY_ENV, None);
}

#[test]
fn a_multibyte_refusal_one_character_over_the_limit_leads_with_the_summary() {
    let _guard = lock();
    let env = Env::new();
    let (first, second, _) = sized_multibyte_keys(SNIPPET_LIMIT + 1);
    let raw = json!({"mode": "fast", first.as_str(): 1, second.as_str(): 2}).to_string();
    let run = run(&env, &raw, false);
    let feedback = assert_bounded_refusal(&run, "multibyte limit + 1");
    assert!(
        feedback.contains("schema_violation stage=received_native violations=2 shown=2 omitted=0:"),
        "{feedback}"
    );
    assert_eq!(
        shown(&feedback),
        vec![
            ("unknown_key".to_string(), format!("/{first}")),
            ("unknown_key".to_string(), format!("/{second}")),
        ],
        "{feedback}"
    );
    set_env(REGISTRY_ENV, None);
}

/// A secret in a refusal that fits: the decision is made on the scrubbed snippet, so the
/// feedback is today's, scrubbed as today.
#[test]
fn a_fitting_refusal_with_a_secret_is_today_s_scrubbed_feedback() {
    let _guard = lock();
    for key in [DUMMY_SECRET, "my_api_key_field"] {
        let env = Env::new();
        let raw = json!({"mode": "fast", key: 1}).to_string();
        let run = run(&env, &raw, true);
        let expected = today(TOOL, &[("unknown_key", &format!("/{key}"))]);
        let scrubbed = commandagent::eval_events::body_snippet_whole_tokens(&expected);
        reset_scopes_for_tests();
        let feedback = assert_bounded_refusal(&run, key);
        assert_ne!(scrubbed, expected, "{key}: the scrub did nothing");
        // Issue #1224: a secret-like word the scope does not hold is masked in the
        // raw path, so the quoted JSON stays whole; the history rule used to
        // replace the whole JSON token.
        let sent = if key == DUMMY_SECRET {
            scrubbed
        } else {
            today(TOOL, &[("unknown_key", "<redacted>")])
        };
        assert_eq!(feedback, sent, "{key}");
        assert!(!feedback.contains(key), "{key}: {feedback}");
        assert!(!feedback.contains("schema_violation stage="), "{feedback}");
        set_env(REGISTRY_ENV, None);
    }
}

#[test]
fn a_long_pointer_is_cut_to_one_bounded_token() {
    let _guard = lock();
    let env = Env::new();
    let keys = ["a", "b", "c"].map(|first| format!("{first}{}", "k".repeat(119)));
    let raw = format!(
        r#"{{"mode":"fast","{}":1,"{}":2,"{}":3}}"#,
        keys[0], keys[1], keys[2]
    );
    let run = run(&env, &raw, false);
    let feedback = assert_bounded_refusal(&run, "long pointer");
    assert!(
        feedback.contains("violations=3 shown=3 omitted=0:"),
        "{feedback}"
    );
    let shown = shown(&feedback);
    assert_eq!(shown.len(), 3, "{feedback}");
    for (code, pointer) in &shown {
        assert_eq!(code, "unknown_key", "{feedback}");
        assert_eq!(pointer.chars().count(), 64, "{pointer}: {feedback}");
        assert!(pointer.ends_with("..."), "{pointer}: {feedback}");
    }
    set_env(REGISTRY_ENV, None);
}

#[test]
fn control_whitespace_and_invisible_characters_never_reach_the_summary() {
    let _guard = lock();
    let env = Env::new();
    let key = "a\tb\u{7}c\u{202e}d\u{fffd}e f";
    // Two long keys after it make the refusal too long for the snippet.
    let raw = json!({"mode": "fast", key: 1, "x".repeat(120): 2, "y".repeat(120): 3}).to_string();
    let run = run(&env, &raw, false);
    let feedback = assert_bounded_refusal(&run, "characters");
    let shown = shown(&feedback);
    assert_eq!(shown.len(), 3, "{feedback}");
    assert_eq!(
        shown[0],
        ("unknown_key".to_string(), "/a?b?c?d?e?f".to_string()),
        "{feedback}"
    );
    assert!(!feedback.chars().any(char::is_control), "{feedback:?}");
    let summary = summary_part(&feedback);
    for invisible in ['\u{202e}', '\u{fffd}'] {
        assert!(!summary.contains(invisible), "{summary:?}");
    }
    set_env(REGISTRY_ENV, None);
}

#[test]
fn a_registered_value_in_a_key_is_scrubbed() {
    let _guard = lock();
    let env = Env::new();
    // The cut lands inside the secret: a cut before the scrub would leave its head.
    let padded = format!("{}{DUMMY_SECRET}", "p".repeat(40));
    // A third, long key makes the refusal too long for the snippet. No key holds
    // `api_key`: that heuristic would replace the whole JSON token and make it short.
    let long = "c".repeat(100);
    let raw = format!(r#"{{"mode":"fast","{padded}":1,"{long}":2,"{DUMMY_SECRET}":3}}"#);
    let run = run(&env, &raw, true);
    reset_scopes_for_tests();
    let feedback = assert_bounded_refusal(&run, "secret");
    assert!(
        feedback.contains("violations=3 shown=3 omitted=0:"),
        "{feedback}"
    );
    for fragment in [DUMMY_SECRET, &DUMMY_SECRET[..12]] {
        assert!(!feedback.contains(fragment), "`{fragment}`: {feedback}");
        assert!(
            !run.requests[1].contains(fragment),
            "`{fragment}` in the request"
        );
    }
    set_env(REGISTRY_ENV, None);
}

/// The refusal is the same refusal: the event records the error, not the feedback, and no
/// other tool event appears.
#[test]
fn the_refusal_and_its_events_are_unchanged() {
    let _guard = lock();
    let env = Env::new();
    let run = run(&env, MANY, false);
    assert_bounded_refusal(&run, "events");
    let events = env.events();
    let names = events
        .iter()
        .filter_map(|event| event["event"].as_str())
        .filter(|name| name.starts_with("extension_tool") || name.starts_with("profile_tool"))
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        vec!["extension_tool_call", "extension_tool_rejected"],
        "{events:?}"
    );
    let rejected = events
        .iter()
        .find(|event| event["event"] == "extension_tool_rejected")
        .unwrap();
    let violations = [
        ("unknown_key", "/alpha_extra_key"),
        ("unknown_key", "/bravo_extra_key"),
        ("unknown_key", "/limits/extra_limit_key"),
        ("above_maximum", "/limits/retries"),
        ("enum_mismatch", "/mode"),
        ("string_too_long", "/name"),
        ("too_many_items", "/targets"),
        ("wrong_type", "/targets/0"),
    ]
    .map(|(code, path)| json!({"code": code, "path": path}));
    let data = json!({"stage": "received_native", "violations": violations});
    assert_eq!(
        *rejected,
        json!({
            "access": "read_only",
            "arguments": {"argument_keys": [], "argument_summaries": {}, "arguments_type": "object"},
            "event": "extension_tool_rejected",
            "name": TOOL,
            "policy": "workspace",
            "reason": format!("profile_tool_refused: schema_violation: {data}"),
            "schema_version": "1",
            "transport": "profile_tool",
        }),
    );
    set_env(REGISTRY_ENV, None);
}

// ---------------------------------------------------------------------------
// Issue #1271: an unregistered secret-like key inside a JSON Pointer path is
// masked in every rebuilt refusal. The key-like values are synthetic dummies.
// ---------------------------------------------------------------------------

#[test]
fn unregistered_secret_like_keys_in_pointer_paths_are_masked_in_rebuilt_refusals() {
    let _guard = lock();
    const SK: &str = "sk-fake-1271";
    const AIZA: &str = "AIzaFake1271";
    // `unknown_key` and `wrong_type`, with and without a send scope.
    for (mode, secret) in [
        (json!("fast"), false),
        (json!("fast"), true),
        (json!(1), false),
        (json!(1), true),
    ] {
        reset_scopes_for_tests();
        let env = Env::new().with_tool_name("T");
        let raw = json!({"mode": mode, SK: 1, "limits": {AIZA: 1}}).to_string();
        let run = run(&env, &raw, secret);
        reset_scopes_for_tests();
        let label = format!("{raw} secret={secret}");
        assert_eq!(run.executed, Vec::<Value>::new(), "{label}");
        let feedback = run.feedback();
        for fragment in [SK, AIZA] {
            assert!(!feedback.contains(fragment), "{label}: {feedback}");
        }
        assert!(
            feedback.contains("/limits/<redacted>"),
            "{label}: {feedback}"
        );
        assert!(feedback.contains("/<redacted>"), "{label}: {feedback}");
        if mode == json!(1) {
            assert!(
                feedback.contains("/mode: expected string, got integer."),
                "{label}: {feedback}"
            );
        } else {
            let refusal = quoted_refusal(&feedback);
            assert_eq!(refusal["violations"][0]["path"], "/limits/<redacted>");
            assert_eq!(refusal["violations"][1]["path"], "/<redacted>");
        }
        // The event keeps its name and the refusal's own reason.
        let events = env.events();
        let rejected = events
            .iter()
            .find(|event| event["event"] == "extension_tool_rejected")
            .expect("a rejection");
        let reason = rejected["reason"].as_str().unwrap();
        assert!(
            reason.contains(&format!("/limits/{AIZA}")),
            "{label}: {reason}"
        );
        set_env(REGISTRY_ENV, None);
    }
}

#[test]
fn unregistered_secret_like_keys_are_masked_in_wrong_type_and_union_guidance() {
    let _guard = lock();
    const SK: &str = "sk-fake-1271";
    reset_scopes_for_tests();
    let env = Env::new().with_tool_name("T");
    let raw = json!({"mode": "fast", "limits": {"retries": 1}, SK: 1, "targets": 1}).to_string();
    let wrong = run(&env, &raw, false);
    let feedback = wrong.feedback();
    assert!(!feedback.contains(SK), "{feedback}");
    assert!(
        feedback.contains("/targets: expected array, got integer."),
        "{feedback}"
    );
    set_env(REGISTRY_ENV, None);

    let env = Env::union();
    let raw =
        json!({"payload": {"requirements": [{"verification": {"checks": []}, SK: 1}]}}).to_string();
    let union = run(&env, &raw, false);
    let feedback = union.feedback();
    assert!(!feedback.contains(SK), "{feedback}");
    assert!(
        feedback.contains("/payload/requirements/0/<redacted>"),
        "{feedback}"
    );
    assert!(
        feedback.contains("/payload/requirements/0/verification/checks: "),
        "{feedback}"
    );
    set_env(REGISTRY_ENV, None);
}

#[test]
fn ordinary_paths_and_substring_sk_keys_are_not_over_redacted() {
    let _guard = lock();
    reset_scopes_for_tests();
    let env = Env::new();
    let run = run(&env, r#"{"mode":"fast","task-id":1,"skip":1}"#, false);
    let feedback = assert_bounded_refusal(&run, "ordinary");
    assert_eq!(
        feedback,
        today(
            TOOL,
            &[("unknown_key", "/skip"), ("unknown_key", "/task-id")]
        )
    );
    set_env(REGISTRY_ENV, None);
}

// ---------------------------------------------------------------------------
// Issue #1234: a `union_no_match` names the allowed variants in memory.
// ---------------------------------------------------------------------------

/// A refused call at `/payload/requirements/<index>/verification/checks` for each
/// index in `bad`, among `count` requirements. A bad element's `checks` is an array,
/// which matches neither object branch, so the nested `anyOf` refuses it; every other
/// element's `checks` is a valid object. Indices 0..count are present, so a path
/// names its true index.
fn union_payload(count: usize, bad: &[usize]) -> String {
    let requirements = (0..count)
        .map(|index| {
            let checks = if bad.contains(&index) {
                json!([{"kind": "command", "run": "ok"}])
            } else {
                json!({"kind": "command", "run": "ok"})
            };
            json!({"verification": {"checks": checks}})
        })
        .collect::<Vec<_>>();
    json!({"payload": {"requirements": requirements}}).to_string()
}

/// One refused element: the 500-character snippet keeps the path and the
/// variants the union allows.
#[test]
fn a_single_nested_union_refusal_keeps_its_path_and_variants_within_the_snippet() {
    let _guard = lock();
    let env = Env::union();
    let run = run(&env, &union_payload(9, &[8]), false);
    let feedback = assert_bounded_refusal(&run, "union single");
    assert!(
        feedback.contains("/payload/requirements/8/verification/checks"),
        "{feedback}"
    );
    // The discriminated variants are schema vocabulary, named outside the JSON.
    assert!(feedback.contains("kind=command (req: run)"), "{feedback}");
    assert!(feedback.contains("kind=assert (req: expect)"), "{feedback}");
    set_env(REGISTRY_ENV, None);
}

/// Several refused elements: the hint leads with the first path and its variants,
/// which stay inside the bounded snippet, and the run goes on.
#[test]
fn a_multi_element_union_refusal_keeps_the_first_path_and_variants() {
    let _guard = lock();
    let env = Env::union();
    let run = run(&env, &union_payload(7, &[3, 6]), false);
    let feedback = assert_bounded_refusal(&run, "union multi");
    assert!(
        feedback.chars().count() <= SNIPPET_LIMIT,
        "{}: {feedback}",
        feedback.chars().count()
    );
    // The earlier index leads the hint; both are violations in the summary.
    assert!(
        feedback.contains("/payload/requirements/3/verification/checks"),
        "{feedback}"
    );
    assert!(feedback.contains("kind=command (req: run)"), "{feedback}");
    assert!(
        feedback.contains("violations=2 shown=2 omitted=0:"),
        "{feedback}"
    );
    set_env(REGISTRY_ENV, None);
}

/// Issue #1234 (fail-closed): a registered value equal to schema vocabulary is
/// masked, and the run still goes on without sending the value.
#[test]
fn a_registered_value_in_union_vocabulary_is_not_sent() {
    let _guard = lock();
    let env = Env::union();
    const SECRET: &str = "kind=command";
    let run = run_registered(&env, &union_payload(9, &[8]), Some(SECRET));
    reset_scopes_for_tests();
    let feedback = assert_bounded_refusal(&run, "union secret");
    assert!(!feedback.contains(SECRET), "{feedback}");
    assert!(!feedback.contains("kind=command"), "{feedback}");
    assert!(!run.requests[1].contains(SECRET), "{}", run.requests[1]);
    // The path and the other variant still reach the model.
    assert!(
        feedback.contains("/payload/requirements/8/verification/checks"),
        "{feedback}"
    );
    assert!(feedback.contains("kind=assert (req: expect)"), "{feedback}");
    set_env(REGISTRY_ENV, None);
}

/// Issue #1234: `union_no_match`'s internal variants never reach the event's
/// reason, the saved session, or another refusal's bytes.
#[test]
fn the_union_variants_never_reach_the_event_reason_or_session() {
    let _guard = lock();
    let env = Env::union();
    let run = run(&env, &union_payload(9, &[8]), false);
    assert_bounded_refusal(&run, "union events");
    let events = env.events();
    let rejected = events
        .iter()
        .find(|event| event["event"] == "extension_tool_rejected")
        .expect("a rejection");
    let expected = format!(
        "profile_tool_refused: schema_violation: {}",
        json!({
            "stage": "received_native",
            "violations": [{
                "code": "union_no_match",
                "path": "/payload/requirements/8/verification/checks",
            }],
        })
    );
    assert_eq!(rejected["reason"], expected, "{events:?}");
    let reason = rejected["reason"].as_str().unwrap();
    assert!(!reason.contains("kind=command"), "{reason}");
    assert!(!reason.contains("req:"), "{reason}");
    set_env(REGISTRY_ENV, None);
}

// ---------------------------------------------------------------------------
// Issue #1224: every rebuilt refusal is scrubbed in its final form.
// ---------------------------------------------------------------------------

/// The fixed refusal sent instead of a refusal the scrub would break.
const FIXED_REFUSAL: &str = "The tool call was rejected because its arguments did not match the tool schema. Retry with a valid JSON object that matches the schema.";

/// The quoted refusal JSON of a model-facing message.
fn quoted_refusal(feedback: &str) -> Value {
    let (_, data) = feedback
        .split_once(&format!("{LOST} "))
        .unwrap_or_else(|| panic!("no quoted refusal: {feedback}"));
    serde_json::Deserializer::from_str(data)
        .into_iter::<Value>()
        .next()
        .unwrap()
        .unwrap_or_else(|error| panic!("{error}: {feedback}"))
}

/// One refusal made with no value registered, then the same session resumed with
/// `credentials`, which only the resumed send knows.
fn resumed_with(env: &Env, raw: &str, credentials: &[&str]) -> String {
    register_read_executor(RUNTIME, Arc::new(RecordingReader::default()));
    let mut session = SessionSnapshot::new();
    let mut send = |replies: Vec<String>, credentials: &[&str]| {
        let http = FakeHttp::start(replies);
        let mut config = env.config();
        config.lm_studio_host = http.url.clone();
        if !credentials.is_empty() {
            let mut catalog = SecretCatalog::new();
            for credential in credentials {
                catalog
                    .register_credential("DUMMY_API_KEY", credential)
                    .unwrap();
            }
            install_scope(catalog, Some(&env.root), config.eval_events_path.as_deref());
        }
        let mut client = client_from_config(&config, false).unwrap();
        run_session_with_outcome_with_ui(
            client.as_mut(),
            &mut session,
            "Submit the object.",
            &[],
            &config,
            &NOOP_UI,
        )
        .unwrap();
        http.finish()
    };
    reset_scopes_for_tests();
    send(vec![tool_reply(env.tool, raw), text_reply("done")], &[]);
    let requests = send(vec![text_reply("done")], credentials);
    reset_scopes_for_tests();
    let body: Value = serde_json::from_str(&requests[0]).unwrap();
    let message = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool")
        .expect("the stored refusal is sent again");
    message["content"].as_str().unwrap().to_string()
}

/// The auxiliary heuristics reach inside the quoted JSON, on the size-less and on
/// the `wrong_type` path, and leave it valid.
#[test]
fn the_quoted_json_takes_the_secret_word_and_home_path_heuristics() {
    let _guard = lock();
    for (key, path) in [
        ("my_api_key_field", "<redacted>"),
        ("/Users/alice/n", "//Users/<user>/n"),
    ] {
        for mode in [json!("fast"), json!(1)] {
            let env = Env::new().with_tool_name("T");
            let raw = json!({"mode": mode, key: 1}).to_string();
            let run = run(&env, &raw, true);
            reset_scopes_for_tests();
            assert_eq!(run.executed, Vec::<Value>::new(), "{raw}");
            let feedback = run.feedback();
            for word in ["my_api_key_field", "alice"] {
                assert!(!feedback.contains(word), "`{word}`: {feedback}");
            }
            let refusal = quoted_refusal(&feedback);
            assert!(
                refusal["violations"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|violation| violation["path"] == path),
                "`{path}`: {feedback}"
            );
            set_env(REGISTRY_ENV, None);
        }
    }
}

/// A heuristic writes the send scope's own marker, which is not the default one
/// when a registered value is part of the default. The value is shaped like a
/// marker.
#[test]
fn a_marker_shaped_value_changes_the_marker_the_heuristics_write() {
    let _guard = lock();
    let env = Env::new();
    const SHAPED: &str = "redacted>";
    let raw = json!({"mode": "fast", "my_api_key_field": 1}).to_string();
    let run = run_registered(&env, &raw, Some(SHAPED));
    reset_scopes_for_tests();
    let feedback = run.feedback();
    assert!(!feedback.contains(SHAPED), "{feedback}");
    assert!(!feedback.contains("my_api_key_field"), "{feedback}");
    assert_eq!(
        quoted_refusal(&feedback)["violations"][0]["path"],
        "[redacted]",
        "{feedback}"
    );
    set_env(REGISTRY_ENV, None);
}

/// A value that only the resumed send knows, running from an input key into the
/// host's JSON and text, would break the rebuilt refusal. The fixed refusal is
/// sent. A short multibyte value inside the path alone is masked there.
#[test]
fn a_resumed_value_across_the_path_and_the_host_text_is_not_sent() {
    let _guard = lock();
    for spanning in [r#"zeta"}]}. Retry"#, "鍵zeta\"}]}"] {
        let env = Env::new();
        let raw = json!({"mode": "fast", "鍵zeta": 1}).to_string();
        let feedback = resumed_with(&env, &raw, &[spanning]);
        assert_eq!(feedback, FIXED_REFUSAL, "{spanning}");
        set_env(REGISTRY_ENV, None);
    }
    const SHORT: &str = "鍵の値はひみつだ";
    let env = Env::new();
    let raw = json!({"mode": "fast", SHORT: 1}).to_string();
    let feedback = resumed_with(&env, &raw, &[SHORT]);
    assert!(!feedback.contains(SHORT), "{feedback}");
    assert_eq!(
        quoted_refusal(&feedback)["violations"][0]["path"],
        "/<redacted>",
        "{feedback}"
    );
    set_env(REGISTRY_ENV, None);
}

/// A refusal with a size: a value that exists only once the numbers are back,
/// running into the host text, and a value that masks the marker's and the first
/// key's join, both give the fixed refusal. A value inside the phrase alone is
/// masked and the JSON stays.
#[test]
fn a_size_refusal_is_scrubbed_after_its_numbers_are_back() {
    let _guard = lock();
    let raw = format!(r#"{{"mode":"{}"}}"#, "a".repeat(70_000));
    for spanning in [r#""bytes"}}]}. Retry"#, r#"schema_violation: {"stage""#] {
        let env = Env::new();
        let run = run_registered(&env, &raw, Some(spanning));
        reset_scopes_for_tests();
        assert_eq!(run.executed, Vec::<Value>::new(), "{spanning}");
        assert_eq!(run.feedback(), FIXED_REFUSAL, "{spanning}");
        assert!(!run.requests[1].contains(spanning), "{spanning}");
        set_env(REGISTRY_ENV, None);
    }
    const PHRASE: &str = "limit 65536";
    let env = Env::new();
    let run = run_registered(&env, &raw, Some(PHRASE));
    reset_scopes_for_tests();
    let feedback = run.feedback();
    assert!(!feedback.contains(PHRASE), "{feedback}");
    let violation = &quoted_refusal(&feedback)["violations"][0];
    assert_eq!(violation["size"]["limit"], 65536, "{feedback}");
    assert!(
        violation["detail"]
            .as_str()
            .unwrap()
            .ends_with(", <redacted>"),
        "{feedback}"
    );
    set_env(REGISTRY_ENV, None);
}

/// A pinned process starts only on macOS. There a refused argument still starts nothing:
/// the same tool commits a valid call, so a missing commit is the refusal's, and the
/// summary reaches the model as it does for a read tool.
#[cfg(target_os = "macos")]
mod process {
    use commandagent::tools::profile_tools::directory_pin;
    use serde_json::{Value, json};

    use super::{
        Env, MANY, PROCESS_PROFILE, PROCESS_TOOL, PROCESS_TOOL_ID, REGISTRY_ENV, run, schema,
        set_env, sha256, shown,
    };

    const OUTPUT: &str = "config/settings.json";
    const CANDIDATE: &[u8] = b"{\"mode\":\"fast\"}\n";

    fn encode_base64(bytes: &[u8]) -> String {
        const SYMBOLS: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut text = String::new();
        for chunk in bytes.chunks(3) {
            let mut word = [0u8; 3];
            word[..chunk.len()].copy_from_slice(chunk);
            let word = u32::from(word[0]) << 16 | u32::from(word[1]) << 8 | u32::from(word[2]);
            for index in 0..4 {
                if index <= chunk.len() {
                    text.push(SYMBOLS[(word >> (18 - 6 * index) & 63) as usize] as char);
                } else {
                    text.push('=');
                }
            }
        }
        text
    }

    /// A fixed script for `/bin/bash`: it repeats the request's pins and proposes
    /// `CANDIDATE`. No part of it comes from a model.
    fn script() -> String {
        format!(
            r#"IFS= read -r request
take() {{ local pattern="\"$1\":\"([^\"]+)\""; [[ $request =~ $pattern ]] && printf -v "$2" '%s' "${{BASH_REMATCH[1]}}"; }}
take request_id rid; take tool_id tid; take runtime_sha256 run; take input_revision rev; take schema_sha256 sch
printf '%s' "{{\"protocol\":\"profile-tool.result/v1\",\"request_id\":\"$rid\",\"tool_id\":\"$tid\",\"runtime_sha256\":\"$run\",\"input_revision\":\"$rev\",\"schema_sha256\":\"$sch\",\"checks\":[{{\"id\":\"shape\",\"status\":\"passed\"}}],\"outputs\":[{{\"id\":\"artifact\",\"sha256\":\"{digest}\",\"bytes_base64\":\"{encoded}\"}}],\"diagnostics\":[]}}"
"#,
            digest = sha256(CANDIDATE),
            encoded = encode_base64(CANDIDATE),
        )
    }

    fn process_env() -> Env {
        let mut env = Env::new();
        let directory = env.operator.join("tools").join(PROCESS_TOOL_ID);
        std::fs::create_dir_all(&directory).unwrap();
        let script_path = directory.join("tool.sh");
        std::fs::write(&script_path, script()).unwrap();
        let shell = std::fs::canonicalize("/bin/bash").unwrap();
        let schema = schema();
        let descriptor = json!({
            "protocol": "profile-tool.descriptor/v1",
            "tool_id": PROCESS_TOOL_ID,
            "name": PROCESS_TOOL,
            "version": "1.0.0",
            "description": "Propose one artifact for a synthetic fixture.",
            "effect": "propose-artifacts",
            "parameters": [],
            "schema_sha256": sha256(serde_json::to_string(&schema).unwrap().as_bytes()),
            "schema": schema,
            "runtime": {"kind": "pinned_process", "id": "fixed-script"},
            "limits": {"max_input_bytes": 1 << 20, "max_output_bytes": 64 * 1024},
            "process": {
                "protocol": "profile-tool.process/v1",
                "executable": {
                    "path": shell,
                    "sha256": sha256(&std::fs::read(&shell).unwrap()),
                },
                "dependency_directories": [{
                    "path": directory,
                    "sha256": directory_pin(&directory).unwrap(),
                }],
                "argv": [script_path],
                "cwd": directory,
                "env": {"TOOL_MODE": "fixture"},
                "limits": {"timeout_ms": 10_000, "max_result_bytes": 64 * 1024},
                "outputs": [{"id": "artifact", "path": OUTPUT}],
            },
        });
        env.write_descriptor(PROCESS_TOOL_ID, &descriptor);
        env.profile = PROCESS_PROFILE;
        env.tool = PROCESS_TOOL;
        env
    }

    fn commits(events: &[Value]) -> usize {
        events
            .iter()
            .filter(|event| event["event"] == "profile_tool_commit")
            .count()
    }

    #[test]
    fn a_refused_argument_starts_no_process_and_the_summary_reaches_the_model() {
        let _guard = super::lock();
        // The witness: a valid call to the same tool starts it and commits.
        let env = process_env();
        let valid = run(&env, r#"{"mode":"fast"}"#, false);
        assert_eq!(valid.result.as_deref(), Ok("done"));
        assert_eq!(std::fs::read(env.root.join(OUTPUT)).unwrap(), CANDIDATE);
        assert_eq!(commits(&env.events()), 1, "{:?}", env.events());

        let env = process_env();
        let refused = run(&env, MANY, false);
        let feedback = super::assert_bounded_refusal(&refused, "process");
        assert!(
            feedback.contains("stage=received_native violations=8+ shown=3 omitted=5+:"),
            "{feedback}"
        );
        assert_eq!(shown(&feedback).len(), 3, "{feedback}");
        assert!(!env.root.join(OUTPUT).exists(), "a process committed");
        let events = env.events();
        assert_eq!(commits(&events), 0, "{events:?}");
        let rejected = events
            .iter()
            .filter(|event| event["event"] == "profile_tool_effect_rejected")
            .collect::<Vec<_>>();
        assert_eq!(rejected.len(), 1, "{events:?}");
        assert_eq!(rejected[0]["kind"], "schema_violation", "{events:?}");
        // Nothing ran, so nothing was said.
        assert_eq!(rejected[0]["diagnostics"], json!([]), "{events:?}");
        assert_eq!(rejected[0]["stderr_tail"], "", "{events:?}");
        set_env(REGISTRY_ENV, None);
    }

    /// Issue #1222: the event's reason is the rendered refusal exactly; the type
    /// guidance lives outside that JSON, so the event keeps today's bytes.
    #[test]
    fn a_short_wrong_type_reason_is_the_rendered_refusal_exactly() {
        let _guard = super::lock();
        let env = process_env();
        let refused = run(&env, r#"{"mode":1}"#, false);
        super::assert_bounded_refusal(&refused, "process wrong type");
        let events = env.events();
        let rejected = events
            .iter()
            .find(|event| event["event"] == "profile_tool_effect_rejected")
            .unwrap_or_else(|| panic!("no rejection: {events:?}"));
        let expected = json!({
            "stage": "received_native",
            "violations": [{"code": "wrong_type", "path": "/mode"}],
        })
        .to_string();
        assert_eq!(rejected["reason"], expected, "{events:?}");
        let reason = rejected["reason"].as_str().unwrap();
        assert!(!reason.contains("expected"), "{reason}");
        assert!(!reason.contains("got"), "{reason}");
        assert_eq!(rejected["kind"], "schema_violation", "{events:?}");
        set_env(REGISTRY_ENV, None);
    }
}
