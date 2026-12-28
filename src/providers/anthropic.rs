//! The built-in Anthropic (Claude) provider (Issue #1367).
//!
//! Sends the Messages API (`POST /v1/messages`) with a pinned `anthropic-version`
//! and the API-required `max_tokens`. The base URL is a production constant; only
//! `#[cfg(test)] for_test` points a client at a loopback mock, so a run can never
//! redirect this provider.

use std::fmt;
use std::path::PathBuf;

use anyhow::bail;
use reqwest::Client;
use serde_json::{Value, json};

use crate::config::{Config, Provider, load_process_api_key};
use crate::eval_events;
use crate::state::{ConversationMessage, ToolCall};
use crate::tools::args_recovery::recover_tool_arguments;
use crate::tools::registry::ToolSpec;

use super::parsing::sanitize_schema;
use super::streaming::{CancelToken, HttpCall};
use super::{AssistantReply, ChatClient, ProviderResponseMetadata};

pub(crate) const ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
pub(crate) const ANTHROPIC_VERSION: &str = "2023-06-01";

/// The run's HTTP client. It follows no redirect: reqwest strips `authorization`
/// on a cross-host redirect but not a custom `x-api-key`, so a 307/308 must stay
/// a terminal status and never carry the key to another host.
fn build_http_client(timeout_secs: u64) -> reqwest::Result<Client> {
    let timeout = std::time::Duration::from_secs(timeout_secs);
    Client::builder()
        .connect_timeout(timeout)
        .timeout(timeout)
        .pool_max_idle_per_host(0)
        .redirect(reqwest::redirect::Policy::none())
        .build()
}

#[derive(Clone)]
pub struct AnthropicClient {
    api_key: String,
    http: Client,
    cancel: CancelToken,
    base_url: String,
    max_predict: usize,
    retries: usize,
    /// The run's timeout, kept so a single-shot review can rebuild its client.
    timeout_secs: u64,
    /// Issue #1123: set on a review's single-shot clone, so this client emits no
    /// eval event of its own during the review.
    evals_suppressed: bool,
    eval_events_path: Option<PathBuf>,
    response_metadata: Option<ProviderResponseMetadata>,
    last_length_cutoff: bool,
}

impl fmt::Debug for AnthropicClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AnthropicClient")
            .field("api_key", &"<redacted>")
            .field("base_url", &self.base_url)
            .field("max_predict", &self.max_predict)
            .field("retries", &self.retries)
            .field("eval_events_path", &self.eval_events_path)
            .finish_non_exhaustive()
    }
}

