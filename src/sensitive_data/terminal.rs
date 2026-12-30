//! Terminal-output redaction for Issue #1613.
//!
//! One entry reads every available catalog, unions their values without a
//! catalog-size cap, and replaces all matching spans in a single pass. Any
//! catalog that cannot be read (or was not built) makes the entry fail closed
//! with a fixed sentence.

use std::collections::BTreeSet;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use super::MIN_GENERIC_SECRET_LEN;
use super::redaction::scrub_values_once;

/// Fixed sentence printed in place of raw terminal text when redaction is not
/// available.
pub const TERMINAL_REDACTION_UNAVAILABLE: &str =
    "message withheld (terminal redaction unavailable)";

/// Result of the terminal redaction entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalRedaction {
    Redacted(String),
    Unavailable(String),
}

/// Whether an unavailable read may retry the registry lock briefly. Panic
/// hooks never wait; final-error and argument-error output may retry within a
/// bounded budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedactionMode {
    InPanic,
    FinalError,
}

/// Snapshot built by the startup credential code for `BASE`.
pub enum TerminalBaseSnapshot {
    Ready(Vec<String>),
    Failed {
        values: Vec<String>,
        reason: Option<String>,
    },
}

#[derive(Clone)]
struct BaseState {
    values: Vec<String>,
    failure: Option<BaseFailure>,
}

#[derive(Clone)]
enum BaseFailure {
    WithReason(String),
    WithoutReason,
}

static BASE: OnceLock<BaseState> = OnceLock::new();
static EXTRA: OnceLock<Vec<String>> = OnceLock::new();

pub fn install_terminal_base(snapshot: TerminalBaseSnapshot) {
    let state = match snapshot {
        TerminalBaseSnapshot::Ready(values) => BaseState {
            values,
            failure: None,
        },
        TerminalBaseSnapshot::Failed { values, reason } => BaseState {
            values,
            failure: Some(match reason {
                Some(reason) => BaseFailure::WithReason(reason),
                None => BaseFailure::WithoutReason,
            }),
        },
    };
    let _ = BASE.set(state);
}

pub fn install_terminal_extra_values(values: Vec<String>) {
    let _ = EXTRA.set(values);
}

#[derive(Clone)]
pub(crate) enum BaseOutcome {
    Values(Vec<String>),
    Failed {
        values: Vec<String>,
        reason: Option<String>,
    },
    NotBuilt,
}

#[derive(Clone)]
pub(crate) struct SourceSnapshot {
    pub(crate) current: Result<Vec<String>, ()>,
    pub(crate) staging: Result<Vec<String>, ()>,
    pub(crate) registry: Result<Vec<String>, ()>,
    pub(crate) base: BaseOutcome,
    pub(crate) extra: Result<Vec<String>, ()>,
}

fn build_sources(mode: RedactionMode) -> SourceSnapshot {
    #[cfg(test)]
    if let Some(snapshot) = test_sources() {
        return snapshot;
    }
    let deadline = match mode {
        RedactionMode::InPanic => None,
        RedactionMode::FinalError => Some(Instant::now() + Duration::from_millis(50)),
    };
    let base = match BASE.get() {
        Some(state) => match &state.failure {
            None => BaseOutcome::Values(state.values.clone()),
            Some(BaseFailure::WithReason(reason)) => BaseOutcome::Failed {
                values: state.values.clone(),
                reason: Some(reason.clone()),
            },
            Some(BaseFailure::WithoutReason) => BaseOutcome::Failed {
                values: state.values.clone(),
                reason: None,
            },
        },
        None => {
            #[cfg(test)]
            {
                BaseOutcome::Values(Vec::new())
            }
            #[cfg(not(test))]
            {
                BaseOutcome::NotBuilt
            }
        }
    };
    let extra = match EXTRA.get() {
        Some(values) => Ok(values.clone()),
        None => Ok(Vec::new()),
    };
    SourceSnapshot {
        current: super::try_terminal_current_values(),
        staging: super::config_staging::try_values(),
        registry: super::try_terminal_registry_values(deadline),
        base,
        extra,
    }
}

fn dedupe(values: Vec<String>) -> Vec<String> {
    let mut unique = BTreeSet::new();
    for value in values {
        if !value.is_empty() {
            unique.insert(value);
        }
    }
    unique.into_iter().collect()
}

