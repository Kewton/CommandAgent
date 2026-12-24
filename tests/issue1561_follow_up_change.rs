//! Issue #1561: a follow-up that changes nothing is not reported as passed.
//!
//! Drives the real plan runner with a scripted client through a marked
//! confirmed-continuation plan and checks the host verdict.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::planner::generate_step_plan;
use commandagent::planner::run_ultra_plan_file_with_ui;
use commandagent::planner::step_plan::{PlanStep, StepPlan};
use commandagent::planner::ultra_plan::{
    UltraPhase, UltraPlan, parse_confirmed_continuation_mark, parse_ultra_plan, render_ultra_plan,
};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, ToolCall};
use commandagent::tools::registry::ToolSpec;
use commandagent::tui::NOOP_UI;
use commandagent::tui::boundary_shell::directive;
use commandagent::tui::boundary_shell::directive::follow_up_scope::{
    FOLLOW_UP_NO_CHANGE_REASON, FOLLOW_UP_NO_TARGET_CHANGE_REASON, FollowUpPermission,
    FollowUpScope, HostChildOutcome, PinnedContractChecks, SnapshotLimits, capture_baseline,
    carry_baseline, evaluate_host_verdict,
};
use commandagent::tui::boundary_shell::directive_regression::{
    freeze_from_full, prepare_modification_continuation,
};
use serde_json::{Value, json};

#[derive(Clone)]
struct ScriptedClient {
    replies: Arc<Mutex<Vec<anyhow::Result<AssistantReply>>>>,
}

impl ScriptedClient {
    fn new(replies: Vec<anyhow::Result<AssistantReply>>) -> Self {
        Self {
            replies: Arc::new(Mutex::new(replies)),
        }
    }

    fn unused(&self) -> usize {
        self.replies.lock().unwrap().len()
    }
}

impl ChatClient for ScriptedClient {
    fn label(&self) -> &str {
        "issue1561-scripted"
    }

    fn supports_native_tools(&self, _model: &str) -> bool {
        true
    }

    fn boxed_clone(&self) -> Box<dyn ChatClient> {
        Box::new(self.clone())
    }

    fn chat(
        &mut self,
        _model: &str,
        _messages: &[ConversationMessage],
        _tools: &[ToolSpec],
        _native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        let mut replies = self.replies.lock().unwrap();
        if replies.is_empty() {
            anyhow::bail!("scripted client exhausted");
        }
        replies.remove(0)
    }
}

fn step_plan_reply(steps: Vec<PlanStep>) -> anyhow::Result<AssistantReply> {
    Ok(AssistantReply::text(serde_json::to_string(&StepPlan {
        goal: "Issue #1561 fixture".to_string(),
        steps,
    })?))
}

fn final_reply() -> anyhow::Result<AssistantReply> {
    Ok(AssistantReply::text("done"))
}

fn write_reply(path: &str, content: &str) -> anyhow::Result<AssistantReply> {
    Ok(AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new(
            "Write",
            json!({ "path": path, "content": content }),
        )],
        prompt_tokens: None,
        completion_tokens: None,
    })
}

fn read_reply(path: &str) -> anyhow::Result<AssistantReply> {
    Ok(AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new("Read", json!({ "path": path }))],
        prompt_tokens: None,
        completion_tokens: None,
    })
}

fn bash_reply(command: &str) -> anyhow::Result<AssistantReply> {
    Ok(AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new("Bash", json!({ "command": command }))],
        prompt_tokens: None,
        completion_tokens: None,
    })
}

