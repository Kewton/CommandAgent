use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::mode::ExecutionMode;
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, SessionSnapshot, ToolCall};
use commandagent::tools::registry::{ToolContext, ToolRegistry, ToolSpec};
use commandagent::tools::workspace_policy::WorkspacePolicy;
use commandagent::tools::workspace_scope::{self, ScopeGuard};
use commandagent::tui::boundary_shell::locale::GateOneLocale;
use serde_json::json;
use tempfile::TempDir;

fn scratch_tempdir() -> TempDir {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/scratch/container-tests");
    std::fs::create_dir_all(&base).unwrap();
    tempfile::Builder::new()
        .prefix("scope-")
        .tempdir_in(&base)
        .unwrap()
}

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    home: PathBuf,
    state: PathBuf,
    spill: PathBuf,
    _guard: ScopeGuard,
}

fn fixture() -> Fixture {
    let temp = scratch_tempdir();
    let base = temp.path();
    let root = base.join("workspace");
    let home = base.join("home");
    let state = home.join(".local/state/commandagent");
    let spill = base.join("spill");
    for directory in [&root, &home, &state, &spill] {
        std::fs::create_dir_all(directory).unwrap();
    }
    let guard = workspace_scope::install_for_test(true, &root, &home, &state, None, &spill);
    Fixture {
        _temp: temp,
        root,
        home,
        state,
        spill,
        _guard: guard,
    }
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
        expected_paths: vec![],
        protected_paths: vec![],
    }
}

