use std::ops::Range;

use serde_json::json;

use crate::config::Config;
use crate::state::ConversationMessage;

mod budget_tracker;
pub use budget_tracker::{
    COMPACTION_APPLIED_EVENT, CompactionApplied, CompactionBudgetTracker, CompactionRequest,
    compact_for_request, compact_session, estimate_message_tokens, estimate_messages_tokens,
    estimate_tokens, estimate_tools_tokens,
};

/// What one compaction pass left behind, so the over-budget fallback is observable as well as
/// reported. Not `#[must_use]`: the loop ahead of the request calls compaction for its effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactionOutcome {
    /// The history's remaining character count after the pass.
    pub remaining_chars: usize,
    /// The character budget the pass aimed at (`context_budget * 4`).
    pub budget_chars: usize,
    /// `true` when nothing removable was left and the history is still over budget.
    pub over_budget: bool,
    /// How many stale reasoning blocks this pass dropped whole before it removed
    /// any tool-call history (Issue #1184). Zero for a pass that never compacted
    /// reasoning, so the send reports nothing and the event stays as it was.
    pub compacted_blocks: usize,
}

/// How many of the most recent reasoning-carrying assistant messages compaction
/// never clears (Issue #1184). The protected window covers the tool loop still in
/// progress, whose reasoning the model and some protocols still need, so a stale
/// carry older than it is dropped first and only then is history removed.
pub const REASONING_PROTECTED_TAIL: usize = 2;

/// Compacts `messages` toward `context_budget`. When nothing removable is left and the history
/// is still over budget, the overage is reported on stderr here, before the caller builds the
/// request, so it is never sent silently.
///
/// This entry point has no `Config`, so it never drops stale reasoning: it is
/// exactly the behavior before Issue #1184. The run path reaches the reasoning
/// pass through [`compact_and_record`] and [`compact_if_needed_for`], where the
/// resolved replay setting is known.
pub fn compact_if_needed(
    messages: &mut Vec<ConversationMessage>,
    context_budget: usize,
) -> CompactionOutcome {
    compact_if_needed_for(messages, context_budget, false)
}

/// [`compact_if_needed`] with the resolved reasoning-replay setting (Issue #1184).
/// The stale-reasoning pass runs only when `replay_reasoning` is on: a history
/// that carries reasoning was built by a replaying client, and when the current
/// send does not replay, dropping those carries would change what a replay-off
/// client sends. With it off, compaction is the group removal it was, so the
/// request body and events are byte for byte the pre-#1184 behavior.
pub fn compact_if_needed_for(
    messages: &mut Vec<ConversationMessage>,
    context_budget: usize,
    replay_reasoning: bool,
) -> CompactionOutcome {
    let approx_chars = context_budget.saturating_mul(4);
    let mut total: usize = messages.iter().map(message_chars).sum();
    // Issue #1184: the stale reasoning replayed on old turns is by far the largest
    // part of this total, and it is pure context, not execution history. When the
    // total is over budget, drop the reasoning carries older than the protected
    // tail whole before a single tool-call run is removed, so the older content
    // and its `tool_calls` / `tool` pairs survive compaction. This runs only when
    // this send replays reasoning and the budget is actually exceeded: an
    // under-budget turn, and a replay-off turn, are left byte for byte as they
    // were, so the prefix cache keeps hitting and a replay-off body never changes.
    let mut compacted_blocks = 0;
    if replay_reasoning && total > approx_chars {
        compacted_blocks = clear_stale_reasoning(messages);
        total = messages.iter().map(message_chars).sum();
    }
    while total > approx_chars {
        let protected = protected_indices(messages);
        let pinned = pinned_indices(messages);
        let groups = message_groups(messages);
        // Issue #1088: a reply's tool calls and the outputs that answer them are removed as one
        // run, so a part never outlives the whole and `check_correlation` never sees a call
        // without its output or an output that names no call. Issue #1097: this holds for a
        // single-call reply too, so a budget that falls inside the reply's text never keeps the
        // output while dropping the call. A run that holds protected evidence is spared while an
        // unprotected run can go; when only protected runs are left and the history is still over
        // budget, the oldest protected run is removed whole too, so the budget is served first.
        // The head system message and the latest user message never go.
        //
        // Issue #1096: the old count floor of four messages stopped here while a removable
        // protected run was still present. A whole call-and-output run that holds neither pinned
        // message is now removed at the floor too, so the budget is served before the floor; the
        // floor only spares a lone message that has no counterpart to leave with it. A run is a
        // paired call and output, so removing it never orphans the other half, and the latest
        // user message and head system message stay. When nothing removable is left the overage
        // is reported rather than sent silently.
        let group = if messages.len() > 4 {
            groups
                .iter()
                .find(|group| group.start >= 1 && !group_holds(group, &protected))
                .or_else(|| {
                    groups
                        .iter()
                        .find(|group| group.start >= 1 && !group_holds(group, &pinned))
                })
                .cloned()
        } else {
            groups
                .iter()
                .find(|group| {
                    group.start >= 1 && !group_holds(group, &pinned) && is_call_run(messages, group)
                })
                .cloned()
        };
        let Some(group) = group else {
            break;
        };
        let removed_chars: usize = messages[group.clone()].iter().map(message_chars).sum();
        for index in group.rev() {
            messages.remove(index);
        }
        total = total.saturating_sub(removed_chars);
    }
    let over_budget = total > approx_chars;
    if over_budget {
        eprintln!(
            "warning: conversation history is over its compaction budget: {total} characters > \
             {approx_chars} (context budget {context_budget} tokens); no removable group is left, \
             so the request is sent as it is"
        );
    }
    CompactionOutcome {
        remaining_chars: total,
        budget_chars: approx_chars,
        over_budget,
        compacted_blocks,
    }
}

