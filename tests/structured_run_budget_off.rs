//! Issue #976 (G5), acceptance 6: with no wallet selected, a v1 (Chat Completions) run of the
//! binary was recorded, byte for byte after the normalization of #1006, as the same record before
//! and after each #976 merge. This file holds the recorder and the checks that need no binary run;
//! `tests/corpus/apps/structured-run-budget/README.md` says why no live run is compared.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

const CORPUS: &str = "tests/corpus/apps/structured-run-budget";
const OFF_GOLDEN: &str = include_str!("corpus/apps/structured-run-budget/fixtures/off-golden.json");
const OFF_GOLDEN_V010: &str =
    include_str!("corpus/apps/structured-run-budget/fixtures/off-golden-v0.1.0.json");
const FIXED_ROOT_LENGTH: usize = 128;
/// The items of `responses-run-budget/fixtures/off-golden.json` (#1006), word for word.
const NORMALIZED: [&str; 8] = [
    "the run's temporary root, wherever it appears in a string -> <ROOT>",
    "the fake's loopback address http://127.0.0.1:<port> and 127.0.0.1:<port> -> <LOOPBACK>",
    "a non-negative integer, at any depth of an event, under one of TIMING_KEYS -> 0; any other type is kept",
    "a string under build_commit or build_timestamp, a boolean under build_dirty -> \"<BUILD>\"; any other type is kept",
    "in the workspace lock file, the values of pid and run_id -> \"<PID>\", \"<RUN>\"",
    "in a bash_sandbox_status event, a backend that is one of SANDBOX_BACKENDS -> \"<SANDBOX_BACKEND>\"; any other value or type is kept",
    "not normalized: the run's root is exactly FIXED_ROOT_LENGTH bytes on every host, so the prompt-size estimates are compared as they are",
    "nothing else: every other byte of a request, an event line, a file, and the outcome is compared",
];
const TIMING_KEYS: &str = "duration_ms occurred_at_epoch_ms executor_ms provider_ms total_ms \
                           time_profile_provider_ms time_profile_total_ms";
const SANDBOX_BACKENDS: &str = "seatbelt landlock none";

/// Issue #1104: the two provider-reported finish reasons. They are a `provider_turn_duration`
/// line's own: removed from that line alone, and only after their value was checked.
const PROVIDER_FINISH_REASON_FIELDS: [&str; 2] =
    ["provider_finish_reason", "provider_native_finish_reason"];

/// Issue #1104: the first way a turn's two #1104 values are not what its fake reported, or `None`
/// when they are. A reported finish reason is a JSON **string** with that exact value; an
/// unreported one is **absent** (not `null`, not a number, not another type).
/// `provider_native_finish_reason` is unreported here because no fake sends one. Pure, so a test
/// can pin each failure.
fn provider_finish_reason_problem(expected: Option<&str>, value: &Value) -> Option<String> {
    match expected {
        Some(reason) => {
            if value.get("provider_finish_reason") != Some(&json!(reason)) {
                return Some(format!(
                    "a reported finish reason must be the string {reason:?}: {value}"
                ));
            }
        }
        None => {
            if value.get("provider_finish_reason").is_some() {
                return Some(format!(
                    "an unreported finish reason must leave the field absent, never null or another type: {value}"
                ));
            }
        }
    }
    if value.get("provider_native_finish_reason").is_some() {
        return Some(format!("a fake sent no native finish reason: {value}"));
    }
    None
}

fn named(list: &str, name: &str) -> bool {
    list.split_whitespace().any(|item| item == name)
}

/// A fake provider on 127.0.0.1: each request gets the next reply, the last one repeats. It
/// blocks on `accept`; the thread ends on a connection that sends no request line, which is the
/// one `finish` makes after the child has exited.
struct Script {
    url: String,
    thread: std::thread::JoinHandle<Vec<(String, String)>>,
}

impl Script {
    fn spawn(mut replies: Replies) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let thread = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for mut stream in listener.incoming().map(Result::unwrap) {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut line, mut length) = (String::new(), 0);
                reader.read_line(&mut line).unwrap();
                if line.is_empty() {
                    return seen;
                }
                let mut header = String::new();
                while reader.read_line(&mut header).unwrap() > 2 {
                    if let Some((name, value)) = header.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        length = value.trim().parse().unwrap();
                    }
                    header.clear();
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let line = line.trim_end().to_string();
                seen.push((line, String::from_utf8_lossy(&body).to_string()));
                let (status, body) = match replies.len() {
                    1 => replies[0].clone(),
                    _ => replies.remove(0),
                };
                let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
            seen
        });
        Self { url, thread }
    }

    fn finish(self) -> Vec<(String, String)> {
        drop(TcpStream::connect(self.url.trim_start_matches("http://")));
        self.thread.join().unwrap()
    }
}

