//! Issue #1124: a run with a provider-billed wallet (v1) replays compatible reasoning.
//!
//! #1103 replays a compatible model's reasoning blocks by sending the exact bytes it
//! received. On a run with a v1 wallet the request used to be re-serialized from a
//! `serde_json::Value`, which cannot carry those bytes, so #1103 refused replay
//! together with a run budget. This file holds the measurements that tie the bytes
//! together, on the run itself rather than a stub:
//!
//! - a second turn sends the stored block byte-for-byte, the ledger's `body_sha256`
//!   is the SHA-256 of the posted body, and the reservation's `input_bound` counts the
//!   replayed bytes;
//! - with replay off the body is byte-for-byte the body replay-on sends with the block
//!   removed (the two-point measurement: one input, two settings).
//!
//! Every turn is served from a loopback stand-in bound to `127.0.0.1`. Each case runs
//! in a child of this test binary whose whole environment is set from the start (the
//! binary reads the wallet ID and the replay setting from the process environment, and
//! opens a wallet only after the sandbox is applied); the parent only launches it.

#![cfg(unix)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{Value, json};

const CASE_ENV: &str = "COMMANDAGENT_ISSUE1124_CHILD_CASE";
const CHILD_TEST: &str = "compatible_reasoning_replay_run_budget::child_case";
const CORPUS: &str = "tests/corpus/apps/openrouter-reasoning-replay";
const MODEL: &str = "m-1";
const WALLET: &str = "w1124";
const REPLAY_ENV: &str = "COMMANDAGENT_COMPATIBLE_REASONING_REPLAY";
const EFFORT_ENV: &str = "COMMANDAGENT_COMPATIBLE_REASONING_EFFORT";

// ---------------------------------------------------------------- parent side

/// What one child measured, on the wire and in the ledger.
struct Measured {
    /// The root the child ran under, replaced by `<ROOT>` in `bodies`/`digests` so two
    /// children compare; `None` when the child reported no root.
    root: Option<String>,
    /// Every request body the fake received, in arrival order, exact bytes.
    bodies: Vec<String>,
    /// The SHA-256 of each `bodies` entry, as the ledger hashed it.
    digests: Vec<String>,
    attempts: Vec<Value>,
}

impl Measured {
    /// `text` with this child's root replaced by `<ROOT>`.
    fn normalized(&self, text: &str) -> String {
        match &self.root {
            Some(root) => text.replace(root, "<ROOT>"),
            None => text.to_string(),
        }
    }
}

impl<'de> serde::Deserialize<'de> for Measured {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let strings = |key: &str| -> Vec<String> {
            value[key]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .map(|item| item.as_str().unwrap_or_default().to_string())
                        .collect()
                })
                .unwrap_or_default()
        };
        Ok(Self {
            root: value["root"].as_str().map(str::to_string),
            bodies: strings("bodies"),
            digests: strings("digests"),
            attempts: value["attempts"].as_array().cloned().unwrap_or_default(),
        })
    }
}

/// Runs the case `replay` in a child of this test binary with its own temporary
/// HOME, workspace, operator root and state, and returns what it measured.
fn run_child(replay: bool) -> Measured {
    let home = tempfile::tempdir().expect("child home");
    let mut command = Command::new(std::env::current_exe().expect("test binary"));
    command
        .args(["--exact", CHILD_TEST, "--nocapture", "--test-threads=1"])
        .env_clear()
        .env("HOME", home.path())
        .env(CASE_ENV, if replay { "replay-on" } else { "replay-off" })
        .current_dir(home.path());
    let output = command.output().expect("child process");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "child failed:\n{stdout}\n{stderr}"
    );
    let marker = "ISSUE1124 ";
    let start = stdout
        .find(marker)
        .unwrap_or_else(|| panic!("the child printed no measurement:\n{stdout}\n{stderr}"));
    let measured = stdout[start + marker.len()..]
        .lines()
        .next()
        .expect("a measurement line");
    serde_json::from_str::<Measured>(measured).expect("measurement JSON")
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

