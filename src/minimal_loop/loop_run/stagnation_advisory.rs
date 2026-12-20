//! Issue #1417: the two count-based stagnation advisories, independent of Kev.
//!
//! Kev's most frequent notices are pure count rules: 26 tool turns with no
//! source edit, and 14 consecutive read-only turns with no source edit. This
//! leaf counts them the same way and appends the same text (with the header
//! changed to `[CommandAgent Advisory]`) to the tool result that crossed the
//! threshold.
//!
//! The notices never stop the run and never change a stop reason, an exit code,
//! or a gate. When Kev is enabled, or `COMMANDAGENT_STAGNATION_ADVISORY=off`
//! turns them off for a comparison run, nothing is counted and nothing is
//! emitted. The environment is read once by [`enabled_from_env`]; the decision
//! function takes the resulting bool so a test can exercise both without
//! touching the process environment.

use std::path::Path;

use serde_json::json;

use crate::eval_events;

/// Tool turns with no source edit before the one-time no-edit advisory.
pub(super) const NO_EDIT_TURN_CAP: usize = 26;
/// Consecutive read-only turns before the read-only streak advisory.
pub(super) const READ_ONLY_STREAK_CAP: usize = 14;
/// Turns after an advisory during which another one is not given.
pub(super) const ADVISORY_COOLDOWN_TURNS: usize = 4;
/// The one switch that turns the advisories off for a comparison run.
pub(super) const DISABLE_ENV: &str = "COMMANDAGENT_STAGNATION_ADVISORY";

/// Which count crossed its threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AdvisoryTrigger {
    NoEditTurnCap,
    ReadOnlyStreak,
}

impl AdvisoryTrigger {
    fn as_str(self) -> &'static str {
        match self {
            Self::NoEditTurnCap => "no_edit_turn_cap",
            Self::ReadOnlyStreak => "read_only_streak",
        }
    }
}

/// The session's tool-turn, read-only streak, and edit counts.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct StagnationAdvisory {
    tool_turns: usize,
    read_only_streak: usize,
    edit_count: usize,
    last_advisory_turn: usize,
    no_edit_cap_emitted: bool,
}

impl StagnationAdvisory {
    /// Count one returned tool result and return the advisory to append to it.
    ///
    /// `edited` is a successful `Write`/`Edit` or a path the registry
    /// committed. A read-only turn is any tool other than `Bash`, `Write`, and
    /// `Edit`; any `Bash` call and any edit reset the streak. An edit anywhere
    /// in the session disables both advisories. `suppress` keeps the counter
    /// up to date without emitting, so a batch whose existing read-only
    /// stagnation feedback already spoke does not get a second notice.
    pub(super) fn observe(
        &mut self,
        enabled: bool,
        tool: &str,
        edited: bool,
        suppress: bool,
        events_path: Option<&Path>,
    ) -> Option<String> {
        if !enabled {
            return None;
        }
        self.tool_turns = self.tool_turns.saturating_add(1);
        if edited {
            self.edit_count = self.edit_count.saturating_add(1);
            self.read_only_streak = 0;
        } else if tool == "Bash" {
            self.read_only_streak = 0;
        } else if !matches!(tool, "Write" | "Edit") {
            self.read_only_streak = self.read_only_streak.saturating_add(1);
        }
        if self.edit_count > 0 {
            return None;
        }
        let trigger = if !self.no_edit_cap_emitted && self.tool_turns >= NO_EDIT_TURN_CAP {
            AdvisoryTrigger::NoEditTurnCap
        } else if self.read_only_streak >= READ_ONLY_STREAK_CAP {
            AdvisoryTrigger::ReadOnlyStreak
        } else {
            return None;
        };
        if suppress
            || self.tool_turns.saturating_sub(self.last_advisory_turn) <= ADVISORY_COOLDOWN_TURNS
        {
            return None;
        }
        self.last_advisory_turn = self.tool_turns;
        if trigger == AdvisoryTrigger::NoEditTurnCap {
            self.no_edit_cap_emitted = true;
        }
        eval_events::emit(
            events_path,
            json!({
                "event": "stagnation_advisory",
                "trigger": trigger.as_str(),
                "tool_turns": self.tool_turns,
                "read_only_streak": self.read_only_streak,
                "edit_count": self.edit_count,
                "tool": tool,
            }),
        );
        Some(text(trigger, self.tool_turns, self.read_only_streak))
    }

