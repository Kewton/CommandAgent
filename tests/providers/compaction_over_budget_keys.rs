//! Issue #1106: the three number keys of `compaction_over_budget` are the root schema of that
//! event only. A registered value equal to a key name never renames the key in that event's
//! eval-events JSONL, while the same value is still masked in every other event and is refused
//! by the strict scrub (and projected by the lenient one) in a non-event document.
//!
//! The GUI's `public_projection` functions are `pub(super)` inside the `gui_server` binary, so an
//! integration test cannot call them. These tests drive the exact functions those projections
//! call: `SecretCatalog::scrub_value` (strict) and `SecretCatalog::scrub_value_lenient`.

use std::path::{Path, PathBuf};

use clap::Parser as _;
use commandagent::cli::Cli;
use commandagent::config::Config;
use commandagent::eval_events::emit;
use commandagent::minimal_loop::compact::OVER_BUDGET_EVENT;
use commandagent::sensitive_data::{
    RedactionContext, SecretCatalog, current, registered_for, set_current,
};
use serde_json::{Map, Value, json};

const KEYS: [&str; 3] = ["remaining_chars", "budget_chars", "context_budget"];

/// The child-process mode for the config-expansion test. The parent passes the workspace and
/// the model value through `Command::env`, so no test process changes its own environment
/// outside the guarded child (the isolation guardrail requires a child).
const CONFIG_CHILD_WORKSPACE: &str = "COMMANDAGENT_ISSUE1106_CONFIG_WORKSPACE";
const CONFIG_MODEL_ENV: &str = "COMMANDAGENT_TEST_ISSUE1106_MODEL";
const CONFIG_CHILD_TEST: &str = "compaction_over_budget_keys::config_expansion_child";
const CONFIG_CHILD_OK: &str = "ISSUE1106_CONFIG_CHILD_OK";

/// Install `catalog` as this thread's scope and return the one it replaced, so the test restores
/// only its own thread-local state and never touches the process-wide registry.
fn scope(catalog: SecretCatalog) -> Option<RedactionContext> {
    let previous = current();
    set_current(Some(RedactionContext::from_catalog(catalog)));
    previous
}

fn last_event(path: &Path) -> Value {
    serde_json::from_str(
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .last()
            .expect("an event line"),
    )
    .unwrap()
}

fn over_budget_event() -> Value {
    json!({
        "event": OVER_BUDGET_EVENT,
        "remaining_chars": 5_000,
        "budget_chars": 4_000,
        "context_budget": 1_000,
    })
}

fn object_with_key(key: &str) -> Map<String, Value> {
    let mut object = Map::new();
    object.insert(key.to_string(), json!(17));
    object.insert("note".to_string(), json!(key));
    object
}

/// A caller-supplied document that claims to be the over-budget event.
fn user_claim(key: &str) -> Value {
    let mut object = object_with_key(key);
    object.insert("event".to_string(), json!(OVER_BUDGET_EVENT));
    Value::Object(object)
}

/// The key test: a config value equal to each key name is registered through the config path,
/// and the over-budget event still carries all three number keys. This fails on the #1096 merge
/// commit, where the scrub renames each key to the marker.
#[test]
fn the_number_keys_survive_a_config_value_equal_to_each_key() {
    for key in KEYS {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut catalog = SecretCatalog::new();
        catalog
            .register_plain(key)
            .expect("a config value is not reserved");
        assert!(catalog.contains(key), "{key} was not registered");

        let previous = scope(catalog);
        emit(Some(&events), over_budget_event());
        set_current(previous);

        let line = last_event(&events);
        assert_eq!(line["event"], OVER_BUDGET_EVENT, "{key}");
        assert_eq!(line["remaining_chars"], 5_000, "{key}: {line}");
        assert_eq!(line["budget_chars"], 4_000, "{key}: {line}");
        assert_eq!(line["context_budget"], 1_000, "{key}: {line}");
        assert!(
            line.get("<redacted>").is_none(),
            "{key} renamed a key: {line}"
        );
    }
}

