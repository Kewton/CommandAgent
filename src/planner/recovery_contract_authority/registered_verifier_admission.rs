//! Plan admission for check scripts already registered by an earlier phase (#1540).
//!
//! A later phase that proposes a write owner for a registered verifier check path
//! is returned to the planner within the existing attempt budget instead of
//! ending the run at registration. The registered producer and its check stay
//! unchanged; the refusal in `verifier_obligations::register` remains the last
//! guard when the budget is used up.

use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::planner::recovery_inspection::verifier_obligations::{FailureClass, failure};
use crate::planner::step_plan::{PlanStep, StepKind, StepPlan};

pub(crate) fn admit(
    config: &Config,
    phase: Option<&str>,
    plan: &StepPlan,
    attempt: usize,
) -> anyhow::Result<()> {
    if phase.is_none() || attempt >= 3 {
        return Ok(());
    }
    let Some(message) = conflict(config, plan)? else {
        return Ok(());
    };
    Err(failure(FailureClass::ProposalRepairable, message))
}

fn conflict(config: &Config, plan: &StepPlan) -> anyhow::Result<Option<String>> {
    if CompletionContract::configured_path_for_config(config)?.is_some() {
        return Ok(None);
    }
    let Some(contract) = load_for_handoff(config)? else {
        return Ok(None);
    };
    let profile = contract.profile.as_deref().unwrap_or_default();
    if !admits_generated_commands(profile) {
        return Ok(None);
    }
    let registered = provenance::verifier_steps(config);
    if registered.is_empty() {
        return Ok(None);
    }
    // Invalid command syntax stays owned by the existing lint retry path.
    let Ok(admitted) = verifier_obligations::admitted_commands(config, &contract, plan) else {
        return Ok(None);
    };
    let mut extended = contract.clone();
    extended.verify_commands.extend(admitted);
    let scripts = verifier_obligations::scripts(&extended.verify_commands);
    for step in &plan.steps {
        if step.step_kind() != StepKind::Implement {
            continue;
        }
        let mut normalized_paths = BTreeSet::new();
        let mut dangerous_path = false;
        for path in &step.expected_paths {
            match verifier_obligations::normalized(path) {
                Ok(path) => {
                    normalized_paths.insert(path);
                }
                Err(_) => dangerous_path = true,
            }
        }
        if dangerous_path {
            continue;
        }
        if !normalized_paths.iter().any(|path| scripts.contains(path)) {
            continue;
        }
        if registered.contains(step) {
            continue;
        }
        let Some(old) = registered
            .iter()
            .find(|old| verifier_obligations::overlaps(old, step))
        else {
            continue;
        };
        return Ok(Some(conflict_message(&contract, old, step)));
    }
    Ok(None)
}

fn conflict_message(contract: &CompletionContract, old: &PlanStep, proposed: &PlanStep) -> String {
    let old_paths: BTreeSet<String> = old
        .expected_paths
        .iter()
        .filter_map(|path| verifier_obligations::normalized(path).ok())
        .collect();
    let proposed_paths: BTreeSet<String> = proposed
        .expected_paths
        .iter()
        .filter_map(|path| verifier_obligations::normalized(path).ok())
        .collect();
    let paths: Vec<String> = old_paths.intersection(&proposed_paths).cloned().collect();
    let proposed_raw = proposed
        .expected_paths
        .iter()
        .filter(|path| {
            verifier_obligations::normalized(path)
                .ok()
                .is_some_and(|path| paths.contains(&path))
        })
        .cloned()
        .collect::<Vec<_>>();
    let mut reruns = contract
        .verify_commands
        .iter()
        .filter(|command| local_script_path(command).is_some_and(|path| paths.contains(&path)))
        .cloned()
        .collect::<Vec<_>>();
    if reruns.is_empty() {
        reruns = old.verify.clone();
    }
    format!(
        "registered verifier conflict: step \"{}\" proposes output(s) {} for registered check path(s) {} already created by registered step \"{}\". The registered check is kept unchanged and its admitted rerun command ({}) must still pass. This registered check path is excluded from \"keep all original outputs\"; steps unrelated to the conflict stay as they are. Do not create, overwrite or replace a registered check path; remove it from the proposed output paths, reuse the registered check by running its admitted rerun command in a standalone Verify step with no expected_paths, or put a new check in a new script path in its own Implement/pass step and run both the earlier check and the new check. Keep every other original requirement, output and expected result.",
        proposed.id,
        quoted(&proposed_raw),
        quoted(&paths),
        old.id,
        reruns.join("; "),
    )
}

