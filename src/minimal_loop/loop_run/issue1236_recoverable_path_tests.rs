#[cfg(test)]
mod issue1236 {
    use super::*;

// Issue #1236: a recoverable tool/policy error must not abort the run on its
// first occurrence. These checks drive the real loop with a scripted client so
// they measure the wiring, not only the predicate.

fn path_reply(name: &str, arguments: Value) -> AssistantReply {
    AssistantReply {
        content: String::new(),
        tool_calls: vec![ToolCall::new(name, arguments)],
        prompt_tokens: None,
        completion_tokens: None,
    }
}

fn events(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn tool_errors<'a>(events: &'a [Value], name: &str) -> Vec<&'a Value> {
    events
        .iter()
        .filter(|event| {
            event["event"] == "tool_validation_error" && event["name"].as_str() == Some(name)
        })
        .collect()
}

fn loop_stops(events: &[Value]) -> Vec<&Value> {
    events
        .iter()
        .filter(|event| event["event"] == "loop_stop")
        .collect()
}

/// Acceptance 1: a guessed `Read` path that does not exist returns guidance and the
/// loop continues, so the correction on the next turn can finish the task.
#[test]
fn a_missing_read_path_does_not_abort_the_first_turn() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("notes.md"), "facts").unwrap();
    let events_path = dir.path().join("events.jsonl");
    let mut cfg = config(dir.path().to_path_buf());
    cfg.eval_events_path = Some(events_path.clone());
    cfg.max_iterations = 6;

    let mut fake = Fake::new(vec![
        Ok(path_reply("Read", json!({"path": "src/lib/guessed.cjs"}))),
        Ok(path_reply("Read", json!({"path": "notes.md"}))),
        Ok(AssistantReply::text("done")),
    ]);
    let mut session = SessionSnapshot::new();
    let outcome = run_session_with_outcome_with_ui(
        &mut fake,
        &mut session,
        "Read the notes file.",
        &[],
        &cfg,
        &NOOP_UI,
    )
    .unwrap();

    assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
    let all = events(&events_path);
    let failures = tool_errors(&all, "Read");
    assert_eq!(failures.len(), 1, "{all:?}");
    assert_eq!(failures[0]["error_kind"], "read_path_missing");
    assert_eq!(failures[0]["repeat_count"], 1);
    // The model received guidance, not just the bare refusal.
    let feedback = session
        .messages
        .iter()
        .find(|message| message.role == "tool" && message.name.as_deref() == Some("Read"))
        .expect("the failed Read is reported to the model")
        .content
        .clone();
    assert!(feedback.contains("absent"), "{feedback}");
    assert!(loop_stops(&all).is_empty());
}

/// Acceptance 1 (Edit): a guessed `Edit` target that does not exist is recoverable.
#[test]
fn a_missing_edit_path_does_not_abort_the_first_turn() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("notes.md"), "facts").unwrap();
    let events_path = dir.path().join("events.jsonl");
    let mut cfg = config(dir.path().to_path_buf());
    cfg.eval_events_path = Some(events_path.clone());
    cfg.max_iterations = 6;

    let mut fake = Fake::new(vec![
        Ok(path_reply(
            "Edit",
            json!({"path":"src/lib/guessed.cjs","old_string":"a","new_string":"b"}),
        )),
        Ok(path_reply("Read", json!({"path": "notes.md"}))),
        Ok(AssistantReply::text("done")),
    ]);
    let mut session = SessionSnapshot::new();
    let outcome = run_session_with_outcome_with_ui(
        &mut fake,
        &mut session,
        "Read the notes file.",
        &[],
        &cfg,
        &NOOP_UI,
    )
    .unwrap();

    assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
    let all = events(&events_path);
    let failures = tool_errors(&all, "Edit");
    assert_eq!(failures.len(), 1, "{all:?}");
    assert_eq!(failures[0]["error_kind"], "edit_path_missing");
    assert!(!dir.path().join("src/lib/guessed.cjs").exists());
    assert!(loop_stops(&all).is_empty());
}

