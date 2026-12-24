//! Shape a python-cli implementation plan before the host assigns guidance.
//!
//! The profile owns verification for the implementation phase: Verify, Inspect
//! and Report steps are removed as before, and their checks stay with
//! cli-validation and final acceptance. Their removed commands are recorded as
//! added fields on the existing canonicalization event. A Setup step keeps its
//! change and output ownership: its instruction, outputs and checks move to a
//! suitable implement step, or the Setup step itself becomes an implement step
//! in its original position when the merged instruction would exceed the limit.
//! A step listing pyproject.toml is a declared change by that path alone; no
//! rule reads words from the text.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::json;

use crate::planner::lint::PlanLintReport;
use crate::planner::profile::canonical_profile_name;
use crate::planner::profile_descriptor::PYTHON_CLI_PROFILE_ID;
use crate::planner::sanitizer::STEP_PLAN_INSTRUCTION_LINT_LIMIT_CHARS;
use crate::planner::step_plan::{ExpectedResult, PlanStep, StepKind, StepPlan};

const VERIFICATION_ONLY_INSTRUCTION: &str =
    "Run the listed deterministic verification commands without changing files.";

pub(crate) const SHAPING_OWNER_LOSS_CATEGORY: &str = "shaping_owner_loss";

pub(crate) fn push_shaping_owner_loss(
    report: &mut PlanLintReport,
    step_id: &str,
    path: &str,
    reason: &str,
) {
    report.push(
        SHAPING_OWNER_LOSS_CATEGORY,
        format!(
            "step {step_id} lost required output {path} while shaping the python-cli implementation plan: {reason}"
        ),
    );
}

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

    let original_steps = plan.steps.clone();
    let original_first_step_id = original_steps
        .first()
        .map(|step| step.id.clone())
        .unwrap_or_else(|| "plan".to_string());
    let mut working = original_steps
        .into_iter()
        .map(Some)
        .collect::<Vec<Option<PlanStep>>>();

    let original_implement = implement_step_indices(&working);
    let mut cleared_verify_count = 0usize;
    for index in original_implement {
        if let Some(step) = working[index].as_mut()
            && !step.verify.is_empty()
        {
            step.verify.clear();
            cleared_verify_count += 1;
        }
    }

    let mut losses = Vec::new();
    let mut removed_checks = Vec::new();
    let mut removed_step_count = 0usize;

    for index in 0..working.len() {
        let Some(step) = working[index].clone() else {
            continue;
        };
        match step.step_kind() {
            StepKind::Implement => {}
            StepKind::Setup => {
                removed_step_count += 1;
                if step.expected_result_kind() != ExpectedResult::Pass {
                    losses.push(ShapingOwnerLoss {
                        path: setup_label(&step),
                        step_id: step.id.clone(),
                        reason: format!(
                            "expected_result {:?} cannot be carried to an implement step",
                            step.expected_result
                        ),
                    });
                    working[index] = None;
                    continue;
                }
                if step.expected_paths.is_empty() && step.verify.is_empty() {
                    losses.push(ShapingOwnerLoss {
                        path: "(no declared expected path)".to_string(),
                        step_id: step.id.clone(),
                        reason: "setup step has no owned output path or check and cannot be kept as a valid implement step".to_string(),
                    });
                    working[index] = None;
                    continue;
                }
                let target_index = setup_target_index(&working, &step);
                let fits = target_index.is_some_and(|target_index| {
                    working[target_index].as_ref().is_some_and(|target| {
                        instruction_merge_fits(&target.instruction, &step.instruction)
                    })
                });
                if let (Some(target_index), true) = (target_index, fits) {
                    let owned_paths = working
                        .iter()
                        .filter_map(|entry| entry.as_ref())
                        .filter(|step| step.step_kind() == StepKind::Implement)
                        .flat_map(|step| step.expected_paths.iter().cloned())
                        .collect::<BTreeSet<_>>();
                    let target = working[target_index]
                        .as_mut()
                        .expect("setup target is a present implement step");
                    for path in &step.expected_paths {
                        if !owned_paths.contains(path) && !target.expected_paths.contains(path) {
                            target.expected_paths.push(path.clone());
                        }
                    }
                    for command in &step.verify {
                        if !target.verify.contains(command) {
                            target.verify.push(command.clone());
                        }
                    }
                    let incoming =
                        mergeable_instruction_text(&target.instruction, &step.instruction)
                            .map(str::to_string);
                    if let Some(incoming) = incoming {
                        target.instruction.push_str("\n\n");
                        target.instruction.push_str(&incoming);
                    }
                    working[index] = None;
                } else if step.expected_paths.is_empty() {
                    losses.push(ShapingOwnerLoss {
                        path: setup_label(&step),
                        step_id: step.id.clone(),
                        reason: "setup step has no owned output path and its instruction cannot be merged into an implement step".to_string(),
                    });
                    working[index] = None;
                } else {
                    let mut converted = step;
                    converted.kind = "implement".to_string();
                    working[index] = Some(converted);
                }
            }
            StepKind::Verify | StepKind::Inspect | StepKind::Report | StepKind::Unknown(_) => {
                removed_step_count += 1;
                for command in &step.verify {
                    removed_checks.push(json!({
                        "command": command,
                        "step_id": step.id,
                        "reason": "non-implement step removed by python-cli shaping; the check stays with cli-validation and final acceptance",
                    }));
                }
                working[index] = None;
            }
        }
    }

    let mut steps = working.into_iter().flatten().collect::<Vec<_>>();
    let required_paths = super::implementation_paths(root, &plan.goal);
    let injected_paths = required_paths
        .iter()
        .filter(|path| !steps.iter().any(|step| step.expected_paths.contains(*path)))
        .cloned()
        .collect::<Vec<_>>();
    let injected_count = injected_paths.len();
    if let Some(target) = steps.last_mut() {
        target.expected_paths.extend(injected_paths.iter().cloned());
    } else {
        for path in &injected_paths {
            if losses.iter().any(|loss| loss.path == *path) {
                continue;
            }
            losses.push(ShapingOwnerLoss {
                path: path.clone(),
                step_id: original_first_step_id.clone(),
                reason: "no implement step remains to own the required implementation output"
                    .to_string(),
            });
        }
    }
    plan.steps = steps;

    let changes = removed_step_count + cleared_verify_count + injected_count;
    if changes > 0 {
        crate::eval_events::emit(
            eval_events_path,
            json!({
                "event": "python_cli_implementation_plan_canonicalized",
                "removed_non_implement_steps": removed_step_count,
                "cleared_model_verify_steps": cleared_verify_count,
                "removed_setup_paths": 0,
                "injected_implementation_paths": injected_paths,
                "removed_checks": removed_checks,
            }),
        );
    }
    ShapingOutcome { changes, losses }
}

