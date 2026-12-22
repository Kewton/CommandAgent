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
    /// Send one delta, wait `after` (past the chat cap, under the stream total),
    /// then close the socket without a terminating frame: a mid-stream failure
    /// that is not a deadline and must stay a retryable timeout.
    OneChunkThenCloseAfter { after: Duration },
    /// Send no chunk at all, wait `after` (past the chat cap, under the stream
    /// total), then close: a pre-first-chunk stream failure that, with the
    /// stream deadlines set, must be judged against the stream total rather than
    /// the old chat cap.
    NoChunkThenCloseAfter { after: Duration },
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
                    Script::OneChunkThenCloseAfter { after } => {
                        let _ = write_event(&mut socket, &delta("partial"));
                        std::thread::sleep(*after);
                        // Close without `[DONE]`: a truncated stream, not a
                        // deadline. No terminating chunk is written.
                        let _ = socket.shutdown(std::net::Shutdown::Both);
                    }
                    Script::NoChunkThenCloseAfter { after } => {
                        // Send no frame, then close without `[DONE]`.
                        std::thread::sleep(*after);
                        let _ = socket.shutdown(std::net::Shutdown::Both);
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
    let config = Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options)
        .expect("resolve");

    // The resolution itself is the contract: idle from the flag, total from the
    // chat cap with its own source.
    let resolved = &config.field_sources.stream_timeouts;
    assert_eq!(resolved.idle_secs(), Some(5));
    assert_eq!(resolved.idle_source(), Some("flag"));
    assert_eq!(resolved.total_secs(), None);
    assert_eq!(
        resolved.effective_total_secs(config.chat_timeout_secs),
        config.chat_timeout_secs
    );
}

// ---------------------------------------------------------------------------
// Review finding 2: the executor's terminal timeout event and `loop_stop` must
// name the deadline that actually fired, not `chat_timeout_secs`.
// ---------------------------------------------------------------------------

/// Run one real loop turn against `fake` and return the child's run events.
///
/// It drives `run_session_with_outcome_with_ui` (the loop's own entry) with the
/// real `openai-compatible` client the CLI builds, so the whole path — the
/// stream deadlines, the provider call, and the loop's timeout handling — is the
/// shipped one. The events go to a scratch file and are parsed back.
fn loop_run_events(
    fake: &FakeSse,
    chat: u64,
    idle: Option<u64>,
    total: Option<u64>,
) -> Vec<serde_json::Value> {
    let workspace = tempfile::tempdir().expect("tempdir");
    let events_path = workspace.path().join("events.jsonl");
    let config = {
        let mut config = stream_config(&fake.base_url, chat, idle, total);
        config.eval_events_path = Some(events_path.clone());
        config.workspace_root = workspace.path().to_path_buf();
        config.state_dir = workspace.path().join("state");
        config
    };
    let mut client = commandagent::providers::client_from_config(&config, false).expect("client");
    let mut session = commandagent::state::SessionSnapshot::new();
    let _ = commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui(
        client.as_mut(),
        &mut session,
        "Do a bounded, streamed step.",
        &[],
        &config,
        &commandagent::tui::NOOP_UI,
    );
    std::fs::read_to_string(&events_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

fn event_named<'a>(events: &'a [serde_json::Value], name: &str) -> &'a serde_json::Value {
    events
        .iter()
        .find(|event| event["event"] == name)
        .unwrap_or_else(|| panic!("no {name} event in {events:?}"))
}

/// Finding 2: with idle 1s and the chat cap 8s, the idle deadline fires. The
/// executor's `provider_turn_timeout` event, the `loop_stop`, and the saved
/// recovery handoff must all name 1s and `stream_idle`, not 8s.
#[test]
fn the_executor_timeout_event_and_loop_stop_name_the_fired_idle_deadline() {
    let fake = FakeSse::spawn(Script::OneChunkThenSilent);
    let events = loop_run_events(&fake, 8, Some(1), Some(8));

    let timeout = event_named(&events, "provider_turn_timeout");
    assert_eq!(timeout["timeout_secs"], serde_json::json!(1), "{timeout}");
    assert_eq!(
        timeout["timeout_source"],
        serde_json::json!("stream_idle"),
        "{timeout}"
    );

    let stop = event_named(&events, "loop_stop");
    assert_eq!(stop["reason"], serde_json::json!("provider_turn_timeout"));
    assert_eq!(
        stop["provider_turn_timeout_secs"],
        serde_json::json!(1),
        "{stop}"
    );
}

