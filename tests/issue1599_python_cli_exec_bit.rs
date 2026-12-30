//! Issue #1599: a model repair that creates a valid python-cli entrypoint as a
//! normal file (without the executable bit) must not fail the phase, while
//! missing, unreadable, broken or symlinked entrypoints still fail.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::planner::profile::{DomainProfile, ProfileSnapshot};
use commandagent::planner::profile_descriptor::descriptor_for_name;
use commandagent::planner::profile_manifest::overlay::load_extension_overlays;
use commandagent::planner::profile_manifest::source::load_extension_manifests;
use commandagent::planner::profiles::manifest_driven::ManifestDrivenProfile;
use commandagent::planner::profiles::nextjs::NextjsProfile;
use commandagent::planner::profiles::python_cli::PythonCliProfile;
use commandagent::planner::run_ultra_plan_with_ui;
use commandagent::planner::ultra_plan::{UltraPhase, UltraPlan};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, ToolCall};
use commandagent::tools::registry::ToolSpec;
use commandagent::tui::NOOP_UI;
use serde_json::{Value, json};

const GOAL: &str =
    "Create a small Python CLI that reads stdin and prints output that changes with the input.";

const PYPROJECT: &str = r#"[project]
name = "app"
version = "0.1.0"
requires-python = ">=3.9"
dependencies = []

[project.scripts]
app = "app.main:main"
"#;

const VALID_CLI: &str = r#"#!/usr/bin/env python3
import argparse
import sys


def main() -> int:
    parser = argparse.ArgumentParser(prog="app")
    parser.parse_args()
    data = sys.stdin.read().strip() or "empty"
    print(f"app: {data}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
"#;

const README: &str = "# app\n\n## Usage\n\n```console\n$ printf 'hello\\n' | python3 src/app/main.py\napp: hello\n```\n";

const BROKEN_CLI: &str = "def main(:\n    pass\n";

const PHASE_PLAN_PYPROJECT_ONLY: &str = r#"{"goal":"Scaffold Python CLI","steps":[{"id":"scaffold","kind":"setup","expected_result":"pass","instruction":"Create pyproject.toml only","expected_paths":["pyproject.toml"],"verify":[]}]}"#;
const PHASE_PLAN_VERIFY: &str = r#"{"goal":"Verify Python CLI","steps":[{"id":"verify","kind":"verify","expected_result":"pass","instruction":"Verify Python CLI syntax","expected_paths":["pyproject.toml","src/app/main.py"],"verify":["python3 -m compileall -q src"]}]}"#;

const INTERMEDIATE_REPAIR_MARKER: &str =
    "Repair this intermediate profile invariant failure in one bounded turn";
const FINAL_REPAIR_MARKER: &str = "Repair the final acceptance failure";

fn config(root: PathBuf, events: PathBuf) -> Config {
    if !events.exists() {
        if let Some(parent) = events.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&events, "{\"event\":\"run_start\"}\n").unwrap();
    }
    Config {
        workspace_root: root.clone(),
        state_dir: root.join("state"),
        eval_events_path: Some(events),
        completion_contract_path: None,
        yes: true,
        offline: false,
        context_budget: 2000,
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
        max_iterations: 6,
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
        profile: "python-cli".to_string(),
        profile_explicit: true,
        profile_inference: None,
        style: "default".to_string(),
        action: Action::Repl,
    }
}

#[derive(Clone)]
struct ScriptedClient {
    phase_replies: Arc<Mutex<VecDeque<AssistantReply>>>,
    intermediate_replies: Arc<Mutex<VecDeque<AssistantReply>>>,
    final_replies: Arc<Mutex<VecDeque<AssistantReply>>>,
    phase_fallback: AssistantReply,
    intermediate_fallback: AssistantReply,
    final_fallback: AssistantReply,
    intermediate_error_after: Option<usize>,
    intermediate_calls: Arc<Mutex<usize>>,
}

