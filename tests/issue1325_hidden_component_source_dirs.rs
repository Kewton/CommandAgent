//! Issue #1325: a source directory named `target` (or `node_modules`,
//! `coverage`, `.next`, `__pycache__`, `.cache`) is hidden from every tool and
//! one refusal ends the run. These tests pin the two changes:
//!
//! - a hidden-component refusal is typed and recoverable, while the refusals
//!   that already had a type (credential, engine-private) and the extension
//!   directory refusal keep their current recoverability;
//! - in a Git workspace, a path that Git tracks at the run's start commit is
//!   visible through the component name; untracked build output stays hidden.
//!   Outside Git, only a blocked name next to its ecosystem marker stays
//!   hidden.
//!
//! Every repository is a disposable temporary directory; no real provider is
//! reached, and no `Bash` tool runs (Git is invoked through `std::process`).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::minimal_loop::loop_run::{
    RunSessionOutcome, RunStopReason, run_session_with_outcome_with_ui,
};
use commandagent::mode::ExecutionMode;
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, SessionSnapshot, ToolCall};
use commandagent::tools::registry::{
    ToolContext, ToolRegistry, ToolSpec, recoverable_tool_error, tool_error_kind,
};
use commandagent::tools::tracked_paths::begin_run;
use commandagent::tools::workspace_policy::{
    WorkspacePolicy, ensure_tool_path_allowed, hidden_component_from_error,
};
use commandagent::tui::NOOP_UI;
use serde_json::{Value, json};

const NUM_PREDICT: usize = 100;

