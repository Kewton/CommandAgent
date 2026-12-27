#![cfg(unix)]

//! Issue #1621: a `.`/`source` word is the shell dot command only in command
//! position. As an ordinary argument it must not trigger the Issue #1374
//! expansion-plus-slash refusal. The command-position tracker is fail closed:
//! when position cannot be decided, `.` stays the shell command and refused.

use std::path::{Path, PathBuf};

use commandagent::tools::bash::path_confinement_rejection;

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("create tempdir");
    let root = dir.path().join("ws");
    for directory in [
        ".repro",
        "a",
        "a/b",
        "dir with space",
        "日本語",
        "q\"uote",
        "frontend",
        "src",
        "sub",
    ] {
        std::fs::create_dir_all(root.join(directory)).unwrap();
    }
    for file in [".repro/index.rst", "a/file", "a/x", "src/f", "sub/f"] {
        std::fs::write(root.join(file), "x").unwrap();
    }
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("x"), "x").unwrap();
    std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
    let root = root.canonicalize().unwrap();
    Fixture { _dir: dir, root }
}

fn allowed(root: &Path, command: &str) {
    assert!(
        path_confinement_rejection(command, root).is_none(),
        "expected allow: {command:?}; got {:?}",
        path_confinement_rejection(command, root)
    );
}

fn rejected(root: &Path, command: &str) {
    assert!(
        path_confinement_rejection(command, root).is_some(),
        "expected reject: {command:?}"
    );
}

#[test]
fn issue_table_and_dot_arguments_run() {
    let fixture = fixture();
    let root = &fixture.root;
    let ws = root.display();
    let commands = [
        "mkdir -p .repro && echo x > .repro/index.rst".to_string(),
        format!("cd {ws}/.repro && python -m sphinx -b html . _build"),
        "cd .repro && python -m sphinx -b html . _build".to_string(),
        "python -m sphinx -b html .repro .repro/_build".to_string(),
        format!("cd {ws}/.repro && python -m pytest --version"),
        format!("cd {ws}/.repro && python -m json.tool index.rst"),
        // Ordinary argument `.`/`source` with a non-exempt slash present.
        format!("cat {ws}/a . _build"),
        format!("cat {ws}/a/x . -- file"),
        format!("grep source {ws}/a/file"),
        "grep src/f source file".to_string(),
        format!("mytool {ws}/a . _build"),
        "cat src/f . _build".to_string(),
        "cat src/f source _build".to_string(),
        // Reads, writes, nested cd, spaces/Japanese/quotes and separators after cd.
        format!("cd {ws}/a && echo x > out.txt"),
        format!("cd {ws}/a && cat file . _build"),
        format!("cd {ws}/a; cat file . _build"),
        format!("cd {ws}/a\ncat file . _build"),
        format!("cd {ws}/a && cd b && cat . _build"),
        format!("cd \"{ws}/dir with space\" && cat . _build"),
        format!("cd '{ws}/日本語' && cat . _build"),
        format!("cd '{ws}/q\"uote' && cat . _build"),
        format!("cd {ws}/a && echo x > . _build"),
        "screen -dm . ./x".to_string(),
        "entr . ./x".to_string(),
    ];
    for command in commands {
        allowed(root, &command);
    }
}