fn fake_config(root: &Path) -> Config {
    Config {
        workspace_root: root.to_path_buf(),
        state_dir: root.join("state"),
        eval_events_path: None,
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
        max_iterations: 6,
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

#[derive(Clone)]
struct FakeModel {
    replies: Arc<Mutex<Vec<AssistantReply>>>,
}

#[derive(Clone)]
struct RecordingModel {
    replies: Arc<Mutex<Vec<AssistantReply>>>,
    requests: Arc<Mutex<Vec<Vec<ConversationMessage>>>>,
}

impl RecordingModel {
    fn new(replies: Vec<AssistantReply>) -> Self {
        Self {
            replies: Arc::new(Mutex::new(replies)),
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl ChatClient for RecordingModel {
    fn label(&self) -> &str {
        "recording"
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
        let mut replies = self.replies.lock().unwrap();
        if replies.is_empty() {
            anyhow::bail!("recording model exhausted");
        }
        Ok(replies.remove(0))
    }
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
        Ok(self.replies.lock().unwrap().remove(0))
    }
}

#[test]
fn default_prompt_and_tool_descriptions_keep_their_workspace_words() {
    let registry = ToolRegistry::default();
    let spec = registry
        .specs()
        .iter()
        .find(|spec| spec.function.name == "Read")
        .unwrap();
    assert_eq!(
        spec.function.description,
        "Read a workspace-relative file path."
    );
    assert!(!format!("{:?}", registry.specs()).contains("--workspace-scope container"));
    let messages = commandagent::minimal_loop::prompt::build_request_messages(
        &[],
        registry.specs(),
        Path::new("/workspace"),
        None,
        None,
        commandagent::minimal_loop::prompt::ToolPromptMode::Native,
    );
    assert!(messages[0].content.contains("Work only inside workspace"));
    assert!(!messages[0].content.contains("simple literal commands"));
}

#[test]
fn container_prompt_tool_descriptions_and_screen_line_describe_the_relaxation() {
    let fixture = fixture();
    let registry = ToolRegistry::default();
    for name in ["Read", "Write", "Edit"] {
        let spec = registry
            .specs()
            .iter()
            .find(|spec| spec.function.name == name)
            .unwrap();
        assert!(
            spec.function
                .description
                .contains("Absolute paths are also allowed under --workspace-scope container"),
            "{name}: {}",
            spec.function.description
        );
    }
    let messages = commandagent::minimal_loop::prompt::build_request_messages(
        &[],
        registry.specs(),
        &fixture.root,
        None,
        None,
        commandagent::minimal_loop::prompt::ToolPromptMode::Native,
    );
    assert!(
        messages[0]
            .content
            .contains("disposable container workspace scope")
    );
    let line = "In Bash, outside paths need simple literal commands: no variables, heredocs, loops, or nested shells.";
    let lines = messages[0].content.lines();
    assert_eq!(lines.filter(|text| *text == line).count(), 1);
    assert!(
        messages[0]
            .content
            .contains("absolute paths outside the workspace are allowed")
    );

    let line = commandagent::tui::presentation::render_activity_line(&json!({
        "event": "run_start",
        "workspace_scope": "container",
        "workspace_scope_container_detected": true,
    }))
    .unwrap();
    assert!(line.contains("workspace scope: container"));
    assert!(
        commandagent::tui::presentation::render_activity_line(&json!({"event": "run_start"}))
            .is_none()
    );
    workspace_scope::set_locale_for_test(GateOneLocale::Ja);
    let line = commandagent::tui::presentation::render_activity_line(&json!({
        "event": "run_start",
        "workspace_scope": "container",
        "workspace_scope_container_detected": false,
    }))
    .unwrap();
    assert!(line.contains("警告"));
}

#[test]
fn container_read_write_edit_allow_outside_paths_and_record_outside_changes() {
    let fixture = fixture();
    let workspace = fixture.root.canonicalize().unwrap();
    let base = workspace.parent().unwrap();
    let outside = base.join("outside.txt");
    std::fs::write(&outside, "alpha\nbeta\ngamma\n").unwrap();
    let registry = ToolRegistry::default();
    let context = context(&workspace);

    let read = registry
        .execute(
            "Read",
            &json!({"path": outside.to_string_lossy()}),
            &context,
        )
        .unwrap();
    assert!(read.contains("alpha"));
    assert!(read.contains("beta"));

    let created = base.join("nested/new.txt");
    registry
        .execute(
            "Write",
            &json!({
                "path": created.to_string_lossy(),
                "content": "before\n",
            }),
            &context,
        )
        .unwrap();
    assert_eq!(std::fs::read_to_string(&created).unwrap(), "before\n");

    registry
        .execute(
            "Edit",
            &json!({
                "path": created.to_string_lossy(),
                "old_string": "before",
                "new_string": "after",
            }),
            &context,
        )
        .unwrap();
    assert_eq!(std::fs::read_to_string(&created).unwrap(), "after\n");

    let missing = registry
        .execute(
            "Read",
            &json!({"path": base.join("missing.txt").to_string_lossy()}),
            &context,
        )
        .unwrap_err();
    assert!(missing.to_string().contains("read_path_missing"));

    let device = registry
        .execute("Read", &json!({"path": "/dev/null"}), &context)
        .unwrap_err();
    assert!(device.to_string().contains("not a regular file"));
}

#[test]
fn container_tools_refuse_credentials_proc_and_records() {
    let fixture = fixture();
    let context = context(&fixture.root);
    let registry = ToolRegistry::default();
    let secret_dir = fixture.home.join(".kube");
    std::fs::create_dir_all(&secret_dir).unwrap();
    let secret = secret_dir.join("config");
    std::fs::write(&secret, "fake-canary-not-a-real-key").unwrap();

    for raw in [
        secret.to_string_lossy().into_owned(),
        format!("{}/.kube/config", fixture.home.display()),
        "/proc/1/environ".to_string(),
        "/proc/self/fd/3".to_string(),
    ] {
        assert!(
            registry
                .execute("Read", &json!({"path": raw}), &context)
                .is_err(),
            "Read must refuse {raw}"
        );
        assert!(
            registry
                .execute("Write", &json!({"path": raw, "content": "x"}), &context,)
                .is_err(),
            "Write must refuse {raw}"
        );
    }

    let record = fixture.root.join(".commandagent/events.jsonl");
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    std::fs::write(&record, "{}").unwrap();
    assert!(
        registry
            .execute("Read", &json!({"path": record.to_string_lossy()}), &context)
            .is_err()
    );
    assert!(
        registry
            .execute(
                "Write",
                &json!({"path": record.to_string_lossy(), "content": "x"}),
                &context,
            )
            .is_err()
    );
    let state_file = fixture.state.join("session.json");
    std::fs::write(&state_file, "{}").unwrap();
    assert!(
        registry
            .execute(
                "Read",
                &json!({"path": state_file.to_string_lossy()}),
                &context
            )
            .is_err()
    );
    let spill_file = fixture.spill.join("bash.txt");
    std::fs::write(&spill_file, "spill").unwrap();
    assert!(
        registry
            .execute(
                "Write",
                &json!({"path": spill_file.to_string_lossy(), "content": "x"}),
                &context
            )
            .is_err()
    );
}

#[test]
fn container_write_and_edit_refuse_symlink_leaves_and_read_follows_resolved_targets() {
    let fixture = fixture();
    let workspace = fixture.root.canonicalize().unwrap();
    let base = workspace.parent().unwrap();
    let target = base.join("real.txt");
    std::fs::write(&target, "outside content\n").unwrap();
    let link = workspace.join("link.txt");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let context = context(&workspace);
    let registry = ToolRegistry::default();

    let read = registry
        .execute("Read", &json!({"path": "link.txt"}), &context)
        .unwrap();
    assert!(read.contains("outside content"));

    for tool in ["Write", "Edit"] {
        let args = if tool == "Write" {
            json!({"path": "link.txt", "content": "changed"})
        } else {
            json!({"path": "link.txt", "old_string": "outside", "new_string": "changed"})
        };
        let error = registry.execute(tool, &args, &context).unwrap_err();
        assert!(
            error.to_string().contains("symlink_write_blocked"),
            "{tool}: {error}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "outside content\n"
    );
}

#[test]
fn container_tools_refuse_dev_stdio_and_dev_fd() {
    let fixture = fixture();
    let context = context(&fixture.root);
    let registry = ToolRegistry::default();
    for raw in ["/dev/stdin", "/dev/stdout", "/dev/fd/1"] {
        assert!(
            registry
                .execute("Read", &json!({"path": raw}), &context)
                .is_err(),
            "Read must refuse {raw}"
        );
        assert!(
            registry
                .execute("Write", &json!({"path": raw, "content": "x"}), &context)
                .is_err(),
            "Write must refuse {raw}"
        );
    }
}

#[test]
fn container_write_through_symlink_parent_resolves_the_real_parent_and_allows_outside() {
    let fixture = fixture();
    let workspace = fixture.root.canonicalize().unwrap();
    let outside_dir = workspace.parent().unwrap().join("outside-dir");
    std::fs::create_dir_all(&outside_dir).unwrap();
    let link_dir = workspace.join("link-dir");
    std::os::unix::fs::symlink(&outside_dir, &link_dir).unwrap();
    let context = context(&workspace);
    let registry = ToolRegistry::default();
    registry
        .execute(
            "Write",
            &json!({"path": "link-dir/nested/created.txt", "content": "through parent\n"}),
            &context,
        )
        .unwrap();
    let real = outside_dir.join("nested/created.txt");
    assert_eq!(std::fs::read_to_string(&real).unwrap(), "through parent\n");
    assert!(workspace.join("link-dir/nested/created.txt").exists());
}

#[test]
fn container_read_honours_line_ranges_and_classifies_missing_reads() {
    let fixture = fixture();
    let base = fixture.root.canonicalize().unwrap();
    let outside = base.parent().unwrap().join("lines.txt");
    std::fs::write(&outside, "one\ntwo\nthree\n").unwrap();
    let context = context(&base);
    let registry = ToolRegistry::default();
    let read = registry
        .execute(
            "Read",
            &json!({"path": outside.to_string_lossy(), "start_line": 2, "end_line": 3}),
            &context,
        )
        .unwrap();
    assert!(read.contains("two"));
    assert!(read.contains("three"));
    let path_text = outside.to_string_lossy();
    assert!(read.contains(path_text.as_ref()), "{read}");
    let without_path = read.replace(path_text.as_ref(), "");
    assert!(!without_path.contains("one"), "{without_path}");
    let missing = registry
        .execute(
            "Read",
            &json!({"path": base.parent().unwrap().join("nope.txt").to_string_lossy()}),
            &context,
        )
        .unwrap_err();
    assert!(missing.to_string().contains("read_path_missing"));
}

#[test]
fn container_scope_reader_sites_are_the_documented_stage_one_set() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut counts = std::collections::BTreeMap::new();
    fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect(&path, out);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }
    let mut files = Vec::new();
    collect(&src, &mut files);
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        let count = text.matches("workspace_scope::is_container()").count();
        if count > 0 {
            let relative = file
                .strip_prefix(Path::new(env!("CARGO_MANIFEST_DIR")))
                .unwrap()
                .to_string_lossy()
                .to_string();
            counts.insert(relative, count);
        }
    }
    let expected = std::collections::BTreeMap::from([
        ("src/lib.rs".to_string(), 2usize),
        ("src/minimal_loop/loop_run.rs".to_string(), 2),
        ("src/minimal_loop/prompt.rs".to_string(), 1),
        ("src/tools/os_sandbox.rs".to_string(), 1),
        ("src/tools/registry.rs".to_string(), 4),
        ("src/tools/workspace_scope/env.rs".to_string(), 1),
    ]);
    assert_eq!(counts, expected);
    let headless = std::fs::read_to_string(src.join("headless_summary.rs")).unwrap();
    assert!(!headless.contains("workspace_scope::is_container"));
}

#[test]
fn container_bash_refusal_emits_the_existing_confinement_event() {
    let fixture = fixture();
    let workspace = fixture.root.canonicalize().unwrap();
    let events = workspace.parent().unwrap().join("events.jsonl");
    let mut context = context(&workspace);
    context.eval_events_path = Some(events.clone());
    let registry = ToolRegistry::default();
    let refusal = |command: &str| {
        registry
            .execute("Bash", &json!({ "command": command }), &context)
            .unwrap_err()
    };
    // The command check answers this one before the path check does; the
    // confinement event is still recorded.
    let error = refusal("cat /proc/1/environ");
    assert!(commandagent::tools::bash::environment_listing_blocked_from_error(&error));
    let error = refusal("cat /proc/1/mem");
    assert!(error.to_string().contains("bash_path_confinement_error"));
    let text = std::fs::read_to_string(&events).unwrap();
    assert!(
        text.contains("\"event\":\"bash_path_confinement_rejected\"")
            || text.contains("\"event\": \"bash_path_confinement_rejected\"")
    );
    assert!(text.contains("/proc/1/environ"));
}

#[test]
fn container_run_session_with_fake_model_allows_outside_write_and_records_it() {
    let fixture = fixture();
    let workspace = fixture.root.canonicalize().unwrap();
    let outside = workspace.parent().unwrap().join("session-outside.txt");
    let tool_reply = AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new(
            "Write",
            json!({
                "path": outside.to_string_lossy(),
                "content": "written by the fake model\n",
            }),
        )],
        prompt_tokens: None,
        completion_tokens: None,
    };
    let mut client = FakeModel {
        replies: Arc::new(Mutex::new(vec![tool_reply, AssistantReply::text("done")])),
    };
    let mut session = SessionSnapshot::new();
    let outcome = commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui(
        &mut client,
        &mut session,
        "write a file outside",
        &[],
        &fake_config(&workspace),
        &commandagent::tui::NOOP_UI,
    )
    .unwrap();
    assert_eq!(outcome.final_text, "done");
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap(),
        "written by the fake model\n"
    );
    assert!(
        outcome.changed_paths.iter().any(|path| {
            Path::new(path) == outside.canonicalize().unwrap().as_path()
                || path.as_str() == outside.to_string_lossy().as_ref()
        }),
        "{:?}",
        outcome.changed_paths
    );
}

