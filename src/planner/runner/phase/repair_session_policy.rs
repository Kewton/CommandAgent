//! Experimental opt-in choice of the repair session for the first repair turn
//! (Issue #1121).
//!
//! `COMMANDAGENT_REPAIR_SESSION_POLICY` selects whether the first step verify
//! repair and the first final acceptance repair reuse the bloated appended
//! session or start in a fresh compact one. Unset, empty, or `default` keeps
//! the current behavior identical. `compact_first` starts the first repair in
//! `SessionSnapshot::new()`. `compact_over_messages:<N>` does so only when the
//! current session already holds at least `N` messages. Only the first repair
//! turn is affected; later retries, limits, and fallbacks are unchanged.
//!
//! The value is read from the process environment at the run entry points and
//! again at the selection points. Any other value, invalid UTF-8, an empty
//! threshold, or a threshold that overflows fails configuration resolution
//! with one fixed message that never echoes the input.

use std::ffi::{OsStr, OsString};

use anyhow::{Result, bail};

#[cfg(not(test))]
const REPAIR_SESSION_POLICY_ENV: &str = "COMMANDAGENT_REPAIR_SESSION_POLICY";

const INVALID_POLICY_MESSAGE: &str = "invalid COMMANDAGENT_REPAIR_SESSION_POLICY: expected unset, empty, `default`, `compact_first`, or `compact_over_messages:<N>`";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RepairSessionPolicy {
    Default,
    CompactFirst,
    CompactOverMessages(usize),
}

/// Resolves the configured policy, failing honestly on an invalid value.
pub(crate) fn resolve_from_env() -> Result<RepairSessionPolicy> {
    parse(read_env().as_deref())
}

/// Parses one raw value. The error text never contains the value.
pub(crate) fn parse(value: Option<&OsStr>) -> Result<RepairSessionPolicy> {
    let Some(value) = value else {
        return Ok(RepairSessionPolicy::Default);
    };
    let Some(text) = value.to_str() else {
        bail!(INVALID_POLICY_MESSAGE);
    };
    match text {
        "" | "default" => Ok(RepairSessionPolicy::Default),
        "compact_first" => Ok(RepairSessionPolicy::CompactFirst),
        _ => match text.strip_prefix("compact_over_messages:") {
            Some(raw_threshold) => parse_threshold(raw_threshold),
            None => bail!(INVALID_POLICY_MESSAGE),
        },
    }
}

fn parse_threshold(raw_threshold: &str) -> Result<RepairSessionPolicy> {
    if raw_threshold.is_empty() || !raw_threshold.bytes().all(|byte| byte.is_ascii_digit()) {
        bail!(INVALID_POLICY_MESSAGE);
    }
    let threshold = raw_threshold
        .parse::<usize>()
        .map_err(|_| anyhow::anyhow!(INVALID_POLICY_MESSAGE))?;
    Ok(RepairSessionPolicy::CompactOverMessages(threshold))
}

impl RepairSessionPolicy {
    /// Whether the selection should start the repair in a compact fresh session.
    /// Only the first repair turn consults the policy.
    fn prefers_compact(self, first_repair: bool, session_message_count: usize) -> bool {
        match self {
            Self::Default => false,
            Self::CompactFirst => first_repair,
            Self::CompactOverMessages(threshold) => {
                first_repair && session_message_count >= threshold
            }
        }
    }
}

/// Whether the step verify repair at `attempt` starts in a compact session.
pub(crate) fn select_step_repair_session_compact(
    compile_repair_compact: bool,
    attempt: usize,
    session_message_count: usize,
) -> bool {
    compile_repair_compact || prefers_compact_from_env(attempt == 1, session_message_count)
}

/// The final acceptance repair session for `attempt`. The existing evidence
/// mode wins; otherwise the opt-in policy may make the first repair compact.
pub(crate) fn final_mode(
    existing_mode: &'static str,
    attempt: usize,
    session_message_count: usize,
) -> &'static str {
    if existing_mode == "compact" || prefers_compact_from_env(attempt == 1, session_message_count) {
        "compact"
    } else {
        "appended"
    }
}

fn prefers_compact_from_env(first_repair: bool, session_message_count: usize) -> bool {
    resolve_from_env()
        .is_ok_and(|policy| policy.prefers_compact(first_repair, session_message_count))
}

