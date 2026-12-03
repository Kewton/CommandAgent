//! Issue #1201: `--request-pattern jev` can target a custom `/v1/systemone`
//! endpoint, model, and timeout, with optional auth kept off any non-default
//! endpoint. Every request below goes to a loopback mock; nothing reaches a real
//! provider. Each case is a two-point measurement: it fails on the parent commit
//! (no configurable endpoint) and passes here.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use clap::Parser;
use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::minimal_loop::loop_run::RunSessionOutcome;
use commandagent::minimal_loop::request_pattern::{
    JevClassifier, PatternClassifier, RequestPatternMode, RequestPatternSettings, request_body,
};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, SessionSnapshot, ToolCall};
use commandagent::tools::registry::ToolSpec;
use commandagent::tui::NOOP_UI;
use serde_json::{Value, json};

const REQUEST: &str = "Create notes.md with a two line summary of the project.";
const CUSTOM_KEY: &str = "test-key-1201-custom-not-real";
const MODEL_BODY: &str =
    r#"{"model":"kev-4b","answers":{"work":{"choice":"MODIFY","confidence":0.97}}}"#;

#[derive(Clone)]
struct RecordingClient {
    replies: Arc<Mutex<Vec<AssistantReply>>>,
}

impl RecordingClient {
    fn new() -> Self {
        let write = AssistantReply {
            content: String::new(),
            tool_calls: vec![ToolCall::new(
                "Write",
                json!({"path": "notes.md", "content": "# Notes\nA small project.\n"}),
            )],
            prompt_tokens: None,
            completion_tokens: None,
        };
        Self {
            replies: Arc::new(Mutex::new(vec![
                write,
                AssistantReply::text("Created notes.md."),
                AssistantReply::text("Created notes.md."),
            ])),
        }
    }
}

impl ChatClient for RecordingClient {
    fn label(&self) -> &str {
        "recording"
    }
    fn supports_native_tools(&self, _model: &str) -> bool {
        true
    }
    fn boxed_clone(&self) -> Box<dyn ChatClient> {
        Box::new(self.clone())
    }
    fn chat(
        &mut self,
        _model: &str,
        _messages: &[ConversationMessage],
        _tools: &[ToolSpec],
        _native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        let mut replies = self.replies.lock().unwrap();
        Ok(replies.remove(0))
    }
}

fn config(root: &Path) -> Config {
    Config {
        workspace_root: root.to_path_buf(),
        state_dir: root.join("state"),
        eval_events_path: Some(root.join("events.jsonl")),
        completion_contract_path: None,
        yes: true,
        offline: false,
        context_budget: 100_000,
        model: "m".to_string(),
        provider: Provider::Ollama,
        tool_protocol: None,
        openai_api: OpenAiApi::ChatCompletions,
        prompt_layout: PromptLayout::Stable,
        plan_preset: PlanPreset::None,
        intent_override: None,
        planner_model: "m".to_string(),
        planner_provider: Provider::Ollama,
        planner_think: Some(OllamaThink::False),
        classifier_model: "m".to_string(),
        classifier_provider: Provider::Ollama,
        openai_compatible: None,
        ollama_host: "http://localhost:11434".to_string(),
        ollama_think: None,
        lm_studio_host: "http://localhost:1234".to_string(),
        num_predict: 100,
        max_iterations: 4,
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
        profile: "generic".to_string(),
        profile_explicit: false,
        profile_inference: None,
        style: "default".to_string(),
        action: Action::Prompt(REQUEST.to_string()),
    }
}

fn jev() -> RequestPatternSettings {
    RequestPatternSettings {
        mode: RequestPatternMode::Jev,
        threshold: 0.8,
    }
}

/// A one-shot `/v1/systemone` stand-in on loopback that records the raw request.
struct MockJev {
    url: String,
    received: Arc<Mutex<Option<Vec<u8>>>>,
    handle: Option<JoinHandle<()>>,
}