fn contract_config(root: &Path) -> Config {
    let contract = root.join("completion-contract.json");
    std::fs::write(
        &contract,
        json!({
            "required_paths": ["README.md"],
            "verify_commands": ["python3 verify_check.py"],
            "goal": "fixture"
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(root.join("README.md"), "doc\n").unwrap();
    std::fs::write(root.join("verify_check.py"), "print('ok')\n").unwrap();
    let mut cfg = config(root, "generic");
    cfg.completion_contract_path = Some(contract);
    cfg
}

fn repeated_final_replies(count: usize) -> Vec<anyhow::Result<AssistantReply>> {
    (0..count).map(|_| final_reply()).collect()
}

#[derive(Clone)]
struct RecordingClient {
    replies: Arc<Mutex<VecDeque<AssistantReply>>>,
    seen: Arc<Mutex<Vec<String>>>,
}

impl RecordingClient {
    fn new(replies: Vec<AssistantReply>) -> Self {
        Self {
            replies: Arc::new(Mutex::new(VecDeque::from(replies))),
            seen: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

impl ChatClient for RecordingClient {
    fn label(&self) -> &str {
        "issue1561-recording"
    }

    fn supports_native_tools(&self, _model: &str) -> bool {
        true
    }

    fn boxed_clone(&self) -> Box<dyn ChatClient> {
        Box::new(self.clone())
    }

    fn chat(
        &mut self,
        _model: &str,
        messages: &[ConversationMessage],
        _tools: &[ToolSpec],
        _native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        if let Some(last) = messages.last() {
            self.seen.lock().unwrap().push(last.content.clone());
        }
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("recording client exhausted"))
    }
}

fn valid_plan_reply() -> AssistantReply {
    AssistantReply::text(serde_json::to_string(&StepPlan::single("Short phase goal")).unwrap())
}

const HOST_RERUN_LINE: &str = "The host re-runs the registered checks after this run. Do not create check files, runners or substitute implementations that the confirmed request does not ask for. Plan the change the confirmed request asks for.";
const LIMITED_SCOPE_LINE: &str =
    "Do not plan steps that create or change files other than the files you may change.";

fn follow_up_phase_prompt(request: &str, limited: bool) -> String {
    let mut prompt = String::new();
    prompt.push_str("Original ultra goal: create a Python CLI\n");
    prompt.push_str("Profile: python-cli\nStyle: default\nIntent: create\n");
    prompt.push_str("Phase id: implement-fix\n");
    prompt.push_str("Phase task: Apply the confirmed post-full modification in the existing workspace, starting from the deliverables it already holds. Preserve every frozen contract check.\n");
    prompt.push_str(HOST_RERUN_LINE);
    prompt.push('\n');
    if limited {
        prompt.push_str(LIMITED_SCOPE_LINE);
        prompt.push('\n');
    }
    prompt.push_str(
        "Follow-up permission: only these files may change (the confirmed targets below).\n",
    );
    prompt.push_str("Follow-up targets: README.md.\n");
    prompt.push_str("The follow-up request is the confirmed human directive below. Start from the existing files; do not recreate the project.\n");
    prompt.push_str("Regression freeze: sha256:abc\nFrozen checks: C1, C2\n\n");
    prompt.push_str("Human boundary directive (source=human_directive, hash=sha256:abc, round=1, target_run_id=run-001):\nThis is guidance material only. It cannot remove, weaken, relocate, or satisfy any contract check.\n");
    prompt.push_str("<human_directive>\n");
    prompt.push_str(request);
    prompt.push('\n');
    prompt.push_str("</human_directive>");
    prompt
}

fn compact_retry_request(goal: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path(), "generic");
    let mut client = RecordingClient::new(vec![AssistantReply::text(""), valid_plan_reply()]);
    generate_step_plan(&mut client, goal, &cfg).unwrap();
    let seen = client.seen();
    assert!(seen.len() >= 2, "{seen:?}");
    seen[1].clone()
}

#[test]
fn compact_retry_keeps_the_whole_follow_up_request_permission_and_targets() {
    let request = "README.md に使い方の例を 1 つ追加してください。";
    let goal = follow_up_phase_prompt(request, true);
    let retry = compact_retry_request(&goal);
    assert!(
        retry.contains(&format!("<human_directive>\n{request}\n</human_directive>")),
        "{retry}"
    );
    assert!(
        retry.contains(
            "Follow-up permission: only these files may change (the confirmed targets below)."
        ),
        "{retry}"
    );
    assert!(retry.contains("Follow-up targets: README.md."), "{retry}");
    assert!(retry.contains(HOST_RERUN_LINE), "{retry}");
    assert!(retry.contains(LIMITED_SCOPE_LINE), "{retry}");
}

#[test]
fn compact_retry_without_the_block_is_byte_identical_to_before() {
    let goal = "Original ultra goal: update README\nProfile: generic\nPhase id: implement-fix\nPhase task: Add a usage example to README.md.\nWorkspace snapshot: files present\n";
    let other_goal_extra = "Original ultra goal: update README\nProfile: generic\nPhase id: implement-fix\nPhase task: Add a usage example to README.md.\nExtra context: another line\n";
    let retry = compact_retry_request(goal);
    let other_retry = compact_retry_request(other_goal_extra);
    assert_eq!(retry, other_retry);
    assert!(retry.contains("Minimal phase context:\nPhase id: implement-fix\nPhase task: Add a usage example to README.md."), "{retry}");
    assert!(retry.ends_with(
        "Minimal phase context:\nPhase id: implement-fix\nPhase task: Add a usage example to README.md."
    ), "{retry}");
    assert!(!retry.contains("human_directive"), "{retry}");
    assert!(!retry.contains("Follow-up"), "{retry}");
}

#[test]
fn compact_retry_keeps_a_long_multiline_japanese_request() {
    let mut request = String::from(
        "README.md に使い方の例を 1 つ追加してください。\n\n条件:\n- 既存の説明は残してください。\n- 例は 1 つだけにしてください。\n",
    );
    for index in 0..40 {
        request.push_str(&format!(
            "{index}: 利用者が最初に実行するコマンドと、その出力例を日本語で説明してください。\n"
        ));
    }
    assert!(request.chars().count() > 600, "{}", request.chars().count());
    let goal = follow_up_phase_prompt(&request, true);
    let retry = compact_retry_request(&goal);
    assert!(
        retry.contains(&format!("<human_directive>\n{request}\n</human_directive>")),
        "{retry}"
    );
    assert!(
        retry.contains(
            "Follow-up permission: only these files may change (the confirmed targets below)."
        ),
        "{retry}"
    );
    assert!(retry.contains("Follow-up targets: README.md."), "{retry}");
    assert!(retry.contains(HOST_RERUN_LINE), "{retry}");
    assert!(retry.contains(LIMITED_SCOPE_LINE), "{retry}");
}

fn config(root: &Path, profile: &str) -> Config {
    let state_dir = root.join("state");
    let eval_events_path = root.join(".commandagent/runs/issue1561/events.jsonl");
    std::fs::create_dir_all(eval_events_path.parent().unwrap()).unwrap();
    Config {
        workspace_root: root.to_path_buf(),
        state_dir,
        eval_events_path: Some(eval_events_path),
        completion_contract_path: None,
        yes: true,
        offline: true,
        context_budget: 1000,
        model: "m".to_string(),
        provider: Provider::Ollama,
        tool_protocol: None,
        openai_api: OpenAiApi::ChatCompletions,
        prompt_layout: PromptLayout::Stable,
        plan_preset: PlanPreset::None,
        intent_override: None,
        planner_model: "pm".to_string(),
        planner_provider: Provider::Gemini,
        planner_think: Some(OllamaThink::False),
        classifier_model: "pm".to_string(),
        classifier_provider: Provider::Gemini,
        openai_compatible: None,
        ollama_host: "http://localhost:11434".to_string(),
        ollama_think: None,
        lm_studio_host: "http://localhost:1234".to_string(),
        num_predict: 100,
        max_iterations: 3,
        recovery_plan_auto_runs: 0,
        chat_timeout_secs: 1,
        chat_timeout_source: "override:test".to_string(),
        field_sources: ConfigFieldSources::default(),
        chat_retries: 1,
        stream: false,
        resume: None,
        fresh_session: false,
        no_footer: false,
        narration: NarrationMode::Normal,
        profile: profile.to_string(),
        profile_explicit: true,
        profile_inference: None,
        style: "default".to_string(),
        action: Action::Repl,
    }
}

fn write_plan_file(root: &Path, plan: &UltraPlan, marked: bool) -> std::path::PathBuf {
    let path = root.join(".commandagent/plans/issue1561-follow-up.yaml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut text = String::new();
    if marked {
        text.push_str(
            "# anvil-directive-modification\n\
directive_schema_version: \"1\"\n\
directive_round: 1\n\
directive_hash: \"sha256:1111111111111111111111111111111111111111111111111111111111111111\"\n\
directive_target_run_id: \"run-001\"\n\
regression_freeze_hash: \"sha256:2222222222222222222222222222222222222222222222222222222222222222\"\n\
regression_check_ids: \"C1\"\n\
follow_up_confirmed_continuation: \"1\"\n",
        );
    }
    text.push_str(&render_ultra_plan(plan));
    std::fs::write(&path, text).unwrap();
    path
}

fn events(cfg: &Config) -> Vec<Value> {
    std::fs::read_to_string(cfg.eval_events_path.as_ref().unwrap())
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect()
}

fn step(id: &str, kind: &str, paths: &[&str], verify: &[&str]) -> PlanStep {
    PlanStep {
        id: id.to_string(),
        kind: kind.to_string(),
        expected_result: "pass".to_string(),
        instruction: format!("Do {id}."),
        expected_paths: paths.iter().map(|path| (*path).to_string()).collect(),
        verify: verify
            .iter()
            .map(|command| (*command).to_string())
            .collect(),
    }
}

fn two_phase_plan(profile: &str) -> UltraPlan {
    UltraPlan {
        goal: "Complete the follow-up request".to_string(),
        profile: profile.to_string(),
        style: "default".to_string(),
        intent: "inspect".to_string(),
        phases: vec![
            UltraPhase {
                id: "implement-fix".to_string(),
                prompt: "Implement the confirmed follow-up request.".to_string(),
            },
            UltraPhase {
                id: "confirm-regressions".to_string(),
                prompt: "Re-run the registered checks.".to_string(),
            },
        ],
    }
}

#[test]
fn the_mark_is_read_only_from_the_header_before_goal() {
    let marked = "follow_up_confirmed_continuation: \"1\"\ngoal: \"x\"\nphases:\n  - id: \"a\"\n    prompt: \"b\"\n";
    assert!(parse_confirmed_continuation_mark(marked));
    let after_goal = "goal: \"x\"\nfollow_up_confirmed_continuation: \"1\"\nphases:\n  - id: \"a\"\n    prompt: \"b\"\n";
    assert!(!parse_confirmed_continuation_mark(after_goal));
    assert!(!parse_confirmed_continuation_mark("goal: \"x\"\n"));
}

#[test]
fn unmarked_implement_step_keeps_pre_satisfied_verified_early_end() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("output")).unwrap();
    std::fs::write(root.join("output/results.json"), "{}\n").unwrap();
    let cfg = config(root, "data");
    let plan = two_phase_plan("data");
    let path = write_plan_file(root, &plan, false);
    let data_step = step(
        "implement-existing",
        "implement",
        &["output/results.json"],
        &["test -f output/results.json"],
    );
    let confirm = step(
        "confirm",
        "verify",
        &["output/results.json"],
        &["test -f output/results.json"],
    );
    let mut planner = ScriptedClient::new(vec![
        step_plan_reply(vec![data_step]),
        step_plan_reply(vec![confirm.clone()]),
        step_plan_reply(vec![confirm.clone()]),
        step_plan_reply(vec![confirm.clone()]),
        step_plan_reply(vec![confirm.clone()]),
        step_plan_reply(vec![confirm.clone()]),
    ]);
    let mut execution = ScriptedClient::new(Vec::new());
    let _ = run_ultra_plan_file_with_ui(&mut planner, &mut execution, &path, &cfg, &NOOP_UI);
    let recorded = events(&cfg);
    assert!(
        recorded.iter().any(|event| {
            event["event"] == "step_short_circuited" && event["reason"] == "pre_satisfied_verified"
        }),
        "{recorded:?}"
    );
    assert!(!recorded.iter().any(|event| {
        event["event"] == "step_completion_blocked" && event["reason"] == "follow_up_no_change"
    }));
    assert_eq!(execution.unused(), 0);
}

#[test]
fn marked_data_implement_step_unchanged_skips_pre_satisfied_and_fails() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("output")).unwrap();
    std::fs::write(root.join("output/results.json"), "{}\n").unwrap();
    let cfg = config(root, "data");
    let plan = two_phase_plan("data");
    let path = write_plan_file(root, &plan, true);
    let data_step = step(
        "implement-existing",
        "implement",
        &["output/results.json"],
        &["test -f output/results.json"],
    );
    let confirm = step(
        "confirm",
        "verify",
        &["output/results.json"],
        &["test -f output/results.json"],
    );
    let mut planner = ScriptedClient::new(vec![
        step_plan_reply(vec![data_step]),
        step_plan_reply(vec![confirm.clone()]),
        step_plan_reply(vec![confirm.clone()]),
        step_plan_reply(vec![confirm]),
    ]);
    let mut execution = ScriptedClient::new(repeated_final_replies(60));
    let error = run_ultra_plan_file_with_ui(&mut planner, &mut execution, &path, &cfg, &NOOP_UI)
        .map_err(|error| error.to_string())
        .unwrap_err();
    assert!(error.contains("follow_up_no_change"), "{error}");
    assert!(!error.contains("scripted client exhausted"), "{error}");
    assert!(
        execution.unused() > 0,
        "the loop limit ended the step before the replies ran out: unused {}",
        execution.unused()
    );
    let recorded = events(&cfg);
    assert!(
        !recorded.iter().any(|event| {
            event["event"] == "step_short_circuited" && event["reason"] == "pre_satisfied_verified"
        }),
        "{recorded:?}"
    );
    assert!(recorded.iter().any(|event| {
        event["event"] == "step_completion_blocked" && event["reason"] == "follow_up_no_change"
    }));
    assert!(!recorded.iter().any(|event| {
        event["event"] == "ultra_phase_start" && event["phase_id"] == "confirm-regressions"
    }));
}

#[test]
fn a_marked_follow_up_that_edits_the_expected_file_passes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("README.md"), "before\n").unwrap();
    let cfg = config(root, "generic");
    let plan = two_phase_plan("generic");
    let path = write_plan_file(root, &plan, true);
    let mut planner = ScriptedClient::new(vec![
        step_plan_reply(vec![step(
            "implement-readme",
            "implement",
            &["README.md"],
            &[],
        )]),
        step_plan_reply(vec![step("confirm", "report", &[], &[])]),
    ]);
    let mut execution =
        ScriptedClient::new(vec![write_reply("README.md", "after\n"), final_reply()]);
    let result = run_ultra_plan_file_with_ui(&mut planner, &mut execution, &path, &cfg, &NOOP_UI)
        .map_err(|error| error.to_string());
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        std::fs::read_to_string(root.join("README.md")).unwrap(),
        "after\n"
    );
    let recorded = events(&cfg);
    assert!(!recorded.iter().any(|event| {
        event["event"] == "step_completion_blocked" && event["reason"] == "follow_up_no_change"
    }));
}

