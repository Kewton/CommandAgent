//! Issue #1418: retry transient provider failures at the loop layer.
//!
//! The provider layer retries a send before the first stream chunk with its
//! own `--chat-retries` budget. This leaf covers the failures that come back
//! to the loop as a failed turn: a stream error after partial output, an
//! inline stream error, a connection failure, an HTTP 429/500/502/503/504
//! response, and a provider request timeout. It resends the same turn at most
//! twice with a 1 s then 2 s backoff, never past the remaining stage/run wall
//! clock or the configured chat timeout. Permanent 4xx statuses, context
//! length errors, authentication failures, user aborts, run-budget refusals,
//! provider-turn timeouts, parse failures, and anything unclassified are not
//! retried.
//!
//! Nothing of a failed turn reaches the session history: the reply is added
//! only after the turn succeeds, and a resend reuses the failed request's
//! messages unchanged. The two additive events are `provider_transient_retry`
//! and `provider_transient_retry_exhausted`.

use std::path::Path;
use std::time::Duration;

use serde_json::json;

use crate::eval_events;

/// Maximum resends of one turn. A turn is sent once plus at most this many
/// resends.
pub(crate) const MAX_RETRIES: usize = 2;

/// Backoff before the first resend.
pub(crate) const FIRST_RETRY_BACKOFF: Duration = Duration::from_secs(1);

/// Backoff before the second resend.
pub(crate) const SECOND_RETRY_BACKOFF: Duration = Duration::from_secs(2);

const WHY_ATTEMPT_LIMIT: &str = "attempt_limit";
const WHY_REMAINING_TIME: &str = "remaining_time";
const WHY_RUN_BUDGET: &str = "run_budget";

/// The error classes this leaf recognizes from a provider's message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ErrorClass {
    StreamAfterPartialOutput,
    StreamInlineError,
    ConnectionFailure,
    RequestTimeout,
    Http429,
    Http500,
    Http502,
    Http503,
    Http504,
    RunBudget,
    NotTransient,
}

impl ErrorClass {
    fn as_str(self) -> &'static str {
        match self {
            Self::StreamAfterPartialOutput => "stream_after_partial_output",
            Self::StreamInlineError => "stream_inline_error",
            Self::ConnectionFailure => "connection_failure",
            Self::RequestTimeout => "request_timeout",
            Self::Http429 => "http_429",
            Self::Http500 => "http_500",
            Self::Http502 => "http_502",
            Self::Http503 => "http_503",
            Self::Http504 => "http_504",
            Self::RunBudget => "run_budget",
            Self::NotTransient => "not_transient",
        }
    }

    fn is_transient(self) -> bool {
        matches!(
            self,
            Self::StreamAfterPartialOutput
                | Self::StreamInlineError
                | Self::ConnectionFailure
                | Self::RequestTimeout
                | Self::Http429
                | Self::Http500
                | Self::Http502
                | Self::Http503
                | Self::Http504
        )
    }
}

/// The one classifier for a provider error message.
pub(crate) fn classify(message: &str) -> ErrorClass {
    let lower = message.to_ascii_lowercase();
    if lower.trim().is_empty() {
        return ErrorClass::NotTransient;
    }
    if crate::provider_call::is_aborted_by_user(&lower)
        || lower.contains("provider_turn_timeout")
        || lower.contains("provider call exceeded configured deadline")
        || lower.contains("planner_ultra_timeout")
        || lower.contains("phase_step_planner_timeout")
        || is_context_length_error(&lower)
    {
        return ErrorClass::NotTransient;
    }
    if lower.contains("run budget refused") {
        return ErrorClass::RunBudget;
    }
    if let Some(status) = http_status(&lower) {
        return match status {
            429 => ErrorClass::Http429,
            500 => ErrorClass::Http500,
            502 => ErrorClass::Http502,
            503 => ErrorClass::Http503,
            504 => ErrorClass::Http504,
            _ => ErrorClass::NotTransient,
        };
    }
    if crate::providers::streaming::is_after_first_chunk_error(&lower) {
        return ErrorClass::StreamAfterPartialOutput;
    }
    if lower.contains("stream failed with an inline error") {
        return ErrorClass::StreamInlineError;
    }
    if is_parse_failure(&lower) {
        return ErrorClass::NotTransient;
    }
    if lower.contains("request failed:") {
        if has_timeout_marker(&lower) {
            return ErrorClass::RequestTimeout;
        }
        return ErrorClass::ConnectionFailure;
    }
    if has_timeout_marker(&lower) {
        return ErrorClass::RequestTimeout;
    }
    ErrorClass::NotTransient
}

fn is_context_length_error(lower: &str) -> bool {
    lower.contains("context_length")
        || lower.contains("context length")
        || lower.contains("maximum context")
        || lower.contains("context window")
        || lower.contains("prompt is too long")
        || lower.contains("too many tokens")
}

fn is_parse_failure(lower: &str) -> bool {
    lower.contains("function_call")
        || lower.contains("tool call")
        || lower.contains("tool_call")
        || lower.contains("provider parse")
        || lower.contains("parse")
}

