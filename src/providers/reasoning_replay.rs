//! Replay a compatible model's own reasoning through a tool loop (Issue #1103).
//!
//! OpenRouter models running through the `openai-compatible` provider with
//! `api = "chat_completions"` return their thinking on the assistant message as
//! `choices[0].message.reasoning_details` (an array), or, when that is absent,
//! as `reasoning` / `reasoning_content` (a string). The provider requires the
//! whole sequence of consecutive reasoning blocks to be sent back unchanged on
//! every later request, on the assistant message it came from.
//!
//! The carry lives on the [`ConversationMessage`] of the reply it belongs to and
//! nowhere else: the parsed reply hands it straight to the message the loop
//! stores, so no process-wide table can mix one reply's reasoning into a later
//! turn or another client. A block is held as the exact JSON text the provider
//! sent and is spliced back verbatim, in array order, where the body is
//! assembled. Replay is opt-in (`COMMANDAGENT_COMPATIBLE_REASONING_REPLAY`, off
//! by default) and only the generic `openai-compatible` transport records at
//! all, so with it off the request body is the body of before this change.
//!
//! The carry never reaches a place a human or a model reads as prose. A block
//! whose decoded keys or strings the existing free-value scrub would change is
//! dropped whole (it cannot be sent edited) and only its counted type is
//! recorded, both when the reply is parsed and again immediately before the
//! send. Only the count is saved with a session, never the text.

use serde::Serialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value};

/// The opt-in setting. Unset, empty, `0`, `false`, `off`, and `no` leave replay
/// off; `1`, `true`, `on`, `yes` (case-insensitive, trimmed) turn it on. Any
/// other value is treated as off, so a typo never turns replay on silently.
pub(crate) const REPLAY_ENV: &str = "COMMANDAGENT_COMPATIBLE_REASONING_REPLAY";

/// The array member the provider sends and expects back.
pub(crate) const DETAILS_KEY: &str = "reasoning_details";

/// The additive `provider_request` field that counts the reasoning blocks
/// compaction dropped whole before it removed any tool-call history
/// (Issue #1184). It is a per-event schema key of `provider_request`.
pub(crate) const COMPACTED_BLOCKS_KEY: &str = "reasoning_replay_compacted_blocks";

/// The string members, in the order a missing `reasoning_details` is searched.
/// The one a reply used is remembered, so it is returned under the same name.
pub(crate) const STRING_KEYS: [&str; 2] = ["reasoning", "reasoning_content"];

/// The block types this module recognises. Any other type is recorded as
/// [`UNKNOWN_TYPE`], so a free-form type string can never surface.
pub(crate) const KNOWN_TYPES: [&str; 2] = ["reasoning.text", "reasoning.encrypted"];

/// The classification recorded for a block type this module does not know.
pub(crate) const UNKNOWN_TYPE: &str = "unknown";

/// The opt-in the process environment declares, or `None` when the variable is
/// unset or exactly the empty string. Any other value is an explicit choice,
/// including whitespace-only and non-UTF-8 bytes, so it wins over a preset
/// declaration (Issue #1171). The value rule is [`parse`]: unknown, whitespace,
/// and non-UTF-8 values are off.
pub(crate) fn env_override() -> Option<bool> {
    env_override_from(std::env::var_os(REPLAY_ENV).as_deref())
}

/// [`env_override`] on a raw value, without reading the environment.
pub(crate) fn env_override_from(raw: Option<&std::ffi::OsStr>) -> Option<bool> {
    let raw = raw?;
    if raw.is_empty() {
        return None;
    }
    Some(parse(Some(raw)))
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

/// The form a reply's reasoning takes, which decides how it is written back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReasoningShape {
    /// `reasoning_details`: an ordered list of opaque blocks, each the exact
    /// JSON text the provider sent.
    Details(Vec<RawBlock>),
    /// A bare string under this member name, returned under the same name.
    Text { field: String, text: String },
    /// Reasoning compaction dropped whole before it removed any tool-call
    /// history (Issue #1184). It replays nothing: the blocks it counts are gone
    /// and their text is never rewritten, only counted, so the count is kept on
    /// the message (outside `session.json`, since the carry is skipped) and
    /// reported on `provider_request` while the blocks would still be sent.
    Compacted(usize),
}

impl ReasoningShape {
    /// The number of blocks this shape replays.
    pub fn blocks(&self) -> usize {
        match self {
            Self::Details(blocks) => blocks.len(),
            Self::Text { .. } => 1,
            Self::Compacted(_) => 0,
        }
    }
}

/// The one classification a dropped piece of reasoning records. A known fixed
/// type keeps its name; a type this module does not know, and a known name that
/// a registered value would rewrite, are both [`UNKNOWN_TYPE`]. Details blocks
/// and fallback strings both pass through here, so neither can record a
/// free-form name or a marker (Issue #1103 (6)).
fn classify_dropped_type(kind: Option<&str>, scrub: &dyn Fn(&mut Value)) -> String {
    let Some(kind) = kind else {
        return UNKNOWN_TYPE.to_string();
    };
    if !KNOWN_TYPES.contains(&kind) {
        return UNKNOWN_TYPE.to_string();
    }
    let mut probe = Value::String(kind.to_string());
    scrub(&mut probe);
    if probe != Value::String(kind.to_string()) {
        return UNKNOWN_TYPE.to_string();
    }
    kind.to_string()
}

/// One `reasoning_details` element, kept as the raw JSON text it arrived as.
///
/// The text is compared and sent verbatim, so a block's key order, whitespace,
/// and escapes survive the round trip. It is never rendered as content and
/// never parsed back into an edited form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawBlock(String);

impl RawBlock {
    /// A block from the JSON text it arrived as, when that text is one JSON
    /// value. `None` for anything else, so a malformed element is not carried.
    pub(crate) fn from_json_text(text: &str) -> Option<Self> {
        RawValue::from_string(text.to_string())
            .ok()
            .map(|_| Self(text.to_string()))
    }

    /// The exact text, for a byte comparison or to read a streamed piece's
    /// members.
    pub(crate) fn text(&self) -> &str {
        &self.0
    }

    /// The block's `index`, when it carries one as an unsigned integer. A
    /// stream sends an incremental fragment under a repeated `index`; a complete
    /// block has its own. `None` for a block with no `index`.
    fn index(&self) -> Option<u64> {
        self.decoded()
            .as_ref()
            .and_then(|value| value.get("index"))
            .and_then(Value::as_u64)
    }

    /// The decoded value, for the scrub check only. Never written back.
    fn decoded(&self) -> Option<Value> {
        serde_json::from_str(&self.0).ok()
    }

