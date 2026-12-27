use std::path::Path;

use clap::Parser;
use commandagent::cli::Cli;
use commandagent::config::{Config, ConfigFieldSources};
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
            .any(|reason| reason == "lines read as headings: 7"),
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
    let _ = ConfigFieldSources::default();
    let _ = PythonCliProfile.id();
}
