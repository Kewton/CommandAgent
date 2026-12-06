//! Issue #1275: actual-token-anchored compaction with two-stage hysteresis.
//!
//! The character estimate in [`super::compact_if_needed_for`] never sees the tool
//! schemas, the tool-call arguments, or the CJK text a request really carries, so
//! a provider can report an input well above `context_budget` while the history
//! still looks small. This leaf feeds the provider's own prompt-token count back
//! into a projection of the next turn, and only widens compaction (never narrows
//! it) when that projection crosses the budget.
//!
//! Two properties keep the prompt prefix cache intact:
//! - while the projection is below `context_budget` and today's character rule
//!   does not fire, nothing is removed and no event is written;
//! - after a pass, the projection is the anchor minus what the pass removed, so a
//!   stale pre-compaction usage cannot trigger a second pass on its own.
//!
//! When the fixed overhead (tool schemas plus the system prompt) alone reaches the
//! budget, this module returns today's behaviour byte for byte: the token trigger
//! is off, and every decision goes through [`super::compact_if_needed_for`].

use std::ops::Range;
use std::path::Path;

use serde_json::json;

use super::{
    CompactionOutcome, OVER_BUDGET_EVENT, clear_stale_reasoning, group_holds, is_call_run,
    message_chars, message_groups, pinned_indices, protected_indices,
};
use crate::config::Config;
use crate::minimal_loop::prompt::{PromptGuidance, ToolPromptMode, build_guided_request_messages};
use crate::state::ConversationMessage;
use crate::tools::registry::ToolSpec;

/// The event recorded when the token trigger runs a pass or finds nothing to
/// remove while the projection is still over budget (Issue #1275). It is an
/// additive event: `compaction_over_budget` keeps its meaning unchanged.
pub const COMPACTION_APPLIED_EVENT: &str = "compaction_applied";

/// The fraction of `context_budget` a token-driven Stage 2 aims for, unless the
/// fixed overhead pushes the midpoint higher.
const LOW_WATERMARK_PERCENT: u64 = 75;

/// The CJK-aware fallback token estimate: ASCII bytes over four plus non-ASCII
/// bytes over two, rounded up. It is never lower than today's `bytes / 4`, so a
/// provider that reports nothing is not compacted later than before.
pub fn estimate_tokens(text: &str) -> u64 {
    let mut ascii = 0u64;
    let mut other = 0u64;
    for byte in text.bytes() {
        if byte < 0x80 {
            ascii = ascii.saturating_add(1);
        } else {
            other = other.saturating_add(1);
        }
    }
    ascii
        .saturating_add(other.saturating_mul(2))
        .saturating_add(3)
        / 4
}

/// The estimate of one message as the request would carry it: its content (an
/// assistant message that carries tool calls sends no content), the replayed
/// reasoning, and every tool-call name and JSON argument.
pub fn estimate_message_tokens(message: &ConversationMessage) -> u64 {
    let content = if message.role == "assistant" && !message.tool_calls.is_empty() {
        ""
    } else {
        message.content.as_str()
    };
    let mut tokens = estimate_tokens(content);
    if let Some(name) = message.name.as_deref() {
        tokens = tokens.saturating_add(estimate_tokens(name));
    }
    if let Some(id) = message.tool_call_id.as_deref() {
        tokens = tokens.saturating_add(estimate_tokens(id));
    }
    for call in &message.tool_calls {
        tokens = tokens.saturating_add(estimate_tokens(&call.name));
        let arguments = serde_json::to_string(&call.arguments).unwrap_or_default();
        tokens = tokens.saturating_add(estimate_tokens(&arguments));
    }
    tokens.saturating_add(estimate_tokens(&reasoning_text(message)))
}

fn reasoning_text(message: &ConversationMessage) -> String {
    match &message.reasoning.shape {
        Some(crate::providers::reasoning_replay::ReasoningShape::Details(blocks)) => blocks
            .iter()
            .map(|block| block.text())
            .collect::<Vec<_>>()
            .join(""),
        Some(crate::providers::reasoning_replay::ReasoningShape::Text { text, .. }) => text.clone(),
        Some(crate::providers::reasoning_replay::ReasoningShape::Compacted(_)) | None => {
            String::new()
        }
    }
}

/// The estimate of a whole message list as the request would carry it.
pub fn estimate_messages_tokens(messages: &[ConversationMessage]) -> u64 {
    messages.iter().fold(0u64, |total, message| {
        total.saturating_add(estimate_message_tokens(message))
    })
}

/// The estimate of the tool schemas on a native turn; zero when the turn sends no
/// schemas (the XML fallback lists them in the system prompt instead).
pub fn estimate_tools_tokens(tools: &[ToolSpec], native: bool) -> u64 {
    if !native {
        return 0;
    }
    serde_json::to_string(tools)
        .map(|json| estimate_tokens(&json))
        .unwrap_or_default()
}

/// The estimate of the system prompt this turn sends, built exactly as the loop
/// builds it (current mode and guidance).
fn estimate_system_tokens(
    specs: &[ToolSpec],
    root: &Path,
    guidance: PromptGuidance<'_>,
    mode: ToolPromptMode,
) -> u64 {
    let built = build_guided_request_messages(&[], specs, root, None, guidance, mode);
    built
        .first()
        .map(|message| estimate_tokens(&message.content))
        .unwrap_or_default()
}

/// The projection of the next turn's prompt tokens, anchored on the last
/// provider-reported count (Issue #1275).
///
/// `delta` is the estimate of the next request minus the estimate of the request
/// that produced the anchor, signed and saturating, so a pop, a fresh retry, or
/// a removal between turns moves the projection by what actually changed instead
/// of summing pushes.
#[derive(Debug, Clone, Default)]
pub struct CompactionBudgetTracker {
    context_budget: usize,
    overhead_tokens: u64,
    anchor: Option<u64>,
    anchored_request_estimate: Option<u64>,
}

impl CompactionBudgetTracker {
    pub fn new(context_budget: usize) -> Self {
        Self {
            context_budget,
            overhead_tokens: 0,
            anchor: None,
            anchored_request_estimate: None,
        }
    }

    pub fn context_budget(&self) -> usize {
        self.context_budget
    }

