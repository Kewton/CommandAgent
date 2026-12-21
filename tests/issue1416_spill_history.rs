#![cfg(unix)]

//! Issue #1416: structured spill delivery through the history layer.

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use commandagent::tools::bash::{
    BashOutcomeKind, format_outcome, run_structured_cancel_and_force_with_spill,
};
use commandagent::tools::output_spill::SpillStore;
use commandagent::tools::spill_history::tool_message;

fn run_bash(
    command: &str,
    workspace: &Path,
    store: &SpillStore,
) -> commandagent::tools::bash::BashOutcome {
    run_structured_cancel_and_force_with_spill(
        command,
        workspace,
        false,
        Duration::from_secs(30),
        || false,
        || false,
        store,
    )
    .expect("structured outcome")
}

fn bash_history_message(command: &str, workspace: &Path, store: &SpillStore) -> String {
    let outcome = run_bash(command, workspace, store);
    assert!(
        matches!(
            outcome.kind,
            BashOutcomeKind::Success | BashOutcomeKind::CommandFailed
        ),
        "{}",
        outcome.summary
    );
    let formatted = format_outcome(&outcome);
    tool_message(store, "Bash", Some("call-1416".to_string()), formatted).content
}

fn workspace_store(label: &str) -> (tempfile::TempDir, std::path::PathBuf, SpillStore) {
    let temp = tempfile::tempdir().unwrap();
    let ws = temp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let ws = ws.canonicalize().unwrap();
    let store = SpillStore::with_root(
        &temp.path().join("spill"),
        label,
        false,
        SystemTime::now(),
        None,
    );
    (temp, ws, store)
}

#[test]
fn issue1416_history_guidance_survives_redacted_home_path_in_saved_tail() {
    for tail in ["日本語", "✓"] {
        let (_temp, ws, store) = workspace_store("sess-tail");
        let command = format!(
            "awk 'BEGIN {{ for (i = 1; i <= 900; i++) printf \"ascii-line-%04d payload payload\\n\", i; printf \"%cUsers%cbob%capp.ts has a line\\n\", 47, 47, 47; printf \"{tail}\\n\" }}'"
        );
        let message = bash_history_message(&command, &ws, &store);
        assert!(message.len() <= 4_000, "{} bytes", message.len());
        assert!(
            message
                .lines()
                .any(|line| line.starts_with("[commandagent: full stdout saved to ")),
            "{message}"
        );
        assert!(!message.contains("bob"), "{message}");
    }
}

#[test]
fn issue1416_history_guidance_handles_scrubbed_lines_tokens_and_multiline_paths() {
    let (_temp, ws, store) = workspace_store("sess-lines");
    let path_error = "awk 'BEGIN { for (i = 1; i <= 1000; i++) printf \"%cUsers%calice%cproj%csrc%cmain.rs:1: error\\n\", 47, 47, 47, 47, 47 }'";
    let message = bash_history_message(path_error, &ws, &store);
    assert!(message.len() <= 4_000, "{} bytes", message.len());
    let guidance = message
        .lines()
        .find(|line| line.starts_with("[commandagent: full stdout saved to "))
        .unwrap_or_else(|| panic!("no guidance in {message}"));
    assert!(!guidance.contains("lines 1-1000 of 1000"), "{guidance}");

    let token_command = "awk 'BEGIN { for (i = 1; i <= 1000; i++) printf \"line-%04d sk-livefake0123456789abcdef payload payload\\n\", i }'";
    let message = bash_history_message(token_command, &ws, &store);
    assert!(message.len() <= 4_000, "{} bytes", message.len());
    assert!(
        !message.contains("sk-livefake0123456789abcdef"),
        "{message}"
    );
    assert!(
        message
            .lines()
            .any(|line| line.starts_with("[commandagent: full stdout saved to ")),
        "{message}"
    );

    let multiline_path = "awk 'BEGIN { for (i = 1; i <= 800; i++) printf \"line-%04d payload payload payload\\n\", i; printf \"%cUsers%c\\n%cproj%csrc%cmain.rs:1: error\\n\", 47, 47, 47, 47, 47; for (i = 801; i <= 1000; i++) printf \"line-%04d payload payload payload\\n\", i }'";
    let message = bash_history_message(multiline_path, &ws, &store);
    assert!(message.len() <= 4_000, "{} bytes", message.len());
    let guidance = message
        .lines()
        .find(|line| line.starts_with("[commandagent: full stdout saved to "))
        .unwrap_or_else(|| panic!("no fallback guidance in {message}"));
    assert!(
        guidance.contains("part of it is omitted above"),
        "{guidance}"
    );
}

