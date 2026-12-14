use super::*;
use crate::minimal_loop::loop_run::{
    CompletionContractVerification, ContractEnforcement, RunStopReason,
    run_session_with_outcome_with_options,
};
use crate::planner::repair::RecoveryHandoff;
use crate::providers::{AssistantReply, ChatClient};
use crate::state::{ConversationMessage, SessionSnapshot, ToolCall};
use crate::tools::registry::ToolSpec;
use clap::Parser;
use std::collections::VecDeque;

#[path = "authority_tests.rs"]
mod authority_cases;
#[path = "configuration_tests.rs"]
mod configuration_cases;
#[path = "issue479_tests.rs"]
mod issue479;
#[path = "nextjs_tests.rs"]
mod nextjs;
#[path = "review_tests.rs"]
mod review;
#[path = "typescript_tests.rs"]
mod typescript;

const FIXTURE: &str = "tests/corpus/apps/issue465-repair-obligation";
const API: &str = "src/api.js";
const STORE: &str = "src/store.js";

#[derive(Clone, Default)]
struct Replay {
    replies: Arc<Mutex<VecDeque<AssistantReply>>>,
    requests: Arc<Mutex<Vec<Vec<ConversationMessage>>>>,
}
impl Replay {
    fn new(replies: Vec<AssistantReply>) -> Self {
        Self {
            replies: Arc::new(Mutex::new(replies.into())),
            ..Self::default()
        }
    }
}
impl ChatClient for Replay {
    fn label(&self) -> &str {
        "issue465-replay"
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
            .context("issue465 replay exhausted")
    }
}

pub(crate) fn setup() -> (tempfile::TempDir, Config) {
    setup_with(|_| {})
}

/// The first words of every failure of [`require_node_checker`] (Issue #968).
pub(crate) const NODE_PRECONDITION: &str =
    "PRECONDITION MISSING: the Issue #465 registered checker `node checks/target.js` cannot run";

