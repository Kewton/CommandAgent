//! Replay a compatible model's own reasoning through a tool loop (Issue #1103).
//!
//! OpenRouter models running through the `openai-compatible` provider with
//! `api = "chat_completions"` return their thinking on the assistant message as
//! `choices[0].message.reasoning_details` (an array), or, when that is absent,
//! as `reasoning` / `reasoning_content` (a string). The provider requires the
//! whole sequence of consecutive reasoning blocks to be sent back unchanged on
//! every later request, on the assistant message it came from, so a model can
//! think across tool calls.
//!
//! This module owns that opaque carry. A block is kept as the exact JSON text
//! the provider sent, never edited and never rendered as content; the request
//! builder splices the blocks back in the same array order with the same
//! values. Replay is opt-in and off by default: `COMMANDAGENT_COMPATIBLE_REASONING_REPLAY`
//! enables it, and without it nothing is recorded, attached, or sent, so the
//! request body of LM Studio and every other compatible server stays as it was.
//! Only the generic `openai-compatible` transport records at all; LM Studio
//! never does.
//!
//! The carry never reaches a place a human or a model reads as prose:
//! `ConversationMessage::reasoning` is skipped by serde, so it is absent from
//! the run trace and the session file; and a block whose text a registered
//! secret scrub would change is dropped from replay rather than sent edited
//! (see [`without_changed_blocks`]), with only its count and type recorded.

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

use serde_json::Value;

use crate::state::ToolCall;

/// The opt-in setting. Unset, empty, `0`, `false`, `off`, and `no` leave replay
/// off; `1`, `true`, `on`, `yes` (case-insensitive, trimmed) turn it on. Any
/// other value is treated as off, so a typo never turns replay on silently.
pub(crate) const REPLAY_ENV: &str = "COMMANDAGENT_COMPATIBLE_REASONING_REPLAY";

/// The JSON member that carries the assistant message's reasoning blocks, in
/// the order the provider sent them.
pub(crate) const DETAILS_KEY: &str = "reasoning_details";

/// Whether replay is enabled for this process by the opt-in setting.
pub(crate) fn enabled_from_process_env() -> bool {
    parse(std::env::var_os(REPLAY_ENV).as_deref())
}

/// The value rule of [`REPLAY_ENV`], without reading the environment.
pub(crate) fn parse(raw: Option<&std::ffi::OsStr>) -> bool {
    let Some(raw) = raw else {
        return false;
    };
    let Some(text) = raw.to_str() else {
        return false;
    };
    matches!(
        text.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "on" | "yes"
    )
}

/// The reasoning of one parsed reply, ready to be attached to the assistant
/// message the loop stores for it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReasoningCarry {
    /// The exact JSON text of each block, in array order.
    pub blocks: Vec<String>,
}

impl ReasoningCarry {
    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// The replayed bytes, which the compaction budget counts.
    pub fn bytes(&self) -> usize {
        self.blocks.iter().map(String::len).sum()
    }
}

/// The reasoning blocks of a Chat Completions body's `choices[0].message`.
///
/// `reasoning_details` wins when it is a non-empty array: each element is kept
/// as its exact JSON text. When it is absent (or not a non-empty array), a
/// non-empty `reasoning` string, then `reasoning_content`, is wrapped as the
/// one block the provider wants back. Anything else is no reasoning at all.
pub(crate) fn blocks_from_body(body: &str) -> ReasoningCarry {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return ReasoningCarry::default();
    };
    let Some(message) = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
    else {
        return ReasoningCarry::default();
    };
    blocks_from_message(message)
}

/// [`blocks_from_body`] on an already-parsed message.
pub(crate) fn blocks_from_message(message: &Value) -> ReasoningCarry {
    if let Some(details) = message.get(DETAILS_KEY).and_then(Value::as_array)
        && !details.is_empty()
    {
        return ReasoningCarry {
            blocks: details.iter().map(Value::to_string).collect(),
        };
    }
    for key in ["reasoning", "reasoning_content"] {
        if let Some(text) = message.get(key).and_then(Value::as_str)
            && !text.is_empty()
        {
            return ReasoningCarry {
                blocks: vec![reasoning_text_block(text).to_string()],
            };
        }
    }
    ReasoningCarry::default()
}

/// The block a bare `reasoning` string is replayed as. OpenRouter documents the
/// string as the summary form of the same carry; it is sent as one
/// `reasoning.text` block so the array the provider receives has the shape its
/// own `reasoning_details` uses.
fn reasoning_text_block(text: &str) -> Value {
    serde_json::json!({
        "type": "reasoning.text",
        "text": text,
        "format": "unknown",
    })
}