/// The masking test: the same config value is still masked in every other event's string fields,
/// exactly as before #1096. This passes on the #1096 merge commit and after this fix.
#[test]
fn a_config_value_equal_to_a_key_is_masked_in_another_event() {
    for key in KEYS {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut catalog = SecretCatalog::new();
        catalog.register_plain(key).unwrap();
        assert!(catalog.contains(key), "{key} was not registered");

        let previous = scope(catalog);
        emit(
            Some(&events),
            json!({
                "event": "provider_request",
                "provider": "lm-studio",
                "model": key,
                "note": format!("model {key}"),
                "models": [key],
            }),
        );
        set_current(previous);

        let line = last_event(&events);
        assert_eq!(line["event"], "provider_request", "{key}");
        assert_eq!(line["model"], "<redacted>", "{key}: {line}");
        assert_eq!(line["note"], "model <redacted>", "{key}: {line}");
        assert_eq!(line["models"][0], "<redacted>", "{key}: {line}");
    }
}

/// A credential equal to a key name is registered (a schema key is not a reserved identifier)
/// and is masked wherever a value carries it; only the event's own field name remains.
#[test]
fn a_credential_equal_to_a_key_is_masked_wherever_a_value_carries_it() {
    for key in KEYS {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut credential = SecretCatalog::new();
        credential
            .register_credential("COMPAT_API_KEY", key)
            .expect("a schema key is not a reserved identifier");
        assert!(credential.contains(key), "{key} was not registered");

        let previous = scope(credential);
        emit(
            Some(&events),
            json!({"event": "provider_request", "model": key}),
        );
        emit(Some(&events), over_budget_event());
        set_current(previous);

        let text = std::fs::read_to_string(&events).unwrap();
        let mut lines = text
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("a JSON event line"));
        let first = lines.next().unwrap();
        let second = lines.next().unwrap();
        assert_eq!(first["model"], "<redacted>", "{key}: {first}");
        assert_eq!(second["remaining_chars"], 5_000, "{key}: {second}");
        assert_eq!(second["budget_chars"], 4_000, "{key}: {second}");
        assert_eq!(second["context_budget"], 1_000, "{key}: {second}");
    }
}

/// A credential equal to a key name in a non-event document (the GUI evidence JSON) is still a
/// dynamic key: the strict scrub refuses it and the lenient scrub masks the key. This fails on
/// f98022f0, where the three names were global schema keys and the key stayed in plain text.
#[test]
fn a_non_event_document_refuses_and_masks_a_credential_key() {
    for key in KEYS {
        let mut catalog = SecretCatalog::new();
        catalog.register_credential("COMPAT_API_KEY", key).unwrap();

        let mut strict = Value::Object(object_with_key(key));
        let error = catalog
            .scrub_value(&mut strict)
            .expect_err("a non-event dynamic key is refused");
        assert!(
            !error.to_string().contains(key),
            "the refusal names the value: {error}"
        );

        let mut lenient = Value::Object(object_with_key(key));
        catalog.scrub_value_lenient(&mut lenient);
        assert!(lenient.get(key).is_none(), "{key} stayed: {lenient}");
        assert_eq!(lenient["note"], "<redacted>", "{key}: {lenient}");
        assert_eq!(lenient["<redacted>"], 17, "{key}: {lenient}");
    }
}

/// A user-supplied document that writes `"event": "compaction_over_budget"` at its root cannot
/// claim the per-event schema keys: the GUI's evidence path uses the ordinary strict/lenient
/// scrub, so the credential key is refused by strict and masked by lenient. This fails on
/// e0e70cc2, where the root event was honoured by every scrub.
#[test]
fn a_user_document_cannot_claim_the_event_schema_keys() {
    for key in KEYS {
        let mut catalog = SecretCatalog::new();
        catalog.register_credential("COMPAT_API_KEY", key).unwrap();

        let mut strict = user_claim(key);
        let error = catalog
            .scrub_value(&mut strict)
            .expect_err("the user document's key is dynamic");
        assert!(!error.to_string().contains(key), "{error}");

        let mut lenient = user_claim(key);
        catalog.scrub_value_lenient(&mut lenient);
        assert_eq!(lenient["event"], OVER_BUDGET_EVENT, "{key}");
        assert!(lenient.get(key).is_none(), "{key} stayed: {lenient}");
        assert_eq!(lenient["note"], "<redacted>", "{key}: {lenient}");
        assert_eq!(lenient["<redacted>"], 17, "{key}: {lenient}");
    }
}