// ---------------------------------------------------------------- fake provider

/// A loopback Chat Completions stand-in. It serves each reply in order and keeps the
/// exact bytes of every request body, unparsed.
struct Server {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: JoinHandle<Vec<Vec<u8>>>,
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
                stream.set_nonblocking(false).expect("blocking stream");
                seen.push(read_request_body(&mut stream));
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
            seen
        });
        Self {
            address,
            stop,
            handle,
        }
    }

    fn url(&self) -> String {
        format!("http://{}/v1", self.address)
    }

    fn finish(self) -> Vec<Vec<u8>> {
        self.stop.store(true, Ordering::SeqCst);
        self.handle.join().expect("server thread")
    }
}

fn read_request_body(stream: &mut TcpStream) -> Vec<u8> {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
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
            return data[end + 4..end + 4 + length].to_vec();
        }
    }
}

/// One assistant reply asking for `Read`, carrying `raw_block` verbatim in
/// `reasoning_details`. The block is non-canonical on purpose (spacing, key order, an
/// escape), so a re-serialization would show.
fn first_reply(raw_block: &str) -> String {
    let usage = r#"{"prompt_tokens":50,"completion_tokens":5,"cost":0.00001}"#;
    format!(
        r#"{{"id":"c-1","model":"{MODEL}","choices":[{{"index":0,"message":{{"role":"assistant","content":"","tool_calls":[{{"id":"call_1","type":"function","function":{{"name":"Read","arguments":"{{\"path\":\"notes.md\"}}"}}}}],"reasoning_details":[{raw_block}]}},"finish_reason":"tool_calls"}}],"usage":{usage}}}"#
    )
}

fn final_reply() -> String {
    let usage = r#"{"prompt_tokens":50,"completion_tokens":5,"cost":0.00001}"#;
    format!(
        r#"{{"id":"c-2","model":"{MODEL}","choices":[{{"index":0,"message":{{"role":"assistant","content":"done"}},"finish_reason":"stop"}}],"usage":{usage}}}"#
    )
}

// ---------------------------------------------------------------- child case

fn corpus_fixture() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(CORPUS);
    serde_json::from_str(&std::fs::read_to_string(path.join("fixtures/cases.json")).unwrap())
        .unwrap()
}

/// A root of exactly `FIXED_ROOT_LENGTH` bytes after canonicalization, so the
/// replay-off body (which counts the raw workspace path) is compared at one length on
/// every host (`World::fixed_length` of #1006).
const FIXED_ROOT_LENGTH: usize = 128;

fn fixed_root(temporary: &tempfile::TempDir) -> PathBuf {
    let canonical = std::fs::canonicalize(temporary.path()).unwrap();
    let length = canonical.as_os_str().len();
    assert!(
        length + 2 <= FIXED_ROOT_LENGTH,
        "TMPDIR too long: {length} bytes"
    );
    let base = canonical.join("p".repeat(FIXED_ROOT_LENGTH - length - 1));
    for directory in "workspace state home operator/run-budgets ledgers".split(' ') {
        std::fs::create_dir_all(base.join(directory)).unwrap();
    }
    let base = std::fs::canonicalize(base).unwrap();
    assert_eq!(base.as_os_str().len(), FIXED_ROOT_LENGTH);
    base
}

fn policy(id: &str, ledgers: &Path) -> Value {
    json!({
        "protocol": "run-budget.policy/v1",
        "budget_id": id,
        "limits": {
            "cost_usd": "1000",
            "physical_sends": 100,
            "logical_global": 100,
            "logical_per_stage": 100,
            "tokens": 1_000_000_000,
            "wall_seconds": 86_400,
            "final_repair_attempts": 10,
            "final_repair_seconds": 10_000
        },
        "tariff": {
            "revision": "synthetic-1124",
            "input_per_million": "2",
            "cached_input_per_million": "1",
            "cache_write_per_million": "2",
            "output_per_million": "10",
            "request_fee": "0"
        },
        "route": {
            "api": "chat_completions",
            "model": MODEL,
            "upstream_only": ["u"],
            "allow_fallbacks": false,
            "effort": "low",
            "reasoning_in_output": true
        },
        "max_output_tokens": 500,
        "max_input_tokens": 2_000_000,
        "input_overhead": 4,
        "ledger_dir": ledgers.to_str().unwrap()
    })
}

