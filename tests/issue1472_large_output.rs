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
use commandagent::sensitive_data::{SecretCatalog, install_scope, reset_scopes_for_tests};
use commandagent::tools::bash::{
    BashOutcomeKind, format_outcome, run_structured_cancel_and_force_with_spill,
};
use commandagent::tools::output_spill::{FILE_HEAD_BYTES, FILE_LIMIT_BYTES, SpillStore};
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
        "echo $$ > {pid}; cat {file}; touch {marker}; sleep 30",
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
        "cat {file}; touch {ready}; sleep 30",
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
    let store = SpillStore::with_root(
        &dir.path().join("spill"),
        "sess-1472-9m",
        false,
        SystemTime::now(),
        None,
    );

    let outcome = run_bash_with_spill("cat payload.bin", &ws, &store);

    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    assert!(
        outcome
            .stdout
            .contains("[commandagent: bash output truncated: omitted "),
        "{}",
        outcome.stdout
    );
    assert!(
        !outcome.stdout.contains("omitted lines "),
        "{}",
        outcome.stdout
    );
    assert!(
        outcome
            .stdout
            .contains("truncated output (first 2 MiB and last 2 MiB of 9437184 bytes) saved to "),
        "{}",
        outcome.stdout
    );
    assert!(
        !outcome.stdout.contains("full output saved to"),
        "{}",
        outcome.stdout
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
    assert!(!file_marker.contains("original lines"), "{file_marker}");
    assert!(!file_marker.contains("full"), "{file_marker}");

    let formatted = format_outcome(&outcome);
    let message = tool_message(&store, "Bash", Some("call-9mib".to_string()), formatted);
    let history = message.content;
    assert!(history.len() <= 4_000, "{history}");
    assert!(history.contains("truncated stdout saved to "), "{history}");
    assert!(!history.contains("full stdout saved to "), "{history}");
    assert!(!history.contains(" are omitted above"), "{history}");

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
