//! Issue #1539: python-cli implementation plan shaping must not assign host
//! guidance to a step it removes, must keep Setup changes and outputs, must
//! leave Verify checks with cli-validation and final acceptance, and must keep
//! the three-attempt budget and preservation checks unchanged. The corpus
//! plans are the recorded model proposals from attempts 2 and 3.
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::planner::adjudication::contract::IntentId;
use commandagent::planner::generate_step_plan_with_ui;
use commandagent::planner::run_ultra_plan_with_ui;
use commandagent::planner::step_plan::{PlanStep, StepPlan};
use commandagent::planner::ultra_plan::{UltraPhase, UltraPlan};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, ToolCall};
use commandagent::tools::registry::ToolSpec;
use commandagent::tui::NOOP_UI;
use serde_json::{Value, json};

const CORPUS: &str = "tests/corpus/apps/issue1539-shaping-owner-loss";
const ATTEMPT_2: &str = "recorded/admission-attempt-2.json";
const ATTEMPT_3: &str = "recorded/admission-attempt-3.json";
const RECORDED_ATTEMPT_2_ERROR: &str =
    "profile instruction provenance lost host guidance owner setup-pyproject before sanitization";
const RECORDED_ATTEMPT_3_ERROR: &str =
    "formation dropped original required output owner pyproject.toml";
const FLOW_GOAL: &str = "Build a line filter CLI that reads stdin";

const BASIC_MAIN: &str = r#"#!/usr/bin/env python3
import argparse
import sys


def main(argv=None):
    parser = argparse.ArgumentParser(description="Filter input lines")
    parser.add_argument("--pattern", default="")
    args = parser.parse_args(argv)
    lines = sys.stdin.read().splitlines()
    if args.pattern:
        lines = [line for line in lines if args.pattern in line]
    print("filtered:" + "|".join(lines))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
"#;

const FILTERS_MODULE: &str = r#"def keep(pattern, lines):
    return [line for line in lines if pattern in line]
"#;

const FILTER_MAIN: &str = r#"#!/usr/bin/env python3
import argparse
import sys

from filters import keep


def main(argv=None):
    parser = argparse.ArgumentParser(description="Filter input lines")
    parser.add_argument("--pattern", default="")
    args = parser.parse_args(argv)
    lines = keep(args.pattern, sys.stdin.read().splitlines())
    print("filtered:" + "|".join(lines))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
"#;

const USAGE_README: &str =
    "# Line filter\n\n```console\n$ python3 src/app/main.py --pattern ell\nfiltered:\n```\n";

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
    if !eval_events_path.exists() {
        std::fs::write(&eval_events_path, "{\"event\":\"run_start\"}\n").unwrap();
    }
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