fn config(root: &Path, events: PathBuf) -> Config {
    Config {
        workspace_root: root.to_path_buf(),
        state_dir: root.join("state"),
        eval_events_path: Some(events),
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
        num_predict: NUM_PREDICT,
        max_iterations: 8,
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

#[derive(Clone)]
struct ScriptedClient {
    replies: Arc<Mutex<VecDeque<AssistantReply>>>,
    requests: Arc<Mutex<Vec<Vec<ConversationMessage>>>>,
}

impl ChatClient for ScriptedClient {
    fn label(&self) -> &str {
        "scripted"
    }

    fn boxed_clone(&self) -> Box<dyn ChatClient> {
        Box::new(self.clone())
    }

    fn supports_native_tools(&self, _model: &str) -> bool {
        true
    }

    fn chat(
        &mut self,
        _model: &str,
        messages: &[ConversationMessage],
        _tools: &[ToolSpec],
        _native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        self.requests.lock().unwrap().push(messages.to_vec());
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("scripted client exhausted"))
    }
}

struct LoopRun {
    _dir: tempfile::TempDir,
    result: Result<RunSessionOutcome, String>,
    requests: Vec<Vec<ConversationMessage>>,
    events: Vec<Value>,
}

impl LoopRun {
    fn outcome(&self) -> &RunSessionOutcome {
        self.result
            .as_ref()
            .unwrap_or_else(|error| panic!("the run ended early: {error}"))
    }

    fn tool_feedback(&self) -> String {
        self.requests
            .iter()
            .flatten()
            .filter(|message| message.role == "tool")
            .map(|message| message.content.clone())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn event_kinds(&self) -> Vec<String> {
        self.events
            .iter()
            .filter_map(|event| {
                event
                    .get("error_kind")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect()
    }

    fn has_loop_stop(&self) -> bool {
        self.events
            .iter()
            .any(|event| event["event"] == "loop_stop")
    }
}

fn run_loop<F>(replies: Vec<AssistantReply>, setup: F) -> LoopRun
where
    F: FnOnce(&Path),
{
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    setup(&root);
    let events_path = root.join("events.jsonl");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let mut client = ScriptedClient {
        replies: Arc::new(Mutex::new(VecDeque::from(replies))),
        requests: Arc::clone(&requests),
    };
    let result = run_session_with_outcome_with_ui(
        &mut client,
        &mut SessionSnapshot::new(),
        "Exercise a source directory named target.",
        &[],
        &config(&root, events_path.clone()),
        &NOOP_UI,
    )
    .map_err(|error| format!("{error:#}"));
    let events = std::fs::read_to_string(&events_path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect();
    let requests = requests.lock().unwrap().clone();
    LoopRun {
        _dir: dir,
        result,
        requests,
        events,
    }
}

fn read_reply(id: usize, path: &str) -> AssistantReply {
    AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall {
            id: format!("call-{id}"),
            name: "Read".to_string(),
            arguments: json!({ "path": path }),
        }],
        prompt_tokens: None,
        completion_tokens: None,
    }
}

fn final_reply(text: &str) -> AssistantReply {
    AssistantReply::text(text)
}

fn git(root: &Path, arguments: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {arguments:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn init_repo(root: &Path) {
    git(root, &["init", "-q"]);
}

fn commit(root: &Path, paths: &[&str], message: &str) {
    let mut add = vec!["add", "--"];
    add.extend_from_slice(paths);
    git(root, &add);
    git(
        root,
        &[
            "-c",
            "user.name=CommandAgent Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            message,
        ],
    );
}

fn write(root: &Path, relative: &str, content: &str) -> PathBuf {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, content).unwrap();
    path
}

fn context(root: &Path) -> ToolContext {
    ToolContext {
        root: root.to_path_buf(),
        mode: ExecutionMode::Act,
        auto_approve: true,
        interactive_approval: false,
        offline: false,
        workspace_policy: WorkspacePolicy::NormalTask,
        eval_events_path: None,
        expected_paths: Vec::new(),
        protected_paths: Vec::new(),
    }
}

fn read_tool(root: &Path, path: &str) -> anyhow::Result<String> {
    ToolRegistry::default().execute("Read", &json!({ "path": path }), &context(root))
}

fn write_tool(root: &Path, path: &str, content: &str) -> anyhow::Result<String> {
    ToolRegistry::default().execute(
        "Write",
        &json!({ "path": path, "content": content }),
        &context(root),
    )
}

fn grep_tool(root: &Path, pattern: &str) -> anyhow::Result<String> {
    ToolRegistry::default().execute("Grep", &json!({ "pattern": pattern }), &context(root))
}

fn glob_tool(root: &Path, pattern: &str) -> anyhow::Result<String> {
    ToolRegistry::default().execute("Glob", &json!({ "pattern": pattern }), &context(root))
}

/// A canonical temporary root that is really outside every Git repository, so
/// the marker table is what the policy sees.
fn non_git_root(dir: &tempfile::TempDir) -> PathBuf {
    let root = dir.path().canonicalize().unwrap();
    let inside = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .unwrap();
    assert!(
        !(inside.status.success() && String::from_utf8_lossy(&inside.stdout).trim() == "true"),
        "the temporary root must not be inside a Git repository"
    );
    root
}

fn assert_hidden(root: &Path, path: &str) {
    let error = read_tool(root, path).unwrap_err();
    assert_eq!(
        tool_error_kind(&error),
        "workspace_policy_blocked",
        "{path}"
    );
}

fn assert_visible(root: &Path, path: &str) {
    read_tool(root, path).unwrap_or_else(|error| panic!("{path} was refused: {error}"));
}

/// Acceptance 1 and the snapshot hook: the first refusal is recoverable, the
/// feedback names the component and says the path is generated output, and the
/// run continues to its final answer.
#[test]
fn hidden_component_refusal_is_recoverable_and_run_continues() {
    let run = run_loop(
        vec![
            read_reply(1, "target/notes.txt"),
            final_reply("continued after the refusal"),
        ],
        |root| {
            init_repo(root);
            write(root, "Cargo.toml", "[package]\nname = \"demo\"\n");
            commit(root, &["Cargo.toml"], "initial");
            write(root, "target/notes.txt", "generated notes\n");
        },
    );

    let outcome = run.outcome();
    assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
    assert!(outcome.final_text.contains("continued after the refusal"));
    assert!(
        run.event_kinds()
            .iter()
            .any(|kind| kind == "workspace_policy_blocked"),
        "{:?}",
        run.events
    );
    assert!(!run.has_loop_stop(), "{:?}", run.events);
    let feedback = run.tool_feedback();
    assert!(feedback.contains("`target`"), "{feedback}");
    assert!(feedback.contains("generated output"), "{feedback}");
    assert!(!feedback.contains("valid JSON object"), "{feedback}");
}

/// Acceptance 10: two identical refusals continue; the third ends the run
/// through the unchanged identical-repeat limit.
#[test]
fn two_identical_refusals_continue_and_three_end_the_run() {
    let setup = |root: &Path| {
        init_repo(root);
        write(root, "Cargo.toml", "[package]\nname = \"demo\"\n");
        commit(root, &["Cargo.toml"], "initial");
        write(root, "target/notes.txt", "generated notes\n");
    };

    let two = run_loop(
        vec![
            read_reply(1, "target/notes.txt"),
            read_reply(2, "target/notes.txt"),
            final_reply("still running"),
        ],
        setup,
    );
    assert_eq!(two.outcome().stop_reason, RunStopReason::AssistantFinal);
    assert!(two.outcome().final_text.contains("still running"));

    let three = run_loop(
        vec![
            read_reply(1, "target/notes.txt"),
            read_reply(2, "target/notes.txt"),
            read_reply(3, "target/notes.txt"),
        ],
        setup,
    );
    let error = three
        .result
        .as_ref()
        .expect_err("three identical refusals must end the run");
    assert!(error.contains("recoverable tool error repeated"), "{error}");
    assert!(error.contains("workspace_policy_blocked"), "{error}");
}

/// Acceptance 2: a tracked `tests/roots/x/target/` is readable, and a new file
/// written below the tracked directory is allowed even though the file itself
/// is untracked.
#[test]
fn tracked_target_read_and_new_write_are_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    init_repo(&root);
    write(
        &root,
        "tests/roots/x/target/module.py",
        "def tracked_module_marker():\n    return 1\n",
    );
    commit(
        &root,
        &["tests/roots/x/target/module.py"],
        "tracked fixture",
    );
    assert!(!root.join("Cargo.toml").exists());

    begin_run(&root);

    let read = read_tool(&root, "tests/roots/x/target/module.py").unwrap();
    assert!(read.contains("tracked_module_marker"), "{read}");

    write_tool(
        &root,
        "tests/roots/x/target/new_fixture.py",
        "NEW_FIXTURE = 1\n",
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("tests/roots/x/target/new_fixture.py")).unwrap(),
        "NEW_FIXTURE = 1\n"
    );
}

/// Acceptance 3: `Grep` and `Glob` return matches from the tracked directory.
#[test]
fn grep_and_glob_see_a_tracked_target_directory() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    init_repo(&root);
    write(
        &root,
        "tests/roots/x/target/module.py",
        "def tracked_grep_marker():\n    return 1\n",
    );
    commit(
        &root,
        &["tests/roots/x/target/module.py"],
        "tracked fixture",
    );
    begin_run(&root);

    let grep = grep_tool(&root, "tracked_grep_marker").unwrap();
    assert!(grep.contains("tests/roots/x/target/module.py:1"), "{grep}");

    let glob = glob_tool(&root, "tests/roots/x/target/*.py").unwrap();
    assert!(glob.contains("tests/roots/x/target/module.py"), "{glob}");
}

/// Acceptance 4: untracked build output is still refused and still skipped by
/// the walkers.
#[test]
fn untracked_build_output_stays_hidden_from_tools_and_walkers() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    init_repo(&root);
    write(&root, "Cargo.toml", "[package]\nname = \"demo\"\n");
    commit(&root, &["Cargo.toml"], "initial");
    write(&root, "target/debug/app", "build output marker\n");
    begin_run(&root);

    assert_hidden(&root, "target/debug/app");
    let glob = glob_tool(&root, "target/**/*").unwrap();
    assert!(!glob.contains("debug/app"), "{glob}");
    let grep = grep_tool(&root, "build output marker").unwrap();
    assert!(!grep.contains("target/debug"), "{grep}");
}

