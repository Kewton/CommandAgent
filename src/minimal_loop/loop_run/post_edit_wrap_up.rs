//! Issue #1242 (step 1): one wrap-up nudge after repeated post-edit `Bash`
//! failures.
//!
//! When a run has already changed the workspace and five later `Bash` calls
//! fail without a new edit in between, the loop hands the model one short
//! message that separates the two cases it cannot tell apart from the exit
//! status alone:
//!
//! - the host environment is missing a program or module, so the check cannot
//!   run at all: summarize the change and the verification that was not
//!   possible, and stop repeating the command;
//! - the check ran and failed on a test or code error: fix the root cause with
//!   Write/Edit instead of repeating the same command.
//!
//! The message is guidance only. It does not end the run, does not change a
//! stop reason or an exit code, and does not relax the completion contract,
//! the structured verify gate, the pinned process, or a required artifact. A
//! clean exit still happens only when the model concludes on its own and the
//! active gates pass.
//!
//! Limits of meaning: successful `Bash` results between failures neither reset
//! the count nor erase the classification (a new edit resets both); a `Bash`
//! call refused by the tool or policy before it ran is never counted because it
//! never reaches this leaf, while a `Bash` call the repeat-failure guard blocked
//! is counted with the blocked entry's failure class; a run without a
//! successful Write/Edit never triggers it.

use std::path::Path;

use serde_json::json;

use crate::eval_events;

/// Five failed post-edit `Bash` calls with no new edit in between.
pub(super) const POST_EDIT_BASH_FAILURE_THRESHOLD: usize = 5;

const SHARED_NOTE: &str = "The completion contract and verification gates still apply; this note \
does not complete the run.";

/// The two failure shapes the nudge separates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FailureClass {
    /// The command could not execute: a missing program, interpreter, or
    /// module on the host.
    MissingEnvironment,
    /// The command executed and failed on a test, build, or code error.
    CodeFailure,
}

impl FailureClass {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::MissingEnvironment => "missing_environment",
            Self::CodeFailure => "code_failure",
        }
    }

    fn guidance(self) -> &'static str {
        match self {
            Self::MissingEnvironment => {
                "Post-edit Bash checks keep failing because the host environment is missing a \
                 program or module, so the command cannot run here. If your workspace edit is \
                 complete, conclude now: summarize the change and say which verification could \
                 not run. Do not repeat the same command and do not claim the check passed."
            }
            Self::CodeFailure => {
                "Post-edit Bash checks keep failing with a test or code error. Fix the root cause \
                 in the workspace with Write or Edit, then run the check again; do not repeat the \
                 same command unchanged."
            }
        }
    }

    /// Classify one formatted `Bash` outcome. Missing-environment markers are
    /// the host's own signals (exit 126/127, permission, interpreter or module
    /// missing). An assertion failure that merely prints one of those words is
    /// a code failure, so the text markers are checked after the assertion
    /// guard.
    pub(super) fn from_formatted(formatted: &str) -> Self {
        if crate::tools::bash::formatted_environment_failure_kind(formatted).is_some() {
            return Self::MissingEnvironment;
        }
        let stderr = formatted
            .split_once("\nstderr:\n")
            .map(|(_, stderr)| stderr)
            .unwrap_or_default()
            .to_ascii_lowercase();
        let code_failure = stderr.contains("assertionerror") || stderr.contains("assertion failed");
        let environment_markers = [
            "command not found",
            "modulenotfounderror",
            "cannot find module",
            "no module named",
        ];
        if !code_failure
            && environment_markers
                .iter()
                .any(|marker| stderr.contains(marker))
        {
            Self::MissingEnvironment
        } else {
            Self::CodeFailure
        }
    }
}