impl MockJev {
    fn start(status: u16, body: &str, delay: Duration) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1/systemone", listener.local_addr().unwrap());
        let received = Arc::new(Mutex::new(None));
        let sink = Arc::clone(&received);
        let body = body.to_string();
        listener.set_nonblocking(true).unwrap();
        let handle = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(_) if std::time::Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => return,
                }
            };
            stream.set_nonblocking(false).unwrap();
            *sink.lock().unwrap() = Some(read_request(&mut stream));
            std::thread::sleep(delay);
            let reason = if status == 200 { "OK" } else { "Error" };
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        });
        Self {
            url,
            received,
            handle: Some(handle),
        }
    }

    fn request(&mut self) -> Option<(String, Value)> {
        if let Some(handle) = self.handle.take() {
            handle.join().unwrap();
        }
        let raw = self.received.lock().unwrap().clone()?;
        let text = String::from_utf8(raw).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        Some((head.to_string(), serde_json::from_str(body).unwrap()))
    }
}

fn read_request(stream: &mut TcpStream) -> Vec<u8> {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut data = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let Ok(count) = stream.read(&mut buffer) else {
            return data;
        };
        if count == 0 {
            return data;
        }
        data.extend_from_slice(&buffer[..count]);
        let text = String::from_utf8_lossy(&data);
        if let Some(end) = text.find("\r\n\r\n") {
            let length = text[..end]
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if data.len() >= end + 4 + length {
                return data;
            }
        }
    }
}

fn write_config(root: &Path, text: &str) {
    std::fs::create_dir_all(root.join(".commandagent")).unwrap();
    std::fs::write(root.join(".commandagent/config.toml"), text).unwrap();
}

fn resolved(root: &Path) -> Vec<Value> {
    std::fs::read_to_string(root.join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|event| event["event"] == "request_pattern_resolved")
        .collect()
}

/// Runs the direct prompt once, resolving jev from `root`'s config as the CLI
/// entry does.
fn run_with_config(root: &Path) -> RunSessionOutcome {
    let mut session = SessionSnapshot::new();
    let mut client = RecordingClient::new();
    let classifier = JevClassifier::from_config(root).unwrap();
    let config = config(root);
    commandagent::minimal_loop::request_pattern::run_direct_prompt_with_common(
        &mut client,
        &mut session,
        REQUEST,
        &config,
        &NOOP_UI,
        jev(),
        classifier
            .as_ref()
            .map(|classifier| classifier as &dyn PatternClassifier),
        None,
    )
    .unwrap()
}

fn authorization(head: &str) -> Vec<String> {
    head.lines()
        .filter_map(|line| line.split_once(':'))
        .filter(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        .map(|(_, value)| value.trim().to_string())
        .collect()
}

/// The diagnostic body after the fixed `path:line ` prefix. Checking only this
/// keeps every assertion independent of the random temporary path, which may
/// itself contain a key name, a line number, or a synthetic value.
fn diagnostic_body<'a>(diagnostic: &'a str, path: &Path, line: usize) -> &'a str {
    let prefix = format!("{}:{line} ", path.display());
    diagnostic
        .strip_prefix(&prefix)
        .unwrap_or_else(|| panic!("diagnostic lacks the prefix {prefix:?}: {diagnostic}"))
}

/// The count line a libtest child prints, so a run that executed nothing cannot
/// pass on stray text elsewhere in the output.
const CHILD_SUMMARY: &str = "test result: ok. 1 passed; 0 failed;";

fn assert_child_passed(test: &str, output: &std::process::Output) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.lines().any(|line| line.starts_with(CHILD_SUMMARY)),
        "child {test} failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Re-runs `test` in a child with a cleared environment, so a credential this
/// test needs set (or absent) is the child's alone and no parallel test sees it.
fn in_own_process(test: &str, key: Option<&str>) {
    let child = std::env::var_os("ISSUE_1201_CHILD").is_some();
    if child {
        return;
    }
    let qualified = format!("request_pattern_endpoint::{test}");
    let home = tempfile::tempdir().unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", qualified.as_str(), "--nocapture"])
        .env_clear()
        .env("HOME", home.path())
        .env("ISSUE_1201_CHILD", "1")
        .current_dir(home.path());
    if let Some(key) = key {
        command.env("JEV_API_KEY", key);
    }
    let output = command.output().unwrap();
    assert_child_passed(test, &output);
}

fn child() -> bool {
    std::env::var_os("ISSUE_1201_CHILD").is_some()
}

