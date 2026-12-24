//! Behaviour probe for a CLI whose `--help` declares required options/positionals.
//!
//! Values come from the program's own declaration (see `required_option_values`).
//! When the declaration shows a required argument but no valid value can be
//! derived, the result is the existing `partial` status (not checked), never
//! `pass` or `failed`. The three checks per value kind are: output changes with
//! the input, output changes with the option value, and an unknown option is
//! refused. Known limits that stay `failed`: a number that only affects layout
//! (`--width` on short lines), numbers that do not change the result (`--seed`,
//! `--timeout`, `--retries`), choices that give the same result for the input
//! (`--encoding` on ASCII input), a config-file option whose content does
//! not affect the input, subcommands (`{add,list}`) treated as choices,
//! required mutually exclusive groups that are reported partial, and a CLI
//! that writes `X.txt` from `--output X` leaving that file (not cleaned, by
//! design), and a directory the CLI created and filled from a passed value
//! being moved into the evidence dir (`python-cli-leftovers/`, never deleted;
//! a collision gets a numbered name, and moved names/targets are recorded in
//! evidence; if the move fails it stays in place and is recorded). Two known
//! limits: in the legacy `--pattern` entry a
//! positional file declared inside `add_argument_group` (not listed under
//! `positional arguments:`) is not passed, so the run reports partial (not
//! checked) even if the CLI ignores `--pattern`; and a parenthesized word
//! without `|` at the start of a usage word (hand-written `(--word WORD)`,
//! metavar `N (MB)`) is read as an argument name and the run fails, as before
//! this Issue.

use std::path::Path;

use serde_json::json;

use super::argv_probe::INVALID_OPTION;
use super::help_binding;
use super::required_option_values::{
    self, CleanupOutcome, Derivation, DerivedValues, RequiredArgDecl, ValueKind,
};
use super::{CliRun, run_cli, write_behavior_report};
use crate::planner::profile::ProfileBehaviorProbeReport;

const MODE: &str = "required_option_pattern";

pub(super) fn probe(
    root: &Path,
    entrypoint: &Path,
    goal: &str,
) -> anyhow::Result<Option<ProfileBehaviorProbeReport>> {
    let help = run_cli(root, entrypoint, &["--help"], "")?;
    // Non-zero help (or no readable usage) falls back to the unchanged
    // no-argument probe so a CLI that works without arguments is not judged
    // from help it cannot produce.
    if help.exit_code != Some(0) {
        return Ok(None);
    }
    let help_text = format!("{}\n{}", help.stdout, help.stderr);
    // The original entry point: a request naming --pattern and help listing
    // --pattern probes that option even when it is optional.
    let legacy_pattern = required_option_values::request_names(goal, "--pattern")
        && help_binding::extract_options(&help_text)
            .iter()
            .any(|option| option == "--pattern");
    let Some(parsed) = required_option_values::parse_required_args(&help_text, legacy_pattern)
    else {
        return Ok(None);
    };
    if parsed.undecided_group {
        return Ok(Some(write_not_checked_report(
            root,
            entrypoint,
            &parsed.declarations,
            "mutually_exclusive_group",
            CleanupOutcome::default(),
        )?));
    }
    let declarations = parsed.declarations;
    if declarations.is_empty() {
        return Ok(None);
    }
    let mut cleanup = required_option_values::ProbeWorkspaceCleanup::new(root);
    let derived = match required_option_values::derive(
        root,
        entrypoint,
        &declarations,
        goal,
        &mut cleanup,
    )? {
        Derivation::Ready(derived) => derived,
        Derivation::NotChecked(reason) => {
            let outcome = cleanup.cleanup_created();
            return Ok(Some(write_not_checked_report(
                root,
                entrypoint,
                &declarations,
                &reason,
                outcome,
            )?));
        }
    };
    run_checks(root, entrypoint, derived, legacy_pattern, &mut cleanup)
}

fn write_not_checked_report(
    root: &Path,
    entrypoint: &Path,
    declarations: &[RequiredArgDecl],
    reason: &str,
    outcome: CleanupOutcome,
) -> anyhow::Result<ProfileBehaviorProbeReport> {
    let CleanupOutcome {
        leftover_directories,
        moved_leftover_directories,
    } = outcome;
    let moved_leftover_directories = moved_leftover_json(&moved_leftover_directories);
    let details = json!({
        "mode": MODE,
        "entrypoint": entrypoint.to_string_lossy(),
        "not_checked_reason": reason,
        "required_options": option_names(declarations),
        "required_positionals": positional_names(declarations),
        "leftover_directories": leftover_directories,
        "moved_leftover_directories": moved_leftover_directories,
    });
    write_behavior_report(
        root,
        "partial",
        vec![format!("python_cli_behavior_probe_not_checked:{reason}")],
        Some(details),
    )
}