    pub fn overhead_tokens(&self) -> u64 {
        self.overhead_tokens
    }

    pub fn set_overhead_tokens(&mut self, overhead_tokens: u64) {
        self.overhead_tokens = overhead_tokens;
    }

    pub fn anchor(&self) -> Option<u64> {
        self.anchor
    }

    /// The estimate of a request built from this history, using the same view the
    /// projection uses: the fixed overhead plus the history plus transient
    /// feedback.
    pub fn request_estimate(&self, messages: &[ConversationMessage], feedback_tokens: u64) -> u64 {
        self.overhead_tokens
            .saturating_add(estimate_messages_tokens(messages))
            .saturating_add(feedback_tokens)
    }

    /// Record a reply's provider-reported prompt count together with the estimate
    /// of the request that produced it. The anchor and that estimate move
    /// together so the projection is the reported count plus the signed change
    /// since the anchored request.
    ///
    /// A missing (absent) or zero count **drops** the anchor, so the next turn
    /// falls back to the estimate. Keeping a stale pre-compaction count here would
    /// keep firing compaction after the provider stops reporting it, so a reply
    /// with no usable count always starts over from the estimate (Issue #1275 r1
    /// B3).
    pub fn observe_reply(&mut self, prompt_tokens: Option<u64>, request_estimate: u64) {
        match prompt_tokens.filter(|tokens| *tokens > 0) {
            Some(tokens) => {
                self.anchor = Some(tokens);
                self.anchored_request_estimate = Some(request_estimate);
            }
            None => self.reset(),
        }
    }

    /// Forget the anchor; a stage-boundary session reset replaces the history.
    pub fn reset(&mut self) {
        self.anchor = None;
        self.anchored_request_estimate = None;
    }

    /// The token trigger is off exactly when the fixed overhead alone reaches the
    /// budget; there the run behaves as `develop` did.
    pub fn token_trigger_enabled(&self) -> bool {
        self.overhead_tokens < self.context_budget as u64
    }

    /// The Stage 2 target: `max(75% of the budget, midpoint above the overhead)`.
    pub fn low_watermark(&self) -> u64 {
        let budget = self.context_budget as u64;
        let percent = budget.saturating_mul(LOW_WATERMARK_PERCENT) / 100;
        let midpoint = self
            .overhead_tokens
            .saturating_add(budget.saturating_sub(self.overhead_tokens) / 2);
        percent.max(midpoint)
    }

    /// The projection of the next turn given the next request's estimate.
    pub fn projection(&self, next_estimate: u64) -> u64 {
        match (self.anchor, self.anchored_request_estimate) {
            (Some(anchor), Some(last)) => {
                if next_estimate >= last {
                    anchor.saturating_add(next_estimate - last)
                } else {
                    anchor.saturating_sub(last - next_estimate)
                }
            }
            (Some(anchor), None) => anchor.max(next_estimate),
            _ => next_estimate,
        }
    }
}

/// What one token-driven pass did, for the `compaction_applied` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionApplied {
    pub trigger_basis: &'static str,
    pub projected_prompt_tokens: u64,
    pub projected_after_tokens: u64,
    pub context_budget: u64,
    pub low_watermark_tokens: u64,
    pub compacted_blocks: usize,
    pub removed_groups: usize,
    pub over_budget: bool,
}

/// The request facts compaction needs, gathered in the loop so the tracker call
/// stays a few lines (Issue #1275 guardrail: `loop_run.rs` wiring only).
pub struct CompactionRequest<'a> {
    pub config: &'a Config,
    pub specs: &'a [ToolSpec],
    pub root: &'a Path,
    pub guidance: PromptGuidance<'a>,
    pub mode: ToolPromptMode,
    pub tools_tokens: u64,
    pub feedback: Option<&'a str>,
}

/// Compacts the session against the tracker's projection and records the events
/// this Issue owns. The `compaction_over_budget` event keeps today's meaning and
/// payload; `compaction_applied` is only written when the token trigger is on.
pub fn compact_session(
    messages: &mut Vec<ConversationMessage>,
    request: &CompactionRequest<'_>,
    tracker: &mut CompactionBudgetTracker,
) -> CompactionOutcome {
    let system_tokens =
        estimate_system_tokens(request.specs, request.root, request.guidance, request.mode);
    tracker.set_overhead_tokens(system_tokens.saturating_add(request.tools_tokens));
    let feedback_tokens = estimate_tokens(request.feedback.unwrap_or(""));
    let replay = request
        .config
        .field_sources
        .compatible_reasoning_replay
        .enabled;
    let (outcome, applied) = compact_for_request(messages, replay, feedback_tokens, tracker);
    if outcome.over_budget {
        crate::eval_events::emit(
            request.config.eval_events_path.as_deref(),
            json!({
                "event": OVER_BUDGET_EVENT,
                "remaining_chars": outcome.remaining_chars,
                "budget_chars": outcome.budget_chars,
                "context_budget": request.config.context_budget,
            }),
        );
    }
    if let Some(applied) = applied {
        crate::eval_events::emit(
            request.config.eval_events_path.as_deref(),
            json!({
                "event": COMPACTION_APPLIED_EVENT,
                "trigger_basis": applied.trigger_basis,
                "projected_prompt_tokens": applied.projected_prompt_tokens,
                "projected_after_tokens": applied.projected_after_tokens,
                "context_budget": applied.context_budget,
                "low_watermark_tokens": applied.low_watermark_tokens,
                "compacted_blocks": applied.compacted_blocks as u64,
                "removed_groups": applied.removed_groups as u64,
                "over_budget": applied.over_budget,
            }),
        );
    }
    outcome
}

