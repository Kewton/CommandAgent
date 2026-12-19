use std::fs;
use std::io::Read as _;
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const WAIT_LIMIT: Duration = Duration::from_secs(10);

struct TimedOutput {
    status: Option<ExitStatus>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    timed_out: bool,
    elapsed: Duration,
}

fn run_with_timeout(mut command: Command, limit: Duration) -> TimedOutput {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let started = Instant::now();
    let mut child = command.spawn().expect("spawn commandagent");
    let stdout = child.stdout.take().expect("child stdout");
    let stderr = child.stderr.take().expect("child stderr");
    let stdout_reader = thread::spawn(move || {
        let mut stdout = stdout;
        let mut buffer = Vec::new();
        stdout.read_to_end(&mut buffer).expect("read child stdout");
        buffer
    });
    let stderr_reader = thread::spawn(move || {
        let mut stderr = stderr;
        let mut buffer = Vec::new();
        stderr.read_to_end(&mut buffer).expect("read child stderr");
        buffer
    });
    let deadline = started + limit;
    let mut status = None;
    let mut timed_out = false;
    loop {
        match child.try_wait().expect("wait for commandagent") {
            Some(exit) => {
                status = Some(exit);
                break;
            }
            None => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    timed_out = true;
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
    }
    let stdout = stdout_reader.join().expect("join stdout reader");
    let stderr = stderr_reader.join().expect("join stderr reader");
    TimedOutput {
        status,
        stdout,
        stderr,
        timed_out,
        elapsed: started.elapsed(),
    }
}

fn commandagent(home: &Path, workspace: &Path, tmp: &Path, port: u16, args: &[&str]) -> Command {
    let listener_url = format!("http://127.0.0.1:{port}");
    let mut command = Command::new(env!("CARGO_BIN_EXE_commandagent"));
    command
        .args(args)
        .env_clear()
        .env("HOME", home)
        .env("TMPDIR", tmp)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("COMMANDINFER_BASE_URL", &listener_url)
        .env("VLLM_BASE_URL", &listener_url)
        .env("KEV_BASE_URL", &listener_url)
        .current_dir(workspace);
    command
}

fn drain_accepts(listener: &TcpListener) -> usize {
    let mut accepts = 0;
    while let Ok((stream, _)) = listener.accept() {
        accepts += 1;
        drop(stream);
    }
    accepts
}

#[test]
fn init_non_tty_exits_2_without_writing_or_probing() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let tmp = tempfile::tempdir().expect("tmp");
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("listener");
    listener
        .set_nonblocking(true)
        .expect("nonblocking listener");
    let port = listener.local_addr().expect("listener address").port();

    let output = run_with_timeout(
        commandagent(home.path(), workspace.path(), tmp.path(), port, &["--init"]),
        WAIT_LIMIT,
    );
    assert!(!output.timed_out, "--init non-TTY did not exit");
    let status = output.status.expect("exit status");
    assert_eq!(
        status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "unexpected stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("interactive terminal"), "{stderr}");
    assert_eq!(drain_accepts(&listener), 0, "probe contacted the endpoint");
    assert!(
        fs::read_dir(home.path())
            .expect("home listing")
            .next()
            .is_none(),
        "non-TTY --init wrote into HOME"
    );
    assert!(
        fs::read_dir(workspace.path())
            .expect("workspace listing")
            .next()
            .is_none(),
        "non-TTY --init wrote into the workspace"
    );
    assert!(!home.path().join(".commandagent").exists());
    assert!(!workspace.path().join(".commandagent").exists());
}

#[test]
fn bare_non_tty_exits_promptly_without_wizard_or_probe() {
    let home = tempfile::tempdir().expect("home");
    let workspace = tempfile::tempdir().expect("workspace");
    let tmp = tempfile::tempdir().expect("tmp");
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("listener");
    listener
        .set_nonblocking(true)
        .expect("nonblocking listener");
    let port = listener.local_addr().expect("listener address").port();

    let output = run_with_timeout(
        commandagent(home.path(), workspace.path(), tmp.path(), port, &[]),
        WAIT_LIMIT,
    );
    assert!(
        !output.timed_out,
        "bare non-TTY did not exit within {:?}",
        WAIT_LIMIT
    );
    assert!(
        output.elapsed < WAIT_LIMIT,
        "bare run took {:?}",
        output.elapsed
    );
    let status = output.status.expect("exit status");
    assert!(!status.success(), "bare non-TTY use must be refused");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stdout.contains("設定を始めますか"), "{stdout}");
    assert!(stderr.contains("stdin is not a TTY"), "{stderr}");
    assert_eq!(drain_accepts(&listener), 0, "probe contacted the endpoint");
    let home_entries = entry_names(home.path());
    let workspace_entries = entry_names(workspace.path());
    assert!(
        !home.path().join(".commandagent").exists(),
        "home entries: {home_entries:?}"
    );
    let wizard_files = workspace_entries
        .iter()
        .filter(|name| name.ends_with("config.toml") || name.ends_with("credentials.env"))
        .collect::<Vec<_>>();
    assert!(
        wizard_files.is_empty(),
        "wizard files were created: {wizard_files:?}; workspace entries: {workspace_entries:?}"
    );
    let commandagent_entries = fs::read_dir(workspace.path().join(".commandagent"))
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().to_string())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    assert!(
        commandagent_entries
            .iter()
            .all(|name| name == "lock" || name == "runs"),
        "unexpected workspace .commandagent entries: {commandagent_entries:?}; all: {workspace_entries:?}"
    );
}

fn entry_names(root: &Path) -> Vec<String> {
    let mut names = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        let Ok(entries) = fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            let entry_path = entry.path();
            if entry_path.is_dir() {
                stack.push(entry_path.clone());
            }
            names.push(
                entry_path
                    .strip_prefix(root)
                    .unwrap_or(&entry_path)
                    .display()
                    .to_string(),
            );
        }
    }
    names.sort();
    names
}
