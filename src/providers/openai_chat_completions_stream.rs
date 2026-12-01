//! The SSE assembly of a `ChatCompletions` reply (Issue #1142).
//!
//! This is a leaf: it never sends, fires no event, reads no clock, and depends
//! on neither `eval_events` nor an HTTP client. It takes one SSE reply as a
//! [`Read`] stream and rebuilds the `(AssistantReply, ProviderResponseMetadata)`
//! the non-streaming body parse builds, so a caller upstream cannot tell the
//! transports apart but for the chunks the stream additionally hands it.
//!
//! The transport (connect, retry, cancel, the events) belongs to
//! `lm_studio::chat_stream`; this module only reads and assembles.
//!
//! Which fragment wins:
//!
//! - `delta.content`: joined in arrival order; each non-empty piece is one
//!   [`Frame::Content`].
//! - `delta.reasoning_details`: as `reasoning_replay`, its presence alone stops
//!   the string fallback, even when it is an empty array or `null`. The
//!   complete blocks, in order, each as the exact JSON text it arrived as, are
//!   kept; an incremental fragment that is not a value is dropped. The blocks
//!   are then judged at the same `reasoning_replay` boundary as the body parse.
//! - `delta.reasoning` / `delta.reasoning_content`: only when no chunk carried
//!   `reasoning_details`; the higher-priority name that supplied a non-empty
//!   piece is the one kept, as `reasoning_replay` searches them.
//! - `delta.tool_calls`: `id`, `function.name` and `function.arguments` are
//!   joined by `index` from every fragment that carries them, then parsed once
//!   by the same `parse_tool_call` the body parse uses.
//! - the top-level envelope ids, the last `usage` (its raw text kept so `cost`
//!   is read as [`BilledCostUsd`] from its own token, never through an `f64`),
//!   and `choices[0].finish_reason` / `native_finish_reason`.
//!
//! Every `data:` text faces the G2 envelope rule before any of its fields are
//! read: a chunk that repeats a member name is refused.

use std::io::Read;

use serde_json::{Map, Value};

use crate::providers::reasoning_replay::{
    self as replay, RawBlock, ReasoningCarry, ReasoningShape, ReplayRecord,
};
use crate::providers::{AssistantReply, ProviderResponseMetadata};
use crate::tools::profile_tools::schema::invocation;

use super::openai_chat_completions;
use super::streaming::{SseOutcome, StreamControl, read_sse_with_done};

/// A fixed message, safe for an event: the provider's own error text is never
/// put into it, so no secret it carries reaches the redaction boundary unproven.
const INLINE_ERROR: &str = "OpenAI-compatible stream failed with an inline error";

/// A reply that reached `[DONE]` but never carried a usable choice: an empty
/// success would hide it, so it is a failure and no `provider_response` is kept.
const NO_CHOICE: &str = "OpenAI-compatible stream carried no choices";

/// The prefix of the one error [`read_stream`] returns when the reply was cut
/// before its `[DONE]` marker. Every other error a reply that reached the end
/// can return is a chunk it read whole, such as an argument the provider cut
/// off, which keeps its own type.
const CUT_BEFORE_DONE: &str = "OpenAI-compatible stream ended without [DONE]";

/// The fixed prefix of the terminal error a stream that had already delivered
/// content then cut, failed inline, or hit the deadline returns. It is the
/// same [`super::streaming::after_first_chunk`] the other transports use, so
/// the callers above stop retrying it.
const RECEIVED_THEN_FAILED: &str = "provider stream failed after partial output:";

/// The furthest nesting the G2 pre-check reads. A chunk deeper than this is
/// refused before any field is read, so a deep, small body cannot reach the
/// recursive decoder without a bound.
const ENVELOPE_DEPTH: usize = 128;

/// The G2 envelope rule for one stream chunk. A chunk that repeats a member
/// name, or nests deeper than [`ENVELOPE_DEPTH`], is refused here before any
/// field of it is read, so a repeated key can never be folded into one value
/// and a deep body never reaches the decoder unbounded. A schema session's own
/// check (`invocation::envelope_is_clean`) also bounds the envelope, so it is
/// applied on top and can only refuse more.
fn clean_envelope(data: &str) -> bool {
    !raw_json_repeats_a_key(data) && invocation::envelope_is_clean(data)
}

/// Whether any object in `data` repeats a member name or nests past
/// [`ENVELOPE_DEPTH`], the strict decode's own rule with a finite depth.
fn raw_json_repeats_a_key(data: &str) -> bool {
    use crate::tools::profile_tools::schema::raw_json::{self, DecodeError, DecodeLimits};
    matches!(
        raw_json::decode(
            data,
            DecodeLimits {
                bytes: usize::MAX,
                depth: ENVELOPE_DEPTH,
                elements: usize::MAX,
                lossless_numbers: false,
            },
        ),
        Err(DecodeError::DuplicateKey | DecodeError::TooDeep)
    )
}

/// What one chunk is, once read.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Chunk {
    /// The chunk carried nothing worth delivering.
    Quiet,
    /// The chunk carried this frame.
    Deliver(Frame),
    /// The `[DONE]` marker; nothing more follows.
    Done,
}

/// What one chunk asks the caller to hand `on_chunk`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Frame {
    /// Content text, in arrival order.
    Content(String),
    /// A thought or a tool-call fragment: deliver the empty string, so the
    /// caller's `delivered` and its progress stay honest without a thought
    /// text ever reaching a screen.
    Progress,
}

/// The reply assembled from one SSE stream.
#[derive(Debug)]
pub(crate) struct StreamedReply {
    pub(crate) reply: AssistantReply,
    pub(crate) metadata: ProviderResponseMetadata,
    /// The scrubbed carry of the joined reasoning, for the turn's message.
    pub(crate) reasoning: Option<ReasoningCarry>,
    pub(crate) replay: ReplayRecord,
    /// The first chunk of the stream that carried a top-level `provider`, for
    /// the OpenRouter observation, kept as its own minimal body; empty when
    /// none did.
    pub(crate) observed_provider_chunk: String,
    /// The last chunk that carried a `usage` object, for the OpenRouter
    /// observation; empty when none did.
    pub(crate) observed_usage_chunk: String,
}

impl StreamedReply {
    /// The body the OpenRouter observation reads. It prefers the chunk that
    /// reported the provider, which some providers send only early, and falls
    /// back to the one that reported the usage, or to an empty object.
    pub(crate) fn observed_body(&self) -> &str {
        if !self.observed_provider_chunk.is_empty() {
            &self.observed_provider_chunk
        } else if !self.observed_usage_chunk.is_empty() {
            &self.observed_usage_chunk
        } else {
            "{}"
        }
    }

