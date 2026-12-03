//! The deadline a streamed provider turn is waiting toward (Issue #1192).
//!
//! A streamed turn is bounded two ways: an idle (inter-chunk) deadline that only
//! advances when a chunk arrives, and a total wall-clock cap measured from the
//! start of the call. Before this leaf the call had one total deadline only.
//!
//! Which deadlines are in force depends on whether the turn streams and what is
//! configured. When nothing is configured (the default) [`Bounds`] is the single
//! total deadline the call always had, so the wait loop, its progress emission,
//! and its outcome are unchanged byte for byte. Only a streamed turn with a
//! configured deadline gets two bounds, and the leaf names which one fired so the
//! caller records it on the existing `timeout_source`.
//!
//! This module owns only that decision. It reads no provider message and emits
//! no event.

use std::time::Duration;

/// Which bound ended a streamed turn, for `timeout_source` and the event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeadlineKind {
    /// The single `chat_timeout_secs` cap, the pre-#1192 behavior.
    Chat,
    /// The idle (inter-chunk) deadline fired in a streamed turn.
    StreamIdle,
    /// The total cap of a streamed turn fired.
    StreamTotal,
}

impl DeadlineKind {
    /// The `timeout_source` value recorded when this bound fires, or `None` to
    /// keep the configured `chat_timeout_source` unchanged.
    pub fn timeout_source(self) -> Option<&'static str> {
        match self {
            Self::Chat => None,
            Self::StreamIdle => Some("stream_idle"),
            Self::StreamTotal => Some("stream_total"),
        }
    }
}

/// The bound that ended a streamed turn, with the seconds it reports. Carried
/// from `provider_call` to the loop on the existing outcome, so the executor's
/// `provider_turn_timeout` event and `loop_stop` name the deadline that actually
/// fired instead of reusing `chat_timeout_secs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fired {
    pub kind: DeadlineKind,
    pub secs: u64,
}

impl Fired {
    /// The `timeout_source` value for this bound, or `None` for the plain chat
    /// cap (which keeps the configured source, so an unset turn is unchanged).
    pub fn timeout_source(&self) -> Option<&'static str> {
        self.kind.timeout_source()
    }
}

/// The deadline accounting of one completed provider call, decided here so the
/// loop only wires the result in.
///
/// `timeout_cap_secs` is the whole-turn cap the loop compares the elapsed time
/// against: the stream total when a stream deadline is in force, else the
/// `chat_timeout_secs` cap. A streamed turn whose total exceeds the old chat cap
/// therefore keeps a success that ran past the old cap, while a non-streamed turn
/// and an unset turn keep the old single cap exactly. `fired` names the bound
/// that ended the call, for the executor's timeout event and `loop_stop`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settlement {
    pub timeout_cap_secs: u64,
    pub fired: Option<Fired>,
}

impl Settlement {
    /// The settlement for a call with no stream deadline in force: the plain
    /// `chat_timeout_secs` cap and no named bound.
    pub fn chat(chat_secs: u64) -> Self {
        Self {
            timeout_cap_secs: chat_secs,
            fired: None,
        }
    }
}

/// The bounds in force for one provider call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bounds {
    /// The total cap, measured from the start of the call.
    pub total: Duration,
    /// The idle deadline, measured from the last chunk (or from the start, before
    /// the first). `None` keeps the single `total` bound the call always had.
    pub idle: Option<Duration>,
    /// Whether `total` is an explicit `stream_total_timeout_secs` rather than the
    /// `chat_timeout_secs` fallback. Only an explicit stream total is reported as
    /// `stream_total`; the fallback keeps the chat source, so an unset total
    /// behaves exactly as before.
    total_is_explicit: bool,
}

impl Bounds {
    /// The bounds of a non-streamed turn, or of any turn whose stream deadlines
    /// are unset: the single total cap the call always had.
    pub fn chat(total: Duration) -> Self {
        Self {
            total,
            idle: None,
            total_is_explicit: false,
        }
    }

