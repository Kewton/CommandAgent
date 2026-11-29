//! Issue #1106: the three number keys of `compaction_over_budget` are the event's schema, so a
//! registered value equal to a key name never renames the key in the eval-events JSONL. The same
//! value is still masked wherever it appears as a value, in this event and in every other event.
//!
//! Two-point measurement: `the_number_keys_survive_a_config_value_equal_to_each_key` fails on the
//! #1096 merge commit, where the three names are not in `FIXED_SCHEMA_KEYS`, and passes with this
//! Issue. `a_config_value_equal_to_a_key_is_masked_in_another_event` passes on both.

use std::path::Path;

use commandagent::eval_events::emit;
use commandagent::minimal_loop::compact::OVER_BUDGET_EVENT;
use commandagent::sensitive_data::{RedactionContext, SecretCatalog, current, set_current};
use serde_json::{Value, json};

const KEYS: [&str; 3] = ["remaining_chars", "budget_chars", "context_budget"];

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