    /// The exact JSON text of each `reasoning_details` block, for a byte check
    /// in a test.
    #[cfg(test)]
    pub(crate) fn block_texts(&self) -> Vec<String> {
        match self
            .reasoning
            .as_ref()
            .and_then(|carry| carry.shape.as_ref())
        {
            Some(ReasoningShape::Details(blocks)) => blocks
                .iter()
                .map(|block| block.text().to_string())
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The scrubbed reasoning of this reply, taken once by the caller that
    /// stores the reply's assistant message.
    pub(crate) fn take_reasoning(&mut self) -> Option<ReasoningCarry> {
        self.reasoning.take()
    }
}

#[derive(Default)]
struct PendingCall {
    id: String,
    name: String,
    arguments: String,
}

/// What has been received so far, which decides whether a later failure is a
/// quiet pre-content failure (retryable) or a terminal one.
#[derive(Debug, Default)]
struct Received {
    /// Content, a thought, or a tool-call fragment has arrived.
    chunks: bool,
    /// A chunk carried a usable choice, so this is a real reply in progress.
    choice: bool,
}

impl Received {
    /// The terminal decision for a failure seen now: content received before it
    /// means the stream is past its retryable point.
    fn terminal_with(&self, err: anyhow::Error) -> anyhow::Error {
        if self.chunks {
            anyhow::anyhow!("{RECEIVED_THEN_FAILED} {err:#}")
        } else {
            err
        }
    }
}

#[derive(Default)]
struct Assembler {
    content: String,
    /// `reasoning_details` was present on some chunk: alone it stops the string
    /// fallback, whether or not it held a block.
    details_seen: bool,
    /// Every `reasoning_details` block received, with its `index` when it had
    /// one. At `finish`, an index seen more than once is a fragment pair and is
    /// dropped whole, and each dropped piece is counted.
    details: Vec<(Option<u64>, RawBlock)>,
    /// The highest-priority string member seen so far, and its text. The first
    /// of `reasoning` then `reasoning_content` that arrives wins for good.
    string_field: Option<&'static str>,
    string_text: String,
    envelope: Map<String, Value>,
    usage_raw: Option<String>,
    provider_raw: Option<String>,
    finish_reason: Option<String>,
    native_finish_reason: Option<String>,
    calls: std::collections::BTreeMap<u64, PendingCall>,
    seen_done: bool,
    received: Received,
}

/// Read and assemble one SSE reply while it arrives. `scrub` is the run's
/// free-value scrub, the same one the body parse uses on its own reasoning.
/// `on_chunk` is told each [`Frame`] worth delivering, at the moment its chunk
/// is read, so a caller sees the first chunk without waiting for the body.
///
/// A failure after content was received is returned marked with
/// [`RECEIVED_THEN_FAILED`], so the transport can classify it as terminal; a
/// failure before any content is returned as it is, for the transport's own
/// pre-first-chunk retry. A reply that reached `[DONE]` without a usable choice
/// is [`NO_CHOICE`], a failure and not an empty success.
pub(crate) fn read_stream<R: Read>(
    reader: R,
    scrub: &dyn Fn(&mut Value),
    on_chunk: &mut dyn FnMut(Frame) -> anyhow::Result<()>,
) -> anyhow::Result<StreamedReply> {
    let mut assembler = Assembler::default();
    let mut assemble_error: Option<anyhow::Error> = None;
    let outcome: SseOutcome = match read_sse_with_done(reader, |data| match assembler.push(data) {
        Ok(Chunk::Deliver(frame)) => {
            on_chunk(frame)?;
            Ok(StreamControl::Continue)
        }
        Ok(Chunk::Quiet) => Ok(StreamControl::Continue),
        Ok(Chunk::Done) => Ok(StreamControl::Stop),
        Err(err) => {
            assemble_error = Some(err);
            Ok(StreamControl::Stop)
        }
    }) {
        Ok(outcome) => outcome,
        // The read itself failed (a network error or the deadline) after some
        // content: terminal. Before it: handed back for the pre-chunk retry.
        Err(err) => {
            let received = assembler.received;
            return Err(received.terminal_with(err));
        }
    };
    if let Some(err) = assemble_error {
        let received = assembler.received;
        return Err(received.terminal_with(err));
    }
    // The marker is not delivered to `push` (the reader stops on it), so its
    // observation is what tells the reply it was carried to completion.
    assembler.seen_done |= outcome.done;
    if !assembler.seen_done {
        let received = assembler.received;
        return Err(received.terminal_with(anyhow::anyhow!("{CUT_BEFORE_DONE}")));
    }
    if !assembler.received.choice {
        anyhow::bail!("{NO_CHOICE}");
    }
    assembler.finish(scrub)
}

impl Assembler {
    /// One `data:` text. `Ok(Chunk::Deliver(frame))` to hand `frame` to the
    /// caller, `Ok(Chunk::Quiet)` for a chunk with nothing, `Ok(Chunk::Done)`
    /// for the marker, `Err` for a chunk that is not JSON, repeats a member
    /// name, or carries an inline `error`.
    fn push(&mut self, data: &str) -> anyhow::Result<Chunk> {
        if data.trim() == "[DONE]" {
            self.seen_done = true;
            return Ok(Chunk::Done);
        }
        // The G2 envelope rule first: no field is read before it, so a repeated
        // member is never folded into one value and a too-deep body is refused.
        if !clean_envelope(data) {
            anyhow::bail!("OpenAI-compatible stream chunk is not a clean envelope; refused");
        }
        let chunk: Value = serde_json::from_str(data).map_err(|error| {
            anyhow::anyhow!("OpenAI-compatible stream chunk is not JSON: {error}")
        })?;
        // An inline error is failed with a fixed message; the provider's text
        // is not repeated, so nothing it carries is emitted unproven.
        if chunk.get("error").is_some() {
            anyhow::bail!(INLINE_ERROR);
        }
        self.collect_envelope(&chunk);
        if chunk.get("usage").is_some() {
            self.usage_raw = Some(data.to_string());
        }
        // The provider field some routers send early, kept as its own minimal
        // body for the observation.
        if self.provider_raw.is_none()
            && let Some(provider) = chunk.get("provider")
        {
            self.provider_raw = Some(
                serde_json::json!({"provider": provider, "choices": chunk.get("choices")})
                    .to_string(),
            );
        }
        let Some(choice) = chunk
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        else {
            return Ok(Chunk::Quiet);
        };
        // The finish reasons are the turn's metadata and come on a choice of
        // their own, often with no `delta` at all, so they are collected before
        // and independently of the "carries a choice" test below.
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish_reason = Some(reason.to_string());
        }
        if let Some(reason) = choice.get("native_finish_reason").and_then(Value::as_str) {
            self.native_finish_reason = Some(reason.to_string());
        }
        // A choice carries content only if its `delta` or `message` is an object
        // with a member. `[null]`, a bare scalar, `delta: null`, or `delta: {}`
        // is not a choice that delivered anything, so a reply of only those
        // (then `[DONE]`) is a failure, not an empty success.
        let delta = choice
            .get("delta")
            .and_then(Value::as_object)
            .filter(|delta| !delta.is_empty());
        let message = choice
            .get("message")
            .and_then(Value::as_object)
            .filter(|message| !message.is_empty());
        if delta.is_none() && message.is_none() {
            return Ok(Chunk::Quiet);
        }
        self.received.choice = true;
        let Some(delta) = choice.get("delta") else {
            return Ok(Chunk::Quiet);
        };
        let content = delta
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mut progress = self.collect_reasoning(data, delta);
        progress |= self.collect_tool_calls(delta)?;
        if !content.is_empty() {
            self.content.push_str(content);
            self.received.chunks = true;
            return Ok(Chunk::Deliver(Frame::Content(content.to_string())));
        }
        if progress {
            self.received.chunks = true;
            return Ok(Chunk::Deliver(Frame::Progress));
        }
        Ok(Chunk::Quiet)
    }

    fn collect_envelope(&mut self, chunk: &Value) {
        for key in [
            "id",
            "model",
            "system_fingerprint",
            "service_tier",
            "provider",
            "created",
        ] {
            if self.envelope.get(key).is_none()
                && let Some(value) = chunk.get(key)
            {
                self.envelope.insert(key.to_string(), value.clone());
            }
        }
    }

    /// The reasoning of one delta, whether it carried any, following the same
    /// priority across chunks as `reasoning_replay` does within one message:
    /// any `reasoning_details` stops the string fallback; of the two strings,
    /// `reasoning` outranks `reasoning_content`, so the first that supplies a
    /// non-empty piece is the one kept for the whole reply, in either order.
    fn collect_reasoning(&mut self, chunk: &str, delta: &Value) -> bool {
        if let Some(blocks) = replay::stream_details_blocks(chunk) {
            self.details_seen = true;
            self.details.extend(blocks);
            return true;
        }
        if self.details_seen {
            return false;
        }
        let mut carried = false;
        for field in replay::STRING_KEYS {
            let Some(text) = delta.get(field).and_then(Value::as_str) else {
                continue;
            };
            if text.is_empty() {
                continue;
            }
            match self.string_field {
                None => {
                    // No string member has been taken yet: this one wins.
                    self.string_field = Some(field);
                    self.string_text.push_str(text);
                    carried = true;
                }
                Some(chosen) if chosen == field => {
                    self.string_text.push_str(text);
                    carried = true;
                }
                // A lower-priority member after a higher one is ignored, and a
                // higher-priority member that arrives later replaces the lower
                // one it outranks (the later, higher-priority name wins, as the
                // body parse would have used it from the start).
                Some(chosen) => {
                    let rank = |name: &str| replay::STRING_KEYS.iter().position(|k| *k == name);
                    if rank(field) < rank(chosen) {
                        self.string_field = Some(field);
                        self.string_text.clear();
                        self.string_text.push_str(text);
                        carried = true;
                    }
                }
            }
        }
        carried
    }

    fn collect_tool_calls(&mut self, delta: &Value) -> anyhow::Result<bool> {
        let Some(fragments) = delta.get("tool_calls").and_then(Value::as_array) else {
            return Ok(false);
        };
        if fragments.is_empty() {
            return Ok(false);
        }
        for fragment in fragments {
            let index = fragment
                .get("index")
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    anyhow::anyhow!("OpenAI-compatible stream tool_call has no index")
                })?;
            let call = self.calls.entry(index).or_default();
            if let Some(id) = fragment.get("id").and_then(Value::as_str) {
                call.id.push_str(id);
            }
            let function = fragment.get("function");
            if let Some(name) = function
                .and_then(|function| function.get("name"))
                .and_then(Value::as_str)
            {
                call.name.push_str(name);
            }
            if let Some(arguments) = function
                .and_then(|function| function.get("arguments"))
                .and_then(Value::as_str)
            {
                call.arguments.push_str(arguments);
            }
        }
        Ok(true)
    }

    /// The completed reply, its reasoning scrubbed exactly as the body parse
    /// scrubs its own.
    fn finish(self, scrub: &dyn Fn(&mut Value)) -> anyhow::Result<StreamedReply> {
        let usage = self.usage_value();
        let completion_tokens = openai_chat_completions::completion_tokens(usage.as_ref());
        // As the body parse does before it reads any tool argument, so a turn
        // whose arguments then fail to parse still carries its cache write.
        let usage_raw = self.usage_raw.as_deref().unwrap_or("{}");
        crate::provider_call::note_cache_write(
            crate::providers::usage_observation::observe_chat_cache_write(usage_raw),
        );
        let mut tool_calls = Vec::with_capacity(self.calls.len());
        for (index, call) in self.calls {
            let name = if call.name.is_empty() {
                anyhow::bail!("OpenAI-compatible stream tool_call {index} has no name");
            } else {
                call.name
            };
            let value = serde_json::json!({
                "id": if call.id.is_empty() { Value::Null } else { Value::String(call.id) },
                "type": "function",
                "function": {"name": name, "arguments": call.arguments},
            });
            tool_calls.push(openai_chat_completions::parse_tool_call(
                &value,
                completion_tokens,
                // A repeated member is refused per chunk; a chunk whose top
                // level itself is not a clean envelope is the only remaining
                // envelope concern, and that is checked above.
                true,
            )?);
        }
        let reply = AssistantReply {
            content: self.content,
            tool_calls,
            prompt_tokens: openai_chat_completions::prompt_tokens(usage.as_ref()),
            completion_tokens,
        };
        let envelope = Value::Object(self.envelope.clone());
        let metadata = ProviderResponseMetadata {
            response_id: openai_chat_completions::optional_string(&envelope, "id"),
            model_id: openai_chat_completions::optional_string(&envelope, "model"),
            system_fingerprint: openai_chat_completions::optional_string(
                &envelope,
                "system_fingerprint",
            ),
            created_epoch: self.envelope.get("created").and_then(Value::as_i64),
            service_tier: openai_chat_completions::optional_string(&envelope, "service_tier"),
            cached_input_tokens: openai_chat_completions::cached_input_tokens(
                usage.as_ref(),
                reply.prompt_tokens,
            ),
            reasoning_tokens: openai_chat_completions::reasoning_tokens(
                usage.as_ref(),
                reply.completion_tokens,
            ),
            total_tokens: None,
            billed_cost_usd: openai_chat_completions::billed_cost_usd(usage_raw),
            finish_reason: self.finish_reason,
            native_finish_reason: self.native_finish_reason,
            cache_write: crate::providers::usage_observation::observe_chat_cache_write(usage_raw),
        };
        let (carry, fragment_types) = reasoning_carry(
            self.details_seen,
            &self.details,
            self.string_field,
            &self.string_text,
            scrub,
        );
        let (reasoning, record) = match carry {
            Some(carry) => {
                let (kept, record) = ReplayRecord::of_scrubbed(&carry, scrub);
                ((!kept.is_empty()).then_some(kept), record)
            }
            None => (None, ReplayRecord::default()),
        };
        let record = ReplayRecord {
            replayed_blocks: record.replayed_blocks,
            dropped_blocks: record.dropped_blocks + fragment_types.len(),
            dropped_types: record
                .dropped_types
                .into_iter()
                .chain(fragment_types)
                .collect(),
        };
        Ok(StreamedReply {
            reply,
            metadata,
            reasoning,
            replay: record,
            observed_provider_chunk: self.provider_raw.unwrap_or_default(),
            observed_usage_chunk: self.usage_raw.unwrap_or_default(),
        })
    }

    fn usage_value(&self) -> Option<Value> {
        let raw = self.usage_raw.as_deref()?;
        serde_json::from_str::<Value>(raw)
            .ok()
            .and_then(|body| body.get("usage").cloned())
    }
}

