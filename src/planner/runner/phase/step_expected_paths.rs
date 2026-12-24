use std::collections::BTreeSet;

use crate::planner::step_plan::StepPlan;

pub(super) fn plan_expected_paths(plan: &StepPlan) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for path in plan
        .steps
        .iter()
        .flat_map(|step| step.expected_paths.iter())
    {
        if seen.insert(path.clone()) {
            out.push(path.clone());
        }
    }
    out
}