/// Acceptance 2: a `Write` outside the workspace is blocked, nothing is created,
/// and the loop continues with workspace-relative guidance.
#[test]
fn a_write_outside_the_workspace_is_blocked_then_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let events_path = dir.path().join("events.jsonl");
    let mut cfg = config(dir.path().to_path_buf());
    cfg.eval_events_path = Some(events_path.clone());
    cfg.max_iterations = 6;

    let mut fake = Fake::new(vec![
        Ok(path_reply(
            "Write",
            json!({"path": "/tmp_check.py", "content": "print('x')"}),
        )),
        Ok(path_reply(
            "Write",
            json!({"path": "tmp_check.py", "content": "print('x')"}),
        )),
        Ok(AssistantReply::text("done")),
    ]);
    let mut session = SessionSnapshot::new();
    let outcome = run_session_with_outcome_with_ui(
        &mut fake,
        &mut session,
        "Create a scratch check.",
        &[],
        &cfg,
        &NOOP_UI,
    )
    .unwrap();

    assert_eq!(outcome.stop_reason, RunStopReason::AssistantFinal);
    let all = events(&events_path);
    let failures = tool_errors(&all, "Write");
    assert_eq!(failures.len(), 1, "{all:?}");
    assert_eq!(failures[0]["error_kind"], "path_confinement_error");
    // The refusal is real: only the in-workspace retry was written.
    assert_eq!(
        std::fs::read_to_string(dir.path().join("tmp_check.py")).unwrap(),
        "print('x')"
    );
    let feedback = session
        .messages
        .iter()
        .find(|message| message.name.as_deref() == Some("Write") && message.role == "tool")
        .expect("the refusal reaches the model")
        .content
        .clone();
    assert!(feedback.contains("workspace-relative"), "{feedback}");
    assert!(loop_stops(&all).is_empty());
}

/// Acceptance 3: the same error repeated to the default limit stops the step.
#[test]
fn the_same_error_stops_on_the_default_third_occurrence() {
    let dir = tempfile::tempdir().unwrap();
    let events_path = dir.path().join("events.jsonl");
    let mut cfg = config(dir.path().to_path_buf());
    cfg.eval_events_path = Some(events_path.clone());
    cfg.max_iterations = 8;

    let repeated = || Ok(path_reply("Write", json!({"path": "/tmp_check.py", "content": "x"})));
    let mut fake = Fake::new(vec![repeated(), repeated(), repeated(), repeated()]);
    let mut session = SessionSnapshot::new();
    let err = run_session_with_outcome_with_ui(
        &mut fake,
        &mut session,
        "Create a scratch check.",
        &[],
        &cfg,
        &NOOP_UI,
    )
    .unwrap_err()
    .to_string();

    assert!(err.contains("recoverable tool error repeated"), "{err}");
    let all = events(&events_path);
    let stops = loop_stops(&all);
    assert_eq!(stops.len(), 1, "{all:?}");
    assert_eq!(stops[0]["reason"], "recoverable_tool_error_repeated");
    assert_eq!(stops[0]["error_kind"], "path_confinement_error");
    // Three occurrences are reported before the stop, matching `N` = 3.
    assert_eq!(tool_errors(&all, "Write").len(), 3, "{all:?}");
}

/// Acceptance 3: an installed limit changes when the step stops. `1` stops on the
/// first occurrence; the default is restored for every later test.
#[test]
fn an_installed_limit_changes_the_stop_occurrence() {
    let dir = tempfile::tempdir().unwrap();
    let events_path = dir.path().join("events.jsonl");
    let mut cfg = config(dir.path().to_path_buf());
    cfg.eval_events_path = Some(events_path.clone());
    cfg.max_iterations = 8;

    crate::config::install_recoverable_tool_error_repeat_limit(Some(1));
    let repeated = || Ok(path_reply("Write", json!({"path": "/tmp_check.py", "content": "x"})));
    let mut fake = Fake::new(vec![repeated(), repeated(), repeated()]);
    let mut session = SessionSnapshot::new();
    let err = run_session_with_outcome_with_ui(
        &mut fake,
        &mut session,
        "Create a scratch check.",
        &[],
        &cfg,
        &NOOP_UI,
    )
    .unwrap_err()
    .to_string();
    crate::config::install_recoverable_tool_error_repeat_limit(None);

    assert!(err.contains("recoverable tool error repeated"), "{err}");
    let all = events(&events_path);
    // The refusal is reported once and the step stops on it.
    assert_eq!(tool_errors(&all, "Write").len(), 1, "{all:?}");
    assert_eq!(loop_stops(&all).len(), 1, "{all:?}");
    assert_eq!(loop_stops(&all)[0]["repeat_count"], 0, "{all:?}");
}