/// Issue #1659: the repeated-read hint is decided in the loop, so it behaves
/// the same under the container workspace scope, where a Read does not reach
/// the workspace-scope repeated-read cache.
#[test]
fn container_scope_repeated_read_after_write_gets_one_hint_and_does_not_complete() {
    const HINT_MARKER: &str = "Finish with a final answer if all work is done, otherwise go on.";
    let fixture = fixture();
    let workspace = fixture.root.canonicalize().unwrap();
    let outside = workspace.parent().unwrap().join("outside-read.txt");
    let write = AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new(
            "Write",
            json!({
                "path": outside.to_string_lossy(),
                "content": "alpha\nbeta\n",
            }),
        )],
        prompt_tokens: None,
        completion_tokens: None,
    };
    let read = || AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new(
            "Read",
            json!({"path": outside.to_string_lossy()}),
        )],
        prompt_tokens: None,
        completion_tokens: None,
    };
    let mut replies = vec![write];
    replies.extend((0..8).map(|_| read()));
    let mut client = RecordingModel::new(replies);
    let mut config = fake_config(&workspace);
    config.max_iterations = 2;
    config.eval_events_path = Some(workspace.parent().unwrap().join("events.jsonl"));

    let result = commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui(
        &mut client,
        &mut SessionSnapshot::new(),
        "write a file outside and read it again",
        &[],
        &config,
        &commandagent::tui::NOOP_UI,
    );

    assert!(
        result.is_err(),
        "a repeated Read must not complete the run: {:?}",
        result.map(|outcome| outcome.final_text)
    );
    assert!(
        !client.replies.lock().unwrap().is_empty(),
        "scripted replies were exhausted instead of reaching the limit"
    );
    let requests = client.requests.lock().unwrap();
    let occurrences: usize = requests
        .iter()
        .flatten()
        .map(|message| message.content.matches(HINT_MARKER).count())
        .sum();
    assert_eq!(occurrences, 1);
}

/// The answer made before the call reaches the tool: the first command is not
/// readable and writes nothing outside the workspace, the second one does.
#[test]
fn container_run_session_relaxes_only_a_readable_bash_command() {
    let fixture = fixture();
    let workspace = fixture.root.canonicalize().unwrap();
    let outside = workspace.parent().unwrap().join("session-bash.txt");
    let refused = workspace.parent().unwrap().join("session-refused.txt");
    let bash = |command: String| AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new("Bash", json!({"command": command}))],
        prompt_tokens: None,
        completion_tokens: None,
    };
    let mut client = FakeModel {
        replies: Arc::new(Mutex::new(vec![
            bash(format!("sh -c 'echo built > {}'", refused.display())),
            bash(format!("echo built > {}", outside.display())),
            AssistantReply::text("done"),
        ])),
    };
    let mut session = SessionSnapshot::new();
    let outcome = commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui(
        &mut client,
        &mut session,
        "what does the command print?",
        &[],
        &fake_config(&workspace),
        &commandagent::tui::NOOP_UI,
    )
    .unwrap();
    assert_eq!(outcome.final_text, "done");
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "built\n");
    assert!(!refused.exists());
}

#[test]
fn default_write_path_check_runs_before_reading_content() {
    let temp = scratch_tempdir();
    let root = temp.path().join("ws");
    std::fs::create_dir_all(&root).unwrap();
    let context = context(&root);
    let registry = ToolRegistry::default();
    let error = registry
        .execute("Write", &json!({"path": "../x"}), &context)
        .unwrap_err();
    let message = error.to_string();
    assert!(
        !message.contains("missing string argument `content`"),
        "{message}"
    );
    assert!(
        message.contains("workspace")
            || message.contains("relative")
            || message.contains("outside")
            || message.contains("blocked"),
        "{message}"
    );
}