fn unavailable_sentence(reason: Option<&str>, values: &[String]) -> String {
    let Some(reason) = reason else {
        return TERMINAL_REDACTION_UNAVAILABLE.to_string();
    };
    let unique = dedupe(values.to_vec());
    let reason = if unique.is_empty() {
        reason.to_string()
    } else {
        scrub_values_once(&unique, reason)
    };
    format!("message withheld (terminal redaction unavailable: {reason})")
}

fn argument_alias(value: &str) -> Option<String> {
    let (prefix, _) = value.split_once('=')?;
    (prefix.chars().count() >= MIN_GENERIC_SECRET_LEN).then(|| prefix.to_string())
}

fn add_argument_aliases(values: &mut Vec<String>) {
    let aliases = values
        .iter()
        .filter_map(|value| argument_alias(value))
        .collect::<Vec<_>>();
    values.extend(aliases);
}

fn redact_with_sources_mode(
    text: &str,
    sources: SourceSnapshot,
    argument_error: bool,
) -> TerminalRedaction {
    let mut values = Vec::new();
    let mut unavailable = false;
    let mut base_reason: Option<String> = None;

    match sources.current {
        Ok(source) => values.extend(source),
        Err(()) => unavailable = true,
    }
    match sources.staging {
        Ok(source) => values.extend(source),
        Err(()) => unavailable = true,
    }
    match sources.registry {
        Ok(source) => values.extend(source),
        Err(()) => unavailable = true,
    }
    match sources.extra {
        Ok(source) => values.extend(source),
        Err(()) => unavailable = true,
    }
    match sources.base {
        BaseOutcome::Values(source) => values.extend(source),
        BaseOutcome::Failed {
            values: source,
            reason,
        } => {
            values.extend(source);
            unavailable = true;
            base_reason = reason;
        }
        BaseOutcome::NotBuilt => unavailable = true,
    }
    if argument_error {
        add_argument_aliases(&mut values);
    }

    if unavailable {
        return TerminalRedaction::Unavailable(unavailable_sentence(
            base_reason.as_deref(),
            &values,
        ));
    }

    let unique = dedupe(values);
    if unique.is_empty() {
        return TerminalRedaction::Redacted(text.to_string());
    }
    TerminalRedaction::Redacted(scrub_values_once(&unique, text))
}

fn redact_with_sources(text: &str, sources: SourceSnapshot) -> TerminalRedaction {
    redact_with_sources_mode(text, sources, false)
}

/// Redact terminal output with every readable catalog, or fail closed.
pub fn redact_terminal_text(text: &str, mode: RedactionMode) -> TerminalRedaction {
    redact_with_sources(text, build_sources(mode))
}

/// Redact a clap argument-error message, also covering the value prefix before
/// its first `=` that clap may show.
pub fn redact_argument_error_text(text: &str) -> TerminalRedaction {
    redact_with_sources_mode(text, build_sources(RedactionMode::FinalError), true)
}