/// Acceptance 5: engine-private metadata and `.git` stay hidden even when Git
/// tracks them (`.commandagent/` can be tracked; `.git` itself cannot).
#[test]
fn tracked_engine_private_metadata_stays_hidden() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    init_repo(&root);
    write(&root, ".commandagent/config.json", "{}\n");
    write(&root, "notes.txt", "visible\n");
    commit(
        &root,
        &[".commandagent/config.json", "notes.txt"],
        "tracked",
    );
    begin_run(&root);

    let error = read_tool(&root, ".commandagent/config.json").unwrap_err();
    assert_eq!(tool_error_kind(&error), "workspace_policy_blocked");
    assert!(
        commandagent::tools::hidden_path::access_from_error(&error).is_some(),
        "engine-private refusals keep their type: {error:#}"
    );

    assert_hidden(&root, ".git/config");
    assert_visible(&root, "notes.txt");
}

/// Acceptance 6: a tracked `target` symlink that points outside the workspace
/// is still refused by the symlink guard.
#[cfg(unix)]
#[test]
fn tracked_target_symlink_outside_the_workspace_is_refused() {
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), "outside secret marker").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    init_repo(&root);
    std::fs::create_dir_all(root.join("target")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("secret.txt"),
        root.join("target/link.txt"),
    )
    .unwrap();
    commit(&root, &["target/link.txt"], "tracked symlink");
    begin_run(&root);

    let error = read_tool(&root, "target/link.txt").unwrap_err();
    assert_eq!(
        tool_error_kind(&error),
        "path_confinement_error",
        "{error:#}"
    );
    assert!(!error.to_string().contains("outside secret marker"));
}

