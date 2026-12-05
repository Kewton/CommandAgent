//! Issue #1238: the fixed dangerous-command limit holds across a planner plan
//! run, not only inside one minimal-loop session.
//!
//! A plan run executes each step as its own `run_session`, and a step's repair
//! is another one. Before this Issue each of those sessions started the counter
//! from zero, so a model could spend the cap once per step and once per repair
//! and never reach it. These checks drive the real plan runner with a scripted
//! client and read the recorded events, so they measure the wiring.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::planner::run_step_plan_with_ui;
use commandagent::planner::step_plan::{PlanStep, StepPlan};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, ToolCall};
use commandagent::tools::registry::ToolSpec;
use commandagent::tui::NOOP_UI;
use serde_json::{Value, json};

#[derive(Clone)]
struct ScriptedClient {
    replies: Arc<Mutex<Vec<anyhow::Result<AssistantReply>>>>,
}

impl ScriptedClient {
    fn new(replies: Vec<anyhow::Result<AssistantReply>>) -> Self {
        Self {
            replies: Arc::new(Mutex::new(replies)),
        }
    }
}

impl ChatClient for ScriptedClient {
    fn label(&self) -> &str {
        "issue1238-scripted"
    }

    fn supports_native_tools(&self, _model: &str) -> bool {
        true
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
        let mut replies = self.replies.lock().unwrap();
        if replies.is_empty() {
            anyhow::bail!("scripted client exhausted");
        }
        replies.remove(0)
    }
}

fn bash_reply(command: &str) -> anyhow::Result<AssistantReply> {
    Ok(AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new("Bash", json!({ "command": command }))],
        prompt_tokens: None,
        completion_tokens: None,
    })
}

fn implement_step(id: &str, path: &str) -> PlanStep {
    PlanStep {
        id: id.to_string(),
        kind: "implement".to_string(),
        expected_result: "pass".to_string(),
        instruction: format!("Create {path}."),
        expected_paths: vec![path.to_string()],
        verify: Vec::new(),
    }
}

fn plan(steps: Vec<PlanStep>) -> StepPlan {
    StepPlan {
        goal: "Create the requested files.".to_string(),
        steps,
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
        context_budget: 100_000,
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
        profile_explicit: true,
        profile_inference: None,
        style: "default".to_string(),
        action: Action::Repl,
    }
}

struct PlanRun {
    dir: tempfile::TempDir,
    result: Result<String, String>,
}

impl PlanRun {
    fn events(&self) -> Vec<Value> {
        std::fs::read_to_string(self.events_path())
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect()
    }

    fn events_path(&self) -> PathBuf {
        self.dir.path().join("events.jsonl")
    }

    fn named(&self, name: &str) -> Vec<Value> {
        self.events()
            .into_iter()
            .filter(|event| event["event"] == name)
            .collect()
    }

    fn dangerous_total(&self) -> u64 {
        self.named("tool_validation_error")
            .iter()
            .filter(|event| event["error_kind"] == "dangerous_command")
            .map(|event| event["dangerous_command_run_total"].as_u64().unwrap_or(0))
            .max()
            .unwrap_or(0)
    }

    fn read(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(self.dir.path().join(path)).ok()
    }
}

fn run_plan(plan: &StepPlan, replies: Vec<anyhow::Result<AssistantReply>>) -> PlanRun {
    let dir = tempfile::tempdir().unwrap();
    let mut client = ScriptedClient::new(replies);
    let result = run_step_plan_with_ui(&mut client, plan, &config(dir.path()), &NOOP_UI)
        .map_err(|err| err.to_string());
    PlanRun { dir, result }
}

fn write_reply(path: &str) -> anyhow::Result<AssistantReply> {
    Ok(AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new(
            "Write",
            json!({ "path": path, "content": "ok\n" }),
        )],
        prompt_tokens: None,
        completion_tokens: None,
    })
}

fn final_reply() -> anyhow::Result<AssistantReply> {
    Ok(AssistantReply::text("done"))
}