/// The post-edit `Bash` failure count and whether the nudge was already given
/// for the current edit.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct PostEditWrapUp {
    edited: bool,
    failures: usize,
    classification: Option<FailureClass>,
    delivered: bool,
    /// Issue #1265: the nudge text is in this turn's `pending_feedback`, so the
    /// stop-time wrap-up must not also fire on the request built from it. It is
    /// consumed at the start of every iteration, so it can never stay stale.
    queued_for_next_request: bool,
}

impl PostEditWrapUp {
    /// A Write or Edit executed successfully. It starts a new cycle: the count,
    /// the classification, and the delivered flag all reset, so later failures
    /// can reach the threshold again.
    pub(super) fn note_successful_write(&mut self) {
        self.edited = true;
        self.failures = 0;
        self.classification = None;
        self.delivered = false;
    }

    /// A `Bash` call executed and its result was formatted. On the fifth failure
    /// since the last edit it returns the guidance once and emits one additive
    /// event; later failures, and failures before the threshold, return `None`.
    ///
    /// `formatted` must be an executed command outcome (`outcome:` or
    /// `combined_outcome:`). A refusal, a policy substitution, or any other
    /// non-outcome text is ignored, so only a real command run is counted.
    pub(super) fn observe_executed_bash(
        &mut self,
        formatted: &str,
        succeeded: bool,
        events_path: Option<&Path>,
    ) -> Option<&'static str> {
        if succeeded || !is_executed_outcome(formatted) {
            return None;
        }
        let class = FailureClass::from_formatted(formatted);
        self.record_failure(class, events_path)
    }

    /// Issue #1419: a `Bash` call the repeat-failure guard blocked counts as
    /// one post-edit failure, classified by the blocked entry. Any guidance is
    /// appended to `pending_feedback` the same way the executed path appends
    /// it.
    pub(super) fn observe_blocked_repeat(
        &mut self,
        class: FailureClass,
        events_path: Option<&Path>,
        pending_feedback: &mut Option<String>,
    ) {
        let Some(guidance) = self.record_failure(class, events_path) else {
            return;
        };
        let guidance = guidance_message(guidance);
        *pending_feedback = Some(match pending_feedback.take() {
            Some(existing) => format!("{existing}\n\n{guidance}"),
            None => guidance,
        });
    }

    fn record_failure(
        &mut self,
        class: FailureClass,
        events_path: Option<&Path>,
    ) -> Option<&'static str> {
        if !self.edited {
            return None;
        }
        self.failures = self.failures.saturating_add(1);
        self.classification = Some(class);
        if self.failures < POST_EDIT_BASH_FAILURE_THRESHOLD || self.delivered {
            return None;
        }
        self.delivered = true;
        self.queued_for_next_request = true;
        eval_events::emit(
            events_path,
            json!({
                "event": "post_edit_bash_wrap_up",
                "classification": class.as_str(),
                "bash_failures_after_last_write": self.failures,
            }),
        );
        Some(class.guidance())
    }

    /// Issue #1265: consume whether this turn's feedback carries the nudge.
    /// Called once at the start of every iteration, so a nudge queued on an
    /// earlier turn can never suppress a later low-budget notice.
    pub(super) fn take_queued_for_request(&mut self) -> bool {
        std::mem::take(&mut self.queued_for_next_request)
    }
}

/// The guidance and the shared note, joined for the next request.
pub(super) fn guidance_message(guidance: &str) -> String {
    format!("{guidance}\n\n{SHARED_NOTE}")
}

