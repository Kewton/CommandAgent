//! State and refusal helpers for starting a new request after an earlier run.
//!
//! The REPL starts the next request in a fresh boundary shell and fresh event
//! stream, keeping the previous run's shell by value. The shared boundary shell
//! entry points keep their state guards; this leaf only supplies typed refusal
//! messages (without internal state names) and the stream-boundary predicates.

use std::fmt;
use std::path::Path;

use serde_json::Value;

use super::BoundaryState;

/// Why Gate 1 could not start. The typed cause lets the REPL give correction
/// advice only when the request is the cause, and never prints boundary state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateOneStartRefusal {
    TypedUnknown,
    StateBusy,
    RunInProgress,
    SessionClosed,
}

impl GateOneStartRefusal {
    pub fn is_typed_unknown(self) -> bool {
        matches!(self, Self::TypedUnknown)
    }
}

impl fmt::Display for GateOneStartRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::TypedUnknown => "typed unknown route requires human correction before Gate 1",
            Self::StateBusy => "Gate 1 cannot start while another boundary step is active",
            Self::RunInProgress => {
                "Gate 1 cannot start while a run is in progress; wait for it to finish or interrupt it"
            }
            Self::SessionClosed => "this boundary session is closed; start a new session",
        })
    }
}

impl std::error::Error for GateOneStartRefusal {}

/// Whether the shared boundary shell entry points accept the current state.
pub fn shared_gate_one_allows(state: &BoundaryState) -> bool {
    matches!(
        state,
        BoundaryState::Collecting
            | BoundaryState::AwaitingConfirmation { .. }
            | BoundaryState::NeedsGateOne(_)
            | BoundaryState::UnmeasuredComplete(_)
    )
}

/// Refusal for the shared `begin_gate_one` entry points, if their guard rejects
/// the current state.
pub fn shared_gate_one_refusal(state: &BoundaryState) -> Option<GateOneStartRefusal> {
    if shared_gate_one_allows(state) {
        return None;
    }
    Some(match state {
        BoundaryState::Running { .. } | BoundaryState::DirectiveRunning { .. } => {
            GateOneStartRefusal::RunInProgress
        }
        BoundaryState::Closed => GateOneStartRefusal::SessionClosed,
        _ => GateOneStartRefusal::StateBusy,
    })
}

/// Refusal for a REPL plain-text request that tries to start while the shell is
/// in a state with no usable next step. Directive confirmation states are not
/// refused: the REPL starts a fresh shell and can return to the finished state.
pub fn repl_request_refusal(state: &BoundaryState) -> Option<GateOneStartRefusal> {
    match state {
        BoundaryState::Running { .. } | BoundaryState::DirectiveRunning { .. } => {
            Some(GateOneStartRefusal::RunInProgress)
        }
        BoundaryState::Closed => Some(GateOneStartRefusal::SessionClosed),
        BoundaryState::Confirmed(_) => Some(GateOneStartRefusal::StateBusy),
        _ => None,
    }
}

pub fn refusal_is_typed_unknown(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<GateOneStartRefusal>()
        .is_some_and(|refusal| refusal.is_typed_unknown())
}

/// Heading and user-facing message for a Gate 1 start refusal. Correction
/// advice is given only for a genuinely typed-unknown route.
pub fn refusal_output(error: &anyhow::Error) -> (&'static str, String) {
    if refusal_is_typed_unknown(error) {
        (
            "Route correction required",
            format!(
                "Route remains typed unknown; correct or clarify the request before Gate 1: {error}"
            ),
        )
    } else {
        (
            "Gate 1 request refused",
            format!("Gate 1 request refused: {error}"),
        )
    }
}

/// Starts a fresh run boundary whenever the current stream has any
/// `route_confirmed` event, independent of whether that run wrote a stop.
pub fn stream_has_confirmed_run(events_path: Option<&Path>) -> bool {
    let Some(path) = events_path else {
        return false;
    };
    crate::eval_events::event_reader::read_lenient(path)
        .iter()
        .any(|event| event_name(event) == Some("route_confirmed"))
}

fn event_name(event: &Value) -> Option<&str> {
    event.get("event").and_then(Value::as_str)
}

/// The run directory token used to keep a rotated run's artifact names apart
/// from the first run's. Falls back to a fixed token when the parent has no
/// usable name.
pub fn run_id_token(events_path: &Path) -> String {
    events_path
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .map(|name| {
            name.chars()
                .map(|ch| {
                    if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                        ch
                    } else {
                        '_'
                    }
                })
                .collect::<String>()
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "rotated".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusal_output_gives_correction_advice_only_for_typed_unknown() {
        let typed = anyhow::Error::new(GateOneStartRefusal::TypedUnknown);
        let (heading, message) = refusal_output(&typed);
        assert_eq!(heading, "Route correction required");
        assert!(message.contains("Route remains typed unknown"), "{message}");
        for busy in [
            GateOneStartRefusal::StateBusy,
            GateOneStartRefusal::RunInProgress,
            GateOneStartRefusal::SessionClosed,
        ] {
            let (heading, message) = refusal_output(&anyhow::Error::new(busy));
            assert_eq!(heading, "Gate 1 request refused");
            assert!(message.starts_with("Gate 1 request refused: "), "{message}");
            assert!(!message.contains("correct or clarify"), "{message}");
            for state_name in ["FailureReady", "AcceptanceReady", "card_hash:", "Running {"] {
                assert!(!message.contains(state_name), "{message}");
            }
        }
    }

    #[test]
    fn run_id_token_is_a_single_safe_path_component() {
        assert_eq!(
            run_id_token(Path::new("/w/.commandagent/runs/run-42/events.jsonl")),
            "run-42"
        );
        assert_eq!(
            run_id_token(Path::new("/w/.commandagent/runs/a b/events.jsonl")),
            "a_b"
        );
        assert_eq!(run_id_token(Path::new("events.jsonl")), "rotated");
    }
}