/// Issue #968: this fixture's registered checker is `node checks/target.js`, and the
/// obligation is discharged only when that checker really runs and passes. Without a
/// runnable `node` a positive case fails on a confirmation that never ran, and a negative
/// case stays unresolved for that reason instead of the defect. So the setup first proves
/// that `node` runs the way the verifier starts it and otherwise fails, naming the missing
/// precondition. It never skips a case and never stands in for the checker: every case still
/// runs the real checker.
///
/// It separates the two causes seen on Linux: `node` absent from the verifier's PATH, and
/// `node` on that PATH but refused by the verifier's shell or OS sandbox.
pub(crate) fn require_node_checker(root: &Path) {
    let mut direct = crate::minimal_loop::verifier_env::normalized_command_at_root("node", root);
    direct
        .arg("--version")
        .current_dir(root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    match crate::bounded_process::run_with_timeout(&mut direct, std::time::Duration::from_secs(60))
    {
        Ok(output) if output.success() => {}
        Ok(output) => panic!(
            "{NODE_PRECONDITION}: `node --version` on the verifier PATH ended {:?} with {:?}: {}",
            output.kind,
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => panic!(
            "{NODE_PRECONDITION}: `node` is not on the verifier PATH ({} entries searched)",
            std::env::var_os("PATH").map_or(0, |path| std::env::split_paths(&path).count())
        ),
        Err(error) => panic!(
            "{NODE_PRECONDITION}: `node` is on the verifier PATH but cannot start ({:?}): {error}",
            error.kind()
        ),
    }
    let sandboxed = crate::minimal_loop::verifier_env::run_structured_for_verify_with_timeout(
        "node --version",
        root,
        true,
        std::time::Duration::from_secs(60),
    )
    .unwrap_or_else(|error| {
        panic!("{NODE_PRECONDITION}: the verifier could not start `node --version`: {error:#}")
    });
    assert!(
        sandboxed.is_success(),
        "{NODE_PRECONDITION}: `node --version` runs directly but not through the verifier's \
         shell and sandbox ({:?}): {} {}",
        sandboxed.kind,
        sandboxed.summary,
        sandboxed.stderr.trim()
    );
}

fn setup_with(customize: impl FnOnce(&Config)) -> (tempfile::TempDir, Config) {
    let root = tempfile::tempdir().unwrap();
    require_node_checker(root.path());
    for path in [
        API,
        STORE,
        "src/types.js",
        "checks/target.js",
        "package.json",
    ] {
        let dest = root.path().join(path);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        crate::exec_fixture::stage(
            &dest,
            Some(&std::fs::read_to_string(Path::new(FIXTURE).join("original").join(path)).unwrap()),
            "644",
        );
    }
    let mut config =
        Config::from_cli(crate::cli::Cli::parse_from(["commandagent", "--ux-demo"])).unwrap();
    config.workspace_root = root.path().to_path_buf();
    config.profile = "generic".into();
    config.profile_explicit = true;
    config.offline = true;
    config.yes = true;
    config.max_iterations = 6;
    config.eval_events_path = Some(root.path().join(".commandagent/events.jsonl"));
    config.completion_contract_path = Some(root.path().join("contract.json"));
    std::fs::write(
        root.path().join("contract.json"),
        json!({
            "goal":"Repair shift API validation", "profile":"generic",
            "required_paths":[API,"checks/target.js","contract.json"], "verify_commands":["node checks/target.js"],
            "protected_paths":["checks/target.js","contract.json"]
        })
        .to_string(),
    )
    .unwrap();
    customize(&config);
    let handoff = RecoveryHandoff {
        original_goal: "Repair shift API validation".into(),
        failure_kind: "compile_error".into(),
        failure_evidence: vec![
            "src/api.js:4:10: validateShift requires 2 arguments; caller supplies 1".into(),
        ],
        repair_targets: vec![API.into()],
        ..RecoveryHandoff::default()
    };
    super::super::recovery_inspection::bind_context(
        &config,
        &config,
        Some("create"),
        &handoff,
        None,
    )
    .unwrap();
    (root, config)
}

fn step(id: &str, path: &str) -> PlanStep {
    PlanStep {
        id: id.into(),
        kind: "implement".into(),
        expected_result: "pass".into(),
        instruction: "Repair the API validation relationship".into(),
        expected_paths: vec![path.into()],
        verify: vec![],
    }
}
pub(crate) fn options(config: &Config, plan: &StepPlan, index: usize) -> RunSessionOptions {
    let mut options = RunSessionOptions::plan_step_with_enforcement(
        RunSessionStepKind::Implement,
        ContractEnforcement::Observe,
        Some("repair-api".into()),
    );
    options.step_id = Some(plan.steps[index].id.clone());
    options.completion_contract_verification = CompletionContractVerification::DisabledDuringStep;
    configure(config, plan, &plan.steps[index], &mut options).unwrap();
    options
}
pub(crate) fn plan() -> StepPlan {
    StepPlan {
        goal: "Repair shift validation".into(),
        steps: vec![step("fix-api", API)],
    }
}
fn tool(name: &str, args: serde_json::Value) -> AssistantReply {
    AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new(name, args)],
        prompt_tokens: None,
        completion_tokens: None,
    }
}
fn cat(command: &str) -> AssistantReply {
    tool("Bash", json!({"command":command}))
}
fn failed_edit() -> AssistantReply {
    tool(
        "Edit",
        json!({"path":API,"old_string":"missing anchor","new_string":"repair"}),
    )
}
fn fix_api() -> AssistantReply {
    tool(
        "Edit",
        json!({"path":API,"old_string":"validateShift(input)","new_string":"validateShift(input, policy)"}),
    )
}
fn fix_store() -> AssistantReply {
    tool(
        "Edit",
        json!({"path":STORE,"old_string":"input, policy)","new_string":"input, policy = defaultPolicy)"}),
    )
}
fn events(config: &Config) -> Vec<serde_json::Value> {
    std::fs::read_to_string(config.eval_events_path.as_ref().unwrap())
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}
fn run(
    config: &Config,
    options: RunSessionOptions,
    replies: Vec<AssistantReply>,
) -> anyhow::Result<crate::minimal_loop::loop_run::RunSessionOutcome> {
    run_session_with_outcome_with_options(
        &mut Replay::new(replies),
        &mut SessionSnapshot::new(),
        "Repair the API validation relationship",
        &[API.into()],
        config,
        &crate::tui::NOOP_UI,
        options,
    )
}

