//! One fixed recovery sentence after a reply that hit the output limit
//! (Issue #958).
//!
//! Two observations arm the sentence:
//!
//! - a reply without tool calls that is cut off
//!   ([`super::cut_off_reply::is_cut_off`], Issue #1658): the provider's mark,
//!   or `completion_tokens` at or above `num_predict`;
//! - a native tool-call parse error that carries the typed
//!   [`ToolArgumentsParseError`] context with the end-of-input
//!   classification and a reported completion count at or above
//!   `num_predict` (`num_predict > 0`), seen while the loop already retries
//!   the malformed call natively or switches to XML fallback and sends the
//!   next request. The error text is never read.
//!
//! A cut-off reply without tool calls also arms the lower reasoning effort of
//! the next request (Issue #1658): the watch asks the client for it until one
//! more reply has arrived, so a resend keeps it.
//!
//! Neither observation changes what the loop decides. The armed sentence is
//! kept here, apart from the loop's pending feedback, so a later rewrite or
//! clearing of that feedback (the empty-response stages, the fresh-session
//! retry) does not drop it. Right before the next request is built, the
//! sentence is appended once to whatever feedback that request carries, and
//! the `output_limit_feedback` event is written only after the provider call
//! shows that request reached the client. When no request follows (the last
//! iteration, a max-length guard stop, an exhausted malformed retry that
//! ends the run without XML fallback, an accepted final), nothing is added
//! and nothing is written.
//!
//! The request that carries the sentence has one dispatch state per provider
//! call, which moves once: `Pending → Dispatched` (the watch, right before it
//! asks the client) or `Pending → Closed` (the run, once the provider call
//! returned). The event is written exactly when the request was dispatched,
//! including a call interrupted after that; a call that returned first
//! writes nothing and arms the sentence again for the next request.
//!
//! Cancel and timeout behavior change, limited to the request that carries
//! the sentence: when the provider call has already returned (cancelled or
//! timed out) before its worker reaches the client, the worker no longer
//! sends that request late; it returns the interruption error instead.
//! Every other request behaves exactly as before, a late worker included.
//!
//! When one request of a `COMMANDAGENT_BUDGET_CLOSING=once` run also carries
//! the Issue #957 notice, the two share this request's one dispatch state
//! (Issue #965): this watch, nearest the client, takes the decision and the
//! #957 entry reads the same answer. A call that returns before this watch
//! decides sends nothing and records neither; this sentence is armed again
//! for the next request.
//!
//! The event carries only counts and fixed words: `kind`, `attempt` (the
//! requests of that kind actually sent), `num_predict`, `completion_tokens`
//! (when the provider reported it),
//! `prompt_version`, and `provider_reasoning_tokens` when the provider
//! reported it for the very turn that hit the limit. A parse-error turn has
//! no metadata, so its reasoning count stays unreported, never zero.

use std::borrow::Cow;
use std::ops::DerefMut;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::json;

use super::cut_off_reply::{is_cut_off, reached_output_limit};
use crate::eval_events;
use crate::minimal_loop::budget_closing::{CLOSED_ERROR, RequestDispatch};
use crate::providers::streaming::CancelToken;
use crate::providers::{
    AssistantReply, ChatClient, ProviderResponseMetadata, ResponseTiming, ToolArgumentsParseError,
    ToolArgumentsParseFailure,
};
use crate::state::ConversationMessage;
use crate::tools::registry::ToolSpec;

