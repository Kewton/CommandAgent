//! A relative `KEV_BLOB_DIR` starts at the process folder, and the protected
//! record place is the folder the spill store writes to.
//!
//! Each case runs in a child process of this test binary, so the variable and
//! the process folder belong to that case alone.

#![cfg(unix)]

use std::collections::VecDeque;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::mode::ExecutionMode;
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, SessionSnapshot, ToolCall};
use commandagent::tools::output_spill::{
    SpillSave, SpillStore, StreamKind, default_root, spill_root_from_env,
};
use commandagent::tools::registry::{ToolContext, ToolRegistry, ToolSpec, tool_error_kind};
use commandagent::tools::workspace_policy::WorkspacePolicy;
use commandagent::tools::workspace_scope;
use serde_json::json;

const CASE: &str = "SPILL_ROOT_CASE";
const BASE: &str = "SPILL_ROOT_BASE";

/// `base/workspace` is `--cwd`; `base/workspace/launch` is the process folder,
/// so only the record protection stands between the tools and the store.
struct Layout {
    base: PathBuf,
    workspace: PathBuf,
    launch: PathBuf,
}

impl Layout {
    fn new(base: PathBuf) -> Self {
        Self {
            workspace: base.join("workspace"),
            launch: base.join("workspace/launch"),
            base,
        }
    }
}

/// Runs `case` with `KEV_BLOB_DIR=value` from `base/launch`.
fn run_case(case: &str, value: &str) {
    let temp = tempfile::tempdir().unwrap();
    let layout = Layout::new(temp.path().canonicalize().unwrap());
    for directory in [
        layout.workspace.clone(),
        layout.launch.join("sub"),
        layout.workspace.join("elsewhere/inner"),
        layout.base.join("home"),
    ] {
        std::fs::create_dir_all(directory).unwrap();
    }
    std::os::unix::fs::symlink(
        layout.workspace.join("elsewhere/inner"),
        layout.launch.join("link"),
    )
    .unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child", "--nocapture", "--test-threads=1"])
        .env(CASE, case)
        .env(BASE, &layout.base)
        .env("KEV_BLOB_DIR", value)
        .current_dir(&layout.launch)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("case finished"),
        "{case} {value}: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn child() {
    let Ok(case) = std::env::var(CASE) else {
        return;
    };
    let layout = Layout::new(PathBuf::from(std::env::var_os(BASE).unwrap()));
    let value = std::env::var("KEV_BLOB_DIR").unwrap();
    match case.as_str() {
        "container" => container_case(&layout, &value),
        "normal" => normal_case(&layout, &value),
        "not_saved" => not_saved_case(&layout, &value),
        "no_current_dir" => no_current_dir_case(&layout),
        "unchanged" => unchanged_case(&value),
        other => panic!("unknown case {other}"),
    }
    println!("case finished");
}

/// Where the OS takes the relative value: every folder but the last one is
/// resolved as `open` resolves it.
fn os_location(value: &str) -> PathBuf {
    let probe = Path::new(value);
    // The store takes only a private folder.
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(probe)
        .unwrap();
    probe.canonicalize().unwrap()
}

fn open_store(root: &Path, id: &str) -> SpillStore {
    SpillStore::with_root(root, id, true, SystemTime::now(), None)
}

fn save(store: &SpillStore) -> PathBuf {
    let SpillSave::Saved(saved) = store.save_bash(StreamKind::Stdout, "MARKER-saved\n") else {
        panic!("save");
    };
    saved.path
}

fn context(root: &Path) -> ToolContext {
    ToolContext {
        root: root.to_path_buf(),
        mode: ExecutionMode::Act,
        auto_approve: true,
        interactive_approval: false,
        offline: true,
        workspace_policy: WorkspacePolicy::NormalTask,
        eval_events_path: None,
        expected_paths: Vec::new(),
        protected_paths: Vec::new(),
    }
}

