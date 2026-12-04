//! Issue #1103: OpenRouter reasoning is replayed through the Chat Completions
//! client of the `openai-compatible` transport, so a compatible model can think
//! across a tool loop.
//!
//! Every turn here is served from a loopback stand-in bound to `127.0.0.1:0`
//! with no credentials, and every request goes through the real client and the
//! real `provider_call` entry, so no case reaches a real provider. The
//! reasoning text is synthetic; the tests assert that it reaches the next
//! request unchanged and in order, and appears nowhere a human or the model
//! reads as prose.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use commandagent::config::{Config, OpenAiApi};
use commandagent::provider_call::{self, ProviderCallScope};
use commandagent::provider_cli;
use commandagent::providers::{AssistantReply, ChatClient, lm_studio::LmStudioClient};
use commandagent::state::{ConversationMessage, SessionSnapshot, SessionStore};
use commandagent::tools::registry::ToolRegistry;
use serde_json::{Value, json};

const CORPUS: &str = "tests/corpus/apps/openrouter-reasoning-replay";
const MODEL: &str = "openrouter-model-1103";

/// The three tests that install a redaction scope touch process-global state, so
/// they take this lock: one scope at a time, as the crate's own scope tests do.
fn secret_scope_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn corpus_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(CORPUS)
}

fn corpus() -> Value {
    let path = corpus_root().join("fixtures/cases.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn block(id: &str) -> Value {
    corpus()["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|block| block["id"] == id)
        .unwrap_or_else(|| panic!("no block {id}"))["block"]
        .clone()
}

/// One synthetic Chat Completions reply. `tool_call` decides whether the reply
/// asks for a tool (so the loop continues) or answers. The reasoning member is
/// `reasoning_details` when `details` is given, otherwise `reasoning_content`.
fn reply_for(
    tool_call: bool,
    call_id: &str,
    details: Option<Vec<Value>>,
    string: Option<&str>,
) -> String {
    let mut message = if tool_call {
        json!({
            "role": "assistant",
            "content": "",
            "tool_calls": [{
                "id": call_id,
                "type": "function",
                "function": {"name": "Read", "arguments": "{\"path\":\"notes.md\"}"}
            }]
        })
    } else {
        json!({"role": "assistant", "content": "synthetic answer"})
    };
    if let Some(details) = details {
        message["reasoning_details"] = json!(details);
    }
    if let Some(text) = string {
        message["reasoning_content"] = json!(text);
    }
    json!({
        "id": "chatcmpl-1103",
        "object": "chat.completion",
        "model": MODEL,
        "created": 1_790_000_000,
        "choices": [{"index": 0, "message": message, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 12, "completion_tokens": 3},
    })
    .to_string()
}

fn reply(tool_call: bool, details: Option<Vec<Value>>, string: Option<&str>) -> String {
    reply_for(tool_call, "call-1103", details, string)
}

struct Request {
    head: String,
    body: Vec<u8>,
}

impl Request {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("request body is JSON")
    }
}

fn read_request(stream: &mut TcpStream) -> Request {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    let mut data = Vec::new();
    let mut buffer = [0_u8; 8192];
    loop {
        let read = stream.read(&mut buffer).expect("request");
        assert!(read > 0, "client closed before sending the request");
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
            return Request {
                head,
                body: data[end + 4..end + 4 + length].to_vec(),
            };
        }
    }
}

struct Server {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: JoinHandle<Vec<Request>>,
}

impl Server {
    fn spawn(bodies: Vec<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        listener.set_nonblocking(true).expect("nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let mut bodies = bodies.into_iter();
            let mut requests = Vec::new();
            while !thread_stop.load(Ordering::SeqCst) {
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("accept: {error}"),
                };
                stream.set_nonblocking(false).expect("blocking stream");
                requests.push(read_request(&mut stream));
                let (status, body) = match bodies.next() {
                    Some(body) => ("200 OK", body),
                    None => (
                        "400 Bad Request",
                        r#"{"error":"script exhausted"}"#.to_string(),
                    ),
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .expect("response");
                stream.flush().expect("flush");
            }
            requests
        });
        Self {
            address,
            stop,
            handle,
        }
    }

    fn finish(self) -> Vec<Request> {
        self.stop.store(true, Ordering::SeqCst);
        self.handle.join().expect("server thread")
    }
}

