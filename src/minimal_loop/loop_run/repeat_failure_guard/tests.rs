use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::super::post_edit_wrap_up::FailureClass;
use super::super::stagnation_advisory::StagnationAdvisory;
use super::*;
use crate::providers::{AssistantReply, ChatClient};
use crate::state::ToolCall;
use crate::tools::registry::ToolSpec;
use crate::tui::NOOP_UI;

const CORPUS_FIXTURE: &str = include_str!(
    "../../../../tests/corpus/apps/issue1419-repeat-failure-guard/fixtures/events.jsonl"
);
const CORPUS_MANIFEST: &str = include_str!(
    "../../../../tests/corpus/apps/issue1419-repeat-failure-guard/source-manifest.json"
);

fn bash(command: &str) -> ToolCall {
    ToolCall::new("Bash", json!({ "command": command }))
}

fn read_call() -> ToolCall {
    ToolCall::new("Read", json!({ "path": "notes.txt" }))
}

fn grep_call() -> ToolCall {
    ToolCall::new("Grep", json!({ "pattern": "needle" }))
}

fn glob_call() -> ToolCall {
    ToolCall::new("Glob", json!({ "pattern": "*.txt" }))
}

fn plain_failure() -> String {
    "outcome: CommandFailed\nstatus: exit status: 1\nelapsed_ms: 1\nsummary: command did not succeed: cmd\nstdout:\n\nstderr:\n".to_string()
}

fn env_failure() -> String {
    "outcome: CommandFailed\nstatus: exit status: 127\nelapsed_ms: 1\nsummary: command not found\nstdout:\n\nstderr:\nsh: pytest: command not found\n".to_string()
}

fn signature_failure(stderr: &str) -> String {
    format!(
        "outcome: CommandFailed\nstatus: exit status: 1\nelapsed_ms: 1\nsummary: failed run\nstdout:\n\nstderr:\n{stderr}\n"
    )
}

fn success_result() -> String {
    "outcome: Success\nstatus: exit status: 0\nelapsed_ms: 1\nsummary: ok\nstdout:\n\nstderr:\n"
        .to_string()
}

fn guard_events_path(root: &Path) -> PathBuf {
    root.join(".cache/events.jsonl")
}

fn guard_at(root: &Path) -> RepeatFailureGuard {
    let events = guard_events_path(root);
    RepeatFailureGuard::with_paths(root, Some(&events))
}

fn ready_advisory() -> StagnationAdvisory {
    let mut advisory = StagnationAdvisory::default();
    for _ in 0..8 {
        advisory.apply(true, "Read", false);
    }
    advisory
}

fn drive_raw(
    guard: &mut RepeatFailureGuard,
    advisory: &mut StagnationAdvisory,
    command: &str,
    result: String,
    turn: usize,
) -> (Option<BlockedRepeat>, String) {
    let call = bash(command);
    let blocked = guard.before(true, &call, false, turn);
    if blocked.is_some() {
        return (blocked, String::new());
    }
    let result = guard.after(true, &call, result, advisory);
    (blocked, result)
}

fn drive(
    guard: &mut RepeatFailureGuard,
    advisory: &mut StagnationAdvisory,
    command: &str,
    result: String,
    turn: usize,
) -> (Option<&'static str>, String) {
    let (blocked, result) = drive_raw(guard, advisory, command, result, turn);
    (blocked.map(|blocked| blocked.message), result)
}

fn events_at(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn git(root: &Path, arguments: &[&str]) {
    super::super::workspace_progress::git_for_test(root, arguments);
}

fn init_repo(root: &Path) {
    git(root, &["init", "-q"]);
    std::fs::write(root.join("tracked.txt"), "before\n").unwrap();
    git(root, &["add", "-A"]);
    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    );
}

#[test]
fn snapshot_reset_table_matches_the_spec() {
    let a = Some(BTreeMap::from([("f".to_string(), "1".to_string())]));
    let b = Some(BTreeMap::from([("f".to_string(), "2".to_string())]));
    assert!(snapshot_reset(&a, &b));
    assert!(!snapshot_reset(&a, &a));
    assert!(snapshot_reset(&a, &None));
    assert!(snapshot_reset(&None, &a));
    assert!(!snapshot_reset(&None, &None));
}

#[test]
fn non_git_same_failure_notices_then_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let events = guard_events_path(dir.path());
    let mut guard = guard_at(dir.path());
    let mut advisory = ready_advisory();
    let (blocked, result) = drive(&mut guard, &mut advisory, "false", plain_failure(), 0);
    assert_eq!(blocked, None);
    assert!(!result.contains(NOTICE_MESSAGE));
    let (blocked, result) = drive(&mut guard, &mut advisory, "false", plain_failure(), 1);
    assert_eq!(blocked, None);
    assert!(result.ends_with(NOTICE_MESSAGE), "{result}");
    let (blocked, _) = drive(&mut guard, &mut advisory, "false", plain_failure(), 2);
    assert_eq!(blocked, Some(BLOCK_MESSAGE));
    let values = events_at(&events);
    assert_eq!(values.len(), 2, "{values:?}");
    assert_eq!(values[0]["stage"], "notice");
    assert_eq!(values[0]["strike"], 1);
    assert_eq!(values[1]["stage"], "blocked");
    assert_eq!(values[1]["strike"], 2);
}