/// Acceptance 3: renaming the path cannot escape the run-wide cumulative limit.
/// The two refused spellings produce different messages, so the identical-message
/// streak never reaches its limit; only the run total can end the step.
#[test]
fn the_workspace_escape_run_limit_stops_renamed_paths() {
    let dir = tempfile::tempdir().unwrap();
    let events_path = dir.path().join("events.jsonl");
    let mut cfg = config(dir.path().to_path_buf());
    cfg.eval_events_path = Some(events_path.clone());
    cfg.max_iterations = 20;

    // Alternating spellings: an absolute path outside the root (escapes) and a
    // parent-component path (may not contain ..). Their messages differ, so the
    // per-message streak stays at 1 while the run total climbs.
    let mut replies = Vec::new();
    for index in 0..10 {
        let path = if index % 2 == 0 {
            format!("/tmp_check_{index}.py")
        } else {
            format!("nested/../../escape_{index}.txt")
        };
        replies.push(Ok(path_reply(
            "Write",
            json!({"path": path, "content": "x"}),
        )));
    }
    let mut fake = Fake::new(replies);
    let mut session = SessionSnapshot::new();
    let err = run_session_with_outcome_with_ui(
        &mut fake,
        &mut session,
        "Create a scratch check.",
        &[],
        &cfg,
        &NOOP_UI,
    )
    .unwrap_err()
    .to_string();

    assert!(err.contains("path_confinement_error"), "{err}");
    let all = events(&events_path);
    let stops = loop_stops(&all);
    assert_eq!(stops.len(), 1, "{all:?}");
    assert_eq!(stops[0]["reason"], "recoverable_tool_error_repeated");
    assert_eq!(stops[0]["error_kind"], "path_confinement_error");
    // The run allowance is 5 refusals; the sixth ends the step, even though every
    // path was spelled differently.
    assert_eq!(tool_errors(&all, "Write").len(), 6, "{all:?}");
    // No escaping file exists anywhere under the workspace.
    assert!(!dir.path().join("escape.txt").exists());
}

/// Safety boundary: a symlink-write refusal stays a hard error on the first
/// occurrence, and nothing is written through the link.
#[cfg(unix)]
#[test]
fn a_symlink_write_refusal_stays_fatal() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("target.txt"), "outside").unwrap();
    std::os::unix::fs::symlink(outside.path().join("target.txt"), dir.path().join("link.txt"))
        .unwrap();
    let mut cfg = config(dir.path().to_path_buf());
    cfg.eval_events_path = Some(dir.path().join("events.jsonl"));

    let mut fake = Fake::new(vec![Ok(path_reply(
        "Write",
        json!({"path": "link.txt", "content": "no"}),
    ))]);
    let mut session = SessionSnapshot::new();
    let err = run_session_with_outcome_with_ui(
        &mut fake,
        &mut session,
        "Write the target.",
        &[],
        &cfg,
        &NOOP_UI,
    )
    .unwrap_err()
    .to_string();

    assert!(err.contains("symlink_write_blocked"), "{err}");
    assert_eq!(
        std::fs::read_to_string(outside.path().join("target.txt")).unwrap(),
        "outside"
    );
}

/// Safety boundary: a NUL byte in the path stays a hard error.
#[test]
fn a_nul_byte_path_stays_a_hard_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path().to_path_buf());
    cfg.eval_events_path = Some(dir.path().join("events.jsonl"));

    let mut fake = Fake::new(vec![Ok(path_reply(
        "Write",
        json!({"path": "a\u{0}b.txt", "content": "no"}),
    ))]);
    let mut session = SessionSnapshot::new();
    let err = run_session_with_outcome_with_ui(
        &mut fake,
        &mut session,
        "Write the target.",
        &[],
        &cfg,
        &NOOP_UI,
    )
    .unwrap_err()
    .to_string();

    assert!(err.contains("NUL byte"), "{err}");
}
}
