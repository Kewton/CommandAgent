//! Session-owned protection and process-end closing of REPL event streams.
//!
//! Once the REPL rotates to a new run location, both the finished stream and the
//! rotated stream belong to this session's protected set. Protected streams are
//! never rewritten with workspace-wide data; at process end, every protected
//! stream whose last segment is still open is closed with the single table
//! implemented by [`action_for`]. The state lives in a thread-local slot scoped
//! to one CLI invocation so parallel tests cannot observe each other.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::config::Config;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NormalEnd {
    Exit,
    Eof,
    CtrlC,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EndKind {
    Exit,
    Eof,
    CtrlC,
    Error(String),
    Panic { location: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SegmentKind {
    Closed,
    NoStart,
    RouteConfirmed,
    TuiCommandStart,
    DirectiveContinuationStarted,
    RunStartOnly,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Action {
    Nothing,
    RunStop,
    TuiStop {
        status: crate::tui::slash::TuiTerminalStatus,
        reason: String,
    },
}

#[derive(Clone)]
struct RunRecord {
    config: Config,
    command: String,
    failure: Option<String>,
}

struct SessionExit {
    protected: BTreeSet<PathBuf>,
    runs: BTreeMap<PathBuf, RunRecord>,
    current: Option<PathBuf>,
    normal_end: Option<NormalEnd>,
}

thread_local! {
    static SESSION: RefCell<Option<SessionExit>> = const { RefCell::new(None) };
}

pub(crate) struct SessionScope {
    previous: Option<SessionExit>,
}

impl SessionScope {
    pub(crate) fn enter(config: &Config) -> Self {
        let next = SessionExit {
            protected: BTreeSet::new(),
            runs: BTreeMap::new(),
            current: config.eval_events_path.clone(),
            normal_end: None,
        };
        let previous = SESSION.with(|slot| slot.borrow_mut().replace(next));
        Self { previous }
    }
}

impl Drop for SessionScope {
    fn drop(&mut self) {
        SESSION.with(|slot| {
            *slot.borrow_mut() = self.previous.take();
        });
    }
}

fn with_session<R>(operation: impl FnOnce(&mut SessionExit) -> R) -> Option<R> {
    SESSION.with(|slot| {
        slot.try_borrow_mut()
            .ok()
            .and_then(|mut slot| slot.as_mut().map(operation))
    })
}

fn config_for_path(config: &Config, path: &Path) -> Config {
    let mut config = config.clone();
    config.eval_events_path = Some(path.to_path_buf());
    config
}

pub(crate) fn protect_rotation(
    old_path: Option<&Path>,
    old_config: &Config,
    new_path: &Path,
    new_config: &Config,
) {
    with_session(|session| {
        if let Some(old_path) = old_path {
            session.protected.insert(old_path.to_path_buf());
            session
                .runs
                .entry(old_path.to_path_buf())
                .or_insert_with(|| RunRecord {
                    config: config_for_path(old_config, old_path),
                    command: "/ultra-plan-run".to_string(),
                    failure: None,
                });
        }
        session.protected.insert(new_path.to_path_buf());
        session
            .runs
            .entry(new_path.to_path_buf())
            .or_insert_with(|| RunRecord {
                config: config_for_path(new_config, new_path),
                command: "/ultra-plan-run".to_string(),
                failure: None,
            });
        session.current = Some(new_path.to_path_buf());
    });
}

pub(crate) fn update_current(path: Option<&Path>) {
    with_session(|session| {
        session.current = path.map(Path::to_path_buf);
    });
}

pub(crate) fn current_events_path() -> Option<PathBuf> {
    with_session(|session| session.current.clone()).flatten()
}

pub(crate) fn record_dispatch_start(path: Option<&Path>, config: &Config, command: &str) {
    let Some(path) = path else {
        return;
    };
    with_session(|session| {
        let record = session
            .runs
            .entry(path.to_path_buf())
            .or_insert_with(|| RunRecord {
                config: config_for_path(config, path),
                command: String::new(),
                failure: None,
            });
        record.config = config_for_path(config, path);
        record.command = command.to_string();
        record.failure = None;
    });
}

pub(crate) fn record_dispatch_result(path: Option<&Path>, result: &anyhow::Result<String>) {
    let Some(path) = path else {
        return;
    };
    let failure = result.as_ref().err().map(ToString::to_string);
    with_session(|session| {
        if let Some(record) = session.runs.get_mut(path) {
            record.failure = failure;
        }
    });
}

pub(crate) fn record_normal_end(end: NormalEnd) {
    with_session(|session| {
        session.normal_end = Some(end);
    });
}

pub(crate) fn normal_end_or_exit() -> EndKind {
    match with_session(|session| session.normal_end).flatten() {
        Some(NormalEnd::Exit) | None => EndKind::Exit,
        Some(NormalEnd::Eof) => EndKind::Eof,
        Some(NormalEnd::CtrlC) => EndKind::CtrlC,
    }
}

pub(crate) fn is_protected_path(path: Option<&Path>) -> bool {
    let Some(path) = path else {
        return false;
    };
    SESSION.with(|slot| {
        slot.try_borrow()
            .ok()
            .and_then(|borrowed| {
                borrowed.as_ref().map(|session| {
                    session.protected.contains(path)
                        || path
                            .canonicalize()
                            .ok()
                            .is_some_and(|canonical| session.protected.contains(&canonical))
                })
            })
            .unwrap_or(false)
    })
}

pub(crate) fn has_protected_paths() -> bool {
    SESSION.with(|slot| {
        slot.try_borrow()
            .ok()
            .and_then(|borrowed| {
                borrowed
                    .as_ref()
                    .map(|session| !session.protected.is_empty())
            })
            .unwrap_or(false)
    })
}

pub(crate) fn reap_events_path(path: Option<&Path>) -> Option<PathBuf> {
    if is_protected_path(path) {
        None
    } else {
        path.map(Path::to_path_buf)
    }
}

pub(crate) fn finish_process(end: EndKind) {
    let entries: Vec<(PathBuf, RunRecord)> = with_session(|session| {
        session
            .protected
            .iter()
            .filter_map(|path| {
                session
                    .runs
                    .get(path)
                    .map(|run| (path.clone(), run.clone()))
            })
            .collect()
    })
    .unwrap_or_default();
    if entries.is_empty() {
        return;
    }
    if let Some(workspace_root) = entries
        .first()
        .map(|(_, run)| run.config.workspace_root.clone())
    {
        // Reap registered server children once for the workspace, never per
        // stream; a poisoned registry or a closed stderr must not stop the
        // stream closing below.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            crate::bounded_process::reap_registered_server_children_for_workspace(
                None,
                "run_stop",
                &workspace_root,
            );
        }));
    }
    for (path, run) in entries {
        let end = end.clone();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            finish_stream(&path, &run, &end);
        }));
        if result.is_err() {
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr().lock(),
                "warning: failed to close a protected run stream"
            );
        }
    }
}