#[test]
fn continued_follow_up_that_changes_nothing_fails_at_the_phase_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("README.md"), "before\n").unwrap();
    let state = root.join("state");
    let round_one = format!("sha256:{}", "a".repeat(64));
    let round_two = format!("sha256:{}", "b".repeat(64));
    let previous = capture_baseline(
        root,
        &state,
        &round_one,
        1,
        "run-001",
        FollowUpScope::any_file(),
        None,
    )
    .unwrap();
    // The earlier round changed README.md; the carried baseline still holds the
    // pre-follow-up content, so the host diff would call this round changed.
    std::fs::write(root.join("README.md"), "round one\n").unwrap();
    let carried = carry_baseline(
        root,
        &state,
        &previous,
        &round_two,
        2,
        "run-001",
        FollowUpScope::any_file(),
    )
    .unwrap();
    assert_eq!(carried.entries, previous.entries);

    let cfg = config(root, "generic");
    let plan = two_phase_plan("generic");
    let path = write_plan_file(root, &plan, true);
    let mut planner = ScriptedClient::new(vec![step_plan_reply(vec![step(
        "no-op",
        "report",
        &[],
        &[],
    )])]);
    let mut execution = ScriptedClient::new(Vec::new());
    let error = run_ultra_plan_file_with_ui(&mut planner, &mut execution, &path, &cfg, &NOOP_UI)
        .map_err(|error| error.to_string())
        .unwrap_err();
    assert!(error.contains("follow_up_no_change"), "{error}");
    let recorded = events(&cfg);
    assert!(
        !recorded.iter().any(|event| {
            event["event"] == "ultra_phase_start" && event["phase_id"] == "confirm-regressions"
        }),
        "{recorded:?}"
    );
    assert!(!recorded.iter().any(|event| {
        event["event"] == "step_short_circuited" && event["reason"] == "pre_satisfied_verified"
    }));
}

