//! Issue #1403: compaction keeps the newest `get_stage_context` profile-tool
//! reply so the model does not call it again.
//!
//! These rows drive the real minimal loop (`run_session_with_outcome_with_ui`)
//! with a scripted mock `ChatClient`, so they measure the wiring itself: which
//! messages the compacted request carries. The synthetic fixture
//! `tests/corpus/apps/compaction-stage-context/` records the rule contract this
//! Issue adds; `tests/corpus_regression.rs` runs the corpus directory and the
//! leaf unit tests in `src/minimal_loop/compact.rs` pin the protected-set
//! selection.

use std::path::Path;

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::minimal_loop::compact::compact_if_needed;
use commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui;
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::state::{ConversationMessage, SessionSnapshot, ToolCall};
use commandagent::tools::registry::{ToolRegistry, ToolSpec};
use commandagent::tui::status::UiStatus;
use commandagent::tui::{InteractionUi, UiGuard};
use serde::Deserialize;
use serde_json::{Value, json};

const FIXTURE: &str = "tests/corpus/apps/compaction-stage-context/fixtures/events.jsonl";
const HISTORY_FIXTURE: &str = "tests/corpus/apps/compaction-stage-context/fixtures/history.json";
const OLD_CONTEXT: &str = "OLD_STAGE_CONTEXT";
const NEW_CONTEXT: &str = "NEW_STAGE_CONTEXT";
const OLD_COMMIT: &str = "out/old.json";
const NEW_COMMIT: &str = "out/new.json";

/// One scripted provider turn.
#[derive(Clone)]
enum Step {
    /// A plain text reply.
    Text(String),
    /// A reply carrying one `Write` tool call, optionally reporting prompt tokens.
    Write {
        call_id: String,
        path: String,
        content: String,
        prompt_tokens: Option<u64>,
    },
}

impl Step {
    fn reply(&self) -> anyhow::Result<AssistantReply> {
        match self {
            Step::Text(content) => Ok(AssistantReply {
                content: content.clone(),
                tool_calls: Vec::new(),
                prompt_tokens: None,
                completion_tokens: None,
            }),
            Step::Write {
                call_id,
                path,
                content,
                prompt_tokens,
            } => Ok(AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: call_id.clone(),
                    name: "Write".to_string(),
                    arguments: json!({"path": path, "content": content}),
                }],
                prompt_tokens: *prompt_tokens,
                completion_tokens: None,
            }),
        }
    }
}

#[derive(Clone)]
struct Scripted {
    replies: std::sync::Arc<std::sync::Mutex<Vec<Step>>>,
    requests: std::sync::Arc<std::sync::Mutex<Vec<Vec<ConversationMessage>>>>,
}

impl Scripted {
    fn new(steps: Vec<Step>) -> Self {
        Self {
            replies: std::sync::Arc::new(std::sync::Mutex::new(steps)),
            requests: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }
}

impl ChatClient for Scripted {
    fn label(&self) -> &str {
        "scripted"
    }

    fn supports_native_tools(&self, _model: &str) -> bool {
        true
    }

