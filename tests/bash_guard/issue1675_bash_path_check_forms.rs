#![cfg(unix)]

//! Issue #1675: three ordinary forms the Bash path check refused. Every test
//! here only judges a command; no command is run.

use std::path::{Path, PathBuf};

use commandagent::tools::bash::{blocked_reason, path_confinement_rejection};
use commandagent::tools::workspace_scope;

const RECORD: &str = "/root/.local/state/commandagent";

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

/// A workspace with two links that lead out of it.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("create tempdir");
    let root = dir.path().join("ws");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("a.txt"), "x").unwrap();
    std::fs::write(dir.path().join("other"), "x").unwrap();
    std::os::unix::fs::symlink(dir.path().join("other"), root.join("link")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("other"), root.join("sub/link")).unwrap();
    let root = root.canonicalize().unwrap();
    Fixture { _dir: dir, root }
}

#[derive(Debug, Clone, Copy)]
enum Scope {
    Workspace,
    Container,
}

const SCOPES: [Scope; 2] = [Scope::Workspace, Scope::Container];

/// Whether the command is refused, as the Bash tool would decide it.
fn refused(command: &str, root: &Path, scope: Scope) -> bool {
    let _guard = matches!(scope, Scope::Container).then(|| {
        workspace_scope::install_for_test(
            true,
            root,
            Path::new("/root"),
            Path::new(RECORD),
            None,
            Path::new("/tmp/commandagent-scope-canary"),
        )
    });
    if matches!(scope, Scope::Container) {
        let answer = workspace_scope::bash_answer_for_test(command, root, &[], true);
        if answer.starts_with("refused: ") {
            return true;
        }
        if blocked_reason(command, false).is_some() {
            return true;
        }
        if answer == "relaxed" {
            return false;
        }
    }
    blocked_reason(command, false).is_some() || path_confinement_rejection(command, root).is_some()
}

#[track_caller]
fn check<S: AsRef<str>>(commands: &[S], expected_refused: bool) {
    let fixture = fixture();
    let mut wrong = Vec::new();
    for command in commands {
        for scope in SCOPES {
            if refused(command.as_ref(), &fixture.root, scope) != expected_refused {
                wrong.push(format!("{scope:?}: {:?}", command.as_ref()));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "expected refused={expected_refused}:\n{}",
        wrong.join("\n")
    );
}

#[test]
fn a_builtin_name_that_is_a_part_of_a_path_is_no_use_of_the_builtin() {
    check(
        &[
            "ls local/bin",
            "cat data/local/x.txt",
            "ls data/local",
            "local/bin/x",
            "ls 'local/bin'",
            "ls local/eval/x",
            "g++ -Lbuild/local/lib a.cpp",
            "g++ -L/usr/local/lib a.cpp",
            "g++ -L/usr/lib a.cpp",
            "g++ -L /usr/local/lib a.cpp",
            "g++ -I/usr/local/include -L/usr/local/lib a.cpp",
        ],
        false,
    );
}

#[test]
fn a_real_use_of_the_builtin_stays_refused() {
    check(
        &[
            "local p=1; cat sub/x",
            "local sub/x",
            "x=data/local/a; local p; cat sub/x",
            "x=data/local/a; cat sub/x",
            "eval local/x",
            "local p=/x; ls local/bin",
        ],
        true,
    );
}

#[test]
fn a_protected_place_named_by_a_joined_path_with_a_builtin_name_stays_refused() {
    check(
        &[
            format!("g++ -L{RECORD}/local/x a.cpp"),
            format!("g++ -L{RECORD} -L/usr/local/lib a.cpp"),
            "g++ -L/usr/local/lib -L/proc/1/environ a.cpp".to_string(),
            "g++ -L/proc/1/local a.cpp".to_string(),
            "g++ -L/root/.ssh/local/id_rsa a.cpp".to_string(),
            "g++ -Llink/local/lib a.cpp; cat link/local".to_string(),
            "for i in 1; do cat /proc/1/environ; ls local/bin; done".to_string(),
        ],
        true,
    );
}
