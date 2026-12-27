use std::path::Path;

use clap::Parser;

use crate::cli::Cli;
use crate::config::Config;
use crate::planner::profiles::python_cli::{self, runtime};
use crate::planner::step_plan::{PlanStep, StepPlan};
use crate::providers::{AssistantReply, ChatClient};
use crate::state::ConversationMessage;
use crate::tools::registry::ToolSpec;

const CORPUS_FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/corpus/apps/test0725_cli_profile_contract/fixtures/",
    "python-cli-plan-run-full.json"
);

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
        anyhow::bail!("verify-only plan should short-circuit before provider chat")
    }
}

#[test]
fn python_cli_src_package_plan_run_binds_full_probe_to_terminal_summaries() {
    let (_sandbox, dir) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
    write_src_cli_fixture(dir.path(), passing_src_cli());
    let cfg = cli_config(dir.path());
    let mut client = NoChatClient;

    let result = crate::planner::runner::run_step_plan(&mut client, &verify_plan(), &cfg).unwrap();

    assert_eq!(result, "plan-run complete: 1 steps");
    assert!(!dir.path().join(runtime::EVIDENCE_PATH).exists());
    let behavior: serde_json::Value = serde_json::from_slice(
        &std::fs::read(
            dir.path()
                .join(".commandagent/evidence/python-cli-behavior.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(behavior["status"], "pass");
    assert_eq!(behavior["ok"], true);
    assert_eq!(behavior["details"]["changed_by_input"], true);
    assert!(
        behavior["details"]["entrypoint"]
            .as_str()
            .unwrap()
            .ends_with("src/anvil_app/main.py")
    );

    let assurance: serde_json::Value = serde_json::from_slice(
        &std::fs::read(dir.path().join(".commandagent/evidence/cli-assurance.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(assurance["assurance"], "full");
    assert!(
        assurance["evidence"]["checks"]
            .as_object()
            .unwrap()
            .values()
            .all(|status| status == "pass"),
        "{assurance}"
    );
    let plan_final = latest_event(&cfg, "plan_final_contract");
    let expected: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(CORPUS_FIXTURE).unwrap()).unwrap();
    for key in [
        "profile",
        "runtime_acceptance_status",
        "final_acceptance_status",
        "release_gate_status",
        "assurance_level",
        "assurance_reason",
        "profile_behavior_probe_status",
    ] {
        assert_eq!(
            plan_final[key], expected["plan_final_contract"][key],
            "{key}"
        );
    }
    assert_eq!(
        plan_final["profile_behavior_probe_evidence_path"],
        ".commandagent/evidence/cli-assurance.json"
    );
    assert_eq!(
        latest_event(&cfg, "profile_behavior_probe")["status"],
        "pass"
    );

    let projection = crate::emit_direct_command_stop_with_status(
        &cfg,
        "--plan-run",
        &Ok(()),
        crate::DirectCommandStatus::Completed,
    );
    assert_eq!(projection.assurance_level, "full");
    assert_eq!(projection.final_acceptance, "full_success");
    crate::emit_run_stop(&cfg, &Ok(()));
    let run_stop = latest_event(&cfg, "run_stop");
    assert_eq!(run_stop["assurance_level"], "full");
    assert_eq!(run_stop["assurance_reason"], "");
    assert_eq!(run_stop["final_acceptance_status"], "full_success");
    let summary = std::fs::read_to_string(dir.path().join("summary.md")).unwrap();
    assert!(summary.contains("Assurance: full"), "{summary}");
    assert!(!summary.contains("cli_probe_not_run"), "{summary}");

    let headless = serde_json::from_str::<serde_json::Value>(&crate::headless_summary::render(
        &crate::headless_summary::Source::from_config(&cfg, None),
    ))
    .unwrap();
    assert_eq!(
        headless["assurance"],
        expected["headless_summary"]["assurance"]
    );
    assert_eq!(headless["verdict"], expected["headless_summary"]["verdict"]);
}

#[test]
fn python_cli_plan_run_failed_probe_cannot_earn_full_assurance() {
    let (_sandbox, dir) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
    write_cli_fixture(dir.path(), "print('value=7')\n");
    let cfg = cli_config(dir.path());
    let mut client = NoChatClient;

    let error = crate::planner::runner::run_step_plan(&mut client, &verify_plan(), &cfg)
        .unwrap_err()
        .to_string();

    assert!(error.contains("plan final contract failed"), "{error}");
    let assurance: runtime::CliCheckSummary =
        serde_json::from_slice(&std::fs::read(dir.path().join(runtime::EVIDENCE_PATH)).unwrap())
            .unwrap();
    assert_eq!(assurance.assurance, runtime::CliAssurance::Failed);
    let plan_final = latest_event(&cfg, "plan_final_contract");
    assert_eq!(plan_final["profile_behavior_probe_status"], "failed");
    assert_eq!(plan_final["runtime_acceptance_status"], "failed");
    assert_eq!(plan_final["release_gate_status"], "failed");
    assert_eq!(plan_final["final_acceptance_status"], "incomplete");
    assert_eq!(plan_final["assurance_level"], "failed");
    assert_ne!(plan_final["assurance_level"], "full");
}

fn write_cli_fixture(root: &Path, script: &str) {
    scaffold_src_cli(root);
    std::fs::create_dir_all(root.join("cli")).unwrap();
    std::fs::write(root.join("cli/main.py"), script).unwrap();
    std::fs::write(
        root.join("README.md"),
        "## Usage\n\n```console\n$ python3 cli/main.py sample.csv\nvalue=7\n```\n",
    )
    .unwrap();
}

fn write_src_cli_fixture(root: &Path, script: &str) {
    scaffold_src_cli(root);
    std::fs::write(root.join("src/anvil_app/main.py"), script).unwrap();
    std::fs::write(root.join("README.md"), SRC_CLI_README).unwrap();
}

fn scaffold_src_cli(root: &Path) {
    python_cli::complete_scaffold(
        root,
        &["pyproject.toml".into(), "src/anvil_app/main.py".into()],
    )
    .unwrap();
}

fn passing_src_cli() -> &'static str {
    "import argparse\nimport sys\n\nparser = argparse.ArgumentParser(prog='anvil-app')\nparser.add_argument('text', nargs='*')\nargs = parser.parse_args()\nvalue = ' '.join(args.text).strip() or sys.stdin.read().strip()\nprint(f'Hello, {value}!')\n"
}

const SRC_CLI_README: &str = "# anvil-app\n\n## Usage\n\n```console\n$ python3 src/anvil_app/main.py world\nHello, world!\n```\n";

fn verify_plan() -> StepPlan {
    StepPlan {
        goal: "Create a deterministic command line tool".to_string(),
        steps: vec![PlanStep {
            id: "verify-cli".to_string(),
            kind: "verify".to_string(),
            expected_result: "pass".to_string(),
            instruction: "Verify the completed Python CLI".to_string(),
            expected_paths: vec![
                "pyproject.toml".to_string(),
                "src/anvil_app/main.py".to_string(),
            ],
            verify: vec!["python3 -m compileall -q src".to_string()],
        }],
    }
}

fn cli_config(root: &Path) -> Config {
    let mut config = Config::from_cli(Cli::parse_from([
        "commandagent",
        "--cwd",
        root.to_str().unwrap(),
        "--profile",
        "python-cli",
    ]))
    .unwrap();
    let events = root.join("events.jsonl");
    if !events.exists() {
        std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
    }
    config.eval_events_path = Some(events);
    config
}

fn latest_event(config: &Config, event_name: &str) -> serde_json::Value {
    std::fs::read_to_string(config.eval_events_path.as_ref().unwrap())
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .rev()
        .find(|event| event["event"] == event_name)
        .unwrap_or_else(|| panic!("missing event {event_name}"))
}

#[test]
fn generic_profile_final_probe_emits_no_final_check_started() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("notes.txt"), "note\n").unwrap();
    let mut config = Config::from_cli(Cli::parse_from([
        "commandagent",
        "--cwd",
        dir.path().to_str().unwrap(),
        "--profile",
        "generic",
    ]))
    .unwrap();
    let events = dir.path().join("events.jsonl");
    config.eval_events_path = Some(events.clone());

    let report = super::run_profile_behavior_probe(
        &config,
        "generic",
        "Create notes",
        &[],
        &crate::planner::verify::VerificationReport::pass(),
    );

    assert_eq!(report.status, "pass");
    let text = std::fs::read_to_string(&events).unwrap_or_default();
    assert!(!text.contains("final_check_started"), "{text}");
}
