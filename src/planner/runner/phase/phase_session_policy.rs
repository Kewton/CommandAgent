//! Experimental opt-in execution-session policy at UltraPlan phase boundaries
//! (Issue #1122).
//!
//! `COMMANDAGENT_PHASE_SESSION_POLICY` selects whether every UltraPlan phase
//! reuses the run's single execution session or starts from a fresh
//! `SessionSnapshot::new()`. Unset, empty, or `shared` keeps the current
//! single-session behavior identical. `fresh_per_phase` resets the execution
//! session at the start of phase 2 and later, while `UltraRunContext` and
//! `StepPromptContext` still carry the structured handoff. Steps inside one
//! phase and the intermediate profile repair keep sharing that phase's session.
//!
//! The value is read at the run entry points and again at each phase start.
//! Any other value or invalid UTF-8 fails configuration resolution with one
//! fixed message that never echoes the input.

use std::ffi::{OsStr, OsString};

use anyhow::{Result, bail};

#[cfg(not(test))]
const PHASE_SESSION_POLICY_ENV: &str = "COMMANDAGENT_PHASE_SESSION_POLICY";

const INVALID_POLICY_MESSAGE: &str = "invalid COMMANDAGENT_PHASE_SESSION_POLICY: expected unset, empty, `shared`, or `fresh_per_phase`";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PhaseSessionPolicy {
    Shared,
    FreshPerPhase,
}

/// Resolves the configured policy, failing honestly on an invalid value.
pub(crate) fn resolve_from_env() -> Result<PhaseSessionPolicy> {
    parse(read_env().as_deref())
}

/// Parses one raw value. The error text never contains the value.
pub(crate) fn parse(value: Option<&OsStr>) -> Result<PhaseSessionPolicy> {
    let Some(value) = value else {
        return Ok(PhaseSessionPolicy::Shared);
    };
    let Some(text) = value.to_str() else {
        bail!(INVALID_POLICY_MESSAGE);
    };
    match text {
        "" | "shared" => Ok(PhaseSessionPolicy::Shared),
        "fresh_per_phase" => Ok(PhaseSessionPolicy::FreshPerPhase),
        _ => bail!(INVALID_POLICY_MESSAGE),
    }
}

/// Whether the phase at `index` starts from a fresh execution session, read
/// from the process environment. The first phase always keeps the run's
/// initial session.
pub(crate) fn resets_at_phase_start(index: usize) -> Result<bool> {
    Ok(index > 0 && resolve_from_env()? == PhaseSessionPolicy::FreshPerPhase)
}