/// Acceptance 7: outside Git the ecosystem marker table decides, and
/// `__pycache__`/`.cache` stay hidden everywhere.
#[test]
fn non_git_workspace_uses_the_ecosystem_marker_table() {
    let dir = tempfile::tempdir().unwrap();
    let root = non_git_root(&dir);
    begin_run(&root);

    write(&root, "plain/target/module.py", "plain\n");
    assert_visible(&root, "plain/target/module.py");

    write(&root, "rust/Cargo.toml", "[package]\nname = \"demo\"\n");
    write(&root, "rust/target/lib.rs", "rust\n");
    assert_hidden(&root, "rust/target/lib.rs");

    write(&root, "maven/pom.xml", "<project/>\n");
    write(&root, "maven/target/Main.java", "maven\n");
    assert_hidden(&root, "maven/target/Main.java");

    write(&root, "sbt/build.sbt", "name := \"demo\"\n");
    write(&root, "sbt/target/Main.scala", "sbt\n");
    assert_hidden(&root, "sbt/target/Main.scala");

    write(&root, "web/package.json", "{}\n");
    write(
        &root,
        "web/node_modules/pkg/index.js",
        "module.exports = 1;\n",
    );
    assert_hidden(&root, "web/node_modules/pkg/index.js");
    write(&root, "web/coverage/lcov.info", "coverage\n");
    assert_hidden(&root, "web/coverage/lcov.info");
    write(&root, "web/.next/build.js", "next\n");
    assert_hidden(&root, "web/.next/build.js");

    write(&root, "plain_node/node_modules/pkg/index.js", "plain\n");
    assert_visible(&root, "plain_node/node_modules/pkg/index.js");

    write(&root, "pkg/__pycache__/module.pyc", "cache\n");
    assert_hidden(&root, "pkg/__pycache__/module.pyc");
    write(&root, "pkg/.cache/data.bin", "cache\n");
    assert_hidden(&root, "pkg/.cache/data.bin");
}

/// Acceptance 8: tracking a file in the index during the run does not reveal
/// it, because the answer comes from the start commit (`HEAD`), not the index.
#[test]
fn index_tracking_during_the_run_does_not_reveal_target() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    init_repo(&root);
    write(&root, "Cargo.toml", "[package]\nname = \"demo\"\n");
    commit(&root, &["Cargo.toml"], "initial");
    write(&root, "target/debug/app", "build output marker\n");
    begin_run(&root);

    git(&root, &["add", "target/debug/app"]);
    let index = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["ls-files", "--", "target/debug/app"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&index.stdout).trim(),
        "target/debug/app",
        "the index must track the file for this test to mean anything"
    );

    assert_hidden(&root, "target/debug/app");
    let error = write_tool(&root, "target/debug/new.txt", "x\n").unwrap_err();
    assert_eq!(tool_error_kind(&error), "workspace_policy_blocked");
    assert!(!root.join("target/debug/new.txt").exists());
}

