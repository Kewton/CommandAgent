//! Issue #1657: with `--workspace-scope container`, `Read` opens the saved
//! output of its own session, and a refused record path goes back to the model.

#![cfg(unix)]

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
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
    SpillSave, SpillStore, StreamKind, quote_spill_path, spill_root_from_env,
};
use commandagent::tools::registry::{
    ToolContext, ToolRegistry, ToolSpec, recoverable_tool_error, tool_error_kind,
};
use commandagent::tools::workspace_policy::WorkspacePolicy;
use commandagent::tools::workspace_scope::{self, ScopeGuard};
use serde_json::{Value, json};
use tempfile::TempDir;

const BOUND_LINES: usize = 400;
const BOUND_BYTES: usize = 24_000;

struct Fixture {
    _temp: TempDir,
    base: PathBuf,
    root: PathBuf,
    home: PathBuf,
    state: PathBuf,
    events: PathBuf,
    spill: PathBuf,
    _guard: ScopeGuard,
}

fn fixture_with_spill(spill: Option<PathBuf>) -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let root = base.join("workspace");
    let home = base.join("home");
    let state = home.join(".local/state/commandagent");
    let events = base.join("run-evidence/events.jsonl");
    for directory in [&root, &home, &state, events.parent().unwrap()] {
        std::fs::create_dir_all(directory).unwrap();
    }
    let spill = spill.unwrap_or_else(|| base.join("spill"));
    let guard =
        workspace_scope::install_for_test(true, &root, &home, &state, Some(&events), &spill);
    Fixture {
        _temp: temp,
        base,
        root,
        home,
        state,
        events,
        spill,
        _guard: guard,
    }
}

fn fixture() -> Fixture {
    fixture_with_spill(None)
}

/// A registry that holds one session's store, as the loop does.
struct Session {
    store: SpillStore,
    registry: ToolRegistry,
    context: ToolContext,
    bash_dir: PathBuf,
    kev_dir: PathBuf,
}

