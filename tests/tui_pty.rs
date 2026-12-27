use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

#[path = "support/pty_wait.rs"]
mod pty_wait;

use pty_wait::{
    PtySession, STARTUP_TIMEOUT, STEP_TIMEOUT, file_len, read_http_request, script_command,
};

/// The byte a terminal sends for a real Ctrl-C keypress.
const CTRL_C: &[u8] = b"\x03";

/// Product contract: Gate 4 and the closed HTTP connection both follow an
/// interrupt within this bound. Setup waits use their own, separate bounds.
const INTERRUPT_SLA: Duration = Duration::from_secs(1);

/// Instants taken at each observation point of the Gate 4 interrupt run.
struct InterruptTimes {
    /// Test side, immediately before the Ctrl-C byte is written.
    ctrl_c_sent: Instant,
    /// Transcript side, when the poll saw the post-interrupt Gate 4 marker.
    gate_four_seen: Instant,
    /// Mock thread side, when the server read the socket EOF.
    socket_eof: Option<Instant>,
}

#[test]
#[ignore]
fn tui_pty_smoke() {
    if commandagent::env_compat::var("COMMANDAGENT_PTY_TESTS")
        .ok()
        .as_deref()
        != Some("1")
    {
        return;
    }
    if cfg!(windows) {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_commandagent");
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state_dir = tmp.path().join("state");
    let workspace = tmp.path().join("workspace");
    for dir in [&home, &state_dir, &workspace] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let output = run_first_run_script(bin, &workspace, &home, &state_dir)
        .expect("script(1) PTY helper must be available for release/manual UAT");
    let text = String::from_utf8_lossy(&output.stdout).to_string()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "output={text:?}");
    assert!(
        !text.contains("設定を始めますか"),
        "a --yes first run must not show the setup question. output={text:?}"
    );
    assert!(
        !home.join(".commandagent/config.toml").exists(),
        "--yes must not write the setup config"
    );
    assert!(
        text.contains("commandagent>"),
        "PTY output did not contain prompt. output={text:?}"
    );
    assert!(
        text.contains("local-first agent") || text.contains("commandagent"),
        "PTY output did not contain startup banner. output={text:?}"
    );
    for expected in [
        "start: plain-text request → review Gate 1 → /confirm <hash> | help: /help",
        "Gate 1 confirmation is required before execution. Start with a plain-text request, review the Gate 1 card, then enter /confirm <hash>.",
    ] {
        assert!(
            text.contains(expected),
            "PTY output did not contain stable first-run guidance {expected:?}. output={text:?}"
        );
    }
}

#[test]
#[ignore]
fn tui_pty_first_run_without_yes_shows_setup_question() {
    if commandagent::env_compat::var("COMMANDAGENT_PTY_TESTS")
        .ok()
        .as_deref()
        != Some("1")
        || cfg!(windows)
    {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state_dir = tmp.path().join("state");
    let workspace = tmp.path().join("workspace");
    for dir in [&home, &state_dir, &workspace] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let output = run_setup_question_script(
        env!("CARGO_BIN_EXE_commandagent"),
        &workspace,
        &home,
        &state_dir,
    )
    .expect("script(1) PTY helper must be available");
    let text = String::from_utf8_lossy(&output.stdout).to_string()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "output={text:?}");
    assert!(
        text.contains("設定を始めますか [Y/n] "),
        "PTY output did not show the first-run setup question. output={text:?}"
    );
    assert!(
        text.contains("commandagent>"),
        "declining the setup question did not reach the prompt. output={text:?}"
    );
    assert!(
        !home.join(".commandagent/config.toml").exists(),
        "declining the setup question must not write a config"
    );
}

#[test]
#[ignore]
fn tui_pty_readme_quickstart_without_yes_writes_file() {
    if commandagent::env_compat::var("COMMANDAGENT_PTY_TESTS")
        .ok()
        .as_deref()
        != Some("1")
        || cfg!(windows)
    {
        return;
    }
    let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    let tmp = tempfile::Builder::new()
        .prefix("issue1601-pty-")
        .tempdir_in(&scratch)
        .unwrap();
    let home = tmp.path().join("home");
    let state_dir = tmp.path().join("state");
    let workspace = tmp.path().join("workspace");
    for dir in [&home, &state_dir, &workspace] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let provider = start_quickstart_provider(&workspace);
    let output = run_quickstart_script(
        env!("CARGO_BIN_EXE_commandagent"),
        &workspace,
        &home,
        &state_dir,
        &provider.base_url,
    )
    .expect("script(1) PTY helper and fake provider must be available");
    drop(provider);
    let text = String::from_utf8_lossy(&output.stdout).to_string()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "output={text:?}");
    let written = workspace.join("src/demo_cli/main.py");
    assert!(
        written.is_file(),
        "the confirmed Quickstart run did not write {}: output={text:?}",
        written.display()
    );
    let content = std::fs::read_to_string(&written).unwrap();
    assert!(content.contains("demo:"), "written content={content:?}");
    let scope_line = text
        .lines()
        .find(|line| line.contains("- Writable scope: ") || line.contains("- 変更可能な範囲: "))
        .unwrap_or_else(|| panic!("Gate 1 card did not show a scope line. output={text:?}"));
    assert!(scope_line.contains("read"), "{scope_line}");
    assert!(scope_line.contains("write"), "{scope_line}");
    assert!(scope_line.contains("bash:verify"), "{scope_line}");
    assert!(
        !text.contains("approval required for Write"),
        "the confirmed Quickstart run was refused Write. output={text:?}"
    );
}

#[test]
#[ignore]
fn tui_pty_restarts_after_a_confirmed_run_in_same_and_another_folder() {
    if commandagent::env_compat::var("COMMANDAGENT_PTY_TESTS")
        .ok()
        .as_deref()
        != Some("1")
        || cfg!(windows)
    {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_commandagent");
    let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    let tmp = tempfile::Builder::new()
        .prefix("issue1602-pty-")
        .tempdir_in(&scratch)
        .unwrap();
    let home = tmp.path().join("home");
    let xdg_state = tmp.path().join("xdg-state");
    let state_dir = tmp.path().join("state");
    let first_folder = tmp.path().join("first-workspace");
    let other_folder = tmp.path().join("other-workspace");
    for dir in [&home, &xdg_state, &state_dir, &first_folder, &other_folder] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let (host, _completed, stop, server) = start_ultra_plan_ollama();
    let first =
        run_repl_confirm_then_exit_script(bin, &first_folder, &state_dir, &home, &xdg_state, &host);
    let same = run_repl_restart_script(bin, &first_folder, &state_dir, &home, &xdg_state, &host);
    let other = run_repl_restart_script(bin, &other_folder, &state_dir, &home, &xdg_state, &host);
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();

    let first = first.expect("script(1) PTY helper and fake Ollama must be available");
    let first_text = String::from_utf8_lossy(&first.stdout).to_string()
        + &String::from_utf8_lossy(&first.stderr);
    assert!(
        first.status.success(),
        "confirmed run PTY failed. output={first_text:?}"
    );
    assert!(
        first_text.contains("Failure and next action"),
        "confirmed run did not reach its terminal Gate 4. output={first_text:?}"
    );
    let confirmations = state_dir.join("boundary-confirmations");
    let confirmation_path = std::fs::read_dir(&confirmations)
        .expect("confirmation directory was not created")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|value| value.to_str()) == Some("json"))
        .expect("confirmed run did not persist a confirmation record");

    let same = same.expect("restart in the same folder must reach the prompt");
    assert_clean_repl_restart(&same, "same folder");
    assert!(
        confirmation_path.is_file(),
        "restart in the same folder removed the persisted confirmation record"
    );

    let other = other.expect("restart in another folder must reach the prompt");
    assert_clean_repl_restart(&other, "another folder");
    assert!(
        confirmation_path.is_file(),
        "restart in another folder removed the persisted confirmation record"
    );
}

fn assert_clean_repl_restart(output: &std::process::Output, label: &str) {
    let text = String::from_utf8_lossy(&output.stdout).to_string()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "PTY restart failed for {label}. output={text:?}"
    );
    assert!(
        text.contains("commandagent>"),
        "PTY restart for {label} did not reach the prompt. output={text:?}"
    );
    for forbidden in [
        "persisted boundary session has no terminal evidence",
        "Gate 4",
        "Failure and next action",
        "D-3c acceptance sheet",
    ] {
        assert!(
            !text.contains(forbidden),
            "PTY restart for {label} showed old run output {forbidden:?}. output={text:?}"
        );
    }
}

#[test]
#[ignore]
fn tui_pty_labels_gate_one_classifier_without_planning_wording() {
    if commandagent::env_compat::var("COMMANDAGENT_PTY_TESTS")
        .ok()
        .as_deref()
        != Some("1")
        || cfg!(windows)
    {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join("state");
    let (host, classified, stop, server) = start_classifier_ollama();
    let output = run_classifier_script(
        env!("CARGO_BIN_EXE_commandagent"),
        tmp.path(),
        &state_dir,
        &host,
        classified,
    )
    .expect("script(1) PTY helper and fake classifier must be available");
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();

    let text = String::from_utf8_lossy(&output.stdout).to_string()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "output={text:?}");
    let classifier = text
        .find("classifying request before Gate 1")
        .unwrap_or_else(|| panic!("classifier label was not rendered. output={text:?}"));
    let gate_one = text
        .find("Gate 1 — 実行前の確認")
        .unwrap_or_else(|| panic!("Gate 1 card was not rendered. output={text:?}"));
    assert!(classifier < gate_one, "output={text:?}");
    assert!(
        !text[..gate_one].contains("planning"),
        "pre-Gate 1 output claimed planning had started. output={text:?}"
    );
    assert!(
        text.contains("request classification ready"),
        "classifier completion was not rendered. output={text:?}"
    );
}

#[test]
#[ignore]
fn tui_pty_warns_when_ollama_is_stopped_and_keeps_prompt_usable() {
    if commandagent::env_compat::var("COMMANDAGENT_PTY_TESTS")
        .ok()
        .as_deref()
        != Some("1")
        || cfg!(windows)
    {
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let host = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let tmp = tempfile::tempdir().unwrap();

    let output = run_startup_diagnostic_script(
        env!("CARGO_BIN_EXE_commandagent"),
        tmp.path(),
        &tmp.path().join("state"),
        &host,
        "missing:latest",
    )
    .expect("script(1) PTY helper must be available");
    let text = String::from_utf8_lossy(&output.stdout).to_string()
        + &String::from_utf8_lossy(&output.stderr);

    assert!(output.status.success(), "output={text:?}");
    for expected in [
        "warning: Ollama is unreachable",
        host.as_str(),
        "ollama serve",
        "--ollama-host",
        "commandagent --doctor",
        "continuing.",
        "commandagent>",
    ] {
        assert!(
            text.contains(expected),
            "missing {expected:?}. output={text:?}"
        );
    }
}

#[test]
#[ignore]
fn tui_pty_warns_when_ollama_model_is_missing_and_keeps_prompt_usable() {
    if commandagent::env_compat::var("COMMANDAGENT_PTY_TESTS")
        .ok()
        .as_deref()
        != Some("1")
        || cfg!(windows)
    {
        return;
    }
    let (host, server) = start_tags_only_ollama();
    let tmp = tempfile::tempdir().unwrap();

    let output = run_startup_diagnostic_script(
        env!("CARGO_BIN_EXE_commandagent"),
        tmp.path(),
        &tmp.path().join("state"),
        &host,
        "missing:latest",
    )
    .expect("script(1) PTY helper and fake Ollama must be available");
    server.join().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).to_string()
        + &String::from_utf8_lossy(&output.stderr);

    assert!(output.status.success(), "output={text:?}");
    for expected in [
        "warning: Ollama model `missing:latest` is not installed",
        host.as_str(),
        "ollama pull missing:latest",
        "commandagent --doctor",
        "commandagent>",
    ] {
        assert!(
            text.contains(expected),
            "missing {expected:?}. output={text:?}"
        );
    }
}

#[test]
#[ignore]
fn tui_pty_queues_input_during_command_and_replays_fifo() {
    if commandagent::env_compat::var("COMMANDAGENT_PTY_TESTS")
        .ok()
        .as_deref()
        != Some("1")
    {
        return;
    }
    if cfg!(windows) {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_commandagent");
    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join("state");
    let (host, chat_started, stop, server) = start_delayed_ollama();
    let output = run_queue_script(bin, tmp.path(), &state_dir, &host, chat_started)
        .expect("script(1) PTY helper and delayed fake Ollama must be available");
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();

    let text = String::from_utf8_lossy(&output.stdout).to_string()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "PTY command failed. output={text:?}"
    );
    for expected in [
        "queued: /help",
        "queued: /status",
        "processing queued: /help",
        "processing queued: /status",
    ] {
        assert!(
            text.contains(expected),
            "missing {expected:?}. output={text:?}"
        );
    }
    let help = text.find("processing queued: /help").unwrap();
    let status = text.find("processing queued: /status").unwrap();
    assert!(
        help < status,
        "queued commands were not FIFO. output={text:?}"
    );

    let history_path =
        commandagent::tui::history::workspace_history_path(&state_dir, tmp.path()).unwrap();
    let history = std::fs::read_to_string(history_path).unwrap();
    for expected in ["/model-probe", "/help", "/status"] {
        assert!(
            history.lines().any(|line| line == expected),
            "missing {expected:?} in history={history:?}"
        );
    }
}