const PROMPT_VERSION: u64 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    NoToolCall,
    ToolArgumentsTruncated,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::NoToolCall => "no_tool_call_at_output_limit",
            Self::ToolArgumentsTruncated => "tool_arguments_truncated_at_output_limit",
        }
    }

    fn index(self) -> usize {
        match self {
            Self::NoToolCall => 0,
            Self::ToolArgumentsTruncated => 1,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Observation {
    kind: Kind,
    num_predict: usize,
    completion_tokens: Option<u64>,
    reasoning_tokens: Option<u64>,
    missing_paths: Vec<String>,
}

/// The fixed sentence (prompt version 3) for one observation. It fits any
/// turn, names `num_predict` only when the reply reached it, and lists the
/// required files that are still missing.
fn guidance(observation: &Observation) -> String {
    let limit = match reached_output_limit(observation.completion_tokens, observation.num_predict) {
        Some(_) => format!(
            "reached the output limit ({} tokens)",
            observation.num_predict
        ),
        None => "was cut off by an output limit".to_string(),
    };
    match observation.kind {
        Kind::NoToolCall => {
            let missing = if observation.missing_paths.is_empty() {
                String::new()
            } else {
                format!(
                    " Required files still missing: {}.",
                    observation.missing_paths.join(", ")
                )
            };
            format!(
                "Your previous response {limit} before any tool call arrived, so it is not a final answer.{missing} Keep your reasoning short. Make the next tool call now, with one small part of the work. Give a short final report only if all requested work is already done."
            )
        }
        Kind::ToolArgumentsTruncated => format!(
            "Your previous response {limit} and its tool call arguments were cut off. Keep your reasoning short. Make one smaller tool call now, and do the rest over several turns."
        ),
    }
}

/// What the client saw during one provider call.
#[derive(Debug, Default)]
struct CallState {
    reasoning_tokens: Option<u64>,
    length_cutoff: bool,
}

type SharedCall = Arc<Mutex<CallState>>;

fn lock(call: &SharedCall) -> std::sync::MutexGuard<'_, CallState> {
    call.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) struct OutputLimitFeedback {
    events_path: Option<PathBuf>,
    pending: Option<Observation>,
    staged: Option<Observation>,
    call: SharedCall,
    /// Whether the call's request reached the client. It moves once, either
    /// `Pending → Dispatched` (the watch, right before it asks the client)
    /// or `Pending → Closed` ([`Self::settle`], once the provider call
    /// returned).
    dispatch: RequestDispatch,
    attempts: [u64; 2],
    /// Set by a cut-off reply without tool calls, until the next reply.
    retry_effort: bool,
    #[cfg(test)]
    dispatch_gate: Option<Arc<tests::DispatchGate>>,
}

impl OutputLimitFeedback {
    pub(super) fn new(events_path: Option<&Path>) -> Self {
        Self {
            events_path: events_path.map(Path::to_path_buf),
            pending: None,
            staged: None,
            call: SharedCall::default(),
            dispatch: RequestDispatch::new(),
            attempts: [0; 2],
            retry_effort: false,
            #[cfg(test)]
            dispatch_gate: None,
        }
    }

    /// A parsed reply. Arms the sentence and the retry effort for a cut-off
    /// reply without tool calls.
    pub(super) fn observe_reply(&mut self, reply: &AssistantReply, num_predict: usize) {
        let (provider_mark, reasoning_tokens) = {
            let call = lock(&self.call);
            (call.length_cutoff, call.reasoning_tokens)
        };
        self.retry_effort = reply.tool_calls.is_empty()
            && is_cut_off(provider_mark, reply.completion_tokens, num_predict);
        if !self.retry_effort {
            return;
        }
        self.pending = Some(Observation {
            kind: Kind::NoToolCall,
            num_predict,
            completion_tokens: reply.completion_tokens,
            reasoning_tokens,
            missing_paths: Vec::new(),
        });
    }

    /// The provider's cut-off mark of the last call. Read here because an outer
    /// client wrapper may not pass it on to the call's outcome.
    pub(super) fn provider_cut_off(&self) -> bool {
        lock(&self.call).length_cutoff
    }

    /// Whether the sentence still waits for a request. The run must not end
    /// before the model has been asked with it.
    pub(super) fn sentence_waiting(&self) -> bool {
        self.pending.is_some()
    }

    /// The required files the next sentence about a cut-off reply names.
    pub(super) fn note_missing_paths(&mut self, missing_paths: &[String]) {
        if let Some(observation) = &mut self.pending {
            observation.missing_paths = missing_paths.to_vec();
        }
    }

    /// A provider error the loop is about to retry as a malformed native
    /// tool call. Arms the sentence only for the typed end-of-input context
    /// at the limit; any other error, typed or not, leaves it unarmed.
    pub(super) fn observe_malformed(&mut self, error: &anyhow::Error, num_predict: usize) {
        // The model answered, so the lower effort was used.
        self.retry_effort = false;
        let Some(context) = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<ToolArgumentsParseError>())
        else {
            return;
        };
        if context.failure() != ToolArgumentsParseFailure::EndOfInput {
            return;
        }
        let Some(completion_tokens) =
            reached_output_limit(context.completion_tokens(), num_predict)
        else {
            return;
        };
        self.pending = Some(Observation {
            kind: Kind::ToolArgumentsTruncated,
            num_predict,
            completion_tokens: Some(completion_tokens),
            reasoning_tokens: None,
            missing_paths: Vec::new(),
        });
    }

    /// The feedback of the request about to be built: unchanged when nothing
    /// is armed, otherwise that feedback with the sentence appended once
    /// (or the sentence alone). The sentence moves from armed to staged.
    pub(super) fn compose<'a>(&mut self, feedback: Option<Cow<'a, str>>) -> Option<Cow<'a, str>> {
        let Some(observation) = self.pending.take() else {
            return feedback;
        };
        let sentence = guidance(&observation);
        self.staged = Some(observation);
        Some(Cow::Owned(match feedback {
            Some(feedback) => format!("{feedback}\n\n{sentence}"),
            None => sentence,
        }))
    }

    /// The client for the next provider call. Each call gets a fresh record,
    /// so a late worker of an earlier call can never write into it. Only the
    /// request that carries the sentence is guarded by the dispatch state.
    pub(super) fn watch<C>(&mut self, inner: C) -> OutputLimitWatch<C> {
        self.call = SharedCall::default();
        self.dispatch = RequestDispatch::new();
        OutputLimitWatch {
            inner,
            call: Arc::clone(&self.call),
            dispatch: self.dispatch.clone(),
            guarded: self.staged.is_some(),
            retry_effort: self.retry_effort,
            length_cutoff: false,
            #[cfg(test)]
            gate: self.dispatch_gate.clone(),
        }
    }

    /// [`Self::watch`], together with that watch's dispatch state when its
    /// request carries the sentence. A guard around the watch (the Issue
    /// #957 entry) shares it, so the request is decided once (Issue #965).
    pub(super) fn watch_shared<C>(
        &mut self,
        inner: C,
    ) -> (OutputLimitWatch<C>, Option<RequestDispatch>) {
        let watch = self.watch(inner);
        let shared = self.staged.is_some().then(|| self.dispatch.clone());
        (watch, shared)
    }

    /// After the provider call returned. For the request that carries the
    /// sentence, the call's dispatch state moves once: when the watch has
    /// already taken it to dispatched, the sentence is recorded (also for a
    /// call interrupted after that); otherwise this closes it, the sentence
    /// is armed again for the next request, and a worker that reaches the
    /// watch later returns the interruption error without asking the client.
    pub(super) fn settle(&mut self) {
        let Some(observation) = self.staged.take() else {
            return;
        };
        if !self.dispatch.close() {
            self.pending = Some(observation);
            return;
        }
        let attempt = &mut self.attempts[observation.kind.index()];
        *attempt += 1;
        let mut event = json!({
            "event": "output_limit_feedback",
            "kind": observation.kind.as_str(),
            "attempt": *attempt,
            "num_predict": observation.num_predict,
            "prompt_version": PROMPT_VERSION,
        });
        if let Some(completion_tokens) = observation.completion_tokens {
            event["completion_tokens"] = json!(completion_tokens);
        }
        if let Some(reasoning) = observation.reasoning_tokens {
            event["provider_reasoning_tokens"] = json!(reasoning);
        }
        eval_events::emit(self.events_path.as_deref(), event);
    }
}