/// Whether a formatted `Bash` result is a real command outcome. The tool and
/// the shell-control split both start with one of these two lines; a refusal,
/// a policy message, or any other text does not.
pub(super) fn is_executed_outcome(formatted: &str) -> bool {
    matches!(
        formatted.lines().next(),
        Some(line) if line.starts_with("outcome: ") || line.starts_with("combined_outcome: ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENV_ERROR: &str = "outcome: CommandFailed\nstatus: exit status: 127\nelapsed_ms: 1\n\
summary: command not found\nstdout:\n\nstderr:\nsh: pytest: command not found\n";
    const CODE_ERROR: &str = "outcome: CommandFailed\nstatus: exit status: 1\nelapsed_ms: 1\n\
summary: assertion\nstdout:\n\nstderr:\nAssertionError: 1 != 2\n";

    fn failed(tracker: &mut PostEditWrapUp, formatted: &str) -> Option<&'static str> {
        tracker.observe_executed_bash(formatted, false, None)
    }

    fn succeeded(tracker: &mut PostEditWrapUp) {
        assert_eq!(tracker.observe_executed_bash(CODE_ERROR, true, None), None);
    }

    #[test]
    fn no_edit_never_triggers() {
        let mut tracker = PostEditWrapUp::default();
        for _ in 0..POST_EDIT_BASH_FAILURE_THRESHOLD + 3 {
            assert_eq!(failed(&mut tracker, ENV_ERROR), None);
        }
    }

    #[test]
    fn threshold_gives_missing_environment_guidance_once() {
        let mut tracker = PostEditWrapUp::default();
        tracker.note_successful_write();
        for _ in 0..POST_EDIT_BASH_FAILURE_THRESHOLD - 1 {
            assert_eq!(failed(&mut tracker, ENV_ERROR), None);
        }
        let guidance = failed(&mut tracker, ENV_ERROR).expect("fifth failure gives guidance");
        assert!(guidance.contains("host environment is missing"));
        for _ in 0..3 {
            assert_eq!(failed(&mut tracker, ENV_ERROR), None);
        }
    }

    #[test]
    fn code_failure_gets_the_fix_guidance_and_success_between_does_not_reset() {
        let mut tracker = PostEditWrapUp::default();
        tracker.note_successful_write();
        assert_eq!(failed(&mut tracker, CODE_ERROR), None);
        succeeded(&mut tracker);
        for _ in 0..POST_EDIT_BASH_FAILURE_THRESHOLD - 2 {
            assert_eq!(failed(&mut tracker, CODE_ERROR), None);
        }
        let guidance = failed(&mut tracker, CODE_ERROR).expect("fifth failure gives guidance");
        assert!(guidance.contains("Fix the root cause"));
    }

    #[test]
    fn a_new_edit_resets_the_count_and_allows_one_more_nudge() {
        let mut tracker = PostEditWrapUp::default();
        tracker.note_successful_write();
        for _ in 0..POST_EDIT_BASH_FAILURE_THRESHOLD - 1 {
            assert_eq!(failed(&mut tracker, CODE_ERROR), None);
        }
        tracker.note_successful_write();
        for _ in 0..POST_EDIT_BASH_FAILURE_THRESHOLD - 1 {
            assert_eq!(failed(&mut tracker, CODE_ERROR), None);
        }
        assert!(failed(&mut tracker, CODE_ERROR).is_some());
    }

    #[test]
    fn classification_follows_the_latest_failure_and_assertions_are_code() {
        assert_eq!(
            FailureClass::from_formatted(ENV_ERROR),
            FailureClass::MissingEnvironment
        );
        assert_eq!(
            FailureClass::from_formatted(
                "outcome: CommandFailed\nstatus: exit status: 1\nelapsed_ms: 1\nstdout:\n\nstderr:\n\
                 AssertionError: command not found in output\n"
            ),
            FailureClass::CodeFailure
        );
        assert_eq!(
            FailureClass::from_formatted(
                "outcome: CommandFailed\nstatus: exit status: 1\nelapsed_ms: 1\nstdout:\n\nstderr:\n\
                 Error: Cannot find module './src/lib/persistence'\n"
            ),
            FailureClass::MissingEnvironment
        );
        assert_eq!(
            FailureClass::from_formatted(
                "outcome: CommandFailed\nstatus: exit status: 1\nelapsed_ms: 1\nstdout:\n\nstderr:\n\
                 ModuleNotFoundError: No module named 'requests'\n"
            ),
            FailureClass::MissingEnvironment
        );
    }

    #[test]
    fn refusal_text_is_never_counted() {
        let mut tracker = PostEditWrapUp::default();
        tracker.note_successful_write();
        let refusal = "Tool call `Bash` was refused before it ran: nothing was executed.";
        for _ in 0..POST_EDIT_BASH_FAILURE_THRESHOLD + 3 {
            assert_eq!(failed(&mut tracker, refusal), None);
        }
        assert_eq!(tracker.failures, 0);
    }

    #[test]
    fn guidance_message_keeps_the_shared_note() {
        let message = guidance_message(FailureClass::CodeFailure.guidance());
        assert!(message.contains(SHARED_NOTE));
    }

    #[test]
    fn the_nudge_is_queued_once_for_the_next_request() {
        let mut tracker = PostEditWrapUp::default();
        tracker.note_successful_write();
        for _ in 0..POST_EDIT_BASH_FAILURE_THRESHOLD - 1 {
            assert_eq!(failed(&mut tracker, ENV_ERROR), None);
        }
        assert!(!tracker.take_queued_for_request());
        assert!(failed(&mut tracker, ENV_ERROR).is_some());
        assert!(tracker.take_queued_for_request());
        assert!(!tracker.take_queued_for_request());
    }

    #[test]
    fn a_write_after_the_nudge_in_the_same_batch_keeps_the_queued_flag() {
        let mut tracker = PostEditWrapUp::default();
        tracker.note_successful_write();
        for _ in 0..POST_EDIT_BASH_FAILURE_THRESHOLD - 1 {
            assert_eq!(failed(&mut tracker, CODE_ERROR), None);
        }
        assert!(failed(&mut tracker, CODE_ERROR).is_some());
        // The same batch may still contain a later successful edit; the text
        // already queued for the next request does not go away.
        tracker.note_successful_write();
        assert!(tracker.take_queued_for_request());
    }

    #[test]
    fn blocked_repeat_counts_after_an_edit_and_appends_feedback_once() {
        let mut tracker = PostEditWrapUp::default();
        let mut pending = None;
        for _ in 0..POST_EDIT_BASH_FAILURE_THRESHOLD + 2 {
            tracker.observe_blocked_repeat(FailureClass::MissingEnvironment, None, &mut pending);
        }
        assert!(pending.is_none());
        assert_eq!(tracker.failures, 0);
        tracker.note_successful_write();
        for _ in 0..POST_EDIT_BASH_FAILURE_THRESHOLD - 1 {
            tracker.observe_blocked_repeat(FailureClass::MissingEnvironment, None, &mut pending);
            assert!(pending.is_none());
        }
        let existing = "existing feedback".to_string();
        pending = Some(existing.clone());
        tracker.observe_blocked_repeat(FailureClass::MissingEnvironment, None, &mut pending);
        let message = pending
            .take()
            .expect("fifth blocked failure gives guidance");
        assert!(message.starts_with(&existing), "{message}");
        assert!(message.contains("host environment is missing"), "{message}");
        assert!(message.contains(SHARED_NOTE), "{message}");
        assert!(tracker.take_queued_for_request());
        for _ in 0..3 {
            tracker.observe_blocked_repeat(FailureClass::CodeFailure, None, &mut pending);
        }
        assert!(pending.is_none());
    }

    #[test]
    fn blocked_repeat_emits_the_blocked_classification_once() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut tracker = PostEditWrapUp::default();
        tracker.note_successful_write();
        let mut pending = None;
        for _ in 0..POST_EDIT_BASH_FAILURE_THRESHOLD {
            tracker.observe_blocked_repeat(FailureClass::CodeFailure, Some(&events), &mut pending);
        }
        let text = std::fs::read_to_string(&events).unwrap();
        assert_eq!(text.lines().count(), 1, "{text}");
        let event: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(event["event"], "post_edit_bash_wrap_up");
        assert_eq!(event["classification"], "code_failure");
        assert_eq!(event["bash_failures_after_last_write"], 5);
    }
}
