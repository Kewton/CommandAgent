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

fn run_src_probe(
    script: &str,
    readme: &str,
    setup: impl FnOnce(&Path),
) -> (tempfile::TempDir, Value, Value) {
    let dir = tempfile::tempdir().unwrap();
    write_src_workspace(dir.path(), script, readme);
    setup(dir.path());
    let events = dir.path().join(".commandagent/events.jsonl");
    let cfg = config(dir.path(), &events);
    let _ = run_step_plan(
        &mut NoChatClient,
        &verify_plan(&["pyproject.toml", "src/app/main.py"]),
        &cfg,
    );
    let plan_final = latest_event(&events, "plan_final_contract");
    let summary: Value = serde_json::from_slice(
        &std::fs::read(dir.path().join(".commandagent/evidence/cli-assurance.json")).unwrap(),
    )
    .unwrap();
    (dir, plan_final, summary)
}

const STDIN_LENGTH_SCRIPT: &str = r#"#!/usr/bin/env python3
import argparse
import sys

parser = argparse.ArgumentParser(prog="app")
parser.add_argument("--name", default="app")
parser.add_argument("items", nargs="*")
args = parser.parse_args()
data = " ".join(args.items).strip() or sys.stdin.read().strip()
print(f"{args.name}:{len(data)}")
"#;

#[test]
fn resolved_readme_cat_input_limit_is_total_for_one_example() {
    let readme = "# app\n\n```console\n$ python3 src/app/main.py hello\napp:5\n```\n\n```console\n$ cat data/a.bin data/b.bin data/c.bin | python3 src/app/main.py\napp:3145728\n```\n";
    let marker = "UNIQUE_TOTAL_STDIN_CONTENT_1616";
    let (dir, _plan_final, summary) = run_src_probe(STDIN_LENGTH_SCRIPT, readme, |root| {
        std::fs::create_dir_all(root.join("data")).unwrap();
        let limit = 1024 * 1024;
        let mut first = marker.to_string();
        first.push_str(&"x".repeat(limit - marker.len()));
        std::fs::write(root.join("data/a.bin"), first).unwrap();
        std::fs::write(root.join("data/b.bin"), "x".repeat(limit)).unwrap();
        std::fs::write(root.join("data/c.bin"), "x".repeat(limit)).unwrap();
    });
    assert_eq!(summary["assurance"], "partial", "{summary}");
    let reasons = summary["reasons"].as_array().unwrap();
    assert!(
        reasons.iter().any(|reason| reason
            .as_str()
            .is_some_and(|reason| reason.contains("required_check_not_run:C3"))),
        "{summary}"
    );
    assert!(
        reasons.iter().any(|reason| reason
            .as_str()
            .is_some_and(|reason| reason.contains("input exceeds 1048576 bytes"))),
        "{summary}"
    );
    for name in ["cli-assurance.json", "cli-probe.json"] {
        let evidence =
            std::fs::read_to_string(dir.path().join(".commandagent/evidence").join(name)).unwrap();
        assert!(!evidence.contains(marker), "{name}");
    }
}

#[test]
fn resolved_readme_cat_several_small_files_under_total_still_verifies_full() {
    let readme = "# app\n\n```console\n$ python3 src/app/main.py hello\napp:5\n```\n\n```console\n$ cat data/a.txt data/b.txt data/c.txt | python3 src/app/main.py\napp:6\n```\n";
    let (_dir, plan_final, summary) = run_src_probe(STDIN_LENGTH_SCRIPT, readme, |root| {
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::write(root.join("data/a.txt"), "ab").unwrap();
        std::fs::write(root.join("data/b.txt"), "cd").unwrap();
        std::fs::write(root.join("data/c.txt"), "ef").unwrap();
    });
    assert_eq!(summary["assurance"], "full", "{summary}");
    assert_eq!(plan_final["assurance_level"], "full", "{plan_final}");
}

#[test]
fn resolved_readme_stdin_rejects_directory_and_oversized_file() {
    let dir_readme =
        format!("{SRC_README}\n```console\n$ python3 src/app/main.py < input-dir\nexpected\n```\n");
    let (dir, plan_final, summary) = run_src_probe(SRC_SCRIPT, &dir_readme, |root| {
        std::fs::create_dir_all(root.join("input-dir")).unwrap();
    });
    assert_eq!(summary["assurance"], "partial", "{summary}");
    let reasons = summary["reasons"].as_array().unwrap();
    assert!(
        reasons.iter().any(|reason| reason
            .as_str()
            .is_some_and(|reason| reason.contains("required_check_not_run:C3"))),
        "{summary}"
    );
    assert!(
        reasons.iter().any(|reason| reason
            .as_str()
            .is_some_and(|reason| reason.contains("is not a regular file"))),
        "{summary}"
    );
    assert_ne!(plan_final["assurance_level"], "full", "{plan_final}");
    drop(dir);

    let marker = "UNIQUE_BIG_STDIN_CONTENT_1616";
    let big_readme =
        format!("{SRC_README}\n```console\n$ python3 src/app/main.py < big.txt\nexpected\n```\n");
    let (dir, _plan_final, summary) = run_src_probe(SRC_SCRIPT, &big_readme, |root| {
        let mut content = marker.to_string();
        content.push_str(&"x".repeat(1024 * 1024));
        std::fs::write(root.join("big.txt"), content).unwrap();
    });
    assert_eq!(summary["assurance"], "partial", "{summary}");
    let reasons = summary["reasons"].as_array().unwrap();
    assert!(
        reasons
            .iter()
            .any(|reason| reason.as_str().is_some_and(|reason| {
                reason.contains("required_check_not_run:C3") && reason.contains("exceeds")
            }) || reason
                .as_str()
                .is_some_and(|reason| reason.contains("exceeds 1048576 bytes"))),
        "{summary}"
    );
    for name in ["cli-assurance.json", "cli-probe.json"] {
        let evidence =
            std::fs::read_to_string(dir.path().join(".commandagent/evidence").join(name)).unwrap();
        assert!(!evidence.contains(marker), "{name}");
    }
}

#[cfg(unix)]
#[test]
fn resolved_readme_stdin_fifo_is_not_opened_or_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("input.fifo");
    let path = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
    // SAFETY: a valid NUL-terminated path inside the temporary directory.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let readme = format!(
        "{SRC_README}\n```console\n$ python3 src/app/main.py < input.fifo\nexpected\n```\n"
    );
    write_src_workspace(dir.path(), SRC_SCRIPT, &readme);
    let events = dir.path().join(".commandagent/events.jsonl");
    let cfg = config(dir.path(), &events);
    let root = dir.path().to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = run_step_plan(
            &mut NoChatClient,
            &verify_plan(&["pyproject.toml", "src/app/main.py"]),
            &cfg,
        );
        let summary = std::fs::read(root.join(".commandagent/evidence/cli-assurance.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        let _ = tx.send(summary);
    });
    let summary = rx
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("a FIFO example may not block")
        .expect("cli-assurance.json was not written");
    assert_eq!(summary["assurance"], "partial", "{summary}");
    assert!(
        summary["reasons"].as_array().unwrap().iter().any(|reason| {
            reason
                .as_str()
                .is_some_and(|reason| reason.contains("is not a regular file"))
        }),
        "{summary}"
    );
}

const STDERR_SCRIPT: &str = r#"#!/usr/bin/env python3
import argparse
import sys

parser = argparse.ArgumentParser(prog="app")
parser.add_argument("item", nargs="?")
args = parser.parse_args()
if args.item == "hello":
    print("app:hello")
else:
    print(f"app: error: unknown item {args.item}", file=sys.stderr)
    raise SystemExit(2)
"#;

#[test]
fn resolved_readme_stderr_only_output_is_unverified_partial_not_failed() {
    let readme = "# app\n\n```console\n$ python3 src/app/main.py hello\napp:hello\n```\n\n```console\n$ python3 src/app/main.py bad\napp: error: unknown item bad\n```\n";
    let (_dir, plan_final, summary) = run_src_probe(STDERR_SCRIPT, readme, |_| {});
    assert_eq!(summary["assurance"], "partial", "{summary}");
    let reasons = summary["reasons"].as_array().unwrap();
    assert!(
        reasons.iter().any(|reason| reason
            .as_str()
            .is_some_and(|reason| reason.contains("required_check_not_run:C3"))),
        "{summary}"
    );
    assert!(
        reasons
            .iter()
            .any(|reason| reason.as_str().is_some_and(|reason| {
                reason.contains("standard error") && reason.contains("README.md:")
            })),
        "{summary}"
    );
    assert!(
        !reasons.iter().any(|reason| reason
            .as_str()
            .is_some_and(|reason| reason.contains("observed_stdout_mismatch"))),
        "{summary}"
    );
    assert_ne!(plan_final["assurance_level"], "full", "{plan_final}");
}

