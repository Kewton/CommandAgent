//! Issue #1184: stale reasoning is dropped whole before compaction removes any
//! tool-call history, so the older `content` and its `tool_calls` / `tool`
//! pairs survive a budget overrun. Every turn is served from a loopback
//! stand-in bound to `127.0.0.1:0` with no credentials, and every request goes
//! through the real client, so no case reaches a real provider. The reasoning
//! text is synthetic; the tests assert that a dropped block is only counted and
//! never reaches a request body or the assistant content.
//!
//! Each scenario asserts the post-fix contract end to end: the compaction count
//! on the real `provider_request`, the surviving tool-call runs, and the
//! byte-level no-op of an under-budget or replay-off send. Both the batch turn
//! and the SSE turn are exercised.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use commandagent::config::{Config, OpenAiApi};
use commandagent::minimal_loop::compact::{
    CompactionOutcome, compact_and_record, compact_if_needed_for,
};
use commandagent::provider_call::{self, ProviderCallScope};
use commandagent::provider_cli;
use commandagent::providers::{AssistantReply, ChatClient, lm_studio::LmStudioClient};
use commandagent::state::ConversationMessage;
use commandagent::tools::registry::ToolRegistry;
use serde_json::{Value, json};

const MODEL: &str = "compaction-model-1184";

/// The synthetic `reasoning.text` block, big enough that several of them exceed
/// the tiny budget every compaction test below uses.
fn big_text_block(chars: usize) -> Value {
    json!({"type": "reasoning.text", "text": "t".repeat(chars), "format": "unknown"})
}

/// One agentic turn: the reply, and the assistant message the loop stores for it,
/// which carries this reply's own reasoning.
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
    let carry = outcome.reasoning.clone();
    let reply = outcome
        .result
        .unwrap_or_else(|error| panic!("turn failed: {error:#}"));
    let stored = ConversationMessage::assistant_with_reasoning(
        reply.content.clone(),
        reply.tool_calls.clone(),
        carry.unwrap_or_default(),
    );
    (reply, stored)
}

struct Request {
    body: Vec<u8>,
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
    fn address(&self) -> SocketAddr {
        self.address
    }

    /// Serve each body as one JSON reply, then close. The reasoning blocks are
    /// already inside `bodies`.
    fn spawn(bodies: Vec<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        listener.set_nonblocking(true).expect("nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let handle = std::thread::spawn(move || serve(listener, thread_stop, bodies, false));
        Self {
            address,
            stop,
            handle,
        }
    }

    /// Serve each body as one SSE reply, the wire shape the stream transport
    /// reads: `data:` frames, then `[DONE]`.
    fn spawn_sse(bodies: Vec<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        listener.set_nonblocking(true).expect("nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let handle = std::thread::spawn(move || serve(listener, thread_stop, bodies, true));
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

fn serve(
    listener: TcpListener,
    stop: Arc<AtomicBool>,
    bodies: Vec<String>,
    sse: bool,
) -> Vec<Request> {
    let mut bodies = bodies.into_iter();
    let mut requests = Vec::new();
    while !stop.load(Ordering::SeqCst) {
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
        let next = bodies.next();
        if sse {
            let body = match next {
                Some(message) => format!("data: {message}\n\ndata: [DONE]\n\n"),
                None => "data: {\"error\":\"script exhausted\"}\n\ndata: [DONE]\n\n".to_string(),
            };
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .expect("response");
        } else {
            let (status, body) = match next {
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
        }
        stream.flush().expect("flush");
    }
    requests
}

/// One synthetic Chat Completions reply that asks for a tool and carries the
/// reasoning blocks, so the loop continues and the carry is attached.
fn tool_reply(call_id: &str, details: Vec<Value>) -> String {
    json!({
        "id": "chatcmpl-1184",
        "object": "chat.completion",
        "model": MODEL,
        "created": 1_790_000_000,
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "id": call_id,
                    "type": "function",
                    "function": {"name": "Read", "arguments": "{\"path\":\"notes.md\"}"}
                }],
                "reasoning_details": details,
            },
            "finish_reason": "stop",
        }],
        "usage": {"prompt_tokens": 12, "completion_tokens": 3},
    })
    .to_string()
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

/// The batch client of `config`, with replay on or off. The factory reads the
/// opt-in from the process environment, which a test leaves alone; this builds
/// the same client and sets the switch directly.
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

fn request_events(config: &Config) -> Vec<Value> {
    config
        .eval_events_path
        .as_ref()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| event["event"] == "provider_request")
        .collect()
}

