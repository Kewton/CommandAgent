//! Issue #1265 (step 3 of #1242): one guidance-only wrap-up notice when only a
//! few model calls remain and the workspace already has live edits.
//!
//! The notice is separate from Issue #957 (`COMMANDAGENT_BUDGET_CLOSING=once`):
//! it is default-on, it never defers a final answer, it never forces a stop, it
//! never turns an exhausted budget into a success, and it never relaxes a gate.
//! When #957 is active this leaf stays completely silent, so the two notices can
//! never appear in one run.
//!
//! Counting is against `iteration_limit` (never `--max-iterations` alone), the
//! same budget the pressure inputs, obligation review, and budget observation
//! read. `remaining_calls = remaining_iterations + 1` counts the call being
//! built. The notice fires at most once, on the first dispatched request with
//! `remaining_calls <= 3` (`iteration_limit > 3`) whose workspace has live
//! edits, and it states the exact remaining count.
//!
//! Scope is decided once at run start: a plain direct `generic` minimal-loop run
//! without a completion contract, without admitted profile tools, and without a
//! structured-stage run. Step 1 (`post_edit_wrap_up`) owns a request whenever
//! its nudge is queued; this notice skips that request without marking itself
//! delivered, so it can fire on the next one. It never appears on the same
//! request as step 1, #957, or the #958 sentence without sharing that request's
//! dispatch state.
//!
//! The notice request is recorded only when it reached the client. The leaf
//! wraps its provider call in the same dispatch state as the #958 sentence when
//! both share a request, so a cancel before dispatch records nothing and a call
//! interrupted after dispatch records exactly one
//! `post_edit_low_budget_wrap_up` event with fixed identifiers and numbers only.

use std::borrow::Cow;
use std::ops::DerefMut;
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::config::Config;
use crate::eval_events;
use crate::provider_call;
use crate::providers::{AssistantReply, ChatClient, ProviderResponseMetadata, ResponseTiming};
use crate::state::ConversationMessage;
use crate::tools::registry::ToolSpec;

use super::super::budget_closing::{self, CLOSED_ERROR, RequestDispatch};
use super::RunSessionOptions;

/// Event name. Registered in `FIXED_IDENTIFIERS`; additive to every existing
/// event.
pub(crate) const EVENT: &str = "post_edit_low_budget_wrap_up";
/// Version of [`notice`]; recorded in every event.
pub(crate) const PROMPT_VERSION: u32 = 1;
/// The notice goes into the first request with this many calls left, counting
/// the request itself.
pub(crate) const LOW_BUDGET_REMAINING_CALLS: usize = 3;

/// The stable middle of the notice. `note_request` uses it to confirm that the
/// built request really carries the notice; the wall of the text is
/// [`notice`].
const NOTICE_LEAD: &str = "including this one, and the workspace already has edits.";

/// The fixed guidance-only wrap-up notice for one remaining-call count.
///
/// Wording constraints (Issue #1265): it states the count and that edits exist,
/// sends the model to a minimal fix or one concise verification before it
/// concludes, allows an honest unfinished report, forbids claiming an
/// unverified check passed, and does not reuse the Step 1 `SHARED_NOTE` phrase.
pub(crate) fn notice(remaining_calls: usize) -> String {
    let (call, verb) = if remaining_calls == 1 {
        ("model call", "remains")
    } else {
        ("model calls", "remain")
    };
    format!(
        "{remaining_calls} {call} {verb}, including this one, and the workspace already has \
         edits. Do not start new refactors or exploratory loops. If a minimal fix or one \
         concise verification is still needed, do it within these calls, then conclude with a \
         summary of the edits and the verification results you observed. If work is unfinished \
         or unverified (for example, when the host does not have a tool or module), say so \
         honestly; never claim a check passed unless it ran and succeeded. The active \
         completion and verification gates still apply."
    )
}