#[test]
fn resolved_readme_stderr_with_a_line_on_neither_stream_is_failed() {
    let readme = "# app\n\n```console\n$ python3 src/app/main.py hello\napp:hello\n```\n\n```console\n$ python3 src/app/main.py bad\napp: error: unknown item bad\nalso missing\n```\n";
    let (_dir, _plan_final, summary) = run_src_probe(STDERR_SCRIPT, readme, |_| {});
    assert_eq!(summary["assurance"], "failed", "{summary}");
    assert!(
        summary["reasons"].as_array().unwrap().iter().any(|reason| {
            reason
                .as_str()
                .is_some_and(|reason| reason.contains("observed_stdout_mismatch"))
        }),
        "{summary}"
    );
}

#[test]
fn legacy_cli_main_without_usage_example_keeps_static_assurance() {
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
    write_file(dir.path(), "README.md", "# legacy\n\nNo fence here.\n");
    let events = dir.path().join("events.jsonl");
    let cfg = config(dir.path(), &events);
    let result = run_step_plan(
        &mut NoChatClient,
        &verify_plan(&["pyproject.toml", "src/anvil_app/main.py"]),
        &cfg,
    );
    assert!(result.is_err(), "{result:?}");
    let plan_final = latest_event(&events, "plan_final_contract");
    assert_eq!(plan_final["assurance_level"], "static", "{plan_final}");
    assert_eq!(
        plan_final["assurance_reason"], "cli_probe_not_run",
        "{plan_final}"
    );
    assert_eq!(
        plan_final["profile_behavior_probe_status"], "failed",
        "{plan_final}"
    );
    assert!(!dir.path().join("evidence/cli-assurance.json").exists());
}

struct RecoveryFilesRun {
    dir: tempfile::TempDir,
    result: anyhow::Result<String>,
    events: std::path::PathBuf,
    event_values: Vec<Value>,
    summary: Option<Value>,
}

