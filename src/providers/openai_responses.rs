use serde_json::{Value, json};

use crate::providers::{AssistantReply, ProviderResponseMetadata};
use crate::state::{ConversationMessage, ToolCall};
use crate::tools::args_recovery::recover_tool_arguments;
use crate::tools::registry::ToolSpec;

mod profile_schema;

/// Provider-owned conversation state for Responses API reasoning items.
///
/// K3's state-management lesson applies at this boundary: reasoning output is
/// harness state, not display text. The Responses API requires every reasoning
/// item returned with a function call to be replayed with the subsequent tool
/// output, so we retain the exact output items and splice them back into the
/// matching assistant turn. This state is shared across the clones created by
/// `provider_call`, keeping timeout/cancellation/event policy at that chokepoint.
#[derive(Clone, Debug, Default)]
pub(crate) struct ConversationState {
    turns: Vec<StoredTurn>,
}

#[derive(Clone, Debug)]
struct StoredTurn {
    reply: AssistantReply,
    output: Vec<Value>,
    /// Whether G2 refused a call of this turn when it was parsed (Issue #1005). Always false
    /// outside a session with a schema tool, where nothing reads it.
    refused: bool,
}

impl ConversationState {
    pub(crate) fn record(&mut self, parsed: &ParsedResponse) {
        if !parsed.output.is_empty() {
            self.turns.push(StoredTurn {
                reply: parsed.reply.clone(),
                output: parsed.output.clone(),
                refused: parsed.refused,
            });
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ParsedResponse {
    pub(crate) reply: AssistantReply,
    pub(crate) metadata: ProviderResponseMetadata,
    output: Vec<Value>,
    refused: bool,
}

/// What must hold before a request leaves (Issue #1005). Only a session with a schema tool
/// checks anything: the request's calls and tool outputs must correlate by call ID.
pub(crate) fn check_request(messages: &[ConversationMessage]) -> anyhow::Result<()> {
    if profile_schema::in_session() {
        profile_schema::check_correlation(messages)?;
    }
    Ok(())
}

pub(crate) fn build_request(
    model: &str,
    messages: &[ConversationMessage],
    tools: &[ToolSpec],
    native_tools_enabled: bool,
    max_predict: usize,
    reasoning_effort: Option<&str>,
    state: &ConversationState,
) -> Value {
    let mut body = build_base_request(
        model,
        messages,
        tools,
        native_tools_enabled,
        max_predict,
        reasoning_effort,
        state,
    );
    body["store"] = Value::Bool(false);
    body["include"] = json!(["reasoning.encrypted_content"]);
    body
}

pub(crate) fn build_lm_studio_request(
    model: &str,
    messages: &[ConversationMessage],
    tools: &[ToolSpec],
    native_tools_enabled: bool,
    max_predict: usize,
    state: &ConversationState,
) -> Value {
    build_base_request(
        model,
        messages,
        tools,
        native_tools_enabled,
        max_predict,
        None,
        state,
    )
}

/// The compatible request with an explicitly declared reasoning effort as
/// `reasoning: {effort}`; OpenAI-only `store`/`include` stay absent.
pub(crate) fn build_lm_studio_request_with_effort(
    model: &str,
    messages: &[ConversationMessage],
    tools: &[ToolSpec],
    native_tools_enabled: bool,
    max_predict: usize,
    reasoning_effort: &str,
    state: &ConversationState,
) -> Value {
    build_base_request(
        model,
        messages,
        tools,
        native_tools_enabled,
        max_predict,
        Some(reasoning_effort),
        state,
    )
}

fn build_base_request(
    model: &str,
    messages: &[ConversationMessage],
    tools: &[ToolSpec],
    native_tools_enabled: bool,
    max_predict: usize,
    reasoning_effort: Option<&str>,
    state: &ConversationState,
) -> Value {
    let mut body = json!({
        "model": model,
        "input": responses_input(messages, state),
        "max_output_tokens": max_predict,
    });
    if native_tools_enabled && !tools.is_empty() {
        body["tools"] = Value::Array(tools.iter().map(profile_schema::tool_definition).collect());
    }
    if let Some(effort) = reasoning_effort {
        body["reasoning"] = json!({"effort": effort});
    }
    body
}

fn responses_input(messages: &[ConversationMessage], state: &ConversationState) -> Vec<Value> {
    if profile_schema::in_session() {
        return profile_schema::input(messages, state);
    }
    let mut input = Vec::new();
    let mut used_turns = vec![false; state.turns.len()];
    for message in messages {
        match message.role.as_str() {
            "assistant" => {
                if let Some((index, turn)) =
                    state.turns.iter().enumerate().find(|(index, turn)| {
                        !used_turns[*index] && same_reply(message, &turn.reply)
                    })
                {
                    used_turns[index] = true;
                    input.extend(turn.output.iter().cloned());
                } else {
                    push_assistant_fallback(&mut input, message);
                }
            }
            _ => push_other(&mut input, message),
        }
    }
    input
}

/// A message that is not the assistant's: a tool's output, or a message of its own role.
fn push_other(input: &mut Vec<Value>, message: &ConversationMessage) {
    match message.role.as_str() {
        "tool" => {
            if let Some(call_id) = message.tool_call_id.as_deref() {
                input.push(json!({
                    "type": "function_call_output",
                    "call_id": call_id,
                    "output": message.content,
                }));
            } else {
                input.push(message_item("user", "input_text", &message.content));
            }
        }
        role => input.push(message_item(role, "input_text", &message.content)),
    }
}

fn same_reply(message: &ConversationMessage, reply: &AssistantReply) -> bool {
    message.content == reply.content && message.tool_calls == reply.tool_calls
}

fn push_assistant_fallback(input: &mut Vec<Value>, message: &ConversationMessage) {
    if !message.content.is_empty() {
        input.push(message_item("assistant", "output_text", &message.content));
    }
    input.extend(message.tool_calls.iter().map(|call| {
        json!({
            "type": "function_call",
            "call_id": call.id,
            "name": call.name,
            "arguments": call.arguments.to_string(),
        })
    }));
}

fn message_item(role: &str, content_type: &str, content: &str) -> Value {
    json!({
        "role": role,
        "content": [{"type": content_type, "text": content}],
    })
}

/// Classifier-only detection of a Responses reply cut by the output limit
/// (Issue #1622). Existing provider events are left unchanged.
pub(crate) fn is_length_cutoff(body: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    value.get("status").and_then(Value::as_str) == Some("incomplete")
        && value
            .get("incomplete_details")
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str)
            == Some("max_output_tokens")
}

pub(crate) fn parse_response(body: &str) -> anyhow::Result<ParsedResponse> {
    parse_response_with(body, None)
}

/// The reply to a request built from `messages` and `state`. In a session with a schema tool,
/// every call ID is checked before any call is received, and a schema tool's raw arguments go
/// to G2 (Issue #1005); otherwise this is [`parse_response`].
pub(crate) fn parse_session_response(
    body: &str,
    messages: &[ConversationMessage],
    state: &ConversationState,
) -> anyhow::Result<ParsedResponse> {
    if !profile_schema::in_session() {
        return parse_response(body);
    }
    parse_response_with(body, Some((messages, state)))
}

fn parse_response_with(
    body: &str,
    session: Option<(&[ConversationMessage], &ConversationState)>,
) -> anyhow::Result<ParsedResponse> {
    // The usage is read and validated first, by the reader the wallet shares, so that a call ID,
    // tool, or parser failure below does not lose what the response reported (Issue #1006).
    let cache_write = crate::providers::usage_observation::read_responses_usage(body).cache_write;
    crate::provider_call::note_cache_write(cache_write);
    let value: Value = serde_json::from_str(body)?;
    let output = value
        .get("output")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut receiver = match session {
        Some((messages, state)) => {
            profile_schema::check_call_ids(&output, messages, state)?;
            Some(profile_schema::Receiver::new(body))
        }
        None => None,
    };
    let mut content = String::new();
    let mut tool_calls = Vec::new();
    for item in &output {
        match item.get("type").and_then(Value::as_str).unwrap_or_default() {
            "function_call" => tool_calls.push(match receiver.as_mut() {
                Some(receiver) => receiver.call(item)?,
                None => parse_function_call(item)?,
            }),
            "message" => append_message_text(item, &mut content),
            // Reasoning items are deliberately opaque. They are retained in
            // `output` and replayed byte-for-value, never rendered as prose.
            "reasoning" => {}
            _ => append_message_text(item, &mut content),
        }
    }
    if content.is_empty() {
        content = value
            .get("output_text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
    }
    let usage = value.get("usage");
    let input_tokens = usage
        .and_then(|usage| usage.get("input_tokens"))
        .and_then(Value::as_u64);
    let output_tokens = usage
        .and_then(|usage| usage.get("output_tokens"))
        .and_then(Value::as_u64);
    let metadata = ProviderResponseMetadata {
        response_id: optional_string(&value, "id"),
        model_id: optional_string(&value, "model"),
        system_fingerprint: optional_string(&value, "system_fingerprint"),
        created_epoch: epoch_value(value.get("created_at")),
        service_tier: optional_string(&value, "service_tier"),
        cached_input_tokens: usage
            .and_then(|usage| usage.get("input_tokens_details"))
            .and_then(|details| details.get("cached_tokens"))
            .and_then(Value::as_u64),
        reasoning_tokens: usage
            .and_then(|usage| usage.get("output_tokens_details"))
            .and_then(|details| details.get("reasoning_tokens"))
            .and_then(Value::as_u64),
        total_tokens: usage
            .and_then(|usage| usage.get("total_tokens"))
            .and_then(Value::as_u64),
        // Issue #947 reads a billed amount from Chat Completions only; the
        // Responses API keeps reporting none.
        billed_cost_usd: None,
        // Issue #1104: a Responses body that reports its own `finish_reason` and
        // `native_finish_reason` (as the stateless OpenRouter translation can)
        // keeps them as sent; a body that reports neither stays `None`.
        finish_reason: optional_string(&value, "finish_reason"),
        native_finish_reason: optional_string(&value, "native_finish_reason"),
        cache_write,
    };
    Ok(ParsedResponse {
        reply: AssistantReply {
            content,
            tool_calls,
            prompt_tokens: input_tokens,
            completion_tokens: output_tokens,
        },
        metadata,
        output,
        refused: receiver.is_some_and(|receiver| receiver.refused()),
    })
}

fn append_message_text(item: &Value, content: &mut String) {
    let Some(parts) = item.get("content").and_then(Value::as_array) else {
        return;
    };
    for part in parts {
        if matches!(
            part.get("type").and_then(Value::as_str),
            Some("output_text" | "text")
        ) && let Some(text) = part.get("text").and_then(Value::as_str)
        {
            content.push_str(text);
        }
    }
}

fn parse_function_call(item: &Value) -> anyhow::Result<ToolCall> {
    let name = item
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("OpenAI function_call missing name"))?
        .to_string();
    let arguments = normalize_function_arguments(item.get("arguments").cloned())?;
    Ok(ToolCall {
        id: item
            .get("call_id")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| uuid::Uuid::now_v7().to_string()),
        name: name.clone(),
        arguments: recover_tool_arguments(&name, arguments).arguments,
    })
}

fn normalize_function_arguments(value: Option<Value>) -> anyhow::Result<Value> {
    match value {
        Some(object @ Value::Object(_)) => Ok(object),
        Some(Value::String(raw)) => {
            let decoded: Value = serde_json::from_str(&raw).map_err(|error| {
                anyhow::anyhow!("OpenAI function_call arguments are not valid JSON: {error}")
            })?;
            if decoded.is_object() {
                Ok(decoded)
            } else {
                anyhow::bail!(
                    "OpenAI function_call arguments must decode to object, got {}",
                    json_type(&decoded)
                )
            }
        }
        Some(Value::Null) | None => {
            anyhow::bail!("OpenAI function_call missing arguments")
        }
        Some(other) => anyhow::bail!(
            "OpenAI function_call arguments must be object or JSON string, got {}",
            json_type(&other)
        ),
    }
}

fn optional_string(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

fn epoch_value(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    if let Some(epoch) = value.as_i64() {
        return Some(epoch);
    }
    let epoch = value.as_f64()?;
    if !epoch.is_finite() || epoch < i64::MIN as f64 || epoch >= 9_223_372_036_854_775_808.0 {
        return None;
    }
    Some(epoch.floor() as i64)
}

fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::registry::ToolRegistry;

    const RESPONSE: &str = r#"{
      "id":"resp_f0b",
      "model":"gpt-5.6-luna-2026-08-01",
      "created_at":1785542400.5,
      "service_tier":"default",
      "output":[
        {"type":"reasoning","id":"rs_1","encrypted_content":"opaque"},
        {"type":"function_call","id":"fc_1","call_id":"call_1","name":"Read","arguments":"{\"path\":\"README.md\"}"}
      ],
      "usage":{"input_tokens":11,"input_tokens_details":{"cached_tokens":3},"output_tokens":7,"output_tokens_details":{"reasoning_tokens":5},"total_tokens":18}
    }"#;