impl ScriptedClient {
    fn new(
        phase_replies: Vec<AssistantReply>,
        intermediate_replies: Vec<AssistantReply>,
        final_replies: Vec<AssistantReply>,
        phase_fallback: AssistantReply,
    ) -> Self {
        Self {
            phase_replies: Arc::new(Mutex::new(phase_replies.into())),
            intermediate_replies: Arc::new(Mutex::new(intermediate_replies.into())),
            final_replies: Arc::new(Mutex::new(final_replies.into())),
            phase_fallback,
            intermediate_fallback: AssistantReply::text("repair complete"),
            final_fallback: AssistantReply::text("repair complete"),
            intermediate_error_after: None,
            intermediate_calls: Arc::new(Mutex::new(0)),
        }
    }

    fn with_intermediate_error_after(mut self, after: usize) -> Self {
        self.intermediate_error_after = Some(after);
        self
    }
}

impl ChatClient for ScriptedClient {
    fn label(&self) -> &str {
        "issue1599-scripted"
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
        let prompt = messages
            .iter()
            .rev()
            .filter(|message| message.role == "user")
            .map(|message| message.content.trim_start())
            .find(|content| {
                !content.starts_with("Deterministic completion verification failed")
                    && !content.starts_with("Make the concrete repair")
                    && !content.starts_with("Required artifact creation is stalled")
            })
            .unwrap_or("");
        if prompt.contains(INTERMEDIATE_REPAIR_MARKER) {
            let mut calls = self.intermediate_calls.lock().unwrap();
            *calls += 1;
            if self
                .intermediate_error_after
                .is_some_and(|after| *calls > after)
            {
                anyhow::bail!("scripted intermediate repair failure after write");
            }
            drop(calls);
            let mut replies = self.intermediate_replies.lock().unwrap();
            return Ok(replies
                .pop_front()
                .unwrap_or_else(|| self.intermediate_fallback.clone()));
        }
        if prompt.contains(FINAL_REPAIR_MARKER) {
            let mut replies = self.final_replies.lock().unwrap();
            return Ok(replies
                .pop_front()
                .unwrap_or_else(|| self.final_fallback.clone()));
        }
        let mut replies = self.phase_replies.lock().unwrap();
        Ok(replies
            .pop_front()
            .unwrap_or_else(|| self.phase_fallback.clone()))
    }
}

fn tool_reply(calls: Vec<ToolCall>) -> AssistantReply {
    AssistantReply {
        content: String::new(),
        tool_calls: calls,
        prompt_tokens: None,
        completion_tokens: None,
    }
}

fn write_call(path: &str, content: &str) -> ToolCall {
    ToolCall::new("Write", json!({"path": path, "content": content}))
}

fn bash_call(command: &str) -> ToolCall {
    ToolCall::new("Bash", json!({"command": command}))
}