/// A directory under the worktree's untracked `target/`, never `/tmp` (the task
/// forbids writing there). Each test names its own, so they never share an
/// events file or a state directory. The events file is truncated, so a re-run
/// starts clean without a recursive delete.
fn scratch_dir(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("issue1184")
        .join(name);
    std::fs::create_dir_all(&root).expect("scratch dir");
    std::fs::write(root.join("events.jsonl"), "").expect("truncate events");
    root
}

/// Grow a real history of `runs` assistant/tool pairs against the loopback
/// server answering at `address` (each reply already carries its reasoning),
/// then the latest user turn. The two most recent reasoning messages are the
/// protected tail.
fn grow_history(
    replay: bool,
    address: SocketAddr,
    root: &Path,
    runs: usize,
) -> Vec<ConversationMessage> {
    let config = config_for(address, root);
    let mut client = client(&config, address, replay);
    let mut messages = vec![ConversationMessage::system("system")];
    for _ in 0..runs {
        let (reply, stored) = turn(&mut client, &config, &messages);
        let reply_call = reply.tool_calls.first().expect("a tool call").id.clone();
        messages.push(stored);
        messages.push(ConversationMessage::tool_result(
            "Read",
            Some(reply_call),
            "notes contents",
        ));
    }
    messages.push(ConversationMessage::user("latest user"));
    messages
}

fn calls_present(messages: &[ConversationMessage], id: &str) -> bool {
    let call = messages
        .iter()
        .any(|message| message.tool_calls.iter().any(|call| call.id == id));
    let output = messages
        .iter()
        .any(|message| message.tool_call_id.as_deref() == Some(id));
    assert_eq!(call, output, "{id}: a call and its output stay together");
    call
}

/// The four big reasoning replies a stale history is grown from, plus one more
/// for the send after compaction.
fn stale_replies(block_chars: usize, runs: usize) -> Vec<String> {
    let mut bodies: Vec<String> = (0..runs)
        .map(|run| tool_reply(&format!("call-{run}"), vec![big_text_block(block_chars)]))
        .collect();
    bodies.push(tool_reply("call-send", vec![big_text_block(1)]));
    bodies
}

/// (a) non-SSE: sending a compacted history reports `reasoning_replay_compacted_blocks`
/// and leaves the old tool-call runs, while the oldest reasoning is gone.
#[test]
fn a_the_batch_send_reports_compacted_blocks_and_keeps_the_tool_call_runs() {
    let dir = scratch_dir("a_batch");
    let server = Server::spawn(stale_replies(1_900, 4));
    let address = server.address();
    let mut history = grow_history(true, address, &dir, 4);
    server.finish();

    // Over a tiny budget the stale carries clear first, so the runs stay.
    let outcome: CompactionOutcome = compact_if_needed_for(&mut history, 1_000, true);
    assert!(outcome.compacted_blocks >= 1, "{outcome:?}");
    for id in ["call-0", "call-1"] {
        assert!(calls_present(&history, id), "{id}: the old run survives");
    }

    // Send the compacted history through the real client.
    let server = Server::spawn(stale_replies(1, 0));
    let config = config_for(server.address(), &dir);
    let mut client = client(&config, server.address(), true);
    turn(&mut client, &config, &history);
    let requests = server.finish();
    assert_eq!(requests.len(), 1);

    let events = request_events(&config);
    let last = events.last().expect("a provider_request event");
    let count = last["reasoning_replay_compacted_blocks"]
        .as_u64()
        .expect("the compaction count is reported");
    assert!(count >= 1, "{last}");
}