fn open_store(fixture: &Fixture, id: &str) -> SpillStore {
    SpillStore::with_root(&fixture.spill, id, false, SystemTime::now(), None)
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

fn session(fixture: &Fixture) -> Session {
    let store = open_store(fixture, "sess-own");
    let registry = ToolRegistry::default();
    registry.set_spill_handle(store.handle());
    let dirs = store.allowed_read_dirs();
    assert_eq!(dirs.len(), 2, "the store must be available");
    Session {
        context: context(&fixture.root),
        bash_dir: dirs[0].clone(),
        kev_dir: dirs[1].clone(),
        store,
        registry,
    }
}

impl Session {
    fn save(&self, content: &str) -> PathBuf {
        save_in(&self.store, content)
    }

    fn read(&self, path: &Path) -> anyhow::Result<String> {
        self.registry
            .execute("Read", &json!({"path": path}), &self.context)
    }

    fn read_range(&self, path: &Path, start: usize, end: usize) -> String {
        self.registry
            .execute(
                "Read",
                &json!({"path": path, "start_line": start, "end_line": end}),
                &self.context,
            )
            .unwrap()
    }
}

fn save_in(store: &SpillStore, content: &str) -> PathBuf {
    let SpillSave::Saved(saved) = store.save_bash(StreamKind::Stdout, content) else {
        panic!("save");
    };
    saved.path.canonicalize().unwrap()
}

/// The text after the heading line.
fn body(output: &str) -> &str {
    output.split_once('\n').map_or("", |(_, body)| body)
}

fn assert_refused_record(result: anyhow::Result<String>, what: &str) {
    let error = match result {
        Ok(output) => panic!("{what} must be refused, got: {output}"),
        Err(error) => error,
    };
    assert_eq!(
        tool_error_kind(&error),
        "workspace_policy_blocked",
        "{what}: {error:#}"
    );
    assert!(recoverable_tool_error(&error), "{what}: {error:#}");
    assert!(!error.to_string().contains("MARKER"), "{what}: {error:#}");
}

#[test]
fn own_saved_output_is_read_from_both_folders() {
    let fixture = fixture();
    let session = session(&fixture);
    let saved = session.save("MARKER-own\nsecond\n");
    let output = session.read(&saved).unwrap();
    assert_eq!(body(&output), "MARKER-own\nsecond");

    let kev = session
        .store
        .save_kev_blob("blob_01", "MARKER-kev\n")
        .unwrap()
        .canonicalize()
        .unwrap();
    assert!(kev.starts_with(&session.kev_dir));
    assert_eq!(body(&session.read(&kev).unwrap()), "MARKER-kev");
}

#[test]
fn another_session_and_the_folders_are_refused() {
    let fixture = fixture();
    let session = session(&fixture);
    session.save("MARKER-own\n");
    let other = open_store(&fixture, "sess-other");
    let other_saved = save_in(&other, "MARKER-other\n");
    assert_refused_record(session.read(&other_saved), "other session");
    let through_parent = session.bash_dir.join("../..").join(
        other_saved
            .strip_prefix(other_saved.ancestors().nth(3).unwrap())
            .unwrap(),
    );
    assert_refused_record(session.read(&through_parent), "other session through ..");
    for folder in [
        fixture.spill.clone(),
        fixture.spill.join("s"),
        session.bash_dir.parent().unwrap().to_path_buf(),
        session.bash_dir.clone(),
        session.kev_dir.clone(),
        session.bash_dir.join("."),
    ] {
        assert_refused_record(session.read(&folder), &folder.display().to_string());
    }
    let sub = session.bash_dir.join("sub");
    std::fs::create_dir(&sub).unwrap();
    assert_refused_record(session.read(&sub), "a folder inside the folder");
    assert_refused_record(
        session.read(&session.bash_dir.join("999-stdout.log")),
        "a missing name in the folder",
    );
}

#[test]
fn links_in_the_folder_that_lead_elsewhere_are_refused() {
    let fixture = fixture();
    let session = session(&fixture);
    session.save("MARKER-own\n");
    let state_file = fixture.state.join("session.json");
    let ordinary = fixture.base.join("ordinary.txt");
    let ssh = fixture.home.join(".ssh");
    std::fs::create_dir_all(&ssh).unwrap();
    let credential = ssh.join("id_ed25519");
    for path in [&state_file, &ordinary, &credential] {
        std::fs::write(path, "MARKER-target\n").unwrap();
    }
    for (name, target) in [
        ("state.log", &state_file),
        ("ordinary.log", &ordinary),
        ("credential.log", &credential),
    ] {
        let link = session.bash_dir.join(name);
        std::os::unix::fs::symlink(target, &link).unwrap();
        let error = session.read(&link).unwrap_err();
        assert!(recoverable_tool_error(&error), "{name}: {error:#}");
        assert!(!error.to_string().contains("MARKER"), "{name}: {error:#}");
    }
    // A linked folder inside the folder is judged by where it leads.
    let linked = session.bash_dir.join("linked");
    std::os::unix::fs::symlink(&fixture.base, &linked).unwrap();
    assert_refused_record(session.read(&linked.join("ordinary.txt")), "linked folder");
}

#[test]
fn paths_are_judged_by_where_they_resolve() {
    let fixture = fixture();
    let session = session(&fixture);
    let saved = session.save("MARKER-own\n");
    let name = saved.file_name().unwrap();
    let dotted = session.bash_dir.join("../bash").join(name);
    assert_eq!(body(&session.read(&dotted).unwrap()), "MARKER-own");
    let linked_parent = fixture.root.join("out");
    std::os::unix::fs::symlink(&session.bash_dir, &linked_parent).unwrap();
    assert_eq!(
        body(&session.read(&linked_parent.join(name)).unwrap()),
        "MARKER-own"
    );
}

#[test]
fn a_second_hard_link_is_refused() {
    let fixture = fixture();
    let session = session(&fixture);
    let saved = session.save("MARKER-own\n");
    std::fs::hard_link(&saved, session.bash_dir.join("second.log")).unwrap();
    assert_refused_record(session.read(&saved), "a saved output with two links");
    let ordinary = fixture.base.join("ordinary.txt");
    std::fs::write(&ordinary, "MARKER-target\n").unwrap();
    let alias = session.bash_dir.join("alias.log");
    std::fs::hard_link(&ordinary, &alias).unwrap();
    assert_refused_record(session.read(&alias), "a hard link in the folder");
}

#[test]
fn a_fifo_is_refused_without_waiting() {
    let fixture = fixture();
    let session = session(&fixture);
    let fifo = session.bash_dir.join("pipe.log");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(status.success());
    let (sender, receiver) = std::sync::mpsc::channel();
    let spill = fixture.spill.clone();
    let (root, home, state) = (
        fixture.root.clone(),
        fixture.home.clone(),
        fixture.state.clone(),
    );
    let store = session.store.clone();
    std::thread::spawn(move || {
        let _guard = workspace_scope::install_for_test(true, &root, &home, &state, None, &spill);
        let registry = ToolRegistry::default();
        registry.set_spill_handle(store.handle());
        let result = registry.execute("Read", &json!({"path": fifo}), &context(&root));
        sender.send(result).unwrap();
    });
    let result = receiver
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("Read waited on a FIFO");
    assert_refused_record(result, "a FIFO");
}

#[test]
fn write_and_edit_never_reach_saved_output() {
    let fixture = fixture();
    let session = session(&fixture);
    let saved = session.save("MARKER-own\n");
    let missing = session.bash_dir.join("new.log");
    for (tool, arguments) in [
        ("Write", json!({"path": saved, "content": "x"})),
        (
            "Edit",
            json!({"path": saved, "old_string": "MARKER-own", "new_string": "x"}),
        ),
        ("Write", json!({"path": missing, "content": "x"})),
    ] {
        assert_refused_record(
            session.registry.execute(tool, &arguments, &session.context),
            tool,
        );
    }
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), "MARKER-own\n");
    assert!(!missing.exists());

    // A link in the folder is a record place too: the refusal goes back.
    let ordinary = fixture.base.join("ordinary.txt");
    std::fs::write(&ordinary, "MARKER-target\n").unwrap();
    let link = session.bash_dir.join("link.log");
    std::os::unix::fs::symlink(&ordinary, &link).unwrap();
    for (tool, arguments) in [
        ("Write", json!({"path": link, "content": "x"})),
        (
            "Edit",
            json!({"path": link, "old_string": "MARKER-target", "new_string": "x"}),
        ),
    ] {
        assert_refused_record(
            session.registry.execute(tool, &arguments, &session.context),
            tool,
        );
    }
    assert_eq!(
        std::fs::read_to_string(&ordinary).unwrap(),
        "MARKER-target\n"
    );
}