impl AnthropicClient {
    pub fn from_env(config: &Config) -> anyhow::Result<Self> {
        // The OpenAI path: process environment then the credentials store, never
        // the workspace `.env`.
        let api_key = load_process_api_key("ANTHROPIC_API_KEY")?;
        let http = build_http_client(config.chat_timeout_secs)?;
        Ok(Self {
            api_key,
            http,
            cancel: CancelToken::default(),
            base_url: ANTHROPIC_BASE_URL.to_string(),
            max_predict: config.num_predict,
            retries: config.chat_retries,
            timeout_secs: config.chat_timeout_secs,
            evals_suppressed: false,
            eval_events_path: config.eval_events_path.clone(),
            response_metadata: None,
            last_length_cutoff: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn for_test(base_url: impl Into<String>) -> Self {
        Self {
            api_key: "sk-ant-test-not-a-key".to_string(),
            http: build_http_client(2).expect("test Anthropic client"),
            cancel: CancelToken::default(),
            base_url: base_url.into(),
            max_predict: 64,
            retries: 0,
            timeout_secs: 2,
            evals_suppressed: false,
            eval_events_path: None,
            response_metadata: None,
            last_length_cutoff: false,
        }
    }

    fn eval_path(&self) -> Option<&std::path::Path> {
        if self.evals_suppressed {
            None
        } else {
            self.eval_events_path.as_deref()
        }
    }

    fn redacted_snippet(&self, value: &str) -> String {
        eval_events::body_snippet(&value.replace(&self.api_key, "<redacted>"))
    }

    /// The `error.type` of a provider error body, for the eval event only: control
    /// characters removed, cut to 64 characters, and the key scrubbed. It never
    /// reaches a user-facing message.
    fn sanitized_error_type(&self, body: &str) -> Option<String> {
        let parsed: Value = serde_json::from_str(body).ok()?;
        let kind = parsed
            .get("error")
            .and_then(|error| error.get("type"))
            .and_then(Value::as_str)?;
        // Scrub before truncating: a key longer than 64 characters, or one that
        // crosses the cut, must not leave its prefix in the event.
        let kind = if self.api_key.is_empty() {
            kind.to_string()
        } else {
            kind.replace(&self.api_key, "<redacted>")
        };
        let cleaned = kind
            .chars()
            .map(|character| {
                if character.is_control() {
                    '?'
                } else {
                    character
                }
            })
            .take(64)
            .collect::<String>();
        Some(cleaned)
    }

    /// The internal send used by `chat` and by the unit tests, so no test calls
    /// the trait's `chat` directly.
    fn send(
        &mut self,
        model: &str,
        messages: &[ConversationMessage],
        tools: &[ToolSpec],
        native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        self.response_metadata = None;
        self.last_length_cutoff = false;
        let use_native_tools = native_tools_enabled && !tools.is_empty();
        let body = match build_messages_request(
            model,
            messages,
            tools,
            use_native_tools,
            self.max_predict,
        ) {
            Ok(body) => body,
            Err(error) => {
                eval_events::emit(
                    self.eval_path(),
                    json!({
                        "event": "provider_error",
                        "provider": "anthropic",
                        "model": model,
                        "error_kind": "request_mapping",
                        "message": self.redacted_snippet(&error.to_string()),
                    }),
                );
                return Err(error);
            }
        };
        eval_events::emit(
            self.eval_path(),
            json!({
                "event": "provider_request",
                "provider": "anthropic",
                "model": model,
                "tools": if use_native_tools { tools.len() } else { 0 },
            }),
        );
        let url = format!("{}/v1/messages", self.base_url);
        let call = HttpCall::new(&self.cancel)?;
        for attempt in 0..=self.retries {
            match call.run(async {
                self.http
                    .post(&url)
                    .header("x-api-key", &self.api_key)
                    .header("anthropic-version", ANTHROPIC_VERSION)
                    .header("content-type", "application/json")
                    .json(&body)
                    .send()
                    .await
            })? {
                Ok(response) if response.status().is_success() => {
                    let text = match call.run(response.text())? {
                        Ok(text) => text,
                        Err(error) => {
                            let message = self.redacted_snippet(&error.to_string());
                            eval_events::emit(
                                self.eval_path(),
                                json!({
                                    "event": "provider_error",
                                    "provider": "anthropic",
                                    "model": model,
                                    "error_kind": "network",
                                    "message": message.clone(),
                                }),
                            );
                            return Err(super::guidance::connection_error(
                                Provider::Anthropic,
                                &self.base_url,
                                message,
                            ));
                        }
                    };
                    match parse_response(&text) {
                        Ok((reply, metadata)) => {
                            self.last_length_cutoff =
                                metadata.finish_reason.as_deref() == Some("max_tokens");
                            self.response_metadata = Some(metadata);
                            eval_events::emit(
                                self.eval_path(),
                                json!({
                                    "event": "provider_response",
                                    "provider": "anthropic",
                                    "model": model,
                                    "attempt": attempt + 1,
                                    "tool_calls": reply.tool_calls.len(),
                                }),
                            );
                            return Ok(reply);
                        }
                        Err(error) => {
                            eval_events::emit(
                                self.eval_path(),
                                json!({
                                    "event": "provider_parse_error",
                                    "provider": "anthropic",
                                    "model": model,
                                    "error_kind": "provider_parse_error",
                                    "message": self.redacted_snippet(&error.to_string()),
                                }),
                            );
                            return Err(error);
                        }
                    }
                }
                Ok(response)
                    if attempt == self.retries
                        || !is_retryable_status(response.status().as_u16()) =>
                {
                    let status = response.status();
                    let response_body = call.run(response.text())?.unwrap_or_default();
                    eval_events::emit(
                        self.eval_path(),
                        json!({
                            "event": "provider_error",
                            "provider": "anthropic",
                            "model": model,
                            "status": status.as_u16(),
                            "error_kind": "http_status",
                            "error_type": self.sanitized_error_type(&response_body),
                            "attempt": attempt + 1,
                            "retry_exhausted": attempt == self.retries,
                            "retryable": is_retryable_status(status.as_u16()),
                        }),
                    );
                    return Err(super::guidance::http_status_error(
                        Provider::Anthropic,
                        model,
                        status,
                    ));
                }
                Ok(response) => {
                    let status = response.status();
                    eval_events::emit(
                        self.eval_path(),
                        json!({
                            "event": "provider_retry",
                            "provider": "anthropic",
                            "model": model,
                            "status": status.as_u16(),
                            "error_kind": "http_status",
                            "attempt": attempt + 1,
                            "retryable": true,
                        }),
                    );
                }
                Err(error) if attempt == self.retries => {
                    let message = self.redacted_snippet(&error.to_string());
                    eval_events::emit(
                        self.eval_path(),
                        json!({
                            "event": "provider_error",
                            "provider": "anthropic",
                            "model": model,
                            "error_kind": "network",
                            "attempt": attempt + 1,
                            "retry_exhausted": true,
                            "message": message.clone(),
                        }),
                    );
                    return Err(super::guidance::connection_error(
                        Provider::Anthropic,
                        &self.base_url,
                        message,
                    ));
                }
                Err(error) => {
                    eval_events::emit(
                        self.eval_path(),
                        json!({
                            "event": "provider_retry",
                            "provider": "anthropic",
                            "model": model,
                            "error_kind": "network",
                            "attempt": attempt + 1,
                            "message": self.redacted_snippet(&error.to_string()),
                        }),
                    );
                }
            }
        }
        unreachable!("retry loop always returns or bails")
    }
}

impl ChatClient for AnthropicClient {
    fn label(&self) -> &str {
        "anthropic"
    }

    fn boxed_clone(&self) -> Box<dyn ChatClient> {
        // A clone gets its own cancel token and no carried metadata; a metadata
        // take on one clone must never consume the parent's.
        let mut clone = self.clone();
        clone.cancel = CancelToken::default();
        clone.response_metadata = None;
        Box::new(clone)
    }

    fn single_shot(&mut self) -> anyhow::Result<()> {
        // One send, no redirect: the review's dedicated client, its retry budget
        // zeroed, and no eval event of the review.
        self.http = super::streaming::single_shot_http_client(self.timeout_secs)?;
        self.retries = 0;
        self.evals_suppressed = true;
        Ok(())
    }

    fn supports_native_tools(&self, _model: &str) -> bool {
        true
    }

    fn allows_xml_fallback(&self) -> bool {
        false
    }

    fn set_cancel_token(&mut self, token: CancelToken) {
        self.cancel = token;
    }

    fn take_response_metadata(&mut self) -> Option<ProviderResponseMetadata> {
        self.response_metadata.take()
    }

    fn take_length_cutoff(&mut self) -> bool {
        std::mem::take(&mut self.last_length_cutoff)
    }

    fn chat(
        &mut self,
        model: &str,
        messages: &[ConversationMessage],
        tools: &[ToolSpec],
        native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        self.send(model, messages, tools, native_tools_enabled)
    }
}

fn is_retryable_status(status: u16) -> bool {
    matches!(status, 429 | 500 | 502 | 503 | 504 | 529)
}

struct AssembledMessage {
    role: &'static str,
    blocks: Vec<Value>,
}

/// Builds a Messages API request body. With `use_native_tools` false the request
/// carries no `tools` and no `tool_use` / `tool_result` block: tool calls and
/// tool results become plain text, because the API rejects those blocks without
/// a `tools` declaration.
pub(crate) fn build_messages_request(
    model: &str,
    messages: &[ConversationMessage],
    tools: &[ToolSpec],
    use_native_tools: bool,
    max_predict: usize,
) -> anyhow::Result<Value> {
    let system_text = messages
        .iter()
        .filter(|message| matches!(message.role.as_str(), "system" | "developer"))
        .map(|message| message.content.as_str())
        .filter(|content| !content.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let mut assembled: Vec<AssembledMessage> = Vec::new();
    // The `tool_use` ids emitted by the immediately preceding assistant message.
    // A `tool` message matches only against these, and any other message clears
    // them.
    let mut pending_tool_ids: Vec<String> = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        match message.role.as_str() {
            "system" | "developer" => {}
            "assistant" => {
                let mut blocks = Vec::new();
                if !message.content.is_empty() {
                    blocks.push(json!({"type": "text", "text": message.content}));
                }
                let mut emitted_tool_ids = Vec::new();
                if use_native_tools && !message.tool_calls.is_empty() {
                    let answered = answered_tool_ids(messages, index);
                    for call in &message.tool_calls {
                        if answered.iter().any(|id| id == &call.id) {
                            blocks.push(json!({
                                "type": "tool_use",
                                "id": call.id,
                                "name": call.name,
                                "input": tool_use_input(&call.arguments),
                            }));
                            emitted_tool_ids.push(call.id.clone());
                        } else {
                            // An interrupted history leaves a `tool_use` with no
                            // matching `tool_result`; the API rejects that, so a
                            // plain text note replaces it.
                            blocks.push(text_block(format!(
                                "tool call ({}):\n{}",
                                call.name, call.arguments
                            )));
                        }
                    }
                } else if !use_native_tools {
                    for call in &message.tool_calls {
                        blocks.push(text_block(format!(
                            "tool call ({}):\n{}",
                            call.name, call.arguments
                        )));
                    }
                }
                pending_tool_ids = emitted_tool_ids;
                append_blocks(&mut assembled, "assistant", blocks);
            }
            "tool" => {
                // A matching id is consumed, so a duplicated tool result cannot
                // produce a second `tool_result` with the same `tool_use_id`.
                let matched_at = if use_native_tools {
                    message
                        .tool_call_id
                        .as_deref()
                        .and_then(|id| pending_tool_ids.iter().position(|pending| pending == id))
                } else {
                    None
                };
                let matched = matched_at.is_some();
                if let Some(position) = matched_at {
                    pending_tool_ids.remove(position);
                }
                let block = if matched {
                    json!({
                        "type": "tool_result",
                        "tool_use_id": message.tool_call_id,
                        "content": message.content,
                    })
                } else {
                    let name = message.name.as_deref().unwrap_or("tool");
                    text_block(format!("tool result ({name}):\n{}", message.content))
                };
                append_blocks(&mut assembled, "user", vec![block]);
            }
            _ => {
                if !message.content.is_empty() {
                    append_blocks(&mut assembled, "user", vec![text_block(&message.content)]);
                }
                pending_tool_ids.clear();
            }
        }
    }
    if assembled.is_empty() {
        bail!("Anthropic request has no messages to send");
    }
    if assembled[0].role == "assistant" {
        assembled.insert(
            0,
            AssembledMessage {
                role: "user",
                blocks: vec![text_block("(continuing)")],
            },
        );
    }
    let messages = assembled
        .into_iter()
        .map(|message| json!({"role": message.role, "content": message.blocks}))
        .collect::<Vec<_>>();
    let mut body = json!({
        "model": model,
        "max_tokens": max_predict,
        "messages": messages,
    });
    if !system_text.is_empty() {
        body["system"] = Value::String(system_text);
    }
    if use_native_tools {
        body["tools"] = Value::Array(
            tools
                .iter()
                .map(|tool| {
                    json!({
                        "name": tool.function.name,
                        "description": tool.function.description,
                        "input_schema": sanitize_schema(&tool.function.parameters),
                    })
                })
                .collect(),
        );
    }
    Ok(body)
}

fn text_block(text: impl Into<String>) -> Value {
    json!({"type": "text", "text": text.into()})
}

fn append_blocks(
    assembled: &mut Vec<AssembledMessage>,
    role: &'static str,
    mut blocks: Vec<Value>,
) {
    if blocks.is_empty() {
        return;
    }
    if role == "user" {
        // A combined user turn lists its tool_result blocks before its text
        // blocks; the order inside each group is kept.
        blocks.sort_by_key(|block| !is_tool_result(block));
    }
    match assembled.last_mut() {
        Some(last) if last.role == role => {
            last.blocks.extend(blocks);
            if role == "user" {
                last.blocks.sort_by_key(|block| !is_tool_result(block));
            }
        }
        _ => assembled.push(AssembledMessage { role, blocks }),
    }
}

fn is_tool_result(block: &Value) -> bool {
    block.get("type").and_then(Value::as_str) == Some("tool_result")
}

/// The `tool_use` ids answered by the consecutive `tool` messages right after
/// `index`.
fn answered_tool_ids(messages: &[ConversationMessage], index: usize) -> Vec<String> {
    messages
        .iter()
        .skip(index + 1)
        .take_while(|message| message.role == "tool")
        .filter_map(|message| message.tool_call_id.clone())
        .collect()
}

/// A `ToolCall.arguments` value as a `tool_use.input` object.
fn tool_use_input(arguments: &Value) -> Value {
    match arguments {
        Value::Object(_) => arguments.clone(),
        Value::String(text) => match serde_json::from_str::<Value>(text) {
            Ok(decoded @ Value::Object(_)) => decoded,
            _ => json!({"arguments": arguments}),
        },
        _ => json!({"arguments": arguments}),
    }
}

fn parse_response(body: &str) -> anyhow::Result<(AssistantReply, ProviderResponseMetadata)> {
    let value: Value = serde_json::from_str(body)?;
    if value.get("error").is_some() {
        bail!("Anthropic response contained an error object");
    }
    let mut content = String::new();
    let mut tool_calls = Vec::new();
    if let Some(blocks) = value.get("content").and_then(Value::as_array) {
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(text) = block.get("text").and_then(Value::as_str) {
                        content.push_str(text);
                    }
                }
                Some("tool_use") => {
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .ok_or_else(|| anyhow::anyhow!("Anthropic tool_use missing name"))?;
                    let id = block
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
                    let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                    let arguments = recover_tool_arguments(name, input).arguments;
                    tool_calls.push(ToolCall {
                        id,
                        name: name.to_string(),
                        arguments,
                    });
                }
                _ => {}
            }
        }
    }
    let usage = value.get("usage");
    let input_tokens = usage
        .and_then(|usage| usage.get("input_tokens"))
        .and_then(Value::as_u64);
    let output_tokens = usage
        .and_then(|usage| usage.get("output_tokens"))
        .and_then(Value::as_u64);
    // Cache tokens are provider metadata only. `prompt_tokens` stays the plain
    // `input_tokens`, never a cache-inflated count.
    let cached_input_tokens = usage
        .and_then(|usage| usage.get("cache_read_input_tokens"))
        .and_then(Value::as_u64);
    let total_tokens = match (input_tokens, output_tokens) {
        (Some(input), Some(output)) => input.checked_add(output),
        _ => None,
    };
    let metadata = ProviderResponseMetadata {
        response_id: value.get("id").and_then(Value::as_str).map(str::to_string),
        model_id: value
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_string),
        cached_input_tokens,
        total_tokens,
        finish_reason: value
            .get("stop_reason")
            .and_then(Value::as_str)
            .map(str::to_string),
        ..Default::default()
    };
    let reply = AssistantReply {
        content,
        tool_calls,
        prompt_tokens: input_tokens,
        completion_tokens: output_tokens,
    };
    Ok((reply, metadata))
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::tools::registry::ToolRegistry;

    /// Serve one request with the given status line, extra headers, and body, and
    /// return the raw request the client sent.
    fn serve_response(
        status_line: String,
        headers: String,
        body: String,
    ) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .expect("read timeout");
            let mut data = Vec::new();
            let mut buffer = [0_u8; 4096];
            loop {
                let read = stream.read(&mut buffer).expect("request");
                if read == 0 {
                    break;
                }
                data.extend_from_slice(&buffer[..read]);
                let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") else {
                    continue;
                };
                let head = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
                let length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .and_then(|value| value.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if data.len() >= end + 4 + length {
                    break;
                }
            }
            write!(
                stream,
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .expect("response");
            stream.flush().expect("flush");
            String::from_utf8_lossy(&data).to_string()
        });
        (format!("http://{address}"), handle)
    }

    fn serve_once(
        status: &'static str,
        body: impl Into<String>,
    ) -> (String, std::thread::JoinHandle<String>) {
        serve_response(status.to_string(), String::new(), body.into())
    }

    fn serve_redirect(location: &str) -> (String, std::thread::JoinHandle<String>) {
        serve_response(
            "307 Temporary Redirect".to_string(),
            format!("Location: {location}\r\n"),
            String::new(),
        )
    }

    /// A loopback server that counts every request it receives and answers it, so
    /// a regression that builds and sends a client is visible as a count above
    /// zero instead of a hang.
    struct CountingServer {
        base_url: String,
        requests: std::sync::Arc<AtomicUsize>,
        stop: std::sync::Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl CountingServer {
        fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
            listener.set_nonblocking(true).expect("nonblocking");
            let base_url = format!("http://{}", listener.local_addr().expect("address"));
            let requests = std::sync::Arc::new(AtomicUsize::new(0));
            let stop = std::sync::Arc::new(AtomicBool::new(false));
            let counted = requests.clone();
            let stopped = stop.clone();
            let handle = std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !stopped.load(Ordering::SeqCst) && Instant::now() < deadline {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            counted.fetch_add(1, Ordering::SeqCst);
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                            let mut buffer = [0_u8; 4096];
                            let _ = stream.read(&mut buffer);
                            let body = r#"{"id":"msg_mock","content":[],"usage":{"input_tokens":1,"output_tokens":1}}"#;
                            let _ = write!(
                                stream,
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.flush();
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                base_url,
                requests,
                stop,
                handle: Some(handle),
            }
        }

        fn base_url(&self) -> &str {
            &self.base_url
        }

        fn finish(mut self) -> usize {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
            self.requests.load(Ordering::SeqCst)
        }
    }

    fn config_from(root: &std::path::Path, args: &[&str]) -> anyhow::Result<Config> {
        let cwd = root.to_string_lossy().into_owned();
        let state = root.join("state").to_string_lossy().into_owned();
        let mut argv = vec![
            "commandagent".to_string(),
            "--cwd".to_string(),
            cwd,
            "--state-dir".to_string(),
            state,
        ];
        argv.extend(args.iter().map(|arg| arg.to_string()));
        let parsed = crate::provider_cli::parse_from(argv).expect("cli");
        Config::from_cli(parsed.cli)
    }

    /// If a refusal regressed and a config resolved, this sends once to the
    /// counting server so the test fails on the observed request.
    fn send_probe_to_mock(mock: &CountingServer) {
        let mut client = AnthropicClient::for_test(mock.base_url());
        let _ = client.send(
            "claude-test",
            &[ConversationMessage::user("hi")],
            &[],
            false,
        );
    }

    /// A `usage_tariff` (Responses) wallet on the run, in its own ledger
    /// directory. Only the direct Responses route is countable under it.
    fn holding_a_responses_wallet(config: &mut Config, root: &std::path::Path) {
        use crate::structured_budget::ledger::{CommandWrites, LedgerEntry};
        use crate::structured_budget::ledger_v2::LedgerOpenV2;
        use crate::structured_budget::policy_v2::RunBudgetPolicyV2;
        use crate::structured_budget::policy_v2::test_support::{
            WALLET as WALLET_V2, policy_v2_value,
        };
        use crate::structured_budget::test_support::FakeClock;
        use crate::structured_budget::transport::RunBudgetHandle;
        use crate::tools::os_sandbox::SandboxPolicy;

        let mut value = policy_v2_value();
        value["ledger_dir"] = json!(root.join("ledgers").to_str().unwrap());
        let policy = RunBudgetPolicyV2::decode(value.to_string().as_bytes(), WALLET_V2).unwrap();
        let workspace = config.workspace_root.clone();
        let run_tmp = root.join("run-tmp");
        std::fs::create_dir_all(&run_tmp).unwrap();
        let writes = SandboxPolicy::with_home(&workspace, &run_tmp, root.join("home"));
        let handle = RunBudgetHandle::open_responses(LedgerOpenV2 {
            policy: std::sync::Arc::new(policy),
            workspace: &workspace,
            explicit_profile: None,
            entry: LedgerEntry::Fresh,
            clock: FakeClock::at(1),
            command_writes: Some(CommandWrites::of(writes)),
        })
        .unwrap();
        config.field_sources.run_budget = Some(std::sync::Arc::new(handle));
    }

    /// A provider-billed (`ProviderBilled`) wallet on the run.
    fn holding_a_provider_billed_wallet(config: &mut Config, root: &std::path::Path) {
        use crate::structured_budget::ledger::{CommandWrites, LedgerEntry, LedgerOpen};
        use crate::structured_budget::policy::RunBudgetPolicy;
        use crate::structured_budget::test_support::{FakeClock, WALLET, policy_value};
        use crate::structured_budget::transport::RunBudgetHandle;
        use crate::tools::os_sandbox::SandboxPolicy;

        let mut value = policy_value();
        value["ledger_dir"] = json!(root.join("ledgers").to_str().unwrap());
        let policy = RunBudgetPolicy::decode(value.to_string().as_bytes(), WALLET).unwrap();
        let workspace = config.workspace_root.clone();
        let run_tmp = root.join("run-tmp");
        std::fs::create_dir_all(&run_tmp).unwrap();
        let writes = SandboxPolicy::with_home(&workspace, &run_tmp, root.join("home"));
        let handle = RunBudgetHandle::open(LedgerOpen {
            policy: std::sync::Arc::new(policy),
            workspace: &workspace,
            explicit_profile: None,
            entry: LedgerEntry::Fresh,
            clock: FakeClock::at(1),
            command_writes: Some(CommandWrites::of(writes)),
        })
        .unwrap();
        config.field_sources.run_budget = Some(std::sync::Arc::new(handle));
    }

    #[test]
    fn think_with_only_anthropic_roles_is_refused_before_the_mock() {
        let mock = CountingServer::start();
        let root = tempfile::tempdir().unwrap();
        let config = config_from(
            root.path(),
            &["--provider", "anthropic", "--model", "claude-x", "--think"],
        );
        if config.is_ok() {
            send_probe_to_mock(&mock);
        }
        let error = config.unwrap_err().to_string();
        assert!(
            error.contains("--think requires provider or planner_provider to be ollama"),
            "{error}"
        );
        assert_eq!(mock.finish(), 0, "a refused run must send no request");
    }

    #[test]
    fn responses_api_with_an_anthropic_role_is_refused_before_the_mock() {
        let mock = CountingServer::start();

        let root = tempfile::tempdir().unwrap();
        let executor = config_from(
            root.path(),
            &[
                "--provider",
                "anthropic",
                "--model",
                "claude-x",
                "--api",
                "responses",
            ],
        );
        if executor.is_ok() {
            send_probe_to_mock(&mock);
        }
        assert!(executor.unwrap_err().to_string().contains("Responses API"));

        let root = tempfile::tempdir().unwrap();
        let planner = config_from(
            root.path(),
            &[
                "--provider",
                "ollama",
                "--model",
                "qwen3",
                "--planner-provider",
                "anthropic",
                "--planner-model",
                "claude-x",
                "--api",
                "responses",
            ],
        );
        if planner.is_ok() {
            send_probe_to_mock(&mock);
        }
        assert!(planner.unwrap_err().to_string().contains("Responses API"));

        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join(".commandagent")).unwrap();
        std::fs::write(
            root.path().join(".commandagent/config.toml"),
            r#"
[preset.cls]
provider = "ollama"
model = "qwen3"
planner_provider = "ollama"
planner_model = "qwen3"
classifier_provider = "anthropic"
classifier_model = "claude-x"
"#,
        )
        .unwrap();
        let classifier = config_from(root.path(), &["--preset", "cls", "--api", "responses"]);
        if classifier.is_ok() {
            send_probe_to_mock(&mock);
        }
        assert!(
            classifier
                .unwrap_err()
                .to_string()
                .contains("Responses API")
        );

        assert_eq!(mock.finish(), 0, "a refused run must send no request");
    }

    #[test]
    fn responses_run_budget_with_anthropic_is_refused_before_the_mock() {
        let mock = CountingServer::start();
        let base = tempfile::tempdir().unwrap();
        let workspace = base.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let mut config = config_from(
            &workspace,
            &["--provider", "anthropic", "--model", "claude-x"],
        )
        .expect("anthropic config");
        holding_a_responses_wallet(&mut config, base.path());

        let outcome = crate::providers::client_from_config_for_role(
            &config,
            crate::config::ProviderRole::Executor,
        );
        if outcome.is_ok() {
            send_probe_to_mock(&mock);
        }
        let error = outcome
            .err()
            .expect("the wallet must refuse the client")
            .to_string();
        assert!(
            error.contains("the run budget refused the client"),
            "{error}"
        );
        assert!(error.contains("RouteNotCountable"), "{error}");
        assert_eq!(mock.finish(), 0, "a refused run must send no request");
    }

    #[test]
    fn provider_billed_run_budget_with_anthropic_is_refused_before_the_mock() {
        let mock = CountingServer::start();
        let base = tempfile::tempdir().unwrap();
        let workspace = base.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let mut config = config_from(
            &workspace,
            &["--provider", "anthropic", "--model", "claude-x"],
        )
        .expect("anthropic config");
        holding_a_provider_billed_wallet(&mut config, base.path());

        let outcome = crate::providers::client_from_config_for_role(
            &config,
            crate::config::ProviderRole::Executor,
        );
        if outcome.is_ok() {
            send_probe_to_mock(&mock);
        }
        let error = outcome
            .err()
            .expect("the wallet must refuse the client")
            .to_string();
        assert!(
            error.contains("the run budget refused the client"),
            "{error}"
        );
        assert!(error.contains("RouteNotCountable"), "{error}");
        assert_eq!(mock.finish(), 0, "a refused run must send no request");
    }

    #[test]
    fn a_missing_anthropic_model_is_refused_before_the_mock() {
        let mock = CountingServer::start();
        let root = tempfile::tempdir().unwrap();
        let config = config_from(root.path(), &["--provider", "anthropic"]);
        if config.is_ok() {
            send_probe_to_mock(&mock);
        }
        let error = config.unwrap_err().to_string();
        assert!(error.contains("no built-in default model"), "{error}");
        assert_eq!(mock.finish(), 0, "a refused run must send no request");
    }

    #[test]
    fn a_redirect_is_not_followed_and_does_not_carry_the_key() {
        let second = CountingServer::start();
        let location = format!("{}/v1/messages", second.base_url());
        let (base_url, server) = serve_redirect(&location);
        let mut client = AnthropicClient::for_test(base_url);
        let error = client
            .send(
                "claude-test",
                &[ConversationMessage::user("hi")],
                &[],
                false,
            )
            .unwrap_err()
            .to_string();
        server.join().unwrap();

        assert!(error.contains("HTTP 307"), "{error}");
        assert_eq!(
            second.finish(),
            0,
            "a redirect must not carry the key to the second host"
        );
    }

    #[test]
    fn an_error_type_cannot_leak_a_long_key_prefix() {
        let long_key = format!("sk-ant-{}", "k".repeat(96));
        let body = format!(r#"{{"error":{{"type":"{long_key}"}}}}"#);
        let (base_url, server) = serve_once("401 Unauthorized", body);
        let directory = tempfile::tempdir().unwrap();
        let events = directory.path().join("events.jsonl");
        let mut client = AnthropicClient::for_test(base_url);
        client.api_key = long_key.clone();
        client.eval_events_path = Some(events.clone());
        let error = client
            .send(
                "claude-test",
                &[ConversationMessage::user("hi")],
                &[],
                false,
            )
            .unwrap_err()
            .to_string();
        server.join().unwrap();
        let recorded = std::fs::read_to_string(&events).unwrap_or_default();
        let prefix = &long_key[..32];

        assert!(!recorded.contains(&long_key), "{recorded}");
        assert!(!recorded.contains(prefix), "{recorded}");
        assert!(recorded.contains("<redacted>"), "{recorded}");
        assert!(!error.contains(prefix), "{error}");
    }

    #[test]
    fn a_duplicate_tool_result_is_not_repeated() {
        let registry = ToolRegistry::default();
        let tools = registry.specs();
        let body = build_messages_request(
            "claude-test",
            &[
                ConversationMessage::user("inspect"),
                ConversationMessage::assistant(
                    "",
                    vec![ToolCall {
                        id: "toolu_1".to_string(),
                        name: "Read".to_string(),
                        arguments: json!({"path": "a"}),
                    }],
                ),
                ConversationMessage::tool_result(
                    "Read".to_string(),
                    Some("toolu_1".to_string()),
                    "first",
                ),
                ConversationMessage::tool_result(
                    "Read".to_string(),
                    Some("toolu_1".to_string()),
                    "second",
                ),
            ],
            tools,
            true,
            64,
        )
        .unwrap();

        let user = &body["messages"][2]["content"];
        let blocks = user.as_array().expect("user blocks");
        assert_eq!(
            blocks
                .iter()
                .filter(|block| block["type"] == "tool_result")
                .count(),
            1
        );
        assert_eq!(blocks[1]["type"], "text");
    }

    #[test]
    fn text_reply_sends_the_pinned_protocol_and_max_tokens() {
        let (base_url, server) = serve_once(
            "200 OK",
            r#"{"id":"msg_1","model":"claude-test","stop_reason":"end_turn","content":[{"type":"text","text":"hello"}],"usage":{"input_tokens":5,"output_tokens":2}}"#,
        );
        let mut client = AnthropicClient::for_test(base_url);
        let reply = client
            .send(
                "claude-test",
                &[ConversationMessage::user("hi")],
                &[],
                false,
            )
            .unwrap();
        let request = server.join().unwrap();

        assert_eq!(reply.content, "hello");
        assert_eq!(reply.prompt_tokens, Some(5));
        assert_eq!(reply.completion_tokens, Some(2));
        let metadata = client.take_response_metadata().expect("metadata");
        assert_eq!(metadata.response_id.as_deref(), Some("msg_1"));
        assert_eq!(metadata.model_id.as_deref(), Some("claude-test"));
        assert_eq!(metadata.finish_reason.as_deref(), Some("end_turn"));
        assert_eq!(metadata.total_tokens, Some(7));

        assert!(request.starts_with("POST /v1/messages "), "{request}");
        assert!(
            request
                .to_ascii_lowercase()
                .contains("x-api-key: sk-ant-test-not-a-key"),
            "{request}"
        );
        assert!(
            request
                .to_ascii_lowercase()
                .contains("anthropic-version: 2023-06-01"),
            "{request}"
        );
        assert!(request.contains("\"max_tokens\":64"), "{request}");
        assert!(request.contains("\"model\":\"claude-test\""), "{request}");
    }

    #[test]
    fn tool_use_reply_becomes_a_tool_call() {
        let (base_url, server) = serve_once(
            "200 OK",
            r#"{"id":"msg_2","content":[{"type":"tool_use","id":"toolu_1","name":"Read","input":{"path":"README.md"}}],"usage":{"input_tokens":3,"output_tokens":4}}"#,
        );
        let mut client = AnthropicClient::for_test(base_url);
        let reply = client
            .send(
                "claude-test",
                &[ConversationMessage::user("read")],
                ToolRegistry::default().specs(),
                true,
            )
            .unwrap();
        let request = server.join().unwrap();

        assert_eq!(reply.tool_calls.len(), 1);
        assert_eq!(reply.tool_calls[0].id, "toolu_1");
        assert_eq!(reply.tool_calls[0].name, "Read");
        assert_eq!(reply.tool_calls[0].arguments["path"], "README.md");
        assert!(request.contains("\"tools\":"), "{request}");
    }

    #[test]
    fn native_history_maps_tool_use_and_tool_result() {
        let registry = ToolRegistry::default();
        let tools = registry.specs();
        let body = build_messages_request(
            "claude-test",
            &[
                ConversationMessage::system("rules"),
                ConversationMessage::user("inspect"),
                ConversationMessage::assistant(
                    "",
                    vec![ToolCall {
                        id: "toolu_1".to_string(),
                        name: "Read".to_string(),
                        arguments: json!({"path": "README.md"}),
                    }],
                ),
                ConversationMessage::tool_result(
                    "Read".to_string(),
                    Some("toolu_1".to_string()),
                    "contents",
                ),
            ],
            tools,
            true,
            128,
        )
        .unwrap();

        assert_eq!(body["system"], "rules");
        assert_eq!(body["messages"][1]["role"], "assistant");
        assert_eq!(body["messages"][1]["content"][0]["type"], "tool_use");
        assert_eq!(
            body["messages"][1]["content"][0]["input"]["path"],
            "README.md"
        );
        assert_eq!(body["messages"][2]["role"], "user");
        assert_eq!(body["messages"][2]["content"][0]["type"], "tool_result");
        assert_eq!(body["messages"][2]["content"][0]["tool_use_id"], "toolu_1");
    }

    #[test]
    fn an_interrupted_tool_use_falls_back_to_text() {
        let registry = ToolRegistry::default();
        let tools = registry.specs();
        let body = build_messages_request(
            "claude-test",
            &[
                ConversationMessage::assistant(
                    "",
                    vec![ToolCall {
                        id: "toolu_1".to_string(),
                        name: "Read".to_string(),
                        arguments: json!({"path": "README.md"}),
                    }],
                ),
                ConversationMessage::user("continue"),
            ],
            tools,
            true,
            128,
        )
        .unwrap();

        // The leading assistant gets a `(continuing)` user message, and the
        // unanswered tool_use is plain text rather than a rejected block.
        assert_eq!(body["messages"][0]["content"][0]["text"], "(continuing)");
        assert_eq!(body["messages"][1]["content"][0]["type"], "text");
        assert!(
            body["messages"][1]["content"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("tool call (Read):")
        );
    }

    #[test]
    fn text_protocol_flattens_tools_and_tool_results() {
        let registry = ToolRegistry::default();
        let tools = registry.specs();
        let body = build_messages_request(
            "claude-test",
            &[
                ConversationMessage::user("inspect"),
                ConversationMessage::assistant(
                    "reading",
                    vec![ToolCall {
                        id: "toolu_1".to_string(),
                        name: "Read".to_string(),
                        arguments: json!({"path": "README.md"}),
                    }],
                ),
                ConversationMessage::tool_result(
                    "Read".to_string(),
                    Some("toolu_1".to_string()),
                    "contents",
                ),
            ],
            tools,
            false,
            128,
        )
        .unwrap();

        assert!(body.get("tools").is_none());
        let assistant = &body["messages"][1]["content"];
        assert_eq!(assistant[0]["type"], "text");
        assert_eq!(assistant[1]["type"], "text");
        assert!(
            assistant[1]["text"]
                .as_str()
                .unwrap()
                .starts_with("tool call (Read):")
        );
        let tool_result = &body["messages"][2]["content"][0];
        assert_eq!(tool_result["type"], "text");
        assert!(
            tool_result["text"]
                .as_str()
                .unwrap()
                .starts_with("tool result (Read):")
        );
    }

    #[test]
    fn consecutive_same_role_messages_merge_and_empty_ones_drop() {
        let body = build_messages_request(
            "claude-test",
            &[
                ConversationMessage::system("rules"),
                ConversationMessage::system(""),
                ConversationMessage::assistant("", Vec::new()),
                ConversationMessage::user("one"),
                ConversationMessage::user("two"),
            ],
            &[],
            false,
            64,
        )
        .unwrap();

        assert_eq!(body["system"], "rules");
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
        assert_eq!(body["messages"][0]["content"][0]["text"], "one");
        assert_eq!(body["messages"][0]["content"][1]["text"], "two");
    }

    #[test]
    fn empty_history_is_refused_before_sending() {
        let error = build_messages_request("claude-test", &[], &[], false, 64)
            .unwrap_err()
            .to_string();
        assert!(error.contains("no messages to send"), "{error}");
    }

    #[test]
    fn http_error_guidance_never_leaks_the_key() {
        let (base_url, server) = serve_once(
            "401 Unauthorized",
            r#"{"error":{"type":"authentication_error","message":"bad key sk-ant-test-not-a-key"}}"#,
        );
        let directory = tempfile::tempdir().unwrap();
        let events = directory.path().join("events.jsonl");
        let mut client = AnthropicClient::for_test(base_url);
        client.eval_events_path = Some(events.clone());
        let error = client
            .send(
                "claude-test",
                &[ConversationMessage::user("hi")],
                &[],
                false,
            )
            .unwrap_err()
            .to_string();
        server.join().unwrap();
        let recorded = std::fs::read_to_string(&events).unwrap_or_default();
        let outputs = format!("{error}\n{recorded}\n{client:?}");

        assert!(
            error.contains("Anthropic request failed: HTTP 401 Unauthorized"),
            "{error}"
        );
        assert!(error.contains("ANTHROPIC_API_KEY"), "{error}");
        assert!(!outputs.contains("sk-ant-test-not-a-key"), "{outputs}");
        assert!(outputs.contains("<redacted>"), "{outputs}");
    }

    #[test]
    fn combined_user_blocks_put_tool_results_first() {
        let mut assembled = Vec::new();
        append_blocks(&mut assembled, "user", vec![text_block("note")]);
        append_blocks(
            &mut assembled,
            "user",
            vec![json!({"type": "tool_result", "tool_use_id": "t", "content": "ok"})],
        );

        assert_eq!(assembled.len(), 1);
        assert_eq!(assembled[0].blocks[0]["type"], "tool_result");
        assert_eq!(assembled[0].blocks[1]["type"], "text");
    }

    #[test]
    fn tool_call_arguments_are_an_object_on_the_wire() {
        let string_input = tool_use_input(&json!("{\"path\":\"a\"}"));
        assert_eq!(string_input["path"], "a");
        let scalar_input = tool_use_input(&json!(7));
        assert_eq!(scalar_input["arguments"], 7);
        let object_input = tool_use_input(&json!({"path": "a"}));
        assert_eq!(object_input["path"], "a");
    }

    #[test]
    fn stop_reason_max_tokens_marks_length_cutoff() {
        for (stop_reason, expected) in [("max_tokens", true), ("end_turn", false)] {
            let body = format!(
                r#"{{"id":"msg_1","model":"claude-test","stop_reason":"{stop_reason}","content":[{{"type":"text","text":""}}],"usage":{{"input_tokens":5,"output_tokens":2}}}}"#
            );
            let (base_url, server) = serve_once("200 OK", body);
            let mut client = AnthropicClient::for_test(base_url);
            let reply = client
                .send(
                    "claude-test",
                    &[ConversationMessage::user("hi")],
                    &[],
                    false,
                )
                .unwrap();
            server.join().unwrap();
            assert!(reply.content.is_empty());
            assert_eq!(client.take_length_cutoff(), expected, "{stop_reason}");
            assert!(!client.take_length_cutoff());
        }
    }
}
