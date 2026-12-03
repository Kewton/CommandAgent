//! Issue #1128: the six `reasoning_replay_*` field names are the root schema of their own
//! event only. `provider_response` owns the counts of the reply-time record; `provider_request`
//! owns the counts of the send-time record. A registered value equal to one of the names never
//! renames the key in that event's eval-events JSONL, while the same value is still masked in
//! every other event and is refused by the strict scrub (and projected by the lenient one) in a
//! non-event document.
//!
//! The GUI's `public_projection` functions are `pub(super)` inside the `gui_server` binary, so an
//! integration test cannot call them. These tests drive the exact functions those projections
//! call: `SecretCatalog::scrub_value` (strict) and `SecretCatalog::scrub_value_lenient` (lenient,
//! the same call the GUI `run_evidence` path makes).

use std::path::{Path, PathBuf};

use clap::Parser as _;
use commandagent::cli::Cli;
use commandagent::config::Config;
use commandagent::eval_events::emit;
use commandagent::sensitive_data::{
    RedactionContext, SecretCatalog, current, registered_for, set_current,
};
use serde_json::{Map, Value, json};

const RESPONSE_EVENT: &str = "provider_response";
const REQUEST_EVENT: &str = "provider_request";

/// The additive `provider_response` fields of a reply-time reasoning record.
const RESPONSE_KEYS: [&str; 3] = [
    "reasoning_replay_blocks",
    "reasoning_replay_dropped_blocks",
    "reasoning_replay_dropped_types",
];

/// The additive `provider_request` fields of a send-time reasoning record.
const REQUEST_KEYS: [&str; 4] = [
    "reasoning_replay_compacted_blocks",
    "reasoning_replay_send_dropped_blocks",
    "reasoning_replay_send_dropped_types",
    "reasoning_replay_unsaved_blocks",
];

const KEYS: [&str; 7] = [
    "reasoning_replay_blocks",
    "reasoning_replay_dropped_blocks",
    "reasoning_replay_dropped_types",
    "reasoning_replay_compacted_blocks",
    "reasoning_replay_send_dropped_blocks",
    "reasoning_replay_send_dropped_types",
    "reasoning_replay_unsaved_blocks",
];

/// The one event whose root schema owns `key`.
fn owner(key: &str) -> &'static str {
    if RESPONSE_KEYS.contains(&key) {
        RESPONSE_EVENT
    } else {
        assert!(REQUEST_KEYS.contains(&key), "{key}");
        REQUEST_EVENT
    }
}

/// An event that does not own `key`.
fn other(key: &str) -> &'static str {
    if owner(key) == RESPONSE_EVENT {
        REQUEST_EVENT
    } else {
        RESPONSE_EVENT
    }
}

/// The child-process mode for the config-expansion test. The parent passes the workspace and
/// the model value through `Command::env`, so no test process changes its own environment
/// outside the guarded child (the isolation guardrail requires a child).
const CONFIG_CHILD_WORKSPACE: &str = "COMMANDAGENT_ISSUE1128_CONFIG_WORKSPACE";
const CONFIG_MODEL_ENV: &str = "COMMANDAGENT_TEST_ISSUE1128_MODEL";
const CONFIG_CHILD_TEST: &str = "reasoning_replay_field_keys::config_expansion_child";
const CONFIG_CHILD_OK: &str = "ISSUE1128_CONFIG_CHILD_OK";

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

fn object_with_key(key: &str) -> Map<String, Value> {
    let mut object = Map::new();
    object.insert(key.to_string(), json!(17));
    object.insert("note".to_string(), json!(key));
    object
}

/// The owning event's row, with `key` as its root field.
fn owning_event(key: &str) -> Value {
    let mut object = Map::new();
    object.insert("event".to_string(), json!(owner(key)));
    object.insert(key.to_string(), json!(7));
    Value::Object(object)
}

/// A caller-supplied document that claims to be the owning event.
fn user_claim(key: &str) -> Value {
    let mut object = object_with_key(key);
    object.insert("event".to_string(), json!(owner(key)));
    Value::Object(object)
}