#[test]
fn shared_path_helpers_and_verify_steps_stay_strict_in_container_scope() {
    let fixture = fixture();
    let workspace = fixture.root.canonicalize().unwrap();
    let outside = workspace.parent().unwrap().join("outside-strict.txt");
    std::fs::write(&outside, "outside\n").unwrap();
    assert!(
        commandagent::tools::path_guard::resolve_existing(&workspace, "../outside-strict.txt")
            .is_err()
    );
    assert!(
        commandagent::tools::path_guard::resolve_existing_checked(
            &workspace,
            &outside.to_string_lossy()
        )
        .is_err()
    );
    let verdict =
        commandagent::tools::sensitive_path::classify_workspace_path(&workspace, &outside);
    assert!(matches!(
        verdict,
        commandagent::tools::sensitive_path::PathVerdict::Outside
    ));
}

#[test]
fn container_bash_output_suppresses_outside_annotation_but_default_keeps_it() {
    let fixture = fixture();
    let workspace = fixture.root.canonicalize().unwrap();
    let outside = workspace.parent().unwrap().join("annotation-probe");
    let command = format!("echo {}", outside.display());
    let default_output = commandagent::tools::bash::run(&command, &workspace, false).unwrap();
    assert!(
        default_output.contains("[outside workspace root — do not reference]"),
        "{default_output}"
    );
    let container_output = workspace_scope::bash_run_for_test(&command, &workspace).unwrap();
    assert!(
        !container_output.contains("[outside workspace root — do not reference]"),
        "{container_output}"
    );
}

#[test]
fn container_read_directory_listing_hides_workspace_generated_folders() {
    let fixture = fixture();
    let workspace = fixture.root.canonicalize().unwrap();
    for name in [".git", "node_modules", "target"] {
        std::fs::create_dir_all(workspace.join(name)).unwrap();
    }
    std::fs::write(workspace.join("visible.txt"), "visible\n").unwrap();
    let context = context(&workspace);
    let registry = ToolRegistry::default();
    let listing = registry
        .execute("Read", &json!({"path": "."}), &context)
        .unwrap();
    assert!(listing.contains("visible.txt"), "{listing}");
    for hidden in [".git", "node_modules", "target"] {
        assert!(
            !listing
                .lines()
                .any(|line| line.trim_end_matches('/') == hidden),
            "{listing}"
        );
    }
}

#[test]
fn stage_one_entrances_do_not_enable_container_scope() {
    use clap::Parser;
    use commandagent::cli::Cli;
    for args in [
        vec!["commandagent", "--prompt", "hi"],
        vec![
            "commandagent",
            "--resume",
            "saved-session",
            "--prompt",
            "hi",
        ],
        vec!["commandagent", "--workflow", "plan.yaml"],
        vec!["commandagent"],
    ] {
        let cli = Cli::try_parse_from(args).unwrap();
        assert_eq!(cli.workspace_scope, None);
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect(&path, out);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }
    collect(&src, &mut files);
    for file in files {
        let relative = file
            .strip_prefix(Path::new(env!("CARGO_MANIFEST_DIR")))
            .unwrap()
            .to_string_lossy()
            .to_string();
        let text = std::fs::read_to_string(&file).unwrap();
        if !matches!(
            relative.as_str(),
            "src/cli.rs"
                | "src/minimal_loop/prompt.rs"
                | "src/tools/registry.rs"
                | "src/tools/workspace_scope.rs"
        ) {
            assert!(
                !text.contains("--workspace-scope"),
                "{relative} adds a CLI spelling outside cli.rs"
            );
        }
        assert!(
            !text.contains("COMMANDAGENT_WORKSPACE_SCOPE"),
            "{relative} reads a container scope environment variable"
        );
    }
}

#[test]
fn container_tools_refuse_browser_evidence_beside_events_outside_the_workspace() {
    let fixture = fixture();
    let folder = fixture.root.parent().unwrap().join("evidence");
    std::fs::create_dir_all(&folder).unwrap();
    let _guard = workspace_scope::install_for_test(
        true,
        &fixture.root,
        &fixture.home,
        &fixture.state,
        Some(&folder.join("events.jsonl")),
        &fixture.spill,
    );
    let context = context(&fixture.root);
    let registry = ToolRegistry::default();
    for (name, refused) in [
        ("browser-readiness.json", true),
        ("browser.json", true),
        ("browser-readiness-evidence.json", true),
        ("browser-interaction.json", true),
        ("interaction-evidence.json", true),
        ("interaction.json", true),
        ("browser-screen.json", true),
        ("other.json", false),
    ] {
        let path = folder.join(name);
        std::fs::write(&path, "{}").unwrap();
        for (tool, arguments) in [
            ("Read", json!({"path": path})),
            ("Write", json!({"path": path, "content": "x"})),
        ] {
            let answer = registry.execute(tool, &arguments, &context);
            assert_eq!(answer.is_err(), refused, "{tool} {name}");
        }
    }
}

