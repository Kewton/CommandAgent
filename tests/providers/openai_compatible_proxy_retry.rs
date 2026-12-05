//! Issue #1251: the generic `openai-compatible` provider retries a transient
//! Cloudflare / RunPod reverse-proxy status (`520`-`524`) that arrives at the
//! HTTP response-header stage, before any body or streamed chunk is emitted,
//! within the provider's existing bounded `--chat-retries` loop. A `520` used to
//! be classified `retryable: false` and abort the whole run on `attempt: 1`.
//!
//! Every case here drives the real client against a loopback (`127.0.0.1`)
//! scripted stand-in. No case reaches a real provider, proxy, or network.
//!
//! Two-point measurement: on the base commit a `520` is terminal, so each case
//! that expects a second POST fails there (one request, `provider_error` with
//! `retryable: false`); after this change they pass.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use commandagent::config::{Config, OpenAiApi};
use commandagent::provider_call::{self, ProviderCallScope};
use commandagent::provider_cli;
use commandagent::providers::ChatClient;
use commandagent::providers::lm_studio::LmStudioClient;
use commandagent::state::ConversationMessage;
use commandagent::tools::registry::ToolRegistry;
use serde_json::Value;

const MODEL: &str = "proxy-retry-1251";

/// One scripted answer the fake writes for its next accepted connection.
#[derive(Clone)]
enum Reply {
    /// A status with a short JSON body.
    Status(u16, &'static str),
    /// A status with a computed JSON body.
    OwnedStatus(u16, String),
    /// A complete SSE reply: one content delta, a `stop`, and `[DONE]`.
    Sse(&'static str),
}

struct Fake {
    address: SocketAddr,
    connections: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: JoinHandle<Vec<String>>,
}

impl Fake {
    /// Serves `replies` in order, one per accepted connection, and records each
    /// request's head and body.
    fn spawn(replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        listener.set_nonblocking(true).expect("nonblocking");
        let connections = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_connections = Arc::clone(&connections);
        let thread_stop = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let mut replies = replies.into_iter();
            let mut seen = Vec::new();
            while !thread_stop.load(Ordering::SeqCst) {
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("accept: {error}"),
                };
                thread_connections.fetch_add(1, Ordering::SeqCst);
                stream.set_nonblocking(false).expect("blocking stream");
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .expect("read timeout");
                let request = read_request(&mut stream);
                seen.push(request);
                let reply = replies
                    .next()
                    .unwrap_or(Reply::Status(500, r#"{"error":"script exhausted"}"#));
                answer(&mut stream, &reply);
            }
            seen
        });
        Self {
            address,
            connections,
            stop,
            handle,
        }
    }

    fn url(&self) -> String {
        format!("http://{}/v1", self.address)
    }

    fn requests(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    fn finish(self) -> Vec<String> {
        self.stop.store(true, Ordering::SeqCst);
        self.handle.join().expect("fake thread")
    }
}

fn read_request(stream: &mut TcpStream) -> String {
    let mut data = Vec::new();
    let mut buffer = [0_u8; 8192];
    loop {
        let read = stream.read(&mut buffer).expect("request read");
        assert!(read > 0, "the client closed before its request was whole");
        data.extend_from_slice(&buffer[..read]);
        let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        if data.len() >= end + 4 + length {
            return String::from_utf8_lossy(&data).into_owned();
        }
    }
}

fn answer(stream: &mut TcpStream, reply: &Reply) {
    let text = match reply {
        Reply::Status(status, body) => format!(
            "HTTP/1.1 {status} Scripted\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ),
        Reply::OwnedStatus(status, body) => format!(
            "HTTP/1.1 {status} Scripted\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ),
        Reply::Sse(content) => {
            let body = format!(
                "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{content}\"}},\"finish_reason\":\"stop\"}}],\"usage\":{{\"prompt_tokens\":1,\"completion_tokens\":1}}}}\n\ndata: [DONE]\n\n"
            );
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        }
    };
    let _ = stream.write_all(text.as_bytes());
    let _ = stream.flush();
}

fn chat_body(content: &str) -> String {
    format!(
        r#"{{"id":"chatcmpl-1251","model":"{MODEL}","choices":[{{"message":{{"content":"{content}"}}}}],"usage":{{"prompt_tokens":2,"completion_tokens":1}}}}"#
    )
}

/// A resolved `openai-compatible` config against `base_url`, with `retries`.
fn config(base_url: &str, root: &Path, retries: usize, stream: bool) -> Config {
    let parsed = provider_cli::parse_from([
        "commandagent",
        "--cwd",
        &root.to_string_lossy(),
        "--state-dir",
        &root.join("state").to_string_lossy(),
        "--model",
        MODEL,
        "--provider",
        "openai-compatible",
        "--base-url",
        base_url,
        "--chat-retries",
        &retries.to_string(),
        "--chat-timeout-secs",
        "30",
        "--stream",
        if stream { "on" } else { "off" },
    ])
    .expect("arguments");
    let mut config = Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options)
        .expect("config");
    config.eval_events_path = Some(root.join("events.jsonl"));
    config
}

fn events(root: &Path) -> Vec<Value> {
    std::fs::read_to_string(root.join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

fn named<'a>(events: &'a [Value], name: &str) -> Vec<&'a Value> {
    events
        .iter()
        .filter(|event| event["event"] == name)
        .collect()
}

fn scratch(tag: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let _ = tag;
    std::fs::create_dir_all(dir.path().join("state")).expect("state dir");
    dir
}

fn run_batch(config: &Config) -> provider_call::ProviderCallOutcome {
    let mut client = commandagent::providers::client_from_config(config, false).expect("client");
    let registry = ToolRegistry::default();
    provider_call::chat(
        client.as_mut(),
        config,
        ProviderCallScope::Executor,
        MODEL,
        &[ConversationMessage::user("hello")],
        registry.specs(),
        false,
    )
}

/// Acceptance (1) and (2): a `520` before any body is a `provider_retry` with
/// `retryable: true`, and the retry's success completes the turn with exactly
/// one reply.
#[test]
fn a_520_before_any_output_is_retried_and_the_turn_completes() {
    let root = scratch("520-recover");
    let fake = Fake::spawn(vec![
        Reply::Status(520, r#"{"error":"error code: 520"}"#),
        Reply::OwnedStatus(200, chat_body("ok")),
    ]);
    let config = config(&fake.url(), root.path(), 1, false);

    let outcome = run_batch(&config);

    let reply = outcome
        .result
        .unwrap_or_else(|error| panic!("the retried turn must complete: {error:#}"));
    assert_eq!(reply.content, "ok", "no duplicated or lost output");
    assert_eq!(fake.requests(), 2, "520 is retried once, then succeeds");
    let requests = fake.finish();
    assert_eq!(requests.len(), 2);

    let events = events(root.path());
    let retries = named(&events, "provider_retry");
    assert_eq!(retries.len(), 1, "{events:?}");
    assert_eq!(retries[0]["status"], 520, "{events:?}");
    assert_eq!(retries[0]["error_kind"], "http_status", "{events:?}");
    assert_eq!(retries[0]["retryable"], true, "{events:?}");
    assert_eq!(retries[0]["attempt"], 1, "{events:?}");
    let responses = named(&events, "provider_response");
    assert_eq!(responses.len(), 1, "{events:?}");
    assert_eq!(responses[0]["attempt"], 2, "{events:?}");
    assert!(
        named(&events, "provider_error").is_empty(),
        "a recovered turn records no provider_error: {events:?}"
    );
}

/// Acceptance (3): with every attempt a `520`, the run stops with the status in
/// the reason and one exhausted, retryable `provider_error` on the last attempt.
#[test]
fn a_520_past_the_retry_budget_stops_with_the_status_and_an_exhausted_error() {
    let root = scratch("520-exhausted");
    let fake = Fake::spawn(vec![
        Reply::Status(520, r#"{"error":"error code: 520"}"#),
        Reply::Status(520, r#"{"error":"error code: 520"}"#),
    ]);
    let config = config(&fake.url(), root.path(), 1, false);

    let outcome = run_batch(&config);

    let error = outcome
        .result
        .as_ref()
        .expect_err("every attempt a 520 must fail the turn")
        .to_string();
    assert!(error.contains("HTTP 520"), "{error}");
    // The stop reason is this error text rendered; the status survives it.
    assert!(
        commandagent::eval_events::render_stop_reason_text(&error).contains("HTTP 520"),
        "{error}"
    );
    assert_eq!(fake.requests(), 2, "one initial attempt and one retry");
    fake.finish();

    let events = events(root.path());
    let retries = named(&events, "provider_retry");
    assert_eq!(
        retries.len(),
        1,
        "the intermediate attempt is a retry: {events:?}"
    );
    assert_eq!(retries[0]["status"], 520, "{events:?}");
    assert_eq!(retries[0]["retryable"], true, "{events:?}");
    let errors = named(&events, "provider_error");
    assert_eq!(errors.len(), 1, "{events:?}");
    assert_eq!(errors[0]["status"], 520, "{events:?}");
    assert_eq!(errors[0]["error_kind"], "http_status", "{events:?}");
    assert_eq!(errors[0]["retryable"], true, "{events:?}");
    assert_eq!(errors[0]["retry_exhausted"], true, "{events:?}");
    assert_eq!(errors[0]["attempt"], 2, "{events:?}");
}

/// Acceptance (1): the whole `520`-`524` band is transient for this provider.
#[test]
fn every_transient_proxy_status_is_retried() {
    for status in 520..=524_u16 {
        let root = scratch("520-band");
        let fake = Fake::spawn(vec![
            Reply::Status(status, r#"{"error":"proxy blip"}"#),
            Reply::OwnedStatus(200, chat_body("ok")),
        ]);
        let config = config(&fake.url(), root.path(), 1, false);

        let outcome = run_batch(&config);

        let reply = outcome
            .result
            .unwrap_or_else(|error| panic!("HTTP {status} must be retried: {error:#}"));
        assert_eq!(reply.content, "ok", "HTTP {status}");
        assert_eq!(fake.requests(), 2, "HTTP {status} is retried once");
        fake.finish();
        let events = events(root.path());
        assert_eq!(
            named(&events, "provider_retry")[0]["status"],
            status,
            "HTTP {status}: {events:?}"
        );
    }
}

/// Acceptance (4): a client error is terminal on the first attempt and its
/// `provider_error` stays `retryable: false`.
#[test]
fn client_errors_fail_fast_without_a_retry() {
    for status in [400_u16, 401, 403, 404] {
        let root = scratch("client-error");
        let fake = Fake::spawn(vec![Reply::Status(status, r#"{"error":"bad request"}"#)]);
        let config = config(&fake.url(), root.path(), 1, false);

        let outcome = run_batch(&config);

        let error = outcome
            .result
            .as_ref()
            .expect_err("a client error must fail the turn")
            .to_string();
        assert!(error.contains(&format!("HTTP {status}")), "{error}");
        assert_eq!(fake.requests(), 1, "HTTP {status} is not retried");
        fake.finish();
        let events = events(root.path());
        assert!(
            named(&events, "provider_retry").is_empty(),
            "HTTP {status}: {events:?}"
        );
        let errors = named(&events, "provider_error");
        assert_eq!(errors.len(), 1, "HTTP {status}: {events:?}");
        assert_eq!(errors[0]["status"], status, "{events:?}");
        assert_eq!(errors[0]["retryable"], false, "{events:?}");
        assert_eq!(errors[0]["retry_exhausted"], false, "{events:?}");
        assert_eq!(errors[0]["attempt"], 1, "{events:?}");
    }
}

/// Acceptance (1): the pre-first-chunk SSE path retries the same band.
#[test]
fn a_520_on_the_pre_first_chunk_stream_is_retried() {
    let root = scratch("520-stream");
    let fake = Fake::spawn(vec![
        Reply::Status(520, r#"{"error":"error code: 520"}"#),
        Reply::Sse("streamed-ok"),
    ]);
    let mut client = LmStudioClient::new_openai_compatible(
        fake.url(),
        None,
        None,
        30,
        64,
        1,
        OpenAiApi::ChatCompletions,
        Some(root.path().join("events.jsonl")),
    )
    .expect("client");

    let reply = client
        .chat_stream(
            MODEL,
            &[ConversationMessage::user("hello")],
            &[],
            false,
            &mut |_| Ok(()),
        )
        .unwrap_or_else(|error| panic!("the retried stream must complete: {error:#}"));

    assert_eq!(
        reply.content, "streamed-ok",
        "one streamed reply, no duplicate"
    );
    assert_eq!(
        fake.requests(),
        2,
        "520 is retried once, then the stream runs"
    );
    fake.finish();
    let events = events(root.path());
    let retries = named(&events, "provider_retry");
    assert_eq!(retries.len(), 1, "{events:?}");
    assert_eq!(retries[0]["status"], 520, "{events:?}");
    assert_eq!(retries[0]["retryable"], true, "{events:?}");
    assert_eq!(retries[0]["api"], "chat_completions", "{events:?}");
    assert_eq!(named(&events, "provider_response").len(), 1, "{events:?}");
}

/// Acceptance (1): the Responses send shares the same retry classification.
#[test]
fn a_520_on_a_responses_send_is_retried() {
    let root: PathBuf = scratch("520-responses").keep();
    let fake = Fake::spawn(vec![
        Reply::Status(520, r#"{"error":"error code: 520"}"#),
        Reply::Status(
            200,
            r#"{"id":"resp-1251","model":"proxy-retry-1251","output":[{"type":"message","content":[{"type":"output_text","text":"ok"}]}],"usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}}"#,
        ),
    ]);
    let mut client = LmStudioClient::new_openai_compatible(
        fake.url(),
        None,
        None,
        30,
        64,
        1,
        OpenAiApi::Responses,
        Some(root.join("events.jsonl")),
    )
    .expect("client");

    let reply = client
        .chat(MODEL, &[ConversationMessage::user("hello")], &[], false)
        .unwrap_or_else(|error| panic!("the retried responses turn must complete: {error:#}"));

    assert_eq!(reply.content, "ok");
    assert_eq!(fake.requests(), 2, "520 is retried once, then succeeds");
    fake.finish();
    let events = events(&root);
    assert_eq!(
        named(&events, "provider_retry")[0]["status"],
        520,
        "{events:?}"
    );
    assert_eq!(named(&events, "provider_response").len(), 1, "{events:?}");
}
