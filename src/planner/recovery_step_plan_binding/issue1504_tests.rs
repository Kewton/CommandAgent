use super::*;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::planner::profile_descriptor::NEXTJS_PROFILE_ID;
use crate::planner::step_plan::{PlanStep, repair_generated_step_plan_contract};
use crate::providers::{AssistantReply, ChatClient};
use crate::state::ConversationMessage;
use crate::tools::registry::ToolSpec;
use clap::Parser;

const CORPUS: &str = "tests/corpus/apps/issue1504-preset-conversion-owner-loss";
const PACKAGE_PATHS: [&str; 3] = ["package.json", "postcss.config.js", "tailwind.config.ts"];

fn recorded(attempt: usize) -> serde_json::Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(CORPUS)
        .join(format!("recorded/admission-attempt-{attempt}.json"));
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn recorded_model_proposal(attempt: usize) -> StepPlan {
    serde_json::from_value(recorded(attempt)["model_proposal"].clone()).unwrap()
}

fn nextjs_workspace(root: &Path) -> Config {
    std::fs::write(
        root.join("package.json"),
        r#"{"name":"issue1504","private":true,"scripts":{"dev":"next dev -p 3011","start":"next start -p 3011","build":"next build"},"dependencies":{"next":"15.5.20","react":"19.1.0","react-dom":"19.1.0"},"devDependencies":{"typescript":"5.9.0","tailwindcss":"4.1.0","postcss":"8.5.0","autoprefixer":"10.4.0"}}"#,
    )
    .unwrap();
    std::fs::create_dir_all(root.join("node_modules")).unwrap();
    std::fs::create_dir_all(root.join("src/app")).unwrap();
    std::fs::write(
        root.join("src/app/page.tsx"),
        "export default function Page() { return null; }",
    )
    .unwrap();
    std::fs::write(
        root.join("src/app/layout.tsx"),
        "export default function Layout({children}) { return children; }",
    )
    .unwrap();
    for path in ["postcss.config.js", "tailwind.config.ts", "tsconfig.json"] {
        std::fs::write(root.join(path), "module.exports = {};").unwrap();
    }
    let mut config =
        Config::from_cli(crate::cli::Cli::parse_from(["commandagent", "--ux-demo"])).unwrap();
    config.workspace_root = root.to_path_buf();
    config.profile = NEXTJS_PROFILE_ID.into();
    config.profile_explicit = true;
    config.offline = true;
    config.yes = true;
    config.max_iterations = 4;
    config.eval_events_path = Some(root.join(".commandagent/runs/issue1504/events.jsonl"));
    std::fs::create_dir_all(config.eval_events_path.as_ref().unwrap().parent().unwrap()).unwrap();
    config
}

fn step(id: &str, kind: &str, paths: &[&str]) -> PlanStep {
    PlanStep {
        id: id.into(),
        kind: kind.into(),
        expected_result: "pass".into(),
        instruction: format!("Own {id}."),
        expected_paths: paths.iter().map(|path| (*path).into()).collect(),
        verify: Vec::new(),
    }
}

fn by_id<'a>(plan: &'a StepPlan, id: &str) -> &'a PlanStep {
    plan.steps.iter().find(|step| step.id == id).unwrap()
}

#[derive(Clone, Default)]
struct Replay {
    replies: Arc<Mutex<VecDeque<AssistantReply>>>,
    requests: Arc<Mutex<Vec<Vec<ConversationMessage>>>>,
}

impl Replay {
    fn new(replies: Vec<AssistantReply>) -> Self {
        Self {
            replies: Arc::new(Mutex::new(replies.into())),
            ..Default::default()
        }
    }
}

impl ChatClient for Replay {
    fn label(&self) -> &str {
        "issue1504-replay"
    }
    fn boxed_clone(&self) -> Box<dyn ChatClient> {
        Box::new(self.clone())
    }
    fn supports_native_tools(&self, _: &str) -> bool {
        true
    }
    fn chat(
        &mut self,
        _: &str,
        messages: &[ConversationMessage],
        _: &[ToolSpec],
        _: bool,
    ) -> anyhow::Result<AssistantReply> {
        self.requests.lock().unwrap().push(messages.to_vec());
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("issue1504 replay exhausted"))
    }
}

fn proposal(plan: &StepPlan) -> AssistantReply {
    AssistantReply::text(serde_json::to_string(plan).unwrap())
}