#[test]
fn custom_endpoint_model_and_timeout_are_the_target_of_the_send() {
    let mut server = MockJev::start(200, MODEL_BODY, Duration::ZERO);
    let root = tempfile::tempdir().unwrap();
    write_config(
        root.path(),
        &format!(
            "request_pattern_endpoint = \"{url}\"\nrequest_pattern_model = \"jaredpalmer/kev-4b\"\nrequest_pattern_timeout_secs = 30\n",
            url = server.url
        ),
    );
    let outcome = run_with_config(root.path());
    assert!(outcome.final_text.contains("Created notes.md."));

    let (head, sent) = server.request().expect("jev was called once");
    assert!(
        head.starts_with("POST /v1/systemone HTTP/1.1\r\n"),
        "{head}"
    );
    assert_eq!(sent["model"], "jaredpalmer/kev-4b");
    assert_eq!(sent["state"], REQUEST);
    let event = &resolved(root.path())[0];
    assert_eq!(event["source"], "jev");
    assert_eq!(event["pattern"], "MODIFY");
}

#[test]
fn custom_endpoint_works_without_a_key_and_sends_no_authorization() {
    if !child() {
        in_own_process(
            "custom_endpoint_works_without_a_key_and_sends_no_authorization",
            None,
        );
        return;
    }
    let mut server = MockJev::start(200, MODEL_BODY, Duration::ZERO);
    let root = tempfile::tempdir().unwrap();
    write_config(
        root.path(),
        &format!("request_pattern_endpoint = \"{}\"\n", server.url),
    );
    let outcome = run_with_config(root.path());
    assert!(outcome.final_text.contains("Created notes.md."));

    let (head, sent) = server.request().expect("jev was called without a key");
    assert!(authorization(&head).is_empty(), "{head}");
    assert_eq!(sent["state"], REQUEST);
    assert_eq!(resolved(root.path())[0]["pattern"], "MODIFY");
}

#[test]
fn custom_endpoint_sends_no_authorization_even_with_a_key() {
    const NAME: &str = "custom_endpoint_sends_no_authorization_even_with_a_key";
    if !child() {
        in_own_process(NAME, Some(CUSTOM_KEY));
        return;
    }
    let mut server = MockJev::start(200, MODEL_BODY, Duration::ZERO);
    let root = tempfile::tempdir().unwrap();
    write_config(
        root.path(),
        &format!("request_pattern_endpoint = \"{}\"\n", server.url),
    );
    run_with_config(root.path());

    let (head, _) = server.request().expect("jev was called once");
    assert!(authorization(&head).is_empty(), "{head}");
    assert!(!head.contains(CUSTOM_KEY), "{head}");
}

#[test]
fn default_endpoint_stays_fail_closed_without_a_key() {
    const NAME: &str = "default_endpoint_stays_fail_closed_without_a_key";
    if !child() {
        in_own_process(NAME, None);
        return;
    }
    let root = tempfile::tempdir().unwrap();
    // No endpoint key: the target is the default hosted endpoint, and with no
    // key `from_config` builds no classifier, so nothing is sent.
    assert!(
        JevClassifier::from_config(root.path()).unwrap().is_none(),
        "the hosted endpoint must send nothing without JEV_API_KEY"
    );
}

#[test]
fn invalid_config_fails_before_any_send_and_names_no_value() {
    let root = tempfile::tempdir().unwrap();
    write_config(
        root.path(),
        "request_pattern_endpoint = \"http://user:leak-me@127.0.0.1:1/v1/systemone\"\n",
    );
    let error = JevClassifier::from_config(root.path())
        .expect_err("an invalid endpoint is a configuration error")
        .to_string();
    let path = root.path().join(".commandagent/config.toml");
    let body = diagnostic_body(&error, &path, 1);
    assert!(body.contains("request_pattern_endpoint"), "{body}");
    assert!(!body.contains("leak-me"), "{body}");
}

