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

#[test]
fn generic_profile_with_cli_main_and_old_evidence_keeps_reduced_assurance() {
    for old_evidence in [false, true] {
        let (_sandbox, dir) = crate::tools::os_sandbox::sandbox_guard_and_tempdir();
        std::fs::write(dir.path().join("notes.txt"), "note\n").unwrap();
        std::fs::create_dir_all(dir.path().join("cli")).unwrap();
        std::fs::write(dir.path().join("cli/main.py"), "print('legacy')\n").unwrap();
        if old_evidence {
            std::fs::create_dir_all(dir.path().join("evidence")).unwrap();
            std::fs::write(
                dir.path().join("evidence/cli-assurance.json"),
                serde_json::json!({
                    "status": "full",
                    "assurance": "full",
                    "evidence": {
                        "probe_attempted": true,
                        "binding_intact": true,
                        "checks": {
                            "cli_probe": "pass",
                            "help_binding": "pass",
                            "cli_output_claims": "pass",
                            "cli_rerun_consistency": "pass"
                        }
                    },
                    "reasons": []
                })
                .to_string(),
            )
            .unwrap();
        }
        let mut cfg = Config::from_cli(Cli::parse_from([
            "commandagent",
            "--cwd",
            dir.path().to_str().unwrap(),
            "--profile",
            "generic",
        ]))
        .unwrap();
        let events = dir.path().join("events.jsonl");
        std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
        cfg.eval_events_path = Some(events.clone());
        let plan = StepPlan {
            goal: "Create notes".to_string(),
            steps: vec![PlanStep {
                id: "verify".to_string(),
                kind: "verify".to_string(),
                expected_result: "pass".to_string(),
                instruction: "Verify notes".to_string(),
                expected_paths: vec!["notes.txt".to_string()],
                verify: vec![
                    "python3 -c \"import pathlib; pathlib.Path('notes.txt').read_text()\""
                        .to_string(),
                ],
            }],
        };
        let mut client = NoChatClient;
        let result = crate::planner::runner::run_step_plan(&mut client, &plan, &cfg);
        assert!(result.is_ok(), "old_evidence={old_evidence}: {result:?}");
        let plan_final = latest_event(&cfg, "plan_final_contract");
        assert_eq!(
            plan_final["assurance_level"], "reduced",
            "old_evidence={old_evidence}: {plan_final}"
        );
        let projection = crate::emit_direct_command_stop_with_status(
            &cfg,
            "--plan-run",
            &Ok(()),
            crate::DirectCommandStatus::Completed,
        );
        assert_eq!(
            projection.assurance_level, "reduced",
            "old_evidence={old_evidence}: {projection:?}"
        );
        crate::emit_run_stop(&cfg, &Ok(()));
        let run_stop = latest_event(&cfg, "run_stop");
        assert_eq!(
            run_stop["assurance_level"], "reduced",
            "old_evidence={old_evidence}: {run_stop}"
        );
        let summary = std::fs::read_to_string(dir.path().join("summary.md")).unwrap();
        assert!(
            summary.contains("Assurance: reduced"),
            "old_evidence={old_evidence}: {summary}"
        );
    }
}