#[test]
fn missing_environment_failures_use_the_environment_messages_and_classification() {
    for wording in [BLOCK_MESSAGE_ENV, NOTICE_MESSAGE_ENV] {
        for forbidden in [
            "host environment is missing",
            "Fix the root cause",
            "does not complete the run",
        ] {
            assert!(!wording.contains(forbidden), "{wording}");
        }
    }
    assert!(BLOCK_MESSAGE_ENV.contains("Do not claim the check passed."));

    let dir = tempfile::tempdir().unwrap();
    let events = guard_events_path(dir.path());
    let mut guard = guard_at(dir.path());
    let mut advisory = ready_advisory();
    let (blocked, _) = drive_raw(&mut guard, &mut advisory, "cmd", env_failure(), 0);
    assert_eq!(blocked, None);
    assert_eq!(guard.history[0].class, FailureClass::MissingEnvironment);
    let (blocked, result) = drive_raw(&mut guard, &mut advisory, "cmd", env_failure(), 1);
    assert_eq!(blocked, None);
    assert!(result.ends_with(NOTICE_MESSAGE_ENV), "{result}");
    let (blocked, _) = drive_raw(&mut guard, &mut advisory, "cmd", env_failure(), 2);
    assert_eq!(
        blocked,
        Some(BlockedRepeat {
            message: BLOCK_MESSAGE_ENV,
            class: FailureClass::MissingEnvironment,
        })
    );
    let values = events_at(&events);
    assert_eq!(values.len(), 2, "{values:?}");
    for value in &values {
        assert_eq!(value["classification"], "missing_environment", "{value}");
    }
}

#[test]
fn notice_when_the_second_attempt_is_not_a_failure_uses_the_entry_class() {
    let dir = tempfile::tempdir().unwrap();
    let events = guard_events_path(dir.path());
    let mut guard = guard_at(dir.path());
    let mut advisory = ready_advisory();
    let (blocked, _) = drive_raw(&mut guard, &mut advisory, "cmd", env_failure(), 0);
    assert_eq!(blocked, None);
    let (blocked, result) = drive_raw(&mut guard, &mut advisory, "cmd", success_result(), 1);
    assert_eq!(blocked, None);
    assert!(result.ends_with(NOTICE_MESSAGE_ENV), "{result}");
    let values = events_at(&events);
    assert_eq!(values.len(), 1, "{values:?}");
    assert_eq!(values[0]["classification"], "missing_environment");
}

#[test]
fn empty_stderr_code_failure_does_not_overwrite_missing_environment() {
    let empty_exit_127 = "outcome: CommandFailed\nstatus: exit status: 127\nelapsed_ms: 1\n\
summary: command did not succeed: cmd\nstdout:\n\nstderr:\n";
    assert_eq!(
        FailureClass::from_formatted(empty_exit_127),
        FailureClass::MissingEnvironment
    );
    let empty_code_failure = "outcome: CommandFailed\nstatus: exit status: 1\nelapsed_ms: 1\n\
summary: failed run\nstdout:\n\nstderr:\n";
    assert_eq!(
        FailureClass::from_formatted(empty_code_failure),
        FailureClass::CodeFailure
    );
    let dir = tempfile::tempdir().unwrap();
    let mut guard = guard_at(dir.path());
    let mut advisory = ready_advisory();
    let (blocked, _) = drive_raw(&mut guard, &mut advisory, "cmd", env_failure(), 0);
    assert_eq!(blocked, None);
    assert_eq!(guard.history[0].class, FailureClass::MissingEnvironment);
    let (blocked, result) = drive_raw(
        &mut guard,
        &mut advisory,
        "cmd",
        empty_code_failure.to_string(),
        1,
    );
    assert_eq!(blocked, None);
    assert!(result.ends_with(NOTICE_MESSAGE), "{result}");
    assert_eq!(guard.history[0].class, FailureClass::MissingEnvironment);
    let (blocked, _) = drive_raw(&mut guard, &mut advisory, "cmd", env_failure(), 2);
    assert_eq!(
        blocked,
        Some(BlockedRepeat {
            message: BLOCK_MESSAGE_ENV,
            class: FailureClass::MissingEnvironment,
        })
    );
}

#[test]
fn git_snapshot_change_resets_history() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    init_repo(&root);
    let mut guard = guard_at(&root);
    let mut advisory = ready_advisory();
    let (blocked, _) = drive(&mut guard, &mut advisory, "cmd", plain_failure(), 0);
    assert_eq!(blocked, None);
    assert_eq!(guard.history.len(), 1);
    std::fs::write(root.join("tracked.txt"), "changed\n").unwrap();
    let (blocked, _) = drive(&mut guard, &mut advisory, "cmd", plain_failure(), 1);
    assert_eq!(blocked, None);
    assert_eq!(guard.history.len(), 1);
    let (blocked, result) = drive(&mut guard, &mut advisory, "cmd", plain_failure(), 2);
    assert_eq!(blocked, None);
    assert!(result.ends_with(NOTICE_MESSAGE), "{result}");
}

#[test]
fn losing_the_snapshot_resets_history() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    init_repo(&root);
    let mut guard = guard_at(&root);
    let mut advisory = ready_advisory();
    let (blocked, _) = drive(&mut guard, &mut advisory, "cmd", plain_failure(), 0);
    assert_eq!(blocked, None);
    std::fs::rename(root.join(".git"), root.join(".git-moved")).unwrap();
    let (blocked, _) = drive(&mut guard, &mut advisory, "cmd", plain_failure(), 1);
    assert_eq!(blocked, None);
    assert_eq!(guard.history.len(), 1);
    let (_, result) = drive(&mut guard, &mut advisory, "cmd", plain_failure(), 2);
    assert!(result.ends_with(NOTICE_MESSAGE), "{result}");
}

#[test]
fn gaining_a_snapshot_resets_history() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut guard = guard_at(&root);
    let mut advisory = ready_advisory();
    let (blocked, _) = drive(&mut guard, &mut advisory, "cmd", plain_failure(), 0);
    assert_eq!(blocked, None);
    git(&root, &["init", "-q"]);
    let (blocked, _) = drive(&mut guard, &mut advisory, "cmd", plain_failure(), 1);
    assert_eq!(blocked, None);
    assert_eq!(guard.history.len(), 1);
    let (_, result) = drive(&mut guard, &mut advisory, "cmd", plain_failure(), 2);
    assert!(result.ends_with(NOTICE_MESSAGE), "{result}");
}