fn has_timeout_marker(lower: &str) -> bool {
    lower.contains("timed out") || lower.contains("timeout")
}

fn http_status(lower: &str) -> Option<u16> {
    const MARKER: &str = "request failed: http ";
    let start = lower.find(MARKER)? + MARKER.len();
    let digits = lower[start..]
        .chars()
        .take_while(|character| character.is_ascii_digit())
        .collect::<String>();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

/// Retry state for the current turn. A successful turn resets it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ProviderTransientRetry {
    retries: usize,
    attempts: usize,
}

impl ProviderTransientRetry {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn reset(&mut self) {
        self.retries = 0;
        self.attempts = 0;
    }

    /// Whether the loop should resend the turn after this provider call. A
    /// timeout, an explicit `--chat-retries 0`, a success, or a non-retryable
    /// error ends the turn as before.
    pub(crate) fn should_resend(
        &mut self,
        outcome: &crate::provider_call::ProviderCallOutcome,
        config: &crate::config::Config,
        remaining: Duration,
        ui: &dyn crate::tui::InteractionUi,
    ) -> bool {
        if outcome.turn_timed_out(outcome.stream_settlement.timeout_cap_secs, outcome.elapsed)
            || outcome.deadline_after_first_chunk
            || config.chat_retries == 0
        {
            return false;
        }
        let Err(err) = outcome.result.as_ref() else {
            return false;
        };
        self.record_failure(
            err,
            remaining,
            config.chat_timeout_secs,
            config.eval_events_path.as_deref(),
            &mut |attempt, attempt_limit| ui.notify_provider_resend(attempt, attempt_limit),
        )
    }

    /// Records one failed turn attempt. Returns true when the caller must
    /// resend the same request after the backoff; false when the caller must
    /// end the turn as it always did. The retry and exhaustion events are
    /// emitted here.
    #[cfg(test)]
    pub(crate) fn on_error(
        &mut self,
        err: &anyhow::Error,
        remaining: Duration,
        chat_timeout_secs: u64,
        events_path: Option<&Path>,
    ) -> bool {
        self.record_failure(
            err,
            remaining,
            chat_timeout_secs,
            events_path,
            &mut |_, _| {},
        )
    }

    fn record_failure(
        &mut self,
        err: &anyhow::Error,
        remaining: Duration,
        chat_timeout_secs: u64,
        events_path: Option<&Path>,
        notify: &mut dyn FnMut(usize, usize),
    ) -> bool {
        let message = err.to_string();
        let class = classify(&message);
        if !class.is_transient() {
            if class == ErrorClass::RunBudget && self.retries > 0 {
                self.attempts += 1;
                emit_exhausted(events_path, self.attempts, class, WHY_RUN_BUDGET);
            }
            return false;
        }
        self.attempts += 1;
        let Some(backoff) = backoff_for(self.retries) else {
            emit_exhausted(events_path, self.attempts, class, WHY_ATTEMPT_LIMIT);
            return false;
        };
        let required = backoff.saturating_add(Duration::from_secs(chat_timeout_secs));
        if remaining < required {
            emit_exhausted(events_path, self.attempts, class, WHY_REMAINING_TIME);
            return false;
        }
        self.retries += 1;
        emit_retry(events_path, self.retries, class, backoff, &message);
        notify(self.retries, MAX_RETRIES);
        sleep_for(backoff);
        true
    }
}

fn backoff_for(retry_index: usize) -> Option<Duration> {
    match retry_index {
        0 => Some(FIRST_RETRY_BACKOFF),
        1 => Some(SECOND_RETRY_BACKOFF),
        _ => None,
    }
}

fn emit_retry(
    events_path: Option<&Path>,
    attempt: usize,
    class: ErrorClass,
    backoff: Duration,
    message: &str,
) {
    eval_events::emit(
        events_path,
        json!({
            "event": "provider_transient_retry",
            "attempt": attempt,
            "attempt_limit": MAX_RETRIES,
            "error_class": class.as_str(),
            "backoff_ms": backoff.as_millis().min(u128::from(u64::MAX)) as u64,
            "reason": eval_events::body_snippet(message),
        }),
    );
}

fn emit_exhausted(events_path: Option<&Path>, attempts: usize, class: ErrorClass, why: &str) {
    eval_events::emit(
        events_path,
        json!({
            "event": "provider_transient_retry_exhausted",
            "attempts": attempts,
            "error_class": class.as_str(),
            "why": why,
        }),
    );
}

fn sleep_for(duration: Duration) {
    #[cfg(test)]
    if record_test_sleep(duration) {
        return;
    }
    std::thread::sleep(duration);
}

#[cfg(test)]
thread_local! {
    static TEST_SLEEPS: std::cell::RefCell<Option<Vec<Duration>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn record_test_sleep(duration: Duration) -> bool {
    TEST_SLEEPS.with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some(sleeps) = slot.as_mut() {
            sleeps.push(duration);
            true
        } else {
            false
        }
    })
}

