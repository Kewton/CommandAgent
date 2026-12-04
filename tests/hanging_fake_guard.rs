//! Guard: a busy-loop test fake must take its bound from the shared helper
//! (Issue #1232), and the helper's bound must end an orphaned fake.
//!
//! A fake that hangs on purpose gets a kernel-enforced CPU bound from
//! `tests/support/hanging_fake.rs`, so it cannot outlive a killed test run.
//! That only holds while no test writes a busy loop of its own. The scan test
//! here covers the test code in `tests/` and `src/` and fails, naming the file
//! and line, when one does; its two-point companion shows the same scan going
//! red on a raw loop and staying green through the helper. The orphan test
//! proves the bound really ends a fake whose parent was killed with `SIGKILL`.
//!
//! The scan rule is written narrowly so that it cannot be satisfied by
//! accident and does not fire on loop text used for another purpose:
//!
//! - A busy loop is `while :; do :; done`, `while true; do :; done`, or an
//!   `until <condition>; do :; done` whose body only spins. These are the
//!   unbounded CPU loops the Issue names. A loop whose body does real work or
//!   blocks (`sleep`, `read`, a command) is not one.
//! - The loop text belongs in the helper, so a line that builds the loop
//!   through `hanging_fake::` is the only accepted spelling anywhere else.
//!
//! Only the helper itself, and this guard, are exempt.
//!
//! This file reads its own source by repository-relative path, which is the
//! #1204 (`docs/dev/perf-notes.md`) criterion for a top-level `tests/*.rs`
//! test that stays standalone instead of joining a `tests/<group>/` binary:
//! a rename would make the scan read nothing, and a guard that reads nothing
//! passes. Keep it at the top level.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[path = "support/hanging_fake.rs"]
mod hanging_fake;

/// The one file allowed to spell a busy loop: the shared helper.
const HELPER: &str = "tests/support/hanging_fake.rs";

/// This guard spells the loops it looks for, so it is left out too.
const THIS_FILE: &str = "tests/hanging_fake_guard.rs";

#[test]
fn test_code_spells_no_busy_loop_of_its_own() {
    let found = offenders(repository_entries());
    assert!(
        found.is_empty(),
        "a test writes a busy loop of its own instead of using {HELPER}:\n{}\n\
         Build the fake through `hanging_fake::spin`, `flood`, `flood_err`, `wait_until`, \
         `heartbeat`, or `same_group_child` so the bound and the loop text stay in one place.",
        found.join("\n")
    );
}

/// Criterion 4, measured both ways: a raw loop is reported, and the same loop
/// built through the helper is not.
#[test]
fn the_guard_fails_on_a_raw_loop_and_passes_on_a_helper_loop() {
    let raw = vec![(
        "tests/sample.rs".to_string(),
        "fn t() {\n    let fake = \"while :; do :; done\";\n}\n".to_string(),
    )];
    let flagged = offenders(raw);
    assert_eq!(flagged.len(), 1, "{flagged:?}");
    assert!(flagged[0].starts_with("tests/sample.rs:2:"), "{flagged:?}");

    let through_helper = vec![(
        "tests/sample.rs".to_string(),
        "fn t() {\n    let fake = hanging_fake::spin();\n}\n".to_string(),
    )];
    assert!(
        offenders(through_helper).is_empty(),
        "a helper-built loop must pass"
    );

    // A loop that blocks or does work is not a busy loop.
    for allowed in [
        "let script = \"while :; do sleep 1; done\";",
        "let script = \"while IFS= read -r line; do :; done\";",
        "let script = \"while :; do cd n; done; ls\";",
    ] {
        let entries = vec![("tests/sample.rs".to_string(), format!("{allowed}\n"))];
        assert!(offenders(entries).is_empty(), "{allowed}");
    }
}

