//! Issue #1633: a known option written after the goal is refused before a run starts.

use std::process::{Command, Output};

fn run(root: &std::path::Path, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_commandagent"))
        .current_dir(root)
        .env_clear()
        .env("HOME", root)
        .args(arguments)
        .output()
        .unwrap()
}

#[test]
fn refusal_exits_2_and_leaves_nothing_behind() {
    for arguments in [
        &[
            "--summary-json",
            "--plan-run",
            "add a CLI",
            "--planner-model",
            "x",
        ][..],
        &["--ultra-plan-run", "add", "--offline", "a CLI"],
        &["--plan-steps", "add a CLI", "--sandbox=required"],
        &["--ultra-plan", "add a CLI", "--summary-json"],
        &["--doctor", "foo", "--offline", "--json"],
        &["add a CLI", "-h"],
    ] {
        let root = tempfile::tempdir().unwrap();
        let output = run(root.path(), arguments);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert_eq!(output.status.code(), Some(2), "{arguments:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{arguments:?}");
        assert!(
            stderr.contains("commandagent [OPTIONS] -- <GOAL>..."),
            "{arguments:?}: {stderr}"
        );
        assert_eq!(
            std::fs::read_dir(root.path()).unwrap().count(),
            0,
            "{arguments:?}"
        );
    }
}