fn two_phase_plan() -> UltraPlan {
    UltraPlan {
        goal: GOAL.to_string(),
        profile: "python-cli".to_string(),
        style: "default".to_string(),
        intent: "create".to_string(),
        phases: vec![
            UltraPhase {
                id: "scaffold".to_string(),
                prompt: "Scaffold the Python CLI package".to_string(),
            },
            UltraPhase {
                id: "verify".to_string(),
                prompt: "Verify the Python CLI".to_string(),
            },
        ],
    }
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode()
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
fn running_as_root() -> bool {
    // SAFETY: `geteuid` takes no arguments and has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

#[cfg(unix)]
fn parse_mode(mode: &str) -> u32 {
    u32::from_str_radix(mode.trim_start_matches("0o"), 8).unwrap()
}

fn read_events(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

fn run_intermediate_scenario(
    entrypoint_content: &'static str,
    intermediate_error_after: Option<usize>,
) -> (tempfile::TempDir, anyhow::Result<String>, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let events_path = root.join(".commandagent/runs/issue1599/events.jsonl");
    let cfg = config(root.clone(), events_path.clone());
    let mut planner = ScriptedClient::new(
        vec![
            AssistantReply::text(PHASE_PLAN_PYPROJECT_ONLY),
            AssistantReply::text(PHASE_PLAN_VERIFY),
        ],
        Vec::new(),
        Vec::new(),
        AssistantReply::text(PHASE_PLAN_VERIFY),
    );
    let mut execution = ScriptedClient::new(
        vec![
            tool_reply(vec![
                write_call("pyproject.toml", PYPROJECT),
                write_call("README.md", README),
            ]),
            AssistantReply::text("verification complete"),
        ],
        vec![tool_reply(vec![write_call(
            "src/app/main.py",
            entrypoint_content,
        )])],
        Vec::new(),
        tool_reply(vec![write_call("src/app/main.py", VALID_CLI)]),
    );
    if let Some(after) = intermediate_error_after {
        execution = execution.with_intermediate_error_after(after);
    }
    let plan = two_phase_plan();
    let result = run_ultra_plan_with_ui(&mut planner, &mut execution, &plan, &cfg, &NOOP_UI);
    let entrypoint = root.join("src/app/main.py");
    (dir, result, entrypoint, events_path)
}

#[test]
fn issue1599_intermediate_model_repair_created_entrypoint_without_exec_bit_passes() {
    let (_dir, result, entrypoint, _events_path) = run_intermediate_scenario(VALID_CLI, None);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(result.unwrap(), "ultra-plan-run complete: 2 phases");
    assert_eq!(std::fs::read(&entrypoint).unwrap(), VALID_CLI.as_bytes());
    #[cfg(unix)]
    assert_ne!(mode_of(&entrypoint) & 0o111, 0);
}

fn run_final_acceptance_scenario() -> (
    tempfile::TempDir,
    PathBuf,
    anyhow::Result<String>,
    Vec<Value>,
) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let events_path = root.join(".commandagent/runs/issue1599-final/events.jsonl");
    let cfg = config(root.clone(), events_path.clone());
    let scaffold_plan = r#"{"goal":"Scaffold Python CLI","steps":[{"id":"scaffold","kind":"setup","expected_result":"pass","instruction":"Create pyproject.toml and src/app/main.py","expected_paths":["pyproject.toml","src/app/main.py"],"verify":[]}]}"#;
    let remove_plan = r#"{"goal":"Finish Python CLI","steps":[{"id":"finish","kind":"implement","expected_result":"pass","instruction":"Remove src/app/main.py","expected_paths":["pyproject.toml"],"verify":[]}]}"#;
    let mut planner = ScriptedClient::new(
        vec![
            AssistantReply::text(scaffold_plan),
            AssistantReply::text(remove_plan),
        ],
        Vec::new(),
        Vec::new(),
        AssistantReply::text(remove_plan),
    );
    let mut execution = ScriptedClient::new(
        vec![
            tool_reply(vec![
                write_call("pyproject.toml", PYPROJECT),
                write_call("src/app/main.py", VALID_CLI),
                write_call("README.md", README),
            ]),
            tool_reply(vec![bash_call("rm src/app/main.py")]),
        ],
        Vec::new(),
        vec![tool_reply(vec![write_call("src/app/main.py", VALID_CLI)])],
        AssistantReply::text("phase complete"),
    );
    execution.final_fallback = tool_reply(vec![write_call("src/app/main.py", VALID_CLI)]);
    let plan = two_phase_plan();
    let result = run_ultra_plan_with_ui(&mut planner, &mut execution, &plan, &cfg, &NOOP_UI);
    let events = read_events(&events_path);
    (dir, root, result, events)
}

#[test]
fn issue1599_final_acceptance_model_repair_created_entrypoint_without_exec_bit_passes() {
    let (_dir, root, result, events) = run_final_acceptance_scenario();
    assert!(
        events
            .iter()
            .any(|event| event["event"] == "final_acceptance_repair_start"),
        "final acceptance repair did not start: {events:#?}"
    );
    assert!(
        events.iter().any(|event| {
            event["event"] == "ultra_phase_profile_check"
                && event["ok"] == json!(false)
                && event["reason"]
                    .as_str()
                    .is_some_and(|reason| reason.contains("entrypoint missing"))
        }),
        "final phase did not fail with a missing entrypoint: {events:#?}"
    );
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(result.unwrap(), "ultra-plan-run complete: 2 phases");
    let entrypoint = root.join("src/app/main.py");
    assert_eq!(std::fs::read(&entrypoint).unwrap(), VALID_CLI.as_bytes());
    #[cfg(unix)]
    assert_ne!(mode_of(&entrypoint) & 0o111, 0);
    let final_events = events
        .iter()
        .filter(|event| {
            event["event"] == "profile_invariant_repair"
                && event["final_phase"] == json!(true)
                && event["changed"] == json!(true)
        })
        .collect::<Vec<_>>();
    assert_eq!(final_events.len(), 1, "{final_events:#?}");
    let event = final_events[0];
    assert_eq!(event["phase_id"], "verify");
    assert_eq!(event["phase_index"], 2);
    assert_eq!(event["total_phases"], 2);
    assert_eq!(event["final_phase"], json!(true));
    assert_eq!(event["method"], "deterministic");
    assert_eq!(event["changed"], json!(true));
    assert_eq!(event["ok"], json!(true));
    assert_eq!(event["bounded_repair"], json!(false));
}

#[test]
fn issue1599_missing_entrypoint_is_not_repaired_and_still_fails() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("pyproject.toml"), PYPROJECT).unwrap();
    let report = PythonCliProfile.verify_final(root, GOAL);
    assert!(!report.is_pass());
    assert!(
        report.primary_reason().contains("entrypoint missing"),
        "{}",
        report.primary_reason()
    );
    assert!(!PythonCliProfile.post_step_repair(root, GOAL).unwrap());
    assert!(
        !PythonCliProfile
            .deterministic_repair(root, GOAL, &report)
            .unwrap()
    );
    assert!(!root.join("src/app/main.py").exists());
}