/// The client handed to one provider call. It forwards every method and
/// notes, in the call's own record, that the request reached the client and
/// the reasoning count of that call's metadata.
///
/// For the request that carries the sentence (`guarded`), `chat` and
/// `chat_stream` first take the dispatch state from pending to dispatched;
/// when [`OutputLimitFeedback::settle`] already closed it, they return the
/// interruption error without asking the client. Every other request is
/// forwarded exactly as before, a late worker included.
pub(super) struct OutputLimitWatch<C> {
    inner: C,
    call: SharedCall,
    dispatch: RequestDispatch,
    guarded: bool,
    /// Whether this call asks for the lower reasoning effort.
    retry_effort: bool,
    /// The mark this call's client took, for [`ChatClient::take_length_cutoff`].
    length_cutoff: bool,
    #[cfg(test)]
    gate: Option<Arc<tests::DispatchGate>>,
}

impl<C> OutputLimitWatch<C> {
    /// False only for a guarded request the run already closed.
    fn dispatch(&self) -> bool {
        #[cfg(test)]
        if let Some(gate) = &self.gate {
            gate.hold();
        }
        let proceed = !self.guarded || self.dispatch.dispatch();
        if proceed {
            *lock(&self.call) = CallState::default();
        }
        #[cfg(test)]
        if let Some(gate) = &self.gate {
            gate.decided(proceed);
        }
        proceed
    }
}

impl<C> OutputLimitWatch<C>
where
    C: DerefMut + Send,
    C::Target: ChatClient,
{
    /// One request of the wrapped client: with the retry effort when armed,
    /// then keeping the provider's cut-off mark.
    fn send<T>(&mut self, send: impl FnOnce(&mut C::Target) -> T) -> T {
        self.inner.use_retry_reasoning_effort(self.retry_effort);
        let result = send(&mut self.inner);
        self.inner.use_retry_reasoning_effort(false);
        self.length_cutoff = self.inner.take_length_cutoff();
        lock(&self.call).length_cutoff = self.length_cutoff;
        result
    }
}

