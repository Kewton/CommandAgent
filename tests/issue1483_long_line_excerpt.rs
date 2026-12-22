use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use commandagent::minimal_loop::kev_client::{KevConfig, KevGate};
use commandagent::sensitive_data::{SecretCatalog, install_scope, reset_scopes_for_tests};
use commandagent::tools::bash::{
    BashOutcome, BashOutcomeKind, format_outcome, run_structured_cancel_and_force_with_spill,
};
use commandagent::tools::output_spill::SpillStore;
use commandagent::tools::spill_history::tool_message;
use commandagent::util::{HeadTailExcerpt, head_tail_excerpt, head_tail_excerpt_parts};
use serde_json::json;

const HEADING: &str = "bash output truncated";

struct ScopeReset;

impl Drop for ScopeReset {
    fn drop(&mut self) {
        reset_scopes_for_tests();
    }
}

fn workspace_in(temp: &tempfile::TempDir) -> std::path::PathBuf {
    let ws = temp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    ws.canonicalize().unwrap()
}

fn marker_text(parts: &HeadTailExcerpt) -> &str {
    let range = parts.marker.clone().expect("marker range");
    &parts.text[range]
}

fn unquote_path(token: &str) -> PathBuf {
    if token.len() >= 2 && token.starts_with('\'') && token.ends_with('\'') {
        PathBuf::from(token[1..token.len() - 1].replace("'\\''", "'"))
    } else {
        PathBuf::from(token)
    }
}

fn saved_path_and_sed_range(guidance: &str) -> (PathBuf, usize, usize) {
    let after = guidance
        .split_once("saved to ")
        .expect("saved-to guidance")
        .1;
    let token = after.split_once(';').expect("path terminator").0.trim();
    let sed = guidance.split_once("sed -n '").expect("sed guidance").1;
    let range = sed.split_once("p'").expect("sed range end").0;
    let (first, last) = range.split_once(',').expect("sed range separator");
    (
        unquote_path(token),
        first.parse().expect("sed first"),
        last.parse().expect("sed last"),
    )
}

#[test]
fn issue1483_keeps_part_of_a_long_line_between_short_lines() {
    let value = format!("start\n{}\nend", "x".repeat(60_000));
    let parts = head_tail_excerpt_parts(&value, 24_000, 8_000, HEADING);
    assert!(!parts.byte_basis);
    assert_eq!(parts.head_len, 8_000);
    assert_eq!(parts.tail_len, 16_000);
    assert_eq!(parts.omitted_lines, Some((2, 2)));
    assert_eq!(parts.omitted_bytes, 36_010);
    assert_eq!(
        marker_text(&parts),
        "[commandagent: bash output truncated: omitted lines 2-2 (1 lines, 36010 bytes) of 3; line 2: kept first 7994 and last 15996 bytes, omitted 36010 bytes; kept first 8000 and last 16000 bytes]"
    );
    let text = head_tail_excerpt(&value, 24_000, 8_000, HEADING);
    assert_eq!(text, parts.text);
    assert!(text.starts_with("start\n"));
    assert!(text.contains(&"x".repeat(7_994)));
    assert!(text.contains(&"x".repeat(15_996)));
    assert!(text.ends_with("end"));
    assert_eq!(parts.head_len + parts.tail_len, 24_000);
}

#[test]
fn issue1483_keeps_part_of_a_long_line_at_the_tail_boundary() {
    let value = format!(
        "{}{}\nend",
        format!("{}\n", "s".repeat(100)).repeat(100),
        "y".repeat(40_000)
    );
    let parts = head_tail_excerpt_parts(&value, 24_000, 8_000, HEADING);
    assert!(!parts.byte_basis);
    assert_eq!(parts.head_len, 7_979);
    assert_eq!(parts.tail_len, 16_000);
    assert_eq!(parts.omitted_lines, Some((80, 101)));
    assert_eq!(parts.omitted_bytes, 26_125);
    assert_eq!(
        marker_text(&parts),
        "[commandagent: bash output truncated: omitted lines 80-101 (22 lines, 26125 bytes) of 102; line 101: kept first 0 and last 15996 bytes, omitted 24004 bytes; kept first 7979 and last 16000 bytes]"
    );
    assert!(parts.text.contains(&"y".repeat(15_000)));
    assert!(parts.text.ends_with("end"));
}