#[test]
fn docs_cover_the_required_limits_and_the_passed_variables() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let squash = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let security = squash(&std::fs::read_to_string(root.join("SECURITY.md")).unwrap());
    let en = squash(&std::fs::read_to_string(root.join("docs/guide/en/cli-reference.md")).unwrap());
    let ja = squash(&std::fs::read_to_string(root.join("docs/guide/ja/cli-reference.md")).unwrap());
    for (label, text) in [("SECURITY.md", &security), ("en", &en), ("ja", &ja)] {
        assert!(text.contains("--workspace-scope container"), "{label}");
        assert!(text.contains("/proc"), "{label}");
        for name in [
            "`http_proxy`",
            "`https_proxy`",
            "`no_proxy`",
            "`PIP_`",
            "`UV_`",
        ] {
            assert!(text.contains(name), "{label}: {name}");
        }
        for word in ["`ALL_PROXY`", "`%xx`", "`localhost,127.0.0.1`", "`apt`"] {
            assert!(text.contains(word), "{label}: {word}");
        }
    }
    assert!(security.contains("`ps eww`"));
    assert!(security.contains("`ps auxe`"));
    assert!(en.contains("`ps eww`"));
    assert!(ja.contains("`ps eww`"));
    assert!(ja.contains("記録・状態ファイルを書き換えられます"));
    assert!(security.contains("state directory that is the workspace itself"));
    assert!(en.contains("state directory that is the workspace itself"));
    assert!(ja.contains("state dir が workspace そのもの"));
    assert!(en.contains("Read resolves symlinks and checks the resolved path"));
    assert!(ja.contains("Read は symlink を実体に解決して"));
    assert!(security.contains("Read resolves symlinks and checks the resolved path"));
    let environment_limit_en = "When you use this option, treat every environment variable of the CommandAgent process, including provider keys, as readable by commands started from Bash. The text checks refuse visible `/proc/<pid>/environ` paths, but they cannot stop a program that opens such a path itself or a pathless command such as `ps eww` or `ps auxe`. Use keys that you can revoke, and only in a disposable container.";
    let environment_limit_ja = "この選択を使う時は、provider の鍵を含む CommandAgent の process の環境変数を、Bash から起動した command が読めるものとして扱ってください。文字の検査は、見える `/proc/<pid>/environ` を断りますが、program が自分で開く場合や、`ps eww`・`ps auxe` のように path を書かないコマンドは止められません。取り消せる鍵を使い、使い捨て container の中だけで使ってください。";
    let destructive_limit_en = r#"The destructive-command checks stay in force under this option. For `rm -rf`, the forms `rm -rf /...` and `rm -rf ./...` stay refused unless the command is relaxed and the text is a plain `rm` call: `rm` is the first word of a command, and the text is not inside quotes or the text of another program. A command with a backslash, parentheses, backticks, a comment, or a heredoc outside quotes stays refused too. The other texts of these checks are refused as before."#;
    let destructive_limit_ja = r#"この選択を付けても、壊すコマンドの検査はそのまま働きます。`rm -rf` のうち、`rm -rf /...` と `rm -rf ./...` の形は、コマンドが緩められていて、その文字列が素の `rm` 呼び出しである場合のほかは、断ったままです。素の呼び出しとは、`rm` がコマンドの最初の語で、引用の中やほかのプログラムに渡す文字列の中ではないものです。引用の外に backslash・丸かっこ・backtick・コメント・heredoc があるコマンドも断ったままです。この検査のほかの文字列は、今までどおり断ります。"#;
    let panic_summary_en = "The summary line does not appear when the run ends with an internal error (panic). In that case, `run_start` in `events.jsonl` shows it.";
    let panic_summary_ja = "内部エラー（panic）で終わった時の summary には、この行は出ません。その時は `events.jsonl` の `run_start` で分かります。";
    for (label, text) in [("SECURITY.md", &security), ("en", &en)] {
        assert!(text.contains(environment_limit_en), "{label}");
        assert!(text.contains(destructive_limit_en), "{label}");
        assert!(text.contains(panic_summary_en), "{label}");
    }
    assert!(ja.contains(environment_limit_ja));
    assert!(ja.contains(destructive_limit_ja));
    assert!(ja.contains(panic_summary_ja));
    let relaxed_en = [
        r#"Under `--workspace-scope container`, Bash is relaxed only for commands that can be read completely. Such a command consists of: simple commands joined by `&&`, `||`, `;`, `|`, or a newline, where a pipe leads only into programs that treat it as text or as an archive; literal words, with or without quotes; a literal `cd`; output redirection to a literal file; and `*`, `?`, `[..]` as operands of a few commands that only read. A quoted word that holds a space or a character such as `|`, `;`, `&`, `$`, or `(` is read only where it is printed, searched for, or compared as text. Relaxed: `make install`, `cp app /usr/local/bin/app`, `cd /tmp && mkdir b`. Not relaxed: `cp "$f" /tmp/`, `bash -c 'make install'`. `su`, `ssh`, `watch`, `parallel`, and similar programs are not read at all. A command that is not read completely keeps the ordinary checks and the OS confinement of Bash, and this option adds checks for it: reads of `/run/secrets` and `/var/run/secrets` are denied; `xargs` that deletes, moves, starts a shell, or starts a program named by a variable is refused; deleting, moving, or changing the rights of the workspace root itself is refused; and a word that names a protected place can be refused. The result can carry a one-line note. Text given to `python3 -c`, `node -e`, or `perl -e` and a `git commit -m` message are compared with the protected places too. In quoted text with a space that is only shown (`echo`, `printf`, a `git commit -m` message), a name without `/`, such as `.env`, is not compared."#,
        r#"Every word written in a relaxed command, every redirect target, and every `cd` folder is compared with the protected places: credential files, `/run/secrets`, `/var/run/secrets`, `/proc` process entries, and CommandAgent records and state. A path that a program builds is not seen. A parent folder of a protected place outside the workspace may be listed by name, be the destination of a new file, or be entered with `cd`; reading it recursively, unpacking into it (except `/tmp`), deleting it, moving it, or changing its rights is refused. A name inside a protected place can appear in the output of a search by name such as `find / -name pmars`. A pattern that can match a protected place, such as `ls /tmp/*` or `ls /*`, is refused."#,
        r#"A deletion or move with `xargs`, a shell that `xargs` starts, and a program that `xargs` takes from a variable are refused under this option, also after `find`, also when the rest of the command cannot be read, and also inside quoted shell text, because the targets cannot be decided from the text."#,
        r#"The text check reduces accidents; the boundary is the disposable container together with the OS sandbox. Only the places listed above are protected: deleting a system folder such as `/usr` or `/etc` is not refused. The text check does not see: - a file that a program opens itself, or a path that a program builds or selects with a pattern (`python3 -c "open('/opt/' + 'data')"`); - the text of a program that is in a file (`awk -f x.awk`), also when an earlier command wrote it (`echo '..' > run.sh && ./run.sh`); - a program other than the common search and archive tools that walks the current folder; - what a copy takes along: `cp -r . /opt/app` also copies `.env` and the records. For a relaxed command on Linux, the OS sandbox does not protect: - records and state: a program started from Bash can rewrite record and state files; - records and `.env` inside the workspace; - the credentials in the home folder against writing or deleting; - the names inside a protected folder: a program can list them, but it cannot read the contents. With `--sandbox off` or an unavailable backend only the text check applies."#,
        r#"When a command that was not relaxed is refused by the path check or fails under the OS confinement, one short line may appear in the result: it says that the command, or its segments, was handled without the relaxation. It names no cause; simple commands with literal words are more likely to be relaxed."#,
    ];
    let relaxed_ja = [
        r#"`--workspace-scope container` では、最後まで読み取れたコマンドだけ Bash の制限を緩めます。読み取れるのは、`&&`・`||`・`;`・`|`・改行でつないだ単純なコマンド（`|` の先は、受け取ったものを文字や書庫として扱うプログラムだけ）、そのまま書いた語（引用符があってもよい）、行き先をそのまま書いた `cd`、そのまま書いたファイルへの出力のリダイレクト、読むだけの一部のコマンドに渡す `*`・`?`・`[..]` です。空白や、`|`・`;`・`&`・`$`・`(` などの文字を含む引用文は、表示する文、検索する文、文字として照合する文としてだけ読み取ります。緩める例: `make install`、`cp app /usr/local/bin/app`、`cd /tmp && mkdir b`。緩めない例: `cp "$f" /tmp/`、`bash -c 'make install'`。`su`・`ssh`・`watch`・`parallel` などのプログラムは、まったく読み取りません。最後まで読み取れないコマンドには、Bash のふつうの検査と OS の隔離がそのまま掛かり、この選択はさらに次の検査を足します。`/run/secrets` と `/var/run/secrets` の読み取りを断ること、`xargs` による削除・移動と、`xargs` が shell や変数で名前を決めたプログラムを動かすことを断ること、workspace の一番上のフォルダそのものの削除・移動・権限の変更を断ること、守る場所を指す語を断りうることです。結果に 1 行の注記が付くことがあります。`python3 -c`・`node -e`・`perl -e` に渡す文と `git commit -m` の文も、守る場所と照合します。表示するだけの、空白を含む引用文（`echo`・`printf`・`git commit -m` の文）では、`.env` のように `/` のない名前は照合しません。"#,
        r#"緩めるコマンドに書かれたすべての語、リダイレクト先、`cd` の行き先を、守る場所（資格情報のファイル、`/run/secrets`、`/var/run/secrets`、`/proc` のプロセスの項目、CommandAgent の記録・状態）と照合します。プログラムが組み立てる path は見えません。workspace の外にある、守る場所の親フォルダは、名前を並べること、新しいファイルの置き場所にすること、`cd` で移ることだけができます。中まで読むこと、そこへの展開（`/tmp` を除く）、削除、移動、権限の変更は断ります。`find / -name pmars` のような名前での検索の結果には、守る場所の中の名前が出ることがあります。`ls /tmp/*` や `ls /*` のように、守る場所に一致しうる pattern は断ります。"#,
        r#"`xargs` による削除・移動、`xargs` が動かす shell、`xargs` が変数から決めるプログラムは、この選択では断ります。`find` の後でも、コマンドの残りが読み取れない時でも、引用符の中の shell の文でも同じです。対象が文字から決められないためです。"#,
        r#"文字の検査は事故を減らすもので、境界は使い捨ての container と OS サンドボックスです。守るのは上に挙げた場所だけで、`/usr` や `/etc` のような system のフォルダを消すことは断りません。 文字の検査には、次のものは見えません。 - プログラムが自分で開くファイルと、プログラムが組み立てたり pattern で選んだりする path（`python3 -c "open('/opt/' + 'data')"`） - ファイルに書かれたプログラムの文（`awk -f x.awk`）。前のコマンドが書いたものも同じです（`echo '..' > run.sh && ./run.sh`） - よく使う検索と書庫の道具のほかの、今いるフォルダを自分でたどるプログラム - 写す時に一緒に入るもの。`cp -r . /opt/app` は `.env` と記録も写します Linux では、緩めたコマンドについて、OS は次のものを守りません。 - 記録・状態。Bash から起動したプログラムは記録・状態ファイルを書き換えられます - workspace の中の記録と `.env` - ホームの資格情報への書き込みと削除 - 守るフォルダの中の名前。並べることはできますが、中身は読めません `--sandbox off` の時や backend が使えない時は、文字の検査だけになります。"#,
        r#"緩めなかったコマンドが path の検査で断られた時や、OS の隔離の下で失敗した時は、そのコマンド（または分けて動かした各部分）を緩めずに扱ったことを伝える短い 1 行が結果に出ることがあります。原因は書きません。そのまま書いた語だけの単純なコマンドは、緩められやすくなります。"#,
    ];
    for paragraph in relaxed_en {
        assert!(security.contains(paragraph), "SECURITY.md: {paragraph}");
        assert!(en.contains(paragraph), "en: {paragraph}");
    }
    for paragraph in relaxed_ja {
        assert!(ja.contains(paragraph), "ja: {paragraph}");
    }
    assert!(security.contains("The full list is in the CLI reference."));
    for row in [
        r#"| `'ab'`, `"ab"` | yes |"#,
        r#"| `\| program` when the program reads text or an archive (`grep`, `sort`, `tee`, `tar`, ..) | yes |"#,
        r#"| `find` with `-exec`, `-delete`, `-fprint`, `-fls` | no |"#,
        "| `awk` text with `system`, `getline`, `ARGV`, `@`, a single `\\|`, or a `print >` to a name that does not start with written text (`print > $1`) | no |",
        "| `python3 -m` with `pip venv pytest unittest build json.tool http.server ensurepip compileall py_compile` | yes; another module no |",
    ] {
        assert!(en.contains(row), "en: {row}");
    }
    for row in [
        r#"| `'ab'`・`"ab"` | できる |"#,
        r#"| 文字や書庫を読むプログラム（`grep`・`sort`・`tee`・`tar` など）への `\| program` | できる |"#,
        r#"| `-exec`・`-delete`・`-fprint`・`-fls` 付きの `find` | できない |"#,
        "| 守る場所の名前だけの語（`echo .env`） | 断る |",
        "| `python3 -m` に `pip venv pytest unittest build json.tool http.server ensurepip compileall py_compile` を渡す形 | できる。ほかの module はできない |",
    ] {
        assert!(ja.contains(row), "ja: {row}");
    }

    for (label, text) in [("SECURITY.md", &security), ("en", &en), ("ja", &ja)] {
        assert!(text.contains("`rm -rf`"), "{label}");
        assert!(text.contains("`ps eww`"), "{label}");
        assert!(text.contains("`ps auxe`"), "{label}");
    }
}