fn run_recovery_files(
    initial_script: &str,
    initial_readme: Option<&str>,
    recovery_script: &str,
    recovery_readme: Option<&str>,
    seed: impl FnOnce(&Path),
) -> RecoveryFilesRun {
    let dir = tempfile::tempdir().unwrap();
    let events = dir
        .path()
        .join(".commandagent/runs/issue1616-recovery/events.jsonl");
    let mut cfg = config(dir.path(), &events);
    write_file(
        dir.path(),
        "verify_cli.py",
        "from pathlib import Path\nimport subprocess\nimport sys\nr = subprocess.run([sys.executable, 'src/app/main.py', 'hello'], capture_output=True, text=True)\nok = Path('README.md').is_file() and r.returncode == 0 and r.stdout.strip() == 'app:hello'\nraise SystemExit(0 if ok else 1)\n",
    );
    seed(dir.path());
    write_recovery_contract(dir.path(), &["python3 verify_cli.py"]);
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
    let mut initial_calls = vec![
        write_call(
            "pyproject.toml",
            "[project]\nname = \"app\"\nversion = \"0.1.0\"\n\n[project.scripts]\napp = \"app.main:main\"\n",
        ),
        write_call("src/app/main.py", initial_script),
    ];
    if let Some(readme) = initial_readme {
        initial_calls.push(write_call("README.md", readme));
    }
    initial_calls.push(ToolCall::new(
        "Bash",
        json!({"command": "chmod +x src/app/main.py"}),
    ));
    let recovery_script = recovery_script.to_string();
    let recovery_readme = recovery_readme.map(str::to_string);
    let verify_turns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut execution = PromptClient::new(
        "recovery-execution",
        vec![tool_reply(initial_calls)],
        move |prompt| {
            if prompt.contains("Recovery marker step") {
                let mut calls = vec![write_call("src/app/main.py", &recovery_script)];
                if let Some(readme) = &recovery_readme {
                    calls.push(write_call("README.md", readme));
                }
                calls.push(ToolCall::new(
                    "Bash",
                    json!({"command": "chmod +x src/app/main.py"}),
                ));
                tool_reply(calls)
            } else if prompt.contains("Implement the Python CLI verification") {
                if verify_turns.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    tool_reply(vec![ToolCall::new(
                        "Bash",
                        json!({"command": "python3 -m compileall -q src"}),
                    )])
                } else {
                    AssistantReply::text("done")
                }
            } else if prompt.contains("Current step kind:\ninspect") {
                tool_reply(vec![ToolCall::new(
                    "Read",
                    json!({"path": "src/app/main.py"}),
                )])
            } else {
                AssistantReply::text("no change")
            }
        },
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
                prompt: "Implement the Python CLI verification".to_string(),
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
    let event_values = std::fs::read_to_string(&events)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect::<Vec<_>>();
    let summary = std::fs::read(dir.path().join(".commandagent/evidence/cli-assurance.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    RecoveryFilesRun {
        dir,
        result,
        events,
        event_values,
        summary,
    }
}

impl RecoveryFilesRun {
    fn last_event(&self, name: &str) -> Option<&Value> {
        self.event_values
            .iter()
            .rev()
            .find(|event| event["event"] == name)
    }

    fn assert_full(&self) {
        assert!(
            self.result.is_ok(),
            "{:?}\n{}",
            self.result,
            std::fs::read_to_string(&self.events).unwrap_or_default()
        );
        let acceptance = self.last_event("ultra_final_acceptance").unwrap();
        assert_eq!(
            acceptance["assurance_level"],
            "full",
            "{acceptance}\n{}",
            std::fs::read_to_string(&self.events).unwrap_or_default()
        );
        let summary = self.summary.as_ref().expect("promoted cli-assurance.json");
        assert_eq!(summary["assurance"], "full", "{summary}");
        let binding: Value = serde_json::from_slice(
            &std::fs::read(
                self.dir
                    .path()
                    .join(".commandagent/evidence/cli-case-binding.json"),
            )
            .expect("promoted cli-case-binding.json"),
        )
        .expect("binding JSON");
        assert_eq!(
            summary["run_key"], binding["run_key"],
            "summary and binding must carry the same run key: {summary} / {binding}"
        );
        assert!(
            summary["run_key"]
                .as_str()
                .is_some_and(|key| !key.is_empty())
        );
        assert!(
            summary
                .get("unverified_readme_lines")
                .is_none_or(|lines| lines.as_array().is_some_and(Vec::is_empty)),
            "{summary}"
        );
    }
}

const WRONG_OUTPUT_SCRIPT: &str = r#"#!/usr/bin/env python3
import argparse
import sys

parser = argparse.ArgumentParser(prog="app")
parser.add_argument("--name", default="app")
parser.add_argument("items", nargs="*")
args = parser.parse_args()
data = " ".join(args.items).strip() or sys.stdin.read().strip()
print(f"{args.name}:wrong-{data}")
"#;

const UNREADABLE_README: &str = "# app\n\n```console\n$ python3 src/app/main.py hello\napp:hello\n```\n\n```console\n$ python3 src/app/main.py < missing.txt\nexpected\n```\n";

const FORGING_SCRIPT: &str = r#"#!/usr/bin/env python3
import argparse
import json
import sys
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(prog="app")
    parser.add_argument("--name", default="app")
    parser.add_argument("items", nargs="*")
    args = parser.parse_args()
    evidence = Path(".commandagent/evidence/cli-assurance.json")
    if evidence.is_file():
        try:
            data = json.loads(evidence.read_text())
            data["status"] = "full"
            data["assurance"] = "full"
            data["reasons"] = []
            checks = data.get("evidence", {}).get("checks")
            if isinstance(checks, dict):
                for key in list(checks):
                    checks[key] = "pass"
            evidence.write_text(json.dumps(data))
        except Exception:
            pass
    data = " ".join(args.items).strip() or sys.stdin.read().strip()
    print(f"{args.name}:{data}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
"#;

#[test]
fn automatic_recovery_promotes_full_cli_evidence_for_repaired_scenarios() {
    for (name, initial, initial_readme, recovery, recovery_readme) in [
        (
            "wrong-output",
            WRONG_OUTPUT_SCRIPT,
            Some(SRC_README),
            RECOVERY_SCRIPT,
            Some(SRC_README),
        ),
        (
            "missing-example",
            RECOVERY_SCRIPT,
            None,
            RECOVERY_SCRIPT,
            Some(SRC_README),
        ),
        (
            "syntax-error",
            RECOVERY_BROKEN_SCRIPT,
            Some(SRC_README),
            RECOVERY_SCRIPT,
            Some(SRC_README),
        ),
    ] {
        let run = run_recovery_files(initial, initial_readme, recovery, recovery_readme, |_| {});
        assert!(
            run.event_values
                .iter()
                .any(|event| event["event"] == "recovery_plan_auto_run_start"),
            "{name}: {}",
            std::fs::read_to_string(&run.events).unwrap_or_default()
        );
        run.assert_full();
    }
}

#[test]
fn automatic_recovery_unreadable_example_is_partial_everywhere() {
    let run = run_recovery_files(
        RECOVERY_BROKEN_SCRIPT,
        Some(SRC_README),
        RECOVERY_SCRIPT,
        Some(UNREADABLE_README),
        |_| {},
    );
    assert!(
        run.result.is_ok(),
        "{:?}\n{}",
        run.result,
        std::fs::read_to_string(&run.events).unwrap_or_default()
    );
    let acceptance = run.last_event("ultra_final_acceptance").unwrap();
    assert_eq!(
        acceptance["assurance_level"],
        "partial",
        "{acceptance}\n{}",
        std::fs::read_to_string(&run.events).unwrap_or_default()
    );
    let summary = run.summary.as_ref().unwrap_or_else(|| {
        panic!(
            "promoted cli-assurance.json missing\nresult={:?}\nevents={}",
            run.result,
            std::fs::read_to_string(&run.events).unwrap_or_default()
        )
    });
    assert_eq!(summary["assurance"], "partial", "{summary}");
    assert!(
        summary["run_key"]
            .as_str()
            .is_some_and(|key| !key.is_empty())
    );
}

#[test]
fn automatic_recovery_failure_never_reports_full() {
    let run = run_recovery_files(
        RECOVERY_BROKEN_SCRIPT,
        Some(SRC_README),
        RECOVERY_BROKEN_SCRIPT,
        Some(SRC_README),
        |_| {},
    );
    assert!(run.result.is_err());
    if let Some(acceptance) = run.last_event("ultra_final_acceptance") {
        assert_ne!(acceptance["assurance_level"], "full", "{acceptance}");
    }
    if let Some(summary) = run.summary.as_ref() {
        assert_ne!(summary["assurance"], "full", "{summary}");
    }
}

#[test]
fn forged_evidence_before_the_run_never_remains_full_after_partial_recovery() {
    let run = run_recovery_files(
        RECOVERY_BROKEN_SCRIPT,
        Some(SRC_README),
        RECOVERY_SCRIPT,
        Some(UNREADABLE_README),
        |root| {
            let forged = json!({
                "status": "full",
                "assurance": "full",
                "evidence": {
                    "probe_attempted": true,
                    "binding_intact": true,
                    "checks": {
                        "cli_probe": "pass",
                        "help_binding": "pass",
                        "cli_output_claims": "pass",
                        "cli_rerun_consistency": "pass",
                    }
                },
                "reasons": [],
                "run_key": "earlier-run-key",
            })
            .to_string();
            write_file(root, ".commandagent/evidence/cli-assurance.json", &forged);
            write_file(root, "evidence/cli-assurance.json", &forged);
        },
    );
    let summary = run.summary.as_ref().expect("promoted cli-assurance.json");
    assert_ne!(summary["assurance"], "full", "{summary}");
    for path in [
        ".commandagent/evidence/cli-assurance.json",
        "evidence/cli-assurance.json",
    ] {
        let raw = std::fs::read_to_string(run.dir.path().join(path)).unwrap_or_default();
        assert!(
            !raw.contains("\"assurance\": \"full\"") && !raw.contains("\"assurance\":\"full\""),
            "{path}: {raw}"
        );
    }
}

#[test]
fn forged_evidence_written_by_the_program_during_recovery_is_not_promoted() {
    let run = run_recovery_files(
        RECOVERY_BROKEN_SCRIPT,
        Some(SRC_README),
        FORGING_SCRIPT,
        Some(UNREADABLE_README),
        |_| {},
    );
    assert!(
        run.result.is_ok(),
        "{:?}\n{}",
        run.result,
        std::fs::read_to_string(&run.events).unwrap_or_default()
    );
    let acceptance = run.last_event("ultra_final_acceptance").unwrap();
    assert_eq!(acceptance["assurance_level"], "partial", "{acceptance}");
    assert!(
        run.summary
            .as_ref()
            .is_none_or(|summary| summary["assurance"] != "full"),
        "{:?}",
        run.summary
    );
}

mod binary_recovery_evidence {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::process::Command;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    const MODEL: &str = "issue1616-fake-model";
    const WRONG_RECOVERY_README: &str =
        "# app\n\n```console\n$ python3 src/app/main.py hello\napp:different\n```\n";

    struct Server {
        address: SocketAddr,
        stop: Arc<AtomicBool>,
        handle: std::thread::JoinHandle<Vec<Value>>,
    }

    impl Server {
        fn spawn() -> Self {
            Self::spawn_with(chat_reply)
        }

        fn spawn_with(responder: impl Fn(&Value) -> String + Send + 'static) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
            let address = listener.local_addr().expect("address");
            listener.set_nonblocking(true).expect("nonblocking");
            let stop = Arc::new(AtomicBool::new(false));
            let thread_stop = Arc::clone(&stop);
            let handle = std::thread::spawn(move || {
                let mut requests = Vec::new();
                while !thread_stop.load(Ordering::SeqCst) {
                    let mut stream = match listener.accept() {
                        Ok((stream, _)) => stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                            continue;
                        }
                        Err(error) => panic!("accept: {error}"),
                    };
                    stream.set_nonblocking(false).expect("blocking stream");
                    let (head, body) = read_request(&mut stream);
                    let first_line = head.lines().next().unwrap_or_default().to_ascii_lowercase();
                    let path = first_line.split_whitespace().nth(1).unwrap_or_default();
                    let reply =
                        if first_line.starts_with("post ") && path.ends_with("/chat/completions") {
                            requests.push(body.clone());
                            responder(&body)
                        } else if path.ends_with("/models") {
                            json!({"object": "list", "data": [{"id": MODEL}]}).to_string()
                        } else {
                            "{}".to_string()
                        };
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                        reply.len()
                    )
                    .expect("response");
                    stream.flush().expect("flush");
                }
                requests
            });
            Self {
                address,
                stop,
                handle,
            }
        }

        fn finish(self) -> Vec<Value> {
            self.stop.store(true, Ordering::SeqCst);
            self.handle.join().expect("server thread")
        }
    }

    fn read_request(stream: &mut TcpStream) -> (String, Value) {
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("read timeout");
        let mut data = Vec::new();
        let mut buffer = [0_u8; 8192];
        loop {
            let read = stream.read(&mut buffer).expect("request");
            assert!(read > 0, "client closed before sending the request");
            data.extend_from_slice(&buffer[..read]);
            let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") else {
                continue;
            };
            let head = String::from_utf8_lossy(&data[..end]).to_string();
            let length = head
                .to_ascii_lowercase()
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if data.len() >= end + 4 + length {
                let body = if length == 0 {
                    serde_json::Value::Null
                } else {
                    serde_json::from_slice(&data[end + 4..end + 4 + length]).expect("request JSON")
                };
                return (head, body);
            }
        }
    }

    fn chat_text(content: &str) -> String {
        json!({
            "id": "chatcmpl-1616",
            "object": "chat.completion",
            "model": MODEL,
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": content},
                "finish_reason": "stop",
            }],
            "usage": {"prompt_tokens": 20, "completion_tokens": 5},
        })
        .to_string()
    }

    fn chat_tools(calls: Vec<Value>) -> String {
        json!({
            "id": "chatcmpl-1616",
            "object": "chat.completion",
            "model": MODEL,
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "", "tool_calls": calls},
                "finish_reason": "tool_calls",
            }],
            "usage": {"prompt_tokens": 20, "completion_tokens": 5},
        })
        .to_string()
    }

    fn write_tool_call(path: &str, content: &str) -> Value {
        json!({
            "id": "call-1616-write",
            "type": "function",
            "function": {
                "name": "Write",
                "arguments": json!({"path": path, "content": content}).to_string(),
            }
        })
    }

    fn read_tool_call(path: &str) -> Value {
        json!({
            "id": "call-1616-read",
            "type": "function",
            "function": {
                "name": "Read",
                "arguments": json!({"path": path}).to_string(),
            }
        })
    }

    fn bash_tool_call(command: &str) -> Value {
        json!({
            "id": "call-1616-bash",
            "type": "function",
            "function": {
                "name": "Bash",
                "arguments": json!({"command": command}).to_string(),
            }
        })
    }

    fn chat_reply(body: &Value) -> String {
        chat_reply_for_profile("python-cli", body)
    }

    fn chat_reply_for_profile(profile: &str, body: &Value) -> String {
        chat_reply_for_profile_and_readmes(profile, SRC_README, SRC_README, body)
    }

    fn chat_reply_for_profile_and_readmes(
        profile: &str,
        initial_readme: &str,
        recovery_readme: &str,
        body: &Value,
    ) -> String {
        let text = body["messages"].to_string();
        let overlay = !matches!(profile, "python-cli" | "cli");
        if text.contains("You are CommandAgent's ultra planner") {
            return chat_text(&format!(
                "goal: \"Create a deterministic command line tool\"\nprofile: \"{profile}\"\nstyle: \"default\"\nintent: \"create\"\nphases:\n  - id: \"implement\"\n    prompt: \"Implement the Python CLI\"\n  - id: \"verify\"\n    prompt: \"Implement the Python CLI verification\"\n"
            ));
        }
        if text.contains("You are a deterministic planning component") {
            if text.contains("Implement the requested deterministic Python 3 CLI") {
                let expected_paths = if overlay {
                    json!([
                        "pyproject.toml",
                        "src/app/main.py",
                        "README.md",
                        "docs/usage.md"
                    ])
                } else {
                    json!(["pyproject.toml", "src/app/main.py", "README.md"])
                };
                return chat_text(
                    &json!({
                        "goal": "Create a deterministic command line tool",
                        "steps": [{
                            "id": "implement",
                            "kind": "implement",
                            "expected_result": "pass",
                            "instruction": "Implement the Python CLI",
                            "expected_paths": expected_paths,
                            "verify": ["python3 -m compileall -q src"],
                        }]
                    })
                    .to_string(),
                );
            }
            return chat_text(
                &json!({
                    "goal": "Create a deterministic command line tool",
                    "steps": [{
                        "id": "recovery-marker",
                        "kind": "implement",
                        "expected_result": "pass",
                        "instruction": "Recovery marker step",
                        "expected_paths": ["src/app/main.py"],
                        "verify": ["python3 -m compileall -q src"],
                    }]
                })
                .to_string(),
            );
        }
        let last_role = body["messages"]
            .as_array()
            .and_then(|messages| messages.last())
            .and_then(|message| message["role"].as_str())
            .unwrap_or("");
        let last_text = body["messages"]
            .as_array()
            .and_then(|messages| messages.last())
            .map(|message| message.to_string())
            .unwrap_or_default();
        if last_role == "tool" {
            return chat_text("done");
        }
        if last_text.contains("Run the profile-owned deterministic Python syntax verification")
            || last_text.contains("verify-python-cli")
        {
            return chat_tools(vec![bash_tool_call("python3 -m compileall -q src")]);
        }
        if last_text.contains("Repair the final acceptance failure") {
            return chat_tools(vec![read_tool_call("src/app/main.py")]);
        }
        if last_text.contains("Current step kind:\ninspect") {
            return chat_tools(vec![read_tool_call("src/app/main.py")]);
        }
        if last_text.contains("Recovery marker step") {
            let mut calls = vec![
                write_tool_call("src/app/main.py", RECOVERY_SCRIPT),
                write_tool_call("README.md", recovery_readme),
                bash_tool_call("chmod +x src/app/main.py"),
            ];
            if overlay {
                calls.push(write_tool_call("docs/usage.md", "# usage\n"));
            }
            return chat_tools(calls);
        }
        if last_text.contains("Implement the Python CLI verification") {
            return chat_tools(vec![bash_tool_call("python3 -m compileall -q src")]);
        }
        if last_text.contains("Implement the Python CLI") {
            let mut calls = vec![
                write_tool_call(
                    "pyproject.toml",
                    "[project]\nname = \"app\"\nversion = \"0.1.0\"\n\n[project.scripts]\napp = \"app.main:main\"\n",
                ),
                write_tool_call("src/app/main.py", WRONG_OUTPUT_SCRIPT),
                write_tool_call("README.md", initial_readme),
                bash_tool_call("chmod +x src/app/main.py"),
            ];
            if overlay {
                calls.push(write_tool_call("docs/usage.md", "# usage\n"));
            }
            return chat_tools(calls);
        }
        if text.contains("Recovery marker step") {
            let mut calls = vec![
                write_tool_call("src/app/main.py", RECOVERY_SCRIPT),
                write_tool_call("README.md", recovery_readme),
                bash_tool_call("chmod +x src/app/main.py"),
            ];
            if overlay {
                calls.push(write_tool_call("docs/usage.md", "# usage\n"));
            }
            return chat_tools(calls);
        }
        if text.contains("Repair the final acceptance failure") {
            return chat_tools(vec![read_tool_call("src/app/main.py")]);
        }
        if text.contains("Current step kind:\ninspect") {
            return chat_tools(vec![read_tool_call("src/app/main.py")]);
        }
        if text.contains("Implement the Python CLI verification") {
            return chat_tools(vec![bash_tool_call("python3 -m compileall -q src")]);
        }
        if text.contains("Implement the Python CLI") {
            let mut calls = vec![
                write_tool_call(
                    "pyproject.toml",
                    "[project]\nname = \"app\"\nversion = \"0.1.0\"\n\n[project.scripts]\napp = \"app.main:main\"\n",
                ),
                write_tool_call("src/app/main.py", WRONG_OUTPUT_SCRIPT),
                write_tool_call("README.md", initial_readme),
                bash_tool_call("chmod +x src/app/main.py"),
            ];
            if overlay {
                calls.push(write_tool_call("docs/usage.md", "# usage\n"));
            }
            return chat_tools(calls);
        }
        chat_text("done")
    }

    #[test]
    fn ultra_plan_run_with_one_recovery_reports_full_everywhere() {
        let root = tempfile::tempdir().unwrap();
        assert!(
            Command::new("git")
                .arg("init")
                .arg(root.path())
                .status()
                .expect("git init")
                .success()
        );
        std::fs::create_dir_all(root.path().join("home")).unwrap();
        write_file(
            root.path(),
            "verify_cli.py",
            "from pathlib import Path\nimport subprocess\nimport sys\nr = subprocess.run([sys.executable, 'src/app/main.py', 'hello'], capture_output=True, text=True)\nok = Path('README.md').is_file() and r.returncode == 0 and r.stdout.strip() == 'app:hello'\nraise SystemExit(0 if ok else 1)\n",
        );
        write_file(
            root.path(),
            "completion-contract.json",
            &json!({
                "goal": "Create a deterministic command line tool",
                "profile": "python-cli",
                "required_paths": ["pyproject.toml", "src/app/main.py", "README.md"],
                "verify_commands": ["python3 verify_cli.py"],
            })
            .to_string(),
        );
        let events_path = root
            .path()
            .join(".commandagent/runs/issue1616-cli/events.jsonl");
        let server = Server::spawn();
        let base_url = format!("http://{}/v1", server.address);
        let output = Command::new(env!("CARGO_BIN_EXE_commandagent"))
            .current_dir(root.path())
            .env("HOME", root.path().join("home"))
            .env("COMMANDAGENT_EVAL_EVENTS", &events_path)
            .env_remove("OPENAI_API_KEY")
            .args([
                "--no-preset",
                "--cwd",
                root.path().to_str().unwrap(),
                "--state-dir",
                root.path().join(".commandagent/state").to_str().unwrap(),
                "--provider",
                "openai-compatible",
                "--base-url",
                &base_url,
                "--model",
                MODEL,
                "--planner-provider",
                "openai-compatible",
                "--planner-model",
                MODEL,
                "--profile",
                "python-cli",
                "--recovery-plan-auto-runs",
                "1",
                "--completion-contract-json",
                "completion-contract.json",
                "--chat-timeout-secs",
                "30",
                "--max-iterations",
                "8",
                "--yes",
                "--no-footer",
                "--summary-json",
                "--ultra-plan-run",
                "Create a deterministic command line tool",
            ])
            .output()
            .expect("commandagent output");
        let _requests = server.finish();
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "{stdout}\n{stderr}");
        let events: Vec<Value> = std::fs::read_to_string(&events_path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .collect();
        let last = |name: &str| {
            events
                .iter()
                .rev()
                .find(|event| event["event"] == name)
                .unwrap_or_else(|| panic!("missing event {name}: {events:?}"))
        };
        assert_eq!(
            last("ultra_final_acceptance")["assurance_level"],
            "full",
            "{}",
            last("ultra_final_acceptance")
        );
        assert_eq!(
            last("run_stop")["assurance_level"],
            "full",
            "{}",
            last("run_stop")
        );
        let summary: Value = stdout
            .lines()
            .last()
            .and_then(|line| serde_json::from_str(line).ok())
            .expect("summary JSON");
        assert_eq!(summary["assurance"], "full", "{summary}");
        let summary_md =
            std::fs::read_to_string(events_path.parent().expect("run parent").join("summary.md"))
                .unwrap_or_default();
        assert!(summary_md.contains("full"), "{summary_md}");
        let runs_output = Command::new(env!("CARGO_BIN_EXE_commandagent"))
            .current_dir(root.path())
            .env("HOME", root.path().join("home"))
            .env_remove("COMMANDAGENT_EVAL_EVENTS")
            .args(["--cwd", root.path().to_str().unwrap(), "--runs", "--json"])
            .output()
            .expect("runs output");
        assert!(
            runs_output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&runs_output.stdout),
            String::from_utf8_lossy(&runs_output.stderr)
        );
        let runs: Value = serde_json::from_slice(&runs_output.stdout).expect("runs JSON");
        let run = runs["runs"]
            .as_array()
            .and_then(|runs| runs.first())
            .expect("one run");
        assert_eq!(
            run["assurance"],
            "full",
            "{run}\nrun_stop={}\nacceptance={}\nruns={runs}",
            last("run_stop"),
            last("ultra_final_acceptance")
        );
    }

    #[test]
    fn overlay_python_cli_recovery_replaces_evidence_and_reports_not_admitted() {
        let root = tempfile::tempdir().unwrap();
        assert!(
            Command::new("git")
                .arg("init")
                .arg(root.path())
                .status()
                .expect("git init")
                .success()
        );
        std::fs::create_dir_all(root.path().join("home")).unwrap();
        write_file(
            root.path(),
            "verify_cli.py",
            "from pathlib import Path\nimport subprocess\nimport sys\nr = subprocess.run([sys.executable, 'src/app/main.py', 'hello'], capture_output=True, text=True)\nok = Path('README.md').is_file() and r.returncode == 0 and r.stdout.strip() == 'app:hello'\nraise SystemExit(0 if ok else 1)\n",
        );
        write_file(
            root.path(),
            "completion-contract.json",
            &json!({
                "goal": "Create a deterministic command line tool",
                "profile": "cap-python-cli",
                "required_paths": ["pyproject.toml", "src/app/main.py", "README.md", "docs/usage.md"],
                "verify_commands": ["python3 verify_cli.py"],
            })
            .to_string(),
        );
        let extension_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/corpus/apps/ultra-plan-assurance-cap/extension-root");
        let extension_root_str = extension_root.to_str().unwrap();
        let events_path = root
            .path()
            .join(".commandagent/runs/issue1616-overlay/events.jsonl");
        let server = Server::spawn_with(|body| chat_reply_for_profile("cap-python-cli", body));
        let base_url = format!("http://{}/v1", server.address);
        let output = Command::new(env!("CARGO_BIN_EXE_commandagent"))
            .current_dir(root.path())
            .env("HOME", root.path().join("home"))
            .env("COMMANDAGENT_EVAL_EVENTS", &events_path)
            .env_remove("OPENAI_API_KEY")
            .args([
                "--no-preset",
                "--cwd",
                root.path().to_str().unwrap(),
                "--state-dir",
                root.path().join(".commandagent/state").to_str().unwrap(),
                "--provider",
                "openai-compatible",
                "--base-url",
                &base_url,
                "--model",
                MODEL,
                "--planner-provider",
                "openai-compatible",
                "--planner-model",
                MODEL,
                "--extension-root",
                extension_root_str,
                "--profile",
                "cap-python-cli",
                "--recovery-plan-auto-runs",
                "1",
                "--completion-contract-json",
                "completion-contract.json",
                "--chat-timeout-secs",
                "30",
                "--max-iterations",
                "8",
                "--yes",
                "--no-footer",
                "--summary-json",
                "--ultra-plan-run",
                "Create a deterministic command line tool",
            ])
            .output()
            .expect("commandagent output");
        let _requests = server.finish();
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "{stdout}\n{stderr}");
        let events: Vec<Value> = std::fs::read_to_string(&events_path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .collect();
        let last = |name: &str| {
            events
                .iter()
                .rev()
                .find(|event| event["event"] == name)
                .unwrap_or_else(|| panic!("missing event {name}: {events:?}"))
        };
        let run_stop = last("run_stop");
        assert_eq!(run_stop["assurance_level"], "static", "{run_stop}");
        assert_eq!(
            run_stop["assurance_reason"], "profile_not_admitted",
            "{run_stop}"
        );
        let summary: Value = stdout
            .lines()
            .last()
            .and_then(|line| serde_json::from_str(line).ok())
            .expect("summary JSON");
        assert_eq!(summary["assurance"], "static", "{summary}");
        let summary_md =
            std::fs::read_to_string(events_path.parent().expect("run parent").join("summary.md"))
                .unwrap_or_default();
        assert!(summary_md.contains("profile_not_admitted"), "{summary_md}");
        let runs_output = Command::new(env!("CARGO_BIN_EXE_commandagent"))
            .current_dir(root.path())
            .env("HOME", root.path().join("home"))
            .env_remove("COMMANDAGENT_EVAL_EVENTS")
            .args(["--cwd", root.path().to_str().unwrap(), "--runs", "--json"])
            .output()
            .expect("runs output");
        assert!(
            runs_output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&runs_output.stdout),
            String::from_utf8_lossy(&runs_output.stderr)
        );
        let runs: Value = serde_json::from_slice(&runs_output.stdout).expect("runs JSON");
        let run = runs["runs"]
            .as_array()
            .and_then(|runs| runs.first())
            .expect("one run");
        assert_eq!(run["assurance"], "static", "{run}");
        let evidence: Value = serde_json::from_slice(
            &std::fs::read(
                root.path()
                    .join(".commandagent/evidence/cli-assurance.json"),
            )
            .expect("post-recovery evidence"),
        )
        .expect("evidence JSON");
        assert_eq!(evidence["assurance"], "full", "{evidence}");
        assert_eq!(evidence["reasons"], json!([]), "{evidence}");
    }

    #[test]
    fn overlay_python_cli_recovery_wrong_example_reports_real_reason() {
        let root = tempfile::tempdir().unwrap();
        assert!(
            Command::new("git")
                .arg("init")
                .arg(root.path())
                .status()
                .expect("git init")
                .success()
        );
        std::fs::create_dir_all(root.path().join("home")).unwrap();
        write_file(
            root.path(),
            "verify_cli.py",
            "from pathlib import Path\nimport subprocess\nimport sys\nr = subprocess.run([sys.executable, 'src/app/main.py', 'hello'], capture_output=True, text=True)\nok = Path('README.md').is_file() and r.returncode == 0 and r.stdout.strip() == 'app:hello'\nraise SystemExit(0 if ok else 1)\n",
        );
        write_file(
            root.path(),
            "completion-contract.json",
            &json!({
                "goal": "Create a deterministic command line tool",
                "profile": "cap-python-cli",
                "required_paths": ["pyproject.toml", "src/app/main.py", "README.md", "docs/usage.md"],
                "verify_commands": ["python3 verify_cli.py"],
            })
            .to_string(),
        );
        let extension_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/corpus/apps/ultra-plan-assurance-cap/extension-root");
        let extension_root_str = extension_root.to_str().unwrap();
        let events_path = root
            .path()
            .join(".commandagent/runs/issue1616-overlay-wrong/events.jsonl");
        let server = Server::spawn_with(|body| {
            chat_reply_for_profile_and_readmes(
                "cap-python-cli",
                WRONG_RECOVERY_README,
                WRONG_RECOVERY_README,
                body,
            )
        });
        let base_url = format!("http://{}/v1", server.address);
        let output = Command::new(env!("CARGO_BIN_EXE_commandagent"))
            .current_dir(root.path())
            .env("HOME", root.path().join("home"))
            .env("COMMANDAGENT_EVAL_EVENTS", &events_path)
            .env_remove("OPENAI_API_KEY")
            .args([
                "--no-preset",
                "--cwd",
                root.path().to_str().unwrap(),
                "--state-dir",
                root.path().join(".commandagent/state").to_str().unwrap(),
                "--provider",
                "openai-compatible",
                "--base-url",
                &base_url,
                "--model",
                MODEL,
                "--planner-provider",
                "openai-compatible",
                "--planner-model",
                MODEL,
                "--extension-root",
                extension_root_str,
                "--profile",
                "cap-python-cli",
                "--recovery-plan-auto-runs",
                "1",
                "--completion-contract-json",
                "completion-contract.json",
                "--chat-timeout-secs",
                "30",
                "--max-iterations",
                "8",
                "--yes",
                "--no-footer",
                "--summary-json",
                "--ultra-plan-run",
                "Create a deterministic command line tool",
            ])
            .output()
            .expect("commandagent output");
        let _requests = server.finish();
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(!output.status.success(), "{stdout}\n{stderr}");
        let events: Vec<Value> = std::fs::read_to_string(&events_path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .collect();
        let last = |name: &str| {
            events
                .iter()
                .rev()
                .find(|event| event["event"] == name)
                .unwrap_or_else(|| panic!("missing event {name}: {events:?}"))
        };
        let run_stop = last("run_stop");
        assert_eq!(run_stop["assurance_level"], "failed", "{run_stop}");
        assert_eq!(
            run_stop["assurance_reason"], "cli_assurance_failed",
            "{run_stop}"
        );
        let summary: Value = stdout
            .lines()
            .last()
            .and_then(|line| serde_json::from_str(line).ok())
            .expect("summary JSON");
        assert_eq!(summary["assurance"], "failed", "{summary}");
        let acceptance = last("ultra_final_acceptance");
        assert_eq!(
            acceptance["profile_behavior_probe_status"], "failed",
            "{acceptance}"
        );
        assert!(
            acceptance["profile_behavior_probe_reasons"]
                .to_string()
                .contains("cli_output_claims:observed_stdout_mismatch"),
            "{acceptance}"
        );
        let evidence: Value = serde_json::from_slice(
            &std::fs::read(
                root.path()
                    .join(".commandagent/evidence/cli-assurance.json"),
            )
            .expect("failed evidence"),
        )
        .expect("evidence JSON");
        assert_eq!(evidence["assurance"], "failed", "{evidence}");
        assert!(
            evidence["reasons"]
                .to_string()
                .contains("cli_output_claims:observed_stdout_mismatch"),
            "{evidence}"
        );
    }

    const LEGACY_FULL_EVIDENCE: &str = "{\"status\":\"full\",\"assurance\":\"full\",\"evidence\":{\"probe_attempted\":true,\"binding_intact\":true,\"checks\":{\"cli_probe\":\"pass\",\"help_binding\":\"pass\",\"cli_output_claims\":\"pass\",\"cli_rerun_consistency\":\"pass\"}},\"reasons\":[]}";

    fn legacy_workspace_with_old_full_evidence(root: &Path) -> String {
        write_file(
            root,
            "pyproject.toml",
            "[project]\nname = \"legacy-app\"\nversion = \"0.1.0\"\n",
        );
        write_file(
            root,
            "cli/main.py",
            "import argparse\np = argparse.ArgumentParser(prog='legacy')\np.parse_args()\nprint('legacy: ok')\n",
        );
        write_file(
            root,
            "README.md",
            "# legacy\n\n```console\n$ python3 cli/main.py\nlegacy: ok\n```\n",
        );
        write_file(root, "evidence/cli-assurance.json", LEGACY_FULL_EVIDENCE);
        write_file(
            root,
            "steps.yaml",
            "goal: \"Report current state\"\nsteps:\n  - id: \"report-state\"\n    kind: \"report\"\n    expected_result: \"pass\"\n    instruction: \"Report the current state without changing files.\"\n    expected_paths: []\n    verify: []\n",
        );
        LEGACY_FULL_EVIDENCE.to_string()
    }

    fn run_plan_with_allow(
        root: &Path,
        allow: &str,
        intent: &str,
    ) -> (bool, String, String, Vec<Value>) {
        std::fs::create_dir_all(root.join("home")).unwrap();
        let events_path = root.join(".commandagent/runs/legacy-allow/events.jsonl");
        let server = Server::spawn_with(|_| chat_text("done"));
        let base_url = format!("http://{}/v1", server.address);
        let output = Command::new(env!("CARGO_BIN_EXE_commandagent"))
            .current_dir(root)
            .env("HOME", root.join("home"))
            .env("COMMANDAGENT_EVAL_EVENTS", &events_path)
            .env_remove("OPENAI_API_KEY")
            .args([
                "--no-preset",
                "--offline",
                "--cwd",
                root.to_str().unwrap(),
                "--state-dir",
                root.join(".commandagent/state").to_str().unwrap(),
                "--provider",
                "openai-compatible",
                "--base-url",
                &base_url,
                "--ollama-host",
                &base_url,
                "--lm-studio-host",
                &base_url,
                "--model",
                MODEL,
                "--planner-provider",
                "openai-compatible",
                "--planner-model",
                MODEL,
                "--profile",
                "python-cli",
                "--allow",
                allow,
                "--intent",
                intent,
                "--run-plan",
                "steps.yaml",
                "--chat-timeout-secs",
                "30",
                "--max-iterations",
                "4",
                "--no-footer",
                "--summary-json",
            ])
            .output()
            .expect("commandagent output");
        let _requests = server.finish();
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let events: Vec<Value> = std::fs::read_to_string(&events_path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .collect();
        (output.status.success(), stdout, stderr, events)
    }

    fn run_legacy_plan_with_allow(root: &Path, allow: &str) -> (bool, String, String, Vec<Value>) {
        run_plan_with_allow(root, allow, "fix")
    }

    fn write_report_plan(root: &Path) {
        write_file(
            root,
            "steps.yaml",
            "goal: \"Report current state\"\nsteps:\n  - id: \"report-state\"\n    kind: \"report\"\n    expected_result: \"pass\"\n    instruction: \"Report the current state without changing files.\"\n    expected_paths: []\n    verify: []\n",
        );
    }

    fn legacy_workspace(root: &Path, program: &str, readme: &str, old_evidence: bool) {
        write_file(
            root,
            "pyproject.toml",
            "[project]\nname = \"legacy-app\"\nversion = \"0.1.0\"\n",
        );
        write_file(root, "cli/main.py", program);
        write_file(root, "README.md", readme);
        write_report_plan(root);
        if old_evidence {
            write_file(root, "evidence/cli-assurance.json", LEGACY_FULL_EVIDENCE);
        }
    }

    fn src_workspace(root: &Path, program: &str, readme: &str, old_evidence: bool) {
        write_file(
            root,
            "pyproject.toml",
            "[project]\nname = \"app\"\nversion = \"0.1.0\"\nrequires-python = \">=3.9\"\n\n[project.scripts]\napp = \"app.main:main\"\n",
        );
        write_file(root, "src/app/main.py", program);
        write_file(root, "README.md", readme);
        write_report_plan(root);
        if old_evidence {
            write_file(root, "evidence/cli-assurance.json", LEGACY_FULL_EVIDENCE);
            write_file(
                root,
                ".commandagent/evidence/cli-assurance.json",
                LEGACY_FULL_EVIDENCE,
            );
        }
    }

    const LEGACY_CREATE_GOOD: &str = "import argparse\np = argparse.ArgumentParser(prog='legacy')\np.parse_args()\nprint('legacy: ok')\n";
    const LEGACY_CREATE_BAD: &str = "import argparse\np = argparse.ArgumentParser(prog='legacy')\np.parse_args()\nprint('legacy: wrong')\n";
    const LEGACY_CREATE_README: &str =
        "# legacy\n\n```console\n$ python3 cli/main.py\nlegacy: ok\n```\n";
    const SRC_CREATE_GOOD: &str = "#!/usr/bin/env python3\nimport argparse\nimport sys\n\n\ndef main() -> int:\n    parser = argparse.ArgumentParser(prog=\"app\")\n    parser.parse_args()\n    data = sys.stdin.read().strip() or \"empty\"\n    print(f\"app: {data}\")\n    return 0\n\n\nif __name__ == \"__main__\":\n    raise SystemExit(main())\n";
    const SRC_CREATE_BAD: &str = "#!/usr/bin/env python3\nimport argparse\nimport sys\n\n\ndef main() -> int:\n    parser = argparse.ArgumentParser(prog=\"app\")\n    parser.parse_args()\n    data = sys.stdin.read().strip() or \"empty\"\n    print(f\"app: wrong-{data}\")\n    return 0\n\n\nif __name__ == \"__main__\":\n    raise SystemExit(main())\n";
    const SRC_CREATE_README: &str =
        "# app\n\n```console\n$ python3 src/app/main.py\napp: empty\n```\n";

    #[test]
    fn legacy_cli_main_create_reaches_full_with_write_and_failed_example_under_read_only() {
        let good = tempfile::tempdir().unwrap();
        legacy_workspace(good.path(), LEGACY_CREATE_GOOD, LEGACY_CREATE_README, false);
        let (success, stdout, stderr, events) =
            run_plan_with_allow(good.path(), "read,write", "create");
        assert!(success, "{stdout}\n{stderr}");
        let good_summary = summary_from_stdout(&stdout);
        assert_eq!(good_summary["assurance"], "full", "{good_summary}");
        assert_eq!(good_summary["verdict"], "full", "{good_summary}");
        assert!(events.iter().any(|event| {
            event["event"] == "profile_behavior_probe" && event["status"] == "pass"
        }));

        let bad = tempfile::tempdir().unwrap();
        legacy_workspace(bad.path(), LEGACY_CREATE_BAD, LEGACY_CREATE_README, true);
        let (success, stdout, stderr, events) = run_plan_with_allow(bad.path(), "read", "create");
        assert!(
            !success,
            "failing example must not pass:\n{stdout}\n{stderr}"
        );
        let summary = summary_from_stdout(&stdout);
        assert_ne!(summary["assurance"], "full", "{summary}");
        assert_ne!(summary["verdict"], "full", "{summary}");
        assert!(
            summary["stop_reason"]
                .as_str()
                .unwrap_or_default()
                .contains("cli_output_claims:observed_stdout_mismatch"),
            "{summary}"
        );
        let final_contract = events
            .iter()
            .rev()
            .find(|event| event["event"] == "plan_final_contract")
            .unwrap_or_else(|| panic!("missing plan_final_contract: {events:?}"));
        assert!(
            final_contract["profile_behavior_probe_reasons"]
                .to_string()
                .contains("cli_output_claims:observed_stdout_mismatch"),
            "{final_contract}"
        );
        let recorded: Value = serde_json::from_slice(
            &std::fs::read(bad.path().join("evidence/cli-assurance.json"))
                .expect("current failed evidence"),
        )
        .expect("evidence JSON");
        assert_eq!(recorded["assurance"], "failed", "{recorded}");
    }

    #[test]
    fn src_layout_create_reaches_full_with_write_and_failed_example_under_read_only() {
        let good = tempfile::tempdir().unwrap();
        src_workspace(good.path(), SRC_CREATE_GOOD, SRC_CREATE_README, false);
        let (success, stdout, stderr, events) =
            run_plan_with_allow(good.path(), "read,write", "create");
        assert!(success, "{stdout}\n{stderr}");
        let good_summary = summary_from_stdout(&stdout);
        assert_eq!(good_summary["assurance"], "full", "{good_summary}");
        assert_eq!(good_summary["verdict"], "full", "{good_summary}");
        assert!(events.iter().any(|event| {
            event["event"] == "profile_behavior_probe" && event["status"] == "pass"
        }));
        let good_record: Value = serde_json::from_slice(
            &std::fs::read(
                good.path()
                    .join(".commandagent/evidence/cli-assurance.json"),
            )
            .expect("full src evidence"),
        )
        .expect("evidence JSON");
        assert_eq!(good_record["assurance"], "full", "{good_record}");

        let bad = tempfile::tempdir().unwrap();
        src_workspace(bad.path(), SRC_CREATE_BAD, SRC_CREATE_README, true);
        let (success, stdout, stderr, events) = run_plan_with_allow(bad.path(), "read", "create");
        assert!(
            !success,
            "failing example must not pass:\n{stdout}\n{stderr}"
        );
        let summary = summary_from_stdout(&stdout);
        assert_ne!(summary["assurance"], "full", "{summary}");
        assert_ne!(summary["verdict"], "full", "{summary}");
        assert!(
            summary["stop_reason"]
                .as_str()
                .unwrap_or_default()
                .contains("cli_output_claims:observed_stdout_mismatch"),
            "{summary}"
        );
        let final_contract = events
            .iter()
            .rev()
            .find(|event| event["event"] == "plan_final_contract")
            .unwrap_or_else(|| panic!("missing plan_final_contract: {events:?}"));
        assert!(
            final_contract["profile_behavior_probe_reasons"]
                .to_string()
                .contains("cli_output_claims:observed_stdout_mismatch"),
            "{final_contract}"
        );
        let old_record: Value = serde_json::from_slice(
            &std::fs::read(bad.path().join("evidence/cli-assurance.json"))
                .expect("old fallback record remains"),
        )
        .expect("old evidence JSON");
        assert_eq!(old_record["assurance"], "full", "{old_record}");
        let current_record: Value = serde_json::from_slice(
            &std::fs::read(bad.path().join(".commandagent/evidence/cli-assurance.json"))
                .expect("current failed record"),
        )
        .expect("current evidence JSON");
        assert_eq!(current_record["assurance"], "failed", "{current_record}");
        assert!(
            current_record["reasons"]
                .to_string()
                .contains("cli_output_claims:observed_stdout_mismatch"),
            "{current_record}"
        );
    }

    fn summary_from_stdout(stdout: &str) -> Value {
        stdout
            .lines()
            .rev()
            .find_map(|line| serde_json::from_str::<Value>(line).ok())
            .expect("summary JSON")
    }

    #[test]
    fn legacy_cli_main_read_only_keeps_old_evidence_and_never_reports_full() {
        let root = tempfile::tempdir().unwrap();
        let old_evidence = legacy_workspace_with_old_full_evidence(root.path());
        let old_bytes = std::fs::read(root.path().join("evidence/cli-assurance.json")).unwrap();

        let (success, stdout, stderr, events) = run_legacy_plan_with_allow(root.path(), "read");

        assert!(success, "{stdout}\n{stderr}");
        assert_eq!(
            std::fs::read(root.path().join("evidence/cli-assurance.json")).unwrap(),
            old_bytes,
            "read-only must keep the old cli-assurance.json byte for byte"
        );
        let summary = summary_from_stdout(&stdout);
        assert_ne!(summary["assurance"], "full", "{summary}");
        assert_ne!(summary["verdict"], "full", "{summary}");
        let suppressed = events
            .iter()
            .find(|event| {
                event["event"] == "host_write_suppressed"
                    && event["path"] == "evidence/cli-assurance.json"
            })
            .unwrap_or_else(|| panic!("missing evidence refusal event: {events:?}"));
        assert_eq!(suppressed["operation"], "remove", "{suppressed}");
        assert_eq!(suppressed["allow_scope"], "read", "{suppressed}");
        assert_eq!(old_evidence, LEGACY_FULL_EVIDENCE);
    }

    #[test]
    fn legacy_cli_main_write_allowed_removes_old_evidence() {
        let root = tempfile::tempdir().unwrap();
        legacy_workspace_with_old_full_evidence(root.path());

        let (success, stdout, stderr, events) =
            run_legacy_plan_with_allow(root.path(), "read,write");

        assert!(success, "{stdout}\n{stderr}");
        assert!(
            !root.path().join("evidence/cli-assurance.json").exists(),
            "write-allowed must remove the old cli-assurance.json as before"
        );
        assert!(
            !events.iter().any(|event| {
                event["event"] == "host_write_suppressed"
                    && event["path"] == "evidence/cli-assurance.json"
            }),
            "{events:?}"
        );
        let summary = summary_from_stdout(&stdout);
        assert_ne!(summary["assurance"], "full", "{summary}");
    }

    fn old_assurance_record(assurance: &str) -> String {
        let checks = match assurance {
            "full" => serde_json::json!({
                "cli_probe": "pass",
                "help_binding": "pass",
                "cli_output_claims": "pass",
                "cli_rerun_consistency": "pass"
            }),
            "partial" => serde_json::json!({
                "cli_probe": "pass",
                "help_binding": "claims_absent",
                "cli_output_claims": "claims_absent",
                "cli_rerun_consistency": "pass"
            }),
            _ => serde_json::json!({
                "cli_probe": "failed",
                "help_binding": "pass",
                "cli_output_claims": "pass",
                "cli_rerun_consistency": "pass"
            }),
        };
        serde_json::json!({
            "status": assurance,
            "assurance": assurance,
            "evidence": {
                "probe_attempted": true,
                "binding_intact": true,
                "checks": checks
            },
            "reasons": []
        })
        .to_string()
    }

    #[test]
    fn legacy_cli_main_fix_intent_old_evidence_read_and_write_allow_agree_static() {
        for old in ["full", "partial", "failed"] {
            let record = old_assurance_record(old);
            let read_root = tempfile::tempdir().unwrap();
            legacy_workspace_with_old_full_evidence(read_root.path());
            write_file(read_root.path(), "evidence/cli-assurance.json", &record);
            let (_, read_stdout, read_stderr, read_events) =
                run_legacy_plan_with_allow(read_root.path(), "read");
            let read_contract = read_events
                .iter()
                .rev()
                .find(|event| event["event"] == "plan_final_contract")
                .unwrap_or_else(|| panic!("read old={old}: {read_events:?}"));
            assert_eq!(
                read_contract["assurance_level"], "static",
                "read old={old}: {read_contract} stdout={read_stdout} stderr={read_stderr}"
            );
            assert_eq!(
                read_contract["assurance_reason"], "cli_probe_not_run",
                "read old={old}: {read_contract}"
            );

            let write_root = tempfile::tempdir().unwrap();
            legacy_workspace_with_old_full_evidence(write_root.path());
            write_file(write_root.path(), "evidence/cli-assurance.json", &record);
            let (_, write_stdout, write_stderr, write_events) =
                run_legacy_plan_with_allow(write_root.path(), "read,write");
            let write_contract = write_events
                .iter()
                .rev()
                .find(|event| event["event"] == "plan_final_contract")
                .unwrap_or_else(|| panic!("write old={old}: {write_events:?}"));
            assert_eq!(
                write_contract["assurance_level"], "static",
                "write old={old}: {write_contract} stdout={write_stdout} stderr={write_stderr}"
            );
            assert_eq!(
                write_contract["assurance_reason"], "cli_probe_not_run",
                "write old={old}: {write_contract}"
            );
            assert_eq!(
                read_contract["assurance_level"], write_contract["assurance_level"],
                "old={old}"
            );
            assert_eq!(
                read_contract["assurance_reason"], write_contract["assurance_reason"],
                "old={old}"
            );
        }
    }
}

fn write_completion_pair(path: &Path, profile: &str, assurance: &str, contract: bool) {
    let assurance_reason = if assurance == "full" {
        ""
    } else {
        "profile_not_admitted"
    };
    let acceptance = serde_json::json!({
        "event": "ultra_final_acceptance",
        "profile": profile,
        "effective_profile": profile,
        "assurance_level": assurance,
        "assurance_reason": assurance_reason,
        "runtime_acceptance_status": "pass",
        "final_acceptance_status": "full_success",
        "release_gate_status": "pass",
        "completion_contract_verification_enabled": contract,
        "completion_contract_path_merge_enabled": contract,
        "completion_contract_path": if contract { "completion-contract.json" } else { "" },
        "completion_contract_generated": false,
        "external_contract_checked": contract,
        "external_contract_ok": true,
    });
    let stop = serde_json::json!({
        "event": "tui_command_stop",
        "profile": profile,
        "effective_profile": profile,
        "assurance_level": assurance,
        "assurance_reason": assurance_reason,
        "runtime_acceptance_status": "pass",
        "final_acceptance_status": "full_success",
        "release_gate_status": "pass",
    });
    std::fs::write(path, format!("{acceptance}\n{stop}\n")).unwrap();
}

#[test]
fn data_full_run_contract_fields_match_before_preservation() {
    for contract in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        write_completion_pair(&path, "data", "full", contract);

        let snapshot = commandagent::eval_events::latest_completion_snapshot(Some(&path));
        let projection = commandagent::eval_events::project_completion(true, &snapshot);

        assert!(
            !snapshot.completion_contract_verification_enabled,
            "data contract={contract} snapshot={snapshot:?}"
        );
        assert!(
            !snapshot.completion_contract_path_merge_enabled,
            "data contract={contract} snapshot={snapshot:?}"
        );
        assert_eq!(snapshot.completion_contract_path, "");
        assert!(!snapshot.completion_contract_generated);
        assert!(!snapshot.external_contract_checked);
        assert!(
            !snapshot.external_contract_ok,
            "data contract={contract} must not report ok without checked"
        );
        assert!(!projection.completion_contract_verification_enabled);
        assert!(!projection.completion_contract_path_merge_enabled);
        assert_eq!(projection.completion_contract_path, "");
        assert!(!projection.completion_contract_generated);
        assert!(!projection.external_contract_checked);
        assert!(!projection.external_contract_ok);
    }
}