/// Acceptance 9: in a Rust workspace, a tracked `src/target/mod.rs` is
/// readable and appears in `Grep` results.
#[test]
fn tracked_source_target_is_readable_and_greppable_in_a_rust_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    init_repo(&root);
    write(&root, "Cargo.toml", "[package]\nname = \"demo\"\n");
    write(
        &root,
        "src/target/mod.rs",
        "pub fn tracked_source_marker() -> u8 { 1 }\n",
    );
    commit(
        &root,
        &["Cargo.toml", "src/target/mod.rs"],
        "tracked module",
    );
    begin_run(&root);

    let read = read_tool(&root, "src/target/mod.rs").unwrap();
    assert!(read.contains("tracked_source_marker"), "{read}");
    let grep = grep_tool(&root, "tracked_source_marker").unwrap();
    assert!(grep.contains("src/target/mod.rs:1"), "{grep}");
}

/// Acceptance 11: the credential refusal stays recoverable, the extension
/// directory refusal stays fatal, and an engine-private refusal keeps its type.
#[test]
fn credential_engine_private_and_extension_directory_refusals_keep_their_recoverability() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::write(root.join(".env"), "PRIVATE_TOKEN=H01_CANARY\n").unwrap();
    std::fs::create_dir_all(root.join(".commandagent")).unwrap();
    std::fs::write(root.join(".commandagent/state.json"), "{}\n").unwrap();

    let credential = read_tool(&root, ".env").unwrap_err();
    assert_eq!(tool_error_kind(&credential), "workspace_policy_blocked");
    assert!(
        recoverable_tool_error(&credential),
        "credential refusals stay recoverable"
    );
    assert!(!credential.to_string().contains("H01_CANARY"));

    let engine_private = read_tool(&root, ".commandagent/state.json").unwrap_err();
    assert!(commandagent::tools::hidden_path::access_from_error(&engine_private).is_some());
    assert!(recoverable_tool_error(&engine_private));

    // The extension-tool directory refusal is the plain message at
    // `src/tools/extension.rs`; it keeps no type and must stay fatal.
    let extension_directory = anyhow::anyhow!(
        "workspace_policy_blocked: extension tool WorkspacePath `data` is a directory whose nested credentials cannot be guaranteed; pass explicit workspace-relative file paths"
    );
    assert_eq!(
        tool_error_kind(&extension_directory),
        "workspace_policy_blocked"
    );
    assert!(
        !recoverable_tool_error(&extension_directory),
        "the extension directory refusal must stay fatal"
    );
}

/// Snapshot (a): the real session path creates the snapshot, so a tracked
/// `target` is readable inside a scripted run.
#[test]
fn run_session_creates_the_start_snapshot_before_tools() {
    let run = run_loop(
        vec![
            read_reply(1, "tests/roots/x/target/module.py"),
            final_reply("finished after reading"),
        ],
        |root| {
            init_repo(root);
            write(
                root,
                "tests/roots/x/target/module.py",
                "def run_session_snapshot_marker():\n    return 1\n",
            );
            commit(root, &["tests/roots/x/target/module.py"], "tracked fixture");
        },
    );

    let outcome = run.outcome();
    assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
    assert!(outcome.final_text.contains("finished after reading"));
    let tool_output = run
        .requests
        .iter()
        .flatten()
        .map(|message| message.content.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        tool_output.contains("run_session_snapshot_marker"),
        "the tracked file must be readable inside the run"
    );
}

/// Snapshot (b) and (d): a second `begin_run` re-reads the start commit, while
/// a commit made during the run is not seen by the run that already started.
#[test]
fn begin_run_refreshes_and_a_commit_during_the_run_is_not_seen() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    init_repo(&root);
    write(&root, "Cargo.toml", "[package]\nname = \"demo\"\n");
    commit(&root, &["Cargo.toml"], "initial");
    write(&root, "target/app.txt", "generated\n");

    begin_run(&root);
    assert_hidden(&root, "target/app.txt");

    commit(
        &root,
        &["target/app.txt"],
        "track the target file during the run",
    );
    assert_hidden(&root, "target/app.txt");

    begin_run(&root);
    assert_visible(&root, "target/app.txt");
}

/// Snapshot (c): without a run snapshot the policy is fail-closed, so even a
/// tracked path stays hidden.
#[test]
fn without_a_run_snapshot_the_policy_is_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    init_repo(&root);
    write(&root, "Cargo.toml", "[package]\nname = \"demo\"\n");
    write(&root, "target/app.txt", "generated\n");
    commit(&root, &["Cargo.toml", "target/app.txt"], "tracked target");

    assert_hidden(&root, "target/app.txt");
}

