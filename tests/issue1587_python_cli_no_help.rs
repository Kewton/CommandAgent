//! Issue #1587: a working python-cli program whose `--help` is unusable is
//! reported partial (not checked) only when two probe-created sample file runs
//! exit 0 with non-empty differing stdout; every other outcome stays failed,
//! and partial never becomes full on a real Run.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::planner::profile::DomainProfile;
use commandagent::planner::profiles::python_cli::PythonCliProfile;
use commandagent::planner::run_ultra_plan_with_ui;
use commandagent::planner::ultra_plan::{UltraPhase, UltraPlan};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, ToolCall};
use commandagent::tools::registry::ToolSpec;
use serde_json::{Value, json};

const CORPUS: &str = "tests/corpus/apps/issue1587-python-cli-no-help";
const GOAL: &str = "Create a CLI that counts lines, words and characters of a file";

fn fixture(relative: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(CORPUS)
        .join(relative);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()))
}

fn stage_fixture(root: &Path, relative: &str) {
    let entrypoint = root.join("src/app/main.py");
    std::fs::create_dir_all(entrypoint.parent().unwrap()).unwrap();
    std::fs::write(entrypoint, fixture(relative)).unwrap();
}

fn run_probe(root: &Path) -> commandagent::planner::profile::ProfileBehaviorProbeReport {
    PythonCliProfile
        .behavior_probe(root, GOAL, &[], false)
        .unwrap()
}

fn evidence(
    root: &Path,
    report: &commandagent::planner::profile::ProfileBehaviorProbeReport,
) -> Value {
    let path = report.evidence_path.as_deref().unwrap();
    serde_json::from_str(&std::fs::read_to_string(root.join(path)).unwrap()).unwrap()
}

#[test]
fn issue1587_corpus_fixtures_cover_partial_and_failed_directions() {
    let cases = [
        ("fixtures/working_no_help_cli.py", "partial"),
        ("fixtures/working_with_help_cli.py", "pass"),
        ("fixtures/broken_ignores_input_cli.py", "failed"),
        ("fixtures/broken_traceback_cli.py", "failed"),
        ("fixtures/broken_with_help_cli.py", "failed"),
    ];
    for (relative, expected) in cases {
        let dir = tempfile::tempdir().unwrap();
        stage_fixture(dir.path(), relative);
        let report = run_probe(dir.path());
        assert_eq!(report.status, expected, "{relative}: {report:?}");
        if expected == "partial" {
            let value = evidence(dir.path(), &report);
            assert_eq!(value["status"], "partial", "{relative}");
            assert_eq!(
                value["details"]["not_checked_reason"],
                "required_arguments_missing"
            );
            assert_eq!(value["details"]["third_exit_code"], 2);
            let sample = value["details"]["first_fixture_file"].as_str().unwrap();
            assert_eq!(
                sample,
                value["details"]["second_fixture_file"].as_str().unwrap()
            );
            assert!(std::fs::symlink_metadata(dir.path().join(sample)).is_err());
        }
    }
}

const PYPROJECT: &str = r#"[project]
name = "app"
version = "0.1.0"

[project.scripts]
app = "app.main:main"
"#;

