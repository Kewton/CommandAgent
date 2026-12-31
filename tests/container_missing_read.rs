use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, SessionSnapshot, ToolCall};
use commandagent::tools::registry::ToolSpec;
use commandagent::tools::workspace_scope::{self, ScopeGuard};
use serde_json::{Value, json};
use tempfile::TempDir;

fn scratch_tempdir() -> TempDir {
    let base =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("target/scratch/container-missing-read-tests");
    std::fs::create_dir_all(&base).unwrap();
    tempfile::Builder::new()
        .prefix("missing-")
        .tempdir_in(&base)
        .unwrap()
}

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    state: PathBuf,
    events: PathBuf,
    _guard: ScopeGuard,
}

fn fixture() -> Fixture {
    let temp = scratch_tempdir();
    let base = temp.path().canonicalize().unwrap();
    let root = base.join("workspace");
    let home = base.join("home");
    let state = home.join(".local/state/commandagent");
    let spill = base.join("spill");
    let events = base.join("run-evidence/events.jsonl");
    for directory in [&root, &home, &state, &spill, events.parent().unwrap()] {
        std::fs::create_dir_all(directory).unwrap();
    }
    let guard =
        workspace_scope::install_for_test(true, &root, &home, &state, Some(&events), &spill);
    Fixture {
        _temp: temp,
        root,
        state,
        events,
        _guard: guard,
    }
}

fn fake_config(root: &Path, state: &Path, events: &Path) -> Config {
    Config {
        workspace_root: root.to_path_buf(),
        state_dir: state.to_path_buf(),
        eval_events_path: Some(events.to_path_buf()),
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

enum Step {
    Reply(AssistantReply),
    Write { path: PathBuf, content: String },
    Remove(PathBuf),
}

#[derive(Clone)]
struct FakeModel {
    steps: Arc<Mutex<VecDeque<Step>>>,
}

impl FakeModel {
    fn new(steps: impl IntoIterator<Item = Step>) -> Self {
        Self {
            steps: Arc::new(Mutex::new(steps.into_iter().collect())),
        }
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
        loop {
            match self.steps.lock().unwrap().pop_front() {
                Some(Step::Write { path, content }) => {
                    std::fs::write(path, content).unwrap();
                }
                Some(Step::Remove(path)) => {
                    std::fs::remove_file(path).unwrap();
                }
                Some(Step::Reply(reply)) => return Ok(reply),
                None => panic!("fake model ran out of steps"),
            }
        }
    }
}

fn path_reply(name: &str, arguments: Value) -> Step {
    Step::Reply(AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new(name, arguments)],
        prompt_tokens: None,
        completion_tokens: None,
    })
}

fn events(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn tool_failures<'a>(events: &'a [Value], name: &str) -> Vec<&'a Value> {
    events
        .iter()
        .filter(|event| {
            event["event"] == "tool_validation_error" && event["name"].as_str() == Some(name)
        })
        .collect()
}

fn loop_stops(events: &[Value]) -> Vec<&Value> {
    events
        .iter()
        .filter(|event| event["event"] == "loop_stop")
        .collect()
}

fn repeat_counts(failures: &[&Value]) -> Vec<u64> {
    failures
        .iter()
        .map(|failure| failure["repeat_count"].as_u64().unwrap())
        .collect()
}

#[test]
fn missing_read_inside_and_outside_the_workspace_are_followed_by_another_turn() {
    let fixture = fixture();
    let outside = fixture.root.parent().unwrap().join("missing-outside.txt");
    std::fs::write(fixture.root.join("plain.txt"), "not a folder").unwrap();
    let mut client = FakeModel::new(vec![
        path_reply("Read", json!({"path": "missing-inside.txt"})),
        path_reply("Read", json!({"path": outside.to_string_lossy()})),
        path_reply("Read", json!({"path": "plain.txt/child"})),
        Step::Reply(AssistantReply::text("done")),
    ]);
    let mut session = SessionSnapshot::new();
    let outcome = commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui(
        &mut client,
        &mut session,
        "Read the missing files.",
        &[],
        &fake_config(&fixture.root, &fixture.state, &fixture.events),
        &commandagent::tui::NOOP_UI,
    )
    .unwrap();

    assert_eq!(outcome.final_text, "done");
    let all = events(&fixture.events);
    let failures = tool_failures(&all, "Read");
    assert_eq!(failures.len(), 3, "{all:?}");
    for failure in &failures {
        assert_eq!(failure["error_kind"], "read_path_missing", "{all:?}");
        assert_eq!(failure["repeat_count"], 1, "{all:?}");
    }
    assert_eq!(repeat_counts(&failures), vec![1, 1, 1], "{all:?}");
    assert!(loop_stops(&all).is_empty(), "{all:?}");
    let tool_messages: Vec<_> = session
        .messages
        .iter()
        .filter(|message| message.role == "tool" && message.name.as_deref() == Some("Read"))
        .collect();
    assert_eq!(tool_messages.len(), 3, "{:?}", session.messages);
    for message in tool_messages {
        assert!(message.content.contains("absent"), "{}", message.content);
    }
    assert!(!fixture.root.join("missing-inside.txt").exists());
    assert!(!outside.exists());
}