fn finish_stream(path: &Path, run: &RunRecord, end: &EndKind) {
    #[cfg(test)]
    maybe_fail_test_stream(path);
    let events = crate::eval_events::event_reader::read_lenient(path);
    let segment = last_segment(&events);
    let action = action_for(segment, end, run.failure.as_deref());
    match action {
        Action::Nothing => {}
        Action::RunStop => {
            let config = config_for_path(&run.config, path);
            crate::write_run_stop_record_without_reap(&config, &Ok(()));
        }
        Action::TuiStop { status, reason } => {
            let config = config_for_path(&run.config, path);
            let result: anyhow::Result<String> = Err(anyhow::anyhow!(reason));
            let _ = crate::tui::slash::emit_tui_command_stop_with_status(
                &config,
                &run.command,
                &result,
                status,
                "process_exited",
                "not_applicable",
            );
        }
    }
}

fn last_segment(events: &[Value]) -> SegmentKind {
    let Some((start_index, start_event)) = events.iter().enumerate().rev().find(|(_, event)| {
        matches!(
            event.get("event").and_then(Value::as_str),
            Some(
                "run_start"
                    | "route_confirmed"
                    | "tui_command_start"
                    | "human_directive_continuation_started"
            )
        )
    }) else {
        return SegmentKind::NoStart;
    };
    let stop_after = events[start_index + 1..].iter().any(|event| {
        matches!(
            event.get("event").and_then(Value::as_str),
            Some("tui_command_stop" | "run_stop")
        )
    });
    if stop_after {
        return SegmentKind::Closed;
    }
    match start_event.get("event").and_then(Value::as_str) {
        Some("run_start") => SegmentKind::RunStartOnly,
        Some("route_confirmed") => SegmentKind::RouteConfirmed,
        Some("tui_command_start") => SegmentKind::TuiCommandStart,
        Some("human_directive_continuation_started") => SegmentKind::DirectiveContinuationStarted,
        _ => SegmentKind::NoStart,
    }
}