fn config(root: PathBuf, events: PathBuf) -> Config {
    Config {
        workspace_root: root.clone(),
        state_dir: root.join("state"),
        eval_events_path: Some(events),
        completion_contract_path: None,
        yes: true,
        offline: false,
        context_budget: 2000,
        model: "m".to_string(),
        provider: Provider::Ollama,
        tool_protocol: None,
        openai_api: OpenAiApi::ChatCompletions,
        prompt_layout: PromptLayout::Stable,
        plan_preset: PlanPreset::None,
        intent_override: None,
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
        max_iterations: 6,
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
struct ScriptedClient {
    replies: Arc<Mutex<VecDeque<AssistantReply>>>,
    fallback: AssistantReply,
}

impl ScriptedClient {
    fn new(replies: Vec<AssistantReply>, fallback: AssistantReply) -> Self {
        Self {
            replies: Arc::new(Mutex::new(replies.into())),
            fallback,
        }
    }
}

impl ChatClient for ScriptedClient {
    fn label(&self) -> &str {
        "issue1587-scripted"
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
        Ok(replies.pop_front().unwrap_or_else(|| self.fallback.clone()))
    }
}

fn tool_reply(calls: Vec<ToolCall>) -> AssistantReply {
    AssistantReply {
        content: String::new(),
        tool_calls: calls,
        prompt_tokens: None,
        completion_tokens: None,
    }
}

fn write_call(path: &str, content: &str) -> ToolCall {
    ToolCall::new("Write", json!({"path": path, "content": content}))
}

fn run_issue1587_real_run(
    main_cli: &str,
    readme: &str,
) -> (
    tempfile::TempDir,
    anyhow::Result<String>,
    Vec<Value>,
    PathBuf,
) {
    let dir = tempfile::tempdir().unwrap();
    let events_path = dir.path().join(".commandagent/runs/issue1587/events.jsonl");
    std::fs::create_dir_all(events_path.parent().unwrap()).unwrap();
    std::fs::write(&events_path, "{\"event\":\"run_start\"}\n").unwrap();
    let cfg = config(dir.path().to_path_buf(), events_path.clone());
    let scaffold_plan = r#"{"goal":"Scaffold Python CLI","steps":[{"id":"scaffold","kind":"setup","expected_result":"pass","instruction":"Create pyproject.toml and src/app/main.py for a Python CLI","expected_paths":["pyproject.toml","src/app/main.py"],"verify":[]}]}"#;
    let deps_plan = r#"{"goal":"Prepare Python CLI dependencies","steps":[{"id":"deps","kind":"verify","expected_result":"pass","instruction":"Verify syntax","expected_paths":["pyproject.toml","src/app/main.py"],"verify":["python3 -m compileall -q src"]}]}"#;
    let implement_plan = r#"{"goal":"Implement Python CLI behavior","steps":[{"id":"implement","kind":"implement","expected_result":"pass","instruction":"Implement the CLI","expected_paths":["src/app/main.py"],"verify":["python3 -m compileall -q src"]}]}"#;
    let mut planner = ScriptedClient::new(
        vec![
            AssistantReply::text(scaffold_plan),
            AssistantReply::text(deps_plan),
            AssistantReply::text(implement_plan),
        ],
        AssistantReply::text("unused"),
    );
    let mut execution = ScriptedClient::new(
        vec![
            tool_reply(vec![
                write_call("pyproject.toml", PYPROJECT),
                write_call("src/app/main.py", main_cli),
                write_call("README.md", readme),
                write_call("data/sample.txt", "hello world\n"),
            ]),
            AssistantReply::text("dependency verification complete"),
            tool_reply(vec![write_call("src/app/main.py", main_cli)]),
        ],
        tool_reply(vec![write_call("src/app/main.py", main_cli)]),
    );
    let plan = UltraPlan {
        goal: GOAL.to_string(),
        profile: "python-cli".to_string(),
        style: "default".to_string(),
        intent: "create".to_string(),
        phases: vec![
            UltraPhase {
                id: "scaffold".to_string(),
                prompt: "Scaffold the Python CLI".to_string(),
            },
            UltraPhase {
                id: "deps".to_string(),
                prompt: "Prepare dependencies".to_string(),
            },
            UltraPhase {
                id: "implement".to_string(),
                prompt: "Implement CLI behavior".to_string(),
            },
        ],
    };

    let result = run_ultra_plan_with_ui(
        &mut planner,
        &mut execution,
        &plan,
        &cfg,
        &commandagent::tui::NOOP_UI,
    );
    let events = std::fs::read_to_string(&events_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect::<Vec<_>>();
    (dir, result, events, events_path)
}

#[test]
fn issue1587_real_run_partial_probe_never_becomes_full() {
    let main_cli = fixture("fixtures/working_no_help_cli.py");
    let readme =
        "# app\n\n## Usage\n\n```console\n$ python3 src/app/main.py data/sample.txt\n1 2 12\n```\n";
    let (_dir, result, events, events_path) = run_issue1587_real_run(&main_cli, readme);
    assert!(result.is_err(), "{result:?}\n{events:#?}");
    let acceptance = events
        .iter()
        .rev()
        .find(|event| event["event"] == "ultra_final_acceptance")
        .unwrap_or_else(|| panic!("missing ultra_final_acceptance: {events:#?}"));
    assert_eq!(acceptance["profile_behavior_probe_status"], "failed");
    assert_ne!(acceptance["assurance_level"], "full", "{acceptance}");
    assert_eq!(
        acceptance["final_acceptance_status"], "incomplete",
        "{acceptance}"
    );
    assert_eq!(acceptance["release_gate_status"], "failed", "{acceptance}");
    assert_eq!(
        acceptance["runtime_acceptance_status"], "failed",
        "{acceptance}"
    );

    let snapshot = commandagent::eval_events::latest_completion_snapshot(Some(&events_path));
    let projection = commandagent::eval_events::project_completion(true, &snapshot);
    assert_eq!(projection.profile_behavior_probe_status, "failed");
    assert_ne!(projection.assurance_level, "full");
    assert_eq!(projection.final_acceptance, "incomplete");
    assert_eq!(projection.release_gate, "failed");
}

#[test]
fn issue1587_real_run_simpler_probe_partial_never_becomes_full() {
    let main_cli = r#"#!/usr/bin/env python3
import argparse
import sys


def main() -> int:
    parser = argparse.ArgumentParser(prog="app")
    parser.add_argument("--mode", required=True, choices=["only"])
    args = parser.parse_args()
    data = sys.stdin.read().strip() or "empty"
    print(f"app({args.mode}): {data}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
"#;
    let readme = "# app\n\n## Usage\n\n```console\n$ printf 'hello\\n' | python3 src/app/main.py --mode only\napp(only): hello\n```\n";
    let (_dir, result, events, events_path) = run_issue1587_real_run(main_cli, readme);
    assert!(result.is_ok(), "{result:?}\n{events:#?}");
    let acceptance = events
        .iter()
        .rev()
        .find(|event| event["event"] == "ultra_final_acceptance")
        .unwrap_or_else(|| panic!("missing ultra_final_acceptance: {events:#?}"));
    assert_eq!(acceptance["profile_behavior_probe_status"], "partial");
    assert_ne!(acceptance["assurance_level"], "full", "{acceptance}");
    let assurance = events
        .iter()
        .find(|event| event["event"] == "profile_behavior_probe")
        .unwrap_or_else(|| panic!("missing profile_behavior_probe: {events:#?}"));
    assert_eq!(assurance["status"], "partial");
    let workspace = events_path
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let canonical: Value = serde_json::from_slice(
        &std::fs::read(workspace.join(".commandagent/evidence/cli-assurance.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(canonical["assurance"], "full");
    assert!(
        canonical["evidence"]["checks"]
            .as_object()
            .unwrap()
            .values()
            .all(|status| status == "pass"),
        "{canonical}"
    );
    let simpler: Value = serde_json::from_slice(
        &std::fs::read(workspace.join(".commandagent/evidence/python-cli-behavior.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(simpler["status"], "partial");
    assert_eq!(simpler["details"]["not_checked_reason"], "single_choice");
    let snapshot = commandagent::eval_events::latest_completion_snapshot(Some(&events_path));
    let projection = commandagent::eval_events::project_completion(true, &snapshot);
    assert_eq!(projection.profile_behavior_probe_status, "partial");
    assert_ne!(projection.assurance_level, "full");
}
