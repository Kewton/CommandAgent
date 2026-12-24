#![cfg(test)]

use super::*;
use serde_json::json;

fn report_with_traceback_evidence(root: &Path) -> VerificationReport {
    let evidence_dir = root.join(".commandagent/evidence");
    std::fs::create_dir_all(&evidence_dir).unwrap();
    std::fs::write(
        evidence_dir.join("python-cli-behavior.json"),
        json!({
            "details": {
                "first_stderr": "Traceback (most recent call last):\n  File \"src/app/main.py\", line 12, in main\n    run()\nTypeError: unsupported operand type(s) for |: 'type' and 'NoneType'"
            },
            "reasons": ["python_cli_behavior_probe_failed:first_exit_code:Some(1)"],
            "status": "failed"
        })
        .to_string(),
    )
    .unwrap();
    let mut report = VerificationReport::pass();
    report.push_profile_failure(
        "python_cli_behavior_probe_failed:first_exit_code:Some(1)".to_string(),
    );
    report.push_profile_failure(
        "profile behavior evidence: .commandagent/evidence/python-cli-behavior.json".to_string(),
    );
    report
}

fn plan() -> UltraPlan {
    UltraPlan {
        goal: "Build a small CLI".to_string(),
        profile: "python-cli".to_string(),
        style: "default".to_string(),
        intent: "create".to_string(),
        phases: Vec::new(),
    }
}

#[test]
fn repair_prompts_and_saved_evidence_keep_the_last_traceback_line() {
    let dir = tempfile::tempdir().unwrap();
    let report = report_with_traceback_evidence(dir.path());
    let context = UltraRunContext::default();
    let expected_paths = ["pyproject.toml".to_string(), "src/app/main.py".to_string()];
    let line = "TypeError: unsupported operand type(s) for |: 'type' and 'NoneType'";

    for layout in [PromptLayout::Stable, PromptLayout::Legacy] {
        let prompt = final_acceptance_repair_prompt_with_events(
            dir.path(),
            layout,
            &plan(),
            &report,
            &context,
            "test_or_evidence",
            &expected_paths,
            &[],
            (1, 2),
            false,
            false,
            None,
        );
        assert!(
            prompt.contains("Profile behavior failure detail:"),
            "{prompt}"
        );
        assert!(prompt.contains(line), "{prompt}");
    }

    let evidence = final_acceptance_recovery_failure_evidence_with_context(
        dir.path(),
        "python-cli",
        "Build a small CLI",
        &report,
        "repair failed",
    );
    assert!(
        evidence
            .iter()
            .any(|item| item == &format!("profile behavior failure: {line}")),
        "{evidence:?}"
    );
}

#[test]
fn prompt_and_saved_evidence_use_only_the_failing_input_traceback() {
    let dir = tempfile::tempdir().unwrap();
    let evidence_dir = dir.path().join(".commandagent/evidence");
    std::fs::create_dir_all(&evidence_dir).unwrap();
    std::fs::write(
        evidence_dir.join("python-cli-behavior.json"),
        json!({
            "details": {
                "first_exit_code": 0,
                "first_stderr": "Warning: input one printed a deprecation notice\n",
                "second_exit_code": 1,
                "second_stderr": "Traceback (most recent call last):\n  File \"src/app/main.py\", line 7\n    run()\nTypeError: second input failed"
            },
            "reasons": ["python_cli_behavior_probe_failed:second_exit_code:Some(1)"],
            "status": "failed"
        })
        .to_string(),
    )
    .unwrap();
    let mut report = VerificationReport::pass();
    report.push_profile_failure(
        "python_cli_behavior_probe_failed:second_exit_code:Some(1)".to_string(),
    );
    report.push_profile_failure(
        "profile behavior evidence: .commandagent/evidence/python-cli-behavior.json".to_string(),
    );

    for layout in [PromptLayout::Stable, PromptLayout::Legacy] {
        let prompt = final_acceptance_repair_prompt_with_events(
            dir.path(),
            layout,
            &plan(),
            &report,
            &UltraRunContext::default(),
            "test_or_evidence",
            &[],
            &[],
            (1, 2),
            false,
            false,
            None,
        );
        assert!(
            prompt.contains("TypeError: second input failed"),
            "{prompt}"
        );
        assert!(!prompt.contains("deprecation notice"), "{prompt}");
    }
    let evidence = final_acceptance_recovery_failure_evidence_with_context(
        dir.path(),
        "python-cli",
        "Build a small CLI",
        &report,
        "repair failed",
    );
    assert!(
        evidence
            .iter()
            .any(|line| line == "profile behavior failure: TypeError: second input failed"),
        "{evidence:?}"
    );
    assert!(
        evidence
            .iter()
            .all(|line| !line.contains("deprecation notice")),
        "{evidence:?}"
    );
}

#[test]
fn repair_failure_evidence_redacts_and_bounds_the_traceback_line() {
    let dir = tempfile::tempdir().unwrap();
    let evidence_dir = dir.path().join(".commandagent/evidence");
    std::fs::create_dir_all(&evidence_dir).unwrap();
    let long = "x".repeat(900);
    std::fs::write(
        evidence_dir.join("python-cli-behavior.json"),
        json!({
            "details": {
                "first_exit_code": 1,
                "first_stderr": format!(
                    "Traceback (most recent call last):\nTypeError: boom sk-live-secret {long}"
                )
            }
        })
        .to_string(),
    )
    .unwrap();
    let mut report = VerificationReport::pass();
    report.push_profile_failure(
        "python_cli_behavior_probe_failed:first_exit_code:Some(1)".to_string(),
    );
    report.push_profile_failure(
        "profile behavior evidence: .commandagent/evidence/python-cli-behavior.json".to_string(),
    );

    let evidence = final_acceptance_recovery_failure_evidence_for_plan(
        dir.path(),
        &plan(),
        &report,
        "repair failed",
    );
    let marker = crate::sensitive_data::active_marker();
    let line = evidence
        .iter()
        .find(|item| item.starts_with("profile behavior failure: "))
        .expect("a traceback failure line");
    assert!(line.contains(&marker), "{line}");
    assert!(!line.contains("sk-live-secret"), "{line}");
    assert!(!line.contains(&long), "{line}");
    assert!(
        line.chars().count() <= 540,
        "bounded line too long: {}",
        line.chars().count()
    );
}

#[test]
fn profile_behavior_detail_is_absent_without_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let report = VerificationReport::pass();
    let context = UltraRunContext::default();
    let prompt = final_acceptance_repair_prompt_with_events(
        dir.path(),
        PromptLayout::Stable,
        &plan(),
        &report,
        &context,
        "test_or_evidence",
        &[],
        &[],
        (1, 2),
        false,
        false,
        None,
    );
    assert!(
        !prompt.contains("Profile behavior failure detail:"),
        "{prompt}"
    );
    assert!(
        final_acceptance_recovery_failure_evidence_with_context(
            dir.path(),
            "python-cli",
            "Build a small CLI",
            &report,
            "repair failed",
        )
        .iter()
        .all(|item| !item.starts_with("profile behavior failure:"))
    );
}