#[test]
fn null_sink_failures_block_in_git_and_non_git_workspaces() {
    for git_workspace in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        if git_workspace {
            init_repo(&root);
        }
        let mut guard = guard_at(&root);
        let mut advisory = ready_advisory();
        let command = "pytest 2>/dev/null";
        for turn in 0..2 {
            let (blocked, result) =
                drive(&mut guard, &mut advisory, command, plain_failure(), turn);
            assert_eq!(blocked, None);
            if turn == 1 {
                assert!(result.ends_with(NOTICE_MESSAGE), "{result}");
            }
        }
        let (blocked, _) = drive(&mut guard, &mut advisory, command, plain_failure(), 2);
        assert_eq!(blocked, Some(BLOCK_MESSAGE), "git={git_workspace}");
    }
}

#[test]
fn in_place_edit_failure_resets_in_non_git_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let mut guard = guard_at(dir.path());
    let mut advisory = ready_advisory();
    let command = "sed -i s/a/b/ f && pytest";
    for turn in 0..4 {
        let (blocked, result) = drive(&mut guard, &mut advisory, command, plain_failure(), turn);
        assert_eq!(blocked, None, "turn {turn}");
        if turn > 0 {
            assert!(result.ends_with(NOTICE_MESSAGE), "turn {turn}: {result}");
        }
        assert_eq!(guard.history.len(), 1);
        assert_eq!(guard.history[0].strike, 0, "turn {turn}");
    }
}

#[test]
fn redirected_output_still_blocks_after_three_identical_failures_in_git() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    init_repo(&root);
    let mut guard = guard_at(&root);
    let mut advisory = ready_advisory();
    let command = "pytest > out.log";
    let (blocked, _) = drive(&mut guard, &mut advisory, command, plain_failure(), 0);
    assert_eq!(blocked, None);
    let (_, result) = drive(&mut guard, &mut advisory, command, plain_failure(), 1);
    assert!(result.ends_with(NOTICE_MESSAGE), "{result}");
    let (blocked, _) = drive(&mut guard, &mut advisory, command, plain_failure(), 2);
    assert_eq!(blocked, Some(BLOCK_MESSAGE));
}

#[test]
fn old_strikes_do_not_carry_over_to_another_key() {
    let dir = tempfile::tempdir().unwrap();
    let mut guard = guard_at(dir.path());
    let mut advisory = ready_advisory();
    let (blocked, _) = drive(&mut guard, &mut advisory, "a", plain_failure(), 0);
    assert_eq!(blocked, None);
    let (_, result) = drive(&mut guard, &mut advisory, "a", plain_failure(), 1);
    assert!(result.ends_with(NOTICE_MESSAGE), "{result}");
    let (blocked, _) = drive(&mut guard, &mut advisory, "b", plain_failure(), 2);
    assert_eq!(blocked, None);
    let (blocked, result) = drive(&mut guard, &mut advisory, "b", plain_failure(), 3);
    assert_eq!(blocked, None);
    assert!(result.ends_with(NOTICE_MESSAGE), "{result}");
}

#[test]
fn a_failing_file_change_resets_the_latest_entry() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    init_repo(&root);
    let mut guard = guard_at(&root);
    let mut advisory = ready_advisory();
    let (blocked, _) = drive(&mut guard, &mut advisory, "a", plain_failure(), 0);
    assert_eq!(blocked, None);
    let (_, result) = drive(&mut guard, &mut advisory, "a", plain_failure(), 1);
    assert!(result.ends_with(NOTICE_MESSAGE), "{result}");
    let call = bash("b");
    assert_eq!(guard.before(true, &call, false, 2), None);
    std::fs::write(root.join("tracked.txt"), "changed\n").unwrap();
    guard.after(true, &call, plain_failure(), &mut advisory);
    assert_eq!(guard.history.len(), 1);
    assert_eq!(guard.history[0].strike, 0);
    let (blocked, result) = drive(&mut guard, &mut advisory, "b", plain_failure(), 3);
    assert_eq!(blocked, None);
    assert!(result.ends_with(NOTICE_MESSAGE), "{result}");
}

#[test]
fn a_matched_entry_compares_its_own_snapshot_on_retry() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    init_repo(&root);
    let mut guard = guard_at(&root);
    let mut advisory = ready_advisory();
    let (blocked, _) = drive(&mut guard, &mut advisory, "a", plain_failure(), 0);
    assert_eq!(blocked, None);
    let (blocked, _) = drive(&mut guard, &mut advisory, "b", plain_failure(), 1);
    assert_eq!(blocked, None);
    assert_eq!(guard.history.len(), 2);
    std::fs::write(root.join("tracked.txt"), "changed\n").unwrap();
    let call = bash("a");
    assert_eq!(guard.before(true, &call, false, 2), None);
    assert!(guard.history.is_empty());
    guard.after(true, &call, plain_failure(), &mut advisory);
    assert_eq!(guard.history.len(), 1);
    assert_eq!(guard.history[0].strike, 0);
    let (blocked, result) = drive(&mut guard, &mut advisory, "a", plain_failure(), 3);
    assert_eq!(blocked, None);
    assert!(result.ends_with(NOTICE_MESSAGE), "{result}");
}

#[test]
fn read_only_and_other_non_bash_tools_decrement_strikes_and_keep_history() {
    let dir = tempfile::tempdir().unwrap();
    let mut guard = guard_at(dir.path());
    let mut advisory = ready_advisory();
    let (blocked, _) = drive(&mut guard, &mut advisory, "a", plain_failure(), 0);
    assert_eq!(blocked, None);
    for (index, call) in [read_call(), grep_call(), glob_call()]
        .into_iter()
        .enumerate()
    {
        let (_, result) = drive(&mut guard, &mut advisory, "a", plain_failure(), 10 + index);
        assert!(result.ends_with(NOTICE_MESSAGE), "{result}");
        assert_eq!(guard.history[0].strike, 1);
        assert_eq!(guard.before(true, &call, false, index), None);
        let unchanged = guard.after(true, &call, success_result(), &mut advisory);
        assert_eq!(unchanged, success_result());
        assert_eq!(guard.history.len(), 1);
        assert_eq!(guard.history[0].strike, 0, "{index}");
    }
    let (blocked, _) = drive(&mut guard, &mut advisory, "a", plain_failure(), 20);
    assert_eq!(blocked, None);
}