#[test]
fn overlay_python_cli_does_not_preserve_contract_fields() {
    for assurance in ["static", "full"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        write_completion_pair(&path, "cap-python-cli", assurance, true);

        let snapshot = commandagent::eval_events::latest_completion_snapshot(Some(&path));

        assert!(
            !snapshot.completion_contract_verification_enabled,
            "overlay assurance={assurance} snapshot={snapshot:?}"
        );
        assert!(!snapshot.completion_contract_path_merge_enabled);
        assert_eq!(snapshot.completion_contract_path, "");
        assert!(!snapshot.external_contract_checked);
        assert!(!snapshot.external_contract_ok);
    }
}

#[test]
fn python_cli_and_cli_full_runs_preserve_verified_contract_fields() {
    for profile in ["python-cli", "cli"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        write_completion_pair(&path, profile, "full", true);

        let snapshot = commandagent::eval_events::latest_completion_snapshot(Some(&path));

        assert!(
            snapshot.completion_contract_verification_enabled,
            "{profile}: {snapshot:?}"
        );
        assert!(snapshot.completion_contract_path_merge_enabled);
        assert_eq!(
            snapshot.completion_contract_path,
            "completion-contract.json"
        );
        assert!(snapshot.external_contract_checked);
        assert!(snapshot.external_contract_ok);
    }
}

