use std::path::Path;

use clap::Parser;
use commandagent::cli::Cli;
use commandagent::config::Config;
use commandagent::planner::profile::DomainProfile;
use commandagent::planner::profiles::python_cli::PythonCliProfile;
use commandagent::planner::profiles::python_cli::runtime;
use commandagent::planner::runner::run_step_plan;
use commandagent::planner::step_plan::{PlanStep, StepPlan};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::ConversationMessage;
use commandagent::tools::registry::ToolSpec;
use serde_json::Value;

#[derive(Clone)]
struct NoChatClient;

impl ChatClient for NoChatClient {
    fn label(&self) -> &str {
        "no-chat"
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
        anyhow::bail!("verify-only plan should not call a provider")
    }
}

fn config(root: &Path, events: &Path) -> Config {
    let mut config = Config::from_cli(Cli::parse_from([
        "commandagent",
        "--cwd",
        root.to_str().unwrap(),
        "--profile",
        "python-cli",
    ]))
    .unwrap();
    config.eval_events_path = Some(events.to_path_buf());
    if !events.exists() {
        if let Some(parent) = events.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(events, "{\"event\":\"run_start\"}\n").unwrap();
    }
    config
}

fn verify_plan(paths: &[&str]) -> StepPlan {
    StepPlan {
        goal: "Create a deterministic command line tool".to_string(),
        steps: vec![PlanStep {
            id: "verify-cli".to_string(),
            kind: "verify".to_string(),
            expected_result: "pass".to_string(),
            instruction: "Verify the completed Python CLI".to_string(),
            expected_paths: paths.iter().map(|path| path.to_string()).collect(),
            verify: vec!["python3 -m compileall -q src".to_string()],
        }],
    }
}

fn latest_event(events: &Path, name: &str) -> Value {
    std::fs::read_to_string(events)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .rev()
        .find(|event| event["event"] == name)
        .unwrap_or_else(|| panic!("missing event {name}"))
}