#[test]
fn disabled_and_kev_enabled_do_nothing() {
    assert!(disabled_by(Some("off")));
    assert!(disabled_by(Some(" OFF ")));
    assert!(!disabled_by(Some("")));
    assert!(!disabled_by(Some("on")));
    assert!(!disabled_by(Some("invalid")));
    assert!(!disabled_by(None));
    assert!(!enabled_from_env(true));

    let dir = tempfile::tempdir().unwrap();
    let mut guard = guard_at(dir.path());
    let mut advisory = ready_advisory();
    let call = bash("false");
    assert_eq!(guard.before(false, &call, false, 0), None);
    let result = guard.after(false, &call, plain_failure(), &mut advisory);
    assert!(!result.contains(NOTICE_MESSAGE));
    assert!(guard.history.is_empty());
    assert!(!guard_events_path(dir.path()).exists());
}

#[test]
fn pytest_stdout_and_cargo_panicked_lines_give_signatures() {
    let pytest = format!(
        "{}\nstdout:\nE       assert compute_total(items) == 10\nstderr:\n",
        "outcome: CommandFailed\nstatus: exit status: 1\nelapsed_ms: 1\nsummary: failed run"
    );
    let signature = error_signature(&pytest).expect("pytest stdout line");
    assert!(format!("{signature:?}").contains("chars"), "{signature:?}");

    let failed_line = format!(
        "{}\nstdout:\nFAILED tests/test_calc.py::test_add - AssertionError: assert 4 == 5\nstderr:\n",
        "outcome: CommandFailed\nstatus: exit status: 1\nelapsed_ms: 1\nsummary: failed run"
    );
    assert!(error_signature(&failed_line).is_some());

    let cargo = "outcome: CommandFailed\nstatus: exit status: 101\nelapsed_ms: 1\n\
summary: failed run\nstdout:\nthread 'tests::adds' panicked at src/lib.rs:10:5:\n\
assertion failed\nstderr:\nerror: test failed, to rerun pass `--test calc`\n";
    let signature = error_signature(cargo).expect("cargo panicked line");
    let rendered = normalize_signature_line_checked(cargo);
    assert!(rendered.contains("panicked at"), "{rendered}");
    assert!(format!("{signature:?}").contains("chars"));
}

fn normalize_signature_line_checked(formatted: &str) -> String {
    let candidate = diagnostic_line(&parse_output(formatted)).unwrap();
    normalize_signature_line(&candidate)
}

#[test]
fn summary_only_and_short_lines_have_no_signature() {
    let summary_only = "outcome: CommandFailed\nstatus: exit status: 1\nelapsed_ms: 1\n\
summary: command did not succeed: pytest\nstdout:\n=== 3 failed in 0.2s ===\n\
stderr:\ntest result: FAILED. 1 passed; 3 failed\n";
    assert!(error_signature(summary_only).is_none());
    let short = signature_failure("error: 42");
    assert!(error_signature(&short).is_none());
}

#[test]
fn signature_replaces_numbers_hex_paths_lines_and_times() {
    let first =
        signature_failure("AssertionError: /tmp/a.py:10: expected 3 at 12:34:56 0xdeadbeef");
    let second =
        signature_failure("AssertionError: /tmp/b.py:99: expected 4 at 01:02:03 0x1234abcd");
    let first_sig = error_signature(&first).unwrap();
    let second_sig = error_signature(&second).unwrap();
    assert_eq!(first_sig, second_sig);
    let rendered = normalize_signature_line("AssertionError: /tmp/a.py:10 at 12:34:56");
    assert!(!rendered.contains("tmp/a.py"), "{rendered}");
    assert!(!rendered.contains("12:34:56"), "{rendered}");
}

#[test]
fn three_different_commands_with_the_same_signature_give_one_advisory() {
    let dir = tempfile::tempdir().unwrap();
    let events = guard_events_path(dir.path());
    let mut guard = guard_at(dir.path());
    let mut advisory = ready_advisory();
    let stderr = "AssertionError: value mismatch";
    for (index, command) in ["alpha", "beta", "gamma"].into_iter().enumerate() {
        let (blocked, result) = drive(
            &mut guard,
            &mut advisory,
            command,
            signature_failure(stderr),
            index,
        );
        assert_eq!(blocked, None);
        if index < 2 {
            assert!(!result.contains("Same error pattern"), "{result}");
        } else {
            assert!(
                result.contains("Same error pattern repeated 3x."),
                "{result}"
            );
        }
    }
    let lines = std::fs::read_to_string(&events).unwrap();
    let values = events_at(&events);
    let advisory_events = values
        .iter()
        .filter(|value| value["event"] == "repeat_error_advisory")
        .collect::<Vec<_>>();
    assert_eq!(advisory_events.len(), 1, "{values:?}");
    assert_eq!(advisory_events[0]["count"], 3);
    assert!(!lines.contains("alpha"), "{lines}");
    assert!(!lines.contains("AssertionError"), "{lines}");
    assert!(!lines.contains("value mismatch"), "{lines}");
}

#[test]
fn same_turn_guard_notice_suppresses_the_error_advisory_and_starts_cooldown() {
    let dir = tempfile::tempdir().unwrap();
    let events = guard_events_path(dir.path());
    let mut guard = guard_at(dir.path());
    let mut advisory = ready_advisory();
    let stderr = "AssertionError: value mismatch";
    let (blocked, _) = drive(
        &mut guard,
        &mut advisory,
        "alpha",
        signature_failure(stderr),
        0,
    );
    assert_eq!(blocked, None);
    let (blocked, _) = drive(
        &mut guard,
        &mut advisory,
        "beta",
        signature_failure(stderr),
        1,
    );
    assert_eq!(blocked, None);
    let (blocked, result) = drive(
        &mut guard,
        &mut advisory,
        "alpha",
        signature_failure(stderr),
        2,
    );
    assert_eq!(blocked, None);
    assert!(result.ends_with(NOTICE_MESSAGE), "{result}");
    assert!(!result.contains("Same error pattern"), "{result}");
    assert_eq!(guard.signature_count, 3);
    assert!(!advisory.advisory_cooldown(false));
    let values = events_at(&events);
    assert!(
        values
            .iter()
            .any(|value| value["event"] == "repeat_failure_guard" && value["stage"] == "notice"),
        "{values:?}"
    );
    assert!(
        values
            .iter()
            .all(|value| value["event"] != "repeat_error_advisory"),
        "{values:?}"
    );
}