    #[test]
    fn responses_request_uses_native_tool_shape() {
        let body = build_request(
            "gpt-5.6-luna",
            &[ConversationMessage::user("inspect")],
            ToolRegistry::default().specs(),
            true,
            128,
            None,
            &ConversationState::default(),
        );

        assert_eq!(body["model"], "gpt-5.6-luna");
        assert_eq!(body["input"][0]["content"][0]["type"], "input_text");
        assert_eq!(body["tools"][0]["type"], "function");
        assert!(body["tools"][0].get("function").is_none());
        assert_eq!(body["store"], false);
        assert_eq!(body["include"][0], "reasoning.encrypted_content");
    }

    #[test]
    fn response_maps_items_and_reasoning_usage() {
        let parsed = parse_response(RESPONSE).unwrap();

        assert_eq!(parsed.reply.tool_calls[0].id, "call_1");
        assert_eq!(parsed.reply.tool_calls[0].arguments["path"], "README.md");
        assert_eq!(parsed.reply.prompt_tokens, Some(11));
        assert_eq!(parsed.reply.completion_tokens, Some(7));
        assert_eq!(parsed.metadata.response_id.as_deref(), Some("resp_f0b"));
        assert_eq!(parsed.metadata.reasoning_tokens, Some(5));
        assert_eq!(parsed.metadata.cached_input_tokens, Some(3));
        assert_eq!(parsed.metadata.total_tokens, Some(18));
    }

