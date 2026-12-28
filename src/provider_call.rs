use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use anyhow::anyhow;
use serde_json::json;

use crate::config::{Config, OllamaThink, Provider};
use crate::eval_events;
use crate::providers::guidance::default_model;
use crate::providers::streaming::CancelToken;
use crate::providers::usage_observation::CacheWriteObservation;
use crate::providers::{AssistantReply, ChatClient, ProviderResponseMetadata, ResponseTiming};
use crate::state::ConversationMessage;
use crate::structured_budget::identity::ResponseIdentity;
use crate::structured_budget::session::FinalRepairMarker;
use crate::tools::registry::ToolSpec;

pub const PROVIDER_WAIT_SLICE: Duration = Duration::from_millis(250);
pub const CLASSIFIER_NUM_PREDICT_CAP: usize = 64;
/// Measured 2026-12-27 on local thinking models with the route prompt (30 requests each):
/// a 35B-A3B thinking model answered 30/30 within 2048 tokens (median 1.8 s, max 12.8 s);
/// a 9B thinking model stayed empty for 18/30 even at 4096, so the retry does not fix that
/// case and the refusal points to classifier_disable_thinking.
pub const CLASSIFIER_LENGTH_RETRY_NUM_PREDICT_CAP: usize = 2048;
/// Time limit for the one classifier length retry (the 35B max was 12.8 s).
pub const CLASSIFIER_LENGTH_RETRY_TIMEOUT_SECS: u64 = 20;
const ABORTED_BY_USER_ERROR: &str = "aborted_by_user: interrupted by user";
const CONTEXT_UNDERCUT_PERCENT: u64 = 70;
const CONTEXT_UNDERCUT_PERSISTENCE: usize = 2;
type ProviderChunkCallback<'a> = dyn FnMut(&str) -> anyhow::Result<()> + 'a;

mod wait_clock;

#[cfg(test)]
mod test_sync;

use wait_clock::WaitClock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderCallScope {
    PlannerUltra,
    PlannerStep,
    Executor,
    Repair,
}

impl ProviderCallScope {
    pub const ALL: [Self; 4] = [
        Self::PlannerUltra,
        Self::PlannerStep,
        Self::Executor,
        Self::Repair,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::PlannerUltra => "planner_ultra",
            Self::PlannerStep => "planner_step",
            Self::Executor => "executor",
            Self::Repair => "repair",
        }
    }

    pub fn timeout_kind(self) -> &'static str {
        match self {
            Self::PlannerUltra => "planner_ultra_timeout",
            Self::PlannerStep => "phase_step_planner_timeout",
            Self::Executor | Self::Repair => "provider_turn_timeout",
        }
    }

    fn is_planner(self) -> bool {
        matches!(self, Self::PlannerUltra | Self::PlannerStep)
    }

    fn renders_stream_chunks(self) -> bool {
        !self.is_planner()
    }

    pub fn screen_label(self) -> &'static str {
        crate::tui::status_bus::provider_scope_label(self.as_str())
    }
}

thread_local! {
    /// The final-repair marker of the session, or of the call, running on this thread (Issue #976).
    static FINAL_REPAIR: std::cell::RefCell<Option<FinalRepairMarker>> =
        const { std::cell::RefCell::new(None) };
}

/// The marker on this thread: on a session's thread its session's, on a call's worker its call's.
pub(crate) fn current_final_repair() -> Option<FinalRepairMarker> {
    FINAL_REPAIR.with(|current| current.borrow().clone())
}

/// Around one session: its marker, or none for a session that is no final repair, is on the
/// thread while it runs, and the one before it is back when it ends.
#[must_use]
pub(crate) struct FinalRepairSession {
    previous: Option<FinalRepairMarker>,
}

impl Drop for FinalRepairSession {
    fn drop(&mut self) {
        let previous = self.previous.take();
        FINAL_REPAIR.with(|current| *current.borrow_mut() = previous);
    }
}

pub(crate) fn enter_final_repair(marker: Option<&FinalRepairMarker>) -> FinalRepairSession {
    FinalRepairSession {
        previous: FINAL_REPAIR.with(|current| current.replace(marker.cloned())),
    }
}

/// Puts the marker of its call on the call's worker thread, which runs that call alone.
fn install_final_repair_on_worker(marker: Option<FinalRepairMarker>) {
    FINAL_REPAIR.with(|current| *current.borrow_mut() = marker);
}

thread_local! {
    /// On a call's worker, the response a wallet settled for that call, once one did (Issue
    /// #976). On every other thread there is no place for one, and nothing is kept.
    static SETTLED: std::cell::Cell<Option<Option<ResponseIdentity>>> =
        const { std::cell::Cell::new(None) };
}

/// The send of the call this thread runs was settled as `response`. A thread that is no call's
/// worker keeps nothing, so no later call can read it.
pub(crate) fn note_settled_response(response: ResponseIdentity) {
    SETTLED.with(|settled| {
        if settled.get().is_some() {
            settled.set(Some(Some(response)));
        }
    });
}

thread_local! {
    /// On a call's worker, the cache write its reply reported, once the reply's reader saw it
    /// (Issue #1006). Apart from the response metadata, so a reply that then fails to parse still
    /// carries it to the turn's event, and a metadata of `None` stays `None`.
    static CACHE_WRITE: std::cell::Cell<Option<Option<CacheWriteObservation>>> =
        const { std::cell::Cell::new(None) };
}

/// The reply of the call this thread runs reported `observation` (or nothing valid). A thread
/// that is no call's worker keeps nothing.
pub(crate) fn note_cache_write(observation: Option<CacheWriteObservation>) {
    CACHE_WRITE.with(|slot| {
        if slot.get().is_some() {
            slot.set(Some(observation));
        }
    });
}

fn open_cache_write_on_worker() {
    CACHE_WRITE.with(|slot| slot.set(Some(None)));
}

fn take_cache_write_on_worker() -> Option<CacheWriteObservation> {
    CACHE_WRITE.with(std::cell::Cell::take).flatten()
}

/// Open this thread's cache-write record, as a call's worker does, for a test
/// that checks what a parse noted.
#[cfg(test)]
pub(crate) fn open_cache_write_on_worker_for_test() {
    open_cache_write_on_worker();
}

/// Take this thread's cache-write record, as the call's worker does, for a test.
#[cfg(test)]
pub(crate) fn take_cache_write_on_worker_for_test() -> Option<CacheWriteObservation> {
    take_cache_write_on_worker()
}

/// What `run` noted as a call's worker would, for a test of a reader outside a call.
#[cfg(test)]
pub(crate) fn noting_cache_write<R>(run: impl FnOnce() -> R) -> (R, Option<CacheWriteObservation>) {
    open_cache_write_on_worker();
    let result = run();
    (result, take_cache_write_on_worker())
}

/// Gives the call's worker a place for its response, empty.
fn open_settled_on_worker() {
    SETTLED.with(|settled| settled.set(Some(None)));
}

/// What this worker's call settled, taken on the worker that read the reply, with the reply.
fn take_settled_on_worker() -> Option<ResponseIdentity> {
    SETTLED.with(std::cell::Cell::take).flatten()
}

pub struct ProviderCallOutcome {
    pub result: anyhow::Result<AssistantReply>,
    pub elapsed: Duration,
    pub timed_out: bool,
    pub aborted_by_user: bool,
    /// Issue #1156: whether the configured deadline was reached after the
    /// stream had already delivered a chunk. Such a turn is a terminal cut (its
    /// result carries the `after_first_chunk` marker, so `turn_timed_out` is
    /// false) that is never resent, but it is still a timeout the loop reports
    /// once as terminal. False for every other outcome.
    pub(crate) deadline_after_first_chunk: bool,
    /// Issue #1192: the whole-turn cap and, when the call ended on a stream
    /// deadline, the bound that fired. The loop compares its elapsed fallback
    /// against `timeout_cap_secs` and names `fired` in the executor's timeout
    /// event and `loop_stop`, instead of reusing `chat_timeout_secs`. Defaults to
    /// the plain chat cap, so an unset turn is unchanged.
    pub(crate) stream_settlement: crate::providers::stream_deadline::Settlement,
    /// The send this very call's reply came from, when a wallet settled it (Issue #976). Only a
    /// reply that is this call's result has one: a call that gave up, failed, or was cut has none.
    pub(crate) response: Option<ResponseIdentity>,
    /// The reasoning the provider returned with this call's reply, kept so the
    /// caller that stores that reply can attach it to its assistant message
    /// (Issue #1103). Set only when the call succeeded and its reply passed the
    /// response limit; a message built any other way stays empty.
    pub reasoning: Option<crate::providers::reasoning_replay::ReasoningCarry>,
    /// Classifier-only provider length-cutoff signal (Issue #1622); never emitted
    /// in existing events.
    pub(crate) length_cutoff: bool,
}

pub struct ProviderChatRequest<'a> {
    pub scope: ProviderCallScope,
    pub model: &'a str,
    pub messages: &'a [ConversationMessage],
    pub tools: &'a [ToolSpec],
    pub native_tools_enabled: bool,
}

impl ProviderCallOutcome {
    /// Issue #1142: whether this turn is a timeout the caller may feed back and
    /// retry. A call whose stream had already delivered content and then hit
    /// the deadline is a terminal cut (its result carries the
    /// `after_first_chunk` marker), never a retryable timeout.
    pub fn turn_timed_out(&self, chat_timeout_secs: u64, elapsed: Duration) -> bool {
        (self.timed_out || elapsed >= Duration::from_secs(chat_timeout_secs))
            && !self.result.as_ref().err().is_some_and(|error| {
                crate::providers::streaming::is_after_first_chunk_error(&error.to_string())
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderCallOverrides {
    provider: Provider,
    think: Option<OllamaThink>,
    num_predict: usize,
    display_scope: Option<&'static str>,
}

impl ProviderCallOverrides {
    pub fn classifier(config: &Config) -> Self {
        Self {
            provider: config.classifier_provider,
            think: Some(OllamaThink::False),
            num_predict: config.num_predict.min(CLASSIFIER_NUM_PREDICT_CAP),
            display_scope: None,
        }
    }

    pub fn gate_one_classifier(config: &Config) -> Self {
        let mut overrides = Self::classifier(config);
        overrides.display_scope = Some("classifier");
        overrides
    }

    pub fn gate_one_classifier_with_num_predict(config: &Config, num_predict: usize) -> Self {
        let mut overrides = Self::gate_one_classifier(config);
        overrides.num_predict = num_predict;
        overrides
    }
}

/// Wider cap for the one classifier length retry, clamped by config/wallet. Returns None when
/// the wider cap would not actually grow beyond the first cap (then no retry is sent).
pub(crate) fn classifier_length_retry_num_predict(config: &Config) -> Option<usize> {
    let first = config.num_predict.min(CLASSIFIER_NUM_PREDICT_CAP);
    let mut widened = config
        .num_predict
        .min(CLASSIFIER_LENGTH_RETRY_NUM_PREDICT_CAP);
    if let Some(handle) = config.field_sources.run_budget.as_ref() {
        let ceiling = usize::try_from(handle.max_output_tokens()).unwrap_or(usize::MAX);
        widened = widened.min(ceiling);
    }
    (widened > first).then_some(widened)
}

struct ProviderTurnTelemetry<'a> {
    scope: ProviderCallScope,
    provider: &'a str,
    model: &'a str,
    tool_count: usize,
    native_tools_enabled: bool,
    think: Option<OllamaThink>,
    estimated_prompt_tokens: u64,
    estimated_stable_prefix_chars: u64,
    prompt_eval_count: Option<u64>,
    eval_count: Option<u64>,
    tool_calls_in_response: usize,
    prompt_eval_duration: Option<u64>,
    eval_duration: Option<u64>,
    load_duration: Option<u64>,
    total_duration: Option<u64>,
    prefill_seconds: Option<f64>,
    generation_seconds: Option<f64>,
    load_seconds: Option<f64>,
    tokens_per_second_eval: Option<f64>,
    response_metadata: Option<ProviderResponseMetadata>,
    /// The reply's validated cache write, on its own path (Issue #1006).
    cache_write: Option<CacheWriteObservation>,
    finish_reason: String,
    elapsed: Duration,
    timed_out: bool,
    aborted_by_user: bool,
    ok: bool,
}

struct ProviderTurnTelemetryBase<'a> {
    scope: ProviderCallScope,
    provider: &'a str,
    model: &'a str,
    tool_count: usize,
    native_tools_enabled: bool,
    think: Option<OllamaThink>,
    estimated_prompt_tokens: u64,
    estimated_stable_prefix_chars: u64,
    elapsed: Duration,
    timed_out: bool,
    aborted_by_user: bool,
}

struct ProviderWorkerResult {
    result: anyhow::Result<AssistantReply>,
    timing: Option<ResponseTiming>,
    response_metadata: Option<ProviderResponseMetadata>,
    response: Option<ResponseIdentity>,
    cache_write: Option<CacheWriteObservation>,
    /// The reply's own reasoning, taken from the worker thread before it ends and
    /// carried here to the caller that stores the reply's assistant message
    /// (Issue #1103). `None` when the client carried none.
    reasoning: Option<crate::providers::reasoning_replay::ReasoningCarry>,
    length_cutoff: bool,
}

enum ProviderWorkerMessage {
    Chunk(String),
    Completed(Box<ProviderWorkerResult>),
    Panicked(Box<dyn std::any::Any + Send + 'static>),
}

pub fn chat(
    client: &mut dyn ChatClient,
    config: &Config,
    scope: ProviderCallScope,
    model: &str,
    messages: &[ConversationMessage],
    tools: &[ToolSpec],
    native_tools_enabled: bool,
) -> ProviderCallOutcome {
    chat_with_cancel(
        client,
        config,
        ProviderChatRequest {
            scope,
            model,
            messages,
            tools,
            native_tools_enabled,
        },
        || false,
    )
}

pub fn chat_with_cancel<F>(
    client: &mut dyn ChatClient,
    config: &Config,
    request: ProviderChatRequest<'_>,
    is_cancelled: F,
) -> ProviderCallOutcome
where
    F: Fn() -> bool,
{
    chat_with_cancel_inner(
        client,
        config,
        request,
        is_cancelled,
        None,
        false,
        None,
        false,
    )
}

/// Issue #1123: one call for the completion obligation review, bounded to a
/// single send. The client is cloned, and only the clone is told
/// [`ChatClient::single_shot`], so the run's own client keeps its configured
/// retries. If the clone cannot guarantee one send, the call fails honestly
/// instead of silently retrying. Wallet, role, model, auth, trace, and cancel
/// are the run's, unchanged.
pub fn chat_with_cancel_single_shot<F>(
    client: &mut dyn ChatClient,
    config: &Config,
    request: ProviderChatRequest<'_>,
    is_cancelled: F,
) -> ProviderCallOutcome
where
    F: Fn() -> bool,
{
    let mut clone = client.boxed_clone();
    if let Err(error) = clone.single_shot() {
        return ProviderCallOutcome {
            result: Err(error),
            elapsed: Duration::ZERO,
            timed_out: false,
            aborted_by_user: false,
            deadline_after_first_chunk: false,
            stream_settlement: crate::providers::stream_deadline::Settlement::chat(
                config.chat_timeout_secs,
            ),
            response: None,
            reasoning: None,
            length_cutoff: false,
        };
    }
    chat_with_cancel_inner(
        clone.as_mut(),
        config,
        request,
        is_cancelled,
        None,
        false,
        None,
        true,
    )
}

pub fn chat_with_cancel_and_response_limit<F>(
    client: &mut dyn ChatClient,
    config: &Config,
    request: ProviderChatRequest<'_>,
    is_cancelled: F,
    max_response_bytes: usize,
) -> ProviderCallOutcome
where
    F: Fn() -> bool,
{
    chat_with_cancel_inner(
        client,
        config,
        request,
        is_cancelled,
        Some(max_response_bytes),
        false,
        None,
        false,
    )
}

pub fn chat_with_cancel_and_response_limit_and_overrides<F>(
    client: &mut dyn ChatClient,
    config: &Config,
    request: ProviderChatRequest<'_>,
    is_cancelled: F,
    max_response_bytes: usize,
    overrides: ProviderCallOverrides,
) -> ProviderCallOutcome
where
    F: Fn() -> bool,
{
    chat_with_cancel_and_response_limit_and_overrides_with_client_events_path(
        client,
        config,
        request,
        is_cancelled,
        max_response_bytes,
        overrides,
        None,
    )
}

/// [`chat_with_cancel_and_response_limit_and_overrides`], with the events path the
/// rebuilt classifier client writes its own `provider_request`/`provider_response`
/// to. `None` keeps the client on `config`'s path, as every existing caller does.
/// The call's `provider_turn_duration` still goes to `config`'s path, so a caller
/// that reads its own scratch file keeps seeing this turn while the audit target
/// receives the provider's request and response events.
pub fn chat_with_cancel_and_response_limit_and_overrides_with_client_events_path<F>(
    client: &mut dyn ChatClient,
    config: &Config,
    request: ProviderChatRequest<'_>,
    is_cancelled: F,
    max_response_bytes: usize,
    overrides: ProviderCallOverrides,
    client_events_path: Option<Option<&Path>>,
) -> ProviderCallOutcome
where
    F: Fn() -> bool,
{
    chat_with_cancel_inner_with_overrides(
        client,
        config,
        request,
        is_cancelled,
        Some(max_response_bytes),
        false,
        None,
        Some(overrides),
        false,
        client_events_path,
    )
}

pub fn chat_with_cancel_and_stream<F>(
    client: &mut dyn ChatClient,
    config: &Config,
    request: ProviderChatRequest<'_>,
    is_cancelled: F,
    on_chunk: &mut ProviderChunkCallback<'_>,
) -> ProviderCallOutcome
where
    F: Fn() -> bool,
{
    chat_with_cancel_inner(
        client,
        config,
        request,
        is_cancelled,
        None,
        config.streaming_enabled(),
        Some(on_chunk),
        false,
    )
}

#[allow(clippy::too_many_arguments, reason = "borrowed call and trace inputs")]
fn chat_with_cancel_inner<F>(
    client: &mut dyn ChatClient,
    config: &Config,
    request: ProviderChatRequest<'_>,
    is_cancelled: F,
    max_response_bytes: Option<usize>,
    stream_allowed: bool,
    on_chunk: Option<&mut ProviderChunkCallback<'_>>,
    review: bool,
) -> ProviderCallOutcome
where
    F: Fn() -> bool,
{
    chat_with_cancel_inner_with_overrides(
        client,
        config,
        request,
        is_cancelled,
        max_response_bytes,
        stream_allowed,
        on_chunk,
        None,
        review,
        None,
    )
}

#[allow(clippy::too_many_arguments, reason = "borrowed call and trace inputs")]
fn chat_with_cancel_inner_with_overrides<F>(
    client: &mut dyn ChatClient,
    config: &Config,
    request: ProviderChatRequest<'_>,
    is_cancelled: F,
    max_response_bytes: Option<usize>,
    stream_allowed: bool,
    mut on_chunk: Option<&mut ProviderChunkCallback<'_>>,
    overrides: Option<ProviderCallOverrides>,
    review: bool,
    client_events_path: Option<Option<&Path>>,
) -> ProviderCallOutcome
where
    F: Fn() -> bool,
{
    let scope = request.scope;
    let model = request.model;
    let messages = request.messages;
    let tools = request.tools;
    let trace_messages = messages;
    let trace_tools = tools;
    let native_tools_enabled = request.native_tools_enabled;
    let redaction = crate::sensitive_data::active_for(config.eval_events_path.as_deref());
    let display_scope = overrides
        .and_then(|overrides| overrides.display_scope)
        .unwrap_or_else(|| scope.as_str());
    let mut worker_client =
        match worker_client_with_overrides(client, config, model, overrides, client_events_path) {
            Ok(client) => client,
            Err(error) => {
                return ProviderCallOutcome {
                    result: Err(error),
                    elapsed: Duration::ZERO,
                    timed_out: false,
                    aborted_by_user: false,
                    deadline_after_first_chunk: false,
                    stream_settlement: crate::providers::stream_deadline::Settlement::chat(
                        config.chat_timeout_secs,
                    ),
                    response: None,
                    reasoning: None,
                    length_cutoff: false,
                };
            }
        };
    let provider = worker_client.label().to_string();
    let configured_think = overrides
        .map(|overrides| overrides.think)
        .unwrap_or_else(|| {
            if scope.is_planner() {
                config.planner_think
            } else {
                config.ollama_think
            }
        });
    let think = worker_client
        .supports_ollama_think()
        .then_some(configured_think)
        .flatten();
    // Whether the selection rule without the Issue #1142 transport extension
    // would have chosen a stream. It is what the visible chunks were rendered
    // under, so they stay exactly there: the transport extension can carry a
    // stream where nothing renders, never render where nothing did.
    let selected = on_chunk.is_some()
        && worker_client.supports_streaming_for_model(model)
        && (scope.is_planner() || (stream_allowed && config.stream));
    let stream = selected
        // Issue #1142: a client whose explicit `stream = "on"` opt-in enabled
        // its transport also streams where the visible-display rule would not
        // select it — a non-interactive Executor or Repair, or a non-TTY
        // planner. Its chunks are still only rendered where they always were.
        || (on_chunk.is_some()
            && worker_client.supports_streaming_for_model(model)
            && worker_client.transport_streaming());
    // Issue #1142: the visible chunks keep the rule that always governed them —
    // the selection rule without the transport-only extension, and never a
    // planner. The caller's `stream_allowed` already carries the interactive
    // TTY test, so a stream carried only by a client's explicit `stream = "on"`
    // opt-in never renders where the old rule would not have.
    let render_stream_chunks = selected && scope.renders_stream_chunks();
    let chat_total = Duration::from_secs(config.chat_timeout_secs);
    // Issue #1192: a streamed turn may be bounded by an idle (inter-chunk)
    // deadline as well as its total cap. When neither is configured, `bounds` is
    // the single total deadline this call always had, and nothing below changes.
    let bounds = crate::providers::stream_deadline::bounds_for(
        stream,
        chat_total,
        config.field_sources.stream_timeouts.idle_secs(),
        config.field_sources.stream_timeouts.total_secs(),
    );
    let estimated_prompt_tokens =
        estimate_prompt_tokens_sent(messages, tools, native_tools_enabled);
    // Issue #1123: a review neither reads nor updates the process-wide prefix
    // cache (its prefix is 0), so the run's own turns before and after it see
    // the same estimate they would without the review.
    let estimated_stable_prefix_chars = if review {
        0
    } else {
        estimate_stable_prefix_chars(
            scope,
            &provider,
            model,
            messages,
            tools,
            native_tools_enabled,
            config.prompt_layout.as_str(),
        )
    };
    crate::tui::status_bus::publish_provider_started(display_scope, config.chat_timeout_secs);
    crate::tui::presentation::emit_provider_turn_started(
        display_scope,
        model,
        config.chat_timeout_secs,
    );
    let started = Instant::now();
    let mut next_progress_at = Duration::from_secs(60);

    if is_cancelled() {
        let outcome = provider_aborted_by_user(
            config,
            ProviderTurnTelemetryBase {
                scope,
                provider: &provider,
                model,
                tool_count: tools.len(),
                native_tools_enabled,
                think,
                estimated_prompt_tokens,
                estimated_stable_prefix_chars,
                elapsed: started.elapsed(),
                timed_out: false,
                aborted_by_user: true,
            },
            review,
        );
        record_provider_trace(
            config,
            scope,
            &provider,
            model,
            trace_messages,
            trace_tools,
            native_tools_enabled,
            &outcome.result,
        );
        return outcome;
    }

    let model = model.to_string();
    let tool_count = tools.len();
    let mut messages = messages.to_vec();
    let mut tools = tools.to_vec();
    if let Some(context) = redaction.as_ref() {
        scrub_conversation(context, &mut messages);
        scrub_tool_specs(context, &mut tools);
    }
    restore_size_refusals(&mut messages, redaction.as_ref());
    if let Err(error) = crate::tools::profile_tools::schema::invocation::check_send(
        &tools,
        overrides.map(|_| worker_client.as_ref()),
    ) {
        return ProviderCallOutcome {
            result: Err(error),
            elapsed: Duration::ZERO,
            timed_out: false,
            aborted_by_user: false,
            deadline_after_first_chunk: false,
            stream_settlement: crate::providers::stream_deadline::Settlement::chat(
                config.chat_timeout_secs,
            ),
            response: None,
            reasoning: None,
            length_cutoff: false,
        };
    }
    // Issue #1123: a review neither takes the parent's G2 schema-receive state
    // nor resets or advances it — `for_provider_worker` clears the parent's
    // shared session and hands out a new reply number, which the review must not
    // do. The review's worker runs with no schema state at all.
    let schema_tools = if review {
        None
    } else {
        crate::tools::profile_tools::schema::invocation::for_provider_worker()
    };
    let worker_model = model.clone();
    let worker_redaction = redaction.clone();
    // A send of the session's own client is of its final repair, if it is one (Issue #976); the
    // worker keeps this call's marker even after the call gives up on it. A review carries no
    // repair marker of the run.
    let worker_final_repair = (!review && overrides.is_none())
        .then(current_final_repair)
        .flatten();
    let (tx, rx) = mpsc::sync_channel(1);
    // Fires on every exit of this call (cancel, deadline, completion) so the
    // worker's HTTP request is dropped and its connection closes.
    let cancel_on_exit = CancelOnDrop(CancelToken::default());
    worker_client.set_cancel_token(cancel_on_exit.0.clone());
    #[cfg(test)]
    let worker_sandbox_generation = crate::tools::os_sandbox::current_test_sandbox_generation();
    std::thread::spawn(move || {
        #[cfg(test)]
        crate::tools::os_sandbox::adopt_test_sandbox_generation(worker_sandbox_generation);
        // Provider worker threads have no thread-local scope; install the
        // captured one so snippets they build are scrubbed before truncation.
        crate::sensitive_data::set_current(worker_redaction);
        crate::tools::profile_tools::schema::invocation::install_on_provider_worker(schema_tools);
        install_final_repair_on_worker(worker_final_repair);
        open_settled_on_worker();
        open_cache_write_on_worker();
        let worker_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let result = if stream {
                worker_client.chat_stream(
                    &worker_model,
                    &messages,
                    &tools,
                    native_tools_enabled,
                    &mut |chunk| {
                        tx.send(ProviderWorkerMessage::Chunk(chunk.to_string()))
                            .map_err(|_| anyhow!("provider stream receiver disconnected"))
                    },
                )
            } else {
                worker_client.chat(&worker_model, &messages, &tools, native_tools_enabled)
            };
            let timing = worker_client.take_response_timing();
            let response_metadata = worker_client.take_response_metadata();
            // The reasoning of this call, taken from the client that served it.
            // Only a replaying client holds one, and only after its parse
            // succeeded (Issue #1103 (1)).
            let reasoning = worker_client.take_reasoning_carry();
            let length_cutoff = worker_client.take_length_cutoff();
            ProviderWorkerResult {
                result,
                timing,
                response_metadata,
                response: take_settled_on_worker(),
                cache_write: take_cache_write_on_worker(),
                reasoning,
                length_cutoff,
            }
        }));
        let message = match worker_result {
            Ok(result) => ProviderWorkerMessage::Completed(Box::new(result)),
            Err(payload) => ProviderWorkerMessage::Panicked(payload),
        };
        let _ = tx.send(message);
    });