#[test]
#[ignore]
fn tui_pty_scopes_history_and_supports_session_controls() {
    if commandagent::env_compat::var("COMMANDAGENT_PTY_TESTS")
        .ok()
        .as_deref()
        != Some("1")
        || cfg!(windows)
    {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let first = root.path().join("first-workspace");
    let second = root.path().join("second-workspace");
    let state_dir = root.path().join("state");
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    std::fs::create_dir_all(&state_dir).unwrap();
    let legacy = state_dir.join("history.txt");
    std::fs::write(&legacy, "/help issue151-legacy-secret\n").unwrap();

    let seeded =
        run_history_session_script(env!("CARGO_BIN_EXE_commandagent"), &first, &state_dir, true)
            .expect("script(1) PTY helper must be available");
    let seeded_text = String::from_utf8_lossy(&seeded.stdout).to_string()
        + &String::from_utf8_lossy(&seeded.stderr);
    assert!(seeded.status.success(), "output={seeded_text:?}");
    let first_history =
        commandagent::tui::history::workspace_history_path(&state_dir, &first).unwrap();
    assert!(
        std::fs::read_to_string(&first_history)
            .unwrap()
            .contains("issue151-workspace-secret")
    );

    let exercised = run_history_session_script(
        env!("CARGO_BIN_EXE_commandagent"),
        &second,
        &state_dir,
        false,
    )
    .expect("script(1) PTY helper must be available");
    let text = String::from_utf8_lossy(&exercised.stdout).to_string()
        + &String::from_utf8_lossy(&exercised.stderr);
    assert!(exercised.status.success(), "output={text:?}");
    for absent in ["issue151-workspace-secret", "issue151-legacy-secret"] {
        assert!(
            !text.contains(absent),
            "cross-workspace history leaked {absent:?}. output={text:?}"
        );
    }
    for expected in [
        "Executor model set to `executor-new`",
        "Executor provider set to `lm-studio`",
        "Profile set to `nextjs`",
        "Usage: /model <id>",
        "- Model: executor-new (repl)",
        "- Provider: lm-studio (repl)",
        "- Profile: nextjs (repl)",
        "\x1b[2J",
    ] {
        assert!(
            text.contains(expected),
            "missing {expected:?}. output={text:?}"
        );
    }
    assert!(
        text.matches("#### Current execution").count() >= 2,
        "/last did not re-render status. output={text:?}"
    );
    let current = text.find("#### Current execution").unwrap();
    let configuration = text[current..]
        .find("#### Session configuration")
        .map(|index| current + index)
        .unwrap();
    assert!(current < configuration, "output={text:?}");

    assert_eq!(
        std::fs::read_to_string(&legacy).unwrap(),
        "/help issue151-legacy-secret\n"
    );
    let second_history =
        commandagent::tui::history::workspace_history_path(&state_dir, &second).unwrap();
    assert_ne!(first_history, second_history);
    assert!(second_history.exists());
}

#[test]
#[ignore]
fn tui_pty_suppresses_planner_stream_with_spinner_and_footer_cleanup() {
    if commandagent::env_compat::var("COMMANDAGENT_PTY_TESTS")
        .ok()
        .as_deref()
        != Some("1")
        || cfg!(windows)
    {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_commandagent");

    // `/plan-steps` is a step planner and is not gated by D-3c, so it is sent
    // directly and exercises the `planner_step` command path.
    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join("state");
    let StreamingOllama {
        host,
        started: _started,
        completed: response_completed,
        disconnected: _disconnected,
        saw_stream,
        stop,
        server,
    } = start_streaming_ollama(1, StreamMode::Complete);
    let output = run_stream_script(
        bin,
        tmp.path(),
        &state_dir,
        &host,
        response_completed,
        "/plan-steps test",
        false,
    )
    .expect("script(1) PTY helper and streaming fake Ollama must be available");
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
    assert_suppressed_planner_stream(
        &output,
        "/plan-steps test",
        "planning steps",
        "step plan ready",
    );
    assert!(
        saw_stream.load(Ordering::SeqCst),
        "request did not enable stream for /plan-steps test"
    );

    // `/ultra-plan-run` is gated by D-3c, so it is driven through Gate 1 with a
    // plain-text request and `/confirm <hash>`, exactly like the Gate 4 test.
    // `--style compact` is carried into the confirmed request and keeps the
    // nextjs profile preset from short-circuiting the overall-plan planner, so
    // the `planner_ultra` stream path is still exercised.
    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join("state");
    let StreamingOllama {
        host,
        started: _started,
        completed: response_completed,
        disconnected: _disconnected,
        saw_stream,
        stop,
        server,
    } = start_streaming_ollama(3, StreamMode::Complete);
    let output = run_stream_script_gate_one(
        bin,
        tmp.path(),
        &state_dir,
        &host,
        response_completed,
        "--style compact スペースインベーダーゲームを作って",
    )
    .expect("script(1) PTY helper and streaming fake Ollama must be available");
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
    assert_suppressed_planner_stream(
        &output,
        "the confirmed plain-text request",
        "planning the overall plan",
        "overall plan ready",
    );
    assert!(
        saw_stream.load(Ordering::SeqCst),
        "confirmed request did not enable stream for the overall plan"
    );
}

fn assert_suppressed_planner_stream(
    output: &std::process::Output,
    label: &str,
    started: &str,
    completed: &str,
) {
    let text = String::from_utf8_lossy(&output.stdout).to_string()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "PTY command failed for {label}. output={text:?}"
    );
    assert!(
        !text.contains(r#"{"goal":"test","#),
        "planner stream JSON reached the terminal for {label}. output={text:?}"
    );
    assert!(
        !text.contains(r#""expected_result":"pass"}]}"#),
        "planner stream tail reached the terminal for {label}. output={text:?}"
    );
    assert!(
        text.contains(started) && text.contains(completed),
        "planner breadcrumbs were not preserved for {label}. output={text:?}"
    );
    assert!(
        text.contains("\r\x1b[2K"),
        "spinner was not cleared after {label}. output={text:?}"
    );
    assert!(
        text.contains("\x1b[r") && text.contains("commandagent>"),
        "footer/raw terminal cleanup did not restore the prompt after {label}. output={text:?}"
    );
    assert!(!text.contains("stream ended before"), "output={text:?}");
}

#[test]
#[ignore]
fn tui_pty_planner_stream_interrupt_cleans_spinner_footer_and_status() {
    if commandagent::env_compat::var("COMMANDAGENT_PTY_TESTS")
        .ok()
        .as_deref()
        != Some("1")
        || cfg!(windows)
    {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_commandagent");
    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join("state");
    let StreamingOllama {
        host,
        started,
        completed: _completed,
        disconnected: _disconnected,
        saw_stream,
        stop,
        server,
    } = start_streaming_ollama(1, StreamMode::HoldUntilClosed);
    let output = run_stream_script(
        bin,
        tmp.path(),
        &state_dir,
        &host,
        started,
        "/plan-steps interrupt-test",
        true,
    );
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
    let output = output.expect("script(1) PTY helper and streaming fake Ollama must be available");

    let text = String::from_utf8_lossy(&output.stdout).to_string()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "PTY command failed. output={text:?}"
    );
    assert!(
        saw_stream.load(Ordering::SeqCst),
        "request did not enable stream"
    );
    assert!(
        !text.contains(r#"{"goal":"test","#) && !text.contains(r#""expected_result":"pass"}]}"#),
        "interrupted planner stream reached the terminal. output={text:?}"
    );
    assert!(text.contains("planning steps"), "output={text:?}");
    assert!(
        text.contains("INTERRUPTED") && !text.contains("step plan ready"),
        "Ctrl-C did not interrupt the in-flight planner turn. output={text:?}"
    );
    assert!(
        text.contains("\r\x1b[2K"),
        "spinner was not cleared after Ctrl-C. output={text:?}"
    );
    assert!(
        text.contains("\x1b[r") && text.contains("commandagent>"),
        "footer/raw terminal cleanup did not restore the prompt after Ctrl-C. output={text:?}"
    );
    let status_output = text
        .rsplit_once("### Status")
        .map(|(_, suffix)| suffix)
        .unwrap_or_else(|| panic!("post-interrupt /status output was missing. output={text:?}"));
    assert!(
        !status_output.contains("[stopping: aborting current operation"),
        "stopping footer survived into the post-interrupt /status command. output={text:?}"
    );
    assert!(
        !status_output.contains("Current scope: interrupt requested"),
        "interrupt scope survived into the post-interrupt /status command. output={text:?}"
    );
}

#[test]
#[ignore]
fn tui_pty_planner_interrupt_closes_http_and_reaches_gate_four_within_one_second() {
    if commandagent::env_compat::var("COMMANDAGENT_PTY_TESTS")
        .ok()
        .as_deref()
        != Some("1")
        || cfg!(windows)
    {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_commandagent");
    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join("state");
    let StreamingOllama {
        host,
        started,
        completed: _completed,
        disconnected,
        saw_stream,
        stop,
        server,
    } = start_streaming_ollama(1, StreamMode::HoldUntilClosed);
    let run =
        run_gate_four_interrupt_script(bin, tmp.path(), &state_dir, &host, started, disconnected);
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
    let (output, times) =
        run.expect("script(1) PTY helper and interruptible fake Ollama must be available");
    let gate_four_elapsed = times
        .gate_four_seen
        .saturating_duration_since(times.ctrl_c_sent);
    let disconnect_elapsed = times
        .socket_eof
        .map(|eof| eof.saturating_duration_since(times.ctrl_c_sent));
    eprintln!(
        "interrupt timing: Ctrl-C -> Gate 4 marker {gate_four_elapsed:?}, \
         Ctrl-C -> server socket EOF {disconnect_elapsed:?}, limit {INTERRUPT_SLA:?}"
    );

    let text = String::from_utf8_lossy(&output.stdout).to_string()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "PTY command failed. output={text:?}"
    );
    assert!(
        saw_stream.load(Ordering::SeqCst),
        "planner request did not enable stream with --stream off"
    );
    let measured = format!(
        "Ctrl-C -> Gate 4 marker {gate_four_elapsed:?}; Ctrl-C -> server socket EOF \
         {disconnect_elapsed:?}; limit {INTERRUPT_SLA:?}"
    );
    assert!(
        gate_four_elapsed < INTERRUPT_SLA,
        "Gate 4 was not reached within the limit after Ctrl-C ({measured}). output={text:?}"
    );
    assert!(
        disconnect_elapsed.is_some_and(|elapsed| elapsed < INTERRUPT_SLA),
        "Ollama HTTP connection was not closed within the limit after Ctrl-C ({measured}). \
         output={text:?}"
    );
    assert!(
        text.contains("Gate 4") && text.to_ascii_lowercase().contains("interrupted"),
        "honest interrupted Gate 4 was not rendered. output={text:?}"
    );
    assert!(
        !text.contains(r#"{"goal":"test","#),
        "planner stream payload reached the terminal. output={text:?}"
    );
}

#[test]
#[ignore]
fn tui_pty_screen_state_preserves_long_accepted_goal_across_footer_modes() {
    if commandagent::env_compat::var("COMMANDAGENT_PTY_TESTS")
        .ok()
        .as_deref()
        != Some("1")
        || cfg!(windows)
    {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_commandagent");
    for (footer, no_color) in [(true, false), (true, true), (false, false), (false, true)] {
        let tmp = tempfile::tempdir().unwrap();
        let state_dir = tmp.path().join("state");
        let (host, completed, stop, server) = start_ultra_plan_ollama();
        let output = run_receipt_screen_script(
            bin,
            tmp.path(),
            &state_dir,
            &host,
            completed,
            footer,
            no_color,
        )
        .expect("script(1) PTY helper and fake Ollama must be available");
        stop.store(true, Ordering::SeqCst);
        server.join().unwrap();

        let text = String::from_utf8_lossy(&output.stdout).to_string()
            + &String::from_utf8_lossy(&output.stderr);
        let visible = normalize_screen_text(&text);
        assert!(
            output.status.success(),
            "PTY command failed (footer={footer}, no_color={no_color}). output={text:?}"
        );
        for expected in [
            "Unknown command: /hepl",
            "Did you mean /help?",
            "Accepted command",
            "- Command: /ultra-plan-run",
            "- Profile: nextjs (explicit)",
            "- Style: default (effective)",
            "- Prompt layout: legacy (effective)",
            "- Requested port: 3011 (goal)",
            "Active command: /ultra-plan-run",
            "── Phase 1/4: project-setup ──",
            "Current phase:",
            "Gate 4 — Failure and next action",
            "5. Stop reason",
            "phase scaffold failed",
        ] {
            assert!(
                visible.contains(expected),
                "missing {expected:?} (footer={footer}, no_color={no_color}). visible={visible:?} raw={text:?}"
            );
        }
        assert_eq!(
            visible.matches("Unknown command: /hepl").count(),
            1,
            "typo guidance was duplicated (footer={footer}, no_color={no_color}). visible={visible:?}"
        );
        assert_eq!(
            visible.matches("Gate 4 — Failure and next action").count(),
            1,
            "real failure was duplicated (footer={footer}, no_color={no_color}). visible={visible:?}"
        );
        assert!(!visible.contains("Terminal summary"), "visible={visible:?}");
        assert!(!visible.contains("error:"), "visible={visible:?}");
        assert!(
            visible.contains("あなたが考える最高に面白くかっこいいスペースインベーダーゲームを")
                && visible.contains("3011番ポートで作ってください"),
            "long CJK Goal was not preserved (footer={footer}, no_color={no_color}). visible={visible:?}"
        );
        assert_receipt_cursor_columns(&text, 72, footer, no_color);
        assert_eq!(
            text.contains("\x1b[1;"),
            footer,
            "footer scroll region mode mismatch. output={text:?}"
        );
        assert!(
            text.contains("\x1b]2;CommandAgent — Phase 1/4: project-setup\x07"),
            "phase title OSC 2 was missing (footer={footer}). output={text:?}"
        );
        assert!(
            text.contains("\x1b]2;\x07"),
            "empty title OSC 2 cleanup was missing (footer={footer}). output={text:?}"
        );
        if no_color {
            assert!(
                !text.contains("\x1b[2m"),
                "NO_COLOR emitted dim SGR: {text:?}"
            );
        }
    }
}

fn run_receipt_screen_script(
    bin: &str,
    cwd: &std::path::Path,
    state_dir: &std::path::Path,
    host: &str,
    _completed: mpsc::Receiver<()>,
    footer: bool,
    no_color: bool,
) -> std::io::Result<std::process::Output> {
    let mut args = queue_cli_args(cwd, state_dir, host);
    args.extend([
        "--stream".to_string(),
        "off".to_string(),
        "--profile".to_string(),
        "nextjs".to_string(),
        "--intent".to_string(),
        "create".to_string(),
    ]);
    if !footer {
        args.push("--no-footer".to_string());
    }
    let args = args
        .into_iter()
        .map(|arg| shell_quote(&arg))
        .collect::<Vec<_>>()
        .join(" ");
    // The terminal starts at 18x48 and is resized to 22x72 once the test
    // creates `resize-go`; the shell then creates `resize-done`. The shell poll
    // is bounded (1000 x 0.02s) and only waits for that file, so the resize is
    // ordered by the test rather than by a fixed sleep.
    let sync = tempfile::tempdir()?;
    let resize_go = sync.path().join("resize-go");
    let resize_done = sync.path().join("resize-done");
    let command_line = format!(
        "stty rows 18 cols 48; (i=0; while [ ! -e {go} ] && [ $i -lt 1000 ]; do sleep 0.02; i=$((i+1)); done; stty rows 22 cols 72 </dev/tty; : > {done}) & exec {} {args}",
        shell_quote(bin),
        go = shell_quote(&resize_go.to_string_lossy()),
        done = shell_quote(&resize_done.to_string_lossy()),
    );
    let mut command = script_command(&command_line);
    if no_color {
        command.env("NO_COLOR", "1");
    }
    let mut session = PtySession::spawn(command)?;
    let transcript = state_dir.join("boundary-transcript.md");
    session.wait_for_prompt(0, STARTUP_TIMEOUT)?;
    let mark = session.mark();
    session.send(b"/hepl\r")?;
    session.wait_for_text_then_prompt("Unknown command: /hepl", mark, STEP_TIMEOUT)?;
    std::fs::write(&resize_go, b"")?;
    session.wait_for_file(&resize_done, STEP_TIMEOUT)?;
    // The long CJK request is submitted as plain text; Gate 1 then owns the
    // dispatch, and the receipt records the resulting profile instead of the
    // old direct `/ultra-plan-run` command line.
    let mark = session.mark();
    let offset = file_len(&transcript);
    session.send(
        "あなたが考える最高に面白くかっこいいスペースインベーダーゲームを、CJKの長い説明を保ったまま3011番ポートで作ってください\r"
            .as_bytes(),
    )?;
    let card_hash = session.wait_for_gate_one_hash(&transcript, offset, STEP_TIMEOUT)?;
    session.wait_for_text_then_prompt("Gate 1", mark, STEP_TIMEOUT)?;
    let mark = session.mark();
    let offset = file_len(&transcript);
    session.send(format!("/confirm {card_hash}\r").as_bytes())?;
    session.wait_for_transcript_text(&transcript, "## Gate 4", offset, Duration::from_secs(60))?;
    session.wait_for_text_then_prompt("Failure and next action", mark, STEP_TIMEOUT)?;
    let mark = session.mark();
    session.send(b"/status\r")?;
    session.wait_for_text_then_prompt("Session configuration", mark, STEP_TIMEOUT)?;
    session.send(b"/exit\r")?;
    session.finish(Duration::from_secs(60))
}

fn start_ultra_plan_ollama() -> (
    String,
    mpsc::Receiver<()>,
    Arc<AtomicBool>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let host = format!("http://{}", listener.local_addr().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let (completed_tx, completed_rx) = mpsc::sync_channel(1);
    let handle = thread::spawn(move || {
        let mut chat_count = 0usize;
        while !thread_stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(1)))
                        .unwrap();
                    let Ok(request) = read_http_request(&mut stream) else {
                        continue;
                    };
                    if request.starts_with("GET /api/tags ") {
                        let body = r#"{"models":[{"name":"m"}]}"#;
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(response.as_bytes());
                        continue;
                    }
                    chat_count += 1;
                    thread::sleep(Duration::from_millis(700));
                    let content = concat!(
                        "goal: \"あなたが考える最高に面白くかっこいいスペースインベーダーゲームを、CJKの長い説明を保ったまま3011番ポートで作ってください\"\n",
                        "profile: \"nextjs\"\n",
                        "style: \"compact\"\n",
                        "intent: \"create\"\n",
                        "phases:\n",
                        "  - id: \"game-engine\"\n",
                        "    prompt: \"Implement the game engine\"\n",
                        "  - id: \"verify\"\n",
                        "    prompt: \"Verify the game\"\n"
                    );
                    let body = serde_json::json!({
                        "message": {"role": "assistant", "content": content},
                        "done": true
                    })
                    .to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                    if chat_count == 4 {
                        let _ = completed_tx.try_send(());
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    (host, completed_rx, stop, handle)
}

fn normalize_screen_text(value: &str) -> String {
    let mut plain = String::new();
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if chars.peek() == Some(&'[') {
                let _ = chars.next();
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
            continue;
        }
        if ch == '\r' {
            plain.push('\n');
        } else if ch == '\n' || !ch.is_control() {
            plain.push(ch);
        }
    }
    plain.lines().map(str::trim_start).collect::<String>()
}

fn assert_receipt_cursor_columns(
    transcript: &str,
    terminal_cols: usize,
    footer: bool,
    no_color: bool,
) {
    const FIELDS: [&str; 8] = [
        "- Input: ",
        "- Command: ",
        "- Goal: ",
        "- Profile: ",
        "- Style: ",
        "- Prompt layout: ",
        "- Requested port: ",
        "- Run ID: ",
    ];

    let receipt_start = transcript
        .find("Accepted command")
        .unwrap_or_else(|| panic!("accepted receipt missing. output={transcript:?}"));
    let run_id_start = receipt_start
        + transcript[receipt_start..]
            .find("- Run ID: ")
            .unwrap_or_else(|| panic!("receipt run ID missing. output={transcript:?}"));
    let receipt_end = transcript[run_id_start..]
        .find('\n')
        .map_or(transcript.len(), |offset| run_id_start + offset + 1);
    let receipt = &transcript[receipt_start..receipt_end];
    let mut field_seen = [false; FIELDS.len()];
    let mut continuation_seen = [false; FIELDS.len()];
    let mut continuation_indent = None;
    let mut current_field = None;
    let mut line_offset = 0;

    for raw_line in receipt.split_inclusive('\n') {
        let line = raw_line
            .strip_suffix('\n')
            .unwrap_or(raw_line)
            .strip_suffix('\r')
            .unwrap_or(raw_line.strip_suffix('\n').unwrap_or(raw_line));
        let leading_spaces = line.bytes().take_while(|byte| *byte == b' ').count();
        let content = &line[leading_spaces..];
        assert!(!content.is_empty(), "empty receipt line in {receipt:?}");

        let content_index = receipt_start + line_offset + leading_spaces;
        let actual_column = cursor_column_at(transcript, content_index, terminal_cols);
        assert_eq!(
            actual_column, leading_spaces,
            "receipt line started in the wrong terminal column (footer={footer}, no_color={no_color}, line={line:?}, expected_column={leading_spaces}, actual_column={actual_column}). output={transcript:?}"
        );

        if content == "Accepted command" {
            assert_eq!(leading_spaces, 0, "receipt heading was indented: {line:?}");
        } else if let Some((index, prefix)) = FIELDS
            .iter()
            .enumerate()
            .find(|(_, prefix)| content.starts_with(*prefix))
        {
            assert_eq!(
                leading_spaces, 0,
                "top-level receipt field was indented: {line:?}"
            );
            field_seen[index] = true;
            current_field = Some(index);
            continuation_indent = Some(commandagent::util::display_width(prefix));
        } else {
            let expected_indent = continuation_indent
                .unwrap_or_else(|| panic!("orphaned receipt continuation: {line:?}"));
            assert_eq!(
                leading_spaces, expected_indent,
                "receipt continuation had the wrong intentional indentation: {line:?}"
            );
            continuation_seen[current_field.expect("continuation field is set")] = true;
        }
        line_offset += raw_line.len();
    }

    for (index, field) in FIELDS.iter().enumerate() {
        assert!(
            field_seen[index],
            "missing top-level receipt field {field:?} (footer={footer}, no_color={no_color}). receipt={receipt:?}"
        );
    }
    for index in [0, 2] {
        assert!(
            continuation_seen[index],
            "long CJK receipt field did not exercise continuation indentation for {:?} (footer={footer}, no_color={no_color}). receipt={receipt:?}",
            FIELDS[index]
        );
    }
}

fn cursor_column_at(transcript: &str, target: usize, terminal_cols: usize) -> usize {
    assert!(transcript.is_char_boundary(target));
    assert!(terminal_cols > 0);
    let bytes = transcript.as_bytes();
    let mut index = 0;
    let mut column = 0;
    let mut saved_column = 0;

    while index < target {
        if bytes[index] == b'\x1b' {
            if bytes.get(index + 1) == Some(&b'[') {
                let Some(final_offset) = bytes[index + 2..]
                    .iter()
                    .position(|byte| (b'@'..=b'~').contains(byte))
                else {
                    break;
                };
                let final_index = index + 2 + final_offset;
                let parameters = &transcript[index + 2..final_index];
                match bytes[final_index] {
                    b'H' | b'f' => {
                        column = csi_parameter(parameters, 1, 1).saturating_sub(1);
                    }
                    b'G' | b'`' => {
                        column = csi_parameter(parameters, 0, 1).saturating_sub(1);
                    }
                    b'C' | b'a' => {
                        column = column.saturating_add(csi_parameter(parameters, 0, 1));
                    }
                    b'D' => {
                        column = column.saturating_sub(csi_parameter(parameters, 0, 1));
                    }
                    b'E' | b'F' => column = 0,
                    b's' => saved_column = column,
                    b'u' => column = saved_column,
                    _ => {}
                }
                index = final_index + 1;
                continue;
            }
            if bytes.get(index + 1) == Some(&b']') {
                index += 2;
                while index < target {
                    if bytes[index] == b'\x07' {
                        index += 1;
                        break;
                    }
                    if bytes[index] == b'\x1b' && bytes.get(index + 1) == Some(&b'\\') {
                        index += 2;
                        break;
                    }
                    index += 1;
                }
                continue;
            }
            index = (index + 2).min(bytes.len());
            continue;
        }

        let ch = transcript[index..]
            .chars()
            .next()
            .expect("index remains on a UTF-8 boundary");
        match ch {
            '\r' => column = 0,
            '\n' => {}
            '\u{8}' => column = column.saturating_sub(1),
            '\t' => column = ((column / 8) + 1) * 8,
            ch if !ch.is_control() => {
                column = (column + commandagent::util::char_display_width(ch)) % terminal_cols;
            }
            _ => {}
        }
        index += ch.len_utf8();
    }
    column
}

fn csi_parameter(parameters: &str, index: usize, default: usize) -> usize {
    parameters
        .split(';')
        .nth(index)
        .and_then(|value| {
            value
                .trim_start_matches(|ch: char| !ch.is_ascii_digit())
                .parse()
                .ok()
        })
        .filter(|value| *value > 0)
        .unwrap_or(default)
}

fn run_stream_script(
    bin: &str,
    cwd: &std::path::Path,
    state_dir: &std::path::Path,
    host: &str,
    signal: mpsc::Receiver<()>,
    planner_command: &str,
    interrupt: bool,
) -> std::io::Result<std::process::Output> {
    let mut command = script_command(&queue_command_line(bin, cwd, state_dir, host));
    command.env("COMMANDAGENT_NO_MARKDOWN", "1");
    let mut session = PtySession::spawn(command)?;
    session.wait_for_prompt(0, STARTUP_TIMEOUT)?;
    let mark = session.mark();
    session.send(format!("{planner_command}\n").as_bytes())?;
    session.wait_for_signal(
        &signal,
        "planner response signal at fake Ollama",
        STEP_TIMEOUT,
    )?;
    if interrupt {
        session.send(CTRL_C)?;
        session.wait_for_text_then_prompt("INTERRUPTED", mark, STEP_TIMEOUT)?;
        let mark = session.mark();
        session.send(b"/status\n")?;
        session.wait_for_text_then_prompt("### Status", mark, STEP_TIMEOUT)?;
    } else {
        session.wait_for_text_then_prompt("step plan ready", mark, STEP_TIMEOUT)?;
    }
    session.send(b"/exit\n")?;
    session.finish(Duration::from_secs(20))
}

fn run_stream_script_gate_one(
    bin: &str,
    cwd: &std::path::Path,
    state_dir: &std::path::Path,
    host: &str,
    completed: mpsc::Receiver<()>,
    request: &str,
) -> std::io::Result<std::process::Output> {
    let mut command = script_command(&queue_command_line(bin, cwd, state_dir, host));
    command.env("COMMANDAGENT_NO_MARKDOWN", "1");
    let mut session = PtySession::spawn(command)?;
    session.wait_for_prompt(0, STARTUP_TIMEOUT)?;
    let transcript = state_dir.join("boundary-transcript.md");
    let mark = session.mark();
    let offset = file_len(&transcript);
    session.send(format!("{request}\r").as_bytes())?;
    let card_hash = session.wait_for_gate_one_hash(&transcript, offset, STEP_TIMEOUT)?;
    session.wait_for_text_then_prompt("Gate 1", mark, STEP_TIMEOUT)?;
    let mark = session.mark();
    session.send(format!("/confirm {card_hash}\r").as_bytes())?;
    session.wait_for_signal(
        &completed,
        "overall plan response at fake Ollama",
        STEP_TIMEOUT,
    )?;
    session.wait_for_text_then_prompt("overall plan ready", mark, STEP_TIMEOUT)?;
    session.send(b"/exit\r")?;
    session.finish(Duration::from_secs(20))
}

fn run_gate_four_interrupt_script(
    bin: &str,
    cwd: &std::path::Path,
    state_dir: &std::path::Path,
    host: &str,
    started: mpsc::Receiver<()>,
    disconnected: mpsc::Receiver<Instant>,
) -> std::io::Result<(std::process::Output, InterruptTimes)> {
    let mut args = queue_cli_args(cwd, state_dir, host);
    args.extend(["--stream".to_string(), "off".to_string()]);
    let args = args
        .into_iter()
        .map(|arg| shell_quote(&arg))
        .collect::<Vec<_>>()
        .join(" ");
    let command_line = format!("stty rows 24 cols 120; exec {} {args}", shell_quote(bin));
    let mut command = script_command(&command_line);
    command.env("COMMANDAGENT_NO_MARKDOWN", "1");
    let mut session = PtySession::spawn(command)?;
    session.wait_for_prompt(0, STARTUP_TIMEOUT)?;
    let transcript = state_dir.join("boundary-transcript.md");
    let mark = session.mark();
    let offset = file_len(&transcript);
    session.send(b"Fix a Next.js compile error\n")?;
    let card_hash = session.wait_for_gate_one_hash(&transcript, offset, STEP_TIMEOUT)?;
    session.wait_for_text_then_prompt("Gate 1", mark, STEP_TIMEOUT)?;
    session.send(format!("/confirm {card_hash}\n").as_bytes())?;
    session.wait_for_signal(&started, "planner call at fake Ollama", STEP_TIMEOUT)?;

    // The planner stream has started (the mock sent its first chunk and holds
    // the stream open). Only a Gate 4 written after the interrupt counts; the
    // offset is taken before the clock starts. The waits below are setup
    // ceilings that let the three instants be observed; the one-second
    // contract is asserted by the caller from the recorded instants.
    let offset = file_len(&transcript);
    let mark = session.mark();
    let ctrl_c_sent = Instant::now();
    session.send(CTRL_C)?;
    let gate_four_seen =
        session.wait_for_transcript_text_at(&transcript, "## Gate 4", offset, STEP_TIMEOUT)?;
    // The EOF instant was taken on the mock thread; receiving it here later
    // does not move it.
    let socket_eof = disconnected.recv_timeout(STEP_TIMEOUT).ok();
    session.wait_for_text_then_prompt("Gate 4", mark, STEP_TIMEOUT)?;
    session.send(b"/exit\r")?;
    let output = session.finish(Duration::from_secs(20))?;
    Ok((
        output,
        InterruptTimes {
            ctrl_c_sent,
            gate_four_seen,
            socket_eof,
        },
    ))
}

struct StreamingOllama {
    host: String,
    started: mpsc::Receiver<()>,
    completed: mpsc::Receiver<()>,
    /// Instant at which the server thread read the socket EOF.
    disconnected: mpsc::Receiver<Instant>,
    saw_stream: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    server: thread::JoinHandle<()>,
}

/// How the fake planner stream ends after its first chunk.
#[derive(Clone, Copy)]
enum StreamMode {
    /// Send the rest after a short pause and finish.
    Complete,
    /// Hold the stream open until the client closes the socket (recorded as an
    /// EOF instant) or the test stops the server; only then is the rest sent.
    HoldUntilClosed,
}

/// Poll interval of the held stream for the stop flag. A client close wakes the
/// blocking read at once, so this never delays the EOF instant.
const HOLD_POLL: Duration = Duration::from_millis(20);

/// Setup bound on how long a held stream waits for the client to close it.
const HOLD_CAP: Duration = Duration::from_secs(30);

fn start_streaming_ollama(completion_after: usize, stream_mode: StreamMode) -> StreamingOllama {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let host = format!("http://{}", listener.local_addr().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let saw_stream = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let thread_saw_stream = Arc::clone(&saw_stream);
    let (started_tx, started_rx) = mpsc::sync_channel(1);
    let (completed_tx, completed_rx) = mpsc::sync_channel(1);
    let (disconnected_tx, disconnected_rx) = mpsc::sync_channel(1);
    let handle = thread::spawn(move || {
        let mut chat_count = 0usize;
        while !thread_stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(1)))
                        .unwrap();
                    let Ok(request) = read_http_request(&mut stream) else {
                        continue;
                    };
                    if request.starts_with("GET /api/tags ") {
                        let body = r#"{"models":[{"name":"m"}]}"#;
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(response.as_bytes());
                        continue;
                    }
                    chat_count += 1;
                    if request.contains(r#""stream":true"#) {
                        thread_saw_stream.store(true, Ordering::SeqCst);
                    }
                    let first = serde_json::json!({
                        "message": {"role": "assistant", "content": "{\"goal\":\"test\","},
                        "done": false
                    })
                    .to_string()
                        + "\n";
                    let second = serde_json::json!({
                        "message": {"role": "assistant", "content": "\"steps\":[{\"id\":\"s1\",\"kind\":\"report\",\"instruction\":\"say done\",\"expected_paths\":[],\"verify\":[],\"expected_result\":\"pass\"}]}"},
                        "done": false
                    })
                    .to_string()
                        + "\n";
                    let terminal = "{\"done\":true}\n";
                    let total = first.len() + second.len() + terminal.len();
                    let headers = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(headers.as_bytes());
                    let _ = stream.write_all(first.as_bytes());
                    let _ = stream.flush();
                    let _ = started_tx.try_send(());
                    match stream_mode {
                        StreamMode::Complete => thread::sleep(Duration::from_millis(300)),
                        StreamMode::HoldUntilClosed => {
                            // Keep the stream open until the client really
                            // closes the socket. The EOF instant is taken
                            // here, on the server thread, by the read that
                            // sees it; the parent only receives it.
                            stream.set_read_timeout(Some(HOLD_POLL)).unwrap();
                            let hold_deadline = Instant::now() + HOLD_CAP;
                            let mut closed = false;
                            while !thread_stop.load(Ordering::SeqCst)
                                && Instant::now() < hold_deadline
                            {
                                let mut probe = [0_u8; 1];
                                match stream.read(&mut probe) {
                                    Ok(0) => closed = true,
                                    Ok(_) => {}
                                    Err(error)
                                        if matches!(
                                            error.kind(),
                                            std::io::ErrorKind::WouldBlock
                                                | std::io::ErrorKind::TimedOut
                                                | std::io::ErrorKind::Interrupted
                                        ) => {}
                                    Err(_) => closed = true,
                                }
                                if closed {
                                    let _ = disconnected_tx.try_send(Instant::now());
                                    break;
                                }
                            }
                            if closed {
                                continue;
                            }
                        }
                    }
                    let _ = stream.write_all(second.as_bytes());
                    let _ = stream.write_all(terminal.as_bytes());
                    let _ = stream.flush();
                    if chat_count == completion_after {
                        let _ = completed_tx.try_send(());
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    StreamingOllama {
        host,
        started: started_rx,
        completed: completed_rx,
        disconnected: disconnected_rx,
        saw_stream,
        stop,
        server: handle,
    }
}

fn run_queue_script(
    bin: &str,
    cwd: &std::path::Path,
    state_dir: &std::path::Path,
    host: &str,
    chat_started: mpsc::Receiver<()>,
) -> std::io::Result<std::process::Output> {
    if cfg!(target_os = "macos") {
        run_queue_script_bsd(bin, cwd, state_dir, host, chat_started)
    } else {
        run_queue_script_linux(bin, cwd, state_dir, host, chat_started)
    }
}

fn run_history_session_script(
    bin: &str,
    cwd: &std::path::Path,
    state_dir: &std::path::Path,
    seed: bool,
) -> std::io::Result<std::process::Output> {
    let args = [
        "--yes".to_string(),
        "--cwd".to_string(),
        cwd.to_string_lossy().into_owned(),
        "--state-dir".to_string(),
        state_dir.to_string_lossy().into_owned(),
        "--provider".to_string(),
        "ollama".to_string(),
        "--model".to_string(),
        "executor-old".to_string(),
        "--planner-provider".to_string(),
        "ollama".to_string(),
        "--planner-model".to_string(),
        "planner-fixed".to_string(),
        "--ollama-host".to_string(),
        "http://127.0.0.1:9".to_string(),
        "--chat-timeout-secs".to_string(),
        "1".to_string(),
        "--chat-retries".to_string(),
        "0".to_string(),
        "--no-footer".to_string(),
    ]
    .into_iter()
    .map(|arg| shell_quote(&arg))
    .collect::<Vec<_>>()
    .join(" ");
    let command_line = format!("stty rows 24 cols 80; exec {} {args}", shell_quote(bin));
    let mut command = script_command(&command_line);
    command
        .env("COMMANDAGENT_NO_SPINNER", "1")
        .env("COMMANDAGENT_NO_INTERRUPT", "1")
        .env("COMMANDAGENT_NO_MARKDOWN", "1")
        .env("NO_COLOR", "1");
    let mut session = PtySession::spawn(command)?;
    session.wait_for_prompt(0, STARTUP_TIMEOUT)?;
    if seed {
        let mark = session.mark();
        session.send(b"/help issue151-workspace-secret\r")?;
        session.wait_for_text_then_prompt("unknown help topic", mark, STEP_TIMEOUT)?;
    } else {
        // Type the first command in two chunks; the first chunk must reach the
        // line editor (echoed) before the rest completes the line.
        let mark = session.mark();
        session.send(b"/h")?;
        session.wait_for_text("/h", mark, STEP_TIMEOUT)?;
        session.send(b"elp\r")?;
        session.wait_for_text_then_prompt("Commands:", mark, STEP_TIMEOUT)?;
        for (line, output) in [
            (b"/model executor-new\r".as_slice(), "Executor model set to"),
            (b"/provider lm-studio\r", "Executor provider set to"),
            (b"/profile nextjs\r", "Profile set to"),
            (b"/help model\r", "Usage: /model <id>"),
            (b"/status\r", "Session configuration"),
            (b"/clear\r", "\x1b[2J"),
            (b"/last\r", "Current execution"),
        ] {
            let mark = session.mark();
            session.send(line)?;
            session.wait_for_text_then_prompt(output, mark, STEP_TIMEOUT)?;
        }
    }
    session.send(b"/exit\r")?;
    session.finish(Duration::from_secs(30))
}

fn run_queue_script_bsd(
    bin: &str,
    cwd: &std::path::Path,
    state_dir: &std::path::Path,
    host: &str,
    chat_started: mpsc::Receiver<()>,
) -> std::io::Result<std::process::Output> {
    let command_line = queue_command_line(bin, cwd, state_dir, host);
    let mut command = std::process::Command::new("script");
    command
        .arg("-q")
        .arg("/dev/null")
        .arg("/bin/sh")
        .arg("-c")
        .arg(command_line);
    run_queue_child(command, chat_started)
}

fn run_queue_script_linux(
    bin: &str,
    cwd: &std::path::Path,
    state_dir: &std::path::Path,
    host: &str,
    chat_started: mpsc::Receiver<()>,
) -> std::io::Result<std::process::Output> {
    let command_line = queue_command_line(bin, cwd, state_dir, host);
    let mut command = std::process::Command::new("script");
    command
        .arg("-q")
        .arg("-c")
        .arg(command_line)
        .arg("/dev/null");
    run_queue_child(command, chat_started)
}

fn queue_command_line(
    bin: &str,
    cwd: &std::path::Path,
    state_dir: &std::path::Path,
    host: &str,
) -> String {
    let args = queue_cli_args(cwd, state_dir, host)
        .into_iter()
        .map(|arg| shell_quote(&arg))
        .collect::<Vec<_>>()
        .join(" ");
    format!("stty rows 24 cols 120; exec {} {args}", shell_quote(bin))
}

fn queue_cli_args(cwd: &std::path::Path, state_dir: &std::path::Path, host: &str) -> Vec<String> {
    vec![
        "--yes".to_string(),
        "--cwd".to_string(),
        cwd.to_string_lossy().into_owned(),
        "--state-dir".to_string(),
        state_dir.to_string_lossy().into_owned(),
        "--provider".to_string(),
        "ollama".to_string(),
        "--model".to_string(),
        "m".to_string(),
        "--planner-provider".to_string(),
        "ollama".to_string(),
        "--planner-model".to_string(),
        "m".to_string(),
        "--ollama-host".to_string(),
        host.to_string(),
        "--chat-timeout-secs".to_string(),
        "3".to_string(),
        "--chat-retries".to_string(),
        "0".to_string(),
    ]
}

fn run_queue_child(
    mut command: std::process::Command,
    chat_started: mpsc::Receiver<()>,
) -> std::io::Result<std::process::Output> {
    command
        .env("COMMANDAGENT_NO_SPINNER", "1")
        .env("COMMANDAGENT_NO_MARKDOWN", "1");
    let mut session = PtySession::spawn(command)?;
    session.wait_for_prompt(0, STARTUP_TIMEOUT)?;
    session.send(b"/model-probe\n")?;
    session.wait_for_signal(
        &chat_started,
        "model probe request at fake Ollama",
        STEP_TIMEOUT,
    )?;
    // The probe is now in flight, so each line is queued behind it. The footer
    // notice confirms a line was queued before the next one is sent.
    for (line, queued) in [
        (b"/help\r".as_slice(), "queued: /help"),
        (b"/status\r", "queued: /status"),
    ] {
        let mark = session.mark();
        session.send(line)?;
        session.wait_for_text(queued, mark, STEP_TIMEOUT)?;
    }
    session.send(b"/exit\r")?;
    session.finish(Duration::from_secs(30))
}

fn start_delayed_ollama() -> (
    String,
    mpsc::Receiver<()>,
    Arc<AtomicBool>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let host = format!("http://{}", listener.local_addr().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = stop.clone();
    let (started_tx, started_rx) = mpsc::sync_channel(1);
    let handle = thread::spawn(move || {
        let mut first_chat = true;
        while !thread_stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(1)))
                        .unwrap();
                    let Ok(request) = read_http_request(&mut stream) else {
                        continue;
                    };
                    let body = if request.starts_with("GET /api/tags ") {
                        r#"{"models":[{"name":"m"}]}"#
                    } else {
                        if first_chat {
                            first_chat = false;
                            let _ = started_tx.try_send(());
                            thread::sleep(Duration::from_millis(700));
                        }
                        r#"{"message":{"role":"assistant","content":"probe response"}}"#
                    };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    (host, started_rx, stop, handle)
}

fn run_startup_diagnostic_script(
    bin: &str,
    cwd: &std::path::Path,
    state_dir: &std::path::Path,
    host: &str,
    model: &str,
) -> std::io::Result<std::process::Output> {
    let args = [
        "--yes".to_string(),
        "--cwd".to_string(),
        cwd.to_string_lossy().into_owned(),
        "--state-dir".to_string(),
        state_dir.to_string_lossy().into_owned(),
        "--provider".to_string(),
        "ollama".to_string(),
        "--model".to_string(),
        model.to_string(),
        "--planner-provider".to_string(),
        "ollama".to_string(),
        "--planner-model".to_string(),
        model.to_string(),
        "--ollama-host".to_string(),
        host.to_string(),
        "--no-footer".to_string(),
    ]
    .into_iter()
    .map(|arg| shell_quote(&arg))
    .collect::<Vec<_>>()
    .join(" ");
    let command_line = format!("exec {} {args}", shell_quote(bin));
    let mut command = script_command(&command_line);
    command
        .env("COMMANDAGENT_NO_SPINNER", "1")
        .env("COMMANDAGENT_NO_INTERRUPT", "1")
        .env("COMMANDAGENT_NO_MARKDOWN", "1");
    let mut session = PtySession::spawn(command)?;
    session.wait_for_prompt(0, STARTUP_TIMEOUT)?;
    session.send(b"/exit\n")?;
    session.finish(Duration::from_secs(20))
}

fn start_tags_only_ollama() -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let host = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let (mut stream, _) = loop {
            match listener.accept() {
                Ok(connection) => break connection,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "startup probe did not reach fake Ollama"
                    );
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("fake Ollama accept failed: {error}"),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let request = read_http_request(&mut stream)
            .expect("fake Ollama must receive the complete startup probe request");
        assert!(request.starts_with("GET /api/tags "), "request={request:?}");
        let body = r#"{"models":[{"name":"installed:latest"}]}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    (host, server)
}

fn start_classifier_ollama() -> (
    String,
    mpsc::Receiver<()>,
    Arc<AtomicBool>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let host = format!("http://{}", listener.local_addr().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let (classified_tx, classified_rx) = mpsc::sync_channel(1);
    let server = thread::spawn(move || {
        while !thread_stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(1)))
                        .unwrap();
                    let Ok(request) = read_http_request(&mut stream) else {
                        continue;
                    };
                    let body = if request.starts_with("GET /api/tags ") {
                        r#"{"models":[{"name":"m"}]}"#.to_string()
                    } else {
                        thread::sleep(Duration::from_millis(700));
                        serde_json::json!({
                            "message": {
                                "role": "assistant",
                                "content": r#"{"profile":"python-cli","intent":"create","family":"filter"}"#
                            },
                            "done": true
                        })
                        .to_string()
                    };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                    if !request.starts_with("GET /api/tags ") {
                        let _ = classified_tx.try_send(());
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    (host, classified_rx, stop, server)
}

fn run_classifier_script(
    bin: &str,
    cwd: &std::path::Path,
    state_dir: &std::path::Path,
    host: &str,
    classified: mpsc::Receiver<()>,
) -> std::io::Result<std::process::Output> {
    let mut command = script_command(&queue_command_line(bin, cwd, state_dir, host));
    command
        .env("COMMANDAGENT_NO_MARKDOWN", "1")
        .env_remove("LC_ALL")
        .env_remove("LC_MESSAGES")
        .env("LANG", "ja_JP.UTF-8");
    let mut session = PtySession::spawn(command)?;
    session.wait_for_prompt(0, STARTUP_TIMEOUT)?;
    let mark = session.mark();
    session.send(b"create a CLI\n")?;
    session.wait_for_signal(
        &classified,
        "classifier request at fake Ollama",
        STEP_TIMEOUT,
    )?;
    session.wait_for_text_then_prompt("Gate 1 — 実行前の確認", mark, STEP_TIMEOUT)?;
    session.send(b"/exit\n")?;
    session.finish(Duration::from_secs(20))
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn run_first_run_script(
    bin: &str,
    cwd: &std::path::Path,
    home: &std::path::Path,
    state_dir: &std::path::Path,
) -> std::io::Result<std::process::Output> {
    let command_line = format!(
        "exec {} --yes --cwd {} --state-dir {} --no-footer",
        shell_quote(bin),
        shell_quote(&cwd.to_string_lossy()),
        shell_quote(&state_dir.to_string_lossy())
    );
    let mut command = script_command(&command_line);
    command
        .env("HOME", home)
        .env("XDG_STATE_HOME", state_dir)
        .env("COMMANDAGENT_NO_SPINNER", "1")
        .env("COMMANDAGENT_NO_INTERRUPT", "1")
        .env("COMMANDAGENT_NO_MARKDOWN", "1");
    let mut session = PtySession::spawn(command)?;
    session.wait_for_prompt(0, STARTUP_TIMEOUT)?;
    let mark = session.mark();
    session.send(b"/plan-run first request\n")?;
    session.wait_for_text_then_prompt(
        "Gate 1 confirmation is required before execution.",
        mark,
        STEP_TIMEOUT,
    )?;
    session.send(b"/exit\n")?;
    session.finish(Duration::from_secs(20))
}

const QUICKSTART_MODEL: &str = "issue-1601-fake-model";

const QUICKSTART_FILES: &[(&str, &str)] = &[
    (
        "pyproject.toml",
        "[project]\nname = \"demo-cli\"\nversion = \"0.1.0\"\nrequires-python = \">=3.9\"\n\n[project.scripts]\ndemo-cli = \"demo_cli.main:main\"\n",
    ),
    ("src/demo_cli/__init__.py", ""),
    (
        "src/demo_cli/main.py",
        "import sys\n\n\ndef main() -> int:\n    data = sys.stdin.read()\n    value = data.strip() or \"empty\"\n    print(f\"demo: {value}\")\n    return 0\n\n\nif __name__ == \"__main__\":\n    raise SystemExit(main())\n",
    ),
    (
        "README.md",
        "# demo-cli\n\nA small CLI that reads stdin and prints a line.\n\n```\npython3 -m demo_cli.main\npython3 -m demo_cli.main --help\n```\n",
    ),
];

const QUICKSTART_ULTRA_PLAN: &str = "goal: \"Create a CLI --pattern filter command\"\nprofile: \"python-cli\"\nstyle: \"default\"\nintent: \"create\"\nphases:\n  - id: \"phase-1\"\n    prompt: \"Create the python-cli app\"\n  - id: \"phase-2\"\n    prompt: \"Verify the python-cli app\"\n";

const QUICKSTART_STEP_PLAN: &str = r#"{"goal":"Create a CLI --pattern filter command","steps":[{"id":"write-app","kind":"implement","expected_result":"pass","instruction":"Write the app files","expected_paths":["pyproject.toml","src/demo_cli/__init__.py","src/demo_cli/main.py","README.md"],"verify":[]}]}"#;

const FULL_RUN_FILES: &[(&str, &str)] = &[
    (
        "pyproject.toml",
        "[project]\nname = \"demo-cli\"\nversion = \"0.1.0\"\nrequires-python = \">=3.9\"\n\n[project.scripts]\ndemo-cli = \"app.main:main\"\n",
    ),
    (
        "src/app/main.py",
        "import argparse\nimport sys\n\n\ndef main() -> int:\n    parser = argparse.ArgumentParser(description=\"Print stdin with a prefix.\")\n    parser.parse_args()\n    data = sys.stdin.read().strip()\n    value = data or \"empty\"\n    print(f\"demo: {value}\")\n    return 0\n\n\nif __name__ == \"__main__\":\n    raise SystemExit(main())\n",
    ),
    (
        "README.md",
        "# demo-cli\n\nA small CLI that reads standard input and prints a prefixed line.\n\n## Usage\n\n```sh\npython3 src/app/main.py\ndemo: empty\n```\n\nThe command reads standard input and prints it with a `demo:` prefix.\n",
    ),
];

const FULL_RUN_STEP_PLAN: &str = r#"{"goal":"Create a CLI --pattern filter command","steps":[{"id":"write-app","kind":"implement","expected_result":"pass","instruction":"Write the app files","expected_paths":["pyproject.toml","src/app/main.py","README.md"],"verify":[]}]}"#;

struct QuickstartProvider {
    base_url: String,
    stop: Arc<AtomicBool>,
    server: Option<thread::JoinHandle<()>>,
}

impl Drop for QuickstartProvider {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
    }
}

fn quickstart_text_reply(content: &str) -> String {
    serde_json::json!({
        "id": "chatcmpl-issue1601",
        "object": "chat.completion",
        "model": QUICKSTART_MODEL,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": content},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 20, "completion_tokens": 5},
    })
    .to_string()
}

fn quickstart_tool_reply(arguments: &serde_json::Value, call_id: usize) -> String {
    serde_json::json!({
        "id": "chatcmpl-issue1601",
        "object": "chat.completion",
        "model": QUICKSTART_MODEL,
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "id": format!("call-issue1601-{call_id}"),
                    "type": "function",
                    "function": {"name": "Write", "arguments": arguments.to_string()},
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {"prompt_tokens": 20, "completion_tokens": 5},
    })
    .to_string()
}

fn start_quickstart_provider(workspace: &std::path::Path) -> QuickstartProvider {
    start_provider_with_files(workspace, QUICKSTART_FILES, QUICKSTART_STEP_PLAN)
}

fn start_full_provider(workspace: &std::path::Path) -> QuickstartProvider {
    start_provider_with_files(workspace, FULL_RUN_FILES, FULL_RUN_STEP_PLAN)
}

fn start_provider_with_files(
    workspace: &std::path::Path,
    files: &'static [(&'static str, &'static str)],
    step_plan: &'static str,
) -> QuickstartProvider {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let workspace = workspace.to_path_buf();
    let server = thread::spawn(move || {
        let mut call_id = 0usize;
        while !thread_stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let Ok(request) = read_http_request(&mut stream) else {
                        continue;
                    };
                    let (head, body) = request
                        .split_once("\r\n\r\n")
                        .unwrap_or((request.as_str(), ""));
                    let first = head.lines().next().unwrap_or_default();
                    let path = first.split_whitespace().nth(1).unwrap_or_default();
                    let reply = if first.starts_with("GET ") && path.ends_with("/models") {
                        serde_json::json!({"object": "list", "data": [{"id": QUICKSTART_MODEL}]})
                            .to_string()
                    } else if first.starts_with("POST ") {
                        let parsed: serde_json::Value =
                            serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
                        let messages = parsed["messages"].as_array().cloned().unwrap_or_default();
                        let joined = messages
                            .iter()
                            .filter_map(|message| message["content"].as_str())
                            .collect::<Vec<_>>()
                            .join("\n");
                        if joined.contains("D-3c route proposal classifier") {
                            quickstart_text_reply(
                                r#"{"profile":"python-cli","intent":"create","family":"filter"}"#,
                            )
                        } else if joined.contains("ultra planner") {
                            quickstart_text_reply(QUICKSTART_ULTRA_PLAN)
                        } else if joined.contains("deterministic planning component") {
                            quickstart_text_reply(step_plan)
                        } else if messages.last().and_then(|message| message["role"].as_str())
                            == Some("tool")
                        {
                            let missing = files
                                .iter()
                                .find(|entry| !workspace.join(entry.0).is_file())
                                .copied();
                            match missing {
                                Some((relative, content)) => {
                                    call_id += 1;
                                    quickstart_tool_reply(
                                        &serde_json::json!({
                                            "path": relative,
                                            "content": content,
                                        }),
                                        call_id,
                                    )
                                }
                                None => quickstart_text_reply("done"),
                            }
                        } else {
                            let (relative, content) = files[0];
                            call_id += 1;
                            quickstart_tool_reply(
                                &serde_json::json!({
                                    "path": relative,
                                    "content": content,
                                }),
                                call_id,
                            )
                        }
                    } else {
                        "{}".to_string()
                    };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                        reply.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    QuickstartProvider {
        base_url,
        stop,
        server: Some(server),
    }
}

fn run_quickstart_script(
    bin: &str,
    workspace: &std::path::Path,
    home: &std::path::Path,
    state_dir: &std::path::Path,
    base_url: &str,
) -> std::io::Result<std::process::Output> {
    let args = [
        "--cwd".to_string(),
        workspace.to_string_lossy().into_owned(),
        "--state-dir".to_string(),
        state_dir.to_string_lossy().into_owned(),
        "--provider".to_string(),
        "openai-compatible".to_string(),
        "--base-url".to_string(),
        format!("{base_url}/v1"),
        "--model".to_string(),
        QUICKSTART_MODEL.to_string(),
        "--planner-provider".to_string(),
        "openai-compatible".to_string(),
        "--planner-model".to_string(),
        QUICKSTART_MODEL.to_string(),
        "--chat-timeout-secs".to_string(),
        "30".to_string(),
        "--chat-retries".to_string(),
        "0".to_string(),
        "--max-iterations".to_string(),
        "12".to_string(),
        "--stream".to_string(),
        "off".to_string(),
        "--no-footer".to_string(),
    ]
    .into_iter()
    .map(|arg| shell_quote(&arg))
    .collect::<Vec<_>>()
    .join(" ");
    let command_line = format!("stty rows 24 cols 120; exec {} {args}", shell_quote(bin));
    let mut command = script_command(&command_line);
    command
        .env("HOME", home)
        .env("XDG_STATE_HOME", state_dir)
        .env("COMMANDAGENT_NO_SPINNER", "1")
        .env("COMMANDAGENT_NO_INTERRUPT", "1")
        .env("COMMANDAGENT_NO_MARKDOWN", "1")
        .env_remove("OPENAI_API_KEY")
        .env_remove("LC_ALL")
        .env_remove("LC_MESSAGES")
        .env("LANG", "en_US.UTF-8");
    let mut session = PtySession::spawn(command)?;
    session.wait_for_prompt(0, STARTUP_TIMEOUT)?;
    let mark = session.mark();
    session.send(b"Create a CLI --pattern filter command\r")?;
    session.wait_for_text_then_prompt("Gate 1", mark, STEP_TIMEOUT)?;
    let confirm_mark = session.mark();
    session.send(b"y\r")?;
    session.wait_for_prompt(confirm_mark, Duration::from_secs(30))?;
    session.send(b"/exit\r")?;
    session.finish(Duration::from_secs(30))
}

fn run_setup_question_script(
    bin: &str,
    cwd: &std::path::Path,
    home: &std::path::Path,
    state_dir: &std::path::Path,
) -> std::io::Result<std::process::Output> {
    let command_line = format!(
        "exec {} --cwd {} --state-dir {} --no-footer",
        shell_quote(bin),
        shell_quote(&cwd.to_string_lossy()),
        shell_quote(&state_dir.to_string_lossy())
    );
    let mut command = script_command(&command_line);
    command
        .env("HOME", home)
        .env("XDG_STATE_HOME", state_dir)
        .env("COMMANDAGENT_NO_SPINNER", "1")
        .env("COMMANDAGENT_NO_INTERRUPT", "1")
        .env("COMMANDAGENT_NO_MARKDOWN", "1");
    let mut session = PtySession::spawn(command)?;
    session.wait_for_text("設定を始めますか [Y/n] ", 0, STARTUP_TIMEOUT)?;
    let mark = session.mark();
    session.send(b"n\n")?;
    session.wait_for_prompt(mark, STEP_TIMEOUT)?;
    session.send(b"/exit\n")?;
    session.finish(Duration::from_secs(20))
}

fn configure_repl_state_environment(
    command: &mut std::process::Command,
    home: &std::path::Path,
    xdg_state: &std::path::Path,
) {
    command
        .env("HOME", home)
        .env("XDG_STATE_HOME", xdg_state)
        .env_remove("COMMANDAGENT_EVAL_EVENTS")
        .env("COMMANDAGENT_NO_SPINNER", "1")
        .env("COMMANDAGENT_NO_INTERRUPT", "1")
        .env("COMMANDAGENT_NO_MARKDOWN", "1");
}

fn repl_cli_command_line(
    bin: &str,
    cwd: &std::path::Path,
    state_dir: &std::path::Path,
    host: &str,
    extra: &[&str],
) -> String {
    let mut args = queue_cli_args(cwd, state_dir, host);
    args.extend(extra.iter().map(|arg| (*arg).to_string()));
    let args = args
        .into_iter()
        .map(|arg| shell_quote(&arg))
        .collect::<Vec<_>>()
        .join(" ");
    format!("stty rows 24 cols 120; exec {} {args}", shell_quote(bin))
}

fn run_repl_confirm_then_exit_script(
    bin: &str,
    cwd: &std::path::Path,
    state_dir: &std::path::Path,
    home: &std::path::Path,
    xdg_state: &std::path::Path,
    host: &str,
) -> std::io::Result<std::process::Output> {
    let command_line = repl_cli_command_line(
        bin,
        cwd,
        state_dir,
        host,
        &[
            "--stream",
            "off",
            "--profile",
            "nextjs",
            "--intent",
            "create",
            "--no-footer",
        ],
    );
    let mut command = script_command(&command_line);
    configure_repl_state_environment(&mut command, home, xdg_state);
    let mut session = PtySession::spawn(command)?;
    session.wait_for_prompt(0, STARTUP_TIMEOUT)?;
    let transcript = state_dir.join("boundary-transcript.md");
    let mark = session.mark();
    let offset = file_len(&transcript);
    session.send(
        "あなたが考える最高に面白くかっこいいスペースインベーダーゲームを、CJKの長い説明を保ったまま3011番ポートで作ってください\r"
            .as_bytes(),
    )?;
    let card_hash = session.wait_for_gate_one_hash(&transcript, offset, STEP_TIMEOUT)?;
    session.wait_for_text_then_prompt("Gate 1", mark, STEP_TIMEOUT)?;
    let mark = session.mark();
    let offset = file_len(&transcript);
    session.send(format!("/confirm {card_hash}\r").as_bytes())?;
    session.wait_for_transcript_text(&transcript, "## Gate 4", offset, Duration::from_secs(60))?;
    session.wait_for_text_then_prompt("Failure and next action", mark, STEP_TIMEOUT)?;
    session.send(b"/exit\r")?;
    session.finish(Duration::from_secs(60))
}

fn run_repl_restart_script(
    bin: &str,
    cwd: &std::path::Path,
    state_dir: &std::path::Path,
    home: &std::path::Path,
    xdg_state: &std::path::Path,
    host: &str,
) -> std::io::Result<std::process::Output> {
    let command_line = repl_cli_command_line(bin, cwd, state_dir, host, &["--no-footer"]);
    let mut command = script_command(&command_line);
    configure_repl_state_environment(&mut command, home, xdg_state);
    let mut session = PtySession::spawn(command)?;
    session.wait_for_prompt(0, STARTUP_TIMEOUT)?;
    session.send(b"/exit\r")?;
    session.finish(Duration::from_secs(20))
}

const REOPEN_RUN_ID: &str = "01a2b2c6-4c5b-70f1-bc54-7ee25afdb99b";

#[test]
#[ignore]
fn tui_pty_same_session_request_after_finished_runs() {
    if commandagent::env_compat::var("COMMANDAGENT_PTY_TESTS")
        .ok()
        .as_deref()
        != Some("1")
        || cfg!(windows)
    {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_commandagent");
    let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    let scene = commandagent::env_compat::var("COMMANDAGENT_PTY_SCENE")
        .ok()
        .filter(|value| !value.is_empty());
    let scenes: Vec<(&str, FirstRunKind)> = match scene.as_deref() {
        None => vec![
            ("failed", FirstRunKind::Failed),
            ("interrupted", FirstRunKind::Interrupted),
            ("full", FirstRunKind::Full),
            ("refused", FirstRunKind::Refused),
            ("reopen_run", FirstRunKind::ReopenRun),
            ("reopen_cancel", FirstRunKind::ReopenCancel),
            ("open_middle", FirstRunKind::OpenMiddle),
            ("directive_failed", FirstRunKind::DirectiveFailed),
        ],
        Some("failed") => vec![("failed", FirstRunKind::Failed)],
        Some("interrupted") => vec![("interrupted", FirstRunKind::Interrupted)],
        Some("full") => vec![("full", FirstRunKind::Full)],
        Some("refused") => vec![("refused", FirstRunKind::Refused)],
        Some("reopen_run") => vec![("reopen_run", FirstRunKind::ReopenRun)],
        Some("reopen_cancel") => vec![("reopen_cancel", FirstRunKind::ReopenCancel)],
        Some("open_middle") => vec![("open_middle", FirstRunKind::OpenMiddle)],
        Some("directive_failed") => vec![("directive_failed", FirstRunKind::DirectiveFailed)],
        Some(other) => panic!("unknown COMMANDAGENT_PTY_SCENE {other:?}"),
    };
    for (label, first_kind) in scenes {
        let tmp = tempfile::Builder::new()
            .prefix(&format!("issue1607-pty-{label}-"))
            .tempdir_in(&scratch)
            .unwrap();
        let home = tmp.path().join("home");
        let xdg_state = tmp.path().join("xdg-state");
        let state_dir = tmp.path().join("state");
        let workspace = tmp.path().join("workspace");
        for dir in [&home, &xdg_state, &state_dir, &workspace] {
            std::fs::create_dir_all(dir).unwrap();
        }
        init_git_workspace(&workspace);
        let output = match first_kind {
            FirstRunKind::Failed => {
                run_failed_two_request_script(bin, &workspace, &state_dir, &home, &xdg_state)
            }
            FirstRunKind::Interrupted => {
                run_interrupted_two_request_script(bin, &workspace, &state_dir, &home, &xdg_state)
            }
            FirstRunKind::Full => {
                run_full_two_request_script(bin, &workspace, &state_dir, &home, &xdg_state)
            }
            FirstRunKind::Refused => {
                run_refused_route_script(bin, &workspace, &state_dir, &home, &xdg_state)
            }
            FirstRunKind::ReopenRun => run_reopen_script(bin, &workspace, &home, &xdg_state, false),
            FirstRunKind::ReopenCancel => {
                run_reopen_script(bin, &workspace, &home, &xdg_state, true)
            }
            FirstRunKind::OpenMiddle => {
                run_open_middle_script(bin, &workspace, &state_dir, &home, &xdg_state)
            }
            FirstRunKind::DirectiveFailed => {
                run_directive_failed_script(bin, &workspace, &state_dir, &home, &xdg_state)
            }
        };
        let output = output.unwrap_or_else(|error| panic!("{label} PTY script failed: {error}"));
        let text = String::from_utf8_lossy(&output.stdout).to_string()
            + &String::from_utf8_lossy(&output.stderr);
        let transcript_path = if matches!(
            first_kind,
            FirstRunKind::ReopenRun | FirstRunKind::ReopenCancel
        ) {
            workspace
                .join(".commandagent/runs")
                .join(REOPEN_RUN_ID)
                .join("state/boundary-transcript.md")
        } else {
            state_dir.join("boundary-transcript.md")
        };
        let transcript = std::fs::read_to_string(transcript_path).unwrap_or_default();
        assert!(
            output.status.success(),
            "{label} two-request PTY failed. output={text:?}"
        );
        if label == "refused" {
            assert!(
                !text.contains("Note: new run event stream:"),
                "refused route showed a new-stream notice. output={text:?}"
            );
            assert_eq!(
                transcript.matches("## Gate 1 proposal").count(),
                1,
                "refused route produced a second Gate 1 card: {transcript}"
            );
        } else {
            assert_second_request_seen(&text, &transcript, label);
        }
        assert_no_internal_state(&text, label);
        assert_no_internal_state(&transcript, label);
        let runs: Vec<_> = collect_run_events(&workspace);
        assert!(
            runs.len() >= 2,
            "{label}: expected a separate event stream for the second request, got {runs:?}. output={text:?}"
        );
        let confirmed_counts: Vec<usize> = runs
            .iter()
            .map(|path| {
                std::fs::read_to_string(path)
                    .unwrap_or_default()
                    .matches("\"event\":\"route_confirmed\"")
                    .count()
            })
            .collect();
        let required_confirmed =
            if matches!(label, "reopen_cancel" | "refused" | "directive_failed") {
                1
            } else {
                2
            };
        assert!(
            confirmed_counts.iter().filter(|count| **count > 0).count() >= required_confirmed,
            "{label}: expected {required_confirmed} confirmed stream(s): {confirmed_counts:?}"
        );
        assert!(
            runs.iter().any(|path| {
                std::fs::read_to_string(path)
                    .unwrap_or_default()
                    .contains("\"event\":\"tui_command_stop\"")
            }),
            "{label}: no run stop was recorded"
        );
    }
}

#[derive(Clone, Copy)]
enum FirstRunKind {
    Failed,
    Interrupted,
    Full,
    Refused,
    ReopenRun,
    ReopenCancel,
    OpenMiddle,
    DirectiveFailed,
}

fn assert_second_request_seen(text: &str, transcript: &str, label: &str) {
    assert!(
        text.contains("Note: new run event stream:"),
        "{label}: rotated run notice was not shown. output={text:?}"
    );
    assert!(
        !text
            .contains("Route remains typed unknown; correct or clarify the request before Gate 1:"),
        "{label}: second request was refused as typed unknown. output={text:?}"
    );
    assert!(
        transcript.matches("## Gate 1 proposal").count() >= 2,
        "{label}: second Gate 1 card was not recorded. transcript={transcript:?}"
    );
}

fn assert_no_internal_state(text: &str, label: &str) {
    for forbidden in [
        "FailureReady(",
        "AcceptanceReady(",
        "UnmeasuredComplete(",
        "TerminalPresentation {",
        "card_hash:",
        "Route remains typed unknown; correct or clarify the request before Gate 1:",
    ] {
        assert!(
            !text.contains(forbidden),
            "{label}: internal state text {forbidden:?} reached the screen or transcript. text={text:?}"
        );
    }
}

fn collect_run_events(workspace: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut paths = Vec::new();
    let runs = workspace.join(".commandagent/runs");
    if let Ok(entries) = std::fs::read_dir(&runs) {
        for entry in entries.flatten() {
            let events = entry.path().join("events.jsonl");
            if events.is_file() {
                paths.push(events);
            }
        }
    }
    paths.sort();
    paths
}

fn init_git_workspace(workspace: &std::path::Path) {
    let status = std::process::Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(workspace)
        .status()
        .expect("git init workspace");
    assert!(
        status.success(),
        "git init failed for {}",
        workspace.display()
    );
}

fn sha256_file(path: &std::path::Path) -> String {
    let bytes =
        std::fs::read(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let digest = Sha256::digest(&bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn snapshot_paths(paths: &[std::path::PathBuf]) -> Vec<(std::path::PathBuf, String)> {
    paths
        .iter()
        .map(|path| (path.clone(), sha256_file(path)))
        .collect()
}

fn assert_snapshots_unchanged(snapshots: &[(std::path::PathBuf, String)], label: &str) {
    for (path, expected) in snapshots {
        assert_eq!(
            sha256_file(path),
            *expected,
            "{label}: finished record changed: {}",
            path.display()
        );
    }
}

fn assert_summary_isolated(events: &std::path::Path, workspace: &std::path::Path, label: &str) {
    let summary_path = events.with_file_name("summary.md");
    let summary = std::fs::read_to_string(&summary_path)
        .unwrap_or_else(|error| panic!("{label}: read {}: {error}", summary_path.display()));
    let own_id = events
        .parent()
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let runs_dir = workspace.join(".commandagent/runs");
    if let Ok(entries) = std::fs::read_dir(&runs_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(id) = name.to_str() else { continue };
            if id != own_id {
                assert!(
                    !summary.contains(id),
                    "{label}: {} lists other run directory {id}: {summary}",
                    summary_path.display()
                );
            }
        }
    }
}

fn assert_only_first_run_confirmed(workspace: &std::path::Path, label: &str) {
    let confirmed_streams = collect_run_events(workspace)
        .iter()
        .filter(|path| {
            std::fs::read_to_string(path)
                .unwrap_or_default()
                .contains("\"event\":\"route_confirmed\"")
        })
        .count();
    assert_eq!(
        confirmed_streams, 1,
        "{label}: second run dispatched before its own confirmation"
    );
}

fn first_run_events_and_sheet(
    workspace: &std::path::Path,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let runs = collect_run_events(workspace);
    let events = runs
        .first()
        .cloned()
        .unwrap_or_else(|| panic!("no first run events under {}", workspace.display()));
    let sheet_dir = workspace.parent().unwrap().join("state/boundary-sheets");
    let sheet = std::fs::read_dir(&sheet_dir)
        .ok()
        .and_then(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .find(|path| path.extension().and_then(|value| value.to_str()) == Some("md"))
        })
        .unwrap_or_else(|| panic!("no first run sheet under {}", sheet_dir.display()));
    (events, sheet)
}

fn assert_run_stop_status(events: &std::path::Path, expected: &str, label: &str) {
    let text = std::fs::read_to_string(events).unwrap_or_default();
    let stop = text
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|event| {
            event.get("event").and_then(|value| value.as_str()) == Some("tui_command_stop")
        })
        .unwrap_or_else(|| panic!("{label}: run stream has no tui_command_stop: {text}"));
    assert_eq!(
        stop.get("status").and_then(|value| value.as_str()),
        Some(expected),
        "{label}: unexpected first-run stop: {stop}"
    );
}

fn repl_two_request_command_line(
    bin: &str,
    cwd: &std::path::Path,
    state_dir: &std::path::Path,
    host: &str,
    extra: &[&str],
) -> String {
    let mut args = queue_cli_args(cwd, state_dir, host);
    args.extend(extra.iter().map(|arg| (*arg).to_string()));
    let args = args
        .into_iter()
        .map(|arg| shell_quote(&arg))
        .collect::<Vec<_>>()
        .join(" ");
    format!("stty rows 24 cols 120; exec {} {args}", shell_quote(bin))
}

fn confirm_and_wait_gate_four(
    session: &mut PtySession,
    transcript: &std::path::Path,
    card_hash: &str,
) -> std::io::Result<()> {
    let mark = session.mark();
    let offset = file_len(transcript);
    session.send(format!("/confirm {card_hash}\r").as_bytes())?;
    session.wait_for_transcript_text(transcript, "## Gate 4", offset, Duration::from_secs(90))?;
    session.wait_for_text_then_prompt("Failure and next action", mark, Duration::from_secs(90))?;
    Ok(())
}

fn second_request_until_new_card(
    session: &mut PtySession,
    transcript: &std::path::Path,
    request: &str,
) -> std::io::Result<String> {
    let mark = session.mark();
    let offset = file_len(transcript);
    session.send(request.as_bytes())?;
    session.wait_for_text("Note: new run event stream:", mark, Duration::from_secs(30))?;
    session.wait_for_text_then_prompt("Gate 1", mark, STEP_TIMEOUT)?;
    session.wait_for_gate_one_hash(transcript, offset, STEP_TIMEOUT)
}

fn wait_for_terminal_gate(
    session: &mut PtySession,
    transcript: &std::path::Path,
    from: usize,
    timeout: Duration,
) -> std::io::Result<()> {
    session.poll_until("terminal Gate 3 or Gate 4 in transcript", timeout, |_| {
        let text = std::fs::read_to_string(transcript).unwrap_or_default();
        let tail = text.get(from..).unwrap_or_default();
        (tail.contains("## Gate 3")
            || tail.contains("## Gate 4")
            || tail.contains("## Unmeasured completion"))
        .then_some(())
    })
}

fn run_failed_two_request_script(
    bin: &str,
    workspace: &std::path::Path,
    state_dir: &std::path::Path,
    home: &std::path::Path,
    xdg_state: &std::path::Path,
) -> std::io::Result<std::process::Output> {
    let (host, _completed, stop, server) = start_ultra_plan_ollama();
    let request = "あなたが考える最高に面白くかっこいいスペースインベーダーゲームを、CJKの長い説明を保ったまま3011番ポートで作ってください\r";
    let command_line = repl_two_request_command_line(
        bin,
        workspace,
        state_dir,
        &host,
        &[
            "--stream",
            "off",
            "--profile",
            "nextjs",
            "--intent",
            "create",
            "--no-footer",
        ],
    );
    let mut command = script_command(&command_line);
    configure_repl_state_environment(&mut command, home, xdg_state);
    let result = (|| {
        let mut session = PtySession::spawn(command)?;
        session.wait_for_prompt(0, STARTUP_TIMEOUT)?;
        let transcript = state_dir.join("boundary-transcript.md");
        let mark = session.mark();
        let offset = file_len(&transcript);
        session.send(request.as_bytes())?;
        let first_hash = session.wait_for_gate_one_hash(&transcript, offset, STEP_TIMEOUT)?;
        session.wait_for_text_then_prompt("Gate 1", mark, STEP_TIMEOUT)?;
        confirm_and_wait_gate_four(&mut session, &transcript, &first_hash)?;
        let (old_events, old_sheet) = first_run_events_and_sheet(workspace);
        assert_run_stop_status(&old_events, "failed", "failed");
        let old_summary = old_events.with_file_name("summary.md");
        assert!(old_summary.is_file(), "failed run has no summary.md");
        let old_events_bytes = std::fs::read(&old_events).unwrap();
        let old_sheet_bytes = std::fs::read(&old_sheet).unwrap();
        assert_summary_isolated(&old_events, workspace, "failed first");
        let first_snapshots =
            snapshot_paths(&[old_events.clone(), old_summary.clone(), old_sheet.clone()]);
        let second_hash = second_request_until_new_card(&mut session, &transcript, request)?;
        assert_eq!(
            std::fs::read(&old_events).unwrap(),
            old_events_bytes,
            "failed run stream changed before the second confirmation"
        );
        assert_eq!(
            std::fs::read(&old_sheet).unwrap(),
            old_sheet_bytes,
            "failed run sheet changed before the second confirmation"
        );
        assert_snapshots_unchanged(&first_snapshots, "failed before second confirmation");
        assert_only_first_run_confirmed(workspace, "failed");
        confirm_and_wait_gate_four(&mut session, &transcript, &second_hash)?;
        assert_eq!(
            std::fs::read(&old_events).unwrap(),
            old_events_bytes,
            "failed run stream changed after the second run"
        );
        assert_eq!(
            std::fs::read(&old_sheet).unwrap(),
            old_sheet_bytes,
            "failed run sheet changed after the second run"
        );
        let second_events = collect_run_events(workspace)
            .into_iter()
            .find(|path| path != &old_events)
            .expect("second failed run events");
        let second_summary = second_events.with_file_name("summary.md");
        assert!(
            second_summary.is_file(),
            "second failed run has no summary.md"
        );
        assert_summary_isolated(&second_events, workspace, "failed second");
        let second_snapshots = snapshot_paths(&[second_events, second_summary]);
        let mut all_snapshots = first_snapshots;
        all_snapshots.extend(second_snapshots);
        assert!(
            std::fs::read_dir(state_dir.join("boundary-sheets"))
                .unwrap()
                .flatten()
                .any(|entry| entry.file_name().to_string_lossy().contains("-run-")),
            "the repeated card hash did not get a rotated sheet name"
        );
        session.send(b"/exit\r")?;
        let output = session.finish(Duration::from_secs(30))?;
        assert_snapshots_unchanged(&all_snapshots, "failed after exit");
        assert_eq!(
            std::fs::read(&old_sheet).unwrap(),
            old_sheet_bytes,
            "REPL exit changed the failed run's sheet"
        );
        Ok(output)
    })();
    stop.store(true, Ordering::SeqCst);
    let _ = server.join();
    result
}

fn start_interrupt_then_fail_ollama() -> (
    String,
    mpsc::Receiver<()>,
    Arc<AtomicBool>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let host = format!("http://{}", listener.local_addr().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let (started_tx, started_rx) = mpsc::sync_channel(1);
    let handle = thread::spawn(move || {
        let mut chat_count = 0usize;
        while !thread_stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(1)))
                        .unwrap();
                    let Ok(request) = read_http_request(&mut stream) else {
                        continue;
                    };
                    if request.starts_with("GET /api/tags ") {
                        let body = r#"{"models":[{"name":"m"}]}"#;
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(response.as_bytes());
                        continue;
                    }
                    chat_count += 1;
                    if chat_count == 1 {
                        let first = serde_json::json!({
                            "message": {"role": "assistant", "content": "{\"goal\":\"test\","},
                            "done": false
                        })
                        .to_string()
                            + "\n";
                        let second = serde_json::json!({
                            "message": {"role": "assistant", "content": "\"steps\":[{\"id\":\"s1\",\"kind\":\"report\",\"instruction\":\"say done\",\"expected_paths\":[],\"verify\":[],\"expected_result\":\"pass\"}]}"},
                            "done": false
                        })
                        .to_string()
                            + "\n";
                        let terminal = "{\"done\":true}\n";
                        let total = first.len() + second.len() + terminal.len();
                        let headers = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                        );
                        let _ = stream.write_all(headers.as_bytes());
                        let _ = stream.write_all(first.as_bytes());
                        let _ = stream.flush();
                        let _ = started_tx.try_send(());
                        stream
                            .set_read_timeout(Some(Duration::from_millis(20)))
                            .unwrap();
                        let deadline = Instant::now() + Duration::from_secs(30);
                        while !thread_stop.load(Ordering::SeqCst) && Instant::now() < deadline {
                            let mut probe = [0_u8; 1];
                            match stream.read(&mut probe) {
                                Ok(0) => break,
                                Ok(_) => {}
                                Err(error)
                                    if matches!(
                                        error.kind(),
                                        std::io::ErrorKind::WouldBlock
                                            | std::io::ErrorKind::TimedOut
                                            | std::io::ErrorKind::Interrupted
                                    ) => {}
                                Err(_) => break,
                            }
                        }
                        continue;
                    }
                    let body = r#"{"error":"issue1607 second run failed"}"#;
                    let response = format!(
                        "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    (host, started_rx, stop, handle)
}

fn run_interrupted_two_request_script(
    bin: &str,
    workspace: &std::path::Path,
    state_dir: &std::path::Path,
    home: &std::path::Path,
    xdg_state: &std::path::Path,
) -> std::io::Result<std::process::Output> {
    let (host, started, stop, server) = start_interrupt_then_fail_ollama();
    let request = "Fix a Next.js compile error\r";
    let command_line = repl_two_request_command_line(
        bin,
        workspace,
        state_dir,
        &host,
        &["--stream", "off", "--no-footer"],
    );
    let mut command = script_command(&command_line);
    configure_repl_state_environment(&mut command, home, xdg_state);
    command.env_remove("COMMANDAGENT_NO_INTERRUPT");
    let result = (|| {
        let mut session = PtySession::spawn(command)?;
        session.wait_for_prompt(0, STARTUP_TIMEOUT)?;
        let transcript = state_dir.join("boundary-transcript.md");
        let mark = session.mark();
        let offset = file_len(&transcript);
        session.send(request.as_bytes())?;
        let first_hash = session.wait_for_gate_one_hash(&transcript, offset, STEP_TIMEOUT)?;
        session.wait_for_text_then_prompt("Gate 1", mark, STEP_TIMEOUT)?;
        let mark = session.mark();
        let offset = file_len(&transcript);
        session.send(format!("/confirm {first_hash}\r").as_bytes())?;
        session.wait_for_signal(&started, "planner call at fake Ollama", STEP_TIMEOUT)?;
        session.send(CTRL_C)?;
        session.wait_for_transcript_text(&transcript, "## Gate 4", offset, STEP_TIMEOUT)?;
        session.wait_for_text_then_prompt("Gate 4", mark, STEP_TIMEOUT)?;
        let (old_events, old_sheet) = first_run_events_and_sheet(workspace);
        assert_run_stop_status(&old_events, "interrupted", "interrupted");
        let old_events_bytes = std::fs::read(&old_events).unwrap();
        let old_sheet_bytes = std::fs::read(&old_sheet).unwrap();
        let old_summary = old_events.with_file_name("summary.md");
        assert!(old_summary.is_file(), "interrupted run has no summary.md");
        assert_summary_isolated(&old_events, workspace, "interrupted first");
        let snapshots = snapshot_paths(&[old_events.clone(), old_summary, old_sheet.clone()]);
        let _second_cancelled_card =
            second_request_until_new_card(&mut session, &transcript, request)?;
        assert_eq!(
            std::fs::read(&old_events).unwrap(),
            old_events_bytes,
            "interrupted run stream changed before the second confirmation"
        );
        assert_eq!(
            std::fs::read(&old_sheet).unwrap(),
            old_sheet_bytes,
            "interrupted run sheet changed before the second confirmation"
        );
        assert_snapshots_unchanged(&snapshots, "interrupted before cancel");
        assert!(
            collect_run_events(workspace).len() >= 2,
            "cancelled card did not create its own run directory"
        );
        let mark = session.mark();
        session.send(b"n\r")?;
        session.wait_for_text_then_prompt(
            "Cancelled the pending Gate 1 card",
            mark,
            STEP_TIMEOUT,
        )?;
        assert_snapshots_unchanged(&snapshots, "interrupted after cancel");
        assert_summary_isolated(&old_events, workspace, "interrupted after cancel");
        let third_hash = second_request_until_new_card(&mut session, &transcript, request)?;
        assert_ne!(third_hash, "");
        confirm_and_wait_gate_four(&mut session, &transcript, &third_hash)?;
        assert_snapshots_unchanged(&snapshots, "interrupted after third run");
        assert_summary_isolated(&old_events, workspace, "interrupted after third run");
        session.send(b"/exit\r")?;
        let output = session.finish(Duration::from_secs(30))?;
        assert_snapshots_unchanged(&snapshots, "interrupted after exit");
        assert_eq!(
            std::fs::read(&old_sheet).unwrap(),
            old_sheet_bytes,
            "REPL exit changed the interrupted run's sheet"
        );
        Ok(output)
    })();
    stop.store(true, Ordering::SeqCst);
    let _ = server.join();
    result
}

fn run_full_two_request_script(
    bin: &str,
    workspace: &std::path::Path,
    state_dir: &std::path::Path,
    home: &std::path::Path,
    xdg_state: &std::path::Path,
) -> std::io::Result<std::process::Output> {
    let provider = start_full_provider(workspace);
    let command_line =
        repl_quickstart_command_line(bin, workspace, state_dir, &provider.base_url, &[]);
    let mut command = script_command(&command_line);
    command
        .env("HOME", home)
        .env("XDG_STATE_HOME", xdg_state)
        .env("COMMANDAGENT_NO_SPINNER", "1")
        .env("COMMANDAGENT_NO_INTERRUPT", "1")
        .env("COMMANDAGENT_NO_MARKDOWN", "1")
        .env_remove("OPENAI_API_KEY")
        .env_remove("COMMANDAGENT_EVAL_EVENTS")
        .env_remove("LC_ALL")
        .env_remove("LC_MESSAGES")
        .env("LANG", "en_US.UTF-8");
    let result = (|| {
        let mut session = PtySession::spawn(command)?;
        session.wait_for_prompt(0, STARTUP_TIMEOUT)?;
        let transcript = state_dir.join("boundary-transcript.md");
        let request = "Create a CLI --pattern filter command\r";
        let mark = session.mark();
        let offset = file_len(&transcript);
        session.send(request.as_bytes())?;
        let first_hash = session.wait_for_gate_one_hash(&transcript, offset, STEP_TIMEOUT)?;
        session.wait_for_text_then_prompt("Gate 1", mark, STEP_TIMEOUT)?;
        let mark = session.mark();
        let offset = file_len(&transcript);
        session.send(format!("/confirm {first_hash}\r").as_bytes())?;
        wait_for_terminal_gate(&mut session, &transcript, offset, Duration::from_secs(90))?;
        session.wait_for_prompt(mark, Duration::from_secs(90))?;
        let first_events = first_run_events_and_sheet(workspace);
        let old_events_bytes = std::fs::read(&first_events.0).unwrap();
        let old_events_text = String::from_utf8_lossy(&old_events_bytes).to_string();
        let transcript_text = std::fs::read_to_string(&transcript).unwrap_or_default();
        assert!(
            old_events_text.contains("\"assurance_level\":\"full\""),
            "first run was not a full run: events={old_events_text} transcript_tail={:?}",
            &transcript_text[transcript_text.len().saturating_sub(1800)..]
        );
        let old_summary = first_events.0.with_file_name("summary.md");
        assert!(old_summary.is_file(), "full run has no summary.md");
        assert_summary_isolated(&first_events.0, workspace, "full first");
        let old_sheet_bytes = std::fs::read(&first_events.1).unwrap();
        let first_snapshots =
            snapshot_paths(&[first_events.0.clone(), old_summary, first_events.1.clone()]);
        let second_hash = second_request_until_new_card(&mut session, &transcript, request)?;
        assert_eq!(
            std::fs::read(&first_events.0).unwrap(),
            old_events_bytes,
            "full run stream changed before the second confirmation"
        );
        assert_eq!(
            std::fs::read(&first_events.1).unwrap(),
            old_sheet_bytes,
            "full run sheet changed before the second confirmation"
        );
        assert_snapshots_unchanged(&first_snapshots, "full before second confirmation");
        assert_only_first_run_confirmed(workspace, "full");
        let mark = session.mark();
        let offset = file_len(&transcript);
        session.send(format!("/confirm {second_hash}\r").as_bytes())?;
        wait_for_terminal_gate(&mut session, &transcript, offset, Duration::from_secs(90))?;
        session.wait_for_prompt(mark, Duration::from_secs(90))?;
        assert_ne!(second_hash, "");
        let second_events = collect_run_events(workspace)
            .into_iter()
            .find(|path| path != &first_events.0)
            .expect("second full run events");
        let second_summary = second_events.with_file_name("summary.md");
        assert!(
            second_summary.is_file(),
            "second full run has no summary.md"
        );
        assert_summary_isolated(&second_events, workspace, "full second");
        let second_summary_text = std::fs::read_to_string(&second_summary).unwrap();
        assert!(
            [
                "pyproject.toml",
                "README.md",
                "src/app/main.py",
                "output.txt"
            ]
            .iter()
            .any(|needle| second_summary_text.contains(needle)),
            "second full summary lacks its own changed file: {second_summary_text}"
        );
        let second_snapshots = snapshot_paths(&[second_events.clone(), second_summary]);
        assert_snapshots_unchanged(&first_snapshots, "full after second run");
        let _third_cancelled_card =
            second_request_until_new_card(&mut session, &transcript, request)?;
        let third_events = collect_run_events(workspace)
            .into_iter()
            .find(|path| path != &first_events.0 && path != &second_events)
            .expect("third cancelled card run events");
        let third_id = third_events
            .parent()
            .and_then(|path| path.file_name())
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string();
        let mark = session.mark();
        session.send(b"n\r")?;
        session.wait_for_text_then_prompt(
            "Cancelled the pending Gate 1 card",
            mark,
            STEP_TIMEOUT,
        )?;
        for summary in [
            first_events.0.with_file_name("summary.md"),
            second_events.with_file_name("summary.md"),
        ] {
            let text = std::fs::read_to_string(&summary).unwrap();
            assert!(
                !text.contains(&third_id),
                "full summary {} lists cancelled card run {third_id}: {text}",
                summary.display()
            );
        }
        assert_snapshots_unchanged(&first_snapshots, "full after third cancel");
        assert_snapshots_unchanged(&second_snapshots, "full second after third cancel");
        assert_eq!(
            std::fs::read(&first_events.1).unwrap(),
            old_sheet_bytes,
            "full run sheet changed after the second run"
        );
        let mut all_snapshots = first_snapshots;
        all_snapshots.extend(second_snapshots);
        // Process ends by EOF (Ctrl-D at the empty prompt) rather than /exit.
        session.send(b"\x04")?;
        let output = session.finish(Duration::from_secs(30))?;
        assert_snapshots_unchanged(&all_snapshots, "full after EOF");
        assert_eq!(
            std::fs::read(&first_events.1).unwrap(),
            old_sheet_bytes,
            "EOF changed the full run's sheet"
        );
        Ok(output)
    })();
    drop(provider);
    result
}

fn start_always_failing_ollama() -> (String, Arc<AtomicBool>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let host = format!("http://{}", listener.local_addr().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        while !thread_stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(1)))
                        .unwrap();
                    let Ok(request) = read_http_request(&mut stream) else {
                        continue;
                    };
                    let (status, body) = if request.starts_with("GET /api/tags ") {
                        ("200 OK", r#"{"models":[{"name":"m"}]}"#.to_string())
                    } else {
                        (
                            "500 Internal Server Error",
                            r#"{"error":"issue1607 reopen failure"}"#.to_string(),
                        )
                    };
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    (host, stop, handle)
}

fn run_refused_route_script(
    bin: &str,
    workspace: &std::path::Path,
    state_dir: &std::path::Path,
    home: &std::path::Path,
    xdg_state: &std::path::Path,
) -> std::io::Result<std::process::Output> {
    let (host, _completed, stop, server) = start_ultra_plan_ollama();
    let request = "あなたが考える最高に面白くかっこいいスペースインベーダーゲームを、CJKの長い説明を保ったまま3011番ポートで作ってください\r";
    let command_line = repl_two_request_command_line(
        bin,
        workspace,
        state_dir,
        &host,
        &[
            "--stream",
            "off",
            "--profile",
            "nextjs",
            "--intent",
            "create",
            "--no-footer",
        ],
    );
    let mut command = script_command(&command_line);
    configure_repl_state_environment(&mut command, home, xdg_state);
    let result = (|| {
        let mut session = PtySession::spawn(command)?;
        session.wait_for_prompt(0, STARTUP_TIMEOUT)?;
        let transcript = state_dir.join("boundary-transcript.md");
        let mark = session.mark();
        let offset = file_len(&transcript);
        session.send(request.as_bytes())?;
        let first_hash = session.wait_for_gate_one_hash(&transcript, offset, STEP_TIMEOUT)?;
        session.wait_for_text_then_prompt("Gate 1", mark, STEP_TIMEOUT)?;
        confirm_and_wait_gate_four(&mut session, &transcript, &first_hash)?;
        let (old_events, old_sheet) = first_run_events_and_sheet(workspace);
        let old_summary = old_events.with_file_name("summary.md");
        assert!(old_summary.is_file());
        let snapshots = snapshot_paths(&[old_events.clone(), old_summary, old_sheet]);
        let mark = session.mark();
        session.send(b"Create a note --pack missing-pack@1.0.0\r")?;
        session.wait_for_text_then_prompt("Gate 1 request refused", mark, STEP_TIMEOUT)?;
        let transcript_text = std::fs::read_to_string(&transcript).unwrap_or_default();
        assert_eq!(
            transcript_text.matches("## Gate 1 proposal").count(),
            1,
            "refused route produced a card"
        );
        assert!(
            collect_run_events(workspace).len() >= 2,
            "refused route did not leave its run directory"
        );
        assert_snapshots_unchanged(&snapshots, "refused route before exit");
        session.send(b"/exit\r")?;
        let output = session.finish(Duration::from_secs(30))?;
        assert_snapshots_unchanged(&snapshots, "refused route after exit");
        let old_events_path = snapshots[0].0.clone();
        assert_summary_isolated(&old_events_path, workspace, "refused route");
        Ok(output)
    })();
    stop.store(true, Ordering::SeqCst);
    let _ = server.join();
    result
}

fn run_reopen_script(
    bin: &str,
    workspace: &std::path::Path,
    home: &std::path::Path,
    xdg_state: &std::path::Path,
    cancel_second: bool,
) -> std::io::Result<std::process::Output> {
    let (host, stop, server) = start_always_failing_ollama();
    let run_dir = workspace.join(".commandagent/runs").join(REOPEN_RUN_ID);
    let run_state = run_dir.join("state");
    let run_events = run_dir.join("events.jsonl");
    std::fs::create_dir_all(&run_state)?;
    let command_line = repl_two_request_command_line(
        bin,
        workspace,
        &run_state,
        &host,
        &[
            "--stream",
            "off",
            "--profile",
            "nextjs",
            "--intent",
            "create",
            "--no-footer",
        ],
    );
    let spawn_repl = || {
        let mut command = script_command(&command_line);
        configure_repl_state_environment(&mut command, home, xdg_state);
        command.env("COMMANDAGENT_EVAL_EVENTS", &run_events);
        PtySession::spawn(command)
    };
    let result = (|| {
        {
            let mut session = spawn_repl()?;
            session.wait_for_prompt(0, STARTUP_TIMEOUT)?;
            let transcript = run_state.join("boundary-transcript.md");
            let mark = session.mark();
            let offset = file_len(&transcript);
            session.send("あなたが考える最高に面白くかっこいいスペースインベーダーゲームを、CJKの長い説明を保ったまま3011番ポートで作ってください\r".as_bytes())?;
            let hash = session.wait_for_gate_one_hash(&transcript, offset, STEP_TIMEOUT)?;
            session.wait_for_text_then_prompt("Gate 1", mark, STEP_TIMEOUT)?;
            confirm_and_wait_gate_four(&mut session, &transcript, &hash)?;
            session.send(b"/exit\r")?;
            let output = session.finish(Duration::from_secs(30))?;
            assert!(output.status.success(), "first reopen run failed");
        }
        let failure_mentions_before = std::fs::read_to_string(&run_events)
            .unwrap_or_default()
            .matches("issue1607 reopen failure")
            .count();
        let mut session = spawn_repl()?;
        session.wait_for_prompt(0, STARTUP_TIMEOUT)?;
        let transcript = run_state.join("boundary-transcript.md");
        let events_before: Vec<serde_json::Value> = std::fs::read_to_string(&run_events)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        let last_stop = events_before
            .iter()
            .rposition(|event| {
                event.get("event").and_then(|value| value.as_str()) == Some("run_stop")
            })
            .expect("first process ended with run_stop");
        assert!(
            events_before[last_stop + 1..].iter().any(|event| {
                event.get("event").and_then(|value| value.as_str()) == Some("run_start")
            }),
            "reopen did not append its existing run_start: {events_before:?}"
        );
        let mark = session.mark();
        let offset = file_len(&transcript);
        session.send("あなたが考える最高に面白くかっこいいスペースインベーダーゲームを、CJKの長い説明を保ったまま3011番ポートで作ってください\r".as_bytes())?;
        session.wait_for_text("Note: new run event stream:", mark, STEP_TIMEOUT)?;
        session.wait_for_text_then_prompt("Gate 1", mark, STEP_TIMEOUT)?;
        let second_hash = session.wait_for_gate_one_hash(&transcript, offset, STEP_TIMEOUT)?;
        if cancel_second {
            let mark = session.mark();
            session.send(b"n\r")?;
            session.wait_for_text_then_prompt(
                "Cancelled the pending Gate 1 card",
                mark,
                STEP_TIMEOUT,
            )?;
        } else {
            confirm_and_wait_gate_four(&mut session, &transcript, &second_hash)?;
        }
        session.send(b"/exit\r")?;
        let output = session.finish(Duration::from_secs(30))?;
        assert!(output.status.success(), "reopen second session failed");
        let old_events_text = std::fs::read_to_string(&run_events).unwrap_or_default();
        assert_eq!(
            old_events_text.matches("issue1607 reopen failure").count(),
            failure_mentions_before,
            "later run error leaked into the reopened stream"
        );
        let last = old_events_text
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .next_back()
            .expect("reopened stream has events");
        assert_eq!(
            last["event"], "run_stop",
            "reopened stream was not closed: {old_events_text}"
        );
        assert_eq!(last["ok"], true);
        assert_eq!(last["session_status"], "process_exited");
        assert_eq!(last["repl_status"], "not_applicable");
        assert_summary_isolated(&run_events, workspace, "reopen closed");
        let new_events: Vec<_> = collect_run_events(workspace)
            .into_iter()
            .filter(|path| path != &run_events)
            .collect();
        assert!(
            !new_events.is_empty(),
            "reopen request created no run stream"
        );
        for events in &new_events {
            if events.with_file_name("summary.md").is_file() {
                assert_summary_isolated(events, workspace, "reopen later stream");
            }
        }
        Ok(output)
    })();
    stop.store(true, Ordering::SeqCst);
    let _ = server.join();
    result
}

fn write_local_extension_pack(extension: &std::path::Path, id: &str, version: &str, marker: &str) {
    let base = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("packs/cli-assist/1.0.0/assist.yaml"),
    )
    .unwrap();
    let bytes = format!(
        "{}\n# marker: {marker}\n",
        base.replacen("id: cli-assist", &format!("id: {id}"), 1)
            .replacen("version: 1.0.0", &format!("version: {version}"), 1)
    );
    let directory = extension.join(id).join(version);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("assist.yaml"), &bytes).unwrap();
    let hash = commandagent::planner::pack::exact_byte_hash(Some(bytes.as_bytes()), None);
    std::fs::write(directory.join("pack.sha256"), format!("{hash}\n")).unwrap();
}

fn pack_file(extension: &std::path::Path, id: &str, version: &str) -> std::path::PathBuf {
    extension.join(id).join(version).join("assist.yaml")
}

fn last_sha256(text: &str) -> Option<String> {
    let mut cursor = 0usize;
    let mut found = None;
    while let Some(relative) = text[cursor..].find("sha256:") {
        let start = cursor + relative;
        let candidate: String = text[start..]
            .chars()
            .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == ':')
            .collect();
        if candidate.len() == "sha256:".len() + 64 {
            found = Some(candidate);
        }
        cursor = start + "sha256:".len();
    }
    found
}

fn wait_for_card_hash_last(
    session: &mut PtySession,
    transcript: &std::path::Path,
    from: usize,
) -> std::io::Result<String> {
    session.poll_until("Gate 1 card confirmation hash", STEP_TIMEOUT, |_| {
        let bytes = std::fs::read(transcript).ok()?;
        let tail = bytes.get(from..)?;
        last_sha256(&String::from_utf8_lossy(tail))
    })
}

fn extract_directive_hash(transcript: &std::path::Path) -> String {
    let text = std::fs::read_to_string(transcript).unwrap_or_default();
    let marker = "Directive hash: ";
    let start = text
        .rfind(marker)
        .unwrap_or_else(|| panic!("no directive hash in transcript: {text}"))
        + marker.len();
    let hash: String = text[start..]
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == ':')
        .collect();
    assert_eq!(hash.len(), "sha256:".len() + 64, "{hash}");
    hash
}

fn last_event_of(events: &std::path::Path, name: &str) -> serde_json::Value {
    std::fs::read_to_string(events)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .rev()
        .find(|event| event.get("event").and_then(|value| value.as_str()) == Some(name))
        .unwrap_or_else(|| panic!("{} has no {name} event", events.display()))
}

fn run_open_middle_script(
    bin: &str,
    workspace: &std::path::Path,
    state_dir: &std::path::Path,
    home: &std::path::Path,
    xdg_state: &std::path::Path,
) -> std::io::Result<std::process::Output> {
    let (host, _completed, stop, server) = start_ultra_plan_ollama();
    let request = "あなたが考える最高に面白くかっこいいスペースインベーダーゲームを、CJKの長い説明を保ったまま3011番ポートで作ってください\r";
    let command_line = repl_two_request_command_line(
        bin,
        workspace,
        state_dir,
        &host,
        &[
            "--stream",
            "off",
            "--profile",
            "nextjs",
            "--intent",
            "create",
            "--no-footer",
        ],
    );
    let mut command = script_command(&command_line);
    configure_repl_state_environment(&mut command, home, xdg_state);
    let result = (|| {
        let mut session = PtySession::spawn(command)?;
        session.wait_for_prompt(0, STARTUP_TIMEOUT)?;
        let transcript = state_dir.join("boundary-transcript.md");
        let mark = session.mark();
        let offset = file_len(&transcript);
        session.send(request.as_bytes())?;
        let first_hash = session.wait_for_gate_one_hash(&transcript, offset, STEP_TIMEOUT)?;
        session.wait_for_text_then_prompt("Gate 1", mark, STEP_TIMEOUT)?;
        confirm_and_wait_gate_four(&mut session, &transcript, &first_hash)?;
        let (first_events, first_sheet) = first_run_events_and_sheet(workspace);
        let first_summary = first_events.with_file_name("summary.md");
        assert!(first_summary.is_file());
        let first_snapshots = snapshot_paths(&[first_events.clone(), first_summary, first_sheet]);
        // The second run is confirmed but fails before tui_command_start: its
        // goal contains a missing $(cat ...) reference, so handle_command
        // refuses before writing the start event.
        let mark = session.mark();
        let offset = file_len(&transcript);
        session.send(
            "あなたが考える最高に面白くかっこいいスペースインベーダーゲームを、CJKの長い説明を保ったまま3011番ポートで作ってください $(cat missing.txt)\r"
                .as_bytes(),
        )?;
        session.wait_for_text("Note: new run event stream:", mark, Duration::from_secs(30))?;
        session.wait_for_text_then_prompt("Gate 1", mark, STEP_TIMEOUT)?;
        let second_hash = session.wait_for_gate_one_hash(&transcript, offset, STEP_TIMEOUT)?;
        let second_events = collect_run_events(workspace)
            .into_iter()
            .find(|path| path != &first_events)
            .expect("second stream");
        let mark = session.mark();
        session.send(format!("/confirm {second_hash}\r").as_bytes())?;
        session.wait_for_text_then_prompt("Failure and next action", mark, STEP_TIMEOUT)?;
        let second_text = std::fs::read_to_string(&second_events).unwrap();
        assert!(
            second_text.contains("\"event\":\"route_confirmed\""),
            "{second_text}"
        );
        assert!(
            !second_text.contains("\"event\":\"tui_command_start\""),
            "{second_text}"
        );
        assert!(
            !second_text.contains("\"event\":\"tui_command_stop\""),
            "{second_text}"
        );
        assert_snapshots_unchanged(&first_snapshots, "open middle before third card");
        // A third card rotates again, then EOF ends the process while the second
        // protected stream still has an open route_confirmed segment.
        let mark = session.mark();
        session.send(request.as_bytes())?;
        session.wait_for_text("Note: new run event stream:", mark, Duration::from_secs(30))?;
        session.wait_for_text_then_prompt("Gate 1", mark, STEP_TIMEOUT)?;
        let third_events = collect_run_events(workspace)
            .into_iter()
            .find(|path| path != &first_events && path != &second_events)
            .expect("third stream");
        let second_before = std::fs::read(&second_events).unwrap();
        let third_before = std::fs::read(&third_events).unwrap();
        session.send(b"\x04")?;
        let output = session.finish(Duration::from_secs(30))?;
        assert_snapshots_unchanged(&first_snapshots, "open middle after EOF");
        let second_after = std::fs::read(&second_events).unwrap();
        assert!(
            second_after.starts_with(&second_before),
            "EOF rewrote the open second stream's earlier bytes"
        );
        let stop = last_event_of(&second_events, "tui_command_stop");
        assert_eq!(stop["status"], "failed");
        assert_eq!(stop["failure_kind"], "tui_command_failed");
        assert_eq!(stop["session_status"], "process_exited");
        assert_eq!(stop["repl_status"], "not_applicable");
        assert!(
            stop["command"]
                .as_str()
                .is_some_and(|command| command.starts_with("/ultra-plan-run --profile nextjs")),
            "unexpected command: {stop}"
        );
        assert!(
            stop["stop_reason"].as_str().is_some_and(
                |reason| reason.contains("missing.txt") || reason.contains("could not")
            ),
            "unexpected own failure reason: {stop}"
        );
        assert_eq!(
            std::fs::read(&third_events).unwrap(),
            third_before,
            "EOF wrote to the route_proposed-only third stream"
        );
        let second_summary =
            std::fs::read_to_string(second_events.with_file_name("summary.md")).unwrap_or_default();
        assert!(
            second_summary.contains("not recorded") || second_summary.contains("未記録"),
            "{second_summary}"
        );
        let third_id = third_events
            .parent()
            .and_then(|path| path.file_name())
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        assert!(!second_summary.contains(third_id), "{second_summary}");
        Ok(output)
    })();
    stop.store(true, Ordering::SeqCst);
    let _ = server.join();
    result
}

fn run_directive_failed_script(
    bin: &str,
    workspace: &std::path::Path,
    state_dir: &std::path::Path,
    home: &std::path::Path,
    xdg_state: &std::path::Path,
) -> std::io::Result<std::process::Output> {
    let extension = workspace.parent().unwrap().join("extension");
    write_local_extension_pack(&extension, "canary-pack", "1.0.0", "ready");
    let (host, stop, server) = start_always_failing_ollama();
    let request = "Create a CLI --pattern filter command --pack canary-pack@1.0.0\r";
    let extension_arg = extension.to_string_lossy().into_owned();
    let command_line = repl_two_request_command_line(
        bin,
        workspace,
        state_dir,
        &host,
        &[
            "--stream",
            "off",
            "--profile",
            "python-cli",
            "--intent",
            "create",
            "--no-footer",
            "--extension-root",
            extension_arg.as_str(),
        ],
    );
    let mut command = script_command(&command_line);
    configure_repl_state_environment(&mut command, home, xdg_state);
    let result = (|| {
        let mut session = PtySession::spawn(command)?;
        session.wait_for_prompt(0, STARTUP_TIMEOUT)?;
        let transcript = state_dir.join("boundary-transcript.md");
        let mark = session.mark();
        let offset = file_len(&transcript);
        session.send(request.as_bytes())?;
        session.wait_for_text_then_prompt("Gate 1", mark, STEP_TIMEOUT)?;
        let first_hash = wait_for_card_hash_last(&mut session, &transcript, offset)?;
        confirm_and_wait_gate_four(&mut session, &transcript, &first_hash)?;
        let (first_events, first_sheet) = first_run_events_and_sheet(workspace);
        assert_run_stop_status(&first_events, "failed", "directive first");
        let first_summary = first_events.with_file_name("summary.md");
        let first_snapshots = snapshot_paths(&[first_events.clone(), first_summary, first_sheet]);
        // Rotate to a second card and cancel it, so the first stream is protected.
        let _second_hash = second_request_until_new_card(&mut session, &transcript, request)?;
        let cancelled_events = collect_run_events(workspace)
            .into_iter()
            .find(|path| path != &first_events)
            .expect("cancelled card stream");
        let cancelled_id = cancelled_events
            .parent()
            .and_then(|path| path.file_name())
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string();
        assert_snapshots_unchanged(&first_snapshots, "directive before cancel");
        let mark = session.mark();
        session.send(b"n\r")?;
        session.wait_for_text_then_prompt(
            "Cancelled the pending Gate 1 card",
            mark,
            STEP_TIMEOUT,
        )?;
        assert_snapshots_unchanged(&first_snapshots, "directive after cancel");
        // Change the frozen pack before the directive is dispatched. The
        // directive dispatch fails before slash handle_command writes
        // tui_command_start, leaving the started continuation open.
        std::fs::write(
            pack_file(&extension, "canary-pack", "1.0.0"),
            "changed-after-confirmation\n",
        )?;
        let mark = session.mark();
        session.send(b"/directive keep going\r")?;
        session.wait_for_text_then_prompt("Directive hash:", mark, STEP_TIMEOUT)?;
        let directive_hash = extract_directive_hash(&transcript);
        let mark = session.mark();
        session.send(format!("/confirm-directive {directive_hash}\r").as_bytes())?;
        session.wait_for_text_then_prompt("Failure and next action", mark, STEP_TIMEOUT)?;
        let before_exit = std::fs::read(&first_events).unwrap();
        assert!(
            String::from_utf8_lossy(&before_exit)
                .contains("\"event\":\"human_directive_continuation_started\""),
            "directive continuation did not start"
        );
        session.send(b"/exit\r")?;
        let output = session.finish(Duration::from_secs(30))?;
        let after_exit = std::fs::read(&first_events).unwrap();
        assert!(
            after_exit.starts_with(&before_exit),
            "exit rewrote the directive stream's earlier bytes"
        );
        let text = String::from_utf8_lossy(&after_exit).to_string();
        let before_text = String::from_utf8_lossy(&before_exit).to_string();
        let start = before_text
            .rfind("\"event\":\"human_directive_continuation_started\"")
            .expect("started event");
        assert!(
            !before_text[start..].contains("\"event\":\"tui_command_start\""),
            "directive command started after pack change: {before_text}"
        );
        assert!(
            !before_text[start..].contains("\"event\":\"tui_command_stop\""),
            "directive failure wrote a stop before process end: {before_text}"
        );
        assert!(
            text[text
                .rfind("\"event\":\"human_directive_continuation_started\"")
                .expect("started event")..]
                .contains("\"event\":\"tui_command_stop\""),
            "process exit did not close the started continuation: {text}"
        );
        let stop = last_event_of(&first_events, "tui_command_stop");
        assert_eq!(stop["status"], "failed");
        assert_eq!(stop["failure_kind"], "tui_command_failed");
        assert_eq!(stop["session_status"], "process_exited");
        assert_eq!(stop["repl_status"], "not_applicable");
        assert!(
            stop["command"]
                .as_str()
                .is_some_and(|command| command.starts_with("/run-ultra-plan ")),
            "unexpected directive command: {stop}"
        );
        assert_ne!(
            stop["stop_reason"],
            "run ended before its stop was recorded"
        );
        let summary =
            std::fs::read_to_string(first_events.with_file_name("summary.md")).unwrap_or_default();
        assert!(!summary.contains(&cancelled_id), "{summary}");
        assert!(
            summary.contains("not recorded") || summary.contains("未記録"),
            "{summary}"
        );
        Ok(output)
    })();
    stop.store(true, Ordering::SeqCst);
    let _ = server.join();
    result
}

fn repl_quickstart_command_line(
    bin: &str,
    workspace: &std::path::Path,
    state_dir: &std::path::Path,
    base_url: &str,
    extra: &[&str],
) -> String {
    let mut args: Vec<String> = [
        "--cwd".to_string(),
        workspace.to_string_lossy().into_owned(),
        "--state-dir".to_string(),
        state_dir.to_string_lossy().into_owned(),
        "--provider".to_string(),
        "openai-compatible".to_string(),
        "--base-url".to_string(),
        format!("{base_url}/v1"),
        "--model".to_string(),
        QUICKSTART_MODEL.to_string(),
        "--planner-provider".to_string(),
        "openai-compatible".to_string(),
        "--planner-model".to_string(),
        QUICKSTART_MODEL.to_string(),
        "--chat-timeout-secs".to_string(),
        "30".to_string(),
        "--chat-retries".to_string(),
        "0".to_string(),
        "--max-iterations".to_string(),
        "12".to_string(),
        "--stream".to_string(),
        "off".to_string(),
        "--no-footer".to_string(),
    ]
    .into_iter()
    .collect();
    args.extend(extra.iter().map(|arg| (*arg).to_string()));
    let args = args
        .into_iter()
        .map(|arg| shell_quote(&arg))
        .collect::<Vec<_>>()
        .join(" ");
    format!("stty rows 24 cols 120; exec {} {args}", shell_quote(bin))
}