/// Criterion 3: a hanging fake started by a short-lived parent ends by itself
/// within the bound after that parent is killed with `SIGKILL`.
#[cfg(unix)]
#[test]
fn an_orphaned_hanging_fake_ends_by_itself_within_the_bound() {
    use std::process::{Command, Stdio};

    // A short bound keeps this test quick; the test's own patience below is far
    // larger, so the fake ends by its own clock and not by the wait.
    const FAKE_SECONDS: u64 = 2;
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("fake.pid");
    let script = format!(
        "{} & printf '%s\\n' $! > '{}'; wait",
        hanging_fake::spin_for(FAKE_SECONDS),
        pid_file.display()
    );
    let mut parent = Command::new("/bin/sh")
        .arg("-c")
        .arg(&script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    // The parent has published the fake's pid and is waiting on it.
    let deadline = Instant::now() + Duration::from_secs(10);
    let fake = loop {
        if let Ok(text) = std::fs::read_to_string(&pid_file)
            && let Ok(pid) = text.trim().parse::<u32>()
        {
            break pid;
        }
        assert!(
            Instant::now() < deadline,
            "the parent never published the fake's pid"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(alive(fake), "the fake must be running before the kill");

    // `Child::kill` sends `SIGKILL` on Unix: the parent dies without reaping
    // the fake, which is re-parented to init.
    parent.kill().unwrap();
    let _ = parent.wait();

    // The orphaned fake must end at its own CPU bound. Load can only delay the
    // CPU seconds, so the wall-clock deadline is generous.
    let deadline = Instant::now() + Duration::from_secs(120);
    while alive(fake) {
        assert!(
            Instant::now() < deadline,
            "the orphaned fake {fake} outlived its {FAKE_SECONDS}s bound"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Criterion 1 for the one fake the CPU bound cannot cap: the heartbeat sleeps
/// between writes, so `ulimit -t` would need tens of minutes to end it. Its
/// own write count must end it in real time instead.
#[cfg(unix)]
#[test]
fn a_sleeping_heartbeat_ends_in_real_time_not_on_the_cpu_clock() {
    use std::process::{Command, Stdio};

    // Twenty writes 0.05 s apart are about one second of wall clock. At this
    // loop's near-zero CPU rate the 60 CPU-second bound would need ~50 minutes,
    // so ending inside the deadline below can only come from the write count.
    const WRITES: u32 = 20;
    const INTERVAL: &str = "0.05";
    const CPU_SECONDS: u64 = 60;

    let dir = tempfile::tempdir().unwrap();
    let beat = dir.path().join("beat");
    let beat_text = beat.display().to_string();
    let pid_file = dir.path().join("fake.pid");
    let script = format!(
        "{}printf '%s\\n' $! > '{}'; wait",
        hanging_fake::heartbeat_for(&beat_text, WRITES, INTERVAL, CPU_SECONDS),
        pid_file.display()
    );
    let mut parent = Command::new("/bin/sh")
        .arg("-c")
        .arg(&script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    let fake = loop {
        if let Ok(text) = std::fs::read_to_string(&pid_file)
            && let Ok(pid) = text.trim().parse::<u32>()
        {
            break pid;
        }
        assert!(
            Instant::now() < deadline,
            "the parent never published the heartbeat's pid"
        );
        std::thread::sleep(Duration::from_millis(10));
    };

    // The parent dies without reaping the heartbeat, so the count alone must end
    // it. The deadline is far below the ~50 minutes the CPU bound would take.
    parent.kill().unwrap();
    let _ = parent.wait();
    let deadline = Instant::now() + Duration::from_secs(20);
    while alive(fake) {
        assert!(
            Instant::now() < deadline,
            "the orphaned heartbeat {fake} outlived its {WRITES}-write bound; \
             the CPU clock alone cannot end a sleeping loop in real time"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    assert_eq!(
        std::fs::metadata(&beat).map(|m| m.len()).unwrap_or(0),
        u64::from(WRITES),
        "the heartbeat must stop at exactly its write count, not before or after"
    );
}

/// Whether `pid` is still listed, read from `ps` so this test needs no signal
/// call of its own. An orphan is re-parented to init, which reaps it, so a
/// dead fake stops being listed.
#[cfg(unix)]
fn alive(pid: u32) -> bool {
    let output = std::process::Command::new("ps")
        .args(["-o", "pid=", "-p", &pid.to_string()])
        .output();
    output.is_ok_and(|output| !String::from_utf8_lossy(&output.stdout).trim().is_empty())
}

/// Every offending `path:line: text`, sorted.
fn offenders(entries: Vec<(String, String)>) -> Vec<String> {
    let mut found = Vec::new();
    for (relative, text) in entries {
        if relative == HELPER || relative == THIS_FILE {
            continue;
        }
        let test_from = test_code_start(&text, &relative);
        for (index, line) in text.lines().enumerate() {
            if index < test_from {
                continue;
            }
            if is_busy_loop(line) {
                found.push(format!("{relative}:{}: {}", index + 1, line.trim()));
            }
        }
    }
    found.sort();
    found
}

/// The first line that is test code. All of `tests/` is; in `src/`, test code
/// starts at the first `#[cfg(test)]`, or at line 0 of a file the test tree
/// declares (`tests.rs`, `_tests.rs`, or a file under `tests/`).
fn test_code_start(text: &str, relative: &str) -> usize {
    if relative.starts_with("tests/") {
        return 0;
    }
    let is_test_file = relative.ends_with("/tests.rs")
        || relative.ends_with("_tests.rs")
        || relative.contains("/tests/");
    if is_test_file {
        return 0;
    }
    text.lines()
        .position(|line| {
            let trimmed = line.trim();
            trimmed == "#[cfg(test)]" || trimmed.starts_with("#[cfg(all(test")
        })
        .unwrap_or(usize::MAX)
}

/// Whether this line spells an unbounded busy loop, and does not build it
/// through the helper.
fn is_busy_loop(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.contains("hanging_fake::") {
        return false;
    }
    let Some((keyword, rest)) = ["while ", "until "]
        .into_iter()
        .find_map(|keyword| trimmed.split_once(keyword).map(|(_, rest)| (keyword, rest)))
    else {
        return false;
    };
    let Some((header, tail)) = rest.split_once("; do") else {
        return false;
    };
    let Some((body, _)) = tail.split_once("; done") else {
        return false;
    };
    if body.trim().trim_end_matches(';').trim() != ":" {
        return false;
    }
    match keyword.trim() {
        "while" => matches!(header.trim(), ":" | "true"),
        // `until <condition>; do :; done` spins until a condition that a killed
        // test run may never satisfy.
        _ => true,
    }
}

/// The test code in `tests/` and `src/`, by repository-relative path.
fn repository_entries() -> Vec<(String, String)> {
    let mut entries = Vec::new();
    for path in rust_sources() {
        let relative = path.to_string_lossy().replace('\\', "/");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()));
        entries.push((relative, text));
    }
    entries
}

/// Every `.rs` file under `tests/` and `src/`.
fn rust_sources() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for root in ["tests", "src"] {
        collect(Path::new(root), &mut out);
    }
    out.sort();
    out
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}