#[test]
fn record_places_and_proc_are_refused_and_recoverable() {
    let fixture = fixture();
    let session = session(&fixture);
    let records = fixture.root.join(".commandagent");
    std::fs::create_dir_all(&records).unwrap();
    for path in [
        records.join("events.jsonl"),
        fixture.state.join("session.json"),
        fixture.events.clone(),
    ] {
        std::fs::write(&path, "MARKER-record\n").unwrap();
        assert_refused_record(session.read(&path), &path.display().to_string());
    }
    assert_refused_record(session.read(Path::new("/proc/self/environ")), "/proc");
    std::fs::write(fixture.root.join(".env"), "MARKER=not-a-key\n").unwrap();
    let error = session.read(&fixture.root.join(".env")).unwrap_err();
    assert!(recoverable_tool_error(&error), "{error:#}");
    assert!(!error.to_string().contains("MARKER"), "{error:#}");
}

#[test]
fn without_a_store_saved_output_is_refused() {
    let fixture = fixture();
    let store = open_store(&fixture, "sess-own");
    let saved = save_in(&store, "MARKER-own\n");
    let registry = ToolRegistry::default();
    assert_refused_record(
        registry.execute("Read", &json!({"path": saved}), &context(&fixture.root)),
        "no store",
    );
}

fn numbered(lines: usize) -> String {
    (1..=lines).map(|n| format!("line-{n}\n")).collect()
}