    #[test]
    fn epoch_value_rejects_out_of_range_and_non_numeric_numbers() {
        assert_eq!(epoch_value(Some(&json!(1785542400))), Some(1785542400));
        assert_eq!(epoch_value(Some(&json!(1785542400.5))), Some(1785542400));
        assert_eq!(epoch_value(Some(&json!(1e30))), None);
        assert_eq!(epoch_value(Some(&json!(-1e30))), None);
        assert_eq!(epoch_value(Some(&json!("1785542400"))), None);
        assert_eq!(epoch_value(None), None);
    }

    #[test]
    fn reasoning_item_is_replayed_before_function_output() {
        let parsed = parse_response(RESPONSE).unwrap();
        let mut state = ConversationState::default();
        state.record(&parsed);
        let messages = vec![
            ConversationMessage::user("inspect"),
            ConversationMessage::assistant(
                parsed.reply.content.clone(),
                parsed.reply.tool_calls.clone(),
            ),
            ConversationMessage::tool_result("Read", Some("call_1"), "contents"),
        ];
        let body = build_request(
            "gpt-5.6-luna",
            &messages,
            ToolRegistry::default().specs(),
            true,
            128,
            Some("high"),
            &state,
        );

        assert_eq!(body["input"][1]["type"], "reasoning");
        assert_eq!(body["input"][1]["encrypted_content"], "opaque");
        assert_eq!(body["input"][2]["type"], "function_call");
        assert_eq!(body["input"][3]["type"], "function_call_output");
        assert_eq!(body["input"][3]["call_id"], "call_1");
        assert_eq!(body["reasoning"]["effort"], "high");
    }