impl<C> ChatClient for OutputLimitWatch<C>
where
    C: DerefMut + Send,
    C::Target: ChatClient,
{
    fn label(&self) -> &str {
        self.inner.label()
    }

    fn boxed_clone(&self) -> Box<dyn ChatClient> {
        Box::new(OutputLimitWatch {
            inner: self.inner.boxed_clone(),
            call: Arc::clone(&self.call),
            dispatch: self.dispatch.clone(),
            guarded: self.guarded,
            retry_effort: self.retry_effort,
            length_cutoff: false,
            #[cfg(test)]
            gate: self.gate.clone(),
        })
    }

    fn supports_native_tools(&self, model: &str) -> bool {
        self.inner.supports_native_tools(model)
    }

    fn allows_xml_fallback(&self) -> bool {
        self.inner.allows_xml_fallback()
    }

    fn parses_xml_tool_calls_before_host(&self) -> bool {
        self.inner.parses_xml_tool_calls_before_host()
    }

    fn supports_ollama_think(&self) -> bool {
        self.inner.supports_ollama_think()
    }

    fn take_response_timing(&mut self) -> Option<ResponseTiming> {
        self.inner.take_response_timing()
    }

    fn take_reasoning_carry(
        &mut self,
    ) -> Option<crate::providers::reasoning_replay::ReasoningCarry> {
        self.inner.take_reasoning_carry()
    }

    fn take_response_metadata(&mut self) -> Option<ProviderResponseMetadata> {
        let metadata = self.inner.take_response_metadata();
        lock(&self.call).reasoning_tokens = metadata
            .as_ref()
            .and_then(|metadata| metadata.reasoning_tokens);
        metadata
    }

    fn set_cancel_token(&mut self, token: CancelToken) {
        self.inner.set_cancel_token(token);
    }

    fn provider_turn_carried_result(&mut self) {
        self.inner.provider_turn_carried_result();
    }

    fn supports_streaming(&self) -> bool {
        self.inner.supports_streaming()
    }

    fn supports_streaming_for_model(&self, model: &str) -> bool {
        self.inner.supports_streaming_for_model(model)
    }

    /// Issue #1142: the opt-in the wrapped client carries is passed through, so
    /// a non-interactive Executor or Repair streams even under this watch.
    fn transport_streaming(&self) -> bool {
        self.inner.transport_streaming()
    }

    fn chat_stream(
        &mut self,
        model: &str,
        messages: &[ConversationMessage],
        tools: &[ToolSpec],
        native_tools_enabled: bool,
        on_chunk: &mut dyn FnMut(&str) -> anyhow::Result<()>,
    ) -> anyhow::Result<AssistantReply> {
        if !self.dispatch() {
            anyhow::bail!(CLOSED_ERROR);
        }
        self.send(|inner| inner.chat_stream(model, messages, tools, native_tools_enabled, on_chunk))
    }

    fn chat(
        &mut self,
        model: &str,
        messages: &[ConversationMessage],
        tools: &[ToolSpec],
        native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        if !self.dispatch() {
            anyhow::bail!(CLOSED_ERROR);
        }
        // Called only from inside the provider call, which handed this client
        // over; the forwarding form matches the other wrappers
        // (`src/minimal_loop/budget_closing.rs`).
        self.send(|inner| ChatClient::chat(inner, model, messages, tools, native_tools_enabled))
    }

    fn take_length_cutoff(&mut self) -> bool {
        std::mem::take(&mut self.length_cutoff)
    }
}

#[cfg(test)]
mod transport_streaming_tests {
    //! Issue #1142: the wrapper passes the wrapped client's opt-in through, so a
    //! non-interactive Executor or Repair still streams under it.

    use super::OutputLimitFeedback;
    use crate::providers::{AssistantReply, ChatClient};
    use crate::state::ConversationMessage;
    use crate::tools::registry::ToolSpec;

    #[derive(Clone)]
    struct OptedIn;

    impl ChatClient for OptedIn {
        fn label(&self) -> &str {
            "opted-in"
        }
        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }
        fn transport_streaming(&self) -> bool {
            true
        }
        fn chat(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            Ok(AssistantReply::text(""))
        }
    }

    #[test]
    fn the_watch_reports_the_wrapped_opt_in() {
        let mut feedback = OutputLimitFeedback::new(None);
        let watch = feedback.watch(Box::new(OptedIn));
        assert!(watch.transport_streaming());
        assert!(watch.boxed_clone().transport_streaming());
    }
}

#[cfg(test)]
mod tests;