    let mut display_scrubber = redaction.as_ref().map(|context| context.stream_scrubber());
    let mut clock = InstantWaitClock { started };
    let mut boundary = ChannelWaitBoundary { receiver: &rx };
    // Issue #1142: whether a stream chunk reached this call. A deadline after
    // one is a terminal cut with content already delivered, not a quiet
    // timeout the caller may retry.
    let mut streamed = false;
    // Issue #1192: the elapsed time of the last chunk, from which the idle
    // deadline is measured. Before the first chunk it is the call's start, so the
    // idle deadline also bounds the wait for the first chunk. With no idle
    // deadline the loop uses the total cap exactly as before.
    let mut last_chunk_at = Duration::ZERO;
    loop {
        let step = wait_clock::wait_step(
            &mut clock,
            &mut boundary,
            bounds.next_deadline(last_chunk_at),
            PROVIDER_WAIT_SLICE,
            &is_cancelled,
            |elapsed| {
                emit_provider_progress_if_due(
                    elapsed,
                    config.chat_timeout_secs,
                    &mut next_progress_at,
                );
            },
        );
        match step {
            wait_clock::WaitStep::Cancelled => {
                let outcome = provider_aborted_by_user(
                    config,
                    ProviderTurnTelemetryBase {
                        scope,
                        provider: &provider,
                        model: &model,
                        tool_count,
                        native_tools_enabled,
                        think,
                        estimated_prompt_tokens,
                        estimated_stable_prefix_chars,
                        elapsed: clock.elapsed(),
                        timed_out: false,
                        aborted_by_user: true,
                    },
                    review,
                );
                record_provider_trace(
                    config,
                    scope,
                    &provider,
                    &model,
                    trace_messages,
                    trace_tools,
                    native_tools_enabled,
                    &outcome.result,
                );
                return outcome;
            }
            wait_clock::WaitStep::Deadline => {
                let elapsed = clock.elapsed();
                // Issue #1192: which bound the loop reached. With no stream
                // deadline configured this is `Chat`, the single cap the call
                // always had, and every message and event below is unchanged.
                let kind = bounds.kind_at(elapsed, last_chunk_at);
                let deadline_secs = bounds.secs_for(kind, config.chat_timeout_secs);
                let timeout_source = kind
                    .timeout_source()
                    .unwrap_or(config.chat_timeout_source.as_str());
                crate::tui::status_bus::publish_provider_finished(elapsed);
                emit_provider_turn_duration_with_source(
                    config,
                    ProviderTurnTelemetry {
                        scope,
                        provider: &provider,
                        model: &model,
                        tool_count,
                        native_tools_enabled,
                        think,
                        estimated_prompt_tokens,
                        estimated_stable_prefix_chars,
                        prompt_eval_count: None,
                        eval_count: None,
                        tool_calls_in_response: 0,
                        prompt_eval_duration: None,
                        eval_duration: None,
                        load_duration: None,
                        total_duration: None,
                        prefill_seconds: None,
                        generation_seconds: None,
                        load_seconds: None,
                        tokens_per_second_eval: None,
                        response_metadata: None,
                        cache_write: None,
                        finish_reason: "timeout".to_string(),
                        elapsed,
                        timed_out: true,
                        aborted_by_user: false,
                        ok: false,
                    },
                    review,
                    timeout_source,
                    deadline_secs,
                );
                if scope.is_planner() {
                    emit_provider_turn_timeout(
                        config,
                        scope,
                        &provider,
                        &model,
                        elapsed,
                        timeout_source,
                        deadline_secs,
                    );
                }
                // Issue #1142: a deadline after a stream chunk is a terminal
                // cut with content already delivered. It is marked the way
                // every other after-first-chunk failure is, and is not a
                // timeout to retry, so the planner loop and the executor's
                // feedback branch both stop.
                let result = Err(if streamed {
                    crate::providers::streaming::after_first_chunk(anyhow!(
                        "{}: provider call exceeded configured deadline of {}s after partial output",
                        scope.timeout_kind(),
                        deadline_secs
                    ))
                } else {
                    anyhow!(
                        "{}: provider call exceeded configured deadline of {}s",
                        scope.timeout_kind(),
                        deadline_secs
                    )
                });
                record_provider_trace(
                    config,
                    scope,
                    &provider,
                    &model,
                    trace_messages,
                    trace_tools,
                    native_tools_enabled,
                    &result,
                );
                return ProviderCallOutcome {
                    result,
                    elapsed,
                    timed_out: !streamed,
                    aborted_by_user: false,
                    // Issue #1156: a deadline after the first chunk is still a
                    // timeout the loop reports once as terminal; the outcome
                    // marks that case so it can do so without resending. It is
                    // not a retryable timeout (`timed_out` stays false).
                    deadline_after_first_chunk: streamed,
                    stream_settlement: bounds.fired_settlement(
                        config.chat_timeout_secs,
                        kind,
                        deadline_secs,
                    ),
                    response: None,
                    reasoning: None,
                    length_cutoff: false,
                };
            }
            wait_clock::WaitStep::Message(ProviderWorkerMessage::Chunk(chunk)) => {
                streamed = true;
                // Issue #1192: a chunk resets the idle deadline. It is measured
                // from when the chunk reached the loop, not from when the worker
                // wrote it.
                last_chunk_at = clock.elapsed();
                let scrubbed = match display_scrubber.as_mut() {
                    Some(scrubber) => scrubber.push(&chunk),
                    None => chunk,
                };
                if render_stream_chunks
                    && !scrubbed.is_empty()
                    && let Some(on_chunk) = on_chunk.as_deref_mut()
                    && let Err(err) = on_chunk(&scrubbed)
                {
                    let elapsed = clock.elapsed();
                    crate::tui::status_bus::publish_provider_finished(elapsed);
                    let result = Err(anyhow!("failed to render provider stream: {err:#}"));
                    emit_provider_turn_duration(
                        config,
                        provider_turn_telemetry_from_result(
                            ProviderTurnTelemetryBase {
                                scope,
                                provider: &provider,
                                model: &model,
                                tool_count,
                                native_tools_enabled,
                                think,
                                estimated_prompt_tokens,
                                estimated_stable_prefix_chars,
                                elapsed,
                                timed_out: false,
                                aborted_by_user: false,
                            },
                            &result,
                            None,
                            None,
                            None,
                        ),
                        review,
                    );
                    record_provider_trace(
                        config,
                        scope,
                        &provider,
                        &model,
                        trace_messages,
                        trace_tools,
                        native_tools_enabled,
                        &result,
                    );
                    return ProviderCallOutcome {
                        result,
                        elapsed,
                        timed_out: false,
                        aborted_by_user: false,
                        deadline_after_first_chunk: false,
                        stream_settlement: crate::providers::stream_deadline::Settlement::chat(
                            config.chat_timeout_secs,
                        ),
                        response: None,
                        reasoning: None,
                        length_cutoff: false,
                    };
                }
            }
            wait_clock::WaitStep::Message(ProviderWorkerMessage::Completed(worker_result)) => {
                if render_stream_chunks
                    && let (Some(scrubber), Some(on_chunk)) =
                        (display_scrubber.as_mut(), on_chunk.as_deref_mut())
                {
                    let tail = scrubber.finish();
                    if !tail.is_empty() {
                        let _ = on_chunk(&tail);
                    }
                }
                let ProviderWorkerResult {
                    result,
                    timing,
                    response_metadata,
                    response,
                    cache_write,
                    reasoning,
                    length_cutoff,
                } = *worker_result;
                let result = enforce_response_limit(result, max_response_bytes);
                let elapsed = clock.elapsed();
                let probe_allowed = !review && config.field_sources.run_budget.is_none();
                let result = apply_default_model_guidance_with_detection(
                    config,
                    scope,
                    &model,
                    overrides,
                    result,
                    probe_allowed,
                );
                let response = response.filter(|_| result.is_ok());
                // Only a reply that survived both the limit and its own parse
                // keeps the reasoning of this call; a failed or cut turn lends
                // nothing to a message.
                let reasoning = match (&result, reasoning) {
                    (Ok(_), Some(carry)) => Some(carry),
                    _ => None,
                };
                crate::tui::status_bus::publish_provider_finished(elapsed);
                if result.is_ok() {
                    crate::tui::presentation::emit_provider_turn_completed(
                        display_scope,
                        elapsed.as_secs(),
                    );
                }
                // Issue #1156: keep the deadline's report from being lost on a
                // race. The caller's deadline check and the worker's own
                // transport timeout use the same configured seconds, so a
                // streamed turn that delivered a chunk and then failed can have
                // that failure delivered just as the caller's deadline passes:
                // the message branch wins over the deadline branch and the
                // terminal-timeout report would be missed. When a streamed turn
                // fails and the call has already reached its configured
                // deadline, mark it as the same streamed terminal timeout. It is
                // decided by type (a duration comparison), not by matching the
                // error text, and a streamed failure that ends before the
                // deadline stays an ordinary after-first-chunk error.
                // Issue #1192: the bound a streamed turn is measured against is
                // its total cap. With no stream deadline configured `bounds.total`
                // is `chat_total`, so this is exactly the check it always was.
                let deadline_after_first_chunk =
                    streamed && result.is_err() && elapsed >= bounds.total;
                emit_provider_turn_duration(
                    config,
                    provider_turn_telemetry_from_result(
                        ProviderTurnTelemetryBase {
                            scope,
                            provider: &provider,
                            model: &model,
                            tool_count,
                            native_tools_enabled,
                            think,
                            estimated_prompt_tokens,
                            estimated_stable_prefix_chars,
                            elapsed,
                            timed_out: false,
                            aborted_by_user: false,
                        },
                        &result,
                        timing,
                        response_metadata,
                        cache_write,
                    ),
                    review,
                );
                client.provider_turn_carried_result();
                record_provider_trace(
                    config,
                    scope,
                    &provider,
                    &model,
                    trace_messages,
                    trace_tools,
                    native_tools_enabled,
                    &result,
                );
                return ProviderCallOutcome {
                    result,
                    elapsed,
                    timed_out: false,
                    aborted_by_user: false,
                    deadline_after_first_chunk,
                    stream_settlement: bounds.settlement(config.chat_timeout_secs),
                    response,
                    reasoning,
                    length_cutoff,
                };
            }
            wait_clock::WaitStep::Message(ProviderWorkerMessage::Panicked(payload)) => {
                let elapsed = clock.elapsed();
                crate::tui::status_bus::publish_provider_finished(elapsed);
                emit_provider_turn_duration(
                    config,
                    ProviderTurnTelemetry {
                        scope,
                        provider: &provider,
                        model: &model,
                        tool_count,
                        native_tools_enabled,
                        think,
                        estimated_prompt_tokens,
                        estimated_stable_prefix_chars,
                        prompt_eval_count: None,
                        eval_count: None,
                        tool_calls_in_response: 0,
                        prompt_eval_duration: None,
                        eval_duration: None,
                        load_duration: None,
                        total_duration: None,
                        prefill_seconds: None,
                        generation_seconds: None,
                        load_seconds: None,
                        tokens_per_second_eval: None,
                        response_metadata: None,
                        cache_write: None,
                        finish_reason: "panic".to_string(),
                        elapsed,
                        timed_out: false,
                        aborted_by_user: false,
                        ok: false,
                    },
                    review,
                );
                let message = payload
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("non-string panic payload");
                let result = Err(anyhow!("provider call panicked: {message}"));
                record_provider_trace(
                    config,
                    scope,
                    &provider,
                    &model,
                    trace_messages,
                    trace_tools,
                    native_tools_enabled,
                    &result,
                );
                std::panic::resume_unwind(payload);
            }
            wait_clock::WaitStep::Sliced => continue,
            wait_clock::WaitStep::Disconnected => {
                let elapsed = clock.elapsed();
                crate::tui::status_bus::publish_provider_finished(elapsed);
                emit_provider_turn_duration(
                    config,
                    ProviderTurnTelemetry {
                        scope,
                        provider: &provider,
                        model: &model,
                        tool_count,
                        native_tools_enabled,
                        think,
                        estimated_prompt_tokens,
                        estimated_stable_prefix_chars,
                        prompt_eval_count: None,
                        eval_count: None,
                        tool_calls_in_response: 0,
                        prompt_eval_duration: None,
                        eval_duration: None,
                        load_duration: None,
                        total_duration: None,
                        prefill_seconds: None,
                        generation_seconds: None,
                        load_seconds: None,
                        tokens_per_second_eval: None,
                        response_metadata: None,
                        cache_write: None,
                        finish_reason: "error".to_string(),
                        elapsed,
                        timed_out: false,
                        aborted_by_user: false,
                        ok: false,
                    },
                    review,
                );
                let result = Err(anyhow!("provider call worker disconnected"));
                record_provider_trace(
                    config,
                    scope,
                    &provider,
                    &model,
                    trace_messages,
                    trace_tools,
                    native_tools_enabled,
                    &result,
                );
                return ProviderCallOutcome {
                    result,
                    elapsed,
                    timed_out: false,
                    aborted_by_user: false,
                    deadline_after_first_chunk: false,
                    stream_settlement: crate::providers::stream_deadline::Settlement::chat(
                        config.chat_timeout_secs,
                    ),
                    response: None,
                    reasoning: None,
                    length_cutoff: false,
                };
            }
        }
    }
}

