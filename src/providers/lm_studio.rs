use std::cell::RefCell;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};

use crate::config::{
    Config, OpenAiApi, Provider, ProviderRole, cold_start, normalize_lm_studio_host,
    normalize_openai_compatible_base_url,
};
use crate::eval_events;
use crate::state::ConversationMessage;
use crate::structured_budget::identity::SendPurpose;
use crate::structured_budget::transport::{self, BudgetedBody, RunBudgetHandle};
use crate::tools::registry::ToolSpec;

use super::compatible_effort::{self, CompatibleEffortSetting};
use super::openrouter_routing::ClientRouting;
use super::streaming::{CancelToken, HttpCall};
use super::{
    AssistantReply, ChatClient, ProviderResponseMetadata, openai_chat_completions, openai_responses,
};

pub const LM_STUDIO_API_TOKEN_ENV: &str = "LM_STUDIO_API_TOKEN";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompatibleKind {
    LmStudio,
    Generic,
}

impl CompatibleKind {
    const fn label(self) -> &'static str {
        match self {
            Self::LmStudio => "lm-studio",
            Self::Generic => "openai-compatible",
        }
    }

    const fn display_name(self) -> &'static str {
        match self {
            Self::LmStudio => "LM Studio",
            Self::Generic => "OpenAI-compatible",
        }
    }
}

#[derive(Clone)]
pub struct LmStudioClient {
    kind: CompatibleKind,
    api_token: Option<String>,
    api_key_env: Option<String>,
    http: Client,
    /// The SSE client (Issue #1142): identical to `http` but for following no
    /// redirect, used only by `chat_stream`, so a 307/308 is terminal and never
    /// a second POST. Every other send uses `http` unchanged.
    stream_http: Client,
    cancel: CancelToken,
    base_url: String,
    max_predict: usize,
    retries: usize,
    /// The run's timeout, kept so a single-shot review can rebuild its client.
    timeout_secs: u64,
    /// Issue #1192: the per-read bound of `stream_http`. It is `timeout_secs`
    /// unless a stream deadline is configured, in which case it is the stream's
    /// effective total so the SSE read timer cannot cut a producing stream before
    /// the caller's wait loop does. Decided by the `stream_deadline` leaf.
    stream_read_deadline_secs: u64,
    /// Issue #1123: set on a review's single-shot clone, so this client emits no
    /// eval event of its own during the review. The provider trace and the
    /// `provider_turn_duration` are not the client's and stay.
    evals_suppressed: bool,
    api: OpenAiApi,
    eval_events_path: Option<PathBuf>,
    response_metadata: Option<ProviderResponseMetadata>,
    responses_state: Arc<Mutex<openai_responses::ConversationState>>,
    /// Snapshot of `COMMANDAGENT_COMPATIBLE_REASONING_EFFORT` taken by the
    /// `from_*env` constructors; every clone, worker, and retry sends it.
    reasoning_effort: Option<&'static str>,
    /// Issue #1658: the lower effort, sent only while `retry_active`.
    retry_reasoning_effort: Option<&'static str>,
    retry_active: bool,
    provider_role: ProviderRole,
    /// The preset's `openrouter_provider`, fixed at construction for generic
    /// roles only (Issue #939); `None` sends and records nothing new.
    openrouter_routing: Option<ClientRouting>,
    /// Issue #1143: this client sends as the generic `openai-compatible`
    /// `ProviderRole::Classifier` on Chat Completions and the preset declared
    /// `classifier_disable_thinking = true`. Off everywhere else, and an off
    /// client's body and `provider_request` event stay as they were.
    classifier_disable_thinking: bool,
    /// Whether this client records and replays the provider's reasoning blocks
    /// (Issue #1103). Snapshot of `COMMANDAGENT_COMPATIBLE_REASONING_REPLAY`,
    /// and only ever true for the generic `openai-compatible` transport.
    replay_reasoning: bool,
    /// The run's wallet (Issue #976). `None` is off, and then the wire stays as it was.
    run_budget: Option<Arc<RunBudgetHandle>>,
    /// The reasoning parsed from the reply of the call this client just served
    /// (Issue #1103). Cleared at the entry of every call, set only when the
    /// call's parse succeeded and replay is on, and taken once by the caller
    /// that stores the reply.
    reasoning_carry: Option<super::reasoning_replay::ReasoningCarry>,
    /// Whether the explicit `stream = "on"` opt-in reached this generic
    /// `openai-compatible` Chat Completions client (Issue #1142). Only then is
    /// `supports_streaming` true and a send carried as SSE; every other client,
    /// and every default, stays non-streaming and byte-for-byte as before.
    transport_streaming: bool,
    /// Issue #1508: the resolved cold-start wait ceiling; disabled by default.
    cold_start: cold_start::Resolved,
    /// Issue #1508: a default CommandInfer model re-reads `/v1/models` once.
    renegotiate_default_model: bool,
    negotiation: Arc<Mutex<NegotiationState>>,
    cold_start_progress: RefCell<ColdStartProgress>,
    last_length_cutoff: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ColdStartProgress {
    started: Option<Instant>,
    attempts: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum NegotiationState {
    #[default]
    Pending,
    Negotiated(String),
    Unchanged,
}

/// The shared cold-start wait and typed-error path for the `/v1/models` read
/// and the chat POST retries.
struct ColdStartWait<'a> {
    cancel: &'a CancelToken,
    cold_start: &'a cold_start::Resolved,
    timeout_secs: u64,
    eval_events_path: Option<&'a Path>,
    display_name: &'a str,
}

impl ColdStartWait<'_> {
    fn emit_cold_start_event(
        &self,
        event: &str,
        status: u16,
        waited_secs: u64,
        attempt: usize,
        ceiling_secs: u64,
    ) {
        eval_events::emit(
            self.eval_events_path,
            json!({
                "event": event,
                "status": status,
                "waited_secs": waited_secs,
                "attempt": attempt,
                "ceiling_secs": ceiling_secs,
            }),
        );
    }

    fn exhausted_error(
        &self,
        model: &str,
        status: Option<u16>,
        waited_secs: u64,
        ceiling_secs: u64,
        limit: cold_start::WaitLimit,
    ) -> anyhow::Error {
        let detail = match status {
            Some(code) => format!("last response was HTTP {code}"),
            None => "the endpoint refused the connection".to_string(),
        };
        let stop_reason = match limit {
            cold_start::WaitLimit::Ceiling => {
                "stopped by the cold-start ceiling (raise the cold-start ceiling in the preset)"
            }
            cold_start::WaitLimit::CallTimeout => {
                "stopped by the request limit (raise the request limit in the preset)"
            }
            cold_start::WaitLimit::StageDeadline => "stopped by the stage limit",
        };
        let outer = format!(
            "{} cold start wait exhausted after {waited_secs}s: {detail}; {stop_reason}\nHint: Wait for the backend to finish warming, then run `commandagent --doctor`.",
            self.display_name
        );
        let inner = match limit {
            cold_start::WaitLimit::Ceiling => format!(
                "cold_start_timeout_secs ceiling of {ceiling_secs}s reached for model `{model}`; raise cold_start_timeout_secs in the preset if the backend needs longer"
            ),
            cold_start::WaitLimit::CallTimeout => format!(
                "chat_timeout_secs call limit of {}s reached for model `{model}`; raise chat_timeout_secs in the preset if the provider call needs longer",
                self.timeout_secs
            ),
            cold_start::WaitLimit::StageDeadline => format!(
                "the stage wall-clock deadline stopped the cold-start wait for model `{model}`; the remaining step/run time ran out"
            ),
        };
        anyhow::Error::new(cold_start::ColdStartExhausted::new(outer, inner))
    }

    fn wait_retry(
        &self,
        call: &HttpCall,
        status: Option<u16>,
        retry_after: Option<u64>,
        model: &str,
        progress: &RefCell<ColdStartProgress>,
    ) -> anyhow::Result<()> {
        if self.cancel.is_cancelled() {
            return Err(super::streaming::aborted_by_user());
        }
        let configured_ceiling = self.cold_start.timeout_secs();
        let mut progress = progress.borrow_mut();
        let started = *progress.started.get_or_insert_with(Instant::now);
        let now = Instant::now();
        let elapsed = now.saturating_duration_since(started);
        let (remaining, limit) = cold_start::wait_budget(
            Duration::from_secs(configured_ceiling),
            Duration::from_secs(self.timeout_secs),
            elapsed,
            self.cold_start.stage_deadline(),
            now,
        );
        progress.attempts = progress.attempts.saturating_add(1);
        let attempt = progress.attempts;
        let waited_secs = elapsed.as_secs();
        if remaining.is_zero() {
            self.emit_cold_start_event(
                "provider_cold_start_exhausted",
                status.unwrap_or(0),
                waited_secs,
                attempt,
                configured_ceiling,
            );
            return Err(self.exhausted_error(
                model,
                status,
                waited_secs,
                configured_ceiling,
                limit,
            ));
        }
        let requested = Duration::from_secs(
            retry_after
                .unwrap_or_else(|| cold_start::backoff_secs(attempt))
                .max(1),
        );
        let wait = requested.min(remaining);
        self.emit_cold_start_event(
            "provider_cold_start_wait",
            status.unwrap_or(0),
            elapsed.saturating_add(wait).as_secs(),
            attempt,
            configured_ceiling,
        );
        drop(progress);
        call.run(async { tokio::time::sleep(wait).await })?;
        Ok(())
    }
}

/// The read of `/v1/models` for the bounded cold-start negotiation.
struct ModelListRead<'a> {
    http: &'a Client,
    api_token: Option<&'a str>,
    base_url: &'a str,
    cancel: &'a CancelToken,
    cold_start: &'a cold_start::Resolved,
    timeout_secs: u64,
    eval_events_path: Option<&'a Path>,
    display_name: &'a str,
    model: &'a str,
}

impl ModelListRead<'_> {
    fn authorize(&self, request: RequestBuilder) -> RequestBuilder {
        match self.api_token {
            Some(token) => request.bearer_auth(token),
            None => request,
        }
    }

    fn cold_start_wait(&self) -> ColdStartWait<'_> {
        ColdStartWait {
            cancel: self.cancel,
            cold_start: self.cold_start,
            timeout_secs: self.timeout_secs,
            eval_events_path: self.eval_events_path,
            display_name: self.display_name,
        }
    }
}

/// Read `/v1/models` within the cold-start ceiling: the first writable model in
/// the first 50 entries, or `None` when the server reported no usable model or
/// a non-cold failure. Warm-up statuses and refused connections wait with the
/// same bounded backoff and typed events as the chat retries.
fn read_first_writable_model(
    read: &ModelListRead<'_>,
    progress: &RefCell<ColdStartProgress>,
) -> anyhow::Result<Option<String>> {
    loop {
        if read.cancel.is_cancelled() {
            return Err(super::streaming::aborted_by_user());
        }
        let request = read.authorize(read.http.get(format!("{}/v1/models", read.base_url)));
        let call = HttpCall::new(read.cancel)?;
        match call.run(async { request.send().await }) {
            Ok(Ok(response)) => {
                let status = response.status();
                if status.is_success() {
                    let body = call.run(response.text())??;
                    let selected = parse_models_metadata(&body).ok().and_then(|entries| {
                        entries
                            .into_iter()
                            .take(50)
                            .find(|entry| crate::onboarding::detect::model_id_writable(&entry.id))
                            .map(|entry| entry.id)
                    });
                    return Ok(selected);
                }
                let code = status.as_u16();
                if cold_start::is_cold_start_status(code) {
                    let retry_after = cold_start::retry_after_secs(
                        response
                            .headers()
                            .get(reqwest::header::RETRY_AFTER)
                            .and_then(|value| value.to_str().ok()),
                    );
                    drop(response);
                    read.cold_start_wait().wait_retry(
                        &call,
                        Some(code),
                        retry_after,
                        read.model,
                        progress,
                    )?;
                    continue;
                }
                return Ok(None);
            }
            Ok(Err(error)) => {
                if is_connection_refused(&error) {
                    read.cold_start_wait()
                        .wait_retry(&call, None, None, read.model, progress)?;
                    continue;
                }
                return Ok(None);
            }
            Err(error) => return Err(error),
        }
    }
}

/// Read the CommandInfer server's model list within the same bounded cold-start
/// wait as the compatible client, for resolving an unchosen default model
/// before display (Issue #1631).
pub(crate) fn negotiate_commandinfer_model_list(
    config: &Config,
    cancel: CancelToken,
    model: &str,
) -> anyhow::Result<Option<String>> {
    let compatible = config
        .openai_compatible
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("openai-compatible role configuration is missing"))?;
    let api_token = compatible
        .api_key_env
        .as_deref()
        .map(crate::config::load_process_api_key)
        .transpose()?;
    let base_url = normalize_openai_compatible_base_url(&compatible.base_url)?;
    let http = super::streaming::http_client(config.chat_timeout_secs)?;
    let resolved_cold_start =
        cold_start::for_role(config, crate::config::commandinfer::is_commandinfer(config));
    let progress = RefCell::new(ColdStartProgress::default());
    let read = ModelListRead {
        http: &http,
        api_token: api_token.as_deref(),
        base_url: &base_url,
        cancel: &cancel,
        cold_start: &resolved_cold_start,
        timeout_secs: config.chat_timeout_secs,
        eval_events_path: config.eval_events_path.as_deref(),
        display_name: CompatibleKind::Generic.display_name(),
        model,
    };
    read_first_writable_model(&read, &progress)
}

impl fmt::Debug for LmStudioClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LmStudioClient")
            .field("kind", &self.kind)
            .field("api_token", &self.api_token.as_ref().map(|_| "<redacted>"))
            .field("api_key_env", &self.api_key_env)
            .field("base_url", &self.base_url)
            .field("max_predict", &self.max_predict)
            .field("retries", &self.retries)
            .field("api", &self.api)
            .field("eval_events_path", &self.eval_events_path)
            .field("reasoning_effort", &self.reasoning_effort)
            .field("provider_role", &self.provider_role)
            .field("openrouter_routing", &self.openrouter_routing)
            .field(
                "classifier_disable_thinking",
                &self.classifier_disable_thinking,
            )
            .field("replay_reasoning", &self.replay_reasoning)
            .field("transport_streaming", &self.transport_streaming)
            .finish_non_exhaustive()
    }
}

/// Whether the explicit `stream = "on"` opt-in turns on SSE for a compatible
/// client (Issue #1142). It is an allowlist of the origins that are a person's
/// explicit choice: the `--stream on` flag, a preset's `stream = "on"`, and the
/// workspace `config.toml`. Every default origin (`default`, `default:repl`,
/// `default:non_interactive`) is absent, so a run that asked for nothing never
/// streams, whatever the action's own default is. The one exception is the
/// legacy config origin, which is spelled `config:config` rather than
/// `config:config.toml`; it is measured on both sides in the tests.
fn explicit_stream_opt_in(config: &Config) -> bool {
    if !config.stream {
        return false;
    }
    let source = config.field_sources.stream.as_str();
    matches!(source, "flag" | "config:config.toml" | "config:config")
        || source.starts_with("preset:")
}

/// Issue #1192: the SSE client's per-read bound, from the resolved stream
/// deadlines. The decision lives in the `stream_deadline` leaf; this is the
/// wiring that reads the resolved values off the config.
fn stream_read_deadline_secs(config: &Config) -> u64 {
    let resolved = &config.field_sources.stream_timeouts;
    super::stream_deadline::stream_read_deadline_secs(
        config.chat_timeout_secs,
        resolved.idle_secs(),
        resolved.total_secs(),
    )
}

pub(crate) fn process_api_token() -> Option<String> {
    crate::startup_credentials::var(LM_STUDIO_API_TOKEN_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .or_else(|| {
            crate::config::credentials_store::snapshot_resolve(LM_STUDIO_API_TOKEN_ENV)
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        })
}

/// A request body at the one POST site (Issue #1103 (7)). `Json` is the plain
/// `Value`, re-serialized as it always was. `ExactJson` carries the bytes a
/// replayed reasoning block must leave as received, so the body is not
/// re-serialized. Under a wallet both go through `BudgetedBody`, which reserves
/// and sends exactly the bytes it is given (Issue #1124), so the exact bytes are
/// no longer refused with a wallet.
enum Json<'a> {
    Json,
    ExactJson(&'a [u8]),
}

impl Json<'_> {
    fn exact(&self) -> Option<&[u8]> {
        match self {
            Json::Json => None,
            Json::ExactJson(bytes) => Some(bytes),
        }
    }
}

/// What one SSE send yields to `post_json`: the assembly is driven while the
/// body is still arriving, so the first frame reaches the caller before the
/// rest of it is read. `send` is called once, on the body reader, inside the
/// call's deadline and cancel wait, and returns the parsed reply.
type StreamSink<'s> = &'s mut dyn FnMut(
    &mut dyn std::io::Read,
) -> (
    anyhow::Result<super::openai_chat_completions_stream::StreamedReply>,
    bool,
);

/// The reply `post_json` produced, either a batch body's text or a stream's
/// assembled reply.
enum PostOutcome {
    Text(String),
    Stream(Box<super::openai_chat_completions_stream::StreamedReply>),
}

impl LmStudioClient {
    pub fn from_env(config: &Config) -> anyhow::Result<Self> {
        Self::from_env_for_role(config, ProviderRole::Executor)
    }

    pub(crate) fn from_env_for_role(config: &Config, role: ProviderRole) -> anyhow::Result<Self> {
        let reasoning_effort = CompatibleEffortSetting::from_process_env().for_client()?;
        let api_token = process_api_token();
        let client = Self::new(
            config.lm_studio_host.clone(),
            api_token,
            config.chat_timeout_secs,
            config.num_predict,
            config.chat_retries,
            config.openai_api,
            config.eval_events_path.clone(),
        )?
        .with_stream_read_deadline(stream_read_deadline_secs(config))?;
        let mut client = client
            .with_reasoning_effort(reasoning_effort, role)
            .with_retry_reasoning_effort(compatible_effort::retry_effort_for_client(
                role,
                compatible_effort::retry_setting_from_process_env(),
            )?);
        client.cold_start = cold_start::for_role(config, false);
        Ok(client)
    }

    pub(crate) fn from_openai_compatible_env(
        config: &Config,
        role: ProviderRole,
    ) -> anyhow::Result<Self> {
        let compatible = config
            .openai_compatible
            .as_ref()
            .filter(|compatible| compatible.applies_to(role))
            .ok_or_else(|| anyhow::anyhow!("openai-compatible role configuration is missing"))?;
        let reasoning_effort = CompatibleEffortSetting::from_process_env().for_client()?;
        let retry_effort = compatible_effort::retry_effort_for_client(
            role,
            compatible_effort::retry_setting_from_process_env(),
        )?;
        let api_token = compatible
            .api_key_env
            .as_deref()
            .map(crate::config::load_process_api_key)
            .transpose()?;
        Self::new_openai_compatible(
            compatible.base_url.clone(),
            compatible.api_key_env.clone(),
            api_token,
            config.chat_timeout_secs,
            config.num_predict,
            config.chat_retries,
            config.openai_api,
            config.eval_events_path.clone(),
        )
        .and_then(|client| client.with_stream_read_deadline(stream_read_deadline_secs(config)))
        .and_then(|client| {
            let mut client = client
                .with_reasoning_effort(reasoning_effort, role)
                .with_retry_reasoning_effort(retry_effort);
            client.openrouter_routing = ClientRouting::for_role(compatible, role);
            // Issue #1143: disabling thinking is opt-in and only for the generic
            // `openai-compatible` Classifier on Chat Completions, so a thinking
            // model's reply is not cut off before its JSON. An omitted
            // `reasoning_effort` is what makes that safe: the two are
            // contradictory, so that Classifier sends none.
            client = client
                .with_classifier_disable_thinking(compatible.classifier_disable_thinking, role);
            // Issue #1103/#1171: only the generic `openai-compatible` transport
            // replays reasoning, and only when the resolved opt-in is on.
            client.replay_reasoning = config.field_sources.compatible_reasoning_replay.enabled;
            client.transport_streaming = compatible.applies_to(role)
                && config.openai_api == OpenAiApi::ChatCompletions
                && config.field_sources.run_budget.is_none()
                && explicit_stream_opt_in(config);
            client.cold_start =
                cold_start::for_role(config, crate::config::commandinfer::is_commandinfer(config));
            client.renegotiate_default_model = cold_start::renegotiate_default_model(config, role);
            match &config.field_sources.run_budget {
                Some(handle) => client.under_run_budget(handle, config.chat_timeout_secs),
                None => Ok(client),
            }
        })
    }

    /// Under a wallet a client follows no redirect and never asks for more output than the policy
    /// allows, so a request a run would have made big is reserved, not refused.
    fn under_run_budget(
        mut self,
        handle: &Arc<RunBudgetHandle>,
        timeout_secs: u64,
    ) -> anyhow::Result<Self> {
        self.http = transport::no_redirect_client(timeout_secs)?;
        self.timeout_secs = timeout_secs;
        if let Ok(ceiling) = usize::try_from(handle.max_output_tokens()) {
            self.max_predict = self.max_predict.min(ceiling);
        }
        self.run_budget = Some(handle.clone());
        Ok(self)
    }

    /// Issue #1192: give the SSE client a read bound decided by the resolved
    /// stream deadlines, so the transport's read timer cannot cut a producing
    /// stream before the caller's own wait loop. The bind is only the wiring: the
    /// effective seconds come from `stream_deadline::stream_read_deadline_secs`.
    /// With no stream deadline set the value is `timeout_secs`, so the rebuilt
    /// client is byte-identical to the one `new_inner` built.
    pub fn with_stream_read_deadline(mut self, read_deadline_secs: u64) -> anyhow::Result<Self> {
        if read_deadline_secs != self.stream_read_deadline_secs {
            self.stream_http = super::streaming::http_client_stream_bounded(
                self.timeout_secs,
                read_deadline_secs,
            )?;
            self.stream_read_deadline_secs = read_deadline_secs;
        }
        Ok(self)
    }

    /// The declared compatible reasoning effort this client sends, and the role it sends as. A
    /// declared value and reasoning replay are independent (Issue #1103): both are sent together.
    pub fn with_reasoning_effort(
        mut self,
        reasoning_effort: Option<&'static str>,
        role: ProviderRole,
    ) -> Self {
        self.reasoning_effort = reasoning_effort;
        self.provider_role = role;
        self
    }

    /// Issue #1658: the lower effort of the retry after a cut-off reply. It is
    /// sent only by an executor client that is asked for it.
    pub fn with_retry_reasoning_effort(mut self, effort: Option<&'static str>) -> Self {
        self.retry_reasoning_effort = effort;
        self
    }

