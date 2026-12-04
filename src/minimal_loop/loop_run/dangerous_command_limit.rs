use anyhow::Error;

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