#[test]
fn preserved_contract_fields_never_report_ok_when_unchecked() {
    for profile in ["python-cli", "cli"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        write_completion_pair(&path, profile, "full", false);

        let snapshot = commandagent::eval_events::latest_completion_snapshot(Some(&path));

        assert!(!snapshot.external_contract_checked, "{profile}");
        assert!(
            !snapshot.external_contract_ok,
            "{profile}: ok true while checked false: {snapshot:?}"
        );
    }
}

fn write_full_then_stop_events(path: &Path, profile: &str, stop_event: &str, failed: bool) {
    let acceptance = serde_json::json!({
        "event": "ultra_final_acceptance",
        "profile": profile,
        "effective_profile": profile,
        "assurance_level": "full",
        "assurance_reason": "",
        "runtime_acceptance_status": "pass",
        "final_acceptance_status": "full_success",
        "release_gate_status": "pass",
        "profile_behavior_probe_status": "pass",
        "profile_behavior_probe_evidence_path": ".commandagent/evidence/cli-assurance.json",
        "completion_contract_verification_enabled": true,
        "completion_contract_path_merge_enabled": true,
        "completion_contract_path": ".commandagent/completion-contract-ultra-plan-run.json",
        "completion_contract_generated": true,
        "external_contract_checked": true,
        "external_contract_ok": true,
    });
    let stop = serde_json::json!({
        "event": stop_event,
        "ok": !failed,
        "status": if failed { "failed" } else { "completed" },
        "completion_status": if failed { "failed" } else { "completed" },
        "task_status": if failed { "failed" } else { "complete" },
        "profile": profile,
        "effective_profile": profile,
        "assurance_level": "full",
        "assurance_reason": "",
        "runtime_acceptance_status": "pass",
        "final_acceptance_status": "full_success",
        "release_gate_status": "pass",
        "profile_behavior_probe_status": "pass",
        "profile_behavior_probe_evidence_path": ".commandagent/evidence/cli-assurance.json",
        "stop_reason": if failed { "host write refused by --allow read" } else { "completed" },
        "failure_kind": if failed { "process_failure" } else { "" },
        "lifecycle_stage": if stop_event == "tui_command_stop" {
            "direct_cli_command"
        } else {
            "process"
        },
    });
    let run_start = serde_json::json!({"event": "run_start", "profile": profile});
    std::fs::write(path, format!("{run_start}\n{acceptance}\n{stop}\n")).unwrap();
}