/// Issue #1184: drop the stale reasoning of every assistant message older than the
/// protected tail, all at once, and return how many blocks that cleared. A carry
/// is either kept exactly as received or emptied whole into a count: its text is
/// never summarized, truncated, or rewritten. The whole pass is skipped when any
/// carried block is not a plain `reasoning.text` block, because a `reasoning.encrypted`
/// block, an unknown type, or a block with a `signature` or `data` member can bind
/// a protocol a later turn still enforces. It is also skipped when one removal would
/// not happen: clearing is done in one sweep, never one block at a time to a
/// threshold, so the prefix cache is not missed on every turn.
pub(crate) fn clear_stale_reasoning(messages: &mut [ConversationMessage]) -> usize {
    // The most recent reasoning-carrying assistant messages, kept whole. Walk from
    // the end and remember the protected ones' indices.
    let protected: std::collections::BTreeSet<usize> = messages
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, message)| !message.reasoning.is_empty())
        .take(REASONING_PROTECTED_TAIL)
        .map(|(index, _)| index)
        .collect();
    // A single block anywhere that is not a plain reasoning.text block disables
    // the pass for the whole history, protected tail or not: the provider may
    // require the consecutive sequence of those blocks to stay.
    if messages
        .iter()
        .any(|message| message.reasoning.clearable_blocks().is_none())
    {
        return 0;
    }
    let mut cleared = 0;
    for (index, message) in messages.iter_mut().enumerate() {
        if protected.contains(&index) {
            continue;
        }
        // A carry that already only counts blocks stays as it is, so a second
        // pass does not double-count or invent a smaller window.
        if message.reasoning.compacted_blocks() > 0 {
            continue;
        }
        cleared += message.reasoning.clear_whole();
    }
    cleared
}

/// The event recorded when a history cannot be compacted under budget (Issue #1096). It is a
/// fixed identifier so the secret scrub never renames it.
pub const OVER_BUDGET_EVENT: &str = "compaction_over_budget";

/// Issue #1096: compacts through [`compact_if_needed`], then, when the history is still over
/// budget, records that state as one structured event through the existing `eval_events::emit`
/// path *before* the caller builds the request. A GUI that keeps only the event file (and drops
/// stderr) then still sees the overage rather than sending it silently. The event carries only
/// numbers, never message text. The stderr warning stays.
pub fn compact_and_record(
    messages: &mut Vec<ConversationMessage>,
    config: &Config,
) -> CompactionOutcome {
    // Issue #1184: the reasoning pass is gated on the resolved replay setting, so
    // a replay-off send of a carrying history is compacted exactly as before.
    let outcome = compact_if_needed_for(
        messages,
        config.context_budget,
        config.field_sources.compatible_reasoning_replay.enabled,
    );
    if outcome.over_budget {
        crate::eval_events::emit(
            config.eval_events_path.as_deref(),
            json!({
                "event": OVER_BUDGET_EVENT,
                "remaining_chars": outcome.remaining_chars,
                "budget_chars": outcome.budget_chars,
                "context_budget": config.context_budget,
            }),
        );
    }
    outcome
}