#[cfg(unix)]
#[test]
fn issue1599_unreadable_entrypoint_is_not_repaired_and_still_fails() {
    if running_as_root() {
        eprintln!("skipping issue1599 unreadable-entrypoint test: running as root");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("pyproject.toml"), PYPROJECT).unwrap();
    let entrypoint = root.join("src/app/main.py");
    std::fs::create_dir_all(entrypoint.parent().unwrap()).unwrap();
    std::fs::write(&entrypoint, VALID_CLI).unwrap();
    set_mode(&entrypoint, 0o200);
    let report = PythonCliProfile.verify_final(root, GOAL);
    assert!(!report.is_pass());
    assert!(
        !PythonCliProfile
            .deterministic_repair(root, GOAL, &report)
            .unwrap()
    );
    assert_eq!(mode_of(&entrypoint) & 0o777, 0o200);
    assert!(!PythonCliProfile.post_step_repair(root, GOAL).unwrap());
    assert_eq!(mode_of(&entrypoint) & 0o777, 0o200);
    assert!(
        !PythonCliProfile
            .verify_invariant(root, GOAL, &ProfileSnapshot::None)
            .is_pass()
    );
}

#[cfg(unix)]
#[test]
fn issue1599_symlinked_entrypoint_is_not_repaired_and_still_fails() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("pyproject.toml"), PYPROJECT).unwrap();
    let entrypoint = root.join("src/app/main.py");
    std::fs::create_dir_all(entrypoint.parent().unwrap()).unwrap();
    let target = outside.path().join("outside-main.py");
    std::fs::write(&target, VALID_CLI).unwrap();
    set_mode(&target, 0o644);
    symlink(&target, &entrypoint).unwrap();
    let report = PythonCliProfile.verify_final(root, GOAL);
    assert!(!report.is_pass());
    assert!(
        !PythonCliProfile
            .deterministic_repair(root, GOAL, &report)
            .unwrap()
    );
    assert!(!PythonCliProfile.post_step_repair(root, GOAL).unwrap());
    assert_eq!(mode_of(&target) & 0o777, 0o644);
    assert!(
        !PythonCliProfile
            .verify_invariant(root, GOAL, &ProfileSnapshot::None)
            .is_pass()
    );
}

#[cfg(unix)]
#[test]
fn issue1599_symlinked_parent_directory_is_not_repaired_and_still_fails() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("pyproject.toml"), PYPROJECT).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    let target_dir = outside.path().join("pkg");
    std::fs::create_dir_all(&target_dir).unwrap();
    let target = target_dir.join("main.py");
    std::fs::write(&target, VALID_CLI).unwrap();
    set_mode(&target, 0o644);
    let app_dir = root.join("src/app");
    symlink(&target_dir, &app_dir).unwrap();
    let report = PythonCliProfile.verify_final(root, GOAL);
    assert!(!report.is_pass());
    assert!(
        !PythonCliProfile
            .deterministic_repair(root, GOAL, &report)
            .unwrap()
    );
    assert!(!PythonCliProfile.post_step_repair(root, GOAL).unwrap());
    assert_eq!(mode_of(&target) & 0o777, 0o644);
    assert!(
        std::fs::symlink_metadata(&app_dir)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(
        !PythonCliProfile
            .verify_invariant(root, GOAL, &ProfileSnapshot::None)
            .is_pass()
    );
}