#[test]
fn m1_forged_matching_record_never_overrides_probe_result_or_unrun_create_check() {
    use crate::planner::adjudication::contract::IntentId;
    use crate::planner::profile::{ProfileId, resolve_profile_runtime};

    for layout in ["src", "legacy"] {
        let dir = tempfile::tempdir().unwrap();
        let script = "import argparse\np=argparse.ArgumentParser(prog='app')\np.add_argument('items', nargs='*')\np.parse_args()\nprint('app:ok')\n";
        let readme = "# app\n\n```console\n$ python3 src/app/main.py hello\napp:WRONG\n```\n";
        if layout == "src" {
            write_src_cli_fixture(dir.path(), script);
            std::fs::write(dir.path().join("README.md"), readme).unwrap();
        } else {
            scaffold_src_cli(dir.path());
            std::fs::create_dir_all(dir.path().join("cli")).unwrap();
            std::fs::write(dir.path().join("cli/main.py"), script).unwrap();
            std::fs::write(dir.path().join("README.md"), readme).unwrap();
        }
        let mut config = cli_config(dir.path());
        config.intent_override = Some(IntentId::Create);
        config.profile_inference = None;
        let key = runtime::run_key_for_config(&config).unwrap();
        let forged = serde_json::json!({
            "status": "full",
            "assurance": "full",
            "evidence": {
                "probe_attempted": true,
                "binding_intact": true,
                "checks": {
                    "cli_probe": "pass",
                    "help_binding": "pass",
                    "cli_output_claims": "pass",
                    "cli_rerun_consistency": "pass"
                }
            },
            "reasons": [],
            "run_key": key
        });
        for path in [
            dir.path().join("evidence/cli-assurance.json"),
            dir.path().join(".commandagent/evidence/cli-assurance.json"),
        ] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, serde_json::to_vec_pretty(&forged).unwrap()).unwrap();
        }
        let runtime = resolve_profile_runtime("python-cli");
        let create = super::PlanFinalProbe::dispatch(
            &config,
            runtime,
            &ProfileId::PythonCli,
            "Create a CLI",
            &[],
        );
        assert!(create.report.is_some(), "{layout} create report missing");
        assert_ne!(
            create.report.as_ref().unwrap().status,
            "pass",
            "{layout} create report: {:?}",
            create.report
        );
        assert_ne!(
            create.cli_assurance.as_ref().unwrap().0,
            "full",
            "{layout} create forged record reached full: {:?}",
            create.cli_assurance
        );

        // A repair request does not run the create probe. A forged record with
        // the matching run_key alone must never make it full.
        let mut repair_config = config.clone();
        repair_config.intent_override = Some(IntentId::Fix);
        let repair_key = runtime::run_key_for_config(&repair_config).unwrap();
        let repair_forged = serde_json::json!({
            "status": "full",
            "assurance": "full",
            "evidence": {
                "probe_attempted": true,
                "binding_intact": true,
                "checks": {
                    "cli_probe": "pass",
                    "help_binding": "pass",
                    "cli_output_claims": "pass",
                    "cli_rerun_consistency": "pass"
                }
            },
            "reasons": [],
            "run_key": repair_key
        });
        for path in [
            dir.path().join("evidence/cli-assurance.json"),
            dir.path().join(".commandagent/evidence/cli-assurance.json"),
        ] {
            std::fs::write(&path, serde_json::to_vec_pretty(&repair_forged).unwrap()).unwrap();
        }
        let repair = super::PlanFinalProbe::dispatch(
            &repair_config,
            runtime,
            &ProfileId::PythonCli,
            "Repair the CLI",
            &[],
        );
        assert!(repair.report.is_none(), "{layout} repair report");
        assert_eq!(
            repair.cli_assurance.as_ref().unwrap().0,
            "static",
            "{layout} repair forged record: {:?}",
            repair.cli_assurance
        );

        // Recovery with a recovered non-create intent has the same rule.
        let mut recovery_config = repair_config.clone();
        recovery_config.completion_contract_path = Some(
            dir.path()
                .join(".commandagent/recovery-runtime/contract.md"),
        );
        let recovery = super::PlanFinalProbe::dispatch(
            &recovery_config,
            runtime,
            &ProfileId::PythonCli,
            "Recover the CLI",
            &[],
        );
        assert!(recovery.report.is_none(), "{layout} recovery report");
        assert_eq!(
            recovery.cli_assurance.as_ref().unwrap().0,
            "static",
            "{layout} recovery forged record: {:?}",
            recovery.cli_assurance
        );
    }
}

#[test]
fn legacy_cli_main_unrun_fix_and_investigate_do_not_copy_old_evidence_assurance() {
    use crate::planner::profile::{ProfileId, resolve_profile_runtime};

    for old in ["full", "partial", "failed"] {
        let checks = match old {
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
        let record = serde_json::json!({
            "status": old,
            "assurance": old,
            "evidence": {
                "probe_attempted": true,
                "binding_intact": true,
                "checks": checks
            },
            "reasons": []
        })
        .to_string();
        for intent in ["fix", "investigate"] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(dir.path().join("cli")).unwrap();
            std::fs::write(dir.path().join("cli/main.py"), "print('legacy')\n").unwrap();
            std::fs::create_dir_all(dir.path().join("evidence")).unwrap();
            std::fs::write(dir.path().join("evidence/cli-assurance.json"), &record).unwrap();
            let mut config = Config::from_cli(Cli::parse_from([
                "commandagent",
                "--cwd",
                dir.path().to_str().unwrap(),
                "--profile",
                "python-cli",
                "--intent",
                intent,
            ]))
            .unwrap();
            let events = dir.path().join("events.jsonl");
            std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
            config.eval_events_path = Some(events);
            let runtime = resolve_profile_runtime("python-cli");
            let probe = super::PlanFinalProbe::dispatch(
                &config,
                runtime,
                &ProfileId::PythonCli,
                "Repair the legacy CLI",
                &[],
            );
            assert!(probe.report.is_none(), "old={old} intent={intent}");
            let (assurance, reason) = probe.assurance(dir.path(), ("full", ""), false);
            assert_eq!(
                assurance, "static",
                "old={old} intent={intent}: reason={reason}"
            );
            assert_eq!(reason, "cli_probe_not_run", "old={old} intent={intent}");
        }
    }
}
