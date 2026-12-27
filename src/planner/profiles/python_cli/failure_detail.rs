use std::path::Path;

use serde_json::Value;

use crate::eval_events;
use crate::planner::verify::VerificationReport;
use crate::tools::path_guard::resolve_existing;

const MAX_EVIDENCE_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Copy)]
enum ExpectedExit {
    Zero,
    NonZero,
}

const PROBE_STDERRS: [(&str, &str, ExpectedExit); 4] = [
    ("first_exit_code", "first_stderr", ExpectedExit::Zero),
    ("second_exit_code", "second_stderr", ExpectedExit::Zero),
    ("third_exit_code", "third_stderr", ExpectedExit::Zero),
    ("unknown_exit_code", "unknown_stderr", ExpectedExit::NonZero),
];

pub(crate) fn prompt_section(root: &Path, report: &VerificationReport) -> String {
    match last_failure_line(root, report) {
        Some(line) => format!("Profile behavior failure detail:\n- {line}\n\n"),
        None => String::new(),
    }
}

pub(crate) fn evidence_line(root: &Path, report: &VerificationReport) -> Option<String> {
    last_failure_line(root, report).map(|line| format!("profile behavior failure: {line}"))
}

fn last_failure_line(root: &Path, report: &VerificationReport) -> Option<String> {
    let path = report
        .profile_failures
        .iter()
        .find_map(|failure| failure.strip_prefix("profile behavior evidence: "))
        .map(str::trim)
        .filter(|path| !path.is_empty())?;
    let full = resolve_existing(root, path).ok()?;
    let metadata = std::fs::metadata(&full).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_EVIDENCE_BYTES {
        return None;
    }
    let value = serde_json::from_str::<Value>(&std::fs::read_to_string(&full).ok()?).ok()?;
    if let Some(details) = value.get("details") {
        if let Some(stderr) = failing_stderr(details) {
            if let Some(line) = last_non_empty_line(stderr) {
                return Some(line);
            }
        }
    }
    cli_probe_failure_line(root, &full)
}

fn last_non_empty_line(stderr: &str) -> Option<String> {
    let line = stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let bounded = eval_events::body_snippet(line);
    (!bounded.is_empty()).then_some(bounded)
}

fn cli_probe_failure_line(root: &Path, evidence_path: &Path) -> Option<String> {
    let mut candidates = Vec::new();
    if let Some(parent) = evidence_path.parent() {
        candidates.push(parent.join("cli-probe.json"));
    }
    candidates.push(root.join("evidence/cli-probe.json"));
    candidates.push(root.join(".commandagent/evidence/cli-probe.json"));
    for path in candidates {
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let Some(observations) = value.get("observations").and_then(Value::as_array) else {
            continue;
        };
        for observation in observations {
            let stderr = observation
                .pointer("/stderr/text")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if let Some(line) = last_non_empty_line(stderr) {
                return Some(line);
            }
        }
    }
    None
}

fn failing_stderr(details: &Value) -> Option<&str> {
    let mut recorded_exit = false;
    for (exit_key, stderr_key, expected) in PROBE_STDERRS {
        let Some(exit) = details.get(exit_key) else {
            continue;
        };
        recorded_exit = true;
        let exit = exit.as_i64();
        let failed = match expected {
            ExpectedExit::Zero => exit != Some(0),
            ExpectedExit::NonZero => exit.is_none_or(|code| code == 0),
        };
        if !failed {
            continue;
        }
        if let Some(text) = non_empty_text(details, stderr_key) {
            return Some(text);
        }
    }
    if recorded_exit {
        // There is a failing input, but its stderr has no line: never use a
        // successful input's warning for it.
        return None;
    }
    PROBE_STDERRS
        .iter()
        .find_map(|(_, stderr_key, _)| non_empty_text(details, stderr_key))
}