#[cfg(not(test))]
fn read_env() -> Option<OsString> {
    std::env::var_os(REPAIR_SESSION_POLICY_ENV)
}

#[cfg(test)]
thread_local! {
    /// Unit tests set the value per thread so a parallel test never sees it.
    static TEST_ENV: std::cell::RefCell<Option<OsString>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn read_env() -> Option<OsString> {
    TEST_ENV.with(|value| value.borrow().clone())
}

#[cfg(test)]
pub(crate) fn set_thread_policy_env(value: Option<&str>) {
    TEST_ENV.with(|cell| *cell.borrow_mut() = value.map(OsString::from));
}

/// Runs one step plan with `compact_first` and asserts the first repair turn
/// selected the compact session without taking the compile-only prompt path.
#[cfg(test)]
pub(crate) fn assert_first_step_repair_compact(
    client: &mut dyn crate::providers::ChatClient,
    plan: &crate::planner::step_plan::StepPlan,
    config: &crate::config::Config,
) {
    set_thread_policy_env(Some("compact_first"));
    let result = crate::planner::runner::run_step_plan(client, plan, config);
    set_thread_policy_env(None);
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|err| err.to_string())
    );
    let path = config
        .eval_events_path
        .as_deref()
        .expect("eval events path");
    let events = std::fs::read_to_string(path).expect("eval events readable");
    assert!(
        events.contains("\"repair_session_mode\":\"compact\""),
        "{events}"
    );
    assert!(
        events.contains("\"compile_reanchored_retry\":false"),
        "{events}"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(value: Option<&str>) -> RepairSessionPolicy {
        parse(value.map(OsStr::new)).unwrap()
    }

    #[test]
    fn unset_empty_and_default_keep_the_existing_behavior() {
        assert_eq!(parse(None).unwrap(), RepairSessionPolicy::Default);
        assert_eq!(policy(Some("")), RepairSessionPolicy::Default);
        assert_eq!(policy(Some("default")), RepairSessionPolicy::Default);
    }

    #[test]
    fn explicit_policies_parse_to_their_typed_form() {
        assert_eq!(
            policy(Some("compact_first")),
            RepairSessionPolicy::CompactFirst
        );
        assert_eq!(
            policy(Some("compact_over_messages:5")),
            RepairSessionPolicy::CompactOverMessages(5)
        );
    }

    #[test]
    fn compact_first_only_prefers_compact_on_the_first_repair() {
        let policy = RepairSessionPolicy::CompactFirst;
        assert!(policy.prefers_compact(true, 0));
        assert!(!policy.prefers_compact(false, 100));
    }

    #[test]
    fn compact_over_messages_switches_exactly_at_the_threshold() {
        let policy = RepairSessionPolicy::CompactOverMessages(5);
        assert!(!policy.prefers_compact(true, 4));
        assert!(policy.prefers_compact(true, 5));
        assert!(policy.prefers_compact(true, 6));
        assert!(!policy.prefers_compact(false, 6));
    }

    #[test]
    fn invalid_values_are_rejected_with_a_fixed_message_that_hides_the_input() {
        for value in [
            "compact",
            "compact_over_messages:",
            "compact_over_messages:abc",
            "compact_over_messages:-1",
            "compact_over_messages:1.5",
            "compact_over_messages: 5",
            " compact_first",
            "compact_over_messages:99999999999999999999999999999",
        ] {
            let error = parse(Some(OsStr::new(value))).unwrap_err().to_string();
            assert_eq!(error, INVALID_POLICY_MESSAGE, "{value}");
        }
    }

    #[test]
    #[cfg(unix)]
    fn invalid_utf8_is_rejected_without_echoing_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let error = parse(Some(OsStr::from_bytes(b"\xff\xfe"))).unwrap_err();
        assert_eq!(error.to_string(), INVALID_POLICY_MESSAGE);
    }

    #[test]
    fn resolve_from_env_reads_the_thread_value_exactly() {
        set_thread_policy_env(None);
        assert_eq!(resolve_from_env().unwrap(), RepairSessionPolicy::Default);
        set_thread_policy_env(Some("compact_first"));
        assert_eq!(
            resolve_from_env().unwrap(),
            RepairSessionPolicy::CompactFirst
        );
        set_thread_policy_env(Some("bogus"));
        assert_eq!(
            resolve_from_env().unwrap_err().to_string(),
            INVALID_POLICY_MESSAGE
        );
        set_thread_policy_env(None);
    }

    #[test]
    fn step_repair_selection_keeps_the_compile_fallback_and_applies_policy_first() {
        set_thread_policy_env(None);
        assert!(select_step_repair_session_compact(true, 2, 0));
        assert!(!select_step_repair_session_compact(false, 2, 100));
        set_thread_policy_env(Some("compact_first"));
        assert!(select_step_repair_session_compact(false, 1, 0));
        assert!(!select_step_repair_session_compact(false, 2, 0));
        set_thread_policy_env(None);
    }

    #[test]
    fn final_acceptance_selection_keeps_evidence_compact_and_applies_policy_first() {
        set_thread_policy_env(None);
        assert_eq!(final_mode("compact", 2, 0), "compact");
        assert_eq!(final_mode("appended", 2, 100), "appended");
        set_thread_policy_env(Some("compact_over_messages:3"));
        assert_eq!(final_mode("appended", 1, 2), "appended");
        assert_eq!(final_mode("appended", 1, 3), "compact");
        set_thread_policy_env(None);
    }

    use crate::config::{
        Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
        PromptLayout, Provider,
    };
    use crate::planner::runner::run_ultra_plan;
    use crate::planner::step_plan::{PlanStep, StepPlan};
    use crate::planner::ultra_plan::{UltraPhase, UltraPlan};
    use crate::providers::{AssistantReply, ChatClient};
    use crate::state::{ConversationMessage, ToolCall};
    use crate::tools::registry::ToolSpec;
    use std::collections::VecDeque;
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    fn test_config(root: &Path) -> Config {
        Config {
            workspace_root: root.to_path_buf(),
            state_dir: root.join("state"),
            eval_events_path: Some(root.join("events.jsonl")),
            completion_contract_path: None,
            yes: true,
            offline: false,
            context_budget: 1000,
            model: "m".to_string(),
            provider: Provider::Ollama,
            tool_protocol: None,
            openai_api: OpenAiApi::ChatCompletions,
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
            max_iterations: 4,
            recovery_plan_auto_runs: 0,
            chat_timeout_secs: 1,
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

    #[derive(Clone)]
    struct Scene {
        replies: Arc<Mutex<VecDeque<AssistantReply>>>,
        requests: Arc<Mutex<Vec<Vec<ConversationMessage>>>>,
    }

    impl Scene {
        fn new(replies: Vec<AssistantReply>) -> Self {
            Self {
                replies: Arc::new(Mutex::new(replies.into())),
                requests: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn requests(&self) -> Vec<Vec<ConversationMessage>> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl ChatClient for Scene {
        fn label(&self) -> &str {
            "scene"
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
            self.replies
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| anyhow::anyhow!("scene client exhausted"))
        }
    }

    fn write_reply(path: &str, content: &str) -> AssistantReply {
        AssistantReply {
            content: String::new(),
            tool_calls: vec![ToolCall::new(
                "Write",
                serde_json::json!({"path": path, "content": content}),
            )],
            prompt_tokens: None,
            completion_tokens: None,
        }
    }

    fn first_event(events: &str, name: &str) -> serde_json::Value {
        events
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|event| event["event"] == name)
            .unwrap_or_else(|| panic!("missing event {name}: {events}"))
    }

    struct SceneReport {
        request_bodies: Vec<String>,
        repair_kept_tool_history: bool,
        repair_kept_phase_prompt: bool,
        start_mode: String,
        complete_mode: String,
    }

    fn run_final_acceptance_scene(policy: Option<&str>) -> SceneReport {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().display().to_string();
        let contract = dir.path().join("completion-contract.json");
        std::fs::write(
            &contract,
            serde_json::json!({
                "required_paths": ["artifact.txt"],
                "verify_commands": [],
                "profile": "generic",
                "goal": "Build the artifact",
                "required_capabilities": [],
                "required_evidence": []
            })
            .to_string(),
        )
        .unwrap();
        let mut config = test_config(dir.path());
        config.completion_contract_path = Some(contract);
        let plan = UltraPlan {
            goal: "Build the artifact".to_string(),
            profile: "generic".to_string(),
            style: "default".to_string(),
            intent: "create".to_string(),
            phases: vec![
                UltraPhase {
                    id: "build".to_string(),
                    prompt: "Write the seed file".to_string(),
                },
                UltraPhase {
                    id: "confirm".to_string(),
                    prompt: "Confirm the seed".to_string(),
                },
            ],
        };
        let seed_plan = StepPlan {
            goal: plan.goal.clone(),
            steps: vec![PlanStep {
                id: "write-seed".to_string(),
                kind: "setup".to_string(),
                expected_result: "seed exists".to_string(),
                instruction: "Write seed.txt".to_string(),
                expected_paths: vec!["seed.txt".to_string()],
                verify: Vec::new(),
            }],
        };
        let confirm_plan = StepPlan {
            goal: plan.goal.clone(),
            steps: vec![PlanStep {
                id: "confirm-seed".to_string(),
                kind: "report".to_string(),
                expected_result: "seed confirmed".to_string(),
                instruction: "Confirm seed.txt".to_string(),
                expected_paths: Vec::new(),
                verify: Vec::new(),
            }],
        };
        let mut planner = Scene::new(vec![
            AssistantReply::text(serde_json::to_string(&seed_plan).unwrap()),
            AssistantReply::text(serde_json::to_string(&confirm_plan).unwrap()),
        ]);
        let mut execution = Scene::new(vec![
            write_reply("seed.txt", "seed\n"),
            write_reply("artifact.txt", "artifact\n"),
        ]);
        set_thread_policy_env(policy);
        let _result = run_ultra_plan(&mut planner, &mut execution, &plan, &config);
        let requests = execution.requests();
        set_thread_policy_env(None);
        let events = std::fs::read_to_string(config.eval_events_path.as_ref().unwrap()).unwrap();
        let start = first_event(&events, "final_acceptance_repair_start");
        let complete = first_event(&events, "final_acceptance_repair_complete");
        let repair = requests
            .iter()
            .find(|messages| {
                messages.iter().any(|message| {
                    message
                        .content
                        .contains("Repair the final acceptance failure for the current ultra run")
                })
            })
            .unwrap_or_else(|| panic!("missing final repair request: {requests:?}"));
        SceneReport {
            request_bodies: requests
                .iter()
                .map(|messages| {
                    messages
                        .iter()
                        .map(|message| message.content.as_str())
                        .collect::<Vec<_>>()
                        .join("\n---\n")
                        .replace(&root, "<ROOT>")
                })
                .collect(),
            repair_kept_tool_history: repair.iter().any(|message| message.role == "tool"),
            repair_kept_phase_prompt: repair.iter().any(|message| {
                message
                    .content
                    .contains("Execute exactly one StepPlan step")
            }),
            start_mode: start["repair_session_mode"]
                .as_str()
                .unwrap_or("")
                .to_string(),
            complete_mode: complete["repair_session_mode"]
                .as_str()
                .unwrap_or("")
                .to_string(),
        }
    }

    #[test]
    fn final_acceptance_first_repair_starts_in_a_compact_fresh_session() {
        let compact = run_final_acceptance_scene(Some("compact_first"));
        assert_eq!(compact.start_mode, "compact");
        assert_eq!(compact.complete_mode, "compact");
        assert!(
            !compact.repair_kept_tool_history,
            "{:?}",
            compact.request_bodies
        );
        assert!(
            !compact.repair_kept_phase_prompt,
            "{:?}",
            compact.request_bodies
        );
    }

    #[test]
    fn final_acceptance_default_bodies_and_events_ignore_a_non_firing_policy() {
        let unset = run_final_acceptance_scene(None);
        let explicit = run_final_acceptance_scene(Some("compact_over_messages:1000000"));
        assert_eq!(unset.request_bodies, explicit.request_bodies);
        assert_eq!(unset.start_mode, explicit.start_mode);
        assert_eq!(unset.complete_mode, explicit.complete_mode);
        assert_eq!(
            unset.repair_kept_tool_history,
            explicit.repair_kept_tool_history
        );
        assert_eq!(unset.start_mode, "appended");
        assert!(unset.repair_kept_tool_history);
    }
}
