//! Issue #1417: the two count-based stagnation advisories, independent of Kev.
//!
//! Kev's most frequent notices are pure count rules: 26 tool turns with no
//! source edit, and 14 consecutive read-only turns with no source edit. This
//! leaf counts them the same way. The batch-end decision uses the counts as
//! they stand after the whole batch, so a multi-call batch cannot shorten the
//! cooldown or let an earlier read-only threshold outrank the no-edit cap.
//!
//! The loop appends the text (with the header changed to `[CommandAgent
//! Advisory]`) to the batch's last non-refusal tool result, and only when the
//! existing implement-step read-only feedback did not speak in that batch. The
//! notices never stop the run and never change a stop reason, an exit code, or
//! a gate. When Kev is enabled, or `COMMANDAGENT_STAGNATION_ADVISORY=off`
//! turns them off for a comparison run, nothing is counted and nothing is
//! emitted. The environment is read once by [`enabled_from_env`]; the pure
//! decision takes the value so a test can exercise both without touching the
//! process environment.

use std::path::Path;

use serde_json::json;

use crate::eval_events;
use crate::state::ConversationMessage;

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
    shared_last_advisory: Option<usize>,
    no_edit_cap_emitted: bool,
    /// The last tool whose result was not a typed refusal in this batch.
    last_tool: Option<String>,
    /// Whether this batch contained an edit.
    batch_edited: bool,
}

impl StagnationAdvisory {
    /// Start a batch: forget the previous batch's last tool and edit flag. A
    /// batch that never delivers leaves the cooldown untouched, because it
    /// only starts in [`Self::deliver`].
    pub(super) fn begin_batch(&mut self) {
        self.last_tool = None;
        self.batch_edited = false;
    }

    /// Count one returned, non-refusal tool result.
    ///
    /// `edited` is a successful `Write`/`Edit` or a path the registry
    /// committed. A read-only turn is any tool other than `Bash`, `Write`, and
    /// `Edit`; any `Bash` call and any edit reset the streak. An edit anywhere
    /// in the session disables both advisories. The batch's last non-refusal
    /// tool is recorded for the event and the delivery target.
    pub(super) fn apply(&mut self, enabled: bool, tool: &str, edited: bool) {
        if !enabled {
            return;
        }
        self.tool_turns = self.tool_turns.saturating_add(1);
        if edited {
            self.edit_count = self.edit_count.saturating_add(1);
            self.read_only_streak = 0;
            self.batch_edited = true;
        } else if tool == "Bash" {
            self.read_only_streak = 0;
        } else if !matches!(tool, "Write" | "Edit") {
            self.read_only_streak = self.read_only_streak.saturating_add(1);
        }
        self.last_tool = Some(tool.to_string());
    }