fn events(config: &Config) -> Vec<serde_json::Value> {
    std::fs::read_to_string(config.eval_events_path.as_ref().unwrap())
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn admissions(config: &Config) -> Vec<serde_json::Value> {
    events(config)
        .into_iter()
        .filter(|event| event["event"] == "recovery_verifier_plan_admission")
        .collect()
}

fn replay(attempts: &[usize]) -> anyhow::Result<(StepPlan, usize, Config, tempfile::TempDir)> {
    let root = tempfile::tempdir().unwrap();
    let config = nextjs_workspace(root.path());
    let goal = recorded_model_proposal(attempts[0]).goal;
    let replies = attempts
        .iter()
        .map(|attempt| proposal(&recorded_model_proposal(*attempt)))
        .collect();
    let mut client = Replay::new(replies);
    let plan = crate::planner::runner::generate_step_plan_with_ui_for_phase(
        &mut client,
        &goal,
        &config,
        &crate::tui::NOOP_UI,
        Some("contract-wiring"),
        true,
        false,
    )?;
    let requests = client.requests.lock().unwrap().len();
    Ok((plan, requests, config, root))
}

#[test]
fn issue1504_manifest_pins_the_recorded_fixture() {
    use sha2::{Digest, Sha256};

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(CORPUS);
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("source-manifest.json")).unwrap()).unwrap();
    let digests = manifest["fixture_sha256"].as_object().unwrap();
    assert_eq!(digests.len(), 2);
    for (name, digest) in digests {
        let bytes = std::fs::read(root.join(name)).unwrap();
        assert_eq!(
            format!("{:x}", Sha256::digest(&bytes)),
            digest.as_str().unwrap(),
            "{name}"
        );
    }
}

#[test]
fn issue1504_recorded_fixture_pins_the_model_owned_paths() {
    let second = recorded_model_proposal(2);
    let third = recorded_model_proposal(3);
    assert_eq!(
        by_id(&second, "setup-toolchain").expected_paths,
        PACKAGE_PATHS
    );
    assert_eq!(by_id(&second, "setup-toolchain").kind, "setup");
    assert_eq!(
        by_id(&third, "setup-toolchain").expected_paths,
        PACKAGE_PATHS
    );

    let second_host: StepPlan =
        serde_json::from_value(recorded(2)["host_augmented_proposal"].clone()).unwrap();
    assert_eq!(by_id(&second_host, "setup-toolchain").kind, "verify");
    assert_eq!(
        by_id(&second_host, "setup-toolchain").expected_paths,
        PACKAGE_PATHS
    );
    let third_host: StepPlan =
        serde_json::from_value(recorded(3)["host_augmented_proposal"].clone()).unwrap();
    assert_eq!(by_id(&third_host, "setup-toolchain").kind, "verify");
    assert_eq!(
        by_id(&third_host, "setup-toolchain").expected_paths,
        ["package.json"]
    );
    assert!(
        recorded(3)["reason"]
            .as_str()
            .unwrap()
            .contains("formation dropped original required output owner postcss.config.js")
    );
}

#[test]
fn issue1504_recorded_proposals_are_admitted_after_the_conversion_scope_fix() {
    for attempts in [vec![2usize], vec![3usize], vec![2, 3, 3]] {
        let (plan, requests, config, _root) = replay(&attempts).unwrap_or_else(|error| {
            panic!("{attempts:?} was not admitted: {error}");
        });
        assert_eq!(requests, 1, "{attempts:?}");
        assert_eq!(admissions(&config), Vec::<serde_json::Value>::new());
        let owner = by_id(&plan, "setup-toolchain");
        let converted = events(&config).into_iter().any(|event| {
            event["event"] == "preset_step_converted" && event["step_id"] == "setup-toolchain"
        });
        if attempts.first() == Some(&2) {
            // The recorded second proposal owns all three paths and keeps them
            // because a conversion that only owns package.json is refused.
            assert_eq!(owner.kind, "setup");
            assert_eq!(owner.expected_paths, PACKAGE_PATHS);
            assert!(!converted);
        }
        if attempts == [3] {
            assert_eq!(owner.expected_paths, ["package.json"]);
        }
    }
}

#[test]
fn issue1504_package_only_step_is_still_converted() {
    let root = tempfile::tempdir().unwrap();
    let config = nextjs_workspace(root.path());
    let mut plan = StepPlan {
        goal: "Build a Next.js app".into(),
        steps: vec![step("setup-scripts", "setup", &["package.json"])],
    };
    let converted = crate::planner::setup_step_policy::convert_preset_phase_setup_steps(
        &mut plan,
        &config.workspace_root,
        NEXTJS_PROFILE_ID,
        "Build a Next.js app",
        Some(("contract-wiring", false)),
        true,
        config.eval_events_path.as_deref(),
    );
    assert_eq!(converted, 1);
    assert_eq!(plan.steps[0].kind, "verify");
    assert_eq!(plan.steps[0].expected_paths, ["package.json"]);
    assert!(events(&config).iter().any(|event| {
        event["event"] == "preset_step_converted"
            && event["step_id"] == "setup-scripts"
            && event["ownership"] == "package_manifest"
    }));
}