/// A root of exactly FIXED_ROOT_LENGTH bytes after canonicalization (`World::fixed_length` of
/// #1006), so the prompt-size estimates that count the raw path are equal on every host.
fn fixed_root(temporary: &tempfile::TempDir) -> std::path::PathBuf {
    let canonical = std::fs::canonicalize(temporary.path()).unwrap();
    let length = canonical.as_os_str().len();
    assert!(length + 2 <= FIXED_ROOT_LENGTH, "TMPDIR too long");
    let base = canonical.join("p".repeat(FIXED_ROOT_LENGTH - length - 1));
    for directory in "workspace state home operator/run-budgets ledgers".split(' ') {
        std::fs::create_dir_all(base.join(directory)).unwrap();
    }
    let base = std::fs::canonicalize(base).unwrap();
    assert_eq!(base.as_os_str().len(), FIXED_ROOT_LENGTH);
    base
}

fn chat_reply(id: &str, message: Value, finish: &str) -> (u16, String) {
    let usage = json!({"prompt_tokens": 50, "completion_tokens": 5, "total_tokens": 55,
                       "prompt_tokens_details": {"cached_tokens": 10}});
    let choice = json!({"index": 0, "message": message, "finish_reason": finish});
    let reply = json!({"id": id, "object": "chat.completion", "model": "m-1-snapshot",
                       "choices": [choice], "usage": usage});
    (200, reply.to_string())
}

type Replies = Vec<(u16, String)>;

fn tool_call(prefix: &str) -> Replies {
    let arguments = "{\"path\":\"notes.txt\",\"content\":\"synthetic notes\\n\"}";
    let call = json!({"id": format!("call_{prefix}1"), "type": "function",
                      "function": {"name": "Write", "arguments": arguments}});
    let message = json!({"role": "assistant", "content": null, "tool_calls": [call]});
    let done = json!({"role": "assistant", "content": "done"});
    let first = chat_reply(&format!("{prefix}1"), message, "tool_calls");
    vec![first, chat_reply(&format!("{prefix}2"), done, "stop")]
}

/// (id, provider, replies, chat retries). Issue #1062 returns `compatible-chat-ordinary-reply`
/// and `compatible-chat-client-error`: every stop now writes its `time_profile` line, so the
/// presence of that line no longer depends on the clock.
#[rustfmt::skip]
fn paths() -> [(&'static str, &'static str, Replies, &'static str); 5] {
    let done = json!({"role": "assistant", "content": "done"});
    let retry = vec![(500, "{}".to_string()), chat_reply("c-x1", done.clone(), "stop")];
    let ordinary = vec![chat_reply("c-o1", done, "stop")];
    let client_error = vec![(400, "{}".to_string())];
    [
        ("compatible-chat-tool-call", "openai-compatible", tool_call("c-t"), "0"),
        ("compatible-chat-retry", "openai-compatible", retry, "1"),
        ("lm-studio-chat-tool-call", "lm-studio", tool_call("l-t"), "0"),
        ("compatible-chat-ordinary-reply", "openai-compatible", ordinary, "0"),
        ("compatible-chat-client-error", "openai-compatible", client_error, "0"),
    ]
}

fn files_under(root: &Path) -> BTreeMap<String, String> {
    let walk = ignore::WalkBuilder::new(root)
        .standard_filters(false)
        .build();
    let files = walk
        .map(Result::unwrap)
        .filter(|entry| entry.path().is_file());
    let file = |path: &Path| String::from_utf8_lossy(&std::fs::read(path).unwrap()).to_string();
    let name = |path: &Path| path.strip_prefix(root).unwrap().display().to_string();
    files
        .map(|entry| (name(entry.path()), file(entry.path())))
        .collect()
}

/// The normalization; `on` false keeps every byte (the raw evidence of each item).
struct Normalize<'a> {
    on: bool,
    root: &'a str,
    loopback: &'a str,
}