#[cfg(unix)]
#[test]
fn issue1599_directory_entrypoint_is_not_repaired_and_still_fails() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("pyproject.toml"), PYPROJECT).unwrap();
    let entrypoint = root.join("src/app/main.py");
    std::fs::create_dir_all(&entrypoint).unwrap();
    let report = PythonCliProfile.verify_final(root, GOAL);
    assert!(!report.is_pass());
    assert!(
        !PythonCliProfile
            .deterministic_repair(root, GOAL, &report)
            .unwrap()
    );
    assert!(!PythonCliProfile.post_step_repair(root, GOAL).unwrap());
    assert!(
        !PythonCliProfile
            .verify_invariant(root, GOAL, &ProfileSnapshot::None)
            .is_pass()
    );
}

#[cfg(unix)]
#[test]
fn issue1599_valid_non_executable_deterministic_repair_preserves_content() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("pyproject.toml"), PYPROJECT).unwrap();
    let entrypoint = root.join("src/app/main.py");
    std::fs::create_dir_all(entrypoint.parent().unwrap()).unwrap();
    std::fs::write(&entrypoint, VALID_CLI).unwrap();
    set_mode(&entrypoint, 0o644);
    let report = PythonCliProfile.verify_final(root, GOAL);
    assert!(!report.is_pass());
    assert!(
        PythonCliProfile
            .deterministic_repair(root, GOAL, &report)
            .unwrap()
    );
    assert_eq!(std::fs::read(&entrypoint).unwrap(), VALID_CLI.as_bytes());
    assert_ne!(mode_of(&entrypoint) & 0o111, 0);
}

#[cfg(unix)]
#[test]
fn issue1599_broken_syntax_is_not_repaired_by_deterministic_repair() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("pyproject.toml"), PYPROJECT).unwrap();
    let entrypoint = root.join("src/app/main.py");
    std::fs::create_dir_all(entrypoint.parent().unwrap()).unwrap();
    std::fs::write(&entrypoint, BROKEN_CLI).unwrap();
    set_mode(&entrypoint, 0o644);
    let report = PythonCliProfile.verify_final(root, GOAL);
    assert!(!report.is_pass());
    assert!(
        !PythonCliProfile
            .deterministic_repair(root, GOAL, &report)
            .unwrap()
    );
    assert_eq!(mode_of(&entrypoint) & 0o111, 0);
    assert_eq!(std::fs::read(&entrypoint).unwrap(), BROKEN_CLI.as_bytes());
}

#[test]
fn issue1599_broken_syntax_fails_the_intermediate_phase() {
    let (_dir, result, entrypoint, _events_path) = run_intermediate_scenario(BROKEN_CLI, None);
    let error = result
        .expect_err("broken syntax must not pass the phase")
        .to_string();
    assert!(
        error.contains("profile invariant verification failed"),
        "{error}"
    );
    #[cfg(unix)]
    assert_eq!(mode_of(&entrypoint) & 0o111, 0);
    assert_eq!(std::fs::read(&entrypoint).unwrap(), BROKEN_CLI.as_bytes());
}

#[test]
fn issue1599_intermediate_model_repair_ending_in_error_still_sets_the_bit() {
    let (_dir, result, entrypoint, events_path) = run_intermediate_scenario(VALID_CLI, Some(1));
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(result.unwrap(), "ultra-plan-run complete: 2 phases");
    let events = read_events(&events_path);
    assert!(
        events.iter().any(|event| {
            event["event"] == "profile_invariant_repair"
                && event["final_phase"] == json!(false)
                && event["method"] == "model"
                && event["ok"] == json!(false)
        }),
        "model repair Err event missing: {events:#?}"
    );
    assert!(
        events.iter().any(|event| {
            event["event"] == "profile_invariant_repair"
                && event["final_phase"] == json!(false)
                && event["method"] == "deterministic"
                && event["changed"] == json!(true)
                && event["ok"] == json!(true)
        }),
        "post-error deterministic repair event missing: {events:#?}"
    );
    assert_eq!(std::fs::read(&entrypoint).unwrap(), VALID_CLI.as_bytes());
    #[cfg(unix)]
    assert_ne!(mode_of(&entrypoint) & 0o111, 0);
}