/// Scrub the outgoing conversation copy so a registered secret never reaches a
/// provider request body. The caller's original messages are untouched. A tool
/// protocol name is a fixed identifier and is preserved; only free fields and
/// the model-derived ids are scrubbed.
fn scrub_conversation(
    context: &crate::sensitive_data::RedactionContext,
    messages: &mut [ConversationMessage],
) {
    for message in messages {
        message.content = context.scrub_text(&message.content);
        if let Some(tool_call_id) = message.tool_call_id.as_mut() {
            *tool_call_id = context.scrub_text(tool_call_id);
        }
        for call in &mut message.tool_calls {
            call.id = context.scrub_text(&call.id);
            context.scrub_value_free(&mut call.arguments);
        }
        // Issue #1103: a replayed reasoning block is opaque and is never
        // rewritten here. The single send-time exclusion happens where the body
        // is assembled (the client's own send path), so a block a registered
        // value would change is dropped there, whole, and counted once.
    }
}

/// Scrub the tool schema copy sent with a provider request. `kind` and
/// `function.name` are fixed protocol identifiers and are preserved; the
/// parameter schema is arbitrary input, so it is scrubbed as free input.
fn scrub_tool_specs(context: &crate::sensitive_data::RedactionContext, tools: &mut [ToolSpec]) {
    for tool in tools {
        tool.function.description = context.scrub_text(&tool.function.description);
        context.scrub_value_free(&mut tool.function.parameters);
    }
}

/// Rebuild a refusal's model-facing text from the typed refusal the host put on
/// the tool message, after the generic pre-send scrub (Issue #1098, Issue #1129,
/// Issue #1224). Only a message that carries that field is touched, so an ordinary
/// output that copies a refusal's shape is scrubbed as before. Every rebuilt path
/// goes through one final-formatting entry that scrubs the finished text with the
/// passed send scope before truncation, so no later step changes what was scrubbed
/// and a host fixed word that collides with a registered value is masked with it.
fn restore_size_refusals(
    messages: &mut [ConversationMessage],
    redaction: Option<&crate::sensitive_data::RedactionContext>,
) {
    for message in messages {
        let Some(diagnostic) = message.refusal.clone() else {
            continue;
        };
        let scrub = |text: &str| {
            redaction.map_or_else(|| text.to_string(), |context| context.scrub_text(text))
        };
        // The marker is the passed send scope's own, never the thread-local one.
        let marker = redaction.map_or(crate::sensitive_data::REDACTED, |context| context.marker());
        message.content =
            crate::minimal_loop::tool_feedback::schema_feedback::final_refusal_feedback(
                &message.content,
                &diagnostic,
                message.name.as_deref().unwrap_or_default(),
                &scrub,
                marker,
                redaction.is_some(),
            );
    }
}

#[allow(clippy::too_many_arguments, reason = "borrowed call and trace inputs")]
fn record_provider_trace(
    config: &Config,
    scope: ProviderCallScope,
    provider: &str,
    model: &str,
    messages: &[ConversationMessage],
    tools: &[ToolSpec],
    native_tools_enabled: bool,
    result: &anyhow::Result<AssistantReply>,
) {
    if !crate::run_trace::enabled() {
        return;
    }
    // The run trace's request shape is fixed (`commandagent.run-trace/v1`) and
    // predates the typed refusal. Project each message back to the fields it had,
    // so the trace keeps the same keys; the session file keeps the new one
    // (Issue #1129 review B2).
    let messages = messages
        .iter()
        .map(|message| {
            let mut message = message.clone();
            message.refusal = None;
            message
        })
        .collect::<Vec<_>>();
    if let Err(error) = crate::run_trace::record_provider_exchange(
        config.eval_events_path.as_deref(),
        scope.as_str(),
        provider,
        model,
        &messages,
        tools,
        native_tools_enabled,
        result,
    ) {
        eprintln!("warning: failed to write provider trace: {error:#}");
    }
}

fn worker_client_with_overrides(
    client: &dyn ChatClient,
    config: &Config,
    model: &str,
    overrides: Option<ProviderCallOverrides>,
    client_events_path: Option<Option<&Path>>,
) -> anyhow::Result<Box<dyn ChatClient>> {
    let Some(overrides) = overrides else {
        return Ok(client.boxed_clone());
    };
    if client.label() != config.provider_label(crate::config::ProviderRole::Planner) {
        return Ok(client.boxed_clone());
    }

    let mut call_config = config.clone();
    call_config.classifier_provider = overrides.provider;
    call_config.classifier_model = model.to_string();
    call_config.ollama_think = overrides.think;
    call_config.num_predict = overrides.num_predict;
    // A caller that swapped in its own scratch events path for this call (the
    // model probe) still wants the rebuilt classifier client to write its
    // request/response events to the same audit target as the client it
    // replaces, not to the scratch file.
    if let Some(events_path) = client_events_path {
        call_config.eval_events_path = events_path.map(Path::to_path_buf);
    }
    crate::providers::client_from_config_for_role(
        &call_config,
        crate::config::ProviderRole::Classifier,
    )
}

fn enforce_response_limit(
    result: anyhow::Result<AssistantReply>,
    max_response_bytes: Option<usize>,
) -> anyhow::Result<AssistantReply> {
    let reply = result?;
    if let Some(limit) = max_response_bytes
        && reply.content.len() > limit
    {
        return Err(anyhow!(
            "provider_response_limit: response was {} bytes; maximum is {limit} bytes",
            reply.content.len()
        ));
    }
    Ok(reply)
}

/// Whether the call's model came from the built-in default, traced through the
/// role whose model it actually sent. A call with overrides is the classifier
/// role even when its scope is a planner step, so the classifier's own source
/// decides and only an inherited classifier traces the planner (and the
/// executor). Only the configuration source is read here; whether the error is
/// an Ollama model-not-found is decided by the guidance leaf.
fn model_uses_builtin_default(
    config: &Config,
    scope: ProviderCallScope,
    model: &str,
    overrides: Option<ProviderCallOverrides>,
) -> bool {
    if overrides.is_some() {
        model == config.classifier_model
            && default_model::classifier_uses_builtin_default(
                &config.field_sources.classifier_model,
                &config.classifier_model,
                config.classifier_provider,
                &config.field_sources.planner_model,
                &config.planner_model,
                config.planner_provider,
                &config.field_sources.model,
                &config.model,
                config.provider,
            )
    } else if scope.is_planner() {
        default_model::planner_uses_builtin_default(
            &config.field_sources.planner_model,
            &config.planner_model,
            config.planner_provider,
            &config.field_sources.model,
            &config.model,
            config.provider,
        )
    } else {
        model == config.model
            && default_model::uses_builtin_default(&config.field_sources.model, &config.model)
    }
}

fn apply_default_model_guidance(
    config: &Config,
    scope: ProviderCallScope,
    model: &str,
    overrides: Option<ProviderCallOverrides>,
    result: anyhow::Result<AssistantReply>,
) -> anyhow::Result<AssistantReply> {
    apply_default_model_guidance_with_models(config, scope, model, overrides, result, None)
}

fn apply_default_model_guidance_with_models(
    config: &Config,
    scope: ProviderCallScope,
    model: &str,
    overrides: Option<ProviderCallOverrides>,
    result: anyhow::Result<AssistantReply>,
    models: Option<&[String]>,
) -> anyhow::Result<AssistantReply> {
    match result {
        Ok(reply) => Ok(reply),
        Err(error) => {
            if model_uses_builtin_default(config, scope, model, overrides) {
                match models {
                    Some(models) => Err(default_model::rewrite_ollama_model_not_found_with_models(
                        error,
                        model,
                        Some(models),
                    )),
                    None => Err(default_model::rewrite_ollama_model_not_found(error, model)),
                }
            } else {
                Err(error)
            }
        }
    }
}

fn apply_default_model_guidance_with_detection(
    config: &Config,
    scope: ProviderCallScope,
    model: &str,
    overrides: Option<ProviderCallOverrides>,
    result: anyhow::Result<AssistantReply>,
    probe_allowed: bool,
) -> anyhow::Result<AssistantReply> {
    let error = match result {
        Ok(reply) => return Ok(reply),
        Err(error) => error,
    };
    if !model_uses_builtin_default(config, scope, model, overrides) {
        return Err(error);
    }
    if !probe_allowed || !default_model::is_ollama_model_not_found(&error, model) {
        return apply_default_model_guidance(config, scope, model, overrides, Err(error));
    }
    match default_model::detect_ollama_models(&config.ollama_host, config.offline) {
        Some(models) => apply_default_model_guidance_with_models(
            config,
            scope,
            model,
            overrides,
            Err(error),
            Some(&models),
        ),
        None => apply_default_model_guidance(config, scope, model, overrides, Err(error)),
    }
}

pub fn is_aborted_by_user(error: &str) -> bool {
    error.contains("aborted_by_user") || error.contains("interrupted by user")
}

pub fn is_scoped_timeout(scope: ProviderCallScope, error: &str) -> bool {
    error.contains(scope.timeout_kind())
}

struct CancelOnDrop(CancelToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Production wait clock: the real monotonic `Instant` captured at call start.
struct InstantWaitClock {
    started: Instant,
}

impl wait_clock::WaitClock for InstantWaitClock {
    fn elapsed(&mut self) -> Duration {
        self.started.elapsed()
    }
}

/// Production wait boundary: a blocking, bounded receive from the worker
/// channel. It preserves the distinction between an elapsed slice and a
/// disconnected worker so the loop cannot spin on a dead sender.
struct ChannelWaitBoundary<'a> {
    receiver: &'a mpsc::Receiver<ProviderWorkerMessage>,
}

impl wait_clock::WaitBoundary<ProviderWorkerMessage> for ChannelWaitBoundary<'_> {
    fn wait(&mut self, slice: Duration) -> wait_clock::WaitSignal<ProviderWorkerMessage> {
        match self.receiver.recv_timeout(slice) {
            Ok(message) => wait_clock::WaitSignal::Ready(message),
            Err(mpsc::RecvTimeoutError::Timeout) => wait_clock::WaitSignal::Elapsed,
            Err(mpsc::RecvTimeoutError::Disconnected) => wait_clock::WaitSignal::Disconnected,
        }
    }
}

fn emit_provider_progress_if_due(
    elapsed: Duration,
    deadline_secs: u64,
    next_progress_at: &mut Duration,
) {
    if let Some(elapsed_secs) = provider_progress_due(elapsed, next_progress_at) {
        crate::tui::presentation::emit_provider_turn_progress(elapsed_secs, deadline_secs);
    }
}

fn provider_progress_due(elapsed: Duration, next_progress_at: &mut Duration) -> Option<u64> {
    if elapsed < *next_progress_at {
        return None;
    }
    while elapsed >= *next_progress_at {
        *next_progress_at += Duration::from_secs(60);
    }
    Some(elapsed.as_secs())
}

fn estimate_stable_prefix_chars(
    scope: ProviderCallScope,
    provider: &str,
    model: &str,
    messages: &[ConversationMessage],
    tools: &[ToolSpec],
    native_tools_enabled: bool,
    prompt_layout: &str,
) -> u64 {
    let prompt = prompt_prefix_text(messages, tools, native_tools_enabled);
    let key = format!(
        "{}:{}:{}:{}:{}:{}",
        provider,
        model,
        scope.as_str(),
        prompt_layout,
        native_tools_enabled,
        tools.len()
    );
    let mut cache = prompt_prefix_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let prefix = cache
        .get(&key)
        .map(|previous| longest_common_prefix_chars(previous, &prompt))
        .unwrap_or(0);
    cache.insert(key, prompt);
    prefix as u64
}

fn prompt_prefix_text(
    messages: &[ConversationMessage],
    tools: &[ToolSpec],
    native_tools_enabled: bool,
) -> String {
    let mut text = String::new();
    for message in messages {
        text.push_str("role:");
        text.push_str(&message.role);
        text.push('\n');
        if let Some(name) = &message.name {
            text.push_str("name:");
            text.push_str(name);
            text.push('\n');
        }
        text.push_str("content:\n");
        text.push_str(&message.content);
        text.push('\n');
    }
    if native_tools_enabled {
        text.push_str("tools:\n");
        if let Ok(value) = serde_json::to_string(tools) {
            text.push_str(&value);
        }
    }
    text
}

fn longest_common_prefix_chars(left: &str, right: &str) -> usize {
    left.chars()
        .zip(right.chars())
        .take_while(|(left, right)| left == right)
        .count()
}

fn prompt_prefix_cache() -> &'static Mutex<BTreeMap<String, String>> {
    static CACHE: OnceLock<Mutex<BTreeMap<String, String>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn estimate_prompt_tokens_sent(
    messages: &[ConversationMessage],
    tools: &[ToolSpec],
    native_tools_enabled: bool,
) -> u64 {
    let mut chars = 0usize;
    for message in messages {
        chars = chars
            .saturating_add(message.role.chars().count())
            .saturating_add(message.name.as_deref().unwrap_or("").chars().count())
            .saturating_add(message.content.chars().count())
            .saturating_add(8);
    }
    if native_tools_enabled {
        chars = chars.saturating_add(
            serde_json::to_string(tools)
                .map(|value| value.chars().count())
                .unwrap_or_default(),
        );
    }
    (chars.saturating_add(3) / 4).max(1) as u64
}

fn provider_aborted_by_user(
    config: &Config,
    base: ProviderTurnTelemetryBase<'_>,
    review: bool,
) -> ProviderCallOutcome {
    let elapsed = base.elapsed;
    crate::tui::status_bus::publish_provider_finished(elapsed);
    emit_provider_turn_duration(
        config,
        ProviderTurnTelemetry {
            scope: base.scope,
            provider: base.provider,
            model: base.model,
            tool_count: base.tool_count,
            native_tools_enabled: base.native_tools_enabled,
            think: base.think,
            estimated_prompt_tokens: base.estimated_prompt_tokens,
            estimated_stable_prefix_chars: base.estimated_stable_prefix_chars,
            prompt_eval_count: None,
            eval_count: None,
            tool_calls_in_response: 0,
            prompt_eval_duration: None,
            eval_duration: None,
            load_duration: None,
            total_duration: None,
            prefill_seconds: None,
            generation_seconds: None,
            load_seconds: None,
            tokens_per_second_eval: None,
            response_metadata: None,
            cache_write: None,
            finish_reason: "aborted_by_user".to_string(),
            elapsed,
            timed_out: false,
            aborted_by_user: true,
            ok: false,
        },
        review,
    );
    emit_provider_turn_aborted_by_user(config, base.scope, base.provider, base.model, elapsed);
    ProviderCallOutcome {
        result: Err(anyhow!(ABORTED_BY_USER_ERROR)),
        elapsed,
        timed_out: false,
        aborted_by_user: true,
        deadline_after_first_chunk: false,
        stream_settlement: crate::providers::stream_deadline::Settlement::chat(
            config.chat_timeout_secs,
        ),
        response: None,
        reasoning: None,
        length_cutoff: false,
    }
}

#[cfg(test)]
mod reasoning_carry_tests {
    /// Issue #1103 (1): the carry of a call stays on that call's outcome and is
    /// never attached to a message built elsewhere. A plain assistant message
    /// with the very same content and the very same call id as a reply that
    /// carried reasoning stays empty; only the storing site that has the
    /// outcome attaches it. At 7abadb68 the plain constructor took the carry
    /// from a process slot keyed on content and call id, so this message would
    /// have been non-empty.
    #[test]
    fn a_same_content_same_call_message_is_empty_and_only_the_outcome_carries() {
        let carry = crate::providers::reasoning_replay::ReasoningCarry {
            shape: Some(crate::providers::reasoning_replay::ReasoningShape::Details(
                vec![
                    crate::providers::reasoning_replay::RawBlock::from_json_text(
                        r#"{"type":"reasoning.text","text":"t"}"#,
                    )
                    .unwrap(),
                ],
            )),
        };
        let call = crate::state::ToolCall {
            id: "call-same".to_string(),
            name: "Read".to_string(),
            arguments: serde_json::json!({"path": "notes.md"}),
        };
        let reply = crate::providers::AssistantReply {
            content: "the reply".to_string(),
            tool_calls: vec![call.clone()],
            prompt_tokens: None,
            completion_tokens: None,
        };
        // The message a caller could build from the reply's own parts, without
        // the outcome: it carries nothing.
        let plain = crate::state::ConversationMessage::assistant(
            reply.content.clone(),
            reply.tool_calls.clone(),
        );
        assert!(
            plain.reasoning.is_empty(),
            "a plain message carries nothing"
        );
        // The storing site that has the outcome attaches it explicitly.
        let stored = crate::state::ConversationMessage::assistant_with_reasoning(
            reply.content.clone(),
            reply.tool_calls.clone(),
            carry.clone(),
        );
        assert_eq!(stored.reasoning, carry);
        // And a second plain message with the same parts still carries nothing.
        let again = crate::state::ConversationMessage::assistant(reply.content, vec![call]);
        assert!(again.reasoning.is_empty());
    }
}

fn provider_turn_telemetry_from_result<'a>(
    base: ProviderTurnTelemetryBase<'a>,
    result: &anyhow::Result<AssistantReply>,
    timing: Option<ResponseTiming>,
    response_metadata: Option<ProviderResponseMetadata>,
    cache_write: Option<CacheWriteObservation>,
) -> ProviderTurnTelemetry<'a> {
    // Issue #1006: a reply that no reader saw in this call (the planner pipeline's adopted
    // prefetch, replayed) carries the cache write read when it was fetched, in its metadata. A
    // turn with no metadata stays with none.
    let cache_write = cache_write.or_else(|| {
        response_metadata
            .as_ref()
            .and_then(|metadata| metadata.cache_write)
    });
    let reply = result.as_ref().ok();
    let prompt_eval_duration = timing
        .as_ref()
        .and_then(|timing| timing.prompt_eval_duration);
    let eval_duration = timing.as_ref().and_then(|timing| timing.eval_duration);
    let load_duration = timing.as_ref().and_then(|timing| timing.load_duration);
    let total_duration = timing.as_ref().and_then(|timing| timing.total_duration);
    let prefill_seconds = prompt_eval_duration.map(duration_seconds_from_ollama);
    let generation_seconds = eval_duration.map(duration_seconds_from_ollama);
    let load_seconds = load_duration.map(duration_seconds_from_ollama);
    let tokens_per_second_eval = match (
        reply.and_then(|reply| reply.completion_tokens),
        generation_seconds,
    ) {
        (Some(tokens), Some(seconds)) if seconds > 0.0 => Some(tokens as f64 / seconds),
        _ => None,
    };
    ProviderTurnTelemetry {
        scope: base.scope,
        provider: base.provider,
        model: base.model,
        tool_count: base.tool_count,
        native_tools_enabled: base.native_tools_enabled,
        think: base.think,
        estimated_prompt_tokens: base.estimated_prompt_tokens,
        estimated_stable_prefix_chars: base.estimated_stable_prefix_chars,
        prompt_eval_count: reply.and_then(|reply| reply.prompt_tokens),
        eval_count: reply.and_then(|reply| reply.completion_tokens),
        tool_calls_in_response: reply.map_or(0, |reply| reply.tool_calls.len()),
        prompt_eval_duration,
        eval_duration,
        load_duration,
        total_duration,
        prefill_seconds,
        generation_seconds,
        load_seconds,
        tokens_per_second_eval,
        response_metadata,
        cache_write,
        finish_reason: if base.timed_out {
            "timeout".to_string()
        } else if result.is_ok() {
            "stop".to_string()
        } else {
            "error".to_string()
        },
        elapsed: base.elapsed,
        timed_out: base.timed_out,
        aborted_by_user: base.aborted_by_user,
        ok: result.is_ok(),
    }
}

