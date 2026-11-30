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

/// The prefix of the one error [`read_stream`] returns when the reply was cut
/// before its `[DONE]` marker. Every other error a reply that did reach the
/// marker can return is a chunk it read whole, such as an argument the
/// provider cut off, which keeps its own type.
const CUT_BEFORE_DONE: &str = "OpenAI-compatible stream ended without [DONE]";

/// Whether `error` is a stream cut before its `[DONE]` marker, rather than a
/// chunk a reply that reached its marker could not read whole.
pub(crate) fn is_cut_before_done(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.to_string().starts_with(CUT_BEFORE_DONE))
}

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
    /// Whether the reply was carried to its `[DONE]` marker. `false` means the
    /// stream was cut before it; only then is an incomplete tool call read as
    /// a broken connection rather than as the provider's own cut.
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "read only by the leaf's own tests")
    )]
    pub(crate) done: bool,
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

#[derive(Default)]
struct Assembler {
    content: String,
    /// `reasoning_details` was present on some chunk: alone it stops the string
    /// fallback, whether or not it held a block.
    details_seen: bool,
    details: Vec<RawBlock>,
    /// The first string member that supplied a non-empty piece, and its text.
    string_field: Option<&'static str>,
    string_text: String,
    envelope: Map<String, Value>,
    usage_raw: Option<String>,
    provider_raw: Option<String>,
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
    // The marker is not delivered to `push` (the reader stops on it), so its
    // observation is what tells the reply it was carried to completion.
    assembler.seen_done |= outcome.done;
    if !assembler.seen_done {
        anyhow::bail!("{CUT_BEFORE_DONE}");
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
        // member is never folded into one value.
        if !clean_envelope(data) {
            anyhow::bail!("OpenAI-compatible stream chunk repeats a member name; refused");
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
        let mut progress = self.collect_reasoning(data, delta);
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

    /// The reasoning of one delta, whether it carried any. As `reasoning_replay`:
    /// any `reasoning_details` stops the string fallback; its complete blocks
    /// are kept as their raw JSON (read from `chunk`, the chunk's own text);
    /// otherwise the first string member (higher priority wins) that supplies a
    /// non-empty piece is joined.
    fn collect_reasoning(&mut self, chunk: &str, delta: &Value) -> bool {
        if let Some(blocks) = replay::stream_details_blocks(chunk) {
            self.details_seen = true;
            self.details.extend(blocks);
            return true;
        }
        if self.details_seen {
            return false;
        }
        for field in replay::STRING_KEYS {
            let Some(text) = delta.get(field).and_then(Value::as_str) else {
                continue;
            };
            if self.string_field.is_none() {
                if text.is_empty() {
                    continue;
                }
                self.string_field = Some(field);
            }
            if self.string_field == Some(field) && !text.is_empty() {
                self.string_text.push_str(text);
                return true;
            }
        }
        false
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
        let carry = reasoning_carry(
            self.details_seen,
            &self.details,
            self.string_field,
            &self.string_text,
        );
        let (reasoning, record) = match carry {
            Some(carry) => {
                let (kept, record) = ReplayRecord::of_scrubbed(&carry, scrub);
                ((!kept.is_empty()).then_some(kept), record)
            }
            None => (None, ReplayRecord::default()),
        };
        // As the body parse does before it reads any tool argument, so a turn
        // whose arguments then fail to parse still carries its cache write.
        crate::provider_call::note_cache_write(metadata.cache_write);
        Ok(StreamedReply {
            reply,
            metadata,
            reasoning,
            replay: record,
            done: self.seen_done,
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
/// member that supplied text.
fn reasoning_carry(
    details_seen: bool,
    details: &[RawBlock],
    field: Option<&'static str>,
    text: &str,
) -> Option<ReasoningCarry> {
    if details_seen {
        return (!details.is_empty()).then(|| ReasoningCarry {
            shape: Some(ReasoningShape::Details(details.to_vec())),
        });
    }
    let (Some(field), false) = (field, text.is_empty()) else {
        return None;
    };
    Some(ReasoningCarry {
        shape: Some(ReasoningShape::Text {
            field: field.to_string(),
            text: text.to_string(),
        }),
    })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use serde_json::{Value, json};

    use super::{Frame, read_stream};
    use crate::providers::reasoning_replay::ReasoningShape;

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
        assert!(parsed.done);
    }

    #[test]
    fn a_reply_with_only_done_and_no_choice_is_not_an_empty_success() {
        let mut source = String::from("data: {\"screen\":\"x\"}\n\ndata: [DONE]\n\n");
        let parsed = read_stream(Cursor::new(source), &|_| {}, &mut |_| Ok(())).unwrap();
        // No choice arrived, so no provider message: the caller must not take
        // an empty reply as the answer.
        assert!(parsed.reply.content.is_empty());
        assert!(parsed.reply.tool_calls.is_empty());
        assert_eq!(parsed.metadata.finish_reason, None);
        assert!(parsed.done);
        // A cut stream without DONE is a failure, never a success.
        source = String::from("data: {\"screen\":\"x\"}\n\n");
        let err = read_stream(Cursor::new(source), &|_| {}, &mut |_| Ok(()))
            .unwrap_err()
            .to_string();
        assert!(err.contains("without [DONE]"), "{err}");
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
        // The reverse: reasoning_content first, then reasoning. The lower
        // priority name is the one first seen supplying text, so it is kept.
        let payloads = [
            r#"{"choices":[{"delta":{"reasoning_content":"lower"}}]}"#,
            r#"{"choices":[{"delta":{"reasoning":"higher"},"finish_reason":"stop"}]}"#,
        ];
        let (parsed, _) = assemble(&payloads).unwrap();
        match parsed.reasoning.and_then(|carry| carry.shape) {
            Some(ReasoningShape::Text { field, text }) => {
                assert_eq!(field, "reasoning_content");
                assert_eq!(text, "lower");
            }
            other => panic!("expected text reasoning, got {other:?}"),
        }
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
        assert!(err.contains("repeats a member name"), "{err}");
        // Also a repeated member nested under a field the reader would use.
        let err = assemble(&[r#"{"choices":[{"delta":{"content":"a","content":"b"}}]}"#])
            .unwrap_err()
            .to_string();
        assert!(err.contains("repeats a member name"), "{err}");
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
        // A reply that did reach its marker is reported as complete.
        assert!(assemble(&[r#"{"choices":[]}"#]).unwrap().0.done);
    }
}