#[test]
fn shell_dot_command_stays_refused_in_command_position() {
    let fixture = fixture();
    let root = &fixture.root;
    let ws = root.display();
    let mut commands: Vec<String> = [
        ". ./x",
        "source ./x",
        r"\. ./x",
        r#""." ./x"#,
        "'source' ./x",
        "so''urce ./x",
        "sou\"rce\" ./x",
        "FOO=1 . ./x",
        // Refused without this rule too (not evidence for command-position parsing).
        "A+=1 . ./x",
        "A=(1 2) . ./x",
        "command . ./x",
        "command -p . ./x",
        "command -- . ./x",
        "builtin -- . ./x",
        "true; . ./x",
        "if . ./x; then :; fi",
        "if true; then . ./x; fi",
        "for i in a; do . ./x; done",
        "function f { . ./x; }; f",
        "f() { . ./x; }; f",
        "{ . ./x; }",
        "(. ./x)",
        "case x in x) . ./x;; esac",
        "while . ./x; do :; done",
        "until . ./x; do break; done",
        "do . ./x",
        "else . ./x",
        "elif . ./x; then :; fi",
        "! . ./x",
        "time . ./x",
        "time -p . ./x",
        "coproc . ./x",
        "2>f . ./x",
        "{fd}>f . ./x",
        ">|f . ./x",
        ">&2 . ./x",
        ">>f . ./x",
        "<>f . ./x",
        "&>f . ./x",
        "&>>f . ./x",
        "2>&1 . ./x",
        "FOO=1 \\\n. ./x",
        "\\\n. ./x",
        "if { :; } then . ./x; fi",
        "while { :; } do . ./x; break; done",
        "if case x in x) :;; esac then . ./x; fi",
        "if for i in a; do :; done then . ./x; fi",
        "<<- EOF . ./x",
        "true&>f . ./x",
        "true &>>f . ./x",
        "coproc N { . ./x; }",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    commands.push(format!("cat {ws}/a/x && . ./x"));
    commands.push(format!("cat {ws}/a/x && source ./x"));
    for command in commands {
        rejected(root, &command);
    }
}

#[test]
fn shell_running_wrappers_stay_refused() {
    let fixture = fixture();
    let root = &fixture.root;
    let ws = root.display();
    let commands = [
        // Refused without this rule too (not evidence for command-position parsing).
        "sh -c \". ./x\"".to_string(),
        "bash -c \"source ./x\"".to_string(),
        format!("sh -c '. ./x' {ws}/a/x"),
        format!("xargs . {ws}/a/x"),
        "find . -exec . {} ./x \\;".to_string(),
        "find . -execdir . {} ./x \\;".to_string(),
        "ssh host . ./x".to_string(),
        "su -c . ./x".to_string(),
        "watch . ./x".to_string(),
        "parallel . ./x".to_string(),
        "doas . ./x".to_string(),
        "script -c . ./x".to_string(),
        "tmux new-window . ./x".to_string(),
        "flock lock . ./x".to_string(),
        "busybox sh . ./x".to_string(),
        "chroot . . ./x".to_string(),
        "env xargs . ./x".to_string(),
        "env . ./x".to_string(),
        "exec . ./x".to_string(),
        "nohup . ./x".to_string(),
        "sudo . ./x".to_string(),
        "nice . ./x".to_string(),
        "stdbuf -oL watch . ./x".to_string(),
        "setsid ssh h . ./x".to_string(),
        "/usr/bin/watch . ./x".to_string(),
        "command env . ./x".to_string(),
    ];
    for command in commands {
        rejected(root, &command);
    }
}

/// These rows are refused without this rule too; they are not evidence for
/// command-position parsing.
fn shell_running_commands_from_source() -> Vec<&'static str> {
    const SOURCE: &str = include_str!("../src/tools/bash/expansion_abs_path.rs");
    let start = SOURCE
        .find("const SHELL_RUNNING_COMMANDS")
        .expect("SHELL_RUNNING_COMMANDS constant");
    let rest = &SOURCE[start..];
    let open = rest.find("= &[").expect("array initializer");
    let body = &rest[open + 4..];
    let close = body.find("];").expect("array terminator");
    body[..close].split('"').skip(1).step_by(2).collect()
}