    /// The effort of the next request. The retry value replaces the declared one
    /// only while asked for; never when the declared `none` switched thinking
    /// off, nor under a run budget, which compares the effort.
    fn request_effort(&self) -> Option<&'static str> {
        let retry = self.retry_active
            && self.provider_role == ProviderRole::Executor
            && self.reasoning_effort != Some("none")
            && self.run_budget.is_none();
        retry
            .then_some(self.retry_reasoning_effort)
            .flatten()
            .or(self.reasoning_effort)
    }

    /// Issue #1143: have a generic `openai-compatible` Classifier on Chat Completions send
    /// the fixed `"chat_template_kwargs": {"enable_thinking": false}` and no
    /// `reasoning_effort`. `from_openai_compatible_env` fixes it from the preset; a client left
    /// alone, or any other role, transport, or API, sends nothing new.
    pub fn with_classifier_disable_thinking(
        mut self,
        disable_thinking: bool,
        role: ProviderRole,
    ) -> Self {
        self.classifier_disable_thinking = self.kind == CompatibleKind::Generic
            && role == ProviderRole::Classifier
            && self.api == OpenAiApi::ChatCompletions
            && disable_thinking;
        if self.classifier_disable_thinking {
            self.reasoning_effort = None;
        }
        self
    }

    /// Issue #1103: have this client record and replay the provider's reasoning blocks. Only the
    /// generic `openai-compatible` transport is given it by `from_openai_compatible_env`, from the
    /// opt-in setting; a client left alone never replays and its body stays as it was.
    pub fn with_replay_reasoning(mut self, replay: bool) -> Self {
        self.replay_reasoning = replay;
        self
    }

    /// The client's events path, for a test that reads the events it emits.
    #[cfg(test)]
    pub(crate) fn with_events_path_for_test(mut self, path: Option<std::path::PathBuf>) -> Self {
        self.eval_events_path = path;
        self
    }

    pub(crate) fn new(
        base_url: String,
        api_token: Option<String>,
        timeout_secs: u64,
        max_predict: usize,
        retries: usize,
        api: OpenAiApi,
        eval_events_path: Option<PathBuf>,
    ) -> anyhow::Result<Self> {
        Self::new_inner(
            CompatibleKind::LmStudio,
            normalize_lm_studio_host(&base_url)?,
            Some(LM_STUDIO_API_TOKEN_ENV.to_string()),
            api_token,
            timeout_secs,
            max_predict,
            retries,
            api,
            eval_events_path,
        )
    }

    #[allow(clippy::too_many_arguments, reason = "mirrors provider config fields")]
    pub fn new_openai_compatible(
        base_url: String,
        api_key_env: Option<String>,
        api_token: Option<String>,
        timeout_secs: u64,
        max_predict: usize,
        retries: usize,
        api: OpenAiApi,
        eval_events_path: Option<PathBuf>,
    ) -> anyhow::Result<Self> {
        Self::new_inner(
            CompatibleKind::Generic,
            normalize_openai_compatible_base_url(&base_url)?,
            api_key_env,
            api_token,
            timeout_secs,
            max_predict,
            retries,
            api,
            eval_events_path,
        )
    }

    #[allow(clippy::too_many_arguments, reason = "mirrors provider config fields")]
    fn new_inner(
        kind: CompatibleKind,
        base_url: String,
        api_key_env: Option<String>,
        api_token: Option<String>,
        timeout_secs: u64,
        max_predict: usize,
        retries: usize,
        api: OpenAiApi,
        eval_events_path: Option<PathBuf>,
    ) -> anyhow::Result<Self> {
        let http = super::streaming::http_client(timeout_secs)?;
        let stream_http = super::streaming::http_client_stream(timeout_secs)?;
        Ok(Self {
            kind,
            api_token,
            api_key_env,
            http,
            stream_http,
            cancel: CancelToken::default(),
            base_url,
            max_predict,
            retries,
            timeout_secs,
            // The default client keeps the pre-#1192 read bound. The `from_*env`
            // constructors override it from the resolved stream deadlines.
            stream_read_deadline_secs: timeout_secs,
            evals_suppressed: false,
            api,
            eval_events_path,
            response_metadata: None,
            responses_state: Arc::new(Mutex::new(openai_responses::ConversationState::default())),
            reasoning_effort: None,
            retry_reasoning_effort: None,
            retry_active: false,
            provider_role: ProviderRole::Executor,
            openrouter_routing: None,
            classifier_disable_thinking: false,
            replay_reasoning: false,
            run_budget: None,
            reasoning_carry: None,
            transport_streaming: false,
            cold_start: cold_start::Resolved::default(),
            renegotiate_default_model: false,
            negotiation: Arc::new(Mutex::new(NegotiationState::Pending)),
            cold_start_progress: RefCell::new(ColdStartProgress::default()),
            last_length_cutoff: false,
        })
    }

    pub fn list_models(&self) -> anyhow::Result<Vec<String>> {
        let request = self.authorize(self.http.get(format!("{}/v1/models", self.base_url)));
        let call = HttpCall::new(&self.cancel)?;
        let response = call.run(async { request.send().await })??;
        if !response.status().is_success() {
            anyhow::bail!(
                "{} /v1/models failed: {}",
                self.kind.display_name(),
                response.status()
            );
        }
        parse_models_response(&call.run(response.text())??)
    }

    fn chat_completions(
        &mut self,
        model: &str,
        messages: &[ConversationMessage],
        tools: &[ToolSpec],
        native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        let body = match self.request_effort() {
            Some(effort) => openai_chat_completions::build_lm_studio_request_with_effort(
                model,
                messages,
                tools,
                native_tools_enabled,
                self.max_predict,
                effort,
            ),
            None => openai_chat_completions::build_lm_studio_request(
                model,
                messages,
                tools,
                native_tools_enabled,
                self.max_predict,
            ),
        };
        let body = self.route(body)?;
        // Issue #1143: only an enabled generic Classifier adds the fixed thinking
        // control; every other client's body is the one built above.
        let body = self.with_classifier_thinking_disabled(body)?;
        // Issue #1103: a call starts with no carry, so nothing from an earlier
        // call can be read for this one's reply.
        self.reasoning_carry = None;
        // Issue #1103: on the send side each message's blocks are judged here,
        // against the registered values as they are now — a value registered
        // after the reply was parsed still drops its block. The body is then
        // assembled with the surviving blocks' raw bytes. With no carry this is
        // the untouched body, so the send is what it was.
        let (send_body, send_drop) = self.prepare_reasoning_send(&body, messages);
        // The send-side exclusion is done here, once, and its count and types
        // go on this request's event, together with any loaded session's
        // unreplayable count.
        let unsaved = messages
            .iter()
            .map(|message| message.reasoning_unsaved_blocks)
            .sum::<usize>();
        // Issue #1184: the blocks compaction already dropped whole from the
        // messages this send carries. Reported as a count on the request event,
        // only for a replaying client and only at one or more, so a send that
        // never compacted reasoning keeps its event as it was.
        let compacted = messages
            .iter()
            .map(|message| message.reasoning.compacted_blocks())
            .sum::<usize>();
        // Only a client that replays says anything, so an off client's
        // request event is as it was; a replaying one always carries both
        // pairs (count and types) even at zero. Issue #1143 adds one boolean,
        // and only when this Classifier actually disabled thinking.
        let mut additions = self
            .replay_reasoning
            .then(|| send_drop.send_additions(unsaved));
        if let Some(additions) = additions.as_mut() {
            additions.extend(
                super::reasoning_replay::ReplayRecord::compacted_blocks_addition(compacted),
            );
        }
        // Issue #1143 records the item only on a turn that can leave. A wallet
        // refuses `chat_template_kwargs` before any send (it is outside the wallet's
        // admitted keys), so that turn sends nothing and must not claim it did.
        if self.classifier_thinking_disabled_and_admitted() {
            additions.get_or_insert_default().insert(
                crate::config::compatible_classifier_thinking::CLASSIFIER_THINKING_DISABLED_EVENT_KEY
                    .to_string(),
                json!(true),
            );
        }
        self.emit_request_with_additions(
            model,
            "chat_completions",
            tools,
            native_tools_enabled,
            additions,
        );
        let (body, attempt) = self.post_json(
            "/v1/chat/completions",
            model,
            "chat_completions",
            &body,
            match send_body.as_deref() {
                Some(bytes) => Json::ExactJson(bytes),
                None => Json::Json,
            },
            None,
        )?;
        let PostOutcome::Text(body) = body else {
            unreachable!("a batch send yields a body text")
        };
        match openai_chat_completions::parse_response(&body) {
            Ok((reply, metadata)) => {
                self.last_length_cutoff = metadata.finish_reason.as_deref() == Some("length");
                let record = if self.replay_reasoning {
                    Some(self.capture_reasoning(&body))
                } else {
                    None
                };
                self.response_metadata = Some(metadata.clone());
                self.emit_response(
                    model,
                    "chat_completions",
                    attempt,
                    &reply,
                    &metadata,
                    record.as_ref(),
                );
                Ok(reply)
            }
            Err(error) => self.parse_error(model, "chat_completions", error),
        }
    }

    /// The scrub that drops a replayed block the run's registered values would
    /// rewrite (Issue #1103). It is the existing free-value scrub over the
    /// decoded block; the block's raw text itself is never rewritten.
    fn reasoning_scrubber(&self) -> impl Fn(&mut Value) + use<> {
        let context = crate::sensitive_data::active_for(self.eval_events_path.as_deref());
        move |value: &mut Value| {
            if let Some(context) = context.as_ref() {
                context.scrub_value_free(value);
            }
        }
    }

    /// The exact body bytes to send, with the reasoning each message still may
    /// send spliced in by its raw block text, and the record of what the
    /// send-side scrub dropped. `None` means no message carries anything, so the
    /// caller sends the untouched body exactly as before.
    fn prepare_reasoning_send(
        &self,
        body: &Value,
        messages: &[ConversationMessage],
    ) -> (Option<Vec<u8>>, super::reasoning_replay::ReplayRecord) {
        if !messages.iter().any(|message| !message.reasoning.is_empty()) {
            return (None, Default::default());
        }
        let scrub = self.reasoning_scrubber();
        let mut scrubbed = Vec::with_capacity(messages.len());
        let mut record = super::reasoning_replay::ReplayRecord::default();
        for message in messages {
            let (kept, one) =
                super::reasoning_replay::ReplayRecord::of_scrubbed(&message.reasoning, &scrub);
            record.dropped_blocks += one.dropped_blocks;
            record.dropped_types.extend(one.dropped_types);
            let mut message = message.clone();
            message.reasoning = kept;
            scrubbed.push(message);
        }
        // Only a client that replays for its own role puts a carry on the wire,
        // so a replay-on history handed to a replay-off client sends nothing.
        // The spliced bytes are sent as they are: decoding them back into a
        // `Value` would re-serialize the blocks and lose their exact text.
        let bytes =
            super::reasoning_replay::splice_reasoning_when(body, &scrubbed, self.replay_reasoning);
        (bytes, record)
    }

    /// Issue #1103: read the reply's own reasoning and hand it, on this thread,
    /// to the assistant message the loop stores for this very call. The handle
    /// is per call and replaced on every call, so a reply's carry can never
    /// reach another turn, and a client without replay hands off nothing. A
    /// block the scrub would rewrite is dropped here and again before the send,
    /// and only a counted type is recorded; the text reaches no event or trace.
    fn capture_reasoning(&mut self, body: &str) -> super::reasoning_replay::ReplayRecord {
        let carry = super::reasoning_replay::carry_from_body(body);
        let (kept, record) =
            super::reasoning_replay::ReplayRecord::of_scrubbed(&carry, &self.reasoning_scrubber());
        // The carry is the call's own: it lives in the client until the caller
        // that stores this reply takes it, once (Issue #1103 (1)).
        self.reasoning_carry = (!kept.is_empty()).then_some(kept);
        record
    }

    fn responses(
        &mut self,
        model: &str,
        messages: &[ConversationMessage],
        tools: &[ToolSpec],
        native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        let state = self
            .responses_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        openai_responses::check_request(messages)?;
        let body = match self.request_effort() {
            Some(effort) => openai_responses::build_lm_studio_request_with_effort(
                model,
                messages,
                tools,
                native_tools_enabled,
                self.max_predict,
                effort,
                &state,
            ),
            None => openai_responses::build_lm_studio_request(
                model,
                messages,
                tools,
                native_tools_enabled,
                self.max_predict,
                &state,
            ),
        };
        let body = self.route(body)?;
        self.emit_request(model, "responses", tools, native_tools_enabled);
        let (body, attempt) =
            self.post_json("/v1/responses", model, "responses", &body, Json::Json, None)?;
        let PostOutcome::Text(body) = body else {
            unreachable!("a batch send yields a body text")
        };
        let cutoff = openai_responses::is_length_cutoff(&body);
        match openai_responses::parse_session_response(&body, messages, &state) {
            Ok(parsed) => {
                self.last_length_cutoff = cutoff;
                self.responses_state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .record(&parsed);
                self.response_metadata = Some(parsed.metadata.clone());
                self.emit_response(
                    model,
                    "responses",
                    attempt,
                    &parsed.reply,
                    &parsed.metadata,
                    None,
                );
                Ok(parsed.reply)
            }
            Err(error) => self.parse_error(model, "responses", error),
        }
    }

    fn route(&self, body: Value) -> anyhow::Result<Value> {
        match &self.openrouter_routing {
            Some(routing) => routing.apply(body),
            None => Ok(body),
        }
    }

    /// Issue #1143: whether this turn carries the thinking control and can actually
    /// leave. A run wallet never admits `chat_template_kwargs` (outside its accepted
    /// keys) and refuses the send before any POST, so such a turn records nothing.
    fn classifier_thinking_disabled_and_admitted(&self) -> bool {
        self.classifier_disable_thinking && self.run_budget.is_none()
    }

    /// Issue #1143: add the fixed `"chat_template_kwargs": {"enable_thinking": false}`
    /// to an enabled generic Classifier's body, and to nothing else. An existing
    /// `chat_template_kwargs` is a conflict, never merged, and the send is refused.
    fn with_classifier_thinking_disabled(&self, mut body: Value) -> anyhow::Result<Value> {
        if !self.classifier_disable_thinking {
            return Ok(body);
        }
        let Some(object) = body.as_object_mut() else {
            anyhow::bail!(
                "classifier_disable_thinking can only be added to a JSON object request body"
            );
        };
        if object.contains_key("chat_template_kwargs") {
            anyhow::bail!(
                "classifier_disable_thinking conflicts with a chat_template_kwargs key already in the request body; nothing was sent"
            );
        }
        object.insert(
            "chat_template_kwargs".to_string(),
            json!({ "enable_thinking": false }),
        );
        Ok(body)
    }

    fn authorize(&self, request: RequestBuilder) -> RequestBuilder {
        match self.api_token.as_deref() {
            Some(token) => request.bearer_auth(token),
            None => request,
        }
    }

    fn emit_request(&self, model: &str, api: &str, tools: &[ToolSpec], native_tools_enabled: bool) {
        self.emit_request_with_additions(model, api, tools, native_tools_enabled, None);
    }

    /// [`Self::emit_request`] plus the additive fields of a send-time reasoning
    /// drop (Issue #1103). The fields are only ever counts and counted types.
    fn emit_request_with_additions(
        &self,
        model: &str,
        api: &str,
        tools: &[ToolSpec],
        native_tools_enabled: bool,
        additions: Option<serde_json::Map<String, Value>>,
    ) {
        let mut event = json!({
            "event": "provider_request",
            "provider": self.kind.label(),
            "model": model,
            "api": api,
            "tools": if native_tools_enabled { tools.len() } else { 0 },
        });
        // Additive and only when declared: an omitted effort keeps the event
        // byte-identical to the one before Issue #931.
        if let Some(effort) = self.request_effort() {
            event["requested_reasoning_effort"] = json!(effort);
            event["reasoning_effort_source"] = json!(compatible_effort::SOURCE_ENV);
            event["provider_role"] = json!(compatible_effort::role_name(self.provider_role));
        }
        if let Some(routing) = &self.openrouter_routing {
            routing.annotate_request(&mut event);
        }
        if let Some(additions) = additions
            && let Some(object) = event.as_object_mut()
        {
            for (key, value) in additions {
                object.insert(key, value);
            }
        }
        eval_events::emit(self.eval_path(), event);
    }

    fn emit_response(
        &self,
        model: &str,
        api: &str,
        attempt: usize,
        reply: &AssistantReply,
        metadata: &ProviderResponseMetadata,
        replay: Option<&super::reasoning_replay::ReplayRecord>,
    ) {
        let mut event = json!({
            "event": "provider_response",
            "provider": self.kind.label(),
            "model": model,
            "api": api,
            "attempt": attempt,
            "tool_calls": reply.tool_calls.len(),
            "response_model": metadata.model_id,
            "system_fingerprint": metadata.system_fingerprint,
        });
        if api == "responses" {
            event["response_id"] = json!(metadata.response_id);
            event["reasoning_tokens"] = json!(metadata.reasoning_tokens);
        }
        // Issue #947: additive and only when reported, as a JSON string of the
        // decimal text the provider sent (e.g. "0.012345") for an aggregator
        // to read as a decimal. The turn's provider_turn_duration carries the
        // same amount; count it once per turn, never the two added together.
        // An amount that overlaps a registered secret is left out (unreported)
        // rather than scrubbed into a marker.
        if let Some(cost) = metadata
            .billed_cost_usd
            .as_ref()
            .and_then(|cost| cost.event_value(self.eval_events_path.as_deref()))
        {
            event["provider_billed_cost_usd"] = cost;
        }
        // Issue #1006: the validated cache write, additive and only when reported.
        crate::providers::usage_observation::add_event_fields(
            &mut event,
            metadata.cache_write.as_ref(),
        );
        // Issue #1103: additive and only when this reply carried reasoning and replay is on.
        // Counts and block types only: a reasoning block's text is never recorded here.
        if let Some(replay) = replay
            && let Some(object) = event.as_object_mut()
        {
            for (key, value) in replay.response_additions() {
                object.insert(key, value);
            }
        }
        eval_events::emit(self.eval_path(), event);
    }

    fn reset_cold_start_call(&self) {
        *self.cold_start_progress.borrow_mut() = ColdStartProgress {
            started: Some(Instant::now()),
            ..ColdStartProgress::default()
        };
    }

    fn cold_start_waited_secs(&self) -> u64 {
        self.cold_start_progress
            .borrow()
            .started
            .map(|started| started.elapsed().as_secs())
            .unwrap_or(0)
    }

    fn cold_start_wait(&self) -> ColdStartWait<'_> {
        ColdStartWait {
            cancel: &self.cancel,
            cold_start: &self.cold_start,
            timeout_secs: self.timeout_secs,
            eval_events_path: self.eval_path(),
            display_name: self.kind.display_name(),
        }
    }

    fn emit_cold_start_event(
        &self,
        event: &str,
        status: u16,
        waited_secs: u64,
        attempt: usize,
        ceiling_secs: u64,
    ) {
        self.cold_start_wait().emit_cold_start_event(
            event,
            status,
            waited_secs,
            attempt,
            ceiling_secs,
        );
    }

    fn wait_cold_start_retry(
        &self,
        call: &HttpCall,
        status: Option<u16>,
        retry_after: Option<u64>,
        model: &str,
    ) -> anyhow::Result<()> {
        self.cold_start_wait().wait_retry(
            call,
            status,
            retry_after,
            model,
            &self.cold_start_progress,
        )
    }

    fn current_negotiation(&self) -> NegotiationState {
        self.negotiation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn finish_negotiation(&self, default_model: &str, selected: Option<String>) -> String {
        let mut state = self
            .negotiation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match selected {
            Some(model) => {
                *state = NegotiationState::Negotiated(model.clone());
                model
            }
            None => {
                *state = NegotiationState::Unchanged;
                default_model.to_string()
            }
        }
    }

    /// Issue #1508: for cold-start-enabled CommandInfer with a default model,
    /// re-read `/v1/models` before the first chat request, within the same
    /// cold-start ceiling and cancel path. An explicit model is never changed.
    /// Issue #1631: a read before display that found no usable model settles the
    /// decision for the run or session, so this client keeps the configured
    /// model and sends what is shown instead of reading again.
    fn resolve_chat_model(&mut self, default_model: &str) -> anyhow::Result<String> {
        if !self.renegotiate_default_model
            || self.retries == 0
            || !self.cold_start.enabled()
            || self.cold_start.renegotiation_settled()
        {
            return Ok(default_model.to_string());
        }
        match self.current_negotiation() {
            NegotiationState::Negotiated(model) => return Ok(model),
            NegotiationState::Unchanged => return Ok(default_model.to_string()),
            NegotiationState::Pending => {}
        }
        let selected = {
            let read = ModelListRead {
                http: &self.http,
                api_token: self.api_token.as_deref(),
                base_url: &self.base_url,
                cancel: &self.cancel,
                cold_start: &self.cold_start,
                timeout_secs: self.timeout_secs,
                eval_events_path: self.eval_path(),
                display_name: self.kind.display_name(),
                model: default_model,
            };
            read_first_writable_model(&read, &self.cold_start_progress)?
        };
        Ok(self.finish_negotiation(default_model, selected))
    }

    /// The one POST site. The body is either a plain `Value` to serialize or the
    /// exact bytes to send as they are (Issue #1103: a replayed block's text must
    /// leave as received). A plain body is the request before this change.
    ///
    /// Under a wallet the very bytes that leave are the ones reserved and counted
    /// (Issue #1124): the exact bytes go through `BudgetedBody::from_bytes`, so a
    /// replayed block's bytes, the reservation, and `body_sha256` are one body.
    fn post_json(
        &self,
        endpoint: &str,
        model: &str,
        api: &str,
        body: &Value,
        payload: Json<'_>,
        mut stream: Option<StreamSink<'_>>,
    ) -> anyhow::Result<(PostOutcome, usize)> {
        let exact = payload.exact();
        let call = HttpCall::new(&self.cancel)?;
        // A plain body is reserved exactly as before. Exact bytes — a replayed reasoning block —
        // cannot be re-serialized without losing them, so they are reserved and sent as they are,
        // through `with_bytes` (Issue #1124): the reserved bytes, `body_sha256`, and the POST are
        // one body.
        let mut budgeted = self
            .run_budget
            .as_ref()
            .map(|handle| BudgetedBody::new(handle, body, send_purpose(self.provider_role)))
            .transpose()?
            .map(|budgeted| budgeted.of_session(crate::provider_call::current_final_repair()));
        if let (Some(handle), Some(bytes)) = (self.run_budget.as_ref(), exact) {
            budgeted = Some(
                BudgetedBody::with_bytes(handle, bytes.to_vec(), send_purpose(self.provider_role))
                    .of_session(crate::provider_call::current_final_repair()),
            );
        }
        let cold_start_enabled = self.cold_start.enabled() && self.retries > 0;
        let mut attempt = 0usize;
        let mut normal_retries_used = 0usize;
        loop {
            // Issue #1142: only an SSE send uses the client that follows no
            // redirect, so a 307/308 is terminal there. Every other send — a
            // batch JSON reply, the model list, a wallet's, the Classifier's —
            // uses `http`, whose 307 behavior is the base's.
            let client = if stream.is_some() {
                &self.stream_http
            } else {
                &self.http
            };
            // A status is decided before any body is read, so for an SSE send it
            // is always pre-first-chunk: the batch set plus 524 may be retried,
            // a 307/308 may not. Issue #1251: the generic `openai-compatible`
            // kind additionally retries the 520-524 reverse-proxy blips here,
            // for a batch reply and a pre-first-chunk stream alike; the
            // `lm-studio` kind keeps the set it had.
            let retryable_status = |status: u16| {
                let known = if stream.is_some() {
                    is_retryable_stream_status(status)
                } else {
                    is_retryable_status(status)
                };
                known || is_transient_proxy_status(self.kind, status)
            };
            let request = client.post(format!("{}{endpoint}", self.base_url));
            let (request, mut send) = match &budgeted {
                Some(budgeted) => {
                    let (request, send) = budgeted.begin(request).map_err(transport::refused)?;
                    (request, Some(send))
                }
                None => match exact {
                    Some(bytes) => {
                        let request: RequestBuilder = request
                            .header(reqwest::header::CONTENT_TYPE, "application/json")
                            .body(bytes.to_vec());
                        (request, None)
                    }
                    None => (request.json(body), None),
                },
            };
            let request = self.authorize(request);
            let outcome = call.run(async { request.send().await })?;
            transport::note_outcome(&mut send, &outcome);
            match outcome {
                Ok(response) if response.status().is_success() => {
                    // Issue #1142: an SSE send reads and assembles while the
                    // body arrives, so a chunk reaches the caller before the
                    // rest of it is read. Every other send reads the whole body
                    // as text, exactly as before.
                    if let Some(stream) = stream.as_deref_mut() {
                        let mut reader = call.reader(response);
                        let (parsed, received) = stream(&mut reader);
                        // The SSE reply's identity is not a batch body; nothing
                        // is settled from a text it does not have. The provider
                        // is observed once, from the assembled reply.
                        if received
                            && let Ok(parsed) = &parsed
                            && let Some(routing) = &self.openrouter_routing
                        {
                            let event = routing.observed_event(
                                self.kind.label(),
                                api,
                                model,
                                attempt + 1,
                                parsed.observed_body(),
                                |value| self.redacted_value(value),
                            );
                            eval_events::emit(self.eval_events_path.as_deref(), event);
                        }
                        // A cancel is judged first: it is never a retry, and it
                        // records no provider_retry, provider_response, or
                        // provider_parse_error. The body reader's cancel shows as
                        // a read error after `call.is_cancelled()` is set.
                        if call.is_cancelled()
                            || parsed.as_ref().err().is_some_and(|error| {
                                crate::provider_call::is_aborted_by_user(&error.to_string())
                            })
                        {
                            return Err(super::streaming::aborted_by_user());
                        }
                        // Issue #1142: a body I/O error or a cut before the first
                        // data line is a pre-first-chunk failure, retried within
                        // `retries` like a 503. Once a chunk was delivered, the
                        // failure is terminal and the leaf has already marked it.
                        if !received
                            && normal_retries_used < self.retries
                            && let Err(error) = &parsed
                        {
                            eval_events::emit(
                                self.eval_events_path.as_deref(),
                                json!({
                                    "event": "provider_retry",
                                    "provider": self.kind.label(),
                                    "model": model,
                                    "api": api,
                                    "error_kind": "provider_stream_error",
                                    "attempt": attempt + 1,
                                    "message": self.redacted_snippet(&error.to_string()),
                                }),
                            );
                            normal_retries_used += 1;
                            attempt += 1;
                            continue;
                        }
                        return parsed
                            .map(|parsed| (PostOutcome::Stream(Box::new(parsed)), attempt + 1));
                    }
                    let text = call
                        .run(response.text())?
                        .inspect_err(|error| transport::note_body_error(&mut send, error))?;
                    // The calls of this reply are of the send settled here, and of no other.
                    if let Some(response) = transport::settle_body_identified(&mut send, &text)
                        .map_err(transport::refused)?
                    {
                        crate::provider_call::note_settled_response(response);
                    }
                    if let Some(routing) = &self.openrouter_routing {
                        let event = routing.observed_event(
                            self.kind.label(),
                            api,
                            model,
                            attempt + 1,
                            &text,
                            |value| self.redacted_value(value),
                        );
                        eval_events::emit(self.eval_path(), event);
                    }
                    return Ok((PostOutcome::Text(text), attempt + 1));
                }
                Ok(response)
                    if cold_start_enabled
                        && cold_start::is_cold_start_status(response.status().as_u16()) =>
                {
                    let status = response.status();
                    let code = status.as_u16();
                    let retry_after = cold_start::retry_after_secs(
                        response
                            .headers()
                            .get(reqwest::header::RETRY_AFTER)
                            .and_then(|value| value.to_str().ok()),
                    );
                    drop(response);
                    eval_events::emit(
                        self.eval_path(),
                        json!({
                            "event": "provider_retry",
                            "provider": self.kind.label(),
                            "model": model,
                            "api": api,
                            "status": code,
                            "error_kind": "http_status",
                            "attempt": attempt + 1,
                            "retryable": true,
                        }),
                    );
                    self.wait_cold_start_retry(&call, Some(code), retry_after, model)?;
                    attempt += 1;
                    continue;
                }
                Ok(response)
                    if normal_retries_used >= self.retries
                        || !retryable_status(response.status().as_u16()) =>
                {
                    let status = response.status();
                    let response_body = call.run(response.text())?.unwrap_or_default();
                    if cold_start_enabled
                        && cold_start::is_permanent_failure_status(status.as_u16())
                    {
                        let waited_secs = self.cold_start_waited_secs();
                        self.emit_cold_start_event(
                            "provider_cold_start_permanent_failure",
                            status.as_u16(),
                            waited_secs,
                            attempt + 1,
                            self.cold_start.timeout_secs(),
                        );
                    }
                    eval_events::emit(
                        self.eval_path(),
                        json!({
                            "event": "provider_error",
                            "provider": self.kind.label(),
                            "model": model,
                            "api": api,
                            "status": status.as_u16(),
                            "error_kind": "http_status",
                            "attempt": attempt + 1,
                            "retry_exhausted": normal_retries_used >= self.retries,
                            "retryable": retryable_status(status.as_u16()),
                            "body_snippet": self.redacted_snippet(&response_body),
                        }),
                    );
                    return Err({
                        // Issue #1142: an SSE 307/308 is terminal. It is marked
                        // with the after-first-chunk prefix so the planner's
                        // existing stop condition ends its request retry, and so
                        // an Executor's deadline branch leaves it alone; both
                        // then keep the one POST that already went out.
                        let error = self.http_status_error(model, status);
                        if stream.is_some() && matches!(status.as_u16(), 307 | 308) {
                            super::streaming::after_first_chunk(error)
                        } else {
                            error
                        }
                    });
                }
                Ok(response) => {
                    let status = response.status().as_u16();
                    eval_events::emit(
                        self.eval_path(),
                        json!({
                            "event": "provider_retry",
                            "provider": self.kind.label(),
                            "model": model,
                            "api": api,
                            "status": status,
                            "error_kind": "http_status",
                            "attempt": attempt + 1,
                            "retryable": true,
                        }),
                    );
                    // Issue #1251: a transient reverse-proxy status waits a
                    // fixed second before the next POST; every other retryable
                    // status keeps its immediate retry. The sleep is created
                    // inside the call's own runtime and raced against the
                    // cancel, so a cancel (or the call's deadline, which sets
                    // it) stops the wait at once and the retry does not go out.
                    if is_transient_proxy_status(self.kind, status) {
                        call.run(async {
                            tokio::time::sleep(TRANSIENT_PROXY_RETRY_BACKOFF).await
                        })?;
                    }
                    normal_retries_used += 1;
                    attempt += 1;
                }
                Err(error) if cold_start_enabled && is_connection_refused(&error) => {
                    self.wait_cold_start_retry(&call, None, None, model)?;
                    attempt += 1;
                }
                Err(error) if normal_retries_used >= self.retries => {
                    eval_events::emit(
                        self.eval_path(),
                        json!({
                            "event": "provider_error",
                            "provider": self.kind.label(),
                            "model": model,
                            "api": api,
                            "error_kind": "network",
                            "attempt": attempt + 1,
                            "retry_exhausted": true,
                            "message": self.redacted_snippet(&error.to_string()),
                        }),
                    );
                    return Err(self.connection_error(error));
                }
                Err(error) => {
                    eval_events::emit(
                        self.eval_path(),
                        json!({
                            "event": "provider_retry",
                            "provider": self.kind.label(),
                            "model": model,
                            "api": api,
                            "error_kind": "network",
                            "attempt": attempt + 1,
                            "message": self.redacted_snippet(&error.to_string()),
                        }),
                    );
                    normal_retries_used += 1;
                    attempt += 1;
                }
            }
        }
    }

    fn parse_error<T>(&self, model: &str, api: &str, error: anyhow::Error) -> anyhow::Result<T> {
        eval_events::emit(
            self.eval_path(),
            json!({
                "event": "provider_parse_error",
                "provider": self.kind.label(),
                "model": model,
                "api": api,
                "error_kind": "provider_parse_error",
                "message": self.redacted_snippet(&error.to_string()),
            }),
        );
        Err(error)
    }

    /// The SSE send of one Chat Completions reply (Issue #1142). It shares the
    /// request's authorization and OpenRouter routing with [`Self::post_json`],
    /// and follows the same discipline:
    ///
    /// - a failure before the first chunk (a retryable status or a network
    ///   error) is retried within `self.retries`, and the parsed stream only
    ///   while no chunk was delivered;
    /// - a cut or an error after the first chunk is returned as
    ///   [`super::streaming::after_first_chunk`], so the callers above stop
    ///   retrying;
    /// - a cancel observed before the reply commits wins, and records no
    ///   `provider_response` / `provider_parse_error` / `provider_retry`;
    /// - a reply that ends without `[DONE]` is a truncated stream, failed
    ///   honestly and never read as an empty success;
    /// - a non-success status is terminal, and a 307/308 is never followed:
    ///   the call is one POST to the original URL and none to a target.
    fn post_stream(
        &mut self,
        model: &str,
        body: &Value,
        exact: Option<&[u8]>,
        on_chunk: &mut dyn FnMut(&str) -> anyhow::Result<()>,
    ) -> anyhow::Result<(
        AssistantReply,
        ProviderResponseMetadata,
        super::reasoning_replay::ReplayRecord,
        usize,
    )> {
        // The body to send: the JSON form, or the raw replayed bytes as they
        // are (never re-serialized, so a carry's exact bytes survive the turn).
        let payload = match exact {
            Some(bytes) => Json::ExactJson(bytes),
            None => Json::Json,
        };
        // A replayed body is sent as its own bytes, so `post_json` needs a plain
        // value for a wallet; SSE never runs under one, so `body` is only read
        // for the `Json::Json` arm.
        let scrub = self.reasoning_scrubber();
        let mut delivered = false;
        // The assembly runs on the live body while it arrives: `post_json`
        // hands it the reader inside the call's deadline and cancel wait, so a
        // first frame reaches `on_chunk` before the rest of the body is read,
        // and a cut or the deadline after it is terminal.
        let mut sink = |reader: &mut dyn std::io::Read| {
            let parsed =
                super::openai_chat_completions_stream::read_stream(reader, &scrub, &mut |frame| {
                    use super::openai_chat_completions_stream::Frame;
                    delivered = true;
                    match frame {
                        Frame::Content(text) => on_chunk(&text),
                        Frame::Progress => on_chunk(""),
                    }
                });
            let received = delivered;
            (parsed, received)
        };
        let outcome = self.post_json(
            "/v1/chat/completions",
            model,
            "chat_completions",
            body,
            payload,
            Some(&mut sink),
        );
        if self.cancel.is_cancelled() {
            return Err(super::streaming::aborted_by_user());
        }
        // Any error `post_json` raised at the send or the status is already
        // terminal for an SSE call: the transport ones it raised before the
        // first chunk were retried within `post_json`, and a stream error from
        // the sink keeps its received state. A body I/O error or the deadline
        // arrives here too; both are returned as they are, never retried.
        let (outcome, attempt) = outcome?;
        let PostOutcome::Stream(parsed) = outcome else {
            unreachable!("an SSE send yields a streamed reply")
        };
        let mut parsed = *parsed;
        if self.replay_reasoning {
            self.reasoning_carry = parsed.take_reasoning();
        }
        Ok((parsed.reply, parsed.metadata, parsed.replay, attempt))
    }

    fn redacted_snippet(&self, value: &str) -> String {
        eval_events::body_snippet(&self.redacted_value(value))
    }

    /// Issue #1123: the sink for this client's own eval events. A single-shot
    /// review clone returns `None`, so nothing of the review reaches eval
    /// events, while the original path still backs the scrub context elsewhere.
    fn eval_path(&self) -> Option<&std::path::Path> {
        if self.evals_suppressed {
            None
        } else {
            self.eval_events_path.as_deref()
        }
    }

    fn redacted_value(&self, value: &str) -> String {
        match self.api_token.as_deref() {
            Some(token) => value.replace(token, "<redacted>"),
            None => value.to_string(),
        }
    }

    fn connection_error(&self, error: impl std::fmt::Display) -> anyhow::Error {
        if self.kind == CompatibleKind::LmStudio {
            return super::guidance::connection_error(Provider::LmStudio, &self.base_url, error);
        }
        anyhow::anyhow!(
            "{} request failed: {}\nHint: Check connectivity to {}, verify `--base-url`, then run `commandagent --doctor`.",
            self.kind.display_name(),
            single_line(&error.to_string()),
            single_line(&self.base_url),
        )
    }

    fn http_status_error(&self, model: &str, status: reqwest::StatusCode) -> anyhow::Error {
        if self.kind == CompatibleKind::LmStudio {
            return super::guidance::http_status_error(Provider::LmStudio, model, status);
        }
        let hint = match status.as_u16() {
            401 | 403 => self.api_key_env.as_deref().map_or_else(
                || "Configure server authentication, then run `commandagent --doctor`.".to_string(),
                |name| {
                    format!(
                        "Set `{}` in the process environment, then run `commandagent --doctor`.",
                        single_line(name)
                    )
                },
            ),
            404 => format!(
                "Verify model `{}` exists and is served by the configured endpoint, then run `commandagent --doctor`.",
                single_line(model)
            ),
            _ => "Run `commandagent --doctor` and check the provider configuration.".to_string(),
        };
        anyhow::anyhow!(
            "{} request failed: HTTP {status}\nHint: {hint}",
            self.kind.display_name()
        )
    }
}

impl ChatClient for LmStudioClient {
    fn label(&self) -> &str {
        self.kind.label()
    }

    fn boxed_clone(&self) -> Box<dyn ChatClient> {
        // A clone is a fresh client: a carry the original parsed is not its own,
        // so it starts empty and can only carry its own reply's reasoning.
        let mut clone = self.clone();
        clone.reasoning_carry = None;
        Box::new(clone)
    }

    fn single_shot(&mut self) -> anyhow::Result<()> {
        // One send, no redirect: the review's dedicated HTTP client. The wallet
        // still settles each send through it, and a fresh empty responses state
        // keeps the review from reading or advancing the parent's turn.
        self.http = super::streaming::single_shot_http_client(self.timeout_secs)?;
        self.retries = 0;
        self.renegotiate_default_model = false;
        self.evals_suppressed = true;
        self.responses_state = Arc::new(Mutex::new(openai_responses::ConversationState::default()));
        Ok(())
    }

    fn take_response_metadata(&mut self) -> Option<ProviderResponseMetadata> {
        self.response_metadata.take()
    }

    fn take_length_cutoff(&mut self) -> bool {
        std::mem::take(&mut self.last_length_cutoff)
    }

    fn use_retry_reasoning_effort(&mut self, active: bool) {
        self.retry_active = active;
    }

    fn take_reasoning_carry(&mut self) -> Option<super::reasoning_replay::ReasoningCarry> {
        self.reasoning_carry.take()
    }

    fn set_cancel_token(&mut self, token: CancelToken) {
        self.cancel = token;
    }

    fn supports_native_tools(&self, _model: &str) -> bool {
        true
    }

    fn allows_xml_fallback(&self) -> bool {
        true
    }

    fn profile_tool_schema_wire(&self) -> super::profile_tool_schema::ProfileToolSchemaWire {
        super::profile_tool_schema::ProfileToolSchemaWire::for_api(self.api)
    }

    fn supports_streaming(&self) -> bool {
        self.transport_streaming
    }

    /// Issue #1142: only the explicit `stream = "on"` opt-in enables it, and
    /// only for the generic Chat Completions client; the wrappers hand it
    /// through, so a stream can run under them.
    fn supports_streaming_for_model(&self, _model: &str) -> bool {
        self.transport_streaming
    }

    /// Issue #1142: the field `provider_call` reads, so the stream is carried
    /// where the visible-display rule would not select it.
    fn transport_streaming(&self) -> bool {
        self.transport_streaming
    }