#[test]
fn completion_summary_without_scope_keeps_the_golden_bytes() {
    use commandagent::eval_events::{
        CompletionSnapshot, append_completion_summary, project_completion,
    };

    let temp = scratch_tempdir();
    let events = temp.path().join("run-evidence/events.jsonl");
    std::fs::create_dir_all(events.parent().unwrap()).unwrap();
    std::fs::write(&events, "").unwrap();
    let projection = project_completion(true, &CompletionSnapshot::empty());
    append_completion_summary(Some(&events), "process", None, None, "", "", &projection);
    let document = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
    assert!(!document.contains("Workspace scope:"));
    let (_, machine) = document
        .split_once("## Machine details\n\n")
        .expect("summary.md has a machine details section");
    let actual = machine
        .lines()
        .filter(|line| !line.starts_with("Host env:"))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();
    let expected = "Status: complete
Lifecycle: process
Process: REPL exited cleanly (not task status)
Session/REPL status: process_exited
Command status: completed
Command completion: completed
Task status: complete
Effective profile: missing
Prompt layout: missing
Contract origin: initial
Runtime acceptance: not_checked
Final acceptance: not_checked
Release gate: not_applicable
Requested port: missing
Evidence arbitration: missing
Depth profile: missing
completion_contract_verification_enabled=false
completion_contract_path_merge_enabled=false
completion_contract_path=missing
completion_contract_generated=false
external_contract_checked=false
external_contract_ok=false
browser_readiness_applicable=false
browser_readiness_execution_status=not_applicable
interaction_evidence_applicable=false
interaction_evidence_execution_status=not_applicable
Planner repaired: false
Planner release risk: false
Planner diagnostics: normalizations=0 retries=0 quality_warnings=0 quality_issues=0
Context truncation warning: none
Release quality completion: not_checked
Release gate reasons:
- none
Browser readiness: not_applicable
Browser readiness evidence: missing
Interaction evidence: not_applicable
Interaction evidence path: missing
State dimensions changed: none
Action hooks: none
Surface fit: missing
Text entry target: missing
Typed token: missing
Token echoed: missing
Text input state change: missing
Next action: run_acceptance_or_review_changes
Recovery next action: run_acceptance_or_review_changes
Stop reason: unknown";
    assert_eq!(actual, expected);
}