    /// The block's `type`, as a known name or [`UNKNOWN_TYPE`]. A type this module
    /// does not know, and a known name that a registered value would rewrite, are
    /// both `unknown`, so a free-form type and a secret that happens to equal a
    /// known name never appear in evidence.
    pub(crate) fn counted_type(&self, scrub: &dyn Fn(&mut Value)) -> String {
        let kind = self
            .decoded()
            .as_ref()
            .and_then(|value| value.get("type"))
            .and_then(Value::as_str)
            .map(str::to_string);
        classify_dropped_type(kind.as_deref(), scrub)
    }

    /// Whether this block is a plain `reasoning.text` block with no `signature`
    /// or `data` member (Issue #1184). Only such a block may be dropped whole by
    /// compaction, because it carries no protocol a later turn still enforces.
    /// A block this cannot decode is not plain.
    fn is_plain_text(&self) -> bool {
        let Some(decoded) = self.decoded() else {
            return false;
        };
        decoded.get("type").and_then(Value::as_str) == Some("reasoning.text")
            && decoded.get("signature").is_none()
            && decoded.get("data").is_none()
    }

    /// Whether the existing free-value scrub would rewrite any key or string of
    /// this block. Only then is it dropped; the decoded value is a probe and is
    /// discarded, so the raw text sent back is always the text received.
    fn would_be_scrubbed(&self, scrub: &dyn Fn(&mut Value)) -> bool {
        // A block that repeats a member name is dropped whole: a strict decode
        // keeps only the last value, so a secret in the earlier one would be
        // scrubbed out of view and then sent in the raw text.
        if has_duplicate_keys(&self.0) {
            return true;
        }
        let Some(decoded) = self.decoded() else {
            return true;
        };
        let mut probe = decoded.clone();
        scrub(&mut probe);
        probe != decoded
    }
}

/// The reasoning of one assistant message.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReasoningCarry {
    pub shape: Option<ReasoningShape>,
}

impl ReasoningCarry {
    pub fn is_empty(&self) -> bool {
        self.shape.is_none()
    }

    /// The replayed bytes, which the compaction budget counts.
    pub fn bytes(&self) -> usize {
        match &self.shape {
            Some(ReasoningShape::Details(blocks)) => blocks.iter().map(|block| block.0.len()).sum(),
            // Counted as the JSON text that is sent, so a quote or escape counts
            // what the request carries rather than the bare string.
            Some(ReasoningShape::Text { text, .. }) => {
                serde_json::to_string(text).map_or(text.len(), |json| json.len())
            }
            // A compaction marker replays nothing, so it costs the budget nothing.
            Some(ReasoningShape::Compacted(_)) | None => 0,
        }
    }

    /// The blocks a whole-carry clear may drop, or `None` when any block is not
    /// a plain `reasoning.text` block (Issue #1184). A block that carries a
    /// `signature` or `data` member, or a type other than `reasoning.text`, may
    /// enforce a protocol the provider still needs, so the whole history is left
    /// alone. A bare string shape has no such member and may be cleared too.
    /// `None` (nothing carried) and an existing marker clear nothing and are safe.
    pub fn clearable_blocks(&self) -> Option<usize> {
        match &self.shape {
            None | Some(ReasoningShape::Compacted(_)) => Some(0),
            Some(ReasoningShape::Text { .. }) => Some(1),
            Some(ReasoningShape::Details(blocks)) => {
                if blocks.iter().all(RawBlock::is_plain_text) {
                    Some(blocks.len())
                } else {
                    None
                }
            }
        }
    }

    /// Replace the whole carry with a marker counting the blocks dropped
    /// (Issue #1184). The block text is never rewritten or truncated: either the
    /// blocks are all still here, or the carry is emptied and only their count
    /// remains. Returns how many blocks this cleared.
    pub fn clear_whole(&mut self) -> usize {
        let dropped = match &self.shape {
            Some(ReasoningShape::Details(blocks)) => blocks.len(),
            Some(ReasoningShape::Text { .. }) => 1,
            None | Some(ReasoningShape::Compacted(_)) => 0,
        };
        if dropped > 0 {
            self.shape = Some(ReasoningShape::Compacted(dropped));
        }
        dropped
    }

    /// The blocks this carry already dropped whole in an earlier compaction pass
    /// (Issue #1184), or 0 for a carry that still holds its blocks.
    pub fn compacted_blocks(&self) -> usize {
        match &self.shape {
            Some(ReasoningShape::Compacted(blocks)) => *blocks,
            _ => 0,
        }
    }
}

/// The reasoning of a Chat Completions body's `choices[0].message`, read from
/// the body's own text so a block keeps the exact bytes it arrived as.
///
/// A non-empty `reasoning_details` array wins, each element kept as its raw
/// JSON text. An empty array is no reasoning: it does not fall back. Only when
/// the member is absent is a non-empty `reasoning`, then `reasoning_content`
/// string used, remembering which member it came from. Anything else is none.
pub(crate) fn carry_from_body(body: &str) -> ReasoningCarry {
    let Some(message) = raw_path(body, &["choices", "[0]", "message"]) else {
        return ReasoningCarry::default();
    };
    let Ok(members) = serde_json::from_str::<Members<'_>>(message.get()) else {
        return ReasoningCarry::default();
    };
    // Each candidate member keeps its own Absent / Once / Repeated. A repeated
    // member is not collapsed: a strict decode keeps one value and the raw text
    // carries several, so which is "the" reasoning is not knowable, and nothing
    // falls back to another member on its behalf (Issue #1103 (2)).
    let details = members.get(DETAILS_KEY);
    if matches!(details, Member::Repeated) {
        return ReasoningCarry::default();
    }
    if let Member::Once(details) = details {
        // Present: it decides. An empty array, `null`, or any other non-array
        // shape is no reasoning, and it never falls back to a string member.
        let Some(inner) = array_inner(details.get()) else {
            return ReasoningCarry::default();
        };
        let blocks = split_raw_array(inner)
            .into_iter()
            .filter_map(|text| RawBlock::from_json_text(text.trim()))
            .collect::<Vec<_>>();
        return if blocks.is_empty() {
            ReasoningCarry::default()
        } else {
            ReasoningCarry {
                shape: Some(ReasoningShape::Details(blocks)),
            }
        };
    }
    // `reasoning_details` is absent: a bare string under its own member name,
    // taken only when that member occurs exactly once and holds a non-empty
    // string. A repeated string member is ambiguous and is not used.
    for key in STRING_KEYS {
        match members.get(key) {
            Member::Absent => {}
            Member::Repeated => return ReasoningCarry::default(),
            Member::Once(value) => {
                if let Ok(Value::String(text)) = serde_json::from_str::<Value>(value.get())
                    && !text.is_empty()
                {
                    return ReasoningCarry {
                        shape: Some(ReasoningShape::Text {
                            field: key.to_string(),
                            text: text.to_string(),
                        }),
                    };
                }
            }
        }
    }
    ReasoningCarry::default()
}