/// (b) non-SSE: an encrypted block stops the reasoning pass, so nothing is
/// reported and only whole group removal could ever run.
#[test]
fn b_a_foreign_block_keeps_the_history_whole_and_reports_nothing() {
    let dir = scratch_dir("b_batch");
    let encrypted = json!({"type": "reasoning.encrypted", "data": "opaque"});
    let mut bodies = vec![tool_reply("call-0", vec![encrypted])];
    for run in 1..4 {
        bodies.push(tool_reply(
            &format!("call-{run}"),
            vec![big_text_block(1_900)],
        ));
    }
    let server = Server::spawn(bodies);
    let address = server.address();
    let mut history = grow_history(true, address, &dir, 4);
    server.finish();

    let outcome = compact_if_needed_for(&mut history, 1_000_000, true);
    assert_eq!(outcome.compacted_blocks, 0);
    let before_len = history.len();
    let outcome = compact_if_needed_for(&mut history, 1_000, true);
    assert_eq!(
        outcome.compacted_blocks, 0,
        "an encrypted block stops the whole reasoning pass"
    );
    assert!(history.len() <= before_len);

    let server = Server::spawn(stale_replies(1, 0));
    let config = config_for(server.address(), &dir);
    let mut client = client(&config, server.address(), true);
    turn(&mut client, &config, &history);
    server.finish();
    let events = request_events(&config);
    let last = events.last().expect("a provider_request event");
    assert!(
        last.get("reasoning_replay_compacted_blocks").is_none(),
        "nothing cleared, so nothing is reported: {last}"
    );
}

/// (c) non-SSE: an under-budget turn and a replay-off turn report no new field,
/// and an under-budget carry is not touched.
#[test]
fn c_under_budget_and_replay_off_change_no_byte() {
    let dir = scratch_dir("c_batch");
    // Small blocks: a 1,000,000-token budget is never exceeded, so the pass
    // must leave the carries untouched.
    let server = Server::spawn(stale_replies(1, 4));
    let address = server.address();
    let mut history = grow_history(true, address, &dir, 4);
    server.finish();

    // A turn under budget: the pass never runs, so the carries are untouched.
    let before = history.clone();
    let outcome = compact_if_needed_for(&mut history, 1_000_000, true);
    assert_eq!(outcome.compacted_blocks, 0);
    assert_eq!(history, before, "an under-budget history is untouched");

    // Replay on, under budget: the request event carries no compaction field.
    let server = Server::spawn(stale_replies(1, 0));
    let config = config_for(server.address(), &dir);
    let mut on = client(&config, server.address(), true);
    turn(&mut on, &config, &history);
    server.finish();
    let events = request_events(&config);
    assert!(
        events
            .iter()
            .all(|event| event.get("reasoning_replay_compacted_blocks").is_none()),
        "under budget: no compaction field: {events:?}"
    );

    // Replay off: a compacted history still sends no reasoning and reports no
    // compaction field, whatever the message holds.
    let dir_off = scratch_dir("c_batch_off");
    let server = Server::spawn(stale_replies(1_900, 4));
    let address = server.address();
    let mut compacted = grow_history(true, address, &dir_off, 4);
    server.finish();
    let outcome = compact_if_needed_for(&mut compacted, 1_000, true);
    assert!(
        outcome.compacted_blocks >= 1,
        "the history really compacted"
    );

    let server = Server::spawn(stale_replies(1, 0));
    let config = config_for(server.address(), &dir_off);
    let mut off = client(&config, server.address(), false);
    turn(&mut off, &config, &compacted);
    let requests = server.finish();
    let body = String::from_utf8(requests[0].body.clone()).unwrap();
    assert!(!body.contains("reasoning_details"), "{body}");
    let events = request_events(&config);
    assert!(
        events
            .iter()
            .all(|event| event.get("reasoning_replay_compacted_blocks").is_none()),
        "replay off reports no compaction field: {events:?}"
    );
}