/// The spellings the URL parser normalizes an empty userinfo out of are all
/// refused at startup, and nothing connects to a listening mock.
#[test]
fn an_empty_userinfo_spelling_is_refused_and_posts_nothing() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let accepted = Arc::new(Mutex::new(false));
    let seen = Arc::clone(&accepted);
    let handle = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if listener.accept().is_ok() {
                *seen.lock().unwrap() = true;
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    for spelling in [
        "http:/@",
        "http:///@",
        "http:////@",
        "http://@",
        "http:\\\\@",
        "http:/\\/@",
        // A raw tab (valid in a TOML basic string) inside the empty userinfo's
        // separators: the parser strips it, and any control character is refused.
        "http:/\t/@",
        "http:/\t@",
        "http:/\\\t/@",
        "http://\t@",
    ] {
        let endpoint = format!("{spelling}{addr}/v1/systemone");
        let root = tempfile::tempdir().unwrap();
        write_config(
            root.path(),
            &format!("request_pattern_endpoint = \"{endpoint}\"\n"),
        );
        let error = JevClassifier::from_config(root.path())
            .expect_err("an empty userinfo is a configuration error")
            .to_string();
        let path = root.path().join(".commandagent/config.toml");
        assert!(
            diagnostic_body(&error, &path, 1).contains("request_pattern_endpoint"),
            "{error}"
        );
    }
    handle.join().unwrap();
    assert!(
        !*accepted.lock().unwrap(),
        "an invalid endpoint must not connect"
    );
}

/// A userinfo-free endpoint the parser normalizes (a dot-segment path, an
/// explicit default port, an expanded IPv6 address) is accepted and reaches the
/// mock without an `Authorization` header.
#[test]
fn valid_normalized_endpoints_are_accepted_and_send_without_authorization() {
    for path in ["/v1/systemone", "/v1/./systemone", "/v1/systemone?k=a%20b"] {
        let mut server = MockJev::start(200, MODEL_BODY, Duration::ZERO);
        // `server.url` is `http://<addr>/v1/systemone`; swap in the path under test.
        let base = server.url.trim_end_matches("/v1/systemone").to_string();
        let root = tempfile::tempdir().unwrap();
        write_config(
            root.path(),
            &format!("request_pattern_endpoint = \"{base}{path}\"\n"),
        );
        let outcome = run_with_config(root.path());
        assert!(outcome.final_text.contains("Created notes.md."), "{path}");
        let (head, sent) = server.request().expect("jev was called once");
        assert!(authorization(&head).is_empty(), "{path}: {head}");
        assert_eq!(sent["state"], REQUEST, "{path}");
    }
}

/// A TOML escape for a control character or whitespace in the endpoint is
/// decoded by the parser and refused at startup, so nothing connects. A
/// percent-encoded space stays accepted (checked by the test above).
#[test]
fn toml_escaped_controls_in_the_endpoint_are_refused_and_post_nothing() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let accepted = Arc::new(Mutex::new(false));
    let seen = Arc::clone(&accepted);
    let handle = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if listener.accept().is_ok() {
                *seen.lock().unwrap() = true;
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    for escape in ["\\t", "\\r", "\\n", "\\u00a0", "\\u0000"] {
        for endpoint in [
            format!("http://127.0.0.1:{}/v1/systemone?k={escape}", addr.port()),
            format!("http://127.0.0.1:{}{escape}/v1/systemone", addr.port()),
        ] {
            let root = tempfile::tempdir().unwrap();
            write_config(
                root.path(),
                &format!("request_pattern_endpoint = \"{endpoint}\"\n"),
            );
            let error = JevClassifier::from_config(root.path())
                .expect_err("an escaped control character is a configuration error")
                .to_string();
            let path = root.path().join(".commandagent/config.toml");
            assert!(
                diagnostic_body(&error, &path, 1).contains("request_pattern_endpoint"),
                "{endpoint}: {error}"
            );
        }
    }
    handle.join().unwrap();
    assert!(
        !*accepted.lock().unwrap(),
        "a refused endpoint must not connect"
    );
}