fn install(layout: &Layout, container: bool, spill: &Path) -> workspace_scope::ScopeGuard {
    let home = layout.base.join("home");
    workspace_scope::install_for_test(
        container,
        &layout.workspace,
        &home,
        &home.join(".local/state/commandagent"),
        None,
        spill,
    )
}

fn container_case(layout: &Layout, value: &str) {
    let expected = os_location(value);
    let root = spill_root_from_env();
    assert!(root.is_absolute(), "{root:?}");
    assert_eq!(root.canonicalize().unwrap(), expected);
    let _guard = install(layout, true, &root);

    let other = open_store(&root, "sess-other");
    let theirs = save(&other).canonicalize().unwrap();
    assert!(theirs.starts_with(&expected), "{theirs:?}");
    let own = open_store(&root, "sess-own");
    let registry = ToolRegistry::default();
    registry.set_spill_handle(own.handle());
    let mine = save(&own).canonicalize().unwrap();
    let context = context(&layout.workspace);

    // The session still reads what it saved itself.
    registry
        .execute("Read", &json!({"path": mine}), &context)
        .unwrap();
    let planted = expected.join("planted.log");
    for (tool, arguments) in [
        ("Read", json!({"path": theirs})),
        ("Write", json!({"path": theirs, "content": "x"})),
        ("Write", json!({"path": mine, "content": "x"})),
        ("Write", json!({"path": planted, "content": "x"})),
    ] {
        let result = registry.execute(tool, &arguments, &context);
        let error = match result {
            Ok(output) => panic!("{tool} {arguments} must be refused, got: {output}"),
            Err(error) => error,
        };
        assert_eq!(
            tool_error_kind(&error),
            "workspace_policy_blocked",
            "{tool} {arguments}: {error:#}"
        );
    }
    assert_eq!(std::fs::read_to_string(&theirs).unwrap(), "MARKER-saved\n");
    assert_eq!(std::fs::read_to_string(&mine).unwrap(), "MARKER-saved\n");
    assert!(!planted.exists());

    // Bash is judged where the run judges it: in the loop.
    let commands = [
        format!("cat {}", theirs.display()),
        format!("rm {}", theirs.display()),
        format!("echo x > {}", planted.display()),
    ];
    let results = bash_in_loop(layout, &commands);
    assert_eq!(results.len(), commands.len(), "{results:?}");
    for (command, result) in commands.iter().zip(&results) {
        assert!(!result.contains("MARKER"), "{command}: {result}");
        assert!(
            result.contains("is a protected CommandAgent record or state location"),
            "{command}: {result}"
        );
    }
    assert_eq!(std::fs::read_to_string(&theirs).unwrap(), "MARKER-saved\n");
    assert!(!planted.exists());
}

#[derive(Clone)]
struct FakeModel {
    steps: Arc<Mutex<VecDeque<AssistantReply>>>,
}

impl ChatClient for FakeModel {
    fn label(&self) -> &str {
        "fake"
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
        _messages: &[ConversationMessage],
        _tools: &[ToolSpec],
        _native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        Ok(self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .expect("fake model ran out of steps"))
    }
}

/// The results of `commands`, each sent by the model as one Bash call.
fn bash_in_loop(layout: &Layout, commands: &[String]) -> Vec<String> {
    let mut steps: VecDeque<AssistantReply> = commands
        .iter()
        .map(|command| AssistantReply {
            content: String::new(),
            tool_calls: vec![ToolCall::new("Bash", json!({"command": command}))],
            prompt_tokens: None,
            completion_tokens: None,
        })
        .collect();
    steps.push_back(AssistantReply::text("done"));
    let mut client = FakeModel {
        steps: Arc::new(Mutex::new(steps)),
    };
    let mut session = SessionSnapshot::new();
    commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui(
        &mut client,
        &mut session,
        "Run the commands.",
        &[],
        &fake_config(layout),
        &commandagent::tui::NOOP_UI,
    )
    .unwrap();
    session
        .messages
        .into_iter()
        .filter(|message| message.role == "tool")
        .map(|message| message.content)
        .collect()
}