fn quoted(paths: &[String]) -> String {
    paths
        .iter()
        .map(|path| format!("\"{path}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Prompt guidance shown to later phases (including the speculative prefetch):
/// the registered check paths and their admitted rerun commands.
pub(crate) fn guidance(config: &Config) -> String {
    let Ok(Some(contract)) = load_for_handoff(config) else {
        return String::new();
    };
    if CompletionContract::configured_path_for_config(config)
        .ok()
        .flatten()
        .is_some()
    {
        return String::new();
    }
    let registered = provenance::verifier_steps(config);
    if registered.is_empty() {
        return String::new();
    }
    let registered_paths: BTreeSet<String> = registered
        .iter()
        .flat_map(|step| step.expected_paths.iter())
        .filter_map(|path| verifier_obligations::normalized(path).ok())
        .collect();
    let mut commands_by_path: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for command in &contract.verify_commands {
        if let Some(path) = local_script_path(command)
            && registered_paths.contains(&path)
        {
            commands_by_path
                .entry(path)
                .or_default()
                .push(command.clone());
        }
    }
    if commands_by_path.is_empty() {
        return String::new();
    }
    let mut listing = String::new();
    for (path, commands) in commands_by_path {
        if !listing.is_empty() {
            listing.push('\n');
        }
        listing.push_str(&format!(
            "- check path: {path}; admitted rerun command: {}",
            commands.join("; ")
        ));
        let producers: BTreeSet<String> = registered
            .iter()
            .filter(|step| {
                step.expected_paths.iter().any(|candidate| {
                    verifier_obligations::normalized(candidate).ok().as_deref()
                        == Some(path.as_str())
                })
            })
            .map(|step| step.id.clone())
            .collect();
        if !producers.is_empty() {
            listing.push_str(&format!(
                "; registered step: {}",
                producers.into_iter().collect::<Vec<_>>().join(", ")
            ));
        }
    }
    crate::planner::plan_generation_guidance::registered_check_guidance(&listing)
}

pub(crate) fn append_phase_prompt(prompt: String, config: &Config) -> String {
    let guidance = guidance(config);
    if guidance.is_empty() {
        prompt
    } else {
        format!("{prompt}\n\n{guidance}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::planner::recovery_step_plan_binding::admission::{Admission, Decision};
    use crate::planner::step_plan::StepPlan;
    use clap::Parser;

    struct Scope {
        config: Config,
        _guard: RunAuthorityGuard,
    }

    impl Scope {
        fn new(root: &std::path::Path) -> Self {
            let mut config =
                Config::from_cli(crate::cli::Cli::parse_from(["commandagent", "--ux-demo"]))
                    .unwrap();
            config.workspace_root = root.to_path_buf();
            config.eval_events_path = Some(root.join(".commandagent/runs/issue1540/events.jsonl"));
            std::fs::create_dir_all(config.eval_events_path.as_ref().unwrap().parent().unwrap())
                .unwrap();
            config.profile = "generic".into();
            config.profile_explicit = true;
            config.offline = true;
            let guard = crate::planner::recovery_contract_authority::begin_run(&config);
            let path = generated_path(&config, ULTRA_RUN_CONTRACT);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let contract: CompletionContract = serde_json::from_value(json!({
                "profile": "generic",
                "goal": "Create a memo app",
                "verify_commands": [],
            }))
            .unwrap();
            std::fs::write(&path, serde_json::to_string(&contract).unwrap()).unwrap();
            record_generated_contract(&config, "ultra-plan-run", &path);
            Self {
                config,
                _guard: guard,
            }
        }
    }

    fn step(id: &str, kind: &str, paths: &[&str], verify: &[&str], instruction: &str) -> PlanStep {
        PlanStep {
            id: id.into(),
            kind: kind.into(),
            expected_result: "pass".into(),
            instruction: instruction.into(),
            expected_paths: paths.iter().map(|p| (*p).into()).collect(),
            verify: verify.iter().map(|c| (*c).into()).collect(),
        }
    }

    fn phase1() -> StepPlan {
        StepPlan {
            goal: "Create a memo app".into(),
            steps: vec![step(
                "create-smoke-check",
                "implement",
                &["smoke-check.js"],
                &["node smoke-check.js"],
                "Create the smoke check.",
            )],
        }
    }

    fn conflict_proposal(path: &str) -> StepPlan {
        StepPlan {
            goal: "Implement the memo logic".into(),
            steps: vec![step(
                "update-smoke-check",
                "implement",
                &[path],
                &["node smoke-check.js"],
                "Rewrite the smoke check with the memo assertions.",
            )],
        }
    }

    fn corrected_proposal() -> StepPlan {
        StepPlan {
            goal: "Implement the memo logic".into(),
            steps: vec![
                step(
                    "create-memo-check",
                    "implement",
                    &["memo-check.js"],
                    &["node memo-check.js"],
                    "Create a new check for the memo logic.",
                ),
                step(
                    "verify-both-checks",
                    "verify",
                    &[],
                    &["node smoke-check.js", "node memo-check.js"],
                    "Run both the registered and the new check.",
                ),
            ],
        }
    }

    fn check(
        config: &Config,
        admission: &mut Admission,
        plan: &StepPlan,
        attempt: usize,
    ) -> anyhow::Result<Decision> {
        let model = plan.clone();
        let mut host = plan.clone();
        admission.check(config, Some("phase-2"), &model, &mut host, attempt)
    }

    fn contract(config: &Config) -> CompletionContract {
        load_for_handoff(config).unwrap().unwrap()
    }

    fn registered_steps(config: &Config) -> Vec<PlanStep> {
        provenance::verifier_steps(config)
    }

    #[test]
    fn registered_conflict_is_repairable_and_names_path_and_both_steps() {
        let root = tempfile::tempdir().unwrap();
        let scope = Scope::new(root.path());
        verifier_obligations::register(&scope.config, &phase1()).unwrap();
        let mut admission = Admission::default();

        let Decision::Retry(feedback) = check(
            &scope.config,
            &mut admission,
            &conflict_proposal("smoke-check.js"),
            1,
        )
        .unwrap() else {
            panic!("conflicting proposal must be returned for correction");
        };
        for needle in [
            "registered verifier conflict",
            "smoke-check.js",
            "create-smoke-check",
            "update-smoke-check",
            "node smoke-check.js",
            "new script path",
            "excluded from \"keep all original outputs\"",
            "steps unrelated to the conflict stay as they are",
        ] {
            assert!(
                feedback.contains(needle),
                "{needle:?} missing from {feedback}"
            );
        }
        assert_eq!(registered_steps(&scope.config), phase1().steps);
    }

    #[test]
    fn mixed_app_and_registered_check_step_conflicts_without_freezing_its_path() {
        let root = tempfile::tempdir().unwrap();
        let scope = Scope::new(root.path());
        verifier_obligations::register(&scope.config, &phase1()).unwrap();
        let mut admission = Admission::default();
        let mixed = StepPlan {
            goal: "Implement the memo logic".into(),
            steps: vec![step(
                "update-app-and-smoke-check",
                "implement",
                &["script.js", "smoke-check.js"],
                &["node smoke-check.js"],
                "Update the app and rewrite the registered smoke check in one step.",
            )],
        };
        let Decision::Retry(feedback) = check(&scope.config, &mut admission, &mixed, 1).unwrap()
        else {
            panic!("mixed step with a registered check path must conflict");
        };
        for needle in [
            "registered verifier conflict",
            "smoke-check.js",
            "create-smoke-check",
            "update-app-and-smoke-check",
            "excluded from \"keep all original outputs\"",
            "steps unrelated to the conflict stay as they are",
        ] {
            assert!(
                feedback.contains(needle),
                "{needle:?} missing from {feedback}"
            );
        }
        let corrected = corrected_proposal();
        assert!(matches!(
            check(&scope.config, &mut admission, &corrected, 2).unwrap(),
            Decision::Ready(_)
        ));
        verifier_obligations::register(&scope.config, &corrected).unwrap();
        assert_eq!(registered_steps(&scope.config).len(), 2);
    }

    #[test]
    fn dangerous_path_step_stays_with_form_instead_of_conflict_retry() {
        let root = tempfile::tempdir().unwrap();
        let scope = Scope::new(root.path());
        verifier_obligations::register(&scope.config, &phase1()).unwrap();
        let mut admission = Admission::default();
        let dangerous = StepPlan {
            goal: "Implement the memo logic".into(),
            steps: vec![step(
                "update-outside-check",
                "implement",
                &["../escape.js", "smoke-check.js"],
                &["node smoke-check.js"],
                "Write outside the workspace.",
            )],
        };
        let error = match check(&scope.config, &mut admission, &dangerous, 1) {
            Err(error) => error,
            Ok(_) => panic!("dangerous path step must be rejected by form"),
        };
        let message = format!("{error:#}");
        assert!(
            !message.contains("registered verifier conflict"),
            "{message}"
        );
        assert!(message.contains("verifier plan admission"), "{message}");
    }

    #[test]
    fn normalized_alias_conflicts_with_registered_check_path() {
        let root = tempfile::tempdir().unwrap();
        let scope = Scope::new(root.path());
        verifier_obligations::register(&scope.config, &phase1()).unwrap();
        let mut admission = Admission::default();

        let Decision::Retry(feedback) = check(
            &scope.config,
            &mut admission,
            &conflict_proposal("./smoke-check.js"),
            1,
        )
        .unwrap() else {
            panic!("normalized alias must conflict");
        };
        assert!(feedback.contains("./smoke-check.js"), "{feedback}");
        assert!(feedback.contains("smoke-check.js"), "{feedback}");
        assert!(feedback.contains("create-smoke-check"), "{feedback}");
        assert!(feedback.contains("update-smoke-check"), "{feedback}");
    }

    #[test]
    fn exact_reuse_of_registered_producer_is_admitted() {
        let root = tempfile::tempdir().unwrap();
        let scope = Scope::new(root.path());
        let original = phase1();
        verifier_obligations::register(&scope.config, &original).unwrap();
        let mut admission = Admission::default();

        let reused = StepPlan {
            goal: "Implement the memo logic".into(),
            steps: original.steps.clone(),
        };
        assert!(matches!(
            check(&scope.config, &mut admission, &reused, 1).unwrap(),
            Decision::Ready(_)
        ));
    }

    #[test]
    fn standalone_rerun_of_registered_check_is_admitted() {
        let root = tempfile::tempdir().unwrap();
        let scope = Scope::new(root.path());
        verifier_obligations::register(&scope.config, &phase1()).unwrap();
        let mut admission = Admission::default();

        let rerun = StepPlan {
            goal: "Implement the memo logic".into(),
            steps: vec![step(
                "rerun-smoke-check",
                "verify",
                &[],
                &["node smoke-check.js"],
                "Rerun the registered smoke check.",
            )],
        };
        assert!(matches!(
            check(&scope.config, &mut admission, &rerun, 1).unwrap(),
            Decision::Ready(_)
        ));
    }

    #[test]
    fn corrected_distinct_producer_keeps_both_checks_after_a_retry() {
        let root = tempfile::tempdir().unwrap();
        let scope = Scope::new(root.path());
        verifier_obligations::register(&scope.config, &phase1()).unwrap();
        let before = contract(&scope.config);
        let mut admission = Admission::default();

        assert!(matches!(
            check(
                &scope.config,
                &mut admission,
                &conflict_proposal("smoke-check.js"),
                1
            )
            .unwrap(),
            Decision::Retry(_)
        ));
        let corrected = corrected_proposal();
        assert!(matches!(
            check(&scope.config, &mut admission, &corrected, 2).unwrap(),
            Decision::Ready(_)
        ));
        verifier_obligations::register(&scope.config, &corrected).unwrap();
        let after = contract(&scope.config);
        assert!(
            before
                .verify_commands
                .contains(&"node smoke-check.js".to_string())
        );
        assert!(
            !before
                .verify_commands
                .contains(&"node memo-check.js".to_string())
        );
        for command in ["node smoke-check.js", "node memo-check.js"] {
            assert!(
                after.verify_commands.contains(&command.to_string()),
                "{command}"
            );
        }
        let ids: Vec<String> = registered_steps(&scope.config)
            .into_iter()
            .map(|step| step.id)
            .collect();
        assert_eq!(ids, ["create-smoke-check", "create-memo-check"]);
    }

    #[test]
    fn repeated_conflict_ends_at_attempt_three_with_registered_producer_unchanged() {
        let root = tempfile::tempdir().unwrap();
        let scope = Scope::new(root.path());
        verifier_obligations::register(&scope.config, &phase1()).unwrap();
        let before = contract(&scope.config);
        let registered_before = registered_steps(&scope.config);
        let mut admission = Admission::default();
        let proposal = conflict_proposal("smoke-check.js");

        for attempt in 1..=3 {
            let decision = check(&scope.config, &mut admission, &proposal, attempt).unwrap();
            if attempt < 3 {
                assert!(matches!(decision, Decision::Retry(_)), "attempt {attempt}");
            } else {
                assert!(matches!(decision, Decision::Ready(_)), "attempt {attempt}");
            }
        }
        let error = verifier_obligations::register(&scope.config, &proposal).unwrap_err();
        assert!(
            error
                .downcast_ref::<verifier_obligations::VerifierObligationConflict>()
                .is_some()
        );
        assert_eq!(contract(&scope.config), before);
        assert_eq!(registered_steps(&scope.config), registered_before);
    }

    #[test]
    fn later_phase_guidance_lists_registered_paths_and_admitted_rerun_commands() {
        let root = tempfile::tempdir().unwrap();
        let scope = Scope::new(root.path());
        assert!(guidance(&scope.config).is_empty());
        verifier_obligations::register(&scope.config, &phase1()).unwrap();

        let text = append_phase_prompt("Phase prompt".into(), &scope.config);
        assert!(text.starts_with("Phase prompt"));
        for needle in [
            "smoke-check.js",
            "node smoke-check.js",
            "create-smoke-check",
            "do not create, overwrite or replace",
            "standalone Verify step",
            "path that is not yet used",
            "takes precedence over any general example in the instructions that names a check file to create",
        ] {
            assert!(text.contains(needle), "{needle:?} missing from {text}");
        }
    }
}