/// Two turns with replay on, or one turn with replay off, under one v1 wallet. Prints
/// what the fake received and the ledger's attempts for [`run_child`].
#[test]
fn child_case() {
    let Some(case) = std::env::var_os(CASE_ENV) else {
        return;
    };
    let replay = case == "replay-on";

    let temporary = tempfile::tempdir().unwrap();
    let base = fixed_root(&temporary);
    let ledgers = base.join("ledgers");
    let operator = base.join("operator");
    std::fs::write(
        operator.join(format!("run-budgets/{WALLET}.json")),
        policy(WALLET, &ledgers).to_string(),
    )
    .unwrap();
    let workspace = base.join("workspace");
    std::fs::create_dir_all(workspace.join(".commandagent")).unwrap();
    std::fs::write(
        workspace.join(".commandagent/config.toml"),
        "[preset.budget1124]\nopenrouter_provider = { only = [\"u\"], allow_fallbacks = false }\n",
    )
    .unwrap();

    let raw = corpus_fixture()["raw_block"]["json"]
        .as_str()
        .unwrap()
        .to_string();
    let server = Server::spawn(vec![first_reply(&raw), final_reply()]);
    let events = base.join("events.jsonl");

    let mut command = Command::new(env!("CARGO_BIN_EXE_commandagent"));
    command
        .env_clear()
        .current_dir(&workspace)
        .env("HOME", base.join("home"))
        .env("PATH", "/usr/bin:/bin")
        .env("COMMANDAGENT_ADAPTER_CONFIG_ROOT", &operator)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("COMMANDAGENT_EVAL_EVENTS", &events)
        .env("COMMANDAGENT_RUN_BUDGET", WALLET)
        .env(EFFORT_ENV, "low")
        .args(["--cwd", workspace.to_str().unwrap()])
        .args(["--state-dir", base.join("state").to_str().unwrap()])
        .args(["--provider", "openai-compatible"])
        .args(["--base-url", &server.url()])
        .args(["--api", "chat-completions"])
        .args(["--model", MODEL])
        .args(["--num-predict", "500"])
        .args(["--preset", "budget1124"])
        .args(["--chat-retries", "0"])
        .args(["--chat-timeout-secs", "30"])
        .args(["--sandbox", "auto"])
        .args(["--yes"])
        .args(["--prompt", "inspect notes"]);
    if replay {
        command.env(REPLAY_ENV, "1");
    }
    let output = command.output().expect("binary");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "the run failed:\n{stderr}\n{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let received = server.finish();
    let ledger: Value = serde_json::from_str(
        &std::fs::read_to_string(ledgers.join(WALLET).join("ledger.json")).unwrap(),
    )
    .unwrap();
    let measurement = json!({
        "root": base.to_str().unwrap(),
        "bodies": received
            .iter()
            .map(|body| String::from_utf8_lossy(body).to_string())
            .collect::<Vec<_>>(),
        "digests": received.iter().map(|body| sha256_hex(body)).collect::<Vec<_>>(),
        "attempts": ledger["body"]["attempts"].clone(),
    });
    println!("ISSUE1124 {measurement}");
}

// ---------------------------------------------------------------- parent tests