#[test]
fn host_verdict_requires_a_target_change_for_named_files_and_a_change_for_any_file() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    std::fs::write(root.join("README.md"), "doc\n").unwrap();
    let hash = format!("sha256:{}", "c".repeat(64));
    let named_state = tempfile::tempdir().unwrap();
    let any_state = tempfile::tempdir().unwrap();
    let named = capture_baseline(
        root,
        named_state.path(),
        &hash,
        1,
        "run-001",
        FollowUpScope::only_these_files(["README.md".to_string()]).unwrap(),
        None,
    )
    .unwrap();
    let any = capture_baseline(
        root,
        any_state.path(),
        &format!("sha256:{}", "d".repeat(64)),
        1,
        "run-001",
        FollowUpScope::any_file(),
        None,
    )
    .unwrap();
    let pinned = PinnedContractChecks {
        contract_absent: true,
        deliverables: vec!["README.md".to_string()],
        ..PinnedContractChecks::default()
    };
    let outcome = || HostChildOutcome {
        ok: true,
        output: Some("done".to_string()),
        error: None,
        stop_reason: None,
        verification: Ok(()),
    };
    let verdict_named = evaluate_host_verdict(
        root,
        &named,
        &pinned,
        outcome(),
        &["N1".to_string()],
        SnapshotLimits::default(),
    );
    assert!(!verdict_named.passed);
    assert_eq!(verdict_named.stop_reason, FOLLOW_UP_NO_TARGET_CHANGE_REASON);
    assert_eq!(
        verdict_named.error_message,
        FOLLOW_UP_NO_TARGET_CHANGE_REASON
    );
    let verdict_any = evaluate_host_verdict(
        root,
        &any,
        &pinned,
        outcome(),
        &["N1".to_string()],
        SnapshotLimits::default(),
    );
    assert!(!verdict_any.passed);
    assert_eq!(verdict_any.stop_reason, FOLLOW_UP_NO_CHANGE_REASON);
    assert_eq!(verdict_any.error_message, FOLLOW_UP_NO_CHANGE_REASON);
    assert_eq!(named.scope.permission, FollowUpPermission::OnlyTheseFiles);

    std::fs::write(root.join("README.md"), "changed\n").unwrap();
    let passed_named = evaluate_host_verdict(
        root,
        &named,
        &pinned,
        outcome(),
        &["N1".to_string()],
        SnapshotLimits::default(),
    );
    assert!(passed_named.passed, "{}", passed_named.stop_reason);
    let passed_any = evaluate_host_verdict(
        root,
        &any,
        &pinned,
        outcome(),
        &["N1".to_string()],
        SnapshotLimits::default(),
    );
    assert!(passed_any.passed, "{}", passed_any.stop_reason);
}