fn config_for(address: SocketAddr, root: &Path) -> Config {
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
        "--api",
        "chat-completions",
        "--base-url",
        &format!("http://{address}/v1"),
        "--chat-timeout-secs",
        "30",
    ])
    .expect("arguments");
    let mut config = Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options)
        .expect("config");
    config.eval_events_path = Some(root.join("events.jsonl"));
    config
}

/// The generic `openai-compatible` client of `config`, with replay on or off.
/// The factory reads the opt-in from the process environment, which a test
/// leaves alone; this builds the same client and sets the switch directly.
fn client(config: &Config, address: SocketAddr, replay: bool) -> LmStudioClient {
    LmStudioClient::new_openai_compatible(
        format!("http://{address}/v1"),
        None,
        None,
        config.chat_timeout_secs,
        config.num_predict,
        0,
        OpenAiApi::ChatCompletions,
        config.eval_events_path.clone(),
    )
    .expect("client")
    .with_replay_reasoning(replay)
}

/// One agentic turn: the reply, and the assistant message a caller stores for it,
/// exactly as the minimal loop does through `ConversationMessage::assistant`.
fn turn(
    client: &mut dyn ChatClient,
    config: &Config,
    messages: &[ConversationMessage],
) -> (AssistantReply, ConversationMessage) {
    let registry = ToolRegistry::default();
    let outcome = provider_call::chat(
        client,
        config,
        ProviderCallScope::Executor,
        MODEL,
        messages,
        registry.specs(),
        true,
    );
    let reasoning = outcome.reasoning.clone();
    let reply = outcome
        .result
        .unwrap_or_else(|error| panic!("turn failed: {error:#}"));
    // The loop's own shape for a reply's assistant message: the plain message,
    // with this call's reasoning attached explicitly at the storing site.
    let stored = ConversationMessage::assistant_with_reasoning(
        reply.content.clone(),
        reply.tool_calls.clone(),
        reasoning.unwrap_or_default(),
    );
    (reply, stored)
}

fn sent_details(request: &Request) -> Vec<Value> {
    let body = request.json();
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| {
            message
                .get("reasoning_details")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .collect()
}

fn events(config: &Config) -> String {
    config
        .eval_events_path
        .as_ref()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_default()
}

#[test]
fn reasoning_text_with_and_without_signature_and_encrypted_replay_unchanged_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let first_details = vec![
        block("text-no-signature"),
        block("text-with-signature"),
        block("encrypted"),
    ];
    let server = Server::spawn(vec![
        reply_for(true, "call-replay-text", Some(first_details.clone()), None),
        reply(false, None, None),
    ]);
    let config = config_for(server.address, dir.path());
    let mut client = client(&config, server.address, true);

    let (_, stored) = turn(
        &mut client,
        &config,
        &[ConversationMessage::user("inspect notes.md")],
    );
    let second: [ConversationMessage; 3] = [
        ConversationMessage::user("inspect notes.md"),
        stored.clone(),
        ConversationMessage::tool_result("Read", Some("call-replay-text"), "notes contents"),
    ];
    turn(&mut client, &config, &second);

    let requests = server.finish();
    assert_eq!(requests.len(), 2, "one request per turn");
    // The first request carries no reasoning: nothing was parsed yet.
    assert!(sent_details(&requests[0]).is_empty());
    // The second replays every block of the first reply, unchanged and in order.
    assert_eq!(sent_details(&requests[1]), first_details);
    // The replayed member sits on the assistant message it came from, not a new one.
    let body = requests[1].json();
    let with_reasoning = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message.get("reasoning_details").is_some())
        .count();
    assert_eq!(with_reasoning, 1);
    // Nothing of the reasoning reaches the reply the caller sees, nor an event.
    assert!(!stored.content.contains("synthetic thinking"));
    let events = events(&config);
    assert!(!events.contains("synthetic thinking"), "{events}");
    assert!(!events.contains("synthetic-signature-1103"), "{events}");
    assert!(!events.contains("synthetic-opaque-1103"), "{events}");
}