    #[test]
    fn message_and_output_text_fallback_do_not_duplicate_content() {
        let with_message = parse_response(
            r#"{"output_text":"hello","output":[{"type":"message","content":[{"type":"output_text","text":"hello"}]}]}"#,
        )
        .unwrap();
        let fallback = parse_response(r#"{"output_text":"fallback"}"#).unwrap();

        assert_eq!(with_message.reply.content, "hello");
        assert_eq!(fallback.reply.content, "fallback");
    }

    #[test]
    fn length_cutoff_requires_incomplete_and_max_output_tokens() {
        assert!(is_length_cutoff(
            r#"{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"}}"#
        ));
        assert!(!is_length_cutoff(r#"{"status":"completed"}"#));
        assert!(!is_length_cutoff(
            r#"{"status":"incomplete","incomplete_details":{"reason":"content_filter"}}"#
        ));
        assert!(!is_length_cutoff(r#"{"status":"incomplete"}"#));
        assert!(!is_length_cutoff("not json"));
    }
}

/// Issue #1006: the usage is read before the call IDs, G2, and the tools, so a reply that then
/// fails or is refused still reports its cache write on the turn's own path.
#[cfg(test)]
mod usage_first_tests {
    use serde_json::{Value, json};

    use super::{ConversationState, parse_session_response};
    use crate::provider_call::noting_cache_write;
    use crate::providers::usage_observation::{CacheWriteObservation, CacheWriteTtl};
    use crate::state::ConversationMessage;
    use crate::tools::profile_tools::schema::invocation::provider_test_support::schema_state;
    use crate::tools::profile_tools::schema::invocation::{enter_session, for_provider_worker};

    const WRITTEN: CacheWriteObservation = CacheWriteObservation {
        total: 9,
        ttl: Some(CacheWriteTtl {
            ttl_30m: 4,
            ttl_12h: 5,
        }),
    };

    fn reply(output: Value, extra: Value) -> String {
        let mut value = json!({
            "id": "resp_1",
            "model": "m",
            "output": output,
            "usage": {
                "input_tokens": 20,
                "input_tokens_details": {"cached_tokens": 1, "cache_write_tokens": 9,
                    "cache_write_tokens_details": {"ttl_30m_tokens": 4, "ttl_12h_tokens": 5}},
                "output_tokens": 3,
                "total_tokens": 23
            }
        });
        for (key, item) in extra.as_object().unwrap() {
            value[key] = item.clone();
        }
        value.to_string()
    }

    fn call(id: &str, name: &str, arguments: &str) -> Value {
        json!({"type": "function_call", "id": "fc", "call_id": id, "name": name, "arguments": arguments})
    }

    #[test]
    fn a_reply_that_fails_or_is_refused_after_the_usage_still_reports_it() {
        let history = vec![ConversationMessage::user("x")];
        let stored = ConversationState::default();
        // A parser error: a call with no name.
        let (parsed, observed) = noting_cache_write(|| {
            parse_session_response(
                &reply(
                    json!([{"type": "function_call", "call_id": "c", "arguments": "{}"}]),
                    json!({}),
                ),
                &history,
                &stored,
            )
        });
        assert!(parsed.is_err());
        assert_eq!(observed, Some(WRITTEN));
        // An incomplete reply with no visible text.
        let (parsed, observed) = noting_cache_write(|| {
            parse_session_response(
                &reply(json!([]), json!({"status": "incomplete"})),
                &history,
                &stored,
            )
        });
        let parsed = parsed.unwrap();
        assert!(parsed.reply.content.is_empty());
        assert_eq!(parsed.metadata.cache_write, Some(WRITTEN));
        assert_eq!(observed, Some(WRITTEN));

        // In a session with a schema tool: a call ID that does not correlate, and a call G2
        // refuses.
        let state = schema_state();
        let _scope = enter_session(state.clone());
        for_provider_worker();
        let (parsed, observed) = noting_cache_write(|| {
            parse_session_response(
                &reply(
                    json!([
                        call("same", "T", r#"{"s":"v"}"#),
                        call("same", "T", r#"{"s":"v"}"#)
                    ]),
                    json!({}),
                ),
                &history,
                &stored,
            )
        });
        assert!(parsed.is_err(), "a duplicate call ID fails the reply");
        assert_eq!(observed, Some(WRITTEN));
        for_provider_worker();
        let (parsed, observed) = noting_cache_write(|| {
            parse_session_response(
                &reply(json!([call("new", "T", r#"{"s":1}"#)]), json!({})),
                &history,
                &stored,
            )
        });
        assert!(
            parsed.unwrap().refused,
            "G2 refuses a call its schema does not take"
        );
        assert_eq!(observed, Some(WRITTEN));
    }

    #[test]
    fn a_reply_with_no_valid_cache_write_reports_none() {
        let history = vec![ConversationMessage::user("x")];
        let stored = ConversationState::default();
        for usage in [
            json!({"input_tokens": 2, "input_tokens_details": {"cached_tokens": 0}, "output_tokens": 1}),
            json!({"input_tokens": 2, "input_tokens_details": {"cached_tokens": 0, "cache_write_tokens": null}, "output_tokens": 1}),
            json!({"input_tokens": 2, "input_tokens_details": {"cached_tokens": 0, "cache_write_tokens": "2"}, "output_tokens": 1}),
        ] {
            let body = json!({"id": "r", "output": [], "usage": usage}).to_string();
            let (parsed, observed) =
                noting_cache_write(|| parse_session_response(&body, &history, &stored));
            assert_eq!(parsed.unwrap().metadata.cache_write, None, "{usage}");
            assert_eq!(observed, None, "{usage}");
        }
    }
}