#[test]
fn directory_expected_paths_accept_a_change_inside() {
    for (expected, existing) in [("docs", true), ("docs/", true), ("guide", false)] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let inside = if existing { "docs/a.md" } else { "guide/a.md" };
        if existing {
            std::fs::create_dir_all(root.join("docs")).unwrap();
            std::fs::write(root.join("docs/a.md"), "before\n").unwrap();
        }
        let cfg = config(root, "generic");
        let plan = two_phase_plan("generic");
        let path = write_plan_file(root, &plan, true);
        let mut planner = ScriptedClient::new(vec![
            step_plan_reply(vec![step("implement-dir", "implement", &[expected], &[])]),
            step_plan_reply(vec![step("confirm", "report", &[], &[])]),
            step_plan_reply(vec![step("confirm", "report", &[], &[])]),
        ]);
        let mut execution = ScriptedClient::new(vec![
            write_reply(inside, "after\n"),
            final_reply(),
            final_reply(),
        ]);
        let result =
            run_ultra_plan_file_with_ui(&mut planner, &mut execution, &path, &cfg, &NOOP_UI)
                .map_err(|error| error.to_string());
        assert!(result.is_ok(), "{expected}: {result:?}");
        assert_eq!(
            std::fs::read_to_string(root.join(inside)).unwrap(),
            "after\n"
        );
        let recorded = events(&cfg);
        assert!(
            !recorded.iter().any(|event| {
                event["event"] == "step_completion_blocked"
                    && event["reason"] == "follow_up_no_change"
            }),
            "{expected}: {recorded:?}"
        );
    }
}