fn implement_step_indices(steps: &[Option<PlanStep>]) -> Vec<usize> {
    steps
        .iter()
        .enumerate()
        .filter_map(|(index, step)| {
            step.as_ref()
                .is_some_and(|step| step.step_kind() == StepKind::Implement)
                .then_some(index)
        })
        .collect()
}

fn setup_target_index(steps: &[Option<PlanStep>], setup: &PlanStep) -> Option<usize> {
    let implement = implement_step_indices(steps);
    let last = *implement.last()?;
    for path in &setup.expected_paths {
        if let Some(index) = implement.iter().copied().find(|index| {
            steps[*index]
                .as_ref()
                .is_some_and(|step| step.expected_paths.contains(path))
        }) {
            return Some(index);
        }
    }
    if let Some(path) = setup.expected_paths.first() {
        let parent = parent_dir(path);
        if let Some(index) = implement.iter().copied().find(|index| {
            steps[*index].as_ref().is_some_and(|step| {
                step.expected_paths
                    .iter()
                    .any(|owned| parent_dir(owned) == parent)
            })
        }) {
            return Some(index);
        }
        return Some(last);
    }
    if let Some(command) = setup.verify.first() {
        let lower = command.to_ascii_lowercase();
        if let Some(index) = implement.iter().copied().find(|index| {
            steps[*index].as_ref().is_some_and(|step| {
                step.expected_paths
                    .iter()
                    .any(|owned| lower.contains(&owned.to_ascii_lowercase()))
            })
        }) {
            return Some(index);
        }
    }
    Some(last)
}

fn setup_label(step: &PlanStep) -> String {
    if let Some(path) = step.expected_paths.first() {
        return path.to_string();
    }
    if let Some(command) = step.verify.first() {
        return check_path_label(command);
    }
    "(no declared expected path)".to_string()
}

fn is_verification_only_instruction(instruction: &str) -> bool {
    instruction.trim() == VERIFICATION_ONLY_INSTRUCTION
}

fn mergeable_instruction_text<'a>(target: &str, incoming: &'a str) -> Option<&'a str> {
    let incoming = incoming.trim();
    if incoming.is_empty()
        || is_verification_only_instruction(incoming)
        || target.contains(incoming)
    {
        return None;
    }
    Some(incoming)
}

fn instruction_merge_fits(target: &str, incoming: &str) -> bool {
    mergeable_instruction_text(target, incoming).is_none_or(|incoming| {
        let merged = target.chars().count() + "\n\n".chars().count() + incoming.chars().count();
        merged <= STEP_PLAN_INSTRUCTION_LINT_LIMIT_CHARS
    })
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