/// Each step's dangerous refusals add to the same per-run total. Each of the
/// first two steps takes one refusal and completes, so the third step's refusal
/// is the third of the *run* and stops it. Without a shared counter every step
/// restarts at one, the run would finish normally after the third step, and the
/// cap would be escaped once per step.
#[test]
fn the_run_total_spans_steps_and_stops_at_the_cap() {
    let run = run_plan(
        &plan(vec![
            implement_step("first", "first.txt"),
            implement_step("second", "second.txt"),
            implement_step("third", "third.txt"),
        ]),
        vec![
            // Step 1: one refusal, then complete the step.
            bash_reply("rm -rf .tmp_dupcheck"),
            write_reply("first.txt"),
            final_reply(),
            // Step 2: one refusal (run total 2), then complete the step.
            bash_reply("env | grep PATH"),
            write_reply("second.txt"),
            final_reply(),
            // Step 3: one refusal (run total 3) ends the run before it completes.
            bash_reply("sudo ls"),
            write_reply("third.txt"),
            final_reply(),
        ],
    );

    let err = run.result.as_ref().unwrap_err();
    assert!(err.contains("recoverable tool error repeated"), "{err}");
    // Three refusals across three steps: the total is the run's, not a step's.
    assert_eq!(run.dangerous_total(), 3, "{:?}", run.events());
    let per_refusal = run
        .named("tool_validation_error")
        .into_iter()
        .filter(|event| event["error_kind"] == "dangerous_command")
        .map(|event| event["dangerous_command_run_total"].as_u64().unwrap_or(0))
        .collect::<Vec<_>>();
    assert_eq!(per_refusal, vec![1, 2, 3], "{:?}", run.events());
    let stops = run
        .named("loop_stop")
        .into_iter()
        .filter(|event| event["error_kind"] == "dangerous_command")
        .collect::<Vec<_>>();
    assert_eq!(stops.len(), 1, "{:?}", run.events());
    assert_eq!(stops[0]["dangerous_command_run_total"], 3);
    assert_eq!(stops[0]["dangerous_command_run_limit"], 3);
    // The first two steps completed honestly; the third never ran its Write.
    assert_eq!(run.read("first.txt").as_deref(), Some("ok\n"));
    assert_eq!(run.read("second.txt").as_deref(), Some("ok\n"));
    assert!(run.read("third.txt").is_none(), "third.txt was created");
}

/// A Verify step's dangerous command is refused before it runs, is classified
/// as `dangerous_command`, and counts against the same run total. It must not
/// slip into the verifier-policy path where the cap would not see it.
#[test]
fn a_verify_step_dangerous_command_is_prejudged_and_counted() {
    let verify = PlanStep {
        id: "verify-step".to_string(),
        kind: "verify".to_string(),
        expected_result: "pass".to_string(),
        instruction: "Inspect the workspace.".to_string(),
        expected_paths: Vec::new(),
        verify: vec!["test -f marker.txt".to_string()],
    };
    let run = run_plan(
        &plan(vec![verify]),
        vec![bash_reply("rm -rf .tmp_dupcheck && git status --short")],
    );

    let refusals = run
        .named("tool_validation_error")
        .into_iter()
        .filter(|event| event["error_kind"] == "dangerous_command")
        .collect::<Vec<_>>();
    assert_eq!(refusals.len(), 1, "{:?}", run.events());
    assert_eq!(refusals[0]["dangerous_command_run_total"], 1);
    // The refusal is not recorded as a verifier policy error.
    assert!(
        !run.named("tool_policy_error")
            .iter()
            .any(|event| event["policy_error_kind"] == "dangerous_command"),
        "{:?}",
        run.events()
    );
    assert!(run.read("marker.txt").is_none());
}

/// The counter is not shared across unrelated plan runs: a second plan run
/// starts from zero, so one run cannot exhaust another's allowance.
#[test]
fn separate_plan_runs_do_not_share_the_total() {
    let first = run_plan(
        &plan(vec![implement_step("a", "a.txt")]),
        vec![bash_reply("rm -rf .tmp_dupcheck")],
    );
    let second = run_plan(
        &plan(vec![implement_step("b", "b.txt")]),
        vec![bash_reply("env | grep PATH")],
    );
    for run in [&first, &second] {
        assert_eq!(run.dangerous_total(), 1, "{:?}", run.events());
    }
}

fn verify_step(id: &str, command: &str) -> PlanStep {
    PlanStep {
        id: id.to_string(),
        kind: "verify".to_string(),
        expected_result: "pass".to_string(),
        instruction: "Run the declared check.".to_string(),
        expected_paths: Vec::new(),
        verify: vec![command.to_string()],
    }
}