#[test]
fn directory_expected_path_unchanged_still_fails() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::write(root.join("docs/a.md"), "before\n").unwrap();
    let cfg = config(root, "generic");
    let plan = two_phase_plan("generic");
    let path = write_plan_file(root, &plan, true);
    let mut planner = ScriptedClient::new(vec![
        step_plan_reply(vec![step("implement-dir", "implement", &["docs"], &[])]),
        step_plan_reply(vec![step("confirm", "report", &[], &[])]),
    ]);
    let mut execution = ScriptedClient::new(repeated_final_replies(60));
    let error = run_ultra_plan_file_with_ui(&mut planner, &mut execution, &path, &cfg, &NOOP_UI)
        .map_err(|error| error.to_string())
        .unwrap_err();
    assert!(error.contains("follow_up_no_change"), "{error}");
    assert!(execution.unused() > 0);
    let recorded = events(&cfg);
    assert!(recorded.iter().any(|event| {
        event["event"] == "step_completion_blocked" && event["reason"] == "follow_up_no_change"
    }));
}

fn contract_follow_up(
    marked: bool,
    read_only: bool,
) -> (Result<String, String>, Vec<Value>, usize) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let cfg = contract_config(root);
    let plan = two_phase_plan("generic");
    let path = write_plan_file(root, &plan, marked);
    let mut planner = ScriptedClient::new(vec![
        step_plan_reply(vec![step(
            "implement-readme",
            "implement",
            &["README.md"],
            &[],
        )]),
        step_plan_reply(vec![step("confirm", "report", &[], &[])]),
        step_plan_reply(vec![step("confirm", "report", &[], &[])]),
        step_plan_reply(vec![step("confirm", "report", &[], &[])]),
    ]);
    let mut replies = vec![if read_only {
        read_reply("README.md")
    } else {
        bash_reply("python3 verify_check.py")
    }];
    replies.extend(repeated_final_replies(60));
    let mut execution = ScriptedClient::new(replies);
    let result = run_ultra_plan_file_with_ui(&mut planner, &mut execution, &path, &cfg, &NOOP_UI)
        .map_err(|error| error.to_string());
    let recorded = events(&cfg);
    let unused = execution.unused();
    (result, recorded, unused)
}

#[test]
fn read_only_marked_fails_while_unmarked_ends_early() {
    let (unmarked, events, unused) = contract_follow_up(false, true);
    assert!(unmarked.is_ok(), "{unmarked:?}");
    assert!(unused > 0, "unmarked ended early: unused {unused}");
    assert!(
        events
            .iter()
            .any(|event| { event["event"] == "step_short_circuited" })
    );

    let (marked, events, unused) = contract_follow_up(true, true);
    let error = marked.unwrap_err();
    assert!(!error.contains("scripted client exhausted"), "{error}");
    assert!(unused > 0, "the limit ended the step: unused {unused}");
    assert!(
        !events
            .iter()
            .any(|event| { event["event"] == "step_short_circuited" })
    );
    assert!(events.iter().any(|event| {
        event["event"] == "step_completion_blocked" && event["reason"] == "follow_up_no_change"
    }));
}

#[test]
fn bash_only_marked_fails_while_unmarked_ends_early() {
    let (unmarked, events, unused) = contract_follow_up(false, false);
    assert!(unmarked.is_ok(), "{unmarked:?}");
    assert!(unused > 0, "unmarked ended early: unused {unused}");
    assert!(!events.iter().any(|event| {
        event["event"] == "step_completion_blocked" && event["reason"] == "follow_up_no_change"
    }));

    let (marked, events, unused) = contract_follow_up(true, false);
    let error = marked.unwrap_err();
    assert!(!error.contains("scripted client exhausted"), "{error}");
    assert!(unused > 0, "the limit ended the step: unused {unused}");
    assert!(events.iter().any(|event| {
        event["event"] == "step_completion_blocked" && event["reason"] == "follow_up_no_change"
    }));
    assert!(
        !events
            .iter()
            .any(|event| { event["event"] == "step_short_circuited" })
    );
}

#[test]
fn host_verdict_appends_no_change_after_a_child_failure_without_changes() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    std::fs::write(root.join("README.md"), "doc\n").unwrap();
    let named_state = tempfile::tempdir().unwrap();
    let any_state = tempfile::tempdir().unwrap();
    let named = capture_baseline(
        root,
        named_state.path(),
        &format!("sha256:{}", "e".repeat(64)),
        1,
        "run-001",
        FollowUpScope::only_these_files(["README.md".to_string()]).unwrap(),
        None,
    )
    .unwrap();
    let any = capture_baseline(
        root,
        any_state.path(),
        &format!("sha256:{}", "f".repeat(64)),
        1,
        "run-001",
        FollowUpScope::any_file(),
        None,
    )
    .unwrap();
    let pinned = PinnedContractChecks {
        contract_absent: true,
        deliverables: vec!["README.md".to_string()],
        ..PinnedContractChecks::default()
    };
    for (baseline, sentence) in [
        (&named, FOLLOW_UP_NO_TARGET_CHANGE_REASON),
        (&any, FOLLOW_UP_NO_CHANGE_REASON),
    ] {
        let verdict = evaluate_host_verdict(
            root,
            baseline,
            &pinned,
            HostChildOutcome {
                ok: false,
                output: None,
                error: Some("child failed"),
                stop_reason: Some("model_stagnation:read_only_loop"),
                verification: Err("incomplete".to_string()),
            },
            &["N1".to_string()],
            SnapshotLimits::default(),
        );
        assert!(!verdict.passed);
        assert!(
            verdict.error_message.contains("incomplete"),
            "{}",
            verdict.error_message
        );
        assert!(
            verdict.error_message.contains(sentence),
            "{}",
            verdict.error_message
        );
        assert!(
            verdict
                .stop_reason
                .contains("model_stagnation:read_only_loop"),
            "{}",
            verdict.stop_reason
        );
        assert!(
            verdict.stop_reason.contains(sentence),
            "{}",
            verdict.stop_reason
        );
    }
}

