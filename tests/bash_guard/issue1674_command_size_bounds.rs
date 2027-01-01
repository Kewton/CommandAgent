#![cfg(unix)]

//! Issue #1674: the Bash command check has bounds on how deep and how long a
//! command it reads. Every test here only judges a command; no command is run.
//!
//! The checks run on a thread with a small stack, as they do in the desktop
//! application.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use commandagent::tools::bash::{blocked_reason, path_confinement_rejection};
use commandagent::tools::sensitive_path::argument_reference_rejection;
use commandagent::tools::workspace_scope;

const SMALL_STACK: usize = 2 * 1024 * 1024;

/// The bounds of `shell_lexical::limits` and of the word reader.
const MAX_BODY_DEPTH: usize = 128;
const MAX_BODY_BYTES: usize = 128 * 1024;
const MAX_COMMAND_BYTES: usize = 384 * 1024;
const MAX_WORD_BRACES: usize = 256;
/// The folder changes the container follows to relax, and to check a delete.
const MAX_JUDGED_FOLDER_CHANGES: usize = 32;
const MAX_FOLDER_CHANGES: usize = 128;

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

/// What the refusal of a command over the scan's bounds says.
const OVER_BOUNDS: &str = "too long or nests too deeply";

/// Text with `lines` lines that each hold the `<<` operator, such as stream
/// output or a shift, which no line of the text closes.
fn with_operators(head: &str, line: fn(usize) -> String, lines: usize) -> String {
    let mut command = format!("{head} <<'EOF'\n");
    for index in 0..lines {
        command.push_str(&line(index));
        command.push('\n');
    }
    command.push_str("EOF");
    command
}

fn stream_line(index: usize) -> String {
    match index % 3 {
        0 => format!("    std::cout << \"value {index}\" << x << std::endl;"),
        1 => format!("    y = y << {index};"),
        _ => format!("    out << 'c' << v{index};"),
    }
}

