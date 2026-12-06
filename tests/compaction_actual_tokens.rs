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

/// One scripted provider reply.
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
}

impl Step {
    fn reply(&self) -> AssistantReply {
        match self {
            Step::Text(content, tokens) => AssistantReply {
                content: content.clone(),
                tool_calls: Vec::new(),
                prompt_tokens: *tokens,
                completion_tokens: None,
            },
            Step::Write {
                call_id,
                path,
                content,
                prompt_tokens,
            } => AssistantReply {
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: call_id.clone(),
                    name: "Write".to_string(),
                    arguments: json!({"path": path, "content": content}),
                }],
                prompt_tokens: *prompt_tokens,
                completion_tokens: None,
            },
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
        Ok(replies.remove(0).reply())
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
    _dir: tempfile::TempDir,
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
    mut session: SessionSnapshot,
) -> Run {
    let dir = tempfile::tempdir().unwrap();
    let mut client = Scripted::new(steps);
    let cfg = config(dir.path(), context_budget);
    let outcome =
        run_session_with_outcome_with_ui(&mut client, &mut session, prompt, &[], &cfg, &NoUi)
            .map(|_| ())
            .map_err(|error| format!("{error:#}"));
    let requests = client.requests.lock().unwrap().clone();
    let events = std::fs::read_to_string(dir.path().join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect();
    Run {
        _dir: dir,
        requests,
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