/// The `reasoning_details` blocks of one delta's `details` field, each kept as
/// the exact JSON text it arrived as (so no block is re-serialized and its key
/// order, whitespace and escapes survive), paired with its `index` when it has
/// one. A present but non-array `details` (an incremental fragment, `null`) is
/// no block.
///
/// A block sent in pieces arrives under one repeated `index`; telling a
/// fragment from a finished block is the caller's job (see the leaf, which
/// drops an index it saw more than once). Valid JSON alone is not enough here.
pub(crate) fn details_blocks(details: &RawValue) -> Vec<(Option<u64>, RawBlock)> {
    let Some(inner) = array_inner(details.get()) else {
        return Vec::new();
    };
    split_raw_array(inner)
        .into_iter()
        .filter_map(|text| RawBlock::from_json_text(text.trim()))
        .map(|block| (block.index(), block))
        .collect()
}

/// The `reasoning_details` blocks of a stream chunk's `choices[0].delta`, read
/// from the chunk's own text so each block keeps the exact bytes it arrived as
/// (never a re-serialized `Value`). `None` when the member is absent, so the
/// string fallback may then apply; `Some(empty)` when it is present but empty,
/// which decides and does not fall back.
pub(crate) fn stream_details_blocks(chunk: &str) -> Option<Vec<(Option<u64>, RawBlock)>> {
    let details = raw_path(chunk, &["choices", "[0]", "delta", DETAILS_KEY])?;
    Some(details_blocks(&details))
}

/// [`carry_from_body`] on an already-parsed message. The block text is the
/// value's own serialization, which is what a caller with no body has.
#[cfg(test)]
pub(crate) fn carry_from_message(message: &Value) -> ReasoningCarry {
    if let Some(details) = message.get(DETAILS_KEY).and_then(Value::as_array) {
        let blocks = details
            .iter()
            .filter_map(|detail| RawBlock::from_json_text(&detail.to_string()))
            .collect::<Vec<_>>();
        return if blocks.is_empty() {
            ReasoningCarry::default()
        } else {
            ReasoningCarry {
                shape: Some(ReasoningShape::Details(blocks)),
            }
        };
    }
    for key in STRING_KEYS {
        if let Some(text) = message.get(key).and_then(Value::as_str)
            && !text.is_empty()
        {
            return ReasoningCarry {
                shape: Some(ReasoningShape::Text {
                    field: key.to_string(),
                    text: text.to_string(),
                }),
            };
        }
    }
    ReasoningCarry::default()
}

/// The raw JSON value at `path` of `body`, if that path exists. Each step is a
/// member name or a `[n]` index, resolved on the raw text so nothing is
/// re-serialized on the way.
fn raw_path(body: &str, path: &[&str]) -> Option<Box<RawValue>> {
    let mut current = RawValue::from_string(body.to_string()).ok()?;
    for step in path {
        if let Some(index) = step
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            let index: usize = index.parse().ok()?;
            let element = split_raw_array(array_inner(current.get())?)
                .get(index)?
                .trim()
                .to_string();
            current = RawValue::from_string(element).ok()?;
        } else {
            current = raw_member(&current, step)?;
        }
    }
    Some(current)
}

/// The raw value of `key` in the object `object`, if there is exactly one.
fn raw_member(object: &RawValue, key: &str) -> Option<Box<RawValue>> {
    let members = serde_json::from_str::<Members<'_>>(object.get()).ok()?;
    match members.get(key) {
        Member::Once(value) => Some(RawValue::from_string(value.get().to_string()).ok()?),
        Member::Absent | Member::Repeated => None,
    }
}

/// Whether any object anywhere in `text` repeats a member name. A strict decode
/// keeps only the last value, so a repeated name is a place a value the scrub
/// checked can differ from the raw text that would be sent; such a block is
/// dropped whole on both boundaries.
fn has_duplicate_keys(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.starts_with('{') {
        let Ok(members) = serde_json::from_str::<Members<'_>>(trimmed) else {
            return true;
        };
        let mut names = members
            .0
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>();
        names.sort_unstable();
        if names.windows(2).any(|pair| pair[0] == pair[1]) {
            return true;
        }
        return members
            .0
            .iter()
            .any(|(_, value)| has_duplicate_keys(value.get()));
    }
    match array_inner(trimmed) {
        Some(inner) => split_raw_array(inner).into_iter().any(has_duplicate_keys),
        None => false,
    }
}

/// The text between an array's brackets, or `None` for anything but an array.
fn array_inner(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    trimmed
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
}

/// The top-level element texts of an array's inner text, in order. A string or
/// a nested container is skipped over whole, so its commas are not split.
fn split_raw_array(inner: &str) -> Vec<&str> {
    let bytes = inner.as_bytes();
    let mut elements = Vec::new();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut start = 0usize;
    for (index, byte) in bytes.iter().enumerate() {
        if in_string {
            match byte {
                b'\\' if !escaped => escaped = true,
                b'"' if !escaped => in_string = false,
                _ => escaped = false,
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                elements.push(&inner[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    if inner[start..].trim().is_empty() && elements.is_empty() {
        return Vec::new();
    }
    elements.push(&inner[start..]);
    elements
}

/// An object's members as raw values, preserving order and repeats.
struct Members<'a>(Vec<(String, &'a RawValue)>);

impl<'de> serde::Deserialize<'de> for Members<'de> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visit;
        impl<'de> serde::de::Visitor<'de> for Visit {
            type Value = Members<'de>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut members = Vec::new();
                while let Some(key) = map.next_key::<String>()? {
                    let value: &'de RawValue = map.next_value()?;
                    members.push((key, value));
                }
                Ok(Members(members))
            }
        }
        deserializer.deserialize_map(Visit)
    }
}

enum Member<'a> {
    Absent,
    Once(&'a RawValue),
    Repeated,
}

impl<'a> Members<'a> {
    fn get(&self, key: &str) -> Member<'a> {
        let mut found = self.0.iter().filter(|(name, _)| name == key);
        match (found.next(), found.next()) {
            (None, _) => Member::Absent,
            (Some((_, value)), None) => Member::Once(value),
            (Some(_), Some(_)) => Member::Repeated,
        }
    }
}