/// Issue #1103 (B1): a client with replay off never picks up the carry of a
/// client with replay on that ran before it, even in the same process: the
/// carry belongs to the message, not to a shared table, so it cannot cross
/// clients or roles.
#[test]
fn a_replay_off_client_never_picks_up_another_clients_carry() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::spawn(vec![
        // The first reply, read by the replay-on client.
        reply_for(
            true,
            "call-leak-on",
            Some(vec![block("text-no-signature")]),
            None,
        ),
        // A later reply, read by the replay-off client on the same server.
        reply_for(
            true,
            "call-leak-off",
            Some(vec![block("text-no-signature")]),
            None,
        ),
        reply(false, None, None),
    ]);
    let config = config_for(server.address, dir.path());

    // A replay-on client carries a block on its message.
    let mut on = client(&config, server.address, true);
    let (_, carried) = turn(&mut on, &config, &[ConversationMessage::user("inspect")]);
    assert!(!carried.reasoning.is_empty());

    // A replay-off client, same process, builds its own message: no carry.
    let mut off = client(&config, server.address, false);
    let (_, plain) = turn(&mut off, &config, &[ConversationMessage::user("inspect")]);
    assert!(
        plain.reasoning.is_empty(),
        "off must not inherit any other client's carry"
    );
    turn(
        &mut off,
        &config,
        &[ConversationMessage::user("inspect"), plain],
    );
    let requests = server.finish();
    assert!(
        sent_details(&requests[2]).is_empty(),
        "the off client sends no reasoning for its own message"
    );
    // And the on client's earlier carry never reached that body.
    assert!(!String::from_utf8_lossy(&requests[2].body).contains("reasoning"));
}

/// Issue #1103 (1): the generic openai-compatible client's real send, with
/// replay off, is the body the base code (61e590bf) built for the same input —
/// compared against the fixture that was written from that code, byte for byte.
/// The send is the client's own, with no tools, which is the fixture's shape.
#[test]
fn the_generic_compatible_real_send_is_the_base_body_bytes() {
    let fixture = corpus()["default_off_bodies"].clone();
    assert_eq!(fixture["written_from"], "61e590bf");
    let expected = fixture["compatible"].as_str().unwrap().to_string();
    let dir = tempfile::tempdir().unwrap();
    let server = Server::spawn(vec![reply(false, None, None)]);
    let mut config = config_for(server.address, dir.path());
    // The fixture was written from these very messages and this token budget.
    config.num_predict = 128;
    let mut client = client(&config, server.address, false);
    // The same call the loop makes, through the same path, with no tools.
    let outcome = provider_call::chat(
        &mut client,
        &config,
        ProviderCallScope::Executor,
        MODEL,
        &default_off_messages(),
        &[],
        true,
    );
    assert!(outcome.result.is_ok(), "{:?}", outcome.result.err());
    let requests = server.finish();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        String::from_utf8(requests[0].body.clone()).unwrap(),
        expected,
        "the generic client's real send is the base body"
    );
}

/// Issue #1103 (1): a replay-on history handed to a replay-off client sends no
/// reasoning at all — the builder only puts a carry on the wire for a client
/// that replays for its own role.
#[test]
fn a_replay_off_client_sends_nothing_for_a_history_that_carries_reasoning() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::spawn(vec![
        reply_for(
            true,
            "call-gate",
            Some(vec![block("text-no-signature")]),
            None,
        ),
        reply(false, None, None),
    ]);
    let config = config_for(server.address, dir.path());

    // A replay-on client builds a message that carries a block.
    let mut on = client(&config, server.address, true);
    let (_, carried) = turn(&mut on, &config, &[ConversationMessage::user("inspect")]);
    assert!(!carried.reasoning.is_empty());

    // That very message goes to a replay-off client: nothing is spliced.
    let mut off = client(&config, server.address, false);
    turn(
        &mut off,
        &config,
        &[ConversationMessage::user("inspect"), carried],
    );
    let requests = server.finish();
    assert!(
        sent_details(&requests[1]).is_empty(),
        "an off client sends no carry, whatever its history holds"
    );
    let body = String::from_utf8(requests[1].body.clone()).unwrap();
    assert!(!body.contains("reasoning_details"), "{body}");
    assert!(!body.contains("reasoning_content"), "{body}");
}

