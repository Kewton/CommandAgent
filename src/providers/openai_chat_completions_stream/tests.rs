//! The leaf's own tests: the SSE assembly, without a socket, an event, or a
//! clock. Each asserts what the non-streaming body parse would produce for the
//! same reply, so the stream and the batch transport stay indistinguishable.

use std::io::Cursor;

use serde_json::{Value, json};

use super::{Frame, read_stream};
use crate::providers::reasoning_replay::ReasoningShape;

/// Assemble one SSE reply from these `data:` payloads, collected in order.
fn assemble(payloads: &[String]) -> anyhow::Result<(super::StreamedReply, Vec<String>)> {
    let mut source = String::new();
    for payload in payloads {
        source.push_str("data: ");
        source.push_str(payload);
        source.push_str("\n\n");
    }
    let mut chunks = Vec::new();
    let parsed = read_stream(Cursor::new(source), &|_| {}, &mut |frame| {
        if let Frame::Content(text) = frame {
            chunks.push(text);
        } else if frame == Frame::Progress {
            chunks.push(String::new());
        }
        Ok(())
    })?;
    Ok((parsed, chunks))
}

fn with_done(payloads: &[&str]) -> Vec<String> {
    let mut out = payloads
        .iter()
        .map(|payload| payload.to_string())
        .collect::<Vec<_>>();
    out.push("[DONE]".to_string());
    out
}

#[test]
fn content_is_joined_and_each_piece_is_one_chunk() {
    let payloads = [
        r#"{"id":"c1","model":"m","choices":[{"delta":{"content":"Hel"}}]}"#,
        r#"{"choices":[{"delta":{"content":"lo"},"finish_reason":null}]}"#,
        r#"{"choices":[{"delta":{"content":""},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":2}}"#,
    ];
    let payloads = with_done(&payloads);
    let (parsed, chunks) = assemble(&payloads).unwrap();
    assert_eq!(parsed.reply.content, "Hello");
    assert_eq!(chunks, ["Hel", "lo"]);
    assert_eq!(parsed.reply.prompt_tokens, Some(3));
    assert_eq!(parsed.reply.completion_tokens, Some(2));
    assert_eq!(parsed.metadata.finish_reason.as_deref(), Some("stop"));
    assert_eq!(parsed.metadata.response_id.as_deref(), Some("c1"));
    assert_eq!(parsed.metadata.model_id.as_deref(), Some("m"));
}

#[test]
fn tool_calls_split_across_chunks_are_one_call() {
    let payloads = [
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"Read","arguments":"{\"pa"}}]}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"README.md\"}"}}]}}]}"#,
        r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":5,"completion_tokens":9}}"#,
    ];
    let payloads = with_done(&payloads);
    let (parsed, chunks) = assemble(&payloads).unwrap();
    assert_eq!(parsed.reply.tool_calls.len(), 1);
    let call = &parsed.reply.tool_calls[0];
    assert_eq!(call.id, "call-1");
    assert_eq!(call.name, "Read");
    assert_eq!(call.arguments["path"], "README.md");
    // Two tool-call fragments still report progress, without a visible character.
    assert_eq!(chunks, ["", ""]);
}

#[test]
fn arguments_cut_off_keep_the_typed_end_of_input_with_the_completion_count() {
    // Issue #958: the arguments end mid-value, and the usage chunk reports the
    // completion count; the error keeps both as typed context.
    let payloads = [
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"Write","arguments":"{\"path\":\"a.txt\",\"content\":\"hel"}}]}}]}"#,
        r#"{"choices":[{"delta":{},"finish_reason":"length"}],"usage":{"prompt_tokens":5,"completion_tokens":4096}}"#,
    ];
    let payloads = with_done(&payloads);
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
    // rewrite, so it is dropped whole and counted, never sent edited.
    let payloads = [
        r#"{"choices":[{"delta":{"reasoning_details":[{"type":"reasoning.text","text":"think"},{"type":"reasoning.text","text":"SECRET-TOKEN"}]}}]}"#,
        r#"{"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]}"#,
    ];
    let payloads = with_done(&payloads);
    let mut source = String::new();
    for payload in &payloads {
        source.push_str("data: ");
        source.push_str(payload);
        source.push_str("\n\n");
    }
    let scrub = |value: &mut Value| {
        if value.to_string().contains("SECRET-TOKEN") {
            *value = json!("<redacted>");
        }
    };
    let parsed = read_stream(Cursor::new(source), &scrub, &mut |_| Ok(())).unwrap();
    // The kept block is the exact JSON text that arrived; the secret one is gone.
    assert_eq!(
        parsed.block_texts(),
        ["{\"text\":\"think\",\"type\":\"reasoning.text\"}"]
    );
    assert_eq!(parsed.replay.dropped_blocks, 1);
    assert_eq!(parsed.replay.replayed_blocks, 1);
}

#[test]
fn the_higher_priority_reasoning_name_wins_over_the_lower() {
    // Non-streaming order: reasoning_details, then reasoning, then
    // reasoning_content. A chunk that sends both string names keeps the first.
    let payloads = [
        r#"{"choices":[{"delta":{"reasoning_content":"lower","reasoning":"higher"}}]}"#,
        r#"{"choices":[{"delta":{"reasoning_content":"ignored","reasoning":" joined"},"finish_reason":"stop"}]}"#,
    ];
    let payloads = with_done(&payloads);
    let (parsed, _) = assemble(&payloads).unwrap();
    match parsed.reasoning.and_then(|carry| carry.shape) {
        Some(ReasoningShape::Text { field, text }) => {
            assert_eq!(field, "reasoning");
            assert_eq!(text, "higher joined");
        }
        other => panic!("expected text reasoning, got {other:?}"),
    }
}

#[test]
fn usage_cost_is_read_as_the_decimal_text_sent_and_cache_write_is_observed() {
    let payloads = [
        r#"{"choices":[{"delta":{"content":"x"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1000,"completion_tokens":10,"cost":0.012345,"prompt_tokens_details":{"cached_tokens":900,"cache_write_tokens":40,"cache_write_tokens_details":{"ttl_30m_tokens":30,"ttl_12h_tokens":10}},"completion_tokens_details":{"reasoning_tokens":6}}}"#,
    ];
    let payloads = with_done(&payloads);
    let (parsed, _) = assemble(&payloads).unwrap();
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
fn a_chunk_that_repeats_a_member_name_is_refused() {
    // A repeated member anywhere in a chunk is refused before any of its text
    // reaches a field, so two `choices` cannot fold into one.
    let payloads = [r#"{"choices":[],"choices":[]}"#.to_string()];
    let err = assemble(&payloads).unwrap_err().to_string();
    assert!(err.contains("repeats a member name"), "{err}");
}

#[test]
fn an_inline_error_chunk_fails_the_reply() {
    let payloads = [r#"{"error":{"message":"upstream failed"}}"#];
    let payloads = with_done(&payloads);
    let err = assemble(&payloads).unwrap_err().to_string();
    assert!(err.contains("upstream failed"), "{err}");
}

#[test]
fn a_stream_that_ends_without_done_fails_instead_of_succeeding_empty() {
    let payloads = [r#"{"choices":[{"delta":{"content":"partial"}}]}"#.to_string()];
    let err = assemble(&payloads).unwrap_err().to_string();
    assert!(err.contains("without [DONE]"), "{err}");
}
