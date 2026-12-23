//! Shape a python-cli implementation plan before the host assigns guidance.
//!
//! The profile owns setup and verification for the implementation phase, so
//! every non-implement step is removed. A removed step can still carry a real
//! change or check: its required outputs, its non-profile checks and its
//! instruction are either carried by a suitable implement step or reported as
//! a loss that names the path, the step and the reason. The project setup path
//! is never dropped on file existence alone; an implement step keeps it when
//! the step declares a change to that file.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::json;

use crate::planner::profile::canonical_profile_name;
use crate::planner::profile_descriptor::PYTHON_CLI_PROFILE_ID;
use crate::planner::sanitizer::STEP_PLAN_INSTRUCTION_LINT_LIMIT_CHARS;
use crate::planner::step_plan::{ExpectedResult, PlanStep, StepKind, StepPlan};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShapingOwnerLoss {
    pub(crate) path: String,
    pub(crate) step_id: String,
    pub(crate) reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ShapingOutcome {
    pub(crate) changes: usize,
    pub(crate) losses: Vec<ShapingOwnerLoss>,
}

struct RemovedDuty {
    step_id: String,
    instruction: String,
    paths: Vec<String>,
    checks: Vec<String>,
    label: String,
}

pub(crate) fn shape_implementation_plan(
    plan: &mut StepPlan,
    root: &Path,
    profile: &str,
    create_intent: bool,
    eval_events_path: Option<&Path>,
) -> ShapingOutcome {
    if !create_intent
        || canonical_profile_name(profile) != PYTHON_CLI_PROFILE_ID
        || super::phase_role(&plan.goal) != Some(super::PhaseRole::Implementation)
    {
        return ShapingOutcome::default();
    }

    let original_step_count = plan.steps.len();
    let setup_paths = super::project_setup_paths(root, &plan.goal);
    let profile_verify = super::profile_verify_commands();

    let removed_steps = plan
        .steps
        .iter()
        .filter(|step| step.step_kind() != StepKind::Implement)
        .cloned()
        .collect::<Vec<_>>();
    plan.steps
        .retain(|step| step.step_kind() == StepKind::Implement);
    let removed_step_count = original_step_count.saturating_sub(plan.steps.len());

    let mut losses = Vec::new();
    let mut duties = Vec::new();
    let mut carried_paths = BTreeSet::new();
    for removed in &removed_steps {
        let non_profile_checks = removed
            .verify
            .iter()
            .filter(|command| !profile_verify.contains(command))
            .cloned()
            .collect::<Vec<_>>();
        let project_paths = removed
            .expected_paths
            .iter()
            .filter(|path| setup_paths.contains(path))
            .cloned()
            .collect::<Vec<_>>();
        let other_paths = removed
            .expected_paths
            .iter()
            .filter(|path| !setup_paths.contains(path))
            .cloned()
            .collect::<Vec<_>>();
        let project_change = removed.step_kind() != StepKind::Setup
            || !non_profile_checks.is_empty()
            || mentions_any_path(&removed.instruction, &project_paths);
        let mut paths = other_paths;
        if project_change {
            paths.extend(project_paths);
        }
        if paths.is_empty() && non_profile_checks.is_empty() {
            continue;
        }
        let label = paths
            .first()
            .cloned()
            .or_else(|| {
                non_profile_checks
                    .first()
                    .map(|command| check_path_label(command))
            })
            .unwrap_or_else(|| removed.id.clone());
        if removed.expected_result_kind() != ExpectedResult::Pass {
            losses.push(ShapingOwnerLoss {
                path: label,
                step_id: removed.id.clone(),
                reason: format!(
                    "expected_result {:?} cannot be carried to an implement step",
                    removed.expected_result
                ),
            });
            continue;
        }
        carried_paths.extend(paths.iter().cloned());
        duties.push(RemovedDuty {
            step_id: removed.id.clone(),
            instruction: removed.instruction.trim().to_string(),
            paths,
            checks: non_profile_checks,
            label,
        });
    }

    let declares_project_change = plan
        .steps
        .iter()
        .map(|step| step_declares_file_change(step, &setup_paths))
        .collect::<Vec<_>>();
    let mut cleared_verify_count = 0usize;
    for step in &mut plan.steps {
        if !step.verify.is_empty() {
            step.verify.clear();
            cleared_verify_count += 1;
        }
    }
    let mut removed_setup_path_count = 0usize;
    for (step, declares_change) in plan.steps.iter_mut().zip(declares_project_change) {
        let before = step.expected_paths.len();
        if !declares_change {
            step.expected_paths
                .retain(|path| !setup_paths.contains(path) || carried_paths.contains(path));
        }
        removed_setup_path_count += before.saturating_sub(step.expected_paths.len());
    }

    for duty in &duties {
        let mut targets = Vec::new();
        for path in &duty.paths {
            if let Some(index) = plan
                .steps
                .iter()
                .position(|step| step.expected_paths.contains(path))
            {
                targets.push(index);
                continue;
            }
            match suitable_step_index(&plan.steps, Some(path), None) {
                Some(index) => {
                    plan.steps[index].expected_paths.push(path.clone());
                    targets.push(index);
                }
                None => losses.push(ShapingOwnerLoss {
                    path: path.clone(),
                    step_id: duty.step_id.clone(),
                    reason: "no implement step remains to own the required output".to_string(),
                }),
            }
        }
        for command in &duty.checks {
            if let Some(index) = plan
                .steps
                .iter()
                .position(|step| step.verify.contains(command))
            {
                targets.push(index);
                continue;
            }
            match suitable_step_index(&plan.steps, None, Some(command)) {
                Some(index) => {
                    plan.steps[index].verify.push(command.clone());
                    targets.push(index);
                }
                None => losses.push(ShapingOwnerLoss {
                    path: check_path_label(command),
                    step_id: duty.step_id.clone(),
                    reason: format!(
                        "no implement step remains to run the required check `{command}`"
                    ),
                }),
            }
        }
        if duty.instruction.is_empty() {
            continue;
        }
        let target_index = targets
            .first()
            .copied()
            .or_else(|| suitable_step_index(&plan.steps, None, None));
        let Some(index) = target_index else {
            continue;
        };
        let target = &mut plan.steps[index];
        if target.instruction.contains(&duty.instruction) {
            continue;
        }
        let merged_chars = target.instruction.chars().count()
            + "\n\n".chars().count()
            + duty.instruction.chars().count();
        if merged_chars > STEP_PLAN_INSTRUCTION_LINT_LIMIT_CHARS {
            losses.push(ShapingOwnerLoss {
                path: duty.label.clone(),
                step_id: duty.step_id.clone(),
                reason: format!(
                    "combined instruction would exceed {STEP_PLAN_INSTRUCTION_LINT_LIMIT_CHARS} characters"
                ),
            });
            continue;
        }
        target.instruction.push_str("\n\n");
        target.instruction.push_str(&duty.instruction);
    }

    let required_paths = super::implementation_paths(root, &plan.goal);
    let injected_paths = required_paths
        .iter()
        .filter(|path| {
            !plan
                .steps
                .iter()
                .any(|step| step.expected_paths.contains(*path))
        })
        .cloned()
        .collect::<Vec<_>>();
    let injected_count = injected_paths.len();
    if let Some(target) = plan.steps.last_mut() {
        target.expected_paths.extend(injected_paths.iter().cloned());
    } else {
        for path in &injected_paths {
            let recorded = losses.iter().any(|loss| loss.path == *path);
            if recorded {
                continue;
            }
            let step_id = removed_steps
                .first()
                .map(|step| step.id.clone())
                .unwrap_or_else(|| "plan".to_string());
            losses.push(ShapingOwnerLoss {
                path: path.clone(),
                step_id,
                reason: "no implement step remains to own the required implementation output"
                    .to_string(),
            });
        }
    }

    let changes =
        removed_step_count + cleared_verify_count + removed_setup_path_count + injected_count;
    if changes > 0 {
        crate::eval_events::emit(
            eval_events_path,
            json!({
                "event": "python_cli_implementation_plan_canonicalized",
                "removed_non_implement_steps": removed_step_count,
                "cleared_model_verify_steps": cleared_verify_count,
                "removed_setup_paths": removed_setup_path_count,
                "injected_implementation_paths": injected_paths,
            }),
        );
    }
    ShapingOutcome { changes, losses }
}

fn step_declares_file_change(step: &PlanStep, setup_paths: &[String]) -> bool {
    if setup_paths.is_empty() {
        return false;
    }
    step.expected_result_kind() != ExpectedResult::Pass
        || mentions_any_path(&step.instruction, setup_paths)
        || step
            .verify
            .iter()
            .any(|command| mentions_any_path(command, setup_paths))
}

fn mentions_any_path(text: &str, paths: &[String]) -> bool {
    if paths.is_empty() {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    paths.iter().any(|path| {
        let normalized = path.replace('\\', "/").to_ascii_lowercase();
        !normalized.is_empty() && lower.contains(&normalized)
    })
}

fn suitable_step_index(
    steps: &[PlanStep],
    path: Option<&str>,
    command: Option<&str>,
) -> Option<usize> {
    if steps.is_empty() {
        return None;
    }
    if let Some(path) = path {
        if let Some(index) = steps
            .iter()
            .position(|step| step.expected_paths.iter().any(|owned| owned == path))
        {
            return Some(index);
        }
        let parent = parent_dir(path);
        if let Some(index) = steps.iter().position(|step| {
            step.expected_paths
                .iter()
                .any(|owned| parent_dir(owned) == parent)
        }) {
            return Some(index);
        }
    }
    if let Some(command) = command {
        let lower = command.to_ascii_lowercase();
        if let Some(index) = steps.iter().position(|step| {
            step.expected_paths
                .iter()
                .any(|owned| lower.contains(&owned.to_ascii_lowercase()))
        }) {
            return Some(index);
        }
    }
    Some(steps.len() - 1)
}

fn parent_dir(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    match normalized.rsplit_once('/') {
        Some((parent, _)) => parent.to_string(),
        None => String::new(),
    }
}

fn check_path_label(command: &str) -> String {
    let tokens = command
        .split_whitespace()
        .map(|token| {
            token
                .trim_matches(['"', '\'', '`', ';'])
                .trim_end_matches(['.', ','])
        })
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>();
    tokens
        .iter()
        .rev()
        .find(|token| token.contains('.') || token.contains('/'))
        .map(|token| (*token).to_string())
        .unwrap_or_else(|| command.to_string())
}