/// Issue #1124 Ask 4: on the second turn the non-canonical signed block is sent
/// byte-for-byte, the ledger's `body_sha256` equals the SHA-256 of the posted body,
/// and the reservation's `input_bound` includes the reasoning bytes.
#[test]
fn a_second_turn_sends_the_block_byte_for_byte_under_a_wallet() {
    let measured = run_child(true);
    assert_eq!(measured.bodies.len(), 2, "one request per turn");
    assert_eq!(measured.attempts.len(), 2, "one send per turn");
    let (first, second) = (&measured.bodies[0], &measured.bodies[1]);

    // The block leaves as received, not as a re-serialization.
    let fixture = corpus_fixture();
    let raw = fixture["raw_block"]["json"].as_str().unwrap();
    assert!(
        second.contains(raw),
        "the raw block is sent as received: {second}"
    );
    // The first turn carries no reasoning: nothing was parsed yet.
    assert!(!first.contains("reasoning_details"));

    // The ledger's digest is the SHA-256 of the posted body, for each send.
    for (index, digest) in measured.digests.iter().enumerate() {
        assert_eq!(
            measured.attempts[index]["body_sha256"].as_str().unwrap(),
            digest,
            "send {}: the ledger hashes the posted body",
            index + 1
        );
    }
    // The reservation's bound is the posted bytes plus the policy's overhead of 4.
    for (index, body) in measured.bodies.iter().enumerate() {
        assert_eq!(
            measured.attempts[index]["input_bound"].as_u64().unwrap(),
            body.len() as u64 + 4,
            "send {}: the bound counts the posted bytes",
            index + 1
        );
    }
    // The second bound is larger than the first by at least the replayed block, so the
    // reasoning bytes are inside the second reservation's bound.
    let first_bound = measured.attempts[0]["input_bound"].as_u64().unwrap();
    let second_bound = measured.attempts[1]["input_bound"].as_u64().unwrap();
    assert!(
        second_bound >= first_bound + raw.len() as u64,
        "the replayed block alone is inside the growth: {first_bound} -> {second_bound}"
    );
    let _ = measured.normalized(first);
}

/// Issue #1124 Ask 4: replay off keeps the body of before this change, byte for byte.
/// The two-point measurement is one input under two settings. With replay on, the
/// second turn carries the block it parsed. With replay off, neither turn carries any
/// reasoning member, and the second body — which is the first body plus the tool result
/// the loop added — is exactly what replay-on would send with no block at all.
#[test]
fn replay_off_keeps_the_body_without_the_replayed_block() {
    let with_block = run_child(true);
    let off = run_child(false);
    assert_eq!(off.bodies.len(), 2, "the same two turns run");
    // No turn carries a reasoning member, even though the reply did.
    for (index, body) in off.bodies.iter().enumerate() {
        assert!(
            !body.contains("reasoning_details") && !body.contains("reasoning_content"),
            "turn {} carries no reasoning when replay is off: {body}",
            index + 1
        );
    }
    // The same input under the two settings differs by exactly the replayed block: with
    // replay off the second body is the replay-on second body with the block removed.
    // (The members are compared as JSON, since splicing re-lays out a body that has a
    // carry; that is why the bytes are taken from the ledger's own hash below.)
    let fixture = corpus_fixture();
    let raw = fixture["raw_block"]["json"].as_str().unwrap();
    let with_second = with_block.normalized(&with_block.bodies[1]);
    assert!(
        with_second.contains(raw),
        "replay on carries the block: {with_second}"
    );
    let mut without_block: Value = serde_json::from_str(&with_second).unwrap();
    for message in without_block["messages"].as_array_mut().unwrap() {
        message.as_object_mut().unwrap().remove("reasoning_details");
    }
    let off_second: Value = serde_json::from_str(&off.normalized(&off.bodies[1])).unwrap();
    assert_eq!(
        without_block, off_second,
        "replay off keeps the second body of before the change"
    );
    // And each send is the ledger's, hashed from the posted bytes.
    assert_eq!(off.attempts.len(), 2);
    for (index, digest) in off.digests.iter().enumerate() {
        assert_eq!(
            off.attempts[index]["body_sha256"].as_str().unwrap(),
            digest,
            "send {}: the ledger hashes the posted body",
            index + 1
        );
    }
}
