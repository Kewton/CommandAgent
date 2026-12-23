#![cfg(test)]

use clap::Parser;

use super::*;
use crate::config::Config;

#[test]
fn repair_expected_paths_use_the_resolved_program_and_ignore_phase_examples() {
    let dir = tempfile::tempdir().unwrap();
    let mut config =
        Config::from_cli(crate::cli::Cli::parse_from(["commandagent", "--ux-demo"])).unwrap();
    config.workspace_root = dir.path().to_path_buf();
    config.profile = "python-cli".to_string();
    config.completion_contract_path = None;
    config.eval_events_path = None;
    let goal = "Original ultra goal: --pattern で行を絞り込む CLI コマンドを作ってください\n\
Profile: python-cli\n\
Style: default\n\
Intent: create\n\
Phase id: cli-scaffold\n\
Phase task: Create pyproject.toml for this goal. Derive <package> from an explicit requested Python filename (for example greet.py becomes src/greet/main.py); otherwise preserve the existing project identity or use src/app/main.py.";
    let plan = UltraPlan {
        goal: goal.to_string(),
        profile: "python-cli".to_string(),
        style: "default".to_string(),
        intent: "create".to_string(),
        phases: Vec::new(),
    };
    let report = VerificationReport::pass();
    let expected = final_acceptance_repair_expected_paths(&plan, &config, &report).unwrap();
    assert_eq!(
        expected,
        ["pyproject.toml", "src/app/main.py"],
        "{expected:?}"
    );
}