#[test]
fn issue1504_step_owning_extra_paths_is_not_converted() {
    let root = tempfile::tempdir().unwrap();
    let config = nextjs_workspace(root.path());
    let original = step("setup-toolchain", "setup", &PACKAGE_PATHS);
    let mut plan = StepPlan {
        goal: "Build a Next.js app".into(),
        steps: vec![original.clone()],
    };
    let converted = crate::planner::setup_step_policy::convert_preset_phase_setup_steps(
        &mut plan,
        &config.workspace_root,
        NEXTJS_PROFILE_ID,
        "Build a Next.js app",
        Some(("contract-wiring", false)),
        true,
        config.eval_events_path.as_deref(),
    );
    assert_eq!(converted, 0);
    assert_eq!(plan.steps[0], original);
    assert!(
        !events(&config)
            .iter()
            .any(|event| event["event"] == "preset_step_converted")
    );
}

#[test]
fn issue1504_profile_does_not_add_a_second_package_json_owner() {
    let root = tempfile::tempdir().unwrap();
    let config = nextjs_workspace(root.path());
    let mut plan = StepPlan {
        goal: "Create the app (scaffold).".into(),
        steps: vec![
            step("setup-toolchain", "setup", &PACKAGE_PATHS),
            step("implement-route-ui", "implement", &["src/app/page.tsx"]),
        ],
    };
    crate::planner::recovery_step_plan_binding::profile_augmentation::strengthen_step_plan_for_profile(
        &mut plan,
        &config,
    )
    .unwrap();
    let owners: Vec<_> = plan
        .steps
        .iter()
        .filter(|step| {
            matches!(step.step_kind(), StepKind::Setup | StepKind::Implement)
                && step
                    .expected_paths
                    .iter()
                    .any(|path| path == "package.json")
        })
        .map(|step| step.id.clone())
        .collect();
    assert_eq!(owners, ["setup-toolchain"]);
    assert_eq!(
        by_id(&plan, "setup-toolchain").expected_paths,
        PACKAGE_PATHS
    );
    assert_eq!(
        by_id(&plan, "implement-route-ui").expected_paths,
        ["src/app/page.tsx"]
    );
}

#[test]
fn issue1504_proposal_that_drops_postcss_config_is_still_rejected() {
    let original = StepPlan {
        goal: "Wire controls and data-anvil observability.".into(),
        steps: vec![step("setup-toolchain", "setup", &PACKAGE_PATHS)],
    };
    let mut dropped = original.clone();
    dropped.steps[0]
        .expected_paths
        .retain(|path| path != "postcss.config.js");
    let error = admission::preserve(&original, &dropped).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("formation dropped original required output owner postcss.config.js"),
        "{error}"
    );
}

fn through_formation(
    config: &Config,
    admission: &mut admission::Admission,
    model: &StepPlan,
) -> StepPlan {
    let mut plan = model.clone();
    repair_generated_step_plan_contract(&mut plan);
    admission.strengthen(config, &mut plan);
    let runtime = crate::planner::profile::resolve_profile_runtime(&config.profile);
    repair_generated_step_plan_contract(&mut plan);
    runtime.canonicalize_create_plan(&mut plan, true, false, config.eval_events_path.as_deref());
    admission.sanitize(&mut plan, Some(&config.workspace_root));
    runtime.convert_preset_phase_setup_steps(
        &mut plan,
        &config.workspace_root,
        &model.goal,
        Some(("contract-wiring", false)),
        true,
        config.eval_events_path.as_deref(),
    );
    plan
}

#[test]
fn issue1504_admission_rejects_a_later_proposal_that_drops_postcss_config() {
    let root = tempfile::tempdir().unwrap();
    let config = nextjs_workspace(root.path());
    let first_model = recorded_model_proposal(2);
    let mut admission = admission::Admission::default();
    let mut first = through_formation(&config, &mut admission, &first_model);
    for step in &mut first.steps {
        if step.id == "implement-route-ui" {
            step.instruction = "Lost the host duty.".into();
        }
    }
    assert!(matches!(
        admission
            .check(
                &config,
                Some("contract-wiring"),
                &first_model,
                &mut first,
                1
            )
            .unwrap(),
        admission::Decision::Retry(_)
    ));
    assert!(
        by_id(&first, "setup-toolchain")
            .expected_paths
            .contains(&"postcss.config.js".to_string())
    );

    let second_model = recorded_model_proposal(3);
    let mut second = through_formation(&config, &mut admission, &second_model);
    assert!(!matches!(
        admission
            .check(
                &config,
                Some("contract-wiring"),
                &second_model,
                &mut second,
                2
            )
            .unwrap(),
        admission::Decision::Ready(_)
    ));
}
