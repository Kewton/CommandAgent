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
//! - `delta.reasoning_details`: the complete blocks in order, each kept as the
//!   exact JSON text it arrived as, then judged at the same `reasoning_replay`
//!   boundary as the body parse, so a block the run's registered values would
//!   rewrite, a repeated member name, and malformed JSON are dropped whole.
//! - `delta.reasoning` / `delta.reasoning_content`: sent under one name,
//!   joined under the name first seen, and scrubbed as the body parse scrubs
//!   its own (the joined bytes cannot be proven, so the whole text is dropped
//!   when the scrub would rewrite it).
//! - `delta.tool_calls`: joined by `index` (`id`, `function.name`,
//!   `function.arguments`) and parsed once at the end by the same
//!   `parse_tool_call`, so arguments cut off mid-value keep the typed
//!   `ToolArgumentsParseError` (`EndOfInput`) and the response's reported
//!   `usage.completion_tokens`, and one cut off under `finish_reason: length`
//!   keeps its type instead of reading as a broken connection.
//! - the top-level envelope ids, the last `usage` (its raw text kept so `cost`
//!   is read as [`BilledCostUsd`] from its own token, never through an `f64`),
//!   and `choices[0].finish_reason` / `native_finish_reason`.
//!
//! Every `data:` text faces the G2 envelope rule: a chunk that repeats a
//! member name anywhere in it is refused before any of its text reaches a
//! field.

use std::io::Read;

use serde_json::{Map, Value};

use crate::providers::reasoning_replay::{RawBlock, ReasoningCarry, ReasoningShape, ReplayRecord};
use crate::providers::{AssistantReply, ProviderResponseMetadata};
use crate::tools::profile_tools::schema::invocation;

use super::openai_chat_completions;
use super::streaming::{SseOutcome, StreamControl, read_sse_with_done};

/// The G2 envelope rule for one stream chunk. A chunk that repeats a member
/// name is refused here, whatever session is installed, so a repeated key can
/// never be folded into one value before a field is read. A schema session's
/// own check (`invocation::envelope_is_clean`) also bounds the envelope, so it
/// is applied on top and can only refuse more.
fn clean_envelope(data: &str) -> bool {
    !raw_json_repeats_a_key(data) && invocation::envelope_is_clean(data)
}

/// Whether any object in `data` repeats a member name, the strict decode's own
/// rule (`invocation::envelope_is_clean` applies it inside a schema session).
fn raw_json_repeats_a_key(data: &str) -> bool {
    use crate::tools::profile_tools::schema::raw_json::{self, DecodeError, DecodeLimits};
    raw_json::decode(
        data,
        DecodeLimits {
            bytes: usize::MAX,
            depth: usize::MAX,
            elements: usize::MAX,
            lossless_numbers: false,
        },
    )
    .err()
        == Some(DecodeError::DuplicateKey)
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
    /// The last chunk that carried a `usage` object, for the OpenRouter
    /// observation; empty when none did.
    pub(crate) observed_usage_chunk: String,
}

