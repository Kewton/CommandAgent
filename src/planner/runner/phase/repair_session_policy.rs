//! Experimental opt-in choice of the repair session for the first repair turn
//! (Issue #1121).
//!
//! `COMMANDAGENT_REPAIR_SESSION_POLICY` selects whether the first step verify
//! repair and the first final acceptance repair reuse the bloated appended
//! session or start in a fresh compact one. Unset, empty, or `default` keeps
//! the current behavior identical. `compact_first` starts the first repair in
//! `SessionSnapshot::new()`. `compact_over_messages:<N>` does so only when the
//! current session already holds at least `N` messages. Only the first repair
//! turn is affected; later retries, limits, and fallbacks are unchanged.
//!
//! The value is read from the process environment at the run entry points and
//! again at the selection points. Any other value, invalid UTF-8, an empty
//! threshold, or a threshold that overflows fails configuration resolution
//! with one fixed message that never echoes the input.

use std::ffi::{OsStr, OsString};

use anyhow::{Result, bail};

#[cfg(not(test))]
const REPAIR_SESSION_POLICY_ENV: &str = "COMMANDAGENT_REPAIR_SESSION_POLICY";

const INVALID_POLICY_MESSAGE: &str = "invalid COMMANDAGENT_REPAIR_SESSION_POLICY: expected unset, empty, `default`, `compact_first`, or `compact_over_messages:<N>`";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RepairSessionPolicy {
    Default,
    CompactFirst,
    CompactOverMessages(usize),
}

/// Resolves the configured policy, failing honestly on an invalid value.
pub(crate) fn resolve_from_env() -> Result<RepairSessionPolicy> {
    parse(read_env().as_deref())
}

/// Parses one raw value. The error text never contains the value.
pub(crate) fn parse(value: Option<&OsStr>) -> Result<RepairSessionPolicy> {
    let Some(value) = value else {
        return Ok(RepairSessionPolicy::Default);
    };
    let Some(text) = value.to_str() else {
        bail!(INVALID_POLICY_MESSAGE);
    };
    match text {
        "" | "default" => Ok(RepairSessionPolicy::Default),
        "compact_first" => Ok(RepairSessionPolicy::CompactFirst),
        _ => match text.strip_prefix("compact_over_messages:") {
            Some(raw_threshold) => parse_threshold(raw_threshold),
            None => bail!(INVALID_POLICY_MESSAGE),
        },
    }
}

fn parse_threshold(raw_threshold: &str) -> Result<RepairSessionPolicy> {
    if raw_threshold.is_empty() || !raw_threshold.bytes().all(|byte| byte.is_ascii_digit()) {
        bail!(INVALID_POLICY_MESSAGE);
    }
    let threshold = raw_threshold
        .parse::<usize>()
        .map_err(|_| anyhow::anyhow!(INVALID_POLICY_MESSAGE))?;
    Ok(RepairSessionPolicy::CompactOverMessages(threshold))
}

impl RepairSessionPolicy {
    /// Whether the selection should start the repair in a compact fresh session.
    /// Only the first repair turn consults the policy.
    fn prefers_compact(self, first_repair: bool, session_message_count: usize) -> bool {
        match self {
            Self::Default => false,
            Self::CompactFirst => first_repair,
            Self::CompactOverMessages(threshold) => {
                first_repair && session_message_count >= threshold
            }
        }
    }
}

/// Whether the step verify repair at `attempt` starts in a compact session.
pub(crate) fn select_step_repair_session_compact(
    compile_repair_compact: bool,
    attempt: usize,
    session_message_count: usize,
) -> bool {
    compile_repair_compact || prefers_compact_from_env(attempt == 1, session_message_count)
}

/// Whether the final acceptance repair at `attempt` starts in a compact session.
pub(crate) fn select_final_acceptance_repair_session_compact(
    evidence_compact_retry: bool,
    attempt: usize,
    session_message_count: usize,
) -> bool {
    evidence_compact_retry || prefers_compact_from_env(attempt == 1, session_message_count)
}

fn prefers_compact_from_env(first_repair: bool, session_message_count: usize) -> bool {
    resolve_from_env()
        .is_ok_and(|policy| policy.prefers_compact(first_repair, session_message_count))
}

#[cfg(not(test))]
fn read_env() -> Option<OsString> {
    std::env::var_os(REPAIR_SESSION_POLICY_ENV)
}

