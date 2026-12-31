//! The one test for "this reply was cut off", and the decision for a cut-off
//! reply without a tool call (Issue #1658).

use std::time::Duration;

use super::max_length_guard::MaxLengthGuard;
use crate::minimal_loop::post_write_completion::REPEATED_READ_HINT;
use crate::providers::AssistantReply;

/// The completion count, when it reached `num_predict` (`num_predict > 0`).
pub(crate) fn reached_output_limit(
    completion_tokens: Option<u64>,
    num_predict: usize,
) -> Option<u64> {
    let limit = u64::try_from(num_predict).ok().filter(|limit| *limit > 0)?;
    completion_tokens.filter(|count| *count >= limit)
}

/// Cut off: the provider marked the reply as cut off at its output limit, or
/// the reply reached `num_predict`. A server that reports neither a reason nor
/// token counts cannot be recognized.
pub(crate) fn is_cut_off(
    provider_mark: bool,
    completion_tokens: Option<u64>,
    num_predict: usize,
) -> bool {
    provider_mark || reached_output_limit(completion_tokens, num_predict).is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CutOffDecision {
    /// Not a cut-off reply without a tool call: handle it as before.
    Proceed,
    /// Never a completion: drop it and ask again.
    AskAgain,
    /// The guard's limit is reached: stop the run.
    Stop,
}

/// Decides for one parsed reply and counts it in `guard`. Call it once per
/// reply, before every check of a normal final answer.
pub(super) fn decide(
    reply: &AssistantReply,
    provider_mark: bool,
    num_predict: usize,
    elapsed: Duration,
    guard: &mut MaxLengthGuard,
) -> CutOffDecision {
    if !reply.tool_calls.is_empty()
        || !is_cut_off(provider_mark, reply.completion_tokens, num_predict)
    {
        return CutOffDecision::Proceed;
    }
    if guard.count_cut_off(elapsed) {
        CutOffDecision::Stop
    } else {
        CutOffDecision::AskAgain
    }
}

/// The feedback to send again with the sentence: what the cut-off request
/// carried, since the model never acted on it. The Issue #1659 repeated-Read
/// hint is not sent again: it never shares a request with the sentence.
pub(super) fn feedback_to_send_again(carried: Option<String>) -> Option<String> {
    carried.filter(|feedback| feedback != REPEATED_READ_HINT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ToolCall;

    fn reply(completion_tokens: Option<u64>) -> AssistantReply {
        AssistantReply {
            content: "Plan.".to_string(),
            tool_calls: Vec::new(),
            prompt_tokens: None,
            completion_tokens,
        }
    }

    #[test]
    fn the_mark_or_the_count_cuts_off() {
        for (mark, tokens, limit, expected) in [
            (false, Some(100), 100, true),
            (false, Some(101), 100, true),
            (false, Some(99), 100, false),
            (false, Some(100), 0, false),
            (false, None, 100, false),
            (true, Some(20), 100, true),
            (true, Some(20), 0, true),
            (true, None, 100, true),
        ] {
            assert_eq!(
                is_cut_off(mark, tokens, limit),
                expected,
                "{mark} {tokens:?} {limit}"
            );
        }
    }

    #[test]
    fn only_a_cut_off_reply_without_a_tool_call_is_counted() {
        let mut guard = MaxLengthGuard::new(None);
        let mut with_tool = reply(Some(100));
        with_tool.tool_calls = vec![ToolCall::new("Read", serde_json::json!({}))];
        let step = |reply: &AssistantReply, mark, guard: &mut MaxLengthGuard| {
            decide(reply, mark, 100, Duration::from_secs(1), guard)
        };
        assert_eq!(step(&with_tool, true, &mut guard), CutOffDecision::Proceed);
        assert_eq!(
            step(&reply(Some(9)), false, &mut guard),
            CutOffDecision::Proceed
        );
        assert_eq!(
            step(&reply(Some(9)), true, &mut guard),
            CutOffDecision::AskAgain
        );
        assert_eq!(
            step(&reply(Some(100)), false, &mut guard),
            CutOffDecision::Stop
        );
    }
}
