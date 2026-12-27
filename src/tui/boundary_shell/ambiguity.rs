use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::config::Config;
use crate::planner::adjudication::contract::IntentId;
use crate::planner::profile::ProfileId;
use crate::provider_call::{self, ProviderCallScope, ProviderChatRequest};
use crate::providers::ChatClient;
use crate::state::ConversationMessage;

use super::family_catalog::TaskFamilyId;
use super::route::{
    self, DeterministicResolution, DeterministicRouteResult, RouteBasis, RouteCandidate,
};

const CLASSIFIER_PROMPT_VERSION: &str = "d3c-route-v1";
const CLASSIFIER_MAX_RESPONSE_BYTES: usize = 512;
pub const PARSE_REASON_CLASSIFIER_NO_CANDIDATE: &str = "typed_unknown:classifier_no_candidate";
pub const LENGTH_RETRY_PREFIX: &str = "length_retry:";

fn retry_disabled_sessions() -> &'static Mutex<BTreeSet<String>> {
    static SESSIONS: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(BTreeSet::new()))
}

fn retry_session_key(config: &Config, model: &str) -> String {
    format!("{}:{model}", config.state_dir.display())
}

fn retry_disabled_for_session(key: &str) -> bool {
    retry_disabled_sessions()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(key)
}

fn disable_retry_for_session(key: &str) {
    retry_disabled_sessions()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(key.to_string());
}

fn retry_timeout_counts() -> &'static Mutex<HashMap<String, u8>> {
    static COUNTS: OnceLock<Mutex<HashMap<String, u8>>> = OnceLock::new();
    COUNTS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Record one timeout during a re-ask. Returns true only at the second
/// timeout in the session, which is when re-asking stops.
fn record_retry_timeout(key: &str) -> bool {
    let mut counts = retry_timeout_counts()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let count = counts.entry(key.to_string()).or_insert(0);
    *count = count.saturating_add(1);
    *count >= 2
}

fn is_timeout_error_text(error: &str) -> bool {
    crate::provider_call::is_scoped_timeout(ProviderCallScope::PlannerStep, error) || {
        let lower = error.to_ascii_lowercase();
        lower.contains("timed out") || lower.contains("timeout")
    }
}

pub fn strip_length_retry_flag(reason: &str) -> (&str, bool) {
    match reason.strip_prefix(LENGTH_RETRY_PREFIX) {
        Some(rest) => (rest, true),
        None => (reason, false),
    }
}

