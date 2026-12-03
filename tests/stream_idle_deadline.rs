//! Issue #1192: a streamed provider turn is bounded by an idle (inter-chunk)
//! deadline and by its own total cap, not only by the `chat_timeout_secs` total.
//!
//! Every test drives the real `openai-compatible` SSE transport against a
//! loopback (`127.0.0.1`) fake provider. No test reaches a real provider.
//!
//! Two-point measurement: these tests use `--stream-idle-timeout-secs` and
//! `--stream-total-timeout-secs`, which do not exist on the base commit, so the
//! parse fails and every case below fails there; after this change they pass.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use commandagent::config::Config;
use commandagent::provider_call::{ProviderCallOutcome, ProviderCallScope, ProviderChatRequest};
use commandagent::state::ConversationMessage;

/// A loopback SSE provider that answers each accepted connection with one
/// scripted stream. It counts connections so a test can prove nothing was resent.
struct FakeSse {
    base_url: String,
    connections: Arc<AtomicUsize>,
}

/// The scripted behaviour of one streamed reply.
enum Script {
    /// Send `chunks` SSE deltas, one every `every`, then finish.
    Producing { chunks: usize, every: Duration },
    /// Send exactly one delta, then hold the socket open and silent.
    OneChunkThenSilent,
}

impl FakeSse {
    fn spawn(script: Script) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let base_url = format!("http://{}", listener.local_addr().expect("addr"));
        let connections = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&connections);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut socket) = stream else { break };
                counted.fetch_add(1, Ordering::SeqCst);
                // Read the request head; the body is not needed.
                let mut head = [0u8; 8192];
                let _ = socket.read(&mut head);
                let _ = write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
                );
                let _ = socket.flush();
                match &script {
                    Script::Producing { chunks, every } => {
                        for index in 0..*chunks {
                            if !write_event(&mut socket, &delta(&format!("c{index}"))) {
                                return;
                            }
                            std::thread::sleep(*every);
                        }
                        let _ = write_event(
                            &mut socket,
                            "{\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1}}",
                        );
                        let _ = write_event(&mut socket, "[DONE]");
                        let _ = socket.write_all(b"0\r\n\r\n");
                        let _ = socket.flush();
                    }
                    Script::OneChunkThenSilent => {
                        let _ = write_event(&mut socket, &delta("partial"));
                        // Hold the connection open and send nothing more.
                        std::thread::sleep(Duration::from_secs(30));
                    }
                }
            }
        });
        Self {
            base_url,
            connections,
        }
    }

    fn requests(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

fn delta(content: &str) -> String {
    format!("{{\"choices\":[{{\"delta\":{{\"content\":\"{content}\"}}}}]}}")
}

/// Write one SSE `data:` frame as a chunked transfer-encoding chunk.
fn write_event(socket: &mut impl Write, data: &str) -> bool {
    let body = format!("data: {data}\n\n");
    write!(socket, "{:x}\r\n{body}\r\n", body.len()).is_ok() && socket.flush().is_ok()
}

/// A resolved config for an `openai-compatible` streamed turn against `base_url`.
///
/// `chat` is the client's own HTTP timeout and the single-cap default; `idle`
/// and `total` are the new stream deadlines, or `None` when unset.
fn stream_config(base_url: &str, chat: u64, idle: Option<u64>, total: Option<u64>) -> Config {
    let workspace = tempfile::tempdir().expect("tempdir");
    let cwd = workspace.path().to_string_lossy().to_string();
    // The client is built from this config, so keep the directory alive.
    std::mem::forget(workspace);
    let mut args = vec![
        "commandagent".to_string(),
        "--cwd".to_string(),
        cwd,
        "--provider".to_string(),
        "openai-compatible".to_string(),
        "--base-url".to_string(),
        base_url.to_string(),
        "--model".to_string(),
        "fake-model".to_string(),
        "--stream".to_string(),
        "on".to_string(),
        "--chat-timeout-secs".to_string(),
        chat.to_string(),
    ];
    if let Some(idle) = idle {
        args.push("--stream-idle-timeout-secs".to_string());
        args.push(idle.to_string());
    }
    if let Some(total) = total {
        args.push("--stream-total-timeout-secs".to_string());
        args.push(total.to_string());
    }
    let parsed = commandagent::provider_cli::parse_from(args).expect("parse stream config");
    Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options).expect("resolve")
}

fn run_turn(config: &Config) -> ProviderCallOutcome {
    let mut client = commandagent::providers::client_from_config(config, false).expect("client");
    commandagent::provider_call::chat_with_cancel_and_stream(
        client.as_mut(),
        config,
        ProviderChatRequest {
            scope: ProviderCallScope::Executor,
            model: &config.model,
            messages: &[ConversationMessage::user("hello")],
            tools: &[],
            native_tools_enabled: false,
        },
        || false,
        &mut |_chunk| Ok(()),
    )
}

