//! Issue #1264 (step 2 of #1242): a run that edits the workspace and then hits
//! the iteration limit reports `budget_exhausted:workspace_progress_recorded`
//! instead of `model_stagnation:no_progress_recorded`. Progress is a successful
//! `Write`/`Edit` (any workspace) or a non-excluded Git workspace diff against
//! the start snapshot. Pre-existing dirty files the run leaves alone, runtime
//! directories, caches, and `Bash`-only edits outside Git never count.
//!
//! Scenarios live in the synthetic corpus fixture
//! `tests/corpus/apps/workspace-progress-exhaustion/fixtures/events.jsonl` and
//! run through the public minimal loop with a scripted `ChatClient`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui;
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, SessionSnapshot, ToolCall};
use commandagent::tools::registry::ToolSpec;
use commandagent::tui::NOOP_UI;
use serde_json::{Value, json};

const FIXTURE: &str =
    include_str!("../corpus/apps/workspace-progress-exhaustion/fixtures/events.jsonl");
const PROMPT: &str = "Edit the workspace and keep checking it.";
const PROGRESS_REASON: &str = "budget_exhausted:workspace_progress_recorded";
const NO_PROGRESS_REASON: &str = "model_stagnation:no_progress_recorded";
const BLOCKER_REASON: &str = "loop_progress_exhausted";

#[derive(Clone)]
struct Flood {
    root: PathBuf,
    directory: String,
    count: usize,
    tracked: String,
}

#[derive(Clone)]
struct ScriptedClient {
    replies: Arc<Mutex<Vec<AssistantReply>>>,
    requests: Arc<Mutex<Vec<Vec<ConversationMessage>>>>,
    flood: Option<Flood>,
    flood_applied: Arc<Mutex<bool>>,
}

impl ChatClient for ScriptedClient {
    fn label(&self) -> &str {
        "scripted"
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
        self.requests.lock().unwrap().push(messages.to_vec());
        self.apply_flood_once();
        let mut replies = self.replies.lock().unwrap();
        if replies.is_empty() {
            anyhow::bail!("scripted client exhausted");
        }
        Ok(replies.remove(0))
    }
}

impl ScriptedClient {
    fn apply_flood_once(&self) {
        let mut applied = self.flood_applied.lock().unwrap();
        if *applied {
            return;
        }
        *applied = true;
        let Some(flood) = &self.flood else {
            return;
        };
        let directory = flood.root.join(&flood.directory);
        std::fs::create_dir_all(&directory).unwrap();
        for index in 0..flood.count {
            std::fs::write(directory.join(format!("f{index}.js")), "x").unwrap();
        }
        let tracked = flood.root.join(&flood.tracked);
        let mut content = std::fs::read_to_string(&tracked).unwrap_or_default();
        content.push_str("changed during run\n");
        std::fs::write(&tracked, content).unwrap();
    }
}

fn config(root: &Path, max_iterations: usize) -> Config {
    Config {
        workspace_root: root.to_path_buf(),
        state_dir: root.join(".commandagent/state"),
        eval_events_path: Some(root.join(".commandagent/events.jsonl")),
        completion_contract_path: None,
        yes: true,
        offline: false,
        context_budget: 100_000,
        model: "m".to_string(),
        provider: Provider::Ollama,
        tool_protocol: None,
        openai_api: OpenAiApi::ChatCompletions,
        prompt_layout: PromptLayout::Stable,
        plan_preset: PlanPreset::None,
        intent_override: None,
        planner_model: "m".to_string(),
        planner_provider: Provider::Ollama,
        planner_think: Some(OllamaThink::False),
        classifier_model: "m".to_string(),
        classifier_provider: Provider::Ollama,
        openai_compatible: None,
        ollama_host: "http://localhost:11434".to_string(),
        ollama_think: None,
        lm_studio_host: "http://localhost:1234".to_string(),
        num_predict: 100,
        max_iterations,
        recovery_plan_auto_runs: 0,
        chat_timeout_secs: 30,
        chat_timeout_source: "override:test".to_string(),
        field_sources: ConfigFieldSources::default(),
        chat_retries: 1,
        stream: false,
        resume: None,
        fresh_session: false,
        no_footer: false,
        narration: NarrationMode::Normal,
        profile: "generic".to_string(),
        profile_explicit: true,
        profile_inference: None,
        style: "default".to_string(),
        action: Action::Repl,
    }
}