    /// The absolute instant (elapsed since the call started) the idle deadline
    /// fires, given the elapsed time at which the last chunk arrived. Before the
    /// first chunk, `last_chunk_at` is zero, so the idle deadline also bounds the
    /// wait for the first chunk.
    pub fn idle_deadline(&self, last_chunk_at: Duration) -> Option<Duration> {
        self.idle.map(|idle| last_chunk_at + idle)
    }

    /// The absolute instant the next bound fires: the nearer of the idle deadline
    /// and the total cap. With no idle deadline it is the total cap, exactly the
    /// deadline the wait loop always used.
    pub fn next_deadline(&self, last_chunk_at: Duration) -> Duration {
        match self.idle_deadline(last_chunk_at) {
            Some(idle) => idle.min(self.total),
            None => self.total,
        }
    }

    /// Which bound an elapsed time at or past its deadline ended.
    ///
    /// It is only meaningful at a deadline the loop reached via
    /// [`next_deadline`]; the nearer bound is the one that fired.
    pub fn kind_at(&self, elapsed: Duration, last_chunk_at: Duration) -> DeadlineKind {
        if elapsed >= self.total {
            return if self.total_is_explicit {
                DeadlineKind::StreamTotal
            } else {
                DeadlineKind::Chat
            };
        }
        match self.idle_deadline(last_chunk_at) {
            Some(idle) if elapsed >= idle => DeadlineKind::StreamIdle,
            Some(_) => DeadlineKind::StreamTotal,
            None => DeadlineKind::Chat,
        }
    }

    /// The seconds a bound reports in its message and event.
    pub fn secs_for(&self, kind: DeadlineKind, chat_secs: u64) -> u64 {
        match kind {
            DeadlineKind::Chat => chat_secs,
            DeadlineKind::StreamIdle => self.idle.unwrap_or_default().as_secs(),
            DeadlineKind::StreamTotal => self.total.as_secs(),
        }
    }

    /// Whether any stream deadline is in force for this call (a stream turn with
    /// at least one setting).
    pub fn stream_configured(&self) -> bool {
        self.idle.is_some() || self.total_is_explicit
    }

    /// The settlement for a call that did not end on a stream deadline.
    ///
    /// With no stream deadline in force this is exactly the plain chat cap, so
    /// the loop's elapsed fallback, events, and stop reason are unchanged. With
    /// one in force the loop compares the elapsed time against the stream total,
    /// so a producing stream past the old chat cap is not discarded.
    pub fn settlement(&self, chat_secs: u64) -> Settlement {
        if !self.stream_configured() {
            return Settlement::chat(chat_secs);
        }
        Settlement {
            timeout_cap_secs: self.total.as_secs(),
            fired: None,
        }
    }

    /// The settlement for a call the loop's `Deadline` step ended: `kind` and
    /// `secs` name the bound that fired, so the executor's timeout event and
    /// `loop_stop` carry it instead of reusing the chat cap.
    ///
    /// With no stream deadline in force the bound is the plain chat cap itself,
    /// so the settlement stays [`Settlement::chat`] and the existing event and
    /// stop reason are unchanged.
    pub fn fired_settlement(&self, chat_secs: u64, kind: DeadlineKind, secs: u64) -> Settlement {
        if !self.stream_configured() {
            return Settlement::chat(chat_secs);
        }
        Settlement {
            fired: Some(Fired { kind, secs }),
            ..self.settlement(chat_secs)
        }
    }
}

/// Issue #1192: the per-read HTTP bound of a streamed send.
///
/// The SSE transport's read timer must not cut a producing stream before the
/// caller's own wait loop does. When no stream deadline is set it is the call's
/// `chat_timeout_secs`, the pre-#1192 client exactly. When one is set it is the
/// effective total (the explicit total, else `chat_timeout_secs`), so the timer
/// only ends a stream that has been silent for the whole turn's own cap; the
/// wait loop still ends it at the nearer of the idle deadline and the total.
pub fn stream_read_deadline_secs(
    chat_secs: u64,
    idle_secs: Option<u64>,
    total_secs: Option<u64>,
) -> u64 {
    if idle_secs.is_none() && total_secs.is_none() {
        return chat_secs;
    }
    total_secs.unwrap_or(chat_secs)
}