fn fake_config(layout: &Layout) -> Config {
    Config {
        workspace_root: layout.workspace.clone(),
        state_dir: layout.base.join("home/.local/state/commandagent"),
        eval_events_path: Some(layout.base.join("run-evidence/events.jsonl")),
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
        ollama_host: "http://127.0.0.1:9".to_string(),
        ollama_think: None,
        lm_studio_host: "http://127.0.0.1:9".to_string(),
        num_predict: 100,
        max_iterations: 10,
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
        profile_explicit: false,
        profile_inference: None,
        style: "default".to_string(),
        action: Action::Repl,
    }
}

fn normal_case(layout: &Layout, value: &str) {
    let expected = os_location(value);
    let root = spill_root_from_env();
    assert!(root.is_absolute(), "{root:?}");
    let _guard = install(layout, false, &root);
    let store = open_store(&root, "sess-own");
    let registry = ToolRegistry::default();
    registry.set_spill_handle(store.handle());
    let saved = save(&store);
    assert!(saved.is_absolute(), "{saved:?}");
    assert!(saved.canonicalize().unwrap().starts_with(&expected));
    let output = registry
        .execute("Read", &json!({"path": saved}), &context(&layout.workspace))
        .unwrap();
    assert!(output.contains("MARKER-saved"), "{output}");
}

/// Values the store did not save to before stay unsaved, also after the model
/// makes the missing folder.
fn not_saved_case(layout: &Layout, value: &str) {
    let root = spill_root_from_env();
    std::fs::create_dir_all(layout.launch.join("missing")).ok();
    if value.starts_with("missing/") {
        assert!(!root.starts_with(&layout.base), "{root:?}");
    }
    let store = open_store(&root, "sess-own");
    assert!(store.session_dir().is_none(), "{value}: {root:?}");
    assert!(!layout.launch.join("store").exists());
}

fn no_current_dir_case(layout: &Layout) {
    let gone = layout.launch.join("gone");
    std::fs::create_dir(&gone).unwrap();
    std::env::set_current_dir(&gone).unwrap();
    std::fs::remove_dir(&gone).unwrap();
    assert!(std::env::current_dir().is_err(), "the folder must be gone");
    let root = spill_root_from_env();
    assert!(root.is_absolute(), "{root:?}");
    assert!(open_store(&root, "sess-own").session_dir().is_none());

    // The stand-in place protects nothing the run works with.
    let _guard = install(layout, true, &root);
    let ordinary = layout.workspace.join("ordinary.txt");
    std::fs::write(&ordinary, "MARKER-ordinary\n").unwrap();
    ToolRegistry::default()
        .execute(
            "Read",
            &json!({"path": ordinary}),
            &context(&layout.workspace),
        )
        .unwrap();
}

fn unchanged_case(value: &str) {
    let expected = if value.trim().is_empty() {
        default_root()
    } else {
        PathBuf::from(value)
    };
    assert_eq!(spill_root_from_env(), expected);
}

#[test]
fn relative_root_is_protected_where_it_is_saved() {
    run_case("container", "store");
}

#[test]
fn relative_root_with_parent_parts_is_protected_where_it_is_saved() {
    for value in [
        "./store",
        "sub/../store",
        "../store",
        "../../workspace/store",
        "link/../store",
        "link/store",
        "sub/../link/../store",
    ] {
        run_case("container", value);
    }
}

#[test]
fn relative_root_saves_and_reads_without_the_container_scope() {
    for value in ["store", "link/../store"] {
        run_case("normal", value);
    }
}

#[test]
fn relative_values_that_saved_nothing_still_save_nothing() {
    for value in ["missing/../store", "sub/..", "sub/../.", ".", "link"] {
        run_case("not_saved", value);
    }
}

#[test]
fn without_a_process_folder_nothing_is_saved() {
    run_case("no_current_dir", "store");
}

#[test]
fn absolute_and_blank_values_are_unchanged() {
    for value in ["/nonexistent/spill", "  "] {
        run_case("unchanged", value);
    }
}