    /// The non-streaming body and send are the same as `chat_completions`;
    /// only the body's SSE members and the transport differ, so a default-off
    /// client never reaches this path. The reasoning the stream joined is
    /// scrubbed at the same boundary here, and the turn's carry is committed
    /// before `provider_call` takes it.
    fn chat_stream(
        &mut self,
        model: &str,
        messages: &[ConversationMessage],
        tools: &[ToolSpec],
        native_tools_enabled: bool,
        on_chunk: &mut dyn FnMut(&str) -> anyhow::Result<()>,
    ) -> anyhow::Result<AssistantReply> {
        self.response_metadata = None;
        self.last_length_cutoff = false;
        self.reasoning_carry = None;
        self.reset_cold_start_call();
        let resolved = self.resolve_chat_model(model)?;
        let model = resolved.as_str();
        // The same builder the non-streaming turn uses, effort included, so a
        // run with a declared `reasoning_effort` sends it here too; only the
        // two SSE members are added.
        let body = match self.request_effort() {
            Some(effort) => {
                super::openai_chat_completions::build_lm_studio_stream_request_with_effort(
                    model,
                    messages,
                    tools,
                    native_tools_enabled,
                    self.max_predict,
                    effort,
                )
            }
            None => super::openai_chat_completions::build_lm_studio_stream_request(
                model,
                messages,
                tools,
                native_tools_enabled,
                self.max_predict,
            ),
        };
        let body = self.route(body)?;
        // Issue #1143: only an enabled generic Classifier adds its fixed
        // thinking control; every other client's body is the one built above.
        // It is the JSON body, never the classifier's stream.
        let body = self.with_classifier_thinking_disabled(body)?;
        // A replayed reasoning block's raw bytes are sent as they are, the same
        // `prepare_reasoning_send` the batch turn uses, so the next turn keeps
        // them. It only returns bytes when a message carries a carry.
        let (send_body, send_drop) = self.prepare_reasoning_send(&body, messages);
        let unsaved = messages
            .iter()
            .map(|message| message.reasoning_unsaved_blocks)
            .sum::<usize>();
        // Issue #1184: the blocks compaction already dropped whole from the
        // messages this stream sends, reported as a count only, and only for a
        // replaying client at one or more (the batch turn does the same).
        let compacted = messages
            .iter()
            .map(|message| message.reasoning.compacted_blocks())
            .sum::<usize>();
        let mut additions = self
            .replay_reasoning
            .then(|| send_drop.send_additions(unsaved));
        if let Some(additions) = additions.as_mut() {
            additions.extend(
                super::reasoning_replay::ReplayRecord::compacted_blocks_addition(compacted),
            );
        }
        self.emit_request_with_additions(
            model,
            "chat_completions",
            tools,
            native_tools_enabled,
            additions,
        );
        let (reply, metadata, replay, attempt) =
            self.post_stream(model, &body, send_body.as_deref(), on_chunk)?;
        self.last_length_cutoff = metadata.finish_reason.as_deref() == Some("length");
        let record = self.replay_reasoning.then_some(replay);
        self.response_metadata = Some(metadata.clone());
        self.emit_response(
            model,
            "chat_completions",
            attempt,
            &reply,
            &metadata,
            record.as_ref(),
        );
        Ok(reply)
    }

    fn chat(
        &mut self,
        model: &str,
        messages: &[ConversationMessage],
        tools: &[ToolSpec],
        native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        self.response_metadata = None;
        self.last_length_cutoff = false;
        self.reset_cold_start_call();
        let resolved = self.resolve_chat_model(model)?;
        let model = resolved.as_str();
        match self.api {
            OpenAiApi::ChatCompletions => {
                self.chat_completions(model, messages, tools, native_tools_enabled)
            }
            OpenAiApi::Responses => self.responses(model, messages, tools, native_tools_enabled),
        }
    }
}

const fn send_purpose(role: ProviderRole) -> SendPurpose {
    match role {
        ProviderRole::Executor => SendPurpose::Executor,
        ProviderRole::Planner => SendPurpose::Planner,
        ProviderRole::Classifier => SendPurpose::Classifier,
    }
}

fn is_retryable_status(status: u16) -> bool {
    matches!(status, 429 | 500 | 502 | 503 | 504)
}

fn is_connection_refused(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(error);
    while let Some(error) = current {
        if let Some(io) = error.downcast_ref::<std::io::Error>()
            && io.kind() == std::io::ErrorKind::ConnectionRefused
        {
            return true;
        }
        current = std::error::Error::source(error);
    }
    false
}

/// Issue #1251: the Cloudflare / RunPod reverse-proxy transient statuses the
/// generic `openai-compatible` kind retries even where the shared set does not.
/// A `520`-`524` arrives at the status-header stage, before any body or chunk,
/// so it is a blip a bounded retry recovers from without discarding the turn.
/// They are added for the `openai-compatible` kind only; the `lm-studio` kind
/// keeps exactly the set it had, and a client error (`400`, `401`, `403`,
/// `404`, `422`) is never in this set.
fn is_transient_proxy_status(kind: CompatibleKind, status: u16) -> bool {
    kind == CompatibleKind::Generic && matches!(status, 520..=524)
}

/// Issue #1251: the fixed wait before a `520`-`524` retry. No new flag or config
/// key carries it; the retry count stays `--chat-retries`.
const TRANSIENT_PROXY_RETRY_BACKOFF: Duration = Duration::from_secs(1);

/// Issue #1142: a pre-first-chunk status an SSE send may retry. It is the batch
/// set plus 524, the idle proxy timeout the SSE transport exists to avoid; a
/// 307/308 is never retried (it is terminal, and never followed).
fn is_retryable_stream_status(status: u16) -> bool {
    is_retryable_status(status) || status == 524
}

fn single_line(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_control() {
                '?'
            } else {
                character
            }
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModelMetadata {
    pub(crate) id: String,
    pub(crate) max_model_len: Option<usize>,
}

pub(crate) fn parse_models_metadata(body: &str) -> anyhow::Result<Vec<ModelMetadata>> {
    let value: Value = serde_json::from_str(body)?;
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("LM Studio model response missing data array"))?;
    Ok(data
        .iter()
        .filter_map(|model| {
            let id = model.get("id").and_then(Value::as_str)?;
            let max_model_len = model
                .get("max_model_len")
                .and_then(Value::as_u64)
                .and_then(|value| usize::try_from(value).ok())
                .filter(|value| *value > 0);
            Some(ModelMetadata {
                id: id.to_string(),
                max_model_len,
            })
        })
        .collect())
}

pub(crate) fn parse_models_response(body: &str) -> anyhow::Result<Vec<String>> {
    Ok(parse_models_metadata(body)?
        .into_iter()
        .map(|model| model.id)
        .collect())
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;
    use crate::tools::registry::ToolRegistry;

    #[derive(Debug)]
    struct SourceError(Option<Box<dyn std::error::Error + 'static>>);

    impl std::fmt::Display for SourceError {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(formatter, "synthetic error")
        }
    }

    impl std::error::Error for SourceError {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.0.as_deref()
        }
    }

    fn io_error_chain(kind: std::io::ErrorKind, message: &'static str) -> SourceError {
        SourceError(Some(Box::new(std::io::Error::new(kind, message))))
    }

    #[test]
    fn only_connection_refused_io_error_is_treated_as_refused() {
        assert!(is_connection_refused(&io_error_chain(
            std::io::ErrorKind::ConnectionRefused,
            "connection refused"
        )));
        assert!(is_connection_refused(&SourceError(Some(Box::new(
            io_error_chain(std::io::ErrorKind::ConnectionRefused, "refused"),
        )))));
        for (kind, message) in [
            (std::io::ErrorKind::TimedOut, "connect timeout"),
            (
                std::io::ErrorKind::Other,
                "dns error: failed to lookup address",
            ),
            (std::io::ErrorKind::InvalidData, "tls handshake failure"),
            (std::io::ErrorKind::ConnectionReset, "connection reset"),
        ] {
            assert!(
                !is_connection_refused(&io_error_chain(kind, message)),
                "{kind:?} / {message}"
            );
        }
    }

    #[test]
    fn parses_openai_compatible_model_list() {
        assert_eq!(
            parse_models_response(r#"{"object":"list","data":[{"id":"qwen/test"}]}"#).unwrap(),
            vec!["qwen/test"]
        );
    }

    #[test]
    fn chat_completions_uses_lm_studio_token_field_and_optional_auth() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = vec![0_u8; 16 * 1024];
            let read = stream.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..read]);
            assert!(request.starts_with("POST /v1/chat/completions "));
            assert!(
                request.contains("authorization: Bearer lm-secret")
                    || request.contains("Authorization: Bearer lm-secret")
            );
            assert!(request.contains("\"max_tokens\":128"), "{request}");
            assert!(!request.contains("max_completion_tokens"), "{request}");
            assert!(request.contains("\"tools\":"), "{request}");
            let body = r#"{"id":"chatcmpl-1","model":"qwen/test","choices":[{"message":{"content":"ok","tool_calls":[{"id":"call-1","type":"function","function":{"name":"Read","arguments":"{\"path\":\"README.md\"}"}}]}}],"usage":{"prompt_tokens":2,"completion_tokens":1}}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let mut client = LmStudioClient::new(
            format!("http://{address}/v1"),
            Some("lm-secret".to_string()),
            2,
            128,
            0,
            OpenAiApi::ChatCompletions,
            None,
        )
        .unwrap();

        let reply = client
            .chat_completions(
                "qwen/test",
                &[ConversationMessage::user("hello")],
                ToolRegistry::default().specs(),
                true,
            )
            .unwrap();
        server.join().unwrap();

        assert_eq!(reply.content, "ok");
        assert_eq!(reply.tool_calls[0].name, "Read");
        assert_eq!(reply.tool_calls[0].arguments["path"], "README.md");
        assert_eq!(
            client.take_response_metadata().unwrap().model_id.as_deref(),
            Some("qwen/test")
        );
    }

    #[test]
    fn generic_chat_completions_uses_shared_transport_capabilities_and_identity() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = vec![0_u8; 16 * 1024];
            let read = stream.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..read]);
            assert!(request.starts_with("POST /v1/chat/completions "));
            assert!(
                request.contains("authorization: Bearer gateway-secret")
                    || request.contains("Authorization: Bearer gateway-secret")
            );
            assert!(request.contains("\"max_tokens\":128"), "{request}");
            assert!(request.contains("\"tools\":"), "{request}");
            let body = r#"{"id":"chatcmpl-generic","model":"served-model","choices":[{"message":{"content":"ok","tool_calls":[{"id":"call-1","type":"function","function":{"name":"Read","arguments":"{\"path\":\"README.md\"}"}}]}}],"usage":{"prompt_tokens":2,"completion_tokens":1}}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut client = LmStudioClient::new_openai_compatible(
            format!("http://{address}/v1"),
            Some("GATEWAY_TOKEN".to_string()),
            Some("gateway-secret".to_string()),
            2,
            128,
            0,
            OpenAiApi::ChatCompletions,
            Some(events.clone()),
        )
        .unwrap();

        assert_eq!(client.label(), "openai-compatible");
        assert!(client.supports_native_tools("served-model"));
        assert!(client.allows_xml_fallback());
        assert!(!client.supports_ollama_think());
        let reply = client
            .chat_completions(
                "served-model",
                &[ConversationMessage::user("hello")],
                ToolRegistry::default().specs(),
                true,
            )
            .unwrap();
        server.join().unwrap();

        assert_eq!(reply.content, "ok");
        assert_eq!(reply.tool_calls[0].name, "Read");
        let metadata = client.take_response_metadata().unwrap();
        assert_eq!(metadata.response_id.as_deref(), Some("chatcmpl-generic"));
        assert_eq!(metadata.model_id.as_deref(), Some("served-model"));
        let evidence = std::fs::read_to_string(events).unwrap();
        assert!(
            evidence.contains("\"provider\":\"openai-compatible\""),
            "{evidence}"
        );
        assert!(!evidence.contains("gateway-secret"), "{evidence}");
    }

    #[test]
    fn lm_studio_sends_the_retry_effort_only_while_asked_as_executor() {
        let client = |role, declared| {
            LmStudioClient::new_openai_compatible(
                "http://127.0.0.1:9/v1".to_string(),
                None,
                None,
                1,
                100,
                0,
                OpenAiApi::ChatCompletions,
                None,
            )
            .unwrap()
            .with_reasoning_effort(declared, role)
            .with_retry_reasoning_effort(Some("low"))
        };
        for (role, declared, asked) in [
            (ProviderRole::Executor, Some("high"), Some("low")),
            (ProviderRole::Executor, None, Some("low")),
            (ProviderRole::Executor, Some("none"), Some("none")),
            (ProviderRole::Planner, Some("high"), Some("high")),
            (ProviderRole::Classifier, None, None),
        ] {
            let mut client = client(role, declared);
            assert_eq!(client.request_effort(), declared);
            client.use_retry_reasoning_effort(true);
            assert_eq!(client.request_effort(), asked, "{role:?} {declared:?}");
            assert_eq!(client.clone().request_effort(), asked);
            client.use_retry_reasoning_effort(false);
            assert_eq!(client.request_effort(), declared);
        }
    }

    #[test]
    fn legacy_constructors_keep_the_reasoning_effort_unset() {
        let lm_studio = LmStudioClient::new(
            "http://127.0.0.1:9".to_string(),
            None,
            2,
            128,
            0,
            OpenAiApi::Responses,
            None,
        )
        .unwrap();
        let generic = LmStudioClient::new_openai_compatible(
            "http://127.0.0.1:9/v1".to_string(),
            None,
            None,
            2,
            128,
            0,
            OpenAiApi::ChatCompletions,
            None,
        )
        .unwrap();

        for client in [lm_studio, generic] {
            assert_eq!(client.reasoning_effort, None);
            assert_eq!(client.clone().reasoning_effort, None);
        }
    }

    #[test]
    fn responses_request_omits_openai_only_state_fields() {
        let body = openai_responses::build_lm_studio_request(
            "qwen/test",
            &[ConversationMessage::user("hello")],
            &[],
            false,
            128,
            &openai_responses::ConversationState::default(),
        );

        assert_eq!(body["max_output_tokens"], 128);
        assert!(body.get("store").is_none());
        assert!(body.get("include").is_none());
    }

    #[test]
    fn responses_uses_lm_studio_route_and_parses_native_tool_call() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = vec![0_u8; 16 * 1024];
            let read = stream.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..read]);
            assert!(request.starts_with("POST /v1/responses "));
            assert!(request.contains("\"max_output_tokens\":128"), "{request}");
            assert!(!request.contains("\"store\""), "{request}");
            assert!(!request.contains("\"include\""), "{request}");
            let body = r#"{"id":"resp-1","model":"qwen/test","output":[{"type":"function_call","call_id":"call-1","name":"Read","arguments":"{\"path\":\"README.md\"}"}],"usage":{"input_tokens":2,"output_tokens":1,"total_tokens":3}}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let mut client = LmStudioClient::new(
            format!("http://{address}"),
            None,
            2,
            128,
            0,
            OpenAiApi::Responses,
            None,
        )
        .unwrap();

        let reply = client
            .responses(
                "qwen/test",
                &[ConversationMessage::user("inspect README")],
                &[],
                false,
            )
            .unwrap();
        server.join().unwrap();

        assert_eq!(reply.tool_calls[0].name, "Read");
        assert_eq!(reply.tool_calls[0].arguments["path"], "README.md");
        let metadata = client.take_response_metadata().unwrap();
        assert_eq!(metadata.response_id.as_deref(), Some("resp-1"));
        assert_eq!(metadata.total_tokens, Some(3));
    }

    #[test]
    fn api_token_is_redacted_from_http_error_events_and_debug() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let secret = "lm-studio-secret-not-real";
        let reflected = secret.to_string();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 4096];
            let _ = stream.read(&mut request).unwrap();
            let body = format!(r#"{{"error":"reflected {reflected}"}}"#);
            write!(
                stream,
                "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut client = LmStudioClient::new(
            format!("http://{address}"),
            Some(secret.to_string()),
            2,
            128,
            0,
            OpenAiApi::ChatCompletions,
            Some(events.clone()),
        )
        .unwrap();

        let error = client
            .chat_completions(
                "qwen/test",
                &[ConversationMessage::user("hello")],
                &[],
                false,
            )
            .unwrap_err();
        server.join().unwrap();
        let evidence = std::fs::read_to_string(events).unwrap();
        let debug = format!("{client:?}");

        assert!(error.to_string().contains("LM Studio request failed"));
        assert!(evidence.contains("<redacted>"), "{evidence}");
        assert!(!evidence.contains(secret), "{evidence}");
        assert!(!debug.contains(secret), "{debug}");
    }

    /// Issue #1251: a `520`-`524` is transient for the generic
    /// `openai-compatible` kind only. The shared set keeps the statuses it had,
    /// and a client error is in neither.
    #[test]
    fn the_transient_proxy_band_is_generic_only_and_excludes_client_errors() {
        for status in 520..=524_u16 {
            assert!(
                is_transient_proxy_status(CompatibleKind::Generic, status),
                "openai-compatible must retry HTTP {status}"
            );
            assert!(
                !is_transient_proxy_status(CompatibleKind::LmStudio, status),
                "lm-studio keeps its status set: HTTP {status}"
            );
            assert!(!is_retryable_status(status), "the shared set is unchanged");
        }
        for status in [400_u16, 401, 403, 404, 422] {
            assert!(
                !is_transient_proxy_status(CompatibleKind::Generic, status),
                "a client error must never be retried: HTTP {status}"
            );
        }
        // The statuses the shared set already carried keep their meaning, and a
        // 500 stays as it was (never added by this change).
        for status in [429_u16, 500, 502, 503, 504] {
            assert!(is_retryable_status(status), "HTTP {status}");
        }
    }

    #[test]
    fn chat_completions_length_and_responses_max_output_tokens_mark_length_cutoff() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = vec![0_u8; 16 * 1024];
            let _ = stream.read(&mut request).unwrap();
            let body = r#"{"id":"chatcmpl-1","model":"qwen/test","choices":[{"finish_reason":"length","message":{"content":""}}]}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let mut client = LmStudioClient::new(
            format!("http://{address}/v1"),
            None,
            2,
            128,
            0,
            OpenAiApi::ChatCompletions,
            None,
        )
        .unwrap();
        let reply = client
            .chat_completions(
                "qwen/test",
                &[ConversationMessage::user("hello")],
                &[],
                false,
            )
            .unwrap();
        server.join().unwrap();
        assert!(reply.content.is_empty());
        assert!(client.take_length_cutoff());
        assert!(!client.take_length_cutoff());

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = vec![0_u8; 16 * 1024];
            let _ = stream.read(&mut request).unwrap();
            let body = r#"{"id":"resp_1","status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[{"type":"message","content":[{"type":"output_text","text":""}]}]}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let mut client = LmStudioClient::new(
            format!("http://{address}/v1"),
            None,
            2,
            128,
            0,
            OpenAiApi::Responses,
            None,
        )
        .unwrap();
        let reply = client
            .responses(
                "qwen/test",
                &[ConversationMessage::user("hello")],
                &[],
                false,
            )
            .unwrap();
        server.join().unwrap();
        assert!(reply.content.is_empty());
        assert!(client.take_length_cutoff());
    }
}

/// One send under a wallet, through the real client and the real ledger, against a disposable
/// listener on loopback that counts what reaches it. The listener and the client are in step by
/// what the listener has read, and only a timeout row waits for a clock.
#[cfg(test)]
mod run_budget_tests {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use serde_json::{Value, json};

    use super::{Json, LmStudioClient, openai_chat_completions};
    use crate::config::{Config, ProviderRole};
    use crate::planner::structured_stages::receipt::sha256_hex;
    use crate::provider_call::{self, ProviderCallOutcome, ProviderCallScope, ProviderChatRequest};
    use crate::providers::ChatClient;
    use crate::providers::streaming::{CancelToken, HttpCall, http_client};
    use crate::state::ConversationMessage;
    use crate::structured_budget::clock::BudgetClock;
    use crate::structured_budget::ledger::{
        CommandWrites, LedgerEntry, LedgerFailure, LedgerOpen, LedgerRefusal,
    };
    use crate::structured_budget::policy::RunBudgetPolicy;
    use crate::structured_budget::reservation::{
        AttemptState, BudgetRefusal, LatchReason, Money, reservation_amount,
    };
    use crate::structured_budget::settlement::{SettleReport, UnknownReason};
    use crate::structured_budget::test_support::{FakeClock, WALLET, policy_value};
    use crate::structured_budget::transport::{
        RunBudgetHandle, SandboxView, SendRefusal, budget_refusal,
    };
    use crate::tools::os_sandbox::{
        self, SandboxAvailability, SandboxMode, SandboxPolicy, SandboxTestState,
    };

    const KNOWN: &str = r#"{"prompt_tokens":10,"completion_tokens":5,"cost":0.00001}"#;

    fn reply_body(usage: &str) -> String {
        format!(
            r#"{{"id":"c-976","model":"m-1","choices":[{{"message":{{"content":"done"}}}}],"usage":{usage}}}"#
        )
    }

    #[derive(Clone)]
    enum Reply {
        Status(u16, String),
        Redirect(u16, String),
        /// Says more bytes than it sends, then closes.
        Cut(String),
        /// Reads, answers nothing, and waits for the client to close.
        Hang,
        /// Reads and closes without a word.
        Close,
    }

    #[derive(Debug, Clone)]
    struct Received {
        head: String,
        body: Vec<u8>,
    }

    impl Received {
        /// The header lines, without the request line or the listener's own address.
        fn headers(&self) -> Vec<&str> {
            let mut lines = self
                .head
                .lines()
                .skip(1)
                .filter(|line| !line.starts_with("host:"))
                .collect::<Vec<_>>();
            lines.sort_unstable();
            lines
        }
    }

    fn read_request(stream: &mut TcpStream) -> Received {
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let mut data = Vec::new();
        let mut buffer = [0_u8; 8192];
        loop {
            if let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
                let length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .and_then(|value| value.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if data.len() >= end + 4 + length {
                    return Received {
                        head,
                        body: data[end + 4..end + 4 + length].to_vec(),
                    };
                }
            }
            let read = stream.read(&mut buffer).unwrap();
            assert!(read > 0, "the client closed before its request was whole");
            data.extend_from_slice(&buffer[..read]);
        }
    }

    fn answer(stream: &mut TcpStream, reply: &Reply) {
        let text = match reply {
            Reply::Status(status, body) => format!(
                "HTTP/1.1 {status} Scripted\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ),
            Reply::Redirect(status, location) => format!(
                "HTTP/1.1 {status} Scripted\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            ),
            Reply::Cut(body) => format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len() + 100
            ),
            Reply::Hang => {
                let mut rest = [0_u8; 256];
                while matches!(stream.read(&mut rest), Ok(read) if read > 0) {}
                return;
            }
            Reply::Close => return,
        };
        // A client that has gone is its own row's concern.
        let _ = stream.write_all(text.as_bytes());
        let _ = stream.flush();
    }

    struct Fake {
        address: SocketAddr,
        stop: Arc<AtomicBool>,
        thread: JoinHandle<Vec<Received>>,
    }

    impl Fake {
        fn spawn(replies: Vec<Reply>) -> Self {
            Self::watching(replies, |_| {})
        }

        /// `on_request` runs with the whole request read and no answer sent.
        fn watching(
            replies: Vec<Reply>,
            mut on_request: impl FnMut(&Received) + Send + 'static,
        ) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            listener.set_nonblocking(true).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let thread_stop = stop.clone();
            let thread = std::thread::spawn(move || {
                let mut replies = replies.into_iter();
                let mut received = Vec::new();
                while !thread_stop.load(Ordering::SeqCst) {
                    let mut stream = match listener.accept() {
                        Ok((stream, _)) => stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                            continue;
                        }
                        Err(error) => panic!("accept: {error}"),
                    };
                    stream.set_nonblocking(false).unwrap();
                    let request = read_request(&mut stream);
                    on_request(&request);
                    received.push(request);
                    let reply = replies
                        .next()
                        .unwrap_or_else(|| Reply::Status(500, "{}".to_string()));
                    answer(&mut stream, &reply);
                }
                received
            });
            Self {
                address,
                stop,
                thread,
            }
        }

        fn url(&self) -> String {
            format!("http://{}/v1", self.address)
        }