fn run_checks(
    root: &Path,
    entrypoint: &Path,
    derived: DerivedValues,
    legacy_pattern: bool,
    cleanup: &mut required_option_values::ProbeWorkspaceCleanup,
) -> anyhow::Result<Option<ProfileBehaviorProbeReport>> {
    let first = run_argv(
        root,
        entrypoint,
        &derived.argv(false, false),
        derived.stdin(false),
    )?;
    let second = run_argv(
        root,
        entrypoint,
        &derived.argv(true, false),
        derived.stdin(true),
    )?;
    let third = run_argv(
        root,
        entrypoint,
        &derived.argv(false, true),
        derived.stdin(false),
    )?;
    let mut unknown_args = derived.argv(false, false);
    unknown_args.push(INVALID_OPTION.to_string());
    let unknown = run_argv(root, entrypoint, &unknown_args, derived.stdin(false))?;
    let outcome = cleanup.cleanup_created();
    let CleanupOutcome {
        leftover_directories,
        moved_leftover_directories,
    } = outcome;
    let moved_leftover_directories = moved_leftover_json(&moved_leftover_directories);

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
    if legacy_pattern && derived.selected_kind == ValueKind::Text {
        check_filtered_output(
            "first",
            &first.stdout,
            derived.stdin(false),
            &derived.value_a,
            &mut reasons,
        );
        check_filtered_output(
            "second",
            &second.stdout,
            derived.stdin(true),
            &derived.value_a,
            &mut reasons,
        );
        check_filtered_output(
            "third",
            &third.stdout,
            derived.stdin(false),
            &derived.value_b,
            &mut reasons,
        );
    }

    let details = json!({
        "mode": MODE,
        "entrypoint": entrypoint.to_string_lossy(),
        "option": derived.selected_name(),
        "option_is_positional": derived.selected_is_positional(),
        "option_kind": derived.selected_kind.as_str(),
        "request_names_option": derived.request_names_selected,
        "first_option_value": derived.value_a.clone(),
        "second_option_value": derived.value_b.clone(),
        "positional_file_required": derived.positional_fixture_a.is_some(),
        "first_fixture_file": derived.positional_fixture_a.clone(),
        "second_fixture_file": derived.positional_fixture_b.clone(),
        "required_options": required_option_names(&derived),
        "required_positionals": required_positional_names(&derived),
        "first_exit_code": first.exit_code,
        "second_exit_code": second.exit_code,
        "third_exit_code": third.exit_code,
        "unknown_option": INVALID_OPTION,
        "unknown_exit_code": unknown.exit_code,
        "first_stdout": crate::eval_events::body_snippet(&first.stdout),
        "second_stdout": crate::eval_events::body_snippet(&second.stdout),
        "third_stdout": crate::eval_events::body_snippet(&third.stdout),
        "first_stderr": crate::eval_events::body_tail_snippet(&first.stderr),
        "second_stderr": crate::eval_events::body_tail_snippet(&second.stderr),
        "third_stderr": crate::eval_events::body_tail_snippet(&third.stderr),
        "unknown_stdout": crate::eval_events::body_snippet(&unknown.stdout),
        "unknown_stderr": crate::eval_events::body_tail_snippet(&unknown.stderr),
        "changed_by_input": first.stdout != second.stdout,
        "changed_by_value": first.stdout != third.stdout,
        "leftover_directories": leftover_directories,
        "moved_leftover_directories": moved_leftover_directories,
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

fn moved_leftover_json(entries: &[(String, String)]) -> Vec<serde_json::Value> {
    entries
        .iter()
        .map(|(name, target)| json!({"name": name, "target": target}))
        .collect()
}

fn required_option_names(derived: &DerivedValues) -> Vec<String> {
    derived
        .args
        .iter()
        .filter(|arg| arg.decl.is_option && arg.decl.required)
        .map(|arg| arg.decl.name.clone())
        .collect()
}

fn required_positional_names(derived: &DerivedValues) -> Vec<String> {
    derived
        .args
        .iter()
        .filter(|arg| !arg.decl.is_option && arg.decl.required)
        .map(|arg| arg.decl.name.clone())
        .collect()
}

fn option_names(declarations: &[RequiredArgDecl]) -> Vec<String> {
    declarations
        .iter()
        .filter(|decl| decl.is_option && decl.required)
        .map(|decl| decl.name.clone())
        .collect()
}

fn positional_names(declarations: &[RequiredArgDecl]) -> Vec<String> {
    declarations
        .iter()
        .filter(|decl| !decl.is_option && decl.required)
        .map(|decl| decl.name.clone())
        .collect()
}

fn run_argv(
    root: &Path,
    entrypoint: &Path,
    args: &[String],
    stdin_text: &str,
) -> anyhow::Result<CliRun> {
    let borrowed = args.iter().map(String::as_str).collect::<Vec<_>>();
    run_cli(root, entrypoint, &borrowed, stdin_text)
}

fn check_filtered_output(
    run_label: &str,
    stdout: &str,
    input: &str,
    value: &str,
    reasons: &mut Vec<String>,
) {
    for line in input.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let present = stdout.contains(line);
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