fn write_file(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

const SRC_SCRIPT: &str = r#"#!/usr/bin/env python3
import argparse
import sys

parser = argparse.ArgumentParser(prog="app")
parser.add_argument("--name", default="app")
parser.add_argument("items", nargs="*")
args = parser.parse_args()
data = " ".join(args.items).strip() or sys.stdin.read().strip()
print(f"{args.name}:{data}")
"#;

const SRC_README: &str = "# app\n\n```console\n$ python3 src/app/main.py hello\napp:hello\n```\n";

fn write_src_workspace(root: &Path, script: &str, readme: &str) {
    write_file(
        root,
        "pyproject.toml",
        "[project]\nname = \"app\"\nversion = \"0.1.0\"\nrequires-python = \">=3.9\"\n\n[project.scripts]\napp = \"app.main:main\"\n",
    );
    write_file(root, "src/app/main.py", script);
    write_file(root, "README.md", readme);
}

#[test]
fn src_layout_full_requires_c1_c4_and_simpler_probe_both() {
    let dir = tempfile::tempdir().unwrap();
    write_src_workspace(dir.path(), SRC_SCRIPT, SRC_README);
    let events = dir.path().join("events.jsonl");
    let cfg = config(dir.path(), &events);
    let result = run_step_plan(
        &mut NoChatClient,
        &verify_plan(&["pyproject.toml", "src/app/main.py"]),
        &cfg,
    );

    assert!(result.is_ok(), "{result:?}");
    let plan_final = latest_event(&events, "plan_final_contract");
    assert_eq!(plan_final["assurance_level"], "full", "{plan_final}");
    assert_eq!(plan_final["profile_behavior_probe_status"], "pass");
    assert_eq!(
        plan_final["profile_behavior_probe_evidence_path"],
        ".commandagent/evidence/cli-assurance.json"
    );
    assert!(
        dir.path()
            .join(".commandagent/evidence/cli-assurance.json")
            .is_file()
    );
    assert!(
        dir.path()
            .join(".commandagent/evidence/python-cli-behavior.json")
            .is_file()
    );
    assert!(!dir.path().join("evidence/cli-assurance.json").exists());

    let partial_program = r#"#!/usr/bin/env python3
import argparse
import sys

parser = argparse.ArgumentParser(prog="app")
parser.add_argument("--mode", required=True, choices=["only"])
args = parser.parse_args()
print(f"app({args.mode}):" + sys.stdin.read().strip())
"#;
    let partial_readme = "# app\n\n```console\n$ printf 'x\\n' | python3 src/app/main.py --mode only\napp(only):x\n```\n";
    let dir = tempfile::tempdir().unwrap();
    write_src_workspace(dir.path(), partial_program, partial_readme);
    let events = dir.path().join("events.jsonl");
    let cfg = config(dir.path(), &events);
    let _ = run_step_plan(
        &mut NoChatClient,
        &verify_plan(&["pyproject.toml", "src/app/main.py"]),
        &cfg,
    );
    let plan_final = latest_event(&events, "plan_final_contract");
    assert_eq!(
        plan_final["profile_behavior_probe_status"], "partial",
        "{plan_final}"
    );
    assert_ne!(plan_final["assurance_level"], "full", "{plan_final}");
    let probe = latest_event(&events, "profile_behavior_probe");
    assert_eq!(probe["status"], "partial");
    let canonical: Value = serde_json::from_slice(
        &std::fs::read(dir.path().join(".commandagent/evidence/cli-assurance.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(canonical["assurance"], "full", "{canonical}");
    let simpler: Value = serde_json::from_slice(
        &std::fs::read(
            dir.path()
                .join(".commandagent/evidence/python-cli-behavior.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(simpler["status"], "partial", "{simpler}");
}

#[test]
fn legacy_cli_main_full_stays_full_without_running_the_simpler_probe() {
    let dir = tempfile::tempdir().unwrap();
    write_file(
        dir.path(),
        "pyproject.toml",
        "[project]\nname = \"anvil-app\"\nversion = \"0.1.0\"\n",
    );
    write_file(dir.path(), "src/anvil_app/main.py", "print('scaffold')\n");
    write_file(
        dir.path(),
        "cli/main.py",
        "import argparse\np=argparse.ArgumentParser(prog='legacy')\np.parse_args()\nprint('legacy: ok')\n",
    );
    write_file(
        dir.path(),
        "README.md",
        "# legacy\n\n```console\n$ python3 cli/main.py\nlegacy: ok\n```\n",
    );
    let events = dir.path().join("events.jsonl");
    let cfg = config(dir.path(), &events);
    let result = run_step_plan(
        &mut NoChatClient,
        &verify_plan(&["pyproject.toml", "src/anvil_app/main.py"]),
        &cfg,
    );

    assert!(result.is_ok(), "{result:?}");
    let plan_final = latest_event(&events, "plan_final_contract");
    assert_eq!(plan_final["assurance_level"], "full", "{plan_final}");
    assert_eq!(
        plan_final["profile_behavior_probe_status"], "pass",
        "{plan_final}"
    );
    assert_eq!(
        plan_final["profile_behavior_probe_evidence_path"],
        "evidence/cli-assurance.json"
    );
    assert!(dir.path().join("evidence/cli-assurance.json").is_file());
    assert!(dir.path().join("evidence/cli-case-binding.json").is_file());
    assert!(
        !dir.path()
            .join(".commandagent/evidence/cli-assurance.json")
            .exists()
    );
    assert!(
        !dir.path()
            .join(".commandagent/evidence/python-cli-behavior.json")
            .exists()
    );
    let binding =
        std::fs::read_to_string(dir.path().join("evidence/cli-case-binding.json")).unwrap();
    assert!(!binding.contains("launch_form"));
    assert!(!binding.contains("console_script"));
    assert!(!binding.contains("run_key"));
}

#[test]
fn unreadable_output_example_headings_and_comments_surface_line_reasons() {
    let dir = tempfile::tempdir().unwrap();
    let readme = "# app\n\n```console\n$ python3 src/app/main.py a\napp:a\n\n# Heading for next\n$ python3 src/app/main.py b\napp:b\n```\n\n```console\n$ python3 src/app/main.py c\n# description comment\n```\n\n```console\n$ python3 src/app/main.py < missing.txt\nexpected\n```\n";
    write_src_workspace(dir.path(), SRC_SCRIPT, readme);
    let events = dir.path().join("events.jsonl");
    let cfg = config(dir.path(), &events);
    let _ = run_step_plan(
        &mut NoChatClient,
        &verify_plan(&["pyproject.toml", "src/app/main.py"]),
        &cfg,
    );
    let probe = latest_event(&events, "profile_behavior_probe");
    assert_eq!(probe["status"], "partial", "{probe}");
    let reasons = probe["reasons"].as_array().unwrap();
    assert!(
        reasons
            .iter()
            .any(|reason| reason == "required_check_not_run:C3"),
        "{reasons:?}"
    );
    assert!(
        reasons.iter().any(|reason| reason
            .as_str()
            .is_some_and(|reason| reason.starts_with("unverified examples: 2 ("))),
        "{reasons:?}"
    );
    assert!(
        reasons
            .iter()
            .any(|reason| reason == "lines read as headings: README.md:7"),
        "{reasons:?}"
    );
    let plan_final = latest_event(&events, "plan_final_contract");
    assert_eq!(plan_final["profile_behavior_probe_status"], "partial");
    assert_ne!(plan_final["assurance_level"], "full");
}

#[test]
fn manifest_required_checks_and_card_ids_drift_together() {
    let manifest = commandagent::planner::profiles::python_cli::manifest::get();
    let ids: Vec<&str> = ["c1", "c2", "c3", "c4"]
        .into_iter()
        .map(|key| manifest.checks[key][0].id.as_str())
        .collect();
    assert_eq!(
        ids,
        [
            "cli_probe",
            "help_binding",
            "cli_output_claims",
            "cli_rerun_consistency"
        ]
    );
    assert_eq!(
        PythonCliProfile.expected_scaffold_paths(Path::new("."), "Create greet.py"),
        vec![
            "pyproject.toml".to_string(),
            "src/greet/main.py".to_string()
        ]
    );
    let missing_c4 = runtime::EvidenceState {
        probe_attempted: true,
        binding_intact: true,
        checks: std::collections::BTreeMap::from([
            (runtime::C1.to_string(), runtime::CheckStatus::Pass),
            (runtime::C2.to_string(), runtime::CheckStatus::Pass),
            (runtime::C3.to_string(), runtime::CheckStatus::Pass),
            (runtime::C4.to_string(), runtime::CheckStatus::NotExecuted),
        ]),
    };
    assert_eq!(
        runtime::classify(&missing_c4),
        runtime::CliAssurance::Failed
    );
}

#[test]
fn corpus_synthetic_cases_keep_updated_hash_pin() {
    use sha2::{Digest, Sha256};
    let corpus =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus/apps/ultra-plan-assurance-cap");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(corpus.join("source-manifest.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["kind"], "synthetic");
    assert!(manifest["recorded_source"].is_null());
    let bytes = std::fs::read(corpus.join("cases.json")).unwrap();
    let observed = format!("{:x}", Sha256::digest(&bytes));
    assert_eq!(manifest["fixture_sha256"]["cases.json"], observed);
    let cases: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(cases["kind"], "synthetic");
}

#[test]
fn runtime_required_checks_are_shared_for_create_and_delegate_other_intents() {
    let runtime = commandagent::planner::profile::resolve_profile_runtime("python-cli");
    assert_eq!(
        runtime.required_checks("create", "build a CLI").into_ids(),
        ["C1", "C2", "C3", "C4"]
    );
    assert!(
        runtime
            .required_checks("fix", "fix a CLI")
            .ids()
            .iter()
            .all(|id| !matches!(id.as_str(), "C1" | "C2" | "C3" | "C4"))
    );
}

use commandagent::planner::auto_recovery;
use commandagent::planner::ultra_plan::{UltraPhase, UltraPlan};
use commandagent::state::ToolCall;
use serde_json::json;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
struct PromptClient {
    label: &'static str,
    replies: Arc<Mutex<VecDeque<AssistantReply>>>,
    fallback: Arc<dyn Fn(&str) -> AssistantReply + Send + Sync>,
}

impl PromptClient {
    fn new(
        label: &'static str,
        replies: Vec<AssistantReply>,
        fallback: impl Fn(&str) -> AssistantReply + Send + Sync + 'static,
    ) -> Self {
        Self {
            label,
            replies: Arc::new(Mutex::new(replies.into())),
            fallback: Arc::new(fallback),
        }
    }
}

impl ChatClient for PromptClient {
    fn label(&self) -> &str {
        self.label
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
            .rev()
            .find(|message| message.role == "user")
            .map(|message| message.content.clone())
            .unwrap_or_default();
        let mut replies = self.replies.lock().unwrap();
        if let Some(reply) = replies.pop_front() {
            return Ok(reply);
        }
        drop(replies);
        Ok((self.fallback)(&prompt))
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

fn write_recovery_contract(root: &Path, verify_commands: &[&str]) {
    write_file(
        root,
        "completion-contract.json",
        &json!({
            "goal": "Create a deterministic command line tool",
            "profile": "python-cli",
            "required_paths": ["pyproject.toml", "src/app/main.py", "README.md"],
            "verify_commands": verify_commands,
        })
        .to_string(),
    );
}

const RECOVERY_SCRIPT: &str = r#"#!/usr/bin/env python3
import argparse
import sys


def main():
    parser = argparse.ArgumentParser(prog="app")
    parser.add_argument("--name", default="app")
    parser.add_argument("items", nargs="*")
    args = parser.parse_args()
    data = " ".join(args.items).strip() or sys.stdin.read().strip()
    print(f"{args.name}:{data}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
"#;

const RECOVERY_BROKEN_SCRIPT: &str = r#"#!/usr/bin/env python3
import argparse
import sys


def main():
    parser = argparse.ArgumentParser(prog="app")
    parser.add_argument("--name", default="app")
    parser.add_argument("items", nargs="*")
    args = parser.parse_args()
    data = " ".join(args.items).strip() or )
    print(f"{args.name}:{data}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
"#;

fn recovery_plan() -> StepPlan {
    StepPlan {
        goal: "Create a deterministic command line tool".to_string(),
        steps: vec![PlanStep {
            id: "recovery-marker".to_string(),
            kind: "implement".to_string(),
            expected_result: "pass".to_string(),
            instruction: "Recovery marker step".to_string(),
            expected_paths: vec!["src/app/main.py".to_string()],
            verify: vec!["python3 -m compileall -q src".to_string()],
        }],
    }
}

fn recovery_planner_reply() -> AssistantReply {
    AssistantReply::text(serde_json::to_string(&recovery_plan()).unwrap())
}

fn recovery_executor_fallback(prompt: &str) -> AssistantReply {
    if prompt.contains("Recovery marker step") {
        tool_reply(vec![
            write_call("src/app/main.py", RECOVERY_SCRIPT),
            ToolCall::new("Bash", json!({"command": "chmod +x src/app/main.py"})),
        ])
    } else if prompt.contains("Current step kind:\ninspect") {
        tool_reply(vec![ToolCall::new("Read", json!({"path": "README.md"}))])
    } else {
        AssistantReply::text("no change")
    }
}

#[test]
fn real_run_mid_run_failure_recovers_and_reaches_full() {
    let dir = tempfile::tempdir().unwrap();
    write_recovery_contract(dir.path(), &["python3 -m compileall -q src"]);
    let events = dir
        .path()
        .join(".commandagent/runs/issue1616-recovery/events.jsonl");
    let mut cfg = config(dir.path(), &events);
    cfg.recovery_plan_auto_runs = 1;
    cfg.yes = true;
    cfg.completion_contract_path = Some(dir.path().join("completion-contract.json"));

    let initial_plan = StepPlan {
        goal: "Create a deterministic command line tool".to_string(),
        steps: vec![PlanStep {
            id: "implement".to_string(),
            kind: "implement".to_string(),
            expected_result: "pass".to_string(),
            instruction: "Implement the Python CLI".to_string(),
            expected_paths: vec![
                "pyproject.toml".to_string(),
                "src/app/main.py".to_string(),
                "README.md".to_string(),
            ],
            verify: vec!["python3 -m compileall -q src".to_string()],
        }],
    };
    let initial_reply = AssistantReply::text(serde_json::to_string(&initial_plan).unwrap());
    let mut planner = PromptClient::new("recovery-planner", Vec::new(), move |prompt| {
        if prompt.contains("Implement the Python CLI") {
            initial_reply.clone()
        } else {
            recovery_planner_reply()
        }
    });
    let mut execution = PromptClient::new(
        "recovery-execution",
        vec![tool_reply(vec![
            write_call(
                "pyproject.toml",
                "[project]\nname = \"app\"\nversion = \"0.1.0\"\n\n[project.scripts]\napp = \"app.main:main\"\n",
            ),
            write_call("src/app/main.py", RECOVERY_BROKEN_SCRIPT),
            write_call("README.md", SRC_README),
            ToolCall::new("Bash", json!({"command": "chmod +x src/app/main.py"})),
        ])],
        recovery_executor_fallback,
    );
    let plan = UltraPlan {
        goal: "Create a deterministic command line tool".to_string(),
        profile: "python-cli".to_string(),
        style: "default".to_string(),
        intent: "create".to_string(),
        phases: vec![
            UltraPhase {
                id: "implement".to_string(),
                prompt: "Implement the Python CLI".to_string(),
            },
            UltraPhase {
                id: "verify".to_string(),
                prompt: "Verify the Python CLI".to_string(),
            },
        ],
    };

    let result = auto_recovery::run_plan_with_ui(
        &mut planner,
        &mut execution,
        &plan,
        &cfg,
        &commandagent::tui::NOOP_UI,
    );
    assert!(
        result.is_ok(),
        "{result:?}\n{}",
        std::fs::read_to_string(&events).unwrap_or_default()
    );
    let text = std::fs::read_to_string(&events).unwrap();
    let event_values = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect::<Vec<_>>();
    assert!(
        event_values
            .iter()
            .any(|event| event["event"] == "recovery_plan_auto_run_start"),
        "{text}"
    );
    let final_acceptance = event_values
        .iter()
        .rev()
        .find(|event| event["event"] == "ultra_final_acceptance")
        .expect("ultra final acceptance");
    assert_eq!(
        final_acceptance["assurance_level"], "full",
        "{final_acceptance}"
    );
}

#[test]
fn real_run_recovery_that_loosens_frozen_readme_is_not_full() {
    let dir = tempfile::tempdir().unwrap();
    write_file(
        dir.path(),
        "completion-contract.json",
        &json!({
            "goal": "Create a deterministic command line tool",
            "profile": "python-cli",
            "required_paths": ["notes.txt", "pyproject.toml", "src/app/main.py", "README.md"],
            "verify_commands": ["python3 -m compileall -q src"],
        })
        .to_string(),
    );
    let events = dir
        .path()
        .join(".commandagent/runs/issue1616-loosen/events.jsonl");
    let mut cfg = config(dir.path(), &events);
    cfg.recovery_plan_auto_runs = 1;
    cfg.yes = true;
    cfg.max_iterations = 2;
    cfg.completion_contract_path = Some(dir.path().join("completion-contract.json"));

    let implement_plan = StepPlan {
        goal: "Create a deterministic command line tool".to_string(),
        steps: vec![PlanStep {
            id: "implement".to_string(),
            kind: "implement".to_string(),
            expected_result: "pass".to_string(),
            instruction: "Implement the Python CLI".to_string(),
            expected_paths: vec![
                "pyproject.toml".to_string(),
                "src/app/main.py".to_string(),
                "README.md".to_string(),
            ],
            verify: Vec::new(),
        }],
    };
    let verify_plan = StepPlan {
        goal: "Create a deterministic command line tool".to_string(),
        steps: vec![PlanStep {
            id: "verify".to_string(),
            kind: "verify".to_string(),
            expected_result: "pass".to_string(),
            instruction: "Verify the Python CLI".to_string(),
            expected_paths: vec![
                "pyproject.toml".to_string(),
                "src/app/main.py".to_string(),
                "README.md".to_string(),
            ],
            verify: vec!["python3 -m compileall -q src".to_string()],
        }],
    };
    let implement_reply = AssistantReply::text(serde_json::to_string(&implement_plan).unwrap());
    let verify_reply = AssistantReply::text(serde_json::to_string(&verify_plan).unwrap());
    let recovery_plan_reply = recovery_planner_reply();
    let mut planner = PromptClient::new("loosen-planner", Vec::new(), move |prompt| {
        if prompt.contains("Implement the Python CLI") {
            implement_reply.clone()
        } else if prompt.contains("Verify the Python CLI") {
            verify_reply.clone()
        } else {
            recovery_plan_reply.clone()
        }
    });
    let mut execution = PromptClient::new("loosen-execution", Vec::new(), |prompt| {
        if prompt.contains("Recovery marker step") {
            tool_reply(vec![
                write_call("notes.txt", "ready\n"),
                write_call(
                    "README.md",
                    &SRC_README.replace("app:hello", "app:loosened"),
                ),
            ])
        } else if prompt.contains("Current step kind:\ninspect")
            || prompt.contains("Current step kind:\nverify")
        {
            tool_reply(vec![ToolCall::new("Read", json!({"path": "README.md"}))])
        } else if prompt.contains("Current step kind:\nimplement")
            && prompt.contains("Implement the Python CLI")
        {
            tool_reply(vec![
                write_call(
                    "pyproject.toml",
                    "[project]\nname = \"app\"\nversion = \"0.1.0\"\n\n[project.scripts]\napp = \"app.main:main\"\n",
                ),
                write_call("src/app/main.py", RECOVERY_SCRIPT),
                write_call("README.md", SRC_README),
                ToolCall::new("Bash", json!({"command": "chmod +x src/app/main.py"})),
            ])
        } else {
            AssistantReply::text("verification complete")
        }
    });
    let plan = UltraPlan {
        goal: "Create a deterministic command line tool".to_string(),
        profile: "python-cli".to_string(),
        style: "default".to_string(),
        intent: "create".to_string(),
        phases: vec![
            UltraPhase {
                id: "implement".to_string(),
                prompt: "Implement the Python CLI".to_string(),
            },
            UltraPhase {
                id: "verify".to_string(),
                prompt: "Verify the Python CLI".to_string(),
            },
        ],
    };

    let result = auto_recovery::run_plan_with_ui(
        &mut planner,
        &mut execution,
        &plan,
        &cfg,
        &commandagent::tui::NOOP_UI,
    );
    let text = std::fs::read_to_string(&events).unwrap_or_default();
    let event_values = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect::<Vec<_>>();
    let recovery_start = event_values
        .iter()
        .position(|event| event["event"] == "recovery_plan_auto_run_start")
        .unwrap_or_else(|| panic!("missing recovery start: {text}"));
    let recovery_events = &event_values[recovery_start..];
    assert!(
        recovery_events
            .iter()
            .any(|event| event["event"] == "final_check_started"),
        "{text}"
    );
    assert!(
        recovery_events
            .iter()
            .any(|event| event["event"] == "final_acceptance_repair_start"),
        "{text}"
    );
    let acceptance = recovery_events
        .iter()
        .rev()
        .find(|event| event["event"] == "ultra_final_acceptance")
        .unwrap_or_else(|| panic!("missing recovery final acceptance: {text}"));
    assert_ne!(acceptance["assurance_level"], "full", "{acceptance}");
    assert!(
        acceptance["profile_behavior_probe_reasons"]
            .as_array()
            .is_some_and(|reasons| reasons.iter().any(|reason| reason
                .as_str()
                .is_some_and(|reason| reason.contains("cli_case_binding_changed")))),
        "{acceptance}"
    );
    assert!(result.is_err(), "{result:?}\n{text}");
}

#[test]
fn gui_trial_terminal_renders_unverified_readme_lines_as_neutral_ja_line() {
    let source = std::fs::read_to_string("gui/components/trial-terminal.tsx").unwrap();
    assert!(
        source.contains(".find((value) => value.startsWith(\"README lines not verified:\"));"),
        "{source}"
    );
    assert!(
        source.contains("/^README lines not verified: (\\d+) \\(first 3: (.*)\\)$/.exec(reason);"),
        "{source}"
    );
    assert!(
        source
            .contains("README のうち、確かめていない行：${match[1]} 行（先頭 3 件：${match[2]}）"),
        "{source}"
    );
    assert!(
        source.contains("if (reason.startsWith(\"README lines not verified:\")) return \"\";"),
        "{source}"
    );
}

#[test]
fn over_eight_probe_reasons_keep_the_unverified_sentence_within_the_first_eight() {
    let mut readme =
        String::from("# app\n\n```console\n$ python3 src/app/main.py hello\napp:hello\n```\n");
    for index in 0..9 {
        readme.push_str(&format!("\n```console\nuv run app item-{index}\n```\n"));
    }
    let dir = tempfile::tempdir().unwrap();
    write_src_workspace(dir.path(), SRC_SCRIPT, &readme);
    let events = dir.path().join("events.jsonl");
    let cfg = config(dir.path(), &events);
    let result = run_step_plan(
        &mut NoChatClient,
        &verify_plan(&["pyproject.toml", "src/app/main.py"]),
        &cfg,
    );
    assert!(result.is_ok(), "{result:?}");
    let probe = latest_event(&events, "profile_behavior_probe");
    let reasons = probe["reasons"].as_array().unwrap();
    assert!(reasons.len() > 8, "{probe}");
    let sentence_index = reasons
        .iter()
        .position(|reason| {
            reason
                .as_str()
                .is_some_and(|reason| reason.starts_with("README lines not verified:"))
        })
        .unwrap_or_else(|| panic!("missing unverified sentence: {probe}"));
    assert!(sentence_index < 8, "{probe}");
    assert_eq!(sentence_index, 0, "{probe}");
}

#[test]
fn saved_plan_c1_c4_pass_with_missing_contract_artifact_is_not_full() {
    let dir = tempfile::tempdir().unwrap();
    write_src_workspace(dir.path(), SRC_SCRIPT, SRC_README);
    write_file(
        dir.path(),
        "completion-contract.json",
        &json!({
            "goal": "Create a deterministic command line tool",
            "profile": "python-cli",
            "required_paths": [
                "pyproject.toml",
                "src/app/main.py",
                "README.md",
                "missing-artifact.txt",
            ],
            "verify_commands": ["python3 -m compileall -q src"],
        })
        .to_string(),
    );
    let events = dir.path().join("events.jsonl");
    let mut cfg = config(dir.path(), &events);
    cfg.completion_contract_path = Some(dir.path().join("completion-contract.json"));
    let result = run_step_plan(
        &mut NoChatClient,
        &verify_plan(&["pyproject.toml", "src/app/main.py"]),
        &cfg,
    );

    assert!(result.is_err(), "{result:?}");
    let plan_final = latest_event(&events, "plan_final_contract");
    assert_eq!(
        plan_final["profile_behavior_probe_status"], "pass",
        "{plan_final}"
    );
    assert!(
        plan_final["missing_final_artifacts"]
            .as_array()
            .is_some_and(|paths| paths
                .iter()
                .any(|path| path.as_str() == Some("missing-artifact.txt"))),
        "{plan_final}"
    );
    assert_eq!(plan_final["assurance_level"], "failed", "{plan_final}");
    assert_eq!(
        plan_final["assurance_reason"], "cli_assurance_failed",
        "{plan_final}"
    );
}

#[test]
fn ultra_final_acceptance_clears_stale_cli_assurance_from_earlier_run() {
    let dir = tempfile::tempdir().unwrap();
    let events = dir
        .path()
        .join(".commandagent/runs/stale-cli-assurance/events.jsonl");
    let mut cfg = config(dir.path(), &events);
    cfg.yes = true;
    cfg.max_iterations = 1;
    let stale_path = dir.path().join(".commandagent/evidence/cli-assurance.json");
    let stale_bytes = serde_json::to_vec(&json!({
        "status": "full",
        "assurance": "full",
        "evidence": {
            "probe_attempted": true,
            "binding_intact": true,
            "checks": {},
        },
        "reasons": [],
        "run_key": "earlier-run-key",
    }))
    .unwrap();
    write_file(
        dir.path(),
        ".commandagent/evidence/cli-assurance.json",
        &String::from_utf8(stale_bytes.clone()).unwrap(),
    );

    let mut planner = PromptClient::new(
        "stale-planner",
        vec![
            AssistantReply::text(
                r#"{"goal":"Scaffold Python CLI","steps":[{"id":"scaffold","kind":"setup","expected_result":"pass","instruction":"Create pyproject.toml and src/app/main.py for a Python CLI","expected_paths":["pyproject.toml","src/app/main.py"],"verify":[]}]}"#,
            ),
            AssistantReply::text(
                r#"{"goal":"Prepare Python CLI dependencies","steps":[{"id":"deps","kind":"verify","expected_result":"pass","instruction":"Verify syntax","expected_paths":["pyproject.toml","src/app/main.py"],"verify":["python3 -m compileall -q src"]}]}"#,
            ),
            AssistantReply::text(
                r#"{"goal":"Implement Python CLI behavior","steps":[{"id":"implement","kind":"implement","expected_result":"pass","instruction":"Implement the CLI","expected_paths":["src/app/main.py"],"verify":["python3 -m compileall -q src"]}]}"#,
            ),
        ],
        |_prompt| AssistantReply::text("no change"),
    );
    let pyproject = "[project]\nname = \"app\"\nversion = \"0.1.0\"\n\n[project.scripts]\napp = \"app.main:main\"\n";
    let mut execution = PromptClient::new(
        "stale-execution",
        vec![
            tool_reply(vec![
                write_call("pyproject.toml", pyproject),
                write_call("src/app/main.py", SRC_SCRIPT),
                write_call("src/other/main.py", SRC_SCRIPT),
                write_call("README.md", SRC_README),
            ]),
            AssistantReply::text("dependency verification complete"),
            tool_reply(vec![write_call("src/app/main.py", SRC_SCRIPT)]),
            tool_reply(vec![write_call("src/app/main.py", SRC_SCRIPT)]),
        ],
        |_prompt| AssistantReply::text("no change"),
    );
    let plan = UltraPlan {
        goal: "Create a deterministic command line tool".to_string(),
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

    let result = commandagent::planner::run_ultra_plan_with_ui(
        &mut planner,
        &mut execution,
        &plan,
        &cfg,
        &commandagent::tui::NOOP_UI,
    );
    let event_text = std::fs::read_to_string(&events).unwrap_or_default();

    let stale_after = std::fs::read(&stale_path).ok();
    assert!(
        stale_after.as_deref() != Some(stale_bytes.as_slice()),
        "stale cli-assurance evidence remained as this run's result: {}\nresult={result:?}\nevents={event_text}",
        stale_after
            .as_deref()
            .map(String::from_utf8_lossy)
            .unwrap_or_default()
    );
    let final_acceptance = latest_event(&events, "ultra_final_acceptance");
    assert_ne!(
        final_acceptance["assurance_level"], "full",
        "{final_acceptance}"
    );
    assert!(
        !event_text
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .any(|event| event["event"] == "final_check_started"),
        "the behavior probe must be skipped when the profile report fails: {event_text}"
    );
}