impl Normalize<'_> {
    fn text(&self, text: &str) -> String {
        if !self.on {
            return text.to_string();
        }
        let host = self.loopback.trim_start_matches("http://");
        let text = text.replace(self.root, "<ROOT>");
        text.replace(self.loopback, "<LOOPBACK>")
            .replace(host, "<LOOPBACK>")
    }

    fn value(value: &mut Value) {
        match value {
            Value::Object(map) => {
                for (key, item) in map.iter_mut() {
                    let build = match key.as_str() {
                        "build_dirty" => item.is_boolean(),
                        "build_commit" | "build_timestamp" => item.is_string(),
                        _ => false,
                    };
                    if named(TIMING_KEYS, key) && item.is_u64() {
                        *item = json!(0);
                    } else if build {
                        *item = json!("<BUILD>");
                    } else {
                        Self::value(item);
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(Self::value),
            _ => {}
        }
    }

    fn event(&self, line: &str) -> String {
        self.event_inner(line, None)
    }

    /// Issue #1104: a `provider_turn_duration` line. Asserts, before any name is removed, that it
    /// carries exactly the finish reason its fake reported (or the field is absent when none was
    /// reported, and `provider_native_finish_reason` is always absent because no fake sends one);
    /// then, when the record is normalized, removes those two names by their exact names so the
    /// rest of the line still compares byte for byte with the v0.1.0 record.
    fn turn_event(&self, line: &str, expected: Option<&'static str>) -> String {
        self.event_inner(line, Some(expected))
    }

    fn event_inner(&self, line: &str, turn: Option<Option<&'static str>>) -> String {
        let Ok(mut value) = serde_json::from_str::<Value>(line) else {
            return format!("<NOT JSON> {}", self.text(line));
        };
        match turn {
            Some(expected) => {
                if let Some(problem) = provider_finish_reason_problem(expected, &value) {
                    panic!("{problem}");
                }
            }
            // Not a scripted turn: this line must not carry either #1104 name at all.
            None => {
                for key in PROVIDER_FINISH_REASON_FIELDS {
                    assert!(
                        value.get(key).is_none(),
                        "{key} is a turn-only field, but this line carries it: {line}"
                    );
                }
            }
        }
        if self.on {
            Self::value(&mut value);
            let sandbox = value["event"] == "bash_sandbox_status";
            if let Some(backend) = value.get_mut("backend").filter(|_| sandbox)
                && backend
                    .as_str()
                    .is_some_and(|name| named(SANDBOX_BACKENDS, name))
            {
                *backend = json!("<SANDBOX_BACKEND>");
            }
            if turn.is_some() {
                let object = value.as_object_mut().unwrap();
                for key in PROVIDER_FINISH_REASON_FIELDS {
                    object.remove(key);
                }
            }
        }
        self.text(&value.to_string())
    }

    fn file(&self, name: &str, content: String) -> String {
        let lock = self.on && name == ".commandagent/lock";
        let mut value = serde_json::from_str::<Value>(&content).ok();
        let value = value
            .as_mut()
            .filter(|value| lock && value.get("pid").is_some());
        let Some(value) = value else {
            return self.text(&content);
        };
        value["pid"] = json!("<PID>");
        value["run_id"] = json!("<RUN>");
        self.text(&value.to_string())
    }
}

/// Issue #1104: each path's `provider_turn_duration` lines in order, as the finish reason its
/// fake reported. `None` is a turn whose reply reported none: the client-error path's 400 body
/// never parses, so the provider reported nothing and the synthesized reason stays `error`. No
/// fake sends a `native_finish_reason`, so that field is absent on every turn here.
fn expected_turn_finish_reasons(id: &str) -> &'static [Option<&'static str>] {
    match id {
        "compatible-chat-tool-call" | "lm-studio-chat-tool-call" => {
            &[Some("tool_calls"), Some("stop")]
        }
        "compatible-chat-retry" | "compatible-chat-ordinary-reply" => &[Some("stop")],
        "compatible-chat-client-error" => &[None],
        other => panic!("no expected finish reasons for {other}"),
    }
}

/// One path through `main` with no wallet variable, key or proxy: its environment is HOME, PATH,
/// the operator root and the event file. `output` waits for the child.
fn record(id: &str, provider: &str, replies: Replies, retries: &str, on: bool) -> Value {
    let temporary = tempfile::tempdir().unwrap();
    let base = fixed_root(&temporary);
    let script = Script::spawn(replies);
    let endpoint = match provider {
        "lm-studio" => "--lm-studio-host",
        _ => "--base-url",
    };
    let root = base.to_str().unwrap();
    let arguments = format!(
        "--provider {provider} {endpoint} {}/v1 --api chat-completions --model m-1 \
         --chat-retries {retries} --yes",
        script.url
    );
    let output = Command::new(env!("CARGO_BIN_EXE_commandagent"))
        .env_clear()
        .env("HOME", base.join("home"))
        .env("PATH", "/usr/bin:/bin")
        .env("COMMANDAGENT_ADAPTER_CONFIG_ROOT", base.join("operator"))
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("COMMANDAGENT_EVAL_EVENTS", base.join("events.jsonl"))
        .args([
            "--cwd",
            &format!("{root}/workspace"),
            "--state-dir",
            &format!("{root}/state"),
        ])
        .args(arguments.split(' '))
        .args(["--prompt", "say hi"])
        .current_dir(base.join("workspace"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let error = stderr.lines().rfind(|line| line.starts_with("error"));
    let loopback = script.url.clone();
    let n = Normalize {
        on,
        root,
        loopback: &loopback,
    };
    let requests: Vec<Value> = (script.finish().into_iter())
        .map(|(line, body)| json!({"line": line, "body": n.text(&body)}))
        .collect();
    let events = std::fs::read_to_string(base.join("events.jsonl")).unwrap_or_default();
    let expected_turns = expected_turn_finish_reasons(id);
    let mut turn = 0;
    let events: Vec<String> = events
        .lines()
        .map(|line| {
            let is_turn = serde_json::from_str::<Value>(line)
                .is_ok_and(|value| value["event"] == "provider_turn_duration");
            if !is_turn {
                return n.event(line);
            }
            let expected = expected_turns
                .get(turn)
                .copied()
                .unwrap_or_else(|| panic!("{id}: an unscripted provider turn"));
            turn += 1;
            n.turn_event(line, expected)
        })
        .collect();
    assert_eq!(
        turn,
        expected_turns.len(),
        "{id}: the turns this run recorded differ from its fakes"
    );
    let artifacts: BTreeMap<String, String> = (files_under(&base.join("workspace")).into_iter())
        .map(|(name, content)| (name.clone(), n.file(&name, content)))
        .collect();
    json!({
        "id": id, "requests": requests, "events": events, "artifacts": artifacts,
        "outcome": {"code": output.status.code(), "error": n.text(error.unwrap_or(""))},
        "ledger_files": files_under(&base.join("ledgers")).len()
    })
}

/// Every path once, as the bytes of the v0.1.0 record. Issue #1062 records all five paths: the
/// `time_profile` line no longer depends on the clock.
fn record_all(on: bool) -> String {
    let paths =
        paths().map(|(id, provider, replies, retries)| record(id, provider, replies, retries, on));
    let record = json!({"issue": "#1062", "kind": "structured-run-budget-off",
                        "normalization": NORMALIZED, "paths": paths});
    serde_json::to_string_pretty(&record).unwrap() + "\n"
}

/// The recorder (see the corpus README): `STRUCTURED_RUN_BUDGET_OFF_OUT=<file>` runs the binary
/// on every path and writes the record there, raw when `STRUCTURED_RUN_BUDGET_OFF_RAW` is set.
#[test]
fn records_the_off_golden() {
    if let Some(out) = std::env::var_os("STRUCTURED_RUN_BUDGET_OFF_OUT") {
        let raw = std::env::var_os("STRUCTURED_RUN_BUDGET_OFF_RAW").is_some();
        std::fs::write(out, record_all(!raw)).unwrap();
    }
}

fn sha256(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Issue #1104 reviewer blocker 2: the turn check tells "the field is absent" apart from `null`
/// and from another type, for a reported turn and for an unreported one. Pinned on the pure
/// check, so it cannot pass merely because the frozen record also lacks the name.
#[test]
fn a_provider_finish_reason_is_a_string_or_absent_never_null_or_another_type() {
    // Reported: exactly the string.
    let reported = |value: Value| {
        let mut event = json!({"event": "provider_turn_duration"});
        event["provider_finish_reason"] = value;
        provider_finish_reason_problem(Some("stop"), &event)
    };
    assert!(reported(json!("stop")).is_none());
    for wrong in [
        json!(null),
        json!(7),
        json!(true),
        json!(["stop"]),
        json!({"r": "stop"}),
    ] {
        assert!(reported(wrong.clone()).is_some(), "reported {wrong}");
    }
    assert!(
        provider_finish_reason_problem(Some("stop"), &json!({"event": "provider_turn_duration"}))
            .is_some(),
        "a reported turn must carry the string"
    );
    // Unreported: absent, and only absent.
    let unreported = |value: Option<Value>| {
        let mut event = json!({"event": "provider_turn_duration"});
        if let Some(value) = value {
            event["provider_finish_reason"] = value;
        }
        provider_finish_reason_problem(None, &event)
    };
    assert!(unreported(None).is_none());
    for wrong in [json!(null), json!(7), json!("stop"), json!(true)] {
        assert!(
            unreported(Some(wrong.clone())).is_some(),
            "unreported {wrong}"
        );
    }
    // The native name is never reported here.
    let native = json!({"event": "provider_turn_duration", "provider_native_finish_reason": null});
    assert!(provider_finish_reason_problem(None, &native).is_some());
}

/// The committed golden is the record whose digest the recording of each build gave, and the
/// fixtures are the ones the manifest names; one changed byte does not keep a digest.
#[test]
fn ac6_the_committed_golden_has_the_digest_every_build_recorded() {
    let root = format!("{}/{CORPUS}", env!("CARGO_MANIFEST_DIR"));
    let read = |name: &str| std::fs::read(format!("{root}/{name}")).unwrap();
    let manifest: Value = serde_json::from_slice(&read("source-manifest.json")).unwrap();
    for name in ["cases.json", "off-golden.json"] {
        let digest = sha256(&read(&format!("fixtures/{name}")));
        assert_eq!(manifest["fixture_sha256"][name], digest, "{name}");
    }
    let recorded = manifest["normalized_sha256"].as_object().unwrap();
    assert_eq!(recorded.len(), 5);
    for (build, digest) in recorded {
        assert_eq!(digest, &sha256(OFF_GOLDEN.as_bytes()), "{build}");
    }
    let mut changed = OFF_GOLDEN.as_bytes().to_vec();
    changed[OFF_GOLDEN.len() / 2] ^= 1;
    assert_ne!(
        recorded["d2afc7bb"],
        sha256(&changed),
        "one changed byte kept the digest"
    );
}

/// Issue #1062: the v0.1.0 record and its cases table are the fixtures the v0.1.0 manifest names,
/// and every repeat of the recording gave the record's digest.
#[test]
fn ac6_the_v010_fixtures_have_the_digests_of_their_manifest() {
    let root = format!("{}/{CORPUS}", env!("CARGO_MANIFEST_DIR"));
    let read = |name: &str| std::fs::read(format!("{root}/{name}")).unwrap();
    let manifest: Value = serde_json::from_slice(&read("source-manifest-v0.1.0.json")).unwrap();
    for name in ["cases-v0.1.0.json", "off-golden-v0.1.0.json"] {
        let digest = sha256(&read(&format!("fixtures/{name}")));
        assert_eq!(manifest["fixture_sha256"][name], digest, "{name}");
    }
    let recorded = manifest["normalized_sha256"].as_object().unwrap();
    assert!(!recorded.is_empty());
    for (label, digest) in recorded {
        assert_eq!(digest, &sha256(OFF_GOLDEN_V010.as_bytes()), "{label}");
    }
    assert_eq!(manifest["repeats"]["differing"], 0);
}

/// Issue #1062: every stop writes its `time_profile` line, so a live off run of all five paths is
/// the v0.1.0 record byte for byte. This is the live comparison #976 had to leave out.
#[test]
fn ac6_a_current_off_run_is_the_v010_record_byte_for_byte() {
    assert_eq!(
        record_all(true),
        OFF_GOLDEN_V010,
        "a current off run differs from off-golden-v0.1.0.json"
    );
}

/// Each `path::name` of cases.json whose file has no `fn <name>(`.
fn missing_tests(cases: &Value) -> Vec<&str> {
    let tests = cases["cases"].as_array().unwrap().iter();
    let tests = tests.flat_map(|case| case["tests"].as_array().unwrap().iter());
    let tests = tests.map(|test| test.as_str().unwrap());
    tests
        .filter(|test| {
            let (file, name) = test.rsplit_once("::").unwrap();
            let file = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(file));
            !file.unwrap_or_default().contains(&format!("fn {name}("))
        })
        .collect()
}

fn assert_cases_table(file: &str) {
    let path = format!("{}/{CORPUS}/fixtures/{file}", env!("CARGO_MANIFEST_DIR"));
    let mut cases: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let criteria: Vec<&str> = (cases["cases"].as_array().unwrap().iter())
        .inspect(|case| assert!(!case["tests"].as_array().unwrap().is_empty(), "{case}"))
        .map(|case| case["criterion"].as_str().unwrap())
        .collect();
    assert_eq!(
        criteria,
        ["AC1", "AC2", "AC3", "AC4", "AC5", "AC6"],
        "{file}"
    );
    assert_eq!(missing_tests(&cases), Vec::<&str>::new(), "{file}");
    let made_up = "tests/structured_run_budget_off.rs::no_such_test";
    cases["cases"][0]["tests"][0] = json!(made_up);
    assert_eq!(missing_tests(&cases), [made_up], "{file}");
}

#[test]
fn every_test_cases_json_names_exists_and_a_made_up_one_is_caught() {
    for file in ["cases.json", "cases-v0.1.0.json"] {
        assert_cases_table(file);
    }
}