/// Issue #1325 review B1: a caller can pass a symlinked (non-canonical)
/// workspace root while resolved tool paths are canonical. The policy must
/// compare both sides with the same normalization; otherwise a tracked
/// `src/target/` is refused under the non-canonical root.
#[cfg(unix)]
#[test]
fn non_canonical_root_keeps_tracked_source_visible() {
    let real_dir = tempfile::tempdir().unwrap();
    let real = real_dir.path().canonicalize().unwrap();
    init_repo(&real);
    write(
        &real,
        "src/target/mod.rs",
        "pub fn non_canonical_root_marker() {}\n",
    );
    commit(&real, &["src/target/mod.rs"], "tracked module");

    let link_dir = tempfile::tempdir().unwrap();
    let root = link_dir.path().join("workspace");
    std::os::unix::fs::symlink(&real, &root).unwrap();
    begin_run(&root);

    let read = read_tool(&root, "src/target/mod.rs").unwrap();
    assert!(read.contains("non_canonical_root_marker"), "{read}");
    let grep = grep_tool(&root, "non_canonical_root_marker").unwrap();
    assert!(grep.contains("src/target/mod.rs"), "{grep}");
}

/// Issue #1325 review B1: when the root and the path cannot be related with
/// one normalization, the policy must fail closed. Before the fix the marker
/// rule was evaluated against the absolute path, so an outside `target/` with
/// no marker was allowed.
#[cfg(unix)]
#[test]
fn non_canonical_root_refuses_a_path_outside_the_workspace() {
    let real_dir = tempfile::tempdir().unwrap();
    let real = real_dir.path().canonicalize().unwrap();
    let link_dir = tempfile::tempdir().unwrap();
    let root = link_dir.path().join("workspace");
    std::os::unix::fs::symlink(&real, &root).unwrap();
    begin_run(&root);

    let outside = tempfile::tempdir().unwrap();
    let outside_root = outside.path().canonicalize().unwrap();
    write(&outside_root, "target/x.txt", "outside\n");
    let path = outside_root.join("target/x.txt");

    let error = ensure_tool_path_allowed(&root, &path, WorkspacePolicy::NormalTask).unwrap_err();
    assert!(hidden_component_from_error(&error).is_some(), "{error:#}");
}

/// Issue #1325 review B2: a tracked symlink named `target` must not make the
/// hidden name visible. Walkers follow symlinks, so `src/target -> ../.git`,
/// `-> ../.commandagent`, or `-> ../target` would expose content that the
/// component rule hides. Only ordinary files and submodule gitlinks may mark a
/// directory tracked.
#[cfg(unix)]
#[test]
fn tracked_target_symlink_does_not_expose_git_or_untracked_output() {
    fn run_case(target: &str, marker: &str, prepare: impl FnOnce(&Path)) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        init_repo(&root);
        prepare(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::os::unix::fs::symlink(target, root.join("src/target")).unwrap();
        commit(&root, &["src/target"], "tracked symlink");
        begin_run(&root);

        let grep = grep_tool(&root, marker).unwrap();
        assert!(!grep.contains("src/target"), "{target}: {grep}");
        assert!(!grep.contains(marker), "{target}: {grep}");
    }

    run_case("../.git", "repositoryformatversion", |_| {});
    run_case("../target", "untracked_build_secret_marker", |root| {
        write(root, "target/secret.txt", "untracked_build_secret_marker\n");
    });
    run_case("../.commandagent", "engine_private_secret_marker", |root| {
        write(
            root,
            ".commandagent/state.json",
            "{\"marker\":\"engine_private_secret_marker\"}\n",
        );
    });
}