/// The carry with every block the scrub would change removed, and the counted
/// types of the blocks dropped. A text shape is dropped whole when the scrub
/// would change it.
pub(crate) fn without_scrubbed_blocks(
    carry: &ReasoningCarry,
    scrub: &dyn Fn(&mut Value),
) -> (ReasoningCarry, Vec<String>) {
    match &carry.shape {
        None => (ReasoningCarry::default(), Vec::new()),
        // A compaction marker holds no block to scrub or replay; it rides along
        // so the send can still report how many blocks it stands for.
        Some(ReasoningShape::Compacted(_)) => (carry.clone(), Vec::new()),
        Some(ReasoningShape::Details(blocks)) => {
            let mut kept = Vec::with_capacity(blocks.len());
            let mut dropped = Vec::new();
            for block in blocks {
                if block.would_be_scrubbed(scrub) {
                    dropped.push(block.counted_type(scrub));
                } else {
                    kept.push(block.clone());
                }
            }
            let shape = (!kept.is_empty()).then_some(ReasoningShape::Details(kept));
            (ReasoningCarry { shape }, dropped)
        }
        Some(ReasoningShape::Text { field: _, text }) => {
            let mut probe = Value::String(text.clone());
            scrub(&mut probe);
            if probe == Value::String(text.clone()) {
                (carry.clone(), Vec::new())
            } else {
                // A dropped fallback string goes through the same classifier as a
                // dropped block (Issue #1103 (6)).
                (
                    ReasoningCarry { shape: None },
                    vec![classify_dropped_type(
                        Some(ReasoningShape::text_type()),
                        scrub,
                    )],
                )
            }
        }
    }
}

impl ReasoningShape {
    /// The counted type recorded for a dropped text shape.
    const fn text_type() -> &'static str {
        "reasoning.text"
    }
}

/// A body whose `messages` are pre-rendered, so a message carrying raw blocks
/// keeps their exact bytes. Every other member serializes as usual.
#[derive(Serialize)]
struct SplicedBody<'a> {
    #[serde(flatten)]
    other: &'a Map<String, Value>,
    messages: Vec<Box<RawValue>>,
}

/// `body` with each message that carries reasoning rendered so its blocks are
/// the exact text received; a message without a carry renders exactly as the
/// plain serializer would. `None` when no message carries anything, which is
/// how the caller keeps the untouched body for the off case.
///
/// Every member of `body` but `messages` is copied as it is, and exactly one
/// `messages` array is written: the original one is never left beside the new
/// one, so the body holds one messages member, not two.
/// The body with each message's carry spliced in by its raw text, only when
/// `own_replay`: unless the client sending this body replays for its own role,
/// no carry goes out, whatever an earlier client's history holds (Issue #1103
/// (1)). With `false` the body is untouched, and `None` is returned.
pub(crate) fn splice_reasoning_when(
    body: &Value,
    messages: &[crate::state::ConversationMessage],
    own_replay: bool,
) -> Option<Vec<u8>> {
    if !own_replay {
        return None;
    }
    let mut rendered = Vec::with_capacity(messages.len());
    let mut any = false;
    for (index, message) in messages.iter().enumerate() {
        let plain = body.get("messages")?.get(index)?.clone();
        match message.reasoning.shape.as_ref() {
            // A compaction marker replays no block, so it neither adds a member
            // nor makes this body a spliced one (Issue #1184).
            Some(ReasoningShape::Compacted(_)) | None => {
                rendered.push(RawValue::from_string(serde_json::to_string(&plain).ok()?).ok()?)
            }
            Some(shape) => {
                any = true;
                rendered.push(message_text_with(&plain, shape)?)
            }
        }
    }
    if !any {
        return None;
    }
    let mut other = body.as_object()?.clone();
    other.remove("messages");
    serde_json::to_vec(&SplicedBody {
        other: &other,
        messages: rendered,
    })
    .ok()
}

/// The message `plain`, as JSON text, with `shape` added after its members.
fn message_text_with(plain: &Value, shape: &ReasoningShape) -> Option<Box<RawValue>> {
    let member = match shape {
        ReasoningShape::Details(blocks) => {
            let raws = blocks
                .iter()
                .map(|block| block.0.as_str())
                .collect::<Vec<_>>();
            format!(",\"{DETAILS_KEY}\":[{}]", raws.join(","))
        }
        ReasoningShape::Text { field, text } => format!(
            ",{}:{}",
            serde_json::to_string(field).ok()?,
            serde_json::to_string(text).ok()?
        ),
        // The caller routes a compaction marker to the plain message, so this
        // arm is never reached: a marker writes no member of its own.
        ReasoningShape::Compacted(_) => String::new(),
    };
    let mut spliced = serde_json::to_string(plain).ok()?;
    // `plain` is an object, so its last byte is `}`.
    spliced.pop()?;
    spliced.push_str(&member);
    spliced.push('}');
    RawValue::from_string(spliced).ok()
}

/// What one reply's reasoning did: the blocks it carries and those dropped
/// because the scrub would have changed them. Counts and counted types only;
/// the text of a block is never part of it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReplayRecord {
    pub replayed_blocks: usize,
    pub dropped_blocks: usize,
    pub dropped_types: Vec<String>,
}

impl ReplayRecord {
    /// The record of `carry` once `scrub` has been applied, and the carry that
    /// survives.
    pub(crate) fn of_scrubbed(
        carry: &ReasoningCarry,
        scrub: &dyn Fn(&mut Value),
    ) -> (ReasoningCarry, Self) {
        let (kept, dropped) = without_scrubbed_blocks(carry, scrub);
        let record = Self {
            replayed_blocks: kept.shape.as_ref().map_or(0, ReasoningShape::blocks),
            dropped_blocks: dropped.len(),
            dropped_types: dropped,
        };
        (kept, record)
    }

    /// The additive `provider_response` fields, or none when nothing was carried
    /// or dropped at parse time.
    pub(crate) fn response_additions(&self) -> Map<String, Value> {
        let mut map = Map::new();
        if self.replayed_blocks == 0 && self.dropped_blocks == 0 {
            return map;
        }
        map.insert(
            "reasoning_replay_blocks".to_string(),
            Value::from(self.replayed_blocks),
        );
        map.insert(
            "reasoning_replay_dropped_blocks".to_string(),
            Value::from(self.dropped_blocks),
        );
        if !self.dropped_types.is_empty() {
            map.insert(
                "reasoning_replay_dropped_types".to_string(),
                Value::from(self.dropped_types.clone()),
            );
        }
        map
    }