#[test]
fn issue1483_partial_lines_report_line_numbers_and_byte_counts() {
    let value = format!(
        "start\n{}\nmid\n{}\nend",
        "a".repeat(20_000),
        "b".repeat(20_000)
    );
    let parts = head_tail_excerpt_parts(&value, 24_000, 8_000, HEADING);
    assert_eq!(parts.head_len, 8_000);
    assert_eq!(parts.tail_len, 16_000);
    assert_eq!(parts.omitted_lines, Some((2, 4)));
    assert_eq!(parts.omitted_bytes, 16_015);
    assert_eq!(
        marker_text(&parts),
        "[commandagent: bash output truncated: omitted lines 2-4 (3 lines, 16015 bytes) of 5; line 2: kept first 7994 and last 0 bytes, omitted 12006 bytes; line 4: kept first 0 and last 15996 bytes, omitted 4004 bytes; kept first 8000 and last 16000 bytes]"
    );
    assert!(parts.text.contains(&"a".repeat(7_000)));
    assert!(parts.text.contains(&"b".repeat(15_000)));
    assert!(parts.text.ends_with("end"));
}

#[test]
fn issue1483_zero_remaining_budget_omits_the_boundary_line_whole() {
    let value = format!(
        "{}\n{}\n{}",
        "a".repeat(7_999),
        "b".repeat(9_000),
        format!("{}\n", "c".repeat(99)).repeat(200)
    );
    let parts = head_tail_excerpt_parts(&value, 24_000, 8_000, HEADING);
    assert_eq!(parts.head_len, 8_000);
    assert_eq!(parts.tail_len, 16_000);
    assert_eq!(parts.omitted_lines, Some((2, 42)));
    assert_eq!(parts.omitted_bytes, 13_001);
    assert_eq!(
        marker_text(&parts),
        "[commandagent: bash output truncated: omitted lines 2-42 (41 lines, 13001 bytes) of 202; kept first 8000 and last 16000 bytes]"
    );
    assert!(!parts.text.contains(&"b".repeat(10)));
}

#[test]
fn issue1483_crlf_cut_does_not_split_a_carriage_return() {
    let head_value = format!("{}\r\n{}", "a".repeat(7_999), "b".repeat(20_000));
    let head_parts = head_tail_excerpt_parts(&head_value, 24_000, 8_000, HEADING);
    assert!(head_parts.byte_basis);
    assert_eq!(head_parts.head_len, 7_999);
    assert_eq!(
        marker_text(&head_parts),
        "[commandagent: bash output truncated: omitted bytes 8000-12001 (4002 bytes) on lines 1-2 of 2; kept first 7999 and last 16000 bytes]"
    );
    let head_text = &head_parts.text[..head_parts.marker.clone().unwrap().start];
    assert_eq!(head_text.len(), 8_000);
    assert!(!head_text.contains('\r'));
    assert_eq!(head_text.strip_suffix('\n').unwrap().len(), 7_999);

    let tail_value = format!("{}\r\n{}", "a".repeat(12_000), "b".repeat(15_999));
    let tail_parts = head_tail_excerpt_parts(&tail_value, 24_000, 8_000, HEADING);
    assert!(tail_parts.byte_basis);
    assert_eq!(tail_parts.head_len, 8_000);
    assert_eq!(tail_parts.tail_len, 15_999);
    assert_eq!(
        marker_text(&tail_parts),
        "[commandagent: bash output truncated: omitted bytes 8001-12002 (4002 bytes) on line 1 of 2; kept first 8000 and last 15999 bytes]"
    );
    let marker = tail_parts.marker.clone().unwrap();
    let tail_text = &tail_parts.text[marker.end + 1..];
    assert!(tail_text.starts_with('b'));
    assert!(!tail_text.starts_with('\n'));
    assert!(!tail_parts.text.contains('\r'));
}

#[test]
fn issue1483_registered_secret_at_the_cut_point_does_not_split_the_marker() {
    reset_scopes_for_tests();
    let _reset = ScopeReset;
    let secret = "ISSUE1483_SECRET_VALUE_0123456789_ABCDEFGHIJ";
    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential("ISSUE1483_API_KEY", secret)
        .expect("register secret");
    let context = install_scope(catalog, None, None);
    assert_eq!(context.marker(), "<redacted>");
    let original = format!(
        "start\n{}{}{}\nend",
        "x".repeat(7_989),
        secret,
        "y".repeat(60_000)
    );
    let scrubbed = context.scrub_text(&original);
    assert!(!scrubbed.contains(secret));
    assert!(scrubbed.contains("<redacted>"));
    let parts = head_tail_excerpt_parts(&scrubbed, 24_000, 8_000, HEADING);
    assert_eq!(parts.head_len, 7_995);
    assert_eq!(
        marker_text(&parts),
        "[commandagent: bash output truncated: omitted lines 2-2 (1 lines, 44014 bytes) of 3; line 2: kept first 7989 and last 15996 bytes, omitted 44014 bytes; kept first 7995 and last 16000 bytes]"
    );
    assert!(!parts.text.contains("<redac"));
    assert!(!parts.text.contains(secret));
}