#[test]
fn issue465_replays_old_failed_edit_cat_completion_and_blocks_bound_control() {
    let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
    for bound in [false, true] {
        let (_root, config) = setup();
        let mut options = options(&config, &plan(), 0);
        if !bound {
            options.recovery_obligation = None;
        }
        let result = run(
            &config,
            options,
            vec![
                failed_edit(),
                cat("cat src/api.js"),
                AssistantReply::text("Repaired"),
            ],
        );
        let log = events(&config);
        assert!(
            log.iter()
                .any(|e| e.to_string().contains("edit_anchor_not_found")),
            "{log:?}"
        );
        if bound {
            assert!(result.is_err(), "{result:?}");
            assert!(
                log.iter()
                    .any(|e| e["reason"] == "recovery_repair_unresolved")
            );
            assert!(
                !log.iter()
                    .any(|e| e["reason"] == "required_artifacts_satisfied_after_tool")
            );
        } else {
            assert_eq!(
                result.unwrap().stop_reason,
                RunStopReason::RequiredArtifactsSatisfiedAfterTool
            );
        }
    }
}

#[test]
fn issue465_non_repairs_cannot_discharge_and_feedback_allows_real_repair() {
    let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
    for non_repair in [
        cat("cat src/api.js"),
        cat("cat ./src/store.js"),
        tool("Read", json!({"path":API})),
        tool(
            "Write",
            json!({"path":API,"content":std::fs::read_to_string(Path::new(FIXTURE).join("original").join(API)).unwrap()}),
        ),
        tool("Write", json!({"path":"unrelated.txt","content":"change"})),
        tool(
            "Write",
            json!({"path":"smoke.js","content":"console.log('pass')"}),
        ),
        AssistantReply::text("Already repaired and verified"),
    ] {
        let (_root, config) = setup();
        let result = run(
            &config,
            options(&config, &plan(), 0),
            vec![
                failed_edit(),
                non_repair,
                fix_api(),
                AssistantReply::text("Repaired"),
            ],
        );
        assert!(result.is_ok(), "{result:?}");
        let log = events(&config);
        let blocked = log
            .iter()
            .position(|e| e["reason"] == "recovery_repair_unresolved")
            .unwrap();
        let resolved = log.iter().position(|e| e["status"] == "resolved").unwrap();
        assert!(blocked < resolved);
        assert!(
            log[resolved]["diagnostics"]
                .as_str()
                .unwrap()
                .contains("requires 2 arguments")
        );
    }
}

#[test]
fn issue465_related_store_bash_edit_and_fresh_no_edit_confirmation_pass() {
    let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
    for repair in [
        fix_store(),
        cat(
            "python3 -c 'from pathlib import Path; p=Path(\"src/api.js\"); p.write_text(p.read_text().replace(\"validateShift(input)\", \"validateShift(input, policy)\"))'",
        ),
    ] {
        let (_root, config) = setup();
        let result = run(
            &config,
            options(&config, &plan(), 0),
            vec![repair, AssistantReply::text("Repaired")],
        );
        assert!(result.is_ok(), "{result:?}");
        let fresh = run(
            &config,
            options(&config, &plan(), 0),
            vec![cat("cat src/api.js"), AssistantReply::text("Confirmed")],
        );
        assert!(fresh.is_ok(), "{fresh:?}");
        assert!(
            events(&config)
                .iter()
                .filter(|e| e["status"] == "resolved")
                .count()
                >= 2
        );
    }
}

#[test]
fn issue465_stale_pass_and_preservation_bypasses_fail() {
    let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
    let alterations = [
        (API, "export function POST(input) { return true; }"),
        (
            API,
            "// validateShift(input)\nexport function POST(input) { return true; }",
        ),
        (
            API,
            "import { validateShift } from './store.js';\n// @ts-ignore\nexport function POST(input) { return validateShift(input); }",
        ),
        ("checks/target.js", "console.log('pass');"),
        (
            "package.json",
            "{\"type\":\"module\",\"scripts\":{\"test\":\"true\"}}",
        ),
        (
            STORE,
            "import { policy as defaultPolicy } from './types.js'; export function validateShift(input, policy) { throw new Error('early failure'); if (!policy) throw new TypeError('early'); return false; }",
        ),
    ];
    for (path, content) in alterations {
        let (_root, config) = setup();
        let opts = options(&config, &plan(), 0);
        std::fs::write(config.workspace_root.join(path), content).unwrap();
        assert!(
            opts.recovery_obligation
                .as_ref()
                .unwrap()
                .feedback(&config, &opts)
                .is_some(),
            "{path}"
        );
    }
    let (_root, config) = setup();
    let before = std::fs::read_to_string(config.workspace_root.join(API)).unwrap();
    std::fs::write(
        config.workspace_root.join(API),
        before.replace("validateShift(input)", "validateShift(input, policy)"),
    )
    .unwrap();
    let opts = options(&config, &plan(), 0);
    let obligation = opts.recovery_obligation.as_ref().unwrap();
    assert!(obligation.feedback(&config, &opts).is_none());
    std::fs::write(config.workspace_root.join(API), before).unwrap();
    assert!(obligation.feedback(&config, &opts).is_some());
}