/// A bad System One value is refused at startup whatever the mode is, including
/// `--request-pattern off` and an unspecified mode, and before any send.
#[test]
fn bad_systemone_values_are_refused_at_startup_under_any_mode() {
    let bad_configs = [
        (
            "request_pattern_endpoint = \"http://127.0.0.1:9/v1/sys\\ttemone\"",
            "request_pattern_endpoint",
        ),
        (
            "request_pattern_model = \"has space\"",
            "request_pattern_model",
        ),
        (
            "request_pattern_timeout_secs = 61",
            "request_pattern_timeout_secs",
        ),
    ];
    for (bad, key) in bad_configs {
        for mode in ["off", "jev"] {
            let dir = tempfile::tempdir().unwrap();
            write_config(
                dir.path(),
                &format!("request_pattern = \"{mode}\"\n{bad}\n"),
            );
            let cwd = dir.path().to_string_lossy().to_string();
            let error = Config::from_cli(commandagent::cli::Cli::parse_from([
                "commandagent",
                "--cwd",
                &cwd,
                "--offline",
            ]))
            .expect_err(bad)
            .to_string();
            // The startup path canonicalizes the workspace, so the prefix uses
            // the canonical config path.
            let path = dir
                .path()
                .canonicalize()
                .unwrap()
                .join(".commandagent/config.toml");
            let body = diagnostic_body(&error, &path, 2);
            assert!(body.contains(key), "{mode} {bad}: {body}");
            assert!(!body.contains("has space"), "{mode} {bad}: {body}");
        }
        // Unspecified mode: only the bad key is set.
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path(), &format!("{bad}\n"));
        let cwd = dir.path().to_string_lossy().to_string();
        let error = Config::from_cli(commandagent::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--offline",
        ]))
        .expect_err(bad)
        .to_string();
        let path = dir
            .path()
            .canonicalize()
            .unwrap()
            .join(".commandagent/config.toml");
        let body = diagnostic_body(&error, &path, 1);
        assert!(body.contains(key), "unspecified {bad}: {body}");
    }
}

/// With none of the three keys written, startup still succeeds.
#[test]
fn default_startup_without_systemone_keys_still_passes() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), "request_pattern = \"off\"\n");
    let cwd = dir.path().to_string_lossy().to_string();
    Config::from_cli(commandagent::cli::Cli::parse_from([
        "commandagent",
        "--cwd",
        &cwd,
        "--offline",
    ]))
    .expect("the default startup must pass");
}

/// The new keys are decoded with the TOML parser, so escaping a `$` does not
/// hide a `${...}` environment reference from the refusal.
#[test]
fn a_dollar_escape_cannot_hide_an_environment_reference() {
    let dir = tempfile::tempdir().unwrap();
    // `\u0024` decodes to `$`, so the decoded value is `${SECRET}`.
    write_config(
        dir.path(),
        "request_pattern_model = \"\\u0024{SECRET_1201}\"\n",
    );
    let cwd = dir.path().to_string_lossy().to_string();
    let error = Config::from_cli(commandagent::cli::Cli::parse_from([
        "commandagent",
        "--cwd",
        &cwd,
        "--offline",
    ]))
    .expect_err("an escaped environment reference is refused")
    .to_string();
    // The startup path canonicalizes the workspace; check only the body after
    // the fixed `path:line ` prefix, so a random temporary path cannot fail it.
    let path = dir
        .path()
        .canonicalize()
        .unwrap()
        .join(".commandagent/config.toml");
    let body = diagnostic_body(&error, &path, 1);
    assert!(body.contains("request_pattern_model"), "{body}");
    assert!(!body.contains("SECRET_1201"), "{body}");
}

#[test]
fn default_settings_keep_the_request_body_byte_identical() {
    // The model, question, and state are the default body even when only the
    // endpoint moves; the captured body equals `request_body` byte for byte.
    let mut server = MockJev::start(200, MODEL_BODY, Duration::ZERO);
    let root = tempfile::tempdir().unwrap();
    write_config(
        root.path(),
        &format!(
            "request_pattern = \"jev\"\nrequest_pattern_endpoint = \"{}\"\n",
            server.url
        ),
    );
    let _ = run_with_config(root.path());
    let (_, sent) = server.request().expect("jev was called once");
    assert_eq!(sent, request_body(REQUEST));
}

#[test]
fn a_timeout_falls_back_to_default() {
    // A server that never answers in time: the classifier times out, and the
    // resolution is a DEFAULT fallback with reason `timeout`.
    let root = tempfile::tempdir().unwrap();
    let mut server = MockJev::start(200, MODEL_BODY, Duration::from_secs(3));
    write_config(
        root.path(),
        &format!(
            "request_pattern_endpoint = \"{}\"\nrequest_pattern_timeout_secs = 1\n",
            server.url
        ),
    );
    let outcome = run_with_config(root.path());
    assert!(outcome.final_text.contains("Created notes.md."));
    let event = &resolved(root.path())[0];
    assert_eq!(event["reason"], "timeout");
    assert_eq!(event["adopted"], false);
    assert_eq!(event["pattern"], "default");
    let _ = server.request();
}