/// Per-run low-budget wrap-up state.
#[derive(Debug)]
pub(crate) struct LowBudgetWrapUp {
    enabled: bool,
    delivered: bool,
    events_path: Option<PathBuf>,
    /// `(iteration, remaining_calls, iteration_limit)` of a composed notice
    /// that is not yet known to be in a sent request.
    staged: Option<(usize, usize, usize)>,
    /// The same, once the built request was found to carry the notice and
    /// before the provider call returned.
    awaiting_dispatch: Option<(usize, usize, usize)>,
    /// Leaf tests hold the notice request's worker before it dispatches.
    #[cfg(test)]
    dispatch_gate: Option<std::sync::Arc<tests::DispatchGate>>,
}

impl LowBudgetWrapUp {
    /// Decides the scope once, at run start. `budget_closing_enabled` is the
    /// Issue #957 state, read once so this leaf never inspects it again.
    pub(crate) fn start(
        config: &Config,
        options: &RunSessionOptions,
        completion_contract: bool,
        budget_closing_enabled: bool,
        admission: super::profile_tool_runtime::SessionAdmission,
    ) -> Self {
        let enabled = budget_closing::in_scope(config, options, completion_contract)
            && !budget_closing_enabled
            && !admission.has_profile_tools
            && !admission.has_stage_run;
        Self {
            enabled,
            delivered: false,
            events_path: config.eval_events_path.as_deref().map(Path::to_path_buf),
            staged: None,
            awaiting_dispatch: None,
            #[cfg(test)]
            dispatch_gate: None,
        }
    }

    /// Whether this run is in the leaf's scope at all. The run uses it to pick
    /// this leaf's provider-call entry instead of the #957 one.
    pub(crate) fn enabled(&self) -> bool {
        self.enabled
    }

    /// The feedback for the request about to be built. Composes the notice once
    /// when this request is the first one with `remaining_calls <= 3` and live
    /// workspace edits. `step1_on_request` defers to the next turn without
    /// marking the notice delivered. `has_live_edits` is called only on the
    /// candidate turns, so earlier turns pay no workspace scan.
    pub(crate) fn compose<'a>(
        &mut self,
        remaining_iterations: usize,
        iteration_limit: usize,
        pending: Option<Cow<'a, str>>,
        step1_on_request: bool,
        has_live_edits: impl FnOnce() -> bool,
    ) -> Option<Cow<'a, str>> {
        if !self.enabled || self.delivered || step1_on_request {
            return pending;
        }
        let remaining_calls = remaining_iterations + 1;
        if iteration_limit <= LOW_BUDGET_REMAINING_CALLS
            || remaining_calls > LOW_BUDGET_REMAINING_CALLS
        {
            return pending;
        }
        if !has_live_edits() {
            return pending;
        }
        let iteration = iteration_limit - remaining_iterations;
        self.staged = Some((iteration, remaining_calls, iteration_limit));
        let notice = notice(remaining_calls);
        Some(Cow::Owned(match pending {
            Some(pending) => format!("{pending}\n\n{notice}"),
            None => notice,
        }))
    }

    /// Called with the final messages of the request about to be handed to the
    /// provider call. A composed notice is kept for
    /// [`Self::chat_with_cancel_and_stream`] only when that request really
    /// carries it.
    pub(crate) fn note_request(&mut self, messages: &[ConversationMessage]) {
        let staged = self.staged.take();
        self.awaiting_dispatch = staged.filter(|_| {
            self.enabled
                && !self.delivered
                && messages
                    .iter()
                    .any(|message| message.content.contains(NOTICE_LEAD))
        });
    }

    /// Runs the existing provider call
    /// ([`provider_call::chat_with_cancel_and_stream`]) with the same arguments
    /// and returns its outcome unchanged. Every request but the one that
    /// carries the notice hands `client` itself to the provider call.
    ///
    /// The notice request alone hands over a private [`DispatchWatch`] instead.
    /// The watch and this function share one state per request: the watch takes
    /// it to dispatched right before it asks the client, and this function
    /// closes it once the provider call returned. The notice is recorded
    /// exactly when the request was dispatched, including a call interrupted
    /// after that; a call cancelled before dispatch records nothing, and the
    /// watch then never asks the client.
    ///
    /// `inner` is the dispatch state of a guard inside `client` (the Issue
    /// #958 watch of a request that also carries its sentence). The notice
    /// request then shares it: the inner guard, nearer the client, takes the
    /// one decision and this function reads the same answer.
    pub(crate) fn chat_with_cancel_and_stream<F>(
        &mut self,
        client: &mut dyn ChatClient,
        inner: Option<RequestDispatch>,
        config: &Config,
        request: provider_call::ProviderChatRequest<'_>,
        is_cancelled: F,
        on_chunk: &mut (dyn FnMut(&str) -> anyhow::Result<()> + '_),
    ) -> provider_call::ProviderCallOutcome
    where
        F: Fn() -> bool,
    {
        let Some((iteration, remaining_calls, iteration_limit)) = self.awaiting_dispatch.take()
        else {
            return provider_call::chat_with_cancel_and_stream(
                client,
                config,
                request,
                is_cancelled,
                on_chunk,
            );
        };
        let decides = inner.is_none();
        let state = inner.unwrap_or_else(RequestDispatch::new);
        let mut watch = DispatchWatch {
            inner: client,
            state: state.clone(),
            decides,
            #[cfg(test)]
            gate: self.dispatch_gate.clone(),
        };
        let outcome = provider_call::chat_with_cancel_and_stream(
            &mut watch,
            config,
            request,
            is_cancelled,
            on_chunk,
        );
        if state.close() && !self.delivered {
            self.delivered = true;
            eval_events::emit(
                self.events_path.as_deref(),
                json!({
                    "event": EVENT,
                    "prompt_version": PROMPT_VERSION,
                    "iteration": iteration,
                    "iteration_limit": iteration_limit,
                    "remaining_calls": remaining_calls,
                }),
            );
        }
        outcome
    }
}

