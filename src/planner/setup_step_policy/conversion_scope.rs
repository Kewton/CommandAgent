//! A converted step may run only when its profile-owned checks still account
//! for every path the step already owns. A conversion that would keep only a
//! profile subset is refused so the original owner keeps the extra outputs.
use std::path::Path;

use crate::planner::step_plan::PlanStep;

use super::ProfileSetupChecks;

pub(super) fn owns_declared_paths(
    root: &Path,
    profile: &str,
    step: &PlanStep,
    checks: &ProfileSetupChecks,
) -> bool {
    if !super::profile_owns_declared_paths(root, profile, step) {
        return false;
    }
    if super::is_data_profile(profile) {
        // Data profile conversion replaces expected_paths with its manifest
        // checks; its behaviour is unchanged by this scope guard.
        return true;
    }
    step.expected_paths
        .iter()
        .all(|path| checks.expected_paths.contains(path))
}