    /// Decide with the counts as they stand after the batch, then emit the one
    /// event, start the cooldown, and return the text to append.
    ///
    /// The no-edit cap is checked before the read-only streak, so a batch that
    /// reaches both reports the cap with the current turn count. A batch with
    /// no non-refusal tool, or one with an edit, gives nothing.
    pub(super) fn deliver(&mut self, events_path: Option<&Path>) -> Option<String> {
        let tool = self.last_tool.clone()?;
        if self.edit_count > 0 || self.batch_edited {
            return None;
        }
        let trigger = if !self.no_edit_cap_emitted && self.tool_turns >= NO_EDIT_TURN_CAP {
            AdvisoryTrigger::NoEditTurnCap
        } else if self.read_only_streak >= READ_ONLY_STREAK_CAP {
            AdvisoryTrigger::ReadOnlyStreak
        } else {
            return None;
        };
        if !self.advisory_cooldown(false) {
            return None;
        }
        self.advisory_cooldown(true);
        self.shared_last_advisory = Some(self.tool_turns);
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

    /// Issue #1419: the cooldown shared with the repeat-failure guard. Returns
    /// whether an advisory may be given now; `start` restarts the shared
    /// cooldown at the current turn.
    pub(super) fn advisory_cooldown(&mut self, start: bool) -> bool {
        let allowed =
            self.tool_turns.saturating_sub(self.last_advisory_turn) > ADVISORY_COOLDOWN_TURNS;
        if start {
            self.last_advisory_turn = self.tool_turns;
        }
        allowed
    }

    fn shared_advisory_turn(&self, fallback_turn: usize) -> usize {
        if self.tool_turns > 0 {
            self.tool_turns
        } else {
            fallback_turn
        }
    }

    /// Issue #1419: whether the repeat-error advisory may be delivered now.
    /// Before any advisory has been given the cooldown does not apply;
    /// `fallback_turn` is the guard's own tool-turn count when the #1417
    /// advisories are off and `tool_turns` stays zero.
    pub(super) fn repeat_error_advisory_allowed(&self, fallback_turn: usize) -> bool {
        match self.shared_last_advisory {
            None => true,
            Some(last) => {
                self.shared_advisory_turn(fallback_turn)
                    .saturating_sub(last)
                    > ADVISORY_COOLDOWN_TURNS
            }
        }
    }

    /// Issue #1419: start the shared cooldown at the current turn.
    pub(super) fn start_shared_advisory_cooldown(&mut self, fallback_turn: usize) {
        let turn = self.shared_advisory_turn(fallback_turn);
        self.shared_last_advisory = Some(turn);
        if self.tool_turns > 0 {
            self.last_advisory_turn = turn;
        }
    }
}

/// The message the advisory may be appended to: the last tool result that is
/// not a typed refusal. A refusal-only batch, or a batch whose conversation was
/// replaced at a stage boundary, has no such message and delivers nothing.
pub(super) fn delivery_target_index(messages: &[ConversationMessage]) -> Option<usize> {
    messages
        .iter()
        .rposition(|message| message.role == "tool" && message.refusal.is_none())
}

/// The switch is read here once per run. `kev_enabled` is the Kev gate's own
/// answer; the default is enabled and only the exact `off` value disables it.
pub(super) fn enabled_from_env(kev_enabled: bool) -> bool {
    is_enabled(std::env::var(DISABLE_ENV).ok().as_deref(), kev_enabled)
}

/// Whether the advisories are enabled for a run. Kev speaks instead when it is
/// enabled, and the `off` value turns the comparison run's group off.
pub(super) fn is_enabled(env_value: Option<&str>, kev_enabled: bool) -> bool {
    !kev_enabled && !env_value.is_some_and(|value| value.trim().eq_ignore_ascii_case("off"))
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
    use crate::state::RefusalDiagnostic;

    /// One call in its own batch, as a single-call turn behaves.
    fn one(advisory: &mut StagnationAdvisory, tool: &str, edited: bool) -> Option<String> {
        advisory.begin_batch();
        advisory.apply(true, tool, edited);
        advisory.deliver(None)
    }

    fn read(advisory: &mut StagnationAdvisory) -> Option<String> {
        one(advisory, "Read", false)
    }

    fn bash(advisory: &mut StagnationAdvisory) -> Option<String> {
        one(advisory, "Bash", false)
    }

    fn refusal() -> ConversationMessage {
        ConversationMessage::tool_refusal(
            "Read",
            None::<String>,
            "refused",
            RefusalDiagnostic::new("stage", Vec::new()),
        )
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
    fn a_multi_call_batch_decides_and_cools_down_with_its_last_turn() {
        let mut advisory = StagnationAdvisory::default();
        for _ in 0..READ_ONLY_STREAK_CAP - 1 {
            assert_eq!(read(&mut advisory), None);
        }
        advisory.begin_batch();
        for _ in 0..5 {
            advisory.apply(true, "Read", false);
        }
        assert!(
            advisory
                .deliver(None)
                .is_some_and(|text| text.contains("18 consecutive read-only turns")),
            "the 14th through 18th turns in one batch give one advisory"
        );
        assert_eq!(advisory.last_advisory_turn, 18);
        for turn in 19..=22 {
            assert_eq!(read(&mut advisory), None, "turn {turn}");
        }
        assert!(read(&mut advisory).is_some(), "the 23rd turn fires");
    }

    #[test]
    fn a_read_then_bash_batch_gives_no_read_only_advisory() {
        let mut advisory = StagnationAdvisory::default();
        for _ in 0..READ_ONLY_STREAK_CAP - 1 {
            assert_eq!(read(&mut advisory), None);
        }
        advisory.begin_batch();
        advisory.apply(true, "Read", false);
        advisory.apply(true, "Bash", false);
        assert_eq!(advisory.deliver(None), None);
        assert_eq!(advisory.last_advisory_turn, 0);
    }

    #[test]
    fn the_no_edit_cap_outranks_the_read_only_streak_in_one_batch() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut advisory = StagnationAdvisory::default();
        for _ in 0..12 {
            assert_eq!(bash(&mut advisory), None);
        }
        advisory.begin_batch();
        for _ in 0..READ_ONLY_STREAK_CAP {
            advisory.apply(true, "Read", false);
        }
        let text = advisory
            .deliver(Some(&events))
            .expect("turn 26 gives the no-edit cap");
        assert!(text.contains("26 tool turns"), "{text}");
        assert!(!text.contains("consecutive read-only"), "{text}");
        let event = std::fs::read_to_string(events).unwrap();
        assert!(event.contains(r#""trigger":"no_edit_turn_cap""#), "{event}");
        assert!(event.contains(r#""tool_turns":26"#), "{event}");
        assert!(event.contains(r#""read_only_streak":14"#), "{event}");
    }

    #[test]
    fn the_no_edit_cap_outranks_a_batch_that_crosses_both_caps() {
        let mut advisory = StagnationAdvisory::default();
        for _ in 0..READ_ONLY_STREAK_CAP - 1 {
            assert_eq!(read(&mut advisory), None);
        }
        advisory.begin_batch();
        for _ in 0..READ_ONLY_STREAK_CAP - 1 {
            advisory.apply(true, "Read", false);
        }
        let text = advisory
            .deliver(None)
            .expect("turn 26 gives the no-edit cap");
        assert!(text.contains("26 tool turns"), "{text}");
        assert!(!text.contains("consecutive read-only"), "{text}");
    }

    #[test]
    fn a_batch_with_no_non_refusal_tool_delivers_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut advisory = StagnationAdvisory::default();
        for _ in 0..READ_ONLY_STREAK_CAP {
            advisory.apply(true, "Read", false);
        }
        assert_eq!(advisory.read_only_streak, READ_ONLY_STREAK_CAP);
        assert_eq!(advisory.last_tool.as_deref(), Some("Read"));
        advisory.begin_batch();
        assert_eq!(advisory.deliver(Some(&events)), None);
        assert!(
            std::fs::read_to_string(&events).is_err(),
            "a refusal-only batch emitted an event"
        );
        assert_eq!(advisory.last_advisory_turn, 0);

        advisory.begin_batch();
        advisory.apply(true, "Read", false);
        assert!(
            advisory.deliver(None).is_some(),
            "the same counts one call later do deliver"
        );
    }

    #[test]
    fn an_undelivered_batch_does_not_start_the_cooldown() {
        let mut advisory = StagnationAdvisory::default();
        for _ in 0..READ_ONLY_STREAK_CAP - 1 {
            assert_eq!(read(&mut advisory), None);
        }
        advisory.begin_batch();
        advisory.apply(true, "Read", false);
        // The batch ends without delivering, as a `continue` does.
        assert_eq!(advisory.last_advisory_turn, 0);
        advisory.begin_batch();
        advisory.apply(true, "Read", false);
        assert!(advisory.deliver(None).is_some());
    }

    #[test]
    fn any_edit_disables_both_advisories() {
        let mut advisory = StagnationAdvisory::default();
        assert_eq!(
            one(&mut advisory, "Edit", true),
            None,
            "the edit itself gives nothing"
        );
        for _ in 0..NO_EDIT_TURN_CAP + READ_ONLY_STREAK_CAP {
            assert_eq!(bash(&mut advisory), None);
            assert_eq!(read(&mut advisory), None);
        }
    }

    #[test]
    fn an_edit_in_the_batch_voids_the_advisory() {
        let mut advisory = StagnationAdvisory::default();
        for _ in 0..READ_ONLY_STREAK_CAP - 1 {
            assert_eq!(read(&mut advisory), None);
        }
        advisory.begin_batch();
        advisory.apply(true, "Read", false);
        advisory.apply(true, "Edit", true);
        assert_eq!(advisory.deliver(None), None);
    }

    #[test]
    fn disabled_counts_nothing_and_emits_nothing() {
        let mut advisory = StagnationAdvisory::default();
        for _ in 0..NO_EDIT_TURN_CAP + READ_ONLY_STREAK_CAP {
            advisory.begin_batch();
            advisory.apply(false, "Read", false);
            assert_eq!(advisory.deliver(None), None);
        }
        assert_eq!(advisory, StagnationAdvisory::default());
    }

    #[test]
    fn the_switch_and_kev_gate_decide_together() {
        for (env, kev, expected) in [
            (None, false, true),
            (Some("off"), false, false),
            (Some(" OFF "), false, false),
            (Some("on"), false, true),
            (Some(""), false, true),
            (None, true, false),
            (Some("on"), true, false),
        ] {
            assert_eq!(is_enabled(env, kev), expected, "env={env:?} kev={kev}");
        }
    }

    #[test]
    fn the_delivery_target_is_the_last_non_refusal_tool_message() {
        let mut messages = vec![
            ConversationMessage::user("go"),
            ConversationMessage::tool("Read", "first"),
            refusal(),
        ];
        assert_eq!(delivery_target_index(&messages), Some(1));
        messages.push(ConversationMessage::tool("Grep", "second"));
        assert_eq!(delivery_target_index(&messages), Some(3));
        assert_eq!(
            delivery_target_index(&[ConversationMessage::user("go")]),
            None
        );
        assert_eq!(delivery_target_index(&[refusal()]), None);
    }

    #[test]
    fn the_event_carries_the_trigger_and_counts() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let mut advisory = StagnationAdvisory::default();
        advisory.begin_batch();
        for _ in 0..READ_ONLY_STREAK_CAP {
            advisory.apply(true, "Grep", false);
        }
        advisory.deliver(Some(&events));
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
        advisory.begin_batch();
        for _ in 0..NO_EDIT_TURN_CAP {
            advisory.apply(true, "Bash", false);
        }
        advisory.deliver(Some(&events));
        let event = std::fs::read_to_string(events).unwrap();
        assert!(event.contains(r#""trigger":"no_edit_turn_cap""#), "{event}");
        assert!(event.contains(r#""tool_turns":26"#), "{event}");
    }
}