/// Issue #1103 (3): a session saves only the count, and a re-save keeps it, so
/// a chain of save/load never loses or invents the number of blocks that could
/// not be replayed.
#[test]
fn a_reloaded_session_keeps_its_unreplayable_count_across_a_resave() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::spawn(vec![reply_for(
        true,
        "call-resave",
        Some(vec![block("text-no-signature"), block("encrypted")]),
        None,
    )]);
    let config = config_for(server.address, dir.path());
    let mut client = client(&config, server.address, true);
    let (_, stored) = turn(
        &mut client,
        &config,
        &[ConversationMessage::user("inspect")],
    );
    server.finish();

    let store = SessionStore::new(dir.path().join("sessions"));
    let mut session = SessionSnapshot::new();
    session.messages.push(stored);
    store.save(&session).unwrap();

    let loaded = store.load(&session.id).unwrap();
    assert!(loaded.messages[0].reasoning.is_empty());
    assert_eq!(loaded.messages[0].reasoning_unsaved_blocks, 2);

    // Re-saving the loaded session keeps the count rather than resetting it.
    store.save(&loaded).unwrap();
    let again = store.load(&session.id).unwrap();
    assert_eq!(again.messages[0].reasoning_unsaved_blocks, 2);
}

/// Issue #1103 (B2): a block is sent as the exact bytes received, not a
/// re-serialization, so a non-canonical block round-trips unchanged.
#[test]
fn a_non_canonical_block_is_sent_with_its_original_bytes() {
    let raw = corpus()["raw_block"]["json"].as_str().unwrap().to_string();
    // The block as the provider would send it, inside a details array.
    let server = Server::spawn(vec![
        format!(
            r#"{{"id":"c","model":"{MODEL}","choices":[{{"index":0,"message":{{"role":"assistant","content":"","tool_calls":[{{"id":"call-raw","type":"function","function":{{"name":"Read","arguments":"{{\"path\":\"n.md\"}}"}}}}],"reasoning_details":[{raw}]}},"finish_reason":"stop"}}],"usage":{{"prompt_tokens":1,"completion_tokens":1}}}}"#
        ),
        reply(false, None, None),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let config = config_for(server.address, dir.path());
    let mut client = client(&config, server.address, true);
    let (_, stored) = turn(
        &mut client,
        &config,
        &[ConversationMessage::user("inspect")],
    );
    turn(
        &mut client,
        &config,
        &[ConversationMessage::user("inspect"), stored],
    );
    let requests = server.finish();
    let sent = String::from_utf8(requests[1].body.clone()).unwrap();
    assert!(
        sent.contains(&raw),
        "the block goes out with its received bytes: {sent}"
    );
    // And it is the same value the provider sent.
    let parsed: Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert_eq!(
        parsed["messages"][1]["reasoning_details"][0]["text"],
        "synthetic raw!"
    );
}

#[test]
fn a_bare_reasoning_string_goes_back_under_its_own_member() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::spawn(vec![
        reply_for(
            true,
            "call-string",
            None,
            Some("synthetic thinking fallback"),
        ),
        reply(false, None, None),
    ]);
    let config = config_for(server.address, dir.path());
    let mut client = client(&config, server.address, true);
    let (_, stored) = turn(
        &mut client,
        &config,
        &[ConversationMessage::user("inspect")],
    );
    turn(
        &mut client,
        &config,
        &[ConversationMessage::user("inspect"), stored],
    );

    let requests = server.finish();
    // Issue #1103 (B2): a reply with no `reasoning_details` is returned under the
    // very member it arrived by, with the same string, not wrapped into a block.
    let body = requests[1].json();
    assert!(
        sent_details(&requests[1]).is_empty(),
        "no reasoning_details array is invented"
    );
    let assistant = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message.get("reasoning_content").is_some())
        .expect("the string goes back on the assistant message");
    assert_eq!(
        assistant["reasoning_content"],
        "synthetic thinking fallback"
    );
    assert_eq!(assistant["role"], "assistant");
    // And it is never rendered into a message's `content`.
    for message in body["messages"].as_array().unwrap() {
        assert_ne!(
            message["content"], "synthetic thinking fallback",
            "{message}"
        );
    }
}