impl StreamedReply {
    /// The body the OpenRouter observation reads: the chunk that reported the
    /// usage, or an empty object when none did.
    pub(crate) fn observed_body(&self) -> &str {
        if self.observed_usage_chunk.is_empty() {
            "{}"
        } else {
            &self.observed_usage_chunk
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
    id: Option<String>,
    name: Option<String>,
    arguments: String,
}

#[derive(Default)]
struct Assembler {
    content: String,
    reasoning_field: Option<&'static str>,
    reasoning_text: String,
    details: Option<Vec<RawBlock>>,
    envelope: Map<String, Value>,
    usage_raw: Option<String>,
    finish_reason: Option<String>,
    native_finish_reason: Option<String>,
    calls: std::collections::BTreeMap<u64, PendingCall>,
    seen_done: bool,
}

/// Read and assemble one SSE reply. `scrub` is the run's free-value scrub, the
/// same one the body parse uses on its own reasoning. `on_chunk` is told each
/// [`Frame`] worth delivering.
pub(crate) fn read_stream<R: Read>(
    reader: R,
    scrub: &dyn Fn(&mut Value),
    on_chunk: &mut dyn FnMut(Frame) -> anyhow::Result<()>,
) -> anyhow::Result<StreamedReply> {
    let mut assembler = Assembler::default();
    let mut assemble_error: Option<anyhow::Error> = None;
    let outcome: SseOutcome = read_sse_with_done(reader, |data| match assembler.push(data) {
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
    })?;
    if let Some(err) = assemble_error {
        return Err(err);
    }
    if !assembler.seen_done && !outcome.done {
        anyhow::bail!("OpenAI-compatible stream ended without [DONE]");
    }
    assembler.finish(scrub)
}

impl Assembler {
    /// One `data:` text. `Ok(Chunk::Deliver(frame))` to hand `frame` to the
    /// caller, `Ok(Chunk::Quiet)` for a chunk with nothing, `Ok(Chunk::Done)`
    /// for the marker, `Err` for a chunk that is malformed, repeats a member
    /// name, or carries an inline `error`.
    fn push(&mut self, data: &str) -> anyhow::Result<Chunk> {
        if data.trim() == "[DONE]" {
            self.seen_done = true;
            return Ok(Chunk::Done);
        }
        let chunk: Value = serde_json::from_str(data).map_err(|error| {
            anyhow::anyhow!("OpenAI-compatible stream chunk is not JSON: {error}")
        })?;
        if let Some(error) = chunk.get("error") {
            anyhow::bail!("OpenAI-compatible stream failed: {error}");
        }
        if !clean_envelope(data) {
            anyhow::bail!("OpenAI-compatible stream chunk repeats a member name; refused");
        }
        self.collect_envelope(&chunk);
        if chunk.get("usage").is_some() {
            self.usage_raw = Some(data.to_string());
        }
        let Some(choice) = chunk
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        else {
            return Ok(Chunk::Quiet);
        };
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish_reason = Some(reason.to_string());
        }
        if let Some(reason) = choice.get("native_finish_reason").and_then(Value::as_str) {
            self.native_finish_reason = Some(reason.to_string());
        }
        let Some(delta) = choice.get("delta") else {
            return Ok(Chunk::Quiet);
        };
        let content = delta
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mut progress = self.collect_reasoning(delta);
        progress |= self.collect_tool_calls(delta)?;
        if !content.is_empty() {
            self.content.push_str(content);
            return Ok(Chunk::Deliver(Frame::Content(content.to_string())));
        }
        Ok(if progress {
            Chunk::Deliver(Frame::Progress)
        } else {
            Chunk::Quiet
        })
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

    /// The reasoning of one delta, whether it carried any. A string member is
    /// taken only while `reasoning_details` is absent, and the name first seen
    /// is kept, so a chunk holding the lower-priority name too cannot mix in.
    fn collect_reasoning(&mut self, delta: &Value) -> bool {
        let mut carried = false;
        if let Some(details) = delta.get(super::reasoning_replay::DETAILS_KEY) {
            carried = true;
            if let Value::Array(elements) = details {
                let blocks = self.details.get_or_insert_with(Vec::new);
                for element in elements {
                    if let Some(block) = RawBlock::from_json_text(&element.to_string()) {
                        blocks.push(block);
                    }
                }
            }
        }
        if self.details.is_none() {
            for field in super::reasoning_replay::STRING_KEYS {
                let Some(text) = delta.get(field).and_then(Value::as_str) else {
                    continue;
                };
                if self.reasoning_field.is_none() {
                    self.reasoning_field = Some(field);
                }
                if self.reasoning_field == Some(field) && !text.is_empty() {
                    self.reasoning_text.push_str(text);
                    carried = true;
                }
                break;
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
                call.id = Some(id.to_string());
            }
            let function = fragment.get("function");
            if call.name.is_none()
                && let Some(name) = function
                    .and_then(|function| function.get("name"))
                    .and_then(Value::as_str)
            {
                call.name = Some(name.to_string());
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
        let mut tool_calls = Vec::with_capacity(self.calls.len());
        for (index, call) in self.calls {
            let name = call.name.ok_or_else(|| {
                anyhow::anyhow!("OpenAI-compatible stream tool_call {index} has no name")
            })?;
            let value = serde_json::json!({
                "id": call.id,
                "type": "function",
                "function": {"name": name, "arguments": call.arguments},
            });
            tool_calls.push(openai_chat_completions::parse_tool_call(
                &value,
                completion_tokens,
                true,
            )?);
        }
        let reply = AssistantReply {
            content: self.content,
            tool_calls,
            prompt_tokens: openai_chat_completions::prompt_tokens(usage.as_ref()),
            completion_tokens,
        };
        let usage_raw = self.usage_raw.as_deref().unwrap_or("{}");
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
        let (reasoning, replay) =
            match reasoning_carry(&self.details, self.reasoning_field, &self.reasoning_text) {
                Some(carry) => {
                    let (kept, record) = ReplayRecord::of_scrubbed(&carry, scrub);
                    ((!kept.is_empty()).then_some(kept), record)
                }
                None => (None, ReplayRecord::default()),
            };
        Ok(StreamedReply {
            reply,
            metadata,
            reasoning,
            replay,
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

/// The joined reasoning, either the complete `reasoning_details` blocks or the
/// one string member, as the body parse would read it.
fn reasoning_carry(
    details: &Option<Vec<RawBlock>>,
    field: Option<&'static str>,
    text: &str,
) -> Option<ReasoningCarry> {
    if let Some(blocks) = details
        && !blocks.is_empty()
    {
        return Some(ReasoningCarry {
            shape: Some(ReasoningShape::Details(blocks.clone())),
        });
    }
    let field = field?;
    if text.is_empty() {
        return None;
    }
    Some(ReasoningCarry {
        shape: Some(ReasoningShape::Text {
            field: field.to_string(),
            text: text.to_string(),
        }),
    })
}

#[cfg(test)]
mod tests;