    /// The additive `provider_request` fields of a send: the blocks a send-time
    /// drop removed, and the blocks a loaded session could not replay. Counts
    /// and counted types only. Both pairs of fields are always written, even at
    /// zero, so a reader can tell "none" from "this build did not say".
    pub(crate) fn send_additions(&self, unsaved_blocks: usize) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert(
            "reasoning_replay_send_dropped_blocks".to_string(),
            Value::from(self.dropped_blocks),
        );
        map.insert(
            "reasoning_replay_send_dropped_types".to_string(),
            Value::from(self.dropped_types.clone()),
        );
        map.insert(
            "reasoning_replay_unsaved_blocks".to_string(),
            Value::from(unsaved_blocks),
        );
        if self.dropped_blocks == 0 && unsaved_blocks == 0 {
            // Nothing was dropped and nothing was lost: the two pairs above are
            // the zeros, so no other field is added.
            return map;
        }
        map.insert(
            "reasoning_replay_send_dropped_blocks".to_string(),
            Value::from(self.dropped_blocks),
        );
        map.insert(
            "reasoning_replay_send_dropped_types".to_string(),
            Value::from(self.dropped_types.clone()),
        );
        map
    }

    /// The additive `provider_request` field for the blocks compaction dropped
    /// whole before it removed any tool-call history (Issue #1184), or none when
    /// nothing was dropped. Only a replaying send reports it, and only at a
    /// count of one or more, so a send that never compacted reasoning is exactly
    /// the event it was. The value is a count; no block text is carried.
    pub(crate) fn compacted_blocks_addition(compacted_blocks: usize) -> Map<String, Value> {
        let mut map = Map::new();
        if compacted_blocks > 0 {
            map.insert(
                COMPACTED_BLOCKS_KEY.to_string(),
                Value::from(compacted_blocks),
            );
        }
        map
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The existing free-value scrub, driven by one registered fake value.
    fn scrub(value: &mut Value) {
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register("fake-reasoning-secret-1103");
        catalog.scrub_value_free(value);
    }

    fn quoted_scrub(value: &mut Value) {
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register("fake-quote-secret");
        catalog.scrub_value_free(value);
    }

    fn message(reasoning: ReasoningCarry) -> crate::state::ConversationMessage {
        crate::state::ConversationMessage {
            role: "assistant".to_string(),
            content: "c".to_string(),
            name: None,
            tool_call_id: None,
            tool_calls: Vec::new(),
            measured_sizes: Vec::new(),
            refusal: None,
            reasoning,
            reasoning_unsaved_blocks: 0,
        }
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
    fn env_override_is_absent_only_when_unset_or_exactly_empty() {
        use std::ffi::OsStr;

        assert_eq!(env_override_from(None), None);
        assert_eq!(env_override_from(Some(OsStr::new(""))), None);
        for raw in ["   ", "\t", "0", "false", "off", "no", "maybe"] {
            assert_eq!(
                env_override_from(Some(OsStr::new(raw))),
                Some(false),
                "{raw:?} wins and is off"
            );
        }
        for raw in ["1", "true", "ON", " yes "] {
            assert_eq!(
                env_override_from(Some(OsStr::new(raw))),
                Some(true),
                "{raw:?} wins and is on"
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let raw = OsStr::from_bytes(&[0xFF]);
            assert_eq!(env_override_from(Some(raw)), Some(false));
        }
    }

    #[test]
    fn details_keep_their_raw_text_and_order() {
        // Non-canonical on purpose: spacing, a tab, and an escape.
        let first = "{ \"type\" : \"reasoning.text\",\t\"text\":\"a\\u0041\" }";
        let second = r#"{"data":"opaque","type":"reasoning.encrypted"}"#;
        let body = format!(
            r#"{{"choices":[{{"message":{{"content":"c","reasoning_details":[{first},{second}],"reasoning":"ignored"}}}}]}}"#
        );
        let carry = carry_from_body(&body);
        let Some(ReasoningShape::Details(blocks)) = &carry.shape else {
            panic!("details expected");
        };
        assert_eq!(blocks[0].text(), first, "the raw bytes, not the parse");
        assert_eq!(blocks[1].text(), second);
        assert_eq!(carry.bytes(), first.len() + second.len());
    }

    #[test]
    fn an_empty_details_array_does_not_fall_back() {
        let carry = carry_from_body(
            r#"{"choices":[{"message":{"reasoning_details":[],"reasoning":"r"}}]}"#,
        );
        assert!(carry.is_empty(), "{carry:?}");
    }

    #[test]
    fn a_bare_string_is_remembered_under_the_name_it_came_by() {
        for key in STRING_KEYS {
            let mut parsed = json!({"content": "c"});
            parsed[key] = json!("the string");
            let carry = carry_from_message(&parsed);
            assert_eq!(
                carry.shape,
                Some(ReasoningShape::Text {
                    field: key.to_string(),
                    text: "the string".to_string()
                }),
                "{key}"
            );
            // Counted as the JSON text that is sent, so a quote or escape counts
            // what the request carries.
            assert_eq!(
                carry.bytes(),
                serde_json::to_string("the string").unwrap().len()
            );
        }
        assert!(carry_from_message(&json!({"reasoning": ""})).is_empty());
        assert!(carry_from_body("not json").is_empty());
        assert!(carry_from_body(r#"{"choices":[]}"#).is_empty());
    }

    #[test]
    fn a_quoted_fallback_string_counts_its_encoded_length() {
        let carry = carry_from_message(&json!({"reasoning": "say \"hi\""}));
        assert_eq!(
            carry.bytes(),
            serde_json::to_string("say \"hi\"").unwrap().len()
        );
        assert!(carry.bytes() > "say \"hi\"".len());
    }

    #[test]
    fn a_block_the_scrub_would_change_is_dropped_and_counted_by_known_type() {
        let body = r#"{"choices":[{"message":{"reasoning_details":[
            {"type":"reasoning.text","text":"safe"},
            {"type":"reasoning.text","text":"fake-reasoning-secret-1103"},
            {"type":"vendor.Custom","text":"fake-reasoning-secret-1103"}
        ]}}]}"#;
        let (kept, record) = ReplayRecord::of_scrubbed(&carry_from_body(body), &scrub);
        assert_eq!(record.replayed_blocks, 1);
        assert_eq!(record.dropped_blocks, 2);
        assert_eq!(record.dropped_types, vec!["reasoning.text", UNKNOWN_TYPE]);
        // A free-form type never appears; only the classified names do.
        assert!(!format!("{record:?}").contains("vendor.Custom"));
        assert!(!format!("{kept:?}").contains("fake-reasoning-secret-1103"));
    }

    #[test]
    fn a_quoted_registered_value_inside_a_block_drops_it() {
        let body = json!({"choices":[{"message":{"reasoning_details":[
            {"type":"reasoning.text","text":"say \"fake-quote-secret\" loudly"}
        ]}}]})
        .to_string();
        let (kept, record) = ReplayRecord::of_scrubbed(&carry_from_body(&body), &quoted_scrub);
        assert!(kept.is_empty());
        assert_eq!(record.dropped_types, vec!["reasoning.text"]);
    }

    #[test]
    fn the_splice_reproduces_the_raw_block_bytes_exactly() {
        let raw = "{ \"type\" : \"reasoning.text\",\t\"text\":\"a\\u0041\" }";
        let carry = ReasoningCarry {
            shape: Some(ReasoningShape::Details(vec![
                RawBlock::from_json_text(raw).unwrap(),
            ])),
        };
        let plain = json!({"role": "assistant", "content": "c"});
        let body = json!({"model": "m", "messages": [plain]});
        let bytes = splice_reasoning_when(&body, &[message(carry)], true).expect("a carry");
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains(raw), "the block is sent as received: {text}");
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["messages"][0]["reasoning_details"][0]["text"], "aA");
        assert_eq!(parsed["model"], "m", "the other members are kept");
    }

    #[test]
    fn a_string_shape_goes_back_under_its_own_member() {
        let carry = ReasoningCarry {
            shape: Some(ReasoningShape::Text {
                field: "reasoning_content".to_string(),
                text: "think".to_string(),
            }),
        };
        let body = json!({"messages": [{"role": "assistant", "content": "c"}]});
        let text =
            String::from_utf8(splice_reasoning_when(&body, &[message(carry)], true).unwrap())
                .unwrap();
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["messages"][0]["reasoning_content"], "think");
        assert!(parsed["messages"][0].get(DETAILS_KEY).is_none());
    }

    #[test]
    fn a_body_without_a_carry_is_not_spliced() {
        let body = json!({"model": "m", "messages": [{"role": "user", "content": "hello"}]});
        assert!(
            splice_reasoning_when(
                &body,
                &[crate::state::ConversationMessage::user("hello")],
                true
            )
            .is_none()
        );
    }

    #[test]
    fn a_text_blocks_scrubbed_value_is_detected() {
        let raw = r#"{"type":"reasoning.text","text":"synthetic thinking fake-reasoning-secret-1103","format":"unknown"}"#;
        let carry = ReasoningCarry {
            shape: Some(ReasoningShape::Details(vec![
                RawBlock::from_json_text(raw).unwrap(),
            ])),
        };
        let scrub = |value: &mut Value| {
            let mut catalog = crate::sensitive_data::SecretCatalog::new();
            catalog.register("fake-reasoning-secret-1103");
            catalog.scrub_value_free(value);
        };
        assert!(carry.shape.as_ref().is_some());
        let (kept, record) = ReplayRecord::of_scrubbed(&carry, &scrub);
        assert!(kept.is_empty(), "the block is dropped");
        assert_eq!(record.dropped_blocks, 1);
    }

    #[test]
    fn a_repeated_member_name_drops_the_block_whole() {
        // A strict decode keeps the last `text`; the secret sits in the first, so
        // the decoded probe would look clean while the raw text still carried it.
        let raw = r#"{"type":"reasoning.text","text":"fake-reasoning-secret-1103","text":"safe"}"#;
        let carry = ReasoningCarry {
            shape: Some(ReasoningShape::Details(vec![
                RawBlock::from_json_text(raw).unwrap(),
            ])),
        };
        let scrub = |value: &mut Value| {
            let mut catalog = crate::sensitive_data::SecretCatalog::new();
            catalog.register("fake-reasoning-secret-1103");
            catalog.scrub_value_free(value);
        };
        let (kept, record) = ReplayRecord::of_scrubbed(&carry, &scrub);
        assert!(kept.is_empty(), "a repeated key drops the block whole");
        assert_eq!(record.dropped_blocks, 1);
        assert_eq!(record.dropped_types, vec!["reasoning.text"]);
    }

    #[test]
    fn a_known_type_that_a_value_would_rewrite_is_unknown() {
        let raw = r#"{"type":"reasoning.text","text":"safe"}"#;
        let carry = ReasoningCarry {
            shape: Some(ReasoningShape::Details(vec![
                RawBlock::from_json_text(raw).unwrap(),
            ])),
        };
        // A value equal to the type name itself: the name must not surface.
        let scrub = |value: &mut Value| {
            let mut catalog = crate::sensitive_data::SecretCatalog::new();
            catalog.register("reasoning.text");
            catalog.scrub_value_free(value);
        };
        let (_, record) = ReplayRecord::of_scrubbed(&carry, &scrub);
        assert_eq!(record.dropped_types, vec![UNKNOWN_TYPE]);
        assert!(!format!("{record:?}").contains("redacted"));
        assert!(!format!("{record:?}").contains("reasoning.text"));
    }

    #[test]
    fn an_assistant_message_is_always_empty_until_a_caller_attaches() {
        // `ConversationMessage::assistant` never carries reasoning: not for the
        // reply, and not for an unrelated message with the same content and the
        // same call id. Only the site that stores a reply attaches the outcome's
        // carry explicitly (Issue #1103 (1)).
        let call = crate::state::ToolCall {
            id: "call-same-id".to_string(),
            name: "Read".to_string(),
            arguments: json!({"path": "notes.md"}),
        };
        let mut message =
            crate::state::ConversationMessage::assistant("same content", vec![call.clone()]);
        assert!(message.reasoning.is_empty());
        // Even handed a carry directly, the plain constructor is the empty one.
        message.reasoning = Default::default();
        assert!(message.reasoning.is_empty());
        let unrelated = crate::state::ConversationMessage::assistant("same content", vec![call]);
        assert!(unrelated.reasoning.is_empty());
    }

    #[test]
    fn the_four_repeated_and_non_array_shapes_do_not_fall_back() {
        // Each candidate member is its own Absent / Once / Repeated, and a
        // repeated or non-array one never lends its decision to a fallback.
        let cases = [
            // Two `reasoning_details`, one holding nothing to replay.
            r#"{"choices":[{"message":{"reasoning_details":null,"reasoning_details":null,"reasoning":"r"}}]}"#,
            // Two `reasoning_details`, the second an array with a block.
            r#"{"choices":[{"message":{"reasoning_details":null,"reasoning_details":[{"type":"reasoning.text","text":"t"}],"reasoning":"r"}}]}"#,
            // A single, non-array `reasoning_details`.
            r#"{"choices":[{"message":{"reasoning_details":"not-an-array","reasoning":"r"}}]}"#,
            // The fallback member itself repeated.
            r#"{"choices":[{"message":{"reasoning":"a","reasoning":"r"}}]}"#,
        ];
        for body in cases {
            assert!(
                carry_from_body(body).is_empty(),
                "no fallback and nothing replayed for {body}"
            );
        }
        // The paired positive: one array member, once, is still replayed.
        let ok = r#"{"choices":[{"message":{"reasoning_details":[{"type":"reasoning.text","text":"t"}],"reasoning":"r"}}]}"#;
        assert!(!carry_from_body(ok).is_empty());
    }

    #[test]
    fn a_dropped_fallback_string_is_counted_by_a_known_or_unknown_type() {
        // A fallback string that a value would rewrite is dropped, and its
        // recorded type is the fixed reasoning.text, never a marker or a
        // free-form type (Issue #1103 (6)).
        let carry = ReasoningCarry {
            shape: Some(ReasoningShape::Text {
                field: "reasoning".to_string(),
                text: "fake-reasoning-secret-1103".to_string(),
            }),
        };
        let scrub = |value: &mut Value| {
            let mut catalog = crate::sensitive_data::SecretCatalog::new();
            catalog.register("fake-reasoning-secret-1103");
            catalog.scrub_value_free(value);
        };
        let (kept, record) = ReplayRecord::of_scrubbed(&carry, &scrub);
        assert!(kept.is_empty());
        assert_eq!(record.dropped_types, vec!["reasoning.text"]);
        assert!(!format!("{record:?}").contains("redacted"));
        assert!(!format!("{record:?}").contains("fake-reasoning-secret-1103"));
    }

    #[test]
    fn a_present_but_null_details_does_not_fall_back() {
        let carry = carry_from_body(
            r#"{"choices":[{"message":{"reasoning_details":null,"reasoning":"r"}}]}"#,
        );
        assert!(carry.is_empty(), "{carry:?}");
    }

    #[test]
    fn the_splice_writes_one_messages_member() {
        let raw = r#"{"type":"reasoning.text","text":"t"}"#;
        let carry = ReasoningCarry {
            shape: Some(ReasoningShape::Details(vec![
                RawBlock::from_json_text(raw).unwrap(),
            ])),
        };
        let body = json!({"model": "m", "messages": [{"role": "assistant", "content": "c"}]});
        let text =
            String::from_utf8(splice_reasoning_when(&body, &[message(carry)], true).unwrap())
                .unwrap();
        assert_eq!(text.matches("\"messages\"").count(), 1, "{text}");
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["messages"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_fallback_dropped_type_equal_to_a_value_is_unknown() {
        // A value equal to the fixed type name: the recorded type must not be a
        // redaction marker or the name itself (Issue #1103 (6)).
        let carry = ReasoningCarry {
            shape: Some(ReasoningShape::Text {
                field: "reasoning".to_string(),
                text: "fake-reasoning-secret-1103".to_string(),
            }),
        };
        let scrub = |value: &mut Value| {
            let mut catalog = crate::sensitive_data::SecretCatalog::new();
            let _ = catalog.register_credential("FAKE", "reasoning.text");
            catalog.register("fake-reasoning-secret-1103");
            catalog.scrub_value_free(value);
        };
        let (kept, record) = ReplayRecord::of_scrubbed(&carry, &scrub);
        assert!(kept.is_empty());
        assert_eq!(record.dropped_types, vec![UNKNOWN_TYPE]);
        assert!(!format!("{record:?}").contains("redacted"));
        assert!(!format!("{record:?}").contains("reasoning.text"));
    }

    #[test]
    fn the_six_field_names_keep_their_names_and_their_values_still_scrub() {
        // The names are per-event schema keys only, never fixed identifiers:
        // a configuration value equal to one of them is an ordinary value, not a
        // reserved word, so it must still be masked (Issue #1103 (5), #1096).
        // Each name is protected only in the event that owns it (Issue #1128):
        // the three reply-time counts in `provider_response`, and the send-time
        // counts in `provider_request`, including the compaction count
        // (Issue #1184).
        //
        // This test is self-contained on its own thread: it sets only the
        // thread-local current scope, writes to its own temporary JSONL, and
        // restores the thread-local scope it found. It never registers into the
        // process-wide path registry and never clears it, so it neither disturbs
        // nor depends on a concurrent test that owns that registry.
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let previous = crate::sensitive_data::current();

        for (event, name) in [
            ("provider_response", "reasoning_replay_blocks"),
            ("provider_response", "reasoning_replay_dropped_blocks"),
            ("provider_response", "reasoning_replay_dropped_types"),
            ("provider_request", "reasoning_replay_compacted_blocks"),
            ("provider_request", "reasoning_replay_send_dropped_blocks"),
            ("provider_request", "reasoning_replay_send_dropped_types"),
            ("provider_request", "reasoning_replay_unsaved_blocks"),
        ] {
            // The plain registration and the forced registration are tried in
            // their own catalogs, so one cannot hide the other's failure.
            for forced in [false, true] {
                let mut catalog = crate::sensitive_data::SecretCatalog::new();
                if forced {
                    catalog.register(name);
                } else {
                    catalog
                        .register_plain(name)
                        .expect("not a reserved identifier");
                }
                // Only this thread's current scope; the registry is untouched.
                crate::sensitive_data::set_current(Some(
                    crate::sensitive_data::RedactionContext::from_catalog(catalog),
                ));

                crate::eval_events::emit(
                    Some(&events),
                    serde_json::json!({
                        "event": event,
                        name: 7,
                        "other_field": name,
                        "array": [name],
                        "free_text": format!("echo {name}"),
                        "action": name,
                    }),
                );

                let line = std::fs::read_to_string(&events)
                    .unwrap_or_default()
                    .lines()
                    .last()
                    .map(|line| serde_json::from_str::<Value>(line).unwrap())
                    .expect("an event line");
                let why = if forced { "forced" } else { "plain" };
                // The field keeps its name and its number.
                assert_eq!(line[name], 7, "{name} ({why}) keeps its name");
                // The same string, in a value, an array element, free text, and
                // an existing fixed field's value, still scrubs. Only the field's
                // own name may remain; every value that held the string is masked.
                assert_eq!(
                    line["other_field"], "<redacted>",
                    "{name} ({why}) in a value"
                );
                assert_eq!(
                    line["array"][0], "<redacted>",
                    "{name} ({why}) in an array element"
                );
                assert_eq!(
                    line["free_text"], "echo <redacted>",
                    "{name} ({why}) is masked inside free text"
                );
                assert_eq!(
                    line["action"], "<redacted>",
                    "{name} ({why}) in an existing field"
                );
            }
        }

        // Restore only the thread-local scope this test found.
        crate::sensitive_data::set_current(previous);
    }

    #[test]
    fn the_response_record_names_counts_and_counted_types_only() {
        let record = ReplayRecord {
            replayed_blocks: 2,
            dropped_blocks: 1,
            dropped_types: vec!["reasoning.encrypted".to_string()],
        };
        let additions = record.response_additions();
        assert_eq!(additions["reasoning_replay_blocks"], 2);
        assert_eq!(additions["reasoning_replay_dropped_blocks"], 1);
        assert_eq!(
            additions["reasoning_replay_dropped_types"],
            json!(["reasoning.encrypted"])
        );
        assert!(ReplayRecord::default().response_additions().is_empty());
    }

    #[test]
    fn the_send_record_names_counts_and_counted_types_only() {
        let sent = ReplayRecord {
            replayed_blocks: 0,
            dropped_blocks: 1,
            dropped_types: vec![UNKNOWN_TYPE.to_string()],
        };
        let additions = sent.send_additions(0);
        assert_eq!(additions["reasoning_replay_send_dropped_blocks"], 1);
        assert_eq!(
            additions["reasoning_replay_send_dropped_types"],
            json!([UNKNOWN_TYPE])
        );
        // Both pairs are always written so a zero is a fact, not an omission.
        let none = ReplayRecord::default().send_additions(0);
        assert_eq!(none["reasoning_replay_send_dropped_blocks"], 0);
        assert_eq!(none["reasoning_replay_unsaved_blocks"], 0);
        assert_eq!(none["reasoning_replay_send_dropped_types"], json!([]));

        // A loaded session's unreplayable count is reported with the send, never
        // its text.
        let loaded = ReplayRecord::default().send_additions(3);
        assert_eq!(loaded["reasoning_replay_unsaved_blocks"], 3);
        assert!(loaded.contains_key("reasoning_replay_send_dropped_blocks"));
    }

    #[test]
    fn the_compacted_blocks_addition_appears_only_at_one_or_more() {
        // Issue #1184: nothing cleared adds no field, so a send that never
        // compacted reasoning keeps the request event of before this change.
        assert!(ReplayRecord::compacted_blocks_addition(0).is_empty());
        let one = ReplayRecord::compacted_blocks_addition(3);
        assert_eq!(one[COMPACTED_BLOCKS_KEY], 3);
        assert_eq!(one.len(), 1, "only the count is added");
    }

    #[test]
    fn a_plain_text_carry_is_clearable_and_an_encrypted_or_signed_one_is_not() {
        let plain = ReasoningCarry {
            shape: Some(ReasoningShape::Details(vec![
                RawBlock::from_json_text(r#"{"type":"reasoning.text","text":"a"}"#).unwrap(),
                RawBlock::from_json_text(r#"{"type":"reasoning.text","text":"b"}"#).unwrap(),
            ])),
        };
        assert_eq!(plain.clearable_blocks(), Some(2));
        let encrypted = ReasoningCarry {
            shape: Some(ReasoningShape::Details(vec![
                RawBlock::from_json_text(r#"{"type":"reasoning.encrypted","data":"x"}"#).unwrap(),
            ])),
        };
        assert_eq!(encrypted.clearable_blocks(), None);
        let signed = ReasoningCarry {
            shape: Some(ReasoningShape::Details(vec![
                RawBlock::from_json_text(r#"{"type":"reasoning.text","text":"a","signature":"s"}"#)
                    .unwrap(),
            ])),
        };
        assert_eq!(signed.clearable_blocks(), None);
        let unknown = ReasoningCarry {
            shape: Some(ReasoningShape::Details(vec![
                RawBlock::from_json_text(r#"{"type":"vendor.custom","text":"a"}"#).unwrap(),
            ])),
        };
        assert_eq!(unknown.clearable_blocks(), None);
        // A bare string has no such member and is clearable; nothing carried is
        // trivially clearable.
        let string = ReasoningCarry {
            shape: Some(ReasoningShape::Text {
                field: "reasoning".to_string(),
                text: "t".to_string(),
            }),
        };
        assert_eq!(string.clearable_blocks(), Some(1));
        assert_eq!(ReasoningCarry::default().clearable_blocks(), Some(0));
    }

    #[test]
    fn clearing_a_carry_whole_keeps_only_its_count_and_never_rewrites_text() {
        let mut carry = ReasoningCarry {
            shape: Some(ReasoningShape::Details(vec![
                RawBlock::from_json_text(r#"{"type":"reasoning.text","text":"a"}"#).unwrap(),
                RawBlock::from_json_text(r#"{"type":"reasoning.text","text":"b"}"#).unwrap(),
            ])),
        };
        assert_eq!(carry.shape.as_ref().map(ReasoningShape::blocks), Some(2));
        assert_eq!(
            carry.bytes(),
            r#"{"type":"reasoning.text","text":"a"}"#.len()
                + r#"{"type":"reasoning.text","text":"b"}"#.len()
        );
        assert_eq!(carry.clear_whole(), 2);
        // The carry now holds only the count, replays nothing, and costs nothing.
        assert_eq!(carry.compacted_blocks(), 2);
        assert_eq!(carry.shape.as_ref().map(ReasoningShape::blocks), Some(0));
        assert_eq!(carry.bytes(), 0);
        // Clearing again drops nothing and keeps the same count: idempotent.
        assert_eq!(carry.clear_whole(), 0);
        assert_eq!(carry.compacted_blocks(), 2);
        // A string carry clears to a count of one.
        let mut string = ReasoningCarry {
            shape: Some(ReasoningShape::Text {
                field: "reasoning".to_string(),
                text: "t".to_string(),
            }),
        };
        assert_eq!(string.clear_whole(), 1);
        assert_eq!(string.compacted_blocks(), 1);
    }

    #[test]
    fn a_compaction_marker_is_not_spliced_and_survives_the_scrub() {
        // A marker holds no block, so it adds no member to the body.
        let marker = ReasoningCarry {
            shape: Some(ReasoningShape::Compacted(2)),
        };
        let body = json!({"model": "m", "messages": [{"role": "assistant", "content": "c"}]});
        assert!(splice_reasoning_when(&body, &[message(marker.clone())], true).is_none());
        // And the scrub keeps it, so the send can still report its count.
        let (kept, dropped) = without_scrubbed_blocks(&marker, &scrub);
        assert!(dropped.is_empty(), "a marker drops no block");
        assert_eq!(kept.compacted_blocks(), 2);
    }
}
