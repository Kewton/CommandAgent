//! Host-owned verification binding for StepPlans inside a Recovery UltraPlan.

use serde_json::json;

use crate::config::Config;
use crate::minimal_loop::completion::CompletionContract;
use crate::planner::step_plan::{PlanStep, StepKind, StepPlan};

const INSPECTION_PHASE_ID: &str = "inspect-current-state";
const CONTRACT_VERIFY_STEP_ID: &str = "recovery-contract-verify";
pub(crate) mod admission;
pub(crate) mod formation_scope;
#[cfg(test)]
mod issue1504_tests;
#[cfg(test)]
mod issue466_tests;
#[cfg(test)]
mod issue817_tests;
#[cfg(test)]
mod issue831_tests;
mod literal_marker_formation;
pub(crate) mod package_owner_scope;
mod package_script_formation;
pub(crate) mod profile_augmentation;
pub(crate) mod profile_contract_reference;
mod reader_obligations;
mod verifier_formation;

pub(crate) fn bind_generated(
    config: &Config,
    phase_id: Option<&str>,
    step_plan: &mut StepPlan,
) -> anyhow::Result<bool> {
    let Some(phase_id) = phase_id else {
        return Ok(false);
    };
    if !crate::planner::recovery_inspection::has_origin(config)? {
        return Ok(false);
    }
    let mut bound = step_plan.clone();
    let changed = bind_contract(config, phase_id, &mut bound)?;
    *step_plan = bound;
    Ok(changed)
}

pub(crate) fn is_host_owned_final_success_step(
    config: &Config,
    phase_id: Option<&str>,
    step: &PlanStep,
) -> bool {
    phase_id.is_some_and(|phase_id| phase_id != INSPECTION_PHASE_ID)
        && step.id.starts_with(CONTRACT_VERIFY_STEP_ID)
        && step.step_kind() == StepKind::Verify
        && crate::planner::recovery_inspection::has_origin(config).unwrap_or(false)
}

fn bind_contract(
    config: &Config,
    phase_id: &str,
    step_plan: &mut StepPlan,
) -> anyhow::Result<bool> {
    let Some(contract) = CompletionContract::load_for_config(config)? else {
        return Ok(false);
    };
    if contract.verify_commands.is_empty() {
        return Ok(false);
    }

    let original_steps = step_plan.steps.clone();
    let original_commands = commands(&original_steps);
    let removed_step_ids = if phase_id == INSPECTION_PHASE_ID {
        let removed = bind_read_only_inspection(step_plan, &contract);
        if let Some(context) = crate::planner::recovery_inspection::load(config)? {
            let template = step_plan.steps[0].clone();
            step_plan.steps = inspection_instructions(&context.instruction)?
                .into_iter()
                .enumerate()
                .map(|(index, instruction)| {
                    let mut step = template.clone();
                    if index > 0 {
                        step.id = format!("inspect-recovery-state-{}", index + 1);
                    }
                    step.instruction = instruction;
                    step
                })
                .collect();
        }
        removed
    } else {
        let preserved = crate::planner::recovery_inspection::verifier_obligations::bind(
            config, &contract, step_plan,
        )?;
        let removed = bind_final_success_verification(step_plan, &contract);
        for original in preserved {
            if let Some(owner) = step_plan.steps.iter_mut().find(|s| s.id == original.id) {
                owner.verify = original.verify;
                owner.expected_result = original.expected_result;
            }
        }
        if let Some(context) = crate::planner::recovery_inspection::load(config)? {
            let final_step = step_plan
                .steps
                .last_mut()
                .expect("host final verification was appended");
            for original in &context.verifier_steps {
                for check in &original.verify {
                    if !final_step.verify.contains(check) {
                        final_step.verify.push(check.clone());
                    }
                }
                for path in &original.expected_paths {
                    if !final_step.expected_paths.contains(path) {
                        final_step.expected_paths.push(path.clone());
                    }
                }
            }
        }
        removed
    };
    let bound_commands = commands(&step_plan.steps);

    crate::eval_events::emit(
        config.eval_events_path.as_deref(),
        json!({
            "event": "recovery_step_plan_verify_commands_bound",
            "phase_id": phase_id,
            "binding_mode": if phase_id == INSPECTION_PHASE_ID {
                "read_only_inspection"
            } else {
                "completion_contract_final_success"
            },
            "binding_stage": "pre_lint",
            "source": "product_visible_completion_contract",
            "external_oracle_used": false,
            "original_step_count": original_steps.len(),
            "bound_step_count": step_plan.steps.len(),
            "original_verify_commands": original_commands,
            "bound_verify_commands": bound_commands,
            "registered_verify_commands": contract.verify_commands,
            "removed_step_ids": removed_step_ids,
        }),
    );
    Ok(true)
}