#[test]
fn issue1483_colliding_registered_secret_changes_the_marker_used_for_avoidance() {
    reset_scopes_for_tests();
    let _reset = ScopeReset;
    let mut catalog = SecretCatalog::new();
    catalog
        .register_credential("ISSUE1483_KEY", "redacted")
        .expect("register colliding value");
    assert_eq!(catalog.marker(), "[hidden]");
    let context = install_scope(catalog, None, None);
    let original = format!(
        "start\n{}{}{}\nend",
        "x".repeat(7_989),
        "redacted",
        "y".repeat(60_000)
    );
    let expected = format!(
        "start\n{}{}{}\nend",
        "x".repeat(7_989),
        "[hidden]",
        "y".repeat(60_000)
    );
    let scrubbed = context.scrub_text(&original);
    assert_eq!(scrubbed, expected);
    let parts = head_tail_excerpt_parts(&scrubbed, 24_000, 8_000, HEADING);
    assert_eq!(parts.head_len, 7_995);
    assert_eq!(
        marker_text(&parts),
        "[commandagent: bash output truncated: omitted lines 2-2 (1 lines, 44012 bytes) of 3; line 2: kept first 7989 and last 15996 bytes, omitted 44012 bytes; kept first 7995 and last 16000 bytes]"
    );
    assert!(!parts.text.contains("[hidd"));
    let wrong = HeadTailExcerpt::text_with_marker(&scrubbed, 24_000, 8_000, HEADING, "<redacted>");
    assert!(wrong.contains("[hidd"));
}

#[test]
fn issue1483_kev_delegated_limits_keep_part_of_a_long_line() {
    let value = format!("start\n{}\nend", "x".repeat(200_000));
    let parts = head_tail_excerpt_parts(&value, 128_000, 42_000, HEADING);
    assert_eq!(parts.head_len, 42_000);
    assert_eq!(parts.tail_len, 86_000);
    assert_eq!(parts.omitted_lines, Some((2, 2)));
    assert_eq!(
        marker_text(&parts),
        "[commandagent: bash output truncated: omitted lines 2-2 (1 lines, 72010 bytes) of 3; line 2: kept first 41994 and last 85996 bytes, omitted 72010 bytes; kept first 42000 and last 86000 bytes]"
    );
    assert!(parts.text.contains(&"x".repeat(40_000)));
    assert!(parts.text.ends_with("end"));
}

#[test]
fn issue1483_bash_kev_off_keeps_part_of_the_long_line_and_names_the_saved_file() {
    let temp = tempfile::tempdir().unwrap();
    let ws = workspace_in(&temp);
    let store = SpillStore::with_root(
        &temp.path().join("spill"),
        "sess-1483-kev-off",
        false,
        SystemTime::now(),
        None,
    );
    let command = r#"awk 'BEGIN { printf "start\n"; for (i = 0; i < 60000; i++) printf "x"; printf "\nend" }'"#;
    let outcome = run_structured_cancel_and_force_with_spill(
        command,
        &ws,
        false,
        Duration::from_secs(30),
        || false,
        || false,
        &store,
    )
    .expect("structured outcome");
    assert_eq!(outcome.kind, BashOutcomeKind::Success);
    assert!(
        outcome
            .stdout
            .contains("line 2: kept first 7994 and last 15996 bytes, omitted 36010 bytes"),
        "{}",
        outcome.stdout
    );
    assert!(
        outcome.stdout.contains("full output saved to "),
        "{}",
        outcome.stdout
    );
    assert!(
        outcome.stdout.contains(&"x".repeat(5_000)),
        "the long line must be kept partly in the tool output"
    );
    assert!(
        outcome.stdout.ends_with("end"),
        "{:?}",
        &outcome.stdout[outcome.stdout.len().saturating_sub(40)..]
    );

    let formatted = format_outcome(&outcome);
    let message = tool_message(&store, "Bash", Some("call-1483".to_string()), formatted).content;
    assert!(message.len() <= 4_000, "{} bytes", message.len());
    assert!(message.contains("full stdout saved to "), "{message}");
    assert!(
        message.contains(&"x".repeat(100)),
        "the long line must be kept partly in history: {message}"
    );
    let guidance = message
        .lines()
        .find(|line| line.starts_with("[commandagent: full stdout saved to "))
        .unwrap_or_else(|| panic!("no saved-file guidance in {message}"));
    let (path, first, last) = saved_path_and_sed_range(guidance);
    assert!(path.is_file(), "{}", path.display());
    let saved = fs::read_to_string(&path).expect("read saved file");
    assert_eq!(saved.len(), 60_010);
    let saved_lines: Vec<&str> = saved.lines().collect();
    assert_eq!(saved_lines.len(), 3);
    assert_eq!(saved_lines[1].len(), 60_000);
    assert!(saved_lines[1].bytes().all(|byte| byte == b'x'));
    assert!(
        first <= 2 && 2 <= last,
        "sed range {first},{last} must point at the long line 2"
    );
    assert_eq!((first, last), (2, 2));
}