/// The joined reasoning, as `reasoning_replay` reads a message: the complete
/// `reasoning_details` blocks when any `reasoning_details` was present (an
/// empty one is no reasoning and does not fall back), otherwise the one string
/// member that supplied text. The second value is the counted type of each
/// piece dropped as a fragment.
///
/// An `index` that occurred more than once was sent in pieces. When every one
/// of its pieces is a `reasoning.text` increment, they are joined into the one
/// block the provider would have sent non-streamed; otherwise the index's
/// pieces are all dropped, each counted once, and nothing of that index is
/// carried. A block whose `index` occurred once is carried as received.
fn reasoning_carry(
    details_seen: bool,
    details: &[(Option<u64>, RawBlock)],
    field: Option<&'static str>,
    text: &str,
    scrub: &dyn Fn(&mut Value),
) -> (Option<ReasoningCarry>, Vec<String>) {
    if details_seen {
        let mut counts = std::collections::BTreeMap::<u64, usize>::new();
        for (index, _) in details {
            if let Some(index) = index {
                *counts.entry(*index).or_default() += 1;
            }
        }
        let mut pieces = std::collections::BTreeMap::<u64, Vec<&RawBlock>>::new();
        for (index, block) in details {
            if let Some(index) = index
                && counts[index] > 1
            {
                pieces.entry(*index).or_default().push(block);
            }
        }
        let mut kept = Vec::new();
        let mut emitted = std::collections::BTreeSet::<u64>::new();
        let mut dropped = Vec::new();
        for (index, block) in details {
            let Some(index) = index.filter(|index| counts[index] > 1) else {
                kept.push(block.clone());
                continue;
            };
            // One assembled block takes the place of its index's first piece,
            // so the carried blocks keep the order they started in.
            if !emitted.insert(index) {
                continue;
            }
            let group = &pieces[&index];
            match assembled_text_block(index, group) {
                Some(assembled) => kept.push(assembled),
                None => dropped.extend(group.iter().map(|piece| piece.counted_type(scrub))),
            }
        }
        let carry = (!kept.is_empty()).then_some(ReasoningCarry {
            shape: Some(ReasoningShape::Details(kept)),
        });
        return (carry, dropped);
    }
    let (Some(field), false) = (field, text.is_empty()) else {
        return (None, Vec::new());
    };
    (
        Some(ReasoningCarry {
            shape: Some(ReasoningShape::Text {
                field: field.to_string(),
                text: text.to_string(),
            }),
        }),
        Vec::new(),
    )
}