fn joined(from: usize, to: usize) -> String {
    (from..=to)
        .map(|n| format!("line-{n}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_long_saved_output_names_the_next_start_line() {
    let fixture = fixture();
    let session = session(&fixture);
    let saved = session.save(&numbered(1000));
    let output = session.read(&saved).unwrap();
    let (text, note) = body(&output).rsplit_once('\n').unwrap();
    assert_eq!(text, joined(1, BOUND_LINES));
    assert!(note.contains("lines 1-400 of 1000"), "{note}");
    assert!(note.contains("start_line=401"), "{note}");

    let output = session.read_range(&saved, 401, 1000);
    let (text, note) = body(&output).rsplit_once('\n').unwrap();
    assert_eq!(text, joined(401, 800));
    assert!(note.contains("start_line=801"), "{note}");

    // Nothing of the asked range is left out: no note.
    assert_eq!(
        body(&session.read_range(&saved, 801, 1000)),
        joined(801, 1000)
    );
    assert_eq!(body(&session.read_range(&saved, 3, 5)), joined(3, 5));
    assert_eq!(body(&session.read_range(&saved, 2000, 3000)), "");
}

#[test]
fn the_byte_bound_cuts_between_lines() {
    let fixture = fixture();
    let session = session(&fixture);
    let line = "x".repeat(999);
    let saved = session.save(&format!("{line}\n").repeat(100));
    let output = session.read(&saved).unwrap();
    let (text, note) = body(&output).rsplit_once('\n').unwrap();
    assert!(text.len() <= BOUND_BYTES, "{}", text.len());
    assert_eq!(text, vec![line.as_str(); 24].join("\n"));
    assert!(note.contains("start_line=25"), "{note}");
}

#[test]
fn one_very_long_line_points_to_sed_and_cut() {
    let fixture = fixture();
    let session = session(&fixture);
    // Three bytes per character, so the bound falls inside a character.
    let long = format!("a{}", "あ".repeat(20_000));
    let saved = session.save(&format!("{long}\nlast\n"));
    let output = session.read(&saved).unwrap();
    let (text, note) = body(&output).rsplit_once('\n').unwrap();
    assert!(text.len() <= BOUND_BYTES, "{}", text.len());
    assert!(long.starts_with(text));
    let quoted = quote_spill_path(&saved.to_string_lossy());
    assert!(note.contains(&format!("sed -n '1p' {quoted}")), "{note}");
    assert!(note.contains("cut -b "), "{note}");
    assert!(note.contains("start_line=2"), "{note}");
    assert_eq!(body(&session.read_range(&saved, 2, 2)), "last");

    // The long line after short ones is left for the next call.
    let saved = session.save(&format!("first\n{long}\n"));
    let output = session.read(&saved).unwrap();
    let (text, note) = body(&output).rsplit_once('\n').unwrap();
    assert_eq!(text, "first");
    assert!(note.contains("start_line=2"), "{note}");
}

#[test]
fn an_empty_saved_output_has_no_note() {
    let fixture = fixture();
    let session = session(&fixture);
    let saved = session.save("");
    assert_eq!(body(&session.read(&saved).unwrap()), "");
}

#[test]
fn an_ordinary_file_keeps_its_text() {
    let fixture = fixture();
    let session = session(&fixture);
    let ordinary = fixture.base.join("ordinary.txt");
    std::fs::write(&ordinary, numbered(1000)).unwrap();
    assert_eq!(
        body(&session.read_range(&ordinary, 1, 1000)),
        joined(1, BOUND_LINES)
    );
    let output = session.read(&ordinary).unwrap();
    assert!(output.contains("omitted 800 middle lines"), "{output}");
}

enum Step {
    Reply(AssistantReply),
    /// `Read` the saved output that the last tool result names.
    ReadSaved,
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
        messages: &[ConversationMessage],
        _tools: &[ToolSpec],
        _native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        match self.steps.lock().unwrap().pop_front() {
            Some(Step::Reply(reply)) => Ok(reply),
            Some(Step::ReadSaved) => {
                let result = messages
                    .iter()
                    .rev()
                    .find(|message| message.role == "tool")
                    .expect("a tool result");
                let path = result
                    .content
                    .split_once(" saved to ")
                    .and_then(|(_, rest)| rest.split_once(';'))
                    .map(|(path, _)| path.trim_matches('\''))
                    .unwrap_or_else(|| panic!("no saved path: {}", result.content));
                Ok(tool_reply("Read", json!({"path": path})))
            }
            None => panic!("fake model ran out of steps"),
        }
    }
}

fn tool_reply(name: &str, arguments: Value) -> AssistantReply {
    AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new(name, arguments)],
        prompt_tokens: None,
        completion_tokens: None,
    }
}