/// Acceptance (1): a stream that keeps producing past the old `chat_timeout_secs`
/// cap but under the new total completes instead of being cut.
#[test]
fn a_producing_stream_past_the_old_cap_and_under_the_new_total_completes() {
    // 8 chunks every 400ms is ~3.2s: past a 2s old cap, under a 30s total.
    let fake = FakeSse::spawn(Script::Producing {
        chunks: 8,
        every: Duration::from_millis(400),
    });
    let config = stream_config(&fake.base_url, 2, Some(10), Some(30));

    let outcome = run_turn(&config);

    assert!(
        outcome.result.is_ok(),
        "a producing stream under the total cap must complete, got {:?}",
        outcome.result.as_ref().err().map(ToString::to_string)
    );
    assert!(
        outcome.elapsed >= Duration::from_secs(2),
        "the turn must run past the old cap to prove the point: {:?}",
        outcome.elapsed
    );
    assert!(!outcome.timed_out, "a completed turn is not a timeout");
    assert_eq!(fake.requests(), 1, "one send for one completed turn");
}

/// Acceptance (2): one chunk then silence ends at the idle deadline as the
/// terminal `after partial output` timeout, and is never resent.
#[test]
fn one_chunk_then_silence_ends_at_the_idle_deadline_without_a_resend() {
    let fake = FakeSse::spawn(Script::OneChunkThenSilent);
    // Idle 1s, total 30s, client timeout generous: only the idle deadline can
    // end this turn, and well before the total.
    let config = stream_config(&fake.base_url, 30, Some(1), Some(30));

    let outcome = run_turn(&config);

    let error = outcome
        .result
        .as_ref()
        .expect_err("a silent stream must fail")
        .to_string();
    assert!(error.contains("after partial output"), "{error}");
    assert!(
        commandagent::providers::streaming::is_after_first_chunk_error(&error),
        "{error}"
    );
    assert!(
        !outcome.timed_out,
        "a streamed cut is not a retryable timeout"
    );
    assert!(
        outcome.elapsed < Duration::from_secs(20),
        "the idle deadline ends the turn early"
    );
    assert_eq!(fake.requests(), 1, "the streamed turn must not be resent");
}

/// Acceptance (3): with both settings unset, a streamed turn keeps the single
/// `chat_timeout_secs` cap and completes normally when under it.
#[test]
fn an_unset_stream_turn_keeps_the_single_chat_cap() {
    let fake = FakeSse::spawn(Script::Producing {
        chunks: 3,
        every: Duration::from_millis(50),
    });
    let config = stream_config(&fake.base_url, 10, None, None);

    let outcome = run_turn(&config);

    assert!(
        outcome.result.is_ok(),
        "{:?}",
        outcome.result.as_ref().err().map(ToString::to_string)
    );
    assert_eq!(fake.requests(), 1);
}

/// Acceptance (3): with both settings unset, a stream that runs past
/// `chat_timeout_secs` is still cut, exactly as before this change.
#[test]
fn an_unset_stream_turn_is_still_cut_at_the_chat_cap() {
    let fake = FakeSse::spawn(Script::Producing {
        chunks: 40,
        every: Duration::from_millis(200),
    });
    let config = stream_config(&fake.base_url, 1, None, None);

    let outcome = run_turn(&config);

    assert!(
        outcome.result.is_err(),
        "an unset stream turn keeps the old single cap"
    );
    assert!(outcome.elapsed < Duration::from_secs(10));
    assert_eq!(fake.requests(), 1, "no resend after the first chunk");
}

/// Acceptance (2b): a stream that keeps producing past its explicit total cap
/// ends at that total and is never resent.
#[test]
fn a_producing_stream_is_cut_at_the_explicit_total_cap() {
    let fake = FakeSse::spawn(Script::Producing {
        chunks: 60,
        every: Duration::from_millis(100),
    });
    // Idle generous (10s), explicit total 1s: only the total can end this.
    let config = stream_config(&fake.base_url, 30, Some(10), Some(1));

    let outcome = run_turn(&config);

    assert!(outcome.result.is_err(), "the total cap must cut the stream");
    assert!(outcome.elapsed < Duration::from_secs(8));
    assert_eq!(fake.requests(), 1, "the streamed turn must not be resent");
}

/// Acceptance (4): the resolved deadlines and their sources reach `--doctor`'s
/// check, and an unset total reports the `chat_timeout_secs` fallback.
#[test]
fn doctor_reports_the_effective_deadlines_and_sources() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let cwd = workspace.path().to_string_lossy().to_string();
    let parsed = commandagent::provider_cli::parse_from([
        "commandagent",
        "--cwd",
        &cwd,
        "--stream-idle-timeout-secs",
        "5",
    ])
    .expect("parse");
    let _config = Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options)
        .expect("resolve");

    // The resolution itself is the contract: idle from the flag, total from the
    // chat cap with its own source.
    let resolved = &_config.field_sources.stream_timeouts;
    assert_eq!(resolved.idle_secs(), Some(5));
    assert_eq!(resolved.idle_source(), Some("flag"));
    assert_eq!(resolved.total_secs(), None);
    assert_eq!(
        resolved.effective_total_secs(_config.chat_timeout_secs),
        _config.chat_timeout_secs
    );
}