fn tool_call(index: usize, call: &Value) -> ToolCall {
    let (name, arguments) = if let Some(write) = call.get("write") {
        ("Write", json!({"path": write[0], "content": write[1]}))
    } else if let Some(edit) = call.get("edit") {
        (
            "Edit",
            json!({"path": edit[0], "old_string": edit[1], "new_string": edit[2]}),
        )
    } else if let Some(command) = call.get("bash") {
        ("Bash", json!({"command": command}))
    } else if let Some(path) = call.get("read") {
        ("Read", json!({"path": path}))
    } else {
        panic!("unknown script call {call}");
    };
    ToolCall {
        id: format!("call-{index}"),
        name: name.to_string(),
        arguments,
    }
}

fn replies(script: &[Value]) -> Vec<AssistantReply> {
    let mut next_id = 0usize;
    script
        .iter()
        .map(|step| {
            let tool_calls = step
                .as_array()
                .unwrap()
                .iter()
                .map(|call| {
                    next_id += 1;
                    tool_call(next_id, call)
                })
                .collect();
            AssistantReply {
                content: String::new(),
                tool_calls,
                prompt_tokens: None,
                completion_tokens: None,
            }
        })
        .collect()
}

fn git(root: &Path, arguments: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(arguments)
        .status()
        .unwrap();
    assert!(status.success(), "git {arguments:?}");
}

fn write_files(root: &Path, files: Option<&Value>) {
    let Some(files) = files.and_then(Value::as_object) else {
        return;
    };
    for (path, content) in files {
        let full = root.join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(full, content.as_str().unwrap()).unwrap();
    }
}

fn prepare_workspace(row: &Value, root: &Path) {
    if row["git"] == true {
        git(root, &["init", "-q"]);
        if row.get("committed").is_some() {
            write_files(root, row.get("committed"));
            git(root, &["add", "-A"]);
            git(
                root,
                &[
                    "-c",
                    "user.name=CommandAgent Test",
                    "-c",
                    "user.email=test@example.invalid",
                    "commit",
                    "-q",
                    "-m",
                    "initial",
                ],
            );
        }
    }
    write_files(root, row.get("dirty"));
    write_files(root, row.get("untracked"));
}

struct Trace {
    _dir: tempfile::TempDir,
    result: Result<(), String>,
    events: Vec<Value>,
}

impl Trace {
    fn loop_stop(&self) -> &Value {
        let stops = self
            .events
            .iter()
            .filter(|event| event["event"] == "loop_stop")
            .collect::<Vec<_>>();
        assert_eq!(stops.len(), 1, "{:?}", self.events);
        stops[0]
    }

    fn error(&self) -> &str {
        self.result
            .as_ref()
            .err()
            .map(String::as_str)
            .expect("a budget-exhausted run must fail")
    }
}