#[test]
fn the_advisory_cooldown_is_shared_with_the_stagnation_advisory() {
    let dir = tempfile::tempdir().unwrap();
    let mut advisory = StagnationAdvisory::default();
    for _ in 0..14 {
        advisory.apply(true, "Read", false);
    }
    assert!(advisory.deliver(None).is_some());
    let mut guard = guard_at(dir.path());
    let stderr = "AssertionError: value mismatch";
    for (index, command) in ["alpha", "beta", "gamma"].into_iter().enumerate() {
        let (_, result) = drive(
            &mut guard,
            &mut advisory,
            command,
            signature_failure(stderr),
            index,
        );
        assert!(!result.contains("Same error pattern"), "{result}");
    }
    for _ in 0..5 {
        advisory.apply(true, "Bash", false);
    }
    let (_, result) = drive(
        &mut guard,
        &mut advisory,
        "delta",
        signature_failure(stderr),
        9,
    );
    assert!(
        result.contains("Same error pattern repeated 4x."),
        "{result}"
    );

    let dir = tempfile::tempdir().unwrap();
    let mut advisory = StagnationAdvisory::default();
    for _ in 0..14 {
        advisory.apply(true, "Read", false);
    }
    let mut guard = guard_at(dir.path());
    for (index, command) in ["alpha", "beta", "gamma"].into_iter().enumerate() {
        let (_, result) = drive(
            &mut guard,
            &mut advisory,
            command,
            signature_failure(stderr),
            index,
        );
        if index == 2 {
            assert!(
                result.contains("Same error pattern repeated 3x."),
                "{result}"
            );
        }
    }
    assert!(advisory.deliver(None).is_none());
    for _ in 0..5 {
        advisory.apply(true, "Read", false);
    }
    assert!(advisory.deliver(None).is_some());
}

#[test]
fn repeat_error_advisory_fires_in_the_first_three_turns_then_cools_down() {
    let dir = tempfile::tempdir().unwrap();
    let events = guard_events_path(dir.path());
    let mut guard = guard_at(dir.path());
    let mut advisory = StagnationAdvisory::default();
    let stderr = "AssertionError: value mismatch";
    for (index, command) in ["alpha", "beta", "gamma"].into_iter().enumerate() {
        advisory.apply(true, "Bash", false);
        let (_, result) = drive(
            &mut guard,
            &mut advisory,
            command,
            signature_failure(stderr),
            index,
        );
        if index == 2 {
            assert!(
                result.contains("Same error pattern repeated 3x."),
                "{result}"
            );
        } else {
            assert!(!result.contains("Same error pattern"), "{result}");
        }
    }
    assert!(!advisory.advisory_cooldown(false));
    for (offset, command) in ["delta", "epsilon", "zeta", "eta"].into_iter().enumerate() {
        advisory.apply(true, "Bash", false);
        let (_, result) = drive(
            &mut guard,
            &mut advisory,
            command,
            signature_failure(stderr),
            10 + offset,
        );
        assert!(!result.contains("Same error pattern"), "{result}");
        assert!(!advisory.advisory_cooldown(false), "turn {offset}");
    }
    let values = events_at(&events);
    assert_eq!(
        values
            .iter()
            .filter(|value| value["event"] == "repeat_error_advisory")
            .count(),
        1,
        "{values:?}"
    );
    advisory.apply(true, "Bash", false);
    let (_, result) = drive(
        &mut guard,
        &mut advisory,
        "theta",
        signature_failure(stderr),
        20,
    );
    assert!(result.contains("Same error pattern repeated"), "{result}");
}

#[test]
fn repeat_error_advisory_cools_down_when_the_1417_advisory_is_off() {
    let dir = tempfile::tempdir().unwrap();
    let events = guard_events_path(dir.path());
    let mut guard = guard_at(dir.path());
    let mut advisory = StagnationAdvisory::default();
    let stderr = "AssertionError: value mismatch";
    for (index, command) in ["alpha", "beta", "gamma"].into_iter().enumerate() {
        advisory.apply(false, "Bash", false);
        let (_, result) = drive(
            &mut guard,
            &mut advisory,
            command,
            signature_failure(stderr),
            index,
        );
        if index == 2 {
            assert!(
                result.contains("Same error pattern repeated 3x."),
                "{result}"
            );
        } else {
            assert!(!result.contains("Same error pattern"), "{result}");
        }
    }
    for (offset, command) in ["delta", "epsilon", "zeta", "eta"].into_iter().enumerate() {
        advisory.apply(false, "Bash", false);
        let (_, result) = drive(
            &mut guard,
            &mut advisory,
            command,
            signature_failure(stderr),
            10 + offset,
        );
        assert!(!result.contains("Same error pattern"), "{result}");
    }
    let values = events_at(&events);
    assert_eq!(
        values
            .iter()
            .filter(|value| value["event"] == "repeat_error_advisory")
            .count(),
        1,
        "{values:?}"
    );
    advisory.apply(false, "Bash", false);
    let (_, result) = drive(
        &mut guard,
        &mut advisory,
        "theta",
        signature_failure(stderr),
        20,
    );
    assert!(result.contains("Same error pattern repeated"), "{result}");
}