#[test]
fn issue1483_kev_fail_open_cap_keeps_part_of_the_long_line_without_a_pointer() {
    let temp = tempfile::tempdir().unwrap();
    let ws = workspace_in(&temp);
    let formatted = format_outcome(&BashOutcome {
        kind: BashOutcomeKind::Success,
        status: Some("exit status: 0".to_string()),
        stdout: format!("start\n{}\nend", "x".repeat(60_000)),
        stderr: String::new(),
        elapsed_ms: 5,
        summary: "command succeeded".to_string(),
    });
    let cfg = KevConfig {
        enabled: true,
        base_url: "http://127.0.0.1:9".to_string(),
        session_id: "sess-1483-fail-open".to_string(),
        budget_tokens: 1200,
        bypass_tokens: 200,
        timeout_ms: 100,
        blob_root: temp.path().join("blobs"),
    };
    let mut gate = KevGate::with_config(cfg, "Fix bug", &ws);
    assert!(gate.is_enabled());
    let capped = gate.after_tool_result(
        "Bash",
        &json!({"command": "cat big.log"}),
        formatted,
        false,
        None,
        &ws,
        None,
    );
    assert!(capped.len() <= 25_000, "{} bytes", capped.len());
    assert!(capped.starts_with("outcome: Success"), "{capped}");
    assert!(
        capped.contains("output truncated (kev fail-open)"),
        "{capped}"
    );
    assert!(
        capped.contains("line 7: kept first 7905 and last 15987 bytes, omitted 36108 bytes"),
        "{capped}"
    );
    assert!(capped.contains(&"x".repeat(5_000)), "{capped}");
    assert!(capped.ends_with("stderr:\n"), "{capped}");
    assert!(!capped.contains("saved to "), "{capped}");
}

#[test]
fn issue1483_fix1_crlf_tail_boundary_keeps_no_empty_line() {
    let value = format!(
        "start\r\n{}{}\r\n{}",
        "x".repeat(50_000),
        "<redacted>",
        "e".repeat(15_995)
    );
    let parts = head_tail_excerpt_parts(&value, 24_000, 8_000, HEADING);
    let marker = marker_text(&parts).to_string();
    assert!(!marker.contains("last 1 bytes"), "{marker}");
    let range = parts.marker.clone().expect("marker range");
    let tail_text = &parts.text[range.end + 1..];
    assert!(tail_text.starts_with('e'), "{tail_text:?}");
    assert!(!tail_text.starts_with('\r'), "{tail_text:?}");
    assert!(!tail_text.starts_with('\n'), "{tail_text:?}");
    assert_eq!(parts.tail_len, 15_995);
    assert!(!parts.text.contains("\n\r\n"), "empty CRLF line in excerpt");

    let value = format!("start\r\n{}\r\n{}", "x".repeat(50_000), "e".repeat(15_998));
    let parts = head_tail_excerpt_parts(&value, 24_000, 8_000, HEADING);
    let marker = marker_text(&parts).to_string();
    assert!(!marker.contains("last 1 bytes"), "{marker}");
    let range = parts.marker.clone().expect("marker range");
    let tail_text = &parts.text[range.end + 1..];
    assert!(tail_text.starts_with('e'), "{tail_text:?}");
    assert_eq!(parts.tail_len, 15_998);
    assert!(!parts.text.contains("\n\r\n"), "empty CRLF line in excerpt");
}