fn run(row: &Value) -> Trace {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    prepare_workspace(row, &root);
    std::fs::create_dir_all(root.join(".commandagent")).unwrap();
    let flood = row.get("flood").map(|flood| Flood {
        root: root.clone(),
        directory: flood["directory"].as_str().unwrap().to_string(),
        count: flood["count"].as_u64().unwrap() as usize,
        tracked: flood["tracked"].as_str().unwrap().to_string(),
    });
    let mut client = ScriptedClient {
        replies: Arc::new(Mutex::new(replies(row["script"].as_array().unwrap()))),
        requests: Arc::new(Mutex::new(Vec::new())),
        flood,
        flood_applied: Arc::new(Mutex::new(false)),
    };
    let result = run_session_with_outcome_with_ui(
        &mut client,
        &mut SessionSnapshot::new(),
        PROMPT,
        &[],
        &config(&root, row["max_iterations"].as_u64().unwrap() as usize),
        &NOOP_UI,
    )
    .map(|_| ())
    .map_err(|error| format!("{error:#}"));
    let events = std::fs::read_to_string(root.join(".commandagent/events.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect();
    Trace {
        _dir: dir,
        result,
        events,
    }
}

fn rows() -> Vec<Value> {
    FIXTURE
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .inspect(|row| assert_eq!(row["kind"], "synthetic", "{row}"))
        .collect()
}

fn row(id: &str) -> Value {
    rows()
        .into_iter()
        .find(|row| row["id"] == id)
        .unwrap_or_else(|| panic!("missing fixture row {id}"))
}

fn assert_row(id: &str) -> Trace {
    let row = row(id);
    let trace = run(&row);
    assert!(
        trace.result.is_err(),
        "{id}: a hard budget stop stays non-zero"
    );
    let expected = row["expect"]["reason"].as_str().unwrap();
    assert_eq!(trace.loop_stop()["reason"], expected, "{id}");
    assert!(
        trace.error().starts_with(expected),
        "{id}: {}",
        trace.error()
    );
    trace
}

const ROW_IDS: [&str; 14] = [
    "write-then-exhaust",
    "bash-only-edit-in-git",
    "bash-modifies-preexisting-dirty",
    "preexisting-dirty-untouched",
    "runtime-dirs-and-cache-only",
    "zero-edits",
    "bash-only-edit-outside-git",
    "write-then-exhaust-outside-git",
    "environment-blocker-keeps-precedence",
    "node-modules-flood-with-tracked-change",
    "preexisting-dirty-deleted",
    "failing-bash-cache-only",
    "rejected-write-only",
    "rejected-bash-only",
];

#[test]
fn every_fixture_row_has_a_test() {
    let mut ids = rows()
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    ids.sort();
    let mut named = ROW_IDS.iter().map(|id| id.to_string()).collect::<Vec<_>>();
    named.sort();
    assert_eq!(ids, named);
}

#[test]
fn write_edit_then_exhaust_reports_progress_stop_reason() {
    assert_row("write-then-exhaust");
    assert_row("write-then-exhaust-outside-git");
}

#[test]
fn bash_only_edit_in_git_repo_then_exhaust_reports_progress_stop_reason() {
    assert_row("bash-only-edit-in-git");
}

#[test]
fn bash_modifying_preexisting_dirty_file_counts_as_progress() {
    assert_row("bash-modifies-preexisting-dirty");
    assert_row("preexisting-dirty-deleted");
}

#[test]
fn zero_edit_exhaustion_keeps_no_progress_recorded() {
    let trace = assert_row("zero-edits");
    assert_eq!(trace.loop_stop()["reason"], NO_PROGRESS_REASON);
}

#[test]
fn preexisting_dirty_and_untracked_files_do_not_count_as_progress() {
    let trace = assert_row("preexisting-dirty-untouched");
    assert_eq!(trace.loop_stop()["reason"], NO_PROGRESS_REASON);
}

#[test]
fn runtime_dirs_and_failing_command_caches_do_not_count_as_progress() {
    let trace = assert_row("runtime-dirs-and-cache-only");
    assert_eq!(trace.loop_stop()["reason"], NO_PROGRESS_REASON);
    let failing = assert_row("failing-bash-cache-only");
    assert_eq!(failing.loop_stop()["reason"], NO_PROGRESS_REASON);
}

#[test]
fn rejected_mutations_and_pre_execution_refusals_keep_the_old_reason() {
    let write = assert_row("rejected-write-only");
    assert_eq!(write.loop_stop()["reason"], NO_PROGRESS_REASON);
    let bash = assert_row("rejected-bash-only");
    assert_eq!(bash.loop_stop()["reason"], NO_PROGRESS_REASON);
}

#[test]
fn a_status_larger_than_the_pipe_capacity_still_detects_tracked_progress() {
    // The flood is created after the start snapshot and outside the tool
    // layer, so only the Git diff can see it. 3,000 untracked entries exceed
    // the OS pipe capacity; the status read must still finish and find the
    // tracked change instead of timing out into a fallback.
    let trace = assert_row("node-modules-flood-with-tracked-change");
    assert_eq!(trace.loop_stop()["reason"], PROGRESS_REASON);
}

#[test]
fn automatic_recovery_does_not_retry_the_new_reason() {
    let source = include_str!("../../src/planner/auto_recovery/retry.rs");
    assert!(!source.contains("budget_exhausted:workspace_progress_recorded"));
}

#[test]
fn non_git_workspace_falls_back_without_error_for_zero_edit_and_write_edit() {
    let bash_only = assert_row("bash-only-edit-outside-git");
    assert_eq!(bash_only.loop_stop()["reason"], NO_PROGRESS_REASON);
    let write = assert_row("write-then-exhaust-outside-git");
    assert_eq!(write.loop_stop()["reason"], PROGRESS_REASON);
}

#[test]
fn environment_blocker_and_required_path_keep_precedence_over_progress_reason() {
    let trace = assert_row("environment-blocker-keeps-precedence");
    assert_eq!(trace.loop_stop()["reason"], BLOCKER_REASON);
    assert!(
        trace
            .error()
            .contains("deterministic_environment_error:exit_127"),
        "{}",
        trace.error()
    );
}

#[test]
fn the_progress_reason_keeps_the_same_loop_stop_fields_as_the_old_reason() {
    let progress = assert_row("write-then-exhaust");
    let no_progress = assert_row("zero-edits");
    let keys = |value: &Value| -> BTreeSet<String> {
        value.as_object().unwrap().keys().cloned().collect()
    };
    assert_eq!(keys(progress.loop_stop()), keys(no_progress.loop_stop()));
}