#[cfg(test)]
thread_local! {
    static TEST_SOURCES: std::cell::RefCell<Option<SourceSnapshot>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn test_sources() -> Option<SourceSnapshot> {
    TEST_SOURCES
        .try_with(|sources| match sources.try_borrow() {
            Ok(borrowed) => borrowed.clone(),
            Err(_) => None,
        })
        .ok()
        .flatten()
}

#[cfg(test)]
pub(crate) struct TestSourcesGuard {
    previous: Option<SourceSnapshot>,
}

#[cfg(test)]
pub(crate) fn redact_with_sources_for_test(
    text: &str,
    sources: SourceSnapshot,
) -> TerminalRedaction {
    redact_with_sources(text, sources)
}

#[cfg(test)]
pub(crate) fn install_test_sources(snapshot: SourceSnapshot) -> TestSourcesGuard {
    let previous = TEST_SOURCES
        .try_with(|sources| match sources.try_borrow_mut() {
            Ok(mut borrowed) => borrowed.replace(snapshot),
            Err(_) => None,
        })
        .ok()
        .flatten();
    TestSourcesGuard { previous }
}

#[cfg(test)]
impl Drop for TestSourcesGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        let _ = TEST_SOURCES.try_with(|sources| {
            if let Ok(mut borrowed) = sources.try_borrow_mut() {
                *borrowed = previous;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    const CANARY: &str = "H1613_TERMINAL_CANARY_8c4e";

    fn empty_sources() -> SourceSnapshot {
        SourceSnapshot {
            current: Ok(Vec::new()),
            staging: Ok(Vec::new()),
            registry: Ok(Vec::new()),
            base: BaseOutcome::Values(Vec::new()),
            extra: Ok(Vec::new()),
        }
    }

    #[test]
    fn combined_sources_redact_without_stopping_at_first_catalog() {
        let short = "H1613_SHORT_ALPHA_9981";
        let long = "H1613_SHORT_ALPHA_9981_SUFFIX";
        let mut sources = empty_sources();
        sources.current = Ok(Vec::new());
        sources.staging = Ok(vec![short.to_string()]);
        sources.registry = Ok(vec![long.to_string()]);
        let _guard = install_test_sources(sources);
        let redacted = redact_terminal_text(&format!("value {long}"), RedactionMode::FinalError);
        match redacted {
            TerminalRedaction::Redacted(text) => {
                assert_eq!(text, "value <redacted>");
                assert!(!text.contains("SUFFIX"));
            }
            TerminalRedaction::Unavailable(sentence) => {
                panic!("unexpected unavailable: {sentence}")
            }
        }

        let mut sources = empty_sources();
        sources.base = BaseOutcome::Values(vec![CANARY.to_string()]);
        let _guard = install_test_sources(sources);
        assert_eq!(
            redact_terminal_text(CANARY, RedactionMode::InPanic),
            TerminalRedaction::Redacted("<redacted>".to_string())
        );
    }

    #[test]
    fn more_than_1024_catalog_values_are_all_redacted() {
        let mut values = Vec::new();
        for index in 0..1100u32 {
            values.push(format!("H1613_VALUE_{index:04}_LONG"));
        }
        let mut sources = empty_sources();
        sources.current = Ok(values[..550].to_vec());
        sources.base = BaseOutcome::Values(values[550..].to_vec());
        let _guard = install_test_sources(sources);
        let text = values.join(" ");
        let result = redact_terminal_text(&text, RedactionMode::FinalError);
        match result {
            TerminalRedaction::Redacted(text) => {
                for value in &values {
                    assert!(!text.contains(value), "value survived redaction: {value}");
                }
                assert!(text.contains("<redacted>"));
            }
            TerminalRedaction::Unavailable(sentence) => {
                panic!("unexpected unavailable: {sentence}")
            }
        }
    }

    #[test]
    fn base_reserved_marker_value_is_redacted_with_collision_free_marker() {
        let reserved = "<redacted>";
        let mut sources = empty_sources();
        sources.base = BaseOutcome::Values(vec![reserved.to_string()]);
        let _guard = install_test_sources(sources);
        match redact_terminal_text(reserved, RedactionMode::FinalError) {
            TerminalRedaction::Redacted(text) => {
                assert_ne!(text, reserved);
                assert!(!text.contains(reserved));
                assert!(!text.is_empty());
            }
            TerminalRedaction::Unavailable(sentence) => {
                panic!("unexpected unavailable: {sentence}")
            }
        }
    }

    #[test]
    fn argument_error_entry_adds_equals_prefix_only_for_argument_mode() {
        let end = "Zk9QxLm4Rt7WvB2cQQ==";
        let middle = "Lm4Rt7Wv=B2cQQZk9Qx";
        let short_prefix = "abc=defgh";
        let mut sources = empty_sources();
        sources.base = BaseOutcome::Values(vec![
            end.to_string(),
            middle.to_string(),
            short_prefix.to_string(),
        ]);
        let _guard = install_test_sources(sources);
        let end_prefix = "Zk9QxLm4Rt7WvB2cQQ";
        let end_head = &end_prefix[..8];
        let middle_prefix = "Lm4Rt7Wv";
        let middle_head = &middle_prefix[..8];
        assert_eq!(
            redact_terminal_text(end_prefix, RedactionMode::FinalError),
            TerminalRedaction::Redacted(end_prefix.to_string())
        );
        assert_eq!(
            redact_terminal_text(middle_prefix, RedactionMode::FinalError),
            TerminalRedaction::Redacted(middle_prefix.to_string())
        );
        for (alias, head) in [(end_prefix, end_head), (middle_prefix, middle_head)] {
            match redact_argument_error_text(alias) {
                TerminalRedaction::Redacted(text) => {
                    assert_eq!(text, "<redacted>");
                    assert!(!text.contains(head));
                }
                TerminalRedaction::Unavailable(sentence) => {
                    panic!("unexpected unavailable: {sentence}")
                }
            }
        }
        assert_eq!(
            redact_argument_error_text("abc"),
            TerminalRedaction::Redacted("abc".to_string())
        );
    }

    #[test]
    fn no_credentials_returns_ordinary_text() {
        let _guard = install_test_sources(empty_sources());
        assert_eq!(
            redact_terminal_text("ordinary terminal text", RedactionMode::InPanic),
            TerminalRedaction::Redacted("ordinary terminal text".to_string())
        );
        assert_eq!(
            redact_terminal_text("ordinary final error", RedactionMode::FinalError),
            TerminalRedaction::Redacted("ordinary final error".to_string())
        );
    }

    #[test]
    fn cfg_test_unbuilt_base_is_read_as_empty_by_default() {
        assert!(
            BASE.get().is_none(),
            "test must not have installed the process base"
        );
        assert_eq!(
            redact_terminal_text("ordinary", RedactionMode::FinalError),
            TerminalRedaction::Redacted("ordinary".to_string())
        );
    }

    #[test]
    fn unavailable_sources_fail_closed_with_fixed_sentence() {
        let fixed = TERMINAL_REDACTION_UNAVAILABLE.to_string();
        for mutate in [
            |sources: &mut SourceSnapshot| sources.current = Err(()),
            |sources: &mut SourceSnapshot| sources.staging = Err(()),
            |sources: &mut SourceSnapshot| sources.registry = Err(()),
            |sources: &mut SourceSnapshot| sources.extra = Err(()),
            |sources: &mut SourceSnapshot| sources.base = BaseOutcome::NotBuilt,
            |sources: &mut SourceSnapshot| {
                sources.base = BaseOutcome::Failed {
                    values: Vec::new(),
                    reason: None,
                }
            },
        ] {
            let mut sources = empty_sources();
            mutate(&mut sources);
            let _guard = install_test_sources(sources);
            assert_eq!(
                redact_terminal_text(CANARY, RedactionMode::InPanic),
                TerminalRedaction::Unavailable(fixed.clone())
            );
        }
    }

    #[test]
    fn base_failure_reason_is_redacted_with_readable_catalogs() {
        let reason = format!("refused credentials file for {CANARY}");
        let mut sources = empty_sources();
        sources.current = Ok(vec![CANARY.to_string()]);
        sources.base = BaseOutcome::Failed {
            values: vec![CANARY.to_string()],
            reason: Some(reason),
        };
        let _guard = install_test_sources(sources);
        match redact_terminal_text("raw error text", RedactionMode::FinalError) {
            TerminalRedaction::Unavailable(sentence) => {
                assert!(sentence.starts_with("message withheld (terminal redaction unavailable: "));
                assert!(sentence.contains("refused credentials file"));
                assert!(!sentence.contains(CANARY), "{sentence}");
                assert!(!sentence.contains("raw error text"));
            }
            TerminalRedaction::Redacted(text) => panic!("unexpected redacted: {text}"),
        }
    }

    #[test]
    fn thread_local_destructor_calling_entry_fails_closed_without_abort() {
        static RESULT: std::sync::Mutex<Option<TerminalRedaction>> = std::sync::Mutex::new(None);
        thread_local! {
            static PROBE_TLS: Probe = const { Probe };
        }
        struct Probe;
        impl Drop for Probe {
            fn drop(&mut self) {
                let mut sources = empty_sources();
                sources.current = Err(());
                let result = redact_with_sources_for_test("ordinary", sources);
                *RESULT
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
            }
        }
        let handle = std::thread::spawn(|| {
            PROBE_TLS.try_with(|_| ()).ok();
        });
        handle.join().unwrap();
        let result = RESULT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        assert_eq!(
            result,
            Some(TerminalRedaction::Unavailable(
                TERMINAL_REDACTION_UNAVAILABLE.to_string()
            ))
        );
    }

    #[test]
    fn final_error_retries_registry_lock_but_panic_mode_does_not_wait() {
        let (ready_tx, ready_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let holder = std::thread::spawn(move || {
            crate::sensitive_data::with_registry_lock_for_test(|| {
                ready_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            });
        });
        ready_rx.recv().unwrap();
        let started = Instant::now();
        assert_eq!(
            redact_terminal_text("ordinary", RedactionMode::InPanic),
            TerminalRedaction::Unavailable(TERMINAL_REDACTION_UNAVAILABLE.to_string())
        );
        assert!(
            started.elapsed() < Duration::from_millis(25),
            "panic-mode lookup waited: {:?}",
            started.elapsed()
        );
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            release_tx.send(()).unwrap();
        });
        assert_eq!(
            redact_terminal_text("ordinary after lock", RedactionMode::FinalError),
            TerminalRedaction::Redacted("ordinary after lock".to_string())
        );
        holder.join().unwrap();
        releaser.join().unwrap();
    }
}