#[test]
fn corpus_fixture_matches_the_emitted_event_shapes() {
    let manifest: Value = serde_json::from_str(CORPUS_MANIFEST).unwrap();
    let digest = Sha256::digest(CORPUS_FIXTURE.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    assert_eq!(
        manifest["fixture_sha256"]["events.jsonl"].as_str(),
        Some(digest.as_str())
    );

    let dir = tempfile::tempdir().unwrap();
    let events = dir.path().join("events.jsonl");
    let mut guard = RepeatFailureGuard::with_paths(dir.path(), Some(&events));
    let mut advisory = ready_advisory();
    let (blocked, _) = drive(&mut guard, &mut advisory, "cmd", plain_failure(), 0);
    assert_eq!(blocked, None);
    let (_, result) = drive(&mut guard, &mut advisory, "cmd", plain_failure(), 1);
    assert!(result.ends_with(NOTICE_MESSAGE));
    let (blocked, _) = drive(&mut guard, &mut advisory, "cmd", plain_failure(), 2);
    assert_eq!(blocked, Some(BLOCK_MESSAGE));

    let mut advisory = ready_advisory();
    let mut guard = RepeatFailureGuard::with_paths(dir.path(), Some(&events));
    let stderr = "AssertionError: value mismatch";
    for (index, command) in ["alpha", "beta", "gamma"].into_iter().enumerate() {
        drive(
            &mut guard,
            &mut advisory,
            command,
            signature_failure(stderr),
            index,
        );
    }
    let emitted = events_at(&events);
    let expected = CORPUS_FIXTURE
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    for row in &expected {
        let matched = emitted.iter().any(|event| {
            row.as_object()
                .unwrap()
                .iter()
                .all(|(key, value)| event.get(key) == Some(value))
        });
        assert!(matched, "no emitted event matches {row}");
    }
}

// --- Loop integration tests -------------------------------------------------

#[derive(Clone)]
struct Fake {
    replies: Arc<Mutex<Vec<anyhow::Result<AssistantReply>>>>,
    requests: Arc<Mutex<Vec<Vec<ConversationMessage>>>>,
}

impl Fake {
    fn new(replies: Vec<anyhow::Result<AssistantReply>>) -> Self {
        Self {
            replies: Arc::new(Mutex::new(replies)),
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl ChatClient for Fake {
    fn label(&self) -> &str {
        "fake"
    }
    fn boxed_clone(&self) -> Box<dyn ChatClient> {
        Box::new(self.clone())
    }
    fn supports_native_tools(&self, _model: &str) -> bool {
        true
    }
    fn chat(
        &mut self,
        _model: &str,
        messages: &[ConversationMessage],
        _tools: &[ToolSpec],
        _native_tools_enabled: bool,
    ) -> anyhow::Result<AssistantReply> {
        self.requests.lock().unwrap().push(messages.to_vec());
        let mut replies = self.replies.lock().unwrap();
        if replies.is_empty() {
            anyhow::bail!("scripted client exhausted");
        }
        replies.remove(0)
    }
}

fn tool_reply(calls: Vec<ToolCall>) -> AssistantReply {
    AssistantReply {
        content: String::new(),
        tool_calls: calls,
        prompt_tokens: None,
        completion_tokens: None,
    }
}

fn bash_reply(command: &str) -> AssistantReply {
    tool_reply(vec![bash(command)])
}

fn config(root: PathBuf, max_iterations: usize) -> Config {
    Config {
        workspace_root: root.clone(),
        state_dir: root.join(".anvil/state"),
        yes: true,
        offline: false,
        context_budget: 1000,
        model: "m".to_string(),
        provider: crate::config::Provider::Ollama,
        tool_protocol: None,
        openai_api: crate::config::OpenAiApi::ChatCompletions,
        prompt_layout: crate::config::PromptLayout::Stable,
        plan_preset: crate::config::PlanPreset::None,
        intent_override: None,
        planner_model: "m".to_string(),
        planner_provider: crate::config::Provider::Ollama,
        planner_think: Some(crate::config::OllamaThink::False),
        classifier_model: "m".to_string(),
        classifier_provider: crate::config::Provider::Ollama,
        openai_compatible: None,
        ollama_host: "http://localhost:11434".to_string(),
        ollama_think: None,
        lm_studio_host: "http://localhost:1234".to_string(),
        num_predict: 100,
        max_iterations,
        recovery_plan_auto_runs: 0,
        chat_timeout_secs: 1,
        chat_timeout_source: "override:test".to_string(),
        field_sources: crate::config::ConfigFieldSources::default(),
        chat_retries: 1,
        stream: false,
        eval_events_path: Some(root.join(".anvil/events.jsonl")),
        completion_contract_path: None,
        resume: None,
        fresh_session: false,
        no_footer: false,
        narration: crate::config::NarrationMode::Normal,
        profile: "generic".to_string(),
        profile_explicit: true,
        profile_inference: None,
        style: "default".to_string(),
        action: crate::config::Action::Repl,
    }
}

fn run_loop(
    cfg: &Config,
    replies: Vec<anyhow::Result<AssistantReply>>,
    options: super::super::RunSessionOptions,
) -> (
    SessionSnapshot,
    anyhow::Result<super::super::RunSessionOutcome>,
) {
    let (session, result, _) = run_loop_recording(cfg, replies, options);
    (session, result)
}

fn run_loop_recording(
    cfg: &Config,
    replies: Vec<anyhow::Result<AssistantReply>>,
    options: super::super::RunSessionOptions,
) -> (
    SessionSnapshot,
    anyhow::Result<super::super::RunSessionOutcome>,
    Vec<Vec<ConversationMessage>>,
) {
    let mut fake = Fake::new(replies);
    let mut session = SessionSnapshot::new();
    let result = super::super::run_session_with_outcome_with_options(
        &mut fake,
        &mut session,
        "Read the notes file.",
        &[],
        cfg,
        &NOOP_UI,
        options,
    );
    let requests = fake.requests.lock().unwrap().clone();
    (session, result, requests)
}

fn guard_events(events: &[Value]) -> Vec<&Value> {
    events
        .iter()
        .filter(|event| event["event"] == "repeat_failure_guard")
        .collect()
}

fn tool_execute_bash_count(events: &[Value]) -> usize {
    events
        .iter()
        .filter(|event| event["event"] == "tool_execute" && event["name"] == "Bash")
        .count()
}

#[test]
fn loop_notices_then_blocks_without_executing_the_third_bash() {
    let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path().to_path_buf(), 12);
    let events_path = cfg.eval_events_path.clone().unwrap();
    let (session, outcome) = run_loop(
        &cfg,
        vec![
            Ok(bash_reply("false")),
            Ok(bash_reply("false")),
            Ok(bash_reply("false")),
            Ok(AssistantReply::text("done")),
        ],
        super::super::RunSessionOptions::default(),
    );
    let outcome = outcome.unwrap();
    assert_eq!(outcome.final_text, "done");
    let events = events_at(&events_path);
    let guard = guard_events(&events);
    assert_eq!(guard.len(), 2, "{guard:?}");
    assert_eq!(guard[0]["stage"], "notice");
    assert_eq!(guard[0]["strike"], 1);
    assert_eq!(guard[0]["reason"], "same_command");
    assert_eq!(guard[1]["stage"], "blocked");
    assert_eq!(guard[1]["strike"], 2);
    assert!(guard[0]["history_len"].as_u64().unwrap() >= 1);
    assert_eq!(tool_execute_bash_count(&events), 2, "{events:?}");
    let bash_messages = session
        .messages
        .iter()
        .filter(|message| message.role == "tool" && message.name.as_deref() == Some("Bash"))
        .collect::<Vec<_>>();
    assert_eq!(bash_messages.len(), 3);
    assert!(bash_messages[1].content.ends_with(NOTICE_MESSAGE));
    assert!(bash_messages[2].content.contains(BLOCK_MESSAGE));
}

#[test]
fn loop_blocks_then_a_write_lets_the_same_command_run_again() {
    let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path().to_path_buf(), 12);
    let events_path = cfg.eval_events_path.clone().unwrap();
    let (_, outcome) = run_loop(
        &cfg,
        vec![
            Ok(bash_reply("test -f notes.txt")),
            Ok(bash_reply("test -f notes.txt")),
            Ok(bash_reply("test -f notes.txt")),
            Ok(tool_reply(vec![ToolCall::new(
                "Write",
                json!({"path": "notes.txt", "content": "notes\n"}),
            )])),
            Ok(bash_reply("test -f notes.txt")),
            Ok(AssistantReply::text("done")),
        ],
        super::super::RunSessionOptions::default(),
    );
    assert_eq!(outcome.unwrap().final_text, "done");
    let events = events_at(&events_path);
    let guard = guard_events(&events);
    assert_eq!(guard.len(), 2, "{guard:?}");
    assert_eq!(guard[1]["stage"], "blocked");
    assert_eq!(tool_execute_bash_count(&events), 3, "{events:?}");
}

#[test]
fn loop_does_not_block_after_a_successful_bash_reset() {
    let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path().to_path_buf(), 12);
    let events_path = cfg.eval_events_path.clone().unwrap();
    let (_, outcome) = run_loop(
        &cfg,
        vec![
            Ok(bash_reply("test -f missing.txt")),
            Ok(bash_reply("true")),
            Ok(bash_reply("test -f missing.txt")),
            Ok(bash_reply("test -f missing.txt")),
            Ok(AssistantReply::text("done")),
        ],
        super::super::RunSessionOptions::default(),
    );
    assert_eq!(outcome.unwrap().final_text, "done");
    let events = events_at(&events_path);
    let guard = guard_events(&events);
    assert_eq!(guard.len(), 1, "{guard:?}");
    assert_eq!(guard[0]["stage"], "notice");
    assert!(
        guard.iter().all(|event| event["stage"] != "blocked"),
        "{guard:?}"
    );
}

#[test]
fn loop_does_not_block_after_a_non_git_edit() {
    let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path().to_path_buf(), 12);
    let events_path = cfg.eval_events_path.clone().unwrap();
    let (_, outcome) = run_loop(
        &cfg,
        vec![
            Ok(bash_reply("test -f missing.txt")),
            Ok(bash_reply("test -f missing.txt")),
            Ok(tool_reply(vec![ToolCall::new(
                "Write",
                json!({"path": "missing.txt", "content": "present\n"}),
            )])),
            Ok(bash_reply("test -f missing.txt")),
            Ok(AssistantReply::text("done")),
        ],
        super::super::RunSessionOptions::default(),
    );
    assert_eq!(outcome.unwrap().final_text, "done");
    let events = events_at(&events_path);
    let guard = guard_events(&events);
    assert!(
        guard.iter().all(|event| event["stage"] != "blocked"),
        "{guard:?}"
    );
}