fn with_retry_flag(reason: String, retried: bool) -> String {
    if retried {
        format!("{LENGTH_RETRY_PREFIX}{reason}")
    } else {
        reason
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProposalStatus {
    AwaitingConfirmation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassifierProvenance {
    pub used: bool,
    pub provider: String,
    pub model: String,
    pub prompt_version: &'static str,
    pub candidate_keys: Vec<String>,
    pub raw_response_hash: Option<String>,
    pub parse_reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteProposal {
    pub selected: Option<RouteCandidate>,
    pub alternatives: Vec<RouteCandidate>,
    pub classifier: ClassifierProvenance,
    pub status: ProposalStatus,
    pub confirmation_required: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClassifierOutput {
    profile: String,
    intent: String,
    #[serde(rename = "family")]
    _family: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClassifierNoCandidateOutput {
    none: bool,
}

fn strip_whole_json_fence(content: &str) -> Option<&str> {
    let trimmed = content.trim();
    let rest = trimmed.strip_prefix("```json")?;
    let rest = rest
        .strip_prefix("\n")
        .or_else(|| rest.strip_prefix("\r\n"))?;
    let inner = rest.strip_suffix("```")?;
    if inner.contains("```") {
        return None;
    }
    Some(inner.trim())
}

pub fn propose_route(
    deterministic: DeterministicRouteResult,
    request: &str,
    provider: &str,
    model: &str,
    classifier: &mut dyn ChatClient,
    config: &Config,
    is_cancelled: &dyn Fn() -> bool,
) -> RouteProposal {
    let candidate_keys = deterministic
        .candidates
        .iter()
        .map(candidate_key)
        .collect::<Vec<_>>();
    let mut provenance = ClassifierProvenance {
        used: false,
        provider: provider.to_string(),
        model: model.to_string(),
        prompt_version: CLASSIFIER_PROMPT_VERSION,
        candidate_keys,
        raw_response_hash: None,
        parse_reason: String::new(),
    };
    let selected = match deterministic.resolution {
        DeterministicResolution::Unique => {
            provenance.parse_reason = "deterministic_unique".to_string();
            deterministic.candidates.first().cloned()
        }
        DeterministicResolution::Ambiguous => {
            provenance.used = true;
            classify_closed_candidates(
                request,
                &deterministic,
                &config.classifier_model,
                classifier,
                config,
                is_cancelled,
                &mut provenance,
            )
        }
        DeterministicResolution::Unknown => {
            provenance.parse_reason = "typed_unknown:no_deterministic_candidate".to_string();
            None
        }
        DeterministicResolution::ContradictoryExplicitBinding => {
            provenance.parse_reason = "typed_unknown:contradictory_explicit_binding".to_string();
            None
        }
    };
    RouteProposal {
        selected,
        alternatives: deterministic.candidates,
        classifier: provenance,
        status: ProposalStatus::AwaitingConfirmation,
        confirmation_required: true,
    }
}

fn classify_closed_candidates(
    request: &str,
    deterministic: &DeterministicRouteResult,
    model: &str,
    classifier: &mut dyn ChatClient,
    config: &Config,
    is_cancelled: &dyn Fn() -> bool,
    provenance: &mut ClassifierProvenance,
) -> Option<RouteCandidate> {
    let candidates = &deterministic.candidates;
    let allow_no_candidate = !route::has_profile_evidence(&deterministic.observations);
    let keys = candidates.iter().map(candidate_key).collect::<Vec<_>>();
    let no_candidate_option = if allow_no_candidate {
        "\nIf none of the registered candidates applies, return exactly {\"none\": true}."
    } else {
        ""
    };
    let prompt = format!(
        "D-3c route proposal classifier ({CLASSIFIER_PROMPT_VERSION}).\n\
         Choose exactly one registered candidate. This is a proposal and cannot dispatch work.\n\
         Return one JSON object with exactly profile, intent, family.\n\
         Request:\n{request}\n\
         Registered candidates:\n{}{}",
        keys.join("\n"),
        no_candidate_option
    );
    let messages = [
        ConversationMessage::system(
            "Choose only from the closed candidate list. Do not add prose or IDs.",
        ),
        ConversationMessage::user(prompt),
    ];
    let first = provider_call::chat_with_cancel_and_response_limit_and_overrides(
        classifier,
        config,
        ProviderChatRequest {
            scope: ProviderCallScope::PlannerStep,
            model,
            messages: &messages,
            tools: &[],
            native_tools_enabled: false,
        },
        is_cancelled,
        CLASSIFIER_MAX_RESPONSE_BYTES,
        provider_call::ProviderCallOverrides::gate_one_classifier(config),
    );
    let mut retried = false;
    let mut response = match first.result {
        Ok(response) => response.content,
        Err(error) => {
            provenance.parse_reason = format!("typed_unknown:classifier_error:{error}");
            return None;
        }
    };
    let first_empty = response.trim().is_empty();
    if first_empty && first.length_cutoff {
        let session_key = retry_session_key(config, model);
        let widened = provider_call::classifier_length_retry_num_predict(config);
        let remaining = Duration::from_secs(config.chat_timeout_secs).saturating_sub(first.elapsed);
        let remaining_secs = remaining.as_secs();
        let allowed = widened.is_some()
            && !retry_disabled_for_session(&session_key)
            && !is_cancelled()
            && remaining_secs > 0;
        if allowed {
            let cap = widened.expect("allowed requires widened cap");
            let timeout = provider_call::CLASSIFIER_LENGTH_RETRY_TIMEOUT_SECS.min(remaining_secs);
            let mut retry_config = config.clone();
            retry_config.chat_timeout_secs = timeout;
            retry_config.chat_retries = 0;
            let retry = provider_call::chat_with_cancel_and_response_limit_and_overrides(
                classifier,
                &retry_config,
                ProviderChatRequest {
                    scope: ProviderCallScope::PlannerStep,
                    model,
                    messages: &messages,
                    tools: &[],
                    native_tools_enabled: false,
                },
                is_cancelled,
                CLASSIFIER_MAX_RESPONSE_BYTES,
                provider_call::ProviderCallOverrides::gate_one_classifier_with_num_predict(
                    &retry_config,
                    cap,
                ),
            );
            let retry_timed_out = retry.timed_out
                || retry.elapsed >= Duration::from_secs(retry_config.chat_timeout_secs)
                || retry
                    .result
                    .as_ref()
                    .err()
                    .is_some_and(|error| is_timeout_error_text(&error.to_string()));
            let wallet_refused = retry
                .result
                .as_ref()
                .err()
                .is_some_and(|error| error.to_string().contains("run budget refused the send"));
            if wallet_refused {
                provenance.parse_reason = "typed_unknown:empty_length".to_string();
                return None;
            }
            retried = true;
            match retry.result {
                Ok(reply) if !reply.content.trim().is_empty() => {
                    response = reply.content;
                }
                Ok(_) => {
                    disable_retry_for_session(&session_key);
                    provenance.parse_reason =
                        with_retry_flag("typed_unknown:empty_length".to_string(), true);
                    return None;
                }
                Err(_) if retry_timed_out => {
                    if record_retry_timeout(&session_key) {
                        disable_retry_for_session(&session_key);
                    }
                    provenance.parse_reason =
                        with_retry_flag("typed_unknown:empty_length".to_string(), true);
                    return None;
                }
                Err(error) => {
                    provenance.parse_reason =
                        with_retry_flag(format!("typed_unknown:classifier_error:{error}"), true);
                    return None;
                }
            }
        } else {
            provenance.parse_reason =
                with_retry_flag("typed_unknown:empty_length".to_string(), false);
            return None;
        }
    } else if first_empty {
        provenance.parse_reason =
            with_retry_flag("typed_unknown:empty_output".to_string(), retried);
        return None;
    }
    provenance.raw_response_hash = Some(sha256(response.as_bytes()));
    let trimmed = strip_whole_json_fence(&response).unwrap_or_else(|| response.trim());
    let output = match serde_json::from_str::<ClassifierOutput>(trimmed) {
        Ok(output) => output,
        Err(error) => {
            if allow_no_candidate
                && let Ok(choice) = serde_json::from_str::<ClassifierNoCandidateOutput>(trimmed)
                && choice.none
            {
                provenance.parse_reason =
                    with_retry_flag(PARSE_REASON_CLASSIFIER_NO_CANDIDATE.to_string(), retried);
                return None;
            }
            provenance.parse_reason =
                with_retry_flag(format!("typed_unknown:invalid_output:{error}"), retried);
            return None;
        }
    };
    let parsed_intent = parse_intent(&output.intent);
    let matched = candidates.iter().find(|candidate| {
        candidate.profile == ProfileId::parse(&output.profile)
            && Some(candidate.intent) == parsed_intent
    });
    match matched {
        Some(candidate) => {
            let mut selected = candidate.clone();
            selected.family = TaskFamilyId::Unknown;
            if route::profile_evidence_profiles(&deterministic.observations).len() != 1 {
                selected.bases.push(RouteBasis {
                    rule: "model.profile",
                    observation: route::canonical_profile_name(candidate.profile.as_str()),
                });
            }
            if !route::has_intent_evidence(&deterministic.observations)
                && let Some(intent) = parsed_intent
            {
                selected.bases.push(RouteBasis {
                    rule: "model.intent",
                    observation: intent.as_str().to_string(),
                });
            }
            provenance.parse_reason =
                with_retry_flag("closed_candidate_match".to_string(), retried);
            Some(selected)
        }
        None => {
            provenance.parse_reason =
                with_retry_flag("typed_unknown:unregistered_candidate".to_string(), retried);
            None
        }
    }
}

fn candidate_key(candidate: &RouteCandidate) -> String {
    format!(
        "{} × {} × {}",
        candidate.profile,
        candidate.intent.as_str(),
        candidate.family
    )
}

fn parse_intent(value: &str) -> Option<IntentId> {
    match value.trim().to_ascii_lowercase().as_str() {
        "create" => Some(IntentId::Create),
        "fix" => Some(IntentId::Fix),
        "investigate" => Some(IntentId::Investigate),
        _ => None,
    }
}

fn sha256(bytes: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(bytes);
    format!("sha256:{:x}", digest.finalize())
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::providers::AssistantReply;
    use crate::state::ConversationMessage;
    use crate::tools::registry::ToolSpec;
    use crate::tui::boundary_shell::route::{ExplicitRouteBinding, RouteBasis};

    use super::*;

    #[derive(Clone)]
    struct StubClassifier {
        response: anyhow::Result<String, String>,
        calls: Arc<AtomicUsize>,
    }

    impl StubClassifier {
        fn responding(response: &str) -> Self {
            Self {
                response: Ok(response.to_string()),
                calls: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    impl ChatClient for StubClassifier {
        fn label(&self) -> &str {
            "stub"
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
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.response
                .clone()
                .map(AssistantReply::text)
                .map_err(anyhow::Error::msg)
        }
    }

    fn candidate(family: TaskFamilyId) -> RouteCandidate {
        RouteCandidate {
            profile: ProfileId::Ingest,
            intent: IntentId::Create,
            family,
            bases: vec![RouteBasis {
                rule: "fixture",
                observation: family.to_string(),
            }],
            contract_ref: "docs/ingest-profile-contract.md",
        }
    }

    fn result(
        resolution: DeterministicResolution,
        candidates: Vec<RouteCandidate>,
    ) -> DeterministicRouteResult {
        DeterministicRouteResult {
            resolution,
            candidates,
            observations: Vec::new(),
            inventory_omitted: 0,
            words_read: Vec::new(),
        }
    }

    fn config(root: &Path) -> Config {
        Config {
            workspace_root: root.to_path_buf(),
            state_dir: root.join("state"),
            eval_events_path: Some(root.join("events.jsonl")),
            completion_contract_path: None,
            yes: true,
            offline: false,
            context_budget: 1_000,
            model: "executor".to_string(),
            provider: crate::config::Provider::Ollama,
            tool_protocol: None,
            openai_api: crate::config::OpenAiApi::ChatCompletions,
            prompt_layout: crate::config::PromptLayout::Stable,
            plan_preset: crate::config::PlanPreset::None,
            intent_override: None,
            planner_model: "classifier".to_string(),
            planner_provider: crate::config::Provider::Ollama,
            planner_think: Some(crate::config::OllamaThink::False),
            classifier_model: "classifier".to_string(),
            classifier_provider: crate::config::Provider::Ollama,
            openai_compatible: None,
            ollama_host: "http://localhost:11434".to_string(),
            ollama_think: None,
            lm_studio_host: "http://localhost:1234".to_string(),
            num_predict: 100,
            max_iterations: 1,
            recovery_plan_auto_runs: 0,
            chat_timeout_secs: 30,
            chat_timeout_source: "override:test".to_string(),
            field_sources: crate::config::ConfigFieldSources::default(),
            chat_retries: 0,
            stream: false,
            resume: None,
            fresh_session: false,
            no_footer: false,
            narration: crate::config::NarrationMode::Normal,
            profile: "generic".to_string(),
            profile_explicit: false,
            profile_inference: None,
            style: "default".to_string(),
            action: crate::config::Action::Repl,
        }
    }

    #[test]
    fn deterministic_unique_never_calls_the_classifier_but_still_requires_gate_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut classifier = StubClassifier::responding("unused");
        let proposal = propose_route(
            result(
                DeterministicResolution::Unique,
                vec![candidate(TaskFamilyId::List)],
            ),
            "request",
            "stub",
            "stub-model",
            &mut classifier,
            &config(dir.path()),
            &|| false,
        );
        assert_eq!(classifier.calls.load(Ordering::SeqCst), 0);
        assert_eq!(proposal.selected.unwrap().family, TaskFamilyId::List);
        assert_eq!(proposal.status, ProposalStatus::AwaitingConfirmation);
        assert!(proposal.confirmation_required);
    }

    #[test]
    fn registered_ambiguous_output_selects_a_proposal_without_dispatch_authority() {
        let dir = tempfile::tempdir().unwrap();
        let mut classifier = StubClassifier::responding(
            r#"{"profile":"ingest","intent":"create","family":"table"}"#,
        );
        let proposal = propose_route(
            result(
                DeterministicResolution::Ambiguous,
                vec![
                    candidate(TaskFamilyId::List),
                    candidate(TaskFamilyId::Table),
                ],
            ),
            "request",
            "stub",
            "stub-model",
            &mut classifier,
            &config(dir.path()),
            &|| false,
        );
        assert_eq!(classifier.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            proposal.selected.as_ref().unwrap().family,
            TaskFamilyId::Unknown
        );
        assert!(proposal.confirmation_required);
        assert_eq!(proposal.status, ProposalStatus::AwaitingConfirmation);
        assert_eq!(proposal.classifier.parse_reason, "closed_candidate_match");
        let events = std::fs::read_to_string(dir.path().join("events.jsonl")).unwrap();
        assert!(events.contains("\"event\":\"provider_turn_duration\""));
        assert!(events.contains("\"caller_scope\":\"planner_step\""));
    }

    #[test]
    fn unregistered_or_unstable_output_falls_to_typed_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        // A closed {profile,intent} with an invented family is accepted with family unknown.
        let mut classifier = StubClassifier::responding(
            r#"{"profile":"ingest","intent":"create","family":"invented"}"#,
        );
        let proposal = propose_route(
            result(
                DeterministicResolution::Ambiguous,
                vec![
                    candidate(TaskFamilyId::List),
                    candidate(TaskFamilyId::Table),
                ],
            ),
            "request",
            "stub",
            "stub-model",
            &mut classifier,
            &config,
            &|| false,
        );
        let selected = proposal.selected.expect("closed profile/intent accepted");
        assert_eq!(selected.family, TaskFamilyId::Unknown);
        assert!(proposal.confirmation_required);
        for response in [
            r#"{"profile":"ingest","intent":"create","family":"list","confidence":1}"#,
            "I choose list",
        ] {
            let mut classifier = StubClassifier::responding(response);
            let proposal = propose_route(
                result(
                    DeterministicResolution::Ambiguous,
                    vec![
                        candidate(TaskFamilyId::List),
                        candidate(TaskFamilyId::Table),
                    ],
                ),
                "request",
                "stub",
                "stub-model",
                &mut classifier,
                &config,
                &|| false,
            );
            assert!(proposal.selected.is_none(), "{response}");
            assert!(
                proposal
                    .classifier
                    .parse_reason
                    .starts_with("typed_unknown:")
            );
            assert!(proposal.confirmation_required);
        }
    }

    #[test]
    fn no_candidate_is_unknown_without_giving_the_llm_an_open_vocabulary() {
        let dir = tempfile::tempdir().unwrap();
        let mut classifier = StubClassifier::responding(
            r#"{"profile":"invented","intent":"create","family":"invented"}"#,
        );
        let proposal = propose_route(
            result(DeterministicResolution::Unknown, Vec::new()),
            "request",
            "stub",
            "stub-model",
            &mut classifier,
            &config(dir.path()),
            &|| false,
        );
        assert_eq!(classifier.calls.load(Ordering::SeqCst), 0);
        assert!(proposal.selected.is_none());
        assert_eq!(
            proposal.classifier.parse_reason,
            "typed_unknown:no_deterministic_candidate"
        );
    }

    #[test]
    fn oversized_classifier_output_is_rejected_inside_the_provider_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let response = "x".repeat(CLASSIFIER_MAX_RESPONSE_BYTES + 1);
        let mut classifier = StubClassifier::responding(&response);
        let proposal = propose_route(
            result(
                DeterministicResolution::Ambiguous,
                vec![
                    candidate(TaskFamilyId::List),
                    candidate(TaskFamilyId::Table),
                ],
            ),
            "request",
            "stub",
            "stub-model",
            &mut classifier,
            &config(dir.path()),
            &|| false,
        );
        assert!(proposal.selected.is_none());
        assert!(
            proposal
                .classifier
                .parse_reason
                .contains("provider_response_limit")
        );
        let events = std::fs::read_to_string(dir.path().join("events.jsonl")).unwrap();
        assert!(events.contains("\"finish_reason\":\"error\""));
        assert!(events.contains("\"ok\":false"));
    }

    #[test]
    fn cancelled_classifier_call_falls_to_typed_unknown_without_provider_work() {
        let dir = tempfile::tempdir().unwrap();
        let mut classifier =
            StubClassifier::responding(r#"{"profile":"ingest","intent":"create","family":"list"}"#);
        let proposal = propose_route(
            result(
                DeterministicResolution::Ambiguous,
                vec![
                    candidate(TaskFamilyId::List),
                    candidate(TaskFamilyId::Table),
                ],
            ),
            "request",
            "stub",
            "stub-model",
            &mut classifier,
            &config(dir.path()),
            &|| true,
        );

        assert!(proposal.selected.is_none());
        assert_eq!(classifier.calls.load(Ordering::SeqCst), 0);
        assert!(proposal.classifier.parse_reason.contains("aborted_by_user"));
        let events = std::fs::read_to_string(dir.path().join("events.jsonl")).unwrap();
        assert!(events.contains("\"event\":\"provider_turn_aborted_by_user\""));
    }

    #[derive(Clone)]
    struct RecordingClassifier {
        response: String,
        prompts: Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl RecordingClassifier {
        fn responding(response: &str) -> Self {
            Self {
                response: response.to_string(),
                prompts: Arc::new(std::sync::Mutex::new(Vec::new())),
            }
        }

        fn last_prompt(&self) -> String {
            self.prompts
                .lock()
                .unwrap()
                .last()
                .cloned()
                .unwrap_or_default()
        }
    }

    impl ChatClient for RecordingClassifier {
        fn label(&self) -> &str {
            "recording"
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
            let prompt = messages
                .iter()
                .filter(|message| message.role == "user")
                .map(|message| message.content.clone())
                .collect::<Vec<_>>()
                .join("\n");
            self.prompts.lock().unwrap().push(prompt);
            Ok(AssistantReply::text(self.response.clone()))
        }
    }

    fn result_with_observations(
        resolution: DeterministicResolution,
        candidates: Vec<RouteCandidate>,
        observations: Vec<RouteBasis>,
    ) -> DeterministicRouteResult {
        DeterministicRouteResult {
            resolution,
            candidates,
            observations,
            inventory_omitted: 0,
            words_read: Vec::new(),
        }
    }

    fn closed_prompt() -> String {
        "D-3c route proposal classifier (d3c-route-v1).\n\
         Choose exactly one registered candidate. This is a proposal and cannot dispatch work.\n\
         Return one JSON object with exactly profile, intent, family.\n\
         Request:\nrequest\n\
         Registered candidates:\n\
         ingest × create × list\n\
         ingest × create × table"
            .to_string()
    }

    #[test]
    fn evidence_free_ambiguous_offers_the_explicit_no_candidate_option() {
        let dir = tempfile::tempdir().unwrap();
        let mut classifier = RecordingClassifier::responding(r#"{"none": true}"#);
        let proposal = propose_route(
            result(
                DeterministicResolution::Ambiguous,
                vec![
                    candidate(TaskFamilyId::List),
                    candidate(TaskFamilyId::Table),
                ],
            ),
            "request",
            "stub",
            "stub-model",
            &mut classifier,
            &config(dir.path()),
            &|| false,
        );
        assert!(proposal.selected.is_none());
        assert_eq!(
            proposal.classifier.parse_reason,
            PARSE_REASON_CLASSIFIER_NO_CANDIDATE
        );
        assert_eq!(
            classifier.last_prompt(),
            format!(
                "{}\nIf none of the registered candidates applies, return exactly {{\"none\": true}}.",
                closed_prompt()
            )
        );
    }

    #[test]
    fn intent_only_observation_is_not_profile_or_family_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let mut classifier = RecordingClassifier::responding(r#"{"none": true}"#);
        let proposal = propose_route(
            result_with_observations(
                DeterministicResolution::Ambiguous,
                vec![
                    candidate(TaskFamilyId::List),
                    candidate(TaskFamilyId::Table),
                ],
                vec![RouteBasis {
                    rule: "request.intent.create",
                    observation: "create".to_string(),
                }],
            ),
            "request",
            "stub",
            "stub-model",
            &mut classifier,
            &config(dir.path()),
            &|| false,
        );
        assert_eq!(
            proposal.classifier.parse_reason,
            PARSE_REASON_CLASSIFIER_NO_CANDIDATE
        );
        assert!(
            classifier
                .last_prompt()
                .ends_with("return exactly {\"none\": true}.")
        );
    }

    #[test]
    fn evidence_bearing_ambiguous_prompt_is_byte_identical_to_the_closed_prompt() {
        let dir = tempfile::tempdir().unwrap();
        for (rule, profile_evidence) in [
            ("explicit.profile", true),
            ("workspace.snapshots", true),
            ("request.profile.cli", true),
            ("explicit.family", false),
            ("request.family", false),
            ("material.family.list", false),
        ] {
            let mut classifier = RecordingClassifier::responding(
                r#"{"profile":"ingest","intent":"create","family":"table"}"#,
            );
            let proposal = propose_route(
                result_with_observations(
                    DeterministicResolution::Ambiguous,
                    vec![
                        candidate(TaskFamilyId::List),
                        candidate(TaskFamilyId::Table),
                    ],
                    vec![RouteBasis {
                        rule,
                        observation: "evidence".to_string(),
                    }],
                ),
                "request",
                "stub",
                "stub-model",
                &mut classifier,
                &config(dir.path()),
                &|| false,
            );
            assert_eq!(
                proposal.selected.as_ref().unwrap().family,
                TaskFamilyId::Unknown
            );
            assert_eq!(proposal.classifier.parse_reason, "closed_candidate_match");
            if profile_evidence {
                assert_eq!(classifier.last_prompt(), closed_prompt(), "{rule}");
                assert!(!classifier.last_prompt().contains("none"), "{rule}");
            } else {
                assert_eq!(
                    classifier.last_prompt(),
                    format!(
                        "{}\nIf none of the registered candidates applies, return exactly {{\"none\": true}}.",
                        closed_prompt()
                    ),
                    "{rule}"
                );
            }
        }
    }

    #[test]
    fn no_candidate_output_is_invalid_when_evidence_or_shape_is_wrong() {
        let dir = tempfile::tempdir().unwrap();
        let mut classifier = RecordingClassifier::responding(r#"{"none": true}"#);
        let proposal = propose_route(
            result_with_observations(
                DeterministicResolution::Ambiguous,
                vec![
                    candidate(TaskFamilyId::List),
                    candidate(TaskFamilyId::Table),
                ],
                vec![RouteBasis {
                    rule: "request.profile.cli",
                    observation: "cli".to_string(),
                }],
            ),
            "request",
            "stub",
            "stub-model",
            &mut classifier,
            &config(dir.path()),
            &|| false,
        );
        assert!(proposal.selected.is_none());
        assert!(
            proposal
                .classifier
                .parse_reason
                .starts_with("typed_unknown:invalid_output")
        );

        for response in [
            r#"{"none": false}"#,
            r#"{"none": true, "reason": "because"}"#,
        ] {
            let mut classifier = RecordingClassifier::responding(response);
            let proposal = propose_route(
                result(
                    DeterministicResolution::Ambiguous,
                    vec![
                        candidate(TaskFamilyId::List),
                        candidate(TaskFamilyId::Table),
                    ],
                ),
                "request",
                "stub",
                "stub-model",
                &mut classifier,
                &config(dir.path()),
                &|| false,
            );
            assert!(proposal.selected.is_none(), "{response}");
            assert!(
                proposal
                    .classifier
                    .parse_reason
                    .starts_with("typed_unknown:invalid_output"),
                "{response}: {}",
                proposal.classifier.parse_reason
            );
        }
    }

    #[test]
    fn ambiguity_adapter_has_no_execution_callback() {
        let _binding = ExplicitRouteBinding::default();
        let source = include_str!("ambiguity.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        let forbidden = [
            ["run_", "ultra_plan"],
            ["generate_", "and_run"],
            ["Action", "::"],
        ];
        for parts in forbidden {
            let needle = parts.concat();
            assert!(
                !production.contains(&needle),
                "unexpected execution authority: {needle}"
            );
        }
    }

    #[derive(Clone)]
    struct CutoffClassifier {
        content: String,
        cutoff: bool,
        calls: Arc<AtomicUsize>,
    }

    impl ChatClient for CutoffClassifier {
        fn label(&self) -> &str {
            "stub"
        }

        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }

        fn take_length_cutoff(&mut self) -> bool {
            self.cutoff
        }

        fn chat(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(AssistantReply::text(self.content.clone()))
        }
    }

    #[test]
    fn whole_json_fence_is_stripped_only_when_entire_answer_is_one_block() {
        let dir = tempfile::tempdir().unwrap();
        let fenced =
            "```json\n{\"profile\":\"ingest\",\"intent\":\"create\",\"family\":\"list\"}\n```";
        let mut classifier = StubClassifier::responding(fenced);
        let proposal = propose_route(
            result(
                DeterministicResolution::Ambiguous,
                vec![
                    candidate(TaskFamilyId::List),
                    candidate(TaskFamilyId::Table),
                ],
            ),
            "request",
            "stub",
            "stub-model",
            &mut classifier,
            &config(dir.path()),
            &|| false,
        );
        assert_eq!(
            proposal.selected.as_ref().unwrap().family,
            TaskFamilyId::Unknown
        );
        for response in [
            "text before ```json\n{\"profile\":\"ingest\",\"intent\":\"create\",\"family\":\"list\"}\n```",
            "```json\n{\"profile\":\"ingest\",\"intent\":\"create\",\"family\":\"list\"}\n``` text after",
            "```json\n{\"profile\":\"ingest\",\"intent\":\"create\",\"family\":\"list\"}\n```\n```json\n{\"profile\":\"ingest\",\"intent\":\"create\",\"family\":\"table\"}\n```",
        ] {
            let mut classifier = StubClassifier::responding(response);
            let proposal = propose_route(
                result(
                    DeterministicResolution::Ambiguous,
                    vec![
                        candidate(TaskFamilyId::List),
                        candidate(TaskFamilyId::Table),
                    ],
                ),
                "request",
                "stub",
                "stub-model",
                &mut classifier,
                &config(dir.path()),
                &|| false,
            );
            assert!(proposal.selected.is_none(), "{response}");
            assert!(
                proposal
                    .classifier
                    .parse_reason
                    .starts_with("typed_unknown:invalid_output")
            );
        }
    }

    #[test]
    fn empty_answer_without_length_cutoff_does_not_retry() {
        let dir = tempfile::tempdir().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let mut classifier = CutoffClassifier {
            content: String::new(),
            cutoff: false,
            calls: calls.clone(),
        };
        let proposal = propose_route(
            result(
                DeterministicResolution::Ambiguous,
                vec![
                    candidate(TaskFamilyId::List),
                    candidate(TaskFamilyId::Table),
                ],
            ),
            "request",
            "stub",
            "stub-model",
            &mut classifier,
            &config(dir.path()),
            &|| false,
        );
        assert!(proposal.selected.is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(proposal.classifier.parse_reason.contains("empty_output"));
    }

    #[test]
    fn empty_length_cutoff_retries_once_then_session_remembers_failure() {
        let dir = tempfile::tempdir().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let mut classifier = CutoffClassifier {
            content: String::new(),
            cutoff: true,
            calls: calls.clone(),
        };
        let config = config(dir.path());
        let proposal = propose_route(
            result(
                DeterministicResolution::Ambiguous,
                vec![
                    candidate(TaskFamilyId::List),
                    candidate(TaskFamilyId::Table),
                ],
            ),
            "request",
            "stub",
            "stub-model",
            &mut classifier,
            &config,
            &|| false,
        );
        assert!(proposal.selected.is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 2, "one retry only");
        assert!(
            proposal
                .classifier
                .parse_reason
                .starts_with(LENGTH_RETRY_PREFIX)
        );
        assert!(proposal.classifier.parse_reason.contains("empty_length"));

        // Same route model/session: no second retry.
        let before = calls.load(Ordering::SeqCst);
        let mut classifier = CutoffClassifier {
            content: String::new(),
            cutoff: true,
            calls: calls.clone(),
        };
        let proposal = propose_route(
            result(
                DeterministicResolution::Ambiguous,
                vec![
                    candidate(TaskFamilyId::List),
                    candidate(TaskFamilyId::Table),
                ],
            ),
            "request",
            "stub",
            "stub-model",
            &mut classifier,
            &config,
            &|| false,
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            before + 1,
            "retry disabled for session"
        );
        assert!(
            !proposal
                .classifier
                .parse_reason
                .starts_with(LENGTH_RETRY_PREFIX)
        );
        assert!(proposal.classifier.parse_reason.contains("empty_length"));
    }

    #[test]
    fn retry_timeout_stops_reasks_only_after_the_second_timeout_in_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let calls = Arc::new(AtomicUsize::new(0));
        let call_count = calls.clone();
        #[derive(Clone)]
        struct TimeoutRetryClassifier {
            calls: Arc<AtomicUsize>,
            current_cutoff: bool,
        }
        impl ChatClient for TimeoutRetryClassifier {
            fn label(&self) -> &str {
                "stub"
            }
            fn boxed_clone(&self) -> Box<dyn ChatClient> {
                Box::new(self.clone())
            }
            fn take_length_cutoff(&mut self) -> bool {
                std::mem::take(&mut self.current_cutoff)
            }
            fn chat(
                &mut self,
                _model: &str,
                _messages: &[ConversationMessage],
                _tools: &[ToolSpec],
                _native_tools_enabled: bool,
            ) -> anyhow::Result<AssistantReply> {
                let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
                if call % 2 == 1 {
                    self.current_cutoff = true;
                    Ok(AssistantReply::text(String::new()))
                } else {
                    anyhow::bail!(
                        "phase_step_planner_timeout: provider call exceeded configured deadline of 20s"
                    )
                }
            }
        }
        let run_request = |calls: &Arc<AtomicUsize>| {
            let mut classifier = TimeoutRetryClassifier {
                calls: calls.clone(),
                current_cutoff: false,
            };
            propose_route(
                result(
                    DeterministicResolution::Ambiguous,
                    vec![
                        candidate(TaskFamilyId::List),
                        candidate(TaskFamilyId::Table),
                    ],
                ),
                "request",
                "stub",
                "stub-model",
                &mut classifier,
                &config,
                &|| false,
            )
        };

        let first = run_request(&call_count);
        assert!(first.selected.is_none());
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "first timeout keeps retry enabled"
        );
        assert!(
            first
                .classifier
                .parse_reason
                .starts_with(LENGTH_RETRY_PREFIX)
        );
        assert!(first.classifier.parse_reason.contains("empty_length"));

        let second = run_request(&call_count);
        assert!(second.selected.is_none());
        assert_eq!(
            calls.load(Ordering::SeqCst),
            4,
            "second timeout still retries before it disables the session"
        );
        assert!(
            second
                .classifier
                .parse_reason
                .starts_with(LENGTH_RETRY_PREFIX)
        );

        let third = run_request(&call_count);
        assert!(third.selected.is_none());
        assert_eq!(
            calls.load(Ordering::SeqCst),
            5,
            "after the second timeout no re-ask is sent for the session"
        );
        assert!(
            !third
                .classifier
                .parse_reason
                .starts_with(LENGTH_RETRY_PREFIX)
        );
        assert!(third.classifier.parse_reason.contains("empty_length"));
    }

    #[test]
    fn clamped_retry_cap_does_not_retry() {
        let dir = tempfile::tempdir().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let mut classifier = CutoffClassifier {
            content: String::new(),
            cutoff: true,
            calls: calls.clone(),
        };
        let mut config = config(dir.path());
        config.num_predict = 64;
        let proposal = propose_route(
            result(
                DeterministicResolution::Ambiguous,
                vec![
                    candidate(TaskFamilyId::List),
                    candidate(TaskFamilyId::Table),
                ],
            ),
            "request",
            "stub",
            "stub-model",
            &mut classifier,
            &config,
            &|| false,
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(
            !proposal
                .classifier
                .parse_reason
                .starts_with(LENGTH_RETRY_PREFIX)
        );
        assert!(proposal.classifier.parse_reason.contains("empty_length"));
    }

    #[derive(Clone)]
    struct SequenceClassifier {
        replies: Arc<Mutex<Vec<(String, bool)>>>,
        current_cutoff: bool,
    }

    impl ChatClient for SequenceClassifier {
        fn label(&self) -> &str {
            "stub"
        }

        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(self.clone())
        }

        fn take_length_cutoff(&mut self) -> bool {
            std::mem::take(&mut self.current_cutoff)
        }

        fn chat(
            &mut self,
            _model: &str,
            _messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            let (content, cutoff) = self.replies.lock().unwrap().remove(0);
            self.current_cutoff = cutoff;
            Ok(AssistantReply::text(content))
        }
    }

    fn sequence(replies: Vec<(&str, bool)>) -> SequenceClassifier {
        SequenceClassifier {
            replies: Arc::new(Mutex::new(
                replies
                    .into_iter()
                    .map(|(content, cutoff)| (content.to_string(), cutoff))
                    .collect(),
            )),
            current_cutoff: false,
        }
    }

    #[test]
    fn successful_retry_keeps_retry_flag_and_does_not_disable_future_retries() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let replies = vec![
            ("", true),
            (
                r#"{"profile":"ingest","intent":"create","family":"list"}"#,
                false,
            ),
        ];
        let mut classifier = sequence(replies);
        let proposal = propose_route(
            result(
                DeterministicResolution::Ambiguous,
                vec![
                    candidate(TaskFamilyId::List),
                    candidate(TaskFamilyId::Table),
                ],
            ),
            "request",
            "stub",
            "stub-model",
            &mut classifier,
            &config,
            &|| false,
        );
        let selected = proposal.selected.expect("retry answer selected");
        assert_eq!(selected.family, TaskFamilyId::Unknown);
        assert!(
            proposal
                .classifier
                .parse_reason
                .starts_with(LENGTH_RETRY_PREFIX),
            "{}",
            proposal.classifier.parse_reason
        );
        assert!(
            proposal
                .classifier
                .parse_reason
                .ends_with("closed_candidate_match")
        );
    }

    #[test]
    fn cancelled_before_retry_skips_the_retry() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = cancelled.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let call_count = calls.clone();
        #[derive(Clone)]
        struct CancellingClassifier {
            calls: Arc<AtomicUsize>,
            cancelled: Arc<std::sync::atomic::AtomicBool>,
            current_cutoff: bool,
        }
        impl ChatClient for CancellingClassifier {
            fn label(&self) -> &str {
                "stub"
            }
            fn boxed_clone(&self) -> Box<dyn ChatClient> {
                Box::new(self.clone())
            }
            fn take_length_cutoff(&mut self) -> bool {
                std::mem::take(&mut self.current_cutoff)
            }
            fn chat(
                &mut self,
                _model: &str,
                _messages: &[ConversationMessage],
                _tools: &[ToolSpec],
                _native_tools_enabled: bool,
            ) -> anyhow::Result<AssistantReply> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.current_cutoff = true;
                self.cancelled.store(true, Ordering::SeqCst);
                Ok(AssistantReply::text(String::new()))
            }
        }
        let mut classifier = CancellingClassifier {
            calls: call_count,
            cancelled: flag,
            current_cutoff: false,
        };
        let proposal = propose_route(
            result(
                DeterministicResolution::Ambiguous,
                vec![
                    candidate(TaskFamilyId::List),
                    candidate(TaskFamilyId::Table),
                ],
            ),
            "request",
            "stub",
            "stub-model",
            &mut classifier,
            &config,
            &|| cancelled.load(Ordering::SeqCst),
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1, "cancel skipped the retry");
        assert!(proposal.selected.is_none());
        assert!(
            !proposal
                .classifier
                .parse_reason
                .starts_with(LENGTH_RETRY_PREFIX)
        );
        assert!(proposal.classifier.parse_reason.contains("empty_length"));
    }

    #[test]
    fn wallet_output_ceiling_clamps_the_retry_cap() {
        let wallet = crate::structured_budget::test_support::TestWallet::open(|value| {
            value["max_output_tokens"] = serde_json::json!(128);
        });
        let dir = tempfile::tempdir().unwrap();
        let mut config = config(dir.path());
        config.num_predict = 2048;
        config.field_sources.run_budget = Some(wallet.handle.clone());
        assert_eq!(
            provider_call::classifier_length_retry_num_predict(&config),
            Some(128)
        );

        let wallet = crate::structured_budget::test_support::TestWallet::open(|_| {});
        config.field_sources.run_budget = Some(wallet.handle.clone());
        assert_eq!(
            provider_call::classifier_length_retry_num_predict(&config),
            None
        );
    }
}