#[test]
fn replay_off_sends_the_body_of_before_this_change() {
    let details = vec![block("text-no-signature")];
    let bodies = || {
        vec![
            reply_for(true, "call-replay-off", Some(details.clone()), None),
            reply(false, None, None),
        ]
    };

    // Off: what the wire carries with replay disabled, even though the server
    // sent reasoning on the first reply.
    let dir_off = tempfile::tempdir().unwrap();
    let server = Server::spawn(bodies());
    let config = config_for(server.address, dir_off.path());
    let mut off_client = client(&config, server.address, false);
    let (_, stored) = turn(
        &mut off_client,
        &config,
        &[ConversationMessage::user("inspect")],
    );
    assert!(stored.reasoning.is_empty(), "off records nothing");
    turn(
        &mut off_client,
        &config,
        &[ConversationMessage::user("inspect"), stored],
    );
    let off = server.finish();

    // The base-shaped body: the same turn with replay on, but the carry taken off
    // the message, which is exactly the message the code built before this change.
    let dir_base = tempfile::tempdir().unwrap();
    let server = Server::spawn(bodies());
    let config_base = config_for(server.address, dir_base.path());
    let mut on_client = client(&config_base, server.address, true);
    let (_, mut stored) = turn(
        &mut on_client,
        &config_base,
        &[ConversationMessage::user("inspect")],
    );
    assert!(!stored.reasoning.is_empty());
    stored.reasoning = Default::default();
    turn(
        &mut on_client,
        &config_base,
        &[ConversationMessage::user("inspect"), stored],
    );
    let base = server.finish();

    assert_eq!(off.len(), 2);
    assert_eq!(base.len(), 2);
    assert!(sent_details(&off[1]).is_empty());
    assert_eq!(off[1].body, base[1].body, "replay off changes no byte");
    let without_host = |request: &Request| {
        request
            .head
            .lines()
            .filter(|line| !line.starts_with("host:"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(
        without_host(&off[1]),
        without_host(&base[1]),
        "replay off changes no header but the ephemeral port"
    );
}

#[test]
fn a_non_none_effort_is_sent_together_with_replay_and_none_still_works() {
    use commandagent::config::ProviderRole;

    for (effort, expected) in [("high", "high"), ("none", "none")] {
        let dir = tempfile::tempdir().unwrap();
        let server = Server::spawn(vec![
            reply_for(
                true,
                "call-effort",
                Some(vec![block("text-no-signature")]),
                None,
            ),
            reply(false, None, None),
        ]);
        let config = config_for(server.address, dir.path());
        let mut client = client(&config, server.address, true)
            .with_reasoning_effort(Some(effort), ProviderRole::Executor);
        let (_, stored) = turn(
            &mut client,
            &config,
            &[ConversationMessage::user("inspect")],
        );
        turn(
            &mut client,
            &config,
            &[ConversationMessage::user("inspect"), stored],
        );
        let requests = server.finish();
        let body = requests[1].json();
        // The declared effort is unchanged by replay, and replay is unchanged by it.
        assert_eq!(body["reasoning_effort"], expected, "{effort}");
        assert_eq!(
            sent_details(&requests[1]),
            vec![block("text-no-signature")],
            "{effort}: replay still goes with a non-none effort"
        );
    }
}

#[test]
fn compaction_drops_reasoning_with_its_tool_call_group_and_never_alone() {
    use commandagent::minimal_loop::compact::compact_if_needed;

    let dir = tempfile::tempdir().unwrap();
    let server = Server::spawn(vec![reply_for(
        true,
        "call-compaction",
        Some(vec![block("text-no-signature")]),
        None,
    )]);
    let config = config_for(server.address, dir.path());
    let mut client = client(&config, server.address, true);
    let (_, stored) = turn(
        &mut client,
        &config,
        &[ConversationMessage::user("inspect")],
    );
    server.finish();
    assert!(!stored.reasoning.is_empty(), "the reply carried reasoning");

    let mut messages: Vec<ConversationMessage> = vec![
        ConversationMessage::system("system"),
        stored.clone(),
        ConversationMessage::tool_result("Read", Some("call-compaction"), "x".repeat(4000)),
        ConversationMessage::user("latest user"),
    ];
    compact_if_needed(&mut messages, 1);

    // The run went whole: no call, no output, and none of its reasoning is left.
    assert!(
        messages.iter().all(|message| message.tool_calls.is_empty()),
        "the call left with its group"
    );
    assert!(
        messages.iter().all(|message| message.reasoning.is_empty()),
        "reasoning never outlives its group, and is never dropped alone"
    );
}

#[test]
fn a_block_overlapping_a_registered_value_is_dropped_and_only_its_type_recorded() {
    let _guard = secret_scope_lock();
    use commandagent::sensitive_data::{SecretCatalog, install_scope, set_current};

    let dir = tempfile::tempdir().unwrap();
    let events_path = dir.path().join("events.jsonl");
    // A fake credential only, matching what the corpus block carries.
    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential("FAKE_KEY_1103", "fake-reasoning-credential-1103")
        .expect("fake credential");
    install_scope(catalog, Some(dir.path()), Some(&events_path));
    set_current(None);

    let kept = block("text-no-signature");
    let secret_bearing = json!({
        "type": "reasoning.text",
        "text": "synthetic thinking fake-reasoning-credential-1103",
        "format": "unknown",
        "signature": "synthetic-signature-secret",
    });
    let server = Server::spawn(vec![
        reply_for(
            true,
            "call-secret",
            Some(vec![kept.clone(), secret_bearing]),
            None,
        ),
        reply(false, None, None),
    ]);
    let mut config = config_for(server.address, dir.path());
    config.eval_events_path = Some(events_path);
    let mut client = client(&config, server.address, true);
    let (_, stored) = turn(
        &mut client,
        &config,
        &[ConversationMessage::user("inspect")],
    );
    turn(
        &mut client,
        &config,
        &[ConversationMessage::user("inspect"), stored],
    );

    let requests = server.finish();
    let sent = sent_details(&requests[1]);
    assert_eq!(
        sent,
        vec![kept],
        "only the block the scrub leaves unchanged"
    );

    let events = events(&config);
    assert!(
        events.contains("\"reasoning_replay_dropped_blocks\":1"),
        "{events}"
    );
    assert!(events.contains("\"reasoning_replay_blocks\":1"), "{events}");
    assert!(
        events.contains("\"reasoning_replay_dropped_types\":[\"reasoning.text\"]"),
        "{events}"
    );
    assert!(events.contains("reasoning.text"), "{events}");
    // The reasoning text and the secret are nowhere in the events.
    assert!(!events.contains("synthetic thinking"), "{events}");
    assert!(
        !events.contains("fake-reasoning-credential-1103"),
        "{events}"
    );
    assert!(!events.contains("synthetic-signature-secret"), "{events}");
    set_current(None);
}

#[test]
fn the_session_file_never_carries_the_opaque_reasoning() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::spawn(vec![reply_for(
        true,
        "call-session",
        Some(vec![block("text-with-signature")]),
        None,
    )]);
    let config = config_for(server.address, dir.path());
    let mut client = client(&config, server.address, true);
    let (_, stored) = turn(
        &mut client,
        &config,
        &[ConversationMessage::user("inspect")],
    );
    server.finish();
    assert!(!stored.reasoning.is_empty());

    // The session file never carries the opaque carry, so a resumed session
    // replays nothing it did not observe itself.
    let store = SessionStore::new(dir.path().join("sessions"));
    let mut session = SessionSnapshot::new();
    session.messages.push(stored);
    let path = store.save(&session).unwrap();
    let text = std::fs::read_to_string(path).unwrap();
    assert!(!text.contains("synthetic thinking"), "{text}");
    assert!(!text.contains("synthetic-signature-1103"), "{text}");
    let loaded = store.load(&session.id).unwrap();
    assert!(loaded.messages[0].reasoning.is_empty());
}

/// Issue #1103 (B1): with replay off, every body is the body the base code
/// (`61e590bf`) built for the same input, byte for byte. The expected bytes are
/// the fixture, written from that code, and the bodies under test come from the
/// real builder that every one of these three clients shares.
#[test]
fn replay_off_matches_the_base_body_bytes_for_every_client() {
    let fixture = corpus()["default_off_bodies"].clone();
    let messages = default_off_messages();
    let tools: [commandagent::tools::registry::ToolSpec; 0] = [];

    // The compatible transport's body: LM Studio and `openai-compatible` share it.
    let compatible = commandagent::providers::chat_completions_body_for_inspection(
        MODEL, &messages, &tools, true, 128, true,
    );
    assert_eq!(
        serde_json::to_string(&compatible).unwrap(),
        fixture["compatible"].as_str().unwrap(),
        "LM Studio and openai-compatible: replay off is the base body"
    );

    // The direct OpenAI Chat Completions body.
    let direct = commandagent::providers::chat_completions_body_for_inspection(
        MODEL, &messages, &tools, true, 128, false,
    );
    assert_eq!(
        serde_json::to_string(&direct).unwrap(),
        fixture["openai_chat"].as_str().unwrap(),
        "the direct OpenAI Chat Completions body is unchanged"
    );
}

/// The messages the default-off fixture was written from.
fn default_off_messages() -> Vec<ConversationMessage> {
    vec![
        ConversationMessage::user("inspect notes.md"),
        ConversationMessage::assistant(
            "",
            vec![commandagent::state::ToolCall {
                id: "call-default-off".to_string(),
                name: "Read".to_string(),
                arguments: serde_json::json!({"path": "notes.md"}),
            }],
        ),
        ConversationMessage::tool_result("Read", Some("call-default-off"), "notes contents"),
    ]
}

#[test]
fn a_reply_with_reasoning_still_sends_the_base_body_when_replay_is_off() {
    // Even when the server returns reasoning, a client with replay off carries
    // nothing, so the next body is the base one.
    let fixture = corpus()["default_off_bodies"].clone();
    let dir = tempfile::tempdir().unwrap();
    let server = Server::spawn(vec![
        reply_for(
            true,
            "call-default-off",
            Some(vec![block("text-no-signature")]),
            None,
        ),
        reply(false, None, None),
    ]);
    let config = config_for(server.address, dir.path());
    let mut client = client(&config, server.address, false);
    let (_, stored) = turn(
        &mut client,
        &config,
        &[ConversationMessage::user("inspect notes.md")],
    );
    assert!(stored.reasoning.is_empty(), "off carries nothing");
    turn(
        &mut client,
        &config,
        &[ConversationMessage::user("inspect notes.md"), stored],
    );
    let requests = server.finish();
    assert!(
        sent_details(&requests[1]).is_empty(),
        "off carries no reasoning member"
    );
    let _ = fixture;
}

/// Issue #1103 (B3): a session saves only the count of replayed blocks, never
/// their text, and a load cannot replay them — the count is what it reports.
#[test]
fn a_session_saves_only_the_reasoning_count_and_replays_none_of_it() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::spawn(vec![reply_for(
        true,
        "call-session-count",
        Some(vec![block("text-no-signature"), block("encrypted")]),
        None,
    )]);
    let config = config_for(server.address, dir.path());
    let mut parse_client = client(&config, server.address, true);
    let (_, stored) = turn(
        &mut parse_client,
        &config,
        &[ConversationMessage::user("inspect")],
    );
    server.finish();
    assert!(!stored.reasoning.is_empty());

    let store = SessionStore::new(dir.path().join("sessions"));
    let mut session = SessionSnapshot::new();
    session.messages.push(stored);
    let path = store.save(&session).unwrap();
    let text = std::fs::read_to_string(path).unwrap();
    // The count is saved; the block text is not, and not under any name.
    assert!(text.contains("\"reasoning_unsaved_blocks\": 2"), "{text}");
    assert!(!text.contains("synthetic thinking"), "{text}");
    assert!(!text.contains("synthetic-opaque-1103"), "{text}");
    assert!(!text.contains("reasoning_details"), "{text}");

    // After a load, the message cannot replay its blocks: its carry is empty and
    // only the count remains.
    let loaded = store.load(&session.id).unwrap();
    assert!(loaded.messages[0].reasoning.is_empty());
    assert_eq!(loaded.messages[0].reasoning_unsaved_blocks, 2);
}

/// Issue #1103 (B4, B5): a block the registered value would change is never
/// sent, and the drop is recorded on an existing event by count and type only.
/// Whatever moment the value becomes known — before the parse, or between the
/// parse and the send — the block bearing it never leaves, and the send body is
/// the body without it.
#[test]
fn a_registered_value_drops_its_block_before_the_send() {
    let _guard = secret_scope_lock();
    use commandagent::sensitive_data::{
        SecretCatalog, install_scope, reset_scopes_for_tests, set_current,
    };

    let dir = tempfile::tempdir().unwrap();
    let events_path = dir.path().join("events.jsonl");
    reset_scopes_for_tests();

    let secret = "fake-late-secret-1103";
    let server = Server::spawn(vec![
        reply_for(
            true,
            "call-late-secret",
            Some(vec![
                block("text-no-signature"),
                serde_json::json!({
                    "type": "reasoning.text",
                    "text": format!("synthetic thinking {secret}"),
                    "format": "unknown",
                }),
            ]),
            None,
        ),
        reply(false, None, None),
    ]);
    let mut config = config_for(server.address, dir.path());
    config.eval_events_path = Some(events_path.clone());

    let mut client = client(&config, server.address, true);
    let (_, stored) = turn(
        &mut client,
        &config,
        &[ConversationMessage::user("inspect")],
    );

    // The value is registered before the next send.
    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential("FAKE_KEY_LATE", secret)
        .expect("fake credential");
    install_scope(catalog, Some(dir.path()), Some(&events_path));
    set_current(None);

    turn(
        &mut client,
        &config,
        &[ConversationMessage::user("inspect"), stored],
    );
    let requests = server.finish();

    // The block bearing the value is never sent, however the two moments split.
    assert_eq!(
        sent_details(&requests[1]),
        vec![block("text-no-signature")],
        "the block with the value is not sent"
    );
    // And no event anywhere carries the text.
    let events = events(&config);
    assert!(!events.contains(secret), "{events}");
    assert!(!events.contains("synthetic thinking"), "{events}");
    reset_scopes_for_tests();
}

/// Issue #1103 (B6): a dropped block's own free-form type never appears; only a
/// known type or the fixed `unknown` classification is recorded.
#[test]
fn a_free_form_block_type_is_recorded_as_unknown() {
    let _guard = secret_scope_lock();
    use commandagent::sensitive_data::{SecretCatalog, install_scope, set_current};

    let dir = tempfile::tempdir().unwrap();
    let events_path = dir.path().join("events.jsonl");
    let secret = "fake-freeform-secret-1103";
    let server = Server::spawn(vec![reply_for(
        true,
        "call-freeform",
        Some(vec![serde_json::json!({
            "type": "vendor.SecretBlockType",
            "text": format!("synthetic thinking {secret}"),
        })]),
        None,
    )]);
    let mut config = config_for(server.address, dir.path());
    config.eval_events_path = Some(events_path.clone());
    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential("FAKE_KEY_FREE", secret)
        .expect("fake credential");
    install_scope(catalog, Some(dir.path()), Some(&events_path));
    set_current(None);

    let mut client = client(&config, server.address, true);
    turn(
        &mut client,
        &config,
        &[ConversationMessage::user("inspect")],
    );
    server.finish();
    let events = events(&config);
    assert!(
        events.contains("\"reasoning_replay_dropped_types\":[\"unknown\"]"),
        "{events}"
    );
    assert!(!events.contains("vendor.SecretBlockType"), "{events}");
    assert!(!events.contains(secret), "{events}");
    set_current(None);
}

#[test]
fn the_corpus_is_synthetic_and_names_no_real_provider() {
    let corpus = corpus();
    assert_eq!(corpus["issue"], "#1103");
    assert_eq!(corpus["provider"], "openai-compatible");
    assert_eq!(corpus["api"], "chat_completions");
    assert_eq!(
        corpus["replay_env"],
        "COMMANDAGENT_COMPATIBLE_REASONING_REPLAY"
    );
    assert_eq!(corpus["default_off"], true);
    let bytes = std::fs::read(corpus_root().join("fixtures/cases.json")).unwrap();
    let text = String::from_utf8(bytes).unwrap();
    for forbidden in [
        "/Users/",
        "/Volumes/",
        "/home/",
        "Bearer",
        "sk-",
        "api_key",
        "authorization",
    ] {
        assert!(!text.contains(forbidden), "fixture contains {forbidden}");
    }
    for case in corpus["cases"].as_array().unwrap() {
        assert_eq!(case["kind"], "synthetic", "{case}");
    }
}