/// The size a message costs the history: its visible text, plus, for an assistant message, the
/// replayed reasoning it carries (Issue #1103). Compaction counts those bytes because they leave
/// with the message and are sent on every later request.
pub(crate) fn message_chars(message: &ConversationMessage) -> usize {
    message
        .content
        .len()
        .saturating_add(message.reasoning.bytes())
}

/// Whether a group is a call-and-output run: an assistant message with calls plus at least one
/// output answered by it. A lone assistant call with no output, or a lone tool output with no
/// call, is not a run, so removing one never orphans the other.
pub(crate) fn is_call_run(messages: &[ConversationMessage], group: &Range<usize>) -> bool {
    group.end - group.start >= 2
        && (group.start..group.end).any(|index| !messages[index].tool_calls.is_empty())
}

/// The message runs that must be kept or removed together. An assistant message whose calls must
/// stay with their outputs forms one run with the contiguous tool outputs that answer it, whether
/// it has one call or several (Issue #1097). An output belongs to the run only when its
/// `tool_call_id` is one of that assistant's calls, so a later reply's output is never mistaken
/// for this one's. Every other message is its own run.
pub(crate) fn message_groups(messages: &[ConversationMessage]) -> Vec<Range<usize>> {
    let mut groups = Vec::new();
    let mut start = 0;
    while start < messages.len() {
        let mut end = start + 1;
        if !messages[start].tool_calls.is_empty() {
            let calls = &messages[start].tool_calls;
            while end < messages.len()
                && messages[end].role == "tool"
                && messages[end]
                    .tool_call_id
                    .as_deref()
                    .is_some_and(|id| calls.iter().any(|call| call.id == id))
            {
                end += 1;
            }
        }
        groups.push(start..end);
        start = end;
    }
    groups
}

pub(crate) fn group_holds(group: &Range<usize>, indices: &[usize]) -> bool {
    (group.start..group.end).any(|index| indices.contains(&index))
}

/// The messages a compaction never removes: the head system prompt and the latest user message.
pub(crate) fn pinned_indices(messages: &[ConversationMessage]) -> Vec<usize> {
    let mut indices = Vec::new();
    if messages
        .first()
        .is_some_and(|message| message.role == "system")
    {
        indices.push(0);
    }
    if let Some(index) = messages.iter().rposition(|message| message.role == "user") {
        indices.push(index);
    }
    indices
}

pub(crate) const PROTECTED_MESSAGE_CAP: usize = 6;

const STAGE_CONTEXT_TOOL: &str = "get_stage_context";

/// Host-generated rejection or failure feedback a tool result can start with.
/// A reply that begins with one of these is not a successful answer and must
/// not take a protected slot.
const HOST_REJECTION_PREFIXES: &[&str] = &[
    "Tool rejected:",
    "extension_tool_rejected:",
    "profile_tool_refused:",
    "protected_path_mutation_rejected:",
    "Tool call `",
    "read-only tools are suspended;",
];

fn is_successful_tool_reply(message: &ConversationMessage) -> bool {
    if message.role != "tool" || message.refusal.is_some() {
        return false;
    }
    let text = message.content.trim_start();
    !HOST_REJECTION_PREFIXES
        .iter()
        .any(|prefix| text.starts_with(prefix))
}

fn is_stage_context_reply(message: &ConversationMessage) -> bool {
    message.name.as_deref() == Some(STAGE_CONTEXT_TOOL) && is_successful_tool_reply(message)
}

fn is_commit_reply(content: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(content.trim())
        .ok()
        .and_then(|value| value.get("committed").and_then(serde_json::Value::as_bool))
        == Some(true)
}

fn is_submit_reply(message: &ConversationMessage) -> bool {
    message
        .name
        .as_deref()
        .is_some_and(|name| name.starts_with("submit_"))
        && is_successful_tool_reply(message)
        && is_commit_reply(&message.content)
}

pub(crate) fn protected_indices(messages: &[ConversationMessage]) -> Vec<usize> {
    let mut indices = Vec::new();
    if messages
        .first()
        .is_some_and(|message| message.role == "system")
    {
        indices.push(0);
    }
    if let Some(index) = messages.iter().rposition(|message| message.role == "user") {
        indices.push(index);
    }
    // Issue #1403: the newest stage context reply and the newest submit_*
    // commit reply share the existing cap, so they are placed before the
    // evidence window takes its remaining slots.
    if let Some(index) = messages.iter().rposition(is_stage_context_reply)
        && !indices.contains(&index)
    {
        indices.push(index);
    }
    if let Some(index) = messages.iter().rposition(is_submit_reply)
        && !indices.contains(&index)
    {
        indices.push(index);
    }
    for (index, message) in messages.iter().enumerate().rev() {
        if indices.len() >= PROTECTED_MESSAGE_CAP {
            break;
        }
        if !indices.contains(&index) && is_evidence_message(message) {
            indices.push(index);
        }
    }
    indices.sort_unstable();
    indices.dedup();
    indices
}