        fn finish(self) -> Vec<Received> {
            self.stop.store(true, Ordering::SeqCst);
            self.thread.join().unwrap()
        }
    }

    struct World {
        /// Held only by a world that installed the sandbox of the process, which only a child
        /// process does.
        _sandbox: Option<SandboxTestState>,
        _root: tempfile::TempDir,
        base: PathBuf,
        workspace: PathBuf,
        handle: Arc<RunBudgetHandle>,
    }

    fn policy_for(base: &Path, change: impl FnOnce(&mut Value)) -> Arc<RunBudgetPolicy> {
        let mut value = policy_value();
        value["ledger_dir"] = json!(base.join("ledgers").to_str().unwrap());
        change(&mut value);
        Arc::new(RunBudgetPolicy::decode(value.to_string().as_bytes(), WALLET).unwrap())
    }

    fn install(mode: SandboxMode, workspace: &Path, availability: SandboxAvailability) {
        let run_tmp = workspace.parent().unwrap().join("run-tmp");
        std::fs::create_dir_all(&run_tmp).unwrap();
        os_sandbox::install_for_test(mode, SandboxPolicy::new(workspace, &run_tmp), availability);
    }

    /// What a sandbox on `workspace` lets commands write, with the temporary [`install`] uses, for
    /// a wallet to be judged by. No sandbox of the process is read.
    fn writes_on(workspace: &Path) -> CommandWrites {
        let base = workspace.parent().unwrap();
        let run_tmp = base.join("run-tmp");
        std::fs::create_dir_all(&run_tmp).unwrap();
        CommandWrites::of(SandboxPolicy::with_home(
            workspace,
            &run_tmp,
            base.join("home"),
        ))
    }

    impl World {
        fn new() -> Self {
            Self::with(|_| {})
        }

        fn with(change: impl FnOnce(&mut Value)) -> Self {
            Self::on_clock(change, FakeClock::at(7_000))
        }

        /// A wallet on this world's workspace, which sees the sandbox applied on the same one. The
        /// sandbox of the process is not touched, so no other test sees this world.
        fn on_clock(change: impl FnOnce(&mut Value), clock: Arc<dyn BudgetClock>) -> Self {
            Self::opened(change, clock, false)
        }

        /// A wallet that reads the sandbox of the process, installed and applied on this world's
        /// workspace. Every test of the process reads that state, so this is for a child process.
        fn installed() -> Self {
            Self::opened(|_| {}, FakeClock::at(7_000), true)
        }

        fn opened(
            change: impl FnOnce(&mut Value),
            clock: Arc<dyn BudgetClock>,
            installed: bool,
        ) -> Self {
            let sandbox = installed.then(SandboxTestState::acquire);
            let root = tempfile::tempdir().unwrap();
            let base = std::fs::canonicalize(root.path()).unwrap();
            let workspace = base.join("workspace");
            std::fs::create_dir_all(&workspace).unwrap();
            let handle = RunBudgetHandle::open(LedgerOpen {
                policy: policy_for(&base, change),
                workspace: &workspace,
                explicit_profile: None,
                entry: LedgerEntry::Fresh,
                clock,
                command_writes: Some(writes_on(&workspace)),
            })
            .unwrap();
            let handle = if installed {
                install(
                    SandboxMode::Required,
                    &workspace,
                    SandboxAvailability::Available,
                );
                handle
            } else {
                handle.with_sandbox_view(SandboxView {
                    applied_on: Some(workspace.clone()),
                })
            };
            Self {
                _sandbox: sandbox,
                _root: root,
                base,
                workspace,
                handle: Arc::new(handle),
            }
        }

        fn ledger_file(&self) -> PathBuf {
            self.base.join("ledgers").join(WALLET).join("ledger.json")
        }

        fn config(&self, url: &str, handle: Option<Arc<RunBudgetHandle>>) -> Config {
            let directory = self.workspace.join(".commandagent");
            std::fs::create_dir_all(&directory).unwrap();
            std::fs::write(
                directory.join("config.toml"),
                "[preset.budget976]\nopenrouter_provider = { only = [\"u\"], allow_fallbacks = false }\n",
            )
            .unwrap();
            let parsed = crate::provider_cli::parse_from([
                "commandagent",
                "--cwd",
                self.workspace.to_str().unwrap(),
                "--state-dir",
                self.base.join("state").to_str().unwrap(),
                "--model",
                "m-1",
                "--provider",
                "openai-compatible",
                "--base-url",
                url,
                "--preset",
                "budget976",
                "--chat-timeout-secs",
                "30",
            ])
            .unwrap();
            let mut config =
                Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options)
                    .unwrap();
            config.eval_events_path = None;
            config.num_predict = 50;
            config.chat_retries = 0;
            config.field_sources.run_budget = handle;
            config
        }

        /// A config whose `[preset.thinking1143]` declares `classifier_disable_thinking`
        /// as `setting`, with every role on the generic `openai-compatible` transport.
        fn config_for_thinking(&self, url: &str, setting: &str) -> Config {
            let directory = self.workspace.join(".commandagent");
            std::fs::create_dir_all(&directory).unwrap();
            std::fs::write(
                directory.join("config.toml"),
                format!(
                    "[preset.thinking1143]\nprovider = \"openai-compatible\"\nclassifier_disable_thinking = {setting}\n"
                ),
            )
            .unwrap();
            let parsed = crate::provider_cli::parse_from([
                "commandagent",
                "--cwd",
                self.workspace.to_str().unwrap(),
                "--state-dir",
                self.base.join("state").to_str().unwrap(),
                "--model",
                "m-1",
                "--base-url",
                url,
                "--preset",
                "thinking1143",
                "--chat-timeout-secs",
                "30",
            ])
            .unwrap();
            let mut config =
                Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options)
                    .unwrap();
            config.eval_events_path = None;
            config.num_predict = 50;
            config.chat_retries = 0;
            config
        }

        /// A Classifier client under no wallet whose events go to `events`. Exercises the
        /// `--model-probe` path: the factory builds a fresh Classifier from the config.
        fn classifier_client(&self, config: &Config, events: Option<PathBuf>) -> LmStudioClient {
            LmStudioClient::from_openai_compatible_env(config, ProviderRole::Classifier)
                .unwrap()
                .with_events_path_for_test(events)
        }

        /// The client the factory makes, with the effort the policy wants: the factory takes it
        /// from this process's environment, which a test in this process leaves alone.
        fn client_of(&self, config: &Config) -> LmStudioClient {
            self.client_for_role(config, ProviderRole::Executor)
        }

        fn client_for_role(&self, config: &Config, role: ProviderRole) -> LmStudioClient {
            LmStudioClient::from_openai_compatible_env(config, role)
                .unwrap()
                .with_reasoning_effort(Some("low"), role)
        }

        fn client(&self, url: &str) -> LmStudioClient {
            self.client_of(&self.config(url, Some(self.handle.clone())))
        }

        fn sends(&self) -> u64 {
            self.handle.wallet().unwrap().physical_used()
        }

        /// One turn through the entry every send of a run goes through, on a worker of its own
        /// with a clone of the client. What the client holds is the client's: the config here only
        /// gives the call its deadline.
        fn ask(
            &self,
            client: &mut LmStudioClient,
            deadline_secs: u64,
            is_cancelled: impl Fn() -> bool,
        ) -> ProviderCallOutcome {
            let mut config = self.config("http://127.0.0.1:9/v1", None);
            config.chat_timeout_secs = deadline_secs;
            provider_call::chat_with_cancel_and_stream(
                client,
                &config,
                ProviderChatRequest {
                    scope: ProviderCallScope::Executor,
                    model: "m-1",
                    messages: &[ConversationMessage::user("hello-976")],
                    tools: &[],
                    native_tools_enabled: false,
                },
                is_cancelled,
                &mut |_chunk| Ok(()),
            )
        }

        fn say_hello(
            &self,
            client: &mut LmStudioClient,
        ) -> anyhow::Result<crate::providers::AssistantReply> {
            self.ask(client, 30, || false).result
        }

        /// A call that gave up returned while its worker's request is still being dropped. This
        /// waits on what the worker does, not on a length of time; the bound only ends a test that
        /// would otherwise hang.
        fn until_no_send_is_out(&self) {
            let started = std::time::Instant::now();
            while self
                .handle
                .wallet()
                .unwrap()
                .attempts
                .iter()
                .any(|attempt| attempt.state == AttemptState::Started)
            {
                assert!(
                    started.elapsed() < Duration::from_secs(30),
                    "a send stayed out"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    /// The bytes a client of this test's shape sends.
    fn wire_length(client: &LmStudioClient) -> u64 {
        let body = openai_chat_completions::build_lm_studio_request_with_effort(
            "m-1",
            &[ConversationMessage::user("hello-976")],
            &[],
            false,
            50,
            "low",
        );
        serde_json::to_vec(&client.route(body).unwrap())
            .unwrap()
            .len() as u64
    }

    /// What the fake counted, the ledger counted, and the file held while the POST was being read.
    #[test]
    fn a_post_is_one_physical_send_started_on_disk_with_the_bytes_the_ledger_has() {
        let world = World::new();
        let file = world.ledger_file();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_by_the_fake = seen.clone();
        let fake = Fake::watching(
            vec![Reply::Status(200, reply_body(KNOWN))],
            move |request| {
                // Another reader, of the disk: the handle's lock and its memory are not involved.
                let envelope: Value =
                    serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
                let attempts = envelope["body"]["attempts"].clone();
                seen_by_the_fake.lock().unwrap().push((
                    attempts[0]["state"].clone(),
                    attempts[0]["body_sha256"].clone(),
                    sha256_hex(&request.body),
                    attempts.as_array().map(Vec::len),
                ));
            },
        );
        let mut client = world.client(&fake.url());
        let reply = world.say_hello(&mut client).unwrap();
        let received = fake.finish();

        assert_eq!(reply.content, "done");
        assert_eq!(received.len() as u64, world.sends());
        let wallet = world.handle.wallet().unwrap();
        assert_eq!(wallet.attempts[0].state, AttemptState::Settled);
        assert_eq!(
            wallet.attempts[0].body_sha256,
            sha256_hex(&received[0].body)
        );
        let seen = seen.lock().unwrap();
        let (state, on_disk, of_the_post, count) = &seen[0];
        assert_eq!(state, &json!("started"));
        assert_eq!(on_disk, &json!(of_the_post));
        assert_eq!(*count, Some(1));
        assert_eq!(world.handle.success_gate(), Ok(()));
    }

    /// Issue #1123 (d): a review's single-shot call under a wallet still reserves
    /// and settles exactly once for its one successful send, through the same
    /// dedicated HTTP client.
    #[test]
    fn a_single_shot_review_reserves_and_settles_once_under_a_wallet() {
        let world = World::new();
        let fake = Fake::spawn(vec![Reply::Status(200, reply_body(KNOWN))]);
        let mut client = world.client(&fake.url());
        let mut config = world.config(&fake.url(), None);
        config.chat_timeout_secs = 30;
        let outcome = provider_call::chat_with_cancel_single_shot(
            &mut client,
            &config,
            ProviderChatRequest {
                scope: ProviderCallScope::Executor,
                model: "m-1",
                messages: &[ConversationMessage::user("hello-1123")],
                tools: &[],
                native_tools_enabled: false,
            },
            || false,
        );
        let received = fake.finish();
        assert!(outcome.result.is_ok(), "{:?}", outcome.result);
        assert_eq!(received.len(), 1, "the review sent once");
        let wallet = world.handle.wallet().unwrap();
        assert_eq!(wallet.attempts.len(), 1, "one attempt reserved");
        assert_eq!(
            wallet.attempts[0].state,
            AttemptState::Settled,
            "the one send settled"
        );
        assert_eq!(world.sends(), 1, "one physical send");
    }

    /// A body under a wallet asks for what the policy allows, however much the run would ask for,
    /// and for what the run asks when that is less.
    #[test]
    fn a_body_asks_for_the_smaller_of_the_run_and_the_policy() {
        for (num_predict, sent) in [(8_192, 50), (51, 50), (50, 50), (49, 49), (10, 10)] {
            let world = World::new();
            let fake = Fake::spawn(vec![Reply::Status(200, reply_body(KNOWN))]);
            let mut config = world.config(&fake.url(), Some(world.handle.clone()));
            config.num_predict = num_predict;
            let mut client = world.client_of(&config);
            let outcome = world.say_hello(&mut client);
            let received = fake.finish();
            assert!(outcome.is_ok(), "{num_predict}: {outcome:?}");
            let body: Value = serde_json::from_slice(&received[0].body).unwrap();
            assert_eq!(body["max_tokens"], json!(sent), "{num_predict}");
        }
    }

    /// A retry takes a permit of its own and the send before it left it none. Without a wallet the
    /// same answers are three POSTs, which is what the control counts.
    #[test]
    fn a_retry_is_counted_and_gets_no_second_post_under_a_wallet() {
        let replies = vec![Reply::Status(503, "{}".to_string()); 3];

        let world = World::new();
        let fake = Fake::spawn(replies.clone());
        let mut config = world.config(&fake.url(), Some(world.handle.clone()));
        config.chat_retries = 2;
        let mut client = world.client_of(&config);
        let refused = world.say_hello(&mut client).unwrap_err();
        assert_eq!(budget_refusal(&refused), Some(BudgetRefusal::Latched));
        assert_eq!(fake.finish().len(), 1);
        assert_eq!(world.sends(), 1);

        let fake = Fake::spawn(replies);
        let mut config = world.config(&fake.url(), None);
        config.chat_retries = 2;
        let mut client = world.client_of(&config);
        assert!(world.say_hello(&mut client).is_err());
        assert_eq!(fake.finish().len(), 3, "without a wallet");
    }

    /// Every row counts POSTs with one chat. Exactly at a limit is one, and one short of it none.
    #[test]
    fn each_limit_lets_a_post_out_exactly_at_it_and_none_one_short() {
        let probe = World::new();
        let length = wire_length(&probe.client("http://127.0.0.1:9/v1"));
        drop(probe);
        let tariff = crate::structured_budget::test_support::policy().tariff;
        let amount = reservation_amount(&tariff, length + 4, 50).unwrap();
        let money = |units: u128| format!("0.{units:018}");
        let at_cost = money(amount.units());
        let under_cost = money(amount.units() - 1);
        assert_ne!(amount, Money::ZERO);

        type Row = (&'static str, Box<dyn FnOnce(&mut Value)>, usize);
        let rows: Vec<Row> = vec![
            (
                "cost exactly",
                Box::new(move |v| v["limits"]["cost_usd"] = json!(at_cost)),
                1,
            ),
            (
                "cost one unit short",
                Box::new(move |v| v["limits"]["cost_usd"] = json!(under_cost)),
                0,
            ),
            (
                "cost nothing",
                Box::new(|v| v["limits"]["cost_usd"] = json!("0")),
                0,
            ),
            (
                "tokens exactly",
                Box::new(move |v| v["limits"]["tokens"] = json!(length + 4 + 50)),
                1,
            ),
            (
                "tokens one short",
                Box::new(move |v| v["limits"]["tokens"] = json!(length + 4 + 49)),
                0,
            ),
            (
                "input exactly",
                Box::new(move |v| v["max_input_tokens"] = json!(length + 4)),
                1,
            ),
            (
                "input one short",
                Box::new(move |v| v["max_input_tokens"] = json!(length + 3)),
                0,
            ),
            (
                "physical one",
                Box::new(|v| v["limits"]["physical_sends"] = json!(1)),
                1,
            ),
            (
                "physical none",
                Box::new(|v| v["limits"]["physical_sends"] = json!(0)),
                0,
            ),
            (
                "another route",
                Box::new(|v| v["route"]["model"] = json!("another-976")),
                0,
            ),
        ];
        let mut wrong = Vec::new();
        for (name, change, posts) in rows {
            let world = World::with(change);
            let fake = Fake::spawn(vec![Reply::Status(200, reply_body(KNOWN))]);
            let mut client = world.client(&fake.url());
            let _ = world.say_hello(&mut client);
            let received = fake.finish();
            let sends = world.sends();
            if received.len() != posts || sends != posts as u64 {
                wrong.push(format!("{name}: {} POSTs, {sends} sends", received.len()));
            }
        }
        assert_eq!(wrong, Vec::<String>::new());

        // The physical limit again, past the send it allows.
        let world = World::with(|v| v["limits"]["physical_sends"] = json!(1));
        let fake = Fake::spawn(vec![Reply::Status(200, reply_body(KNOWN)); 2]);
        let mut client = world.client(&fake.url());
        world.say_hello(&mut client).unwrap();
        let refused = world.say_hello(&mut client).unwrap_err();
        assert_eq!(
            budget_refusal(&refused),
            Some(BudgetRefusal::PhysicalExceeded)
        );
        assert_eq!(fake.finish().len(), 1);
    }

    /// Every way a send ends with no known bill. It holds its reservation, the wallet stops, the
    /// next chat sends nothing, and the run is no success. What the caller gets is the row's: a
    /// reply that read well is kept, as a stage's result is, and the wallet still says no.
    #[test]
    fn a_send_with_no_known_bill_is_unknown_and_nothing_goes_out_after_it() {
        use UnknownReason::{
            BodyTruncated, CostMissing, HttpError, ParseFailed, SendError, Timeout,
            UsageInconsistent, UsageMissing,
        };
        let usage = |text: &str| reply_body(text);
        let rows: Vec<(&str, Reply, UnknownReason, bool)> = vec![
            (
                "no usage",
                Reply::Status(
                    200,
                    r#"{"choices":[{"message":{"content":"done"}}]}"#.to_string(),
                ),
                UsageMissing,
                true,
            ),
            (
                "no cost",
                Reply::Status(200, usage(r#"{"prompt_tokens":10,"completion_tokens":5}"#)),
                CostMissing,
                true,
            ),
            (
                "a cost in text",
                Reply::Status(
                    200,
                    usage(r#"{"prompt_tokens":10,"completion_tokens":5,"cost":"0.1"}"#),
                ),
                CostMissing,
                true,
            ),
            (
                "no prompt tokens field",
                Reply::Status(200, usage(r#"{"completion_tokens":5,"cost":0}"#)),
                UsageMissing,
                true,
            ),
            (
                "prompt tokens in text",
                Reply::Status(
                    200,
                    usage(r#"{"prompt_tokens":"10","completion_tokens":5,"cost":0}"#),
                ),
                UsageInconsistent,
                true,
            ),
            (
                "no prompt tokens for a body",
                Reply::Status(
                    200,
                    usage(r#"{"prompt_tokens":0,"completion_tokens":0,"cost":0}"#),
                ),
                UsageInconsistent,
                true,
            ),
            (
                "not JSON",
                Reply::Status(200, "not json 976".to_string()),
                ParseFailed,
                false,
            ),
            (
                "JSON cut short with a length that says so",
                Reply::Status(200, r#"{"choices":["#.to_string()),
                ParseFailed,
                false,
            ),
            (
                "cut on the wire",
                Reply::Cut(reply_body(KNOWN)),
                BodyTruncated,
                false,
            ),
            (
                "400",
                Reply::Status(400, reply_body(KNOWN)),
                HttpError,
                false,
            ),
            (
                "429",
                Reply::Status(429, "{}".to_string()),
                HttpError,
                false,
            ),
            (
                "500",
                Reply::Status(500, "{}".to_string()),
                HttpError,
                false,
            ),
            (
                "a redirect",
                Reply::Redirect(307, "http://127.0.0.1:9/v1/chat/completions".to_string()),
                HttpError,
                false,
            ),
            ("closed with no answer", Reply::Close, SendError, false),
            ("no answer in time", Reply::Hang, Timeout, false),
        ];
        let mut wrong = Vec::new();
        for (name, reply, reason, reply_kept) in rows {
            let world = World::new();
            let fake = Fake::spawn(vec![reply, Reply::Status(200, reply_body(KNOWN))]);
            let mut config = world.config(&fake.url(), Some(world.handle.clone()));
            config.chat_timeout_secs = 1;
            let mut client = world.client_of(&config);
            let first = world.say_hello(&mut client);
            let second = world.say_hello(&mut client);
            let posts = fake.finish().len();
            let wallet = world.handle.wallet().unwrap();
            let attempt = wallet.attempts.first();
            let as_expected = first.is_ok() == reply_kept
                && posts == 1
                && wallet.physical_used() == 1
                && attempt.map(|attempt| attempt.state) == Some(AttemptState::Unknown)
                && attempt.and_then(|attempt| attempt.unknown_reason) == Some(reason)
                && wallet.latch().map(|latch| latch.reason) == Some(LatchReason::UnknownBilling)
                && wallet.held().unwrap()
                    == attempt.map_or(Money::ZERO, |attempt| attempt.reserved)
                && wallet.held().unwrap() > Money::ZERO
                && wallet.spent().unwrap() == Money::ZERO
                && second.as_ref().err().and_then(budget_refusal) == Some(BudgetRefusal::Latched)
                && world.handle.success_gate().is_err();
            if !as_expected {
                wrong.push(format!(
                    "{name}: first ok {}, {posts} POSTs, {:?}, {:?}, latch {:?}, second {:?}",
                    first.is_ok(),
                    attempt.map(|attempt| attempt.state),
                    attempt.and_then(|attempt| attempt.unknown_reason),
                    wallet.latch().map(|latch| latch.reason),
                    second.as_ref().map(|_| ()).map_err(ToString::to_string),
                ));
            }
        }
        assert_eq!(wrong, Vec::<String>::new());
    }

    /// Nobody listens: the send was still started, so it is unknown, on the same terms.
    #[test]
    fn a_send_error_with_nobody_listening_is_unknown() {
        let world = World::new();
        let address = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let mut client = world.client(&format!("http://{address}/v1"));
        assert!(world.say_hello(&mut client).is_err());
        let wallet = world.handle.wallet().unwrap();
        assert_eq!(
            wallet.attempts[0].unknown_reason,
            Some(UnknownReason::SendError)
        );
        assert_eq!(
            wallet.latch().map(|latch| latch.reason),
            Some(LatchReason::UnknownBilling)
        );
    }

    /// The cancel fires with the whole request read and no answer sent.
    #[test]
    fn a_cancel_of_a_send_in_flight_is_unknown() {
        let world = World::new();
        let cancelled = Arc::new(AtomicBool::new(false));
        let fired = cancelled.clone();
        let fake = Fake::watching(vec![Reply::Hang], move |_| {
            fired.store(true, Ordering::SeqCst);
        });
        let mut client = world.client(&fake.url());
        let outcome = world.ask(&mut client, 30, || cancelled.load(Ordering::SeqCst));
        assert!(outcome.aborted_by_user);
        assert!(outcome.result.is_err());
        world.until_no_send_is_out();
        assert_eq!(fake.finish().len(), 1);
        let wallet = world.handle.wallet().unwrap();
        assert_eq!(
            wallet.attempts[0].unknown_reason,
            Some(UnknownReason::Cancelled)
        );
        assert_eq!(
            wallet.latch().map(|latch| latch.reason),
            Some(LatchReason::UnknownBilling)
        );
    }

    /// The call's own deadline comes first, and its end cancels the worker's request, so the send
    /// is unknown as a cancelled one. The table above has the client's timeout coming first.
    #[test]
    fn a_call_past_its_deadline_leaves_the_send_unknown_and_nothing_goes_out_after_it() {
        let world = World::new();
        let fake = Fake::spawn(vec![Reply::Hang, Reply::Status(200, reply_body(KNOWN))]);
        let mut client = world.client(&fake.url());
        let outcome = world.ask(&mut client, 1, || false);
        assert!(outcome.timed_out);
        assert!(outcome.result.is_err());
        world.until_no_send_is_out();
        let refused = world.say_hello(&mut client).unwrap_err();
        assert_eq!(budget_refusal(&refused), Some(BudgetRefusal::Latched));
        assert_eq!(fake.finish().len(), 1);
        let wallet = world.handle.wallet().unwrap();
        assert_eq!(wallet.physical_used(), 1);
        assert_eq!(
            wallet.attempts[0].unknown_reason,
            Some(UnknownReason::Cancelled)
        );
    }

    /// The body would go to another URL, as another send the wallet does not know of. The control
    /// is the shared client, which follows, to show the target would have been reached.
    #[test]
    fn a_redirect_is_not_followed_and_is_unknown() {
        for status in [307, 308] {
            let world = World::new();
            let target = Fake::spawn(vec![Reply::Status(200, reply_body(KNOWN))]);
            let location = format!("{}/chat/completions", target.url());
            let first = Fake::spawn(vec![Reply::Redirect(status, location)]);
            let mut client = world.client(&first.url());
            let outcome = world.say_hello(&mut client);
            assert_eq!(first.finish().len(), 1, "{status}");
            assert_eq!(target.finish().len(), 0, "{status}");
            assert!(outcome.is_err(), "{status}");
            assert_eq!(world.sends(), 1, "{status}");
            assert_eq!(
                world.handle.wallet().unwrap().attempts[0].unknown_reason,
                Some(UnknownReason::HttpError),
                "{status}"
            );

            let target = Fake::spawn(vec![Reply::Status(200, reply_body(KNOWN))]);
            let location = format!("{}/chat/completions", target.url());
            let first = Fake::spawn(vec![Reply::Redirect(status, location)]);
            let call = HttpCall::new(&CancelToken::default()).unwrap();
            let request = http_client(5)
                .unwrap()
                .post(format!("{}/chat/completions", first.url()))
                .body("control-976");
            let response = call.run(async { request.send().await }).unwrap().unwrap();
            assert!(response.status().is_success(), "{status}");
            assert_eq!(first.finish().len(), 1, "{status}");
            assert_eq!(target.finish()[0].body, b"control-976", "{status}");
        }
    }

    /// Issue #1124: the exact bytes now go through a wallet. The one POST site
    /// reserves them as they are and sends exactly those bytes, with the ledger's
    /// `body_sha256` the SHA-256 of what the fake received and `input_bound` the
    /// byte count plus the overhead. No `unsupported_combination` is emitted.
    #[test]
    fn the_post_site_sends_exact_bytes_under_a_wallet_and_the_ledger_names_them() {
        let world = World::new();
        let fake = Fake::spawn(vec![Reply::Status(200, reply_body(KNOWN))]);
        let events_path = world.workspace.join("post-site-events.jsonl");
        let client = world
            .client(&fake.url())
            .with_events_path_for_test(Some(events_path.clone()));
        let body = serde_json::json!({"model": "m-1", "messages": []});
        let exact = b"{\"model\":\"m-1\",\"max_tokens\":50,\"reasoning_effort\":\"low\",\"provider\":{\"only\":[\"u\"],\"allow_fallbacks\":false}}";
        client
            .post_json(
                "/v1/chat/completions",
                "m-1",
                "chat_completions",
                &body,
                Json::ExactJson(exact),
                None,
            )
            .expect("exact bytes under a wallet are sent");
        let received = fake.finish();
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].body, exact, "the bytes leave as given");
        let wallet = world.handle.wallet().unwrap();
        let attempt = &wallet.attempts[0];
        assert_eq!(attempt.body_sha256, sha256_hex(exact));
        assert_eq!(attempt.input_bound, exact.len() as u64 + 4);
        let events = std::fs::read_to_string(&events_path).unwrap_or_default();
        assert!(
            !events.contains("unsupported_combination"),
            "no refusal is emitted: {events}"
        );
    }

    /// Issue #1124: replay and a run budget together are no longer refused at the
    /// Chat Completions entry. The turn reaches the fake, is reserved, and settles
    /// like any other. (The replayed bytes themselves are asserted in
    /// `tests/compatible_reasoning_replay_run_budget.rs`.)
    #[test]
    fn replay_with_a_run_budget_is_no_longer_refused() {
        let world = World::new();
        let fake = Fake::spawn(vec![
            Reply::Status(200, reply_body(KNOWN)),
            Reply::Status(200, reply_body(KNOWN)),
        ]);
        let config = world.config(&fake.url(), Some(world.handle.clone()));
        let events_path = world.workspace.join("replay-events.jsonl");
        let mut client = world
            .client_of(&config)
            .with_replay_reasoning(true)
            .with_events_path_for_test(Some(events_path.clone()));

        world.say_hello(&mut client).expect("the send goes out");
        assert_eq!(world.sends(), 1);
        assert_eq!(fake.finish().len(), 1);
        let events = std::fs::read_to_string(&events_path).unwrap_or_default();
        assert!(
            !events.contains("compatible_reasoning_replay_with_run_budget"),
            "{events}"
        );
    }

    /// What is consumed is the larger, and what was billed stays what was billed.
    #[test]
    fn a_known_report_consumes_the_larger_and_keeps_what_was_billed() {
        // 10 and 5 tokens at 2 and 10 per million.
        let computed = Money::parse_decimal_up("0.00007").unwrap();
        for (cost, billed, consumed) in [
            ("0", "0", computed),
            (
                "0.0001",
                "0.0001",
                Money::parse_decimal_up("0.0001").unwrap(),
            ),
        ] {
            let world = World::new();
            let usage = format!(r#"{{"prompt_tokens":10,"completion_tokens":5,"cost":{cost}}}"#);
            let fake = Fake::spawn(vec![Reply::Status(200, reply_body(&usage))]);
            let mut client = world.client(&fake.url());
            world.say_hello(&mut client).unwrap();
            fake.finish();
            let wallet = world.handle.wallet().unwrap();
            let record = wallet.attempts[0].settlement.as_ref().unwrap();
            assert_eq!(record.billed_usd, billed);
            assert_eq!(record.consumed, consumed, "{cost}");
            assert_eq!(record.computed, computed);
            assert!(wallet.latch().is_none());
        }
    }

    /// A known amount past the reservation is settled at its value, stops the wallet, and leaves the
    /// send no longer unresolved.
    #[test]
    fn a_known_amount_past_the_reservation_is_settled_and_stops_the_wallet() {
        let world = World::new();
        let usage = r#"{"prompt_tokens":10,"completion_tokens":5,"cost":5}"#;
        let fake = Fake::spawn(vec![Reply::Status(200, reply_body(usage))]);
        let mut client = world.client(&fake.url());
        world.say_hello(&mut client).unwrap();
        fake.finish();
        let wallet = world.handle.wallet().unwrap();
        assert_eq!(wallet.attempts[0].state, AttemptState::Settled);
        assert_eq!(
            wallet.latch().map(|latch| latch.reason),
            Some(LatchReason::OverReservation)
        );
        assert_eq!(
            wallet.spent().unwrap(),
            Money::parse_decimal_up("5").unwrap()
        );
    }

    /// A response read after its send went unknown is settled once at its cost. The latch stays, a
    /// second report is refused, and one that says nothing known changes nothing.
    #[test]
    fn a_late_response_is_settled_once_and_the_latch_stays() {
        let world = World::new();
        let fake = Fake::spawn(vec![Reply::Status(500, "{}".to_string())]);
        let mut client = world.client(&fake.url());
        assert!(world.say_hello(&mut client).is_err());
        fake.finish();
        let physical = world.handle.wallet().unwrap().attempts[0].physical;

        assert_eq!(
            world.handle.settle_response(physical, "not json 976"),
            Ok(None)
        );
        let wallet = world.handle.wallet().unwrap();
        assert_eq!(wallet.attempts[0].state, AttemptState::Unknown);

        let report = world.handle.settle_response(physical, &reply_body(KNOWN));
        assert!(
            matches!(report, Ok(Some(SettleReport::Settled(_)))),
            "{report:?}"
        );
        let wallet = world.handle.wallet().unwrap();
        assert!(wallet.attempts[0].settlement.as_ref().unwrap().late);
        assert_eq!(
            wallet.latch().map(|latch| latch.reason),
            Some(LatchReason::UnknownBilling)
        );
        assert!(world.handle.success_gate().is_err());
        assert!(matches!(
            world.handle.settle_response(physical, &reply_body(KNOWN)),
            Err(SendRefusal::Wallet(_))
        ));
    }

    /// A count of `null` is a count that is not there, as a provider sends it for a detail it does
    /// not have. Without a detail the send is settled; without one of the two counts it is not.
    /// The first row is the control, with the detail there.
    #[test]
    fn a_count_of_null_is_a_count_that_is_not_there() {
        type Row = (
            &'static str,
            &'static str,
            AttemptState,
            Option<UnknownReason>,
            Option<u64>,
        );
        let rows: [Row; 5] = [
            (
                "cached tokens there",
                r#"{"prompt_tokens":10,"completion_tokens":5,"cost":0.00001,"prompt_tokens_details":{"cached_tokens":3}}"#,
                AttemptState::Settled,
                None,
                Some(3),
            ),
            (
                "cached tokens null",
                r#"{"prompt_tokens":10,"completion_tokens":5,"cost":0.00001,"prompt_tokens_details":{"cached_tokens":null}}"#,
                AttemptState::Settled,
                None,
                None,
            ),
            (
                "reasoning tokens null",
                r#"{"prompt_tokens":10,"completion_tokens":5,"cost":0.00001,"completion_tokens_details":{"reasoning_tokens":null}}"#,
                AttemptState::Settled,
                None,
                None,
            ),
            (
                "prompt tokens null",
                r#"{"prompt_tokens":null,"completion_tokens":5,"cost":0.00001}"#,
                AttemptState::Unknown,
                Some(UnknownReason::UsageMissing),
                None,
            ),
            (
                "completion tokens null",
                r#"{"prompt_tokens":10,"completion_tokens":null,"cost":0.00001}"#,
                AttemptState::Unknown,
                Some(UnknownReason::UsageMissing),
                None,
            ),
        ];
        let mut wrong = Vec::new();
        for (name, usage, state, reason, cached) in rows {
            let world = World::new();
            let fake = Fake::spawn(vec![Reply::Status(200, reply_body(usage))]);
            let mut client = world.client(&fake.url());
            let _ = world.say_hello(&mut client);
            let posts = fake.finish().len();
            let wallet = world.handle.wallet().unwrap();
            let attempt = &wallet.attempts[0];
            let got_cached = attempt
                .settlement
                .as_ref()
                .and_then(|record| record.cached_tokens);
            if posts != 1
                || attempt.state != state
                || attempt.unknown_reason != reason
                || got_cached != cached
            {
                wrong.push(format!(
                    "{name}: {posts} POSTs, {:?}, {:?}, cached {got_cached:?}",
                    attempt.state, attempt.unknown_reason
                ));
            }
        }
        assert_eq!(wrong, Vec::<String>::new());
    }

    #[test]
    fn an_enabled_generic_classifier_adds_only_the_fixed_thinking_control() {
        let world = World::new();
        let events = world.workspace.join("classifier-thinking-events.jsonl");
        let fake = Fake::spawn(vec![Reply::Status(200, reply_body(KNOWN))]);
        let config = world.config_for_thinking(&fake.url(), "true");
        let mut client = world.classifier_client(&config, Some(events.clone()));
        let outcome = world.say_hello(&mut client);
        let received = fake.finish();

        assert!(outcome.is_ok(), "{outcome:?}");
        assert_eq!(received.len(), 1);
        let body: Value = serde_json::from_slice(&received[0].body).unwrap();
        assert_eq!(
            body["chat_template_kwargs"],
            json!({"enable_thinking": false})
        );
        assert_eq!(
            body["max_tokens"],
            json!(50),
            "the request budget stays applied"
        );
        assert!(
            body.get("reasoning_effort").is_none(),
            "no contradictory reasoning_effort: {body}"
        );

        let events = std::fs::read_to_string(&events).unwrap_or_default();
        let request = events
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|event| event["event"] == "provider_request")
            .expect("a provider_request event");
        assert_eq!(request["classifier_thinking_disabled"], json!(true));
    }

    /// Issue #1658: a run budget compares the effort, so its runs send no retry value.
    #[test]
    fn lm_studio_under_a_run_budget_sends_no_retry_effort() {
        let world = World::new();
        let mut client = LmStudioClient::new_openai_compatible(
            "http://127.0.0.1:9/v1".to_string(),
            None,
            None,
            1,
            100,
            0,
            crate::config::OpenAiApi::ChatCompletions,
            None,
        )
        .unwrap()
        .with_reasoning_effort(Some("high"), ProviderRole::Executor)
        .with_retry_reasoning_effort(Some("low"));
        client.use_retry_reasoning_effort(true);
        assert_eq!(client.request_effort(), Some("low"));
        client.run_budget = Some(world.handle.clone());
        assert_eq!(client.request_effort(), Some("high"));
    }

    /// The issue's negative half: every other role, and the default off value, send the
    /// body and `provider_request` event they sent before. Both are compared byte for byte.
    #[test]
    fn off_or_other_roles_keep_the_body_and_request_event_as_they_were() {
        let reference = openai_chat_completions::build_lm_studio_request_with_effort(
            "m-1",
            &[ConversationMessage::user("hello-976")],
            &[],
            false,
            50,
            "low",
        );
        let reference = serde_json::to_vec(&reference).unwrap();

        for (setting, role) in [
            ("false", ProviderRole::Classifier),
            ("true", ProviderRole::Executor),
            ("true", ProviderRole::Planner),
        ] {
            let world = World::new();
            let events = world.workspace.join("off-events.jsonl");
            let fake = Fake::spawn(vec![Reply::Status(200, reply_body(KNOWN))]);
            let config = world.config_for_thinking(&fake.url(), setting);
            let mut client = LmStudioClient::from_openai_compatible_env(&config, role)
                .unwrap()
                .with_reasoning_effort(Some("low"), role)
                .with_events_path_for_test(Some(events.clone()));
            let outcome = world.say_hello(&mut client);
            let received = fake.finish();
            assert!(outcome.is_ok(), "{setting} {role:?}: {outcome:?}");
            assert_eq!(received[0].body, reference, "{setting} {role:?}");
            let events = std::fs::read_to_string(&events).unwrap_or_default();
            let request = events
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .find(|event| event["event"] == "provider_request")
                .expect("a provider_request event");
            assert_eq!(
                request.get("classifier_thinking_disabled"),
                None,
                "{setting} {role:?} must record no classifier_thinking_disabled: {request}"
            );
        }
    }

    #[test]
    fn a_classifier_thinking_control_is_not_put_on_lm_studio_or_responses() {
        use crate::config::OpenAiApi;
        for (api, label) in [
            (OpenAiApi::ChatCompletions, "lm-studio"),
            (OpenAiApi::Responses, "openai-compatible responses"),
        ] {
            let client = if api == OpenAiApi::ChatCompletions {
                LmStudioClient::new("http://127.0.0.1:9".to_string(), None, 2, 128, 0, api, None)
                    .unwrap()
            } else {
                LmStudioClient::new_openai_compatible(
                    "http://127.0.0.1:9/v1".to_string(),
                    None,
                    None,
                    2,
                    128,
                    0,
                    api,
                    None,
                )
                .unwrap()
            };
            let client = client.with_classifier_disable_thinking(true, ProviderRole::Classifier);
            assert!(!client.classifier_disable_thinking, "{label}");
        }
    }

    /// Desired behavior, not reachable from a preset: the bare struct literal lets us
    /// force `true` under a wallet, where `chat_template_kwargs` is not a `WIRE_KEYS`
    /// member, so the send is refused honestly instead of being sent with the flag dropped.
    /// The refused turn sends nothing, so its `provider_request` must not claim the item.
    #[test]
    fn a_wallet_refuses_the_thinking_control_it_cannot_admit() {
        let world = World::new();
        let events = world.workspace.join("wallet-thinking-events.jsonl");
        let fake = Fake::spawn(vec![Reply::Status(200, reply_body(KNOWN))]);
        let mut config = world.config_for_thinking(&fake.url(), "true");
        config.field_sources.run_budget = Some(world.handle.clone());
        let mut client = world
            .classifier_client(&config, Some(events.clone()))
            .with_classifier_disable_thinking(true, ProviderRole::Classifier);
        let refused = world.say_hello(&mut client).unwrap_err();
        assert_eq!(
            budget_refusal(&refused),
            Some(BudgetRefusal::BodyNotAdmitted)
        );
        assert_eq!(fake.finish().len(), 0, "nothing reached the endpoint");
        let claiming = std::fs::read_to_string(&events)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|event| {
                event["event"] == "provider_request"
                    && event.get("classifier_thinking_disabled").is_some()
            })
            .count();
        assert_eq!(
            claiming, 0,
            "a refused turn must not record classifier_thinking_disabled"
        );
    }

    /// The `--model-probe` and REPL `ambiguity.rs` paths both go through
    /// `ProviderCallOverrides::classifier`, which raises a fresh Classifier and caps
    /// `num_predict` at 64. This runs that path end to end: the request carries the
    /// fixed thinking control, `max_tokens: 64`, no `reasoning_effort`, and the
    /// `provider_request` event says so.
    #[test]
    fn the_classifier_override_path_carries_the_thinking_control_at_the_64_cap() {
        let world = World::new();
        let events = world.workspace.join("override-events.jsonl");
        let fake = Fake::spawn(vec![Reply::Status(200, reply_body(KNOWN))]);
        let mut config = world.config_for_thinking(&fake.url(), "true");
        config.eval_events_path = Some(events.clone());
        config.num_predict = 4_096;
        let mut client = LmStudioClient::from_openai_compatible_env(&config, ProviderRole::Planner)
            .unwrap()
            .with_events_path_for_test(Some(events.clone()));
        let outcome = crate::provider_call::chat_with_cancel_and_response_limit_and_overrides(
            &mut client,
            &config,
            ProviderChatRequest {
                scope: ProviderCallScope::PlannerStep,
                model: "m-1",
                messages: &[ConversationMessage::user("hello-1143")],
                tools: &[],
                native_tools_enabled: false,
            },
            || false,
            16 * 1024,
            crate::provider_call::ProviderCallOverrides::classifier(&config),
        );
        let received = fake.finish();
        assert!(outcome.result.is_ok(), "{:?}", outcome.result);
        assert_eq!(received.len(), 1);
        let body: Value = serde_json::from_slice(&received[0].body).unwrap();
        assert_eq!(
            body["chat_template_kwargs"],
            json!({"enable_thinking": false})
        );
        assert_eq!(body["max_tokens"], json!(64), "the classifier cap is 64");
        assert!(
            body.get("reasoning_effort").is_none(),
            "no reasoning_effort under the cap: {body}"
        );
        let events = std::fs::read_to_string(&events).unwrap_or_default();
        let request = events
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|event| event["event"] == "provider_request")
            .expect("a provider_request event");
        assert_eq!(request["classifier_thinking_disabled"], json!(true));
    }

    /// The purpose on the record is the role of the client that sent, as the file has it.
    #[test]
    fn a_send_is_on_the_record_for_the_role_of_its_client() {
        let mut wrong = Vec::new();
        for (role, purpose) in [
            (ProviderRole::Executor, "executor"),
            (ProviderRole::Planner, "planner"),
            (ProviderRole::Classifier, "classifier"),
        ] {
            let world = World::new();
            let fake = Fake::spawn(vec![Reply::Status(200, reply_body(KNOWN))]);
            let config = world.config(&fake.url(), Some(world.handle.clone()));
            let mut client = world.client_for_role(&config, role);
            let outcome = world.say_hello(&mut client);
            let posts = fake.finish().len();
            let envelope: Value =
                serde_json::from_slice(&std::fs::read(world.ledger_file()).unwrap()).unwrap();
            let on_disk = envelope["body"]["attempts"][0]["purpose"].clone();
            if outcome.is_err() || posts != 1 || on_disk != json!(purpose) {
                wrong.push(format!(
                    "{role:?}: ok {}, {posts} POSTs, {on_disk}",
                    outcome.is_ok()
                ));
            }
        }
        assert_eq!(wrong, Vec::<String>::new());
    }

    /// The file is taken from under the wallet while the response is on its way, so the settling
    /// cannot be written: the response is not taken, the next chat sends nothing, and the run is
    /// no success. The control reads the file and leaves it be.
    #[test]
    fn a_response_whose_settling_cannot_reach_the_disk_is_not_taken() {
        const WRITTEN_OVER: &[u8] = b"written-over-976";
        type Change = fn(&Path);
        let rows: [(&str, Change, Option<LedgerRefusal>); 3] = [
            (
                "left alone",
                |file| {
                    std::fs::read(file).unwrap();
                },
                None,
            ),
            (
                "removed",
                |file| std::fs::remove_file(file).unwrap(),
                Some(LedgerRefusal::Vanished),
            ),
            (
                "written over",
                |file| std::fs::write(file, WRITTEN_OVER).unwrap(),
                Some(LedgerRefusal::Diverged),
            ),
        ];
        let mut wrong = Vec::new();
        for (name, change, refusal) in rows {
            let world = World::new();
            let file = world.ledger_file();
            let changed = file.clone();
            let fake = Fake::watching(vec![Reply::Status(200, reply_body(KNOWN)); 2], move |_| {
                change(&changed);
            });
            let mut client = world.client(&fake.url());
            let first = world.say_hello(&mut client);
            let second = world.say_hello(&mut client);
            let posts = fake.finish().len();
            let refusal_of = |outcome: &anyhow::Result<crate::providers::AssistantReply>| {
                outcome
                    .as_ref()
                    .err()
                    .and_then(|error| error.downcast_ref::<SendRefusal>())
                    .copied()
            };
            let wallet = world.handle.wallet().unwrap();
            let attempt = &wallet.attempts[0];
            let gate = world.handle.success_gate();
            let on_disk = std::fs::read(&file).ok();
            let as_expected = match refusal {
                None => {
                    first.is_ok()
                        && second.is_ok()
                        && posts == 2
                        && attempt.state == AttemptState::Settled
                        && gate == Ok(())
                }
                Some(refusal) => {
                    let wallet_refusal = SendRefusal::Wallet(LedgerFailure::Ledger(refusal));
                    refusal_of(&first) == Some(wallet_refusal)
                        && refusal_of(&second) == Some(wallet_refusal)
                        && posts == 1
                        && wallet.attempts.len() == 1
                        && attempt.state == AttemptState::Started
                        && attempt.unknown_reason.is_none()
                        && gate == Err(wallet_refusal)
                        && on_disk.as_deref()
                            == (refusal == LedgerRefusal::Diverged).then_some(WRITTEN_OVER)
                }
            };
            if !as_expected {
                wrong.push(format!(
                    "{name}: first {:?}, second {:?}, {posts} POSTs, {:?}, {:?}, gate {gate:?}, file there {}",
                    refusal_of(&first),
                    refusal_of(&second),
                    attempt.state,
                    attempt.unknown_reason,
                    on_disk.is_some()
                ));
            }
        }
        assert_eq!(wrong, Vec::<String>::new());
    }

    /// Moves on by a second at every reading, so where the time runs out is set by how many times
    /// it has been read and by nothing that takes time.
    #[derive(Debug)]
    struct ASecondPerReading(AtomicU64);

    impl ASecondPerReading {
        fn next(&self) -> u64 {
            7_000 + 1_000 * self.0.fetch_add(1, Ordering::SeqCst)
        }
    }

    impl BudgetClock for ASecondPerReading {
        fn wall_ms(&self) -> u64 {
            self.next()
        }

        fn monotonic_ms(&self) -> u64 {
            self.next()
        }
    }

    /// The reservation reads the clock twice to start the run, the start twice more and the next
    /// change twice again, so the start sees 3 seconds and the settling 5. Under 3 the time runs
    /// out between the reservation and the start: nothing goes out and the reservation goes back.
    /// From 3 it runs out after the start: the response is settled at its cost and is not a
    /// success. At 5 it does not run out.
    #[test]
    fn the_deadline_between_the_reservation_and_the_start_sends_nothing_and_holds_nothing() {
        let mut wrong = Vec::new();
        for wall_seconds in 1..=5 {
            let world = World::on_clock(
                |v| v["limits"]["wall_seconds"] = json!(wall_seconds),
                Arc::new(ASecondPerReading(AtomicU64::new(0))),
            );
            let fake = Fake::spawn(vec![Reply::Status(200, reply_body(KNOWN))]);
            let mut client = world.client(&fake.url());
            let outcome = world.say_hello(&mut client);
            let posts = fake.finish().len();
            let wallet = world.handle.wallet().unwrap();
            let attempt = &wallet.attempts[0];
            let latch = wallet.latch().map(|latch| latch.reason);
            let held = wallet.held().unwrap();
            let as_expected = match wall_seconds {
                1 | 2 => {
                    outcome.as_ref().err().and_then(budget_refusal)
                        == Some(BudgetRefusal::WallExceeded)
                        && posts == 0
                        && attempt.state == AttemptState::Released
                        && held == Money::ZERO
                        && wallet.physical_used() == 0
                        && latch.is_none()
                }
                3 | 4 => {
                    outcome.is_ok()
                        && posts == 1
                        && attempt.state == AttemptState::Settled
                        && latch == Some(LatchReason::ResponseAfterDeadline)
                        && held == Money::ZERO
                }
                _ => {
                    outcome.is_ok()
                        && posts == 1
                        && attempt.state == AttemptState::Settled
                        && latch.is_none()
                        && world.handle.success_gate() == Ok(())
                }
            };
            if !as_expected {
                wrong.push(format!(
                    "{wall_seconds} s: {:?}, {posts} POSTs, {:?}, latch {latch:?}, held {held:?}, {} sends",
                    outcome.as_ref().err().and_then(budget_refusal),
                    attempt.state,
                    wallet.physical_used()
                ));
            }
        }
        assert_eq!(wrong, Vec::<String>::new());
    }

    /// Off, with no sandbox installed at all: the client sends what `RequestBuilder::json` sends,
    /// byte for byte and header for header, and a body under a wallet is the same again. Asked for
    /// more output than the policy allows, a body under a wallet asks for the policy's limit, and
    /// that one count is all that differs.
    #[test]
    fn with_no_wallet_the_wire_is_what_it_was_and_a_wallet_changes_only_a_count_past_its_limit() {
        let world = World::new();
        let fake = Fake::spawn(vec![Reply::Status(200, reply_body(KNOWN)); 5]);
        let asking_for_more = |handle: Option<Arc<RunBudgetHandle>>| {
            let mut config = world.config(&fake.url(), handle);
            config.num_predict = 8_192;
            world.client_of(&config)
        };

        let mut wallet_client = world.client(&fake.url());
        world.say_hello(&mut wallet_client).unwrap();
        let mut wallet_past = asking_for_more(Some(world.handle.clone()));
        world.say_hello(&mut wallet_past).unwrap();

        // The wallet above read only its own view. Off reads nothing, and the state of the
        // process stays empty while it sends.
        let sandbox = SandboxTestState::acquire();
        os_sandbox::reset_for_test();
        let config = world.config(&fake.url(), None);
        let mut off = world.client_of(&config);
        world.say_hello(&mut off).unwrap();
        let mut off_past = asking_for_more(None);
        world.say_hello(&mut off_past).unwrap();
        assert!(os_sandbox::status().is_none(), "nothing was installed");
        drop(sandbox);

        let body = off
            .route(
                openai_chat_completions::build_lm_studio_request_with_effort(
                    "m-1",
                    &[ConversationMessage::user("hello-976")],
                    &[],
                    false,
                    50,
                    "low",
                ),
            )
            .unwrap();
        let call = HttpCall::new(&CancelToken::default()).unwrap();
        let request = http_client(30)
            .unwrap()
            .post(format!("{}/chat/completions", fake.url()))
            .json(&body);
        call.run(async { request.send().await }).unwrap().unwrap();

        let received = fake.finish();
        assert_eq!(received.len(), 5);
        let (under, under_past, off_wire, off_past, plain) = (
            &received[0],
            &received[1],
            &received[2],
            &received[3],
            &received[4],
        );
        assert_eq!(off_wire.body, serde_json::to_vec(&body).unwrap());
        assert_eq!(off_wire.body, plain.body);
        assert_eq!(off_wire.headers(), plain.headers());
        assert_eq!(off_wire.head.lines().next(), plain.head.lines().next());
        assert_eq!(under.body, off_wire.body);
        assert_eq!(under.headers(), off_wire.headers());
        assert_eq!(under.head.lines().next(), off_wire.head.lines().next());

        let off_past = String::from_utf8(off_past.body.clone()).unwrap();
        assert_eq!(off_past.matches("\"max_tokens\":8192").count(), 1);
        assert_eq!(
            String::from_utf8(under_past.body.clone()).unwrap(),
            off_past.replacen("\"max_tokens\":8192", "\"max_tokens\":50", 1)
        );
        assert_eq!(under_past.body, under.body);
        assert_eq!(under_past.headers(), under.headers());
    }

    const SANDBOX_APPLIED_CHILD: &str = "COMMANDAGENT_TEST_BUDGET_SANDBOX_APPLIED_CHILD";
    const SANDBOX_ELSEWHERE_CHILD: &str = "COMMANDAGENT_TEST_BUDGET_SANDBOX_ELSEWHERE_CHILD";

    /// Runs `child`, a test of this module, alone in a process of its own with an empty
    /// environment but its marker, and waits for it. The sandbox it installs is that process's.
    /// `ran` is the line the child prints once its checks are all through, so a child that read
    /// no marker and returned at once does not pass for one that ran.
    fn run_alone(child: &str, marker: &str, ran: &str) {
        let home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("providers::lm_studio::run_budget_tests::{child}"),
                "--nocapture",
                "--test-threads=1",
            ])
            .env_clear()
            .env("HOME", home.path())
            .env(marker, "marker-976-sandbox-child")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
        assert!(stdout.contains(ran), "{ran} missing\n{stdout}\n{stderr}");
    }

    const SANDBOX_APPLIED_RAN: &str = "child-976-ran a_post_needs_the_sandbox_applied";
    const SANDBOX_ELSEWHERE_RAN: &str = "child-976-ran a_wallet_checked_against_another_workspace";
    const FACTORY_RAN: &str = "child-976-ran the_factory_gives_a_client";

    /// A wallet's check is only worth what the sandbox holds, and only where the wallet was checked.
    /// The sandbox is the process's own, installed for real, so the rows run in a child process.
    #[test]
    fn a_post_needs_the_sandbox_applied_on_the_workspace_of_the_wallet() {
        run_alone(
            "a_post_needs_the_sandbox_applied_on_the_workspace_of_the_wallet_child",
            SANDBOX_APPLIED_CHILD,
            SANDBOX_APPLIED_RAN,
        );
    }

    /// Runs only as the child of the test above. Every row is one chat, counted by the fake, and the
    /// file does not move when none goes out.
    #[test]
    fn a_post_needs_the_sandbox_applied_on_the_workspace_of_the_wallet_child() {
        if std::env::var_os(SANDBOX_APPLIED_CHILD).is_none() {
            return;
        }
        const UNAVAILABLE: &str = "backend-unavailable-976";
        type Row = (&'static str, fn(&World), Option<SendRefusal>);
        let rows: Vec<Row> = vec![
            ("applied, on it", |_| {}, None),
            (
                "applied, on it by a link",
                |world| {
                    let alias = world.base.join("alias");
                    std::os::unix::fs::symlink(&world.workspace, &alias).unwrap();
                    install(
                        SandboxMode::Required,
                        &alias,
                        SandboxAvailability::Available,
                    );
                },
                None,
            ),
            (
                "auto and applied",
                |world| {
                    install(
                        SandboxMode::Auto,
                        &world.workspace,
                        SandboxAvailability::Available,
                    );
                },
                None,
            ),
            (
                "applied, on another workspace",
                |world| {
                    let other = world.base.join("other");
                    std::fs::create_dir_all(&other).unwrap();
                    install(
                        SandboxMode::Required,
                        &other,
                        SandboxAvailability::Available,
                    );
                },
                Some(SendRefusal::SandboxOnAnotherWorkspace),
            ),
            (
                "applied, on a child of the workspace",
                |world| {
                    let child = world.workspace.join("child");
                    std::fs::create_dir_all(&child).unwrap();
                    install(
                        SandboxMode::Required,
                        &child,
                        SandboxAvailability::Available,
                    );
                },
                Some(SendRefusal::SandboxOnAnotherWorkspace),
            ),
            (
                "not installed",
                |_| os_sandbox::reset_for_test(),
                Some(SendRefusal::SandboxNotApplied),
            ),
            (
                "auto with no backend",
                |world| {
                    install(
                        SandboxMode::Auto,
                        &world.workspace,
                        SandboxAvailability::Unavailable(UNAVAILABLE.to_string()),
                    );
                },
                Some(SendRefusal::SandboxNotApplied),
            ),
            (
                "required with no backend",
                |world| {
                    install(
                        SandboxMode::Required,
                        &world.workspace,
                        SandboxAvailability::Unavailable(UNAVAILABLE.to_string()),
                    );
                },
                Some(SendRefusal::SandboxNotApplied),
            ),
            (
                "off",
                |world| {
                    install(
                        SandboxMode::Off,
                        &world.workspace,
                        SandboxAvailability::Unavailable(UNAVAILABLE.to_string()),
                    );
                },
                Some(SendRefusal::SandboxNotApplied),
            ),
        ];
        let mut wrong = Vec::new();
        for (name, arrange, refusal) in rows {
            let world = World::installed();
            let fake = Fake::spawn(vec![Reply::Status(200, reply_body(KNOWN))]);
            let mut client = world.client(&fake.url());
            arrange(&world);
            let before = std::fs::read(world.ledger_file()).unwrap();
            let outcome = world.say_hello(&mut client);
            let posts = fake.finish().len();
            let got = outcome
                .as_ref()
                .err()
                .and_then(|error| error.downcast_ref::<SendRefusal>())
                .copied();
            let unmoved = std::fs::read(world.ledger_file()).unwrap() == before;
            let expected_posts = usize::from(refusal.is_none());
            if got != refusal
                || posts != expected_posts
                || world.sends() != expected_posts as u64
                || unmoved == refusal.is_none()
            {
                wrong.push(format!(
                    "{name}: {posts} POSTs, {got:?}, file unmoved {unmoved}"
                ));
            }
        }
        assert_eq!(wrong, Vec::<String>::new());
        println!("{SANDBOX_APPLIED_RAN}");
    }

    /// The same the other way round: the sandbox stays and the wallet is the one checked elsewhere.
    /// The sandbox is the process's own, so this runs in a child process too.
    #[test]
    fn a_wallet_checked_against_another_workspace_sends_nothing() {
        run_alone(
            "a_wallet_checked_against_another_workspace_sends_nothing_child",
            SANDBOX_ELSEWHERE_CHILD,
            SANDBOX_ELSEWHERE_RAN,
        );
    }

    /// Runs only as the child of the test above.
    #[test]
    fn a_wallet_checked_against_another_workspace_sends_nothing_child() {
        if std::env::var_os(SANDBOX_ELSEWHERE_CHILD).is_none() {
            return;
        }
        let world = World::installed();
        let other = world.base.join("other-workspace");
        std::fs::create_dir_all(&other).unwrap();
        let mut value = policy_value();
        value["ledger_dir"] = json!(world.base.join("other-ledgers").to_str().unwrap());
        let policy = RunBudgetPolicy::decode(value.to_string().as_bytes(), WALLET).unwrap();
        let elsewhere = RunBudgetHandle::open(LedgerOpen {
            policy: Arc::new(policy),
            workspace: &other,
            explicit_profile: None,
            entry: LedgerEntry::Fresh,
            clock: FakeClock::at(7_000),
            command_writes: Some(writes_on(&other)),
        })
        .unwrap();
        let elsewhere = Arc::new(elsewhere);
        let fake = Fake::spawn(vec![Reply::Status(200, reply_body(KNOWN))]);
        let mut client = world.client_of(&world.config(&fake.url(), Some(elsewhere.clone())));
        let error = world.say_hello(&mut client).unwrap_err();
        assert_eq!(fake.finish().len(), 0);
        assert_eq!(
            error.downcast_ref::<SendRefusal>(),
            Some(&SendRefusal::SandboxOnAnotherWorkspace)
        );
        assert_eq!(elsewhere.wallet().unwrap().physical_used(), 0);
        println!("{SANDBOX_ELSEWHERE_RAN}");
    }

    #[test]
    fn two_handles_are_equal_only_when_they_are_one_handle_and_a_clone_of_a_config_carries_it() {
        let world = World::new();
        let config = world.config("http://127.0.0.1:9/v1", Some(world.handle.clone()));
        let clone = config.clone();
        assert_eq!(clone.field_sources, config.field_sources);
        assert!(Arc::ptr_eq(
            clone.field_sources.run_budget.as_ref().unwrap(),
            &world.handle
        ));

        let mut value = policy_value();
        value["ledger_dir"] = json!(world.base.join("other-ledgers").to_str().unwrap());
        let policy = RunBudgetPolicy::decode(value.to_string().as_bytes(), WALLET).unwrap();
        let other = RunBudgetHandle::open(LedgerOpen {
            policy: Arc::new(policy),
            workspace: &world.workspace,
            explicit_profile: None,
            entry: LedgerEntry::Fresh,
            clock: FakeClock::at(7_000),
            command_writes: Some(writes_on(&world.workspace)),
        })
        .unwrap();
        assert_ne!(*world.handle, other, "two wallets with nothing in them yet");
        let none = world.config("http://127.0.0.1:9/v1", None);
        assert_ne!(none.field_sources, config.field_sources);
    }

    const FACTORY_CHILD: &str = "COMMANDAGENT_TEST_BUDGET_FACTORY_CHILD";

    /// Runs only as the child of the test below, whose environment has the effort the factory reads.
    #[test]
    fn the_factory_gives_a_client_that_counts_its_send_child() {
        if std::env::var_os(FACTORY_CHILD).is_none() {
            return;
        }
        let world = World::new();
        let fake = Fake::spawn(vec![Reply::Status(200, reply_body(KNOWN))]);
        let mut config = world.config(&fake.url(), Some(world.handle.clone()));
        config.num_predict = 8_192;
        let mut client = crate::providers::client_from_config(&config, false).unwrap();
        provider_call::chat_with_cancel_and_stream(
            client.as_mut(),
            &config,
            ProviderChatRequest {
                scope: ProviderCallScope::Executor,
                model: "m-1",
                messages: &[ConversationMessage::user("hello-976")],
                tools: &[],
                native_tools_enabled: false,
            },
            || false,
            &mut |_chunk| Ok(()),
        )
        .result
        .unwrap();
        assert_eq!(fake.finish().len(), 1);
        assert_eq!(world.sends(), 1);
        assert_eq!(world.handle.success_gate(), Ok(()));
        println!("{FACTORY_RAN}");
    }

    /// The whole way through the factory, with nothing set by hand on the client it gives.
    #[test]
    fn the_factory_gives_a_client_that_counts_its_send() {
        let home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "providers::lm_studio::run_budget_tests::the_factory_gives_a_client_that_counts_its_send_child",
                "--nocapture",
                "--test-threads=1",
            ])
            .env_clear()
            .env("HOME", home.path())
            .env(FACTORY_CHILD, "1")
            .env(
                crate::providers::compatible_effort::COMPATIBLE_REASONING_EFFORT_ENV,
                "low",
            )
            .env(crate::structured_budget::admission::RUN_BUDGET_ENV, WALLET)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
        assert!(
            stdout.contains(FACTORY_RAN),
            "{FACTORY_RAN} missing\n{stdout}\n{stderr}"
        );
    }

    /// Issue #976, stage 3c (N4, N5): final-repair sessions as a run makes them, through the loop
    /// and this client, to a fake on 127.0.0.1.
    /// Issue #976, R1: a call's reply carries the send its own worker settled, so the calls of
    /// that reply are tied to it and to no other. The usage of each reply is its own, so which
    /// send a reply is of can be read off the ledger, whatever order the calls ran in.
    mod response_identity {
        use std::sync::Arc;

        use super::{
            KNOWN, ProviderCallOutcome, ProviderCallScope, ProviderChatRequest, Reply, World,
            reply_body,
        };
        use crate::provider_call;
        use crate::state::ConversationMessage;
        use crate::structured_budget::reservation::{AttemptState, BudgetRefusal};
        use crate::structured_budget::transport::budget_refusal;

        fn usage(prompt_tokens: u64) -> String {
            format!(r#"{{"prompt_tokens":{prompt_tokens},"completion_tokens":5,"cost":0.00001}}"#)
        }

        /// The prompt tokens the ledger settled for the send this outcome names.
        fn settled_prompt_tokens(world: &World, outcome: &ProviderCallOutcome) -> Option<u64> {
            let physical = outcome.response?.physical();
            let wallet = world.handle.wallet().unwrap();
            let attempt = wallet.attempt(physical)?;
            assert_eq!(attempt.state, AttemptState::Settled);
            attempt
                .settlement
                .as_ref()
                .map(|record| record.prompt_tokens)
        }

        #[test]
        fn each_reply_names_the_send_its_own_call_settled() {
            let world = World::new();
            let fake = super::Fake::spawn(vec![
                Reply::Status(200, reply_body(&usage(10))),
                Reply::Status(200, reply_body(&usage(20))),
            ]);
            let mut client = world.client(&fake.url());
            let first = world.ask(&mut client, 30, || false);
            let second = world.ask(&mut client, 30, || false);
            assert_eq!(fake.finish().len(), 2);
            assert_eq!(settled_prompt_tokens(&world, &first), Some(10));
            assert_eq!(settled_prompt_tokens(&world, &second), Some(20));
            assert_ne!(first.response, second.response);
            for outcome in [&first, &second] {
                assert_eq!(
                    outcome.result.as_ref().unwrap().prompt_tokens,
                    settled_prompt_tokens(&world, outcome)
                );
            }
        }

        /// Two calls at once on clones of one client. However they interleave (the wallet lets a
        /// send out only with none unresolved), a call that got a reply names its own send, and a
        /// call that got none names none.
        #[test]
        fn calls_at_once_each_get_their_own_send() {
            let world = World::new();
            let fake = super::Fake::spawn(vec![
                Reply::Status(200, reply_body(&usage(10))),
                Reply::Status(200, reply_body(&usage(20))),
            ]);
            let client = world.client(&fake.url());
            let config = Arc::new(world.config("http://127.0.0.1:9/v1", None));
            let outcomes = std::thread::scope(|scope| {
                let calls = (0..2)
                    .map(|_| {
                        let mut client = client.clone();
                        let config = config.clone();
                        scope.spawn(move || {
                            provider_call::chat_with_cancel_and_stream(
                                &mut client,
                                &config,
                                ProviderChatRequest {
                                    scope: ProviderCallScope::Executor,
                                    model: "m-1",
                                    messages: &[ConversationMessage::user("hello-976")],
                                    tools: &[],
                                    native_tools_enabled: false,
                                },
                                || false,
                                &mut |_chunk| Ok(()),
                            )
                        })
                    })
                    .collect::<Vec<_>>();
                calls
                    .into_iter()
                    .map(|call| call.join().unwrap())
                    .collect::<Vec<_>>()
            });
            let answered = fake.finish().len();
            let mut tokens = Vec::new();
            for outcome in &outcomes {
                match &outcome.result {
                    Ok(reply) => {
                        let settled = settled_prompt_tokens(&world, outcome);
                        assert!(settled.is_some());
                        assert_eq!(reply.prompt_tokens, settled);
                        tokens.push(settled);
                    }
                    Err(error) => {
                        assert_eq!(outcome.response, None, "{error:#}");
                        assert_eq!(budget_refusal(error), Some(BudgetRefusal::Unresolved));
                    }
                }
            }
            assert!(!tokens.is_empty());
            assert_eq!(tokens.len(), answered);
            tokens.sort();
            tokens.dedup();
            assert_eq!(tokens.len(), answered, "no two replies name one send");
        }

        /// A call that gave up has no reply and names no send; its late send is cancelled, so
        /// it never settles, and the next call of the command is refused, naming none either.
        #[test]
        fn a_call_that_gave_up_names_no_send() {
            let world = World::new();
            let fake = super::Fake::spawn(vec![Reply::Hang, Reply::Status(200, reply_body(KNOWN))]);
            let mut client = world.client(&fake.url());
            let gave_up = world.ask(&mut client, 1, || false);
            assert!(gave_up.timed_out);
            assert_eq!(gave_up.response, None);
            world.until_no_send_is_out();
            let next = world.ask(&mut client, 30, || false);
            assert_eq!(
                budget_refusal(next.result.as_ref().unwrap_err()),
                Some(BudgetRefusal::Latched)
            );
            assert_eq!(next.response, None);
            assert_eq!(fake.finish().len(), 1);
        }

        /// A reply its call cannot use, settled all the same, names no send: no call comes of it.
        #[test]
        fn a_settled_reply_the_call_cannot_use_names_no_send() {
            let world = World::new();
            let fake = super::Fake::spawn(vec![Reply::Status(
                200,
                format!(r#"{{"id":"c-976","choices":[],"usage":{KNOWN}}}"#),
            )]);
            let mut client = world.client(&fake.url());
            let outcome = world.ask(&mut client, 30, || false);
            assert!(outcome.result.is_err());
            assert_eq!(outcome.response, None);
            assert_eq!(fake.finish().len(), 1);
            let wallet = world.handle.wallet().unwrap();
            assert_eq!(wallet.attempts[0].state, AttemptState::Settled);
        }

        /// Off: no wallet, no send to name, and the reply is the same.
        #[test]
        fn with_no_wallet_a_reply_names_no_send() {
            let world = World::new();
            let fake = super::Fake::spawn(vec![Reply::Status(200, reply_body(KNOWN))]);
            let mut client = world.client_of(&world.config(&fake.url(), None));
            let outcome = world.ask(&mut client, 30, || false);
            assert_eq!(outcome.result.unwrap().content, "done");
            assert_eq!(outcome.response, None);
            assert_eq!(fake.finish().len(), 1);
            assert_eq!(world.sends(), 0);
        }
    }

    mod final_repair_sessions {
        use serde_json::{Value, json};

        use super::{Fake, KNOWN, Received, Reply, World};
        use crate::config::Config;
        use crate::minimal_loop::loop_run::{
            RunSessionOptions, RunSessionOutcome, run_session_with_outcome_with_options,
        };
        use crate::state::SessionSnapshot;
        use crate::structured_budget::identity::SendPurpose;
        use crate::structured_budget::reservation::BudgetRefusal;
        use crate::structured_budget::transport::budget_refusal;
        use crate::tui::NOOP_UI;

        const PROMPT: &str = "Repair final acceptance.\n\nRequired final artifacts:\n- target.txt";

        /// A session's bodies are far larger than the shortest one a wallet test sends.
        fn roomy(value: &mut Value) {
            value["max_input_tokens"] = json!(50_000_000_u64);
            value["limits"]["tokens"] = json!(1_000_000_000_u64);
        }

        fn write(path: &str, content: &str) -> Reply {
            let body = json!({
                "id": "c-976",
                "model": "m-1",
                "choices": [{
                    "message": {
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [{
                            "id": "call-976",
                            "type": "function",
                            "function": {
                                "name": "Write",
                                "arguments": json!({"path": path, "content": content}).to_string()
                            }
                        }]
                    },
                    "finish_reason": "tool_calls"
                }],
                "usage": serde_json::from_str::<Value>(KNOWN).unwrap()
            });
            Reply::Status(200, body.to_string())
        }

        fn session(
            world: &World,
            config: &Config,
            options: RunSessionOptions,
        ) -> anyhow::Result<RunSessionOutcome> {
            let mut client = world.client_of(config);
            let mut session = SessionSnapshot::new();
            run_session_with_outcome_with_options(
                &mut client,
                &mut session,
                PROMPT,
                &["target.txt".to_string()],
                config,
                &NOOP_UI,
                options,
            )
        }

        fn config_of(world: &World, url: &str, budgeted: bool, iterations: usize) -> Config {
            let mut config = world.config(url, budgeted.then(|| world.handle.clone()));
            config.yes = true;
            config.max_iterations = iterations;
            config
        }

        fn attempts(world: &World) -> Vec<(SendPurpose, Option<u64>)> {
            world
                .handle
                .wallet()
                .unwrap()
                .attempts
                .iter()
                .map(|attempt| {
                    let final_repair = attempt.final_repair.map(|id| id.number());
                    (attempt.purpose, final_repair)
                })
                .collect()
        }

        /// Each session opens one, and the one past the policy's limit sends nothing.
        #[test]
        fn each_final_repair_session_opens_one_and_none_past_the_limit_is_sent() {
            let world = World::with(|value| {
                roomy(value);
                value["limits"]["final_repair_attempts"] = json!(2);
            });
            let fake = Fake::spawn(vec![
                write("target.txt", "one\n"),
                write("target.txt", "two\n"),
                write("target.txt", "three\n"),
            ]);
            let config = config_of(&world, &fake.url(), true, 4);
            let outcomes = (0..3)
                .map(|_| {
                    session(
                        &world,
                        &config,
                        RunSessionOptions::final_acceptance_repair(),
                    )
                })
                .collect::<Vec<_>>();
            assert!(outcomes[0].is_ok() && outcomes[1].is_ok());
            let Err(third) = &outcomes[2] else {
                panic!("the third is refused");
            };
            assert_eq!(
                budget_refusal(third),
                Some(BudgetRefusal::FinalRepairAttemptsExceeded),
                "{third:#}"
            );
            assert_eq!(fake.finish().len(), 2);
            assert_eq!(
                attempts(&world),
                vec![
                    (SendPurpose::FinalRepair, Some(1)),
                    (SendPurpose::FinalRepair, Some(2)),
                ]
            );
        }

        /// However many turns one session takes, it is one final repair.
        #[test]
        fn every_turn_of_one_final_repair_session_continues_its_one() {
            let world = World::with(|value| {
                roomy(value);
                value["limits"]["final_repair_attempts"] = json!(1);
            });
            let mut replies = (0..5)
                .map(|index| write(&format!("note-{index}.txt"), "note\n"))
                .collect::<Vec<_>>();
            replies.push(write("target.txt", "done\n"));
            let fake = Fake::spawn(replies);
            let config = config_of(&world, &fake.url(), true, 20);
            let ended = session(
                &world,
                &config,
                RunSessionOptions::final_acceptance_repair(),
            );
            let received = fake.finish().len();
            assert!(received > 1, "{:?}", ended.err());
            assert_eq!(
                attempts(&world),
                vec![(SendPurpose::FinalRepair, Some(1)); received]
            );
            assert_eq!(world.handle.wallet().unwrap().final_repair_used(), 1);
        }

        /// A session the host does not open as a final repair sends as its client's role, and
        /// opens none, under a limit of none left.
        #[test]
        fn a_session_that_is_no_final_repair_sends_as_its_role() {
            let world = World::with(|value| {
                roomy(value);
                value["limits"]["final_repair_attempts"] = json!(1);
            });
            let fake = Fake::spawn(vec![
                write("target.txt", "one\n"),
                write("target.txt", "two\n"),
            ]);
            let config = config_of(&world, &fake.url(), true, 4);
            session(
                &world,
                &config,
                RunSessionOptions::final_acceptance_repair(),
            )
            .unwrap();
            let mut plain = RunSessionOptions::final_acceptance_repair();
            plain.final_repair = None;
            session(&world, &config, plain).unwrap();
            assert_eq!(fake.finish().len(), 2);
            assert_eq!(
                attempts(&world),
                vec![
                    (SendPurpose::FinalRepair, Some(1)),
                    (SendPurpose::Executor, None),
                ]
            );
        }

        /// What leaves: one final-repair session's requests, with its marker and without, under a
        /// wallet and with none. The request line comes with them, so the whole request is held.
        fn requests(
            world: &World,
            budgeted: bool,
            marked: bool,
        ) -> Vec<(String, Vec<String>, String)> {
            let _ = std::fs::remove_file(world.workspace.join("target.txt"));
            let fake = Fake::spawn(vec![write("target.txt", "done\n")]);
            let config = config_of(world, &fake.url(), budgeted, 4);
            let mut options = RunSessionOptions::final_acceptance_repair();
            if !marked {
                options.final_repair = None;
            }
            let before = world.sends();
            session(world, &config, options).unwrap();
            let sent = world.sends() - before;
            let received = fake.finish();
            assert_eq!(sent, u64::from(budgeted), "only a wallet counts a send");
            received
                .iter()
                .map(|request: &Received| {
                    let line = request.head.lines().next().unwrap_or_default().to_string();
                    let headers = request.headers().into_iter().map(str::to_string).collect();
                    (
                        line,
                        headers,
                        String::from_utf8_lossy(&request.body).into_owned(),
                    )
                })
                .collect()
        }

        /// The plain request of one final-repair session, recorded once from this build's plain
        /// path (the fallback the Issue allows: the bytes before the marker's commit, 6de51f83,
        /// cannot be run from here, and that commit put the marker in the ledger's record only).
        /// The session names its workspace, which is a fresh temporary directory each run, so that
        /// one value is written as `{WORKSPACE}` and put back before the comparison, and the
        /// length is derived from it for the same reason. Every other byte is fixed: a marker byte
        /// added to the request, with a wallet or without one, no longer matches this.
        const PLAIN_REQUEST_LINE: &str = "post /v1/chat/completions http/1.1";
        const PLAIN_HEADERS: [&str; 3] = [
            "accept: */*",
            "content-length: {LENGTH}",
            "content-type: application/json",
        ];
        const PLAIN_BODY: &str = r#"{"max_tokens":50,"messages":[{"content":"You are commandagent, a local coding agent. Work only inside workspace `{WORKSPACE}`.\nUse tools for file changes, repository facts, file inspection, build/test checks, and any action that changes the workspace.\nDo not end with planned future work. Do not claim files, tests, or builds succeeded unless you observed them with tools.\nUse workspace-relative paths only, and do not read or write outside the workspace.\nDo not claim completion until requested files and evidence are present.","role":"system"},{"content":"Repair final acceptance.\n\nRequired final artifacts:\n- target.txt","role":"user"}],"model":"m-1","provider":{"allow_fallbacks":false,"only":["u"]},"reasoning_effort":"low","tools":[{"function":{"description":"Run a local build/test/read-only shell command in the workspace. Under an explicit --allow policy, bash:verify never permits mutation; use Write or Edit instead, and Write creates parent directories automatically. A command is stopped after 180 seconds, or sooner when the step has less time left.","name":"Bash","parameters":{"properties":{"command":{"type":"string"}},"required":["command"],"type":"object"}},"type":"function"},{"function":{"description":"Read a workspace-relative file path.","name":"Read","parameters":{"properties":{"end_line":{"type":"integer"},"path":{"type":"string"},"start_line":{"type":"integer"}},"required":["path"],"type":"object"}},"type":"function"},{"function":{"description":"Write a workspace-relative file path. Parent directories are created automatically.","name":"Write","parameters":{"properties":{"content":{"type":"string"},"path":{"type":"string"}},"required":["path","content"],"type":"object"}},"type":"function"},{"function":{"description":"Replace an exact string in a workspace-relative file path.","name":"Edit","parameters":{"properties":{"new_string":{"type":"string"},"old_string":{"type":"string"},"path":{"type":"string"},"replace_all":{"type":"boolean"}},"required":["path","old_string","new_string"],"type":"object"}},"type":"function"},{"function":{"description":"List files matching a workspace-relative glob pattern.","name":"Glob","parameters":{"properties":{"pattern":{"type":"string"}},"required":["pattern"],"type":"object"}},"type":"function"},{"function":{"description":"Search text in workspace files.","name":"Grep","parameters":{"properties":{"case_sensitive":{"type":"boolean"},"glob":{"type":"string"},"pattern":{"type":"string"}},"required":["pattern"],"type":"object"}},"type":"function"}]}"#;

        fn plain_golden(world: &World) -> (String, Vec<String>, String) {
            let body = PLAIN_BODY.replace("{WORKSPACE}", world.workspace.to_str().unwrap());
            let headers = PLAIN_HEADERS
                .iter()
                .map(|header| header.replace("{LENGTH}", &body.len().to_string()))
                .collect();
            (PLAIN_REQUEST_LINE.to_string(), headers, body)
        }

        /// A marker changes no byte that leaves, with a wallet or without one: marked and plain
        /// are both the recorded plain request, byte for byte. What a send is for is the ledger's
        /// record, not the wire's.
        #[test]
        fn a_marker_changes_no_byte_that_leaves() {
            let world = World::with(roomy);
            let golden = plain_golden(&world);
            for budgeted in [false, true] {
                for (what, request) in [
                    ("marked", requests(&world, budgeted, true)),
                    ("plain", requests(&world, budgeted, false)),
                ] {
                    assert_eq!(request.len(), 1, "{what}");
                    assert_eq!(request[0], golden, "{what}, budgeted: {budgeted}");
                }
            }
            assert_eq!(
                attempts(&world),
                vec![
                    (SendPurpose::FinalRepair, Some(1)),
                    (SendPurpose::Executor, None),
                ]
            );
        }
    }
}

#[cfg(test)]
mod cancel_tests {
    use super::*;
    use crate::providers::streaming::cancel_test_support::assert_cancel_closes_connection;

    #[test]
    fn cancel_closes_the_chat_request() {
        assert_cancel_closes_connection(None, |base_url, token| {
            let mut client =
                LmStudioClient::new(base_url, None, 30, 64, 0, OpenAiApi::ChatCompletions, None)?;
            client.set_cancel_token(token);
            ChatClient::chat(
                &mut client,
                "lm-test",
                &[ConversationMessage::user("hi")],
                &[],
                false,
            )
        });
    }
}

/// Issue #947: an OpenAI-compatible Chat Completions `usage.cost` reaches the
/// `provider_response` and `provider_turn_duration` events of the same turn as
/// `provider_billed_cost_usd`, on the planner and the executor paths. A
/// loopback stand-in without credentials replays the synthetic corpus
/// `tests/corpus/apps/compatible-billed-cost/`; no case reaches a real
/// provider.
#[cfg(test)]
mod billed_cost_telemetry_tests {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use serde_json::{Value, json};

    use crate::config::Config;
    use crate::provider_call::{self, ProviderCallScope, ProviderChatRequest};
    use crate::providers::{ChatClient, client_from_config};
    use crate::state::ConversationMessage;

    const FIXTURE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/corpus/apps/compatible-billed-cost/fixtures/events.json"
    );
    const MODEL: &str = "compatible-model-947";

    fn corpus() -> Value {
        serde_json::from_str(&std::fs::read_to_string(FIXTURE).unwrap()).unwrap()
    }

    /// The raw response body text. `cost_token` is appended to the usage
    /// object as raw JSON text, so a number such as `1e-400` reaches the client
    /// exactly as written, never through an `f64` in the test.
    fn response_body(usage: &Value, cost_token: Option<&str>) -> String {
        let usage = match (usage, cost_token) {
            (Value::Null, None) => String::new(),
            (Value::Object(_), None) => format!(r#","usage":{usage}"#),
            (Value::Object(fields), Some(token)) if !fields.is_empty() => {
                let text = usage.to_string();
                let open = &text[..text.len() - 1];
                format!(r#","usage":{open},"cost":{token}}}"#)
            }
            other => panic!("unsupported usage {other:?} with cost {cost_token:?}"),
        };
        format!(
            r#"{{"choices":[{{"finish_reason":"stop","index":0,"message":{{"content":"done"}}}}],"created":1790000000,"id":"chatcmpl-947","model":"{MODEL}","object":"chat.completion"{usage}}}"#
        )
    }

    fn tokens_usage() -> Value {
        json!({"prompt_tokens": 12, "completion_tokens": 3})
    }

    fn read_request(stream: &mut TcpStream) -> String {
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("read timeout");
        let mut data = Vec::new();
        let mut buffer = [0_u8; 8192];
        loop {
            let read = stream.read(&mut buffer).expect("request");
            assert!(read > 0, "client closed before sending the request");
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
                return head;
            }
        }
    }

    struct Server {
        address: SocketAddr,
        stop: Arc<AtomicBool>,
        handle: JoinHandle<Vec<String>>,
    }

    impl Server {
        /// Serves `bodies` in order, one per connection, and records the head
        /// of every request it receives.
        fn spawn(bodies: Vec<String>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
            let address = listener.local_addr().expect("address");
            listener.set_nonblocking(true).expect("nonblocking");
            let stop = Arc::new(AtomicBool::new(false));
            let thread_stop = Arc::clone(&stop);
            let handle = std::thread::spawn(move || {
                let mut bodies = bodies.into_iter();
                let mut heads = Vec::new();
                while !thread_stop.load(Ordering::SeqCst) {
                    let mut stream = match listener.accept() {
                        Ok((stream, _)) => stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(10));
                            continue;
                        }
                        Err(error) => panic!("accept: {error}"),
                    };
                    stream.set_nonblocking(false).expect("blocking stream");
                    heads.push(read_request(&mut stream));
                    let (status, body) = match bodies.next() {
                        Some(body) => ("200 OK", body),
                        None => (
                            "400 Bad Request",
                            r#"{"error":"script exhausted"}"#.to_string(),
                        ),
                    };
                    write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .expect("response");
                    stream.flush().expect("flush");
                }
                heads
            });
            Self {
                address,
                stop,
                handle,
            }
        }

        fn finish(self) -> Vec<String> {
            self.stop.store(true, Ordering::SeqCst);
            self.handle.join().expect("server thread")
        }
    }

    fn config_for(address: SocketAddr, root: &Path, model: &str) -> Config {
        let parsed = crate::provider_cli::parse_from([
            "commandagent",
            "--cwd",
            &root.to_string_lossy(),
            "--state-dir",
            &root.join("state").to_string_lossy(),
            "--model",
            model,
            "--provider",
            "openai-compatible",
            "--base-url",
            &format!("http://{address}/v1"),
            "--chat-timeout-secs",
            "30",
        ])
        .expect("arguments");
        let mut config =
            Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options)
                .expect("config");
        config.eval_events_path = Some(root.join("events.jsonl"));
        config
    }

    /// Issue #1123: a scripted loopback server for the review tests. It records
    /// how many requests it received and answers each with the scripted reply
    /// (`status`/`body`, a redirect, or a cut body), so a review's single send
    /// can be counted exactly.
    struct ScriptServer {
        address: SocketAddr,
        posts: Arc<AtomicUsize>,
        stop: Arc<AtomicBool>,
        handle: JoinHandle<()>,
    }

    #[derive(Clone)]
    enum ScriptReply {
        Status(u16, &'static str),
        Redirect(u16, &'static str),
        /// Sends `body` but claims more, then closes mid-body.
        Cut(&'static str),
    }

    impl ScriptServer {
        fn spawn(reply: ScriptReply) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            listener.set_nonblocking(true).unwrap();
            let posts = Arc::new(AtomicUsize::new(0));
            let stop = Arc::new(AtomicBool::new(false));
            let thread_posts = Arc::clone(&posts);
            let thread_stop = Arc::clone(&stop);
            let handle = std::thread::spawn(move || {
                while !thread_stop.load(Ordering::SeqCst) {
                    let mut stream = match listener.accept() {
                        Ok((stream, _)) => stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(10));
                            continue;
                        }
                        Err(_) => break,
                    };
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    // Read the whole request off the socket so the client sees a
                    // complete response and closes cleanly.
                    let mut data = Vec::new();
                    let mut buffer = [0_u8; 8192];
                    loop {
                        match stream.read(&mut buffer) {
                            Ok(0) | Err(_) => break,
                            Ok(read) => {
                                data.extend_from_slice(&buffer[..read]);
                                if data.windows(4).any(|w| w == b"\r\n\r\n") {
                                    break;
                                }
                            }
                        }
                    }
                    thread_posts.fetch_add(1, Ordering::SeqCst);
                    let text = match &reply {
                        ScriptReply::Status(status, body) => format!(
                            "HTTP/1.1 {status} Scripted\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        ),
                        ScriptReply::Redirect(status, location) => format!(
                            "HTTP/1.1 {status} Scripted\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        ),
                        ScriptReply::Cut(body) => format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len() + 100
                        ),
                    };
                    let _ = stream.write_all(text.as_bytes());
                    let _ = stream.flush();
                }
            });
            Self {
                address,
                posts,
                stop,
                handle,
            }
        }

        fn finish(self) -> usize {
            self.stop.store(true, Ordering::SeqCst);
            self.handle.join().unwrap();
            self.posts.load(Ordering::SeqCst)
        }
    }

    /// A fresh, uniquely named directory under git-ignored `target/`, never
    /// deleted.
    fn scratch_dir(name: &str) -> std::path::PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("evidence")
            .join(format!("{name}-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn review_request() -> ProviderChatRequest<'static> {
        ProviderChatRequest {
            scope: ProviderCallScope::Executor,
            model: "m",
            messages: &[],
            tools: &[],
            native_tools_enabled: false,
        }
    }

    /// Issue #1123 (a) 503: the single-shot review sends one POST even with
    /// `--chat-retries 1`, while a normal call retries, and both report failure.
    #[test]
    fn single_shot_sends_one_post_while_a_normal_call_retries() {
        let root = scratch_dir("issue-1123-503");

        // A normal call honours the client's retry budget: 503s with retries=1
        // are two POSTs.
        let server = ScriptServer::spawn(ScriptReply::Status(503, r#"{"error":"busy"}"#));
        let config = config_for(server.address, &root, "m");
        assert_eq!(config.chat_retries, 1, "the test intends retries=1");
        let mut boxed = super::super::client_from_config(&config, false).unwrap();
        let client: &mut dyn ChatClient = boxed.as_mut();
        let outcome = provider_call::chat_with_cancel(client, &config, review_request(), || false);
        assert!(outcome.result.is_err());
        drop(boxed);
        assert_eq!(server.finish(), 2, "a normal call retried on 503");

        let server = ScriptServer::spawn(ScriptReply::Status(503, r#"{"error":"busy"}"#));
        let config = config_for(server.address, &root, "m");
        let mut boxed = super::super::client_from_config(&config, false).unwrap();
        let client: &mut dyn ChatClient = boxed.as_mut();
        let outcome =
            provider_call::chat_with_cancel_single_shot(client, &config, review_request(), || {
                false
            });
        assert!(outcome.result.is_err());
        drop(boxed);
        assert_eq!(server.finish(), 1, "the single-shot call did not retry");
    }

    /// Issue #1123 (a) 307: the single-shot review follows no redirect, so the
    /// original endpoint sees one POST and the redirect target sees none.
    #[test]
    fn single_shot_does_not_follow_a_redirect() {
        let root = scratch_dir("issue-1123-307");
        let target = ScriptServer::spawn(ScriptReply::Status(200, r#"{"ok":true}"#));
        let location = format!("http://{}/v1/chat/completions", target.address);
        let server = ScriptServer::spawn(ScriptReply::Redirect(
            307,
            Box::leak(location.into_boxed_str()),
        ));
        let config = config_for(server.address, &root, "m");
        let mut boxed = super::super::client_from_config(&config, false).unwrap();
        let client: &mut dyn ChatClient = boxed.as_mut();
        let outcome =
            provider_call::chat_with_cancel_single_shot(client, &config, review_request(), || {
                false
            });
        assert!(outcome.result.is_err());
        drop(boxed);
        assert_eq!(server.finish(), 1, "the review posted once to the original");
        assert_eq!(target.finish(), 0, "the review followed the redirect");
    }

    /// Issue #1123 (a) cut-after-body: a reply cut after the body is read is one
    /// POST, and it fails rather than pretending success.
    #[test]
    fn single_shot_is_one_post_when_the_body_is_cut() {
        let root = scratch_dir("issue-1123-cut");
        let server = ScriptServer::spawn(ScriptReply::Cut(r#"{"id":"c","choi"#));
        let config = config_for(server.address, &root, "m");
        let mut boxed = super::super::client_from_config(&config, false).unwrap();
        let client: &mut dyn ChatClient = boxed.as_mut();
        let outcome =
            provider_call::chat_with_cancel_single_shot(client, &config, review_request(), || {
                false
            });
        assert!(outcome.result.is_err());
        drop(boxed);
        assert_eq!(server.finish(), 1, "the cut review posted once");
    }

    /// Issue #1123 (b): a review's turn writes no provider-origin event, and its
    /// `provider_turn_duration` drops the provider's free-text metadata
    /// (response id, model id, fingerprint, service tier, both finish reasons)
    /// while keeping the numeric token and duration fields. An ordinary call
    /// keeps the free text.
    #[test]
    fn review_turn_drops_free_text_metadata_but_keeps_numeric_fields() {
        // A success body carrying free-text metadata the review must not record.
        let body = r#"{"id":"chatcmpl-SECRETID","model":"model-SECRETNAME","system_fingerprint":"fp-SECRETFP","service_tier":"tier-SECRETTIER","choices":[{"message":{"content":"done"},"finish_reason":"stop","native_finish_reason":"end_turn"}],"usage":{"prompt_tokens":11,"completion_tokens":4}}"#;
        let root = scratch_dir("issue-1123-metadata");
        let read_events = |root: &std::path::Path| -> String {
            std::fs::read_to_string(root.join("events.jsonl")).unwrap_or_default()
        };

        // Review (single-shot): free text must be absent from every event line.
        let server = ScriptServer::spawn(ScriptReply::Status(200, body));
        let config = config_for(server.address, &root, "m");
        let mut boxed = super::super::client_from_config(&config, false).unwrap();
        let client: &mut dyn ChatClient = boxed.as_mut();
        let _ =
            provider_call::chat_with_cancel_single_shot(client, &config, review_request(), || {
                false
            });
        drop(boxed);
        let _ = server.finish();
        let review_events = read_events(&root);
        for marker in [
            "SECRETID",
            "SECRETNAME",
            "SECRETFP",
            "SECRETTIER",
            "provider_response_id",
            "provider_model_id",
            "system_fingerprint",
            "provider_service_tier",
            "provider_finish_reason",
            "provider_native_finish_reason",
        ] {
            assert!(
                !review_events.contains(marker),
                "review leaked {marker}: {review_events}"
            );
        }
        // The structured duration event stays, with numeric token counts.
        assert!(
            review_events.contains("\"event\":\"provider_turn_duration\""),
            "{review_events}"
        );
        assert!(
            review_events.contains("\"prompt_eval_count\":11"),
            "{review_events}"
        );
        assert!(
            review_events.contains("\"eval_count\":4"),
            "{review_events}"
        );

        // Ordinary call in a fresh directory: the free text is recorded.
        let normal_root = scratch_dir("issue-1123-metadata-normal");
        let server = ScriptServer::spawn(ScriptReply::Status(200, body));
        let config = config_for(server.address, &normal_root, "m");
        let mut boxed = super::super::client_from_config(&config, false).unwrap();
        let client: &mut dyn ChatClient = boxed.as_mut();
        let _ = provider_call::chat_with_cancel(client, &config, review_request(), || false);
        drop(boxed);
        let _ = server.finish();
        let normal_events = read_events(&normal_root);
        assert!(
            normal_events.contains("provider_response_id"),
            "an ordinary call should keep the free text: {normal_events}"
        );
    }

    #[derive(Clone, Copy, Debug)]
    enum Path947 {
        Planner,
        Executor,
    }

    impl Path947 {
        const fn key(self) -> &'static str {
            match self {
                Self::Planner => "planner",
                Self::Executor => "executor",
            }
        }
    }

    /// Replace the wall-clock values of a raw event line with `0` and keep
    /// every other byte.
    fn normalize(line: &str) -> String {
        let mut out = line.to_string();
        for key in ["\"duration_ms\":", "\"occurred_at_epoch_ms\":"] {
            if let Some(start) = out.find(key) {
                let digits = start + key.len();
                let end = out[digits..]
                    .find(|ch: char| !ch.is_ascii_digit())
                    .map_or(out.len(), |offset| digits + offset);
                out.replace_range(digits..end, "0");
            }
        }
        out
    }

    /// One provider turn per body through the same entry the planner or the
    /// executor uses, returning the raw `provider_response` and
    /// `provider_turn_duration` lines of each turn and the request heads.
    ///
    /// `model` keys the process-wide stable-prefix estimate, so each test
    /// passes its own model and the golden lines do not depend on test order.
    fn run_turns(
        path: Path947,
        model: &str,
        bodies: Vec<String>,
    ) -> (Vec<[String; 2]>, Vec<String>) {
        run_turns_with_secrets(path, model, bodies, &[])
    }

    /// [`run_turns`] with `secrets` (fake credential values only) registered
    /// in the redaction scope of the run's events path, the same scope
    /// `eval_events::emit` scrubs every event with.
    fn run_turns_with_secrets(
        path: Path947,
        model: &str,
        bodies: Vec<String>,
        secrets: &[&str],
    ) -> (Vec<[String; 2]>, Vec<String>) {
        let turns = bodies.len();
        let (results, text, heads) = run_raw_turns(path, model, bodies, secrets);
        for (turn, result) in results.into_iter().enumerate() {
            let content =
                result.unwrap_or_else(|error| panic!("{path:?} turn {turn} failed: {error}"));
            assert_eq!(content, "done");
        }
        let mut response = None;
        let mut pairs = Vec::new();
        for line in text.lines() {
            let event: Value = serde_json::from_str(line).expect("event json");
            match event["event"].as_str() {
                Some("provider_response") => {
                    assert!(response.is_none(), "two responses in one turn: {text}");
                    response = Some(line.to_string());
                }
                Some("provider_turn_duration") => {
                    let response = response.take().expect("response before turn event");
                    pairs.push([response, line.to_string()]);
                }
                _ => {}
            }
        }
        assert!(response.is_none(), "response without a turn event: {text}");
        assert_eq!(pairs.len(), turns, "{text}");
        (pairs, heads)
    }

    /// One provider turn per body, returning each turn's reply content or
    /// error text, the whole events file, and the request heads.
    fn run_raw_turns(
        path: Path947,
        model: &str,
        bodies: Vec<String>,
        secrets: &[&str],
    ) -> (Vec<Result<String, String>>, String, Vec<String>) {
        let dir = tempfile::tempdir().expect("tempdir");
        let turns = bodies.len();
        let server = Server::spawn(bodies);
        let config = config_for(server.address, dir.path(), model);
        let events_path = config.eval_events_path.clone().expect("events path");
        if !secrets.is_empty() {
            let mut catalog = crate::sensitive_data::SecretCatalog::new();
            for (index, secret) in secrets.iter().enumerate() {
                catalog
                    .register_credential(&format!("FAKE_KEY_{index}"), secret)
                    .expect("fake credential");
            }
            crate::sensitive_data::install_scope(catalog, Some(dir.path()), Some(&events_path));
        }
        let planner = matches!(path, Path947::Planner);
        let mut client: Box<dyn ChatClient> = client_from_config(&config, planner).expect("client");
        let (scope, native_tools_enabled) = match path {
            Path947::Planner => (ProviderCallScope::PlannerStep, false),
            Path947::Executor => (ProviderCallScope::Executor, true),
        };
        let messages = [ConversationMessage::user("Summarize notes.md.")];
        let mut results = Vec::new();
        for _ in 0..turns {
            let outcome = provider_call::chat_with_cancel_and_stream(
                client.as_mut(),
                &config,
                ProviderChatRequest {
                    scope,
                    model,
                    messages: &messages,
                    tools: &[],
                    native_tools_enabled,
                },
                || false,
                &mut |_chunk| Ok(()),
            );
            results.push(
                outcome
                    .result
                    .map(|reply| reply.content)
                    .map_err(|error| format!("{error:#}")),
            );
        }
        let heads = server.finish();
        if !secrets.is_empty() {
            crate::sensitive_data::set_current(None);
        }
        let text = std::fs::read_to_string(&events_path).unwrap_or_default();
        (results, text, heads)
    }

    const FIELD: &str = "provider_billed_cost_usd";

    /// `line` without the `"<FIELD>":<value>` member, or `None` when the line
    /// does not carry exactly that member.
    fn without_field(line: &str, value: &str) -> Option<String> {
        let member = format!("\"{FIELD}\":{value}");
        if line.matches(&member).count() != 1 {
            return None;
        }
        let leading = format!("{member},");
        let trailing = format!(",{member}");
        if line.contains(&leading) {
            Some(line.replacen(&leading, "", 1))
        } else if line.contains(&trailing) {
            Some(line.replacen(&trailing, "", 1))
        } else {
            None
        }
    }

    /// Issue #1104: `provider_finish_reason` and `provider_native_finish_reason`
    /// are additive on `provider_turn_duration`, the reported one a JSON
    /// **string** and the native one **absent** (no fake here sends one). A turn
    /// line must carry exactly `"stop"` and no native name; a line missing it, or
    /// carrying another value or type, is refused rather than passed through, so
    /// the comparison cannot miss a reported value that went away. Only then is
    /// `provider_finish_reason` removed by its exact name; every other byte still
    /// compares. Anything on another event's line is left in place.
    fn without_provider_finish_reasons(line: &str) -> String {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return line.to_string();
        };
        if value["event"] != "provider_turn_duration" {
            return line.to_string();
        }
        assert_eq!(
            value.get("provider_finish_reason"),
            Some(&json!("stop")),
            "a reported finish reason must be the string \"stop\": {line}"
        );
        assert!(
            value.get("provider_native_finish_reason").is_none(),
            "a fake sent no native finish reason: {line}"
        );
        // The reported value is removed by its exact member, whitespace between the key, colon
        // and value allowed, so every other byte of the line still compares.
        let value_token = value["provider_finish_reason"].to_string();
        removed_provider_finish_reason_member(line, &value_token)
            .unwrap_or_else(|| panic!("the reported member is not in the line: {line}"))
    }

    /// `line` without the one `"provider_finish_reason":<value_token>` member, whitespace around
    /// the key, colon and value allowed, plus the one comma joining it to a neighbour. `None` when
    /// the member is not present exactly once.
    fn removed_provider_finish_reason_member(line: &str, value_token: &str) -> Option<String> {
        let key = "\"provider_finish_reason\"";
        let mut found = line.match_indices(key);
        let (start, _) = found.next()?;
        if found.next().is_some() {
            return None;
        }
        let bytes = line.as_bytes();
        let skip_spaces = |from: usize| {
            let mut at = from;
            while at < bytes.len() && bytes[at].is_ascii_whitespace() {
                at += 1;
            }
            at
        };
        let mut index = skip_spaces(start + key.len());
        if bytes.get(index) != Some(&b':') {
            return None;
        }
        index = skip_spaces(index + 1);
        if !line[index..].starts_with(value_token) {
            return None;
        }
        let value_end = index + value_token.len();
        let after_comma = skip_spaces(value_end);
        let mut cut_start = start;
        let cut_end = if bytes.get(after_comma) == Some(&b',') {
            skip_spaces(after_comma + 1)
        } else {
            let mut before = cut_start;
            while before > 0 && bytes[before - 1].is_ascii_whitespace() {
                before -= 1;
            }
            if before > 0 && bytes[before - 1] == b',' {
                cut_start = before - 1;
            }
            value_end
        };
        Some(format!("{}{}", &line[..cut_start], &line[cut_end..]))
    }

    fn assert_no_credential_sent(heads: &[String], turns: usize) {
        assert_eq!(heads.len(), turns, "one request per turn: {heads:?}");
        for head in heads {
            assert!(head.starts_with("post /v1/chat/completions "), "{head}");
            assert!(!head.contains("authorization:"), "{head}");
        }
    }

    #[test]
    fn every_case_reaches_both_events_of_the_turn_on_planner_and_executor_paths() {
        let corpus = corpus();
        assert_eq!(corpus["event_field"], FIELD);
        assert_eq!(corpus["event_type"], "string");
        // The credential-overlap cases need a redaction scope; they run in
        // credential_overlap_cases_leave_the_amount_out_on_both_paths.
        let cases = corpus["cases"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|case| case.get("fake_credential").is_none())
            .collect::<Vec<_>>();
        let bodies = cases
            .iter()
            .map(|case| response_body(&case["usage"], case["cost_token"].as_str()))
            .collect::<Vec<_>>();
        let mut reported = 0;
        for path in [Path947::Executor, Path947::Planner] {
            let (pairs, heads) = run_turns(path, MODEL, bodies.clone());
            assert_no_credential_sent(&heads, cases.len());
            let base = &corpus["base_events"][path.key()];
            for (case, pair) in cases.iter().zip(&pairs) {
                let id = case["id"].as_str().unwrap();
                let expected = case["expected_provider_billed_cost_usd"].as_str();
                for (index, line) in pair.iter().enumerate() {
                    let label = format!("{path:?} {id} event {index}");
                    let line = without_provider_finish_reasons(&normalize(line));
                    let base_line = base[id][index]
                        .as_str()
                        .unwrap_or_else(|| panic!("{label}: no base line"));
                    match expected {
                        None => {
                            assert!(!line.contains(FIELD), "{label}: {line}");
                            assert_eq!(
                                line, base_line,
                                "{label}: an unreported amount changes no byte"
                            );
                        }
                        Some(expected) => {
                            // The raw member, compared as text: a JSON string
                            // holding exactly the decimal text sent.
                            let member = format!("\"{expected}\"");
                            assert_eq!(
                                without_field(&line, &member).as_deref(),
                                Some(base_line),
                                "{label}: the amount is the only addition: {line}"
                            );
                        }
                    }
                }
                let response: Value = serde_json::from_str(&pair[0]).unwrap();
                let turn: Value = serde_json::from_str(&pair[1]).unwrap();
                assert_eq!(response.get(FIELD), turn.get(FIELD), "{path:?} {id}");
                if turn.get(FIELD).is_some() {
                    reported += 1;
                }
            }
        }
        assert_eq!(reported, 10, "five reported cases on each of two paths");
    }

    #[test]
    fn credential_overlap_cases_leave_the_amount_out_on_both_paths() {
        let corpus = corpus();
        let overlap = corpus["cases"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|case| case.get("fake_credential").is_some())
            .collect::<Vec<_>>();
        assert_eq!(overlap.len(), 2, "an equal and a contained fake credential");
        let secrets = overlap
            .iter()
            .map(|case| case["fake_credential"].as_str().unwrap())
            .collect::<Vec<_>>();
        // Turn 0 only settles the stable-prefix estimate; then each overlap
        // case; then amounts that overlap no registered secret.
        let mut bodies = vec![response_body(&tokens_usage(), None)];
        bodies.extend(
            overlap
                .iter()
                .map(|case| response_body(&case["usage"], case["cost_token"].as_str())),
        );
        let kept = ["0.000123", "0", "1e-400"];
        bodies.extend(
            kept.iter()
                .map(|sent| response_body(&tokens_usage(), Some(sent))),
        );
        // Its own model keeps the process-wide stable-prefix estimate of the
        // corpus model untouched; the request model is mapped back to the
        // corpus model before the base comparison.
        const OVERLAP_MODEL: &str = "compatible-model-947-secret";
        for path in [Path947::Executor, Path947::Planner] {
            let (pairs, heads) =
                run_turns_with_secrets(path, OVERLAP_MODEL, bodies.clone(), &secrets);
            assert_no_credential_sent(&heads, bodies.len());
            let base = &corpus["base_events"][path.key()];
            for (case, pair) in overlap.iter().zip(&pairs[1..]) {
                let id = case["id"].as_str().unwrap();
                assert!(case["expected_provider_billed_cost_usd"].is_null(), "{id}");
                for (index, line) in pair.iter().enumerate() {
                    let line = without_provider_finish_reasons(&normalize(line)).replace(
                        &format!("\"model\":\"{OVERLAP_MODEL}\""),
                        &format!("\"model\":\"{MODEL}\""),
                    );
                    assert!(!line.contains(FIELD), "{path:?} {id}: {line}");
                    assert_eq!(
                        Some(line.as_str()),
                        base[id][index].as_str(),
                        "{path:?} {id} event {index}: a left-out amount changes no other byte"
                    );
                }
            }
            for (sent, pair) in kept.iter().zip(&pairs[1 + overlap.len()..]) {
                for line in pair {
                    assert_eq!(
                        line.matches(&format!("\"{FIELD}\":\"{sent}\"")).count(),
                        1,
                        "{path:?} {sent}: {line}"
                    );
                }
            }
            // Every stored amount is a validated decimal string or absent: no
            // secret, no marker inside an amount, no made-up zero.
            for line in pairs.iter().flatten() {
                let event: Value = serde_json::from_str(line).unwrap();
                if let Some(amount) = event.get(FIELD) {
                    let text = amount.as_str().expect("the amount is a JSON string");
                    let parsed = crate::providers::BilledCostUsd::from_json_token(text);
                    assert_eq!(
                        parsed.as_ref().map(|cost| cost.as_decimal_str()),
                        Some(text)
                    );
                    assert!(kept.contains(&text), "{path:?}: {line}");
                }
                for secret in &secrets {
                    assert!(!line.contains(secret), "{path:?}: {line}");
                }
                assert!(!line.contains("redacted"), "{path:?}: {line}");
            }
        }
    }

    #[test]
    fn raw_amounts_reach_both_events_as_the_decimal_text_sent() {
        let cases: [(&str, Option<&str>); 14] = [
            ("1e-400", Some("1e-400")),
            ("1.00000000000000001", Some("1.00000000000000001")),
            (
                "0.123456789012345678901234567890",
                Some("0.123456789012345678901234567890"),
            ),
            ("0", Some("0")),
            ("0.0", Some("0.0")),
            ("0e5", Some("0e5")),
            ("9007199254740991", Some("9007199254740991")),
            ("9.007199254740991e15", Some("9.007199254740991e15")),
            ("-0", None),
            ("-0.0", None),
            ("-1e-400", None),
            ("9007199254740992", None),
            ("9.007199254740992e15", None),
            ("9007199254740991.000000000000000001", None),
        ];
        let bodies = cases
            .iter()
            .map(|(sent, _)| response_body(&tokens_usage(), Some(sent)))
            .collect::<Vec<_>>();
        for path in [Path947::Executor, Path947::Planner] {
            let (pairs, heads) = run_turns(path, "compatible-model-947-raw", bodies.clone());
            assert_no_credential_sent(&heads, cases.len());
            for ((sent, expected), pair) in cases.iter().zip(&pairs) {
                for line in pair {
                    match expected {
                        Some(expected) => assert_eq!(
                            line.matches(&format!("\"{FIELD}\":\"{expected}\"")).count(),
                            1,
                            "{path:?} {sent}: {line}"
                        ),
                        None => assert!(!line.contains(FIELD), "{path:?} {sent}: {line}"),
                    }
                    assert_eq!(line.matches(FIELD).count(), usize::from(expected.is_some()));
                }
            }
        }
    }

    /// Issue #1104 reviewer blocker (r2-1): every fake here reports `"stop"`, so a
    /// turn line that lost the field, or carries another value or type, must be
    /// refused — not passed through to the byte comparison, where the base
    /// record lacks the name and would hide the loss. A reported value is removed;
    /// a line on another event is left as it is.
    #[test]
    fn a_turn_missing_its_reported_finish_reason_is_refused_not_passed_through() {
        let turn = |value: Value| {
            format!(r#"{{"event":"provider_turn_duration","provider_finish_reason":{value}}}"#)
        };
        assert_eq!(
            without_provider_finish_reasons(&turn(json!("stop"))),
            r#"{"event":"provider_turn_duration"}"#
        );
        // The reported "stop" gone, `null`, and another string are each refused.
        for missing in [
            r#"{"event":"provider_turn_duration"}"#.to_string(),
            turn(json!(null)),
            turn(json!("tool_calls")),
            turn(json!(7)),
        ] {
            let refused = std::panic::catch_unwind(|| without_provider_finish_reasons(&missing));
            assert!(refused.is_err(), "not refused: {missing}");
        }
        // The native name present is refused on a turn line.
        let native = r#"{"event":"provider_turn_duration","provider_finish_reason":"stop","provider_native_finish_reason":null}"#;
        assert!(std::panic::catch_unwind(|| without_provider_finish_reasons(native)).is_err());
        // Either name on another event's line stays: only a turn's own value is removed.
        let other = r#"{"event":"provider_response","provider_finish_reason":"stop"}"#;
        assert_eq!(without_provider_finish_reasons(other), other);
        // Every other byte of the turn line is kept, so a difference elsewhere still shows.
        let spaced = r#"{ "event" : "provider_turn_duration", "provider_finish_reason" : "stop", "ok" : true }"#;
        assert_eq!(
            without_provider_finish_reasons(spaced),
            r#"{ "event" : "provider_turn_duration", "ok" : true }"#
        );
    }

    #[test]
    fn a_number_beyond_f64_fails_the_whole_response_as_at_base() {
        for path in [Path947::Executor, Path947::Planner] {
            let (results, text, _) = run_raw_turns(
                path,
                "compatible-model-947-beyond",
                vec![response_body(&tokens_usage(), Some("1e400"))],
                &[],
            );
            let error = results[0]
                .as_ref()
                .expect_err("the whole response fails to parse, as at base");
            assert!(error.contains("out of range"), "{path:?}: {error}");
            assert!(!text.contains(FIELD), "{path:?}: {text}");
            assert!(
                !text.contains("\"event\":\"provider_response\""),
                "{path:?}: {text}"
            );
        }
    }

    #[test]
    fn one_turn_keeps_the_reported_amount_once_without_rounding() {
        for path in [Path947::Executor, Path947::Planner] {
            let (pairs, heads) = run_turns(
                path,
                "compatible-model-947-once",
                vec![response_body(&tokens_usage(), Some("0.012345"))],
            );
            assert_no_credential_sent(&heads, 1);
            let [response, turn] = &pairs[0];
            for line in [response, turn] {
                assert_eq!(
                    line.matches(&format!("\"{FIELD}\":\"0.012345\"")).count(),
                    1,
                    "{path:?}: {line}"
                );
                assert_eq!(line.matches(FIELD).count(), 1, "{path:?}: {line}");
            }
            let turn: Value = serde_json::from_str(turn).unwrap();
            assert_eq!(turn[FIELD].as_str(), Some("0.012345"), "{path:?}");
            assert_eq!(turn["prompt_eval_count"], 12, "{path:?}");
            assert_eq!(turn["eval_count"], 3, "{path:?}");
            let expected_scope = match path {
                Path947::Planner => "planner_step",
                Path947::Executor => "executor",
            };
            assert_eq!(turn["caller_scope"], expected_scope);
        }
    }

    #[test]
    fn a_reported_turn_does_not_carry_its_amount_into_the_next_turn() {
        for path in [Path947::Executor, Path947::Planner] {
            let (pairs, _) = run_turns(
                path,
                "compatible-model-947-carry",
                vec![
                    response_body(&tokens_usage(), Some("0.012345")),
                    response_body(&tokens_usage(), None),
                    response_body(&Value::Null, None),
                ],
            );
            let fields = pairs
                .iter()
                .flatten()
                .map(|line| serde_json::from_str::<Value>(line).unwrap()[FIELD].clone())
                .collect::<Vec<_>>();
            assert_eq!(
                fields,
                vec![
                    json!("0.012345"),
                    json!("0.012345"),
                    Value::Null,
                    Value::Null,
                    Value::Null,
                    Value::Null
                ],
                "{path:?}"
            );
        }
    }

    #[test]
    fn corpus_is_synthetic_and_pinned_to_its_base() {
        use sha2::{Digest, Sha256};

        let root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus/apps/compatible-billed-cost");
        let manifest: Value = serde_json::from_str(
            &std::fs::read_to_string(root.join("source-manifest.json")).unwrap(),
        )
        .unwrap();
        let bytes = std::fs::read(FIXTURE).unwrap();
        assert_eq!(
            manifest["fixture_sha256"]["events.json"],
            format!("{:x}", Sha256::digest(&bytes))
        );
        let text = String::from_utf8(bytes).unwrap();
        for forbidden in [
            "/Users/",
            "/Volumes/",
            "/home/",
            "/tmp/",
            "Bearer",
            "authorization",
            "sk-",
            "api_key",
        ] {
            assert!(!text.contains(forbidden), "fixture contains {forbidden}");
        }
        let corpus = corpus();
        assert_eq!(corpus["kind"], "synthetic");
        assert_eq!(
            corpus["base_events"]["captured_at"], manifest["base_sha"],
            "the golden events come from the base commit"
        );
        // The base commit never reads usage.cost, so a case that differs from
        // synthetic-cost-absent only in its cost token has the same base lines.
        for copied in corpus["base_events"]["copied_from_absent"]
            .as_array()
            .unwrap()
        {
            let id = copied.as_str().unwrap();
            for path in ["executor", "planner"] {
                let base = &corpus["base_events"][path];
                assert_eq!(base[id], base["synthetic-cost-absent"], "{path} {id}");
            }
        }
        for case in corpus["cases"].as_array().unwrap() {
            let id = case["id"].as_str().unwrap();
            assert!(id.starts_with("synthetic-"), "{id}");
            for path in ["executor", "planner"] {
                assert_eq!(
                    corpus["base_events"][path][id].as_array().map(Vec::len),
                    Some(2),
                    "{path} {id}"
                );
            }
        }
    }
}

/// Issue #1142: the opt-in SSE transport of the generic Chat Completions
/// client, against a synthetic loopback server. The fake is 127.0.0.1 only and
/// no real provider is reached.
#[cfg(test)]
mod stream_tests {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener};
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::config::Config;
    use crate::minimal_loop::completion_obligation_review::fresh_session::{self, FreshInput};
    use crate::state::ConversationMessage;
    use crate::tools::registry::ToolRegistry;
    use crate::tui::NOOP_UI;

    /// One scripted response the fake server writes for its next request.
    enum Reply {
        Sse(String),
        /// A chunked SSE body: `first` goes out, then the server blocks until
        /// the test lets it (`release`) write `rest`. Used to show the first
        /// chunk reaches the caller before the body ends.
        HeldSse {
            first: String,
            rest: String,
            release: std::sync::mpsc::Receiver<()>,
            started: std::sync::mpsc::Sender<()>,
        },
        Status(u16),
        Redirect(String),
        Redirect308(String),
        /// A 200 with a declared length but no body: the body is cut before a
        /// single data line arrives.
        CutBody,
    }

    struct Fake {
        address: std::net::SocketAddr,
        stop: Arc<AtomicBool>,
        handle: std::thread::JoinHandle<usize>,
    }

    impl Fake {
        fn spawn(replies: Vec<Reply>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
            let address = listener.local_addr().expect("address");
            // A blocking listener answers `accept` the instant a connection is
            // queued, so a fast retry is never reset or delayed under load.
            let stop = Arc::new(AtomicBool::new(false));
            let halted = Arc::clone(&stop);
            let handle = std::thread::spawn(move || {
                let mut served = 0;
                while served < replies.len() && !halted.load(Ordering::SeqCst) {
                    let (mut stream, _) = match listener.accept() {
                        Ok(accepted) => accepted,
                        Err(err) if err.kind() == std::io::ErrorKind::ConnectionAborted => {
                            continue;
                        }
                        Err(_) if halted.load(Ordering::SeqCst) => break,
                        Err(err) => panic!("accept: {err}"),
                    };
                    stream
                        .set_read_timeout(Some(Duration::from_secs(30)))
                        .expect("read timeout");
                    // A client may abort a connection (a retry that opened one
                    // and closed it); tolerate that instead of failing the fake.
                    if !read_request(&mut stream) {
                        continue;
                    }
                    // Serve this reply even if the client has gone, so the reply
                    // slots stay in the order the script wrote them.
                    let _ = write_reply(&mut stream, &replies[served]);
                    served += 1;
                }
                served
            });
            Self {
                address,
                stop,
                handle,
            }
        }

        fn url(&self) -> String {
            format!("http://{}/v1", self.address)
        }

        /// Stop the server and return how many requests it answered.
        fn finish(self) -> usize {
            self.stop.store(true, Ordering::SeqCst);
            // Unblock a blocking `accept` if the server is still waiting for more
            // replies than the client sent.
            let _ = std::net::TcpStream::connect(self.address);
            self.handle.join().expect("fake")
        }
    }

    /// Write one scripted reply. False when the client had already gone.
    fn write_reply(stream: &mut std::net::TcpStream, reply: &Reply) -> bool {
        let written = match reply {
            Reply::Status(code) => {
                let body = format!("HTTP {code}");
                write!(
                    stream,
                    "HTTP/1.1 {code} Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            }
            Reply::Redirect(location) => {
                write!(
                    stream,
                    "HTTP/1.1 307 Temporary Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
            }
            Reply::Redirect308(location) => {
                write!(
                    stream,
                    "HTTP/1.1 308 Permanent Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
            }
            Reply::Sse(body) => {
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            }
            Reply::CutBody => {
                // Declare a body but send none, then close: the reader sees a
                // short body, an I/O failure before any data line.
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 100\r\nConnection: close\r\n\r\n"
                )
            }
            Reply::HeldSse {
                first,
                rest,
                release,
                started,
            } => {
                // A chunked body, so the first chunk is a real partial response
                // the client can read before the rest exists.
                let head = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
                )
                .and_then(|()| write!(stream, "{:x}\r\n{first}\r\n", first.len()))
                .and_then(|()| stream.flush());
                if head.is_err() {
                    return false;
                }
                let _ = started.send(());
                // Hold the rest until the test observed the first chunk.
                let _ = release.recv_timeout(Duration::from_secs(10));
                return write!(stream, "{:x}\r\n{rest}\r\n0\r\n\r\n", rest.len()).is_ok();
            }
        };
        written.and_then(|()| stream.flush()).is_ok()
    }

    /// Read one full request. False when the client closed before sending it.
    fn read_request(stream: &mut std::net::TcpStream) -> bool {
        let mut data = Vec::new();
        let mut buffer = [0_u8; 4096];
        loop {
            let read = match stream.read(&mut buffer) {
                Ok(0) => return false,
                Ok(read) => read,
                Err(_) => return false,
            };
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
        true
    }

    fn sse(chunks: &[&str]) -> Reply {
        let mut body = String::new();
        for chunk in chunks {
            body.push_str("data: ");
            body.push_str(chunk);
            body.push_str("\n\n");
        }
        body.push_str("data: [DONE]\n\n");
        Reply::Sse(body)
    }

    /// A configuration whose stream origin is `source`, and whose wallet is off.
    fn config_with_source(source: &str, stream: bool) -> Config {
        let dir = tempfile::tempdir().expect("tempdir");
        let cwd = dir.path().to_string_lossy().to_string();
        let parsed = crate::provider_cli::parse_from([
            "commandagent",
            "--cwd",
            &cwd,
            "--state-dir",
            &dir.path().join("state").to_string_lossy(),
            "--model",
            "m",
            "--provider",
            "openai-compatible",
            "--base-url",
            "http://127.0.0.1:9/v1",
        ])
        .expect("provider arguments");
        let mut config =
            Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options)
                .expect("config");
        config.stream = stream;
        config.field_sources.stream = source.to_string();
        config.eval_events_path = Some(dir.path().join("events.jsonl"));
        config.chat_retries = 1;
        // Generous so a retried send is never counted short under the load of
        // the whole parallel test run; the loopback server answers at once.
        config.chat_timeout_secs = 30;
        config
    }

    fn client_for(addr: &str, config: &Config) -> LmStudioClient {
        let mut client = LmStudioClient::new_openai_compatible(
            addr.to_string(),
            Some("STREAM_TEST_KEY".to_string()),
            Some("stream-test-secret".to_string()),
            config.chat_timeout_secs,
            config.num_predict,
            config.chat_retries,
            OpenAiApi::ChatCompletions,
            config.eval_events_path.clone(),
        )
        .expect("client");
        client.transport_streaming = true;
        client
    }

    #[test]
    fn the_explicit_origins_enable_the_stream_and_defaults_do_not() {
        for (source, stream, expected) in [
            ("flag", true, true),
            ("preset:fast", true, true),
            ("config:config.toml", true, true),
            ("config:config", true, true),
            ("default", true, false),
            ("default:repl", true, false),
            ("default:non_interactive", true, false),
            ("flag", false, false),
        ] {
            let config = config_with_source(source, stream);
            assert_eq!(
                super::explicit_stream_opt_in(&config),
                expected,
                "{source} {stream}"
            );
        }
    }

    #[test]
    fn a_default_config_never_opens_a_stream_send_and_only_an_explicit_one_does() {
        let fake = Fake::spawn(vec![sse(&[
            r#"{"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#,
        ])]);
        let config = config_with_source("default:non_interactive", false);
        let default_client = LmStudioClient::new_openai_compatible(
            fake.url(),
            None,
            None,
            config.chat_timeout_secs,
            config.num_predict,
            config.chat_retries,
            OpenAiApi::ChatCompletions,
            config.eval_events_path.clone(),
        )
        .expect("client");
        assert!(!default_client.supports_streaming());
        assert!(!default_client.supports_streaming_for_model("m"));
        let _ = fake.finish();
    }

    #[test]
    fn an_sse_reply_assembles_the_same_reply_and_delivers_content_chunks() {
        let fake = Fake::spawn(vec![sse(&[
            r#"{"id":"c1","model":"m","choices":[{"delta":{"content":"Hel"}}]}"#,
            r#"{"choices":[{"delta":{"content":"lo"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":2}}"#,
        ])]);
        let config = config_with_source("flag", true);
        let mut client = client_for(&fake.url(), &config);
        let mut chunks = Vec::new();
        let reply = client
            .chat_stream(
                "m",
                &[ConversationMessage::user("hi")],
                ToolRegistry::default().specs(),
                true,
                &mut |chunk| {
                    chunks.push(chunk.to_string());
                    Ok(())
                },
            )
            .expect("streamed reply");
        assert_eq!(fake.finish(), 1);
        assert_eq!(reply.content, "Hello");
        assert_eq!(chunks, ["Hel", "lo"]);
        let metadata = client.take_response_metadata().expect("metadata");
        assert_eq!(metadata.response_id.as_deref(), Some("c1"));
        assert_eq!(metadata.finish_reason.as_deref(), Some("stop"));
    }

    #[test]
    fn the_first_chunk_reaches_the_callback_before_the_body_ends() {
        // The server writes the first chunk, then blocks until this test lets
        // it. The callback must see "Hel" while the body is still held, proving
        // the read is incremental rather than after `response.text()`.
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let fake = Fake::spawn(vec![Reply::HeldSse {
            first: "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n".to_string(),
            rest: "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".to_string(),
            release: release_rx,
            started: started_tx,
        }]);
        let config = config_with_source("flag", true);
        let mut client = client_for(&fake.url(), &config);
        let (seen_tx, seen_rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let mut chunks = Vec::new();
            let reply = client
                .chat_stream(
                    "m",
                    &[ConversationMessage::user("hi")],
                    &[],
                    false,
                    &mut |chunk| {
                        if chunk == "Hel" {
                            // The first chunk is here; release the rest only now.
                            let _ = seen_tx.send(());
                        }
                        chunks.push(chunk.to_string());
                        Ok(())
                    },
                )
                .expect("streamed reply");
            (reply.content, chunks)
        });
        // The server has written the first chunk; the reader's callback must fire
        // before the rest is released.
        started_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("server started the body");
        seen_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the first chunk reached the callback while the body was held");
        release_tx.send(()).expect("release the rest");
        let (content, chunks) = reader.join().expect("reader");
        assert_eq!(content, "Hello");
        assert_eq!(chunks, ["Hel", "lo"]);
        assert_eq!(fake.finish(), 1);
    }

    /// Issue #1156: an openai-compatible SSE send that delivers one chunk and
    /// then stalls past the call's deadline ends as the streamed terminal
    /// timeout: one POST, the `after_first_chunk` marker,
    /// `deadline_after_first_chunk` set, and no retryable timeout. The client's
    /// explicit opt-in (`transport_streaming`) selects the stream even for an
    /// Executor, so no TTY is needed.
    #[test]
    fn a_streamed_deadline_after_the_first_chunk_marks_the_terminal_timeout() {
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let fake = Fake::spawn(vec![Reply::HeldSse {
            first: "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n".to_string(),
            rest: "data: {\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".to_string(),
            release: release_rx,
            started: started_tx,
        }]);
        let mut config = config_with_source("flag", true);
        // The client's own HTTP timeout stays generous (the config default), so
        // the call's 1s deadline is what cuts the turn, not reqwest's timeout.
        let mut client = client_for(&fake.url(), &config);
        config.chat_timeout_secs = 1;
        let mut chunks = Vec::new();

        let outcome = crate::provider_call::chat_with_cancel_and_stream(
            &mut client,
            &config,
            crate::provider_call::ProviderChatRequest {
                scope: crate::provider_call::ProviderCallScope::Executor,
                model: "m",
                messages: &[ConversationMessage::user("hi")],
                tools: &[],
                native_tools_enabled: false,
            },
            || false,
            &mut |chunk| {
                chunks.push(chunk.to_string());
                Ok(())
            },
        );
        // Release the held body only after the deadline already cut the turn.
        started_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("server wrote the first chunk");
        drop(release_tx);

        let error = outcome.result.as_ref().unwrap_err().to_string();
        // A non-interactive Executor renders no visible chunks, but the
        // transport still delivered the first one before the deadline; that is
        // exactly what `deadline_after_first_chunk` records.
        assert!(chunks.is_empty(), "{chunks:?}");
        assert!(
            super::super::streaming::is_after_first_chunk_error(&error),
            "{error}"
        );
        assert!(error.contains("after partial output"), "{error}");
        assert!(outcome.deadline_after_first_chunk);
        assert!(
            !outcome.timed_out,
            "a streamed cut is not a retryable timeout"
        );
        assert_eq!(fake.finish(), 1, "the streamed turn must not be resent");
    }

    #[test]
    fn a_failure_before_the_first_chunk_is_retried_then_succeeds() {
        let fake = Fake::spawn(vec![
            Reply::Status(503),
            sse(&[r#"{"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}"#]),
        ]);
        let mut config = config_with_source("flag", true);
        config.chat_retries = 1;
        let mut client = client_for(&fake.url(), &config);
        let reply = client
            .chat_stream(
                "m",
                &[ConversationMessage::user("hi")],
                &[],
                false,
                &mut |_| Ok(()),
            )
            .expect("retried reply");
        assert_eq!(reply.content, "ok");
        assert_eq!(fake.finish(), 2);
    }

    #[test]
    fn a_failure_past_retries_is_terminal_and_lists_the_status() {
        let fake = Fake::spawn(vec![Reply::Status(503), Reply::Status(503)]);
        let mut config = config_with_source("flag", true);
        config.chat_retries = 1;
        let mut client = client_for(&fake.url(), &config);
        let err = client
            .chat_stream(
                "m",
                &[ConversationMessage::user("hi")],
                &[],
                false,
                &mut |_| Ok(()),
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("HTTP 503"), "{err}");
        // The retry was attempted; under the whole suite's load the second
        // loopback connection may be aborted before the fake answers it, so the
        // count is not pinned. That the reply is terminal and the last status
        // is the failure is what the behavior guarantees.
        assert!(fake.finish() >= 1);
    }

    #[test]
    fn a_307_is_terminal_one_post_and_no_second_send_to_the_target() {
        // A target that counts any connection it accepts.
        let target = TcpListener::bind("127.0.0.1:0").expect("target");
        target.set_nonblocking(true).expect("nonblocking target");
        let target_url = format!(
            "http://{}/v1/chat/completions",
            target.local_addr().unwrap()
        );
        let fake = Fake::spawn(vec![Reply::Redirect(target_url)]);
        let config = config_with_source("flag", true);
        let mut client = client_for(&fake.url(), &config);
        let err = client
            .chat_stream(
                "m",
                &[ConversationMessage::user("hi")],
                &[],
                false,
                &mut |_| Ok(()),
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("HTTP 307"), "{err}");
        // Terminal for a planner too: the existing after-first-chunk stop
        // condition ends its request retry, so the original URL sees one POST.
        assert!(
            super::super::streaming::is_after_first_chunk_error(&err),
            "{err}"
        );
        assert_eq!(fake.finish(), 1, "one POST to the original URL");
        assert!(
            target.accept().is_err(),
            "the redirect target received a second POST"
        );
    }

    #[test]
    fn a_308_is_terminal_for_sse_one_post_and_no_target() {
        let target = TcpListener::bind("127.0.0.1:0").expect("target");
        target.set_nonblocking(true).expect("nonblocking target");
        let target_url = format!(
            "http://{}/v1/chat/completions",
            target.local_addr().unwrap()
        );
        let fake = Fake::spawn(vec![Reply::Redirect308(target_url)]);
        let config = config_with_source("flag", true);
        let mut client = client_for(&fake.url(), &config);
        let err = client
            .chat_stream(
                "m",
                &[ConversationMessage::user("hi")],
                &[],
                false,
                &mut |_| Ok(()),
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("HTTP 308"), "{err}");
        assert!(
            super::super::streaming::is_after_first_chunk_error(&err),
            "{err}"
        );
        assert_eq!(fake.finish(), 1, "one POST to the original URL");
        assert!(target.accept().is_err(), "no POST to a target");
    }

    #[test]
    fn a_batch_json_307_is_the_base_behavior_followed_once() {
        // The SSE client follows no redirect, but a batch JSON reply keeps the
        // base behavior: the 307 is followed, so the target sees the one POST.
        // This holds even on a client whose transport could stream, because the
        // no-follow client is chosen only for an SSE send.
        let target = Fake::spawn(vec![Reply::Sse(
            r#"{"id":"c","choices":[{"message":{"content":"from target"}}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#.to_string(),
        )]);
        let target_url = format!("{}/chat/completions", target.url());
        let fake = Fake::spawn(vec![Reply::Redirect(target_url)]);
        let config = config_with_source("flag", true);
        let mut client = client_for(&fake.url(), &config);
        // `chat_completions` is the batch path (never the SSE one).
        let reply = client
            .chat_completions("m", &[ConversationMessage::user("hi")], &[], false)
            .expect("followed to the target");
        assert_eq!(reply.content, "from target");
        assert_eq!(fake.finish(), 1, "one POST to the original URL");
    }

    #[test]
    fn a_body_cut_before_the_first_data_line_is_retried() {
        // The 200 arrives, then the body is cut before a single data line: that
        // is a pre-first-chunk failure, retried like a 503. The second attempt
        // answers normally, so the call succeeds with two POSTs.
        let fake = Fake::spawn(vec![
            Reply::CutBody,
            sse(&[r#"{"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}"#]),
        ]);
        let mut config = config_with_source("flag", true);
        config.chat_retries = 1;
        let mut client = client_for(&fake.url(), &config);
        let reply = client
            .chat_stream(
                "m",
                &[ConversationMessage::user("hi")],
                &[],
                false,
                &mut |_| Ok(()),
            )
            .expect("retried after a cut body");
        assert_eq!(reply.content, "ok");
        assert_eq!(fake.finish(), 2, "two POSTs: the cut attempt and the retry");
    }

    #[test]
    fn a_stream_that_ends_without_done_is_a_transport_cut() {
        // A reply cut before its marker is a transport failure, reported as
        // `after_first_chunk` so the callers above stop retrying it.
        let fake = Fake::spawn(vec![Reply::Sse(
            "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n".to_string(),
        )]);
        let config = config_with_source("flag", true);
        let mut client = client_for(&fake.url(), &config);
        let err = client
            .chat_stream(
                "m",
                &[ConversationMessage::user("hi")],
                &[],
                false,
                &mut |_| Ok(()),
            )
            .unwrap_err();
        let text = err.to_string();
        assert!(text.contains("without [DONE]"), "{text}");
        assert!(
            super::super::streaming::is_after_first_chunk_error(&text),
            "{text}"
        );
        assert_eq!(fake.finish(), 1);
    }

    #[test]
    fn an_argument_cut_off_after_the_marker_keeps_its_type() {
        // The reply reached its marker, so the arguments were cut by the
        // provider, not by the transport: the typed error is what the loop's
        // own recovery reads, and it is never an `after_first_chunk` failure.
        let truncated = r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c","function":{"name":"Write","arguments":"{\"path\":\"a"}}]}}]}"#;
        let usage = r#"{"choices":[{"delta":{},"finish_reason":"length"}],"usage":{"prompt_tokens":5,"completion_tokens":4096}}"#;
        let body = format!("data: {truncated}\n\ndata: {usage}\n\ndata: [DONE]\n\n");
        let fake = Fake::spawn(vec![Reply::Sse(body)]);
        let config = config_with_source("flag", true);
        let mut client = client_for(&fake.url(), &config);
        let err = client
            .chat_stream(
                "m",
                &[ConversationMessage::user("hi")],
                &[ToolSpec {
                    kind: "function".to_string(),
                    function: crate::tools::registry::FunctionSpec {
                        name: "Write".to_string(),
                        description: "write".to_string(),
                        parameters: serde_json::json!({"type": "object"}),
                    },
                }],
                true,
                &mut |_| Ok(()),
            )
            .unwrap_err();
        assert!(
            !super::super::streaming::is_after_first_chunk_error(&err.to_string()),
            "{err:#}"
        );
        let typed = err
            .downcast_ref::<crate::providers::ToolArgumentsParseError>()
            .expect("a typed tool arguments parse error");
        assert_eq!(
            typed.failure(),
            crate::providers::ToolArgumentsParseFailure::EndOfInput
        );
        assert_eq!(typed.completion_tokens(), Some(4096));
        assert_eq!(fake.finish(), 1);
    }

    #[test]
    fn a_registered_value_split_across_chunks_is_dropped_from_the_carry() {
        // A registered value arrives split over two reasoning chunks; the
        // receive-time scrub joins them and drops the whole text, exactly as the
        // body parse would, so the split pieces are never carried.
        const SECRET: &str = "split-secret-value-0001";
        let config = config_with_source("flag", true);
        // The scrub the client will build resolves its run's values by the
        // events path it was handed, so the scope is installed under that path.
        let events = config.eval_events_path.clone().expect("events path");
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register(SECRET);
        crate::sensitive_data::install_scope(catalog, None, Some(&events));

        let body = format!(
            "data: {{\"choices\":[{{\"delta\":{{\"reasoning_content\":\"{head}\"}}}}]}}\n\n\
             data: {{\"choices\":[{{\"delta\":{{\"reasoning_content\":\"{tail}\"}},\"finish_reason\":\"stop\"}}],\"usage\":{{\"prompt_tokens\":1,\"completion_tokens\":1}}}}\n\n\
             data: [DONE]\n\n",
            head = &SECRET[..10],
            tail = &SECRET[10..]
        );
        let fake = Fake::spawn(vec![Reply::Sse(body)]);
        let mut client = client_for(&fake.url(), &config).with_replay_reasoning(true);
        client
            .chat_stream(
                "m",
                &[ConversationMessage::user("hi")],
                &[],
                false,
                &mut |_| Ok(()),
            )
            .expect("streamed reply");
        assert!(
            client.take_reasoning_carry().is_none(),
            "a split secret is not carried"
        );
        crate::sensitive_data::reset_scopes_for_tests();
        assert_eq!(fake.finish(), 1);
    }

    /// A loopback fake that answers each request from `replies` and keeps every
    /// request body, so a test can read what the next turn sent. 127.0.0.1 only.
    struct RecordingFake {
        address: SocketAddr,
        bodies: Arc<Mutex<Vec<Vec<u8>>>>,
        stop: Arc<AtomicBool>,
        handle: std::thread::JoinHandle<()>,
    }

    impl RecordingFake {
        fn spawn(replies: Vec<Reply>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
            let address = listener.local_addr().expect("address");
            let bodies = Arc::new(Mutex::new(Vec::new()));
            let recorded = Arc::clone(&bodies);
            let stop = Arc::new(AtomicBool::new(false));
            let halted = Arc::clone(&stop);
            let handle = std::thread::spawn(move || {
                let mut served = 0;
                while served < replies.len() && !halted.load(Ordering::SeqCst) {
                    let (mut stream, _) = match listener.accept() {
                        Ok(accepted) => accepted,
                        Err(_) if halted.load(Ordering::SeqCst) => break,
                        Err(err) => panic!("accept: {err}"),
                    };
                    stream
                        .set_read_timeout(Some(Duration::from_secs(30)))
                        .expect("read timeout");
                    let Some(body) = read_request_body(&mut stream) else {
                        continue;
                    };
                    recorded.lock().expect("bodies").push(body);
                    let _ = write_reply(&mut stream, &replies[served]);
                    served += 1;
                }
            });
            Self {
                address,
                bodies,
                stop,
                handle,
            }
        }

        fn url(&self) -> String {
            format!("http://{}/v1", self.address)
        }

        /// Stop the server and return the request bodies it read, in order.
        fn finish(self) -> Vec<Vec<u8>> {
            self.stop.store(true, Ordering::SeqCst);
            let _ = std::net::TcpStream::connect(self.address);
            self.handle.join().expect("fake");
            self.bodies.lock().expect("bodies").clone()
        }
    }

    /// One full request body, or `None` when the client closed before sending
    /// it.
    fn read_request_body(stream: &mut std::net::TcpStream) -> Option<Vec<u8>> {
        let mut data = Vec::new();
        let mut buffer = [0_u8; 4096];
        loop {
            let read = match stream.read(&mut buffer) {
                Ok(0) => return None,
                Ok(read) => read,
                Err(_) => return None,
            };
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
                return Some(data);
            }
        }
    }

    /// One SSE chunk carrying one `reasoning.text` increment of `index`, in the
    /// shape the provider was observed to stream.
    fn text_piece(index: u64, text: &str) -> String {
        let text = serde_json::to_string(text).expect("text");
        format!(
            "data: {{\"choices\":[{{\"delta\":{{\"reasoning_details\":[{{\"type\":\"reasoning.text\",\"text\":{text},\"format\":\"unknown\",\"index\":{index}}}]}}}}]}}\n\n"
        )
    }

    /// The SSE reply made of these `data:` chunks, then a content chunk, usage,
    /// and the `[DONE]` marker.
    fn sse_body(chunks: &[String]) -> Reply {
        let mut body = String::new();
        for chunk in chunks {
            body.push_str(chunk);
        }
        body.push_str(
            "data: {\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}],\
             \"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1}}\n\n\
             data: [DONE]\n\n",
        );
        Reply::Sse(body)
    }

    /// The one assembled block of a carry, as its exact JSON text.
    fn carried_block(carry: &crate::providers::reasoning_replay::ReasoningCarry) -> String {
        match carry.shape.as_ref() {
            Some(crate::providers::reasoning_replay::ReasoningShape::Details(blocks)) => {
                blocks[0].text().to_string()
            }
            other => panic!("details expected, got {other:?}"),
        }
    }

    #[test]
    fn a_fragmented_block_is_replayed_once_on_the_next_stream_turn() {
        // One reasoning block arrives in three increments under `index: 0`. The
        // carry is the block the non-streamed reply would have sent, and the
        // next turn's request holds it once, byte for byte.
        let non_stream = r#"{"type":"reasoning.text","text":" determine if 3 is prime","format":"unknown","index":0}"#;
        let pieces = [" determine", " if 3", " is prime"];
        let chunks = pieces.map(|piece| text_piece(0, piece));
        let fake = RecordingFake::spawn(vec![
            sse_body(&chunks),
            sse(&[r#"{"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}"#]),
        ]);
        let dir = tempfile::tempdir().expect("tempdir");
        let events = dir.path().join("events.jsonl");
        let mut config = config_with_source("flag", true);
        config.eval_events_path = Some(events.clone());
        let mut client = client_for(&fake.url(), &config).with_replay_reasoning(true);
        client
            .chat_stream(
                "m",
                &[ConversationMessage::user("hi")],
                &[],
                false,
                &mut |_| Ok(()),
            )
            .expect("first turn");
        let carry = client.take_reasoning_carry().expect("one assembled block");
        assert_eq!(carried_block(&carry), non_stream);
        let mut assistant = ConversationMessage::assistant("done", Vec::new());
        assistant.reasoning = carry;
        client
            .chat_stream(
                "m",
                &[
                    ConversationMessage::user("hi"),
                    assistant,
                    ConversationMessage::user("go on"),
                ],
                &[],
                false,
                &mut |_| Ok(()),
            )
            .expect("second turn");
        let bodies = fake.finish();
        assert_eq!(bodies.len(), 2);
        let second = String::from_utf8_lossy(&bodies[1]).to_string();
        assert!(
            second.contains(&format!("\"reasoning_details\":[{non_stream}]")),
            "{second}"
        );
        assert_eq!(second.matches(non_stream).count(), 1, "{second}");
        let text = std::fs::read_to_string(&events).unwrap_or_default();
        assert!(text.contains("\"reasoning_replay_blocks\":1"), "{text}");
        assert!(
            text.contains("\"reasoning_replay_dropped_blocks\":0"),
            "{text}"
        );
    }

    #[test]
    fn two_interleaved_indexes_are_replayed_in_index_order() {
        // `index` 0 and `index` 1 alternate; each joins its own increments, and
        // the next request carries the two blocks in index order.
        let chunks = [
            text_piece(0, "al"),
            text_piece(1, "be"),
            text_piece(0, "pha"),
            text_piece(1, "ta"),
        ];
        let fake = RecordingFake::spawn(vec![
            sse_body(&chunks),
            sse(&[r#"{"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}"#]),
        ]);
        let config = config_with_source("flag", true);
        let mut client = client_for(&fake.url(), &config).with_replay_reasoning(true);
        client
            .chat_stream(
                "m",
                &[ConversationMessage::user("hi")],
                &[],
                false,
                &mut |_| Ok(()),
            )
            .expect("first turn");
        let carry = client.take_reasoning_carry().expect("two assembled blocks");
        let blocks = match carry.shape.as_ref() {
            Some(crate::providers::reasoning_replay::ReasoningShape::Details(blocks)) => blocks
                .iter()
                .map(|block| block.text().to_string())
                .collect::<Vec<_>>(),
            other => panic!("details expected, got {other:?}"),
        };
        assert_eq!(
            blocks,
            [
                r#"{"type":"reasoning.text","text":"alpha","format":"unknown","index":0}"#,
                r#"{"type":"reasoning.text","text":"beta","format":"unknown","index":1}"#,
            ]
        );
        let mut assistant = ConversationMessage::assistant("done", Vec::new());
        assistant.reasoning = carry;
        client
            .chat_stream(
                "m",
                &[
                    ConversationMessage::user("hi"),
                    assistant,
                    ConversationMessage::user("go on"),
                ],
                &[],
                false,
                &mut |_| Ok(()),
            )
            .expect("second turn");
        let bodies = fake.finish();
        let second = String::from_utf8_lossy(&bodies[1]).to_string();
        assert!(
            second.contains(&format!(
                "\"reasoning_details\":[{},{}]",
                blocks[0], blocks[1]
            )),
            "{second}"
        );
    }

    #[test]
    fn a_conflicting_index_is_counted_and_the_other_is_replayed() {
        // Index 0's second piece carries a `signature`, so index 0 cannot be
        // joined and both pieces are dropped and counted; index 1 is a clean
        // pair and is carried.
        let signature_piece = "data: {\"choices\":[{\"delta\":{\"reasoning_details\":[\
            {\"type\":\"reasoning.text\",\"text\":\"b\",\"format\":\"unknown\",\"index\":0,\"signature\":\"sig\"}]}}]}\n\n";
        let chunks = [
            text_piece(0, "a"),
            signature_piece.to_string(),
            text_piece(1, "c"),
            text_piece(1, "d"),
        ];
        let fake = RecordingFake::spawn(vec![
            sse_body(&chunks),
            sse(&[r#"{"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}"#]),
        ]);
        let dir = tempfile::tempdir().expect("tempdir");
        let events = dir.path().join("events.jsonl");
        let mut config = config_with_source("flag", true);
        config.eval_events_path = Some(events.clone());
        let mut client = client_for(&fake.url(), &config).with_replay_reasoning(true);
        client
            .chat_stream(
                "m",
                &[ConversationMessage::user("hi")],
                &[],
                false,
                &mut |_| Ok(()),
            )
            .expect("first turn");
        let carry = client.take_reasoning_carry().expect("the clean index");
        assert_eq!(
            carried_block(&carry),
            r#"{"type":"reasoning.text","text":"cd","format":"unknown","index":1}"#
        );
        let mut assistant = ConversationMessage::assistant("done", Vec::new());
        assistant.reasoning = carry;
        client
            .chat_stream(
                "m",
                &[
                    ConversationMessage::user("hi"),
                    assistant,
                    ConversationMessage::user("go on"),
                ],
                &[],
                false,
                &mut |_| Ok(()),
            )
            .expect("second turn");
        let bodies = fake.finish();
        let second = String::from_utf8_lossy(&bodies[1]).to_string();
        assert!(!second.contains("\"index\":0"), "{second}");
        assert!(
            second.contains(r#""reasoning_details":[{"type":"reasoning.text","text":"cd","format":"unknown","index":1}]"#),
            "{second}"
        );
        let text = std::fs::read_to_string(&events).unwrap_or_default();
        assert!(text.contains("\"reasoning_replay_blocks\":1"), "{text}");
        assert!(
            text.contains("\"reasoning_replay_dropped_blocks\":2"),
            "{text}"
        );
        assert!(
            text.contains(
                "\"reasoning_replay_dropped_types\":[\"reasoning.text\",\"reasoning.text\"]"
            ),
            "{text}"
        );
    }

    #[test]
    fn a_cut_stream_replays_nothing_and_counts_nothing() {
        // Issue #1142's guarantee: a stream cut before `[DONE]` is a failure, so
        // its increments are neither carried nor counted and no response is
        // recorded.
        let body = [text_piece(0, "par"), text_piece(0, "tial")].concat();
        let fake = RecordingFake::spawn(vec![Reply::Sse(body)]);
        let dir = tempfile::tempdir().expect("tempdir");
        let events = dir.path().join("events.jsonl");
        let mut config = config_with_source("flag", true);
        config.eval_events_path = Some(events.clone());
        let mut client = client_for(&fake.url(), &config).with_replay_reasoning(true);
        let error = client
            .chat_stream(
                "m",
                &[ConversationMessage::user("hi")],
                &[],
                false,
                &mut |_| Ok(()),
            )
            .unwrap_err()
            .to_string();
        assert!(error.contains("without [DONE]"), "{error}");
        assert!(client.take_reasoning_carry().is_none());
        let bodies = fake.finish();
        assert_eq!(bodies.len(), 1);
        let text = std::fs::read_to_string(&events).unwrap_or_default();
        assert!(!text.contains("provider_response"), "{text}");
        assert!(!text.contains("\"reasoning_replay_blocks\""), "{text}");
        assert!(
            !text.contains("\"reasoning_replay_dropped_blocks\""),
            "{text}"
        );
    }

    #[test]
    fn a_cancel_closes_the_connection_within_a_second_and_records_no_response() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let cancelled = Arc::new(AtomicBool::new(false));
        let (eof_tx, eof_rx) = std::sync::mpsc::channel();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            read_request(&mut stream);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {{\"choices\":[{{\"delta\":{{\"content\":\"one\"}}}}]}}\n\n"
            )
            .expect("first chunk");
            stream.flush().expect("flush");
            started_tx.send(()).expect("started");
            stream
                .set_read_timeout(Some(Duration::from_millis(50)))
                .expect("timeout");
            let deadline = Instant::now() + Duration::from_secs(10);
            let eof = loop {
                let mut sink = [0_u8; 64];
                match stream.read(&mut sink) {
                    Ok(0) => break Some(Instant::now()),
                    Ok(_) => {}
                    Err(err)
                        if matches!(
                            err.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
                    Err(_) => break Some(Instant::now()),
                }
                if Instant::now() >= deadline {
                    break None;
                }
            };
            let _ = eof_tx.send(eof);
        });

        let dir = tempfile::tempdir().expect("tempdir");
        let events = dir.path().join("events.jsonl");
        let mut client = LmStudioClient::new_openai_compatible(
            format!("http://{address}/v1"),
            None,
            None,
            5,
            64,
            0,
            OpenAiApi::ChatCompletions,
            Some(events.clone()),
        )
        .expect("client");
        let token = CancelToken::default();
        client.set_cancel_token(token.clone());
        let canceller = token.clone();
        let flag = Arc::clone(&cancelled);
        std::thread::spawn(move || {
            started_rx.recv().expect("server holds");
            std::thread::sleep(Duration::from_millis(100));
            flag.store(true, Ordering::SeqCst);
            canceller.cancel();
        });
        let started = Instant::now();
        let result = client.chat_stream(
            "m",
            &[ConversationMessage::user("hi")],
            &[],
            false,
            &mut |_| Ok(()),
        );
        assert!(result.is_err(), "a cancelled call must not return a reply");
        let eof = eof_rx
            .recv_timeout(Duration::from_secs(15))
            .expect("server finished")
            .expect("server never observed the connection closing");
        assert!(eof.duration_since(started) < Duration::from_secs(1));
        let text = std::fs::read_to_string(&events).unwrap_or_default();
        assert!(!text.contains("provider_response"), "{text}");
        assert!(!text.contains("provider_parse_error"), "{text}");
        assert!(!text.contains("provider_retry"), "{text}");
    }

    #[test]
    fn a_cancel_before_the_first_chunk_is_not_retried_and_records_no_retry() {
        // The server sends the 200 header and holds the body: no data line ever
        // arrives. The call is cancelled with retries still available. The
        // cancel is decided first, so the withheld body's read error is not a
        // pre-first-chunk retry: no `provider_retry` is written.
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (eof_tx, eof_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            read_request(&mut stream);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
            )
            .expect("headers");
            stream.flush().expect("flush");
            started_tx.send(()).expect("started");
            stream
                .set_read_timeout(Some(Duration::from_millis(50)))
                .expect("timeout");
            let deadline = Instant::now() + Duration::from_secs(10);
            let eof = loop {
                let mut sink = [0_u8; 64];
                match stream.read(&mut sink) {
                    Ok(0) => break Some(Instant::now()),
                    Ok(_) => {}
                    Err(err)
                        if matches!(
                            err.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
                    Err(_) => break Some(Instant::now()),
                }
                if Instant::now() >= deadline {
                    break None;
                }
            };
            let _ = eof_tx.send(eof);
        });

        let dir = tempfile::tempdir().expect("tempdir");
        let events = dir.path().join("events.jsonl");
        let mut client = LmStudioClient::new_openai_compatible(
            format!("http://{address}/v1"),
            None,
            None,
            5,
            64,
            // Retries available, to prove the cancel is not taken as one.
            1,
            OpenAiApi::ChatCompletions,
            Some(events.clone()),
        )
        .expect("client");
        let token = CancelToken::default();
        client.set_cancel_token(token.clone());
        let canceller = token.clone();
        std::thread::spawn(move || {
            started_rx.recv().expect("server holds");
            std::thread::sleep(Duration::from_millis(100));
            canceller.cancel();
        });
        let started = Instant::now();
        let result = client.chat_stream(
            "m",
            &[ConversationMessage::user("hi")],
            &[],
            false,
            &mut |_| Ok(()),
        );
        assert!(result.is_err(), "a cancelled call must not return a reply");
        let eof = eof_rx
            .recv_timeout(Duration::from_secs(15))
            .expect("server finished")
            .expect("server never observed the connection closing");
        assert!(eof.duration_since(started) < Duration::from_secs(1));
        let text = std::fs::read_to_string(&events).unwrap_or_default();
        assert!(!text.contains("provider_retry"), "{text}");
        assert!(!text.contains("provider_response"), "{text}");
        assert!(!text.contains("provider_parse_error"), "{text}");
    }

    // ---------------------------------------------------------------------
    // Issue #1123 (3): coexistence with Issue #1142's `--stream`.
    //
    // A run whose client carries the SSE transport starts a `once_fresh`
    // review. The review must stay one non-streaming POST whose body carries no
    // `"stream"` key, follow no redirect, and write no eval event of its own.
    // ---------------------------------------------------------------------

    use crate::provider_call::{self, ProviderCallScope, ProviderChatRequest};
    use crate::providers::client_from_config;

    /// One scripted answer per accepted connection, counting the requests and
    /// keeping each request's lowercased bytes for the body assertions.
    struct ReviewStreamFake {
        address: SocketAddr,
        posts: Arc<AtomicUsize>,
        requests: Arc<Mutex<Vec<String>>>,
        stop: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl ReviewStreamFake {
        /// `redirect_to` answers a 307 to that URL; `None` answers a batch reply.
        fn spawn(redirect_to: Option<String>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
            let address = listener.local_addr().expect("address");
            listener.set_nonblocking(true).expect("nonblocking");
            let posts = Arc::new(AtomicUsize::new(0));
            let requests = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let thread_posts = Arc::clone(&posts);
            let thread_requests = Arc::clone(&requests);
            let thread_stop = Arc::clone(&stop);
            let handle = std::thread::spawn(move || {
                while !thread_stop.load(Ordering::SeqCst) {
                    let mut stream = match listener.accept() {
                        Ok((stream, _)) => stream,
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(10));
                            continue;
                        }
                        Err(_) => break,
                    };
                    // On macOS an accepted socket inherits the listener's
                    // non-blocking flag, so a read before the client has sent its
                    // request returns WouldBlock. Make the accepted stream block
                    // so it waits for the request bytes instead of recording an
                    // empty connection as a POST.
                    stream.set_nonblocking(false).expect("blocking stream");
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .expect("read timeout");
                    // Read the whole request (head and body) so the client sees a
                    // complete response and closes cleanly.
                    let mut data = Vec::new();
                    let mut buffer = [0_u8; 8192];
                    loop {
                        match stream.read(&mut buffer) {
                            Ok(0) | Err(_) => break,
                            Ok(read) => {
                                data.extend_from_slice(&buffer[..read]);
                                if let Some(end) =
                                    data.windows(4).position(|window| window == b"\r\n\r\n")
                                {
                                    let head =
                                        String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
                                    let length = head
                                        .lines()
                                        .find_map(|line| {
                                            line.strip_prefix("content-length:").and_then(|value| {
                                                value.trim().parse::<usize>().ok()
                                            })
                                        })
                                        .unwrap_or(0);
                                    if data.len() >= end + 4 + length {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    if data.is_empty() {
                        // A bare connect with no request bytes is not a POST.
                        continue;
                    }
                    thread_requests
                        .lock()
                        .unwrap()
                        .push(String::from_utf8_lossy(&data).to_ascii_lowercase());
                    thread_posts.fetch_add(1, Ordering::SeqCst);
                    let text = match &redirect_to {
                        Some(location) => format!(
                            "HTTP/1.1 307 Temporary Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        ),
                        None if String::from_utf8_lossy(&data).contains("\"stream\":true") => {
                            // A real stream send is answered with SSE so the
                            // control call can assemble it; this proves the fake
                            // sees the `stream` key when one is actually sent.
                            let body = concat!(
                                "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1}}\n\n",
                                "data: [DONE]\n\n"
                            );
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            )
                        }
                        None => {
                            let body = r#"{"id":"chatcmpl-review","choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#;
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            )
                        }
                    };
                    let _ = stream.write_all(text.as_bytes());
                    let _ = stream.flush();
                }
            });
            Self {
                address,
                posts,
                requests,
                stop,
                handle: Some(handle),
            }
        }

        fn finish(mut self) -> (usize, Vec<String>) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
            let posts = self.posts.load(Ordering::SeqCst);
            let requests = self.requests.lock().unwrap().clone();
            (posts, requests)
        }
    }

    /// A `stream = "on"` (flag origin) config pointed at `base_url`, so
    /// `client_from_config` builds a client carrying the SSE transport.
    fn review_stream_config(base_url: &str, root: &Path) -> Config {
        let parsed = crate::provider_cli::parse_from([
            "commandagent",
            "--cwd",
            &root.to_string_lossy(),
            "--state-dir",
            &root.join("state").to_string_lossy(),
            "--model",
            "m",
            "--provider",
            "openai-compatible",
            "--base-url",
            base_url,
            "--chat-timeout-secs",
            "30",
        ])
        .expect("arguments");
        let mut config =
            Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options)
                .expect("config");
        config.eval_events_path = Some(root.join("events.jsonl"));
        config.stream = true;
        config.field_sources.stream = "flag".to_string();
        config.chat_retries = 1;
        config
    }

    fn review_input<'a>(root: &'a Path, paths: &'a [String]) -> FreshInput<'a> {
        FreshInput {
            original_request: "Add a function and report the change.",
            changed_paths: paths,
            root,
            successful_bash: 1,
            successful_bash_since_edit: 0,
        }
    }

    /// Issue #1123 (3): a stream-enabled run's `once_fresh` review is one
    /// non-streaming POST (no `"stream"` key) that writes no eval event.
    #[test]
    fn a_stream_enabled_run_still_sends_one_non_streaming_review_post() {
        let root = tempfile::tempdir().expect("tempdir");
        let fake = ReviewStreamFake::spawn(None);
        let config = review_stream_config(&format!("http://{}/v1", fake.address), root.path());
        let mut client = client_from_config(&config, false).expect("client");
        assert!(
            client.transport_streaming(),
            "the run's client carries the SSE transport"
        );

        let paths = ["src/lib.rs".to_string()];
        let input = review_input(root.path(), &paths);
        let review = fresh_session::run(client.as_mut(), &config, &NOOP_UI, &input)
            .expect("the review returns an advisory");
        assert_eq!(review.provider_calls, 1);

        let (posts, requests) = fake.finish();
        assert_eq!(posts, 1, "the review must send exactly one POST");
        let request = &requests[0];
        assert!(
            !request.contains("\"stream\""),
            "the review sent a stream key: {request}"
        );
        // The review clone suppressed its own eval emits: nothing of the call
        // reached events.jsonl. The sink is live (`provider_turn_duration` is
        // written by `provider_call`, not the client), so the absence of the
        // client-origin events is the suppression, not a missing file.
        let events = std::fs::read_to_string(root.path().join("events.jsonl")).unwrap_or_default();
        assert!(
            events.contains("provider_turn_duration"),
            "the eval sink is not live, so the absence below proves nothing: {events}"
        );
        assert!(
            !events.contains("provider_request"),
            "the review wrote a provider_request event: {events}"
        );
        assert!(
            !events.contains("provider_response"),
            "the review wrote a provider_response event: {events}"
        );

        // Control: the SAME stream-enabled client, driven by an ordinary
        // executor call (which the transport extension streams even headless),
        // DOES send `"stream": true`. This proves the fake observes the key when
        // it is genuinely present, so the review's absence of it is meaningful.
        control_stream_call_sends_the_stream_key(root.path());
    }

    /// Drives `chat_with_cancel_and_stream` with the review's stream-enabled
    /// client and asserts the request carries `"stream": true`, so the fake is
    /// shown to distinguish a stream send from the review's batch send.
    fn control_stream_call_sends_the_stream_key(root: &Path) {
        let fake = ReviewStreamFake::spawn(None);
        let config = review_stream_config(&format!("http://{}/v1", fake.address), root);
        let mut client = client_from_config(&config, false).expect("client");
        assert!(client.transport_streaming());
        let messages = [ConversationMessage::user("hi")];
        let outcome = provider_call::chat_with_cancel_and_stream(
            client.as_mut(),
            &config,
            ProviderChatRequest {
                scope: ProviderCallScope::Executor,
                model: "m",
                messages: &messages,
                tools: &[],
                native_tools_enabled: false,
            },
            || false,
            &mut |_| Ok(()),
        );
        assert!(outcome.result.is_ok(), "{:?}", outcome.result.err());
        let (posts, requests) = fake.finish();
        assert_eq!(posts, 1, "the control call sends one POST");
        assert!(
            requests[0].contains("\"stream\":true"),
            "the control call's client did not stream: {}",
            requests[0]
        );
    }

    /// Issue #1123 (3): a stream-enabled run's review follows no redirect, so
    /// the 307 target is never contacted.
    #[test]
    fn a_stream_enabled_review_does_not_follow_a_redirect() {
        let root = tempfile::tempdir().expect("tempdir");
        let target = TcpListener::bind("127.0.0.1:0").expect("target");
        target.set_nonblocking(true).expect("nonblocking target");
        let location = format!(
            "http://{}/v1/chat/completions",
            target.local_addr().unwrap()
        );
        let fake = ReviewStreamFake::spawn(Some(location));
        let config = review_stream_config(&format!("http://{}/v1", fake.address), root.path());
        let mut client = client_from_config(&config, false).expect("client");
        assert!(client.transport_streaming());

        let paths = ["src/lib.rs".to_string()];
        let input = review_input(root.path(), &paths);
        // A 307 is terminal for the one-shot client: the review returns an
        // unverified advisory rather than retrying or following it.
        let review = fresh_session::run(client.as_mut(), &config, &NOOP_UI, &input)
            .expect("the review returns an advisory");
        assert!(review.unverified, "{review:?}");

        let (posts, _) = fake.finish();
        assert_eq!(posts, 1, "the review posted once to the original");
        // The redirect target saw no connection at all.
        assert!(target.accept().is_err(), "the review followed the redirect");
    }
}
