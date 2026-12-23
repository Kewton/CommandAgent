//! Issue #1539: python-cli implementation plan shaping must not assign host
//! guidance to a step it removes, must keep or reject real changes/checks from
//! removed steps, and must leave the three-attempt budget and preservation
//! checks unchanged. The corpus plans reproduce the two recorded rejections.
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::planner::adjudication::contract::IntentId;
use commandagent::planner::generate_step_plan_with_ui;
use commandagent::planner::step_plan::{PlanStep, StepPlan};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::ConversationMessage;
use commandagent::tools::registry::ToolSpec;
use commandagent::tui::NOOP_UI;
use serde_json::Value;

const CORPUS: &str = "tests/corpus/apps/issue1539-shaping-owner-loss";
const ATTEMPT_2: &str = "recorded/admission-attempt-2.json";
const ATTEMPT_3: &str = "recorded/admission-attempt-3.json";
const RECORDED_ATTEMPT_2_ERROR: &str =
    "profile instruction provenance lost host guidance owner setup-pyproject before sanitization";
const RECORDED_ATTEMPT_3_ERROR: &str =
    "formation dropped original required output owner pyproject.toml";

fn corpus_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(CORPUS)
        .join(relative)
}

fn recorded(relative: &str) -> Value {
    let bytes = std::fs::read(corpus_path(relative)).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn recorded_model_proposal(relative: &str) -> StepPlan {
    serde_json::from_value(recorded(relative)["model_proposal"].clone()).unwrap()
}

fn recorded_goal() -> String {
    recorded_model_proposal(ATTEMPT_2).goal
}

fn python_cli_config(root: PathBuf) -> Config {
    let state_dir = root.join("state");
    let eval_events_path = root.join(".commandagent/runs/issue1539/events.jsonl");
    std::fs::create_dir_all(eval_events_path.parent().unwrap()).unwrap();
    Config {
        workspace_root: root,
        state_dir,
        eval_events_path: Some(eval_events_path),
        completion_contract_path: None,
        yes: true,
        offline: true,
        context_budget: 1000,
        model: "m".to_string(),
        provider: Provider::Ollama,
        tool_protocol: None,
        openai_api: OpenAiApi::ChatCompletions,
        prompt_layout: PromptLayout::Stable,
        plan_preset: PlanPreset::None,
        intent_override: Some(IntentId::Create),
        planner_model: "pm".to_string(),
        planner_provider: Provider::Gemini,
        planner_think: Some(OllamaThink::False),
        classifier_model: "pm".to_string(),
        classifier_provider: Provider::Gemini,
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
        profile: "python-cli".to_string(),
        profile_explicit: true,
        profile_inference: None,
        style: "default".to_string(),
        action: Action::Repl,
    }
}

#[derive(Clone)]
struct Replay {
    replies: Arc<Mutex<VecDeque<AssistantReply>>>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Replay {
    fn new(plans: Vec<StepPlan>) -> Self {
        Self {
            replies: Arc::new(Mutex::new(
                plans
                    .into_iter()
                    .map(|plan| AssistantReply::text(serde_json::to_string(&plan).unwrap()))
                    .collect(),
            )),
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

impl ChatClient for Replay {
    fn label(&self) -> &str {
        "issue1539-replay"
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
        messages: &[ConversationMessage],
        _tools: &[ToolSpec],
        _native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        let text = messages
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        self.requests.lock().unwrap().push(text);
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("issue1539 replay exhausted"))
    }
}

struct Run {
    cfg: Config,
    requests: Vec<String>,
    result: anyhow::Result<StepPlan>,
    _root: tempfile::TempDir,
}

fn replay_plans(plans: Vec<StepPlan>, setup: impl FnOnce(&Path)) -> Run {
    let root = tempfile::tempdir().unwrap();
    setup(root.path());
    let cfg = python_cli_config(root.path().to_path_buf());
    let goal = recorded_goal();
    let mut client = Replay::new(plans);
    let result = generate_step_plan_with_ui(&mut client, &goal, &cfg, &NOOP_UI);
    let requests = client.requests();
    Run {
        cfg,
        requests,
        result,
        _root: root,
    }
}

fn step(
    id: &str,
    kind: &str,
    instruction: &str,
    expected_paths: &[&str],
    verify: &[&str],
) -> PlanStep {
    PlanStep {
        id: id.to_string(),
        kind: kind.to_string(),
        expected_result: "pass".to_string(),
        instruction: instruction.to_string(),
        expected_paths: expected_paths
            .iter()
            .map(|path| (*path).to_string())
            .collect(),
        verify: verify
            .iter()
            .map(|command| (*command).to_string())
            .collect(),
    }
}

fn implement_proposal(instruction: &str, paths: &[&str]) -> StepPlan {
    StepPlan {
        goal: recorded_goal(),
        steps: vec![step(
            "implement-pattern-filter",
            "implement",
            instruction,
            paths,
            &[],
        )],
    }
}

fn step_owns(plan: &StepPlan, path: &str) -> bool {
    plan.steps
        .iter()
        .any(|step| step.expected_paths.iter().any(|owned| owned == path))
}

fn events(cfg: &Config) -> String {
    std::fs::read_to_string(cfg.eval_events_path.as_ref().unwrap()).unwrap_or_default()
}

#[test]
fn issue1539_fixture_pins_the_recorded_rejections() {
    use sha2::{Digest, Sha256};

    let manifest: Value =
        serde_json::from_slice(&std::fs::read(corpus_path("source-manifest.json")).unwrap())
            .unwrap();
    let digests = manifest["fixture_sha256"].as_object().unwrap();
    assert_eq!(digests.len(), 2);
    for (name, digest) in digests {
        let bytes = std::fs::read(corpus_path(name)).unwrap();
        assert_eq!(
            format!("{:x}", Sha256::digest(&bytes)),
            digest.as_str().unwrap(),
            "{name}"
        );
    }
    assert!(
        recorded(ATTEMPT_2)["reason"]
            .as_str()
            .unwrap()
            .contains(RECORDED_ATTEMPT_2_ERROR)
    );
    assert!(
        recorded(ATTEMPT_3)["reason"]
            .as_str()
            .unwrap()
            .contains(RECORDED_ATTEMPT_3_ERROR)
    );
}

#[test]
fn issue1539_recorded_rejections_no_longer_end_in_their_error() {
    for relative in [ATTEMPT_2, ATTEMPT_3] {
        let proposal = recorded_model_proposal(relative);
        let run = replay_plans(vec![proposal], |_| {});
        let plan = run
            .result
            .unwrap_or_else(|error| panic!("{relative} was not admitted: {error:#}"));
        assert_eq!(run.requests.len(), 1, "{relative}");
        assert!(
            step_owns(&plan, "pyproject.toml"),
            "{relative}: pyproject.toml owner was dropped: {plan:?}"
        );
        let log = events(&run.cfg);
        for forbidden in [RECORDED_ATTEMPT_2_ERROR, RECORDED_ATTEMPT_3_ERROR] {
            assert!(!log.contains(forbidden), "{relative}: {forbidden} in {log}");
        }
    }
}

#[test]
fn issue1539_plan_that_really_loses_a_required_output_is_still_rejected() {
    let proposal = StepPlan {
        goal: recorded_goal(),
        steps: vec![step(
            "scaffold-readme",
            "setup",
            "Write the CLI usage README.",
            &["README.md"],
            &[],
        )],
    };
    let run = replay_plans(vec![proposal.clone(), proposal.clone(), proposal], |_| {});
    let error = run
        .result
        .expect_err("a plan with no implement owner for README.md must be rejected");
    let message = format!("{error:#}");
    assert!(
        message.contains("step scaffold-readme lost required output README.md"),
        "{message}"
    );
    assert!(
        message.contains("no implement step remains to own the required output"),
        "{message}"
    );
    assert_eq!(
        run.requests.len(),
        3,
        "the three-attempt budget is unchanged"
    );
}

#[test]
fn issue1539_unmet_project_file_change_is_not_dropped_because_the_file_exists() {
    let scaffold = |root: &Path| {
        std::fs::write(
            root.join("pyproject.toml"),
            "[project]\nname = \"pattern-filter\"\nversion = \"0.1.0\"\nrequires-python = \">=3.9\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("src/app")).unwrap();
        std::fs::write(root.join("src/app/main.py"), "print('stub')\n").unwrap();
    };

    let removed_step_plan = StepPlan {
        goal: recorded_goal(),
        steps: vec![
            step(
                "implement-pattern-filter",
                "implement",
                "Implement the CLI in src/app/main.py so --pattern filters lines from stdin.",
                &["src/app/main.py", "README.md"],
                &[],
            ),
            step(
                "update-pyproject",
                "setup",
                "Update pyproject.toml to declare the console script for the CLI.",
                &["pyproject.toml"],
                &[r#"grep -q "requires-python" pyproject.toml"#],
            ),
        ],
    };
    let run = replay_plans(vec![removed_step_plan], scaffold);
    let plan = run
        .result
        .unwrap_or_else(|error| panic!("removed-step change was not kept: {error:#}"));
    assert_eq!(run.requests.len(), 1);
    let owner = plan
        .steps
        .iter()
        .find(|step| {
            step.expected_paths
                .iter()
                .any(|path| path == "pyproject.toml")
        })
        .unwrap_or_else(|| panic!("pyproject.toml change was dropped: {plan:?}"));
    assert!(
        owner
            .verify
            .iter()
            .any(|command| command.contains("pyproject.toml")),
        "{owner:?}"
    );
    assert!(
        owner.instruction.contains("Update pyproject.toml"),
        "{owner:?}"
    );

    let implement_change_plan = implement_proposal(
        "Update pyproject.toml to declare the console script, then implement the CLI in src/app/main.py so --pattern filters lines.",
        &["pyproject.toml", "src/app/main.py", "README.md"],
    );
    let run = replay_plans(vec![implement_change_plan], scaffold);
    let plan = run
        .result
        .unwrap_or_else(|error| panic!("implement project change was not admitted: {error:#}"));
    assert_eq!(run.requests.len(), 1);
    assert!(
        step_owns(&plan, "pyproject.toml"),
        "implement project change was dropped: {plan:?}"
    );
}

#[test]
fn issue1539_preservation_checks_and_three_attempt_budget_are_unchanged() {
    let attempt_one = StepPlan {
        goal: recorded_goal(),
        steps: vec![
            step(
                "implement-base",
                "implement",
                "Implement the CLI in src/app/main.py.",
                &["src/app/main.py", "README.md"],
                &[],
            ),
            step(
                "implement-base",
                "implement",
                "Implement the secondary module in custom.py.",
                &["custom.py"],
                &[],
            ),
        ],
    };
    let dropped = implement_proposal(
        "Implement the CLI in src/app/main.py.",
        &["src/app/main.py", "README.md"],
    );
    let run = replay_plans(vec![attempt_one, dropped.clone(), dropped], |_| {});
    let error = run
        .result
        .expect_err("dropping an original required output must still be rejected");
    let message = format!("{error:#}");
    assert!(
        message.contains("formation dropped original required output owner custom.py"),
        "{message}"
    );
    assert!(
        message.contains("exhausted existing 3-attempt planner budget"),
        "{message}"
    );
    assert_eq!(
        run.requests.len(),
        3,
        "the three-attempt budget is unchanged"
    );
}

#[test]
fn issue1539_lint_retry_prompt_carries_implementation_phase_rules() {
    let rejected = StepPlan {
        goal: recorded_goal(),
        steps: vec![step(
            "scaffold-readme",
            "setup",
            "Write the CLI usage README.",
            &["README.md"],
            &[],
        )],
    };
    let valid = implement_proposal(
        "Implement the CLI in src/app/main.py so --pattern filters lines from stdin.",
        &["src/app/main.py", "README.md"],
    );
    let run = replay_plans(vec![rejected, valid], |_| {});
    run.result
        .unwrap_or_else(|error| panic!("lint retry did not recover: {error:#}"));
    assert_eq!(run.requests.len(), 2);
    for index in [0usize, 1usize] {
        let request = &run.requests[index];
        assert!(
            request.contains("The profile owns setup and verification for this phase plan."),
            "request {index}: {request}"
        );
        assert!(
            request.contains("Return implement steps only."),
            "request {index}: {request}"
        );
    }
    let retry = &run.requests[1];
    assert!(
        retry.contains("failed deterministic lint on attempt 1/3"),
        "{retry}"
    );
    assert!(
        retry.contains("step scaffold-readme lost required output README.md"),
        "{retry}"
    );
}