    /// Append any advisory to `result` with one line break in between.
    pub(super) fn apply(
        &mut self,
        enabled: bool,
        tool: &str,
        edited: bool,
        suppress: bool,
        events_path: Option<&Path>,
        result: String,
    ) -> String {
        match self.observe(enabled, tool, edited, suppress, events_path) {
            Some(advisory) => format!("{result}\n{advisory}"),
            None => result,
        }
    }
}

/// The switch is read here once per run. The default is enabled; only the
/// exact `off` value disables it.
pub(super) fn enabled_from_env() -> bool {
    !std::env::var(DISABLE_ENV).is_ok_and(|value| value.trim().eq_ignore_ascii_case("off"))
}

/// Whether a batch's existing implement-step read-only stagnation feedback
/// owns this notice. It speaks when every tool in the batch is read-only and
/// the batch lands on one of its 3/5/7 stages; `feedback_level` is that
/// predicted state, so the two do not speak in the same batch.
pub(super) fn suppress_for_read_only_feedback(
    implement_step: bool,
    batch_all_read_only: bool,
    feedback_level: bool,
) -> bool {
    implement_step && batch_all_read_only && feedback_level
}

fn text(trigger: AdvisoryTrigger, tool_turns: usize, read_only_streak: usize) -> String {
    match trigger {
        AdvisoryTrigger::NoEditTurnCap => format!(
            "[CommandAgent Advisory] {tool_turns} tool turns elapsed with 0 source edits. \
             Stop broad exploration: form a concrete hypothesis, edit the target file, and run a \
             focused test."
        ),
        AdvisoryTrigger::ReadOnlyStreak => format!(
            "[CommandAgent Advisory] {read_only_streak} consecutive read-only turns with 0 source \
             edits. You likely have enough context to test a hypothesis: edit the target file or \
             run a targeted reproduction."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(advisory: &mut StagnationAdvisory) -> Option<String> {
        advisory.observe(true, "Read", false, false, None)
    }

    fn bash(advisory: &mut StagnationAdvisory) -> Option<String> {
        advisory.observe(true, "Bash", false, false, None)
    }

    #[test]
    fn no_edit_cap_fires_once_at_the_twenty_sixth_turn() {
        let mut advisory = StagnationAdvisory::default();
        for _ in 0..NO_EDIT_TURN_CAP - 1 {
            assert_eq!(bash(&mut advisory), None);
        }
        let text = bash(&mut advisory).expect("the 26th turn gives the no-edit advisory");
        assert_eq!(
            text,
            "[CommandAgent Advisory] 26 tool turns elapsed with 0 source edits. Stop broad \
             exploration: form a concrete hypothesis, edit the target file, and run a focused \
             test."
        );
        for _ in 0..5 {
            assert_eq!(bash(&mut advisory), None);
        }
    }

    #[test]
    fn read_only_streak_fires_at_fourteen_and_not_thirteen() {
        let mut advisory = StagnationAdvisory::default();
        for _ in 0..READ_ONLY_STREAK_CAP - 1 {
            assert_eq!(read(&mut advisory), None);
        }
        let text = read(&mut advisory).expect("the 14th read-only turn gives the advisory");
        assert_eq!(
            text,
            "[CommandAgent Advisory] 14 consecutive read-only turns with 0 source edits. You \
             likely have enough context to test a hypothesis: edit the target file or run a \
             targeted reproduction."
        );
    }

    #[test]
    fn a_bash_call_resets_the_read_only_streak() {
        // The caller passes `Bash` for both a successful and a failed command,
        // so one branch covers both outcomes.
        let mut advisory = StagnationAdvisory::default();
        for _ in 0..5 {
            assert_eq!(read(&mut advisory), None);
        }
        assert_eq!(bash(&mut advisory), None);
        for _ in 0..READ_ONLY_STREAK_CAP - 1 {
            assert_eq!(read(&mut advisory), None);
        }
        assert!(
            read(&mut advisory).is_some(),
            "the streak starts over after a Bash call"
        );
    }

    #[test]
    fn the_cooldown_holds_four_turns_and_the_first_four_turns_are_quiet() {
        let mut advisory = StagnationAdvisory::default();
        for turn in 1..=ADVISORY_COOLDOWN_TURNS {
            assert_eq!(read(&mut advisory), None, "turn {turn}");
        }
        for _ in 0..READ_ONLY_STREAK_CAP - ADVISORY_COOLDOWN_TURNS - 1 {
            assert_eq!(read(&mut advisory), None);
        }
        assert!(read(&mut advisory).is_some(), "the 14th turn fires");
        for _ in 0..ADVISORY_COOLDOWN_TURNS {
            assert_eq!(read(&mut advisory), None);
        }
        assert!(
            read(&mut advisory).is_some(),
            "the fifth turn after an advisory fires again"
        );
    }

    #[test]
    fn any_edit_disables_both_advisories() {
        let mut advisory = StagnationAdvisory::default();
        assert_eq!(
            advisory.observe(true, "Edit", true, false, None),
            None,
            "the edit itself gives nothing"
        );
        for _ in 0..NO_EDIT_TURN_CAP + READ_ONLY_STREAK_CAP {
            assert_eq!(bash(&mut advisory), None);
            assert_eq!(read(&mut advisory), None);
        }
    }

    #[test]
    fn disabled_counts_nothing_and_emits_nothing() {
        let mut advisory = StagnationAdvisory::default();
        for _ in 0..NO_EDIT_TURN_CAP + READ_ONLY_STREAK_CAP {
            assert_eq!(advisory.observe(false, "Read", false, false, None), None);
        }
        assert_eq!(advisory, StagnationAdvisory::default());
    }

    #[test]
    fn suppression_keeps_the_counts_without_emitting() {
        let mut advisory = StagnationAdvisory::default();
        for _ in 0..READ_ONLY_STREAK_CAP {
            assert_eq!(
                advisory.observe(true, "Read", false, true, None),
                None,
                "suppressed"
            );
        }
        assert_eq!(advisory.read_only_streak, READ_ONLY_STREAK_CAP);
        assert!(!advisory.no_edit_cap_emitted);
        assert_eq!(advisory.last_advisory_turn, 0);
        assert!(advisory.observe(true, "Read", false, false, None).is_some());
    }

    #[test]
    fn the_event_carries_the_trigger_and_counts() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut advisory = StagnationAdvisory::default();
        for _ in 0..READ_ONLY_STREAK_CAP {
            advisory.observe(true, "Grep", false, false, Some(&events));
        }
        let event = std::fs::read_to_string(events).unwrap();
        assert!(
            event.contains(r#""event":"stagnation_advisory""#),
            "{event}"
        );
        assert!(event.contains(r#""trigger":"read_only_streak""#), "{event}");
        assert!(event.contains(r#""tool_turns":14"#), "{event}");
        assert!(event.contains(r#""read_only_streak":14"#), "{event}");
        assert!(event.contains(r#""edit_count":0"#), "{event}");
        assert!(event.contains(r#""tool":"Grep""#), "{event}");
    }

    #[test]
    fn the_no_edit_cap_event_names_its_trigger() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut advisory = StagnationAdvisory::default();
        for _ in 0..NO_EDIT_TURN_CAP {
            advisory.observe(true, "Bash", false, false, Some(&events));
        }
        let event = std::fs::read_to_string(events).unwrap();
        assert!(event.contains(r#""trigger":"no_edit_turn_cap""#), "{event}");
        assert!(event.contains(r#""tool_turns":26"#), "{event}");
    }

    #[test]
    fn suppression_needs_an_implement_step_a_read_only_batch_and_a_stage() {
        assert!(!suppress_for_read_only_feedback(false, true, true));
        assert!(!suppress_for_read_only_feedback(true, false, true));
        assert!(!suppress_for_read_only_feedback(true, true, false));
        assert!(suppress_for_read_only_feedback(true, true, true));
    }
}