fn read_step(path: &Path) -> Step {
    Step::Reply(tool_reply("Read", json!({"path": path})))
}

fn fake_config(fixture: &Fixture) -> Config {
    Config {
        workspace_root: fixture.root.clone(),
        state_dir: fixture.state.clone(),
        eval_events_path: Some(fixture.events.clone()),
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

/// A fixture whose protected spill root is the one the loop's own store uses.
fn loop_fixture() -> Fixture {
    fixture_with_spill(Some(spill_root_from_env()))
}

fn run_loop(
    fixture: &Fixture,
    steps: Vec<Step>,
) -> (anyhow::Result<String>, Vec<ConversationMessage>) {
    let mut client = FakeModel::new(steps);
    let mut session = SessionSnapshot::new();
    let outcome = commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui(
        &mut client,
        &mut session,
        "Read the files.",
        &[],
        &fake_config(fixture),
        &commandagent::tui::NOOP_UI,
    );
    (outcome.map(|outcome| outcome.final_text), session.messages)
}

fn events(fixture: &Fixture) -> Vec<Value> {
    std::fs::read_to_string(&fixture.events)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn loop_stops(events: &[Value]) -> Vec<&Value> {
    events
        .iter()
        .filter(|event| event["event"] == "loop_stop")
        .collect()
}

#[test]
fn loop_reads_its_own_saved_output_and_goes_on() {
    let fixture = loop_fixture();
    let (outcome, messages) = run_loop(
        &fixture,
        vec![
            Step::Reply(tool_reply("Bash", json!({"command": "seq 100001 108000"}))),
            Step::ReadSaved,
            Step::Reply(AssistantReply::text("done")),
        ],
    );
    assert_eq!(outcome.unwrap(), "done");
    let read = messages
        .iter()
        .find(|message| message.role == "tool" && message.name.as_deref() == Some("Read"))
        .unwrap();
    assert!(
        read.content.contains("\n100001\n100002\n"),
        "{}",
        read.content
    );
    assert!(read.content.contains("start_line=401"), "{}", read.content);
    assert!(loop_stops(&events(&fixture)).is_empty());
}

#[test]
fn loop_goes_on_after_five_different_refused_record_paths() {
    let fixture = loop_fixture();
    let mut steps: Vec<Step> = (1..=4)
        .map(|n| read_step(&fixture.state.join(format!("record-{n}"))))
        .collect();
    steps.push(Step::Reply(tool_reply(
        "Write",
        json!({"path": fixture.state.join("record-5"), "content": "x"}),
    )));
    steps.push(Step::Reply(AssistantReply::text("done")));
    let (outcome, messages) = run_loop(&fixture, steps);
    assert_eq!(outcome.unwrap(), "done");
    assert_eq!(
        messages
            .iter()
            .filter(|message| message.role == "tool")
            .count(),
        5
    );
    assert!(loop_stops(&events(&fixture)).is_empty());
}

#[test]
fn loop_stops_at_the_sixth_different_refused_record_path() {
    let fixture = loop_fixture();
    let mut steps: Vec<Step> = (1..=5)
        .map(|n| read_step(&fixture.state.join(format!("record-{n}"))))
        .collect();
    steps.push(read_step(Path::new("/proc/self/environ")));
    let (outcome, _) = run_loop(&fixture, steps);
    let error = outcome.unwrap_err().to_string();
    assert!(error.contains("recoverable tool error repeated"), "{error}");
    let events = events(&fixture);
    let stops = loop_stops(&events);
    assert_eq!(stops.len(), 1, "{events:?}");
    assert_eq!(stops[0]["error_kind"], "workspace_policy_blocked");
}

#[test]
fn loop_stops_earlier_when_one_refused_path_is_repeated() {
    let fixture = loop_fixture();
    let path = fixture.state.join("record");
    let (outcome, _) = run_loop(&fixture, (0..3).map(|_| read_step(&path)).collect());
    let error = outcome.unwrap_err().to_string();
    assert!(error.contains("recoverable tool error repeated"), "{error}");
}

/// The message the model gets: what the history keeps of a Read result.
fn kept(output: &str) -> String {
    ConversationMessage::tool_result("Read", None::<String>, output).content
}

/// The shown text and the note of a kept result that left something out.
fn text_and_note(kept: &str) -> (&str, &str) {
    assert!(kept.len() <= BOUND_BYTES, "{}", kept.len());
    let (_, body) = kept.split_once('\n').unwrap();
    let (text, note) = body.rsplit_once('\n').unwrap_or(("", body));
    assert!(
        note.starts_with("[commandagent: ")
            && note.ends_with(']')
            && !note.contains("truncated in history"),
        "the note must reach the model: {note:.300}"
    );
    (text, note)
}

/// The number after `key` in a note.
fn number(note: &str, key: &str) -> Option<usize> {
    let (_, rest) = note.split_once(key)?;
    rest.split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

fn wide_lines(width: usize) -> Vec<String> {
    (1..=30_000 / width + 5)
        .map(|n| format!("{n:06}-{}", "x".repeat(width - 7)))
        .collect()
}

/// Read on from each named `start_line` until no note is left.
fn read_to_the_end(session: &Session, saved: &Path, lines: &[String]) {
    let mut start = 1;
    let mut seen: Vec<String> = Vec::new();
    loop {
        let output = session
            .registry
            .execute(
                "Read",
                &json!({"path": saved, "start_line": start}),
                &session.context,
            )
            .unwrap();
        let kept = kept(&output);
        assert!(kept.len() <= BOUND_BYTES, "{}", kept.len());
        let body = body(&kept);
        if !body.contains("[commandagent: ") {
            seen.extend(body.lines().map(str::to_string));
            break;
        }
        let (text, note) = text_and_note(&kept);
        seen.extend(text.lines().map(str::to_string));
        assert_eq!(
            number(note, "shown; continue with start_line="),
            Some(seen.len() + 1)
        );
        assert_eq!(number(note, &format!("lines {start}-")), Some(seen.len()));
        start = seen.len() + 1;
    }
    assert_eq!(seen, lines);
}

#[test]
fn the_note_reaches_the_model_for_every_line_width() {
    let fixture = fixture();
    let session = session(&fixture);
    for width in [60, 100, 200, 999] {
        let lines = wide_lines(width);
        let saved = session.save(&format!("{}\n", lines.join("\n")));
        let kept = kept(&session.read(&saved).unwrap());
        let (text, note) = text_and_note(&kept);
        let last = number(note, "lines 1-").unwrap();
        assert_eq!(
            text.lines().last(),
            Some(lines[last - 1].as_str()),
            "{width}"
        );
        assert_eq!(text.lines().count(), last, "{width}");
        read_to_the_end(&session, &saved, &lines);
    }
}

fn assert_long_line_note(session: &Session, long: &str) {
    let saved = session.save(&format!("{long}\nlast\n"));
    let kept = kept(&session.read(&saved).unwrap());
    let (text, note) = text_and_note(&kept);
    assert!(!text.is_empty() && long.starts_with(text));
    assert!(note.contains("sed -n '1p' "), "{note}");
    assert_eq!(number(note, "| cut -b "), Some(text.len() + 1), "{note}");
    let to = number(note, &format!("| cut -b {}-", text.len() + 1)).unwrap();
    assert!(to > text.len() && long.is_char_boundary(to), "{note}");
    assert_eq!(number(note, "start_line="), Some(2), "{note}");
}

#[test]
fn the_note_of_a_very_long_line_reaches_the_model() {
    let fixture = fixture();
    let session = session(&fixture);
    assert_long_line_note(&session, &"q".repeat(60_000));
    for prefix in ["", "a", "ab"] {
        assert_long_line_note(&session, &format!("{prefix}{}", "あ".repeat(20_000)));
    }
}

#[test]
fn the_note_reaches_the_model_with_a_path_of_several_hundred_bytes() {
    let mut fixture = fixture();
    let deep = fixture.base.join("d".repeat(200)).join("e".repeat(200));
    std::fs::create_dir_all(&deep).unwrap();
    fixture.spill = deep.join("spill");
    let _guard = workspace_scope::install_for_test(
        true,
        &fixture.root,
        &fixture.home,
        &fixture.state,
        None,
        &fixture.spill,
    );
    let session = session(&fixture);
    assert!(session.bash_dir.as_os_str().len() > 400);
    let lines = wide_lines(100);
    let saved = session.save(&format!("{}\n", lines.join("\n")));
    text_and_note(&kept(&session.read(&saved).unwrap()));
    read_to_the_end(&session, &saved, &lines);
    assert_long_line_note(&session, &"q".repeat(60_000));
}

#[test]
fn the_note_stays_when_the_history_scrubbing_lengthens_the_text() {
    let fixture = fixture();
    let session = session(&fixture);
    // Written directly, so the text is not scrubbed before the Read.
    let saved = session.bash_dir.join("plain.log");
    let line = "password=a ".repeat(20);
    std::fs::write(&saved, format!("{line}\n").repeat(400)).unwrap();
    let output = session.read(&saved).unwrap();
    let kept = kept(&output);
    assert!(
        !kept.contains("password=a "),
        "the history scrubs this text"
    );
    let (_, note) = text_and_note(&kept);
    assert!(note.contains("start_line="), "{note}");
}

#[test]
fn loop_keeps_the_note_of_a_saved_output_with_wide_lines() {
    let fixture = loop_fixture();
    let (outcome, messages) = run_loop(
        &fixture,
        vec![
            Step::Reply(tool_reply(
                "Bash",
                json!({"command": "seq -f '%099g' 1 2000"}),
            )),
            Step::ReadSaved,
            Step::Reply(AssistantReply::text("done")),
        ],
    );
    assert_eq!(outcome.unwrap(), "done");
    let read = messages
        .iter()
        .find(|message| message.role == "tool" && message.name.as_deref() == Some("Read"))
        .unwrap();
    let (text, note) = text_and_note(&read.content);
    let last = number(note, "lines 1-").unwrap();
    assert_eq!(text.lines().last(), Some(format!("{last:099}").as_str()));
}