/// The event-field test: a config value equal to each field name is registered, and the event
/// that owns the name still carries it. This passes both before and after the fix (before it,
/// the name was in `FIXED_SCHEMA_KEYS` and protected in every root).
#[test]
fn the_field_names_survive_in_their_own_event() {
    for key in KEYS {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut catalog = SecretCatalog::new();
        catalog
            .register_plain(key)
            .expect("a config value is not reserved");
        assert!(catalog.contains(key), "{key} was not registered");

        let previous = scope(catalog);
        emit(Some(&events), owning_event(key));
        set_current(previous);

        let line = last_event(&events);
        assert_eq!(line["event"], owner(key), "{key}");
        assert_eq!(line[key], 7, "{key}: {line}");
        assert!(
            line.get("<redacted>").is_none(),
            "{key} renamed a key: {line}"
        );
    }
}

/// The GUI dynamic-key test: a credential equal to one of the field names in a non-event document
/// (the GUI evidence JSON) is a dynamic key — the strict scrub refuses it and the lenient scrub
/// masks the key. This fails on develop, where the six names are global schema keys and the key
/// stays in plain text.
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

/// A user-supplied document that writes the owning event name at its root cannot claim the
/// per-event schema keys: the GUI's evidence path uses the ordinary strict/lenient scrub, so the
/// credential key is refused by strict and masked by lenient.
#[test]
fn a_user_document_cannot_claim_the_field_names() {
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
        assert_eq!(lenient["event"], owner(key), "{key}");
        assert!(lenient.get(key).is_none(), "{key} stayed: {lenient}");
        assert_eq!(lenient["note"], "<redacted>", "{key}: {lenient}");
        assert_eq!(lenient["<redacted>"], 17, "{key}: {lenient}");
    }
}

/// The same key at the root of another event is not that event's schema: the strict scrub
/// refuses it and the lenient scrub masks the key.
#[test]
fn another_event_root_does_not_protect_the_field_names() {
    for key in KEYS {
        let mut catalog = SecretCatalog::new();
        catalog.register_credential("COMPAT_API_KEY", key).unwrap();

        let mut object = Map::new();
        object.insert("event".to_string(), json!(other(key)));
        object.insert(key.to_string(), json!(17));
        let mut strict = Value::Object(object.clone());
        assert!(
            catalog.scrub_value(&mut strict).is_err(),
            "{key} in another event"
        );

        let mut lenient = Value::Object(object);
        catalog.scrub_value_lenient(&mut lenient);
        assert_eq!(lenient["event"], other(key), "{key}");
        assert!(lenient.get(key).is_none(), "{key} stayed: {lenient}");
        assert_eq!(lenient["<redacted>"], 17, "{key}: {lenient}");
    }
}

/// The per-event protection is only at the event's root object; a nested object keeps the
/// ordinary dynamic-key rule.
#[test]
fn a_nested_key_of_the_owning_event_is_not_protected() {
    for key in KEYS {
        let mut catalog = SecretCatalog::new();
        catalog.register_credential("COMPAT_API_KEY", key).unwrap();

        let mut payload = Map::new();
        payload.insert(key.to_string(), json!(17));
        let mut root = Map::new();
        root.insert("event".to_string(), json!(owner(key)));
        root.insert("payload".to_string(), Value::Object(payload));
        let mut strict = Value::Object(root);
        assert!(
            catalog.scrub_value(&mut strict).is_err(),
            "{key} nested under the event"
        );
    }
}

/// The masking test: the same config value is still masked in another event's string fields.
/// This passes both before and after the fix.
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
                "event": other(key),
                "provider": "lm-studio",
                "model": key,
                "note": format!("model {key}"),
                "models": [key],
            }),
        );
        set_current(previous);

        let line = last_event(&events);
        assert_eq!(line["event"], other(key), "{key}");
        assert_eq!(line["model"], "<redacted>", "{key}: {line}");
        assert_eq!(line["note"], "model <redacted>", "{key}: {line}");
        assert_eq!(line["models"][0], "<redacted>", "{key}: {line}");
    }
}