#[test]
fn both_phase_instructions_carry_host_check_and_limited_scope_sentences() {
    for limited in [false, true] {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        let events = root.join("events.jsonl");
        std::fs::write(
            &events,
            format!(
                "{}\n",
                json!({
                    "event": "tui_command_stop",
                    "ok": true,
                    "status": "completed",
                    "assurance_level": "full",
                    "final_acceptance_status": "full_success",
                    "effective_profile": "python-cli",
                    "profile": "python-cli",
                })
            ),
        )
        .unwrap();
        let freeze = freeze_from_full(
            &root.join("boundary-regression-freezes"),
            &events,
            "run-001",
            "python-cli",
            "create",
            &["C1".to_string()],
        )
        .unwrap();
        let selection =
            limited.then(|| FollowUpScope::only_these_files(["README.md".to_string()]).unwrap());
        let directive = directive::persist_for_gate_with_selection(
            &root.join("boundary-directives"),
            "update README.md",
            "run-001",
            1,
            "gate_3",
            selection.as_ref(),
            directive::DirectiveWriteContext {
                events_path: Some(&events),
                workspace_root: Some(root),
            },
        )
        .unwrap();
        let continuation = prepare_modification_continuation(
            root,
            &directive,
            freeze,
            "create a Python CLI",
            None,
        )
        .unwrap();
        let text = std::fs::read_to_string(continuation.plan_path).unwrap();
        let plan = parse_ultra_plan(&text).unwrap();
        let first = &plan.phases[0].prompt;
        let second = &plan.phases[1].prompt;
        for phase in [first, second] {
            assert!(
                phase.contains("The host re-runs the registered checks"),
                "{phase}"
            );
            assert!(phase.contains("Do not create check files"), "{phase}");
        }
        assert!(
            first.contains(
                "The host re-runs the registered checks after this run. Do not create check files, runners or substitute implementations that the confirmed request does not ask for. Plan the change the confirmed request asks for."
            ),
            "{first}"
        );
        let limited_sentence =
            "Do not plan steps that create or change files other than the files you may change.";
        if limited {
            assert!(first.contains(limited_sentence), "{first}");
            assert!(second.contains(limited_sentence), "{second}");
        } else {
            assert!(!first.contains(limited_sentence), "{first}");
            assert!(!second.contains(limited_sentence), "{second}");
        }
    }
}

fn edit_reply(path: &str, old_string: &str, new_string: &str) -> anyhow::Result<AssistantReply> {
    Ok(AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new(
            "Edit",
            json!({ "path": path, "old_string": old_string, "new_string": new_string }),
        )],
        prompt_tokens: None,
        completion_tokens: None,
    })
}

fn run_follow_up_edits(
    marked: bool,
    replies: Vec<anyhow::Result<AssistantReply>>,
) -> (Result<String, String>, String, usize) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let cfg = contract_config(root);
    let plan = two_phase_plan("generic");
    let path = write_plan_file(root, &plan, marked);
    let mut planner = ScriptedClient::new(vec![
        step_plan_reply(vec![step(
            "implement-readme",
            "implement",
            &["README.md"],
            &[],
        )]),
        step_plan_reply(vec![step("confirm", "report", &[], &[])]),
        step_plan_reply(vec![step("confirm", "report", &[], &[])]),
    ]);
    let mut execution = ScriptedClient::new(replies);
    let result = run_ultra_plan_file_with_ui(&mut planner, &mut execution, &path, &cfg, &NOOP_UI)
        .map_err(|error| error.to_string());
    let content = std::fs::read_to_string(root.join("README.md")).unwrap();
    let unused = execution.unused();
    (result, content, unused)
}

#[test]
fn marked_follow_up_runs_the_second_edit_while_unmarked_ends_after_the_first() {
    let replies = || {
        vec![
            edit_reply("README.md", "doc", "partial"),
            edit_reply("README.md", "partial", "full"),
            final_reply(),
        ]
    };
    let (marked, content, unused) = run_follow_up_edits(true, replies());
    assert!(marked.is_ok(), "{marked:?}");
    assert_eq!(content, "full\n");
    assert_eq!(unused, 0);

    let (unmarked, content, unused) = run_follow_up_edits(false, replies());
    assert!(unmarked.is_ok(), "{unmarked:?}");
    assert_eq!(content, "partial\n");
    assert!(
        unused > 0,
        "unmarked ended after the first edit: unused {unused}"
    );
}

#[test]
fn marked_follow_up_runs_edits_made_by_bash() {
    let (marked, content, unused) = run_follow_up_edits(
        true,
        vec![
            bash_reply("printf 'partial\\n' > README.md"),
            bash_reply("printf 'full\\n' > README.md"),
            final_reply(),
        ],
    );
    assert!(marked.is_ok(), "{marked:?}");
    assert_eq!(content, "full\n");
    assert_eq!(unused, 0);
}