/// The block's `type`, for a record that names a dropped block without its text.
pub(crate) fn block_type(block: &str) -> String {
    serde_json::from_str::<Value>(block)
        .ok()
        .and_then(|value| {
            value
                .get("type")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "unparsed".to_string())
}

/// The blocks of `carry` that `scrub` leaves unchanged, and the types of the
/// blocks dropped because the scrub would have changed them. A signed block
/// cannot be edited, so one the scrub would rewrite is dropped whole, never
/// sent edited. The kept blocks keep their array order.
pub(crate) fn without_changed_blocks(
    carry: &ReasoningCarry,
    scrub: impl Fn(&str) -> String,
) -> (ReasoningCarry, Vec<String>) {
    let mut kept = Vec::with_capacity(carry.blocks.len());
    let mut dropped_types = Vec::new();
    for block in &carry.blocks {
        if scrub(block) == *block {
            kept.push(block.clone());
        } else {
            dropped_types.push(block_type(block));
        }
    }
    (ReasoningCarry { blocks: kept }, dropped_types)
}

/// What identifies the reply a carry belongs to. Tool calls do: their IDs
/// survive the argument recovery the loop applies before it stores the message,
/// while the arguments and the visible text may change, and a provider's call
/// IDs are unique. A reply without calls is identified by its text.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Key {
    Calls(Vec<String>),
    Text(String),
}

fn key(content: &str, tool_calls: &[ToolCall]) -> Key {
    if tool_calls.is_empty() {
        Key::Text(content.to_string())
    } else {
        Key::Calls(tool_calls.iter().map(|call| call.id.clone()).collect())
    }
}

struct Entry {
    key: Key,
    carry: ReasoningCarry,
}

/// How many replies the carry remembers. A reply's entry is taken when the loop
/// stores its assistant message, so this bound only keeps an abandoned entry
/// (a reply no message was built for) from accumulating.
const STORE_CAPACITY: usize = 64;

fn store() -> &'static Mutex<VecDeque<Entry>> {
    static STORE: OnceLock<Mutex<VecDeque<Entry>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn lock() -> std::sync::MutexGuard<'static, VecDeque<Entry>> {
    store()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Remember the reasoning of the reply just parsed, for the assistant message
/// the loop stores next. A repeated key keeps its latest carry. An empty carry
/// means this reply has none: any entry of the same key is removed, so a stale
/// carry is never attached to a later message that happens to share the key.
pub(crate) fn record(content: &str, tool_calls: &[ToolCall], carry: ReasoningCarry) {
    let key = key(content, tool_calls);
    let mut entries = lock();
    entries.retain(|entry| entry.key != key);
    if carry.is_empty() {
        return;
    }
    entries.push_back(Entry { key, carry });
    while entries.len() > STORE_CAPACITY {
        entries.pop_front();
    }
}

/// The carry recorded for a reply of this content and these calls, removed from
/// the store so it is attached exactly once. Empty when the setting was off, or
/// no such reply was parsed.
pub(crate) fn take_for(content: &str, tool_calls: &[ToolCall]) -> ReasoningCarry {
    let key = key(content, tool_calls);
    let mut entries = lock();
    let Some(position) = entries.iter().position(|entry| entry.key == key) else {
        return ReasoningCarry::default();
    };
    entries
        .remove(position)
        .map(|entry| entry.carry)
        .unwrap_or_default()
}

