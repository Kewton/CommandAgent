use super::{
    BASH_HISTORY_MAX_BYTES, BASH_TRUNCATION_NOTICE, METADATA_MAX_BYTES, Sections,
    bash_history_content, formatted_sections,
};
use crate::sensitive_data::{SecretCatalog, install_scope, set_current};
use crate::tools::bash::{BashOutcome, BashOutcomeKind, format_outcome};
use crate::tools::output_spill::{SpillSave, SpillSkipReason, StreamKind};
use crate::tools::spill_history::{SpillDelivery, SpillStream, UnsavedStream};
use std::ops::Range;

/// Clears the thread-local redaction scope even when an assertion fails.
struct ScopeGuard;

impl ScopeGuard {
    fn install(values: &[&str]) -> Self {
        let mut catalog = SecretCatalog::new();
        for value in values {
            catalog.register(value);
        }
        install_scope(catalog, None, None);
        Self
    }
}

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        set_current(None);
    }
}

fn formatted(kind: BashOutcomeKind, status: &str, stdout: &str, stderr: &str) -> String {
    format_outcome(&BashOutcome {
        kind,
        status: Some(status.to_string()),
        stdout: stdout.to_string(),
        stderr: stderr.to_string(),
        elapsed_ms: 42,
        summary: "command failed".to_string(),
    })
}

fn numbered_lines(prefix: &str, count: usize) -> String {
    (0..count)
        .map(|n| format!("{prefix} line {n:04} {}", "o".repeat(40)))
        .collect::<Vec<_>>()
        .join("\n")
}

fn assert_bounded(text: &str) {
    assert!(
        text.len() <= BASH_HISTORY_MAX_BYTES,
        "{} bytes: {text}",
        text.len()
    );
    assert!(std::str::from_utf8(text.as_bytes()).is_ok());
}

#[test]
fn short_results_are_kept_whole_with_line_breaks_and_indentation() {
    let cat =
        "def area(r):\n    if r < 0:\n\traise ValueError('negative')\n    return 3.14 * r * r\n";
    let stdout_only = formatted(BashOutcomeKind::Success, "exit status: 0", cat, "");
    let stderr_only = formatted(
        BashOutcomeKind::CommandFailed,
        "exit status: 2",
        "",
        "error: missing file\n  --> src/main.rs:3:5",
    );
    let empty = formatted(BashOutcomeKind::Success, "exit status: 0", "", "");
    for input in [&stdout_only, &stderr_only, &empty] {
        assert_eq!(&bash_history_content(input), input);
    }
    assert!(stdout_only.contains("    if r < 0:\n\traise ValueError"));
}

#[test]
fn exactly_the_budget_is_kept_whole_and_one_byte_more_is_cut() {
    let base = formatted(BashOutcomeKind::Success, "exit status: 0", "", "");
    let fill = BASH_HISTORY_MAX_BYTES - base.len();
    let at = formatted(
        BashOutcomeKind::Success,
        "exit status: 0",
        &"a\n".repeat(fill / 2),
        "",
    );
    assert_eq!(at.len(), BASH_HISTORY_MAX_BYTES);
    assert_eq!(bash_history_content(&at), at);
    let over = format!("{at}b");
    let stored = bash_history_content(&over);
    assert_bounded(&stored);
    assert!(stored.ends_with(BASH_TRUNCATION_NOTICE));
    assert_eq!(stored.matches(BASH_TRUNCATION_NOTICE).count(), 1);
}

#[test]
fn long_stdout_keeps_metadata_and_the_stderr_tail_after_it() {
    let stdout = numbered_lines("progress", 400);
    let stderr = format!(
        "Traceback (most recent call last):\n{}\n  File \"app/calc.py\", line 88, in total\n    return sum(values) / count\nZeroDivisionError: division by zero",
        numbered_lines("  frame", 120)
    );
    let input = formatted(
        BashOutcomeKind::CommandFailed,
        "exit status: 1",
        &stdout,
        &stderr,
    );
    let stored = bash_history_content(&input);
    assert_bounded(&stored);
    assert!(stored.starts_with(
        "outcome: CommandFailed\nstatus: exit status: 1\nelapsed_ms: 42\nsummary: command failed\nstdout:\nprogress line 0000"
    ));
    assert!(stored.contains("\nstderr:\nTraceback (most recent call last):\n"));
    assert!(stored.ends_with(&format!(
        "    return sum(values) / count\nZeroDivisionError: division by zero\n{BASH_TRUNCATION_NOTICE}"
    )));
    assert!(stored.contains("progress line 0399"));
    assert!(stored.contains("bytes of stdout omitted in history]"));
    assert!(stored.contains("bytes of stderr omitted in history]"));
    // Labels are not swapped and nothing is invented.
    let stderr_at = stored.find("\nstderr:\n").unwrap();
    assert!(!stored[..stderr_at].contains("ZeroDivisionError"));
    assert!(!stored[stderr_at..].contains("progress line"));
    assert_eq!(stored.matches("ZeroDivisionError").count(), 1);
    assert_eq!(stored.matches("outcome: ").count(), 1);
}

#[test]
fn an_empty_stream_leaves_its_share_to_the_other() {
    let stdout = numbered_lines("out", 200);
    let input = formatted(BashOutcomeKind::Success, "exit status: 0", &stdout, "");
    let stored = bash_history_content(&input);
    assert_bounded(&stored);
    assert!(stored.len() > BASH_HISTORY_MAX_BYTES - 200);
    assert!(stored.ends_with(&format!("\nstderr:\n\n{BASH_TRUNCATION_NOTICE}")));
    let stdout_part = &stored[..stored.find("\nstderr:\n").unwrap()];
    let (before, kept_tail) = stdout_part.rsplit_once("omitted in history]\n").unwrap();
    let after_heading = &before[before.find("stdout:\n").unwrap() + "stdout:\n".len()..];
    let kept_head = &after_heading[..after_heading.find("\n[commandagent: ").unwrap()];
    // Head about a third, tail about two thirds of the stream's share.
    assert!(kept_tail.len() > kept_head.len() * 3 / 2);
    assert!(kept_head.len() > 800);
    assert!(stored.contains("out line 0199"));
}

#[test]
fn successful_cat_keeps_indentation_in_head_and_tail() {
    let code = (0..300)
        .map(|n| format!("        if value_{n} > 0:\n            total += value_{n}"))
        .collect::<Vec<_>>()
        .join("\n");
    let input = formatted(BashOutcomeKind::Success, "exit status: 0", &code, "");
    let stored = bash_history_content(&input);
    assert_bounded(&stored);
    assert!(stored.contains("stdout:\n        if value_0 > 0:\n            total += value_0\n"));
    assert!(stored.contains("        if value_299 > 0:\n            total += value_299\nstderr:"));
    assert!(stored.starts_with("outcome: Success\nstatus: exit status: 0\n"));
}

#[test]
fn long_single_line_and_multibyte_text_are_cut_on_char_boundaries() {
    for prefix in 0..4 {
        let wide = format!("{}{}", "x".repeat(prefix), "日本語€😀".repeat(2_000));
        let one_line = "q".repeat(BASH_HISTORY_MAX_BYTES * 3);
        for (stdout, stderr) in [
            (wide.as_str(), "E: last"),
            (one_line.as_str(), wide.as_str()),
        ] {
            let input = formatted(
                BashOutcomeKind::CommandFailed,
                "exit status: 1",
                stdout,
                stderr,
            );
            let stored = bash_history_content(&input);
            assert_bounded(&stored);
            assert!(stored.ends_with(BASH_TRUNCATION_NOTICE));
        }
        let unknown = format!("{}😀", "語".repeat(5_000));
        let stored = bash_history_content(&unknown);
        assert_bounded(&stored);
        assert!(stored.contains("😀\n"));
    }
}

#[test]
fn crlf_output_is_bounded_and_keeps_its_carriage_returns() {
    let stdout = (0..500).map(|n| format!("row {n}\r\n")).collect::<String>();
    let input = formatted(
        BashOutcomeKind::CommandFailed,
        "exit status: 1",
        &stdout,
        "fatal: bad row\r\n",
    );
    let stored = bash_history_content(&input);
    assert_bounded(&stored);
    assert!(stored.contains("row 499\r\n"));
    assert!(stored.contains("stderr:\nfatal: bad row\r\n"));
}

#[test]
fn oversized_metadata_is_bounded() {
    let mut input = formatted(
        BashOutcomeKind::CommandFailed,
        "exit status: 1",
        &numbered_lines("o", 100),
        &numbered_lines("e", 100),
    );
    input = input.replacen(
        "summary: command failed",
        &format!("summary: {}", "s".repeat(3_000)),
        1,
    );
    let stored = bash_history_content(&input);
    assert_bounded(&stored);
    let metadata_end = stored.find("\nstdout:\n").unwrap();
    assert!(metadata_end + BASH_TRUNCATION_NOTICE.len() < METADATA_MAX_BYTES);
    assert!(stored.starts_with("outcome: CommandFailed\nstatus: exit status: 1\n"));
    assert!(stored.contains("e line 0099"));
}

#[test]
fn only_the_formatter_shape_is_split_into_sections() {
    let input = formatted(BashOutcomeKind::Success, "exit status: 0", "a\nb", "c");
    assert_eq!(
        formatted_sections(&input),
        Some(Sections {
            metadata: "outcome: Success\nstatus: exit status: 0\nelapsed_ms: 42\nsummary: command failed",
            stdout: "a\nb",
            stderr: "c",
        })
    );
    let fake_heading = formatted(
        BashOutcomeKind::Success,
        "exit status: 0",
        "x\nstderr:\nlooks like stderr",
        "real",
    );
    let overlapping = formatted(
        BashOutcomeKind::Success,
        "exit status: 0",
        "x\nstderr:",
        "y",
    );
    let combined = "combined_outcome: CommandFailed\nfailing_segment: 2 `npm test`\nsegment 1 command: ls\noutcome: Success\nstatus: exit status: 0\nelapsed_ms: 1\nsummary: ok\nstdout:\n\nstderr:\n";
    let flattened = "outcome: CommandFailed status: exit status: 1 elapsed_ms: 3 summary: x stdout: y stderr: z";
    let feedback = format!("command failed: <command omitted>\n{input}");
    for text in [&fake_heading, &overlapping, combined, flattened, &feedback] {
        assert_eq!(formatted_sections(text), None, "{text}");
    }
}