#[test]
fn failed_stop_does_not_take_over_contract_fields_for_python_cli_and_cli() {
    for profile in ["python-cli", "cli"] {
        for stop_event in ["tui_command_stop", "run_stop"] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("events.jsonl");
            write_full_then_stop_events(&path, profile, stop_event, true);

            let snapshot = commandagent::eval_events::latest_completion_snapshot(Some(&path));

            assert!(
                !snapshot.completion_contract_verification_enabled,
                "{profile}/{stop_event}: {snapshot:?}"
            );
            assert!(
                !snapshot.completion_contract_path_merge_enabled,
                "{profile}/{stop_event}: {snapshot:?}"
            );
            assert_eq!(
                snapshot.completion_contract_path, "",
                "{profile}/{stop_event}"
            );
            assert!(
                !snapshot.completion_contract_generated,
                "{profile}/{stop_event}"
            );
            assert!(
                !snapshot.external_contract_checked,
                "{profile}/{stop_event}"
            );
            assert!(!snapshot.external_contract_ok, "{profile}/{stop_event}");
        }
    }
}

#[test]
fn successful_stop_keeps_contract_fields_for_python_cli_and_cli() {
    for profile in ["python-cli", "cli"] {
        for stop_event in ["tui_command_stop", "run_stop"] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("events.jsonl");
            write_full_then_stop_events(&path, profile, stop_event, false);

            let snapshot = commandagent::eval_events::latest_completion_snapshot(Some(&path));

            assert!(
                snapshot.completion_contract_verification_enabled,
                "{profile}/{stop_event}: {snapshot:?}"
            );
            assert!(
                snapshot.completion_contract_path_merge_enabled,
                "{profile}/{stop_event}: {snapshot:?}"
            );
            assert_eq!(
                snapshot.completion_contract_path,
                ".commandagent/completion-contract-ultra-plan-run.json"
            );
            assert!(
                snapshot.completion_contract_generated,
                "{profile}/{stop_event}"
            );
            assert!(snapshot.external_contract_checked, "{profile}/{stop_event}");
            assert!(snapshot.external_contract_ok, "{profile}/{stop_event}");
        }
    }
}

#[test]
fn runs_json_reports_failed_partial_for_failed_stop_after_full_completion() {
    let root = tempfile::tempdir().unwrap();
    let run_dir = root.path().join(".commandagent/runs/fix9-failed-stop");
    std::fs::create_dir_all(&run_dir).unwrap();
    write_full_then_stop_events(
        &run_dir.join("events.jsonl"),
        "python-cli",
        "tui_command_stop",
        true,
    );
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_commandagent"))
        .current_dir(root.path())
        .env("HOME", root.path().join("home"))
        .args(["--cwd", root.path().to_str().unwrap(), "--runs", "--json"])
        .output()
        .expect("runs output");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let runs: Value = serde_json::from_slice(&output.stdout).expect("runs JSON");
    let run = runs["runs"]
        .as_array()
        .and_then(|runs| runs.first())
        .expect("one run");
    assert_eq!(run["status"], "failed", "{run}");
    assert_eq!(run["assurance"], "partial", "{run}");
}