/// A credential equal to a key name is registered and is masked wherever a value carries it;
/// only the event's own field name remains.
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
        emit(Some(&events), json!({"event": other(key), "model": key}));
        emit(Some(&events), owning_event(key));
        set_current(previous);

        let text = std::fs::read_to_string(&events).unwrap();
        let mut lines = text
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("a JSON event line"));
        let first = lines.next().unwrap();
        let second = lines.next().unwrap();
        assert_eq!(first["model"], "<redacted>", "{key}: {first}");
        assert_eq!(second["event"], owner(key), "{key}: {second}");
        assert_eq!(second[key], 7, "{key}: {second}");
    }
}

/// Moving the names from the name-only table to the per-event table must not change how their
/// *values* are treated: a counted type that is a registered value is still scrubbed, and one
/// that is not is still kept. The provider only ever records `reasoning.text`,
/// `reasoning.encrypted`, or `unknown`, never a value.
#[test]
fn the_counted_type_values_are_treated_as_before() {
    let mut catalog = SecretCatalog::new();
    catalog.register("reasoning.text");

    let mut event = Map::new();
    event.insert("event".to_string(), json!("provider_response"));
    event.insert(
        "reasoning_replay_dropped_types".to_string(),
        json!(["reasoning.text", "reasoning.encrypted"]),
    );
    let mut value = Value::Object(event);
    catalog.scrub_event_lenient(&mut value);

    assert_eq!(
        value["reasoning_replay_dropped_types"],
        json!(["<redacted>", "reasoning.encrypted"]),
        "{value}"
    );
}

/// A value resolved from the config through a `${ENV}` reference (not a direct `register_plain`
/// call) is masked in another event's string field, while the owning event's field stays
/// readable. The resolution runs in a child process so the environment reference is passed with
/// `Command::env` rather than by mutating this process.
#[test]
fn a_config_value_resolved_from_the_config_masks_and_the_event_key_stays_readable() {
    for key in KEYS {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path().join(".commandagent");
        std::fs::create_dir_all(&config_dir).unwrap();
        let preset = format!("[preset.issue1128_key]\nmodel = \"${{{CONFIG_MODEL_ENV}}}\"\n");
        std::fs::write(config_dir.join("config.toml"), preset).unwrap();

        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                CONFIG_CHILD_TEST,
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CONFIG_CHILD_WORKSPACE, dir.path())
            .env(CONFIG_MODEL_ENV, key)
            .output()
            .expect("child process");
        assert!(
            output.status.success(),
            "{key}: child failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(CONFIG_CHILD_OK),
            "{key}: the child did not run the config check:\n{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}

/// The child half of the config test. Without the workspace variable it is a no-op, so the
/// ordinary test run skips it.
#[test]
fn config_expansion_child() {
    let Some(workspace) = std::env::var_os(CONFIG_CHILD_WORKSPACE) else {
        return;
    };
    let model = std::env::var(CONFIG_MODEL_ENV).expect("the model value");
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
        "issue1128_key",
        "--ollama-host",
        "http://127.0.0.1:9",
        "--lm-studio-host",
        "http://127.0.0.1:9",
    ]))
    .expect("the preset resolves the environment reference");
    assert_eq!(
        config.model, model,
        "the config expanded the environment reference"
    );
    let events = config.eval_events_path.clone().expect("an events path");
    let context = registered_for(Some(&events)).expect("the config installed its scope");
    assert!(
        context.contains(&model),
        "the config registered the expanded value"
    );

    emit(
        Some(&events),
        json!({"event": other(&model), "model": &model}),
    );
    emit(Some(&events), owning_event(&model));

    let text = std::fs::read_to_string(&events).unwrap();
    let mut lines = text
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("a JSON event line"));
    let other_line = lines.next().expect("the other event's line");
    let own_line = lines.next().expect("the owning event's line");
    assert_eq!(other_line["model"], "<redacted>", "{other_line}");
    assert_eq!(own_line["event"], owner(&model), "{own_line}");
    assert_eq!(own_line[&model], 7, "{own_line}");
    println!("{CONFIG_CHILD_OK}");
}