// Preserve diagnostic text rather than truncating it to pass StepPlan lint.
// Large contexts stay inside the existing instruction and step-count limits.
fn inspection_instructions(instruction: &str) -> anyhow::Result<Vec<String>> {
    let mut chunks = Vec::new();
    let mut chunk = String::new();
    for line in instruction.split_inclusive('\n') {
        if chunk.chars().count() + line.chars().count() > 2500 && !chunk.is_empty() {
            chunks.push(std::mem::take(&mut chunk));
        }
        for ch in line.chars() {
            if chunk.chars().count() == 2500 {
                chunks.push(std::mem::take(&mut chunk));
            }
            chunk.push(ch);
        }
    }
    if !chunk.is_empty() {
        chunks.push(chunk);
    }
    anyhow::ensure!(
        chunks.len() <= 12,
        "Recovery inspection exceeds the bounded StepPlan context capacity"
    );
    Ok(chunks)
}

fn bind_read_only_inspection(plan: &mut StepPlan, contract: &CompletionContract) -> Vec<String> {
    let removed = plan.steps.iter().map(|step| step.id.clone()).collect();
    let required = contract.required_paths.join(", ");
    plan.steps = vec![PlanStep {
        id: "inspect-recovery-state".to_string(),
        kind: "inspect".to_string(),
        expected_result: "pass".to_string(),
        instruction: format!(
            "Inspect only the current workspace-relative implementation paths required by the completion contract ({required}). Do not use absolute paths, .commandagent, or .anvil paths, and do not modify the workspace."
        ),
        expected_paths: Vec::new(),
        verify: Vec::new(),
    }];
    removed
}

fn bind_final_success_verification(
    plan: &mut StepPlan,
    contract: &CompletionContract,
) -> Vec<String> {
    let mut removed = Vec::new();
    plan.steps.retain_mut(|step| {
        if step.step_kind() == StepKind::Verify {
            removed.push(step.id.clone());
            return false;
        }
        step.expected_result = "pass".to_string();
        step.verify.clear();
        true
    });
    plan.steps.push(PlanStep {
        id: unique_contract_verify_id(&plan.steps),
        kind: "verify".to_string(),
        expected_result: "pass".to_string(),
        instruction: "Run the host-registered final-success checks after the Recovery changes."
            .to_string(),
        expected_paths: contract.required_paths.clone(),
        verify: contract.verify_commands.clone(),
    });
    removed
}