fn action_for(segment: SegmentKind, end: &EndKind, own_failure: Option<&str>) -> Action {
    match segment {
        SegmentKind::Closed | SegmentKind::NoStart => Action::Nothing,
        SegmentKind::RunStartOnly => Action::RunStop,
        SegmentKind::RouteConfirmed
        | SegmentKind::TuiCommandStart
        | SegmentKind::DirectiveContinuationStarted => {
            if let Some(reason) = own_failure {
                return Action::TuiStop {
                    status: crate::tui::slash::TuiTerminalStatus::Failed,
                    reason: reason.to_string(),
                };
            }
            match end {
                EndKind::Exit | EndKind::Eof | EndKind::CtrlC => Action::TuiStop {
                    status: crate::tui::slash::TuiTerminalStatus::Failed,
                    reason: "run ended before its stop was recorded".to_string(),
                },
                EndKind::Error(text) => Action::TuiStop {
                    status: crate::tui::slash::TuiTerminalStatus::Failed,
                    reason: text.clone(),
                },
                EndKind::Panic { location } => Action::TuiStop {
                    status: crate::tui::slash::TuiTerminalStatus::Aborted,
                    reason: format!("internal_panic at {location}"),
                },
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn test_protect_failure_and_command(
    path: &Path,
    config: &Config,
    command: &str,
    failure: Option<&str>,
) {
    with_session(|session| {
        session.protected.insert(path.to_path_buf());
        session.runs.insert(
            path.to_path_buf(),
            RunRecord {
                config: config_for_path(config, path),
                command: command.to_string(),
                failure: failure.map(str::to_string),
            },
        );
    });
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TestStreamFailure {
    Panic,
}

#[cfg(test)]
thread_local! {
    static TEST_STREAM_FAILURE: RefCell<Option<(PathBuf, TestStreamFailure)>> = const { RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_test_stream_failure(path: &Path, failure: TestStreamFailure) {
    TEST_STREAM_FAILURE.with(|slot| {
        *slot.borrow_mut() = Some((path.to_path_buf(), failure));
    });
}

#[cfg(test)]
fn maybe_fail_test_stream(path: &Path) {
    let failure = TEST_STREAM_FAILURE.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.as_ref().is_some_and(|(failed, _)| failed == path) {
            slot.take().map(|(_, failure)| failure)
        } else {
            None
        }
    });
    if matches!(failure, Some(TestStreamFailure::Panic)) {
        panic!("test stream close panic");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn config(root: &Path, events: &Path) -> Config {
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let workspace = workspace.canonicalize().unwrap();
        let mut config = Config::from_cli(crate::cli::Cli::parse_from([
            "commandagent",
            "--cwd",
            workspace.to_str().unwrap(),
            "--state-dir",
            root.join("state").to_str().unwrap(),
            "--provider",
            "ollama",
            "--model",
            "executor",
            "--planner-provider",
            "ollama",
            "--planner-model",
            "planner",
            "--no-preset",
        ]))
        .unwrap();
        config.eval_events_path = Some(events.to_path_buf());
        config
    }

    fn write_events(path: &Path, events: &[Value]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut text = String::new();
        for event in events {
            text.push_str(&serde_json::to_string(event).unwrap());
            text.push('\n');
        }
        std::fs::write(path, text).unwrap();
    }

    fn read_events(path: &Path) -> Vec<Value> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    fn latest_stop(path: &Path) -> Value {
        read_events(path)
            .into_iter()
            .rev()
            .find(|event| event["event"] == "tui_command_stop")
            .expect("tui_command_stop")
    }

    #[test]
    fn table_maps_every_segment_and_end_kind() {
        for end in [
            EndKind::Exit,
            EndKind::Eof,
            EndKind::CtrlC,
            EndKind::Error("boom".to_string()),
            EndKind::Panic {
                location: "src/x.rs:1:2".to_string(),
            },
        ] {
            assert_eq!(
                action_for(SegmentKind::Closed, &end, Some("ignored")),
                Action::Nothing
            );
            assert_eq!(
                action_for(SegmentKind::NoStart, &end, Some("ignored")),
                Action::Nothing
            );
            assert_eq!(
                action_for(SegmentKind::RunStartOnly, &end, None),
                Action::RunStop
            );
            for segment in [
                SegmentKind::RouteConfirmed,
                SegmentKind::TuiCommandStart,
                SegmentKind::DirectiveContinuationStarted,
            ] {
                let expected = match end {
                    EndKind::Exit | EndKind::Eof | EndKind::CtrlC => Action::TuiStop {
                        status: crate::tui::slash::TuiTerminalStatus::Failed,
                        reason: "run ended before its stop was recorded".to_string(),
                    },
                    EndKind::Error(ref text) => Action::TuiStop {
                        status: crate::tui::slash::TuiTerminalStatus::Failed,
                        reason: text.clone(),
                    },
                    EndKind::Panic { ref location } => Action::TuiStop {
                        status: crate::tui::slash::TuiTerminalStatus::Aborted,
                        reason: format!("internal_panic at {location}"),
                    },
                };
                assert_eq!(action_for(segment, &end, None), expected);
                assert_eq!(
                    action_for(segment, &end, Some("own reason")),
                    Action::TuiStop {
                        status: crate::tui::slash::TuiTerminalStatus::Failed,
                        reason: "own reason".to_string(),
                    }
                );
            }
        }
    }

    #[test]
    fn open_route_confirmed_closes_with_its_own_command_reason_and_process_status() {
        let temp = tempfile::tempdir().unwrap();
        let events = temp
            .path()
            .join("workspace/.commandagent/runs/run-2/events.jsonl");
        let config = config(temp.path(), &events);
        write_events(
            &events,
            &[serde_json::json!({"event": "route_confirmed", "profile": "ingest"})],
        );
        let _scope = SessionScope::enter(&config);
        test_protect_failure_and_command(
            &events,
            &config,
            "/ultra-plan-run --profile ingest second request",
            Some("second failed before start"),
        );
        finish_process(EndKind::Error("third run error".to_string()));
        let stop = latest_stop(&events);
        assert_eq!(stop["status"], "failed");
        assert_eq!(stop["failure_kind"], "tui_command_failed");
        assert_eq!(stop["stop_reason"], "second failed before start");
        assert_eq!(
            stop["command"],
            "/ultra-plan-run --profile ingest second request"
        );
        assert_eq!(stop["session_status"], "process_exited");
        assert_eq!(stop["repl_status"], "not_applicable");
        let text = std::fs::read_to_string(&events).unwrap();
        assert!(!text.contains("third run error"), "{text}");
    }

    #[test]
    fn closed_and_unconfirmed_streams_are_never_written() {
        let temp = tempfile::tempdir().unwrap();
        let closed = temp
            .path()
            .join("workspace/.commandagent/runs/closed/events.jsonl");
        let unconfirmed = temp
            .path()
            .join("workspace/.commandagent/runs/card/events.jsonl");
        let config = config(temp.path(), &closed);
        write_events(
            &closed,
            &[
                serde_json::json!({"event": "run_start"}),
                serde_json::json!({"event": "route_confirmed"}),
                serde_json::json!({"event": "tui_command_start"}),
                serde_json::json!({"event": "tui_command_stop", "ok": true}),
            ],
        );
        write_events(
            &unconfirmed,
            &[
                serde_json::json!({"event": "bash_sandbox_status"}),
                serde_json::json!({"event": "route_proposed"}),
            ],
        );
        let closed_bytes = std::fs::read(&closed).unwrap();
        let unconfirmed_bytes = std::fs::read(&unconfirmed).unwrap();
        let _scope = SessionScope::enter(&config);
        test_protect_failure_and_command(&closed, &config, "/x", None);
        test_protect_failure_and_command(&unconfirmed, &config, "/x", None);
        for end in [
            EndKind::Exit,
            EndKind::Eof,
            EndKind::CtrlC,
            EndKind::Error("x".to_string()),
            EndKind::Panic {
                location: "x.rs:1".to_string(),
            },
        ] {
            finish_process(end);
        }
        assert_eq!(std::fs::read(&closed).unwrap(), closed_bytes);
        assert_eq!(std::fs::read(&unconfirmed).unwrap(), unconfirmed_bytes);
    }

    #[test]
    fn reopened_run_start_closes_with_normal_ok_values_under_panic() {
        let temp = tempfile::tempdir().unwrap();
        let events = temp
            .path()
            .join("workspace/.commandagent/runs/reopen/events.jsonl");
        let config = config(temp.path(), &events);
        write_events(
            &events,
            &[
                serde_json::json!({"event": "run_start"}),
                serde_json::json!({"event": "route_confirmed"}),
                serde_json::json!({"event": "tui_command_start"}),
                serde_json::json!({"event": "tui_command_stop", "ok": true, "status": "completed"}),
                serde_json::json!({"event": "run_start"}),
            ],
        );
        let _scope = SessionScope::enter(&config);
        test_protect_failure_and_command(&events, &config, "/x", None);
        finish_process(EndKind::Panic {
            location: "src/panic.rs:9:1".to_string(),
        });
        let event = read_events(&events).pop().unwrap();
        assert_eq!(event["event"], "run_stop");
        assert_eq!(event["ok"], true);
        assert_eq!(event["session_status"], "process_exited");
        assert_eq!(event["repl_status"], "not_applicable");
        let text = std::fs::read_to_string(&events).unwrap();
        assert!(!text.contains("internal_panic"), "{text}");
        assert!(!text.contains("src/panic.rs:9:1"), "{text}");
        let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
        assert!(!summary.contains("internal_panic"), "{summary}");
    }

    #[test]
    fn directive_open_segment_closes_with_directive_command() {
        let temp = tempfile::tempdir().unwrap();
        let events = temp
            .path()
            .join("workspace/.commandagent/runs/directive/events.jsonl");
        let config = config(temp.path(), &events);
        write_events(
            &events,
            &[
                serde_json::json!({"event": "tui_command_stop", "ok": true}),
                serde_json::json!({"event": "human_directive_continuation_started"}),
            ],
        );
        let _scope = SessionScope::enter(&config);
        test_protect_failure_and_command(
            &events,
            &config,
            "/run-ultra-plan .commandagent/plans/recovery.yaml",
            Some("directive failed before command"),
        );
        finish_process(EndKind::Eof);
        let stop = latest_stop(&events);
        assert_eq!(stop["status"], "failed");
        assert_eq!(stop["stop_reason"], "directive failed before command");
        assert_eq!(
            stop["command"],
            "/run-ultra-plan .commandagent/plans/recovery.yaml"
        );
    }

    #[test]
    fn per_path_failure_reason_and_command_survive_a_third_run() {
        let temp = tempfile::tempdir().unwrap();
        let second = temp
            .path()
            .join("workspace/.commandagent/runs/second/events.jsonl");
        let third = temp
            .path()
            .join("workspace/.commandagent/runs/third/events.jsonl");
        let config = config(temp.path(), &second);
        write_events(
            &second,
            &[serde_json::json!({"event": "route_confirmed", "profile": "ingest"})],
        );
        write_events(
            &third,
            &[serde_json::json!({"event": "route_confirmed", "profile": "ingest"})],
        );
        let _scope = SessionScope::enter(&config);
        test_protect_failure_and_command(
            &second,
            &config,
            "/ultra-plan-run --profile ingest second run",
            Some("second reason only"),
        );
        test_protect_failure_and_command(
            &third,
            &config,
            "/ultra-plan-run --profile ingest third run",
            Some("third reason only"),
        );
        finish_process(EndKind::Panic {
            location: "src/third.rs:4:5".to_string(),
        });
        let second_stop = latest_stop(&second);
        assert_eq!(second_stop["stop_reason"], "second reason only");
        assert_eq!(
            second_stop["command"],
            "/ultra-plan-run --profile ingest second run"
        );
        let second_text = std::fs::read_to_string(&second).unwrap();
        assert!(!second_text.contains("third reason"), "{second_text}");
        assert!(!second_text.contains("src/third.rs"), "{second_text}");
        let third_stop = latest_stop(&third);
        assert_eq!(third_stop["stop_reason"], "third reason only");
        assert_eq!(
            third_stop["command"],
            "/ultra-plan-run --profile ingest third run"
        );
    }

    #[test]
    fn protected_summaries_use_own_changed_paths_and_never_git_status() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "--quiet"])
                .current_dir(&workspace)
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(workspace.join("unrelated-git-change.txt"), "x\n").unwrap();
        let events = workspace.join(".commandagent/runs/run-2/events.jsonl");
        let config = config(temp.path(), &events);
        let _scope = SessionScope::enter(&config);
        test_protect_failure_and_command(&events, &config, "/x", None);
        write_events(
            &events,
            &[serde_json::json!({
                "event": "plan_step_completed",
                "changed_paths": ["own-output.txt"],
            })],
        );
        let summary_path = events.parent().unwrap().join("summary.md");
        crate::eval_events::write_run_summary(Some(&events), "Status: completed");
        let summary = std::fs::read_to_string(&summary_path).unwrap();
        assert!(summary.contains("own-output.txt"), "{summary}");
        assert!(!summary.contains("unrelated-git-change.txt"), "{summary}");
        assert!(!summary.contains(".commandagent/runs"), "{summary}");

        write_events(
            &events,
            &[serde_json::json!({
                "event": "plan_step_completed",
                "changed_paths": [],
            })],
        );
        crate::eval_events::write_run_summary(Some(&events), "Status: completed");
        let summary = std::fs::read_to_string(&summary_path).unwrap();
        assert!(
            summary.contains("not recorded") || summary.contains("未記録"),
            "{summary}"
        );
        assert!(!summary.contains("Changed files: 0"), "{summary}");
        assert!(!summary.contains("Changed files: none"), "{summary}");

        let paths: Vec<String> = (1..=16).map(|i| format!("src/file-{i}.rs")).collect();
        write_events(
            &events,
            &[serde_json::json!({
                "event": "plan_step_completed",
                "changed_paths": paths,
                "changed_paths_truncated": true,
            })],
        );
        crate::eval_events::write_run_summary(Some(&events), "Status: completed");
        let summary = std::fs::read_to_string(&summary_path).unwrap();
        assert!(
            summary.contains("at least") || summary.contains("件以上"),
            "{summary}"
        );
    }

    #[test]
    fn unprotected_summary_keeps_todays_git_status_output() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "--quiet"])
                .current_dir(&workspace)
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(workspace.join("unrelated-git-change.txt"), "x\n").unwrap();
        let events = workspace.join(".commandagent/runs/run-1/events.jsonl");
        let config = config(temp.path(), &events);
        let _scope = SessionScope::enter(&config);
        write_events(
            &events,
            &[serde_json::json!({
                "event": "plan_step_completed",
                "changed_paths": ["own-output.txt"],
            })],
        );
        crate::eval_events::write_run_summary(Some(&events), "Status: completed");
        let summary = std::fs::read_to_string(events.parent().unwrap().join("summary.md")).unwrap();
        assert!(summary.contains("unrelated-git-change.txt"), "{summary}");
    }

    #[test]
    fn first_run_record_survives_rotation_under_second_panic_error_and_exit() {
        for (end, expected_second_status, expected_second_kind, expected_second_reason) in [
            (
                EndKind::Panic {
                    location: "src/second.rs:4:5".to_string(),
                },
                "aborted",
                "tui_command_aborted",
                "internal_panic at src/second.rs:4:5",
            ),
            (
                EndKind::Error("second process error".to_string()),
                "failed",
                "tui_command_failed",
                "second process error",
            ),
            (
                EndKind::Exit,
                "failed",
                "tui_command_failed",
                "run ended before its stop was recorded",
            ),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let workspace = temp.path().join("workspace");
            std::fs::create_dir_all(&workspace).unwrap();
            let first = workspace.join(".commandagent/runs/first/events.jsonl");
            let second = workspace.join(".commandagent/runs/second/events.jsonl");
            let config = config(temp.path(), &first);
            write_events(
                &first,
                &[serde_json::json!({"event": "route_confirmed", "profile": "python-cli"})],
            );
            write_events(
                &second,
                &[serde_json::json!({"event": "route_confirmed", "profile": "python-cli"})],
            );
            let _scope = SessionScope::enter(&config);
            record_dispatch_start(
                Some(&first),
                &config,
                "/ultra-plan-run --profile python-cli first request",
            );
            record_dispatch_result(
                Some(&first),
                &Err(anyhow::anyhow!("first failed before start")),
            );
            protect_rotation(Some(&first), &config, &second, &config);
            record_dispatch_start(
                Some(&second),
                &config,
                "/ultra-plan-run --profile python-cli second request",
            );
            finish_process(end);
            let first_stop = latest_stop(&first);
            assert_eq!(first_stop["status"], "failed");
            assert_eq!(first_stop["failure_kind"], "tui_command_failed");
            assert_eq!(first_stop["stop_reason"], "first failed before start");
            assert_eq!(
                first_stop["command"],
                "/ultra-plan-run --profile python-cli first request"
            );
            assert_eq!(first_stop["session_status"], "process_exited");
            assert_eq!(first_stop["repl_status"], "not_applicable");
            let first_text = std::fs::read_to_string(&first).unwrap();
            assert!(!first_text.contains("second"), "{first_text}");
            assert!(!first_text.contains("internal_panic"), "{first_text}");
            let second_stop = latest_stop(&second);
            assert_eq!(second_stop["status"], expected_second_status);
            assert_eq!(second_stop["failure_kind"], expected_second_kind);
            assert_eq!(second_stop["stop_reason"], expected_second_reason);
            assert_eq!(
                second_stop["command"],
                "/ultra-plan-run --profile python-cli second request"
            );
        }
    }

    #[test]
    fn three_runs_keep_their_own_reason_and_command() {
        for end in [
            EndKind::Panic {
                location: "src/third.rs:9:1".to_string(),
            },
            EndKind::Error("third process error".to_string()),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let workspace = temp.path().join("workspace");
            std::fs::create_dir_all(&workspace).unwrap();
            let first = workspace.join(".commandagent/runs/first/events.jsonl");
            let second = workspace.join(".commandagent/runs/second/events.jsonl");
            let third = workspace.join(".commandagent/runs/third/events.jsonl");
            let config = config(temp.path(), &first);
            for path in [&first, &second, &third] {
                write_events(
                    path,
                    &[serde_json::json!({"event": "route_confirmed", "profile": "python-cli"})],
                );
            }
            let _scope = SessionScope::enter(&config);
            let commands = [
                "/ultra-plan-run --profile python-cli first request",
                "/ultra-plan-run --profile python-cli second request",
                "/ultra-plan-run --profile python-cli third request",
            ];
            let reasons = [
                "first failed before start",
                "second failed before start",
                "third failed before start",
            ];
            record_dispatch_start(Some(&first), &config, commands[0]);
            record_dispatch_result(Some(&first), &Err(anyhow::anyhow!(reasons[0])));
            protect_rotation(Some(&first), &config, &second, &config);
            record_dispatch_start(Some(&second), &config, commands[1]);
            record_dispatch_result(Some(&second), &Err(anyhow::anyhow!(reasons[1])));
            protect_rotation(Some(&second), &config, &third, &config);
            record_dispatch_start(Some(&third), &config, commands[2]);
            record_dispatch_result(Some(&third), &Err(anyhow::anyhow!(reasons[2])));
            finish_process(end);
            for (index, (path, reason, command)) in [
                (&first, reasons[0], commands[0]),
                (&second, reasons[1], commands[1]),
                (&third, reasons[2], commands[2]),
            ]
            .into_iter()
            .enumerate()
            {
                let stop = latest_stop(path);
                assert_eq!(stop["status"], "failed", "run {index}: {stop}");
                assert_eq!(stop["failure_kind"], "tui_command_failed");
                assert_eq!(stop["stop_reason"], reason);
                assert_eq!(stop["command"], command);
                let text = std::fs::read_to_string(path).unwrap();
                for (other, other_reason) in reasons.iter().enumerate() {
                    if other != index {
                        assert!(
                            !text.contains(other_reason),
                            "run {index} contains run {other}'s reason: {text}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn recorded_dispatch_failures_are_per_path_across_third_error_and_panic() {
        for end in [
            EndKind::Error("third run process error".to_string()),
            EndKind::Panic {
                location: "src/third.rs:10:2".to_string(),
            },
        ] {
            let temp = tempfile::tempdir().unwrap();
            let workspace = temp.path().join("workspace");
            std::fs::create_dir_all(&workspace).unwrap();
            let second = workspace.join(".commandagent/runs/second/events.jsonl");
            let third = workspace.join(".commandagent/runs/third/events.jsonl");
            let config = config(temp.path(), &second);
            write_events(
                &second,
                &[serde_json::json!({"event": "route_confirmed", "profile": "python-cli"})],
            );
            write_events(
                &third,
                &[serde_json::json!({"event": "route_confirmed", "profile": "python-cli"})],
            );
            let _scope = SessionScope::enter(&config);
            protect_rotation(None, &config, &second, &config);
            record_dispatch_start(
                Some(&second),
                &config,
                "/ultra-plan-run --profile python-cli second request",
            );
            record_dispatch_result(
                Some(&second),
                &Err(anyhow::anyhow!("second failed before start")),
            );
            protect_rotation(Some(&second), &config, &third, &config);
            record_dispatch_start(
                Some(&third),
                &config,
                "/ultra-plan-run --profile python-cli third request",
            );
            record_dispatch_result(
                Some(&third),
                &Err(anyhow::anyhow!("third failed before start")),
            );
            finish_process(end);
            let second_stop = latest_stop(&second);
            assert_eq!(second_stop["status"], "failed");
            assert_eq!(second_stop["failure_kind"], "tui_command_failed");
            assert_eq!(second_stop["stop_reason"], "second failed before start");
            assert_eq!(
                second_stop["command"],
                "/ultra-plan-run --profile python-cli second request"
            );
            assert_eq!(second_stop["session_status"], "process_exited");
            assert_eq!(second_stop["repl_status"], "not_applicable");
            let second_text = std::fs::read_to_string(&second).unwrap();
            assert!(!second_text.contains("third"), "{second_text}");
            assert!(!second_text.contains("third.rs"), "{second_text}");
            let third_stop = latest_stop(&third);
            assert_eq!(third_stop["status"], "failed");
            assert_eq!(third_stop["stop_reason"], "third failed before start");
            assert_eq!(
                third_stop["command"],
                "/ultra-plan-run --profile python-cli third request"
            );
        }
    }

    #[test]
    fn dispatch_failure_before_sheet_error_wins_over_process_end_reason() {
        let temp = tempfile::tempdir().unwrap();
        let events = temp
            .path()
            .join("workspace/.commandagent/runs/sheet/events.jsonl");
        let config = config(temp.path(), &events);
        write_events(
            &events,
            &[serde_json::json!({"event": "route_confirmed", "profile": "python-cli"})],
        );
        let _scope = SessionScope::enter(&config);
        protect_rotation(None, &config, &events, &config);
        record_dispatch_start(
            Some(&events),
            &config,
            "/ultra-plan-run --profile python-cli sheet request",
        );
        record_dispatch_result(
            Some(&events),
            &Err(anyhow::anyhow!("dispatch failed before the sheet")),
        );
        // The sheet builder's `?` error is a process error end, but the run's own
        // recorded dispatch failure was captured before sheet building.
        finish_process(EndKind::Error("sheet persistence failed".to_string()));
        let stop = latest_stop(&events);
        assert_eq!(stop["status"], "failed");
        assert_eq!(stop["stop_reason"], "dispatch failed before the sheet");
        assert_eq!(
            stop["command"],
            "/ultra-plan-run --profile python-cli sheet request"
        );
        assert!(!stop.to_string().contains("sheet persistence failed"));
    }

    #[test]
    fn error_and_panic_close_open_segment_without_own_failure() {
        for (end, expected_status, expected_kind, expected_reason) in [
            (
                EndKind::Error("process failed hard".to_string()),
                "failed",
                "tui_command_failed",
                "process failed hard",
            ),
            (
                EndKind::Panic {
                    location: "src/p.rs:7:3".to_string(),
                },
                "aborted",
                "tui_command_aborted",
                "internal_panic at src/p.rs:7:3",
            ),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let events = temp
                .path()
                .join("workspace/.commandagent/runs/open/events.jsonl");
            let config = config(temp.path(), &events);
            write_events(
                &events,
                &[
                    serde_json::json!({"event": "route_confirmed", "profile": "python-cli"}),
                    serde_json::json!({"event": "tui_command_start"}),
                ],
            );
            let _scope = SessionScope::enter(&config);
            protect_rotation(None, &config, &events, &config);
            record_dispatch_start(
                Some(&events),
                &config,
                "/ultra-plan-run --profile python-cli open",
            );
            finish_process(end);
            let stop = latest_stop(&events);
            assert_eq!(stop["status"], expected_status);
            assert_eq!(stop["failure_kind"], expected_kind);
            assert_eq!(stop["stop_reason"], expected_reason);
            assert_eq!(stop["session_status"], "process_exited");
            assert_eq!(stop["repl_status"], "not_applicable");
            assert_eq!(stop["command"], "/ultra-plan-run --profile python-cli open");
        }
    }

    #[test]
    fn session_scope_is_thread_local_and_restores_previous_on_drop() {
        let temp = tempfile::tempdir().unwrap();
        let events = temp
            .path()
            .join("workspace/.commandagent/runs/thread/events.jsonl");
        let config = config(temp.path(), &events);
        write_events(&events, &[serde_json::json!({"event": "route_confirmed"})]);
        let bytes = std::fs::read(&events).unwrap();
        let scope = SessionScope::enter(&config);
        protect_rotation(None, &config, &events, &config);
        assert!(is_protected_path(Some(&events)));
        std::thread::scope(|threads| {
            threads.spawn(|| {
                assert!(!is_protected_path(Some(&events)));
                assert!(!has_protected_paths());
                finish_process(EndKind::Exit);
            });
        });
        assert_eq!(std::fs::read(&events).unwrap(), bytes);
        drop(scope);
        assert!(!is_protected_path(Some(&events)));
        assert!(!has_protected_paths());
    }

    #[test]
    fn protected_reap_keeps_child_termination_without_writing_stream() {
        let temp = tempfile::tempdir().unwrap();
        let events = temp
            .path()
            .join("workspace/.commandagent/runs/reap/events.jsonl");
        let config = config(temp.path(), &events);
        write_events(
            &events,
            &[
                serde_json::json!({"event": "tui_command_start"}),
                serde_json::json!({"event": "tui_command_stop", "ok": true}),
            ],
        );
        let bytes = std::fs::read(&events).unwrap();
        let _scope = SessionScope::enter(&config);
        test_protect_failure_and_command(&events, &config, "/x", None);
        let mut command = std::process::Command::new("sleep");
        command.arg("30");
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command.spawn().unwrap();
        crate::bounded_process::register_server_child(
            &child,
            "sleep 30",
            "test",
            Path::new(&config.workspace_root),
        );
        finish_process(EndKind::Exit);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "child was not stopped"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert!(!status.success(), "{status}");
        assert_eq!(std::fs::read(&events).unwrap(), bytes);
        assert!(
            !String::from_utf8_lossy(&bytes).contains("server_reaped"),
            "server_reaped was written to a protected stream"
        );
    }

    #[test]
    fn existing_slash_caller_keeps_event_fields_and_values() {
        let temp = tempfile::tempdir().unwrap();
        let events = temp
            .path()
            .join("workspace/.commandagent/runs/slash/events.jsonl");
        let config = config(temp.path(), &events);
        let result: anyhow::Result<String> = Err(anyhow::anyhow!("plain failure"));
        crate::tui::slash::emit_tui_command_stop_with_status(
            &config,
            "/ultra-plan-run --profile ingest request",
            &result,
            crate::tui::slash::TuiTerminalStatus::Failed,
            "repl_ready",
            "ready",
        );
        let stop = latest_stop(&events);
        assert_eq!(stop["event"], "tui_command_stop");
        assert_eq!(stop["lifecycle_stage"], "tui_command");
        assert_eq!(stop["command"], "/ultra-plan-run --profile ingest request");
        assert_eq!(stop["ok"], false);
        assert_eq!(stop["status"], "failed");
        assert_eq!(stop["failure_kind"], "tui_command_failed");
        assert_eq!(stop["stop_reason"], "plain failure");
        assert_eq!(stop["session_status"], "repl_ready");
        assert_eq!(stop["repl_status"], "ready");
        assert!(stop.get("profile").is_some());
        assert!(stop.get("effective_profile").is_some());
        assert!(stop.get("prompt_layout").is_some());
        assert!(stop.get("assurance_level").is_some());
        assert!(stop.get("release_gate_status").is_some());
        assert!(stop.get("time_profile").is_some());
        assert!(stop.get("time_profile_total_ms").is_some());
        assert!(stop.get("schema_version").is_some());
    }

    #[test]
    fn workflow_child_session_scope_isolates_records_and_restores_parent() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp
            .path()
            .join("workspace/.commandagent/runs/parent/events.jsonl");
        let child = temp
            .path()
            .join("workspace/.commandagent/runs/child/events.jsonl");
        let parent_config = config(temp.path(), &parent);
        let child_config = config(temp.path(), &child);
        write_events(&parent, &[serde_json::json!({"event": "run_start"})]);
        write_events(&child, &[serde_json::json!({"event": "run_start"})]);
        let child_before = std::fs::read(&child).unwrap();

        let _parent_scope = SessionScope::enter(&parent_config);
        test_protect_failure_and_command(&parent, &parent_config, "/parent", None);
        assert_eq!(current_events_path(), Some(parent.clone()));
        {
            let _child_scope = SessionScope::enter(&child_config);
            assert_eq!(current_events_path(), Some(child.clone()));
            assert!(!is_protected_path(Some(&child)));
            test_protect_failure_and_command(&child, &child_config, "/child", None);
            assert!(is_protected_path(Some(&child)));
            assert!(!is_protected_path(Some(&parent)));
        }
        assert_eq!(current_events_path(), Some(parent.clone()));
        assert!(is_protected_path(Some(&parent)));
        assert!(!is_protected_path(Some(&child)));

        finish_process(EndKind::Panic {
            location: "src/child.rs:7:1".to_string(),
        });
        let parent_events = read_events(&parent);
        assert_eq!(
            parent_events
                .iter()
                .filter(|event| event["event"] == "run_stop")
                .count(),
            1,
            "{parent_events:?}"
        );
        assert!(
            !parent_events
                .iter()
                .any(|event| { event.get("command").and_then(Value::as_str) == Some("/child") })
        );
        assert_eq!(std::fs::read(&child).unwrap(), child_before);
    }
}