fn extension_root(corpus_app: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/corpus/apps")
        .join(corpus_app)
        .join("extension-root")
}

fn write_valid_workspace(root: &Path) {
    std::fs::write(root.join("pyproject.toml"), PYPROJECT).unwrap();
    let entrypoint = root.join("src/app/main.py");
    std::fs::create_dir_all(entrypoint.parent().unwrap()).unwrap();
    std::fs::write(&entrypoint, VALID_CLI).unwrap();
    #[cfg(unix)]
    set_mode(&entrypoint, 0o644);
}

#[cfg(unix)]
#[test]
fn issue1599_multiple_entrypoints_follow_the_same_conditions() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("pyproject.toml"), PYPROJECT).unwrap();
    for package in ["alpha", "beta"] {
        let entrypoint = root.join("src").join(package).join("main.py");
        std::fs::create_dir_all(entrypoint.parent().unwrap()).unwrap();
        std::fs::write(&entrypoint, VALID_CLI).unwrap();
        set_mode(&entrypoint, 0o644);
    }
    let report = PythonCliProfile.verify_final(root, GOAL);
    assert!(!report.is_pass());
    assert!(
        PythonCliProfile
            .deterministic_repair(root, GOAL, &report)
            .unwrap()
    );
    for package in ["alpha", "beta"] {
        let entrypoint = root.join("src").join(package).join("main.py");
        assert_ne!(mode_of(&entrypoint) & 0o111, 0);
        assert_eq!(std::fs::read(&entrypoint).unwrap(), VALID_CLI.as_bytes());
    }

    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("pyproject.toml"), PYPROJECT).unwrap();
    let alpha = root.join("src/alpha/main.py");
    std::fs::create_dir_all(alpha.parent().unwrap()).unwrap();
    std::fs::write(&alpha, VALID_CLI).unwrap();
    set_mode(&alpha, 0o644);
    let target = outside.path().join("outside-main.py");
    std::fs::write(&target, VALID_CLI).unwrap();
    set_mode(&target, 0o644);
    let beta = root.join("src/beta/main.py");
    std::fs::create_dir_all(beta.parent().unwrap()).unwrap();
    symlink(&target, &beta).unwrap();
    let report = PythonCliProfile.verify_final(root, GOAL);
    assert!(
        PythonCliProfile
            .deterministic_repair(root, GOAL, &report)
            .unwrap()
    );
    assert_ne!(mode_of(&alpha) & 0o111, 0);
    assert_eq!(mode_of(&target) & 0o777, 0o644);
    assert!(
        std::fs::symlink_metadata(&beta)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn issue1599_manifest_driven_delegates_the_content_preserving_predicate() {
    let python_root = extension_root("ultra-plan-assurance-cap");
    let overlays = load_extension_overlays(&python_root).unwrap();
    let overlay = overlays
        .into_iter()
        .find(|overlay| overlay.id() == "cap-python-cli")
        .unwrap();
    let overlay: &'static _ = Box::leak(Box::new(overlay));
    let base = descriptor_for_name("python-cli").unwrap();
    let profile = ManifestDrivenProfile::overlay("cap-python-cli", base, overlay);
    assert!(profile.deterministic_repair_preserves_content());

    let dir = tempfile::tempdir().unwrap();
    write_valid_workspace(dir.path());
    let report = PythonCliProfile.verify_final(dir.path(), GOAL);
    assert!(
        profile
            .deterministic_repair(dir.path(), GOAL, &report)
            .unwrap()
    );
    #[cfg(unix)]
    assert_ne!(mode_of(&dir.path().join("src/app/main.py")) & 0o111, 0);

    let manifests = load_extension_manifests(&python_root).unwrap();
    let loaded = manifests
        .into_iter()
        .find(|manifest| manifest.id() == "cap-standalone")
        .unwrap();
    let manifest = Box::leak(Box::new(loaded.manifest));
    let standalone = ManifestDrivenProfile::standalone("cap-standalone", manifest);
    assert!(!standalone.deterministic_repair_preserves_content());

    let dir = tempfile::tempdir().unwrap();
    write_valid_workspace(dir.path());
    let report = PythonCliProfile.verify_final(dir.path(), GOAL);
    assert!(
        !standalone
            .deterministic_repair(dir.path(), GOAL, &report)
            .unwrap()
    );
    #[cfg(unix)]
    assert_eq!(mode_of(&dir.path().join("src/app/main.py")) & 0o111, 0);
}

#[test]
fn issue1599_nextjs_profile_does_not_request_a_second_deterministic_pass() {
    assert!(!NextjsProfile.deterministic_repair_preserves_content());
    assert!(PythonCliProfile.deterministic_repair_preserves_content());
    let nextjs_root = extension_root("issue117-draft-profile");
    let overlays = load_extension_overlays(&nextjs_root).unwrap();
    let overlay = overlays
        .into_iter()
        .find(|overlay| overlay.id() == "acme-nextjs")
        .unwrap();
    let overlay: &'static _ = Box::leak(Box::new(overlay));
    let base = descriptor_for_name("nextjs").unwrap();
    let profile = ManifestDrivenProfile::overlay("acme-nextjs", base, overlay);
    assert!(!profile.deterministic_repair_preserves_content());
}

fn assert_event_order(expected: &Value, final_phase: bool) {
    let events = if final_phase {
        let (_dir, _root, result, events) = run_final_acceptance_scenario();
        assert!(result.is_ok(), "{result:?}");
        events
    } else {
        let (_dir, result, _entrypoint, events_path) = run_intermediate_scenario(VALID_CLI, None);
        assert!(result.is_ok(), "{result:?}");
        read_events(&events_path)
    };
    let observed = events
        .iter()
        .filter(|event| {
            event["event"] == "profile_invariant_repair"
                && event["final_phase"] == json!(final_phase)
        })
        .collect::<Vec<_>>();
    let expected = expected.as_array().unwrap();
    assert_eq!(observed.len(), expected.len(), "{observed:#?}");
    for (event, expected) in observed.iter().zip(expected) {
        assert_eq!(event["method"], expected["method"]);
        assert_eq!(event["changed"], expected["changed"]);
        assert_eq!(event["ok"], expected["ok"]);
        if let Some(final_expected) = expected.get("final_phase") {
            assert_eq!(event["final_phase"], *final_expected);
        }
    }
}

#[cfg(unix)]
#[test]
fn issue1599_corpus_cases_run() {
    let corpus_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/corpus/apps/issue1599-python-cli-exec-bit");
    let raw = std::fs::read_to_string(corpus_dir.join("fixtures/cases.json")).unwrap();
    let corpus: Value = serde_json::from_str(&raw).unwrap();
    for case in corpus["cases"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let state = case["state"].as_str().unwrap();
        if state == "unreadable" && running_as_root() {
            eprintln!("skipping issue1599 corpus unreadable case {id}: running as root");
            continue;
        }
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("pyproject.toml"), PYPROJECT).unwrap();
        let entrypoint = root.join("src/app/main.py");
        let content = match case["content"].as_str() {
            Some("valid") => VALID_CLI,
            Some("broken") => BROKEN_CLI,
            _ => "",
        };
        let mode = case["mode"].as_str().map(parse_mode).unwrap_or(0o644);
        let mut target = None;
        match state {
            "normal_file" | "unreadable" => {
                std::fs::create_dir_all(entrypoint.parent().unwrap()).unwrap();
                std::fs::write(&entrypoint, content).unwrap();
                set_mode(&entrypoint, mode);
            }
            "missing" => {}
            "directory" => {
                std::fs::create_dir_all(&entrypoint).unwrap();
            }
            "symlink_outside" => {
                use std::os::unix::fs::symlink;
                std::fs::create_dir_all(entrypoint.parent().unwrap()).unwrap();
                let target_path = outside.path().join("outside-main.py");
                std::fs::write(&target_path, content).unwrap();
                set_mode(&target_path, mode);
                symlink(&target_path, &entrypoint).unwrap();
                target = Some(target_path);
            }
            "symlink_parent" => {
                use std::os::unix::fs::symlink;
                std::fs::create_dir_all(root.join("src")).unwrap();
                let target_dir = outside.path().join("pkg");
                std::fs::create_dir_all(&target_dir).unwrap();
                let target_path = target_dir.join("main.py");
                std::fs::write(&target_path, content).unwrap();
                set_mode(&target_path, mode);
                symlink(&target_dir, root.join("src/app")).unwrap();
                target = Some(target_path);
            }
            other => panic!("{id}: unknown state {other}"),
        }
        let report = PythonCliProfile.verify_final(root, GOAL);
        let changed = PythonCliProfile
            .deterministic_repair(root, GOAL, &report)
            .unwrap();
        assert_eq!(
            changed,
            case["expect_deterministic_changed"].as_bool().unwrap(),
            "{id}: deterministic changed"
        );
        let bit_set = entrypoint.is_file() && mode_of(&entrypoint) & 0o111 != 0;
        assert_eq!(
            bit_set,
            case["expect_bit_set"].as_bool().unwrap(),
            "{id}: bit set"
        );
        assert_eq!(
            PythonCliProfile
                .verify_invariant(root, GOAL, &ProfileSnapshot::None)
                .is_pass(),
            case["expect_invariant_pass"].as_bool().unwrap(),
            "{id}: invariant pass"
        );
        if let Some(expected_target_mode) = case["expect_target_mode"].as_str() {
            let target = target.as_ref().expect("target path");
            assert_eq!(
                mode_of(target) & 0o777,
                parse_mode(expected_target_mode),
                "{id}: target mode"
            );
        }
        if case["expect_content_preserved"].as_bool() == Some(true) {
            assert_eq!(
                std::fs::read(&entrypoint).unwrap(),
                content.as_bytes(),
                "{id}: content preserved"
            );
        }
    }
    assert_event_order(&corpus["event_order"]["intermediate"], false);
    assert_event_order(&corpus["event_order"]["final_acceptance"], true);
}