fn is_evidence_message(message: &ConversationMessage) -> bool {
    if message.role != "tool" {
        return false;
    }
    match message.name.as_deref() {
        Some("Read") => true,
        Some("Edit") => {
            let lower = message.content.to_ascii_lowercase();
            lower.contains("error")
                || lower.contains("edit_")
                || lower.contains("recoverable")
                || lower.contains("anchor")
        }
        Some("Bash") => {
            let lower = message.content.to_ascii_lowercase();
            lower.contains("outcome: commandfailed")
                || lower.contains("outcome: timeout")
                || lower.contains("outcome: cancelled")
                || lower.contains("command failed")
                || lower.contains("error")
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ToolCall;
    use serde_json::json;

    #[test]
    fn compaction_preserves_latest_user_message() {
        let mut messages = vec![
            ConversationMessage::system("system"),
            ConversationMessage::user("old user".repeat(200)),
            ConversationMessage::assistant("old assistant".repeat(200), Vec::new()),
            ConversationMessage::user("latest user"),
            ConversationMessage::assistant("tail".repeat(200), Vec::new()),
        ];
        compact_if_needed(&mut messages, 16);
        assert!(
            messages
                .iter()
                .any(|message| message.content == "latest user")
        );
    }

    #[test]
    fn compaction_preserves_recent_read_evidence() {
        let mut messages = vec![
            ConversationMessage::system("system"),
            ConversationMessage::user("old user".repeat(200)),
            ConversationMessage::assistant("old assistant".repeat(200), Vec::new()),
            ConversationMessage::tool("Read", "important anchor"),
            ConversationMessage::user("latest user"),
            ConversationMessage::assistant("tail".repeat(200), Vec::new()),
        ];
        compact_if_needed(&mut messages, 16);
        assert!(
            messages
                .iter()
                .any(|message| message.name.as_deref() == Some("Read")
                    && message.content == "important anchor")
        );
    }

    #[test]
    fn compaction_preserves_recent_edit_error() {
        let mut messages = vec![
            ConversationMessage::system("system"),
            ConversationMessage::user("old user".repeat(200)),
            ConversationMessage::assistant("old assistant".repeat(200), Vec::new()),
            ConversationMessage::tool("Edit", "edit_anchor_not_found: missing"),
            ConversationMessage::user("latest user"),
            ConversationMessage::assistant("tail".repeat(200), Vec::new()),
        ];
        compact_if_needed(&mut messages, 16);
        assert!(
            messages
                .iter()
                .any(|message| message.name.as_deref() == Some("Edit")
                    && message.content.contains("edit_anchor_not_found"))
        );
    }

    /// Issue #1403: only the newest stage context reply is protected; an older
    /// copy is not.
    #[test]
    fn protected_set_keeps_only_the_newest_stage_context_reply() {
        let messages = vec![
            ConversationMessage::system("system"),
            ConversationMessage::tool_result("get_stage_context", None::<String>, "older"),
            ConversationMessage::tool_result("get_stage_context", None::<String>, "newest"),
            ConversationMessage::user("latest user"),
        ];
        let protected = protected_indices(&messages);
        assert!(protected.contains(&2), "the newest reply is kept");
        assert!(
            !protected.contains(&1),
            "the older reply is not protected: {protected:?}"
        );
    }

    /// Issue #1403: only the newest submit_* commit reply is protected; an older
    /// copy is not.
    #[test]
    fn protected_set_keeps_only_the_newest_submit_reply() {
        let messages = vec![
            ConversationMessage::system("system"),
            ConversationMessage::tool_result(
                "submit_artifact",
                None::<String>,
                json!({"committed": true, "path": "out/older.json"}).to_string(),
            ),
            ConversationMessage::tool_result(
                "submit_artifact",
                None::<String>,
                json!({"committed": true, "path": "out/newest.json"}).to_string(),
            ),
            ConversationMessage::user("latest user"),
        ];
        let protected = protected_indices(&messages);
        assert!(protected.contains(&2), "the newest submit reply is kept");
        assert!(
            !protected.contains(&1),
            "the older submit reply is not protected: {protected:?}"
        );
    }

    /// Issue #1403: a rejected or failed stage context reply is not a protected
    /// slot; the last successful reply stays protected even when a rejection
    /// follows it.
    #[test]
    fn protected_set_keeps_the_valid_stage_context_reply_after_a_rejection() {
        let mut messages = vec![
            ConversationMessage::system("system"),
            ConversationMessage::tool_result(
                "get_stage_context",
                None::<String>,
                "the adopted stage context",
            ),
            ConversationMessage::tool_result(
                "get_stage_context",
                None::<String>,
                "Tool rejected: no stage context",
            ),
            ConversationMessage::tool_result(
                "get_stage_context",
                None::<String>,
                "extension_tool_rejected: `get_stage_context`: schema_violation",
            ),
            ConversationMessage::tool_result(
                "get_stage_context",
                None::<String>,
                "Tool call `get_stage_context` was rejected: bad arguments",
            ),
            ConversationMessage::tool_result(
                "get_stage_context",
                None::<String>,
                "Tool call `get_stage_context` failed: missing",
            ),
        ];
        messages.push(ConversationMessage::tool_refusal(
            "get_stage_context",
            None::<String>,
            "a typed refusal",
            crate::state::RefusalDiagnostic::new("stage", Vec::new()),
        ));
        messages.push(ConversationMessage::user("latest user"));
        let protected = protected_indices(&messages);
        assert!(protected.contains(&1), "the valid reply stays protected");
        for rejected in 2..=6 {
            assert!(
                !protected.contains(&rejected),
                "the rejection at {rejected} is not protected: {protected:?}"
            );
        }
    }

    /// Issue #1403: a submit_* reply is protected only when it is a commit
    /// (`"committed": true`); rejections, uncommitted replies, non-JSON replies,
    /// and typed refusals take no slot, and the valid commit stays protected.
    #[test]
    fn protected_set_keeps_the_valid_submit_commit_after_rejections() {
        let mut messages = vec![
            ConversationMessage::system("system"),
            ConversationMessage::tool_result(
                "submit_artifact",
                None::<String>,
                r#"{"committed": true, "path": "out/new.json"}"#,
            ),
            ConversationMessage::tool_result(
                "submit_artifact",
                None::<String>,
                "extension_tool_rejected: `submit_artifact`: schema_violation",
            ),
            ConversationMessage::tool_result(
                "submit_artifact",
                None::<String>,
                json!({"committed": false, "path": "out/new.json"}).to_string(),
            ),
            ConversationMessage::tool_result("submit_artifact", None::<String>, "committed"),
            ConversationMessage::tool_result(
                "submit_artifact",
                None::<String>,
                "Tool rejected: commit refused",
            ),
        ];
        messages.push(ConversationMessage::tool_refusal(
            "submit_artifact",
            None::<String>,
            json!({"committed": true, "path": "out/refused.json"}).to_string(),
            crate::state::RefusalDiagnostic::new("stage", Vec::new()),
        ));
        messages.push(ConversationMessage::user("latest user"));
        let protected = protected_indices(&messages);
        assert!(protected.contains(&1), "the valid commit stays protected");
        for rejected in 2..=6 {
            assert!(
                !protected.contains(&rejected),
                "the non-commit at {rejected} is not protected: {protected:?}"
            );
        }
    }

    /// Issue #1403: the newest stage context and submit replies share the
    /// existing cap of 6, so the whole protected set stays at or below 6.
    #[test]
    fn protected_set_stays_within_the_existing_cap() {
        let mut messages = vec![ConversationMessage::system("system")];
        for _ in 0..8 {
            messages.push(ConversationMessage::tool_result(
                "Read",
                None::<String>,
                "evidence",
            ));
        }
        messages.push(ConversationMessage::tool_result(
            "get_stage_context",
            None::<String>,
            "ctx",
        ));
        messages.push(ConversationMessage::tool_result(
            "submit_artifact",
            None::<String>,
            json!({"committed": true, "path": "out/x.json"}).to_string(),
        ));
        messages.push(ConversationMessage::user("latest user"));
        let protected = protected_indices(&messages);
        assert!(
            protected.len() <= PROTECTED_MESSAGE_CAP,
            "the cap is respected: {protected:?}"
        );
        assert_eq!(protected.len(), PROTECTED_MESSAGE_CAP);
        assert!(protected.contains(&9), "the newest stage context stays");
        assert!(protected.contains(&10), "the newest submit reply stays");
        assert!(protected.contains(&0) && protected.contains(&11));
        assert!(
            !protected.contains(&1),
            "the oldest evidence yields its slot to the stage replies"
        );
    }

    /// Issue #1403: a compaction spares the newest stage context reply while it
    /// removes older history, including the older copy.
    #[test]
    fn compaction_keeps_the_newest_stage_context_reply_and_removes_the_older_copy() {
        let call = |id: &str, name: &str| {
            ConversationMessage::assistant(
                "",
                vec![ToolCall {
                    id: id.to_string(),
                    name: name.to_string(),
                    arguments: json!({}),
                }],
            )
        };
        let mut messages = vec![
            ConversationMessage::system("system"),
            call("ctx-old", "get_stage_context"),
            ConversationMessage::tool_result(
                "get_stage_context",
                Some("ctx-old"),
                "OLD_STAGE_CONTEXT",
            ),
            call("ctx-new", "get_stage_context"),
            ConversationMessage::tool_result(
                "get_stage_context",
                Some("ctx-new"),
                "NEW_STAGE_CONTEXT",
            ),
            call("fill", "Write"),
            ConversationMessage::tool_result("Write", Some("fill"), "F".repeat(500)),
            ConversationMessage::user("latest user"),
        ];
        compact_if_needed(&mut messages, 100);
        assert!(
            messages
                .iter()
                .any(|message| message.content == "NEW_STAGE_CONTEXT"),
            "the newest stage context reply is kept: {messages:#?}"
        );
        assert!(
            !messages
                .iter()
                .any(|message| message.content == "OLD_STAGE_CONTEXT"),
            "the older reply is removed: {messages:#?}"
        );
    }

    /// Issue #1403: a compaction also spares the newest submit_* commit reply
    /// and removes an older commit copy.
    #[test]
    fn compaction_keeps_the_newest_submit_commit_and_removes_the_older_copy() {
        let call = |id: &str| {
            ConversationMessage::assistant(
                "",
                vec![ToolCall {
                    id: id.to_string(),
                    name: "submit_artifact".to_string(),
                    arguments: json!({}),
                }],
            )
        };
        let older = json!({"committed": true, "path": "out/old.json"}).to_string();
        let newest = json!({"committed": true, "path": "out/new.json"}).to_string();
        let mut messages = vec![
            ConversationMessage::system("system"),
            call("submit-old"),
            ConversationMessage::tool_result("submit_artifact", Some("submit-old"), older),
            call("submit-new"),
            ConversationMessage::tool_result("submit_artifact", Some("submit-new"), newest.clone()),
            call("fill"),
            ConversationMessage::tool_result("submit_artifact", Some("fill"), "F".repeat(500)),
            ConversationMessage::user("latest user"),
        ];
        compact_if_needed(&mut messages, 130);
        assert!(
            messages.iter().any(|message| message.content == newest),
            "the newest submit commit is kept: {messages:#?}"
        );
        assert!(
            !messages
                .iter()
                .any(|message| message.content.contains("out/old.json")),
            "the older submit commit is removed: {messages:#?}"
        );
    }

    #[test]
    fn compaction_removes_a_multi_call_group_whole() {
        let first = ToolCall {
            id: "call-a".to_string(),
            name: "Bash".to_string(),
            arguments: json!({"command": "true"}),
        };
        let second = ToolCall {
            id: "call-b".to_string(),
            name: "Bash".to_string(),
            arguments: json!({"command": "true"}),
        };
        let mut messages = vec![
            ConversationMessage::system("system"),
            ConversationMessage::assistant("".to_string(), vec![first.clone(), second.clone()]),
            ConversationMessage::tool_result(
                "Bash",
                Some("call-a"),
                "outcome: Success\n".repeat(100),
            ),
            ConversationMessage::tool_result(
                "Bash",
                Some("call-b"),
                "outcome: Success\n".repeat(100),
            ),
            ConversationMessage::user("latest user"),
        ];
        compact_if_needed(&mut messages, 1);
        assert!(messages.iter().all(|message| message.tool_calls.is_empty()));
        assert!(messages.iter().all(|message| message.role != "tool"));
    }

    #[test]
    fn compaction_keeps_a_single_call_with_its_protected_output() {
        let call = ToolCall {
            id: "call-r".to_string(),
            name: "Read".to_string(),
            arguments: json!({"path": "src/a.ts"}),
        };
        let mut messages = vec![
            ConversationMessage::system("system"),
            ConversationMessage::assistant("".to_string(), vec![call]),
            ConversationMessage::tool_result("Read", Some("call-r"), "src/a.ts\nanchor"),
            ConversationMessage::user("latest user"),
            ConversationMessage::assistant("tail".repeat(400), Vec::new()),
        ];
        compact_if_needed(&mut messages, 1);
        // The only uncompactable run is the protected one; the message-count floor stops before
        // it, and when it does go its call goes with it, so no output is left without its call.
        let call_present = messages
            .iter()
            .any(|message| message.tool_calls.iter().any(|call| call.id == "call-r"));
        let output_present = messages
            .iter()
            .any(|message| message.tool_call_id.as_deref() == Some("call-r"));
        assert_eq!(call_present, output_present);
    }

    /// A `reasoning.text` carry of `chars` characters, as the provider's blocks.
    fn text_reasoning(chars: usize) -> crate::providers::reasoning_replay::ReasoningCarry {
        use crate::providers::reasoning_replay::{RawBlock, ReasoningCarry, ReasoningShape};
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

    /// A one-call assistant reply whose call is answered by the next tool message.
    fn call_pair(
        call_id: &str,
        reasoning: crate::providers::reasoning_replay::ReasoningCarry,
    ) -> [ConversationMessage; 2] {
        [
            crate::state::ConversationMessage::assistant_with_reasoning(
                "",
                vec![ToolCall {
                    id: call_id.to_string(),
                    name: "Read".to_string(),
                    arguments: json!({"path": "notes.md"}),
                }],
                reasoning,
            ),
            crate::state::ConversationMessage::tool_result("Read", Some(call_id), "notes contents"),
        ]
    }

    /// Issue #1184: over budget, the stale reasoning clears first, so the oldest
    /// tool-call run survives where before this change it was removed.
    #[test]
    fn compaction_clears_stale_reasoning_before_removing_a_tool_call_run() {
        let mut messages = vec![ConversationMessage::system("system")];
        // Four old runs, each carrying a big reasoning block. The two most recent
        // reasoning messages are the protected tail, so exactly the two oldest
        // clear, which alone brings the history back under budget: nothing is
        // removed, so the tool-call runs the old code removed all stay.
        for id in ["call-a", "call-b", "call-c", "call-d"] {
            messages.extend(call_pair(id, text_reasoning(1_900)));
        }
        messages.push(ConversationMessage::user("latest user"));
        let outcome = compact_if_needed_for(&mut messages, 1_000, true);
        assert_eq!(
            outcome.compacted_blocks, 2,
            "two stale carries clear, the protected tail stays"
        );
        // Every call still has its output: no run was removed at all.
        for id in ["call-a", "call-b", "call-c", "call-d"] {
            let call_present = messages
                .iter()
                .any(|message| message.tool_calls.iter().any(|call| call.id == id));
            let output_present = messages
                .iter()
                .any(|message| message.tool_call_id.as_deref() == Some(id));
            assert!(call_present, "{id} call stays");
            assert!(output_present, "{id} output stays");
        }
        // In order, the two oldest carries hold a count (0 blocks) and the newest
        // two keep their block whole (1 block each).
        let carried: Vec<usize> = messages
            .iter()
            .filter(|message| message.role == "assistant")
            .map(|message| {
                message.reasoning.shape.as_ref().map_or(
                    0,
                    crate::providers::reasoning_replay::ReasoningShape::blocks,
                )
            })
            .collect();
        assert_eq!(
            carried,
            vec![0, 0, 1, 1],
            "the protected tail keeps its blocks"
        );
        // The cleared carries hold a count and replay nothing.
        let cleared = messages
            .iter()
            .filter(|message| message.reasoning.compacted_blocks() > 0)
            .count();
        assert_eq!(cleared, 2);
    }

    /// Issue #1184: when clearing stale reasoning still leaves the history over
    /// budget, the tool-call group removal runs as before, keeping `call_id` pairs.
    #[test]
    fn compaction_falls_back_to_group_removal_when_reasoning_alone_is_not_enough() {
        let mut messages = vec![ConversationMessage::system("system")];
        for id in ["call-a", "call-b", "call-c", "call-d"] {
            let pair = call_pair(id, text_reasoning(2_000));
            // The output carries enough text that clearing reasoning cannot make
            // the history fit; the group must go too.
            let mut output = pair[1].clone();
            output.content = "o".repeat(3_000);
            messages.push(pair[0].clone());
            messages.push(output);
        }
        messages.push(ConversationMessage::user("latest user"));
        let outcome = compact_if_needed_for(&mut messages, 10, true);
        assert!(
            outcome.compacted_blocks >= 1,
            "reasoning still clears first"
        );
        // Something had to be removed, and every removal is a whole call run.
        assert!(messages.len() < 9, "the history shrank");
        assert_eq!(
            messages
                .iter()
                .filter(|message| !message.tool_calls.is_empty())
                .count(),
            messages
                .iter()
                .filter(|message| message.role == "tool")
                .count(),
            "every remaining call keeps its output"
        );
    }

    /// Issue #1184: a block that is not a plain `reasoning.text` block (an
    /// encrypted one, or one carrying a signature) stops the reasoning pass
    /// entirely; only group removal may run.
    #[test]
    fn compaction_keeps_everything_when_a_block_carries_a_signature_or_is_encrypted() {
        use crate::providers::reasoning_replay::{RawBlock, ReasoningCarry, ReasoningShape};
        for blocked in [
            r#"{"type":"reasoning.encrypted","data":"x"}"#,
            r#"{"type":"reasoning.text","text":"t","signature":"s"}"#,
            r#"{"type":"vendor.unknown","text":"t"}"#,
        ] {
            let not_plain = ReasoningCarry {
                shape: Some(ReasoningShape::Details(vec![
                    RawBlock::from_json_text(blocked).unwrap(),
                ])),
            };
            let mut messages = vec![ConversationMessage::system("system")];
            messages.extend(call_pair("call-a", not_plain));
            for id in ["call-b", "call-c", "call-d"] {
                messages.extend(call_pair(id, text_reasoning(2_000)));
            }
            messages.push(ConversationMessage::user("latest user"));
            let outcome = compact_if_needed_for(&mut messages, 1_000_000, true);
            // Under budget nothing happens at all: no clear, no removal.
            assert_eq!(outcome.compacted_blocks, 0, "{blocked}");
            assert_eq!(messages.len(), 10, "{blocked}");
            // Over budget the mixed history still clears nothing: the foreign
            // block disables the pass, and only the group removal may run.
            let mut over = messages.clone();
            let outcome = compact_if_needed_for(&mut over, 1_000, true);
            assert_eq!(
                outcome.compacted_blocks, 0,
                "{blocked} stops the whole reasoning pass"
            );
        }
    }

    /// Issue #1184: the reasoning pass is gated on the resolved replay setting.
    /// With replay off, an over-budget carrying history clears nothing, so a
    /// replay-off send is compacted exactly as before this change.
    #[test]
    fn the_reasoning_pass_runs_only_when_replay_is_on() {
        let mut messages = vec![ConversationMessage::system("system")];
        for id in ["call-a", "call-b", "call-c", "call-d"] {
            messages.extend(call_pair(id, text_reasoning(1_900)));
        }
        messages.push(ConversationMessage::user("latest user"));
        let mut off = messages.clone();
        let outcome = compact_if_needed_for(&mut off, 1_000, false);
        assert_eq!(
            outcome.compacted_blocks, 0,
            "replay off clears no reasoning"
        );
        // The offline pass may still remove groups (base behavior), but it never
        // turned a carry into a count.
        assert!(
            off.iter()
                .all(|message| message.reasoning.compacted_blocks() == 0),
            "no carry is marked compacted when replay is off"
        );
        let outcome = compact_if_needed_for(&mut messages, 1_000, true);
        assert_eq!(
            outcome.compacted_blocks, 2,
            "replay on clears the stale two"
        );
    }

    /// Issue #1184: a turn under budget is left byte for byte as it was; the pass
    /// never runs, so the prefix cache keeps hitting.
    #[test]
    fn an_under_budget_turn_is_left_untouched() {
        let mut messages = vec![ConversationMessage::system("system")];
        messages.extend(call_pair("call-a", text_reasoning(50)));
        messages.extend(call_pair("call-b", text_reasoning(50)));
        messages.push(ConversationMessage::user("latest user"));
        let before: Vec<_> = messages
            .iter()
            .map(|message| message.reasoning.clone())
            .collect();
        let outcome = compact_if_needed_for(&mut messages, 1_000_000, true);
        assert_eq!(outcome.compacted_blocks, 0);
        let after: Vec<_> = messages
            .iter()
            .map(|message| message.reasoning.clone())
            .collect();
        assert_eq!(before, after, "an under-budget carry is not cleared");
    }
}
