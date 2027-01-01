#![cfg(unix)]

//! Issue #1674: the Bash command check has bounds on how deep and how long a
//! command it reads. Every test here only judges a command; no command is run.
//!
//! The checks run on a thread with a small stack, as they do in the desktop
//! application.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use commandagent::tools::bash::{blocked_reason, path_confinement_rejection};
use commandagent::tools::workspace_scope;

const SMALL_STACK: usize = 2 * 1024 * 1024;

/// The bounds of `shell_lexical::limits` and of the word reader.
const MAX_BODY_DEPTH: usize = 128;
const MAX_BODY_BYTES: usize = 128 * 1024;
const MAX_COMMAND_BYTES: usize = 256 * 1024;
const MAX_WORD_BRACES: usize = 256;

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("create tempdir");
    let root = dir.path().join("ws");
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    Fixture { _dir: dir, root }
}

fn on_a_small_stack<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(work)
        .expect("start thread")
        .join()
        .expect("the check ends")
}

/// Why the Bash tool would refuse the command before it runs, if it would.
fn refusal(command: &str, root: &Path) -> Option<String> {
    let command = command.to_string();
    let root = root.to_path_buf();
    on_a_small_stack(move || {
        blocked_reason(&command, false).or_else(|| {
            path_confinement_rejection(&command, &root).map(|rejection| rejection.reason)
        })
    })
}

/// The container's answer, which is made before the tool's own checks.
fn container_answer(command: &str, root: &Path) -> String {
    let command = command.to_string();
    let root = root.to_path_buf();
    on_a_small_stack(move || {
        let _guard = workspace_scope::install_for_test(
            true,
            &root,
            Path::new("/root"),
            Path::new("/root/.local/state/commandagent"),
            None,
            Path::new("/tmp/commandagent-scope-canary"),
        );
        workspace_scope::bash_answer_for_test(&command, &root, &[], true)
    })
}

/// `depth` heredocs, each closed, each inside the one before.
fn nested_bodies(depth: usize) -> String {
    let mut command = String::new();
    for level in 0..depth {
        command.push_str(&format!("t <<E{level}\n"));
    }
    command.push_str("ls\n");
    for level in (0..depth).rev() {
        command.push_str(&format!("E{level}\n"));
    }
    command
}

/// A `python3` heredoc of `lines` lines, each with brackets and paths.
fn program(lines: usize) -> String {
    let mut command = String::from("python3 - <<'EOF'\n");
    for line in 0..lines {
        command.push_str(&format!(
            "v{line}=[1, 'data/f{line}.csv', d['k']]  # a.b/c {line}\n"
        ));
    }
    command.push_str("EOF");
    command
}

#[test]
fn a_command_within_the_bounds_keeps_its_answer() {
    let fixture = fixture();
    let data_body = "some text of a file\n".repeat(MAX_COMMAND_BYTES / 10);
    let commands = [
        nested_bodies(3),
        nested_bodies(MAX_BODY_DEPTH),
        program(2000),
        format!("echo {}", "word ".repeat(MAX_COMMAND_BYTES / 6)),
        // A data body is not command text, so its length is not bounded.
        format!("cat > notes.txt <<'EOF'\n{data_body}EOF"),
        format!("ls {}", "{a}".repeat(4)),
    ];
    for command in commands {
        let found = refusal(&command, &fixture.root);
        assert_eq!(found, None, "{} bytes", command.len());
    }
}

#[test]
fn a_command_over_the_bounds_is_refused_with_a_reason() {
    let fixture = fixture();
    let commands = [
        nested_bodies(MAX_BODY_DEPTH + 1),
        nested_bodies(5_000),
        format!("echo {}", "word ".repeat(MAX_COMMAND_BYTES / 5)),
        format!("ls && {}ls", "ls && ".repeat(MAX_COMMAND_BYTES)),
        program(MAX_BODY_BYTES / 40),
        format!("echo {}", "{a,b}".repeat(MAX_WORD_BRACES + 1)),
        format!("echo {}", "{a,b}".repeat(20_000)),
    ];
    for command in commands {
        let found = refusal(&command, &fixture.root);
        assert!(found.is_some(), "{} bytes", command.len());
        assert!(!found.unwrap().is_empty());
    }
}

/// The time of one full judgement: both of the tool's checks and the
/// container's answer.
fn time_of(command: &str, root: &Path) -> Duration {
    let start = Instant::now();
    let found = refusal(command, root);
    let answer = container_answer(command, root);
    let taken = start.elapsed();
    assert_eq!(found, None, "{answer}");
    taken
}

/// Twice the text takes about twice the time. The limits leave room for a
/// loaded machine; a reading that grew with the square of the length is far
/// over them.
#[test]
fn the_check_of_a_long_command_grows_with_its_length() {
    let fixture = fixture();
    // A builtin name inside a path makes every path of the command be judged
    // again (Issue #1675), the joined option values with them.
    let options: fn(usize) -> String = |count| {
        let mut command = String::from("g++ ");
        for index in 0..count {
            command.push_str(&format!("-Lbuild/read/lib{index} "));
        }
        command.push_str("a.cpp");
        command
    };
    for (name, make, size) in [
        ("program body", program as fn(usize) -> String, 1000),
        ("joined options", options, 1000),
    ] {
        let half = time_of(&make(size), &fixture.root);
        let whole = time_of(&make(size * 2), &fixture.root);
        println!("MEASURED {name}: {size} {half:?}, {} {whole:?}", size * 2);
        assert!(whole < Duration::from_secs(15), "{name}: {whole:?}");
        let floor = Duration::from_millis(200);
        assert!(
            whole < half.max(floor) * 4,
            "{name}: {half:?} then {whole:?}"
        );
    }
}
