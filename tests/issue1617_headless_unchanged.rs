//! Issue #1617: headless `--prompt` behaviour and exit codes stay unchanged for
//! a very short prompt such as `y`. Only the interactive REPL keeps the shape
//! refusal; headless prompts still reach the provider.

use std::path::Path;
use std::process::{Command, Output};

fn run_prompt(prompt: &str, host: &str, workspace: &Path, home: &Path, xdg_state: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_commandagent"))
        .args(["--ollama-host", host, "--prompt", prompt])
        .current_dir(workspace)
        .env_clear()
        .env("HOME", home)
        .env("XDG_STATE_HOME", xdg_state)
        .output()
        .unwrap()
}

#[test]
fn headless_short_prompt_keeps_exit_code_and_reaches_the_provider() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let host = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);

    let root = tempfile::tempdir().unwrap();
    let run = |name: &str, prompt: &str| {
        let workspace = root.path().join(format!("workspace-{name}"));
        let home = root.path().join(format!("home-{name}"));
        let state = root.path().join(format!("state-{name}"));
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        run_prompt(prompt, &host, &workspace, &home, &state)
    };

    let short = run("short", "y");
    let normal = run("normal", "hi");
    let short_stderr = String::from_utf8_lossy(&short.stderr).to_string();
    let normal_stderr = String::from_utf8_lossy(&normal.stderr).to_string();

    assert_eq!(short.status.code(), Some(1), "{short_stderr}");
    assert_eq!(normal.status.code(), Some(1), "{normal_stderr}");
    assert_eq!(short.status.code(), normal.status.code());
    assert!(
        short_stderr.contains("Ollama request failed"),
        "{short_stderr}"
    );
    assert!(
        normal_stderr.contains("Ollama request failed"),
        "{normal_stderr}"
    );
    // The REPL-only shape refusal must not appear in headless output.
    assert!(!short_stderr.contains("not a request"), "{short_stderr}");
    assert!(
        !short_stderr.contains("too short to be a request"),
        "{short_stderr}"
    );
    assert!(!normal_stderr.contains("not a request"), "{normal_stderr}");
}