fn duration_seconds_from_ollama(value: u64) -> f64 {
    value as f64 / 1_000_000_000.0
}

fn emit_provider_turn_duration(
    config: &Config,
    telemetry: ProviderTurnTelemetry<'_>,
    review: bool,
) {
    emit_provider_turn_duration_with_source(
        config,
        telemetry,
        review,
        &config.chat_timeout_source,
        config.chat_timeout_secs,
    );
}

/// Issue #1192: [`emit_provider_turn_duration`] with the bound that ended the
/// turn named on the existing `timeout_secs`/`timeout_source` fields. Every other
/// caller passes the configured chat cap and source, so its event is unchanged.
fn emit_provider_turn_duration_with_source(
    config: &Config,
    telemetry: ProviderTurnTelemetry<'_>,
    review: bool,
    timeout_source: &str,
    deadline_secs: u64,
) {
    let mut value = json!({
        "event": "provider_turn_duration",
        "caller_scope": telemetry.scope.as_str(),
        "provider": telemetry.provider,
        "model": eval_events::body_snippet(telemetry.model),
        "think": telemetry.think.map(OllamaThink::as_str).unwrap_or("omitted"),
        "duration_ms": telemetry.elapsed.as_millis().min(u128::from(u64::MAX)) as u64,
        "timeout_ms": Duration::from_secs(deadline_secs).as_millis().min(u128::from(u64::MAX)) as u64,
        "timeout_secs": deadline_secs,
        "timeout_source": timeout_source,
        "prompt_layout": config.prompt_layout.as_str(),
        "timed_out": telemetry.timed_out,
        "aborted_by_user": telemetry.aborted_by_user,
        "ok": telemetry.ok,
        "tools": telemetry.tool_count,
        "native_tools_enabled": telemetry.native_tools_enabled,
        "estimated_prompt_tokens_sent": telemetry.estimated_prompt_tokens,
        "estimated_stable_prefix_chars": telemetry.estimated_stable_prefix_chars,
        "prompt_eval_count": telemetry.prompt_eval_count,
        "eval_count": telemetry.eval_count,
        "tool_calls_in_response": telemetry.tool_calls_in_response,
        "write_or_edit_succeeded": false,
        "prompt_eval_duration": telemetry.prompt_eval_duration,
        "eval_duration": telemetry.eval_duration,
        "load_duration": telemetry.load_duration,
        "total_duration": telemetry.total_duration,
        "prefill_seconds": telemetry.prefill_seconds,
        "generation_seconds": telemetry.generation_seconds,
        "load_seconds": telemetry.load_seconds,
        "tokens_per_second_eval": telemetry.tokens_per_second_eval,
        "finish_reason": telemetry.finish_reason.as_str(),
    });
    if telemetry.aborted_by_user {
        value["classification"] = json!("aborted_by_user");
    }
    if let Some(metadata) = &telemetry.response_metadata {
        // Issue #1123: a review's turn drops the provider's free-text metadata —
        // response id, model id, system fingerprint, service tier, and the two
        // provider-reported finish reasons — so no model text reaches events.
        // The numeric token, billing, and cache fields and the host-decided
        // `finish_reason` above stay.
        if !review {
            value["provider_response_id"] = json!(metadata.response_id);
            value["provider_model_id"] = json!(metadata.model_id);
            value["system_fingerprint"] = json!(metadata.system_fingerprint);
            value["provider_service_tier"] = json!(metadata.service_tier);
        }
        // The created epoch is an integer, not free text, so a review keeps it
        // beside the numeric token, billing, and cache fields.
        value["provider_created_epoch"] = json!(metadata.created_epoch);
        if metadata.cached_input_tokens.is_some() {
            value["provider_cached_input_tokens"] = json!(metadata.cached_input_tokens);
        }
        if metadata.reasoning_tokens.is_some() {
            value["provider_reasoning_tokens"] = json!(metadata.reasoning_tokens);
        }
        if metadata.total_tokens.is_some() {
            value["provider_total_tokens"] = json!(metadata.total_tokens);
        }
        // Issue #1104: the finish reason the provider itself reported, additive and only when
        // reported, beside the synthesized `finish_reason` above which never changes. A provider
        // that reports none leaves both names absent, as before. A review drops both.
        if !review {
            if metadata.finish_reason.is_some() {
                value["provider_finish_reason"] = json!(metadata.finish_reason);
            }
            if metadata.native_finish_reason.is_some() {
                value["provider_native_finish_reason"] = json!(metadata.native_finish_reason);
            }
        }
        // Issue #947: the provider-reported billed amount, additive and only
        // when reported, as a JSON string of the decimal text the provider
        // sent (e.g. "0.012345"); an aggregator reads it as a decimal, never
        // a float. The same turn's provider_response repeats it, so an
        // aggregator counts it once per turn from this event and never adds
        // the two. It is never a price computed from token counts. An amount
        // that overlaps a registered secret is left out (unreported) rather
        // than scrubbed into a marker.
        if let Some(cost) = metadata
            .billed_cost_usd
            .as_ref()
            .and_then(|cost| cost.event_value(config.eval_events_path.as_deref()))
        {
            value["provider_billed_cost_usd"] = cost;
        }
    }
    // Issue #1006: additive and only when the reply's reader obtained and validated it, on a turn
    // that failed to parse too. The same response's provider_response repeats it; count it once
    // per turn, from this event.
    crate::providers::usage_observation::add_event_fields(
        &mut value,
        telemetry.cache_write.as_ref(),
    );
    eval_events::emit(config.eval_events_path.as_deref(), value);
    // Issue #1123: a review neither reads nor updates the process-wide undercut
    // counter, so it never joins the run's consecutive-warning streak and the
    // run's own turns before and after it are counted exactly as without it.
    if !review {
        maybe_emit_context_truncation_warning(config, &telemetry);
    }
}

fn maybe_emit_context_truncation_warning(config: &Config, telemetry: &ProviderTurnTelemetry<'_>) {
    let Some(prompt_eval_count) = telemetry.prompt_eval_count else {
        return;
    };
    let undercut = prompt_eval_count.saturating_mul(100)
        < telemetry
            .estimated_prompt_tokens
            .saturating_mul(CONTEXT_UNDERCUT_PERCENT);
    let key = format!(
        "{}:{}:{}",
        telemetry.provider,
        telemetry.model,
        telemetry.scope.as_str()
    );
    let count = {
        let mut counts = context_under_cut_counts()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let count = counts.entry(key).or_default();
        if undercut {
            *count += 1;
        } else {
            *count = 0;
        }
        *count
    };
    if undercut && count >= CONTEXT_UNDERCUT_PERSISTENCE {
        eval_events::emit(
            config.eval_events_path.as_deref(),
            json!({
                "event": "context_truncation_suspected",
                "level": "WARNING",
                "caller_scope": telemetry.scope.as_str(),
                "provider": telemetry.provider,
                "model": eval_events::body_snippet(telemetry.model),
                "estimated_prompt_tokens_sent": telemetry.estimated_prompt_tokens,
                "prompt_eval_count": prompt_eval_count,
                "eval_count": telemetry.eval_count,
                "finish_reason": telemetry.finish_reason.as_str(),
                "persistent_undercut_count": count,
                "threshold_percent": CONTEXT_UNDERCUT_PERCENT,
            }),
        );
    }
}

fn context_under_cut_counts() -> &'static Mutex<BTreeMap<String, usize>> {
    static COUNTS: OnceLock<Mutex<BTreeMap<String, usize>>> = OnceLock::new();
    COUNTS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn emit_provider_turn_timeout(
    config: &Config,
    scope: ProviderCallScope,
    provider: &str,
    model: &str,
    elapsed: Duration,
    timeout_source: &str,
    deadline_secs: u64,
) {
    eval_events::emit(
        config.eval_events_path.as_deref(),
        json!({
        "event": "provider_turn_timeout",
        "caller_scope": scope.as_str(),
        "provider": provider,
        "model": eval_events::body_snippet(model),
        "classification": scope.timeout_kind(),
        "duration_ms": elapsed.as_millis().min(u128::from(u64::MAX)) as u64,
            "timeout_secs": deadline_secs,
            "timeout_source": timeout_source,
            "prompt_layout": config.prompt_layout.as_str(),
        }),
    );
}

