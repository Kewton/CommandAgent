use std::path::Path;

use anyhow::Error;
use serde_json::json;

use crate::eval_events;

/// Issue #1326: the additive `error_kind` for the offline refusal. It is a
/// fixed identifier, so a credential equal to it is refused at registration.
pub(super) const OFFLINE_COMMAND_ERROR_KIND: &str = "offline_command_blocked";

/// Issue #1326: the fixed text the model receives after an offline refusal. It
/// names the policy and a safe direction only, never the command or a URL, so
/// it cannot help the model probe the substring match.
pub(super) const OFFLINE_COMMAND_FEEDBACK: &str = "offline mode blocks network and package-install commands; continue with the files in the workspace";

/// Issue #1326: whether this error is the `Bash` tool's own offline refusal.
/// Only the type attached at the refusal site answers true, so an error whose
/// text merely quotes the refusal, and any non-`Bash` tool error, do not match.
pub(super) fn is_offline_command_block(tool: &str, error: &Error) -> bool {
    tool == "Bash" && crate::tools::bash::offline_command_blocked_from_error(error)
}

/// Issue #1326: record one offline refusal for the run and emit its event.
///
/// The count is per run and only for visibility: there is no stop here. Nothing
/// was executed, and repeating the command gains the model nothing, so an
/// offline refusal alone must not end the run. The iteration, wall-clock, and
/// stagnation limits still bound a model that repeats it.
pub(super) fn record_refusal(
    state: &mut super::recoverable_tool_errors::RecoverableToolErrorState,
    tool: &str,
    events_path: Option<&Path>,
) -> usize {
    let total = state.record_offline_command_refusal();
    eval_events::emit(
        events_path,
        json!({
            "event": "tool_validation_error",
            "name": tool,
            "error_kind": OFFLINE_COMMAND_ERROR_KIND,
            "missing_arg": null,
            "offline_command_run_total": total,
        }),
    );
    total
}

/// Issue #1326: the fixed feedback handed back to the model.
pub(super) fn refusal_feedback(tool: &str) -> String {
    format!(
        "Tool call `{tool}` was refused before it ran: nothing was executed and no file was changed. \
         {OFFLINE_COMMAND_FEEDBACK}."
    )
}