/// The same key at the root of another event is not that event's schema: the strict scrub
/// refuses it and the lenient scrub masks the key.
#[test]
fn another_event_root_does_not_protect_the_number_keys() {
    for key in KEYS {
        let mut catalog = SecretCatalog::new();
        catalog.register_credential("COMPAT_API_KEY", key).unwrap();

        let mut object = Map::new();
        object.insert("event".to_string(), json!("provider_request"));
        object.insert(key.to_string(), json!(17));
        let mut strict = Value::Object(object.clone());
        assert!(
            catalog.scrub_value(&mut strict).is_err(),
            "{key} in another event"
        );

        let mut lenient = Value::Object(object);
        catalog.scrub_value_lenient(&mut lenient);
        assert_eq!(lenient["event"], "provider_request", "{key}");
        assert!(lenient.get(key).is_none(), "{key} stayed: {lenient}");
        assert_eq!(lenient["<redacted>"], 17, "{key}: {lenient}");
    }
}

/// The per-event protection is only at the event's root object; a nested object keeps the
/// ordinary dynamic-key rule.
#[test]
fn a_nested_key_of_the_over_budget_event_is_not_protected() {
    for key in KEYS {
        let mut catalog = SecretCatalog::new();
        catalog.register_credential("COMPAT_API_KEY", key).unwrap();

        let mut payload = Map::new();
        payload.insert(key.to_string(), json!(17));
        let mut root = Map::new();
        root.insert("event".to_string(), json!(OVER_BUDGET_EVENT));
        root.insert("payload".to_string(), Value::Object(payload));
        let mut strict = Value::Object(root);
        assert!(
            catalog.scrub_value(&mut strict).is_err(),
            "{key} nested under the event"
        );
    }
}

/// A value resolved from the config through a `${ENV}` reference (not a direct `register_plain`
/// call) is masked in another event's string field, while the over-budget event's three keys
/// stay readable. The resolution runs in a child process so the environment reference is passed
/// with `Command::env` rather than by mutating this process.
#[test]
fn a_config_value_resolved_from_the_config_masks_and_the_event_keys_stay_readable() {
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path().join(".commandagent");
    std::fs::create_dir_all(&config_dir).unwrap();
    let preset = format!("[preset.issue1106_key]\nmodel = \"${{{CONFIG_MODEL_ENV}}}\"\n");
    std::fs::write(config_dir.join("config.toml"), preset).unwrap();

    let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "--exact",
            CONFIG_CHILD_TEST,
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CONFIG_CHILD_WORKSPACE, dir.path())
        .env(CONFIG_MODEL_ENV, "remaining_chars")
        .output()
        .expect("child process");
    assert!(
        output.status.success(),
        "child failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains(CONFIG_CHILD_OK),
        "the child did not run the config check:\n{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

/// The child half of the config test. Without the workspace variable it is a no-op, so the
/// ordinary test run skips it.
#[test]
fn config_expansion_child() {
    let Some(workspace) = std::env::var_os(CONFIG_CHILD_WORKSPACE) else {
        return;
    };
    let dir = PathBuf::from(workspace);
    let cwd = dir.to_string_lossy().into_owned();
    let state = dir.join("state").to_string_lossy().into_owned();
    let config = Config::from_cli(Cli::parse_from([
        "commandagent",
        "--cwd",
        &cwd,
        "--state-dir",
        &state,
        "--preset",
        "issue1106_key",
        "--ollama-host",
        "http://127.0.0.1:9",
        "--lm-studio-host",
        "http://127.0.0.1:9",
    ]))
    .expect("the preset resolves the environment reference");
    assert_eq!(
        config.model, "remaining_chars",
        "the config expanded the environment reference"
    );
    let events = config.eval_events_path.clone().expect("an events path");
    let context = registered_for(Some(&events)).expect("the config installed its scope");
    assert!(
        context.contains("remaining_chars"),
        "the config registered the expanded value"
    );

    emit(
        Some(&events),
        json!({"event": "provider_request", "model": "remaining_chars"}),
    );
    emit(Some(&events), over_budget_event());

    let text = std::fs::read_to_string(&events).unwrap();
    let mut lines = text
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("a JSON event line"));
    let request = lines.next().expect("a provider_request line");
    let event = lines.next().expect("a compaction_over_budget line");
    assert_eq!(request["model"], "<redacted>", "{request}");
    assert_eq!(event["remaining_chars"], 5_000, "{event}");
    assert_eq!(event["budget_chars"], 4_000, "{event}");
    assert_eq!(event["context_budget"], 1_000, "{event}");
    println!("{CONFIG_CHILD_OK}");
}