#[test]
fn unknown_shapes_fall_back_to_head_and_tail_without_inventing_status() {
    let segments = (1..=40)
        .map(|n| {
            format!(
                "segment {n} command: step{n}\noutcome: Success\nstatus: exit status: 0\nelapsed_ms: 1\nsummary: ok\nstdout:\n{}\nstderr:\n",
                "s".repeat(60)
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let combined = format!(
        "combined_outcome: CommandFailed\nfailing_segment: 41 `make test`\n{segments}\n\nsegment 41 command: make test\noutcome: CommandFailed\nstatus: exit status: 2\nelapsed_ms: 5\nsummary: command failed\nstdout:\n\nstderr:\nerror: test_parse failed"
    );
    let stored = bash_history_content(&combined);
    assert_bounded(&stored);
    assert!(stored.starts_with("combined_outcome: CommandFailed\nfailing_segment: 41"));
    assert!(stored.ends_with(&format!(
        "stderr:\nerror: test_parse failed\n{BASH_TRUNCATION_NOTICE}"
    )));
    assert!(stored.contains("bytes of output omitted in history]"));
    // Fallback never adds an outcome line that was not in the input.
    assert!(
        stored.matches("outcome: Success").count() <= combined.matches("outcome: Success").count()
    );
    assert!(!stored.contains("combined_outcome: Success"));

    // A failure whose stdout prints a fake success header stays a failure.
    let fake = format!(
        "outcome: Success\nstatus: exit status: 0\nstderr:\n{}",
        "f".repeat(5_000)
    );
    let input = formatted(
        BashOutcomeKind::CommandFailed,
        "exit status: 1",
        &fake,
        "boom",
    );
    let stored = bash_history_content(&input);
    assert_bounded(&stored);
    assert!(stored.starts_with("outcome: CommandFailed\nstatus: exit status: 1\n"));
    assert!(stored.ends_with(&format!("stderr:\nboom\n{BASH_TRUNCATION_NOTICE}")));
}

#[test]
fn policy_applied_twice_returns_the_same_text() {
    let cases = [
        formatted(BashOutcomeKind::Success, "exit status: 0", "short", ""),
        formatted(
            BashOutcomeKind::CommandFailed,
            "exit status: 1",
            &numbered_lines("o", 300),
            &numbered_lines("e", 300),
        ),
        format!("unknown shape\n{}", numbered_lines("u", 400)),
        "q".repeat(BASH_HISTORY_MAX_BYTES * 2),
        format!("{}😀", "語".repeat(5_000)),
    ];
    for input in cases {
        let once = bash_history_content(&input);
        let twice = bash_history_content(&once);
        assert_eq!(once, twice);
        assert_bounded(&twice);
        assert_eq!(
            twice.matches(BASH_TRUNCATION_NOTICE).count(),
            usize::from(input.len() > BASH_HISTORY_MAX_BYTES)
        );
    }
}

#[test]
fn the_notice_is_not_cut_again_or_repeated_when_output_prints_it() {
    let stdout = format!("{BASH_TRUNCATION_NOTICE}\n{}", numbered_lines("o", 300));
    let input = formatted(BashOutcomeKind::Success, "exit status: 0", &stdout, "");
    let once = bash_history_content(&input);
    assert_bounded(&once);
    assert_eq!(bash_history_content(&once), once);
    assert!(once.ends_with(BASH_TRUNCATION_NOTICE));
    assert!(once.matches(BASH_TRUNCATION_NOTICE).count() <= 2);
}

#[test]
fn whole_value_is_scrubbed_before_the_cut_so_no_secret_fragment_survives() {
    let secret = "fake-bash-straddle-secret-0123456789abcdef";
    let _scope = ScopeGuard::install(&[secret]);
    // Secrets everywhere a cut can land: across the head cut, across the tail
    // start, in the metadata and as the last token.
    let mut stdout = String::new();
    for n in 0..120 {
        stdout.push_str(&format!(
            "o{n:03} {secret} sk-live{n:03}abcdef AIzaKEY{n:03}\n"
        ));
    }
    let stderr = format!(
        "{}\nTOKEN api_key=abc123 /Users/alice/proj/a.py\n{secret}",
        numbered_lines("e", 80)
    );
    let mut input = formatted(
        BashOutcomeKind::CommandFailed,
        "exit status: 1",
        &stdout,
        &stderr,
    );
    input = input.replacen("summary: command failed", &format!("summary: {secret}"), 1);
    for shift in 0..secret.len() {
        let shifted = format!("{}{}", "p".repeat(shift), input);
        let stored = bash_history_content(&shifted);
        assert_bounded(&stored);
        for fragment in [
            secret,
            &secret[..12],
            &secret[secret.len() - 12..],
            "straddle",
            "sk-live",
            "AIzaKEY",
            "abc123",
            "alice",
        ] {
            assert!(!stored.contains(fragment), "shift {shift}: {fragment}");
        }
        assert_eq!(bash_history_content(&stored), stored);
    }
}

#[test]
fn layout_scrub_keeps_whitespace_and_redacts_like_event_snippets() {
    let _scope = ScopeGuard::install(&[]);
    let input = "  key: sk-abc\n\tpath /home/bob/x\n    AIzaQ  api_KEY=1 plain";
    let stored = bash_history_content(input);
    assert_eq!(
        stored,
        "  key: <redacted>\n\tpath /home/<user>/x\n    <redacted>  <redacted> plain"
    );
    assert_eq!(
        crate::eval_events::scrub_sensitive_text(input),
        stored
            .lines()
            .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// Each line with its whitespace runs collapsed to one space, as
/// `eval_events::scrub_sensitive_text` writes it.
fn collapse_whitespace(text: &str) -> String {
    text.split('\n')
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn layout_scrub_matches_the_event_scrub_except_whitespace_on_issue504_inputs() {
    // Registered values and inputs copied from tests/issue504_storage_redaction.rs
    // and tests/issue504_secret_redaction.rs.
    const C1: &str = "H01_CANARY_JwtStyle_NonPrefix_29486";
    const C2: &str = "H09_日本語_Canary_秘密値_5521";
    const C3: &str = "H09_Q\"uo\\te_Canary_7731";
    const C4: &str = "H09_LINE_alpha\nH09_LINE_beta";
    const C5: &str = "redacted";
    const C6_EVENT: &str = "run_star";
    const C6_ADJ: &str = "orkflow_adjudicat";
    const C6_SCHEMA: &str = "ommandagent.runs/v";
    const C7: &str = "8675309012345";
    const C9: &str = "H10_SPACE_alpha H10_SPACE_beta";
    const E1: &str = "H09_MODEL_Only_In_ENV_19832";
    const MULTILINE: &str = "H05_NEWLINE_alpha\nH05_NEWLINE_beta";
    const PLAIN: &str = "plain-secret-value-123";
    const BAD_BASE_URL_VALUE: &str = "http://bad host/\u{1F600}";
    const ENV_MODEL_VALUE: &str = "H05_MODEL_Only_In_ENV_19832";
    const PROVIDER_KEY_VALUE: &str = "H06_PROVIDER_EXTRA_4821";
    // Shorter than the generic minimum or a fixed identifier: `register` may
    // drop them, and both scrubs must then agree on leaving them.
    const FIXED_VALUE: &str = "run_start";
    const COMPATIBLE_SHORT_VALUE: &str = "日本語";
    let _scope = ScopeGuard::install(&[
        C1,
        C2,
        C3,
        C4,
        C5,
        C6_EVENT,
        C6_ADJ,
        C6_SCHEMA,
        C7,
        C9,
        E1,
        MULTILINE,
        PLAIN,
        BAD_BASE_URL_VALUE,
        ENV_MODEL_VALUE,
        PROVIDER_KEY_VALUE,
        FIXED_VALUE,
        COMPATIBLE_SHORT_VALUE,
    ]);
    let combined_env = (0..8)
        .map(|index| format!("SECRET_{index:04}=H06_COMBINED_VALUE_{index:04}_only\n"))
        .collect::<String>();
    let inputs = [
        format!(
            "[preset.bad]\nmodel = \"issue504-model\"\nprovider = \"openai-compatible\"\nbase_url = \"{BAD_BASE_URL_VALUE}\"\n"
        ),
        format!("invalid base-url {BAD_BASE_URL_VALUE}: relative URL without a base"),
        format!("[preset.review]\nprovider = \"ollama\"\nmodel = \"{ENV_MODEL_VALUE}\"\n"),
        format!("model {ENV_MODEL_VALUE} selected"),
        format!("OPENAI_API_KEY={PROVIDER_KEY_VALUE}\n{combined_env}"),
        format!("[preset.bad]\nmodel = \"{FIXED_VALUE}\"\nprovider = \"ollama\"\n"),
        format!("fixed identifier {FIXED_VALUE} refused; event run_start"),
        format!(
            "[preset.gateway]\nmodel = \"executor\"\nbase_url = \"https://gateway.example.test/v1\"\napi_key = \"{COMPATIBLE_SHORT_VALUE}\"\n"
        ),
        format!("value {COMPATIBLE_SHORT_VALUE} is shorter than 8 characters"),
        format!("compiling {C1}\nmid {C2}\n{C4}\nwarning: none\n"),
        format!("npm run build --token {C1} --user {C2}"),
        format!("{C1}\n"),
        format!("next start --token {C1} {C3}"),
        format!("console {C1}"),
        format!("failed token={C1}"),
        format!("bad {C1}"),
        format!("excerpt {C2}"),
        format!("probe {C1} {C3}"),
        format!("nested {C2}"),
        format!("echo {C1}"),
        format!("{C5} {C6_EVENT} {C6_ADJ} {C6_SCHEMA} {C7} {C9} {E1}"),
        format!("{} {} {}", "x".repeat(400), C1, "y".repeat(400)),
        format!("prefix {C1} suffix"),
        format!("quote\" {C1} newline\\n"),
        format!("use {C1} now"),
        format!("output {C1} tail"),
        format!("Status: running\nAction: {C1}\n"),
        format!("cd /Users/<user>/x && cat {C1}"),
        format!("a {C1} b {PLAIN}"),
        format!("x {MULTILINE} y"),
        format!("PRIVATE_TOKEN={C1}\n{}", "#".repeat(1024)),
        "sk-live-abc AIzaKey api_key=1 /Users/alice/p /home/bob/q".to_string(),
    ];
    for input in inputs {
        // The same input as is and with indentation, tabs and CRLF added.
        let indented = input
            .split('\n')
            .map(|line| format!("    \t{line}  \r"))
            .collect::<Vec<_>>()
            .join("\n");
        for text in [input.as_str(), indented.as_str()] {
            let layout = super::scrub_preserving_layout(text);
            let event = crate::eval_events::scrub_sensitive_text(text);
            assert_eq!(
                collapse_whitespace(&layout),
                collapse_whitespace(&event),
                "{text}"
            );
            for value in [
                C1,
                C2,
                C3,
                E1,
                PLAIN,
                BAD_BASE_URL_VALUE,
                ENV_MODEL_VALUE,
                PROVIDER_KEY_VALUE,
                "sk-live",
                "AIzaKey",
                "alice",
                "bob",
            ] {
                assert!(!layout.contains(value), "{value}: {layout}");
            }
        }
        // A multi-line value is replaced whole when its lines are unchanged.
        let layout = super::scrub_preserving_layout(&input);
        for value in ["H09_LINE_beta", "H05_NEWLINE_beta"] {
            assert!(!layout.contains(value), "{value}: {layout}");
        }
        // Whitespace is what the layout scrub keeps.
        assert_eq!(
            super::scrub_preserving_layout(&indented)
                .matches('\t')
                .count(),
            indented.matches('\t').count()
        );
    }
}

const FINAL_EXCEPTION: &str = "ZeroDivisionError: division by zero";

/// A traceback whose frame path contains `/`, so a second scrub that looked
/// past a cut for a home path's closing `/` would reach it.
fn traceback_with_slash() -> String {
    format!(
        "{}\nTraceback (most recent call last):\n  File \"/app/calc.py\", line 88, in total\n    return sum(values) / count\n{FINAL_EXCEPTION}",
        "E".repeat(3_000)
    )
}

/// A long single line with a home path at `offset`.
fn line_with_home_path(offset: usize) -> String {
    format!(
        "{} /Users/alice/proj/data.csv {}",
        "x".repeat(offset),
        "y".repeat(6_000)
    )
}

/// No user name, no path made from a cut, and the budget holds.
fn assert_no_home_path_damage(stored: &str, context: &str) {
    assert_bounded(stored);
    assert!(!stored.contains("alice"), "{context}: {stored}");
    assert!(!stored.contains("<user>/app"), "{context}: {stored}");
    assert!(
        stored.contains("File \"/app/calc.py\""),
        "{context}: {stored}"
    );
    assert!(stored.ends_with(BASH_TRUNCATION_NOTICE), "{context}");
}

#[test]
fn a_cut_inside_a_home_path_never_merges_streams_or_makes_a_path() {
    for offset in 500..=800 {
        let input = formatted(
            BashOutcomeKind::CommandFailed,
            "exit status: 1",
            &line_with_home_path(offset),
            &traceback_with_slash(),
        );
        let stored = bash_history_content(&input);
        let context = format!("offset {offset}");
        assert_no_home_path_damage(&stored, &context);
        assert_eq!(stored.matches("\nstderr:\n").count(), 1, "{context}");
        assert!(
            stored.contains("bytes of stdout omitted in history]"),
            "{context}"
        );
        let heading = stored.find("\nstderr:\n").unwrap();
        let exception = stored.find(FINAL_EXCEPTION).unwrap();
        assert!(heading < exception, "{context}: {stored}");
        assert_eq!(stored.matches(FINAL_EXCEPTION).count(), 1, "{context}");
        assert_eq!(bash_history_content(&stored), stored, "{context}");
    }
}

#[test]
fn a_cut_inside_a_home_path_of_an_unknown_shape_keeps_the_omission_line() {
    for offset in 1_100..=1_500 {
        let input = format!(
            "combined_outcome: CommandFailed\n{}\n{}",
            line_with_home_path(offset),
            traceback_with_slash()
        );
        let stored = bash_history_content(&input);
        let context = format!("offset {offset}");
        assert_no_home_path_damage(&stored, &context);
        assert!(stored.starts_with("combined_outcome: CommandFailed\n"));
        assert!(
            stored.contains("bytes of output omitted in history]"),
            "{context}"
        );
        assert!(
            stored.ends_with(&format!("{FINAL_EXCEPTION}\n{BASH_TRUNCATION_NOTICE}")),
            "{context}: {stored}"
        );
        assert_eq!(bash_history_content(&stored), stored, "{context}");
    }
}

#[test]
fn a_cut_inside_a_home_path_in_long_metadata_keeps_both_stream_headings() {
    for offset in 550..=800 {
        let mut input = formatted(
            BashOutcomeKind::CommandFailed,
            "exit status: 1",
            &numbered_lines("o", 100),
            &traceback_with_slash(),
        );
        input = input.replacen(
            "summary: command failed",
            &format!(
                "summary: {} /Users/alice/proj/data.csv {}",
                "s".repeat(offset),
                "z".repeat(1_000)
            ),
            1,
        );
        let stored = bash_history_content(&input);
        let context = format!("offset {offset}");
        assert_no_home_path_damage(&stored, &context);
        assert!(stored.starts_with("outcome: CommandFailed\nstatus: exit status: 1\n"));
        assert_eq!(stored.matches("\nstdout:\n").count(), 1, "{context}");
        assert_eq!(stored.matches("\nstderr:\n").count(), 1, "{context}");
        let heading = stored.find("\nstderr:\n").unwrap();
        assert!(heading < stored.find(FINAL_EXCEPTION).unwrap(), "{context}");
        assert!(stored.contains("o line 0000"), "{context}");
        assert_eq!(bash_history_content(&stored), stored, "{context}");
    }
}

/// True when some whitespace-delimited token of `text` would be replaced by
/// the secret-like rule.
fn has_secret_like_token(text: &str) -> bool {
    text.split_whitespace().any(|token| {
        token.starts_with("sk-")
            || token.starts_with("AIza")
            || token.to_ascii_lowercase().contains("api_key")
    })
}

/// A long single stdout line holding `token` with `after` bytes behind it, so
/// that varying `after` moves the stdout tail's start across the token.
fn stdout_with_token(token: &str, after: usize) -> String {
    formatted(
        BashOutcomeKind::Success,
        "exit status: 0",
        &format!("{} {token} {}", "x".repeat(3_000), "y".repeat(after)),
        "",
    )
}

#[test]
fn a_tail_that_starts_a_new_secret_like_token_is_scrubbed_again() {
    // The whole token starts with `z`, so the first scrub keeps it; a tail
    // that starts at `sk-` or `AIza` makes a new secret-like token that only
    // the scrub after the cut replaces.
    for (token, fragment) in [
        (
            format!("{}sk-live0123456789abcdef", "z".repeat(40)),
            "sk-live0123456789abcdef",
        ),
        (
            format!("{}AIzaLive0123456789abcdef", "z".repeat(40)),
            "AIzaLive0123456789abcdef",
        ),
    ] {
        assert!(!has_secret_like_token(&bash_history_content(&token)));
        let mut tail_started_at_the_fragment = false;
        for after in 2_200..=2_800 {
            let stored = bash_history_content(&stdout_with_token(&token, after));
            let context = format!("{fragment} after {after}");
            assert_bounded(&stored);
            // The fragment may stay inside the `z…` token the first scrub
            // kept, but never as a token of its own.
            assert!(!has_secret_like_token(&stored), "{context}: {stored}");
            assert_eq!(bash_history_content(&stored), stored, "{context}");
            tail_started_at_the_fragment |= stored.contains(&format!(
                "omitted in history]\n{}",
                crate::sensitive_data::active_marker()
            ));
        }
        // The range really moves the cut onto the fragment's first byte.
        assert!(tail_started_at_the_fragment, "{fragment}");
    }
}

#[test]
fn a_tail_inside_an_api_key_token_or_home_path_never_shows_it() {
    // A cut cannot make `api_key` or `/Users/<name>/` appear: the first scrub
    // already replaced them, wherever the tail starts.
    for token in [
        format!("{}api_key=live0123456789abcdef", "z".repeat(40)),
        format!("{}/Users/alice/proj/data.csv", "z".repeat(40)),
        format!("{}/home/alice/proj/data.csv", "z".repeat(40)),
    ] {
        for after in 2_200..=2_800 {
            let stored = bash_history_content(&stdout_with_token(&token, after));
            let context = format!("{token} after {after}");
            assert_bounded(&stored);
            assert!(!has_secret_like_token(&stored), "{context}: {stored}");
            assert!(!stored.contains("live0123456789abcdef"), "{context}");
            assert!(!stored.contains("alice"), "{context}");
            assert_eq!(bash_history_content(&stored), stored, "{context}");
        }
    }
}

const STRUCT_STDOUT: &str = "/tmp/commandagent-501/s/sess-0123abcd/bash/001-stdout.log";

struct StreamSpec {
    stream: StreamKind,
    head_range: Range<usize>,
    marker_range: Range<usize>,
    tail_range: Range<usize>,
    original_bytes: usize,
    original_lines: usize,
    byte_basis: bool,
    save: SpillSave,
    tail_starts_line: bool,
}

fn saved_file(
    path: &str,
    file_truncated: bool,
    original_bytes: usize,
    original_lines: usize,
    saved_head_lines: usize,
) -> SpillSave {
    SpillSave::Saved(crate::tools::output_spill::SavedSpill {
        path: std::path::PathBuf::from(path),
        file_truncated,
        original_bytes,
        original_lines,
        saved_head_lines,
        spill_index: 1,
        dropped_bytes: 0,
        captured_total_bytes: original_bytes as u64,
        original_head_lines: Some(saved_head_lines),
    })
}

fn saved_file_with_dropped(
    path: &str,
    file_truncated: bool,
    original_bytes: usize,
    original_lines: usize,
    saved_head_lines: usize,
    dropped_bytes: u64,
) -> SpillSave {
    SpillSave::Saved(crate::tools::output_spill::SavedSpill {
        path: std::path::PathBuf::from(path),
        file_truncated,
        original_bytes,
        original_lines,
        saved_head_lines,
        spill_index: 1,
        dropped_bytes,
        captured_total_bytes: original_bytes as u64,
        original_head_lines: Some(saved_head_lines),
    })
}

fn saved_file_with_dropped_head_lines(
    path: &str,
    head_lines: Option<usize>,
    dropped_bytes: u64,
) -> SpillSave {
    SpillSave::Saved(crate::tools::output_spill::SavedSpill {
        path: std::path::PathBuf::from(path),
        file_truncated: true,
        original_bytes: 9_000_000,
        original_lines: 200_000,
        saved_head_lines: 400,
        spill_index: 1,
        dropped_bytes,
        captured_total_bytes: 9_437_184,
        original_head_lines: head_lines,
    })
}

fn deliver(
    stdout: &str,
    stderr: &str,
    stdout_spec: Option<StreamSpec>,
    stderr_spec: Option<StreamSpec>,
) -> (String, SpillDelivery) {
    let formatted = format_outcome(&BashOutcome {
        kind: BashOutcomeKind::CommandFailed,
        status: Some("exit status: 1".to_string()),
        stdout: stdout.to_string(),
        stderr: stderr.to_string(),
        elapsed_ms: 7,
        summary: "command failed".to_string(),
    });
    let stdout_offset = formatted.find("stdout:\n").expect("stdout heading") + "stdout:\n".len();
    let stderr_offset =
        formatted.find("\nstderr:\n").expect("stderr heading") + "\nstderr:\n".len();
    let stdout_range = stdout_offset..stdout_offset + stdout.len();
    let stderr_range = stderr_offset..stderr_offset + stderr.len();
    let mut streams = Vec::new();
    for (spec, range, offset) in [
        (stdout_spec, stdout_range.clone(), stdout_offset),
        (stderr_spec, stderr_range.clone(), stderr_offset),
    ] {
        if let Some(spec) = spec {
            let dropped_bytes = match &spec.save {
                SpillSave::Saved(saved) => saved.dropped_bytes,
                SpillSave::Skipped(_) => 0,
            };
            streams.push(SpillStream {
                stream: spec.stream,
                stream_range: range,
                head_range: offset + spec.head_range.start..offset + spec.head_range.end,
                marker_range: offset + spec.marker_range.start..offset + spec.marker_range.end,
                tail_range: offset + spec.tail_range.start..offset + spec.tail_range.end,
                original_bytes: spec.original_bytes,
                original_lines: spec.original_lines,
                byte_basis: spec.byte_basis,
                save: spec.save,
                tail_starts_line: spec.tail_starts_line,
                dropped_bytes,
            });
        }
    }
    let delivery = SpillDelivery {
        formatted: formatted.clone(),
        stdout_range,
        stderr_range,
        streams,
        pending_streams: Vec::new(),
        dropped_streams: Vec::new(),
        reads_saved_output: false,
    };
    (formatted, delivery)
}

fn history_with_delivery(
    content: &str,
    formatted_start: usize,
    delivery: &SpillDelivery,
) -> String {
    let mut save =
        |_stream: StreamKind, _content: &str| SpillSave::Skipped(SpillSkipReason::SpillLimit);
    super::bash_history_content_with_delivery(content, formatted_start, delivery, &mut save, None)
}

fn line_stream(
    head: &str,
    marker: &str,
    tail: &str,
) -> (String, Range<usize>, Range<usize>, Range<usize>) {
    let stream = format!("{head}{marker}\n{tail}");
    let head_range = 0..head.len();
    let marker_range = head.len()..head.len() + marker.len();
    let tail_range = head.len() + marker.len() + 1..stream.len();
    (stream, head_range, marker_range, tail_range)
}

fn numbered(prefix: &str, start: usize, end: usize) -> String {
    (start..=end)
        .map(|number| format!("{prefix}-{number:04} payload payload payload\n"))
        .collect()
}

#[test]
fn issue1416_structural_line_guidance_matches_history_cut() {
    let head = numbered("head", 1, 150);
    let tail = numbered("tail", 251, 400);
    let marker = "[commandagent: bash output truncated: omitted lines 151-250 (100 lines, 1000 bytes) of 400; kept first 1 and last 1 bytes]";
    let (stream, head_range, marker_range, tail_range) = line_stream(&head, marker, &tail);
    let spec = StreamSpec {
        stream: StreamKind::Stdout,
        head_range,
        marker_range,
        tail_range,
        original_bytes: 12_000,
        original_lines: 400,
        byte_basis: false,
        save: saved_file(STRUCT_STDOUT, false, 12_000, 400, 0),
        tail_starts_line: true,
    };
    let (formatted, delivery) = deliver(&stream, "", Some(spec), None);
    let stored = history_with_delivery(&formatted, 0, &delivery);
    assert_bounded(&stored);
    assert!(stored.ends_with(BASH_TRUNCATION_NOTICE));
    let guidance = stored
        .lines()
        .find(|line| line.starts_with("[commandagent: full stdout saved to "))
        .expect("structured guidance");
    assert!(
        guidance.contains(&format!("saved to {STRUCT_STDOUT}; lines ")),
        "{guidance}"
    );
    assert!(guidance.contains(" of 400 are omitted above"), "{guidance}");
    assert!(!guidance.contains("lines 1-400 of 400"), "{guidance}");
    let range = guidance
        .split_once("; lines ")
        .unwrap()
        .1
        .split_once(" of ")
        .unwrap()
        .0;
    let (first, last) = range
        .split_once('-')
        .map(|(a, b)| (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap()))
        .unwrap();
    assert!(first > 1 && last < 400 && first <= last, "{guidance}");
    assert!(
        !stored.contains(&format!("head-{:04} payload", first)),
        "{stored}"
    );
    assert!(
        !stored.contains(&format!("tail-{:04} payload", last)),
        "{stored}"
    );
    assert_eq!(history_with_delivery(&stored, 0, &delivery), stored);
    let again = bash_history_content(&stored);
    assert_eq!(again, stored);
}

#[test]
fn issue1416_structural_guidance_falls_back_when_newlines_change() {
    let mut head = String::from("/Users/\n/x 001 payload payload payload\n");
    head.push_str(&numbered("head", 2, 160));
    let tail = numbered("tail", 261, 420);
    let marker = "[commandagent: marker]";
    let (stream, head_range, marker_range, tail_range) = line_stream(&head, marker, &tail);
    let spec = StreamSpec {
        stream: StreamKind::Stdout,
        head_range,
        marker_range,
        tail_range,
        original_bytes: 12_000,
        original_lines: 420,
        byte_basis: false,
        save: saved_file(STRUCT_STDOUT, false, 12_000, 420, 0),
        tail_starts_line: true,
    };
    let (formatted, delivery) = deliver(&stream, "", Some(spec), None);
    let stored = history_with_delivery(&formatted, 0, &delivery);
    assert_bounded(&stored);
    let guidance = stored
        .lines()
        .find(|line| line.starts_with("[commandagent: full stdout saved to "))
        .expect("fallback guidance");
    assert!(
        guidance.contains("part of it is omitted above"),
        "{guidance}"
    );
    assert!(
        guidance.contains("read it with sed -n '1,200p'"),
        "{guidance}"
    );
    assert!(!guidance.contains("; lines "), "{guidance}");
}

#[test]
fn issue1416_structural_byte_guidance_uses_saved_line_start_when_length_changes() {
    let head = format!("/Users/bob/app.ts {}", "a".repeat(7_978));
    let marker = "[commandagent: marker]";
    let tail = "z".repeat(16_000);
    let stream = format!("{head}{marker}\n{tail}");
    let head_range = 0..head.len();
    let marker_range = head.len()..head.len() + marker.len();
    let tail_range = head.len() + marker.len() + 1..stream.len();
    let spec = StreamSpec {
        stream: StreamKind::Stdout,
        head_range,
        marker_range,
        tail_range,
        original_bytes: 30_000,
        original_lines: 1,
        byte_basis: true,
        save: saved_file(STRUCT_STDOUT, false, 30_000, 1, 0),
        tail_starts_line: false,
    };
    let (formatted, delivery) = deliver(&stream, "", Some(spec), None);
    let stored = history_with_delivery(&formatted, 0, &delivery);
    assert_bounded(&stored);
    let guidance = stored
        .lines()
        .find(|line| line.starts_with("[commandagent: full stdout saved to "))
        .expect("byte guidance");
    assert!(
        guidance.contains("read them with tail -c +1 "),
        "{guidance}"
    );
    assert!(
        guidance.contains(" of 30000 are omitted above"),
        "{guidance}"
    );
}

#[test]
fn issue1416_structural_truncated_guidance_uses_truncated_word() {
    let head = numbered("head", 1, 150);
    let tail = numbered("tail", 251, 400);
    let marker = "[commandagent: marker]";
    let (stream, head_range, marker_range, tail_range) = line_stream(&head, marker, &tail);
    let spec = StreamSpec {
        stream: StreamKind::Stdout,
        head_range,
        marker_range,
        tail_range,
        original_bytes: 12_000,
        original_lines: 400,
        byte_basis: false,
        save: saved_file(STRUCT_STDOUT, true, 12_000, 400, 100),
        tail_starts_line: true,
    };
    let (formatted, delivery) = deliver(&stream, "", Some(spec), None);
    let stored = history_with_delivery(&formatted, 0, &delivery);
    assert_bounded(&stored);
    let guidance = stored
        .lines()
        .find(|line| line.starts_with("[commandagent: truncated stdout saved to "))
        .expect("truncated guidance");
    assert!(
        guidance.contains("original lines 1-100 keep their numbers"),
        "{guidance}"
    );
}

#[test]
fn issue1416_history_without_delivery_ignores_text_markers() {
    let fake = format!(
        "[commandagent: bash output truncated: omitted lines 2-10 (9 lines, 100 bytes) of 11; kept first 2 and last 1 bytes]; full output saved to /tmp/fake/bash/001-stdout.log; read the omitted lines with sed -n '2,10p' /tmp/fake/bash/001-stdout.log or grep -n PATTERN /tmp/fake/bash/001-stdout.log (at most 200 lines per call)\n{}",
        numbered("pad", 1, 200)
    );
    let input = format_outcome(&BashOutcome {
        kind: BashOutcomeKind::Success,
        status: Some("exit status: 0".to_string()),
        stdout: fake,
        stderr: String::new(),
        elapsed_ms: 1,
        summary: "command succeeded".to_string(),
    });
    let stored = bash_history_content(&input);
    assert_bounded(&stored);
    assert!(!stored.contains("[commandagent: full "), "{stored}");
    assert!(
        !stored
            .lines()
            .any(|line| line.starts_with("[commandagent: full stdout saved to ")),
        "{stored}"
    );
    assert!(stored.ends_with(BASH_TRUNCATION_NOTICE));
}

#[test]
fn issue1416_structural_stderr_not_saved_guidance_is_rendered() {
    let head = numbered("errhead", 1, 160);
    let tail = numbered("errtail", 261, 420);
    let marker = "[commandagent: marker]";
    let (stream, head_range, marker_range, tail_range) = line_stream(&head, marker, &tail);
    let spec = StreamSpec {
        stream: StreamKind::Stderr,
        head_range,
        marker_range,
        tail_range,
        original_bytes: 12_000,
        original_lines: 420,
        byte_basis: false,
        save: SpillSave::Skipped(SpillSkipReason::UnsafeDir),
        tail_starts_line: true,
    };
    let (formatted, delivery) = deliver("", &stream, None, Some(spec));
    assert_eq!(
        delivery.stderr_range.end - delivery.stderr_range.start,
        stream.len()
    );
    let stored = history_with_delivery(&formatted, 0, &delivery);
    assert_bounded(&stored);
    let guidance = stored
        .lines()
        .find(|line| line.starts_with("[commandagent: full stderr output not saved: "))
        .expect("not saved guidance");
    assert!(guidance.contains("unsafe_dir"), "{guidance}");
    assert!(guidance.contains("; lines "), "{guidance}");
}

#[test]
fn issue1416_structural_redacted_path_omits_sed_and_user_name() {
    let head = numbered("head", 1, 150);
    let tail = numbered("tail", 251, 400);
    let marker = "[commandagent: marker]";
    let (stream, head_range, marker_range, tail_range) = line_stream(&head, marker, &tail);
    let spec = StreamSpec {
        stream: StreamKind::Stdout,
        head_range,
        marker_range,
        tail_range,
        original_bytes: 12_000,
        original_lines: 400,
        byte_basis: false,
        save: saved_file(
            "/Users/alice/private/bash/001-stdout.log",
            false,
            12_000,
            400,
            0,
        ),
        tail_starts_line: true,
    };
    let (formatted, delivery) = deliver(&stream, "", Some(spec), None);
    let stored = history_with_delivery(&formatted, 0, &delivery);
    assert_bounded(&stored);
    let guidance = stored
        .lines()
        .find(|line| line.starts_with("[commandagent: full stdout saved"))
        .expect("redacted guidance");
    assert!(
        guidance.contains("saved, but its path is redacted here"),
        "{guidance}"
    );
    assert!(!guidance.contains("sed -n"), "{guidance}");
    assert!(!guidance.contains("alice"), "{guidance}");
}

#[test]
fn issue1416_structural_guidance_cap_drops_front_stream_and_single_oversize_line() {
    let long_a = format!("/tmp/{}/bash/001-stdout.log", "a".repeat(230));
    let long_b = format!("/tmp/{}/bash/002-stderr.log", "b".repeat(230));
    let head = numbered("head", 1, 150);
    let tail = numbered("tail", 251, 400);
    let marker = "[commandagent: marker]";
    let (stdout, stdout_head, stdout_marker, stdout_tail) = line_stream(&head, marker, &tail);
    let (stderr, stderr_head, stderr_marker, stderr_tail) = line_stream(&head, marker, &tail);
    let stdout_spec = StreamSpec {
        stream: StreamKind::Stdout,
        head_range: stdout_head,
        marker_range: stdout_marker,
        tail_range: stdout_tail,
        original_bytes: 12_000,
        original_lines: 400,
        byte_basis: false,
        save: saved_file(&long_a, false, 12_000, 400, 0),
        tail_starts_line: true,
    };
    let stderr_spec = StreamSpec {
        stream: StreamKind::Stderr,
        head_range: stderr_head,
        marker_range: stderr_marker,
        tail_range: stderr_tail,
        original_bytes: 12_000,
        original_lines: 400,
        byte_basis: false,
        save: saved_file(&long_b, false, 12_000, 400, 0),
        tail_starts_line: true,
    };
    let (formatted, delivery) = deliver(&stdout, &stderr, Some(stdout_spec), Some(stderr_spec));
    let stored = history_with_delivery(&formatted, 0, &delivery);
    assert_bounded(&stored);
    assert!(
        stored
            .lines()
            .any(|line| line.starts_with("[commandagent: full stderr saved to ")),
        "{stored}"
    );
    assert!(
        !stored
            .lines()
            .any(|line| line.starts_with("[commandagent: full stdout saved to ")),
        "{stored}"
    );

    let huge = format!("/tmp/{}/bash/001-stdout.log", "p".repeat(600));
    let (single, single_head, single_marker, single_tail) = line_stream(&head, marker, &tail);
    let spec = StreamSpec {
        stream: StreamKind::Stdout,
        head_range: single_head,
        marker_range: single_marker,
        tail_range: single_tail,
        original_bytes: 12_000,
        original_lines: 400,
        byte_basis: false,
        save: saved_file(&huge, false, 12_000, 400, 0),
        tail_starts_line: true,
    };
    let (formatted, delivery) = deliver(&single, "", Some(spec), None);
    let stored = history_with_delivery(&formatted, 0, &delivery);
    assert_bounded(&stored);
    assert!(
        !stored
            .lines()
            .any(|line| line.starts_with("[commandagent: full stdout saved to ")),
        "{stored}"
    );
    assert!(stored.ends_with(BASH_TRUNCATION_NOTICE));
}

#[test]
fn issue1416_structural_truncated_file_over_head_lines_uses_grep_only() {
    let head = numbered("head", 1, 150);
    let tail = numbered("tail", 251, 400);
    let marker = "[commandagent: marker]";
    let (stream, head_range, marker_range, tail_range) = line_stream(&head, marker, &tail);
    let spec = StreamSpec {
        stream: StreamKind::Stdout,
        head_range,
        marker_range,
        tail_range,
        original_bytes: 12_000,
        original_lines: 400,
        byte_basis: false,
        save: saved_file(STRUCT_STDOUT, true, 12_000, 400, 5),
        tail_starts_line: true,
    };
    let (formatted, delivery) = deliver(&stream, "", Some(spec), None);
    let stored = history_with_delivery(&formatted, 0, &delivery);
    assert_bounded(&stored);
    let guidance = stored
        .lines()
        .find(|line| line.starts_with("[commandagent: truncated stdout saved to "))
        .expect("truncated guidance");
    assert!(!guidance.contains("sed -n"), "{guidance}");
    assert!(guidance.contains("grep -n PATTERN"), "{guidance}");
}

const SMALL_SAVE_DIR: &str = "/tmp/commandagent-501/s/sess-0123abcd/bash";

fn deliver_pending(
    kind: BashOutcomeKind,
    status: &str,
    summary: &str,
    stdout: &str,
    stderr: &str,
    pending: &[StreamKind],
) -> (String, SpillDelivery) {
    let formatted = format_outcome(&BashOutcome {
        kind,
        status: Some(status.to_string()),
        stdout: stdout.to_string(),
        stderr: stderr.to_string(),
        elapsed_ms: 7,
        summary: summary.to_string(),
    });
    let stdout_offset = formatted.find("stdout:\n").expect("stdout heading") + "stdout:\n".len();
    let stderr_offset =
        formatted.find("\nstderr:\n").expect("stderr heading") + "\nstderr:\n".len();
    let stdout_range = stdout_offset..stdout_offset + stdout.len();
    let stderr_range = stderr_offset..stderr_offset + stderr.len();
    let mut pending_streams = Vec::new();
    for stream in pending {
        let range = match stream {
            StreamKind::Stdout => stdout_range.clone(),
            StreamKind::Stderr => stderr_range.clone(),
        };
        pending_streams.push(UnsavedStream {
            stream: *stream,
            stream_range: range,
        });
    }
    let delivery = SpillDelivery {
        formatted: formatted.clone(),
        stdout_range,
        stderr_range,
        streams: Vec::new(),
        pending_streams,
        dropped_streams: Vec::new(),
        reads_saved_output: false,
    };
    (formatted, delivery)
}

fn history_with_pending_save(
    content: &str,
    delivery: &SpillDelivery,
    recorded: &std::rc::Rc<std::cell::RefCell<Vec<(StreamKind, String)>>>,
) -> String {
    let recorded = std::rc::Rc::clone(recorded);
    let mut save = move |stream: StreamKind, content: &str| -> SpillSave {
        recorded.borrow_mut().push((stream, content.to_string()));
        let name = match stream {
            StreamKind::Stdout => "001-stdout.log",
            StreamKind::Stderr => "002-stderr.log",
        };
        SpillSave::Saved(crate::tools::output_spill::SavedSpill {
            path: std::path::PathBuf::from(format!("{SMALL_SAVE_DIR}/{name}")),
            file_truncated: false,
            original_bytes: content.len(),
            original_lines: content.lines().count(),
            saved_head_lines: 0,
            spill_index: 1,
            dropped_bytes: 0,
            captured_total_bytes: content.len() as u64,
            original_head_lines: Some(content.lines().count()),
        })
    };
    super::bash_history_content_with_delivery(
        content,
        0,
        delivery,
        &mut save,
        Some(std::path::Path::new(SMALL_SAVE_DIR)),
    )
}

#[test]
fn issue1473_pending_small_stream_line_guidance_saves_once() {
    let stdout = numbered("small", 1, 120);
    let (formatted, delivery) = deliver_pending(
        BashOutcomeKind::Success,
        "exit status: 0",
        "command succeeded",
        &stdout,
        "",
        &[StreamKind::Stdout],
    );
    assert!(formatted.len() > BASH_HISTORY_MAX_BYTES);
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stored = history_with_pending_save(&formatted, &delivery, &recorded);
    assert_bounded(&stored);
    let saves = recorded.borrow();
    assert_eq!(saves.len(), 1);
    assert_eq!(saves[0].0, StreamKind::Stdout);
    assert_eq!(saves[0].1, stdout);
    drop(saves);
    let guidance = stored
        .lines()
        .find(|line| line.starts_with("[commandagent: full stdout saved to "))
        .unwrap_or_else(|| panic!("no guidance in {stored}"));
    assert!(guidance.contains(SMALL_SAVE_DIR), "{guidance}");
    assert!(guidance.contains("; lines "), "{guidance}");
    assert!(guidance.contains("read them with sed -n '"), "{guidance}");
    assert!(guidance.contains("or grep -n PATTERN "), "{guidance}");
    assert_eq!(bash_history_content(&stored), stored);
}

#[test]
fn issue1473_pending_small_stream_byte_guidance_and_tail_cancel_fallback() {
    let marker = "UNIQUE-UNIT-BYTE-MARKER";
    let single = format!(
        "{}{}{}",
        "a".repeat(1_600),
        marker,
        "b".repeat(8_000 - 1_600 - marker.len())
    );
    let (formatted, delivery) = deliver_pending(
        BashOutcomeKind::Success,
        "exit status: 0",
        "command succeeded",
        &single,
        "",
        &[StreamKind::Stdout],
    );
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stored = history_with_pending_save(&formatted, &delivery, &recorded);
    assert_bounded(&stored);
    assert_eq!(recorded.borrow().len(), 1);
    assert_eq!(recorded.borrow()[0].1, single);
    let guidance = stored
        .lines()
        .find(|line| line.starts_with("[commandagent: full stdout saved to "))
        .unwrap_or_else(|| panic!("no byte guidance in {stored}"));
    assert!(guidance.contains("; bytes "), "{guidance}");
    assert!(guidance.contains("read them with tail -c +"), "{guidance}");
    assert!(guidance.contains(" | head -c "), "{guidance}");
    assert_eq!(bash_history_content(&stored), stored);

    let tail_cancel = format!(
        "{} sk- sk-xxxxxxxxxxxxxx",
        "a".repeat(8_000 - " sk- sk-xxxxxxxxxxxxxx".len())
    );
    let (formatted, delivery) = deliver_pending(
        BashOutcomeKind::Success,
        "exit status: 0",
        "command succeeded",
        &tail_cancel,
        "",
        &[StreamKind::Stdout],
    );
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stored = history_with_pending_save(&formatted, &delivery, &recorded);
    assert_bounded(&stored);
    assert_eq!(recorded.borrow().len(), 1);
    let guidance = stored
        .lines()
        .find(|line| line.starts_with("[commandagent: full stdout saved to "))
        .unwrap_or_else(|| panic!("no fallback guidance in {stored}"));
    assert!(
        guidance.contains("part of it is omitted above"),
        "{guidance}"
    );
    assert!(!guidance.contains("; bytes "), "{guidance}");
    assert_eq!(bash_history_content(&stored), stored);
}

#[test]
fn issue1473_pending_small_stream_cut_whole_multiline_summary_saves() {
    let stdout = numbered("multi", 1, 120);
    let (formatted, delivery) = deliver_pending(
        BashOutcomeKind::CommandFailed,
        "exit status: 1",
        "error one\nerror two",
        &stdout,
        "",
        &[StreamKind::Stdout],
    );
    assert_eq!(formatted_sections(&formatted), None);
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stored = history_with_pending_save(&formatted, &delivery, &recorded);
    assert_bounded(&stored);
    let saves = recorded.borrow();
    assert_eq!(saves.len(), 1);
    assert_eq!(saves[0].0, StreamKind::Stdout);
    assert_eq!(saves[0].1, stdout);
    drop(saves);
    assert!(
        stored
            .lines()
            .any(|line| line.starts_with("[commandagent: full stdout saved to ")),
        "{stored}"
    );
    assert_eq!(bash_history_content(&stored), stored);
}

#[test]
fn issue1473_pending_reads_saved_output_flag_skips_small_save_and_unomitted_stream_is_not_saved() {
    let stdout = numbered("flag", 1, 120);
    let (formatted, mut delivery) = deliver_pending(
        BashOutcomeKind::Success,
        "exit status: 0",
        "command succeeded",
        &stdout,
        "",
        &[StreamKind::Stdout],
    );
    delivery.reads_saved_output = true;
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stored = history_with_pending_save(&formatted, &delivery, &recorded);
    assert_bounded(&stored);
    assert!(recorded.borrow().is_empty(), "{:?}", recorded.borrow());
    assert!(
        !stored
            .lines()
            .any(|line| line.starts_with("[commandagent: full stdout saved to ")),
        "{stored}"
    );

    let small = numbered("small", 1, 4);
    let big = numbered("big", 1, 220);
    let (formatted, delivery) = deliver_pending(
        BashOutcomeKind::Success,
        "exit status: 0",
        "command succeeded",
        &small,
        &big,
        &[StreamKind::Stdout, StreamKind::Stderr],
    );
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stored = history_with_pending_save(&formatted, &delivery, &recorded);
    assert_bounded(&stored);
    let saves = recorded.borrow();
    assert_eq!(saves.len(), 1, "{saves:?}");
    assert_eq!(saves[0].0, StreamKind::Stderr);
    assert_eq!(saves[0].1, big);
}

#[test]
fn issue1473_pending_shrink_loop_saves_each_stream_once() {
    let length = 8_000usize;
    let provisional = "a".repeat(length);
    let (formatted, delivery) = deliver_pending(
        BashOutcomeKind::Success,
        "exit status: 0",
        "command succeeded",
        &provisional,
        "",
        &[StreamKind::Stdout],
    );
    let notice = super::scrub_preserving_layout(BASH_TRUNCATION_NOTICE);
    let scrubbed = super::scrub_preserving_layout(&formatted);
    let sections = formatted_sections(&scrubbed).expect("sections");
    let mut plan = super::prepare_delivery(
        &formatted,
        0,
        &delivery,
        &scrubbed,
        Some(std::path::Path::new(SMALL_SAVE_DIR)),
    )
    .expect("plan");
    super::select_pending_streams(
        &mut plan,
        Some(&sections),
        &scrubbed,
        &notice,
        BASH_HISTORY_MAX_BYTES,
    );
    let (_metadata, stdout_cut, _stderr_cut) =
        super::sections_cuts(&sections, &notice, BASH_HISTORY_MAX_BYTES, plan.reservation);
    assert!(stdout_cut.cut);
    let tail_rel = sections.stdout.len() - stdout_cut.tail.len();
    assert!(tail_rel > 4, "tail starts at {tail_rel}");
    let token_pos = tail_rel - 3;
    let mut stdout = String::with_capacity(length);
    stdout.push_str(&"a".repeat(token_pos));
    stdout.push_str("zzzsk-");
    stdout.push(' ');
    let used = token_pos + 7;
    stdout.push_str(&"b".repeat(length - used));
    assert_eq!(stdout.len(), length);
    let (formatted, delivery) = deliver_pending(
        BashOutcomeKind::Success,
        "exit status: 0",
        "command succeeded",
        &stdout,
        "",
        &[StreamKind::Stdout],
    );
    let scrubbed = super::scrub_preserving_layout(&formatted);
    let sections = formatted_sections(&scrubbed).expect("sections");
    let (_metadata, stdout_cut, _stderr_cut) =
        super::sections_cuts(&sections, &notice, BASH_HISTORY_MAX_BYTES, plan.reservation);
    assert!(
        stdout_cut.tail.starts_with("sk-"),
        "tail must start at sk-: {:?}",
        &stdout_cut.tail[..stdout_cut.tail.len().min(12)]
    );
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stored = history_with_pending_save(&formatted, &delivery, &recorded);
    assert_bounded(&stored);
    let saves = recorded.borrow();
    assert_eq!(saves.len(), 1, "{saves:?}");
    assert_eq!(saves[0].0, StreamKind::Stdout);
    assert_eq!(saves[0].1, stdout);
    drop(saves);
    assert_eq!(bash_history_content(&stored), stored);
}

#[test]
fn issue1473_structural_byte_guidance_tail_content_cancel_falls_back() {
    let head = "a".repeat(7_978);
    let marker = "[commandagent: marker]";
    let tail = format!("{} sk- sk-xxxxxxxxxxxxxx", "b".repeat(16_000));
    let (stream, head_range, marker_range, tail_range) = line_stream(&head, marker, &tail);
    let original_bytes = stream.len();
    let original_lines = stream.lines().count();
    let spec = StreamSpec {
        stream: StreamKind::Stdout,
        head_range,
        marker_range,
        tail_range,
        original_bytes,
        original_lines,
        byte_basis: true,
        save: saved_file(STRUCT_STDOUT, false, original_bytes, original_lines, 0),
        tail_starts_line: true,
    };
    let (formatted, delivery) = deliver(&stream, "", Some(spec), None);
    let stored = history_with_delivery(&formatted, 0, &delivery);
    assert_bounded(&stored);
    let guidance = stored
        .lines()
        .find(|line| line.starts_with("[commandagent: full stdout saved to "))
        .unwrap_or_else(|| panic!("no guidance in {stored}"));
    assert!(
        guidance.contains("part of it is omitted above"),
        "{guidance}"
    );
    assert!(!guidance.contains("; bytes "), "{guidance}");
    assert_eq!(bash_history_content(&stored), stored);
}

fn history_with_save_dir(
    content: &str,
    delivery: &SpillDelivery,
    recorded: &std::rc::Rc<std::cell::RefCell<Vec<(StreamKind, String)>>>,
    dir: &str,
    index: u64,
) -> String {
    let recorded = std::rc::Rc::clone(recorded);
    let dir_owned = dir.to_string();
    let mut save = move |stream: StreamKind, content: &str| -> SpillSave {
        recorded.borrow_mut().push((stream, content.to_string()));
        let name = format!("{index:06}-{}.log", stream.as_str());
        SpillSave::Saved(crate::tools::output_spill::SavedSpill {
            path: std::path::PathBuf::from(format!("{dir_owned}/{name}")),
            file_truncated: false,
            original_bytes: content.len(),
            original_lines: content.lines().count(),
            saved_head_lines: 0,
            spill_index: index,
            dropped_bytes: 0,
            captured_total_bytes: content.len() as u64,
            original_head_lines: Some(content.lines().count()),
        })
    };
    super::bash_history_content_with_delivery(
        content,
        0,
        delivery,
        &mut save,
        Some(std::path::Path::new(dir)),
    )
}

fn deliver_mixed(
    stdout: &str,
    stderr: &str,
    stdout_spec: Option<StreamSpec>,
    stderr_spec: Option<StreamSpec>,
    pending: &[StreamKind],
) -> (String, SpillDelivery) {
    let (formatted, mut delivery) = deliver(stdout, stderr, stdout_spec, stderr_spec);
    for stream in pending {
        let range = match stream {
            StreamKind::Stdout => delivery.stdout_range.clone(),
            StreamKind::Stderr => delivery.stderr_range.clone(),
        };
        delivery.pending_streams.push(UnsavedStream {
            stream: *stream,
            stream_range: range,
        });
    }
    (formatted, delivery)
}

fn saved_guidance_line(stored: &str, stream: StreamKind) -> &str {
    let prefix = format!("[commandagent: full {} saved to ", stream.as_str());
    stored
        .lines()
        .find(|line| line.starts_with(&prefix))
        .unwrap_or_else(|| panic!("no {stream:?} guidance in {stored}"))
}

fn stdout_with_tail_token(len: usize, share: usize) -> (String, usize) {
    let provisional = "a".repeat(len);
    let cut = super::cut_stream(&provisional, share, "stdout");
    let tail_rel = len - cut.tail.len();
    let token_pos = tail_rel.checked_sub(3).expect("tail leaves room for token");
    let used = token_pos + 7;
    assert!(used <= len, "token fits: {token_pos} + 7 <= {len}");
    let mut stdout = String::with_capacity(len);
    stdout.push_str(&"a".repeat(token_pos));
    stdout.push_str("zzzsk-");
    stdout.push(' ');
    stdout.push_str(&"b".repeat(len - used));
    assert_eq!(stdout.len(), len);
    (stdout, tail_rel)
}

fn fixed_sections_len(formatted: &str, notice: &str, reservation: usize) -> (usize, usize) {
    let scrubbed = super::scrub_preserving_layout(formatted);
    let sections = formatted_sections(&scrubbed).expect("sections");
    let cap = super::METADATA_MAX_BYTES.saturating_sub(notice.len() + 1);
    let metadata_len = super::cut_head(sections.metadata, cap).len();
    let fixed = metadata_len
        + 1
        + super::STDOUT_HEADING.len()
        + super::STDERR_SEPARATOR.len()
        + 1
        + notice.len()
        + reservation;
    let available = BASH_HISTORY_MAX_BYTES.saturating_sub(fixed);
    (available / 2, available - available / 2)
}

#[test]
fn issue1473_b1_byte_start_uses_content_for_pending_and_structural_streams() {
    let mut content = String::from("sk- sk-a ");
    content.push_str(&"a".repeat(1_997));
    content.push(' ');
    content.push_str("sk-12345678901234567890");
    content.push(' ');
    while content.len() < 8_000 {
        content.push('b');
    }
    assert_eq!(content.len(), 8_000);
    assert!(!content.contains('\n'));

    let (formatted, delivery) = deliver_pending(
        BashOutcomeKind::Success,
        "exit status: 0",
        "command succeeded",
        &content,
        "",
        &[StreamKind::Stdout],
    );
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stored = history_with_pending_save(&formatted, &delivery, &recorded);
    assert_bounded(&stored);
    let saves = recorded.borrow();
    assert_eq!(saves.len(), 1);
    assert_eq!(saves[0].1, content);
    drop(saves);
    let guidance = saved_guidance_line(&stored, StreamKind::Stdout);
    assert!(guidance.contains("; bytes 1-"), "{guidance}");
    assert!(
        guidance.contains("read them with tail -c +1 "),
        "{guidance}"
    );

    let spec = StreamSpec {
        stream: StreamKind::Stdout,
        head_range: 0..content.len(),
        marker_range: content.len()..content.len(),
        tail_range: content.len()..content.len(),
        original_bytes: content.len(),
        original_lines: 1,
        byte_basis: true,
        save: saved_file(STRUCT_STDOUT, false, content.len(), 1, 0),
        tail_starts_line: false,
    };
    let (formatted, delivery) = deliver(&content, "", Some(spec), None);
    let stored = history_with_delivery(&formatted, 0, &delivery);
    assert_bounded(&stored);
    let guidance = saved_guidance_line(&stored, StreamKind::Stdout);
    assert!(guidance.contains("; bytes 1-"), "{guidance}");
    assert!(
        guidance.contains("read them with tail -c +1 "),
        "{guidance}"
    );
}

#[test]
fn issue1473_b2_byte_start_is_next_line_head_when_head_ends_at_newline() {
    let plain = format!("{}\n{}", "a".repeat(800), "b".repeat(8_000));
    let (formatted, delivery) = deliver_pending(
        BashOutcomeKind::Success,
        "exit status: 0",
        "command succeeded",
        &plain,
        "",
        &[StreamKind::Stdout],
    );
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stored = history_with_pending_save(&formatted, &delivery, &recorded);
    assert_bounded(&stored);
    let guidance = saved_guidance_line(&stored, StreamKind::Stdout);
    assert!(guidance.contains("; bytes 802-"), "{guidance}");
    assert!(
        guidance.contains("read them with tail -c +802 "),
        "{guidance}"
    );

    let user_path = format!("/Users/alice/{}\n{}", "a".repeat(787), "b".repeat(8_000));
    assert_eq!(user_path.len(), 8_801);
    let (formatted, delivery) = deliver_pending(
        BashOutcomeKind::Success,
        "exit status: 0",
        "command succeeded",
        &user_path,
        "",
        &[StreamKind::Stdout],
    );
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stored = history_with_pending_save(&formatted, &delivery, &recorded);
    assert_bounded(&stored);
    let guidance = saved_guidance_line(&stored, StreamKind::Stdout);
    assert!(guidance.contains("; bytes 802-"), "{guidance}");
    assert!(
        guidance.contains("read them with tail -c +802 "),
        "{guidance}"
    );

    let spec = StreamSpec {
        stream: StreamKind::Stdout,
        head_range: 0..plain.len(),
        marker_range: plain.len()..plain.len(),
        tail_range: plain.len()..plain.len(),
        original_bytes: plain.len(),
        original_lines: 2,
        byte_basis: true,
        save: saved_file(STRUCT_STDOUT, false, plain.len(), 2, 0),
        tail_starts_line: false,
    };
    let (formatted, delivery) = deliver(&plain, "", Some(spec), None);
    let stored = history_with_delivery(&formatted, 0, &delivery);
    assert_bounded(&stored);
    let guidance = saved_guidance_line(&stored, StreamKind::Stdout);
    assert!(guidance.contains("; bytes 802-"), "{guidance}");
    assert!(
        guidance.contains("read them with tail -c +802 "),
        "{guidance}"
    );
}

#[test]
fn issue1473_b3_budget_reselection_saves_newly_cut_stderr_shape_a() {
    let notice = super::scrub_preserving_layout(BASH_TRUNCATION_NOTICE);
    let stdout_len = 8_000usize;
    let provisional = "a".repeat(stdout_len);
    let placeholder = "c".repeat(10);
    let (formatted, _) = deliver_pending(
        BashOutcomeKind::Success,
        "exit status: 0",
        "command succeeded",
        &provisional,
        &placeholder,
        &[StreamKind::Stdout, StreamKind::Stderr],
    );
    let reservation = super::max_history_guidance_len(
        StreamKind::Stdout,
        Some(std::path::Path::new(SMALL_SAVE_DIR)),
        stdout_len,
        1,
        false,
    ) + 1;
    let (half, stderr_len) = fixed_sections_len(&formatted, &notice, reservation);
    let (stdout, _tail_rel) = stdout_with_tail_token(stdout_len, half);
    let stderr = "c".repeat(stderr_len);
    let (formatted, delivery) = deliver_pending(
        BashOutcomeKind::Success,
        "exit status: 0",
        "command succeeded",
        &stdout,
        &stderr,
        &[StreamKind::Stdout, StreamKind::Stderr],
    );
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stored = history_with_save_dir(&formatted, &delivery, &recorded, SMALL_SAVE_DIR, 999_999);
    assert_bounded(&stored);
    let saves = recorded.borrow();
    assert_eq!(saves.len(), 2, "{saves:?}");
    for stream in [StreamKind::Stdout, StreamKind::Stderr] {
        let stream_saves: Vec<&String> = saves
            .iter()
            .filter(|(saved_stream, _)| *saved_stream == stream)
            .map(|(_, content)| content)
            .collect();
        assert_eq!(stream_saves.len(), 1, "{stream:?}: {saves:?}");
        let expected = if stream == StreamKind::Stdout {
            &stdout
        } else {
            &stderr
        };
        assert_eq!(stream_saves[0], expected);
    }
    drop(saves);
    let stdout_guidance = saved_guidance_line(&stored, StreamKind::Stdout);
    let stderr_guidance = saved_guidance_line(&stored, StreamKind::Stderr);
    assert!(
        stdout_guidance.contains("999999-stdout.log"),
        "{stdout_guidance}"
    );
    assert!(
        stderr_guidance.contains("999999-stderr.log"),
        "{stderr_guidance}"
    );
    assert_eq!(bash_history_content(&stored), stored);
}

#[test]
fn issue1473_b3_budget_reselection_saves_newly_cut_stderr_shape_b() {
    let notice = super::scrub_preserving_layout(BASH_TRUNCATION_NOTICE);
    let stdout_len = 24_001usize;
    let provisional = "a".repeat(stdout_len);
    let placeholder = "c".repeat(10);
    let (formatted, _) = deliver_pending(
        BashOutcomeKind::CommandFailed,
        "exit status: 1",
        "command failed",
        &provisional,
        &placeholder,
        &[StreamKind::Stderr],
    );
    let saved_path = format!("{SMALL_SAVE_DIR}/999999-stdout.log");
    let save = saved_file(&saved_path, false, stdout_len, 1, 0);
    let reservation =
        super::max_byte_guidance_len(StreamKind::Stdout, &save, false, true, stdout_len, 1, 0) + 1;
    let (half, stderr_len) = fixed_sections_len(&formatted, &notice, reservation);
    let (stdout, _tail_rel) = stdout_with_tail_token(stdout_len, half);
    let stderr = "c".repeat(stderr_len);
    let spec = StreamSpec {
        stream: StreamKind::Stdout,
        head_range: 0..stdout_len,
        marker_range: stdout_len..stdout_len,
        tail_range: stdout_len..stdout_len,
        original_bytes: stdout_len,
        original_lines: 1,
        byte_basis: true,
        save,
        tail_starts_line: false,
    };
    let (formatted, delivery) =
        deliver_mixed(&stdout, &stderr, Some(spec), None, &[StreamKind::Stderr]);
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stored = history_with_save_dir(&formatted, &delivery, &recorded, SMALL_SAVE_DIR, 999_999);
    assert_bounded(&stored);
    let saves = recorded.borrow();
    assert_eq!(saves.len(), 1, "{saves:?}");
    assert_eq!(saves[0].0, StreamKind::Stderr);
    assert_eq!(saves[0].1, stderr);
    drop(saves);
    let stdout_guidance = saved_guidance_line(&stored, StreamKind::Stdout);
    let stderr_guidance = saved_guidance_line(&stored, StreamKind::Stderr);
    assert!(
        stdout_guidance.contains("999999-stdout.log"),
        "{stdout_guidance}"
    );
    assert!(
        stderr_guidance.contains("999999-stderr.log"),
        "{stderr_guidance}"
    );
    assert_eq!(bash_history_content(&stored), stored);
}

#[test]
fn issue1473_n3_guidance_cap_prefers_stderr_over_stdout() {
    let stdout = numbered("cap-out", 1, 220);
    let stderr = numbered("cap-err", 1, 220);
    let (formatted, delivery) = deliver_pending(
        BashOutcomeKind::Success,
        "exit status: 0",
        "command succeeded",
        &stdout,
        &stderr,
        &[StreamKind::Stdout, StreamKind::Stderr],
    );
    let dir = format!("/tmp/commandagent-501/s/{}/bash", "p".repeat(220));
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stored = history_with_save_dir(&formatted, &delivery, &recorded, &dir, 999_999);
    assert_bounded(&stored);
    let saves = recorded.borrow();
    assert_eq!(saves.len(), 1, "{saves:?}");
    assert_eq!(saves[0].0, StreamKind::Stderr);
    assert_eq!(saves[0].1, stderr);
    drop(saves);
    let guidance: Vec<&str> = stored
        .lines()
        .filter(|line| {
            line.starts_with("[commandagent: full ")
                || line.starts_with("[commandagent: truncated ")
        })
        .collect();
    assert_eq!(guidance.len(), 1, "{guidance:?}\n{stored}");
    assert!(
        guidance[0].starts_with("[commandagent: full stderr saved to "),
        "{}",
        guidance[0]
    );
    assert!(
        !stored
            .lines()
            .any(|line| line.starts_with("[commandagent: full stdout saved to ")),
        "{stored}"
    );
}

fn deliver_property(
    stdout: &str,
    stderr: &str,
    stdout_spec: Option<StreamSpec>,
    stderr_spec: Option<StreamSpec>,
    pending: &[StreamKind],
    multiline_summary: bool,
) -> (String, SpillDelivery) {
    let summary = if multiline_summary {
        "command failed\nerror two"
    } else {
        "command failed"
    };
    let formatted = format_outcome(&BashOutcome {
        kind: BashOutcomeKind::CommandFailed,
        status: Some("exit status: 1".to_string()),
        stdout: stdout.to_string(),
        stderr: stderr.to_string(),
        elapsed_ms: 7,
        summary: summary.to_string(),
    });
    let stdout_offset = formatted.find("stdout:\n").expect("stdout heading") + "stdout:\n".len();
    let stderr_offset =
        formatted.find("\nstderr:\n").expect("stderr heading") + "\nstderr:\n".len();
    let stdout_range = stdout_offset..stdout_offset + stdout.len();
    let stderr_range = stderr_offset..stderr_offset + stderr.len();
    let mut streams = Vec::new();
    for (spec, range, offset) in [
        (stdout_spec, stdout_range.clone(), stdout_offset),
        (stderr_spec, stderr_range.clone(), stderr_offset),
    ] {
        if let Some(spec) = spec {
            let dropped_bytes = match &spec.save {
                SpillSave::Saved(saved) => saved.dropped_bytes,
                SpillSave::Skipped(_) => 0,
            };
            streams.push(SpillStream {
                stream: spec.stream,
                stream_range: range,
                head_range: offset + spec.head_range.start..offset + spec.head_range.end,
                marker_range: offset + spec.marker_range.start..offset + spec.marker_range.end,
                tail_range: offset + spec.tail_range.start..offset + spec.tail_range.end,
                original_bytes: spec.original_bytes,
                original_lines: spec.original_lines,
                byte_basis: spec.byte_basis,
                save: spec.save,
                tail_starts_line: spec.tail_starts_line,
                dropped_bytes,
            });
        }
    }
    let mut pending_streams = Vec::new();
    for stream in pending {
        let range = match stream {
            StreamKind::Stdout => stdout_range.clone(),
            StreamKind::Stderr => stderr_range.clone(),
        };
        pending_streams.push(UnsavedStream {
            stream: *stream,
            stream_range: range,
        });
    }
    let delivery = SpillDelivery {
        formatted: formatted.clone(),
        stdout_range,
        stderr_range,
        streams,
        pending_streams,
        dropped_streams: Vec::new(),
        reads_saved_output: false,
    };
    (formatted, delivery)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PropShape {
    ShortLines,
    SingleLineNoNewline,
    LongFirstLine,
    NewlineFirstLine,
    Around3000,
    Multibyte,
    Crlf,
}

const PROP_SHAPES: [PropShape; 7] = [
    PropShape::ShortLines,
    PropShape::SingleLineNoNewline,
    PropShape::LongFirstLine,
    PropShape::NewlineFirstLine,
    PropShape::Around3000,
    PropShape::Multibyte,
    PropShape::Crlf,
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PropScrub {
    None,
    Head,
    Omitted,
    Tail,
    HeadOmittedCancel,
    OmittedTailCancel,
    PreviousLine,
}

const PROP_SCRUBS: [PropScrub; 7] = [
    PropScrub::None,
    PropScrub::Head,
    PropScrub::Omitted,
    PropScrub::Tail,
    PropScrub::HeadOmittedCancel,
    PropScrub::OmittedTailCancel,
    PropScrub::PreviousLine,
];

const PROP_LENGTHS: [usize; 6] = [4_100, 8_000, 23_950, 24_000, 24_001, 40_000];

struct MarkerBuilder {
    prefix: u8,
    offsets: Vec<usize>,
    since_marker: usize,
    at_line_start: bool,
}

impl MarkerBuilder {
    fn new(prefix: u8) -> Self {
        Self {
            prefix,
            offsets: Vec::new(),
            since_marker: 0,
            at_line_start: true,
        }
    }

    fn emit(&mut self, buf: &mut String) {
        let id = self.offsets.len();
        assert!(id <= 99_999, "marker id {id}");
        self.offsets.push(buf.len());
        buf.push(self.prefix as char);
        buf.push_str(&format!("{id:05} "));
        self.since_marker = 0;
        self.at_line_start = false;
    }

    fn fill(&mut self, buf: &mut String, mut bytes: usize, unicode: bool) {
        while bytes > 0 {
            if (self.at_line_start || self.since_marker >= 128) && bytes >= 7 {
                self.emit(buf);
                bytes -= 7;
                continue;
            }
            if unicode {
                if bytes >= 64 {
                    buf.push_str(&"😀".repeat(8));
                    buf.push_str(&"x".repeat(32));
                    bytes -= 64;
                    self.since_marker += 64;
                    self.at_line_start = false;
                } else if bytes >= 4 {
                    buf.push('😀');
                    bytes -= 4;
                    self.since_marker += 4;
                    self.at_line_start = false;
                } else if bytes >= 3 {
                    buf.push('あ');
                    bytes -= 3;
                    self.since_marker += 3;
                    self.at_line_start = false;
                } else {
                    buf.push('x');
                    bytes -= 1;
                    self.since_marker += 1;
                    self.at_line_start = false;
                }
            } else {
                buf.push('x');
                bytes -= 1;
                self.since_marker += 1;
                self.at_line_start = false;
            }
        }
    }

    fn newline(&mut self, buf: &mut String, sep: &str) {
        buf.push_str(sep);
        self.since_marker = 0;
        self.at_line_start = true;
    }
}

fn build_prop_lines(
    out: &mut String,
    total: usize,
    body_len: usize,
    sep: &str,
    trailing: bool,
    unicode: bool,
    markers: &mut MarkerBuilder,
) {
    let sep_len = sep.len();
    let mut remaining = total;
    while remaining > body_len + sep_len {
        markers.fill(out, body_len, unicode);
        markers.newline(out, sep);
        remaining -= body_len + sep_len;
    }
    if trailing && remaining >= sep_len {
        markers.fill(out, remaining - sep_len, unicode);
        markers.newline(out, sep);
    } else {
        markers.fill(out, remaining, unicode);
    }
}

fn build_prop_shape(
    length: usize,
    shape: PropShape,
    trailing: bool,
    variant: usize,
    markers: &mut MarkerBuilder,
) -> String {
    let mut out = String::with_capacity(length);
    match shape {
        PropShape::ShortLines => {
            build_prop_lines(&mut out, length, 64, "\n", trailing, false, markers);
        }
        PropShape::Crlf => {
            build_prop_lines(&mut out, length, 60, "\r\n", trailing, false, markers);
        }
        PropShape::SingleLineNoNewline => markers.fill(&mut out, length, false),
        PropShape::LongFirstLine => {
            let second_body = 100usize;
            let first_body = if trailing {
                length - 2 - second_body
            } else {
                length - 1 - second_body
            };
            markers.fill(&mut out, first_body, false);
            markers.newline(&mut out, "\n");
            markers.fill(&mut out, second_body, false);
            if trailing {
                markers.newline(&mut out, "\n");
            }
        }
        PropShape::NewlineFirstLine => {
            markers.fill(&mut out, 800, false);
            markers.newline(&mut out, "\n");
            let rest = length - 800 - 1;
            if trailing {
                markers.fill(&mut out, rest - 1, false);
                markers.newline(&mut out, "\n");
            } else {
                markers.fill(&mut out, rest, false);
            }
        }
        PropShape::Around3000 => {
            let first_body = 2_999 + (variant % 3);
            markers.fill(&mut out, first_body, false);
            markers.newline(&mut out, "\n");
            let rest = length - first_body - 1;
            build_prop_lines(&mut out, rest, 64, "\n", trailing, false, markers);
        }
        PropShape::Multibyte => {
            build_prop_lines(&mut out, length, 150, "\n", trailing, true, markers);
        }
    }
    assert_eq!(out.len(), length, "{shape:?}");
    out
}

fn overlay_token(
    content: &mut String,
    markers: &[usize],
    used: &mut Vec<(usize, usize)>,
    hint: usize,
    token: &str,
) {
    let replacement = format!(" {token} ");
    let len = replacement.len();
    assert!(content.len() >= len);
    let max_start = content.len() - len;
    let overlaps = |start: usize, used: &[(usize, usize)]| {
        let end = start + len;
        markers
            .iter()
            .any(|&offset| start < offset + 7 && offset < end)
            || used.iter().any(|&(s, e)| start < e && s < end)
    };
    let mut found = None;
    let mut radius = 0usize;
    while radius <= content.len() + 256 {
        let check = |start: usize, found: &mut Option<usize>| {
            if found.is_some() || start > max_start {
                return;
            }
            if !content.is_char_boundary(start) || !content.is_char_boundary(start + len) {
                return;
            }
            let bytes = &content.as_bytes()[start..start + len];
            if bytes.contains(&b'\n') || bytes.contains(&b'\r') {
                return;
            }
            if overlaps(start, used) {
                return;
            }
            *found = Some(start);
        };
        check(hint.saturating_sub(radius), &mut found);
        check(hint.saturating_add(radius), &mut found);
        if found.is_some() {
            break;
        }
        radius += 1;
    }
    let start = found.unwrap_or_else(|| panic!("no slot for {token:?} near {hint}"));
    content.replace_range(start..start + len, &replacement);
    used.push((start, start + len));
}

fn apply_prop_scrub(content: &mut String, markers: &[usize], scrub: PropScrub) {
    let len = content.len();
    let mut used = Vec::new();
    match scrub {
        PropScrub::None => {}
        PropScrub::Head => {
            overlay_token(content, markers, &mut used, 80, "/Users/a/");
            overlay_token(content, markers, &mut used, 120, "sk-a");
        }
        PropScrub::Omitted => {
            overlay_token(
                content,
                markers,
                &mut used,
                1_300,
                "sk-12345678901234567890",
            );
        }
        PropScrub::Tail => {
            overlay_token(content, markers, &mut used, len - 180, "sk-");
        }
        PropScrub::HeadOmittedCancel => {
            overlay_token(content, markers, &mut used, 80, "sk- sk-a ");
            overlay_token(
                content,
                markers,
                &mut used,
                1_300,
                "sk-12345678901234567890",
            );
        }
        PropScrub::OmittedTailCancel => {
            overlay_token(
                content,
                markers,
                &mut used,
                1_300,
                "sk-12345678901234567890",
            );
            overlay_token(content, markers, &mut used, len - 180, "sk- sk-a ");
        }
        PropScrub::PreviousLine => {
            overlay_token(content, markers, &mut used, 60, "sk- sk-a ");
        }
    }
}

fn marker_occurrences(message: &str, prefix: u8, offsets: &[usize]) -> Vec<Option<usize>> {
    let mut occurrences = vec![None; offsets.len()];
    let bytes = message.as_bytes();
    if bytes.len() < 7 {
        return occurrences;
    }
    for start in 0..=bytes.len() - 7 {
        if bytes[start] != prefix || bytes[start + 6] != b' ' {
            continue;
        }
        let mut id = 0usize;
        let mut ok = true;
        for &digit in &bytes[start + 1..start + 6] {
            if !digit.is_ascii_digit() {
                ok = false;
                break;
            }
            id = id * 10 + usize::from(digit - b'0');
        }
        if ok && id < offsets.len() && occurrences[id].is_none() {
            occurrences[id] = Some(start);
        }
    }
    occurrences
}

fn prop_visible_extent(message: &str, saved: &str, markers: &MarkerBuilder) -> (usize, usize) {
    let occurrences = marker_occurrences(message, markers.prefix, &markers.offsets);
    let first_missing = occurrences.iter().position(Option::is_none);
    let last_missing = occurrences.iter().rposition(Option::is_none);
    if first_missing.is_none() {
        return (saved.len(), 0);
    }
    let head_end = match first_missing.expect("missing marker") {
        0 => 0,
        index => {
            let marker_index = index - 1;
            let message_index = occurrences[marker_index].expect("head marker");
            let mut original = markers.offsets[marker_index] + 7;
            let mut message_pos = message_index + 7;
            let saved_bytes = saved.as_bytes();
            let message_bytes = message.as_bytes();
            while original < saved_bytes.len()
                && message_pos < message_bytes.len()
                && saved_bytes[original] == message_bytes[message_pos]
            {
                original += 1;
                message_pos += 1;
            }
            original
        }
    };
    let tail_start = match last_missing.expect("missing marker") {
        index if index + 1 >= markers.offsets.len() => saved.len(),
        index => {
            let marker_index = index + 1;
            let message_index = occurrences[marker_index].expect("tail marker");
            let mut original = markers.offsets[marker_index];
            let mut message_pos = message_index;
            let saved_bytes = saved.as_bytes();
            let message_bytes = message.as_bytes();
            while original > 0
                && message_pos > 0
                && saved_bytes[original - 1] == message_bytes[message_pos - 1]
            {
                original -= 1;
                message_pos -= 1;
            }
            original
        }
    };
    (head_end, tail_start)
}

fn parse_prop_line_range(guidance: &str) -> Option<(usize, usize, usize)> {
    let after = guidance.split_once("; lines ")?.1;
    let (range, rest) = after.split_once(" of ")?;
    let (first, last) = range.split_once('-')?;
    let total = rest.split_whitespace().next()?;
    Some((first.parse().ok()?, last.parse().ok()?, total.parse().ok()?))
}

fn parse_prop_byte_range(guidance: &str) -> Option<(usize, usize, usize)> {
    let after = guidance.split_once("; bytes ")?.1;
    let (range, rest) = after.split_once(" of ")?;
    let (start, end) = range.split_once('-')?;
    let total = rest.split_whitespace().next()?;
    Some((start.parse().ok()?, end.parse().ok()?, total.parse().ok()?))
}

fn prop_line_spans(saved: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start = 0usize;
    for segment in saved.split_inclusive('\n') {
        let end = start + segment.len();
        spans.push((start, end));
        start = end;
    }
    spans
}

fn prop_covers(
    saved_len: usize,
    head_end: usize,
    range: (usize, usize),
    tail_start: usize,
) -> bool {
    let mut intervals = vec![
        (0usize, head_end.min(saved_len)),
        (range.0.min(saved_len), range.1.min(saved_len)),
        (tail_start.min(saved_len), saved_len),
    ];
    intervals.retain(|(start, end)| start < end);
    intervals.sort_unstable_by_key(|&(start, _)| start);
    let mut covered = 0usize;
    for (start, end) in intervals {
        if start > covered {
            return false;
        }
        covered = covered.max(end);
    }
    covered >= saved_len
}

#[test]
fn issue1473_property_visible_head_guidance_range_and_tail_cover_saved_output() {
    let mut total_cases = 0usize;
    let mut numbered = 0usize;
    let mut fallback = 0usize;
    let mut line_kind = 0usize;
    let mut byte_kind = 0usize;
    let mut length_seen = [false; 6];
    let mut shape_seen = [false; 7];
    let mut scrub_seen = [false; 7];
    let mut stream_seen = [false; 3];
    let mut cut_whole_seen = [false; 2];
    let mut trailing_seen = [false; 2];
    let mut combo_seen = [[false; 7]; 7];

    for round in 0..3usize {
        for (shape_index, shape) in PROP_SHAPES.iter().enumerate() {
            for (scrub_index, scrub) in PROP_SCRUBS.iter().enumerate() {
                let case_index = round * 49 + shape_index * 7 + scrub_index;
                let length = PROP_LENGTHS[(round + shape_index + scrub_index) % PROP_LENGTHS.len()];
                let stream_mode = case_index % 3;
                let cut_whole = ((case_index / 3) % 2) == 0;
                let trailing = (case_index % 2) == 0;
                let variant = round;
                total_cases += 1;
                length_seen[PROP_LENGTHS
                    .iter()
                    .position(|value| *value == length)
                    .expect("length variant")] = true;
                shape_seen[shape_index] = true;
                scrub_seen[scrub_index] = true;
                stream_seen[stream_mode] = true;
                cut_whole_seen[usize::from(cut_whole)] = true;
                combo_seen[shape_index][scrub_index] = true;
                if *shape != PropShape::SingleLineNoNewline {
                    trailing_seen[usize::from(trailing)] = true;
                }
                let active: Vec<StreamKind> = match stream_mode {
                    0 => vec![StreamKind::Stdout],
                    1 => vec![StreamKind::Stderr],
                    _ => vec![StreamKind::Stdout, StreamKind::Stderr],
                };
                let mut built = Vec::new();
                for stream in active {
                    let prefix = match stream {
                        StreamKind::Stdout => b'u',
                        StreamKind::Stderr => b'v',
                    };
                    let mut markers = MarkerBuilder::new(prefix);
                    let mut saved =
                        build_prop_shape(length, *shape, trailing, variant, &mut markers);
                    apply_prop_scrub(&mut saved, &markers.offsets, *scrub);
                    built.push((stream, saved, markers));
                }
                let mut stdout_display = String::new();
                let mut stderr_display = String::new();
                let mut stdout_spec = None;
                let mut stderr_spec = None;
                let mut pending = Vec::new();
                for (stream, saved, _markers) in &built {
                    if length > 24_000 {
                        let parts = crate::util::head_tail_excerpt_parts(
                            saved,
                            24_000,
                            8_000,
                            "bash output truncated",
                        );
                        let marker = parts.marker.clone().expect("truncated marker");
                        let display = parts.text.clone();
                        let tail_range = display.len() - parts.tail_len..display.len();
                        let original_tail_start = saved.len() - parts.tail_len;
                        let tail_starts_line = original_tail_start == 0
                            || saved.as_bytes().get(original_tail_start - 1) == Some(&b'\n');
                        let save_path = format!("{SMALL_SAVE_DIR}/999999-{}.log", stream.as_str());
                        let spec = StreamSpec {
                            stream: *stream,
                            head_range: 0..parts.head_len,
                            marker_range: marker,
                            tail_range,
                            original_bytes: saved.len(),
                            original_lines: saved.lines().count(),
                            byte_basis: parts.byte_basis,
                            save: saved_file(
                                &save_path,
                                false,
                                saved.len(),
                                saved.lines().count(),
                                0,
                            ),
                            tail_starts_line,
                        };
                        match stream {
                            StreamKind::Stdout => {
                                stdout_display = display;
                                stdout_spec = Some(spec);
                            }
                            StreamKind::Stderr => {
                                stderr_display = display;
                                stderr_spec = Some(spec);
                            }
                        }
                    } else {
                        match stream {
                            StreamKind::Stdout => stdout_display = saved.clone(),
                            StreamKind::Stderr => stderr_display = saved.clone(),
                        }
                        pending.push(*stream);
                    }
                }
                let (formatted, delivery) = deliver_property(
                    &stdout_display,
                    &stderr_display,
                    stdout_spec,
                    stderr_spec,
                    &pending,
                    cut_whole,
                );
                let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
                let stored = history_with_save_dir(
                    &formatted,
                    &delivery,
                    &recorded,
                    SMALL_SAVE_DIR,
                    999_999,
                );
                assert!(stored.len() <= BASH_HISTORY_MAX_BYTES, "{stored}");
                for (stream, saved, markers) in &built {
                    let prefix = format!("[commandagent: full {} saved to ", stream.as_str());
                    let guidance = stored
                        .lines()
                        .find(|line| line.starts_with(&prefix))
                        .unwrap_or_else(|| {
                            panic!("case {case_index}: no {stream:?} guidance in {stored}")
                        });
                    if guidance.contains("part of it is omitted above") {
                        fallback += 1;
                        assert_ne!(
                            *scrub,
                            PropScrub::None,
                            "case {case_index} {shape:?} no-scrub fell back: {guidance}"
                        );
                        continue;
                    }
                    numbered += 1;
                    let range = if let Some((first, last, total)) = parse_prop_line_range(guidance)
                    {
                        line_kind += 1;
                        let spans = prop_line_spans(saved);
                        assert_eq!(total, spans.len(), "case {case_index}: {guidance}");
                        assert!(
                            first >= 1 && first <= last && last <= total,
                            "case {case_index}: {guidance}"
                        );
                        (spans[first - 1].0, spans[last - 1].1)
                    } else if let Some((start, end, total)) = parse_prop_byte_range(guidance) {
                        byte_kind += 1;
                        assert_eq!(total, saved.len(), "case {case_index}: {guidance}");
                        assert!(
                            start >= 1 && start <= end && end <= total,
                            "case {case_index}: {guidance}"
                        );
                        (start - 1, end)
                    } else {
                        panic!("case {case_index}: unclassified guidance: {guidance}");
                    };
                    let (head_end, tail_start) = prop_visible_extent(&stored, saved, markers);
                    assert!(
                        prop_covers(saved.len(), head_end, range, tail_start),
                        "case {case_index} {shape:?} {scrub:?} {stream:?} {cut_whole} len={length} \
                         saved={} head_end={head_end} range={range:?} tail_start={tail_start} \
                         guidance={guidance}",
                        saved.len()
                    );
                }
            }
        }
    }

    assert_eq!(total_cases, 147);
    assert!(
        numbered > 0,
        "no numbered guidance groups: fallback={fallback}"
    );
    assert!(line_kind > 0, "no line-form groups");
    assert!(byte_kind > 0, "no byte-form groups");
    assert!(length_seen.iter().all(|seen| *seen));
    assert!(shape_seen.iter().all(|seen| *seen));
    assert!(scrub_seen.iter().all(|seen| *seen));
    assert!(stream_seen.iter().all(|seen| *seen));
    assert!(cut_whole_seen.iter().all(|seen| *seen));
    assert!(trailing_seen.iter().all(|seen| *seen));
    assert!(combo_seen.iter().flatten().all(|seen| *seen));
}

#[test]
fn issue1473_format_outcome_has_no_saved_path_while_history_guidance_does() {
    let stdout = numbered("stop-out", 1, 220);
    let (formatted, delivery) = deliver_pending(
        BashOutcomeKind::CommandFailed,
        "exit status: 1",
        "command failed",
        &stdout,
        "",
        &[StreamKind::Stdout],
    );
    assert!(!formatted.contains(SMALL_SAVE_DIR), "{formatted}");
    assert!(!formatted.contains(".log"), "{formatted}");
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stored = history_with_save_dir(&formatted, &delivery, &recorded, SMALL_SAVE_DIR, 999_999);
    assert_eq!(recorded.borrow().len(), 1, "{:?}", recorded.borrow());
    let guidance = saved_guidance_line(&stored, StreamKind::Stdout);
    assert!(
        guidance.contains(&format!("{SMALL_SAVE_DIR}/999999-stdout.log")),
        "{guidance}"
    );
}

#[test]
fn issue1472_dropped_line_guidance_avoids_full_and_original_line_numbers() {
    let head = numbered("head", 1, 150);
    let tail = numbered("tail", 1001, 1150);
    let marker = "[commandagent: bash output truncated: omitted 26000 bytes between the kept first 8000 and last 16000 bytes]";
    let (stream, head_range, marker_range, tail_range) = line_stream(&head, marker, &tail);
    let spec = StreamSpec {
        stream: StreamKind::Stdout,
        head_range,
        marker_range,
        tail_range,
        original_bytes: 9_000_000,
        original_lines: 200_000,
        byte_basis: false,
        save: saved_file_with_dropped(STRUCT_STDOUT, true, 9_000_000, 200_000, 312, 1_048_576),
        tail_starts_line: true,
    };
    let (formatted, delivery) = deliver(&stream, "", Some(spec), None);
    let stored = history_with_delivery(&formatted, 0, &delivery);
    assert_bounded(&stored);
    let guidance = stored
        .lines()
        .find(|line| line.starts_with("[commandagent: truncated stdout saved to "))
        .expect("dropped guidance");
    assert!(!guidance.contains("full"), "{guidance}");
    assert!(!guidance.contains("are omitted above"), "{guidance}");
    assert!(!guidance.contains("of 200000"), "{guidance}");
    assert!(
        guidance.contains("part of it is omitted above"),
        "{guidance}"
    );
    assert!(guidance.contains("sed -n '1,200p'"), "{guidance}");
    assert!(
        guidance.contains("original lines 1-312 keep their numbers"),
        "{guidance}"
    );
}

#[test]
fn issue1472_dropped_guidance_clamps_sed_range_to_safe_head_lines() {
    let head = numbered("head", 1, 150);
    let tail = numbered("tail", 1001, 1150);
    let marker = "[commandagent: bash output truncated: the middle was omitted; capture dropped 1048576 bytes]";
    let (stream, head_range, marker_range, tail_range) = line_stream(&head, marker, &tail);
    let spec = StreamSpec {
        stream: StreamKind::Stdout,
        head_range,
        marker_range,
        tail_range,
        original_bytes: 9_000_000,
        original_lines: 200_000,
        byte_basis: false,
        save: saved_file_with_dropped_head_lines(STRUCT_STDOUT, Some(5), 1_048_576),
        tail_starts_line: true,
    };
    let (formatted, delivery) = deliver(&stream, "", Some(spec), None);
    let stored = history_with_delivery(&formatted, 0, &delivery);
    assert_bounded(&stored);
    let guidance = stored
        .lines()
        .find(|line| line.starts_with("[commandagent: truncated stdout saved to "))
        .expect("dropped guidance");
    assert!(guidance.contains("sed -n '1,5p'"), "{guidance}");
    assert!(!guidance.contains("sed -n '1,200p'"), "{guidance}");
    assert!(
        guidance.contains("original lines 1-5 keep their numbers"),
        "{guidance}"
    );
}

#[test]
fn issue1472_dropped_guidance_without_safe_head_lines_uses_grep_only() {
    let head = numbered("head", 1, 150);
    let tail = numbered("tail", 1001, 1150);
    let marker = "[commandagent: bash output truncated: the middle was omitted; capture dropped 1048576 bytes]";
    let (stream, head_range, marker_range, tail_range) = line_stream(&head, marker, &tail);
    let spec = StreamSpec {
        stream: StreamKind::Stdout,
        head_range,
        marker_range,
        tail_range,
        original_bytes: 9_000_000,
        original_lines: 200_000,
        byte_basis: false,
        save: saved_file_with_dropped_head_lines(STRUCT_STDOUT, None, 1_048_576),
        tail_starts_line: true,
    };
    let (formatted, delivery) = deliver(&stream, "", Some(spec), None);
    let stored = history_with_delivery(&formatted, 0, &delivery);
    assert_bounded(&stored);
    let guidance = stored
        .lines()
        .find(|line| line.starts_with("[commandagent: truncated stdout saved to "))
        .expect("dropped guidance");
    assert!(!guidance.contains("sed -n"), "{guidance}");
    assert!(guidance.contains("grep -n PATTERN"), "{guidance}");
    assert!(!guidance.contains("original lines"), "{guidance}");
}

#[test]
fn issue1472_dropped_byte_guidance_avoids_full_and_original_byte_totals() {
    let head = "a".repeat(8_000);
    let tail = "b".repeat(16_000);
    let marker = "[commandagent: marker]";
    let (stream, head_range, marker_range, tail_range) = line_stream(&head, marker, &tail);
    let spec = StreamSpec {
        stream: StreamKind::Stdout,
        head_range,
        marker_range,
        tail_range,
        original_bytes: 9_000_000,
        original_lines: 1,
        byte_basis: true,
        save: saved_file_with_dropped(STRUCT_STDOUT, true, 9_000_000, 1, 0, 1_048_576),
        tail_starts_line: false,
    };
    let (formatted, delivery) = deliver(&stream, "", Some(spec), None);
    let stored = history_with_delivery(&formatted, 0, &delivery);
    assert_bounded(&stored);
    let guidance = stored
        .lines()
        .find(|line| line.starts_with("[commandagent: truncated stdout saved to "))
        .expect("dropped byte guidance");
    assert!(!guidance.contains("full"), "{guidance}");
    assert!(!guidance.contains("of 9000000"), "{guidance}");
    assert!(
        guidance.contains("part of it is omitted above"),
        "{guidance}"
    );
    assert!(guidance.contains("tail -c +1"), "{guidance}");
}

fn push_dropped_stream(delivery: &mut SpillDelivery, stream: StreamKind) {
    let stream_range = match stream {
        StreamKind::Stdout => delivery.stdout_range.clone(),
        StreamKind::Stderr => delivery.stderr_range.clone(),
    };
    delivery.dropped_streams.push(UnsavedStream {
        stream,
        stream_range,
    });
}

fn dropped_guidance_line(stored: &str, stream: StreamKind) -> &str {
    let prefix = format!(
        "[commandagent: truncated {} output not saved: ",
        stream.as_str()
    );
    let line = stored
        .lines()
        .find(|line| line.starts_with(&prefix))
        .unwrap_or_else(|| panic!("no dropped guidance for {stream:?} in {stored}"));
    assert!(!line.contains("full"), "{line}");
    assert!(!line.contains("; lines "), "{line}");
    assert!(!line.contains("; bytes "), "{line}");
    assert!(!line.contains("original lines"), "{line}");
    assert!(!line.contains("sed -n"), "{line}");
    assert!(!line.contains("tail -c"), "{line}");
    line
}

#[test]
fn issue1472_pending_order_keeps_stderr_saved_with_long_path() {
    let stdout = numbered("drop-out", 1, 200);
    let stderr = numbered("keep-err", 1, 200);
    let (formatted, mut delivery) = deliver_pending(
        BashOutcomeKind::Success,
        "exit status: 0",
        "command succeeded",
        &stdout,
        &stderr,
        &[StreamKind::Stderr],
    );
    push_dropped_stream(&mut delivery, StreamKind::Stdout);
    let long_dir = format!("/tmp/commandagent-501/s/{}/bash", "p".repeat(380));
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stored = history_with_save_dir(&formatted, &delivery, &recorded, &long_dir, 1);
    assert_bounded(&stored);
    let saves = recorded.borrow();
    assert_eq!(saves.len(), 1, "{stored}");
    assert_eq!(saves[0].0, StreamKind::Stderr);
    drop(saves);
    let saved = saved_guidance_line(&stored, StreamKind::Stderr);
    assert!(saved.contains(&long_dir), "{saved}");
    assert!(
        !stored.contains("[commandagent: truncated stdout output not saved:"),
        "{stored}"
    );
    assert!(!stored.contains("full stdout"), "{stored}");
}

#[test]
fn issue1472_pending_order_places_stdout_before_stderr_in_guidance() {
    let stdout = numbered("drop-out", 1, 200);
    let stderr = numbered("keep-err", 1, 200);
    let (formatted, mut delivery) = deliver_pending(
        BashOutcomeKind::Success,
        "exit status: 0",
        "command succeeded",
        &stdout,
        &stderr,
        &[StreamKind::Stderr],
    );
    push_dropped_stream(&mut delivery, StreamKind::Stdout);
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stored = history_with_pending_save(&formatted, &delivery, &recorded);
    assert_bounded(&stored);
    assert!(
        recorded
            .borrow()
            .iter()
            .any(|(stream, _)| *stream == StreamKind::Stderr)
    );
    assert!(
        !recorded
            .borrow()
            .iter()
            .any(|(stream, _)| *stream == StreamKind::Stdout)
    );
    let dropped = dropped_guidance_line(&stored, StreamKind::Stdout);
    let saved = saved_guidance_line(&stored, StreamKind::Stderr);
    assert!(
        stored.find(dropped).expect("dropped line") < stored.find(saved).expect("saved line"),
        "{stored}"
    );
}

#[test]
fn issue1472_dropped_stderr_leaves_stdout_saved_without_numbers() {
    let stdout = numbered("keep-out", 1, 200);
    let stderr = numbered("drop-err", 1, 200);
    let (formatted, mut delivery) = deliver_pending(
        BashOutcomeKind::Success,
        "exit status: 0",
        "command succeeded",
        &stdout,
        &stderr,
        &[StreamKind::Stdout],
    );
    push_dropped_stream(&mut delivery, StreamKind::Stderr);
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stored = history_with_pending_save(&formatted, &delivery, &recorded);
    assert_bounded(&stored);
    let saves = recorded.borrow();
    assert_eq!(saves.len(), 1, "{stored}");
    assert_eq!(saves[0].0, StreamKind::Stdout);
    drop(saves);
    saved_guidance_line(&stored, StreamKind::Stdout);
    let dropped = dropped_guidance_line(&stored, StreamKind::Stderr);
    assert!(dropped.contains("not saved"), "{dropped}");
}

#[test]
fn issue1472_both_dropped_streams_render_in_stdout_then_stderr_order() {
    let stdout = numbered("drop-out", 1, 200);
    let stderr = numbered("drop-err", 1, 200);
    let (formatted, mut delivery) = deliver_pending(
        BashOutcomeKind::Success,
        "exit status: 0",
        "command succeeded",
        &stdout,
        &stderr,
        &[],
    );
    push_dropped_stream(&mut delivery, StreamKind::Stdout);
    push_dropped_stream(&mut delivery, StreamKind::Stderr);
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stored = history_with_pending_save(&formatted, &delivery, &recorded);
    assert_bounded(&stored);
    assert!(recorded.borrow().is_empty());
    let stdout_line = dropped_guidance_line(&stored, StreamKind::Stdout);
    let stderr_line = dropped_guidance_line(&stored, StreamKind::Stderr);
    assert!(
        stored.find(stdout_line).expect("stdout line")
            < stored.find(stderr_line).expect("stderr line"),
        "{stored}"
    );
}

#[test]
fn issue1472_dropped_stream_shrunk_below_4000_bytes_has_no_save_or_wrong_guidance() {
    let stdout = numbered("short-drop", 1, 50);
    assert!(stdout.len() <= 4_000, "{} bytes", stdout.len());
    let stderr = "ok\n".to_string();
    let (formatted, mut delivery) = deliver_pending(
        BashOutcomeKind::Success,
        "exit status: 0",
        "command succeeded",
        &stdout,
        &stderr,
        &[],
    );
    push_dropped_stream(&mut delivery, StreamKind::Stdout);
    assert!(formatted.len() <= 4_000, "{} bytes", formatted.len());
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stored = history_with_pending_save(&formatted, &delivery, &recorded);
    assert_bounded(&stored);
    assert!(recorded.borrow().is_empty());
    assert_eq!(stored, formatted);
    assert!(!stored.contains("not saved"), "{stored}");
    assert!(!stored.contains("saved to "), "{stored}");

    let stdout = numbered("mid-drop", 1, 100);
    assert!(stdout.len() <= 4_000, "{} bytes", stdout.len());
    let stderr = numbered("other-err", 1, 200);
    let (formatted, mut delivery) = deliver_pending(
        BashOutcomeKind::Success,
        "exit status: 0",
        "command succeeded",
        &stdout,
        &stderr,
        &[StreamKind::Stderr],
    );
    push_dropped_stream(&mut delivery, StreamKind::Stdout);
    assert!(formatted.len() > 4_000, "{} bytes", formatted.len());
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stored = history_with_pending_save(&formatted, &delivery, &recorded);
    assert_bounded(&stored);
    let dropped = dropped_guidance_line(&stored, StreamKind::Stdout);
    assert!(dropped.contains("not saved"), "{dropped}");
}

#[test]
fn issue1483_history_keeps_part_of_a_long_line_kev_off_8000() {
    let stdout = format!(
        "{}\n{}\n{}",
        "A".repeat(700),
        "B".repeat(8_000),
        "C".repeat(1_500)
    );
    let (formatted, delivery) = deliver_pending(
        BashOutcomeKind::Success,
        "exit status: 0",
        "command succeeded",
        &stdout,
        "",
        &[StreamKind::Stdout],
    );
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stored = history_with_pending_save(&formatted, &delivery, &recorded);
    assert_bounded(&stored);
    assert!(
        stored.contains(&"B".repeat(100)),
        "part of the 8000-byte line must remain: {stored}"
    );
    assert_eq!(bash_history_content(&stored), stored);
}

#[test]
fn issue1483_history_keeps_part_of_a_long_line_kev_off_60000() {
    let stdout = format!(
        "{}\n{}\n{}",
        "A".repeat(700),
        "B".repeat(60_000),
        "C".repeat(1_500)
    );
    let (formatted, delivery) = deliver_pending(
        BashOutcomeKind::Success,
        "exit status: 0",
        "command succeeded",
        &stdout,
        "",
        &[StreamKind::Stdout],
    );
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let stored = history_with_pending_save(&formatted, &delivery, &recorded);
    assert_bounded(&stored);
    assert!(
        stored.contains(&"B".repeat(100)),
        "part of the 60000-byte line must remain: {stored}"
    );
    assert_eq!(bash_history_content(&stored), stored);
}

#[test]
fn issue1483_history_keeps_part_of_a_long_line_kev_on_60000() {
    let stdout = format!(
        "{}\n{}\n{}",
        "A".repeat(700),
        "B".repeat(60_000),
        "C".repeat(1_550)
    );
    let input = formatted(BashOutcomeKind::Success, "exit status: 0", &stdout, "");
    let stored = bash_history_content(&input);
    assert_bounded(&stored);
    assert!(
        stored.contains(&"B".repeat(100)),
        "part of the 60000-byte line must remain: {stored}"
    );
    assert!(stored.ends_with(BASH_TRUNCATION_NOTICE));
    assert_eq!(bash_history_content(&stored), stored);
}

#[test]
fn issue1483_history_cut_avoids_splitting_marker_and_crlf() {
    let text = format!(
        "{}\n{}{}{}\n{}",
        "A".repeat(700),
        "B".repeat(309),
        "<redacted>",
        "C".repeat(2_000),
        "D".repeat(10)
    );
    let head = super::cut_head(&text, 1_015);
    assert_eq!(head.len(), 1_010, "{head}");
    assert!(head.ends_with('B'), "{head}");
    assert!(!head.contains('<'), "{head}");

    let text = format!(
        "{}{}{}\n{}",
        "L".repeat(1_695),
        "<redacted>",
        "L".repeat(295),
        "C".repeat(700)
    );
    let tail = super::cut_tail(&text, 1_000);
    assert_eq!(tail.len(), text.len() - 1_705, "{tail}");
    assert!(tail.starts_with('L'), "{tail}");
    assert!(!tail.starts_with('<'), "{tail}");

    let text = format!("{}\r\n{}", "a".repeat(50), "b".repeat(500));
    let head = super::cut_head(&text, 51);
    assert_eq!(head, "a".repeat(50));
    assert!(!head.ends_with('\r'), "{head:?}");

    let text = format!("{}abc", "<redacted>");
    let head = super::cut_head(&text, 5);
    assert_eq!(head, "<reda", "degenerate fallback keeps the current cut");
}

#[test]
fn issue1483_history_cut_uses_active_marker_for_avoidance() {
    let _scope = ScopeGuard::install(&["redacted"]);
    assert_eq!(crate::sensitive_data::active_marker(), "[hidden]");
    let text = format!(
        "{}\n{}{}{}\n{}",
        "A".repeat(700),
        "B".repeat(309),
        "[hidden]",
        "C".repeat(2_000),
        "D".repeat(10)
    );
    let head = super::cut_head(&text, 1_015);
    assert_eq!(head.len(), 1_010, "{head}");
    assert!(!head.contains('['), "{head}");
}

#[test]
fn issue1483_fix1_cut_tail_never_starts_with_an_empty_line() {
    let text = format!(
        "{}\n{}\n{}",
        "A".repeat(700),
        "B".repeat(5_000),
        "C".repeat(999)
    );
    let tail = super::cut_tail(&text, 1_000);
    assert!(!tail.starts_with('\n'), "{tail:?}");
    assert_eq!(tail, "C".repeat(999));

    let text = format!("{}{}\n{}", "L".repeat(1_995), "<redacted>", "C".repeat(995));
    let tail = super::cut_tail(&text, 1_000);
    assert!(!tail.starts_with('\n'), "{tail:?}");
    assert_eq!(tail, "C".repeat(995));

    let text = format!(
        "{}{}\r\n{}",
        "L".repeat(1_995),
        "<redacted>",
        "C".repeat(995)
    );
    let tail = super::cut_tail(&text, 1_000);
    assert!(!tail.starts_with('\r'), "{tail:?}");
    assert!(!tail.starts_with('\n'), "{tail:?}");
    assert_eq!(tail, "C".repeat(995));
}

#[test]
fn issue1483_fix1_degraded_partial_cut_head_avoids_crlf_split() {
    let text = format!(
        "{}\r\n{}{}\n{}",
        "A".repeat(700),
        "<redacted>",
        "B".repeat(2_000),
        "C".repeat(10)
    );
    let head = super::cut_head(&text, 706);
    assert!(!head.ends_with('\r'), "{head:?}");
    assert_eq!(head, "A".repeat(700));
}

#[test]
fn issue1483_fix1_zero_head_lines_guidance_omits_original_lines_note() {
    let tools_guidance = crate::tools::output_spill::truncated_file_guidance_for_stream(
        std::path::Path::new(STRUCT_STDOUT),
        Some(9_000_000),
        Some(0),
        0,
    );
    assert!(
        !tools_guidance.contains("original lines 1-"),
        "{tools_guidance}"
    );
    assert!(
        tools_guidance.contains("the gap is marked in the file"),
        "{tools_guidance}"
    );

    let head = numbered("head", 1, 150);
    let tail = numbered("tail", 251, 400);
    let marker = "[commandagent: bash output truncated: omitted lines 2-2 (1 lines, 1 bytes) of 12; kept first 2 and last 1 bytes]";
    let (stream, head_range, marker_range, tail_range) = line_stream(&head, marker, &tail);
    for byte_basis in [false, true] {
        let spec = StreamSpec {
            stream: StreamKind::Stdout,
            head_range: head_range.clone(),
            marker_range: marker_range.clone(),
            tail_range: tail_range.clone(),
            original_bytes: 12_000,
            original_lines: 400,
            byte_basis,
            save: saved_file(STRUCT_STDOUT, true, 12_000, 400, 0),
            tail_starts_line: true,
        };
        let (formatted, delivery) = deliver(&stream, "", Some(spec), None);
        let stored = history_with_delivery(&formatted, 0, &delivery);
        let guidance = stored
            .lines()
            .find(|line| line.starts_with("[commandagent: truncated stdout saved to "))
            .unwrap_or_else(|| panic!("no guidance in {stored}"));
        assert!(
            !guidance.contains("original lines 1-"),
            "{byte_basis}: {guidance}"
        );
    }
}

#[test]
fn issue1483_fix1_history_keeps_part_of_long_line_from_saved_stream_spec() {
    let original = format!(
        "{}\n{}\n{}",
        "A".repeat(700),
        "B".repeat(60_000),
        "C".repeat(1_500)
    );
    let parts =
        crate::util::head_tail_excerpt_parts(&original, 24_000, 8_000, "bash output truncated");
    assert!(!parts.byte_basis);
    let display = parts.text.clone();
    let marker = parts.marker.clone().expect("marker range");
    let tail_range = display.len() - parts.tail_len..display.len();
    let original_tail_start = original.len() - parts.tail_len;
    let tail_starts_line = original_tail_start == 0
        || original.as_bytes().get(original_tail_start - 1) == Some(&b'\n');
    let spec = StreamSpec {
        stream: StreamKind::Stdout,
        head_range: 0..parts.head_len,
        marker_range: marker,
        tail_range,
        original_bytes: original.len(),
        original_lines: original.lines().count(),
        byte_basis: parts.byte_basis,
        save: saved_file(
            STRUCT_STDOUT,
            false,
            original.len(),
            original.lines().count(),
            0,
        ),
        tail_starts_line,
    };
    let (formatted, delivery) = deliver(&display, "", Some(spec), None);
    let stored = history_with_delivery(&formatted, 0, &delivery);
    assert_bounded(&stored);
    assert!(
        stored.contains(&"B".repeat(100)),
        "history must keep part of the long line: {stored}"
    );
}