#[test]
fn repeated_missing_reads_of_one_path_stop_at_the_existing_limit() {
    for case in ["inside", "outside", "linked_parent"] {
        let fixture = fixture();
        let base = fixture.root.parent().unwrap().to_path_buf();
        let spellings: Vec<String> = match case {
            "inside" => {
                let missing = fixture.root.join("missing-inside.txt");
                vec![
                    "missing-inside.txt".to_string(),
                    "./missing-inside.txt".to_string(),
                    missing.to_string_lossy().into_owned(),
                    fixture
                        .root
                        .join("nested/../missing-inside.txt")
                        .to_string_lossy()
                        .into_owned(),
                ]
            }
            "outside" => {
                let missing = base.join("missing-outside.txt");
                vec![
                    missing.to_string_lossy().into_owned(),
                    format!("{}/./missing-outside.txt", base.display()),
                    base.join("sub/../missing-outside.txt")
                        .to_string_lossy()
                        .into_owned(),
                    missing.to_string_lossy().into_owned(),
                ]
            }
            "linked_parent" => {
                let outside_dir = base.join("outside-dir");
                std::fs::create_dir_all(&outside_dir).unwrap();
                let link_dir = fixture.root.join("link-dir");
                std::os::unix::fs::symlink(&outside_dir, &link_dir).unwrap();
                let missing = outside_dir.join("missing-linked.txt");
                vec![
                    "link-dir/missing-linked.txt".to_string(),
                    missing.to_string_lossy().into_owned(),
                    "./link-dir/./missing-linked.txt".to_string(),
                    format!("{}/./missing-linked.txt", outside_dir.display()),
                ]
            }
            _ => unreachable!(),
        };
        let replies = spellings
            .iter()
            .map(|path| path_reply("Read", json!({"path": path})));
        let mut client = FakeModel::new(replies);
        let mut session = SessionSnapshot::new();
        let err = commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui(
            &mut client,
            &mut session,
            "Repeat the same missing Read.",
            &[],
            &fake_config(&fixture.root, &fixture.state, &fixture.events),
            &commandagent::tui::NOOP_UI,
        )
        .unwrap_err()
        .to_string();

        assert!(
            err.contains("recoverable tool error repeated"),
            "{case}: {err}"
        );
        let all = events(&fixture.events);
        let stops = loop_stops(&all);
        assert_eq!(stops.len(), 1, "{case}: {all:?}");
        assert_eq!(
            stops[0]["reason"], "recoverable_tool_error_repeated",
            "{case}: {all:?}"
        );
        assert_eq!(stops[0]["error_kind"], "read_path_missing", "{case}");
        let failures = tool_failures(&all, "Read");
        assert_eq!(failures.len(), 3, "{case}: {all:?}");
        assert_eq!(repeat_counts(&failures), vec![1, 2, 3], "{case}: {all:?}");
    }
}

#[test]
fn a_successful_read_of_the_missing_path_clears_its_count() {
    let fixture = fixture();
    let missing = fixture.root.join("clears.txt");
    let mut client = FakeModel::new(vec![
        path_reply("Read", json!({"path": "clears.txt"})),
        path_reply("Read", json!({"path": "./clears.txt"})),
        Step::Write {
            path: missing.clone(),
            content: "now here".to_string(),
        },
        path_reply("Read", json!({"path": missing.to_string_lossy()})),
        Step::Remove(missing.clone()),
        path_reply("Read", json!({"path": missing.to_string_lossy()})),
        Step::Reply(AssistantReply::text("done")),
    ]);
    let mut session = SessionSnapshot::new();
    let outcome = commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui(
        &mut client,
        &mut session,
        "Read, succeed, then miss again.",
        &[],
        &fake_config(&fixture.root, &fixture.state, &fixture.events),
        &commandagent::tui::NOOP_UI,
    )
    .unwrap();

    assert_eq!(outcome.final_text, "done");
    let all = events(&fixture.events);
    let failures = tool_failures(&all, "Read");
    assert_eq!(failures.len(), 3, "{all:?}");
    assert_eq!(repeat_counts(&failures), vec![1, 2, 1], "{all:?}");
    assert!(loop_stops(&all).is_empty(), "{all:?}");
    assert!(
        session
            .messages
            .iter()
            .any(|message| message.content.contains("now here")),
        "{:?}",
        session.messages
    );
}