#[cfg(test)]
thread_local! {
    /// Unit tests set the value per thread so a parallel test never sees it.
    static TEST_ENV: std::cell::RefCell<Option<OsString>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn read_env() -> Option<OsString> {
    TEST_ENV.with(|value| value.borrow().clone())
}

#[cfg(test)]
pub(crate) fn set_thread_policy_env(value: Option<&str>) {
    TEST_ENV.with(|cell| *cell.borrow_mut() = value.map(OsString::from));
}

/// Runs one step plan with `compact_first` and asserts the first repair turn
/// selected the compact session without taking the compile-only prompt path.
#[cfg(test)]
pub(crate) fn assert_first_step_repair_compact(
    client: &mut dyn crate::providers::ChatClient,
    plan: &crate::planner::step_plan::StepPlan,
    config: &crate::config::Config,
) {
    set_thread_policy_env(Some("compact_first"));
    let result = crate::planner::runner::run_step_plan(client, plan, config);
    set_thread_policy_env(None);
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|err| err.to_string())
    );
    let path = config
        .eval_events_path
        .as_deref()
        .expect("eval events path");
    let events = std::fs::read_to_string(path).expect("eval events readable");
    assert!(
        events.contains("\"repair_session_mode\":\"compact\""),
        "{events}"
    );
    assert!(
        events.contains("\"compile_reanchored_retry\":false"),
        "{events}"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(value: Option<&str>) -> RepairSessionPolicy {
        parse(value.map(OsStr::new)).unwrap()
    }

    #[test]
    fn unset_empty_and_default_keep_the_existing_behavior() {
        assert_eq!(parse(None).unwrap(), RepairSessionPolicy::Default);
        assert_eq!(policy(Some("")), RepairSessionPolicy::Default);
        assert_eq!(policy(Some("default")), RepairSessionPolicy::Default);
    }

    #[test]
    fn explicit_policies_parse_to_their_typed_form() {
        assert_eq!(
            policy(Some("compact_first")),
            RepairSessionPolicy::CompactFirst
        );
        assert_eq!(
            policy(Some("compact_over_messages:5")),
            RepairSessionPolicy::CompactOverMessages(5)
        );
    }

    #[test]
    fn compact_first_only_prefers_compact_on_the_first_repair() {
        let policy = RepairSessionPolicy::CompactFirst;
        assert!(policy.prefers_compact(true, 0));
        assert!(!policy.prefers_compact(false, 100));
    }

    #[test]
    fn compact_over_messages_switches_exactly_at_the_threshold() {
        let policy = RepairSessionPolicy::CompactOverMessages(5);
        assert!(!policy.prefers_compact(true, 4));
        assert!(policy.prefers_compact(true, 5));
        assert!(policy.prefers_compact(true, 6));
        assert!(!policy.prefers_compact(false, 6));
    }

    #[test]
    fn invalid_values_are_rejected_with_a_fixed_message_that_hides_the_input() {
        for value in [
            "compact",
            "compact_over_messages:",
            "compact_over_messages:abc",
            "compact_over_messages:-1",
            "compact_over_messages:1.5",
            "compact_over_messages: 5",
            " compact_first",
            "compact_over_messages:99999999999999999999999999999",
        ] {
            let error = parse(Some(OsStr::new(value))).unwrap_err().to_string();
            assert_eq!(error, INVALID_POLICY_MESSAGE, "{value}");
        }
    }

    #[test]
    #[cfg(unix)]
    fn invalid_utf8_is_rejected_without_echoing_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let error = parse(Some(OsStr::from_bytes(b"\xff\xfe"))).unwrap_err();
        assert_eq!(error.to_string(), INVALID_POLICY_MESSAGE);
    }

    #[test]
    fn resolve_from_env_reads_the_thread_value_exactly() {
        set_thread_policy_env(None);
        assert_eq!(resolve_from_env().unwrap(), RepairSessionPolicy::Default);
        set_thread_policy_env(Some("compact_first"));
        assert_eq!(
            resolve_from_env().unwrap(),
            RepairSessionPolicy::CompactFirst
        );
        set_thread_policy_env(Some("bogus"));
        assert_eq!(
            resolve_from_env().unwrap_err().to_string(),
            INVALID_POLICY_MESSAGE
        );
        set_thread_policy_env(None);
    }

    #[test]
    fn step_repair_selection_keeps_the_compile_fallback_and_applies_policy_first() {
        set_thread_policy_env(None);
        assert!(select_step_repair_session_compact(true, 2, 0));
        assert!(!select_step_repair_session_compact(false, 2, 100));
        set_thread_policy_env(Some("compact_first"));
        assert!(select_step_repair_session_compact(false, 1, 0));
        assert!(!select_step_repair_session_compact(false, 2, 0));
        set_thread_policy_env(None);
    }

    #[test]
    fn final_acceptance_selection_keeps_evidence_compact_and_applies_policy_first() {
        set_thread_policy_env(None);
        assert!(select_final_acceptance_repair_session_compact(true, 2, 0));
        assert!(!select_final_acceptance_repair_session_compact(
            false, 2, 100
        ));
        set_thread_policy_env(Some("compact_over_messages:3"));
        assert!(!select_final_acceptance_repair_session_compact(false, 1, 2));
        assert!(select_final_acceptance_repair_session_compact(false, 1, 3));
        set_thread_policy_env(None);
    }
}