/// The tracker-driven entry point. When the fixed overhead reaches the budget it
/// is exactly [`super::compact_if_needed_for`]. Otherwise it triggers on the
/// provider-anchored projection or on today's character rule (never later than
/// `develop`), runs Stage 1, and then — only if still over — removes whole groups
/// toward the low watermark while sparing protected evidence and the latest run.
pub fn compact_for_request(
    messages: &mut Vec<ConversationMessage>,
    replay_reasoning: bool,
    feedback_tokens: u64,
    tracker: &mut CompactionBudgetTracker,
) -> (CompactionOutcome, Option<CompactionApplied>) {
    let budget = tracker.context_budget();
    let approx_chars = budget.saturating_mul(4);
    if !tracker.token_trigger_enabled() {
        return (
            super::compact_if_needed_for(messages, budget, replay_reasoning),
            None,
        );
    }
    let budget_tokens = budget as u64;
    let overhead = tracker.overhead_tokens();
    let next_estimate = |messages: &[ConversationMessage]| {
        overhead
            .saturating_add(estimate_messages_tokens(messages))
            .saturating_add(feedback_tokens)
    };
    let projection_before = tracker.projection(next_estimate(messages));
    let mut total: usize = messages.iter().map(message_chars).sum();
    let char_over = total > approx_chars;
    let token_over_before = projection_before >= budget_tokens;
    if !char_over && !token_over_before {
        return (
            CompactionOutcome {
                remaining_chars: total,
                budget_chars: approx_chars,
                over_budget: false,
                compacted_blocks: 0,
            },
            None,
        );
    }
    let trigger_basis = if token_over_before {
        if tracker.anchor().is_some() {
            "actual_usage"
        } else {
            "fallback_estimate"
        }
    } else {
        "character_budget"
    };

    // Stage 1: drop stale reasoning whole, once, before any history is removed.
    let mut compacted_blocks = 0;
    if replay_reasoning {
        compacted_blocks = clear_stale_reasoning(messages);
        total = messages.iter().map(message_chars).sum();
    }
    // Stage 1 stops the pass when clearance alone brought both measures under
    // budget. Only a projection still at or above the high watermark, or a
    // character total still over, goes on to remove history.
    let projection_after_stage_one = tracker.projection(next_estimate(messages));
    let token_target =
        (projection_after_stage_one >= budget_tokens).then(|| tracker.low_watermark());

    // Stage 2: remove whole groups toward the target. A token target aims at the
    // low watermark and, once the character total fits, never removes the latest
    // call-and-output run; a character-driven pass behaves exactly as `develop`.
    let mut removed_groups = 0usize;
    let mut next = next_estimate(messages);
    let mut projection = projection_after_stage_one;
    loop {
        let need_chars = total > approx_chars;
        let need_tokens = token_target.is_some_and(|target| projection > target);
        if !need_chars && !need_tokens {
            break;
        }
        // Purely token-driven removal (characters already fit) never removes the
        // latest call-and-output run. Protected evidence is removed only if doing so
        // can bring the projection below the budget; otherwise it is left in place
        // and the overage is reported (Issue #1275 r1 B1).
        let pure_token = !need_chars;
        let Some(group) = select_group(messages, pure_token, budget_tokens, next, tracker) else {
            break;
        };
        let removed_tokens = group_tokens(messages, &group);
        let removed_chars: usize = messages[group.clone()].iter().map(message_chars).sum();
        for index in group.rev() {
            messages.remove(index);
        }
        removed_groups += 1;
        total = total.saturating_sub(removed_chars);
        next = next.saturating_sub(removed_tokens);
        projection = tracker.projection(next);
    }

    let over_budget = total > approx_chars;
    if over_budget {
        // Same warning `develop` prints, so the character overage is never sent
        // silently on the token path either.
        eprintln!(
            "warning: conversation history is over its compaction budget: {total} characters > \
             {approx_chars} (context budget {budget} tokens); no removable group is left, \
             so the request is sent as it is"
        );
    }
    let projected_after = tracker.projection(next_estimate(messages));
    let low_watermark = tracker.low_watermark();
    let emit = removed_groups > 0 || compacted_blocks > 0 || projected_after >= budget_tokens;
    let applied = emit.then_some(CompactionApplied {
        trigger_basis,
        projected_prompt_tokens: projection_before,
        projected_after_tokens: projected_after,
        context_budget: budget_tokens,
        low_watermark_tokens: low_watermark,
        compacted_blocks,
        removed_groups,
        over_budget: projected_after >= budget_tokens,
    });
    (
        CompactionOutcome {
            remaining_chars: total,
            budget_chars: approx_chars,
            over_budget,
            compacted_blocks,
        },
        applied,
    )
}

fn group_tokens(messages: &[ConversationMessage], group: &Range<usize>) -> u64 {
    messages[group.clone()].iter().fold(0u64, |total, message| {
        total.saturating_add(estimate_message_tokens(message))
    })
}

/// The group the pass removes next (Issue #1275, r1 B1).
///
/// Neither path removes the first message (the head system prompt, `group.start >=
/// 1`) or a group holding the latest user message (pinned). The character-driven
/// path is the same pick as `develop`: it removes unprotected history first and,
/// when nothing unprotected is left, removes protected history too so the
/// character budget is served.
///
/// The token-only path (characters already fit) also never removes the latest
/// call-and-output run. It removes protected evidence only when that is the only
/// way to serve the token budget: if the groups the *later passes can actually
/// remove* — respecting the four-message floor and the whole-call-run rule — would
/// bring the projection below `budget_tokens`, it removes one of them; otherwise
/// it removes no protected group and the caller reports `over_budget`.
fn select_group(
    messages: &[ConversationMessage],
    pure_token: bool,
    budget_tokens: u64,
    next: u64,
    tracker: &CompactionBudgetTracker,
) -> Option<Range<usize>> {
    let protected = protected_indices(messages);
    let pinned = pinned_indices(messages);
    let groups = message_groups(messages);
    let latest_run_start = if pure_token {
        groups
            .iter()
            .rev()
            .find(|group| is_call_run(messages, group))
            .map(|group| group.start)
    } else {
        None
    };
    let allowed = |group: &Range<usize>| !(pure_token && Some(group.start) == latest_run_start);

    if messages.len() > 4 {
        // Unprotected history first, exactly as `develop`.
        if let Some(group) = groups
            .iter()
            .find(|group| group.start >= 1 && !group_holds(group, &protected) && allowed(group))
        {
            return Some(group.clone());
        }
        // Only protected history is left.
        if !pure_token {
            return groups
                .iter()
                .find(|group| group.start >= 1 && !group_holds(group, &pinned) && allowed(group))
                .cloned();
        }
        // Token-only removal of protected evidence is allowed only while the
        // projection is still at or above the budget and removing *what the later
        // passes can actually remove* — the `messages.len() > 4` floor and the
        // whole-call-run rule included — can bring it below the budget. If even the
        // full reachable removal cannot, no protected group is removed and the
        // caller reports `over_budget` (Issue #1275 r2).
        if tracker.projection(next) < budget_tokens {
            return None;
        }
        let first: Range<usize> = groups
            .iter()
            .find(|group| group.start >= 1 && !group_holds(group, &pinned) && allowed(group))
            .cloned()?;
        let reachable = reachable_removal_tokens(messages);
        if tracker.projection(next.saturating_sub(reachable)) < budget_tokens {
            return Some(first);
        }
        None
    } else {
        groups
            .iter()
            .find(|group| {
                group.start >= 1
                    && !group_holds(group, &pinned)
                    && is_call_run(messages, group)
                    && allowed(group)
            })
            .cloned()
    }
}

