//! Issue #1607: a reopened finished REPL run is closed at session end, so the
//! real GUI session list/detail and the REPL `/runs` list keep showing a
//! terminal record instead of "running".
#![cfg(all(unix, feature = "gui"))]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

#[path = "support/pty_wait.rs"]
#[allow(dead_code, reason = "shared PTY wait helpers; this test uses a subset")]
mod pty_wait;

use pty_wait::{
    PtySession, STARTUP_TIMEOUT, STEP_TIMEOUT, file_len, read_http_request, script_command,
};

const REOPEN_RUN_ID: &str = "01a2b2c6-4c5b-70f1-bc54-7ee25afdb99b";
const REQUEST: &str = "あなたが考える最高に面白くかっこいいスペースインベーダーゲームを、CJKの長い説明を保ったまま3011番ポートで作ってください\r";

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn repl_command_line(bin: &str, workspace: &Path, state_dir: &Path, host: &str) -> String {
    let args = [
        "--yes".to_string(),
        "--cwd".to_string(),
        workspace.to_string_lossy().into_owned(),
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
        "--stream".to_string(),
        "off".to_string(),
        "--profile".to_string(),
        "nextjs".to_string(),
        "--intent".to_string(),
        "create".to_string(),
        "--no-footer".to_string(),
    ]
    .into_iter()
    .map(|arg| shell_quote(&arg))
    .collect::<Vec<_>>()
    .join(" ");
    format!("stty rows 24 cols 120; exec {} {args}", shell_quote(bin))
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
                            r#"{"error":"issue1607 gui reopen failure"}"#.to_string(),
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

fn repl_session(
    command_line: &str,
    home: &Path,
    xdg_state: &Path,
    events: &Path,
) -> std::io::Result<PtySession> {
    let mut command = script_command(command_line);
    command
        .env("HOME", home)
        .env("XDG_STATE_HOME", xdg_state)
        .env("COMMANDAGENT_NO_SPINNER", "1")
        .env("COMMANDAGENT_NO_INTERRUPT", "1")
        .env("COMMANDAGENT_NO_MARKDOWN", "1")
        .env("COMMANDAGENT_EVAL_EVENTS", events)
        .env_remove("OPENAI_API_KEY")
        .env_remove("COMMANDAGENT_STRICT_CONFIRM")
        .env_remove("LC_ALL")
        .env_remove("LC_MESSAGES")
        .env("LANG", "en_US.UTF-8");
    PtySession::spawn(command)
}

struct GuiServer {
    child: Child,
    port: u16,
}

impl GuiServer {
    fn start(
        workspace: &Path,
        repository_root: &Path,
        runs_root: &Path,
        bench_root: &Path,
        static_root: &Path,
        home: &Path,
    ) -> Self {
        for dir in [repository_root, runs_root, bench_root, static_root] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let mut command = Command::new(env!("CARGO_BIN_EXE_gui_server"));
        command
            .args(["--port", "0", "--base-path", "/"])
            .arg("--repository-root")
            .arg(repository_root)
            .arg("--static-dir")
            .arg(static_root)
            .arg("--commandagent-bin")
            .arg(env!("CARGO_BIN_EXE_commandagent"))
            .arg("--execution-root")
            .arg(workspace)
            .arg("--runs-root")
            .arg(runs_root)
            .arg("--bench-root")
            .arg(bench_root)
            .args(["--trial-token-auth", "off"])
            .env("HOME", home)
            .env_remove("GUI_TRIAL_TOKEN")
            .env_remove("GUI_TRIAL_ALLOWED_ORIGINS")
            .env_remove("OPENAI_API_KEY")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        let deadline = Instant::now() + Duration::from_secs(30);
        let line = loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "gui_server did not print a listening line"
            );
            match rx.recv_timeout(remaining) {
                Ok(line) if line.contains("gui_server listening on http://127.0.0.1:") => {
                    break line;
                }
                Ok(_) => continue,
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let mut stderr = String::new();
                    if let Some(mut pipe) = child.stderr.take() {
                        let _ = pipe.read_to_string(&mut stderr);
                    }
                    panic!("gui_server exited before printing its listening line: {stderr}");
                }
            }
        };
        let port = line
            .split("127.0.0.1:")
            .nth(1)
            .and_then(|tail| tail.split('/').next())
            .and_then(|value| value.parse::<u16>().ok())
            .unwrap_or_else(|| panic!("cannot parse gui_server address: {line}"));
        Self { child, port }
    }

    fn get(&self, path: &str) -> (u16, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
            self.port
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (head, body) = response
            .split_once("\r\n\r\n")
            .unwrap_or_else(|| panic!("malformed HTTP response: {response:?}"));
        let status = head
            .split_whitespace()
            .nth(1)
            .and_then(|value| value.parse::<u16>().ok())
            .unwrap_or_else(|| panic!("malformed HTTP status: {head:?}"));
        (status, body.to_string())
    }
}

