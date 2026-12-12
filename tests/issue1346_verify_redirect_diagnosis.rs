#![cfg(unix)]

//! Issue #1346: a redirect that does not write a file (`2>&1`, `2>/dev/null`,
//! an input redirect, a here-string) is refused as general shell-control
//! syntax, not as a file-writing redirect. The five public accept/refuse gates
//! must keep exactly the decision they had at base 9eadb072; the old
//! quote-unaware predicate is kept here as the oracle for that comparison.

use std::path::Path;

use commandagent::planner::verify::{
    VerifyCommandViolationKind, dependency_install_verify_segment, diagnose_verify_command,
    normalize_planner_verify_command, normalize_runtime_bash_command_for_boundary,
    normalize_verify_command, validate_verify_command,
};

const REDIRECT_REASON: &str = "create or write files with shell redirects";

/// The command is refused, and not because it was read as a file write. A
/// trailing `2>&1`, `2>/dev/null` or `| head` is repaired before the
/// redirect classification runs, so its own non-write reason is acceptable.
fn assert_not_file_writing(command: &str) {
    let diagnosis = diagnose_verify_command(command);
    assert!(
        diagnosis.violation.is_some(),
        "{command}: expected a refusal, got {diagnosis:?}"
    );
    let reason = diagnosis.reason.as_deref().unwrap_or_default();
    assert!(
        !reason.contains("shell redirects"),
        "{command}: a non-writing redirect was diagnosed as a file write: {reason}"
    );
}

/// The command reaches the shell-control branch and is refused with the general
/// `ShellControlSyntax` message, not the file-write one.
fn assert_general_shell_control(command: &str) {
    assert_not_file_writing(command);
    let diagnosis = diagnose_verify_command(command);
    assert_eq!(
        diagnosis.violation,
        Some(VerifyCommandViolationKind::ShellControlSyntax),
        "{command}: {diagnosis:?}"
    );
    let reason = diagnosis.reason.as_deref().unwrap_or_default();
    assert!(
        reason.contains("verify command may not use shell control syntax"),
        "{command}: {reason}"
    );
}

fn assert_file_writing_redirect(command: &str) {
    let diagnosis = diagnose_verify_command(command);
    assert_eq!(
        diagnosis.violation,
        Some(VerifyCommandViolationKind::ShellControlSyntax),
        "{command}: {diagnosis:?}"
    );
    let reason = diagnosis.reason.as_deref().unwrap_or_default();
    assert!(
        reason.contains(REDIRECT_REASON),
        "{command}: a file-writing redirect lost its reason: {reason}"
    );
}

#[test]
fn reproducer_is_refused_as_general_shell_control() {
    let command = r#"python3 -m pytest tests/test_domain_py.py -q 2>&1 | grep -E "passed|failed|error" | head -3"#;
    assert_general_shell_control(command);
}

#[test]
fn non_writing_redirects_do_not_look_like_file_writes() {
    // A single trailing `| head` is already repaired before classification.
    for command in [
        "pytest -q 2>&1 | head -5",
        "pytest -q 2>/dev/null | head -5",
        "pytest -q 2> /dev/null | head -5",
        "pytest -q >/dev/null | head -5",
        "pytest -q &>/dev/null | head -5",
        "pytest -q >> /dev/null | head -5",
        r#"python3 -c "print(\"a > b\")" | head -3"#,
    ] {
        assert_not_file_writing(command);
    }
    // A multi-stage pipe is not stripped, so the redirect predicate decides the
    // reason.
    for command in [
        "pytest -q 2>&1 | grep x | head -5",
        "pytest -q 1>&2 | grep x | head -5",
        "pytest -q >&2 | grep x | head -5",
        "pytest -q >&1 | grep x | head -5",
        "pytest -q 2>& 1 | grep x | head -5",
        "pytest -q 2>&- | grep x | head -5",
        "pytest -q <&- | grep x | head -5",
        "pytest -q 2>/dev/null | grep x | head -5",
        "pytest -q 2> /dev/null | grep x | head -5",
        "pytest -q >/dev/null | grep x | head -5",
        "pytest -q &>/dev/null | grep x | head -5",
        "pytest -q &>>/dev/null | grep x | head -5",
        "pytest -q >> /dev/null | grep x | head -5",
        "pytest -q >|/dev/null | grep x | head -5",
        "python3 app.py < input.csv",
        r#"python3 app.py <<< "data""#,
        r#"python3 -c "print(\"a > b\")" | grep a | head -3"#,
    ] {
        assert_general_shell_control(command);
    }
}