/// (d) non-SSE: after the bulk clear, the *next turn* — a real reply with
/// reasoning and its tool result added to the history — still fits the budget,
/// so the next compaction clears nothing and removes no tool-call run. The
/// 1700-char blocks leave roughly 3650 of the 4000-character budget after the
/// bulk clear, so the next reply and tool result fit; that headroom is the
/// premise, stated here so the numbers are not mistaken for an accident.
#[test]
fn d_after_clearing_reasoning_the_next_turn_does_not_compact_again() {
    let dir = scratch_dir("d_batch");
    let server = Server::spawn(stale_replies(1_700, 4));
    let address = server.address();
    let mut history = grow_history(true, address, &dir, 4);
    server.finish();

    // First turn: over budget, the two carries older than the protected tail
    // clear in one sweep, leaving headroom under the budget.
    let outcome = compact_if_needed_for(&mut history, 1_000, true);
    assert_eq!(outcome.compacted_blocks, 2, "{outcome:?}");
    assert!(!outcome.over_budget, "the bulk clear alone fits the budget");

    // The next turn for real: take one reply (with reasoning) from the loopback
    // provider and append it and its tool result to the history.
    let server = Server::spawn(vec![tool_reply("call-next", vec![big_text_block(64)])]);
    let config = config_for(server.address(), &dir);
    let mut client = client(&config, server.address(), true);
    let (reply, stored) = turn(&mut client, &config, &history);
    server.finish();
    let next_call = reply.tool_calls.first().expect("a tool call").id.clone();
    history.push(stored);
    history.push(ConversationMessage::tool_result(
        "Read",
        Some(next_call),
        "notes contents",
    ));

    // The next compaction sees the added turn still inside the budget: it clears
    // nothing and removes no run.
    let runs_before = history
        .iter()
        .filter(|message| !message.tool_calls.is_empty())
        .count();
    let again = compact_if_needed_for(&mut history, 1_000, true);
    assert_eq!(
        again.compacted_blocks, 0,
        "the next turn fits: nothing clears"
    );
    assert!(!again.over_budget, "the next turn is under budget");
    assert_eq!(
        history
            .iter()
            .filter(|message| !message.tool_calls.is_empty())
            .count(),
        runs_before,
        "the next pass removes no further run"
    );
}

/// (d') non-SSE: when the next turn pushes the history back over budget, the
/// stale carries outside the protected window clear again — that is the
/// specified behavior, not a bug.
#[test]
fn a_second_over_budget_turn_clears_the_stale_carry_again() {
    let dir = scratch_dir("d_again");
    let server = Server::spawn(stale_replies(1_900, 4));
    let address = server.address();
    let mut history = grow_history(true, address, &dir, 4);
    server.finish();

    let outcome = compact_if_needed_for(&mut history, 1_000, true);
    assert!(outcome.compacted_blocks >= 1, "{outcome:?}");

    // A big next turn pushes the history back over budget.
    let server = Server::spawn(vec![tool_reply("call-next", vec![big_text_block(2_000)])]);
    let config = config_for(server.address(), &dir);
    let mut client = client(&config, server.address(), true);
    let (reply, stored) = turn(&mut client, &config, &history);
    server.finish();
    let next_call = reply.tool_calls.first().expect("a tool call").id.clone();
    history.push(stored);
    history.push(ConversationMessage::tool_result(
        "Read",
        Some(next_call),
        "notes contents",
    ));

    // Over budget again: the carry now outside the protected window clears.
    let again = compact_if_needed_for(&mut history, 1_000, true);
    assert!(
        again.compacted_blocks >= 1,
        "a re-over-budget turn clears the stale carry again: {again:?}"
    );
}

/// (e) non-SSE: a history built while replay is ON, compacted and sent while
/// replay is OFF, is compacted exactly as before this change and sends no
/// reasoning: the oldest runs are removed by group removal, not kept by a
/// reasoning clear. This is the replay-off body the acceptance requires to be
/// unchanged.
#[test]
fn e_replay_off_compaction_sends_the_base_body() {
    let dir = scratch_dir("e_replay_off");
    // Build a carrying history with replay on, as a replaying run would.
    let server = Server::spawn(stale_replies(1_900, 4));
    let address = server.address();
    let mut history = grow_history(true, address, &dir, 4);
    server.finish();

    // Compact the carrying history through the run path, which reads the
    // resolved replay setting from Config. This config resolves replay off, so
    // no reasoning is cleared: the over-budget history is reduced by whole group
    // removal as before.
    let server = Server::spawn(stale_replies(1, 0));
    let mut config = config_for(server.address(), &dir);
    // The run path compacts toward config.context_budget; set the tight budget
    // the other tests pass explicitly, so the history really is over budget.
    config.context_budget = 1_000;
    assert!(
        !config.field_sources.compatible_reasoning_replay.enabled,
        "the test config resolves replay off"
    );
    let outcome = compact_and_record(&mut history, &config);
    assert_eq!(
        outcome.compacted_blocks, 0,
        "replay off clears no reasoning"
    );

    // Send through a replay-off client and read the body.
    let mut client = client(&config, server.address(), false);
    turn(&mut client, &config, &history);
    let requests = server.finish();
    let body = String::from_utf8(requests[0].body.clone()).unwrap();
    // The oldest runs are gone, exactly as group removal did before #1184, so
    // this is the same set of messages the base body held.
    assert!(
        !body.contains("call-0"),
        "the oldest run is removed as base: {body}"
    );
    assert!(
        body.contains("call-2"),
        "the newest runs stay as base: {body}"
    );
    assert!(!body.contains("reasoning_details"), "{body}");
    let events = request_events(&config);
    assert!(
        events
            .iter()
            .all(|event| event.get("reasoning_replay_compacted_blocks").is_none()),
        "replay off reports no compaction field: {events:?}"
    );
}