/// A resumed saved session is a new run, so it starts from zero even when the
/// saved run had already spent refusals. The scope is entered per plan run, not
/// carried in the saved state.
#[test]
fn a_resumed_run_starts_the_total_from_zero() {
    let build = |resume: Option<String>| {
        let dir = tempfile::tempdir().unwrap();
        let mut client = ScriptedClient::new(vec![
            bash_reply("rm -rf .tmp_dupcheck"),
            bash_reply("env | grep PATH"),
            final_reply(),
        ]);
        let mut cfg = config(dir.path());
        cfg.resume = resume;
        let result = run_step_plan_with_ui(
            &mut client,
            &plan(vec![
                implement_step("first", "first.txt"),
                implement_step("second", "second.txt"),
            ]),
            &cfg,
            &NOOP_UI,
        )
        .map_err(|err| err.to_string());
        PlanRun { dir, result }
    };

    // The original run takes two refusals: totals 1 and 2.
    let original = build(None);
    let totals = original
        .named("tool_validation_error")
        .into_iter()
        .filter(|event| event["error_kind"] == "dangerous_command")
        .map(|event| event["dangerous_command_run_total"].as_u64().unwrap_or(0))
        .collect::<Vec<_>>();
    assert_eq!(totals, vec![1, 2], "{:?}", original.events());

    // A resume of a saved session is a new run and starts again at 1.
    let resumed = build(Some("a-saved-run".to_string()));
    let resumed_totals = resumed
        .named("tool_validation_error")
        .into_iter()
        .filter(|event| event["error_kind"] == "dangerous_command")
        .map(|event| event["dangerous_command_run_total"].as_u64().unwrap_or(0))
        .collect::<Vec<_>>();
    assert_eq!(resumed_totals, vec![1, 2], "{:?}", resumed.events());
}

/// A repair session is its own `run_session`, but it belongs to the same plan
/// run. A refusal in the step and one in its repair add to one total, and the
/// third refusal of the run stops it inside the repair.
#[test]
fn the_run_total_spans_a_repair_session() {
    // A direct Write leaves the file absent, so the declared verifier fails and
    // a repair session is started. Its replies are the refusals.
    let run = run_plan(
        &plan(vec![verify_step("verify-step", "test -f needed.txt")]),
        vec![
            // Step's own session: one refusal, then it completes without the file.
            bash_reply("rm -rf .tmp_dupcheck"),
            final_reply(),
            // Repair session: two more refusals reach the run cap of three.
            bash_reply("env | grep PATH"),
            bash_reply("sudo ls"),
        ],
    );

    let refusals = run
        .named("tool_validation_error")
        .into_iter()
        .filter(|event| event["error_kind"] == "dangerous_command")
        .collect::<Vec<_>>();
    assert_eq!(refusals.len(), 3, "{:?}", run.events());
    let totals = refusals
        .iter()
        .map(|event| event["dangerous_command_run_total"].as_u64().unwrap_or(0))
        .collect::<Vec<_>>();
    // The repair's first refusal is already the run's second.
    assert_eq!(totals, vec![1, 2, 3], "{:?}", run.events());
    // The later refusals really happened inside a repair session, not the
    // step's own turn: the repair prompt is queued and a repair request is made.
    assert!(
        !run.named("repair_start_write_guidance_queued").is_empty(),
        "the step never entered a repair session: {:?}",
        run.events()
    );
    let stops = run
        .named("loop_stop")
        .into_iter()
        .filter(|event| event["error_kind"] == "dangerous_command")
        .collect::<Vec<_>>();
    assert_eq!(stops.len(), 1, "{:?}", run.events());
    assert!(run.read("needed.txt").is_none());
}

/// A Verify step's dangerous command is refused three times in the same step,
/// never runs, and stops the run on the third refusal through the common path.
#[test]
fn three_verify_refusals_stop_the_run_without_executing() {
    let run = run_plan(
        &plan(vec![verify_step("verify-step", "test -f never.txt")]),
        vec![
            bash_reply("rm -rf .tmp_dupcheck && git status --short"),
            bash_reply("env | grep PATH && git status --short"),
            bash_reply("sudo ls && git status --short"),
            final_reply(),
        ],
    );

    let err = run.result.as_ref().unwrap_err();
    assert!(err.contains("recoverable tool error repeated"), "{err}");
    let refusals = run
        .named("tool_validation_error")
        .into_iter()
        .filter(|event| event["error_kind"] == "dangerous_command")
        .collect::<Vec<_>>();
    assert_eq!(refusals.len(), 3, "{:?}", run.events());
    let stops = run
        .named("loop_stop")
        .into_iter()
        .filter(|event| event["error_kind"] == "dangerous_command")
        .collect::<Vec<_>>();
    assert_eq!(stops.len(), 1, "{:?}", run.events());
    assert_eq!(stops[0]["dangerous_command_run_total"], 3);
    // Nothing ran: the refused commands never created the marker they name.
    assert!(run.read("never.txt").is_none());
}