#[test]
fn loop_resets_on_a_bash_workspace_change_in_git() {
    let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    init_repo(&root);
    let cfg = config(root, 12);
    let events_path = cfg.eval_events_path.clone().unwrap();
    let (_, outcome) = run_loop(
        &cfg,
        vec![
            Ok(bash_reply("test -f missing.txt")),
            Ok(bash_reply("touch made.txt && test -f missing.txt")),
            Ok(bash_reply("test -f missing.txt")),
            Ok(AssistantReply::text("done")),
        ],
        super::super::RunSessionOptions::default(),
    );
    assert_eq!(outcome.unwrap().final_text, "done");
    let events = events_at(&events_path);
    let guard = guard_events(&events);
    assert!(
        guard.iter().all(|event| event["stage"] != "blocked"),
        "{guard:?}"
    );
    assert_eq!(tool_execute_bash_count(&events), 3, "{events:?}");
}

#[test]
fn loop_resets_on_an_edit_in_the_same_batch_as_bash() {
    let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("notes.txt"), "old\n").unwrap();
    let cfg = config(dir.path().to_path_buf(), 12);
    let events_path = cfg.eval_events_path.clone().unwrap();
    let (_, outcome) = run_loop(
        &cfg,
        vec![
            Ok(bash_reply("test -f missing.txt")),
            Ok(tool_reply(vec![
                ToolCall::new(
                    "Edit",
                    json!({"path": "notes.txt", "old_string": "old", "new_string": "new"}),
                ),
                bash("test -f missing.txt"),
            ])),
            Ok(AssistantReply::text("done")),
        ],
        super::super::RunSessionOptions::default(),
    );
    assert_eq!(outcome.unwrap().final_text, "done");
    let events = events_at(&events_path);
    let guard = guard_events(&events);
    assert!(guard.is_empty(), "{guard:?}");
    assert_eq!(tool_execute_bash_count(&events), 2, "{events:?}");
}