fn shift_line(index: usize) -> String {
    match index % 3 {
        0 => format!("x{index} = y << {index}"),
        1 => format!("v = (a << b) | {index}"),
        _ => format!("print(\"<< item {index}\")"),
    }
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

/// The command with one more line in the middle of its heredoc body.
fn with_line(command: &str, line: &str) -> String {
    let mut lines: Vec<&str> = command.lines().collect();
    lines.insert(lines.len() / 2, line);
    lines.join("\n")
}

#[test]
fn many_lines_with_the_heredoc_operator_keep_their_answer() {
    let fixture = fixture();
    for lines in [5, 50, 100, 500, 2000] {
        for (command, string) in [
            (
                with_operators("tee main.cpp", stream_line, lines),
                "    const char* s = \"cd build\";",
            ),
            (
                with_operators("python3 -", shift_line, lines),
                "s = \"cd build\"",
            ),
        ] {
            // A folder change that only a comment or a string names is none.
            for command in [
                command.clone(),
                with_line(&command, "# cd build"),
                with_line(&command, string),
            ] {
                let found = refusal(&command, &fixture.root);
                assert_eq!(found, None, "{lines} lines, {} bytes", command.len());
            }
        }
    }
}

/// A folder change the write guard does count is still counted once for every
/// line with the operator before it, as when each rest was read on its own.
#[test]
fn a_counted_folder_change_is_still_repeated() {
    let fixture = fixture();
    let command = with_operators("tee main.cpp", stream_line, 500);
    let found = refusal(&with_line(&command, "cd build"), &fixture.root);
    let found = found.expect("refused");
    assert!(found.contains("working directory change"), "{found}");
}

/// Past the bounds on folder changes the container relaxes nothing, and does
/// not clear a delete.
#[test]
fn a_command_with_very_many_folder_changes_is_not_relaxed() {
    let fixture = fixture();
    let changes = |count: usize, last: &str| format!("{}{last}", "cd d && ".repeat(count));
    let within = container_answer(&changes(4, "ls"), &fixture.root);
    assert_eq!(within, "relaxed");
    for count in [MAX_JUDGED_FOLDER_CHANGES + 1, 5_000] {
        let answer = container_answer(&changes(count, "ls"), &fixture.root);
        assert_eq!(answer, "not relaxed", "{count}");
    }
    let kept = container_answer(&changes(MAX_FOLDER_CHANGES, "rm -f x"), &fixture.root);
    assert_eq!(kept, "not relaxed");
    let start = Instant::now();
    for count in [MAX_FOLDER_CHANGES + 1, 5_000] {
        let answer = container_answer(&changes(count, "rm -f x"), &fixture.root);
        assert!(answer.starts_with("refused: "), "{answer}");
    }
    let taken = start.elapsed();
    assert!(taken < Duration::from_secs(15), "{taken:?}");
}

#[test]
fn a_command_over_the_bounds_is_refused_with_a_reason() {
    let fixture = fixture();
    let over_the_scan = [
        nested_bodies(MAX_BODY_DEPTH + 1),
        nested_bodies(5_000),
        format!("echo {}", "word ".repeat(MAX_COMMAND_BYTES / 5)),
        format!("ls && {}ls", "ls && ".repeat(MAX_COMMAND_BYTES)),
        program(MAX_BODY_BYTES / 40),
        "<<a\n".repeat(100_000),
    ];
    for command in over_the_scan {
        let found = refusal(&command, &fixture.root).expect("refused");
        assert!(found.contains(OVER_BOUNDS), "{found}");
        assert_ne!(container_answer(&command, &fixture.root), "relaxed");
        // The refusal a session shows says the same.
        let arguments = serde_json::json!({ "command": command });
        let shown = argument_reference_rejection("Bash", &arguments, &fixture.root);
        let shown = shown.expect("refused").to_string();
        assert!(shown.contains(OVER_BOUNDS), "{shown}");
    }
    for count in [MAX_WORD_BRACES + 1, 20_000] {
        let command = format!("echo {}", "{a,b}".repeat(count));
        assert!(refusal(&command, &fixture.root).is_some(), "{count}");
    }
}

/// A word of very many parts, each inside the one before, is answered by the
/// container's judgement without reading it on one part at a time.
#[test]
fn a_word_of_very_many_parts_is_not_relaxed() {
    let fixture = fixture();
    for part in ["=", "@/", "a=b:c@"] {
        let command = format!("ls {}", part.repeat(2_000));
        let answer = container_answer(&command, &fixture.root);
        assert_ne!(answer, "relaxed", "{part}");
    }
    let command = format!("ls {}/root/.ssh/id_rsa", "x=".repeat(2_000));
    let answer = container_answer(&command, &fixture.root);
    assert!(answer.starts_with("refused: "), "{answer}");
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

/// The least of three times of `quarter` and of `whole`, taken in turn. Load
/// that comes or goes on the machine reaches one measurement and not the other,
/// so one of each is not compared. `whole` is measured first and last: a single
/// rise or fall of the load leaves it a measurement as quiet as any of
/// `quarter`.
fn least_times(quarter: &str, whole: &str, root: &Path) -> (Duration, Duration) {
    let mut least = [Duration::MAX; 2];
    for is_whole in [true, false, true, false, false, true] {
        let command = if is_whole { whole } else { quarter };
        let slot = &mut least[usize::from(is_whole)];
        *slot = (*slot).min(time_of(command, root));
    }
    (least[0], least[1])
}

/// Four times the text takes about four times the time, and sixteen times for a
/// reading that grows with the square of the length. The limit of eight lies
/// between them and leaves room for a loaded machine.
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
    let unclosed: fn(usize) -> String = |lines| with_operators("python3 -", shift_line, lines);
    for (name, make, size) in [
        ("program body", program as fn(usize) -> String, 2000),
        ("joined options", options, 2000),
        ("unclosed operators", unclosed, 2000),
    ] {
        let (quarter, whole) = least_times(&make(size / 4), &make(size), &fixture.root);
        println!(
            "MEASURED {name}: {} {quarter:?}, {size} {whole:?}",
            size / 4
        );
        assert!(whole < Duration::from_secs(15), "{name}: {whole:?}");
        let floor = Duration::from_millis(200);
        assert!(
            whole < quarter.max(floor) * 8,
            "{name}: {quarter:?} then {whole:?}"
        );
    }
}