#[test]
fn issue465_dependency_group_carries_pending_to_finite_boundary() {
    let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
    let (_root, config) = setup();
    let plan = StepPlan {
        goal: "Repair dependent API and store".into(),
        steps: vec![step("api-owner", API), step("store-owner", STORE)],
    };
    let first = options(&config, &plan, 0);
    let result = run(
        &config,
        first.clone(),
        vec![tool(
            "Edit",
            json!({"path":API,"old_string":"POST(input)","new_string":"POST(input = {})"}),
        )],
    );
    assert!(result.is_ok(), "{result:?}");
    assert!(first.recovery_obligation.as_ref().unwrap().pending());
    let second = options(&config, &plan, 1);
    let obligation = second.recovery_obligation.as_ref().unwrap();
    assert!(obligation.feedback(&config, &second).is_some());
    let result = run(
        &config,
        second.clone(),
        vec![fix_store(), AssistantReply::text("Repaired")],
    );
    assert!(result.is_ok(), "{result:?}");
    assert!(!obligation.pending());
    let log = events(&config);
    let pending = log.iter().find(|e| e["status"] == "pending").unwrap();
    assert_eq!(pending["remaining_owners"], json!(["store-owner"]));
    assert_eq!(pending["confirmation_boundary"], "store-owner");
    assert_eq!(pending["remaining_step_budget"], 1);
}

#[test]
fn issue465_runner_cannot_complete_before_real_target_repair() {
    let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
    let (_root, config) = setup();
    let mut replay = Replay::new(vec![
        failed_edit(),
        cat("cat src/api.js"),
        fix_store(),
        AssistantReply::text("Repaired"),
    ]);
    let result =
        crate::planner::run_step_plan_with_ui(&mut replay, &plan(), &config, &crate::tui::NOOP_UI);
    assert!(result.is_ok(), "{result:?}");
    let log = events(&config);
    assert!(
        log.iter()
            .any(|e| e["reason"] == "recovery_repair_unresolved")
    );
    assert!(log.iter().any(|e| e["status"] == "resolved"));
}

/// Issue #968: the #465 positive cases, run in a child of this test binary whose PATH holds
/// no `node`, fail as a missing precondition: they neither pass nor skip. The child runs one
/// named case, so a name that matches no case is a failure here as well.
#[test]
fn issue465_positive_cases_fail_as_a_missing_precondition_without_node() {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let without_node = std::env::join_paths(
        std::env::split_paths(&path)
            .filter(|entry| !entry.join("node").exists() && !entry.join("node.exe").exists()),
    )
    .unwrap();
    assert!(
        std::env::split_paths(&without_node).all(|entry| !entry.join("node").exists()),
        "the child PATH must hold no node"
    );
    let executable = std::env::current_exe().unwrap();
    for test in [
        "minimal_loop::loop_run::implementation_completion::repair_artifact_completion::tests::\
         a_recovery_obligation_keeps_the_issue465_decision",
        "planner::recovery_repair_obligation::tests::issue465_stale_pass_and_preservation_bypasses_fail",
        "planner::recovery_repair_obligation::tests::\
         issue465_non_repairs_cannot_discharge_and_feedback_allows_real_repair",
    ] {
        let mut child = std::process::Command::new(&executable);
        child
            .args(["--exact", test])
            .env("PATH", &without_node)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let output = crate::bounded_process::run_with_timeout(
            &mut child,
            std::time::Duration::from_secs(300),
        )
        .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            output.kind,
            crate::bounded_process::BoundedProcessOutcomeKind::Exited,
            "{test}:\n{text}"
        );
        assert!(!output.success(), "{test} passed without node:\n{text}");
        assert!(
            text.contains("running 1 test"),
            "{test} ran no test:\n{text}"
        );
        assert!(
            text.contains(&format!("test {test} ... FAILED")),
            "{test} did not fail:\n{text}"
        );
        assert!(
            text.contains(NODE_PRECONDITION) && text.contains("is not on the verifier PATH"),
            "{test} failed for another reason than the missing node:\n{text}"
        );
    }
}