#[test]
fn file_writing_redirects_and_heredocs_keep_the_write_reason() {
    for command in [
        r#"echo "a,b" > fixture.csv"#,
        r#"echo "a,b" >> fixture.csv"#,
        "cat <<EOF > fixture.csv",
        "cat <<-EOF > fixture.csv",
        "cmd &> out.log",
        "cmd &>> out.log",
        "cmd >| out.log",
        "cmd 2> err.log",
        "pytest -q 2>&1 > out.log",
        "pytest -q 2>/dev/null > out.log",
        "pytest -q 2>&1 > out.log | grep x | head -3",
        r#"echo "a,b" > fixture.csv 2>&1 && npm run build"#,
        "pytest -q >/dev/null.txt",
        "pytest -q 2>/dev/null2",
        "pytest -q >/dev/null/sub",
    ] {
        assert_file_writing_redirect(command);
    }
}

#[test]
fn a_trailing_stderr_merge_is_still_repaired_first() {
    // Base behavior: the redundant trailing `2>&1` is stripped before the
    // redirect classification, so this stays the stderr-merge refusal. The
    // change must not move it into the file-write shape.
    let diagnosis = diagnose_verify_command(r#"echo "a,b" > fixture.csv 2>&1"#);
    assert_eq!(
        diagnosis.violation,
        Some(VerifyCommandViolationKind::StderrMergeStripped),
        "{diagnosis:?}"
    );
    assert!(
        !diagnosis
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("shell redirects")
    );
}

#[test]
fn redirect_reason_names_the_python_fixture_guidance_once() {
    let reason = diagnose_verify_command(r#"echo "a,b" > fixture.csv"#)
        .reason
        .unwrap_or_default();
    assert!(
        reason
            .contains("For python-cli behavior probes, fixture CSVs already exist when required;"),
        "{reason}"
    );
    assert!(
        !reason.contains("python-cli behavior-probe fixture CSVs already exist"),
        "the duplicated clause is still present: {reason}"
    );
    assert_eq!(
        reason.matches("fixture CSVs already exist").count(),
        1,
        "{reason}"
    );
}

/// The exact base predicate (`find_outside_quotes` in `verify.rs` at base): it
/// knows quotes but not `\"` escapes, and treats every unquoted `<` or `>` as a
/// redirect. Kept in the test as the decision oracle, never called by product
/// code.
fn old_contains_file_redirect_syntax(text: &str) -> bool {
    fn find_outside_quotes(text: &str, needle: &str) -> Option<usize> {
        let needle_bytes = needle.as_bytes();
        let bytes = text.as_bytes();
        let mut single = false;
        let mut double = false;
        let mut index = 0usize;
        while index < bytes.len() {
            match bytes[index] {
                b'\'' if !double => {
                    single = !single;
                    index += 1;
                }
                b'"' if !single => {
                    double = !double;
                    index += 1;
                }
                _ if !single && !double && bytes[index..].starts_with(needle_bytes) => {
                    return Some(index);
                }
                _ => index += 1,
            }
        }
        None
    }
    find_outside_quotes(text, ">").is_some() || find_outside_quotes(text, "<").is_some()
}

/// The base `shell_control::contains`, copied as a test oracle.
fn old_contains_shell_control_syntax(command: &str) -> bool {
    #[derive(Clone, Copy)]
    enum Quote {
        Unquoted,
        Single,
        Double,
    }
    let bytes = command.as_bytes();
    let mut quote = Quote::Unquoted;
    let mut index = 0usize;
    while index < bytes.len() {
        match quote {
            Quote::Unquoted => match bytes[index] {
                b'\\' => index += if index + 1 < bytes.len() { 2 } else { 1 },
                b'\'' => {
                    quote = Quote::Single;
                    index += 1;
                }
                b'"' => {
                    quote = Quote::Double;
                    index += 1;
                }
                b'$' if bytes.get(index + 1) == Some(&b'(') => return true,
                b';' | b'&' | b'|' | b'<' | b'>' | b'`' | b'\n' | b'\r' => return true,
                _ => index += 1,
            },
            Quote::Single => {
                if bytes[index] == b'\'' {
                    quote = Quote::Unquoted;
                }
                index += 1;
            }
            Quote::Double => match bytes[index] {
                b'"' => {
                    quote = Quote::Unquoted;
                    index += 1;
                }
                b'\\'
                    if bytes
                        .get(index + 1)
                        .is_some_and(|byte| matches!(byte, b'$' | b'`' | b'"' | b'\\' | b'\n')) =>
                {
                    index += if index + 1 < bytes.len() { 2 } else { 1 };
                }
                b'$' if bytes.get(index + 1) == Some(&b'(') => return true,
                b'`' => return true,
                _ => index += 1,
            },
        }
    }
    false
}

fn decisions(command: &str, root: &Path) -> [bool; 5] {
    [
        normalize_verify_command(command).is_ok(),
        validate_verify_command(command).is_ok(),
        normalize_planner_verify_command(command).is_ok(),
        normalize_runtime_bash_command_for_boundary(command, root).is_ok(),
        dependency_install_verify_segment(command).is_some(),
    ]
}

/// The base planner admission, mirroring base `normalize_planner_verify_command`
/// with the old predicates. Only the fall-through split result is taken from the
/// current code because the patch does not touch it; the branch the patch could
/// move is decided by the old predicate here.
fn base_planner_decision(command: &str) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lines = trimmed
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    if lines.len() > 1 {
        return lines.iter().all(|line| base_planner_decision(line));
    }
    match normalize_verify_command(trimmed) {
        Ok(normalized) => {
            let normalized = normalized.as_str();
            if normalized != trimmed && old_contains_shell_control_syntax(normalized) {
                return base_planner_decision(normalized);
            }
            true
        }
        Err(_) => {
            if old_contains_file_redirect_syntax(trimmed)
                || !old_contains_shell_control_syntax(trimmed)
            {
                return false;
            }
            // The split path is unchanged by this patch.
            normalize_planner_verify_command(trimmed).is_ok()
        }
    }
}

fn base_decisions(command: &str, root: &Path) -> [bool; 5] {
    [
        normalize_verify_command(command).is_ok(),
        validate_verify_command(command).is_ok(),
        base_planner_decision(command),
        normalize_runtime_bash_command_for_boundary(command, root).is_ok(),
        dependency_install_verify_segment(command).is_some(),
    ]
}

fn corpus() -> Vec<String> {
    let mut out = vec![
        r#"python3 -m pytest tests/test_domain_py.py -q 2>&1 | grep -E "passed|failed|error" | head -3"#
            .to_string(),
        "npm test 2>&1 && npm run build".to_string(),
        "pytest -q 2>/dev/null && npm test".to_string(),
        r#"echo "a,b" > fixture.csv"#.to_string(),
        "cat <<EOF > fixture.csv".to_string(),
        "cat <<-EOF > fixture.csv".to_string(),
        "cmd &> out.log".to_string(),
        "cmd >| out.log".to_string(),
        "cmd 2> err.log".to_string(),
        "pytest -q 2>&1 > out.log".to_string(),
        "pytest -q 2>/dev/null > out.log".to_string(),
        r#"echo "a,b" > fixture.csv 2>&1"#.to_string(),
        "pytest -q >/dev/null.txt".to_string(),
        "pytest -q 2>/dev/null2".to_string(),
        "pytest -q >/dev/null/sub".to_string(),
        r#"python3 -c "print(\"a > b\")" | grep a | head -3"#.to_string(),
        "npm install 2>&1 && npm test".to_string(),
    ];
    for base in [
        "npm test",
        "pytest -q",
        "python3 app.py",
        r#"python3 -c "print(1)""#,
    ] {
        for suffix in [
            "2>&1",
            "1>&2",
            ">&1",
            "2>& 1",
            "2>&-",
            "<&-",
            "2>&1 | head -3",
            "2>&1 | grep x | head -3",
            "2>/dev/null",
            "2>/dev/null | head -3",
            "2>/dev/null | grep x | head -3",
            "< input.csv",
            r#"<<< "data""#,
            ">/dev/null",
            ">> /dev/null",
            ">|/dev/null",
            "&>/dev/null",
            ">/dev/null.txt",
            "> out.log",
            ">> out.log",
            "2>&1 > out.log",
            "2>/dev/null > out.log",
            "&& npm run build",
            "| grep passed",
            "<<EOF > fixture.csv",
        ] {
            out.push(format!("{base} {suffix}"));
        }
    }
    out
}

#[test]
fn five_gates_keep_the_base_decision_across_the_corpus() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for command in corpus() {
        assert_eq!(
            decisions(&command, &root),
            base_decisions(&command, &root),
            "{command}"
        );
    }
}

#[test]
fn pinned_decision_table() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for (command, expected) in [
        (
            r#"python3 -m pytest tests/test_domain_py.py -q 2>&1 | grep -E "passed|failed|error" | head -3"#,
            [false; 5],
        ),
        ("npm test 2>&1 && npm run build", [false; 5]),
        (
            "pytest -q 2>/dev/null && npm test",
            [false, false, false, true, false],
        ),
        (
            r#"python3 -c "print(\"a > b\")" | head -3"#,
            [true, true, true, true, false],
        ),
        (r#"echo "a,b" > fixture.csv"#, [false; 5]),
        (
            r#"echo "a,b" > fixture.csv 2>&1"#,
            [true, true, false, false, false],
        ),
        ("pytest -q >/dev/null.txt", [false; 5]),
        (r#"python3 app.py <<< "data""#, [false; 5]),
        ("python3 app.py < input.csv", [false; 5]),
        ("test -f package.json", [true, true, true, true, false]),
        ("npm install", [false, false, false, true, true]),
        (
            "npm install 2>&1 && npm test",
            [false, false, false, false, true],
        ),
        ("cd /etc && cat passwd", [false; 5]),
    ] {
        assert_eq!(decisions(command, &root), expected, "{command}");
    }
}