fn emit_provider_turn_aborted_by_user(
    config: &Config,
    scope: ProviderCallScope,
    provider: &str,
    model: &str,
    elapsed: Duration,
) {
    eval_events::emit(
        config.eval_events_path.as_deref(),
        json!({
            "event": "provider_turn_aborted_by_user",
            "caller_scope": scope.as_str(),
            "provider": provider,
            "model": eval_events::body_snippet(model),
            "classification": "aborted_by_user",
            "duration_ms": elapsed.as_millis().min(u128::from(u64::MAX)) as u64,
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Action, Provider};
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Clone)]
    struct TokenClient;

    impl ChatClient for TokenClient {
        fn label(&self) -> &str {
            "token-mock"
        }

        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }

        fn chat(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            Ok(AssistantReply {
                content: "ok".to_string(),
                tool_calls: Vec::new(),
                prompt_tokens: Some(10),
                completion_tokens: Some(2),
            })
        }
    }

    #[derive(Clone)]
    struct TimingClient;

    impl ChatClient for TimingClient {
        fn label(&self) -> &str {
            "timing-mock"
        }

        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }

        fn chat(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            Ok(AssistantReply {
                content: "ok".to_string(),
                tool_calls: Vec::new(),
                prompt_tokens: Some(16),
                completion_tokens: Some(4),
            })
        }

        fn take_response_timing(&mut self) -> Option<ResponseTiming> {
            Some(ResponseTiming {
                prompt_eval_duration: Some(4_000_000_000),
                eval_duration: Some(2_000_000_000),
                load_duration: Some(1_000_000_000),
                total_duration: Some(7_000_000_000),
            })
        }
    }

    #[derive(Clone)]
    struct PanicClient;

    impl ChatClient for PanicClient {
        fn label(&self) -> &str {
            "panic-mock"
        }

        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }

        fn chat(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            panic!("provider worker panic")
        }
    }

    #[derive(Clone)]
    struct StreamingClient {
        chat_calls: Arc<AtomicUsize>,
        stream_calls: Arc<AtomicUsize>,
    }

    impl StreamingClient {
        fn new() -> Self {
            Self {
                chat_calls: Arc::new(AtomicUsize::new(0)),
                stream_calls: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    impl ChatClient for StreamingClient {
        fn label(&self) -> &str {
            "streaming-mock"
        }

        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }

        fn supports_streaming(&self) -> bool {
            true
        }

        fn chat_stream(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
            on_chunk: &mut dyn FnMut(&str) -> anyhow::Result<()>,
        ) -> anyhow::Result<AssistantReply> {
            self.stream_calls.fetch_add(1, Ordering::SeqCst);
            on_chunk("hel")?;
            on_chunk("lo")?;
            Ok(AssistantReply::text("hello"))
        }

        fn chat(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            self.chat_calls.fetch_add(1, Ordering::SeqCst);
            Ok(AssistantReply::text("hello"))
        }
    }

    #[test]
    fn planner_scope_timeout_kinds_are_stable() {
        assert_eq!(
            ProviderCallScope::PlannerStep.timeout_kind(),
            "phase_step_planner_timeout"
        );
        assert_eq!(
            ProviderCallScope::PlannerUltra.timeout_kind(),
            "planner_ultra_timeout"
        );
    }

    #[test]
    fn a_deadline_after_a_streamed_chunk_is_not_a_retryable_timeout() {
        // Before any chunk, a deadline is the retryable timeout it always was,
        // and it is not the streamed terminal case.
        let quiet = ProviderCallOutcome {
            result: Err(anyhow!("deadline")),
            elapsed: Duration::from_secs(60),
            timed_out: true,
            aborted_by_user: false,
            deadline_after_first_chunk: false,
            stream_settlement: crate::providers::stream_deadline::Settlement::chat(60),
            response: None,
            reasoning: None,
            length_cutoff: false,
        };
        assert!(quiet.turn_timed_out(60, quiet.elapsed));
        assert!(!quiet.deadline_after_first_chunk);
        // After a chunk, the deadline error is `after_first_chunk`, so it is
        // terminal: not a timeout the loop feeds back and retries, but the
        // outcome still marks it as the streamed terminal timeout (Issue #1156).
        let cut = ProviderCallOutcome {
            result: Err(crate::providers::streaming::after_first_chunk(anyhow!(
                "deadline"
            ))),
            elapsed: Duration::from_secs(60),
            timed_out: false,
            aborted_by_user: false,
            deadline_after_first_chunk: true,
            stream_settlement: crate::providers::stream_deadline::Settlement::chat(60),
            response: None,
            reasoning: None,
            length_cutoff: false,
        };
        assert!(!cut.turn_timed_out(60, cut.elapsed));
        assert!(cut.deadline_after_first_chunk);
    }

    /// A client whose explicit opt-in enabled its transport (Issue #1142): it
    /// streams even where the visible-display rule would not select it.
    #[derive(Clone)]
    struct TransportStreamingClient {
        chat_calls: Arc<AtomicUsize>,
        stream_calls: Arc<AtomicUsize>,
    }

    impl ChatClient for TransportStreamingClient {
        fn label(&self) -> &str {
            "transport-streaming-mock"
        }

        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }

        fn supports_streaming(&self) -> bool {
            true
        }

        fn transport_streaming(&self) -> bool {
            true
        }

        fn chat_stream(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
            on_chunk: &mut dyn FnMut(&str) -> anyhow::Result<()>,
        ) -> anyhow::Result<AssistantReply> {
            self.stream_calls.fetch_add(1, Ordering::SeqCst);
            on_chunk("hi")?;
            Ok(AssistantReply::text("hi"))
        }

        fn chat(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            self.chat_calls.fetch_add(1, Ordering::SeqCst);
            Ok(AssistantReply::text("hi"))
        }
    }

    #[test]
    fn a_transport_streaming_client_streams_a_non_interactive_executor_without_rendering() {
        // No TTY, `config.stream` off (a direct action's default): the old rule
        // keeps this Executor on the batch transport. A client that enabled its
        // own transport still streams, and its raw chunks never render.
        let tmp = tempfile::tempdir().expect("tempdir");
        let config = test_config(tmp.path(), tmp.path().join("events.jsonl"), 30);
        assert!(!config.streaming_enabled());
        let mut client = TransportStreamingClient {
            chat_calls: Arc::new(AtomicUsize::new(0)),
            stream_calls: Arc::new(AtomicUsize::new(0)),
        };
        let mut chunks = Vec::new();
        let outcome = chat_with_cancel_and_stream(
            &mut client,
            &config,
            ProviderChatRequest {
                scope: ProviderCallScope::Executor,
                model: "m",
                messages: &[ConversationMessage::user("execute")],
                tools: &[],
                native_tools_enabled: false,
            },
            || false,
            &mut |chunk| {
                chunks.push(chunk.to_string());
                Ok(())
            },
        );
        assert_eq!(outcome.result.unwrap().content, "hi");
        assert!(chunks.is_empty(), "raw chunks never render without a TTY");
        assert_eq!(client.stream_calls.load(Ordering::SeqCst), 1);
        assert_eq!(client.chat_calls.load(Ordering::SeqCst), 0);
    }

    pub(super) fn test_config(
        root: &std::path::Path,
        events_path: PathBuf,
        chat_timeout_secs: u64,
    ) -> Config {
        Config {
            workspace_root: root.to_path_buf(),
            state_dir: PathBuf::from("state"),
            yes: true,
            offline: false,
            context_budget: 1000,
            model: "m".to_string(),
            provider: Provider::Ollama,
            tool_protocol: None,
            openai_api: crate::config::OpenAiApi::ChatCompletions,
            prompt_layout: crate::config::PromptLayout::Stable,
            plan_preset: crate::config::PlanPreset::None,
            intent_override: None,
            planner_model: "m".to_string(),
            planner_provider: Provider::Ollama,
            planner_think: Some(crate::config::OllamaThink::False),
            classifier_model: "m".to_string(),
            classifier_provider: Provider::Ollama,
            openai_compatible: None,
            ollama_host: "http://localhost:11434".to_string(),
            ollama_think: None,
            lm_studio_host: "http://localhost:1234".to_string(),
            num_predict: 100,
            max_iterations: 1,
            recovery_plan_auto_runs: 0,
            chat_timeout_secs,
            chat_timeout_source: "override:test".to_string(),
            field_sources: crate::config::ConfigFieldSources::default(),
            chat_retries: 1,
            stream: false,
            eval_events_path: Some(events_path),
            completion_contract_path: None,
            resume: None,
            fresh_session: false,
            no_footer: false,
            narration: crate::config::NarrationMode::Normal,
            profile: "generic".to_string(),
            profile_explicit: false,
            profile_inference: None,
            style: "default".to_string(),
            action: Action::Repl,
        }
    }

    fn serve_ollama_chat_once(listener: TcpListener) -> std::thread::JoinHandle<serde_json::Value> {
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0_u8; 16_384];
            let read = stream.read(&mut request).expect("request");
            let request = String::from_utf8_lossy(&request[..read]);
            assert!(request.starts_with("POST /api/chat "), "{request}");
            let body = request
                .split_once("\r\n\r\n")
                .map(|(_, body)| body)
                .expect("HTTP request body");
            let request_body = serde_json::from_str(body).expect("Ollama request JSON");
            let response = r#"{"model":"fixture","message":{"role":"assistant","content":"ok"},"done":true,"prompt_eval_count":4,"eval_count":1}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response.len(),
                response
            )
            .expect("response");
            request_body
        })
    }

    fn provider_turn(events_path: &std::path::Path) -> serde_json::Value {
        std::fs::read_to_string(events_path)
            .expect("events")
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|event| event["event"] == "provider_turn_duration")
            .expect("provider turn duration")
    }

    #[test]
    fn planner_ollama_call_uses_role_think_and_records_evidence() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let events_path = tmp.path().join("events.jsonl");
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let server = serve_ollama_chat_once(listener);
        let mut config = test_config(tmp.path(), events_path.clone(), 2);
        config.ollama_host = format!("http://{address}");
        config.ollama_think = None;
        config.planner_think = Some(OllamaThink::False);
        let mut client = crate::providers::client_from_config(&config, true).expect("planner");

        let outcome = chat(
            client.as_mut(),
            &config,
            ProviderCallScope::PlannerStep,
            &config.planner_model,
            &[ConversationMessage::user("plan")],
            &[],
            false,
        );

        assert_eq!(outcome.result.expect("reply").content, "ok");
        let request = server.join().expect("server");
        assert_eq!(request["think"], false);
        assert_eq!(provider_turn(&events_path)["think"], "false");
    }

    #[test]
    fn executor_ollama_call_keeps_omitted_think_default() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let events_path = tmp.path().join("events.jsonl");
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let server = serve_ollama_chat_once(listener);
        let mut config = test_config(tmp.path(), events_path.clone(), 2);
        config.ollama_host = format!("http://{address}");
        config.ollama_think = None;
        let mut client = crate::providers::client_from_config(&config, false).expect("executor");

        let outcome = chat(
            client.as_mut(),
            &config,
            ProviderCallScope::Executor,
            &config.model,
            &[ConversationMessage::user("execute")],
            &[],
            false,
        );

        assert_eq!(outcome.result.expect("reply").content, "ok");
        let request = server.join().expect("server");
        assert!(request.get("think").is_none(), "{request}");
        assert_eq!(provider_turn(&events_path)["think"], "omitted");
    }

    fn ollama_not_found(model: &str) -> anyhow::Error {
        anyhow::anyhow!(
            "Ollama request failed: HTTP 404 Not Found\nHint: Model `{model}` was not found. Run `ollama pull {model}`, then run `commandagent --doctor`."
        )
    }

    #[test]
    fn default_source_rewrites_the_missing_model_hint() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut config = test_config(tmp.path(), tmp.path().join("events.jsonl"), 2);
        config.model = crate::config::DEFAULT_MODEL.to_string();
        config.field_sources.model = "default".to_string();

        let result = apply_default_model_guidance(
            &config,
            ProviderCallScope::Executor,
            &config.model,
            None,
            Err(ollama_not_found(&config.model)),
        );

        let message = result.unwrap_err().to_string();
        assert!(message.contains("built-in default"), "{message}");
        assert!(message.contains("ollama list"), "{message}");
        assert!(!message.contains("ollama pull"), "{message}");
    }

    #[test]
    fn explicit_same_id_keeps_the_pull_hint() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut config = test_config(tmp.path(), tmp.path().join("events.jsonl"), 2);
        config.model = crate::config::DEFAULT_MODEL.to_string();
        config.field_sources.model = "flag".to_string();

        let result = apply_default_model_guidance(
            &config,
            ProviderCallScope::Executor,
            &config.model,
            None,
            Err(ollama_not_found(&config.model)),
        );

        let message = result.unwrap_err().to_string();
        assert!(message.contains("ollama pull"), "{message}");
        assert!(!message.contains("built-in default"), "{message}");
    }

    #[test]
    fn inherited_planner_follows_the_executor_source() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut config = test_config(tmp.path(), tmp.path().join("events.jsonl"), 2);
        config.model = crate::config::DEFAULT_MODEL.to_string();
        config.planner_model = crate::config::DEFAULT_MODEL.to_string();
        config.field_sources.planner_model = "default".to_string();
        config.field_sources.model = "preset:same".to_string();

        let explicit = apply_default_model_guidance(
            &config,
            ProviderCallScope::PlannerStep,
            &config.planner_model,
            None,
            Err(ollama_not_found(&config.planner_model)),
        )
        .unwrap_err()
        .to_string();
        assert!(explicit.contains("ollama pull"), "{explicit}");
        assert!(!explicit.contains("built-in default"), "{explicit}");

        config.field_sources.model = "default".to_string();
        let inherited = apply_default_model_guidance(
            &config,
            ProviderCallScope::PlannerStep,
            &config.planner_model,
            None,
            Err(ollama_not_found(&config.planner_model)),
        )
        .unwrap_err()
        .to_string();
        assert!(inherited.contains("built-in default"), "{inherited}");
        assert!(!inherited.contains("ollama pull"), "{inherited}");
    }

    fn classifier_overrides(config: &Config) -> Option<ProviderCallOverrides> {
        Some(ProviderCallOverrides::classifier(config))
    }

    #[test]
    fn classifier_explicit_same_id_keeps_the_pull_hint() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut config = test_config(tmp.path(), tmp.path().join("events.jsonl"), 2);
        config.classifier_model = crate::config::DEFAULT_MODEL.to_string();
        config.field_sources.classifier_model = "preset:same".to_string();
        config.planner_model = "planner".to_string();
        config.field_sources.planner_model = "default".to_string();

        let message = apply_default_model_guidance(
            &config,
            ProviderCallScope::PlannerStep,
            &config.classifier_model,
            classifier_overrides(&config),
            Err(ollama_not_found(&config.classifier_model)),
        )
        .unwrap_err()
        .to_string();

        assert!(message.contains("ollama pull"), "{message}");
        assert!(!message.contains("built-in default"), "{message}");
    }

    #[test]
    fn classifier_explicit_different_id_keeps_the_pull_hint() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut config = test_config(tmp.path(), tmp.path().join("events.jsonl"), 2);
        config.classifier_model = "classifier:latest".to_string();
        config.field_sources.classifier_model = "preset:fast".to_string();
        config.planner_model = crate::config::DEFAULT_MODEL.to_string();
        config.field_sources.planner_model = "default".to_string();

        let message = apply_default_model_guidance(
            &config,
            ProviderCallScope::PlannerStep,
            &config.classifier_model,
            classifier_overrides(&config),
            Err(ollama_not_found(&config.classifier_model)),
        )
        .unwrap_err()
        .to_string();

        assert!(message.contains("ollama pull"), "{message}");
        assert!(!message.contains("built-in default"), "{message}");
    }

    #[test]
    fn inherited_classifier_with_missing_default_gets_the_guidance() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut config = test_config(tmp.path(), tmp.path().join("events.jsonl"), 2);
        config.model = crate::config::DEFAULT_MODEL.to_string();
        config.field_sources.model = "default".to_string();
        config.planner_model = crate::config::DEFAULT_MODEL.to_string();
        config.field_sources.planner_model = "default".to_string();
        config.classifier_model = crate::config::DEFAULT_MODEL.to_string();
        config.field_sources.classifier_model = "default:planner".to_string();

        let message = apply_default_model_guidance(
            &config,
            ProviderCallScope::PlannerStep,
            &config.classifier_model,
            classifier_overrides(&config),
            Err(ollama_not_found(&config.classifier_model)),
        )
        .unwrap_err()
        .to_string();

        assert!(message.contains("built-in default"), "{message}");
        assert!(message.contains("ollama list"), "{message}");
        assert!(!message.contains("ollama pull"), "{message}");
    }

    #[test]
    fn inherited_classifier_with_explicit_planner_keeps_the_pull_hint() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut config = test_config(tmp.path(), tmp.path().join("events.jsonl"), 2);
        config.model = crate::config::DEFAULT_MODEL.to_string();
        config.field_sources.model = "default".to_string();
        config.planner_model = crate::config::DEFAULT_MODEL.to_string();
        config.field_sources.planner_model = "flag".to_string();
        config.classifier_model = crate::config::DEFAULT_MODEL.to_string();
        config.field_sources.classifier_model = "default:planner".to_string();

        let message = apply_default_model_guidance(
            &config,
            ProviderCallScope::PlannerStep,
            &config.classifier_model,
            classifier_overrides(&config),
            Err(ollama_not_found(&config.classifier_model)),
        )
        .unwrap_err()
        .to_string();

        assert!(message.contains("ollama pull"), "{message}");
        assert!(!message.contains("built-in default"), "{message}");
    }

    struct OllamaGuidanceMock {
        host: String,
        chat_hits: Arc<AtomicUsize>,
        tags_hits: Arc<AtomicUsize>,
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl OllamaGuidanceMock {
        fn spawn(tags_body: &'static str, tags_delay: Duration) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
            let host = format!("http://{}", listener.local_addr().expect("address"));
            listener.set_nonblocking(true).expect("nonblocking");
            let chat_hits = Arc::new(AtomicUsize::new(0));
            let tags_hits = Arc::new(AtomicUsize::new(0));
            let stop = Arc::new(AtomicBool::new(false));
            let (chat, tags, flag) = (chat_hits.clone(), tags_hits.clone(), stop.clone());
            let thread = std::thread::spawn(move || {
                while !flag.load(Ordering::SeqCst) {
                    let Ok((mut stream, _)) = listener.accept() else {
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    };
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let mut data = Vec::new();
                    let mut buffer = [0_u8; 4096];
                    while !data.windows(4).any(|window| window == b"\r\n\r\n") {
                        match stream.read(&mut buffer) {
                            Ok(0) | Err(_) => break,
                            Ok(read) => data.extend_from_slice(&buffer[..read]),
                        }
                    }
                    let request = String::from_utf8_lossy(&data);
                    if request.starts_with("GET /api/tags ") {
                        tags.fetch_add(1, Ordering::SeqCst);
                        let until = Instant::now() + tags_delay;
                        while Instant::now() < until && !flag.load(Ordering::SeqCst) {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        let body = tags_body;
                        let _ = write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                    } else if request.starts_with("POST /api/chat ") {
                        chat.fetch_add(1, Ordering::SeqCst);
                        let body = r#"{"error":"model not found"}"#;
                        let _ = write!(
                            stream,
                            "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                    } else {
                        let _ = write!(
                            stream,
                            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                    }
                }
            });
            Self {
                host,
                chat_hits,
                tags_hits,
                stop,
                thread: Some(thread),
            }
        }

        fn stop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }

        fn chat_hits(&self) -> usize {
            self.chat_hits.load(Ordering::SeqCst)
        }

        fn tags_hits(&self) -> usize {
            self.tags_hits.load(Ordering::SeqCst)
        }
    }

    impl Drop for OllamaGuidanceMock {
        fn drop(&mut self) {
            self.stop();
        }
    }

    fn run_ollama_guidance_chat(
        config: &mut Config,
        mock: &OllamaGuidanceMock,
        scope: ProviderCallScope,
    ) -> ProviderCallOutcome {
        config.ollama_host = mock.host.clone();
        config.chat_retries = 0;
        let mut client =
            crate::providers::client_from_config(config, false).expect("ollama client");
        chat(
            client.as_mut(),
            config,
            scope,
            &config.model,
            &[ConversationMessage::user("hello")],
            &[],
            false,
        )
    }

    #[test]
    fn default_source_probes_tags_once_and_lists_models_in_the_production_path() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut mock = OllamaGuidanceMock::spawn(
            r#"{"models":[{"name":"qwen3:latest"},{"name":"llama3:8b"}]}"#,
            Duration::ZERO,
        );
        let mut config = test_config(tmp.path(), tmp.path().join("events.jsonl"), 2);
        config.model = crate::config::DEFAULT_MODEL.to_string();
        config.field_sources.model = "default".to_string();

        let outcome = run_ollama_guidance_chat(&mut config, &mock, ProviderCallScope::Executor);
        let message = outcome.result.expect_err("guidance").to_string();
        mock.stop();

        assert!(message.contains("built-in default"), "{message}");
        assert!(message.contains("`qwen3:latest`"), "{message}");
        assert!(message.contains("`llama3:8b`"), "{message}");
        assert!(message.contains("commandagent --init"), "{message}");
        assert!(message.contains("ollama list"), "{message}");
        assert!(!message.contains("ollama pull"), "{message}");
        assert_eq!(mock.chat_hits(), 1);
        assert_eq!(mock.tags_hits(), 1);
    }

    #[test]
    fn explicit_flag_or_preset_404_does_not_probe_tags_and_keeps_pull_guidance() {
        for source in ["flag", "preset:same"] {
            let tmp = tempfile::tempdir().expect("tempdir");
            let mut mock = OllamaGuidanceMock::spawn(
                r#"{"models":[{"name":"qwen3:latest"}]}"#,
                Duration::ZERO,
            );
            let mut config = test_config(tmp.path(), tmp.path().join("events.jsonl"), 2);
            config.model = crate::config::DEFAULT_MODEL.to_string();
            config.field_sources.model = source.to_string();

            let outcome = run_ollama_guidance_chat(&mut config, &mock, ProviderCallScope::Executor);
            let message = outcome.result.expect_err("404").to_string();
            mock.stop();

            assert!(message.contains("ollama pull"), "{source}: {message}");
            assert!(!message.contains("built-in default"), "{source}: {message}");
            assert_eq!(mock.chat_hits(), 1, "{source}");
            assert_eq!(mock.tags_hits(), 0, "{source}");
        }
    }

    #[test]
    fn offline_default_404_still_probes_the_loopback_host() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut mock =
            OllamaGuidanceMock::spawn(r#"{"models":[{"name":"qwen3:latest"}]}"#, Duration::ZERO);
        let mut config = test_config(tmp.path(), tmp.path().join("events.jsonl"), 2);
        config.model = crate::config::DEFAULT_MODEL.to_string();
        config.field_sources.model = "default".to_string();
        config.offline = true;

        let outcome = run_ollama_guidance_chat(&mut config, &mock, ProviderCallScope::Executor);
        let message = outcome.result.expect_err("guidance").to_string();
        mock.stop();

        assert!(message.contains("`qwen3:latest`"), "{message}");
        assert!(message.contains("commandagent --init"), "{message}");
        assert!(!message.contains("ollama pull"), "{message}");
        assert_eq!(mock.chat_hits(), 1);
        assert_eq!(mock.tags_hits(), 1);
    }

    #[test]
    fn offline_default_404_does_not_probe_a_non_loopback_host() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut mock =
            OllamaGuidanceMock::spawn(r#"{"models":[{"name":"qwen3:latest"}]}"#, Duration::ZERO);
        let mut config = test_config(tmp.path(), tmp.path().join("events.jsonl"), 2);
        config.model = crate::config::DEFAULT_MODEL.to_string();
        config.field_sources.model = "default".to_string();
        config.offline = true;
        config.ollama_host = mock.host.replacen("127.0.0.1", "0.0.0.0", 1);
        config.chat_retries = 0;
        let mut client =
            crate::providers::client_from_config(&config, false).expect("ollama client");

        let outcome = chat(
            client.as_mut(),
            &config,
            ProviderCallScope::Executor,
            &config.model,
            &[ConversationMessage::user("hello")],
            &[],
            false,
        );
        let message = outcome.result.expect_err("guidance").to_string();
        mock.stop();

        assert!(message.contains("built-in default"), "{message}");
        assert!(message.contains("ollama list"), "{message}");
        assert!(!message.contains("qwen3:latest"), "{message}");
        assert!(!message.contains("ollama pull"), "{message}");
        assert_eq!(mock.chat_hits(), 1);
        assert_eq!(mock.tags_hits(), 0);
    }

    #[test]
    fn review_single_shot_does_not_probe_tags() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut mock =
            OllamaGuidanceMock::spawn(r#"{"models":[{"name":"qwen3:latest"}]}"#, Duration::ZERO);
        let mut config = test_config(tmp.path(), tmp.path().join("events.jsonl"), 2);
        config.model = crate::config::DEFAULT_MODEL.to_string();
        config.field_sources.model = "default".to_string();
        config.ollama_host = mock.host.clone();
        config.chat_retries = 0;
        let mut client =
            crate::providers::client_from_config(&config, false).expect("ollama client");

        let outcome = chat_with_cancel_single_shot(
            client.as_mut(),
            &config,
            ProviderChatRequest {
                scope: ProviderCallScope::Executor,
                model: &config.model,
                messages: &[ConversationMessage::user("review")],
                tools: &[],
                native_tools_enabled: false,
            },
            || false,
        );
        let message = outcome.result.expect_err("guidance").to_string();
        mock.stop();

        assert!(message.contains("built-in default"), "{message}");
        assert!(message.contains("ollama list"), "{message}");
        assert!(!message.contains("`qwen3:latest`"), "{message}");
        assert!(!message.contains("ollama pull"), "{message}");
        assert_eq!(mock.chat_hits(), 1);
        assert_eq!(mock.tags_hits(), 0);
    }

    #[test]
    fn short_timeout_404_is_not_classified_as_a_timeout_when_tags_probe_is_slow() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut mock = OllamaGuidanceMock::spawn(
            r#"{"models":[{"name":"qwen3:latest"}]}"#,
            Duration::from_millis(1300),
        );
        let mut config = test_config(tmp.path(), tmp.path().join("events.jsonl"), 1);
        config.model = crate::config::DEFAULT_MODEL.to_string();
        config.field_sources.model = "default".to_string();

        let started = Instant::now();
        let outcome = run_ollama_guidance_chat(&mut config, &mock, ProviderCallScope::Executor);
        let wall = started.elapsed();
        let message = outcome.result.as_ref().expect_err("guidance").to_string();
        mock.stop();

        assert!(message.contains("`qwen3:latest`"), "{message}");
        assert!(!message.contains("ollama pull"), "{message}");
        assert!(
            outcome.elapsed < Duration::from_millis(500),
            "{:?}",
            outcome.elapsed
        );
        assert!(wall >= Duration::from_millis(1200), "{wall:?}");
        assert!(!outcome.turn_timed_out(config.chat_timeout_secs, outcome.elapsed));
        assert!(!outcome.timed_out);
        assert_eq!(mock.chat_hits(), 1);
        assert_eq!(mock.tags_hits(), 1);
    }

    #[derive(Clone)]
    struct NotFoundOllamaClient;

    impl ChatClient for NotFoundOllamaClient {
        fn label(&self) -> &str {
            "ollama"
        }

        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }

        fn supports_native_tools(&self, _model: &str) -> bool {
            true
        }

        fn single_shot(&mut self) -> anyhow::Result<()> {
            Ok(())
        }

        fn chat(
            &mut self,
            model: &str,
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            Err(ollama_not_found(model))
        }
    }

    const RUN_BUDGET_PROBE_CHILD: &str = "PROVIDER_CALL_RUN_BUDGET_PROBE_CHILD";

    #[test]
    fn run_budget_selected_skips_the_tags_probe() {
        let sandbox = tempfile::tempdir().expect("sandbox");
        let home = sandbox.path().join("home");
        std::fs::create_dir_all(&home).expect("home");
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "provider_call::tests::run_budget_probe_child",
                "--nocapture",
                "--test-threads=1",
            ])
            .env_clear()
            .env("HOME", &home)
            .env(RUN_BUDGET_PROBE_CHILD, "1")
            .env("COMMANDAGENT_RUN_BUDGET", "wallet-selected-976")
            .output()
            .expect("spawn child test");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "isolated child failed:\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn run_budget_probe_child() {
        if std::env::var_os(RUN_BUDGET_PROBE_CHILD).is_none() {
            return;
        }
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut mock =
            OllamaGuidanceMock::spawn(r#"{"models":[{"name":"qwen3:latest"}]}"#, Duration::ZERO);
        let mut config = test_config(tmp.path(), tmp.path().join("events.jsonl"), 2);
        config.model = crate::config::DEFAULT_MODEL.to_string();
        config.field_sources.model = "default".to_string();
        config.ollama_host = mock.host.clone();
        let mut client = NotFoundOllamaClient;

        let outcome = chat(
            &mut client,
            &config,
            ProviderCallScope::Executor,
            &config.model,
            &[ConversationMessage::user("hello")],
            &[],
            false,
        );
        let message = outcome.result.expect_err("guidance").to_string();
        mock.stop();

        assert!(message.contains("built-in default"), "{message}");
        assert!(message.contains("ollama list"), "{message}");
        assert!(!message.contains("qwen3:latest"), "{message}");
        assert!(!message.contains("ollama pull"), "{message}");
        assert_eq!(mock.chat_hits(), 0);
        assert_eq!(mock.tags_hits(), 0);
    }

    #[test]
    fn classifier_ollama_call_forces_think_false_and_caps_num_predict() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let events_path = tmp.path().join("events.jsonl");
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let server = serve_ollama_chat_once(listener);
        let mut config = test_config(tmp.path(), events_path.clone(), 2);
        config.ollama_host = format!("http://{address}");
        config.num_predict = 8_192;
        config.planner_think = Some(OllamaThink::High);
        config.classifier_model = "classifier".to_string();
        let mut planner = crate::providers::client_from_config(&config, true).expect("planner");

        let outcome = chat_with_cancel_and_response_limit_and_overrides(
            planner.as_mut(),
            &config,
            ProviderChatRequest {
                scope: ProviderCallScope::PlannerStep,
                model: &config.classifier_model,
                messages: &[ConversationMessage::user("classify")],
                tools: &[],
                native_tools_enabled: false,
            },
            || false,
            512,
            ProviderCallOverrides::classifier(&config),
        );

        assert_eq!(outcome.result.expect("reply").content, "ok");
        let request = server.join().expect("server");
        assert_eq!(request["model"], "classifier");
        assert_eq!(request["think"], false);
        assert_eq!(
            request["options"]["num_predict"],
            CLASSIFIER_NUM_PREDICT_CAP
        );
        assert_eq!(provider_turn(&events_path)["think"], "false");
    }

    /// Issue #1173: a preset may raise the executor output limit for a thinking
    /// model. From a synthetic preset that resolves `num_predict` to `16384`,
    /// the Classifier role still sends the literal 64-token cap, not the
    /// resolved preset value.
    ///
    /// It runs in a child process with a cleared environment, an empty synthetic
    /// `HOME`, and a decoy `COMMANDAGENT_EVAL_EVENTS`, so neither a same-named
    /// preset in the executor's `HOME` nor that variable can supply the
    /// provider, the connection target, or the event file. The non-zero
    /// `CLASSIFIER_TEST_ENV` marks the child run.
    #[test]
    fn classifier_cap_survives_a_preset_raised_num_predict() {
        let sandbox = tempfile::tempdir().expect("sandbox");
        let home = sandbox.path().join("home");
        std::fs::create_dir_all(&home).expect("home");
        let decoy_events = sandbox.path().join("decoy-events.jsonl");
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "provider_call::tests::classifier_cap_child",
                "--nocapture",
            ])
            .env_clear()
            .env("HOME", &home)
            // A decoy event target: the child must write to its own file instead.
            .env("COMMANDAGENT_EVAL_EVENTS", &decoy_events)
            .env("CLASSIFIER_TEST_ENV", "1")
            .output()
            .expect("spawn child test");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "isolated child failed:\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        // The empty synthetic HOME holds no preset, so the executor's own
        // configuration never reached the child; nothing was appended to the
        // decoy event file either.
        assert!(
            !home.join(".commandagent/config.toml").exists(),
            "the synthetic HOME must stay empty"
        );
        assert!(
            !decoy_events.exists(),
            "the child wrote to the decoy COMMANDAGENT_EVAL_EVENTS file"
        );
    }

    /// The isolated half of [`classifier_cap_survives_a_preset_raised_num_predict`];
    /// a no-op in the parent run.
    #[test]
    fn classifier_cap_child() {
        if std::env::var_os("CLASSIFIER_TEST_ENV").is_none() {
            return;
        }
        // The workspace preset declares only `num_predict`, so the provider must
        // come from the default, never from a same-named preset in `HOME`. The
        // event file is this run's own, replacing any inherited
        // `COMMANDAGENT_EVAL_EVENTS` target.
        let work = tempfile::tempdir().expect("work");
        std::fs::create_dir_all(work.path().join(".commandagent")).expect("preset dir");
        std::fs::write(
            work.path().join(".commandagent/config.toml"),
            "[preset.thinking]\nnum_predict = 16384\n",
        )
        .expect("preset file");
        let events_path = work.path().join("events.jsonl");

        let parsed = crate::provider_cli::parse_from([
            "commandagent",
            "--cwd",
            &work.path().to_string_lossy(),
            "--preset",
            "thinking",
        ])
        .expect("parse");
        let mut config =
            Config::from_cli_with_provider_options(parsed.cli, parsed.provider_options)
                .expect("config from preset");
        assert_eq!(
            config.num_predict, 16_384,
            "the preset must raise the limit"
        );
        assert_eq!(config.field_sources.num_predict, "preset:thinking");
        // An empty HOME and a workspace preset that names no provider leave every
        // other field at its built-in default. These fail if a same-named preset
        // in the executor's HOME were consulted (for example a `provider`,
        // `base_url`, or `context_budget` declared there).
        assert_eq!(config.provider, Provider::Ollama);
        assert_eq!(config.field_sources.provider, "default");
        assert_eq!(config.context_budget, crate::config::DEFAULT_CONTEXT_BUDGET);
        assert!(
            config.openai_compatible.is_none(),
            "no compatible provider/base_url may come from HOME"
        );
        config.eval_events_path = Some(events_path.clone());

        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let server = serve_ollama_chat_once(listener);
        config.ollama_host = format!("http://{address}");
        config.classifier_model = "classifier".to_string();
        let mut planner = crate::providers::client_from_config(&config, true).expect("planner");

        let outcome = chat_with_cancel_and_response_limit_and_overrides(
            planner.as_mut(),
            &config,
            ProviderChatRequest {
                scope: ProviderCallScope::PlannerStep,
                model: &config.classifier_model,
                messages: &[ConversationMessage::user("classify")],
                tools: &[],
                native_tools_enabled: false,
            },
            || false,
            512,
            ProviderCallOverrides::classifier(&config),
        );

        assert!(outcome.result.is_ok());
        let request = server.join().expect("server");
        assert_eq!(
            request["options"]["num_predict"], 64,
            "the classifier cap is a literal 64, not the preset value"
        );
        // The turn's event landed in this run's own file.
        assert_eq!(
            provider_turn(&events_path)["event"],
            "provider_turn_duration"
        );
    }

    #[test]
    fn openai_error_redacts_key_across_chokepoint_outputs() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let events_path = tmp.path().join("events.jsonl");
        let mut config = test_config(tmp.path(), events_path.clone(), 2);
        config.provider = Provider::Openai;
        config.model = "gpt-5.6-luna".to_string();
        let secret = "sk-proj-deliberate-redaction-secret-123456789";
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let secret_for_server = secret.to_string();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0_u8; 8192];
            let read = stream.read(&mut request).expect("request");
            let request = String::from_utf8_lossy(&request[..read]);
            assert!(request.starts_with("POST /v1/chat/completions "));
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains(&format!("authorization: bearer {secret_for_server}"))
            );
            let body = format!(r#"{{"error":"reflected {secret_for_server}"}}"#);
            write!(
                stream,
                "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .expect("response");
        });
        let mut client = crate::providers::openai::OpenAiClient::for_test(
            secret,
            format!("http://{address}"),
            Some(events_path.clone()),
        );

        let outcome = chat(
            &mut client,
            &config,
            ProviderCallScope::Executor,
            &config.model,
            &[ConversationMessage::user("hello")],
            &[],
            false,
        );
        let error = outcome.result.unwrap_err().to_string();
        crate::eval_events::write_run_summary(Some(&events_path), &error);
        server.join().expect("server");

        let outputs = format!(
            "{error}\n{}\n{}\n{client:?}",
            std::fs::read_to_string(&events_path).expect("events"),
            std::fs::read_to_string(tmp.path().join("summary.md")).expect("summary")
        );
        assert!(!outputs.contains(secret), "secret leaked: {outputs}");
        assert!(outputs.contains("<redacted>"), "{outputs}");
    }

    #[test]
    fn openai_response_metadata_reaches_provider_turn_event() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let events_path = tmp.path().join("events.jsonl");
        let mut config = test_config(tmp.path(), events_path.clone(), 2);
        config.provider = Provider::Openai;
        config.model = "gpt-5.6-luna".to_string();
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0_u8; 8192];
            let _ = stream.read(&mut request).expect("request");
            let body = r#"{"id":"chatcmpl-f0","model":"gpt-5.6-luna-2026-07-31","created":1785456000,"system_fingerprint":"fp_f0","service_tier":"default","choices":[{"message":{"content":"hello"}}],"usage":{"prompt_tokens":3,"completion_tokens":1}}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .expect("response");
        });
        let mut client = crate::providers::openai::OpenAiClient::for_test(
            "sk-test-only-not-real-123456789",
            format!("http://{address}"),
            Some(events_path.clone()),
        );

        let outcome = chat(
            &mut client,
            &config,
            ProviderCallScope::Executor,
            &config.model,
            &[ConversationMessage::user("hello")],
            &[],
            false,
        );
        server.join().expect("server");
        assert_eq!(outcome.result.unwrap().content, "hello");
        let events = std::fs::read_to_string(events_path).expect("events");
        let turn = events
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|event| event["event"] == "provider_turn_duration")
            .expect("provider turn event");
        assert_eq!(turn["provider_response_id"], "chatcmpl-f0");
        assert_eq!(turn["provider_model_id"], "gpt-5.6-luna-2026-07-31");
        assert_eq!(turn["system_fingerprint"], "fp_f0");
        assert_eq!(turn["provider_created_epoch"], 1_785_456_000_i64);
        assert_eq!(turn["provider_service_tier"], "default");
    }

    /// Issue #1123: a review's turn keeps the integer `provider_created_epoch` and
    /// the numeric token counts, and drops the free-text metadata.
    #[test]
    fn review_turn_keeps_the_created_epoch_but_drops_the_free_text_metadata() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let events_path = tmp.path().join("events.jsonl");
        let mut config = test_config(tmp.path(), events_path.clone(), 2);
        config.provider = Provider::Openai;
        config.model = "gpt-review".to_string();
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0_u8; 8192];
            let _ = stream.read(&mut request).expect("request");
            let body = r#"{"id":"chatcmpl-SECRET","model":"model-SECRET","created":1785456000,"system_fingerprint":"fp_SECRET","service_tier":"tier_SECRET","choices":[{"message":{"content":"hello"}}],"usage":{"prompt_tokens":3,"completion_tokens":1}}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .expect("response");
        });
        let mut client = crate::providers::openai::OpenAiClient::for_test(
            "sk-test-only-not-real-123456789",
            format!("http://{address}"),
            Some(events_path.clone()),
        );
        let outcome = chat_with_cancel_single_shot(
            &mut client,
            &config,
            ProviderChatRequest {
                scope: ProviderCallScope::Executor,
                model: &config.model,
                messages: &[ConversationMessage::user("hello")],
                tools: &[],
                native_tools_enabled: false,
            },
            || false,
        );
        server.join().expect("server");
        assert_eq!(outcome.result.unwrap().content, "hello");
        let events = std::fs::read_to_string(events_path).expect("events");
        let turn = events
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|event| event["event"] == "provider_turn_duration")
            .expect("provider turn event");
        // The integer epoch stays, as do the numeric token counts.
        assert_eq!(turn["provider_created_epoch"], 1_785_456_000_i64);
        assert_eq!(turn["prompt_eval_count"], 3);
        assert_eq!(turn["eval_count"], 1);
        // The free-text metadata is gone.
        for key in [
            "provider_response_id",
            "provider_model_id",
            "system_fingerprint",
            "provider_service_tier",
            "provider_finish_reason",
            "provider_native_finish_reason",
        ] {
            assert!(turn.get(key).is_none(), "{key} present: {turn}");
        }
        assert!(!events.contains("SECRET"), "free text leaked: {events}");
    }

    #[test]
    fn openai_responses_reasoning_usage_reaches_provider_turn_event() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let events_path = tmp.path().join("events.jsonl");
        let mut config = test_config(tmp.path(), events_path.clone(), 2);
        config.provider = Provider::Openai;
        config.openai_api = crate::config::OpenAiApi::Responses;
        config.model = "gpt-5.6-luna".to_string();
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0_u8; 8192];
            let _ = stream.read(&mut request).expect("request");
            let body = r#"{"id":"resp-f0b","model":"gpt-5.6-luna-2026-08-01","created_at":1785542400,"service_tier":"default","output":[{"type":"message","content":[{"type":"output_text","text":"hello"}]}],"usage":{"input_tokens":8,"input_tokens_details":{"cached_tokens":3},"output_tokens":6,"output_tokens_details":{"reasoning_tokens":4},"total_tokens":14}}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .expect("response");
        });
        let mut client = crate::providers::openai::OpenAiClient::for_test_responses(
            "sk-test-only-not-real-123456789",
            format!("http://{address}"),
            Some(events_path.clone()),
        );

        let outcome = chat(
            &mut client,
            &config,
            ProviderCallScope::Executor,
            &config.model,
            &[ConversationMessage::user("hello")],
            &[],
            false,
        );
        server.join().expect("server");
        assert_eq!(outcome.result.unwrap().content, "hello");
        let events = std::fs::read_to_string(events_path).expect("events");
        let turn = events
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|event| event["event"] == "provider_turn_duration")
            .expect("provider turn event");
        assert_eq!(turn["provider_response_id"], "resp-f0b");
        assert_eq!(turn["provider_reasoning_tokens"], 4);
        assert_eq!(turn["provider_cached_input_tokens"], 3);
        assert_eq!(turn["provider_total_tokens"], 14);
    }

    #[test]
    fn lm_studio_requested_and_returned_model_ids_reach_turn_event() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let events_path = tmp.path().join("events.jsonl");
        let mut config = test_config(tmp.path(), events_path.clone(), 2);
        config.provider = Provider::LmStudio;
        config.model = "qwen3.5-9b-mlx".to_string();
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0_u8; 8192];
            let _ = stream.read(&mut request).expect("request");
            let body = r#"{"id":"chatcmpl-local","model":"qwen3.5-9b-mlx@4bit","created":1787000000,"system_fingerprint":"lm-runtime-1","choices":[{"message":{"content":"hello"}}],"usage":{"prompt_tokens":3,"completion_tokens":1}}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .expect("response");
        });
        let mut client = crate::providers::lm_studio::LmStudioClient::new(
            format!("http://{address}"),
            None,
            2,
            128,
            0,
            crate::config::OpenAiApi::ChatCompletions,
            Some(events_path.clone()),
        )
        .expect("LM Studio client");

        let outcome = chat(
            &mut client,
            &config,
            ProviderCallScope::Executor,
            &config.model,
            &[ConversationMessage::user("hello")],
            &[],
            false,
        );
        server.join().expect("server");
        assert_eq!(outcome.result.unwrap().content, "hello");
        let events = std::fs::read_to_string(events_path).expect("events");
        let turn = events
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|event| event["event"] == "provider_turn_duration")
            .expect("provider turn event");
        assert_eq!(turn["model"], "qwen3.5-9b-mlx");
        assert_eq!(turn["provider_model_id"], "qwen3.5-9b-mlx@4bit");
        assert_eq!(turn["system_fingerprint"], "lm-runtime-1");
    }

    #[test]
    fn cloned_provider_call_resumes_worker_panic_on_caller_thread() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let events_path = tmp.path().join("events.jsonl");
        let config = test_config(tmp.path(), events_path.clone(), 30);
        let mut client = PanicClient;

        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = chat(
                &mut client,
                &config,
                ProviderCallScope::Executor,
                "m",
                &[ConversationMessage::user("execute".to_string())],
                &[],
                false,
            );
        }));

        assert!(panic.is_err());
        let events = std::fs::read_to_string(events_path).expect("events");
        assert!(events.contains("\"event\":\"provider_turn_duration\""));
        assert!(events.contains("\"finish_reason\":\"panic\""));
        assert!(events.contains("\"ok\":false"));
    }

    #[test]
    fn streaming_worker_delivers_incremental_chunks_and_same_final_reply() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let events_path = tmp.path().join("events.jsonl");
        let mut config = test_config(tmp.path(), events_path, 30);
        config.stream = true;
        let mut client = StreamingClient::new();
        let mut chunks = Vec::new();
        let outcome = chat_with_cancel_inner(
            &mut client,
            &config,
            ProviderChatRequest {
                scope: ProviderCallScope::Executor,
                model: "m",
                messages: &[ConversationMessage::user("prompt")],
                tools: &[],
                native_tools_enabled: false,
            },
            || false,
            None,
            true,
            Some(&mut |chunk| {
                chunks.push(chunk.to_string());
                Ok(())
            }),
            false,
        );
        assert_eq!(outcome.result.unwrap().content, "hello");
        assert_eq!(chunks, ["hel", "lo"]);
        assert_eq!(client.stream_calls.load(Ordering::SeqCst), 1);
        assert_eq!(client.chat_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn display_stream_callback_is_scrubbed_across_chunk_boundaries() {
        const CANARY: &str = "H01_CANARY_JwtStyle_NonPrefix_29486";
        let tmp = tempfile::tempdir().expect("tempdir");
        let events = tmp.path().join("events.jsonl");
        let mut config = test_config(tmp.path(), events.clone(), 30);
        config.stream = true;
        let mut catalog = crate::sensitive_data::SecretCatalog::new();
        catalog.register(CANARY);
        crate::sensitive_data::install_scope(catalog, Some(tmp.path()), Some(&events));

        #[derive(Clone)]
        struct CanaryStreamingClient {
            seen: Arc<Mutex<Vec<ConversationMessage>>>,
        }
        impl ChatClient for CanaryStreamingClient {
            fn label(&self) -> &str {
                "canary-streaming-mock"
            }
            fn boxed_clone(&self) -> Box<dyn ChatClient> {
                Box::new(self.clone())
            }
            fn supports_streaming(&self) -> bool {
                true
            }
            fn chat(
                &mut self,
                _model: &str,
                _messages: &[ConversationMessage],
                _tools: &[ToolSpec],
                _native_tools_enabled: bool,
            ) -> anyhow::Result<AssistantReply> {
                Ok(AssistantReply::text("batch"))
            }
            fn chat_stream(
                &mut self,
                _model: &str,
                messages: &[ConversationMessage],
                _tools: &[ToolSpec],
                _native_tools_enabled: bool,
                on_chunk: &mut dyn FnMut(&str) -> anyhow::Result<()>,
            ) -> anyhow::Result<AssistantReply> {
                *self.seen.lock().unwrap() = messages.to_vec();
                on_chunk("before ")?;
                on_chunk(&CANARY[..7])?;
                on_chunk(&CANARY[7..])?;
                on_chunk(" after")?;
                Ok(AssistantReply::text("before after"))
            }
        }

        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut client = CanaryStreamingClient { seen: seen.clone() };
        let messages = vec![ConversationMessage::user(format!("hook {CANARY}"))];
        let mut chunks = Vec::new();
        let outcome = chat_with_cancel_inner(
            &mut client,
            &config,
            ProviderChatRequest {
                scope: ProviderCallScope::Executor,
                model: "m",
                messages: &messages,
                tools: &[],
                native_tools_enabled: false,
            },
            || false,
            None,
            true,
            Some(&mut |chunk| {
                chunks.push(chunk.to_string());
                Ok(())
            }),
            false,
        );

        assert!(outcome.result.is_ok());
        let display = chunks.concat();
        assert!(!display.contains(CANARY), "{display}");
        assert_eq!(display, "before <redacted> after");
        let sent = seen.lock().unwrap().clone();
        assert!(!sent[0].content.contains(CANARY));
        assert!(sent[0].content.contains("<redacted>"));
        crate::sensitive_data::reset_scopes_for_tests();
    }

    #[test]
    fn planner_scopes_stream_transport_without_forwarding_machine_chunks() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let config = test_config(tmp.path(), tmp.path().join("events.jsonl"), 30);
        let mut client = StreamingClient::new();

        for scope in [
            ProviderCallScope::PlannerStep,
            ProviderCallScope::PlannerUltra,
        ] {
            let mut chunks = Vec::new();
            let outcome = chat_with_cancel_and_stream(
                &mut client,
                &config,
                ProviderChatRequest {
                    scope,
                    model: "m",
                    messages: &[ConversationMessage::user("plan")],
                    tools: &[],
                    native_tools_enabled: false,
                },
                || false,
                &mut |chunk| {
                    chunks.push(chunk.to_string());
                    Ok(())
                },
            );

            assert_eq!(outcome.result.unwrap().content, "hello");
            assert!(chunks.is_empty(), "scope={}", scope.as_str());
        }
        assert_eq!(client.stream_calls.load(Ordering::SeqCst), 2);
        assert_eq!(client.chat_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn disabled_visible_streaming_keeps_executor_on_batch_transport() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let config = test_config(tmp.path(), tmp.path().join("events.jsonl"), 30);
        let mut client = StreamingClient::new();
        let mut chunks = Vec::new();

        let outcome = chat_with_cancel_and_stream(
            &mut client,
            &config,
            ProviderChatRequest {
                scope: ProviderCallScope::Executor,
                model: "m",
                messages: &[ConversationMessage::user("execute")],
                tools: &[],
                native_tools_enabled: false,
            },
            || false,
            &mut |chunk| {
                chunks.push(chunk.to_string());
                Ok(())
            },
        );

        assert_eq!(outcome.result.unwrap().content, "hello");
        assert!(chunks.is_empty());
        assert_eq!(client.stream_calls.load(Ordering::SeqCst), 0);
        assert_eq!(client.chat_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cancellation_at_stream_chunk_boundary_keeps_delivered_prefix() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let events_path = tmp.path().join("events.jsonl");
        let mut config = test_config(tmp.path(), events_path, 30);
        config.stream = true;
        let mut client = StreamingClient::new();
        let cancelled = Arc::new(AtomicBool::new(false));
        let callback_cancelled = Arc::clone(&cancelled);
        let mut chunks = Vec::new();
        let outcome = chat_with_cancel_inner(
            &mut client,
            &config,
            ProviderChatRequest {
                scope: ProviderCallScope::Executor,
                model: "m",
                messages: &[ConversationMessage::user("prompt")],
                tools: &[],
                native_tools_enabled: false,
            },
            || cancelled.load(Ordering::SeqCst),
            None,
            true,
            Some(&mut |chunk| {
                chunks.push(chunk.to_string());
                callback_cancelled.store(true, Ordering::SeqCst);
                Ok(())
            }),
            false,
        );
        assert!(outcome.aborted_by_user);
        assert_eq!(chunks, ["hel"]);
        assert!(is_aborted_by_user(&outcome.result.unwrap_err().to_string()));
    }

    #[test]
    fn ordinary_provider_call_keeps_stream_capable_client_non_streaming() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let events_path = tmp.path().join("events.jsonl");
        let mut config = test_config(tmp.path(), events_path, 30);
        config.stream = true;
        let mut client = StreamingClient::new();
        let outcome = chat(
            &mut client,
            &config,
            ProviderCallScope::Executor,
            "m",
            &[ConversationMessage::user("prompt")],
            &[],
            false,
        );
        assert_eq!(outcome.result.unwrap().content, "hello");
        assert_eq!(client.stream_calls.load(Ordering::SeqCst), 0);
        assert_eq!(client.chat_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn response_limit_is_enforced_inside_the_provider_chokepoint() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let events_path = tmp.path().join("events.jsonl");
        let config = test_config(tmp.path(), events_path.clone(), 30);
        let mut client = TokenClient;
        let outcome = chat_with_cancel_and_response_limit(
            &mut client,
            &config,
            ProviderChatRequest {
                scope: ProviderCallScope::PlannerStep,
                model: "m",
                messages: &[ConversationMessage::user("classify")],
                tools: &[],
                native_tools_enabled: false,
            },
            || false,
            1,
        );

        assert!(
            outcome
                .result
                .unwrap_err()
                .to_string()
                .contains("provider_response_limit")
        );
        let events = std::fs::read_to_string(events_path).expect("events");
        assert!(events.contains("\"caller_scope\":\"planner_step\""));
        assert!(events.contains("\"finish_reason\":\"error\""));
        assert!(events.contains("\"ok\":false"));
    }

    #[test]
    fn trace_flag_records_the_shared_provider_chokepoint() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let events_path = tmp.path().join("run/events.jsonl");
        let config = test_config(tmp.path(), events_path, 30);
        let _trace = crate::run_trace::install(true);
        let mut client = TokenClient;

        let outcome = chat(
            &mut client,
            &config,
            ProviderCallScope::Executor,
            "trace-model",
            &[ConversationMessage::user(
                "trace sk-test-secret under /Users/alice/project",
            )],
            &[],
            false,
        );

        assert!(outcome.result.is_ok());
        let traces = std::fs::read_dir(tmp.path().join("run/trace"))
            .unwrap()
            .flatten()
            .map(|entry| std::fs::read_to_string(entry.path()).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(traces.len(), 1);
        assert!(traces[0].contains("\"scope\": \"executor\""));
        assert!(traces[0].contains("/Users/<user>/project"));
        assert!(!traces[0].contains("sk-test-secret"));
    }

    /// Issue #1129 review B2: the run trace's request messages keep exactly the
    /// keys the base shape had, even when the message carries a typed refusal. The
    /// session file keeps the new field; only the trace projection drops it.
    #[test]
    fn provider_trace_request_messages_keep_the_base_keys() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let events_path = tmp.path().join("run/events.jsonl");
        std::fs::create_dir_all(events_path.parent().unwrap()).unwrap();
        let mut config = crate::tools::profile_tools::effects::config_for_test(tmp.path());
        config.eval_events_path = Some(events_path);
        let _trace = crate::run_trace::install(true);
        let diagnostic = crate::state::RefusalDiagnostic::new(
            "received_native",
            vec![crate::state::RefusalViolation::new(
                "too_many_elements",
                "/".to_string(),
                Some(crate::state::MeasuredSize::from_detail(
                    crate::tools::profile_tools::schema::SizeDetail::floor(513, 512, "elements"),
                )),
            )],
        );
        let message = ConversationMessage::tool_refusal(
            "SubmitConfig",
            Some("call-1"),
            "profile_tool_refused: schema_violation: {}",
            diagnostic,
        );
        record_provider_trace(
            &config,
            ProviderCallScope::Executor,
            "trace-model",
            "trace-model",
            &[message],
            &[],
            false,
            &Ok(AssistantReply::text("done")),
        );
        let traces = std::fs::read_dir(tmp.path().join("run/trace"))
            .unwrap()
            .flatten()
            .map(|entry| std::fs::read_to_string(entry.path()).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(traces.len(), 1, "{traces:?}");
        let document: serde_json::Value = serde_json::from_str(&traces[0]).unwrap();
        let keys = document["request"]["messages"][0]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        let expected = [
            "content",
            "measured_sizes",
            "name",
            "role",
            "tool_call_id",
            "tool_calls",
        ]
        .into_iter()
        .map(str::to_string)
        .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(keys, expected, "{}", traces[0]);
    }

    #[test]
    fn fake_client_without_stream_support_uses_legacy_chat_path() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let events_path = tmp.path().join("events.jsonl");
        let mut config = test_config(tmp.path(), events_path, 30);
        config.stream = true;
        let mut client = TokenClient;
        let mut chunks = Vec::new();
        let outcome = chat_with_cancel_inner(
            &mut client,
            &config,
            ProviderChatRequest {
                scope: ProviderCallScope::Executor,
                model: "m",
                messages: &[ConversationMessage::user("prompt")],
                tools: &[],
                native_tools_enabled: false,
            },
            || false,
            None,
            true,
            Some(&mut |chunk| {
                chunks.push(chunk.to_string());
                Ok(())
            }),
            false,
        );
        assert_eq!(outcome.result.unwrap().content, "ok");
        assert!(chunks.is_empty());
    }

    #[test]
    fn provider_turn_records_token_usage_and_context_truncation_warning() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let events_path = tmp.path().join("events.jsonl");
        let config = test_config(tmp.path(), events_path.clone(), 30);
        let mut client = TokenClient;
        let long_prompt = "x".repeat(2_000);
        for _ in 0..2 {
            let outcome = chat(
                &mut client,
                &config,
                ProviderCallScope::Executor,
                "token-test-model",
                &[ConversationMessage::user(long_prompt.clone())],
                &[],
                false,
            );
            assert!(outcome.result.is_ok());
        }

        let events = std::fs::read_to_string(events_path).expect("events");
        assert!(events.contains("\"event\":\"provider_turn_duration\""));
        assert!(events.contains("\"prompt_layout\":\"stable\""));
        assert!(events.contains("\"estimated_prompt_tokens_sent\""));
        assert!(events.contains("\"prompt_eval_count\":10"));
        assert!(events.contains("\"eval_count\":2"));
        assert!(events.contains("\"finish_reason\":\"stop\""));
        assert!(!events.contains("\"provider_model_id\""));
        assert!(!events.contains("\"system_fingerprint\""));
        assert!(events.contains("\"event\":\"context_truncation_suspected\""));
        assert!(events.contains("\"level\":\"WARNING\""));
        assert!(events.contains("\"persistent_undercut_count\":2"));
    }

    #[test]
    fn provider_turn_records_response_durations_and_derived_metrics() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let events_path = tmp.path().join("events.jsonl");
        let config = test_config(tmp.path(), events_path.clone(), 30);
        let mut client = TimingClient;

        let outcome = chat(
            &mut client,
            &config,
            ProviderCallScope::Executor,
            "timing-test-model",
            &[ConversationMessage::user("prompt".to_string())],
            &[],
            false,
        );

        assert!(outcome.result.is_ok());
        let events = std::fs::read_to_string(events_path).expect("events");
        let turn = events
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .find(|event| {
                event
                    .get("event")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|name| name == "provider_turn_duration")
            })
            .expect("provider turn duration event");
        assert_eq!(
            turn.get("prompt_eval_duration")
                .and_then(serde_json::Value::as_u64),
            Some(4_000_000_000)
        );
        assert_eq!(
            turn.get("eval_duration")
                .and_then(serde_json::Value::as_u64),
            Some(2_000_000_000)
        );
        assert_eq!(
            turn.get("load_duration")
                .and_then(serde_json::Value::as_u64),
            Some(1_000_000_000)
        );
        assert_eq!(
            turn.get("total_duration")
                .and_then(serde_json::Value::as_u64),
            Some(7_000_000_000)
        );
        assert_eq!(
            turn.get("prefill_seconds")
                .and_then(serde_json::Value::as_f64),
            Some(4.0)
        );
        assert_eq!(
            turn.get("generation_seconds")
                .and_then(serde_json::Value::as_f64),
            Some(2.0)
        );
        assert_eq!(
            turn.get("load_seconds").and_then(serde_json::Value::as_f64),
            Some(1.0)
        );
        assert_eq!(
            turn.get("tokens_per_second_eval")
                .and_then(serde_json::Value::as_f64),
            Some(2.0)
        );
    }

    #[test]
    fn provider_turn_records_estimated_stable_prefix_chars() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let events_path = tmp.path().join("events.jsonl");
        let config = test_config(tmp.path(), events_path.clone(), 30);
        let mut client = TokenClient;
        let model = format!("prefix-test-{}", uuid::Uuid::now_v7());
        for suffix in ["first", "second"] {
            let outcome = chat(
                &mut client,
                &config,
                ProviderCallScope::PlannerStep,
                &model,
                &[ConversationMessage::user(format!(
                    "Stable prefix section.\n\nVariable tail: {suffix}"
                ))],
                &[],
                false,
            );
            assert!(outcome.result.is_ok());
        }

        let text = std::fs::read_to_string(events_path).expect("events");
        let turns = text
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|event| {
                event
                    .get("event")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|name| name == "provider_turn_duration")
            })
            .collect::<Vec<_>>();
        assert_eq!(turns.len(), 2);
        assert_eq!(
            turns[0]
                .get("estimated_stable_prefix_chars")
                .and_then(serde_json::Value::as_u64),
            Some(0)
        );
        assert!(
            turns[1]
                .get("estimated_stable_prefix_chars")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0)
                >= "role:user\ncontent:\nStable prefix section."
                    .chars()
                    .count() as u64,
            "{text}"
        );
    }

    #[test]
    fn provider_scope_screen_labels_do_not_leak_enum_names() {
        for scope in ProviderCallScope::ALL {
            let label = scope.screen_label();
            assert!(!label.contains('_'), "{scope:?}: {label}");
            assert_ne!(label, scope.as_str());
            assert!(!label.trim().is_empty());
        }
    }

    #[test]
    fn provider_progress_due_is_bounded_to_once_per_minute() {
        let mut next = Duration::from_secs(60);

        assert_eq!(
            provider_progress_due(Duration::from_secs(30), &mut next),
            None
        );
        assert_eq!(
            provider_progress_due(Duration::from_secs(59), &mut next),
            None
        );
        assert_eq!(
            provider_progress_due(Duration::from_secs(60), &mut next),
            Some(60)
        );
        assert_eq!(next, Duration::from_secs(120));
        assert_eq!(
            provider_progress_due(Duration::from_secs(61), &mut next),
            None
        );
        assert_eq!(
            provider_progress_due(Duration::from_secs(120), &mut next),
            Some(120)
        );
        assert_eq!(next, Duration::from_secs(180));
    }
    #[test]
    fn retry_overrides_only_raise_num_predict_and_clamp_to_config() {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = test_config(tmp.path(), tmp.path().join("events.jsonl"), 30);
        config.num_predict = 4096;
        let first = ProviderCallOverrides::gate_one_classifier(&config);
        assert_eq!(first.num_predict, CLASSIFIER_NUM_PREDICT_CAP);
        assert_eq!(first.think, Some(crate::config::OllamaThink::False));
        assert_eq!(first.display_scope, Some("classifier"));
        let retry = ProviderCallOverrides::gate_one_classifier_with_num_predict(&config, 2048);
        assert_eq!(retry.num_predict, 2048);
        assert_eq!(retry.provider, first.provider);
        assert_eq!(retry.think, first.think);
        assert_eq!(retry.display_scope, first.display_scope);
        assert_eq!(classifier_length_retry_num_predict(&config), Some(2048));
        config.num_predict = 100;
        assert_eq!(
            classifier_length_retry_num_predict(&config),
            Some(100),
            "widened cap is clamped by config.num_predict"
        );
        config.num_predict = 64;
        assert_eq!(classifier_length_retry_num_predict(&config), None);
    }
}