/// The next group a pure-token Stage 2 pass would remove, without the projection
/// guard. It is the same pick as [`select_group`]'s token branch: unprotected
/// history first, then protected evidence, never the head message or the latest
/// user message, never the latest call-and-output run, and — at the four-message
/// floor — only a whole call run. `None` when nothing else can be removed.
fn next_pure_token_group(messages: &[ConversationMessage]) -> Option<Range<usize>> {
    let protected = protected_indices(messages);
    let pinned = pinned_indices(messages);
    let groups = message_groups(messages);
    let latest_run_start = groups
        .iter()
        .rev()
        .find(|group| is_call_run(messages, group))
        .map(|group| group.start);
    let allowed = |group: &Range<usize>| Some(group.start) != latest_run_start;
    if messages.len() > 4 {
        groups
            .iter()
            .find(|group| group.start >= 1 && !group_holds(group, &protected) && allowed(group))
            .or_else(|| {
                groups.iter().find(|group| {
                    group.start >= 1 && !group_holds(group, &pinned) && allowed(group)
                })
            })
            .cloned()
    } else {
        groups
            .iter()
            .find(|group| {
                group.start >= 1
                    && !group_holds(group, &pinned)
                    && is_call_run(messages, group)
                    && allowed(group)
            })
            .cloned()
    }
}

