use std::path::Path;

use serde_json::json;

use super::argv_probe::INVALID_OPTION;
use super::help_binding;
use super::{CliRun, display_path, run_cli, write_behavior_report};
use crate::planner::profile::ProfileBehaviorProbeReport;

const PATTERN_OPTION: &str = "--pattern";
const PATTERN_VALUE_A: &str = "alpha";
const PATTERN_VALUE_B: &str = "bravo";
const INPUT_A: &str = "alpha one\nneutral zulu\nbravo two\n";
const INPUT_B: &str = "alpha three\nneutral zulu\nbravo four\n";

pub(super) fn probe(
    root: &Path,
    entrypoint: &Path,
    goal: &str,
) -> anyhow::Result<Option<ProfileBehaviorProbeReport>> {
    if !request_names_pattern(goal) {
        return Ok(None);
    }
    let help = run_cli(root, entrypoint, &["--help"], "")?;
    if help.exit_code != Some(0) {
        return Ok(None);
    }
    let help_text = format!("{}\n{}", help.stdout, help.stderr);
    if !help_binding::extract_options(&help_text)
        .iter()
        .any(|option| option == PATTERN_OPTION)
    {
        return Ok(None);
    }
    let positional_required = usage_requires_positional(&help_text);
    let (first_file, second_file) = if positional_required {
        let (first, second) = write_pattern_inputs(root)?;
        (Some(first), Some(second))
    } else {
        (None, None)
    };
    let base_a = first_file.iter().cloned().collect::<Vec<String>>();
    let base_b = second_file.iter().cloned().collect::<Vec<String>>();

    let first = run_with_pattern(root, entrypoint, &base_a, PATTERN_VALUE_A, INPUT_A)?;
    let second = run_with_pattern(root, entrypoint, &base_b, PATTERN_VALUE_A, INPUT_B)?;
    let third = run_with_pattern(root, entrypoint, &base_a, PATTERN_VALUE_B, INPUT_A)?;
    let mut unknown_args = pattern_args(&base_a, PATTERN_VALUE_A);
    unknown_args.push(INVALID_OPTION.to_string());
    let unknown = run_with(root, entrypoint, &unknown_args, INPUT_A)?;

    let mut reasons = Vec::new();
    if first.exit_code != Some(0) {
        reasons.push(format!(
            "python_cli_behavior_probe_failed:first_exit_code:{:?}",
            first.exit_code
        ));
    }
    if second.exit_code != Some(0) {
        reasons.push(format!(
            "python_cli_behavior_probe_failed:second_exit_code:{:?}",
            second.exit_code
        ));
    }
    if third.exit_code != Some(0) {
        reasons.push(format!(
            "python_cli_behavior_probe_failed:third_exit_code:{:?}",
            third.exit_code
        ));
    }
    if unknown.exit_code.is_none_or(|code| code == 0) {
        reasons.push(format!(
            "python_cli_behavior_probe_failed:unknown_option_exit_code:{:?}",
            unknown.exit_code
        ));
    }
    if first.stdout.trim().is_empty() || second.stdout.trim().is_empty() {
        reasons.push("python_cli_behavior_probe_failed:stdout_empty".to_string());
    }
    if third.stdout.trim().is_empty() {
        reasons.push("python_cli_behavior_probe_failed:third_stdout_empty".to_string());
    }
    if first.stdout == second.stdout {
        reasons.push("python_cli_behavior_probe_failed:stdout_not_changed_by_input".to_string());
    }
    if first.stdout == third.stdout {
        reasons.push("python_cli_behavior_probe_failed:stdout_not_changed_by_value".to_string());
    }
    check_filtered_output(
        "first",
        &first.stdout,
        INPUT_A,
        PATTERN_VALUE_A,
        &mut reasons,
    );
    check_filtered_output(
        "second",
        &second.stdout,
        INPUT_B,
        PATTERN_VALUE_A,
        &mut reasons,
    );
    check_filtered_output(
        "third",
        &third.stdout,
        INPUT_A,
        PATTERN_VALUE_B,
        &mut reasons,
    );

    let details = json!({
        "mode": "required_option_pattern",
        "entrypoint": entrypoint.to_string_lossy(),
        "option": PATTERN_OPTION,
        "first_option_value": PATTERN_VALUE_A,
        "second_option_value": PATTERN_VALUE_B,
        "positional_file_required": positional_required,
        "first_fixture_file": first_file,
        "second_fixture_file": second_file,
        "first_exit_code": first.exit_code,
        "second_exit_code": second.exit_code,
        "third_exit_code": third.exit_code,
        "unknown_option": INVALID_OPTION,
        "unknown_exit_code": unknown.exit_code,
        "first_stdout": crate::eval_events::body_snippet(&first.stdout),
        "second_stdout": crate::eval_events::body_snippet(&second.stdout),
        "third_stdout": crate::eval_events::body_snippet(&third.stdout),
        "first_stderr": crate::eval_events::body_snippet(&first.stderr),
        "second_stderr": crate::eval_events::body_snippet(&second.stderr),
        "third_stderr": crate::eval_events::body_snippet(&third.stderr),
        "unknown_stdout": crate::eval_events::body_snippet(&unknown.stdout),
        "unknown_stderr": crate::eval_events::body_snippet(&unknown.stderr),
        "changed_by_input": first.stdout != second.stdout,
        "changed_by_value": first.stdout != third.stdout,
    });
    if reasons.is_empty() {
        Ok(Some(write_behavior_report(
            root,
            "pass",
            Vec::new(),
            Some(details),
        )?))
    } else {
        Ok(Some(write_behavior_report(
            root,
            "failed",
            reasons,
            Some(details),
        )?))
    }
}