#[cfg(test)]
mod cache_write_event_tests {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    use super::*;
    use crate::config::Provider;
    use crate::state::ConversationMessage;

    const R0: &str = r#"{"id":"resp-c0","model":"m-snap","created_at":1785542400,"service_tier":"default","output":[{"type":"message","content":[{"type":"output_text","text":"hello"}]}],"usage":{"input_tokens":8,"input_tokens_details":{"cached_tokens":3},"output_tokens":6,"output_tokens_details":{"reasoning_tokens":4},"total_tokens":14}}"#;
    const R1: &str = r#"{"id":"resp-c1","model":"m-snap","created_at":1785542400,"service_tier":"default","output":[{"type":"message","content":[{"type":"output_text","text":"hello"}]}],"usage":{"input_tokens":8,"input_tokens_details":{"cached_tokens":3,"cache_write_tokens":2,"cache_write_tokens_details":{"ttl_30m_tokens":1,"ttl_12h_tokens":1}},"output_tokens":6,"output_tokens_details":{"reasoning_tokens":4},"total_tokens":14}}"#;
    const C0: &str = r#"{"id":"chatcmpl-c0","model":"m-snap","created":1787000000,"choices":[{"message":{"content":"hello"}}],"usage":{"prompt_tokens":8,"completion_tokens":6,"prompt_tokens_details":{"cached_tokens":3},"cost":0.0012}}"#;
    const C1: &str = r#"{"id":"chatcmpl-c1","model":"m-snap","created":1787000000,"choices":[{"message":{"content":"hello"}}],"usage":{"prompt_tokens":8,"completion_tokens":6,"prompt_tokens_details":{"cached_tokens":3,"cache_write_tokens":2,"cache_write_tokens_details":{"ttl_30m_tokens":1,"ttl_12h_tokens":1}},"cost":0.0012}}"#;