fn non_empty_text<'a>(details: &'a Value, key: &str) -> Option<&'a str> {
    details
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn report_with_evidence(path: &str) -> VerificationReport {
        let mut report = VerificationReport::pass();
        report.push_profile_failure("python_cli_behavior_probe_failed:first_exit_code:Some(1)");
        report.push_profile_failure(format!("profile behavior evidence: {path}"));
        report
    }

    #[test]
    fn last_stderr_line_reaches_prompt_and_failure_evidence() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".commandagent/evidence")).unwrap();
        let evidence = dir
            .path()
            .join(".commandagent/evidence/python-cli-behavior.json");
        std::fs::write(
            &evidence,
            json!({
                "details": {
                    "first_stderr": "Traceback (most recent call last):\n  File \"src/app/main.py\", line 1\n    boom()\nTypeError: unsupported operand type(s)"
                }
            })
            .to_string(),
        )
        .unwrap();
        let report = report_with_evidence(".commandagent/evidence/python-cli-behavior.json");

        assert_eq!(
            last_failure_line(dir.path(), &report).as_deref(),
            Some("TypeError: unsupported operand type(s)")
        );
        assert_eq!(
            evidence_line(dir.path(), &report).as_deref(),
            Some("profile behavior failure: TypeError: unsupported operand type(s)")
        );
        let section = prompt_section(dir.path(), &report);
        assert!(
            section.contains("Profile behavior failure detail:")
                && section.contains("TypeError: unsupported operand type(s)"),
            "{section}"
        );
    }

    #[test]
    fn failing_input_stderr_wins_over_a_successful_warning() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".commandagent/evidence")).unwrap();
        std::fs::write(
            dir.path()
                .join(".commandagent/evidence/python-cli-behavior.json"),
            json!({
                "details": {
                    "first_exit_code": 0,
                    "first_stderr": "Warning: deprecated option\n",
                    "second_exit_code": 1,
                    "second_stderr": "Traceback (most recent call last):\n  File \"src/app/main.py\", line 2\n    boom()\nTypeError: broken input"
                }
            })
            .to_string(),
        )
        .unwrap();
        let report = report_with_evidence(".commandagent/evidence/python-cli-behavior.json");

        assert_eq!(
            last_failure_line(dir.path(), &report).as_deref(),
            Some("TypeError: broken input")
        );
        let section = prompt_section(dir.path(), &report);
        assert!(section.contains("TypeError: broken input"), "{section}");
        assert!(!section.contains("deprecated option"), "{section}");
        let saved = evidence_line(dir.path(), &report).unwrap_or_default();
        assert!(saved.contains("TypeError: broken input"), "{saved}");
        assert!(!saved.contains("deprecated option"), "{saved}");
    }

    #[test]
    fn failing_input_with_empty_stderr_never_uses_a_successful_warning() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".commandagent/evidence")).unwrap();
        std::fs::write(
            dir.path()
                .join(".commandagent/evidence/python-cli-behavior.json"),
            json!({
                "details": {
                    "first_exit_code": 1,
                    "first_stderr": "",
                    "second_exit_code": 1,
                    "second_stderr": "ValueError: bad amount\n"
                }
            })
            .to_string(),
        )
        .unwrap();
        let report = report_with_evidence(".commandagent/evidence/python-cli-behavior.json");
        assert_eq!(
            last_failure_line(dir.path(), &report).as_deref(),
            Some("ValueError: bad amount")
        );

        std::fs::write(
            dir.path()
                .join(".commandagent/evidence/python-cli-behavior.json"),
            json!({
                "details": {
                    "first_exit_code": 0,
                    "first_stderr": "Warning: don't use this\n",
                    "second_exit_code": 1,
                    "second_stderr": ""
                }
            })
            .to_string(),
        )
        .unwrap();
        assert!(last_failure_line(dir.path(), &report).is_none());
        assert!(prompt_section(dir.path(), &report).is_empty());
        assert!(evidence_line(dir.path(), &report).is_none());
    }

    #[test]
    fn second_stderr_is_used_when_first_is_empty_and_missing_is_none() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".commandagent/evidence")).unwrap();
        std::fs::write(
            dir.path()
                .join(".commandagent/evidence/python-cli-behavior.json"),
            json!({
                "details": {
                    "first_stderr": "",
                    "second_stderr": "ValueError: bad amount\n"
                }
            })
            .to_string(),
        )
        .unwrap();
        let report = report_with_evidence(".commandagent/evidence/python-cli-behavior.json");
        assert_eq!(
            last_failure_line(dir.path(), &report).as_deref(),
            Some("ValueError: bad amount")
        );
        assert!(prompt_section(dir.path(), &VerificationReport::pass()).is_empty());
        assert!(evidence_line(dir.path(), &VerificationReport::pass()).is_none());
        let missing = report_with_evidence(".commandagent/evidence/absent.json");
        assert!(evidence_line(dir.path(), &missing).is_none());
    }

    #[test]
    fn expected_nonzero_unknown_option_usage_is_not_a_failure_reason() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".commandagent/evidence")).unwrap();
        let evidence = dir
            .path()
            .join(".commandagent/evidence/python-cli-behavior.json");
        let report = report_with_evidence(".commandagent/evidence/python-cli-behavior.json");
        std::fs::write(
            &evidence,
            json!({
                "details": {
                    "first_exit_code": 0,
                    "first_stderr": "",
                    "second_exit_code": 0,
                    "second_stderr": "",
                    "third_exit_code": 0,
                    "third_stderr": "",
                    "unknown_exit_code": 2,
                    "unknown_stderr": "usage: app [--pattern PATTERN]\n"
                }
            })
            .to_string(),
        )
        .unwrap();
        assert!(last_failure_line(dir.path(), &report).is_none());

        std::fs::write(
            &evidence,
            json!({
                "details": {
                    "first_exit_code": 1,
                    "first_stderr": "Traceback (most recent call last):\nValueError: bad amount\n",
                    "second_exit_code": 0,
                    "second_stderr": "",
                    "third_exit_code": 0,
                    "third_stderr": "",
                    "unknown_exit_code": 2,
                    "unknown_stderr": "usage: app [--pattern PATTERN]\n"
                }
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            last_failure_line(dir.path(), &report).as_deref(),
            Some("ValueError: bad amount")
        );
    }
}