fn greet_scaffold(root: &Path) {
    std::fs::write(
        root.join("pyproject.toml"),
        "[project]\nname = \"greet\"\nversion = \"0.1.0\"\nrequires-python = \">=3.9\"\n\n[project.scripts]\ngreet = \"greet.main:main\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("src/greet")).unwrap();
    std::fs::write(root.join("src/greet/main.py"), "print('stub')\n").unwrap();
}

fn flow_scaffold(root: &Path) {
    std::fs::write(
        root.join("pyproject.toml"),
        "[project]\nname = \"app\"\nversion = \"0.1.0\"\nrequires-python = \">=3.9\"\n\n[project.scripts]\napp = \"app.main:main\"\n",
    )
    .unwrap();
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

#[derive(Clone)]
struct Writer {
    files: Arc<HashMap<String, Vec<(String, String)>>>,
}

impl Writer {
    fn new(entries: &[(&str, &[(&str, &str)])]) -> Self {
        let files = entries
            .iter()
            .map(|(step_id, writes)| {
                (
                    (*step_id).to_string(),
                    writes
                        .iter()
                        .map(|(path, content)| ((*path).to_string(), (*content).to_string()))
                        .collect(),
                )
            })
            .collect();
        Self {
            files: Arc::new(files),
        }
    }
}

impl ChatClient for Writer {
    fn label(&self) -> &str {
        "issue1539-writer"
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
        let last = messages.last();
        if last.is_some_and(|message| message.role == "tool") {
            return Ok(AssistantReply::text("done"));
        }
        let step_id = last
            .and_then(|message| message.content.split_once("Current step id:\n"))
            .map(|(_, rest)| rest.lines().next().unwrap_or_default().trim().to_string())
            .unwrap_or_default();
        let writes = self.files.get(&step_id).cloned().unwrap_or_default();
        let tool_calls = if writes.is_empty() {
            vec![ToolCall::new("Read", json!({"path": "README.md"}))]
        } else {
            writes
                .into_iter()
                .map(|(path, content)| {
                    ToolCall::new("Write", json!({"path": path, "content": content}))
                })
                .collect()
        };
        Ok(AssistantReply {
            content: String::new(),
            tool_calls,
            prompt_tokens: None,
            completion_tokens: None,
        })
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

struct FlowRun {
    requests: Vec<String>,
    result: anyhow::Result<String>,
    _root: tempfile::TempDir,
}

fn run_flow(plan: StepPlan, writer: Writer) -> FlowRun {
    let root = tempfile::tempdir().unwrap();
    flow_scaffold(root.path());
    let cfg = python_cli_config(root.path().to_path_buf());
    let ultra_plan = UltraPlan {
        goal: FLOW_GOAL.to_string(),
        profile: "python-cli".to_string(),
        style: "default".to_string(),
        intent: "create".to_string(),
        phases: vec![
            UltraPhase {
                id: "cli-implementation".to_string(),
                prompt: "Implement the line filter CLI.".to_string(),
            },
            UltraPhase {
                id: "cli-validation".to_string(),
                prompt: "Run the deterministic Python syntax validation.".to_string(),
            },
        ],
    };
    let mut planner = Replay::new(vec![plan]);
    let mut execution = writer;
    let result = run_ultra_plan_with_ui(&mut planner, &mut execution, &ultra_plan, &cfg, &NOOP_UI);
    FlowRun {
        requests: planner.requests(),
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

fn flow_plan(steps: Vec<PlanStep>) -> StepPlan {
    StepPlan {
        goal: FLOW_GOAL.to_string(),
        steps,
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

fn event_values(cfg: &Config) -> Vec<Value> {
    events(cfg)
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

#[test]
fn issue1539_fixture_pins_the_real_recorded_rejections() {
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
        recorded(ATTEMPT_2)["recorded_error"]
            .as_str()
            .unwrap()
            .contains(RECORDED_ATTEMPT_2_ERROR)
    );
    assert!(
        recorded(ATTEMPT_3)["recorded_error"]
            .as_str()
            .unwrap()
            .contains(RECORDED_ATTEMPT_3_ERROR)
    );
    let second = recorded_model_proposal(ATTEMPT_2);
    let third = recorded_model_proposal(ATTEMPT_3);
    assert_eq!(second.steps.len(), 6);
    assert_eq!(third.steps.len(), 7);
    assert!(
        second
            .steps
            .iter()
            .any(|step| step.id == "setup-pyproject" && step.kind == "setup")
    );
    let third_setup = third
        .steps
        .iter()
        .find(|step| step.id == "setup-pyproject")
        .expect("real attempt 3 setup step");
    assert_eq!(third_setup.expected_paths, ["pyproject.toml"]);
    assert_eq!(third_setup.instruction.chars().count(), 1882);
    assert!(
        second.steps.iter().filter(|s| s.kind == "verify").count() == 3
            && third.steps.iter().filter(|s| s.kind == "verify").count() == 3
    );
}

#[test]
fn issue1539_real_recorded_proposals_pass_within_three_attempts() {
    for relative in [ATTEMPT_2, ATTEMPT_3] {
        let proposal = recorded_model_proposal(relative);
        let run = replay_plans(
            vec![proposal.clone(), proposal.clone(), proposal],
            greet_scaffold,
        );
        let plan = run
            .result
            .unwrap_or_else(|error| panic!("{relative} was not admitted: {error:#}"));
        assert!(
            (1..=3).contains(&run.requests.len()),
            "{relative}: requests={}",
            run.requests.len()
        );
        assert_eq!(
            run.requests.len(),
            1,
            "{relative}: admitted on first attempt"
        );
        assert!(plan.steps.iter().all(|step| step.kind == "implement"));
        assert!(
            step_owns(&plan, "pyproject.toml"),
            "{relative}: pyproject.toml owner was dropped: {plan:?}"
        );
        assert!(
            plan.steps
                .iter()
                .all(|step| !step.id.starts_with("verify-") && step.id != "inspect-workspace"),
            "{relative}: non-implement step remained: {plan:?}"
        );
        if relative == ATTEMPT_2 {
            assert!(
                plan.steps[0].instruction.contains(
                    "Update pyproject.toml so it is a stdlib-only src-layout project that owns the greet package"
                ),
                "{plan:?}"
            );
        } else {
            let converted = &plan.steps[0];
            assert_eq!(converted.id, "setup-pyproject", "{plan:?}");
            assert_eq!(converted.kind, "implement", "{plan:?}");
            assert_eq!(
                converted.instruction.chars().count(),
                1882,
                "the long setup instruction must not be cut"
            );
            assert!(
                converted
                    .instruction
                    .contains("This step owns the active profile contract"),
                "{converted:?}"
            );
            assert_eq!(converted.expected_paths, ["pyproject.toml"]);
        }
        let log = events(&run.cfg);
        for forbidden in [RECORDED_ATTEMPT_2_ERROR, RECORDED_ATTEMPT_3_ERROR] {
            assert!(!log.contains(forbidden), "{relative}: {forbidden} in {log}");
        }
        let canonicalized = event_values(&run.cfg)
            .into_iter()
            .find(|event| event["event"] == "python_cli_implementation_plan_canonicalized")
            .expect("canonicalization event");
        let removed = canonicalized["removed_checks"]
            .as_array()
            .expect("removed_checks array");
        assert_eq!(removed.len(), 3, "{canonicalized}");
        for command in [
            "python3 -m compileall -q src",
            "python3 src/greet/main.py --help",
            "python3 src/greet/main.py --pattern ell hello world",
        ] {
            let record = removed
                .iter()
                .find(|record| record["command"] == command)
                .unwrap_or_else(|| panic!("{command} not recorded: {canonicalized}"));
            assert!(record["step_id"].as_str().is_some_and(|id| !id.is_empty()));
            assert!(
                record["reason"]
                    .as_str()
                    .is_some_and(|reason| reason.contains("cli-validation"))
            );
        }
    }
}

#[test]
fn issue1539_plan_that_really_loses_a_required_output_is_still_rejected() {
    let proposal = StepPlan {
        goal: recorded_goal(),
        steps: vec![step(
            "verify-only",
            "verify",
            "Run the listed deterministic verification commands without changing files.",
            &[],
            &["python3 -m compileall -q src"],
        )],
    };
    let run = replay_plans(
        vec![proposal.clone(), proposal.clone(), proposal],
        greet_scaffold,
    );
    let error = run
        .result
        .expect_err("a plan with no implement owner must be rejected");
    let message = format!("{error:#}");
    assert!(
        message.contains("lost required output src/greet/main.py"),
        "{message}"
    );
    assert!(
        message.contains("no implement step remains to own the required implementation output"),
        "{message}"
    );
    assert_eq!(
        run.requests.len(),
        3,
        "the three-attempt budget is unchanged"
    );
}

#[test]
fn issue1539_setup_and_implement_project_changes_keep_ownership_without_text_matching() {
    let setup_change = |instruction: &str| {
        let proposal = StepPlan {
            goal: recorded_goal(),
            steps: vec![
                step(
                    "implement-pattern-cli",
                    "implement",
                    "Implement the CLI in src/greet/main.py.",
                    &["src/greet/main.py"],
                    &[],
                ),
                step(
                    "update-pyproject",
                    "setup",
                    instruction,
                    &["pyproject.toml"],
                    &[],
                ),
            ],
        };
        let run = replay_plans(vec![proposal], greet_scaffold);
        let plan = run
            .result
            .unwrap_or_else(|error| panic!("setup change was not kept: {error:#}"));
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
            owner.instruction.contains(instruction),
            "setup change text was dropped: {owner:?}"
        );
    };
    setup_change("Add the click dependency and the console script entry to the project metadata.");
    setup_change("プロジェクト設定に click の依存と起動コマンドを追加する。");

    let implement_change = implement_proposal(
        "Add the click dependency and the console script entry to the project metadata.",
        &["pyproject.toml", "src/greet/main.py", "README.md"],
    );
    let run = replay_plans(vec![implement_change], greet_scaffold);
    let plan = run
        .result
        .unwrap_or_else(|error| panic!("implement project change was not admitted: {error:#}"));
    assert_eq!(run.requests.len(), 1);
    assert!(
        step_owns(&plan, "pyproject.toml"),
        "implement project ownership disappeared: {plan:?}"
    );
    assert!(
        plan.steps.iter().any(|step| step
            .instruction
            .contains("Add the click dependency and the console script entry")),
        "{plan:?}"
    );
}

#[test]
fn issue1539_setup_without_path_or_check_is_rejected_not_dropped_silently() {
    let proposal = StepPlan {
        goal: recorded_goal(),
        steps: vec![step(
            "setup-deps",
            "setup",
            "Add the click dependency to pyproject.toml.",
            &[],
            &[],
        )],
    };
    let run = replay_plans(
        vec![proposal.clone(), proposal.clone(), proposal],
        greet_scaffold,
    );
    let error = run
        .result
        .expect_err("a setup step with no owned path or check must not be dropped silently");
    let message = format!("{error:#}");
    assert!(
        message.contains("step setup-deps lost required output"),
        "{message}"
    );
    assert!(
        message.contains("setup step has no owned output path or check"),
        "{message}"
    );
    assert_eq!(run.requests.len(), 3);
}

#[test]
fn issue1539_preservation_checks_and_three_attempt_budget_are_unchanged() {
    let attempt_one = StepPlan {
        goal: recorded_goal(),
        steps: vec![
            step(
                "implement-base",
                "implement",
                "Implement the CLI in src/greet/main.py.",
                &["src/greet/main.py", "README.md"],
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
        "Implement the CLI in src/greet/main.py.",
        &["src/greet/main.py", "README.md"],
    );
    let run = replay_plans(vec![attempt_one, dropped.clone(), dropped], greet_scaffold);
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
            "setup-deps",
            "setup",
            "Add the click dependency to pyproject.toml.",
            &[],
            &[],
        )],
    };
    let valid = implement_proposal(
        "Implement the CLI in src/greet/main.py so --pattern filters lines from stdin.",
        &["src/greet/main.py", "README.md"],
    );
    let run = replay_plans(vec![rejected, valid], greet_scaffold);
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
        retry.contains("step setup-deps lost required output"),
        "{retry}"
    );
}

#[test]
fn issue1539_seven_implementation_phase_flows_complete() {
    let write_main = [("src/app/main.py", BASIC_MAIN), ("README.md", USAGE_README)];
    let flows: Vec<(&str, StepPlan, Writer)> = vec![
        (
            "implement only",
            flow_plan(vec![step(
                "implement-main",
                "implement",
                "Implement the CLI in src/app/main.py.",
                &["src/app/main.py"],
                &[],
            )]),
            Writer::new(&[("implement-main", &write_main)]),
        ),
        (
            "main.py, then filters.py, then Verify main.py --help",
            flow_plan(vec![
                step(
                    "implement-main",
                    "implement",
                    "Implement the CLI entrypoint in src/app/main.py.",
                    &["src/app/main.py"],
                    &[],
                ),
                step(
                    "implement-filters",
                    "implement",
                    "Implement the filters helper in src/app/filters.py.",
                    &["src/app/filters.py"],
                    &[],
                ),
                step(
                    "verify-help",
                    "verify",
                    "Run the listed deterministic verification commands without changing files.",
                    &[],
                    &["python3 src/app/main.py --help"],
                ),
            ]),
            Writer::new(&[
                ("implement-main", &[("src/app/main.py", FILTER_MAIN)]),
                (
                    "implement-filters",
                    &[
                        ("src/app/filters.py", FILTERS_MODULE),
                        ("README.md", USAGE_README),
                    ],
                ),
            ]),
        ),
        (
            "main.py, then README, then Verify that reads both",
            flow_plan(vec![
                step(
                    "implement-main",
                    "implement",
                    "Implement the CLI in src/app/main.py.",
                    &["src/app/main.py"],
                    &[],
                ),
                step(
                    "implement-readme",
                    "implement",
                    "Write the README usage document.",
                    &["README.md"],
                    &[],
                ),
                step(
                    "verify-readme",
                    "verify",
                    "Run the listed deterministic verification commands without changing files.",
                    &[],
                    &[r#"grep -q "filtered" README.md src/app/main.py"#],
                ),
            ]),
            Writer::new(&[
                ("implement-main", &[("src/app/main.py", BASIC_MAIN)]),
                ("implement-readme", &[("README.md", USAGE_README)]),
            ]),
        ),
        (
            "Verify main.py --pattern ell hello world while the program reads stdin",
            flow_plan(vec![
                step(
                    "implement-main",
                    "implement",
                    "Implement the CLI in src/app/main.py reading stdin.",
                    &["src/app/main.py"],
                    &[],
                ),
                step(
                    "verify-pattern",
                    "verify",
                    "Run the listed deterministic verification commands without changing files.",
                    &[],
                    &["python3 src/app/main.py --pattern ell hello world"],
                ),
            ]),
            Writer::new(&[("implement-main", &write_main)]),
        ),
        (
            "Verify python3 -m app.main --help",
            flow_plan(vec![
                step(
                    "implement-main",
                    "implement",
                    "Implement the CLI in src/app/main.py.",
                    &["src/app/main.py"],
                    &[],
                ),
                step(
                    "verify-module-help",
                    "verify",
                    "Run the listed deterministic verification commands without changing files.",
                    &[],
                    &["python3 -m app.main --help"],
                ),
            ]),
            Writer::new(&[("implement-main", &write_main)]),
        ),
        (
            "Verify printf pipe into python3",
            flow_plan(vec![
                step(
                    "implement-main",
                    "implement",
                    "Implement the CLI in src/app/main.py.",
                    &["src/app/main.py"],
                    &[],
                ),
                step(
                    "verify-pipe",
                    "verify",
                    "Run the listed deterministic verification commands without changing files.",
                    &[],
                    &[r#"printf 'a\nb\n' | python3 src/app/main.py --pattern a"#],
                ),
            ]),
            Writer::new(&[("implement-main", &write_main)]),
        ),
        (
            "Verify with expected_result fail",
            flow_plan(vec![
                step(
                    "implement-main",
                    "implement",
                    "Implement the CLI in src/app/main.py.",
                    &["src/app/main.py"],
                    &[],
                ),
                PlanStep {
                    id: "verify-unknown-option".to_string(),
                    kind: "verify".to_string(),
                    expected_result: "fail".to_string(),
                    instruction: "Verify unknown options are rejected.".to_string(),
                    expected_paths: Vec::new(),
                    verify: vec!["python3 src/app/main.py --unknown-option".to_string()],
                },
            ]),
            Writer::new(&[("implement-main", &write_main)]),
        ),
    ];

    for (name, plan, writer) in flows {
        let run = run_flow(plan, writer);
        let result = run
            .result
            .unwrap_or_else(|error| panic!("{name} did not complete: {error:#}"));
        assert!(result.contains("complete"), "{name}: {result}");
        assert_eq!(run.requests.len(), 1, "{name}");
    }
}
