use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use commandagent::bounded_process::{
    BoundedProcessOptions, BoundedProcessOutcomeKind, BoundedProcessOutput, run_with_timeout,
    run_with_timeout_and_options, spawn_child, terminate_process_group_by_pid, wait_with_timeout,
    wait_with_timeout_and_options,
};
use commandagent::sensitive_data::{
    REDACTED, SecretCatalog, install_scope, reset_scopes_for_tests,
};
use commandagent::tools::bash::{
    BashOutcomeKind, format_outcome, run_structured_cancel_and_force,
    run_structured_cancel_and_force_with_spill,
};
use commandagent::tools::output_spill::{
    FILE_HEAD_BYTES, FILE_LIMIT_BYTES, SpillStore, quote_spill_path,
};
use commandagent::tools::spill_history::tool_message;

#[path = "support/hanging_fake.rs"]
mod hanging_fake;

fn shell(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.arg("-c").arg(script);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

fn payload_bytes(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|index| b'a' + ((index as u8).wrapping_add(seed) % 26))
        .collect()
}

fn write_payload(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

fn read_pid(path: &Path) -> u32 {
    fs::read_to_string(path).unwrap().trim().parse().unwrap()
}

fn group_has_members(pgid: u32) -> bool {
    let output = Command::new("ps")
        .args(["-A", "-o", "pgid="])
        .output()
        .unwrap();
    let group = pgid.to_string();
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .any(|token| token == group)
}

fn assert_group_gone(pgid: u32) {
    for _ in 0..200 {
        if !group_has_members(pgid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("process group {pgid} still has members");
}

const SIGNAL_WAIT_LIMIT: Duration = Duration::from_secs(20);

fn stop_child_and_report(child: &mut Child, message: &str) -> ! {
    let _ = terminate_process_group_by_pid(child.id());
    let _ = child.wait();
    panic!("{message}");
}

fn wait_for_signal_file(child: &mut Child, path: &Path, what: &str) {
    let deadline = Instant::now() + SIGNAL_WAIT_LIMIT;
    while !path.exists() {
        if Instant::now() >= deadline {
            stop_child_and_report(child, &format!("timed out waiting for {what}"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_signal_blocking(path: &Path, what: &str, pid: u32) {
    let deadline = Instant::now() + SIGNAL_WAIT_LIMIT;
    while !path.exists() {
        if Instant::now() >= deadline {
            let _ = terminate_process_group_by_pid(pid);
            panic!("timed out waiting for {what}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_child_exit_without_reaping(child: &mut Child, what: &str) {
    let deadline = Instant::now() + SIGNAL_WAIT_LIMIT;
    loop {
        let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
        // SAFETY: `info` is a writable siginfo_t for this child's pid; WNOWAIT
        // observes the exit without reaping the child.
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                child.id() as libc::id_t,
                info.as_mut_ptr(),
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result == 0 {
            // SAFETY: `waitid` returned 0 and initialized `info`.
            let info = unsafe { info.assume_init() };
            if info.si_signo == libc::SIGCHLD {
                return;
            }
        } else {
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                stop_child_and_report(
                    child,
                    &format!("waitid failed while waiting for {what}: {error}"),
                );
            }
            continue;
        }
        if Instant::now() >= deadline {
            stop_child_and_report(child, &format!("timed out waiting for {what}"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn limit_options(limit: usize) -> BoundedProcessOptions {
    BoundedProcessOptions {
        stream_limit_bytes: limit,
        ..BoundedProcessOptions::default()
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn parse_seam_line(line: &str) -> (u64, usize, usize) {
    let rest = line
        .strip_prefix("[commandagent: ")
        .expect("seam marker prefix");
    let rest = rest
        .strip_suffix(" bytes of the output are kept]")
        .expect("seam marker suffix");
    let (dropped_part, keep_part) = rest
        .split_once(" bytes dropped here; only the first ")
        .expect("seam dropped part");
    let (head_part, tail_part) = keep_part.split_once(" and last ").expect("seam keep part");
    (
        dropped_part.parse().expect("dropped number"),
        head_part.parse().expect("head number"),
        tail_part.parse().expect("tail number"),
    )
}

fn parse_final_line(line: &str) -> (usize, u64, u64) {
    let rest = line
        .strip_prefix("[commandagent: output exceeded ")
        .expect("final marker prefix");
    let rest = rest
        .strip_suffix(
            " bytes were dropped from the middle, so line and byte counts above exclude them]",
        )
        .expect("final marker suffix");
    let (limit_part, rest) = rest.split_once(" bytes; ").expect("final limit part");
    let (dropped_part, total_part) = rest.split_once(" of ").expect("final dropped part");
    (
        limit_part.parse().expect("limit number"),
        dropped_part.parse().expect("final dropped number"),
        total_part.parse().expect("total number"),
    )
}

fn assert_dropped_output(bytes: &[u8], original: &[u8], limit: usize) -> (usize, usize, u64) {
    let seam_start = find_subslice(bytes, b"[commandagent: ").expect("seam marker");
    assert!(
        seam_start == 0 || bytes[seam_start - 1] == b'\n',
        "seam marker must start at a line head"
    );
    let seam_end = seam_start
        + bytes[seam_start..]
            .iter()
            .position(|byte| *byte == b'\n')
            .expect("seam marker newline");
    let seam_line = std::str::from_utf8(&bytes[seam_start..seam_end]).unwrap();
    assert!(!seam_line.as_bytes().contains(&0), "seam marker has NUL");
    let (dropped, head_len, tail_len) = parse_seam_line(seam_line);
    assert!(
        head_len + tail_len <= limit,
        "kept {head_len}+{tail_len} bytes over limit {limit}"
    );
    let total = original.len() as u64;
    assert_eq!(dropped, total - head_len as u64 - tail_len as u64);
    assert_eq!(bytes[..head_len], original[..head_len]);
    let tail_start = seam_end + 1;
    assert_eq!(
        &bytes[tail_start..tail_start + tail_len],
        &original[original.len() - tail_len..]
    );

    let after_tail = tail_start + tail_len;
    let final_prefix = b"[commandagent: output exceeded ";
    let final_start =
        after_tail + find_subslice(&bytes[after_tail..], final_prefix).expect("final marker");
    let between = &bytes[after_tail..final_start];
    assert!(
        between.is_empty() || between == b"\n",
        "unexpected bytes between tail and final marker: {between:?}"
    );
    assert!(
        final_start == 0 || bytes[final_start - 1] == b'\n',
        "final marker must start at a line head"
    );
    let final_line = std::str::from_utf8(&bytes[final_start..]).unwrap();
    assert!(!final_line.as_bytes().contains(&0), "final marker has NUL");
    let (final_limit, final_dropped, final_total) = parse_final_line(final_line);
    assert_eq!(final_limit, limit);
    assert_eq!(final_dropped, dropped);
    assert_eq!(final_total, total);
    assert_eq!(
        find_subslice(&bytes[final_start + 1..], b"[commandagent:"),
        None,
        "only two markers are expected"
    );
    (head_len, tail_len, dropped)
}

#[test]
fn large_stdout_output_is_captured_without_timing_out() {
    let dir = tempfile::tempdir().unwrap();
    let payload = payload_bytes(2 * 1024 * 1024, 0);
    let file = write_payload(dir.path(), "payload.bin", &payload);
    let mut command = shell(&format!("cat {}", quote(&file)));

    let output = run_with_timeout(&mut command, Duration::from_secs(10)).unwrap();

    assert_eq!(output.kind, BoundedProcessOutcomeKind::Exited);
    assert_eq!(output.status.unwrap().code(), Some(0));
    assert_eq!(output.stdout, payload);
    assert!(output.stderr.is_empty());
    assert_eq!(output.stdout_dropped_bytes, 0);
    assert_eq!(output.stderr_dropped_bytes, 0);
    assert!(output.success());
}

#[test]
fn large_stderr_output_and_nonzero_exit_are_captured() {
    let dir = tempfile::tempdir().unwrap();
    let payload = payload_bytes(2 * 1024 * 1024, 1);
    let file = write_payload(dir.path(), "payload.bin", &payload);
    let mut command = shell(&format!("cat {} >&2; exit 3", quote(&file)));

    let output = run_with_timeout(&mut command, Duration::from_secs(10)).unwrap();

    assert_eq!(output.kind, BoundedProcessOutcomeKind::Exited);
    assert_eq!(output.status.unwrap().code(), Some(3));
    assert!(output.stdout.is_empty());
    assert_eq!(output.stderr, payload);
    assert_eq!(output.stdout_dropped_bytes, 0);
    assert_eq!(output.stderr_dropped_bytes, 0);
    assert!(!output.success());
}

#[test]
fn large_stdout_and_stderr_outputs_are_captured_together() {
    let dir = tempfile::tempdir().unwrap();
    let payload = payload_bytes(2 * 1024 * 1024, 2);
    let file = write_payload(dir.path(), "payload.bin", &payload);
    let path = quote(&file);
    let mut command = shell(&format!("(cat {path}) & (cat {path} >&2) & wait"));

    let output = run_with_timeout(&mut command, Duration::from_secs(10)).unwrap();

    assert_eq!(output.kind, BoundedProcessOutcomeKind::Exited);
    assert_eq!(output.status.unwrap().code(), Some(0));
    assert_eq!(output.stdout, payload);
    assert_eq!(output.stderr, payload);
    assert_eq!(output.stdout_dropped_bytes, 0);
    assert_eq!(output.stderr_dropped_bytes, 0);
    assert!(output.success());
}

#[test]
fn cancelled_child_with_large_output_returns_user_abort_and_output() {
    let dir = tempfile::tempdir().unwrap();
    let payload = payload_bytes(200_000, 3);
    let file = write_payload(dir.path(), "payload.bin", &payload);
    let pidfile = dir.path().join("pid");
    let marker = dir.path().join("ready");
    let script = format!(
        "echo $$ > {pid}; cat {file}; touch {marker}; exec sleep 30",
        pid = quote(&pidfile),
        file = quote(&file),
        marker = quote(&marker),
    );
    let mut command = shell(&script);
    let seen = Arc::new(OnceLock::new());
    let flag = marker.clone();
    let seen_cancel = Arc::clone(&seen);

    let output = run_with_timeout_and_options(
        &mut command,
        Duration::from_secs(30),
        move || {
            if flag.exists() {
                let _ = seen_cancel.set(Instant::now());
                true
            } else {
                false
            }
        },
        || false,
        BoundedProcessOptions::default(),
    )
    .unwrap();

    assert_eq!(output.kind, BoundedProcessOutcomeKind::CommandAbortedByUser);
    assert_eq!(output.stdout, payload);
    assert_eq!(output.stdout_dropped_bytes, 0);
    let signal_at = *seen.get().expect("cancel signal observed");
    assert!(
        signal_at.elapsed() < Duration::from_secs(4),
        "{:?}",
        signal_at.elapsed()
    );
    assert_group_gone(read_pid(&pidfile));
}

#[test]
fn forced_cancel_stops_child_that_ignores_term() {
    let dir = tempfile::tempdir().unwrap();
    let payload = payload_bytes(200_000, 4);
    let file = write_payload(dir.path(), "payload.bin", &payload);
    let pidfile = dir.path().join("pid");
    let marker = dir.path().join("ready");
    let script = format!(
        "trap '' TERM; echo $$ > {pid}; cat {file}; touch {marker}; {spin}",
        pid = quote(&pidfile),
        file = quote(&file),
        marker = quote(&marker),
        spin = hanging_fake::spin(),
    );
    let mut command = shell(&script);
    let seen = Arc::new(OnceLock::new());
    let cancel_flag = marker.clone();
    let seen_cancel = Arc::clone(&seen);
    let force_flag = marker.clone();

    let output = run_with_timeout_and_options(
        &mut command,
        Duration::from_secs(30),
        move || {
            if cancel_flag.exists() {
                let _ = seen_cancel.set(Instant::now());
                true
            } else {
                false
            }
        },
        move || force_flag.exists(),
        BoundedProcessOptions::default(),
    )
    .unwrap();

    assert_eq!(output.kind, BoundedProcessOutcomeKind::CommandAbortedByUser);
    assert_eq!(output.stdout, payload);
    let signal_at = *seen.get().expect("cancel signal observed");
    assert!(
        signal_at.elapsed() < Duration::from_secs(2),
        "{:?}",
        signal_at.elapsed()
    );
    assert_group_gone(read_pid(&pidfile));
}

#[test]
fn large_output_child_times_out_with_full_output() {
    let dir = tempfile::tempdir().unwrap();
    let payload = payload_bytes(200_000, 5);
    let file = write_payload(dir.path(), "payload.bin", &payload);
    let ready = dir.path().join("ready");
    let mut command = shell(&format!(
        "cat {file}; touch {ready}; exec sleep 30",
        file = quote(&file),
        ready = quote(&ready),
    ));
    let child = spawn_child(&mut command).unwrap();
    let pid = child.id();
    let gate_ready = ready.clone();
    let gate_seen = Arc::new(OnceLock::new());
    let seen_gate = Arc::clone(&gate_seen);
    let gate = move || {
        if !gate_ready.exists() {
            wait_for_signal_blocking(&gate_ready, "large-output write completion", pid);
        }
        let _ = seen_gate.set(Instant::now());
        false
    };

    let output = wait_with_timeout_and_options(
        child,
        Duration::from_secs(2),
        gate,
        || false,
        BoundedProcessOptions::default(),
    )
    .unwrap();

    assert_eq!(output.kind, BoundedProcessOutcomeKind::TimedOut);
    assert_eq!(output.stdout, payload);
    assert!(!output.success());
    let signal_at = *gate_seen.get().expect("write-completion signal observed");
    assert!(
        signal_at.elapsed() < Duration::from_secs(5),
        "{:?}",
        signal_at.elapsed()
    );
    assert_group_gone(pid);
}

#[test]
fn grandchild_output_after_child_exit_is_captured() {
    let mut command = shell("(sleep 0.2; printf 'grandchild-tail') & exit 0");

    let output = run_with_timeout(&mut command, Duration::from_secs(30)).unwrap();

    assert_eq!(output.kind, BoundedProcessOutcomeKind::Exited);
    assert_eq!(output.status.unwrap().code(), Some(0));
    assert_eq!(output.stdout, b"grandchild-tail");
    assert!(output.success());
}

#[test]
fn grandchild_holding_pipe_after_child_exit_times_out_quickly() {
    let dir = tempfile::tempdir().unwrap();
    let ready = dir.path().join("ready");
    let mut command = shell(&format!(
        "sleep 3 & touch {ready}; exit 0",
        ready = quote(&ready)
    ));
    let mut child = spawn_child(&mut command).unwrap();
    let pid = child.id();
    wait_for_signal_file(&mut child, &ready, "grandchild-holding-pipe ready signal");
    wait_for_child_exit_without_reaping(&mut child, "parent exit before timeout");
    let started = Instant::now();

    let output = wait_with_timeout(child, Duration::from_millis(200)).unwrap();

    assert_eq!(
        output.kind,
        BoundedProcessOutcomeKind::TimedOut,
        "elapsed {:?}",
        output.elapsed
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "took {:?}",
        started.elapsed()
    );
    assert_eq!(output.status.unwrap().code(), Some(0));
    assert!(!output.success());
    assert_group_gone(pid);
}

#[test]
fn cancelled_grandchild_holding_pipe_returns_user_abort_quickly() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("ready");
    let mut command = shell(&format!(
        "sleep 3 & touch {marker}; exit 0",
        marker = quote(&marker),
    ));
    let mut child = spawn_child(&mut command).unwrap();
    let pid = child.id();
    wait_for_signal_file(&mut child, &marker, "cancelled grandchild ready signal");
    let flag = marker.clone();
    let started = Instant::now();

    let output = wait_with_timeout_and_options(
        child,
        Duration::from_secs(30),
        move || flag.exists(),
        || false,
        BoundedProcessOptions::default(),
    )
    .unwrap();

    assert_eq!(output.kind, BoundedProcessOutcomeKind::CommandAbortedByUser);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "took {:?}",
        started.elapsed()
    );
    assert!(!output.success());
    assert_group_gone(pid);
}

#[test]
fn grandchild_ignoring_term_is_killed_after_grace() {
    let dir = tempfile::tempdir().unwrap();
    let ready = dir.path().join("ready");
    let ready_path = quote(&ready);
    let script = format!("sh -c \"trap '' TERM; touch {ready_path}; exec sleep 3\" & exit 0");
    let mut command = shell(&script);
    let mut child = spawn_child(&mut command).unwrap();
    let pid = child.id();
    wait_for_signal_file(&mut child, &ready, "term-ignoring grandchild ready signal");
    wait_for_child_exit_without_reaping(&mut child, "parent exit before timeout");
    let started = Instant::now();

    let output = wait_with_timeout(child, Duration::from_millis(200)).unwrap();

    assert_eq!(output.kind, BoundedProcessOutcomeKind::TimedOut);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "took {:?}",
        started.elapsed()
    );
    assert_eq!(output.status.unwrap().code(), Some(0));
    assert!(!output.success());
    assert_group_gone(pid);
}

#[test]
fn setsid_grandchild_does_not_block_return_and_pipe_closes() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("escape.py");
    let marker = dir.path().join("broken-pipe");
    let ready = dir.path().join("ready");
    let go = dir.path().join("go");
    fs::write(
        &script,
        "import os\nimport signal\nimport sys\nimport time\n\nsignal.signal(signal.SIGPIPE, signal.SIG_IGN)\nos.setsid()\nopen(sys.argv[2], \"a\").close()\ndeadline = time.monotonic() + 30.0\nwhile not os.path.exists(sys.argv[3]):\n    if time.monotonic() >= deadline:\n        sys.exit(0)\n    time.sleep(0.02)\ntry:\n    os.write(1, b\"late\\n\")\nexcept BrokenPipeError:\n    with open(sys.argv[1], \"w\", encoding=\"utf-8\") as handle:\n        handle.write(\"broken\")\n",
    )
    .unwrap();
    let mut command = shell(&format!(
        "python3 {script} {marker} {ready} {go} & exit 0",
        script = quote(&script),
        marker = quote(&marker),
        ready = quote(&ready),
        go = quote(&go),
    ));
    let mut child = spawn_child(&mut command).unwrap();
    let pid = child.id();
    wait_for_signal_file(&mut child, &ready, "setsid grandchild ready signal");
    let started = Instant::now();

    let output = wait_with_timeout_and_options(
        child,
        Duration::from_millis(500),
        || false,
        || false,
        BoundedProcessOptions::default(),
    )
    .unwrap();

    assert_eq!(output.kind, BoundedProcessOutcomeKind::TimedOut);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "took {:?}",
        started.elapsed()
    );
    assert_eq!(output.status.unwrap().code(), Some(0));
    assert!(!output.success());
    assert_group_gone(pid);
    fs::write(&go, b"").unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut marker_text = String::new();
    while Instant::now() < deadline {
        if let Ok(text) = fs::read_to_string(&marker) {
            marker_text = text;
            if marker_text == "broken" {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(marker_text, "broken");
}

#[test]
fn child_writing_during_cancel_grace_is_captured() {
    let dir = tempfile::tempdir().unwrap();
    let first = payload_bytes(100_000, 6);
    let second = payload_bytes(100_000, 7);
    let first_file = write_payload(dir.path(), "first.bin", &first);
    let second_file = write_payload(dir.path(), "second.bin", &second);
    let marker = dir.path().join("ready");
    let script = format!(
        "trap 'cat {second}; exit 0' TERM; cat {first}; touch {marker}; i=0; while [ \"$i\" -lt 200 ]; do sleep 0.05; i=$((i+1)); done; exit 0",
        second = quote(&second_file),
        first = quote(&first_file),
        marker = quote(&marker),
    );
    let mut command = shell(&script);
    let seen = Arc::new(OnceLock::new());
    let flag = marker.clone();
    let seen_cancel = Arc::clone(&seen);

    let output = run_with_timeout_and_options(
        &mut command,
        Duration::from_secs(30),
        move || {
            if flag.exists() {
                let _ = seen_cancel.set(Instant::now());
                true
            } else {
                false
            }
        },
        || false,
        BoundedProcessOptions {
            user_interrupt_grace: Duration::from_secs(2),
            ..BoundedProcessOptions::default()
        },
    )
    .unwrap();

    assert_eq!(output.kind, BoundedProcessOutcomeKind::CommandAbortedByUser);
    let expected = [first, second].concat();
    assert_eq!(output.stdout, expected);
    let signal_at = *seen.get().expect("cancel signal observed");
    assert!(
        signal_at.elapsed() < Duration::from_secs(3),
        "{:?}",
        signal_at.elapsed()
    );
}

#[test]
fn output_at_or_below_limit_is_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    for length in [255usize, 256] {
        let payload = payload_bytes(length, 8);
        let file = write_payload(dir.path(), &format!("payload-{length}.bin"), &payload);
        let mut command = shell(&format!("cat {}", quote(&file)));

        let output = run_with_timeout_and_options(
            &mut command,
            Duration::from_secs(5),
            || false,
            || false,
            limit_options(256),
        )
        .unwrap();

        assert_eq!(output.kind, BoundedProcessOutcomeKind::Exited);
        assert_eq!(output.stdout, payload);
        assert_eq!(output.stdout_dropped_bytes, 0);
        assert!(find_subslice(&output.stdout, b"[commandagent:").is_none());
    }
}

#[test]
fn output_one_byte_over_limit_has_markers_and_matching_counts() {
    let dir = tempfile::tempdir().unwrap();
    let payload = payload_bytes(257, 9);
    let file = write_payload(dir.path(), "payload.bin", &payload);
    let mut command = shell(&format!("cat {}", quote(&file)));

    let output = run_with_timeout_and_options(
        &mut command,
        Duration::from_secs(5),
        || false,
        || false,
        limit_options(256),
    )
    .unwrap();

    assert_eq!(output.kind, BoundedProcessOutcomeKind::Exited);
    let (_, _, dropped) = assert_dropped_output(&output.stdout, &payload, 256);
    assert_eq!(dropped, 1);
    assert_eq!(output.stdout_dropped_bytes, 1);
}

#[test]
fn output_much_over_limit_keeps_head_and_tail() {
    let dir = tempfile::tempdir().unwrap();
    let payload = payload_bytes(10_013, 10);
    let file = write_payload(dir.path(), "payload.bin", &payload);
    let mut command = shell(&format!("cat {}", quote(&file)));

    let output = run_with_timeout_and_options(
        &mut command,
        Duration::from_secs(5),
        || false,
        || false,
        limit_options(512),
    )
    .unwrap();

    assert_eq!(output.kind, BoundedProcessOutcomeKind::Exited);
    let (head_len, tail_len, dropped) = assert_dropped_output(&output.stdout, &payload, 512);
    assert_eq!(dropped, 10_013 - head_len as u64 - tail_len as u64);
    assert_eq!(output.stdout_dropped_bytes, dropped);
}

#[test]
fn output_over_limit_splitting_utf8_is_kept_as_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let payload = "あ".repeat(1_000).into_bytes();
    let file = write_payload(dir.path(), "payload.bin", &payload);
    let mut command = shell(&format!("cat {}", quote(&file)));

    let output = run_with_timeout_and_options(
        &mut command,
        Duration::from_secs(5),
        || false,
        || false,
        limit_options(100),
    )
    .unwrap();

    assert_eq!(output.kind, BoundedProcessOutcomeKind::Exited);
    let (head_len, tail_len, dropped) = assert_dropped_output(&output.stdout, &payload, 100);
    assert_eq!(dropped, 3_000 - head_len as u64 - tail_len as u64);
    assert_eq!(output.stdout_dropped_bytes, dropped);
}

#[test]
fn stderr_over_limit_reports_stderr_dropped_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let payload = payload_bytes(1_001, 11);
    let file = write_payload(dir.path(), "payload.bin", &payload);
    let mut command = shell(&format!("cat {} >&2", quote(&file)));

    let output = run_with_timeout_and_options(
        &mut command,
        Duration::from_secs(5),
        || false,
        || false,
        limit_options(256),
    )
    .unwrap();

    assert_eq!(output.kind, BoundedProcessOutcomeKind::Exited);
    assert!(output.stdout.is_empty());
    assert_eq!(output.stdout_dropped_bytes, 0);
    let (head_len, tail_len, dropped) = assert_dropped_output(&output.stderr, &payload, 256);
    assert_eq!(dropped, 1_001 - head_len as u64 - tail_len as u64);
    assert_eq!(output.stderr_dropped_bytes, dropped);
}

#[test]
fn success_is_false_when_kind_is_not_exited() {
    let success_status = Command::new("sh").arg("-c").arg("exit 0").status().unwrap();
    let failure_status = Command::new("sh").arg("-c").arg("exit 1").status().unwrap();
    let exited_success = BoundedProcessOutput {
        kind: BoundedProcessOutcomeKind::Exited,
        status: Some(success_status),
        stdout: Vec::new(),
        stderr: Vec::new(),
        elapsed: Duration::ZERO,
        stdout_dropped_bytes: 0,
        stderr_dropped_bytes: 0,
        stdout_seam: None,
        stderr_seam: None,
    };
    assert!(exited_success.success());
    let exited_failure = BoundedProcessOutput {
        kind: BoundedProcessOutcomeKind::Exited,
        status: Some(failure_status),
        stdout: Vec::new(),
        stderr: Vec::new(),
        elapsed: Duration::ZERO,
        stdout_dropped_bytes: 0,
        stderr_dropped_bytes: 0,
        stdout_seam: None,
        stderr_seam: None,
    };
    assert!(!exited_failure.success());

    for kind in [
        BoundedProcessOutcomeKind::TimedOut,
        BoundedProcessOutcomeKind::Cancelled,
        BoundedProcessOutcomeKind::CommandAbortedByUser,
    ] {
        let output = BoundedProcessOutput {
            kind,
            status: Some(success_status),
            stdout: Vec::new(),
            stderr: Vec::new(),
            elapsed: Duration::ZERO,
            stdout_dropped_bytes: 0,
            stderr_dropped_bytes: 0,
            stdout_seam: None,
            stderr_seam: None,
        };
        assert!(!output.success(), "{kind:?}");
    }
}

fn spill_workspace(dir: &Path) -> PathBuf {
    let ws = dir.join("ws");
    fs::create_dir_all(&ws).unwrap();
    ws.canonicalize().unwrap()
}

fn run_bash_with_spill(
    command: &str,
    ws: &Path,
    store: &SpillStore,
) -> commandagent::tools::bash::BashOutcome {
    run_structured_cancel_and_force_with_spill(
        command,
        ws,
        false,
        Duration::from_secs(30),
        || false,
        || false,
        store,
    )
    .unwrap()
}

fn run_bash_without_spill(command: &str, ws: &Path) -> commandagent::tools::bash::BashOutcome {
    run_structured_cancel_and_force(
        command,
        ws,
        false,
        Duration::from_secs(30),
        || false,
        || false,
    )
    .unwrap()
}

fn fixed_line_payload(line_count: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(line_count * 64);
    for index in 0..line_count {
        let line = format!("{index:06} {}\n", "x".repeat(56));
        debug_assert_eq!(line.len(), 64);
        bytes.extend_from_slice(line.as_bytes());
    }
    bytes
}

fn long_secret_1472() -> String {
    format!("SEC1_1472_{}", "Q".repeat(16_375 - 10))
}

fn seam_crossing_output(
    secret: &str,
    head_tail_gap: usize,
    before_head_end: usize,
    line_prefix: &[u8],
) -> Vec<u8> {
    let head_len = 4 * 1024 * 1024;
    let total = 8 * 1024 * 1024 + head_tail_gap;
    let mut payload = vec![b'a'; total];
    let secret_start = head_len - before_head_end;
    let line_start = secret_start - line_prefix.len();
    payload[line_start..secret_start].copy_from_slice(line_prefix);
    if line_start > 0 {
        payload[line_start - 1] = b'\n';
    }
    payload[secret_start..secret_start + secret.len()].copy_from_slice(secret.as_bytes());
    for byte in &mut payload[secret_start + secret.len()..] {
        *byte = b'b';
    }
    payload
}

fn marker_line(text: &str) -> &str {
    let start = text.find("[commandagent:").expect("marker line");
    let end = text[start..]
        .find('\n')
        .map(|offset| start + offset)
        .unwrap_or(text.len());
    &text[start..end]
}

fn bash_marker_line(text: &str) -> &str {
    text.lines()
        .find(|line| line.starts_with("[commandagent: bash output truncated"))
        .expect("bash marker line")
}

fn event_lines(path: &Path) -> Vec<serde_json::Value> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn spill_file_paths(store: &SpillStore) -> Vec<PathBuf> {
    let dir = store.bash_dir().expect("bash spill dir");
    let mut paths: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    paths.sort();
    paths
}

struct ScopeReset;

impl Drop for ScopeReset {
    fn drop(&mut self) {
        reset_scopes_for_tests();
    }
}

#[test]
fn bash_1_5mib_output_completes_within_30s() {
    let dir = tempfile::tempdir().unwrap();
    let ws = spill_workspace(dir.path());
    let payload = payload_bytes(1_572_864, 12);
    fs::write(ws.join("payload.bin"), &payload).unwrap();
    let store = SpillStore::with_root(
        &dir.path().join("spill"),
        "sess-1472-1m5",
        false,
        SystemTime::now(),
        None,
    );

    let started = Instant::now();
    let outcome = run_bash_with_spill("cat payload.bin", &ws, &store);
    let elapsed = started.elapsed();
    eprintln!("issue1472 1.5MiB bash elapsed: {elapsed:?}");

    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    assert!(elapsed < Duration::from_secs(30), "{elapsed:?}");
    assert!(
        outcome
            .stdout
            .as_bytes()
            .ends_with(&payload[payload.len() - 16_000..])
    );
}

#[test]
fn bash_5mib_output_saves_head_and_tail_file_and_history_says_truncated() {
    let dir = tempfile::tempdir().unwrap();
    let ws = spill_workspace(dir.path());
    let payload = payload_bytes(5 * 1024 * 1024, 13);
    fs::write(ws.join("payload.bin"), &payload).unwrap();
    let store = SpillStore::with_root(
        &dir.path().join("spill"),
        "sess-1472-5m",
        false,
        SystemTime::now(),
        None,
    );

    let started = Instant::now();
    let outcome = run_bash_with_spill("cat payload.bin", &ws, &store);
    let elapsed = started.elapsed();
    eprintln!("issue1472 5MiB bash elapsed: {elapsed:?}");

    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    assert!(elapsed < Duration::from_secs(30), "{elapsed:?}");
    assert!(
        outcome
            .stdout
            .as_bytes()
            .ends_with(&payload[payload.len() - 16_000..])
    );
    assert!(
        outcome
            .stdout
            .contains("truncated output (first 2 MiB and last 2 MiB of 5242880 bytes) saved to "),
        "{}",
        outcome.stdout
    );

    let paths = spill_file_paths(&store);
    assert_eq!(paths.len(), 1);
    let saved = fs::read(&paths[0]).unwrap();
    let tail_len = FILE_LIMIT_BYTES - FILE_HEAD_BYTES;
    assert!(saved.starts_with(&payload[..FILE_HEAD_BYTES]));
    assert!(saved.ends_with(&payload[payload.len() - tail_len..]));
    let saved_text = String::from_utf8_lossy(&saved);
    let file_marker = saved_text
        .lines()
        .find(|line| line.starts_with("[commandagent: spill file truncated"))
        .expect("file marker");
    assert!(
        file_marker.starts_with("[commandagent: spill file truncated: original lines "),
        "{file_marker}"
    );

    let formatted = format_outcome(&outcome);
    let message = tool_message(&store, "Bash", Some("call-5mib".to_string()), formatted);
    let history = message.content;
    assert!(history.len() <= 4_000, "{history}");
    assert!(history.contains("truncated stdout saved to "), "{history}");
    assert!(!history.contains("full stdout saved to "), "{history}");
}

#[test]
fn bash_9mib_output_with_dropped_bytes_uses_dropped_wording_and_stays_savable() {
    let dir = tempfile::tempdir().unwrap();
    let ws = spill_workspace(dir.path());
    let payload = payload_bytes(9 * 1024 * 1024, 14);
    fs::write(ws.join("payload.bin"), &payload).unwrap();
    let events = dir.path().join("events.jsonl");
    let store = SpillStore::with_root(
        &dir.path().join("spill"),
        "sess-1472-9m",
        false,
        SystemTime::now(),
        Some(events.clone()),
    );

    let outcome = run_bash_with_spill("cat payload.bin", &ws, &store);

    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    assert!(
        outcome
            .stdout
            .contains("[commandagent: bash output truncated: the middle was omitted; capture dropped 1048576 bytes]"),
        "dropped marker must name only the capture dropped bytes"
    );
    assert!(
        !outcome.stdout.contains("kept first"),
        "dropped marker must not state kept lengths"
    );
    assert!(
        !outcome.stdout.contains("omitted lines "),
        "dropped marker must not state original line numbers"
    );
    assert!(
        outcome
            .stdout
            .contains("truncated output (first 2 MiB and last 2 MiB of 9437184 bytes) saved to "),
        "guidance must state the capture total"
    );
    assert!(
        !outcome.stdout.contains("full output saved to"),
        "dropped output must not be called full"
    );

    let paths = spill_file_paths(&store);
    assert_eq!(paths.len(), 1);
    let saved = fs::read(&paths[0]).unwrap();
    assert!(saved.starts_with(&payload[..FILE_HEAD_BYTES]));
    let saved_text = String::from_utf8_lossy(&saved);
    let file_marker = saved_text
        .lines()
        .find(|line| line.starts_with("[commandagent: spill file truncated"))
        .expect("file marker");
    assert_eq!(
        file_marker,
        "[commandagent: spill file truncated: the middle was omitted; capture dropped 1048576 bytes]"
    );
    assert!(!file_marker.contains("original lines"));
    assert!(!file_marker.contains("full"));

    let events = event_lines(&events);
    let spilled: Vec<_> = events
        .iter()
        .filter(|event| event["event"] == "bash_output_spilled")
        .collect();
    assert_eq!(spilled.len(), 1);
    assert_eq!(spilled[0]["stream"], "stdout");
    assert_eq!(spilled[0]["bytes"].as_u64(), Some(9_437_184));

    let formatted = format_outcome(&outcome);
    let message = tool_message(&store, "Bash", Some("call-9mib".to_string()), formatted);
    let history = message.content;
    assert!(history.len() <= 4_000);
    assert!(history.contains("truncated stdout saved to "));
    assert!(!history.contains("full stdout saved to "));
    assert!(!history.contains(" are omitted above"));

    let second = payload_bytes(30_000, 15);
    fs::write(ws.join("second.bin"), &second).unwrap();
    let next = run_bash_with_spill("cat second.bin", &ws, &store);
    assert_eq!(next.kind, BashOutcomeKind::Success);
    assert_eq!(spill_file_paths(&store).len(), 2);
}

#[test]
fn bash_dropped_output_whose_scrubbed_content_fits_file_limit_is_refused_and_next_spill_saves() {
    let dir = tempfile::tempdir().unwrap();
    let ws = spill_workspace(dir.path());
    let secret = "S".repeat(1024);
    let mut payload = String::new();
    for _ in 0..9_216 {
        payload.push_str(&secret);
        payload.push('\n');
    }
    assert!(payload.len() > 8 * 1024 * 1024);
    fs::write(ws.join("secret.bin"), &payload).unwrap();
    let events = dir.path().join("events.jsonl");
    let store = SpillStore::with_root(
        &dir.path().join("spill"),
        "sess-1472-refuse",
        false,
        SystemTime::now(),
        Some(events.clone()),
    );

    let outcome = {
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_1472_SECRET", &secret)
            .unwrap();
        install_scope(catalog, Some(&ws), None);
        let _reset = ScopeReset;
        run_bash_with_spill("cat secret.bin", &ws, &store)
    };

    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    assert!(
        outcome
            .stdout
            .contains("truncated output not saved: spill_limit"),
        "{}",
        outcome.stdout
    );
    assert!(
        !outcome.stdout.contains("full output not saved"),
        "{}",
        outcome.stdout
    );
    assert!(spill_file_paths(&store).is_empty());
    let events_text = fs::read_to_string(&events).unwrap_or_default();
    assert!(
        events_text.contains("\"event\":\"bash_output_spill_skipped\""),
        "{events_text}"
    );
    assert!(
        events_text.contains("\"reason\":\"spill_limit\""),
        "{events_text}"
    );

    let next_payload = payload_bytes(30_000, 16);
    fs::write(ws.join("next.bin"), &next_payload).unwrap();
    let next = run_bash_with_spill("cat next.bin", &ws, &store);
    assert_eq!(next.kind, BashOutcomeKind::Success);
    assert_eq!(spill_file_paths(&store).len(), 1);
    assert!(next.stdout.contains("saved to "), "{}", next.stdout);
    assert!(!next.stdout.contains("not saved"), "{}", next.stdout);
}

#[test]
fn bash_multiline_1_5mib_keeps_line_marker_and_full_saved_file() {
    let dir = tempfile::tempdir().unwrap();
    let ws = spill_workspace(dir.path());
    let payload = fixed_line_payload(24_576);
    fs::write(ws.join("payload.bin"), &payload).unwrap();
    let store = SpillStore::with_root(
        &dir.path().join("spill"),
        "sess-1472-1m5-lines",
        false,
        SystemTime::now(),
        None,
    );

    let outcome = run_bash_with_spill("cat payload.bin", &ws, &store);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);

    let paths = spill_file_paths(&store);
    assert_eq!(paths.len(), 1);
    let quoted = quote_spill_path(&paths[0].to_string_lossy());
    let expected_marker = format!(
        "[commandagent: bash output truncated: omitted lines 126-24326 (24201 lines, 1548864 bytes) of 24576; kept first 8000 and last 16000 bytes]; full output saved to {quoted}; read the omitted lines with sed -n '126,325p' {quoted} or grep -n PATTERN {quoted} (at most 200 lines per call)"
    );
    assert_eq!(bash_marker_line(&outcome.stdout), expected_marker);
    assert_eq!(fs::read(&paths[0]).unwrap(), payload);
}

#[test]
fn bash_multiline_5mib_saved_file_and_history_match_fixed_text() {
    let dir = tempfile::tempdir().unwrap();
    let ws = spill_workspace(dir.path());
    let payload = fixed_line_payload(81_920);
    fs::write(ws.join("payload.bin"), &payload).unwrap();
    let events = dir.path().join("events.jsonl");
    let store = SpillStore::with_root(
        &dir.path().join("spill"),
        "sess-1472-5m-lines",
        false,
        SystemTime::now(),
        Some(events.clone()),
    );

    let outcome = run_bash_with_spill("cat payload.bin", &ws, &store);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);

    let paths = spill_file_paths(&store);
    assert_eq!(paths.len(), 1);
    let quoted = quote_spill_path(&paths[0].to_string_lossy());
    let expected_marker = format!(
        "[commandagent: bash output truncated: omitted lines 126-81670 (81545 lines, 5218880 bytes) of 81920; kept first 8000 and last 16000 bytes]; truncated output (first 2 MiB and last 2 MiB of 5242880 bytes) saved to {quoted}; original lines 1-32768 keep their numbers, the gap is marked in the file; use grep -n PATTERN {quoted}"
    );
    assert_eq!(marker_line(&outcome.stdout), expected_marker);

    let saved = fs::read(&paths[0]).unwrap();
    let tail_len = FILE_LIMIT_BYTES - FILE_HEAD_BYTES;
    let saved_text = String::from_utf8_lossy(&saved);
    let file_marker = saved_text
        .lines()
        .find(|line| line.starts_with("[commandagent: spill file truncated"))
        .expect("file marker");
    assert_eq!(
        file_marker,
        "[commandagent: spill file truncated: original lines 32769-49152 (1048576 bytes) not saved]"
    );
    let marker_start = saved_text.find(file_marker).expect("marker start");
    let marker_end = marker_start + file_marker.len();
    assert_eq!(&saved[..marker_start], &payload[..FILE_HEAD_BYTES]);
    assert_eq!(
        &saved[marker_end + 1..],
        &payload[payload.len() - tail_len..]
    );

    let formatted = format_outcome(&outcome);
    let message = tool_message(
        &store,
        "Bash",
        Some("call-5mib-lines".to_string()),
        formatted,
    );
    let history = message.content;
    assert!(history.len() <= 4_000);
    assert!(history.contains("truncated stdout saved to "));
    assert!(!history.contains("full stdout saved to "));

    let events = event_lines(&events);
    let spilled: Vec<_> = events
        .iter()
        .filter(|event| event["event"] == "bash_output_spilled")
        .collect();
    assert_eq!(spilled.len(), 1);
    assert_eq!(spilled[0]["bytes"].as_u64(), Some(5_242_880));
    assert_eq!(spilled[0]["lines"].as_u64(), Some(81_920));
    assert_eq!(spilled[0]["file_truncated"], true);
}

#[test]
fn bash_multiline_9mib_dropped_output_keeps_saved_head_and_dropped_wording() {
    let dir = tempfile::tempdir().unwrap();
    let ws = spill_workspace(dir.path());
    let payload = fixed_line_payload(147_456);
    fs::write(ws.join("payload.bin"), &payload).unwrap();
    let events = dir.path().join("events.jsonl");
    let store = SpillStore::with_root(
        &dir.path().join("spill"),
        "sess-1472-9m-lines",
        false,
        SystemTime::now(),
        Some(events.clone()),
    );

    let outcome = run_bash_with_spill("cat payload.bin", &ws, &store);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);

    let paths = spill_file_paths(&store);
    assert_eq!(paths.len(), 1);
    let quoted = quote_spill_path(&paths[0].to_string_lossy());
    let expected_marker = format!(
        "[commandagent: bash output truncated: the middle was omitted; capture dropped 1048576 bytes]; truncated output (first 2 MiB and last 2 MiB of 9437184 bytes) saved to {quoted}; original lines 1-32768 keep their numbers, the gap is marked in the file; use grep -n PATTERN {quoted}"
    );
    assert_eq!(marker_line(&outcome.stdout), expected_marker);

    let saved = fs::read(&paths[0]).unwrap();
    assert!(saved.starts_with(&payload[..FILE_HEAD_BYTES]));
    let saved_text = String::from_utf8_lossy(&saved);
    assert!(
        !saved_text.contains("\n070000 "),
        "dropped middle bytes must not appear in the saved file"
    );
    let file_marker = saved_text
        .lines()
        .find(|line| line.starts_with("[commandagent: spill file truncated"))
        .expect("file marker");
    assert_eq!(
        file_marker,
        "[commandagent: spill file truncated: the middle was omitted; capture dropped 1048576 bytes]"
    );

    let formatted = format_outcome(&outcome);
    let message = tool_message(
        &store,
        "Bash",
        Some("call-9mib-lines".to_string()),
        formatted,
    );
    let history = message.content;
    assert!(history.len() <= 4_000);
    assert!(history.contains("truncated stdout saved to "));
    assert!(!history.contains("full stdout saved to "));
    assert!(!history.contains(" are omitted above"));
    assert!(history.contains("original lines 1-32768 keep their numbers"));
    assert!(history.contains("sed -n '1,200p'"));

    let events = event_lines(&events);
    let spilled: Vec<_> = events
        .iter()
        .filter(|event| event["event"] == "bash_output_spilled")
        .collect();
    assert_eq!(spilled.len(), 1);
    assert_eq!(spilled[0]["bytes"].as_u64(), Some(9_437_184));
}

#[test]
fn bash_stderr_only_dropped_output_keeps_stdout_normal() {
    let dir = tempfile::tempdir().unwrap();
    let ws = spill_workspace(dir.path());
    let payload = payload_bytes(9 * 1024 * 1024, 17);
    fs::write(ws.join("payload.bin"), &payload).unwrap();
    let events = dir.path().join("events.jsonl");
    let store = SpillStore::with_root(
        &dir.path().join("spill"),
        "sess-1472-stderr-drop",
        false,
        SystemTime::now(),
        Some(events.clone()),
    );

    let outcome = run_bash_with_spill("printf 'stdout-ok\\n'; cat payload.bin >&2", &ws, &store);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    assert_eq!(outcome.stdout, "stdout-ok\n");
    assert!(
        outcome
            .stderr
            .contains("[commandagent: bash output truncated: the middle was omitted; capture dropped 1048576 bytes]")
    );
    assert!(
        outcome
            .stderr
            .contains("truncated output (first 2 MiB and last 2 MiB of 9437184 bytes) saved to ")
    );
    assert!(!outcome.stderr.contains("full output saved to"));

    let paths = spill_file_paths(&store);
    assert_eq!(paths.len(), 1);
    assert!(paths[0].ends_with("001-stderr.log"));
    let saved_text = fs::read_to_string(&paths[0]).unwrap();
    let file_marker = saved_text
        .lines()
        .find(|line| line.starts_with("[commandagent: spill file truncated"))
        .expect("file marker");
    assert_eq!(
        file_marker,
        "[commandagent: spill file truncated: the middle was omitted; capture dropped 1048576 bytes]"
    );

    let events = event_lines(&events);
    let spilled: Vec<_> = events
        .iter()
        .filter(|event| event["event"] == "bash_output_spilled")
        .collect();
    assert_eq!(spilled.len(), 1);
    assert_eq!(spilled[0]["stream"], "stderr");
    assert_eq!(spilled[0]["bytes"].as_u64(), Some(9_437_184));

    let formatted = format_outcome(&outcome);
    let message = tool_message(
        &store,
        "Bash",
        Some("call-stderr-drop".to_string()),
        formatted,
    );
    let history = message.content;
    assert!(history.contains("truncated stderr saved to "));
    assert!(!history.contains("full stderr saved to "));
}

#[test]
fn bash_one_dropped_stream_leaves_the_other_stream_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let ws = spill_workspace(dir.path());
    let payload = payload_bytes(9 * 1024 * 1024, 18);
    fs::write(ws.join("payload.bin"), &payload).unwrap();
    let store = SpillStore::with_root(
        &dir.path().join("spill"),
        "sess-1472-one-stream",
        false,
        SystemTime::now(),
        None,
    );

    let outcome = run_bash_with_spill("cat payload.bin; printf 'stderr-ok\\n' >&2", &ws, &store);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    assert_eq!(outcome.stderr, "stderr-ok\n");
    assert!(
        outcome
            .stdout
            .contains("[commandagent: bash output truncated: the middle was omitted; capture dropped 1048576 bytes]")
    );
    assert!(
        outcome
            .stdout
            .contains("truncated output (first 2 MiB and last 2 MiB of 9437184 bytes) saved to ")
    );
    assert_eq!(spill_file_paths(&store).len(), 1);
    assert!(spill_file_paths(&store)[0].ends_with("001-stdout.log"));
}

#[test]
fn bash_long_secret_head_shrink_clamps_original_lines_and_hides_seam_fragment() {
    let dir = tempfile::tempdir().unwrap();
    let ws = spill_workspace(dir.path());
    let secret1 = long_secret_1472();
    let secret2 = "TAIL61472_ABCDEFGHIJKLMNOPQRSTUVWXYZ_0123456789_END".to_string();
    let split = 20;
    let mut payload = Vec::new();
    for index in 0..256 {
        let line = format!("L{index:06} {secret1}\n");
        assert_eq!(line.len(), 16_384);
        payload.extend_from_slice(line.as_bytes());
    }
    let mut middle = vec![b'm'; 4_096];
    middle[4_096 - split..].copy_from_slice(&secret2.as_bytes()[..split]);
    payload.extend_from_slice(&middle);
    let mut tail = Vec::with_capacity(4 * 1024 * 1024);
    tail.extend_from_slice(&secret2.as_bytes()[split..]);
    tail.push(b'\n');
    let mut index = 0usize;
    while tail.len() + 64 <= 4 * 1024 * 1024 {
        let line = format!("T{index:06} {}\n", "p".repeat(55));
        assert_eq!(line.len(), 64);
        tail.extend_from_slice(line.as_bytes());
        index += 1;
    }
    tail.resize(4 * 1024 * 1024, b't');
    payload.extend_from_slice(&tail);
    assert_eq!(payload.len(), 8_392_704);
    fs::write(ws.join("payload.bin"), &payload).unwrap();
    let events = dir.path().join("events.jsonl");
    let store = SpillStore::with_root(
        &dir.path().join("spill"),
        "sess-1472-long-secret",
        false,
        SystemTime::now(),
        Some(events.clone()),
    );

    let outcome = {
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_ONE", &secret1)
            .unwrap();
        catalog
            .register_credential("SYNTHETIC_TWO", &secret2)
            .unwrap();
        assert_eq!(catalog.len(), 2);
        install_scope(catalog, Some(&ws), None);
        let _reset = ScopeReset;
        run_bash_with_spill("cat payload.bin", &ws, &store)
    };
    assert_eq!(outcome.kind, BashOutcomeKind::Success);

    let paths = spill_file_paths(&store);
    assert_eq!(paths.len(), 1);
    let quoted = quote_spill_path(&paths[0].to_string_lossy());
    let expected_marker = format!(
        "[commandagent: bash output truncated: the middle was omitted; capture dropped 4096 bytes]; truncated output (first 2 MiB and last 2 MiB of 8392704 bytes) saved to {quoted}; original lines 1-256 keep their numbers, the gap is marked in the file; use grep -n PATTERN {quoted}"
    );
    assert_eq!(bash_marker_line(&outcome.stdout), expected_marker);

    let saved = fs::read(&paths[0]).unwrap();
    let saved_text = String::from_utf8_lossy(&saved);
    let tail_fragment = &secret2[split..];
    assert!(
        !outcome.stdout.contains(tail_fragment),
        "tail seam fragment must not appear in tool output"
    );
    assert!(
        !outcome.stderr.contains(tail_fragment),
        "tail seam fragment must not appear in stderr"
    );
    assert!(
        !outcome.summary.contains(tail_fragment),
        "tail seam fragment must not appear in summary"
    );
    assert!(
        !saved_text.contains(tail_fragment),
        "tail seam fragment must not appear in saved file"
    );
    assert!(
        !outcome.stdout.contains(&secret1) && !saved_text.contains(&secret1),
        "registered head secret must be redacted"
    );
    for (index, line) in saved_text.lines().take(256).enumerate() {
        let expected = format!("L{index:06} {REDACTED}");
        assert_eq!(line, expected, "saved line {} mismatch", index + 1);
    }
    let file_marker = saved_text
        .lines()
        .find(|line| line.starts_with("[commandagent: spill file truncated"))
        .expect("file marker");
    assert_eq!(
        file_marker,
        "[commandagent: spill file truncated: the middle was omitted; capture dropped 4096 bytes]"
    );

    let formatted = format_outcome(&outcome);
    let message = tool_message(
        &store,
        "Bash",
        Some("call-long-secret".to_string()),
        formatted,
    );
    let history = message.content;
    assert!(history.contains("truncated stdout saved to "));
    assert!(!history.contains("full stdout saved to "));
    assert!(!history.contains(" are omitted above"));
    assert!(history.contains("original lines 1-256 keep their numbers"));
    assert!(history.contains("sed -n '1,200p'"));
    assert!(!history.contains(tail_fragment));
    assert!(!history.contains(&secret1));

    let events = event_lines(&events);
    let spilled: Vec<_> = events
        .iter()
        .filter(|event| event["event"] == "bash_output_spilled")
        .collect();
    assert_eq!(spilled.len(), 1);
    assert_eq!(spilled[0]["bytes"].as_u64(), Some(8_392_704));
}

#[test]
fn bash_tail_side_shrink_places_seam_in_saved_tail_without_wrong_numbers() {
    let dir = tempfile::tempdir().unwrap();
    let ws = spill_workspace(dir.path());
    let secret = long_secret_1472();
    let mut payload = fixed_line_payload(65_536);
    payload.extend_from_slice(&vec![b'm'; 4_096]);
    let mut tail = Vec::with_capacity(4 * 1024 * 1024);
    for index in 0..256 {
        let line = format!("T{index:06} {secret}\n");
        assert_eq!(line.len(), 16_384);
        tail.extend_from_slice(line.as_bytes());
    }
    payload.extend_from_slice(&tail);
    assert_eq!(payload.len(), 8_392_704);
    fs::write(ws.join("payload.bin"), &payload).unwrap();
    let events = dir.path().join("events.jsonl");
    let store = SpillStore::with_root(
        &dir.path().join("spill"),
        "sess-1472-tail-shrink",
        false,
        SystemTime::now(),
        Some(events.clone()),
    );

    let outcome = {
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_TAIL", &secret)
            .unwrap();
        install_scope(catalog, Some(&ws), None);
        let _reset = ScopeReset;
        run_bash_with_spill("cat payload.bin", &ws, &store)
    };
    assert_eq!(outcome.kind, BashOutcomeKind::Success);

    let paths = spill_file_paths(&store);
    assert_eq!(paths.len(), 1);
    let quoted = quote_spill_path(&paths[0].to_string_lossy());
    let expected_marker = format!(
        "[commandagent: bash output truncated: the middle was omitted; capture dropped 4096 bytes]; truncated output (first 2 MiB and last 2 MiB of 8392704 bytes) saved to {quoted}; original lines 1-32768 keep their numbers, the gap is marked in the file; use grep -n PATTERN {quoted}"
    );
    assert_eq!(marker_line(&outcome.stdout), expected_marker);

    let saved = fs::read(&paths[0]).unwrap();
    assert!(saved.starts_with(&payload[..FILE_HEAD_BYTES]));
    let saved_text = String::from_utf8_lossy(&saved);
    assert!(
        saved_text.contains(
            "[commandagent: 4096 bytes dropped here; only the first 4194304 and last 4194304 bytes of the output are kept]"
        ),
        "tail-side shrink keeps the seam inside the saved file"
    );
    let file_marker = saved_text
        .lines()
        .find(|line| line.starts_with("[commandagent: spill file truncated"))
        .expect("file marker");
    assert_eq!(
        file_marker,
        "[commandagent: spill file truncated: the middle was omitted; capture dropped 4096 bytes]"
    );
    assert!(!saved_text.contains(&secret));
    assert!(!outcome.stdout.contains(&secret));

    let formatted = format_outcome(&outcome);
    let message = tool_message(
        &store,
        "Bash",
        Some("call-tail-shrink".to_string()),
        formatted,
    );
    let history = message.content;
    assert!(history.contains("truncated stdout saved to "));
    assert!(!history.contains("full stdout saved to "));
    assert!(!history.contains(" are omitted above"));
    assert!(history.contains("original lines 1-32768 keep their numbers"));
    assert!(history.contains("sed -n '1,200p'"));
    assert!(!history.contains(&secret));

    let events = event_lines(&events);
    let spilled: Vec<_> = events
        .iter()
        .filter(|event| event["event"] == "bash_output_spilled")
        .collect();
    assert_eq!(spilled.len(), 1);
    assert_eq!(spilled[0]["bytes"].as_u64(), Some(8_392_704));
}

#[test]
fn bash_seam_crossing_secret_is_absent_from_saved_result_history_and_summary() {
    let dir = tempfile::tempdir().unwrap();
    let ws = spill_workspace(dir.path());
    let secret = "SEAMFOUR_1472_ABCDEFGHIJKLMNOPQRSTUVWXYZ_0123456789_END";
    assert!(secret.len() > 36);
    let payload = seam_crossing_output(secret, 16, 20, b"error ");
    fs::write(ws.join("payload.bin"), &payload).unwrap();
    let events = dir.path().join("events.jsonl");
    let store = SpillStore::with_root(
        &dir.path().join("spill"),
        "sess-1472-four-places",
        false,
        SystemTime::now(),
        Some(events.clone()),
    );

    let outcome = {
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_SEAM", secret)
            .unwrap();
        install_scope(catalog, Some(&ws), None);
        let _reset = ScopeReset;
        run_bash_with_spill("cat payload.bin; exit 1", &ws, &store)
    };
    assert_eq!(outcome.kind, BashOutcomeKind::CommandFailed);
    assert!(outcome.summary.contains("error"));

    let paths = spill_file_paths(&store);
    assert_eq!(paths.len(), 1);
    let saved = fs::read(&paths[0]).unwrap();
    let saved_text = String::from_utf8_lossy(&saved);
    let formatted = format_outcome(&outcome);
    let message = tool_message(
        &store,
        "Bash",
        Some("call-four-places".to_string()),
        formatted,
    );
    let history = message.content;
    let head_fragment = &secret[..20];
    let tail_fragment = &secret[36..];
    for (label, text) in [
        ("tool stdout", outcome.stdout.as_str()),
        ("tool stderr", outcome.stderr.as_str()),
        ("summary", outcome.summary.as_str()),
        ("saved file", saved_text.as_ref()),
        ("history", history.as_str()),
    ] {
        assert!(
            !text.contains(head_fragment),
            "head seam fragment must not appear in {label}"
        );
        assert!(
            !text.contains(tail_fragment),
            "tail seam fragment must not appear in {label}"
        );
        assert!(
            !text.contains(secret),
            "whole secret must not appear in {label}"
        );
    }
    assert!(outcome.stdout.contains(
        "[commandagent: bash output truncated: the middle was omitted; capture dropped 16 bytes]"
    ));
    assert!(outcome.stdout.contains("of 8388624 bytes"));
    let file_marker = saved_text
        .lines()
        .find(|line| line.starts_with("[commandagent: spill file truncated"))
        .expect("file marker");
    assert_eq!(
        file_marker,
        "[commandagent: spill file truncated: the middle was omitted; capture dropped 16 bytes]"
    );
    let events = event_lines(&events);
    let spilled: Vec<_> = events
        .iter()
        .filter(|event| event["event"] == "bash_output_spilled")
        .collect();
    assert_eq!(spilled.len(), 1);
    assert_eq!(spilled[0]["bytes"].as_u64(), Some(8_388_624));
}

#[test]
fn bash_secret_match_does_not_change_marker_guidance_or_event_numbers() {
    let dir = tempfile::tempdir().unwrap();
    let ws = spill_workspace(dir.path());
    let secret = "COMPARE_1472_ABCDEFGHIJKLMNOPQRSTUVWXYZ_0123456789_END";
    assert!(secret.len() > 36);
    let payload = seam_crossing_output(secret, 16, 20, b"");
    fs::write(ws.join("payload.bin"), &payload).unwrap();
    let events_a = dir.path().join("events-a.jsonl");
    let events_b = dir.path().join("events-b.jsonl");
    let store_a = SpillStore::with_root(
        &dir.path().join("spill-a"),
        "sess-1472-cmp-a",
        false,
        SystemTime::now(),
        Some(events_a.clone()),
    );
    let store_b = SpillStore::with_root(
        &dir.path().join("spill-b"),
        "sess-1472-cmp-b",
        false,
        SystemTime::now(),
        Some(events_b.clone()),
    );

    let without_match = run_bash_with_spill("cat payload.bin", &ws, &store_a);
    let with_match = {
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_CMP", secret)
            .unwrap();
        install_scope(catalog, Some(&ws), None);
        let _reset = ScopeReset;
        run_bash_with_spill("cat payload.bin", &ws, &store_b)
    };

    let base = |outcome: &commandagent::tools::bash::BashOutcome| {
        let marker = marker_line(&outcome.stdout);
        let end = marker.find(']').expect("marker end");
        marker[..=end].to_string()
    };
    assert_eq!(base(&without_match), base(&with_match));
    let total_phrase = "(first 2 MiB and last 2 MiB of 8388624 bytes)";
    assert!(marker_line(&without_match.stdout).contains(total_phrase));
    assert!(marker_line(&with_match.stdout).contains(total_phrase));

    let saved_marker = |store: &SpillStore| {
        let paths = spill_file_paths(store);
        let text = fs::read_to_string(&paths[0]).unwrap();
        text.lines()
            .find(|line| line.starts_with("[commandagent: spill file truncated"))
            .expect("file marker")
            .to_string()
    };
    assert_eq!(saved_marker(&store_a), saved_marker(&store_b));
    assert_eq!(
        saved_marker(&store_a),
        "[commandagent: spill file truncated: the middle was omitted; capture dropped 16 bytes]"
    );

    for events_path in [events_a, events_b] {
        let events = event_lines(&events_path);
        let spilled: Vec<_> = events
            .iter()
            .filter(|event| event["event"] == "bash_output_spilled")
            .collect();
        assert_eq!(spilled.len(), 1);
        assert_eq!(spilled[0]["bytes"].as_u64(), Some(8_388_624));
    }
}

#[test]
fn bash_fake_seam_line_makes_head_line_cap_zero_without_wrong_numbers() {
    let dir = tempfile::tempdir().unwrap();
    let ws = spill_workspace(dir.path());
    let total = 9 * 1024 * 1024;
    let dropped = total - 8 * 1024 * 1024;
    let fake = format!(
        "[commandagent: {dropped} bytes dropped here; only the first 4194304 and last 4194304 bytes of the output are kept]"
    );
    let mut payload = Vec::with_capacity(total);
    payload.extend_from_slice(fake.as_bytes());
    payload.push(b'\n');
    payload.resize(total, b'z');
    let tail_fake = total - fake.len() - 1;
    payload[tail_fake] = b'\n';
    payload[tail_fake + 1..].copy_from_slice(fake.as_bytes());
    fs::write(ws.join("payload.bin"), &payload).unwrap();
    let events = dir.path().join("events.jsonl");
    let store = SpillStore::with_root(
        &dir.path().join("spill"),
        "sess-1472-fake-line",
        false,
        SystemTime::now(),
        Some(events.clone()),
    );

    let outcome = run_bash_with_spill("cat payload.bin", &ws, &store);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);

    let paths = spill_file_paths(&store);
    assert_eq!(paths.len(), 1);
    let quoted = quote_spill_path(&paths[0].to_string_lossy());
    let expected_marker = format!(
        "[commandagent: bash output truncated: the middle was omitted; capture dropped 1048576 bytes]; truncated output (first 2 MiB and last 2 MiB of 9437184 bytes) saved to {quoted}; the gap is marked in the file; use grep -n PATTERN {quoted}"
    );
    assert_eq!(bash_marker_line(&outcome.stdout), expected_marker);
    assert!(!outcome.stdout.contains("original lines"));
    assert!(!outcome.stdout.contains("1-0"));

    let saved_text = fs::read_to_string(&paths[0]).unwrap();
    let file_marker = saved_text
        .lines()
        .find(|line| line.starts_with("[commandagent: spill file truncated"))
        .expect("file marker");
    assert_eq!(
        file_marker,
        "[commandagent: spill file truncated: the middle was omitted; capture dropped 1048576 bytes]"
    );

    let formatted = format_outcome(&outcome);
    let message = tool_message(
        &store,
        "Bash",
        Some("call-fake-line".to_string()),
        formatted,
    );
    let history = message.content;
    assert!(!history.contains("original lines"));
    assert!(!history.contains("sed -n"));
    assert!(!history.contains("1-0"));
    assert!(history.contains("grep -n PATTERN"));

    let events = event_lines(&events);
    let spilled: Vec<_> = events
        .iter()
        .filter(|event| event["event"] == "bash_output_spilled")
        .collect();
    assert_eq!(spilled.len(), 1);
    assert_eq!(spilled[0]["bytes"].as_u64(), Some(9_437_184));
}

#[test]
fn bash_no_drop_line_form_matches_fixed_text_with_and_without_spill() {
    let dir = tempfile::tempdir().unwrap();
    let ws = spill_workspace(dir.path());
    let payload = fixed_line_payload(400);
    fs::write(ws.join("payload.bin"), &payload).unwrap();
    let marker = "[commandagent: bash output truncated: omitted lines 126-150 (25 lines, 1600 bytes) of 400; kept first 8000 and last 16000 bytes]";

    let outcome_no_spill = run_bash_without_spill("cat payload.bin", &ws);
    assert_eq!(outcome_no_spill.kind, BashOutcomeKind::Success);
    let mut expected_no_spill = Vec::new();
    expected_no_spill.extend_from_slice(&payload[..8_000]);
    expected_no_spill.extend_from_slice(marker.as_bytes());
    expected_no_spill.push(b'\n');
    expected_no_spill.extend_from_slice(&payload[payload.len() - 16_000..]);
    assert!(
        outcome_no_spill.stdout.as_bytes() == expected_no_spill.as_slice(),
        "line-form output without spill must keep the fixed text"
    );

    let events = dir.path().join("events.jsonl");
    let store = SpillStore::with_root(
        &dir.path().join("spill"),
        "sess-1472-line-form",
        false,
        SystemTime::now(),
        Some(events.clone()),
    );
    let outcome = run_bash_with_spill("cat payload.bin", &ws, &store);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    let paths = spill_file_paths(&store);
    assert_eq!(paths.len(), 1);
    let quoted = quote_spill_path(&paths[0].to_string_lossy());
    let expected_marker_line = format!(
        "{marker}; full output saved to {quoted}; read the omitted lines with sed -n '126,150p' {quoted} or grep -n PATTERN {quoted} (at most 200 lines per call)"
    );
    let mut expected = Vec::new();
    expected.extend_from_slice(&payload[..8_000]);
    expected.extend_from_slice(expected_marker_line.as_bytes());
    expected.push(b'\n');
    expected.extend_from_slice(&payload[payload.len() - 16_000..]);
    assert!(
        outcome.stdout.as_bytes() == expected.as_slice(),
        "line-form output with spill must keep the fixed text"
    );
    assert_eq!(fs::read(&paths[0]).unwrap(), payload);
    let events = event_lines(&events);
    let spilled: Vec<_> = events
        .iter()
        .filter(|event| event["event"] == "bash_output_spilled")
        .collect();
    assert_eq!(spilled.len(), 1);
    assert_eq!(spilled[0]["bytes"].as_u64(), Some(25_600));
    assert_eq!(spilled[0]["lines"].as_u64(), Some(400));
    assert_eq!(spilled[0]["file_truncated"], false);
}

#[test]
fn bash_no_drop_byte_form_matches_fixed_text_with_and_without_spill() {
    let dir = tempfile::tempdir().unwrap();
    let ws = spill_workspace(dir.path());
    let payload = vec![b'x'; 30_000];
    fs::write(ws.join("payload.bin"), &payload).unwrap();
    let marker = "[commandagent: bash output truncated: omitted bytes 8001-14000 (6000 bytes) on line 1 of 1; kept first 8000 and last 16000 bytes]";

    let outcome_no_spill = run_bash_without_spill("cat payload.bin", &ws);
    assert_eq!(outcome_no_spill.kind, BashOutcomeKind::Success);
    let mut expected_no_spill = b"x".repeat(8_000);
    expected_no_spill.push(b'\n');
    expected_no_spill.extend_from_slice(marker.as_bytes());
    expected_no_spill.push(b'\n');
    expected_no_spill.extend_from_slice(&b"x".repeat(16_000));
    assert!(
        outcome_no_spill.stdout.as_bytes() == expected_no_spill.as_slice(),
        "byte-form output without spill must keep the fixed text"
    );

    let events = dir.path().join("events.jsonl");
    let store = SpillStore::with_root(
        &dir.path().join("spill"),
        "sess-1472-byte-form",
        false,
        SystemTime::now(),
        Some(events.clone()),
    );
    let outcome = run_bash_with_spill("cat payload.bin", &ws, &store);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    let paths = spill_file_paths(&store);
    assert_eq!(paths.len(), 1);
    let quoted = quote_spill_path(&paths[0].to_string_lossy());
    let expected_marker_line = format!(
        "{marker}; full output saved to {quoted}; read the omitted bytes with tail -c +8001 {quoted} | head -c 6000 or grep -n -o PATTERN {quoted}"
    );
    let mut expected = b"x".repeat(8_000);
    expected.push(b'\n');
    expected.extend_from_slice(expected_marker_line.as_bytes());
    expected.push(b'\n');
    expected.extend_from_slice(&b"x".repeat(16_000));
    assert!(
        outcome.stdout.as_bytes() == expected.as_slice(),
        "byte-form output with spill must keep the fixed text"
    );
    assert_eq!(fs::read(&paths[0]).unwrap(), payload);
    let events = event_lines(&events);
    let spilled: Vec<_> = events
        .iter()
        .filter(|event| event["event"] == "bash_output_spilled")
        .collect();
    assert_eq!(spilled.len(), 1);
    assert_eq!(spilled[0]["bytes"].as_u64(), Some(30_000));
    assert_eq!(spilled[0]["file_truncated"], false);
}

#[test]
fn bash_small_output_with_and_without_spill_is_byte_identical() {
    let dir = tempfile::tempdir().unwrap();
    let ws = spill_workspace(dir.path());
    let payload = fixed_line_payload(375);
    assert_eq!(payload.len(), 24_000);
    fs::write(ws.join("payload.bin"), &payload).unwrap();

    let outcome_no_spill = run_bash_without_spill("cat payload.bin", &ws);
    assert_eq!(outcome_no_spill.kind, BashOutcomeKind::Success);
    assert!(
        outcome_no_spill.stdout.as_bytes() == payload.as_slice(),
        "at-limit output without spill must stay identical"
    );

    let events = dir.path().join("events.jsonl");
    let store = SpillStore::with_root(
        &dir.path().join("spill"),
        "sess-1472-small",
        false,
        SystemTime::now(),
        Some(events.clone()),
    );
    let outcome = run_bash_with_spill("cat payload.bin", &ws, &store);
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    assert!(
        outcome.stdout.as_bytes() == payload.as_slice(),
        "at-limit output with spill must stay identical"
    );
    assert!(spill_file_paths(&store).is_empty());
    assert!(
        !events.exists() || event_lines(&events).is_empty(),
        "small output must not emit spill events"
    );
}

#[test]
fn bash_255_lines_before_fragment_keeps_n_255_and_clears_separator() {
    let dir = tempfile::tempdir().unwrap();
    let ws = spill_workspace(dir.path());
    let secret1 = long_secret_1472();
    let secret2 = "SECRET_PART_REST_1472".to_string();
    let mut payload = Vec::with_capacity(8_392_704);
    for index in 0..254 {
        let line = format!("L{index:06} {secret1}\n");
        assert_eq!(line.len(), 16_384);
        payload.extend_from_slice(line.as_bytes());
    }
    let padding = 32_757 - ("L00254 ".len() + secret1.len() + 1);
    let last_line = format!("L00254 {}{}\n", secret1, "p".repeat(padding));
    assert_eq!(last_line.len(), 32_757);
    payload.extend_from_slice(last_line.as_bytes());
    payload.extend_from_slice(b"SECRET_PART");
    assert_eq!(payload.len(), 4 * 1024 * 1024);
    payload.extend_from_slice(&vec![b'm'; 4_096]);
    payload.extend_from_slice(&fixed_line_payload(65_536));
    assert_eq!(payload.len(), 8_392_704);
    fs::write(ws.join("payload.bin"), &payload).unwrap();
    let events = dir.path().join("events.jsonl");
    let store = SpillStore::with_root(
        &dir.path().join("spill"),
        "sess-1472-n255",
        false,
        SystemTime::now(),
        Some(events.clone()),
    );

    let outcome = {
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_LONG", &secret1)
            .unwrap();
        catalog
            .register_credential("SYNTHETIC_PART", &secret2)
            .unwrap();
        install_scope(catalog, Some(&ws), None);
        let _reset = ScopeReset;
        run_bash_with_spill("cat payload.bin", &ws, &store)
    };
    assert_eq!(outcome.kind, BashOutcomeKind::Success);

    let paths = spill_file_paths(&store);
    assert_eq!(paths.len(), 1);
    let quoted = quote_spill_path(&paths[0].to_string_lossy());
    let expected_marker = format!(
        "[commandagent: bash output truncated: the middle was omitted; capture dropped 4096 bytes]; truncated output (first 2 MiB and last 2 MiB of 8392704 bytes) saved to {quoted}; original lines 1-255 keep their numbers, the gap is marked in the file; use grep -n PATTERN {quoted}"
    );
    assert_eq!(bash_marker_line(&outcome.stdout), expected_marker);
    assert!(!outcome.stdout.contains("original lines 1-256"));
    assert!(!outcome.stdout.contains("SECRET_PART"));

    let saved = fs::read(&paths[0]).unwrap();
    let saved_text = String::from_utf8_lossy(&saved);
    let file_marker = saved_text
        .lines()
        .find(|line| line.starts_with("[commandagent: spill file truncated"))
        .expect("file marker");
    assert_eq!(
        file_marker,
        "[commandagent: spill file truncated: the middle was omitted; capture dropped 4096 bytes]"
    );
    assert!(!saved_text.contains("SECRET_PART"));
    assert!(!saved_text.contains(&secret1));
    assert_eq!(
        saved_text.lines().next(),
        Some(format!("L000000 {REDACTED}").as_str())
    );
    assert!(
        saved_text
            .lines()
            .nth(254)
            .is_some_and(|line| line.starts_with(&format!("L00254 {REDACTED}")))
    );

    let formatted = format_outcome(&outcome);
    let message = tool_message(&store, "Bash", Some("call-n255".to_string()), formatted);
    let history = message.content;
    assert!(history.contains("truncated stdout saved to "));
    assert!(!history.contains("full stdout saved to "));
    assert!(!history.contains(" are omitted above"));
    assert!(history.contains("original lines 1-255 keep their numbers"));
    assert!(!history.contains("original lines 1-256"));
    assert!(!history.contains("SECRET_PART"));
    assert!(!history.contains(&secret1));

    let events = event_lines(&events);
    let spilled: Vec<_> = events
        .iter()
        .filter(|event| event["event"] == "bash_output_spilled")
        .collect();
    assert_eq!(spilled.len(), 1);
    assert_eq!(spilled[0]["bytes"].as_u64(), Some(8_392_704));
}

#[test]
fn bash_stderr_seam_secret_is_absent_from_saved_result_history_and_summary() {
    let dir = tempfile::tempdir().unwrap();
    let ws = spill_workspace(dir.path());
    let secret = "STDERR_SEAM_1472_ABCDEFGHIJKLMNOPQRSTUVWXYZ_0123456789_END";
    assert!(secret.len() > 36);
    let payload = seam_crossing_output(secret, 16, 20, b"error ");
    fs::write(ws.join("payload.bin"), &payload).unwrap();
    let events = dir.path().join("events.jsonl");
    let store = SpillStore::with_root(
        &dir.path().join("spill"),
        "sess-1472-stderr-seam",
        false,
        SystemTime::now(),
        Some(events.clone()),
    );

    let outcome = {
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_STDERR_SEAM", secret)
            .unwrap();
        install_scope(catalog, Some(&ws), None);
        let _reset = ScopeReset;
        run_bash_with_spill("cat payload.bin >&2; exit 1", &ws, &store)
    };
    assert_eq!(outcome.kind, BashOutcomeKind::CommandFailed);
    assert!(outcome.summary.contains("error"));

    let paths = spill_file_paths(&store);
    assert_eq!(paths.len(), 1);
    assert!(paths[0].ends_with("001-stderr.log"));
    let saved_text = fs::read_to_string(&paths[0]).unwrap();
    let formatted = format_outcome(&outcome);
    let message = tool_message(
        &store,
        "Bash",
        Some("call-stderr-seam".to_string()),
        formatted,
    );
    let history = message.content;
    let head_fragment = &secret[..20];
    let tail_fragment = &secret[36..];
    for (label, text) in [
        ("stderr", outcome.stderr.as_str()),
        ("stdout", outcome.stdout.as_str()),
        ("summary", outcome.summary.as_str()),
        ("saved file", saved_text.as_str()),
        ("history", history.as_str()),
    ] {
        assert!(
            !text.contains(head_fragment),
            "stderr head seam fragment must not appear in {label}"
        );
        assert!(
            !text.contains(tail_fragment),
            "stderr tail seam fragment must not appear in {label}"
        );
        assert!(
            !text.contains(secret),
            "whole secret must not appear in {label}"
        );
    }
    assert!(outcome.stderr.contains(
        "[commandagent: bash output truncated: the middle was omitted; capture dropped 16 bytes]"
    ));
    assert!(outcome.stderr.contains("of 8388624 bytes"));
    let file_marker = saved_text
        .lines()
        .find(|line| line.starts_with("[commandagent: spill file truncated"))
        .expect("file marker");
    assert_eq!(
        file_marker,
        "[commandagent: spill file truncated: the middle was omitted; capture dropped 16 bytes]"
    );
    let events = event_lines(&events);
    let spilled: Vec<_> = events
        .iter()
        .filter(|event| event["event"] == "bash_output_spilled")
        .collect();
    assert_eq!(spilled.len(), 1);
    assert_eq!(spilled[0]["stream"], "stderr");
    assert_eq!(spilled[0]["bytes"].as_u64(), Some(8_388_624));
}

#[test]
fn bash_small_output_scrubs_multiline_values_before_line_processing() {
    let dir = tempfile::tempdir().unwrap();
    let ws = spill_workspace(dir.path());
    let outside_value = "MULTI_OUT_ONE_1472 /outside/dir\nMULTI_OUT_TWO_1472 plain";
    let private_value = "MULTI_PRIV_ONE_1472 .commandagent/private\nMULTI_PRIV_TWO_1472 plain";
    let payload = format!("start\n{outside_value}\n{private_value}\nend\n");
    fs::write(ws.join("payload.bin"), &payload).unwrap();
    let outcome = {
        let mut catalog = SecretCatalog::new();
        catalog
            .register_credential("SYNTHETIC_MULTI_OUT", outside_value)
            .unwrap();
        catalog
            .register_credential("SYNTHETIC_MULTI_PRIV", private_value)
            .unwrap();
        install_scope(catalog, Some(&ws), None);
        let _reset = ScopeReset;
        run_bash_without_spill("cat payload.bin", &ws)
    };
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    for line in outside_value.split('\n').chain(private_value.split('\n')) {
        assert!(
            !outcome.stdout.contains(line),
            "multiline value line must not appear in output"
        );
    }
    assert!(!outcome.stdout.contains("/outside/dir"));
    assert!(!outcome.stdout.contains("outside workspace"));
    assert!(!outcome.stdout.contains(".commandagent"));
    assert!(outcome.stdout.contains("<redacted>"));
    assert!(outcome.stdout.contains("start"));
    assert!(outcome.stdout.contains("end"));
}