#[cfg(unix)]
mod binary_completion_summary {
    use super::*;
    use std::collections::VecDeque;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::process::{Child, Command, Output, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, Receiver};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use serde_json::json;

    enum MockMode {
        Replies(VecDeque<serde_json::Value>),
        FailChat,
        HoldChat(mpsc::Sender<Result<(), String>>),
    }

    struct MockServer {
        host: String,
        shutdown: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
    }

    impl MockServer {
        fn start(mode: MockMode) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let host = format!("http://{}", listener.local_addr().unwrap());
            listener.set_nonblocking(true).unwrap();
            let shutdown = Arc::new(AtomicBool::new(false));
            let stop = shutdown.clone();
            let handle = std::thread::spawn(move || {
                let mut mode = mode;
                while !stop.load(Ordering::Acquire) {
                    let (stream, _) = match listener.accept() {
                        Ok(connection) => connection,
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                            continue;
                        }
                        Err(_) => return,
                    };
                    serve_connection(stream, &mut mode, &stop);
                }
            });
            Self {
                host,
                shutdown,
                handle: Some(handle),
            }
        }

        fn holding_chat() -> (Self, Receiver<Result<(), String>>) {
            let (tx, rx) = mpsc::channel();
            (Self::start(MockMode::HoldChat(tx)), rx)
        }
    }

    impl Drop for MockServer {
        fn drop(&mut self) {
            self.shutdown.store(true, Ordering::Release);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn read_request(stream: &mut TcpStream) -> Option<(String, String)> {
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .ok()?;
        let mut data = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let count = stream.read(&mut buffer).ok()?;
            if count == 0 {
                return None;
            }
            data.extend_from_slice(&buffer[..count]);
            let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") else {
                continue;
            };
            let head = String::from_utf8_lossy(&data[..end]).into_owned();
            let length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if data.len() >= end + 4 + length {
                let body = String::from_utf8_lossy(&data[end + 4..end + 4 + length]).into_owned();
                return Some((head, body));
            }
        }
    }

    fn write_json(stream: &mut TcpStream, status: &str, body: &str) {
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.flush();
    }

    fn serve_connection(mut stream: TcpStream, mode: &mut MockMode, shutdown: &AtomicBool) {
        stream.set_nonblocking(false).unwrap();
        let Some((head, _body)) = read_request(&mut stream) else {
            return;
        };
        if head.starts_with("GET /api/tags ") {
            let body = json!({"models": [{"name": "test-model"}]}).to_string();
            write_json(&mut stream, "200 OK", &body);
            return;
        }
        if head.starts_with("POST /api/show ") {
            let body = json!({"capabilities": ["completion", "tools"]}).to_string();
            write_json(&mut stream, "200 OK", &body);
            return;
        }
        if !head.starts_with("POST /api/chat ") {
            write_json(&mut stream, "404 Not Found", "");
            return;
        }
        match mode {
            MockMode::Replies(replies) => {
                let message = replies
                    .pop_front()
                    .unwrap_or_else(|| json!({"role": "assistant", "content": "Done."}));
                let body =
                    json!({"model": "test-model", "message": message, "done": true}).to_string();
                write_json(&mut stream, "200 OK", &body);
            }
            MockMode::FailChat => {
                let body = json!({"error": "fake chat failure"}).to_string();
                write_json(&mut stream, "500 Internal Server Error", &body);
            }
            MockMode::HoldChat(started) => {
                let _ = started.send(Ok(()));
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\n\r\n"
                );
                let _ = stream.flush();
                let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                let mut buffer = [0u8; 128];
                while !shutdown.load(Ordering::Acquire) {
                    match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => return,
                        Ok(_) => {}
                    }
                }
            }
        }
    }

    struct ChildGuard {
        child: Option<Child>,
    }

    impl ChildGuard {
        fn wait_output(mut self) -> Output {
            self.child.take().unwrap().wait_with_output().unwrap()
        }
    }

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    struct RunPaths {
        temp: TempDir,
        work: PathBuf,
        state: PathBuf,
        home: PathBuf,
        events: PathBuf,
    }

    impl RunPaths {
        fn new() -> Self {
            let temp = scratch_tempdir();
            let work = temp.path().join("workspace");
            let state = temp.path().join("state");
            let home = temp.path().join("home");
            let tmp = temp.path().join("tmp");
            let events = temp.path().join("run-evidence/events.jsonl");
            for path in [&work, &state, &home, &tmp, events.parent().unwrap()] {
                std::fs::create_dir_all(path).unwrap();
            }
            Self {
                temp,
                work,
                state,
                home,
                events,
            }
        }

        fn command(&self, host: &str, protocol: &str, prompt: &str) -> Command {
            self.command_with(host, protocol, prompt, "ollama", false)
        }

        fn command_with_all_addresses(&self, host: &str, protocol: &str, prompt: &str) -> Command {
            self.command_with(host, protocol, prompt, "openai-compatible", true)
        }

        fn command_with(
            &self,
            host: &str,
            protocol: &str,
            prompt: &str,
            planner_provider: &str,
            all_addresses: bool,
        ) -> Command {
            let mut command = Command::new(env!("CARGO_BIN_EXE_commandagent"));
            command.args([
                "--provider",
                "ollama",
                "--model",
                "test-model",
                "--planner-provider",
                planner_provider,
                "--planner-model",
                "test-model",
                "--ollama-host",
                host,
                "--chat-timeout-secs",
                "30",
                "--tool-protocol",
                protocol,
                "--prompt",
                prompt,
                "--workspace-scope",
                "container",
                "--sandbox",
                "off",
                "--cwd",
                self.work.to_str().unwrap(),
                "--state-dir",
                self.state.to_str().unwrap(),
                "--yes",
                "--no-footer",
            ]);
            if all_addresses {
                let base_url = format!("{host}/v1");
                command.args(["--lm-studio-host", host, "--base-url", &base_url]);
            }
            command
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("HOME", &self.home)
                .env("XDG_STATE_HOME", self.home.join("state"))
                .env("TMPDIR", self.temp.path().join("tmp"))
                .env("COMMANDAGENT_EVAL_EVENTS", &self.events)
                .current_dir(&self.work)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            command
        }

        fn summary(&self) -> String {
            std::fs::read_to_string(self.events.parent().unwrap().join("summary.md")).unwrap()
        }
    }

    fn run_start(paths: &RunPaths) -> serde_json::Value {
        std::fs::read_to_string(&paths.events)
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|event| event.get("event").and_then(|value| value.as_str()) == Some("run_start"))
            .expect("run_start event")
    }

    fn expected_workspace_scope_line(run_start: &serde_json::Value) -> String {
        assert_eq!(run_start["workspace_scope"], "container");
        let detected = run_start["workspace_scope_container_detected"]
            .as_bool()
            .expect("workspace_scope_container_detected");
        let suffix = if detected {
            ""
        } else {
            " (warning: not detected as a container)"
        };
        format!(
            "Workspace scope: container (Bash, Read, Write, Edit path checks relaxed outside the workspace){suffix}"
        )
    }

    fn assert_summary_matches_run_start(paths: &RunPaths) {
        let expected = expected_workspace_scope_line(&run_start(paths));
        let summary = paths.summary();
        assert!(
            summary.lines().any(|line| line == expected),
            "missing `{expected}` in summary:\n{summary}"
        );
    }

    fn completed_replies() -> VecDeque<serde_json::Value> {
        VecDeque::from(vec![
            json!({"role": "assistant", "content": "", "tool_calls": [{"function": {"name": "Write", "arguments": {"path": "notes.md", "content": "# Notes\nA small project.\n"}}}]}),
            json!({"role": "assistant", "content": "", "tool_calls": [{"function": {"name": "Read", "arguments": {"path": "notes.md"}}}]}),
            json!({"role": "assistant", "content": "Created notes.md."}),
        ])
    }

    #[test]
    fn repeated_read_after_write_exits_nonzero_and_is_not_completed() {
        let paths = RunPaths::new();
        let mut replies = VecDeque::from(vec![json!({
            "role": "assistant",
            "content": "",
            "tool_calls": [{"function": {"name": "Write", "arguments": {"path": "notes.md", "content": "# Notes\nA small project.\n"}}}]
        })]);
        for _ in 0..100 {
            replies.push_back(json!({
                "role": "assistant",
                "content": "",
                "tool_calls": [{"function": {"name": "Read", "arguments": {"path": "notes.md"}}}]
            }));
        }
        let server = MockServer::start(MockMode::Replies(replies));
        let output = ChildGuard {
            child: Some(
                paths
                    .command_with_all_addresses(
                        &server.host,
                        "native",
                        "Create notes.md and keep reading it.",
                    )
                    .spawn()
                    .unwrap(),
            ),
        }
        .wait_output();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success(),
            "stdout:\n{stdout}\nstderr:\n{stderr}"
        );
        let combined = format!("{stdout}{stderr}");
        assert!(
            !combined.to_lowercase().contains("completed"),
            "stdout:\n{stdout}\nstderr:\n{stderr}"
        );
        let events = std::fs::read_to_string(&paths.events).unwrap_or_default();
        assert!(
            events.contains("\"event\":\"tool_execute\"")
                && events.contains("\"name\":\"Write\"")
                && events.contains("\"name\":\"Read\""),
            "{events}"
        );
    }

    #[test]
    fn completed_run_final_summary_keeps_the_container_scope_line() {
        let paths = RunPaths::new();
        let server = MockServer::start(MockMode::Replies(completed_replies()));
        let output = ChildGuard {
            child: Some(
                paths
                    .command(
                        &server.host,
                        "native",
                        "Create notes.md with a short summary.",
                    )
                    .spawn()
                    .unwrap(),
            ),
        }
        .wait_output();
        assert!(
            output.status.success(),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_summary_matches_run_start(&paths);
    }

    #[test]
    fn failed_run_final_summary_keeps_the_container_scope_line() {
        let paths = RunPaths::new();
        let server = MockServer::start(MockMode::FailChat);
        let output = ChildGuard {
            child: Some(
                paths
                    .command(&server.host, "native", "Create notes.md.")
                    .spawn()
                    .unwrap(),
            ),
        }
        .wait_output();
        assert!(
            !output.status.success(),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_summary_matches_run_start(&paths);
    }

    #[test]
    fn interrupted_run_final_summary_keeps_the_container_scope_line() {
        let paths = RunPaths::new();
        let (server, started) = MockServer::holding_chat();
        let child = paths
            .command(&server.host, "native", "Hold this request.")
            .spawn()
            .unwrap();
        let mut guard = ChildGuard { child: Some(child) };
        started
            .recv_timeout(Duration::from_secs(15))
            .expect("chat request never reached the fake server")
            .expect("fake chat request failed");
        assert!(
            paths.events.is_file(),
            "run evidence must exist before SIGINT is sent"
        );
        let pid = guard.child.as_ref().unwrap().id();
        let signal_command = format!("kill -INT {pid}");
        let signal = Command::new("sh")
            .args(["-c", &signal_command])
            .status()
            .unwrap();
        assert!(signal.success(), "failed to send SIGINT: {signal}");
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = guard.child.as_mut().unwrap().try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "commandagent did not exit after SIGINT"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        let output = guard.wait_output();
        assert_eq!(status.code(), Some(130), "{status}");
        assert_eq!(
            status.code(),
            Some(output.status.code().unwrap_or(-1)),
            "output status"
        );
        assert_summary_matches_run_start(&paths);
    }
}