    /// The provider_response and provider_turn_duration lines of one call, `duration_ms` set to 0.
    /// A model name no other capture of this process uses: the prompt-prefix cache of
    /// `estimate_stable_prefix_chars` is process-global and keyed by provider and model, so a
    /// call never sees another test's prompt there.
    fn unique_model() -> String {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        format!(
            "m-1006-call-{}",
            NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        )
    }

    fn capture(responses: bool, reply: &str) -> Vec<String> {
        capture_as(responses, reply, &unique_model())
    }

    fn capture_as(responses: bool, reply: &str, model: &str) -> Vec<String> {
        let (lines, failed) = capture_any_as(responses, reply, model);
        assert!(!failed, "{reply}");
        lines
    }

    fn capture_any(responses: bool, reply: &str) -> (Vec<String>, bool) {
        capture_any_as(responses, reply, &unique_model())
    }

    fn capture_any_as(responses: bool, reply: &str, model: &str) -> (Vec<String>, bool) {
        let reply = reply.to_string();
        let tmp = tempfile::tempdir().expect("tempdir");
        let events_path = tmp.path().join("events.jsonl");
        let mut config = super::tests::test_config(tmp.path(), events_path.clone(), 2);
        config.model = model.to_string();
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0_u8; 16384];
            let _ = stream.read(&mut request).expect("request");
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                reply.len(),
                reply
            )
            .expect("response");
        });
        let mut client: Box<dyn crate::providers::ChatClient> = if responses {
            config.provider = Provider::Openai;
            config.openai_api = crate::config::OpenAiApi::Responses;
            Box::new(crate::providers::openai::OpenAiClient::for_test_responses(
                "sk-test-only-not-real-123456789",
                format!("http://{address}"),
                Some(events_path.clone()),
            ))
        } else {
            config.provider = Provider::LmStudio;
            Box::new(
                crate::providers::lm_studio::LmStudioClient::new(
                    format!("http://{address}"),
                    None,
                    2,
                    128,
                    0,
                    crate::config::OpenAiApi::ChatCompletions,
                    Some(events_path.clone()),
                )
                .expect("client"),
            )
        };
        let outcome = chat(
            client.as_mut(),
            &config,
            ProviderCallScope::Executor,
            &config.model,
            &[ConversationMessage::user("hello")],
            &[],
            false,
        );
        server.join().expect("server");
        let failed = outcome.result.is_err();
        let lines = std::fs::read_to_string(events_path)
            .expect("events")
            .lines()
            .filter_map(|line| {
                let mut value: serde_json::Value = serde_json::from_str(line).ok()?;
                let name = value["event"].as_str()?.to_string();
                if name != "provider_response" && name != "provider_turn_duration" {
                    return None;
                }
                normalize(&mut value);
                Some(value.to_string())
            })
            .collect();
        (lines, failed)
    }

    const BASE_R0: [&str; 2] = [
        r#"{"api":"responses","attempt":1,"event":"provider_response","model":"m-1006-r0","provider":"openai","reasoning_tokens":4,"response_id":"resp-c0","response_model":"m-snap","schema_version":"1","service_tier":"default","system_fingerprint":null,"tool_calls":0}"#,
        r#"{"aborted_by_user":false,"caller_scope":"executor","duration_ms":0,"estimated_prompt_tokens_sent":5,"estimated_stable_prefix_chars":0,"eval_count":6,"eval_duration":null,"event":"provider_turn_duration","finish_reason":"stop","generation_seconds":null,"load_duration":null,"load_seconds":null,"model":"m-1006-r0","native_tools_enabled":false,"ok":true,"prefill_seconds":null,"prompt_eval_count":8,"prompt_eval_duration":null,"prompt_layout":"stable","provider":"openai","provider_cached_input_tokens":3,"provider_created_epoch":1785542400,"provider_model_id":"m-snap","provider_reasoning_tokens":4,"provider_response_id":"resp-c0","provider_service_tier":"default","provider_total_tokens":14,"schema_version":"1","system_fingerprint":null,"think":"omitted","timed_out":false,"timeout_ms":2000,"timeout_secs":2,"timeout_source":"override:test","tokens_per_second_eval":null,"tool_calls_in_response":0,"tools":0,"total_duration":null,"write_or_edit_succeeded":false}"#,
    ];
    const BASE_R1: [&str; 2] = [
        r#"{"api":"responses","attempt":1,"event":"provider_response","model":"m-1006-r1","provider":"openai","reasoning_tokens":4,"response_id":"resp-c1","response_model":"m-snap","schema_version":"1","service_tier":"default","system_fingerprint":null,"tool_calls":0}"#,
        r#"{"aborted_by_user":false,"caller_scope":"executor","duration_ms":0,"estimated_prompt_tokens_sent":5,"estimated_stable_prefix_chars":0,"eval_count":6,"eval_duration":null,"event":"provider_turn_duration","finish_reason":"stop","generation_seconds":null,"load_duration":null,"load_seconds":null,"model":"m-1006-r1","native_tools_enabled":false,"ok":true,"prefill_seconds":null,"prompt_eval_count":8,"prompt_eval_duration":null,"prompt_layout":"stable","provider":"openai","provider_cached_input_tokens":3,"provider_created_epoch":1785542400,"provider_model_id":"m-snap","provider_reasoning_tokens":4,"provider_response_id":"resp-c1","provider_service_tier":"default","provider_total_tokens":14,"schema_version":"1","system_fingerprint":null,"think":"omitted","timed_out":false,"timeout_ms":2000,"timeout_secs":2,"timeout_source":"override:test","tokens_per_second_eval":null,"tool_calls_in_response":0,"tools":0,"total_duration":null,"write_or_edit_succeeded":false}"#,
    ];
    const BASE_C0: [&str; 2] = [
        r#"{"api":"chat_completions","attempt":1,"event":"provider_response","model":"m-1006-c0","provider":"lm-studio","provider_billed_cost_usd":"0.0012","response_model":"m-snap","schema_version":"1","system_fingerprint":null,"tool_calls":0}"#,
        r#"{"aborted_by_user":false,"caller_scope":"executor","duration_ms":0,"estimated_prompt_tokens_sent":5,"estimated_stable_prefix_chars":0,"eval_count":6,"eval_duration":null,"event":"provider_turn_duration","finish_reason":"stop","generation_seconds":null,"load_duration":null,"load_seconds":null,"model":"m-1006-c0","native_tools_enabled":false,"ok":true,"prefill_seconds":null,"prompt_eval_count":8,"prompt_eval_duration":null,"prompt_layout":"stable","provider":"lm-studio","provider_billed_cost_usd":"0.0012","provider_cached_input_tokens":3,"provider_created_epoch":1787000000,"provider_model_id":"m-snap","provider_response_id":"chatcmpl-c0","provider_service_tier":null,"schema_version":"1","system_fingerprint":null,"think":"omitted","timed_out":false,"timeout_ms":2000,"timeout_secs":2,"timeout_source":"override:test","tokens_per_second_eval":null,"tool_calls_in_response":0,"tools":0,"total_duration":null,"write_or_edit_succeeded":false}"#,
    ];
    const BASE_C1: [&str; 2] = [
        r#"{"api":"chat_completions","attempt":1,"event":"provider_response","model":"m-1006-c1","provider":"lm-studio","provider_billed_cost_usd":"0.0012","response_model":"m-snap","schema_version":"1","system_fingerprint":null,"tool_calls":0}"#,
        r#"{"aborted_by_user":false,"caller_scope":"executor","duration_ms":0,"estimated_prompt_tokens_sent":5,"estimated_stable_prefix_chars":0,"eval_count":6,"eval_duration":null,"event":"provider_turn_duration","finish_reason":"stop","generation_seconds":null,"load_duration":null,"load_seconds":null,"model":"m-1006-c1","native_tools_enabled":false,"ok":true,"prefill_seconds":null,"prompt_eval_count":8,"prompt_eval_duration":null,"prompt_layout":"stable","provider":"lm-studio","provider_billed_cost_usd":"0.0012","provider_cached_input_tokens":3,"provider_created_epoch":1787000000,"provider_model_id":"m-snap","provider_response_id":"chatcmpl-c1","provider_service_tier":null,"schema_version":"1","system_fingerprint":null,"think":"omitted","timed_out":false,"timeout_ms":2000,"timeout_secs":2,"timeout_source":"override:test","tokens_per_second_eval":null,"tool_calls_in_response":0,"tools":0,"total_duration":null,"write_or_edit_succeeded":false}"#,
    ];

    /// What varies between runs, and only that: the wall time. The stable-prefix estimate is kept
    /// as it is: each capture has a model name of its own (see [`unique_model`]).
    fn normalize(value: &mut serde_json::Value) {
        if value
            .get("duration_ms")
            .is_some_and(serde_json::Value::is_u64)
        {
            value["duration_ms"] = serde_json::json!(0);
        }
    }

    fn normalized(line: &str) -> String {
        let mut value: serde_json::Value = serde_json::from_str(line).unwrap();
        normalize(&mut value);
        value.to_string()
    }

    /// The line without the three new names, and those three, apart.
    fn split(line: &str) -> (String, serde_json::Map<String, serde_json::Value>) {
        let mut value: serde_json::Value = serde_json::from_str(line).unwrap();
        let mut taken = serde_json::Map::new();
        for key in [
            "provider_cache_write_input_tokens",
            "provider_cache_write_input_tokens_30m",
            "provider_cache_write_input_tokens_12h",
        ] {
            if let Some(found) = value.as_object_mut().unwrap().remove(key) {
                taken.insert(key.to_string(), found);
            }
        }
        (value.to_string(), taken)
    }

    #[test]
    fn a_reply_with_no_cache_write_gives_the_lines_the_base_gave_byte_for_byte() {
        for (responses, reply, base, model) in [
            (true, R0, BASE_R0, "m-1006-r0"),
            (false, C0, BASE_C0, "m-1006-c0"),
        ] {
            let lines = capture_as(responses, reply, model);
            let base = base.map(normalized);
            assert_eq!(lines, base.to_vec(), "{reply}");
        }
    }

    #[test]
    fn a_reply_with_a_cache_write_adds_the_three_fields_and_nothing_else() {
        for (responses, reply, base, model) in [
            (true, R1, BASE_R1, "m-1006-r1"),
            (false, C1, BASE_C1, "m-1006-c1"),
        ] {
            let lines = capture_as(responses, reply, model);
            assert_eq!(lines.len(), 2);
            let expected = serde_json::json!({
                "provider_cache_write_input_tokens": 2,
                "provider_cache_write_input_tokens_30m": 1,
                "provider_cache_write_input_tokens_12h": 1
            });
            for (line, base) in lines.iter().zip(base) {
                let (rest, taken) = split(line);
                assert_eq!(rest, normalized(base), "{reply}");
                assert_eq!(serde_json::Value::Object(taken), expected, "{line}");
            }
        }
    }

    #[test]
    fn the_comparison_without_the_three_names_still_sees_any_other_change() {
        // The removal takes the three names only: a change to any other field, or a line more,
        // is still a difference.
        let base = split(&normalized(BASE_R1[1])).0;
        for key in [
            "provider_cached_input_tokens",
            "provider_total_tokens",
            "eval_count",
            "ok",
        ] {
            let mut changed: serde_json::Value = serde_json::from_str(&base).unwrap();
            changed[key] = serde_json::json!("changed");
            assert_ne!(split(&changed.to_string()).0, base, "{key}");
        }
        let mut added: serde_json::Value = serde_json::from_str(&base).unwrap();
        added["provider_cache_write_input_tokens_1h"] = serde_json::json!(1);
        assert_ne!(split(&added.to_string()).0, base);
    }

    /// The cache-write fields of the turn event and of the response event of one call.
    fn fields_of(responses: bool, reply: &str) -> (serde_json::Value, serde_json::Value) {
        let lines = capture(responses, reply);
        let pick = |name: &str| {
            let line = lines
                .iter()
                .find(|line| line.contains(&format!("\"event\":\"{name}\"")))
                .unwrap();
            serde_json::Value::Object(split(line).1)
        };
        (pick("provider_turn_duration"), pick("provider_response"))
    }

    fn responses_reply(details: serde_json::Value) -> String {
        serde_json::json!({
            "id": "resp", "model": "m-snap", "service_tier": "default",
            "output": [{"type": "message", "content": [{"type": "output_text", "text": "hello"}]}],
            "usage": {"input_tokens": 100, "input_tokens_details": details, "output_tokens": 6}
        })
        .to_string()
    }

    fn chat_reply(usage: serde_json::Value) -> String {
        serde_json::json!({
            "id": "chat", "model": "m-snap",
            "choices": [{"message": {"content": "hello"}}],
            "usage": usage
        })
        .to_string()
    }

    #[test]
    fn each_kind_of_report_is_told_apart_and_both_events_agree() {
        use serde_json::json;
        let rows = [
            (
                "explicit zero",
                json!({"cached_tokens": 0, "cache_write_tokens": 0,
                "cache_write_tokens_details": {"ttl_30m_tokens": 0, "ttl_12h_tokens": 0}}),
                json!({"provider_cache_write_input_tokens": 0, "provider_cache_write_input_tokens_30m": 0,
                    "provider_cache_write_input_tokens_12h": 0}),
            ),
            ("missing", json!({"cached_tokens": 0}), json!({})),
            (
                "null",
                json!({"cached_tokens": 0, "cache_write_tokens": null}),
                json!({}),
            ),
            (
                "bad type",
                json!({"cached_tokens": 0, "cache_write_tokens": "40"}),
                json!({}),
            ),
            (
                "negative",
                json!({"cached_tokens": 0, "cache_write_tokens": -1}),
                json!({}),
            ),
            (
                "total only",
                json!({"cached_tokens": 0, "cache_write_tokens": 40}),
                json!({"provider_cache_write_input_tokens": 40}),
            ),
            (
                "ttl mismatch",
                json!({"cached_tokens": 0, "cache_write_tokens": 40,
                "cache_write_tokens_details": {"ttl_30m_tokens": 30, "ttl_12h_tokens": 11}}),
                json!({}),
            ),
            (
                "mixed ttl",
                json!({"cached_tokens": 0, "cache_write_tokens": 40,
                "cache_write_tokens_details": {"ttl_30m_tokens": 30, "ttl_12h_tokens": 10}}),
                json!({"provider_cache_write_input_tokens": 40, "provider_cache_write_input_tokens_30m": 30,
                    "provider_cache_write_input_tokens_12h": 10}),
            ),
            (
                "one ttl",
                json!({"cached_tokens": 0, "cache_write_tokens": 40,
                "cache_write_tokens_details": {"ttl_30m_tokens": 30}}),
                json!({"provider_cache_write_input_tokens": 40}),
            ),
            (
                "past the input",
                json!({"cached_tokens": 61, "cache_write_tokens": 40}),
                json!({}),
            ),
            (
                "past u32",
                json!({"cached_tokens": 0, "cache_write_tokens": 5_000_000_000_u64}),
                json!({}),
            ),
        ];
        for (name, details, expected) in rows {
            let (turn, response) = fields_of(true, &responses_reply(details));
            assert_eq!(turn, expected, "responses {name}");
            assert_eq!(response, turn, "responses {name}");
        }
        // The same reader on the Chat paths, and nothing from a name the table does not list.
        let rows = [
            (
                "chat ttl",
                json!({"prompt_tokens": 100, "completion_tokens": 6,
                "prompt_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 7,
                    "cache_write_tokens_details": {"ttl_30m_tokens": 7, "ttl_12h_tokens": 0}}}),
                json!({"provider_cache_write_input_tokens": 7, "provider_cache_write_input_tokens_30m": 7,
                    "provider_cache_write_input_tokens_12h": 0}),
            ),
            (
                "decoy at the top",
                json!({"prompt_tokens": 100, "completion_tokens": 6, "cache_write_tokens": 7}),
                json!({}),
            ),
            (
                "decoy another name",
                json!({"prompt_tokens": 100, "completion_tokens": 6,
                "prompt_tokens_details": {"cache_creation_input_tokens": 7}}),
                json!({}),
            ),
            (
                "decoy the responses path",
                json!({"prompt_tokens": 100, "completion_tokens": 6,
                "input_tokens_details": {"cache_write_tokens": 7}}),
                json!({}),
            ),
        ];
        for (name, usage, expected) in rows {
            let (turn, response) = fields_of(false, &chat_reply(usage));
            assert_eq!(turn, expected, "{name}");
            assert_eq!(response, turn, "{name}");
        }
    }

    #[test]
    fn an_aggregate_over_turn_events_alone_counts_each_write_once() {
        use serde_json::json;
        let writes = [(5_u64, 2_u64, 3_u64), (0, 0, 0), (90, 89, 1)];
        let mut all = Vec::new();
        for (total, ttl_30m, ttl_12h) in writes {
            let reply = responses_reply(json!({"cached_tokens": 0, "cache_write_tokens": total,
                "cache_write_tokens_details": {"ttl_30m_tokens": ttl_30m, "ttl_12h_tokens": ttl_12h}}));
            all.extend(capture(true, &reply));
        }
        // One without any report, which adds nothing.
        all.extend(capture(true, &responses_reply(json!({"cached_tokens": 0}))));
        let sum = |event: &str, key: &str| -> u64 {
            all.iter()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                .filter(|value| value["event"] == event)
                .filter_map(|value| value[key].as_u64())
                .sum()
        };
        let oracle_total: u64 = writes.iter().map(|w| w.0).sum();
        let oracle_30m: u64 = writes.iter().map(|w| w.1).sum();
        let oracle_12h: u64 = writes.iter().map(|w| w.2).sum();
        assert_eq!(
            sum(
                "provider_turn_duration",
                "provider_cache_write_input_tokens"
            ),
            oracle_total
        );
        assert_eq!(
            sum(
                "provider_turn_duration",
                "provider_cache_write_input_tokens_30m"
            ),
            oracle_30m
        );
        assert_eq!(
            sum(
                "provider_turn_duration",
                "provider_cache_write_input_tokens_12h"
            ),
            oracle_12h
        );
        // Reading both events would count each write twice: an aggregator reads turns only.
        assert_eq!(
            sum("provider_response", "provider_cache_write_input_tokens"),
            oracle_total
        );
    }

    /// A reply that fails to parse after its usage was read: the turn is an error, its metadata
    /// is as it was (none of the five metadata fields), and the cache write is still on it.
    #[test]
    fn a_turn_whose_reply_fails_to_parse_keeps_its_cache_write_and_no_metadata() {
        use serde_json::json;
        let reply = json!({
            "id": "resp", "model": "m-snap", "service_tier": "default",
            "output": [{"type": "function_call", "call_id": "c", "arguments": "{}"}],
            "usage": {"input_tokens": 100, "input_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 9,
                "cache_write_tokens_details": {"ttl_30m_tokens": 4, "ttl_12h_tokens": 5}}, "output_tokens": 6}
        })
        .to_string();
        let (lines, failed) = capture_any(true, &reply);
        assert!(failed);
        let turn: serde_json::Value = serde_json::from_str(
            lines
                .iter()
                .find(|l| l.contains("provider_turn_duration"))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(turn["ok"], json!(false));
        for key in [
            "provider_response_id",
            "provider_model_id",
            "provider_service_tier",
            "provider_created_epoch",
            "system_fingerprint",
        ] {
            assert!(turn.get(key).is_none(), "{key}");
        }
        assert_eq!(turn["provider_cache_write_input_tokens"], json!(9));
        assert_eq!(turn["provider_cache_write_input_tokens_30m"], json!(4));
        assert_eq!(turn["provider_cache_write_input_tokens_12h"], json!(5));
        // No provider_response is written for it.
        assert!(
            !lines
                .iter()
                .any(|l| l.contains("\"event\":\"provider_response\""))
        );
    }

    /// Success, then a failure, then a reply with nothing: no call keeps what an earlier one had.
    /// A client that answers with a reply it holds, as the planner pipeline's adopted prefetch
    /// does: no parser runs in the call, and the reply's metadata is the one read when it was
    /// fetched.
    #[derive(Clone)]
    struct Replaying {
        metadata: Option<ProviderResponseMetadata>,
    }

    impl ChatClient for Replaying {
        fn label(&self) -> &str {
            "replaying-1006"
        }

        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }

        fn chat(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            Ok(AssistantReply::text("prefetched"))
        }

        fn take_response_metadata(&mut self) -> Option<ProviderResponseMetadata> {
            self.metadata.take()
        }
    }

    /// Review 3, should 1: a reply replayed with its metadata carries that metadata's cache write
    /// to its turn, once; a replay with no metadata has none.
    #[test]
    fn a_replayed_reply_carries_the_cache_write_read_when_it_was_fetched() {
        use crate::providers::usage_observation::{CacheWriteObservation, CacheWriteTtl};
        let turns = |metadata: Option<ProviderResponseMetadata>| {
            let tmp = tempfile::tempdir().expect("tempdir");
            let events_path = tmp.path().join("events.jsonl");
            let mut config = super::tests::test_config(tmp.path(), events_path.clone(), 2);
            config.model = unique_model();
            let mut client = Replaying { metadata };
            let outcome = chat(
                &mut client,
                &config,
                ProviderCallScope::PlannerStep,
                &config.model,
                &[ConversationMessage::user("hello")],
                &[],
                false,
            );
            assert_eq!(outcome.result.unwrap().content, "prefetched");
            std::fs::read_to_string(events_path)
                .unwrap()
                .lines()
                .filter(|line| line.contains("\"event\":\"provider_turn_duration\""))
                .map(|line| serde_json::Value::Object(split(line).1))
                .collect::<Vec<_>>()
        };
        let held = ProviderResponseMetadata {
            response_id: Some("resp-prefetch".to_string()),
            cache_write: Some(CacheWriteObservation {
                total: 9,
                ttl: Some(CacheWriteTtl {
                    ttl_30m: 4,
                    ttl_12h: 5,
                }),
            }),
            ..ProviderResponseMetadata::default()
        };
        assert_eq!(
            turns(Some(held)),
            vec![serde_json::json!({
                "provider_cache_write_input_tokens": 9,
                "provider_cache_write_input_tokens_30m": 4,
                "provider_cache_write_input_tokens_12h": 5
            })]
        );
        assert_eq!(turns(None), vec![serde_json::json!({})]);
        let without = ProviderResponseMetadata {
            response_id: Some("resp-prefetch".to_string()),
            ..ProviderResponseMetadata::default()
        };
        assert_eq!(turns(Some(without)), vec![serde_json::json!({})]);
    }

    /// Review 3, should 2: only a non-negative integer duration is normalized; anything else stays
    /// and makes the comparison fail.
    #[test]
    fn the_normalization_takes_only_an_integer_duration() {
        let base = normalized(BASE_R0[1]);
        let mut timed: serde_json::Value = serde_json::from_str(BASE_R0[1]).unwrap();
        timed["duration_ms"] = serde_json::json!(1234);
        assert_eq!(normalized(&timed.to_string()), base);
        for bad in [
            serde_json::json!(null),
            serde_json::json!(-1),
            serde_json::json!(1.5),
            serde_json::json!("0"),
        ] {
            let mut changed: serde_json::Value = serde_json::from_str(BASE_R0[1]).unwrap();
            changed["duration_ms"] = bad.clone();
            assert_ne!(normalized(&changed.to_string()), base, "{bad}");
        }
    }

    #[test]
    fn no_call_carries_the_cache_write_of_the_one_before() {
        use serde_json::json;
        let first = capture(
            true,
            &responses_reply(json!({"cached_tokens": 0, "cache_write_tokens": 3})),
        );
        assert!(
            first
                .iter()
                .all(|l| l.contains("provider_cache_write_input_tokens"))
        );
        let (failed, _) = capture_any(
            true,
            r#"{"id":"r","output":[{"type":"function_call","call_id":"c","arguments":"{}"}]}"#,
        );
        assert!(
            failed
                .iter()
                .all(|l| !l.contains("provider_cache_write_input_tokens"))
        );
        let last = capture(true, &responses_reply(json!({"cached_tokens": 0})));
        assert!(
            last.iter()
                .all(|l| !l.contains("provider_cache_write_input_tokens"))
        );
    }
}