fn unique_contract_verify_id(steps: &[PlanStep]) -> String {
    if !steps.iter().any(|step| step.id == CONTRACT_VERIFY_STEP_ID) {
        return CONTRACT_VERIFY_STEP_ID.to_string();
    }
    let mut suffix = 2usize;
    loop {
        let candidate = format!("{CONTRACT_VERIFY_STEP_ID}-{suffix}");
        if !steps.iter().any(|step| step.id == candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

fn commands(steps: &[PlanStep]) -> Vec<String> {
    steps
        .iter()
        .flat_map(|step| step.verify.iter().cloned())
        .collect()
}

pub(crate) fn lint(
    config: &Config,
    plan: &StepPlan,
    phase: Option<&str>,
) -> crate::planner::lint::PlanLintReport {
    let mut report =
        crate::planner::lint::lint_plan_for_execution(plan, Some(&config.workspace_root));
    let checked = (|| -> anyhow::Result<()> {
        let Some(context) = crate::planner::recovery_inspection::load(config)? else {
            return Ok(());
        };
        if context.verifier_steps.is_empty() || phase == Some(INSPECTION_PHASE_ID) {
            return Ok(());
        }
        let contract = CompletionContract::load_for_config(config)?
            .ok_or_else(|| anyhow::anyhow!("Recovery verifier contract missing"))?;
        let mut rebound = plan.clone();
        crate::planner::recovery_inspection::verifier_obligations::bind(
            config,
            &contract,
            &mut rebound,
        )?;
        anyhow::ensure!(
            rebound == *plan,
            "Recovery verifier executing plan lost original requirements or producer binding"
        );
        let final_step = plan
            .steps
            .last()
            .ok_or_else(|| anyhow::anyhow!("Recovery final check missing"))?;
        anyhow::ensure!(
            final_step.step_kind() == StepKind::Verify
                && final_step.expected_result == "pass"
                && contract
                    .verify_commands
                    .iter()
                    .all(|c| final_step.verify.contains(c))
                && context.verifier_steps.iter().all(|s| s
                    .verify
                    .iter()
                    .all(|c| final_step.verify.contains(c))
                    && s.expected_paths
                        .iter()
                        .all(|p| final_step.expected_paths.contains(p))),
            "Recovery verifier executing plan lost original final verification"
        );
        Ok(())
    })();
    if let Err(error) = checked {
        report.push("recovery_verifier_binding", error.to_string());
    }
    report
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use clap::Parser;
    use sha2::{Digest, Sha256};

    use super::*;

    fn config(root: &Path) -> Config {
        let mut config =
            Config::from_cli(crate::cli::Cli::parse_from(["commandagent", "--ux-demo"])).unwrap();
        config.workspace_root = root.to_path_buf();
        config.eval_events_path = None;
        let contract = root.join("completion-contract.json");
        std::fs::write(
            &contract,
            r#"{"required_paths":["cli.py"],"verify_commands":["python3 cli.py 16","python3 -m pytest -q tests"],"profile":"cli"}"#,
        )
        .unwrap();
        config.completion_contract_path = Some(contract);
        config
    }

    fn step(id: &str, kind: &str, verify: &[&str]) -> PlanStep {
        PlanStep {
            id: id.to_string(),
            kind: kind.to_string(),
            expected_result: "fail".to_string(),
            instruction: id.to_string(),
            expected_paths: vec!["cli.py".to_string()],
            verify: verify.iter().map(|value| value.to_string()).collect(),
        }
    }

    #[test]
    fn recovery_inspection_is_read_only_and_does_not_run_failure_checks() {
        let root = tempfile::tempdir().unwrap();
        let config = config(root.path());
        let mut steps = StepPlan {
            goal: "inspect".to_string(),
            steps: vec![
                step("inspect-cli", "inspect", &[]),
                step("reproduce-failure", "verify", &["python3 cli.py 16"]),
                step("premature-repair", "implement", &[]),
            ],
        };

        bind_contract(&config, INSPECTION_PHASE_ID, &mut steps).unwrap();

        assert_eq!(steps.steps.len(), 1);
        assert_eq!(steps.steps[0].id, "inspect-recovery-state");
        assert!(steps.steps[0].verify.is_empty());
        assert!(steps.steps[0].expected_paths.is_empty());
        assert_eq!(steps.steps[0].expected_result, "pass");
        assert!(steps.steps[0].instruction.contains("workspace-relative"));
        assert!(steps.steps[0].instruction.contains("cli.py"));
    }

    #[test]
    fn recovery_repair_uses_only_the_complete_registered_command_set_at_the_end() {
        let root = tempfile::tempdir().unwrap();
        let config = config(root.path());
        let mut steps = StepPlan {
            goal: "repair".to_string(),
            steps: vec![
                step("inspect-cli", "inspect", &["cat cli.py"]),
                step("repair-cli", "implement", &["test $? -eq 2"]),
                step("model-verify", "verify", &["test $? -eq 0"]),
            ],
        };

        bind_contract(&config, "repair-unknown", &mut steps).unwrap();

        assert_eq!(steps.steps.len(), 3);
        assert_eq!(steps.steps[0].id, "inspect-cli");
        assert!(steps.steps[0].verify.is_empty());
        assert_eq!(steps.steps[1].id, "repair-cli");
        assert!(steps.steps[1].verify.is_empty());
        assert_eq!(steps.steps[2].id, CONTRACT_VERIFY_STEP_ID);
        assert_eq!(
            steps.steps[2].verify,
            ["python3 cli.py 16", "python3 -m pytest -q tests"]
        );
        assert!(
            steps
                .steps
                .iter()
                .all(|step| step.expected_result == "pass")
        );
    }

    #[test]
    fn generated_plan_without_recovery_origin_is_unchanged() {
        let root = tempfile::tempdir().unwrap();
        let config = config(root.path());
        let mut plan = StepPlan {
            goal: "repair".to_string(),
            steps: vec![step("model-verify", "verify", &["test $? -eq 0"])],
        };
        let original = plan.clone();

        assert!(!bind_generated(&config, Some("repair"), &mut plan).unwrap());

        assert_eq!(plan, original);
    }

    #[test]
    fn final_contract_step_is_identified_as_host_owned_only_inside_recovery() {
        let root = tempfile::tempdir().unwrap();
        let config = config(root.path());
        let step = PlanStep {
            id: CONTRACT_VERIFY_STEP_ID.to_string(),
            kind: "verify".to_string(),
            expected_result: "pass".to_string(),
            instruction: "verify".to_string(),
            expected_paths: vec!["cli.py".to_string()],
            verify: vec!["python3 cli.py 16".to_string()],
        };

        assert!(!is_host_owned_final_success_step(
            &config,
            Some("repair"),
            &step
        ));

        let runtime = root.path().join(".commandagent/recovery-runtime");
        std::fs::create_dir_all(&runtime).unwrap();
        let evidence = b"{}\n";
        std::fs::write(runtime.join("fix-origin-evidence.json"), evidence).unwrap();
        std::fs::write(
            runtime.join("fix-origin.json"),
            serde_json::to_vec(
                &crate::planner::recovery_contract_binding::RecoveryFixOrigin {
                    schema_version: "1".to_string(),
                    original_intent: "fix".to_string(),
                    contract_origin: crate::planner::fix_runtime::FIX_CONTRACT_ORIGIN.to_string(),
                    contract_version: crate::planner::adjudication::contract::FIX_CONTRACT_VERSION
                        .to_string(),
                    contract_ref: crate::planner::adjudication::contract::FIX_CONTRACT_REF
                        .to_string(),
                    fix_run_id: "test".to_string(),
                    evidence_path: ".commandagent/recovery-runtime/fix-origin-evidence.json"
                        .to_string(),
                    evidence_sha256: format!("{:x}", Sha256::digest(evidence)),
                    reproducer_command: "python3 cli.py 16".to_string(),
                },
            )
            .unwrap(),
        )
        .unwrap();

        assert!(is_host_owned_final_success_step(
            &config,
            Some("repair"),
            &step
        ));
        assert!(!is_host_owned_final_success_step(
            &config,
            Some(INSPECTION_PHASE_ID),
            &step
        ));
    }

    #[test]
    fn generated_recovery_plan_is_bound_before_lint_when_origin_exists() {
        let root = tempfile::tempdir().unwrap();
        let config = config(root.path());
        let runtime = root.path().join(".commandagent/recovery-runtime");
        std::fs::create_dir_all(&runtime).unwrap();
        let evidence = b"{}\n";
        std::fs::write(runtime.join("fix-origin-evidence.json"), evidence).unwrap();
        std::fs::write(
            runtime.join("fix-origin.json"),
            serde_json::to_vec(
                &crate::planner::recovery_contract_binding::RecoveryFixOrigin {
                    schema_version: "1".to_string(),
                    original_intent: "fix".to_string(),
                    contract_origin: crate::planner::fix_runtime::FIX_CONTRACT_ORIGIN.to_string(),
                    contract_version: crate::planner::adjudication::contract::FIX_CONTRACT_VERSION
                        .to_string(),
                    contract_ref: crate::planner::adjudication::contract::FIX_CONTRACT_REF
                        .to_string(),
                    fix_run_id: "a15-a2-test".to_string(),
                    evidence_path: ".commandagent/recovery-runtime/fix-origin-evidence.json"
                        .to_string(),
                    evidence_sha256: format!("{:x}", Sha256::digest(evidence)),
                    reproducer_command: "python3 cli.py 16".to_string(),
                },
            )
            .unwrap(),
        )
        .unwrap();
        let mut plan = StepPlan {
            goal: "repair".to_string(),
            steps: vec![step("model-verify", "verify", &[])],
        };

        assert!(bind_generated(&config, Some("repair-unknown"), &mut plan).unwrap());
        assert_eq!(plan.steps.last().unwrap().id, CONTRACT_VERIFY_STEP_ID);
        assert_eq!(
            plan.steps.last().unwrap().verify,
            ["python3 cli.py 16", "python3 -m pytest -q tests"]
        );
    }
}
