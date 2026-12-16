//! Issue #1275: compaction anchored on the provider's own prompt-token count.
//!
//! These rows drive the real minimal loop (`run_session`) with a scripted mock
//! `ChatClient`, so they measure the wiring itself: which requests are sent,
//! whether `session.messages` was mutated, and which compaction events appear.
//! The synthetic fixture `tests/corpus/apps/compaction-actual-tokens/` records
//! the event contract this Issue adds; `tests/corpus_regression.rs` runs the
//! corpus directory and this file pins the behavior.

use std::path::Path;

use commandagent::config::{
    Action, Config, ConfigFieldSources, NarrationMode, OllamaThink, OpenAiApi, PlanPreset,
    PromptLayout, Provider,
};
use commandagent::minimal_loop::compact::{
    CompactionBudgetTracker, compact_for_request, estimate_message_tokens, estimate_tokens,
    estimate_tools_tokens,
};
use commandagent::minimal_loop::loop_run::run_session_with_outcome_with_ui;
use commandagent::providers::{AssistantReply, ChatClient};
use commandagent::sensitive_data::{
    RedactionContext, SecretCatalog, current, is_fixed_identifier, set_current,
};
use commandagent::state::{ConversationMessage, SessionSnapshot, ToolCall};
use commandagent::tools::registry::{ToolRegistry, ToolSpec};
use commandagent::tui::status::UiStatus;
use commandagent::tui::{InteractionUi, UiGuard};
use serde_json::{Value, json};

const APPLIED: &str = "compaction_applied";
const OVER_BUDGET: &str = "compaction_over_budget";

/// One scripted provider turn.
#[derive(Clone)]
enum Step {
    /// A plain text reply, optionally reporting prompt tokens.
    Text(String, Option<u64>),
    /// A reply carrying one `Write` tool call, optionally reporting prompt tokens.
    Write {
        call_id: String,
        path: String,
        content: String,
        prompt_tokens: Option<u64>,
    },
    /// A provider failure, so the loop takes its error path.
    Fail(String),
}