    fn allows_xml_fallback(&self) -> bool {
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
        let mut replies = self.replies.lock().unwrap();
        if replies.is_empty() {
            anyhow::bail!("scripted client exhausted");
        }
        replies.remove(0).reply()
    }
}

struct NoUi;

impl InteractionUi for NoUi {
    fn before_model_call(&self, _label: &str) -> UiGuard {
        UiGuard::noop()
    }
    fn before_tool_call(&self, _name: &str) -> UiGuard {
        UiGuard::noop()
    }
    fn publish_status(&self, _status: UiStatus) {}
    fn interrupted(&self) -> bool {
        false
    }
}

fn config(root: &Path, context_budget: usize) -> Config {
    Config {
        workspace_root: root.to_path_buf(),
        state_dir: root.join("state"),
        eval_events_path: Some(root.join("events.jsonl")),
        completion_contract_path: None,
        yes: true,
        offline: false,
        context_budget,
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
        max_iterations: 12,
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

/// The fixed overhead (system prompt plus tool schemas) for this temporary root.
fn fixed_overhead(root: &Path) -> u64 {
    let registry = ToolRegistry::default();
    let specs = registry.specs();
    let messages = commandagent::minimal_loop::prompt::build_request_messages(
        &[],
        specs,
        root,
        None,
        None,
        commandagent::minimal_loop::prompt::ToolPromptMode::Native,
    );
    let system = messages
        .first()
        .map(|message| commandagent::minimal_loop::compact::estimate_tokens(&message.content))
        .unwrap_or_default();
    system.saturating_add(commandagent::minimal_loop::compact::estimate_tools_tokens(
        specs, true,
    ))
}

/// Every message text a request carries.
fn request_text(messages: &[ConversationMessage]) -> String {
    messages
        .iter()
        .map(|message| message.content.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// One assistant call and its tool output, as the loop stores them.
fn tool_pair(id: &str, name: &str, output: &str) -> [ConversationMessage; 2] {
    [
        ConversationMessage::assistant(
            "",
            vec![ToolCall {
                id: id.to_string(),
                name: name.to_string(),
                arguments: json!({}),
            }],
        ),
        ConversationMessage::tool_result(name, Some(id), output),
    ]
}

/// Prior history with an old and a newest `get_stage_context` reply, followed
/// by a newer filler run, so compaction has unprotected history to remove both
/// before and after the newest reply.
fn seeded_history() -> SessionSnapshot {
    let mut session = SessionSnapshot::new();
    session
        .messages
        .push(ConversationMessage::user("an earlier request"));
    session
        .messages
        .extend(tool_pair("ctx-old", "get_stage_context", OLD_CONTEXT));
    session
        .messages
        .extend(tool_pair("ctx-new", "get_stage_context", NEW_CONTEXT));
    session
        .messages
        .extend(tool_pair("fill-1", "Write", &"F".repeat(400)));
    session
}

struct Run {
    _dir: Option<tempfile::TempDir>,
    requests: Vec<Vec<ConversationMessage>>,
    events: Vec<Value>,
    outcome: Result<(), String>,
}

impl Run {
    fn expect_complete(&self) {
        if let Err(error) = &self.outcome {
            panic!("the run failed: {error}");
        }
    }

    fn applied(&self) -> Vec<Value> {
        self.events
            .iter()
            .filter(|event| event["event"] == "compaction_applied")
            .cloned()
            .collect()
    }
}

fn run_seeded(steps: Vec<Step>, context_budget: usize, session: SessionSnapshot) -> Run {
    let dir = tempfile::tempdir().unwrap();
    let mut run = run_seeded_at(dir.path(), steps, context_budget, session);
    run._dir = Some(dir);
    run
}

fn run_seeded_at(
    root: &Path,
    steps: Vec<Step>,
    context_budget: usize,
    session: SessionSnapshot,
) -> Run {
    let mut client = Scripted::new(steps);
    let cfg = config(root, context_budget);
    let mut session = session;
    let outcome =
        run_session_with_outcome_with_ui(&mut client, &mut session, "Continue.", &[], &cfg, &NoUi)
            .map(|_| ())
            .map_err(|error| format!("{error:#}"));
    let requests = client.requests.lock().unwrap().clone();
    let events = std::fs::read_to_string(root.join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect();
    Run {
        _dir: None,
        requests,
        events,
        outcome,
    }
}

#[derive(Deserialize)]
struct HistoryFixture {
    kind: String,
    source: String,
    id: String,
    budget_tokens: usize,
    messages: Vec<ConversationMessage>,
}

/// Issue #1403: the fixture history is compacted by the production compaction,
/// and the newest `get_stage_context` reply and the newest `submit_*` commit
/// reply survive while the older copies do not. Before the protected-set change
/// the compaction removed the newest copies too.
#[test]
fn the_fixture_history_compacts_and_keeps_the_newest_stage_context_and_submit_commit() {
    let text = std::fs::read_to_string(HISTORY_FIXTURE).unwrap();
    let mut fixture: HistoryFixture = serde_json::from_str(&text).unwrap();
    assert_eq!(fixture.kind, "synthetic");
    assert_eq!(fixture.source, "issue-1403");
    assert_eq!(fixture.id, "compaction-stage-context-history");
    let before_text = request_text(&fixture.messages);
    assert!(
        before_text.contains(OLD_CONTEXT),
        "the fixture has an older stage context reply"
    );
    assert!(
        before_text.contains(NEW_CONTEXT),
        "the fixture has the newest stage context reply"
    );
    assert!(
        before_text.contains(OLD_COMMIT),
        "the fixture has an older submit commit"
    );
    assert!(
        before_text.contains(NEW_COMMIT),
        "the fixture has the newest submit commit"
    );
    let before_len = fixture.messages.len();

    let outcome = compact_if_needed(&mut fixture.messages, fixture.budget_tokens);
    assert!(
        !outcome.over_budget,
        "the compaction brings the fixture under budget"
    );

    let after_text = request_text(&fixture.messages);
    assert!(
        after_text.contains(NEW_CONTEXT),
        "the newest stage context reply survives the compaction: {after_text}"
    );
    assert!(
        !after_text.contains(OLD_CONTEXT),
        "the older stage context reply is removed: {after_text}"
    );
    assert!(
        after_text.contains(NEW_COMMIT),
        "the newest submit commit survives the compaction: {after_text}"
    );
    assert!(
        !after_text.contains(OLD_COMMIT),
        "the older submit commit is removed: {after_text}"
    );
    assert!(
        fixture.messages.len() < before_len,
        "the compaction removed history: {} vs {before_len}",
        fixture.messages.len()
    );
}

/// The corpus fixture names the rules these tests check.
#[test]
fn the_corpus_fixture_states_the_rules_these_tests_check() {
    let text = std::fs::read_to_string(FIXTURE).unwrap();
    let rows: Vec<Value> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect();
    let ids: Vec<&str> = rows.iter().filter_map(|row| row["id"].as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "newest-stage-context-kept",
            "newest-submit-reply-kept",
            "protected-cap-respected",
            "fixture-history-compacted",
            "stage-context-copy-size-fits",
        ]
    );
    assert!(rows.iter().all(|row| row["kind"] == "synthetic"));
    assert!(rows.iter().all(|row| row["source"] == "issue-1403"));
    assert_eq!(rows[3]["fixture"], "fixtures/history.json");
    assert_eq!(rows[3]["test_runs_compaction"], true);
    let cap_row = &rows[2];
    assert_eq!(cap_row["protected_cap"], 6);
    assert_eq!(cap_row["protected_count_at_most_cap"], true);
    assert_eq!(cap_row["protected_stage_context_within_cap"], true);
    let kept_row = &rows[0];
    assert_eq!(kept_row["newest_stage_context_kept"], true);
    assert_eq!(kept_row["older_stage_context_dropped"], true);
}

/// Issue #1403: a compaction that runs inside the loop keeps the newest
/// `get_stage_context` reply and drops the older copy. Before the change the
/// reply was not protected, so the compaction removed the newest copy too.
#[test]
fn newest_stage_context_reply_survives_compaction_and_the_older_copy_does_not() {
    let dir = tempfile::tempdir().unwrap();
    // A budget below the fixed overhead turns the token trigger off, so the
    // character rule decides the pass; the seeded history is over it.
    let budget = 50usize;
    assert!(
        fixed_overhead(dir.path()) > budget as u64,
        "the budget must stay below the fixed overhead for this character-path row"
    );
    let steps = vec![
        Step::Write {
            call_id: "a".to_string(),
            path: "a.txt".to_string(),
            content: "ok\n".to_string(),
            prompt_tokens: None,
        },
        Step::Text("done".to_string()),
    ];
    let run = run_seeded(steps, budget, seeded_history());
    run.expect_complete();
    assert_eq!(run.requests.len(), 2, "one request per turn");
    let first = request_text(&run.requests[0]);
    assert!(
        first.contains(NEW_CONTEXT),
        "the newest stage context reply stays through compaction: {first}"
    );
    assert!(
        !first.contains(OLD_CONTEXT),
        "an older stage context reply is not protected: {first}"
    );
    assert!(
        run.requests[0].len() < 8,
        "the pass removed history: {}",
        run.requests[0].len()
    );
    for (index, request) in run.requests.iter().enumerate().skip(1) {
        let text = request_text(request);
        assert!(
            text.contains(NEW_CONTEXT),
            "request {index} keeps the newest stage context reply: {text}"
        );
        assert!(
            !text.contains(OLD_CONTEXT),
            "request {index} drops the older stage context reply: {text}"
        );
    }
    assert!(
        first_prefix_matches(&run.requests[1], &run.requests[0]),
        "the request after the compaction stays append-only"
    );
}

/// Issue #1403 non-blocker (1): the actual-token path (#1275) also keeps the
/// newest `get_stage_context` reply when the provider reports a count at or
/// above a budget that is above the fixed overhead.
#[test]
fn newest_stage_context_reply_survives_token_driven_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let overhead = fixed_overhead(dir.path()) as usize;
    let budget = overhead + 1_000;
    assert!(budget > overhead, "the token trigger is enabled");
    let over = (budget + 4_000) as u64;
    let steps = vec![
        Step::Write {
            call_id: "a".to_string(),
            path: "a.txt".to_string(),
            content: "ok\n".to_string(),
            prompt_tokens: Some(over),
        },
        Step::Text("done".to_string()),
    ];
    let run = run_seeded_at(dir.path(), steps, budget, seeded_history());
    run.expect_complete();
    assert!(run.requests.len() >= 2, "the run made both turns");
    let first = request_text(&run.requests[0]);
    assert!(
        first.contains(OLD_CONTEXT) && first.contains(NEW_CONTEXT),
        "the first request carries both stage context replies: {first}"
    );
    let second = request_text(&run.requests[1]);
    assert!(
        second.contains(NEW_CONTEXT),
        "the newest stage context reply survives the token-driven pass: {second}"
    );
    assert!(
        !second.contains(OLD_CONTEXT),
        "the older stage context reply is removed: {second}"
    );
    let applied = run.applied();
    assert!(
        applied
            .iter()
            .any(|event| event["trigger_basis"] == "actual_usage"),
        "the pass names the actual-usage trigger: {:?}",
        run.events
    );
}

/// Whether `later` is `earlier` plus appended messages (never a rewrite).
fn first_prefix_matches(later: &[ConversationMessage], earlier: &[ConversationMessage]) -> bool {
    later.len() >= earlier.len()
        && earlier
            .iter()
            .zip(later.iter())
            .all(|(left, right)| left == right)
}