/// Finding 2/3 control: with both settings unset the event shape is exactly the
/// old one — `timeout_secs` is the chat cap and there is no `timeout_source`.
#[test]
fn an_unset_executor_timeout_event_keeps_the_old_shape() {
    let fake = FakeSse::spawn(Script::OneChunkThenSilent);
    let events = loop_run_events(&fake, 1, None, None);

    let timeout = event_named(&events, "provider_turn_timeout");
    assert_eq!(timeout["timeout_secs"], serde_json::json!(1), "{timeout}");
    assert!(
        timeout.get("timeout_source").is_none(),
        "an unset turn gains no field: {timeout}"
    );
    let stop = event_named(&events, "loop_stop");
    assert_eq!(
        stop["provider_turn_timeout_secs"],
        serde_json::json!(1),
        "{stop}"
    );
}

/// Finding 3: a streamed turn that fails between the old chat cap and the new
/// total is not mistaken for a completed turn. With chat 1s, idle 5s, total 30s,
/// a stream truncated 3s in (after one chunk) is a terminal after-first-chunk
/// failure: it is reported honestly, the run does not continue as if it
/// succeeded, and the outcome is not the retryable timeout of the plain cap.
#[test]
fn a_stream_failure_between_the_caps_is_reported_not_hidden() {
    let fake = FakeSse::spawn(Script::OneChunkThenCloseAfter {
        after: Duration::from_secs(3),
    });
    let workspace = tempfile::tempdir().expect("tempdir");
    let events_path = workspace.path().join("events.jsonl");
    let config = {
        let mut config = stream_config(&fake.base_url, 1, Some(5), Some(30));
        config.eval_events_path = Some(events_path.clone());
        config.workspace_root = workspace.path().to_path_buf();
        config.state_dir = workspace.path().join("state");
        config
    };
    let mut client = commandagent::providers::client_from_config(&config, false).expect("client");
    let mut session = commandagent::state::SessionSnapshot::new();
    let error = commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui(
        client.as_mut(),
        &mut session,
        "Do a bounded, streamed step.",
        &[],
        &config,
        &commandagent::tui::NOOP_UI,
    )
    .expect_err("a truncated stream past the chat cap must not pass as done")
    .to_string();
    assert!(!error.is_empty());
    assert!(
        error.contains("provider stream failed after partial output:"),
        "the last stream failure is reported: {error}"
    );
    assert!(
        commandagent::providers::streaming::is_after_first_chunk_error(&error),
        "the last failure is the after-first-chunk stream failure: {error}"
    );
    // #1418（ユーザーの決定 2026-12-21）で最初の chunk の後の失敗も loop の
    // 層で 2 回まで送り直す。送り直しても最後のエラーは隠さない。
    assert_eq!(fake.requests(), 3, "two resends after the first chunk");
    assert!(
        !error.contains("exceeded the configured wall-clock cap"),
        "a truncated stream is not a cap timeout: {error}"
    );
    let events = std::fs::read_to_string(&events_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .collect::<Vec<_>>();
    let retries = events
        .iter()
        .filter(|event| event["event"] == "provider_transient_retry")
        .collect::<Vec<_>>();
    assert_eq!(retries.len(), 2, "{events:?}");
    assert_eq!(retries[0]["attempt"], serde_json::json!(1), "{retries:?}");
    assert_eq!(
        retries[0]["attempt_limit"],
        serde_json::json!(2),
        "{retries:?}"
    );
    assert_eq!(retries[1]["attempt"], serde_json::json!(2), "{retries:?}");
    assert_eq!(
        retries[1]["attempt_limit"],
        serde_json::json!(2),
        "{retries:?}"
    );
    let exhausted = events
        .iter()
        .filter(|event| event["event"] == "provider_transient_retry_exhausted")
        .collect::<Vec<_>>();
    assert_eq!(exhausted.len(), 1, "{events:?}");
}

/// Finding 3: a streamed turn that fails *before its first chunk* between the
/// old chat cap and the new total is not reported as a timeout at all. With chat
/// 1s, idle 30s, total 30s the pre-first-chunk close at ~3s is inside every
/// configured bound, so the run must not emit `provider_turn_timeout` for it.
/// The old code passed the chat seconds to `turn_timed_out`, which called a 3s
/// failure a 1s-cap timeout.
#[test]
fn a_pre_chunk_stream_failure_under_the_stream_total_is_not_a_timeout() {
    let fake = FakeSse::spawn(Script::NoChunkThenCloseAfter {
        after: Duration::from_secs(3),
    });
    let workspace = tempfile::tempdir().expect("tempdir");
    let events_path = workspace.path().join("events.jsonl");
    let config = {
        let mut config = stream_config(&fake.base_url, 1, Some(30), Some(30));
        config.eval_events_path = Some(events_path.clone());
        config.workspace_root = workspace.path().to_path_buf();
        config.state_dir = workspace.path().join("state");
        config
    };
    let mut client = commandagent::providers::client_from_config(&config, false).expect("client");
    let mut session = commandagent::state::SessionSnapshot::new();
    let _ = commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui(
        client.as_mut(),
        &mut session,
        "Do a bounded, streamed step.",
        &[],
        &config,
        &commandagent::tui::NOOP_UI,
    );
    let events = std::fs::read_to_string(&events_path).unwrap_or_default();
    assert!(
        !events.contains("\"provider_turn_timeout\""),
        "a 3s pre-chunk failure under a 30s stream total is not a timeout: {events}"
    );
}

// ---------------------------------------------------------------------------
// Review finding 1: the SSE transport's per-read timer must not cut a producing
// stream before the caller's own stream deadlines do.
// ---------------------------------------------------------------------------

/// Finding 1: chunks arrive every 2.4s — far slower than the 1s chat cap, well
/// inside a 4s idle deadline and an 8s total. Before the fix the SSE client's
/// read timer is the 1s chat cap, so the stream dies at ~1s with an HTTP read
/// error (finish_reason=error, timed_out=false). With the read bound raised to
/// the stream's effective total it completes.
#[test]
fn a_slow_producing_stream_is_not_cut_by_the_chat_read_timer() {
    let fake = FakeSse::spawn(Script::Producing {
        chunks: 3,
        every: Duration::from_millis(2400),
    });
    let config = stream_config(&fake.base_url, 1, Some(4), Some(8));

    let started = std::time::Instant::now();
    let outcome = run_turn(&config);
    let elapsed = started.elapsed();

    assert!(
        outcome.result.is_ok(),
        "a stream slower than the chat cap but inside its own bounds must complete, got {:?}",
        outcome.result.as_ref().err().map(ToString::to_string)
    );
    assert!(
        elapsed >= Duration::from_secs(2),
        "the turn must run well past the 1s chat cap: {elapsed:?}"
    );
    assert_eq!(fake.requests(), 1, "one send for one completed turn");
}

/// Finding 1 (unset control): with no stream deadline the SSE read timer is the
/// `chat_timeout_secs` itself, so a 2.4s-gap stream still dies at ~1s with the
/// pre-#1192 failure shape. This pins the unset behavior the fix must preserve.
#[test]
fn an_unset_stream_keeps_the_chat_read_timer() {
    let fake = FakeSse::spawn(Script::Producing {
        chunks: 3,
        every: Duration::from_millis(2400),
    });
    let config = stream_config(&fake.base_url, 1, None, None);

    let started = std::time::Instant::now();
    let outcome = run_turn(&config);
    let elapsed = started.elapsed();

    assert!(
        outcome.result.is_err(),
        "with no stream deadline the 1s chat read timer still ends the stream"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "the unset read timer stays the chat cap, not a stream total: {elapsed:?}"
    );
    assert_eq!(fake.requests(), 1, "a cut stream is not resent");
}

// ---------------------------------------------------------------------------
// Review finding 4: a preset must reject zero, like the CLI flag.
// ---------------------------------------------------------------------------

#[test]
fn a_preset_rejects_a_zero_stream_deadline() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join(".commandagent")).unwrap();
    std::fs::write(
        dir.path().join(".commandagent/config.toml"),
        "[preset.bad]\nstream_idle_timeout_secs = 0\n",
    )
    .unwrap();
    let cwd = dir.path().to_string_lossy().to_string();
    let parsed =
        commandagent::provider_cli::parse_from(["commandagent", "--cwd", &cwd, "--preset", "bad"])
            .expect("parse");
    let error = Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options)
        .expect_err("a zero idle deadline must be rejected")
        .to_string();
    assert!(error.contains("stream_idle_timeout_secs"), "{error}");
    assert!(error.contains("positive"), "{error}");

    std::fs::write(
        dir.path().join(".commandagent/config.toml"),
        "[preset.bad]\nstream_total_timeout_secs = 0\n",
    )
    .unwrap();
    let parsed =
        commandagent::provider_cli::parse_from(["commandagent", "--cwd", &cwd, "--preset", "bad"])
            .expect("parse");
    let error = Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options)
        .expect_err("a zero total deadline must be rejected")
        .to_string();
    assert!(error.contains("stream_total_timeout_secs"), "{error}");
    assert!(error.contains("positive"), "{error}");
}
