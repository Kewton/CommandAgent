use std::path::Path;

use anyhow::Error;
use serde_json::json;

use crate::eval_events;

/// Issue #1238: a fixed per-run cap on structural `dangerous command blocked`
/// refusals. The cap is not configurable and is not reset by any other tool
/// success, so renaming the command cannot buy a longer allowance than a single
/// run of three.
pub(super) const DANGEROUS_COMMAND_RUN_LIMIT: usize = 3;

/// Issue #1238: the run-wide count of dangerous-command refusals. It lives for
/// one `run_session` and, unlike the identical-message streak, ignores the
/// success reset: every distinct or repeated refusal adds one until the run
/// stops. Nothing was executed for a counted refusal.
#[derive(Debug, Default)]
pub(super) struct DangerousCommandRunLimit {
    total: usize,
}

impl DangerousCommandRunLimit {
    /// Count one refusal and return the run's new total.
    pub(super) fn record(&mut self) -> usize {
        self.total += 1;
        self.total
    }

    /// How many dangerous-command refusals this run has accumulated.
    #[cfg(test)]
    pub(super) fn total(&self) -> usize {
        self.total
    }

    /// Whether this refusal exhausts the run's allowance.
    pub(super) fn limit_reached(&self) -> bool {
        self.total >= DANGEROUS_COMMAND_RUN_LIMIT
    }
}

/// Which of the two limits ended the run, recorded next to the unchanged
/// `repeat_count`. It never adds meaning to an existing field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopKind {
    /// The identical-message streak reached the reused repeat limit.
    Repeat,
    /// The run-wide cumulative cap was reached across distinct spellings.
    RunTotal,
}

impl StopKind {
    fn as_str(self) -> &'static str {
        match self {
            StopKind::Repeat => "repeat",
            StopKind::RunTotal => "run_total",
        }
    }
}

/// Issue #1238: decide and record one dangerous-command refusal.
///
/// The existing `repeat_count` keeps its old meaning: on `tool_validation_error`
/// it is the consecutive-message count, and on `loop_stop` it is the same count
/// excluding the occurrence that ended the run. The new fields carry the run
/// total, its fixed cap, and which limit fired, so the cumulative policy is
/// visible without redefining an old field.
pub(super) fn record_refusal(
    run_limit: &mut DangerousCommandRunLimit,
    recoverable: &mut super::recoverable_tool_errors::RecoverableToolErrorState,
    tool: &str,
    error: &Error,
    repeat_limit: usize,
    events_path: Option<&Path>,
) -> bool {
    let total = run_limit.record();
    // The identical-message streak is reused as before; the run total is what a
    // success cannot reset.
    let repeats = recoverable.record(tool, error);
    eval_events::emit(
        events_path,
        json!({
            "event": "tool_validation_error",
            "name": tool,
            "error_kind": "dangerous_command",
            "missing_arg": null,
            "repeat_count": repeats,
            "dangerous_command_run_total": total,
            "dangerous_command_run_limit": DANGEROUS_COMMAND_RUN_LIMIT,
        }),
    );
    let stop_kind = if repeats >= repeat_limit {
        Some(StopKind::Repeat)
    } else if run_limit.limit_reached() {
        Some(StopKind::RunTotal)
    } else {
        None
    };
    let Some(stop_kind) = stop_kind else {
        return false;
    };
    eval_events::emit(
        events_path,
        json!({
            "event": "loop_stop",
            "reason": "recoverable_tool_error_repeated",
            "name": tool,
            "error_kind": "dangerous_command",
            "repeat_count": repeats - 1,
            "dangerous_command_run_total": total,
            "dangerous_command_run_limit": DANGEROUS_COMMAND_RUN_LIMIT,
            "dangerous_command_stop_kind": stop_kind.as_str(),
        }),
    );
    true
}

/// Issue #1238: whether this error is the `Bash` tool's own dangerous-command
/// refusal. It answers true only for the host's refusal, identified by the
/// attached type or by the whole message being exactly the host's text. A model
/// string that merely contains the phrase, and any non-`Bash` tool error, do not
/// match, so classification never depends on a substring of model input.
pub(super) fn is_dangerous_block(tool: &str, error: &Error) -> bool {
    tool == "Bash"
        && (crate::tools::bash::dangerous_command_blocked_from_error(error)
            || error.to_string() == crate::tools::bash::STRUCTURAL_BLOCKED_MESSAGE)
}

/// Issue #1238: the short guidance returned to the model. It names only safe
/// alternatives and never the words, symbols, or combinations that trigger the
/// refusal, so it cannot help the model probe or evade the filter.
pub(super) fn refusal_feedback(tool: &str) -> String {
    format!(
        "Tool call `{tool}` was refused before it ran: nothing was executed and no file was changed. \
         Use a safe alternative instead, such as deleting individual files you created (for example `rm path/to/file`) \
         or inspecting files with Read or Grep. Do not retry the same broad or destructive command."
    )
}