/// Issue #1325 review B3: a non-UTF-8 component before a hidden name must still
/// be pushed into the prefix. Skipping it made the tracked probe look at
/// `weird/target` (a different, tracked directory) instead of
/// `weird/<non-UTF-8>/target`. The path is built without touching the file
/// system because macOS rejects non-UTF-8 names; the policy only needs the
/// path components.
#[cfg(unix)]
#[test]
fn non_utf8_component_does_not_shift_the_tracked_prefix() {
    use std::os::unix::ffi::OsStringExt;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    init_repo(&root);
    write(&root, "weird/target/placeholder.txt", "tracked decoy\n");
    commit(
        &root,
        &["weird/target/placeholder.txt"],
        "tracked decoy directory",
    );
    begin_run(&root);

    let non_utf8 = std::ffi::OsString::from_vec(b"raw-\xff".to_vec());
    let hidden_file = Path::new("weird")
        .join(&non_utf8)
        .join("target")
        .join("x.txt");

    let error =
        ensure_tool_path_allowed(&root, &root.join(&hidden_file), WorkspacePolicy::NormalTask)
            .unwrap_err();
    assert!(hidden_component_from_error(&error).is_some(), "{error:#}");
}

/// Issue #1325 review r2: when Git cannot answer, the marker rule must still
/// lstat a hidden-name component. A non-Git `plain/target -> ../.git`
/// directory symlink was visible (its parent has no marker), and `Grep`
/// followed it into `.git/config`.
#[cfg(unix)]
#[test]
fn non_git_marker_path_does_not_follow_a_target_directory_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let root = non_git_root(&dir);
    write(&root, ".git/config", "dir_symlink_secret_marker\n");
    std::fs::create_dir_all(root.join("plain")).unwrap();
    std::os::unix::fs::symlink("../.git", root.join("plain/target")).unwrap();
    begin_run(&root);

    let grep = grep_tool(&root, "dir_symlink_secret_marker").unwrap();
    assert!(!grep.contains("plain/target"), "{grep}");
    assert!(!grep.contains("dir_symlink_secret_marker"), "{grep}");
}

/// Issue #1325 review r2: the same hole with a file symlink named `target`.
#[cfg(unix)]
#[test]
fn non_git_marker_path_does_not_follow_a_target_file_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let root = non_git_root(&dir);
    write(&root, ".git/config", "file_symlink_secret_marker\n");
    std::fs::create_dir_all(root.join("plain")).unwrap();
    std::os::unix::fs::symlink("../.git/config", root.join("plain/target")).unwrap();
    begin_run(&root);

    let grep = grep_tool(&root, "file_symlink_secret_marker").unwrap();
    assert!(!grep.contains("plain/target"), "{grep}");
    assert!(!grep.contains("file_symlink_secret_marker"), "{grep}");
}

/// Issue #1325 review r2: a tracked `src/target` replaced by a symlink in the
/// working tree after the start commit must stay hidden. The Git snapshot
/// still names the tracked file, so the tracked rule alone made it visible.
#[cfg(unix)]
#[test]
fn working_tree_symlink_replacement_after_the_start_commit_stays_hidden() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    init_repo(&root);
    write(&root, "src/target/mod.rs", "pub fn replaced() {}\n");
    commit(&root, &["src/target/mod.rs"], "tracked module");
    write(&root, ".git/secret.txt", "replacement_secret_marker\n");
    begin_run(&root);

    std::fs::remove_file(root.join("src/target/mod.rs")).unwrap();
    std::fs::remove_dir(root.join("src/target")).unwrap();
    std::os::unix::fs::symlink("../.git", root.join("src/target")).unwrap();

    let grep = grep_tool(&root, "replacement_secret_marker").unwrap();
    assert!(!grep.contains("src/target"), "{grep}");
    assert!(!grep.contains("replacement_secret_marker"), "{grep}");
}

/// Issue #1325 review r2 regression guard: a non-canonical root in a non-Git
/// workspace still hides `target` next to `Cargo.toml`, as it did before.
#[cfg(unix)]
#[test]
fn non_canonical_non_git_marker_still_hides_target() {
    let real_dir = tempfile::tempdir().unwrap();
    let real = real_dir.path().canonicalize().unwrap();
    write(&real, "Cargo.toml", "[package]\nname = \"demo\"\n");
    write(&real, "target/debug/app", "build output\n");

    let link_dir = tempfile::tempdir().unwrap();
    let root = link_dir.path().join("workspace");
    std::os::unix::fs::symlink(&real, &root).unwrap();
    begin_run(&root);

    let error = read_tool(&root, "target/debug/app").unwrap_err();
    assert_eq!(
        tool_error_kind(&error),
        "workspace_policy_blocked",
        "{error:#}"
    );
}