/// The one block the pieces of a repeated `index` make, when every piece is a
/// `reasoning.text` increment: the pieces' text joined in arrival order, in the
/// non-streamed key order `type`, `text`, `format`, `index`.
///
/// `None` when any piece carries another member (`id`, `signature`, `summary`,
/// `data`, …), another type, a `text` that is not a string, or a `format` that
/// is not a string or differs from another piece's. Nothing is guessed from a
/// shape the provider did not document.
fn assembled_text_block(index: u64, pieces: &[&RawBlock]) -> Option<RawBlock> {
    let mut text = String::new();
    let mut format: Option<String> = None;
    for piece in pieces {
        let Ok(Value::Object(members)) = serde_json::from_str::<Value>(piece.text()) else {
            return None;
        };
        if members
            .keys()
            .any(|key| !matches!(key.as_str(), "type" | "text" | "format" | "index"))
        {
            return None;
        }
        if members.get("type").and_then(Value::as_str) != Some("reasoning.text") {
            return None;
        }
        text.push_str(members.get("text")?.as_str()?);
        match members.get("format") {
            None => {}
            Some(Value::String(seen)) => match &format {
                None => format = Some(seen.clone()),
                Some(existing) if existing == seen => {}
                Some(_) => return None,
            },
            Some(_) => return None,
        }
    }
    let text = serde_json::to_string(&text).ok()?;
    let raw = match &format {
        Some(format) => format!(
            r#"{{"type":"reasoning.text","text":{text},"format":{},"index":{index}}}"#,
            serde_json::to_string(format).ok()?
        ),
        None => format!(r#"{{"type":"reasoning.text","text":{text},"index":{index}}}"#),
    };
    RawBlock::from_json_text(&raw)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use serde_json::{Value, json};

    use super::{Frame, read_stream};
    use crate::providers::reasoning_replay::{self as replay, ReasoningShape, ReplayRecord};

    /// Assemble one SSE reply from these `data:` payloads, collected in order,
    /// with the `[DONE]` marker last.
    fn assemble(payloads: &[&str]) -> anyhow::Result<(super::StreamedReply, Vec<String>)> {
        with_marker(payloads, true)
    }

    /// [`assemble`] without the marker, as a reply that was cut mid-stream.
    fn truncated(payloads: &[&str]) -> anyhow::Result<(super::StreamedReply, Vec<String>)> {
        with_marker(payloads, false)
    }

    fn with_marker(
        payloads: &[&str],
        done: bool,
    ) -> anyhow::Result<(super::StreamedReply, Vec<String>)> {
        let mut source = String::new();
        for payload in payloads {
            source.push_str("data: ");
            source.push_str(payload);
            source.push_str("\n\n");
        }
        if done {
            source.push_str("data: [DONE]\n\n");
        }
        let mut chunks = Vec::new();
        let parsed = read_stream(Cursor::new(source), &|_| {}, &mut |frame| {
            match frame {
                Frame::Content(text) => chunks.push(text),
                Frame::Progress => chunks.push(String::new()),
            }
            Ok(())
        })?;
        Ok((parsed, chunks))
    }

    #[test]
    fn content_is_joined_and_each_piece_is_one_chunk() {
        let (parsed, chunks) = assemble(&[
            r#"{"id":"c1","model":"m","choices":[{"delta":{"content":"Hel"}}]}"#,
            r#"{"choices":[{"delta":{"content":"lo"},"finish_reason":null}]}"#,
            r#"{"choices":[{"delta":{"content":""},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":2}}"#,
        ])
        .unwrap();
        assert_eq!(parsed.reply.content, "Hello");
        assert_eq!(chunks, ["Hel", "lo"]);
        assert_eq!(parsed.reply.prompt_tokens, Some(3));
        assert_eq!(parsed.reply.completion_tokens, Some(2));
        assert_eq!(parsed.metadata.finish_reason.as_deref(), Some("stop"));
        assert_eq!(parsed.metadata.response_id.as_deref(), Some("c1"));
        assert_eq!(parsed.metadata.model_id.as_deref(), Some("m"));
    }

    #[test]
    fn a_reply_with_only_done_and_no_choice_is_not_an_empty_success() {
        // A reply that reached [DONE] but never carried a usable choice is a
        // failure, not an empty reply the caller could store.
        let source = String::from("data: {\"screen\":\"x\"}\n\ndata: [DONE]\n\n");
        let err = read_stream(Cursor::new(source), &|_| {}, &mut |_| Ok(()))
            .unwrap_err()
            .to_string();
        assert!(err.contains("no choices"), "{err}");
        // `choices: [null]` followed by [DONE] is the same: a null element is
        // not a usable choice, so the reply is a failure.
        let source = String::from("data: {\"choices\":[null]}\n\ndata: [DONE]\n\n");
        let err = read_stream(Cursor::new(source), &|_| {}, &mut |_| Ok(()))
            .unwrap_err()
            .to_string();
        assert!(err.contains("no choices"), "{err}");
        // An element that is an object but carries neither delta nor message is
        // also not a choice.
        let source =
            String::from("data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n");
        let err = read_stream(Cursor::new(source), &|_| {}, &mut |_| Ok(()))
            .unwrap_err()
            .to_string();
        assert!(err.contains("no choices"), "{err}");
        // A `delta` that is null or an empty object carries no content, so it is
        // not a choice either; `[DONE]` then is a failure.
        for choice in ["{\"delta\":null}", "{\"delta\":{}}"] {
            let source = format!("data: {{\"choices\":[{choice}]}}\n\ndata: [DONE]\n\n");
            let err = read_stream(Cursor::new(source), &|_| {}, &mut |_| Ok(()))
                .unwrap_err()
                .to_string();
            assert!(err.contains("no choices"), "{choice}: {err}");
        }
        // A cut stream without DONE is a failure, never a success.
        let source = String::from("data: {\"screen\":\"x\"}\n\n");
        let err = read_stream(Cursor::new(source), &|_| {}, &mut |_| Ok(()))
            .unwrap_err()
            .to_string();
        assert!(err.contains("without [DONE]"), "{err}");
    }

    #[test]
    fn a_finish_only_choice_still_carries_the_finish_reasons() {
        // Content arrives, then a final choice carries only the finish reasons
        // with no `delta`. They must still reach the turn's metadata.
        let payloads = [
            r#"{"choices":[{"delta":{"content":"x"}}]}"#,
            r#"{"choices":[{"finish_reason":"stop","native_finish_reason":"end_turn"}]}"#,
        ];
        let (parsed, _) = assemble(&payloads).unwrap();
        assert_eq!(parsed.reply.content, "x");
        assert_eq!(parsed.metadata.finish_reason.as_deref(), Some("stop"));
        assert_eq!(
            parsed.metadata.native_finish_reason.as_deref(),
            Some("end_turn")
        );
    }

    #[test]
    fn tool_calls_split_across_chunks_are_one_call() {
        // id, name and arguments are each split over two fragments.
        let payloads = [
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-","function":{"name":"Re","arguments":"{\"pa"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"1","function":{"name":"ad","arguments":"th\":\"README.md\"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":5,"completion_tokens":9}}"#,
        ];
        let (parsed, chunks) = assemble(&payloads).unwrap();
        assert_eq!(parsed.reply.tool_calls.len(), 1);
        let call = &parsed.reply.tool_calls[0];
        assert_eq!(call.id, "call-1");
        assert_eq!(call.name, "Read");
        assert_eq!(call.arguments["path"], "README.md");
        // Two tool-call fragments still report progress, without a character.
        assert_eq!(chunks, ["", ""]);
    }

    #[test]
    fn arguments_cut_off_keep_the_typed_end_of_input_with_the_completion_count() {
        // Issue #958: the arguments end mid-value, and the usage chunk reports
        // the completion count; the error keeps both as typed context.
        let payloads = [
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"Write","arguments":"{\"path\":\"a.txt\",\"content\":\"hel"}}]}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"length"}],"usage":{"prompt_tokens":5,"completion_tokens":4096}}"#,
        ];
        let err = assemble(&payloads).unwrap_err();
        let typed = err
            .downcast_ref::<crate::providers::ToolArgumentsParseError>()
            .expect("a typed tool arguments parse error");
        assert_eq!(
            typed.failure(),
            crate::providers::ToolArgumentsParseFailure::EndOfInput
        );
        assert_eq!(typed.completion_tokens(), Some(4096));
    }

    #[test]
    fn reasoning_details_are_kept_whole_and_scrub_drops_a_secret_block() {
        // The first block is safe; the second contains a block the scrub will
        // rewrite, so it is dropped whole and counted, never sent edited. The
        // block arrives with its own whitespace and key order, which survive.
        let payloads = [
            r#"{"choices":[{"delta":{"reasoning_details":[ {"text":"think",  "type":"reasoning.text"} , {"type":"reasoning.text","text":"SECRET-TOKEN"}]}}]}"#,
            r#"{"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]}"#,
        ];
        let mut source = String::new();
        for payload in &payloads {
            source.push_str("data: ");
            source.push_str(payload);
            source.push_str("\n\n");
        }
        source.push_str("data: [DONE]\n\n");
        let scrub = |value: &mut Value| {
            if value.to_string().contains("SECRET-TOKEN") {
                *value = json!("<redacted>");
            }
        };
        let parsed = read_stream(Cursor::new(source), &scrub, &mut |_| Ok(())).unwrap();
        // The kept block is the exact raw JSON text that arrived.
        assert_eq!(
            parsed.block_texts(),
            [r#" {"text":"think",  "type":"reasoning.text"} "#.trim()]
        );
        assert_eq!(parsed.replay.dropped_blocks, 1);
        assert_eq!(parsed.replay.replayed_blocks, 1);
    }

    #[test]
    fn an_empty_or_null_details_stops_the_string_fallback_and_keeps_no_string() {
        // reasoning_details present (but empty) decides, as in reasoning_replay:
        // a later reasoning string is not used, and no earlier one survives.
        for details in ["[]", "null"] {
            let first = r#"{"choices":[{"delta":{"reasoning":"early"}}]}"#;
            let second = format!(
                r#"{{"choices":[{{"delta":{{"reasoning_details":{details},"reasoning":"late"}}}}]}}"#
            );
            let (parsed, _) = assemble(&[first, &second]).unwrap();
            assert!(parsed.reasoning.is_none(), "{details}");
        }
    }

    #[test]
    fn the_higher_priority_reasoning_name_wins_over_the_lower() {
        // Non-streaming order: reasoning_details, then reasoning, then
        // reasoning_content. A chunk that sends both string names keeps the
        // higher-priority one, whatever order they arrive in.
        let payloads = [
            r#"{"choices":[{"delta":{"reasoning_content":"lower","reasoning":"higher"}}]}"#,
            r#"{"choices":[{"delta":{"reasoning_content":"ignored","reasoning":" joined"},"finish_reason":"stop"}]}"#,
        ];
        let (parsed, _) = assemble(&payloads).unwrap();
        match parsed.reasoning.and_then(|carry| carry.shape) {
            Some(ReasoningShape::Text { field, text }) => {
                assert_eq!(field, "reasoning");
                assert_eq!(text, "higher joined");
            }
            other => panic!("expected text reasoning, got {other:?}"),
        }
        // The reverse: reasoning_content first, then reasoning. As the body
        // parse prefers `reasoning` over `reasoning_content`, the later higher
        // priority name replaces the lower one, so the lower's text is dropped.
        let payloads = [
            r#"{"choices":[{"delta":{"reasoning_content":"lower"}}]}"#,
            r#"{"choices":[{"delta":{"reasoning":"higher"},"finish_reason":"stop"}]}"#,
        ];
        let (parsed, _) = assemble(&payloads).unwrap();
        match parsed.reasoning.and_then(|carry| carry.shape) {
            Some(ReasoningShape::Text { field, text }) => {
                assert_eq!(field, "reasoning");
                assert_eq!(text, "higher");
            }
            other => panic!("expected text reasoning, got {other:?}"),
        }
    }

    #[test]
    fn two_pieces_under_one_index_are_assembled_into_one_block() {
        // A block split over two deltas, each element under `index: 0`, is the
        // same `reasoning.text` increment twice: the text is joined in arrival
        // order and replayed once, and the reply still completes.
        let payloads = [
            r#"{"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"par","format":"unknown","index":0}]}}]}"#,
            r#"{"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"tial","format":"unknown","index":0}],"content":"done"},"finish_reason":"stop"}]}"#,
        ];
        let (parsed, _) = assemble(&payloads).unwrap();
        assert_eq!(parsed.reply.content, "done");
        assert_eq!(
            parsed.block_texts(),
            [r#"{"type":"reasoning.text","text":"partial","format":"unknown","index":0}"#]
        );
        assert_eq!(parsed.replay.replayed_blocks, 1);
        assert_eq!(parsed.replay.dropped_blocks, 0);
        assert!(parsed.replay.dropped_types.is_empty());
    }

    #[test]
    fn two_reasoning_details_fragments_within_one_delta_are_dropped() {
        // The same `index` twice inside one delta, with no `type`, is not the
        // documented increment shape: the index is not assembled, and both
        // pieces are dropped and counted.
        let payloads = [
            r#"{"choices":[{"delta":{"reasoning_details":[{"index":0,"text":"a"},{"index":0,"text":"b"}],"content":"x"},"finish_reason":"stop"}]}"#,
        ];
        let (parsed, _) = assemble(&payloads).unwrap();
        assert!(parsed.reasoning.is_none(), "{:?}", parsed.reasoning);
        assert_eq!(parsed.replay.dropped_blocks, 2);
        assert_eq!(parsed.replay.dropped_types, vec!["unknown"; 2]);
    }

    #[test]
    fn three_pieces_under_one_index_are_assembled_into_one_block() {
        // One block streamed in three pieces under one `index`: the pieces make
        // one block, carried once, and nothing is counted as dropped.
        let payloads = [
            r#"{"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"a","format":"unknown","index":0}]}}]}"#,
            r#"{"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"b","format":"unknown","index":0}]}}]}"#,
            r#"{"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"c","format":"unknown","index":0}],"content":"done"},"finish_reason":"stop"}]}"#,
        ];
        let (parsed, _) = assemble(&payloads).unwrap();
        assert_eq!(parsed.reply.content, "done");
        assert_eq!(
            parsed.block_texts(),
            [r#"{"type":"reasoning.text","text":"abc","format":"unknown","index":0}"#]
        );
        assert_eq!(parsed.replay.replayed_blocks, 1);
        assert_eq!(parsed.replay.dropped_blocks, 0);
        let additions = parsed.replay.response_additions();
        assert_eq!(additions["reasoning_replay_blocks"], 1);
        assert_eq!(additions["reasoning_replay_dropped_blocks"], 0);
    }

    #[test]
    fn two_interleaved_indexes_keep_the_single_block_and_assemble_the_other() {
        // `index` 0 arrives in two pieces around one complete `index` 1 block:
        // the pieces join into one block, and the single block stays as it
        // arrived, in the order each started in.
        let payloads = [
            r#"{"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"par","format":"unknown","index":0}]}}]}"#,
            r#"{"choices":[{"delta":{"reasoning_details":[{"index":1,"type":"reasoning.encrypted","data":"opaque"}],"content":"half"}}]}"#,
            r#"{"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"tial","format":"unknown","index":0}],"content":"done"},"finish_reason":"stop"}]}"#,
        ];
        let (parsed, _) = assemble(&payloads).unwrap();
        assert_eq!(parsed.reply.content, "halfdone");
        assert_eq!(
            parsed.block_texts(),
            [
                r#"{"type":"reasoning.text","text":"partial","format":"unknown","index":0}"#,
                r#"{"index":1,"type":"reasoning.encrypted","data":"opaque"}"#,
            ]
        );
        assert_eq!(parsed.replay.replayed_blocks, 2);
        assert_eq!(parsed.replay.dropped_blocks, 0);
    }

    #[test]
    fn the_assembled_block_matches_the_non_stream_block_bytes() {
        // The streamed pieces and the non-streamed message carry the same
        // reasoning; the assembled block is byte for byte the block the body
        // parse would have read, key order included.
        let non_stream = r#"{"type":"reasoning.text","text":" determine if 3 is prime","format":"unknown","index":0}"#;
        let body =
            format!(r#"{{"choices":[{{"message":{{"reasoning_details":[{non_stream}]}}}}]}}"#);
        let non_stream_carry = replay::carry_from_body(&body);
        let Some(ReasoningShape::Details(blocks)) = non_stream_carry.shape else {
            panic!("a non-stream block");
        };
        assert_eq!(blocks[0].text(), non_stream);

        let pieces = [" determine", " if 3", " is prime"];
        let mut source = String::new();
        for piece in pieces {
            let text = serde_json::to_string(piece).unwrap();
            source.push_str(&format!(
                "data: {{\"choices\":[{{\"delta\":{{\"reasoning_details\":[{{\"type\":\"reasoning.text\",\"text\":{text},\"format\":\"unknown\",\"index\":0}}]}}}}]}}\n\n"
            ));
        }
        source.push_str(
            "data: {\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\n\
             data: [DONE]\n\n",
        );
        let parsed = read_stream(Cursor::new(source), &|_| {}, &mut |_| Ok(())).unwrap();
        assert_eq!(parsed.block_texts(), [non_stream]);
        assert_eq!(parsed.replay.replayed_blocks, 1);
    }

    #[test]
    fn interleaved_indexes_assemble_in_index_order() {
        // `index` 0 and `index` 1 alternate; each joins its own pieces, and the
        // two blocks go out in index order (0, then 1).
        let payloads = [
            r#"{"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"al","format":"unknown","index":0}]}}]}"#,
            r#"{"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"be","format":"unknown","index":1}]}}]}"#,
            r#"{"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"pha","format":"unknown","index":0}]}}]}"#,
            r#"{"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"ta","format":"unknown","index":1}],"content":"done"},"finish_reason":"stop"}]}"#,
        ];
        let (parsed, _) = assemble(&payloads).unwrap();
        assert_eq!(
            parsed.block_texts(),
            [
                r#"{"type":"reasoning.text","text":"alpha","format":"unknown","index":0}"#,
                r#"{"type":"reasoning.text","text":"beta","format":"unknown","index":1}"#,
            ]
        );
        assert_eq!(parsed.replay.replayed_blocks, 2);
        assert_eq!(parsed.replay.dropped_blocks, 0);
    }

    #[test]
    fn a_piece_with_another_member_drops_its_index_and_the_other_index_is_kept() {
        // One `signature` piece makes index 0 unsafe to join; index 1 is a
        // clean increment pair and is carried. Only index 0's pieces are counted.
        let payloads = [
            r#"{"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"a","format":"unknown","index":0}]}}]}"#,
            r#"{"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"b","format":"unknown","index":0,"signature":"sig"}]}}]}"#,
            r#"{"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"c","format":"unknown","index":1}]}}]}"#,
            r#"{"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"d","format":"unknown","index":1}],"content":"done"},"finish_reason":"stop"}]}"#,
        ];
        let (parsed, _) = assemble(&payloads).unwrap();
        assert_eq!(
            parsed.block_texts(),
            [r#"{"type":"reasoning.text","text":"cd","format":"unknown","index":1}"#]
        );
        assert_eq!(parsed.replay.replayed_blocks, 1);
        assert_eq!(parsed.replay.dropped_blocks, 2);
        assert_eq!(parsed.replay.dropped_types, vec!["reasoning.text"; 2]);
    }

    #[test]
    fn a_format_conflict_or_another_type_drops_the_index() {
        // A differing `format`, a `reasoning.summary` piece, and a non-string
        // `text` each make the index unsafe to join; every piece is dropped and
        // counted, and no block is carried.
        let cases = [
            (
                r#"{"type":"reasoning.text","text":"a","format":"unknown","index":0}"#,
                r#"{"type":"reasoning.text","text":"b","format":"json","index":0}"#,
                vec!["reasoning.text", "reasoning.text"],
            ),
            (
                r#"{"type":"reasoning.text","text":"a","format":"unknown","index":0}"#,
                r#"{"type":"reasoning.summary","text":"b","format":"unknown","index":0}"#,
                vec!["reasoning.text", "unknown"],
            ),
            (
                r#"{"type":"reasoning.text","text":"a","format":"unknown","index":0}"#,
                r#"{"type":"reasoning.text","text":7,"format":"unknown","index":0}"#,
                vec!["reasoning.text", "reasoning.text"],
            ),
        ];
        for (first, second, counted) in cases {
            let first = format!(r#"{{"choices":[{{"delta":{{"reasoning_details":[{first}]}}}}]}}"#);
            let second = format!(
                r#"{{"choices":[{{"delta":{{"reasoning_details":[{second}],"content":"done"}},"finish_reason":"stop"}}]}}"#
            );
            let (parsed, _) = assemble(&[first.as_str(), second.as_str()]).unwrap();
            assert!(parsed.reasoning.is_none(), "{first} + {second}");
            assert_eq!(parsed.replay.dropped_blocks, 2, "{first} + {second}");
            assert_eq!(parsed.replay.dropped_types, counted, "{first} + {second}");
        }
    }

    #[test]
    fn pieces_without_a_format_are_joined_without_one() {
        // `format` is not required by the increment shape: when no piece has
        // it, the joined block has the same members minus `format` (nothing is
        // invented), in key order.
        let payloads = [
            r#"{"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"a","index":0}]}}]}"#,
            r#"{"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"b","index":0}],"content":"done"},"finish_reason":"stop"}]}"#,
        ];
        let (parsed, _) = assemble(&payloads).unwrap();
        assert_eq!(
            parsed.block_texts(),
            [r#"{"type":"reasoning.text","text":"ab","index":0}"#]
        );
    }

    #[test]
    fn a_scrubbed_assembled_block_is_dropped_once_and_counted_once() {
        // The joined block goes through the existing scrub boundary: a value
        // the scrub would rewrite drops the whole block once, not per piece.
        let payloads = [
            r#"{"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"fake-reasoning-secret-1103","format":"unknown","index":0}]}}]}"#,
            r#"{"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":" tail","format":"unknown","index":0}],"content":"done"},"finish_reason":"stop"}]}"#,
        ];
        let scrub = |value: &mut Value| {
            if value.to_string().contains("fake-reasoning-secret-1103") {
                *value = json!("<redacted>");
            }
        };
        let mut source = String::new();
        for payload in &payloads {
            source.push_str("data: ");
            source.push_str(payload);
            source.push_str("\n\n");
        }
        source.push_str("data: [DONE]\n\n");
        let parsed = read_stream(Cursor::new(source), &scrub, &mut |_| Ok(())).unwrap();
        assert!(parsed.reasoning.is_none(), "{:?}", parsed.reasoning);
        assert_eq!(parsed.replay.replayed_blocks, 0);
        assert_eq!(parsed.replay.dropped_blocks, 1);
        assert_eq!(parsed.replay.dropped_types, vec!["reasoning.text"]);
    }

    #[test]
    fn a_fragment_type_is_counted_by_the_existing_classification() {
        // A fragment keeps the existing classification: a free-form type is
        // `unknown`, never the block's own type string.
        let payloads = [
            r#"{"choices":[{"delta":{"reasoning_details":[{"index":0,"type":"vendor.Stream","text":"a"},{"index":0,"text":"b"}]}}]}"#,
            r#"{"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]}"#,
        ];
        let (parsed, _) = assemble(&payloads).unwrap();
        assert_eq!(parsed.replay.dropped_blocks, 2);
        assert_eq!(parsed.replay.dropped_types, vec!["unknown"; 2]);
        assert!(!format!("{:?}", parsed.replay).contains("vendor.Stream"));
    }

    #[test]
    fn a_stream_without_fragments_keeps_its_record_and_bytes_as_before() {
        // No index repeats: every block is carried, the record is the default
        // one, and each block is still the exact text received.
        let payloads = [
            r#"{"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"one"},{"index":7,"type":"reasoning.encrypted","data":"two"}]}}]}"#,
            r#"{"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]}"#,
        ];
        let (parsed, _) = assemble(&payloads).unwrap();
        assert_eq!(
            parsed.block_texts(),
            [
                r#"{"type":"reasoning.text","text":"one"}"#,
                r#"{"index":7,"type":"reasoning.encrypted","data":"two"}"#,
            ]
        );
        assert_eq!(parsed.replay.replayed_blocks, 2);
        assert_eq!(parsed.replay.dropped_blocks, 0);
        assert!(parsed.replay.dropped_types.is_empty());
        assert_eq!(
            parsed.replay.response_additions()["reasoning_replay_dropped_blocks"],
            0
        );
    }

    #[test]
    fn a_cut_stream_neither_carries_nor_counts_its_fragments() {
        // Issue #1142's guarantee: a stream cut before `[DONE]` is a failure
        // with no reply, so its fragments are neither carried nor counted.
        let err = truncated(&[
            r#"{"choices":[{"delta":{"reasoning_details":[{"index":0,"type":"reasoning.text","text":"par"}]}}]}"#,
            r#"{"choices":[{"delta":{"reasoning_details":[{"index":0,"type":"reasoning.text","text":"tial"}],"content":"done"}}]}"#,
        ])
        .unwrap_err()
        .to_string();
        assert!(err.starts_with(super::RECEIVED_THEN_FAILED), "{err}");
        assert!(err.contains("without [DONE]"), "{err}");
    }

    #[test]
    fn a_non_stream_body_replays_the_same_bytes_and_record() {
        // The non-streamed path is untouched: the same block text is spliced
        // back byte for byte and its record names one replayed block.
        let carry = replay::carry_from_body(
            r#"{"choices":[{"message":{"role":"assistant","content":"c","reasoning_details":[ {"type":"reasoning.text","text":"t"} ]}}]}"#,
        );
        let (kept, record) = ReplayRecord::of_scrubbed(&carry, &|_| {});
        assert_eq!(record.replayed_blocks, 1);
        assert_eq!(record.dropped_blocks, 0);
        assert!(record.dropped_types.is_empty());
        let body: Value = serde_json::from_str(
            r#"{"model":"m","messages":[{"role":"assistant","content":"c"}]}"#,
        )
        .unwrap();
        let mut message = crate::state::ConversationMessage::assistant("c", Vec::new());
        message.reasoning = kept;
        let bytes = replay::splice_reasoning_when(&body, &[message], true).unwrap();
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            r#"{"model":"m","messages":[{"content":"c","role":"assistant","reasoning_details":[{"type":"reasoning.text","text":"t"}]}]}"#
        );
    }

    #[test]
    fn usage_cost_is_read_as_the_decimal_text_sent_and_cache_write_is_observed() {
        let (parsed, _) = assemble(&[
            r#"{"choices":[{"delta":{"content":"x"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1000,"completion_tokens":10,"cost":0.012345,"prompt_tokens_details":{"cached_tokens":900,"cache_write_tokens":40,"cache_write_tokens_details":{"ttl_30m_tokens":30,"ttl_12h_tokens":10}},"completion_tokens_details":{"reasoning_tokens":6}}}"#,
        ])
        .unwrap();
        assert_eq!(
            parsed
                .metadata
                .billed_cost_usd
                .as_ref()
                .map(|cost| cost.as_decimal_str()),
            Some("0.012345")
        );
        assert_eq!(parsed.metadata.cached_input_tokens, Some(900));
        assert_eq!(parsed.metadata.reasoning_tokens, Some(6));
        let cache_write = parsed.metadata.cache_write.expect("a cache write");
        assert_eq!(cache_write.total, 40);
        assert_eq!(
            cache_write.ttl.map(|ttl| (ttl.ttl_30m, ttl.ttl_12h)),
            Some((30, 10))
        );
    }

    #[test]
    fn the_provider_early_chunk_is_what_the_observation_keeps() {
        // The provider field arrives on an early chunk and never again; a later
        // chunk carries only usage. The leaf keeps the early one and hands the
        // existing (top-level) `observe` a body it reads, so a router that
        // reports it only early is not missed.
        let (parsed, _) = assemble(&[
            r#"{"provider":"OpenInference","choices":[{"delta":{"content":"a"}}]}"#,
            r#"{"choices":[{"delta":{"content":"b"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#,
        ])
        .unwrap();
        let observed: Value = serde_json::from_str(parsed.observed_body()).unwrap();
        assert_eq!(observed["provider"], "OpenInference");
        assert_eq!(
            crate::providers::openrouter_routing::observe(parsed.observed_body()),
            crate::providers::openrouter_routing::Observation::Reported(
                "OpenInference".to_string()
            )
        );
    }

    #[test]
    fn a_chunk_that_repeats_a_member_name_is_refused_before_any_field() {
        // A repeated member anywhere in a chunk is refused before a field is
        // read, so two `choices` cannot fold into one.
        let err = assemble(&[r#"{"choices":[],"choices":[]}"#])
            .unwrap_err()
            .to_string();
        assert!(err.contains("not a clean envelope"), "{err}");
        // Also a repeated member nested under a field the reader would use.
        let err = assemble(&[r#"{"choices":[{"delta":{"content":"a","content":"b"}}]}"#])
            .unwrap_err()
            .to_string();
        assert!(err.contains("not a clean envelope"), "{err}");
    }

    #[test]
    fn a_chunk_nested_past_the_bound_is_refused_before_any_field() {
        // A deep, small chunk cannot reach the recursive decoder unbounded: the
        // pre-check's finite depth refuses it before any field is read.
        let mut deep = String::from("1");
        for _ in 0..400 {
            deep = format!("[{deep}]");
        }
        let chunk = format!(r#"{{"choices":{{"x":{deep}}},"usage":null}}"#);
        let err = assemble(&[&chunk]).unwrap_err().to_string();
        assert!(err.contains("not a clean envelope"), "{err}");
    }

    #[test]
    fn cache_write_is_noted_before_a_cut_tool_arguments_parse() {
        // The usage chunk carries a cache write, and the tool arguments are cut
        // off, so the reply fails to parse. The cache write is still noted, as
        // the non-streaming parse notes it before reading any argument.
        let payloads = [
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c","function":{"name":"Write","arguments":"{\"path\":\"a"}}]}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"length"}],"usage":{"prompt_tokens":1000,"completion_tokens":4096,"prompt_tokens_details":{"cached_tokens":10,"cache_write_tokens":40}}}"#,
        ];
        // `note_cache_write` is thread-local; open it here as the worker does.
        crate::provider_call::open_cache_write_on_worker_for_test();
        let err = assemble(&payloads).unwrap_err();
        assert!(
            err.downcast_ref::<crate::providers::ToolArgumentsParseError>()
                .is_some(),
            "a typed parse error"
        );
        let noted = crate::provider_call::take_cache_write_on_worker_for_test();
        assert_eq!(noted.map(|observation| observation.total), Some(40));
    }

    #[test]
    fn an_inline_error_after_content_is_terminal() {
        // Content arrived, then an inline error: the failure carries the
        // after-first-chunk marker, so the callers above stop retrying.
        let payloads = [
            r#"{"choices":[{"delta":{"content":"partial"}}]}"#,
            r#"{"error":{"message":"boom"}}"#,
        ];
        let mut source = String::new();
        for payload in &payloads {
            source.push_str("data: ");
            source.push_str(payload);
            source.push_str("\n\n");
        }
        let err = read_stream(Cursor::new(source), &|_| {}, &mut |_| Ok(()))
            .unwrap_err()
            .to_string();
        assert!(err.starts_with(super::RECEIVED_THEN_FAILED), "{err}");
    }

    #[test]
    fn an_inline_error_is_failed_with_a_fixed_message() {
        let err = assemble(&[r#"{"error":{"message":"upstream failed SECRET-TOKEN"}}"#])
            .unwrap_err()
            .to_string();
        // The provider's own text is not repeated.
        assert!(!err.contains("SECRET-TOKEN"), "{err}");
        assert!(!err.contains("upstream failed"), "{err}");
        assert!(err.contains("inline error"), "{err}");
    }

    #[test]
    fn a_stream_that_ends_without_done_fails_instead_of_succeeding_empty() {
        let err = truncated(&[r#"{"choices":[{"delta":{"content":"partial"}}]}"#])
            .unwrap_err()
            .to_string();
        assert!(err.contains("without [DONE]"), "{err}");
        assert!(err.starts_with(super::RECEIVED_THEN_FAILED), "{err}");
        // A reply that did reach its marker parses to a complete reply.
        assert!(
            assemble(&[r#"{"choices":[{"delta":{"content":"x"},"finish_reason":"stop"}]}"#])
                .is_ok()
        );
    }
}