#[test]
fn loop_refused_bash_before_execution_is_not_recorded() {
    let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path().to_path_buf(), 12);
    let events_path = cfg.eval_events_path.clone().unwrap();
    let (_, outcome) = run_loop(
        &cfg,
        vec![
            Ok(bash_reply("cat ../outside.txt")),
            Ok(bash_reply("cat ../outside.txt")),
            Ok(AssistantReply::text("done")),
        ],
        super::super::RunSessionOptions::default(),
    );
    assert_eq!(outcome.unwrap().final_text, "done");
    let events = events_at(&events_path);
    let guard = guard_events(&events);
    assert!(guard.is_empty(), "{guard:?}");
}

#[test]
fn loop_repeat_error_advisory_fires_in_the_first_three_turns() {
    let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path().to_path_buf(), 12);
    let events_path = cfg.eval_events_path.clone().unwrap();
    let (session, outcome) = run_loop(
        &cfg,
        vec![
            Ok(bash_reply("cat missing_a.txt")),
            Ok(bash_reply("cat missing_b.txt")),
            Ok(bash_reply("cat missing_c.txt")),
            Ok(AssistantReply::text("done")),
        ],
        super::super::RunSessionOptions::default(),
    );
    assert_eq!(outcome.unwrap().final_text, "done");
    let events = events_at(&events_path);
    let advisories = events
        .iter()
        .filter(|event| event["event"] == "repeat_error_advisory")
        .collect::<Vec<_>>();
    assert_eq!(advisories.len(), 1, "{events:?}");
    assert_eq!(advisories[0]["count"], 3);
    let bash_messages = session
        .messages
        .iter()
        .filter(|message| message.role == "tool" && message.name.as_deref() == Some("Bash"))
        .collect::<Vec<_>>();
    assert_eq!(bash_messages.len(), 3);
    assert!(
        bash_messages[2]
            .content
            .contains("Same error pattern repeated 3x."),
        "{}",
        bash_messages[2].content
    );
}

#[test]
fn loop_environment_block_keeps_the_1242_nudge_at_the_same_request() {
    let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
    let env_blocked = "[CommandAgent Guard BLOCKED] The same command failed before because a program or module it needs is not available on this host, and nothing has changed since. Execution skipped: running it again cannot succeed here. Do not repeat it; if your edit is complete, conclude and state which verification could not run. Do not claim the check passed.";
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path().to_path_buf(), 12);
    let events_path = cfg.eval_events_path.clone().unwrap();
    let (session, outcome, requests) = run_loop_recording(
        &cfg,
        vec![
            Ok(tool_reply(vec![ToolCall::new(
                "Write",
                json!({"path": "notes.txt", "content": "notes\n"}),
            )])),
            Ok(bash_reply("exit 127")),
            Ok(bash_reply("exit 127")),
            Ok(bash_reply("exit 127")),
            Ok(bash_reply("exit 127")),
            Ok(bash_reply("exit 127")),
            Ok(AssistantReply::text("done")),
        ],
        super::super::RunSessionOptions::default(),
    );
    assert_eq!(outcome.unwrap().final_text, "done");
    let events = events_at(&events_path);
    let guard = guard_events(&events);
    assert!(
        guard
            .iter()
            .any(|event| event["stage"] == "blocked"
                && event["classification"] == "missing_environment"),
        "{guard:?}"
    );
    let blocked_messages = session
        .messages
        .iter()
        .filter(|message| message.content.contains(env_blocked))
        .count();
    assert_eq!(blocked_messages, 3, "{:?}", session.messages);
    let wrap_ups = events
        .iter()
        .filter(|event| event["event"] == "post_edit_bash_wrap_up")
        .collect::<Vec<_>>();
    assert_eq!(wrap_ups.len(), 1, "{wrap_ups:?}");
    assert_eq!(wrap_ups[0]["classification"], "missing_environment");
    assert_eq!(wrap_ups[0]["bash_failures_after_last_write"], 5);
    let nudge_count = requests
        .iter()
        .flatten()
        .map(|message| {
            message
                .content
                .matches("host environment is missing")
                .count()
        })
        .sum::<usize>();
    assert_eq!(nudge_count, 1, "{requests:?}");
    assert!(
        requests[6]
            .iter()
            .any(|message| message.content.contains("host environment is missing")),
        "the nudge must reach the seventh request: {requests:?}"
    );
    assert!(
        requests[..6]
            .iter()
            .flatten()
            .all(|message| !message.content.contains("host environment is missing")),
        "{requests:?}"
    );
}

#[test]
fn loop_blocked_bash_does_not_complete_a_verify_or_inspect_step() {
    let _sandbox = crate::tools::os_sandbox::SandboxTestState::acquire();
    for step_kind in [
        super::super::RunSessionStepKind::Verify,
        super::super::RunSessionStepKind::Inspect,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path().to_path_buf(), 12);
        let events_path = cfg.eval_events_path.clone().unwrap();
        let (_, outcome) = run_loop(
            &cfg,
            vec![
                Ok(tool_reply(vec![
                    bash("test -f missing.txt"),
                    bash("test -f missing.txt"),
                    bash("test -f missing.txt"),
                ])),
                Ok(AssistantReply::text("stopped")),
            ],
            super::super::RunSessionOptions::plan_step(step_kind),
        );
        let outcome = outcome.unwrap();
        assert_ne!(outcome.final_text, "step tool observation completed");
        let events = events_at(&events_path);
        assert!(
            events.iter().all(|event| {
                !(event["event"] == "loop_stop"
                    && event["reason"] == "step_tool_observation_completed")
            }),
            "{events:?}"
        );
        assert!(
            guard_events(&events)
                .iter()
                .any(|event| event["stage"] == "blocked"),
            "{events:?}"
        );
    }
}