#[test]
fn every_shell_running_command_refuses_dot_command() {
    let fixture = fixture();
    let root = &fixture.root;
    let ws = root.display();
    let names = shell_running_commands_from_source();
    assert!(names.len() >= 20, "constant parse failed: {names:?}");
    for name in [
        "rsh",
        "remsh",
        "rexec",
        "slogin",
        "autossh",
        "dbclient",
        "pdsh",
        "clush",
        "pssh",
        "parallel-ssh",
        "dsh",
        "sem",
        "watchexec",
        "xvfb-run",
        "fakeroot",
        "lima",
        "conda",
        "nodemon",
        "adb",
        "limactl",
        "heroku",
        "wsl",
    ] {
        assert!(
            names.contains(&name),
            "SHELL_RUNNING_COMMANDS must contain {name}: {names:?}"
        );
    }
    assert!(
        !names.contains(&"rlogin"),
        "rlogin takes no command and must stay out of SHELL_RUNNING_COMMANDS"
    );
    assert!(
        !names.contains(&"git"),
        "git is not in SHELL_RUNNING_COMMANDS"
    );
    for name in &names {
        rejected(root, &format!("cd {ws} && {name} . ./x"));
    }
    for name in ["ssh", "rsh", "remsh", "rexec"] {
        rejected(root, &format!("cd {ws} && {name} h . ./x"));
    }
    for command in [
        "conda run . ./x",
        "nodemon --exec . ./x",
        "adb shell . ./x",
        "limactl shell x . ./x",
        "heroku run . ./x",
        "wsl . ./x",
    ] {
        rejected(root, command);
    }
}

#[test]
fn ordinary_uses_of_new_tools_keep_passing() {
    // These rows have no `.` followed by an argument (or no `.` at all) and no
    // expansion plus slash, so the base f17a6a5e logic allows them too.
    let fixture = fixture();
    let root = &fixture.root;
    for command in [
        "conda install numpy -y",
        "conda env create -f environment.yml",
        "nodemon src/app.js",
        "adb devices",
        "adb install app.apk",
        "wsl --list",
        "heroku logs --tail",
        "limactl list",
        "conda develop .",
        "nodemon .",
    ] {
        allowed(root, command);
    }
}

#[test]
fn refused_even_without_the_new_rule() {
    let fixture = fixture();
    let root = &fixture.root;
    let commands = [
        "$(. ./x)",
        "` . ./x`",
        "cat <(. ./x)",
        // Restored Issue #1374 refusal: a two-character redirect operator whose
        // second character is followed by `(` is a process substitution.
        "cat a/x 2>>(tee a/b)",
        "cat a/x <<(cat a/b)",
        "cat a/x <>(cat a/b)",
        "eval \". ./x\"",
        "trap \". ./x\" EXIT",
        "shopt -s expand_aliases; alias x=.; x ./x",
    ];
    for command in commands {
        rejected(root, command);
    }
}

#[test]
fn unchanged_forms_still_pass() {
    let fixture = fixture();
    let root = &fixture.root;
    let ws = root.display();
    let commands = [
        "cat src/f .".to_string(),
        "cat src/f source".to_string(),
        "cat src/f . | cat".to_string(),
        format!("cat {ws}/a ."),
        "find . -name x".to_string(),
        "grep -rn foo .".to_string(),
        "ls -la .".to_string(),
        "cd frontend && npm test".to_string(),
        "cd src && cat f".to_string(),
        format!("python -m sphinx {ws}/a ."),
        "ssh h ls .".to_string(),
        "watch ls . a".to_string(),
        "timeout 60 python -m sphinx . _build".to_string(),
        "su -c \". ./x\"".to_string(),
        "watch \". ./x\"".to_string(),
        "script -c \". ./x\" f".to_string(),
        ". /tmp/venv/bin/activate".to_string(),
        "source /tmp/x".to_string(),
    ];
    for command in commands {
        allowed(root, &command);
    }
}

#[test]
fn existing_refuse_rows_stay_refused() {
    let fixture = fixture();
    let root = &fixture.root;
    let ws = root.display();
    let sibling = root.with_file_name("ws2");
    std::fs::create_dir_all(&sibling).unwrap();
    let commands = [
        "cd /outside && cat .".to_string(),
        "cd .. && cat .".to_string(),
        format!("cd {ws}/link && cat ."),
        "cd $DIR && cat .".to_string(),
        "cd \"$DIR\" && cat .".to_string(),
        "cd $(pwd)/a && cat .".to_string(),
        "cd - && cat .".to_string(),
        "cd && cat .".to_string(),
        format!("cd {} && cat .", sibling.display()),
        "CDPATH=a cd link && cat .".to_string(),
        format!("cd {ws}/a* && cat ."),
        format!("cd {ws}/a && cat link/x"),
    ];
    for command in commands {
        rejected(root, &command);
    }
}