/// A [`ChatClient`] that forwards every call unchanged to the client it wraps,
/// except that `chat` and `chat_stream` first take the request's shared state
/// from pending to dispatched; when the run already closed the request they
/// return the interruption error without asking the client. When a guard inside
/// the wrapped client shares the state (`decides` is false), that guard takes
/// the decision instead and this one forwards. Requests, replies, stream
/// chunks, errors, cancellation, timing, and metadata otherwise pass through as
/// they are.
struct DispatchWatch<C> {
    inner: C,
    state: RequestDispatch,
    decides: bool,
    #[cfg(test)]
    gate: Option<std::sync::Arc<tests::DispatchGate>>,
}

impl<C> DispatchWatch<C> {
    /// Takes the state to dispatched, or finds it already dispatched (a
    /// second call of the same request). False when the run closed it.
    /// True without a decision when the inner guard decides.
    fn dispatch(&self) -> bool {
        #[cfg(test)]
        if let Some(gate) = &self.gate {
            gate.hold();
        }
        let proceed = !self.decides || self.state.dispatch();
        #[cfg(test)]
        if let Some(gate) = &self.gate {
            gate.decided(proceed);
        }
        proceed
    }
}

impl<C> ChatClient for DispatchWatch<C>
where
    C: DerefMut + Send,
    C::Target: ChatClient,
{
    fn label(&self) -> &str {
        self.inner.label()
    }

    fn boxed_clone(&self) -> Box<dyn ChatClient> {
        Box::new(DispatchWatch {
            inner: self.inner.boxed_clone(),
            state: self.state.clone(),
            decides: self.decides,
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
        self.inner.take_response_metadata()
    }

    fn set_cancel_token(&mut self, token: crate::providers::streaming::CancelToken) {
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
        self.inner
            .chat_stream(model, messages, tools, native_tools_enabled, on_chunk)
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
        ChatClient::chat(
            &mut *self.inner,
            model,
            messages,
            tools,
            native_tools_enabled,
        )
    }
}

#[cfg(test)]
mod tests {
    //! Leaf tests for Issue #1265: scope, threshold, step-1 deference, #957
    //! silence, and dispatch settlement.

    use std::borrow::Cow;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, mpsc};
    use std::time::Duration;

    use serde_json::Value;

    use super::{EVENT, LOW_BUDGET_REMAINING_CALLS, LowBudgetWrapUp, PROMPT_VERSION, notice};
    use crate::config::Config;
    use crate::minimal_loop::budget_closing::{BudgetClosing, set_mode_for_test};
    use crate::minimal_loop::loop_run::profile_tool_runtime::SessionAdmission;
    use crate::minimal_loop::loop_run::{RunSessionOptions, RunSessionScope, RunSessionStepKind};
    use crate::provider_call::{ProviderCallOutcome, ProviderCallScope, ProviderChatRequest};
    use crate::providers::streaming::CancelToken;
    use crate::providers::{AssistantReply, ChatClient};
    use crate::state::ConversationMessage;
    use crate::tools::registry::ToolSpec;

    const NOTICE_3: &str = "3 model calls remain, including this one, and the workspace already has edits. Do not start new refactors or exploratory loops. If a minimal fix or one concise verification is still needed, do it within these calls, then conclude with a summary of the edits and the verification results you observed. If work is unfinished or unverified (for example, when the host does not have a tool or module), say so honestly; never claim a check passed unless it ran and succeeded. The active completion and verification gates still apply.";
    const NOTICE_2: &str = "2 model calls remain, including this one, and the workspace already has edits. Do not start new refactors or exploratory loops. If a minimal fix or one concise verification is still needed, do it within these calls, then conclude with a summary of the edits and the verification results you observed. If work is unfinished or unverified (for example, when the host does not have a tool or module), say so honestly; never claim a check passed unless it ran and succeeded. The active completion and verification gates still apply.";
    const NOTICE_1: &str = "1 model call remains, including this one, and the workspace already has edits. Do not start new refactors or exploratory loops. If a minimal fix or one concise verification is still needed, do it within these calls, then conclude with a summary of the edits and the verification results you observed. If work is unfinished or unverified (for example, when the host does not have a tool or module), say so honestly; never claim a check passed unless it ran and succeeded. The active completion and verification gates still apply.";

    fn config(root: &Path) -> Config {
        let mut config = crate::tools::profile_tools::effects::config_for_test(root);
        config.eval_events_path = Some(root.join("events.jsonl"));
        config
    }

    fn started(
        config: &Config,
        options: &RunSessionOptions,
        budget_closing_enabled: bool,
        admission: SessionAdmission,
    ) -> LowBudgetWrapUp {
        LowBudgetWrapUp::start(config, options, false, budget_closing_enabled, admission)
    }

    fn compose(
        low: &mut LowBudgetWrapUp,
        remaining_iterations: usize,
        limit: usize,
        live: bool,
    ) -> Option<String> {
        low.compose(remaining_iterations, limit, None, false, || live)
            .map(Cow::into_owned)
    }

    fn events(root: &Path) -> Vec<Value> {
        std::fs::read_to_string(root.join("events.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect()
    }

    #[test]
    fn the_notice_is_fixed_english_guidance_without_the_step_1_phrase() {
        assert_eq!(notice(3), NOTICE_3);
        assert_eq!(notice(2), NOTICE_2);
        assert_eq!(notice(1), NOTICE_1);
        for text in [NOTICE_3, NOTICE_2, NOTICE_1] {
            assert!(!text.contains("does not complete the run"), "{text}");
            assert!(!text.contains("host environment is missing"), "{text}");
            assert!(!text.contains("Fix the root cause"), "{text}");
        }
    }

    #[test]
    fn the_notice_fires_once_at_three_calls_left_with_live_edits() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let mut low = started(
            &config,
            &RunSessionOptions::default(),
            false,
            Default::default(),
        );
        // Five calls left: nothing yet, and the live-edit probe is not asked.
        assert_eq!(
            low.compose(4, 5, None, false, || panic!("not a candidate turn")),
            None
        );
        let composed = low
            .compose(2, 5, Some(Cow::Borrowed("kept")), false, || true)
            .map(Cow::into_owned)
            .unwrap();
        assert_eq!(composed, format!("kept\n\n{NOTICE_3}"));
        low.note_request(&[ConversationMessage::user(composed)]);
        let mut client = Scripted::default();
        assert!(call_through(&mut low, &mut client, || false).result.is_ok());
        // Later turns (2 left, then 1) never compose again.
        assert_eq!(compose(&mut low, 1, 5, true), None);
        assert_eq!(compose(&mut low, 0, 5, true), None);
    }

    #[test]
    fn a_limit_of_three_or_less_never_composes_the_notice() {
        for limit in 0..=LOW_BUDGET_REMAINING_CALLS {
            let dir = tempfile::tempdir().unwrap();
            let config = config(dir.path());
            let mut low = started(
                &config,
                &RunSessionOptions::default(),
                false,
                Default::default(),
            );
            for remaining in (0..limit).rev() {
                assert_eq!(
                    low.compose(remaining, limit, None, false, || panic!("no probe")),
                    None
                );
            }
        }
    }

    #[test]
    fn a_turn_without_live_edits_stays_silent_and_a_later_edit_can_still_fire() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let mut low = started(
            &config,
            &RunSessionOptions::default(),
            false,
            Default::default(),
        );
        assert_eq!(compose(&mut low, 2, 5, false), None);
        let composed = compose(&mut low, 1, 5, true).unwrap();
        assert_eq!(composed, NOTICE_2);
        low.note_request(&[ConversationMessage::user(composed)]);
        let mut client = Scripted::default();
        assert!(call_through(&mut low, &mut client, || false).result.is_ok());
        assert_eq!(compose(&mut low, 0, 5, true), None);
    }

    #[test]
    fn step_1_on_the_request_defers_without_delivering_to_the_next_turn() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let mut low = started(
            &config,
            &RunSessionOptions::default(),
            false,
            Default::default(),
        );
        assert_eq!(
            low.compose(2, 5, None, true, || panic!("step 1 skips before probing")),
            None
        );
        assert_eq!(compose(&mut low, 1, 5, true), Some(NOTICE_2.to_string()));
    }

    #[test]
    fn budget_closing_once_stays_completely_silent() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let options = RunSessionOptions::default();
        set_mode_for_test(Some("once"));
        let closing = BudgetClosing::start(&config, &options, false).unwrap();
        assert!(closing.is_enabled());
        let mut low = started(&config, &options, closing.is_enabled(), Default::default());
        assert!(!low.enabled());
        assert_eq!(compose(&mut low, 2, 5, true), None);
        set_mode_for_test(None);
    }

    #[test]
    fn every_out_of_scope_run_is_silent() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let defaults = RunSessionOptions::default();

        let mut plan_step = defaults.clone();
        plan_step.scope = RunSessionScope::PlanRunStep;
        let mut inspect = defaults.clone();
        inspect.step_kind = Some(RunSessionStepKind::Inspect);
        let mut phase = defaults.clone();
        phase.phase_scope = Some("verify".to_string());
        let mut other_profile = config.clone();
        other_profile.profile = "python-cli".to_string();
        // The bound obligation's fields are private to its module, so the
        // shared fixture builds one; the plan-step scope is removed afterwards
        // so this case tests only the recovery condition.
        let (recovery_root, recovery_config) =
            crate::planner::recovery_repair_obligation::tests::setup();
        let mut recovery = crate::planner::recovery_repair_obligation::tests::options(
            &recovery_config,
            &crate::planner::recovery_repair_obligation::tests::plan(),
            0,
        );
        recovery.scope = RunSessionScope::MinimalLoop;
        recovery.step_kind = None;
        recovery.phase_scope = None;
        assert!(recovery.recovery_obligation.is_some());

        for (label, config, options, admission) in [
            (
                "PlanRunStep",
                &config,
                &plan_step,
                SessionAdmission::default(),
            ),
            ("step kind", &config, &inspect, SessionAdmission::default()),
            ("phase scope", &config, &phase, SessionAdmission::default()),
            (
                "recovery obligation",
                &recovery_config,
                &recovery,
                SessionAdmission::default(),
            ),
            (
                "non-generic profile",
                &other_profile,
                &defaults,
                SessionAdmission::default(),
            ),
            (
                "admitted pack",
                &config,
                &defaults,
                SessionAdmission {
                    has_profile_tools: true,
                    has_stage_run: false,
                },
            ),
            (
                "stage run",
                &config,
                &defaults,
                SessionAdmission {
                    has_profile_tools: true,
                    has_stage_run: true,
                },
            ),
        ] {
            let mut low = started(config, options, false, admission);
            assert!(!low.enabled(), "{label}");
            assert_eq!(compose(&mut low, 2, 5, true), None, "{label}");
        }
        drop(recovery_root);

        let mut low = LowBudgetWrapUp::start(&config, &defaults, true, false, Default::default());
        assert!(!low.enabled(), "completion contract");
        assert_eq!(compose(&mut low, 2, 5, true), None, "completion contract");
    }

    /// A scripted client that records the request it was asked for.
    #[derive(Clone, Default)]
    struct Scripted {
        requests: Arc<Mutex<Vec<Vec<ConversationMessage>>>>,
    }

    impl ChatClient for Scripted {
        fn label(&self) -> &str {
            "scripted"
        }

        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }

        fn chat(
            &mut self,
            _model: &str,
            messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            self.requests.lock().unwrap().push(messages.to_vec());
            Ok(AssistantReply::text("ok"))
        }
    }

    fn call_through(
        low: &mut LowBudgetWrapUp,
        client: &mut dyn ChatClient,
        is_cancelled: impl Fn() -> bool,
    ) -> ProviderCallOutcome {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let messages = [ConversationMessage::user("hello")];
        low.chat_with_cancel_and_stream(
            client,
            None,
            &config,
            ProviderChatRequest {
                scope: ProviderCallScope::Executor,
                model: "m",
                messages: &messages,
                tools: &[],
                native_tools_enabled: true,
            },
            is_cancelled,
            &mut |_| Ok(()),
        )
    }

    #[test]
    fn a_request_that_does_not_carry_the_notice_records_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let mut low = started(
            &config,
            &RunSessionOptions::default(),
            false,
            Default::default(),
        );
        assert!(low.compose(2, 5, None, false, || true).is_some());
        low.note_request(&[ConversationMessage::user("something else")]);
        let mut client = Scripted::default();
        let outcome = call_through(&mut low, &mut client, || false);
        assert!(outcome.result.is_ok());
        assert_eq!(client.requests.lock().unwrap().len(), 1);
        assert!(events(dir.path()).is_empty());
        assert_eq!(compose(&mut low, 1, 5, true), Some(NOTICE_2.to_string()));
    }

    #[test]
    fn a_dispatched_notice_records_exactly_one_event_with_five_fixed_keys() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let mut low = started(
            &config,
            &RunSessionOptions::default(),
            false,
            Default::default(),
        );
        let composed = low
            .compose(2, 5, None, false, || true)
            .map(Cow::into_owned)
            .unwrap();
        low.note_request(&[ConversationMessage::user(composed)]);
        let mut client = Scripted::default();
        let outcome = call_through(&mut low, &mut client, || false);
        assert!(outcome.result.is_ok());
        let events = events(dir.path());
        assert_eq!(events.len(), 1, "{events:?}");
        let event = &events[0];
        assert_eq!(event["event"], EVENT);
        assert_eq!(event["prompt_version"], PROMPT_VERSION);
        assert_eq!(event["iteration"], 3);
        assert_eq!(event["iteration_limit"], 5);
        assert_eq!(event["remaining_calls"], 3);
        let keys = event
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        let mut expected = vec![
            "event",
            "schema_version",
            "prompt_version",
            "iteration",
            "iteration_limit",
            "remaining_calls",
        ];
        let mut keys_sorted = keys.clone();
        keys_sorted.sort();
        expected.sort();
        assert_eq!(keys_sorted, expected, "{event}");
    }

    #[test]
    fn a_cancel_before_dispatch_records_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let mut low = started(
            &config,
            &RunSessionOptions::default(),
            false,
            Default::default(),
        );
        let composed = low
            .compose(2, 5, None, false, || true)
            .map(Cow::into_owned)
            .unwrap();
        low.note_request(&[ConversationMessage::user(composed)]);
        let mut client = Scripted::default();
        let outcome = call_through(&mut low, &mut client, || true);
        assert!(outcome.aborted_by_user);
        assert!(client.requests.lock().unwrap().is_empty());
        assert!(events(dir.path()).is_empty());
    }

    /// Holds the notice request's provider-call worker right before the watch
    /// takes its dispatch state, and reports the watch's decision.
    #[derive(Debug)]
    pub(super) struct DispatchGate {
        reached: AtomicBool,
        released: (Mutex<bool>, Condvar),
        decided: Mutex<mpsc::Sender<bool>>,
    }

    impl DispatchGate {
        fn new() -> (Arc<Self>, mpsc::Receiver<bool>) {
            let (sender, receiver) = mpsc::channel();
            let gate = Self {
                reached: AtomicBool::new(false),
                released: (Mutex::new(false), Condvar::new()),
                decided: Mutex::new(sender),
            };
            (Arc::new(gate), receiver)
        }

        pub(super) fn hold(&self) {
            self.reached.store(true, Ordering::SeqCst);
            let (lock, condvar) = &self.released;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = condvar.wait(released).unwrap();
            }
        }

        pub(super) fn decided(&self, proceeded: bool) {
            let _ = self.decided.lock().unwrap().send(proceeded);
        }

        fn release(&self) {
            let (lock, condvar) = &self.released;
            *lock.lock().unwrap() = true;
            condvar.notify_all();
        }
    }

    /// A client that, once asked, reports it and waits until the provider call
    /// gives up on the request (it cancels the token on every exit).
    #[derive(Clone)]
    struct HoldsUntilCancelled {
        received: Arc<AtomicBool>,
        calls: Arc<Mutex<usize>>,
        token: Option<CancelToken>,
    }

    impl ChatClient for HoldsUntilCancelled {
        fn label(&self) -> &str {
            "holding"
        }

        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }

        fn set_cancel_token(&mut self, token: CancelToken) {
            self.token = Some(token);
        }

        fn chat(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            *self.calls.lock().unwrap() += 1;
            self.received.store(true, Ordering::SeqCst);
            let token = self.token.clone().expect("the provider call sets a token");
            let started = std::time::Instant::now();
            while !token.is_cancelled() && started.elapsed() < Duration::from_secs(60) {
                std::thread::sleep(Duration::from_millis(1));
            }
            anyhow::bail!("scripted request interrupted")
        }
    }

    #[test]
    fn an_interruption_after_dispatch_records_the_notice_once() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let mut low = started(
            &config,
            &RunSessionOptions::default(),
            false,
            Default::default(),
        );
        let composed = low
            .compose(2, 5, None, false, || true)
            .map(Cow::into_owned)
            .unwrap();
        low.note_request(&[ConversationMessage::user(composed)]);
        let received = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(Mutex::new(0));
        let mut client = HoldsUntilCancelled {
            received: Arc::clone(&received),
            calls: Arc::clone(&calls),
            token: None,
        };
        let outcome = call_through(&mut low, &mut client, || received.load(Ordering::SeqCst));
        assert!(outcome.aborted_by_user);
        assert_eq!(*calls.lock().unwrap(), 1);
        let events = events(dir.path());
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0]["event"], EVENT);
    }

    #[test]
    fn a_worker_that_reaches_the_client_after_the_call_returned_never_records() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let mut low = started(
            &config,
            &RunSessionOptions::default(),
            false,
            Default::default(),
        );
        let composed = low
            .compose(2, 5, None, false, || true)
            .map(Cow::into_owned)
            .unwrap();
        low.note_request(&[ConversationMessage::user(composed)]);
        let (gate, decided) = DispatchGate::new();
        low.dispatch_gate = Some(Arc::clone(&gate));
        let mut client = Scripted::default();
        let held = Arc::clone(&gate);
        let outcome = call_through(&mut low, &mut client, move || {
            held.reached.load(Ordering::SeqCst)
        });
        assert!(outcome.aborted_by_user);
        assert!(events(dir.path()).is_empty());
        gate.release();
        let proceeded = decided
            .recv_timeout(Duration::from_secs(60))
            .expect("the worker decides once released");
        assert!(!proceeded);
        assert!(client.requests.lock().unwrap().is_empty());
        assert!(events(dir.path()).is_empty());
    }
}