impl Drop for GuiServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn read_json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|error| panic!("invalid JSON {text:?}: {error}"))
}

fn run_confirm_then_exit(
    session: &mut PtySession,
    transcript: &Path,
    timeout: Duration,
) -> std::io::Result<()> {
    let mark = session.mark();
    let offset = file_len(transcript);
    session.send(REQUEST.as_bytes())?;
    let hash = session.wait_for_gate_one_hash(transcript, offset, STEP_TIMEOUT)?;
    session.wait_for_text_then_prompt("Gate 1", mark, STEP_TIMEOUT)?;
    let mark = session.mark();
    let offset = file_len(transcript);
    session.send(format!("/confirm {hash}\r").as_bytes())?;
    session.wait_for_transcript_text(transcript, "## Gate 4", offset, timeout)?;
    session.wait_for_text_then_prompt("Failure and next action", mark, timeout)?;
    session.send(b"/exit\r")?;
    Ok(())
}

#[test]
fn reopened_run_is_closed_for_gui_sessions_and_repl_runs_list() {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    let temp = tempfile::Builder::new()
        .prefix("issue1607-gui-reopen-")
        .tempdir_in(&scratch)
        .unwrap();
    let home = temp.path().join("home");
    let xdg_state = temp.path().join("xdg-state");
    let workspace = temp.path().join("workspace");
    let repository_root = temp.path().join("repository");
    let runs_root = temp.path().join("gui-runs");
    let bench_root = temp.path().join("gui-bench");
    let static_root = temp.path().join("gui-static");
    for dir in [&home, &xdg_state, &workspace] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let run_dir = workspace.join(".commandagent/runs").join(REOPEN_RUN_ID);
    let run_state = run_dir.join("state");
    let run_events = run_dir.join("events.jsonl");
    std::fs::create_dir_all(&run_state).unwrap();

    let (host, stop, server) = start_always_failing_ollama();
    let command_line = repl_command_line(
        env!("CARGO_BIN_EXE_commandagent"),
        &workspace,
        &run_state,
        &host,
    );
    let result: std::io::Result<()> = (|| {
        // First run: a normal finished failed run stored at the run directory
        // the reopened sessions will reuse.
        {
            let mut session = repl_session(&command_line, &home, &xdg_state, &run_events)?;
            session.wait_for_prompt(0, STARTUP_TIMEOUT)?;
            let transcript = run_state.join("boundary-transcript.md");
            run_confirm_then_exit(&mut session, &transcript, Duration::from_secs(90))?;
            let output = session.finish(Duration::from_secs(30))?;
            assert!(
                output.status.success(),
                "first run failed: {:?}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        assert!(
            std::fs::read_to_string(&run_events)
                .unwrap_or_default()
                .contains("\"event\":\"run_stop\""),
            "first run was not closed"
        );

        // Reopen the finished run with COMMANDAGENT_EVAL_EVENTS and its state
        // directory, make a new request (rotation), cancel its card, list /runs,
        // then exit.
        let failure_mentions_before = std::fs::read_to_string(&run_events)
            .unwrap_or_default()
            .matches("issue1607 gui reopen failure")
            .count();
        {
            let mut session = repl_session(&command_line, &home, &xdg_state, &run_events)?;
            session.wait_for_prompt(0, STARTUP_TIMEOUT)?;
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
            session.send(REQUEST.as_bytes())?;
            session.wait_for_text("Note: new run event stream:", mark, STEP_TIMEOUT)?;
            session.wait_for_text_then_prompt("Gate 1", mark, STEP_TIMEOUT)?;
            let mark = session.mark();
            session.send(b"n\r")?;
            session.wait_for_text_then_prompt(
                "Cancelled the pending Gate 1 card",
                mark,
                STEP_TIMEOUT,
            )?;

            // C3: the REPL `/runs` list is the src/runs.rs table; type `/runs`
            // and also check the same builder directly.
            let mark = session.mark();
            session.send(b"/runs\r")?;
            session.wait_for_text("01a2b2c6", mark, STEP_TIMEOUT)?;
            session.wait_for_prompt(mark, STEP_TIMEOUT)?;
            let listed =
                commandagent::runs::render_runs_table_with_current(&workspace, Some(&run_events));
            let row = listed
                .lines()
                .find(|line| line.contains("01a2b2c6"))
                .unwrap_or_else(|| panic!("reopened run is missing from /runs: {listed}"));
            assert!(row.contains("(current)"), "{listed}");
            assert!(row.contains("failed/"), "{listed}");
            assert!(!row.contains("running"), "{listed}");

            session.send(b"/exit\r")?;
            let output = session.finish(Duration::from_secs(30))?;
            assert!(
                output.status.success(),
                "reopened session failed: {:?}",
                String::from_utf8_lossy(&output.stderr)
            );
        }

        // GUI verification uses the real gui_server binary and its loopback API.
        let gui = GuiServer::start(
            &workspace,
            &repository_root,
            &runs_root,
            &bench_root,
            &static_root,
            &home,
        );
        let (list_status, list_body) = gui.get("/api/sessions");
        assert_eq!(list_status, 200, "{list_body}");
        let list = read_json(&list_body);
        let sessions = list["sessions"]
            .as_array()
            .unwrap_or_else(|| panic!("sessions list has no array: {list_body}"));
        assert!(
            sessions
                .iter()
                .any(|session| session["id"] == REOPEN_RUN_ID),
            "run id not listed: {list_body}"
        );
        let (detail_status, detail_body) = gui.get(&format!("/api/sessions/{REOPEN_RUN_ID}"));
        // C2 order: assert listed and detail 200 first, then assert not running.
        assert_eq!(detail_status, 200, "{detail_body}");
        let detail = read_json(&detail_body);
        assert_ne!(detail["status"], "running", "detail status: {detail_body}");
        let (runs_status, runs_body) = gui.get("/api/runs");
        assert_eq!(runs_status, 200, "{runs_body}");
        let events_after = std::fs::read_to_string(&run_events).unwrap_or_default();
        let last_event = events_after
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .last()
            .expect("reopened run has events");
        assert_eq!(
            last_event["event"], "run_stop",
            "reopened old stream was not closed: {events_after}"
        );
        assert_eq!(last_event["ok"], true);
        assert_eq!(last_event["session_status"], "process_exited");
        assert_eq!(last_event["repl_status"], "not_applicable");
        assert_eq!(
            events_after.matches("issue1607 gui reopen failure").count(),
            failure_mentions_before,
            "later run error leaked into the reopened stream"
        );
        let rotated_run_id = std::fs::read_dir(workspace.join(".commandagent/runs"))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .find(|id| id != REOPEN_RUN_ID)
            .expect("new rotated card stream");
        let summary = std::fs::read_to_string(run_dir.join("summary.md")).unwrap_or_default();
        assert!(
            summary.contains("not recorded") || summary.contains("未記録"),
            "{summary}"
        );
        assert!(!summary.contains(&rotated_run_id), "{summary}");

        Ok(())
    })();
    stop.store(true, Ordering::SeqCst);
    let _ = server.join();
    result.unwrap();
}