#[cfg(unix)]
#[test]
fn issue1599_python_cli_overlay_through_manifest_driven_completes_repair() {
    let extension_root = extension_root("ultra-plan-assurance-cap");
    commandagent::planner::extension_profiles::register(&extension_root).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let events_path = root.join(".commandagent/runs/issue1599-overlay/events.jsonl");
    let cfg = config(root.clone(), events_path);
    let scaffold_plan = r#"{"goal":"Scaffold Python CLI","steps":[{"id":"scaffold","kind":"setup","expected_result":"pass","instruction":"Create pyproject.toml and docs/usage.md","expected_paths":["pyproject.toml","docs/usage.md"],"verify":[]}]}"#;
    let verify_plan = r#"{"goal":"Verify Python CLI","steps":[{"id":"verify","kind":"verify","expected_result":"pass","instruction":"Verify Python CLI syntax","expected_paths":["pyproject.toml","docs/usage.md","src/app/main.py"],"verify":["python3 -m compileall -q src"]}]}"#;
    let mut planner = ScriptedClient::new(
        vec![
            AssistantReply::text(scaffold_plan),
            AssistantReply::text(verify_plan),
        ],
        Vec::new(),
        Vec::new(),
        AssistantReply::text(verify_plan),
    );
    let mut execution = ScriptedClient::new(
        vec![
            tool_reply(vec![
                write_call("pyproject.toml", PYPROJECT),
                write_call("docs/usage.md", "Run `python3 -m app.main`.\n"),
                write_call("README.md", README),
            ]),
            AssistantReply::text("verification complete"),
        ],
        vec![tool_reply(vec![write_call("src/app/main.py", VALID_CLI)])],
        Vec::new(),
        tool_reply(vec![write_call("src/app/main.py", VALID_CLI)]),
    );
    let plan = UltraPlan {
        goal: GOAL.to_string(),
        profile: "cap-python-cli".to_string(),
        style: "default".to_string(),
        intent: "create".to_string(),
        phases: vec![
            UltraPhase {
                id: "scaffold".to_string(),
                prompt: "Scaffold the Python CLI package".to_string(),
            },
            UltraPhase {
                id: "verify".to_string(),
                prompt: "Verify the Python CLI".to_string(),
            },
        ],
    };
    let result = run_ultra_plan_with_ui(&mut planner, &mut execution, &plan, &cfg, &NOOP_UI);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(result.unwrap(), "ultra-plan-run complete: 2 phases");
    #[cfg(unix)]
    assert_ne!(mode_of(&root.join("src/app/main.py")) & 0o111, 0);
}