fn request_names_pattern(goal: &str) -> bool {
    let sanitized = goal
        .chars()
        .map(|ch| {
            if matches!(ch, '`' | '"' | '\'') {
                ' '
            } else {
                ch
            }
        })
        .collect::<String>();
    help_binding::extract_options(&sanitized)
        .iter()
        .any(|option| option == PATTERN_OPTION)
}

fn pattern_args(base: &[String], value: &str) -> Vec<String> {
    let mut args = base.to_vec();
    args.push(PATTERN_OPTION.to_string());
    args.push(value.to_string());
    args
}

fn run_with_pattern(
    root: &Path,
    entrypoint: &Path,
    base: &[String],
    value: &str,
    stdin_text: &str,
) -> anyhow::Result<CliRun> {
    run_with(root, entrypoint, &pattern_args(base, value), stdin_text)
}

fn run_with(
    root: &Path,
    entrypoint: &Path,
    args: &[String],
    stdin_text: &str,
) -> anyhow::Result<CliRun> {
    let borrowed = args.iter().map(String::as_str).collect::<Vec<_>>();
    run_cli(root, entrypoint, &borrowed, stdin_text)
}

fn write_pattern_inputs(root: &Path) -> anyhow::Result<(String, String)> {
    let dir = crate::runtime_paths::evidence_dir(root).join("python-cli-fixtures");
    std::fs::create_dir_all(&dir)?;
    let first = dir.join("pattern-input-a.txt");
    let second = dir.join("pattern-input-b.txt");
    std::fs::write(&first, INPUT_A)?;
    std::fs::write(&second, INPUT_B)?;
    Ok((display_path(root, &first), display_path(root, &second)))
}

fn check_filtered_output(
    run_label: &str,
    stdout: &str,
    input: &str,
    value: &str,
    reasons: &mut Vec<String>,
) {
    let output_lines = stdout.lines().map(str::trim).collect::<Vec<_>>();
    for line in input.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let present = output_lines.contains(&line);
        if line.contains(value) {
            if !present {
                reasons.push(format!(
                    "python_cli_behavior_probe_failed:{run_label}_stdout_missing_matching_line:{line}"
                ));
            }
        } else if present {
            reasons.push(format!(
                "python_cli_behavior_probe_failed:{run_label}_stdout_printed_non_matching_line:{line}"
            ));
        }
    }
}

fn usage_requires_positional(help_text: &str) -> bool {
    let tokens = usage_tokens(help_text);
    let positionals = positional_names(help_text);
    let mut previous_was_option = false;
    for token in tokens.iter().skip(1) {
        if token.starts_with('-') {
            previous_was_option = true;
            continue;
        }
        if positionals.iter().any(|name| token == name) {
            return true;
        }
        if positionals.is_empty()
            && !previous_was_option
            && token.chars().any(|ch| ch.is_ascii_lowercase())
        {
            return true;
        }
        previous_was_option = false;
    }
    false
}

fn usage_text(help_text: &str) -> String {
    let mut out = String::new();
    let mut in_usage = false;
    for line in help_text.lines() {
        let trimmed = line.trim();
        if !in_usage {
            if let Some(rest) = trimmed.strip_prefix("usage:") {
                in_usage = true;
                out.push_str(rest);
                out.push(' ');
            }
            continue;
        }
        if trimmed.is_empty() {
            break;
        }
        out.push_str(trimmed);
        out.push(' ');
    }
    out
}

fn usage_tokens(help_text: &str) -> Vec<String> {
    let text = usage_text(help_text);
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    for ch in text.chars() {
        match ch {
            '[' => {
                if depth == 0 && !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
                depth += 1;
            }
            ']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    current.clear();
                }
            }
            _ if depth > 0 => {}
            _ if ch.is_whitespace() => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(ch),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn positional_names(help_text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut in_section = false;
    let mut entry_indent: Option<usize> = None;
    for line in help_text.lines() {
        let trimmed = line.trim();
        if !in_section {
            if trimmed.eq_ignore_ascii_case("positional arguments:") {
                in_section = true;
            }
            continue;
        }
        if trimmed.is_empty() {
            if !names.is_empty() {
                break;
            }
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent == 0 && trimmed.ends_with(':') {
            break;
        }
        let expected = *entry_indent.get_or_insert(indent);
        if indent != expected {
            continue;
        }
        if let Some(name) = trimmed.split_whitespace().next() {
            names.push(name.to_string());
        }
    }
    names
}