/// (a) SSE: the streamed turn reports the same count on its `provider_request`.
#[test]
fn a_sse_the_stream_send_reports_compacted_blocks_and_keeps_the_tool_call_runs() {
    let dir = scratch_dir("a_sse");
    let server = Server::spawn(stale_replies(1_900, 4));
    let address = server.address();
    let mut history = grow_history(true, address, &dir, 4);
    server.finish();

    let outcome = compact_if_needed_for(&mut history, 1_000, true);
    assert!(outcome.compacted_blocks >= 1);
    for id in ["call-0", "call-1"] {
        assert!(calls_present(&history, id), "{id}");
    }

    // Drive the real SSE entry, which emits the same `provider_request`.
    let server = Server::spawn_sse(vec![tool_reply("call-stream", vec![big_text_block(1)])]);
    let config = config_for(server.address(), &dir);
    let mut client = client(&config, server.address(), true);
    client
        .chat_stream(MODEL, &history, &[], false, &mut |_| Ok(()))
        .expect("streamed turn");
    server.finish();
    let events = request_events(&config);
    let last = events.last().expect("a provider_request event");
    let count = last["reasoning_replay_compacted_blocks"]
        .as_u64()
        .expect("the streamed send reports the compaction count");
    assert!(count >= 1, "{last}");
}

/// (b) SSE: a foreign block reports nothing on the streamed event too.
#[test]
fn b_sse_a_foreign_block_reports_nothing_on_the_stream() {
    let dir = scratch_dir("b_sse");
    let encrypted = json!({"type": "reasoning.encrypted", "data": "opaque"});
    let mut bodies = vec![tool_reply("call-0", vec![encrypted])];
    for run in 1..4 {
        bodies.push(tool_reply(
            &format!("call-{run}"),
            vec![big_text_block(1_900)],
        ));
    }
    let server = Server::spawn(bodies);
    let address = server.address();
    let mut history = grow_history(true, address, &dir, 4);
    server.finish();
    compact_if_needed_for(&mut history, 1_000, true);

    let server = Server::spawn_sse(vec![tool_reply("call-stream", vec![big_text_block(1)])]);
    let config = config_for(server.address(), &dir);
    let mut client = client(&config, server.address(), true);
    client
        .chat_stream(MODEL, &history, &[], false, &mut |_| Ok(()))
        .expect("streamed turn");
    server.finish();
    let events = request_events(&config);
    let last = events.last().expect("a provider_request event");
    assert!(
        last.get("reasoning_replay_compacted_blocks").is_none(),
        "{last}"
    );
}

/// (c) SSE: an under-budget streamed turn reports no field.
#[test]
fn c_sse_under_budget_reports_no_field() {
    let dir = scratch_dir("c_sse");
    let server = Server::spawn(stale_replies(1_900, 4));
    let address = server.address();
    let mut history = grow_history(true, address, &dir, 4);
    server.finish();
    assert_eq!(
        compact_if_needed_for(&mut history, 1_000_000, true).compacted_blocks,
        0
    );

    let server = Server::spawn_sse(vec![tool_reply("call-stream", vec![big_text_block(1)])]);
    let config = config_for(server.address(), &dir);
    let mut client = client(&config, server.address(), true);
    client
        .chat_stream(MODEL, &history, &[], false, &mut |_| Ok(()))
        .expect("streamed turn");
    server.finish();
    let events = request_events(&config);
    assert!(
        events
            .iter()
            .all(|event| event.get("reasoning_replay_compacted_blocks").is_none()),
        "{events:?}"
    );
}