/// Empty the store. Tests only: a test process shares one store across cases.
#[cfg(test)]
pub(crate) fn reset_for_test() {
    lock().clear();
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, MutexGuard};

    use super::*;

    const SIGNED: &str =
        r#"{"type":"reasoning.text","text":"think","format":"unknown","signature":"sig-1"}"#;
    const PLAIN: &str = r#"{"type":"reasoning.text","text":"think","format":"unknown"}"#;
    const ENCRYPTED: &str = r#"{"type":"reasoning.encrypted","data":"opaque"}"#;

    fn guard() -> MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn call(id: &str) -> ToolCall {
        ToolCall {
            id: id.to_string(),
            name: "Read".to_string(),
            arguments: serde_json::json!({"path": "a"}),
        }
    }

    /// A block as this module keeps it: the parsed value's own text. `serde_json`
    /// writes object members in key order, so a kept block is that canonical text,
    /// which is stable across every request that replays it.
    fn kept(block: &str) -> String {
        serde_json::from_str::<Value>(block).unwrap().to_string()
    }

    #[test]
    fn the_opt_in_value_is_off_unless_it_says_on() {
        let off = |value: &str| parse(Some(std::ffi::OsStr::new(value)));
        for raw in ["", " ", "0", "false", "off", "no", "maybe", "yes-please"] {
            assert!(!off(raw), "{raw:?} stays off");
        }
        for raw in ["1", "true", "TRUE", " on ", "Yes"] {
            assert!(off(raw), "{raw:?} turns replay on");
        }
        assert!(!parse(None));
    }

    #[test]
    fn details_win_and_keep_their_order_and_values() {
        let message: Value = serde_json::from_str(&format!(
            r#"{{"content":"c","reasoning_details":[{SIGNED},{ENCRYPTED},{PLAIN}],"reasoning":"ignored"}}"#
        ))
        .unwrap();
        let carry = blocks_from_message(&message);
        assert_eq!(
            carry.blocks,
            vec![kept(SIGNED), kept(ENCRYPTED), kept(PLAIN)],
            "the same blocks in the same array order, values unchanged"
        );
        assert_eq!(
            carry.bytes(),
            carry.blocks.iter().map(String::len).sum::<usize>()
        );
        assert_eq!(
            carry,
            blocks_from_body(&format!(r#"{{"choices":[{{"message":{message}}}]}}"#))
        );
        // A signature is a value like any other, kept as sent.
        let signed: Value = serde_json::from_str(&carry.blocks[0]).unwrap();
        assert_eq!(signed["signature"], "sig-1");
    }

    #[test]
    fn an_absent_or_empty_details_falls_back_to_the_string_forms() {
        for key in ["reasoning", "reasoning_content"] {
            let mut message = serde_json::json!({ "content": "c" });
            message[key] = serde_json::json!("the string");
            let carry = blocks_from_message(&message);
            assert_eq!(carry.blocks.len(), 1, "{key}");
            let block: Value = serde_json::from_str(&carry.blocks[0]).unwrap();
            assert_eq!(block["text"], "the string", "{key}");
            assert_eq!(block["type"], "reasoning.text", "{key}");
        }
        let empty_details = serde_json::json!({"reasoning_details": [], "reasoning": "r"});
        assert_eq!(blocks_from_message(&empty_details).blocks.len(), 1);
        for message in [
            serde_json::json!({"content": "c"}),
            serde_json::json!({"reasoning": ""}),
            serde_json::json!({"reasoning_details": [], "reasoning": ""}),
            serde_json::json!({"reasoning": 7}),
        ] {
            assert!(blocks_from_message(&message).is_empty(), "{message}");
        }
        assert!(blocks_from_body("not json").is_empty());
        assert!(blocks_from_body(r#"{"choices":[]}"#).is_empty());
    }

    #[test]
    fn a_block_the_scrub_would_change_is_dropped_and_only_its_type_kept() {
        let carry = ReasoningCarry {
            blocks: vec![kept(SIGNED), kept(PLAIN), kept(ENCRYPTED)],
        };
        let (kept_blocks, dropped) =
            without_changed_blocks(&carry, |block| block.replace("sig-1", "<redacted>"));
        assert_eq!(kept_blocks.blocks, vec![kept(PLAIN), kept(ENCRYPTED)]);
        assert_eq!(dropped, vec!["reasoning.text".to_string()]);
        // The record names the dropped block only by its type, never by its text.
        assert!(!format!("{dropped:?}").contains("sig-1"));
        assert!(!format!("{dropped:?}").contains("think"));
    }

    #[test]
    fn a_carry_is_attached_once_to_the_reply_it_belongs_to() {
        let _guard = guard();
        reset_for_test();
        let carry = ReasoningCarry {
            blocks: vec![kept(PLAIN)],
        };
        record("done", &[call("call-1")], carry.clone());
        // The stored message's text may change, but its call IDs do not.
        assert_eq!(take_for("rewritten", &[call("call-1")]), carry);
        assert!(
            take_for("rewritten", &[call("call-1")]).is_empty(),
            "attached once"
        );
        assert!(take_for("done", &[]).is_empty(), "another key has none");
    }

    #[test]
    fn a_reply_without_calls_is_matched_by_its_text() {
        let _guard = guard();
        reset_for_test();
        let carry = ReasoningCarry {
            blocks: vec![kept(PLAIN)],
        };
        record("answer", &[], carry.clone());
        assert!(take_for("other", &[]).is_empty());
        assert_eq!(take_for("answer", &[]), carry);
    }

    #[test]
    fn an_empty_carry_clears_the_store_rather_than_lingering() {
        let _guard = guard();
        reset_for_test();
        record(
            "done",
            &[call("call-1")],
            ReasoningCarry {
                blocks: vec![kept(PLAIN)],
            },
        );
        record("done", &[call("call-1")], ReasoningCarry::default());
        assert!(take_for("done", &[call("call-1")]).is_empty());
    }
}
