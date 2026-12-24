use std::fs;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use commandagent::bounded_process::{
    BoundedProcessOutcomeKind, run_with_timeout, spawn_child, terminate_process_group_by_pid,
};

static PORT_TEST_LOCK: Mutex<()> = Mutex::new(());

struct ChildGroupGuard(Option<Child>);

impl Drop for ChildGroupGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            if child.try_wait().ok().flatten().is_none() {
                let _ = terminate_process_group_by_pid(child.id());
                let _ = child.wait();
            }
        }
    }
}

const LISTENER: &str = r#"
import socket, sys, time

port = int(sys.argv[1])
ready = sys.argv[2]
listener = socket.socket()
listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
listener.bind(("127.0.0.1", port))
listener.listen(8)
open(ready, "w").close()
while True:
    time.sleep(0.2)
"#;

const STUBBORN_LISTENER: &str = r#"
import signal, socket, sys, time

signal.signal(signal.SIGTERM, signal.SIG_IGN)
port = int(sys.argv[1])
ready = sys.argv[2]
listener = socket.socket()
listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
listener.bind(("127.0.0.1", port))
listener.listen(8)
open(ready, "w").close()
while True:
    time.sleep(0.2)
"#;

fn quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

fn free_port_excluding(excluded: Option<u16>) -> u16 {
    loop {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        if Some(port) != excluded {
            return port;
        }
    }
}

fn write_listener(dir: &Path, source: &str) -> PathBuf {
    let path = dir.join("listener.py");
    fs::write(&path, source).unwrap();
    path
}

fn wait_for_path(path: &Path, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !path.exists() {
        if Instant::now() >= deadline {
            panic!("timed out waiting for {what}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn assert_port_free(port: u16) {
    let listener = TcpListener::bind(("127.0.0.1", port))
        .unwrap_or_else(|error| panic!("port {port} is still in use: {error}"));
    drop(listener);
}

fn command_leaving_listener_on_port(
    script: &Path,
    port: u16,
    ready: &Path,
    after_ready: &str,
) -> Command {
    let script = quote(script);
    let ready = quote(ready);
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(format!(
            "python3 {script} {port} {ready} >/dev/null 2>&1 & while [ ! -e {ready} ]; do sleep 0.02; done; {after_ready}"
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

#[test]
fn leftover_listening_grandchild_is_stopped_and_port_is_free() {
    let _port_lock = PORT_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let script = write_listener(dir.path(), LISTENER);
    let port = free_port_excluding(None);
    let ready = dir.path().join("ready");
    let mut command =
        command_leaving_listener_on_port(&script, port, &ready, "printf parent-ok; exit 0");

    let output = run_with_timeout(&mut command, Duration::from_secs(30)).unwrap();

    assert_eq!(output.kind, BoundedProcessOutcomeKind::Exited);
    assert!(output.success(), "{output:?}");
    assert_eq!(output.stdout, b"parent-ok");
    assert_port_free(port);
}

#[test]
fn term_ignoring_listening_grandchild_is_stopped_and_port_is_free() {
    let _port_lock = PORT_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let script = write_listener(dir.path(), STUBBORN_LISTENER);
    let port = free_port_excluding(None);
    let ready = dir.path().join("ready");
    let mut command =
        command_leaving_listener_on_port(&script, port, &ready, "printf parent-ok; exit 0");

    let output = run_with_timeout(&mut command, Duration::from_secs(30)).unwrap();

    assert_eq!(output.kind, BoundedProcessOutcomeKind::Exited);
    assert!(output.success(), "{output:?}");
    assert_eq!(output.stdout, b"parent-ok");
    assert_port_free(port);
}

#[test]
fn unrelated_process_listening_on_port_is_not_signalled() {
    let _port_lock = PORT_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let script = write_listener(dir.path(), LISTENER);
    let unrelated_port = free_port_excluding(None);
    let child_port = free_port_excluding(Some(unrelated_port));
    let unrelated_ready = dir.path().join("unrelated.ready");
    let unrelated_listener = quote(&script);
    let unrelated_ready_arg = quote(&unrelated_ready);
    let mut unrelated_command = Command::new("sh");
    unrelated_command
        .arg("-c")
        .arg(format!(
            "exec python3 {unrelated_listener} {unrelated_port} {unrelated_ready_arg}"
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut unrelated = spawn_child(&mut unrelated_command).unwrap();
    wait_for_path(&unrelated_ready, "unrelated listener");

    let child_ready = dir.path().join("child.ready");
    let mut command = command_leaving_listener_on_port(&script, child_port, &child_ready, "exit 0");
    let output = run_with_timeout(&mut command, Duration::from_secs(30)).unwrap();

    let unrelated_alive = unrelated.try_wait().unwrap().is_none();
    let unrelated_accepting = TcpStream::connect(("127.0.0.1", unrelated_port)).is_ok();
    let _unrelated_guard = ChildGroupGuard(Some(unrelated));
    assert_eq!(output.kind, BoundedProcessOutcomeKind::Exited);
    assert!(output.success(), "{output:?}");
    assert_port_free(child_port);
    assert!(unrelated_alive, "unrelated listener must not be signalled");
    assert!(
        unrelated_accepting,
        "unrelated listener must still accept connections on port {unrelated_port}"
    );
}
