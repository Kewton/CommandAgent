//! Surface the phase verify-command refusal inside the planner retry budget.
use crate::config::Config;
use crate::planner::lint::{PlanLintError, PlanLintReport};
use crate::planner::step_plan::{ExpectedResult, StepKind, StepPlan};

pub(crate) fn append_phase_verify_refusals(
    report: &mut PlanLintReport,
    plan: &StepPlan,
    config: &Config,
) {
    if !phase_admission_applies(config) {
        return;
    }
    for refusal in phase_verify_refusals(plan) {
        if !report
            .errors
            .iter()
            .any(|existing| same_rejection(existing, &refusal))
        {
            report.errors.push(refusal);
        }
    }
}

fn phase_admission_applies(config: &Config) -> bool {
    let Ok(Some(contract)) = crate::planner::recovery_contract_authority::load_for_handoff(config)
    else {
        return false;
    };
    if crate::planner::recovery_contract_authority::inline_admission::eligible(config, &contract)
        .unwrap_or(false)
    {
        return true;
    }
    if crate::minimal_loop::completion::CompletionContract::configured_path_for_config(config)
        .ok()
        .flatten()
        .is_some()
    {
        return false;
    }
    matches!(
        contract.profile.as_deref().unwrap_or_default(),
        crate::planner::profile_descriptor::NEXTJS_PROFILE_ID
            | crate::planner::profile_descriptor::GENERIC_PROFILE_ID
    )
}

fn phase_verify_refusals(plan: &StepPlan) -> Vec<PlanLintError> {
    let mut refusals = Vec::new();
    for step in &plan.steps {
        if step.expected_result_kind() != ExpectedResult::Pass
            || !matches!(step.step_kind(), StepKind::Implement | StepKind::Verify)
        {
            continue;
        }
        for (command_index, command) in step.verify.iter().enumerate() {
            if let Err(failure) = crate::planner::lint_rejection::lint_verify_command(
                &step.id,
                command_index,
                command,
            ) {
                refusals.push(PlanLintError {
                    category: "verify_policy".to_string(),
                    message: failure.message,
                    verify_rejection: Some(*failure.rejection),
                });
            }
        }
    }
    refusals
}