#[cfg(test)]
pub(crate) fn capture_sleeps<T>(run: impl FnOnce() -> T) -> (T, Vec<Duration>) {
    TEST_SLEEPS.with(|slot| *slot.borrow_mut() = Some(Vec::new()));
    let value = run();
    let sleeps = TEST_SLEEPS.with(|slot| slot.borrow_mut().take().unwrap_or_default());
    (value, sleeps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
        PromptLayout, Provider,
    };
    use crate::minimal_loop::loop_run::{
        RunSessionOptions, run_session_with_outcome_with_options, run_session_with_outcome_with_ui,
    };
    use crate::providers::{AssistantReply, ChatClient};
    use crate::state::{ConversationMessage, SessionSnapshot, ToolCall};
    use crate::tools::registry::ToolSpec;
    use crate::tui::status::UiStatus;
    use crate::tui::{InteractionUi, NOOP_UI, UiGuard};
    use reqwest::StatusCode;
    use serde_json::{Value, json};
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, MutexGuard};

    #[derive(Clone, Default)]
    struct RecordingUi {
        resends: Arc<Mutex<Vec<(usize, usize)>>>,
    }

    impl RecordingUi {
        fn calls(&self) -> Vec<(usize, usize)> {
            self.resends.lock().unwrap().clone()
        }
    }

    impl InteractionUi for RecordingUi {
        fn before_model_call(&self, _label: &str) -> UiGuard {
            UiGuard::noop()
        }

        fn before_tool_call(&self, _name: &str) -> UiGuard {
            UiGuard::noop()
        }

        fn publish_status(&self, _status: UiStatus) {}

        fn interrupted(&self) -> bool {
            false
        }

        fn notify_provider_resend(&self, attempt: usize, attempt_limit: usize) {
            self.resends.lock().unwrap().push((attempt, attempt_limit));
        }
    }

    #[derive(Clone)]
    struct Fake {
        replies: Arc<Mutex<Vec<anyhow::Result<AssistantReply>>>>,
        requests: Arc<Mutex<Vec<Vec<ConversationMessage>>>>,
        native: bool,
        xml_fallback: bool,
    }

    impl Fake {
        fn new(replies: Vec<anyhow::Result<AssistantReply>>) -> Self {
            Self {
                replies: Arc::new(Mutex::new(replies)),
                requests: Arc::new(Mutex::new(Vec::new())),
                native: true,
                xml_fallback: false,
            }
        }

        fn with_fallback(replies: Vec<anyhow::Result<AssistantReply>>) -> Self {
            Self {
                xml_fallback: true,
                ..Self::new(replies)
            }
        }

        fn request_count(&self) -> usize {
            self.requests.lock().unwrap().len()
        }

        fn requests(&self) -> MutexGuard<'_, Vec<Vec<ConversationMessage>>> {
            self.requests.lock().unwrap()
        }
    }

    impl ChatClient for Fake {
        fn label(&self) -> &str {
            "fake"
        }

        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }

        fn supports_native_tools(&self, _model: &str) -> bool {
            self.native
        }

        fn allows_xml_fallback(&self) -> bool {
            self.xml_fallback
        }

        fn chat(
            &mut self,
            _model: &str,
            messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            self.requests.lock().unwrap().push(messages.to_vec());
            let mut replies = self.replies.lock().unwrap();
            if replies.is_empty() {
                anyhow::bail!("fake client has no reply left");
            }
            replies.remove(0)
        }
    }

    fn config(root: PathBuf) -> Config {
        let state_dir = root.join("state");
        Config {
            workspace_root: root,
            state_dir,
            eval_events_path: None,
            completion_contract_path: None,
            yes: true,
            offline: false,
            context_budget: 1000,
            model: "m".to_string(),
            provider: Provider::Ollama,
            openai_api: OpenAiApi::ChatCompletions,
            tool_protocol: None,
            prompt_layout: PromptLayout::Stable,
            plan_preset: PlanPreset::None,
            intent_override: None,
            planner_model: "m".to_string(),
            planner_provider: Provider::Ollama,
            planner_think: Some(OllamaThink::False),
            classifier_model: "m".to_string(),
            classifier_provider: Provider::Ollama,
            openai_compatible: None,
            ollama_host: "http://localhost:11434".to_string(),
            ollama_think: None,
            lm_studio_host: "http://localhost:1234".to_string(),
            num_predict: 100,
            max_iterations: 8,
            recovery_plan_auto_runs: 0,
            chat_timeout_secs: 30,
            chat_timeout_source: "override:test".to_string(),
            field_sources: ConfigFieldSources::default(),
            chat_retries: 1,
            stream: false,
            resume: None,
            fresh_session: false,
            no_footer: false,
            narration: NarrationMode::Normal,
            profile: "generic".to_string(),
            profile_explicit: false,
            profile_inference: None,
            style: "default".to_string(),
            action: Action::Repl,
        }
    }

    fn connection_error_text(error: &str) -> String {
        crate::providers::guidance::connection_error(
            Provider::Ollama,
            "http://127.0.0.1:11434",
            error,
        )
        .to_string()
    }

    fn http_status_text(status: StatusCode) -> String {
        crate::providers::guidance::http_status_error(Provider::Openai, "m", status).to_string()
    }

    fn event_values(path: &Path) -> Vec<Value> {
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect()
    }

    fn events_named<'a>(events: &'a [Value], name: &str) -> Vec<&'a Value> {
        events
            .iter()
            .filter(|event| event.get("event").and_then(Value::as_str) == Some(name))
            .collect()
    }

    fn event_field_names(event: &Value) -> Vec<String> {
        let mut names = event
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    fn run_plain(
        fake: &mut Fake,
        session: &mut SessionSnapshot,
        config: &Config,
    ) -> anyhow::Result<crate::minimal_loop::loop_run::RunSessionOutcome> {
        run_with_ui(fake, session, config, &NOOP_UI)
    }

    fn run_with_ui(
        fake: &mut Fake,
        session: &mut SessionSnapshot,
        config: &Config,
        ui: &dyn InteractionUi,
    ) -> anyhow::Result<crate::minimal_loop::loop_run::RunSessionOutcome> {
        run_session_with_outcome_with_ui(
            fake,
            session,
            "Summarize this workspace.",
            &[],
            config,
            ui,
        )
    }

    #[test]
    fn classify_names_every_transient_class() {
        let after_partial = "provider stream failed after partial output: OpenAI-compatible stream failed with an inline error";
        assert_eq!(
            classify(after_partial),
            ErrorClass::StreamAfterPartialOutput
        );
        assert_eq!(
            classify("OpenAI-compatible stream failed with an inline error"),
            ErrorClass::StreamInlineError
        );
        assert_eq!(
            classify(&connection_error_text(
                "error sending request for url (http://127.0.0.1:11434/api/chat)"
            )),
            ErrorClass::ConnectionFailure
        );
        assert_eq!(
            classify(&connection_error_text("operation timed out")),
            ErrorClass::RequestTimeout
        );
        for (status, expected) in [
            (StatusCode::TOO_MANY_REQUESTS, ErrorClass::Http429),
            (StatusCode::INTERNAL_SERVER_ERROR, ErrorClass::Http500),
            (StatusCode::BAD_GATEWAY, ErrorClass::Http502),
            (StatusCode::SERVICE_UNAVAILABLE, ErrorClass::Http503),
            (StatusCode::GATEWAY_TIMEOUT, ErrorClass::Http504),
        ] {
            let message = http_status_text(status);
            assert_eq!(classify(&message), expected, "{message}");
        }
    }

    #[test]
    fn classify_does_not_retry_permanent_or_non_provider_errors() {
        for status in [
            StatusCode::BAD_REQUEST,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
        ] {
            let message = http_status_text(status);
            assert_eq!(classify(&message), ErrorClass::NotTransient, "{message}");
        }
        assert_eq!(
            classify("context_length_exceeded: prompt is too long"),
            ErrorClass::NotTransient
        );
        assert_eq!(
            classify(&crate::providers::streaming::aborted_by_user().to_string()),
            ErrorClass::NotTransient
        );
        assert_eq!(
            classify("provider_turn_timeout: provider call exceeded configured deadline of 30s"),
            ErrorClass::NotTransient
        );
        assert_eq!(
            classify("OpenAI function_call arguments are not valid JSON"),
            ErrorClass::NotTransient
        );
        assert_eq!(
            classify("the run budget refused the send: Wallet(Budget(CostExceeded))"),
            ErrorClass::RunBudget
        );
        assert_eq!(
            classify("an error nobody classified"),
            ErrorClass::NotTransient
        );
        assert_eq!(classify(""), ErrorClass::NotTransient);
    }

    #[test]
    fn backoff_orders_one_then_two_seconds_and_emits_both_event_shapes() {
        let dir = tempfile::tempdir().unwrap();
        let events_path = dir.path().join("events.jsonl");
        let message = "provider stream failed after partial output: sk-secret-partial\nend";
        let err = anyhow::anyhow!("{message}");
        let mut state = ProviderTransientRetry::new();

        let (first, sleeps) = capture_sleeps(|| {
            state.on_error(&err, Duration::from_secs(60), 30, Some(&events_path))
        });
        assert!(first);
        assert_eq!(sleeps, vec![FIRST_RETRY_BACKOFF]);

        let (second, sleeps) = capture_sleeps(|| {
            state.on_error(&err, Duration::from_secs(60), 30, Some(&events_path))
        });
        assert!(second);
        assert_eq!(sleeps, vec![SECOND_RETRY_BACKOFF]);

        let (third, sleeps) = capture_sleeps(|| {
            state.on_error(&err, Duration::from_secs(60), 30, Some(&events_path))
        });
        assert!(!third);
        assert!(sleeps.is_empty());

        state.reset();
        let (again, sleeps) = capture_sleeps(|| {
            state.on_error(&err, Duration::from_secs(60), 30, Some(&events_path))
        });
        assert!(again);
        assert_eq!(sleeps, vec![FIRST_RETRY_BACKOFF]);

        let events = event_values(&events_path);
        let retries = events_named(&events, "provider_transient_retry");
        assert_eq!(retries.len(), 3);
        assert_eq!(retries[0]["attempt"], json!(1));
        assert_eq!(retries[0]["attempt_limit"], json!(MAX_RETRIES));
        assert_eq!(
            retries[0]["error_class"],
            json!("stream_after_partial_output")
        );
        assert_eq!(retries[0]["backoff_ms"], json!(1000));
        assert_eq!(
            retries[0]["reason"],
            json!(eval_events::body_snippet(message))
        );
        let reason = retries[0]["reason"].as_str().unwrap();
        assert!(!reason.contains("sk-secret-partial"), "{reason}");
        assert!(!reason.contains('\n'), "{reason}");
        assert_eq!(retries[1]["attempt"], json!(2));
        assert_eq!(retries[1]["backoff_ms"], json!(2000));
        assert_eq!(retries[2]["attempt"], json!(1));
        assert_eq!(
            event_field_names(retries[0]),
            vec![
                "attempt",
                "attempt_limit",
                "backoff_ms",
                "error_class",
                "event",
                "reason",
                "schema_version",
            ]
        );

        let exhausted = events_named(&events, "provider_transient_retry_exhausted");
        assert_eq!(exhausted.len(), 1);
        assert_eq!(exhausted[0]["attempts"], json!(3));
        assert_eq!(
            exhausted[0]["error_class"],
            json!("stream_after_partial_output")
        );
        assert_eq!(exhausted[0]["why"], json!("attempt_limit"));
        assert_eq!(
            event_field_names(exhausted[0]),
            vec!["attempts", "error_class", "event", "schema_version", "why",]
        );
    }

    #[test]
    fn insufficient_remaining_time_emits_exhausted_without_sleeping() {
        let dir = tempfile::tempdir().unwrap();
        let events_path = dir.path().join("events.jsonl");
        let message = connection_error_text(
            "error sending request for url (http://127.0.0.1:11434/api/chat)",
        );
        let err = anyhow::anyhow!("{message}");
        let mut state = ProviderTransientRetry::new();

        let (retry, sleeps) =
            capture_sleeps(|| state.on_error(&err, Duration::from_secs(4), 4, Some(&events_path)));
        assert!(!retry);
        assert!(sleeps.is_empty());

        let events = event_values(&events_path);
        assert!(events_named(&events, "provider_transient_retry").is_empty());
        let exhausted = events_named(&events, "provider_transient_retry_exhausted");
        assert_eq!(exhausted.len(), 1);
        assert_eq!(exhausted[0]["attempts"], json!(1));
        assert_eq!(exhausted[0]["error_class"], json!("connection_failure"));
        assert_eq!(exhausted[0]["why"], json!("remaining_time"));
    }

    #[test]
    fn run_budget_refusal_after_a_retry_emits_exhausted_and_stops() {
        let dir = tempfile::tempdir().unwrap();
        let events_path = dir.path().join("events.jsonl");
        let transient = anyhow::anyhow!(
            "provider stream failed after partial output: OpenAI-compatible stream failed with an inline error"
        );
        let budget =
            anyhow::anyhow!("the run budget refused the send: Wallet(Budget(CostExceeded))");
        let mut state = ProviderTransientRetry::new();
        let (retry, _) = capture_sleeps(|| {
            state.on_error(&transient, Duration::from_secs(60), 30, Some(&events_path))
        });
        assert!(retry);
        let (retry, sleeps) = capture_sleeps(|| {
            state.on_error(&budget, Duration::from_secs(60), 30, Some(&events_path))
        });
        assert!(!retry);
        assert!(sleeps.is_empty());

        let events = event_values(&events_path);
        let exhausted = events_named(&events, "provider_transient_retry_exhausted");
        assert_eq!(exhausted.len(), 1);
        assert_eq!(exhausted[0]["attempts"], json!(2));
        assert_eq!(exhausted[0]["error_class"], json!("run_budget"));
        assert_eq!(exhausted[0]["why"], json!("run_budget"));

        let fresh_path = dir.path().join("fresh-events.jsonl");
        let mut fresh = ProviderTransientRetry::new();
        let (retry, sleeps) = capture_sleeps(|| {
            fresh.on_error(&budget, Duration::from_secs(60), 30, Some(&fresh_path))
        });
        assert!(!retry);
        assert!(sleeps.is_empty());
        assert!(!fresh_path.exists());
    }

    #[test]
    fn resend_notifications_are_sent_once_per_retry_and_never_without_one() {
        let failure = "provider stream failed after partial output: OpenAI-compatible stream failed with an inline error";

        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path().to_path_buf());
        let mut fake = Fake::new(vec![
            Err(anyhow::anyhow!(failure)),
            Err(anyhow::anyhow!(failure)),
            Err(anyhow::anyhow!(failure)),
        ]);
        let mut session = SessionSnapshot::new();
        let ui = RecordingUi::default();
        let (result, sleeps) = capture_sleeps(|| run_with_ui(&mut fake, &mut session, &cfg, &ui));
        assert!(result.is_err());
        assert_eq!(sleeps, vec![FIRST_RETRY_BACKOFF, SECOND_RETRY_BACKOFF]);
        assert_eq!(ui.calls(), vec![(1, 2), (2, 2)]);

        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path().to_path_buf());
        let bad_request = http_status_text(StatusCode::BAD_REQUEST);
        let mut fake = Fake::new(vec![Err(anyhow::anyhow!("{bad_request}"))]);
        let mut session = SessionSnapshot::new();
        let ui = RecordingUi::default();
        let (result, sleeps) = capture_sleeps(|| run_with_ui(&mut fake, &mut session, &cfg, &ui));
        assert!(result.is_err());
        assert!(sleeps.is_empty());
        assert!(ui.calls().is_empty());

        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path().to_path_buf());
        let mut fake = Fake::new(vec![Ok(AssistantReply::text("done"))]);
        let mut session = SessionSnapshot::new();
        let ui = RecordingUi::default();
        let (result, sleeps) = capture_sleeps(|| run_with_ui(&mut fake, &mut session, &cfg, &ui));
        assert_eq!(result.unwrap().final_text, "done");
        assert!(sleeps.is_empty());
        assert!(ui.calls().is_empty());
    }

    #[test]
    fn chat_retries_zero_disables_loop_resends() {
        let dir = tempfile::tempdir().unwrap();
        let events_path = dir.path().join("events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events_path.clone());
        cfg.chat_retries = 0;
        let message = connection_error_text(
            "error sending request for url (http://127.0.0.1:11434/api/chat)",
        );
        let mut fake = Fake::new(vec![
            Err(anyhow::anyhow!("{message}")),
            Ok(AssistantReply::text("unused")),
        ]);
        let mut session = SessionSnapshot::new();
        let (result, sleeps) = capture_sleeps(|| run_plain(&mut fake, &mut session, &cfg));

        assert_eq!(result.unwrap_err().to_string(), message);
        assert!(sleeps.is_empty());
        assert_eq!(fake.request_count(), 1);
        let events = event_values(&events_path);
        assert!(events_named(&events, "provider_transient_retry").is_empty());
        assert!(events_named(&events, "provider_transient_retry_exhausted").is_empty());
    }

    #[test]
    fn partial_output_after_first_chunk_retries_with_same_messages_and_discards_fragments() {
        let dir = tempfile::tempdir().unwrap();
        let events_path = dir.path().join("events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events_path.clone());
        let failure = "provider stream failed after partial output: PARTIAL_TEXT_FRAGMENT tool_call_fragment Write({\"path\":\"leak.txt\"}) OpenAI-compatible stream failed with an inline error";
        let mut fake = Fake::new(vec![
            Err(anyhow::anyhow!(failure)),
            Ok(AssistantReply::text("done")),
        ]);
        let mut session = SessionSnapshot::new();
        let (result, sleeps) = capture_sleeps(|| run_plain(&mut fake, &mut session, &cfg));

        let outcome = result.unwrap();
        assert_eq!(outcome.final_text, "done");
        assert_eq!(sleeps, vec![FIRST_RETRY_BACKOFF]);
        let requests = fake.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0], requests[1]);
        assert!(
            requests.iter().flatten().all(|message| {
                !message.content.contains("PARTIAL_TEXT_FRAGMENT")
                    && !message.content.contains("tool_call_fragment")
                    && !message.content.contains("leak.txt")
                    && message.tool_calls.is_empty()
            }),
            "{requests:?}"
        );
        assert!(
            session.messages.iter().all(|message| {
                !message.content.contains("PARTIAL_TEXT_FRAGMENT")
                    && !message.content.contains("tool_call_fragment")
                    && !message.content.contains("leak.txt")
                    && message.tool_calls.is_empty()
            }),
            "{:?}",
            session.messages
        );
        assert_eq!(
            session
                .messages
                .iter()
                .filter(|message| message.role == "assistant")
                .map(|message| message.content.as_str())
                .collect::<Vec<_>>(),
            vec!["done"]
        );
        assert!(!dir.path().join("leak.txt").exists());
        let events = event_values(&events_path);
        let retries = events_named(&events, "provider_transient_retry");
        assert_eq!(retries.len(), 1);
        assert_eq!(retries[0]["attempt"], json!(1));
        assert_eq!(
            retries[0]["error_class"],
            json!("stream_after_partial_output")
        );
        assert!(events_named(&events, "provider_transient_retry_exhausted").is_empty());
    }

    #[test]
    fn every_transient_class_resends_the_same_turn_and_continues() {
        let cases = [
            (
                "stream_after_partial_output",
                "provider stream failed after partial output: OpenAI-compatible stream failed with an inline error".to_string(),
            ),
            (
                "stream_inline_error",
                "OpenAI-compatible stream failed with an inline error".to_string(),
            ),
            (
                "connection_failure",
                connection_error_text("error sending request for url (http://127.0.0.1:11434/api/chat)"),
            ),
            (
                "request_timeout",
                connection_error_text("operation timed out"),
            ),
            ("http_429", http_status_text(StatusCode::TOO_MANY_REQUESTS)),
            ("http_500", http_status_text(StatusCode::INTERNAL_SERVER_ERROR)),
            ("http_502", http_status_text(StatusCode::BAD_GATEWAY)),
            ("http_503", http_status_text(StatusCode::SERVICE_UNAVAILABLE)),
            ("http_504", http_status_text(StatusCode::GATEWAY_TIMEOUT)),
        ];
        for (class, message) in cases {
            let dir = tempfile::tempdir().unwrap();
            let events_path = dir.path().join("events.jsonl");
            let mut cfg = config(dir.path().to_path_buf());
            cfg.eval_events_path = Some(events_path.clone());
            let mut fake = Fake::new(vec![
                Err(anyhow::anyhow!("{message}")),
                Ok(AssistantReply::text("done")),
            ]);
            let mut session = SessionSnapshot::new();
            let (result, sleeps) = capture_sleeps(|| run_plain(&mut fake, &mut session, &cfg));

            assert_eq!(result.unwrap().final_text, "done", "{class}");
            assert_eq!(sleeps, vec![FIRST_RETRY_BACKOFF], "{class}");
            assert_eq!(fake.request_count(), 2, "{class}");
            let requests = fake.requests();
            assert_eq!(requests[0], requests[1], "{class}");
            drop(requests);
            let events = event_values(&events_path);
            let retries = events_named(&events, "provider_transient_retry");
            assert_eq!(retries.len(), 1, "{class}: {events:?}");
            assert_eq!(retries[0]["error_class"], json!(class), "{class}");
            assert_eq!(retries[0]["attempt"], json!(1), "{class}");
            assert!(events_named(&events, "provider_transient_retry_exhausted").is_empty());
        }
    }

    #[test]
    fn permanent_and_non_provider_errors_are_not_resent() {
        let cases = [
            ("http_400", http_status_text(StatusCode::BAD_REQUEST)),
            ("http_401", http_status_text(StatusCode::UNAUTHORIZED)),
            ("http_403", http_status_text(StatusCode::FORBIDDEN)),
            ("http_404", http_status_text(StatusCode::NOT_FOUND)),
            (
                "context_length",
                "context_length_exceeded: maximum context length".to_string(),
            ),
            (
                "cancel",
                crate::providers::streaming::aborted_by_user().to_string(),
            ),
            (
                "run_budget",
                "the run budget refused the send: Wallet(Budget(CostExceeded))".to_string(),
            ),
            (
                "provider_turn_timeout",
                "provider_turn_timeout: provider call exceeded configured deadline of 30s"
                    .to_string(),
            ),
        ];
        for (label, message) in cases {
            let dir = tempfile::tempdir().unwrap();
            let events_path = dir.path().join("events.jsonl");
            let mut cfg = config(dir.path().to_path_buf());
            cfg.eval_events_path = Some(events_path.clone());
            let mut fake = Fake::new(vec![Err(anyhow::anyhow!("{message}"))]);
            let mut session = SessionSnapshot::new();
            let (result, sleeps) = capture_sleeps(|| run_plain(&mut fake, &mut session, &cfg));

            let err = result.unwrap_err().to_string();
            assert_eq!(err, message, "{label}");
            assert!(sleeps.is_empty(), "{label}");
            assert_eq!(fake.request_count(), 1, "{label}");
            let events = event_values(&events_path);
            assert!(
                events_named(&events, "provider_transient_retry").is_empty(),
                "{label}: {events:?}"
            );
            assert!(
                events_named(&events, "provider_transient_retry_exhausted").is_empty(),
                "{label}: {events:?}"
            );
        }
    }

    #[test]
    fn three_failures_emit_exhausted_and_end_with_the_same_error_and_denied_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let events_path = dir.path().join("events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events_path.clone());
        let failure = "provider stream failed after partial output: OpenAI-compatible stream failed with an inline error";
        let mut fake = Fake::with_fallback(vec![
            Err(anyhow::anyhow!(failure)),
            Err(anyhow::anyhow!(failure)),
            Err(anyhow::anyhow!(failure)),
        ]);
        let mut session = SessionSnapshot::new();
        let (result, sleeps) = capture_sleeps(|| run_plain(&mut fake, &mut session, &cfg));

        let err = result.unwrap_err().to_string();
        assert_eq!(err, failure);
        assert_eq!(sleeps, vec![FIRST_RETRY_BACKOFF, SECOND_RETRY_BACKOFF]);
        assert_eq!(fake.request_count(), 3);
        let events = event_values(&events_path);
        let retries = events_named(&events, "provider_transient_retry");
        assert_eq!(retries.len(), 2);
        assert_eq!(retries[0]["attempt"], json!(1));
        assert_eq!(retries[0]["attempt_limit"], json!(MAX_RETRIES));
        assert_eq!(retries[0]["backoff_ms"], json!(1000));
        assert_eq!(retries[1]["attempt"], json!(2));
        assert_eq!(retries[1]["backoff_ms"], json!(2000));
        let exhausted = events_named(&events, "provider_transient_retry_exhausted");
        assert_eq!(exhausted.len(), 1);
        assert_eq!(exhausted[0]["attempts"], json!(3));
        assert_eq!(
            exhausted[0]["error_class"],
            json!("stream_after_partial_output")
        );
        assert_eq!(exhausted[0]["why"], json!("attempt_limit"));
        let decisions = events_named(&events, "fallback_decision");
        assert_eq!(decisions.len(), 1, "{events:?}");
        assert_eq!(decisions[0]["allowed"], json!(false));
        assert_eq!(decisions[0]["from"], json!("native_tools"));
        assert_eq!(decisions[0]["to"], json!("xml_fallback"));
        let exhausted_at = events
            .iter()
            .position(|event| event["event"] == "provider_transient_retry_exhausted")
            .unwrap();
        let decision_at = events
            .iter()
            .position(|event| event["event"] == "fallback_decision")
            .unwrap();
        assert!(exhausted_at < decision_at);
    }

    #[test]
    fn insufficient_remaining_time_does_not_resend_the_turn() {
        let dir = tempfile::tempdir().unwrap();
        let events_path = dir.path().join("events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events_path.clone());
        cfg.chat_timeout_secs = 4;
        let message = connection_error_text(
            "error sending request for url (http://127.0.0.1:11434/api/chat)",
        );
        let mut fake = Fake::new(vec![
            Err(anyhow::anyhow!("{message}")),
            Ok(AssistantReply::text("unused")),
        ]);
        let mut session = SessionSnapshot::new();
        let options = RunSessionOptions {
            step_wall_clock_cap: Some(Duration::from_secs(1)),
            ..Default::default()
        };
        let (result, sleeps) = capture_sleeps(|| {
            run_session_with_outcome_with_options(
                &mut fake,
                &mut session,
                "Summarize this workspace.",
                &[],
                &cfg,
                &NOOP_UI,
                options,
            )
        });

        assert_eq!(result.unwrap_err().to_string(), message);
        assert!(sleeps.is_empty());
        assert_eq!(fake.request_count(), 1);
        let events = event_values(&events_path);
        assert!(events_named(&events, "provider_transient_retry").is_empty());
        let exhausted = events_named(&events, "provider_transient_retry_exhausted");
        assert_eq!(exhausted.len(), 1);
        assert_eq!(exhausted[0]["attempts"], json!(1));
        assert_eq!(exhausted[0]["error_class"], json!("connection_failure"));
        assert_eq!(exhausted[0]["why"], json!("remaining_time"));
    }

    #[test]
    fn a_successful_turn_resets_the_retry_count() {
        let dir = tempfile::tempdir().unwrap();
        let events_path = dir.path().join("events.jsonl");
        let mut cfg = config(dir.path().to_path_buf());
        cfg.eval_events_path = Some(events_path.clone());
        let failure = "provider stream failed after partial output: OpenAI-compatible stream failed with an inline error";
        let write = AssistantReply {
            content: String::new(),
            tool_calls: vec![ToolCall::new(
                "Write",
                json!({"path":"a.txt","content":"ok"}),
            )],
            prompt_tokens: None,
            completion_tokens: None,
        };
        let mut fake = Fake::new(vec![
            Err(anyhow::anyhow!(failure)),
            Ok(write),
            Err(anyhow::anyhow!(failure)),
            Err(anyhow::anyhow!(failure)),
            Ok(AssistantReply::text("done")),
        ]);
        let mut session = SessionSnapshot::new();
        let (result, sleeps) = capture_sleeps(|| {
            run_session_with_outcome_with_ui(
                &mut fake,
                &mut session,
                "create a.txt",
                &[],
                &cfg,
                &NOOP_UI,
            )
        });

        assert_eq!(result.unwrap().final_text, "done");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "ok"
        );
        assert_eq!(
            sleeps,
            vec![
                FIRST_RETRY_BACKOFF,
                FIRST_RETRY_BACKOFF,
                SECOND_RETRY_BACKOFF
            ]
        );
        assert_eq!(fake.request_count(), 5);
        let events = event_values(&events_path);
        let retries = events_named(&events, "provider_transient_retry");
        let attempts = retries
            .iter()
            .map(|event| event["attempt"].as_u64().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(attempts, vec![1, 1, 2]);
        assert!(events_named(&events, "provider_transient_retry_exhausted").is_empty());
    }

    #[test]
    fn corpus_fixture_pins_the_two_event_shapes() {
        let fixture = include_str!(
            "../../../tests/corpus/apps/issue1418-provider-transient-retry/fixtures/events.json"
        );
        let value: Value = serde_json::from_str(fixture).unwrap();
        let events = value["events"].as_array().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["event"], json!("provider_transient_retry"));
        assert_eq!(
            events[1]["event"],
            json!("provider_transient_retry_exhausted")
        );
        assert_eq!(
            event_field_names(&events[0]),
            vec![
                "attempt",
                "attempt_limit",
                "backoff_ms",
                "error_class",
                "event",
                "reason",
                "schema_version",
            ]
        );
        assert_eq!(
            event_field_names(&events[1]),
            vec!["attempts", "error_class", "event", "schema_version", "why",]
        );
    }
}