/// The bounds of one provider call, from its streaming state and the resolved
/// settings.
///
/// `streamed` is whether this call carries a stream at all. A non-streamed turn
/// always keeps `chat_total` and no idle deadline, even when the settings are
/// present: the stream deadlines bound streamed turns only.
///
/// `idle_secs` and `total_secs` are the resolved settings; `None` means unset.
/// When the total is unset the total cap stays `chat_total`, so setting only the
/// idle deadline leaves the whole-turn cap where it was.
pub fn bounds_for(
    streamed: bool,
    chat_total: Duration,
    idle_secs: Option<u64>,
    total_secs: Option<u64>,
) -> Bounds {
    if !streamed {
        return Bounds::chat(chat_total);
    }
    let idle = idle_secs.map(Duration::from_secs);
    let total_is_explicit = total_secs.is_some();
    let total = total_secs.map(Duration::from_secs).unwrap_or(chat_total);
    Bounds {
        total,
        idle,
        total_is_explicit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(value: u64) -> Duration {
        Duration::from_secs(value)
    }

    #[test]
    fn a_non_streamed_turn_keeps_the_single_chat_cap_even_when_settings_are_set() {
        let bounds = bounds_for(false, secs(180), Some(5), Some(600));
        assert_eq!(bounds, Bounds::chat(secs(180)));
        assert_eq!(bounds.idle, None);
        assert_eq!(bounds.next_deadline(secs(50)), secs(180));
        assert_eq!(bounds.kind_at(secs(180), secs(50)), DeadlineKind::Chat);
        assert_eq!(DeadlineKind::Chat.timeout_source(), None);
        assert_eq!(bounds.secs_for(DeadlineKind::Chat, 180), 180);
    }

    #[test]
    fn an_unset_stream_turn_is_byte_identical_to_the_chat_cap() {
        let bounds = bounds_for(true, secs(180), None, None);
        assert_eq!(bounds, Bounds::chat(secs(180)));
        assert_eq!(bounds.next_deadline(secs(0)), secs(180));
        assert_eq!(bounds.next_deadline(secs(120)), secs(180));
        assert_eq!(bounds.kind_at(secs(180), secs(180)), DeadlineKind::Chat);
    }

    #[test]
    fn an_unset_total_keeps_the_chat_cap_while_the_idle_deadline_is_set() {
        let bounds = bounds_for(true, secs(180), Some(10), None);
        assert_eq!(bounds.total, secs(180));
        assert_eq!(bounds.idle, Some(secs(10)));
    }

    #[test]
    fn the_idle_deadline_fires_before_the_total_for_a_silent_stream() {
        let bounds = bounds_for(true, secs(180), Some(10), Some(600));
        // The last chunk arrived at 60s, so the idle deadline is 70s.
        assert_eq!(bounds.next_deadline(secs(60)), secs(70));
        assert_eq!(bounds.kind_at(secs(70), secs(60)), DeadlineKind::StreamIdle);
        assert_eq!(
            DeadlineKind::StreamIdle.timeout_source(),
            Some("stream_idle")
        );
        assert_eq!(bounds.secs_for(DeadlineKind::StreamIdle, 180), 10);
    }

    #[test]
    fn the_total_cap_fires_for_a_stream_that_keeps_producing() {
        let bounds = bounds_for(true, secs(180), Some(10), Some(600));
        // Chunks arrive every few seconds; at 600s the total is the nearer bound.
        assert_eq!(bounds.next_deadline(secs(598)), secs(600));
        assert_eq!(
            bounds.kind_at(secs(600), secs(598)),
            DeadlineKind::StreamTotal
        );
        assert_eq!(
            DeadlineKind::StreamTotal.timeout_source(),
            Some("stream_total")
        );
        assert_eq!(bounds.secs_for(DeadlineKind::StreamTotal, 180), 600);
    }

    #[test]
    fn the_idle_deadline_also_bounds_the_wait_for_the_first_chunk() {
        let bounds = bounds_for(true, secs(180), Some(10), Some(600));
        assert_eq!(bounds.next_deadline(Duration::ZERO), secs(10));
        assert_eq!(
            bounds.kind_at(secs(10), Duration::ZERO),
            DeadlineKind::StreamIdle
        );
    }

    #[test]
    fn an_explicit_total_without_an_idle_is_the_stream_total() {
        let bounds = bounds_for(true, secs(180), None, Some(400));
        assert_eq!(bounds.next_deadline(Duration::ZERO), secs(400));
        assert_eq!(
            bounds.kind_at(secs(400), Duration::ZERO),
            DeadlineKind::StreamTotal
        );
    }

    #[test]
    fn the_stream_read_deadline_is_the_chat_cap_when_nothing_is_set() {
        // The pre-#1192 client: identical bytes, test-visible through this value.
        assert_eq!(stream_read_deadline_secs(1, None, None), 1);
        assert_eq!(stream_read_deadline_secs(600, None, None), 600);
    }

    #[test]
    fn a_stream_deadline_raises_the_read_bound_to_the_effective_total() {
        // A stream whose chunks arrive every 2.4s must survive a 1s chat cap when
        // the stream's own bounds are 4s idle and 8s total.
        assert_eq!(stream_read_deadline_secs(1, Some(4), Some(8)), 8);
        // An idle-only setting keeps `chat_timeout_secs` as the total.
        assert_eq!(stream_read_deadline_secs(1, Some(4), None), 1);
        assert_eq!(stream_read_deadline_secs(5, None, Some(30)), 30);
    }

    #[test]
    fn a_settlement_without_a_stream_deadline_is_the_chat_cap() {
        let bounds = bounds_for(true, secs(180), None, None);
        let settlement = bounds.settlement(180);
        assert_eq!(settlement, Settlement::chat(180));
        assert_eq!(settlement.fired, None);
    }

    #[test]
    fn a_non_streamed_turn_keeps_the_chat_cap_even_with_a_larger_total() {
        let bounds = bounds_for(false, secs(8), Some(1), Some(30));
        let settlement = bounds.settlement(8);
        assert_eq!(settlement.timeout_cap_secs, 8);
        assert_eq!(settlement.fired, None);
    }

    #[test]
    fn a_configured_stream_turn_settles_on_its_total_cap() {
        let bounds = bounds_for(true, secs(8), Some(1), Some(30));
        let settlement = bounds.settlement(8);
        assert_eq!(settlement.timeout_cap_secs, 30);
        assert_eq!(settlement.fired, None);
    }

    #[test]
    fn an_unset_total_settles_on_the_chat_cap() {
        let bounds = bounds_for(true, secs(8), Some(1), None);
        let settlement = bounds.settlement(8);
        assert_eq!(settlement.timeout_cap_secs, 8);
    }

    #[test]
    fn a_fired_settlement_names_the_bound_for_the_executor_event() {
        let bounds = bounds_for(true, secs(8), Some(1), Some(8));
        let settlement = bounds.fired_settlement(8, DeadlineKind::StreamIdle, 1);
        assert_eq!(settlement.timeout_cap_secs, 8);
        // The event and stop reason name 1s and `stream_idle`, not 8s.
        let fired = settlement.fired.expect("a fired bound");
        assert_eq!(fired.kind, DeadlineKind::StreamIdle);
        assert_eq!(fired.secs, 1);
        assert_eq!(fired.timeout_source(), Some("stream_idle"));
    }

    #[test]
    fn an_unset_fired_settlement_stays_the_chat_cap() {
        let bounds = bounds_for(true, secs(8), None, None);
        let settlement = bounds.fired_settlement(8, DeadlineKind::Chat, 8);
        assert_eq!(settlement, Settlement::chat(8));
        assert_eq!(settlement.fired, None);
    }
}