fn same_rejection(existing: &PlanLintError, refusal: &PlanLintError) -> bool {
    match (&existing.verify_rejection, &refusal.verify_rejection) {
        (Some(existing), Some(refusal)) => {
            existing.step_id == refusal.step_id
                && existing.original_command == refusal.original_command
        }
        _ => existing.message == refusal.message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::planner::step_plan::PlanStep;
    use crate::providers::{AssistantReply, ChatClient};
    use crate::state::ConversationMessage;
    use crate::tools::registry::ToolSpec;
    use clap::Parser;
    use std::collections::VecDeque;
    use std::path::Path;

    fn admission_report(plan: &StepPlan, config: &Config) -> PlanLintReport {
        let mut report =
            crate::planner::lint::lint_template_contract(plan, Some(&config.workspace_root));
        append_phase_verify_refusals(&mut report, plan, config);
        report
    }

    fn fixture_plan(name: &str) -> StepPlan {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/corpus/apps/issue1550-planner-setup-verify-admission")
            .join(name);
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    fn step(id: &str, kind: &str, verify: &[&str]) -> PlanStep {
        step_with_paths(id, kind, &["src/app/page.tsx"], verify)
    }

    fn step_with_paths(id: &str, kind: &str, paths: &[&str], verify: &[&str]) -> PlanStep {
        PlanStep {
            id: id.into(),
            kind: kind.into(),
            expected_result: "pass".into(),
            instruction: "Do the work.".into(),
            expected_paths: paths.iter().map(|path| (*path).into()).collect(),
            verify: verify.iter().map(|command| (*command).into()).collect(),
        }
    }

    fn verify_step(id: &str, verify: &[&str]) -> PlanStep {
        step_with_paths(id, "verify", &[], verify)
    }

    fn strong_corrected(goal: &str) -> StepPlan {
        StepPlan {
            goal: goal.into(),
            steps: vec![
                PlanStep {
                    id: "setup".into(),
                    kind: "setup".into(),
                    expected_result: "pass".into(),
                    instruction:
                        "Create package.json with next, react, and react-dom dependencies.".into(),
                    expected_paths: vec!["package.json".into()],
                    verify: Vec::new(),
                },
                PlanStep {
                    id: "page".into(),
                    kind: "implement".into(),
                    expected_result: "pass".into(),
                    instruction: "Create src/app/page.tsx for the Next.js app.".into(),
                    expected_paths: vec!["src/app/page.tsx".into()],
                    verify: Vec::new(),
                },
                PlanStep {
                    id: "build".into(),
                    kind: "verify".into(),
                    expected_result: "pass".into(),
                    instruction: "Run deterministic Next.js build verification.".into(),
                    expected_paths: Vec::new(),
                    verify: vec!["npm run build".into()],
                },
            ],
        }
    }

    fn config(root: &Path, profile: &str) -> Config {
        let mut config =
            Config::from_cli(crate::cli::Cli::parse_from(["commandagent", "--ux-demo"])).unwrap();
        config.workspace_root = root.to_path_buf();
        config.state_dir = root.join("state");
        let eval_events_path = root.join(".commandagent/runs/issue1550/events.jsonl");
        std::fs::create_dir_all(eval_events_path.parent().unwrap()).unwrap();
        config.eval_events_path = Some(eval_events_path);
        config.completion_contract_path = None;
        config.profile = profile.to_string();
        config.profile_explicit = true;
        config.offline = true;
        config.intent_override = Some(crate::planner::adjudication::contract::IntentId::Create);
        config
    }

    fn generated_contract_config(
        root: &Path,
        profile: &str,
        goal: &str,
    ) -> (
        Config,
        crate::planner::recovery_contract_authority::RunAuthorityGuard,
    ) {
        let config = config(root, profile);
        let authority = crate::planner::recovery_contract_authority::begin_run(&config);
        let path = crate::planner::completion_contract_path::generated_path(
            &config.workspace_root,
            config.eval_events_path.as_deref(),
            "completion-contract-ultra-plan-run.json",
        );
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let contract = serde_json::json!({
            "profile": profile,
            "goal": goal,
            "verify_commands": [],
        });
        std::fs::write(&path, serde_json::to_vec(&contract).unwrap()).unwrap();
        crate::planner::recovery_contract_authority::record_generated_contract(
            &config,
            "ultra-plan-run",
            &path,
        );
        (config, authority)
    }

    #[test]
    fn phase_verify_admission_reports_setup_refusal_with_reason_and_alternatives() {
        let plan = StepPlan {
            goal: "Implement the app".into(),
            steps: vec![
                step("implement-app", "implement", &["test -f src/app/page.tsx"]),
                step("verify-build-and-contract", "verify", &["npm install"]),
            ],
        };
        let before = plan.clone();
        let refusals = phase_verify_refusals(&plan);
        assert_eq!(refusals.len(), 1, "{refusals:?}");
        assert_eq!(refusals[0].category, "verify_policy");
        assert_eq!(
            refusals[0].message,
            "verify command may not perform setup or start a dev server; allowed alternatives: put dependency setup in a setup step, then verify with `npm run build` or `test -f relative/path`"
        );
        let rejection = refusals[0].verify_rejection.as_ref().unwrap();
        assert_eq!(rejection.step_id, "verify-build-and-contract");
        assert_eq!(rejection.original_command, "npm install");
        assert_eq!(rejection.violation_kind, "setup_or_dev_server");
        assert_eq!(plan.steps, before.steps);
    }

    #[test]
    fn phase_verify_admission_matches_phase_command_scope() {
        let plan = StepPlan {
            goal: "Implement the app".into(),
            steps: vec![
                step("setup-step", "setup", &["npm install"]),
                step("inspect-step", "inspect", &["npm install"]),
                step(
                    "implement-clean",
                    "implement",
                    &["npm run build", "test -f src/app/page.tsx"],
                ),
                step("implement-install", "implement", &["npm install"]),
                step("verify-install", "verify", &["npm install"]),
            ],
        };
        let refusals = phase_verify_refusals(&plan);
        assert_eq!(refusals.len(), 2, "{refusals:?}");
        let steps: Vec<&str> = refusals
            .iter()
            .map(|refusal| refusal.verify_rejection.as_ref().unwrap().step_id.as_str())
            .collect();
        assert_eq!(steps, ["implement-install", "verify-install"]);
    }

    #[test]
    fn phase_verify_admission_gate_matches_phase_admission() {
        let root = tempfile::tempdir().unwrap();
        let goal = "Implement the app";
        let invalid = StepPlan {
            goal: goal.into(),
            steps: vec![
                step("implement-app", "implement", &["test -f src/app/page.tsx"]),
                step("verify-build-and-contract", "verify", &["npm install"]),
            ],
        };

        let (nextjs, _guard) = generated_contract_config(root.path(), "nextjs", goal);
        let report = admission_report(&invalid, &nextjs);
        assert!(!report.is_pass(), "{report:?}");
        assert!(report.has_category("verify_policy"));
        assert!(report.primary_message().contains("allowed alternatives"));

        let (generic, _guard) = generated_contract_config(root.path(), "generic", goal);
        let report = admission_report(&invalid, &generic);
        assert!(report.has_category("verify_policy"), "{report:?}");

        let root = tempfile::tempdir().unwrap();
        let (mut configured, _guard) = generated_contract_config(root.path(), "nextjs", goal);
        let path = crate::planner::completion_contract_path::generated_path(
            &configured.workspace_root,
            configured.eval_events_path.as_deref(),
            "completion-contract-ultra-plan-run.json",
        );
        configured.completion_contract_path = Some(path);
        let report = admission_report(&invalid, &configured);
        assert!(
            report.is_pass(),
            "configured contract keeps runtime behavior: {report:?}"
        );
        assert!(
            crate::planner::lint::lint_template_contract(
                &invalid,
                Some(&configured.workspace_root)
            )
            .is_pass()
        );
    }

    #[test]
    fn setup_step_install_verify_is_not_refused() {
        let root = tempfile::tempdir().unwrap();
        let (nextjs, _guard) =
            generated_contract_config(root.path(), "nextjs", "Implement the app");
        let plan = StepPlan {
            goal: "Implement the app".into(),
            steps: vec![step("setup-app", "setup", &["npm install"])],
        };
        assert!(admission_report(&plan, &nextjs).is_pass());
    }

    #[test]
    fn phase_verify_admission_does_not_duplicate_existing_lint_rejection() {
        let root = tempfile::tempdir().unwrap();
        let (nextjs, _guard) =
            generated_contract_config(root.path(), "nextjs", "Implement the app");
        let plan = StepPlan {
            goal: "Implement the app".into(),
            steps: vec![step(
                "implement-app",
                "implement",
                &["npm run build | grep error"],
            )],
        };
        let report = admission_report(&plan, &nextjs);
        let verify_errors: Vec<_> = report
            .errors
            .iter()
            .filter(|error| error.category == "verify_policy")
            .collect();
        assert_eq!(verify_errors.len(), 1, "{report:?}");
        assert_eq!(
            verify_errors[0]
                .verify_rejection
                .as_ref()
                .unwrap()
                .original_command,
            "npm run build | grep error"
        );
    }

    struct Replay {
        replies: std::sync::Arc<std::sync::Mutex<VecDeque<String>>>,
        requests: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl Replay {
        fn new(replies: Vec<String>) -> Self {
            Self {
                replies: std::sync::Arc::new(std::sync::Mutex::new(replies.into())),
                requests: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            }
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl ChatClient for Replay {
        fn label(&self) -> &str {
            "issue1550-replay"
        }

        fn boxed_clone(&self) -> Box<dyn ChatClient> {
            Box::new(Self {
                replies: std::sync::Arc::clone(&self.replies),
                requests: std::sync::Arc::clone(&self.requests),
            })
        }

        fn chat(
            &mut self,
            _model: &str,
            messages: &[ConversationMessage],
            _tools: &[ToolSpec],
            _native_tools_enabled: bool,
        ) -> anyhow::Result<AssistantReply> {
            self.requests.lock().unwrap().push(
                messages
                    .iter()
                    .map(|message| message.content.as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            let reply = self
                .replies
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| anyhow::anyhow!("issue1550 replay exhausted"))?;
            Ok(AssistantReply::text(reply))
        }
    }

    #[test]
    fn driver_returns_reconstructed_setup_verify_refusal_and_accepts_corrected_plan() {
        let root = tempfile::tempdir().unwrap();
        let goal = "Phase id: core-implementation\nPhase task: Implement the Next.js ToDo app.";
        let (config, _guard) = generated_contract_config(root.path(), "nextjs", goal);
        let invalid = StepPlan {
            goal: goal.into(),
            steps: vec![
                step("implement-app", "implement", &["test -f src/app/page.tsx"]),
                verify_step("verify-build-and-contract", &["npm install"]),
            ],
        };
        let corrected = strong_corrected(goal);
        let mut replay = Replay::new(vec![
            serde_json::to_string(&invalid).unwrap(),
            serde_json::to_string(&corrected).unwrap(),
        ]);
        let result = crate::planner::runner::generate_step_plan_with_ui_for_phase(
            &mut replay,
            goal,
            &config,
            &crate::tui::NOOP_UI,
            Some("core-implementation"),
            false,
            false,
        );
        let requests = replay.requests();
        let plan = result.unwrap_or_else(|error| panic!("corrected plan must continue: {error:#}"));
        assert_eq!(requests.len(), 2);
        assert!(requests[1].contains(
            "verify command may not perform setup or start a dev server; allowed alternatives"
        ));
        assert!(requests[1].contains("npm install"));
        assert!(
            plan.steps
                .iter()
                .all(|step| !step.verify.contains(&"npm install".to_string()))
        );
        let events = std::fs::read_to_string(config.eval_events_path.as_ref().unwrap()).unwrap();
        assert!(
            events.contains("\"planner_stage\":\"verify_policy\""),
            "{events}"
        );
        assert!(events.contains("\"planner_error_kind\":\"verify_command_policy_error\""));
    }

    #[test]
    fn driver_exhausts_three_attempts_stopping_with_the_same_reason() {
        let root = tempfile::tempdir().unwrap();
        let goal = "Phase id: core-implementation\nPhase task: Implement the Next.js ToDo app.";
        let (config, _guard) = generated_contract_config(root.path(), "nextjs", goal);
        let invalid = StepPlan {
            goal: goal.into(),
            steps: vec![
                step("implement-app", "implement", &["test -f src/app/page.tsx"]),
                verify_step("verify-build-and-contract", &["npm install"]),
            ],
        };
        let reply = serde_json::to_string(&invalid).unwrap();
        let mut replay = Replay::new(vec![reply.clone(), reply.clone(), reply]);
        let error = crate::planner::runner::generate_step_plan_with_ui_for_phase(
            &mut replay,
            goal,
            &config,
            &crate::tui::NOOP_UI,
            Some("core-implementation"),
            false,
            false,
        )
        .expect_err("exhausted attempts must stop");
        assert_eq!(replay.requests().len(), 3);
        let text = format!("{error:#}");
        assert!(
            text.contains("verify command may not perform setup or start a dev server"),
            "{text}"
        );
        assert!(text.contains("allowed alternatives"), "{text}");
    }

    #[test]
    fn driver_nextjs_profile_refuses_reconstructed_plan_fixture_with_reason() {
        let root = tempfile::tempdir().unwrap();
        let goal = "Phase id: core-implementation\nPhase task: Implement the Next.js ToDo app.";
        let (config, _guard) = generated_contract_config(root.path(), "nextjs", goal);
        let plan = fixture_plan("reconstructed-attempt-2-plan.json");
        let reply = serde_json::to_string(&plan).unwrap();
        let mut replay = Replay::new(vec![reply.clone(), reply.clone(), reply]);
        let error = crate::planner::runner::generate_step_plan_with_ui_for_phase(
            &mut replay,
            goal,
            &config,
            &crate::tui::NOOP_UI,
            Some("core-implementation"),
            false,
            false,
        )
        .expect_err("the reconstructed nextjs refusal must stop after three attempts");
        assert_eq!(replay.requests().len(), 3);
        let text = format!("{error:#}");
        assert!(
            text.contains("verify command may not perform setup or start a dev server"),
            "{text}"
        );
        assert!(text.contains("allowed alternatives"), "{text}");
        let events = std::fs::read_to_string(config.eval_events_path.as_ref().unwrap()).unwrap();
        assert!(
            events.contains("\"planner_stage\":\"verify_policy\""),
            "{events}"
        );
        assert!(
            events.contains("\"original_command\":\"npm install\""),
            "{events}"
        );
        assert!(events.contains("\"step_id\":\"verify-build-and-contract\""));
    }
}