/// The tokens later pure-token passes can actually remove, replaying the same
/// selection as [`next_pure_token_group`] on a copy until nothing is left. The
/// lookahead for protected evidence must count only this reachable set: summing
/// every removable group would promise a removal the four-message floor and the
/// whole-call-run rule then refuse, removing one protected group while still
/// ending over budget (Issue #1275 r2).
fn reachable_removal_tokens(messages: &[ConversationMessage]) -> u64 {
    let mut simulated = messages.to_vec();
    let mut total = 0u64;
    while let Some(group) = next_pure_token_group(&simulated) {
        total = total.saturating_add(group_tokens(&simulated, &group));
        for index in group.rev() {
            simulated.remove(index);
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::reasoning_replay::{RawBlock, ReasoningCarry, ReasoningShape};
    use crate::state::ToolCall;

    fn text_reasoning(chars: usize) -> ReasoningCarry {
        let block = format!(
            r#"{{"type":"reasoning.text","text":"{}"}}"#,
            "t".repeat(chars)
        );
        ReasoningCarry {
            shape: Some(ReasoningShape::Details(vec![
                RawBlock::from_json_text(&block).unwrap(),
            ])),
        }
    }

    fn not_plain(block: &str) -> ReasoningCarry {
        ReasoningCarry {
            shape: Some(ReasoningShape::Details(vec![
                RawBlock::from_json_text(block).unwrap(),
            ])),
        }
    }

    /// A `Write` call pair whose output is `output_chars` of text.
    fn call_pair(
        id: &str,
        reasoning: ReasoningCarry,
        output_chars: usize,
    ) -> [ConversationMessage; 2] {
        [
            ConversationMessage::assistant_with_reasoning(
                "",
                vec![ToolCall {
                    id: id.to_string(),
                    name: "Write".to_string(),
                    arguments: serde_json::json!({"path": format!("{id}.txt"), "content": "ok"}),
                }],
                reasoning,
            ),
            ConversationMessage::tool_result("Write", Some(id), "o".repeat(output_chars)),
        ]
    }

    fn history(pairs: &[(&str, usize)], output_chars: usize) -> Vec<ConversationMessage> {
        let mut messages = vec![ConversationMessage::system("system")];
        for (id, chars) in pairs {
            messages.extend(call_pair(id, text_reasoning(*chars), output_chars));
        }
        messages.push(ConversationMessage::user("latest user"));
        messages
    }

    /// A one-call pair for tool `name` (e.g. `Read`, which compaction protects as
    /// evidence) whose output is `output_chars` of text.
    fn tool_pair(id: &str, name: &str, output_chars: usize) -> [ConversationMessage; 2] {
        [
            ConversationMessage::assistant(
                "",
                vec![ToolCall {
                    id: id.to_string(),
                    name: name.to_string(),
                    arguments: serde_json::json!({"path": format!("{id}.txt")}),
                }],
            ),
            ConversationMessage::tool_result(name, Some(id), "o".repeat(output_chars)),
        ]
    }

    fn with_anchor(
        messages: &[ConversationMessage],
        budget: usize,
        overhead: u64,
        reported: u64,
    ) -> CompactionBudgetTracker {
        let mut tracker = CompactionBudgetTracker::new(budget);
        tracker.set_overhead_tokens(overhead);
        tracker.observe_reply(Some(reported), tracker.request_estimate(messages, 0));
        tracker
    }

    /// Stage 1 alone brings the projection under budget, so no group is removed:
    /// the tool-call history stays and only the stale reasoning counts drop.
    #[test]
    fn stage_one_alone_stops_before_removing_tool_calls() {
        // Four old runs each carry a big reasoning block; the protected tail keeps
        // the newest two. Clearing the two oldest is enough to get under budget.
        let mut messages = history(&[("a", 2_000), ("b", 2_000), ("c", 2_000), ("d", 2_000)], 8);
        let budget = 1_500usize;
        let mut tracker = CompactionBudgetTracker::new(budget);
        tracker.set_overhead_tokens(0);
        tracker.observe_reply(Some(budget as u64), tracker.request_estimate(&messages, 0));
        let (outcome, applied) = compact_for_request(&mut messages, true, 0, &mut tracker);
        let applied = applied.expect("an over-budget projection applies compaction");
        assert!(applied.compacted_blocks >= 1, "Stage 1 cleared reasoning");
        assert_eq!(applied.removed_groups, 0, "no tool-call run was removed");
        for id in ["a", "b", "c", "d"] {
            assert!(
                messages
                    .iter()
                    .any(|message| message.tool_calls.iter().any(|call| call.id == id)),
                "{id} call stays"
            );
            assert!(
                messages
                    .iter()
                    .any(|message| message.tool_call_id.as_deref() == Some(id)),
                "{id} output stays"
            );
        }
        assert!(!outcome.over_budget, "the characters fit");
    }

    /// When Stage 1 cannot free enough, Stage 2 removes whole groups and keeps
    /// each call with its output.
    #[test]
    fn stage_two_removes_whole_groups_when_reasoning_is_not_enough() {
        let mut messages = history(
            &[("a", 3_000), ("b", 3_000), ("c", 3_000), ("d", 3_000)],
            3_000,
        );
        let budget = 2_000usize;
        let mut tracker = CompactionBudgetTracker::new(budget);
        tracker.set_overhead_tokens(0);
        tracker.observe_reply(Some(budget as u64), tracker.request_estimate(&messages, 0));
        let (_outcome, applied) = compact_for_request(&mut messages, true, 0, &mut tracker);
        let applied = applied.expect("compaction applies");
        assert!(applied.compacted_blocks >= 1, "Stage 1 ran first");
        assert!(
            applied.removed_groups >= 1,
            "Stage 2 removed history: {applied:?}"
        );
        let calls = messages
            .iter()
            .filter(|message| !message.tool_calls.is_empty())
            .count();
        let outputs = messages
            .iter()
            .filter(|message| message.role == "tool")
            .count();
        assert_eq!(calls, outputs, "every remaining call keeps its output");
    }

    /// An encrypted block disables Stage 1 as a whole, so only group removal runs
    /// and no reasoning is cleared.
    #[test]
    fn encrypted_reasoning_disables_stage_one_but_not_stage_two() {
        let mut messages = vec![ConversationMessage::system("system")];
        messages.extend(call_pair(
            "a",
            not_plain(r#"{"type":"reasoning.encrypted","data":"x"}"#),
            3_000,
        ));
        for id in ["b", "c", "d"] {
            messages.extend(call_pair(id, text_reasoning(3_000), 3_000));
        }
        messages.push(ConversationMessage::user("latest user"));
        let budget = 2_000usize;
        let mut tracker = CompactionBudgetTracker::new(budget);
        tracker.set_overhead_tokens(0);
        tracker.observe_reply(Some(budget as u64), tracker.request_estimate(&messages, 0));
        let (_outcome, applied) = compact_for_request(&mut messages, true, 0, &mut tracker);
        let applied = applied.expect("compaction applies");
        assert_eq!(
            applied.compacted_blocks, 0,
            "the encrypted block stops the sweep"
        );
        assert!(applied.removed_groups >= 1, "only group removal ran");
        assert!(
            messages
                .iter()
                .all(|message| message.reasoning.compacted_blocks() == 0),
            "no carry was marked compacted"
        );
    }

    /// A budget at or below the fixed overhead turns the token trigger off and
    /// reproduces `compact_if_needed_for` byte for byte, over history that actually
    /// compacts: the remaining characters, the cleared-block count, and the message
    /// list all match the character path on the same input.
    #[test]
    fn overhead_at_or_above_budget_is_the_character_path() {
        // The visible text crosses `budget * 4`, so the character rule removes
        // groups; the token tracker is off because the overhead reaches the budget.
        let mut messages = history(&[("a", 2_000), ("b", 2_000), ("c", 2_000)], 2_000);
        let budget = 1_000usize;
        let mut tracker = CompactionBudgetTracker::new(budget);
        tracker.set_overhead_tokens(budget as u64);
        assert!(!tracker.token_trigger_enabled());
        tracker.observe_reply(Some(50_000), tracker.request_estimate(&messages, 0));
        let mut expected_messages = messages.clone();
        let expected = super::super::compact_if_needed_for(&mut expected_messages, budget, true);
        let (outcome, applied) = compact_for_request(&mut messages, true, 0, &mut tracker);
        assert!(applied.is_none(), "the token path is off");
        assert_eq!(outcome.remaining_chars, expected.remaining_chars);
        assert_eq!(outcome.compacted_blocks, expected.compacted_blocks);
        assert_eq!(outcome.over_budget, expected.over_budget);
        assert_eq!(messages, expected_messages, "the message list is unchanged");
    }

    /// r2 reproduction A: budget 1000, overhead 200, report 1350, replay off, the
    /// history is a system message, three standalone `Read` tool messages of 800
    /// chars each, and the latest user message. Even removing every standalone
    /// `Read` the four-message floor allows (one, since standalone tool messages are
    /// not whole call runs) leaves the projection at or above the budget, so no
    /// protected group is removed and `over_budget` is reported. Before the r2 fix
    /// the lookahead summed all three and removed one while still over budget.
    #[test]
    fn repro_a_keeps_protected_evidence_when_removal_cannot_get_under_budget() {
        let mut messages = vec![ConversationMessage::system("system")];
        for id in ["r1", "r2", "r3"] {
            messages.push(ConversationMessage::tool_result(
                "Read",
                Some(id),
                "o".repeat(800),
            ));
        }
        messages.push(ConversationMessage::user("latest user"));
        let budget = 1_000usize;
        let mut tracker = with_anchor(&messages, budget, 200, 1_350);
        let (_outcome, applied) = compact_for_request(&mut messages, false, 0, &mut tracker);
        let applied = applied.expect("an over-budget projection applies compaction");
        assert_eq!(
            applied.removed_groups, 0,
            "no protected Read is removed when removal cannot get under budget: {applied:?}"
        );
        assert!(applied.over_budget, "the overage is reported: {applied:?}");
        for id in ["r1", "r2", "r3"] {
            assert!(
                messages
                    .iter()
                    .any(|message| message.tool_call_id.as_deref() == Some(id)),
                "{id} stays"
            );
        }
    }

    /// r2 reproduction A, can get under: same shape but the report is 1050, so
    /// removing the single reachable `Read` group lands below the budget.
    #[test]
    fn repro_a_removes_protected_evidence_when_removal_can_get_under_budget() {
        let mut messages = vec![ConversationMessage::system("system")];
        for id in ["r1", "r2", "r3"] {
            messages.push(ConversationMessage::tool_result(
                "Read",
                Some(id),
                "o".repeat(800),
            ));
        }
        messages.push(ConversationMessage::user("latest user"));
        let budget = 1_000usize;
        let mut tracker = with_anchor(&messages, budget, 200, 1_050);
        let (_outcome, applied) = compact_for_request(&mut messages, false, 0, &mut tracker);
        let applied = applied.expect("compaction applies");
        assert_eq!(
            applied.removed_groups, 1,
            "exactly the reachable group is removed: {applied:?}"
        );
        assert!(!applied.over_budget, "the projection is now under budget");
    }

    /// r2 reproduction B: budget 1000, overhead 200, report 1250, replay off, the
    /// history is a user message, a `Read` pair of 800 chars, a standalone `Read`
    /// tool message of 800 chars, and the latest `Write` pair of 8 chars. Only the
    /// `Read` pair is reachable (the standalone message is not a whole call run and
    /// the `Write` pair is the latest run); removing it still leaves the projection
    /// at or above budget, so nothing is removed and `over_budget` is reported.
    #[test]
    fn repro_b_keeps_protected_evidence_when_removal_cannot_get_under_budget() {
        let mut messages = vec![ConversationMessage::user("ctx")];
        messages.extend(tool_pair("readpair", "Read", 800));
        messages.push(ConversationMessage::tool_result(
            "Read",
            Some("single"),
            "o".repeat(800),
        ));
        messages.extend(tool_pair("write", "Write", 8));
        let budget = 1_000usize;
        let mut tracker = with_anchor(&messages, budget, 200, 1_250);
        let (_outcome, applied) = compact_for_request(&mut messages, false, 0, &mut tracker);
        let applied = applied.expect("an over-budget projection applies compaction");
        assert_eq!(
            applied.removed_groups, 0,
            "the reachable removal cannot get under budget, so none is removed: {applied:?}"
        );
        assert!(applied.over_budget, "the overage is reported: {applied:?}");
        assert!(
            messages
                .iter()
                .any(|message| message.tool_calls.iter().any(|call| call.id == "readpair")),
            "the Read pair is kept"
        );
        assert!(
            messages
                .iter()
                .any(|message| message.tool_call_id.as_deref() == Some("single")),
            "the standalone Read is kept"
        );
    }

    /// r2 reproduction B, can get under: the report is 1100, so removing the
    /// reachable `Read` pair lands below the budget.
    #[test]
    fn repro_b_removes_protected_evidence_when_removal_can_get_under_budget() {
        let mut messages = vec![ConversationMessage::user("ctx")];
        messages.extend(tool_pair("readpair", "Read", 800));
        messages.push(ConversationMessage::tool_result(
            "Read",
            Some("single"),
            "o".repeat(800),
        ));
        messages.extend(tool_pair("write", "Write", 8));
        let budget = 1_000usize;
        let mut tracker = with_anchor(&messages, budget, 200, 1_100);
        let (_outcome, applied) = compact_for_request(&mut messages, false, 0, &mut tracker);
        let applied = applied.expect("compaction applies");
        assert_eq!(
            applied.removed_groups, 1,
            "exactly the reachable group is removed: {applied:?}"
        );
        assert!(!applied.over_budget, "the projection is now under budget");
    }

    /// B1: a token overage whose removable protected evidence *cannot* bring the
    /// projection under budget removes nothing and reports `over_budget`. The
    /// characters fit, so this is the pure token path, and every group is protected
    /// `Read` evidence (no unprotected group to remove first).
    #[test]
    fn token_overage_keeps_protected_evidence_when_it_cannot_get_under_budget() {
        // budget 1000, overhead 200, reported 1500. Two small `Read` pairs are the
        // only removable groups; removing both still leaves the projection above 1000.
        let mut messages = vec![ConversationMessage::system("system")];
        messages.extend(tool_pair("read-1", "Read", 400));
        messages.extend(tool_pair("read-2", "Read", 400));
        messages.push(ConversationMessage::user("latest user"));
        let budget = 1_000usize;
        let mut tracker = with_anchor(&messages, budget, 200, 1_500);
        let (outcome, applied) = compact_for_request(&mut messages, false, 0, &mut tracker);
        let applied = applied.expect("an over-budget projection applies compaction");
        assert_eq!(
            applied.removed_groups, 0,
            "protected evidence that cannot get under budget is kept: {applied:?}"
        );
        assert!(applied.over_budget, "the token overage is reported");
        assert!(
            !outcome.over_budget,
            "the characters fit; only the tokens are over"
        );
        // Both `Read` groups survive.
        for id in ["read-1", "read-2"] {
            assert!(
                messages
                    .iter()
                    .any(|message| message.tool_calls.iter().any(|call| call.id == id)),
                "{id} stays"
            );
        }
    }

    /// B1: a token overage whose removable protected evidence *can* bring the
    /// projection under budget removes it, whole, sparing the latest run.
    #[test]
    fn token_overage_removes_protected_evidence_when_it_can_get_under_budget() {
        // budget 1000, overhead 200, reported 1300. Two larger `Read` pairs carry
        // enough to bring the projection under 1000, so they are removed. The
        // characters still fit (the raw bytes stay below budget * 4).
        let mut messages = vec![ConversationMessage::system("system")];
        messages.extend(tool_pair("read-1", "Read", 1_600));
        messages.extend(tool_pair("read-2", "Read", 1_600));
        messages.push(ConversationMessage::user("latest user"));
        let budget = 1_000usize;
        let mut tracker = with_anchor(&messages, budget, 200, 1_300);
        let (outcome, applied) = compact_for_request(&mut messages, false, 0, &mut tracker);
        let applied = applied.expect("compaction applies");
        assert!(
            applied.removed_groups >= 1,
            "protected evidence that can get under budget is removed: {applied:?}"
        );
        assert!(!applied.over_budget, "the projection is now under budget");
        assert!(!outcome.over_budget, "the characters fit throughout");
        // Every remaining call keeps its output.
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

    /// B1: once the projection is under budget, protected evidence is spared even
    /// though the low watermark has not been reached; the pass stops there. The
    /// inputs keep the visible characters at or below `budget * 4` (raw 3617 <=
    /// 4000), so both the first pass and the pass that would follow are on the token
    /// path, not the character path.
    #[test]
    fn protected_evidence_is_spared_once_under_budget() {
        let mut messages = vec![ConversationMessage::system("system")];
        messages.extend(tool_pair("read-1", "Read", 1_200));
        messages.extend(tool_pair("read-2", "Read", 1_200));
        messages.extend(tool_pair("read-3", "Read", 1_200));
        messages.push(ConversationMessage::user("latest user"));
        let budget = 1_000usize;
        assert!(
            messages.iter().map(message_chars).sum::<usize>() <= budget * 4,
            "the characters stay within budget * 4, so this is the token path"
        );
        // The report makes removing one protected group enough to get under budget
        // (but above the watermark); the latest run is `read-3`.
        let mut tracker = with_anchor(&messages, budget, 200, 1_200);
        let (_outcome, applied) = compact_for_request(&mut messages, false, 0, &mut tracker);
        let applied = applied.expect("compaction applies");
        // One removal brings the projection under budget (not merely under the
        // watermark). The pass must stop there and spare `read-2` even though the
        // low watermark is still unreached; without the guard it would remove it too.
        assert!(!applied.over_budget, "under budget after the pass");
        assert!(
            applied.projected_after_tokens < budget as u64,
            "the projection is under the budget, not merely the watermark: {applied:?}"
        );
        assert_eq!(
            applied.removed_groups, 1,
            "exactly one group is removed, not two toward the watermark: {applied:?}"
        );
        assert!(
            messages
                .iter()
                .any(|message| message.tool_calls.iter().any(|call| call.id == "read-2")),
            "the remaining protected group is spared once under budget"
        );
    }

    /// B1: the token path never removes the latest call-and-output run, the head
    /// system message, or the latest user message.
    #[test]
    fn token_removal_spares_head_latest_user_and_latest_run() {
        let mut messages = vec![ConversationMessage::system("system")];
        for id in ["a", "b", "c", "d"] {
            messages.extend(tool_pair(id, "Write", 2_000));
        }
        messages.push(ConversationMessage::user("latest user"));
        let budget = 1_000usize;
        let mut tracker = with_anchor(&messages, budget, 0, 6_000);
        let _ = compact_for_request(&mut messages, false, 0, &mut tracker);
        assert_eq!(messages.first().unwrap().role, "system", "head stays");
        assert!(
            messages
                .iter()
                .any(|message| message.role == "user" && message.content == "latest user"),
            "latest user stays"
        );
        // The latest run (id `d`) and its output survive.
        assert!(
            messages
                .iter()
                .any(|message| message.tool_calls.iter().any(|call| call.id == "d")),
            "latest run stays"
        );
        assert!(
            messages
                .iter()
                .any(|message| message.tool_call_id.as_deref() == Some("d")),
            "latest output stays"
        );
    }

    /// B2: Stage 1 frees a little each turn, so the next turn crosses again — the
    /// run fires on each over-budget turn and the per-turn stages are counted.
    ///
    /// The issue's known limitation: stopping after Stage 1 as soon as the
    /// projection is under budget can compact on several consecutive turns when
    /// little was freed. This test pins that shape: one pass per turn, Stage 1
    /// clearing one stale block each turn, and Stage 2 never running because the
    /// clearance alone is enough.
    #[test]
    fn consecutive_over_budget_turns_fire_per_turn_with_counted_stages() {
        let budget = 3_000usize;
        let mut tracker = CompactionBudgetTracker::new(budget);
        tracker.set_overhead_tokens(0);
        // Seed three reasoning-carrying call runs, so each later turn has one extra
        // stale block beyond the two-message protected tail to clear.
        let mut messages = vec![ConversationMessage::system("system")];
        for seed in 0..3 {
            messages.extend(call_pair(
                &format!("seed-{seed}"),
                text_reasoning(4_000),
                100,
            ));
        }
        messages.push(ConversationMessage::user("start"));
        let mut fires = 0usize;
        let mut cleared_total = 0usize;
        let mut stage_one_turns = 0usize;
        let mut stage_two_turns = 0usize;
        for turn in 0..3 {
            let id = format!("call-{turn}");
            messages.extend(call_pair(&id, text_reasoning(4_000), 100));
            messages.push(ConversationMessage::user("next"));
            // The provider reports a count just above the budget each turn, so the
            // clearance of one stale block brings the projection back under budget.
            tracker.observe_reply(
                Some((budget + 200) as u64),
                tracker.request_estimate(&messages, 0),
            );
            let (_outcome, applied) = compact_for_request(&mut messages, true, 0, &mut tracker);
            if let Some(applied) = applied {
                fires += 1;
                cleared_total += applied.compacted_blocks;
                if applied.compacted_blocks > 0 {
                    stage_one_turns += 1;
                }
                if applied.removed_groups > 0 {
                    stage_two_turns += 1;
                }
            }
        }
        // Measured: the first turn clears two stale blocks, then one per turn; no
        // turn needs Stage 2. Each over-budget turn fires exactly one pass.
        assert_eq!(fires, 3, "each over-budget turn fires a pass");
        assert_eq!(
            stage_one_turns, 3,
            "Stage 1 clears at least one stale block on each over-budget turn"
        );
        assert_eq!(cleared_total, 4, "two blocks, then one, then one");
        assert_eq!(
            stage_two_turns, 0,
            "Stage 1 alone is enough each turn, so no history is removed"
        );
    }

    /// B3: after a large over-report, a reply with no count drops the anchor and
    /// the next turn falls back to the estimate instead of firing on the stale one.
    #[test]
    fn a_large_over_report_then_no_count_drops_the_anchor() {
        let messages = history(&[("a", 10)], 10);
        let mut tracker = CompactionBudgetTracker::new(1_000);
        tracker.set_overhead_tokens(10);
        tracker.observe_reply(Some(50_000), tracker.request_estimate(&messages, 0));
        assert_eq!(tracker.anchor(), Some(50_000));
        tracker.observe_reply(None, tracker.request_estimate(&messages, 0));
        assert_eq!(tracker.anchor(), None, "a missing count drops the anchor");
        let estimate = tracker.request_estimate(&messages, 0);
        assert_eq!(
            tracker.projection(estimate),
            estimate,
            "the projection falls back to the estimate"
        );
    }

    /// B3: an under-report followed by no count also drops the anchor.
    #[test]
    fn an_under_report_then_no_count_drops_the_anchor() {
        let messages = history(&[("a", 10)], 10);
        let mut tracker = CompactionBudgetTracker::new(1_000);
        tracker.set_overhead_tokens(10);
        tracker.observe_reply(Some(5), tracker.request_estimate(&messages, 0));
        assert_eq!(tracker.anchor(), Some(5));
        tracker.observe_reply(Some(0), tracker.request_estimate(&messages, 0));
        assert_eq!(tracker.anchor(), None, "a zero count drops the anchor");
    }

    /// The character rule still fires when the reported usage is low, and names
    /// `character_budget`.
    #[test]
    fn character_budget_still_fires_when_usage_under_reports() {
        let mut messages = history(&[("a", 2_000), ("b", 2_000), ("c", 2_000)], 2_000);
        let budget = 1_000usize;
        let mut tracker = CompactionBudgetTracker::new(budget);
        tracker.set_overhead_tokens(0);
        // A low reported count well below the budget; only the character total is over.
        tracker.observe_reply(Some(10), tracker.request_estimate(&messages, 0));
        let (_outcome, applied) = compact_for_request(&mut messages, true, 0, &mut tracker);
        let applied = applied.expect("the character rule still compacts");
        assert_eq!(applied.trigger_basis, "character_budget");
        assert!(applied.removed_groups > 0);
    }

    /// The fallback trigger fires (no anchor) and names `fallback_estimate`.
    #[test]
    fn fallback_estimate_fires_without_an_anchor() {
        let mut messages = history(&[("a", 2_000), ("b", 2_000)], 2_000);
        let budget = 1_000usize;
        let mut tracker = CompactionBudgetTracker::new(budget);
        tracker.set_overhead_tokens(0);
        assert!(tracker.anchor().is_none());
        let (_outcome, applied) = compact_for_request(&mut messages, true, 0, &mut tracker);
        let applied = applied.expect("the estimated overage compacts");
        assert_eq!(applied.trigger_basis, "fallback_estimate");
    }

    /// A pinned user message that alone exceeds the budget is never removed.
    #[test]
    fn a_pinned_user_message_over_budget_is_never_removed() {
        let mut messages = vec![ConversationMessage::system("system")];
        messages.push(ConversationMessage::user("x".repeat(20_000)));
        let budget = 1_000usize;
        let mut tracker = with_anchor(&messages, budget, 0, 6_000);
        let (outcome, applied) = compact_for_request(&mut messages, false, 0, &mut tracker);
        let applied = applied.expect("an over-budget projection applies compaction");
        assert_eq!(applied.removed_groups, 0, "nothing removable is left");
        assert!(applied.over_budget, "the pinned user alone is over budget");
        assert!(outcome.over_budget);
        assert!(messages.iter().any(|message| message.role == "user"));
    }

    /// Budgets of 0 and 1 do not underflow or loop: the token trigger is off (the
    /// overhead reaches the budget) and the character path is the same as before.
    #[test]
    fn budget_zero_and_one_behave_as_the_character_path() {
        for budget in [0usize, 1] {
            let mut messages = history(&[("a", 500), ("b", 500)], 200);
            let mut tracker = CompactionBudgetTracker::new(budget);
            tracker.set_overhead_tokens(1);
            assert!(!tracker.token_trigger_enabled(), "{budget}");
            let mut expected_messages = messages.clone();
            let expected =
                super::super::compact_if_needed_for(&mut expected_messages, budget, true);
            let (outcome, applied) = compact_for_request(&mut messages, true, 0, &mut tracker);
            assert!(applied.is_none(), "{budget}");
            assert_eq!(
                outcome.remaining_chars, expected.remaining_chars,
                "{budget}"
            );
            assert_eq!(messages, expected_messages, "{budget}");
        }
    }

    /// The low watermark is the larger of 75% of the budget and the midpoint above
    /// the overhead, with saturating arithmetic.
    #[test]
    fn low_watermark_is_the_larger_of_percent_and_midpoint() {
        let mut tracker = CompactionBudgetTracker::new(1_000);
        tracker.set_overhead_tokens(0);
        assert_eq!(tracker.low_watermark(), 750);
        tracker.set_overhead_tokens(600);
        // midpoint = 600 + (1000-600)/2 = 800
        assert_eq!(tracker.low_watermark(), 800);
        tracker.set_overhead_tokens(999);
        // midpoint = 999 + 0 = 999, above 750
        assert_eq!(tracker.low_watermark(), 999);
    }

    /// A very large reported usage does not overflow the projection.
    #[test]
    fn a_large_projection_saturates() {
        let mut tracker = CompactionBudgetTracker::new(1_000);
        tracker.set_overhead_tokens(0);
        tracker.observe_reply(Some(u64::MAX), 0);
        assert_eq!(tracker.projection(u64::MAX), u64::MAX);
    }

    /// A provider that reports nothing keeps the fallback estimate as the
    /// projection, so the run is measured, not unmeasured.
    #[test]
    fn a_missing_or_zero_count_falls_back_to_the_estimate() {
        let mut tracker = CompactionBudgetTracker::new(1_000);
        tracker.set_overhead_tokens(10);
        tracker.observe_reply(None, 500);
        assert!(tracker.anchor().is_none());
        let messages = history(&[("a", 10)], 10);
        let estimate = tracker.request_estimate(&messages, 0);
        assert_eq!(tracker.projection(estimate), estimate);
        tracker.observe_reply(Some(0), 500);
        assert!(tracker.anchor().is_none(), "zero is not an anchor");
    }
}