impl Step {
    fn reply(&self) -> anyhow::Result<AssistantReply> {
        match self {
            Step::Text(content, tokens) => Ok(AssistantReply {
                content: content.clone(),
                tool_calls: Vec::new(),
                prompt_tokens: *tokens,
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
            Step::Fail(message) => Err(anyhow::anyhow!("{message}")),
        }
    }
}

#[derive(Clone)]
struct Scripted {
    replies: std::sync::Arc<std::sync::Mutex<Vec<Step>>>,
    requests: std::sync::Arc<std::sync::Mutex<Vec<Vec<ConversationMessage>>>>,
    request_tools: std::sync::Arc<std::sync::Mutex<Vec<Vec<ToolSpec>>>>,
}

impl Scripted {
    fn new(steps: Vec<Step>) -> Self {
        Self {
            replies: std::sync::Arc::new(std::sync::Mutex::new(steps)),
            requests: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            request_tools: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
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
        tools: &[ToolSpec],
        _native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        self.requests.lock().unwrap().push(messages.to_vec());
        self.request_tools.lock().unwrap().push(tools.to_vec());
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

struct Run {
    _dir: Option<tempfile::TempDir>,
    requests: Vec<Vec<ConversationMessage>>,
    request_tools: Vec<Vec<ToolSpec>>,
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
            .filter(|event| event["event"] == APPLIED)
            .cloned()
            .collect()
    }

    fn compaction_events(&self) -> Vec<Value> {
        self.events
            .iter()
            .filter(|event| event["event"] == APPLIED || event["event"] == OVER_BUDGET)
            .cloned()
            .collect()
    }
}

fn run(steps: Vec<Step>, context_budget: usize, prompt: &str) -> Run {
    run_seeded(steps, context_budget, prompt, SessionSnapshot::new())
}

/// A session already carrying prior call runs, so a pass has real history to
/// remove; the step scripts then cover the turns under test.
fn seeded_history(runs: usize) -> SessionSnapshot {
    let mut session = SessionSnapshot::new();
    session
        .messages
        .push(ConversationMessage::user("an earlier request"));
    for index in 0..runs {
        let id = format!("seed-{index}");
        session.messages.push(ConversationMessage::assistant(
            "",
            vec![ToolCall {
                id: id.clone(),
                name: "Write".to_string(),
                arguments: json!({"path": format!("{id}.txt"), "content": "ok\n"}),
            }],
        ));
        session
            .messages
            .push(ConversationMessage::tool_result("Write", Some(id), "ok\n"));
    }
    session
        .messages
        .push(ConversationMessage::user("an earlier follow-up"));
    session
}

fn run_seeded(
    steps: Vec<Step>,
    context_budget: usize,
    prompt: &str,
    session: SessionSnapshot,
) -> Run {
    let dir = tempfile::tempdir().unwrap();
    let mut run = run_seeded_at(dir.path(), steps, context_budget, prompt, session);
    run._dir = Some(dir);
    run
}

/// A run whose workspace is a root the caller keeps, so a test can compute the
/// same fixed overhead from the exact path the session sees.
fn run_at(steps: Vec<Step>, context_budget: usize, prompt: &str, root: &Path) -> Run {
    run_seeded_at(root, steps, context_budget, prompt, SessionSnapshot::new())
}

fn run_seeded_at(
    root: &Path,
    steps: Vec<Step>,
    context_budget: usize,
    prompt: &str,
    mut session: SessionSnapshot,
) -> Run {
    let mut client = Scripted::new(steps);
    let cfg = config(root, context_budget);
    let outcome =
        run_session_with_outcome_with_ui(&mut client, &mut session, prompt, &[], &cfg, &NoUi)
            .map(|_| ())
            .map_err(|error| format!("{error:#}"));
    let requests = client.requests.lock().unwrap().clone();
    let request_tools = client.request_tools.lock().unwrap().clone();
    let events = std::fs::read_to_string(root.join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect();
    Run {
        _dir: None,
        requests,
        request_tools,
        events,
        outcome,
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
        .map(|message| estimate_tokens(&message.content))
        .unwrap_or_default();
    system.saturating_add(estimate_tools_tokens(specs, true))
}

/// The fixed overhead for the XML fallback: the system prompt lists the tools
/// instead of sending their schemas.
fn xml_overhead(root: &Path) -> u64 {
    let registry = ToolRegistry::default();
    let specs = registry.specs();
    let messages = commandagent::minimal_loop::prompt::build_request_messages(
        &[],
        specs,
        root,
        None,
        None,
        commandagent::minimal_loop::prompt::ToolPromptMode::XmlFallback,
    );
    messages
        .first()
        .map(|message| estimate_tokens(&message.content))
        .unwrap_or_default()
}

/// Every message text a request carries, for the one-turn feedback checks.
fn request_text(messages: &[ConversationMessage]) -> String {
    messages
        .iter()
        .map(|message| message.content.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn write_call(id: &str) -> Step {
    Step::Write {
        call_id: id.to_string(),
        path: format!("{id}.txt"),
        content: "ok\n".to_string(),
        prompt_tokens: None,
    }
}

/// Whether `later` is `earlier` plus appended messages (never a rewrite).
fn first_prefix_matches(later: &[ConversationMessage], earlier: &[ConversationMessage]) -> bool {
    later.len() >= earlier.len()
        && earlier
            .iter()
            .zip(later.iter())
            .all(|(left, right)| left == right)
}

// Criterion 1: actual usage at or above the budget triggers despite few characters.
#[test]
fn compaction_triggers_on_actual_prompt_tokens_above_budget() {
    let dir = tempfile::tempdir().unwrap();
    // A budget above the fixed overhead but well above any message text, so only
    // the reported count can trigger the pass.
    let budget = (fixed_overhead(dir.path()) as usize) + 1_000;
    let steps = vec![
        Step::Write {
            call_id: "a".to_string(),
            path: "a.txt".to_string(),
            content: "ok\n".to_string(),
            prompt_tokens: Some(budget as u64),
        },
        // The provider then reports a modest count, so the anchor recalibrates and
        // the pass fires once rather than on every later turn.
        Step::Write {
            call_id: "b".to_string(),
            path: "b.txt".to_string(),
            content: "ok\n".to_string(),
            prompt_tokens: Some((budget / 4) as u64),
        },
        Step::Text("done".to_string(), Some((budget / 4) as u64)),
    ];
    let run = run(steps, budget, "Write files and report.");
    run.expect_complete();
    let applied = run.applied();
    assert_eq!(applied.len(), 1, "one pass: {applied:?}");
    assert_eq!(applied[0]["trigger_basis"], "actual_usage");
    assert_eq!(applied[0]["context_budget"], budget as u64);
    assert!(
        applied[0]["projected_prompt_tokens"].as_u64().unwrap() >= budget as u64,
        "the projection crossed the budget: {applied:?}"
    );
}

// Criterion 2: no re-trigger on a stale anchor, and the prefix stays append-only.
#[test]
fn post_compaction_recalibrates_and_keeps_prefix_until_next_high_watermark() {
    let dir = tempfile::tempdir().unwrap();
    // A budget the seeded history comfortably exceeds, so the first report over it
    // forces a real Stage 2 removal rather than a bootstrap-only pass.
    let budget = (fixed_overhead(dir.path()) as usize) + 300;
    let over = (budget + 5_000) as u64;
    let under = (budget / 2) as u64;
    let steps = vec![
        Step::Write {
            call_id: "a".to_string(),
            path: "a.txt".to_string(),
            content: "ok\n".to_string(),
            prompt_tokens: Some(over),
        },
        Step::Write {
            call_id: "b".to_string(),
            path: "b.txt".to_string(),
            content: "ok\n".to_string(),
            prompt_tokens: Some(under),
        },
        Step::Text("done".to_string(), Some(under)),
    ];
    let run = run_seeded(
        steps,
        budget,
        "Write files, then report.",
        seeded_history(4),
    );
    run.expect_complete();

    // Exactly one pass; the stale anchor does not fire again.
    let applied = run.applied();
    assert_eq!(applied.len(), 1, "the anchor recalibrates: {applied:?}");
    assert_eq!(applied[0]["trigger_basis"], "actual_usage");
    assert!(
        applied[0]["removed_groups"].as_u64().unwrap() >= 1,
        "the seeded history was removed: {applied:?}"
    );

    // After the compacted request, consecutive requests are append-only.
    let requests = &run.requests;
    assert!(requests.len() >= 3, "the run made enough requests");
    for window in requests.windows(2).skip(1) {
        assert!(
            first_prefix_matches(&window[1], &window[0]),
            "a request after the compaction changed an earlier message"
        );
    }
}

// Criterion 3: a budget the overhead can never reach behaves as `develop`.
#[test]
fn fixed_overhead_over_budget_keeps_current_behaviour() {
    // A budget below the fixed overhead turns the token trigger off, so the run
    // behaves exactly as before and writes no new event.
    let budget = 8usize;
    let steps = vec![write_call("a"), Step::Text("done".to_string(), Some(50))];
    let run = run(steps, budget, "Write one file.");
    run.expect_complete();
    assert!(
        run.applied().is_empty(),
        "no token event under a fixed-overhead budget: {:?}",
        run.events
    );
}

// Criterion 4: the fallback estimator counts tools, tool calls, and CJK.
#[test]
fn fallback_estimator_counts_tools_calls_and_cjk() {
    // CJK text counts more than bare ASCII of the same byte length.
    let cjk = "日本語の文字列";
    assert!(
        estimate_tokens(cjk) > estimate_tokens(&"a".repeat(cjk.len())),
        "CJK text is weighted above ASCII of the same byte length"
    );
    // Tool schemas count on a native turn and not on the XML fallback.
    let registry = ToolRegistry::default();
    let specs = registry.specs();
    assert!(estimate_tools_tokens(specs, true) > 0);
    assert_eq!(estimate_tools_tokens(specs, false), 0);
    // Tool-call names and arguments count toward a message.
    let call = ConversationMessage::assistant(
        "",
        vec![ToolCall {
            id: "call-x".to_string(),
            name: "Write".to_string(),
            arguments: json!({"path": "a.txt", "content": "x".repeat(400)}),
        }],
    );
    let plain = ConversationMessage::assistant("", Vec::new());
    assert!(
        estimate_message_tokens(&call) > estimate_message_tokens(&plain),
        "a tool call contributes its name and arguments"
    );
    // The fallback is never lower than today's bytes / 4.
    for text in [cjk, "plain ascii text", ""] {
        let bytes_over_four = (text.len() as u64).div_ceil(4);
        assert!(
            estimate_tokens(text) >= bytes_over_four,
            "{text:?}: fallback is at least the byte quarter"
        );
    }
}

// An under-budget run never mutates the history and never writes a compaction event.
#[test]
fn under_budget_run_is_never_compacted() {
    let budget = 1_000_000usize;
    let steps = vec![write_call("a"), Step::Text("done".to_string(), Some(200))];
    let run = run(steps, budget, "Write one file.");
    run.expect_complete();
    assert!(run.compaction_events().is_empty(), "{:?}", run.events);
    assert_eq!(run.requests.len(), 2);
    assert!(first_prefix_matches(&run.requests[1], &run.requests[0]));
}

// B3: after a large over-report, a reply with no count drops the anchor, so the
// next turn falls back to the estimate instead of firing on the stale value.
#[test]
fn a_large_over_report_then_no_count_does_not_keep_firing() {
    let dir = tempfile::tempdir().unwrap();
    let budget = (fixed_overhead(dir.path()) as usize) + 1_000;
    // Turn 1 reports far over the budget (one pass). Turn 2 reports nothing; turn 3
    // also reports nothing. With the anchor dropped, the estimate (small) does not
    // fire, so exactly one pass runs.
    let steps = vec![
        Step::Write {
            call_id: "a".to_string(),
            path: "a.txt".to_string(),
            content: "ok\n".to_string(),
            prompt_tokens: Some((budget * 4) as u64),
        },
        write_call("b"),
        write_call("c"),
        Step::Text("done".to_string(), None),
    ];
    let run = run(steps, budget, "Write files and report.");
    run.expect_complete();
    assert_eq!(
        run.applied().len(),
        1,
        "a missing count drops the stale anchor: {:?}",
        run.events
    );
}

// B3: an under-report whose stale anchor *would* cross the budget on a later
// no-count turn must not keep firing. The first reply reports a count just under
// the budget but with a request estimate far below it, so the anchored projection
// carries a large positive delta; if that anchor survived the next no-count turn,
// the projection would still be at or above the budget and a pass would fire. The
// anchor is dropped, so the fallback estimate (small) does not fire and no
// compaction_applied is written.
#[test]
fn an_under_report_then_no_count_drops_the_anchor() {
    let dir = tempfile::tempdir().unwrap();
    let overhead = fixed_overhead(dir.path()) as usize;
    let budget = overhead + 2_000;
    // A report below the budget with a margin of more than one turn's growth: the
    // turn-2 estimate (one write later) stays under, but a stale anchor kept past
    // the no-count turn would add two write growths and cross the budget at turn 3.
    let under_report = (budget - 150) as u64;
    let big = |id: &str, tokens: Option<u64>| Step::Write {
        call_id: id.to_string(),
        path: format!("{id}.txt"),
        content: "x".repeat(400),
        prompt_tokens: tokens,
    };
    let steps = vec![
        big("a", Some(under_report)),
        // The next turns report nothing; a stale anchor of `under_report` plus the
        // signed delta from the growing history would cross the budget and fire.
        big("b", None),
        big("c", None),
        Step::Text("done".to_string(), None),
    ];
    let run = run(steps, budget, "Write files and report.");
    run.expect_complete();
    assert!(
        run.applied().is_empty(),
        "a stale anchor must not keep firing after a no-count reply: {:?}",
        run.events
    );
}

// A pinned user message that alone exceeds the budget reports over_budget with no
// removal, at the wiring level.
#[test]
fn a_pinned_user_over_budget_reports_over_budget_without_removal() {
    let dir = tempfile::tempdir().unwrap();
    let budget = (fixed_overhead(dir.path()) as usize) + 100;
    // Seed a single oversized user message over the budget; nothing else is
    // removable, so the token pass reports over_budget and removes nothing.
    let mut session = SessionSnapshot::new();
    session
        .messages
        .push(ConversationMessage::user("x".repeat(40_000)));
    let steps = vec![
        Step::Text("done".to_string(), Some((budget * 3) as u64)),
        Step::Text("done again".to_string(), Some((budget * 3) as u64)),
    ];
    let run = run_seeded(steps, budget, "report", session);
    run.expect_complete();
    let applied = run.applied();
    assert!(!applied.is_empty(), "the over-budget user fires a pass");
    assert_eq!(applied[0]["removed_groups"], 0, "nothing removable is left");
    assert_eq!(applied[0]["over_budget"], true);
}

// Criterion 5: the new event survives the strict scrub only in its own record,
// and its name and enum words are fixed identifiers.
#[test]
fn compaction_applied_event_is_registered_for_scrub() {
    assert!(is_fixed_identifier(APPLIED));
    for word in ["actual_usage", "fallback_estimate", "character_budget"] {
        assert!(is_fixed_identifier(word), "{word}");
    }

    let dir = tempfile::tempdir().unwrap();
    let events = dir.path().join("events.jsonl");
    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential("COMPAT_API_KEY", "projected_after_tokens")
        .expect("a schema key is not a reserved identifier");
    let previous = current();
    set_current(Some(RedactionContext::from_catalog(catalog)));
    commandagent::eval_events::emit(
        Some(&events),
        json!({
            "event": APPLIED,
            "trigger_basis": "actual_usage",
            "projected_prompt_tokens": 70_000,
            "projected_after_tokens": 40_000,
            "context_budget": 65_536,
            "low_watermark_tokens": 49_152,
            "compacted_blocks": 2,
            "removed_groups": 1,
            "over_budget": false,
        }),
    );
    set_current(previous);
    let line: Value = serde_json::from_str(
        std::fs::read_to_string(&events)
            .unwrap()
            .lines()
            .last()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(line["event"], APPLIED);
    assert_eq!(line["trigger_basis"], "actual_usage");
    assert_eq!(line["projected_after_tokens"], 40_000);
    assert_eq!(line["removed_groups"], 1);
    assert!(line.get("<redacted>").is_none(), "{line}");
}

// The Stage 2 core is exercised here too, without provider reasoning types.
#[test]
fn stage_two_core_reaches_low_watermark_when_reasoning_is_off() {
    let budget = 4_000usize;
    let mut messages = vec![ConversationMessage::system("system")];
    for id in ["a", "b", "c", "d", "e", "f"] {
        messages.push(ConversationMessage::assistant(
            "",
            vec![ToolCall {
                id: id.to_string(),
                name: "Write".to_string(),
                arguments: json!({"path": format!("{id}.txt"), "content": "x".repeat(4_000)}),
            }],
        ));
        messages.push(ConversationMessage::tool_result(
            "Write",
            Some(id),
            "ok\n".to_string(),
        ));
    }
    messages.push(ConversationMessage::user("final"));
    let before = messages.len();
    let mut tracker = CompactionBudgetTracker::new(budget);
    tracker.set_overhead_tokens(0);
    tracker.observe_reply(Some(budget as u64), tracker.request_estimate(&messages, 0));
    let (outcome, applied) = compact_for_request(&mut messages, false, 0, &mut tracker);
    let applied = applied.expect("the projection over budget applies compaction");
    assert!(applied.removed_groups > 0, "{applied:?}");
    assert!(messages.len() < before, "history was removed");
    assert!(
        applied.projected_after_tokens < budget as u64,
        "{applied:?}"
    );
    assert!(
        applied.projected_after_tokens <= applied.low_watermark_tokens,
        "the stage-two pass is named for the low watermark it reaches: {applied:?}"
    );
    assert!(!outcome.over_budget, "characters fit after the pass");
    let calls = messages
        .iter()
        .filter(|message| !message.tool_calls.is_empty())
        .count();
    let outputs = messages
        .iter()
        .filter(|message| message.role == "tool")
        .count();
    assert_eq!(calls, outputs);
}

// Issue #1301: after three empty replies the fresh retry sends the user prompt
// alone, and its reported count must not anchor the full session history.
#[test]
fn fresh_retry_after_empty_replies_does_not_anchor_the_history() {
    let dir = tempfile::tempdir().unwrap();
    let budget = (fixed_overhead(dir.path()) as usize) + 2_000;
    let prompt = "Write files and report.";
    let steps = vec![
        Step::Write {
            call_id: "a".to_string(),
            path: "a.txt".to_string(),
            content: "ok\n".to_string(),
            prompt_tokens: Some(10),
        },
        Step::Text(String::new(), Some(10)),
        Step::Text(String::new(), Some(10)),
        Step::Text(String::new(), Some(10)),
        // The fresh retry's request is the prompt alone, so this count is far
        // above the full history's estimate. If the loop anchored it, the next
        // turn would project over budget and compact.
        Step::Write {
            call_id: "b".to_string(),
            path: "b.txt".to_string(),
            content: "ok\n".to_string(),
            prompt_tokens: Some((budget as u64) * 10),
        },
        Step::Text("done".to_string(), Some(10)),
    ];
    let run = run_at(steps, budget, prompt, dir.path());
    run.expect_complete();
    assert_eq!(run.requests.len(), 6, "one request per turn");
    // The fresh retry carries the prompt alone, not the session history.
    let fresh = &run.requests[4];
    assert_eq!(
        fresh.len(),
        2,
        "the system prompt and the prompt: {fresh:?}"
    );
    assert_eq!(fresh[0].role, "system");
    assert_eq!(fresh[1].role, "user");
    assert_eq!(fresh[1].content, prompt);
    // The escalation names the three nudges and the fresh retry, and the
    // recovery says the fresh retry answered.
    let stages: Vec<Value> = run
        .events
        .iter()
        .filter(|event| event["event"] == "empty_response_escalation")
        .map(|event| event["stage"].clone())
        .collect();
    assert_eq!(
        stages,
        vec![
            json!("nudge_1"),
            json!("nudge_2"),
            json!("fresh_session_retry_scheduled"),
            json!("fresh_session_retry"),
        ]
    );
    assert!(run.events.iter().any(|event| {
        event["event"] == "empty_response_recovered"
            && event["after_empty_responses"] == 3
            && event["fresh_session_retry"] == true
    }));
    assert!(
        run.applied().is_empty(),
        "the fresh retry's count never became the anchor: {:?}",
        run.events
    );
}

// Issue #1301: a large non-empty reply is popped by the completion-without-write
// feedback after its count anchored the turn, so neither the popped reply's tokens
// nor the one-turn feedback message reach the next projection. The anchor is taken
// first and the pop happens after it, so a tracker that kept the popped reply's
// tokens would project them and compact.
#[test]
fn a_popped_reply_and_its_transient_feedback_leave_the_projection() {
    let dir = tempfile::tempdir().unwrap();
    let budget = (fixed_overhead(dir.path()) as usize) + 2_000;
    let prompt = "Write files and report.";
    let feedback = commandagent::minimal_loop::feedback::completion_without_write();
    let feedback_tokens = estimate_tokens(&feedback) as usize;
    // The popped reply is thousands of tokens of text. Turn 1's projection adds
    // the one-turn feedback and must fire at exactly budget + 5; the feedback
    // leaves the request at Turn 2 (its subtraction is pinned by
    // `a_transient_feedback_is_subtracted_when_it_leaves_the_request`).
    let popped = format!("I will prepare the notes now. {}", "detail ".repeat(2_000));
    let steps = vec![
        Step::Text(popped.clone(), Some((budget - feedback_tokens + 5) as u64)),
        Step::Write {
            call_id: "a".to_string(),
            path: "a.txt".to_string(),
            content: "ok\n".to_string(),
            prompt_tokens: Some(10),
        },
        Step::Text("done".to_string(), Some(10)),
    ];
    let run = run_at(steps, budget, prompt, dir.path());
    run.expect_complete();
    assert_eq!(run.requests.len(), 3, "one request per turn");
    // The transient feedback is in the Write turn's request and gone from the
    // last one.
    assert!(request_text(&run.requests[1]).contains(&feedback));
    let last = request_text(&run.requests[2]);
    assert!(!last.contains(&feedback), "{last}");
    // The popped reply is in no later request.
    assert!(!request_text(&run.requests[1]).contains("prepare the notes"));
    assert!(!last.contains("prepare the notes"), "{last}");
    // The pass reads the anchor plus the one-turn feedback only: the popped
    // reply's thousands of tokens are not in the projection.
    let applied = run.applied();
    assert_eq!(applied.len(), 1, "{:?}", run.events);
    assert_eq!(
        applied[0]["projected_prompt_tokens"].as_u64().unwrap(),
        (budget + 5) as u64,
        "the projection is the anchor plus the feedback, without the popped reply: {:?}",
        run.events
    );
    assert_eq!(applied[0]["removed_groups"], 0);
}

// Issue #1301 fix2: the one-turn feedback is added to the projection while the
// request carries it, and the next turn subtracts it once it is gone. The
// reformulated empty-response feedback repeats the prompt, so it is far larger
// than the one Write run after it: if the tracker failed to subtract it, the
// next projection would cross the budget and compact.
#[test]
fn a_transient_feedback_is_subtracted_when_it_leaves_the_request() {
    let dir = tempfile::tempdir().unwrap();
    let budget = (fixed_overhead(dir.path()) as usize) + 2_000;
    let prompt = format!("Write the report. {}", "detail ".repeat(200));
    let nudge = commandagent::minimal_loop::feedback::empty_response();
    let reformulated = commandagent::minimal_loop::feedback::empty_response_reformulated(&prompt);
    assert!(
        estimate_tokens(&reformulated) > estimate_tokens(&nudge) + 200,
        "the long feedback must dwarf the one Write run it precedes"
    );
    let steps = vec![
        // Both empty replies are popped; their counts anchor the turn and the
        // second one carries the long reformulated feedback into Turn 2.
        Step::Text(String::new(), Some(10)),
        Step::Text(String::new(), Some(10)),
        Step::Write {
            call_id: "a".to_string(),
            path: "a.txt".to_string(),
            content: "ok\n".to_string(),
            prompt_tokens: Some((budget - 10) as u64),
        },
        Step::Text("done".to_string(), Some(10)),
    ];
    let run = run_at(steps, budget, &prompt, dir.path());
    run.expect_complete();
    assert_eq!(run.requests.len(), 4, "one request per turn");
    // The first nudge is in Turn 1's request, the long reformulated nudge in
    // Turn 2's request, and neither in Turn 3's.
    assert!(request_text(&run.requests[1]).contains(&nudge));
    assert!(request_text(&run.requests[2]).contains(&reformulated));
    let last = request_text(&run.requests[3]);
    assert!(!last.contains(&reformulated), "{last}");
    assert!(!last.contains(&nudge), "{last}");
    // Turn 2 projects the long feedback; Turn 3 subtracts it. Without that
    // subtraction, Turn 3's projection is the budget minus ten plus the Write
    // run and crosses the budget.
    assert!(
        run.applied().is_empty(),
        "the feedback is subtracted once it leaves the request: {:?}",
        run.events
    );
}

// Issue #1301: after a native tool-parse error the loop falls back to the XML
// prompt, and the projection follows the smaller XML overhead as a signed
// change from the anchored native request, not a retained or summed estimate.
#[test]
fn native_to_xml_fallback_projects_the_smaller_xml_overhead() {
    let dir = tempfile::tempdir().unwrap();
    let native = fixed_overhead(dir.path());
    let xml = xml_overhead(dir.path());
    assert!(
        native > xml,
        "the native schemas cost more than the XML tool list: {native} vs {xml}"
    );
    let budget = (native as usize) + 2_000;
    let reported = (budget as u64) + 2 * (native - xml);
    let error = "parse error: malformed native payload";
    let feedback_tokens = estimate_tokens(
        &commandagent::minimal_loop::feedback::malformed_tool_call(error),
    );
    let steps = vec![
        Step::Write {
            call_id: "a".to_string(),
            path: "a.txt".to_string(),
            content: "ok\n".to_string(),
            prompt_tokens: Some(reported),
        },
        Step::Fail(error.to_string()),
        Step::Write {
            call_id: "b".to_string(),
            path: "b.txt".to_string(),
            content: "ok\n".to_string(),
            prompt_tokens: Some(10),
        },
        Step::Text("done".to_string(), Some(10)),
    ];
    let run = run_at(steps, budget, "Write files and report.", dir.path());
    run.expect_complete();
    assert_eq!(run.requests.len(), 4, "one request per turn");
    // The fallback decision is recorded, the failing turn was native, and the
    // turn after it sends no schemas and the XML instructions.
    assert!(run.events.iter().any(|event| {
        event["event"] == "fallback_decision"
            && event["from"] == "native_tools"
            && event["to"] == "xml_fallback"
            && event["allowed"] == true
    }));
    assert!(
        !run.request_tools[1].is_empty(),
        "the failing turn was native"
    );
    assert!(
        run.request_tools[2].is_empty(),
        "the XML fallback sends no native schemas"
    );
    assert!(run.requests[2][0].content.contains("<anvil_tool_call"));

    let applied = run.applied();
    assert_eq!(
        applied.len(),
        2,
        "one pass before and one after: {:?}",
        run.events
    );
    assert_eq!(applied[0]["trigger_basis"], "actual_usage");
    assert_eq!(applied[1]["trigger_basis"], "actual_usage");
    let native_projection = applied[0]["projected_prompt_tokens"].as_u64().unwrap();
    let xml_projection = applied[1]["projected_prompt_tokens"].as_u64().unwrap();
    assert_eq!(
        xml_projection,
        native_projection - (native - xml) + feedback_tokens,
        "the fallback lowers the projection by the schema cost and adds only the one-turn feedback"
    );
}

// Issue #1301 fix1: the stage-session reset clears the token anchor. The reset
// is gated on COMMANDAGENT_STAGE_SESSION_POLICY and the stage set comes from an
// extension profile and its profile-tool registry, all selected through the
// environment; the session therefore runs in a child process of the product
// binary with those variables on its own command, against a loopback fake
// provider. This test process never mutates its environment (`set_var` /
// `remove_var`), and no real provider or external network is used. The gate is
// the one `tests/structured_stage_receipts.rs` uses for the same stage tools:
// the strict isolation exists on macOS, so the test is compiled only there.
#[cfg(target_os = "macos")]
mod stage_session_reset {
    use std::io::{Read as _, Write as _};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use commandagent::tools::profile_tools::directory_pin;
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};

    const PROFILE: &str = "compaction-stage-reset";
    const UPPER_TOOL_ID: &str = "compaction-stage-upper";
    const LOWER_TOOL_ID: &str = "compaction-stage-lower";
    const UPPER_TOOL: &str = "ProposeUpper";
    const LOWER_TOOL: &str = "ProposeLower";
    const UPPER_OUTPUT: &str = "out/upper.json";
    const LOWER_OUTPUT: &str = "out/lower.json";
    const FIXED_INPUT: &str = "fixed/seed.json";
    const CANDIDATE: &[u8] = b"{\"stage\":\"candidate\"}\n";

    type Responder = Arc<dyn Fn(usize, &Value) -> String + Send + Sync>;

    fn sha256(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    fn encode_base64(bytes: &[u8]) -> String {
        const SYMBOLS: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut text = String::new();
        for chunk in bytes.chunks(3) {
            let word = (u32::from(chunk[0]) << 16)
                | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
                | u32::from(*chunk.get(2).unwrap_or(&0));
            for index in 0..4 {
                if index <= chunk.len() {
                    text.push(SYMBOLS[(word >> (18 - 6 * index) & 63) as usize] as char);
                } else {
                    text.push('=');
                }
            }
        }
        text
    }

    /// The extension profile: two stages over two propose-artifacts tools, so
    /// sealing the first leaves the second unmet and takes a stage boundary.
    fn manifest() -> String {
        format!(
            "[metadata]\nid = \"{PROFILE}\"\ndisplay_name = \"Compaction stage reset\"\nschema_version = \"v2\"\ntask_family = \"generic\"\n[plan]\nintent = \"create\"\nphases = [\n  {{ id = \"implementation\", prompt = \"Write the notes for {{goal}}.\" }},\n]\n[artifacts]\nrequired = [\"notes.txt\"]\n[guidance.variants.contract]\ntriggers = [{{ condition = \"always\" }}]\nmessages = {{ instruction = \"Write notes.txt.\" }}\n[[checks.final]]\nid = \"scaffold_files_present\"\nparams = {{ files = [\"notes.txt\"] }}\n[profile_tools]\nschema_version = \"profile-tool.declaration/v2\"\nbuiltin_tools = [\"Read\"]\ntools = [\n  {{ id = \"{UPPER_TOOL_ID}\", effect = \"propose-artifacts\" }},\n  {{ id = \"{LOWER_TOOL_ID}\", effect = \"propose-artifacts\" }},\n]\n[profile_tools.stages]\nstages = [\n  {{ id = \"upper\", targets = [{{ id = \"main\", tool_id = \"{UPPER_TOOL_ID}\" }}] }},\n  {{ id = \"lower\", targets = [{{ id = \"main\", tool_id = \"{LOWER_TOOL_ID}\" }}] }},\n]\n"
        )
    }

    /// The fixed stage floor an operator declares for each target.
    fn floor() -> Value {
        json!({
            "required_checks": ["shape"],
            "attempts_per_target": 4,
            "attempts_per_run": 16,
            "deadline_seconds": 600,
        })
    }

    fn stage_schema(inputs: &[&str]) -> Value {
        json!({
            "protocol": "profile-tool.schema/v1",
            "root": {
                "type": "object",
                "additionalProperties": false,
                "required": ["mode", "expected_revision"],
                "properties": {
                    "mode": {"type": "string", "enum": ["good", "bad"]},
                    "expected_revision": {"type": "string"},
                },
            },
            "inputs": inputs,
        })
    }

    /// Passes unless the arguments ask it not to, and answers the committed
    /// candidate bytes. Bash has no digest or base64 builtin, so both are
    /// computed here and written into the fixed script.
    fn tool_script() -> String {
        format!(
            r#"IFS= read -r request
take() {{ local pattern="\"$1\":\"([^\"]+)\""; [[ $request =~ $pattern ]] && printf -v "$2" '%s' "${{BASH_REMATCH[1]}}"; }}
take request_id rid; take tool_id tid; take runtime_sha256 run; take input_revision rev; take schema_sha256 sch
status=passed
if [[ $request == *'"mode":"bad"'* ]]; then status=failed; fi
printf '%s' "{{\"protocol\":\"profile-tool.result/v1\",\"request_id\":\"$rid\",\"tool_id\":\"$tid\",\"runtime_sha256\":\"$run\",\"input_revision\":\"$rev\",\"schema_sha256\":\"$sch\",\"checks\":[{{\"id\":\"shape\",\"status\":\"$status\"}}],\"outputs\":[{{\"id\":\"artifact\",\"sha256\":\"{digest}\",\"bytes_base64\":\"{encoded}\"}}],\"diagnostics\":[]}}"
"#,
            digest = sha256(CANDIDATE),
            encoded = encode_base64(CANDIDATE),
        )
    }

    fn write_tool(
        registry: &Path,
        base: &Path,
        id: &str,
        name: &str,
        output: &str,
        inputs: &[&str],
    ) {
        let directory = base.join("tools").join(id);
        std::fs::create_dir_all(&directory).unwrap();
        let script = directory.join("tool.sh");
        std::fs::write(&script, tool_script()).unwrap();
        let shell = std::fs::canonicalize("/bin/bash").unwrap();
        let schema = stage_schema(inputs);
        let descriptor = json!({
            "protocol": "profile-tool.descriptor/v1",
            "tool_id": id,
            "name": name,
            "version": "1.0.0",
            "description": "Propose one artifact for the compaction stage fixture.",
            "effect": "propose-artifacts",
            "parameters": [],
            "schema_sha256": sha256(serde_json::to_string(&schema).unwrap().as_bytes()),
            "schema": schema,
            "runtime": {"kind": "pinned_process", "id": "fixed-script"},
            "limits": {"max_input_bytes": 1 << 20, "max_output_bytes": 64 * 1024},
            "process": {
                "protocol": "profile-tool.process/v1",
                "executable": {
                    "path": shell,
                    "sha256": sha256(&std::fs::read(&shell).unwrap()),
                },
                "dependency_directories": [{
                    "path": directory,
                    "sha256": directory_pin(&directory).unwrap(),
                }],
                "argv": [script],
                "cwd": directory,
                "env": {"TOOL_MODE": "fixture"},
                "limits": {"timeout_ms": 10_000, "max_result_bytes": 64 * 1024},
                "outputs": [{"id": "artifact", "path": output}],
            },
            "stage": floor(),
        });
        std::fs::write(
            registry.join(format!("profile-tools/{id}.json")),
            descriptor.to_string(),
        )
        .unwrap();
    }

    struct Fixture {
        _extension: tempfile::TempDir,
        _operator: tempfile::TempDir,
        _workspace: tempfile::TempDir,
        _state: tempfile::TempDir,
        _evidence: tempfile::TempDir,
        extension: PathBuf,
        registry: PathBuf,
        root: PathBuf,
        state: PathBuf,
        events: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let extension_temp = tempfile::tempdir().unwrap();
            let extension = std::fs::canonicalize(extension_temp.path()).unwrap();
            let directory = extension.join(format!("profiles/{PROFILE}"));
            std::fs::create_dir_all(&directory).unwrap();
            std::fs::write(directory.join("manifest.toml"), manifest()).unwrap();
            let operator_temp = tempfile::tempdir().unwrap();
            let operator = std::fs::canonicalize(operator_temp.path()).unwrap();
            let registry = operator.join("registry");
            std::fs::create_dir_all(registry.join("profile-tools")).unwrap();
            write_tool(
                &registry,
                &operator,
                UPPER_TOOL_ID,
                UPPER_TOOL,
                UPPER_OUTPUT,
                &[FIXED_INPUT],
            );
            write_tool(
                &registry,
                &operator,
                LOWER_TOOL_ID,
                LOWER_TOOL,
                LOWER_OUTPUT,
                &[UPPER_OUTPUT, FIXED_INPUT],
            );
            let workspace_temp = tempfile::tempdir().unwrap();
            let root = std::fs::canonicalize(workspace_temp.path()).unwrap();
            std::fs::create_dir_all(root.join("fixed")).unwrap();
            std::fs::write(root.join(FIXED_INPUT), b"a fixed seed").unwrap();
            std::fs::write(root.join("notes.txt"), b"the notes\n").unwrap();
            let state_temp = tempfile::tempdir().unwrap();
            let state = std::fs::canonicalize(state_temp.path()).unwrap();
            let evidence_temp = tempfile::tempdir().unwrap();
            let evidence = std::fs::canonicalize(evidence_temp.path()).unwrap();
            let events = evidence.join("events.jsonl");
            Self {
                extension,
                registry,
                root,
                state,
                events,
                _extension: extension_temp,
                _operator: operator_temp,
                _workspace: workspace_temp,
                _state: state_temp,
                _evidence: evidence_temp,
            }
        }

        fn run(&self, url: &str, policy: &str) -> std::process::Output {
            let home = tempfile::tempdir().unwrap();
            std::process::Command::new(env!("CARGO_BIN_EXE_commandagent"))
                .arg("--extension-root")
                .arg(&self.extension)
                .args(["--model", "m", "--chat-retries", "0"])
                .args(["--provider", "lm-studio", "--lm-studio-host", url])
                .args(["--yes", "--max-iterations", "8"])
                .arg("--state-dir")
                .arg(&self.state)
                .args(["--profile", PROFILE, "--prompt", "Submit both stages."])
                .current_dir(&self.root)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", home.path())
                .env("COMMANDAGENT_ADAPTER_CONFIG_ROOT", &self.registry)
                .env("COMMANDAGENT_EVAL_EVENTS", &self.events)
                .env("COMMANDAGENT_STAGE_SESSION_POLICY", policy)
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap()
        }

        fn events(&self) -> Vec<Value> {
            std::fs::read_to_string(&self.events)
                .unwrap_or_default()
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .collect()
        }
    }

    struct FakeHttp {
        addr: SocketAddr,
        url: String,
        requests: Arc<Mutex<Vec<Value>>>,
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl FakeHttp {
        fn start(responder: Responder) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(false).unwrap();
            let addr = listener.local_addr().unwrap();
            let url = format!("http://{addr}");
            let requests: Arc<Mutex<Vec<Value>>> = Arc::default();
            let stop = Arc::new(AtomicBool::new(false));
            let thread = {
                let (requests, stop) = (requests.clone(), stop.clone());
                std::thread::spawn(move || {
                    while !stop.load(Ordering::SeqCst) {
                        let Ok((stream, _)) = listener.accept() else {
                            break;
                        };
                        if stop.load(Ordering::SeqCst) {
                            break;
                        }
                        serve(stream, &requests, &responder);
                    }
                })
            };
            Self {
                addr,
                url,
                requests,
                stop,
                thread: Some(thread),
            }
        }

        fn finish(mut self) -> Vec<Value> {
            self.stop.store(true, Ordering::SeqCst);
            // Wake the blocking accept so the loop can see the stop flag.
            let _ = TcpStream::connect(self.addr);
            self.thread.take().unwrap().join().unwrap();
            self.requests.lock().unwrap().clone()
        }
    }

    fn serve(mut stream: TcpStream, requests: &Mutex<Vec<Value>>, responder: &Responder) {
        stream.set_nonblocking(false).unwrap();
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 8192];
        let body_start = loop {
            let read = stream.read(&mut chunk).unwrap_or(0);
            if read == 0 {
                return;
            }
            bytes.extend_from_slice(&chunk[..read]);
            if let Some(position) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                break position + 4;
            }
        };
        let head = String::from_utf8_lossy(&bytes[..body_start]).to_ascii_lowercase();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        while bytes.len() < body_start + length {
            let read = stream.read(&mut chunk).unwrap_or(0);
            if read == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..read]);
        }
        let body: Value = serde_json::from_slice(&bytes[body_start..]).unwrap_or(Value::Null);
        let index = {
            let mut requests = requests.lock().unwrap();
            requests.push(body.clone());
            requests.len()
        };
        let reply = responder(index, &body);
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
            reply.len()
        );
        let _ = stream.write_all(response.as_bytes());
    }

    fn text_reply(content: &str, prompt_tokens: u64) -> String {
        json!({
            "choices": [{"message": {"role": "assistant", "content": content}}],
            "usage": {"prompt_tokens": prompt_tokens, "completion_tokens": 1},
        })
        .to_string()
    }

    fn tool_reply(name: &str, mode: &str, revision: &str, prompt_tokens: u64) -> String {
        let arguments = json!({"mode": mode, "expected_revision": revision}).to_string();
        json!({
            "choices": [{"message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "id": "call-0",
                    "type": "function",
                    "function": {"name": name, "arguments": arguments},
                }],
            }}],
            "usage": {"prompt_tokens": prompt_tokens, "completion_tokens": 1},
        })
        .to_string()
    }