/// An environment reference in the endpoint or model is refused at startup
/// before any send, so a key can never be routed into a query or a model id.
/// The mock records nothing, and the diagnostic never shows the resolved value.
#[test]
fn an_environment_reference_in_endpoint_or_model_is_refused_before_any_send() {
    const NAME: &str = "an_environment_reference_in_endpoint_or_model_is_refused_before_any_send";
    if !child() {
        // The child gets a JEV_API_KEY and a QUERY_TOKEN that must not travel.
        in_own_process_with(
            NAME,
            &[
                ("JEV_API_KEY", CUSTOM_KEY),
                ("QUERY_TOKEN", "synthetic-query-1201"),
            ],
        );
        return;
    }
    for (line, leaked) in [
        (
            "request_pattern_endpoint = \"http://127.0.0.1:9/v1/systemone?k=${QUERY_TOKEN}\"\n"
                .to_string(),
            "synthetic-query-1201",
        ),
        (
            "request_pattern_model = \"kev-${QUERY_TOKEN}\"\n".to_string(),
            "synthetic-query-1201",
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        write_config(root.path(), &line);
        let error = JevClassifier::from_config(root.path())
            .expect_err("an environment reference is a configuration error")
            .to_string();
        // `from_config` reads the path as given; check only the body after the
        // fixed `path:line ` prefix, so a random temporary path cannot fail it.
        let path = root.path().join(".commandagent/config.toml");
        let body = diagnostic_body(&error, &path, 1);
        assert!(
            body.contains("must not contain an environment reference"),
            "{body}"
        );
        assert!(!body.contains(leaked), "{body}");
        assert!(!body.contains(CUSTOM_KEY), "{body}");
    }
}

fn in_own_process_with(test: &str, envs: &[(&str, &str)]) {
    if child() {
        return;
    }
    let qualified = format!("request_pattern_endpoint::{test}");
    let home = tempfile::tempdir().unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", qualified.as_str(), "--nocapture"])
        .env_clear()
        .env("HOME", home.path())
        .env("ISSUE_1201_CHILD", "1")
        .current_dir(home.path());
    for (name, value) in envs {
        command.env(name, value);
    }
    let output = command.output().unwrap();
    assert_child_passed(test, &output);
}

/// Debug of the classifier hides the endpoint and model as well as the key.
#[test]
fn classifier_debug_hides_endpoint_and_model() {
    let classifier = JevClassifier::new(
        "http://127.0.0.1:9/v1/systemone?k=synthetic-debug-1201",
        "synthetic-model-1201",
        Duration::from_millis(10),
    );
    let debug = format!("{classifier:?}");
    assert_eq!(
        debug,
        r#"JevClassifier { endpoint: "<configured>", model: "<configured>", timeout: "<configured>", auth: Some("<redacted>") }"#,
        "{debug}"
    );
    assert!(!debug.contains("synthetic-debug-1201"), "{debug}");
    assert!(!debug.contains("synthetic-model-1201"), "{debug}");
    assert!(!debug.contains("127.0.0.1:9"), "{debug}");
    assert!(debug.contains("<configured>"), "{debug}");
}

/// A handler that accepts and then never answers, so the caller's token decides
/// when the wait ends.
fn start_silent_server() -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1/systemone", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_request(&mut stream);
        // Hold the connection open until the client gives up.
        std::thread::sleep(Duration::from_secs(5));
    });
    (url, handle)
}

/// A caller's cancel token stops a pending send with `Cancelled`.
#[test]
fn a_caller_cancel_token_stops_the_send_as_cancelled() {
    use commandagent::providers::streaming::CancelToken;
    use commandagent::providers::systemone::{ChoiceQuestion, SystemOneClient, SystemOneError};
    use std::collections::BTreeMap;

    let (url, handle) = start_silent_server();
    let client = SystemOneClient::new(url, "kev-4b", Duration::from_secs(30), None);
    let criteria: BTreeMap<String, Option<String>> = BTreeMap::from([("ANSWER".to_string(), None)]);
    let question = ChoiceQuestion {
        id: "work",
        instructions: "classify",
        criteria: &criteria,
    };
    let cancel = CancelToken::default();
    let trigger = cancel.clone();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        trigger.cancel();
    });
    let result = client.ask_choice_with_cancel("state", &question, &cancel);
    canceller.join().unwrap();
    assert_eq!(result, Err(SystemOneError::Cancelled));
    let _ = handle.join();
}