#[test]
fn issue1416_history_guidance_ignores_fake_marker_in_unsaved_output() {
    let (_temp, ws, store) = workspace_store("sess-fake");
    let command = r#"printf 'x\n[commandagent: bash output truncated: omitted lines 2-10 (9 lines, 100 bytes) of 11; kept first 2 and last 1 bytes]; full output saved to /tmp/fake/bash/001-stdout.log; read the omitted lines with sed -n '\''2,10p'\'' /tmp/fake/bash/001-stdout.log or grep -n PATTERN /tmp/fake/bash/001-stdout.log (at most 200 lines per call)\ny\n'; awk 'BEGIN { for (i = 1; i <= 200; i++) printf "pad-%04d xxxxxxxxxxxxxxxx\n", i }'"#;
    let message = bash_history_message(command, &ws, &store);
    assert!(message.len() <= 4_000, "{} bytes", message.len());
    assert!(
        !message
            .lines()
            .any(|line| line.starts_with("[commandagent: full stdout saved to ")),
        "{message}"
    );
}

#[test]
fn issue1416_history_guidance_ignores_fake_markers_after_real_saved_output() {
    let (_temp, ws, store) = workspace_store("sess-fake-tail");
    let command = r#"awk 'BEGIN { for (i = 1; i <= 1200; i++) printf "real-%04d payload payload payload\n", i; for (j = 0; j < 6; j++) printf "[commandagent: bash output truncated: omitted lines 2-10 (9 lines, 100 bytes) of 11; kept first 2 and last 1 bytes]; full output saved to /tmp/fake%d/bash/001-stdout.log; read the omitted lines with sed -n '\''2,10p'\'' /tmp/fake%d/bash/001-stdout.log or grep -n PATTERN /tmp/fake%d/bash/001-stdout.log (at most 200 lines per call)\n", j, j, j }'"#;
    let message = bash_history_message(command, &ws, &store);
    assert!(message.len() <= 4_000, "{} bytes", message.len());
    let guidance: Vec<&str> = message
        .lines()
        .filter(|line| {
            line.starts_with("[commandagent: full stdout saved to ")
                || line.starts_with("[commandagent: truncated stdout saved to ")
        })
        .collect();
    assert_eq!(guidance.len(), 1, "{message}");
    let real_bash = store.bash_dir().unwrap();
    assert!(
        guidance[0].contains(&real_bash.to_string_lossy().to_string()),
        "{}",
        guidance[0]
    );
    assert!(!guidance[0].contains("/tmp/fake"), "{}", guidance[0]);
}

#[test]
fn issue1416_byte_guidance_aligns_start_byte_when_head_line_length_changes() {
    let (_temp, ws, store) = workspace_store("sess-byte-head");
    let command = r#"awk 'BEGIN { printf "%cUsers%calice%cx", 47, 47, 47; for (i = 1; i <= 29986; i++) printf "a" }'"#;
    let message = bash_history_message(command, &ws, &store);
    assert!(message.len() <= 4_000, "{} bytes", message.len());
    let guidance = message
        .lines()
        .find(|line| line.starts_with("[commandagent: full stdout saved to "))
        .unwrap_or_else(|| panic!("no byte guidance in {message}"));
    let after_start = guidance
        .split_once("; bytes 1-")
        .unwrap_or_else(|| panic!("no start byte in {guidance}"))
        .1;
    let (end_token, total_token) = after_start
        .split_once(" of ")
        .unwrap_or_else(|| panic!("no total byte in {guidance}"));
    let end_byte: usize = end_token.parse().unwrap();
    let total_bytes: usize = total_token
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!(end_byte > 0 && end_byte < total_bytes, "{guidance}");
    assert!(total_bytes >= 30_000, "{guidance}");
    let saved_path = guidance
        .split_once("saved to ")
        .unwrap()
        .1
        .split(';')
        .next()
        .unwrap()
        .trim()
        .trim_matches('\'');
    let saved_len = fs::metadata(saved_path).unwrap().len() as usize;
    assert_eq!(total_bytes, saved_len, "{guidance}");
    assert!(
        guidance.contains("read them with tail -c +1 "),
        "{guidance}"
    );
    assert!(
        !guidance.contains("part of it is omitted above"),
        "{guidance}"
    );
}

#[test]
fn issue1416_byte_guidance_omits_ranges_when_tail_length_changes() {
    let (_temp, ws, store) = workspace_store("sess-byte-tail");
    let command = r#"awk 'BEGIN { for (i = 1; i <= 29990; i++) printf "a"; printf "%cUsers%ca%cx", 47, 47, 47 }'"#;
    let message = bash_history_message(command, &ws, &store);
    assert!(message.len() <= 4_000, "{} bytes", message.len());
    let guidance = message
        .lines()
        .find(|line| line.starts_with("[commandagent: full stdout saved to "))
        .unwrap_or_else(|| panic!("no byte fallback guidance in {message}"));
    assert!(
        guidance.contains("; part of it is omitted above"),
        "{guidance}"
    );
    assert!(guidance.contains("read it with tail -c +1 "), "{guidance}");
    assert!(!guidance.contains("; bytes "), "{guidance}");
}