    fn last_tool_answer(body: &Value) -> Option<Value> {
        let text = body["messages"]
            .as_array()?
            .iter()
            .rev()
            .find(|message| message["role"] == "tool")?
            .get("content")?
            .as_str()?;
        serde_json::from_str(text).ok()
    }

    /// The lower target's revision: from the upper stage's answer when the batch
    /// is still in the session, or from the reset handoff when it is not.
    fn lower_revision(body: &Value) -> Option<String> {
        if let Some(answer) = last_tool_answer(body) {
            let revision = answer["stage"]["downstream"]
                .as_array()
                .and_then(|downstream| downstream.first())
                .and_then(|target| target["revision"].as_str());
            if let Some(revision) = revision {
                return Some(revision.to_string());
            }
        }
        let text = body["messages"]
            .as_array()?
            .iter()
            .filter_map(|message| message["content"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let line = text
            .lines()
            .find(|line| line.starts_with("- lower/main: function "))?;
        line.split("expected_revision ")
            .nth(1)?
            .split(',')
            .next()
            .map(|revision| revision.trim().to_string())
    }

    fn responder(high: u64) -> Responder {
        Arc::new(move |index, body| match index {
            1 => tool_reply(UPPER_TOOL, "good", "initial", high),
            2 => match lower_revision(body) {
                Some(revision) => tool_reply(LOWER_TOOL, "good", &revision, 10),
                None => text_reply("done", 10),
            },
            _ => text_reply("All stages are sealed and every check passed.", 10),
        })
    }

    fn applied(events: &[Value]) -> Vec<Value> {
        events
            .iter()
            .filter(|event| event["event"] == "compaction_applied")
            .cloned()
            .collect()
    }

    /// The pre-reset anchor is a count far above the budget. With the reset it is
    /// gone, so the first request after the boundary projects small and records no
    /// pass. Without the reset (`shared`) the same input keeps the anchor and
    /// projects it, which is the control.
    #[test]
    fn a_stage_session_reset_clears_the_token_anchor() {
        const HIGH: u64 = 999_999;

        let fresh = Fixture::new();
        let http = FakeHttp::start(responder(HIGH));
        let fresh_output = fresh.run(&http.url, "fresh_per_stage");
        let fresh_requests = http.finish();
        let fresh_events = fresh.events();
        let said = format!(
            "fresh_per_stage: {}\n--- stdout\n{}\n--- stderr\n{}",
            fresh_output.status,
            String::from_utf8_lossy(&fresh_output.stdout),
            String::from_utf8_lossy(&fresh_output.stderr),
        );
        assert!(fresh_output.status.success(), "{said}");
        assert!(
            fresh_requests.len() >= 3,
            "the boundary request and its follow-up: {}",
            fresh_requests.len()
        );
        assert!(
            fresh_events
                .iter()
                .any(|event| event["event"] == "structured_stage_session_reset"),
            "the boundary reset happened: {fresh_events:?}"
        );
        assert!(
            applied(&fresh_events).is_empty(),
            "the reset dropped the high anchor, so no pass follows it: {fresh_events:?}"
        );

        let shared = Fixture::new();
        let http = FakeHttp::start(responder(HIGH));
        let shared_output = shared.run(&http.url, "shared");
        let shared_requests = http.finish();
        let shared_events = shared.events();
        let said = format!(
            "shared: {}\n--- stdout\n{}\n--- stderr\n{}",
            shared_output.status,
            String::from_utf8_lossy(&shared_output.stdout),
            String::from_utf8_lossy(&shared_output.stderr),
        );
        assert!(shared_output.status.success(), "{said}");
        assert!(
            shared_requests.len() >= 3,
            "the same requests without a reset: {}",
            shared_requests.len()
        );
        assert!(
            !shared_events
                .iter()
                .any(|event| event["event"] == "structured_stage_session_reset"),
            "no reset without the opt-in policy: {shared_events:?}"
        );
        let applied = applied(&shared_events);
        assert!(
            !applied.is_empty(),
            "without the reset the high anchor survives: {shared_events:?}"
        );
        assert!(
            applied[0]["projected_prompt_tokens"].as_u64().unwrap() > 100_000,
            "the surviving anchor is what crosses the budget: {:?}",
            applied[0]
        );
    }
}