#[cfg(not(test))]
fn read_env() -> Option<OsString> {
    std::env::var_os(PHASE_SESSION_POLICY_ENV)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(value: Option<&str>) -> PhaseSessionPolicy {
        parse(value.map(OsStr::new)).unwrap()
    }

    #[test]
    fn unset_empty_and_shared_keep_the_current_single_session() {
        assert_eq!(parse(None).unwrap(), PhaseSessionPolicy::Shared);
        assert_eq!(policy(Some("")), PhaseSessionPolicy::Shared);
        assert_eq!(policy(Some("shared")), PhaseSessionPolicy::Shared);
    }

    #[test]
    fn fresh_per_phase_parses_to_its_typed_form() {
        assert_eq!(
            policy(Some("fresh_per_phase")),
            PhaseSessionPolicy::FreshPerPhase
        );
    }

    #[test]
    fn only_later_phases_reset_the_execution_session() {
        set_thread_policy_env(None);
        assert!(!resets_at_phase_start(0).unwrap());
        assert!(!resets_at_phase_start(1).unwrap());
        set_thread_policy_env(Some("shared"));
        assert!(!resets_at_phase_start(1).unwrap());
        set_thread_policy_env(Some("fresh_per_phase"));
        assert!(!resets_at_phase_start(0).unwrap());
        assert!(resets_at_phase_start(1).unwrap());
        assert!(resets_at_phase_start(2).unwrap());
        set_thread_policy_env(Some("bogus"));
        assert_eq!(
            resets_at_phase_start(1).unwrap_err().to_string(),
            INVALID_POLICY_MESSAGE
        );
        set_thread_policy_env(None);
    }

    #[test]
    fn invalid_values_are_rejected_with_a_fixed_message_that_hides_the_input() {
        for value in [
            "fresh",
            "FRESH_PER_PHASE",
            "fresh_per_phase ",
            " shared",
            "per_phase",
            "shared,fresh_per_phase",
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
        assert_eq!(resolve_from_env().unwrap(), PhaseSessionPolicy::Shared);
        set_thread_policy_env(Some("fresh_per_phase"));
        assert_eq!(
            resolve_from_env().unwrap(),
            PhaseSessionPolicy::FreshPerPhase
        );
        set_thread_policy_env(Some("bogus"));
        assert_eq!(
            resolve_from_env().unwrap_err().to_string(),
            INVALID_POLICY_MESSAGE
        );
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
    struct SceneClient {
        replies: Arc<Mutex<VecDeque<AssistantReply>>>,
        requests: Arc<Mutex<Vec<Vec<ConversationMessage>>>>,
    }

    impl SceneClient {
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

    impl ChatClient for SceneClient {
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

    fn step_plan_json(goal: &str, paths: &[&str]) -> String {
        let steps = paths
            .iter()
            .map(|path| PlanStep {
                id: format!("write-{}", path.replace('.', "-")),
                kind: "implement".to_string(),
                expected_result: "pass".to_string(),
                instruction: format!("Create {path}."),
                expected_paths: vec![(*path).to_string()],
                verify: Vec::new(),
            })
            .collect();
        serde_json::to_string(&StepPlan {
            goal: goal.to_string(),
            steps,
        })
        .unwrap()
    }

    fn request_text(messages: &[ConversationMessage]) -> String {
        messages
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>()
            .join("\n---\n")
    }

    fn has_tool_message(messages: &[ConversationMessage]) -> bool {
        messages.iter().any(|message| message.role == "tool")
    }

    struct SceneReport {
        result: Result<String>,
        phase_two_attached: serde_json::Value,
        planner_bodies: Vec<String>,
        execution_bodies: Vec<Vec<ConversationMessage>>,
    }

    /// One two-phase, three-step scene: phase one writes two artifacts, phase
    /// two writes the third. Phase two's step plan request and first execution
    /// request show what the handoff and the execution session carry.
    fn run_two_phase_scene(policy: Option<&str>) -> SceneReport {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        let plan = UltraPlan {
            goal: "Build two artifacts across two phases".to_string(),
            profile: "generic".to_string(),
            style: "default".to_string(),
            intent: "create".to_string(),
            phases: vec![
                UltraPhase {
                    id: "phase-one".to_string(),
                    prompt: "Write the phase one artifacts".to_string(),
                },
                UltraPhase {
                    id: "phase-two".to_string(),
                    prompt: "Write the phase two artifact".to_string(),
                },
            ],
        };
        let phase_one_plan =
            step_plan_json("Write the phase one artifacts", &["one.txt", "two.txt"]);
        let phase_two_plan = step_plan_json("Write the phase two artifact", &["three.txt"]);
        let mut planner = SceneClient::new(vec![
            AssistantReply::text(phase_one_plan),
            AssistantReply::text(phase_two_plan),
        ]);
        let mut execution = SceneClient::new(vec![
            write_reply("one.txt", "one\n"),
            write_reply("two.txt", "two\n"),
            write_reply("three.txt", "three\n"),
        ]);
        set_thread_policy_env(policy);
        let result = run_ultra_plan(&mut planner, &mut execution, &plan, &config);
        set_thread_policy_env(None);
        let events = std::fs::read_to_string(config.eval_events_path.as_ref().unwrap()).unwrap();
        let phase_two_attached = events
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|event| {
                event["event"] == "ultra_phase_context_attached" && event["phase_index"] == 2
            })
            .unwrap_or_else(|| panic!("missing phase two attached event: {events}"));
        SceneReport {
            result,
            phase_two_attached,
            planner_bodies: planner
                .requests()
                .iter()
                .map(|messages| request_text(messages))
                .collect(),
            execution_bodies: execution.requests(),
        }
    }

    #[test]
    fn fresh_per_phase_starts_phase_two_with_an_empty_session() {
        let fresh = run_two_phase_scene(Some("fresh_per_phase"));
        assert!(
            fresh.result.is_ok(),
            "{:?}",
            fresh.result.err().map(|err| err.to_string())
        );
        assert_eq!(fresh.phase_two_attached["session_message_count"], 0);
        assert_eq!(
            fresh.phase_two_attached["shared_execution_session"],
            serde_json::json!(true)
        );
        assert!(
            !has_tool_message(&fresh.execution_bodies[2]),
            "phase two must not replay phase one's raw tool transcript"
        );
        assert!(
            fresh.execution_bodies[3..]
                .iter()
                .all(|messages| has_tool_message(messages)),
            "phase two's later turns keep their own tool history"
        );
        let phase_two_plan = &fresh.planner_bodies[1];
        assert!(
            phase_two_plan.contains("Prior ultra context:"),
            "{phase_two_plan}"
        );
        assert!(
            phase_two_plan.contains("Completed phases:"),
            "{phase_two_plan}"
        );
        assert!(phase_two_plan.contains("one.txt"), "{phase_two_plan}");
    }

    #[test]
    fn shared_keeps_prior_phase_tool_history_in_the_execution_session() {
        let shared = run_two_phase_scene(None);
        assert!(
            shared.result.is_ok(),
            "{:?}",
            shared.result.err().map(|err| err.to_string())
        );
        let count = shared.phase_two_attached["session_message_count"]
            .as_u64()
            .unwrap();
        assert!(count > 0, "{count}");
        assert!(
            has_tool_message(&shared.execution_bodies[2]),
            "the shared session replays phase one's tool transcript in phase two"
        );
        let phase_two_plan = &shared.planner_bodies[1];
        assert!(phase_two_plan.contains("Prior ultra context:"));
        assert!(phase_two_plan.contains("one.txt"));
    }

    #[test]
    fn default_spellings_keep_identical_bodies_and_events() {
        let unset = run_two_phase_scene(None);
        let empty = run_two_phase_scene(Some(""));
        let shared = run_two_phase_scene(Some("shared"));
        for other in [&empty, &shared] {
            assert_eq!(
                normalised_bodies(&unset),
                normalised_bodies(other),
                "default spellings must not change the outbound requests"
            );
        }
        assert_eq!(
            unset.phase_two_attached, empty.phase_two_attached,
            "empty must match unset"
        );
        assert_eq!(
            unset.phase_two_attached, shared.phase_two_attached,
            "shared must match unset"
        );
    }

    /// Bodies with the per-run temp root elided, so two runs at equal scope can
    /// be compared without their incidental workspace path.
    fn normalised_bodies(report: &SceneReport) -> Vec<String> {
        let mut bodies = request_bodies(report);
        for body in &mut bodies {
            *body = elide_workspace_root(body);
        }
        bodies
    }

    fn elide_workspace_root(body: &str) -> String {
        let mut elided = String::new();
        let mut rest = body;
        while let Some(start) = rest.find("/var/folders/").or_else(|| rest.find("/tmp/")) {
            elided.push_str(&rest[..start]);
            let tail = &rest[start..];
            let end = tail
                .find(|ch: char| ch.is_whitespace() || ch == '`' || ch == '"')
                .unwrap_or(tail.len());
            elided.push_str("<ROOT>");
            rest = &tail[end..];
        }
        elided.push_str(rest);
        elided
    }

    fn request_bodies(report: &SceneReport) -> Vec<String> {
        let mut bodies = report.planner_bodies.clone();
        bodies.extend(
            report
                .execution_bodies
                .iter()
                .map(|messages| request_text(messages)),
        );
        bodies
    }

    #[test]
    fn invalid_policy_fails_before_the_first_model_call() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        let plan = UltraPlan {
            goal: "Build two artifacts across two phases".to_string(),
            profile: "generic".to_string(),
            style: "default".to_string(),
            intent: "create".to_string(),
            phases: vec![UltraPhase {
                id: "phase-one".to_string(),
                prompt: "Write the phase one artifacts".to_string(),
            }],
        };
        let mut planner = SceneClient::new(Vec::new());
        let mut execution = SceneClient::new(Vec::new());
        set_thread_policy_env(Some("fresh_per_phases"));
        let result = run_ultra_plan(&mut planner, &mut execution, &plan, &config);
        set_thread_policy_env(None);
        let error = result.err().map(|err| err.to_string()).unwrap_or_default();
        assert_eq!(error, INVALID_POLICY_MESSAGE);
        assert!(planner.requests().is_empty());
        assert!(execution.requests().is_empty());
    }
}