#[test]
fn marked_follow_up_changed_without_a_final_answer_keeps_the_limit() {
    let mut replies = vec![write_reply("README.md", "changed\n")];
    for _ in 0..60 {
        replies.push(read_reply("README.md"));
    }
    let (result, content, unused) = run_follow_up_edits(true, replies);
    let error = result.unwrap_err();
    assert!(!error.contains("scripted client exhausted"), "{error}");
    assert!(unused > 0, "the limit ended the step: unused {unused}");
    assert_eq!(content, "changed\n");
}

fn run_good_contract_edits(
    marked: bool,
    replies: Vec<anyhow::Result<AssistantReply>>,
) -> (Result<String, String>, String, usize, Vec<Value>) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let cfg = contract_config(root);
    std::fs::write(
        root.join("verify_check.py"),
        "import pathlib\nraise SystemExit(0 if 'GOOD' in pathlib.Path('README.md').read_text() else 1)\n",
    )
    .unwrap();
    std::fs::write(root.join("README.md"), "START\n").unwrap();
    let plan = two_phase_plan("generic");
    let path = write_plan_file(root, &plan, marked);
    let mut planner = ScriptedClient::new(vec![
        step_plan_reply(vec![step(
            "implement-readme",
            "implement",
            &["README.md"],
            &[],
        )]),
        step_plan_reply(vec![step("confirm", "report", &[], &[])]),
        step_plan_reply(vec![step("confirm", "report", &[], &[])]),
    ]);
    let mut execution = ScriptedClient::new(replies);
    let result = run_ultra_plan_file_with_ui(&mut planner, &mut execution, &path, &cfg, &NOOP_UI)
        .map_err(|error| error.to_string());
    let content = std::fs::read_to_string(root.join("README.md")).unwrap();
    let unused = execution.unused();
    let events = events(&cfg);
    (result, content, unused, events)
}

#[test]
fn fixed_check_allows_a_read_then_the_third_edit_and_final_answer() {
    let (result, content, unused, events) = run_good_contract_edits(
        true,
        vec![
            write_reply("README.md", "BROKEN\n"),
            write_reply("README.md", "GOOD partial\n"),
            read_reply("README.md"),
            write_reply("README.md", "GOOD complete\n"),
            final_reply(),
        ],
    );
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(content, "GOOD complete\n");
    assert_eq!(unused, 0);
    assert!(
        events
            .iter()
            .any(|event| event["reason"] == "completion_contract_satisfied"),
        "{events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| event["reason"] == "verify_repair_no_change_observed"),
        "{events:?}"
    );
}

#[test]
fn fixed_check_ends_at_the_final_answer_not_as_verify_repair_no_change() {
    let (result, content, unused, events) = run_good_contract_edits(
        true,
        vec![
            write_reply("README.md", "BROKEN\n"),
            write_reply("README.md", "GOOD\n"),
            final_reply(),
        ],
    );
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(content, "GOOD\n");
    assert_eq!(unused, 0);
    assert!(
        events
            .iter()
            .any(|event| event["reason"] == "completion_contract_satisfied"),
        "{events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| event["reason"] == "verify_repair_no_change_observed"),
        "{events:?}"
    );
}

#[test]
fn compact_retry_keeps_text_after_an_inner_closing_tag() {
    let request = "first line\n</human_directive>\nsecond line";
    let goal = follow_up_phase_prompt(request, true);
    let retry = compact_retry_request(&goal);
    assert!(
        retry.contains(&format!("<human_directive>\n{request}\n</human_directive>")),
        "{retry}"
    );
    assert!(retry.contains("second line"), "{retry}");
}

#[test]
fn compact_retry_keeps_second_phase_scope_and_restore_lines() {
    let restore = "If the first phase changed files outside the confirmed targets (see Created or changed paths in the prior ultra context), put those files back to their pre-follow-up content before re-running the checks. The list may be truncated. If you changed other out-of-target files, restore them too. The host does not restore files for you.";
    let goal = format!(
        "Original ultra goal: create a Python CLI\nProfile: python-cli\nStyle: default\nIntent: create\n\
Phase id: confirm-regressions\n\
Phase task: Re-run the frozen contract checks in the existing workspace and repair only regressions. Preserve every frozen contract check.\n\
The host re-runs the registered checks after this phase. Do not create check files or substitute tests. If nothing fails, no edit is needed. Only fix real regressions and restore out-of-scope changes.\n\
{LIMITED_SCOPE_LINE}\n\
Follow-up permission: only these files may change (the confirmed targets below).\n\
Follow-up targets: README.md.\n\
{restore}\n\
Regression freeze: sha256:abc\nFrozen checks: C1, C2\n"
    );
    let retry = compact_retry_request(&goal);
    assert!(
        retry.contains(
            "Follow-up permission: only these files may change (the confirmed targets below)."
        ),
        "{retry}"
    );
    assert!(retry.contains("Follow-up targets: README.md."), "{retry}");
    assert!(
        retry.contains("The host re-runs the registered checks after this phase."),
        "{retry}"
    );
    assert!(retry.contains(LIMITED_SCOPE_LINE), "{retry}");
    assert!(retry.contains(restore), "{retry}");
}
